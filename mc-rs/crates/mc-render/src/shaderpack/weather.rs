//! Realistic rain and snow for the Classic, Dreamy and Ray Traced packs.
//!
//! While one of them runs, rain and snow are drawn here instead of vanilla's textured
//! curtain ([`crate::sky::WeatherPhase`] keeps only its lightning bolts and the world border:
//! the glue hides its precipitation with `set_precipitation_hidden`). With no pack on, nothing
//! here exists, and vanilla's weather is drawn exactly as before.
//!
//! # The frame
//!
//! * [`WetSurfacePhase`] at [`SURFACE_ORDER`] (after the cutout terrain, before entities, so only
//!   terrain changes): wet ground darkens and turns glossy, puddles gather on flat ground and
//!   ring with drops, and snow settles on top faces, all on surfaces open to the sky. Wetness and
//!   snow cover build up and fade over tens of seconds.
//! * [`PrecipitationPhase`] at [`super::order::WORLD`] (641: after the fog and the packs' own
//!   composites, before the late clouds and TAA): a rain haze that shortens visibility, a
//!   lightning flash on what is open to the sky, then the particles: thin motion-blurred rain
//!   streaks with a wind slant, splashes and water rings where drops land, and soft fluttering
//!   snowflakes. Particles are generated on the GPU (one instanced draw each, no vertex buffer),
//!   lit by the sky, the sun or moon and block light, depth-tested and softened against the
//!   scene by hand.
//!
//! Ray Traced takes only what falls from here ([`WeatherLook::ground`] is off): its own lighting
//! wets the ground, hazes the air and answers the lightning, and its water has its own rings.
//!
//! # The column map
//!
//! [`ColumnMap`] knows, for 8 x 8 chunks (128 x 128 columns) around the eye, where precipitation
//! stops in each column (vanilla's `getPrecipitationHeight`: roofs, leaves, water), whether the
//! biome rains or snows there, and the light of the air above it. Particles below their column's
//! top are not drawn, so it never rains indoors or under trees. A few chunks are read per frame
//! (the nearest missing ones first, then a slow refresh), so moving and loading never spikes,
//! and the changes reach the GPU through the frame's upload ring, never a queue write that would
//! wait for the previous frame.
//!
//! # Cost
//!
//! Pipelines and buffers are made when the pack starts running, not when rain starts, so the
//! first drop never creates a pipeline mid-game. For Ray Traced the thread that builds its passes
//! makes them as well, ahead of a world. Dry weather records nothing. In rain: two full-screen
//! passes (one depth read and a column lookup per pixel) and a few thousand instanced quads.

use std::cell::RefCell;
use std::rc::Rc;

use bytemuck::Zeroable;
use glam::DVec3;

use super::frame::{EyeMedium, PackFrame, PackId};
use super::shared::ShaderCore;
use crate::post::view_geometry;
use crate::{Camera, DepthAttachment, Gpu, PhaseOrder, RenderPhase};

/// The wet-surface pass's order: after the solid and cutout terrain (250), before entities
/// (300), so it changes terrain alone.
pub const SURFACE_ORDER: PhaseOrder = PhaseOrder(PhaseOrder::TERRAIN_CUTOUT.0 + 10);

/// Chunk slots on each side of the column map.
pub const MAP_SIDE: i32 = 8;
/// Chunk slots in the column map.
pub const MAP_SLOTS: usize = 64;
/// Columns in a chunk slot.
pub const SLOT_COLUMNS: usize = 256;

/// Column word: where precipitation stops (`0..=511`).
pub const HEIGHT_MASK: u32 = 0x1FF;
/// Column word: the column's chunk is loaded (the rest of the word means something).
pub const KNOWN: u32 = 1 << 9;
/// Column word: the biome has precipitation at all (`canRain() || getEnableSnow()`).
pub const PRECIPITATION: u32 = 1 << 10;
/// Column word: precipitation falls as snow here.
pub const COLD: u32 = 1 << 11;
/// Column word: the sky light of the air above the column, bits 12..16.
pub const SKY_SHIFT: u32 = 12;
/// Column word: the block light of the air above the column, bits 16..20.
pub const BLOCK_SHIFT: u32 = 16;
/// Column word: the column's top is water (rings instead of splashes).
pub const WATER_TOP: u32 = 1 << 20;
/// Column word: the column's top never gets wet (lava).
pub const DRY_TOP: u32 = 1 << 21;

/// The edge of the box particles repeat in, in blocks. Divides 1024, the wrap of
/// `PackFrame.eye`, so a particle keeps its world position as the eye crosses the wrap.
pub const PARTICLE_BOX: f64 = 32.0;
/// Rain speed classes, as fractions of the look's rain speed (`weather.wgsl` agrees).
const RAIN_CLASSES: [f64; 4] = [0.82, 0.94, 1.06, 1.18];
/// Snow speed classes, as fractions of the look's snow speed.
const SNOW_CLASSES: [f64; 4] = [0.75, 0.92, 1.08, 1.25];
/// Snow flutter frequencies per class, radians per second.
const FLUTTER: [f64; 4] = [0.9, 1.25, 1.65, 2.1];
/// How long a splash lives, seconds.
const SPLASH_SECONDS: f64 = 0.42;

/// Pack a column word. `height` is where precipitation stops (clamped to `0..=511`); the light
/// levels are the air's above it (`0..=15`).
#[must_use]
#[allow(clippy::fn_params_excessive_bools)]
pub fn column_word(
    height: i32,
    precipitation: bool,
    cold: bool,
    sky: u8,
    block: u8,
    water_top: bool,
    dry_top: bool,
) -> u32 {
    let mut word = (height.clamp(0, HEIGHT_MASK as i32) as u32) | KNOWN;
    if precipitation {
        word |= PRECIPITATION;
    }
    if cold {
        word |= COLD;
    }
    word |= u32::from(sky.min(15)) << SKY_SHIFT;
    word |= u32::from(block.min(15)) << BLOCK_SHIFT;
    if water_top {
        word |= WATER_TOP;
    }
    if dry_top {
        word |= DRY_TOP;
    }
    word
}

/// What falls in a column, as `weather.wgsl`'s `wx_kind` decides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fall {
    /// Nothing (a dry biome, or the column is not known yet).
    Nothing,
    /// Rain.
    Rain,
    /// Snow.
    Snow,
}

/// What falls in a column with this word. `snow_everywhere` is the Weather Changer's Snow.
#[must_use]
pub fn fall_of(word: u32, snow_everywhere: bool) -> Fall {
    if word & KNOWN == 0 {
        Fall::Nothing
    } else if snow_everywhere {
        Fall::Snow
    } else if word & PRECIPITATION == 0 {
        Fall::Nothing
    } else if word & COLD != 0 {
        Fall::Snow
    } else {
        Fall::Rain
    }
}

/// Where the column words come from: the client's world, or a test's.
pub trait ColumnSource {
    /// Fill one chunk's 256 column words (index `z * 16 + x`, chunk-local). Returns `false`
    /// (and leaves zeros, "not known") when the chunk is not loaded.
    fn fill_chunk(&self, cx: i32, cz: i32, out: &mut [u32]) -> bool;
}

impl ColumnSource for crate::sky::WorldColumns<'_> {
    fn fill_chunk(&self, cx: i32, cz: i32, out: &mut [u32]) -> bool {
        out.fill(0);
        let world = self.0;
        let Some(chunk) = world.chunk(mc_math::ChunkPos::new(cx, cz)) else {
            return false;
        };
        let biomes = chunk.biomes();
        for lz in 0..16u8 {
            for lx in 0..16u8 {
                let (x, z) = (cx * 16 + i32::from(lx), cz * 16 + i32::from(lz));
                // java: `Chunk.getPrecipitationHeight` (-1 for an empty column: rain reaches the
                // bottom of the world, as vanilla's curtain does).
                let top = chunk.precipitation_height(lx, lz).max(0);
                let raw = biomes[(usize::from(lz) << 4) | usize::from(lx)];
                let biome = if raw == 0xFF {
                    mc_data::biome(world.biome_at(mc_math::BlockPos::new(x, 0, z)))
                } else {
                    mc_data::biome(raw)
                };
                let precipitation = biome.rain || biome.snow;
                // The temperature falls with height only above y = 64, and its noise term only
                // matters in mild biomes: skip the noise where it cannot change the answer.
                let cold = precipitation
                    && if top > 64 && biome.temperature < 0.5 {
                        biome.snows_at(top, crate::terrain::tint::temperature_noise_at(x, z))
                    } else {
                        biome.snows_at(top, 0.0)
                    };
                let (sky, block) = if top >= 256 {
                    (15, 0)
                } else {
                    let section = chunk.section((top >> 4) as u8);
                    let y = (top & 15) as u8;
                    match section {
                        Some(section) => {
                            (section.sky_light(lx, y, lz), section.block_light(lx, y, lz))
                        }
                        None if chunk.can_see_sky(lx, top, lz) => (15, 0),
                        None => (0, 0),
                    }
                };
                let (water_top, dry_top) = if (1..=256).contains(&top) {
                    let below = chunk.block_at(lx, (top - 1) as u8, lz);
                    match below.props().material {
                        mc_data::Material::Water => (true, false),
                        mc_data::Material::Lava => (false, true),
                        _ => (false, false),
                    }
                } else {
                    (false, false)
                };
                out[(usize::from(lz) << 4) | usize::from(lx)] =
                    column_word(top, precipitation, cold, sky, block, water_top, dry_top);
            }
        }
        true
    }
}

/// The CPU half of the column map: 64 chunk slots around the eye, each holding one chunk's 256
/// column words. A chunk `(cx, cz)` always lives in slot `(cz & 7) * 8 + (cx & 7)`; the slot's
/// tag says which chunk it holds right now (the GPU checks it, so a stale slot reads as "not
/// known", never as another chunk's columns).
#[derive(Clone)]
pub struct ColumnMap {
    words: Vec<u32>,
    tags: [Option<(i32, i32)>; MAP_SLOTS],
    loaded: [bool; MAP_SLOTS],
    dirty: u64,
    cursor: usize,
}

impl Default for ColumnMap {
    fn default() -> Self {
        ColumnMap::new()
    }
}

impl std::fmt::Debug for ColumnMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ColumnMap")
            .field("filled", &self.tags.iter().filter(|t| t.is_some()).count())
            .field("dirty", &self.dirty.count_ones())
            .finish_non_exhaustive()
    }
}

/// How many chunks [`ColumnMap::update`] may read in one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MapBudget {
    /// Chunks newly in the window (or never filled), nearest first.
    pub fill: usize,
    /// Chunks already held, read again in turn (blocks placed or broken, chunks arriving).
    pub refresh: usize,
}

impl MapBudget {
    /// A frame's budget: up to four new chunks, and one held chunk refreshed.
    pub const FRAME: MapBudget = MapBudget {
        fill: 4,
        refresh: 1,
    };
}

impl ColumnMap {
    /// An empty map: every column "not known".
    #[must_use]
    pub fn new() -> ColumnMap {
        ColumnMap {
            words: vec![0; MAP_SLOTS * SLOT_COLUMNS],
            tags: [None; MAP_SLOTS],
            loaded: [false; MAP_SLOTS],
            dirty: 0,
            cursor: 0,
        }
    }

    /// The slot chunk `(cx, cz)` lives in.
    #[must_use]
    pub fn slot_of(cx: i32, cz: i32) -> usize {
        (((cz & 7) << 3) | (cx & 7)) as usize
    }

    /// The window's first chunk on each axis for an eye at `(x, z)`: the 8 x 8 chunks that reach
    /// furthest around the eye (at least three and a half chunks on every side).
    #[must_use]
    pub fn window_origin(x: f64, z: f64) -> (i32, i32) {
        let axis = |v: f64| {
            let block = v.floor() as i64;
            let chunk = block.div_euclid(16) as i32;
            let local = block.rem_euclid(16);
            chunk - 4 + i32::from(local >= 8)
        };
        (axis(x), axis(z))
    }

    /// Read chunks for an eye at `(x, z)`: the missing ones nearest first, then held ones in
    /// turn, within `budget`. Returns how many chunks were read.
    pub fn update(
        &mut self,
        source: &dyn ColumnSource,
        x: f64,
        z: f64,
        budget: MapBudget,
    ) -> usize {
        let (ox, oz) = Self::window_origin(x, z);
        let eye_cx = (x.floor() as i64).div_euclid(16) as i32;
        let eye_cz = (z.floor() as i64).div_euclid(16) as i32;
        let mut missing = [(0_i32, 0_i32, 0_i32); MAP_SLOTS];
        let mut count = 0;
        for dz in 0..MAP_SIDE {
            for dx in 0..MAP_SIDE {
                let (cx, cz) = (ox + dx, oz + dz);
                if self.tags[Self::slot_of(cx, cz)] != Some((cx, cz)) {
                    let d = (cx - eye_cx).abs().max((cz - eye_cz).abs());
                    missing[count] = (d, cx, cz);
                    count += 1;
                }
            }
        }
        let missing = &mut missing[..count];
        missing.sort_unstable();
        let mut reads = 0;
        for &(_, cx, cz) in missing.iter().take(budget.fill) {
            self.fill(source, cx, cz);
            reads += 1;
        }
        // Refresh held chunks in turn: unloaded ones may have arrived, blocks may have changed.
        for _ in 0..budget.refresh {
            for _ in 0..MAP_SLOTS {
                let slot = self.cursor;
                self.cursor = (self.cursor + 1) % MAP_SLOTS;
                if let Some((cx, cz)) = self.tags[slot] {
                    if cx >= ox && cx < ox + MAP_SIDE && cz >= oz && cz < oz + MAP_SIDE {
                        self.fill(source, cx, cz);
                        reads += 1;
                        break;
                    }
                }
            }
        }
        reads
    }

    fn fill(&mut self, source: &dyn ColumnSource, cx: i32, cz: i32) {
        let slot = Self::slot_of(cx, cz);
        let words = &mut self.words[slot * SLOT_COLUMNS..(slot + 1) * SLOT_COLUMNS];
        let before_tag = self.tags[slot];
        let mut fresh = [0_u32; SLOT_COLUMNS];
        let loaded = source.fill_chunk(cx, cz, &mut fresh);
        if before_tag != Some((cx, cz)) || *words != fresh[..] {
            words.copy_from_slice(&fresh);
            self.dirty |= 1 << slot;
        }
        self.tags[slot] = Some((cx, cz));
        self.loaded[slot] = loaded;
    }

    /// The word for world column `(x, z)`, as the GPU reads it: 0 unless its chunk is held.
    #[must_use]
    pub fn word(&self, x: i32, z: i32) -> u32 {
        let (cx, cz) = (x >> 4, z >> 4);
        let slot = Self::slot_of(cx, cz);
        if self.tags[slot] != Some((cx, cz)) {
            return 0;
        }
        self.words[slot * SLOT_COLUMNS + (((z & 15) << 4) | (x & 15)) as usize]
    }

    /// The slots changed since the last call (a bit per slot).
    pub fn take_dirty(&mut self) -> u64 {
        std::mem::take(&mut self.dirty)
    }

    /// Mark every held slot changed (the GPU copy was lost).
    pub fn mark_all_dirty(&mut self) {
        for (slot, tag) in self.tags.iter().enumerate() {
            if tag.is_some() {
                self.dirty |= 1 << slot;
            }
        }
    }

    /// One slot's words.
    #[must_use]
    pub fn slot_words(&self, slot: usize) -> &[u32] {
        &self.words[slot * SLOT_COLUMNS..(slot + 1) * SLOT_COLUMNS]
    }

    /// The slot tags as `weather.wgsl` reads them: chunk x and z modulo 64 (the GPU's coordinates
    /// are wrapped every 1024 blocks) and a "held" bit.
    #[must_use]
    pub fn gpu_tags(&self) -> [[u32; 4]; 16] {
        let mut out = [[0; 4]; 16];
        for (slot, tag) in self.tags.iter().enumerate() {
            if let Some((cx, cz)) = tag {
                out[slot >> 2][slot & 3] = (cx & 63) as u32 | (((cz & 63) as u32) << 6) | 4096;
            }
        }
        out
    }

    /// How many columns within `radius` of `(x, z)` get rain and how many snow.
    #[must_use]
    pub fn falls_near(&self, x: f64, z: f64, radius: i32, snow_everywhere: bool) -> (u32, u32) {
        let (ex, ez) = (x.floor() as i32, z.floor() as i32);
        let (mut rain, mut snow) = (0, 0);
        for dz in -radius..=radius {
            for dx in -radius..=radius {
                match fall_of(self.word(ex + dx, ez + dz), snow_everywhere) {
                    Fall::Rain => rain += 1,
                    Fall::Snow => snow += 1,
                    Fall::Nothing => {}
                }
            }
        }
        (rain, snow)
    }
}

/// A pack's look for rain and snow.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherLook {
    /// Rain's colour multiplier (display).
    pub rain_tint: [f32; 3],
    /// A streak's opacity at its brightest.
    pub rain_opacity: f32,
    /// Drops at full rain.
    pub rain_drops: u32,
    /// How fast rain falls, blocks per second.
    pub rain_speed: f32,
    /// A far streak's width, pixels.
    pub streak_width: f32,
    /// A streak's length, blocks.
    pub streak_length: f32,
    /// Snow's colour multiplier (display).
    pub snow_tint: [f32; 3],
    /// A flake's opacity.
    pub snow_opacity: f32,
    /// Flakes at full snow.
    pub snow_flakes: u32,
    /// How fast snow falls, blocks per second.
    pub snow_speed: f32,
    /// A flake's radius, blocks.
    pub flake_size: f32,
    /// How soft a flake's edge is, 0..1.
    pub flake_softness: f32,
    /// A soft halo around flakes, 0..1.
    pub glow: f32,
    /// Splashes at full rain.
    pub splashes: u32,
    /// A splash's size, blocks.
    pub splash_size: f32,
    /// The haze colour multiplier (of vanilla's fog colour).
    pub haze_tint: [f32; 3],
    /// How strong the haze gets, 0..1.
    pub haze: f32,
    /// Blocks to about 63% of the haze.
    pub haze_reach: f32,
    /// How much darker wet ground gets, 0..1.
    pub wet_darkening: f32,
    /// How glossy wet ground gets, 0..1.
    pub gloss: f32,
    /// How many puddles, 0..1.
    pub puddles: f32,
    /// How far snow cover goes, 0..1.
    pub snow_cover: f32,
    /// The ground (wet, puddled or snowed on), the haze, the lightning flash and the rings on
    /// water are drawn here too. Off: only what falls, and where it falls depends on the time
    /// alone, so a replay shows the same rain whichever way it got there.
    pub ground: bool,
}

impl WeatherLook {
    /// Classic: natural. Clear grey streaks, white flakes, a light grey haze, darker glossy
    /// ground with puddles.
    pub const CLASSIC: WeatherLook = WeatherLook {
        rain_tint: [0.88, 0.9, 0.96],
        rain_opacity: 0.42,
        rain_drops: 8000,
        rain_speed: 13.0,
        streak_width: 1.1,
        streak_length: 0.85,
        snow_tint: [1.0, 1.0, 1.0],
        snow_opacity: 0.92,
        snow_flakes: 7500,
        snow_speed: 1.5,
        flake_size: 0.05,
        flake_softness: 0.45,
        glow: 0.0,
        splashes: 900,
        splash_size: 0.22,
        haze_tint: [0.96, 0.98, 1.02],
        haze: 0.5,
        haze_reach: 70.0,
        wet_darkening: 0.3,
        gloss: 0.6,
        puddles: 0.6,
        snow_cover: 0.95,
        ground: true,
    };

    /// Dreamy: soft and pastel. Softer, lavender-tinted streaks, glowing flakes, a pale violet
    /// haze, gentle gloss.
    pub const DREAMY: WeatherLook = WeatherLook {
        rain_tint: [0.9, 0.88, 1.04],
        rain_opacity: 0.34,
        rain_drops: 7000,
        rain_speed: 11.0,
        streak_width: 1.5,
        streak_length: 0.7,
        snow_tint: [1.0, 0.97, 1.03],
        snow_opacity: 0.95,
        snow_flakes: 7000,
        snow_speed: 1.2,
        flake_size: 0.06,
        flake_softness: 0.7,
        glow: 0.65,
        splashes: 700,
        splash_size: 0.24,
        haze_tint: [1.0, 0.97, 1.06],
        // Dreamy's own atmosphere already hazes the distance.
        haze: 0.3,
        haze_reach: 90.0,
        wet_darkening: 0.24,
        gloss: 0.75,
        puddles: 0.5,
        snow_cover: 0.9,
        ground: true,
    };

    /// Ray Traced: natural. Clear streaks and small bursts where they land, thick white snow.
    pub const RAY_TRACED: WeatherLook = WeatherLook {
        rain_tint: [0.92, 0.95, 1.0],
        rain_opacity: 0.52,
        rain_drops: 10_000,
        rain_speed: 15.0,
        streak_width: 1.25,
        streak_length: 0.9,
        snow_tint: [1.0, 1.0, 1.0],
        snow_opacity: 0.92,
        snow_flakes: 20_000,
        snow_speed: 1.5,
        flake_size: 0.046,
        flake_softness: 0.45,
        glow: 0.0,
        splashes: 1500,
        splash_size: 0.15,
        haze_tint: [1.0, 1.0, 1.0],
        haze: 0.0,
        haze_reach: 70.0,
        wet_darkening: 0.0,
        gloss: 0.0,
        puddles: 0.0,
        snow_cover: 0.0,
        ground: false,
    };

    /// The look of a pack that has one.
    #[must_use]
    pub fn of(pack: PackId) -> Option<WeatherLook> {
        match pack {
            PackId::Classic => Some(WeatherLook::CLASSIC),
            PackId::Dreamy => Some(WeatherLook::DREAMY),
            PackId::RayTraced => Some(WeatherLook::RAY_TRACED),
            PackId::Underwater => None,
        }
    }
}

/// The weather this frame, as the glue has it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherInputs {
    /// Vanilla's rain strength, 0..1 (the server's, or the Weather Changer's).
    pub rain: f32,
    /// Vanilla's thunder strength (weighted by the rain), 0..1.
    pub thunder: f32,
    /// The Weather Changer's Snow: snow in every column.
    pub snow_everywhere: bool,
    /// The render clock, seconds (continuous; the replay's time in a replay).
    pub seconds: f64,
}

impl Default for WeatherInputs {
    fn default() -> Self {
        WeatherInputs {
            rain: 0.0,
            thunder: 0.0,
            snow_everywhere: false,
            seconds: 0.0,
        }
    }
}

/// GPU mirror of the weather: WGSL `WeatherParams` in `weather.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct WeatherParams {
    /// x rain, y snow, z thunder, w lightning flash.
    pub amount: [f32; 4],
    /// x wetness, y snow cover, z puddles, w haze strength.
    pub surface: [f32; 4],
    /// xz wind, y rain speed, w snow speed.
    pub wind: [f32; 4],
    /// Rain fall offsets per speed class.
    pub rain_fall: [f32; 4],
    /// Snow fall offsets per speed class.
    pub snow_fall: [f32; 4],
    /// xy rain drift, zw snow drift.
    pub drift: [f32; 4],
    /// Snow flutter phases per class.
    pub flutter: [f32; 4],
    /// x splash clock, y seconds modulo 1024, z no rings on water and faint ones on the ground,
    /// w snow everywhere.
    pub clock: [f32; 4],
    /// rgb rain tint, a opacity.
    pub rain_color: [f32; 4],
    /// rgb snow tint, a opacity.
    pub snow_color: [f32; 4],
    /// rgb haze tint, a reach.
    pub haze: [f32; 4],
    /// x streak width, y streak length, z flake radius, w flake softness.
    pub shape: [f32; 4],
    /// x glow, y wet darkening, z gloss, w splash size.
    pub look: [f32; 4],
    /// x drops, y flakes, z splashes.
    pub counts: [u32; 4],
    /// The column map's slot tags.
    pub slots: [[u32; 4]; 16],
}

/// What the precipitation phase draws this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WeatherDraw {
    /// The wet-ground and snow-cover pass.
    pub surface: bool,
    /// The haze and lightning pass.
    pub haze: bool,
    /// Rain drops.
    pub drops: u32,
    /// Snowflakes.
    pub flakes: u32,
    /// Splashes and rings.
    pub splashes: u32,
}

impl WeatherDraw {
    fn sky(&self) -> bool {
        self.haze || self.drops > 0 || self.flakes > 0 || self.splashes > 0
    }
}

/// The weather source: `view_geometry_common.wgsl`, the packs' common WGSL, `weather.wgsl`.
#[must_use]
pub fn weather_source() -> String {
    format!(
        "{}\n{}\n{}",
        view_geometry::COMMON_WGSL,
        super::COMMON_WGSL,
        include_str!("weather.wgsl")
    )
}

/// Ease `value` toward `target` with time constant `tau` seconds.
fn ease(value: f32, target: f32, dt: f64, tau: f64) -> f32 {
    let k = 1.0 - (-dt / tau).exp();
    value + (target - value) * k as f32
}

fn wrap(v: f64, period: f64) -> f32 {
    v.rem_euclid(period) as f32
}

/// The shared weather state behind the two phases.
struct WeatherState {
    core: ShaderCore,
    map: ColumnMap,
    look: Option<WeatherLook>,
    inputs: WeatherInputs,
    /// How wet the ground is, 0..1.
    wetness: f32,
    /// How much snow lies, 0..1.
    cover: f32,
    /// The wind drift, blocks (x, z), modulo the particle box.
    drift: [f64; 2],
    last_seconds: Option<f64>,
    params: WeatherParams,
    draw: WeatherDraw,
    gpu: Option<WeatherGpu>,
    surface_passes: u64,
    sky_passes: u64,
}

/// What [`WeatherGpu`] is built from; it can go to another thread.
pub(super) struct WeatherParts {
    pub(super) device: wgpu::Device,
    camera_layout: wgpu::BindGroupLayout,
    sample_count: u32,
    format: wgpu::TextureFormat,
}

impl WeatherParts {
    pub(super) fn of(gpu: &Gpu) -> WeatherParts {
        WeatherParts {
            device: gpu.device.clone(),
            camera_layout: gpu.camera_layout().clone(),
            sample_count: gpu.sample_count(),
            format: gpu.config.format,
        }
    }
}

/// The weather's GPU resources.
pub(super) struct WeatherGpu {
    format: wgpu::TextureFormat,
    layout: wgpu::BindGroupLayout,
    surface: wgpu::RenderPipeline,
    haze: wgpu::RenderPipeline,
    rain: wgpu::RenderPipeline,
    snow: wgpu::RenderPipeline,
    splash: wgpu::RenderPipeline,
    params: wgpu::Buffer,
    map: wgpu::Buffer,
    uploaded: Option<WeatherParams>,
    bound: Option<BoundGroup>,
}

/// The bind group and what it was made from (rebuilt when the depth buffer or the core's frame
/// buffer changes).
struct BoundGroup {
    depth: wgpu::Texture,
    frame: wgpu::Buffer,
    group: wgpu::BindGroup,
}

impl WeatherGpu {
    pub(super) fn new(parts: &WeatherParts) -> WeatherGpu {
        let device = &parts.device;
        let format = parts.format;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("shaderpack/weather"),
            source: wgpu::ShaderSource::Wgsl(weather_source().into()),
        });
        let both = wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT;
        let uniform = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: both,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("shaderpack/weather"),
            entries: &[
                uniform(0),
                uniform(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: both,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shaderpack/weather"),
            bind_group_layouts: &[Some(&parts.camera_layout), Some(&layout)],
            immediate_size: 0,
        });
        // Premultiplied colour; the frame's alpha is left as it is.
        let blend = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Zero,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
        };
        let pipeline = |label: &str, vs: &str, fs: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vs),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState {
                    count: parts.sample_count,
                    ..Default::default()
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(blend),
                        write_mask: wgpu::ColorWrites::COLOR,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let surface = pipeline("shaderpack/weather surface", "vs", "fs_surface");
        let haze = pipeline("shaderpack/weather haze", "vs", "fs_haze");
        let rain = pipeline("shaderpack/weather rain", "vs_rain", "fs_rain");
        let snow = pipeline("shaderpack/weather snow", "vs_snow", "fs_snow");
        let splash = pipeline("shaderpack/weather splash", "vs_splash", "fs_splash");
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shaderpack/weather params"),
            size: std::mem::size_of::<WeatherParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let map = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shaderpack/weather columns"),
            size: (MAP_SLOTS * SLOT_COLUMNS * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        WeatherGpu {
            format,
            layout,
            surface,
            haze,
            rain,
            snow,
            splash,
            params,
            map,
            uploaded: None,
            bound: None,
        }
    }

    /// The bind group for this frame's depth buffer and core frame buffer.
    fn group(&mut self, gpu: &Gpu, frame: &wgpu::Buffer) -> &wgpu::BindGroup {
        let depth = gpu.depth_texture();
        let stale = self
            .bound
            .as_ref()
            .is_none_or(|b| b.depth != *depth || b.frame != *frame);
        if stale {
            let view = depth.create_view(&wgpu::TextureViewDescriptor::default());
            let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("shaderpack/weather"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: frame.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: self.params.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self.map.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                ],
            });
            self.bound = Some(BoundGroup {
                depth: depth.clone(),
                frame: frame.clone(),
                group,
            });
        }
        &self.bound.as_ref().expect("just bound").group
    }
}

/// The packs' rain and snow: the state the two phases share. Cheap to clone; clones share one
/// state.
#[derive(Clone)]
pub struct PackWeather {
    inner: Rc<RefCell<WeatherState>>,
}

impl std::fmt::Debug for PackWeather {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.inner.borrow();
        f.debug_struct("PackWeather")
            .field("look", &state.look.is_some())
            .field("draw", &state.draw)
            .field("allocated", &state.gpu.is_some())
            .finish_non_exhaustive()
    }
}

impl PackWeather {
    /// An idle weather: nothing allocated, nothing drawn.
    #[must_use]
    pub fn new(core: ShaderCore) -> PackWeather {
        core.set_wants_rain(true);
        PackWeather {
            inner: Rc::new(RefCell::new(WeatherState {
                core,
                map: ColumnMap::new(),
                look: None,
                inputs: WeatherInputs::default(),
                wetness: 0.0,
                cover: 0.0,
                drift: [0.0; 2],
                last_seconds: None,
                params: WeatherParams::zeroed(),
                draw: WeatherDraw::default(),
                gpu: None,
                surface_passes: 0,
                sky_passes: 0,
            })),
        }
    }

    /// The two phases: register the first at [`SURFACE_ORDER`] and the second at
    /// [`super::order::WORLD`].
    #[must_use]
    pub fn phases(&self) -> (WetSurfacePhase, PrecipitationPhase) {
        (
            WetSurfacePhase {
                weather: self.clone(),
            },
            PrecipitationPhase {
                weather: self.clone(),
            },
        )
    }

    /// Once per frame, after the core's [`ShaderCore::set_frame`]: the weather for this frame.
    /// `world` is the session's world (`None`: no world). Returns whether the pack draws the
    /// rain and snow this frame, so vanilla's curtain must not.
    pub fn frame(&self, gpu: &Gpu, world: Option<&mc_world::World>, inputs: WeatherInputs) -> bool {
        let mut state = self.inner.borrow_mut();
        // The ray traced pack has a switch for it. Without ray tracing it only adds a finish to
        // vanilla's picture, and vanilla's rain and snow stay.
        let rt = state.core.running_ray_tracing();
        let look = state
            .core
            .running()
            .filter(|pack| !pack.ray_traced() || rt.is_some_and(|rt| rt.real_rain))
            .and_then(WeatherLook::of);
        let Some(look) = look else {
            state.draw = WeatherDraw::default();
            state.look = None;
            if state.gpu.is_some() {
                drop(state);
                self.release();
            }
            return false;
        };
        state.look = Some(look);
        state.inputs = inputs;
        let frame = state.core.frame();
        // Made with the pack, not with the first drop.
        if state
            .gpu
            .as_ref()
            .is_none_or(|g| g.format != gpu.config.format)
        {
            let core = state.core.clone();
            let built = core.take_rain();
            let built = built.filter(|built| built.format == gpu.config.format);
            if built.is_none() && core.lacks_rain() && !core.waits_for_ray_tracing() {
                // Still being built, behind the ray-traced passes: vanilla's falls until then.
                state.draw = WeatherDraw::default();
                return false;
            }
            state.gpu = Some(match built {
                Some(built) => *built,
                None => WeatherGpu::new(&WeatherParts::of(gpu)),
            });
            core.set_wants_rain(false);
            state.map.mark_all_dirty();
        }
        if !frame.dimension.has_weather() {
            state.draw = WeatherDraw::default();
            return false;
        }
        // Dry, with nothing wet or white left: the map waits (it fills nearest first, within a
        // few frames, once rain starts).
        let weather = inputs.rain > 0.0 || state.wetness > 0.0 || state.cover > 0.0;
        if let Some(world) = world.filter(|_| weather) {
            let columns = crate::sky::WorldColumns(world);
            state
                .map
                .update(&columns, frame.eye.x, frame.eye.z, MapBudget::FRAME);
        }
        state.step(&frame, look, inputs);
        let dirty = state.map.take_dirty();
        let state = &mut *state;
        if let Some(weather_gpu) = state.gpu.as_mut() {
            for slot in 0..MAP_SLOTS {
                if dirty & (1 << slot) != 0 {
                    gpu.write_buffer_staged(
                        &weather_gpu.map,
                        (slot * SLOT_COLUMNS * 4) as u64,
                        bytemuck::cast_slice(state.map.slot_words(slot)),
                    );
                }
            }
            if state.draw != WeatherDraw::default() && weather_gpu.uploaded != Some(state.params) {
                gpu.write_buffer_staged(&weather_gpu.params, 0, bytemuck::bytes_of(&state.params));
                weather_gpu.uploaded = Some(state.params);
            }
        }
        true
    }

    /// Drop every GPU resource and forget the map (the pack stopped).
    pub fn release(&self) {
        let mut state = self.inner.borrow_mut();
        state.gpu = None;
        state.core.set_wants_rain(true);
        state.map = ColumnMap::new();
        state.draw = WeatherDraw::default();
        state.wetness = 0.0;
        state.cover = 0.0;
        state.last_seconds = None;
    }

    /// Whether the weather holds GPU resources.
    #[must_use]
    pub fn allocated(&self) -> bool {
        self.inner.borrow().gpu.is_some()
    }

    /// What is drawn this frame.
    #[must_use]
    pub fn draw(&self) -> WeatherDraw {
        self.inner.borrow().draw
    }

    /// This frame's uniform.
    #[must_use]
    pub fn params(&self) -> WeatherParams {
        self.inner.borrow().params
    }

    /// How wet the ground is and how much snow lies, 0..1 each.
    #[must_use]
    pub fn surface_amounts(&self) -> (f32, f32) {
        let state = self.inner.borrow();
        (state.wetness, state.cover)
    }

    /// Passes recorded so far: `(surface, haze and particles)`.
    #[must_use]
    pub fn passes_recorded(&self) -> (u64, u64) {
        let state = self.inner.borrow();
        (state.surface_passes, state.sky_passes)
    }
}

impl WeatherState {
    /// This frame's amounts, easing, clocks and uniform.
    fn step(&mut self, frame: &PackFrame, look: WeatherLook, inputs: WeatherInputs) {
        let seconds = inputs.seconds;
        let dt = self
            .last_seconds
            .map_or(0.0, |last| (seconds - last).clamp(0.0, 0.25));
        self.last_seconds = Some(seconds);
        let rain = if inputs.rain.is_finite() {
            inputs.rain.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let thunder = if inputs.thunder.is_finite() {
            inputs.thunder.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (rain_columns, snow_columns) = if rain > 0.0 {
            self.map
                .falls_near(frame.eye.x, frame.eye.z, 16, inputs.snow_everywhere)
        } else {
            (0, 0)
        };
        let raining = rain > 0.0 && rain_columns > 0;
        let snowing = rain > 0.0 && snow_columns > 0;
        // Ground wets within seconds and dries over half a minute; snow builds up over a minute.
        let wet_target = if raining { rain } else { 0.0 };
        let wet_tau = if wet_target > self.wetness { 6.0 } else { 30.0 };
        self.wetness = ease(self.wetness, wet_target, dt, wet_tau);
        let cover_target = if snowing { rain * look.snow_cover } else { 0.0 };
        let cover_tau = if cover_target > self.cover {
            25.0
        } else {
            60.0
        };
        self.cover = ease(self.cover, cover_target, dt, cover_tau);
        if self.wetness < 1e-3 && wet_target == 0.0 {
            self.wetness = 0.0;
        }
        if self.cover < 1e-3 && cover_target == 0.0 {
            self.cover = 0.0;
        }

        // The wind: a steady breeze with gusts, stronger in a storm. Drift integrates it.
        let t = seconds;
        let base = DVec3::new(0.83, 0.0, 0.56);
        let across = DVec3::new(-0.56, 0.0, 0.83);
        let storm = f64::from(thunder);
        let wind = base * ((0.9 + 1.8 * storm) * (1.0 + 0.35 * (0.23 * t).sin()))
            + across * (0.45 * (0.071 * t + 1.3).sin());
        if look.ground {
            self.drift[0] = (self.drift[0] + wind.x * dt).rem_euclid(PARTICLE_BOX);
            self.drift[1] = (self.drift[1] + wind.z * dt).rem_euclid(PARTICLE_BOX);
        } else {
            // The breeze's way since second 0 (a storm only leans the streaks).
            let way = base * (0.9 * (t - 0.35 / 0.23 * (0.23 * t).cos()))
                - across * (0.45 / 0.071 * (0.071 * t + 1.3).cos());
            self.drift = [way.x, way.z].map(|v| v.rem_euclid(PARTICLE_BOX));
        }
        let rain_speed = f64::from(look.rain_speed);
        let snow_speed = f64::from(look.snow_speed);
        let rain_fall = RAIN_CLASSES.map(|k| wrap(t * rain_speed * k, PARTICLE_BOX));
        let snow_fall = SNOW_CLASSES.map(|k| wrap(t * snow_speed * k, PARTICLE_BOX));
        let flutter = FLUTTER.map(|w| wrap(t * w, std::f64::consts::TAU));
        let snow_drift = [
            (self.drift[0] * 0.7).rem_euclid(PARTICLE_BOX) as f32,
            (self.drift[1] * 0.7).rem_euclid(PARTICLE_BOX) as f32,
        ];

        let air = frame.eye_medium == EyeMedium::Air;
        let scale = |n: u32| (n as f32 * rain).round() as u32;
        self.draw = WeatherDraw {
            surface: look.ground && air && (self.wetness > 0.003 || self.cover > 0.003),
            haze: look.ground
                && air
                && rain > 0.0
                && (rain_columns + snow_columns > 0 || frame.lightning > 0.0),
            drops: if air && raining {
                scale(look.rain_drops)
            } else {
                0
            },
            flakes: if air && snowing {
                scale(look.snow_flakes)
            } else {
                0
            },
            splashes: if air && raining {
                scale(look.splashes)
            } else {
                0
            },
        };
        let haze = look.haze * rain * if raining || snowing { 1.0 } else { 0.0 };
        let puddles = look.puddles * smoothstep(0.35, 0.85, self.wetness);
        self.params = WeatherParams {
            amount: [
                if raining { rain } else { 0.0 },
                if snowing { rain } else { 0.0 },
                thunder,
                frame.lightning,
            ],
            surface: [self.wetness, self.cover, puddles, haze],
            wind: [
                wind.x as f32,
                look.rain_speed,
                wind.z as f32,
                look.snow_speed,
            ],
            rain_fall,
            snow_fall,
            drift: [
                self.drift[0] as f32,
                self.drift[1] as f32,
                snow_drift[0],
                snow_drift[1],
            ],
            flutter,
            clock: [
                wrap(t / SPLASH_SECONDS, 1024.0),
                wrap(t, 1024.0),
                if look.ground { 0.0 } else { 1.0 },
                if inputs.snow_everywhere { 1.0 } else { 0.0 },
            ],
            rain_color: [
                look.rain_tint[0],
                look.rain_tint[1],
                look.rain_tint[2],
                look.rain_opacity,
            ],
            snow_color: [
                look.snow_tint[0],
                look.snow_tint[1],
                look.snow_tint[2],
                look.snow_opacity,
            ],
            haze: [
                look.haze_tint[0],
                look.haze_tint[1],
                look.haze_tint[2],
                look.haze_reach,
            ],
            shape: [
                look.streak_width,
                look.streak_length,
                look.flake_size,
                look.flake_softness,
            ],
            look: [look.glow, look.wet_darkening, look.gloss, look.splash_size],
            counts: [self.draw.drops, self.draw.flakes, self.draw.splashes, 0],
            slots: self.map.gpu_tags(),
        };
    }

    /// The bind group, once the GPU and the core's frame buffer exist.
    fn ready(&mut self, gpu: &Gpu) -> Option<(&WeatherGpu, wgpu::BindGroup)> {
        let frame = self.core.frame_buffer()?;
        let weather_gpu = self.gpu.as_mut()?;
        if weather_gpu.format != gpu.config.format {
            return None;
        }
        let group = weather_gpu.group(gpu, &frame).clone();
        Some((weather_gpu, group))
    }
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Wet ground, puddles and snow cover, before entities. See the [module docs](self).
pub struct WetSurfacePhase {
    weather: PackWeather,
}

impl WetSurfacePhase {
    /// The phase's name in `PhaseList`, GPU timings and captures.
    pub const NAME: &'static str = "shaderpack/weather-surface";
}

impl std::fmt::Debug for WetSurfacePhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WetSurfacePhase")
            .field("weather", &self.weather)
            .finish()
    }
}

impl RenderPhase for WetSurfacePhase {
    fn name(&self) -> &'static str {
        Self::NAME
    }

    fn enabled(&self) -> bool {
        let state = self.weather.inner.borrow();
        state.draw.surface && state.gpu.is_some()
    }

    fn record(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        _cam: &Camera,
    ) {
        let mut state = self.weather.inner.borrow_mut();
        if !state.draw.surface {
            return;
        }
        let Some((weather_gpu, group)) = state.ready(gpu) else {
            return;
        };
        let mut pass = gpu.begin_pass(enc, view, Self::NAME, DepthAttachment::None);
        pass.set_pipeline(&weather_gpu.surface);
        pass.set_bind_group(0, gpu.camera_bind_group(), &[]);
        pass.set_bind_group(1, &group, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
        state.surface_passes += 1;
    }
}

/// The haze, the lightning flash and the falling rain and snow, after the fog. See the
/// [module docs](self).
pub struct PrecipitationPhase {
    weather: PackWeather,
}

impl PrecipitationPhase {
    /// The phase's name in `PhaseList`, GPU timings and captures.
    pub const NAME: &'static str = "shaderpack/weather";
}

impl std::fmt::Debug for PrecipitationPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrecipitationPhase")
            .field("weather", &self.weather)
            .finish()
    }
}

impl RenderPhase for PrecipitationPhase {
    fn name(&self) -> &'static str {
        Self::NAME
    }

    fn enabled(&self) -> bool {
        let state = self.weather.inner.borrow();
        state.draw.sky() && state.gpu.is_some()
    }

    fn record(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        _cam: &Camera,
    ) {
        let mut state = self.weather.inner.borrow_mut();
        let draw = state.draw;
        if !draw.sky() {
            return;
        }
        let Some((weather_gpu, group)) = state.ready(gpu) else {
            return;
        };
        let mut pass = gpu.begin_pass(enc, view, Self::NAME, DepthAttachment::None);
        pass.set_bind_group(0, gpu.camera_bind_group(), &[]);
        pass.set_bind_group(1, &group, &[]);
        if draw.haze {
            pass.set_pipeline(&weather_gpu.haze);
            pass.draw(0..3, 0..1);
        }
        if draw.splashes > 0 {
            pass.set_pipeline(&weather_gpu.splash);
            pass.draw(0..6, 0..draw.splashes);
        }
        if draw.drops > 0 {
            pass.set_pipeline(&weather_gpu.rain);
            pass.draw(0..6, 0..draw.drops);
        }
        if draw.flakes > 0 {
            pass.set_pipeline(&weather_gpu.snow);
            pass.draw(0..6, 0..draw.flakes);
        }
        drop(pass);
        state.sky_passes += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(source: &str) {
        let module = wgpu::naga::front::wgsl::parse_str(source)
            .unwrap_or_else(|error| panic!("{}", error.emit_to_string(source)));
        wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap_or_else(|error| panic!("{}", error.emit_to_string(source)));
    }

    /// `cargo check` never parses WGSL; this runs the front end and validator wgpu runs at
    /// pipeline creation.
    #[test]
    fn the_shader_validates() {
        validate(&weather_source());
    }

    #[test]
    fn the_uniform_matches_the_wgsl_layout() {
        assert_eq!(std::mem::size_of::<WeatherParams>() % 16, 0);
        assert_eq!(std::mem::size_of::<WeatherParams>(), 14 * 16 + 16 * 16);
        let source = include_str!("weather.wgsl");
        // The Rust fields in WGSL order.
        let order = [
            "amount:",
            "surface:",
            "wind:",
            "rain_fall:",
            "snow_fall:",
            "drift:",
            "flutter:",
            "clock:",
            "rain_color:",
            "snow_color:",
            "haze:",
            "shape:",
            "look:",
            "counts:",
            "slots:",
        ];
        let (_, body) = source.split_once("struct WeatherParams {").unwrap();
        let (body, _) = body.split_once("};").unwrap();
        let mut at = 0;
        for field in order {
            let found = body[at..]
                .find(field)
                .unwrap_or_else(|| panic!("{field} in order"));
            at += found + field.len();
        }
    }

    #[test]
    fn the_orders_put_the_surface_on_terrain_only_and_the_particles_before_taa() {
        assert!(SURFACE_ORDER > PhaseOrder::TERRAIN_CUTOUT);
        assert!(SURFACE_ORDER < PhaseOrder::ENTITIES);
        assert!(super::super::order::WORLD > crate::sky::fog::FogPhase::ORDER);
        assert!(super::super::order::WORLD < PhaseOrder::TEMPORAL_AA);
        // The particle box divides the eye's 1024-block wrap, and the map's 8 chunks divide it too.
        assert_eq!(1024.0 % PARTICLE_BOX, 0.0);
        assert_eq!(1024 % (MAP_SIDE * 16), 0);
    }

    #[test]
    fn a_column_word_round_trips_and_says_what_falls() {
        let word = column_word(70, true, false, 15, 3, false, false);
        assert_eq!(word & HEIGHT_MASK, 70);
        assert_eq!((word >> SKY_SHIFT) & 15, 15);
        assert_eq!((word >> BLOCK_SHIFT) & 15, 3);
        assert_eq!(fall_of(word, false), Fall::Rain);
        assert_eq!(fall_of(word, true), Fall::Snow, "Snow everywhere");
        let cold = column_word(90, true, true, 15, 0, false, false);
        assert_eq!(fall_of(cold, false), Fall::Snow);
        let desert = column_word(64, false, false, 15, 0, false, false);
        assert_eq!(fall_of(desert, false), Fall::Nothing);
        assert_eq!(
            fall_of(desert, true),
            Fall::Snow,
            "Snow everywhere means everywhere"
        );
        assert_eq!(fall_of(0, true), Fall::Nothing, "a column not known yet");
        assert_eq!(
            column_word(-5, true, false, 0, 0, false, false) & HEIGHT_MASK,
            0
        );
        assert_eq!(
            column_word(9999, true, false, 0, 0, false, false) & HEIGHT_MASK,
            511
        );
        let water = column_word(63, true, false, 15, 0, true, false);
        assert!(water & WATER_TOP != 0 && water & DRY_TOP == 0);
    }

    /// A test world: chunk `(cx, cz)` is loaded when `loaded` says so; every column's top is
    /// `cx * 10 + cz + 64` (so a column says which chunk filled it).
    struct Fake {
        loaded: fn(i32, i32) -> bool,
        reads: std::cell::Cell<usize>,
    }

    impl ColumnSource for Fake {
        fn fill_chunk(&self, cx: i32, cz: i32, out: &mut [u32]) -> bool {
            self.reads.set(self.reads.get() + 1);
            out.fill(0);
            if !(self.loaded)(cx, cz) {
                return false;
            }
            for word in out.iter_mut() {
                *word = column_word(64 + cx * 10 + cz, true, false, 15, 0, false, false);
            }
            true
        }
    }

    #[test]
    fn the_window_reaches_at_least_three_and_a_half_chunks_every_way() {
        for x in [
            -40.0,
            -16.0,
            -0.5,
            0.0,
            7.9,
            8.0,
            15.99,
            100.25,
            29_999_000.0,
        ] {
            let (ox, _) = ColumnMap::window_origin(x, 0.0);
            let block = x.floor() as i64;
            let first = i64::from(ox) * 16;
            let end = first + i64::from(MAP_SIDE) * 16;
            assert!(block - first >= 56, "x {x}: west reach {}", block - first);
            assert!(end - block >= 56, "x {x}: east reach {}", end - block);
        }
    }

    #[test]
    fn the_map_fills_nearest_first_within_its_budget_then_refreshes_in_turn() {
        let fake = Fake {
            loaded: |_, _| true,
            reads: std::cell::Cell::new(0),
        };
        let mut map = ColumnMap::new();
        let budget = MapBudget {
            fill: 4,
            refresh: 1,
        };
        // The first frame reads the eye's chunk and its nearest neighbours.
        assert_eq!(map.update(&fake, 8.5, 8.5, budget), 5);
        assert_ne!(map.word(8, 8), 0, "the eye's own column is known first");
        assert_eq!(map.word(8, 8) & HEIGHT_MASK, 64);
        assert_eq!(map.word(200, 8), 0, "outside the window: not known");
        // Sixteen frames fill all 64 slots (four new ones each).
        for _ in 0..15 {
            map.update(&fake, 8.5, 8.5, budget);
        }
        let (ox, oz) = ColumnMap::window_origin(8.5, 8.5);
        for cz in oz..oz + MAP_SIDE {
            for cx in ox..ox + MAP_SIDE {
                assert_ne!(map.word(cx * 16, cz * 16), 0, "chunk {cx},{cz}");
            }
        }
        // Then only the refresh reads: one chunk a frame.
        let before = fake.reads.get();
        assert_eq!(map.update(&fake, 8.5, 8.5, budget), 1);
        assert_eq!(fake.reads.get(), before + 1);
    }

    #[test]
    fn a_stale_slot_reads_as_not_known_never_as_another_chunk() {
        let fake = Fake {
            loaded: |_, _| true,
            reads: std::cell::Cell::new(0),
        };
        let mut map = ColumnMap::new();
        let all = MapBudget {
            fill: 64,
            refresh: 0,
        };
        map.update(&fake, 8.5, 8.5, all);
        let held = map.word(8, 8);
        assert_eq!(held & HEIGHT_MASK, 64);
        // Walk 8 chunks east: chunk 8 takes chunk 0's slot.
        map.update(
            &fake,
            8.5 + 128.0,
            8.5,
            MapBudget {
                fill: 0,
                refresh: 0,
            },
        );
        // Not filled yet: chunk 8's columns read as not known, not as chunk 0's.
        assert_eq!(map.word(128 + 8, 8), 0);
        map.update(&fake, 8.5 + 128.0, 8.5, all);
        assert_eq!(map.word(128 + 8, 8) & HEIGHT_MASK, 64 + 80);
        assert_eq!(map.word(8, 8), 0, "chunk 0 has left the window");
        // The GPU tags agree: chunk 8 holds slot 0 now.
        let tags = map.gpu_tags();
        assert_eq!(tags[0][0], 8 | 4096);
    }

    #[test]
    fn unloaded_chunks_stay_not_known_and_are_read_again_later() {
        let fake = Fake {
            loaded: |cx, _| cx != 1,
            reads: std::cell::Cell::new(0),
        };
        let mut map = ColumnMap::new();
        map.update(
            &fake,
            8.5,
            8.5,
            MapBudget {
                fill: 64,
                refresh: 0,
            },
        );
        assert_eq!(map.word(20, 8), 0, "chunk 1 is not loaded");
        assert_ne!(map.word(8, 8), 0);
        let dirty = map.take_dirty();
        assert_eq!(dirty.count_ones(), 64, "every slot was written once");
        // A full refresh round reads every slot again; unchanged words are not uploaded again.
        for _ in 0..64 {
            map.update(
                &fake,
                8.5,
                8.5,
                MapBudget {
                    fill: 0,
                    refresh: 1,
                },
            );
        }
        assert_eq!(map.take_dirty(), 0, "nothing changed, nothing to upload");
    }

    #[test]
    fn rain_and_snow_columns_near_the_eye_are_counted() {
        let fake = Fake {
            loaded: |_, _| true,
            reads: std::cell::Cell::new(0),
        };
        let mut map = ColumnMap::new();
        map.update(
            &fake,
            8.5,
            8.5,
            MapBudget {
                fill: 64,
                refresh: 0,
            },
        );
        assert_eq!(map.falls_near(8.5, 8.5, 2, false), (25, 0));
        assert_eq!(map.falls_near(8.5, 8.5, 2, true), (0, 25));
    }

    #[test]
    fn the_looks_are_sane_and_every_pack_but_underwater_has_one() {
        assert_eq!(WeatherLook::of(PackId::Classic), Some(WeatherLook::CLASSIC));
        assert_eq!(WeatherLook::of(PackId::Dreamy), Some(WeatherLook::DREAMY));
        assert_eq!(
            WeatherLook::of(PackId::RayTraced),
            Some(WeatherLook::RAY_TRACED)
        );
        assert_eq!(WeatherLook::of(PackId::Underwater), None);
        for look in [
            WeatherLook::CLASSIC,
            WeatherLook::DREAMY,
            WeatherLook::RAY_TRACED,
        ] {
            assert!(
                look.rain_opacity > 0.0 && look.rain_opacity < 0.6,
                "streaks stay see-through"
            );
            // The ray traced pack costs far more than its snow does: it may fall thicker.
            let most = if look == WeatherLook::RAY_TRACED {
                20_000
            } else {
                8000
            };
            assert!(look.rain_drops <= most && look.snow_flakes <= most && look.splashes <= 1500);
            assert!(look.haze <= 0.6, "the haze never hides players");
            assert!(look.wet_darkening <= 0.4);
            assert!(look.rain_speed > look.snow_speed * 4.0);
        }
        let glow = |pack| WeatherLook::of(pack).map_or(0.0, |look| look.glow);
        assert!(glow(PackId::Dreamy) > 0.0, "Dreamy's flakes glow");
        assert_eq!(glow(PackId::Classic), 0.0, "Classic's do not");
    }

    fn running_frame() -> PackFrame {
        PackFrame {
            in_world: true,
            eye: DVec3::new(8.5, 70.0, 8.5),
            ..PackFrame::default()
        }
    }

    fn filled_state(loaded: fn(i32, i32) -> bool) -> WeatherState {
        let fake = Fake {
            loaded,
            reads: std::cell::Cell::new(0),
        };
        let mut map = ColumnMap::new();
        map.update(
            &fake,
            8.5,
            8.5,
            MapBudget {
                fill: 64,
                refresh: 0,
            },
        );
        WeatherState {
            core: ShaderCore::new(),
            map,
            look: Some(WeatherLook::CLASSIC),
            inputs: WeatherInputs::default(),
            wetness: 0.0,
            cover: 0.0,
            drift: [0.0; 2],
            last_seconds: None,
            params: WeatherParams::zeroed(),
            draw: WeatherDraw::default(),
            gpu: None,
            surface_passes: 0,
            sky_passes: 0,
        }
    }

    #[test]
    fn dry_weather_draws_nothing() {
        let mut state = filled_state(|_, _| true);
        state.step(
            &running_frame(),
            WeatherLook::CLASSIC,
            WeatherInputs::default(),
        );
        assert_eq!(state.draw, WeatherDraw::default());
    }

    #[test]
    fn rain_draws_streaks_splashes_and_haze_and_wets_the_ground_over_seconds() {
        let mut state = filled_state(|_, _| true);
        let mut inputs = WeatherInputs {
            rain: 1.0,
            ..WeatherInputs::default()
        };
        state.step(&running_frame(), WeatherLook::CLASSIC, inputs);
        let draw = state.draw;
        assert_eq!(draw.drops, WeatherLook::CLASSIC.rain_drops);
        assert_eq!(draw.splashes, WeatherLook::CLASSIC.splashes);
        assert_eq!(draw.flakes, 0);
        assert!(draw.haze);
        assert!(!draw.surface, "nothing is wet in the first instant");
        for _ in 0..120 {
            inputs.seconds += 0.25;
            state.step(&running_frame(), WeatherLook::CLASSIC, inputs);
        }
        assert!(
            state.wetness > 0.95,
            "wet after half a minute: {}",
            state.wetness
        );
        assert!(state.draw.surface);
        assert!(
            state.params.surface[2] > 0.5,
            "puddles once the ground is soaked"
        );
        // The rain stops: the ground dries over a minute or two, not at once.
        inputs.rain = 0.0;
        for _ in 0..40 {
            inputs.seconds += 0.25;
            state.step(&running_frame(), WeatherLook::CLASSIC, inputs);
        }
        assert!(
            state.wetness > 0.5 && state.wetness < 0.95,
            "{}",
            state.wetness
        );
        assert_eq!(state.draw.drops, 0);
        assert!(state.draw.surface, "still wet");
        for _ in 0..2400 {
            inputs.seconds += 0.25;
            state.step(&running_frame(), WeatherLook::CLASSIC, inputs);
        }
        assert_eq!(state.wetness, 0.0);
        assert_eq!(state.draw, WeatherDraw::default());
    }

    #[test]
    fn snow_everywhere_snows_and_covers_even_where_it_would_rain() {
        let mut state = filled_state(|_, _| true);
        let mut inputs = WeatherInputs {
            rain: 0.6,
            snow_everywhere: true,
            ..WeatherInputs::default()
        };
        state.step(&running_frame(), WeatherLook::DREAMY, inputs);
        assert_eq!(state.draw.drops, 0);
        assert_eq!(state.draw.splashes, 0);
        assert_eq!(
            state.draw.flakes,
            (WeatherLook::DREAMY.snow_flakes as f32 * 0.6).round() as u32
        );
        assert_eq!(state.params.clock[3], 1.0);
        for _ in 0..800 {
            inputs.seconds += 0.25;
            state.step(&running_frame(), WeatherLook::DREAMY, inputs);
        }
        assert!(
            state.cover > 0.5,
            "snow settles over a few minutes: {}",
            state.cover
        );
        assert_eq!(state.wetness, 0.0, "snow does not wet the ground");
    }

    #[test]
    fn the_ray_traced_look_is_only_what_falls_and_a_function_of_the_time() {
        let look = WeatherLook::RAY_TRACED;
        let inputs = WeatherInputs {
            rain: 1.0,
            thunder: 1.0,
            seconds: 1234.5,
            ..WeatherInputs::default()
        };
        let flash = PackFrame {
            lightning: 1.0,
            ..running_frame()
        };
        // One state plays its way to the moment, the other starts there.
        let mut played = filled_state(|_, _| true);
        for tick in 0..400 {
            let seconds = inputs.seconds - 20.0 + f64::from(tick) * 0.05;
            played.step(&flash, look, WeatherInputs { seconds, ..inputs });
        }
        played.step(&flash, look, inputs);
        let mut sought = filled_state(|_, _| true);
        sought.step(&flash, look, inputs);
        for state in [&played, &sought] {
            assert_eq!(state.draw.drops, look.rain_drops);
            assert_eq!(state.draw.splashes, look.splashes);
            assert!(!state.draw.surface && !state.draw.haze);
            assert_eq!(state.params.clock[2], 1.0, "its water has its own rings");
        }
        assert_eq!(played.params.drift, sought.params.drift);
        assert_eq!(played.params.rain_fall, sought.params.rain_fall);
        assert_eq!(played.params.clock, sought.params.clock);
    }

    #[test]
    fn under_water_or_in_lava_nothing_is_drawn() {
        let mut state = filled_state(|_, _| true);
        let frame = PackFrame {
            eye_medium: EyeMedium::Water,
            ..running_frame()
        };
        state.step(
            &frame,
            WeatherLook::CLASSIC,
            WeatherInputs {
                rain: 1.0,
                ..WeatherInputs::default()
            },
        );
        assert_eq!(state.draw, WeatherDraw::default());
    }

    #[test]
    fn rain_in_a_dry_biome_draws_no_particles() {
        // Nothing loaded: every column is "not known", as in a desert nothing falls.
        let mut state = filled_state(|_, _| false);
        state.step(
            &running_frame(),
            WeatherLook::CLASSIC,
            WeatherInputs {
                rain: 1.0,
                ..WeatherInputs::default()
            },
        );
        assert_eq!(
            state.draw.drops + state.draw.flakes + state.draw.splashes,
            0
        );
        assert!(!state.draw.haze);
    }

    #[test]
    fn the_clocks_stay_small_and_continuous_after_hours() {
        let mut state = filled_state(|_, _| true);
        let mut inputs = WeatherInputs {
            rain: 1.0,
            seconds: 5.0 * 3600.0,
            ..WeatherInputs::default()
        };
        state.step(&running_frame(), WeatherLook::CLASSIC, inputs);
        let a = state.params;
        inputs.seconds += 1.0 / 120.0;
        state.step(&running_frame(), WeatherLook::CLASSIC, inputs);
        let b = state.params;
        for k in 0..4 {
            assert!((0.0..32.0).contains(&a.rain_fall[k]));
            let step = (b.rain_fall[k] - a.rain_fall[k]).rem_euclid(32.0);
            assert!(step > 0.05 && step < 0.2, "a frame's fall: {step}");
        }
        assert!((0.0..1024.0).contains(&a.clock[0]));
        assert!((0.0..32.0).contains(&a.drift[0]) && (0.0..32.0).contains(&a.drift[1]));
    }

    #[test]
    fn broken_strengths_never_reach_the_gpu() {
        let mut state = filled_state(|_, _| true);
        state.step(
            &running_frame(),
            WeatherLook::CLASSIC,
            WeatherInputs {
                rain: f32::NAN,
                thunder: f32::INFINITY,
                ..WeatherInputs::default()
            },
        );
        assert_eq!(state.draw, WeatherDraw::default());
        assert!(state.params.amount.iter().all(|v| v.is_finite()));
        state.step(
            &running_frame(),
            WeatherLook::CLASSIC,
            WeatherInputs {
                rain: 7.0,
                ..WeatherInputs::default()
            },
        );
        assert_eq!(
            state.draw.drops,
            WeatherLook::CLASSIC.rain_drops,
            "clamped to full rain"
        );
    }

    #[test]
    fn a_new_weather_owns_nothing_and_draws_nothing() {
        let weather = PackWeather::new(ShaderCore::new());
        assert!(!weather.allocated());
        let (surface, sky) = weather.phases();
        assert!(!surface.enabled() && !sky.enabled());
        assert_eq!(weather.draw(), WeatherDraw::default());
    }
}
