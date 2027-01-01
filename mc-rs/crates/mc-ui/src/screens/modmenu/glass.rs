//! The menu's render phase: Aero liquid glass over the game's own frame, then the menu content.
//!
//! The glass is a direct WGSL port of the `FRAGMENT` shader in
//! the Aero web prototype's `glass.js` (rounded-rect SDF masks with anti-aliasing, the edge
//! factor, the lens pull and three time-animated waves, the RGB prism, mip-bias frost, the
//! `pow(causticWave, 14)` caustic, the edge tint and the `uDim` darkening). What glass.js needs
//! a screen capture, a pointer-free history texture and a cursor mask for, this phase gets for
//! free: it owns the frame. It opts into [`RenderPhase::needs_scene_color`], so the phase list
//! hands it the frame as drawn so far (world, hand, HUD); it copies that into a mipmapped
//! texture, builds the mip chain with a few box-filter passes (wgpu has no automatic mipmaps),
//! and samples it with `textureSampleBias` exactly where glass.js uses `texture2D(.., bias)`.
//!
//! Two deliberate additions, both needed by the open animation: each rectangle carries an
//! alpha that scales its mask, and the dim and strength are ramped by the caller.
//!
//! The mod menu itself uses the newer glass of [`lens`](super::lens): a frame with
//! [`GlassFrame::sharp`] draws its [`GlassFrame::elements`] between its content instead of `rects`.
//!
//! **Cost when closed: none.** [`RenderPhase::enabled`] is false, so the phase list skips it
//! and, with no phase asking for the scene, takes its normal direct-to-swapchain path.

use mc_assets::TextureMetadata;
use mc_render::shared_parts::{PipelineKey, PipelineMaker};
use mc_render::{Camera, DepthAttachment, Gpu, RenderPhase, SceneTextures};

use super::lens::{self, GlassElement};
use crate::widget::{DrawList, ScaledResolution, UiRenderer};

/// glass.js `MAX_RECTS`.
pub const MAX_RECTS: usize = 24;
/// Mip levels built for the frost (bias reaches about 2.7).
const MIP_LEVELS: u32 = 6;

/// The `FRAGMENT` shader of glass.js, ported to WGSL line for line where WGSL allows.
const GLASS_WGSL: &str = r#"
const MAX_RECTS: u32 = 24u;

struct Glass {
    resolution: vec2<f32>,   // uResolution: canvas size, render px
    px_per_dip: f32,         // uPxPerDip
    time: f32,               // uTime
    dim: f32,                // uDim
    strength: f32,           // uStrength
    frost: f32,              // uFrost: mip bias inside glass, higher is frostier
    count: u32,              // uCount
    rects: array<vec4<f32>, 24>,   // uRects
    params: array<vec4<f32>, 24>,  // x = uRadii[i]; y = this port's open-animation alpha
};

@group(0) @binding(0) var<uniform> g: Glass;
@group(0) @binding(1) var u_scene: texture_2d<f32>;   // uScene: the frame behind the glass
@group(0) @binding(2) var u_scene_sampler: sampler;

@vertex
fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    var corners = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0, 1.0),
        vec2<f32>(3.0, 1.0),
    );
    return vec4<f32>(corners[index], 0.0, 1.0);
}

// vec2 sceneUv(vec2 px) { return clamp(uTexOrigin + px * uTexScale, 0.0, 1.0); }
// The scene is this frame, so uTexOrigin = 0 and uTexScale = 1 / uResolution.
fn scene_uv(px: vec2<f32>) -> vec2<f32> {
    return clamp(px / g.resolution, vec2<f32>(0.0), vec2<f32>(1.0));
}

fn rounded_distance(p: vec2<f32>, rect: vec4<f32>, radius: f32) -> f32 {
    let half_size = rect.zw * 0.5;
    let r = min(radius, min(half_size.x, half_size.y));
    let q = abs(p - (rect.xy + half_size)) - half_size + r;
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2<f32>(0.0))) - r;
}

@fragment
fn fs(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    // vec2 local = vec2(gl_FragCoord.x, uResolution.y - gl_FragCoord.y): WGSL's position is
    // already top-left based.
    let local = frag.xy;
    let base = textureSampleBias(u_scene, u_scene_sampler, scene_uv(local), 0.4).rgb;
    let shade = 1.0 - g.dim;

    var glass_mask = 0.0;
    var edge = 0.0;
    var lens = vec2<f32>(0.0);
    var lens_weight = 0.0;
    let aa = 1.2 * g.px_per_dip;
    for (var i = 0u; i < min(g.count, MAX_RECTS); i = i + 1u) {
        let rect = g.rects[i];
        let d = rounded_distance(local, rect, g.params[i].x);
        let mask = (1.0 - smoothstep(-aa, aa, d)) * g.params[i].y;
        // `if (mask <= 0.0) continue;` as a plain `if`, which keeps the samples below in
        // uniform control flow.
        if (mask > 0.0) {
            glass_mask = max(glass_mask, mask);
            edge = max(edge, mask * (1.0 - smoothstep(0.0, min(min(rect.z, rect.w) * 0.2, 36.0 * g.px_per_dip), max(0.0, -d))));
            lens = lens + (local - (rect.xy + rect.zw * 0.5)) / max(rect.zw, vec2<f32>(1.0)) * mask;
            lens_weight = lens_weight + mask;
        }
    }
    lens = lens / max(lens_weight, 0.001);

    let dip = local / g.px_per_dip;
    let wave_a = sin(dip.y * 0.011 + g.time * 0.34);
    let wave_b = cos(dip.x * 0.0085 - g.time * 0.28);
    let wave_c = sin((dip.x + dip.y) * 0.005 + g.time * 0.21);
    let bend = vec2<f32>(wave_a + wave_c * 0.5, wave_b + wave_c * 0.35) * (2.2 + edge * 4.4) + lens * (3.0 + edge * 9.0);
    let bent_px = local + bend * g.strength * g.px_per_dip;

    let pulse = 0.5 + 0.5 * sin((dip.x - dip.y) * 0.003 + g.time * 0.2);
    let prism = vec2<f32>(1.0, 0.3) * (2.0 + edge * 3.0 + pulse * 0.5) * g.strength * g.px_per_dip;
    let bias = g.frost + edge * 0.8;

    var refracted: vec3<f32>;
    refracted.r = textureSampleBias(u_scene, u_scene_sampler, scene_uv(bent_px + prism), bias).r;
    refracted.g = textureSampleBias(u_scene, u_scene_sampler, scene_uv(bent_px), bias).g;
    refracted.b = textureSampleBias(u_scene, u_scene_sampler, scene_uv(bent_px - prism), bias).b;

    let caustic_wave = 0.5 + 0.5 * sin(dip.x * 0.018 + wave_a * 2.0 + g.time * 0.44);
    refracted = refracted + pow(caustic_wave, 14.0) * (0.018 + edge * 0.04) * g.strength * vec3<f32>(1.0, 0.95, 0.82);
    refracted = refracted + edge * vec3<f32>(0.02, 0.03, 0.045);

    // glass.js returns `base * shade` early when glassMask < .001. WGSL wants the samples
    // above in uniform control flow, so both answers exist and the mask picks.
    let glass = mix(base, refracted, glass_mask) * shade;
    return vec4<f32>(select(glass, base * shade, glass_mask < 0.001), 1.0);
}
"#;

/// Scene copy and box-filter downsampling for the mip chain.
const MIP_WGSL: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var lin: sampler;

@vertex
fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    var corners = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0, 1.0),
        vec2<f32>(3.0, 1.0),
    );
    return vec4<f32>(corners[index], 0.0, 1.0);
}

// Level 0: an exact 1:1 copy of the scene snapshot.
@fragment
fn fs_copy(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(src, vec2<i32>(p.xy), 0);
}

// Level n from n-1: one bilinear tap at the centre of each 2x2 footprint is a box filter.
@fragment
fn fs_down(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let dst = max(vec2<u32>(1u), textureDimensions(src) / 2u);
    return textureSampleLevel(src, lin, p.xy / vec2<f32>(dst), 0.0);
}

// The same for the bevelled glass's wide blur: four bilinear taps that weigh the 4x4 texels around
// the footprint 1-3-3-1 each way. Level after level that nears a Gaussian, so neither the texels
// nor their crawling under a moving camera show.
@fragment
fn fs_soft(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let size = vec2<f32>(textureDimensions(src));
    let dst = max(vec2<f32>(1.0), floor(size * 0.5));
    let uv = p.xy / dst;
    let o = 0.75 / size;
    return 0.25 * (textureSampleLevel(src, lin, uv + vec2<f32>(-o.x, -o.y), 0.0)
        + textureSampleLevel(src, lin, uv + vec2<f32>(o.x, -o.y), 0.0)
        + textureSampleLevel(src, lin, uv + vec2<f32>(-o.x, o.y), 0.0)
        + textureSampleLevel(src, lin, uv + vec2<f32>(o.x, o.y), 0.0));
}
"#;

/// The pipelines that fill the mip chain, for one scene format.
struct MipPipelines {
    format: wgpu::TextureFormat,
    /// Level 0: the scene itself.
    copy: wgpu::RenderPipeline,
    /// A level from the one above it: a box filter.
    down: wgpu::RenderPipeline,
    /// The same with a wider, smoother filter, for [`GlassFrame::sharp`] frames.
    soft: wgpu::RenderPipeline,
}

/// One glass pane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassRect {
    /// `x, y, w, h` in physical pixels.
    pub rect: [f32; 4],
    /// Corner radius in physical pixels.
    pub radius: f32,
    /// The pane's opacity (open animation), `0..=1`.
    pub alpha: f32,
}

/// The glass uniforms for one frame.
#[derive(Debug, Clone, PartialEq)]
pub struct GlassFrame {
    /// The panes (at most [`MAX_RECTS`]).
    pub rects: Vec<GlassRect>,
    /// `uDim`: darkening of the whole frame (glass.js default 0.35).
    pub dim: f32,
    /// `uStrength`: refraction strength (glass.js default 1).
    pub strength: f32,
    /// `uFrost`: mip bias inside the glass (glass.js default 1.5).
    pub frost: f32,
    /// `uPxPerDip`.
    pub px_per_dip: f32,
    /// `uTime` in seconds.
    pub time: f32,
    /// Where the light on the bevelled glass gathers, in physical pixels: the menu lets it follow
    /// the pointer.
    pub light: [f32; 2],
    /// Bevelled glass, drawn between the content's vertices ([`GlassElement::at`], in order).
    pub elements: Vec<GlassElement>,
    /// Draw `elements` over the frame as sharp as it is; `rects` and `frost` are not used.
    pub sharp: bool,
}

impl Default for GlassFrame {
    fn default() -> Self {
        GlassFrame {
            rects: Vec::new(),
            dim: 0.0,
            strength: 1.0,
            frost: 1.5,
            px_per_dip: 1.0,
            time: 0.0,
            light: [-1.0e4, -1.0e4],
            elements: Vec::new(),
            sharp: false,
        }
    }
}

impl GlassFrame {
    /// Whether the glass pass has anything to do (otherwise only the content is drawn).
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.dim > 0.0
            || self.rects.iter().any(|r| r.alpha > 0.0)
            || self.elements.iter().any(|e| e.alpha > 0.0)
    }

    /// The uniform block's bytes (800, std140-compatible).
    #[must_use]
    pub fn uniform_bytes(&self, width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(800);
        let mut f = |v: f32| out.extend_from_slice(&v.to_le_bytes());
        f(width as f32);
        f(height as f32);
        f(self.px_per_dip.max(0.01));
        f(self.time);
        f(self.dim);
        f(self.strength);
        f(self.frost);
        let count = self.rects.len().min(MAX_RECTS) as u32;
        out.extend_from_slice(&count.to_le_bytes());
        for i in 0..MAX_RECTS {
            let rect = self.rects.get(i).map_or([0.0; 4], |r| r.rect);
            for v in rect {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        for i in 0..MAX_RECTS {
            let (radius, alpha) = self
                .rects
                .get(i)
                .map_or((0.0, 0.0), |r| (r.radius, r.alpha.clamp(0.0, 1.0)));
            for v in [radius, alpha, 0.0, 0.0] {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        out
    }
}

struct MipChain {
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    _texture: wgpu::Texture,
    /// The whole chain, sampled by the glass passes.
    full_view: wgpu::TextureView,
    /// The chain's first level: 0 (a copy of the scene), or 1 (half its size) for the bevelled
    /// glass, which reads the scene itself.
    first_level: u32,
    /// One single-level view per mip, as render targets.
    level_views: Vec<wgpu::TextureView>,
    /// `down_groups[n]` samples `level_views[n]` (to draw the next one).
    down_groups: Vec<wgpu::BindGroup>,
    /// What reads the scene, for the scene it was made for: the same texture frame after frame.
    from_scene: Option<FromScene>,
    glass_group: wgpu::BindGroup,
    /// The panes' blur ([`lens::pane_lod`]), made from the chain each frame.
    frost_view: wgpu::TextureView,
    /// The level of the chain it is as large as.
    frost_level: u32,
    /// What that pass reads: the bevelled glass's uniform and the chain.
    frost_group: wgpu::BindGroup,
}

impl MipChain {
    /// How many levels there are, the scene itself (level 0) included.
    fn levels(&self) -> u32 {
        self.first_level + self.level_views.len() as u32
    }
}

/// The bind groups that hold the scene's texture.
struct FromScene {
    scene: wgpu::TextureView,
    /// For the pass that draws the chain's first level.
    source_group: wgpu::BindGroup,
    /// What the bevelled glass reads: its uniform, the chain, the panes' blur and the scene.
    lens_group: wgpu::BindGroup,
}

/// The bevelled glass's pipelines and buffers ([`lens`]).
struct LensPass {
    view: wgpu::Buffer,
    instances: wgpu::Buffer,
    /// How many instances the buffer holds.
    capacity: usize,
    layout: wgpu::BindGroupLayout,
    /// `None` until the first frame with such glass.
    pipelines: Option<LensPipelines>,
}

struct LensPipelines {
    elements: wgpu::RenderPipeline,
    dim: wgpu::RenderPipeline,
    frost: wgpu::RenderPipeline,
}

/// The mod menu's render phase. Register at `PhaseOrder(PhaseOrder::UI.0 + 50)`, after the UI.
pub struct ModMenuPhase {
    active: bool,
    glass: GlassFrame,
    /// A private UI renderer for the menu content (its own projection: physical pixels).
    pub renderer: UiRenderer,
    list: DrawList,
    spare: DrawList,
    /// `list` is not on the graphics card yet.
    fresh: bool,
    resolution: Option<(u32, u32)>,
    uniform: wgpu::Buffer,
    glass_layout: wgpu::BindGroupLayout,
    mip_layout: wgpu::BindGroupLayout,
    /// `None` until the first frame with the flat glass.
    glass_pipeline: Option<wgpu::RenderPipeline>,
    mip_pipelines: Option<MipPipelines>,
    sampler: wgpu::Sampler,
    mips: Option<MipChain>,
    lens: LensPass,
}

impl std::fmt::Debug for ModMenuPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModMenuPhase")
            .field("active", &self.active)
            .field("glass", &self.glass)
            .finish_non_exhaustive()
    }
}

/// The label and the source of a shader.
type Shader = (&'static str, &'static str);

/// One of the pipelines every glass phase has, shared by all of them.
fn fullscreen_pipeline(
    maker: &PipelineMaker,
    label: &'static str,
    layout: &wgpu::BindGroupLayout,
    (shader, source): Shader,
    (vertex, fragment): (&str, &str),
    format: wgpu::TextureFormat,
    samples: u32,
) -> wgpu::RenderPipeline {
    let key = PipelineKey {
        label,
        variant: 0,
        format,
        samples,
        depth: false,
    };
    maker.pipeline(key, || {
        let shader = &maker.shader(shader, source);
        let pipeline_layout =
            maker
                .device
                .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some(label),
                    bind_group_layouts: &[Some(layout)],
                    immediate_size: 0,
                });
        maker
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some(vertex),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState {
                    count: samples,
                    ..wgpu::MultisampleState::default()
                },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some(fragment),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
    })
}

/// A render pass that clears and fills one mip level.
fn mip_pass<'e>(
    enc: &'e mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
) -> wgpu::RenderPass<'e> {
    enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("modmenu glass mip"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

fn texture_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn sampler_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

/// A uniform, the blur chain and its sampler.
fn chain_entries() -> [wgpu::BindGroupLayoutEntry; 3] {
    [
        wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        },
        texture_entry(1),
        sampler_entry(2),
    ]
}

/// What fills [`chain_entries`].
fn chain_resources<'a>(
    uniform: &'a wgpu::Buffer,
    chain: &'a wgpu::TextureView,
    sampler: &'a wgpu::Sampler,
) -> [wgpu::BindGroupEntry<'a>; 3] {
    [
        wgpu::BindGroupEntry {
            binding: 0,
            resource: uniform.as_entire_binding(),
        },
        wgpu::BindGroupEntry {
            binding: 1,
            resource: wgpu::BindingResource::TextureView(chain),
        },
        wgpu::BindGroupEntry {
            binding: 2,
            resource: wgpu::BindingResource::Sampler(sampler),
        },
    ]
}

/// Elements the instance buffer starts with room for.
const FIRST_INSTANCES: usize = 128;

fn instance_buffer(gpu: &Gpu, capacity: usize) -> wgpu::Buffer {
    gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("modmenu lens instances"),
        size: (capacity * lens::INSTANCE_BYTES) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// The layout of a bind group with `entries`.
fn group_layout(
    device: &wgpu::Device,
    label: &str,
    entries: &[wgpu::BindGroupLayoutEntry],
) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(label),
        entries,
    })
}

/// The layout of a uniform, the blur chain and its sampler.
fn chain_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    group_layout(device, "modmenu glass group", &chain_entries())
}

/// The layout of a level of the blur chain, for the next one.
fn mip_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    group_layout(
        device,
        "modmenu mip group",
        &[texture_entry(0), sampler_entry(1)],
    )
}

/// The layout of what the bevelled glass reads: the chain, the panes' blur and the scene.
fn lens_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let mut entries = chain_entries().to_vec();
    entries.extend([texture_entry(3), texture_entry(4)]);
    group_layout(device, "modmenu lens group", &entries)
}

const GLASS_SHADER: Shader = ("modmenu glass", GLASS_WGSL);
const MIP_SHADER: Shader = ("modmenu glass mips", MIP_WGSL);
const LENS_SHADER: Shader = ("modmenu lens", lens::LENS_WGSL);

/// The format of the panes' blur: it holds a brightness in alpha, and finer steps than the chain.
const FROST_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// Make the pipelines of the glass and leave them with `maker`, for all the phases there will be.
/// The drivers take longer for them than for the rest of a phase, so a start does this on a
/// thread; otherwise a phase's first frame with glass does it.
pub fn make_pipelines(maker: &PipelineMaker) {
    let (chain, device) = (chain_layout(&maker.device), &maker.device);
    let _ = MipPipelines::new(maker, &mip_layout(device), maker.format);
    let _ = glass_pipeline(maker, &chain);
    let _ = LensPipelines::new(maker, &lens_layout(device), &chain);
}

/// The pipeline of the flat glass, under the title screen's buttons.
fn glass_pipeline(maker: &PipelineMaker, layout: &wgpu::BindGroupLayout) -> wgpu::RenderPipeline {
    let (format, samples) = (maker.format, maker.samples);
    let entries = ("vs", "fs");
    fullscreen_pipeline(
        maker,
        "modmenu glass",
        layout,
        GLASS_SHADER,
        entries,
        format,
        samples,
    )
}

impl MipPipelines {
    fn new(
        maker: &PipelineMaker,
        layout: &wgpu::BindGroupLayout,
        format: wgpu::TextureFormat,
    ) -> MipPipelines {
        let pipeline = |label, fragment| {
            fullscreen_pipeline(
                maker,
                label,
                layout,
                MIP_SHADER,
                ("vs", fragment),
                format,
                1,
            )
        };
        MipPipelines {
            format,
            copy: pipeline("modmenu glass copy", "fs_copy"),
            down: pipeline("modmenu glass downsample", "fs_down"),
            soft: pipeline("modmenu glass soft downsample", "fs_soft"),
        }
    }
}

impl LensPipelines {
    /// `layout` is [`lens_layout`]. The panes' blur is made from what `chain` holds
    /// ([`chain_layout`]).
    fn new(
        maker: &PipelineMaker,
        layout: &wgpu::BindGroupLayout,
        chain: &wgpu::BindGroupLayout,
    ) -> LensPipelines {
        let pipeline_layout =
            maker
                .device
                .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("modmenu lens"),
                    bind_group_layouts: &[Some(layout)],
                    immediate_size: 0,
                });
        let instances = [Some(wgpu::VertexBufferLayout {
            array_stride: lens::INSTANCE_BYTES as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &lens::ATTRIBUTES,
        })];
        let pipeline = |label, vertex, fragment, buffers: &[_], blend| {
            let key = PipelineKey {
                label,
                variant: 0,
                format: maker.format,
                samples: maker.samples,
                depth: false,
            };
            maker.pipeline(key, || {
                let shader = maker.shader(LENS_SHADER.0, LENS_SHADER.1);
                maker
                    .device
                    .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                        label: Some(label),
                        layout: Some(&pipeline_layout),
                        vertex: wgpu::VertexState {
                            module: &shader,
                            entry_point: Some(vertex),
                            compilation_options: wgpu::PipelineCompilationOptions::default(),
                            buffers,
                        },
                        primitive: wgpu::PrimitiveState::default(),
                        depth_stencil: None,
                        multisample: wgpu::MultisampleState {
                            count: maker.samples,
                            ..wgpu::MultisampleState::default()
                        },
                        fragment: Some(wgpu::FragmentState {
                            module: &shader,
                            entry_point: Some(fragment),
                            compilation_options: wgpu::PipelineCompilationOptions::default(),
                            targets: &[Some(wgpu::ColorTargetState {
                                format: maker.format,
                                blend,
                                write_mask: wgpu::ColorWrites::ALL,
                            })],
                        }),
                        multiview_mask: None,
                        cache: None,
                    })
            })
        };
        LensPipelines {
            elements: pipeline(
                "modmenu lens",
                "vs",
                "fs",
                &instances,
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            ),
            dim: pipeline("modmenu lens dim", "vs_dim", "fs_dim", &[], None),
            frost: fullscreen_pipeline(
                maker,
                "modmenu lens frost",
                chain,
                LENS_SHADER,
                ("vs_dim", "fs_frost"),
                FROST_FORMAT,
                1,
            ),
        }
    }
}

impl LensPass {
    fn new(gpu: &Gpu) -> LensPass {
        LensPass {
            view: gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("modmenu lens uniform"),
                size: lens::VIEW_BYTES as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            instances: instance_buffer(gpu, FIRST_INSTANCES),
            capacity: FIRST_INSTANCES,
            layout: lens_layout(&gpu.device),
            pipelines: None,
        }
    }

    /// Hand this frame's elements and view to the GPU.
    fn upload(&mut self, gpu: &Gpu, glass: &GlassFrame, mips: &MipChain) {
        let view = lens::view_bytes(glass, (mips.width, mips.height), mips.levels());
        gpu.write_buffer_staged(&self.view, 0, &view);
        if glass.elements.len() > self.capacity {
            self.capacity = glass.elements.len().next_power_of_two();
            self.instances = instance_buffer(gpu, self.capacity);
        }
        let mut bytes = Vec::with_capacity(glass.elements.len() * lens::INSTANCE_BYTES);
        for element in &glass.elements {
            element.write(&mut bytes);
        }
        gpu.write_buffer_staged(&self.instances, 0, &bytes);
    }
}

impl ModMenuPhase {
    /// Build a phase. Nothing runs per frame until the menu opens, and the pipelines of the glass
    /// wait for the first frame with some ([`make_pipelines`]).
    #[must_use]
    pub fn new(gpu: &Gpu) -> ModMenuPhase {
        let uniform = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("modmenu glass uniform"),
            size: 800,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // glass.js: CLAMP_TO_EDGE, LINEAR, LINEAR_MIPMAP_LINEAR.
        let sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("modmenu glass sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let mut list = DrawList::new();
        list.enable_solid_merging();
        let mut spare = DrawList::new();
        spare.enable_solid_merging();
        ModMenuPhase {
            active: false,
            glass: GlassFrame::default(),
            renderer: UiRenderer::new(gpu),
            list,
            spare,
            fresh: true,
            resolution: None,
            uniform,
            glass_layout: chain_layout(&gpu.device),
            mip_layout: mip_layout(&gpu.device),
            glass_pipeline: None,
            mip_pipelines: None,
            sampler,
            mips: None,
            lens: LensPass::new(gpu),
        }
    }

    /// Whether the menu (or its closing animation) is on screen.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// An empty list (with solid merging on) to build the next frame into, reusing the
    /// allocations of the one before last.
    pub fn take_spare_list(&mut self) -> DrawList {
        let mut list = std::mem::take(&mut self.spare);
        list.clear();
        if !list.solid_merging() {
            list.enable_solid_merging();
        }
        list
    }

    /// Hand over this frame's content (physical pixels) and glass; without a new one the next
    /// frames draw the last again. Returns whether it draws anything else than the last (the glass's
    /// clock aside).
    pub fn submit(&mut self, list: DrawList, glass: GlassFrame) -> bool {
        let same_list = self.active && list.draws_like(&self.list);
        if same_list {
            // What the graphics card holds already stays.
            self.spare = list;
        } else {
            self.spare = std::mem::replace(&mut self.list, list);
            self.fresh = true;
        }
        self.glass.time = glass.time;
        let same_glass = self.active && self.glass == glass;
        self.glass = glass;
        self.active = true;
        !(same_list && same_glass)
    }

    /// The menu is gone: stop drawing (and stop asking for the scene).
    pub fn deactivate(&mut self) {
        if self.active {
            self.active = false;
            self.list.clear();
            self.glass.rects.clear();
            self.glass.elements.clear();
            // The screen-sized blur chain goes with the menu (about
            // 12 MiB of GPU memory at 1080p); the next open makes it again in `ensure_mips`,
            // and every level is rewritten from the scene each frame before the glass samples
            // it, so the picture is the same. `MC_W21_MR_GLASS_RELEASE=0` keeps it.
            if mc_render::w21_mr::glass_release_enabled() {
                self.mips = None;
            }
        }
    }

    /// Whether the glass's blur chain is allocated (tests).
    #[must_use]
    pub fn glass_chain_allocated(&self) -> bool {
        self.mips.is_some()
    }

    /// The submitted glass uniforms (tests).
    #[must_use]
    pub fn glass(&self) -> &GlassFrame {
        &self.glass
    }

    /// Upload the Segoe UI glyph atlas (linear filtering, clamped).
    pub fn upload_atlas(&mut self, gpu: &Gpu, rgba: &[u8], size: u32) {
        let options = TextureMetadata {
            blur: true,
            clamp: true,
            ..TextureMetadata::default()
        };
        self.renderer.upload_with_options(
            gpu,
            super::text::atlas_key(),
            rgba,
            size,
            size,
            &options,
        );
    }

    fn ensure_mips(&mut self, gpu: &Gpu, scene: &SceneTextures<'_>) {
        let (width, height, format) = (scene.width.max(1), scene.height.max(1), scene.format);
        let max_levels = 32 - width.max(height).leading_zeros();
        let levels = MIP_LEVELS.min(max_levels).max(1);
        // The bevelled glass blurs at least down to level 1 and reads the scene itself for level 0.
        let first_level = u32::from(self.glass.sharp);
        let levels = levels.max(first_level + 1);
        let frost_level = lens::pane_lod(self.glass.px_per_dip, levels) as u32;
        let wanted = (width, height, format, first_level, frost_level);
        if self
            .mips
            .as_ref()
            .is_some_and(|m| (m.width, m.height, m.format, m.first_level, m.frost_level) == wanted)
        {
            return;
        }
        if self
            .mip_pipelines
            .as_ref()
            .is_none_or(|pipelines| pipelines.format != format)
        {
            let maker = gpu.pipeline_maker();
            self.mip_pipelines = Some(MipPipelines::new(&maker, &self.mip_layout, format));
        }
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("modmenu glass scene"),
            size: wgpu::Extent3d {
                width: (width >> first_level).max(1),
                height: (height >> first_level).max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: levels - first_level,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let full_view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let level_views: Vec<_> = (0..levels - first_level)
            .map(|level| {
                texture.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("modmenu glass mip"),
                    base_mip_level: level,
                    mip_level_count: Some(1),
                    ..wgpu::TextureViewDescriptor::default()
                })
            })
            .collect();
        let down_groups = level_views
            .iter()
            .take((levels - first_level - 1) as usize)
            .map(|view| {
                gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("modmenu glass mip source"),
                    layout: &self.mip_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.sampler),
                        },
                    ],
                })
            })
            .collect();
        let frost_view = gpu
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("modmenu lens frost"),
                size: wgpu::Extent3d {
                    width: (width >> frost_level).max(1),
                    height: (height >> frost_level).max(1),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FROST_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default());
        let group = |label, uniform| {
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout: &self.glass_layout,
                entries: &chain_resources(uniform, &full_view, &self.sampler),
            })
        };
        let glass_group = group("modmenu glass", &self.uniform);
        let frost_group = group("modmenu lens frost", &self.lens.view);
        self.mips = Some(MipChain {
            width,
            height,
            format,
            _texture: texture,
            full_view,
            first_level,
            level_views,
            down_groups,
            from_scene: None,
            glass_group,
            frost_view,
            frost_level,
            frost_group,
        });
    }

    /// Bring [`MipChain::from_scene`] up to date.
    fn ensure_from_scene(&mut self, gpu: &Gpu, scene: &wgpu::TextureView) {
        let Some(mips) = &mut self.mips else {
            return;
        };
        if mips.from_scene.as_ref().is_some_and(|f| f.scene == *scene) {
            return;
        }
        let texture = |binding, view| wgpu::BindGroupEntry {
            binding,
            resource: wgpu::BindingResource::TextureView(view),
        };
        let source_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("modmenu glass scene source"),
            layout: &self.mip_layout,
            entries: &[
                texture(0, scene),
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        let mut entries = chain_resources(&self.lens.view, &mips.full_view, &self.sampler).to_vec();
        entries.extend([texture(3, &mips.frost_view), texture(4, scene)]);
        let lens_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("modmenu lens"),
            layout: &self.lens.layout,
            entries: &entries,
        });
        mips.from_scene = Some(FromScene {
            scene: scene.clone(),
            source_group,
            lens_group,
        });
    }

    fn sync_resolution(&mut self, gpu: &Gpu) {
        let size = (gpu.config.width.max(1), gpu.config.height.max(1));
        if self.resolution != Some(size) {
            self.resolution = Some(size);
            self.fresh = true;
            self.renderer
                .set_resolution(gpu, &ScaledResolution::new(size.0, size.1, 1, false));
        }
    }

    fn record_glass(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        scene: &SceneTextures<'_>,
    ) {
        if self.glass.sharp && self.lens.pipelines.is_none() {
            let (maker, lens) = (gpu.pipeline_maker(), &self.lens.layout);
            self.lens.pipelines = Some(LensPipelines::new(&maker, lens, &self.glass_layout));
        } else if !self.glass.sharp && self.glass_pipeline.is_none() {
            let maker = gpu.pipeline_maker();
            self.glass_pipeline = Some(glass_pipeline(&maker, &self.glass_layout));
        }
        self.ensure_mips(gpu, scene);
        self.ensure_from_scene(gpu, scene.color);
        let (Some(mips), Some(pipelines)) = (&self.mips, &self.mip_pipelines) else {
            return;
        };
        let Some(from_scene) = &mips.from_scene else {
            return;
        };
        // The first level from the scene as drawn so far, each other from the one before it.
        let (first, down) = if self.glass.sharp {
            (&pipelines.soft, &pipelines.soft)
        } else {
            (&pipelines.copy, &pipelines.down)
        };
        let groups = std::iter::once(&from_scene.source_group).chain(&mips.down_groups);
        for (level, (view, group)) in mips.level_views.iter().zip(groups).enumerate() {
            let mut pass = mip_pass(enc, view);
            pass.set_pipeline(if level == 0 { first } else { down });
            pass.set_bind_group(0, group, &[]);
            pass.draw(0..3, 0..1);
        }
        if let (true, Some(pipelines)) = (self.glass.sharp, &self.lens.pipelines) {
            let mut pass = mip_pass(enc, &mips.frost_view);
            pass.set_pipeline(&pipelines.frost);
            pass.set_bind_group(0, &mips.frost_group, &[]);
            pass.draw(0..3, 0..1);
            drop(pass);
            self.lens.upload(gpu, &self.glass, mips);
        } else {
            let bytes = self.glass.uniform_bytes(mips.width, mips.height);
            gpu.write_buffer_staged(&self.uniform, 0, &bytes);
        }
    }

    fn record_pass(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        with_glass: bool,
    ) {
        self.sync_resolution(gpu);
        if std::mem::take(&mut self.fresh) {
            self.renderer.upload_vertices(gpu, &self.list);
        }
        let mut pass = gpu.begin_pass(enc, view, "modmenu", DepthAttachment::None);
        let elements = &self.glass.elements;
        let from_scene = self.mips.as_ref().and_then(|mips| mips.from_scene.as_ref());
        let lens = from_scene.zip(self.lens.pipelines.as_ref());
        if let (true, true, Some((from_scene, lens))) = (with_glass, self.glass.sharp, lens) {
            let lens_group = &from_scene.lens_group;
            // The dimmed frame, then the content's vertices and the elements in turn.
            pass.set_pipeline(&lens.dim);
            pass.set_bind_group(0, lens_group, &[]);
            pass.draw(0..3, 0..1);
            let mut drawn = 0;
            let mut next = 0;
            while next < elements.len() {
                let at = elements[next].at;
                if at > drawn {
                    self.renderer
                        .draw_vertex_range(&mut pass, &self.list, drawn..at);
                    drawn = at;
                }
                let run = elements[next..].iter().take_while(|e| e.at <= at).count();
                pass.set_pipeline(&lens.elements);
                pass.set_bind_group(0, lens_group, &[]);
                pass.set_vertex_buffer(0, self.lens.instances.slice(..));
                pass.draw(0..6, next as u32..(next + run) as u32);
                next += run;
            }
            self.renderer
                .draw_vertex_range(&mut pass, &self.list, drawn..usize::MAX);
            return;
        }
        if with_glass {
            if let (Some(mips), Some(pipeline)) = (&self.mips, &self.glass_pipeline) {
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &mips.glass_group, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        if !self.list.is_empty() {
            self.renderer.draw(&mut pass, &self.list);
        }
    }
}

impl RenderPhase for ModMenuPhase {
    fn name(&self) -> &'static str {
        "modmenu"
    }

    fn enabled(&self) -> bool {
        self.active
    }

    fn needs_scene_color(&self) -> bool {
        self.active && self.glass.is_visible()
    }

    fn record(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        _cam: &Camera,
    ) {
        mc_core::profile_scope!("modmenu.record");
        self.record_pass(gpu, enc, view, false);
    }

    fn record_scene(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        _cam: &Camera,
        scene: &SceneTextures<'_>,
    ) {
        mc_core::profile_scope!("modmenu.record_scene");
        self.record_glass(gpu, enc, scene);
        self.record_pass(gpu, enc, view, true);
    }

    fn resize(&mut self, _gpu: &Gpu, _width: u32, _height: u32) {
        // The scene targets are rebuilt lazily from the next frame's snapshot size.
        self.resolution = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_uniform_block_is_eight_hundred_bytes_with_rects_after_the_scalars() {
        let frame = GlassFrame {
            rects: vec![GlassRect {
                rect: [10.0, 20.0, 30.0, 40.0],
                radius: 25.0,
                alpha: 0.5,
            }],
            dim: 0.35,
            ..GlassFrame::default()
        };
        let bytes = frame.uniform_bytes(1920, 1080);
        assert_eq!(bytes.len(), 800);
        let f = |offset: usize| f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        assert_eq!((f(0), f(4)), (1920.0, 1080.0));
        assert_eq!(f(16), 0.35);
        assert_eq!(f(24), 1.5, "frost defaults to glass.js' 1.5");
        assert_eq!(u32::from_le_bytes(bytes[28..32].try_into().unwrap()), 1);
        assert_eq!((f(32), f(36), f(40), f(44)), (10.0, 20.0, 30.0, 40.0));
        assert_eq!((f(416), f(420)), (25.0, 0.5));
    }

    #[test]
    fn nothing_to_draw_means_no_scene_request() {
        let mut frame = GlassFrame::default();
        assert!(!frame.is_visible());
        frame.dim = 0.1;
        assert!(frame.is_visible());
    }

    // The WGSL itself is validated on the real GPU by `tests/modmenu_glass.rs` (pipeline
    // creation under a validation error scope, then a pixel readback), so mc-ui needs no
    // `naga` dev-dependency.
}
