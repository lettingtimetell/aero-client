//! Players and armour as boxes ([`crate::entity::limb`]) among the entity batches.
//!
//! A run of boxes is a batch like any other: it stands in the same list, so everything is drawn in
//! the order it was pushed in, with the same texture, fragment stage, blending and depth test.

use std::ops::Range;

use super::limb_sheets::{boots_leave_the_waist_free, LimbSheets};
use super::{make_entity_pipeline, DrawBatch, EntityPhase, LayerBlend, TextureId, ENTITY_WGSL};
use crate::context::Gpu;
use crate::entity::layers::ArmorSlot;
use crate::entity::limb::{
    append_foil, dress, limb_sheets_enabled, sheet_wgsl, LimbBox, SheetPlace, BOX_CORNERS,
    LIMB_BOX_LAYOUT, LIMB_WGSL,
};
use crate::entity::render::layer_combined_light;
use crate::shared_parts::{PipelineKey, PipelineMaker};

/// Vertex buffer slot of the boxes: after the vertices and their light.
pub(super) const SLOT: u32 = 2;
/// Indices of one box: two triangles for each of its faces, as the shared quad indices have them.
pub(super) const BOX_INDICES: u32 = BOX_CORNERS / 4 * 6;

/// The states a player's or armour's boxes are drawn in: with a skin or an armour sheet, and as
/// the enchantment foil, whose boxes carry a texture matrix instead of normals.
const SKINNED: [LayerBlend; 4] = [
    LayerBlend::Opaque,
    LayerBlend::LivingHurt,
    LayerBlend::Ghost,
    LayerBlend::LivingHurtGhost,
];
const FOIL: [LayerBlend; 2] = [LayerBlend::Glint, LayerBlend::LivingHurtGlint];

fn at(blends: &[LayerBlend], blend: LayerBlend) -> Option<usize> {
    blends.iter().position(|&known| known == blend)
}

/// What was made for the boxes while loading.
pub(super) struct LimbPipelines {
    skinned: [wgpu::RenderPipeline; SKINNED.len()],
    foil: [wgpu::RenderPipeline; FOIL.len()],
    /// `skinned` for the shared texture; `None` with `MC_LIMB_SHEETS=0`.
    sheets: Option<[wgpu::RenderPipeline; SKINNED.len()]>,
}

/// The pipelines of the boxes, shared by every phase.
pub(super) fn pipelines(
    maker: &PipelineMaker,
    camera: &wgpu::BindGroupLayout,
    texture_layout: &wgpu::BindGroupLayout,
    lightmap_layout: &wgpu::BindGroupLayout,
) -> LimbPipelines {
    // The first three as every entity pipeline has them, so that changing between them disturbs
    // none of the bind groups.
    let common = [Some(camera), Some(texture_layout), Some(lightmap_layout)];
    let layout = |label, groups: &[Option<&wgpu::BindGroupLayout>]| {
        maker
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: groups,
                immediate_size: 0,
            })
    };
    let make = |label, layout: &wgpu::PipelineLayout, source: &str, entry: &str, blend| {
        let key = PipelineKey {
            label,
            variant: blend as usize,
            format: maker.format,
            samples: maker.samples,
            depth: true,
        };
        maker.pipeline(key, || {
            let buffers = [None, None, Some(LIMB_BOX_LAYOUT)];
            let shader = maker.shader(label, source);
            make_entity_pipeline(maker, layout, &shader, entry, &buffers, blend)
        })
    };
    let label = "mc-render entity limb boxes";
    let (own, source) = (layout(label, &common), format!("{ENTITY_WGSL}{LIMB_WGSL}"));
    let skinned = SKINNED.map(|blend| make(label, &own, &source, "vs_limb", blend));
    let foil = FOIL.map(|blend| make(label, &own, &source, "vs_limb_foil", blend));
    let sheets = limb_sheets_enabled().then(|| {
        let label = "mc-render entity limb sheets";
        let sheets = LimbSheets::layout(&maker.device);
        let groups = [common[0], common[1], common[2], Some(&sheets)];
        let (own, source) = (layout(label, &groups), sheet_wgsl(ENTITY_WGSL));
        SKINNED.map(|blend| make(label, &own, &source, "vs_limb", blend))
    });
    LimbPipelines {
        skinned,
        foil,
        sheets,
    }
}

#[derive(Default)]
pub(super) struct LimbBatches {
    /// This frame's boxes; the batches with `limbs` set say which belong together.
    pub(super) boxes: Vec<LimbBox>,
    pipelines: Option<LimbPipelines>,
    sheets: Option<LimbSheets>,
    /// Drawn as vertices all the same ([`EntityPhase::rest_limb_boxes`]).
    resting: bool,
    buffer: Option<wgpu::Buffer>,
    capacity: u64,
    uploaded: usize,
}

impl LimbBatches {
    pub(super) fn begin(&mut self) {
        self.boxes.clear();
        if let Some(sheets) = &mut self.sheets {
            sheets.begin();
        }
    }

    /// Quads the shared indices must reach for one box.
    pub(super) fn most_faces(&self) -> u32 {
        if self.boxes.is_empty() {
            0
        } else {
            BOX_CORNERS / 4
        }
    }

    pub(super) const fn capacity_bytes(&self) -> u64 {
        self.capacity
    }

    pub(super) fn upload(&mut self, gpu: &Gpu) {
        self.uploaded = self.boxes.len();
        if self.boxes.is_empty() {
            return;
        }
        let bytes: &[u8] = bytemuck::cast_slice(&self.boxes);
        let needed = bytes.len() as u64;
        if self.capacity < needed || self.buffer.is_none() {
            self.capacity = needed.next_power_of_two().max(4096);
            self.buffer = Some(gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("mc-render entity limb boxes"),
                size: self.capacity,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        if let Some(buffer) = &self.buffer {
            gpu.write_buffer_staged(buffer, 0, bytes);
        }
    }

    /// This frame's boxes on the graphics card, if there are any.
    pub(super) fn drawable(&self) -> Option<(&Self, &wgpu::Buffer)> {
        if self.uploaded == 0 || self.uploaded != self.boxes.len() {
            return None;
        }
        Some((self, self.buffer.as_ref()?))
    }

    pub(super) fn pipeline(
        &self,
        blend: LayerBlend,
        sheets: bool,
    ) -> Option<&wgpu::RenderPipeline> {
        let made = self.pipelines.as_ref()?;
        if sheets {
            return made.sheets.as_ref()?.get(at(&SKINNED, blend)?);
        }
        match at(&FOIL, blend) {
            Some(foil) => made.foil.get(foil),
            None => made.skinned.get(at(&SKINNED, blend)?),
        }
    }

    /// The texture the skins share.
    pub(super) fn sheets(&self) -> Option<&wgpu::BindGroup> {
        self.sheets.as_ref().map(|sheets| &sheets.bind_group)
    }

    /// Where the `logical`th vertex of a batch starting at box `start` is.
    pub(super) fn vertex_position(&self, start: u32, logical: usize) -> [f32; 3] {
        let faces = BOX_INDICES as usize;
        let corner = logical % faces;
        self.boxes[start as usize + logical / faces]
            .place(corner / 6 * 4 + [0, 1, 2, 0, 2, 3][corner % 6])
    }
}

impl EntityPhase {
    /// Builds what [`Self::push_limbs`] needs. Called once, while the client loads: the first
    /// player in view must not wait for it.
    pub fn prepare_limb_boxes(&mut self, gpu: &Gpu) {
        if self.limbs.pipelines.is_some() {
            return;
        }
        self.limbs.sheets = limb_sheets_enabled().then(|| LimbSheets::new(gpu, &self.sampler));
        self.limbs.pipelines = Some(pipelines(
            &gpu.pipeline_maker(),
            gpu.camera_layout(),
            &self.texture_layout,
            &self.lightmap_layout,
        ));
    }

    /// Whether [`Self::push_limbs`] draws: its pipelines are built, and the overlays keep their
    /// place in the order of the draws.
    #[must_use]
    pub fn takes_limb_boxes(&self) -> bool {
        self.limbs.pipelines.is_some() && !self.limbs.resting && !self.defer_overlays
    }

    /// Whether [`Self::takes_limb_boxes`] declines although everything is built, to compare the
    /// two ways of drawing.
    pub fn rest_limb_boxes(&mut self, resting: bool) {
        self.limbs.resting = resting;
    }

    /// [`Self::push_blended_lit`] for boxes: `add` appends them, and they get `color` and the
    /// light here. Answers which they are, for [`Self::push_limbs_again`] and
    /// [`Self::push_limb_foil`].
    pub fn push_limbs(
        &mut self,
        gpu: &Gpu,
        texture: &str,
        blend: LayerBlend,
        combined_light: u32,
        color: [f32; 4],
        add: impl FnOnce(&mut Vec<LimbBox>),
    ) -> Range<usize> {
        debug_assert!(at(&SKINNED, blend).is_some(), "{blend:?}");
        let light = layer_combined_light(texture, blend, combined_light);
        let texture = self.batch_texture_id(texture);
        let place = self.sheet_place(gpu, texture);
        let start = self.limbs.boxes.len();
        add(&mut self.limbs.boxes);
        let end = self.limbs.boxes.len();
        dress(&mut self.limbs.boxes[start..], color, light, place);
        self.append_limb_batch(texture, blend, light, start, place.is_some());
        start..end
    }

    /// `boxes` once more, with another texture and colour.
    pub fn push_limbs_again(
        &mut self,
        gpu: &Gpu,
        texture: &str,
        blend: LayerBlend,
        combined_light: u32,
        color: [f32; 4],
        boxes: Range<usize>,
    ) {
        self.push_limbs(gpu, texture, blend, combined_light, color, |all| {
            all.extend_from_within(boxes);
        });
    }

    /// Both passes of the enchantment foil over `boxes`.
    pub fn push_limb_foil(
        &mut self,
        texture: &str,
        blend: LayerBlend,
        combined_light: u32,
        boxes: Range<usize>,
        age_in_ticks: f32,
    ) {
        debug_assert!(at(&FOIL, blend).is_some(), "{blend:?}");
        let start = self.limbs.boxes.len();
        let light = layer_combined_light(texture, blend, combined_light);
        append_foil(&mut self.limbs.boxes, boxes, age_in_ticks, light);
        let texture = self.batch_texture_id(texture);
        self.append_limb_batch(texture, blend, light, start, false);
    }

    /// Whether the foil of the pieces already drawn has to be drawn before `slot`'s piece.
    ///
    /// Foil is drawn where the depth is its piece's. A piece that comes later hides it or lies
    /// behind it, whichever is drawn first, so the foil of a whole suit can wait for its last
    /// piece and be one draw. Only where a later piece lies in the very plane of an earlier one
    /// would the foil then shine on the wrong piece:
    ///
    /// * the sides of the helmet and of the chestplate, while the head looks straight ahead;
    /// * the lower edge of the chestplate and the top of the boots, which reach to the hip but
    ///   have nothing on their `sheets` there, except in a pack that draws them as trousers.
    ///
    /// The leggings are thinner than the rest and share no plane with it.
    #[must_use]
    pub fn foil_goes_first<'a>(
        &self,
        slot: ArmorSlot,
        net_head_yaw: f32,
        sheets: impl IntoIterator<Item = &'a str>,
    ) -> bool {
        if self.limbs.sheets.is_none() {
            // The pieces are draws of their own anyway.
            return true;
        }
        match slot {
            ArmorSlot::Helmet | ArmorSlot::Leggings => false,
            // Two degrees and more leave a line of a pixel or so where the planes cross.
            ArmorSlot::Chestplate => net_head_yaw.to_radians().sin().abs() < 0.035,
            ArmorSlot::Boots => !sheets.into_iter().all(|sheet| {
                self.texture_entry(sheet)
                    .is_some_and(boots_leave_the_waist_free)
            }),
        }
    }

    /// The place of a texture among the shared ones.
    fn sheet_place(&mut self, gpu: &Gpu, texture: TextureId) -> Option<SheetPlace> {
        let sheets = self.limbs.sheets.as_mut()?;
        let entry = self.texture_slots.get(texture.index())?.as_ref()?;
        if self.limbs.boxes.is_empty() {
            sheets.make_room(gpu);
        }
        sheets.place(gpu, entry, self.anaglyph)
    }

    /// Boxes queued this frame.
    #[must_use]
    pub fn limb_box_count(&self) -> usize {
        self.limbs.boxes.len()
    }

    /// The boxes from `start` on, as a batch or as the end of the last one.
    fn append_limb_batch(
        &mut self,
        texture: TextureId,
        blend: LayerBlend,
        combined_light: u32,
        start: usize,
        sheets: bool,
    ) {
        let end = self.limbs.boxes.len();
        if start == end {
            return;
        }
        self.fused_open = false;
        match self.batches.last_mut() {
            Some(last)
                if last.limbs
                    && last.sheets == sheets
                    && (sheets || last.texture == texture)
                    && last.blend == blend
                    && last.end as usize == start =>
            {
                last.end = end as u32;
            }
            _ => self.batches.push(DrawBatch {
                texture,
                blend,
                combined_light,
                start: start as u32,
                end: end as u32,
                indexed: false,
                limbs: true,
                sheets,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limb_box_shaders_validate() {
        for source in [format!("{ENTITY_WGSL}{LIMB_WGSL}"), sheet_wgsl(ENTITY_WGSL)] {
            let module = wgpu::naga::front::wgsl::parse_str(&source)
                .unwrap_or_else(|error| panic!("{}", error.emit_to_string(&source)));
            wgpu::naga::valid::Validator::new(
                wgpu::naga::valid::ValidationFlags::all(),
                wgpu::naga::valid::Capabilities::empty(),
            )
            .validate(&module)
            .unwrap_or_else(|error| panic!("{}", error.emit_to_string(&source)));
            for entry in ["vs_limb", "vs_limb_foil"] {
                assert!(module.entry_points.iter().any(|e| e.name == entry));
            }
        }
    }
}
