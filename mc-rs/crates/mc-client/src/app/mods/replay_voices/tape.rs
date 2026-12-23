//! Plays the sound of a replay at the speed of the picture, and in step with it.
//!
//! The sound comes in blocks of 10 ms that lie on a grid from replay time 0 ([`Programme`]). A
//! [`Tape`] plays them at any speed as a tape would: faster is higher. All of a replay's sound is
//! there from the start, so it is rendered a little ahead of the picture, as far as the device
//! needs it, and what is heard belongs to what is seen. [`Pace`] watches over that: it lets the
//! tape run a touch faster or slower, too little to hear, and puts it to another place when it is
//! too far off.
//!
//! Where the sound does not go on, at a jump, a [`Seam`] lets the old sound die away and the new one
//! come in, so there is no click.

use std::collections::VecDeque;

use mc_replay::voice_out::Seam;

use super::play::{BLOCK, RATE};

/// 10 ms of sound, left and right.
pub(crate) type Block = [[f32; 2]; BLOCK];

/// What a tape plays.
pub(crate) trait Programme {
    /// The next block will be number `block`, counted from replay time 0, not the one after the
    /// last.
    fn begin(&mut self, block: i64);
    /// The next block.
    fn render(&mut self, out: &mut Block);
}

/// How much of what was played stays, to go back a little without rendering it again.
const KEPT: i64 = RATE as i64 / 2;
/// Going on by more than this is a jump; up to it the sound between is rendered and left out.
const NEAR: i64 = RATE as i64 / 2;
/// Samples per microsecond.
const PER_US: f64 = RATE as f64 / 1e6;

/// The tape and its needle.
#[derive(Debug, Default)]
pub(crate) struct Tape {
    /// The sound around the needle. The first sample is number `first`, counted from replay time 0.
    sound: VecDeque<[f32; 2]>,
    first: i64,
    /// The needle: the sample it stands on, and how far it is on the way to the next.
    at: i64,
    between: f64,
    /// The needle is somewhere.
    placed: bool,
    seam: Seam,
}

/// A value between `b` and `c`, `t` of the way, on a curve through all four.
fn curve([a, b, c, d]: [f32; 4], t: f32) -> f32 {
    let slope = 0.5 * (c - a);
    let bend = a - 2.5 * b + 2.0 * c - 0.5 * d;
    let turn = 0.5 * (d - a) + 1.5 * (b - c);
    ((turn * t + bend) * t + slope) * t + b
}

impl Tape {
    /// The replay time of the next sample, in µs; `None` as long as the tape is nowhere.
    pub(crate) fn time(&self) -> Option<f64> {
        self.placed
            .then(|| (self.at as f64 + self.between) / PER_US)
    }

    /// Put the needle to the replay time `time` (µs).
    pub(crate) fn place(&mut self, time: f64, programme: &mut impl Programme) {
        let to = (time * PER_US).floor() as i64;
        let end = self.first + self.sound.len() as i64;
        if !self.placed || to <= self.first || to > end + NEAR {
            // The sample before the needle is needed too.
            let block = (to - 1).div_euclid(BLOCK as i64);
            programme.begin(block);
            self.sound.clear();
            self.first = block * BLOCK as i64;
        }
        self.at = to;
        self.between = 0.0;
        self.placed = true;
        self.seam.cut();
    }

    /// Nothing is on the tape any more.
    pub(crate) fn clear(&mut self) {
        self.sound.clear();
        self.placed = false;
    }

    /// Append the next `count` samples to `out`, left and right in turns, `ratio` samples of the
    /// programme for each. Nothing if the tape is nowhere.
    pub(crate) fn play(
        &mut self,
        count: usize,
        ratio: f64,
        programme: &mut impl Programme,
        out: &mut Vec<f32>,
    ) {
        if !self.placed || !(0.0..1000.0).contains(&ratio) {
            return;
        }
        for _ in 0..count {
            while self.first + self.sound.len() as i64 <= self.at + 2 {
                let mut block = [[0.0; 2]; BLOCK];
                programme.render(&mut block);
                self.sound.extend(block);
            }
            let here = (self.at - self.first) as usize;
            let around = [here - 1, here, here + 1, here + 2].map(|index| self.sound[index]);
            let sample = [0, 1].map(|side| {
                let around = around.map(|sample: [f32; 2]| sample[side]);
                curve(around, self.between as f32)
            });
            out.extend(self.seam.join(sample));
            let next = self.between + ratio;
            self.at += next as i64;
            self.between = next.fract();
        }
        let old = (self.at - self.first - KEPT).max(0) as usize;
        self.sound.drain(..old.min(self.sound.len()));
        self.first += old as i64;
    }
}

/// The moment a frame looks at.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Moment {
    /// The replay time of the picture, in µs, and how fast it runs.
    pub(crate) time: f64,
    pub(crate) speed: f64,
    /// Sound that waits for the device, and how long it takes from there until it is heard, in
    /// seconds.
    pub(crate) queued: f64,
    pub(crate) latency: f64,
}

impl Moment {
    /// The replay time whose sound belongs behind what waits already, in µs.
    pub(crate) fn due(&self) -> f64 {
        self.time + (self.queued + self.latency) * self.speed * 1e6
    }

    /// By how many seconds the sound of `at` (µs) would be heard too early.
    fn early(&self, at: f64) -> f64 {
        (at - self.due()) / 1e6 / self.speed
    }
}

/// Further off than this, the tape gets another place: a little less than what anybody notices.
const OFF: f64 = 0.025;
/// Further off than this it was a jump.
const JUMPED: f64 = 0.25;
/// How much of the distance is made up for in a second, and the most the tape runs faster or slower
/// for it: 5 hundredths of a half tone.
const PULL: f64 = 0.2;
const MOST_PULL: f64 = 0.003;
/// How much sound waits for the device: some more than the longest time until the next frame.
const LEAST_WAITING: f64 = 0.045;
const MOST_WAITING: f64 = 0.4;

/// What a frame has to do with the tape.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Way {
    /// Play on, this many seconds of the replay in a second.
    On(f64),
    /// Put the needle to [`Moment::due`].
    Place,
    /// Throw away what waits, and then the same.
    Jump,
}

/// Keeps a tape in step with the picture.
#[derive(Debug, Default)]
pub(crate) struct Pace {
    /// The longest time between two frames lately, in seconds.
    slowest: f64,
}

impl Pace {
    /// A frame came, `after` seconds after the last one.
    pub(crate) fn frame(&mut self, after: f64) {
        self.slowest = after.max(self.slowest * 0.99).min(1.0);
    }

    /// How many seconds of sound are to wait for the device after this frame.
    pub(crate) fn waiting(&self) -> f64 {
        (self.slowest * 1.5 + 0.02).clamp(LEAST_WAITING, MOST_WAITING)
    }

    /// What to do with `tape` now.
    pub(crate) fn look(tape: &Tape, now: &Moment) -> Way {
        let Some(early) = tape.time().map(|at| now.early(at)) else {
            return Way::Jump;
        };
        if early.abs() > JUMPED {
            Way::Jump
        } else if early.abs() > OFF {
            Way::Place
        } else {
            Way::On(now.speed * (1.0 - (early * PULL).clamp(-MOST_PULL, MOST_PULL)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tone of `hz` that goes on for ever, and notes where it was begun.
    struct Tone {
        hz: f64,
        block: i64,
        begun: Vec<i64>,
    }

    impl Tone {
        fn new(hz: f64) -> Tone {
            Tone {
                hz,
                block: 0,
                begun: Vec::new(),
            }
        }

        fn at(&self, sample: f64) -> f32 {
            let turns = sample * self.hz / f64::from(RATE);
            (turns * std::f64::consts::TAU).sin() as f32 * 0.5
        }
    }

    impl Programme for Tone {
        fn begin(&mut self, block: i64) {
            self.begun.push(block);
            self.block = block;
        }

        fn render(&mut self, out: &mut Block) {
            for (n, sample) in out.iter_mut().enumerate() {
                let value = self.at((self.block * BLOCK as i64 + n as i64) as f64);
                *sample = [value, -value];
            }
            self.block += 1;
        }
    }

    fn left(out: &[f32]) -> Vec<f32> {
        out.iter().step_by(2).copied().collect()
    }

    /// The largest bend of a curve: a click is a bend that the tone has not.
    fn bend(sound: &[f32]) -> f32 {
        let bends = sound.windows(3).map(|w| (w[0] - 2.0 * w[1] + w[2]).abs());
        bends.fold(0.0, f32::max)
    }

    /// At the speed 1 on a device with the same rate, every sample is the programme's own.
    #[test]
    fn at_its_own_speed_nothing_is_changed() {
        let mut tone = Tone::new(440.0);
        let mut tape = Tape::default();
        assert_eq!(tape.time(), None);
        let mut out = Vec::new();
        tape.play(100, 1.0, &mut tone, &mut out);
        assert!(out.is_empty(), "a tape that is nowhere plays nothing");
        tape.place(1_234_567.0, &mut tone);
        for count in [1, 799, 3, 5000] {
            tape.play(count, 1.0, &mut tone, &mut out);
        }
        let first = (1_234_567.0 * PER_US).floor();
        // After it came in.
        for (n, sample) in left(&out).iter().enumerate().skip(600) {
            assert_eq!(*sample, tone.at(first + n as f64), "sample {n}");
        }
        assert_eq!(out.len(), 2 * 5803);
        let time = tape.time().expect("is somewhere");
        assert!((time - (first + 5803.0) / PER_US).abs() < 1e-6);
        assert_eq!(tone.begun, [123], "one beginning");
    }

    /// Twice as fast is an octave higher, whatever the device's rate is, and as smooth.
    #[test]
    fn another_speed_works_like_a_tape() {
        for (speed, rate) in [
            (0.25, 48_000.0),
            (0.5, 44_100.0),
            (2.0, 48_000.0),
            (4.0, 96_000.0),
        ] {
            let mut tone = Tone::new(440.0);
            let mut tape = Tape::default();
            tape.place(0.0, &mut tone);
            let ratio = speed * f64::from(RATE) / rate;
            let mut out = Vec::new();
            tape.play(rate as usize, ratio, &mut tone, &mut out);
            let time = tape.time().expect("is somewhere");
            assert!((time - speed * 1e6).abs() < 1.0, "{time} at {speed}");
            for (n, sample) in left(&out).iter().enumerate().skip(600) {
                let wanted = tone.at(n as f64 * ratio);
                assert!((sample - wanted).abs() < 0.002, "{sample} {wanted} at {n}");
            }
        }
    }

    /// Another place, near or far, forward or back: it never clicks, and only a far one makes the
    /// programme begin again.
    #[test]
    fn a_new_place_makes_no_click() {
        let mut tone = Tone::new(300.0);
        let mut tape = Tape::default();
        tape.place(2_000_000.0, &mut tone);
        let mut out = Vec::new();
        tape.play(4_800, 1.0, &mut tone, &mut out);
        let own = bend(&left(&out)[600..]);
        for to in [
            2_150_000.0,
            2_103_000.0,
            2_140_000.0,
            9_000_000.0,
            1_000_000.0,
        ] {
            tape.place(to, &mut tone);
            tape.play(4_800, 1.0, &mut tone, &mut out);
        }
        let all = bend(&left(&out));
        assert!(all < own + 0.01, "{all} against {own}");
        assert_eq!(tone.begun, [199, 899, 99]);
    }

    /// How far the sound is from the picture after `seconds` of frames of `frame` seconds each,
    /// on a device that runs `drift` too fast: the most it ever was, after the first second.
    fn most_off(speed: f64, drift: f64, frame: impl Fn(usize) -> f64) -> (f64, usize) {
        let mut tone = Tone::new(300.0);
        let (mut tape, mut pace) = (Tape::default(), Pace::default());
        let (rate, latency) = (48_000.0, 0.02);
        let (mut wall, mut queued, mut off, mut jumps) = (0.0, 0.0f64, 0.0f64, 0);
        let mut count = 0;
        while wall < 20.0 {
            let after = frame(count);
            count += 1;
            wall += after;
            queued = (queued - after * (1.0 + drift)).max(0.0);
            pace.frame(after);
            let mut now = Moment {
                time: 5e6 + wall * speed * 1e6,
                speed,
                queued,
                latency,
            };
            if let (Some(at), true) = (tape.time(), wall > 1.0) {
                off = off.max(now.early(at).abs());
            }
            let ratio = match Pace::look(&tape, &now) {
                Way::On(ratio) => ratio,
                way => {
                    if way == Way::Jump {
                        queued = 0.0;
                        now.queued = 0.0;
                    }
                    jumps += usize::from(wall > 1.0);
                    tape.place(now.due(), &mut tone);
                    speed
                }
            };
            let more = ((pace.waiting() - queued).max(0.0) * rate) as usize;
            let mut out = Vec::new();
            tape.play(more, ratio, &mut tone, &mut out);
            queued += more as f64 / rate;
        }
        (off, jumps)
    }

    /// The sound stays within some milliseconds of the picture at every speed, with frames of any
    /// length and with a device whose clock is a little off.
    #[test]
    fn the_sound_stays_in_step() {
        for speed in [0.25, 0.5, 1.0, 1.7, 4.0] {
            for drift in [0.0, 0.0005, -0.0005] {
                let (off, jumps) = most_off(speed, drift, |_| 1.0 / 60.0);
                assert!(off < 0.005, "{off} s off at {speed}, drift {drift}");
                assert_eq!(jumps, 0);
            }
            let uneven = |n: usize| [0.004, 0.030, 0.012, 0.021][n % 4];
            let (off, jumps) = most_off(speed, 0.0, uneven);
            assert!(off < 0.005 && jumps == 0, "{off} s off, {jumps} jumps");
        }
        // The game stood still for a third of a second now and then: the sound does too, and is
        // back in step with the next frame.
        let stalls = |n: usize| if n % 200 == 199 { 0.33 } else { 0.016 };
        let (_, jumps) = most_off(1.0, 0.0, stalls);
        assert!(jumps <= 6, "{jumps} new places");
    }

    /// The speed changed: what waits still runs at the old one, the rest is where it belongs.
    #[test]
    fn a_new_speed_is_in_step_at_once() {
        let mut tone = Tone::new(300.0);
        let mut tape = Tape::default();
        let now = |time: f64, speed: f64, queued: f64| Moment {
            time,
            speed,
            queued,
            latency: 0.02,
        };
        tape.place(now(1e6, 4.0, 0.0).due(), &mut tone);
        let mut out = Vec::new();
        tape.play(2_400, 4.0, &mut tone, &mut out);
        let slower = now(1e6, 0.5, 0.05);
        assert_eq!(Pace::look(&tape, &slower), Way::Jump);
        let runs = |tape: &Tape, now: &Moment| match Pace::look(tape, now) {
            Way::On(speed) => speed / now.speed,
            way => panic!("{way:?}"),
        };
        let little = now(1e6, 3.0, 0.05);
        assert!((runs(&tape, &little) - (1.0 - MOST_PULL)).abs() < 1e-9);
        let half = now(1e6, 2.0, 0.05);
        assert_eq!(Pace::look(&tape, &half), Way::Place);
        tape.place(half.due(), &mut tone);
        assert!((runs(&tape, &half) - 1.0).abs() < 1e-4);
        assert_eq!(tone.begun.len(), 1, "it went back without a new beginning");
    }
}
