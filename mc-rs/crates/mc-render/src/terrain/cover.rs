//! What stands wholly behind solid blocks: whether the terrain this frame draws covers a box, as
//! seen from the camera. Leaving out what is in such a box changes no pixel, but for a hairline gap
//! that the drawn terrain itself has.
//!
//! The answer is exact in one direction. [`CoverView::hides`] says `true` only when every line
//! from the eye to every point of the box runs through a full, opaque cube first; whenever it
//! cannot tell, it says `false`. It works on the lines as a whole, not on samples of them: the
//! lines to the box form a pyramid, cut by the planes between the blocks. Where all cells that
//! the pyramid touches at one plane are such cubes, nothing passes. Otherwise it is split in two
//! and each half needs its own plane.
//!
//! It reads the opaque cells of the meshes the renderer holds, not the world: a block that was
//! just placed covers nothing until its section is drawn with it, and one that was just broken
//! covers until it is gone from the picture. Three things make a section *unsure*, and no line
//! through one counts as covered:
//!
//! * It has no mesh, or it waits for a new one. The mesh of the section beside it may be newer
//!   and show a hole that this one's mesh has no side towards. A change that no mesh knows of
//!   yet ([`MeshQueue::is_ahead`]) does not count: the picture is still wholly the old one.
//! * It draws some opaque cell with gaps ([`SectionOcclusion::has_gaps`]).
//! * It has opaque cells but the culling walk did not reach it, so it is not drawn.

use std::cell::Cell;

use mc_math::{BlockPos, ChunkSectionPos, DVec3};

use super::jobs::MeshQueue;
use super::phase::TerrainRenderer;
use super::visgraph::SectionOcclusion;
use crate::frame::Camera;

/// How far a line may run past a cell's edge and still touch the next cell, in blocks: more than
/// the rounding between here and the pixels.
const EDGE: f64 = 1.0 / 512.0;
/// The most cells one question may read before it is answered with `false`.
const MOST_READS: u32 = 1500;
/// How often a pyramid may be halved.
const MOST_SPLITS: u32 = 9;
/// The widest cut through a pyramid that is looked at, in cells; a wider one is halved first.
const WIDEST_CUT: i32 = 6;
/// With this many changed sections waiting, a frame does not ask at all.
const MOST_CHANGED: usize = 64;

/// What the lines of sight meet in one section.
#[derive(Clone, Copy, Debug)]
pub(crate) enum SectionCells<'a> {
    /// Nothing behind a line through it counts as covered.
    Unsure,
    /// No opaque cell.
    Open,
    /// These opaque cells, each drawn as a whole cube.
    Some(&'a SectionOcclusion),
}

/// One frame's view of the terrain, for [`Self::hides`].
pub struct CoverView<'a> {
    cells: Memo<'a, TerrainSections<'a>>,
    eye: DVec3,
}

impl<'a> CoverView<'a> {
    /// The view of `camera`, whose culling walk `terrain` has run. `queue` knows the sections
    /// that wait for a new mesh and `changed` are the ones that it has not been told of yet.
    /// `None` when nothing counts as covered: the eye is in or right at a block, or too much
    /// changed.
    #[must_use]
    pub fn new(
        terrain: &'a TerrainRenderer,
        queue: &'a MeshQueue,
        changed: impl Iterator<Item = ChunkSectionPos>,
        camera: &Camera,
    ) -> Option<Self> {
        let mut waiting = Vec::new();
        if queue.is_ahead() {
            waiting.extend(changed.take(MOST_CHANGED + 1));
            if waiting.len() > MOST_CHANGED {
                return None;
            }
            waiting.sort_unstable();
        }
        // Where the lines of sight meet: walking and being hurt move the picture's eye a little.
        let to_eye = camera.view.inverse().w_axis;
        let eye = camera.pos + DVec3::from(to_eye.truncate().to_array().map(f64::from));
        if !eye.is_finite() || (to_eye.w - 1.0).abs() > 1e-3 {
            return None;
        }
        let view = Self {
            cells: Memo::new(TerrainSections {
                terrain,
                queue,
                waiting,
            }),
            eye,
        };
        // Blocks nearer than the near plane are cut open there, farthest out in the corners.
        let (across, up) = (camera.proj.x_axis.x, camera.proj.y_axis.y);
        let corner = (1.0 + across.powi(-2) + up.powi(-2)).sqrt();
        let near = f64::from(camera.near * corner) + 0.02;
        (near.is_finite() && near < 1.0 && view.open_around(near)).then_some(view)
    }

    /// The point the picture is seen from.
    #[must_use]
    pub fn eye(&self) -> DVec3 {
        self.eye
    }

    /// Whether the box from `min` to `max` is wholly behind solid blocks.
    #[must_use]
    pub fn hides(&self, min: DVec3, max: DVec3) -> bool {
        hides(&self.cells, self.eye, min, max)
    }

    /// Whether no opaque cell is within `near` blocks of the eye.
    fn open_around(&self, near: f64) -> bool {
        let from = BlockPos::from_vec3(self.eye - DVec3::splat(near));
        let to = BlockPos::from_vec3(self.eye + DVec3::splat(near));
        (from.x..=to.x).all(|x| {
            (from.y..=to.y)
                .all(|y| (from.z..=to.z).all(|z| self.cells.opaque([x, y, z]) == Some(false)))
        })
    }
}

/// Where the sections' cells come from.
trait Sections<'a> {
    fn section(&self, pos: ChunkSectionPos) -> SectionCells<'a>;
}

struct TerrainSections<'a> {
    terrain: &'a TerrainRenderer,
    queue: &'a MeshQueue,
    /// Sorted.
    waiting: Vec<ChunkSectionPos>,
}

impl<'a> Sections<'a> for TerrainSections<'a> {
    fn section(&self, pos: ChunkSectionPos) -> SectionCells<'a> {
        if self.waiting.binary_search(&pos).is_ok() {
            return SectionCells::Unsure;
        }
        self.queue
            .revision(pos)
            .map_or(SectionCells::Unsure, |revision| {
                self.terrain.cover_cells(pos, revision)
            })
    }
}

/// The sections that were looked at, by their position's low bits. Lines run through a few
/// sections, and those of one frame's boxes mostly through the same ones.
struct Memo<'a, S> {
    source: S,
    slots: [Cell<Option<(ChunkSectionPos, SectionCells<'a>)>>; 64],
}

impl<'a, S: Sections<'a>> Memo<'a, S> {
    fn new(source: S) -> Self {
        Self {
            source,
            slots: [const { Cell::new(None) }; 64],
        }
    }

    #[inline]
    fn section(&self, pos: ChunkSectionPos) -> SectionCells<'a> {
        let slot = &self.slots[((pos.x & 3) | (pos.y & 3) << 2 | (pos.z & 3) << 4) as usize];
        if let Some((held, cells)) = slot.get() {
            if held == pos {
                return cells;
            }
        }
        let cells = self.source.section(pos);
        slot.set(Some((pos, cells)));
        cells
    }

    /// Whether the cell is opaque; `None` in an unsure section.
    #[inline]
    fn opaque(&self, [x, y, z]: [i32; 3]) -> Option<bool> {
        match self.section(ChunkSectionPos::new(x >> 4, y >> 4, z >> 4)) {
            SectionCells::Unsure => None,
            SectionCells::Open => Some(false),
            SectionCells::Some(cells) => Some(cells.is_opaque(x & 15, y & 15, z & 15)),
        }
    }
}

/// Whether `[x, y, z]` coordinates `min..=max` are wholly covered from `eye`.
fn hides<'a, S: Sections<'a>>(cells: &Memo<'a, S>, eye: DVec3, min: DVec3, max: DVec3) -> bool {
    let (eye, min, max) = (eye.to_array(), min.to_array(), max.to_array());
    // How far in front of the box's near side the eye is along each axis, if it is.
    let gap = |axis: usize| (min[axis] - eye[axis]).max(eye[axis] - max[axis]);
    let mut axes = [0, 1, 2];
    axes.sort_unstable_by(|&a, &b| gap(b).total_cmp(&gap(a)));
    let farthest = gap(axes[0]);
    if farthest.is_nan() || farthest < 1.0 {
        return false;
    }
    // A wall that the lines graze shows best across them, and so along the second axis.
    axes.into_iter()
        .take(2)
        .filter(|&axis| gap(axis) >= farthest * 0.5 && gap(axis) >= 1.0)
        .any(|axis| Pyramid::new(cells, eye, min, max, axis).is_covered())
}

/// The lines from the eye to one box, cut by the planes between the blocks along one axis.
struct Pyramid<'a, 'm, S> {
    cells: &'m Memo<'a, S>,
    eye: [f64; 3],
    /// The axis the planes stand on, then the other two.
    axes: [usize; 3],
    /// The eye's cell along the axis, and which way the box is.
    start: i32,
    step: i32,
    /// How far the first plane is from the eye, and the box's near side.
    first: f64,
    reach: f64,
    whole: Beam,
    reads: Cell<u32>,
}

/// A part of the pyramid: how far its lines go sideways, along the other two axes, for each block
/// they go forward.
#[derive(Clone, Copy)]
struct Beam {
    from: [f64; 2],
    to: [f64; 2],
}

impl<'a, 'm, S: Sections<'a>> Pyramid<'a, 'm, S> {
    fn new(
        cells: &'m Memo<'a, S>,
        eye: [f64; 3],
        min: [f64; 3],
        max: [f64; 3],
        axis: usize,
    ) -> Self {
        let axes = [axis, (axis + 1) % 3, (axis + 2) % 3];
        let start = eye[axis].floor();
        let (step, first, reach, far) = if min[axis] > eye[axis] {
            let first = start + 1.0 - eye[axis];
            (1, first, min[axis] - eye[axis], max[axis] - eye[axis])
        } else {
            (
                -1,
                eye[axis] - start,
                eye[axis] - max[axis],
                eye[axis] - min[axis],
            )
        };
        // The box's near or far side is the outermost, by which side of the eye it is on.
        let from = [axes[1], axes[2]].map(|side| {
            let to = min[side] - eye[side];
            to / if to < 0.0 { reach } else { far }
        });
        let to = [axes[1], axes[2]].map(|side| {
            let to = max[side] - eye[side];
            to / if to > 0.0 { reach } else { far }
        });
        Self {
            cells,
            eye,
            axes,
            start: start as i32,
            step,
            first,
            reach,
            whole: Beam { from, to },
            reads: Cell::new(0),
        }
    }

    fn is_covered(&self) -> bool {
        self.beam_covered(self.whole, MOST_SPLITS)
    }

    /// How far the plane behind the `number`th cell is from the eye, while it is before the box.
    #[inline]
    fn plane(&self, number: i32) -> Option<f64> {
        let depth = self.first + f64::from(number);
        (depth <= self.reach).then_some(depth)
    }

    /// Whether the cell at `[forward, sideways, sideways]` is opaque, or `None` if that is not
    /// sure or was asked too often.
    #[inline]
    fn opaque(&self, forward: i32, sideways: [i32; 2]) -> Option<bool> {
        let reads = self.reads.get();
        if reads >= MOST_READS {
            return None;
        }
        self.reads.set(reads + 1);
        let mut cell = [0; 3];
        cell[self.axes[0]] = self.start + self.step * forward;
        cell[self.axes[1]] = sideways[0];
        cell[self.axes[2]] = sideways[1];
        self.cells.opaque(cell)
    }

    /// Whether a line cannot pass the plane behind the `number`th cell there: the cell before the
    /// plane or the one behind it is opaque.
    #[inline]
    fn closed(&self, number: i32, sideways: [i32; 2]) -> Option<bool> {
        if self.opaque(number, sideways)? {
            return Some(true);
        }
        self.opaque(number + 1, sideways)
    }

    /// The cells that lines with these slopes touch at `depth`, along both sides.
    #[inline]
    fn cut(&self, beam: Beam, depth: f64) -> [(i32, i32); 2] {
        std::array::from_fn(|side| {
            let eye = self.eye[self.axes[side + 1]];
            let from = eye + beam.from[side] * depth - EDGE;
            let to = eye + beam.to[side] * depth + EDGE;
            (from.floor() as i32, to.floor() as i32)
        })
    }

    fn beam_covered(&self, beam: Beam, splits: u32) -> bool {
        // One line in the middle finds the planes where the beam may be covered. If it meets
        // none, it sees the box.
        let middle: [f64; 2] = std::array::from_fn(|side| (beam.from[side] + beam.to[side]) * 0.5);
        let mut met = false;
        let mut number = 0;
        while let Some(depth) = self.plane(number) {
            let at = std::array::from_fn(|side| {
                (self.eye[self.axes[side + 1]] + middle[side] * depth).floor() as i32
            });
            match self.closed(number, at) {
                // What is behind here only matters for lines that nothing covered before.
                None => break,
                Some(true) => {
                    met = true;
                    if self.plane_covers(beam, number, depth) && self.way_is_sure(beam, depth) {
                        return true;
                    }
                }
                Some(false) => {}
            }
            number += 1;
        }
        if !met || splits == 0 {
            return false;
        }
        let side = usize::from(beam.to[1] - beam.from[1] > beam.to[0] - beam.from[0]);
        let (mut low, mut high) = (beam, beam);
        low.to[side] = middle[side];
        high.from[side] = middle[side];
        self.beam_covered(low, splits - 1) && self.beam_covered(high, splits - 1)
    }

    fn plane_covers(&self, beam: Beam, number: i32, depth: f64) -> bool {
        let [(a0, a1), (b0, b1)] = self.cut(beam, depth);
        a1 - a0 < WIDEST_CUT
            && b1 - b0 < WIDEST_CUT
            && (a0..=a1).all(|a| (b0..=b1).all(|b| self.closed(number, [a, b]) == Some(true)))
    }

    /// Whether no section between the eye and `depth` that the beam touches is unsure.
    fn way_is_sure(&self, beam: Beam, depth: f64) -> bool {
        let here = self.eye[self.axes[0]];
        // The last cell before the plane.
        let last = self.start + self.step * (depth - self.first).round() as i32;
        let (mut section, end) = (self.start >> 4, last >> 4);
        loop {
            // Where the lines enter this layer of sections and where they leave it.
            let borders = [section << 4, (section + 1) << 4];
            let depths = borders.map(|border| {
                ((f64::from(border) - here) * f64::from(self.step)).clamp(0.0, depth)
            });
            let cuts = depths.map(|depth| self.cut(beam, depth));
            let across: [(i32, i32); 2] = std::array::from_fn(|side| {
                let (a, b) = (cuts[0][side], cuts[1][side]);
                (a.0.min(b.0) >> 4, a.1.max(b.1) >> 4)
            });
            for a in across[0].0..=across[0].1 {
                for b in across[1].0..=across[1].1 {
                    let mut at = [0; 3];
                    at[self.axes[0]] = section;
                    at[self.axes[1]] = a;
                    at[self.axes[2]] = b;
                    let at = ChunkSectionPos::new(at[0], at[1], at[2]);
                    if matches!(self.cells.section(at), SectionCells::Unsure) {
                        return false;
                    }
                }
            }
            if section == end {
                return true;
            }
            section += self.step;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::super::visgraph::VisGraph;
    use super::*;

    /// A world of opaque cells; a section without one is open.
    #[derive(Default)]
    struct Blocks {
        graphs: HashMap<ChunkSectionPos, VisGraph>,
        sections: HashMap<ChunkSectionPos, SectionOcclusion>,
        unsure: Vec<ChunkSectionPos>,
    }

    impl Blocks {
        fn set(&mut self, x: i32, y: i32, z: i32) {
            let pos = ChunkSectionPos::new(x >> 4, y >> 4, z >> 4);
            let graph = self.graphs.entry(pos).or_default();
            graph.set_opaque(x & 15, y & 15, z & 15);
            self.sections.insert(pos, graph.occlusion());
        }

        fn fill(&mut self, x: [i32; 2], y: [i32; 2], z: [i32; 2]) {
            for x in x[0]..=x[1] {
                for y in y[0]..=y[1] {
                    for z in z[0]..=z[1] {
                        self.set(x, y, z);
                    }
                }
            }
        }

        fn hides(&self, eye: [f64; 3], min: [f64; 3], max: [f64; 3]) -> bool {
            hides(
                &Memo::new(self),
                DVec3::from(eye),
                DVec3::from(min),
                DVec3::from(max),
            )
        }

        fn is_opaque(&self, [x, y, z]: [i32; 3]) -> bool {
            self.sections
                .get(&ChunkSectionPos::new(x >> 4, y >> 4, z >> 4))
                .is_some_and(|cells| cells.is_opaque(x & 15, y & 15, z & 15))
        }

        /// Whether the line from `eye` to `to` runs through an opaque cell.
        fn stops(&self, eye: [f64; 3], to: [f64; 3]) -> bool {
            let along: [f64; 3] = std::array::from_fn(|i| to[i] - eye[i]);
            let mut cell = eye.map(|at| at.floor() as i32);
            let mut next: [f64; 3] = std::array::from_fn(|i| {
                let border = f64::from(cell[i]) + if along[i] > 0.0 { 1.0 } else { 0.0 };
                if along[i] == 0.0 {
                    f64::INFINITY
                } else {
                    (border - eye[i]) / along[i]
                }
            });
            loop {
                let axis = (0..3)
                    .min_by(|&a, &b| next[a].total_cmp(&next[b]))
                    .expect("three axes");
                if next[axis] >= 1.0 {
                    return false;
                }
                cell[axis] += along[axis].signum() as i32;
                next[axis] += 1.0 / along[axis].abs();
                if self.is_opaque(cell) {
                    return true;
                }
            }
        }
    }

    impl<'a> Sections<'a> for &'a Blocks {
        fn section(&self, pos: ChunkSectionPos) -> SectionCells<'a> {
            if self.unsure.contains(&pos) {
                return SectionCells::Unsure;
            }
            let blocks: &'a Blocks = self;
            blocks
                .sections
                .get(&pos)
                .map_or(SectionCells::Open, SectionCells::Some)
        }
    }

    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut x = self.0;
            x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            x ^ (x >> 31)
        }

        fn below(&mut self, end: i32) -> i32 {
            (self.next() % end as u64) as i32
        }

        fn between(&mut self, from: f64, to: f64) -> f64 {
            from + (to - from) * (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    /// The box around somebody whose feet are at `at`.
    fn around([x, y, z]: [f64; 3]) -> ([f64; 3], [f64; 3]) {
        ([x - 1.0, y - 0.6, z - 1.0], [x + 1.0, y + 2.4, z + 1.0])
    }

    #[test]
    fn a_wall_hides_what_is_wholly_behind_it_and_a_hole_shows_it() {
        let mut world = Blocks::default();
        world.fill([-6, 6], [60, 68], [10, 10]);
        let eye = [0.5, 62.62, 0.5];
        let (min, max) = around([0.5, 61.0, 14.5]);
        assert!(world.hides(eye, min, max));
        // Over the wall, past its end, and in front of it.
        let (min, max) = around([0.5, 69.0, 14.5]);
        assert!(!world.hides(eye, min, max));
        let (min, max) = around([9.5, 61.0, 14.5]);
        assert!(!world.hides(eye, min, max));
        let (min, max) = around([0.5, 61.0, 7.5]);
        assert!(!world.hides(eye, min, max));
        // Every single block that a line to the box runs through matters.
        let (min, max) = around([0.5, 61.0, 14.5]);
        for x in -6..=6 {
            for y in 60..=68 {
                let mut broken = Blocks::default();
                for (bx, by) in (-6..=6).flat_map(|x| (60..=68).map(move |y| (x, y))) {
                    if (bx, by) != (x, y) {
                        broken.set(bx, by, 10);
                    }
                }
                let through = (0..=60).any(|i| {
                    (0..=60).any(|j| {
                        [min[2], max[2]].into_iter().any(|z| {
                            let to = [
                                min[0] + (max[0] - min[0]) * f64::from(i) / 60.0,
                                min[1] + (max[1] - min[1]) * f64::from(j) / 60.0,
                                z,
                            ];
                            !broken.stops(eye, to)
                        })
                    })
                });
                let hidden = broken.hides(eye, min, max);
                assert!(!(through && hidden), "a hole at {x} {y} shows the box");
                assert!(through || hidden, "a hole at {x} {y} shows nothing");
            }
        }
    }

    #[test]
    fn an_unsure_section_on_the_way_hides_nothing() {
        let mut world = Blocks::default();
        world.fill([-6, 6], [60, 68], [40, 41]);
        let eye = [0.5, 62.62, 0.5];
        let (min, max) = around([0.5, 61.0, 46.5]);
        assert!(world.hides(eye, min, max));
        for z in 0..=2 {
            world.unsure = vec![ChunkSectionPos::new(0, 3, z)];
            assert!(!world.hides(eye, min, max), "section {z}");
        }
        // Behind the wall it does not matter, nor beside the lines.
        world.unsure = vec![
            ChunkSectionPos::new(0, 3, 3),
            ChunkSectionPos::new(1, 3, 1),
            ChunkSectionPos::new(0, 5, 1),
        ];
        assert!(world.hides(eye, min, max));
    }

    /// Walls, floors, hills and loose blocks around the eye, everything within `span` blocks.
    fn random_world(random: &mut Random, span: i32) -> Blocks {
        let mut world = Blocks::default();
        for _ in 0..random.below(9) {
            let from: [i32; 3] = std::array::from_fn(|_| random.below(2 * span) - span);
            let mut size = [
                1 + random.below(14),
                1 + random.below(14),
                1 + random.below(14),
            ];
            if random.below(4) != 0 {
                size[random.below(3) as usize] = 1 + random.below(3);
            }
            let to: [i32; 3] = std::array::from_fn(|i| from[i] + size[i] - 1);
            world.fill([from[0], to[0]], [from[1], to[1]], [from[2], to[2]]);
        }
        for _ in 0..random.below(200) {
            let [x, y, z] = std::array::from_fn(|_| random.below(2 * span) - span);
            world.set(x, y, z);
        }
        world
    }

    #[test]
    fn nothing_that_a_line_reaches_is_ever_hidden() {
        let mut random = Random(7);
        let (mut hidden, mut covered_by_samples, mut asked) = (0, 0, 0);
        for _ in 0..400 {
            let world = random_world(&mut random, 24);
            for _ in 0..60 {
                let eye: [f64; 3] = std::array::from_fn(|_| random.between(-24.0, 24.0));
                let at: [f64; 3] = std::array::from_fn(|_| random.between(-24.0, 24.0));
                let away: f64 = (0..3).map(|i| (at[i] - eye[i]).powi(2)).sum();
                if away < 36.0 || world.is_opaque(eye.map(|at| at.floor() as i32)) {
                    continue;
                }
                let (min, max) = around(at);
                let hides = world.hides(eye, min, max);
                // Lines to the box's corners, to its faces and through it.
                let samples = 600;
                let blocked = (0..samples).all(|sample| {
                    let mut to: [f64; 3] = std::array::from_fn(|i| {
                        if sample < 8 {
                            [min[i], max[i]][sample >> i & 1]
                        } else {
                            random.between(min[i], max[i])
                        }
                    });
                    if sample % 2 == 0 && sample >= 8 {
                        let axis = random.below(3) as usize;
                        to[axis] = [min, max][random.below(2) as usize][axis];
                    }
                    let stopped = world.stops(eye, to);
                    assert!(!hides || stopped, "{eye:?} sees {to:?} of {min:?} {max:?}");
                    stopped
                });
                asked += 1;
                hidden += usize::from(hides);
                covered_by_samples += usize::from(blocked);
            }
        }
        println!("{asked} boxes, {covered_by_samples} without a free line, {hidden} hidden");
        assert!(
            hidden * 10 > covered_by_samples * 8,
            "{hidden} of {covered_by_samples}"
        );
        assert!(covered_by_samples > 500 && covered_by_samples < asked * 3 / 4);
    }

    /// What one question costs, in nanoseconds. Run it alone, in an optimised build.
    #[test]
    #[ignore = "timing"]
    fn cover_timing() {
        let mut wall = Blocks::default();
        wall.fill([-40, 40], [56, 80], [10, 10]);
        let mut hill = Blocks::default();
        for x in -40..=40 {
            for z in 6..=30 {
                hill.fill([x, x], [56, 64 + 8 - (z - 18_i32).abs() / 2], [z, z]);
            }
        }
        let empty = Blocks::default();
        let mut windows = Blocks::default();
        for x in -40..=40i32 {
            for y in 56..=80i32 {
                if x.rem_euclid(3) != 0 || y.rem_euclid(3) != 0 {
                    windows.set(x, y, 10);
                }
            }
        }
        for (name, world) in [
            ("a wall", &wall),
            ("a hill", &hill),
            ("windows", &windows),
            ("nothing", &empty),
        ] {
            let source = Memo::new(world);
            let mut random = Random(3);
            let boxes: Vec<_> = (0..64)
                .map(|_| {
                    around([
                        random.between(-20.0, 20.0),
                        61.0,
                        random.between(34.0, 60.0),
                    ])
                })
                .collect();
            let eye = DVec3::new(0.4, 62.6, 0.3);
            let start = std::time::Instant::now();
            let mut hidden = 0;
            for _ in 0..2000 {
                for (min, max) in &boxes {
                    let min = std::hint::black_box(DVec3::from(*min));
                    hidden += usize::from(hides(&source, eye, min, DVec3::from(*max)));
                }
            }
            let each = start.elapsed().as_nanos() / (2000 * 64);
            println!("{name}: {each} ns, {} of 64 hidden", hidden / 2000);
        }
    }
}
