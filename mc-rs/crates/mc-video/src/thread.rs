//! The encoder on a worker thread: frames in through a bounded queue, buffers recycled, audio
//! pulled from an [`AudioSource`] and interleaved by time, cancel at any moment.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::config::HNS_PER_SECOND;
use crate::{EncodeSummary, EncoderConfig, EncoderInfo, Mp4Writer, VideoError};

/// Audio frames per write. The audio trails the video by less than this (85 ms at 48 kHz), which
/// keeps the MP4 interleaved without ever making the sink writer wait for audio.
const AUDIO_CHUNK_FRAMES: u64 = 4096;

/// Video frames a hardware encoder may hold (handed to Media Foundation, not yet
/// encoded) before the encoder thread waits to hand it the next one. See [`EncoderPace`].
const PACE_FRAMES: u64 = 8;
/// Video frames Windows' software encoder ("Processor only") may hold. It works on many frames at
/// once and outputs nothing until it holds 18 (measured at 720p and 1080p, 60 and 360 fps, on a
/// 16-thread processor, also with the process held to 4 of them); with 20 to 32 it runs at full
/// speed (`examples/queue_probe.rs`). A processor that makes it need more costs one doubling.
const SOFTWARE_PACE_FRAMES: u64 = 32;
/// How long the encoder may finish no frame at all while it holds its limit,
/// before its first frame of the file, until the wait gives up and lets it hold twice as many: an
/// encoder that needs more frames in hand before it outputs one costs this wait once per
/// doubling, never a stall.
const PACE_STALL: Duration = Duration::from_millis(250);
/// The same once the encoder has output frames: a slow encoder (4K on the processor) can go this
/// long between frames without being handed more of them.
const PACE_STALL_STEADY: Duration = Duration::from_secs(2);
/// The raw frames held inside Media Foundation are kept under this many bytes (never fewer than
/// [`PACE_MAX_FRAMES`] frames): the limit doubles up to it, and past it the pacing stops for the
/// file and the sink writer's own throttling is left alone (as before this pacing existed).
const PACE_MAX_BYTES: u64 = 1 << 30;
/// The limit may always double up to this many frames.
const PACE_MAX_FRAMES: u64 = 64;
/// How often the wait looks at the encoder.
const PACE_POLL: Duration = Duration::from_micros(500);

/// Where the soundtrack comes from: the encoder thread pulls it in step with the video.
pub trait AudioSource: Send {
    /// Fill `out` with the next interleaved 16-bit samples (the configured channel count). Past
    /// the end of the material, fill with silence.
    fn fill(&mut self, out: &mut [i16]);

    /// The same stretch of time as the last [`fill`] call for
    /// extra audio track `track` (0 = the first of [`crate::EncoderConfig::audio_tracks`]),
    /// called right after it once per extra track. Silence unless overridden.
    ///
    /// [`fill`]: AudioSource::fill
    fn fill_track(&mut self, track: usize, out: &mut [i16]) {
        let _ = track;
        out.fill(0);
    }
}

/// An [`AudioSource`] of silence.
#[derive(Debug, Clone, Copy, Default)]
pub struct SilentAudio;

impl AudioSource for SilentAudio {
    fn fill(&mut self, out: &mut [i16]) {
        out.fill(0);
    }
}

/// Counters the encoder thread updates, for a progress bar.
#[derive(Debug, Default)]
pub struct EncoderProgress {
    frames_encoded: AtomicU64,
}

impl EncoderProgress {
    /// Video frames handed to Media Foundation so far.
    #[must_use]
    pub fn frames_encoded(&self) -> u64 {
        self.frames_encoded.load(Ordering::Relaxed)
    }
}

enum Message {
    Frame(Vec<u8>),
    Finish,
}

/// An [`Mp4Writer`] running on its own thread.
///
/// Dropping it without [`Self::finish`] cancels the encode and deletes the partial file.
pub struct EncoderThread {
    sender: Option<SyncSender<Message>>,
    recycled: Receiver<Vec<u8>>,
    progress: Arc<EncoderProgress>,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<Result<EncodeSummary, VideoError>>>,
    info: EncoderInfo,
    frame_bytes: usize,
    submitted: u64,
}

impl EncoderThread {
    /// Start the encoder thread and wait until the file and encoders are set up.
    ///
    /// `queue_frames` bounds how many frames may wait for the encoder (memory: that many NV12
    /// frames). With an audio track in `config`, `audio` supplies it (`None` = silence).
    ///
    /// # Errors
    /// Whatever [`Mp4Writer::create`] reports, or [`VideoError::Io`] if no thread can start.
    pub fn spawn(
        config: EncoderConfig,
        audio: Option<Box<dyn AudioSource>>,
        queue_frames: usize,
    ) -> Result<Self, VideoError> {
        config.validate()?;
        let frame_bytes = config.nv12_frame_bytes();
        let (sender, receiver) = mpsc::sync_channel::<Message>(queue_frames.max(1));
        let (recycle_tx, recycled) = mpsc::channel::<Vec<u8>>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<EncoderInfo, VideoError>>(1);
        let progress = Arc::new(EncoderProgress::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            receiver,
            recycle: recycle_tx,
            progress: Arc::clone(&progress),
            cancel: Arc::clone(&cancel),
        };
        // A panic here reaches the owner through `join` (`VideoError::WorkerGone`), and the
        // export shows it as failed: contained, so it is not also recorded as the game's crash.
        let handle = std::thread::Builder::new()
            .name("mc-video encoder".to_owned())
            .spawn(move || {
                mc_core::panic_scope::contain_for_join(|| worker.run(config, audio, ready_tx))
            })?;
        match ready_rx.recv() {
            Ok(Ok(info)) => Ok(Self {
                sender: Some(sender),
                recycled,
                progress,
                cancel,
                handle: Some(handle),
                info,
                frame_bytes,
                submitted: 0,
            }),
            Ok(Err(error)) => {
                let _ = handle.join();
                Err(error)
            }
            Err(_) => Err(join_error(handle)),
        }
    }

    /// The encoder Media Foundation picked.
    #[must_use]
    pub fn info(&self) -> &EncoderInfo {
        &self.info
    }

    /// Progress counters, shareable with a UI thread.
    #[must_use]
    pub fn progress(&self) -> Arc<EncoderProgress> {
        Arc::clone(&self.progress)
    }

    /// Frames submitted so far.
    #[must_use]
    pub fn frames_submitted(&self) -> u64 {
        self.submitted
    }

    /// Bytes per frame.
    #[must_use]
    pub fn frame_bytes(&self) -> usize {
        self.frame_bytes
    }

    /// A frame buffer to fill: one the encoder has finished with, or a new one.
    #[must_use]
    pub fn buffer(&self) -> Vec<u8> {
        match self.recycled.try_recv() {
            Ok(mut buffer) => {
                buffer.resize(self.frame_bytes, 0);
                buffer
            }
            Err(_) => vec![0; self.frame_bytes],
        }
    }

    /// Queue the next NV12 frame, waiting while the queue is full.
    ///
    /// # Errors
    /// [`VideoError::FrameSize`], or the encoder thread's own error if it has stopped.
    pub fn submit(&mut self, frame: Vec<u8>) -> Result<(), VideoError> {
        self.check(&frame)?;
        let sender = self.sender.as_ref().ok_or(VideoError::Cancelled)?;
        if sender.send(Message::Frame(frame)).is_err() {
            return Err(self.stopped());
        }
        self.submitted += 1;
        Ok(())
    }

    /// Queue the next NV12 frame if there is room; otherwise hand it back (`Ok(Some(frame))`)
    /// so the caller can keep its window responsive and try again.
    ///
    /// # Errors
    /// As [`Self::submit`].
    pub fn try_submit(&mut self, frame: Vec<u8>) -> Result<Option<Vec<u8>>, VideoError> {
        self.check(&frame)?;
        let sender = self.sender.as_ref().ok_or(VideoError::Cancelled)?;
        match sender.try_send(Message::Frame(frame)) {
            Ok(()) => {
                self.submitted += 1;
                Ok(None)
            }
            Err(TrySendError::Full(Message::Frame(frame))) => Ok(Some(frame)),
            Err(TrySendError::Full(Message::Finish)) => Ok(None),
            Err(TrySendError::Disconnected(_)) => Err(self.stopped()),
        }
    }

    fn check(&self, frame: &[u8]) -> Result<(), VideoError> {
        if frame.len() == self.frame_bytes {
            Ok(())
        } else {
            Err(VideoError::FrameSize {
                got: frame.len(),
                expected: self.frame_bytes,
            })
        }
    }

    /// The thread stopped early: collect its error.
    fn stopped(&mut self) -> VideoError {
        self.sender = None;
        match self.handle.take() {
            Some(handle) => match handle.join() {
                Ok(Err(error)) => error,
                Ok(Ok(_)) => VideoError::WorkerGone("finished early".to_owned()),
                Err(_) => VideoError::WorkerGone("panicked".to_owned()),
            },
            None => VideoError::WorkerGone("already stopped".to_owned()),
        }
    }

    /// Encode what is queued, write the trailing audio, finish the file and rename it into place.
    ///
    /// # Errors
    /// The encoder thread's error; the partial file is deleted.
    pub fn finish(mut self) -> Result<EncodeSummary, VideoError> {
        let sender = self.sender.take().ok_or(VideoError::Cancelled)?;
        let sent = sender.send(Message::Finish).is_ok();
        drop(sender);
        let handle = self
            .handle
            .take()
            .ok_or_else(|| VideoError::WorkerGone("already stopped".to_owned()))?;
        let result = match handle.join() {
            Ok(result) => result,
            Err(_) => Err(VideoError::WorkerGone("panicked".to_owned())),
        };
        if !sent && result.is_ok() {
            return Err(VideoError::WorkerGone(
                "stopped before finishing".to_owned(),
            ));
        }
        result
    }

    /// Stop now: queued frames are dropped and the partial file deleted. Returns once the thread
    /// has stopped (the encoder may take a moment to release the file).
    pub fn cancel(mut self) {
        self.abandon();
    }

    fn abandon(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.sender = None;
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for EncoderThread {
    fn drop(&mut self) {
        if self.handle.is_some() {
            self.abandon();
        }
    }
}

fn join_error(handle: JoinHandle<Result<EncodeSummary, VideoError>>) -> VideoError {
    match handle.join() {
        Ok(Err(error)) => error,
        Ok(Ok(_)) => VideoError::WorkerGone("finished before starting".to_owned()),
        Err(_) => VideoError::WorkerGone("panicked while starting".to_owned()),
    }
}

struct Worker {
    receiver: Receiver<Message>,
    recycle: mpsc::Sender<Vec<u8>>,
    progress: Arc<EncoderProgress>,
    cancel: Arc<AtomicBool>,
}

impl Worker {
    fn run(
        self,
        config: EncoderConfig,
        audio: Option<Box<dyn AudioSource>>,
        ready: SyncSender<Result<EncoderInfo, VideoError>>,
    ) -> Result<EncodeSummary, VideoError> {
        let frame_rate = config.frame_rate;
        let audio_config = config.audio;
        let frame_bytes = config.nv12_frame_bytes();
        let mut writer = match Mp4Writer::create(config) {
            Ok(writer) => {
                let _ = ready.send(Ok(writer.info().clone()));
                writer
            }
            Err(error) => {
                let _ = ready.send(Err(error));
                return Err(VideoError::WorkerGone("could not start".to_owned()));
            }
        };
        drop(ready);
        // Linux: the writer's waits for ffmpeg end as soon as the export is cancelled.
        #[cfg(target_os = "linux")]
        writer.watch_cancel(Arc::clone(&self.cancel));
        let mut audio = audio_config.map(|_| audio.unwrap_or_else(|| Box::new(SilentAudio)));
        let mut pcm = Vec::new();
        // The encoder gets its frames at its own pace (`EncoderPace`).
        let mut pace = EncoderPace::new(writer.info().hardware, frame_bytes);
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(VideoError::Cancelled);
            }
            match self.receiver.recv() {
                Ok(Message::Frame(frame)) => {
                    if !pace.wait(&writer, &self.cancel) {
                        return Err(VideoError::Cancelled);
                    }
                    if let (Some(cfg), Some(source)) = (audio_config, audio.as_mut()) {
                        // Bring the audio up to this frame's start, in whole chunks.
                        let start = frame_rate.frame_start_hns(writer.frames_written());
                        let target = hns_to_frames(start, cfg.sample_rate);
                        while writer.audio_frames_written() + AUDIO_CHUNK_FRAMES <= target {
                            write_audio(
                                &mut writer,
                                source.as_mut(),
                                cfg.channels,
                                AUDIO_CHUNK_FRAMES,
                                &mut pcm,
                            )?;
                        }
                    }
                    writer.write_frame(&frame)?;
                    self.progress.frames_encoded.fetch_add(1, Ordering::Relaxed);
                    let _ = self.recycle.send(frame);
                }
                Ok(Message::Finish) => {
                    if let (Some(cfg), Some(source)) = (audio_config, audio.as_mut()) {
                        // The audio ends exactly where the video does.
                        let end = frame_rate.frame_start_hns(writer.frames_written());
                        let target = hns_to_frames(end, cfg.sample_rate);
                        while writer.audio_frames_written() < target {
                            let n =
                                (target - writer.audio_frames_written()).min(AUDIO_CHUNK_FRAMES);
                            write_audio(&mut writer, source.as_mut(), cfg.channels, n, &mut pcm)?;
                        }
                    }
                    if self.cancel.load(Ordering::Relaxed) {
                        return Err(VideoError::Cancelled);
                    }
                    return writer.finish();
                }
                // The owner went away without finishing: abandon the file.
                Err(_) => return Err(VideoError::Cancelled),
            }
        }
    }
}

/// Hands the encoder its frames one at a time, at the
/// pace it encodes them.
///
/// Media Foundation's sink writer has a throttle of its own, but a deep one with hysteresis
/// (measured with NVIDIA's encoder and Windows' software one, `examples/sink_probe.rs`): it takes
/// about 2.3 s of video without blocking, then holds `WriteSample` until about 0.3 s more has
/// been encoded (20 frames at 60 fps), then takes that much at once again. The export's render
/// thread waits on this thread through the frame queue, so each hold froze the export window,
/// several times a second (at 60 fps: 50-90 ms at 1080p, 200-260 ms at 4K). Waiting here before
/// every frame while the encoder holds [`PACE_FRAMES`] gives the same pace without the freezes,
/// and the writer holds 8 frames instead of 2.3 s of them (430 MB at 1080p60, 1.7 GB at 4K60).
/// The encoder gets the same frames with the same times in the same order: only when it is
/// handed them changes.
///
/// The sink writer's throttle stays on as the safety net. An encoder that outputs nothing until
/// it holds more than its limit gets twice as many after [`PACE_STALL`] (before its first frame)
/// or [`PACE_STALL_STEADY`] (after it), and the pacing stops for the file past
/// [`PACE_MAX_BYTES`] of frames. `MC_W19_R1_ENCODER_PACE=0` (read once) switches it off.
///
/// # Windows' software encoder
///
/// "Processor only" is paced too, at [`SOFTWARE_PACE_FRAMES`]. The sink writer's throttle counts
/// video *time*, not frames, so without this the software encoder was handed 2.3 s of frames at
/// any frame rate: 827 frames (2.6 GB) at 1080p and 360 fps, measured, and by the same 2.3 s
/// about 4,600 (14 GB) at 2000 fps or 28 GB at 4K and 1000 fps. An export at a high rate filled
/// the PC's memory, Windows paged it out and in, and the export crawled. With the limit the
/// software encoder holds what it needs to work (about 850 MB of its own at 1080p, whatever the
/// frame rate) plus 32 frames, at the same speed.
struct EncoderPace {
    /// Frames the encoder may hold; `None`: not pacing.
    limit: Option<u64>,
    /// The limit doubles up to this many frames; past it the pacing stops.
    most: u64,
    /// How long the encoder may output nothing while it holds the limit (before and after its
    /// first frame) before it gets more.
    stall_first: Duration,
    stall_steady: Duration,
    poll: Duration,
}

/// What [`EncoderPace`] reads from the writer (a stand-in in the tests).
trait VideoCounts {
    /// Video frames handed to the encoder, and frames it has output, so far; `None` when the
    /// writer cannot say.
    fn video_counts(&self) -> Option<(u64, u64)>;
}

impl VideoCounts for Mp4Writer {
    fn video_counts(&self) -> Option<(u64, u64)> {
        self.video_encoder_counts()
    }
}

impl EncoderPace {
    fn new(hardware: bool, frame_bytes: usize) -> Self {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let enabled = *ENABLED.get_or_init(|| {
            std::env::var("MC_W19_R1_ENCODER_PACE").map_or(true, |value| value.trim() != "0")
        });
        let mut pace = Self::with_limit(hardware, frame_bytes);
        if !enabled {
            pace.limit = None;
        }
        pace
    }

    /// The pacing for an encoder of this kind and frames of this size, switch or no switch.
    fn with_limit(hardware: bool, frame_bytes: usize) -> Self {
        let most = (PACE_MAX_BYTES / (frame_bytes.max(1) as u64)).max(PACE_MAX_FRAMES);
        Self {
            limit: Some(if hardware {
                PACE_FRAMES
            } else {
                SOFTWARE_PACE_FRAMES
            }),
            most,
            stall_first: PACE_STALL,
            stall_steady: PACE_STALL_STEADY,
            poll: PACE_POLL,
        }
    }

    /// Wait until the encoder holds fewer frames than the limit. `false`: cancelled meanwhile.
    fn wait(&mut self, writer: &impl VideoCounts, cancel: &AtomicBool) -> bool {
        let Some(limit) = self.limit else {
            return true;
        };
        let Some((received, mut encoded)) = writer.video_counts() else {
            return true;
        };
        let mut held = received.saturating_sub(encoded);
        let mut progress = Instant::now();
        while held >= limit {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            std::thread::sleep(self.poll);
            let Some((received, now)) = writer.video_counts() else {
                return true;
            };
            let patience = if now == 0 {
                self.stall_first
            } else {
                self.stall_steady
            };
            if now > encoded {
                progress = Instant::now();
            } else if progress.elapsed() >= patience {
                // This encoder outputs nothing until it holds more: let it (it cannot be waited
                // on for a frame it is never handed).
                let more = limit * 2;
                self.limit = (more <= self.most).then_some(more);
                tracing::debug!(
                    frames = ?self.limit,
                    "encoder pacing: the encoder holds more frames"
                );
                return true;
            }
            encoded = now;
            held = received.saturating_sub(now);
        }
        true
    }
}

fn hns_to_frames(hns: i64, sample_rate: u32) -> u64 {
    (u128::from(hns.max(0) as u64) * u128::from(sample_rate) / u128::from(HNS_PER_SECOND)) as u64
}

fn write_audio(
    writer: &mut Mp4Writer,
    source: &mut dyn AudioSource,
    channels: u16,
    frames: u64,
    pcm: &mut Vec<i16>,
) -> Result<(), VideoError> {
    pcm.resize(frames as usize * usize::from(channels), 0);
    source.fill(pcm);
    writer.write_audio(pcm)?;
    // The extra tracks, for the same stretch of time.
    for track in 0..writer.extra_audio_tracks() {
        source.fill_track(track, pcm);
        writer.write_audio_track(track, pcm)?;
    }
    Ok(())
}

#[cfg(test)]
mod pace_tests {
    use std::cell::Cell;

    use super::*;

    /// An encoder that outputs a frame each time it is looked at while it holds at least `needs`
    /// frames, and nothing otherwise (Windows' software encoder needs 18 on a 16-thread
    /// processor); `None` never outputs anything.
    struct Batching {
        received: Cell<u64>,
        encoded: Cell<u64>,
        needs: Option<u64>,
        most_held: Cell<u64>,
    }

    impl Batching {
        fn new(needs: Option<u64>) -> Self {
            Self {
                received: Cell::new(0),
                encoded: Cell::new(0),
                needs,
                most_held: Cell::new(0),
            }
        }

        fn write(&self) {
            self.received.set(self.received.get() + 1);
            let held = self.received.get() - self.encoded.get();
            self.most_held.set(self.most_held.get().max(held));
        }
    }

    impl VideoCounts for Batching {
        fn video_counts(&self) -> Option<(u64, u64)> {
            let held = self.received.get() - self.encoded.get();
            if self.needs.is_some_and(|needs| held >= needs) {
                self.encoded.set(self.encoded.get() + 1);
            }
            Some((self.received.get(), self.encoded.get()))
        }
    }

    const FRAME_1080P: usize = 1920 * 1080 * 3 / 2;
    const FRAME_4K: usize = 3840 * 2160 * 3 / 2;

    fn quick(hardware: bool, frame_bytes: usize) -> EncoderPace {
        let mut pace = EncoderPace::with_limit(hardware, frame_bytes);
        pace.stall_first = Duration::from_millis(20);
        pace.stall_steady = Duration::from_secs(10);
        pace.poll = Duration::from_micros(50);
        pace
    }

    fn feed(pace: &mut EncoderPace, encoder: &impl VideoCounts, write: impl Fn(), frames: u64) {
        let cancel = AtomicBool::new(false);
        for _ in 0..frames {
            assert!(pace.wait(encoder, &cancel));
            write();
        }
    }

    #[test]
    fn the_software_encoder_is_paced_and_the_hardware_one_as_before() {
        assert_eq!(EncoderPace::with_limit(true, FRAME_1080P).limit, Some(8));
        assert_eq!(EncoderPace::with_limit(false, FRAME_1080P).limit, Some(32));
    }

    /// The software encoder gets 32 frames at most, at any frame rate: the limit counts frames,
    /// where the sink writer's own throttle counts video time.
    #[test]
    fn a_software_encoder_holds_32_frames_at_most() {
        let encoder = Batching::new(Some(18));
        let mut pace = quick(false, FRAME_1080P);
        feed(&mut pace, &encoder, || encoder.write(), 5000);
        assert_eq!(pace.limit, Some(32), "never needed more");
        assert!(encoder.most_held.get() <= 32, "{}", encoder.most_held.get());
        assert!(encoder.encoded.get() >= 5000 - 32);
    }

    /// An encoder that needs more frames than its limit gets them, doubled, once.
    #[test]
    fn an_encoder_that_needs_more_gets_twice_as_many() {
        let encoder = Batching::new(Some(40));
        let mut pace = quick(false, FRAME_1080P);
        feed(&mut pace, &encoder, || encoder.write(), 2000);
        assert_eq!(pace.limit, Some(64));
        assert!(encoder.most_held.get() <= 64, "{}", encoder.most_held.get());
        assert!(encoder.encoded.get() >= 2000 - 64);
    }

    /// An encoder that never outputs anything is never waited on forever: past the memory
    /// ceiling the pacing stops for the file (the sink writer's own throttle remains).
    #[test]
    fn an_encoder_that_never_outputs_ends_the_pacing_at_the_memory_ceiling() {
        let encoder = Batching::new(None);
        let mut pace = quick(true, FRAME_4K);
        // 4K: 1 GiB is 86 frames, so the limit goes 8, 16, 32, 64, then off.
        assert_eq!(pace.most, 86);
        feed(&mut pace, &encoder, || encoder.write(), 200);
        assert_eq!(pace.limit, None);
        assert_eq!(encoder.received.get(), 200);
    }

    /// Whatever the limit grows to while pacing, the frames it lets the encoder hold stay under
    /// the memory ceiling (or 64 frames, for frames over 16 MB).
    #[test]
    fn the_ceiling_is_a_gigabyte_of_frames_or_64_of_them() {
        for (bytes, most) in [
            (1280 * 720 * 3 / 2, 776),
            (FRAME_1080P, 345),
            (FRAME_4K, 86),
            (7680 * 4320 * 3 / 2, 64),
        ] {
            let pace = EncoderPace::with_limit(false, bytes);
            assert_eq!(pace.most, most, "{bytes}");
            assert!(pace.most * bytes as u64 <= PACE_MAX_BYTES.max(PACE_MAX_FRAMES * bytes as u64));
        }
    }

    /// Once it outputs frames, an encoder that pauses for a while (a slow one: 4K on the
    /// processor) keeps its limit: only before the first frame does a short silence double it.
    #[test]
    fn a_pause_after_the_first_frame_does_not_double_the_limit() {
        struct Pausing {
            inner: Batching,
            paused: Cell<Option<Instant>>,
        }
        impl VideoCounts for Pausing {
            fn video_counts(&self) -> Option<(u64, u64)> {
                // Silent for 60 ms after its 100th frame, then working again.
                if self.inner.encoded.get() == 100 {
                    let since = self.paused.get().unwrap_or_else(Instant::now);
                    self.paused.set(Some(since));
                    if since.elapsed() < Duration::from_millis(60) {
                        return Some((self.inner.received.get(), self.inner.encoded.get()));
                    }
                }
                self.inner.video_counts()
            }
        }
        let encoder = Pausing {
            inner: Batching::new(Some(18)),
            paused: Cell::new(None),
        };
        // The first-frame patience (20 ms) is shorter than the pause; the steady one is not.
        let mut pace = quick(false, FRAME_1080P);
        feed(&mut pace, &encoder, || encoder.inner.write(), 400);
        assert!(encoder.paused.get().is_some(), "the pause happened");
        assert_eq!(pace.limit, Some(32));
        // Control: with the steady patience as short as the first one, the same pause raises it
        // (once or more, depending on how many 20 ms waits fit in the pause).
        let encoder = Pausing {
            inner: Batching::new(Some(18)),
            paused: Cell::new(None),
        };
        let mut pace = quick(false, FRAME_1080P);
        pace.stall_steady = pace.stall_first;
        feed(&mut pace, &encoder, || encoder.inner.write(), 400);
        assert!(
            pace.limit.is_some_and(|limit| limit > 32),
            "the control kept {:?}",
            pace.limit
        );
    }

    /// The real software encoder at 2000 fps: paced, it never holds more than its limit (plus
    /// the frame just handed over); unpaced, the sink writer lets it take far more.
    #[cfg(windows)]
    #[test]
    fn media_foundation_software_encoder_at_2000_fps_stays_within_the_limit() {
        use crate::{EncoderConfig, EncoderPreference, FrameRate, RateControl, VideoCodec};
        if crate::probe::codec_support(VideoCodec::H264).is_none() {
            eprintln!("no H.264 encoder on this PC: skipping");
            return;
        }
        let dir = std::env::temp_dir().join("mc-video-pace-tests");
        std::fs::create_dir_all(&dir).expect("dir");
        let most_held = |paced: bool| -> u64 {
            let path = dir.join(format!("pace-{paced}.mp4"));
            let mut config =
                EncoderConfig::new(&path, 640, 360, FrameRate::whole(2000), VideoCodec::H264);
            config.encoder = EncoderPreference::SoftwareOnly;
            config.rate = RateControl::Quality {
                quality: 80,
                max_bitrate: None,
            };
            let frame_bytes = config.nv12_frame_bytes();
            let mut writer = Mp4Writer::create(config).expect("software encoder");
            let mut pace = EncoderPace::with_limit(false, frame_bytes);
            if !paced {
                pace.limit = None;
            }
            let cancel = AtomicBool::new(false);
            let mut frame = vec![16_u8; frame_bytes];
            let mut most = 0;
            for index in 0..400_usize {
                assert!(pace.wait(&writer, &cancel));
                // Some movement, so the encoder has work to do.
                frame[(index * 7919) % (640 * 360)] = (index % 200) as u8 + 30;
                writer.write_frame(&frame).expect("frame");
                most = most.max(writer.video_frames_in_encoder().expect("statistics"));
            }
            drop(writer);
            let _ = std::fs::remove_file(&path);
            most
        };
        let paced = most_held(true);
        assert!(paced <= 33, "paced: held {paced}");
        let unpaced = most_held(false);
        assert!(
            unpaced > 100,
            "the control should queue far more: held {unpaced}"
        );
    }
}
