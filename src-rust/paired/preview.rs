//! Random-access native previews: one persistent demuxer/decoder worker per lens.
//!
//! Export decoding remains a single demux pass. Scrubbing has a different access
//! pattern: keeping each lens on its own worker lets the codec and seek work run
//! concurrently without buffering an entire GOP of full-resolution frame pairs.

use std::num::NonZeroU32;
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};

use super::*;

/// Hardware decoder policy for exact native preview frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PreviewAcceleration {
    /// Use a supported hardware device, with portable software fallback.
    #[default]
    Auto,
    /// Decode in software; useful for deterministic reference comparisons.
    Software,
}

/// Selects a forward preview sample before copying hardware pixels to host memory.
/// Every decoded pair is still checked for exact lens synchronization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewSelection {
    /// Advance by this many actual pairs, preserving the final pair at EOF.
    pub advance: NonZeroU32,
    /// Then advance until this recording time, preserving the final pair at EOF.
    /// Compare the source presentation ticks before rounding for display.
    pub not_before: Option<Duration>,
}

impl Default for PreviewSelection {
    fn default() -> Self {
        Self {
            advance: NonZeroU32::MIN,
            not_before: None,
        }
    }
}

/// Cumulative reader diagnostics. These counters never change selection policy.
/// Codec preroll is excluded. Prefetch work appears only when its worker replies
/// are consumed or drained; discarded prefetch does not increment validated pairs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreviewDecodeStats {
    pub validated_pairs: u64,
    /// Selected pairs returned with CPU-readable pixels.
    pub materialized_pairs: u64,
    /// Completed eager-prefetch pairs consumed or drained, including those later discarded.
    pub speculative_pairs: u64,
    /// Hardware frames submitted for a host transfer. A failed
    /// attempt may recover by decoding that exact frame in software.
    pub hardware_transfer_attempts: u64,
}

/// Native pixels cannot leave the reader until the selected pair is materialized.
struct NativePair {
    pair: FramePair,
    origins: Option<[i64; 2]>,
}

#[derive(Clone)]
struct Chapter {
    skip_damaged_gops: bool,
    inputs: crate::InputSet,
    layout: DecodedLayout,
    start: Duration,
    duration: Duration,
}

#[derive(Clone)]
struct ReadRequest {
    chapter: usize,
    time: Option<Duration>,
    cancel: Arc<AtomicBool>,
    eager: bool,
}

struct LensFrame {
    frame: ffmpeg::frame::Video,
    time_base: ffmpeg::Rational,
    origin_pts: i64,
}

struct LensRead {
    frame: Option<LensFrame>,
    skipped_damage: bool,
}

struct WorkerReply {
    result: Result<LensRead>,
    hardware_transfer_attempts: u64,
}

enum WorkerRequest {
    Read(ReadRequest),
    Materialize {
        chapter: usize,
        cancel: Arc<AtomicBool>,
        frame: LensFrame,
    },
}

struct Worker {
    sender: Option<mpsc::SyncSender<WorkerRequest>>,
    receiver: mpsc::Receiver<WorkerReply>,
    thread: Option<JoinHandle<()>>,
}

fn receive_lens(worker: &Worker, index: usize, stats: &mut PreviewDecodeStats) -> Result<LensRead> {
    let reply = worker
        .receiver
        .recv()
        .map_err(|_| invalid(format!("camera {index} preview worker stopped")))?;
    stats.hardware_transfer_attempts = stats
        .hardware_transfer_attempts
        .saturating_add(reply.hardware_transfer_attempts);
    reply.result
}

fn receive_lenses(
    workers: &[Worker; 2],
    stats: &mut PreviewDecodeStats,
    speculative: bool,
) -> [Result<LensRead>; 2] {
    // Never short-circuit: the other reply belongs to this request even on error.
    let results: [Result<LensRead>; 2] =
        std::array::from_fn(|index| receive_lens(&workers[index], index, stats));
    if speculative
        && results
            .iter()
            .all(|result| result.as_ref().is_ok_and(|read| read.frame.is_some()))
    {
        stats.speculative_pairs = stats.speculative_pairs.saturating_add(1);
    }
    results
}

fn request_lenses(
    workers: &[Worker; 2],
    request: ReadRequest,
    stats: &mut PreviewDecodeStats,
) -> Result<()> {
    request_workers(
        workers,
        [
            WorkerRequest::Read(request.clone()),
            WorkerRequest::Read(request),
        ],
        stats,
    )
}

fn request_workers(
    workers: &[Worker; 2],
    requests: [WorkerRequest; 2],
    stats: &mut PreviewDecodeStats,
) -> Result<()> {
    for (index, (worker, request)) in workers.iter().zip(requests).enumerate() {
        let sent = worker
            .sender
            .as_ref()
            .ok_or_else(|| invalid("preview worker stopped"))
            .and_then(|sender| {
                sender
                    .send(request)
                    .map_err(|_| invalid("preview worker stopped"))
            });
        if let Err(error) = sent {
            // Account for and drain A even when only that lens accepted the request.
            for (started_index, started) in workers[..index].iter().enumerate() {
                let _ = receive_lens(started, started_index, stats);
            }
            return Err(error);
        }
    }
    Ok(())
}

impl Worker {
    fn spawn(
        chapters: Arc<Vec<Chapter>>,
        camera: usize,
        acceleration: PreviewAcceleration,
    ) -> Result<Self> {
        let (sender, requests) = mpsc::sync_channel::<WorkerRequest>(1);
        let (results, receiver) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name(format!(
                "insv-preview-{}",
                if camera == 0 { "A" } else { "B" }
            ))
            .spawn(move || {
                let mut worker = LensWorker {
                    chapters,
                    camera,
                    acceleration,
                    session: None,
                    hardware_transfer_attempts: 0,
                };
                while let Ok(request) = requests.recv() {
                    let before = worker.hardware_transfer_attempts;
                    let result = match request {
                        WorkerRequest::Read(request) => worker.read(request),
                        WorkerRequest::Materialize {
                            chapter,
                            cancel,
                            frame,
                        } => worker.materialize(chapter, frame, &cancel),
                    };
                    if result.is_err() {
                        // A failed/cancelled decoder is never reused with uncertain state.
                        worker.session = None;
                    }
                    if results
                        .send(WorkerReply {
                            result: result.map(|frame| LensRead {
                                frame,
                                skipped_damage: worker.session.as_mut().is_some_and(
                                    |(_, reader)| std::mem::take(&mut reader.skipped_damage),
                                ),
                            }),
                            hardware_transfer_attempts: worker
                                .hardware_transfer_attempts
                                .saturating_sub(before),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|error| invalid(format!("cannot start lens preview worker: {error}")))?;
        Ok(Self {
            sender: Some(sender),
            receiver,
            thread: Some(thread),
        })
    }
}

/// Decoder policy and transfer recovery stay on the lens's original worker.
struct LensWorker {
    chapters: Arc<Vec<Chapter>>,
    camera: usize,
    acceleration: PreviewAcceleration,
    session: Option<(usize, LensReader)>,
    hardware_transfer_attempts: u64,
}

impl LensWorker {
    fn read(&mut self, request: ReadRequest) -> Result<Option<LensFrame>> {
        let resume_after = self.session.as_ref().and_then(|(chapter, reader)| {
            (*chapter == request.chapter)
                .then_some(reader.last_pts)
                .flatten()
        });
        let mut result = (|| {
            check_cancel(&request.cancel)?;
            if self
                .session
                .as_ref()
                .is_none_or(|(index, _)| *index != request.chapter)
            {
                self.session = Some((
                    request.chapter,
                    LensReader::open(
                        &self.chapters[request.chapter],
                        self.camera,
                        self.acceleration,
                    )?,
                ));
            }
            self.session
                .as_mut()
                .expect("preview decoder opened")
                .1
                .read_frame(request.time, None, &request.cancel)
        })();
        if matches!(result, Err(Error::Media(_))) && self.acceleration == PreviewAcceleration::Auto
        {
            // A device can initialize even when this codec/profile cannot decode.
            self.acceleration = PreviewAcceleration::Software;
            self.session = None;
            result = (|| {
                check_cancel(&request.cancel)?;
                let mut reader = LensReader::open(
                    &self.chapters[request.chapter],
                    self.camera,
                    self.acceleration,
                )?;
                let after = request.time.is_none().then_some(resume_after).flatten();
                if let Some(pts) = after {
                    reader.seek(pts.rescale(reader.time_base, (1, 1_000_000)))?;
                }
                let frame = reader.read_frame(request.time, after, &request.cancel)?;
                self.session = Some((request.chapter, reader));
                Ok(frame)
            })();
        }
        match result? {
            Some(frame) if request.eager => {
                self.materialize(request.chapter, frame, &request.cancel)
            }
            frame => Ok(frame),
        }
    }

    fn materialize(
        &mut self,
        chapter: usize,
        frame: LensFrame,
        cancel: &AtomicBool,
    ) -> Result<Option<LensFrame>> {
        check_cancel(cancel)?;
        let pts = frame
            .frame
            .pts()
            .ok_or_else(|| invalid("preview timestamp missing before transfer"))?;
        let time_base = frame.time_base;
        let origin_pts = frame.origin_pts;
        if is_hardware_frame(&frame.frame)? {
            self.hardware_transfer_attempts = self.hardware_transfer_attempts.saturating_add(1);
        }
        match transfer_native_frame(frame.frame) {
            Ok(frame) => {
                check_cancel(cancel)?;
                Ok(Some(LensFrame {
                    frame,
                    time_base,
                    origin_pts,
                }))
            }
            Err(Error::Media(_)) => self
                .recover_software_frame(chapter, pts, time_base, origin_pts, cancel)
                .map(Some),
            Err(error) => Err(error),
        }
    }

    fn recover_software_frame(
        &mut self,
        chapter: usize,
        pts: i64,
        time_base: ffmpeg::Rational,
        origin_pts: i64,
        cancel: &AtomicBool,
    ) -> Result<LensFrame> {
        // A retained native candidate can outlive a later decoder's
        // switch to software. Transfer failure still retries its exact PTS.
        self.acceleration = PreviewAcceleration::Software;
        self.session = None;
        check_cancel(cancel)?;
        let mut reader = LensReader::open(&self.chapters[chapter], self.camera, self.acceleration)?;
        if reader.time_base != time_base || reader.origin_pts != origin_pts {
            return Err(invalid(
                "software retry changed the native presentation clock",
            ));
        }
        reader.seek(pts.rescale(time_base, (1, 1_000_000)))?;
        // Filter by the native integer PTS, never a rounded seek target.
        let after = pts
            .checked_sub(1)
            .ok_or_else(|| invalid("preview timestamp underflow"))?;
        let restored = reader
            .read_frame(None, Some(after), cancel)?
            .ok_or_else(|| invalid("software retry lost the selected preview frame"))?;
        if restored.frame.pts() != Some(pts) {
            return Err(invalid("software retry changed the selected preview frame"));
        }
        self.session = Some((chapter, reader));
        Ok(restored)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Reusable random-access and sequential reader with bounded native decoding.
/// Separate lenses use concurrent workers. Packed sources share one persistent
/// software decoder so each packed picture is decoded only once.
///
/// Each request returns source-resolution original frames, matched using exact
/// rational PTS. No proxies, frame-number estimates, or rounded time joins occur.
/// At most one request and one output per lens are queued. Failed reads reset
/// that lens session, and dropping the reader joins any worker threads.
pub struct PairedPreviewReader {
    chapters: Arc<Vec<Chapter>>,
    backend: PreviewBackend,
    cursor: usize,
    pending: Option<ReadRequest>,
    stats: PreviewDecodeStats,
}

enum PreviewBackend {
    Lenses([Worker; 2]),
    Packed {
        sequence: RecordingSequence,
        reader: Option<Box<PairedReader>>,
    },
}

impl PairedPreviewReader {
    /// Prepares an inspected recording; opening media is lazy. Recordings with
    /// packed chapters use the serial software path for every request.
    pub fn new(sequence: &RecordingSequence, acceleration: PreviewAcceleration) -> Result<Self> {
        Self::with_damage_policy(sequence, acceleration, false)
    }

    /// Opens an interactive preview. After an invalid video packet, skip dependent
    /// pictures until random access resumes. Only equal-PTS, intact pairs are presented.
    /// Use `new` for operations that require every requested source frame.
    pub fn for_playback(
        sequence: &RecordingSequence,
        acceleration: PreviewAcceleration,
    ) -> Result<Self> {
        Self::with_damage_policy(sequence, acceleration, true)
    }

    fn with_damage_policy(
        sequence: &RecordingSequence,
        acceleration: PreviewAcceleration,
        skip_damaged_gops: bool,
    ) -> Result<Self> {
        ffmpeg::init().map_err(media)?;
        let chapters = sequence
            .chapters
            .iter()
            .map(|chapter| {
                Ok(Chapter {
                    skip_damaged_gops,
                    inputs: chapter.inputs.clone(),
                    layout: DecodedLayout::inspect(chapter)?,
                    start: chapter.timeline_start,
                    duration: chapter.duration,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let chapters = Arc::new(chapters);
        let backend = if chapters
            .iter()
            .any(|chapter| chapter.layout.packed.is_some())
        {
            PreviewBackend::Packed {
                sequence: sequence.clone(),
                reader: None,
            }
        } else {
            PreviewBackend::Lenses([
                Worker::spawn(chapters.clone(), 0, acceleration)?,
                Worker::spawn(chapters.clone(), 1, acceleration)?,
            ])
        };
        Ok(Self {
            chapters,
            backend,
            cursor: 0,
            pending: None,
            stats: PreviewDecodeStats::default(),
        })
    }

    /// Returns the first simultaneous native pair at or after recording time.
    pub fn frame_at(&mut self, time: Duration, cancel: Arc<AtomicBool>) -> Result<FramePair> {
        self.seek_pair(time, cancel)?
            .ok_or_else(|| invalid("no paired frame at this time"))
    }

    /// Seeks to the first pair at or after time, returning `None` after the final
    /// sample. Decode failures remain errors so callers can distinguish EOF.
    pub fn seek_pair(
        &mut self,
        time: Duration,
        cancel: Arc<AtomicBool>,
    ) -> Result<Option<FramePair>> {
        let pair = self.read_native_pair(Some(time), cancel.clone(), true)?;
        pair.map(|pair| self.materialize_pair(pair, &cancel))
            .transpose()
    }

    /// Seeks to the first pair at or after the requested time, or the last
    /// pair if the time falls after its presentation timestamp. An empty
    /// recording, a decoder failure or a cancelled seek remains an error.
    pub fn seek_pair_or_last(
        &mut self,
        time: Duration,
        cancel: Arc<AtomicBool>,
    ) -> Result<FramePair> {
        if let Some(pair) = self.seek_pair(time, cancel.clone())? {
            return Ok(pair);
        }
        // Exhaust the current chapter before opening an earlier original. The
        // mean sample interval is only a seek hint. Drain by native timestamps
        // and expand the search only on clean EOF, including for sparse video.
        for chapter in self.chapters.clone().iter().rev() {
            let end = time.saturating_sub(chapter.start).min(chapter.duration);
            if end.is_zero() {
                continue;
            }
            let mut distance = chapter
                .inputs
                .primary_samples
                .and_then(|count| u32::try_from(count).ok())
                .and_then(|count| chapter.duration.checked_div(count))
                .unwrap_or_default()
                .saturating_add(Duration::from_micros(1));
            loop {
                let start = chapter.start + end.saturating_sub(distance);
                if let Some(mut last) = self.read_native_pair(Some(start), cancel.clone(), false)? {
                    while let Some(next) = self.read_native_pair(None, cancel.clone(), false)? {
                        last = next;
                    }
                    return self.materialize_pair(last, &cancel);
                }
                if start == chapter.start {
                    break;
                }
                distance = distance.saturating_mul(2);
            }
        }
        Err(invalid("the recording contains no paired frames"))
    }

    /// Reposition at a previously displayed pair, leaving its immediate successor
    /// ready for playback. Rounded display time is only a seek hint.
    pub fn seek_exact_pair(
        &mut self,
        target: &FramePair,
        cancel: Arc<AtomicBool>,
    ) -> Result<FramePair> {
        let chapter = self
            .chapters
            .get(target.chapter_index)
            .ok_or_else(|| invalid("pair chapter is outside the recording"))?;
        target.identity().validate_clock()?;
        let hint = Duration::from_micros(target.timestamp_micros.saturating_sub(1).max(0) as u64);
        let mut next = self.seek_pair(hint.max(chapter.start), cancel.clone())?;
        while let Some(pair) = next {
            if pair.identity() == target.identity() {
                return Ok(pair);
            }
            if pair.chapter_index != target.chapter_index
                || compare_pts(
                    pair.a_pts,
                    pair.a_time_base,
                    target.a_pts,
                    target.a_time_base,
                ) >= 0
            {
                break;
            }
            next = self.next_pair(cancel.clone())?;
        }
        Err(invalid("the displayed pair no longer exists in the source"))
    }

    /// Reads the next exact pair without seeking or estimating frame duration.
    /// A new reader starts at the recording origin. After `frame_at`, reading
    /// continues with its immediate successor; EOF remains EOF until a new seek.
    pub fn next_pair(&mut self, cancel: Arc<AtomicBool>) -> Result<Option<FramePair>> {
        self.next_selected_pair(PreviewSelection::default(), cancel)
    }

    /// Selects forward by actual pairs and display time without downloading
    /// discarded hardware frames. A final candidate survives EOF; an initial
    /// EOF still returns None. Every skipped pair is synchronized and validated.
    /// One eager prefetched pair may already have been downloaded; additional
    /// catch-up candidates remain native until selection finishes.
    pub fn next_selected_pair(
        &mut self,
        selection: PreviewSelection,
        cancel: Arc<AtomicBool>,
    ) -> Result<Option<FramePair>> {
        self.select_pair(selection, u64::MAX, cancel)
    }

    /// Consumes at most `max_pairs` synchronized pairs to select one preview,
    /// counting the initial candidate. If cadence or the clock would consume more,
    /// returns the last candidate within the budget. A later call continues
    /// with its successor. At EOF the final pair is returned once.
    pub fn next_selected_pair_bounded(
        &mut self,
        selection: PreviewSelection,
        max_pairs: NonZeroU32,
        cancel: Arc<AtomicBool>,
    ) -> Result<Option<FramePair>> {
        self.select_pair(selection, u64::from(max_pairs.get()), cancel)
    }

    fn select_pair(
        &mut self,
        selection: PreviewSelection,
        max_pairs: u64,
        cancel: Arc<AtomicBool>,
    ) -> Result<Option<FramePair>> {
        let eager = max_pairs == 1 || selection == PreviewSelection::default();
        let Some(mut candidate) = self.read_native_pair(None, cancel.clone(), eager)? else {
            return Ok(None);
        };
        for consumed in 1..max_pairs {
            let before_clock = selection.not_before.is_some_and(|time| {
                let pair = &candidate.pair;
                match (&self.backend, candidate.origins) {
                    (
                        PreviewBackend::Packed {
                            reader: Some(reader),
                            ..
                        },
                        _,
                    ) => reader.pair_before(pair, time),
                    (PreviewBackend::Lenses(_), Some(origins)) => time
                        .checked_sub(self.chapters[pair.chapter_index].start)
                        .is_some_and(|local| {
                            pts_before_time(pair.a_pts, origins[0], pair.a_time_base, local)
                        }),
                    _ => unreachable!("validated native pair has no decoder origin"),
                }
            });
            if consumed >= u64::from(selection.advance.get()) && !before_clock {
                break;
            }
            let Some(next) = self.read_native_pair(None, cancel.clone(), false)? else {
                break;
            };
            candidate = next;
        }
        self.materialize_pair(candidate, &cancel).map(Some)
    }

    pub fn decode_stats(&self) -> PreviewDecodeStats {
        self.stats
    }

    fn materialize_pair(
        &mut self,
        native: NativePair,
        cancel: &Arc<AtomicBool>,
    ) -> Result<FramePair> {
        check_cancel(cancel)?;
        let NativePair { pair, origins } = native;
        let transfers = [is_hardware_frame(&pair.a)?, is_hardware_frame(&pair.b)?];
        let pair = if transfers.iter().any(|&transfer| transfer) {
            let PreviewBackend::Lenses(workers) = &self.backend else {
                return Err(invalid("packed software decoder returned a hardware frame"));
            };
            let origins =
                origins.ok_or_else(|| invalid("native lens presentation origins missing"))?;
            let dimensions = [
                (pair.a.width(), pair.a.height()),
                (pair.b.width(), pair.b.height()),
            ];
            request_workers(
                workers,
                [
                    WorkerRequest::Materialize {
                        chapter: pair.chapter_index,
                        cancel: cancel.clone(),
                        frame: LensFrame {
                            frame: pair.a,
                            time_base: pair.a_time_base,
                            origin_pts: origins[0],
                        },
                    },
                    WorkerRequest::Materialize {
                        chapter: pair.chapter_index,
                        cancel: cancel.clone(),
                        frame: LensFrame {
                            frame: pair.b,
                            time_base: pair.b_time_base,
                            origin_pts: origins[1],
                        },
                    },
                ],
                &mut self.stats,
            )?;
            let [a, b] = receive_lenses(workers, &mut self.stats, false);
            let a = a?
                .frame
                .ok_or_else(|| invalid("selected camera A frame disappeared during transfer"))?;
            let b = b?
                .frame
                .ok_or_else(|| invalid("selected camera B frame disappeared during transfer"))?;
            if a.frame.pts() != Some(pair.a_pts)
                || b.frame.pts() != Some(pair.b_pts)
                || a.time_base != pair.a_time_base
                || b.time_base != pair.b_time_base
                || a.origin_pts != origins[0]
                || b.origin_pts != origins[1]
                || [
                    (a.frame.width(), a.frame.height()),
                    (b.frame.width(), b.frame.height()),
                ] != dimensions
            {
                return Err(invalid("host transfer changed the selected native pair"));
            }
            FramePair {
                a: a.frame,
                b: b.frame,
                ..pair
            }
        } else {
            pair
        };
        check_cancel(cancel)?;
        self.stats.materialized_pairs = self.stats.materialized_pairs.saturating_add(1);
        Ok(pair)
    }

    /// Starts one next-pair decode and host transfer while the caller processes
    /// the current pair. This bounded speculative copy preserves decode overlap.
    /// Repeated calls do not queue more work. `next_pair` consumes both replies;
    /// a seek discards them before changing position. The packed-source backend
    /// remains synchronous and treats this request as a no-op.
    pub fn prefetch_next(&mut self, cancel: Arc<AtomicBool>) -> Result<()> {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            self.discard_pending();
        }
        check_cancel(&cancel)?;
        if self.pending.is_some() || self.cursor >= self.chapters.len() {
            return Ok(());
        }
        if let PreviewBackend::Lenses(workers) = &self.backend {
            let request = ReadRequest {
                chapter: self.cursor,
                time: None,
                cancel,
                eager: true,
            };
            request_lenses(workers, request.clone(), &mut self.stats)?;
            self.pending = Some(request);
        }
        Ok(())
    }

    fn discard_pending(&mut self) {
        if self.pending.take().is_some() {
            if let PreviewBackend::Lenses(workers) = &self.backend {
                // A fresh seek can recover a cancelled or failed read. Its
                // replies must still leave the channels before that seek starts.
                let _ = receive_lenses(workers, &mut self.stats, true);
            }
        }
    }

    fn read_native_pair(
        &mut self,
        time: Option<Duration>,
        cancel: Arc<AtomicBool>,
        eager: bool,
    ) -> Result<Option<NativePair>> {
        if time.is_some() || cancel.load(std::sync::atomic::Ordering::Relaxed) {
            self.discard_pending();
        }
        check_cancel(&cancel)?;
        if time.is_some_and(|time| {
            self.chapters
                .last()
                .is_none_or(|chapter| time >= chapter.start + chapter.duration)
        }) {
            self.cursor = self.chapters.len();
            return Ok(None);
        }
        if time.is_some() {
            self.cursor = 0;
        }
        if self.cursor >= self.chapters.len() {
            return Ok(None);
        }
        let workers = match &mut self.backend {
            PreviewBackend::Packed { sequence, reader } => {
                if time.is_some() || reader.is_none() {
                    *reader = Some(Box::new(PairedReader::open(
                        sequence,
                        time.unwrap_or_default(),
                    )?));
                }
                let pair = reader
                    .as_mut()
                    .ok_or_else(|| invalid("packed decoder unavailable"))?
                    .next_pair(&cancel)?;
                if pair.is_some() {
                    self.stats.validated_pairs = self.stats.validated_pairs.saturating_add(1);
                }
                return Ok(pair.map(|pair| NativePair {
                    pair,
                    origins: None,
                }));
            }
            PreviewBackend::Lenses(workers) => workers,
        };
        let mut chapter_index = if let Some(time) = time {
            self.chapters
                .iter()
                .position(|chapter| {
                    time >= chapter.start && time < chapter.start + chapter.duration
                })
                .ok_or_else(|| invalid("preview time lies outside the recording"))?
        } else {
            self.cursor
        };
        if chapter_index >= self.chapters.len() {
            return Ok(None);
        }
        loop {
            let chapter = &self.chapters[chapter_index];
            let speculative = self.pending.is_some();
            let request = match self.pending.take() {
                Some(request) => request,
                None => {
                    let request = ReadRequest {
                        chapter: chapter_index,
                        time: time.map(|time| time.saturating_sub(chapter.start)),
                        cancel: cancel.clone(),
                        eager,
                    };
                    request_lenses(workers, request.clone(), &mut self.stats)?;
                    request
                }
            };
            let [a, b] = receive_lenses(workers, &mut self.stats, speculative);
            let [a, b] = [a?, b?];
            let recover = a.skipped_damage || b.skipped_damage;
            let mut lenses = [a.frame, b.frame];
            if recover {
                // One eye may lose an entire GOP while the other remains valid.
                // Consume the earlier eye until a real simultaneous pair exists.
                while let [Some(a), Some(b)] = &lenses {
                    let order = compare_pts(
                        a.frame
                            .pts()
                            .ok_or_else(|| invalid("camera A preview timestamp missing"))?,
                        a.time_base,
                        b.frame
                            .pts()
                            .ok_or_else(|| invalid("camera B preview timestamp missing"))?,
                        b.time_base,
                    );
                    if order == 0 {
                        break;
                    }
                    check_cancel(&cancel)?;
                    let earlier = usize::from(order > 0);
                    let next = ReadRequest {
                        time: None,
                        ..request.clone()
                    };
                    workers[earlier]
                        .sender
                        .as_ref()
                        .ok_or_else(|| invalid("preview worker stopped"))?
                        .send(WorkerRequest::Read(next))
                        .map_err(|_| invalid("preview worker stopped"))?;
                    lenses[earlier] =
                        receive_lens(&workers[earlier], earlier, &mut self.stats)?.frame;
                }
                if lenses.iter().any(Option::is_none) {
                    lenses = [None, None];
                }
            }
            let [a, b] = lenses;
            check_cancel(&request.cancel)?;
            check_cancel(&cancel)?;
            if request.chapter != chapter_index {
                return Err(invalid("prefetched pair belongs to another chapter"));
            }
            let (a, b) = match (a, b) {
                (Some(a), Some(b)) => (a, b),
                (None, None) if chapter_index + 1 < self.chapters.len() => {
                    chapter_index += 1;
                    continue;
                }
                (None, None) => {
                    self.cursor = self.chapters.len();
                    return Ok(None);
                }
                _ => return Err(invalid("chapter ended with an unmatched camera frame")),
            };
            let a_pts = a
                .frame
                .pts()
                .ok_or_else(|| invalid("camera A preview timestamp missing"))?;
            let b_pts = b
                .frame
                .pts()
                .ok_or_else(|| invalid("camera B preview timestamp missing"))?;
            if compare_pts(a_pts, a.time_base, b_pts, b.time_base) != 0
                || compare_pts(a.origin_pts, a.time_base, b.origin_pts, b.time_base) != 0
            {
                return Err(invalid("preview lens frames are not simultaneous"));
            }
            if a.frame.width() != b.frame.width() || a.frame.height() != b.frame.height() {
                return Err(invalid("paired camera dimensions differ"));
            }
            let source_timestamp_micros = a_pts.rescale(a.time_base, (1, 1_000_000));
            let timestamp_micros = micros(chapter.start)?
                .checked_add(relative_timestamp_micros(a_pts, a.origin_pts, a.time_base)?)
                .ok_or_else(|| invalid("preview timestamp overflow"))?;
            self.cursor = chapter_index;
            self.stats.validated_pairs = self.stats.validated_pairs.saturating_add(1);
            return Ok(Some(NativePair {
                origins: Some([a.origin_pts, b.origin_pts]),
                pair: FramePair {
                    a: a.frame,
                    b: b.frame,
                    a_pts,
                    b_pts,
                    a_time_base: a.time_base,
                    b_time_base: b.time_base,
                    chapter_index,
                    source_timestamp_micros,
                    timestamp_micros,
                },
            }));
        }
    }
}

impl Drop for PairedPreviewReader {
    fn drop(&mut self) {
        self.discard_pending();
    }
}

struct LensReader {
    skip_damaged_gops: bool,
    skipped_damage: bool,
    input: ffmpeg::format::context::Input,
    decoder: ffmpeg::codec::decoder::Video,
    index: usize,
    time_base: ffmpeg::Rational,
    origin_micros: i64,
    origin_pts: i64,
    last_pts: Option<i64>,
    interrupted: bool,
    eof: bool,
}

impl LensReader {
    fn open(chapter: &Chapter, camera: usize, acceleration: PreviewAcceleration) -> Result<Self> {
        let source = chapter.layout.lenses[camera];
        let input = chapter.inputs.open_media(source.input)?;
        let tracks = input
            .streams()
            .filter(|stream| stream.parameters().medium() == ffmpeg::media::Type::Video)
            .collect::<Vec<_>>();
        let expected = if chapter.inputs.paths().len() == 1 {
            2
        } else {
            1
        };
        if tracks.len() != expected {
            return Err(Error::MissingCapability(
                "preview input differs from the declared lens layout".into(),
            ));
        }
        let stream = &tracks[source.video];
        let time_base = stream.time_base();
        if time_base.numerator() <= 0
            || time_base.denominator() <= 0
            || stream.start_time() == ffmpeg::ffi::AV_NOPTS_VALUE
        {
            return Err(invalid(
                "video tracks do not declare a valid presentation origin",
            ));
        }
        let origin_pts = stream.start_time();
        let origin_micros = origin_pts.rescale(time_base, (1, 1_000_000));
        let index = stream.index();
        let recover = chapter.skip_damaged_gops && acceleration == PreviewAcceleration::Software;
        let decoder = Self::decoder(stream.parameters(), acceleration, recover)?;
        Ok(Self {
            // Give the portable decoder a chance to recover a hardware failure
            // at the same PTS before declaring any source pictures unusable.
            skip_damaged_gops: recover,
            skipped_damage: false,
            input,
            decoder,
            index,
            time_base,
            origin_micros,
            origin_pts,
            last_pts: None,
            interrupted: false,
            eof: false,
        })
    }

    fn decoder(
        parameters: ffmpeg::codec::Parameters,
        acceleration: PreviewAcceleration,
        recover: bool,
    ) -> Result<ffmpeg::codec::decoder::Video> {
        let mut context =
            ffmpeg::codec::context::Context::from_parameters(parameters).map_err(media)?;
        if acceleration == PreviewAcceleration::Auto {
            initialize_hardware(&mut context);
        }
        // Keep strict HEVC errors on the submitting decoder thread. FFmpeg's
        // threaded output can expose a concealed picture before a later error.
        context.set_threading(if recover {
            ffmpeg::codec::threading::Config::count(1)
        } else {
            ffmpeg::codec::threading::Config {
                kind: ffmpeg::codec::threading::Type::Frame,
                count: 4,
            }
        });
        unsafe {
            (*context.as_mut_ptr()).max_pixels = crate::stream::MAX_FRAME_PIXELS as i64;
        }
        crate::stream::checked_video_decoder(context)
            .video()
            .map_err(media)
    }

    fn discard_damaged_gop(&mut self) -> Result<()> {
        // Some HEVC decoders emit a concealed picture with the damaged packet's
        // PTS after avcodec_flush_buffers. Drop the entire codec context so
        // neither that picture nor its reference surfaces can be presented.
        let stream = self
            .input
            .stream(self.index)
            .ok_or_else(|| invalid("preview stream disappeared"))?;
        self.decoder = Self::decoder(stream.parameters(), PreviewAcceleration::Software, true)?;
        self.skipped_damage = true;
        Ok(())
    }

    fn read_frame(
        &mut self,
        time: Option<Duration>,
        after_pts: Option<i64>,
        cancel: &AtomicBool,
    ) -> Result<Option<LensFrame>> {
        // A failed read may have sought or discarded preroll before the first
        // decoded PTS. Only a completed read can justify a later seek shortcut.
        let interrupted = std::mem::replace(&mut self.interrupted, true);
        if let Some(time) = time {
            let target = self
                .origin_micros
                .checked_add(micros(time)?)
                .ok_or_else(|| invalid("preview time overflow"))?;
            let continue_forward = self.last_pts.is_some_and(|pts| {
                let last = pts.rescale(self.time_base, (1, 1_000_000));
                target > last && target <= last.saturating_add(100_000) && !self.eof
            });
            if interrupted || (!continue_forward && (self.last_pts.is_some() || !time.is_zero())) {
                self.seek(target)?;
            }
        }
        let mut need_keyframe = false;
        loop {
            check_cancel(cancel)?;
            let mut frame = ffmpeg::frame::Video::empty();
            match self.decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    let pts = frame.pts().ok_or_else(|| {
                        invalid("lens frame has no original presentation timestamp")
                    })?;
                    if frame.is_corrupt() || frame.has_decode_errors() {
                        if self.skip_damaged_gops {
                            self.discard_damaged_gop()?;
                            need_keyframe = true;
                            continue;
                        }
                        return Err(media(ffmpeg::Error::InvalidData));
                    }
                    if let Some(last) = self.last_pts.filter(|&last| pts <= last) {
                        return Err(invalid(format!("lens presentation timestamps are duplicated or nonmonotonic ({last} then {pts})")));
                    }
                    self.last_pts = Some(pts);
                    if time.is_some_and(|time| {
                        pts_before_time(pts, self.origin_pts, self.time_base, time)
                    }) || after_pts.is_some_and(|after| pts <= after)
                    {
                        continue;
                    }
                    self.interrupted = false;
                    return Ok(Some(LensFrame {
                        frame,
                        time_base: self.time_base,
                        origin_pts: self.origin_pts,
                    }));
                }
                Err(ffmpeg::Error::Eof) => return Ok(None),
                Err(ffmpeg::Error::InvalidData) if self.skip_damaged_gops => {
                    self.discard_damaged_gop()?;
                    need_keyframe = true;
                }
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::ffi::EAGAIN => {}
                Err(error) => return Err(media(error)),
            }
            loop {
                check_cancel(cancel)?;
                let mut packet = ffmpeg::Packet::empty();
                match packet.read(&mut self.input) {
                    Ok(()) => {
                        if packet.stream() != self.index {
                            continue;
                        }
                        if self.skip_damaged_gops && packet.is_corrupt() {
                            self.discard_damaged_gop()?;
                            need_keyframe = true;
                            continue;
                        }
                        if need_keyframe && !packet.is_key() {
                            continue;
                        }
                        need_keyframe = false;
                        // Non-reference pictures before the target cannot contribute
                        // pixels to that target or any later picture. Keep every
                        // reference picture and all pictures at/after target, using
                        // packet PTS (never DTS) so B-frame reordering stays exact.
                        let discard = if packet.pts().is_some_and(|pts| {
                            time.is_some_and(|time| {
                                pts_before_time(pts, self.origin_pts, self.time_base, time)
                            })
                        }) {
                            ffmpeg::Discard::NonReference
                        } else {
                            ffmpeg::Discard::None
                        };
                        self.decoder.skip_frame(discard);
                        match self.decoder.send_packet(&packet) {
                            Err(ffmpeg::Error::InvalidData) if self.skip_damaged_gops => {
                                self.discard_damaged_gop()?;
                                need_keyframe = true;
                                continue;
                            }
                            result => result.map_err(media)?,
                        }
                        break;
                    }
                    Err(ffmpeg::Error::Eof) => {
                        let io_error = unsafe {
                            let io = (*self.input.as_ptr()).pb;
                            if io.is_null() {
                                0
                            } else {
                                (*io).error
                            }
                        };
                        if io_error < 0 && io_error != ffmpeg::ffi::AVERROR_EOF {
                            return Err(media(ffmpeg::Error::from(io_error)));
                        }
                        self.decoder.send_eof().map_err(media)?;
                        self.eof = true;
                        break;
                    }
                    Err(error) => return Err(media(error)),
                }
            }
        }
    }

    fn seek(&mut self, target: i64) -> Result<()> {
        let stream = self
            .input
            .stream(self.index)
            .ok_or_else(|| invalid("preview stream disappeared"))?;
        let dts = target.rescale((1, 1_000_000), self.time_base);
        let mut anchor = self.origin_micros;
        // MP4 indexes are DTS. Only reordered streams need an additional GOP to
        // recover B frames preceding a key packet's presentation time.
        unsafe {
            let stream = stream.as_ptr().cast_mut();
            let mut entry = ffmpeg::ffi::avformat_index_get_entry_from_timestamp(
                stream,
                dts,
                ffmpeg::ffi::AVSEEK_FLAG_BACKWARD,
            );
            if !entry.is_null() && self.decoder.has_b_frames() {
                entry = ffmpeg::ffi::avformat_index_get_entry_from_timestamp(
                    stream,
                    (*entry).timestamp.saturating_sub(1),
                    ffmpeg::ffi::AVSEEK_FLAG_BACKWARD,
                );
            }
            if !entry.is_null() {
                anchor = (*entry)
                    .timestamp
                    .rescale(self.time_base, (1, 1_000_000))
                    .max(self.origin_micros);
            }
        }
        self.input
            .seek(anchor, ..anchor.saturating_add(1))
            .map_err(media)?;
        self.decoder.flush();
        self.last_pts = None;
        self.eof = false;
        Ok(())
    }
}

pub(super) fn initialize_hardware(context: &mut ffmpeg::codec::context::Context) -> bool {
    use ffmpeg::ffi::{AVHWDeviceType as Device, AVPixelFormat};
    // Each decoder owns its own device reference. The callback reads only its
    // codec context and the sentinel-terminated format list supplied by FFmpeg.
    unsafe extern "C" fn choose_format(
        context: *mut ffmpeg::ffi::AVCodecContext,
        formats: *const AVPixelFormat,
    ) -> AVPixelFormat {
        unsafe {
            let mut candidate = formats;
            let mut software = AVPixelFormat::AV_PIX_FMT_NONE;
            while *candidate != AVPixelFormat::AV_PIX_FMT_NONE {
                let descriptor = ffmpeg::ffi::av_pix_fmt_desc_get(*candidate);
                if !descriptor.is_null()
                    && (*descriptor).flags & ffmpeg::ffi::AV_PIX_FMT_FLAG_HWACCEL as u64 != 0
                {
                    if !(*context).hw_device_ctx.is_null() {
                        let device = (*(*context).hw_device_ctx)
                            .data
                            .cast::<ffmpeg::ffi::AVHWDeviceContext>();
                        let mut index = 0;
                        loop {
                            let config =
                                ffmpeg::ffi::avcodec_get_hw_config((*context).codec, index);
                            if config.is_null() {
                                break;
                            }
                            if (*config).device_type == (*device).type_
                                && (*config).pix_fmt == *candidate
                            {
                                return *candidate;
                            }
                            index += 1;
                        }
                    }
                } else if software == AVPixelFormat::AV_PIX_FMT_NONE {
                    software = *candidate;
                }
                candidate = candidate.add(1);
            }
            software
        }
    }
    let codec = unsafe { ffmpeg::ffi::avcodec_find_decoder((*context.as_ptr()).codec_id) };
    if codec.is_null() {
        return false;
    }
    for device in [
        Device::AV_HWDEVICE_TYPE_VIDEOTOOLBOX,
        Device::AV_HWDEVICE_TYPE_D3D11VA,
        Device::AV_HWDEVICE_TYPE_CUDA,
        Device::AV_HWDEVICE_TYPE_VAAPI,
    ] {
        if !crate::hardware::should_probe_decoder_device(context, device) {
            continue;
        }
        unsafe {
            let mut index = 0;
            let mut supported = false;
            loop {
                let config = ffmpeg::ffi::avcodec_get_hw_config(codec, index);
                if config.is_null() {
                    break;
                }
                if (*config).device_type == device
                    && (*config).methods
                        & ffmpeg::ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32
                        != 0
                {
                    supported = true;
                    break;
                }
                index += 1;
            }
            if !supported {
                continue;
            }
            let mut reference = std::ptr::null_mut();
            if ffmpeg::ffi::av_hwdevice_ctx_create(
                &mut reference,
                device,
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
            ) >= 0
                && !reference.is_null()
            {
                (*context.as_mut_ptr()).hw_device_ctx = reference;
                (*context.as_mut_ptr()).get_format = Some(choose_format);
                return true;
            }
            if !reference.is_null() {
                ffmpeg::ffi::av_buffer_unref(&mut reference);
            }
        }
    }
    false
}

pub(super) fn is_hardware_frame(frame: &ffmpeg::frame::Video) -> Result<bool> {
    // SAFETY: format is read from a live FFmpeg frame; descriptors are static.
    unsafe {
        let descriptor = ffmpeg::ffi::av_pix_fmt_desc_get(frame.format().into());
        if descriptor.is_null() {
            return Err(invalid("unknown decoded pixel format"));
        }
        Ok((*descriptor).flags & ffmpeg::ffi::AV_PIX_FMT_FLAG_HWACCEL as u64 != 0)
    }
}

pub(super) fn transfer_native_frame(frame: ffmpeg::frame::Video) -> Result<ffmpeg::frame::Video> {
    if !is_hardware_frame(&frame)? {
        return Ok(frame);
    }
    unsafe {
        let mut native = ffmpeg::frame::Video::empty();
        let result = ffmpeg::ffi::av_hwframe_transfer_data(native.as_mut_ptr(), frame.as_ptr(), 0);
        if result < 0 {
            return Err(media(ffmpeg::Error::from(result)));
        }
        let result = ffmpeg::ffi::av_frame_copy_props(native.as_mut_ptr(), frame.as_ptr());
        if result < 0 {
            return Err(media(ffmpeg::Error::from(result)));
        }
        Ok(native)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn videotoolbox_unsupported_mpeg4_does_not_install_hardware_context_or_callback() {
        // Do not assume all present or future Macs have identical capabilities.
        if crate::hardware::videotoolbox_decode_supported(ffmpeg::codec::Id::MPEG4, 0) {
            return;
        }
        ffmpeg::init().unwrap();
        let codec = ffmpeg::decoder::find(ffmpeg::codec::Id::MPEG4).unwrap();
        let mut context = ffmpeg::codec::context::Context::new_with_codec(codec);
        let callback = unsafe {
            (*context.as_ptr())
                .get_format
                .map(|callback| callback as *const ())
        };
        assert!(!initialize_hardware(&mut context));
        unsafe {
            assert!((*context.as_ptr()).hw_device_ctx.is_null());
            assert_eq!(
                (*context.as_ptr())
                    .get_format
                    .map(|callback| callback as *const ()),
                callback
            );
        }
    }

    fn two_track_media(dir: &std::path::Path) -> Arc<Vec<Chapter>> {
        ffmpeg::init().unwrap();
        let path = dir.join("transfer-recovery.insv");
        let output = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x64:rate=30:duration=1",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=64x64:rate=30:duration=1,hue=h=90",
                "-map",
                "0:v",
                "-map",
                "1:v",
                "-c:v",
                "mpeg4",
                "-g",
                "6",
                "-bf",
                "2",
                "-threads",
                "1",
                "-output_ts_offset",
                "0.067",
                "-f",
                "mp4",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Arc::new(vec![Chapter {
            skip_damaged_gops: false,
            inputs: crate::InputSet::new(vec![path]).unwrap(),
            layout: DecodedLayout {
                lenses: [
                    super::super::layout::LensSource { input: 0, video: 0 },
                    super::super::layout::LensSource { input: 0, video: 1 },
                ],
                packed: None,
            },
            start: Duration::ZERO,
            duration: Duration::from_secs(1),
        }])
    }

    #[test]
    fn interrupted_seek_before_first_picture_cannot_move_the_next_zero_seek() {
        let dir = tempfile::tempdir().unwrap();
        let chapters = two_track_media(dir.path());
        let active = AtomicBool::new(false);
        let cancelled = AtomicBool::new(true);
        let mut reader = LensReader::open(&chapters[0], 0, PreviewAcceleration::Software).unwrap();
        // Interruption at the first decoder cancellation check, after the
        // demuxer has repositioned but before receiving a single picture.
        assert!(matches!(
            reader.read_frame(Some(Duration::from_millis(800)), None, &cancelled),
            Err(Error::Cancelled)
        ));
        let first = reader
            .read_frame(Some(Duration::ZERO), None, &active)
            .unwrap()
            .unwrap();
        assert_eq!(first.frame.pts(), Some(reader.origin_pts));
        let next = reader.read_frame(None, None, &active).unwrap().unwrap();
        assert_eq!(
            relative_timestamp_micros(
                next.frame.pts().unwrap(),
                reader.origin_pts,
                reader.time_base
            )
            .unwrap(),
            33_333
        );
    }

    #[test]
    fn software_recovery_decodes_the_exact_retained_pts_and_successor_after_eof() {
        let dir = tempfile::tempdir().unwrap();
        let chapters = two_track_media(dir.path());
        let cancel = Arc::new(AtomicBool::new(false));
        let mut reference =
            LensReader::open(&chapters[0], 0, PreviewAcceleration::Software).unwrap();
        let mut frames = Vec::new();
        while let Some(frame) = reference.read_frame(None, None, &cancel).unwrap() {
            frames.push(frame);
        }
        assert_eq!(frames.len(), 30);
        assert!(reference.decoder.has_b_frames());
        assert_ne!(frames[8].origin_pts, 0);
        let assert_same = |actual: &LensFrame, expected: &LensFrame| {
            assert_eq!(actual.frame.pts(), expected.frame.pts());
            assert_eq!(actual.time_base, expected.time_base);
            assert_eq!(actual.origin_pts, expected.origin_pts);
            assert_eq!(actual.frame.format(), ffmpeg::format::Pixel::YUV420P);
            assert_eq!(actual.frame.color_space(), expected.frame.color_space());
            assert_eq!(actual.frame.color_range(), expected.frame.color_range());
            for plane in 0..3 {
                let width = expected.frame.plane_width(plane) as usize;
                for row in 0..expected.frame.plane_height(plane) as usize {
                    assert_eq!(
                        &actual.frame.data(plane)[row * actual.frame.stride(plane)..][..width],
                        &expected.frame.data(plane)[row * expected.frame.stride(plane)..][..width],
                    );
                }
            }
        };
        #[cfg(target_os = "macos")]
        if !crate::hardware::videotoolbox_decode_supported(ffmpeg::codec::Id::MPEG4, 0) {
            let mut automatic =
                LensReader::open(&chapters[0], 0, PreviewAcceleration::Auto).unwrap();
            assert!(unsafe { (*automatic.decoder.as_ptr()).hw_device_ctx.is_null() });
            for expected in &frames {
                let actual = automatic.read_frame(None, None, &cancel).unwrap().unwrap();
                assert_same(&actual, expected);
            }
            assert!(automatic.read_frame(None, None, &cancel).unwrap().is_none());
        }
        for policy_at_transfer in [PreviewAcceleration::Auto, PreviewAcceleration::Software] {
            let mut worker = LensWorker {
                chapters: chapters.clone(),
                camera: 0,
                acceleration: PreviewAcceleration::Software,
                session: None,
                hardware_transfer_attempts: 0,
            };
            let request = ReadRequest {
                chapter: 0,
                time: None,
                cancel: cancel.clone(),
                eager: false,
            };
            for _ in 0..8 {
                worker.read(request.clone()).unwrap().unwrap();
            }
            let retained = worker.read(request.clone()).unwrap().unwrap();
            assert_same(&retained, &frames[8]);
            while worker.read(request.clone()).unwrap().is_some() {}
            // A retained native picture may survive an EOF probe or a later
            // hardware decoder failure. Its own PTS remains the recovery target.
            worker.acceleration = policy_at_transfer;
            let pts = retained.frame.pts().unwrap();
            let restored = worker
                .recover_software_frame(0, pts, retained.time_base, retained.origin_pts, &cancel)
                .unwrap();
            assert_same(&restored, &frames[8]);
            assert_eq!(worker.acceleration, PreviewAcceleration::Software);
            assert_same(&worker.read(request.clone()).unwrap().unwrap(), &frames[9]);

            // Recovery must fail rather than silently substitute the next
            // picture when a requested native PTS does not actually exist.
            let error = worker
                .recover_software_frame(
                    0,
                    pts + 1,
                    retained.time_base,
                    retained.origin_pts,
                    &cancel,
                )
                .err()
                .unwrap();
            assert!(error
                .to_string()
                .contains("changed the selected preview frame"));
            assert!(worker.session.is_none());

            cancel.store(true, Ordering::Relaxed);
            let error = worker
                .recover_software_frame(0, pts, retained.time_base, retained.origin_pts, &cancel)
                .err()
                .unwrap();
            assert!(matches!(error, Error::Cancelled));
            assert!(worker.session.is_none());
            cancel.store(false, Ordering::Relaxed);
            assert_same(&worker.read(request).unwrap().unwrap(), &frames[0]);
        }
    }

    #[test]
    fn stopping_one_real_worker_drains_the_other_lens_before_the_next_read() {
        let dir = tempfile::tempdir().unwrap();
        let chapters = two_track_media(dir.path());
        let mut workers = [0, 1].map(|lens| {
            Worker::spawn(chapters.clone(), lens, PreviewAcceleration::Software).unwrap()
        });
        workers[1].sender.take();
        workers[1].thread.take().unwrap().join().unwrap();

        let request = ReadRequest {
            chapter: 0,
            time: None,
            cancel: Arc::new(AtomicBool::new(false)),
            eager: true,
        };
        let mut stats = PreviewDecodeStats::default();
        let error = request_lenses(&workers, request.clone(), &mut stats).unwrap_err();
        assert!(error.to_string().contains("preview worker stopped"));
        assert_eq!(stats, PreviewDecodeStats::default());

        // Replace the stopped lens and read from the beginning. An undrained A
        // reply would deliver the preceding frame on the subsequent request.
        workers[1] = Worker::spawn(chapters, 1, PreviewAcceleration::Software).unwrap();
        let mut seek = request.clone();
        seek.time = Some(Duration::ZERO);
        let mut timestamps = Vec::new();
        for read in [seek, request] {
            request_lenses(&workers, read, &mut stats).unwrap();
            let [a, b] = receive_lenses(&workers, &mut stats, false);
            let a = a.unwrap().frame.unwrap();
            let b = b.unwrap().frame.unwrap();
            assert_eq!(a.frame.pts(), b.frame.pts());
            timestamps.push(a.frame.pts().unwrap());
        }
        assert!(timestamps[0] < timestamps[1]);
    }
}
