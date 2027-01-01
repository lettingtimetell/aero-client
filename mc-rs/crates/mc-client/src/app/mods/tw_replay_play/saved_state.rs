//! Saved states in full recordings, so a seek far into a long replay starts near its target.
//!
//! # Before
//!
//! A seek applies every record from the start of the file to its target (checkpoints only help
//! once a viewer has played or sought past a point): opening an hour-long replay and clicking
//! near its end re-applied the whole hour.
//!
//! # Saved states
//!
//! While a full recording is written, its records also go through the fold a clip's state is
//! built with ([`super::clip_state`]), on the replay writer's state thread
//! ([`mc_replay::StateSaver`], never the game thread). Every [`interval`] of replay time, right
//! after a tick record, the fold's state at that moment goes into the file as one more client
//! record ([`KIND_SAVED`]). A state names the records it is made of by their place in the file
//! instead of copying them ([`Item::Ref`]; a chunk column is the file's own chunk packet, or one
//! column of its chunk bulk, [`Item::Column`]), so it costs a few kilobytes. It holds in full only
//! what the fold writes itself: entity spawns moved to where the entity is, the blocks an
//! explosion cleared, the recording's clock between records, the last tick's player record, the
//! session, the recorded inventory and screen.
//!
//! # Seeking
//!
//! A replay indexes its saved states when it opens ([`SavedStates::index`]). A viewer's seek
//! (`Client::replay_seek`) starts from the last state cut at or before its target when that skips
//! at least [`JUMP_MARGIN_TICKS`] past where it would start otherwise (the world as it is, a
//! checkpoint, or the first record): the old world goes as in a rebuild, the state's items are
//! applied in order through the same code as the file's records, and the seek applies the
//! records after the cut up to the target.
//!
//! A state is a clip's state: it holds everything a viewer reads as game state (the world, the
//! entities with their equipment and metadata, the player, the inventory, the effects, the
//! scoreboard, the tab list, the titles, the chat), but not what only the client simulates
//! (particles, the walk animation's phase, texture animations, an entity still gliding to where
//! the server put it, an item the player is using; the clip state's docs list it all). So the
//! world after a jump is **approximate** ([`SavedStates::approximate`]): no checkpoint is taken
//! from it, and an exact seek (`Client::replay_render_at`, which exports and tests use, and
//! `Client::replay_seek_exact`) first goes back to an exact checkpoint or the first record. A
//! seek that restores an exact checkpoint, or rebuilds, makes it exact again.
//!
//! # Compatibility
//!
//! A build that does not know [`KIND_SAVED`] skips the records (playback's `Work::Nothing`), so a
//! file with saved states plays and seeks there exactly as one without. Nothing else in the file
//! changes: no format version moves. A file without saved states (every one recorded before
//! them, and every clip) seeks exactly as before.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use mc_protocol::chunk::ChunkBulkColumn;
use mc_protocol::play::S2CPlay;
use mc_replay::{
    Reader, RecordRef, RecordStore, ReplayKind, ReplayMeta, ReplayTime, StateSaver, StreamId,
    Writer, WriterOptions,
};

use super::super::super::Client;
use super::clip_state::{Fold, StateOp};
use super::codec::{TickPos, TickRecord, KIND_SUB_TICK, KIND_TICK};
use super::{decode_packet, sub_tick, Work};

/// The saved-state record (`StreamId::Client(9)`).
pub(crate) const KIND_SAVED: u8 = 9;
/// The layout this build writes and reads.
const LAYOUT: u8 = 1;

const TAG_REF: u8 = 0;
const TAG_COLUMN: u8 = 1;
const TAG_PACKET: u8 = 2;
const TAG_CLIENT: u8 = 3;
const TAG_CLOCK: u8 = 4;

/// The replay time between two saved states (µs): `MC_REPLAY_STATE_INTERVAL_S` seconds when
/// set (at least 1), otherwise the default. Read once.
pub(crate) fn interval() -> ReplayTime {
    static INTERVAL: std::sync::OnceLock<ReplayTime> = std::sync::OnceLock::new();
    *INTERVAL.get_or_init(|| {
        std::env::var("MC_REPLAY_STATE_INTERVAL_S")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map_or(DEFAULT_INTERVAL, |seconds| seconds.max(1) * 1_000_000)
    })
}

/// See [`interval`].
pub(crate) const DEFAULT_INTERVAL: ReplayTime = 60_000_000;

/// Whether recordings get saved states. `MC_REPLAY_STATES=0` writes them as before (a safety
/// valve, and the A/B switch for measurements). Read once.
pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MC_REPLAY_STATES").map_or(true, |value| value != "0"))
}

/// One step of a saved state, applied in order.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Item {
    /// The file's record at this place (a packet), applied as it is.
    Ref(u64),
    /// One column of the chunk bulk at this place, applied as that column's full chunk packet.
    Column(u64, u16),
    /// A packet the state wrote itself.
    Packet(Vec<u8>),
    /// A client record the state wrote itself (its kind and bytes).
    Client(u8, Vec<u8>),
    /// The recording's clock between records (a clip state's `StateOp::Clock`).
    Clock {
        client_tick: Option<u64>,
        ticks_run: u64,
        time: i64,
    },
}

/// Where a saved state was cut: right after this tick record (or the
/// last sub-tick record of a world tick in the 60 TPS mode, which stands where a 20 Hz tick
/// would: `TickPos::whole(ticks)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cut {
    /// The tick record's place in the file (records counted from 0).
    pub(crate) record: u64,
    /// Its client tick.
    pub(crate) ticks: u64,
    /// Its time.
    pub(crate) time: ReplayTime,
}

/// A saved state's bytes: the layout, the cut, the item count, then the items. Places and clocks
/// are written as the difference from the item before, so most take a byte or two.
pub(crate) fn encode(cut: Cut, items: &[Item]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + items.len() * 3);
    out.push(LAYOUT);
    put_varint(&mut out, cut.record);
    put_varint(&mut out, cut.ticks);
    put_varint(&mut out, cut.time);
    put_varint(&mut out, items.len() as u64);
    let mut deltas = Deltas::default();
    for item in items {
        match item {
            Item::Ref(record) => {
                out.push(TAG_REF);
                put_svarint(&mut out, deltas.record(*record));
            }
            Item::Column(record, column) => {
                out.push(TAG_COLUMN);
                put_svarint(&mut out, deltas.record(*record));
                put_varint(&mut out, u64::from(*column));
            }
            Item::Packet(bytes) => {
                out.push(TAG_PACKET);
                put_varint(&mut out, bytes.len() as u64);
                out.extend_from_slice(bytes);
            }
            Item::Client(kind, bytes) => {
                out.push(TAG_CLIENT);
                out.push(*kind);
                put_varint(&mut out, bytes.len() as u64);
                out.extend_from_slice(bytes);
            }
            Item::Clock {
                client_tick,
                ticks_run,
                time,
            } => {
                out.push(TAG_CLOCK);
                put_varint(&mut out, *ticks_run);
                // 0: before the first tick; otherwise the counter plus one.
                let code = client_tick.map_or(0, |tick| tick.saturating_add(1));
                put_svarint(&mut out, code.wrapping_sub(deltas.tick_code) as i64);
                put_svarint(&mut out, time.wrapping_sub(deltas.time));
                (deltas.tick_code, deltas.time) = (code, *time);
            }
        }
    }
    out
}

/// A saved state's cut, read without its items (what a replay indexes when it opens). `None` for
/// a layout this build does not read, or damage.
pub(crate) fn decode_cut(payload: &[u8]) -> Option<Cut> {
    let mut bytes = Bytes {
        bytes: payload,
        at: 0,
    };
    (bytes.u8()? == LAYOUT).then_some(())?;
    Some(Cut {
        record: bytes.varint()?,
        ticks: bytes.varint()?,
        time: bytes.varint()?,
    })
}

/// A saved state's items, in order. Yields `Err(())` once at damage (and nothing after it).
pub(crate) fn items(payload: &[u8]) -> Option<Items<'_>> {
    let mut bytes = Bytes {
        bytes: payload,
        at: 0,
    };
    (bytes.u8()? == LAYOUT).then_some(())?;
    for _ in 0..3 {
        bytes.varint()?;
    }
    let left = bytes.varint()?;
    Some(Items {
        bytes,
        left,
        deltas: Deltas::default(),
    })
}

/// See [`items`].
pub(crate) struct Items<'a> {
    bytes: Bytes<'a>,
    left: u64,
    deltas: Deltas,
}

impl Iterator for Items<'_> {
    type Item = Result<Item, ()>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        let item = self.read();
        if item.is_none() {
            self.left = 0;
        }
        Some(item.ok_or(()))
    }
}

impl Items<'_> {
    fn read(&mut self) -> Option<Item> {
        let b = &mut self.bytes;
        Some(match b.u8()? {
            TAG_REF => Item::Ref(self.deltas.place(b.svarint()?)?),
            TAG_COLUMN => {
                let record = self.deltas.place(b.svarint()?)?;
                Item::Column(record, u16::try_from(b.varint()?).ok()?)
            }
            TAG_PACKET => {
                let len = usize::try_from(b.varint()?).ok()?;
                Item::Packet(b.take(len)?.to_vec())
            }
            TAG_CLIENT => {
                let kind = b.u8()?;
                let len = usize::try_from(b.varint()?).ok()?;
                Item::Client(kind, b.take(len)?.to_vec())
            }
            TAG_CLOCK => {
                let ticks_run = b.varint()?;
                let code = self.deltas.tick_code.wrapping_add(b.svarint()? as u64);
                let time = self.deltas.time.wrapping_add(b.svarint()?);
                (self.deltas.tick_code, self.deltas.time) = (code, time);
                // The bounds a clip's clock record keeps: a crafted file cannot stall the
                // viewer with a clock no recording could have.
                StateOp::possible_clock(ticks_run, time).then_some(())?;
                Item::Clock {
                    client_tick: code.checked_sub(1),
                    ticks_run,
                    time,
                }
            }
            _ => return None,
        })
    }
}

/// The values the items are written relative to.
#[derive(Debug, Default)]
struct Deltas {
    record: u64,
    tick_code: u64,
    time: i64,
}

impl Deltas {
    /// Write a place: its difference from the last one.
    fn record(&mut self, record: u64) -> i64 {
        let delta = record.wrapping_sub(self.record) as i64;
        self.record = record;
        delta
    }

    /// Read a place back.
    fn place(&mut self, delta: i64) -> Option<u64> {
        let record = self.record.checked_add_signed(delta)?;
        self.record = record;
        Some(record)
    }
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn put_svarint(out: &mut Vec<u8>, value: i64) {
    put_varint(out, ((value << 1) ^ (value >> 63)) as u64);
}

/// A strict reader: any read past the end is `None`.
struct Bytes<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Bytes<'a> {
    fn u8(&mut self) -> Option<u8> {
        let byte = *self.bytes.get(self.at)?;
        self.at += 1;
        Some(byte)
    }

    fn varint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.u8()?;
            value |= u64::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    fn svarint(&mut self) -> Option<i64> {
        let raw = self.varint()?;
        Some(((raw >> 1) as i64) ^ -((raw & 1) as i64))
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(len)?;
        let slice = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }
}

// ---------------------------------------------------------------------------------------------
// Recording: the saver
// ---------------------------------------------------------------------------------------------

/// Folds a full recording's records as they are stored and cuts a state every [`interval`]
/// (`mc_replay::StateSaver`; on the writer's state thread). Protocol 47 recordings only: the
/// fold reads 1.8.9's packets.
pub(crate) struct Saver {
    fold: Fold,
    interval: ReplayTime,
    next_at: ReplayTime,
}

impl Saver {
    /// A saver cutting a state every `interval` of replay time, the first one `interval` in.
    pub(crate) fn new(interval: ReplayTime) -> Saver {
        Saver {
            fold: Fold::for_saved_states(),
            interval: interval.max(1),
            next_at: interval,
        }
    }
}

impl StateSaver for Saver {
    fn record(&mut self, ordinal: u64, record: RecordRef<'_>) -> Option<(StreamId, Vec<u8>)> {
        match record.stream {
            StreamId::Client(KIND_TICK) => {
                // Playback skips a tick record it cannot read; so does the state.
                let tick = TickRecord::decode(record.payload)?;
                let ticks = tick.client_tick;
                self.fold.at(record.time);
                self.fold.tick(tick);
                if record.time < self.next_at {
                    return None;
                }
                self.next_at = record.time.saturating_add(self.interval);
                let cut = Cut {
                    record: ordinal,
                    ticks,
                    time: record.time,
                };
                Some((
                    StreamId::Client(KIND_SAVED),
                    encode(cut, &self.fold.saved_items()),
                ))
            }
            // A sub-tick of the 60 TPS mode; a state is cut only where
            // a world tick ends.
            StreamId::Client(KIND_SUB_TICK) => {
                let sub_tick = self.fold.decode_sub_tick(record.payload)?;
                let at = sub_tick.position();
                self.fold.at(record.time);
                self.fold.sub_tick(sub_tick);
                if at != TickPos::whole(at.tick) || record.time < self.next_at {
                    return None;
                }
                self.next_at = record.time.saturating_add(self.interval);
                let cut = Cut {
                    record: ordinal,
                    ticks: at.tick,
                    time: record.time,
                };
                Some((
                    StreamId::Client(KIND_SAVED),
                    encode(cut, &self.fold.saved_items()),
                ))
            }
            // Its own states: they hold nothing the next state needs.
            StreamId::Client(KIND_SAVED) => None,
            _ => {
                self.fold.at(record.time);
                self.fold.set_place(ordinal);
                self.fold.record(&record);
                None
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Playback: the index, and a seek that starts from a saved state
// ---------------------------------------------------------------------------------------------

/// A viewer's seek starts from a saved state only when that skips at least this many ticks (a
/// minute of replay) past where it would start otherwise. Building the world from a state costs
/// about what applying 35 to 40 s of an hour-long recording's records does; nearer than a minute
/// the seek saves too little to give up an exact world for it.
pub(crate) const JUMP_MARGIN_TICKS: u64 = 1_200;

/// One saved state of the replay being watched.
#[derive(Debug, Clone, Copy)]
struct Entry {
    /// The state record's place in the store.
    record: usize,
    cut: Cut,
    /// A seek found it damaged: never tried again.
    bad: bool,
}

/// Counters for the bench, the tests and the viewer's debug line.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SavedStateStats {
    /// The saved states of the file a seek can start from.
    pub states: usize,
    /// Seeks that started from one.
    pub jumps: u64,
    /// States a seek found damaged (skipped from then on).
    pub damaged: u64,
    /// The last jump's own cost (ms): the old world torn down and the state applied, before
    /// the records after its cut.
    pub jump_ms_last: f64,
    /// The world was built from a saved state (see [`SavedStates::approximate`]).
    pub approximate: bool,
}

/// The saved states of the replay being watched (a field of the playback, so they go with it).
#[derive(Debug, Default)]
pub(crate) struct SavedStates {
    /// In file order (their cuts too).
    entries: Vec<Entry>,
    /// The world was built from a saved state rather than from the
    /// first record or an exact checkpoint: it shows the game as it was, without what only
    /// happens (see the module docs). No checkpoint is taken from it, and an exact seek starts
    /// again from an exact point.
    pub(crate) approximate: bool,
    stats: SavedStateStats,
}

impl SavedStates {
    /// The saved states of a replay. Only a full protocol 47 recording's count: a clip copies a
    /// recording's blocks, and with them states whose places number the recording's records,
    /// not the clip's.
    pub(crate) fn index(meta: &ReplayMeta, records: &RecordStore) -> SavedStates {
        let mut saved = SavedStates::default();
        if !matches!(meta.kind, ReplayKind::Full) || meta.protocol != 47 {
            return saved;
        }
        // Where the sub-ticks named as cuts stand, each looked for once.
        let mut sub_ticks = HashMap::new();
        for (at, record) in records.iter().enumerate() {
            if record.stream != StreamId::Client(KIND_SAVED) {
                continue;
            }
            if let Some(cut) =
                decode_cut(record.payload).filter(|cut| cut_fits(records, at, *cut, &mut sub_ticks))
            {
                saved.entries.push(Entry {
                    record: at,
                    cut,
                    bad: false,
                });
            }
        }
        // One per cut (a repeated recording repeats its states).
        saved.entries.sort_by_key(|entry| entry.cut.record);
        saved.entries.dedup_by_key(|entry| entry.cut.record);
        saved.stats.states = saved.entries.len();
        saved
    }

    /// The last state a seek to `target` can start from: cut after a tick no later than the
    /// target's (every record it stands for is one a seek from the start applies too).
    fn best_for(&self, target: TickPos) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|entry| !entry.bad && TickPos::whole(entry.cut.ticks) <= target)
    }
}

/// Whether a state's cut names a tick record before the state itself, as the file holds it (a
/// state from another file, or a damaged one, does not).
fn cut_fits(
    records: &RecordStore,
    state_at: usize,
    cut: Cut,
    sub_ticks: &mut HashMap<usize, Option<TickPos>>,
) -> bool {
    let Ok(at) = usize::try_from(cut.record) else {
        return false;
    };
    at < state_at
        && records.get(at).is_some_and(|tick| {
            tick.time == cut.time
                && match tick.stream {
                    StreamId::Client(KIND_TICK) => TickRecord::decode(tick.payload)
                        .is_some_and(|tick| tick.client_tick == cut.ticks),
                    // A world tick's last sub-tick.
                    StreamId::Client(KIND_SUB_TICK) => {
                        let position = sub_ticks
                            .entry(at)
                            .or_insert_with(|| sub_tick::position_at(records, at));
                        *position == Some(TickPos::whole(cut.ticks))
                    }
                    _ => false,
                }
        })
}

/// The most items a state is read with. A world at the farthest view distance with everybody in it
/// takes some ten thousand; the rest is for block changes in columns that were never sent again.
const MAX_ITEMS: usize = 1 << 21;

/// A state's items, every place checked against the file: a packet record before the cut, each
/// named once and in the file's order, as the recorder keeps them. So a state is never more work
/// than playing the file up to its cut, whatever it says. `None` for damage.
fn checked_items(records: &RecordStore, payload: &[u8], cut: Cut) -> Option<Vec<Item>> {
    let mut out = Vec::new();
    // The last place named, and the column there (0: the whole record).
    let mut last = None;
    for item in items(payload)? {
        let item = item.ok()?;
        if out.len() == MAX_ITEMS {
            return None;
        }
        if let Item::Ref(place) | Item::Column(place, _) = item {
            let here = match item {
                Item::Column(_, column) => (place, u32::from(column) + 1),
                _ => (place, 0),
            };
            if last.is_some_and(|last| here <= last) {
                return None;
            }
            last = Some(here);
            let packet = place < cut.record
                && usize::try_from(place)
                    .ok()
                    .and_then(|at| records.get(at))
                    .is_some_and(|record| record.stream == StreamId::Packet);
            if !packet {
                return None;
            }
        }
        out.push(item);
    }
    Some(out)
}

/// The columns of the chunk bulk a state read last (a bulk's columns come one after another).
#[derive(Default)]
struct BulkColumns {
    place: Option<u64>,
    columns: Vec<Option<ChunkBulkColumn>>,
}

impl Client {
    /// From `tw_rb_begin_seek`, for a viewer's seek to `target`: start
    /// from the last saved state at or before it when that skips at least
    /// [`JUMP_MARGIN_TICKS`] past where the seek would start otherwise (`restart`: it cannot go
    /// on from the world as it is). Returns whether it did; the seek then applies the records
    /// from the state's cut to the target. A damaged state is passed over for the one before.
    pub(super) fn tw_rpl_jump_for_seek(&mut self, target: ReplayTime, restart: bool) -> bool {
        loop {
            let Some(playback) = self.tw_play.playback.as_deref() else {
                return false;
            };
            if playback.saved.entries.is_empty() {
                return false;
            }
            let target_at = playback.target(target);
            let Some(index) = playback.saved.best_for(target_at) else {
                return false;
            };
            // Where the seek starts otherwise: the world as it is, a checkpoint, the first tick.
            let first = playback.tick_times.first().map_or(0, |(tick, _)| *tick);
            let here = (!restart).then_some(playback.applied.tick);
            let from = here
                .max(playback.rc.start_ticks_for(target_at))
                .unwrap_or(first)
                .max(first);
            if playback.saved.entries[index].cut.ticks < from.saturating_add(JUMP_MARGIN_TICKS) {
                return false;
            }
            // `false` only for a damaged state, now marked: the loop ends.
            if self.tw_rpl_jump(index) {
                return true;
            }
        }
    }

    /// Build the world from saved state `index`: the old world goes as in a rebuild, the
    /// state's items are applied in order (the file's records it names through the same code
    /// as when they are played, and its own), and playback stands right after its cut. The
    /// world is then approximate. `false`, with the world untouched, for a damaged state.
    fn tw_rpl_jump(&mut self, index: usize) -> bool {
        let started = Instant::now();
        let Some(playback) = self.tw_play.playback.as_deref_mut() else {
            return false;
        };
        let entry = playback.saved.entries[index];
        let items = playback
            .records
            .get(entry.record)
            .and_then(|record| checked_items(&playback.records, record.payload, entry.cut));
        let Some(items) = items else {
            playback.saved.entries[index].bad = true;
            playback.saved.stats.damaged += 1;
            tracing::warn!(
                at = entry.cut.time,
                "replay: a saved state is damaged; the seek goes without it"
            );
            return false;
        };
        let cut = entry.cut;
        self.tw_rb_reset_world();
        let mut bulk = BulkColumns::default();
        for item in items {
            // The state's clock items set the clock its records had.
            self.nw_rq_replay_clock(cut.time);
            let work = match item {
                Item::Ref(place) => Work::Packet(self.tw_rpl_packet_at(place)),
                Item::Column(place, column) => {
                    Work::Packet(self.tw_rpl_bulk_column(&mut bulk, place, column))
                }
                Item::Packet(bytes) => Work::Packet(decode_packet(&bytes)),
                Item::Client(kind, bytes) => Work::client(kind, &bytes, false),
                Item::Clock {
                    client_tick,
                    ticks_run,
                    time,
                } => Work::State(StateOp::Clock {
                    client_tick,
                    ticks_run,
                    time,
                }),
            };
            self.tw_rb_do_work(work, cut.time);
        }
        self.tw_rb_flush_packets();
        if let Some(playback) = self.tw_play.playback.as_deref_mut() {
            playback.cursor = usize::try_from(cut.record).map_or(usize::MAX, |at| at + 1);
            // A state cut after a sub-tick set the rate and the decode
            // chain's reference itself (`StateOp::SubTick`).
            playback.applied = TickPos::whole(cut.ticks);
            playback.time = cut.time;
            playback.sample = None;
            playback.state_clock = None;
            playback.saved.approximate = true;
            playback.saved.stats.jumps += 1;
            playback.saved.stats.jump_ms_last = started.elapsed().as_secs_f64() * 1e3;
        }
        self.nw_rq_replay_clock(cut.time);
        true
    }

    /// The packet at `place` in the file, decoded.
    fn tw_rpl_packet_at(&mut self, place: u64) -> Result<S2CPlay, String> {
        let playback = self
            .tw_play
            .playback
            .as_deref_mut()
            .ok_or_else(|| "no replay".to_owned())?;
        let at = usize::try_from(place).map_err(|error| error.to_string())?;
        playback
            .records
            .payload_with(at, &mut playback.block_cache)
            .map_err(|error| error.to_string())
            .and_then(decode_packet)
    }

    /// Column `column` of the chunk bulk at `place`, as the full chunk packet the clip-state
    /// fold stands it for (`clip_state::bulk_column`).
    fn tw_rpl_bulk_column(
        &mut self,
        bulk: &mut BulkColumns,
        place: u64,
        column: u16,
    ) -> Result<S2CPlay, String> {
        if bulk.place != Some(place) {
            bulk.place = Some(place);
            bulk.columns.clear();
            let S2CPlay::MapChunkBulk(packet) = self.tw_rpl_packet_at(place)? else {
                return Err("a saved state's chunk column is not in a chunk bulk".to_owned());
            };
            bulk.columns = packet.columns.into_iter().map(Some).collect();
        }
        bulk.columns
            .get_mut(usize::from(column))
            .and_then(Option::take)
            .map(super::clip_state::bulk_column)
            .ok_or_else(|| "a saved state's chunk column is missing from its bulk".to_owned())
    }

    /// The open replay's saved-state counters.
    pub fn replay_saved_state_stats(&self) -> Option<SavedStateStats> {
        self.tw_play
            .playback
            .as_deref()
            .map(|playback| SavedStateStats {
                approximate: playback.saved.approximate,
                ..playback.saved.stats
            })
    }

    /// Copy the full 1.8.9 recording at `source` to `out` (which must
    /// not exist) with a saved state every `interval` of replay time, as a recording made now
    /// has them, or with none (`None`). The source's own saved states are left out; every other
    /// record and every block's flags stay as they are, and each state goes right after the
    /// tick record it was cut at. For measurements, and for replays recorded before saved
    /// states.
    ///
    /// # Errors
    ///
    /// The source is not a full 1.8.9 recording or does not read, or `out` cannot be written.
    pub fn replay_rewrite_saved_states(
        source: &Path,
        out: &Path,
        interval: Option<ReplayTime>,
    ) -> Result<SavedStateRewrite, String> {
        let reader = Reader::open(source).map_err(|error| error.to_string())?;
        let meta = reader.meta().clone();
        if !matches!(meta.kind, ReplayKind::Full) || meta.protocol != 47 {
            return Err("only a full 1.8.9 recording has saved states".to_owned());
        }
        if out.exists() {
            return Err(format!("{} exists", out.display()));
        }
        let mut writer =
            Writer::create(out, &meta, WriterOptions::default()).map_err(|e| e.to_string())?;
        let mut saver = interval.map(Saver::new);
        let mut done = SavedStateRewrite::default();
        let mut ordinal = 0u64;
        let mut cursor = reader.cursor();
        for block in reader.blocks() {
            writer.set_prefix_mode(block.prefix);
            if block.keyframe {
                writer.keyframe();
            }
            for _ in 0..block.records {
                let record = cursor
                    .next()
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "the file ends before its last block".to_owned())?;
                if record.stream == StreamId::Client(KIND_SAVED) {
                    continue;
                }
                writer.push(record.time, record.stream, record.payload);
                done.records += 1;
                let state = saver.as_mut().and_then(|saver| {
                    let started = Instant::now();
                    let state = saver.record(ordinal, record);
                    let ms = started.elapsed().as_secs_f64() * 1e3;
                    done.saver_ms += ms;
                    done.saver_ms_max = done.saver_ms_max.max(ms);
                    state
                });
                ordinal += 1;
                if let Some((stream, payload)) = state {
                    writer.push(record.time, stream, &payload);
                    done.states += 1;
                    done.state_bytes += payload.len() as u64;
                    done.largest_state = done.largest_state.max(payload.len() as u64);
                    ordinal += 1;
                }
            }
            writer.flush();
        }
        writer.set_prefix_mode(false);
        writer
            .finish(meta)
            .wait(Duration::from_secs(600))
            .map_err(|error| error.to_string())?;
        done.bytes = std::fs::metadata(out)
            .map_err(|error| error.to_string())?
            .len();
        Ok(done)
    }
}

/// What [`Client::replay_rewrite_saved_states`] wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SavedStateRewrite {
    /// Records copied (the source's own saved states left out).
    pub records: u64,
    /// Saved states written.
    pub states: u64,
    /// Their bytes before compression.
    pub state_bytes: u64,
    /// The largest one's bytes.
    pub largest_state: u64,
    /// The saver's time over the whole file (ms): what the state thread spends on a recording
    /// this long.
    pub saver_ms: f64,
    /// The slowest record through the saver (ms): a state being cut, mostly.
    pub saver_ms_max: f64,
    /// The file written (bytes).
    pub bytes: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_round_trip_with_their_places_and_clocks() {
        let cut = Cut {
            record: 1_234_567,
            ticks: 72_000,
            time: 3_600_000_000,
        };
        let items = vec![
            Item::Clock {
                client_tick: None,
                ticks_run: 0,
                time: 0,
            },
            Item::Ref(3),
            Item::Ref(3),
            Item::Column(9, 4),
            Item::Clock {
                client_tick: Some(71_000),
                ticks_run: 70_998,
                time: 3_550_000_000,
            },
            Item::Ref(1_000_000),
            Item::Packet(vec![1, 2, 3]),
            // A place before the last one still reads back.
            Item::Ref(12),
            Item::Client(8, vec![1, 2]),
            Item::Clock {
                client_tick: Some(5),
                ticks_run: 1,
                time: -40,
            },
        ];
        let bytes = encode(cut, &items);
        assert_eq!(decode_cut(&bytes), Some(cut));
        let back: Vec<Item> = items_of(&bytes);
        assert_eq!(back, items);
    }

    fn items_of(bytes: &[u8]) -> Vec<Item> {
        items(bytes)
            .expect("a layout this build reads")
            .map(|item| item.expect("undamaged"))
            .collect()
    }

    #[test]
    fn damaged_or_unknown_states_read_as_nothing() {
        let cut = Cut {
            record: 10,
            ticks: 2,
            time: 100,
        };
        let bytes = encode(cut, &[Item::Packet(vec![7; 40]), Item::Ref(4)]);
        // Another layout.
        let mut other = bytes.clone();
        other[0] = 2;
        assert_eq!(decode_cut(&other), None);
        assert!(items(&other).is_none());
        // Cut short inside the packet: the damage is reported once, then nothing.
        let short = &bytes[..bytes.len() - 10];
        let read: Vec<Result<Item, ()>> = items(short).expect("the header").collect();
        assert_eq!(read, vec![Err(())]);
        // A place before the file's first record.
        let mut before = Vec::new();
        before.push(LAYOUT);
        for value in [10u64, 2, 100, 1] {
            put_varint(&mut before, value);
        }
        before.push(TAG_REF);
        put_svarint(&mut before, -1);
        let read: Vec<Result<Item, ()>> = items(&before).expect("the header").collect();
        assert_eq!(read, vec![Err(())]);
        // A clock no recording could have.
        let mut clock = Vec::new();
        clock.push(LAYOUT);
        for value in [10u64, 2, 100, 1] {
            put_varint(&mut clock, value);
        }
        clock.push(TAG_CLOCK);
        put_varint(&mut clock, u64::MAX / 2);
        put_svarint(&mut clock, 1);
        put_svarint(&mut clock, 0);
        let read: Vec<Result<Item, ()>> = items(&clock).expect("the header").collect();
        assert_eq!(read, vec![Err(())]);
    }

    fn tick_payload(client_tick: u64) -> Vec<u8> {
        TickRecord {
            client_tick,
            input_allowed: true,
            keys: super::super::codec::KeyRecord::default(),
            input: mc_physics::state::MoveInput::default(),
            third_person_view: 0,
            held_slot: 0,
            player: None,
        }
        .encode()
    }

    fn record(time: ReplayTime, stream: StreamId, payload: Vec<u8>) -> mc_replay::Record {
        mc_replay::Record {
            time,
            stream,
            payload,
        }
    }

    /// A seek starts only from a state of a full 1.8.9 recording whose cut
    /// names a tick record before the state, with that record's tick and time: a state copied
    /// into a clip, or from another file, never fits.
    #[test]
    fn a_seek_starts_only_from_a_state_that_fits_its_file() {
        let state = |record: u64, ticks: u64, time: ReplayTime| {
            let cut = Cut {
                record,
                ticks,
                time,
            };
            self::record(
                60_000,
                StreamId::Client(KIND_SAVED),
                encode(cut, &[Item::Ref(0)]),
            )
        };
        let records = vec![
            record(0, StreamId::Packet, vec![0x01]),
            record(50_000, StreamId::Client(KIND_TICK), tick_payload(7)),
            // Fits.
            state(1, 7, 50_000),
            // Another tick, another time, not a tick record, after the state itself.
            state(1, 8, 50_000),
            state(1, 7, 40_000),
            state(0, 7, 0),
            state(6, 7, 50_000),
        ];
        let store = RecordStore::from_records(records);
        let full = ReplayMeta::default();
        assert!(matches!(full.kind, ReplayKind::Full) && full.protocol == 47);
        let saved = SavedStates::index(&full, &store);
        assert_eq!(saved.entries.len(), 1, "{saved:?}");
        assert_eq!(saved.entries[0].record, 2);
        assert_eq!(
            saved.best_for(TickPos::whole(6)),
            None,
            "a cut after the target's tick"
        );
        assert_eq!(saved.best_for(TickPos::whole(7)), Some(0));
        let clip = ReplayMeta {
            kind: ReplayKind::Clip { start: 0, end: 1 },
            ..ReplayMeta::default()
        };
        assert!(
            SavedStates::index(&clip, &store).entries.is_empty(),
            "a clip"
        );
        let older = ReplayMeta {
            protocol: 5,
            ..ReplayMeta::default()
        };
        assert!(
            SavedStates::index(&older, &store).entries.is_empty(),
            "1.7.10"
        );
    }

    /// A state that names anything but a packet record before its cut is
    /// damaged: a seek passes it over before the world is touched.
    #[test]
    fn a_state_naming_anything_but_an_earlier_packet_is_damaged() {
        let records = vec![
            record(0, StreamId::Packet, vec![0x01]),
            record(0, StreamId::Client(KIND_TICK), tick_payload(1)),
            record(10, StreamId::Packet, vec![0x02]),
            record(50_000, StreamId::Client(KIND_TICK), tick_payload(2)),
        ];
        let store = RecordStore::from_records(records);
        let cut = Cut {
            record: 3,
            ticks: 2,
            time: 50_000,
        };
        let clock = Item::Clock {
            client_tick: Some(1),
            ticks_run: 1,
            time: 10,
        };
        let fine = [
            Item::Ref(0),
            clock.clone(),
            Item::Ref(2),
            Item::Column(2, 3),
        ];
        assert_eq!(
            checked_items(&store, &encode(cut, &fine), cut).as_deref(),
            Some(&fine[..])
        );
        for bad in [Item::Ref(1), Item::Ref(3), Item::Ref(9), Item::Column(1, 0)] {
            let items = [clock.clone(), bad.clone()];
            assert_eq!(
                checked_items(&store, &encode(cut, &items), cut),
                None,
                "{bad:?}"
            );
        }
        let bytes = encode(cut, &fine);
        assert_eq!(
            checked_items(&store, &bytes[..bytes.len() - 1], cut),
            None,
            "cut short"
        );
    }

    /// A state applies every record it names once, in the file's order: that is never more work
    /// than playing the file up to it.
    #[test]
    fn a_state_names_every_record_once() {
        let mut records: Vec<_> = (0..4)
            .map(|time| record(time, StreamId::Packet, vec![0x01]))
            .collect();
        records.push(record(50_000, StreamId::Client(KIND_TICK), tick_payload(2)));
        let store = RecordStore::from_records(records);
        let cut = Cut {
            record: 4,
            ticks: 2,
            time: 50_000,
        };
        let read = |items: &[Item]| checked_items(&store, &encode(cut, items), cut).is_some();
        assert!(read(&[
            Item::Ref(0),
            Item::Column(1, 0),
            Item::Packet(vec![1]),
            Item::Column(1, 1),
            Item::Column(1, 5),
            Item::Ref(3),
        ]));
        for again in [
            [Item::Ref(2), Item::Ref(2)],
            [Item::Ref(2), Item::Ref(1)],
            [Item::Ref(2), Item::Column(1, 0)],
            [Item::Column(2, 3), Item::Column(2, 3)],
            [Item::Column(2, 3), Item::Column(2, 1)],
            [Item::Column(2, 3), Item::Ref(2)],
        ] {
            assert!(!read(&again), "{again:?}");
        }
        // Nor does it hold more of its own than a recording ever has.
        assert!(!read(&vec![Item::Packet(Vec::new()); 2_100_000]));
    }

    /// Where a sub-tick stands is read from the records before it. Any number of states can name
    /// the same one: it is looked for once.
    #[test]
    fn many_states_of_one_sub_tick_open_at_once() {
        let mut records = vec![record(0, StreamId::Packet, vec![0x01]); 30_000];
        // The record of a sub-tick that is written against the one before it, and there is none.
        let sub_tick = records.len() as u64;
        records.push(record(9, StreamId::Client(KIND_SUB_TICK), vec![1, 0, 0]));
        let cut = Cut {
            record: sub_tick,
            ticks: 1,
            time: 9,
        };
        let state = record(9, StreamId::Client(KIND_SAVED), encode(cut, &[]));
        records.extend(vec![state; 30_000]);
        let store = RecordStore::from_records(records);
        let begun = Instant::now();
        let saved = SavedStates::index(&ReplayMeta::default(), &store);
        assert!(saved.entries.is_empty());
        let took = begun.elapsed();
        assert!(took < Duration::from_secs(5), "{took:?}");
    }
}
