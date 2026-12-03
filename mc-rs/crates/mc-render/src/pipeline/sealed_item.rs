//! Item Renderer's "Seal item edges" (option id `item_renderer.seal_edges`): the held item drawn
//! as a closed mesh, so no hairline cracks show along its edges.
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
//! With the option on, the flat held item is re-baked once, when it changes, as one small box per
//! solid texel (front, back, and a side toward each empty neighbour; see
//! [`mc_assets::model::bake_generated_layer_closed`]). Every outline is then geometry, and
//! neighbouring boxes share their corners exactly, so there is nothing to see through. It is drawn
//! with the same pipeline, texture and foil as vanilla's model; only the vertex list differs. Items
//! on the ground, in frames and in the GUI keep vanilla's model.

use mc_assets::model::{bake_generated_layer_closed, sprite_frames_at_uv, BakedModel, BakedQuad};
use mc_math::Facing;

use super::old_item_edges::{copy_rect, sprite_rect};

/// The closed-mesh copy of a flat held item, or `None` to keep the vanilla model (a GUI-3D
/// block, not a `builtin/generated` model, or the sprite is not where its UVs say in `atlas`).
///
/// `atlas` is the item atlas's level-0 RGBA8 bytes, `width` x `height` texels. An animated
/// sprite's other frames come from the installed sprite, so a texel solid in any frame is sealed.
#[must_use]
pub fn sealed_model(
    model: &BakedModel,
    atlas: &[u8],
    width: u32,
    height: u32,
) -> Option<BakedModel> {
    if model.gui_3d || model.face_quads.iter().any(|quads| !quads.is_empty()) {
        return None;
    }
    if atlas.len() < (width as usize) * (height as usize) * 4 || width == 0 || height == 0 {
        return None;
    }
    let quads = &model.general_quads;
    // `ItemModelGenerator` emits, per layer: the north core quad, the south core quad, then the
    // edge quads (up/down/east/west only). So every north quad starts a layer.
    let starts: Vec<usize> = quads
        .iter()
        .enumerate()
        .filter(|(_, quad)| quad.face == Some(Facing::North))
        .map(|(index, _)| index)
        .collect();
    if starts.first() != Some(&0) {
        return None;
    }
    let mut out: Vec<BakedQuad> = Vec::new();
    for (layer, &start) in starts.iter().enumerate() {
        let end = starts.get(layer + 1).copied().unwrap_or(quads.len());
        let south = quads[start..end]
            .get(1)
            .filter(|q| q.face == Some(Facing::South))?;
        let (rect, uv) = sprite_rect(south, width, height)?;
        let current = copy_rect(atlas, width, rect);
        let mut frames: Vec<&[u8]> = vec![&current];
        if let Some((more, w, h)) = sprite_frames_at_uv(&uv) {
            if (w, h) == (rect.2, rect.3) {
                frames.extend(more);
            }
        }
        let layer_index = south.tint_index.map_or(-1, i32::from);
        out.extend(bake_generated_layer_closed(
            layer_index,
            &frames,
            rect.2,
            rect.3,
            uv,
        ));
    }
    let mut sealed = model.clone();
    sealed.general_quads = out;
    Some(sealed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_assets::model::bake_generated_layer_17;
    use mc_assets::sprite::UvRect;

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
}
