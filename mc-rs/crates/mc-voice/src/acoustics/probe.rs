//! The room around a head, felt out with rays.
//!
//! Rays leave the head in evenly spread directions and are thrown back by every surface, in a new
//! direction each time, as rough walls do. They tell the three things a statistical echo needs:
//! how far it is from wall to wall on average, how much the walls swallow, and how much of the
//! sound finds its way out. C. F. Eyring's formula ("Reverberation time in 'dead' rooms", 1930)
//! makes the reverberation time of them. An opening is a surface that swallows everything.
//!
//! Air swallows a little of the high sound (ISO 9613-2, table 2, 20 degrees and 70 % humidity),
//! and so do the people in the room, which matters most where there is little else that does. And
//! no wall is as smooth as a sample in a laboratory: in every real room high sound dies away
//! sooner than the sound in the middle, also where the tables say otherwise.

use super::grid::{dice, direction, even, length, minus, plus, unit, Point, World};
use super::{Blocks, Room};

/// Times that a ray is thrown back, how long it can get from one wall to the next, and all in
/// all, in blocks.
const BOUNCES: u32 = 8;
const FARTHEST: f64 = 48.0;
const LONGEST: f64 = 64.0;
/// Whoever moves farther than this from one step to the next is somewhere else, in blocks.
const JUMP: f64 = 4.0;
/// How much of the way to the new room everything goes at a step.
const GLIDE: f32 = 0.35;

/// Eyring: seconds for each block of the mean way, for 60 dB (0.161 / 4).
const EYRING: f32 = 0.0403;
/// What air swallows, for each block.
const AIR: [f32; 3] = [0.000_16, 0.000_9, 0.003_7];
/// What two people swallow, in square blocks of open window (adults, from the first table in
/// [`super::material`]).
const PEOPLE: [f32; 3] = [0.60, 0.88, 1.00];
/// What edges, joints and everything that is no block swallow, as a share of the surface: an
/// estimate.
const JOINTS: [f32; 3] = [0.0, 0.01, 0.03];
/// The surface of a room that is as wide, long and high as each other, for a mean way of one
/// block from wall to wall.
const SURFACE: f32 = 13.5;
/// No room in the game echoes longer than this, in seconds, and none shorter: an ear takes what
/// comes within some 50 ms for one sound.
const DECAY: std::ops::RangeInclusive<f32> = 0.08..=6.0;
/// The share of openings at which nothing is left of an echo.
const OPEN: f32 = 0.5;
/// Where the nearest wall is said to be when there is none.
const NO_WALL: f32 = 14.0;

/// What one ray found.
#[derive(Debug, Clone, Copy, Default)]
struct Ray {
    /// The way from wall to wall, summed up, and how many of them there were. The way from the
    /// head to the first wall is none of them: it says more about the head than about the room.
    way: f32,
    ways: f32,
    /// How many times it was thrown back.
    hits: f32,
    /// It got out.
    escaped: f32,
    /// What the walls swallowed, summed up for each band.
    swallowed: [f32; 3],
    /// The way to the first wall, for rays that do not go down: the floor is always near.
    first: Option<f32>,
    looks_down: bool,
}

impl Ray {
    fn cast<B: Blocks + ?Sized>(
        world: &World<'_, B>,
        from: Point,
        which: usize,
        count: usize,
    ) -> Ray {
        let mut at = from;
        let mut toward = even(which, count);
        let mut ray = Ray {
            looks_down: toward[1] < -0.4,
            ..Ray::default()
        };
        let mut left = LONGEST;
        for bounce in 0..BOUNCES {
            let Some(hit) = world.cast(at, toward, left.min(FARTHEST)) else {
                // Out, unless it only was too long already.
                if left >= FARTHEST {
                    ray.escaped = 1.0;
                }
                break;
            };
            left -= hit.distance;
            ray.hits += 1.0;
            for (sum, part) in ray.swallowed.iter_mut().zip(hit.material.absorption) {
                *sum += part;
            }
            if bounce > 0 {
                ray.way += hit.distance as f32;
                ray.ways += 1.0;
            } else if !ray.looks_down {
                ray.first = Some(hit.distance as f32);
            }
            // Lambert's law: a direction on a ball that touches the surface.
            let [a, b] = dice(which as u32 * BOUNCES + bounce);
            at = plus(plus(at, toward, hit.distance), hit.normal, 1e-3);
            toward = unit(plus(hit.normal, direction([a, b]), 0.999));
        }
        ray
    }
}

/// The room around a head that may walk.
#[derive(Debug, Clone)]
pub(super) struct Probe {
    rays: Vec<Ray>,
    /// The next one to be cast again.
    next: usize,
    at: Option<Point>,
    room: Room,
}

impl Probe {
    /// With so many rays.
    pub(super) fn new(rays: usize) -> Probe {
        Probe {
            rays: vec![Ray::default(); rays.max(1)],
            next: 0,
            at: None,
            room: Room::OPEN,
        }
    }

    pub(super) fn room(&self) -> Room {
        self.room
    }

    /// One step: casts some of the rays again from where the head is now, all of them if it has
    /// just come there.
    pub(super) fn step<B: Blocks + ?Sized>(
        &mut self,
        world: &World<'_, B>,
        head: Point,
        rays: usize,
    ) {
        let is_new = self
            .at
            .is_none_or(|before| length(minus(head, before)) > JUMP);
        self.at = Some(head);
        let count = self.rays.len();
        for _ in 0..if is_new { count } else { rays.min(count) } {
            // Neighbours in time are not neighbours in space: 5 has no factor in common with the
            // usual numbers of rays.
            let which = self.next * 5 % count;
            self.rays[which] = Ray::cast(world, head, which, count);
            self.next = (self.next + 1) % count;
        }
        let goal = room(&self.rays);
        self.room = if is_new {
            goal
        } else {
            between(&self.room, &goal, GLIDE)
        };
    }
}

/// The room that the rays found.
fn room(rays: &[Ray]) -> Room {
    let sum = |part: fn(&Ray) -> f32| rays.iter().map(part).sum::<f32>();
    let (way, ways) = (sum(|ray| ray.way), sum(|ray| ray.ways));
    let (hits, escaped) = (sum(|ray| ray.hits), sum(|ray| ray.escaped));
    if ways == 0.0 {
        return Room::OPEN;
    }
    let size = (way / ways).max(0.5);
    let surface = SURFACE * size * size;
    let decay = std::array::from_fn(|band| {
        let swallowed: f32 = rays.iter().map(|ray| ray.swallowed[band]).sum();
        let absorption =
            (swallowed + escaped) / (hits + escaped) + JOINTS[band] + PEOPLE[band] / surface;
        let lost = -(1.0 - absorption.min(0.99)).ln() + AIR[band] * size;
        (EYRING * size / lost).clamp(*DECAY.start(), *DECAY.end())
    });
    let open = escaped / (hits + escaped);

    // A quarter of the walls is nearer than this: one wall alone is no room.
    let mut first: Vec<f32> = rays
        .iter()
        .filter(|ray| !ray.looks_down)
        .map(|ray| ray.first.unwrap_or(NO_WALL))
        .collect();
    first.sort_unstable_by(f32::total_cmp);
    let nearest = first.get(first.len() / 4).copied().unwrap_or(NO_WALL);
    Room {
        decay,
        size,
        nearest: nearest.min(NO_WALL),
        strength: (1.0 - open / OPEN).max(0.0).powi(2),
    }
}

/// A room between two others: 0 = the first, 1 = the second.
pub(super) fn between(from: &Room, to: &Room, share: f32) -> Room {
    let line = |from: f32, to: f32| from + (to - from) * share;
    // A second more is much for a short echo and little for a long one.
    let curve = |from: f32, to: f32| line(from.max(1e-3).ln(), to.max(1e-3).ln()).exp();
    Room {
        decay: std::array::from_fn(|band| curve(from.decay[band], to.decay[band])),
        size: curve(from.size, to.size),
        nearest: curve(from.nearest, to.nearest),
        strength: line(from.strength, to.strength),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::cell::Cell;

    /// A box of air inside of walls of one kind of block, its floor at 64: `inner` blocks wide,
    /// high and long, with open sky or open ground around it.
    pub(crate) fn room_of(state: u16, inner: [i32; 3]) -> impl Fn(i32, i32, i32) -> u16 {
        move |x, y, z| {
            let at = [x, y.saturating_sub(64), z];
            let is_in = (0..3).all(|axis| (0..inner[axis]).contains(&at[axis]));
            let is_wall = (0..3).all(|axis| (-1..=inner[axis]).contains(&at[axis]));
            if is_in {
                0
            } else if is_wall {
                state
            } else if y < 64 {
                2 << 4
            } else {
                0
            }
        }
    }

    pub(crate) fn felt(blocks: &impl Blocks, head: Point) -> Room {
        let mut probe = Probe::new(48);
        probe.step(&World::new(blocks), head, 12);
        probe.room()
    }

    #[test]
    fn rooms_are_as_long_as_their_walls_make_them() {
        let head = [2.5, 65.6, 2.5];
        let small = [5, 3, 5];
        let stone = felt(&room_of(1 << 4, small), head);
        let wood = felt(&room_of(5 << 4, small), head);
        let wool = felt(&room_of(35 << 4, small), head);
        // The mean way in a box is 4 volumes over its surface: 300 / 110.
        for room in [&stone, &wood, &wool] {
            assert!((room.size / 2.73 - 1.0).abs() < 0.15, "{room:?}");
            assert_eq!(room.strength, 1.0);
            assert!((1.5..3.5).contains(&room.nearest), "{room:?}");
        }
        // Eyring by hand for stone, at the middle: 0.0403 * 2.73 seconds, divided by what is lost
        // on each way, 0.055 (of 0.035 + 0.01 + 0.88 / 101) and 0.0025 in the air.
        assert!((stone.decay[1] / 1.91 - 1.0).abs() < 0.12, "{stone:?}");
        assert!(stone.decay[1] > 3.0 * wood.decay[1], "{stone:?} {wood:?}");
        assert!(wood.decay[1] > 3.0 * wool.decay[1], "{wood:?} {wool:?}");
        // Stone and air swallow more high sound than low.
        assert!(stone.decay[0] > stone.decay[1] && stone.decay[1] > stone.decay[2]);
        let hall = felt(&room_of(1 << 4, [30, 14, 40]), [12.5, 65.6, 11.5]);
        assert!(hall.size > 3.0 * stone.size, "{hall:?}");
        assert!(hall.nearest > 2.0 * stone.nearest, "{hall:?}");
    }

    #[test]
    fn there_is_no_echo_in_a_field() {
        let field = |_: i32, y: i32, _: i32| if y < 64 { 2 << 4 } else { 0 };
        let room = felt(&field, [0.5, 65.6, 0.5]);
        assert_eq!(room.strength, 0.0, "{room:?}");
        let nowhere = |_: i32, _: i32, _: i32| 0;
        assert_eq!(felt(&nowhere, [0.5, 200.0, 0.5]), Room::OPEN);
        // A roof on posts gives only a little.
        let roof = |x: i32, y: i32, z: i32| match y {
            ..=63 => 1 << 4,
            67 if x.abs() < 5 && z.abs() < 5 => 5 << 4,
            _ => 0,
        };
        let room = felt(&roof, [0.5, 65.6, 0.5]);
        assert!(room.strength > 0.0 && room.strength < 0.45, "{room:?}");
    }

    #[test]
    fn a_missing_wall_lets_the_echo_out() {
        let whole = room_of(1 << 4, [7, 4, 7]);
        let open = |x: i32, y: i32, z: i32| if x == 7 && y >= 64 { 0 } else { whole(x, y, z) };
        let head = [3.5, 65.6, 3.5];
        let (whole, open) = (felt(&whole, head), felt(&open, head));
        for band in 0..3 {
            assert!(
                open.decay[band] < 0.5 * whole.decay[band],
                "{whole:?} {open:?}"
            );
        }
        assert!(open.strength < 0.85 && open.strength > 0.3, "{open:?}");
    }

    #[test]
    fn a_wall_that_closes_is_noticed_within_a_third_of_a_second() {
        let is_open = Cell::new(true);
        let whole = room_of(1 << 4, [7, 4, 7]);
        let blocks = |x: i32, y: i32, z: i32| {
            if is_open.get() && x == 7 && y >= 64 {
                0
            } else {
                whole(x, y, z)
            }
        };
        let world = World::new(&blocks);
        let head = [3.5, 65.6, 3.5];
        let mut probe = Probe::new(48);
        for _ in 0..10 {
            probe.step(&world, head, 12);
        }
        let open = probe.room().decay[1];
        is_open.set(false);
        for _ in 0..7 {
            probe.step(&world, head, 12);
        }
        let closed = felt(&blocks, head).decay[1];
        let now = probe.room().decay[1];
        assert!(now > (open * closed).sqrt() * 1.3, "{open} {now} {closed}");
        // A teleport is noticed at once.
        probe.step(&world, [103.5, 200.0, 3.5], 12);
        assert_eq!(probe.room(), Room::OPEN);
    }

    #[test]
    fn standing_still_changes_nothing_and_walking_little() {
        let blocks = room_of(1 << 4, [9, 4, 9]);
        let world = World::new(&blocks);
        let mut probe = Probe::new(48);
        let mut before: Option<Room> = None;
        for step in 0..60 {
            let walked = 0.22 * f64::from(step.min(30));
            probe.step(&world, [1.0 + walked, 65.6, 4.0], 12);
            let room = probe.room();
            if let Some(before) = before {
                for band in 0..3 {
                    let change = room.decay[band] / before.decay[band];
                    assert!((0.85..1.18).contains(&change), "step {step}: {change}");
                }
                if step > 50 {
                    let change = room.decay[1] / before.decay[1];
                    assert!((change - 1.0).abs() < 0.01, "step {step}: {change}");
                }
            }
            before = Some(room);
        }
    }
}
