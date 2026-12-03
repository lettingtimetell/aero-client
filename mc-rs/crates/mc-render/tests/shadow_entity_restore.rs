//! Entity shadows without a whole-map copy every frame.
//!
//! While a pack has entity shadows on, receivers sample a combined map: the cached terrain
//! shadow map plus this frame's players, mobs and items. The combined map used to be refreshed
//! with a copy of the whole terrain map every frame (64 MiB at the High setting's 4096 x 4096).
//! Now it is copied whole only after the terrain map changed; on other frames only the rectangle
//! the entities drew into last frame is put back from the terrain map before this frame's
//! entities draw. This test drives two cores through the same frames, one copying every frame
//! and one restoring, with a stand-in entity (a box) that moves, leaves, comes back far away and
//! a terrain map that is redrawn once, and checks that the two combined maps are byte-identical
//! after every frame.
//!
//! Skips (printing `SKIP:`) without a GPU adapter or without the vanilla jar (`MC_JARS_DIR`).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;

use glam::{DVec3, Vec3};
use mc_math::{BlockPos, ChunkSectionPos};
use mc_render::shaderpack::shadow::{CasterExtent, EntityShadowTarget, SHADOW_FORMAT};
use mc_render::shaderpack::{
    order, CoreConfig, PackFrame, PackId, ShaderCore, ShadowPhase, ShadowSettings,
};
use mc_render::terrain::{
    fixture, mesh_section_with, ChunkMesh, MeshSettings, TerrainOptions, TerrainPhase,
};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, RenderError};
use mc_world::World;

const WIDTH: u32 = 64;
const HEIGHT: u32 = 64;
const RESOLUTION: u32 = 1024;

fn jars_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("MC_JARS_DIR") {
        let p = PathBuf::from(dir);
        return p.is_dir().then_some(p);
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3)?;
    let p = root.join("MCP-919-main").join("jars");
    p.is_dir().then_some(p)
}

fn vanilla_atlas() -> Option<&'static mc_assets::Atlas> {
    static ATLAS: OnceLock<Option<mc_assets::Atlas>> = OnceLock::new();
    ATLAS
        .get_or_init(|| {
            let jar = jars_dir()?.join("versions").join("1.8.9").join("1.8.9.jar");
            if !jar.is_file() {
                eprintln!("SKIP: 1.8.9.jar not found; set MC_JARS_DIR");
                return None;
            }
            let mut rm = mc_assets::ResourceManager::new();
            rm.push_pack(Box::new(
                mc_assets::ZipResourcePack::open(&jar).expect("open 1.8.9.jar"),
            ));
            let (assets, report) = mc_assets::bake_all(&rm, 2048).expect("bake_all");
            assert!(report.is_clean());
            let atlas = assets.atlas.clone();
            mc_assets::model::install(assets);
            mc_render::terrain::tint::load_colormaps(&rm).expect("colormaps");
            Some(atlas)
        })
        .as_ref()
}

fn gpu() -> Option<Gpu> {
    match Gpu::headless(
        WIDTH,
        HEIGHT,
        GpuOptions {
            vsync: false,
            sample_count: 1,
            low_power: false,
        },
    ) {
        Ok(g) => {
            g.device.on_uncaptured_error(std::sync::Arc::new(|e| {
                panic!("wgpu validation error: {e}")
            }));
            Some(g)
        }
        Err(RenderError::NoAdapter) => {
            eprintln!("SKIP: no wgpu adapter available on this machine");
            None
        }
        Err(e) => panic!("headless context: {e}"),
    }
}

/// A stone floor with a few pillars: a terrain map with real depth in it.
fn world() -> World {
    let mut w = fixture::blank_world(1);
    let stone = fixture::state_of("minecraft:stone");
    fixture::fill(
        &mut w,
        BlockPos::new(-16, 16, -16),
        BlockPos::new(31, 18, 31),
        stone,
    );
    for (x, z) in [(-6, -4), (3, 9), (12, -10), (20, 5)] {
        fixture::fill(
            &mut w,
            BlockPos::new(x, 19, z),
            BlockPos::new(x + 1, 26, z + 1),
            stone,
        );
    }
    w
}

fn meshes(world: &World) -> Vec<ChunkMesh> {
    (-1..=1)
        .flat_map(|x| {
            (-1..=1).flat_map(move |z| (0..3).map(move |y| ChunkSectionPos::new(x, y, z)))
        })
        .map(|pos| mesh_section_with(world, pos, MeshSettings::default()))
        .collect()
}

/// A depth-only box drawn with the shadow uniform's receiver matrix, as entities draw.
const BOX_WGSL: &str = r"
struct Receiver { receiver: mat4x4<f32> };
struct BoxUniform { centre: vec4<f32>, half: vec4<f32> };
@group(0) @binding(0) var<uniform> shadow: Receiver;
@group(0) @binding(1) var<uniform> box: BoxUniform;

@vertex
fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    // 12 triangles of a cube, from a corner table.
    var corners = array<vec3<f32>, 8>(
        vec3<f32>(-1.0, -1.0, -1.0), vec3<f32>(1.0, -1.0, -1.0),
        vec3<f32>(1.0, 1.0, -1.0), vec3<f32>(-1.0, 1.0, -1.0),
        vec3<f32>(-1.0, -1.0, 1.0), vec3<f32>(1.0, -1.0, 1.0),
        vec3<f32>(1.0, 1.0, 1.0), vec3<f32>(-1.0, 1.0, 1.0),
    );
    var faces = array<u32, 36>(
        0u, 1u, 2u, 0u, 2u, 3u, 4u, 6u, 5u, 4u, 7u, 6u,
        0u, 4u, 5u, 0u, 5u, 1u, 3u, 2u, 6u, 3u, 6u, 7u,
        0u, 3u, 7u, 0u, 7u, 4u, 1u, 5u, 6u, 1u, 6u, 2u,
    );
    let p = box.centre.xyz + corners[faces[index]] * box.half.xyz;
    return shadow.receiver * vec4<f32>(p, 1.0);
}
";

/// The stand-in entity: a box at a camera-relative position (or none) per frame.
struct BoxCaster {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    at: Rc<RefCell<Option<Vec3>>>,
}

const HALF: Vec3 = Vec3::new(0.3, 0.9, 0.3);

impl BoxCaster {
    fn new(gpu: &Gpu, at: Rc<RefCell<Option<Vec3>>>) -> BoxCaster {
        let device = &gpu.device;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("test box caster"),
            source: wgpu::ShaderSource::Wgsl(BOX_WGSL.into()),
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
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("test box caster"),
            entries: &[entry(0), entry(1)],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("test box caster"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("test box caster"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: SHADOW_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState {
                    constant: 2,
                    slope_scale: 1.75,
                    clamp: 0.0,
                },
            }),
            multisample: wgpu::MultisampleState::default(),
            fragment: None,
            multiview_mask: None,
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("test box caster"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        BoxCaster {
            pipeline,
            layout,
            uniform,
            at,
        }
    }

    fn draw(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        target: &EntityShadowTarget,
    ) -> CasterExtent {
        let Some(centre) = *self.at.borrow() else {
            return CasterExtent::Nothing;
        };
        let data: [f32; 8] = [
            centre.x, centre.y, centre.z, 0.0, HALF.x, HALF.y, HALF.z, 0.0,
        ];
        gpu.write_buffer_staged(&self.uniform, 0, bytemuck::cast_slice(&data));
        let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("test box caster"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: target.uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.uniform.as_entire_binding(),
                },
            ],
        });
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("test box caster"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &target.view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..36, 0..1);
        CasterExtent::Within(centre - HALF, centre + HALF)
    }
}

/// One shadow setup: a terrain renderer with the world uploaded, a core running Classic with
/// entity shadows, and the shadow phase with the box as its entity hook.
struct Rig {
    phases: PhaseList,
    core: ShaderCore,
}

fn rig(gpu: &Gpu, atlas: &mc_assets::Atlas, at: &Rc<RefCell<Option<Vec3>>>, restore: bool) -> Rig {
    let mut phases = PhaseList::new();
    let terrain = TerrainPhase::install_with(gpu, atlas, TerrainOptions::default(), &mut phases);
    let core = ShaderCore::new();
    terrain.borrow_mut().set_shader_core(Some(core.clone()));
    let mut shadow = ShadowPhase::new(core.clone(), terrain.clone());
    let mut caster = BoxCaster::new(gpu, Rc::clone(at));
    shadow.set_entity_casters(Box::new(move |gpu, enc, target| {
        caster.draw(gpu, enc, target)
    }));
    shadow.set_entity_restore(restore);
    phases.insert(order::SHADOW, Box::new(shadow));
    core.set_active(Some(PackId::Classic));
    core.set_config(CoreConfig {
        shadows: Some(ShadowSettings {
            distance: 32.0,
            resolution: RESOLUTION,
            entity_casters: true,
            ..ShadowSettings::default()
        }),
        ..CoreConfig::OFF
    });
    {
        let mut r = terrain.borrow_mut();
        r.render_distance = 8;
        let deferred = r.upload_all(gpu, meshes(&world()), DVec3::new(4.0, 30.0, 4.0));
        assert!(deferred.is_empty());
    }
    Rig { phases, core }
}

fn camera(eye: DVec3) -> Camera {
    let mut c = Camera {
        pos: eye,
        pitch: 40.0,
        far: 256.0,
        aspect: WIDTH as f32 / HEIGHT as f32,
        ..Camera::default()
    };
    c.update();
    c
}

/// Render one frame with `eye` and return the combined map's bytes.
fn frame(gpu: &mut Gpu, rig: &mut Rig, eye: DVec3) -> Vec<u8> {
    let cam = camera(eye);
    let theta = 30f32.to_radians();
    let sun = Vec3::new(-theta.sin(), theta.cos(), 0.0);
    rig.core.set_frame(
        gpu,
        PackFrame {
            in_world: true,
            sun_dir: sun,
            moon_dir: -sun,
            light_dir: sun,
            light_is_sun: true,
            light_strength: 1.0,
            day: 1.0,
            eye: cam.pos,
            view: cam.view,
            proj: cam.proj,
            width: WIDTH,
            height: HEIGHT,
            ..PackFrame::default()
        },
    );
    let target = gpu.acquire().expect("acquire");
    let index = rig.phases.render(gpu, target.view(), &cam, 0.0);
    gpu.device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(index),
            timeout: None,
        })
        .expect("poll");
    drop(target);
    let view = rig.core.shadow().expect("shadows run").view;
    read_depth(gpu, view.texture())
}

fn read_depth(gpu: &Gpu, texture: &wgpu::Texture) -> Vec<u8> {
    let row = RESOLUTION * 4;
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("combined map readback"),
        size: u64::from(row * RESOLUTION),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::DepthOnly,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(RESOLUTION),
            },
        },
        wgpu::Extent3d {
            width: RESOLUTION,
            height: RESOLUTION,
            depth_or_array_layers: 1,
        },
    );
    gpu.submit_frame(enc.finish());
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, |r| r.expect("map"));
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let bytes = buffer
        .slice(..)
        .get_mapped_range()
        .expect("mapped")
        .to_vec();
    bytes
}

#[test]
fn restoring_only_where_entities_drew_keeps_the_combined_map_byte_identical() {
    let Some(atlas) = vanilla_atlas() else {
        return;
    };
    let Some(mut gpu) = gpu() else {
        return;
    };
    let at = Rc::new(RefCell::new(None));
    let mut copy = rig(&gpu, atlas, &at, false);
    let mut restore = rig(&gpu, atlas, &at, true);
    let eye = DVec3::new(4.5, 30.0, 4.5);
    // Camera-relative positions of the stand-in entity, frame by frame: still, moving, gone,
    // back, far away on the other side, two frames in a row in one place, and after a terrain
    // redraw (the eye moves to a new shadow-map cell at frame 9).
    let path: [(Option<Vec3>, DVec3); 12] = [
        (Some(Vec3::new(2.0, -11.0, 5.0)), eye),
        (Some(Vec3::new(2.0, -11.0, 5.0)), eye),
        (Some(Vec3::new(3.5, -11.0, 6.0)), eye),
        (None, eye),
        (Some(Vec3::new(-1.0, -11.0, 4.0)), eye),
        (Some(Vec3::new(-14.0, -11.0, -12.0)), eye),
        (Some(Vec3::new(9.0, -10.0, 13.0)), eye),
        (Some(Vec3::new(9.0, -10.0, 13.0)), eye),
        (None, eye),
        (
            Some(Vec3::new(0.0, -11.0, 3.0)),
            eye + DVec3::new(6.0, 0.0, 0.0),
        ),
        (
            Some(Vec3::new(1.0, -11.0, 3.0)),
            eye + DVec3::new(6.0, 0.0, 0.0),
        ),
        (
            Some(Vec3::new(1.0, -11.0, 3.5)),
            eye + DVec3::new(6.0, 0.0, 0.0),
        ),
    ];
    for (index, (entity, eye)) in path.into_iter().enumerate() {
        *at.borrow_mut() = entity;
        let a = frame(&mut gpu, &mut copy, eye);
        let b = frame(&mut gpu, &mut restore, eye);
        let differing = a
            .chunks_exact(4)
            .zip(b.chunks_exact(4))
            .filter(|(x, y)| x != y)
            .count();
        assert_eq!(
            differing, 0,
            "frame {index}: {differing} texels of the combined map differ"
        );
    }
    let (copies, restores) = restore.core.entity_shadow_stats();
    let (all_copies, _) = copy.core.entity_shadow_stats();
    eprintln!("restore: {copies} whole copies, {restores} restores; copy: {all_copies} copies");
    assert_eq!(
        all_copies,
        path.len() as u64,
        "the reference copies every frame"
    );
    assert!(restores >= 6, "the restoring core restores ({restores})");
    assert!(
        copies <= 3,
        "and copies only after the terrain map changed ({copies})"
    );
}
