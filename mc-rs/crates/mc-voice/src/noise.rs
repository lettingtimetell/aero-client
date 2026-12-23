//! Takes the noise around the player out of their voice: fans, hum, hiss, keys.
//!
//! A small network (J.-M. Valin, "A hybrid DSP/deep learning approach to real-time full-band
//! speech enhancement", 2018) says a hundred times a second how much of each of 22 bands is
//! speech; the rest is turned down. It looks at 20 ms at a time, so its sound is one block late.

use nnnoiseless::DenoiseState;

use crate::mixer::BLOCK;

/// How much of the noise stays: -30 dB. A pause never sounds as if the line was dead.
const STAYS: f32 = 0.03;
/// The network counts samples as 16-bit numbers.
const SCALE: f32 = 32_768.0;
/// Nothing louder than this goes into it. Its transforms rely on finite sums: they do not check
/// their results, so this module does it before.
const LOUDEST: f32 = 8.0;

/// Between a microphone and the others.
pub(crate) struct Denoiser {
    network: Box<DenoiseState<'static>>,
    /// The block before, untouched: the network's sound is that late.
    before: [f32; BLOCK],
    /// How much of the sound comes from the network, 0 or 1.
    share: f32,
}

impl Denoiser {
    /// Off, until [`Denoiser::process`] says otherwise.
    pub(crate) fn new() -> Denoiser {
        Denoiser {
            network: DenoiseState::new(),
            before: [0.0; BLOCK],
            share: 0.0,
        }
    }

    /// Whether what comes out is a block late.
    pub(crate) fn is_on(&self) -> bool {
        self.share > 0.0
    }

    /// Cleans a block. While it is off the block stays as it is, and from one to the other it
    /// fades.
    pub(crate) fn process(&mut self, block: &mut [f32; BLOCK], on: bool) {
        let from = self.share;
        if from == 0.0 {
            if !on {
                return;
            }
            // What it heard before it was switched off has nothing to do with now.
            *self = Denoiser::new();
        }
        self.share = if on { 1.0 } else { 0.0 };
        for sample in block.iter_mut() {
            *sample = if sample.is_finite() {
                sample.clamp(-LOUDEST, LOUDEST)
            } else {
                0.0
            };
        }
        let mut clean = [0.0; BLOCK];
        self.network
            .process_frame(&mut clean, &block.map(|sample| sample * SCALE));
        let late = std::mem::replace(&mut self.before, *block);
        if clean.iter().any(|sample| !sample.is_finite()) {
            // It would never recover from numbers that are none.
            *self = Denoiser::new();
            return;
        }
        for (at, sample) in block.iter_mut().enumerate() {
            let clean = clean[at] / SCALE;
            let clean = clean + STAYS * (late[at] - clean);
            let share = from + (self.share - from) * (at + 1) as f32 / BLOCK as f32;
            *sample += (clean - *sample) * share;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::RATE;
    use crate::testing::{delay, largest_bend, level_db, MadeUpVoice, Noise};

    fn run(denoiser: &mut Denoiser, sound: &[f32], on: impl Fn(usize) -> bool) -> Vec<f32> {
        let mut out = sound.to_vec();
        for (at, block) in out.as_chunks_mut::<BLOCK>().0.iter_mut().enumerate() {
            denoiser.process(block, on(at));
        }
        out
    }

    /// The sound of a fan at about -32 dBFS: noise that gets softer the higher it is.
    fn fan(samples: usize) -> Vec<f32> {
        let mut noise = Noise::new(4);
        let mut low = [0.0f32; 2];
        (0..samples)
            .map(|_| {
                low[0] += (noise.sample() - low[0]) * 0.08;
                low[1] += (low[0] - low[1]) * 0.3;
                low[1] * 0.25
            })
            .collect()
    }

    #[test]
    fn a_fan_gets_much_quieter() {
        let sound = fan(4 * RATE);
        let out = run(&mut Denoiser::new(), &sound, |_| true);
        let less = level_db(&sound[2 * RATE..]) - level_db(&out[2 * RATE..]);
        // The rest that stays is 30 dB quieter.
        assert!((18.0..31.0).contains(&less), "{less} dB");
    }

    #[test]
    fn a_voice_stays_as_it_is_only_later() {
        let sound = MadeUpVoice::new(1).speak(5.0);
        let out = run(&mut Denoiser::new(), &sound, |_| true);
        let (ms, likeness) = delay(&sound, &out, 1.0, 3.0, 50.0);
        assert!((ms - 10.0).abs() < 0.2 && likeness > 0.9, "{ms} {likeness}");
        let change = level_db(&out[RATE..]) - level_db(&sound[RATE..]);
        assert!(change.abs() < 1.5, "{change} dB");
    }

    #[test]
    fn switching_it_does_not_click_and_off_it_does_nothing() {
        let tone: Vec<f32> = (0..2 * RATE)
            .map(|at| (std::f32::consts::TAU * 200.0 * at as f32 / RATE as f32).sin() * 0.3)
            .collect();
        let mut denoiser = Denoiser::new();
        assert_eq!(run(&mut denoiser, &tone, |_| false), tone);
        assert!(!denoiser.is_on());
        // A tone is noise to it, which it takes away in steps of its own.
        let steps = largest_bend(&run(&mut Denoiser::new(), &tone, |_| true));
        let out = run(&mut denoiser, &tone, |at| at / 20 % 2 == 1);
        let bend = largest_bend(&out);
        assert!(bend < 1.2 * steps.max(0.001), "{bend}, usually {steps}");
    }

    #[test]
    fn nonsense_does_no_harm() {
        let mut denoiser = Denoiser::new();
        let mut noise = Noise::new(8);
        for round in 0..400 {
            let mut block = std::array::from_fn(|at| match round % 8 {
                0 => 0.0,
                1 => noise.sample() * 2.0,
                2 => 2.0,
                3 => noise.sample() * 1e-20,
                4 => f32::MAX,
                5 => [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5][at % 4],
                6 => [f32::MAX, f32::MIN][at % 2],
                _ => noise.sample() * 0.1,
            });
            denoiser.process(&mut block, true);
            assert!(block.iter().all(|sample| sample.abs() < 100.0), "{round}");
        }
        // And it still works.
        let sound = fan(4 * RATE);
        let out = run(&mut denoiser, &sound, |_| true);
        assert!(level_db(&out[2 * RATE..]) < level_db(&sound[2 * RATE..]) - 18.0);
    }
}
