//! The ray-traced packs, Ray Traced and Path Traced: hardware ray queries against the terrain.
//!
//! # What runs
//!
//! Three phases share one [`RtRenderer`] ([`RtPhase::set`]):
//!
//! * **Scene** ([`order::SCENE`], before the shadow map and the terrain): brings the terrain's
//!   acceleration structures and light grid up to date ([`TerrainRenderer::record_rt_scene`]),
//!   and frees all of it once no ray-traced pack runs.
//! * **Lighting** ([`order::LIGHTING`], right after the opaque terrain): a G-buffer from one
//!   primary ray per pixel (checked against the raster depth; pixels the scene does not hold keep
//!   the raster colour), then the lighting (`raytrace.wgsl`: sun or moon shadows, coloured block
//!   lights with shadows, sky light and occlusion or path-traced bounces, reflections on wet and
//!   glossy surfaces), temporal accumulation, three edge-aware blur passes and a composite over
//!   the terrain. Entities, particles and the hand draw over it as before.
//! * **Water** ([`order::WATER`], after the translucent terrain, over a copy of the frame): the
//!   whole water while the eye is in the air (the translucent terrain leaves its own water out
//!   then, [`ShaderCore::set_rt_water`]): what lies below, bent by the waves and dimmed by the
//!   depth, the light in the water, caustics, reflections, the sun's or moon's glitter and fog,
//!   inside the exact outline the G-buffer pass traced; and reflections over glass and ice.
//!
//! # Cost
//!
//! With no ray-traced pack running, the phases' `enabled()` tests are the whole cost: no
//! pipeline, target or structure exists. A device without ray queries never runs them (the glue
//! keeps the packs off there). Pipeline and bind group creation run inside error scopes: a
//! driver that rejects them turns the passes off with a log line instead of ending the game.
//!
//! A driver that has not kept the pipelines from an earlier start takes seconds over them. They
//! are built on a thread of their own from the moment the pack is switched on, also on the title
//! screen, and until they are there the game looks as it does on a device without ray queries.
//! What the pack's own rain and snow are drawn with comes last: until then they are vanilla's.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use glam::{DVec3, Mat4, Vec3};

use super::climate;
use super::config::{RayTracingSettings, RtMode, MAX_PATHS};
use super::frame::{PackFrame, PackFrameUniform};
use super::making::{Making, Wanted};
use super::materials::{self, MaterialAtlases};
use super::pace::{Pace, Traced, TracedPass};
use super::shared::{RtPasses, RtWeather, ShaderCore, VideoLight};
use super::weather::{WeatherGpu, WeatherParts};
use crate::sky::environment::Dimension;
use crate::terrain::phase::pack::{self, PackGpu, PackParts};
use crate::terrain::phase::rt::RtResources;
use crate::terrain::phase::TerrainRenderer;
use crate::{Camera, Gpu, PhaseOrder, RenderPhase, SceneTextures};

/// Phase orders of the ray-traced passes.
pub mod order {
    use crate::PhaseOrder;

    /// Acceleration structures and light grid: before the shadow map (150) and the terrain.
    pub const SCENE: PhaseOrder = PhaseOrder(149);
    /// The lit terrain: after the opaque terrain (200, 250), before the weather surface (260),
    /// entities (300) and the screen-space fog (480), which all draw over it as before.
    pub const LIGHTING: PhaseOrder = PhaseOrder(255);
    /// The water, and reflections on glass and ice: right after the translucent terrain (500).
    pub const WATER: PhaseOrder = PhaseOrder(501);
}

/// The passes' WGSL, without the prefix ([`shader_source`] has the whole module).
pub const WGSL: &str = include_str!("raytrace.wgsl");

/// The whole module: the ray-query extension, [`super::COMMON_WGSL`], [`materials::WGSL`] and
/// [`WGSL`].
#[must_use]
pub fn shader_source() -> String {
    let common = super::COMMON_WGSL;
    format!(
        "enable wgpu_ray_query;\n{common}\n{}\n{WGSL}",
        materials::WGSL
    )
}

/// The two halves of the G-buffer: the surface (how deep in the view, and the octahedral normal),
/// which the denoiser reads most and keeps for one frame more, and the matter (light bytes and
/// albedo) the lighting and the composite read once a pixel.
const SURFACE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg32Uint;
const MATTER_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg32Uint;
/// The material G-buffer: the detail normal (octahedral) and the smoothness, reflectance code and
/// occlusion bytes, from the resource pack's material atlases.
const MAT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg32Uint;
const LIGHT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Water hits: distance (negative on water) and the block light the surface catches.
const DIST_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// The distance to the water each full-resolution pixel sees (0: none).
const WATER_DIST_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;

/// How many see-through triangles the rays of one pixel look at in the G-buffer pass and in the
/// trace pass, all of them together (the shader's `CANDIDATES`). Fixed numbers, the same on every
/// card: a slow card's passes are cut by them (`pace.rs`), and no real scene comes near. Counted at
/// Path traced, the worst pixel of streets, woods and seas needs 9 and 50, that of a hall packed
/// with cobwebs, leaves or glass 13 and 170 (240 with every setting at its highest).
const GBUFFER_CANDIDATES: u32 = 128;
const TRACE_CANDIDATES: u32 = 512;
/// The same for the rooms' pass: the worst pixel of rooms, streets and woods by day needs 28, that of
/// a hall packed with cobwebs 128. (Only the first of its rays looks at see-through blocks at all.)
const ROOMS_CANDIDATES: u32 = 256;

/// Steps the eye may jump between frames and keep its history (blocks).
const HISTORY_JUMP: f64 = 48.0;
/// How far the sun may move between two frames that share their lighting history: the sine of the
/// angle (about 75 ticks). Further is a cut: a night slept through, a set time, a sought replay.
/// The old light would hang on for a second.
const SUN_JUMP: f32 = 0.02;
/// How much the rain or the thunder may change between two such frames (vanilla: 0.01 a tick).
const WEATHER_JUMP: f32 = 0.2;

/// WGSL `RtParams`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct RtParams {
    ray0: [f32; 4],
    ray_x: [f32; 4],
    ray_y: [f32; 4],
    prev_vp: [[f32; 4]; 4],
    eye: [f32; 4],
    eye_delta: [f32; 4],
    grid: [f32; 4],
    size: [f32; 4],
    light: [f32; 4],
    light2: [f32; 4],
    sun: [f32; 4],
    refl: [f32; 4],
    misc: [f32; 4],
    pt: [f32; 4],
    atlas: [f32; 4],
    origin: [f32; 4],
    water: [f32; 4],
    weather: [f32; 4],
    bolt: [f32; 4],
    day: [f32; 4],
    clouds: [f32; 4],
    cloud_color: [f32; 4],
    history: [f32; 4],
}

fn flag(on: bool) -> f32 {
    if on {
        1.0
    } else {
        0.0
    }
}

/// What the last lit frame looked like, for reprojection.
#[derive(Debug, Clone, Copy)]
struct History {
    seen: Seen,
    /// What it was drawn from.
    drawn: Drawn,
    /// The number of its first sample, counted from where the lighting last started over. It says
    /// which random numbers the sample draws, so the same frames after a cut get the same light.
    first: u32,
    /// How many samples it traced.
    samples: u32,
    /// How many samples before them were of the same picture.
    still: u32,
}

impl History {
    /// The entry of a frame of `samples` samples that comes after `last`.
    fn after(last: Option<&History>, seen: Seen, drawn: Drawn, samples: u32) -> History {
        let last = last.filter(|h| seen.follows(&h.seen));
        History {
            seen,
            drawn,
            first: last.map_or(0, |h| h.first.wrapping_add(h.samples)),
            samples,
            still: last
                .filter(|h| h.drawn == drawn)
                .map_or(0, |h| h.still.saturating_add(h.samples)),
        }
    }

    /// How many samples a pixel may average if the picture stood still for a while. All since the
    /// light started over, if it stood still from there on. Else half: what was lit before fades
    /// out, however long it took to gather, while the average keeps growing.
    fn still_limit(&self) -> u32 {
        let samples = if self.still == self.first {
            self.still.saturating_add(self.samples)
        } else {
            self.still / 2
        };
        samples.min(STILL_LIMIT)
    }
}

/// What decides whether a frame's light goes on from the frame before ([`Seen::follows`]).
#[derive(Debug, Clone, Copy)]
struct Seen {
    /// Unjittered `proj * view` (eye-relative positions to clip).
    vp: Mat4,
    /// The eye the raster used ([`raster_eye`]), world space.
    eye: DVec3,
    full: (u32, u32),
    scale: u32,
    mode: RtMode,
    /// The light it was lit by.
    light: LightState,
    /// The stretch of frames it belongs to ([`ShaderCore::cut`]) and the world it shows
    /// ([`RtResources::world`]).
    cut: u32,
    world: u32,
}

impl Seen {
    /// The stretch of frames it belongs to and the world it shows, together. Another one means that
    /// something was loaded before this frame.
    fn stretch(&self) -> (u32, u32) {
        (self.cut, self.world)
    }

    /// Whether what `last` lit still counts here.
    fn follows(&self, last: &Seen) -> bool {
        self.full == last.full
            && self.scale == last.scale
            && self.mode == last.mode
            && self.stretch() == last.stretch()
            && self.light.follows(&last.light)
            && (self.eye - last.eye).length() < HISTORY_JUMP
    }
}

/// Everything a lit frame shows, but for the random numbers and the anti-aliasing's jitter. While
/// it stays the same (a paused replay) every frame is one more sample of the same picture.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Drawn {
    vp: Mat4,
    /// The shaders' numbers, without what the history and the jitter put into them.
    params: RtParams,
    pack: Option<PackFrameUniform>,
    /// The blocks and lights ([`RtResources::revision`]), the biomes' weather and the material
    /// maps.
    scene: [u64; 3],
}

/// The longest average of a picture that stays the same, in samples: grain is long gone then, and
/// the light still follows if something changes unnoticed.
const STILL_LIMIT: u32 = 1024;

/// How long the light of a video's pixel is averaged, in seconds of the replay (path traced twice as
/// long): as long as on a screen that shows 300 frames a second. Counted in frames, as on the
/// screen, the light of a video at 30 frames a second would trail behind for most of a second.
const VIDEO_MEMORY: f32 = 0.08;

/// The most samples a frame gets (odd, see [`Gathering`]).
const MOST_SAMPLES: u32 = 127;

/// How a frame gathers its light.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Gathering {
    /// Samples it traces. An odd number: each reads what the one before it wrote, from one pair of
    /// textures into the other, and the last has to end where the first would.
    samples: u32,
    /// How many frames the averages go back, as a share of what is usual on the screen.
    frames: f32,
}

impl Gathering {
    /// On the screen one sample. In a video a frame's share of those of a second, and eight times
    /// that where nothing is there yet to go on from.
    fn of(video: Option<VideoLight>, mode: RtMode, starts_over: bool) -> Gathering {
        let Some(video) = video.filter(|video| video.samples_per_second > 0.0) else {
            return Gathering {
                samples: 1,
                frames: 1.0,
            };
        };
        let (usual, seconds) = match mode {
            RtMode::PathTraced => (48.0, 2.0 * VIDEO_MEMORY),
            RtMode::RayTraced => (24.0, VIDEO_MEMORY),
        };
        let frames = (video.frames_per_second * seconds).clamp(1.0, 4.0 * usual);
        let share = video.samples_per_second / video.frames_per_second;
        let wanted = share * if starts_over { 8.0 } else { 1.0 };
        // The nearest odd number. (A float to integer cast stops at the ends of the range.)
        let pairs = ((wanted - 1.0) / 2.0).round() as u32;
        Gathering {
            samples: pairs.min(MOST_SAMPLES / 2) * 2 + 1,
            frames: frames / usual,
        }
    }
}

/// What a cut in time or weather shows up in ([`LightState::follows`]).
#[derive(Debug, Clone, Copy)]
struct LightState {
    sun_dir: Vec3,
    rain: f32,
    thunder: f32,
}

impl LightState {
    fn of(frame: &PackFrame) -> LightState {
        LightState {
            sun_dir: frame.sun_dir,
            rain: frame.rain,
            thunder: frame.thunder,
        }
    }

    /// Whether this light can be `last`'s a frame later, so what `last` lit still counts.
    fn follows(&self, last: &LightState) -> bool {
        self.sun_dir.dot(last.sun_dir) >= 0.0
            && self.sun_dir.cross(last.sun_dir).length() < SUN_JUMP
            && (self.rain - last.rain).abs() < WEATHER_JUMP
            && (self.thunder - last.thunder).abs() < WEATHER_JUMP
    }
}

/// Run `create` inside error scopes: a rejected shader, pipeline, texture or bind group comes back
/// as `Err` instead of reaching the device's (process-ending) error handler.
pub(super) fn caught<T>(gpu: &Gpu, create: impl FnOnce() -> T) -> Result<T, String> {
    crate::ray_probe::caught(&gpu.device, create)
}

/// The passes' module, compiled without the two of wgpu's run-time checks that would sit in its
/// innermost loops: the bound added to every loop, and the bookkeeping around every ray query.
/// They change no picture and cost a tenth of the passes' time at one ray of each kind, and almost
/// half of it at the most rays. The checks on buffer and texture accesses and on divisions stay.
fn trusted_module(device: &wgpu::Device) -> wgpu::ShaderModule {
    let checks = wgpu::ShaderRuntimeChecks {
        force_loop_bounding: false,
        ray_query_initialization_tracking: false,
        ..wgpu::ShaderRuntimeChecks::checked()
    };
    let descriptor = wgpu::ShaderModuleDescriptor {
        label: Some("shaderpack/raytrace"),
        source: wgpu::ShaderSource::Wgsl(shader_source().into()),
    };
    // SAFETY: the source is this crate's own text, and it keeps the rules these checks enforce
    // (`every_ray_query_is_sound_and_ends` reads it for them):
    // * Every loop ends. The counted ones have constant or clamped counts; the ones around
    //   `rayQueryProceed` end their query once the pixel has looked at `CANDIDATES` triangles,
    //   and a query that was ended reports no more candidates.
    // * Every query is initialised before its loop, with a ray `sound` found to have a finite
    //   origin and direction and a finite length above 0, and a start of 0 or above and below
    //   its end.
    // * Candidates are read, confirmed (triangles only) and queries ended only inside the loop,
    //   where `rayQueryProceed` just returned true, and the committed hit is read only after the
    //   loop, where it returned false.
    unsafe { device.create_shader_module_trusted(descriptor, checks) }
}

/// What a trace pipeline is compiled for: these settings are constants of the shader (`PATH_TRACED`,
/// `PATHS`, `LIGHT_SAMPLES`), so it holds the code of one kind only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TraceKind {
    path_traced: bool,
    paths: u32,
    light_samples: u32,
}

impl TraceKind {
    fn of(settings: &RayTracingSettings) -> TraceKind {
        TraceKind {
            path_traced: settings.mode == RtMode::PathTraced,
            paths: settings.paths.clamp(1, MAX_PATHS),
            light_samples: settings.light_samples,
        }
    }

    fn constants(self) -> [(&'static str, f64); 3] {
        [
            ("PATH_TRACED", f64::from(u8::from(self.path_traced))),
            ("PATHS", f64::from(self.paths)),
            ("LIGHT_SAMPLES", f64::from(self.light_samples)),
        ]
    }
}

struct Pipelines {
    format: wgpu::TextureFormat,
    scene_layout: wgpu::BindGroupLayout,
    gbuffer_layout: wgpu::BindGroupLayout,
    rooms_layout: wgpu::BindGroupLayout,
    trace_layout: wgpu::BindGroupLayout,
    temporal_layout: wgpu::BindGroupLayout,
    atrous_layout: wgpu::BindGroupLayout,
    composite_layout: wgpu::BindGroupLayout,
    water_layout: wgpu::BindGroupLayout,
    gbuffer: Traced,
    rooms: Traced,
    module: wgpu::ShaderModule,
    trace_pipeline_layout: wgpu::PipelineLayout,
    /// One for each kind the settings asked for so far.
    trace: Vec<(TraceKind, Traced)>,
    temporal: wgpu::ComputePipeline,
    accumulate: wgpu::ComputePipeline,
    atrous: wgpu::ComputePipeline,
    composite: wgpu::RenderPipeline,
    water: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    params: wgpu::Buffer,
    /// The GPU's [`climate::ClimateMap`], and whether it holds one yet.
    climate: wgpu::Buffer,
    climate_sent: bool,
    /// How often the GPU's map changed.
    climate_changes: u64,
    steps: [wgpu::Buffer; 3],
    /// Bound for both material atlases while the resource pack has none (never read then).
    blank: wgpu::TextureView,
}

fn entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    ty: wgpu::BindingType,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty,
        count: None,
    }
}

fn storage_buffer() -> wgpu::BindingType {
    wgpu::BindingType::Buffer {
        ty: wgpu::BufferBindingType::Storage { read_only: true },
        has_dynamic_offset: false,
        min_binding_size: None,
    }
}

fn uniform_buffer() -> wgpu::BindingType {
    wgpu::BindingType::Buffer {
        ty: wgpu::BufferBindingType::Uniform,
        has_dynamic_offset: false,
        min_binding_size: None,
    }
}

fn texture(sample_type: wgpu::TextureSampleType) -> wgpu::BindingType {
    wgpu::BindingType::Texture {
        sample_type,
        view_dimension: wgpu::TextureViewDimension::D2,
        multisampled: false,
    }
}

fn uint_texture() -> wgpu::BindingType {
    texture(wgpu::TextureSampleType::Uint)
}

fn float_texture() -> wgpu::BindingType {
    texture(wgpu::TextureSampleType::Float { filterable: false })
}

fn depth_texture() -> wgpu::BindingType {
    texture(wgpu::TextureSampleType::Depth)
}

fn storage_texture(format: wgpu::TextureFormat) -> wgpu::BindingType {
    wgpu::BindingType::StorageTexture {
        access: wgpu::StorageTextureAccess::WriteOnly,
        format,
        view_dimension: wgpu::TextureViewDimension::D2,
    }
}

impl Pipelines {
    /// All of them, but no trace pass yet ([`Self::trace_pass`]). `None`: nobody wants them any
    /// more.
    fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        wanted: &Wanted,
    ) -> Option<Pipelines> {
        let module = trusted_module(device);
        let both = wgpu::ShaderStages::COMPUTE | wgpu::ShaderStages::FRAGMENT;
        let compute = wgpu::ShaderStages::COMPUTE;
        let fragment = wgpu::ShaderStages::FRAGMENT;
        let layout = |label: &str, entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries,
            })
        };
        let scene_layout = layout(
            "shaderpack/raytrace scene",
            &[
                entry(
                    0,
                    both,
                    wgpu::BindingType::AccelerationStructure {
                        vertex_return: false,
                    },
                ),
                entry(1, both, storage_buffer()),
                entry(2, both, storage_buffer()),
                entry(3, both, storage_buffer()),
                entry(4, both, storage_buffer()),
                entry(5, both, storage_buffer()),
                entry(
                    6,
                    both,
                    texture(wgpu::TextureSampleType::Float { filterable: true }),
                ),
                entry(
                    7,
                    both,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
                entry(8, both, uniform_buffer()),
                entry(9, both, uniform_buffer()),
                // The resource pack's normal and specular atlases (a 1x1 stand-in without).
                entry(
                    10,
                    both,
                    texture(wgpu::TextureSampleType::Float { filterable: true }),
                ),
                entry(
                    11,
                    both,
                    texture(wgpu::TextureSampleType::Float { filterable: true }),
                ),
                // Where it rains, snows or stays dry, and the clouds (`climate::ClimateMap`).
                entry(12, both, storage_buffer()),
            ],
        );
        let gbuffer_layout = layout(
            "shaderpack/raytrace gbuffer",
            &[
                entry(0, compute, depth_texture()),
                entry(1, compute, storage_texture(SURFACE_FORMAT)),
                entry(2, compute, storage_texture(MAT_FORMAT)),
                entry(3, compute, storage_texture(WATER_DIST_FORMAT)),
                entry(4, compute, storage_texture(MATTER_FORMAT)),
            ],
        );
        let rooms_layout = layout(
            "shaderpack/raytrace rooms",
            &[
                entry(10, compute, uint_texture()),
                entry(17, compute, storage_texture(LIGHT_FORMAT)),
                entry(18, compute, uint_texture()),
            ],
        );
        let trace_layout = layout(
            "shaderpack/raytrace trace",
            &[
                entry(10, compute, uint_texture()),
                entry(11, compute, storage_texture(LIGHT_FORMAT)),
                entry(12, compute, storage_texture(LIGHT_FORMAT)),
                entry(13, compute, storage_texture(LIGHT_FORMAT)),
                entry(14, compute, storage_texture(DIST_FORMAT)),
                entry(15, compute, uint_texture()),
                entry(16, compute, float_texture()),
                entry(18, compute, uint_texture()),
            ],
        );
        let temporal_layout = layout(
            "shaderpack/raytrace temporal",
            &[
                entry(20, compute, uint_texture()),
                entry(21, compute, uint_texture()),
                entry(22, compute, float_texture()),
                entry(23, compute, float_texture()),
                entry(24, compute, float_texture()),
                entry(25, compute, float_texture()),
                entry(26, compute, storage_texture(LIGHT_FORMAT)),
                entry(27, compute, storage_texture(LIGHT_FORMAT)),
            ],
        );
        let atrous_layout = layout(
            "shaderpack/raytrace atrous",
            &[
                entry(30, compute, uint_texture()),
                entry(31, compute, float_texture()),
                entry(32, compute, storage_texture(LIGHT_FORMAT)),
                entry(33, compute, uniform_buffer()),
            ],
        );
        let composite_layout = layout(
            "shaderpack/raytrace composite",
            &[
                entry(40, fragment, uint_texture()),
                entry(41, fragment, float_texture()),
                entry(42, fragment, float_texture()),
                entry(43, fragment, float_texture()),
                entry(44, fragment, uint_texture()),
                entry(45, fragment, uint_texture()),
            ],
        );
        let water_layout = layout(
            "shaderpack/raytrace water",
            &[
                entry(50, fragment, float_texture()),
                entry(51, fragment, float_texture()),
                entry(52, fragment, depth_texture()),
                entry(53, fragment, float_texture()),
                entry(54, fragment, float_texture()),
            ],
        );
        let pipeline_layout = |label: &str, pass: &wgpu::BindGroupLayout, immediate_size: u32| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(&scene_layout), Some(pass)],
                immediate_size,
            })
        };
        let traced_layout = |label: &str, pass: &wgpu::BindGroupLayout| {
            pipeline_layout(label, pass, Traced::IMMEDIATE_SIZE)
        };
        let compute_pipeline = |entry_point: &str, pass: &wgpu::BindGroupLayout, told: u32| {
            let layout = pipeline_layout(entry_point, pass, told);
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry_point),
                layout: Some(&layout),
                module: &module,
                entry_point: Some(entry_point),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            })
        };
        let traced = |entry_point: &str, pass: &wgpu::BindGroupLayout, candidates: u32| {
            let layout = traced_layout(entry_point, pass);
            Traced::new(device, &module, &layout, entry_point, candidates, &[])
        };
        wanted.still()?;
        let gbuffer = traced("cs_gbuffer", &gbuffer_layout, GBUFFER_CANDIDATES);
        wanted.still()?;
        let rooms = traced("cs_rooms", &rooms_layout, ROOMS_CANDIDATES);
        let trace_pipeline_layout = traced_layout("cs_trace", &trace_layout);
        let gather = |name: &str| compute_pipeline(name, &temporal_layout, Traced::IMMEDIATE_SIZE);
        wanted.still()?;
        let temporal = gather("cs_temporal");
        let accumulate = gather("cs_accumulate");
        let atrous = compute_pipeline("cs_atrous", &atrous_layout, 0);
        let render_pipeline =
            |entry_point: &str, pass: &wgpu::BindGroupLayout, blend: Option<wgpu::BlendState>| {
                let layout = pipeline_layout(entry_point, pass, 0);
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(entry_point),
                    layout: Some(&layout),
                    vertex: wgpu::VertexState {
                        module: &module,
                        entry_point: Some("vs_full"),
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        buffers: &[],
                    },
                    primitive: wgpu::PrimitiveState::default(),
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    fragment: Some(wgpu::FragmentState {
                        module: &module,
                        entry_point: Some(entry_point),
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        targets: &[Some(wgpu::ColorTargetState {
                            format,
                            blend,
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                    }),
                    multiview_mask: None,
                    cache: None,
                })
            };
        wanted.still()?;
        let composite = render_pipeline("fs_composite", &composite_layout, None);
        // The water pass reads a copy of the frame and writes whole pixels (or discards).
        let water = render_pipeline("fs_water", &water_layout, None);
        // Blocky up close (nearest texels), smooth far away (linear between mips).
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shaderpack/raytrace atlas"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shaderpack/raytrace params"),
            size: std::mem::size_of::<RtParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let climate = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shaderpack/raytrace climate"),
            size: (climate::WORDS * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let step = |texels: f32| {
            use wgpu::util::DeviceExt;
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("shaderpack/raytrace atrous step"),
                contents: bytemuck::cast_slice(&[texels, 0.0f32, 0.0, 0.0]),
                usage: wgpu::BufferUsages::UNIFORM,
            })
        };
        let blank = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("shaderpack/raytrace no materials"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default());
        Some(Pipelines {
            format,
            scene_layout,
            gbuffer_layout,
            rooms_layout,
            trace_layout,
            temporal_layout,
            atrous_layout,
            composite_layout,
            water_layout,
            gbuffer,
            rooms,
            module,
            trace_pipeline_layout,
            trace: Vec::new(),
            temporal,
            accumulate,
            atrous,
            composite,
            water,
            sampler,
            params,
            climate,
            climate_sent: false,
            climate_changes: 0,
            steps: [step(1.0), step(2.0), step(4.0)],
            blank,
        })
    }

    /// Brings the GPU's copy of the climate map up to date: whole the first time, then the words
    /// that changed.
    fn send_climate(&mut self, gpu: &Gpu, core: &ShaderCore) {
        core.with_climate(|map| {
            let changes = map.take_changes();
            let words = map.words();
            match changes {
                climate::Changes::None if self.climate_sent => return,
                climate::Changes::Words(changed) if self.climate_sent => {
                    for i in changed {
                        let word = bytemuck::bytes_of(&words[i as usize]);
                        gpu.write_buffer_staged(&self.climate, u64::from(i) * 4, word);
                    }
                }
                _ => {
                    gpu.write_buffer_staged(&self.climate, 0, bytemuck::cast_slice(words));
                    self.climate_sent = true;
                }
            }
            self.climate_changes += 1;
        });
    }

    /// Builds the trace pass of `kind`.
    fn trace_pass(
        device: &wgpu::Device,
        module: &wgpu::ShaderModule,
        layout: &wgpu::PipelineLayout,
        kind: TraceKind,
    ) -> Traced {
        Traced::new(
            device,
            module,
            layout,
            "cs_trace",
            TRACE_CANDIDATES,
            &kind.constants(),
        )
    }

    /// The trace pass of `kind`, if it has been built.
    fn trace(&self, kind: TraceKind) -> Option<&Traced> {
        let (_, traced) = self.trace.iter().find(|(built, _)| *built == kind)?;
        Some(traced)
    }
}

/// What a thread builds at a time.
enum Made {
    /// The pipelines that the terrain itself draws with while a pack runs.
    Terrain(Box<PackGpu>),
    /// All pipelines, with the trace pass the settings asked for, and how fast the card is.
    All(Box<Pipelines>, Pace),
    /// One more trace pass, for other settings.
    Trace(TraceKind, Traced),
    /// What the pack's own rain and snow are drawn with.
    Rain(Box<WeatherGpu>),
}

impl Made {
    fn terrain(parts: PackParts) -> Making<Made> {
        Making::start(move |_| {
            let built = crate::ray_probe::caught(&parts.device, || pack::build(&parts));
            Some(built.map(|built| Made::Terrain(Box::new(built))))
        })
    }

    fn all(gpu: &Gpu, kind: TraceKind) -> Making<Made> {
        let (device, queue) = (gpu.device.clone(), gpu.queue.ungated().clone());
        let format = gpu.config.format;
        Making::start(move |wanted| {
            let started = Instant::now();
            let built = crate::ray_probe::caught(&device, || {
                let mut all = Pipelines::new(&device, format, wanted)?;
                wanted.still()?;
                let (module, layout) = (&all.module, &all.trace_pipeline_layout);
                let traced = Pipelines::trace_pass(&device, module, layout, kind);
                all.trace.push((kind, traced));
                Some(all)
            });
            tracing::info!(
                took_ms = started.elapsed().as_secs_f64() * 1000.0,
                "ray tracing: the pipelines are built"
            );
            let made = match built {
                Ok(all) => {
                    let all = Box::new(all?);
                    Pace::measured(&device, &queue).map(|pace| Made::All(all, pace))
                }
                Err(error) => Err(error),
            };
            Some(made)
        })
    }

    fn trace(gpu: &Gpu, pipelines: &Pipelines, kind: TraceKind) -> Making<Made> {
        let device = gpu.device.clone();
        let module = pipelines.module.clone();
        let layout = pipelines.trace_pipeline_layout.clone();
        Making::start(move |_| {
            let built = crate::ray_probe::caught(&device, || {
                Pipelines::trace_pass(&device, &module, &layout, kind)
            });
            Some(built.map(|traced| Made::Trace(kind, traced)))
        })
    }

    fn rain(parts: WeatherParts) -> Making<Made> {
        Making::start(move |_| {
            let built = crate::ray_probe::caught(&parts.device, || WeatherGpu::new(&parts));
            Some(built.map(|built| Made::Rain(Box::new(built))))
        })
    }
}

/// Screen-sized textures and the bind groups over them, for one frame size and resolution.
struct Targets {
    full: (u32, u32),
    scale: u32,
    light: (u32, u32),
    depth: wgpu::Texture,
    /// The G-buffer's surface half: this frame's and the last one's.
    surface: [wgpu::TextureView; 2],
    /// Its matter half (this frame's only).
    matter: wgpu::TextureView,
    /// The material G-buffer (this frame's only: nothing reprojects it). One texel, never read or
    /// written, unless `with_maps`.
    mat: wgpu::TextureView,
    /// The resource pack has material maps.
    with_maps: bool,
    hist_s: [wgpu::TextureView; 2],
    filt0: wgpu::TextureView,
    gbuffer_groups: [wgpu::BindGroup; 2],
    rooms_groups: [wgpu::BindGroup; 2],
    trace_groups: [wgpu::BindGroup; 2],
    temporal_groups: [wgpu::BindGroup; 2],
    atrous_groups: [[wgpu::BindGroup; 3]; 2],
    /// What the water pass reads besides the frame: the traced water, its distances, the depth
    /// and the full-resolution water distance.
    water: wgpu::TextureView,
    water_t: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    water_dist: wgpu::TextureView,
}

impl Targets {
    fn new(gpu: &Gpu, p: &Pipelines, full: (u32, u32), scale: u32, with_maps: bool) -> Targets {
        let light = (full.0.div_ceil(scale).max(1), full.1.div_ceil(scale).max(1));
        let make = |label: &str, size: (u32, u32), format: wgpu::TextureFormat| {
            gpu.device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: size.0,
                        height: size.1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::STORAGE_BINDING
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        let surface = [
            make("rt surface a", full, SURFACE_FORMAT),
            make("rt surface b", full, SURFACE_FORMAT),
        ];
        let matter = make("rt matter", full, MATTER_FORMAT);
        let mat_size = if with_maps { full } else { (1, 1) };
        let mat = make("rt material gbuffer", mat_size, MAT_FORMAT);
        let water_dist = make("rt water outline", full, WATER_DIST_FORMAT);
        let diff_raw = make("rt diffuse", light, LIGHT_FORMAT);
        let spec_raw = make("rt specular", light, LIGHT_FORMAT);
        let hist_d = [
            make("rt diffuse history a", light, LIGHT_FORMAT),
            make("rt diffuse history b", light, LIGHT_FORMAT),
        ];
        let hist_s = [
            make("rt specular history a", light, LIGHT_FORMAT),
            make("rt specular history b", light, LIGHT_FORMAT),
        ];
        let filt = [
            make("rt filtered a", light, LIGHT_FORMAT),
            make("rt filtered b", light, LIGHT_FORMAT),
        ];
        let water = make("rt water", light, LIGHT_FORMAT);
        let water_t = make("rt water distance", light, DIST_FORMAT);
        let depth = gpu.depth_texture().clone();
        let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());

        let group = |layout: &wgpu::BindGroupLayout, entries: &[(u32, &wgpu::TextureView)]| {
            let entries: Vec<wgpu::BindGroupEntry<'_>> = entries
                .iter()
                .map(|(binding, view)| wgpu::BindGroupEntry {
                    binding: *binding,
                    resource: wgpu::BindingResource::TextureView(view),
                })
                .collect();
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("shaderpack/raytrace"),
                layout,
                entries: &entries,
            })
        };
        let gbuffer_groups = [0, 1].map(|c| {
            group(
                &p.gbuffer_layout,
                &[
                    (0, &depth_view),
                    (1, &surface[c]),
                    (2, &mat),
                    (3, &water_dist),
                    (4, &matter),
                ],
            )
        });
        // The rooms' daylight lies in a texture that the lighting's filter needs only later.
        let rooms_groups = [0, 1].map(|c| {
            group(
                &p.rooms_layout,
                &[(10, &surface[c]), (17, &filt[1]), (18, &matter)],
            )
        });
        let trace_groups = [0, 1].map(|c| {
            group(
                &p.trace_layout,
                &[
                    (10, &surface[c]),
                    (11, &diff_raw),
                    (12, &spec_raw),
                    (13, &water),
                    (14, &water_t),
                    (15, &mat),
                    (16, &filt[1]),
                    (18, &matter),
                ],
            )
        });
        let temporal_groups = [0, 1].map(|c| {
            group(
                &p.temporal_layout,
                &[
                    (20, &surface[c]),
                    (21, &surface[1 - c]),
                    (22, &diff_raw),
                    (23, &spec_raw),
                    (24, &hist_d[1 - c]),
                    (25, &hist_s[1 - c]),
                    (26, &hist_d[c]),
                    (27, &hist_s[c]),
                ],
            )
        });
        let atrous = |surface: &wgpu::TextureView,
                      src: &wgpu::TextureView,
                      dst: &wgpu::TextureView,
                      step: &wgpu::Buffer| {
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("shaderpack/raytrace atrous"),
                layout: &p.atrous_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 30,
                        resource: wgpu::BindingResource::TextureView(surface),
                    },
                    wgpu::BindGroupEntry {
                        binding: 31,
                        resource: wgpu::BindingResource::TextureView(src),
                    },
                    wgpu::BindGroupEntry {
                        binding: 32,
                        resource: wgpu::BindingResource::TextureView(dst),
                    },
                    wgpu::BindGroupEntry {
                        binding: 33,
                        resource: step.as_entire_binding(),
                    },
                ],
            })
        };
        // Temporal output -> filt0 -> filt1 -> filt0 (what the composite reads).
        let atrous_groups = [0, 1].map(|c| {
            [
                atrous(&surface[c], &hist_d[c], &filt[0], &p.steps[0]),
                atrous(&surface[c], &filt[0], &filt[1], &p.steps[1]),
                atrous(&surface[c], &filt[1], &filt[0], &p.steps[2]),
            ]
        });
        let [filt0, _] = filt;
        Targets {
            full,
            scale,
            light,
            depth,
            surface,
            matter,
            mat,
            with_maps,
            hist_s,
            filt0,
            gbuffer_groups,
            rooms_groups,
            trace_groups,
            temporal_groups,
            atrous_groups,
            water,
            water_t,
            depth_view,
            water_dist,
        }
    }
}

/// The composite's bind groups, cached against the scene snapshot they read.
struct CompositeGroups {
    scene: wgpu::TextureView,
    groups: [wgpu::BindGroup; 2],
}

/// The water pass's bind group, cached against the scene snapshot it reads.
struct WaterGroup {
    scene: wgpu::TextureView,
    group: wgpu::BindGroup,
}

/// Group 0, cached against what it binds (the last: the material atlases' id, 0 = none).
struct SceneGroup {
    key: (u64, wgpu::Buffer, wgpu::Texture, u64),
    group: wgpu::BindGroup,
}

/// The state the three [`RtPhase`]s share.
pub struct RtRenderer {
    core: ShaderCore,
    terrain: Rc<RefCell<TerrainRenderer>>,
    pipelines: Option<Pipelines>,
    /// What a thread is building.
    making: Option<Making<Made>>,
    /// The trace pass to draw with ([`Self::follow_settings`]).
    kind: Option<TraceKind>,
    /// The terrain's own pipelines for the pack, until a world is there to draw with them.
    ahead: Option<Box<PackGpu>>,
    targets: Option<Targets>,
    composite: Option<CompositeGroups>,
    water: Option<WaterGroup>,
    scene: Option<SceneGroup>,
    history: Option<History>,
    uploaded: Option<RtParams>,
    /// How the traced passes are cut on this graphics card. Comes with the pipelines.
    pace: Option<Pace>,
    /// Which of the ping-pong textures this frame writes.
    parity: usize,
    /// The lighting ran this frame (the water pass reads what it traced).
    lit: bool,
    /// Why the passes are off for good (a pipeline or target the device rejected).
    failed: Option<String>,
    frames: u64,
}

impl std::fmt::Debug for RtRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtRenderer")
            .field("pipelines", &self.pipelines.is_some())
            .field("targets", &self.targets.as_ref().map(|t| (t.full, t.scale)))
            .field("failed", &self.failed)
            .field("frames", &self.frames)
            .finish_non_exhaustive()
    }
}

impl RtRenderer {
    fn new(core: ShaderCore, terrain: Rc<RefCell<TerrainRenderer>>) -> RtRenderer {
        RtRenderer {
            core,
            terrain,
            pipelines: None,
            making: None,
            kind: None,
            ahead: None,
            targets: None,
            composite: None,
            water: None,
            scene: None,
            history: None,
            uploaded: None,
            pace: None,
            parity: 0,
            lit: false,
            failed: None,
            frames: 0,
        }
    }

    /// The settings while a ray-traced pack runs, ready or not, and the passes have not failed.
    fn running(&self) -> Option<RayTracingSettings> {
        if self.failed.is_some() {
            return None;
        }
        self.core.coming_ray_tracing()
    }

    /// Whether anything is held for a world (or light lists on the CPU), or being made.
    fn allocated(&self) -> bool {
        self.making.is_some()
            || self.targets.is_some()
            || self.scene.is_some()
            || self.terrain.borrow().rt_allocated()
    }

    /// Frees what is held for a world and a frame size: everything but the pipelines.
    fn release(&mut self) {
        self.targets = None;
        self.composite = None;
        self.water = None;
        self.scene = None;
        self.history = None;
        self.uploaded = None;
        self.lit = false;
        self.core.set_rt_water(false);
        if let Some(pace) = &mut self.pace {
            pace.stop();
        }
    }

    /// Turns the passes off for good. The menu tells the player
    /// ([`ShaderCore::ray_tracing_failed`]).
    fn fail(&mut self, what: &str, error: String) {
        tracing::error!(%error, "ray tracing: {what} failed; the ray-traced passes are off");
        self.failed = Some(format!("{what}: {error}"));
        self.core.set_ray_tracing_failed();
        self.pipelines = None;
        self.kind = None;
        self.release();
        self.terrain.borrow_mut().rt_release();
    }

    /// Takes over what a thread has built, once it is done; `wait`: however long that takes.
    /// `false` while it is still at it.
    fn take_made(&mut self, wait: bool) -> bool {
        let Some(making) = &self.making else {
            return true;
        };
        let Some(made) = making.take(wait) else {
            return false;
        };
        self.making = None;
        match made {
            Ok(Made::Terrain(built)) => self.ahead = Some(built),
            Ok(Made::All(pipelines, pace)) => {
                self.release();
                self.pipelines = Some(*pipelines);
                self.pace = Some(pace);
            }
            Ok(Made::Trace(kind, traced)) => {
                if let Some(pipelines) = &mut self.pipelines {
                    pipelines.trace.push((kind, traced));
                }
            }
            Ok(Made::Rain(built)) => self.core.keep_rain(built),
            Err(error) => self.fail("the ray-traced pipelines", error),
        }
        true
    }

    /// Has a thread build what `settings` ask for and is not there yet, one thing at a time. While
    /// the trace pass for changed settings is being built, another one draws on. `wait`: not
    /// without the right one, however long that takes.
    fn follow_settings(&mut self, gpu: &Gpu, settings: &RayTracingSettings, wait: bool) {
        let kind = TraceKind::of(settings);
        loop {
            let idle = self.take_made(wait);
            let fitting = |p: &&Pipelines| p.format == gpu.config.format;
            let pipelines = self.pipelines.as_ref().filter(fitting);
            let there = pipelines.is_some_and(|p| p.trace(kind).is_some());
            self.kind = if there {
                Some(kind)
            } else {
                let any = |p: &Pipelines| p.trace.first().map(|&(kind, _)| kind);
                pipelines.and_then(|p| self.kind.or_else(|| any(p)))
            };
            if !idle || self.failed.is_some() {
                return;
            }
            // First what every frame of a world needs, ray traced or not. (In a world the terrain
            // builds it itself, in this very frame.)
            let terrain = self.terrain.borrow();
            let first = self.ahead.is_none() && self.running().is_none() && !terrain.has_pack();
            self.making = Some(match pipelines {
                _ if first => Made::terrain(terrain.pack_parts(gpu)),
                Some(_) if there && self.core.lacks_rain() => Made::rain(WeatherParts::of(gpu)),
                Some(_) if there => return,
                Some(p) => Made::trace(gpu, p, kind),
                None => Made::all(gpu, kind),
            });
        }
    }

    fn record_scene_stage(&mut self, gpu: &Gpu, enc: &mut wgpu::CommandEncoder) {
        self.lit = false;
        // Until this frame's lighting runs, the terrain draws its own water.
        self.core.set_rt_water(false);
        // Switched on, in a world or not.
        let settings = self.core.ray_tracing();
        let can = gpu.supports_ray_tracing() && gpu.sample_count() <= 1 && self.failed.is_none();
        match settings.filter(|_| can) {
            Some(settings) => {
                self.follow_settings(gpu, &settings, self.core.waits_for_ray_tracing());
            }
            None => {
                // What is built stays for the next time: a driver takes seconds over it.
                self.take_made(false);
                self.kind = None;
                self.ahead = None;
            }
        }
        self.core.set_rt_passes(match self.kind {
            Some(_) => RtPasses::Ready,
            None if self.making.is_some() && settings.is_some() && can => RtPasses::Coming,
            None => RtPasses::None,
        });
        if self.running().is_some() && gpu.supports_ray_tracing() {
            if let Some(built) = self.ahead.take() {
                self.terrain.borrow_mut().take_pack(*built);
            }
            self.terrain
                .borrow_mut()
                .record_rt_scene(gpu, enc, &self.core);
        } else {
            self.release();
            let mut terrain = self.terrain.borrow_mut();
            if terrain.rt_allocated() {
                terrain.rt_release();
            }
        }
    }

    #[allow(clippy::too_many_lines)] // One frame's passes, in order.
    fn record_lighting(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        cam: &Camera,
        scene: &SceneTextures<'_>,
    ) {
        self.lit = false;
        let Some(settings) = self.running() else {
            return;
        };
        if !gpu.supports_ray_tracing() {
            return;
        }
        // Still being built: the raster frame stands.
        let Some(kind) = self.kind else {
            return;
        };
        self.pipelines
            .as_mut()
            .expect("there with the kind")
            .send_climate(gpu, &self.core);
        let full = (scene.width.max(1), scene.height.max(1));
        let scale = if settings.half_resolution { 2 } else { 1 };
        let with_maps = self.core.materials().is_some();
        let fits = self.targets.as_ref().is_some_and(|t| {
            t.full == full
                && t.scale == scale
                && t.with_maps == with_maps
                && t.depth == *gpu.depth_texture()
        });
        if !fits {
            let pipelines = self.pipelines.as_ref().expect("there with the kind");
            match caught(gpu, || Targets::new(gpu, pipelines, full, scale, with_maps)) {
                Ok(targets) => {
                    self.targets = Some(targets);
                    self.composite = None;
                    self.water = None;
                    self.history = None;
                }
                Err(error) => {
                    self.fail("the ray-traced targets", error);
                    return;
                }
            }
        }
        let Some(frame_buffer) = self.core.frame_buffer() else {
            return;
        };
        let terrain_rc = Rc::clone(&self.terrain);
        let terrain = terrain_rc.borrow();
        // Nothing built yet (the first frames after switching on): the raster frame stands.
        let Some(res) = terrain.rt_resources() else {
            return;
        };
        let pipelines = self.pipelines.as_ref().expect("there with the kind");
        let targets = self.targets.as_ref().expect("built above");
        // The pack's material maps, while they line up with this atlas.
        let materials = self
            .core
            .materials()
            .filter(|m| m.atlas_size() == (res.atlas.width(), res.atlas.height()));

        let key = (
            res.generation,
            frame_buffer.clone(),
            res.atlas.clone(),
            materials.as_ref().map_or(0, |m| m.id()),
        );
        if self.scene.as_ref().is_none_or(|s| s.key != key) {
            let made = caught(gpu, || {
                scene_group(gpu, pipelines, &res, &frame_buffer, materials.as_deref())
            });
            match made {
                Ok(group) => self.scene = Some(SceneGroup { key, group }),
                Err(error) => {
                    drop(terrain);
                    self.fail("the ray-traced scene bindings", error);
                    return;
                }
            }
        }
        if self
            .composite
            .as_ref()
            .is_none_or(|c| c.scene != *scene.color)
        {
            let make = |c: usize| {
                gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("shaderpack/raytrace composite"),
                    layout: &pipelines.composite_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 40,
                            resource: wgpu::BindingResource::TextureView(&targets.surface[c]),
                        },
                        wgpu::BindGroupEntry {
                            binding: 41,
                            resource: wgpu::BindingResource::TextureView(&targets.filt0),
                        },
                        wgpu::BindGroupEntry {
                            binding: 42,
                            resource: wgpu::BindingResource::TextureView(&targets.hist_s[c]),
                        },
                        wgpu::BindGroupEntry {
                            binding: 43,
                            resource: wgpu::BindingResource::TextureView(scene.color),
                        },
                        wgpu::BindGroupEntry {
                            binding: 44,
                            resource: wgpu::BindingResource::TextureView(&targets.mat),
                        },
                        wgpu::BindGroupEntry {
                            binding: 45,
                            resource: wgpu::BindingResource::TextureView(&targets.matter),
                        },
                    ],
                })
            };
            self.composite = Some(CompositeGroups {
                scene: scene.color.clone(),
                groups: [make(0), make(1)],
            });
        }

        // A video's frame in which the rays do not find all blocks yet is drawn again
        // ([`TerrainRenderer::rt_complete`]): the next one goes on from the one before it.
        let video = self.core.video();
        let drawn_again = video.is_some() && !terrain.rt_complete();
        let frame = self.core.frame();
        let (mut params, history) = frame_params(
            cam,
            &frame,
            &res,
            settings,
            self.core.rt_weather(),
            (full, targets.light, scale),
            &Past {
                last: self.history.as_ref(),
                cut: self.core.cut(),
                video: video.filter(|_| !drawn_again),
                pack: self.core.frame_uniform(),
                climate: pipelines.climate_changes,
                materials: materials.as_ref().map_or(0, |m| m.id()),
            },
        );
        // The shader reads the material atlases (and the material G-buffer) only with this set.
        params.origin[3] = materials.map_or(0.0, |m| 1.0 + m.skipped_levels() as f32);
        drop(terrain);
        if self.uploaded != Some(params) {
            gpu.write_buffer_staged(&pipelines.params, 0, bytemuck::bytes_of(&params));
            self.uploaded = Some(params);
        }

        let c = self.parity;
        let scene_group = &self.scene.as_ref().expect("built above").group;
        // The passes that trace: whole on a fast card, in parts on a slow one.
        let pace = self.pace.as_mut().expect("there with the pipelines");
        pace.begin_frame(Instant::now(), history.samples, history.seen.stretch());
        let gbuffer = TracedPass {
            label: "shaderpack/raytrace gbuffer",
            traced: &pipelines.gbuffer,
            groups: [scene_group, &targets.gbuffer_groups[c]],
            size: full,
            draw: history.first,
        };
        pace.record(gpu, enc, &gbuffer);
        let trace = pipelines.trace(kind);
        // The daylight in rooms: one pixel of every step x step, or none at all.
        let step = params.day[3] as u32;
        let rooms_size = (step > 0).then(|| {
            let (w, h) = targets.light;
            (w.div_ceil(step), h.div_ceil(step))
        });
        for sample in 0..history.samples {
            let draw = history.first.wrapping_add(sample);
            let rooms = rooms_size.map(|size| TracedPass {
                label: "shaderpack/raytrace rooms",
                traced: &pipelines.rooms,
                groups: [scene_group, &targets.rooms_groups[c]],
                size,
                draw,
            });
            let trace = TracedPass {
                label: "shaderpack/raytrace trace",
                traced: trace.expect("there with the kind"),
                groups: [scene_group, &targets.trace_groups[c]],
                size: targets.light,
                draw,
            };
            for pass in [rooms, Some(trace)].into_iter().flatten() {
                pace.record(gpu, enc, &pass);
            }
            let (lw, lh) = targets.light;
            let (lw, lh) = (lw.div_ceil(8), lh.div_ceil(8));
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("shaderpack/raytrace denoise"),
                timestamp_writes: None,
            });
            pass.set_bind_group(0, scene_group, &[]);
            // The first goes on from the last frame, each other from the one before it.
            pass.set_pipeline(if sample == 0 {
                &pipelines.temporal
            } else {
                &pipelines.accumulate
            });
            let from = (c + sample as usize) & 1;
            pass.set_bind_group(1, &targets.temporal_groups[from], &[]);
            pass.set_immediates(0, bytemuck::cast_slice(&[0, 0, draw, 0]));
            pass.dispatch_workgroups(lw, lh, 1);
            if sample + 1 == history.samples {
                pass.set_pipeline(&pipelines.atrous);
                for group in &targets.atrous_groups[c] {
                    pass.set_bind_group(1, group, &[]);
                    pass.dispatch_workgroups(lw, lh, 1);
                }
            }
        }
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(RtPhase::LIGHTING_NAME),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipelines.composite);
            pass.set_bind_group(0, scene_group, &[]);
            pass.set_bind_group(
                1,
                &self.composite.as_ref().expect("built above").groups[c],
                &[],
            );
            pass.draw(0..3, 0..1);
        }
        if !drawn_again {
            self.history = Some(history);
            self.parity ^= 1;
        }
        self.lit = true;
        // The water pass draws the water this frame: the translucent terrain leaves it out.
        self.core.set_rt_water(true);
        self.frames += 1;
    }

    fn record_water(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        frame: &SceneTextures<'_>,
    ) {
        if !self.lit || self.running().is_none() {
            return;
        }
        let (Some(pipelines), Some(targets), Some(scene)) =
            (&self.pipelines, &self.targets, &self.scene)
        else {
            return;
        };
        if self.water.as_ref().is_none_or(|w| w.scene != *frame.color) {
            let views: [(u32, &wgpu::TextureView); 5] = [
                (50, &targets.water),
                (51, &targets.water_t),
                (52, &targets.depth_view),
                (53, frame.color),
                (54, &targets.water_dist),
            ];
            let entries = views.map(|(binding, view)| wgpu::BindGroupEntry {
                binding,
                resource: wgpu::BindingResource::TextureView(view),
            });
            let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("shaderpack/raytrace water"),
                layout: &pipelines.water_layout,
                entries: &entries,
            });
            self.water = Some(WaterGroup {
                scene: frame.color.clone(),
                group,
            });
        }
        let group = &self.water.as_ref().expect("built above").group;
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(RtPhase::WATER_NAME),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipelines.water);
        pass.set_bind_group(0, &scene.group, &[]);
        pass.set_bind_group(1, group, &[]);
        pass.draw(0..3, 0..1);
    }
}

fn scene_group(
    gpu: &Gpu,
    p: &Pipelines,
    res: &RtResources<'_>,
    frame_buffer: &wgpu::Buffer,
    materials: Option<&MaterialAtlases>,
) -> wgpu::BindGroup {
    let atlas = res
        .atlas
        .create_view(&wgpu::TextureViewDescriptor::default());
    let (surface, codes) = materials.map_or((&p.blank, &p.blank), |m| (&m.surface, &m.reflectance));
    gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("shaderpack/raytrace scene"),
        layout: &p.scene_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: res.tlas.as_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: res.vertices.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: res.instances.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: res.lights.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: res.cells.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: res.cell_lights.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 6,
                resource: wgpu::BindingResource::TextureView(&atlas),
            },
            wgpu::BindGroupEntry {
                binding: 7,
                resource: wgpu::BindingResource::Sampler(&p.sampler),
            },
            wgpu::BindGroupEntry {
                binding: 8,
                resource: frame_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 9,
                resource: p.params.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 10,
                resource: wgpu::BindingResource::TextureView(surface),
            },
            wgpu::BindGroupEntry {
                binding: 11,
                resource: wgpu::BindingResource::TextureView(codes),
            },
            wgpu::BindGroupEntry {
                binding: 12,
                resource: p.climate.as_entire_binding(),
            },
        ],
    })
}

/// How `cs_rooms` (the daylight that windows and doors let into rooms) runs this frame: 0 = not at
/// all, else it traces one pixel of every n x n. By day in the Overworld, as long as the settings
/// ask for rays that look around a surface at all; every pixel only on the presets that also take
/// more light samples.
fn rooms_step(frame: &PackFrame, s: &RayTracingSettings) -> u32 {
    let looks_around = s.ambient_occlusion || s.mode == RtMode::PathTraced;
    if frame.dimension != Dimension::Overworld || frame.day <= 0.0 || !looks_around {
        0
    } else if s.light_samples > 1 {
        1
    } else {
        2
    }
}

/// Where the raster's eye sits relative to [`Camera::pos`], and the translation from positions
/// relative to that eye to camera-relative ones. The client prepends camera effects to
/// [`Camera::view`] (vanilla's first-person `translate(0, 0, -0.1)`, view bobbing, the hurt
/// tilt), so the rays have to start where the raster's eye was, not at `Camera::pos`.
fn raster_eye(cam: &Camera) -> (Vec3, Mat4) {
    let offset = cam.view.inverse().transform_point3(Vec3::ZERO);
    (offset, Mat4::from_translation(offset))
}

/// What decides how much of the light so far counts, beside what the frame itself shows.
struct Past<'a> {
    last: Option<&'a History>,
    cut: u32,
    video: Option<VideoLight>,
    pack: Option<PackFrameUniform>,
    /// How often the biomes' weather changed, and which material maps the frame has.
    climate: u64,
    materials: u64,
}

/// The rays through a frame's pixels, for the shaders' `pixel_ray` and `view_depth`: `inv_vp` takes
/// clip space to positions relative to the eye, so the point at depth `d` of a pixel is
/// `(xyz of inv_vp * ndc) / w`, with `1 / w` how deep it lies in the view and an `xyz` that is the
/// same at every depth: the pixel's ray.
fn pixel_rays(inv_vp: Mat4, full: (u32, u32)) -> [[f32; 4]; 3] {
    let columns = inv_vp.to_cols_array_2d();
    let size = [full.0.max(1) as f32, full.1.max(1) as f32];
    // ndc x = 2 x / width - 1, ndc y = 1 - 2 y / height.
    let across = [0, 1, 2].map(|i| columns[0][i] * 2.0 / size[0]);
    let down = [0, 1, 2].map(|i| columns[1][i] * -2.0 / size[1]);
    let first = [0, 1, 2].map(|i| columns[3][i] - columns[0][i] + columns[1][i]);
    [
        [first[0], first[1], first[2], 0.0],
        [across[0], across[1], across[2], columns[2][3]],
        [down[0], down[1], down[2], columns[3][3]],
    ]
}

/// This frame's [`RtParams`] and the history entry the next frame reprojects with. `sizes`:
/// full resolution, lighting resolution, divisor.
fn frame_params(
    cam: &Camera,
    frame: &PackFrame,
    res: &RtResources<'_>,
    s: RayTracingSettings,
    weather: RtWeather,
    sizes: ((u32, u32), (u32, u32), u32),
    past: &Past<'_>,
) -> (RtParams, History) {
    let (full, light, scale) = sizes;
    let (offset, to_eye) = raster_eye(cam);
    let vp = cam.proj * cam.view * to_eye;
    let inv_vp = (cam.jittered_proj() * cam.view * to_eye).inverse();
    let eye = cam.pos + offset.as_dvec3();
    let mode = s.mode;
    let seen = Seen {
        vp,
        eye,
        full,
        scale,
        mode,
        light: LightState::of(frame),
        cut: past.cut,
        world: res.world,
    };
    let last = past.last.filter(|h| seen.follows(&h.seen));
    let (prev_vp, delta) = last.map_or((vp, Vec3::ZERO), |h| {
        (h.seen.vp, (eye - h.seen.eye).as_vec3())
    });
    let rel = (eye - res.origin).as_vec3();
    let fov = cam.effective_fov().to_radians();
    let spread = 2.0 * (fov * 0.5).tan() / full.1.max(1) as f32;
    let overworld = frame.dimension == Dimension::Overworld;
    let rain = if overworld && s.rain_wetness {
        frame.rain.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let wrap = |v: f64| (v.rem_euclid(1024.0)) as f32;
    let shown = RtParams {
        ray0: [0.0; 4],
        ray_x: [0.0; 4],
        ray_y: [0.0; 4],
        prev_vp: [[0.0; 4]; 4],
        eye: [rel.x, rel.y, rel.z, 0.0],
        eye_delta: [0.0; 4],
        grid: [
            res.grid_min[0],
            res.grid_min[1],
            res.grid_min[2],
            res.light_count as f32,
        ],
        size: [full.0 as f32, full.1 as f32, light.0 as f32, light.1 as f32],
        light: [s.light_strength, s.light_range, s.light_saturation, 0.0],
        light2: [s.light_fill, s.emissive, s.sky_light, s.moonlight],
        sun: [
            flag(s.sun_shadows),
            s.sun_softness,
            flag(s.ambient_occlusion),
            s.ao_radius,
        ],
        refl: [
            flag(s.reflections),
            flag(s.water_reflections),
            s.wetness,
            s.puddles,
        ],
        misc: [
            s.night_brightness,
            s.exposure.exp2(),
            flag(s.denoise),
            match mode {
                RtMode::RayTraced => 0.0,
                RtMode::PathTraced => 1.0,
            },
        ],
        pt: [
            s.bounces as f32,
            s.gi_strength,
            scale as f32,
            res.atlas_mips as f32,
        ],
        atlas: [
            res.atlas.width() as f32,
            res.atlas.height() as f32,
            spread,
            flag(s.block_lights),
        ],
        origin: [
            wrap(res.origin.x),
            wrap(res.origin.y),
            wrap(res.origin.z),
            0.0,
        ],
        water: [s.water_clarity, s.water_waves, flag(s.caustics), 0.0],
        weather: [
            rain,
            if overworld {
                frame.thunder.clamp(0.0, 1.0)
            } else {
                0.0
            },
            frame.lightning.clamp(0.0, 1.0) * s.lightning,
            flag(weather.snow_everywhere),
        ],
        bolt: weather.bolt.map_or([0.0; 4], |foot| {
            let at = (foot - res.origin).as_vec3();
            [at.x, at.y, at.z, 1.0]
        }),
        day: [
            s.sunlight,
            if overworld {
                frame.rain.clamp(0.0, 1.0)
            } else {
                0.0
            },
            s.cloud_shadows,
            rooms_step(frame, &s) as f32,
        ],
        clouds: weather.clouds.map_or([0.0; 4], |c| {
            // The picture repeats: a small offset keeps the shader's columns exact.
            let across = |v: f64| v.rem_euclid(f64::from(c.texel) * 256.0) as f32;
            [
                across(res.origin.x + c.offset.x),
                across(res.origin.z + c.offset.y),
                (f64::from(c.height) - res.origin.y) as f32,
                1.0 / c.texel,
            ]
        }),
        cloud_color: weather
            .clouds
            .map_or([0.0; 4], |c| [c.color.x, c.color.y, c.color.z, 0.8]),
        history: [0.0; 4],
    };
    let drawn = Drawn {
        vp,
        params: shown,
        pack: past.pack,
        scene: [res.revision, past.climate, past.materials],
    };
    let gathering = Gathering::of(past.video, s.mode, last.is_none());
    let history = History::after(past.last, seen, drawn, gathering.samples);
    let stands = last.is_some_and(|h| h.seen.vp == vp) && delta == Vec3::ZERO;
    let [ray0, ray_x, ray_y] = pixel_rays(inv_vp, full);
    let params = RtParams {
        ray0,
        ray_x,
        ray_y,
        prev_vp: prev_vp.to_cols_array_2d(),
        eye_delta: [delta.x, delta.y, delta.z, flag(last.is_some())],
        history: [
            history.still_limit() as f32,
            gathering.frames,
            flag(stands),
            gathering.samples as f32,
        ],
        ..shown
    };
    (params, history)
}

/// Which of the three passes an [`RtPhase`] records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtStage {
    /// Acceleration structures and lights ([`order::SCENE`]).
    Scene,
    /// The lit terrain ([`order::LIGHTING`]).
    Lighting,
    /// The water, and reflections on glass and ice ([`order::WATER`]).
    Water,
}

/// One of the ray-traced packs' phases. Make all three with [`RtPhase::set`].
pub struct RtPhase {
    renderer: Rc<RefCell<RtRenderer>>,
    stage: RtStage,
}

impl std::fmt::Debug for RtPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtPhase")
            .field("stage", &self.stage)
            .finish_non_exhaustive()
    }
}

impl RtPhase {
    /// The scene phase's name in `PhaseList` and GPU timings.
    pub const SCENE_NAME: &'static str = "shaderpack/rt-scene";
    /// The lighting phase's name.
    pub const LIGHTING_NAME: &'static str = "shaderpack/rt-lighting";
    /// The water phase's name.
    pub const WATER_NAME: &'static str = "shaderpack/rt-water";

    /// The three phases over one shared state, with their orders. Allocates nothing.
    #[must_use]
    pub fn set(
        core: ShaderCore,
        terrain: Rc<RefCell<TerrainRenderer>>,
    ) -> [(PhaseOrder, RtPhase); 3] {
        let renderer = Rc::new(RefCell::new(RtRenderer::new(core, terrain)));
        [
            (order::SCENE, RtStage::Scene),
            (order::LIGHTING, RtStage::Lighting),
            (order::WATER, RtStage::Water),
        ]
        .map(|(order, stage)| {
            (
                order,
                RtPhase {
                    renderer: Rc::clone(&renderer),
                    stage,
                },
            )
        })
    }

    /// Which pass this phase records.
    #[must_use]
    pub fn stage(&self) -> RtStage {
        self.stage
    }

    /// Lit frames recorded so far.
    #[must_use]
    pub fn frames_lit(&self) -> u64 {
        self.renderer.borrow().frames
    }

    /// Why the passes turned themselves off, if they did.
    #[must_use]
    pub fn failure(&self) -> Option<String> {
        self.renderer.borrow().failed.clone()
    }

    /// Whether anything is allocated (tests: off must hold nothing).
    #[must_use]
    pub fn allocated(&self) -> bool {
        self.renderer.borrow().allocated()
    }
}

impl RenderPhase for RtPhase {
    fn name(&self) -> &'static str {
        match self.stage {
            RtStage::Scene => Self::SCENE_NAME,
            RtStage::Lighting => Self::LIGHTING_NAME,
            RtStage::Water => Self::WATER_NAME,
        }
    }

    fn enabled(&self) -> bool {
        let renderer = self.renderer.borrow();
        match self.stage {
            // From the moment the pack is switched on (the pipelines are built then), and once more
            // after it stops, to free what it held.
            RtStage::Scene => {
                let on = renderer.core.ray_tracing().is_some() && renderer.failed.is_none();
                on || renderer.allocated()
            }
            RtStage::Lighting => renderer.running().is_some(),
            // Only after a lit frame (it reads what the lighting traced).
            RtStage::Water => renderer.lit && renderer.running().is_some(),
        }
    }

    fn needs_scene_color(&self) -> bool {
        matches!(self.stage, RtStage::Lighting | RtStage::Water)
    }

    fn resize(&mut self, _gpu: &Gpu, _width: u32, _height: u32) {
        let mut renderer = self.renderer.borrow_mut();
        renderer.targets = None;
        renderer.composite = None;
        renderer.water = None;
        renderer.history = None;
    }

    fn record(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        _view: &wgpu::TextureView,
        _cam: &Camera,
    ) {
        let mut renderer = self.renderer.borrow_mut();
        match self.stage {
            RtStage::Scene => renderer.record_scene_stage(gpu, enc),
            // Only reachable without scene colour, which these always ask for. Without the
            // water pass, the terrain must draw its own water.
            RtStage::Lighting | RtStage::Water => renderer.core.set_rt_water(false),
        }
    }

    fn record_scene(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        cam: &Camera,
        scene: &SceneTextures<'_>,
    ) {
        match self.stage {
            RtStage::Lighting => self
                .renderer
                .borrow_mut()
                .record_lighting(gpu, enc, view, cam, scene),
            RtStage::Water => self
                .renderer
                .borrow_mut()
                .record_water(gpu, enc, view, scene),
            RtStage::Scene => self.record(gpu, enc, view, cam),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::shaderpack::weather::{PackWeather, WeatherInputs};
    use crate::shaderpack::PackId;
    use bytemuck::Zeroable;
    use glam::{Vec2, Vec4};

    #[test]
    fn raytrace_wgsl_validates() {
        let source = shader_source();
        let module = wgpu::naga::front::wgsl::parse_str(&source)
            .unwrap_or_else(|error| panic!("{}", error.emit_to_string(&source)));
        wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap_or_else(|error| panic!("{}", error.emit_to_string(&source)));
        let entries: Vec<&str> = module
            .entry_points
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        for name in [
            "cs_gbuffer",
            "cs_rooms",
            "cs_trace",
            "cs_temporal",
            "cs_accumulate",
            "cs_atrous",
            "vs_full",
            "fs_composite",
            "fs_water",
        ] {
            assert!(entries.contains(&name), "{name} missing: {entries:?}");
        }
    }

    /// A pass that is cut into many submissions runs every pixel once and tells each which one it
    /// is, as it does whole.
    #[test]
    fn a_pass_in_parts_does_what_it_does_whole() {
        const COUNT_WGSL: &str = "
            override CANDIDATES: u32 = 0u;
            struct Part {
                origin: vec2<u32>,
                draw: u32,
            };
            var<immediate> part: Part;
            @group(0) @binding(0) var<storage, read_write> seen: array<atomic<u32>>;
            @group(1) @binding(0) var<uniform> size: vec4<u32>;
            @compute @workgroup_size(8, 8)
            fn cs_count(@builtin(global_invocation_id) at: vec3<u32>) {
                let id = part.origin + at.xy;
                if (all(id < size.xy)) {
                    let told = CANDIDATES + part.draw * 1000000u + id.x + id.y * 1000u;
                    atomicAdd(&seen[id.x + id.y * size.x], told);
                }
            }";
        let Ok(gpu) = Gpu::headless_ray_tracing(16, 16, crate::GpuOptions::default()) else {
            eprintln!("no GPU adapter; skipped");
            return;
        };
        if !gpu.device.features().contains(wgpu::Features::IMMEDIATES) {
            eprintln!("no immediates on this device; skipped");
            return;
        }
        let device = &gpu.device;
        let (width, height) = (100u32, 60u32);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(COUNT_WGSL.into()),
        });
        let counted = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: false },
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let layouts = [counted, uniform_buffer()].map(|ty| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: None,
                entries: &[entry(0, wgpu::ShaderStages::COMPUTE, ty)],
            })
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layouts[0]), Some(&layouts[1])],
            immediate_size: Traced::IMMEDIATE_SIZE,
        });
        let traced = Traced::new(device, &module, &layout, "cs_count", 7, &[]);
        let buffer = |size: u64, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let bytes = u64::from(width * height * 4);
        let size = buffer(
            16,
            wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        );
        gpu.queue
            .write_buffer(&size, 0, bytemuck::cast_slice(&[width, height, 0, 0]));
        let expected: Vec<u32> = (0..height)
            .flat_map(|y| (0..width).map(move |x| 7 + 3_000_000 + x + y * 1000))
            .collect();
        // Workgroups a submission takes: all 13 x 8 of them, some rows, a piece of a row, one.
        for (most, submissions) in [(104, 1), (30, 4), (5, 24), (1, 104)] {
            let seen = buffer(
                bytes,
                wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            );
            let copy = buffer(
                bytes,
                wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            );
            let groups = [(&layouts[0], &seen), (&layouts[1], &size)].map(|(layout, buffer)| {
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: buffer.as_entire_binding(),
                    }],
                })
            });
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            let mut pace = Pace::for_workgroups(most, 7);
            pace.begin_frame(Instant::now(), 1, (0, 0));
            pace.record(
                &gpu,
                &mut enc,
                &TracedPass {
                    label: "count",
                    traced: &traced,
                    groups: [&groups[0], &groups[1]],
                    size: (width, height),
                    draw: 3,
                },
            );
            enc.copy_buffer_to_buffer(&seen, 0, &copy, 0, bytes);
            let mut parts = gpu.take_frame_parts();
            parts.push(enc);
            assert_eq!(parts.len(), submissions, "{most} at a time");
            for part in parts {
                gpu.queue.submit(Some(part.finish()));
            }
            copy.map_async(wgpu::MapMode::Read, .., |mapped| mapped.expect("mapped"));
            device
                .poll(wgpu::PollType::wait_indefinitely())
                .expect("the GPU answers");
            let view = copy.get_mapped_range(..).expect("mapped");
            let seen: &[u32] = bytemuck::cast_slice(&view);
            assert!(seen == expected, "{most} at a time");
        }
    }

    /// Rays are traced only in the compute passes that [`Pace`] can cut into submissions: a ray
    /// anywhere else (a composite, a denoiser pass) would run for the whole screen in one piece.
    #[test]
    fn only_the_passes_that_can_be_cut_trace_rays() {
        use wgpu::naga;
        let source = shader_source();
        let module = naga::front::wgsl::parse_str(&source).expect("parses");
        let info = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .expect("validates");
        let scene: Vec<_> = module
            .global_variables
            .iter()
            .filter(|(_, var)| {
                matches!(
                    module.types[var.ty].inner,
                    naga::TypeInner::AccelerationStructure { .. }
                )
            })
            .map(|(handle, _)| handle)
            .collect();
        assert_eq!(scene.len(), 1, "one acceleration structure");
        let tracing: Vec<&str> = module
            .entry_points
            .iter()
            .enumerate()
            .filter(|(i, _)| {
                let uses = info.get_entry_point(*i);
                scene.iter().any(|&handle| !uses[handle].is_empty())
            })
            .map(|(_, entry)| entry.name.as_str())
            .collect();
        assert_eq!(tracing, ["cs_gbuffer", "cs_rooms", "cs_trace"]);
        let code = include_str!("raytrace.rs");
        for name in tracing {
            assert!(
                !code.contains(&format!("compute_pipeline(\"{name}\"")),
                "{name} is built as a `Traced` pass"
            );
        }
    }

    /// What [`trusted_module`] promises about the ray queries, read from the source: each starts
    /// after a `sound` test in the same function, and its loop first asks `spent` whether to end.
    #[test]
    fn every_ray_query_is_sound_and_ends() {
        let mut queries = 0;
        for body in WGSL.split("\nfn ").skip(1) {
            let name = body.split('(').next().unwrap_or_default();
            let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
            let starts: Vec<usize> = body
                .match_indices("rayQueryInitialize(")
                .map(|(at, _)| at)
                .collect();
            let loops: Vec<&str> = body.split("while (").skip(1).collect();
            assert!(!body.contains("loop {"), "{name}: a bare loop");
            assert_eq!(starts.len(), loops.len(), "{name}: one loop per ray query");
            if let Some(&first) = starts.first() {
                assert_eq!(starts.len(), 1, "{name}: one ray query per function");
                assert!(
                    body[..first].contains("if (!sound("),
                    "{name}: no `sound` test"
                );
            }
            for text in loops {
                queries += 1;
                let lines: Vec<&str> = text.lines().map(str::trim).take(4).collect();
                assert_eq!(
                    lines,
                    [
                        "rayQueryProceed(&rq)) {",
                        "if (spent()) {",
                        "rayQueryTerminate(&rq);",
                        "continue;",
                    ],
                    "{name}: the loop does not end by itself"
                );
            }
        }
        assert_eq!(queries, WGSL.matches("rayQueryInitialize(").count());
        assert!(queries >= 5, "{queries} ray queries found");
    }

    #[test]
    fn the_params_match_the_wgsl_struct() {
        // A matrix and 22 vec4s.
        assert_eq!(std::mem::size_of::<RtParams>(), 64 + 22 * 16);
    }

    /// The lighting history ends where the time or the weather jumps, and only there.
    #[test]
    fn a_jump_in_time_or_weather_drops_the_lighting_history() {
        let at = |ticks: f32, rain: f32| {
            let (y, x) = (ticks * 0.000_261_8).sin_cos();
            LightState {
                sun_dir: Vec3::new(x, y, 0.0),
                rain,
                thunder: 0.0,
            }
        };
        // A tick, and ten of them in one long frame.
        assert!(at(1001.0, 0.01).follows(&at(1000.0, 0.0)));
        assert!(at(1010.0, 0.1).follows(&at(1000.0, 0.0)));
        // A minute, half a day, and a rain switched on.
        assert!(!at(2200.0, 0.0).follows(&at(1000.0, 0.0)));
        assert!(!at(13_000.0, 0.0).follows(&at(1000.0, 0.0)));
        assert!(!at(1001.0, 1.0).follows(&at(1000.0, 0.0)));
    }

    fn seen() -> Seen {
        Seen {
            vp: Mat4::IDENTITY,
            eye: DVec3::new(100.0, 70.0, -20.0),
            full: (1280, 720),
            scale: 1,
            mode: RtMode::RayTraced,
            light: LightState {
                sun_dir: Vec3::Y,
                rain: 0.0,
                thunder: 0.0,
            },
            cut: 3,
            world: 1,
        }
    }

    fn drawn() -> Drawn {
        Drawn {
            vp: Mat4::IDENTITY,
            params: RtParams::zeroed(),
            pack: Some(PackFrameUniform::zeroed()),
            scene: [5, 1, 0],
        }
    }

    /// The light starts over at a cut, in another world, after a far jump, at another size and in
    /// another mode, and it goes on through everything else, a step back in time included.
    #[test]
    fn the_light_starts_over_at_a_cut_and_only_there() {
        let last = seen();
        let step = Seen {
            vp: Mat4::from_rotation_y(0.4),
            eye: last.eye + DVec3::new(1.5, 0.4, 0.0),
            ..last
        };
        assert!(step.follows(&last), "a step and a turn");
        for (what, next) in [
            ("a cut", Seen { cut: 4, ..last }),
            ("another world", Seen { world: 2, ..last }),
            (
                "a far jump",
                Seen {
                    eye: last.eye + DVec3::X * 60.0,
                    ..last
                },
            ),
            (
                "another size",
                Seen {
                    full: (1920, 1080),
                    ..last
                },
            ),
            ("half resolution", Seen { scale: 2, ..last }),
            (
                "path tracing",
                Seen {
                    mode: RtMode::PathTraced,
                    ..last
                },
            ),
        ] {
            assert!(!next.follows(&last), "{what}");
        }
    }

    /// A picture that stays the same is averaged for longer and longer, from the frame it stood
    /// still in; any change brings the usual limits back at once. The random numbers go on, and
    /// start over with the light.
    #[test]
    fn a_picture_that_stands_still_is_averaged_longer_and_longer() {
        // Another block somewhere, a running clock, a turn of the head.
        let block = Drawn {
            scene: [6, 1, 0],
            ..drawn()
        };
        let clock = Drawn {
            pack: Some(PackFrameUniform {
                time: [0.01, 0.0, 0.0, 0.0],
                ..PackFrameUniform::zeroed()
            }),
            ..drawn()
        };
        let turn = Drawn {
            vp: Mat4::from_rotation_y(0.01),
            ..drawn()
        };
        for samples in [1, 3, 31] {
            let after = |last: Option<&History>, seen, drawn| {
                let next = History::after(last, seen, drawn, samples);
                assert_eq!(next.samples, samples);
                next
            };
            let mut last = after(None, seen(), drawn());
            assert_eq!((last.first, last.still), (0, 0));
            for n in 1..=3000 {
                last = after(Some(&last), seen(), drawn());
                assert_eq!((last.first, last.still), (n * samples, n * samples));
                let all = ((n + 1) * samples).min(STILL_LIMIT);
                assert_eq!(last.still_limit(), all, "nothing else was ever lit");
            }
            for change in [block, clock, turn] {
                let mut next = after(Some(&last), seen(), change);
                assert_eq!((next.first, next.still), (3001 * samples, 0));
                assert_eq!(next.still_limit(), 0, "the usual limits hold");
                // It stands still again: the light from before the change fades out.
                for n in 1..=100 {
                    next = after(Some(&next), seen(), change);
                    let half = (n * samples / 2).min(STILL_LIMIT);
                    assert_eq!(next.still_limit(), half);
                }
            }
            let cut = after(Some(&last), Seen { cut: 4, ..seen() }, drawn());
            assert_eq!((cut.first, cut.still), (0, 0));
        }
    }

    /// On the screen a frame traces one sample. Those of a video trace so many for each second of
    /// it, whatever its rate, and average them over as long as on the screen, in seconds.
    #[test]
    fn a_video_gets_the_same_light_at_every_rate() {
        let screen = Gathering {
            samples: 1,
            frames: 1.0,
        };
        for (mode, usual, seconds) in [
            (RtMode::RayTraced, 24.0, 0.08),
            (RtMode::PathTraced, 48.0, 0.16),
        ] {
            assert_eq!(Gathering::of(None, mode, true), screen);
            for rate in [
                1.0, 24.0, 30.0, 60.0, 120.0, 240.0, 1000.0, 2000.0, 60_000.0,
            ] {
                let of = |samples_per_second: f32, starts_over: bool| {
                    let video = VideoLight {
                        frames_per_second: rate,
                        samples_per_second,
                    };
                    Gathering::of(Some(video), mode, starts_over)
                };
                assert_eq!(of(0.0, true), screen, "as on the screen");
                for wanted in [300.0, 600.0, 3600.0] {
                    let case = format!("{mode:?}, {rate} frames, {wanted} samples a second");
                    let video = of(wanted, false);
                    let share = (wanted / rate).clamp(1.0, MOST_SAMPLES as f32);
                    assert_eq!(video.samples % 2, 1, "{case}");
                    assert!((video.samples as f32 - share).abs() <= 1.0, "{case}");
                    let memory: f32 = rate * seconds;
                    let frames = video.frames * usual;
                    assert!(
                        (frames - memory.clamp(1.0, 4.0 * usual)).abs() < 1e-3,
                        "{case}"
                    );
                    // Nothing to go on from: more, never fewer.
                    let first = of(wanted, true);
                    assert_eq!(first.frames, video.frames, "{case}");
                    assert!(first.samples >= video.samples, "{case}");
                    assert!(first.samples <= MOST_SAMPLES, "{case}");
                }
            }
        }
    }

    /// The two top bits of a hit's light word are the shader's own flags. A vertex fills that byte
    /// with the kind of a light or glossy block, which stays below them, or with how far a plant
    /// sways, which must not reach them: leaves would count as seen through water.
    #[test]
    fn a_plants_sway_does_not_reach_the_light_words_flags() {
        use crate::terrain::phase::pack::{material, PackQuad};
        let leaves = PackQuad {
            flat_shade: true,
            material: material::LEAVES,
            half: 0,
        };
        assert_eq!(leaves.light_meta(1.0), [material::LEAVES, 255]);
        let kinds = [material::light_kind::MAX, material::gloss_kind::GLASS];
        assert!(kinds.iter().all(|&kind| kind < 64));
        assert!(WGSL.contains("| (l0 & 0x3f070000u);"));
        assert!(WGSL.contains("return (light >> 24u) & 63u;"));
    }

    /// The rooms' pass costs nothing by night, in the Nether and the End, and without its rays.
    #[test]
    fn rooms_get_daylight_only_by_day_in_the_overworld() {
        let day = PackFrame::default();
        let night = PackFrame { day: 0.0, ..day };
        let settings = RayTracingSettings::default();
        assert!(settings.ambient_occlusion && settings.mode == RtMode::RayTraced);
        assert_eq!(rooms_step(&day, &settings), 2);
        let more_samples = RayTracingSettings {
            light_samples: 2,
            ..settings
        };
        assert_eq!(rooms_step(&day, &more_samples), 1);
        assert_eq!(rooms_step(&night, &settings), 0);
        for dimension in [Dimension::Nether, Dimension::End] {
            assert_eq!(rooms_step(&PackFrame { dimension, ..day }, &settings), 0);
        }
        let no_occlusion = RayTracingSettings {
            ambient_occlusion: false,
            ..settings
        };
        assert_eq!(rooms_step(&day, &no_occlusion), 0);
        let path_traced = RayTracingSettings {
            mode: RtMode::PathTraced,
            ..no_occlusion
        };
        assert_eq!(rooms_step(&day, &path_traced), 2);
    }

    /// The puddles' noise is whole-number arithmetic up to its last step, so every graphics card
    /// puts them at the same places, on either side of the scene's corner too.
    #[test]
    fn every_graphics_card_puts_the_puddles_at_the_same_places() {
        fn pcg(v: u32) -> u32 {
            let s = v.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
            let w = ((s >> ((s >> 28) + 4)) ^ s).wrapping_mul(277_803_737);
            (w >> 22) ^ w
        }
        fn lattice(x: i32, z: i32, n: i32) -> f32 {
            let cell = x.rem_euclid(n) as u32 + z.rem_euclid(n) as u32 * 1024;
            (pcg(cell) >> 8) as f32 / 16_777_216.0
        }
        fn noise(p: Vec2, n: i32) -> f32 {
            let q = p * (n as f32 / 1024.0);
            let (i, f) = (q.floor(), q - q.floor());
            let u = f * f * (Vec2::splat(3.0) - 2.0 * f);
            let (x, z) = (i.x as i32, i.y as i32);
            let near = lattice(x, z, n) * (1.0 - u.x) + lattice(x + 1, z, n) * u.x;
            let far = lattice(x, z + 1, n) * (1.0 - u.x) + lattice(x + 1, z + 1, n) * u.x;
            near * (1.0 - u.y) + far * u.y
        }
        let Some(gpu) = materials::tests::device() else {
            return;
        };
        let function = |name: &str| {
            let start = WGSL.find(&format!("fn {name}(")).expect("the function");
            let end = start + WGSL[start..].find("\n}\n").expect("its end") + 3;
            &WGSL[start..end]
        };
        let count = 512u32;
        let source = format!(
            "{}{}{}\n\
             @group(0) @binding(0) var<storage, read_write> out: array<f32>;\n\
             @compute @workgroup_size(1) fn cs(@builtin(global_invocation_id) id: vec3<u32>) {{\n\
             let i = i32(id.x);\n\
             let n = select(174, 625, (i & 1) == 1);\n\
             out[id.x * 2u] = lattice(vec2<i32>(i * 7 % n - n / 2, i * 13 % (2 * n) - n / 3), n);\n\
             let at = vec2<f32>(f32(i) * 4.375 - 600.0, 1600.0 - f32(i) * 4.25);\n\
             out[id.x * 2u + 1u] = vnoise(at, n);\n\
             }}\n",
            function("pcg"),
            function("lattice"),
            function("vnoise"),
        );
        let words = materials::tests::run(&gpu, &source, &[], (count, 1), count as usize * 2);
        for i in 0..count as i32 {
            let n = if i & 1 == 1 { 625 } else { 174 };
            let there = f32::from_bits(words[i as usize * 2]);
            let here = lattice(i * 7 % n - n / 2, i * 13 % (2 * n) - n / 3, n);
            assert_eq!(there, here, "lattice point {i}");
            let there = f32::from_bits(words[i as usize * 2 + 1]);
            let at = Vec2::new(i as f32 * 4.375 - 600.0, 1600.0 - i as f32 * 4.25);
            let here = noise(at, n);
            assert!(
                (there - here).abs() < 1e-3,
                "noise at {at}: {there}, not {here}"
            );
        }
        eprintln!("same puddles on {}", gpu.adapter_info().name);
    }

    #[test]
    fn the_orders_sit_around_the_terrain() {
        use crate::PhaseOrder;
        assert!(order::SCENE < super::super::order::SHADOW);
        assert!(order::LIGHTING > PhaseOrder::TERRAIN_CUTOUT);
        assert!(order::LIGHTING < PhaseOrder::ENTITIES);
        assert!(order::WATER > PhaseOrder::TERRAIN_TRANSLUCENT);
        assert!(order::WATER < PhaseOrder::TEMPORAL_AA);
    }

    /// The pack's own rain is built last: a world is ray traced by then, with vanilla's rain. A
    /// pack that goes off meanwhile throws it away. Else the next world has it from the start.
    #[test]
    fn the_packs_own_rain_follows_the_passes() {
        let Ok(mut gpu) = Gpu::headless_ray_tracing(16, 16, crate::GpuOptions::default()) else {
            eprintln!("SKIP: no graphics adapter");
            return;
        };
        if !gpu.supports_ray_tracing() {
            eprintln!("SKIP: no ray queries");
            return;
        }
        let atlas = mc_assets::Atlas {
            texture: vec![255; 16],
            mipmaps: Vec::new(),
            w: 2,
            h: 2,
        };
        let core = ShaderCore::new();
        let weather = PackWeather::new(core.clone());
        let terrain = Rc::new(RefCell::new(TerrainRenderer::new(&gpu, &atlas)));
        let set = RtPhase::set(core.clone(), terrain);
        let renderer = Rc::clone(&set[0].1.renderer);
        let mut phases = crate::PhaseList::new();
        for (order, phase) in set {
            phases.insert(order, Box::new(phase));
        }
        let switch = |on: bool| {
            core.set_active(on.then_some(PackId::RayTraced));
            core.set_ray_tracing(on.then(RayTracingSettings::default));
        };
        // Draws a frame: whether it is ray traced, and whether its rain is the pack's own.
        let started = Instant::now();
        let mut frame = |in_world: bool| {
            assert!(started.elapsed() < Duration::from_secs(300), "too long");
            let seen = PackFrame {
                in_world,
                width: 16,
                height: 16,
                ..PackFrame::default()
            };
            core.set_frame(&gpu, seen);
            let traced = core.running_ray_tracing().is_some();
            let own = weather.frame(&gpu, None, WeatherInputs::default());
            let target = gpu.acquire().expect("a frame");
            phases.render(&gpu, target.view(), &Camera::default(), 0.0);
            target.present(&gpu.queue);
            let _ = gpu.device.poll(wgpu::PollType::wait_indefinitely());
            std::thread::sleep(Duration::from_millis(1));
            (traced, own)
        };

        switch(true);
        let mut before = Vec::new();
        while !before.contains(&(true, true)) {
            before.push(frame(true));
        }
        assert!(before.contains(&(true, false)), "the passes did not wait");
        assert!(!core.ray_tracing_is_coming());

        // On the title screen: the one for the next world.
        frame(false);
        assert!(renderer.borrow().making.is_some() && core.ray_tracing_is_coming());
        switch(false);
        while renderer.borrow().making.is_some() {
            frame(false);
        }
        assert!(core.take_rain().is_none(), "thrown away with the pack");

        switch(true);
        frame(false);
        while core.ray_tracing_is_coming() {
            frame(false);
        }
        assert_eq!(frame(true), (true, true));
    }

    /// The first-person view carries vanilla's `translate(0, 0, -0.1)` (and bobbing): rebuilt
    /// pixels must be relative to the eye the raster used, and a pixel's ray must point at what
    /// the raster drew there.
    #[test]
    fn pixels_rebuild_from_the_raster_eye() {
        let mut cam = Camera {
            yaw: 30.0,
            pitch: 25.0,
            jitter: Vec2::new(0.0007, -0.0004),
            ..Camera::default()
        };
        cam.update();
        let bob = Mat4::from_rotation_z(0.01) * Mat4::from_translation(Vec3::new(0.02, -0.03, 0.0));
        cam.view = bob * Mat4::from_translation(Vec3::new(0.0, 0.0, -0.1)) * cam.view;
        let (offset, to_eye) = raster_eye(&cam);
        let inv_vp = (cam.jittered_proj() * cam.view * to_eye).inverse();
        let full = (1920, 1080);
        let [ray0, ray_x, ray_y] = pixel_rays(inv_vp, full).map(Vec4::from);
        // What `pixel_ray` and `view_depth` compute.
        let pixel_ray = |px: Vec2| (ray0 + ray_x * px.x + ray_y * px.y).truncate();
        let view_depth = |depth: f32| 1.0 / (depth * ray_x.w + ray_y.w);
        let raster = cam.jittered_proj() * cam.view;
        for point in [
            Vec3::new(0.3, -1.6, 2.5),
            Vec3::new(-4.0, -1.62, 6.0),
            Vec3::new(2.0, 3.0, 20.0),
        ] {
            // Where the raster drew this camera-relative point, and at which depth.
            let clip = raster * point.extend(1.0);
            let ndc = clip.truncate() / clip.w;
            let px = Vec2::new(
                (ndc.x + 1.0) * 0.5 * full.0 as f32,
                (1.0 - ndc.y) * 0.5 * full.1 as f32,
            );
            let deep = view_depth(ndc.z);
            assert!((deep - clip.w).abs() < 1e-3, "{deep} vs {}", clip.w);
            let rebuilt = pixel_ray(px) * deep;
            let from_eye = point - offset;
            assert!(
                (rebuilt - from_eye).length() < 1e-3,
                "{rebuilt} vs {from_eye}"
            );
            let dir = pixel_ray(px).normalize();
            assert!(
                dir.dot(from_eye.normalize()) > 0.99999,
                "{dir} vs {from_eye}"
            );
        }
    }
}
