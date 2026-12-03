//! Sun and moon shadows: the shadow map, its matrices, and the
//! phase that renders it.
//!
//! # The map
//!
//! One orthographic depth map looking down the light direction, centred on the player. It is
//! **stable**: the centre is snapped in light space to a whole number of [`SNAP_TEXELS`] texels,
//! so standing still or moving never makes edges shimmer, and the light direction is quantised to
//! [`DIRECTION_STEP_DEGREES`] along the sun's path, so the sun's slow crawl moves shadows in steps
//! far below a texel's visible size instead of every frame.
//!
//! The quantised direction is a function of the key alone: the light is turned back onto
//! vanilla's untilted path, quantised there, and turned forward by the pack's sun-path tilt, so
//! every frame that keeps the cached map projects a point exactly where the map stored it.
//! (Quantising only the light's angle in the x-y plane let a tilted path's z component through:
//! receivers slid up to 3 texels off the cached map and snapped back at each redraw.) Under a held
//! clock (the Time Changer, or a server that stops the daylight cycle) the light does not move at
//! all ([`super::FrameInputs::clock_held`]), so the map is never redrawn for it.
//! `MC_W22_SHD_STABLE=0` brings back the old behaviour, for comparisons ([`steady_shading`]).
//!
//! # Rendering only when something changed
//!
//! The casters are drawn relative to a section-aligned origin near the eye
//! ([`ShadowFrame::caster_origin`]), not to the eye itself, so their matrix depends only on the
//! snapped centre, the quantised direction, the origin, the resolution and the distance
//! ([`ShadowKey`]). The terrain variant (`terrain/pack.rs`) re-renders the map only when that key
//! or the shadow-casting geometry changes; on every other frame the shadow phase records nothing.
//! Receivers use [`ShadowFrame::receiver_matrix`], rebuilt every frame from the exact eye in
//! `f64`, so they stay exact while the map is reused.
//!
//! # Never a whole map in one frame mid-game
//!
//! A map drawn for one key covers more than the eye's own cell needs: while the eye stays within
//! [`HOLD_SNAPS`] snaps of its centre, every receiver out to the fade's end, and the texels its
//! filter reaches, lie on it ([`ShadowFrame::held`]). So when the eye moves into a neighbouring
//! cell the terrain variant keeps the map and draws the new key's map into a second one a share of
//! casters per frame, then swaps them (`terrain/pack.rs`); receivers read the kept map with its
//! own matrices meanwhile. Entity casters draw into a combined map that is copied whole from the
//! terrain map only after that changed; on other frames only the rectangle last frame's entities
//! drew into is put back ([`ENTITY_RESTORE_ENV`]).
//!
//! # What a shadow darkens
//!
//! Only sky light. The terrain variant scales the sky-light part of vanilla's lightmap and
//! leaves the block-light part alone, so a torch or lava in a shaded spot lights it exactly as
//! before (see `terrain/pack.wgsl`).

use std::cell::RefCell;
use std::rc::Rc;

use glam::{DMat3, DVec3, Mat4, Vec3, Vec4};

use super::config::ShadowSettings;
use super::frame::PackFrame;
use super::shared::ShaderCore;
use crate::terrain::phase::TerrainRenderer;
use crate::{Camera, Gpu, RenderPhase};

/// The shadow map's depth format.
pub const SHADOW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// The centre snaps to multiples of this many texels (light space).
pub const SNAP_TEXELS: f64 = 32.0;
/// The light direction is quantised to this angle.
pub const DIRECTION_STEP_DEGREES: f64 = 0.2;
/// Environment switch for the shading stability fixes, for comparisons: `MC_W22_SHD_STABLE=0`
/// quantises the shadow direction as before (the angle in the x-y plane only), lets a held
/// clock's sun follow the partial tick, and re-seeds the light rays' and the Underwater shafts'
/// dither every frame even without TAA, as before.
pub const STABLE_ENV: &str = "MC_W22_SHD_STABLE";

/// Whether the shading stability fixes are on (the default; see [`STABLE_ENV`]). Read once.
#[must_use]
pub fn steady_shading() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var(STABLE_ENV).map_or(true, |v| v.trim() != "0"))
}

/// How far toward the light (from the centre) casters are kept, in blocks.
pub const CASTER_REACH: f64 = 320.0;
/// How far away from the light (below the centre) receivers are kept, beyond the distance.
pub const RECEIVER_MARGIN: f64 = 48.0;

/// What the casters' matrix depends on. A change re-renders the map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ShadowKey {
    /// The quantised light angle, in steps.
    pub direction_step: i64,
    /// The sun-path tilt's bits (degrees, `f32`): the quantised direction is turned by it.
    pub tilt_bits: u32,
    /// The snapped centre, in snaps (light-space x and y).
    pub center: [i64; 2],
    /// The caster origin, in sections.
    pub origin: [i64; 3],
    /// Map edge in texels.
    pub resolution: u32,
    /// The distance's bits.
    pub distance_bits: u32,
}

/// This frame's shadow matrices.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowFrame {
    /// Absolute, section-aligned point the casters' offsets are relative to.
    pub caster_origin: DVec3,
    /// Origin-relative world position to shadow clip space (x, y in -1..1, depth 0..1).
    pub caster_matrix: Mat4,
    /// Camera-relative world position to shadow clip space.
    pub receiver_matrix: Mat4,
    /// The quantised direction toward the light.
    pub light_dir: Vec3,
    /// What the caster matrix depends on.
    pub key: ShadowKey,
    /// World size of one texel, in blocks.
    pub texel_world: f32,
    /// The settings it was built for.
    pub settings: ShadowSettings,
    /// Where shadows start fading out and where they are gone, blocks from the eye.
    pub fade: [f32; 2],
}

/// How far from the map's centre (in snaps, each light-space axis) the eye may move while a map
/// drawn for an earlier key is kept ([`ShadowFrame::covers`]).
pub const HOLD_SNAPS: f64 = 1.5;
/// A section's diagonal, in blocks: how far the eye is from its own section-aligned origin at
/// most, and so how far (in light-space depth) a kept map's depth reference may be.
const SECTION_DIAGONAL: f64 = 27.712_812_921_102_035;

/// The edge of a snap (the centre's grid step), in blocks.
fn snap_blocks(settings: ShadowSettings) -> f64 {
    2.0 * f64::from(settings.distance) / f64::from(settings.resolution.max(1)) * SNAP_TEXELS
}

/// The quantised light and the rotation into light space for a light direction on a tilted path.
struct LightBasis {
    direction_step: i64,
    tilt_bits: u32,
    lq: DVec3,
    rot: DMat3,
}

impl LightBasis {
    fn new(light_dir: Vec3, path_tilt: f32) -> LightBasis {
        let step = DIRECTION_STEP_DEGREES.to_radians();
        let l = light_dir.as_dvec3().normalize_or(DVec3::Y);
        let (direction_step, tilt_bits, lq) = if steady_shading() {
            // Back onto the untilted path (z = 0), where the light moves along one angle.
            let tilt = DMat3::from_rotation_x(f64::from(path_tilt).to_radians());
            let flat = tilt.transpose() * l;
            let direction_step = ((-flat.x).atan2(flat.y) / step).round() as i64;
            let tilt_bits = path_tilt.to_bits();
            let qa = direction_step as f64 * step;
            let lq = (tilt * DVec3::new(-qa.sin(), qa.cos(), 0.0)).normalize_or(DVec3::Y);
            (direction_step, tilt_bits, lq)
        } else {
            // Previously: the angle in the x-y plane only; a tilted path's z component (and the
            // planar length) stayed continuous.
            let angle = (-l.x).atan2(l.y);
            let direction_step = (angle / step).round() as i64;
            let qa = direction_step as f64 * step;
            let planar = (l.x * l.x + l.y * l.y).sqrt();
            let lq = DVec3::new(-qa.sin() * planar, qa.cos() * planar, l.z).normalize_or(DVec3::Y);
            (direction_step, 0, lq)
        };
        // Light-space basis: z toward the light, y along world Z (never parallel to the sun's
        // path), x completing a right-handed frame.
        let x_axis = DVec3::Z.cross(lq).normalize_or(DVec3::X);
        let y_axis = lq.cross(x_axis);
        let rot = DMat3::from_cols(x_axis, y_axis, lq).transpose();
        LightBasis {
            direction_step,
            tilt_bits,
            lq,
            rot,
        }
    }
}

impl ShadowFrame {
    /// The matrices for a light direction (toward the light) on vanilla's untilted sun path and an
    /// eye.
    #[must_use]
    pub fn compute(settings: ShadowSettings, light_dir: Vec3, eye: DVec3) -> ShadowFrame {
        ShadowFrame::compute_on_path(settings, light_dir, 0.0, eye)
    }

    /// The matrices for a light direction (toward the light) on the sun's path tilted `path_tilt`
    /// degrees toward the south ([`super::frame::sun_path_tilt`], the running pack's
    /// `CoreConfig::sun_tilt`) and an eye.
    ///
    /// The quantised direction depends on the key alone (the direction step and the tilt), never
    /// on the exact light, so every frame that keeps a cached map builds the matrices it was drawn
    /// with. A light off the tilted path (none in the game) is projected onto it.
    #[must_use]
    pub fn compute_on_path(
        settings: ShadowSettings,
        light_dir: Vec3,
        path_tilt: f32,
        eye: DVec3,
    ) -> ShadowFrame {
        let basis = LightBasis::new(light_dir, path_tilt);
        let snap = snap_blocks(settings);
        let eye_ls = basis.rot * eye;
        let cell = [
            (eye_ls.x / snap).floor() as i64,
            (eye_ls.y / snap).floor() as i64,
        ];
        let origin = (eye / 16.0).floor();
        let origin = [origin.x as i64, origin.y as i64, origin.z as i64];
        ShadowFrame::assemble(settings, &basis, cell, origin, eye)
    }

    /// The matrices of the map drawn for `key`, for receivers at `eye`: what they use while that
    /// map is kept after the eye's own key moved on. `None` unless the key's light and size are
    /// this frame's and the map still covers everything a fresh one would around `eye`
    /// ([`ShadowFrame::covers`]).
    #[must_use]
    pub fn held(
        settings: ShadowSettings,
        light_dir: Vec3,
        path_tilt: f32,
        eye: DVec3,
        key: &ShadowKey,
    ) -> Option<ShadowFrame> {
        // Without the stability fixes the quantised light also follows the exact light, so a
        // key no longer names one map: nothing is kept.
        if !steady_shading() {
            return None;
        }
        let basis = LightBasis::new(light_dir, path_tilt);
        if key.direction_step != basis.direction_step
            || key.tilt_bits != basis.tilt_bits
            || key.resolution != settings.resolution
            || key.distance_bits != settings.distance.to_bits()
        {
            return None;
        }
        let frame = ShadowFrame::assemble(settings, &basis, key.center, key.origin, eye);
        frame.covers(&basis, eye).then_some(frame)
    }

    /// The matrices of the map drawn for `key` for receivers at `eye`, covering or not (the key
    /// must carry this frame's light and size).
    #[must_use]
    pub fn for_key(
        settings: ShadowSettings,
        light_dir: Vec3,
        path_tilt: f32,
        eye: DVec3,
        key: &ShadowKey,
    ) -> ShadowFrame {
        let basis = LightBasis::new(light_dir, path_tilt);
        ShadowFrame::assemble(settings, &basis, key.center, key.origin, eye)
    }

    /// Whether this map covers, around `eye`, everything a map drawn for the eye's own key would:
    /// every receiver up to the fade's end (two snaps short of the map's half-width) and the
    /// texels its filter reaches (under half a snap: 6 texels of softness at most and a normal
    /// offset under 4) lie on the map while the eye is within [`HOLD_SNAPS`] snaps of the map's
    /// centre on both light-space axes; and receivers and casters keep their depth range while the
    /// eye's light-space depth is within a section's diagonal of the depth reference, as for the
    /// eye's own key.
    fn covers(&self, basis: &LightBasis, eye: DVec3) -> bool {
        let snap = snap_blocks(self.settings);
        let e = basis.rot * eye;
        let cx = self.key.center[0] as f64 * snap;
        let cy = self.key.center[1] as f64 * snap;
        let reference = (basis.rot * self.caster_origin).z;
        (e.x - cx).abs() <= HOLD_SNAPS * snap
            && (e.y - cy).abs() <= HOLD_SNAPS * snap
            && (e.z - reference).abs() <= SECTION_DIAGONAL
    }

    /// The matrices for the map of `cell` (snapped light-space centre) and `origin` (section),
    /// seen from `eye`.
    fn assemble(
        settings: ShadowSettings,
        basis: &LightBasis,
        cell: [i64; 2],
        origin: [i64; 3],
        eye: DVec3,
    ) -> ShadowFrame {
        let distance = f64::from(settings.distance);
        let resolution = f64::from(settings.resolution.max(1));
        let (direction_step, tilt_bits, lq, rot) =
            (basis.direction_step, basis.tilt_bits, basis.lq, basis.rot);
        let texel = 2.0 * distance / resolution;
        let snap = texel * SNAP_TEXELS;
        let eye_ls = rot * eye;
        let (cx, cy) = (cell[0] as f64, cell[1] as f64);
        let origin = DVec3::new(origin[0] as f64, origin[1] as f64, origin[2] as f64) * 16.0;
        // The depth reference is the section-aligned origin (part of the key), not the eye: a jump
        // or a fall moves the eye along the light without changing the key, and a cached map's
        // depths must still match what receivers compare against (found). The origin is within a section's diagonal (< 28 blocks) of the eye, which the
        // 48-block RECEIVER_MARGIN covers.
        let center = DVec3::new(cx * snap, cy * snap, (rot * origin).z);
        let z_hi = CASTER_REACH;
        let z_lo = -(distance + RECEIVER_MARGIN);
        let ortho = |t: DVec3| -> Mat4 {
            // ls = rot * p + t; x' = ls.x / distance, y' = ls.y / distance,
            // depth = (z_hi - ls.z) / (z_hi - z_lo).
            let sx = 1.0 / distance;
            let sz = -1.0 / (z_hi - z_lo);
            let r = rot;
            let row = |axis: usize, scale: f64, add: f64, offset: f64| -> [f64; 4] {
                let m = r.row(axis);
                [
                    m.x * scale,
                    m.y * scale,
                    m.z * scale,
                    (t[axis] + offset) * scale + add,
                ]
            };
            let rx = row(0, sx, 0.0, 0.0);
            let ry = row(1, sx, 0.0, 0.0);
            let rz = row(2, sz, 0.0, -z_hi);
            let rows = [rx, ry, rz, [0.0, 0.0, 0.0, 1.0]];
            // glam is column-major: transpose the rows.
            Mat4::from_cols_array(&[
                rows[0][0] as f32,
                rows[1][0] as f32,
                rows[2][0] as f32,
                rows[3][0] as f32,
                rows[0][1] as f32,
                rows[1][1] as f32,
                rows[2][1] as f32,
                rows[3][1] as f32,
                rows[0][2] as f32,
                rows[1][2] as f32,
                rows[2][2] as f32,
                rows[3][2] as f32,
                rows[0][3] as f32,
                rows[1][3] as f32,
                rows[2][3] as f32,
                rows[3][3] as f32,
            ])
        };
        let caster_t = rot * origin - center;
        let receiver_t = eye_ls - center;
        let fade_end = (distance - 2.0 * snap).max(8.0) as f32;
        ShadowFrame {
            caster_origin: origin,
            caster_matrix: ortho(caster_t),
            receiver_matrix: ortho(receiver_t),
            light_dir: lq.as_vec3(),
            key: ShadowKey {
                direction_step,
                tilt_bits,
                center: [cx as i64, cy as i64],
                origin: [
                    (origin.x / 16.0) as i64,
                    (origin.y / 16.0) as i64,
                    (origin.z / 16.0) as i64,
                ],
                resolution: settings.resolution,
                distance_bits: settings.distance.to_bits(),
            },
            texel_world: texel as f32,
            settings,
            fade: [fade_end * 0.85, fade_end],
        }
    }

    /// The uniform the terrain variant and any pack reads (WGSL `ShadowUniform`).
    #[must_use]
    pub fn uniform(&self, light_strength: f32) -> ShadowUniform {
        let s = self.settings;
        ShadowUniform {
            receiver: self.receiver_matrix.to_cols_array_2d(),
            caster: self.caster_matrix.to_cols_array_2d(),
            params: [
                self.texel_world,
                s.softness,
                s.strength,
                1.0 / s.resolution.max(1) as f32,
            ],
            fade: [self.fade[0], self.fade[1], s.distance, light_strength],
            light: Vec4::from((self.light_dir, 0.0)).to_array(),
        }
    }
}

/// GPU mirror of the shadow state: WGSL `ShadowUniform` in `shaderpack/common.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct ShadowUniform {
    /// Camera-relative world position to shadow clip.
    pub receiver: [[f32; 4]; 4],
    /// Caster-origin-relative world position to shadow clip.
    pub caster: [[f32; 4]; 4],
    /// x texel size in blocks, y softness (texels), z strength, w 1 / resolution.
    pub params: [f32; 4],
    /// x fade start, y fade end (blocks from the eye), z distance, w light strength.
    pub fade: [f32; 4],
    /// xyz quantised direction toward the light.
    pub light: [f32; 4],
}

/// Read-only access to the shadow map for any pack ([`ShaderCore::shadow`]).
#[derive(Debug, Clone)]
pub struct ShadowView {
    /// The map receivers sample (`Depth32Float`; sample with a comparison sampler, or
    /// `textureLoad`): the terrain map, or with entity casters on, the terrain map plus this
    /// frame's entities.
    pub view: wgpu::TextureView,
    /// The cached terrain-only map (what the terrain caster pass renders into).
    pub terrain_view: wgpu::TextureView,
    /// The uniform buffer (`ShadowUniform`).
    pub uniform: wgpu::Buffer,
    /// The matrices receivers use this frame: those of the map the terrain map holds.
    pub frame: ShadowFrame,
    /// The matrices for this frame's eye: what a map drawn now is drawn for (the same as
    /// `frame` except while a map drawn for an earlier key is kept, see `terrain/pack.rs`).
    pub wanted: ShadowFrame,
}

/// Where this frame's entity casters draw: a copy of the terrain map they add their depth to.
pub struct EntityShadowTarget {
    /// The combined map's view (render attachment).
    pub view: wgpu::TextureView,
    /// The shadow uniform (`ShadowUniform`; entities are camera-relative, so they use
    /// `receiver`).
    pub uniform: wgpu::Buffer,
}

/// Where the entity casters drew into the combined map this frame, as they report it
/// ([`EntityCasters`]): the next frame puts the terrain map back only there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CasterExtent {
    /// Nothing was drawn.
    Nothing,
    /// Everything drawn lies inside this camera-relative box (`min`, `max`, in blocks).
    Within(Vec3, Vec3),
    /// Something was drawn, anywhere: the next frame copies the whole terrain map again.
    Unknown,
}

/// Environment switch for the entity casters' combined map: `MC_SHD_ENTITY_RESTORE=0` copies the
/// whole terrain map into it every frame, as before. On (the default), the whole copy is made only
/// after the terrain map changed; on other frames only the rectangle last frame's entities drew
/// into is put back from the terrain map before this frame's entities draw. Same map either way,
/// byte for byte (`tests/shadow_entity_restore.rs`).
pub const ENTITY_RESTORE_ENV: &str = "MC_SHD_ENTITY_RESTORE";

/// Whether [`ENTITY_RESTORE_ENV`] leaves the restore on (the default). Read once.
#[must_use]
pub fn entity_restore_default() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var(ENTITY_RESTORE_ENV).map_or(true, |v| v.trim() != "0"))
}

/// What the combined map holds beyond the terrain map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dirty {
    /// Nothing: it equals the terrain map.
    Clean,
    /// Entity depth inside this texel rectangle (`x0, y0, x1, y1`, end exclusive).
    Rect([u32; 4]),
    /// Entity depth anywhere.
    Unknown,
}

/// The terrain map plus this frame's entities, while entity casters are on.
struct Combined {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    /// The terrain map version it was last copied from whole (`None`: never).
    synced: Option<u64>,
    /// Where entities drew since then.
    dirty: Dirty,
    /// Puts a rectangle of the terrain map back (built with the map, never mid-game).
    restore: Restore,
}

/// A depth-writing full-screen draw that copies the terrain map's texels into the combined map
/// inside a scissor rectangle: `frag_depth` is the loaded `f32` itself, so the texels are exact.
struct Restore {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    /// Reads the terrain map.
    group: wgpu::BindGroup,
}

const RESTORE_WGSL: &str = r#"
@group(0) @binding(0) var terrain_map: texture_depth_2d;

@vertex
fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) at: vec4<f32>) -> @builtin(frag_depth) f32 {
    return textureLoad(terrain_map, vec2<i32>(at.xy), 0);
}
"#;

impl Restore {
    fn new(gpu: &Gpu, terrain: &wgpu::TextureView) -> Restore {
        let device = &gpu.device;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("shaderpack/shadow entity restore"),
            source: wgpu::ShaderSource::Wgsl(RESTORE_WGSL.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("shaderpack/shadow entity restore"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shaderpack/shadow entity restore"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shaderpack/shadow entity restore"),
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
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[],
            }),
            multiview_mask: None,
            cache: None,
        });
        let group = Restore::group(gpu, &layout, terrain);
        Restore {
            pipeline,
            layout,
            group,
        }
    }

    fn group(
        gpu: &Gpu,
        layout: &wgpu::BindGroupLayout,
        terrain: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shaderpack/shadow entity restore"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(terrain),
            }],
        })
    }

    /// Read `terrain` (a rebuilt map took the terrain map's place).
    fn rebind(&mut self, gpu: &Gpu, terrain: &wgpu::TextureView) {
        self.group = Restore::group(gpu, &self.layout, terrain);
    }

    /// Put the terrain map's texels back into `combined` inside `rect`.
    fn record(&self, enc: &mut wgpu::CommandEncoder, combined: &wgpu::TextureView, rect: [u32; 4]) {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("shaderpack/shadow entity restore"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: combined,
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
        pass.set_bind_group(0, &self.group, &[]);
        pass.set_scissor_rect(rect[0], rect[1], rect[2] - rect[0], rect[3] - rect[1]);
        pass.draw(0..3, 0..1);
    }
}

/// The texel rectangle (`x0, y0, x1, y1`, end exclusive) of a map `resolution` texels wide that
/// a camera-relative box covers through `receiver`, with two texels of slack for rounding (the
/// GPU transforms the same corners in `f32`; the rasterizer covers only texels whose centres lie
/// inside a triangle). `None` for a box that is not finite; an empty rectangle for one off the map.
fn texel_rect(receiver: Mat4, min: Vec3, max: Vec3, resolution: u32) -> Option<[u32; 4]> {
    if !min.is_finite() || !max.is_finite() {
        return None;
    }
    let res = resolution as f32;
    let (mut lo, mut hi) = (
        glam::Vec2::splat(f32::INFINITY),
        glam::Vec2::splat(f32::NEG_INFINITY),
    );
    for corner in 0..8 {
        let p = Vec3::new(
            if corner & 1 == 0 { min.x } else { max.x },
            if corner & 2 == 0 { min.y } else { max.y },
            if corner & 4 == 0 { min.z } else { max.z },
        );
        let clip = receiver * p.extend(1.0);
        let ndc = clip.truncate().truncate() / clip.w;
        let texel = glam::Vec2::new((ndc.x * 0.5 + 0.5) * res, (0.5 - ndc.y * 0.5) * res);
        lo = lo.min(texel);
        hi = hi.max(texel);
    }
    if !lo.is_finite() || !hi.is_finite() {
        return None;
    }
    let clamp = |v: f32| v.clamp(0.0, res) as u32;
    let rect = [
        clamp((lo.x - 2.0).floor()),
        clamp((lo.y - 2.0).floor()),
        clamp((hi.x + 2.0).ceil()),
        clamp((hi.y + 2.0).ceil()),
    ];
    Some(if rect[2] <= rect[0] || rect[3] <= rect[1] {
        [0; 4]
    } else {
        rect
    })
}

/// The shadow map's GPU half.
pub(crate) struct ShadowGpu {
    pub(crate) resolution: u32,
    texture: wgpu::Texture,
    pub(crate) view: wgpu::TextureView,
    pub(crate) uniform: wgpu::Buffer,
    uploaded: Option<ShadowUniform>,
    /// The terrain map plus this frame's entities, while entity casters are on.
    combined: Option<Combined>,
    /// The map a rebuild over several frames draws into (see `terrain/pack.rs`), once one ran.
    back: Option<(wgpu::Texture, wgpu::TextureView)>,
}

/// The shadow map, owned by [`ShaderCore`].
#[derive(Default)]
pub(crate) struct ShadowMap {
    pub(crate) gpu: Option<ShadowGpu>,
    /// The matrices receivers use this frame (the terrain map's key, for this eye).
    pub(crate) frame: Option<ShadowFrame>,
    /// The matrices for this frame's eye's own key.
    wanted: Option<ShadowFrame>,
    /// The key the terrain map holds, once a render or a finished rebuild put one there.
    front: Option<ShadowKey>,
    /// This frame's settings, light, sun-path tilt, eye and light strength.
    inputs: Option<(ShadowSettings, Vec3, f32, DVec3, f32)>,
    /// Bumped whenever the texture or the uniform buffer is (re)allocated, or a rebuilt map
    /// took the terrain map's place.
    pub(crate) generation: u64,
    /// Bumped whenever the terrain map's content changes ([`ShadowMap::note_terrain_drawn`]).
    terrain_version: u64,
    /// Whole copies into the combined map, and rectangle restores (tests).
    copies: u64,
    restores: u64,
}

impl ShadowMap {
    /// Build or resize the map and upload this frame's matrices. `None` releases it. `path_tilt` is
    /// the running pack's sun-path tilt in degrees (the tilt `frame.light_dir` was turned by).
    pub(crate) fn update(
        &mut self,
        gpu: &Gpu,
        settings: Option<ShadowSettings>,
        path_tilt: f32,
        frame: &PackFrame,
    ) {
        let Some(settings) = settings else {
            self.release();
            return;
        };
        let map = |label: &str, usage: wgpu::TextureUsages| {
            let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: settings.resolution,
                    height: settings.resolution,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: SHADOW_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | usage,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            (texture, view)
        };
        if self
            .gpu
            .as_ref()
            .is_none_or(|g| g.resolution != settings.resolution)
        {
            let (texture, view) = map("shaderpack shadow map", wgpu::TextureUsages::COPY_SRC);
            let uniform = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("shaderpack shadow uniform"),
                size: std::mem::size_of::<ShadowUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.gpu = Some(ShadowGpu {
                resolution: settings.resolution,
                texture,
                view,
                uniform,
                uploaded: None,
                combined: None,
                back: None,
            });
            self.generation += 1;
            self.front = None;
        }
        let built = self.gpu.as_mut().expect("built above");
        if settings.entity_casters != built.combined.is_some() {
            built.combined = settings.entity_casters.then(|| {
                // COPY_SRC: tests read it back (`tests/shadow_entity_restore.rs`).
                let (texture, view) = map(
                    "shaderpack shadow map (with entities)",
                    wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
                );
                Combined {
                    texture,
                    view,
                    synced: None,
                    dirty: Dirty::Unknown,
                    restore: Restore::new(gpu, &built.view),
                }
            });
            self.generation += 1;
        }
        let wanted = ShadowFrame::compute_on_path(settings, frame.light_dir, path_tilt, frame.eye);
        self.inputs = Some((
            settings,
            frame.light_dir,
            path_tilt,
            frame.eye,
            frame.light_strength,
        ));
        // Receivers read the map the terrain map holds while it still covers this eye (a newer
        // one may be on its way, see `terrain/pack.rs`), else this eye's own: a frame that draws
        // the map draws it for that key.
        let receivers = self.front.and_then(|key| self.held(&key)).unwrap_or(wanted);
        self.wanted = Some(wanted);
        self.frame = Some(receivers);
        self.upload(gpu, &wanted);
    }

    /// Upload the uniform: this frame's receiver matrices, and `caster`'s caster matrix (the map
    /// drawn this frame).
    fn upload(&mut self, gpu: &Gpu, caster: &ShadowFrame) {
        let (Some(receivers), Some(inputs), Some(built)) =
            (self.frame, self.inputs, self.gpu.as_mut())
        else {
            return;
        };
        let mut uniform = receivers.uniform(inputs.4);
        uniform.caster = caster.caster_matrix.to_cols_array_2d();
        if built.uploaded != Some(uniform) {
            gpu.write_buffer_staged(&built.uniform, 0, bytemuck::bytes_of(&uniform));
            built.uploaded = Some(uniform);
        }
    }

    /// The matrices of the map drawn for `key` for this frame's eye, while it still covers it.
    pub(crate) fn held(&self, key: &ShadowKey) -> Option<ShadowFrame> {
        let (settings, light, tilt, eye, _) = self.inputs?;
        ShadowFrame::held(settings, light, tilt, eye, key)
    }

    /// The terrain map now holds `key`'s map: receivers use its matrices from this frame on.
    /// `caster` is the map drawn this frame (for the uniform's caster matrix).
    pub(crate) fn commit_front(&mut self, gpu: &Gpu, key: ShadowKey, caster: &ShadowFrame) {
        self.front = Some(key);
        if let Some((settings, light, tilt, eye, _)) = self.inputs {
            self.frame = Some(ShadowFrame::for_key(settings, light, tilt, eye, &key));
        }
        self.upload(gpu, caster);
    }

    /// This frame draws `caster`'s map (into the back map): the uniform's caster matrix.
    pub(crate) fn set_caster(&mut self, gpu: &Gpu, caster: &ShadowFrame) {
        self.upload(gpu, caster);
    }

    /// The map a rebuild draws into, made on first use.
    pub(crate) fn back_view(&mut self, gpu: &Gpu) -> Option<wgpu::TextureView> {
        let built = self.gpu.as_mut()?;
        let resolution = built.resolution;
        let (_, view) = built.back.get_or_insert_with(|| {
            let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("shaderpack shadow map (rebuild)"),
                size: wgpu::Extent3d {
                    width: resolution,
                    height: resolution,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: SHADOW_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            (texture, view)
        });
        Some(view.clone())
    }

    /// A rebuild finished: the back map becomes the terrain map (and the old one the next back
    /// map). Bumps the generation (bind groups over the terrain map are made again) and the
    /// terrain version (the combined map is copied whole).
    pub(crate) fn swap_back(&mut self, gpu: &Gpu) {
        let Some(built) = self.gpu.as_mut() else {
            return;
        };
        let Some((texture, view)) = built.back.take() else {
            return;
        };
        let old_texture = std::mem::replace(&mut built.texture, texture);
        let old_view = std::mem::replace(&mut built.view, view);
        built.back = Some((old_texture, old_view));
        if let Some(combined) = built.combined.as_mut() {
            combined.restore.rebind(gpu, &built.view);
        }
        self.generation += 1;
        self.note_terrain_drawn();
    }

    pub(crate) fn release(&mut self) {
        if self.gpu.take().is_some() {
            self.generation += 1;
        }
        self.frame = None;
        self.wanted = None;
        self.front = None;
    }

    pub(crate) fn allocated(&self) -> bool {
        self.gpu.is_some()
    }

    pub(crate) fn view(&self) -> Option<ShadowView> {
        let gpu = self.gpu.as_ref()?;
        Some(ShadowView {
            view: gpu
                .combined
                .as_ref()
                .map_or_else(|| gpu.view.clone(), |combined| combined.view.clone()),
            terrain_view: gpu.view.clone(),
            uniform: gpu.uniform.clone(),
            frame: self.frame?,
            wanted: self.wanted?,
        })
    }

    /// The terrain map's content changed (a caster render): the combined map is copied whole
    /// before the next entities draw.
    pub(crate) fn note_terrain_drawn(&mut self) {
        self.terrain_version = self.terrain_version.wrapping_add(1);
    }

    /// `(whole copies, rectangle restores)` made into the combined map so far.
    pub(crate) fn entity_stats(&self) -> (u64, u64) {
        (self.copies, self.restores)
    }

    /// Bring the combined map back to the terrain map (a whole copy after the terrain map changed
    /// or with `restore` off, else only the rectangle entities drew into last frame) and hand back
    /// where entities draw this frame. `None` while entity casters are off.
    fn begin_entity_casters(
        &mut self,
        enc: &mut wgpu::CommandEncoder,
        restore: bool,
    ) -> Option<EntityShadowTarget> {
        let version = self.terrain_version;
        let ShadowGpu {
            resolution,
            texture,
            uniform,
            combined,
            ..
        } = self.gpu.as_mut()?;
        let combined = combined.as_mut()?;
        if !restore || combined.synced != Some(version) || combined.dirty == Dirty::Unknown {
            enc.copy_texture_to_texture(
                texture.as_image_copy(),
                combined.texture.as_image_copy(),
                wgpu::Extent3d {
                    width: *resolution,
                    height: *resolution,
                    depth_or_array_layers: 1,
                },
            );
            combined.synced = Some(version);
            self.copies += 1;
        } else if let Dirty::Rect(rect) = combined.dirty {
            combined.restore.record(enc, &combined.view, rect);
            self.restores += 1;
        }
        combined.dirty = Dirty::Clean;
        Some(EntityShadowTarget {
            view: combined.view.clone(),
            uniform: uniform.clone(),
        })
    }

    /// Where this frame's entities drew into the combined map ([`CasterExtent`]), through this
    /// frame's receiver matrix: the next frame puts the terrain map back there.
    fn note_entity_extent(&mut self, extent: CasterExtent) {
        let receiver = self.frame.map(|frame| frame.receiver_matrix);
        let Some(built) = self.gpu.as_mut() else {
            return;
        };
        let resolution = built.resolution;
        let Some(combined) = built.combined.as_mut() else {
            return;
        };
        let drawn = match (extent, receiver) {
            (CasterExtent::Nothing, _) => return,
            (CasterExtent::Within(min, max), Some(receiver)) => {
                match texel_rect(receiver, min, max, resolution) {
                    Some([0, 0, 0, 0]) => return,
                    Some(rect) => Dirty::Rect(rect),
                    None => Dirty::Unknown,
                }
            }
            _ => Dirty::Unknown,
        };
        combined.dirty = match (combined.dirty, drawn) {
            (Dirty::Clean, drawn) => drawn,
            (Dirty::Rect(a), Dirty::Rect(b)) => Dirty::Rect([
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]),
            _ => Dirty::Unknown,
        };
        // Past half the map, a whole copy costs about what the restore would.
        if let Dirty::Rect(r) = combined.dirty {
            let area = u64::from(r[2] - r[0]) * u64::from(r[3] - r[1]);
            if area * 2 > u64::from(resolution) * u64::from(resolution) {
                combined.dirty = Dirty::Unknown;
            }
        }
    }
}

/// Draws this frame's entities into an [`EntityShadowTarget`] (the client wires it to its
/// entity phase; see [`ShadowPhase::set_entity_casters`]), and says where it drew
/// ([`CasterExtent`]).
pub type EntityCasters =
    Box<dyn FnMut(&Gpu, &mut wgpu::CommandEncoder, &EntityShadowTarget) -> CasterExtent>;

/// The phase that renders the shadow map, before the sky and terrain
/// ([`super::order::SHADOW`]). Records nothing unless the running pack has shadows on, and
/// nothing on frames where the cached map is still right.
pub struct ShadowPhase {
    core: ShaderCore,
    terrain: Rc<RefCell<TerrainRenderer>>,
    entities: Option<EntityCasters>,
    /// Put back only where entities drew last frame ([`ENTITY_RESTORE_ENV`]).
    restore: bool,
}

impl ShadowPhase {
    /// The phase's name in `PhaseList` and GPU timings.
    pub const NAME: &'static str = "shaderpack/shadow";

    /// A phase drawing `terrain`'s casters into `core`'s shadow map.
    #[must_use]
    pub fn new(core: ShaderCore, terrain: Rc<RefCell<TerrainRenderer>>) -> ShadowPhase {
        ShadowPhase {
            core,
            terrain,
            entities: None,
            restore: entity_restore_default(),
        }
    }

    /// How this frame's entities are drawn into the shadow map while the running pack has
    /// entity casters on. Each frame they draw into a copy of the cached terrain map.
    pub fn set_entity_casters(&mut self, casters: EntityCasters) {
        self.entities = Some(casters);
    }

    /// Whether the combined map is brought back to the terrain map by putting back only the
    /// rectangle last frame's entities drew into (the default, [`ENTITY_RESTORE_ENV`]) or by a
    /// whole copy every frame (as before; tests and A/B runs).
    pub fn set_entity_restore(&mut self, restore: bool) {
        self.restore = restore;
    }
}

impl RenderPhase for ShadowPhase {
    fn name(&self) -> &'static str {
        Self::NAME
    }

    fn enabled(&self) -> bool {
        // No direct light (the Nether, the End, the instant the sun hands over to the moon):
        // receivers skip the map too, so there is nothing to draw.
        self.core.any_running()
            && self.core.config().shadows.is_some()
            && self.core.frame().light_strength > 0.0
    }

    fn record(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        _view: &wgpu::TextureView,
        _cam: &Camera,
    ) {
        let renders = self.terrain.borrow().shadow_pass_stats().1;
        self.terrain
            .borrow_mut()
            .record_pack_shadows(gpu, enc, &self.core);
        if self.terrain.borrow().shadow_pass_stats().1 != renders {
            self.core.with_shadow(ShadowMap::note_terrain_drawn);
        }
        // With entity casters on, receivers sample the combined map: bring it back to the
        // terrain map every frame (even with no entity hook installed, so it is never stale or
        // empty), then add this frame's entities.
        let restore = self.restore;
        if let Some(target) = self
            .core
            .with_shadow(|map| map.begin_entity_casters(enc, restore))
        {
            if let Some(entities) = self.entities.as_mut() {
                let extent = entities(gpu, enc, &target);
                self.core.with_shadow(|map| map.note_entity_extent(extent));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> ShadowSettings {
        ShadowSettings::default()
    }

    fn project(m: Mat4, p: Vec3) -> Vec3 {
        let c = m * p.extend(1.0);
        c.truncate() / c.w
    }

    /// A kept map's matrices for an eye in the key's own cell are the eye's own, bit for bit.
    #[test]
    fn a_held_key_in_its_own_cell_gives_the_eyes_own_matrices() {
        let light = Vec3::new(-0.4, 0.9, 0.2).normalize();
        for (i, eye) in [
            DVec3::new(100.2, 70.0, 100.2),
            DVec3::new(-1234.567, 81.25, 9876.5),
            DVec3::new(0.01, 64.0, -0.01),
        ]
        .into_iter()
        .enumerate()
        {
            let own = ShadowFrame::compute_on_path(settings(), light, 25.0, eye);
            let held = ShadowFrame::held(settings(), light, 25.0, eye, &own.key)
                .unwrap_or_else(|| panic!("eye {i}: its own key covers it"));
            assert_eq!(held, own, "eye {i}");
        }
    }

    /// While a kept map covers the eye, every receiver a fresh map would shadow (out to the fade's
    /// end, plus the filter's reach) falls on the kept map, and reads it exactly where its casters
    /// were stored; outside the window the map is refused.
    #[test]
    fn a_kept_map_covers_the_view_while_the_eye_stays_near_it() {
        let light = Vec3::new(-0.35, 0.92, 0.18).normalize();
        let s = settings();
        let eye0 = DVec3::new(37.3, 75.6, -12.8);
        let kept = ShadowFrame::compute_on_path(s, light, 25.0, eye0);
        let res = s.resolution as f32;
        let reach = 6.0 + 4.0; // texels: the most softness plus the normal offset
        let world = DVec3::new(41.0, 70.0, -9.0);
        let stored = project(kept.caster_matrix, (world - kept.caster_origin).as_vec3());
        let (mut held, mut refused) = (0, 0);
        for dx in -12..=12 {
            for dz in -12..=12 {
                for dy in [-2.0, 0.0, 1.25] {
                    let eye = eye0 + DVec3::new(f64::from(dx) * 0.5, dy, f64::from(dz) * 0.5);
                    let Some(frame) = ShadowFrame::held(s, light, 25.0, eye, &kept.key) else {
                        refused += 1;
                        continue;
                    };
                    held += 1;
                    // Exact where the map stored it.
                    let read = project(frame.receiver_matrix, (world - eye).as_vec3());
                    assert!(
                        (read - stored).length() < 1e-5,
                        "eye {eye}: {read} vs {stored}"
                    );
                    // Every receiver out to the fade's end lands on the map with the reach to spare.
                    let fade_end = frame.fade[1];
                    for k in 0..64 {
                        let a = k as f32 / 64.0 * std::f32::consts::TAU;
                        for up in [-0.6f32, 0.0, 0.6] {
                            let dir = Vec3::new(a.cos(), up, a.sin()).normalize();
                            let p = project(frame.receiver_matrix, dir * fade_end);
                            let x = (p.x * 0.5 + 0.5) * res;
                            let y = (0.5 - p.y * 0.5) * res;
                            assert!(
                                x >= reach && x <= res - reach && y >= reach && y <= res - reach,
                                "eye {eye}: a receiver at the fade's end lands at {x}, {y}"
                            );
                            assert!((0.0..=1.0).contains(&p.z), "depth {}", p.z);
                        }
                    }
                }
            }
        }
        assert!(held > 100, "the window holds the map ({held})");
        assert!(refused > 100, "and ends ({refused})");
        // Another light, size or a far eye: refused.
        let turned = Vec3::new(-0.5, 0.86, 0.18).normalize();
        assert!(ShadowFrame::held(s, turned, 25.0, eye0, &kept.key).is_none());
        let bigger = ShadowSettings {
            resolution: 4096,
            ..s
        };
        assert!(ShadowFrame::held(bigger, light, 25.0, eye0, &kept.key).is_none());
        let far = eye0 + DVec3::new(9.0, 0.0, 0.0);
        assert!(ShadowFrame::held(s, light, 25.0, far, &kept.key).is_none());
    }

    /// The rectangle a box covers in the map holds the texel of every point inside the box, with
    /// the slack; a box off the map is empty, and a box that is not finite has none.
    #[test]
    fn an_entity_box_maps_to_the_texels_it_covers() {
        let eye = DVec3::new(10.5, 70.0, -3.25);
        let frame = ShadowFrame::compute(settings(), Vec3::new(-0.4, 0.9, 0.1).normalize(), eye);
        let res = settings().resolution;
        let (min, max) = (Vec3::new(1.0, -1.6, 2.0), Vec3::new(1.6, 0.2, 2.6));
        let rect = texel_rect(frame.receiver_matrix, min, max, res).expect("finite");
        assert!(rect[2] > rect[0] && rect[3] > rect[1], "{rect:?}");
        for i in 0..=10 {
            for j in 0..=10 {
                for k in 0..=10 {
                    let t = Vec3::new(i as f32, j as f32, k as f32) / 10.0;
                    let p = min + (max - min) * t;
                    let c = frame.receiver_matrix * p.extend(1.0);
                    let x = (c.x / c.w * 0.5 + 0.5) * res as f32;
                    let y = (0.5 - c.y / c.w * 0.5) * res as f32;
                    assert!(
                        x >= rect[0] as f32 + 1.0 && x <= rect[2] as f32 - 1.0,
                        "x {x} in {rect:?}"
                    );
                    assert!(
                        y >= rect[1] as f32 + 1.0 && y <= rect[3] as f32 - 1.0,
                        "y {y} in {rect:?}"
                    );
                }
            }
        }
        // A player-sized box covers a few texels around its own footprint, not the map.
        assert!(rect[2] - rect[0] < 60 && rect[3] - rect[1] < 60, "{rect:?}");
        let far = Vec3::splat(5000.0);
        assert_eq!(
            texel_rect(frame.receiver_matrix, far, far + Vec3::ONE, res),
            Some([0; 4])
        );
        assert_eq!(texel_rect(frame.receiver_matrix, Vec3::NAN, max, res), None);
    }

    #[test]
    fn receivers_and_casters_agree_on_the_same_world_point() {
        let eye = DVec3::new(1234.567, 81.25, -9876.5);
        let frame = ShadowFrame::compute(settings(), Vec3::new(-0.5, 0.8, 0.0), eye);
        let world = DVec3::new(1240.0, 70.0, -9870.0);
        let as_receiver = project(frame.receiver_matrix, (world - eye).as_vec3());
        let as_caster = project(frame.caster_matrix, (world - frame.caster_origin).as_vec3());
        assert!(
            (as_receiver - as_caster).length() < 1e-4,
            "{as_receiver} vs {as_caster}"
        );
        assert!(as_receiver.x.abs() < 1.0 && as_receiver.y.abs() < 1.0);
        assert!((0.0..=1.0).contains(&as_receiver.z));
    }

    #[test]
    fn a_point_nearer_the_light_has_a_smaller_depth() {
        let eye = DVec3::new(0.5, 64.0, 0.5);
        let light = Vec3::new(-0.3, 0.95, 0.0).normalize();
        let frame = ShadowFrame::compute(settings(), light, eye);
        let low = project(frame.receiver_matrix, Vec3::new(0.0, -2.0, 0.0));
        let high = project(frame.receiver_matrix, Vec3::new(0.0, 10.0, 0.0));
        assert!(high.z < low.z);
    }

    /// A cached map must stay valid for as long as its
    /// key holds. A jump or a fall moves the eye along the light without changing the key, so the
    /// depths the map stored and the depths receivers compare against must not depend on the
    /// eye's exact light-space depth.
    #[test]
    fn a_cached_map_stays_valid_while_its_key_holds() {
        let light = Vec3::new(-0.4, 0.9, 0.0).normalize();
        let eye_a = DVec3::new(100.5, 70.0, 100.5);
        let cached = ShadowFrame::compute(settings(), light, eye_a);
        let world = DVec3::new(104.0, 66.0, 97.0);
        let stored = project(
            cached.caster_matrix,
            (world - cached.caster_origin).as_vec3(),
        );
        let mut checked = 0;
        // Jump heights in 0.1-block steps: every one that keeps the key must read the same depth.
        for tenth in 1..=12 {
            let eye_b = eye_a + DVec3::new(0.0, f64::from(tenth) * 0.1, 0.0);
            let now = ShadowFrame::compute(settings(), light, eye_b);
            if now.key != cached.key {
                continue;
            }
            checked += 1;
            let read = project(now.receiver_matrix, (world - eye_b).as_vec3());
            assert!(
                (read - stored).length() < 1e-5,
                "eye +{:.1}: receiver reads {read}, the cached map stored {stored}",
                f64::from(tenth) * 0.1
            );
        }
        assert!(
            checked > 0,
            "no jump height kept the key; move the test eye"
        );
    }

    #[test]
    fn walking_keeps_the_map_and_its_texel_grid() {
        let light = Vec3::new(-0.4, 0.9, 0.0).normalize();
        let world = DVec3::new(105.0, 66.0, 98.0);
        let res = settings().resolution as f32;
        let mut keys = std::collections::BTreeSet::new();
        let mut first_texel = None;
        // Walk 6 blocks in 0.05-block steps (120 frames of sprinting).
        for step in 0..120 {
            let eye = DVec3::new(100.2 + f64::from(step) * 0.05, 70.0, 100.2);
            let frame = ShadowFrame::compute(settings(), light, eye);
            keys.insert(frame.key);
            // The fixed world point's position inside its texel never changes: no shimmer.
            let p = project(frame.receiver_matrix, (world - eye).as_vec3());
            let texel = (p.truncate() * 0.5 * res).fract();
            let texel = texel.map(|v| if v < 0.0 { v + 1.0 } else { v });
            match first_texel {
                None => first_texel = Some(texel),
                Some(first) => {
                    let d = (texel - first).abs();
                    let d = d.map(|v| v.min(1.0 - v));
                    assert!(d.length() < 2e-2, "texel phase moved by {d} at step {step}");
                }
            }
        }
        // The cached map survives most of the walk: a new key every few blocks, not per frame.
        assert!(
            keys.len() <= 4,
            "{} distinct maps over 6 blocks",
            keys.len()
        );
    }

    #[test]
    fn the_sun_crawl_changes_the_map_in_steps() {
        let eye = DVec3::new(0.0, 70.0, 0.0);
        // 200 consecutive ticks (10 seconds) of sun movement: about 3 degrees.
        let mut steps = std::collections::BTreeSet::new();
        let mut changes = 0;
        let mut last = None;
        for tick in 0..200 {
            let dir = crate::shaderpack::frame::sun_direction(0.1 + tick as f32 / 24_000.0);
            let key = ShadowFrame::compute(settings(), dir, eye).key;
            steps.insert(key.direction_step);
            if last.is_some_and(|l| l != key) {
                changes += 1;
            }
            last = Some(key);
        }
        assert!(steps.len() > 5, "the direction does follow the sun");
        assert!(changes < 30, "re-rendered on {changes} of 200 ticks");
    }
}
