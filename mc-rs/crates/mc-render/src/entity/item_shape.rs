//! Item shapes kept on the graphics card.
//!
//! A flat item is a front, a back and one thin strip for every row and column of its picture that
//! has an edge: about 50 faces with 16x16 textures, about 390 with 128x128 ones. Its corners are
//! the same every frame; only where the item is changes. So a shape is uploaded once
//! ([`ShapeVertex`]) and a draw sends the matrix, the three normals its six facings can have, its
//! colours and its light. The enchantment foil is drawn from the same corners with its texture
//! matrix sent instead of the normals.
//!
//! # The same picture
//!
//! The vertex shader repeats the processor's arithmetic to the last bit ([`SHAPE_WGSL`]): one
//! rounded product and one rounded sum at a time, in glam's order. A shader compiler may otherwise
//! fuse a product and a sum, which rounds once instead of twice and moves some corners by the
//! smallest possible step. Everything after the corner's place (the camera's matrix, the fragment
//! shader) is the code the other vertices of the pass go through.
//!
//! A graphics card is still free to round differently, so only items above [`DEFAULT_MIN_FACES`]
//! faces are drawn this way: below that there is little to save.
//!
//! What stays on the old way: a face at an angle to all six directions (its normal is its own),
//! and more than two tint colours.

use std::sync::atomic::{AtomicUsize, Ordering};

use glam::{Mat4, Vec3};
use mc_assets::BakedModel;
use mc_math::Facing;

/// An item with at most this many faces is worked out corner by corner every frame, as before.
pub const DEFAULT_MIN_FACES: usize = 100;

/// `MC_ITEM_SHAPES=0`: no shape is kept on the graphics card; every corner of every item is worked
/// out and sent each frame, as before. Read once.
pub const ITEM_SHAPES_ENV: &str = "MC_ITEM_SHAPES";

/// The two foil passes of one item.
pub const FOIL_PASSES: u32 = 2;

/// Not read from the environment yet.
const UNREAD: usize = usize::MAX - 1;

static MIN_FACES: AtomicUsize = AtomicUsize::new(UNREAD);

/// More faces than this and an item's shape is kept on the graphics card.
fn min_faces() -> usize {
    match MIN_FACES.load(Ordering::Relaxed) {
        UNREAD => {
            let faces = if crate::w14_cpu::switch_on(ITEM_SHAPES_ENV) {
                DEFAULT_MIN_FACES
            } else {
                usize::MAX
            };
            MIN_FACES.store(faces, Ordering::Relaxed);
            faces
        }
        faces => faces,
    }
}

/// For tests that compare both ways: keep shapes above `faces` faces (0: all, [`usize::MAX`]:
/// none).
#[doc(hidden)]
pub fn set_min_faces(faces: usize) {
    MIN_FACES.store(faces, Ordering::Relaxed);
}

/// Whether `model` has enough faces for its shape to be kept. Cheap: seven lengths.
#[must_use]
pub fn worth_keeping(model: &BakedModel) -> bool {
    let faces: usize = model.face_quads.iter().map(Vec::len).sum();
    faces + model.general_quads.len() > min_faces()
}

/// Whether the installed item models have one that is [`worth_keeping`], as with a resource pack
/// of large pictures: then what draws shapes is made while loading
/// ([`super::EntityPhase::prepare_item_shapes`]).
#[must_use]
pub fn installed_items_are_large() -> bool {
    // Every flat item but the records. A pack's custom item textures count by their average.
    (256..=431).any(|id| worth_keeping(mc_assets::model::item_model_for(mc_data::ItemId(id))))
        || mc_assets::model::cit_table().is_some_and(|custom| {
            custom.quad_count() > custom.model_count().saturating_mul(min_faces())
        })
}

/// One corner of a kept shape. The four corners of every face follow each other, in the order the
/// model is drawn in.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct ShapeVertex {
    /// The model's own corner, untouched.
    pos: [f32; 3],
    uv: [f32; 2],
    /// `facing + 6 * colour`: the facing's index and 0 for white, 1 or 2 for a tint
    /// ([`ShapeTints`]).
    look: u32,
}

/// The looks a corner can have: six facings, each white or in one of two tints.
pub(crate) const LOOKS: usize = 18;

/// The tint indices behind colours 1 and 2 of a shape.
pub(crate) type ShapeTints = [Option<u8>; 2];

/// The layout of [`ShapeVertex`], at locations 0 to 2.
pub(crate) const SHAPE_VERTEX_LAYOUT: wgpu::VertexBufferLayout<'static> =
    wgpu::VertexBufferLayout {
        array_stride: core::mem::size_of::<ShapeVertex>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x2, 2 => Uint32],
    };

/// Write `model`'s corners into `out` (emptied first). `None` when the shape cannot say all of
/// it: see the module's last paragraph.
pub(crate) fn shape_of(model: &BakedModel, out: &mut Vec<ShapeVertex>) -> Option<ShapeTints> {
    out.clear();
    let mut tints: ShapeTints = [None; 2];
    for quad in model
        .face_quads
        .iter()
        .flatten()
        .chain(&model.general_quads)
    {
        let facing = u32::from(quad.face?.index());
        let colour = match quad.tint_index {
            None => 0,
            Some(index) => {
                let slot = tints
                    .iter()
                    .position(|slot| slot.is_none_or(|kept| kept == index))?;
                tints[slot] = Some(index);
                slot as u32 + 1
            }
        };
        out.extend(quad.verts.iter().map(|corner| ShapeVertex {
            pos: corner.pos,
            uv: corner.uv,
            look: facing + 6 * colour,
        }));
    }
    Some(tints)
}

/// The matrix the item renderer's corners go through under `transform`: centred on the origin.
pub(crate) fn centred(transform: Mat4) -> Mat4 {
    transform * Mat4::from_translation(Vec3::new(-0.5, -0.5, -0.5))
}

/// The normal of a face looking at `facing` under `m`, as the corner by corner way has it.
pub(crate) fn facing_normal(m: Mat4, facing: Facing) -> Vec3 {
    let (x, y, z) = facing.offset();
    m.transform_vector3(Vec3::new(x as f32, y as f32, z as f32))
        .normalize_or_zero()
}

/// What both shape shaders share: see the module's "The same picture".
pub(crate) const SHAPE_WGSL: &str = r#"
// `zero` is a uniform that is always 0. The compiler cannot know that, so it has to work out each
// value handed to these before going on: no product is fused with the sum after it.
fn rounded2(v: vec2<f32>, zero: u32) -> vec2<f32> {
    return bitcast<vec2<f32>>(bitcast<vec2<u32>>(v) ^ vec2<u32>(zero));
}

fn rounded3(v: vec3<f32>, zero: u32) -> vec3<f32> {
    return bitcast<vec3<f32>>(bitcast<vec3<u32>>(v) ^ vec3<u32>(zero));
}

// A corner under the matrix with the columns x, y, z and w, added up in this order.
fn shape_place(
    x: vec3<f32>,
    y: vec3<f32>,
    z: vec3<f32>,
    w: vec3<f32>,
    corner: vec3<f32>,
    zero: u32,
) -> vec3<f32> {
    var at = rounded3(x * corner.x, zero);
    at = rounded3(rounded3(y * corner.y, zero) + at, zero);
    at = rounded3(rounded3(z * corner.z, zero) + at, zero);
    return rounded3(w + at, zero);
}

// One pass of the foil: `foil` is the sine, the cosine and the shift of its texture matrix.
fn shape_foil_uv(uv: vec2<f32>, foil: vec3<f32>, zero: u32) -> vec2<f32> {
    let by_sin = rounded2(uv * foil.x, zero);
    let by_cos = rounded2(uv * foil.y, zero);
    let turned = rounded2(vec2<f32>(by_cos.x - by_sin.y, by_sin.x + by_cos.y), zero);
    return 8.0 * rounded2(vec2<f32>(turned.x + foil.z, turned.y), zero);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::item::{emit_baked_model_corners, emit_item_glint_from_base, ItemGlintUv};
    use crate::entity::EntityVertex;
    use mc_assets::{BakedQuad, Vertex};

    fn quad(at: f32, face: Option<Facing>, tint_index: Option<u8>) -> BakedQuad {
        let corner = |k: usize| Vertex {
            pos: [
                at + 0.013 * k as f32,
                0.31 * at,
                0.468_75 + 0.007 * k as f32,
            ],
            uv: [0.312_5 + 0.023 * k as f32 + at, 0.5 - 0.061 * at],
        };
        BakedQuad {
            verts: core::array::from_fn(corner),
            face,
            shade_face: face,
            tint_index,
            shade: false,
        }
    }

    fn model() -> BakedModel {
        let mut model = BakedModel::default();
        for (i, facing) in Facing::VALUES.into_iter().enumerate() {
            let tint = [None, Some(4), Some(1)][i % 3];
            model
                .general_quads
                .push(quad(0.1 * i as f32, Some(facing), tint));
        }
        model.face_quads[0].push(quad(0.9, Some(Facing::Down), Some(1)));
        model
    }

    /// The processor's half of what the shader does with a shape is the corner by corner way, bit
    /// for bit: the order of the corners, their places, normals, colours and foil coordinates.
    #[test]
    fn a_shape_says_what_the_corner_by_corner_way_says() {
        let model = model();
        let mut corners = Vec::new();
        let tints = shape_of(&model, &mut corners).expect("six directions, two tints");
        assert_eq!(tints, [Some(1), Some(4)], "in the order they are met");
        let transform = Mat4::from_translation(Vec3::new(-0.4, 1.3, 2.2))
            * Mat4::from_rotation_x(-1.1)
            * Mat4::from_rotation_y(0.3)
            * Mat4::from_scale(Vec3::new(0.375, 0.375, 0.41));
        let tint = |index: u8| 0x3F_7F_BF ^ (u32::from(index) << 9);
        let mut expected = Vec::new();
        emit_baked_model_corners(&model, transform, &mut expected, tint);
        assert_eq!(corners.len(), expected.len());

        let m = centred(transform);
        // The shader's normals: three axes, the facings below them negated.
        let axes = [Facing::Up, Facing::South, Facing::East].map(|f| facing_normal(m, f));
        let time = 1_730_000_123_456;
        let mut foil = Vec::new();
        emit_item_glint_from_base(&expected, 1, time, &mut foil);
        for (i, (corner, expected)) in corners.iter().zip(&expected).enumerate() {
            let place = {
                let p = corner.pos;
                let mut at = m.x_axis * p[0];
                at = m.y_axis * p[1] + at;
                at = m.z_axis * p[2] + at;
                m.w_axis + at
            };
            assert_eq!(place.truncate().to_array(), expected.pos, "corner {i}");
            assert_eq!(corner.uv, expected.uv);
            let facing = corner.look % 6;
            let axis = axes[(facing / 2) as usize];
            let normal = if facing % 2 == 1 { axis } else { -axis };
            assert_eq!(normal.to_array(), expected.normal, "corner {i}");
            let colour = match corner.look / 6 {
                0 => EntityVertex::WHITE,
                slot => {
                    let index = tints[slot as usize - 1].expect("a slot in use has an index");
                    let rgb = tint(index);
                    [16, 8, 0]
                        .map(|shift| ((rgb >> shift) & 255) as f32 / 255.0)
                        .into_iter()
                        .chain([1.0])
                        .collect::<Vec<_>>()
                        .try_into()
                        .expect("four channels")
                }
            };
            assert_eq!(colour, expected.color, "corner {i}");
            for pass in 0..2 {
                let uv = ItemGlintUv::new(time, pass).apply(corner.uv);
                assert_eq!(uv, foil[pass * corners.len() + i].uv);
            }
        }
    }

    #[test]
    fn what_a_shape_cannot_say_stays_on_the_old_way() {
        let mut out = Vec::new();
        let mut oblique = model();
        oblique.general_quads.push(quad(0.2, None, None));
        assert_eq!(shape_of(&oblique, &mut out), None, "a normal of its own");
        let mut third = model();
        third
            .general_quads
            .push(quad(0.2, Some(Facing::Up), Some(9)));
        assert_eq!(shape_of(&third, &mut out), None, "a third tint");
    }

    #[test]
    fn only_items_with_many_faces_are_kept() {
        let mut model = BakedModel::default();
        for i in 0..=DEFAULT_MIN_FACES {
            assert!(!worth_keeping(&model), "{i} faces");
            model.general_quads.push(quad(0.1, Some(Facing::Up), None));
        }
        assert!(worth_keeping(&model));
    }
}
