//! Devices that are files, in real time: a microphone that hears a made-up voice or a WAV file,
//! and an output that writes a WAV file.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::Thread;
use std::time::{Duration, Instant};

use super::{
    ring, Backend, DeviceNames, FromDevice, Input, OpenError, Opened, Output, Signs, TestDevices,
    TestMicrophone, ToDevice, INPUT_RING_SECONDS, OUTPUT_RING_SECONDS,
};
use crate::codec::RATE;
use crate::testing::{read_wav, MadeUpVoice, WavWriter};

const MICROPHONE: &str = "Test microphone";
const OUTPUT: &str = "Test output";
/// How often a device calls.
pub(super) const CALLS_PER_SECOND: u32 = 100;
/// The longest silence written for the time the output was closed.
const LONGEST_GAP: Duration = Duration::from_secs(600);

pub(super) struct FileDevices {
    devices: TestDevices,
    /// The file for what is heard, from the first time the output is open.
    heard: Arc<Mutex<Option<Heard>>>,
}

struct Heard {
    file: WavWriter,
    started: Instant,
    /// Samples of one channel written so far.
    written: u64,
}

impl FileDevices {
    pub(super) fn new(devices: TestDevices) -> FileDevices {
        FileDevices {
            devices,
            heard: Arc::default(),
        }
    }
}

/// A device's thread, until it is dropped.
pub(super) struct Running {
    over: Arc<AtomicBool>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Relaxed);
    }
}

/// Calls `call` every 10 ms until the device is closed. A computer that was busy is caught up
/// with, as a real device's buffer would.
pub(super) fn run(
    name: &str,
    mut call: impl FnMut() + Send + 'static,
) -> Result<Running, OpenError> {
    let over = Arc::new(AtomicBool::new(false));
    let ended = Arc::clone(&over);
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let every = Duration::from_secs(1) / CALLS_PER_SECOND;
            let mut next = Instant::now() + every;
            while !ended.load(Ordering::Relaxed) {
                let now = Instant::now();
                if let Some(left) = next.checked_duration_since(now) {
                    std::thread::sleep(left);
                    continue;
                }
                if now.duration_since(next) > Duration::from_secs(1) {
                    next = now;
                }
                next += every;
                call();
            }
        })
        .map_err(|error| OpenError::Missing(error.to_string()))?;
    Ok(Running { over })
}

impl Backend for FileDevices {
    fn names(&self) -> DeviceNames {
        DeviceNames {
            inputs: vec![MICROPHONE.to_owned()],
            outputs: vec![OUTPUT.to_owned()],
        }
    }

    fn open_input(&self, name: &str, voice: Thread) -> Result<Opened<Input>, OpenError> {
        let (rate, mut hear): (u32, Box<dyn FnMut() -> f32 + Send>) = match &self.devices.microphone
        {
            TestMicrophone::Silence => (RATE as u32, Box::new(|| 0.0)),
            TestMicrophone::Voice(number) => {
                let mut speaker = MadeUpVoice::new(*number);
                (RATE as u32, Box::new(move || speaker.sample()))
            }
            TestMicrophone::Wav(path) => {
                let (rate, sound) =
                    read_wav(path).map_err(|error| OpenError::Missing(error.to_string()))?;
                let mut at = 0;
                let next = move || {
                    let sample = sound.get(at).copied().unwrap_or(0.0);
                    at = (at + 1) % sound.len().max(1);
                    sample
                };
                (rate, Box::new(next))
            }
        };
        let signs = Arc::new(Signs::default());
        let (samples, end) = ring(INPUT_RING_SECONDS, rate, 1);
        let mut from = FromDevice {
            ring: samples,
            channels: 1,
            signs: Arc::clone(&signs),
            voice,
        };
        let mut block = Vec::new();
        // At 44.1 kHz and other rates that are no multiple of the calls, the rest is owed.
        let mut owed = 0;
        let running = run("mc-voice-test-mic", move || {
            owed += rate;
            block.clear();
            block.extend((0..owed / CALLS_PER_SECOND).map(|_| hear()));
            owed %= CALLS_PER_SECOND;
            from.push(&block, |sample| sample);
        })?;
        Ok(Opened {
            end: Input { samples: end, rate },
            signs,
            name: MICROPHONE.to_owned(),
            instead: !name.is_empty() && name != MICROPHONE,
            stream: Box::new(running),
        })
    }

    fn open_output(&self, name: &str, voice: Thread) -> Result<Opened<Output>, OpenError> {
        let rate = RATE as u32;
        let signs = Arc::new(Signs::default());
        let (end, samples) = ring(OUTPUT_RING_SECONDS, rate, 2);
        let mut to = ToDevice::new(samples, 2, Arc::clone(&signs), voice);
        let heard = Arc::clone(&self.heard);
        {
            let mut heard = heard.lock().unwrap_or_else(PoisonError::into_inner);
            if heard.is_none() {
                if let Some(path) = &self.devices.output {
                    let file = WavWriter::create(path, rate, 2)
                        .map_err(|error| OpenError::Missing(error.to_string()))?;
                    *heard = Some(Heard {
                        file,
                        started: Instant::now(),
                        written: 0,
                    });
                }
            }
            if let Some(heard) = heard.as_mut() {
                let due = heard.started.elapsed().as_secs_f64() * f64::from(rate);
                let gap = (due as u64)
                    .saturating_sub(heard.written)
                    .min(LONGEST_GAP.as_secs() * u64::from(rate));
                let silence = [0.0; 2 * 480];
                let mut left = gap;
                while left > 0 {
                    let now = left.min(480);
                    if heard.file.write(&silence[..2 * now as usize]).is_err() {
                        break;
                    }
                    left -= now;
                }
                heard.written += gap;
            }
        }
        let mut block = vec![0.0f32; 2 * (rate / CALLS_PER_SECOND) as usize];
        let running = run("mc-voice-test-out", move || {
            to.pull(&mut block, |sample| sample);
            let mut heard = heard.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(heard) = heard.as_mut() {
                // A full disk ends the file, not the test.
                let _ = heard.file.write(&block);
                heard.written += block.len() as u64 / 2;
            }
        })?;
        Ok(Opened {
            end: Output {
                samples: end,
                rate,
                signs: Arc::clone(&signs),
            },
            signs,
            name: OUTPUT.to_owned(),
            instead: !name.is_empty() && name != OUTPUT,
            stream: Box::new(running),
        })
    }
}
