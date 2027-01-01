//! `S22PacketMultiBlockChange` light on flat arrays.
//!
//! java: `NetHandlerPlayClient.handleMultiBlockChange` calls `World.setBlockState(pos, state, 3)`
//! once per entry, and every entry whose opacity or emission changes runs its own
//! `World.checkLightFor` flood fills, plus the column work of `Chunk.relightBlock` when the
//! height map moves. A server that animates a room sends thousands of such entries a tick, and
//! their light then costs several ticks.
//!
//! # Why the sequence is kept
//!
//! The light a sequence of `setBlockState` calls leaves is **not** a function of the final
//! blocks. `checkLightFor` stops spreading 17 blocks from its origin and when its queue of
//! 32,768 entries is full, its darkening pass does not pass an opaque emitter that light does
//! pass, and `Chunk.relightBlock` rewrites the cells below a partly transparent top. Each leaves
//! cells that differ from `getRawLight`, and later fills read them. Client light decides packets
//! (mushroom placement), so solving the final blocks once is not an option: it ends in other
//! light in ordinary rooms.
//!
//! So this module runs **the same reads, writes and queue entries in the same order** as
//! [`crate::light`]'s per-block path. What it saves is the cost of each step: a fill there pays
//! column, section and registry lookups for every cell, a fill here one array load. The light,
//! opacity and emission of the cells around the changed blocks are unpacked into two arrays (one
//! per channel, one `u16` per cell), the fills run on them, and the light that changed is
//! packed back before the packet's call returns.
//!
//! # Kept between packets
//!
//! A tick's changes arrive as up to thirty packets, two or more per column, and the next tick
//! touches the same room again. The unpacked cells are therefore kept, and at the start of a
//! packet every kept section is compared with the world: the grid holds the `Arc` of each
//! section it unpacked, all writers go through `Arc::make_mut`, and that cannot write in place
//! while the grid holds a reference. The same `Arc` therefore proves the same content, and
//! anything else is unpacked again. Height maps are compared by value.
//!
//! # When it runs
//!
//! The grid has costs of its own: a few milliseconds to build it, and some microseconds for each
//! packet and each section it unpacks. [`World::set_blocks_in_order`] therefore counts what light
//! costs in each column. Packets that change little light stay on the per-block path, and so does
//! everything until a server has spent as much there as a grid costs. The grid is dropped when
//! no packet has used it for a minute.

use std::sync::{Arc, OnceLock};

use mc_data::BlockState;
use mc_math::{BlockPos, ChunkPos, ChunkSectionPos};

use crate::chunk::ChunkSetOutcome;
use crate::light::{mark_dirty_block_range_into, SkyBlock};
use crate::world::multi_block_change_pos;
use crate::{Chunk, ChunkSection, World};

/// Chunk columns per horizontal axis. One packet needs up to 5x5 around its own column, so a room
/// of 10x10 columns fits without the grid moving.
const CHUNKS: i32 = 14;
/// How many columns around the packet's own a fill can read: origins lie up to one block outside
/// it (`Chunk.relightBlock`'s neighbours), and [`LightGrid::unpack_around`] rounds those to 8
/// before it adds [`REACH`].
const REACH_CHUNKS: i32 = 2;
/// How far from its origin one `checkLightFor` can read, per axis (`light::VIEW_REACH`).
const REACH: i32 = 18;
/// Cells from one z row to the next, and rows per layer. Slightly more than the 224 used, so
/// that the cells above one another do not all compete for the same cache lines.
const PITCH: usize = 227;
const ROWS: usize = 225;
/// Cells from one y layer to the next.
const LAYER: usize = PITCH * ROWS;
/// Unused layers below y = 0: a fill's queue holds cells down to y = -18.
const PAD: i32 = 32;
/// Length of one channel's array: the power of two above `LAYER * (256 + PAD)`, so that masking
/// an index ([`AT`]) both keeps it and spares the bounds check.
const CELLS: usize = 1 << 24;
const AT: usize = CELLS - 1;
const _: () = assert!(LAYER * (256 + PAD as usize) <= CELLS);
type Cells = [u16; CELLS];

// One cell of one channel.
/// Bits 0..4: the stored light.
const LIGHT: u16 = 15;
/// Bits 4..9: `max(1, opacity)`, the darkening pass' cost, with every opacity of 15 or more as
/// [`OPAQUE`].
const COST_SHIFT: u32 = 4;
const COST: u16 = 31;
const OPAQUE: u16 = 31;
/// Bits 9..13: what `getRawLight` returns before it looks at neighbours: the emission for block
/// light, 15 for sky light where `canSeeSky`.
const SOURCE_SHIFT: u32 = 9;
const SOURCE: u16 = 15;
/// An opaque emitter: light enters it at cost 1 (`World.getRawLight:2797`), while the darkening
/// pass uses its real opacity.
const OPAQUE_EMITTER: u16 = 1 << 13;
/// A cell of a resident column without a section: a light write creates the section first.
const NO_SECTION: u16 = 1 << 14;
/// An air cell without light.
const AIR: u16 = 1 << COST_SHIFT;

/// `World.lightUpdateBlockList`'s length. A full queue ends a fill early, so it is part of the
/// result.
const QUEUE: usize = 32768;
type Queue = [u64; QUEUE];

// One queue entry: the cell index in the low half, then x and z (8 bits each), y + PAD (10 bits)
// and the darkening level.
const X_AT: u32 = 32;
const Z_AT: u32 = 40;
const Y_AT: u32 = 48;
const LEVEL_AT: u32 = 58;
const NO_LEVEL: u64 = (1 << LEVEL_AT) - 1;

/// `EnumFacing.values()`: DOWN, UP, NORTH, SOUTH, WEST, EAST, as index steps.
const STEP: [usize; 6] = [
    LAYER.wrapping_neg(),
    LAYER,
    PITCH.wrapping_neg(),
    PITCH,
    1usize.wrapping_neg(),
    1,
];
/// The same six as queue-entry steps: added to an entry, they move index and coordinates.
const ENTRY_STEP: [u64; 6] = [
    ((LAYER as u64) + (1 << Y_AT)).wrapping_neg(),
    (LAYER as u64) + (1 << Y_AT),
    ((PITCH as u64) + (1 << Z_AT)).wrapping_neg(),
    (PITCH as u64) + (1 << Z_AT),
    (1u64 + (1 << X_AT)).wrapping_neg(),
    1u64 + (1 << X_AT),
];
/// The y steps of the same six.
const STEP_Y: [i32; 6] = [-1, 1, 0, 0, 0, 0];
/// `World.checkLightFor`'s push order in the spread pass (west, east, down, up, north, south) as
/// indices into the arrays above.
const SPREAD: [usize; 6] = [4, 5, 0, 1, 2, 3];
/// `EnumFacing.Plane.HORIZONTAL`: north, east, south, west.
const HORIZONTAL: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];

/// The rare arms, counted by the tests that must have been through them.
#[cfg(test)]
pub(crate) mod arms {
    use std::cell::Cell;

    /// A light write created a section.
    pub(crate) const SECTION_BY_LIGHT: usize = 0;
    /// An entry created a section above the height map.
    pub(crate) const SECTION_ABOVE: usize = 1;
    /// An entry created a section below the height map.
    pub(crate) const SECTION_BELOW: usize = 2;
    /// A fill ran near the world's floor or ceiling.
    pub(crate) const EDGE: usize = 3;
    /// A fill met the end of the queue.
    pub(crate) const FULL_QUEUE: usize = 4;
    /// A fill stopped spreading 17 blocks from its origin.
    pub(crate) const FAR: usize = 5;
    /// A column's height ended on a partly transparent block.
    pub(crate) const PARTIAL_TOP: usize = 6;
    /// Light passed an opaque emitter.
    pub(crate) const OPAQUE_EMITTER: usize = 7;
    /// A check was skipped because the area around it is not loaded.
    pub(crate) const NOT_LOADED: usize = 8;
    /// The height of a column without a section there moved.
    pub(crate) const ABSENT_HEIGHT: usize = 9;
    /// A section was still unpacked from an earlier packet.
    pub(crate) const KEPT: usize = 10;
    /// A section had changed since an earlier packet.
    pub(crate) const STALE: usize = 11;
    pub(crate) const COUNT: usize = 12;

    thread_local! {
        static SEEN: [Cell<usize>; COUNT] = const { [const { Cell::new(0) }; COUNT] };
    }

    pub(crate) fn see(arm: usize) {
        SEEN.with(|seen| seen[arm].set(seen[arm].get() + 1));
    }

    pub(crate) fn take() -> [usize; COUNT] {
        SEEN.with(|seen| std::array::from_fn(|arm| seen[arm].take()))
    }
}

/// Counts a rare arm in tests; nothing otherwise.
macro_rules! see {
    ($arm:ident) => {
        #[cfg(test)]
        arms::see(arms::$arm);
    };
}

const SKY: usize = 0;
const BLOCK: usize = 1;

/// The cell bits of one block state, without light. The source bits hold the emission.
fn state_bits(state: BlockState) -> u16 {
    let props = state.props();
    let opaque = props.light_opacity >= 15;
    let cost = if opaque {
        OPAQUE
    } else {
        u16::from(props.light_opacity.max(1))
    };
    let emission = u16::from(props.light_emission & 15);
    (cost << COST_SHIFT)
        | (emission << SOURCE_SHIFT)
        | if opaque && emission > 0 {
            OPAQUE_EMITTER
        } else {
            0
        }
}

/// [`state_bits`] by raw section value. The last entry stands for every value past the registry,
/// which reads as air (`ExtendedBlockStorage.get`).
fn state_table() -> &'static [u16; 4097] {
    static TABLE: OnceLock<Box<[u16; 4097]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = Box::new([AIR; 4097]);
        for (raw, bits) in table.iter_mut().enumerate().take(4096) {
            let state = BlockState::from_raw(raw as u16);
            if state.is_legal() {
                *bits = state_bits(state);
            }
        }
        table
    })
}

/// Whether the table above describes every state: nothing legal lies past its end, and no
/// opacity lies in `15..=30`, where "opaque" and "costs that much" would part.
#[cfg(test)]
pub(crate) fn state_table_is_complete() -> bool {
    (0..=u16::MAX).all(|raw| {
        let state = BlockState::from_raw(raw);
        !state.is_legal() || (raw < 4096 && !(15..=30).contains(&state.props().light_opacity))
    })
}

/// What the grid knows of one section.
#[derive(Debug, Clone, Default)]
enum Held {
    /// Not unpacked.
    #[default]
    Unknown,
    /// Unpacked while the column had no such section.
    Absent,
    /// Unpacked from this section. `None` after the grid let go of it for a write: its own
    /// (then the cells are up to date, and [`LightGrid::finish`] holds it again) or another
    /// (then the next packet unpacks it again).
    Present(Option<Arc<ChunkSection>>),
}

/// One chunk column of the grid.
#[derive(Debug, Clone)]
struct Column {
    resident: bool,
    heights: [i32; 256],
    held: [Held; 16],
}

impl Column {
    fn unknown() -> Self {
        Self {
            resident: false,
            heights: [0; 256],
            held: std::array::from_fn(|_| Held::Unknown),
        }
    }
}

/// The parts of [`World`] the grid reads and writes.
struct Parts<'w> {
    chunks: &'w mut mc_core::FastMap<ChunkPos, Arc<Chunk>>,
    dirty: &'w mut mc_core::FastSet<ChunkSectionPos>,
    has_sky: bool,
}

/// The unpacked cells around the last animated blocks. See the module documentation.
pub(crate) struct LightGrid {
    /// The column at the grid's low corner.
    base: ChunkPos,
    has_sky: bool,
    cells: [Box<Cells>; 2],
    columns: Vec<Column>,
    /// One flag per 8x8x8 cube: everything a fill starting in it can read is unpacked.
    ready: Vec<bool>,
    /// Per channel and section, the y layers written since the last flush.
    touched: [Vec<u16>; 2],
    /// Sections to mark for the mesher at the next flush.
    dirty: Vec<bool>,
    /// `None` while a fill uses it.
    queue: Option<Box<Queue>>,
    /// First and last column on x and z that the current packet can reach.
    span: [(i32, i32); 2],
    /// The work of this packet's fills, as [`LightGridSlot`] counts it.
    queued: u64,
    /// How many sections are unpacked.
    unpacked: u32,
}

impl std::fmt::Debug for LightGrid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LightGrid")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

const COLUMNS: usize = (CHUNKS * CHUNKS) as usize;
const SECTIONS: usize = COLUMNS * 16;
const CUBES: usize = (CHUNKS * 2 * CHUNKS * 2 * 32) as usize;

#[inline]
fn column_index(cx: i32, cz: i32) -> usize {
    (cz * CHUNKS + cx) as usize
}

/// Index of the cell at grid coordinates `x`, `z` and world height `y`.
#[inline]
fn cell(x: i32, y: i32, z: i32) -> usize {
    (y + PAD) as usize * LAYER + z as usize * PITCH + x as usize
}

#[inline]
fn entry(x: i32, y: i32, z: i32) -> u64 {
    cell(x, y, z) as u64 | (x as u64) << X_AT | (z as u64) << Z_AT | ((y + PAD) as u64) << Y_AT
}

/// Reads the cell at `at`. Within 18 blocks of the world's floor or ceiling (`EDGE`) that can be
/// a cell outside it: below, `World.getLightFor` clamps to y = 0; above, it answers the channel's
/// default. Both hold air there.
#[inline]
fn read<const EDGE: bool>(cells: &Cells, channel: usize, at: usize, y: i32) -> u16 {
    if EDGE {
        if y < PAD {
            return (cells[(at + (PAD - y) as usize * LAYER) & AT] & LIGHT) | AIR;
        }
        if y >= PAD + 256 {
            return if channel == SKY {
                AIR | 15 | (15 << SOURCE_SHIFT)
            } else {
                AIR
            };
        }
    }
    cells[at & AT]
}

/// `World.getRawLight` from a cell and the brightest of its neighbours. A cost of [`OPAQUE`]
/// exceeds any light, so an opaque cell keeps only its source. java's early returns at 14 do not
/// change the value: a neighbour gives at most 14, and a source of 14 or 15 beats that.
#[inline]
fn raw_light(cell: u16, brightest: u16) -> u16 {
    let source = (cell >> SOURCE_SHIFT) & SOURCE;
    let cost = if cell & OPAQUE_EMITTER != 0 {
        1
    } else {
        (cell >> COST_SHIFT) & COST
    };
    source.max(brightest.saturating_sub(cost))
}

/// Turns a zeroed vector into an array without a copy on the stack.
fn boxed<T: std::fmt::Debug, const N: usize>(zeroes: Vec<T>) -> Box<[T; N]> {
    zeroes
        .into_boxed_slice()
        .try_into()
        .expect("the vector has N elements")
}

impl LightGrid {
    fn new() -> Self {
        Self {
            base: ChunkPos::new(i32::MIN, i32::MIN),
            has_sky: true,
            // Zeroed by the operating system on first use: only layers near animated blocks
            // ever become resident.
            cells: [boxed(vec![0; CELLS]), boxed(vec![0; CELLS])],
            columns: vec![Column::unknown(); COLUMNS],
            ready: vec![false; CUBES],
            touched: [vec![0; SECTIONS], vec![0; SECTIONS]],
            dirty: vec![false; SECTIONS],
            queue: Some(boxed(vec![0; QUEUE])),
            span: [(0, 0); 2],
            queued: 0,
            unpacked: 0,
        }
    }

    /// Where one axis of the grid must begin so that the five columns around `pos` lie inside:
    /// where it does already, moved by as little as possible, or around `pos` if that is far off.
    /// A room up to `CHUNKS - 4` columns wide thus settles on one place, wherever it began.
    fn base_for(base: i32, pos: i32) -> i32 {
        let (low, high) = (pos - (CHUNKS - 1 - REACH_CHUNKS), pos - REACH_CHUNKS);
        if (low - CHUNKS..=high + CHUNKS).contains(&base) {
            base.clamp(low, high)
        } else {
            pos - CHUNKS / 2
        }
    }

    /// Point the grid at `pos` and bring everything unpacked that the entries' fills can read
    /// up to date.
    fn begin(&mut self, w: &Parts<'_>, pos: ChunkPos, entries: &Footprint) {
        let base = ChunkPos::new(
            Self::base_for(self.base.x, pos.x),
            Self::base_for(self.base.z, pos.z),
        );
        if self.base != base || self.has_sky != w.has_sky {
            self.base = base;
            self.has_sky = w.has_sky;
            self.columns.fill(Column::unknown());
            self.ready.fill(false);
            self.unpacked = 0;
        }
        self.span = [
            entries.columns_on((pos.x - base.x) * 16, entries.x),
            entries.columns_on((pos.z - base.z) * 16, entries.z),
        ];
        for (x, z) in self.span_columns() {
            self.refresh_column(w, x, z);
        }
    }

    /// The columns of this packet: all that its fills can read or write.
    fn span_columns(&self) -> impl Iterator<Item = (i32, i32)> {
        let [(x0, x1), (z0, z1)] = self.span;
        (z0..=z1).flat_map(move |z| (x0..=x1).map(move |x| (x, z)))
    }

    /// What a packet for `pos` would find: of the sections `around` (section heights) in the
    /// 3x3 columns about it, how many are to unpack again because they changed, and how many for
    /// the first time. If the grid has to move for it, that counts all it holds now as well.
    fn survey(
        &self,
        chunks: &mc_core::FastMap<ChunkPos, Arc<Chunk>>,
        pos: ChunkPos,
        around: std::ops::Range<usize>,
    ) -> (u64, u64) {
        if Self::base_for(self.base.x, pos.x) != self.base.x
            || Self::base_for(self.base.z, pos.z) != self.base.z
        {
            return (0, u64::from(self.unpacked) + 27);
        }
        let (mut stale, mut missing) = (0, 0);
        for z in pos.z - 1..=pos.z + 1 {
            for x in pos.x - 1..=pos.x + 1 {
                let chunk = chunks.get(&ChunkPos::new(x, z));
                let column = &self.columns[column_index(x - self.base.x, z - self.base.z)];
                for si in around.clone() {
                    match (
                        &column.held[si],
                        chunk.and_then(|c| c.sections()[si].as_ref()),
                    ) {
                        (Held::Unknown, _) => missing += 1,
                        (Held::Absent, None) => {}
                        (Held::Present(Some(held)), Some(now)) if Arc::ptr_eq(held, now) => {}
                        _ => stale += 1,
                    }
                }
            }
        }
        (stale, missing)
    }

    fn chunk<'c>(&self, w: &'c Parts<'_>, cx: i32, cz: i32) -> Option<&'c Chunk> {
        w.chunks
            .get(&ChunkPos::new(self.base.x + cx, self.base.z + cz))
            .map(Arc::as_ref)
    }

    /// Unpack again whatever changed in one column since the grid last saw it.
    fn refresh_column(&mut self, w: &Parts<'_>, cx: i32, cz: i32) {
        let chunk = self.chunk(w, cx, cz);
        let index = column_index(cx, cz);
        let column = &mut self.columns[index];
        let mut all = column.resident != chunk.is_some();
        column.resident = chunk.is_some();
        if let Some(chunk) = chunk {
            if column.heights != chunk.height_map {
                column.heights = chunk.height_map;
                all = true;
            }
        }
        for si in 0..16u8 {
            let current = chunk.and_then(|c| c.sections()[usize::from(si)].as_ref());
            let same = match (&self.columns[index].held[usize::from(si)], current) {
                (Held::Unknown, _) => continue,
                (Held::Absent, None) => true,
                (Held::Present(Some(held)), Some(current)) => Arc::ptr_eq(held, current),
                _ => false,
            };
            if all || !same {
                see!(STALE);
                self.unpack(w, cx, cz, si);
            } else {
                see!(KEPT);
            }
        }
    }

    /// Unpack one section of a column whose height map is up to date.
    fn unpack(&mut self, w: &Parts<'_>, cx: i32, cz: i32, si: u8) {
        let index = column_index(cx, cz);
        let chunk = self.chunk(w, cx, cz);
        let section = chunk.and_then(|c| c.sections()[usize::from(si)].as_ref());
        let resident = chunk.is_some();
        let column = &mut self.columns[index];
        self.unpacked += u32::from(matches!(column.held[usize::from(si)], Held::Unknown));
        column.held[usize::from(si)] = match section {
            Some(section) => Held::Present(Some(Arc::clone(section))),
            None => Held::Absent,
        };
        let heights = &column.heights;
        let table = state_table();
        let y0 = i32::from(si) * 16;
        let [sky, block] = &mut self.cells;
        for y in 0..16 {
            let wy = y0 + y;
            for z in 0..16 {
                let at = cell(cx * 16, wy, cz * 16 + z);
                let sky: &mut [u16; 16] = (&mut sky[at..at + 16]).try_into().expect("16 cells");
                let block: &mut [u16; 16] = (&mut block[at..at + 16]).try_into().expect("16 cells");
                if !resident {
                    // The provider's blank chunk: `EnumSkyBlock.defaultLightValue`, no sky
                    // access, air. No fill that starts writes here (`isAreaLoaded`).
                    *sky = [AIR | 15; 16];
                    *block = [AIR; 16];
                    continue;
                }
                let row = z as usize * 16;
                let heights: &[i32; 16] = heights[row..row + 16].try_into().expect("16 columns");
                let mut open = [0u16; 16];
                for (open, height) in open.iter_mut().zip(heights) {
                    *open = if wy >= *height { 15 } else { 0 };
                }
                let Some(section) = section else {
                    // `Chunk.getLightFor` without a section: `canSeeSky ? defaultLightValue : 0`.
                    for (sky, open) in sky.iter_mut().zip(open) {
                        *sky = AIR | NO_SECTION | (open << SOURCE_SHIFT) | open;
                    }
                    *block = [AIR | NO_SECTION; 16];
                    continue;
                };
                let (states, sky_light, block_light) = section.row(y as u8, z as u8);
                let first = states[0];
                let mut bits = [table[usize::from(first).min(4096)]; 16];
                if states.iter().any(|&state| state != first) {
                    for (bits, state) in bits.iter_mut().zip(states) {
                        *bits = table[usize::from(*state).min(4096)];
                    }
                }
                let sky_light = if w.has_sky {
                    spread_nibbles(sky_light)
                } else {
                    [0; 16]
                };
                let block_light = spread_nibbles(block_light);
                for i in 0..16 {
                    block[i] = bits[i] | block_light[i];
                    sky[i] = (bits[i] & !(SOURCE << SOURCE_SHIFT))
                        | (open[i] << SOURCE_SHIFT)
                        | sky_light[i];
                }
            }
        }
    }

    /// Unpack everything a fill that starts at `(x, y, z)` can read.
    #[inline]
    fn ensure(&mut self, w: &Parts<'_>, x: i32, y: i32, z: i32) {
        let cube = (((y >> 3) * CHUNKS * 2 + (z >> 3)) * CHUNKS * 2 + (x >> 3)) as usize;
        if !self.ready[cube] {
            self.unpack_around(w, x, y, z);
            self.ready[cube] = true;
        }
    }

    #[cold]
    fn unpack_around(&mut self, w: &Parts<'_>, x: i32, y: i32, z: i32) {
        let range = |v: i32, last: i32| {
            let low = v & !7;
            ((low - REACH) >> 4).max(0)..=((low + 7 + REACH) >> 4).min(last)
        };
        for cz in range(z, CHUNKS - 1) {
            for cx in range(x, CHUNKS - 1) {
                for si in range(y, 15) {
                    if matches!(
                        self.columns[column_index(cx, cz)].held[si as usize],
                        Held::Unknown
                    ) {
                        self.unpack(w, cx, cz, si as u8);
                    }
                }
            }
        }
    }

    // ---- World.checkLightFor --------------------------------------------------------------

    /// java: `World.isAreaLoaded(pos, 17, false)` for a `pos` inside the world's height.
    fn area_loaded(&self, x: i32, z: i32) -> bool {
        ((z - 17) >> 4..=(z + 17) >> 4).all(|cz| {
            ((x - 17) >> 4..=(x + 17) >> 4).all(|cx| self.columns[column_index(cx, cz)].resident)
        })
    }

    /// `World.checkLightFor` past its `isAreaLoaded` guard.
    #[inline]
    fn check(&mut self, w: &mut Parts<'_>, channel: usize, x: i32, y: i32, z: i32) {
        self.ensure(w, x, y, z);
        if (REACH..256 - REACH).contains(&y) {
            self.check_at::<false>(w, channel, x, y, z);
        } else {
            see!(EDGE);
            self.check_at::<true>(w, channel, x, y, z);
        }
    }

    #[inline]
    fn check_at<const EDGE: bool>(
        &mut self,
        w: &mut Parts<'_>,
        channel: usize,
        x: i32,
        y: i32,
        z: i32,
    ) {
        let cells = &*self.cells[channel];
        let at = cell(x, y, z);
        let own = cells[at];
        let mut brightest = 0;
        for (step, dy) in STEP.into_iter().zip(STEP_Y) {
            let n = read::<EDGE>(cells, channel, at.wrapping_add(step), y + PAD + dy);
            brightest = brightest.max(n & LIGHT);
        }
        let (stored, raw) = (own & LIGHT, raw_light(own, brightest));
        if stored != raw {
            self.fill::<EDGE>(w, channel, (x, y, z), stored, raw);
        }
    }

    /// The two passes of `World.checkLightFor` (`:2854-2966`), entry for entry.
    fn fill<const EDGE: bool>(
        &mut self,
        w: &mut Parts<'_>,
        channel: usize,
        origin: (i32, i32, i32),
        stored: u16,
        raw: u16,
    ) {
        let mut queue = self.queue.take().unwrap_or_else(|| boxed(vec![0; QUEUE]));
        let (x0, y0, z0) = origin;
        let (mut i, mut j) = (0usize, 1usize);
        queue[0] = entry(x0, y0, z0);
        let mut cells = &mut *self.cells[channel];
        let mut touched = &mut self.touched[channel][..];

        if raw < stored {
            queue[0] |= u64::from(stored) << LEVEL_AT;
            while i < j {
                let e = queue[i % QUEUE];
                i += 1;
                let at = (e as u32) as usize;
                let level = (e >> LEVEL_AT) as u16;
                let y = ((e >> Y_AT) & 1023) as i32;
                let own = read::<EDGE>(cells, channel, at, y);
                if own & LIGHT != level {
                    continue;
                }
                if !EDGE || (PAD..PAD + 256).contains(&y) {
                    if own & NO_SECTION != 0 {
                        self.create_section(w, e);
                        cells = &mut *self.cells[channel];
                        touched = &mut self.touched[channel][..];
                    }
                    cells[at & AT] &= !LIGHT;
                    touch(touched, e, y);
                }
                // java also stops at a distance of 17 here. Each step costs a level or more, so
                // an entry that still has a level lies less than 15 blocks from the origin.
                if level == 0 {
                    continue;
                }
                let e = e & NO_LEVEL;
                for side in 0..6 {
                    let n = read::<EDGE>(
                        cells,
                        channel,
                        at.wrapping_add(STEP[side]),
                        y + STEP_Y[side],
                    );
                    // An opaque cell's cost of 31 matches no level.
                    let cost = (n >> COST_SHIFT) & COST;
                    // Written always and kept only if it is due: which ones are is as good as
                    // random, and a wrong guess of the processor costs more than the write.
                    if j < QUEUE {
                        queue[j] = e.wrapping_add(ENTRY_STEP[side])
                            | u64::from(level.wrapping_sub(cost)) << LEVEL_AT;
                        j += usize::from((n & LIGHT) + cost == level);
                    }
                }
            }
            i = 0;
        }

        while i < j {
            let e = queue[i % QUEUE] & NO_LEVEL;
            i += 1;
            let at = (e as u32) as usize;
            let y = ((e >> Y_AT) & 1023) as i32;
            let own = read::<EDGE>(cells, channel, at, y);
            let mut around = [0u16; 6];
            let mut brightest = 0;
            for side in 0..6 {
                let n = read::<EDGE>(
                    cells,
                    channel,
                    at.wrapping_add(STEP[side]),
                    y + STEP_Y[side],
                ) & LIGHT;
                around[side] = n;
                brightest = brightest.max(n);
            }
            let (before, now) = (own & LIGHT, raw_light(own, brightest));
            if now == before {
                continue;
            }
            if !EDGE || (PAD..PAD + 256).contains(&y) {
                if own & NO_SECTION != 0 {
                    self.create_section(w, e);
                    cells = &mut *self.cells[channel];
                    touched = &mut self.touched[channel][..];
                    // The new section relit its column, and the pushes below read after it.
                    for side in 0..6 {
                        around[side] = read::<EDGE>(
                            cells,
                            channel,
                            at.wrapping_add(STEP[side]),
                            y + STEP_Y[side],
                        ) & LIGHT;
                    }
                }
                cells[at & AT] = (cells[at & AT] & !LIGHT) | now;
                touch(touched, e, y);
                if EDGE && y == PAD {
                    // The cell below y = 0 answers with this one's light, now the new one.
                    around[0] = now;
                }
            }
            if now <= before {
                continue;
            }
            if own & OPAQUE_EMITTER != 0 {
                see!(OPAQUE_EMITTER);
            }
            let distance = (((e >> X_AT) & 255) as i32 - x0).abs()
                + (y - PAD - y0).abs()
                + (((e >> Z_AT) & 255) as i32 - z0).abs();
            if distance >= 17 {
                see!(FAR);
                continue;
            }
            if j >= QUEUE - 6 {
                see!(FULL_QUEUE);
                continue;
            }
            for side in SPREAD {
                queue[j % QUEUE] = e.wrapping_add(ENTRY_STEP[side]);
                j += usize::from(around[side] < now);
            }
        }
        self.queue = Some(queue);
        self.queued += j as u64 + FILL;
    }

    /// `Chunk.setLightFor`'s missing-section arm (`:794`): `new ExtendedBlockStorage(...)`, then
    /// `generateSkylightMap()` for the whole column, before the caller's write.
    #[cold]
    fn create_section(&mut self, w: &mut Parts<'_>, e: u64) {
        see!(SECTION_BY_LIGHT);
        let (x, z) = (((e >> X_AT) & 255) as i32, ((e >> Z_AT) & 255) as i32);
        let y = ((e >> Y_AT) & 1023) as i32 - PAD;
        let (cx, cz, si) = (x >> 4, z >> 4, (y >> 4) as u8);
        // The caller's write, which marks this box even where the new section already holds the
        // value: an absent section answers with other light than one full of zeroes.
        self.mark((x - 1, y - 1, z - 1), (x + 1, y + 1, z + 1));
        self.pack_column(w, cx, cz);
        let pos = ChunkPos::new(self.base.x + cx, self.base.z + cz);
        if let Some(chunk) = w.chunks.get_mut(&pos).map(Arc::make_mut) {
            chunk.section_or_insert(si);
        }
        self.generate_skylight_map(w, cx, cz);
    }

    /// java: `Chunk.generateSkylightMap` on a column whose light is packed.
    fn generate_skylight_map(&mut self, w: &mut Parts<'_>, cx: i32, cz: i32) {
        let pos = ChunkPos::new(self.base.x + cx, self.base.z + cz);
        self.release(cx, cz);
        let Some(chunk) = w.chunks.get_mut(&pos).map(Arc::make_mut) else {
            return;
        };
        if let Some((lo, hi)) = chunk.generate_skylight_map(w.has_sky) {
            let (x, z) = (pos.x * 16, pos.z * 16);
            mark_dirty_block_range_into(w.dirty, x - 1, lo - 1, z - 1, x + 16, hi + 1, z + 16);
        }
        let index = column_index(cx, cz);
        self.columns[index].heights = chunk.height_map;
        for si in 0..16u8 {
            if !matches!(self.columns[index].held[usize::from(si)], Held::Unknown) {
                self.unpack(w, cx, cz, si);
            }
        }
    }

    /// `checkLightFor(SKY, (x, y, z))` for every `y` in `lo..=hi`, ascending. Cells at y = 256
    /// and above see the sky and hold 15, so their checks change nothing.
    fn check_sky_column(&mut self, w: &mut Parts<'_>, x: i32, z: i32, lo: i32, hi: i32) {
        if lo > hi {
            return;
        }
        if !self.area_loaded(x, z) {
            see!(NOT_LOADED);
            return;
        }
        for y in lo.max(0)..=hi.min(255) {
            self.check(w, SKY, x, y, z);
        }
    }

    // ---- World.setBlockState --------------------------------------------------------------

    /// [`World::set_block_lit`](World) on the grid. The caller knows that the column is resident
    /// and that the state differs from the stored one.
    fn set_block(&mut self, w: &mut Parts<'_>, p: BlockPos, s: BlockState) {
        let (x, z) = (p.x - self.base.x * 16, p.z - self.base.z * 16);
        let (cx, cz) = (x >> 4, z >> 4);
        let (lx, lz) = ((p.x & 15) as u8, (p.z & 15) as u8);
        self.ensure(w, x, p.y, z);
        let si = (p.y >> 4) as u8;
        if let Held::Present(held) = &mut self.columns[column_index(cx, cz)].held[usize::from(si)] {
            // So that this write happens in place.
            *held = None;
        }
        let Some(chunk) = w.chunks.get_mut(&p.chunk_pos()).map(Arc::make_mut) else {
            return;
        };
        let created = chunk.section(si).is_none();
        let ChunkSetOutcome::Changed {
            old,
            regenerate_skylight,
            relight_at,
        } = chunk.set_block_relit(lx, p.y, lz, s)
        else {
            return;
        };
        if created {
            if !regenerate_skylight {
                see!(SECTION_BELOW);
            }
            // The column had no light here to keep: the new section starts at zero.
            self.unpack(w, cx, cz, si);
            self.columns[column_index(cx, cz)].held[usize::from(si)] = Held::Present(None);
        } else {
            let at = cell(x, p.y, z);
            let bits = state_table()[usize::from(s.id).min(4096)];
            let own = &mut self.cells[BLOCK][at & AT];
            *own = bits | (*own & LIGHT);
            let own = &mut self.cells[SKY][at & AT];
            *own = (bits & !(SOURCE << SOURCE_SHIFT)) | (*own & (LIGHT | SOURCE << SOURCE_SHIFT));
        }

        let (new, old) = (s.props(), old.props());
        if regenerate_skylight {
            see!(SECTION_ABOVE);
            self.pack_column(w, cx, cz);
            self.generate_skylight_map(w, cx, cz);
            self.release(cx, cz);
        } else {
            if let Some(y) = relight_at {
                self.relight_block(w, p, x, y, z);
            }
            // java: `Chunk.setBlockState:735`, after `relightBlock` rewrote the column.
            let at = cell(x, p.y, z);
            if new.light_opacity != old.light_opacity
                && (new.light_opacity < old.light_opacity
                    || self.cells[SKY][at & AT] & LIGHT > 0
                    || self.cells[BLOCK][at & AT] & LIGHT > 0)
            {
                if let Some(chunk) = w.chunks.get_mut(&p.chunk_pos()).map(Arc::make_mut) {
                    chunk.propagate_skylight_occlusion(lx, lz);
                }
            }
        }

        // java: `World.setBlockState:366`
        if (new.light_opacity != old.light_opacity || new.light_emission != old.light_emission)
            && self.area_loaded(x, z)
        {
            if w.has_sky {
                self.check(w, SKY, x, p.y, z);
            }
            self.check(w, BLOCK, x, p.y, z);
        }
        self.mark((x - 1, p.y - 1, z - 1), (x + 1, p.y + 1, z + 1));
    }

    /// java: `Chunk.relightBlock` (`:400`), in the order of [`World::relight_block`](World).
    fn relight_block(&mut self, w: &mut Parts<'_>, p: BlockPos, x: i32, y: i32, z: i32) {
        let (lx, lz) = ((p.x & 15) as u8, (p.z & 15) as u8);
        let Some(chunk) = w.chunks.get(&p.chunk_pos()) else {
            return;
        };
        let Some((i, j)) = chunk.relight_begin(lx, y, lz) else {
            return;
        };
        if w.has_sky {
            // java: `World.markBlocksDirtyVertical`, with the height map still at its old value.
            self.check_sky_column(w, x, z, i.min(j), i.max(j));
        }
        let Some(chunk) = w.chunks.get_mut(&p.chunk_pos()).map(Arc::make_mut) else {
            return;
        };
        let before = chunk.height_value(lx, lz);
        chunk.set_height(lx, lz, j);
        self.columns[column_index(x >> 4, z >> 4)].heights
            [usize::from(lz) << 4 | usize::from(lx)] = j;
        self.move_height(w, x, z, before, j);
        if !w.has_sky {
            return;
        }
        self.descend(w, x, z, i, j);
        let (start, end) = (i.min(j), i.max(j) - 1);
        for (dx, dz) in HORIZONTAL {
            self.check_sky_column(w, x + dx, z + dz, start, end);
        }
        self.check_sky_column(w, x, z, start, end);
    }

    /// `canSeeSky` follows the height map: the cells between the two heights open or close. A
    /// cell without a section has no stored light and answers with that alone.
    fn move_height(&mut self, w: &Parts<'_>, x: i32, z: i32, before: i32, now: i32) {
        let (low, high) = (before.min(now).max(0), before.max(now).min(256));
        let open = if now < before { 15 } else { 0 };
        for si in low >> 4..(high + 15) >> 4 {
            let (lo, hi) = (low.max(si * 16), high.min(si * 16 + 16));
            let absent = self
                .chunk(w, x >> 4, z >> 4)
                .is_some_and(|c| c.sections()[si as usize].is_none());
            if absent {
                // No nibble changes there, so packing does not see it: mark the part of
                // `markBlocksDirtyVertical`'s box that lies here.
                see!(ABSENT_HEIGHT);
                self.mark((x, lo, z), (x, hi, z));
            }
            if matches!(self.held(x, lo, z), Held::Unknown) {
                // Unpacked later, from the new height map.
                continue;
            }
            for y in lo..hi {
                let own = &mut self.cells[SKY][cell(x, y, z)];
                *own = (*own & !(SOURCE << SOURCE_SHIFT)) | (open << SOURCE_SHIFT);
                if absent {
                    *own = (*own & !LIGHT) | open;
                }
            }
        }
    }

    fn held(&self, x: i32, y: i32, z: i32) -> &Held {
        &self.columns[column_index(x >> 4, z >> 4)].held[(y >> 4) as usize]
    }

    /// The sky writes of `Chunk.relightBlock` (`:427-470`), as [`Chunk::relight_finish`].
    fn descend(&mut self, w: &Parts<'_>, x: i32, z: i32, i: i32, j: i32) {
        let light = if j < i { 15 } else { 0 };
        for y in i.min(j)..i.max(j).min(256) {
            self.write_sky(w, x, y, z, light);
        }
        let mut light = 15u16;
        let mut y = j.min(256);
        while y > 0 && light > 0 {
            y -= 1;
            self.ensure(w, x, y, z);
            let cost = (self.cells[SKY][cell(x, y, z)] >> COST_SHIFT) & COST;
            if y == j - 1 && light > cost {
                see!(PARTIAL_TOP);
            }
            light = light.saturating_sub(cost);
            self.write_sky(w, x, y, z, light);
        }
    }

    /// One `ExtendedBlockStorage.setExtSkylightValue`, nothing where the section is missing.
    fn write_sky(&mut self, w: &Parts<'_>, x: i32, y: i32, z: i32, light: u16) {
        self.ensure(w, x, y, z);
        let own = &mut self.cells[SKY][cell(x, y, z)];
        if *own & NO_SECTION == 0 {
            *own = (*own & !LIGHT) | light;
            touch(&mut self.touched[SKY], entry(x, y, z), y + PAD);
        }
    }

    // ---- packing ----------------------------------------------------------------------------

    /// Mark the sections a box of blocks touches for the mesher (`markBlocksForUpdate`).
    fn mark(&mut self, low: (i32, i32, i32), high: (i32, i32, i32)) {
        for si in (low.1 >> 4).max(0)..=(high.1 >> 4).min(15) {
            for cz in low.2 >> 4..=high.2 >> 4 {
                for cx in low.0 >> 4..=high.0 >> 4 {
                    self.dirty[column_index(cx, cz) * 16 + si as usize] = true;
                }
            }
        }
    }

    /// Let go of a column's sections, so that a write to one happens in place.
    fn release(&mut self, cx: i32, cz: i32) {
        for held in &mut self.columns[column_index(cx, cz)].held {
            if let Held::Present(section) = held {
                *section = None;
            }
        }
    }

    /// Write one column's changed light back into its sections and mark what changed.
    fn pack_column(&mut self, w: &mut Parts<'_>, cx: i32, cz: i32) {
        let index = column_index(cx, cz);
        for si in 0..16usize {
            let slot = index * 16 + si;
            for channel in [SKY, BLOCK] {
                let layers = std::mem::take(&mut self.touched[channel][slot]);
                if layers != 0 && (channel == BLOCK || w.has_sky) {
                    self.pack_section(w, cx, cz, si as u8, channel, layers);
                }
            }
        }
    }

    fn pack_section(
        &mut self,
        w: &mut Parts<'_>,
        cx: i32,
        cz: i32,
        si: u8,
        channel: usize,
        layers: u16,
    ) {
        let pos = ChunkPos::new(self.base.x + cx, self.base.z + cz);
        let kind = if channel == SKY {
            SkyBlock::Sky
        } else {
            SkyBlock::Block
        };
        let Some(section) = w
            .chunks
            .get(&pos)
            .and_then(|c| c.sections()[usize::from(si)].as_ref())
        else {
            return;
        };
        // Which rows differ, before anything is written: a section whose light ends where it
        // was stays shared with the render snapshots.
        let mut changed: [(u8, u8, u64); 256] = [(0, 0, 0); 256];
        let mut count = 0;
        // One bit per neighbour (3x3x3) that a changed cell touches.
        let mut sides = 0u32;
        for y in (0..16u8).filter(|y| layers & (1 << y) != 0) {
            for z in 0..16u8 {
                let at = cell(
                    cx * 16,
                    i32::from(si) * 16 + i32::from(y),
                    cz * 16 + i32::from(z),
                );
                let now = gather_nibbles(
                    self.cells[channel][at..at + 16]
                        .try_into()
                        .expect("16 cells"),
                );
                let difference = now ^ section.light_row(kind, y, z);
                if difference == 0 {
                    continue;
                }
                changed[count] = (y, z, now);
                count += 1;
                let x_sides = 0b010
                    | u32::from(difference & 0xF != 0)
                    | u32::from(difference >> 60 != 0) << 2;
                let z_sides = 0b010 | u32::from(z == 0) | u32::from(z == 15) << 2;
                let y_sides = 0b010 | u32::from(y == 0) | u32::from(y == 15) << 2;
                for dz in (0..3).filter(|dz| z_sides & (1 << dz) != 0) {
                    for dy in (0..3).filter(|dy| y_sides & (1 << dy) != 0) {
                        sides |= x_sides << (dy * 9 + dz * 3);
                    }
                }
            }
        }
        if count == 0 {
            return;
        }
        if let Held::Present(held) = &mut self.columns[column_index(cx, cz)].held[usize::from(si)] {
            *held = None;
        }
        let Some(section) = w
            .chunks
            .get_mut(&pos)
            .map(Arc::make_mut)
            .and_then(|c| c.section_mut(si))
        else {
            return;
        };
        for &(y, z, now) in &changed[..count] {
            section.set_light_row(kind, y, z, now);
        }
        for bit in (0..27).filter(|bit| sides & (1 << bit) != 0) {
            let (dy, dz, dx) = (bit / 9 - 1, bit / 3 % 3 - 1, bit % 3 - 1);
            let sy = i32::from(si) + dy;
            if (0..16).contains(&sy) {
                w.dirty
                    .insert(ChunkSectionPos::new(pos.x + dx, sy, pos.z + dz));
            }
        }
    }

    /// End a packet: pack the light, hand over the dirty sections, hold every section again.
    fn finish(&mut self, w: &mut Parts<'_>) {
        for (cx, cz) in self.span_columns() {
            self.pack_column(w, cx, cz);
            let index = column_index(cx, cz);
            let pos = ChunkPos::new(self.base.x + cx, self.base.z + cz);
            for (si, dirty) in self.dirty[index * 16..][..16].iter_mut().enumerate() {
                if std::mem::take(dirty) {
                    w.dirty
                        .insert(ChunkSectionPos::new(pos.x, si as i32, pos.z));
                }
            }
            let mut chunk = None;
            for (si, held) in self.columns[index].held.iter_mut().enumerate() {
                if matches!(held, Held::Present(None)) {
                    let chunk = chunk.get_or_insert_with(|| w.chunks.get(&pos));
                    *held = Held::Present(chunk.and_then(|c| c.sections()[si].clone()));
                }
            }
        }
    }
}

/// Notes a light write for [`LightGrid::pack_column`]. `y` includes [`PAD`].
#[inline]
fn touch(touched: &mut [u16], e: u64, y: i32) {
    let column =
        ((e >> (Z_AT + 4)) & 15) as usize * CHUNKS as usize + ((e >> (X_AT + 4)) & 15) as usize;
    let y = (y - PAD) as usize;
    touched[column * 16 + (y >> 4)] |= 1 << (y & 15);
}

/// The sixteen nibbles of a `NibbleArray` row, one per cell.
#[inline]
fn spread_nibbles(row: u64) -> [u16; 16] {
    let bytes = row.to_le_bytes();
    let mut out = [0u16; 16];
    for (pair, byte) in out.chunks_exact_mut(2).zip(bytes) {
        pair[0] = u16::from(byte & 15);
        pair[1] = u16::from(byte >> 4);
    }
    out
}

/// The light of sixteen cells as a `NibbleArray` row.
#[inline]
fn gather_nibbles(cells: &[u16; 16]) -> u64 {
    let mut bytes = [0u8; 8];
    for (byte, pair) in bytes.iter_mut().zip(cells.chunks_exact(2)) {
        *byte = ((pair[0] & LIGHT) | (pair[1] & LIGHT) << 4) as u8;
    }
    u64::from_le_bytes(bytes)
}

/// Where the entries of a packet lie inside their column.
#[derive(Debug, Clone, Copy)]
struct Footprint {
    x: (i32, i32),
    z: (i32, i32),
}

impl Footprint {
    fn of(changes: &[(u16, BlockState)]) -> Self {
        let mut all = Self {
            x: (15, 0),
            z: (15, 0),
        };
        for &(crammed, _) in changes {
            let (x, z) = (i32::from(crammed >> 12), i32::from(crammed >> 8 & 15));
            all.x = (all.x.0.min(x), all.x.1.max(x));
            all.z = (all.z.0.min(z), all.z.1.max(z));
        }
        all
    }

    /// The grid columns on one axis that a fill from a block beside an entry can read, rounded
    /// as [`LightGrid::unpack_around`] does. `column` is where the entries' column begins.
    fn columns_on(&self, column: i32, (low, high): (i32, i32)) -> (i32, i32) {
        (
            (((column + low - 1) & !7) - REACH) >> 4,
            (((column + high + 1) | 7) + REACH) >> 4,
        )
    }
}

/// [`World`]'s grid, and how much light work the server's packets cause.
///
/// Work is counted in queue entries of `checkLightFor`: one costs about 40 ns on the per-block
/// path and a fifth of that on the grid.
#[derive(Debug, Default)]
pub(crate) struct LightGridSlot {
    grid: Option<Box<LightGrid>>,
    /// The work of all fills, ever.
    queued: u64,
    /// The work of the S22 packets of late: each tick takes an eighth away.
    recent: u64,
    /// The same for each column that had such packets.
    columns: mc_core::FastMap<ChunkPos, ColumnWork>,
    /// Ticks since the grid's last packet.
    idle: u32,
}

/// The light work of one column's S22 packets.
#[derive(Debug, Default, Clone, Copy)]
struct ColumnWork {
    recent: u64,
    /// So much work came from so many entries: what to expect of a packet by its length.
    work: u64,
    entries: u64,
}

/// Ticks without a packet after which the grid gives its memory back.
pub(crate) const REST: u32 = 1200;
/// What building the grid and unpacking the first sections into fresh memory costs, as work.
const BUILD: u64 = 131_072;
/// What unpacking one section costs.
const SECTION: u64 = 256;
/// What beginning and ending a packet on the grid costs.
const PACKET: u64 = 256;
/// What a fill costs before its first queue entry.
const FILL: u64 = 8;
/// After how many entries, or after how much work, the per-block path stops to decide again.
const SLICE: (usize, u64) = (32, 2048);

impl LightGridSlot {
    /// Counts one fill.
    #[inline]
    pub(crate) fn note_fill(&mut self, queued: usize) {
        self.queued += queued as u64 + FILL;
    }

    /// Notes what `entries` for the column at `pos` have cost since `before`.
    fn note_entries(&mut self, pos: ChunkPos, entries: usize, before: u64) {
        let work = self.queued - before;
        self.recent += work;
        let column = match self.columns.get_mut(&pos) {
            Some(column) => column,
            None if work == 0 => return,
            None => self.columns.entry(pos).or_default(),
        };
        if column.entries > 1024 {
            column.entries /= 2;
            column.work /= 2;
        }
        column.recent += work;
        column.entries += entries as u64;
        column.work += work;
    }

    /// Lets go of the section at `p` before a write past the grid, which can then happen in
    /// place. The grid unpacks that section again when it next needs it.
    fn let_go(&mut self, p: BlockPos) {
        let Some(grid) = &mut self.grid else {
            return;
        };
        let pos = p.chunk_pos();
        let (cx, cz) = (
            pos.x.wrapping_sub(grid.base.x),
            pos.z.wrapping_sub(grid.base.z),
        );
        if (0..CHUNKS).contains(&cx) && (0..CHUNKS).contains(&cz) {
            let held = &mut grid.columns[column_index(cx, cz)].held[(p.y >> 4) as usize];
            if let Held::Present(section) = held {
                *section = None;
            }
        }
    }
}

impl World {
    /// `S22PacketMultiBlockChange`'s entries in wire order, each as [`World::set_block`]. They
    /// run on the light grid where that is the cheaper way; which one it is decides about time
    /// only, because both leave the same world after every single entry.
    pub(crate) fn set_blocks_in_order(&mut self, pos: ChunkPos, changes: &[(u16, BlockState)]) {
        let mut rest = changes;
        let mut pace = 0;
        while !rest.is_empty() {
            let before = self.light_grid.queued;
            if self.light_grid_pays(pos, rest, pace) && self.set_blocks_on_light_grid(pos, rest) {
                self.light_grid.note_entries(pos, rest.len(), before);
                return;
            }
            let mut done = 0;
            while done < rest.len().min(SLICE.0) && self.light_grid.queued - before < SLICE.1 {
                let (crammed, state) = rest[done];
                let p = multi_block_change_pos(pos, crammed);
                self.light_grid.let_go(p);
                self.set_block(p, state);
                done += 1;
            }
            self.light_grid.note_entries(pos, done, before);
            pace = (self.light_grid.queued - before) / done as u64;
            rest = &rest[done..];
        }
    }

    /// Whether the grid is the cheaper way for `changes`. What they will cost is known only
    /// afterwards, so this expects what entries cost in this column before, or what the packet's
    /// entries so far did (`pace`) if that was more. The grid must save twice its own cost, and
    /// what it has to unpack for the first time must be less than the column's work of late.
    fn light_grid_pays(&self, pos: ChunkPos, changes: &[(u16, BlockState)], pace: u64) -> bool {
        let slot = &self.light_grid;
        let Some(column) = slot.columns.get(&pos) else {
            return false;
        };
        let entries = changes.len() as u64;
        let expected = (entries * pace).max(entries * column.work / column.entries.max(1));
        if expected < 2 * PACKET || self.uses_reference_light_engine() {
            return false;
        }
        let Some(section) = self.first_light_change(pos, changes) else {
            return false;
        };
        let Some(grid) = &slot.grid else {
            return slot.recent >= BUILD;
        };
        let around = section.saturating_sub(1)..(section + 2).min(16);
        let (stale, missing) = grid.survey(&self.chunks, pos, around);
        expected >= 2 * (PACKET + stale * SECTION)
            && column.recent + expected >= 2 * missing * SECTION
    }

    /// The section of the first of `changes` that changes light, if one does.
    fn first_light_change(&self, pos: ChunkPos, changes: &[(u16, BlockState)]) -> Option<usize> {
        let chunk = self.chunks.get(&pos)?;
        let changed = changes.iter().find(|&&(crammed, state)| {
            let (x, z) = ((crammed >> 12) as u8, (crammed >> 8 & 15) as u8);
            let (old, new) = (chunk.block_at(x, crammed as u8, z).props(), state.props());
            old.light_opacity != new.light_opacity || old.light_emission != new.light_emission
        })?;
        Some(usize::from(changed.0 as u8 >> 4))
    }

    fn light_grid_parts(&mut self) -> Parts<'_> {
        Parts {
            has_sky: self.has_sky_light(),
            chunks: &mut self.chunks,
            dirty: &mut self.dirty,
        }
    }

    #[cfg(test)]
    pub(crate) fn has_light_grid(&self) -> bool {
        self.light_grid.grid.is_some()
    }

    /// Once per client tick: forget old packets, and give the memory back after a while.
    pub(crate) fn rest_light_grid(&mut self) {
        let slot = &mut self.light_grid;
        slot.recent -= slot.recent.div_ceil(8);
        slot.columns.retain(|_, column| {
            column.recent -= column.recent.div_ceil(8);
            column.recent > 0
        });
        if slot.grid.is_some() {
            slot.idle += 1;
            if slot.idle > REST {
                slot.grid = None;
            }
        }
    }

    /// The entries of one `S22PacketMultiBlockChange` on the light grid: the same
    /// `World.setBlockState` calls in the same order as [`World::set_block`] per entry.
    ///
    /// Returns `false`, with nothing done, where the grid does not apply.
    pub(crate) fn set_blocks_on_light_grid(
        &mut self,
        pos: ChunkPos,
        changes: &[(u16, BlockState)],
    ) -> bool {
        // `World.isValid` cuts light at 30,000,000 blocks; the grid does not know that border.
        const LIMIT: i32 = 30_000_000 / 16 - 4;
        if !(-LIMIT..LIMIT).contains(&pos.x)
            || !(-LIMIT..LIMIT).contains(&pos.z)
            || !self.is_chunk_loaded(pos)
        {
            return false;
        }
        mc_core::profile_scope!("light.grid");
        let mut grid = self
            .light_grid
            .grid
            .take()
            .unwrap_or_else(|| Box::new(LightGrid::new()));
        grid.begin(&self.light_grid_parts(), pos, &Footprint::of(changes));
        for &(crammed, s) in changes {
            let p = multi_block_change_pos(pos, crammed);
            let old = self.block_at(p);
            if old == s {
                continue;
            }
            grid.set_block(&mut self.light_grid_parts(), p, s);
            // As `World::set_block` does once the state landed.
            if self.block_at(p) == s {
                self.reconcile_tile_entity_after_block_change(p, old, s);
            }
        }
        grid.finish(&mut self.light_grid_parts());
        self.light_grid.queued += std::mem::take(&mut grid.queued);
        self.light_grid.grid = Some(grid);
        self.light_grid.idle = 0;
        true
    }
}
