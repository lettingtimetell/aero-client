//! Where it rains, where it snows and where nothing falls: the Ray Traced pack's map of the
//! biomes around the eye.
//!
//! Vanilla decides per column what falls from a rainy sky (`EntityRenderer.renderRainSnow`):
//! nothing in a biome without precipitation (desert, savanna, mesa), snow where the biome's
//! temperature at that height is below 0.15, rain otherwise. The shaders wet the ground by the
//! same rule, so a desert stays dry and snowy ground stays snowy.
//!
//! [`ClimateMap`] holds one byte ([`cell`]) per 4 x 4 columns for a 1024 x 1024 block square,
//! wrapped: 1024 blocks is also the wrap of the shaders' world coordinates
//! ([`super::frame::EYE_WRAP`]), so a position finds its cell without knowing where the eye is.
//! The shader blends the four nearest cells, which is what makes the borders soft.
//!
//! Behind the biomes the same buffer holds which texels of the cloud picture are clouds
//! ([`crate::sky::CloudsPhase::mask`]), for their shadows and reflections.
//!
//! # Cost
//!
//! Nothing with the pack off. With it on, [`ClimateMap::update`] reads a few chunks' biomes a
//! frame (16 columns each): the nearest ones every time, the others in turn, and all of them once
//! after a jump. Only cells that changed reach the GPU: a chunk is four words, sent once when it
//! arrives.

use mc_world::World;

/// Columns on a side of one cell.
pub const CELL_COLUMNS: i32 = 4;
/// Cells on a side of the map.
pub const SIDE: usize = 256;
/// Where the clouds' words start: after the biomes' (four cells to a word, along x).
pub const CLOUDS_AT: usize = SIDE * SIDE / 4;
/// The map's size in `u32` words.
pub const WORDS: usize = CLOUDS_AT + crate::sky::clouds::CLOUD_MASK_WORDS;
/// Cells on a side of a chunk, and words of the map a chunk fills (one per row of its cells).
const CHUNK_CELLS: usize = 4;
/// Words in a row of the map: one per chunk.
const ROW_WORDS: usize = SIDE / CHUNK_CELLS;
/// Chunks read per frame.
pub const CHUNKS_PER_FRAME: usize = 24;
/// The nearest chunks, read every frame: the eye's own and those around it.
const NEAR: usize = 9;
/// More changed words than this are sent as one write of the whole map.
const WHOLE_MAP_AT: usize = 96;

/// The byte of a biome: `0` where nothing ever falls, else 1 + the height (blocks, up to 254) from
/// which precipitation is snow; 1 is snow at every height, 255 rain at every height. `noise` is
/// the column's temperature noise ([`crate::terrain::tint::temperature_noise_at`]).
#[must_use]
pub fn cell(biome: &mc_data::Biome, noise: f32) -> u8 {
    if !(biome.rain || biome.snow) {
        return 0;
    }
    // Vanilla's temperature is flat up to y = 64 and falls with height above it, so one height
    // splits rain from snow. Ask the biome itself, so both halves agree with the falling rain.
    if biome.snows_at(64, noise) {
        return 1;
    }
    if !biome.snows_at(254, noise) {
        return 255;
    }
    let (mut rains, mut snows) = (64, 254);
    while snows - rains > 1 {
        let mid = (rains + snows) / 2;
        if biome.snows_at(mid, noise) {
            snows = mid;
        } else {
            rains = mid;
        }
    }
    (snows + 1) as u8
}

/// Chunk offsets around a centre, nearest rings first: `0` is the centre, then the 8 around it,
/// then 16, and so on.
fn ring_offset(index: usize) -> (i32, i32) {
    if index == 0 {
        return (0, 0);
    }
    let mut ring = 1_usize;
    while (2 * ring + 1) * (2 * ring + 1) <= index {
        ring += 1;
    }
    let along = index - (2 * ring - 1) * (2 * ring - 1);
    let (side, step) = (along / (2 * ring), (along % (2 * ring)) as i32);
    let r = ring as i32;
    match side {
        0 => (step - r, -r),
        1 => (r, step - r),
        2 => (r - step, r),
        _ => (-r, r - step),
    }
}

/// What the shaders know about the biomes around the eye. See the [module docs](self).
#[derive(Clone)]
pub struct ClimateMap {
    words: Vec<u32>,
    changed: Vec<u32>,
    /// More than single words changed.
    all_changed: bool,
    cursor: usize,
    /// The eye's chunk at the last update.
    eye: Option<(i32, i32)>,
    /// The cloud picture the map holds (0: none yet).
    picture: u64,
}

impl Default for ClimateMap {
    fn default() -> Self {
        ClimateMap::new()
    }
}

impl std::fmt::Debug for ClimateMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClimateMap")
            .field("changed", &self.changed.len())
            .field("cursor", &self.cursor)
            .finish_non_exhaustive()
    }
}

/// What [`ClimateMap::take_changes`] asks the GPU copy to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Changes {
    /// Nothing changed.
    None,
    /// These words (by index) changed.
    Words(Vec<u32>),
    /// Send the whole map.
    All,
}

impl ClimateMap {
    /// A map that knows no biome and no cloud yet: rain everywhere.
    #[must_use]
    pub fn new() -> ClimateMap {
        let mut words = vec![u32::MAX; WORDS];
        words[CLOUDS_AT..].fill(0);
        ClimateMap {
            words,
            changed: Vec::new(),
            all_changed: false,
            cursor: 0,
            eye: None,
            picture: 0,
        }
    }

    /// Forget every biome, and read all of them at the next update: the world may be another one,
    /// or hold other chunks.
    pub fn start_over(&mut self) {
        self.words[..CLOUDS_AT].fill(u32::MAX);
        self.changed.clear();
        self.all_changed = true;
        self.cursor = 0;
        self.eye = None;
    }

    /// Keep cloud picture number `picture`: `mask` reads it, only when the map holds another.
    pub fn set_clouds(&mut self, picture: u64, mask: impl FnOnce() -> Vec<u32>) {
        if self.picture == picture {
            return;
        }
        self.picture = picture;
        let mask = mask();
        let clouds = &mut self.words[CLOUDS_AT..];
        clouds.fill(0);
        for (word, new) in clouds.iter_mut().zip(mask) {
            *word = new;
        }
        self.all_changed = true;
    }

    /// The map's words.
    #[must_use]
    pub fn words(&self) -> &[u32] {
        &self.words
    }

    /// The byte for world column `(x, z)`.
    #[must_use]
    pub fn cell_at(&self, x: i32, z: i32) -> u8 {
        let (cx, cz) = (
            (x >> 2) as usize & (SIDE - 1),
            (z >> 2) as usize & (SIDE - 1),
        );
        (self.words[cz * ROW_WORDS + cx / 4] >> ((cx & 3) * 8)) as u8
    }

    /// Read `chunks` chunks within `radius` chunks of an eye at `(x, z)`: the nearest, and the
    /// others in turn, round and round (chunks arrive, and another world can take this one's
    /// place). After a jump (a teleport, a cut in a replay) all of them at once, so the first
    /// picture there is right. Chunks that are not loaded keep what the map holds.
    pub fn update(&mut self, world: &World, x: f64, z: f64, radius: i32, chunks: usize) {
        // Never further than half the map: opposite edges would overwrite each other.
        let radius = radius.clamp(1, (ROW_WORDS / 2 - 1) as i32);
        let window = ((2 * radius + 1) * (2 * radius + 1)) as usize;
        let eye = (
            (x.floor() as i64).div_euclid(16) as i32,
            (z.floor() as i64).div_euclid(16) as i32,
        );
        let jumped = self
            .eye
            .is_none_or(|(x, z)| (x - eye.0).abs().max((z - eye.1).abs()) > 1);
        self.eye = Some(eye);
        let chunks = if jumped { window } else { chunks.min(window) };
        for index in 0..chunks.max(NEAR) {
            let turn = if index < NEAR {
                index
            } else {
                if !(NEAR..window).contains(&self.cursor) {
                    self.cursor = NEAR;
                }
                self.cursor += 1;
                self.cursor - 1
            };
            let (dx, dz) = ring_offset(turn);
            self.read_chunk(world, eye.0 + dx, eye.1 + dz);
        }
    }

    fn read_chunk(&mut self, world: &World, cx: i32, cz: i32) {
        let Some(chunk) = world.chunk(mc_math::ChunkPos::new(cx, cz)) else {
            return;
        };
        let biomes = chunk.biomes();
        for row in 0..CHUNK_CELLS {
            let mut word = 0_u32;
            for column in 0..CHUNK_CELLS {
                // The column in the middle of the cell stands for it.
                let (lx, lz) = (column * 4 + 2, row * 4 + 2);
                let (x, z) = (cx * 16 + lx as i32, cz * 16 + lz as i32);
                let raw = biomes[(lz << 4) | lx];
                let biome = if raw == 0xFF {
                    mc_data::biome(world.biome_at(mc_math::BlockPos::new(x, 0, z)))
                } else {
                    mc_data::biome(raw)
                };
                // The noise shifts the snow line by a few blocks: only where there is one.
                let noise = if (0.15..0.5).contains(&biome.temperature) {
                    crate::terrain::tint::temperature_noise_at(x, z)
                } else {
                    0.0
                };
                word |= u32::from(cell(biome, noise)) << (column * 8);
            }
            let index = ((cz & (ROW_WORDS as i32 - 1)) as usize * CHUNK_CELLS + row) * ROW_WORDS
                + (cx & (ROW_WORDS as i32 - 1)) as usize;
            if self.words[index] != word {
                self.words[index] = word;
                self.changed.push(index as u32);
            }
        }
    }

    /// What changed since the last call.
    pub fn take_changes(&mut self) -> Changes {
        let all = std::mem::take(&mut self.all_changed);
        if self.changed.is_empty() && !all {
            return Changes::None;
        }
        let changed = std::mem::take(&mut self.changed);
        if all || changed.len() > WHOLE_MAP_AT {
            Changes::All
        } else {
            Changes::Words(changed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sky::{ColumnEnvironment, WorldColumns};
    use mc_math::ChunkPos;

    /// A chunk whose biome bytes are `biome(x, z)` (chunk-local), of one stone section.
    fn load(world: &mut World, cx: i32, cz: i32, biome: impl Fn(usize, usize) -> u8) {
        let len = mc_world::expected_chunk_data_len(0b1, true, true);
        let mut payload = vec![0_u8; len];
        for cell in 0..4096 {
            payload[cell * 2] = 16;
        }
        for z in 0..16 {
            for x in 0..16 {
                payload[len - 256 + z * 16 + x] = biome(x, z);
            }
        }
        world
            .apply_chunk_data(ChunkPos::new(cx, cz), true, 0b1, &payload)
            .expect("well-formed payload");
    }

    /// Vanilla's rule from the byte, as the shader reads it.
    fn falls(cell: u8, y: i32) -> &'static str {
        match cell {
            0 => "nothing",
            _ if y >= i32::from(cell) - 1 => "snow",
            _ => "rain",
        }
    }

    #[test]
    fn the_byte_agrees_with_what_vanilla_drops_at_every_height() {
        for id in 0..=255_u8 {
            let biome = mc_data::biome(id);
            for noise in [-4.0, -1.3, 0.0, 2.2, 4.0] {
                let cell = cell(biome, noise);
                for y in 0..254 {
                    let vanilla = if !(biome.rain || biome.snow) {
                        "nothing"
                    } else if biome.snows_at(y, noise) {
                        "snow"
                    } else {
                        "rain"
                    };
                    assert_eq!(
                        falls(cell, y),
                        vanilla,
                        "{} y {y} noise {noise}",
                        biome.name
                    );
                }
            }
        }
    }

    #[test]
    fn a_desert_is_dry_ice_plains_snow_and_plains_rain() {
        let mut world = World::new();
        load(&mut world, 0, 0, |_, _| 2);
        load(&mut world, 1, 0, |_, _| 12);
        load(&mut world, -1, -1, |_, _| 1);
        let mut map = ClimateMap::new();
        map.update(&world, 8.0, 8.0, 2, 25);
        assert_eq!(map.cell_at(3, 9), 0, "desert");
        assert_eq!(map.cell_at(20, 9), 1, "ice plains");
        assert_eq!(map.cell_at(-5, -5), 255, "plains");
        // Not loaded: rain, as in a world without biomes.
        assert_eq!(map.cell_at(-5, 9), 255);
    }

    /// The map and the falling rain read the same world the same way.
    #[test]
    fn it_matches_the_columns_the_rain_is_drawn_from() {
        // Extreme Hills (3) and Cold Taiga (30) and Mesa (37) in stripes.
        let stripe = |x: usize, _z: usize| [3_u8, 30, 37, 4][x / 4];
        let mut world = World::new();
        for (cx, cz) in [(0, 0), (-3, 2), (63, -64)] {
            load(&mut world, cx, cz, stripe);
            let mut map = ClimateMap::new();
            let (x0, z0) = (cx * 16, cz * 16);
            map.update(&world, f64::from(x0), f64::from(z0), 1, 1);
            let columns = WorldColumns(&world);
            for cz in 0..4 {
                for cx in 0..4 {
                    let (x, z) = (x0 + cx * 4 + 2, z0 + cz * 4 + 2);
                    for y in [60, 90, 100, 110, 200] {
                        let want = if !columns.has_precipitation(x, z) {
                            "nothing"
                        } else if columns.snows_at(x, y, z) {
                            "snow"
                        } else {
                            "rain"
                        };
                        assert_eq!(falls(map.cell_at(x, z), y), want, "({x}, {y}, {z})");
                    }
                }
            }
        }
    }

    #[test]
    fn a_jump_reads_everything_and_near_chunks_are_read_every_time() {
        let mut world = World::new();
        for cx in -12..=12 {
            for cz in -12..=12 {
                load(&mut world, cx, cz, |_, _| 2);
            }
        }
        let desert = |map: &ClimateMap, cx: i32, cz: i32| map.cell_at(cx * 16, cz * 16) == 0;
        let mut map = ClimateMap::new();
        map.update(&world, 8.0, 8.0, 4, 10);
        for cx in -4..=4 {
            for cz in -4..=4 {
                assert!(desert(&map, cx, cz), "the first update reads ({cx}, {cz})");
            }
        }
        assert!(!desert(&map, 5, 0), "only as far as asked");
        // A step on: the new edge comes in turn. A jump: all at once.
        map.update(&world, 24.0, 8.0, 4, 10);
        assert!(!desert(&map, 5, 4));
        for _ in 0..81 {
            map.update(&world, 24.0, 8.0, 4, 10);
        }
        assert!((-4..=4).all(|cz| desert(&map, 5, cz)), "all in turn");
        map.update(&world, -120.0, 8.0, 4, 10);
        assert!((-4..=4).all(|cz| desert(&map, -12, cz)), "after a jump");
        // A chunk next to the eye that changes is noticed in the next update.
        load(&mut world, -7, 1, |_, _| 12);
        map.update(&world, -120.0, 8.0, 4, 10);
        assert_eq!(map.cell_at(-7 * 16, 16), 1);
    }

    #[test]
    fn starting_over_forgets_the_old_world_and_reads_the_new_one_at_once() {
        let mut old = World::new();
        let mut new = World::new();
        for cx in -4..=4 {
            for cz in -4..=4 {
                load(&mut old, cx, cz, |_, _| 2);
                if cx < 4 {
                    load(&mut new, cx, cz, |_, _| 12);
                }
            }
        }
        let mut map = ClimateMap::new();
        map.set_clouds(1, || vec![7]);
        map.update(&old, 8.0, 8.0, 4, 10);
        map.take_changes();
        map.start_over();
        map.update(&new, 8.0, 8.0, 4, 10);
        for cx in -4..=4 {
            for cz in -4..=4 {
                let want = if cx < 4 { 1 } else { 255 };
                assert_eq!(map.cell_at(cx * 16, cz * 16), want, "({cx}, {cz})");
            }
        }
        assert_eq!(map.words()[CLOUDS_AT], 7, "the clouds stay");
        assert_eq!(map.take_changes(), Changes::All);
    }

    #[test]
    fn rings_cover_the_square_once_nearest_first() {
        let radius = 5_i32;
        let count = ((2 * radius + 1) * (2 * radius + 1)) as usize;
        let mut seen = std::collections::HashSet::new();
        let mut last = 0;
        for i in 0..count {
            let (dx, dz) = ring_offset(i);
            let ring = dx.abs().max(dz.abs());
            assert!(ring >= last && ring <= radius, "{i}: ({dx}, {dz})");
            last = ring;
            assert!(seen.insert((dx, dz)), "{i}: ({dx}, {dz}) twice");
        }
        assert_eq!(seen.len(), count);
    }

    #[test]
    fn the_clouds_sit_behind_the_biomes_where_the_shader_looks() {
        let mut map = ClimateMap::new();
        assert_eq!(map.words().len(), WORDS);
        assert!(map.words()[CLOUDS_AT..].iter().all(|w| *w == 0), "no cloud");
        let mut mask = vec![0; crate::sky::clouds::CLOUD_MASK_WORDS];
        mask[17] = 5;
        map.set_clouds(1, || mask.clone());
        assert_eq!(map.words()[CLOUDS_AT + 17], 5);
        assert_eq!(map.words()[CLOUDS_AT - 1], u32::MAX, "the biomes stay");
        assert_eq!(map.take_changes(), Changes::All);
        map.set_clouds(1, || panic!("the same picture is not read again"));
        assert_eq!(map.take_changes(), Changes::None);
        map.set_clouds(2, Vec::new);
        assert_eq!(map.words()[CLOUDS_AT + 17], 0, "a picture without clouds");
        let constant = format!("const CLOUDS_AT: u32 = {CLOUDS_AT}u;");
        assert!(super::super::raytrace::WGSL.contains(&constant));
    }

    #[test]
    fn only_changes_are_sent_and_a_new_world_replaces_the_old_one() {
        let mut world = World::new();
        load(&mut world, 0, 0, |_, _| 2);
        let mut map = ClimateMap::new();
        assert_eq!(map.take_changes(), Changes::None);
        map.update(&world, 0.0, 0.0, 1, 9);
        assert_eq!(map.take_changes(), Changes::Words(vec![0, 64, 128, 192]));
        map.update(&world, 0.0, 0.0, 1, 9);
        assert_eq!(map.take_changes(), Changes::None, "nothing new");
        // Another world, the same chunk: the round comes back to it.
        let mut other = World::new();
        load(&mut other, 0, 0, |_, _| 1);
        map.update(&other, 0.0, 0.0, 1, 9);
        assert_eq!(map.cell_at(0, 0), 255);
        assert_eq!(map.take_changes(), Changes::Words(vec![0, 64, 128, 192]));
        // A lot at once goes as one write.
        for cx in 0..5 {
            for cz in 0..6 {
                load(&mut other, cx, cz, |_, _| 2);
            }
        }
        map.update(&other, 40.0, 40.0, 6, 169);
        assert_eq!(map.take_changes(), Changes::All);
    }
}
