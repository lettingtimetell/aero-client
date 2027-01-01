//! The player's own held item, drawn from a shape the graphics card keeps
//! ([`crate::entity::item_shape`]).
//!
//! A frame sends the item's matrix, the foil's two texture matrices and one lit colour for each
//! look a corner can have, about 400 bytes, instead of every corner of the item and of both foil
//! passes. The corners are uploaded when another item is held.
//!
//! This is for the items [`worth_keeping`]: with sharp resource packs all of them, with the
//! default textures the closed meshes of [`super::sealed_item`].

use super::*;
use crate::entity::item::{ItemGlintUv, ITEM_GLINT_COLOR};
use crate::entity::item_shape::{
    centred, facing_normal, shape_of, worth_keeping, ShapeTints, ShapeVertex, FOIL_PASSES, LOOKS,
    SHAPE_VERTEX_LAYOUT, SHAPE_WGSL,
};
use mc_math::Facing;

/// Added to [`FIRST_PERSON_WGSL`]: `hand.transform` and the fragment shaders are the hand's own.
const HAND_SHAPE_WGSL: &str = r#"
struct HandItem {
    // The columns of the item's own matrix.
    x: vec4<f32>,
    y: vec4<f32>,
    z: vec4<f32>,
    w: vec4<f32>,
    foil: array<vec4<f32>, 2>,
    foil_color: vec4<f32>,
    // The lit colour of every look: six facings in white, then in each of the two tints.
    colors: array<vec4<f32>, 18>,
    zero: vec4<u32>,
};
@group(1) @binding(1) var<uniform> item: HandItem;

fn hand_corner(corner: vec3<f32>) -> vec4<f32> {
    let pos = shape_place(
        item.x.xyz,
        item.y.xyz,
        item.z.xyz,
        item.w.xyz,
        corner,
        item.zero.x,
    );
    let camera_anchor = camera.frame.x * 0.0;
    return hand.transform * vec4<f32>(pos, 1.0) + vec4<f32>(0.0, 0.0, 0.0, camera_anchor);
}

@vertex
fn vs_shape(
    @location(0) corner: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) look: u32,
) -> VsOut {
    var out: VsOut;
    out.clip = hand_corner(corner);
    out.uv = uv;
    out.color = item.colors[look];
    return out;
}

@vertex
fn vs_shape_foil(
    @location(0) corner: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) look: u32,
    @builtin(instance_index) foil_pass: u32,
) -> VsOut {
    var out: VsOut;
    out.clip = hand_corner(corner);
    out.uv = shape_foil_uv(uv, item.foil[foil_pass].xyz, item.zero.x);
    out.color = item.foil_color;
    return out;
}
"#;

/// `HandItem` in [`HAND_SHAPE_WGSL`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct HandItem {
    columns: [[f32; 4]; 4],
    foil: [[f32; 4]; FOIL_PASSES as usize],
    foil_color: [f32; 4],
    colors: [[f32; 4]; LOOKS],
    zero: [u32; 4],
}

/// Which of the latched item's meshes a shape was made from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HandMesh {
    Vanilla,
    OldEdges,
    Sealed,
}

/// One held item's worth of state: the kept shape and this frame's uniform.
pub(super) struct HandShape {
    pipelines: Option<HandShapePipelines>,
    uniform_write: crate::context::ChangedWrite,
    /// What `corners` was made from; `None` after the latched item or the atlas changed.
    made_from: Option<HandMesh>,
    corners: Vec<ShapeVertex>,
    /// The colours of the kept shape; `None`: the item cannot be drawn as a shape.
    tints: Option<ShapeTints>,
    scratch: Vec<ShapeVertex>,
    /// `corners` on the graphics card; `None` while they are not there yet.
    buffer: Option<wgpu::Buffer>,
    /// The item is drawn from the shape this frame, and so is its foil.
    drawn: bool,
    foil: bool,
    /// One corner of each look, unlit until [`Self::light`].
    looks: [EntityVertex; LOOKS],
    item: HandItem,
}

struct HandShapePipelines {
    shader: wgpu::ShaderModule,
    layout: wgpu::PipelineLayout,
    base: wgpu::RenderPipeline,
    foil: wgpu::RenderPipeline,
    /// The base without blending, for 1.7's item edges. Made when first needed.
    solid: Option<wgpu::RenderPipeline>,
    uniform: wgpu::Buffer,
    group: wgpu::BindGroup,
}

impl HandShapePipelines {
    /// `hand`: the uniform with the hand's projection.
    fn new(gpu: &Gpu, texture_layout: &wgpu::BindGroupLayout, hand: &wgpu::Buffer) -> Self {
        let shader = gpu
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("first-person item shape"),
                source: wgpu::ShaderSource::Wgsl(hand_shape_shader().into()),
            });
        let entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let transforms = gpu
            .device
            .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("first-person item shape"),
                entries: &[entry(0), entry(1)],
            });
        let layout = gpu
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("first-person item shape"),
                bind_group_layouts: &[
                    Some(gpu.camera_layout()),
                    Some(&transforms),
                    Some(texture_layout),
                ],
                immediate_size: 0,
            });
        let uniform = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("first-person item shape"),
            size: core::mem::size_of::<HandItem>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("first-person item shape"),
            layout: &transforms,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: hand.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: uniform.as_entire_binding(),
                },
            ],
        });
        let base = make_shape_pipeline(gpu, &layout, &shader, HandShapePass::Base);
        let foil = make_shape_pipeline(gpu, &layout, &shader, HandShapePass::Foil);
        Self {
            shader,
            layout,
            base,
            foil,
            solid: None,
            uniform,
            group,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HandShapePass {
    Base,
    Solid,
    Foil,
}

/// The state of the held item's own pipelines with back-face culling, reading a shape.
fn make_shape_pipeline(
    gpu: &Gpu,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    pass: HandShapePass,
) -> wgpu::RenderPipeline {
    let (label, vertex, fragment) = match pass {
        HandShapePass::Base => ("first-person item shape", "vs_shape", "fs"),
        HandShapePass::Solid => ("first-person item shape (solid)", "vs_shape", "fs_solid"),
        HandShapePass::Foil => ("first-person item shape glint", "vs_shape_foil", "fs_glint"),
    };
    let foil = pass == HandShapePass::Foil;
    make_first_person_pipeline_from(
        gpu,
        layout,
        shader,
        label,
        (vertex, SHAPE_VERTEX_LAYOUT),
        fragment,
        if foil {
            first_person_glint_blend_state()
        } else {
            first_person_blend_state()
        },
        !foil,
        if foil {
            wgpu::CompareFunction::Equal
        } else {
            wgpu::CompareFunction::LessEqual
        },
        Some(wgpu::Face::Back),
    )
}

fn hand_shape_shader() -> String {
    format!("{FIRST_PERSON_WGSL}{SHAPE_WGSL}{HAND_SHAPE_WGSL}")
}

impl HandShape {
    pub(super) fn new(
        gpu: &Gpu,
        texture_layout: &wgpu::BindGroupLayout,
        hand: &wgpu::Buffer,
    ) -> Self {
        Self {
            pipelines: crate::w14_cpu::switch_on(crate::entity::item_shape::ITEM_SHAPES_ENV)
                .then(|| HandShapePipelines::new(gpu, texture_layout, hand)),
            uniform_write: crate::context::ChangedWrite::default(),
            made_from: None,
            corners: Vec::new(),
            tints: None,
            scratch: Vec::new(),
            buffer: None,
            drawn: false,
            foil: false,
            looks: [EntityVertex::default(); LOOKS],
            item: bytemuck::Zeroable::zeroed(),
        }
    }

    /// The latched item, its meshes or the atlas changed.
    pub(super) fn forget(&mut self) {
        self.made_from = None;
    }

    /// Nothing is drawn from a shape this frame, until [`Self::pose`] says so.
    pub(super) fn begin(&mut self) {
        self.drawn = false;
        self.foil = false;
    }

    /// Draw `model` (the latched item's `mesh`) under `model_transform` from its shape, with the
    /// foil at `glint_time_ms`. `false`: draw it corner by corner.
    pub(super) fn pose(
        &mut self,
        model: &BakedModel,
        mesh: HandMesh,
        model_transform: Mat4,
        tint: impl Fn(u8) -> u32,
        glint_time_ms: Option<u64>,
    ) -> bool {
        if self.pipelines.is_none() || !worth_keeping(model) {
            return false;
        }
        if self.made_from != Some(mesh) {
            self.tints = shape_of(model, &mut self.scratch);
            if self.scratch != self.corners {
                std::mem::swap(&mut self.scratch, &mut self.corners);
                self.buffer = None;
            }
            self.made_from = Some(mesh);
        }
        let Some(tints) = self.tints else {
            return false;
        };

        let m = centred(model_transform);
        for (i, look) in self.looks.iter_mut().enumerate() {
            let colour = match i / 6 {
                0 => None,
                slot => tints[slot - 1],
            };
            *look = EntityVertex {
                normal: facing_normal(m, Facing::VALUES[i % 6]).into(),
                color: colour.map_or(EntityVertex::WHITE, |index| {
                    crate::entity::item::rgb_to_color(tint(index))
                }),
                ..EntityVertex::default()
            };
        }
        apply_gl_rescale_normals(model_transform, &mut self.looks);
        self.item.columns = m.to_cols_array_2d();
        if let Some(time) = glint_time_ms {
            for (pass, foil) in self.item.foil.iter_mut().enumerate() {
                let [sin, cos, shift] = ItemGlintUv::new(time, pass).matrix();
                *foil = [sin, cos, shift, 0.0];
            }
            self.foil = true;
        }
        self.drawn = true;
        true
    }

    /// Light the looks as the hand's other vertices are lit.
    pub(super) fn light(&mut self, lights: [Vec3; 2], lightmap: [f32; 3]) {
        if !self.drawn {
            return;
        }
        light_hand_vertices(&mut self.looks, lights, lightmap);
        self.item.colors = self.looks.map(|look| look.color);
        self.item.foil_color = ITEM_GLINT_COLOR;
        for (channel, light) in self.item.foil_color.iter_mut().zip(lightmap) {
            *channel *= light;
        }
    }

    /// Whether the item is drawn from its shape this frame.
    pub(super) const fn drawn(&self) -> bool {
        self.drawn
    }

    /// Faces of the kept shape.
    pub(super) fn faces(&self) -> u32 {
        (self.corners.len() / 4) as u32
    }

    /// Upload what this frame's draw reads.
    pub(super) fn prepare(&mut self, gpu: &Gpu, solid: bool) {
        let Some(pipelines) = self.pipelines.as_mut().filter(|_| self.drawn) else {
            return;
        };
        if self.buffer.is_none() {
            // A new buffer for every item: the previous frame may still read the last one.
            let corners: &[u8] = bytemuck::cast_slice(&self.corners);
            let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("first-person item shape corners"),
                size: corners.len() as wgpu::BufferAddress,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            gpu.write_buffer_staged(&buffer, 0, corners);
            self.buffer = Some(buffer);
        }
        self.uniform_write
            .write_for_frame(gpu, &pipelines.uniform, bytemuck::bytes_of(&self.item));
        if solid && pipelines.solid.is_none() {
            pipelines.solid = Some(make_shape_pipeline(
                gpu,
                &pipelines.layout,
                &pipelines.shader,
                HandShapePass::Solid,
            ));
        }
    }

    /// Draw the item, then its foil. `indices`: the two triangles of at least [`Self::faces`]
    /// faces.
    pub(super) fn record(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        indices: &wgpu::Buffer,
        texture: &wgpu::BindGroup,
        glint: &wgpu::BindGroup,
        solid: bool,
    ) {
        let (Some(pipelines), Some(corners)) = (&self.pipelines, &self.buffer) else {
            return;
        };
        let base = pipelines.solid.as_ref().filter(|_| solid);
        pass.set_pipeline(base.unwrap_or(&pipelines.base));
        pass.set_bind_group(1, &pipelines.group, &[]);
        pass.set_bind_group(2, texture, &[]);
        pass.set_vertex_buffer(0, corners.slice(..));
        pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..self.faces() * 6, 0, 0..1);
        if self.foil {
            pass.set_pipeline(&pipelines.foil);
            pass.set_bind_group(2, glint, &[]);
            pass.draw_indexed(0..self.faces() * 6, 0, 0..FOIL_PASSES);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hand_shape_shader_validates_and_matches_the_uniform() {
        let source = hand_shape_shader();
        let module = wgpu::naga::front::wgsl::parse_str(&source)
            .unwrap_or_else(|error| panic!("{}", error.emit_to_string(&source)));
        wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap_or_else(|error| panic!("{}", error.emit_to_string(&source)));
        let span = module
            .types
            .iter()
            .find(|(_, ty)| ty.name.as_deref() == Some("HandItem"))
            .map(|(_, ty)| ty.inner.size(module.to_ctx()))
            .expect("the uniform's struct");
        assert_eq!(span as usize, core::mem::size_of::<HandItem>());
    }
}
