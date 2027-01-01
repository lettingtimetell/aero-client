//! The shader packs' client half: pack exclusivity, the per-frame
//! inputs ([`PackFrame`]), the Classic pack's settings, and the shared core's phases.
//!
//! * **Exclusivity.** The packs (`shaders_classic`, `shaders_dreamy`, `shaders_underwater`,
//!   `shaders_raytraced`) are ordinary mods; turning one on turns the others off here, whatever
//!   turned it on (the menu, a profile load, a hand-edited settings file). When several are on at
//!   once with none newly switched on (a settings file), the first in `PackId::ALL` order stays on.
//! * **The core** ([`ShaderCore`], `mc_render::shaderpack`) is created with the client and shared
//!   with every pack phase. Each frame while a pack is switched on this file fills a
//!   [`PackFrame`] from the session and hands it over; the Dreamy and Underwater packs drive
//!   their own phases from their markers below, after that.
//! * **Classic** is the core features alone (shadows, sun shading, water, waving plants, bloom,
//!   tone map) plus the light rays, configured from the `shaders_classic` options.
//! * **The mesher.** Sun shading and the material flags (waving, water) need a different mesh;
//!   [`Client::shader_pack_mesh_settings`] folds the running pack's needs into the mesher settings
//!   beside Tall Grass, so a change re-meshes the world once through the existing path.
//!
//! Cost with every pack off: one `u64` compare per frame (the settings generation) and one
//! `Option` test. Nothing is allocated on the GPU, no phase records, the mesher is vanilla.

use mc_mods::mods::shaders_classic::SHADOW_RESOLUTIONS;
use mc_mods::mods::shaders_raytraced as rt_desc;
use mc_render::entity::EntityPhase;
use mc_render::shaderpack::{
    day_amount, order, BloomSettings, CoreConfig, EyeMedium, FinalPhase, FrameInputs,
    LightingSettings, PackFrame, PackId, PackMesh, RayTracingSettings, RaysPhase, RtMode, RtPhase,
    RtWeather, ShaderCore, ShadowPhase, ShadowSettings, SkyGlowPhase, ToneCurve, TonemapSettings,
    WaterSettings, WavingSettings,
};
use mc_render::sky::fog::{CameraMedium, FogInputs, FogState};
use mc_render::sky::{Dimension, Environment, FogLightSmoothing};
use mc_render::terrain::{MeshSettings, TerrainRenderer};
use mc_render::{Camera, Gpu, PhaseList, RayTracing};
use std::cell::RefCell;
use std::rc::Rc;

use super::super::{Client, Shared, Ui};
use super::rt_loss::{Busy, RtLoss};
use super::rt_materials::MaterialMaps;

/// The Classic pack's mod id.
const CLASSIC: &str = "shaders_classic";

/// How many packs there are (`PackId::ALL`).
const PACKS: usize = PackId::ALL.len();

/// What the client last applied for the shader packs.
#[derive(Default)]
pub(crate) struct ShaderPacksState {
    /// The settings generation last read. 0 = never (the store's generation starts at 1).
    seen: u64,
    /// Which packs were switched on at the last sync, in `PackId::ALL` order.
    was_on: [bool; PACKS],
    /// The device has ray queries (read at install): the ray traced pack traces only then.
    rt_supported: bool,
    /// Whether the device ray traces, and if not, why. `None` until the ray traced pack or the
    /// mod menu asks ([`ShaderPacksState::ray_tracing`]); it never changes while the game runs.
    ray_tracing: Option<RayTracing>,
    /// The log said why the ray traced pack does not trace.
    rt_explained: bool,
    /// Ray Traced's `preset` choice last seen, to tell a preset pick from a setting change.
    rt_preset_seen: Option<usize>,
    /// The pack switched on after exclusivity.
    active: Option<PackId>,
    /// The shared core, cloned into every pack phase.
    core: ShaderCore,
    /// The core's final pass (bloom, tone map), kept to free its targets when packs stop.
    final_phase: Option<Shared<FinalPhase>>,
    /// Classic's and Ray Traced's light rays (composited at `order::WORLD`).
    rays: Option<Shared<RaysPhase>>,
    /// Classic's sun glow over the sky (`order::WORLD`).
    classic_glow: Option<Shared<SkyGlowPhase>>,
    /// Whether a pack rendered last frame.
    was_running: bool,
    /// The mesher mode last folded into the mesh settings.
    mesh: PackMesh,
    /// Frames counted while a pack is on.
    frame_index: u32,
    /// The last frame's [`Client::picture_cut`].
    cut_seen: u32,
    /// The Time Changer is on (read with the settings): it holds the clock the packs light by.
    time_changer_on: bool,
    /// The resource packs' normal and specular maps for the Ray Traced pack.
    materials: MaterialMaps,
    /// The Ray Traced pack and a lost graphics device, in this game and the last one.
    pub(super) loss: RtLoss,
}

impl ShaderPacksState {
    /// The shared core (the Dreamy and Underwater packs clone it into their phases at their
    /// install markers).
    pub(crate) fn core(&self) -> &ShaderCore {
        &self.core
    }

    /// How far the path the sky draws the sun and moon on leans south, degrees: the ray traced
    /// pack's own tilt while it runs, else none. Classic and Dreamy tilt their light alone.
    pub(crate) fn sky_tilt(&self) -> f32 {
        if self.core.running().is_some_and(PackId::ray_traced) {
            self.core.config().sun_tilt
        } else {
            0.0
        }
    }

    /// Whether resource packs' normal and specular maps are being read right now, which takes far
    /// more memory than they do afterwards.
    pub(super) fn loads_maps(&self) -> bool {
        !self.materials.is_done()
    }

    /// Whether this device ray traces, and if not, why.
    pub(crate) fn ray_tracing(&mut self, gpu: &Gpu) -> RayTracing {
        *self.ray_tracing.get_or_insert_with(|| gpu.ray_tracing())
    }

    /// What [`Self::ray_tracing`] last said, for the pack's menu entry (`None`: nothing asked
    /// yet); first of all, why the game itself switched the pack off.
    pub(crate) fn known_ray_tracing(&self) -> Option<RayTracing> {
        if let Some(why) = self.loss.switched_off() {
            return Some(why);
        }
        if self.core.ray_tracing_failed() {
            // The device took ray tracing and the passes gave up later: the same words fit.
            return Some(RayTracing::Refused);
        }
        self.ray_tracing
    }
}

/// The Classic options as core features.
pub(crate) fn classic_config(s: &mc_mods::ModSettings) -> CoreConfig {
    let pct = |option: &str| s.f32(CLASSIC, option) / 100.0;
    let shadows = s.bool(CLASSIC, "shadows").then(|| ShadowSettings {
        distance: s.f32(CLASSIC, "shadow_distance"),
        resolution: SHADOW_RESOLUTIONS[s
            .choice(CLASSIC, "shadow_quality")
            .min(SHADOW_RESOLUTIONS.len() - 1)],
        softness: pct("shadow_softness") * 6.0,
        strength: pct("shadow_strength"),
        cutout_casters: s.bool(CLASSIC, "plant_shadows"),
        entity_casters: s.bool(CLASSIC, "player_shadows"),
    });
    let lighting = s.bool(CLASSIC, "sun_shading").then(|| LightingSettings {
        sun_share: pct("sun_strength"),
        warmth: pct("sunset_warmth"),
        night_blue: pct("moonlight_tint"),
        shade_floor: pct("shade_brightness"),
    });
    let water = s.bool(CLASSIC, "water").then(|| WaterSettings {
        waves: pct("water_waves"),
        reflections: s.bool(CLASSIC, "water_reflections"),
        clarity: pct("water_clarity"),
        tint: [1.0, 1.0, 1.0],
    });
    let plants = s.bool(CLASSIC, "waving_plants");
    let leaves = s.bool(CLASSIC, "waving_leaves");
    let waving = (plants || leaves).then(|| WavingSettings {
        plants,
        leaves,
        strength: pct("waving_strength"),
        speed: 1.0,
    });
    let bloom = s.bool(CLASSIC, "bloom").then(|| BloomSettings {
        strength: pct("bloom_strength"),
        ..BloomSettings::default()
    });
    let curve = match s.choice(CLASSIC, "tone_curve") {
        1 => ToneCurve::Aces,
        2 => ToneCurve::Linear,
        _ => ToneCurve::Filmic,
    };
    let tonemap = Some(TonemapSettings {
        curve,
        exposure: s.f32(CLASSIC, "exposure"),
        contrast: pct("contrast"),
        saturation: pct("saturation"),
        vibrance: pct("vibrance"),
    });
    CoreConfig {
        sun_tilt: s.f32(CLASSIC, "sun_path_tilt"),
        shadows,
        lighting,
        water,
        waving,
        bloom,
        tonemap,
    }
}

/// Classic's light-ray strength, 0..1 (0 = off).
pub(crate) fn classic_rays(s: &mc_mods::ModSettings) -> f32 {
    if s.bool(CLASSIC, "light_rays") {
        s.f32(CLASSIC, "light_rays_strength") / 100.0
    } else {
        0.0
    }
}

/// A ray-traced pack's options as core features: the terrain's sun shading (it tags the mesh
/// with the material flags the ray tracing reads; its own look shows only where the scene has no
/// ray-traced pixel yet), bloom, and a light colour finish. Shadows, water and waving stay off:
/// the ray tracing does those.
pub(crate) fn raytraced_config(s: &mc_mods::ModSettings, id: &str) -> CoreConfig {
    let bloom = s.bool(id, "bloom").then(|| BloomSettings {
        strength: s.f32(id, "bloom_strength") / 100.0,
        // Low and wide: lights and their reflections get a neon halo.
        threshold: 0.5,
        radius: 0.85,
    });
    CoreConfig {
        // The sun and moon's path leans south, so they light the world from the side instead of
        // straight down at noon and midnight (the sky draws them on the same path).
        sun_tilt: s.f32(id, "sun_path_tilt"),
        shadows: None,
        lighting: Some(LightingSettings::default()),
        water: None,
        waving: None,
        bloom,
        tonemap: Some(TonemapSettings {
            curve: ToneCurve::Linear,
            exposure: 0.0,
            contrast: 1.04,
            saturation: 1.08,
            vibrance: 0.1,
        }),
    }
}

/// Ray Traced's quality settings as a preset's values.
fn rt_quality(s: &mc_mods::ModSettings) -> rt_desc::QualityPreset {
    let id = rt_desc::ID;
    rt_desc::QualityPreset {
        lighting: s.choice(id, "lighting"),
        half_resolution: s.bool(id, "half_resolution"),
        paths: s.f32(id, "paths"),
        light_samples: s.f32(id, "light_samples"),
        ambient_occlusion: s.bool(id, "ambient_occlusion"),
        ao_radius: s.f32(id, "ao_radius"),
        bounces: s.f32(id, "bounces"),
    }
}

/// Keep Ray Traced's `preset` choice and its quality settings in step: picking a preset writes
/// its values; changing one of them (or loading a file whose values match no preset) shows
/// `Custom`. Returns whether anything was written.
pub(crate) fn sync_rt_preset(s: &mut mc_mods::ModSettings, seen: Option<usize>) -> bool {
    let id = rt_desc::ID;
    let preset = s.choice(id, "preset");
    let matching = rt_desc::matching_preset(&rt_quality(s));
    let picked = seen.is_some_and(|previous| previous != preset);
    if picked && preset < rt_desc::PRESETS.len() {
        if matching == Some(preset) {
            return false;
        }
        let p = rt_desc::PRESETS[preset];
        s.set_choice(id, "lighting", p.lighting);
        s.set_bool(id, "half_resolution", p.half_resolution);
        s.set_f32(id, "paths", p.paths);
        s.set_f32(id, "light_samples", p.light_samples);
        s.set_bool(id, "ambient_occlusion", p.ambient_occlusion);
        s.set_f32(id, "ao_radius", p.ao_radius);
        s.set_f32(id, "bounces", p.bounces);
        return true;
    }
    if preset != rt_desc::PRESET_CUSTOM && matching != Some(preset) {
        return s.set_choice(id, "preset", matching.unwrap_or(rt_desc::PRESET_CUSTOM));
    }
    false
}

/// Ray Traced's options as the renderer's settings. The `lighting` choice (which the presets
/// write) picks ray-traced or path-traced lighting.
pub(crate) fn ray_tracing_settings(s: &mc_mods::ModSettings, id: &str) -> RayTracingSettings {
    let pct = |option: &str| s.f32(id, option) / 100.0;
    let path = s.choice(id, "lighting") == rt_desc::LIGHTING_PATH_TRACED;
    let mode = if path {
        RtMode::PathTraced
    } else {
        RtMode::RayTraced
    };
    let d = RayTracingSettings::default();
    RayTracingSettings {
        mode,
        half_resolution: s.bool(id, "half_resolution"),
        sun_shadows: s.bool(id, "sun_shadows"),
        sun_softness: pct("sun_softness"),
        block_lights: s.bool(id, "block_lights"),
        light_samples: s.f32(id, "light_samples").round().max(1.0) as u32,
        light_strength: pct("light_strength"),
        light_range: pct("light_range"),
        light_saturation: pct("light_saturation"),
        light_fill: pct("light_fill"),
        // Path tracing finds the occlusion with its bounces.
        ambient_occlusion: !path && s.bool(id, "ambient_occlusion"),
        ao_radius: if path {
            d.ao_radius
        } else {
            s.f32(id, "ao_radius")
        },
        reflections: s.bool(id, "reflections"),
        water_reflections: s.bool(id, "water_reflections"),
        wetness: pct("wetness"),
        rain_wetness: s.bool(id, "rain_wetness"),
        real_rain: s.bool(id, "real_rain"),
        puddles: pct("puddles"),
        emissive: pct("emissive"),
        sky_light: pct("sky_light"),
        sunlight: pct("sunlight"),
        cloud_shadows: pct("cloud_shadows"),
        lightning: pct("lightning"),
        moonlight: pct("moonlight"),
        night_brightness: pct("night_brightness"),
        exposure: s.f32(id, "exposure"),
        denoise: s.bool(id, "denoise"),
        bounces: if path {
            s.f32(id, "bounces").round().max(1.0) as u32
        } else {
            d.bounces
        },
        gi_strength: if path {
            pct("gi_strength")
        } else {
            d.gi_strength
        },
        paths: s.f32(id, "paths").round().max(1.0) as u32,
        water_clarity: pct("water_clarity"),
        water_waves: pct("water_waves"),
        caustics: s.bool(id, "caustics"),
    }
}

/// How bright the Ray Traced pack has the fog and the horizon drawn. `dim` is vanilla's brightness
/// for them: the light at the player's feet, no less than render distance / 32, so at noon every
/// window of a room shows dusk. By day this keeps them as bright as `open_sky` (the light out in the
/// open, less in rain) has them there, wherever some daylight still reaches the player; a dark cave
/// keeps its dark fog.
fn fog_through_windows(dim: f32, render_distance_chunks: u32, open_sky: f32, day: f32) -> f32 {
    let darkest = FogLightSmoothing::target(0.0, render_distance_chunks);
    let outside = FogLightSmoothing::target(open_sky, render_distance_chunks);
    if outside <= dim || outside <= darkest {
        return dim;
    }
    let daylight = (dim - darkest) / (outside - darkest);
    let t = ((daylight - 0.03) / 0.22).clamp(0.0, 1.0);
    dim + (outside - dim) * day * t * t * (3.0 - 2.0 * t)
}

/// Exclusivity: which pack stays on, given which are on now and which were on before. A pack
/// switched on since last time wins; otherwise the first one on, in `PackId::ALL` order.
pub(crate) fn exclusive_pack(on: [bool; PACKS], was_on: [bool; PACKS]) -> Option<usize> {
    (0..PACKS)
        .find(|&i| on[i] && !was_on[i])
        .or_else(|| (0..PACKS).find(|&i| on[i]))
}

/// The pack a game that starts with these settings runs.
fn starting_pack(s: &mc_mods::ModSettings) -> Option<PackId> {
    let on = PackId::ALL.map(|pack| s.enabled(pack.mod_id()));
    exclusive_pack(on, [false; PACKS]).map(|i| PackId::ALL[i])
}

impl Client {
    /// `ShellApp::wants_ray_tracing`: only a game that starts with the ray traced pack on asks the
    /// graphics card for ray tracing, which takes start-up time and memory even where nothing
    /// traces. No pack runs with MSAA, and MSAA takes a restart too, so not with that either.
    pub(crate) fn shader_packs_want_ray_tracing(&self) -> bool {
        self.settings.msaa_samples <= 1
            && starting_pack(&self.mods.settings).is_some_and(PackId::ray_traced)
    }

    /// Whether a shader pack draws this frame or may start to ([`Self::shader_packs_frame`] reads
    /// changed settings only after the entities were collected).
    pub(crate) fn a_shader_pack_may_run(&self) -> bool {
        self.tw_shaders.active.is_some()
            || self.tw_shaders.was_running
            || self.tw_shaders.seen != self.mods.settings.generation()
    }

    /// Register the core's phases (shadow map before the sky, bloom and tone
    /// map at `POST`) and attach the core to the terrain renderer. Runs from `Client::install`,
    /// so also after a resource-pack reload; the next frame re-syncs everything.
    pub(crate) fn install_shader_packs(
        &mut self,
        gpu: &Gpu,
        phases: &mut PhaseList,
        terrain: &Rc<RefCell<TerrainRenderer>>,
        entities: &Shared<EntityPhase>,
    ) {
        self.tw_shaders.rt_supported = gpu.supports_ray_tracing();
        let core = self.tw_shaders.core.clone();
        terrain.borrow_mut().set_shader_core(Some(core.clone()));
        // The ray-traced packs: scene before the shadow map, lighting after the opaque terrain,
        // water reflections after the translucent terrain. Disabled (nothing allocated) unless one
        // of them runs.
        for (rt_order, phase) in RtPhase::set(core.clone(), Rc::clone(terrain)) {
            phases.insert(rt_order, Box::new(phase));
        }
        let mut shadow = ShadowPhase::new(core.clone(), Rc::clone(terrain));
        // Entities cast into a per-frame copy of the cached terrain map (only while the running
        // pack has entity shadows on; the entity phase is not recording at this point), and say
        // where they drew, so the next frame puts the terrain map back only there.
        let entities = entities.clone();
        shadow.set_entity_casters(Box::new(move |gpu, enc, target| {
            entities.with(|phase| {
                phase
                    .record_pack_shadow_extent(gpu, enc, &target.view, &target.uniform)
                    .1
            })
        }));
        phases.insert(order::SHADOW, Box::new(shadow));
        let glow = Shared::new(SkyGlowPhase::new(core.clone(), PackId::Classic));
        phases.insert(order::WORLD, Box::new(glow.clone()));
        self.tw_shaders.classic_glow = Some(glow);
        let rays = Shared::new(RaysPhase::new(core.clone(), PackId::Classic));
        phases.insert(order::WORLD, Box::new(rays.clone()));
        self.tw_shaders.rays = Some(rays);
        let final_phase = Shared::new(FinalPhase::new(core));
        phases.insert(order::FINAL, Box::new(final_phase.clone()));
        self.tw_shaders.final_phase = Some(final_phase);
        // Register your phases here (one line each), after the core's.
        self.install_tw_dreamy(phases, &self.tw_shaders.core().clone());
        // Classic's and Dreamy's rain and snow (after Dreamy's atmosphere at
        // `order::WORLD`, so the particles are drawn over its haze).
        self.install_wx_weather(phases, &self.tw_shaders.core().clone());
        self.tw_shaders.seen = 0;
    }

    /// Exclusivity and settings (when the settings generation moved), then,
    /// while a pack is switched on, this frame's [`PackFrame`] and each pack's own frame work.
    /// With every pack off: one `u64` compare and one `Option` test.
    pub(crate) fn shader_packs_frame(&mut self, gpu: &Gpu, camera: &Camera, partial_ticks: f32) {
        let generation = self.mods.settings.generation();
        if self.tw_shaders.seen != generation {
            self.tw_shaders.seen = generation;
            self.sync_shader_packs();
            self.explain_missing_ray_tracing(gpu);
        }
        if self.tw_shaders.active.is_none() {
            if self.tw_shaders.was_running {
                self.stop_shader_packs();
            }
            if !self.tw_shaders.materials.is_idle() {
                self.sync_material_maps(gpu);
            }
            return;
        }
        // The ray-traced passes can still be being built, and the game draws the world without
        // them until then. Frames that are kept wait for them, and so does a replay's first one.
        let cut = self.picture_cut();
        let first = std::mem::replace(&mut self.tw_shaders.cut_seen, cut) != cut;
        let waits = gpu.is_headless()
            || self.export_running()
            || (first && self.replay_is_active())
            || self.config.diagnostic_simulation.is_some()
            || super::super::replay_bench::active();
        self.tw_shaders.core.set_waits_for_ray_tracing(waits);
        let frame = self.shader_pack_frame_inputs(gpu, camera, partial_ticks);
        self.tw_shaders.core.set_frame(gpu, frame);
        self.tw_shaders.frame_index = self.tw_shaders.frame_index.wrapping_add(1);
        let tracing = self.tw_shaders.core.running_ray_tracing().is_some();
        // The passes' thread starts in this frame's recording: said before it can end the game.
        let busy = if self.tw_shaders.core.builds_ray_tracing(gpu) {
            Some(Busy::Building)
        } else {
            tracing.then_some(Busy::Tracing)
        };
        self.tw_shaders.loss.set_busy(busy);
        if tracing {
            self.tw_shaders.core.set_cut(self.picture_cut());
            self.tw_shaders.core.set_video(self.export_light());
            self.sync_ray_traced_weather();
        }
        self.sync_material_maps(gpu);
        // Your per-frame call goes here (after exclusivity and the PackFrame).
        self.tw_dreamy_core_frame(gpu);
        let running = self.tw_shaders.core.any_running();
        if self.tw_shaders.was_running && !running {
            self.release_shader_pack_targets();
        }
        self.tw_shaders.was_running = running;
        self.sync_shader_pack_mesh();
    }

    /// The fog hook (`drive_atmosphere`, after the Underwater pack's): with the Ray Traced pack a
    /// player in a room by day looks out at the same day as in the street
    /// ([`fog_through_windows`]).
    pub(crate) fn tw_raytraced_fog_inputs(
        &self,
        inputs: &mut FogInputs,
        env: &Environment,
        partial_ticks: f32,
    ) {
        if self.tw_shaders.core.running_ray_tracing().is_none()
            || env.dimension != Dimension::Overworld
            || inputs.medium != CameraMedium::Air
        {
            return;
        }
        let sun_height = (env.celestial_angle(partial_ticks) * std::f32::consts::TAU).cos();
        inputs.light_smoothing = fog_through_windows(
            inputs.light_smoothing,
            inputs.render_distance_chunks,
            env.open_sky_brightness(partial_ticks),
            day_amount(sun_height),
        );
    }

    /// What the Ray Traced pack reads of the weather beyond the frame: the biomes around the eye
    /// (deserts stay dry, snowy ground stays snowy), where the lightning stands and where the
    /// clouds are.
    fn sync_ray_traced_weather(&self) {
        let bolt = self.render.as_ref().and_then(|render| {
            render.weather.with(|phase| {
                phase
                    .lightning_strikes()
                    .last()
                    .map(|strike| strike.position)
            })
        });
        let snow_everywhere = self
            .mod_shown_weather()
            .is_some_and(|shown| shown.snow_everywhere);
        // Only vanilla's clouds: the volumetric ones take their place later in the frame.
        let vanilla_clouds = self
            .render
            .as_ref()
            .filter(|_| !self.volumetric_clouds_drawing());
        let clouds = vanilla_clouds.and_then(|render| render.clouds.with(|phase| phase.field()));
        self.tw_shaders.core.set_rt_weather(
            self.session.as_ref().map(|session| &session.state().world),
            RtWeather {
                bolt,
                snow_everywhere,
                clouds,
            },
            || {
                vanilla_clouds
                    .map_or_else(Vec::new, |render| render.clouds.with(|phase| phase.mask()))
            },
        );
    }

    /// The Ray Traced pack's material maps (`rt_materials.rs`): wanted while the pack is on, the
    /// device ray traces and the block textures are in; looked for once per bake (a pack load).
    fn sync_material_maps(&mut self, gpu: &Gpu) {
        let wanted = self.tw_shaders.rt_supported
            && !self.tw_shaders.core.ray_tracing_failed()
            && self.tw_shaders.active.is_some_and(PackId::ray_traced)
            && self.assets.ready
            && self.assets.models_installed;
        let bake = wanted.then(mc_assets::model::installed_generation);
        let resources = &self.assets.resources;
        let packs = &mut self.tw_shaders;
        packs.materials.update(gpu, &packs.core, bake, || {
            let layout = mc_assets::model::installed_atlas_layout()?;
            Some((resources.sources(), layout))
        });
    }

    /// Whether a ray traced pack has all it draws the world with: its passes, every section's
    /// structure and the resource packs' material maps. True when none runs, or when it gave up.
    /// The frames of a video wait for it.
    pub(crate) fn rays_have_the_world(&self) -> bool {
        let render = self.render.as_ref();
        !self.tw_shaders.core.ray_tracing_is_coming()
            && self.tw_shaders.materials.is_done()
            && render.is_none_or(|render| render.terrain.borrow().rt_complete())
    }

    /// Exclusivity, the active pack, and Classic's config.
    fn sync_shader_packs(&mut self) {
        self.tw_shaders.time_changer_on = self.mods.settings.enabled("time_changer");
        let seen = self.tw_shaders.rt_preset_seen;
        sync_rt_preset(&mut self.mods.settings, seen);
        self.tw_shaders.rt_preset_seen = Some(self.mods.settings.choice(rt_desc::ID, "preset"));
        let on = PackId::ALL.map(|pack| self.mods.settings.enabled(pack.mod_id()));
        let keep = exclusive_pack(on, self.tw_shaders.was_on);
        for (i, pack) in PackId::ALL.into_iter().enumerate() {
            if on[i] && Some(i) != keep {
                self.mods.settings.set_enabled(pack.mod_id(), false);
            }
        }
        let mut now = [false; PACKS];
        if let Some(i) = keep {
            now[i] = true;
        }
        self.tw_shaders.was_on = now;
        let active = keep.map(|i| PackId::ALL[i]);
        self.tw_shaders.active = active;
        let ray_traced = active.is_some_and(PackId::ray_traced);
        self.tw_shaders.loss.pack_switched(ray_traced);
        self.tw_shaders.core.set_active(active);
        if active == Some(PackId::Classic) {
            let config = classic_config(&self.mods.settings);
            self.tw_shaders.core.set_config(config);
        }
        if let Some(pack) = active.filter(|pack| pack.ray_traced()) {
            let id = pack.mod_id();
            let config = raytraced_config(&self.mods.settings, id);
            self.tw_shaders.core.set_config(config);
            let settings = self
                .tw_shaders
                .rt_supported
                .then(|| ray_tracing_settings(&self.mods.settings, id));
            self.tw_shaders.core.set_ray_tracing(settings);
        }
        let (pack, rays) = match active {
            Some(PackId::RayTraced) => (
                PackId::RayTraced,
                self.mods.settings.f32(rt_desc::ID, "light_rays") / 100.0,
            ),
            Some(PackId::Classic) => (PackId::Classic, classic_rays(&self.mods.settings)),
            _ => (PackId::Classic, 0.0),
        };
        if let Some(phase) = &self.tw_shaders.rays {
            phase.with(|phase| {
                phase.set_pack(pack);
                phase.set_strength(rays);
            });
        }
        let glow = if active == Some(PackId::Classic) {
            self.mods.settings.f32(CLASSIC, "sun_glow") / 100.0
        } else {
            0.0
        };
        if let Some(phase) = &self.tw_shaders.classic_glow {
            phase.with(|phase| phase.set_strength(glow));
        }
        // The generation moved again if a pack was switched off above; take that as seen.
        self.tw_shaders.seen = self.mods.settings.generation();
    }

    /// The ray traced pack is on but the device can't trace: the log says why, once a run. The
    /// pack's menu entry says it to the player (`mc_ui`'s live warnings).
    fn explain_missing_ray_tracing(&mut self, gpu: &Gpu) {
        let packs = &mut self.tw_shaders;
        let on = packs.active.is_some_and(PackId::ray_traced);
        if !on || packs.rt_supported || packs.rt_explained || self.settings.msaa_samples > 1 {
            return;
        }
        packs.rt_explained = true;
        if let Some(why) = packs.ray_tracing(gpu).why_not() {
            tracing::warn!(
                "{}: no ray tracing, only the pack's bloom and colours: {why}",
                rt_desc::ID
            );
        }
    }

    /// This frame's [`PackFrame`].
    fn shader_pack_frame_inputs(
        &self,
        gpu: &Gpu,
        camera: &Camera,
        partial_ticks: f32,
    ) -> PackFrame {
        let in_world = self.shader_pack_world_on_screen();
        let Some(render) = &self.render else {
            return PackFrame {
                in_world: false,
                ..PackFrame::default()
            };
        };
        let (environment, inputs, fog_distance) = render
            .fog
            .with(|phase| (phase.environment, phase.inputs, phase.distance()));
        let fog = FogState::compute(&environment, inputs, partial_ticks);
        let eye_medium = match inputs.medium {
            CameraMedium::Water => EyeMedium::Water,
            CameraMedium::Lava => EyeMedium::Lava,
            CameraMedium::Air | CameraMedium::Cloud => EyeMedium::Air,
        };
        let mut frame = PackFrame::compute(&FrameInputs {
            environment: &environment,
            biome_temperature: inputs.biome_temperature,
            fog_color: fog.color,
            fog: fog.mode,
            fog_distance,
            eye_medium,
            render_distance_chunks: self.settings.render_distance_chunks.clamp(2, 32) as u32,
            camera,
            width: gpu.config.width,
            height: gpu.config.height,
            partial_ticks,
            clock_held: self.shader_pack_clock_held(),
            // The client's render clock: the wall clock in normal play
            // (as before), the replay's time when one is watched or exported.
            seconds: self.render_clock().seconds as f32,
            // The per-frame dither and grain seed: in a replay (and its
            // export) a function of the replay's time (100 µs steps, so it still changes every
            // frame), the same at any frame rate and in every run; otherwise the frame count.
            frame_index: {
                let clock = self.render_clock();
                if clock.replay {
                    (clock.seconds * 10_000.0) as u32
                } else {
                    self.tw_shaders.frame_index
                }
            },
            in_world,
            sun_tilt: self.tw_shaders.core.config().sun_tilt,
        });
        // The sky draws this pack's sun on its tilted path too (`ShaderPacksState::sky_tilt`).
        if self.tw_shaders.active.is_some_and(PackId::ray_traced) {
            frame.sun_disc = frame.sun_dir;
        }
        frame
    }

    /// Whether the world clock the packs light by is held: the Time Changer shows a fixed time,
    /// or the server stopped the daylight cycle (a negative time in its time packets). The packs'
    /// sun and moon then stand still instead of swinging with the partial tick. Two field reads.
    pub(crate) fn shader_pack_clock_held(&self) -> bool {
        self.tw_shaders.time_changer_on
            || self
                .session
                .as_ref()
                .is_some_and(|session| session.state().env.daylight_cycle_frozen())
    }

    /// Whether a world is on screen: a session whose player exists and is past the
    /// downloading-terrain screen. Menus and loading screens get no pack.
    fn shader_pack_world_on_screen(&self) -> bool {
        !matches!(self.ui, Ui::Loading)
            && self.session.as_ref().is_some_and(|session| {
                session.predictor().is_some() && !session.terrain_download_active()
            })
    }

    /// Every pack switched off: free what the core and its phases hold and go back to vanilla
    /// meshing.
    fn stop_shader_packs(&mut self) {
        self.tw_shaders.core.set_active(None);
        self.tw_shaders.core.release_unused();
        self.release_shader_pack_targets();
        self.tw_shaders.was_running = false;
        self.sync_shader_pack_mesh();
    }

    fn release_shader_pack_targets(&mut self) {
        if let Some(phase) = &self.tw_shaders.final_phase {
            phase.with(FinalPhase::release_if_idle);
        }
        if let Some(phase) = &self.tw_shaders.rays {
            phase.with(RaysPhase::release_if_idle);
        }
        if let Some(phase) = &self.tw_shaders.classic_glow {
            phase.with(SkyGlowPhase::release_if_idle);
        }
    }

    /// Fold the running pack's mesher needs into the mesh settings when they change. Packs need a
    /// pack mesh while switched on and single-sampled, in a world or not (so joining a world
    /// never re-meshes twice).
    fn sync_shader_pack_mesh(&mut self) {
        let core = &self.tw_shaders.core;
        let wanted = match core.active() {
            // With the ray-traced packs' light and gloss tags while one traces.
            Some(_) if self.settings.msaa_samples <= 1 => core.mesh(),
            _ => PackMesh::VANILLA,
        };
        if wanted != self.tw_shaders.mesh {
            self.tw_shaders.mesh = wanted;
            self.sync_mesh_settings();
        }
    }

    /// The shader packs' mesher mode, folded into `wanted` beside the
    /// other mods' mesher switches. Vanilla (`PackMesh::VANILLA`) with every pack off.
    pub(crate) fn shader_pack_mesh_settings(&self, wanted: MeshSettings) -> MeshSettings {
        MeshSettings {
            pack: self.tw_shaders.mesh,
            ..wanted
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};
    use crate::net::ToGame;
    use crate::session::{JoinSettings, Session};
    use mc_protocol::play::{s2c, S2CPlay};
    use mc_render::sky::Weather;

    #[test]
    fn by_day_the_world_outside_a_window_is_as_bright_as_in_the_open() {
        let brightness = mc_render::sky::lightmap::light_brightness_table(0.0);
        // Vanilla's brightness of the fog at this level of light, 10 chunks far.
        let vanilla = |light: u8| FogLightSmoothing::target(brightness[usize::from(light)], 10);
        for (rain_strength, thunder_strength) in [(0.0, 0.0), (0.6, 0.0), (1.0, 0.0), (1.0, 1.0)] {
            let noon = Environment {
                weather: Weather {
                    rain_strength,
                    thunder_strength,
                    ..Weather::default()
                },
                ..Environment::default()
            };
            let open_sky = noon.open_sky_brightness(0.0);
            let by_day = |light: u8| fog_through_windows(vanilla(light), 10, open_sky, 1.0);
            let taken = noon.skylight_subtracted(0.0);
            let in_the_open = vanilla(15 - taken);
            assert_eq!(by_day(15 - taken), in_the_open, "the open stays as it is");
            for room in 9..15 {
                let gap = in_the_open - by_day(room - taken);
                assert!((0.0..0.04).contains(&gap), "a room at {room}: {gap}");
            }
            assert_eq!(by_day(0), vanilla(0), "a dark cave keeps its dark fog");
            for light in 0..15 - taken {
                assert!(by_day(light) <= by_day(light + 1));
                let night = fog_through_windows(vanilla(light), 10, open_sky, 0.0);
                assert_eq!(night, vanilla(light), "nights stay as they are");
            }
        }
        let fades_in = fog_through_windows(0.0, 10, 1.0, 1.0);
        assert_eq!(fades_in, 0.0, "a world still fades in");
        assert_eq!(fog_through_windows(1.0, 32, 1.0, 1.0), 1.0);
    }

    /// A client on the real assets, or `None` (skip) without the vanilla jar. The `TempDir` is
    /// the game dir and must outlive the client.
    fn offline_client() -> Option<(Client, tempfile::TempDir)> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("SKIP: no vanilla jar in this checkout (set MC_JARS_DIR)");
            return None;
        }
        let client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        Some((client, dir))
    }

    /// The packs' held-clock rule ([`Client::shader_pack_clock_held`]): the clock the packs light
    /// by is held while the Time Changer shows a fixed time, or while the server has stopped the
    /// daylight cycle (a negative world time in its time packets, as vanilla 1.8.9's
    /// `WorldClient.setWorldTime` reads it), and runs otherwise. Driven the way the client gets
    /// there: the Time Changer through the mod settings and the settings sync a frame runs when
    /// they change, the server's cycle through time packets the session handles.
    #[test]
    fn the_packs_clock_is_held_by_the_time_changer_or_a_stopped_daylight_cycle() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let time_changer = |client: &mut Client, on: bool| {
            client.mods.settings.set_enabled("time_changer", on);
            client.sync_shader_packs();
        };
        // Neither: the Time Changer is off by default, and there is no world yet.
        time_changer(&mut client, false);
        assert!(!client.shader_pack_clock_held(), "nothing holds the clock");
        time_changer(&mut client, true);
        assert!(client.shader_pack_clock_held(), "the Time Changer holds it");
        time_changer(&mut client, false);
        assert!(
            !client.shader_pack_clock_held(),
            "the Time Changer is off again"
        );

        // A world whose server runs the daylight cycle, stops it, then runs it again.
        let (handle, to_game, _to_net) = crate::net::channel::NetHandle::new_pair();
        client.session = Some(Session::new(handle, JoinSettings::default()));
        let send = |client: &mut Client, packet: S2CPlay| {
            to_game
                .try_send(ToGame::Packet(packet))
                .expect("inbound channel");
            client.poll();
        };
        send(
            &mut client,
            S2CPlay::JoinGame(s2c::JoinGame {
                entity_id: 27,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 2,
                max_players: 20,
                level_type: "default".into(),
                reduced_debug_info: false,
            }),
        );
        let time = |world_time: i64| {
            S2CPlay::TimeUpdate(s2c::TimeUpdate {
                total_world_time: 120_000,
                world_time,
            })
        };
        send(&mut client, time(6000));
        assert!(!client.shader_pack_clock_held(), "a running server clock");
        send(&mut client, time(-6000));
        assert!(
            client.shader_pack_clock_held(),
            "a server-stopped cycle holds it"
        );
        time_changer(&mut client, true);
        assert!(client.shader_pack_clock_held(), "both hold it");
        time_changer(&mut client, false);
        assert!(client.shader_pack_clock_held(), "the server still holds it");
        send(&mut client, time(6001));
        assert!(
            !client.shader_pack_clock_held(),
            "the server runs the cycle again"
        );
    }

    /// A device that ray traces but whose passes gave up (a driver that stopped answering) gets
    /// the menu's notice for a driver that could not start it.
    #[test]
    fn passes_that_gave_up_are_told_to_the_menu() {
        let packs = ShaderPacksState {
            ray_tracing: Some(RayTracing::On),
            ..ShaderPacksState::default()
        };
        assert_eq!(packs.known_ray_tracing(), Some(RayTracing::On));
        packs.core.set_ray_tracing_failed();
        assert_eq!(packs.known_ray_tracing(), Some(RayTracing::Refused));
    }

    /// The packs that were there before the ray traced one leave the sun and moon in the sky
    /// where vanilla draws them, whatever way their light leans; the ray traced pack's sky
    /// follows its light, and only while it runs.
    #[test]
    fn only_the_ray_traced_pack_moves_the_sun_and_moon_in_the_sky() {
        let Ok(gpu) = Gpu::headless(16, 16, mc_render::GpuOptions::default()) else {
            eprintln!("SKIP: no usable graphics adapter");
            return;
        };
        let settings = mc_mods::ModSettings::new();
        let packs = ShaderPacksState::default();
        let in_world = PackFrame {
            in_world: true,
            ..PackFrame::default()
        };
        for pack in PackId::ALL {
            let tilted = CoreConfig {
                sun_tilt: 30.0,
                ..match pack {
                    PackId::RayTraced => raytraced_config(&settings, pack.mod_id()),
                    _ => classic_config(&settings),
                }
            };
            packs.core.set_active(Some(pack));
            packs.core.set_config(tilted);
            packs.core.set_frame(&gpu, in_world);
            assert!(packs.core.any_running(), "{pack:?} runs");
            let expected = if pack.ray_traced() { 30.0 } else { 0.0 };
            assert_eq!(packs.sky_tilt(), expected, "{pack:?}");
        }
        // Off the world (a menu), nothing runs and the sky is vanilla's.
        packs.core.set_active(Some(PackId::RayTraced));
        packs.core.set_frame(&gpu, PackFrame::default());
        assert_eq!(packs.sky_tilt(), 0.0);
    }

    #[test]
    fn a_newly_switched_on_pack_wins_and_load_order_breaks_ties() {
        assert_eq!(PACKS, 4);
        // Nothing on.
        assert_eq!(exclusive_pack([false; 4], [false; 4]), None);
        // Classic on, then Dreamy switched on: Dreamy wins.
        assert_eq!(
            exclusive_pack([true, true, false, false], [true, false, false, false]),
            Some(1)
        );
        // Underwater switched on while Dreamy was on.
        assert_eq!(
            exclusive_pack([false, true, true, false], [false, true, false, false]),
            Some(2)
        );
        // Ray Traced switched on while Underwater was on.
        assert_eq!(
            exclusive_pack([false, false, true, true], [false, false, true, false]),
            Some(3)
        );
        // A settings file with two on and no history: the first in order.
        assert_eq!(
            exclusive_pack([false, true, true, false], [false; 4]),
            Some(1)
        );
        // Turning the active one off leaves nothing.
        assert_eq!(
            exclusive_pack([false; 4], [true, false, false, false]),
            None
        );
    }

    /// Asking the graphics card for ray tracing costs start-up time and memory, so only a start
    /// that can use it asks: the ray traced pack is the one that runs, and MSAA is off.
    #[test]
    fn only_a_start_with_the_ray_traced_pack_on_asks_for_ray_tracing() {
        let id = PackId::RayTraced.mod_id();
        let mut settings = mc_mods::ModSettings::new();
        assert_eq!(starting_pack(&settings), None, "a new player's settings");
        settings.set_enabled("shaders_dreamy", true);
        assert_eq!(starting_pack(&settings), Some(PackId::Dreamy));
        // One pack at a time: switching another on takes its place.
        settings.set_enabled(id, true);
        assert_eq!(starting_pack(&settings), Some(PackId::RayTraced));
        // Two on in an earlier build's settings file: the first one runs, so nothing would trace.
        let (two_on, _) = mc_mods::ModSettings::from_json_str(
            r#"{"format":1,"mods":{"shaders_dreamy":{"enabled":true},"shaders_raytraced":{"enabled":true}}}"#,
        );
        assert_eq!(starting_pack(&two_on), Some(PackId::Dreamy));

        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let asks = |client: &Client| mc_render::ShellApp::wants_ray_tracing(client);
        assert!(!asks(&client), "a new player's start asks for nothing");
        client.mods.settings.set_enabled(id, true);
        assert!(asks(&client));
        client.settings.msaa_samples = 4;
        assert!(!asks(&client), "no pack runs with MSAA");
        client.settings.msaa_samples = 1;
        client.mods.settings.set_enabled(id, false);
        assert!(!asks(&client));
    }

    /// A device lost with the ray traced pack on, or a game that ended while the pack's passes were
    /// being built: the next start leaves the pack off (saved), so it doesn't ask for ray tracing,
    /// and the pack's menu entry says why until the pack is switched on again.
    #[test]
    fn after_a_lost_device_the_next_start_leaves_the_ray_traced_pack_off_and_says_so() {
        let id = PackId::RayTraced.mod_id();
        let Some((mut client, dir)) = offline_client() else {
            return;
        };
        let asks = |client: &Client| mc_render::ShellApp::wants_ray_tracing(client);
        let note = |client: &Client| client.tw_shaders.known_ray_tracing();
        let file = dir.path().join(super::super::rt_loss::RUN_FILE);
        client.mods.settings.set_enabled(id, true);
        for (left, says) in [
            ("state=lost\n", RayTracing::DeviceLost),
            ("state=building\n", RayTracing::EndedWhileBuilding),
        ] {
            assert!(asks(&client));
            std::fs::write(&file, left).expect("write");
            client.ray_tracing_before_start();
            assert!(!asks(&client));
            let saved = super::super::ModRuntime::load(dir.path()).settings;
            assert!(!saved.enabled(id), "off in the settings file");

            // What the device says comes second, and frames with the pack off change nothing.
            client.tw_shaders.ray_tracing = Some(RayTracing::AfterRestart);
            client.sync_shader_packs();
            assert_eq!(note(&client), Some(says));

            client.mods.settings.set_enabled(id, true);
            client.sync_shader_packs();
            assert_eq!(note(&client), Some(RayTracing::AfterRestart));
            assert!(asks(&client), "the next start tries again");
            assert!(!file.exists());
        }
    }

    /// The window is closed, or the game ends with an error report, while the passes are still being
    /// built: no start after it switches the pack off.
    #[test]
    fn a_game_that_shuts_down_while_the_passes_are_built_blames_no_driver() {
        let Some((mut client, dir)) = offline_client() else {
            return;
        };
        client.ray_tracing_before_start();
        client.tw_shaders.loss.set_busy(Some(Busy::Building));
        let file = dir.path().join(super::super::rt_loss::RUN_FILE);
        let says = std::fs::read_to_string(&file).ok();
        assert_eq!(says.as_deref(), Some("state=building\n"));
        client.shutdown();
        assert!(!file.exists());
    }

    /// The client's own way to a noted loss, on a graphics card that ray traces: one mark stands on
    /// the title screen from before the frame that starts to build the passes until they are there,
    /// another while the pack ray traces a world, and the driver's report (made by hand here) is on
    /// disk before the frame loop hears of it.
    #[test]
    fn a_device_lost_with_the_ray_traced_pack_on_is_noted_at_once() {
        let Some((mut client, dir)) = offline_client() else {
            return;
        };
        let mut gpu = match Gpu::headless_ray_tracing(64, 64, mc_render::GpuOptions::default()) {
            Ok(gpu) if gpu.supports_ray_tracing() => gpu,
            _ => {
                eprintln!("SKIP: no graphics card here ray traces");
                return;
            }
        };
        let file = dir.path().join(super::super::rt_loss::RUN_FILE);
        let says = || std::fs::read_to_string(&file).ok();
        let building = Some("state=building\n".to_owned());
        let running = Some("state=running\n".to_owned());
        let lost = Some("state=lost\n".to_owned());
        client
            .mods
            .settings
            .set_enabled(PackId::RayTraced.mod_id(), true);
        client.ray_tracing_before_start();
        let mut phases = PhaseList::new();
        mc_render::ShellApp::init(&mut client, &gpu, &mut phases);
        let camera = Camera::default();
        client.shader_packs_frame(&gpu, &camera, 1.0);
        assert_eq!(says(), building, "the title screen, before its first frame");
        // Without a window the frame itself waits for the passes.
        let frame = gpu.acquire().expect("a frame");
        phases.render(&gpu, frame.view(), &camera, 1.0);
        frame.present(&gpu.queue);
        assert_eq!(says(), building);
        client.shader_packs_frame(&gpu, &camera, 1.0);
        assert_eq!(says(), None, "the title screen, with the passes there");

        let (handle, to_game, _to_net) = crate::net::channel::NetHandle::new_pair();
        client.session = Some(Session::new(handle, JoinSettings::default()));
        for packet in [
            S2CPlay::JoinGame(s2c::JoinGame {
                entity_id: 1,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 2,
                max_players: 20,
                level_type: "default".into(),
                reduced_debug_info: false,
            }),
            // Ends the terrain download screen.
            S2CPlay::PlayerPositionLook(s2c::PlayerPositionLook {
                x: 0.5,
                y: 64.0,
                z: 0.5,
                yaw: 0.0,
                pitch: 0.0,
                flags: 0,
            }),
        ] {
            to_game.try_send(ToGame::Packet(packet)).expect("channel");
            client.poll();
        }
        client.shader_packs_frame(&gpu, &camera, 1.0);
        assert_eq!(says(), running);
        let session = client.session.take();
        client.shader_packs_frame(&gpu, &camera, 1.0);
        assert_eq!(says(), None, "the world was left");
        client.session = session;
        client.shader_packs_frame(&gpu, &camera, 1.0);
        assert_eq!(says(), running);

        let device = std::sync::Arc::clone(gpu.device_health());
        std::thread::spawn(move || {
            device.mark_lost(wgpu::DeviceLostReason::Unknown, "Device is lost");
        })
        .join()
        .expect("the loss is noted without a panic");
        assert_eq!(says(), lost);
        // What the client still does on its way out changes nothing.
        client.ray_tracing_device_lost();
        client.session = None;
        client.shader_packs_frame(&gpu, &camera, 1.0);
        client.ray_tracing_ended_normally();
        assert_eq!(says(), lost);
    }

    #[test]
    fn the_ray_traced_defaults_are_the_night_look() {
        let id = rt_desc::ID;
        let mut settings = mc_mods::ModSettings::new();
        let rt = ray_tracing_settings(&settings, id);
        assert_eq!(
            rt,
            rt.sanitized(),
            "the defaults sit inside the renderer's ranges"
        );
        assert_eq!(rt.mode, RtMode::RayTraced, "Balanced ray traces");
        assert!(rt.block_lights && rt.sun_shadows && rt.ambient_occlusion);
        assert!(rt.light_saturation > 1.0, "neon colours by default");
        assert!(
            rt.wetness > 0.0 && rt.puddles > 0.0,
            "wet streets by default"
        );
        assert!(
            rt.real_rain && rt.rain_wetness,
            "its own rain, and it wets the ground"
        );
        assert_eq!(
            (rt.sunlight, rt.cloud_shadows, rt.lightning),
            (1.0, 0.4, 1.0)
        );
        settings.set_f32(id, "sunlight", 150.0);
        settings.set_f32(id, "lightning", 0.0);
        settings.set_bool(id, "real_rain", false);
        let changed = ray_tracing_settings(&settings, id);
        assert_eq!((changed.sunlight, changed.lightning), (1.5, 0.0));
        assert!(!changed.real_rain);
        // The Path traced preset switches the same pack to path tracing.
        let seen = Some(settings.choice(id, "preset"));
        settings.set_choice(id, "preset", 4);
        assert!(sync_rt_preset(&mut settings, seen));
        let pt = ray_tracing_settings(&settings, id);
        assert_eq!(pt, pt.sanitized());
        assert_eq!(pt.mode, RtMode::PathTraced);
        assert!(!pt.ambient_occlusion && pt.bounces == 3 && pt.paths == 2);
        let config = raytraced_config(&settings, id).sanitized();
        assert!(config.shadows.is_none() && config.water.is_none() && config.waving.is_none());
        assert!(
            config.mesh().flags,
            "the ray tracing reads the material flags"
        );
        assert!(config.uses_final_pass());
    }

    #[test]
    fn picking_a_ray_traced_preset_writes_it_and_touching_a_value_makes_it_custom() {
        let id = rt_desc::ID;
        let mut s = mc_mods::ModSettings::new();
        // A fresh install: Balanced and its values agree; nothing is written.
        assert!(!sync_rt_preset(&mut s, None));
        assert_eq!(s.choice(id, "preset"), rt_desc::DEFAULT_PRESET);
        // Every preset writes its own values and is stable once written.
        for preset in 0..rt_desc::PRESETS.len() {
            let seen = Some(s.choice(id, "preset"));
            s.set_choice(id, "preset", preset);
            sync_rt_preset(&mut s, seen);
            assert_eq!(rt_quality(&s), rt_desc::PRESETS[preset]);
            let seen = Some(s.choice(id, "preset"));
            assert!(!sync_rt_preset(&mut s, seen), "stable once written");
        }
        // Touching a quality setting shows Custom, and Custom keeps the player's values.
        let seen = Some(s.choice(id, "preset"));
        s.set_f32(id, "bounces", 4.0);
        assert!(sync_rt_preset(&mut s, seen));
        assert_eq!(s.choice(id, "preset"), rt_desc::PRESET_CUSTOM);
        assert_eq!(ray_tracing_settings(&s, id).bounces, 4);
        let seen = Some(s.choice(id, "preset"));
        assert!(!sync_rt_preset(&mut s, seen));
        // Picking Performance from Custom traces at half resolution again.
        s.set_choice(id, "preset", 0);
        assert!(sync_rt_preset(&mut s, seen));
        let perf = ray_tracing_settings(&s, id);
        assert!(perf.half_resolution && perf.mode == RtMode::RayTraced);
    }

    #[test]
    fn the_classic_defaults_are_the_pvp_tuning() {
        let settings = mc_mods::ModSettings::new();
        assert!(!settings.enabled(CLASSIC), "off by default");
        let config = classic_config(&settings).sanitized();
        let shadows = config.shadows.expect("shadows on");
        assert_eq!(shadows.resolution, 2048);
        assert_eq!(shadows.distance, 96.0);
        let lighting = config.lighting.expect("sun shading on");
        // 40% linear is about 66% of the sunlit brightness on screen: shaded terrain stays easy
        // to read (players are never darkened by shade at all).
        assert!(lighting.shade_floor >= 0.35, "shade stays readable");
        let bloom = config.bloom.expect("bloom on");
        assert!(bloom.strength <= 0.2, "bloom never blinds");
        assert!(config.water.is_some() && config.waving.is_some() && config.tonemap.is_some());
        assert!(!config.mesh().is_vanilla());
    }
}
