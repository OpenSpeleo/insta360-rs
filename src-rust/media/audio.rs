//! Original audio packets in the same timestamp space as the stitched video.

use crate::{stream::AudioRole, Error, RecordingSequence, Result};
use ffmpeg::util::mathematics::rescale::Rescale;
use ffmpeg_next as ffmpeg;
use std::time::Duration;

pub(super) struct AudioTrack {
    pub source_index: usize,
    pub time_base: ffmpeg::Rational,
    pub parameters: ffmpeg::codec::Parameters,
    metadata: ffmpeg::Dictionary<'static>,
    role: AudioRole,
}

pub(super) struct AudioChapter {
    pub tracks: Vec<AudioTrack>,
    video_origin: (i64, ffmpeg::Rational),
    first_frame: (i64, ffmpeg::Rational),
    start: Duration,
    duration: Duration,
}

pub(super) struct AudioLayout {
    pub chapters: Vec<AudioChapter>,
}

impl AudioLayout {
    pub fn inspect(sequence: &RecordingSequence) -> Result<Self> {
        let mut chapters: Vec<AudioChapter> = Vec::with_capacity(sequence.chapters.len());
        for chapter in &sequence.chapters {
            let inputs = chapter.inputs.open_media_inputs()?;
            let video = inputs[0]
                .streams()
                .find(|stream| stream.parameters().medium() == ffmpeg::media::Type::Video)
                .ok_or_else(|| {
                    Error::InvalidMedia("recording chapter has no video stream".into())
                })?;
            let base = video.time_base();
            if base.numerator() <= 0 || base.denominator() <= 0 {
                return Err(Error::InvalidMedia("invalid video time base".into()));
            }
            let video_origin = (
                if video.start_time() == ffmpeg::ffi::AV_NOPTS_VALUE {
                    0
                } else {
                    video.start_time()
                },
                base,
            );
            let mut tracks = Vec::new();
            let mut stream_offset = 0;
            for input in &inputs {
                for stream in input
                    .streams()
                    .filter(|stream| stream.parameters().medium() == ffmpeg::media::Type::Audio)
                {
                    let parameters = stream.parameters().clone();
                    if !matches!(
                        parameters.id(),
                        ffmpeg::codec::Id::AAC | ffmpeg::codec::Id::ALAC
                    ) {
                        return Err(Error::MissingCapability(format!(
                            "original {} audio cannot currently be copied into stitched MP4; disable original audio",
                            parameters.id().name()
                        )));
                    }
                    if stream.time_base().numerator() <= 0 || stream.time_base().denominator() <= 0
                    {
                        return Err(Error::InvalidMedia(
                            "audio stream has an invalid time base".into(),
                        ));
                    }
                    tracks.push(AudioTrack {
                        source_index: stream_offset + stream.index(),
                        time_base: stream.time_base(),
                        parameters,
                        metadata: if chapters.is_empty() {
                            copy_tags(&stream)?
                        } else {
                            ffmpeg::Dictionary::new()
                        },
                        role: AudioRole::read(&stream),
                    });
                }
                stream_offset += input.nb_streams() as usize;
            }
            if let Some(first) = chapters.first() {
                if tracks.len() != first.tracks.len()
                    || tracks
                        .iter()
                        .zip(&first.tracks)
                        .any(|(a, b)| a.role != b.role || !compatible(&a.parameters, &b.parameters))
                {
                    return Err(Error::MissingCapability("audio track configuration changes between recording chapters; disable original audio".into()));
                }
            }
            chapters.push(AudioChapter {
                tracks,
                video_origin,
                first_frame: video_origin,
                start: chapter.timeline_start,
                duration: chapter.duration,
            });
        }
        Ok(Self { chapters })
    }

    /// The first retained video pair can fall in the following chapter.
    /// Ignore any queued audio from the chapter the trim skipped over.
    pub fn select_start(&mut self, pair: &crate::FramePair) {
        let (earlier, current) = self.chapters.split_at_mut(pair.chapter_index);
        for chapter in earlier {
            chapter.duration = Duration::ZERO;
        }
        current[0].first_frame = (pair.a_pts, pair.a_time_base);
    }

    pub fn track_count(&self) -> usize {
        self.chapters
            .first()
            .map_or(0, |chapter| chapter.tracks.len())
    }

    pub fn add_output_streams(
        &self,
        output: &mut ffmpeg::format::context::Output,
    ) -> Result<Vec<usize>> {
        let mut indices = Vec::new();
        let Some(chapter) = self.chapters.first() else {
            return Ok(indices);
        };
        for track in &chapter.tracks {
            let mut stream = output
                .add_stream(None::<ffmpeg::Codec>)
                .map_err(|error| Error::Media(format!("adding copied audio stream: {error}")))?;
            stream.set_parameters(track.parameters.clone());
            stream.set_time_base(track.time_base);
            stream.set_metadata(track.metadata.clone());
            // SAFETY: this output exclusively owns its new stream and codec
            // parameters. Source-specific codec tags must not leak into MP4.
            unsafe {
                (*(*stream.as_mut_ptr()).codecpar).codec_tag = 0;
                (*stream.as_mut_ptr()).disposition = track.role.disposition;
            }
            indices.push(stream.index());
        }
        Ok(indices)
    }
}

// Copy the first chapter's output tags without interpreting them as UTF-8.
fn copy_tags(stream: &ffmpeg::Stream<'_>) -> Result<ffmpeg::Dictionary<'static>> {
    let mut tags = std::ptr::null_mut();
    // SAFETY: av_dict_copy duplicates the live stream's tags. The owned
    // dictionary also frees any partial copy on error.
    unsafe {
        let status = ffmpeg::ffi::av_dict_copy(&mut tags, stream.metadata().as_ptr(), 0);
        let tags = ffmpeg::Dictionary::own(tags);
        if status < 0 {
            return Err(Error::Media(format!(
                "copying audio tags: {}",
                ffmpeg::Error::from(status)
            )));
        }
        Ok(tags)
    }
}

fn compatible(a: &ffmpeg::codec::Parameters, b: &ffmpeg::codec::Parameters) -> bool {
    // SAFETY: both parameter blocks and their extradata live for this borrow.
    // A malformed extradata length is rejected rather than dereferenced.
    unsafe {
        let a = &*a.as_ptr();
        let b = &*b.as_ptr();
        if a.codec_id != b.codec_id
            || a.format != b.format
            || a.sample_rate != b.sample_rate
            || a.profile != b.profile
            || a.extradata_size < 0
            || b.extradata_size < 0
            || a.extradata_size != b.extradata_size
            || ffmpeg::ffi::av_channel_layout_compare(&a.ch_layout, &b.ch_layout) != 0
        {
            return false;
        }
        if a.extradata_size == 0 {
            return true;
        }
        if a.extradata.is_null() || b.extradata.is_null() {
            return false;
        }
        std::slice::from_raw_parts(a.extradata, a.extradata_size as usize)
            == std::slice::from_raw_parts(b.extradata, b.extradata_size as usize)
    }
}

/// Rebase original packet timing using the video origin, keeping only complete
/// compressed packets inside the selected interval. No sample data is changed.
pub(super) fn prepare_packet(
    chapter: &AudioChapter,
    packet: &mut ffmpeg::Packet,
    output_time_base: ffmpeg::Rational,
    output_index: usize,
    origin_micros: i64,
    end: Duration,
) -> Result<bool> {
    let track = chapter
        .tracks
        .iter()
        .find(|track| track.source_index == packet.stream())
        .ok_or_else(|| {
            Error::InvalidMedia("audio packet refers to an unknown source track".into())
        })?;
    if packet.is_corrupt() {
        return Err(Error::InvalidMedia("copied audio packet is corrupt".into()));
    }
    let pts = packet
        .pts()
        .ok_or_else(|| Error::InvalidMedia("audio copy requires presentation timestamps".into()))?;
    let dts = packet
        .dts()
        .ok_or_else(|| Error::InvalidMedia("audio copy requires decoding timestamps".into()))?;
    if packet.duration() <= 0 {
        return Err(Error::InvalidMedia(
            "audio copy requires positive packet durations".into(),
        ));
    }
    let packet_end = pts
        .checked_add(packet.duration())
        .ok_or_else(|| Error::InvalidMedia("audio timestamp overflow".into()))?;
    let elapsed = end.saturating_sub(chapter.start).min(chapter.duration);
    if elapsed.is_zero()
        || after(chapter.first_frame, (pts, track.time_base), Duration::ZERO)
        || after((packet_end, track.time_base), chapter.video_origin, elapsed)
    {
        return Ok(false);
    }
    // Only the MP4 rebasing offset uses the output video clock.
    let (video_pts, video_base) = chapter.video_origin;
    let shift = i64::try_from(chapter.start.as_micros())
        .ok()
        .and_then(|start| start.checked_sub(video_pts.rescale(video_base, (1, 1_000_000))))
        .ok_or_else(|| Error::InvalidMedia("audio timestamp overflow".into()))?;
    let shift = shift
        .checked_sub(origin_micros)
        .ok_or_else(|| Error::InvalidMedia("audio timestamp overflow".into()))?
        .rescale(
            ffmpeg::util::mathematics::rescale::TIME_BASE,
            output_time_base,
        );
    let rebased = |value: i64| {
        value
            .rescale(track.time_base, output_time_base)
            .checked_add(shift)
            .ok_or_else(|| Error::InvalidMedia("audio timestamp overflow".into()))
    };
    packet.set_pts(Some(rebased(pts)?));
    packet.set_dts(Some(rebased(dts)?));
    packet.set_duration(packet.duration().rescale(track.time_base, output_time_base));
    packet.set_position(-1);
    packet.set_stream(output_index);
    Ok(true)
}

/// Compare two native clocks without rounding either endpoint. Split whole
/// seconds from the fraction so even two i32 denominators fit in i128.
fn after(
    (pts, base): (i64, ffmpeg::Rational),
    (origin, clock): (i64, ffmpeg::Rational),
    elapsed: Duration,
) -> bool {
    let a = i128::from(base.denominator());
    let b = i128::from(clock.denominator());
    let delta = i128::from(pts) * i128::from(base.numerator()) * b
        - i128::from(origin) * i128::from(clock.numerator()) * a;
    let limit = i128::from(elapsed.as_secs()) * a * b
        + i128::from(elapsed.subsec_nanos()) * a * b / 1_000_000_000;
    delta > limit
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chapter() -> AudioChapter {
        AudioChapter {
            tracks: vec![AudioTrack {
                source_index: 2,
                time_base: (1, 48_000).into(),
                parameters: ffmpeg::codec::Parameters::new(),
                metadata: ffmpeg::Dictionary::new(),
                role: AudioRole::default(),
            }],
            video_origin: (2_000, (1, 1_000).into()),
            first_frame: (2_000, (1, 1_000).into()),
            start: Duration::from_secs(5),
            duration: Duration::from_secs(1),
        }
    }

    fn packet(pts: i64) -> ffmpeg::Packet {
        let mut packet = ffmpeg::Packet::copy(b"unchanged compressed audio bytes");
        packet.set_stream(2);
        packet.set_pts(Some(pts));
        packet.set_dts(Some(pts));
        packet.set_duration(1024);
        packet
    }

    #[test]
    fn copied_payload_and_av_offset_survive_shared_origin_and_time_base_conversion() {
        let mut packet = packet(100_800); // 100 ms after the chapter's video start.
        assert!(prepare_packet(
            &chapter(),
            &mut packet,
            (1, 96_000).into(),
            1,
            5_000_000,
            Duration::from_secs(6)
        )
        .unwrap());
        assert_eq!(packet.data().unwrap(), b"unchanged compressed audio bytes");
        assert_eq!(packet.pts(), Some(9600));
        assert_eq!(packet.dts(), Some(9600));
        assert_eq!(packet.duration(), 2048);
        assert_eq!(packet.stream(), 1);
    }

    #[test]
    fn cuts_only_keep_complete_packets_and_do_not_shift_audio_independently() {
        let mut chapter = chapter();
        chapter.first_frame.0 = 2_110;
        let mut leading = packet(100_800);
        assert!(!prepare_packet(
            &chapter,
            &mut leading,
            (1, 48_000).into(),
            1,
            5_110_000,
            Duration::from_secs(6)
        )
        .unwrap());
        chapter.first_frame.0 = 2_000;
        let mut trailing = packet(100_800);
        assert!(!prepare_packet(
            &chapter,
            &mut trailing,
            (1, 48_000).into(),
            1,
            5_000_000,
            Duration::from_millis(5_110)
        )
        .unwrap());
        chapter.first_frame.0 = 2_110;
        let mut included = packet(101_824);
        assert!(prepare_packet(
            &chapter,
            &mut included,
            (1, 48_000).into(),
            1,
            5_110_000,
            Duration::from_secs(6)
        )
        .unwrap());
        assert_eq!(included.pts(), Some(544));
    }

    #[test]
    fn fractional_starts_and_chapter_ends_use_native_audio_ticks() {
        let mut chapter = chapter();
        let clock = (1, 48_000).into();
        let end = Duration::from_secs(6);
        // The packet and video frame coincide at 2.142666… seconds.
        chapter.first_frame = (6_428, (1, 3_000).into());
        let mut aligned = packet(102_848);
        assert!(prepare_packet(&chapter, &mut aligned, clock, 1, 5_142_667, end).unwrap());
        assert_eq!(aligned.pts(), Some(0));
        // The same packet now starts a fraction of a microsecond too soon.
        chapter.first_frame = (2_142_667, (1, 1_000_000).into());
        assert!(!prepare_packet(&chapter, &mut packet(102_848), clock, 1, 5_142_667, end).unwrap());

        chapter.first_frame = chapter.video_origin;
        for (nanos, keep) in [(121_333_333, false), (121_333_334, true)] {
            chapter.duration = Duration::from_nanos(nanos);
            assert_eq!(
                prepare_packet(&chapter, &mut packet(100_800), clock, 1, 5_000_000, end).unwrap(),
                keep
            );
        }
    }

    #[test]
    fn missing_timing_corruption_and_overflow_fail_instead_of_guessing() {
        let chapter = chapter();
        let mut no_pts = packet(100_800);
        no_pts.set_pts(None);
        let mut no_dts = packet(100_800);
        no_dts.set_dts(None);
        let mut no_duration = packet(100_800);
        no_duration.set_duration(0);
        let mut corrupt = packet(100_800);
        corrupt.set_flags(ffmpeg::packet::Flags::CORRUPT);
        for mut packet in [no_pts, no_dts, no_duration, corrupt, packet(i64::MAX)] {
            assert!(prepare_packet(
                &chapter,
                &mut packet,
                (1, 48_000).into(),
                1,
                5_000_000,
                Duration::from_secs(6)
            )
            .is_err());
        }
    }
}
