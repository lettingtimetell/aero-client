//! From one sample rate to another, without audible aliasing.
//!
//! A windowed sinc (Kaiser window, about 90 dB), read at 512 places between two samples with
//! straight lines in between, which is exact to about 106 dB. Any two rates work; the position is
//! a whole-number fraction, so nothing drifts. The delay is half the filter, 0.7 ms at 44.1 kHz.

/// Zero crossings of the sinc on each side.
const HALF: usize = 32;
/// Places between two input samples at which the filter is tabulated.
const PHASES: usize = 512;
/// The Kaiser window's shape: about 90 dB.
const BETA: f64 = 9.0;
/// The middle of the filter's edge, as a share of the lower rate: the edge ends where the
/// aliases begin.
const EDGE: f64 = 0.455;
/// The rates a device can have; whatever claims another one is taken for the nearest of these.
const RATES: std::ops::RangeInclusive<u32> = 1_000..=768_000;

/// Converts a stream of one channel.
pub(crate) struct Resampler {
    from: u64,
    to: u64,
    /// Input samples on each side of a position that count.
    half: usize,
    /// `PHASES + 1` filters of `2 * half` taps.
    taps: Vec<f32>,
    /// The last input samples; the next output lies between `half - 1` and `half`.
    input: Vec<f32>,
    /// Where the next output is behind that input sample, in units of `1 / to`.
    fraction: u64,
}

impl Resampler {
    /// Rates in samples per second.
    pub(crate) fn new(from: u32, to: u32) -> Resampler {
        let within = |rate: u32| u64::from(rate.clamp(*RATES.start(), *RATES.end()));
        let (from, to) = (within(from), within(to));
        // Downwards the filter is wider, by the ratio of the rates.
        let stretch = (from as f64 / to as f64).max(1.0);
        let half = if from == to {
            1
        } else {
            (HALF as f64 * stretch).ceil() as usize
        };
        let width = 2 * half;
        let mut taps = Vec::with_capacity((PHASES + 1) * width);
        if from != to {
            for phase in 0..=PHASES {
                let fraction = phase as f64 / PHASES as f64;
                let start = taps.len();
                taps.extend((0..width).map(|tap| {
                    // How far this input sample is from the position, in samples.
                    let distance = tap as f64 - (half as f64 - 1.0) - fraction;
                    kernel(distance / stretch) / stretch
                }));
                // Every phase passes a constant unchanged.
                let sum: f64 = taps[start..].iter().sum();
                for tap in &mut taps[start..] {
                    *tap /= sum;
                }
            }
        }
        Resampler {
            from,
            to,
            half,
            taps: taps.into_iter().map(|tap| tap as f32).collect(),
            // As if silence came before.
            input: vec![0.0; width - 1],
            fraction: 0,
        }
    }

    /// Takes some input and appends the output it gives.
    pub(crate) fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.from == self.to {
            out.extend_from_slice(input);
            return;
        }
        self.input.extend_from_slice(input);
        let width = 2 * self.half;
        let mut at = 0;
        while at + width <= self.input.len() {
            let place = self.fraction as f32 / self.to as f32 * PHASES as f32;
            let phase = (place as usize).min(PHASES - 1);
            let blend = place - phase as f32;
            let window = &self.input[at..at + width];
            let (first, second) = (
                &self.taps[phase * width..(phase + 1) * width],
                &self.taps[(phase + 1) * width..(phase + 2) * width],
            );
            let (a, b) = (dot(window, first), dot(window, second));
            out.push(a + (b - a) * blend);
            self.fraction += self.from;
            at += (self.fraction / self.to) as usize;
            self.fraction %= self.to;
        }
        // A step is shorter than the filter, so it never leads beyond the input.
        self.input.drain(..at);
    }
}

/// The filter at a distance in samples of the lower rate.
fn kernel(distance: f64) -> f64 {
    let reach = distance / HALF as f64;
    if reach.abs() >= 1.0 {
        return 0.0;
    }
    let x = std::f64::consts::TAU * EDGE * distance;
    let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
    2.0 * EDGE * sinc * bessel(BETA * (1.0 - reach * reach).sqrt()) / bessel(BETA)
}

/// The modified Bessel function of order zero, the Kaiser window's.
fn bessel(x: f64) -> f64 {
    let mut term = 1.0;
    let mut sum = 1.0;
    for n in 1..40 {
        term *= (x / (2.0 * f64::from(n))).powi(2);
        sum += term;
    }
    sum
}

/// Eight sums at a time, so that the compiler can use wide registers.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut sums = [0.0f32; 8];
    let (chunks_a, chunks_b) = (a.chunks_exact(8), b.chunks_exact(8));
    let rest: f32 = chunks_a
        .remainder()
        .iter()
        .zip(chunks_b.remainder())
        .map(|(a, b)| a * b)
        .sum();
    for (a, b) in chunks_a.zip(chunks_b) {
        for part in 0..8 {
            sums[part] += a[part] * b[part];
        }
    }
    sums.iter().sum::<f32>() + rest
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{level_db, Noise};

    /// What comes out of `seconds` of a tone with the amplitude 0.5, in pieces of `piece` samples.
    fn tone(hz: f64, from: u32, to: u32, seconds: f64, piece: usize) -> Vec<f32> {
        let mut resampler = Resampler::new(from, to);
        let input: Vec<f32> = (0..(seconds * f64::from(from)) as usize)
            .map(|at| {
                let turn = std::f64::consts::TAU * hz * at as f64 / f64::from(from);
                (turn.sin() * 0.5) as f32
            })
            .collect();
        let mut out = Vec::new();
        for piece in input.chunks(piece) {
            resampler.process(piece, &mut out);
        }
        out
    }

    /// The level of what is left of `sound` without the tone at `hz`, against the tone's own.
    fn rest_db(sound: &[f32], hz: f64, rate: u32) -> f32 {
        let (mut sine, mut cosine) = (0.0f64, 0.0f64);
        let turn = |at: usize| std::f64::consts::TAU * hz * at as f64 / f64::from(rate);
        for (at, sample) in sound.iter().enumerate() {
            sine += f64::from(*sample) * turn(at).sin();
            cosine += f64::from(*sample) * turn(at).cos();
        }
        let scale = 2.0 / sound.len() as f64;
        let rest: Vec<f32> = sound
            .iter()
            .enumerate()
            .map(|(at, sample)| {
                let tone = sine * scale * turn(at).sin() + cosine * scale * turn(at).cos();
                (f64::from(*sample) - tone) as f32
            })
            .collect();
        level_db(&rest) - level_db(sound)
    }

    #[test]
    fn a_voice_passes_between_all_usual_rates() {
        for (from, to) in [
            (44_100, 48_000),
            (48_000, 44_100),
            (16_000, 48_000),
            (96_000, 48_000),
            (48_000, 96_000),
            (48_000, 192_000),
            (192_000, 48_000),
            (22_050, 48_000),
            (8_000, 48_000),
        ] {
            let top = f64::from(from.min(to)) / 2.0;
            for hz in [100.0, 1000.0, 3000.0, 0.8 * top] {
                let out = tone(hz, from, to, 1.0, 441);
                assert!(out.len().abs_diff(to as usize) < 100, "{}", out.len());
                // A whole number of seconds' worth of the tone, away from the start.
                let part = &out[to as usize / 10..to as usize * 9 / 10];
                let change = level_db(part) - level_db(&tone(hz, 48_000, 48_000, 1.0, 480));
                assert!(change.abs() < 0.3, "{from} to {to}, {hz} Hz: {change} dB");
                let rest = rest_db(part, hz, to);
                assert!(rest < -80.0, "{from} to {to}, {hz} Hz: {rest} dB");
            }
        }
    }

    #[test]
    fn what_the_lower_rate_cannot_hold_is_gone() {
        for (from, to, hz) in [
            (48_000, 44_100, 23_000.0),
            (96_000, 48_000, 25_000.0),
            (96_000, 48_000, 40_000.0),
            (192_000, 48_000, 70_000.0),
            (44_100, 8_000, 5000.0),
        ] {
            let out = tone(hz, from, to, 0.5, 480);
            let level = level_db(&out[to as usize / 10..]);
            assert!(level < -80.0, "{from} to {to}, {hz} Hz: {level} dB");
        }
    }

    #[test]
    fn upwards_no_mirror_images_appear() {
        // At 44.1 kHz, 20 kHz would come back at 24.1 kHz, which 48 kHz can still hold.
        let out = tone(20_000.0, 44_100, 48_000, 1.0, 100);
        let rest = rest_db(&out[4800..43_200], 20_000.0, 48_000);
        assert!(rest < -75.0, "{rest} dB");
    }

    #[test]
    fn the_size_of_the_pieces_changes_nothing() {
        let whole = tone(500.0, 44_100, 48_000, 0.3, 1 << 20);
        for piece in [1, 7, 441, 1024] {
            assert_eq!(tone(500.0, 44_100, 48_000, 0.3, piece), whole);
        }
        assert_eq!(tone(500.0, 48_000, 48_000, 0.1, 9).len(), 4800);
    }

    #[test]
    fn it_does_not_drift() {
        // An hour at strange rates, counted only.
        let mut resampler = Resampler::new(44_099, 48_000);
        let mut out = Vec::new();
        let mut samples = 0u64;
        let piece = vec![0.0; 44_099];
        for _ in 0..60 {
            out.clear();
            resampler.process(&piece, &mut out);
            samples += out.len() as u64;
        }
        assert!(samples.abs_diff(60 * 48_000) <= 2, "{samples}");
    }

    #[test]
    fn any_rate_works() {
        let mut noise = Noise::new(1);
        for (from, to) in [
            (1, 48_000),
            (0, 48_000),
            (768_000, 48_000),
            (48_000, 768_000),
        ] {
            let mut resampler = Resampler::new(from, to);
            let mut out = Vec::new();
            for _ in 0..20 {
                let piece: Vec<f32> = (0..(noise.share() * 300.0) as usize)
                    .map(|_| noise.sample())
                    .collect();
                resampler.process(&piece, &mut out);
                assert!(out.iter().all(|sample| sample.abs() < 2.0));
                out.clear();
            }
        }
    }
}
