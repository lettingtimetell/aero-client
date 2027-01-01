//! The world drawn at part of the window's size and stretched over the window ("3D Resolution").
//!
//! A graphics chip that shares the processor's memory spends most of a frame on pixels. With a
//! scale below 100 % the phases of the world, everything before [`WORLD_END`], draw into a
//! smaller picture with a depth buffer of its own; that picture is stretched over the frame's
//! target, and the hand, the overlays and the interface follow at the window's size, as always.
//!
//! The world's phases don't know: they are recorded with a second [`Gpu`] whose configuration and
//! depth buffer have the smaller size ([`Gpu::at_size`]), and take whatever they size by the
//! screen from it (fog, ambient occlusion, anti-aliasing, volumetric clouds, outline widths).
//!
//! Text in the world would be hard to read when stretched. A phase that says so
//! ([`RenderPhase::stays_sharp`]) is left out of the small picture and drawn right after the
//! stretching, at the window's size. It still hides behind the world: the small depth buffer is
//! stretched into the window's own at the point of the frame where the phase would have drawn, but
//! only where the phase says that it has text ([`ScreenArea`]).
//!
//! Nothing here runs at 100 %, in a frame drawn offscreen at a size of its own (a video export)
//! or with MSAA, whose samples would have to be stretched too.

use super::{
    end_shared_pass, phase_record_span, restore_unjittered_camera, settle_frame_clear,
    shared_pass_kind, CameraUniform, GpuFrameTimer, PhaseList, PhaseOrder, RenderPhase,
    SceneIntermediate, SceneTargets, SharedPass, GPU_BLIT_SCOPE, GPU_CLEAR_SCOPE, GPU_FRAME_SCOPE,
};
use crate::{Camera, Gpu, DEPTH_FORMAT};
use glam::{Mat4, Vec2, Vec3};

/// The first phases that always draw at the window's size: whatever comes after the world and
/// its anti-aliasing and motion blur, which are the waypoint labels, then the hand.
pub const WORLD_END: PhaseOrder = PhaseOrder(PhaseOrder::VELOCITY_BLUR.0 + 1);

/// The lowest scale, in percent of the window's width and height.
pub const MIN_WORLD_SCALE: u32 = 25;

/// The GPU timer's name for the stretching.
const GPU_STRETCH_SCOPE: &str = "world stretch";

/// The size the world is drawn at in a window of `width` by `height`.
#[must_use]
pub fn world_size(percent: u32, width: u32, height: u32) -> (u32, u32) {
    let percent = u64::from(percent.clamp(MIN_WORLD_SCALE, 100));
    let part = |full: u32| {
        let part = (u64::from(full.max(1)) * percent + 50) / 100;
        u32::try_from(part).unwrap_or(full).max(1)
    };
    (part(width), part(height))
}

/// A part of the picture, in tiles: where text that stays sharp needs the world's depth. Filling
/// a whole depth buffer takes built-in graphics as long as a good part of the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenArea {
    /// A bit per tile, from the left.
    rows: [u32; Self::ROWS as usize],
}

impl ScreenArea {
    const COLUMNS: u32 = u32::BITS;
    const ROWS: u32 = 18;

    /// No part of the picture.
    pub const NOTHING: Self = Self {
        rows: [0; Self::ROWS as usize],
    };

    /// Add the whole picture.
    pub fn add_all(&mut self) {
        self.rows = [u32::MAX; Self::ROWS as usize];
    }

    /// Add what a flat shape with these corners covers, seen through `view_proj`.
    pub fn add_shape(&mut self, view_proj: &Mat4, corners: impl IntoIterator<Item = [f32; 3]>) {
        let (mut low, mut high) = (Vec2::INFINITY, Vec2::NEG_INFINITY);
        let mut behind = false;
        for corner in corners {
            let clip = *view_proj * Vec3::from(corner).extend(1.0);
            if clip.w > 1.0e-3 {
                let at = Vec2::new(clip.x, clip.y) / clip.w;
                low = low.min(at);
                high = high.max(at);
            } else {
                behind = true;
            }
        }
        if low.x > high.x {
            return; // Nothing in front of the eye.
        }
        if behind {
            self.add_all();
            return;
        }
        // From -1..1 to tiles, with y down, and some room for rounding.
        const ROOM: f32 = 0.25;
        let tiles = |from: f32, to: f32, count: u32| {
            let from = (from * count as f32 - ROOM).floor().max(0.0);
            let to = (to * count as f32 + ROOM).ceil().min(count as f32);
            (from < to).then_some((from as u32, to as u32))
        };
        let columns = tiles(low.x * 0.5 + 0.5, high.x * 0.5 + 0.5, Self::COLUMNS);
        let rows = tiles(0.5 - high.y * 0.5, 0.5 - low.y * 0.5, Self::ROWS);
        if let (Some((left, right)), Some((top, bottom))) = (columns, rows) {
            let bits = ((1u64 << right) - (1u64 << left)) as u32;
            for row in &mut self.rows[top as usize..bottom as usize] {
                *row |= bits;
            }
        }
    }

    /// The area as rectangles `[x, y, width, height]` in a picture of `width` by `height` pixels.
    pub(crate) fn rectangles(
        &self,
        width: u32,
        height: u32,
    ) -> impl Iterator<Item = [u32; 4]> + '_ {
        let edge = |tile: u32, count: u32, size: u32| {
            (u64::from(tile) * u64::from(size) / u64::from(count)) as u32
        };
        // Equal rows below each other are one band.
        let bands = self.rows.chunk_by(|a, b| a == b).scan(0, |next, band| {
            let top = *next;
            *next += band.len() as u32;
            Some((top, *next, band[0]))
        });
        bands
            .flat_map(move |(top, bottom, bits)| {
                let mut left = bits;
                std::iter::from_fn(move || {
                    let from = left.trailing_zeros();
                    if from == Self::COLUMNS {
                        return None;
                    }
                    let to = from + (left >> from).trailing_ones();
                    left &= !(((1u64 << to) - (1u64 << from)) as u32);
                    Some([from, top, to, bottom])
                })
            })
            .filter_map(move |[from, top, to, bottom]| {
                let (x, right) = (
                    edge(from, Self::COLUMNS, width),
                    edge(to, Self::COLUMNS, width),
                );
                let (y, bottom) = (
                    edge(top, Self::ROWS, height),
                    edge(bottom, Self::ROWS, height),
                );
                (x < right && y < bottom).then(|| [x, y, right - x, bottom - y])
            })
    }
}

/// What [`PhaseList`] keeps for a world drawn smaller. At 100 % only the numbers.
pub(super) struct WorldScale {
    percent: u32,
    small: Option<Box<SmallWorld>>,
    /// The size the world's phases were last told, `None` for the window's.
    told: Option<(u32, u32)>,
    /// Phases were added since, which were built for the window's size.
    mixed: bool,
}

impl WorldScale {
    pub(super) const fn new() -> Self {
        Self {
            percent: 100,
            small: None,
            told: None,
            mixed: false,
        }
    }

    /// A phase was added, or all of them went.
    pub(super) fn phases_changed(&mut self) {
        self.mixed = true;
    }

    /// Every phase was just told the window's size.
    pub(super) fn told_window_size(&mut self) {
        self.told = None;
        self.mixed = false;
    }
}

/// The smaller picture, its depth buffer (in `gpu`) and what stretches both.
struct SmallWorld {
    gpu: Gpu,
    color: wgpu::Texture,
    color_view: wgpu::TextureView,
    /// The snapshot for phases of the world that read the picture so far.
    scene: Option<SceneTargets>,
    scene_idle_frames: u32,
    /// The camera uniform of the window's size, copied over the shared one after the world.
    window_camera: wgpu::Buffer,
    /// The small picture's camera without the anti-aliasing's jitter.
    unjittered: Option<wgpu::Buffer>,
    stretch: Stretch,
}

impl SmallWorld {
    fn new(gpu: &Gpu, (width, height): (u32, u32)) -> Self {
        let small = gpu.at_size(width, height);
        let (color, color_view) = super::scene_texture(
            &small,
            "mc-render small world",
            wgpu::TextureUsages::COPY_SRC,
        );
        let stretch = Stretch::new(&small, &color_view);
        Self {
            window_camera: camera_copy(gpu, "mc-render camera uniform (window)"),
            gpu: small,
            color,
            color_view,
            scene: None,
            scene_idle_frames: 0,
            unjittered: None,
            stretch,
        }
    }

    fn fits(&self, gpu: &Gpu, (width, height): (u32, u32)) -> bool {
        (self.gpu.config.width, self.gpu.config.height) == (width, height)
            && self.gpu.config.format == gpu.config.format
            && self.gpu.device == gpu.device
    }
}

fn camera_copy(gpu: &Gpu, label: &str) -> wgpu::Buffer {
    gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: std::mem::size_of::<CameraUniform>() as u64,
        usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// The two full-screen passes that turn the small picture and its depth into the window's.
struct Stretch {
    color: wgpu::RenderPipeline,
    color_group: wgpu::BindGroup,
    depth: wgpu::RenderPipeline,
    depth_group: wgpu::BindGroup,
}

impl Stretch {
    fn new(small: &Gpu, color_view: &wgpu::TextureView) -> Self {
        let device = &small.device;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("mc-render world stretch"),
            source: wgpu::ShaderSource::Wgsl(include_str!("world_scale.wgsl").into()),
        });
        let texture = |binding, sample_type| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let color_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mc-render world stretch colour"),
            entries: &[
                texture(0, wgpu::TextureSampleType::Float { filterable: true }),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let depth_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mc-render world stretch depth"),
            entries: &[texture(2, wgpu::TextureSampleType::Depth)],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("mc-render world stretch"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let color_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mc-render world stretch colour"),
            layout: &color_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(color_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        let depth_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("mc-render world stretch depth"),
            layout: &depth_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(small.depth_view()),
            }],
        });
        let pipeline = |label: &str,
                        layout: &wgpu::BindGroupLayout,
                        entry: &str,
                        targets: &[Option<wgpu::ColorTargetState>],
                        depth_stencil: Option<wgpu::DepthStencilState>| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(layout)],
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets,
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        Self {
            color: pipeline(
                "mc-render world stretch colour",
                &color_layout,
                "fs_color",
                &[Some(wgpu::ColorTargetState {
                    format: small.config.format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                None,
            ),
            color_group,
            depth: pipeline(
                "mc-render world stretch depth",
                &depth_layout,
                "fs_depth",
                &[],
                Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Always),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
            ),
            depth_group,
        }
    }

    /// Draws the small picture over all of `target`.
    fn color_to(&self, enc: &mut wgpu::CommandEncoder, target: &wgpu::TextureView) {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("mc-render world stretch colour"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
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
        pass.set_pipeline(&self.color);
        pass.set_bind_group(0, &self.color_group, &[]);
        pass.draw(0..3, 0..1);
    }

    /// Fills `area` of the window's depth buffer from the small one, as it is at this point of the
    /// frame. The rest is as far away as can be.
    fn depth_to(&self, enc: &mut wgpu::CommandEncoder, window: &Gpu, area: &ScreenArea) {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("mc-render world stretch depth"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: window.depth_view(),
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.depth);
        pass.set_bind_group(0, &self.depth_group, &[]);
        for [x, y, width, height] in area.rectangles(window.config.width, window.config.height) {
            pass.set_scissor_rect(x, y, width, height);
            pass.draw(0..3, 0..1);
        }
    }
}

/// Records phases one after the other into one picture, as [`PhaseList`] does for a frame at
/// the window's size: phases that opt in share a pass, and one that reads the picture so far gets
/// a copy of it.
struct Run<'a> {
    gpu: &'a Gpu,
    view: &'a wgpu::TextureView,
    texture: &'a wgpu::Texture,
    scene: Option<&'a SceneTargets>,
    share_world: bool,
    share_depth_read: bool,
    shared: Option<SharedPass>,
}

impl Run<'_> {
    fn end_pass(&mut self, enc: &mut wgpu::CommandEncoder, timer: &mut Option<GpuFrameTimer>) {
        end_shared_pass(enc, timer.as_mut(), self.shared.take());
    }

    fn record(
        &mut self,
        enc: &mut wgpu::CommandEncoder,
        timer: &mut Option<GpuFrameTimer>,
        phase: &mut dyn RenderPhase,
        cam: &Camera,
    ) {
        let scene = self.scene.filter(|_| phase.needs_scene_color());
        let kind = if scene.is_some() {
            None
        } else {
            shared_pass_kind(phase, self.share_world, self.share_depth_read)
        };
        // Nothing is pending (one atomic load) unless this run began with the frame's clear.
        settle_frame_clear(self.gpu, enc, phase, kind, scene.is_some());
        if let Some(kind) = kind {
            let _record = phase_record_span(phase);
            if self.shared.as_ref().is_some_and(|open| open.kind != kind) {
                self.end_pass(enc, timer);
            }
            let open = self.shared.get_or_insert_with(|| {
                SharedPass::open(self.gpu, enc, self.view, kind, timer.as_mut())
            });
            open.record(self.gpu, phase, cam);
            return;
        }
        self.end_pass(enc, timer);
        let scope = timer.as_mut().and_then(|t| t.open(enc, phase.name()));
        let _record = phase_record_span(phase);
        if let Some(scene) = scene {
            scene.snapshot_from(enc, self.texture);
            phase.record_scene(self.gpu, enc, self.view, cam, &scene.textures());
        } else {
            phase.record(self.gpu, enc, self.view, cam);
        }
        if let Some(timer) = timer.as_mut() {
            timer.close(enc, scope);
        }
    }
}

/// Keeps the snapshot for a picture of `gpu`'s size while `wanted`, and lets go of it as
/// [`PhaseList`] does when no frame has read one for a while.
fn keep_scene(wanted: bool, gpu: &Gpu, scene: &mut Option<SceneTargets>, idle: &mut u32) {
    if wanted && !scene.as_ref().is_some_and(|s| s.matches(gpu)) {
        *scene = Some(SceneTargets::new(gpu));
    }
    crate::w21_mr::release_when_idle(
        wanted,
        scene,
        idle,
        crate::w21_mr::SCENE_RELEASE_IDLE_FRAMES,
        |scene| scene.intermediate.is_none(),
    );
}

impl PhaseList {
    /// Draw the world at `percent` of the window's width and height and stretch it over the
    /// window. 100, the start value, draws every frame as if this did not exist.
    pub fn set_world_scale(&mut self, percent: u32) {
        let percent = percent.clamp(MIN_WORLD_SCALE, 100);
        self.world_scale.percent = percent;
        if percent == 100 {
            self.world_scale.small = None;
        }
    }

    /// The scale last asked for with [`Self::set_world_scale`], in percent.
    #[must_use]
    pub fn world_scale(&self) -> u32 {
        self.world_scale.percent
    }

    /// Whether a frame drawn now on `gpu` draws the world smaller. Not while the frame is an
    /// offscreen one of a size of its own, with MSAA, or without a world.
    #[must_use]
    pub fn draws_world_smaller(&self, gpu: &Gpu) -> bool {
        self.world_scale.percent < 100
            && gpu.render_override().is_none()
            && gpu.sample_count() == 1
            && self
                .phases
                .iter()
                .take_while(|(order, _)| *order < WORLD_END)
                .any(|(_, phase)| phase.enabled())
    }

    /// Tells the world's phases the size of the picture they are about to draw into, if it is
    /// not the one they were last told.
    pub(super) fn tell_world_size(&mut self, gpu: &Gpu, size: Option<(u32, u32)>) {
        let scale = &mut self.world_scale;
        if scale.told == size && !(scale.mixed && size.is_some()) {
            return;
        }
        scale.told = size;
        scale.mixed = false;
        let (width, height) = size.unwrap_or((gpu.config.width, gpu.config.height));
        for (_, phase) in self
            .phases
            .iter_mut()
            .take_while(|(order, _)| *order < WORLD_END)
        {
            phase.resize(gpu, width, height);
        }
    }

    /// A frame with a smaller world: [`PhaseList::record_frame`] for
    /// [`PhaseList::draws_world_smaller`].
    pub(super) fn record_scaled_frame(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        cam: &Camera,
        partial_ticks: f32,
    ) -> (wgpu::CommandEncoder, Option<usize>) {
        let size = world_size(
            self.world_scale.percent,
            gpu.config.width,
            gpu.config.height,
        );
        let mut small = match self.world_scale.small.take() {
            Some(small) if small.fits(gpu, size) => small,
            _ => {
                self.world_scale.mixed = true;
                Box::new(SmallWorld::new(gpu, size))
            }
        };
        self.tell_world_size(&small.gpu, Some(size));

        let seconds = self.created.elapsed().as_secs_f32();
        gpu.write_camera(&CameraUniform::new(cam, &small.gpu, partial_ticks, seconds));
        gpu.write_camera_uniform(
            &small.window_camera,
            &CameraUniform::new_unjittered(cam, gpu, partial_ticks, seconds),
        );
        let mut jittered = cam.jitter != glam::Vec2::ZERO;
        if jittered {
            let unjittered = small
                .unjittered
                .get_or_insert_with(|| camera_copy(gpu, "mc-render camera uniform (unjittered)"));
            let uniform = CameraUniform::new_unjittered(cam, &small.gpu, partial_ticks, seconds);
            gpu.write_camera_uniform(unjittered, &uniform);
        }

        // Parts of a frame that was recorded and then given up do not belong to this one.
        drop(gpu.take_frame_parts());
        let mut enc = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("mc-render frame (smaller world)"),
            });

        let reads_scene = |phases: &[(PhaseOrder, Box<dyn RenderPhase>)], world: bool| {
            phases.iter().any(|(order, phase)| {
                (*order < WORLD_END) == world && phase.enabled() && phase.needs_scene_color()
            })
        };
        let world_scene = reads_scene(&self.phases, true);
        let window_scene = reads_scene(&self.phases, false);
        keep_scene(
            world_scene,
            &small.gpu,
            &mut small.scene,
            &mut small.scene_idle_frames,
        );
        keep_scene(
            window_scene,
            gpu,
            &mut self.scene,
            &mut self.scene_idle_frames,
        );
        if !self.gpu_timer_built {
            self.gpu_timer_built = true;
            self.gpu_timer = GpuFrameTimer::new(gpu);
        }
        let mut text = ScreenArea::NOTHING;
        for (_, phase) in &self.phases {
            if phase.enabled() && phase.stays_sharp() {
                phase.sharp_area(cam, &mut text);
            }
        }
        let clear_fold = self.clear_fold && !crate::w18_ob_ab::off(crate::w18_ob_ab::CLEAR_FOLD);
        let share_depth_read =
            self.depth_read_pass && !crate::w18_ob_ab::off(crate::w18_ob_ab::DEPTH_READ_PASS);
        let share_world = self.shared_world_pass;
        let clear_color = self.clear_color;
        let Self {
            phases,
            scene,
            gpu_timer: timer,
            direct_scene,
            ..
        } = self;
        if let Some(timer) = timer.as_mut() {
            timer.begin_frame(gpu);
        }
        let frame_scope = timer
            .as_mut()
            .and_then(|t| t.open(&mut enc, GPU_FRAME_SCOPE));

        // The world, into the small picture.
        let world_end = phases.partition_point(|(order, _)| *order < WORLD_END);
        let (world, window) = phases.split_at_mut(world_end);
        let SmallWorld {
            gpu: small_gpu,
            color,
            color_view,
            scene: small_scene,
            window_camera,
            unjittered,
            stretch,
            ..
        } = &*small;
        if clear_fold {
            small_gpu.arm_frame_clear(color_view, clear_color);
        } else {
            let scope = timer
                .as_mut()
                .and_then(|t| t.open(&mut enc, GPU_CLEAR_SCOPE));
            drop(small_gpu.begin_clear_pass(&mut enc, color_view, clear_color));
            if let Some(timer) = timer.as_mut() {
                timer.close(&mut enc, scope);
            }
        }
        let mut run = Run {
            gpu: small_gpu,
            view: color_view,
            texture: color,
            scene: small_scene.as_ref().filter(|_| world_scene),
            share_world,
            share_depth_read,
            shared: None,
        };
        let stretch_depth = |enc: &mut wgpu::CommandEncoder, timer: &mut Option<GpuFrameTimer>| {
            small_gpu.flush_frame_clear(enc);
            let scope = timer.as_mut().and_then(|t| t.open(enc, GPU_STRETCH_SCOPE));
            stretch.depth_to(enc, gpu, &text);
            if let Some(timer) = timer.as_mut() {
                timer.close(enc, scope);
            }
        };
        let mut depth_there = false;
        for (order, phase) in world.iter_mut() {
            if !phase.enabled() {
                continue;
            }
            if jittered && *order >= PhaseOrder::TEMPORAL_AA {
                run.end_pass(&mut enc, timer);
                jittered = false;
                restore_unjittered_camera(small_gpu, &mut enc, unjittered.as_ref());
            }
            if phase.stays_sharp() {
                if !depth_there {
                    run.end_pass(&mut enc, timer);
                    stretch_depth(&mut enc, timer);
                    depth_there = true;
                }
                continue;
            }
            run.record(&mut enc, timer, &mut **phase, cam);
        }
        run.end_pass(&mut enc, timer);
        small_gpu.flush_frame_clear(&mut enc);
        if !depth_there
            && window
                .iter()
                .any(|(_, phase)| phase.enabled() && phase.stays_sharp())
        {
            stretch_depth(&mut enc, timer);
        }

        // The window: the stretched world, its sharp text, then everything that comes after.
        let direct = window_scene && *direct_scene && super::direct_scene_target(gpu, target);
        let scene = scene.as_mut().filter(|_| window_scene);
        let scene = scene.map(|scene| {
            if !direct && scene.intermediate.is_none() {
                scene.intermediate = Some(SceneIntermediate::new(gpu));
            }
            &*scene
        });
        let intermediate = scene
            .and_then(|scene| scene.intermediate.as_ref())
            .filter(|_| !direct);
        let (view, texture) = intermediate.map_or((target, target.texture()), |inter| {
            (&inter.color_view, &inter.color)
        });
        let scope = timer
            .as_mut()
            .and_then(|t| t.open(&mut enc, GPU_STRETCH_SCOPE));
        stretch.color_to(&mut enc, view);
        if let Some(timer) = timer.as_mut() {
            timer.close(&mut enc, scope);
        }
        restore_unjittered_camera(gpu, &mut enc, Some(window_camera));
        let mut run = Run {
            gpu,
            view,
            texture,
            scene,
            share_world,
            share_depth_read,
            shared: None,
        };
        let sharp = world.iter_mut().filter(|(_, phase)| phase.stays_sharp());
        for (_, phase) in sharp.chain(window.iter_mut()) {
            if phase.enabled() {
                run.record(&mut enc, timer, &mut **phase, cam);
            }
        }
        run.end_pass(&mut enc, timer);

        if let Some(inter) = intermediate {
            let scope = timer
                .as_mut()
                .and_then(|t| t.open(&mut enc, GPU_BLIT_SCOPE));
            inter.blit_to(&mut enc, target);
            if let Some(timer) = timer.as_mut() {
                timer.close(&mut enc, scope);
            }
        }
        self.world_scale.small = Some(small);
        (enc, frame_scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worlds_size_is_the_rounded_share_of_the_windows() {
        assert_eq!(world_size(100, 1920, 1080), (1920, 1080));
        assert_eq!(world_size(75, 1920, 1080), (1440, 810));
        assert_eq!(world_size(67, 1920, 1080), (1286, 724));
        assert_eq!(world_size(50, 1365, 767), (683, 384));
        assert_eq!(world_size(50, 1, 1), (1, 1), "never empty");
        assert_eq!(world_size(0, 100, 100), (25, 25), "held at the lowest");
        assert_eq!(world_size(300, 100, 100), (100, 100));
    }

    #[test]
    fn an_area_covers_its_shapes_and_little_more() {
        // Seen through no camera at all: x and y are the picture's -1..1, y up.
        let flat = Mat4::IDENTITY;
        let boxed = |[x0, y0, x1, y1]: [f32; 4]| {
            [[x0, y0, 0.5], [x1, y0, 0.5], [x1, y1, 0.5], [x0, y1, 0.5]]
        };
        let (width, height) = (640, 361);
        let covered = |area: &ScreenArea| {
            let mut pixels = vec![false; (width * height) as usize];
            for [x, y, w, h] in area.rectangles(width, height) {
                assert!(w > 0 && h > 0 && x + w <= width && y + h <= height);
                for y in y..y + h {
                    for x in x..x + w {
                        let pixel = &mut pixels[(y * width + x) as usize];
                        assert!(!*pixel, "twice");
                        *pixel = true;
                    }
                }
            }
            pixels
        };
        let shapes = [
            [-0.5, 0.2, -0.3, 0.25],
            [0.1, -0.9, 0.8, -0.88],
            [0.9, 0.9, 3.0, 3.0],
        ];
        let mut area = ScreenArea::NOTHING;
        for shape in shapes {
            area.add_shape(&flat, boxed(shape));
        }
        let pixels = covered(&area);
        for (i, &there) in pixels.iter().enumerate() {
            let x = (i as u32 % width) as f32 / width as f32 * 2.0 - 1.0;
            let y = 1.0 - (i as u32 / width) as f32 / height as f32 * 2.0;
            let within = |room: f32| {
                shapes.iter().any(|[x0, y0, x1, y1]| {
                    x >= x0 - room && x <= x1 + room && y >= y0 - room && y <= y1 + room
                })
            };
            assert!(there || !within(0.01), "{x} {y} is missing");
            assert!(!there || within(0.16), "{x} {y} is too much");
        }

        let mut all = ScreenArea::NOTHING;
        all.add_all();
        assert!(covered(&all).iter().all(|&there| there));
        assert_eq!(all.rectangles(width, height).count(), 1);
        assert_eq!(all.rectangles(3, 2).count(), 1, "smaller than its tiles");
    }

    #[test]
    fn an_area_leaves_out_what_the_eye_cannot_see() {
        let mut camera = Camera::default();
        camera.update();
        let seen = camera.view_proj();
        // Ahead of the eye and behind it, whichever way this camera looks.
        let ahead = seen.inverse().project_point3(Vec3::new(0.0, 0.0, 0.5));
        let plate = |middle: Vec3| {
            [(-0.1, -0.1), (0.1, -0.1), (0.1, 0.1), (-0.1, 0.1)]
                .map(|(x, y)| (middle + Vec3::new(x, y, 0.0)).to_array())
        };
        let area = |corners: &[[f32; 3]]| {
            let mut area = ScreenArea::NOTHING;
            area.add_shape(&seen, corners.iter().copied());
            area
        };
        let (front, back) = (ahead.normalize() * 9.0, ahead.normalize() * -9.0);
        let small = area(&plate(front));
        assert_ne!(small, ScreenArea::NOTHING);
        assert!(small.rows.iter().map(|row| row.count_ones()).sum::<u32>() <= 16);
        assert_eq!(area(&plate(back)), ScreenArea::NOTHING);
        // Through the eye's own plane: no saying where that ends on the screen.
        let mut all = ScreenArea::NOTHING;
        all.add_all();
        assert_eq!(area(&[front.to_array(), back.to_array()]), all);
        assert_eq!(area(&[]), ScreenArea::NOTHING);
    }

    #[test]
    fn the_world_ends_between_its_motion_blur_and_the_hand() {
        assert!(PhaseOrder::VELOCITY_BLUR < WORLD_END);
        assert!(PhaseOrder::TEMPORAL_AA < WORLD_END);
        assert!(WORLD_END < PhaseOrder::FIRST_PERSON);
    }
}
