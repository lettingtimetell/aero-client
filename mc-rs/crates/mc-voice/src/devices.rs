//! Microphones and speakers: the system's, or files for tests.
//!
//! - [`system`] opens real devices, [`files`] pretends with files. Both hand the voice thread the
//!   end of a ring; the device's callback only moves samples between the ring and the device.
//! - A [`Keeper`] keeps one device open for as long as it is wanted, on a thread of its own,
//!   because opening a device can take seconds: the chosen one, or the system's default until the
//!   chosen one is there (again).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::Thread;

#[cfg(test)]
pub(crate) mod booth;
mod files;
mod keeper;
mod system;

pub(crate) use keeper::Keeper;

/// The environment variable that keeps every real device closed: anything but empty or `0`.
pub const NO_AUDIO_ENV: &str = "MC_NO_AUDIO";

/// Whether [`NO_AUDIO_ENV`] keeps every real device closed. Then none is even listed.
#[must_use]
pub fn no_audio_requested() -> bool {
    std::env::var_os(NO_AUDIO_ENV).is_some_and(|value| !value.is_empty() && value != "0")
}

/// Which devices the voice chat uses.
#[derive(Debug, Clone, Default)]
pub enum Devices {
    /// The system's devices (none while [`NO_AUDIO_ENV`] is set).
    #[default]
    System,
    /// Files instead of devices, in real time. For test builds: nothing is recorded or played.
    Test(TestDevices),
}

/// Files instead of devices.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TestDevices {
    /// What the microphone hears.
    pub microphone: TestMicrophone,
    /// Where to write what the player would hear (WAV, 48 kHz, stereo); `None` throws it away.
    /// The file's time is the real time since the output was first opened: while it is closed,
    /// silence is written.
    pub output: Option<PathBuf>,
}

/// What a test microphone hears.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum TestMicrophone {
    /// Nothing at all.
    #[default]
    Silence,
    /// A made-up voice that speaks in sentences with pauses. Another number is another voice.
    Voice(u32),
    /// A WAV file (16-bit or float, any rate), over and over.
    Wav(PathBuf),
}

impl TestDevices {
    /// The variable that names a test microphone: `silence`, `voice` or `voice:NUMBER`, or the
    /// path of a WAV file.
    pub const MICROPHONE_ENV: &'static str = "MC_VOICE_TEST_MIC";
    /// The variable that names the WAV file for what the player would hear.
    pub const OUTPUT_ENV: &'static str = "MC_VOICE_TEST_OUT";

    /// The test devices the environment asks for, `None` when it names neither.
    #[must_use]
    pub fn from_env() -> Option<TestDevices> {
        let microphone = std::env::var(Self::MICROPHONE_ENV).ok();
        let output = std::env::var_os(Self::OUTPUT_ENV).filter(|path| !path.is_empty());
        if microphone.is_none() && output.is_none() {
            return None;
        }
        Some(TestDevices {
            microphone: TestMicrophone::parse(microphone.as_deref().unwrap_or("")),
            output: output.map(PathBuf::from),
        })
    }
}

impl TestMicrophone {
    /// Reads `silence` (or nothing), `voice`, `voice:NUMBER`, or a WAV file's path.
    #[must_use]
    pub fn parse(text: &str) -> TestMicrophone {
        if text.is_empty() || text == "silence" {
            return TestMicrophone::Silence;
        }
        if text == "voice" {
            return TestMicrophone::Voice(1);
        }
        if let Some(number) = text.strip_prefix("voice:").and_then(|n| n.parse().ok()) {
            return TestMicrophone::Voice(number);
        }
        TestMicrophone::Wav(PathBuf::from(text))
    }
}

/// The names of the devices the system has, for the player's choice.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceNames {
    /// Microphones and other inputs.
    pub inputs: Vec<String>,
    /// Speakers and headphones.
    pub outputs: Vec<String>,
}

/// How a device is doing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DeviceState {
    /// Not needed now, so not open.
    #[default]
    Closed,
    /// Being opened.
    Opening,
    /// Open and running.
    Open {
        /// The device's name.
        name: String,
        /// The player's choice is not there: this is the system's default instead.
        instead: bool,
    },
    /// No such device, or it can't be opened. Tried again every few seconds.
    Missing,
    /// The system doesn't let the game use it (a microphone that privacy settings block).
    Denied,
    /// [`NO_AUDIO_ENV`] keeps every device closed.
    Disabled,
}

impl DeviceState {
    /// Open and running.
    #[must_use]
    pub fn is_open(&self) -> bool {
        matches!(self, DeviceState::Open { .. })
    }
}

/// What a device's callbacks leave for the other threads to see.
#[derive(Debug, Default)]
pub(crate) struct Signs {
    /// How often the device called.
    calls: AtomicU32,
    /// The most samples (of one channel) it moved in one call since somebody asked.
    largest: AtomicU32,
    /// Samples of one channel an output had to go without.
    missed: AtomicU32,
    /// The stream has ended and has to be opened again.
    broken: AtomicBool,
}

impl Signs {
    fn called(&self, samples: usize) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.largest.fetch_max(
            u32::try_from(samples).unwrap_or(u32::MAX),
            Ordering::Relaxed,
        );
    }

    /// The most samples of one channel the device moved in one call since this was asked last.
    pub(crate) fn take_largest(&self) -> usize {
        self.largest.swap(0, Ordering::Relaxed) as usize
    }

    /// How many samples of one channel an output had to go without so far.
    pub(crate) fn missed(&self) -> u32 {
        self.missed.load(Ordering::Relaxed)
    }
}

/// The voice thread's end of an open microphone.
pub(crate) struct Input {
    /// One channel at `rate`, as the device brings it.
    pub(crate) samples: rtrb::Consumer<f32>,
    pub(crate) rate: u32,
}

/// The voice thread's end of an open output.
pub(crate) struct Output {
    /// Left and right by turns, at `rate`.
    pub(crate) samples: rtrb::Producer<f32>,
    pub(crate) rate: u32,
    pub(crate) signs: Arc<Signs>,
}

/// A device that was opened: the end for the voice thread, and what keeps it open.
pub(crate) struct Opened<T> {
    end: T,
    signs: Arc<Signs>,
    name: String,
    instead: bool,
    /// Dropping it closes the device.
    stream: Box<dyn std::any::Any>,
}

/// Why a device could not be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OpenError {
    Missing(String),
    Denied,
    Disabled,
}

/// Opens devices. A name is one of [`Backend::names`]; empty, or one that is not there: the
/// system's default. The voice thread is woken whenever sound came or went.
pub(crate) trait Backend: Send + Sync {
    /// Asks the system, which can take a while.
    fn names(&self) -> DeviceNames;
    fn open_input(&self, name: &str, voice: Thread) -> Result<Opened<Input>, OpenError>;
    fn open_output(&self, name: &str, voice: Thread) -> Result<Opened<Output>, OpenError>;
}

/// The backend for `devices`.
pub(crate) fn backend(devices: Devices) -> Arc<dyn Backend> {
    match devices {
        Devices::System if no_audio_requested() => Arc::new(NoDevices),
        Devices::System => Arc::new(system::SystemDevices),
        Devices::Test(devices) => Arc::new(files::FileDevices::new(devices)),
    }
}

/// What [`NO_AUDIO_ENV`] leaves.
struct NoDevices;

impl Backend for NoDevices {
    fn names(&self) -> DeviceNames {
        DeviceNames::default()
    }

    fn open_input(&self, _: &str, _: Thread) -> Result<Opened<Input>, OpenError> {
        Err(OpenError::Disabled)
    }

    fn open_output(&self, _: &str, _: Thread) -> Result<Opened<Output>, OpenError> {
        Err(OpenError::Disabled)
    }
}

/// Room in a microphone's ring, in seconds: the voice thread is never that late.
const INPUT_RING_SECONDS: f32 = 0.5;
/// Room in an output's ring.
const OUTPUT_RING_SECONDS: f32 = 0.25;

/// The two ends of a ring for `seconds` of sound.
fn ring(seconds: f32, rate: u32, channels: usize) -> (rtrb::Producer<f32>, rtrb::Consumer<f32>) {
    let samples = (seconds * rate as f32) as usize;
    rtrb::RingBuffer::new(samples.max(64) * channels)
}

/// The device's side of a microphone's ring.
struct FromDevice {
    ring: rtrb::Producer<f32>,
    channels: usize,
    signs: Arc<Signs>,
    voice: Thread,
}

impl FromDevice {
    /// Takes interleaved samples: the average of the channels goes on. What finds no room is
    /// lost; that only happens when the voice thread stands still.
    fn push<T: Copy>(&mut self, data: &[T], to_f32: impl Fn(T) -> f32) {
        let channels = self.channels.max(1);
        let scale = 1.0 / channels as f32;
        let samples = data.len() / channels;
        for frame in data.chunks_exact(channels) {
            let sum: f32 = frame.iter().map(|sample| to_f32(*sample)).sum();
            if self.ring.push(sum * scale).is_err() {
                break;
            }
        }
        self.signs.called(samples);
        self.voice.unpark();
    }
}

/// The device's side of an output's ring.
struct ToDevice {
    ring: rtrb::Consumer<f32>,
    channels: usize,
    signs: Arc<Signs>,
    voice: Thread,
    /// The last samples of both sides. When the ring runs dry they die away instead of ending
    /// in a click.
    last: [f32; 2],
    /// How loud the ring's sound is, 0 to 1: after a gap it comes back within a millisecond.
    back: f32,
}

impl ToDevice {
    fn new(
        ring: rtrb::Consumer<f32>,
        channels: usize,
        signs: Arc<Signs>,
        voice: Thread,
    ) -> ToDevice {
        ToDevice {
            ring,
            channels,
            signs,
            voice,
            last: [0.0; 2],
            back: 0.0,
        }
    }

    /// Fills interleaved samples: left and right on the first two channels, their average on a
    /// single one, silence on all others.
    fn pull<T: Copy>(&mut self, data: &mut [T], from_f32: impl Fn(f32) -> T) {
        let channels = self.channels.max(1);
        let silence = from_f32(0.0);
        let samples = data.len() / channels;
        let mut missed = 0;
        for frame in data.chunks_exact_mut(channels) {
            let mut both = [0.0f32; 2];
            if self.ring.slots() >= 2 && self.ring.pop_entire_slice(&mut both).is_ok() {
                self.back = (self.back + 0.02).min(1.0);
                self.last = both.map(|side| side * self.back);
            } else {
                missed += 1;
                self.back = 0.0;
                self.last = self.last.map(|side| side * 0.98);
            }
            let [left, right] = self.last;
            match frame {
                [one] => *one = from_f32((left + right) * 0.5),
                [first, second, others @ ..] => {
                    *first = from_f32(left);
                    *second = from_f32(right);
                    others.fill(silence);
                }
                [] => {}
            }
        }
        if missed > 0 {
            self.signs.missed.fetch_add(missed, Ordering::Relaxed);
        }
        self.signs.called(samples);
        self.voice.unpark();
    }
}

/// `names` with every repeat made unique, in order: the second "Speakers" becomes "Speakers (2)",
/// the third "Speakers (3)", skipping a number that another device already has as its own name.
/// The game's sound options name outputs the same way.
fn unique_names(names: Vec<String>) -> Vec<String> {
    let mut taken: std::collections::HashSet<String> = names.iter().cloned().collect();
    let mut seen = std::collections::HashSet::new();
    names
        .into_iter()
        .map(|name| {
            if seen.insert(name.clone()) {
                return name;
            }
            let mut number = 2usize;
            let unique = loop {
                let candidate = format!("{name} ({number})");
                if taken.insert(candidate.clone()) {
                    break candidate;
                }
                number += 1;
            };
            seen.insert(unique.clone());
            unique
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_names_get_numbers() {
        let names = ["A", "B", "A", "A (2)", "A", "B"]
            .map(String::from)
            .to_vec();
        assert_eq!(
            unique_names(names),
            ["A", "B", "A (3)", "A (2)", "A (4)", "B (2)"]
        );
    }

    #[test]
    fn test_microphones_are_named_in_words() {
        assert_eq!(TestMicrophone::parse(""), TestMicrophone::Silence);
        assert_eq!(TestMicrophone::parse("silence"), TestMicrophone::Silence);
        assert_eq!(TestMicrophone::parse("voice"), TestMicrophone::Voice(1));
        assert_eq!(TestMicrophone::parse("voice:12"), TestMicrophone::Voice(12));
        for file in ["voice:x", "a.wav", "voices"] {
            assert_eq!(
                TestMicrophone::parse(file),
                TestMicrophone::Wav(file.into())
            );
        }
    }

    #[test]
    fn a_microphone_with_many_channels_becomes_one() {
        let (ring, mut end) = rtrb::RingBuffer::new(4);
        let signs = Arc::new(Signs::default());
        let mut device = FromDevice {
            ring,
            channels: 2,
            signs: Arc::clone(&signs),
            voice: std::thread::current(),
        };
        device.push(&[0.5f32, -0.5, 1.0, 0.0], |sample| sample);
        assert_eq!(end.pop(), Ok(0.0));
        assert_eq!(end.pop(), Ok(0.5));
        // More than there is room for is lost, and nothing breaks.
        device.push(&[i16::MIN; 20], |sample| f32::from(sample) / 32_768.0);
        assert_eq!(end.slots(), 4);
        assert_eq!(end.pop(), Ok(-1.0));
        assert_eq!(signs.take_largest(), 10);
        assert_eq!(signs.take_largest(), 0);
        assert_eq!(signs.calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn an_output_that_runs_dry_dies_away_without_a_click() {
        let (mut end, ring) = rtrb::RingBuffer::new(4096);
        let signs = Arc::new(Signs::default());
        let mut device = ToDevice::new(ring, 4, Arc::clone(&signs), std::thread::current());
        let mut heard = vec![9.0f32; 4 * 1000];
        for _ in 0..600 {
            end.push_entire_slice(&[0.5, -0.25]).expect("room");
        }
        device.pull(&mut heard, |sample| sample);
        for _ in 0..500 {
            end.push_entire_slice(&[0.5, -0.25]).expect("room");
        }
        let mut again = vec![9.0f32; 4 * 500];
        device.pull(&mut again, |sample| sample);
        heard.extend(again);
        let left: Vec<f32> = heard.chunks(4).map(|frame| frame[0]).collect();
        let right: Vec<f32> = heard.chunks(4).map(|frame| frame[1]).collect();
        assert!(heard
            .chunks(4)
            .all(|frame| frame[2] == 0.0 && frame[3] == 0.0));
        assert_eq!(left[599], 0.5);
        assert!(left[999].abs() < 1e-3);
        assert_eq!(left[1499], 0.5);
        for (left, right) in left.iter().zip(&right) {
            assert!((left + 2.0 * right).abs() < 1e-6, "the sides stay in step");
        }
        for pair in left.windows(2) {
            assert!((pair[1] - pair[0]).abs() < 0.02, "{pair:?}");
        }
        assert_eq!(signs.missed(), 400);

        // One channel hears both sides.
        let (mut end, ring) = rtrb::RingBuffer::new(4096);
        let mut device = ToDevice::new(ring, 1, signs, std::thread::current());
        for _ in 0..100 {
            end.push_entire_slice(&[0.5, -0.25]).expect("room");
        }
        let mut heard = [0i16; 100];
        device.pull(&mut heard, |sample| (sample * 32_767.0) as i16);
        assert_eq!(heard[99], 4095);
    }

    /// Test runs set [`NO_AUDIO_ENV`]: then nothing real is listed or opened.
    #[test]
    fn no_audio_keeps_every_device_closed() {
        if !no_audio_requested() {
            // Somebody runs the tests with the variable off on purpose.
            return;
        }
        let devices = backend(Devices::System);
        assert_eq!(devices.names(), DeviceNames::default());
        let voice = std::thread::current();
        assert_eq!(
            devices.open_input("", voice.clone()).err(),
            Some(OpenError::Disabled)
        );
        assert_eq!(
            devices.open_output("", voice).err(),
            Some(OpenError::Disabled)
        );
    }
}
