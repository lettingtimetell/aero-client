//! The GPU half: the pipelines, the buffers and the draws of a rebuilt list.

use std::ops::Range;

use mc_render::Gpu;

use super::list::{FractionalList, RunKind, TextureFacts, QUAD_BYTES};
use crate::widget::draw::{DrawBatch, DrawList, UiBlend, UiCull, UiTexture, UiVertex};
use crate::widget::gpu::{blend_state_for, write_mask_for};

/// Bytes per vertex of the triangles' depth, of a texture rectangle and of a model coordinate.
const DEPTH_BYTES: usize = 4;
const RECT_BYTES: usize = 16;
const BASE_BYTES: usize = 8;

/// Round a vertex or instance count up to the capacity a buffer for it is made with.
fn capacity_for(count: usize) -> usize {
    count.next_power_of_two().max(256)
}

/// A vertex buffer that grows with what it is given.
#[derive(Debug)]
struct Stream {
    label: &'static str,
    buffer: wgpu::Buffer,
    capacity: usize,
}

impl Stream {
    fn new(gpu: &Gpu, label: &'static str, capacity: usize) -> Self {
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: capacity as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            label,
            buffer,
            capacity,
        }
    }

    /// Upload one `N`-byte chunk per item, through the frame's staging memory.
    fn upload<const N: usize, T>(&mut self, gpu: &Gpu, items: &[T], bytes: impl Fn(&T) -> [u8; N]) {
        if items.is_empty() {
            return;
        }
        let size = items.len() * N;
        if size > self.capacity {
            *self = Self::new(gpu, self.label, capacity_for(items.len()) * N);
        }
        gpu.write_buffer_staged_with(&self.buffer, 0, size as u64, |out| {
            let (chunks, _) = out.into_chunks::<N>();
            for (chunk, item) in chunks.into_iter().zip(items) {
                chunk.write(bytes(item));
            }
        });
    }
}

/// The little-endian bytes of `N / 4` words.
fn le_bytes<const N: usize>(words: impl IntoIterator<Item = u32>) -> [u8; N] {
    let mut out = [0u8; N];
    for (bytes, word) in out.chunks_exact_mut(4).zip(words) {
        bytes.copy_from_slice(&word.to_le_bytes());
    }
    out
}

/// The layouts and choices [`FractionalUi::new`] takes from the renderer it belongs to.
pub(crate) struct FractionalParts<'a> {
    pub uniform_layout: &'a wgpu::BindGroupLayout,
    pub texture_layout: &'a wgpu::BindGroupLayout,
    pub attach_depth: bool,
}

/// GPU resources for drawing a [`FractionalList`]. Built ahead of the frames that need them
/// ([`crate::widget::UiPhase::prewarm_fractional_scales`]), or in the first one.
#[derive(Debug)]
pub(crate) struct FractionalUi {
    list: FractionalList,
    view: wgpu::Buffer,
    view_group: wgpu::BindGroup,
    /// Alpha, unblended text, inverting, the text selection's two passes.
    quad_pipelines: [wgpu::RenderPipeline; 5],
    /// Item models: culled and two-sided, each without and with the alpha test.
    item_pipelines: [wgpu::RenderPipeline; 4],
    /// The foil over them: culled and two-sided.
    foil_pipelines: [wgpu::RenderPipeline; 2],
    quads: Stream,
    vertices: Stream,
    depths: Stream,
    rects: Stream,
    others: Stream,
    base_uvs: Stream,
}

impl FractionalUi {
    pub fn new(gpu: &Gpu, parts: &FractionalParts<'_>) -> Self {
        let device = &gpu.device;
        let view_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mc-ui fractional view layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let view = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mc-ui fractional view"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let view_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mc-ui fractional view"),
            layout: &view_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: view.as_entire_binding(),
            }],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("mc-ui fractional"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });
        let layout = |label: &'static str, groups: &[Option<&wgpu::BindGroupLayout>]| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: groups,
                immediate_size: 0,
            })
        };
        let quad_layout = layout(
            "mc-ui fractional quads",
            &[Some(&view_layout), Some(parts.texture_layout)],
        );
        let item_layout = layout(
            "mc-ui fractional items",
            &[Some(parts.uniform_layout), Some(parts.texture_layout)],
        );
        let foil_layout = layout(
            "mc-ui fractional foil",
            &[
                Some(parts.uniform_layout),
                Some(parts.texture_layout),
                Some(parts.texture_layout),
            ],
        );

        struct Kind<'a> {
            label: &'static str,
            layout: &'a wgpu::PipelineLayout,
            vertex: &'static str,
            fragment: &'static str,
            blend: wgpu::BlendState,
            mask: wgpu::ColorWrites,
            cull: Option<wgpu::Face>,
            depth_write: bool,
            depth_compare: wgpu::CompareFunction,
        }
        let instances = [Some(wgpu::VertexBufferLayout {
            array_stride: QUAD_BYTES as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &wgpu::vertex_attr_array![
                0 => Float32x4, 1 => Float32x4, 2 => Uint32x4, 3 => Uint32
            ],
        })];
        let stream = |stride: usize, attributes: &'static [wgpu::VertexAttribute]| {
            Some(wgpu::VertexBufferLayout {
                array_stride: stride as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes,
            })
        };
        const VERTEX: [wgpu::VertexAttribute; 3] =
            wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32x4];
        const DEPTH: [wgpu::VertexAttribute; 1] = wgpu::vertex_attr_array![3 => Float32];
        const RECT: [wgpu::VertexAttribute; 1] = wgpu::vertex_attr_array![4 => Float32x4];
        const OTHER: [wgpu::VertexAttribute; 1] = wgpu::vertex_attr_array![5 => Float32x4];
        const BASE: [wgpu::VertexAttribute; 1] = wgpu::vertex_attr_array![6 => Float32x2];
        let triangles = [
            stream(UiVertex::SIZE, &VERTEX),
            stream(DEPTH_BYTES, &DEPTH),
            stream(RECT_BYTES, &RECT),
            stream(RECT_BYTES, &OTHER),
            stream(BASE_BYTES, &BASE),
        ];
        let pipeline = |kind: &Kind<'_>, quads: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(kind.label),
                layout: Some(kind.layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(kind.vertex),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: if quads {
                        &instances[..]
                    } else {
                        &triangles[..]
                    },
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(kind.fragment),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: gpu.config.format,
                        blend: Some(kind.blend),
                        write_mask: kind.mask,
                    })],
                }),
                primitive: wgpu::PrimitiveState {
                    topology: if quads {
                        wgpu::PrimitiveTopology::TriangleStrip
                    } else {
                        wgpu::PrimitiveTopology::TriangleList
                    },
                    cull_mode: kind.cull,
                    ..wgpu::PrimitiveState::default()
                },
                depth_stencil: parts.attach_depth.then(|| wgpu::DepthStencilState {
                    format: mc_render::DEPTH_FORMAT,
                    depth_write_enabled: Some(kind.depth_write),
                    depth_compare: Some(kind.depth_compare),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState {
                    count: gpu.sample_count(),
                    ..wgpu::MultisampleState::default()
                },
                multiview_mask: None,
                cache: None,
            })
        };
        let quad_pipelines = [
            // Vanilla's blend-off text blends the share of the pixel its texels landed on.
            (UiBlend::Alpha, UiBlend::Alpha, "fs_alpha"),
            (UiBlend::Disabled, UiBlend::Alpha, "fs_unblended"),
            (UiBlend::Invert, UiBlend::Invert, "fs_invert"),
            (UiBlend::XorComplement, UiBlend::XorComplement, "fs_flat"),
            (UiBlend::Xor, UiBlend::Xor, "fs_flat"),
        ]
        .map(|(blend, equation, fragment)| {
            pipeline(
                &Kind {
                    label: "mc-ui fractional quads",
                    layout: &quad_layout,
                    vertex: "vs_quad",
                    fragment,
                    blend: blend_state_for(equation),
                    mask: write_mask_for(blend),
                    // The builder culls.
                    cull: None,
                    depth_write: false,
                    depth_compare: wgpu::CompareFunction::Always,
                },
                true,
            )
        });
        let item_pipelines = [
            (Some(wgpu::Face::Back), "fs_item"),
            (None, "fs_item"),
            (Some(wgpu::Face::Back), "fs_item_tested"),
            (None, "fs_item_tested"),
        ]
        .map(|(cull, fragment)| {
            pipeline(
                &Kind {
                    label: "mc-ui fractional items",
                    layout: &item_layout,
                    vertex: "vs_item",
                    fragment,
                    blend: blend_state_for(UiBlend::Alpha),
                    mask: wgpu::ColorWrites::ALL,
                    cull,
                    depth_write: true,
                    depth_compare: wgpu::CompareFunction::LessEqual,
                },
                false,
            )
        });
        let foil_pipelines = [Some(wgpu::Face::Back), None].map(|cull| {
            pipeline(
                &Kind {
                    label: "mc-ui fractional foil",
                    layout: &foil_layout,
                    vertex: "vs_item",
                    fragment: "fs_foil",
                    blend: blend_state_for(UiBlend::Glint),
                    mask: wgpu::ColorWrites::ALL,
                    cull,
                    depth_write: false,
                    depth_compare: wgpu::CompareFunction::Equal,
                },
                false,
            )
        });

        let start = capacity_for(0);
        Self {
            list: FractionalList::default(),
            view,
            view_group,
            quad_pipelines,
            item_pipelines,
            foil_pipelines,
            quads: Stream::new(gpu, "mc-ui fractional quads", start * QUAD_BYTES),
            vertices: Stream::new(gpu, "mc-ui fractional vertices", start * UiVertex::SIZE),
            depths: Stream::new(gpu, "mc-ui fractional depths", start * DEPTH_BYTES),
            rects: Stream::new(gpu, "mc-ui fractional rects", start * RECT_BYTES),
            others: Stream::new(gpu, "mc-ui fractional layers", start * RECT_BYTES),
            base_uvs: Stream::new(gpu, "mc-ui fractional models", start * BASE_BYTES),
        }
    }

    /// The target's size in pixels.
    pub fn set_view(&self, gpu: &Gpu, (width, height): (i32, i32)) {
        let (width, height) = (width.max(1) as f32, height.max(1) as f32);
        let words = [width, height, 2.0 / width, 2.0 / height].map(f32::to_bits);
        gpu.queue
            .write_buffer(&self.view, 0, &le_bytes::<16>(words));
    }

    /// Rebuild `list` for `scale` and upload it. Returns the bytes uploaded.
    pub fn upload(
        &mut self,
        gpu: &Gpu,
        list: &DrawList,
        scale: f64,
        split: Option<usize>,
        facts: impl Fn(&UiTexture) -> TextureFacts,
    ) -> usize {
        self.list.build(list, scale, split, facts);
        let built = &self.list;
        self.quads
            .upload(gpu, &built.quads, |quad| le_bytes::<QUAD_BYTES>(*quad));
        self.vertices
            .upload(gpu, &built.vertices, UiVertex::to_le_bytes);
        self.depths
            .upload(gpu, &built.depths, |depth| depth.to_le_bytes());
        let rect_bytes = |rect: &[f32; 4]| le_bytes::<RECT_BYTES>(rect.map(f32::to_bits));
        self.rects.upload(gpu, &built.rects, rect_bytes);
        self.others.upload(gpu, &built.others, rect_bytes);
        self.base_uvs.upload(gpu, &built.base_uvs, |uv| {
            le_bytes::<BASE_BYTES>(uv.map(f32::to_bits))
        });
        built.quads.len() * QUAD_BYTES
            + built.vertices.len() * (UiVertex::SIZE + DEPTH_BYTES + 2 * RECT_BYTES + BASE_BYTES)
    }

    /// Record the uploaded list's draws, in order: those that came from the source vertices
    /// `vertices`. `pipeline` is a batch's ordinary pipeline, `texture` its bind group,
    /// `projection` the ordinary pipelines' group 0. Returns the number of draw calls.
    pub fn draw<'a>(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        list: &DrawList,
        vertices: &Range<usize>,
        projection: &wgpu::BindGroup,
        pipeline: impl Fn(&DrawBatch) -> &'a wgpu::RenderPipeline,
        texture: impl Fn(&DrawBatch) -> &'a wgpu::BindGroup,
    ) -> u64 {
        let batches = list.batches();
        let mut calls = 0;
        let mut quads_bound = None;
        let mut bound: Option<&wgpu::RenderPipeline> = None;
        for run in &self.list.runs {
            if run.range.is_empty() || !vertices.contains(&run.source.start) {
                continue;
            }
            let Some(batch) = batches.get(run.batch) else {
                continue;
            };
            let two_sided = usize::from(batch.cull == UiCull::None);
            let chosen = match run.kind {
                RunKind::Quads => match batch.blend {
                    UiBlend::Alpha | UiBlend::Glint => &self.quad_pipelines[0],
                    UiBlend::Disabled => &self.quad_pipelines[1],
                    UiBlend::Invert => &self.quad_pipelines[2],
                    UiBlend::XorComplement => &self.quad_pipelines[3],
                    UiBlend::Xor => &self.quad_pipelines[4],
                },
                RunKind::Triangles => pipeline(batch),
                RunKind::Items => {
                    &self.item_pipelines[2 * usize::from(batch.alpha_test) + two_sided]
                }
                RunKind::Foil { .. } => &self.foil_pipelines[two_sided],
            };
            if !bound.is_some_and(|bound| std::ptr::eq(bound, chosen)) {
                pass.set_pipeline(chosen);
                bound = Some(chosen);
            }
            let quads = run.kind == RunKind::Quads;
            if quads_bound != Some(quads) {
                quads_bound = Some(quads);
                if quads {
                    pass.set_bind_group(0, &self.view_group, &[]);
                    pass.set_vertex_buffer(0, self.quads.buffer.slice(..));
                } else {
                    pass.set_bind_group(0, projection, &[]);
                    pass.set_vertex_buffer(0, self.vertices.buffer.slice(..));
                    pass.set_vertex_buffer(1, self.depths.buffer.slice(..));
                    pass.set_vertex_buffer(2, self.rects.buffer.slice(..));
                    pass.set_vertex_buffer(3, self.others.buffer.slice(..));
                    pass.set_vertex_buffer(4, self.base_uvs.buffer.slice(..));
                }
            }
            pass.set_bind_group(1, texture(batch), &[]);
            if let RunKind::Foil { base } = run.kind {
                pass.set_bind_group(2, texture(&batches[base]), &[]);
            }
            if quads {
                pass.draw(0..4, run.range.clone());
            } else {
                pass.draw(run.range.clone(), 0..1);
            }
            calls += 1;
        }
        calls
    }
}
