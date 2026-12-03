//! The shader packs build what they draw with before its first use, so nothing is built on the
//! frame the sun first comes into view (a flick toward it) or the first player walks into view.
//!
//! Measured on the lockstep SkyWars fight at 1080p (RTX 5070 Ti, Vulkan): the frame the light
//! first came on screen built the light rays' pipelines and targets, 2.9 to 5.1 ms against a
//! median of 1.2 ms with the driver's shader cache warm, tens of ms with it cold.
//!
//! * Classic's light rays and Dreamy's: built on the pack's first enabled frame, light on screen
//!   or not; a later frame with the light on screen only records.
//! * Dreamy's composite keeps one bind group while the light crosses the screen's edge.
//! * The entity shadow pipeline: built on the first shadow frame, with no entity in view.
//!
//! Every test skips (printing `SKIP:`) when the machine has no adapter.

use glam::{DVec3, Vec3};
use mc_render::entity::EntityPhase;
use mc_render::shaderpack::dreamy::{DreamyAtmospherePhase, DreamySettings, RaySettings};
use mc_render::shaderpack::shadow::SHADOW_FORMAT;
use mc_render::shaderpack::{order, PackFrame, PackId, RaysPhase, ShaderCore};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, RenderError, RenderPhase, SceneTextures};
use std::cell::RefCell;
use std::rc::Rc;

const W: u32 = 320;
const H: u32 = 180;

fn headless() -> Option<Gpu> {
    match Gpu::headless(
        W,
        H,
        GpuOptions {
            vsync: false,
            sample_count: 1,
            low_power: false,
        },
    ) {
        Ok(gpu) => Some(gpu),
        Err(RenderError::NoAdapter) => {
            eprintln!("SKIP: no wgpu adapter on this machine");
            None
        }
        Err(e) => panic!("headless context creation failed: {e}"),
    }
}

/// The client's `Shared`: the list owns one handle, the test keeps the other.
struct Handle<T>(Rc<RefCell<T>>);

impl<T> Clone for Handle<T> {
    fn clone(&self) -> Self {
        Handle(Rc::clone(&self.0))
    }
}

impl<T> Handle<T> {
    fn new(value: T) -> Self {
        Handle(Rc::new(RefCell::new(value)))
    }

    fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        f(&mut self.0.borrow_mut())
    }
}

impl<T: RenderPhase> RenderPhase for Handle<T> {
    fn record(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        cam: &Camera,
    ) {
        self.0.borrow_mut().record(gpu, enc, view, cam);
    }

    fn name(&self) -> &'static str {
        self.0.borrow().name()
    }

    fn enabled(&self) -> bool {
        self.0.borrow().enabled()
    }

    fn needs_scene_color(&self) -> bool {
        self.0.borrow().needs_scene_color()
    }

    fn record_scene(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        cam: &Camera,
        scene: &SceneTextures<'_>,
    ) {
        self.0.borrow_mut().record_scene(gpu, enc, view, cam, scene);
    }
}

/// A camera at y = 100 looking `yaw` degrees from south (+Z), level.
fn camera(yaw: f32) -> Camera {
    let mut cam = Camera {
        pos: DVec3::new(0.0, 100.0, 0.0),
        yaw,
        ..Camera::default()
    };
    cam.set_viewport(W, H);
    cam.update();
    cam
}

/// A core running `pack` with the sun low in the south (+Z), shining.
fn core_with_sun(gpu: &Gpu, pack: PackId, cam: &Camera) -> ShaderCore {
    let core = ShaderCore::new();
    core.set_active(Some(pack));
    let sun = Vec3::new(0.0, 0.02, 1.0).normalize();
    core.set_frame(
        gpu,
        PackFrame {
            in_world: true,
            eye: cam.pos,
            view: cam.view,
            proj: cam.proj,
            far: cam.far,
            width: W,
            height: H,
            sun_dir: sun,
            sun_disc: sun,
            moon_dir: -sun,
            light_dir: sun,
            light_is_sun: true,
            light_strength: 1.0,
            fog_color_display: Vec3::new(0.75, 0.85, 1.0),
            ..PackFrame::default()
        },
    );
    core
}

fn render(gpu: &mut Gpu, phases: &mut PhaseList, cam: &Camera) {
    let frame = gpu.acquire().expect("acquire");
    phases.render(gpu, frame.view(), cam, 0.0);
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
}

/// Classic's rays: the first enabled frame, with the sun behind the camera, builds everything
/// the rays draw with; turning to face the sun then records them.
#[test]
fn classic_rays_are_built_before_the_sun_comes_into_view() {
    let Some(mut gpu) = headless() else {
        return;
    };
    let away = camera(180.0);
    let core = core_with_sun(&gpu, PackId::Classic, &away);
    let rays = Handle::new(RaysPhase::new(core.clone(), PackId::Classic));
    rays.with(|phase| phase.set_strength(0.4));
    let mut phases = PhaseList::new();
    phases.insert(order::WORLD, Box::new(rays.clone()));
    render(&mut gpu, &mut phases, &away);
    assert_eq!(
        rays.with(|phase| phase.records()),
        0,
        "the sun is behind the camera"
    );
    assert!(
        rays.with(|phase| phase.allocated()),
        "the rays' pipelines are built before the sun comes into view"
    );
    assert!(
        rays.with(|phase| phase.ready()),
        "and their targets and bind group too"
    );
    let facing = camera(0.0);
    render(&mut gpu, &mut phases, &facing);
    assert_eq!(
        rays.with(|phase| phase.records()),
        1,
        "facing the sun records the rays"
    );
}

/// Dreamy's rays: built on the first frame with the light behind the camera; the composite's
/// bind group, made once, survives the light coming into view and leaving it again.
#[test]
fn dreamy_rays_are_built_before_the_light_comes_into_view() {
    let Some(mut gpu) = headless() else {
        return;
    };
    let away = camera(180.0);
    let core = core_with_sun(&gpu, PackId::Dreamy, &away);
    let atmosphere = Handle::new(DreamyAtmospherePhase::new(core.clone()));
    atmosphere.with(|phase| {
        phase.set_settings(DreamySettings {
            rays: Some(RaySettings {
                strength: 0.4,
                length: 0.7,
            }),
            ..DreamySettings::default()
        });
    });
    let mut phases = PhaseList::new();
    phases.insert(order::WORLD, Box::new(atmosphere.clone()));
    render(&mut gpu, &mut phases, &away);
    assert_eq!(atmosphere.with(|phase| phase.passes_recorded()), 1);
    assert_eq!(
        atmosphere.with(|phase| phase.sub_passes()).1,
        0,
        "the light is behind the camera"
    );
    assert!(
        atmosphere.with(|phase| phase.rays_ready()),
        "the rays are built before the light comes into view"
    );
    let bindings = atmosphere.with(|phase| phase.bindings_built());
    assert_eq!(bindings, 1);
    let facing = camera(0.0);
    for (cam, rays) in [(&facing, 1), (&away, 1), (&facing, 2), (&away, 2)] {
        render(&mut gpu, &mut phases, cam);
        assert_eq!(atmosphere.with(|phase| phase.sub_passes()).1, rays);
    }
    assert_eq!(
        atmosphere.with(|phase| phase.bindings_built()),
        bindings,
        "the light crossing the screen's edge rebuilds no bind group"
    );
}

/// The entity shadow pipeline: built on the first call, before any entity casts.
#[test]
fn the_entity_shadow_pipeline_is_built_on_the_first_shadow_frame() {
    let Some(gpu) = headless() else {
        return;
    };
    let mut entities = EntityPhase::new(&gpu);
    entities.finish(&gpu);
    let map = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("test shadow map"),
        size: wgpu::Extent3d {
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: SHADOW_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = map.create_view(&wgpu::TextureViewDescriptor::default());
    let uniform = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("test shadow uniform"),
        size: std::mem::size_of::<mc_render::shaderpack::ShadowUniform>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut enc = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    assert!(!entities.pack_shadow_ready());
    assert_eq!(
        entities.record_pack_shadow(&gpu, &mut enc, &view, &uniform),
        0,
        "no entity casts"
    );
    assert!(
        entities.pack_shadow_ready(),
        "the pipeline is ready before the first entity comes into view"
    );
    gpu.submit_frame(enc.finish());
}
