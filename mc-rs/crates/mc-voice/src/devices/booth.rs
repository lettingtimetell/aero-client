//! Devices in memory, for tests: what the microphone heard and what the output played, with the
//! time of each.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::Thread;
use std::time::Instant;

use super::files::{run, CALLS_PER_SECOND};
use super::{
    ring, Backend, DeviceNames, FromDevice, Input, OpenError, Opened, Output, Signs, ToDevice,
    INPUT_RING_SECONDS, OUTPUT_RING_SECONDS,
};
use crate::codec::RATE;
use crate::testing::MadeUpVoice;

/// Samples of a device's call.
const CALL: usize = RATE / CALLS_PER_SECOND as usize;

/// A sound that was recorded or played since a device was opened last.
#[derive(Debug, Clone)]
pub(crate) struct Track {
    /// When its first sample was in the air.
    pub(crate) began: Instant,
    pub(crate) sound: Vec<f32>,
    /// The other side of an output.
    pub(crate) right: Vec<f32>,
}

impl Track {
    fn new(began: Instant) -> Track {
        Track {
            began,
            sound: Vec::new(),
            right: Vec::new(),
        }
    }

    /// The sound from `from` on, silent where there is none.
    pub(crate) fn since(&self, from: Instant) -> Vec<f32> {
        let early = from.saturating_duration_since(self.began).as_secs_f64() * RATE as f64;
        let late = self.began.saturating_duration_since(from).as_secs_f64() * RATE as f64;
        let mut sound = vec![0.0; late.round() as usize];
        sound.extend(self.sound.iter().skip(early.round() as usize));
        sound
    }
}

/// A made-up voice in front of a microphone, and somebody who hears the output.
#[derive(Default)]
pub(crate) struct Booth {
    /// Which made-up voice; 0 is silence.
    voice: u32,
    said: Arc<Mutex<Option<Track>>>,
    heard: Arc<Mutex<Option<Track>>>,
    /// How many devices were opened.
    pub(crate) inputs: AtomicU32,
    pub(crate) outputs: AtomicU32,
    /// The output's sample rate, a whole multiple of 48 kHz; 0 is 48 kHz.
    pub(crate) output_rate: AtomicU32,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Booth {
    pub(crate) fn new(voice: u32) -> Arc<Booth> {
        Arc::new(Booth {
            voice,
            ..Booth::default()
        })
    }

    pub(crate) fn said(&self) -> Track {
        lock(&self.said).clone().expect("an open microphone")
    }

    pub(crate) fn heard(&self) -> Track {
        lock(&self.heard).clone().expect("an open output")
    }
}

impl Backend for Booth {
    fn names(&self) -> DeviceNames {
        DeviceNames {
            inputs: vec!["Booth".to_owned()],
            outputs: vec!["Booth".to_owned()],
        }
    }

    fn open_input(&self, _: &str, voice: Thread) -> Result<Opened<Input>, OpenError> {
        self.inputs.fetch_add(1, Ordering::Relaxed);
        let rate = RATE as u32;
        let signs = Arc::new(Signs::default());
        let (samples, end) = ring(INPUT_RING_SECONDS, rate, 1);
        let mut from = FromDevice {
            ring: samples,
            channels: 1,
            signs: Arc::clone(&signs),
            voice,
        };
        let mut speaker = (self.voice > 0).then(|| MadeUpVoice::new(self.voice));
        let said = Arc::clone(&self.said);
        *lock(&said) = Some(Track::new(Instant::now()));
        let running = run("mc-voice-test-mic", move || {
            let block: Vec<f32> = (0..CALL)
                .map(|_| speaker.as_mut().map_or(0.0, MadeUpVoice::sample))
                .collect();
            if let Some(track) = lock(&said).as_mut() {
                track.sound.extend_from_slice(&block);
            }
            from.push(&block, |sample| sample);
        })?;
        Ok(Opened {
            end: Input { samples: end, rate },
            signs,
            name: "Booth".to_owned(),
            instead: false,
            stream: Box::new(running),
        })
    }

    fn open_output(&self, _: &str, voice: Thread) -> Result<Opened<Output>, OpenError> {
        self.outputs.fetch_add(1, Ordering::Relaxed);
        let rate = self.output_rate.load(Ordering::Relaxed).max(RATE as u32);
        let times = rate as usize / RATE;
        let signs = Arc::new(Signs::default());
        let (end, samples) = ring(OUTPUT_RING_SECONDS, rate, 2);
        let mut to = ToDevice::new(samples, 2, Arc::clone(&signs), voice);
        let heard = Arc::clone(&self.heard);
        // The first call comes after 10 ms, and its sound is heard from then on.
        let first = std::time::Duration::from_secs(1) / CALLS_PER_SECOND;
        *lock(&heard) = Some(Track::new(Instant::now() + first));
        let mut block = vec![0.0f32; 2 * CALL * times];
        let running = run("mc-voice-test-out", move || {
            to.pull(&mut block, |sample| sample);
            if let Some(track) = lock(&heard).as_mut() {
                // Heard at 48 kHz: there is nothing in between that a voice could have.
                track.sound.extend(block.iter().step_by(2 * times));
                track.right.extend(block.iter().skip(1).step_by(2 * times));
            }
        })?;
        Ok(Opened {
            end: Output {
                samples: end,
                rate,
                signs: Arc::clone(&signs),
            },
            signs,
            name: "Booth".to_owned(),
            instead: false,
            stream: Box::new(running),
        })
    }
}
