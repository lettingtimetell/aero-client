//! Small filters: what a voice loses on its way, by bands.

use crate::acoustics::{Walls, BAND_HZ};
use crate::codec::RATE;

/// Takes away everything below the voice: rumble, wind, and a constant offset.
#[derive(Debug)]
pub(crate) struct HighPass {
    b: [f32; 3],
    a: [f32; 2],
    state: [f32; 2],
}

impl HighPass {
    /// A second-order Butterworth filter at `hz`.
    pub(crate) fn new(hz: f32) -> HighPass {
        let turn = std::f32::consts::TAU * hz / RATE as f32;
        let (sin, cos) = turn.sin_cos();
        let alpha = sin / std::f32::consts::SQRT_2;
        let scale = 1.0 / (1.0 + alpha);
        HighPass {
            b: [
                (1.0 + cos) * 0.5 * scale,
                -(1.0 + cos) * scale,
                (1.0 + cos) * 0.5 * scale,
            ],
            a: [-2.0 * cos * scale, (1.0 - alpha) * scale],
            state: [0.0; 2],
        }
    }

    pub(crate) fn process(&mut self, block: &mut [f32]) {
        for sample in block {
            let input = *sample;
            let out = self.b[0] * input + self.state[0];
            self.state[0] = self.b[1] * input - self.a[0] * out + self.state[1];
            self.state[1] = self.b[2] * input - self.a[1] * out;
            *sample = out;
        }
        // Numbers too small to hear are slow to work with.
        for state in &mut self.state {
            if state.abs() < 1e-15 {
                *state = 0.0;
            }
        }
    }
}

/// A gentle step in the spectrum: low sound passes unchanged, high sound is multiplied.
///
/// It keeps only the low part of the sound, whatever is done to the high one, and its gain moves
/// a little with every sample, so nothing clicks while it changes.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Shelf {
    low: f32,
    gains: ShelfGains,
    /// How much further [`ShelfGains::change`] goes with each sample.
    slope: f32,
}

/// What a [`Shelf`] does. The default is nothing.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct ShelfGains {
    /// How far the low part follows the sound in half a sample.
    pub(crate) follow: f32,
    /// What the rest of the sound is multiplied with, less 1.
    pub(crate) change: f32,
}

impl ShelfGains {
    /// A step whose middle (in dB) is at the frequency of `corner`, made by [`corner`]; far above
    /// it sound is multiplied with `high`.
    pub(crate) fn new(corner: f32, high: f32) -> ShelfGains {
        ShelfGains::with_pole(corner * high.max(1e-6).sqrt(), high)
    }

    /// The analogue filter `(high s + pole) / (s + pole)`.
    pub(crate) fn with_pole(pole: f32, high: f32) -> ShelfGains {
        ShelfGains {
            follow: pole / (1.0 + pole),
            change: high - 1.0,
        }
    }
}

/// A frequency as the shelves count it.
pub(crate) fn corner(hz: f32, rate: f32) -> f32 {
    (std::f32::consts::PI * (hz / rate).min(0.49)).tan()
}

impl Shelf {
    /// A silent one with these gains.
    pub(crate) fn new(gains: ShelfGains) -> Shelf {
        Shelf {
            low: 0.0,
            gains,
            slope: 0.0,
        }
    }

    /// Has these gains after the next `samples`.
    pub(crate) fn toward(&mut self, gains: ShelfGains, samples: usize) {
        self.slope = (gains.change - self.gains.change) / samples.max(1) as f32;
        self.gains.follow = gains.follow;
    }

    pub(crate) fn run(&mut self, input: f32) -> f32 {
        self.gains.change += self.slope;
        let follow = self.gains.follow;
        let low = self.low + (input - self.low) * follow;
        // From there as far again, written so that the next sample has little to wait for.
        self.low = self.low * (1.0 - 2.0 * follow) + input * (2.0 * follow);
        input + self.gains.change * (input - low)
    }

    /// Numbers too small to hear are slow to work with.
    pub(crate) fn settle(&mut self) {
        if self.low.abs() < 1e-15 {
            self.low = 0.0;
        }
    }
}

/// Between two neighbouring bands of [`BAND_HZ`].
pub(crate) fn band_edges() -> [f32; 2] {
    [
        (BAND_HZ[0] * BAND_HZ[1]).sqrt(),
        (BAND_HZ[1] * BAND_HZ[2]).sqrt(),
    ]
}

/// How long the walls between two heads take to change, in seconds.
const WALLS_GLIDE: f32 = 0.05;

/// Gains on their way to others, after so many seconds.
pub(crate) fn toward(now: [f32; 3], goal: [f32; 3], seconds: f32) -> [f32; 3] {
    let share = 1.0 - (-seconds / WALLS_GLIDE).exp();
    std::array::from_fn(|band| {
        let next = now[band] + (goal[band] - now[band]) * share;
        if (goal[band] - next).abs() < 1e-3 * goal[band] {
            goal[band]
        } else {
            next
        }
    })
}

/// The shelves of a [`Muffler`] get new gains after so many samples while they move.
const MUFFLER_STEP: usize = 32;

/// Makes a sound quieter and duller by a gain for each band, gliding from one set of gains to
/// the next over a block.
#[derive(Debug)]
pub(crate) struct Muffler<const CHANNELS: usize> {
    corners: [f32; 2],
    gain: [f32; 3],
    shelves: [[Shelf; 2]; CHANNELS],
}

impl<const CHANNELS: usize> Muffler<CHANNELS> {
    pub(crate) fn new(rate: f32) -> Self {
        Muffler {
            corners: band_edges().map(|hz| corner(hz, rate)),
            gain: [1.0; 3],
            shelves: [[Shelf::default(); 2]; CHANNELS],
        }
    }

    /// Starts with these gains, without a glide.
    pub(crate) fn reset(&mut self, gain: [f32; 3]) {
        self.gain = gain;
        self.shelves = [self.steps(gain).map(Shelf::new); CHANNELS];
    }

    /// The two steps between the bands.
    fn steps(&self, gain: [f32; 3]) -> [ShelfGains; 2] {
        let [low, middle, high] = gain.map(|gain| gain.max(1e-6));
        [
            ShelfGains::new(self.corners[0], middle / low),
            ShelfGains::new(self.corners[1], high / middle),
        ]
    }

    pub(crate) fn process(&mut self, block: &mut [[f32; CHANNELS]], to: [f32; 3]) {
        if self.gain == [1.0; 3] && to == [1.0; 3] {
            return;
        }
        let from = self.gain;
        let length = block.len().max(1) as f32;
        // Walls that stay the same need no steps.
        let length_of_step = if from == to {
            block.len().max(1)
        } else {
            MUFFLER_STEP
        };
        let mut done = 0;
        for step in block.chunks_mut(length_of_step) {
            done += step.len();
            let share = done as f32 / length;
            let before = self.gain[0];
            self.gain = std::array::from_fn(|band| from[band] + (to[band] - from[band]) * share);
            let steps = self.steps(self.gain);
            let slope = (self.gain[0] - before) / step.len() as f32;
            for (channel, shelves) in self.shelves.iter_mut().enumerate() {
                let [mut first, mut second] = *shelves;
                first.toward(steps[0], step.len());
                second.toward(steps[1], step.len());
                let mut level = before;
                for sample in step.iter_mut() {
                    level += slope;
                    sample[channel] = second.run(first.run(sample[channel] * level));
                }
                *shelves = [first, second];
            }
        }
        self.gain = to;
        self.shelves.iter_mut().flatten().for_each(Shelf::settle);
    }
}

/// What walls do to any sound, not only voices, left and right, at any sample rate.
///
/// It never allocates and never waits, so it can run in an audio callback, and with nothing in
/// the way it costs nothing.
#[derive(Debug)]
pub struct Muffle {
    rate: f32,
    now: [f32; 3],
    muffler: Muffler<2>,
}

impl Muffle {
    /// For sound with `rate` samples a second (8000 to 384000).
    #[must_use]
    pub fn new(rate: u32) -> Muffle {
        let rate = rate.clamp(8000, 384_000) as f32;
        Muffle {
            rate,
            now: [1.0; 3],
            muffler: Muffler::new(rate),
        }
    }

    /// What is in the way of a sound that begins: without gliding there.
    pub fn reset(&mut self, walls: Walls) {
        self.now = walls.gain.map(sane);
        self.muffler.reset(self.now);
    }

    /// Makes the next samples as quiet and dull as the walls make them, gliding there within
    /// some 50 ms.
    pub fn process(&mut self, sound: &mut [[f32; 2]], walls: Walls) {
        let seconds = sound.len() as f32 / self.rate;
        self.now = toward(self.now, walls.gain.map(sane), seconds);
        self.muffler.process(sound, self.now);
    }
}

/// A gain that walls can have.
pub(crate) fn sane(gain: f32) -> f32 {
    if gain.is_nan() {
        1.0
    } else {
        gain.clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{largest_bend, level_db};

    /// What a filter does to a tone of `hz`, in dB.
    fn tone_db(hz: f32, mut run: impl FnMut(&mut [f32])) -> f32 {
        let tone: Vec<f32> = (0..RATE)
            .map(|at| (std::f32::consts::TAU * hz * at as f32 / RATE as f32).sin() * 0.5)
            .collect();
        let mut out = tone.clone();
        for block in out.chunks_mut(480) {
            run(block);
        }
        level_db(&out[RATE / 2..]) - level_db(&tone[RATE / 2..])
    }

    #[test]
    fn the_high_pass_keeps_the_voice_and_takes_the_rumble() {
        let at = |hz| {
            let mut filter = HighPass::new(80.0);
            tone_db(hz, |block| filter.process(block))
        };
        assert!(at(20.0) < -22.0, "{}", at(20.0));
        assert!((at(80.0) + 3.0).abs() < 0.1, "{}", at(80.0));
        assert!(at(200.0) > -0.2, "{}", at(200.0));
        assert!(at(5000.0).abs() < 0.05, "{}", at(5000.0));
    }

    #[test]
    fn the_muffler_has_its_gains_in_the_middle_of_the_bands() {
        for gain in [[1.0, 0.5, 0.25], [0.5, 0.3, 0.1], [0.2, 0.2, 0.2]] {
            for (band, hz) in [(0, 60.0), (1, BAND_HZ[1]), (2, 12_000.0)] {
                let mut muffler = Muffler::<1>::new(RATE as f32);
                muffler.reset(gain);
                let got = tone_db(hz, |block| {
                    muffler.process(block.as_chunks_mut().0, gain);
                });
                let wanted = 20.0 * gain[band].log10();
                assert!((got - wanted).abs() < 1.2, "{gain:?} at {hz}: {got} dB");
            }
        }
        let mut muffler = Muffler::<1>::new(RATE as f32);
        let free = tone_db(1000.0, |block| {
            muffler.process(block.as_chunks_mut().0, [1.0; 3]);
        });
        assert_eq!(free, 0.0);
    }

    #[test]
    fn walls_for_any_sound_glide_and_stay_sane() {
        let mut muffle = Muffle::new(44_100);
        let mut sound = [[0.5, -0.5]; 128];
        muffle.process(&mut sound, Walls::NONE);
        assert_eq!(sound, [[0.5, -0.5]; 128]);
        let walls = Walls {
            gain: [0.5, f32::NAN, -3.0],
        };
        let mut before = 0.5;
        for _ in 0..200 {
            let mut sound = [[0.5, -0.5]; 128];
            muffle.process(&mut sound, walls);
            for [left, right] in sound {
                assert_eq!(left, -right);
                assert!((left - before).abs() < 0.01);
                before = left;
            }
        }
        // A constant is the lowest sound of all.
        assert!((before - 0.25).abs() < 0.01, "{before}");
        muffle.reset(Walls::NONE);
        let mut sound = [[0.5, -0.5]; 128];
        muffle.process(&mut sound, Walls::NONE);
        assert_eq!(sound, [[0.5, -0.5]; 128]);
    }

    #[test]
    fn a_gliding_muffler_does_not_click() {
        let mut muffler = Muffler::<1>::new(RATE as f32);
        let mut gain = [1.0; 3];
        let mut phase = 0.0f32;
        let mut heard = Vec::new();
        for block in 0..200 {
            if block % 10 == 0 {
                gain = if block % 20 == 0 {
                    [0.3, 0.1, 0.02]
                } else {
                    [1.0; 3]
                };
            }
            let mut sound: Vec<f32> = (0..480)
                .map(|_| {
                    phase += std::f32::consts::TAU * 300.0 / RATE as f32;
                    phase.sin() * 0.5
                })
                .collect();
            muffler.process(sound.as_chunks_mut().0, gain);
            heard.extend(sound);
        }
        // The tone alone bends by 0.0008.
        let bend = largest_bend(&heard);
        assert!(bend < 0.002, "{bend}");
    }
}
