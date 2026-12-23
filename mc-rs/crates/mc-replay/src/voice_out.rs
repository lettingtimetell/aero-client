//! A small audio output for what the replay viewer plays beside the game's own sounds: the
//! microphone, desktop audio and the voice chat. The game's sounds play through the game's audio
//! engine; these streams are PCM, which that engine does not take, so they get an output of
//! their own on the same device, mixed by the system with the game's.
//!
//! The device is opened and owned by a helper thread (opening can take a few hundred
//! milliseconds, which must not stall a frame), like [`crate::mic::MicCapture`]. The game thread
//! pushes interleaved stereo `f32` frames at the device's rate ([`VoiceOutput::rate`], 0 until the
//! device is open); the device takes them in order and plays silence when there are none. Where
//! sound and silence meet, or sound that does not follow on, a [`Seam`] keeps it from clicking.

use std::collections::VecDeque;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// The variable that names a WAV file for what the device would play, in real time: for tests with
/// the whole client, where no device may be opened.
pub const TEST_FILE_ENV: &str = "MC_REPLAY_TEST_OUT";

/// The file that takes the place of every device, if the environment names one.
#[must_use]
pub fn test_file() -> Option<&'static Path> {
    static FILE: OnceLock<Option<PathBuf>> = OnceLock::new();
    let named = || std::env::var_os(TEST_FILE_ENV).filter(|path| !path.is_empty());
    FILE.get_or_init(|| named().map(PathBuf::from)).as_deref()
}

/// The most audio kept waiting (1 s at 48 kHz stereo); older frames are dropped.
const MAX_QUEUED: usize = 48_000 * 2;

/// Joins sound that does not fit together without a click: where the sound is cut off, what was
/// heard last swings out within some milliseconds, and what comes next comes in from silence.
#[derive(Debug, Clone, Default)]
pub struct Seam {
    /// The last sample that was given out, and how it differed from the one before.
    last: [f32; 2],
    slope: [f32; 2],
    /// What is left of the sound before the cut, and how fast that moves.
    old: [f32; 2],
    moves: [f32; 2],
    /// How far the new sound came in, 0 to 1.
    level: f32,
}

/// The new sound comes in within this many samples.
const COMES_IN: f32 = 240.0;
/// How stiffly the old sound is pulled to silence; it is gone after some 200 samples.
const STIFF: f32 = 0.04;
/// The fastest the old sound moves on, per sample: it is not to swing further than it did.
const FASTEST: f32 = 0.02;

impl Seam {
    /// The next sample does not follow from the last one.
    pub fn cut(&mut self) {
        self.old = self.last;
        self.moves = self.slope.map(|slope| slope.clamp(-FASTEST, FASTEST));
        self.level = 0.0;
    }

    /// The next sample, left and right.
    pub fn join(&mut self, sample: [f32; 2]) -> [f32; 2] {
        let mut out = [0.0; 2];
        for side in 0..2 {
            let (old, moves) = (&mut self.old[side], &mut self.moves[side]);
            *old += *moves;
            *moves -= STIFF * STIFF * *old + 2.0 * STIFF * *moves;
            if old.abs() + moves.abs() < 1e-6 {
                (*old, *moves) = (0.0, 0.0);
            }
            out[side] = sample[side] * self.level + *old;
            self.slope[side] = out[side] - self.last[side];
        }
        self.level = (self.level + 1.0 / COMES_IN).min(1.0);
        self.last = out;
        out
    }
}

/// What waits for the device.
#[derive(Debug, Default)]
struct Waiting {
    /// Interleaved stereo frames.
    queue: VecDeque<f32>,
    /// Nothing is taken now: silence.
    held: bool,
    /// The last sample the device got was sound from the queue.
    sounds: bool,
    seam: Seam,
}

impl Waiting {
    /// The device's next sample, left and right.
    fn next(&mut self) -> [f32; 2] {
        let sample = if self.held || self.queue.len() < 2 {
            None
        } else {
            self.queue.pop_front().zip(self.queue.pop_front())
        };
        if sample.is_some() != self.sounds {
            self.sounds = sample.is_some();
            self.seam.cut();
        }
        self.seam
            .join(sample.map_or([0.0; 2], |(left, right)| [left, right]))
    }
}

#[derive(Debug, Default)]
struct Shared {
    waiting: Mutex<Waiting>,
    rate: AtomicU32,
    /// How long it is from the moment the device takes a sample until it is heard, in
    /// microseconds: an average of what the system says.
    latency: AtomicU32,
    failed: AtomicBool,
    error: Mutex<Option<String>>,
}

impl Shared {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// An output device, open for the replay viewer. Dropping it closes it.
#[derive(Debug)]
pub struct VoiceOutput {
    shared: Arc<Shared>,
    stop: Option<mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl VoiceOutput {
    /// Start opening the output device called `device`, or the system's default one if there is
    /// none of that name. Never blocks; a failure shows in [`VoiceOutput::error`] and the output
    /// then takes frames and drops them.
    #[must_use]
    pub fn start(device: Option<&str>) -> VoiceOutput {
        let shared = Arc::new(Shared::default());
        let device = device.map(str::to_owned);
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let thread_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("mc-rs replay voices".into())
            .spawn(move || {
                if let Some(file) = test_file() {
                    if let Err(error) = into_file(file, &thread_shared, &stop_rx) {
                        tracing::warn!(%error, "the test file for the replay's sound");
                    }
                    return;
                }
                let fail = |error: String| {
                    tracing::warn!(%error, "replay voice output unavailable");
                    thread_shared.failed.store(true, Ordering::Relaxed);
                    *thread_shared
                        .error
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(error);
                };
                // A panic in a device call is this output's failure, not the
                // game's crash.
                crate::contained::run_helper(
                    "replay voice output",
                    || match open(device.as_deref(), &thread_shared) {
                        Ok(stream) => {
                            let _ = stop_rx.recv();
                            drop(stream);
                        }
                        Err(error) => fail(error),
                    },
                    fail,
                );
            })
            .ok();
        VoiceOutput {
            shared,
            stop: Some(stop_tx),
            thread,
        }
    }

    /// An output with no device behind it, at `rate`: what is pushed waits until a test plays the
    /// device ([`VoiceOutput::play`]). Never opens anything.
    #[must_use]
    pub fn fake(rate: u32) -> VoiceOutput {
        let shared = Arc::new(Shared::default());
        shared.rate.store(rate, Ordering::Relaxed);
        VoiceOutput {
            shared,
            stop: None,
            thread: None,
        }
    }

    /// The device's sample rate; 0 until it is open (or if it failed).
    #[must_use]
    pub fn rate(&self) -> u32 {
        self.shared.rate.load(Ordering::Relaxed)
    }

    /// Queue interleaved stereo frames to play after what is already queued.
    pub fn push(&self, stereo: &[f32]) {
        let queue = &mut self.shared.waiting().queue;
        queue.extend(stereo.iter().copied());
        let excess = queue.len().saturating_sub(MAX_QUEUED);
        if excess > 0 {
            queue.drain(..excess + excess % 2);
        }
    }

    /// Stereo frames queued and not yet played.
    #[must_use]
    pub fn queued_frames(&self) -> usize {
        self.shared.waiting().queue.len() / 2
    }

    /// How long it takes from the device's queue to the ear, in seconds; 0 while nobody knows.
    #[must_use]
    pub fn latency(&self) -> f64 {
        f64::from(self.shared.latency.load(Ordering::Relaxed)) / 1e6
    }

    /// Drop everything queued (a seek): what is pushed next need not follow on.
    pub fn clear(&self) {
        let mut waiting = self.shared.waiting();
        waiting.queue.clear();
        waiting.seam.cut();
    }

    /// Stand still, or go on: what is queued waits as long as this is on (a pause).
    pub fn hold(&self, hold: bool) {
        self.shared.waiting().held = hold;
    }

    /// What the device plays next, `frames` stereo frames: for a [`VoiceOutput::fake`] in tests.
    #[must_use]
    pub fn play(&self, frames: usize) -> Vec<f32> {
        let mut waiting = self.shared.waiting();
        (0..frames).flat_map(|_| waiting.next()).collect()
    }

    /// Why the device is not playing, if it failed.
    #[must_use]
    pub fn error(&self) -> Option<String> {
        if !self.shared.failed.load(Ordering::Relaxed) {
            return None;
        }
        self.shared
            .error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for VoiceOutput {
    /// Never waits (the game thread drops it when a replay closes): the helper thread closes the
    /// device by itself once told.
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        drop(self.thread.take());
    }
}

/// Be the device until `stop`: whatever it would have played by now goes into a WAV file, `path`
/// for the first time the output opens, and one with a number after its name for each later time.
fn into_file(path: &Path, shared: &Shared, stop: &mpsc::Receiver<()>) -> io::Result<()> {
    const RATE: u32 = 48_000;
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let numbered = |n: u32| match n {
        1 => path.to_path_buf(),
        _ => path.with_file_name(format!("{stem}-{n}.wav")),
    };
    let free = (1..).map(numbered).find(|path| !path.exists());
    let mut file = BufWriter::new(std::fs::File::create(free.unwrap_or_default())?);
    // Nobody knows yet how long it gets: as long as such a file can be.
    let mut head = Vec::with_capacity(44);
    head.extend_from_slice(b"RIFF\xff\xff\xff\xffWAVEfmt ");
    head.extend_from_slice(&16u32.to_le_bytes());
    head.extend_from_slice(&[1, 0, 2, 0]);
    head.extend_from_slice(&RATE.to_le_bytes());
    head.extend_from_slice(&(RATE * 4).to_le_bytes());
    head.extend_from_slice(&[4, 0, 16, 0]);
    head.extend_from_slice(b"data\xff\xff\xff\xff");
    file.write_all(&head)?;
    let begun = Instant::now();
    shared.rate.store(RATE, Ordering::Relaxed);
    let mut played = 0;
    let every = Duration::from_millis(10);
    while let Err(mpsc::RecvTimeoutError::Timeout) = stop.recv_timeout(every) {
        let due = begun.elapsed().as_micros() * u128::from(RATE) / 1_000_000;
        let mut waiting = shared.waiting();
        let sound: Vec<u8> = (played..due)
            .flat_map(|_| waiting.next())
            .flat_map(|sample| ((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes())
            .collect();
        drop(waiting);
        file.write_all(&sound)?;
        file.flush()?;
        played = due;
    }
    Ok(())
}

fn open(name: Option<&str>, shared: &Arc<Shared>) -> Result<cpal::Stream, String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let host = cpal::default_host();
    let named = name.and_then(|name| {
        let is_it = |device: &cpal::Device| {
            let about = device.description();
            about.is_ok_and(|about| about.name() == name)
        };
        host.output_devices().ok()?.find(is_it)
    });
    let device = named
        .or_else(|| host.default_output_device())
        .ok_or_else(|| "no default output device".to_owned())?;
    let supported = device
        .default_output_config()
        .map_err(|e| format!("output config: {e}"))?;
    let format = supported.sample_format();
    let config = supported.config();
    let stream = match format {
        cpal::SampleFormat::F32 => build::<f32>(&device, config, shared),
        cpal::SampleFormat::I16 => build::<i16>(&device, config, shared),
        cpal::SampleFormat::U16 => build::<u16>(&device, config, shared),
        cpal::SampleFormat::I32 => build::<i32>(&device, config, shared),
        other => return Err(format!("unsupported output sample format {other:?}")),
    }?;
    stream.play().map_err(|e| format!("output start: {e}"))?;
    shared.rate.store(config.sample_rate, Ordering::Relaxed);
    tracing::info!(
        rate = config.sample_rate,
        channels = config.channels,
        ?format,
        "replay voice output open"
    );
    Ok(stream)
}

fn build<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    shared: &Arc<Shared>,
) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample + cpal::FromSample<f32> + Send + 'static,
{
    use cpal::traits::DeviceTrait;
    let channels = usize::from(config.channels.max(1));
    let data_shared = Arc::clone(shared);
    device
        .build_output_stream::<T, _, _>(
            config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                let at = info.timestamp();
                let takes = at.playback.duration_since(at.callback).as_micros();
                let before = data_shared.latency.load(Ordering::Relaxed);
                let average = (before * 15 + takes.min(200_000) as u32) / 16;
                data_shared.latency.store(average, Ordering::Relaxed);
                let mut waiting = data_shared.waiting();
                for frame in data.chunks_mut(channels) {
                    let [left, right] = waiting.next();
                    for (index, sample) in frame.iter_mut().enumerate() {
                        let value = match index {
                            0 => left,
                            1 => right,
                            _ => 0.0,
                        };
                        *sample = <T as cpal::Sample>::from_sample(value.clamp(-1.0, 1.0));
                    }
                }
            },
            |error| tracing::warn!(%error, "replay voice output stream error"),
            None,
        )
        .map_err(|e| format!("output stream: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tone of 300 Hz at half of full scale, interleaved, from sample `from` on.
    fn tone(from: usize, frames: usize) -> Vec<f32> {
        let at = |n: usize| (n as f32 * 300.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5;
        (from..from + frames)
            .flat_map(|n| [at(n), -at(n)])
            .collect()
    }

    /// The largest bend of the left side: a click is one the tone has not.
    fn bend(sound: &[f32]) -> f32 {
        let left: Vec<f32> = sound.iter().step_by(2).copied().collect();
        let bends = left.windows(3).map(|w| (w[0] - 2.0 * w[1] + w[2]).abs());
        bends.fold(0.0, f32::max)
    }

    /// What is pushed comes out as it is once it came in, and nothing clicks where it begins,
    /// runs dry, is thrown away or stands still.
    #[test]
    fn the_device_gets_what_was_pushed_without_clicks() {
        let out = VoiceOutput::fake(48_000);
        assert_eq!((out.rate(), out.latency()), (48_000, 0.0));
        let own = bend(&tone(0, 1_000));
        out.push(&tone(37, 2_000));
        let mut heard = out.play(1_000);
        assert_eq!(heard[600..], tone(337, 700)[..], "after it came in");
        // A jump: other sound at once.
        out.clear();
        assert_eq!(out.queued_frames(), 0);
        out.push(&tone(5_011, 1_000));
        // It runs dry after a thousand.
        heard.extend(out.play(1_600));
        assert!(heard[heard.len() - 200..].iter().all(|s| *s == 0.0));
        // It stands still in the middle, and goes on where it stood.
        out.push(&tone(0, 2_000));
        heard.extend(out.play(700));
        out.hold(true);
        heard.extend(out.play(900));
        assert!(heard[heard.len() - 200..].iter().all(|s| *s == 0.0));
        assert_eq!(out.queued_frames(), 1_300);
        out.hold(false);
        let on = out.play(1_000);
        assert_eq!(on[600..], tone(1_000, 700)[..]);
        heard.extend(on);
        let all = bend(&heard);
        assert!(all < own + 0.004, "{all} against {own}");
        assert!(heard.iter().all(|sample| sample.abs() < 0.6));
    }

    /// In the place of the device, a file gets what the device would have played, silence too.
    #[test]
    fn a_file_can_be_the_device() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("heard.wav");
        for (n, name) in ["heard.wav", "heard-2.wav"].into_iter().enumerate() {
            let out = VoiceOutput::fake(48_000);
            out.push(&tone(37, 2_400));
            let (stop, stopped) = mpsc::channel();
            let shared = Arc::clone(&out.shared);
            let path = path.clone();
            let device = std::thread::spawn(move || into_file(&path, &shared, &stopped));
            std::thread::sleep(Duration::from_millis(200));
            drop(stop);
            device.join().expect("no panic").expect("written");
            let bytes = std::fs::read(dir.path().join(name)).expect("there");
            let sound: Vec<i16> = bytes[44..]
                .chunks_exact(2)
                .map(|two| i16::from_le_bytes([two[0], two[1]]))
                .collect();
            // At least 150 ms: the 50 of the tone, then silence.
            assert!(sound.len() > 2 * 7_200, "file {n}: {}", sound.len());
            let expected = tone(37, 2_400);
            let same = std::iter::zip(&sound[600..4_800], &expected[600..4_800])
                .all(|(is, was)| (f32::from(*is) / 32767.0 - was).abs() < 1e-3);
            assert!(same, "file {n}");
            let end = &sound[sound.len() - 2_000..];
            assert!(end.iter().all(|sample| *sample == 0));
        }
    }

    /// Only a second waits; what is older is dropped.
    #[test]
    fn no_more_than_a_second_waits() {
        let out = VoiceOutput::fake(48_000);
        out.push(&tone(0, 40_000));
        out.push(&tone(40_000, 40_000));
        assert_eq!(out.queued_frames(), 48_000);
        let heard = out.play(1_000);
        assert_eq!(heard[600..], tone(32_300, 700)[..]);
    }
}
