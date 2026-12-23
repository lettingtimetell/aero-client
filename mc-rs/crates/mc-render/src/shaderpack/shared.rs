//! [`ShaderCore`]: the state every pack phase shares.
//!
//! One per client, created by the glue (`app/mods/tw_shaders.rs`) and cloned into every pack
//! phase (clones share one state; it is an `Rc`). It holds which pack is on, this frame's
//! [`PackFrame`], the running pack's [`CoreConfig`], and the GPU resources the core features
//! share: the frame uniform buffer and the shadow map. All of them are built on first use while a
//! pack runs and dropped when no pack runs ([`ShaderCore::release_unused`]), so with every pack
//! off the core holds no GPU memory and its phases report `enabled() == false`.

use std::cell::RefCell;
use std::rc::Rc;

use super::climate::{self, ClimateMap};
use super::config::{CoreConfig, PackMesh, RayTracingSettings};
use super::frame::{LightColors, PackFrame, PackFrameUniform, PackId};
use super::materials::MaterialAtlases;
use super::shadow::{ShadowMap, ShadowView};
use super::weather::WeatherGpu;
use crate::sky::clouds::CloudField;
use crate::Gpu;

/// The shared shader-pack state. Cheap to clone (an `Rc`); every clone sees the same state.
#[derive(Clone, Default)]
pub struct ShaderCore {
    inner: Rc<RefCell<CoreState>>,
}

impl std::fmt::Debug for ShaderCore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.inner.borrow();
        f.debug_struct("ShaderCore")
            .field("active", &state.active)
            .field("running", &state.running())
            .field("config", &state.config)
            .finish_non_exhaustive()
    }
}

/// The frames of a video ([`ShaderCore::set_video`]): each may take its time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoLight {
    /// How many are drawn for a second of the replay.
    pub frames_per_second: f32,
    /// How many times the light is sampled for a second of the replay (at least once a frame).
    /// 0: once a frame, as on the screen, and averaged over as many frames.
    pub samples_per_second: f32,
}

/// How far the ray-traced passes are, which a thread builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum RtPasses {
    /// No ray-traced pack is on, or none can run here.
    #[default]
    None,
    /// Still being built.
    Coming,
    /// Built.
    Ready,
}

#[derive(Default)]
struct CoreState {
    /// The pack switched on in the settings (exclusivity already applied by the glue).
    active: Option<PackId>,
    /// The frame is single-sampled. Packs switch themselves off under MSAA, like every post
    /// phase.
    single_sampled: bool,
    frame: PackFrame,
    light: Option<LightColors>,
    config: CoreConfig,
    /// Bumped by every [`ShaderCore::set_config`] that changes the config.
    config_generation: u64,
    /// The ray-traced packs' settings ([`ShaderCore::set_ray_tracing`]); `None` = no ray tracing.
    ray_tracing: Option<RayTracingSettings>,
    /// The ray-traced passes gave up ([`ShaderCore::set_ray_tracing_failed`]).
    ray_tracing_failed: bool,
    /// How far they are ([`ShaderCore::set_rt_passes`]).
    rt_passes: RtPasses,
    /// This frame waits for them ([`ShaderCore::set_waits_for_ray_tracing`]).
    waits_for_rt: bool,
    /// What the ray-traced packs' own rain and snow are drawn with, built ahead for the
    /// [`super::weather::PackWeather`] that wants it.
    rain: Option<Box<WeatherGpu>>,
    wants_rain: bool,
    /// A resource pack's normal and specular maps ([`ShaderCore::set_materials`]).
    materials: Option<Rc<MaterialAtlases>>,
    /// The ray-traced water pass draws the water this frame ([`ShaderCore::set_rt_water`]).
    rt_water: bool,
    /// The biomes' weather around the eye and this frame's bolt ([`ShaderCore::set_rt_weather`]).
    climate: Option<ClimateMap>,
    rt_weather: RtWeather,
    /// Where the frames start over ([`ShaderCore::set_cut`]), and up to which cut `climate` is.
    cut: u32,
    climate_cut: u32,
    video: Option<VideoLight>,
    gpu: Option<CoreGpu>,
    shadow: ShadowMap,
}

/// What the ray-traced passes need of the weather beyond the [`PackFrame`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RtWeather {
    /// Where the latest live lightning bolt stands, world space (its foot).
    pub bolt: Option<glam::DVec3>,
    /// Snow in every biome (the Weather Changer's Snow): nothing gets wet.
    pub snow_everywhere: bool,
    /// Where vanilla's clouds are, for their shadows and reflections (`None`: none are drawn).
    pub clouds: Option<CloudField>,
}

impl CoreState {
    fn running(&self) -> Option<PackId> {
        self.active
            .filter(|_| self.single_sampled && self.frame.in_world)
    }

    fn lacks_rain(&self) -> bool {
        let own = self.ray_tracing.is_some_and(|settings| settings.real_rain);
        own && self.wants_rain && self.rain.is_none()
    }
}

/// The frame uniform buffer.
struct CoreGpu {
    frame_buffer: wgpu::Buffer,
    uploaded: Option<PackFrameUniform>,
}

impl ShaderCore {
    /// An idle core: no pack, nothing allocated.
    #[must_use]
    pub fn new() -> ShaderCore {
        ShaderCore::default()
    }

    /// Whether two handles share one state.
    #[must_use]
    pub fn same(&self, other: &ShaderCore) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner)
    }

    /// Glue: which pack is switched on (after exclusivity). `None` turns the core off.
    ///
    /// Any change of pack resets the core features to [`CoreConfig::OFF`]: a pack gets only the
    /// features its own glue asks for afterwards ([`Self::set_config`]), never the previous
    /// pack's shadows, bloom or tone map.
    pub fn set_active(&self, pack: Option<PackId>) {
        let mut state = self.inner.borrow_mut();
        if state.active != pack {
            state.active = pack;
            if state.config != CoreConfig::OFF || state.ray_tracing.is_some() {
                state.config = CoreConfig::OFF;
                state.ray_tracing = None;
                state.config_generation += 1;
            }
            state.rt_water = false;
            state.rain = None;
            state.climate = None;
            state.rt_weather = RtWeather::default();
        }
    }

    /// The ray-traced passes: whether their water pass draws the water this frame (set by the
    /// lighting, before the translucent terrain draws). The terrain then leaves its own water
    /// out while the eye is in the air.
    pub fn set_rt_water(&self, on: bool) {
        self.inner.borrow_mut().rt_water = on;
    }

    /// Whether the ray-traced water pass draws the water this frame ([`Self::set_rt_water`]),
    /// while a ray-traced pack runs.
    #[must_use]
    pub fn rt_water(&self) -> bool {
        let state = self.inner.borrow();
        state.rt_water && state.running().is_some() && state.ray_tracing.is_some()
    }

    /// The running pack's glue: ray tracing on (`Some`) or off. Sanitized on the way in; a change
    /// bumps [`Self::config_generation`]. Reset to `None` by any change of pack, and `None` for
    /// good once the passes gave up.
    pub fn set_ray_tracing(&self, settings: Option<RayTracingSettings>) {
        let mut state = self.inner.borrow_mut();
        let settings = settings
            .filter(|_| !state.ray_tracing_failed)
            .map(RayTracingSettings::sanitized);
        if state.ray_tracing != settings {
            state.ray_tracing = settings;
            state.config_generation += 1;
        }
    }

    /// Glue, before [`Self::set_rt_weather`]: a number that changes where this frame does not
    /// follow from the one before it (a sought replay, the first frame of a video). What the
    /// ray-traced passes keep of earlier frames starts over there.
    pub fn set_cut(&self, cut: u32) {
        self.inner.borrow_mut().cut = cut;
    }

    /// The number of this frame's stretch of frames ([`Self::set_cut`]).
    #[must_use]
    pub fn cut(&self) -> u32 {
        self.inner.borrow().cut
    }

    /// Glue: whether the frames are a video's. What one shows then does not depend on how fast the
    /// ones before it were, or on what was watched before the cut: the ray-traced scene does its
    /// work in an order that is always the same, and a frame that has to be drawn again because it
    /// was too much for one ([`TerrainRenderer::rt_complete`]) leaves nothing behind.
    ///
    /// [`TerrainRenderer::rt_complete`]: crate::terrain::TerrainRenderer::rt_complete
    pub fn set_video(&self, video: Option<VideoLight>) {
        self.inner.borrow_mut().video = video;
    }

    /// The video whose frames these are ([`Self::set_video`]).
    #[must_use]
    pub fn video(&self) -> Option<VideoLight> {
        self.inner.borrow().video
    }

    /// Glue, once per frame after [`Self::set_frame`], while a ray-traced pack runs: where the
    /// lightning and the clouds are, and `world`'s biomes around the eye, a few chunks a frame.
    /// `cloud_mask` reads the clouds' picture ([`crate::sky::CloudsPhase::mask`]), when there is a
    /// new one.
    pub fn set_rt_weather(
        &self,
        world: Option<&mc_world::World>,
        weather: RtWeather,
        cloud_mask: impl FnOnce() -> Vec<u32>,
    ) {
        let state = &mut *self.inner.borrow_mut();
        state.rt_weather = weather;
        let map = state.climate.get_or_insert_default();
        if std::mem::replace(&mut state.climate_cut, state.cut) != state.cut {
            map.start_over();
        }
        if let Some(clouds) = weather.clouds {
            map.set_clouds(clouds.picture, cloud_mask);
        }
        if let Some(world) = world {
            let frame = &state.frame;
            let radius = (frame.render_distance / 16.0).ceil() as i32 + 1;
            map.update(
                world,
                frame.eye.x,
                frame.eye.z,
                radius,
                climate::CHUNKS_PER_FRAME,
            );
        }
    }

    /// This frame's [`RtWeather`].
    #[must_use]
    pub fn rt_weather(&self) -> RtWeather {
        self.inner.borrow().rt_weather
    }

    /// Run `f` with the map of the biomes' weather (the ray-traced passes upload it).
    pub(crate) fn with_climate<R>(&self, f: impl FnOnce(&mut ClimateMap) -> R) -> R {
        f(self.inner.borrow_mut().climate.get_or_insert_default())
    }

    /// Glue: the resource pack's material atlases for the Ray Traced pack (`None`: the pack stack
    /// has none, or the pack is off). Kept across pack switches; the glue drops them itself.
    pub fn set_materials(&self, materials: Option<Rc<MaterialAtlases>>) {
        self.inner.borrow_mut().materials = materials;
    }

    /// The material atlases the glue handed over, if any.
    #[must_use]
    pub fn materials(&self) -> Option<Rc<MaterialAtlases>> {
        self.inner.borrow().materials.clone()
    }

    /// The ray-traced passes gave up: the graphics driver would not take them, or did not answer in
    /// time. From here on the pack does what it does on a card without ray tracing.
    pub fn set_ray_tracing_failed(&self) {
        self.inner.borrow_mut().ray_tracing_failed = true;
        self.set_ray_tracing(None);
    }

    /// Whether the ray-traced passes gave up since the game started, for the pack's menu entry.
    #[must_use]
    pub fn ray_tracing_failed(&self) -> bool {
        self.inner.borrow().ray_tracing_failed
    }

    /// How far the ray-traced passes are. Until they are built, everything goes on as on a device
    /// without ray tracing.
    pub(crate) fn set_rt_passes(&self, passes: RtPasses) {
        self.inner.borrow_mut().rt_passes = passes;
    }

    /// Whether a ray-traced pack is on whose passes, or its own rain, are still being built.
    #[must_use]
    pub fn ray_tracing_is_coming(&self) -> bool {
        let state = self.inner.borrow();
        match state.rt_passes {
            RtPasses::None => false,
            RtPasses::Coming => true,
            RtPasses::Ready => state.lacks_rain(),
        }
    }

    /// Whether the graphics driver builds the ray-traced passes, or starts on them in this frame: a
    /// ray-traced pack is switched on, `gpu` can ray trace, and they, or the pack's own rain, are
    /// not there yet.
    #[must_use]
    pub fn builds_ray_tracing(&self, gpu: &Gpu) -> bool {
        let state = self.inner.borrow();
        let on = state.ray_tracing.is_some();
        let missing = state.rt_passes != RtPasses::Ready || state.lacks_rain();
        on && missing && gpu.supports_ray_tracing() && gpu.sample_count() <= 1
    }

    /// Whether what the ray-traced pack draws its own rain and snow with is still to be built.
    pub(super) fn lacks_rain(&self) -> bool {
        self.inner.borrow().lacks_rain()
    }

    /// Keeps what has been built for that until [`Self::take_rain`], if it is still needed.
    pub(super) fn keep_rain(&self, built: Box<WeatherGpu>) {
        let mut state = self.inner.borrow_mut();
        if state.lacks_rain() {
            state.rain = Some(built);
        }
    }

    pub(super) fn take_rain(&self) -> Option<Box<WeatherGpu>> {
        self.inner.borrow_mut().rain.take()
    }

    /// The weather: whether it has nothing to draw a pack's rain and snow with.
    pub(super) fn set_wants_rain(&self, wants: bool) {
        self.inner.borrow_mut().wants_rain = wants;
    }

    /// Glue, once per frame before [`Self::set_frame`]: this frame may not go without the ray
    /// tracing because its passes are still being built. It waits for them instead.
    pub fn set_waits_for_ray_tracing(&self, waits: bool) {
        self.inner.borrow_mut().waits_for_rt = waits;
    }

    pub(crate) fn waits_for_ray_tracing(&self) -> bool {
        self.inner.borrow().waits_for_rt
    }

    /// The ray-tracing settings in effect (`None` while no ray-traced pack is switched on).
    #[must_use]
    pub fn ray_tracing(&self) -> Option<RayTracingSettings> {
        self.inner.borrow().ray_tracing
    }

    /// The ray-tracing settings while a ray-traced pack renders this frame, with its passes.
    #[must_use]
    pub fn running_ray_tracing(&self) -> Option<RayTracingSettings> {
        let state = self.inner.borrow();
        let ready = state.rt_passes == RtPasses::Ready || state.waits_for_rt;
        state.running().and(state.ray_tracing).filter(|_| ready)
    }

    /// The same with passes that may still be being built: the scene they need is built meanwhile.
    pub(crate) fn coming_ray_tracing(&self) -> Option<RayTracingSettings> {
        let state = self.inner.borrow();
        state.running().and(state.ray_tracing)
    }

    /// What the mesher must write for the switched-on pack: [`CoreConfig::mesh`], plus the light
    /// and gloss tags while ray tracing is on.
    #[must_use]
    pub fn mesh(&self) -> PackMesh {
        let state = self.inner.borrow();
        let mut mesh = state.config.mesh();
        if state.ray_tracing.is_some() && mesh.flags {
            mesh.rt = true;
        }
        mesh
    }

    /// The pack switched on in the settings, running or not.
    #[must_use]
    pub fn active(&self) -> Option<PackId> {
        self.inner.borrow().active
    }

    /// The pack that renders this frame: switched on, a world on screen, no MSAA. Pack phases
    /// gate `enabled()` on this.
    #[must_use]
    pub fn running(&self) -> Option<PackId> {
        self.inner.borrow().running()
    }

    /// Whether `pack` renders this frame.
    #[must_use]
    pub fn is_running(&self, pack: PackId) -> bool {
        self.running() == Some(pack)
    }

    /// Whether any pack renders this frame.
    #[must_use]
    pub fn any_running(&self) -> bool {
        self.running().is_some()
    }

    /// Glue, once per frame: this frame's inputs. Uploads the frame uniform while a pack runs
    /// (built on first use) and computes the light colours from the running config.
    pub fn set_frame(&self, gpu: &Gpu, frame: PackFrame) {
        let mut state = self.inner.borrow_mut();
        state.single_sampled = gpu.sample_count() <= 1;
        state.frame = frame;
        if state.running().is_none() {
            state.light = None;
            drop(state);
            self.release_unused();
            return;
        }
        let light = match state.config.lighting {
            Some(lighting) => LightColors::compute(&frame, lighting.warmth, lighting.night_blue),
            None => LightColors::compute(&frame, 1.0, 1.0),
        };
        state.light = Some(light);
        let uniform = frame.uniform(&light);
        let core_gpu = state.gpu.get_or_insert_with(|| CoreGpu {
            frame_buffer: gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("shaderpack frame"),
                size: std::mem::size_of::<PackFrameUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            uploaded: None,
        });
        if core_gpu.uploaded != Some(uniform) {
            gpu.write_buffer_staged(&core_gpu.frame_buffer, 0, bytemuck::bytes_of(&uniform));
            core_gpu.uploaded = Some(uniform);
        }
        let shadows = state.config.shadows;
        let tilt = state.config.sun_tilt;
        let frame = state.frame;
        state.shadow.update(gpu, shadows, tilt, &frame);
    }

    /// This frame's inputs (a copy).
    #[must_use]
    pub fn frame(&self) -> PackFrame {
        self.inner.borrow().frame
    }

    /// This frame's direct and ambient light colours, while a pack runs.
    #[must_use]
    pub fn light_colors(&self) -> Option<LightColors> {
        self.inner.borrow().light
    }

    /// The frame uniform buffer (WGSL `PackFrame`, [`super::COMMON_WGSL`]), once a pack has run.
    /// Bind it as `var<uniform>`; it is rewritten each frame, never reallocated while a pack
    /// stays on.
    #[must_use]
    pub fn frame_buffer(&self) -> Option<wgpu::Buffer> {
        self.inner
            .borrow()
            .gpu
            .as_ref()
            .map(|g| g.frame_buffer.clone())
    }

    /// What [`Self::frame_buffer`] holds.
    #[must_use]
    pub(crate) fn frame_uniform(&self) -> Option<PackFrameUniform> {
        self.inner.borrow().gpu.as_ref().and_then(|g| g.uploaded)
    }

    /// The running pack's glue: its core features. Sanitized on the way in; a changed config
    /// bumps [`Self::config_generation`].
    pub fn set_config(&self, config: CoreConfig) {
        let config = config.sanitized();
        let mut state = self.inner.borrow_mut();
        if state.config != config {
            state.config = config;
            state.config_generation += 1;
        }
    }

    /// The core features in effect (all off while no pack is switched on).
    #[must_use]
    pub fn config(&self) -> CoreConfig {
        self.inner.borrow().config
    }

    /// The core features in effect this frame: [`Self::config`] while a pack runs, else
    /// [`CoreConfig::OFF`].
    #[must_use]
    pub fn running_config(&self) -> CoreConfig {
        let state = self.inner.borrow();
        if state.running().is_some() {
            state.config
        } else {
            CoreConfig::OFF
        }
    }

    /// Bumped whenever the config changes.
    #[must_use]
    pub fn config_generation(&self) -> u64 {
        self.inner.borrow().config_generation
    }

    /// The shadow map and its matrices while shadows run (for a pack that wants "in shadow",
    /// e.g. caustics). `None` while shadows are off.
    #[must_use]
    pub fn shadow(&self) -> Option<ShadowView> {
        let state = self.inner.borrow();
        if state.running().is_none() || state.config.shadows.is_none() {
            return None;
        }
        state.shadow.view()
    }

    /// `(whole copies, rectangle restores)` made into the entity casters' combined shadow map so
    /// far (tests: the whole copy happens only after the terrain map changed).
    #[must_use]
    pub fn entity_shadow_stats(&self) -> (u64, u64) {
        self.inner.borrow().shadow.entity_stats()
    }

    /// Run `f` with the shadow map state (the terrain variant renders and samples it).
    pub(crate) fn with_shadow<R>(&self, f: impl FnOnce(&mut ShadowMap) -> R) -> R {
        f(&mut self.inner.borrow_mut().shadow)
    }

    /// Drop every GPU resource no running feature needs. Called by [`Self::set_frame`] when no
    /// pack runs; harmless to call any time.
    pub fn release_unused(&self) {
        let mut state = self.inner.borrow_mut();
        if state.running().is_none() {
            state.gpu = None;
            state.shadow.release();
        } else if state.config.shadows.is_none() {
            state.shadow.release();
        }
    }

    /// Whether the core holds any GPU resource (tests: off must hold none).
    #[must_use]
    pub fn allocated(&self) -> bool {
        let state = self.inner.borrow();
        state.gpu.is_some() || state.shadow.allocated()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shaderpack::config::{ShadowSettings, TonemapSettings};

    #[test]
    fn a_pack_runs_only_switched_on_in_a_world_without_msaa() {
        let core = ShaderCore::new();
        assert_eq!(core.running(), None);
        core.set_active(Some(PackId::Classic));
        // No frame yet: not in a world.
        assert_eq!(core.running(), None);
        {
            let mut state = core.inner.borrow_mut();
            state.single_sampled = true;
            state.frame.in_world = true;
        }
        assert_eq!(core.running(), Some(PackId::Classic));
        assert!(core.is_running(PackId::Classic));
        assert!(!core.is_running(PackId::Dreamy));
        core.inner.borrow_mut().single_sampled = false;
        assert_eq!(core.running(), None, "MSAA switches packs off");
    }

    #[test]
    fn switching_packs_never_carries_the_previous_packs_features() {
        let core = ShaderCore::new();
        core.set_active(Some(PackId::Classic));
        core.set_config(CoreConfig {
            shadows: Some(ShadowSettings::default()),
            tonemap: Some(TonemapSettings::default()),
            ..CoreConfig::OFF
        });
        let generation = core.config_generation();
        // Classic -> Underwater: nothing of Classic's survives until Underwater asks.
        core.set_active(Some(PackId::Underwater));
        assert_eq!(core.config(), CoreConfig::OFF);
        assert!(core.config_generation() > generation);
        // Re-selecting the same pack keeps what it set.
        core.set_config(CoreConfig {
            tonemap: Some(TonemapSettings::default()),
            ..CoreConfig::OFF
        });
        core.set_active(Some(PackId::Underwater));
        assert!(core.config().tonemap.is_some());
    }

    #[test]
    fn switching_every_pack_off_clears_the_config() {
        let core = ShaderCore::new();
        core.set_active(Some(PackId::Dreamy));
        core.set_config(CoreConfig {
            tonemap: Some(TonemapSettings::default()),
            shadows: Some(ShadowSettings::default()),
            ..CoreConfig::OFF
        });
        let generation = core.config_generation();
        assert!(core.config().tonemap.is_some());
        core.set_active(None);
        assert_eq!(core.config(), CoreConfig::OFF);
        assert!(core.config_generation() > generation);
        assert!(!core.allocated());
    }

    #[test]
    fn ray_tracing_tags_the_mesh_and_ends_with_its_pack() {
        use crate::shaderpack::config::{LightingSettings, RayTracingSettings};
        let core = ShaderCore::new();
        core.set_active(Some(PackId::RayTraced));
        core.set_config(CoreConfig {
            lighting: Some(LightingSettings::default()),
            ..CoreConfig::OFF
        });
        assert!(!core.mesh().rt);
        core.set_ray_tracing(Some(RayTracingSettings::default()));
        assert!(core.mesh().rt && core.mesh().flags);
        core.set_active(Some(PackId::Classic));
        assert_eq!(core.ray_tracing(), None);
        assert!(core.mesh().is_vanilla());
    }

    #[test]
    fn ray_tracing_runs_once_its_passes_are_built_or_waited_for() {
        use crate::shaderpack::config::RayTracingSettings;
        let core = ShaderCore::new();
        core.set_active(Some(PackId::RayTraced));
        core.set_ray_tracing(Some(RayTracingSettings::default()));
        assert_eq!(core.coming_ray_tracing(), None, "no world on screen");
        {
            let mut state = core.inner.borrow_mut();
            state.single_sampled = true;
            state.frame.in_world = true;
        }
        core.set_rt_passes(RtPasses::Coming);
        assert!(core.coming_ray_tracing().is_some() && core.ray_tracing_is_coming());
        assert_eq!(core.running_ray_tracing(), None, "still being built");
        core.set_waits_for_ray_tracing(true);
        assert!(core.running_ray_tracing().is_some(), "this frame waits");
        core.set_waits_for_ray_tracing(false);
        core.set_rt_passes(RtPasses::Ready);
        assert_eq!(core.running_ray_tracing(), core.coming_ray_tracing());
        assert!(core.running_ray_tracing().is_some() && !core.ray_tracing_is_coming());

        // The pack's own rain is built after them. What waits for everything waits for it.
        core.set_wants_rain(true);
        assert!(core.running_ray_tracing().is_some() && core.ray_tracing_is_coming());
        core.set_ray_tracing(Some(RayTracingSettings {
            real_rain: false,
            ..RayTracingSettings::default()
        }));
        assert!(core.running_ray_tracing().is_some() && !core.ray_tracing_is_coming());
    }

    #[test]
    fn ray_tracing_that_gave_up_stays_off() {
        use crate::shaderpack::config::{LightingSettings, RayTracingSettings};
        let core = ShaderCore::new();
        core.set_active(Some(PackId::RayTraced));
        core.set_config(CoreConfig {
            lighting: Some(LightingSettings::default()),
            ..CoreConfig::OFF
        });
        core.set_ray_tracing(Some(RayTracingSettings::default()));
        assert!(!core.ray_tracing_failed() && core.mesh().rt);
        core.set_ray_tracing_failed();
        assert!(core.ray_tracing_failed());
        assert_eq!(core.ray_tracing(), None);
        assert!(
            !core.mesh().rt && core.mesh().flags,
            "the pack itself is on"
        );
        // The glue sets the settings again with every change of a setting, and after a switch.
        core.set_ray_tracing(Some(RayTracingSettings::default()));
        assert_eq!(core.ray_tracing(), None);
        core.set_active(None);
        core.set_active(Some(PackId::RayTraced));
        core.set_ray_tracing(Some(RayTracingSettings::default()));
        assert_eq!(core.ray_tracing(), None);
        assert!(core.ray_tracing_failed());
    }
}
