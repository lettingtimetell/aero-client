//! The echo of a room: what a voice leaves behind in it.
//!
//! A feedback delay network (J.-M. Jot and A. Chaigne, "Digital delay networks for designing
//! artificial reverberators", 1991). The sound goes round in sixteen delay lines; at every pass an
//! orthogonal matrix, which neither adds nor takes energy, mixes them, and a filter at the end of
//! each line takes away as much of the low, the middle and the high sound as the room takes in
//! that time. So every band dies away as fast as the room says, however long the lines are, and
//! the echoes get denser with every pass until nobody can tell them apart.
//!
//! What the room does ([`Shape`]) is kept apart from what still sounds in it ([`Tail`]): one
//! shape can serve many tails, and because everything is linear, the tails of single voices add
//! up to the tail of them all.

use crate::acoustics::Room;
use crate::filter::{band_edges, corner, ShelfGains};

/// Metres per second. A block is a metre.
const SOUND: f32 = 343.0;
const LINES: usize = 16;
/// Everything glides in steps of so many samples.
pub(crate) const STEP: usize = 32;

/// The lengths of the lines against their mean.
const RATIOS: [f32; LINES] = [
    0.597, 0.628, 0.668, 0.725, 0.756, 0.819, 0.872, 0.918, 1.000, 1.047, 1.123, 1.211, 1.264,
    1.376, 1.455, 1.541,
];
/// The mean length of the lines, in seconds, and as a share of the reverberation time. In that
/// range it is the mean way from wall to wall. All lines together have as many resonances as
/// there are samples in them. If they are too short for the time that a room sounds, there are so
/// few that each can be told from the next, which sounds like metal; if they are too long,
/// nothing is left after a few echoes.
const LENGTH: std::ops::RangeInclusive<f32> = 0.005..=0.045;
const LENGTH_SHARE: std::ops::RangeInclusive<f32> = 0.010..=0.100;
/// The all-pass filters before the lines, which smear a click into many: their lengths against
/// the mean way from wall to wall, and how much goes round in them.
const DIFFUSERS: [f32; 4] = [0.045, 0.085, 0.135, 0.205];
const DIFFUSION: f32 = 0.5;
/// The first echoes, from single walls: when they come, against the mean way from wall to wall
/// (left and right in turn), and how loud. The squares of each side add up to 1.
const FIRST: [f32; 8] = [0.11, 0.17, 0.39, 0.47, 0.71, 0.83, 1.13, 1.27];
const FIRST_GAIN: [f32; 8] = [0.65, 0.65, -0.52, 0.52, 0.42, -0.42, -0.36, -0.36];
/// How much of the echo's energy is in them.
const FIRST_SHARE: f32 = 0.3;
/// The mean way from wall to wall that they are made for, in seconds.
const WAY: std::ops::RangeInclusive<f32> = 0.003..=0.045;
/// The way to the nearest wall and back, in seconds.
const BEFORE: std::ops::RangeInclusive<f32> = 0.002..=0.080;

/// The ends of the lines sway a little, so that no resonance stands still: how far, in seconds,
/// and how often a second.
const SWAY: f32 = 0.0004;
const SWAY_HZ: [f32; LINES] = [
    0.31, 0.44, 0.56, 0.70, 0.81, 0.96, 1.06, 1.22, 1.31, 1.47, 1.56, 1.73, 1.81, 1.98, 2.07, 2.23,
];

/// What the air takes away at this frequency, less what it takes away in the highest band, in dB a
/// second (ISO 9613-2, table 2, 20 degrees and 70 % humidity). Without it every hiss would ring on.
const AIR_HZ: f32 = 8000.0;
const AIR_DB: f32 = 21.8;
/// How much of that the filter for it takes away in the highest band.
const AIR_BELOW: f32 = 0.14;

/// How long the decay takes to follow the room, and the first echoes to change to other places,
/// in seconds; and the rest between two such changes.
const GLIDE: f32 = 0.12;
const CHANGE: f32 = 0.10;
const REST: f32 = 0.30;
/// How much longer or shorter a line gets, against the time that passes. What sounds in it is out
/// of tune by as much: a quarter of a semitone.
const STRETCH: f32 = 0.015;
/// The places stay as they are while they are right to so much.
const CLOSE_ENOUGH: f32 = 0.06;

/// The decay of a room can be anything in here, in seconds, and neighbouring bands differ at most
/// by this factor.
const DECAY: std::ops::RangeInclusive<f32> = 0.05..=12.0;
const UNEVEN: f32 = 3.5;

/// The energy of the echo of a room with a long echo, against the voice itself.
const LOUDNESS: f32 = 0.22;

/// Quieter than this nothing goes round any more: -100 dB.
const SILENT: f32 = 1e-5;
/// Nothing in the lines gets louder than this. Only nonsense comes near it.
const LOUDEST: f32 = 64.0;
/// The echo is never louder than so many times the loudest sound that can still be heard in the
/// room. No room comes near it; it is there to save ears if anything is wrong with the lines.
const MOST: f32 = 4.0;

/// How much of a small step of both shelves (see [`crate::filter`]) each band gets, as a share of
/// the step in dB.
const SHARES: [[f32; 2]; 3] = [[0.2002, 0.0153], [0.7999, 0.1995], [0.9849, 0.8025]];
/// What is deeper than the lowest band loses at least this share of what the band loses, so that
/// no room booms.
const DEEPEST: f32 = 0.7;

/// A room as the lines need it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Goal {
    /// The natural logarithm of the decay of each band, in seconds.
    decay: [f32; 3],
    /// The mean length of the lines, the mean way from wall to wall, and the way to the nearest
    /// wall and back, in seconds.
    mean: f32,
    way: f32,
    before: f32,
}

impl Goal {
    fn of(room: &Room) -> Goal {
        let [low, middle, high] = room.decay.map(|seconds| {
            if seconds.is_nan() {
                0.2
            } else {
                seconds.clamp(*DECAY.start(), *DECAY.end())
            }
        });
        let near = |seconds: f32| seconds.clamp(middle / UNEVEN, middle * UNEVEN);
        let time = |blocks: f32| if blocks.is_nan() { 0.0 } else { blocks / SOUND };
        let size = time(room.size);
        let mean = size
            .clamp(LENGTH_SHARE.start() * middle, LENGTH_SHARE.end() * middle)
            .clamp(*LENGTH.start(), *LENGTH.end());
        Goal {
            decay: [near(low), middle, near(high)].map(f32::ln),
            mean,
            // Not later than what comes out of the lines.
            way: size.min(1.2 * mean).clamp(*WAY.start(), *WAY.end()),
            before: (2.0 * time(room.nearest)).clamp(*BEFORE.start(), *BEFORE.end()),
        }
    }

    /// The energy of the echo against the sound that made it: a room that keeps the sound for
    /// longer is louder, but not as much as it really is, so that words stay clear.
    fn loudness(&self) -> f32 {
        let seconds = self.decay[1].exp();
        LOUDNESS * (seconds / (seconds + 1.0)).powf(0.7)
    }
}

/// Where the sound is read again, in samples.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Places {
    goal: Goal,
    before: usize,
    diffusers: [usize; 4],
    first: [usize; 8],
    lines: [usize; LINES],
}

impl Places {
    fn of(goal: Goal, rate: f32) -> Places {
        let way = goal.way * rate;
        let mut lines = RATIOS.map(|ratio| (ratio * goal.mean * rate) as usize);
        // Lengths without a common factor: their echoes fall together as rarely as possible.
        for at in 1..LINES {
            while lines[..at]
                .iter()
                .any(|line| common_factor(*line, lines[at]) > 1)
            {
                lines[at] += 1;
            }
        }
        Places {
            goal,
            before: (goal.before * rate) as usize + 1,
            diffusers: DIFFUSERS.map(|share| (share * way) as usize + 1),
            first: FIRST.map(|share| (share * way) as usize + 1),
            lines,
        }
    }

    /// Whether a room is so much like the one these are for that it can keep them.
    fn fit(&self, goal: &Goal) -> bool {
        let close = |ours: f32, theirs: f32| (ours / theirs - 1.0).abs() < CLOSE_ENOUGH;
        close(self.goal.mean, goal.mean)
            && close(self.goal.way, goal.way)
            && (close(self.goal.before, goal.before)
                || (self.goal.before - goal.before).abs() < 0.002)
    }
}

fn common_factor(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// What the lines lose at each pass, for all lines at once: a level, two shelves, and what the
/// air takes away above them.
#[derive(Debug, Clone, Copy)]
struct Filters {
    gain: [f32; LINES],
    first: [[f32; LINES]; 2],
    second: [[f32; LINES]; 2],
    /// How much of the sound before stays in each sample.
    air: [f32; LINES],
    /// What goes into the lines so that the echo has the energy of the sound that made it.
    entry: f32,
}

impl Filters {
    /// For lines of these lengths (in seconds), a decay (its natural logarithm), and `rate`
    /// samples a second.
    fn of(lengths: [f32; LINES], decay: [f32; 3], corners: [f32; 2], rate: f32) -> Filters {
        let mut filters = Filters {
            gain: [0.0; LINES],
            first: [[0.0; LINES]; 2],
            second: [[0.0; LINES]; 2],
            air: [0.0; LINES],
            entry: 0.0,
        };
        let air_hz = AIR_HZ.min(rate / 3.0);
        let air_db = AIR_DB * (air_hz / AIR_HZ).powi(2);
        let turn = (std::f32::consts::TAU * air_hz / rate).cos();
        let decay = decay.map(f32::exp);
        let mut kept = 0.0;
        for (line, length) in lengths.into_iter().enumerate() {
            // The echo is 60 dB quieter after the decay time.
            let mut loss = decay.map(|seconds| -60.0 * length / seconds);
            loss[2] += AIR_BELOW * air_db * length;
            let [base, first, second] = shelves(loss);
            let factor = |db: f32| (db * std::f32::consts::LN_10 / 20.0).exp();
            filters.gain[line] = factor(base);
            for (into, corner, db) in [
                (&mut filters.first, corners[0], first),
                (&mut filters.second, corners[1], second),
            ] {
                let gains = ShelfGains::new(corner, factor(db));
                into[0][line] = gains.follow;
                into[1][line] = gains.change;
            }
            filters.air[line] = follower(factor(-air_db * length).powi(2), turn);
            kept += factor(loss[1]).powi(2) / LINES as f32;
        }
        // Each pass keeps this share of the energy, and each ear hears one of the outputs.
        let kept = kept.clamp(1e-3, 0.9999);
        filters.entry = ((1.0 - FIRST_SHARE) * LINES as f32 * (1.0 - kept) / kept).sqrt();
        filters
    }
}

/// How much of its last output a simple low-pass filter has to keep so that it lets this share of
/// the energy through (below 1) at the frequency whose turn in a sample has the cosine `turn`.
fn follower(energy: f32, turn: f32) -> f32 {
    // (1 - x)^2 = energy * (1 - 2 x turn + x^2), solved for the smaller x.
    let lost = 1.0 - energy;
    let half = 1.0 - energy * turn;
    if lost < 1e-4 {
        return 0.0;
    }
    (half - (half * half - lost * lost).max(0.0).sqrt()) / lost
}

/// The level and the steps of two shelves, in dB, that give each band this gain, in dB (below 0).
fn shelves(loss: [f32; 3]) -> [f32; 3] {
    // Three equations: loss[band] = level + SHARES[band] * (first, second).
    let part = |band: usize, shelf: usize| SHARES[band][shelf] - SHARES[0][shelf];
    let [first, second] = two_steps(
        [[part(1, 0), part(1, 1)], [part(2, 0), part(2, 1)]],
        [loss[1] - loss[0], loss[2] - loss[0]],
    );
    let level = loss[0] - SHARES[0][0] * first - SHARES[0][1] * second;
    let most = DEEPEST * loss[0];
    let [level, first, second] = if level > most {
        // Then the lowest band loses a little more than it should, and the others what they should.
        let [first, second] = two_steps([SHARES[1], SHARES[2]], [loss[1] - most, loss[2] - most]);
        [most, first, second]
    } else {
        [level, first, second]
    };
    // Nothing may grow in the lines, also not below and above the bands.
    let most = 0.2 * loss[0].max(loss[1]).max(loss[2]);
    let level = level.min(most);
    [level, first, second.min(most - level - first)]
}

/// The two numbers of two equations: `shares[equation]` times them is `sums[equation]`.
fn two_steps(shares: [[f32; 2]; 2], sums: [f32; 2]) -> [f32; 2] {
    let [[a, b], [c, d]] = shares;
    let whole = a * d - b * c;
    [
        (sums[0] * d - b * sums[1]) / whole,
        (a * sums[1] - c * sums[0]) / whole,
    ]
}

/// From one value to another over a step.
#[derive(Debug, Clone, Copy, Default)]
struct Ramp {
    from: f32,
    to: f32,
}

impl Ramp {
    fn at(self, share: f32) -> f32 {
        self.from + (self.to - self.from) * share
    }
}

/// What a [`Tail`] needs to know for the next samples.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Step {
    /// While the places change, the old and the new ones are both read, with these shares.
    /// Otherwise only the second ones count.
    places: [Places; 2],
    share: [Ramp; 2],
    changing: bool,
    /// The lengths of the lines in whole samples, how far their ends are beyond that, from the
    /// nearest point of their swing on, how much further they go with each sample, and the middle
    /// of the swing.
    lines: [usize; LINES],
    sway: [f32; LINES],
    drift: [f32; LINES],
    centre: usize,
    filters: Filters,
    /// The loudness of what goes in.
    loudness: Ramp,
    /// What is left of a sound afterwards in the room with the longest decay.
    fade: f32,
}

/// How a room sounds, without any sound in it. It glides from room to room.
#[derive(Debug)]
pub(crate) struct Shape {
    rate: f32,
    corners: [f32; 2],
    goal: Goal,
    decay: [f32; 3],
    /// The lengths of the lines now, in samples. They glide to those of the places: two reads at
    /// once would add up wherever they are alike, and as the sound goes round and round, it would
    /// get louder with every pass.
    lines: [f32; LINES],
    places: Places,
    /// The places it is on the way to, and how far that is done.
    next: Option<Places>,
    done: f32,
    rest: f32,
    /// How far each line's end is in its swing, in radians.
    phases: [f32; LINES],
    filters: Filters,
    loudness: f32,
}

impl Shape {
    pub(crate) fn new(rate: f32) -> Shape {
        let goal = Goal::of(&Room::OPEN);
        let places = Places::of(goal, rate);
        let corners = band_edges().map(|hz| corner(hz, rate));
        Shape {
            rate,
            corners,
            goal,
            decay: goal.decay,
            lines: places.lines.map(|line| line as f32),
            places,
            next: None,
            done: 0.0,
            rest: 0.0,
            // Spread over the circle, none like another.
            phases: std::array::from_fn(|line| line as f32 * 2.399_963),
            filters: Filters::of(
                places.lines.map(|line| line as f32 / rate),
                goal.decay,
                corners,
                rate,
            ),
            loudness: goal.loudness().sqrt(),
        }
    }

    /// The room to become. [`Room::strength`] is not used here.
    pub(crate) fn set(&mut self, room: &Room) {
        self.goal = Goal::of(room);
    }

    /// Is the room it was told to become, at once: good while nothing sounds.
    pub(crate) fn settle(&mut self) {
        if self.next.is_none()
            && self.places.goal == self.goal
            && self.decay == self.goal.decay
            && self.lines == self.places.lines.map(|line| line as f32)
        {
            return;
        }
        self.places = Places::of(self.goal, self.rate);
        self.lines = self.places.lines.map(|line| line as f32);
        self.next = None;
        self.rest = 0.0;
        self.decay = self.goal.decay;
        self.loudness = self.goal.loudness().sqrt();
        self.remake_filters();
    }

    fn remake_filters(&mut self) {
        let lengths = self.lines.map(|line| line / self.rate);
        self.filters = Filters::of(lengths, self.decay, self.corners, self.rate);
    }

    /// The next `length` samples, at most [`STEP`].
    pub(crate) fn step(&mut self, length: usize) -> Step {
        let seconds = length as f32 / self.rate;
        let mut moved = false;

        let share = 1.0 - (-seconds / GLIDE).exp();
        for (now, goal) in self.decay.iter_mut().zip(self.goal.decay) {
            if *now != goal {
                *now = if (goal - *now).abs() < 1e-3 {
                    goal
                } else {
                    *now + (goal - *now) * share
                };
                moved = true;
            }
        }
        let loudness = Ramp {
            from: self.loudness,
            to: self.loudness + (self.goal.loudness().sqrt() - self.loudness) * share,
        };
        self.loudness = loudness.to;

        self.rest = (self.rest - seconds).max(0.0);
        if self.next.is_none() && self.rest == 0.0 && !self.places.fit(&self.goal) {
            self.next = Some(Places::of(self.goal, self.rate));
            self.done = 0.0;
        }
        // They add up to 1, so that two reads together are never louder than the louder one, not
        // even where the sound is the same in both.
        let shares = |done: f32| [1.0 - done, done];
        let mut places = [self.places; 2];
        let mut share = [Ramp::default(), Ramp { from: 1.0, to: 1.0 }];
        let changing = self.next.is_some();
        if let Some(next) = self.next {
            let from = shares(self.done);
            self.done = (self.done + seconds / CHANGE).min(1.0);
            let to = shares(self.done);
            places[1] = next;
            share = std::array::from_fn(|which| Ramp {
                from: from[which],
                to: to[which],
            });
            if self.done == 1.0 {
                self.places = next;
                self.next = None;
                self.done = 0.0;
                self.rest = REST;
            }
        }
        let before = self.lines;
        let most = STRETCH * length as f32;
        let goal = self.next.unwrap_or(self.places).lines;
        for (now, goal) in self.lines.iter_mut().zip(goal) {
            *now += (goal as f32 - *now).clamp(-most, most);
        }
        if moved || self.lines != before {
            self.remake_filters();
        }

        let depth = (SWAY * self.rate).round();
        // Whole samples, and two more, so that nothing is read before it is written.
        let centre = depth + 2.0;
        let mut lines = [0; LINES];
        let mut sway = [0.0; LINES];
        let mut drift = [0.0; LINES];
        for line in 0..LINES {
            let whole = before[line].min(self.lines[line]).floor();
            lines[line] = whole as usize;
            let phase = &mut self.phases[line];
            let from = centre + depth * phase.sin() + (before[line] - whole);
            *phase =
                (*phase + std::f32::consts::TAU * SWAY_HZ[line] * seconds) % std::f32::consts::TAU;
            let to = centre + depth * phase.sin() + (self.lines[line] - whole);
            sway[line] = from;
            drift[line] = (to - from) / length.max(1) as f32;
        }
        Step {
            places,
            share,
            changing,
            lines,
            sway,
            drift,
            centre: centre as usize,
            filters: self.filters,
            loudness,
            fade: (-6.9 * seconds / DECAY.end()).exp(),
        }
    }
}

/// The last samples of a sound. Its length is a power of two.
#[derive(Debug, Clone)]
struct Ring<T> {
    samples: Vec<T>,
}

impl<T: Copy + Default> Ring<T> {
    /// Room for a delay of `seconds`.
    fn new(seconds: f32, rate: f32) -> Ring<T> {
        let length = (seconds * rate) as usize + 64;
        Ring {
            samples: vec![T::default(); length.next_power_of_two()],
        }
    }

    fn at(&self, at: usize) -> &T {
        &self.samples[at & (self.samples.len() - 1)]
    }

    fn set(&mut self, at: usize, value: T) {
        let last = self.samples.len() - 1;
        self.samples[at & last] = value;
    }
}

/// What still sounds in a room.
#[derive(Debug, Clone)]
pub(crate) struct Tail {
    /// What was said, what came out of each diffuser, the smeared sound, and the lines.
    said: Ring<f32>,
    diffusers: [Ring<f32>; 4],
    smeared: Ring<f32>,
    lines: Ring<[f32; LINES]>,
    /// The low part of each shelf, and the last samples of the air's filter.
    first: [f32; LINES],
    second: [f32; LINES],
    air: [f32; LINES],
    /// Counts the samples.
    now: usize,
    /// For how many samples nothing worth hearing went in or round, and after how many of them
    /// nothing is left.
    quiet: usize,
    patience: usize,
    awake: bool,
    /// The loudest sample that was said, as loud as it can still be.
    loudest: f32,
}

impl Tail {
    /// An empty room. All its memory is taken here.
    pub(crate) fn new(rate: f32) -> Tail {
        let longest = LENGTH.end() * RATIOS[LINES - 1] + 2.0 * SWAY;
        Tail {
            said: Ring::new(*BEFORE.end(), rate),
            diffusers: DIFFUSERS.map(|share| Ring::new(WAY.end() * share, rate)),
            smeared: Ring::new(WAY.end() * FIRST[FIRST.len() - 1], rate),
            lines: Ring::new(longest, rate),
            first: [0.0; LINES],
            second: [0.0; LINES],
            air: [0.0; LINES],
            now: 0,
            quiet: 0,
            patience: ((BEFORE.end() + 2.0 * longest) * rate) as usize,
            awake: false,
            loudest: 0.0,
        }
    }

    /// Whether nothing sounds in it.
    pub(crate) fn is_silent(&self) -> bool {
        !self.awake
    }

    /// Silence at once.
    pub(crate) fn clear(&mut self) {
        if !self.awake {
            return;
        }
        self.awake = false;
        self.quiet = 0;
        self.loudest = 0.0;
        for ring in self
            .diffusers
            .iter_mut()
            .chain([&mut self.said, &mut self.smeared])
        {
            ring.samples.fill(0.0);
        }
        self.lines.samples.fill([0.0; LINES]);
        self.first = [0.0; LINES];
        self.second = [0.0; LINES];
        self.air = [0.0; LINES];
    }

    /// Says `sound`, at most [`STEP`] samples of it, into the room and adds what comes back,
    /// `gain` times, to `out`, which is as long.
    pub(crate) fn step(
        &mut self,
        step: &Step,
        sound: &[f32],
        gain: [f32; 2],
        out: &mut [[f32; 2]],
    ) {
        if !self.awake {
            if sound.iter().all(|sample| sample.abs() < 1e-6) {
                return;
            }
            self.awake = true;
        }
        let gain = Ramp {
            from: gain[0],
            to: gain[1],
        };
        let loudest = if step.changing {
            self.run::<true>(step, sound, gain, out)
        } else {
            self.run::<false>(step, sound, gain, out)
        };
        if loudest < SILENT {
            self.quiet += sound.len();
            if self.quiet > self.patience {
                self.clear();
            }
        } else {
            self.quiet = 0;
        }
    }

    /// Gives the loudest sample that went in or round.
    fn run<const CHANGING: bool>(
        &mut self,
        step: &Step,
        sound: &[f32],
        gain: Ramp,
        out: &mut [[f32; 2]],
    ) -> f32 {
        let [old, new] = &step.places;
        let filters = &step.filters;
        let first_gain = FIRST_SHARE.sqrt();
        let share = 1.0 / sound.len().max(1) as f32;
        self.loudest = sound
            .iter()
            .filter(|sample| sample.is_finite())
            .fold(self.loudest * step.fade, |most, now| most.max(now.abs()))
            .min(LOUDEST);
        let most = MOST * self.loudest;
        let mut loudest = 0.0f32;
        for (count, (sample, out)) in sound.iter().zip(out).enumerate() {
            let way = (count + 1) as f32 * share;
            let shares = step.share.map(|ramp| ramp.at(way));
            let now = self.now;
            let read = |ring: &Ring<f32>, old: usize, new: usize| {
                let sound = *ring.at(now.wrapping_sub(new));
                if CHANGING {
                    ring.at(now.wrapping_sub(old)) * shares[0] + sound * shares[1]
                } else {
                    sound
                }
            };

            let said = if sample.is_finite() {
                sample.clamp(-LOUDEST, LOUDEST) * step.loudness.at(way)
            } else {
                0.0
            };
            self.said.set(now, said);
            let mut smeared = read(&self.said, old.before, new.before);
            for (at, ring) in self.diffusers.iter_mut().enumerate() {
                let held = read(ring, old.diffusers[at], new.diffusers[at]);
                let kept = smeared + DIFFUSION * held;
                ring.set(now, kept);
                smeared = held - DIFFUSION * kept;
            }
            self.smeared.set(now, smeared);
            let mut ears = [0.0f32; 2];
            for (at, gain) in FIRST_GAIN.iter().enumerate() {
                ears[at % 2] += gain * read(&self.smeared, old.first[at], new.first[at]);
            }

            let mut ends = self.ends(step, count);
            for (line, end) in ends.iter_mut().enumerate() {
                // Two shelves, as in `filter::Shelf`.
                let input = *end * filters.gain[line];
                let half = (input - self.first[line]) * filters.first[0][line];
                let low = self.first[line] + half;
                self.first[line] = low + half;
                let middle = input + filters.first[1][line] * (input - low);
                let half = (middle - self.second[line]) * filters.second[0][line];
                let low = self.second[line] + half;
                self.second[line] = low + half;
                let whole = middle + filters.second[1][line] * (middle - low);
                self.air[line] = whole + filters.air[line] * (self.air[line] - whole);
                *end = self.air[line];
            }
            hadamard(&mut ends);
            // Two of its outputs are what the ears hear: they have nothing in common.
            let gain = gain.at(way);
            out[0] += gain * (ends[1] + first_gain * ears[0]).clamp(-most, most);
            out[1] += gain * (ends[2] + first_gain * ears[1]).clamp(-most, most);
            let entry = smeared * filters.entry * EVEN;
            for (line, end) in ends.iter_mut().enumerate() {
                let sign = if line % 2 == 0 { entry } else { -entry };
                *end = (*end + sign).clamp(-LOUDEST, LOUDEST);
                loudest = loudest.max(end.abs());
            }
            self.lines.set(now, ends);
            loudest = loudest.max(said.abs());
            self.now = now.wrapping_add(1);
        }
        loudest
    }

    /// What comes out of the lines, before their filters.
    fn ends(&self, step: &Step, count: usize) -> [f32; LINES] {
        let mut points = [[0.0f32; LINES]; 4];
        let mut shares = [0.0f32; LINES];
        for line in 0..LINES {
            let sway = step.sway[line] + step.drift[line] * count as f32;
            let whole = sway as usize;
            shares[line] = sway - whole as f32;
            let after = (self.now + 1).wrapping_sub(step.lines[line] - step.centre + whole);
            for (back, point) in points.iter_mut().enumerate() {
                point[line] = self.lines.at(after.wrapping_sub(back))[line];
            }
        }
        let [after, here, before, older] = points;
        std::array::from_fn(|line| {
            // A smooth curve through the four samples (Catmull and Rom).
            let x = shares[line];
            let one = 0.5 * (before[line] - after[line]);
            let two = after[line] - 2.5 * here[line] + 2.0 * before[line] - 0.5 * older[line];
            let three = 0.5 * (older[line] - after[line]) + 1.5 * (here[line] - before[line]);
            ((three * x + two) * x + one) * x + here[line]
        })
    }
}

/// 1 / sqrt(16).
const EVEN: f32 = 0.25;

/// Mixes the lines so that each gets as much of every other one and no energy is lost.
fn hadamard(values: &mut [f32; LINES]) {
    for half in [1, 2, 4, 8] {
        for start in (0..LINES).step_by(2 * half) {
            for at in start..start + half {
                let (a, b) = (values[at], values[at + half]);
                values[at] = a + b;
                values[at + half] = a - b;
            }
        }
    }
    for value in values {
        *value *= EVEN;
    }
}

/// Rooms added up, each as strongly as it matters.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Blend {
    weight: f32,
    decay: [f32; 3],
    size: f32,
    nearest: f32,
}

impl Blend {
    pub(crate) fn add(&mut self, room: &Room, weight: f32) {
        // The middle between 0.5 and 2 seconds is 1 second.
        let log = |value: f32| value.clamp(1e-3, 1e3).ln() * weight;
        let known = [
            room.decay[0],
            room.decay[1],
            room.decay[2],
            room.size,
            room.nearest,
        ];
        if !(weight > 0.0 && weight.is_finite()) || known.iter().any(|value| value.is_nan()) {
            return;
        }
        self.weight += weight;
        for (sum, decay) in self.decay.iter_mut().zip(room.decay) {
            *sum += log(decay);
        }
        self.size += log(room.size);
        self.nearest += log(room.nearest);
    }

    /// The room between them, if there was any.
    pub(crate) fn room(&self) -> Option<Room> {
        let mean = |sum: f32| (sum / self.weight).exp();
        (self.weight > 0.0).then(|| Room {
            decay: self.decay.map(mean),
            size: mean(self.size),
            nearest: mean(self.nearest),
            strength: 1.0,
        })
    }
}

/// The echo of a room for any sound, not only voices, at any sample rate.
///
/// Making one takes all the memory it needs; [`Echo::process`] never allocates and never waits,
/// so it can run in an audio callback. While it is silent it costs nothing.
///
/// ```
/// use mc_voice::acoustics::{Echo, Room};
///
/// let mut echo = Echo::new(48_000);
/// echo.set_room(&Room {
///     decay: [2.4, 1.9, 1.1],
///     size: 4.0,
///     nearest: 2.0,
///     strength: 1.0,
/// });
/// let dry = [0.0f32; 256];
/// let mut out = [[0.0f32; 2]; 256];
/// echo.process(&dry, &mut out);
/// ```
#[derive(Debug)]
pub struct Echo {
    shape: Shape,
    tail: Tail,
    strength: f32,
    goal: f32,
}

impl Echo {
    /// For sound with `rate` samples a second (8000 to 384000).
    #[must_use]
    pub fn new(rate: u32) -> Echo {
        let rate = rate.clamp(8000, 384_000) as f32;
        Echo {
            shape: Shape::new(rate),
            tail: Tail::new(rate),
            strength: 0.0,
            goal: 0.0,
        }
    }

    /// The room the sounds are in. The echo glides there; what sounds already dies away as fast
    /// as in the new room.
    pub fn set_room(&mut self, room: &Room) {
        self.shape.set(room);
        self.goal = if room.strength.is_nan() {
            0.0
        } else {
            room.strength.clamp(0.0, 1.0)
        };
    }

    /// Adds the echo of the next samples of `sound` to `out`, left and right. Both should be
    /// equally long; what one has more than the other is left alone. The sound itself is not
    /// added.
    pub fn process(&mut self, sound: &[f32], out: &mut [[f32; 2]]) {
        if self.tail.is_silent() {
            self.shape.settle();
            self.strength = self.goal;
        }
        let length = sound.len().min(out.len());
        for (sound, out) in sound[..length]
            .chunks(STEP)
            .zip(out[..length].chunks_mut(STEP))
        {
            let to = self.strength + (self.goal - self.strength) * 0.01;
            let step = self.shape.step(sound.len());
            let mut into = [0.0; STEP];
            for (into, sample) in into.iter_mut().zip(sound) {
                *into = sample * to;
            }
            self.strength = to;
            self.tail.step(&step, &into[..sound.len()], [1.0; 2], out);
        }
    }

    /// Whether nothing sounds any more.
    #[must_use]
    pub fn is_silent(&self) -> bool {
        self.tail.is_silent()
    }

    /// Silence at once.
    pub fn clear(&mut self) {
        self.tail.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acoustics::BAND_HZ;
    use crate::testing::{decay_time, largest_bend, level_db, Noise};

    const RATE: f32 = 48_000.0;

    /// A small wooden house, a room full of wool, and a small stone cellar.
    const ROOMS: [Room; 3] = [
        Room {
            decay: [0.6, 0.5, 0.42],
            size: 3.0,
            nearest: 1.5,
            strength: 1.0,
        },
        Room {
            decay: [0.35, 0.15, 0.1],
            size: 3.0,
            nearest: 1.5,
            strength: 1.0,
        },
        Room {
            decay: [1.2, 1.0, 0.6],
            size: 2.4,
            nearest: 1.0,
            strength: 1.0,
        },
    ];

    /// What comes back when `sound` is said into a room, for `seconds`.
    fn answer(room: &Room, sound: &[f32], seconds: f32) -> Vec<[f32; 2]> {
        let mut shape = Shape::new(RATE);
        shape.set(room);
        shape.settle();
        let mut tail = Tail::new(RATE);
        let mut out = vec![[0.0; 2]; (seconds * RATE) as usize];
        let mut into = sound.to_vec();
        into.resize(out.len(), 0.0);
        for (sound, out) in into.chunks(STEP).zip(out.chunks_mut(STEP)) {
            let step = shape.step(sound.len());
            tail.step(&step, sound, [1.0; 2], out);
        }
        out
    }

    fn ear(sound: &[[f32; 2]], which: usize) -> Vec<f32> {
        sound.iter().map(|sample| sample[which]).collect()
    }

    #[test]
    fn every_band_dies_away_as_fast_as_the_room_says() {
        for room in &ROOMS {
            let longest = room.decay.iter().fold(0.0f32, |most, now| most.max(*now));
            let answer = answer(room, &[1.0], longest * 1.4 + 0.1);
            let ears = [ear(&answer, 0), ear(&answer, 1)];
            for (band, wanted) in room.decay.iter().enumerate() {
                // Which echoes meet in one ear is chance, which can make 10 %.
                let times = ears
                    .each_ref()
                    .map(|side| decay_time(side, BAND_HZ[band].into()));
                let got = (times[0] + times[1]) / 2.0;
                // In a dead room the decay differs much within one octave, and the slowest part
                // of it is heard last.
                let allowed = if *wanted < 0.4 { 0.25 } else { 0.10 };
                assert!(
                    (got / wanted - 1.0).abs() < allowed,
                    "band {band}: {got} s instead of {wanted} s"
                );
            }
        }
    }

    #[test]
    fn a_long_echo_gets_darker() {
        let room = Room {
            decay: [6.0, 5.0, 3.0],
            size: 9.0,
            nearest: 6.0,
            strength: 1.0,
        };
        let left = ear(&answer(&room, &[1.0], 4.0), 0);
        // An octave around 8 kHz: without the air it would be 2.4 s.
        let hiss = decay_time(&left, 8000.0);
        assert!((1.3..1.9).contains(&hiss), "{hiss} s");
        let high = decay_time(&left, BAND_HZ[2].into());
        assert!((high / 3.0 - 1.0).abs() < 0.1, "{high} s");
    }

    #[test]
    fn an_echo_is_as_loud_as_its_room_makes_it() {
        let mut noise = Noise::new(5);
        let sound: Vec<f32> = (0..(1.5 * RATE) as usize)
            .map(|_| noise.sample() * 0.3)
            .collect();
        for room in &ROOMS {
            let answer = answer(room, &sound, 1.5);
            let from = RATE as usize / 2;
            let said = level_db(&sound[from..]);
            for which in 0..2 {
                let got = level_db(&ear(&answer, which)[from..]) - said;
                let wanted = 10.0 * Goal::of(room).loudness().log10();
                // White noise has most of its energy where the high band is, which dies sooner.
                assert!(
                    got < wanted + 1.0 && got > wanted - 4.0,
                    "{got} dB instead of {wanted} dB"
                );
            }
        }
    }

    #[test]
    fn the_ears_hear_different_echoes() {
        let answer = answer(&ROOMS[2], &[1.0], 1.0);
        let (left, right) = (ear(&answer, 0), ear(&answer, 1));
        let both: f32 = left.iter().zip(&right).map(|(a, b)| a * b).sum();
        let energy = |ear: &[f32]| ear.iter().map(|sample| sample * sample).sum::<f32>();
        let alike = both / (energy(&left) * energy(&right)).sqrt();
        assert!(alike.abs() < 0.2, "{alike}");
    }

    #[test]
    fn nothing_comes_before_the_nearest_wall() {
        let room = Room {
            nearest: 6.86,
            ..ROOMS[0]
        };
        // 40 ms there and back.
        let left = ear(&answer(&room, &[1.0], 0.1), 0);
        let first = left.iter().position(|sample| sample.abs() > 1e-4);
        let first = first.expect("an echo") as f32 / RATE;
        assert!((0.040..0.046).contains(&first), "{first} s");
    }

    #[test]
    fn walking_from_room_to_room_does_not_click() {
        let mut shape = Shape::new(RATE);
        let mut tail = Tail::new(RATE);
        // Low sound without a sudden start: every click stands out.
        let tone = |at: usize| {
            let t = at as f32 / RATE;
            0.5 * (t * 4.0).min(1.0) * (std::f32::consts::TAU * 150.0 * t).sin()
        };
        let mut out = Vec::new();
        for block in 0..300 {
            // Another room every 150 ms: far more than anybody could walk.
            if block % 15 == 0 {
                shape.set(&ROOMS[block / 15 % 3]);
            }
            for part in 0..15 {
                let start = (block * 15 + part) * STEP;
                let sound: Vec<f32> = (start..start + STEP).map(tone).collect();
                let mut heard = [[0.0; 2]; STEP];
                let step = shape.step(STEP);
                tail.step(&step, &sound, [1.0; 2], &mut heard);
                out.extend(heard);
            }
        }
        for which in 0..2 {
            let sound = ear(&out, which);
            assert!(level_db(&sound[sound.len() / 2..]) > -30.0);
            // The tone itself bends by 0.0002 of its size.
            let bend = largest_bend(&sound);
            assert!(bend < 0.002, "{bend}");
        }
    }

    /// The loudest sample of the echo of `sound` (which gets the time in seconds) for `seconds`,
    /// in a room that is another one every 0.45 s.
    fn loudest(rate: u32, seconds: f32, rooms: &[Room], sound: &mut dyn FnMut(f32) -> f32) -> f32 {
        let mut echo = Echo::new(rate);
        let mut loudest = 0.0f32;
        for block in 0..(seconds * rate as f32) as usize / 128 {
            let start = (block * 128) as f32 / rate as f32;
            echo.set_room(&rooms[(start / 0.45) as usize % rooms.len()]);
            let sound: [f32; 128] =
                std::array::from_fn(|at| sound(start + at as f32 / rate as f32));
            let mut out = [[0.0; 2]; 128];
            echo.process(&sound, &mut out);
            loudest = out
                .iter()
                .flatten()
                .fold(loudest, |most, now| most.max(now.abs()));
        }
        loudest
    }

    /// Someone walks through caves: again and again the room is a little larger or smaller. The
    /// same low sound is in all of them, and it goes round hundreds of times a second.
    #[test]
    fn walking_makes_no_echo_louder_than_standing() {
        let room = |decay: f32, size: f32, nearest: f32| Room {
            decay: [1.2 * decay, decay, 0.6 * decay],
            size,
            nearest,
            strength: 1.0,
        };
        let mut low = |t: f32| {
            [60.0, 150.0, 400.0]
                .map(|hz| 0.04 * (std::f32::consts::TAU * hz * t).sin())
                .iter()
                .sum()
        };
        for (rate, rooms) in [
            (48_000, [room(1.5, 1.2, 0.6), room(1.5, 1.6, 0.9)]),
            (48_000, [room(2.5, 1.0, 0.5), room(2.5, 1.3, 0.8)]),
            (48_000, [room(4.0, 1.5, 0.8), room(4.0, 2.0, 0.8)]),
            (48_000, [room(3.0, 9.0, 4.0), room(3.0, 11.0, 5.0)]),
            (192_000, [room(1.5, 1.2, 0.6), room(1.5, 1.6, 0.9)]),
        ] {
            let still = rooms.map(|room| loudest(rate, 0.8, &[room], &mut low));
            let walking = loudest(rate, 2.0, &rooms, &mut low);
            // Between two rooms a tone can meet a resonance that neither of them has.
            let most = 2.0 * still[0].max(still[1]);
            assert!(walking < most, "{rooms:?}: {walking}, still {still:?}");
        }
    }

    /// Whatever the rooms are, the echo of a sound that is over only gets quieter.
    #[test]
    fn what_is_over_dies_away_from_room_to_room() {
        let mut noise = Noise::new(21);
        for _ in 0..5 {
            let mut echo = Echo::new(48_000);
            let mut out = [[0.0; 2]; 480];
            let mut levels = Vec::new();
            for block in 0..500 {
                if block % 20 == 0 {
                    let decay = noise.between(0.8, 5.0);
                    echo.set_room(&Room {
                        decay: [decay, decay, 0.7 * decay],
                        size: noise.between(0.8, 5.0),
                        nearest: noise.between(0.5, 3.0),
                        strength: 1.0,
                    });
                }
                let said: [f32; 480] = std::array::from_fn(|at| {
                    let t = (block * 480 + at) as f32 / 48_000.0;
                    let low = (std::f32::consts::TAU * 70.0 * t).sin();
                    if block < 50 {
                        0.2 * low + 0.1 * noise.sample()
                    } else {
                        0.0
                    }
                });
                out.fill([0.0; 2]);
                echo.process(&said, &mut out);
                levels.push(level_db(&ear(&out, 0)).max(level_db(&ear(&out, 1))));
            }
            let loudest = |part: &[f32]| part.iter().copied().fold(f32::MIN, f32::max);
            let seconds: Vec<f32> = levels[60..].chunks_exact(100).map(loudest).collect();
            let falls = seconds.windows(2).all(|pair| pair[1] < pair[0] - 3.0);
            assert!(falls, "{seconds:?}");
        }
    }

    /// Should the lines ever give more than they get all the same, nobody's ears pay for it.
    #[test]
    fn even_a_broken_echo_is_not_loud() {
        let mut shape = Shape::new(RATE);
        shape.set(&ROOMS[2]);
        shape.settle();
        let mut tail = Tail::new(RATE);
        let mut loudest = 0.0f32;
        for block in 0..3000 {
            let mut step = shape.step(STEP);
            step.filters.gain = [1.3; LINES];
            let sound = if block < 100 {
                [0.1; STEP]
            } else {
                [0.0; STEP]
            };
            let mut out = [[0.0; 2]; STEP];
            tail.step(&step, &sound, [1.0; 2], &mut out);
            loudest = out
                .iter()
                .flatten()
                .fold(loudest, |most, now| most.max(now.abs()));
        }
        assert!((0.39..0.401).contains(&loudest), "{loudest}");
    }

    #[test]
    fn a_silent_room_sleeps_and_wakes() {
        let mut echo = Echo::new(48_000);
        echo.set_room(&ROOMS[1]);
        assert!(echo.is_silent());
        let mut out = [[0.0; 2]; 480];
        echo.process(&[0.0; 480], &mut out);
        assert!(echo.is_silent());
        assert_eq!(out, [[0.0; 2]; 480]);

        echo.process(&[0.5; 480], &mut out);
        assert!(!echo.is_silent());
        let blocks = (0..200).take_while(|_| {
            echo.process(&[0.0; 480], &mut out);
            !echo.is_silent()
        });
        // The low band needs 0.35 s for 60 dB; then nothing is worth hearing.
        let blocks = blocks.count();
        assert!((30..120).contains(&blocks), "{blocks}");

        echo.process(&[0.5; 480], &mut out);
        assert!(!echo.is_silent());
        echo.clear();
        assert!(echo.is_silent());
        out = [[0.0; 2]; 480];
        echo.process(&[0.0; 480], &mut out);
        assert_eq!(out, [[0.0; 2]; 480]);
    }

    #[test]
    fn single_tails_add_up_to_the_whole() {
        let mut shape = Shape::new(RATE);
        shape.set(&ROOMS[0]);
        let mut noise = Noise::new(9);
        let mut tails = [Tail::new(RATE), Tail::new(RATE), Tail::new(RATE)];
        let mut largest = 0.0f32;
        for step in 0..1500 {
            if step == 500 {
                shape.set(&ROOMS[2]);
            }
            let one: Vec<f32> = (0..STEP).map(|_| noise.sample() * 0.2).collect();
            let two: Vec<f32> = (0..STEP).map(|_| noise.sample() * 0.2).collect();
            let both: Vec<f32> = one.iter().zip(&two).map(|(a, b)| a + b).collect();
            let now = shape.step(STEP);
            let mut parts = [[0.0; 2]; STEP];
            let mut whole = [[0.0; 2]; STEP];
            tails[0].step(&now, &one, [1.0; 2], &mut parts);
            tails[1].step(&now, &two, [1.0; 2], &mut parts);
            tails[2].step(&now, &both, [1.0; 2], &mut whole);
            for (a, b) in parts.iter().zip(&whole) {
                largest = largest.max((a[0] - b[0]).abs()).max((a[1] - b[1]).abs());
            }
        }
        assert!(largest < 1e-5, "{largest}");
    }

    #[test]
    fn nonsense_does_no_harm() {
        let mut noise = Noise::new(3);
        let strange = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -1.0,
            0.0,
            1e-30,
            1e30,
        ];
        for rate in [0, 8000, 11_025, 44_100, 48_000, 192_000, u32::MAX] {
            let mut echo = Echo::new(rate);
            let rate = rate.clamp(8000, 384_000) as f32;
            for round in 0..40 {
                let any = |noise: &mut Noise| {
                    let which = (noise.share() * 20.0) as usize;
                    strange
                        .get(which)
                        .copied()
                        .unwrap_or_else(|| noise.between(0.0, 30.0))
                };
                echo.set_room(&Room {
                    decay: std::array::from_fn(|_| any(&mut noise)),
                    size: any(&mut noise),
                    nearest: any(&mut noise),
                    strength: any(&mut noise),
                });
                let mut sound: Vec<f32> = (0..777).map(|_| noise.sample()).collect();
                if round % 7 == 3 {
                    sound[13] = strange[round % 4];
                    sound[14] = 1e30;
                }
                let mut out = vec![[0.0; 2]; 700];
                echo.process(&sound, &mut out);
                assert!(out.iter().flatten().all(|sample| sample.abs() < 500.0));
            }
            // And it still dies away.
            echo.set_room(&ROOMS[1]);
            let mut out = vec![[0.0; 2]; 512];
            for _ in 0..(3.0 * rate / 512.0) as usize {
                out.fill([0.0; 2]);
                echo.process(&[0.0; 512], &mut out);
            }
            let loudest = out
                .iter()
                .flatten()
                .fold(0.0f32, |most, now| most.max(now.abs()));
            assert!(loudest < 1e-3, "{rate}: {loudest}");
        }
    }

    #[test]
    fn no_decay_makes_the_lines_grow() {
        // Decays as uneven as they can be: the loop must lose something at every frequency.
        for room in [
            [12.0, 12.0, 0.01],
            [12.0, 0.05, 12.0],
            [0.05, 12.0, 0.05],
            [0.05, 0.05, 12.0],
            [12.0, 1.0, 1.0],
            [1.0, 1.0, 12.0],
        ] {
            let goal = Goal::of(&Room {
                decay: room,
                size: 3.0,
                nearest: 1.0,
                strength: 1.0,
            });
            let corners = band_edges().map(|hz| corner(hz, RATE));
            let filters = Filters::of([0.016; LINES], goal.decay, corners, RATE);
            for step in 0..200 {
                let turn = std::f32::consts::PI * (step as f32 / 199.0).powi(3);
                let (sin, cos) = turn.sin_cos();
                let shelf = |[follow, change]: &[[f32; LINES]; 2]| {
                    // The low part of the sound: follow (1 + 1/z) / (1 - (1 - 2 follow) / z).
                    let back = 1.0 - 2.0 * follow[0];
                    let (p, q) = (follow[0] * (1.0 + cos), -follow[0] * sin);
                    let (r, s) = (1.0 - back * cos, back * sin);
                    let size = r * r + s * s;
                    let low = [(p * r + q * s) / size, (q * r - p * s) / size];
                    (1.0 + change[0] * (1.0 - low[0])).hypot(change[0] * low[1])
                };
                let gain = filters.gain[0] * shelf(&filters.first) * shelf(&filters.second);
                assert!(gain < 1.0, "{room:?}: {gain} at {turn}");
            }
        }
    }
}
