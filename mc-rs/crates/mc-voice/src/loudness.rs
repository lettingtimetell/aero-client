//! How loud a voice is: its distance, one common level for everybody, and nothing too loud.

use crate::codec::RATE;
use crate::wire::Falloff;

/// Natural fall-off: full loudness within this many blocks, half as loud at twice the distance.
const FULL_WITHIN: f32 = 4.0;

/// How loud a voice is that carries `range` blocks, heard from `distance` blocks away (head to
/// ear): 1 close by, 0 at the edge and beyond.
///
/// - [`Falloff::Linear`]: `1 - d/r`
/// - [`Falloff::Natural`]: `(1 - d/r) * 4 / max(4, d)`
#[must_use]
pub fn distance_gain(falloff: Falloff, distance: f32, range: u8) -> f32 {
    if distance.is_nan() {
        return 0.0;
    }
    let distance = distance.max(0.0);
    let linear = 1.0 - distance / f32::from(range.max(1));
    let gain = match falloff {
        Falloff::Linear => linear,
        Falloff::Natural => linear * FULL_WITHIN / distance.max(FULL_WITHIN),
    };
    // Far away, both factors are hopeless numbers; the answer is still silence.
    if gain.is_nan() {
        0.0
    } else {
        gain.clamp(0.0, 1.0)
    }
}

/// The level every voice is brought to while it speaks, in dBFS.
pub(crate) const COMMON_LEVEL_DB: f32 = -20.0;

/// A level in dB of a mean square.
fn power_db(power: f32) -> f32 {
    10.0 * (power + 1e-12).log10()
}

pub(crate) fn gain_of_db(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Goes through a block in eight rows side by side, which a processor can do at once.
fn in_rows(block: &[f32], each: impl Fn(f32, f32) -> f32) -> [f32; 8] {
    let (eights, rest) = block.as_chunks::<8>();
    let mut rows = [0.0f32; 8];
    for eight in eights {
        for (row, sample) in rows.iter_mut().zip(eight) {
            *row = each(*row, *sample);
        }
    }
    for (row, sample) in rows.iter_mut().zip(rest) {
        *row = each(*row, *sample);
    }
    rows
}

/// The loudest sample of a block, whatever its sign.
pub(crate) fn peak(block: &[f32]) -> f32 {
    in_rows(block, |peak, sample| peak.max(sample.abs()))
        .into_iter()
        .fold(0.0, f32::max)
}

/// The sum of the squares of a block.
fn energy(block: &[f32]) -> f32 {
    in_rows(block, |sum, sample| sum + sample * sample)
        .into_iter()
        .sum()
}

/// The mean square of a block without its lowest sound, which carries no speech.
#[derive(Debug, Default)]
struct Meter {
    low: f32,
}

impl Meter {
    fn power(&mut self, block: &[f32]) -> f32 {
        // One pole at about 150 Hz.
        let speed = std::f32::consts::TAU * 150.0 / RATE as f32;
        let keep = 1.0 - speed;
        let mut sum = 0.0;
        for sample in block {
            self.low = self.low * keep + sample * speed;
            let rest = sample - self.low;
            sum += rest * rest;
        }
        sum / block.len().max(1) as f32
    }
}

/// Brings one voice to the common level: it learns how loud the voice is while it speaks, and
/// moves its loudness slowly there. In pauses nothing moves, so the noise between two sentences
/// does not swell.
#[derive(Debug)]
pub(crate) struct Leveller {
    meter: Meter,
    /// The most dB up and down.
    up: f32,
    down: f32,
    /// The mean square of the voice while it speaks.
    speech: f32,
    /// Seconds of speech that went into it.
    learned: f32,
    /// The background between the words, in dBFS.
    floor_db: f32,
    /// The slow gain, and the quick one that holds back a scream, in dB.
    gain_db: f32,
    scream_db: f32,
    /// The gain at the end of the last block.
    last: f32,
}

/// How long the memory of a voice's level is, in seconds of speech.
const LEVEL_MEMORY: f32 = 3.0;
/// How fast the gain may move, in dB per second.
const UP_PER_SECOND: f32 = 8.0;
const DOWN_PER_SECOND: f32 = 20.0;
/// More than this above the common level counts as a scream, of which a quarter is left.
const SCREAM_DB: f32 = 7.0;
const SCREAM_LEFT: f32 = 0.25;
/// How fast a held back voice comes back, in dB per second.
const SCREAM_RELEASE: f32 = 60.0;
/// Quieter than this nothing is speech.
const SILENCE_DB: f32 = -58.0;

impl Leveller {
    /// `up` and `down`: the most dB it changes the voice.
    pub(crate) fn new(up: f32, down: f32) -> Leveller {
        Leveller {
            meter: Meter::default(),
            up,
            down,
            speech: 0.0,
            learned: 0.0,
            floor_db: SILENCE_DB,
            gain_db: 0.0,
            scream_db: 0.0,
            last: 1.0,
        }
    }

    /// The gain the voice has by now, in dB.
    #[cfg(test)]
    pub(crate) fn gain_db(&self) -> f32 {
        self.gain_db
    }

    /// Levels a block of about 10 ms. Without `even_out` the voice keeps its loudness, but is
    /// still learned.
    pub(crate) fn process(&mut self, block: &mut [f32], even_out: bool) {
        let seconds = block.len() as f32 / RATE as f32;
        let power = self.meter.power(block);
        let level_db = power_db(power);

        // The background is what is left in the quietest moments; it creeps up in a pause.
        self.floor_db = if level_db < self.floor_db {
            level_db.max(-100.0)
        } else {
            (self.floor_db + 4.0 * seconds).min(level_db)
        };
        let speaks = level_db > SILENCE_DB && level_db > self.floor_db + 10.0;
        if speaks {
            // Between two words, or after the voice moved away from the microphone: much
            // quieter than usual counts little.
            let quiet = self.learned > 0.3 && power < self.speech * 0.01;
            let weight = if quiet { 0.1 } else { 1.0 };
            self.learned = (self.learned + seconds * weight).min(LEVEL_MEMORY);
            self.speech += (power - self.speech) * (seconds * weight / self.learned).min(1.0);
            let wanted = if even_out {
                (COMMON_LEVEL_DB - power_db(self.speech)).clamp(-self.down, self.up)
            } else {
                0.0
            };
            // Before enough is known it moves with care.
            let trust = (self.learned / 0.5).min(1.0);
            self.gain_db += (wanted - self.gain_db).clamp(
                -DOWN_PER_SECOND * trust * seconds,
                UP_PER_SECOND * trust * seconds,
            );
        } else if !even_out {
            self.gain_db -= self
                .gain_db
                .clamp(-DOWN_PER_SECOND * seconds, DOWN_PER_SECOND * seconds);
        }
        // Here the lowest sound counts as well: a blow on a microphone is loud, too.
        let loudness_db = power_db(energy(block) / block.len().max(1) as f32);
        let over = loudness_db + self.gain_db - (COMMON_LEVEL_DB + SCREAM_DB);
        let hold = if even_out {
            (over * (1.0 - SCREAM_LEFT)).max(0.0)
        } else {
            0.0
        };
        self.scream_db = hold.max(self.scream_db - SCREAM_RELEASE * seconds);

        let gain = gain_of_db(self.gain_db - self.scream_db);
        // Down it goes within 2.5 ms when it has to.
        let quick = gain < 0.7 * self.last;
        let way = if quick { RATE / 400 } else { block.len() }.min(block.len());
        let (start, rest) = block.split_at_mut(way);
        glide(start, self.last, gain);
        glide(rest, gain, gain);
        self.last = gain;
    }
}

/// Multiplies a block with a gain that moves evenly from `from` to `to`.
pub(crate) fn glide(block: &mut [f32], from: f32, to: f32) {
    if from == to {
        if to != 1.0 {
            for sample in block {
                *sample *= to;
            }
        }
        return;
    }
    let step = (to - from) / block.len().max(1) as f32;
    let mut gain = from;
    for sample in block {
        gain += step;
        *sample *= gain;
    }
}

/// The limiter works in steps of so many samples, 0.7 ms.
const LIMITER_STEP: usize = 32;
/// The part of the way back to full loudness it goes in a step: 100 ms for nearly all of it.
const LIMITER_RELEASE: f32 = 0.02;

/// Keeps sound under a ceiling without clipping: it knows a peak before it comes and turns down
/// in time. `N` channels move together.
#[derive(Debug)]
pub(crate) struct Limiter<const N: usize> {
    ceiling: f32,
    /// Three steps of sound: one that is given out, one that waits, one that is taken in.
    steps: [[[f32; N]; LIMITER_STEP]; 3],
    /// Which of them is given out; the others follow.
    out: usize,
    /// Samples taken in since the step began.
    at: usize,
    /// The gain at the start and the end of what is given out.
    from: f32,
    to: f32,
    /// The gain the waiting step may have at most.
    allowed: f32,
}

impl<const N: usize> Limiter<N> {
    /// How many samples later the sound comes out.
    pub(crate) const DELAY: usize = 2 * LIMITER_STEP;

    pub(crate) fn new(ceiling: f32) -> Limiter<N> {
        Limiter {
            ceiling,
            steps: [[[0.0; N]; LIMITER_STEP]; 3],
            out: 0,
            at: 0,
            from: 1.0,
            to: 1.0,
            allowed: 1.0,
        }
    }

    pub(crate) fn process(&mut self, sound: &mut [[f32; N]]) {
        for sample in sound {
            let gain =
                self.from + (self.to - self.from) * (self.at + 1) as f32 / LIMITER_STEP as f32;
            let out = self.steps[self.out][self.at].map(|channel| channel * gain);
            self.steps[(self.out + 2) % 3][self.at] = *sample;
            *sample = out;
            self.at += 1;
            if self.at == LIMITER_STEP {
                self.at = 0;
                self.step();
            }
        }
    }

    /// The step that was taken in is whole, so the waiting one can go out: its gain ends where
    /// both allow it.
    fn step(&mut self) {
        let peak = self.steps[(self.out + 2) % 3]
            .iter()
            .flatten()
            .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        let next = if peak > self.ceiling {
            self.ceiling / peak
        } else {
            1.0
        };
        self.out = (self.out + 1) % 3;
        self.from = self.to;
        let back = self.from + (1.0 - self.from) * LIMITER_RELEASE;
        self.to = back.min(self.allowed).min(next);
        self.allowed = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{level_db, MadeUpVoice, Noise};

    #[test]
    fn distances_that_make_no_sense_are_silent_or_close() {
        for falloff in [Falloff::Linear, Falloff::Natural] {
            assert_eq!(distance_gain(falloff, f32::NAN, 48), 0.0);
            assert_eq!(distance_gain(falloff, f32::INFINITY, 48), 0.0);
            assert_eq!(distance_gain(falloff, f32::NEG_INFINITY, 48), 1.0);
            assert_eq!(distance_gain(falloff, -5.0, 48), 1.0);
            assert_eq!(distance_gain(falloff, 0.0, 0), 1.0);
            assert_eq!(distance_gain(falloff, 1.0, 0), 0.0);
        }
    }

    #[test]
    fn eight_rows_hold_every_sample() {
        let mut noise = Noise::new(3);
        for length in [0, 1, 7, 8, 9, 479, 480] {
            let block: Vec<f32> = (0..length).map(|_| noise.sample()).collect();
            let plain = block.iter().fold(0.0f32, |peak, now| peak.max(now.abs()));
            assert_eq!(peak(&block), plain, "{length} samples");
            let plain: f32 = block.iter().map(|now| now * now).sum();
            assert!((energy(&block) - plain).abs() <= 1e-5 * plain, "{length}");
        }
        for at in 0..20 {
            let mut block = [0.1; 20];
            block[at] = -0.5;
            assert_eq!(peak(&block), 0.5, "sample {at}");
        }
    }

    #[test]
    fn the_limiter_never_lets_a_peak_through_and_leaves_the_rest_alone() {
        let mut noise = Noise::new(2);
        let mut limiter = Limiter::<2>::new(0.8);
        let mut loud = 0.0f32;
        let sound: Vec<[f32; 2]> = (0..200_000)
            .map(|at| {
                if at % 977 == 0 {
                    loud = noise.share().powi(4) * 6.0;
                }
                [noise.sample() * loud, noise.sample() * loud * 0.5]
            })
            .collect();
        let mut out = sound.clone();
        for block in out.chunks_mut(333) {
            limiter.process(block);
        }
        assert!(out
            .iter()
            .flatten()
            .all(|sample| sample.abs() <= 0.8 + 1e-5));

        let mut limiter = Limiter::<1>::new(0.8);
        let sound: Vec<[f32; 1]> = (0..5000).map(|_| [noise.sample() * 0.79]).collect();
        let mut out = sound.clone();
        limiter.process(&mut out);
        assert_eq!(
            out[Limiter::<1>::DELAY..],
            sound[..5000 - Limiter::<1>::DELAY]
        );
    }

    /// Levels `sound` in blocks of 10 ms.
    fn levelled(leveller: &mut Leveller, sound: &[f32]) -> Vec<f32> {
        let mut out = sound.to_vec();
        for block in out.chunks_mut(480) {
            leveller.process(block, true);
        }
        out
    }

    /// The level of the parts in which somebody speaks.
    fn speech_db(sound: &[f32]) -> f32 {
        let blocks: Vec<f32> = sound.chunks(480).map(level_db).collect();
        let loudest = blocks.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let spoken: Vec<f32> = sound
            .chunks(480)
            .zip(&blocks)
            .filter(|(_, db)| **db > loudest - 25.0)
            .flat_map(|(block, _)| block.iter().copied())
            .collect();
        level_db(&spoken)
    }

    #[test]
    fn quiet_and_loud_voices_become_alike_in_five_seconds() {
        for number in 1..=4 {
            let speech = MadeUpVoice::new(number).speak(9.0);
            let own = speech_db(&speech);
            let mut after = Vec::new();
            for wanted in [-31.0, -20.0, -9.0] {
                let gain = gain_of_db(wanted - own);
                let voice: Vec<f32> = speech
                    .iter()
                    .map(|sample| (sample * gain).clamp(-1.0, 1.0))
                    .collect();
                let mut leveller = Leveller::new(12.0, 20.0);
                let out = levelled(&mut leveller, &voice);
                after.push(speech_db(&out[5 * RATE..]));
            }
            let loudest = after.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let quietest = after.iter().copied().fold(f32::INFINITY, f32::min);
            assert!(loudest - quietest < 2.0, "voice {number}: {after:?}");
        }
    }

    #[test]
    fn a_pause_does_not_swell() {
        let mut leveller = Leveller::new(12.0, 20.0);
        let mut noise = Noise::new(4);
        let mut speech = MadeUpVoice::new(3).speak(8.0);
        let quiet = gain_of_db(-14.0);
        for sample in &mut speech {
            *sample = *sample * quiet + noise.sample() * 0.0006;
        }
        levelled(&mut leveller, &speech);
        let before = leveller.gain_db();
        assert!(before > 5.0, "{before}");
        // Ten seconds of nothing but the room's noise.
        let pause: Vec<f32> = (0..10 * RATE).map(|_| noise.sample() * 0.0006).collect();
        levelled(&mut leveller, &pause);
        assert!((leveller.gain_db() - before).abs() < 0.5);
    }

    #[test]
    fn a_scream_is_held_back_at_once() {
        let mut leveller = Leveller::new(12.0, 20.0);
        let mut voice = MadeUpVoice::new(2);
        levelled(&mut leveller, &voice.speak(6.0));
        let scream: Vec<f32> = voice
            .speak(0.6)
            .iter()
            .map(|sample| (sample * 12.0).clamp(-1.0, 1.0))
            .collect();
        // Of 50 ms: the ear needs longer than that to hear how loud something is.
        let loudest = |sound: &[f32]| {
            sound
                .chunks(2400)
                .map(level_db)
                .fold(f32::NEG_INFINITY, f32::max)
        };
        let before = loudest(&scream);
        let after = loudest(&levelled(&mut leveller, &scream));
        assert!(before > -8.0, "{before}");
        assert!(after < COMMON_LEVEL_DB + 11.0, "{after}");
    }
}
