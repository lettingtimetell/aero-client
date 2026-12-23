//! Straight lines through the blocks of the world.

use super::material::{door, Box16, Filling, Look, Looks, Material};
use super::Blocks;

pub(super) type Point = [f64; 3];

pub(super) fn plus(a: Point, b: Point, times: f64) -> Point {
    std::array::from_fn(|axis| a[axis] + b[axis] * times)
}

pub(super) fn minus(a: Point, b: Point) -> Point {
    plus(a, b, -1.0)
}

pub(super) fn length(a: Point) -> f64 {
    a.iter().map(|value| value * value).sum::<f64>().sqrt()
}

/// A direction of length 1, or straight up for a vector without a length.
pub(super) fn unit(a: Point) -> Point {
    let length = length(a);
    if length > 1e-9 && length.is_finite() {
        a.map(|value| value / length)
    } else {
        [0.0, 1.0, 0.0]
    }
}

/// Points spread evenly over a ball: number `which` of `count`.
pub(super) fn even(which: usize, count: usize) -> Point {
    let high = 1.0 - (2 * which + 1) as f64 / count as f64;
    let turn = which as f64 * 2.399_963_229_728_653;
    let wide = (1.0 - high * high).max(0.0).sqrt();
    [wide * turn.cos(), high, wide * turn.sin()]
}

/// Numbers between 0 and 1 that look random and fill the space between them evenly (the R3
/// sequence): the same ones for the same `which`.
pub(super) fn chance(which: u32) -> Point {
    [
        0.819_172_513_396_164_4,
        0.671_043_606_703_789_2,
        0.549_700_477_901_970_2,
    ]
    .map(|step| (0.5 + f64::from(which) * step).fract())
}

/// Two numbers between 0 and 1 that look random and have nothing to do with those of the next
/// `which`: the same ones for the same `which` (S. Vigna's splitmix64, in the public domain).
pub(super) fn dice(which: u32) -> [f64; 2] {
    let mut mixed = u64::from(which)
        .wrapping_add(1)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15);
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    mixed ^= mixed >> 31;
    [mixed >> 32, mixed & 0xffff_ffff].map(|half| (half as f64 + 0.5) / 4_294_967_296.0)
}

/// A direction from two of them.
pub(super) fn direction(chance: [f64; 2]) -> Point {
    let high = 1.0 - 2.0 * chance[0];
    let turn = std::f64::consts::TAU * chance[1];
    let wide = (1.0 - high * high).max(0.0).sqrt();
    [wide * turn.cos(), high, wide * turn.sin()]
}

/// The part of a line that is inside one cell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Piece {
    pub(super) cell: [i32; 3],
    /// Where the line gets in and out, in blocks from its start.
    pub(super) from: f64,
    pub(super) to: f64,
    /// The axis of the side it came through; none where it starts.
    pub(super) side: Option<usize>,
}

/// Follows a line from cell to cell (J. Amanatides and A. Woo, "A fast voxel traversal algorithm
/// for ray tracing", 1987).
#[derive(Debug)]
pub(super) struct Line {
    cell: [i32; 3],
    step: [i32; 3],
    /// Where the line crosses the next side of each axis, and how far it is from one to the next.
    next: [f64; 3],
    each: [f64; 3],
    at: f64,
    length: f64,
    side: Option<usize>,
}

impl Line {
    /// From a point into a direction of length 1.
    pub(super) fn new(from: Point, direction: Point, length: f64) -> Line {
        let sane = from.iter().chain(&direction).all(|value| value.is_finite());
        let cell = from.map(|value| value.floor() as i32);
        let each = direction.map(|value| 1.0 / value.abs().max(1e-9));
        Line {
            cell,
            step: direction.map(|value| if value < 0.0 { -1 } else { 1 }),
            next: std::array::from_fn(|axis| {
                let inside = from[axis] - from[axis].floor();
                let left = if direction[axis] < 0.0 {
                    inside
                } else {
                    1.0 - inside
                };
                left * each[axis]
            }),
            each,
            at: 0.0,
            // Also nothing for a length that is no number.
            length: if sane && length > 0.0 {
                length.min(256.0)
            } else {
                0.0
            },
            side: None,
        }
    }
}

impl Iterator for Line {
    type Item = Piece;

    fn next(&mut self) -> Option<Piece> {
        if self.at >= self.length {
            return None;
        }
        let [x, y, z] = self.next;
        let axis = if x <= y && x <= z {
            0
        } else if y <= z {
            1
        } else {
            2
        };
        let piece = Piece {
            cell: self.cell,
            from: self.at,
            to: self.next[axis].min(self.length),
            side: self.side,
        };
        self.at = self.next[axis];
        self.next[axis] += self.each[axis];
        self.cell[axis] = self.cell[axis].wrapping_add(self.step[axis]);
        self.side = Some(axis);
        Some(piece)
    }
}

/// Where a line is inside a box of a cell, in blocks from the line's start: from, to, and the
/// axis of the side it gets in through. Both can lie outside the line.
pub(super) fn inside(
    from: Point,
    direction: Point,
    cell: [i32; 3],
    only: &Box16,
) -> Option<(f64, f64, usize)> {
    let (mut enter, mut leave, mut side) = (f64::NEG_INFINITY, f64::INFINITY, 0);
    for axis in 0..3 {
        let low = f64::from(cell[axis]) + f64::from(only[axis]) / 16.0 - from[axis];
        let high = f64::from(cell[axis]) + f64::from(only[axis + 3]) / 16.0 - from[axis];
        if direction[axis].abs() < 1e-9 {
            if low > 0.0 || high < 0.0 {
                return None;
            }
            continue;
        }
        let (a, b) = (low / direction[axis], high / direction[axis]);
        let (near, far) = if a < b { (a, b) } else { (b, a) };
        if near > enter {
            enter = near;
            side = axis;
        }
        leave = leave.min(far);
    }
    (enter < leave).then_some((enter, leave, side))
}

/// Something that sends sound back.
#[derive(Debug, Clone, Copy)]
pub(super) struct Hit {
    pub(super) distance: f64,
    /// The direction in which the surface looks.
    pub(super) normal: Point,
    pub(super) material: &'static Material,
}

/// The blocks and what they look like.
pub(super) struct World<'a, B: ?Sized> {
    blocks: &'a B,
    looks: &'static Looks,
}

impl<'a, B: Blocks + ?Sized> World<'a, B> {
    pub(super) fn new(blocks: &'a B) -> World<'a, B> {
        World {
            blocks,
            looks: Looks::get(),
        }
    }

    pub(super) fn look(&self, [x, y, z]: [i32; 3]) -> Look {
        let state = self.blocks.state(x, y, z);
        let look = *self.looks.of(state);
        if look.filling != Filling::Door {
            return look;
        }
        // A door: how it stands is written in both halves.
        let is_upper = state & 8 != 0;
        let other = self
            .blocks
            .state(x, y.wrapping_add(if is_upper { -1 } else { 1 }), z);
        if is_upper {
            door(look, other, state)
        } else {
            door(look, state, other)
        }
    }

    /// Whether a point is in the open: not inside of a block, and not in the cell of a thin one,
    /// of which nobody knows how it stands.
    pub(super) fn is_open(&self, at: Point) -> bool {
        let cell = at.map(|value| value.floor() as i32);
        let look = self.look(cell);
        match look.filling {
            Filling::Nothing | Filling::Bars | Filling::Door | Filling::Liquid => true,
            Filling::Cube | Filling::Plate(_) => false,
            Filling::Boxes => !look.boxes().iter().any(|only| {
                (0..3).all(|axis| {
                    let within = (at[axis] - f64::from(cell[axis])) * 16.0;
                    (f64::from(only[axis])..=f64::from(only[axis + 3])).contains(&within)
                })
            }),
        }
    }

    /// Whether a point is under water.
    pub(super) fn is_wet(&self, at: Point) -> bool {
        let cell = at.map(|value| value.floor() as i32);
        let look = self.look(cell);
        look.filling == Filling::Liquid
            && look
                .boxes()
                .iter()
                .any(|only| at[1] - f64::from(cell[1]) <= f64::from(only[4]) / 16.0)
    }

    /// The first surface that a ray meets within `most` blocks. A block that the ray starts in is
    /// not there for it, and a ray that starts under water meets the water's surface from below.
    pub(super) fn cast(&self, from: Point, direction: Point, most: f64) -> Option<Hit> {
        let wet = self.is_wet(from);
        let hit = |distance: f64, side: usize, look: &Look| {
            let mut normal = [0.0; 3];
            normal[side] = -direction[side].signum();
            Some(Hit {
                distance,
                normal,
                material: look.material(),
            })
        };
        let mut before = None;
        for piece in Line::new(from, direction, most) {
            let look = self.look(piece.cell);
            match look.filling {
                Filling::Nothing | Filling::Bars | Filling::Door => {
                    if let (true, Some(water), Some(side)) = (wet, before, piece.side) {
                        return hit(piece.from, side, &water);
                    }
                }
                Filling::Cube | Filling::Plate(_) => {
                    if let Some(side) = piece.side {
                        return hit(piece.from, side, &look);
                    }
                }
                Filling::Liquid if wet => before = Some(look),
                Filling::Boxes | Filling::Liquid => {
                    let mut first: Option<(f64, usize)> = None;
                    for only in look.boxes() {
                        if let Some((enter, _, side)) = inside(from, direction, piece.cell, only) {
                            // Not behind the start, and not around it.
                            if enter > 0.0
                                && enter <= most
                                && first.is_none_or(|(nearest, _)| enter < nearest)
                            {
                                first = Some((enter, side));
                            }
                        }
                    }
                    if let Some((distance, side)) = first {
                        return hit(distance, side, &look);
                    }
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_visits_every_cell_on_its_way() {
        for which in 0..200u32 {
            let from = chance(which).map(|value| value * 20.0 - 10.0);
            let [a, b, _] = chance(which + 1000);
            let direction = direction([a, b]);
            let mut at = 0.0;
            for piece in Line::new(from, direction, 17.5) {
                assert!((piece.from - at).abs() < 1e-9);
                assert!(piece.to >= piece.from);
                let middle = plus(from, direction, (piece.from + piece.to) / 2.0);
                for (at, cell) in middle.into_iter().zip(piece.cell) {
                    let low = f64::from(cell);
                    assert!(at > low - 1e-6 && at < low + 1.0 + 1e-6);
                }
                at = piece.to;
            }
            assert!((at - 17.5).abs() < 1e-9);
        }
    }

    #[test]
    fn lines_without_sense_go_nowhere() {
        assert_eq!(Line::new([f64::NAN; 3], [0.0, 1.0, 0.0], 5.0).count(), 0);
        assert_eq!(Line::new([0.0; 3], [f64::INFINITY; 3], 5.0).count(), 0);
        assert_eq!(Line::new([0.0; 3], [0.0, 1.0, 0.0], f64::NAN).count(), 0);
        assert_eq!(Line::new([0.0; 3], [0.0, 1.0, 0.0], -1.0).count(), 0);
        assert!(Line::new([3e18; 3], unit([1.0; 3]), 1e30).count() < 1000);
        assert_eq!(unit([0.0; 3]), [0.0, 1.0, 0.0]);
    }

    #[test]
    fn a_ray_finds_the_surface_and_its_side() {
        // A floor of stone below 64, a slab on it at 3, and a wall of glass at 6.
        let blocks = |x: i32, y: i32, _z: i32| match (x, y) {
            (_, ..=63) => 1 << 4,
            (3, 64) => 44 << 4,
            (6, _) => 20 << 4,
            _ => 0,
        };
        let world = World::new(&blocks);
        let down = world.cast([0.5, 65.6, 0.5], [0.0, -1.0, 0.0], 10.0);
        let down = down.expect("the floor");
        assert!((down.distance - 1.6).abs() < 1e-9);
        assert_eq!(down.normal, [0.0, 1.0, 0.0]);
        let glass = world.cast([0.5, 65.6, 0.5], [1.0, 0.0, 0.0], 10.0);
        let glass = glass.expect("the glass");
        assert!((glass.distance - 5.5).abs() < 1e-9);
        assert_eq!(glass.normal, [-1.0, 0.0, 0.0]);
        let slab = world.cast([3.5, 65.6, 0.5], [0.0, -1.0, 0.0], 10.0);
        assert!((slab.expect("the slab").distance - 1.1).abs() < 1e-9);
        // Over the slab, not through its empty half.
        let over = world.cast([2.5, 64.75, 0.5], [1.0, 0.0, 0.0], 10.0);
        assert!((over.expect("the glass").distance - 3.5).abs() < 1e-9);
        assert!(world
            .cast([0.5, 65.6, 0.5], [0.0, 1.0, 0.0], 48.0)
            .is_none());
        assert!(world.cast([0.5, 65.6, 0.5], [1.0, 0.0, 0.0], 5.0).is_none());
        // From inside a block, that block is not in the way.
        let from_glass = world.cast([6.5, 64.75, 0.5], [-1.0, 0.0, 0.0], 10.0);
        assert!(from_glass.is_none());
        // In the open is what is not in a block.
        for (at, open) in [
            ([0.5, 65.6, 0.5], true),
            ([0.5, 63.9, 0.5], false),
            ([3.5, 64.4, 0.5], false),
            ([3.5, 64.6, 0.5], true),
            ([6.1, 70.0, 0.5], false),
        ] {
            assert_eq!(world.is_open(at), open, "{at:?}");
        }
    }

    #[test]
    fn dice_are_fair() {
        let throws: Vec<[f64; 2]> = (0..4000).map(dice).collect();
        let mean = |of: &dyn Fn(usize) -> f64| (0..3999).map(of).sum::<f64>() / 3999.0;
        assert!((mean(&|at| throws[at][0]) - 0.5).abs() < 0.02);
        assert!((mean(&|at| throws[at][1]) - 0.5).abs() < 0.02);
        // Neither one with the other, nor one with the next one of the same kind.
        let together = |of: &dyn Fn(usize) -> (f64, f64)| {
            12.0 * mean(&|at| {
                let (one, other) = of(at);
                (one - 0.5) * (other - 0.5)
            })
        };
        assert!(together(&|at| (throws[at][0], throws[at][1])).abs() < 0.06);
        assert!(together(&|at| (throws[at][0], throws[at + 1][0])).abs() < 0.06);
        assert!(together(&|at| (throws[at][1], throws[at + 1][0])).abs() < 0.06);
    }

    #[test]
    fn directions_are_even_and_have_length_one() {
        let mut sum = [0.0; 3];
        for which in 0..48 {
            let one = even(which, 48);
            assert!((length(one) - 1.0).abs() < 1e-9);
            sum = plus(sum, one, 1.0);
        }
        assert!(length(sum) < 1.0, "{sum:?}");
        for which in 0..100 {
            let [a, b, c] = chance(which);
            assert!([a, b, c].iter().all(|value| (0.0..1.0).contains(value)));
            assert!((length(direction([a, b])) - 1.0).abs() < 1e-9);
        }
    }
}
