//! One continuous packet-copy destination per original camera/audio stream.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use ffmpeg::util::mathematics::rescale::Rescale;

use super::*;
use crate::stream::{compare_stream_time, AudioRole};

pub(in crate::extraction) struct SequenceInput<'a> {
    pub copies: &'a mut SequenceCopies,
    pub chapter_index: usize,
    pub input_index: usize,
    pub timeline_start: Duration,
    pub duration: Duration,
    pub staging: &'a mut StagingDirectory,
    pub camera_order: Option<bool>,
    pub expected_videos_per_file: usize,
}

pub(in crate::extraction) struct SequenceCopies {
    tracks: BTreeMap<(usize, usize), TrackCopy>,
    warnings: Vec<String>,
    video_count: usize,
    audio_count: usize,
    chapter_count: usize,
}

struct TrackCopy {
    signature: Value,
    muxer: Option<Muxer>,
    time_base: ffmpeg::Rational,
    shift: i64,
    origin: (i64, ffmpeg::Rational),
    native_end: Option<i64>,
    audio: Option<AudioRole>,
    last_dts: Option<i64>,
    packet_count: u64,
    skipped_packets: u64,
    chapters: BTreeSet<usize>,
    parts: Vec<Value>,
}

impl SequenceCopies {
    pub(in crate::extraction) fn new() -> Self {
        Self {
            tracks: BTreeMap::new(),
            warnings: Vec::new(),
            video_count: 0,
            audio_count: 0,
            chapter_count: 0,
        }
    }

    pub(in crate::extraction) fn finish(
        mut self,
        staging: &mut StagingDirectory,
    ) -> Result<ComponentExtraction> {
        let mut files = Vec::new();
        let mut descriptions = Vec::new();
        for ((input_index, stream_index), mut track) in self.tracks {
            if track.chapters.len() != self.chapter_count {
                disable(
                    &mut track,
                    staging,
                    &mut self.warnings,
                    "stream is absent from one or more chapters",
                )?;
            } else if track.packet_count == 0 {
                disable(
                    &mut track,
                    staging,
                    &mut self.warnings,
                    "no packets remain inside the video timeline",
                )?;
            }
            let mut media_file = None;
            if let Some(mut muxer) = track.muxer.take() {
                match muxer
                    .context
                    .write_trailer()
                    .and_then(|()| muxer.check_io())
                {
                    Ok(()) => {
                        media_file = Some(muxer.relative.clone());
                        files.push(muxer.relative.clone());
                    }
                    Err(error) => {
                        self.warnings.push(format!("Continuous stream {input_index}:{stream_index} could not finalize: {error}; original packets are preserved in the metadata archive."));
                        muxer.discard(MuxDestination::Continuous(staging))?;
                    }
                }
            }
            descriptions.push(json!({
                "input_index": input_index, "stream_index": stream_index,
                "media_file": media_file, "packet_count": track.packet_count,
                "boundary_packets_omitted": track.skipped_packets,
                "parts": track.parts,
            }));
        }
        Ok(ComponentExtraction {
            item_count: descriptions.len(),
            description: json!(descriptions),
            files,
            warnings: self.warnings,
        })
    }
}

impl SequenceInput<'_> {
    pub(in crate::extraction) fn begin(
        &mut self,
        source: &ffmpeg::format::context::Input,
    ) -> Result<()> {
        self.copies.chapter_count = self.copies.chapter_count.max(self.chapter_index + 1);
        if source
            .streams()
            .filter(|stream| stream.parameters().medium() == ffmpeg::media::Type::Video)
            .count()
            != self.expected_videos_per_file
        {
            // Additional proxy streams have no proven lens role. Keep neutral
            // stream names while archiving every component without assumptions.
            self.camera_order = None;
        }
        let origin_stream = source
            .streams()
            .find(|s| s.parameters().medium() == ffmpeg::media::Type::Video)
            .or_else(|| {
                source
                    .streams()
                    .find(|s| s.parameters().medium() == ffmpeg::media::Type::Audio)
            });
        let Some(origin_stream) = origin_stream else {
            return Ok(());
        };
        let origin = timestamp(origin_stream.start_time());
        let origin_tb = origin_stream.time_base();
        for stream in source.streams() {
            let medium = stream.parameters().medium();
            if !matches!(
                medium,
                ffmpeg::media::Type::Video | ffmpeg::media::Type::Audio
            ) {
                continue;
            }
            let key = (self.input_index, stream.index());
            let signature = codec_signature(&stream)?;
            if self.chapter_index == 0 {
                let stem = if medium == ffmpeg::media::Type::Video {
                    let ordinal = self.copies.video_count;
                    self.copies.video_count += 1;
                    match (self.camera_order, ordinal) {
                        (Some(reverse), 0 | 1) => format!(
                            "camera_{}",
                            if (ordinal == 0) != reverse { "A" } else { "B" }
                        ),
                        _ => format!("video_{:03}", ordinal + 1),
                    }
                } else {
                    self.copies.audio_count += 1;
                    format!("audio_{:03}", self.copies.audio_count)
                };
                let muxer = Muxer::try_new(
                    source,
                    &stream,
                    MuxDestination::Continuous(self.staging),
                    &stem,
                    &mut self.copies.warnings,
                )?;
                self.copies.tracks.insert(
                    key,
                    TrackCopy {
                        signature: signature.clone(),
                        muxer,
                        time_base: stream.time_base(),
                        shift: 0,
                        origin: (0, stream.time_base()),
                        native_end: None,
                        audio: (medium == ffmpeg::media::Type::Audio)
                            .then(|| AudioRole::read(&stream)),
                        last_dts: None,
                        packet_count: 0,
                        skipped_packets: 0,
                        chapters: BTreeSet::new(),
                        parts: Vec::new(),
                    },
                );
            }
            let Some(track) = self.copies.tracks.get_mut(&key) else {
                self.copies.warnings.push(format!(
                    "Chapter {} adds stream {}:{}; its packets remain available in the metadata archive.",
                    self.chapter_index + 1,
                    self.input_index,
                    stream.index()
                ));
                continue;
            };
            track.chapters.insert(self.chapter_index);
            if track.signature != signature {
                disable(
                    track,
                    self.staging,
                    &mut self.copies.warnings,
                    "codec configuration changes between chapters",
                )?;
            } else if self.chapter_index > 0
                && track
                    .audio
                    .as_ref()
                    .is_some_and(|role| *role != AudioRole::read(&stream))
            {
                disable(
                    track,
                    self.staging,
                    &mut self.copies.warnings,
                    "audio track language or disposition changes between chapters",
                )?;
            }
            track.time_base = stream.time_base();
            let Some(origin) = origin else {
                disable(
                    track,
                    self.staging,
                    &mut self.copies.warnings,
                    "source has no video/audio time origin",
                )?;
                continue;
            };
            let Some(muxer) = track.muxer.as_ref() else {
                continue;
            };
            validate_time_base(track.time_base)?;
            validate_time_base(origin_tb)?;
            validate_time_base(muxer.time_base)?;
            track.origin = (origin, origin_tb);
            // A video cut such as 2/30 s rounds up to a Duration, placing an
            // exactly coincident AAC packet just inside. Retain the exact cut
            // only when this stream describes the full chapter duration.
            let ticks = origin_stream.duration();
            track.native_end = if ticks > 0
                && i64::try_from(self.duration.as_nanos())
                    == Ok(ticks.rescale(origin_tb, (1, 1_000_000_000)))
            {
                origin.checked_add(ticks)
            } else {
                None
            };
            track.shift = duration_ticks(self.timeline_start, muxer.time_base)?
                .checked_sub(origin.rescale(origin_tb, muxer.time_base))
                .ok_or_else(|| {
                    Error::InvalidMedia("continuous stream timestamp overflow".into())
                })?;
            track.parts.push(json!({
                "chapter_index": self.chapter_index,
                "timeline_start_ns": self.timeline_start.as_nanos().to_string(),
                "duration_ns": self.duration.as_nanos().to_string(),
                "source_origin": origin, "source_origin_time_base": rational(origin_tb),
                "output_time_base": rational(muxer.time_base), "timestamp_shift": track.shift,
            }));
        }
        Ok(())
    }

    pub(in crate::extraction) fn write_packet(
        &mut self,
        packet: &mut ffmpeg::Packet,
    ) -> Result<bool> {
        let key = (self.input_index, packet.stream());
        let Some(track) = self.copies.tracks.get_mut(&key) else {
            return Ok(false);
        };
        let Some(muxer) = track.muxer.as_mut() else {
            return Ok(false);
        };
        let original_pts = packet.pts();
        packet.rescale_ts(track.time_base, muxer.time_base);
        let (Some(native_pts), Some(pts), Some(dts)) = (original_pts, packet.pts(), packet.dts())
        else {
            disable(
                track,
                self.staging,
                &mut self.copies.warnings,
                "packet timestamps are missing",
            )?;
            return Ok(false);
        };
        // Original bytes/indexes always retain these boundary packets. Only the
        // convenience audio copy omits repeated priming or audio beyond video.
        if track.audio.is_some() {
            let source_time = (native_pts, track.time_base);
            let (end, offset) = match track.native_end {
                Some(end) => ((end, track.origin.1), Duration::ZERO),
                None => (track.origin, self.duration),
            };
            if (self.chapter_index > 0
                && compare_stream_time(source_time, track.origin, Duration::ZERO).is_lt())
                || compare_stream_time(source_time, end, offset).is_ge()
            {
                track.skipped_packets += 1;
                return Ok(false);
            }
        }
        let pts = pts
            .checked_add(track.shift)
            .ok_or_else(|| Error::InvalidMedia("packet PTS overflow".into()))?;
        let dts = dts
            .checked_add(track.shift)
            .ok_or_else(|| Error::InvalidMedia("packet DTS overflow".into()))?;
        if track.last_dts.is_some_and(|previous| dts <= previous) {
            disable(
                track,
                self.staging,
                &mut self.copies.warnings,
                "chapter packets do not have increasing decode timestamps",
            )?;
            return Ok(false);
        }
        packet.set_pts(Some(pts));
        packet.set_dts(Some(dts));
        packet.set_stream(0);
        packet.set_position(-1);
        if let Err(error) = packet.write_interleaved(&mut muxer.context) {
            disable(
                track,
                self.staging,
                &mut self.copies.warnings,
                &format!("muxing failed: {error}"),
            )?;
            return Ok(false);
        }
        track.last_dts = Some(dts);
        track.packet_count += 1;
        Ok(true)
    }
}

fn disable(
    track: &mut TrackCopy,
    staging: &mut StagingDirectory,
    warnings: &mut Vec<String>,
    reason: &str,
) -> Result<()> {
    if let Some(muxer) = track.muxer.take() {
        warnings.push(format!("Continuous {} unavailable: {reason}; every original packet is preserved in the metadata archive.", muxer.relative.display()));
        muxer.discard(MuxDestination::Continuous(staging))?;
    }
    Ok(())
}

fn validate_time_base(time_base: ffmpeg::Rational) -> Result<()> {
    if time_base.numerator() <= 0 || time_base.denominator() <= 0 {
        Err(Error::InvalidMedia(
            "continuous stream requires positive time bases".into(),
        ))
    } else {
        Ok(())
    }
}

fn duration_ticks(duration: Duration, time_base: ffmpeg::Rational) -> Result<i64> {
    let nanos = i64::try_from(duration.as_nanos())
        .map_err(|_| Error::InvalidMedia("recording duration exceeds timestamp range".into()))?;
    Ok(nanos.rescale((1, 1_000_000_000), time_base))
}

fn codec_signature(stream: &ffmpeg::Stream<'_>) -> Result<Value> {
    let parameters = stream.parameters();
    // SAFETY: only read scalar fields and a bounded extradata slice while the
    // live input owns its codec parameters and channel layout.
    unsafe {
        let p = &*parameters.as_ptr();
        let size = usize::try_from(p.extradata_size)
            .map_err(|_| Error::InvalidMedia("negative extradata size".into()))?;
        Ok(json!({
            "codec": p.codec_id as i32, "format": p.format,
            "width": p.width, "height": p.height, "profile": p.profile,
            "sample_rate": p.sample_rate, "channels": channel_layout(&p.ch_layout)?,
            "bits_per_coded_sample": p.bits_per_coded_sample,
            "bits_per_raw_sample": p.bits_per_raw_sample,
            "color_range": p.color_range as i32, "color_primaries": p.color_primaries as i32,
            "color_transfer": p.color_trc as i32, "color_space": p.color_space as i32,
            "extradata": hex(checked_bytes(p.extradata, size, MAX_PACKET_BYTES)?),
        }))
    }
}
