//! What the walls between two heads let through, and the way around them.
//!
//! Sound reaches a listener straight through what is in the way, or around it. The straight line
//! pays for every wall it crosses. The way around, through a door or past a corner, pays for its
//! detour: high sound bends worse than low sound (the formula has the shape of Z. Maekawa's for
//! screens, "Noise reduction by screens", 1968; its size is chosen for a game). In each band the
//! better way counts. Nothing jumps when somebody steps behind a corner, because a small detour
//! costs next to nothing.
//!
//! The way around is searched a little at every step and remembered, so an open door is found
//! within some steps and stays found while everybody walks.

use super::grid::{chance, direction, inside, length, minus, plus, unit, Line, Point, World};
use super::material::{Filling, Look};
use super::{Blocks, BAND_HZ};

/// However thick the walls are, they take away at most about so much, in dB: a voice within range
/// can always be made out.
const MOST: [f32; 3] = [20.0, 30.0, 45.0];
/// What the bars of a fence or a cage take away, in dB.
const BARS: [f32; 3] = [0.2, 0.4, 0.8];
/// What sound loses when it goes into water or out of it, in dB.
const WATER_SURFACE: [f32; 3] = [3.0, 7.0, 12.0];
/// Blocks that are so close to each other count as one wall, in blocks.
const TOUCHING: f64 = 0.2;
/// A wall that is thinner than this has less of a surface, in blocks.
const THIN: f64 = 0.15;
/// Something has to be deeper than this in a block to be inside of it, in blocks: a way around
/// can bend right at the front of a wall, which is still in the way then.
const SKIN: f64 = 1e-6;
/// The price of a detour, in dB for each tenfold of its length.
const DETOUR: f32 = 4.5;
/// Metres per second.
const SOUND: f32 = 343.0;
/// If the straight line takes away less than this, in dB, there is no need for a way around.
const WORTH: f32 = 0.5;
/// How bad a way around is that nobody has found, in dB.
const UNKNOWN: f32 = 80.0;
/// Ways around that are remembered.
const KEPT: usize = 2;
/// New ways that are tried at each step, and at the first one.
const TRIES: u32 = 5;
const FIRST_TRIES: u32 = 30;
/// Cells of the wall that are looked at for holes at each step, how many holes are tried, and
/// how far from the straight line they can be, in blocks.
const LOOKED_AT: usize = 24;
const HOLES: usize = 2;
const HOLES_WITHIN: i32 = 9;
/// How much of the way to the new loudness everything goes at a step: most of it in 200 ms.
const GLIDE: f32 = 0.35;

fn add(to: &mut [f32; 3], loss: [f32; 3], times: f32) {
    for (to, loss) in to.iter_mut().zip(loss) {
        *to += loss * times;
    }
}

/// How bad a loss is, in one number.
fn badness(loss: &[f32; 3]) -> f32 {
    0.25 * loss[0] + 0.5 * loss[1] + 0.25 * loss[2]
}

/// What is on a straight line.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Passage {
    /// What it takes away, in dB.
    loss: [f32; 3],
    /// Where the line first meets something: the distance from its start, and the axis of the
    /// side it goes in through.
    obstacle: Option<(f64, usize)>,
}

/// The wall that a line is in.
#[derive(Debug, Clone, Copy)]
struct Wall {
    surface: [f32; 3],
    /// What its depth has cost, and how thick it is.
    depth: [f32; 3],
    thick: f64,
    /// Where the line was in it last.
    end: f64,
}

/// Adds up what a line goes through.
struct Toll {
    passage: Passage,
    wall: Option<Wall>,
}

impl Toll {
    /// The line goes through a part of a block.
    fn block(&mut self, look: &Look, enter: f64, leave: f64, thick: f64, side: usize) {
        if self.wall.is_some_and(|wall| enter - wall.end > TOUCHING) {
            self.leave();
        }
        let material = look.material();
        let wall = self.wall.get_or_insert(Wall {
            surface: [0.0; 3],
            depth: [0.0; 3],
            thick: 0.0,
            end: enter,
        });
        for (ours, new) in wall.surface.iter_mut().zip(material.surface) {
            *ours = ours.max(new);
        }
        add(&mut wall.depth, material.depth, thick as f32);
        wall.thick += thick;
        wall.end = leave;
        self.passage.obstacle.get_or_insert((enter, side));
    }

    /// The line has left the wall it was in.
    fn leave(&mut self) {
        if let Some(wall) = self.wall.take() {
            let whole = (wall.thick / THIN).min(1.0) as f32;
            add(&mut self.passage.loss, wall.surface, whole);
            add(&mut self.passage.loss, wall.depth, 1.0);
        }
    }
}

/// Goes from one point to another through everything.
fn pass<B: Blocks + ?Sized>(world: &World<'_, B>, from: Point, to: Point) -> Passage {
    let way = minus(to, from);
    let (distance, direction) = (length(way), unit(way));
    let mut toll = Toll {
        passage: Passage {
            loss: [0.0; 3],
            obstacle: None,
        },
        wall: None,
    };
    let mut wet = world.is_wet(from);
    for piece in Line::new(from, direction, distance) {
        let look = world.look(piece.cell);
        // How far the line is in water in this cell. Water is no wall, because heads can be in
        // it: only its surface keeps sound out.
        let mut deep = 0.0;
        match look.filling {
            Filling::Nothing | Filling::Door => {}
            Filling::Bars => add(&mut toll.passage.loss, BARS, 1.0),
            Filling::Plate(thick) => {
                // No head can be inside of it.
                if let Some(side) = piece.side.filter(|_| piece.to < distance) {
                    let thick = f64::from(thick) / 16.0;
                    toll.block(&look, piece.from, piece.to, thick, side);
                }
            }
            Filling::Cube | Filling::Boxes => {
                let mut parts = [None; 2];
                for (part, only) in parts.iter_mut().zip(look.boxes()) {
                    // A block that one of the heads is in is not in the way.
                    *part = inside(from, direction, piece.cell, only)
                        .filter(|(enter, leave, _)| *enter > -SKIN && *leave < distance + SKIN);
                }
                if let [Some(one), Some(two)] = parts {
                    if two.0 < one.0 {
                        parts.swap(0, 1);
                    }
                }
                for (enter, leave, side) in parts.into_iter().flatten() {
                    toll.block(&look, enter, leave, leave - enter, side);
                }
            }
            Filling::Liquid => {
                for only in look.boxes() {
                    if let Some((enter, leave, _)) = inside(from, direction, piece.cell, only) {
                        deep += (leave.min(distance) - enter.max(0.0)).max(0.0);
                    }
                }
                add(&mut toll.passage.loss, look.material().depth, deep as f32);
            }
        }
        if (deep > 0.0) != wet && piece.to - piece.from > 1e-6 {
            wet = !wet;
            add(&mut toll.passage.loss, WATER_SURFACE, 1.0);
            let side = piece.side.unwrap_or(1);
            toll.passage.obstacle.get_or_insert((piece.from, side));
        }
    }
    toll.leave();
    toll.passage
}

/// What a detour of so many blocks takes away, in dB.
fn detour(blocks: f64) -> [f32; 3] {
    let blocks = blocks.max(0.0) as f32;
    BAND_HZ.map(|hz| DETOUR * (1.0 + 12.0 * blocks * hz / SOUND).log10())
}

/// A way around, by the points where it bends.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Bends {
    points: [Point; 2],
    count: usize,
}

impl Bends {
    fn one(at: Point) -> Bends {
        Bends {
            points: [at; 2],
            count: 1,
        }
    }

    fn two(points: [Point; 2]) -> Bends {
        Bends { points, count: 2 }
    }

    /// What this way takes away, in dB. It is not worked out to the end if it is worse than
    /// `most`.
    fn loss<B: Blocks + ?Sized>(
        &self,
        world: &World<'_, B>,
        from: Point,
        to: Point,
        most: f32,
    ) -> [f32; 3] {
        let stops = || self.points[..self.count.min(2)].iter().copied().chain([to]);
        let mut whole = 0.0;
        let mut at = from;
        for stop in stops() {
            whole += length(minus(stop, at));
            at = stop;
        }
        let mut loss = detour(whole - length(minus(to, from)));
        at = from;
        for stop in stops() {
            if badness(&loss) >= most {
                break;
            }
            add(&mut loss, pass(world, at, stop).loss, 1.0);
            at = stop;
        }
        loss
    }
}

/// A way around, how bad it is, and what it takes away in dB.
type Known = (f32, Bends, [f32; 3]);

/// The best ways around that were met, the best first.
struct Best {
    from: Point,
    to: Point,
    ways: [Option<Known>; KEPT],
}

impl Best {
    fn meet<B: Blocks + ?Sized>(&mut self, world: &World<'_, B>, bends: Bends) {
        // Sound does not turn round inside of a block. A way may start and end in one, because a
        // head can be in it, but what is around a bend counts in full.
        if !bends.points.iter().all(|at| world.is_open(*at)) {
            return;
        }
        let most = self.ways[KEPT - 1].map_or(UNKNOWN, |(bad, ..)| bad);
        let loss = bends.loss(world, self.from, self.to, most);
        let bad = badness(&loss);
        if bad < most {
            self.ways[KEPT - 1] = Some((bad, bends, loss));
            if self.ways[0].is_none_or(|(first, ..)| bad < first) {
                self.ways.swap(0, KEPT - 1);
            }
        }
    }
}

/// What is known about the way from one head to another.
#[derive(Debug, Clone, Default)]
pub(super) struct Way {
    /// The best ways around, the best first.
    around: [Option<Bends>; KEPT],
    /// The last straight line with nothing in the way.
    free: Option<(Point, Point)>,
    /// Counts what was tried, so that every step tries something else.
    tried: u32,
    /// The wall that is searched for holes: the cell in which the straight line meets it, the
    /// axis it stands across, and how many of its cells were looked at.
    wall: Option<([i32; 3], usize)>,
    searched: usize,
    /// What gets lost now, in dB: gliding.
    loss: Option<[f32; 3]>,
}

impl Way {
    /// The gain of each band.
    pub(super) fn gain(&self) -> [f32; 3] {
        self.loss
            .map_or([1.0; 3], |loss| loss.map(|db| 10f32.powf(-db / 20.0)))
    }

    /// One step: how it is now, from the speaker to the listener. Places that are no numbers
    /// change nothing.
    pub(super) fn step<B: Blocks + ?Sized>(
        &mut self,
        world: &World<'_, B>,
        from: Point,
        to: Point,
    ) {
        if !from.iter().chain(&to).all(|value| value.abs() < 1e9) {
            return;
        }
        let goal = self.goal(world, from, to);
        self.loss = Some(match self.loss {
            None => goal,
            Some(now) => std::array::from_fn(|band| now[band] + (goal[band] - now[band]) * GLIDE),
        });
    }

    fn goal<B: Blocks + ?Sized>(
        &mut self,
        world: &World<'_, B>,
        from: Point,
        to: Point,
    ) -> [f32; 3] {
        let straight = pass(world, from, to);
        let through: [f32; 3] = std::array::from_fn(|band| {
            MOST[band] * (1.0 - (-straight.loss[band] / MOST[band]).exp())
        });
        let obstacle = match straight.obstacle {
            Some(obstacle) if badness(&straight.loss) > WORTH => obstacle,
            _ => {
                self.free = Some((from, to));
                return through;
            }
        };
        let around = self.around(world, from, to, obstacle);
        std::array::from_fn(|band| through[band].min(around[band]))
    }

    /// What the best way around takes away, in dB.
    fn around<B: Blocks + ?Sized>(
        &mut self,
        world: &World<'_, B>,
        from: Point,
        to: Point,
        obstacle: (f64, usize),
    ) -> [f32; 3] {
        let mut best = Best {
            from,
            to,
            ways: [None; KEPT],
        };
        // The ways that were known, as they are now.
        for bends in self.around.into_iter().flatten() {
            best.meet(world, bends);
        }
        // The last free line went past the corner that is in the way now.
        if let Some((was_from, was_to)) = self.free.take() {
            let share = obstacle.0 / length(minus(to, from)).max(1e-3);
            for nudge in [-0.05, 0.0, 0.05] {
                let share = (share + nudge).clamp(0.0, 1.0);
                let at = plus(was_from, minus(was_to, was_from), share);
                best.meet(world, Bends::one(at));
            }
        }
        self.holes(&mut best, world, obstacle);
        let tries = if self.tried == 0 { FIRST_TRIES } else { TRIES };
        for _ in 0..tries {
            self.tried = self.tried.wrapping_add(1);
            let bends = self.idea(&best, world);
            best.meet(world, bends);
        }
        self.around = best.ways.map(|known| known.map(|(_, bends, _)| bends));
        best.ways[0].map_or([UNKNOWN; 3], |(_, _, loss)| loss)
    }

    /// Another way that could be good.
    fn idea<B: Blocks + ?Sized>(&self, best: &Best, world: &World<'_, B>) -> Bends {
        let number = self.tried.wrapping_mul(2);
        let known = best.ways[(self.tried / 5) as usize % KEPT];
        if let (0..=2, Some((_, mut bends, _))) = (self.tried % 5, known) {
            // A known way, pulled a little here or there.
            let reach = [1.0, 0.4, 0.15][(self.tried % 5) as usize];
            for (which, point) in (0..).zip(&mut bends.points) {
                let pull = chance(number.wrapping_add(which));
                *point = plus(*point, pull.map(|value| 2.0 * value - 1.0), reach);
            }
            return bends;
        }
        // Over points in sight of the one and of the other.
        let one = sight(world, best.from, number);
        if self.tried.is_multiple_of(3) {
            Bends::one(one)
        } else {
            Bends::two([one, sight(world, best.to, number.wrapping_add(1))])
        }
    }

    /// Tries the holes in the wall that is in the way, those near the straight line first.
    fn holes<B: Blocks + ?Sized>(
        &mut self,
        best: &mut Best,
        world: &World<'_, B>,
        (distance, side): (f64, usize),
    ) {
        let along = unit(minus(best.to, best.from));
        let front = plus(best.from, along, distance);
        // The cell behind the front of the wall.
        let cell = plus(front, along, 0.01).map(|value| value.floor() as i32);
        let is_same = |wall: ([i32; 3], usize)| {
            wall.1 == side
                && wall.0[side] == cell[side]
                && (0..3).all(|axis| wall.0[axis].abs_diff(cell[axis]) <= 1)
        };
        if !self.wall.is_some_and(is_same) {
            self.wall = Some((cell, side));
            self.searched = 0;
        }
        let (wide, high) = [(2, 1), (0, 2), (0, 1)][side.min(2)];
        let mut found = 0;
        for _ in 0..LOOKED_AT {
            let Some([a, b]) = ring(self.searched) else {
                // All of it was looked at. By now somebody may have opened a door.
                self.searched = 0;
                break;
            };
            self.searched += 1;
            let mut at = cell;
            at[wide] = at[wide].wrapping_add(a);
            at[high] = at[high].wrapping_add(b);
            // A closed door is no hole, but better than most walls.
            if world.look(at).filling == Filling::Cube {
                continue;
            }
            // From before the hole to behind it, if the wall is one block thick.
            let mut before = at.map(|value| f64::from(value) + 0.5);
            let mut behind = before;
            before[side] = front[side] - 0.2 * along[side].signum();
            behind[side] = front[side] + 1.2 * along[side].signum();
            best.meet(world, Bends::two([before, behind]));
            found += 1;
            if found == HOLES {
                break;
            }
        }
    }
}

/// A point that can be seen from another one, number `which` of many.
fn sight<B: Blocks + ?Sized>(world: &World<'_, B>, from: Point, which: u32) -> Point {
    let [a, b, far] = chance(which);
    // Mostly level: openings are where heads are.
    let mut toward = direction([a, b]);
    toward[1] *= 0.4;
    let toward = unit(toward);
    let free = world
        .cast(from, toward, 12.0)
        .map_or(12.0, |hit| (hit.distance - 0.1).max(0.0));
    plus(from, toward, free * far.sqrt())
}

/// The cells of a wall around a point, in growing squares: number `which` of them.
fn ring(which: usize) -> Option<[i32; 2]> {
    let mut before = 1;
    if which < before {
        return Some([0, 0]);
    }
    for size in 1..=HOLES_WITHIN {
        let around = 8 * size as usize;
        if which < before + around {
            let at = (which - before) as i32;
            let (side, along) = (at / (2 * size), at % (2 * size) - size);
            return Some(match side {
                0 => [along, -size],
                1 => [size, along],
                2 => [-along, size],
                _ => [-size, -along],
            });
        }
        before += around;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::collections::HashSet;

    /// The loss in dB after some steps, with the heads 1.6 blocks over the ground (at 64).
    fn after(steps: usize, blocks: &impl Blocks, from: Point, to: Point) -> [f32; 3] {
        let world = World::new(blocks);
        let mut way = Way::default();
        for _ in 0..steps {
            way.step(&world, from, to);
        }
        way.gain().map(|gain| -20.0 * gain.log10())
    }

    /// Ground, and an endless wall across x, `thick` blocks from x = 5 on.
    fn wall(state: u16, thick: i32) -> impl Fn(i32, i32, i32) -> u16 {
        move |x, y, _z| match (x, y) {
            (_, ..=63) => 1 << 4,
            (5.., _) if x < 5 + thick => state,
            _ => 0,
        }
    }

    const HERE: Point = [2.5, 65.6, 0.5];

    fn there(thick: i32) -> Point {
        [7.5 + f64::from(thick), 65.6, 0.5]
    }

    #[test]
    fn nothing_in_the_way_takes_nothing_away() {
        assert_eq!(after(3, &wall(0, 1), HERE, there(1)), [0.0; 3]);
        // A torch, tall grass, a sign and an open gate don't matter either.
        for state in [50 << 4, 31 << 4, 63 << 4, 107 << 4 | 4] {
            assert_eq!(after(3, &wall(state, 1), HERE, there(1)), [0.0; 3]);
        }
        // Not even to talk to somebody at the same place.
        assert_eq!(after(3, &wall(0, 1), HERE, HERE), [0.0; 3]);
    }

    #[test]
    fn thicker_and_heavier_walls_keep_more() {
        let of = |id: u16, thick| after(40, &wall(id << 4, thick), HERE, there(thick));
        for id in [1, 5, 20, 35, 3, 42] {
            let mut before = [0.0; 3];
            for thick in 1..=4 {
                let loss = of(id, thick);
                for band in 0..3 {
                    assert!(loss[band] > before[band] + 0.3, "{id} x {thick}: {loss:?}");
                    // Never silent.
                    assert!(loss[band] < MOST[band]);
                }
                assert!(loss[0] < loss[1] && loss[1] < loss[2], "{loss:?}");
                before = loss;
            }
        }
        let [stone, wood, glass, iron] = [1, 5, 20, 42].map(|id| of(id, 1)[1]);
        assert!(iron > stone && stone > wood && wood > glass * 0.95);
        // A pane keeps less than a block, a fence and leaves next to nothing.
        assert!(of(102, 1)[1] < glass);
        assert!(of(85, 1)[1] < 0.5);
        assert!(of(18, 1)[1] < 3.0);
    }

    /// A wall of stone across x = 5 with a door at z = 4.
    fn with_a_door(door: impl Fn(i32) -> u16) -> impl Fn(i32, i32, i32) -> u16 {
        move |x, y, z| match (x, y, z) {
            (_, ..=63, _) => 1 << 4,
            (5, 64..=65, 4) => door(y),
            (5, _, _) => 1 << 4,
            _ => 0,
        }
    }

    #[test]
    fn an_open_door_sounds_different_from_a_closed_one_and_that_from_a_wall() {
        // It faces east, so its plate is across x.
        let door = |lower: u16| move |y: i32| 64 << 4 | if y == 64 { lower } else { 8 };
        let to = [8.5, 65.6, 0.5];
        let solid = after(60, &wall(1 << 4, 1), HERE, to);
        let closed = after(60, &with_a_door(door(0)), HERE, to);
        let open = after(60, &with_a_door(door(4)), HERE, to);
        let hole = after(60, &with_a_door(|_| 0), HERE, to);
        // A thin door of wood four blocks aside lets a little more through than stone.
        assert!(solid[2] - closed[2] > 1.0, "{solid:?} {closed:?}");
        assert!(closed[1] - open[1] > 3.0, "{closed:?} {open:?}");
        assert!(solid[2] - open[2] > 8.0, "{solid:?} {open:?}");
        assert!((open[1] - hole[1]).abs() < 1.0, "{open:?} {hole:?}");
        // Right in front of the door there is nothing but the door.
        let (one, other) = ([3.5, 65.6, 4.5], [7.5, 65.6, 4.5]);
        let front = after(9, &with_a_door(door(0)), one, other);
        assert!((3.0..7.0).contains(&front[1]), "{front:?}");
        assert_eq!(after(9, &with_a_door(door(4)), one, other), [0.0; 3]);
    }

    #[test]
    fn a_door_is_found_in_half_a_second() {
        let looked = Cell::new(0);
        let door = with_a_door(|_| 0);
        let blocks = |x: i32, y: i32, z: i32| {
            looked.set(looked.get() + 1);
            door(x, y, z)
        };
        let to = [8.5, 65.6, 0.5];
        let known = after(100, &door, HERE, to);
        let soon = after(10, &blocks, HERE, to);
        assert!((soon[1] - known[1]).abs() < 1.5, "{soon:?} {known:?}");
        // And without looking at too many blocks.
        assert!(looked.get() < 10_000, "{}", looked.get());
    }

    /// They stand still, so the free line of a moment ago meets the wall right at its front. That
    /// is no way around, whoever of them speaks.
    #[test]
    fn a_wall_that_goes_up_between_two_heads_is_heard() {
        let ground = |_: i32, y: i32, _: i32| u16::from(y < 64) << 4;
        // Of stone, and of stairs.
        for (state, at) in [
            (1 << 4, 5),
            (1 << 4, -123_457),
            (67 << 4, -7),
            (67 << 4, 1000),
        ] {
            let wall = |x: i32, y: i32, _: i32| match (x, y) {
                (_, ..=63) => 1 << 4,
                _ if x == at => state,
                _ => 0,
            };
            for aside in [0.0, 0.3, -2.9] {
                let one = [f64::from(at) - 2.5, 65.6, 0.5];
                let other = [f64::from(at) + 3.2, 65.6, 0.5 + aside];
                for (from, to) in [(one, other), (other, one)] {
                    let mut way = Way::default();
                    for _ in 0..3 {
                        way.step(&World::new(&ground), from, to);
                    }
                    assert_eq!(way.gain(), [1.0; 3]);
                    for _ in 0..40 {
                        way.step(&World::new(&wall), from, to);
                    }
                    let ever = after(40, &wall, from, to);
                    for (gain, ever) in way.gain().into_iter().zip(ever) {
                        let loss = -20.0 * gain.log10();
                        assert!((loss - ever).abs() < 0.1, "{from:?}: {loss} {ever}");
                        assert!(loss > 5.0, "{from:?}: {loss}");
                    }
                }
            }
        }
    }

    #[test]
    fn walking_past_a_corner_does_not_jump() {
        // A wall that ends at z = 0. The speaker walks along behind it.
        let blocks = |x: i32, y: i32, z: i32| match (x, y, z) {
            (_, ..=63, _) => 1 << 4,
            (5, 64..=70, ..=0) => 1 << 4,
            _ => 0,
        };
        let world = World::new(&blocks);
        let mut way = Way::default();
        let listener = [2.5, 65.6, 2.5];
        let mut losses: Vec<[f32; 3]> = Vec::new();
        for step in 0..80 {
            // Sprinting: 5.6 blocks a second.
            let speaker = [8.5, 65.6, 8.0 - 0.28 * f64::from(step)];
            way.step(&world, speaker, listener);
            let loss = way.gain().map(|gain| -20.0 * gain.log10());
            if let Some(before) = losses.last() {
                for band in 0..3 {
                    let jump = (loss[band] - before[band]).abs();
                    assert!(jump < 2.0, "step {step}, band {band}: {jump} dB");
                }
            }
            losses.push(loss);
        }
        // Free at first, and behind the wall at last, but less so than through it.
        assert_eq!(losses[0], [0.0; 3]);
        let last = losses[79];
        assert!(last[1] > 3.0 && last[1] < 12.0, "{last:?}");
        assert!(last[0] < last[1] && last[1] < last[2], "{last:?}");
    }

    #[test]
    fn water_keeps_sound_in_and_out() {
        // A pool, its surface at 64.
        let blocks = |_x: i32, y: i32, _z: i32| match y {
            ..=50 => 1 << 4,
            51..=63 => 9 << 4,
            _ => 0,
        };
        let over = after(5, &blocks, [0.5, 66.0, 0.5], [3.5, 66.0, 0.5]);
        assert_eq!(over, [0.0; 3]);
        let into = after(5, &blocks, [0.5, 66.0, 0.5], [0.5, 62.0, 0.5]);
        assert!(into[1] > 6.0 && into[1] < 15.0, "{into:?}");
        let under = after(5, &blocks, [0.5, 60.0, 0.5], [2.5, 60.0, 0.5]);
        assert!(under[1] > 2.0 && under[1] < into[1], "{under:?}");
    }

    #[test]
    fn heads_in_blocks_and_nonsense_do_no_harm() {
        let stone = |_: i32, _: i32, _: i32| 1 << 4;
        let world = World::new(&stone);
        let strange = [f64::NAN, f64::INFINITY, -1e300, 3e9, 0.0, 1e-300, 65.6];
        for a in strange {
            for b in strange {
                let mut way = Way::default();
                for _ in 0..3 {
                    way.step(&world, [a, b, 0.5], [b, 65.6, a]);
                    way.step(&world, [0.5, 65.6, 0.5], [b, 65.6, a]);
                }
                let gain = way.gain();
                assert!(
                    gain.iter().all(|gain| *gain > 0.0 && *gain <= 1.0),
                    "{gain:?}"
                );
            }
        }
        // Buried heads hear what is between them, not the blocks they are in.
        let near = after(5, &stone, [0.5, 65.6, 0.5], [1.5, 65.6, 0.5]);
        assert_eq!(near, [0.0; 3]);
    }

    #[test]
    fn a_wall_is_searched_cell_by_cell() {
        let cells: Vec<[i32; 2]> = (0..).map_while(ring).collect();
        let side = 2 * HOLES_WITHIN as usize + 1;
        assert_eq!(cells.len(), side * side);
        let different: HashSet<[i32; 2]> = cells.iter().copied().collect();
        assert_eq!(different.len(), cells.len());
        // Near ones first.
        let size = |cell: &[i32; 2]| cell[0].abs().max(cell[1].abs());
        assert!(cells.windows(2).all(|two| size(&two[0]) <= size(&two[1])));
    }
}
