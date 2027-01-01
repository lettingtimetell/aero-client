//! The Sky Train scene's textures, pipelines and passes.

use wgpu::util::DeviceExt as _;

use super::cabin::{CabinVertex, LIGHT_WIDTH};
use super::mesh::{Mesh, WorldVertex};
use super::pictures::{MOBS, NOISE};
use super::world::{Contents, Place, Puff, MAX_CLOUDS, MAX_MODELS};
use super::{FrameUniform, Prepared};
use crate::loading_scene::build::Card;
use crate::loading_scene::SCENE_FORMAT;
use crate::Gpu;

const HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const MSAA: u32 = 4;
const BLOOM_LEVELS: usize = 6;
/// The sky that glass and water mirror.
const SKY_MAP: (u32, u32) = (512, 256);

/// The part of the vertex buffer that holds a model.
#[derive(Debug, Clone, Copy)]
struct Part {
    first_vertex: i32,
    opaque: u32,
    glass: u32,
}

struct Targets {
    size: (u32, u32),
    colour_ms: wgpu::TextureView,
    depth_ms: wgpu::TextureView,
    colour: wgpu::TextureView,
    mirror: wgpu::TextureView,
    mirror_depth: wgpu::TextureView,
    bloom: Vec<wgpu::TextureView>,
    g_depth: wgpu::BindGroup,
    g_first: wgpu::BindGroup,
    g_down: Vec<wgpu::BindGroup>,
    g_up: Vec<wgpu::BindGroup>,
    g_final: wgpu::BindGroup,
    /// The finished picture at the scene's own size, where the finish is done that small.
    small: Option<(wgpu::TextureView, wgpu::BindGroup)>,
}

/// Everything on the graphics card. Drop it to free it.
pub struct Resources {
    uniform: wgpu::Buffer,
    frame_group: wgpu::BindGroup,
    /// The same without the mirrored sky, for drawing that.
    sky_map_group: wgpu::BindGroup,
    sky_map: wgpu::TextureView,
    sky_map_ready: bool,
    depth_layout: wgpu::BindGroupLayout,
    input_layout: wgpu::BindGroupLayout,
    world_vertices: wgpu::Buffer,
    world_indices: wgpu::Buffer,
    parts: Vec<Part>,
    cabin_vertices: wgpu::Buffer,
    cabin_indices: u32,
    places: wgpu::Buffer,
    puffs: wgpu::Buffer,
    pipes: Pipelines,
    targets: Option<Targets>,
}

struct Pipelines {
    cabin: wgpu::RenderPipeline,
    mirror: wgpu::RenderPipeline,
    world: wgpu::RenderPipeline,
    water: wgpu::RenderPipeline,
    sky: wgpu::RenderPipeline,
    glass: wgpu::RenderPipeline,
    clouds: wgpu::RenderPipeline,
    mist: wgpu::RenderPipeline,
    sky_map: wgpu::RenderPipeline,
    bloom_first: wgpu::RenderPipeline,
    bloom_down: wgpu::RenderPipeline,
    bloom_up: wgpu::RenderPipeline,
    finish: wgpu::RenderPipeline,
    /// Scales the finished picture up, where the finish is done at the scene's own size.
    enlarge: Option<wgpu::RenderPipeline>,
}

fn texture(
    device: &wgpu::Device,
    label: &str,
    size: (u32, u32),
    format: wgpu::TextureFormat,
    (samples, mips, layers): (u32, u32, u32),
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size.0.max(1),
            height: size.1.max(1),
            depth_or_array_layers: layers,
        },
        mip_level_count: mips,
        sample_count: samples,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

/// A sampled RGBA8 texture with its data: `layers[layer][mip]`.
fn picture(
    card: &Card,
    label: &str,
    size: (u32, u32),
    srgb: bool,
    layers: &[Vec<Vec<u8>>],
) -> wgpu::Texture {
    let format = if srgb {
        wgpu::TextureFormat::Rgba8UnormSrgb
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    };
    let mips = layers.first().map_or(1, Vec::len) as u32;
    let usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
    let made = texture(
        &card.device,
        label,
        size,
        format,
        (1, mips, layers.len().max(1) as u32),
        usage,
    );
    for (z, chain) in layers.iter().enumerate() {
        for (mip, data) in chain.iter().enumerate() {
            let (w, h) = ((size.0 >> mip).max(1), (size.1 >> mip).max(1));
            if data.len() != (w * h * 4) as usize {
                continue;
            }
            card.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &made,
                    mip_level: mip as u32,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: 0,
                        z: z as u32,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w * 4),
                    rows_per_image: Some(h),
                },
                wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
        }
    }
    made
}

fn view(t: &wgpu::Texture) -> wgpu::TextureView {
    t.create_view(&wgpu::TextureViewDescriptor::default())
}

fn colour_pass<'e>(
    enc: &'e mut wgpu::CommandEncoder,
    label: &str,
    (target, resolve): (&wgpu::TextureView, Option<&wgpu::TextureView>),
    clear: Option<wgpu::Color>,
    depth: Option<(&wgpu::TextureView, bool)>,
) -> wgpu::RenderPass<'e> {
    enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: resolve,
            ops: wgpu::Operations {
                load: clear.map_or(wgpu::LoadOp::Load, wgpu::LoadOp::Clear),
                store: if resolve.is_some() {
                    wgpu::StoreOp::Discard
                } else {
                    wgpu::StoreOp::Store
                },
            },
        })],
        depth_stencil_attachment: depth.map(|(view, write)| {
            wgpu::RenderPassDepthStencilAttachment {
                view,
                depth_ops: write.then_some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }
        }),
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

fn layout(
    stride: usize,
    step_mode: wgpu::VertexStepMode,
    attributes: &[wgpu::VertexAttribute],
) -> Option<wgpu::VertexBufferLayout<'_>> {
    Some(wgpu::VertexBufferLayout {
        array_stride: stride as u64,
        step_mode,
        attributes,
    })
}

/// What tells one pipeline from another.
#[derive(Clone, Copy)]
struct Recipe<'a> {
    label: &'a str,
    layout: &'a wgpu::PipelineLayout,
    vs: &'a str,
    fs: &'a str,
    buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>],
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
    /// Write the alpha channel too (what is nearer than the window's pane).
    alpha: bool,
    samples: u32,
    /// Whether it writes depth and how it tests it.
    depth: Option<(bool, wgpu::CompareFunction)>,
    cull: bool,
    cutout: bool,
}

fn pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    r: &Recipe<'_>,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(r.label),
        layout: Some(r.layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(r.vs),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: r.buffers,
        },
        primitive: wgpu::PrimitiveState {
            cull_mode: r.cull.then_some(wgpu::Face::Back),
            ..wgpu::PrimitiveState::default()
        },
        depth_stencil: r.depth.map(|(write, compare)| wgpu::DepthStencilState {
            format: DEPTH,
            depth_write_enabled: Some(write),
            depth_compare: Some(compare),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: r.samples,
            mask: !0,
            alpha_to_coverage_enabled: r.cutout,
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(r.fs),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: r.format,
                blend: r.blend,
                write_mask: if r.alpha {
                    wgpu::ColorWrites::ALL
                } else {
                    wgpu::ColorWrites::COLOR
                },
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

const PREMULTIPLIED: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent::OVER,
};
const ADDITIVE: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent::OVER,
};

impl Pipelines {
    /// Every pipeline, unless `card` is told to stop.
    #[allow(clippy::too_many_lines)] // A list.
    fn new(
        card: &Card,
        module: &wgpu::ShaderModule,
        plain: &wgpu::PipelineLayout,
        with_depth: &wgpu::PipelineLayout,
        with_input: &wgpu::PipelineLayout,
        thrifty: bool,
    ) -> Option<Pipelines> {
        let world_attributes =
            wgpu::vertex_attr_array![0 => Sint16x4, 1 => Unorm8x4, 2 => Snorm8x4];
        let place_attributes = wgpu::vertex_attr_array![3 => Float32x4, 4 => Float32x4];
        let cabin_attributes = wgpu::vertex_attr_array![
            0 => Float32x3, 1 => Float32x2, 2 => Float32x2, 3 => Uint8x4, 4 => Snorm8x4
        ];
        let puff_attributes =
            wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4];
        let per_vertex = wgpu::VertexStepMode::Vertex;
        let per_place = wgpu::VertexStepMode::Instance;
        let world = [
            layout(size_of::<WorldVertex>(), per_vertex, &world_attributes[..]),
            layout(size_of::<Place>(), per_place, &place_attributes[..]),
        ];
        let cabin = [layout(
            size_of::<CabinVertex>(),
            per_vertex,
            &cabin_attributes[..],
        )];
        let puffs = [layout(size_of::<Puff>(), per_place, &puff_attributes[..])];
        let nearer = wgpu::CompareFunction::Greater;
        let base = Recipe {
            label: "",
            layout: plain,
            vs: "vs_fullscreen",
            fs: "",
            buffers: &[],
            format: HDR,
            blend: None,
            alpha: true,
            samples: MSAA,
            depth: Some((true, nearer)),
            cull: false,
            cutout: false,
        };
        let build = |r: Recipe<'_>| {
            card.go_on()?;
            Some(pipeline(&card.device, module, &r))
        };
        let post = |label, fs, blend, format| {
            build(Recipe {
                label,
                layout: with_input,
                fs,
                blend,
                format,
                samples: 1,
                depth: None,
                buffers: &[],
                ..base
            })
        };
        Some(Pipelines {
            cabin: build(Recipe {
                label: "sky train cabin",
                vs: "vs_cabin",
                fs: "fs_cabin",
                buffers: &cabin,
                cutout: true,
                ..base
            })?,
            mirror: build(Recipe {
                label: "sky train mirrored cabin",
                vs: "vs_cabin_mirrored",
                fs: "fs_cabin_mirrored",
                buffers: &cabin,
                samples: 1,
                ..base
            })?,
            world: build(Recipe {
                label: "sky train land",
                vs: "vs_world",
                fs: "fs_world",
                buffers: &world,
                cull: true,
                ..base
            })?,
            water: build(Recipe {
                label: "sky train water",
                vs: "vs_water",
                fs: "fs_water",
                ..base
            })?,
            sky: build(Recipe {
                label: "sky train sky",
                fs: "fs_sky",
                depth: Some((false, wgpu::CompareFunction::GreaterEqual)),
                ..base
            })?,
            glass: build(Recipe {
                label: "sky train glass",
                layout: with_depth,
                vs: "vs_world",
                fs: "fs_glass",
                buffers: &world,
                blend: Some(PREMULTIPLIED),
                alpha: false,
                depth: Some((false, nearer)),
                cull: true,
                ..base
            })?,
            clouds: build(Recipe {
                label: "sky train clouds",
                layout: with_depth,
                vs: "vs_cloud",
                fs: "fs_cloud",
                buffers: &puffs,
                blend: Some(PREMULTIPLIED),
                alpha: false,
                depth: Some((false, nearer)),
                ..base
            })?,
            mist: build(Recipe {
                label: "sky train mist",
                layout: with_depth,
                fs: "fs_mist",
                blend: Some(PREMULTIPLIED),
                alpha: false,
                depth: Some((false, wgpu::CompareFunction::Always)),
                ..base
            })?,
            sky_map: build(Recipe {
                label: "sky train mirrored sky",
                fs: "fs_sky_map",
                samples: 1,
                depth: None,
                ..base
            })?,
            bloom_first: post("sky train bloom first", "fs_bloom_first", None, HDR)?,
            bloom_down: post("sky train bloom down", "fs_bloom_down", None, HDR)?,
            bloom_up: post("sky train bloom up", "fs_bloom_up", Some(ADDITIVE), HDR)?,
            finish: post(
                "sky train finish",
                if thrifty {
                    "fs_finish_small"
                } else {
                    "fs_finish"
                },
                None,
                SCENE_FORMAT,
            )?,
            enlarge: match thrifty {
                true => Some(post("sky train enlarge", "fs_enlarge", None, SCENE_FORMAT)?),
                false => None,
            },
        })
    }
}

impl Resources {
    /// Upload what was prepared and build the pipelines, unless `card` is told to stop. With
    /// `thrifty` the finish is done at the scene's own size and then scaled up.
    #[allow(clippy::too_many_lines)] // One constructor: textures, layouts, buffers.
    pub(in crate::loading_scene) fn new(
        card: &Card,
        prepared: &Prepared,
        thrifty: bool,
    ) -> Option<Resources> {
        card.go_on()?;
        let device = &card.device;
        let blocks = picture(card, "sky train blocks", (16, 16), true, &prepared.blocks);
        let one = |chain: &Vec<Vec<u8>>| vec![chain.clone()];
        let square = (NOISE, NOISE);
        let noise = picture(
            card,
            "sky train noise",
            square,
            false,
            &one(&prepared.noise),
        );
        let waves = picture(
            card,
            "sky train waves",
            square,
            false,
            &one(&prepared.waves),
        );
        let clouds = picture(
            card,
            "sky train clouds",
            prepared.cloud_size,
            true,
            &one(&prepared.clouds),
        );
        let light = picture(
            card,
            "sky train cabin light",
            (LIGHT_WIDTH, prepared.light_height),
            false,
            &[vec![prepared.light.clone()]],
        );
        let mobs = picture(
            card,
            "sky train mobs",
            MOBS,
            true,
            &[vec![prepared.mobs.clone()]],
        );
        let target = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let sky_map = view(&texture(
            device,
            "sky train mirrored sky",
            SKY_MAP,
            HDR,
            (1, 1, 1),
            target,
        ));
        let no_map = view(&texture(
            device,
            "sky train empty",
            (1, 1),
            HDR,
            (1, 1, 1),
            target,
        ));

        let sampler = |label: &str, address, anisotropy_clamp| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some(label),
                address_mode_u: address,
                address_mode_v: address,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                anisotropy_clamp,
                ..wgpu::SamplerDescriptor::default()
            })
        };
        let repeat = sampler("sky train repeat", wgpu::AddressMode::Repeat, 8);
        let clamp = sampler("sky train clamp", wgpu::AddressMode::ClampToEdge, 1);

        let both = wgpu::ShaderStages::VERTEX_FRAGMENT;
        let frag = wgpu::ShaderStages::FRAGMENT;
        let float = wgpu::TextureSampleType::Float { filterable: true };
        let tex = |binding, sample_type, view_dimension, multisampled| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: frag,
            ty: wgpu::BindingType::Texture {
                sample_type,
                view_dimension,
                multisampled,
            },
            count: None,
        };
        let samp = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: frag,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let d2 = wgpu::TextureViewDimension::D2;
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sky train frame"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: both,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                tex(1, float, wgpu::TextureViewDimension::D2Array, false),
                samp(2),
                samp(3),
                tex(4, float, d2, false),
                tex(5, float, d2, false),
                tex(6, float, d2, false),
                tex(7, float, d2, false),
                tex(8, float, d2, false),
                tex(9, float, d2, false),
            ],
        });
        let depth_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sky train depth"),
            entries: &[tex(0, wgpu::TextureSampleType::Depth, d2, true)],
        });
        let input_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sky train input"),
            entries: &[
                tex(0, float, d2, false),
                tex(1, float, d2, false),
                tex(2, float, d2, false),
            ],
        });
        let layout = |label: &str, second: Option<&wgpu::BindGroupLayout>| {
            let mut groups = vec![Some(&frame_layout)];
            groups.extend(second.map(Some));
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &groups,
                immediate_size: 0,
            })
        };
        let plain = layout("sky train plain", None);
        let with_depth = layout("sky train with depth", Some(&depth_layout));
        let with_input = layout("sky train with input", Some(&input_layout));

        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sky train frame"),
            size: size_of::<FrameUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let blocks_view = blocks.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..wgpu::TextureViewDescriptor::default()
        });
        let frame_group = |map: &wgpu::TextureView| {
            let t = |binding, view| wgpu::BindGroupEntry {
                binding,
                resource: wgpu::BindingResource::TextureView(view),
            };
            let s = |binding, sampler| wgpu::BindGroupEntry {
                binding,
                resource: wgpu::BindingResource::Sampler(sampler),
            };
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sky train frame"),
                layout: &frame_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: uniform.as_entire_binding(),
                    },
                    t(1, &blocks_view),
                    s(2, &repeat),
                    s(3, &clamp),
                    t(4, &view(&noise)),
                    t(5, &view(&waves)),
                    t(6, &view(&clouds)),
                    t(7, map),
                    t(8, &view(&light)),
                    t(9, &view(&mobs)),
                ],
            })
        };
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sky train"),
            source: wgpu::ShaderSource::Wgsl(prepared.shader.as_ref().into()),
        });
        card.go_on()?;
        let pipes = Pipelines::new(card, &module, &plain, &with_depth, &with_input, thrifty)?;

        let (world_vertices, world_indices, parts) = world_buffers(card, &prepared.meshes);
        let vertex = wgpu::BufferUsages::VERTEX;
        let cabin = &prepared.cabin.vertices;
        let cabin_vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("sky train cabin"),
            contents: if cabin.is_empty() {
                &[0; 64]
            } else {
                bytemuck::cast_slice(cabin)
            },
            usage: vertex,
        });
        let list = |label: &str, size: usize| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size as u64,
                usage: vertex | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        Some(Resources {
            frame_group: frame_group(&sky_map),
            sky_map_group: frame_group(&no_map),
            sky_map,
            sky_map_ready: false,
            uniform,
            depth_layout,
            input_layout,
            world_vertices,
            world_indices,
            parts,
            cabin_vertices,
            cabin_indices: (cabin.len() / 4 * 6) as u32,
            places: list("sky train places", MAX_MODELS * size_of::<Place>()),
            puffs: list("sky train puffs", MAX_CLOUDS * size_of::<Puff>()),
            pipes,
            targets: None,
        })
    }

    /// Free what depends on the window's size.
    pub fn release(&mut self) {
        self.targets = None;
    }

    /// Whether memory for a window size is held.
    #[must_use]
    pub fn holds_targets(&self) -> bool {
        self.targets.is_some()
    }

    fn ensure_targets(&mut self, gpu: &Gpu, size: (u32, u32)) {
        if self.targets.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        self.targets = None;
        let target = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let only = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let make = |label: &str, size, format, samples, usage| {
            view(&texture(
                &gpu.device,
                label,
                size,
                format,
                (samples, 1, 1),
                usage,
            ))
        };
        let half = |s: (u32, u32)| ((s.0 / 2).max(1), (s.1 / 2).max(1));
        let colour_ms = make("sky train colour", size, HDR, MSAA, only);
        let depth_ms = make("sky train depth", size, DEPTH, MSAA, target);
        let colour = make("sky train picture", size, HDR, 1, target);
        let mirror = make("sky train mirror", half(size), HDR, 1, target);
        let mirror_depth = make("sky train mirror depth", half(size), DEPTH, 1, only);
        let mut bloom = Vec::with_capacity(BLOOM_LEVELS);
        let mut s = size;
        for _ in 0..BLOOM_LEVELS {
            s = half(s);
            bloom.push(make("sky train bloom", s, HDR, 1, target));
        }
        let group = |views: [&wgpu::TextureView; 3]| {
            let entries = [0, 1, 2].map(|i| wgpu::BindGroupEntry {
                binding: i,
                resource: wgpu::BindingResource::TextureView(views[i as usize]),
            });
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sky train input"),
                layout: &self.input_layout,
                entries: &entries,
            })
        };
        // The passes that read one picture get it three times: the bindings need something.
        let single = |v| group([v, v, v]);
        let small = self.pipes.enlarge.as_ref().map(|_| {
            let picture = make("sky train finished", size, SCENE_FORMAT, 1, target);
            let group = group([&picture; 3]);
            (picture, group)
        });
        self.targets = Some(Targets {
            size,
            small,
            g_depth: gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sky train depth"),
                layout: &self.depth_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&depth_ms),
                }],
            }),
            g_first: single(&colour),
            g_down: bloom[..BLOOM_LEVELS - 1].iter().map(single).collect(),
            g_up: bloom[1..].iter().map(single).collect(),
            g_final: group([&colour, &bloom[0], &mirror]),
            colour_ms,
            depth_ms,
            colour,
            mirror,
            mirror_depth,
            bloom,
        });
    }

    /// Record one frame: `size` is the scene's own, `target` has the frame's size.
    #[allow(clippy::too_many_lines)] // The passes in order.
    pub fn record(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: (u32, u32),
        frame: &FrameUniform,
        contents: &Contents,
    ) {
        self.ensure_targets(gpu, size);
        gpu.queue
            .write_buffer(&self.uniform, 0, bytemuck::bytes_of(frame));
        if !contents.places.is_empty() {
            gpu.queue
                .write_buffer(&self.places, 0, bytemuck::cast_slice(&contents.places));
        }
        if !contents.puffs.is_empty() {
            gpu.queue
                .write_buffer(&self.puffs, 0, bytemuck::cast_slice(&contents.puffs));
        }
        let Some(t) = self.targets.as_ref() else {
            return;
        };
        let black = Some(wgpu::Color::TRANSPARENT);
        if !self.sky_map_ready {
            let mut pass =
                colour_pass(enc, "sky train sky map", (&self.sky_map, None), black, None);
            pass.set_bind_group(0, &self.sky_map_group, &[]);
            pass.set_pipeline(&self.pipes.sky_map);
            pass.draw(0..3, 0..1);
            drop(pass);
            self.sky_map_ready = true;
        }
        let quads = wgpu::IndexFormat::Uint32;
        {
            let depth = Some((&t.mirror_depth, true));
            let mut pass = colour_pass(enc, "sky train mirror", (&t.mirror, None), black, depth);
            pass.set_bind_group(0, &self.frame_group, &[]);
            pass.set_index_buffer(self.world_indices.slice(..), quads);
            pass.set_vertex_buffer(0, self.cabin_vertices.slice(..));
            pass.set_pipeline(&self.pipes.mirror);
            pass.draw_indexed(0..self.cabin_indices, 0, 0..1);
        }
        {
            let depth = Some((&t.depth_ms, true));
            let mut pass = colour_pass(enc, "sky train solid", (&t.colour_ms, None), black, depth);
            pass.set_bind_group(0, &self.frame_group, &[]);
            pass.set_index_buffer(self.world_indices.slice(..), quads);
            // The cabin first: it hides most of the land.
            pass.set_vertex_buffer(0, self.cabin_vertices.slice(..));
            pass.set_pipeline(&self.pipes.cabin);
            pass.draw_indexed(0..self.cabin_indices, 0, 0..1);
            pass.set_vertex_buffer(0, self.world_vertices.slice(..));
            pass.set_vertex_buffer(1, self.places.slice(..));
            pass.set_pipeline(&self.pipes.world);
            for &(model, first, count) in &contents.groups {
                let part = self.parts[model];
                pass.draw_indexed(0..part.opaque * 6, part.first_vertex, first..first + count);
            }
            pass.set_pipeline(&self.pipes.water);
            pass.draw(0..6, 0..1);
            pass.set_pipeline(&self.pipes.sky);
            pass.draw(0..3, 0..1);
        }
        {
            let depth = Some((&t.depth_ms, false));
            let into = (&t.colour_ms, Some(&t.colour));
            let mut pass = colour_pass(enc, "sky train clear", into, None, depth);
            pass.set_bind_group(0, &self.frame_group, &[]);
            pass.set_bind_group(1, &t.g_depth, &[]);
            pass.set_index_buffer(self.world_indices.slice(..), quads);
            // Glass and clouds from far to near.
            let mut drawn = 0;
            for &(z, model, place) in &contents.glass {
                let part = self.parts[model];
                let until = contents.puffs.partition_point(|p| p.offset[2] < z) as u32;
                self.draw_puffs(&mut pass, drawn..until);
                drawn = until.max(drawn);
                pass.set_vertex_buffer(0, self.world_vertices.slice(..));
                pass.set_vertex_buffer(1, self.places.slice(..));
                pass.set_pipeline(&self.pipes.glass);
                let indices = part.opaque * 6..(part.opaque + part.glass) * 6;
                pass.draw_indexed(indices, part.first_vertex, place..place + 1);
            }
            self.draw_puffs(&mut pass, drawn..contents.puffs.len() as u32);
            if frame.inside() > 0.0 {
                pass.set_pipeline(&self.pipes.mist);
                pass.draw(0..3, 0..1);
            }
        }
        let mut post = |label: &str, into: &wgpu::TextureView, clear, pipe, group| {
            let mut pass = colour_pass(enc, label, (into, None), clear, None);
            pass.set_bind_group(0, &self.frame_group, &[]);
            pass.set_bind_group(1, group, &[]);
            pass.set_pipeline(pipe);
            pass.draw(0..3, 0..1);
        };
        let bloom = "sky train bloom";
        post(
            bloom,
            &t.bloom[0],
            black,
            &self.pipes.bloom_first,
            &t.g_first,
        );
        for (into, group) in t.bloom[1..].iter().zip(&t.g_down) {
            post(bloom, into, black, &self.pipes.bloom_down, group);
        }
        for (into, group) in t.bloom[..BLOOM_LEVELS - 1].iter().zip(&t.g_up).rev() {
            post(bloom, into, None, &self.pipes.bloom_up, group);
        }
        let (small, enlarge) = (t.small.as_ref(), self.pipes.enlarge.as_ref());
        let finished = small.map_or(target, |(picture, _)| picture);
        let finish = "sky train finish";
        post(finish, finished, black, &self.pipes.finish, &t.g_final);
        if let (Some((_, group)), Some(enlarge)) = (small, enlarge) {
            post(finish, target, black, enlarge, group);
        }
    }

    fn draw_puffs(&self, pass: &mut wgpu::RenderPass<'_>, puffs: std::ops::Range<u32>) {
        if puffs.start < puffs.end {
            pass.set_vertex_buffer(0, self.puffs.slice(..));
            pass.set_pipeline(&self.pipes.clouds);
            pass.draw(0..6, puffs);
        }
    }
}

/// All models in one vertex buffer, and quads for the largest of them (or the cabin).
fn world_buffers(card: &Card, meshes: &[Mesh]) -> (wgpu::Buffer, wgpu::Buffer, Vec<Part>) {
    let mut parts = Vec::with_capacity(meshes.len());
    let mut total = 0;
    let mut most = 4096;
    for m in meshes {
        parts.push(Part {
            first_vertex: total as i32,
            opaque: m.opaque_faces,
            glass: m.faces - m.opaque_faces,
        });
        total += m.vertices.len();
        most = most.max(m.faces);
    }
    let stride = size_of::<WorldVertex>();
    let vertices = card.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("sky train land"),
        size: (total.max(4) * stride) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut at = 0;
    for m in meshes.iter().filter(|m| !m.vertices.is_empty()) {
        card.queue
            .write_buffer(&vertices, at, bytemuck::cast_slice(&m.vertices));
        at += (m.vertices.len() * stride) as u64;
    }
    let indices: Vec<u32> = (0..most)
        .flat_map(|q| [0, 1, 2, 0, 2, 3].map(|i| q * 4 + i))
        .collect();
    let indices = card
        .device
        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("sky train quads"),
            contents: bytemuck::cast_slice(&indices),
            usage: wgpu::BufferUsages::INDEX,
        });
    (vertices, indices, parts)
}
