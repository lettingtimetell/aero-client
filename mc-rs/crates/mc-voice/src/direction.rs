//! Where a voice comes from: a little earlier and brighter in the ear that is turned to it.
//!
//! A head is taken as a ball of 17.5 cm. Sound from the side reaches the far ear up to 0.65 ms
//! later (Woodworth's formula) and without its high frequencies, which bend around the head
//! badly (the one-pole model of Brown and Duda, "A structural model for binaural sound
//! synthesis", 1998, made milder). The far ear always gets the low half of the voice, so nobody
//! ever sounds as if they spoke into one ear. From behind a voice is only a little duller.

use crate::acoustics::Listener;
use crate::codec::RATE;
use crate::filter::{corner, Shelf, ShelfGains};

/// The head's radius in metres and the speed of sound in metres per second.
const HEAD: f32 = 0.0875;
const SOUND: f32 = 343.0;
/// How the far ear's treble compares with the near ear's, before it is made milder.
const SHADOW: f32 = 0.2;
/// The angle from the ear's axis at which its treble is lowest, in half turns.
const DARKEST: f32 = 150.0 / 180.0;
/// How much of the difference between the ears is kept, in dB: 1 = all of it.
const MILD: f32 = 0.7;
/// The difference of the whole voice between the ears, for listeners with loudspeakers: dB at
/// each ear with the voice exactly at the side.
const LEAN_DB: f32 = 2.0;
/// The treble from behind.
const BEHIND: f32 = 0.7;
/// Closer than this the voice is inside the head and has no side.
const INSIDE: f32 = 0.5;

/// Where a voice is, seen from the listener's head.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Seen {
    /// -1 = exactly left, 1 = exactly right.
    pub(crate) side: f32,
    /// 1 = exactly in front, -1 = behind.
    pub(crate) front: f32,
}

impl Seen {
    /// No direction at all.
    pub(crate) const CENTRE: Seen = Seen {
        side: 0.0,
        front: 1.0,
    };
}

/// How far a place is from the listener, in blocks.
pub(crate) fn distance(listener: &Listener, at: [f64; 3]) -> f32 {
    let away: f64 = (0..3)
        .map(|axis| (at[axis] - listener.position[axis]).powi(2))
        .sum();
    away.sqrt() as f32
}

/// Where a place is, as the listener's head is turned. Places that are no numbers are nowhere.
pub(crate) fn seen(listener: &Listener, at: [f64; 3]) -> Seen {
    let away: [f32; 3] = std::array::from_fn(|axis| (at[axis] - listener.position[axis]) as f32);
    let distance = distance(listener, at);
    let (sin_yaw, cos_yaw) = listener.yaw.to_radians().sin_cos();
    let (sin_pitch, cos_pitch) = listener.pitch.to_radians().sin_cos();
    let right = -away[0] * cos_yaw - away[2] * sin_yaw;
    let ahead =
        -away[0] * sin_yaw * cos_pitch - away[1] * sin_pitch + away[2] * cos_yaw * cos_pitch;
    let near = distance.max(INSIDE);
    let seen = Seen {
        side: (right / near).clamp(-1.0, 1.0),
        front: if distance < INSIDE {
            1.0
        } else {
            (ahead / near).clamp(-1.0, 1.0)
        },
    };
    if seen.side.is_finite() && seen.front.is_finite() {
        seen
    } else {
        Seen::CENTRE
    }
}

/// The samples the voice is held back at least, so that the filter between samples has its
/// neighbours, and the longest way around the head.
const EARLIEST: f32 = 2.0;
const HISTORY: usize = 64;

/// The two ears, for one voice.
#[derive(Debug)]
pub(crate) struct Ears {
    seen: Seen,
    /// The last samples of the voice, in front of the block that is worked on.
    history: [f32; HISTORY],
    /// For the left and the right ear: how late the voice comes, how loud, and its treble.
    late: [f32; 2],
    level: [f32; 2],
    treble: [f32; 2],
    behind: f32,
    shelves: [Shelf; 2],
    back: Shelf,
    pole: f32,
    back_corner: f32,
    line: Vec<f32>,
}

/// The filters are made anew after so many samples while the head turns.
const STEP: usize = 48;

/// 1, 2, 3, ...: how many samples of a step have gone by.
const COUNT: [f32; STEP] = {
    let mut count = [0.0; STEP];
    let mut at = 0;
    while at < STEP {
        count[at] = (at + 1) as f32;
        at += 1;
    }
    count
};

/// Something that moves evenly over a block.
#[derive(Debug, Clone, Copy)]
struct Glide {
    from: f32,
    /// How far it moves with each sample.
    step: f32,
}

impl Glide {
    fn new(from: f32, to: f32, samples: usize) -> Glide {
        Glide {
            from,
            step: (to - from) / samples.max(1) as f32,
        }
    }

    /// Where it is after so many samples.
    fn after(self, samples: f32) -> f32 {
        self.from + self.step * samples
    }
}

impl Ears {
    pub(crate) fn new() -> Ears {
        let mut ears = Ears {
            seen: Seen::CENTRE,
            history: [0.0; HISTORY],
            late: [EARLIEST; 2],
            level: [1.0; 2],
            treble: [1.0; 2],
            behind: 1.0,
            shelves: [Shelf::default(); 2],
            back: Shelf::default(),
            // The ball's own frequency: twice the speed of sound over its radius.
            pole: corner(2.0 * SOUND / HEAD / std::f32::consts::TAU, RATE as f32),
            back_corner: corner(3500.0, RATE as f32),
            line: Vec::with_capacity(HISTORY + 480),
        };
        ears.reset(Seen::CENTRE);
        ears
    }

    /// Starts at a place, without moving there.
    pub(crate) fn reset(&mut self, seen: Seen) {
        self.seen = seen;
        (self.late, self.level, self.treble, self.behind) = wanted(seen);
        self.history = [0.0; HISTORY];
        self.shelves = self
            .treble
            .map(|treble| Shelf::new(ShelfGains::with_pole(self.pole, treble)));
        self.back = Shelf::new(ShelfGains::new(self.back_corner, self.behind));
    }

    /// Adds the voice to what both ears hear, moving to `to` over the block.
    pub(crate) fn add(&mut self, voice: &[f32], to: Seen, out: &mut [[f32; 2]]) {
        let from = (self.late, self.level, self.treble, self.behind);
        // Somebody who stands still needs no new angles.
        let (late, level, treble, behind) = if to == self.seen { from } else { wanted(to) };
        let glide = |from: f32, to: f32| Glide::new(from, to, voice.len());

        self.line.clear();
        self.line.extend_from_slice(&self.history);
        let mut done = 0;
        let mut back = self.back;
        for step in voice.chunks(STEP) {
            done += step.len();
            let high = glide(from.3, behind).after(done as f32);
            back.toward(ShelfGains::new(self.back_corner, high), step.len());
            self.line
                .extend(step.iter().map(|sample| back.run(*sample)));
        }
        self.back = back;

        let mut done = 0;
        let [mut left, mut right] = self.shelves;
        for step in out[..voice.len()].chunks_mut(STEP) {
            let start = done;
            done += step.len();
            let mut sounds = [[0.0; STEP]; 2];
            for (ear, shelf) in [&mut left, &mut right].into_iter().enumerate() {
                let high = glide(from.2[ear], treble[ear]).after(done as f32);
                shelf.toward(ShelfGains::with_pole(self.pole, high), step.len());
                listen(
                    &self.line,
                    start,
                    glide(from.0[ear], late[ear]),
                    glide(from.1[ear], level[ear]),
                    &mut sounds[ear][..step.len()],
                );
            }
            for ((sample, at_left), at_right) in step.iter_mut().zip(&sounds[0]).zip(&sounds[1]) {
                sample[0] += left.run(*at_left);
                sample[1] += right.run(*at_right);
            }
        }
        self.shelves = [left, right];
        let end = self.line.len();
        self.history.copy_from_slice(&self.line[end - HISTORY..end]);
        (self.late, self.level, self.treble, self.behind) = (late, level, treble, behind);
        self.seen = to;
        self.shelves.iter_mut().for_each(Shelf::settle);
        self.back.settle();
    }
}

/// How late, how loud and how bright both ears hear a voice at a place, and how bright the voice
/// is at all.
fn wanted(seen: Seen) -> ([f32; 2], [f32; 2], [f32; 2], f32) {
    let sides = [-seen.side, seen.side];
    // How much longer the way to an ear is than to the one that is turned to the voice.
    let angle = seen.side.asin();
    let around = HEAD / SOUND * (angle.abs() + angle.abs().sin()) * RATE as f32;
    let late = sides.map(|side| EARLIEST + if side < 0.0 { around } else { 0.0 });
    let level = sides.map(|side| 10f32.powf(LEAN_DB * side / 20.0));
    let treble = sides.map(|side| (treble(side) / treble(0.0)).powf(MILD));
    // Only what is behind the ears is duller.
    let behind = 1.0 - (1.0 - BEHIND) * (-seen.front).max(0.0);
    (late, level, treble, behind)
}

/// The treble at an ear for a voice whose direction has this cosine to the ear's axis.
fn treble(cos: f32) -> f32 {
    let angle = cos.clamp(-1.0, 1.0).acos() / std::f32::consts::PI;
    (1.0 + SHADOW / 2.0) + (1.0 - SHADOW / 2.0) * (angle / DARKEST * std::f32::consts::PI).cos()
}

/// What an ear hears while the samples after `done` of a block go by, at most [`STEP`] of them:
/// the sound of `line`, which begins [`HISTORY`] samples before the block, so late and so loud.
fn listen(line: &[f32], done: usize, late: Glide, level: Glide, out: &mut [f32]) {
    let before = done as f32;
    let whole = late.after(before + 1.0) as usize;
    let last = late.after(before + out.len() as f32) as usize;
    if whole != last && out.len() > 1 {
        // The whole samples change on the way: each half on its own.
        let half = out.len() / 2;
        let (first, second) = out.split_at_mut(half);
        listen(line, done, late, level, first);
        listen(line, done + half, late, level, second);
        return;
    }
    // So the places in the line go along with the samples, and a processor can work on several
    // of them at once.
    let near = line[HISTORY + done - whole - 2..].windows(4);
    for ((sound, near), count) in out.iter_mut().zip(near).zip(&COUNT) {
        let fraction = late.after(before + count) - whole as f32;
        *sound = between(near, fraction) * level.after(before + count);
    }
}

/// The sound `fraction` of a sample before the third of four samples: a curve through all four
/// (Lagrange's, of the third degree).
fn between(near: &[f32], fraction: f32) -> f32 {
    let [older, before, here, after] = [near[0], near[1], near[2], near[3]];
    let (up, down, far) = (1.0 + fraction, 1.0 - fraction, 2.0 - fraction);
    let (inner, outer) = (up * down, fraction * far);
    0.5 * (here * inner * far + before * outer * up)
        - (after * outer * down + older * inner * fraction) * (1.0 / 6.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{level_db, Noise};

    #[test]
    fn left_is_left_whichever_way_the_player_looks() {
        // Yaw 0 looks to +z, and then +x is on the left.
        for (yaw, left) in [
            (0.0, [3.0, 0.0, 0.0]),
            (90.0, [0.0, 0.0, 3.0]),
            (180.0, [-3.0, 0.0, 0.0]),
            (-90.0, [0.0, 0.0, -3.0]),
            (270.0 + 720.0, [0.0, 0.0, -3.0]),
        ] {
            let listener = Listener {
                position: [100.0, 64.0, -7.0],
                yaw,
                pitch: 0.0,
            };
            let place = |away: [f64; 3], by: f64| {
                std::array::from_fn(|axis| listener.position[axis] + by * away[axis])
            };
            let seen_left = seen(&listener, place(left, 1.0));
            assert!((seen_left.side + 1.0).abs() < 1e-3, "yaw {yaw}");
            assert!(seen_left.front.abs() < 1e-3, "yaw {yaw}");
            let seen_right = seen(&listener, place(left, -1.0));
            assert!((seen_right.side - 1.0).abs() < 1e-3, "yaw {yaw}");
        }
        let mut listener = Listener::default();
        assert_eq!(seen(&listener, [0.0, 0.0, 5.0]).front, 1.0);
        assert_eq!(seen(&listener, [0.0, 0.0, -5.0]).front, -1.0);
        // Looking up at somebody above.
        listener.pitch = -90.0;
        assert!((seen(&listener, [0.0, 5.0, 0.0]).front - 1.0).abs() < 1e-3);
        // Inside the head, nowhere and nonsense.
        assert_eq!(seen(&listener, [0.0; 3]), Seen::CENTRE);
        assert_eq!(seen(&listener, [f64::NAN, 0.0, 0.0]), Seen::CENTRE);
        assert_eq!(seen(&listener, [f64::INFINITY, 0.0, 0.0]), Seen::CENTRE);
        listener.yaw = f32::NAN;
        assert_eq!(seen(&listener, [1.0, 2.0, 3.0]), Seen::CENTRE);
    }

    /// Noise from one place, as both ears hear it.
    fn heard(seen: Seen) -> (Vec<f32>, [Vec<f32>; 2]) {
        let mut noise = Noise::new(9);
        let mut ears = Ears::new();
        ears.reset(seen);
        let voice: Vec<f32> = (0..RATE).map(|_| noise.sample() * 0.3).collect();
        let mut out = vec![[0.0; 2]; voice.len()];
        for (voice, out) in voice.chunks(480).zip(out.chunks_mut(480)) {
            ears.add(voice, seen, out);
        }
        let ear = |ear: usize| out.iter().map(|sample| sample[ear]).collect();
        (voice, [ear(0), ear(1)])
    }

    /// The delay at which `late` is most like `early`, in samples.
    fn delay(early: &[f32], late: &[f32]) -> usize {
        (0..60)
            .max_by(|a, b| {
                let alike = |delay: usize| -> f32 {
                    early[..RATE - 60]
                        .iter()
                        .zip(&late[delay..])
                        .map(|(a, b)| a * b)
                        .sum()
                };
                alike(*a).total_cmp(&alike(*b))
            })
            .expect("a delay")
    }

    #[test]
    fn a_voice_in_front_stays_as_it_is() {
        let (voice, [left, right]) = heard(Seen::CENTRE);
        assert_eq!(left, right);
        for (at, sample) in voice[..RATE - 2].iter().enumerate() {
            assert!((left[at + 2] - sample).abs() < 1e-4);
        }
    }

    #[test]
    fn the_far_ear_hears_later_and_duller_but_hears() {
        let (voice, [left, right]) = heard(Seen {
            side: 1.0,
            front: 0.0,
        });
        // 0.656 ms are 31.5 samples.
        assert_eq!(delay(&voice, &right), 2);
        let late = delay(&voice, &left) - 2;
        assert!((31..=32).contains(&late), "{late} samples");
        let difference = level_db(&right) - level_db(&left);
        assert!((6.0..18.0).contains(&difference), "{difference} dB");
        // The low half stays: a slow average of ten samples passes only that.
        let low = |sound: &[f32]| -> Vec<f32> {
            let mut state = [0.0f32; 2];
            sound
                .iter()
                .map(|sample| {
                    state[0] += (sample - state[0]) * 0.04;
                    state[1] += (state[0] - state[1]) * 0.04;
                    state[1]
                })
                .collect()
        };
        let difference = level_db(&low(&right)) - level_db(&low(&left));
        assert!((3.0..7.0).contains(&difference), "{difference} dB");
        // The other side is its mirror image.
        let (_, [left_too, right_too]) = heard(Seen {
            side: -1.0,
            front: 0.0,
        });
        assert_eq!(left, right_too);
        assert_eq!(right, left_too);
    }

    #[test]
    fn several_samples_at_once_are_the_same_as_one_by_one() {
        let mut noise = Noise::new(4);
        let line: Vec<f32> = (0..HISTORY + 480).map(|_| noise.sample()).collect();
        let longest = 31.5;
        for round in 0..600 {
            // The head is still, turns slowly, or is somewhere else at once.
            let from = EARLIEST + longest * noise.share();
            let to = match round % 3 {
                0 => from,
                1 => (from + noise.sample()).clamp(EARLIEST, EARLIEST + longest),
                _ => EARLIEST + longest * noise.share(),
            };
            let late = Glide::new(from, to, 480);
            let level = Glide::new(noise.share(), noise.share(), 480);
            let mut together = [0.0; 480];
            for (step, out) in together.chunks_mut(STEP).enumerate() {
                listen(&line, step * STEP, late, level, out);
            }
            for (at, together) in together.iter().enumerate() {
                let mut alone = [0.0];
                listen(&line, at, late, level, &mut alone);
                assert_eq!(alone[0], *together, "sample {at} from {from} to {to}");
                // And it is the sound of about that time.
                let here = HISTORY + at - late.after(at as f32 + 1.0) as usize;
                let loudest = line[here - 2..here + 2]
                    .iter()
                    .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
                assert!(together.abs() <= 1.5 * loudest);
            }
        }
    }

    #[test]
    fn behind_is_only_slightly_duller() {
        let (voice, [left, _]) = heard(Seen {
            side: 0.0,
            front: -1.0,
        });
        let loss = level_db(&voice) - level_db(&left);
        assert!((1.0..4.0).contains(&loss), "{loss} dB");
    }

    #[test]
    fn turning_quickly_does_not_click() {
        let mut ears = Ears::new();
        let mut before = [0.0f32; 2];
        for block in 0..100 {
            let angle = block as f32 * 0.5;
            let voice: Vec<f32> = (0..480)
                .map(|at| {
                    let at = block * 480 + at;
                    (std::f32::consts::TAU * 300.0 * at as f32 / RATE as f32).sin() * 0.5
                })
                .collect();
            let mut out = vec![[0.0; 2]; 480];
            ears.add(
                &voice,
                Seen {
                    side: angle.sin(),
                    front: angle.cos(),
                },
                &mut out,
            );
            for sample in out {
                for ear in 0..2 {
                    // The tone alone moves 0.02 a sample, 0.027 where it is loudest.
                    let step = (sample[ear] - before[ear]).abs();
                    assert!(step < 0.035, "{step}");
                }
                before = sample;
            }
        }
    }
}
