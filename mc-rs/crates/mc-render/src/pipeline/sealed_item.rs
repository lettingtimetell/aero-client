//! Item Renderer's "Sealed edges": the item in your hand drawn as a closed mesh, which closes the
//! hairline cracks along its edges.
//!
//! # Where the cracks come from
//!
//! A flat item (`ItemModelGenerator`) is one 16x16 front and back plane whose outline comes from
//! the alpha test alone, plus side walls placed on that outline. The rasteriser decides where a
//! wall ends, the planes' interpolated UVs decide where the alpha test starts discarding, and the
//! two disagree by a fraction of a pixel. Where a plane discards a pixel that is really inside an
//! opaque texel, the view ray enters the item's slab, whose every surface faces away and is
//! culled: a see-through pinhole. In a row they make a dotted hairline, brightest against the sky.
//!
//! # What this does
//!
//! With the option on, the flat held item is re-baked as one small box per solid texel (front,
//! back, and a side wherever a frame of its sprite leaves the neighbour empty; see
//! [`mc_assets::model::bake_generated_layer_closed`]). The outline is then geometry, and
//! neighbouring boxes share their corners exactly, so the rays that slipped between the
//! alpha-tested planes and the walls now hit a face. It is drawn with the same pipeline, texture
//! and foil as vanilla's model; only the vertex list differs.
//!
//! What it does not change, or changes on purpose:
//! * The outline is where the geometry is rather than where the alpha test cut it, so it may gain
//!   or lose a pixel at the steps of a diagonal edge, and a boundary between two colours may move
//!   by a pixel.
//! * The item is one texel thick: at a steep angle, a one-texel pocket inside its outline (the
//!   bow has some) can still show a sliver of what is behind it.
//! * Only the item in your own hand is sealed. Items on the ground, in frames, held by other
//!   players and in the GUI keep vanilla's model.
//!
//! # Cost
//!
//! A sealed item has more quads than vanilla's (about 50 at any size): 248 for a 16x16 sword,
//! about 850 at 32x32, and one box per texel beyond (an HD pack's 512x512 sword would be about
//! 175,000). The held item's vertices are rebuilt every frame, for vanilla's model too, so a model
//! whose closed mesh would pass [`MAX_SEALED_QUADS`] keeps vanilla's mesh. The closed mesh is
//! built when an item is first held and kept for the [`CACHED_MODELS`] most recently held
//! models ([`SealedCache`]), so switching back to an item, or a bow drawing through its stages,
//! does not build it again.

use std::rc::Rc;

use mc_assets::model::{bake_generated_layer_closed, sprite_frames_at_uv, BakedModel};

use super::old_item_edges::{copy_rect, generated_layers};

/// The most quads a sealed held item may have, its layers together: 12,288 vertices a frame,
/// 36,864 with the enchantment glint. Every vanilla item fits at 16x16 and at 32x32 (the largest
/// at 32x32, the cake, has 1,632), few do at 64x64 and none at 128x128. A model past it keeps
/// vanilla's mesh.
pub const MAX_SEALED_QUADS: usize = 2048;

/// How many held models keep their sealed copy in a [`SealedCache`]: a hotbar's nine, a bow's
/// four pull stages, a fishing rod's two, and one more.
pub const CACHED_MODELS: usize = 16;

/// The closed-mesh copy of a flat held item, or `None` to keep the vanilla model (a GUI-3D
/// block, not a `builtin/generated` model, a sprite that is not where its UVs say in `atlas`, or
/// a closed mesh past [`MAX_SEALED_QUADS`]).
///
/// `atlas` is the item atlas's level-0 RGBA8 bytes, `width` x `height` texels. An animated
/// sprite's other frames come from the installed sprite, so every frame's outline is sealed.
#[must_use]
pub fn sealed_model(
    model: &BakedModel,
    atlas: &[u8],
    width: u32,
    height: u32,
) -> Option<BakedModel> {
    let layers = generated_layers(model, atlas, width, height)?;
    let mut budget = MAX_SEALED_QUADS;
    let mut out = Vec::new();
    for layer in &layers {
        let (w, h) = (layer.rect.2, layer.rect.3);
        let current = copy_rect(atlas, width, layer.rect);
        let mut frames: Vec<&[u8]> = vec![&current];
        if let Some((more, frame_w, frame_h)) = sprite_frames_at_uv(&layer.uv) {
            if (frame_w, frame_h) == (w, h) {
                frames.extend(more);
            }
        }
        let quads = bake_generated_layer_closed(layer.tint, &frames, w, h, layer.uv, budget)?;
        budget -= quads.len();
        out.extend(quads);
    }
    let mut sealed = model.clone();
    sealed.general_quads = out;
    Some(sealed)
}

/// The sealed copies of the most recently held models, least recently used first. Holding an
/// item builds its copy once; switching back to it, or a bow drawing through its stages, finds it
/// here. A new atlas, or the option going off, empties it.
#[derive(Default)]
pub(super) struct SealedCache {
    /// `(held model, its sealed copy)`; a `None` copy keeps the vanilla mesh.
    entries: Vec<(BakedModel, Option<Rc<BakedModel>>)>,
}

impl SealedCache {
    /// The sealed copy of `model`: the kept one, or else `build`'s, which is then kept in place of
    /// the least recently used past [`CACHED_MODELS`].
    pub(super) fn get_or_insert_with(
        &mut self,
        model: &BakedModel,
        build: impl FnOnce() -> Option<BakedModel>,
    ) -> Option<Rc<BakedModel>> {
        if let Some(at) = self
            .entries
            .iter()
            .position(|(held, _)| same_model(held, model))
        {
            let entry = self.entries.remove(at);
            let sealed = entry.1.clone();
            self.entries.push(entry);
            return sealed;
        }
        let sealed = build().map(Rc::new);
        if self.entries.len() >= CACHED_MODELS {
            self.entries.remove(0);
        }
        self.entries.push((model.clone(), sealed.clone()));
        sealed
    }

    /// Drop every kept copy.
    pub(super) fn clear(&mut self) {
        self.entries = Vec::new();
    }

    /// How many models are kept.
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is kept.
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Whether two baked models are the same, field for field and quad for quad.
fn same_model(a: &BakedModel, b: &BakedModel) -> bool {
    a.general_quads == b.general_quads
        && a.face_quads == b.face_quads
        && a.transforms == b.transforms
        && a.gui_3d == b.gui_3d
        && a.ambient_occlusion == b.ambient_occlusion
        && a.particle_uv == b.particle_uv
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Mat4;
    use mc_assets::model::bake_generated_layer_17;
    use mc_assets::sprite::UvRect;
    use mc_math::Facing;

    fn atlas_with(texels: &[(u32, u32, u8)]) -> Vec<u8> {
        let mut atlas = vec![0u8; 16 * 16 * 4];
        for &(x, y, a) in texels {
            atlas[((y * 16 + x) * 4) as usize..][..4].copy_from_slice(&[90, 160, 220, a]);
        }
        atlas
    }

    fn uv_at(x: u32, y: u32) -> UvRect {
        UvRect {
            min_u: x as f32 / 16.0,
            max_u: (x + 4) as f32 / 16.0,
            min_v: y as f32 / 16.0,
            max_v: (y + 4) as f32 / 16.0,
        }
    }

    fn model_for(atlas: &[u8], x: u32, y: u32) -> BakedModel {
        let uv = uv_at(x, y);
        BakedModel {
            general_quads: bake_generated_layer_17(
                0,
                &copy_rect(atlas, 16, (x, y, 4, 4)),
                4,
                4,
                uv,
            ),
            ambient_occlusion: false,
            gui_3d: false,
            particle_uv: Some(uv),
            ..BakedModel::default()
        }
    }

    #[test]
    fn every_solid_texel_becomes_a_closed_box() {
        // Two solid texels side by side and a faint one (alpha 10, discarded when drawn).
        let atlas = atlas_with(&[(5, 5, 255), (6, 5, 255), (5, 6, 10)]);
        let model = model_for(&atlas, 4, 4);
        let sealed = sealed_model(&model, &atlas, 16, 16).expect("flat item seals");
        // Per texel: front + back; walls: 3 each (the shared side has none), 10 quads.
        assert_eq!(sealed.general_quads.len(), 10);
        let count = |f: Facing| {
            sealed
                .general_quads
                .iter()
                .filter(|q| q.face == Some(f))
                .count()
        };
        assert_eq!(count(Facing::North), 2);
        assert_eq!(count(Facing::South), 2);
        assert_eq!(count(Facing::Up), 2);
        assert_eq!(count(Facing::Down), 2);
        assert_eq!(count(Facing::East) + count(Facing::West), 2);
        // Every edge of the mesh is shared by exactly two quads: watertight.
        let key = |p: [f32; 3]| p.map(f32::to_bits);
        let mut edges = std::collections::HashMap::new();
        for quad in &sealed.general_quads {
            for i in 0..4 {
                let (a, b) = (key(quad.verts[i].pos), key(quad.verts[(i + 1) % 4].pos));
                let edge = if a < b { (a, b) } else { (b, a) };
                *edges.entry(edge).or_insert(0) += 1;
            }
        }
        assert!(edges.values().all(|&n| n == 2), "open edges: {edges:?}");
        // Every face samples inside its own texel.
        let uv = uv_at(4, 4);
        for quad in &sealed.general_quads {
            let u = quad.verts.iter().map(|v| v.uv[0]).sum::<f32>() / 4.0;
            let v = quad.verts.iter().map(|v| v.uv[1]).sum::<f32>() / 4.0;
            let tx = ((u - uv.min_u) * 16.0).floor();
            let ty = ((v - uv.min_v) * 16.0).floor();
            assert!(ty == 1.0 && (tx == 1.0 || tx == 2.0), "{tx},{ty}");
        }
    }

    #[test]
    fn blocks_and_odd_models_are_left_alone() {
        let atlas = atlas_with(&[(5, 5, 255)]);
        let mut model = model_for(&atlas, 4, 4);
        model.gui_3d = true;
        assert!(sealed_model(&model, &atlas, 16, 16).is_none());
        assert!(sealed_model(&BakedModel::default(), &atlas, 16, 16).is_none());
        let model = model_for(&atlas, 4, 4);
        assert!(sealed_model(&model, &atlas[..64], 16, 16).is_none());
    }

    /// An HD resource pack's held item: what is drawn each frame stays bounded at any sprite size.
    /// Up to the budget the item is sealed; past it, it keeps vanilla's model, whose quad count
    /// does not grow with the sprite.
    #[test]
    fn hd_items_stay_within_the_quad_budget() {
        // A 16x16 diagonal blade, three texels wide, nearest-upscaled as HD packs ship one.
        let blade = |x: u32, y: u32| (x + y).abs_diff(15) <= 1 && (1..15).contains(&x);
        for (size, sealed_expected) in [(16u32, true), (32, true), (128, false), (512, false)] {
            let k = size / 16;
            let mut atlas = vec![0u8; (size * size * 4) as usize];
            for y in 0..size {
                for x in 0..size {
                    if blade(x / k, y / k) {
                        let at = ((y * size + x) * 4) as usize;
                        atlas[at..at + 4].copy_from_slice(&[200, 200, 210, 255]);
                    }
                }
            }
            let model = BakedModel {
                general_quads: bake_generated_layer_17(0, &atlas, size, size, UvRect::FULL),
                ambient_occlusion: false,
                gui_3d: false,
                particle_uv: Some(UvRect::FULL),
                ..BakedModel::default()
            };
            let sealed = sealed_model(&model, &atlas, size, size);
            assert_eq!(sealed.is_some(), sealed_expected, "{size}x{size}");
            let drawn = sealed.as_ref().unwrap_or(&model);
            // The vertices one frame emits for the held item and its enchantment glint.
            let (mut base, mut glint) = (Vec::new(), Vec::new());
            crate::entity::item::emit_baked_model_tinted(drawn, Mat4::IDENTITY, &mut base, |_| {
                0xFF_FFFF
            });
            crate::entity::item::emit_baked_model_glint(drawn, Mat4::IDENTITY, 0, &mut glint);
            let quads = drawn.general_quads.len();
            eprintln!(
                "{size}x{size}: {quads} quads, {} vertices a frame, {} with the glint",
                base.len(),
                base.len() + glint.len()
            );
            assert!(quads <= MAX_SEALED_QUADS, "{size}x{size}: {quads} quads");
            assert!(base.len() <= MAX_SEALED_QUADS * 6, "{size}x{size}");
            assert!(
                base.len() + glint.len() <= MAX_SEALED_QUADS * 18,
                "{size}x{size}"
            );
            if !sealed_expected {
                // Vanilla's model: its spans do not multiply with the upscale.
                assert!(
                    quads < 100,
                    "{size}x{size}: vanilla's model has {quads} quads"
                );
            }
        }
    }

    /// A kept copy is found again by an equal model and shared, not rebuilt; the least recently
    /// held model is the one dropped.
    #[test]
    fn the_cache_builds_each_model_once_and_keeps_the_most_recent() {
        let atlas = atlas_with(&[(5, 5, 255), (6, 5, 255)]);
        let model = |x: u32| model_for(&atlas, x, 4);
        let builds = std::cell::Cell::new(0);
        let get = |cache: &mut SealedCache, m: &BakedModel| {
            cache.get_or_insert_with(m, || {
                builds.set(builds.get() + 1);
                sealed_model(m, &atlas, 16, 16)
            })
        };
        let mut cache = SealedCache::default();
        let first = get(&mut cache, &model(4)).expect("seals");
        let _ = get(&mut cache, &model(0));
        // An equal model (a fresh copy, as the client latches one) finds the kept copy.
        let again = get(&mut cache, &model(4)).expect("kept");
        assert!(Rc::ptr_eq(&first, &again));
        assert_eq!((cache.len(), builds.get()), (2, 2));
        // A model that keeps vanilla's mesh is remembered as such.
        let mut block = model(8);
        block.gui_3d = true;
        assert!(get(&mut cache, &block).is_none());
        assert!(get(&mut cache, &block).is_none());
        assert_eq!((cache.len(), builds.get()), (3, 3));

        // Past `CACHED_MODELS`, the least recently used model goes. model(0) is now the least
        // recently used (model(4) was asked for after it).
        for scale in 0..CACHED_MODELS - 3 {
            let mut other = model(4);
            other.transforms.first_person.scale[0] = 2.0 + scale as f32;
            let _ = get(&mut cache, &other);
        }
        assert_eq!(cache.len(), CACHED_MODELS);
        let _ = get(&mut cache, &model(12));
        assert_eq!(cache.len(), CACHED_MODELS);
        let before = builds.get();
        let _ = get(&mut cache, &model(4));
        assert_eq!(builds.get(), before, "model(4) was kept");
        let _ = get(&mut cache, &model(0));
        assert_eq!(builds.get(), before + 1, "model(0) was dropped");
        cache.clear();
        assert!(cache.is_empty());
    }
}
