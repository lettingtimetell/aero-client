//! Differential tests of [`crate::light_grid`]: an `S22PacketMultiBlockChange` on the grid
//! against the same entries through [`World::set_block`], one at a time, as
//! `NetHandlerPlayClient.handleMultiBlockChange` applies them.
//!
//! After every packet the two worlds must hold the same sections, blocks, light, height maps,
//! gap flags and tile entities, and the grid's world must have marked every section whose blocks
//! or light changed, and none that the per-entry path does not mark.

use std::collections::BTreeSet;
use std::sync::Arc;

use mc_data::{BlockId, BlockState};
use mc_math::{BlockPos, ChunkPos, ChunkSectionPos};

use crate::light_equivalence::{first_difference, island_world, palette, void_world, Rng};
use crate::light_grid::{arms, state_table_is_complete, REST};
use crate::{SkyBlock, World};

const STONE: u8 = 1;
const LEAVES: u8 = 3;
const WATER: u8 = 4;
const GLOWSTONE: u8 = 5;
const TORCH: u8 = 6;
const LIT_ORE: u8 = 12;

/// [`palette`] and an opaque emitter that is dimmer than 14, whose own light a neighbour can beat.
fn block(i: u8) -> BlockState {
    if i == LIT_ORE {
        BlockState::new(BlockId(74), 0)
    } else {
        palette(i)
    }
}

/// The block and the light a mesh reads, sections or not. No mesh reads sky light in a dimension
/// without a sky (`World.getLightFromNeighborsFor:641`).
fn seen(w: &World, p: BlockPos) -> (BlockState, u8, u8) {
    let sky = if w.has_sky_light() {
        w.light_for(SkyBlock::Sky, p)
    } else {
        0
    };
    (w.block_at(p), sky, w.light_for(SkyBlock::Block, p))
}

/// The entries as `S22PacketMultiBlockChange` packs them.
fn crammed(entries: &[(BlockPos, BlockState)]) -> Vec<(u16, BlockState)> {
    entries
        .iter()
        .map(|&(p, s)| (((p.x & 15) << 12 | (p.z & 15) << 8 | p.y) as u16, s))
        .collect()
}

/// Two copies of one world: one takes the per-entry path, one the grid.
struct Pair {
    one_by_one: World,
    grid: World,
    packets: usize,
}

impl Pair {
    fn new(base: &World) -> Self {
        Self {
            one_by_one: base.render_snapshot(),
            grid: base.render_snapshot(),
            packets: 0,
        }
    }

    /// The same edit to both worlds, outside any packet.
    fn both(&mut self, edit: impl Fn(&mut World)) {
        edit(&mut self.one_by_one);
        edit(&mut self.grid);
        self.assert_same("an edit between packets");
        self.one_by_one.drain_dirty_sections();
        self.grid.drain_dirty_sections();
    }

    /// One packet: every entry must lie in the column of the first.
    fn packet(&mut self, entries: &[(BlockPos, BlockState)]) {
        let Some(&(first, _)) = entries.first() else {
            return;
        };
        let column = first.chunk_pos();
        assert!(entries.iter().all(|(p, _)| p.chunk_pos() == column));
        self.packets += 1;
        let before = self.one_by_one.render_snapshot();
        for &(p, s) in entries {
            self.one_by_one.set_block(p, s);
        }
        let on_grid = self
            .grid
            .set_blocks_on_light_grid(column, &crammed(entries));
        assert_eq!(on_grid, before.is_chunk_loaded(column));
        if !on_grid {
            for &(p, s) in entries {
                self.grid.set_block(p, s);
            }
        }
        let context = format!("packet {} ({} entries)", self.packets, entries.len());
        self.assert_same(&context);
        self.assert_dirty(&before, column, &context);
    }

    /// One packet through the door the client uses.
    fn apply(&mut self, entries: &[(BlockPos, BlockState)]) {
        let column = entries[0].0.chunk_pos();
        self.packets += 1;
        let before = self.one_by_one.render_snapshot();
        for &(p, s) in entries {
            self.one_by_one.set_block(p, s);
        }
        self.grid
            .apply_multi_block_change(column, &crammed(entries));
        let context = format!("packet {} ({} entries)", self.packets, entries.len());
        self.assert_same(&context);
        self.assert_dirty(&before, column, &context);
    }

    /// `entries` as a server sends them: one packet per column, in the order the columns come up.
    fn packets(&mut self, entries: &[(BlockPos, BlockState)]) {
        let mut columns: Vec<ChunkPos> = Vec::new();
        for (p, _) in entries {
            if !columns.contains(&p.chunk_pos()) {
                columns.push(p.chunk_pos());
            }
        }
        for column in columns {
            let own: Vec<_> = entries
                .iter()
                .copied()
                .filter(|(p, _)| p.chunk_pos() == column)
                .collect();
            self.packet(&own);
        }
    }

    fn assert_same(&self, context: &str) {
        let (a, b) = (&self.one_by_one, &self.grid);
        assert_eq!(a.chunks.len(), b.chunks.len(), "{context}: residency");
        let same = a
            .chunks
            .iter()
            .all(|(pos, column)| b.chunks.get(pos).is_some_and(|c| column.same_storage(c)));
        assert!(same, "{context}: {}", first_difference(a, b));
        assert_eq!(
            a.tile_entity_count(),
            b.tile_entity_count(),
            "{context}: tile entities"
        );
        assert!(
            a.tile_entities().all(|(p, _)| b.tile_entity(p).is_some()),
            "{context}: tile entity positions"
        );
    }

    /// The grid marks nothing that the entries one by one leave alone, and where they mark a
    /// section that a changed cell touches, it does so too.
    fn assert_dirty(&mut self, before: &World, column: ChunkPos, context: &str) {
        let marked: BTreeSet<ChunkSectionPos> = self.grid.drain_dirty_sections();
        let allowed: BTreeSet<ChunkSectionPos> = self.one_by_one.drain_dirty_sections();
        for section in &marked {
            assert!(
                allowed.contains(section),
                "{context}: {section:?} is marked, and one by one it is not"
            );
        }
        for missing in allowed.difference(&marked) {
            assert!(
                !changed_near(before, &self.grid, *missing),
                "{context}: {missing:?} is not marked"
            );
        }
        assert!(marked.iter().all(|s| (s.x - column.x).abs() <= 3));
    }
}

/// Whether a cell of a section, or one that touches it, looks different in the two worlds.
fn changed_near(before: &World, after: &World, section: ChunkSectionPos) -> bool {
    let (x, y, z) = (section.x * 16, section.y * 16, section.z * 16);
    let same = |x: i32, y: i32, z: i32| {
        if !(0..16).contains(&y) {
            return true;
        }
        let pos = ChunkPos::new(x, z);
        match (before.chunk(pos), after.chunk(pos)) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                match (&a.sections()[y as usize], &b.sections()[y as usize]) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    // Whether an absent section is bright depends on the height map.
                    _ => false,
                }
            }
            _ => false,
        }
    };
    let around = |v: i32| v - 1..=v + 1;
    if around(section.x)
        .all(|x| around(section.y).all(|y| around(section.z).all(|z| same(x, y, z))))
    {
        return false;
    }
    (x - 1..=x + 16).any(|x| {
        (y - 1..=y + 16).any(|y| {
            (z - 1..=z + 16).any(|z| {
                let p = BlockPos::new(x, y, z);
                seen(before, p) != seen(after, p)
            })
        })
    })
}

/// A closed box of blocks around the origin with lamps, openings, and pockets behind its walls.
fn room(seed: u64, floor: i32) -> World {
    let mut w = void_world(3);
    let mut rng = Rng::new(seed);
    let height = rng.range(6, 26);
    let mut changes = Vec::new();
    for x in -14..30 {
        for z in -14..30 {
            let wall = !(-11..=26).contains(&x) || !(-11..=26).contains(&z);
            for y in floor..=floor + height {
                let solid = wall || y == floor || y == floor + height;
                let odds = rng.next() % 400;
                let state = match odds {
                    0..=3 => block(GLOWSTONE),
                    4..=6 => block(TORCH),
                    7..=9 => block(LEAVES),
                    10..=13 => block(WATER),
                    14 => block(LIT_ORE),
                    15..=40 if solid => BlockState::AIR,
                    _ if solid => block(STONE),
                    41..=48 => block(STONE),
                    _ => continue,
                };
                changes.push((BlockPos::new(x, y.clamp(0, 255), z), state));
            }
        }
    }
    w.apply_block_changes(&changes);
    // Shafts through the ceiling, so that sky light comes in from the side.
    for _ in 0..rng.range(0, 6) {
        let (x0, z0) = (rng.range(-10, 22), rng.range(-10, 22));
        for x in x0..x0 + rng.range(1, 7) {
            for z in z0..z0 + rng.range(1, 7) {
                w.set_block(
                    BlockPos::new(x, (floor + height).min(255), z),
                    BlockState::AIR,
                );
            }
        }
    }
    w.drain_dirty_sections();
    w
}

/// Light where no lamp is, as a server may send it.
fn noise(w: &mut World, seed: u64, cells: usize, y: std::ops::Range<i32>) {
    let mut rng = Rng::new(seed);
    for _ in 0..cells {
        let p = BlockPos::new(
            rng.range(-20, 36),
            rng.range(y.start, y.end),
            rng.range(-20, 36),
        );
        let kind = if rng.next() & 1 == 0 {
            SkyBlock::Sky
        } else {
            SkyBlock::Block
        };
        if w.chunk(p.chunk_pos())
            .is_some_and(|c| c.section((p.y >> 4) as u8).is_some())
        {
            w.set_light_for(kind, p, (rng.next() % 16) as u8);
        }
    }
    w.drain_dirty_sections();
}

fn ball(centre: (i32, i32, i32), radius: i32) -> Vec<BlockPos> {
    let (cx, cy, cz) = centre;
    let mut cells = Vec::new();
    for y in (cy - radius).max(0)..=(cy + radius).min(255) {
        for x in cx - radius..=cx + radius {
            for z in cz - radius..=cz + radius {
                let (dx, dy, dz) = (x - cx, y - cy, z - cz);
                if dx * dx + dy * dy + dz * dz <= radius * radius {
                    cells.push(BlockPos::new(x, y, z));
                }
            }
        }
    }
    cells
}

/// One tick of an animation around `floor`: what a server would send as S22 packets.
fn tick(rng: &mut Rng, floor: i32) -> Vec<(BlockPos, BlockState)> {
    let y0 = floor.clamp(0, 255);
    let mut out = Vec::new();
    let any = |rng: &mut Rng| block((rng.next() % 13) as u8);
    let at = |rng: &mut Rng| {
        BlockPos::new(
            rng.range(-12, 28),
            (floor + rng.range(-3, 28)).clamp(0, 255),
            rng.range(-12, 28),
        )
    };
    match rng.next() % 6 {
        // A ball that rolls one block: solid cells first, then the ones it left.
        0 | 1 => {
            let radius = rng.range(2, 6);
            let centre = (rng.range(-6, 22), y0 + rng.range(1, 20), rng.range(-6, 22));
            let state = any(rng);
            let now = ball((centre.0 + 1, centre.1, centre.2), radius);
            out.extend(now.iter().map(|&p| (p, state)));
            out.extend(
                ball(centre, radius)
                    .into_iter()
                    .filter(|p| !now.contains(p))
                    .map(|p| (p, BlockState::AIR)),
            );
        }
        // A slab of ceiling or floor that comes or goes, in either order of height.
        2 | 3 => {
            let low = at(rng);
            let state = if rng.next() & 1 == 0 {
                BlockState::AIR
            } else {
                any(rng)
            };
            let (sx, sy, sz) = (rng.range(1, 10), rng.range(1, 4), rng.range(1, 10));
            for y in 0..sy {
                for x in 0..sx {
                    for z in 0..sz {
                        let p = BlockPos::new(low.x + x, (low.y + y).min(255), low.z + z);
                        out.push((p, state));
                    }
                }
            }
            if rng.next() & 1 == 0 {
                out.reverse();
            }
        }
        // Whole columns, with the same positions more than once.
        4 => {
            for _ in 0..rng.range(1, 6) {
                let p = at(rng);
                let state = any(rng);
                for y in (floor - 2).max(0)..=p.y {
                    out.push((BlockPos::new(p.x, y, p.z), state));
                }
                out.push((p, BlockState::AIR));
                out.push((p, any(rng)));
            }
        }
        // Anything anywhere.
        _ => {
            for _ in 0..rng.range(1, 60) {
                let state = any(rng);
                out.push((at(rng), state));
            }
        }
    }
    out
}

/// Runs a few ticks of animation over `base`, with ordinary edits in between.
fn animate(base: &World, seed: u64, floor: i32, ticks: usize) {
    let mut rng = Rng::new(seed ^ 0x5bd1_e995);
    let mut pair = Pair::new(base);
    for _ in 0..ticks {
        let entries = tick(&mut rng, floor);
        pair.packets(&entries);
        match rng.next() % 5 {
            0 => {
                let p = BlockPos::new(
                    rng.range(-12, 28),
                    (floor + rng.range(0, 20)).clamp(0, 255),
                    rng.range(-12, 28),
                );
                let state = block((rng.next() % 13) as u8);
                pair.both(|w| w.set_block(p, state));
            }
            1 => pair.both(|w| {
                w.tick_chunk_light(10);
            }),
            2 => {
                let seed = rng.next();
                pair.both(|w| noise(w, seed, 12, floor.max(0)..(floor + 20).min(256)));
            }
            _ => {}
        }
    }
}

#[test]
fn every_block_state_fits_a_cell() {
    assert!(state_table_is_complete());
}

#[test]
fn rooms_match_the_entries_one_by_one() {
    for seed in 0..14 {
        animate(&room(seed, 60), seed, 60, 5);
    }
}

#[test]
fn rooms_with_light_without_a_lamp_match() {
    for seed in 100..108 {
        let mut base = room(seed, 40);
        noise(&mut base, seed, 400, 40..70);
        animate(&base, seed, 40, 5);
    }
}

#[test]
fn islands_over_the_void_match() {
    for seed in 200..212 {
        animate(&island_world(seed, 4), seed, 44, 5);
    }
}

#[test]
fn the_floor_and_the_ceiling_of_the_world_match() {
    for seed in 300..305 {
        animate(&room(seed, 0), seed, 0, 5);
        animate(&room(seed, 236), seed, 236, 5);
    }
}

#[test]
fn unloaded_neighbours_and_dimensions_without_a_sky_match() {
    for seed in 400..405 {
        let mut base = room(seed, 60);
        let mut rng = Rng::new(seed);
        for _ in 0..3 {
            base.unload_chunk(ChunkPos::new(rng.range(-2, 3), rng.range(-2, 3)));
        }
        base.drain_dirty_sections();
        animate(&base, seed, 60, 5);
        let mut dark = room(seed, 60);
        dark.set_has_sky_light(false);
        animate(&dark, seed, 60, 4);
    }
}

/// A column that opens or closes by many blocks beside a deep, dark pocket: fills stop 17 blocks
/// from their origin there, and vanilla leaves cells too dark for good.
#[test]
fn long_shafts_beside_deep_pockets_match() {
    let mut base = void_world(3);
    let mut solid = Vec::new();
    for x in -20..34 {
        for z in -20..34 {
            for y in 30..90 {
                let shaft = (0..3).contains(&x) && (0..3).contains(&z);
                let pocket = z == 1 && (3..24).contains(&x) && y % 7 == 0;
                if !shaft && !pocket {
                    solid.push((BlockPos::new(x, y, z), block(STONE)));
                }
            }
        }
    }
    base.apply_block_changes(&solid);
    base.drain_dirty_sections();
    let mut pair = Pair::new(&base);
    let lid = |s: BlockState| -> Vec<_> {
        (0..9)
            .map(|i| (BlockPos::new(i % 3, 88, i / 3), s))
            .collect()
    };
    for state in [STONE, 0, LEAVES, WATER, 0, GLOWSTONE, STONE, 0] {
        pair.packets(&lid(block(state)));
    }
    assert!(arms::take()[arms::FAR] > 0);
}

/// [`World::apply_multi_block_change`] as a whole: it starts on the per-entry path, builds the grid
/// in the middle of a packet once light has cost enough, leaves small packets on the per-entry
/// path, and gives the grid back after a while. The world is the same after every packet.
#[test]
fn the_change_to_the_grid_and_back_leaves_the_same_world() {
    let mut pair = Pair::new(&room(9, 60));
    let mut rng = Rng::new(9);
    let slab = |state: BlockState| -> Vec<_> {
        (0..256)
            .map(|i| (BlockPos::new(i & 15, 64, i >> 4), state))
            .collect()
    };
    pair.apply(&slab(block(STONE))[..2]);
    assert!(!pair.grid.has_light_grid(), "two blocks are not worth it");
    let mut built = 0;
    for round in 0..6 {
        let state = if round % 2 == 0 {
            block(GLOWSTONE)
        } else {
            BlockState::AIR
        };
        let had = pair.grid.has_light_grid();
        pair.apply(&slab(state));
        built += usize::from(!had && pair.grid.has_light_grid());
        // Small and neutral packets, and edits beside the packets, between the big ones.
        let p = BlockPos::new(rng.range(0, 16), 66, rng.range(0, 16));
        pair.apply(&[(p, block(LEAVES))]);
        pair.apply(&[(p, block(STONE)), (p, BlockState::AIR)]);
        pair.both(|w| w.set_block(p.up(), block(TORCH)));
        pair.both(|w| {
            w.tick_chunk_light(10);
        });
    }
    assert_eq!(built, 1, "built once, and kept");
    assert!(arms::take()[arms::STALE] > 0);
    for _ in 0..=REST {
        pair.one_by_one.tick_chunk_gap_light();
        pair.grid.tick_chunk_gap_light();
    }
    pair.assert_same("a quiet while");
    assert!(!pair.grid.has_light_grid(), "dropped");
    pair.apply(&slab(block(STONE))[..2]);
    assert!(!pair.grid.has_light_grid(), "and the old work is forgotten");
}

/// A column that is sent again with a roof has no more sections below that than before, but they
/// are dark now: the height map alone tells the grid.
#[test]
fn a_new_height_over_absent_sections_is_seen() {
    // Sixteen layers of stone at y = 192, without light.
    let mut roof = vec![0; crate::expected_chunk_data_len(1 << 12, true, true)];
    for state in roof[..8192].chunks_exact_mut(2) {
        state[0] = 1 << 4;
    }
    let mut pair = Pair::new(&void_world(3));
    let pos = ChunkPos::new(0, 0);
    let p = BlockPos::new(8, 64, 8);
    // Glass changes no light, so the sections around it are unpacked and stay absent.
    let glass = BlockState::new(BlockId(20), 0);
    for _ in 0..2 {
        pair.packet(&[(p, glass)]);
        pair.both(|w| {
            w.apply_chunk_data(pos, true, 1 << 12, &roof)
                .expect("a column")
        });
        pair.packet(&[(p, block(STONE)), (p, BlockState::AIR)]);
        pair.both(|w| w.load_empty_chunk(pos));
    }
}

/// The reference engine and the debug world type never use the grid.
#[test]
fn the_reference_engine_stays_on_its_path() {
    let mut reference = room(5, 60);
    reference.set_reference_light_engine(true);
    let mut debug = room(5, 60);
    debug.set_dimension_and_level_type(0, "debug_all_block_states");
    assert!(debug.is_debug_world());
    for mut world in [reference, debug] {
        let changes: Vec<_> = (0..256u16)
            .map(|i| (i << 8 | 64, block(GLOWSTONE)))
            .collect();
        for _ in 0..8 {
            world.apply_multi_block_change(ChunkPos::new(0, 0), &changes);
            let air: Vec<_> = changes.iter().map(|c| (c.0, BlockState::AIR)).collect();
            world.apply_multi_block_change(ChunkPos::new(0, 0), &air);
        }
        assert!(!world.has_light_grid());
    }
}

/// Lamps that a server sent without their light: the first fill nearby finds one after another,
/// lights the same cells again and again, and ends early because `lightUpdateBlockList` is full.
#[test]
fn a_full_light_queue_ends_the_same_way() {
    let mut full = 0;
    for seed in 600..606 {
        let mut base = void_world(3);
        let mut rng = Rng::new(seed);
        let mut changes: Vec<_> = (0..1024)
            .map(|i| BlockPos::new((i & 31) - 8, 120, (i >> 5) - 8))
            .map(|p| (p, block(STONE)))
            .collect();
        for _ in 0..260 {
            let p = BlockPos::new(rng.range(-10, 26), rng.range(74, 106), rng.range(-10, 26));
            changes.push((p, block([TORCH, 10, GLOWSTONE][(rng.next() % 3) as usize])));
        }
        base.apply_block_changes(&changes);
        for y in 70..112 {
            for x in -14..30 {
                for z in -14..30 {
                    base.set_light_for(SkyBlock::Block, BlockPos::new(x, y, z), 0);
                }
            }
        }
        base.drain_dirty_sections();
        arms::take();
        let mut pair = Pair::new(&base);
        for state in [block(GLOWSTONE), BlockState::AIR, block(TORCH)] {
            pair.packet(&[(BlockPos::new(8, 90, 8), state)]);
        }
        full += arms::take()[arms::FULL_QUEUE];
    }
    assert!(full > 0);
}

/// Entries that create a section, above the height map and below a roof.
#[test]
fn sections_that_entries_create_match() {
    for seed in 500..510 {
        let mut pair = Pair::new(&room(seed, 100));
        let mut rng = Rng::new(seed);
        for _ in 0..12 {
            let (x, z) = (rng.range(-12, 28), rng.range(-12, 28));
            let y = if rng.next() & 1 == 0 {
                rng.range(20, 90)
            } else {
                rng.range(150, 250)
            };
            let state = block([STONE, LEAVES, GLOWSTONE, TORCH][(rng.next() % 4) as usize]);
            let entries: Vec<_> = (0..rng.range(1, 6))
                .map(|i| (BlockPos::new(x, y + i, z), state))
                .collect();
            pair.packet(&entries);
        }
    }
    let seen = arms::take();
    assert!(seen[arms::SECTION_ABOVE] > 0 && seen[arms::SECTION_BELOW] > 0);
}

/// Every arm that differs from a plain fill is taken by the worlds above.
#[test]
fn the_rare_arms_are_covered() {
    arms::take();
    let mut seen = [0; arms::COUNT];
    let mut add = |what: &mut dyn FnMut()| {
        what();
        for (total, now) in seen.iter_mut().zip(arms::take()) {
            *total += now;
        }
    };
    add(&mut || (0..6).for_each(|s| animate(&room(s, 60), s, 60, 5)));
    add(&mut || (200..206).for_each(|s| animate(&island_world(s, 4), s, 44, 5)));
    add(&mut || (300..303).for_each(|s| animate(&room(s, 0), s, 0, 5)));
    add(&mut || {
        let mut base = room(400, 60);
        base.unload_chunk(ChunkPos::new(1, 1));
        base.drain_dirty_sections();
        animate(&base, 400, 60, 5);
    });
    for arm in [
        arms::SECTION_BY_LIGHT,
        arms::EDGE,
        arms::PARTIAL_TOP,
        arms::OPAQUE_EMITTER,
        arms::NOT_LOADED,
        arms::ABSENT_HEIGHT,
        arms::KEPT,
        arms::STALE,
    ] {
        assert!(seen[arm] > 0, "arm {arm} was never taken: {seen:?}");
    }
}
