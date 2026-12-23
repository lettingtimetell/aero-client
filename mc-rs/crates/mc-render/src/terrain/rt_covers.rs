//! The quads of a block that lie on each other: the side of a grass block and the biome-coloured
//! quad over it, or a second texture on a side in a resource pack's model.
//!
//! The raster draws them one after the other in one plane, and each covers the ones before it
//! wherever its texel is there. A ray meets all of them at the same distance and ends at any one.
//! So the mesher marks them for the ray-traced packs ([`mark`]): every quad says how many quads
//! further on the next one that lies there is, and the shaders go on from the quad that a ray hit
//! to the last one that shows (`raytrace.wgsl`, `topmost`).

use glam::Vec3;

use super::super::pack::material;
use crate::terrain::vertex::TerrainVertex;

/// The mark's place in `light.z`: above the material's code.
const SHIFT: u32 = material::CODE.count_ones();
/// The farthest that one can say.
const FARTHEST: usize = (u8::MAX >> SHIFT) as usize;

/// Where a quad lies: a corner, the two sides from there, and the way it faces.
#[derive(Clone, Copy)]
struct Place {
    corner: Vec3,
    sides: [Vec3; 2],
    facing: Vec3,
}

impl Place {
    fn of(quad: &[TerrainVertex]) -> Place {
        let corner = Vec3::from(quad[0].pos);
        let sides = [1, 3].map(|i| Vec3::from(quad[i].pos) - corner);
        Place {
            corner,
            sides,
            facing: sides[0].cross(sides[1]).normalize_or_zero(),
        }
    }

    /// Whether the two lie in one plane, face the same way and share more than an edge.
    fn meets(&self, other: &Place) -> bool {
        let apart = (other.corner - self.corner).dot(self.facing);
        if self.facing.dot(other.facing) < 0.9999 || apart.abs() > 1e-4 {
            return false;
        }
        let [u, v] = other.sides;
        let corners = [Vec3::ZERO, u, v, u + v].map(|to| other.corner + to - self.corner);
        self.sides.iter().all(|side| {
            let along = corners.map(|to| to.dot(*side) / side.length_squared());
            along.iter().any(|&at| at > 0.001) && along.iter().any(|&at| at < 0.999)
        })
    }
}

/// Marks the quads among one block's (`quads`, in the order they are drawn) that lie on each other.
/// Only for layers whose quads stay in that order: the translucent one is sorted by distance.
pub(crate) fn mark(quads: &mut [TerrainVertex]) {
    let count = quads.len() / 4;
    if count < 2 {
        return;
    }
    // Most blocks show a few sides that all face other ways.
    let mut few = [Place::of(&quads[..4]); 8];
    let many: Vec<Place>;
    let places = if count <= few.len() {
        for (place, quad) in few.iter_mut().zip(quads.chunks_exact(4)) {
            *place = Place::of(quad);
        }
        &few[..count]
    } else {
        many = quads.chunks_exact(4).map(Place::of).collect();
        &many
    };
    for i in 0..count {
        for j in i + 1..count.min(i + 1 + FARTHEST) {
            if places[i].meets(&places[j]) {
                join(quads, i, j);
            }
        }
    }
}

/// Merges the chains that go on from the quads `a` and `b` (`a` comes first): afterwards the one
/// from `a` leads through all of both.
fn join(quads: &mut [TerrainVertex], mut a: usize, mut b: usize) {
    loop {
        match step(quads, a) {
            // The end of the one: the other goes on from here.
            0 => return set_step(quads, a, b - a),
            // They are one from here on.
            next if a + next == b => return,
            next if a + next < b => a += next,
            next => {
                set_step(quads, a, b - a);
                (a, b) = (b, a + next);
            }
        }
    }
}

/// How many quads further on the next one is that lies on this one, 0 for the last.
fn step(quads: &[TerrainVertex], quad: usize) -> usize {
    usize::from(quads[quad * 4].light[2] >> SHIFT)
}

fn set_step(quads: &mut [TerrainVertex], quad: usize, step: usize) {
    debug_assert!(step <= FARTHEST);
    let mark = (step as u8) << SHIFT;
    for vertex in &mut quads[quad * 4..quad * 4 + 4] {
        vertex.light[2] = (vertex.light[2] & material::CODE) | mark;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A rectangle in the plane `z`, its corners in texels. It faces +z or, `back`, -z, and starts
    /// at any of its corners.
    #[derive(Clone, Copy, Debug)]
    struct Rect {
        low: [u32; 2],
        high: [u32; 2],
        z: u32,
        back: bool,
        first: usize,
    }

    impl Rect {
        fn quad(self) -> [TerrainVertex; 4] {
            let at = |x: u32, y: u32| [x, y, self.z].map(|v| v as f32 / 16.0);
            let ([x0, y0], [x1, y1]) = (self.low, self.high);
            let mut corners = [at(x0, y0), at(x1, y0), at(x1, y1), at(x0, y1)];
            if self.back {
                corners.reverse();
            }
            corners.rotate_left(self.first);
            let light = [240, 0, material::GLOSSY, material::gloss_kind::METAL];
            corners.map(|pos| TerrainVertex::new(pos, [0.0; 2], [255; 4], light))
        }

        fn one_plane(self, other: Rect) -> bool {
            (self.z, self.back) == (other.z, other.back)
        }

        fn overlaps(self, other: Rect) -> bool {
            let axis = |i: usize| self.low[i].max(other.low[i]) < self.high[i].min(other.high[i]);
            self.one_plane(other) && axis(0) && axis(1)
        }
    }

    fn marked(rects: &[Rect]) -> Vec<TerrainVertex> {
        let mut quads: Vec<_> = rects.iter().flat_map(|rect| rect.quad()).collect();
        mark(&mut quads);
        quads
    }

    /// The quads that a ray goes on to from the one it hit.
    fn chain(quads: &[TerrainVertex], mut quad: usize) -> Vec<usize> {
        let mut found = Vec::new();
        while step(quads, quad) != 0 {
            quad += step(quads, quad);
            found.push(quad);
        }
        found
    }

    const SIDE: Rect = Rect {
        low: [0, 0],
        high: [16, 16],
        z: 16,
        back: false,
        first: 0,
    };

    #[test]
    fn the_side_of_a_grass_block_leads_to_the_one_over_it() {
        let other_side = Rect {
            z: 0,
            back: true,
            ..SIDE
        };
        let quads = marked(&[
            SIDE,
            SIDE,
            other_side,
            Rect {
                first: 2,
                ..other_side
            },
        ]);
        assert_eq!(chain(&quads, 0), [1]);
        assert_eq!(chain(&quads, 1), [0; 0]);
        assert_eq!(chain(&quads, 2), [3]);
        for vertex in &quads[..4] {
            // The code and the kind stay readable beside the mark.
            assert_eq!(vertex.light[2] & material::CODE, material::GLOSSY);
            assert_eq!(vertex.light[3], material::gloss_kind::METAL);
        }
    }

    /// Two sides that meet at an edge, a step behind the front, a plant's two faces: no marks.
    #[test]
    fn quads_beside_or_behind_each_other_stay_unmarked() {
        let below = Rect {
            high: [16, 8],
            ..SIDE
        };
        let above = Rect {
            low: [0, 8],
            ..SIDE
        };
        let step = Rect { z: 8, ..above };
        let from_behind = Rect { back: true, ..SIDE };
        for pair in [[below, above], [above, step], [SIDE, from_behind]] {
            let quads = marked(&pair);
            assert!(quads.iter().all(|v| v.light[2] == material::GLOSSY));
        }
    }

    /// Whichever quad a ray ends at: the way from there leads past every later one that lies
    /// there too, in the order they are drawn, and stays in the plane.
    #[test]
    fn every_quad_leads_to_all_that_lie_on_it() {
        let mut state = 7u32;
        let mut below = |n: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) % n
        };
        let mut most = 0;
        for _ in 0..2000 {
            let rects: Vec<Rect> = (0..2 + below(30))
                .map(|_| {
                    let low = [below(15), below(15)];
                    Rect {
                        low,
                        high: low.map(|v| v + 1 + below(16 - v)),
                        z: 5 + below(2),
                        back: below(4) == 0,
                        first: below(4) as usize,
                    }
                })
                .collect();
            let quads = marked(&rects);
            for (i, rect) in rects.iter().enumerate() {
                let found = chain(&quads, i);
                assert!(found.windows(2).all(|pair| pair[0] < pair[1]));
                assert!(found.iter().all(|&j| rects[j].one_plane(*rect)));
                for (j, other) in rects.iter().enumerate().skip(i + 1) {
                    assert!(!rect.overlaps(*other) || found.contains(&j), "{rects:?}");
                }
                most = most.max(found.len());
            }
        }
        assert!(most > 8, "long chains came up");
    }
}
