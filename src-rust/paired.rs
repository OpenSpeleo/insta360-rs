//! Direct, bounded decoding of exact simultaneous lens pairs across chapters.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ffmpeg::Rescale;
use ffmpeg_next as ffmpeg;

use crate::{Error, RecordingSequence, Result};

mod layout;
pub(crate) use layout::DecodedLayout;
mod preview;
pub use preview::{PairedPreviewReader, PreviewAcceleration, PreviewDecodeStats, PreviewSelection};

// Guard against a missing lens independently of resolution and backing
// storage. Decoder surfaces can be opaque or shared with the reference pool.
const MAX_QUEUED_FRAMES: usize = 16;
const MAX_AUDIO_BYTES: usize = 64 * 1024 * 1024;
const MAX_AUDIO_PACKETS: usize = 65536;

/// Native decoded lens frames sharing exactly the same rational presentation time.
/// Pixel buffers retain FFmpeg ownership; conversion is deferred to the consumer.
pub struct FramePair {
    pub a: ffmpeg::frame::Video,
    pub b: ffmpeg::frame::Video,
    pub timestamp_micros: i64,
    pub source_timestamp_micros: i64,
    pub chapter_index: usize,
    pub a_pts: i64,
    pub a_time_base: ffmpeg::Rational,
    pub b_pts: i64,
    pub b_time_base: ffmpeg::Rational,
}

/// Decoder-owned source location for one lens of a native frame pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameSource {
    /// Index in the chapter's ordered input paths.
    pub input_index: usize,
    /// Actual container stream index within that input (not a video ordinal).
    pub stream_index: usize,
    /// Packed-source pixel rectangle `[x, y, width, height]`, or the full stream.
    pub crop: Option<[u32; 4]>,
}

/// Stable native identity for saving the exact pair currently displayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FramePairIdentity {
    pub chapter_index: usize,
    pub a_pts: i64,
    pub a_time_base: ffmpeg::Rational,
    pub b_pts: i64,
    pub b_time_base: ffmpeg::Rational,
}

impl FramePairIdentity {
    /// Zero-based presentation index in the selected originals, including earlier
    /// chapters. Reads the active primary file's timing tables, never its pixels.
    /// Returns `None` when an edit or missing timing data prevents exact mapping.
    pub fn recording_ordinal(self, sequence: &RecordingSequence) -> Result<Option<u64>> {
        self.validate(sequence)?;
        let (earlier, selected) = sequence.chapters.split_at(self.chapter_index);
        let Some(start) = earlier.iter().try_fold(0u64, |total, chapter| {
            total.checked_add(chapter.inputs.primary_samples?)
        }) else {
            return Ok(None);
        };
        let inputs = &selected[0].inputs;
        let mut reader = crate::InsvReader::new(inputs.open_file(0)?)?;
        let tracks = match reader.video_timing(false) {
            Ok((tracks, _)) => tracks,
            Err(Error::MissingCapability(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        // Both lenses have the same presentation time. The primary track
        // supplies one ordinal for a packed picture, two tracks or two files.
        let Some(track) = tracks.first() else {
            return Ok(None);
        };
        let mut local = track.index_of(self.a_pts, self.a_time_base);
        if local.is_none() {
            // A leading empty edit may be fractional on the track clock.
            // Compare native intervals from the same demux origin as the reader.
            let input = inputs.open_media(0)?;
            if let Some(video) = input
                .streams()
                .find(|stream| stream.parameters().medium() == ffmpeg::media::Type::Video)
            {
                let origin = video.start_time();
                if origin != ffmpeg::ffi::AV_NOPTS_VALUE && video.time_base() == self.a_time_base {
                    local = self
                        .a_pts
                        .checked_sub(origin)
                        .and_then(|delta| track.index_from_origin(delta, self.a_time_base));
                }
            };
        }
        Ok(local.and_then(|index| start.checked_add(index as u64)))
    }

    pub(crate) fn validate(self, sequence: &RecordingSequence) -> Result<()> {
        if self.chapter_index >= sequence.chapters.len() {
            return Err(invalid("pair chapter is outside the recording"));
        }
        self.validate_clock()
    }

    fn validate_clock(self) -> Result<()> {
        if self.a_pts == ffmpeg::ffi::AV_NOPTS_VALUE || self.b_pts == ffmpeg::ffi::AV_NOPTS_VALUE {
            return Err(invalid("pair identity has no presentation timestamp"));
        }
        for time_base in [self.a_time_base, self.b_time_base] {
            if time_base.numerator() <= 0 || time_base.denominator() <= 0 {
                return Err(invalid("pair identity has an invalid time base"));
            }
        }
        if compare_pts(self.a_pts, self.a_time_base, self.b_pts, self.b_time_base) != 0 {
            return Err(invalid("pair identity is not simultaneous"));
        }
        Ok(())
    }
}

impl FramePair {
    /// Returns an identity unaffected by display-time rounding.
    pub fn identity(&self) -> FramePairIdentity {
        FramePairIdentity {
            chapter_index: self.chapter_index,
            a_pts: self.a_pts,
            a_time_base: self.a_time_base,
            b_pts: self.b_pts,
            b_time_base: self.b_time_base,
        }
    }
}

/// Bounded native decoding from dual-track files, simultaneous legacy lens files,
/// or explicitly identified side-by-side packed fisheye video.
pub struct PairedReader {
    sequence: RecordingSequence,
    chapter_index: usize,
    current: Option<ChapterReader>,
    start: Duration,
    end: Option<Duration>,
    audio_enabled: bool,
    audio_packets: Vec<(usize, ffmpeg::Packet)>,
    audio_bytes: usize,
    exact_start: Option<FramePairIdentity>,
    accelerated: bool,
    last_selected: Option<FramePairIdentity>,
    stats: PreviewDecodeStats,
}

impl PairedReader {
    /// Returns actual decoder provenance for a pair from the current chapter.
    /// Call before advancing into another chapter. Pair identity is unchanged.
    pub fn frame_sources(&self, pair: &FramePair) -> Result<[FrameSource; 2]> {
        if pair.chapter_index != self.chapter_index {
            return Err(invalid("frame provenance belongs to a different chapter"));
        }
        let current = self
            .current
            .as_ref()
            .ok_or_else(|| invalid("frame provenance has no active decoder"))?;
        Ok(std::array::from_fn(|camera| {
            let decoder = current.camera_decoder(camera);
            FrameSource {
                input_index: decoder.input,
                stream_index: decoder.index,
                crop: current
                    .packed
                    .map(|(width, height)| [camera as u32 * (width / 2), 0, width / 2, height]),
            }
        }))
    }

    /// Seeks in recording time, retaining decoder preroll but excluding it from output.
    /// A/B identity comes from declared track order, validated `_00_`/`_10_`
    /// filenames, or the calibrated left/right halves of a proven packed layout.
    pub fn open(sequence: &RecordingSequence, start: Duration) -> Result<Self> {
        Self::open_interval(sequence, start, None, false)
    }

    /// Opens a half-open recording interval. The exclusive end is capped at EOF.
    /// Reordered frames can still need a reference picture presented after the cut.
    pub fn open_range(
        sequence: &RecordingSequence,
        start: Duration,
        end: Duration,
    ) -> Result<Self> {
        Self::open_interval(sequence, start, Some(end), false)
    }

    /// Opens a half-open image range with hardware decoding where supported.
    /// Use [Self::next_pair_at_or_after] to avoid downloading unselected pictures.
    /// The software reader remains the default for continuous exports.
    pub fn open_accelerated_range(
        sequence: &RecordingSequence,
        start: Duration,
        end: Duration,
    ) -> Result<Self> {
        Self::open_interval(sequence, start, Some(end), true)
    }

    fn open_interval(
        sequence: &RecordingSequence,
        start: Duration,
        end: Option<Duration>,
        accelerated: bool,
    ) -> Result<Self> {
        if end.is_some_and(|end| start >= end) {
            return Err(invalid("pair interval must have positive duration"));
        }
        let end = end.map(|end| end.min(sequence.duration));
        ffmpeg::init().map_err(media)?;
        if start > sequence.duration {
            return Err(invalid("seek lies beyond the recording"));
        }
        let chapter_index = sequence
            .chapter_at(start)
            .unwrap_or(sequence.chapters.len());
        let mut reader = Self {
            sequence: sequence.clone(),
            chapter_index,
            current: None,
            start,
            end,
            audio_enabled: false,
            audio_packets: Vec::new(),
            audio_bytes: 0,
            exact_start: None,
            accelerated,
            last_selected: None,
            stats: PreviewDecodeStats::default(),
        };
        reader.open_chapter()?;
        Ok(reader)
    }

    /// Opens the exact previously displayed pair using its native timestamp identity.
    /// The one-microsecond seek preroll prevents rounded display time from skipping it.
    pub fn open_at_pair(sequence: &RecordingSequence, identity: FramePairIdentity) -> Result<Self> {
        let chapter = sequence
            .chapters
            .get(identity.chapter_index)
            .ok_or_else(|| invalid("pair chapter is outside the recording"))?;
        identity.validate(sequence)?;
        let mut reader = Self::open(sequence, chapter.timeline_start)?;
        let current = reader
            .current
            .as_mut()
            .ok_or_else(|| invalid("pair chapter has no decodable video"))?;
        let target = identity
            .a_pts
            .rescale(identity.a_time_base, (1, 1_000_000))
            .saturating_sub(1)
            .max(current.origin_micros);
        current.seek(target)?;
        current.discard_before =
            Duration::from_micros(target.saturating_sub(current.origin_micros) as u64);
        reader.exact_start = Some(identity);
        Ok(reader)
    }

    /// Only optimize sparse access when the original tracks describe the same pairs.
    pub(crate) fn ordinal_timestamps(&self) -> Result<Option<crate::container::PresentationTrack>> {
        let Some(current) = &self.current else {
            return Ok(None);
        };
        let chapter = &self.sequence.chapters[self.chapter_index];
        let mut primary: Option<crate::container::PresentationTrack> = None;
        for index in 0..chapter.inputs.paths().len() {
            let file = chapter.inputs.open_file(index)?;
            let mut reader = crate::InsvReader::new(file)?;
            let tracks = match reader.video_timing(false) {
                Ok((tracks, _)) => tracks,
                // This bounded index is optional for sequential decoding.
                // FFmpeg checks the actual packets, and requested motion
                // separately requires its own complete presentation tables.
                Err(Error::MissingCapability(_) | Error::InvalidMedia(_)) => return Ok(None),
                Err(error) => return Err(error),
            };
            for track in tracks {
                if current
                    .decoders
                    .iter()
                    .any(|d| track.index_of(d.start_pts, d.time_base) != Some(0))
                    || primary
                        .as_ref()
                        .is_some_and(|first| !first.same_samples(&track))
                {
                    return Ok(None);
                }
                primary.get_or_insert(track);
            }
        }
        Ok(primary)
    }

    /// Compare a pair returned by this reader with an exclusive recording-time
    /// boundary, before rounding its public presentation timestamp.
    pub fn pair_before_time(&self, pair: &FramePair, time: Duration) -> Result<bool> {
        let current = self
            .current
            .as_ref()
            .ok_or_else(|| invalid("no active pair decoder"))?;
        if pair.chapter_index != self.chapter_index
            || pair.a_time_base != current.decoders[0].time_base
            || pair.b_time_base != current.camera_decoder(1).time_base
        {
            return Err(invalid("pair belongs to a different decoder clock"));
        }
        pair.identity().validate(&self.sequence)?;
        Ok(self.pair_before(pair, time))
    }

    /// Compare the returned pair on the exact recording clock, across chapter boundaries.
    pub(crate) fn pair_before(&self, pair: &FramePair, time: Duration) -> bool {
        let start = self.sequence.chapters[pair.chapter_index].timeline_start;
        time.checked_sub(start).is_some_and(|local| {
            pts_before_time(
                pair.a_pts,
                self.current.as_ref().expect("active pair decoder").decoders[0].start_pts,
                pair.a_time_base,
                local,
            )
        })
    }

    /// Reposition an image selection when a later GOP can be decoded
    /// independently. Within the same GOP keep queued frames and decoder state.
    pub(crate) fn advance_to(&mut self, time: Duration, previous: Option<i64>) -> Result<()> {
        let Some(current) = &mut self.current else {
            return Ok(());
        };
        let target = current
            .origin_micros
            .checked_add(micros(time)?)
            .ok_or_else(|| invalid("seek timestamp overflow"))?;
        let anchors = current.seek_anchors(target)?;
        if anchors
            .iter()
            .any(|anchor| *anchor <= previous.unwrap_or(current.origin_micros))
        {
            return Ok(());
        }
        for (input, anchor) in current.inputs.iter_mut().zip(anchors) {
            input
                .seek(anchor, ..anchor.saturating_add(1))
                .map_err(media)?;
        }
        for decoder in &mut current.decoders {
            decoder.decoder.flush();
            decoder.last_pts = None;
            decoder.ended = false;
        }
        current.queues.iter_mut().for_each(VecDeque::clear);
        current.input_eof.fill(false);
        current.discard_before = time;
        Ok(())
    }

    /// Enables original audio packet forwarding before the first read.
    pub fn enable_audio(&mut self) {
        self.audio_enabled = true;
    }

    /// Drains original audio packets with their chapter indexes and native timestamps.
    /// Stream indexes are chapter-wide: each input follows the preceding input
    ///'s complete stream table, so identically numbered tracks in lens files remain distinct.
    /// Call after every pair and after EOF to keep retained packet memory bounded.
    pub fn take_audio_packets(&mut self) -> Vec<(usize, ffmpeg::Packet)> {
        self.audio_bytes = 0;
        std::mem::take(&mut self.audio_packets)
    }

    /// Reads the bounded audio tail up to a clipped recording end without decoding video.
    /// Call after video has reached `end`, then drain the forwarded packet batch.
    pub fn finish_audio(&mut self, end: Duration, cancel: &AtomicBool) -> Result<()> {
        if !self.audio_enabled {
            return Ok(());
        }
        let Some(current) = self.current.as_mut() else {
            return Ok(());
        };
        let chapter = &self.sequence.chapters[self.chapter_index];
        if end <= chapter.timeline_start {
            return Ok(());
        }
        for input_index in 0..current.inputs.len() {
            let mut pending = current.audio_streams[input_index].clone();
            while !pending.is_empty() && !current.input_eof[input_index] {
                check_cancel(cancel)?;
                let input = &mut current.inputs[input_index];
                let Some(mut packet) = crate::stream::read_checked_packet(input)? else {
                    current.input_eof[input_index] = true;
                    break;
                };
                // A shorter track may reach physical EOF before its next
                // packet reaches the cut. Never buffer the remaining recording
                // from tracks that have already passed it.
                if !pending.contains(&packet.stream()) {
                    continue;
                }
                let stream = input
                    .stream(packet.stream())
                    .ok_or_else(|| invalid("audio stream disappeared"))?;
                let pts = packet
                    .pts()
                    .or_else(|| packet.dts())
                    .ok_or_else(|| invalid("audio packet has no timestamp"))?;
                let local = pts
                    .rescale(stream.time_base(), (1, 1_000_000))
                    .checked_sub(current.origin_micros)
                    .ok_or_else(|| invalid("audio timestamp overflow"))?;
                let global = micros(chapter.timeline_start)?
                    .checked_add(local)
                    .ok_or_else(|| invalid("audio timestamp overflow"))?;
                if global >= micros(end)? {
                    pending.retain(|index| *index != packet.stream());
                }
                packet.set_stream(current.stream_offsets[input_index] + packet.stream());
                retain_audio(
                    &mut self.audio_packets,
                    &mut self.audio_bytes,
                    self.chapter_index,
                    packet,
                )?;
            }
        }
        Ok(())
    }

    /// Returns the next exact lens pair; missing/duplicate/unmatched timestamps fail.
    pub fn next_pair(&mut self, cancel: &AtomicBool) -> Result<Option<FramePair>> {
        self.next_pair_at_or_after(Duration::ZERO, cancel)
    }

    /// Cumulative pair and hardware transfer counters. Replayed pictures count
    /// as decode work; the range reader does no speculative downloads.
    pub fn decode_stats(&self) -> PreviewDecodeStats {
        self.stats
    }

    /// Consumes the next pair at or after an absolute recording time. Checks
    /// every intervening pair, never repeats a prior selection or holds at EOF.
    pub fn next_pair_at_or_after(
        &mut self,
        target: Duration,
        cancel: &AtomicBool,
    ) -> Result<Option<FramePair>> {
        let mut retry_selection = None;
        'read: loop {
            check_cancel(cancel)?;
            let Some(current) = self.current.as_mut() else {
                return Ok(None);
            };
            if let Some(frames) = current.take_pair()? {
                let chapter = &self.sequence.chapters[self.chapter_index];
                let a_pts = frames
                    .first
                    .pts()
                    .ok_or_else(|| invalid("camera A frame has no presentation timestamp"))?;
                let b_pts = frames
                    .second
                    .as_ref()
                    .unwrap_or(&frames.first)
                    .pts()
                    .ok_or_else(|| invalid("camera B frame has no presentation timestamp"))?;
                let a_time_base = current.decoders[0].time_base;
                let b_time_base = current.camera_decoder(1).time_base;
                self.stats.validated_pairs += 1;
                if let Some(identity) = self.exact_start {
                    if self.chapter_index != identity.chapter_index {
                        return Err(invalid(
                            "the displayed pair no longer exists in its chapter",
                        ));
                    }
                    let order =
                        compare_pts(a_pts, a_time_base, identity.a_pts, identity.a_time_base);
                    if order < 0 {
                        continue;
                    }
                    if order > 0
                        || compare_pts(b_pts, b_time_base, identity.b_pts, identity.b_time_base)
                            != 0
                    {
                        return Err(invalid("the displayed pair no longer exists in the source"));
                    }
                    self.exact_start = None;
                    if self.last_selected == Some(identity) {
                        // Software replay caught up to the last published pair.
                        continue;
                    }
                }
                if target
                    .checked_sub(chapter.timeline_start)
                    .is_some_and(|local| {
                        pts_before_time(a_pts, current.decoders[0].start_pts, a_time_base, local)
                    })
                {
                    continue;
                }
                let identity = FramePairIdentity {
                    chapter_index: self.chapter_index,
                    a_pts,
                    a_time_base,
                    b_pts,
                    b_time_base,
                };
                if retry_selection.is_some_and(|expected| expected != identity) {
                    return Err(invalid("software recovery changed the selected pair"));
                }
                let (a, b) = match frames.materialize(&mut self.stats) {
                    Ok(pair) => pair,
                    Err(error) => {
                        retry_selection = Some(identity);
                        self.retry_in_software(error, cancel)?;
                        continue;
                    }
                };
                self.last_selected = Some(identity);
                self.stats.materialized_pairs += 1;
                let source_timestamp_micros = a_pts.rescale(a_time_base, (1, 1_000_000));
                let relative =
                    relative_timestamp_micros(a_pts, current.decoders[0].start_pts, a_time_base)?;
                let global = micros(chapter.timeline_start)?
                    .checked_add(relative)
                    .ok_or_else(|| invalid("recording timestamp overflow"))?;
                // receive already filtered against the exact chapter-relative PTS.
                // Display micros round the chapter and frame separately and may
                // fall just before an otherwise eligible recording-time request.
                return Ok(Some(FramePair {
                    a,
                    b,
                    timestamp_micros: global,
                    source_timestamp_micros,
                    chapter_index: self.chapter_index,
                    a_pts,
                    a_time_base,
                    b_pts,
                    b_time_base,
                }));
            }
            if current.decoders.iter().all(|decoder| decoder.ended) {
                if current.queues.iter().any(|queue| !queue.is_empty()) {
                    return Err(invalid("chapter ended with an unmatched camera frame"));
                }
                if self.exact_start.is_some() || retry_selection.is_some() {
                    return Err(invalid(
                        "the displayed pair is beyond the available chapter frames",
                    ));
                }
                // Keep the last demuxers positioned for finish_audio. A video
                // decoder can reach the trim before all its audio is interleaved.
                if self.end.is_some_and(|end| {
                    self.sequence
                        .chapters
                        .get(self.chapter_index + 1)
                        .is_none_or(|next| next.timeline_start >= end)
                }) {
                    return Ok(None);
                }
                self.chapter_index += 1;
                self.last_selected = None;
                self.open_chapter()?;
                continue;
            }
            // With separate files, read the lens whose queue is empty first.
            // This keeps demux scheduling bounded even for very different GOPs.
            let input_index = current.next_input();
            let Some(mut packet) =
                crate::stream::read_checked_packet(&mut current.inputs[input_index])?
            else {
                for index in 0..current.decoders.len() {
                    if current.decoders[index].input == input_index {
                        if let Err(error) = current.drain_decoder(index, cancel) {
                            self.retry_in_software(error, cancel)?;
                            continue 'read;
                        }
                    }
                }
                current.input_eof[input_index] = true;
                continue;
            };
            if let Some(index) = current.decoders.iter().position(|decoder| {
                decoder.input == input_index && decoder.index == packet.stream()
            }) {
                if let Err(error) = current.decode(index, &packet, cancel) {
                    self.retry_in_software(error, cancel)?;
                }
            } else if self.audio_enabled
                && current.audio_streams[input_index].contains(&packet.stream())
            {
                packet.set_stream(current.stream_offsets[input_index] + packet.stream());
                retain_audio(
                    &mut self.audio_packets,
                    &mut self.audio_bytes,
                    self.chapter_index,
                    packet,
                )?;
            }
        }
    }

    // Retry codec/transfer failures once. Replaying the current range from
    // its original start revalidates every reference picture and both clocks.
    // Audio consumers may already have taken packets and cannot replay them.
    fn retry_in_software(&mut self, error: Error, cancel: &AtomicBool) -> Result<()> {
        if self.audio_enabled
            || !matches!(error, Error::Media(_))
            || !self
                .current
                .as_ref()
                .is_some_and(ChapterReader::uses_hardware)
        {
            return Err(error);
        }
        check_cancel(cancel)?;
        self.accelerated = false;
        self.exact_start = self.last_selected;
        self.open_chapter()
    }

    fn open_chapter(&mut self) -> Result<()> {
        self.current = None;
        let Some(chapter) = self.sequence.chapters.get(self.chapter_index) else {
            return Ok(());
        };
        let mut current = ChapterReader::open(
            chapter,
            self.start.saturating_sub(chapter.timeline_start),
            self.accelerated,
        )?;
        current.end = self
            .end
            .map(|end| end.saturating_sub(chapter.timeline_start));
        self.current = Some(current);
        Ok(())
    }

    /// Validate the actual decoders and return their native format and color descriptions.
    /// Packed panoramas have one decoder and dual-track or split files have two.
    pub(crate) fn validate_chapter(
        chapter: &crate::RecordingChapter,
    ) -> Result<Vec<ffmpeg::codec::decoder::Video>> {
        let reader = ChapterReader::open(chapter, Duration::ZERO, false)?;
        Ok(reader
            .decoders
            .into_iter()
            .map(|decoder| decoder.decoder)
            .collect())
    }
}

struct Decoder {
    input: usize,
    index: usize,
    time_base: ffmpeg::Rational,
    decoder: ffmpeg::codec::decoder::Video,
    hardware: bool,
    last_pts: Option<i64>,
    start_pts: i64,
    ended: bool,
}

impl Decoder {
    fn open(
        input: &ffmpeg::format::context::Input,
        source: layout::LensSource,
        accelerated: bool,
    ) -> Result<Self> {
        let stream = input
            .streams()
            .filter(|stream| stream.parameters().medium() == ffmpeg::media::Type::Video)
            .nth(source.video)
            .ok_or_else(|| invalid("declared lens video stream is absent"))?;
        let time_base = stream.time_base();
        if time_base.numerator() <= 0 || time_base.denominator() <= 0 {
            return Err(invalid("invalid video stream time base"));
        }
        let mut context =
            ffmpeg::codec::context::Context::from_parameters(stream.parameters()).map_err(media)?;
        let hardware = accelerated && preview::initialize_hardware(&mut context);
        context.set_threading(ffmpeg::codec::threading::Config {
            kind: ffmpeg::codec::threading::Type::Frame,
            count: 4,
        });
        unsafe {
            (*context.as_mut_ptr()).max_pixels = crate::stream::MAX_FRAME_PIXELS as i64;
        }
        let decoder = match crate::stream::checked_video_decoder(context).video() {
            Ok(decoder) => decoder,
            Err(_) if hardware => return Self::open(input, source, false),
            Err(error) => return Err(media(error)),
        };
        Ok(Self {
            input: source.input,
            index: stream.index(),
            time_base,
            decoder,
            hardware,
            last_pts: None,
            start_pts: stream.start_time(),
            ended: false,
        })
    }
}

fn retain_audio(
    packets: &mut Vec<(usize, ffmpeg::Packet)>,
    bytes: &mut usize,
    chapter: usize,
    packet: ffmpeg::Packet,
) -> Result<()> {
    let next = bytes
        .checked_add(packet.size())
        .ok_or_else(|| invalid("audio backlog overflow"))?;
    if next > MAX_AUDIO_BYTES || packets.len() >= MAX_AUDIO_PACKETS {
        return Err(invalid(
            "audio packet backlog exceeded its bound; drain packets after each pair",
        ));
    }
    *bytes = next;
    packets.push((chapter, packet));
    Ok(())
}

/// Seek both lenses from their earliest common keyframe. Reordered video may
/// need references from the preceding GOP, so retain one additional keyframe
/// for those decoders. If no anchor is indexed, start at the chapter origin.
fn pair_seek_anchor<'a>(
    input: &ffmpeg::format::context::Input,
    decoders: impl Iterator<Item = &'a Decoder>,
    target_micros: i64,
    origin_micros: i64,
) -> Result<i64> {
    let mut anchor = target_micros;
    for decoder in decoders {
        let stream = input
            .stream(decoder.index)
            .ok_or_else(|| invalid("video stream disappeared"))?;
        let target = target_micros.rescale((1, 1_000_000), decoder.time_base);
        // SAFETY: the stream and its index entries remain owned by the input;
        // the index APIs neither retain these pointers nor mutate stream data.
        let previous = unsafe {
            let stream_ptr = stream.as_ptr().cast_mut();
            let entry = ffmpeg::ffi::avformat_index_get_entry_from_timestamp(
                stream_ptr,
                target,
                ffmpeg::ffi::AVSEEK_FLAG_BACKWARD,
            );
            if entry.is_null() {
                return Ok(origin_micros);
            }
            if decoder.decoder.has_b_frames() {
                let earlier = ffmpeg::ffi::avformat_index_get_entry_from_timestamp(
                    stream_ptr,
                    (*entry).timestamp.saturating_sub(1),
                    ffmpeg::ffi::AVSEEK_FLAG_BACKWARD,
                );
                if earlier.is_null() {
                    return Ok(origin_micros);
                }
                (*earlier).timestamp
            } else {
                (*entry).timestamp
            }
        };
        anchor = anchor.min(previous.rescale(decoder.time_base, (1, 1_000_000)));
    }
    Ok(anchor.max(origin_micros))
}

struct ChapterReader {
    inputs: Vec<ffmpeg::format::context::Input>,
    decoders: Vec<Decoder>,
    packed: Option<(u32, u32)>,
    queues: [VecDeque<ffmpeg::frame::Video>; 2],
    input_eof: Vec<bool>,
    origin_micros: i64,
    discard_before: Duration,
    end: Option<Duration>,
    audio_streams: Vec<Vec<usize>>,
    stream_offsets: Vec<usize>,
}

impl ChapterReader {
    fn open(chapter: &crate::RecordingChapter, local: Duration, accelerated: bool) -> Result<Self> {
        let layout = DecodedLayout::inspect(chapter)?;
        let inputs = chapter.inputs.open_media_inputs()?;
        for (input_index, input) in inputs.iter().enumerate() {
            let expected = if inputs.len() == 1 && layout.packed.is_none() {
                2
            } else {
                1
            };
            if input
                .streams()
                .filter(|stream| stream.parameters().medium() == ffmpeg::media::Type::Video)
                .count()
                != expected
            {
                return Err(invalid(format!(
                    "input {input_index} does not contain the declared {expected} video streams"
                )));
            }
        }
        let [a_source, b_source] = layout.lenses;
        let a = Decoder::open(&inputs[a_source.input], a_source, accelerated)?;
        let mut decoders = vec![a];
        if layout.packed.is_none() {
            decoders.push(Decoder::open(
                &inputs[b_source.input],
                b_source,
                accelerated,
            )?);
        }
        let a = &decoders[0];
        for decoder in &decoders {
            if decoder.start_pts == ffmpeg::ffi::AV_NOPTS_VALUE {
                return Err(invalid("video tracks do not declare a presentation origin"));
            }
            if compare_pts(
                a.start_pts,
                a.time_base,
                decoder.start_pts,
                decoder.time_base,
            ) != 0
            {
                return Err(invalid(
                    "camera tracks start at different presentation times",
                ));
            }
        }
        let origin_micros = a.start_pts.rescale(a.time_base, (1, 1_000_000));
        let seek_target = origin_micros
            .checked_add(micros(local)?)
            .ok_or_else(|| invalid("seek timestamp overflow"))?;
        let mut stream_offset = 0;
        let stream_offsets = inputs
            .iter()
            .map(|input| {
                let offset = stream_offset;
                stream_offset += input.nb_streams() as usize;
                offset
            })
            .collect();
        let audio_streams = inputs
            .iter()
            .map(|input| {
                input
                    .streams()
                    .filter(|stream| stream.parameters().medium() == ffmpeg::media::Type::Audio)
                    .map(|stream| stream.index())
                    .collect()
            })
            .collect();
        let input_eof = vec![false; inputs.len()];
        let mut current = ChapterReader {
            inputs,
            decoders,
            packed: layout.packed,
            queues: [VecDeque::new(), VecDeque::new()],
            input_eof,
            origin_micros,
            discard_before: local,
            end: None,
            audio_streams,
            stream_offsets,
        };
        if !local.is_zero() {
            current.seek(seek_target)?;
        }
        Ok(current)
    }

    fn uses_hardware(&self) -> bool {
        self.decoders.iter().any(|decoder| decoder.hardware)
    }

    fn camera_decoder(&self, camera: usize) -> &Decoder {
        &self.decoders[if self.packed.is_some() { 0 } else { camera }]
    }

    fn seek_anchors(&self, target: i64) -> Result<Vec<i64>> {
        self.inputs
            .iter()
            .enumerate()
            .map(|(index, input)| {
                pair_seek_anchor(
                    input,
                    self.decoders
                        .iter()
                        .filter(|decoder| decoder.input == index),
                    target,
                    self.origin_micros,
                )
            })
            .collect()
    }

    fn seek(&mut self, target: i64) -> Result<()> {
        let anchors = self.seek_anchors(target)?;
        for (input, anchor) in self.inputs.iter_mut().zip(anchors) {
            if anchor > self.origin_micros {
                input
                    .seek(anchor, ..anchor.saturating_add(1))
                    .map_err(media)?;
            }
        }
        Ok(())
    }

    fn next_input(&self) -> usize {
        for (camera, decoder) in self.decoders.iter().enumerate() {
            if self.queues[camera].is_empty() && !decoder.ended {
                return decoder.input;
            }
        }
        self.decoders
            .iter()
            .find(|decoder| !decoder.ended)
            .expect("a chapter still has an active decoder")
            .input
    }

    fn drain_decoder(&mut self, index: usize, cancel: &AtomicBool) -> Result<()> {
        let decoder = &mut self.decoders[index];
        if decoder.ended {
            return Ok(());
        }
        check_cancel(cancel)?;
        decoder.decoder.send_eof().map_err(media)?;
        decoder.ended = true;
        self.receive(index, cancel)
    }

    fn decode(&mut self, index: usize, packet: &ffmpeg::Packet, cancel: &AtomicBool) -> Result<()> {
        check_cancel(cancel)?;
        let decoder = &self.decoders[index];
        if decoder.ended {
            return Ok(());
        }
        // PTS alone is unsafe. A forward reference can still be required by a
        // B-frame before the cut. Drain only once both native clocks are past it.
        if let (Some(end), Some(dts), Some(pts)) = (self.end, packet.dts(), packet.pts()) {
            if !pts_before_time(dts.min(pts), decoder.start_pts, decoder.time_base, end) {
                return self.drain_decoder(index, cancel);
            }
        }
        if packet.is_corrupt() {
            return Err(invalid("video packet is marked corrupt"));
        }
        match self.decoders[index].decoder.send_packet(packet) {
            Ok(()) => {}
            Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::ffi::EAGAIN => {
                self.receive(index, cancel)?;
                if self.decoders[index].ended {
                    return Ok(());
                }
                self.decoders[index]
                    .decoder
                    .send_packet(packet)
                    .map_err(media)?;
            }
            Err(error) => return Err(media(error)),
        }
        self.receive(index, cancel)
    }

    fn receive(&mut self, index: usize, cancel: &AtomicBool) -> Result<()> {
        loop {
            check_cancel(cancel)?;
            let mut frame = ffmpeg::frame::Video::empty();
            match self.decoders[index].decoder.receive_frame(&mut frame) {
                Ok(()) => {}
                Err(ffmpeg::Error::Eof) => return Ok(()),
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::ffi::EAGAIN => {
                    return Ok(());
                }
                Err(error) => return Err(media(error)),
            }
            if frame.is_corrupt() || frame.has_decode_errors() {
                return Err(invalid("a decoded lens frame is corrupt"));
            }
            let decoder = &mut self.decoders[index];
            let pts = frame.pts().ok_or_else(|| {
                invalid(
                    "lens frame has no original presentation timestamp; ordinal pairing is unsafe",
                )
            })?;
            if decoder.last_pts.is_some_and(|last| pts <= last) {
                return Err(invalid(
                    "lens presentation timestamps are duplicated or nonmonotonic",
                ));
            }
            decoder.last_pts = Some(pts);
            if self
                .end
                .is_some_and(|end| !pts_before_time(pts, decoder.start_pts, decoder.time_base, end))
            {
                decoder.ended = true;
                return Ok(());
            }
            if pts_before_time(
                pts,
                decoder.start_pts,
                decoder.time_base,
                self.discard_before,
            ) {
                continue;
            }
            retain_frame(&mut self.queues[index], frame)?;
        }
    }

    fn take_pair(&mut self) -> Result<Option<DecodedPair>> {
        if let Some(dimensions) = self.packed {
            let Some(frame) = self.queues[0].pop_front() else {
                return Ok(None);
            };
            if (frame.width(), frame.height()) != dimensions {
                return Err(invalid(
                    "packed video dimensions changed from the validated source windows",
                ));
            }
            return Ok(Some(DecodedPair {
                first: frame,
                second: None,
            }));
        }
        let (Some(a), Some(b)) = (self.queues[0].front(), self.queues[1].front()) else {
            return Ok(None);
        };
        let a_pts = a
            .pts()
            .ok_or_else(|| invalid("missing camera A timestamp"))?;
        let b_pts = b
            .pts()
            .ok_or_else(|| invalid("missing camera B timestamp"))?;
        if compare_pts(
            a_pts,
            self.decoders[0].time_base,
            b_pts,
            self.decoders[1].time_base,
        ) != 0
        {
            return Err(invalid(format!(
                "camera frames are not simultaneous: A={a_pts}*{}, B={b_pts}*{}",
                self.decoders[0].time_base, self.decoders[1].time_base
            )));
        }
        if a.width() != b.width() || a.height() != b.height() {
            return Err(invalid("paired camera dimensions differ"));
        }
        let a = self.queues[0]
            .pop_front()
            .ok_or_else(|| invalid("camera A frame disappeared"))?;
        let b = self.queues[1]
            .pop_front()
            .ok_or_else(|| invalid("camera B frame disappeared"))?;
        Ok(Some(DecodedPair {
            first: a,
            second: Some(b),
        }))
    }
}

// Keep device surfaces or the original packed frame until the sample is known.
struct DecodedPair {
    first: ffmpeg::frame::Video,
    second: Option<ffmpeg::frame::Video>,
}

impl DecodedPair {
    fn materialize(
        self,
        stats: &mut PreviewDecodeStats,
    ) -> Result<(ffmpeg::frame::Video, ffmpeg::frame::Video)> {
        let mut download = |frame| {
            if preview::is_hardware_frame(&frame)? {
                stats.hardware_transfer_attempts += 1;
                preview::transfer_native_frame(frame)
            } else {
                Ok(frame)
            }
        };
        let first = download(self.first)?;
        match self.second {
            Some(second) => Ok((first, download(second)?)),
            None => Ok((copy_packed_lens(&first, 0)?, copy_packed_lens(&first, 1)?)),
        }
    }
}

/// Decode once, then copy each native-format half into a bounded owning frame.
/// Returning AVFrame crop views would expose `stride * height` through ffmpeg-next's
/// data() past the final cropped row. Row-aware FFmpeg copies avoid that overread.
fn copy_packed_lens(frame: &ffmpeg::frame::Video, camera: usize) -> Result<ffmpeg::frame::Video> {
    let width = frame.width() / 2;
    let mut view = ffmpeg::frame::Video::empty();
    let mut output = crate::stream::allocate_video_frame(frame.format(), width, frame.height())?;
    // SAFETY: av_frame_ref retains the source buffer. Cropping changes only the
    // temporary view; av_frame_copy uses plane widths, not an exposed padded slice.
    unsafe {
        let status = ffmpeg::ffi::av_frame_ref(view.as_mut_ptr(), frame.as_ptr());
        if status < 0 {
            return Err(media(ffmpeg::Error::from(status)));
        }
        (*view.as_mut_ptr()).crop_left = width as usize * camera;
        (*view.as_mut_ptr()).crop_right = width as usize * (1 - camera);
        let status = ffmpeg::ffi::av_frame_apply_cropping(
            view.as_mut_ptr(),
            ffmpeg::ffi::AV_FRAME_CROP_UNALIGNED as i32,
        );
        if status < 0 {
            return Err(media(ffmpeg::Error::from(status)));
        }
        if view.width() != width || view.height() != frame.height() {
            return Err(invalid(
                "decoded pixel format cannot represent the proven lens windows",
            ));
        }
        let status = ffmpeg::ffi::av_frame_copy(output.as_mut_ptr(), view.as_ptr());
        if status < 0 {
            return Err(media(ffmpeg::Error::from(status)));
        }
        let status = ffmpeg::ffi::av_frame_copy_props(output.as_mut_ptr(), frame.as_ptr());
        if status < 0 {
            return Err(media(ffmpeg::Error::from(status)));
        }
    }
    Ok(output)
}

fn retain_frame(
    queue: &mut VecDeque<ffmpeg::frame::Video>,
    frame: ffmpeg::frame::Video,
) -> Result<()> {
    if queue.len() >= MAX_QUEUED_FRAMES {
        return Err(invalid(
            "camera synchronization exceeds the bounded frame backlog",
        ));
    }
    queue.push_back(frame);
    Ok(())
}

fn compare_pts(a: i64, a_base: ffmpeg::Rational, b: i64, b_base: ffmpeg::Rational) -> i32 {
    // Rescaling either side to i64 can overflow even for valid time bases.
    // A signed timestamp and two positive i32 factors fit exactly in i128.
    let lhs = i128::from(a) * i128::from(a_base.numerator()) * i128::from(b_base.denominator());
    let rhs = i128::from(b) * i128::from(b_base.numerator()) * i128::from(a_base.denominator());
    lhs.cmp(&rhs) as i32
}

/// Compare relative source time without rounding either the origin or request.
/// Positive i32 time bases and Duration's u64 seconds keep these products in i128.
fn pts_before_time(pts: i64, origin: i64, time_base: ffmpeg::Rational, time: Duration) -> bool {
    crate::container::compare_relative_time(
        pts,
        origin,
        time_base.numerator() as u32,
        time_base.denominator() as u32,
        time,
    )
    .is_lt()
}

fn relative_timestamp_micros(pts: i64, origin: i64, time_base: ffmpeg::Rational) -> Result<i64> {
    Ok(pts
        .checked_sub(origin)
        .ok_or_else(|| invalid("frame timestamp overflow"))?
        .rescale(time_base, (1, 1_000_000)))
}
fn micros(duration: Duration) -> Result<i64> {
    i64::try_from(duration.as_micros())
        .map_err(|_| invalid("recording time exceeds the supported timestamp range"))
}
fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}
fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidMedia(message.into())
}
fn media(error: ffmpeg::Error) -> Error {
    Error::Media(format!("paired decoding: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmatched_lens_backlog_is_a_sync_error_without_codec_retry() {
        let mut queue = VecDeque::new();
        let frame =
            || crate::stream::allocate_video_frame(ffmpeg::format::Pixel::RGB24, 8, 8).unwrap();
        for _ in 0..16 {
            retain_frame(&mut queue, frame()).unwrap();
        }
        assert!(matches!(
            retain_frame(&mut queue, frame()),
            Err(Error::InvalidMedia(_))
        ));
        assert_eq!(queue.len(), 16);
        queue.pop_front();
        retain_frame(&mut queue, frame()).unwrap();
    }

    #[test]
    fn audio_retention_enforces_count_and_memory_bounds() {
        let mut packets = Vec::new();
        let mut bytes = 0;
        for _ in 0..65_536 {
            retain_audio(&mut packets, &mut bytes, 0, ffmpeg::Packet::empty()).unwrap();
        }
        assert!(retain_audio(&mut packets, &mut bytes, 0, ffmpeg::Packet::empty()).is_err());
        assert_eq!(packets.len(), 65_536);
        packets.clear();
        bytes = 64 * 1024 * 1024;
        assert!(retain_audio(&mut packets, &mut bytes, 0, ffmpeg::Packet::copy(&[1])).is_err());
        assert!(packets.is_empty());
        assert_eq!(bytes, 64 * 1024 * 1024);
    }

    #[test]
    fn rational_pairing_rejects_equal_rounded_microseconds() {
        assert_eq!(compare_pts(1, (1, 30).into(), 3000, (1, 90000).into()), 0);
        assert_eq!(compare_pts(i64::MAX, (1, 1).into(), 1, (1, 2).into()), 1);
        assert_eq!(compare_pts(1, (1, 2).into(), i64::MAX, (1, 1).into()), -1);
        assert_ne!(
            compare_pts(1, (1, 3_000_000).into(), 2, (1, 3_000_000).into()),
            0
        );
        assert_eq!(
            compare_pts(
                i64::MAX,
                (1, i32::MAX).into(),
                i64::MAX,
                (1, i32::MAX).into()
            ),
            0
        );
    }
}
