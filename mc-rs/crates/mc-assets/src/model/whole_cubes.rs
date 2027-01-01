//! Which block states a bake always draws as a whole cube: six sides that each cover the cell's
//! whole side and have no hole. Nothing behind such a block shows, whatever the resource pack.
//!
//! `Block.isOpaqueCube` alone does not say that. A pack may give stone a model with gaps, or the
//! grass block a texture with holes: the game still leaves out the sides between two such blocks.

use mc_data::{BlockState, RenderLayer};
use mc_math::Facing;

use super::{BakedModel, BakedQuad};

/// One bit for each block state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WholeCubes {
    bits: Vec<u64>,
}

impl WholeCubes {
    /// Whether `state` is always drawn as a whole cube without holes.
    #[inline]
    #[must_use]
    pub fn contains(&self, state: BlockState) -> bool {
        let id = usize::from(state.id);
        self.bits
            .get(id / 64)
            .is_some_and(|word| word & (1 << (id % 64)) != 0)
    }

    pub(super) fn insert(&mut self, state: BlockState) {
        let id = usize::from(state.id);
        if self.bits.len() <= id / 64 {
            self.bits.resize(id / 64 + 1, 0);
        }
        self.bits[id / 64] |= 1 << (id % 64);
    }
}

/// Whether `state`'s layer draws every texel, so that holes in a texture cannot show.
pub(super) fn ignores_alpha(state: BlockState) -> bool {
    mc_data::block_props(state).render_layer == RenderLayer::Solid
}

/// Whether each side of `model` has a quad that covers the cell's whole side, faces outward, is
/// left out for no other neighbour than that side's own, and that `has_no_holes` lets through.
pub(super) fn draws_whole_cube(
    model: &BakedModel,
    has_no_holes: impl Fn(&BakedQuad) -> bool,
) -> bool {
    Facing::VALUES.into_iter().all(|side| {
        model.face_quads[usize::from(side.index())]
            .iter()
            .chain(&model.general_quads)
            .any(|quad| quad.face == Some(side) && covers_side(quad, side) && has_no_holes(quad))
    })
}

/// Whether the quad's corners are the four corners of the cell's `side`.
fn covers_side(quad: &BakedQuad, side: Facing) -> bool {
    const NEAR: f32 = 1e-5;
    let (axis, plane) = match side {
        Facing::Down => (1, 0.0),
        Facing::Up => (1, 1.0),
        Facing::North => (2, 0.0),
        Facing::South => (2, 1.0),
        Facing::West => (0, 0.0),
        Facing::East => (0, 1.0),
    };
    let mut corners = 0u8;
    for vertex in &quad.verts {
        if (vertex.pos[axis] - plane).abs() > NEAR {
            return false;
        }
        let mut corner = 0;
        for other in [(axis + 1) % 3, (axis + 2) % 3] {
            let at = vertex.pos[other];
            if at.abs() > NEAR && (at - 1.0).abs() > NEAR {
                return false;
            }
            corner = corner << 1 | u8::from(at > 0.5);
        }
        corners |= 1 << corner;
    }
    corners == 0b1111
}

#[cfg(test)]
mod tests {
    use super::super::Vertex;
    use super::*;

    fn side_quad(side: Facing, from: f32, to: f32) -> BakedQuad {
        let (axis, plane) = match side {
            Facing::Down => (1, 0.0),
            Facing::Up => (1, 1.0),
            Facing::North => (2, 0.0),
            Facing::South => (2, 1.0),
            Facing::West => (0, 0.0),
            Facing::East => (0, 1.0),
        };
        let verts = [(from, from), (from, to), (to, to), (to, from)].map(|(a, b)| {
            let mut pos = [plane; 3];
            pos[(axis + 1) % 3] = a;
            pos[(axis + 2) % 3] = b;
            Vertex { pos, uv: [0.0; 2] }
        });
        BakedQuad {
            verts,
            face: Some(side),
            shade_face: Some(side),
            tint_index: None,
            shade: true,
        }
    }

    fn cube() -> BakedModel {
        let mut model = BakedModel::default();
        for side in Facing::VALUES {
            model.face_quads[usize::from(side.index())].push(side_quad(side, 0.0, 1.0));
        }
        model
    }

    #[test]
    fn only_six_whole_sides_without_holes_make_a_whole_cube() {
        assert!(draws_whole_cube(&cube(), |_| true));
        assert!(!draws_whole_cube(&cube(), |quad| quad.face != Some(Facing::Up)));
        assert!(!draws_whole_cube(&BakedModel::default(), |_| true));
        for side in Facing::VALUES {
            let list = usize::from(side.index());
            // A side that is missing, too small, or stands inside the cell.
            let mut model = cube();
            model.face_quads[list].clear();
            assert!(!draws_whole_cube(&model, |_| true));
            model.face_quads[list].push(side_quad(side, 0.0, 15.0 / 16.0));
            assert!(!draws_whole_cube(&model, |_| true));
            let mut inside = side_quad(side, 0.0, 1.0);
            for vertex in &mut inside.verts {
                vertex.pos = vertex.pos.map(|at| at.clamp(0.001, 0.999));
            }
            model.face_quads[list][0] = inside;
            assert!(!draws_whole_cube(&model, |_| true));
            // The other quads of the block do not matter, and neither does a side that is
            // always drawn.
            model.general_quads.push(side_quad(side, 0.0, 1.0));
            assert!(draws_whole_cube(&model, |_| true));
            // A side that is left out for another neighbour than its own.
            let quad = model.general_quads.pop().expect("just pushed");
            model.face_quads[usize::from(side.opposite().index())].push(quad);
            assert!(!draws_whole_cube(&model, |_| true));
        }
    }

    #[test]
    fn the_set_holds_exactly_what_was_put_in() {
        let mut set = WholeCubes::default();
        for id in [0u16, 16, 63, 64, 4000] {
            assert!(!set.contains(BlockState::from_raw(id)));
            set.insert(BlockState::from_raw(id));
            assert!(set.contains(BlockState::from_raw(id)));
        }
        assert!(!set.contains(BlockState::from_raw(17)));
        assert!(!set.contains(BlockState::from_raw(u16::MAX)));
    }
}
