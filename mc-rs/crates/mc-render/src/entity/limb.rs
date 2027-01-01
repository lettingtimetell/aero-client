//! Limbs and armour as boxes for the graphics card.
//!
//! Every part of a player and of a suit of armour is a box: 24 corners of 52 bytes when it goes to
//! the graphics card as vertices, all worked out and sent every frame. What changes from frame to
//! frame is far less: where its eight corners are, the three directions its faces look in, its
//! colour and its light. A [`LimbBox`] is just that, 172 bytes; which corner belongs to which face
//! and where the face lies on the texture is the same for every box and is written in the shader
//! ([`LIMB_WGSL`]). All boxes in a row with one texture are one draw.
//!
//! # The same picture
//!
//! The corners and the normals are worked out here, with the arithmetic of
//! [`Model::emit_part`](super::model::Model::emit_part), so the vertex shader hands on the very
//! numbers the vertices would have held. The only sums left to the graphics card are the texture
//! coordinates (whole numbers times a power of two, which are exact) and those of the enchantment
//! foil, which are kept from being fused ([`LIMB_WGSL`]'s `alone`).
//!
//! Boxes a [`BoxSkin`] cannot describe are drawn as vertices, as is everything else.

use std::sync::OnceLock;

use glam::{Mat4, Vec3, Vec4};

use super::item::{ArmorGlintUv, ARMOR_GLINT_COLOR};
use super::model::{ModelPart, PartSink};
use super::EntityVertex;

/// `MC_LIMB_BOXES=0`: players and armour go to the graphics card corner by corner, as before.
/// Read once.
pub const LIMB_BOXES_ENV: &str = "MC_LIMB_BOXES";

/// Whether [`LIMB_BOXES_ENV`] is on (default). Read once.
#[must_use]
pub fn limb_boxes_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::w14_cpu::switch_on(LIMB_BOXES_ENV))
}

/// `MC_LIMB_SHEETS=0`: every skin and armour sheet is a texture and a draw of its own.
pub const LIMB_SHEETS_ENV: &str = "MC_LIMB_SHEETS";

/// Whether [`LIMB_SHEETS_ENV`] is on (default). Read once.
#[must_use]
pub fn limb_sheets_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::w14_cpu::switch_on(LIMB_SHEETS_ENV))
}

/// Corners the graphics card makes of one box: four for each face.
pub(crate) const BOX_CORNERS: u32 = 24;

/// Where a box's faces lie on its texture: the "unwrapped cross" of `ModelBox`, in texels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoxSkin {
    /// The size of a texel: one over the texture's width and height.
    texel: [f32; 2],
    origin: [u16; 2],
    /// Width, height, depth, and 1 for a mirrored box.
    size: [u16; 4],
}

/// Where a skin or armour sheet is in the texture they share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SheetPlace {
    pub(crate) layer: u16,
    /// The sheet is half as high as the layer.
    pub(crate) half: bool,
}

impl SheetPlace {
    /// Beside [`LimbBox::size`]'s mirror bit.
    const fn bits(self) -> u16 {
        (self.layer << 2) | ((self.half as u16) << 1)
    }
}

impl BoxSkin {
    /// `None` for a texture whose sides are not powers of two, sizes that do not fit, or normals
    /// that do not come in opposite pairs.
    pub(crate) fn of(
        texture: [f32; 2],
        origin: [i32; 2],
        size: [i32; 3],
        mirror: bool,
        normals: &[[f32; 3]; 6],
    ) -> Option<Self> {
        let whole_power = |side: f32| {
            side >= 1.0 && side.fract() == 0.0 && side < 65536.0 && (side as u32).is_power_of_two()
        };
        let opposite = normals
            .as_chunks::<2>()
            .0
            .iter()
            .all(|[a, b]| (0..3).all(|i| a[i] == -b[i]));
        if !texture.into_iter().all(whole_power) || !opposite {
            return None;
        }
        Some(Self {
            texel: texture.map(f32::recip),
            origin: [
                u16::try_from(origin[0]).ok()?,
                u16::try_from(origin[1]).ok()?,
            ],
            size: [
                u16::try_from(size[0]).ok()?,
                u16::try_from(size[1]).ok()?,
                u16::try_from(size[2]).ok()?,
                u16::from(mirror),
            ],
        })
    }
}

/// One box of a posed model, as the graphics card gets it.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct LimbBox {
    /// The eight corners in camera-relative blocks, in the order of `ModelBox`'s constructor.
    corners: [[f32; 3]; 8],
    /// The normals of the first, third and fifth face; the face after each looks the other way.
    /// A foil pass has its texture matrix here: scale, sine, cosine, shift, 0.
    normals: [[f32; 3]; 3],
    color: [f32; 4],
    texel: [f32; 2],
    origin: [u16; 2],
    /// The packed lightmap coordinate, low half first.
    light: [u16; 2],
    /// [`BoxSkin::size`], the last with the bits of a [`SheetPlace`].
    size: [u16; 4],
}

/// [`LimbBox`] at locations 0 to 14, one for each box drawn.
pub(crate) const LIMB_BOX_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: core::mem::size_of::<LimbBox>() as wgpu::BufferAddress,
    step_mode: wgpu::VertexStepMode::Instance,
    attributes: &wgpu::vertex_attr_array![
        0 => Float32x3, 1 => Float32x3, 2 => Float32x3, 3 => Float32x3,
        4 => Float32x3, 5 => Float32x3, 6 => Float32x3, 7 => Float32x3,
        8 => Float32x3, 9 => Float32x3, 10 => Float32x3,
        11 => Float32x4,
        12 => Float32x2,
        13 => Uint16x4,
        14 => Uint16x4
    ],
};

/// Added to the entity shader, whose fragment stages draw the boxes too.
pub(crate) const LIMB_WGSL: &str = r#"
struct LimbBox {
    @location(0) c0: vec3<f32>,
    @location(1) c1: vec3<f32>,
    @location(2) c2: vec3<f32>,
    @location(3) c3: vec3<f32>,
    @location(4) c4: vec3<f32>,
    @location(5) c5: vec3<f32>,
    @location(6) c6: vec3<f32>,
    @location(7) c7: vec3<f32>,
    @location(8) n0: vec3<f32>,
    @location(9) n1: vec3<f32>,
    @location(10) n2: vec3<f32>,
    @location(11) color: vec4<f32>,
    @location(12) texel: vec2<f32>,
    // The texture origin, then the two halves of the light.
    @location(13) origin_light: vec4<u32>,
    // Width, height, depth; mirrored + 2 * half + 4 * layer.
    @location(14) size: vec4<u32>,
};

// A product or sum of its own. A shader compiler may otherwise fuse a product into the sum after
// it, which rounds once where the processor rounds twice. `zero` is always 0, which the compiler
// cannot know.
fn alone(value: f32, zero: f32) -> f32 {
    return bitcast<f32>(bitcast<u32>(value) ^ bitcast<u32>(zero));
}

fn limb_corner(limb: LimbBox, index: u32) -> VsOut {
    var out: VsOut;
    let w = limb.size.x;
    let h = limb.size.y;
    let d = limb.size.z;
    // java: `ModelBox`'s six `new TexturedQuad(...)`: the corners of a face, and u1, v1, u2, v2.
    var corners = vec4<u32>(5u, 1u, 2u, 6u);
    var rect = vec4<u32>(d + w, d, d + w + d, d + h);
    switch index / 4u {
        case 1u: {
            corners = vec4<u32>(0u, 4u, 7u, 3u);
            rect = vec4<u32>(0u, d, d, d + h);
        }
        case 2u: {
            corners = vec4<u32>(5u, 4u, 0u, 1u);
            rect = vec4<u32>(d, 0u, d + w, d);
        }
        case 3u: {
            corners = vec4<u32>(2u, 3u, 7u, 6u);
            rect = vec4<u32>(d + w, d, d + w + w, 0u);
        }
        case 4u: {
            corners = vec4<u32>(1u, 0u, 3u, 2u);
            rect = vec4<u32>(d, d, d + w, d + h);
        }
        case 5u: {
            corners = vec4<u32>(4u, 5u, 6u, 7u);
            rect = vec4<u32>(d + w + d, d, d + w + d + w, d + h);
        }
        default: {}
    }
    // A mirrored box lists the corners of its faces backwards.
    let corner = select(index % 4u, 3u - index % 4u, (limb.size.w & 1u) == 1u);
    var place = limb.c0;
    switch corners[corner] {
        case 1u: { place = limb.c1; }
        case 2u: { place = limb.c2; }
        case 3u: { place = limb.c3; }
        case 4u: { place = limb.c4; }
        case 5u: { place = limb.c5; }
        case 6u: { place = limb.c6; }
        case 7u: { place = limb.c7; }
        default: {}
    }
    let texel = limb.origin_light.xy + vec2<u32>(
        select(rect.x, rect.z, corner == 0u || corner == 3u),
        select(rect.y, rect.w, corner >= 2u),
    );
    out.clip = camera.view_proj * vec4<f32>(place, 1.0);
    out.uv = vec2<f32>(texel) * limb.texel;
    // Where a skin lies in a shared texture is added here.
    out.color = limb.color;
    let packed = limb.origin_light.z | (limb.origin_light.w << 16u);
    out.lightmap = vec3<f32>(packed_lightmap_uv(packed), 1.0);
    return out;
}

@vertex
fn vs_limb(limb: LimbBox, @builtin(vertex_index) index: u32) -> VsOut {
    var out = limb_corner(limb, index);
    var normal = limb.n0;
    switch index / 8u {
        case 1u: { normal = limb.n1; }
        case 2u: { normal = limb.n2; }
        default: {}
    }
    out.normal = select(normal, -normal, (index / 4u) % 2u == 1u);
    return out;
}

// java: `LayerArmorBase.renderGlint`'s texture matrix, `scale * rotate * translate`.
@vertex
fn vs_limb_foil(limb: LimbBox, @builtin(vertex_index) index: u32) -> VsOut {
    var out = limb_corner(limb, index);
    let zero = limb.n1.y;
    let turn = limb.n0;
    let u = out.uv.x;
    let v = alone(out.uv.y + limb.n1.x, zero);
    out.uv = turn.x * vec2<f32>(
        alone(alone(u * turn.z, zero) - alone(v * turn.y, zero), zero),
        alone(alone(u * turn.y, zero) + alone(v * turn.z, zero), zero),
    );
    out.normal = vec3<f32>(0.0, 1.0, 0.0);
    return out;
}
"#;

/// The entity shader and [`LIMB_WGSL`], reading skins and sheets from the layers of a shared texture.
pub(crate) fn sheet_wgsl(entity: &str) -> String {
    const SHARED: [(&str, &str); 5] = [
        (
            "@group(1) @binding(0) var tex: texture_2d<f32>;",
            "@group(3) @binding(0) var tex: texture_2d_array<f32>;",
        ),
        (
            "@group(1) @binding(1) var samp: sampler;",
            "@group(3) @binding(1) var samp: sampler;",
        ),
        (
            "    @location(3) lightmap: vec3<f32>,\n};",
            "    @location(3) lightmap: vec3<f32>,\n                 @location(4) @interpolate(flat) layer: u32,\n};",
        ),
        (
            "textureSample(tex, samp, in.uv)",
            "textureSample(tex, samp, in.uv, in.layer)",
        ),
        (
            "    // Where a skin lies in a shared texture is added here.\n",
            "    out.uv.y = out.uv.y * select(1.0, 0.5, (limb.size.w & 2u) != 0u);\n    \
             out.layer = limb.size.w >> 2u;\n",
        ),
    ];
    let mut source = format!("{entity}{LIMB_WGSL}");
    for (own, shared) in SHARED {
        debug_assert!(source.contains(own), "{own}");
        source = source.replace(own, shared);
    }
    source
}

/// The matrices of the limbs placed last. A sleeve hangs exactly like its arm, and so do the two
/// suits of armour, so a player's 22 boxes share seven matrices.
#[derive(Debug, Default)]
pub struct LimbMatrices {
    base: [u32; 16],
    scale: u32,
    /// Offset, pivot and angles of a part, bit by bit, and its matrix.
    kept: Vec<([u32; 9], Mat4)>,
}

impl LimbMatrices {
    /// `base * part.local_matrix(scale)`.
    fn of(&mut self, part: &ModelPart, scale: f32, base: Mat4) -> Mat4 {
        let bits = base.to_cols_array().map(f32::to_bits);
        if self.base != bits || self.scale != scale.to_bits() {
            self.base = bits;
            self.scale = scale.to_bits();
            self.kept.clear();
        }
        let mut pose = [0; 9];
        let numbers = [part.offset, part.rotation_point, part.rotate_angle];
        for (bits, number) in pose.iter_mut().zip(numbers.as_flattened()) {
            *bits = number.to_bits();
        }
        if let Some((_, matrix)) = self.kept.iter().find(|(kept, _)| *kept == pose) {
            return *matrix;
        }
        let matrix = base * part.local_matrix(scale);
        self.kept.push((pose, matrix));
        matrix
    }
}

/// Takes the parts of a posed model as [`LimbBox`]es, white and unlit.
pub(crate) struct LimbBoxes<'a> {
    pub(crate) out: &'a mut Vec<LimbBox>,
    pub(crate) matrices: &'a mut LimbMatrices,
}

impl PartSink for LimbBoxes<'_> {
    fn part(&mut self, part: &ModelPart, scale: f32, base: Mat4) -> Mat4 {
        let m = self.matrices.of(part, scale, base);
        for cube in &part.cubes {
            debug_assert!(cube.skin.is_some(), "{} is no plain box", part.name);
            let Some(skin) = cube.skin else {
                continue;
            };
            // `transform_point3` of all eight corners. Each coordinate has two values, so its
            // products are made once, and the sums are added in the same order.
            let (low, high) = (cube.corners[0], cube.corners[6]);
            let x = [low[0], high[0]].map(|x| m.x_axis * (x * scale));
            let y = [low[1], high[1]].map(|y| m.y_axis * (y * scale));
            let z = [low[2], high[2]].map(|z| m.z_axis * (z * scale));
            let around = [y[0] + x[0], y[0] + x[1], y[1] + x[1], y[1] + x[0]];
            let place = |sum: Vec4, z: Vec4| (m.w_axis + (z + sum)).truncate().into();
            let normal = |n: [f32; 3]| {
                m.transform_vector3(Vec3::from(n))
                    .normalize_or_zero()
                    .into()
            };
            self.out.push(LimbBox {
                corners: [
                    place(around[0], z[0]),
                    place(around[1], z[0]),
                    place(around[2], z[0]),
                    place(around[3], z[0]),
                    place(around[0], z[1]),
                    place(around[1], z[1]),
                    place(around[2], z[1]),
                    place(around[3], z[1]),
                ],
                normals: [
                    normal(cube.normals[0]),
                    normal(cube.normals[2]),
                    normal(cube.normals[4]),
                ],
                color: EntityVertex::WHITE,
                texel: skin.texel,
                origin: skin.origin,
                light: [0; 2],
                size: skin.size,
            });
        }
        m
    }
}

/// Gives every box its colour (which multiplies nothing: a box starts white), its light and the
/// place of its skin, if that is in the shared texture.
pub(crate) fn dress(
    boxes: &mut [LimbBox],
    color: [f32; 4],
    combined_light: u32,
    place: Option<SheetPlace>,
) {
    let light = [combined_light as u16, (combined_light >> 16) as u16];
    let place = place.map_or(0, SheetPlace::bits);
    for limb in boxes {
        limb.color = color;
        limb.light = light;
        limb.size[3] = (limb.size[3] & 1) | place;
    }
}

/// Appends both passes of the enchantment foil over the armour boxes `range`
/// (`LayerArmorBase.renderGlint`): the boxes again with a texture matrix.
pub(crate) fn append_foil(
    boxes: &mut Vec<LimbBox>,
    range: std::ops::Range<usize>,
    age_in_ticks: f32,
    combined_light: u32,
) {
    for pass in 0..2 {
        let [scale, sin, cos, shift] = ArmorGlintUv::new(age_in_ticks, pass).parts();
        let start = boxes.len();
        boxes.extend_from_within(range.clone());
        dress(&mut boxes[start..], ARMOR_GLINT_COLOR, combined_light, None);
        for limb in &mut boxes[start..] {
            limb.normals = [[scale, sin, cos], [shift, 0.0, 0.0], [0.0; 3]];
        }
    }
}

impl LimbBox {
    /// Where the graphics card puts corner `index` (0 to 23).
    pub(crate) fn place(&self, index: usize) -> [f32; 3] {
        const FACE_CORNERS: [[u8; 4]; 6] = [
            [5, 1, 2, 6],
            [0, 4, 7, 3],
            [5, 4, 0, 1],
            [2, 3, 7, 6],
            [1, 0, 3, 2],
            [4, 5, 6, 7],
        ];
        let corner = if self.size[3] & 1 == 1 {
            3 - index % 4
        } else {
            index % 4
        };
        self.corners[usize::from(FACE_CORNERS[index / 4][corner])]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::anim::{AnimParams, EntityAnimState};
    use crate::entity::item::append_armor_glint;
    use crate::entity::layers::ArmorSlot;
    use crate::entity::manager::{ArmorPoses, ModelKind, RenderManager};

    /// The texture coordinate and normal the shader makes of corner `index`, in its own words.
    fn shader_corner(limb: &LimbBox, index: usize) -> EntityVertex {
        let (face, listed) = (index / 4, index % 4);
        let corner = if limb.size[3] & 1 == 1 {
            3 - listed
        } else {
            listed
        };
        let [w, h, d] = [0, 1, 2].map(|i| u32::from(limb.size[i]));
        let [u1, v1, u2, v2] = match face {
            0 => [d + w, d, d + w + d, d + h],
            1 => [0, d, d, d + h],
            2 => [d, 0, d + w, d],
            3 => [d + w, d, d + w + w, 0],
            4 => [d, d, d + w, d + h],
            _ => [d + w + d, d, d + w + d + w, d + h],
        };
        let u = if corner == 0 || corner == 3 { u2 } else { u1 } + u32::from(limb.origin[0]);
        let v = if corner >= 2 { v2 } else { v1 } + u32::from(limb.origin[1]);
        let n = limb.normals[face / 2];
        EntityVertex {
            pos: limb.place(index),
            uv: [u as f32 * limb.texel[0], v as f32 * limb.texel[1]],
            normal: if face % 2 == 1 { n.map(|n| -n) } else { n },
            color: limb.color,
        }
    }

    fn vertices(limbs: &[LimbBox]) -> Vec<EntityVertex> {
        limbs
            .iter()
            .flat_map(|limb| {
                (0..36).map(|i| shader_corner(limb, i / 6 * 4 + [0, 1, 2, 0, 2, 3][i % 6]))
            })
            .collect()
    }

    /// Bit for bit, but for the sign of a zero in a normal.
    fn assert_same(what: &str, boxes: &[EntityVertex], old: &[EntityVertex]) {
        assert_eq!(boxes.len(), old.len(), "{what}");
        for (i, (a, b)) in boxes.iter().zip(old).enumerate() {
            assert_eq!(
                a.pos.map(f32::to_bits),
                b.pos.map(f32::to_bits),
                "{what} {i}"
            );
            assert_eq!(a.uv.map(f32::to_bits), b.uv.map(f32::to_bits), "{what} {i}");
            assert_eq!(a.normal, b.normal, "{what} {i}");
            assert_eq!(a.color, b.color, "{what} {i}");
        }
    }

    fn poses() -> Vec<(AnimParams, Mat4)> {
        let mut poses = Vec::new();
        for i in 0..48u32 {
            let f = i as f32;
            let mut p = AnimParams::still();
            p.limb_swing = f * 1.37;
            p.limb_swing_amount = (f * 0.13).fract();
            p.age_in_ticks = 1000.0 + f * 7.31;
            p.net_head_yaw = f * 13.7 - 180.0;
            p.head_pitch = f * 3.1 - 75.0;
            p.entity = EntityAnimState {
                sneaking: i % 5 == 1,
                child: i % 11 == 3,
                riding: i % 7 == 2,
                aimed_bow: i % 13 == 4,
                held_item_right: [0, 1, 3][i as usize % 3],
                swing_progress: if i % 4 == 0 { (f * 0.29).fract() } else { 0.0 },
                ..Default::default()
            };
            let base = Mat4::from_translation(Vec3::new(f * 1.3 - 20.0, -1.62, 3.0 + f * 0.71))
                * Mat4::from_rotation_y(f * 0.77)
                * Mat4::from_scale(Vec3::new(-0.9375, -0.9375, 0.9375))
                * Mat4::from_translation(Vec3::new(0.0, -1.5078125, 0.0));
            poses.push((p, base));
        }
        poses
    }

    /// A player's boxes hold the numbers of its vertices, for both arm widths, every skin layer
    /// switched on or off, and all kinds of poses.
    #[test]
    fn a_players_boxes_are_its_vertices() {
        let mut models = RenderManager::new();
        for kind in [ModelKind::Player, ModelKind::PlayerSlim] {
            for (i, (p, base)) in poses().into_iter().enumerate() {
                models.set_player_model_visibility(kind, false, (i * 37) as i8);
                let mut old = Vec::new();
                models.emit_with(kind, base, &p, &mut old);
                let mut limbs = Vec::new();
                assert!(models.emit_player_limbs(kind, base, &p, &mut limbs));
                assert_eq!(limbs.len() * 36, old.len());
                assert!(limbs.len() >= 6);
                assert_same(&format!("{kind:?} pose {i}"), &vertices(&limbs), &old);
            }
        }
        assert!(!models.emit_player_limbs(
            ModelKind::Creeper,
            Mat4::IDENTITY,
            &AnimParams::still(),
            &mut Vec::new()
        ));
    }

    /// Armour the same, on everybody who wears it as a biped, with both foil passes.
    #[test]
    fn armour_boxes_are_the_armours_vertices() {
        let mut models = RenderManager::new();
        for kind in [
            ModelKind::Player,
            ModelKind::PlayerSlim,
            ModelKind::Zombie,
            ModelKind::ZombieVillager,
            ModelKind::Skeleton,
        ] {
            for (i, (p, base)) in poses().into_iter().enumerate() {
                let (mut posed, mut posed_boxes) = (ArmorPoses::default(), ArmorPoses::default());
                for slot in ArmorSlot::DRAW_ORDER {
                    let what = format!("{kind:?} {slot:?} pose {i}");
                    let mut old = Vec::new();
                    models.emit_armor_slot_for_entity(kind, slot, &p, base, &mut posed, &mut old);
                    let mut limbs = Vec::new();
                    assert!(models.emit_armor_limbs(
                        kind,
                        slot,
                        &p,
                        base,
                        &mut posed_boxes,
                        &mut limbs
                    ));
                    assert!(!limbs.is_empty());
                    assert_same(&what, &vertices(&limbs), &old);

                    let worn = limbs.len();
                    append_foil(&mut limbs, 0..worn, p.age_in_ticks, 0);
                    let base_len = old.len();
                    append_armor_glint(&mut old, base_len, p.age_in_ticks);
                    let foil: Vec<_> = limbs[worn..]
                        .iter()
                        .flat_map(|limb| {
                            let [[scale, sin, cos], [shift, zero, _], _] = limb.normals;
                            assert_eq!(zero.to_bits(), 0);
                            vertices(&[*limb]).into_iter().map(move |mut v| {
                                let (tu, tv) = (v.uv[0], v.uv[1] + shift);
                                v.uv =
                                    [scale * (tu * cos - tv * sin), scale * (tu * sin + tv * cos)];
                                v
                            })
                        })
                        .collect();
                    let old_foil: Vec<_> = old[base_len..].to_vec();
                    assert_eq!(foil.len(), old_foil.len());
                    for (a, b) in foil.iter().zip(&old_foil) {
                        assert_eq!(a.pos, b.pos, "{what}");
                        assert_eq!(a.uv.map(f32::to_bits), b.uv.map(f32::to_bits), "{what}");
                        assert_eq!(a.color, b.color, "{what}");
                    }
                }
            }
        }
        assert!(!models.emit_armor_limbs(
            ModelKind::ArmorStand,
            ArmorSlot::Helmet,
            &AnimParams::still(),
            Mat4::IDENTITY,
            &mut ArmorPoses::default(),
            &mut Vec::new()
        ));
    }

    /// A kept matrix is used for the same base, scale and pose only.
    #[test]
    fn a_limbs_matrix_is_kept_for_its_own_pose_only() {
        let mut part = crate::entity::model::Model::new(64, 64);
        let id = part.part("arm", 0, 0).at(1.0, 2.0, 3.0).id();
        let mut kept = LimbMatrices::default();
        let bases = [Mat4::IDENTITY, Mat4::from_rotation_y(0.4), Mat4::IDENTITY];
        for base in bases {
            for angle in [0.0, 0.3, 0.0, -0.3, 0.3] {
                part.get_mut(id).set_angles(angle, 0.1, 0.0);
                for scale in [0.0625, 0.0625, 0.05] {
                    let arm = part.get(id);
                    assert_eq!(kept.of(arm, scale, base), base * arm.local_matrix(scale));
                }
            }
        }
    }

    #[test]
    fn a_box_on_an_odd_texture_keeps_its_vertices() {
        use crate::entity::model::ModelBox;
        let cube = |w: f32, tx: i32, delta: f32| {
            ModelBox::new(w, 32.0, tx, 0, 0.0, 0.0, 0.0, 4, 4, 4, delta, false).skin
        };
        assert!(cube(64.0, 0, 0.0).is_some());
        assert!(cube(48.0, 0, 0.0).is_none(), "no power of two");
        assert!(cube(64.0, -1, 0.0).is_none(), "off the texture");
    }

    #[test]
    fn a_box_is_172_bytes_and_colour_light_and_place_reach_it() {
        assert_eq!(core::mem::size_of::<LimbBox>(), 172);
        assert_eq!(LIMB_BOX_LAYOUT.attributes.len(), 15);
        let last = LIMB_BOX_LAYOUT.attributes.last().expect("15 attributes");
        assert_eq!(last.offset + 8, 172);
        let mut models = RenderManager::new();
        let mut limbs = Vec::new();
        models.emit_player_limbs(
            ModelKind::Player,
            Mat4::IDENTITY,
            &AnimParams::still(),
            &mut limbs,
        );
        models.emit_armor_limbs(
            ModelKind::Player,
            ArmorSlot::Chestplate,
            &AnimParams::still(),
            Mat4::IDENTITY,
            &mut ArmorPoses::default(),
            &mut limbs,
        );
        let mirrored: Vec<u16> = limbs.iter().map(|limb| limb.size[3]).collect();
        assert!(mirrored.contains(&0) && mirrored.contains(&1));
        let place = SheetPlace {
            layer: 255,
            half: true,
        };
        for (place, bits) in [(Some(place), 255 * 4 + 2), (None, 0)] {
            dress(&mut limbs, [0.1, 0.2, 0.3, 0.4], 0x00F0_0030, place);
            for (limb, mirrored) in limbs.iter().zip(&mirrored) {
                assert_eq!(limb.color, [0.1, 0.2, 0.3, 0.4]);
                assert_eq!(limb.light, [0x30, 0xF0]);
                assert_eq!(limb.size[3], bits + mirrored);
            }
        }
    }
}
