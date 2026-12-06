//! The export writer on Linux: NV12 frames and 16-bit PCM in, H.264/H.265 + AAC in MP4 out,
//! through the `ffmpeg` found on PATH.
//!
//! The writer starts ffmpeg as a separate program and writes everything into its standard input
//! as one Matroska stream (`mkv.rs`): the raw frames and the PCM of the mix and of each separate
//! track, in the order the encoder thread hands them over. ffmpeg encodes them (the graphics
//! card's encoder through NVENC or VA-API when it has one, x264 or x265 on the processor
//! otherwise) into `<name>.partial`. Finishing closes the stream, waits for ffmpeg, and then does
//! what the Media Foundation writer does after `Finalize`: the index to the front with the
//! recording's time (`crate::faststart`), the rename, and the audio tracks' names and flags
//! (`crate::tracks`). Dropping the writer unfinished ends ffmpeg and deletes the partial file.
//!
//! # Choosing the encoder
//!
//! ffmpeg lists encoders it cannot run here (a distribution's ffmpeg lists NVIDIA's on every PC,
//! and an encoder opens only when the first frame reaches it), so each candidate of
//! `command::candidates` gets a trial run on two black frames with the export's real size, rate
//! and settings before the export starts; the first that works is used. Each candidate is tried
//! with all the settings and then with only the essential ones, as on Windows.
//!
//! # Pacing
//!
//! [`Mp4Writer::video_encoder_counts`] says nothing, which turns the encoder thread's pacing off:
//! the pipe paces the frames instead. A frame waits here until ffmpeg has read the ones before
//! it (at most [`FRAME_QUEUE`] wait), and ffmpeg's own queues and its encoders' look-ahead are
//! counted in frames, so the memory an export holds stays the same at any frame rate. (Media
//! Foundation's sink writer counted 2.3 s of video, which is what the pacing bounds there.)

use std::collections::VecDeque;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use super::command::{self, Candidate, Params};
use super::mkv;
use super::probe::MISSING_FFMPEG;
use super::process::{self, ErrorOutput};
use crate::{EncodeSummary, EncoderConfig, EncoderInfo, EncoderPreference, VideoCodec, VideoError};

/// Frames that may wait in this process for ffmpeg to read them.
const FRAME_QUEUE: usize = 2;
/// Black frames a trial run encodes.
const TRIAL_FRAMES: u32 = 2;
/// How often a wait for ffmpeg looks at the cancel flag.
const CANCEL_POLL: Duration = Duration::from_millis(20);
/// How long ffmpeg may take to end once killed, before the writer stops waiting for it.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// One block for ffmpeg's input.
enum Block {
    Video {
        time_us: u64,
        data: Vec<u8>,
    },
    Audio {
        track: u8,
        time_us: u64,
        data: Vec<u8>,
    },
}

/// What the writer and its feeder thread share.
#[derive(Default)]
struct State {
    blocks: VecDeque<Block>,
    /// Video blocks in `blocks`.
    frames: usize,
    /// No more blocks will come: the feeder closes ffmpeg's input once `blocks` is empty.
    closed: bool,
    /// Writing to ffmpeg failed (it has ended): why.
    failed: Option<String>,
    /// Frame buffers ffmpeg has read, for the next frames.
    spare: Vec<Vec<u8>>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    /// A block was queued or the queue closed.
    work: Condvar,
    /// A frame was written into ffmpeg (or writing failed).
    room: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The running ffmpeg.
struct Run {
    child: Child,
    shared: Arc<Shared>,
    feeder: Option<JoinHandle<()>>,
    output: ErrorOutput,
}

impl Run {
    /// End ffmpeg now and wait for it and the threads (all it said is read by then).
    fn kill(&mut self) {
        {
            let mut state = self.shared.lock();
            state.closed = true;
            state.blocks.clear();
            state.frames = 0;
        }
        self.shared.work.notify_all();
        self.shared.room.notify_all();
        let _ = self.child.kill();
        let _ = process::wait_at_most(&mut self.child, KILL_WAIT);
        if let Some(feeder) = self.feeder.take() {
            let _ = feeder.join();
        }
        self.output.join();
    }
}

/// An MP4 being written by ffmpeg. See the module docs.
pub struct Mp4Writer {
    config: EncoderConfig,
    info: EncoderInfo,
    frame_bytes: usize,
    frames: u64,
    audio_frames: u64,
    /// Sample frames written to each separate audio track.
    extra_audio: Vec<u64>,
    partial: PathBuf,
    /// `None` once finished or failed.
    run: Option<Run>,
    /// The partial file is still ours to delete (until it has been renamed into place).
    owns_partial: bool,
    /// The encoder thread's cancel flag: waits for ffmpeg end at once when it is set.
    cancel: Option<Arc<AtomicBool>>,
}

impl Mp4Writer {
    /// Find ffmpeg, choose the encoder (trial runs), start ffmpeg and hand it the stream's
    /// header.
    ///
    /// # Errors
    /// [`VideoError::InvalidConfig`], [`VideoError::Unavailable`] (no ffmpeg, or no encoder of
    /// it that works here), [`VideoError::Ffmpeg`] or [`VideoError::Io`].
    pub fn create(config: EncoderConfig) -> Result<Self, VideoError> {
        config.validate()?;
        let ffmpeg = process::find_ffmpeg()
            .ok_or_else(|| VideoError::Unavailable(MISSING_FFMPEG.to_owned()))?;
        let partial = config.partial_path();
        if let Some(parent) = partial.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        // A partial file from an earlier crash: never append to it.
        let _ = std::fs::remove_file(&partial);
        let listed = process::listed_encoders(&ffmpeg);
        let candidates = command::candidates(&config, &listed, &process::render_nodes());
        if candidates.is_empty() {
            let library = match config.codec {
                VideoCodec::H264 => "libx264",
                VideoCodec::H265 => "libx265",
            };
            return Err(VideoError::Unavailable(
                if config.encoder == EncoderPreference::HardwareOnly {
                    format!(
                        "this ffmpeg has no hardware {} encoder",
                        config.codec.label()
                    )
                } else {
                    format!(
                        "this ffmpeg has no {} encoder (an ffmpeg with {library} has one)",
                        config.codec.label()
                    )
                },
            ));
        }
        let video = mkv::VideoTrack {
            width: config.width,
            height: config.height,
            frame_ns: (1_000_000_000.0 / config.frame_rate.as_f64()).round() as u64,
        };
        let luma = config.width as usize * config.height as usize;
        let mut refused = Vec::new();
        for candidate in &candidates {
            let mut first_error = None;
            for params in [Params::Full, Params::Essential] {
                let args = command::trial_args(&config, candidate, params, TRIAL_FRAMES);
                match process::trial(
                    &ffmpeg,
                    &args,
                    mkv::header(&video, &[]),
                    config.nv12_frame_bytes(),
                    luma,
                    config.frame_rate,
                    TRIAL_FRAMES,
                ) {
                    Ok(()) => return Self::start(&ffmpeg, config, candidate, params, video),
                    Err(why) => {
                        tracing::debug!(
                            encoder = candidate.encoder,
                            ?params,
                            %why,
                            "ffmpeg's encoder refused these settings"
                        );
                        first_error.get_or_insert(why);
                    }
                }
            }
            refused.push(format!(
                "{}: {}",
                candidate.encoder,
                first_error.unwrap_or_default()
            ));
        }
        Err(VideoError::Unavailable(format!(
            "no {} encoder of ffmpeg works here ({})",
            config.codec.label(),
            refused.join("; ")
        )))
    }

    fn start(
        ffmpeg: &Path,
        config: EncoderConfig,
        candidate: &Candidate,
        params: Params,
        video: mkv::VideoTrack,
    ) -> Result<Self, VideoError> {
        let partial = config.partial_path();
        // The partial file exists from now on, as with Media Foundation (ffmpeg overwrites it).
        std::fs::File::create(&partial)?;
        let audio_inputs = config.audio.map_or(0, |_| 1 + config.audio_tracks.len());
        let audio: Vec<mkv::AudioTrack> = config
            .audio
            .map(|audio| {
                vec![
                    mkv::AudioTrack {
                        sample_rate: audio.sample_rate,
                        channels: audio.channels,
                    };
                    audio_inputs
                ]
            })
            .unwrap_or_default();
        let args = command::encode_args(&config, candidate, params, audio_inputs, &partial);
        let spawned = Command::new(ffmpeg)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                let _ = std::fs::remove_file(&partial);
                return Err(error.into());
            }
        };
        let hide = Some((partial.to_string_lossy().into_owned(), file_name(&partial)));
        let output = match child.stderr.take() {
            Some(stderr) => ErrorOutput::read(stderr, hide),
            None => unreachable!("ffmpeg's error output is piped"),
        };
        let Some(mut stdin) = child.stdin.take() else {
            unreachable!("ffmpeg's input is piped")
        };
        let shared = Arc::new(Shared::default());
        let header = stdin.write_all(&mkv::header(&video, &audio));
        let feeder = header.is_ok().then(|| {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("ffmpeg input".to_owned())
                .spawn(move || feed(&shared, stdin))
        });
        let mut writer = Self {
            frame_bytes: config.nv12_frame_bytes(),
            info: EncoderInfo {
                codec: config.codec,
                hardware: candidate.family.hardware(),
                name: candidate.label(),
                audio: config.audio.is_some(),
                nominal_rate: config.frame_rate,
            },
            frames: 0,
            audio_frames: 0,
            extra_audio: vec![0; config.audio.map_or(0, |_| config.audio_tracks.len())],
            partial,
            run: Some(Run {
                child,
                shared,
                feeder: None,
                output,
            }),
            owns_partial: true,
            cancel: None,
            config,
        };
        match feeder {
            Some(Ok(handle)) => {
                if let Some(run) = writer.run.as_mut() {
                    run.feeder = Some(handle);
                }
            }
            Some(Err(error)) => return Err(error.into()),
            // ffmpeg ended before it took the header.
            None => return Err(writer.stopped("starting")),
        }
        tracing::info!(
            encoder = %writer.info.name,
            hardware = writer.info.hardware,
            ?params,
            width = writer.config.width,
            height = writer.config.height,
            fps = writer.config.frame_rate.as_f64(),
            codec = writer.config.codec.label(),
            "video encoder ready",
        );
        Ok(writer)
    }

    /// The encoder thread's cancel flag: a wait for ffmpeg (a frame it has not read yet) ends
    /// with [`VideoError::Cancelled`] as soon as it is set, whatever ffmpeg is doing.
    pub fn watch_cancel(&mut self, cancel: Arc<AtomicBool>) {
        self.cancel = Some(cancel);
    }

    /// The encoder in use.
    #[must_use]
    pub fn info(&self) -> &EncoderInfo {
        &self.info
    }

    /// The configuration.
    #[must_use]
    pub fn config(&self) -> &EncoderConfig {
        &self.config
    }

    /// Video frames written so far.
    #[must_use]
    pub fn frames_written(&self) -> u64 {
        self.frames
    }

    /// Audio sample frames written so far.
    #[must_use]
    pub fn audio_frames_written(&self) -> u64 {
        self.audio_frames
    }

    /// `None`: ffmpeg's queue cannot be read from here (see the module docs, "Pacing").
    #[must_use]
    pub fn video_frames_in_encoder(&self) -> Option<u64> {
        None
    }

    /// `None`, which turns the encoder thread's pacing off: the pipe paces the frames (see the
    /// module docs).
    #[must_use]
    pub fn video_encoder_counts(&self) -> Option<(u64, u64)> {
        None
    }

    /// How many audio tracks after the first an [`crate::AudioSource`] fills
    /// ([`EncoderConfig::audio_tracks`]). The mix's copy at the end is ffmpeg's: it encodes the
    /// mix a second time.
    #[must_use]
    pub fn extra_audio_tracks(&self) -> usize {
        self.extra_audio.len()
    }

    /// Append the next video frame: NV12, exactly [`EncoderConfig::nv12_frame_bytes`] long. Its
    /// time is its index over the frame rate. Waits while [`FRAME_QUEUE`] frames wait for ffmpeg.
    ///
    /// # Errors
    /// [`VideoError::FrameSize`], [`VideoError::Cancelled`], or [`VideoError::Ffmpeg`] when
    /// ffmpeg has stopped.
    pub fn write_frame(&mut self, nv12: &[u8]) -> Result<(), VideoError> {
        if nv12.len() != self.frame_bytes {
            return Err(VideoError::FrameSize {
                got: nv12.len(),
                expected: self.frame_bytes,
            });
        }
        let time_us = mkv::frame_time_us(self.config.frame_rate, self.frames);
        let shared = Arc::clone(&self.run.as_ref().ok_or(VideoError::Cancelled)?.shared);
        let mut buffer = {
            let mut state = shared.lock();
            loop {
                if state.failed.is_some() {
                    drop(state);
                    return Err(self.stopped("writing a video frame"));
                }
                if self.cancelled() {
                    return Err(VideoError::Cancelled);
                }
                if state.frames < FRAME_QUEUE {
                    break;
                }
                state = shared
                    .room
                    .wait_timeout(state, CANCEL_POLL)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            state.spare.pop().unwrap_or_default()
        };
        buffer.clear();
        buffer.extend_from_slice(nv12);
        {
            let mut state = shared.lock();
            state.frames += 1;
            state.blocks.push_back(Block::Video {
                time_us,
                data: buffer,
            });
        }
        shared.work.notify_one();
        self.frames += 1;
        Ok(())
    }

    /// Append audio: interleaved 16-bit samples, a whole number of frames for the configured
    /// channel count. Timed from the end of the audio written so far.
    ///
    /// # Errors
    /// [`VideoError::InvalidConfig`] without an audio track, [`VideoError::Ffmpeg`] when ffmpeg
    /// has stopped.
    pub fn write_audio(&mut self, pcm: &[i16]) -> Result<(), VideoError> {
        let Some(audio) = self.config.audio else {
            return Err(VideoError::InvalidConfig("no audio track".to_owned()));
        };
        let written = self.audio_frames;
        let frames = self.push_audio(mkv::audio_track_number(0), written, audio, pcm)?;
        self.audio_frames += frames;
        Ok(())
    }

    /// Append audio to separate track `track` (0 = the first after the mix), as
    /// [`Self::write_audio`] does for the mix. Each track keeps its own timeline.
    ///
    /// # Errors
    /// [`VideoError::InvalidConfig`] for a track that does not exist, [`VideoError::Ffmpeg`] when
    /// ffmpeg has stopped.
    pub fn write_audio_track(&mut self, track: usize, pcm: &[i16]) -> Result<(), VideoError> {
        let (Some(&written), Some(audio)) = (self.extra_audio.get(track), self.config.audio) else {
            return Err(VideoError::InvalidConfig("no such audio track".to_owned()));
        };
        let frames = self.push_audio(mkv::audio_track_number(track + 1), written, audio, pcm)?;
        self.extra_audio[track] += frames;
        Ok(())
    }

    /// Queue `pcm` for track `number`, which has `written` sample frames so far; returns the
    /// sample frames queued. Audio never waits: it is small, and it comes in step with the
    /// frames, which do.
    fn push_audio(
        &mut self,
        number: u8,
        written: u64,
        audio: crate::AudioConfig,
        pcm: &[i16],
    ) -> Result<u64, VideoError> {
        let channels = usize::from(audio.channels.max(1));
        let frames = pcm.len() / channels;
        if frames == 0 {
            return Ok(0);
        }
        let data: Vec<u8> = pcm[..frames * channels]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let time_us = mkv::sample_time_us(audio.sample_rate, written);
        let shared = Arc::clone(&self.run.as_ref().ok_or(VideoError::Cancelled)?.shared);
        {
            let mut state = shared.lock();
            if state.failed.is_some() {
                drop(state);
                return Err(self.stopped("writing audio"));
            }
            state.blocks.push_back(Block::Audio {
                track: number,
                time_us,
                data,
            });
        }
        shared.work.notify_one();
        Ok(frames as u64)
    }

    fn cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|cancel| cancel.load(Ordering::Relaxed))
    }

    /// ffmpeg stopped while `context`: wait for it and say why, in its own words.
    fn stopped(&mut self, context: &'static str) -> VideoError {
        let Some(mut run) = self.run.take() else {
            return VideoError::Cancelled;
        };
        // It no longer reads: give it a moment to end by itself, so its own words are in.
        let status = process::wait_at_most(&mut run.child, KILL_WAIT);
        let failed = run.shared.lock().failed.clone();
        run.kill();
        let fallback = match (status, failed) {
            (Some(status), _) if !status.success() => format!("ffmpeg exited with {status}"),
            (_, Some(why)) => why,
            _ => "ffmpeg ended early".to_owned(),
        };
        VideoError::Ffmpeg {
            context,
            message: run.output.last_words(&fallback),
        }
    }

    /// Finish the file: close ffmpeg's input, wait for it to write the file, then move the index
    /// to the front, rename `.partial` to the real name and label the audio tracks.
    ///
    /// # Errors
    /// [`VideoError::Ffmpeg`] or [`VideoError::Io`]; the partial file is deleted.
    pub fn finish(mut self) -> Result<EncodeSummary, VideoError> {
        let mut run = self.run.take().ok_or(VideoError::Cancelled)?;
        run.shared.lock().closed = true;
        run.shared.work.notify_all();
        if let Some(feeder) = run.feeder.take() {
            let _ = feeder.join();
        }
        // ffmpeg encodes what it still holds and writes the index; the export waits for it (as
        // for Media Foundation's `Finalize`).
        let status = run.child.wait();
        run.output.join();
        let failed = run.shared.lock().failed.take();
        match (&status, failed) {
            (Ok(status), None) if status.success() => {}
            (status, failed) => {
                let fallback = match status {
                    Ok(status) if !status.success() => format!("ffmpeg exited with {status}"),
                    Ok(_) => failed.unwrap_or_else(|| "ffmpeg failed".to_owned()),
                    Err(error) => error.to_string(),
                };
                let message = run.output.last_words(&fallback);
                return Err(VideoError::Ffmpeg {
                    context: "finishing the file",
                    message,
                });
            }
        }
        let mut placed = false;
        if self.config.faststart {
            let mut staged = self.partial.clone().into_os_string();
            staged.push("2");
            let staged = PathBuf::from(staged);
            match crate::faststart::move_index_to_front_stamped(
                &self.partial,
                &staged,
                self.config.created,
            ) {
                Ok(true) => match std::fs::rename(&staged, &self.config.path) {
                    Ok(()) => {
                        let _ = std::fs::remove_file(&self.partial);
                        placed = true;
                    }
                    Err(error) => {
                        let _ = std::fs::remove_file(&staged);
                        tracing::warn!(%error, "fast-start copy could not be renamed; keeping the plain file");
                    }
                },
                Ok(false) => {}
                Err(error) => {
                    let _ = std::fs::remove_file(&staged);
                    tracing::warn!(%error, "fast-start rewrite failed; keeping the plain file");
                }
            }
        }
        if !placed {
            std::fs::rename(&self.partial, &self.config.path)?;
        }
        self.owns_partial = false;
        if !self.extra_audio.is_empty() {
            // Name the audio tracks and keep the mixed one the only one players pick, exactly
            // as on Windows.
            let mut names = vec!["Mix"];
            names.extend(self.config.audio_tracks.iter().map(String::as_str));
            names.push("Mix");
            match crate::tracks::label_audio_tracks(&self.config.path, &names) {
                Ok(true) => {}
                Ok(false) => tracing::warn!("audio tracks could not be labelled"),
                Err(error) => tracing::warn!(%error, "audio tracks could not be labelled"),
            }
        }
        let bytes = std::fs::metadata(&self.config.path)?.len();
        Ok(EncodeSummary {
            path: self.config.path.clone(),
            bytes,
            frames: self.frames,
            duration_hns: self.config.frame_rate.frame_start_hns(self.frames),
            audio_frames: self.audio_frames,
            info: self.info.clone(),
        })
    }
}

impl Drop for Mp4Writer {
    /// Dropping an unfinished writer abandons the file: ffmpeg is ended and the partial file
    /// deleted.
    fn drop(&mut self) {
        if let Some(mut run) = self.run.take() {
            run.kill();
        }
        if self.owns_partial {
            let mut staged = self.partial.clone().into_os_string();
            staged.push("2");
            let _ = std::fs::remove_file(PathBuf::from(staged));
            if let Err(error) = std::fs::remove_file(&self.partial) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    // The file name only (players share logs).
                    tracing::warn!(%error, file = file_name(&self.partial), "could not delete a partial export");
                }
            }
        }
    }
}

/// The feeder thread: writes the queued blocks into ffmpeg's input, in order, until the queue is
/// closed and empty (then ffmpeg's input closes) or ffmpeg stops reading.
fn feed(shared: &Shared, mut stdin: ChildStdin) {
    loop {
        let block = {
            let mut state = shared.lock();
            loop {
                if let Some(block) = state.blocks.pop_front() {
                    break Some(block);
                }
                if state.closed {
                    break None;
                }
                state = shared
                    .work
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let Some(block) = block else {
            return;
        };
        let (track, time_us, data, video) = match block {
            Block::Video { time_us, data } => (mkv::VIDEO_TRACK, time_us, data, true),
            Block::Audio {
                track,
                time_us,
                data,
            } => (track, time_us, data, false),
        };
        let written = stdin
            .write_all(&mkv::block_header(track, time_us, data.len()))
            .and_then(|()| stdin.write_all(&data));
        {
            let mut state = shared.lock();
            if video {
                state.frames = state.frames.saturating_sub(1);
                if state.spare.len() <= FRAME_QUEUE {
                    state.spare.push(data);
                }
            }
            if let Err(error) = written {
                state.failed = Some(format!("ffmpeg stopped reading ({error})"));
                state.blocks.clear();
                state.frames = 0;
                drop(state);
                shared.room.notify_all();
                return;
            }
        }
        shared.room.notify_all();
    }
}

/// A file's own name, for messages and logs (never the folders above it).
fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}
