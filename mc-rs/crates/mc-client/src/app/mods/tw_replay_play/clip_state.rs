//! Clips that start from a saved state.
//!
//! # Before
//!
//! The clip key cut a clip from the session buffer, which holds every record since the last
//! world reset. The clip kept all of them and marked the last seconds as the part to show; the
//! viewer applied the whole world's history before its first frame. A 30 s clip of an hour in
//! one lobby held the hour (up to the buffer's 64 MB), and opening it replayed the hour.
//!
//! # Now
//!
//! [`ClipStateBuilder`] reads the records before the clip's start once, exactly as a seek to that
//! moment applies them (`tw_rb_advance_to`: every record up to the start, plus the ticks the
//! recording's clock asks for), and keeps only what the state they leave needs. `mc_replay`
//! writes that **state** as the clip's state prefix at time 0, then only the clip's own records
//! (the frame the window opens on, and everything after it).
//!
//! The state never invents game state. Every packet in it is one the recording client applied,
//! a split of one (a chunk bulk into its columns, an explosion into the blocks it cleared), or a
//! spawn packet moved to where its entity was at the start. What it keeps:
//!
//! * **The world:** each loaded column's last full load and the changes after it (partial
//!   updates, block changes, explosions), its tile entities, signs and open chest lids; maps;
//!   block cracks; writes into the shared blank chunk (columns that are not loaded).
//! * **Entities:** each live one's spawn, at its last server position, rotation and ground
//!   state, with its current metadata, equipment, head look, motion, attributes, potion effects,
//!   rider and leash links, bed and death state.
//! * **The player and the HUD:** the join, the last respawn, position, health, food,
//!   experience, abilities, game mode, held slot, the player's inventory (the window packets
//!   and the recorded inventory), the open container, the tab list with its header and footer,
//!   the scoreboard and teams, titles, the action bar, chat history (as many messages as the Chat
//!   mod can show), time, weather, world border, difficulty, server brand, camera.
//! * **The recording client's own records:** the last tick's player state and keys
//!   ([`StateOp::Player`], with what that tick wrote on the local player: its no-clip flag, head
//!   yaw, watched sprint flag and air), the sprint attribute entry the player's own sprinting left
//!   ([`StateOp::Sprint`]), the session record (enchantment glint clock, F1), the recorded
//!   screen and pointer, and the latest (or recent) records of the kinds listed in
//!   [`CARRIED_KINDS`] (records other replay features add, such as HUD records).
//!
//! Every kept packet is applied at the client tick and on the recording's clock of its own
//! record ([`StateOp::Clock`]), so what the client stamps with them comes out the same, to within
//! a frame (chat lines and their age, block cracks, a moving world border; playing applies a
//! packet with the record after it that applies the packets waiting, a frame or a tick a few
//! milliseconds later), and the plain countdowns in between (titles, the action bar, potion
//! effects, the world clock, the player's hurt and death timers, from the last hit, regeneration
//! and hurt) run on for the ticks that passed.
//!
//! # What a clip does not carry yet
//!
//! What only the client simulates between packets starts afresh at the clip's start:
//!
//! * entities still gliding toward their last server position (the three-tick ease) are drawn
//!   there at once, and one a teleport left within 1/32 block of it (vanilla keeps such an
//!   entity where it is) is drawn on the 1/32 grid; objects the client moves itself (dropped
//!   items, arrows in flight, minecarts, boats, falling blocks) start from their last server
//!   position and motion, and what the recording client's own simulation did to them is in no
//!   packet (an arrow it removed on hitting a player, the crit flag it cleared on impact); riders
//!   sit on their mounts from the first tick;
//! * the client's own light corrections (each tick it re-checks the light of a random block near
//!   the player) start again, from the server's light; biome cells the server left unset are
//!   generated when first read, a little later;
//! * per-entity animation state restarts (walk cycle phase, ages and the item spin, hurt
//!   flashes, a creeper's swell, death animations), as do texture animations, and the hand
//!   rises into view;
//! * an item the player was using (a bow being drawn, food being eaten, a sword held up to
//!   block) is not in use, and the hand's click timers start ready: the recorded use key starts
//!   a use again when the hand is ready, so a bow is drawn from the start, and a use can start
//!   or end a few ticks off. What the client predicts from a use on its own can then differ (a
//!   release that shoots, taking an arrow and a point of the bow's wear from the inventory, or
//!   one too short to) until the server sends those slots again; a block the player was
//!   breaking starts its cracks again;
//! * a block the player placed or broke before the start on the client's own prediction, which
//!   the server never sent back (a ghost block of the recording), is the server's block until
//!   the server sends that block;
//! * of a respawn into another dimension and straight back only the last respawn is kept, which
//!   then rebuilds no world, so the world's own tick count (read only by the beacon beam's render
//!   clock, which follows its changes) keeps the ticks run before it;
//! * particles alive at the start are not there; sounds already playing (music discs, the
//!   jukebox's "Now playing") do not play; the random streams behind particles and per-entity
//!   jitter are reseeded, not continued;
//! * the view's eases (the hand's FOV with sprinting or Speed, the fog's light) start settled,
//!   as after the player's state held a while;
//! * the held-item name above the hotbar shows only when the slot changed in the last two
//!   seconds (not when the held stack itself changed); a screen open at the start counts as
//!   opened then (the chat caret's blink); messages the Chat mod stacked across the oldest one
//!   kept count from there; the statistics screen's numbers are not kept.

use std::collections::{BTreeMap, HashMap, VecDeque};

use mc_protocol::play::{s2c, S2CPlay};
use mc_protocol::{Angle, ItemStack, PacketBuffer};
use mc_replay::{
    ClipStart, Record, RecordRef, RecordSource, ReplayTime, SnapshotBuilder, StreamId,
};

use super::super::super::{held_item_popup_name, held_item_popup_source, Client};
use super::clock::{FrameAnchor, ReplayClock};
use super::codec::{
    EventRecord, FrameRecord, PlayerStateRecord, Reader, SessionRecord, SubTickRecord, TickPos,
    TickRecord, Writer, GLINT_CLOCK_PERIOD_MS, KIND_EVENT, KIND_FRAME, KIND_SESSION, KIND_SUB_TICK,
    KIND_TICK, SUB_TICKS,
};
use super::decode_packet;
use super::gui::{
    same_screen, EffectLayout, InventoryRecord, ScreenRecord, ScreenState, CARRIED, KIND_INVENTORY,
    KIND_SCREEN,
};

/// The STATE record (`StreamId::Client(8)`): what a clip's state needs besides packets.
pub(crate) const KIND_STATE: u8 = 8;
/// The state layout this build writes (the value of [`mc_replay::STATE_TAG`]).
pub(crate) const STATE_VERSION: &str = "1";
/// The most chat messages a state keeps: the Chat mod's longest history.
const CHAT_KEPT: usize = 5000;
/// How long vanilla shows a newly selected item's name above the hotbar, in ticks.
const POPUP_TICKS: u64 = 40;
/// The most client ticks one [`StateOp::Clock`] may say ran: those of the longest recording the
/// format holds ([`mc_replay::MAX_META_TIME`], a tick per 50 ms). A clock record past this, or
/// one whose time lies outside that span, is damage (or a crafted file) and is left out.
const MAX_STATE_TICKS: u64 = mc_replay::MAX_META_TIME / 50_000;

/// One [`KIND_STATE`] record.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum StateOp {
    /// The packets that follow were first applied after `ticks_run` more client ticks than the
    /// ones before them, with the client's tick counter at `client_tick` (`None`: before the
    /// recording's first tick, the counter as a replay starts it), at replay time `time` (µs
    /// from the clip's start; negative before it). Playback runs the plain countdowns on for
    /// those ticks, then sets the counters and the recording's clock.
    Clock {
        client_tick: Option<u64>,
        ticks_run: u64,
        time: i64,
    },
    /// The recording client's last tick before the clip (its player state, keys, held slot and
    /// view), applied where it ran among the state's packets, without running it.
    Player { tick: Box<TickRecord> },
    /// The end of the state, with the ticks left of the held-item name above the hotbar.
    End { popup_ticks: u8 },
    /// The player's sprint attribute entry (the 30% speed boost) as that
    /// last tick left it, right after [`StateOp::Player`]: the tick record does not hold it, and
    /// the last attribute packet alone may not say it (the player's own sprint starts and stops
    /// since change it). Clients that do not know this op skip it.
    Sprint { amount: Option<f64> },
    /// In place of [`StateOp::Player`] when that last tick was a sub-tick
    /// of the 60 TPS mode: its record in full (a full [`SubTickRecord`], which the next sub-tick
    /// record may be coded against). Playback puts the client at its rate, sub-tick and fast
    /// entities, then applies it as a player record. Only files of format version 2 hold it.
    SubTick { record: Box<SubTickRecord> },
}

impl StateOp {
    const VERSION: u8 = 1;

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(24);
        match self {
            StateOp::Clock {
                client_tick,
                ticks_run,
                time,
            } => {
                let mut w = Writer::reuse(&mut out);
                w.u8(Self::VERSION);
                w.u8(1);
                // 0: no tick yet; otherwise the counter plus one.
                w.varint(client_tick.map_or(0, |tick| tick.saturating_add(1)));
                w.varint(*ticks_run);
                w.svarint(*time);
            }
            StateOp::Player { tick } => {
                {
                    let mut w = Writer::reuse(&mut out);
                    w.u8(Self::VERSION);
                    w.u8(2);
                }
                // The tick record's own bytes, to the end.
                out.extend_from_slice(&tick.encode());
            }
            StateOp::End { popup_ticks } => {
                let mut w = Writer::reuse(&mut out);
                w.u8(Self::VERSION);
                w.u8(3);
                w.u8(*popup_ticks);
            }
            StateOp::Sprint { amount } => {
                let mut w = Writer::reuse(&mut out);
                w.u8(Self::VERSION);
                w.u8(4);
                w.bool(amount.is_some());
                w.f64(amount.unwrap_or(0.0));
            }
            StateOp::SubTick { record } => {
                {
                    let mut w = Writer::reuse(&mut out);
                    w.u8(Self::VERSION);
                    w.u8(5);
                }
                // The record's own bytes, in full, to the end.
                let mut full = Vec::with_capacity(96);
                record.encode_into(None, &mut full);
                out.extend_from_slice(&full);
            }
        }
        out
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<StateOp> {
        match bytes {
            [0, ..] | [] => None,
            [_, 1, rest @ ..] => {
                let mut r = Reader::new(rest);
                let (client_tick, ticks_run, time) =
                    (r.varint().checked_sub(1), r.varint(), r.svarint());
                let possible = Self::possible_clock(ticks_run, time);
                (!r.short() && possible).then_some(StateOp::Clock {
                    client_tick,
                    ticks_run,
                    time,
                })
            }
            [_, 2, rest @ ..] => Some(StateOp::Player {
                tick: Box::new(TickRecord::decode(rest)?),
            }),
            [_, 3, popup_ticks, ..] => Some(StateOp::End {
                popup_ticks: *popup_ticks,
            }),
            [_, 4, rest @ ..] => {
                let mut r = Reader::new(rest);
                // Any amount: an attribute packet may give the entry any.
                let (set, amount) = (r.bool(), r.f64());
                (!r.short()).then_some(StateOp::Sprint {
                    amount: set.then_some(amount),
                })
            }
            [_, 5, rest @ ..] => Some(StateOp::SubTick {
                record: Box::new(SubTickRecord::decode(rest, None)?),
            }),
            _ => None,
        }
    }

    /// The record of a [`StateOp::SubTick`] in `bytes` (a state record's
    /// payload), which the next sub-tick record after the state is coded against. `None` for
    /// any other op, without decoding it.
    pub(crate) fn decode_sub_tick(bytes: &[u8]) -> Option<SubTickRecord> {
        match bytes {
            [version, 5, rest @ ..] if *version != 0 => SubTickRecord::decode(rest, None),
            _ => None,
        }
    }

    fn record(&self) -> Record {
        Record {
            time: 0,
            stream: StreamId::Client(KIND_STATE),
            payload: self.encode(),
        }
    }

    /// Whether a recording could have a clock that ran `ticks_run` ticks and stands at `time`
    /// (see [`MAX_STATE_TICKS`]); anything else is damage, or a crafted file.
    pub(crate) fn possible_clock(ticks_run: u64, time: i64) -> bool {
        ticks_run <= MAX_STATE_TICKS && time.unsigned_abs() <= mc_replay::MAX_META_TIME
    }
}

/// How a state carries a client record kind it does not fold itself (one
/// other code reads from the records, such as HUD records indexed when a replay opens).
// Entries come with the record kinds other replay features add.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Keep {
    /// The last record before the clip's start (per key), into the state at time 0.
    Latest,
    /// Every record this long before the clip's start (µs), at its own time: the clip's 0 moves
    /// back to hold them, ahead of its first frame (they are not packets; playback only reads
    /// them where it indexes them).
    Within(ReplayTime),
}

/// One client record kind a state carries ([`CARRIED_KINDS`]).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Carry {
    /// The record kind (`StreamId::Client(kind)`).
    pub(crate) kind: u8,
    /// The records of the kind this entry covers, and their key (records with different keys
    /// are kept apart, e.g. one per HUD tag): `None` leaves a record to the next entry.
    pub(crate) key: fn(&[u8]) -> Option<u32>,
    pub(crate) keep: Keep,
}

/// The client record kinds a clip's state carries from before its start,
/// besides the ones this module folds itself (ticks, frames, session, F1, inventory, screen).
/// A record kind not listed here and not folded is not carried. A feature that adds a kind
/// whose latest value (or recent history) must hold at a clip's first frame adds an entry here.
pub(crate) const CARRIED_KINDS: &[Carry] = &[
    // The replay HUD's records (`mhud.rs`), so CPS, FPS and Toggle Sprint read at a clip's
    // first frame as they did in the recording. Presses: every record of the CPS counter's
    // second before the start, at its own time, plus up to a frame more for a press that came
    // in after its record's time (a negative lead).
    Carry {
        kind: super::mhud::KIND_HUD,
        key: hud_click,
        keep: Keep::Within(1_100_000),
    },
    // The FPS counter and Toggle Sprint's status: the last value before the start (both are
    // written only when they change).
    Carry {
        kind: super::mhud::KIND_HUD,
        key: hud_fps,
        keep: Keep::Latest,
    },
    Carry {
        kind: super::mhud::KIND_HUD,
        key: hud_sprint,
        keep: Keep::Latest,
    },
    // The voice chat's (`mc_replay::voice`): the last word on everybody in it and on the groups,
    // and a tenth of a second of the talks going on, as the codec's run-up.
    Carry {
        kind: mc_replay::voice::KIND,
        key: mc_replay::voice::state_key,
        keep: Keep::Latest,
    },
    Carry {
        kind: mc_replay::voice::KIND,
        key: voice_frame,
        keep: Keep::Within(100_000),
    },
];

/// A replay HUD record's key in [`CARRIED_KINDS`]: `tag` (1 a press, 2 the FPS, 3 Toggle
/// Sprint's status) when `payload` decodes as that kind of record; `None` for another kind, a
/// version this build cannot read or a damaged record.
fn hud_key(payload: &[u8], tag: u32) -> Option<u32> {
    let got = match super::mhud::HudRecord::decode(payload)? {
        super::mhud::HudRecord::Click { .. } => 1,
        super::mhud::HudRecord::Fps(_) => 2,
        super::mhud::HudRecord::Sprint(_) => 3,
    };
    (got == tag).then_some(tag)
}

fn hud_click(payload: &[u8]) -> Option<u32> {
    hud_key(payload, 1)
}

fn hud_fps(payload: &[u8]) -> Option<u32> {
    hud_key(payload, 2)
}

fn hud_sprint(payload: &[u8]) -> Option<u32> {
    hud_key(payload, 3)
}

fn voice_frame(payload: &[u8]) -> Option<u32> {
    mc_replay::voice::is_frame(payload).then_some(0)
}

/// Builds a clip's state from the records before it ([`mc_replay::SnapshotBuilder`]).
#[derive(Debug)]
pub(crate) struct ClipStateBuilder {
    carried: &'static [Carry],
}

impl Default for ClipStateBuilder {
    fn default() -> ClipStateBuilder {
        ClipStateBuilder {
            carried: CARRIED_KINDS,
        }
    }
}

impl ClipStateBuilder {
    /// A builder carrying `carried` instead of [`CARRIED_KINDS`] (tests).
    #[cfg(test)]
    pub(crate) fn carrying(carried: &'static [Carry]) -> ClipStateBuilder {
        ClipStateBuilder { carried }
    }
}

impl SnapshotBuilder for ClipStateBuilder {
    fn build(
        &mut self,
        source: &mut dyn RecordSource,
        window: (ReplayTime, ReplayTime),
        base_at_most: ReplayTime,
    ) -> Result<ClipStart, String> {
        let start = window.0;
        let target = target(source, start).map_err(|error| error.to_string())?;
        let mut fold = Fold {
            carried: self.carried,
            carry_from: start,
            ..Fold::default()
        };
        let mut stop = None;
        let mut count = 0usize;
        source
            .scan(0, &mut |index, record| {
                count = index + 1;
                // `tw_rb_advance_to(start)`, record by record.
                if record.stream == StreamId::Client(KIND_TICK) {
                    let Some(tick) = TickRecord::decode(record.payload) else {
                        // Playback skips a tick record it cannot read; so does the state.
                        return true;
                    };
                    if tick.client_tick > target.tick {
                        stop = Some(index);
                        return false;
                    }
                    fold.at(record.time);
                    fold.tick(tick);
                    return true;
                }
                // A sub-tick of the 60 TPS mode, as playback runs it.
                if record.stream == StreamId::Client(KIND_SUB_TICK) {
                    let Some(sub_tick) = fold.decode_sub_tick(record.payload) else {
                        return true;
                    };
                    if sub_tick.position() > target {
                        stop = Some(index);
                        return false;
                    }
                    fold.at(record.time);
                    fold.sub_tick(sub_tick);
                    return true;
                }
                if fold.applied >= target && record.time > start {
                    stop = Some(index);
                    return false;
                }
                fold.at(record.time);
                fold.record(&record);
                true
            })
            .map_err(|error| error.to_string())?;
        let keep_from = stop.unwrap_or(count);
        let lead_time = fold.lead.as_ref().map(|(time, _)| *time);
        // The clip's 0: the frame its window opens on (or the start), and early enough for the
        // audio that began just before it.
        let base = lead_time
            .map_or(start, |time| time.min(start))
            .min(base_at_most)
            .min(fold.carried_from());
        let (state, lead) = fold.finish(base);
        Ok(ClipStart {
            state,
            keep_from,
            lead,
            base,
        })
    }
}

/// Where a seek to `start` runs to: the recording's clock there (`Playback::target`), from its
/// frame records, or the last tick record by then. In the 60 TPS mode, at
/// the sub-tick the clock gives.
fn target(
    source: &mut dyn RecordSource,
    start: ReplayTime,
) -> Result<TickPos, mc_replay::ReplayError> {
    let mut frames = Vec::new();
    let mut after = 0usize;
    let mut last_tick: Option<Vec<u8>> = None;
    // The world tick of the last sub-tick record by then, when one came after the last tick
    // record, and where the sub-tick records stand.
    let mut last_sub_tick: Option<u64> = None;
    let mut sub_position: Option<TickPos> = None;
    source.scan(0, &mut |_, record| {
        match record.stream {
            StreamId::Client(KIND_FRAME) => {
                if let Some(frame) = FrameRecord::decode(record.payload) {
                    let (sub_last, sub_partial) = FrameAnchor::sub_fields(frame.sub);
                    frames.push(FrameAnchor {
                        time: record.time,
                        client_tick: frame.client_tick,
                        partial: frame.partial,
                        yaw: 0.0,
                        pitch: 0.0,
                        zoom: 1.0,
                        flags: 0,
                        glint_ms: 0,
                        vignette: 1.0,
                        sub_last,
                        sub_partial,
                    });
                    // Frames after the first one past the start change nothing there.
                    if record.time > start {
                        after += 1;
                        if after >= 2 {
                            return false;
                        }
                    }
                }
            }
            StreamId::Client(KIND_TICK) => {
                sub_position = None;
                if record.time <= start {
                    last_tick = Some(record.payload.to_vec());
                    last_sub_tick = None;
                }
            }
            StreamId::Client(KIND_SUB_TICK) => {
                sub_position = SubTickRecord::peek_position(record.payload, sub_position);
                if record.time <= start {
                    if let Some(position) = sub_position {
                        last_sub_tick = Some(position.tick);
                    }
                }
            }
            // A clip cut from a clip: its state's sub-tick is where the records after it stand.
            StreamId::Client(KIND_STATE) => {
                if let Some(state) = StateOp::decode_sub_tick(record.payload) {
                    sub_position = Some(state.position());
                    if record.time <= start {
                        last_sub_tick = Some(state.position().tick);
                    }
                }
            }
            _ => {}
        }
        true
    })?;
    let by_ticks = last_sub_tick.unwrap_or_else(|| {
        last_tick
            .and_then(|payload| TickRecord::decode(&payload))
            .map_or(0, |tick| tick.client_tick)
    });
    Ok(ReplayClock::new(frames).sample(start).map_or(
        TickPos::whole(by_ticks),
        |sample| match sample.sub {
            Some((sub, _)) => TickPos {
                tick: sample.ticks,
                sub,
            },
            None => TickPos::whole(sample.ticks),
        },
    ))
}

// ---------------------------------------------------------------------------------------------
// The fold
// ---------------------------------------------------------------------------------------------

/// When a record was applied in the recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Stamp {
    /// The client tick counter after the last tick record before it (`None`: before the first).
    tick: Option<u64>,
    /// Tick records run before it.
    ticks_run: u64,
    /// Its time in the source's clock (negative inside a cut clip's own state).
    time: i64,
}

/// A kept record's bytes.
#[derive(Debug)]
enum Body {
    Bytes(Vec<u8>),
    /// An entity's spawn packet, written at the end at where the entity was then.
    Spawn(i32),
    /// A saved state's fold: the record at this place in the file, kept by
    /// its place instead of its bytes (`saved_state.rs`).
    Ref(u64),
    /// A saved state's fold: one column (its index) of the chunk bulk at
    /// this place in the file.
    Column(u64, u16),
}

#[derive(Debug)]
struct Kept {
    stamp: Stamp,
    body: Body,
}

/// How a column was loaded.
#[derive(Debug, Clone, Copy)]
enum Load {
    /// Its own full chunk packet (or its part of a split bulk).
    Own(usize),
    /// A bulk kept whole (its sky light did not match the world's), shared with other columns.
    Bulk(usize),
    /// An unload that must stay: a bulk still kept for other columns would load this one again.
    Unload(usize),
}

/// One chunk column's records.
#[derive(Debug, Default)]
struct Column {
    load: Option<Load>,
    /// The bulks kept whole that include this column (some may be gone since): while one is
    /// kept, an unload of the column must stay after it, however the column was loaded since.
    under: Vec<usize>,
    changes: Vec<usize>,
    chests: HashMap<(i32, i32, i32), usize>,
    signs: HashMap<(i32, i32, i32), usize>,
    tiles: HashMap<(i32, i32, i32, u8), usize>,
}

impl Column {
    fn loaded(&self) -> bool {
        matches!(self.load, Some(Load::Own(_) | Load::Bulk(_)))
    }
}

/// The player's sprint attribute entry, as the recording client's last
/// write left it. The player's own sprint starts and stops (`setSprinting`) set or clear it and
/// restart the sprint countdown at 600 or 0; a server's echo of the sprint flag sets the flag
/// alone; an attribute packet sets the entry as it says; a new player has none. The tick records
/// hold the flag and the countdown after each tick, which show each start (600) and each stop
/// (0 after a running countdown, or a flag the tick itself turned off). A stop the flag and the
/// countdown cannot show (a knockback hit while not sprinting, with the countdown at 0) is
/// missed: the entry is wrong until the next start, stop or attribute packet.
#[derive(Debug, Default)]
struct SprintFold {
    amount: Option<f64>,
    /// As the last tick left it.
    at_tick: Option<f64>,
    left: i32,
    sprinting: bool,
    /// The flag a server's echo set since the last tick.
    echoed: Option<bool>,
}

/// The sprint countdown's start (`sprintingTicksLeft`) at 20 Hz; the 60 TPS mode counts it in
/// sub-ticks.
const SPRINT_TICKS: i32 = 600;

impl SprintFold {
    /// A tick ran: `sprint_ticks` is the sprint countdown's start at its rate.
    fn tick(&mut self, player: &PlayerStateRecord, sprint_ticks: i32) {
        let before = self.echoed.take().unwrap_or(self.sprinting);
        if player.sprinting_ticks_left == sprint_ticks {
            self.amount = Some(mc_physics::state::SPRINT_SPEED_BOOST);
        } else if player.sprinting_ticks_left == 0
            && (self.left > 0 || (before && !player.sprinting))
        {
            self.amount = None;
        }
        self.left = player.sprinting_ticks_left;
        self.sprinting = player.sprinting;
        self.at_tick = self.amount;
    }
}

/// One entity's records.
#[derive(Debug, Default)]
struct Ent {
    spawn: Option<usize>,
    /// Its spawn packet, rewritten at the end (`None`: kept as it came, a painting).
    packet: Option<S2CPlay>,
    server: [i32; 3],
    yaw: u8,
    pitch: u8,
    /// The spawn packet's own yaw: a player's head starts there until a head look arrives.
    spawn_yaw: u8,
    on_ground: Option<bool>,
    living: bool,
    /// Metadata packets and the indices each still sets.
    metadata: Vec<(usize, Vec<u8>)>,
    equipment: HashMap<i16, usize>,
    head: Option<usize>,
    velocity: Option<usize>,
    /// Every effect packet since the effect was last removed, by effect id.
    effects: HashMap<i8, Vec<usize>>,
    /// Attribute packets and the keys each still sets.
    properties: Vec<(usize, Vec<String>)>,
    death: Option<usize>,
    debug: Option<usize>,
    /// The player's last hurt status.
    hurt: Option<usize>,
    bed: Option<usize>,
    /// Ride (0) and leash (1) links, with the vehicle or holder.
    attach: [Option<(usize, i32)>; 2],
}

impl Ent {
    /// Every kept record of this entity.
    fn items(&self) -> Vec<usize> {
        let mut items: Vec<usize> = self.spawn.into_iter().collect();
        items.extend(self.metadata.iter().map(|(i, _)| *i));
        items.extend(self.equipment.values().copied());
        items.extend(self.head);
        items.extend(self.velocity);
        items.extend(self.effects.values().flatten().copied());
        items.extend(self.properties.iter().map(|(i, _)| *i));
        items.extend(self.death);
        items.extend(self.debug);
        items.extend(self.hurt);
        items.extend(self.bed);
        items.extend(self.attach.iter().flatten().map(|(i, _)| *i));
        items
    }
}

/// Keys of the state that one packet sets whole (the last one wins).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Join,
    SameRespawn,
    WorldRespawn,
    Time,
    SpawnPosition,
    Experience,
    HeldItem,
    Abilities,
    Difficulty,
    Camera,
    PositionLook,
    HeaderFooter,
    Brand,
    ActionBar,
    Raining,
    RainLevel,
    ThunderLevel,
    GameMode,
    OpenWindow,
    WindowItems,
    Slot(i16),
    BorderInit,
    BorderSize,
    BorderCenter,
    BorderWarnTime,
    BorderWarnBlocks,
    BlockBreak(i32),
    Display(i8),
    TeamInfo(String),
}

impl Key {
    /// Keys a world reset (a join, a respawn into another dimension) makes moot.
    fn world_scoped(&self) -> bool {
        matches!(
            self,
            Key::Time
                | Key::SpawnPosition
                | Key::Raining
                | Key::RainLevel
                | Key::ThunderLevel
                | Key::BorderInit
                | Key::BorderSize
                | Key::BorderCenter
                | Key::BorderWarnTime
                | Key::BorderWarnBlocks
                | Key::BlockBreak(_)
        )
    }
}

/// The recorded screen, folded like `nw_rb_apply_gui` applies it.
#[derive(Debug, Default)]
struct ScreenFold {
    seen: bool,
    state: ScreenState,
    pointer: Option<(i16, i16)>,
    layout: Option<EffectLayout>,
    container: Vec<Option<ItemStack>>,
    carried: Option<ItemStack>,
}

/// A team's records: its creation and member changes, and its last info update.
#[derive(Debug, Default)]
struct TeamFold {
    items: Vec<usize>,
    /// Its packets took players out of other teams still there.
    took_players: bool,
}

/// The state built so far.
#[derive(Debug)]
pub(super) struct Fold {
    kept: Vec<Option<Kept>>,
    /// A saved state's fold keeps the file's records by their place: the
    /// place of the record being folded (`None`: a clip's fold, which keeps their bytes).
    place: Option<u64>,
    stamp: Stamp,
    /// Inside a cut clip's own state (between its clock and its player record): records keep
    /// that clock's time rather than their own.
    in_state: bool,
    /// `Playback::applied` as the seek leaves it.
    applied: TickPos,
    dimension: Option<i32>,
    local_id: Option<i32>,
    columns: HashMap<(i32, i32), Column>,
    /// Bulks kept whole, and how many of their columns still hold them.
    bulks: HashMap<usize, usize>,
    /// Writes into the shared blank chunk (columns not loaded).
    blank: Vec<usize>,
    maps: HashMap<i32, Vec<usize>>,
    entities: HashMap<i32, Ent>,
    local: Ent,
    keyed: HashMap<Key, usize>,
    chat: VecDeque<usize>,
    objectives: HashMap<String, Vec<usize>>,
    scores: HashMap<(String, String), usize>,
    teams: HashMap<String, TeamFold>,
    /// The team each player is in, as the client's scoreboard has it.
    team_of: HashMap<String, String>,
    /// The records of removed teams that took players from others (and their removals).
    removed_teams: Vec<usize>,
    /// Tab-list updates (latency, game mode, display name): the entries each still sets.
    tab_updates: HashMap<usize, usize>,
    tab_owner: HashMap<(uuid::Uuid, u8), usize>,
    /// Health packets: the last hit (the packet before it and its own), the last change of
    /// health (the same pair, a regeneration's: it restarts the hurt timer too), then the last
    /// one.
    hit: Option<(usize, usize)>,
    health_change: Option<(usize, usize)>,
    last_health: Option<(usize, f32)>,
    sprint: SprintFold,
    last_tick: Option<TickRecord>,
    /// The last tick was this sub-tick of the 60 TPS mode (the next
    /// sub-tick record is coded against it).
    last_sub: Option<SubTickRecord>,
    /// Where among the kept records the last tick ran (its player record goes there).
    last_tick_at: usize,
    held_slot: Option<u8>,
    held_changed_at: Option<u64>,
    session: Option<SessionRecord>,
    hud_hidden: Option<bool>,
    glint: u64,
    glint_before_lead: u64,
    vignette: f32,
    lead: Option<(ReplayTime, FrameRecord)>,
    /// What the state carries of other kinds: the table, the latest record
    /// per (kind, key), and the recent ones (`Keep::Within`) with their times.
    carried: &'static [Carry],
    carry_from: ReplayTime,
    latest: BTreeMap<(u8, u32), Vec<u8>>,
    recent: VecDeque<Record>,
    inventory: BTreeMap<u8, Option<ItemStack>>,
    screen: ScreenFold,
}

impl Default for Fold {
    fn default() -> Fold {
        Fold {
            kept: Vec::new(),
            place: None,
            stamp: Stamp::default(),
            in_state: false,
            applied: TickPos::whole(0),
            dimension: None,
            local_id: None,
            columns: HashMap::new(),
            bulks: HashMap::new(),
            blank: Vec::new(),
            maps: HashMap::new(),
            entities: HashMap::new(),
            local: Ent::default(),
            keyed: HashMap::new(),
            chat: VecDeque::new(),
            objectives: HashMap::new(),
            scores: HashMap::new(),
            teams: HashMap::new(),
            team_of: HashMap::new(),
            removed_teams: Vec::new(),
            tab_updates: HashMap::new(),
            tab_owner: HashMap::new(),
            hit: None,
            health_change: None,
            last_health: None,
            sprint: SprintFold::default(),
            last_tick: None,
            last_sub: None,
            last_tick_at: 0,
            held_slot: None,
            held_changed_at: None,
            session: None,
            hud_hidden: None,
            glint: 0,
            glint_before_lead: 0,
            // Vanilla starts the vignette fully dark (`index_records`).
            vignette: 1.0,
            lead: None,
            carried: CARRIED_KINDS,
            carry_from: 0,
            latest: BTreeMap::new(),
            recent: VecDeque::new(),
            inventory: BTreeMap::new(),
            screen: ScreenFold::default(),
        }
    }
}

/// Drop kept record `i`.
fn forget(kept: &mut [Option<Kept>], i: usize) {
    if let Some(slot) = kept.get_mut(i) {
        *slot = None;
    }
}

/// Put `new` in `slot`, dropping what was there.
fn replace(kept: &mut [Option<Kept>], slot: &mut Option<usize>, new: usize) {
    if let Some(old) = slot.replace(new) {
        forget(kept, old);
    }
}

/// The packet id at the front of a recorded packet.
fn packet_id(payload: &[u8]) -> Option<i32> {
    let mut id = 0i32;
    for (index, byte) in payload.iter().enumerate().take(5) {
        id |= i32::from(byte & 0x7F) << (7 * index);
        if byte & 0x80 == 0 {
            return Some(id);
        }
    }
    None
}

/// A packet as the recorder stores it: id varint, then the body.
fn encode(packet: &S2CPlay) -> Vec<u8> {
    let mut buf = PacketBuffer::new();
    buf.write_varint(packet.id());
    packet.write(&mut buf);
    buf.as_slice().to_vec()
}

/// The column holding block `x`, `z`.
fn column_of(x: i32, z: i32) -> (i32, i32) {
    (x >> 4, z >> 4)
}

/// One column of a chunk bulk as the full chunk packet the world builds the same column from
/// (when the bulk's sky light matches the world's: see the bulk's split in `Fold::packet`).
pub(super) fn bulk_column(column: mc_protocol::chunk::ChunkBulkColumn) -> S2CPlay {
    S2CPlay::ChunkData(mc_protocol::chunk::ChunkData {
        chunk_x: column.chunk_x,
        chunk_z: column.chunk_z,
        ground_up_continuous: true,
        primary_bit_mask: column.primary_bit_mask,
        data: column.data,
    })
}

impl Fold {
    /// The fold behind a recording's saved states: it keeps records by
    /// their place in the file ([`Fold::set_place`]), and carries no other kinds (a full file
    /// holds them all; playback indexes them from there).
    pub(super) fn for_saved_states() -> Fold {
        Fold {
            place: Some(0),
            carried: &[],
            ..Fold::default()
        }
    }

    /// The record about to be folded is the file's record at `place`.
    pub(super) fn set_place(&mut self, place: u64) {
        if self.place.is_some() {
            self.place = Some(place);
        }
    }

    /// The next record is at `time`.
    pub(super) fn at(&mut self, time: ReplayTime) {
        if !self.in_state {
            self.stamp.time = i64::try_from(time).unwrap_or(i64::MAX);
        }
    }

    fn keep(&mut self, body: Body) -> usize {
        self.kept.push(Some(Kept {
            stamp: self.stamp,
            body,
        }));
        self.kept.len() - 1
    }

    /// Keep the record being folded (`payload` is its bytes): by its place in a saved state's
    /// fold, by its bytes in a clip's.
    fn keep_bytes(&mut self, payload: &[u8]) -> usize {
        let body = match self.place {
            Some(place) => Body::Ref(place),
            None => Body::Bytes(payload.to_vec()),
        };
        self.keep(body)
    }

    /// Keep `payload` as the one record for `key`.
    fn keep_keyed(&mut self, key: Key, payload: &[u8]) {
        let i = self.keep_bytes(payload);
        if let Some(old) = self.keyed.insert(key, i) {
            forget(&mut self.kept, old);
        }
    }

    fn forget_key(&mut self, key: &Key) {
        if let Some(old) = self.keyed.remove(key) {
            forget(&mut self.kept, old);
        }
    }

    pub(super) fn tick(&mut self, tick: TickRecord) {
        self.stamp.tick = Some(tick.client_tick);
        self.stamp.ticks_run += 1;
        self.applied = TickPos::whole(tick.client_tick);
        if let Some(player) = &tick.player {
            self.sprint.tick(player, SPRINT_TICKS);
        }
        if self.held_slot.is_some_and(|slot| slot != tick.held_slot) {
            self.held_changed_at = Some(tick.client_tick);
        }
        self.held_slot = Some(tick.held_slot);
        self.last_tick = Some(tick);
        self.last_sub = None;
        self.last_tick_at = self.kept.len();
    }

    /// A sub-tick record, decoded against the one before it (as playback
    /// decodes it); `None` for one playback cannot read either.
    pub(super) fn decode_sub_tick(&self, payload: &[u8]) -> Option<SubTickRecord> {
        SubTickRecord::decode(payload, self.last_sub.as_ref())
    }

    /// A sub-tick of the 60 TPS mode ran: a tick, but the plain
    /// countdowns count only world ticks (they run at a world tick's first sub-tick).
    pub(super) fn sub_tick(&mut self, record: SubTickRecord) {
        let client_tick = record.tick.client_tick;
        if self.stamp.tick != Some(client_tick) {
            self.stamp.ticks_run += 1;
        }
        self.stamp.tick = Some(client_tick);
        self.applied = record.position();
        if let Some(player) = &record.tick.player {
            self.sprint
                .tick(player, SPRINT_TICKS * i32::from(SUB_TICKS));
        }
        if self
            .held_slot
            .is_some_and(|slot| slot != record.tick.held_slot)
        {
            self.held_changed_at = Some(client_tick);
        }
        self.held_slot = Some(record.tick.held_slot);
        self.last_tick = Some(record.tick.clone());
        self.last_sub = Some(record);
        self.last_tick_at = self.kept.len();
    }

    pub(super) fn record(&mut self, record: &RecordRef<'_>) {
        match record.stream {
            StreamId::Packet => self.packet(record.payload),
            StreamId::Client(KIND_FRAME) => {
                if let Some(frame) = FrameRecord::decode(record.payload) {
                    self.glint_before_lead = self.glint;
                    self.glint = (self.glint + frame.glint_step_ms) % GLINT_CLOCK_PERIOD_MS;
                    if let Some(value) = frame.vignette {
                        self.vignette = value;
                    }
                    self.lead = Some((record.time, frame));
                }
            }
            StreamId::Client(KIND_SESSION) => {
                if let Some(session) = SessionRecord::decode(record.payload) {
                    self.glint = session.glint_ms % GLINT_CLOCK_PERIOD_MS;
                    self.hud_hidden = Some(session.hud_hidden);
                    self.session = Some(session);
                }
            }
            StreamId::Client(KIND_EVENT) => {
                if let Some(EventRecord::HudHidden(hidden)) = EventRecord::decode(record.payload) {
                    self.hud_hidden = Some(hidden);
                }
            }
            StreamId::Client(KIND_INVENTORY) => {
                if let Some(inventory) = InventoryRecord::decode(record.payload) {
                    self.inventory.extend(inventory.slots);
                }
            }
            StreamId::Client(KIND_SCREEN) => {
                if let Some(screen) = ScreenRecord::decode(record.payload) {
                    self.screen(screen);
                }
            }
            // A clip cut from a clip: its own state's clock and player.
            StreamId::Client(KIND_STATE) => match StateOp::decode(record.payload) {
                Some(StateOp::Clock {
                    client_tick,
                    ticks_run,
                    time,
                }) => {
                    if client_tick.is_some() {
                        self.stamp.tick = client_tick;
                    }
                    self.stamp.ticks_run = self.stamp.ticks_run.saturating_add(ticks_run);
                    self.stamp.time = time;
                    self.in_state = true;
                }
                Some(StateOp::Player { tick }) => {
                    let tick = *tick;
                    self.stamp.tick = Some(tick.client_tick);
                    self.applied = TickPos::whole(tick.client_tick);
                    self.held_slot = Some(tick.held_slot);
                    if let Some(player) = &tick.player {
                        self.sprint.left = player.sprinting_ticks_left;
                        self.sprint.sprinting = player.sprinting;
                        self.sprint.echoed = None;
                        self.sprint.at_tick = self.sprint.amount;
                    }
                    self.last_tick = Some(tick);
                    self.last_sub = None;
                    self.last_tick_at = self.kept.len();
                }
                // The same for a last tick that was a sub-tick.
                Some(StateOp::SubTick { record }) => {
                    let record = *record;
                    let tick = &record.tick;
                    self.stamp.tick = Some(tick.client_tick);
                    self.applied = record.position();
                    self.held_slot = Some(tick.held_slot);
                    if let Some(player) = &tick.player {
                        self.sprint.left = player.sprinting_ticks_left;
                        self.sprint.sprinting = player.sprinting;
                        self.sprint.echoed = None;
                        self.sprint.at_tick = self.sprint.amount;
                    }
                    self.last_tick = Some(tick.clone());
                    self.last_sub = Some(record);
                    self.last_tick_at = self.kept.len();
                }
                Some(StateOp::Sprint { amount }) => {
                    self.sprint.amount = amount;
                    self.sprint.at_tick = amount;
                }
                Some(StateOp::End { .. }) => self.in_state = false,
                None => {}
            },
            // Another kind the table says to carry.
            StreamId::Client(kind) => self.carry(record, kind),
            // Sounds already played; the microphone, desktop audio and markers before the clip
            // are not part of it.
            _ => {}
        }
    }

    /// Keep a record of a kind in [`CARRIED_KINDS`] as its entry says.
    fn carry(&mut self, record: &RecordRef<'_>, kind: u8) {
        let carried = self.carried;
        let Some((entry, key)) = carried
            .iter()
            .filter(|entry| entry.kind == kind)
            .find_map(|entry| (entry.key)(record.payload).map(|key| (entry, key)))
        else {
            return;
        };
        match entry.keep {
            Keep::Latest => {
                self.latest.insert((kind, key), record.payload.to_vec());
            }
            Keep::Within(span) => {
                if record.time.saturating_add(span) < self.carry_from {
                    return;
                }
                self.recent.push_back(record.to_record());
            }
        }
    }

    /// The earliest time a record kept at its own time needs the clip to
    /// start at (`ReplayTime::MAX` when there is none).
    fn carried_from(&self) -> ReplayTime {
        self.recent
            .iter()
            .map(|record| record.time)
            .min()
            .unwrap_or(ReplayTime::MAX)
    }

    /// `nw_rb_apply_gui`'s screen half.
    fn screen(&mut self, record: ScreenRecord) {
        let screen = &mut self.screen;
        screen.seen = true;
        if let Some(state) = record.state {
            if !same_screen(&screen.state, &state) {
                screen.container.clear();
                screen.carried = None;
            }
            screen.state = state;
        }
        if let Some(pointer) = record.pointer {
            screen.pointer = Some(pointer);
        }
        if record.layout.is_some() {
            screen.layout = record.layout;
        }
        for (slot, stack) in record.slots {
            if slot == CARRIED {
                screen.carried = stack;
            } else {
                let index = usize::from(slot);
                if screen.container.len() <= index {
                    screen.container.resize(index + 1, None);
                }
                screen.container[index] = stack;
            }
        }
    }

    fn packet(&mut self, payload: &[u8]) {
        let Some(id) = packet_id(payload) else {
            return;
        };
        // What only happens (sound, particles, effects, the transport, screens that ask for
        // input) leaves no state, and is not even decoded.
        if matches!(
            id,
            0x00 | 0x28
                | 0x29
                | 0x2A
                | 0x2C
                | 0x2E
                | 0x31
                | 0x32
                | 0x36
                | 0x37
                | 0x3A
                | 0x40
                | 0x42
                | 0x46
                | 0x48
                | 0x49
        ) {
            return;
        }
        // Playback skips what it cannot decode; so does the state.
        let Ok(packet) = decode_packet(payload) else {
            return;
        };
        match packet {
            // ---- world resets ----
            S2CPlay::JoinGame(join) => {
                self.world_reset(true);
                // The first join makes a new player; a later one keeps it.
                if self.local_id.is_none() {
                    self.sprint = SprintFold::default();
                }
                self.local_id = Some(join.entity_id);
                self.dimension = Some(i32::from(join.dimension));
                self.forget_key(&Key::WorldRespawn);
                self.forget_key(&Key::SameRespawn);
                self.keep_keyed(Key::Join, payload);
            }
            S2CPlay::Respawn(respawn) => {
                // A new player: no sprint entry, its countdown at 0, and
                // the old player's flag (its watched flags are copied over).
                self.sprint.amount = None;
                self.sprint.left = 0;
                if self.dimension == Some(respawn.dimension) {
                    // A new local player in the same world. Everybody else stays as they are (a
                    // server that only refreshes a skin spawns none of them again); the old
                    // player's ride ends.
                    if let Some((ride, _)) = self.local.attach[0].take() {
                        forget(&mut self.kept, ride);
                    }
                    self.keep_keyed(Key::SameRespawn, payload);
                } else {
                    self.world_reset(false);
                    self.dimension = Some(respawn.dimension);
                    self.forget_key(&Key::SameRespawn);
                    self.keep_keyed(Key::WorldRespawn, payload);
                }
            }

            // ---- chunks and blocks ----
            S2CPlay::ChunkData(chunk) => {
                let pos = (chunk.chunk_x, chunk.chunk_z);
                if chunk.ground_up_continuous {
                    let shared_before = self.clear_column(pos);
                    if chunk.primary_bit_mask == 0 {
                        // An unload: nothing to keep, unless a shared bulk would load it.
                        if shared_before {
                            let i = self.keep_bytes(payload);
                            self.columns.entry(pos).or_default().load = Some(Load::Unload(i));
                        } else {
                            self.columns.remove(&pos);
                        }
                    } else {
                        let i = self.keep_bytes(payload);
                        self.columns.entry(pos).or_default().load = Some(Load::Own(i));
                    }
                } else {
                    let i = self.keep_bytes(payload);
                    self.change(pos, i);
                }
            }
            S2CPlay::MapChunkBulk(bulk) => {
                // Split into its columns, each one then superseded on its own: what the world
                // builds from a bulk column and from a full chunk packet is the same when the
                // bulk's sky light matches the world's (`apply_chunk_data` reads the world's).
                let world_sky = self.dimension.is_none_or(|dimension| dimension == 0);
                let split = bulk.has_sky_light == world_sky
                    && bulk
                        .columns
                        .iter()
                        .all(|column| column.primary_bit_mask != 0);
                if split {
                    for (index, column) in bulk.columns.into_iter().enumerate() {
                        let pos = (column.chunk_x, column.chunk_z);
                        self.clear_column(pos);
                        // A saved state names the column in the file's bulk.
                        let body = match (self.place, u16::try_from(index)) {
                            (Some(place), Ok(index)) => Body::Column(place, index),
                            _ => Body::Bytes(encode(&bulk_column(column))),
                        };
                        let i = self.keep(body);
                        self.columns.entry(pos).or_default().load = Some(Load::Own(i));
                    }
                } else {
                    let i = self.keep_bytes(payload);
                    let mut live = 0;
                    for column in &bulk.columns {
                        let pos = (column.chunk_x, column.chunk_z);
                        self.clear_column(pos);
                        let column = self.columns.entry(pos).or_default();
                        column.load = Some(Load::Bulk(i));
                        column.under.push(i);
                        live += 1;
                    }
                    self.bulks.insert(i, live);
                }
            }
            S2CPlay::MultiBlockChange(change) => {
                let i = self.keep_bytes(payload);
                self.change((change.chunk_x, change.chunk_z), i);
            }
            S2CPlay::BlockChange(change) => {
                let i = self.keep_bytes(payload);
                self.change(column_of(change.position.x, change.position.z), i);
            }
            S2CPlay::Explosion(explosion) => {
                // The blocks it cleared, as the block changes they are (`set_block` to air):
                // its particles, sound and push are not state.
                for position in crate::sync::dispatch::explosion_affected_positions(&explosion) {
                    let packet = S2CPlay::BlockChange(s2c::BlockChange {
                        position,
                        block_state_id: 0,
                    });
                    let i = self.keep(Body::Bytes(encode(&packet)));
                    self.change(column_of(position.x, position.z), i);
                }
            }
            S2CPlay::BlockAction(action) => {
                // A chest's lid stays open while players look in it; every other block action
                // (note blocks, pistons) is an animation.
                if matches!(action.block_id, 54 | 130 | 146) {
                    let p = action.position;
                    let pos = column_of(p.x, p.z);
                    if self.columns.get(&pos).is_some_and(Column::loaded) {
                        let i = self.keep_bytes(payload);
                        let column = self.columns.entry(pos).or_default();
                        if let Some(old) = column.chests.insert((p.x, p.y, p.z), i) {
                            forget(&mut self.kept, old);
                        }
                    }
                }
            }
            S2CPlay::UpdateSign(sign) => {
                let p = sign.position;
                let pos = column_of(p.x, p.z);
                if self.columns.get(&pos).is_some_and(Column::loaded) {
                    let i = self.keep_bytes(payload);
                    let column = self.columns.entry(pos).or_default();
                    if let Some(old) = column.signs.insert((p.x, p.y, p.z), i) {
                        forget(&mut self.kept, old);
                    }
                } else {
                    // Its column is not loaded: the client writes "Unable to locate sign at ..."
                    // into the chat, a line like any other.
                    self.keep_chat(payload);
                }
            }
            S2CPlay::UpdateTileEntity(tile) => {
                let p = tile.position;
                let pos = column_of(p.x, p.z);
                if self.columns.get(&pos).is_some_and(Column::loaded) {
                    let i = self.keep_bytes(payload);
                    let column = self.columns.entry(pos).or_default();
                    if let Some(old) = column.tiles.insert((p.x, p.y, p.z, tile.action), i) {
                        forget(&mut self.kept, old);
                    }
                }
            }
            S2CPlay::BlockBreakAnimation(crack) => {
                let key = Key::BlockBreak(crack.breaker_id);
                if crack.progress <= 9 {
                    self.keep_keyed(key, payload);
                } else {
                    self.forget_key(&key);
                }
            }
            S2CPlay::Maps(map) => {
                // Every packet replaces the icons and paints a region; one that paints the
                // whole map makes the ones before it moot.
                let whole = map.update.as_ref().is_some_and(|update| {
                    update.min_x == 0
                        && update.min_y == 0
                        && update.width == 128
                        && update.height == 128
                });
                let i = self.keep_bytes(payload);
                let list = self.maps.entry(map.map_id).or_default();
                if whole {
                    for old in list.drain(..) {
                        forget(&mut self.kept, old);
                    }
                }
                list.push(i);
            }

            // ---- entities ----
            S2CPlay::SpawnPlayer(spawn) => {
                let (id, pos, yaw, pitch) = (
                    spawn.entity_id,
                    [spawn.x, spawn.y, spawn.z],
                    spawn.yaw.0,
                    spawn.pitch.0,
                );
                self.spawn(
                    id,
                    pos,
                    (yaw, pitch),
                    true,
                    Some(S2CPlay::SpawnPlayer(spawn)),
                    payload,
                );
            }
            S2CPlay::SpawnMob(spawn) => {
                let (id, pos, yaw, pitch) = (
                    spawn.entity_id,
                    [spawn.x, spawn.y, spawn.z],
                    spawn.yaw.0,
                    spawn.pitch.0,
                );
                self.spawn(
                    id,
                    pos,
                    (yaw, pitch),
                    true,
                    Some(S2CPlay::SpawnMob(spawn)),
                    payload,
                );
            }
            S2CPlay::SpawnObject(spawn) => {
                let (id, pos, yaw, pitch) = (
                    spawn.entity_id,
                    [spawn.x, spawn.y, spawn.z],
                    spawn.yaw.0,
                    spawn.pitch.0,
                );
                self.spawn(
                    id,
                    pos,
                    (yaw, pitch),
                    false,
                    Some(S2CPlay::SpawnObject(spawn)),
                    payload,
                );
            }
            S2CPlay::SpawnExperienceOrb(spawn) => {
                let (id, pos) = (spawn.entity_id, [spawn.x, spawn.y, spawn.z]);
                self.spawn(
                    id,
                    pos,
                    (0, 0),
                    false,
                    Some(S2CPlay::SpawnExperienceOrb(spawn)),
                    payload,
                );
            }
            S2CPlay::SpawnPainting(spawn) => {
                // Hanging art never moves: kept as it came.
                self.spawn(spawn.entity_id, [0; 3], (0, 0), false, None, payload);
            }
            S2CPlay::Entity(movement) => {
                if let Some(ent) = self.entities.get_mut(&movement.entity_id) {
                    // java: the bare S14 clears `onGround` (see `dispatch`).
                    ent.on_ground = Some(false);
                }
            }
            S2CPlay::EntityRelMove(movement) => {
                if let Some(ent) = self.entities.get_mut(&movement.entity_id) {
                    ent.moved([movement.delta_x, movement.delta_y, movement.delta_z]);
                    ent.on_ground = Some(movement.on_ground);
                }
            }
            S2CPlay::EntityLook(look) => {
                if let Some(ent) = self.entities.get_mut(&look.entity_id) {
                    ent.yaw = look.yaw.0;
                    ent.pitch = look.pitch.0;
                    ent.on_ground = Some(look.on_ground);
                }
            }
            S2CPlay::EntityLookAndRelMove(movement) => {
                if let Some(ent) = self.entities.get_mut(&movement.entity_id) {
                    ent.moved([movement.delta_x, movement.delta_y, movement.delta_z]);
                    ent.yaw = movement.yaw.0;
                    ent.pitch = movement.pitch.0;
                    ent.on_ground = Some(movement.on_ground);
                }
            }
            S2CPlay::EntityTeleport(teleport) => {
                if let Some(ent) = self.entities.get_mut(&teleport.entity_id) {
                    ent.server = [teleport.x, teleport.y, teleport.z];
                    ent.yaw = teleport.yaw.0;
                    ent.pitch = teleport.pitch.0;
                    ent.on_ground = Some(teleport.on_ground);
                }
            }
            S2CPlay::EntityHeadLook(head) => {
                if self.has_entity(head.entity_id) {
                    let i = self.keep_bytes(payload);
                    let kept = &mut self.kept;
                    if let Some(ent) = ent_of(
                        self.local_id,
                        &mut self.local,
                        &mut self.entities,
                        head.entity_id,
                    ) {
                        replace(kept, &mut ent.head, i);
                    }
                }
            }
            S2CPlay::EntityVelocity(velocity) => {
                // The local player's push is in its recorded state.
                if self.local_id != Some(velocity.entity_id)
                    && self.entities.contains_key(&velocity.entity_id)
                {
                    let i = self.keep_bytes(payload);
                    let kept = &mut self.kept;
                    if let Some(ent) = self.entities.get_mut(&velocity.entity_id) {
                        replace(kept, &mut ent.velocity, i);
                    }
                }
            }
            S2CPlay::DestroyEntities(destroy) => {
                for id in destroy.entity_ids {
                    self.remove_entity(id);
                }
            }
            S2CPlay::CollectItem(collect) => self.remove_entity(collect.collected_entity_id),
            S2CPlay::EntityMetadata(metadata) => {
                if !self.has_entity(metadata.entity_id) {
                    return;
                }
                if self.local_id == Some(metadata.entity_id) {
                    // A server's echo of the player's sprint flag.
                    let flags = metadata
                        .metadata
                        .iter()
                        .rev()
                        .find(|entry| entry.index == 0);
                    if let Some(entry) = flags {
                        self.sprint.echoed = Some(matches!(
                            entry.value,
                            mc_protocol::MetadataValue::Byte(flags) if flags & 0x08 != 0
                        ));
                    }
                }
                let indices: Vec<u8> = metadata.metadata.iter().map(|entry| entry.index).collect();
                if indices.is_empty() {
                    return;
                }
                let i = self.keep_bytes(payload);
                let kept = &mut self.kept;
                let Some(ent) = ent_of(
                    self.local_id,
                    &mut self.local,
                    &mut self.entities,
                    metadata.entity_id,
                ) else {
                    return;
                };
                for (item, set) in &mut ent.metadata {
                    set.retain(|index| !indices.contains(index));
                    if set.is_empty() {
                        forget(kept, *item);
                    }
                }
                ent.metadata.retain(|(_, set)| !set.is_empty());
                ent.metadata.push((i, indices));
            }
            S2CPlay::EntityEquipment(equipment) => {
                if !self.has_entity(equipment.entity_id) {
                    return;
                }
                let i = self.keep_bytes(payload);
                let kept = &mut self.kept;
                if let Some(ent) = ent_of(
                    self.local_id,
                    &mut self.local,
                    &mut self.entities,
                    equipment.entity_id,
                ) {
                    if let Some(old) = ent.equipment.insert(equipment.equipment_slot, i) {
                        forget(kept, old);
                    }
                }
            }
            S2CPlay::EntityEffect(effect) => {
                if !self.has_entity(effect.entity_id) {
                    return;
                }
                let i = self.keep_bytes(payload);
                if let Some(ent) = ent_of(
                    self.local_id,
                    &mut self.local,
                    &mut self.entities,
                    effect.entity_id,
                ) {
                    ent.effects.entry(effect.effect_id).or_default().push(i);
                }
            }
            S2CPlay::RemoveEntityEffect(effect) => {
                let kept = &mut self.kept;
                if let Some(ent) = ent_of(
                    self.local_id,
                    &mut self.local,
                    &mut self.entities,
                    effect.entity_id,
                ) {
                    if let Some(list) = ent.effects.remove(&(effect.effect_id as i8)) {
                        for old in list {
                            forget(kept, old);
                        }
                    }
                }
            }
            S2CPlay::EntityProperties(properties) => {
                if !self.has_entity(properties.entity_id) {
                    return;
                }
                if self.local_id == Some(properties.entity_id) {
                    if let Some(entry) = crate::session::local_sprint_entry(&properties.properties)
                    {
                        self.sprint.amount = entry;
                    }
                }
                let keys: Vec<String> = properties
                    .properties
                    .iter()
                    .map(|property| property.key.clone())
                    .collect();
                if keys.is_empty() {
                    return;
                }
                let i = self.keep_bytes(payload);
                let kept = &mut self.kept;
                if let Some(ent) = ent_of(
                    self.local_id,
                    &mut self.local,
                    &mut self.entities,
                    properties.entity_id,
                ) {
                    for (item, set) in &mut ent.properties {
                        set.retain(|key| !keys.contains(key));
                        if set.is_empty() {
                            forget(kept, *item);
                        }
                    }
                    ent.properties.retain(|(_, set)| !set.is_empty());
                    ent.properties.push((i, keys));
                }
            }
            S2CPlay::EntityStatus(status) => {
                let local = self.local_id == Some(status.entity_id);
                // Death lasts until the entity goes; the reduced-debug flags are the player's;
                // the player's last hurt starts its hurt timers, which run on to the start.
                // Every other status is an animation or a sound.
                let debug = local && matches!(status.opcode, 22 | 23);
                let hurt = local && status.opcode == 2;
                if !(status.opcode == 3 || debug || hurt) || !self.has_entity(status.entity_id) {
                    return;
                }
                let i = self.keep_bytes(payload);
                let kept = &mut self.kept;
                if let Some(ent) = ent_of(
                    self.local_id,
                    &mut self.local,
                    &mut self.entities,
                    status.entity_id,
                ) {
                    let slot = if debug {
                        &mut ent.debug
                    } else if hurt {
                        &mut ent.hurt
                    } else {
                        &mut ent.death
                    };
                    replace(kept, slot, i);
                }
            }
            S2CPlay::EntityAttach(attach) => {
                let link = match attach.attach_type {
                    s2c::AttachType::Vehicle => 0,
                    s2c::AttachType::Leash => 1,
                    s2c::AttachType::Unknown(_) => return,
                };
                if !self.has_entity(attach.entity_id) {
                    return;
                }
                let detach = attach.vehicle_entity_id == -1 && !self.entities.contains_key(&-1);
                let i = (!detach).then(|| self.keep_bytes(payload));
                let kept = &mut self.kept;
                if let Some(ent) = ent_of(
                    self.local_id,
                    &mut self.local,
                    &mut self.entities,
                    attach.entity_id,
                ) {
                    if let Some((old, _)) = ent.attach[link].take() {
                        forget(kept, old);
                    }
                    ent.attach[link] = i.map(|i| (i, attach.vehicle_entity_id));
                }
            }
            S2CPlay::UseBed(bed) => {
                if !self.has_entity(bed.player_id) {
                    return;
                }
                let i = self.keep_bytes(payload);
                let kept = &mut self.kept;
                if let Some(ent) = ent_of(
                    self.local_id,
                    &mut self.local,
                    &mut self.entities,
                    bed.player_id,
                ) {
                    replace(kept, &mut ent.bed, i);
                }
            }
            S2CPlay::Animation(animation) => {
                // Leaving a bed ends the sleep; the other animations are only that.
                if animation.animation_type == 2 {
                    let kept = &mut self.kept;
                    if let Some(ent) = ent_of(
                        self.local_id,
                        &mut self.local,
                        &mut self.entities,
                        animation.entity_id,
                    ) {
                        if let Some(old) = ent.bed.take() {
                            forget(kept, old);
                        }
                    }
                }
            }

            // ---- the player, the world's clock and weather ----
            S2CPlay::TimeUpdate(_) => self.keep_keyed(Key::Time, payload),
            S2CPlay::SpawnPosition(_) => self.keep_keyed(Key::SpawnPosition, payload),
            S2CPlay::UpdateHealth(health) => self.health(health.health, payload),
            S2CPlay::SetExperience(_) => self.keep_keyed(Key::Experience, payload),
            S2CPlay::HeldItemChange(_) => self.keep_keyed(Key::HeldItem, payload),
            S2CPlay::PlayerAbilities(_) => self.keep_keyed(Key::Abilities, payload),
            S2CPlay::ServerDifficulty(_) => self.keep_keyed(Key::Difficulty, payload),
            S2CPlay::Camera(_) => self.keep_keyed(Key::Camera, payload),
            S2CPlay::PlayerPositionLook(_) => self.keep_keyed(Key::PositionLook, payload),
            S2CPlay::PlayerListHeaderFooter(_) => self.keep_keyed(Key::HeaderFooter, payload),
            S2CPlay::ChangeGameState(state) => match state.reason {
                s2c::GameStateReason::InvalidBed => self.keep_chat(payload),
                s2c::GameStateReason::BeginRaining | s2c::GameStateReason::EndRaining => {
                    self.keep_keyed(Key::Raining, payload);
                }
                s2c::GameStateReason::RainLevelChange => self.keep_keyed(Key::RainLevel, payload),
                s2c::GameStateReason::ThunderLevelChange => {
                    self.keep_keyed(Key::ThunderLevel, payload);
                }
                s2c::GameStateReason::ChangeGameMode => self.keep_keyed(Key::GameMode, payload),
                // Credits, the demo screen, the arrow ding, the guardian's face: moments.
                _ => {}
            },
            S2CPlay::WorldBorder(border) => match border {
                s2c::WorldBorder::Initialize { .. } => {
                    for key in [
                        Key::BorderSize,
                        Key::BorderCenter,
                        Key::BorderWarnTime,
                        Key::BorderWarnBlocks,
                    ] {
                        self.forget_key(&key);
                    }
                    self.keep_keyed(Key::BorderInit, payload);
                }
                s2c::WorldBorder::SetSize { .. } | s2c::WorldBorder::LerpSize { .. } => {
                    self.keep_keyed(Key::BorderSize, payload);
                }
                s2c::WorldBorder::SetCenter { .. } => self.keep_keyed(Key::BorderCenter, payload),
                s2c::WorldBorder::SetWarningTime { .. } => {
                    self.keep_keyed(Key::BorderWarnTime, payload);
                }
                s2c::WorldBorder::SetWarningBlocks { .. } => {
                    self.keep_keyed(Key::BorderWarnBlocks, payload);
                }
            },

            // ---- chat, titles ----
            S2CPlay::Chat(chat) => {
                if chat.position == 2 {
                    self.keep_keyed(Key::ActionBar, payload);
                } else {
                    self.keep_chat(payload);
                }
            }
            // Every title packet as it came: what the HUD shows follows vanilla's quirks (a reset
            // clears the title but keeps the subtitle and restarts the timer from the old times,
            // a clear only sets the times to zero, new times restart a title still showing),
            // which only the packets in their order, each at its tick, reproduce. They are few.
            S2CPlay::Title(_) => {
                self.keep_bytes(payload);
            }

            // ---- windows ----
            S2CPlay::OpenWindow(_) => self.keep_keyed(Key::OpenWindow, payload),
            S2CPlay::WindowItems(items) => {
                // The player's inventory (window 0); the recorded inventory record ends the
                // state with what it showed. Other windows are drawn from the screen record.
                if items.window_id == 0 {
                    let slots: Vec<Key> = self
                        .keyed
                        .keys()
                        .filter(|key| matches!(key, Key::Slot(_)))
                        .cloned()
                        .collect();
                    for key in slots {
                        self.forget_key(&key);
                    }
                    self.keep_keyed(Key::WindowItems, payload);
                }
            }
            S2CPlay::SetSlot(slot) => {
                if slot.window_id == 0 {
                    self.keep_keyed(Key::Slot(slot.slot), payload);
                }
            }

            // ---- tab list, scoreboard, brand ----
            S2CPlay::PlayerListItem(item) => self.tab_list(&item, payload),
            S2CPlay::ScoreboardObjective(objective) => match objective.mode {
                s2c::ScoreboardObjectiveMode::Remove => {
                    if let Some(list) = self.objectives.remove(&objective.objective_name) {
                        for old in list {
                            forget(&mut self.kept, old);
                        }
                    }
                    let name = objective.objective_name;
                    let gone: Vec<(String, String)> = self
                        .scores
                        .keys()
                        .filter(|(_, of)| *of == name)
                        .cloned()
                        .collect();
                    for key in gone {
                        if let Some(old) = self.scores.remove(&key) {
                            forget(&mut self.kept, old);
                        }
                    }
                }
                _ => {
                    let i = self.keep_bytes(payload);
                    self.objectives
                        .entry(objective.objective_name)
                        .or_default()
                        .push(i);
                }
            },
            S2CPlay::UpdateScore(score) => match score.action {
                s2c::UpdateScoreAction::Change { .. } => {
                    let i = self.keep_bytes(payload);
                    if let Some(old) = self
                        .scores
                        .insert((score.player_name, score.objective_name), i)
                    {
                        forget(&mut self.kept, old);
                    }
                }
                s2c::UpdateScoreAction::Remove => {
                    let all = score.objective_name.is_empty();
                    let gone: Vec<(String, String)> = self
                        .scores
                        .keys()
                        .filter(|(player, objective)| {
                            *player == score.player_name
                                && (all || *objective == score.objective_name)
                        })
                        .cloned()
                        .collect();
                    for key in gone {
                        if let Some(old) = self.scores.remove(&key) {
                            forget(&mut self.kept, old);
                        }
                    }
                }
            },
            S2CPlay::DisplayScoreboard(display) => {
                self.keep_keyed(Key::Display(display.position), payload);
            }
            S2CPlay::Teams(team) => {
                let name = team.team_name;
                match team.action {
                    s2c::TeamsAction::Remove => {
                        self.team_of.retain(|_, of| *of != name);
                        if let Some(fold) = self.teams.remove(&name) {
                            if fold.took_players {
                                // It took players from other teams: without its packets they
                                // would be back in those, so they stay, and its removal too.
                                let i = self.keep_bytes(payload);
                                self.removed_teams.extend(fold.items);
                                self.removed_teams.push(i);
                            } else {
                                for old in fold.items {
                                    forget(&mut self.kept, old);
                                }
                            }
                        }
                        self.forget_key(&Key::TeamInfo(name));
                    }
                    s2c::TeamsAction::UpdateInfo { .. } => {
                        self.keep_keyed(Key::TeamInfo(name), payload);
                    }
                    s2c::TeamsAction::Create { players, .. }
                    | s2c::TeamsAction::AddPlayers { players } => {
                        let i = self.keep_bytes(payload);
                        // `Scoreboard.addPlayerToTeam` takes a player out of their team first.
                        let mut took_players = false;
                        for player in players {
                            if let Some(old) = self.team_of.insert(player, name.clone()) {
                                took_players |= old != name && self.teams.contains_key(&old);
                            }
                        }
                        let fold = self.teams.entry(name).or_default();
                        fold.items.push(i);
                        fold.took_players |= took_players;
                    }
                    s2c::TeamsAction::RemovePlayers { players } => {
                        let i = self.keep_bytes(payload);
                        for player in players {
                            if self.team_of.get(&player) == Some(&name) {
                                self.team_of.remove(&player);
                            }
                        }
                        self.teams.entry(name).or_default().items.push(i);
                    }
                    s2c::TeamsAction::Unknown(_) => {
                        let i = self.keep_bytes(payload);
                        self.teams.entry(name).or_default().items.push(i);
                    }
                }
            }
            S2CPlay::PluginMessage(message) => {
                if message.channel == "MC|Brand" {
                    self.keep_keyed(Key::Brand, payload);
                }
            }

            // Everything else is a moment (sounds, particles, the transport...), dropped above
            // without decoding; anything new is kept as it came, which is never wrong.
            _ => {
                self.keep_bytes(payload);
            }
        }
    }

    /// `S06`: the player's health, food and saturation. The last one sets them; the last hit
    /// (a packet with less health than the one before it, and that one) sets how much the hit
    /// took and starts the hurt timers, and the last change of health (the same pair, or a
    /// regeneration's: it restarts the hurt timer at half) sets that timer; they then run on to
    /// the start.
    fn health(&mut self, health: f32, payload: &[u8]) {
        let i = self.keep_bytes(payload);
        let Some((before, before_health)) = self.last_health.replace((i, health)) else {
            return;
        };
        let pairs = [self.hit, self.health_change];
        if health < before_health {
            self.hit = Some((before, i));
        }
        if health != before_health {
            self.health_change = Some((before, i));
        }
        let held = [self.hit, self.health_change];
        let old = pairs.into_iter().flatten().flat_map(|(a, b)| [a, b]);
        for old in old.chain([before]) {
            let still = held.iter().flatten().any(|&(a, b)| a == old || b == old);
            if old != i && !still {
                forget(&mut self.kept, old);
            }
        }
    }

    fn keep_chat(&mut self, payload: &[u8]) {
        let i = self.keep_bytes(payload);
        self.chat.push_back(i);
        while self.chat.len() > CHAT_KEPT {
            if let Some(old) = self.chat.pop_front() {
                forget(&mut self.kept, old);
            }
        }
    }

    /// The tab list: additions and removals stay as they came; an update of a player's latency,
    /// game mode or display name goes once every entry in it is set again later.
    fn tab_list(&mut self, item: &s2c::PlayerListItem, payload: &[u8]) {
        use s2c::PlayerListItem as Item;
        const LATENCY: u8 = 0;
        const GAME_MODE: u8 = 1;
        const DISPLAY: u8 = 2;
        let (writes, update): (Vec<(uuid::Uuid, u8)>, bool) = match item {
            Item::AddPlayer(entries) => (
                entries
                    .iter()
                    .flat_map(|e| [(e.uuid, LATENCY), (e.uuid, GAME_MODE), (e.uuid, DISPLAY)])
                    .collect(),
                false,
            ),
            Item::RemovePlayer(uuids) => (
                uuids
                    .iter()
                    .flat_map(|u| [(*u, LATENCY), (*u, GAME_MODE), (*u, DISPLAY)])
                    .collect(),
                false,
            ),
            Item::UpdateLatency(entries) => {
                (entries.iter().map(|e| (e.uuid, LATENCY)).collect(), true)
            }
            Item::UpdateGameMode(entries) => {
                (entries.iter().map(|e| (e.uuid, GAME_MODE)).collect(), true)
            }
            Item::UpdateDisplayName(entries) => {
                (entries.iter().map(|e| (e.uuid, DISPLAY)).collect(), true)
            }
        };
        let i = self.keep_bytes(payload);
        if update {
            self.tab_updates.insert(i, writes.len());
        }
        for write in writes {
            let previous = if update {
                self.tab_owner.insert(write, i)
            } else {
                self.tab_owner.remove(&write)
            };
            if let Some(previous) = previous {
                if let Some(left) = self.tab_updates.get_mut(&previous) {
                    *left = left.saturating_sub(1);
                    if *left == 0 {
                        self.tab_updates.remove(&previous);
                        forget(&mut self.kept, previous);
                    }
                }
            }
        }
    }

    // ---- world ----

    /// A join, or a respawn into another dimension: a new world, so its chunks, entities,
    /// clock, weather and border go (a join takes the scoreboard too).
    fn world_reset(&mut self, join: bool) {
        let positions: Vec<(i32, i32)> = self.columns.keys().copied().collect();
        for pos in positions {
            self.clear_column(pos);
        }
        self.columns.clear();
        for (bulk, _) in self.bulks.drain() {
            forget(&mut self.kept, bulk);
        }
        for old in self.blank.drain(..) {
            forget(&mut self.kept, old);
        }
        for (_, list) in self.maps.drain() {
            for old in list {
                forget(&mut self.kept, old);
            }
        }
        let scoped: Vec<Key> = self
            .keyed
            .keys()
            .filter(|key| key.world_scoped())
            .cloned()
            .collect();
        for key in scoped {
            self.forget_key(&key);
        }
        self.remove_all_entities();
        if join {
            for (_, list) in self.objectives.drain() {
                for old in list {
                    forget(&mut self.kept, old);
                }
            }
            for (_, old) in self.scores.drain() {
                forget(&mut self.kept, old);
            }
            for (_, team) in self.teams.drain() {
                for old in team.items {
                    forget(&mut self.kept, old);
                }
            }
            self.team_of.clear();
            for old in self.removed_teams.drain(..) {
                forget(&mut self.kept, old);
            }
            let scoreboard: Vec<Key> = self
                .keyed
                .keys()
                .filter(|key| matches!(key, Key::Display(_) | Key::TeamInfo(_)))
                .cloned()
                .collect();
            for key in scoreboard {
                self.forget_key(&key);
            }
        }
    }

    /// Drop a column's records; returns whether a bulk kept for others would load it again (an
    /// unload of it must then stay).
    fn clear_column(&mut self, pos: (i32, i32)) -> bool {
        let Some(column) = self.columns.get_mut(&pos) else {
            return false;
        };
        let mut items: Vec<usize> = column.changes.drain(..).collect();
        items.extend(column.chests.drain().map(|(_, i)| i));
        items.extend(column.signs.drain().map(|(_, i)| i));
        items.extend(column.tiles.drain().map(|(_, i)| i));
        let load = column.load.take();
        for i in items {
            forget(&mut self.kept, i);
        }
        match load {
            // An unload kept after a bulk: the next unload (or load) takes its place.
            Some(Load::Own(i) | Load::Unload(i)) => forget(&mut self.kept, i),
            Some(Load::Bulk(bulk)) => {
                let live = self.bulks.get_mut(&bulk).map(|live| {
                    *live = live.saturating_sub(1);
                    *live
                });
                if live == Some(0) {
                    self.bulks.remove(&bulk);
                    forget(&mut self.kept, bulk);
                }
            }
            None => {}
        }
        let bulks = &self.bulks;
        column.under.retain(|bulk| bulks.contains_key(bulk));
        !column.under.is_empty()
    }

    /// A block change, partial chunk or explosion block in column `pos`: it belongs to the
    /// column while it is loaded, and otherwise to the shared blank chunk every absent column
    /// reads (`World::set_block` and `apply_chunk_data` write there, as vanilla does).
    fn change(&mut self, pos: (i32, i32), i: usize) {
        match self.columns.get_mut(&pos) {
            Some(column) if column.loaded() => column.changes.push(i),
            _ => self.blank.push(i),
        }
    }

    // ---- entities ----

    fn has_entity(&self, id: i32) -> bool {
        self.local_id == Some(id) || self.entities.contains_key(&id)
    }

    fn spawn(
        &mut self,
        id: i32,
        server: [i32; 3],
        (yaw, pitch): (u8, u8),
        living: bool,
        packet: Option<S2CPlay>,
        payload: &[u8],
    ) {
        // A spawn on a live id replaces that entity.
        self.remove_entity(id);
        let i = if packet.is_some() {
            self.keep(Body::Spawn(id))
        } else {
            self.keep_bytes(payload)
        };
        self.entities.insert(
            id,
            Ent {
                spawn: Some(i),
                packet,
                server,
                yaw,
                pitch,
                spawn_yaw: yaw,
                living,
                ..Ent::default()
            },
        );
    }

    fn remove_entity(&mut self, id: i32) {
        let Some(ent) = self.entities.remove(&id) else {
            return;
        };
        for i in ent.items() {
            forget(&mut self.kept, i);
        }
        // Riders and leashed entities let go of it (vanilla drops a link to a dead entity on
        // the rider's next tick).
        let kept = &mut self.kept;
        for other in self
            .entities
            .values_mut()
            .chain(std::iter::once(&mut self.local))
        {
            for link in &mut other.attach {
                if link.is_some_and(|(_, to)| to == id) {
                    if let Some((old, _)) = link.take() {
                        forget(kept, old);
                    }
                }
            }
        }
    }

    fn remove_all_entities(&mut self) {
        let ids: Vec<i32> = self.entities.keys().copied().collect();
        for id in ids {
            self.remove_entity(id);
        }
    }

    // ---- the end ----

    /// The state's records, in the order the recording applied them, and the lead records.
    fn finish(mut self, base: ReplayTime) -> (Vec<Record>, Vec<Record>) {
        let base = i64::try_from(base).unwrap_or(i64::MAX);
        let mut out = Vec::new();
        let mut current: Option<Stamp> = None;
        let mut ticks_emitted = 0u64;
        let kept = std::mem::take(&mut self.kept);
        let kept_len = kept.len();
        // The last tick's player record goes where that tick ran: the packets the recording
        // applied after it come after it here too.
        let sprint = StateOp::Sprint {
            amount: self.sprint.at_tick,
        };
        let last_sub = self.last_sub.take();
        let mut player = self.last_tick.take().map(|tick| {
            let popup_ticks = self
                .held_changed_at
                .map(|at| tick.client_tick.saturating_sub(at))
                .filter(|elapsed| *elapsed < POPUP_TICKS)
                .map_or(0, |elapsed| (POPUP_TICKS - elapsed) as u8);
            // A sub-tick's record in full.
            let player = match last_sub {
                Some(record) => StateOp::SubTick {
                    record: Box::new(record),
                },
                None => StateOp::Player {
                    tick: Box::new(tick),
                },
            };
            ([player.record(), sprint.record()], popup_ticks)
        });
        let popup_ticks = player.as_ref().map_or(0, |(_, popup)| *popup);
        let player_at = self.last_tick_at.min(kept_len);
        for (index, item) in kept.into_iter().enumerate() {
            if index == player_at {
                if let Some((records, _)) = player.take() {
                    out.extend(records);
                }
            }
            let Some(item) = item else {
                continue;
            };
            // Every kept record is applied on the recording's clock it first had (a world
            // border's movement is stamped with it), and after the first tick at its tick too.
            if current != Some(item.stamp) {
                out.push(
                    StateOp::Clock {
                        client_tick: item.stamp.tick,
                        ticks_run: item.stamp.ticks_run.saturating_sub(ticks_emitted),
                        time: item.stamp.time.saturating_sub(base),
                    }
                    .record(),
                );
                ticks_emitted = item.stamp.ticks_run;
                current = Some(item.stamp);
            }
            match item.body {
                Body::Bytes(payload) => out.push(Record {
                    time: 0,
                    stream: StreamId::Packet,
                    payload,
                }),
                Body::Spawn(id) => self.spawn_records(id, &mut out),
                // A saved state's fold is read by `saved_items`, never finished.
                Body::Ref(_) | Body::Column(..) => {}
            }
        }
        if let Some((records, _)) = player.take() {
            out.extend(records);
        }
        // The clock at the end of the state.
        if current != Some(self.stamp) {
            out.push(
                StateOp::Clock {
                    client_tick: self.stamp.tick,
                    ticks_run: self.stamp.ticks_run.saturating_sub(ticks_emitted),
                    time: self.stamp.time.saturating_sub(base),
                }
                .record(),
            );
        }
        // The lead frame carries the vignette in full; the glint clock reaches it through the
        // session record (or through its own step when the recording had none).
        let mut lead = Vec::new();
        if let Some((time, mut frame)) = self.lead.take() {
            frame.vignette = Some(self.vignette);
            if self.session.is_none() {
                frame.glint_step_ms = self.glint;
            }
            lead.push(Record {
                time,
                stream: StreamId::Client(KIND_FRAME),
                payload: frame.encode(),
            });
        }
        if let Some(mut session) = self.session.take() {
            session.glint_ms = if lead.is_empty() {
                self.glint
            } else {
                self.glint_before_lead
            };
            if let Some(hidden) = self.hud_hidden {
                session.hud_hidden = hidden;
            }
            let mut payload = Vec::new();
            session.encode_into(&mut payload);
            out.push(Record {
                time: 0,
                stream: StreamId::Client(KIND_SESSION),
                payload,
            });
        } else if let Some(hidden) = self.hud_hidden {
            let mut payload = Vec::new();
            EventRecord::HudHidden(hidden).encode_into(&mut payload);
            out.push(Record {
                time: 0,
                stream: StreamId::Client(KIND_EVENT),
                payload,
            });
        }
        if !self.inventory.is_empty() {
            let record = InventoryRecord {
                slots: std::mem::take(&mut self.inventory).into_iter().collect(),
            };
            let mut payload = Vec::new();
            record.encode_into(&mut payload);
            out.push(Record {
                time: 0,
                stream: StreamId::Client(KIND_INVENTORY),
                payload,
            });
        }
        if self.screen.seen {
            let screen = std::mem::take(&mut self.screen);
            let mut slots: Vec<(u16, Option<ItemStack>)> = screen
                .container
                .into_iter()
                .enumerate()
                .filter(|(_, stack)| stack.is_some())
                .map(|(slot, stack)| (slot as u16, stack))
                .collect();
            if screen.carried.is_some() {
                slots.push((CARRIED, screen.carried));
            }
            let record = ScreenRecord {
                state: Some(screen.state),
                pointer: screen.pointer,
                slots,
                layout: screen.layout,
            };
            let mut payload = Vec::new();
            record.encode_into(&mut payload);
            out.push(Record {
                time: 0,
                stream: StreamId::Client(KIND_SCREEN),
                payload,
            });
        }
        // The carried kinds: the latest of each into the state, the recent
        // ones at their own times, with the frame the window opens on.
        for ((kind, _), payload) in std::mem::take(&mut self.latest) {
            out.push(Record {
                time: 0,
                stream: StreamId::Client(kind),
                payload,
            });
        }
        lead.extend(std::mem::take(&mut self.recent));
        lead.sort_by_key(|record| record.time);
        out.push(StateOp::End { popup_ticks }.record());
        (out, lead)
    }

    /// The state as it stands, as a saved state's items: what
    /// [`Fold::finish`] writes for a clip whose time 0 is the file's (the kept records in the
    /// order the recording applied them with the clock between them, the last tick's player
    /// record where that tick ran, the session, the recorded inventory and screen, the end),
    /// with the file's records named by their place. The fold is left as it is, to go on.
    /// Kinds carried for clips are not written: a full file holds them all.
    pub(super) fn saved_items(&self) -> Vec<super::saved_state::Item> {
        use super::saved_state::Item;
        let mut out = Vec::with_capacity(self.kept.len() / 2 + 16);
        let mut current: Option<Stamp> = None;
        let mut ticks_emitted = 0u64;
        let clock = |stamp: Stamp, ticks_emitted: u64| Item::Clock {
            client_tick: stamp.tick,
            ticks_run: stamp.ticks_run.saturating_sub(ticks_emitted),
            time: stamp.time,
        };
        let popup_ticks = self.last_tick.as_ref().map_or(0, |tick| {
            self.held_changed_at
                .map(|at| tick.client_tick.saturating_sub(at))
                .filter(|elapsed| *elapsed < POPUP_TICKS)
                .map_or(0, |elapsed| (POPUP_TICKS - elapsed) as u8)
        });
        let mut player = self.last_tick.as_ref().map(|tick| {
            // A sub-tick's record in full.
            let op = match &self.last_sub {
                Some(record) => StateOp::SubTick {
                    record: Box::new(record.clone()),
                },
                None => StateOp::Player {
                    tick: Box::new(tick.clone()),
                },
            };
            let sprint = StateOp::Sprint {
                amount: self.sprint.at_tick,
            };
            [
                Item::Client(KIND_STATE, op.encode()),
                Item::Client(KIND_STATE, sprint.encode()),
            ]
        });
        let player_at = self.last_tick_at.min(self.kept.len());
        let mut spawned = Vec::new();
        for (index, item) in self.kept.iter().enumerate() {
            if index == player_at {
                out.extend(player.take().into_iter().flatten());
            }
            let Some(item) = item else {
                continue;
            };
            if current != Some(item.stamp) {
                out.push(clock(item.stamp, ticks_emitted));
                ticks_emitted = item.stamp.ticks_run;
                current = Some(item.stamp);
            }
            match &item.body {
                Body::Bytes(payload) => out.push(Item::Packet(payload.clone())),
                Body::Spawn(id) => {
                    self.spawn_records(*id, &mut spawned);
                    out.extend(spawned.drain(..).map(|record| Item::Packet(record.payload)));
                }
                Body::Ref(place) => out.push(Item::Ref(*place)),
                Body::Column(place, column) => out.push(Item::Column(*place, *column)),
            }
        }
        out.extend(player.take().into_iter().flatten());
        if current != Some(self.stamp) {
            out.push(clock(self.stamp, ticks_emitted));
        }
        if let Some(session) = &self.session {
            let mut session = session.clone();
            session.glint_ms = if self.lead.is_none() {
                self.glint
            } else {
                self.glint_before_lead
            };
            if let Some(hidden) = self.hud_hidden {
                session.hud_hidden = hidden;
            }
            let mut payload = Vec::new();
            session.encode_into(&mut payload);
            out.push(Item::Client(KIND_SESSION, payload));
        } else if let Some(hidden) = self.hud_hidden {
            let mut payload = Vec::new();
            EventRecord::HudHidden(hidden).encode_into(&mut payload);
            out.push(Item::Client(KIND_EVENT, payload));
        }
        if !self.inventory.is_empty() {
            let record = InventoryRecord {
                slots: self
                    .inventory
                    .iter()
                    .map(|(slot, stack)| (*slot, stack.clone()))
                    .collect(),
            };
            let mut payload = Vec::new();
            record.encode_into(&mut payload);
            out.push(Item::Client(KIND_INVENTORY, payload));
        }
        if self.screen.seen {
            let screen = &self.screen;
            let mut slots: Vec<(u16, Option<ItemStack>)> = screen
                .container
                .iter()
                .enumerate()
                .filter(|(_, stack)| stack.is_some())
                .map(|(slot, stack)| (slot as u16, stack.clone()))
                .collect();
            if screen.carried.is_some() {
                slots.push((CARRIED, screen.carried.clone()));
            }
            let record = ScreenRecord {
                state: Some(screen.state.clone()),
                pointer: screen.pointer,
                slots,
                layout: screen.layout,
            };
            let mut payload = Vec::new();
            record.encode_into(&mut payload);
            out.push(Item::Client(KIND_SCREEN, payload));
        }
        out.push(Item::Client(
            KIND_STATE,
            StateOp::End { popup_ticks }.encode(),
        ));
        out
    }

    /// An entity's spawn packet, at its last server position and rotation (and the ground
    /// state a mob or player stood on, which only the move packets carry).
    fn spawn_records(&self, id: i32, out: &mut Vec<Record>) {
        let Some(ent) = self.entities.get(&id) else {
            return;
        };
        let Some(packet) = ent.packet.clone() else {
            return;
        };
        let [x, y, z] = ent.server;
        let packet = match packet {
            S2CPlay::SpawnPlayer(mut spawn) => {
                (spawn.x, spawn.y, spawn.z) = (x, y, z);
                (spawn.yaw, spawn.pitch) = (Angle(ent.yaw), Angle(ent.pitch));
                S2CPlay::SpawnPlayer(spawn)
            }
            S2CPlay::SpawnMob(mut spawn) => {
                (spawn.x, spawn.y, spawn.z) = (x, y, z);
                (spawn.yaw, spawn.pitch) = (Angle(ent.yaw), Angle(ent.pitch));
                S2CPlay::SpawnMob(spawn)
            }
            S2CPlay::SpawnObject(mut spawn) => {
                (spawn.x, spawn.y, spawn.z) = (x, y, z);
                (spawn.yaw, spawn.pitch) = (Angle(ent.yaw), Angle(ent.pitch));
                S2CPlay::SpawnObject(spawn)
            }
            S2CPlay::SpawnExperienceOrb(mut spawn) => {
                (spawn.x, spawn.y, spawn.z) = (x, y, z);
                S2CPlay::SpawnExperienceOrb(spawn)
            }
            other => other,
        };
        let player = matches!(packet, S2CPlay::SpawnPlayer(_));
        out.push(Record {
            time: 0,
            stream: StreamId::Packet,
            payload: encode(&packet),
        });
        // A player's head starts at its spawn yaw; the spawn above now carries the last one, so
        // a player no head look has turned since gets its first back.
        if player && ent.head.is_none() && ent.spawn_yaw != ent.yaw {
            let head = S2CPlay::EntityHeadLook(s2c::EntityHeadLook {
                entity_id: id,
                yaw: Angle(ent.spawn_yaw),
            });
            out.push(Record {
                time: 0,
                stream: StreamId::Packet,
                payload: encode(&head),
            });
        }
        if ent.living && ent.on_ground == Some(true) {
            let grounded = S2CPlay::EntityRelMove(s2c::EntityRelMove {
                entity_id: id,
                delta_x: 0,
                delta_y: 0,
                delta_z: 0,
                on_ground: true,
            });
            out.push(Record {
                time: 0,
                stream: StreamId::Packet,
                payload: encode(&grounded),
            });
        }
    }
}

impl Ent {
    /// A relative move, in 1/32 blocks (`serverPosX += dx`, Java's `int` arithmetic).
    fn moved(&mut self, delta: [i8; 3]) {
        for (axis, step) in self.server.iter_mut().zip(delta) {
            *axis = axis.wrapping_add(i32::from(step));
        }
    }
}

/// The local player's or a remote entity's records (split borrows of the fold).
fn ent_of<'a>(
    local_id: Option<i32>,
    local: &'a mut Ent,
    entities: &'a mut HashMap<i32, Ent>,
    id: i32,
) -> Option<&'a mut Ent> {
    if local_id == Some(id) {
        Some(local)
    } else {
        entities.get_mut(&id)
    }
}

// ---------------------------------------------------------------------------------------------
// Playback
// ---------------------------------------------------------------------------------------------

impl Client {
    /// Apply one STATE record of a clip's state (after the packets before it).
    pub(super) fn cs_apply_state(&mut self, op: StateOp) {
        match op {
            StateOp::Clock {
                client_tick,
                ticks_run,
                time,
            } => {
                self.cs_run_countdowns(ticks_run);
                if let Some(client_tick) = client_tick {
                    self.tick = client_tick;
                    self.hud.update_counter = client_tick as i32;
                }
                let Some(playback) = self.tw_play.playback.as_deref_mut() else {
                    return;
                };
                let millis = super::nw_rq::replay_clock_millis_signed(&playback.meta, time);
                playback.state_clock = Some(millis);
                if let Some(session) = self.session.as_mut() {
                    session.state_mut().env.set_replay_clock(Some(millis));
                }
            }
            StateOp::Player { tick } => {
                self.tick = tick.client_tick;
                self.hud.update_counter = tick.client_tick as i32;
                // The tick's start: what the server said about the player reaches the
                // predictor (abilities, attributes, food, effects), as `Client::tick` does.
                if let Some(session) = self.session.as_mut() {
                    session.push_server_movement_state();
                }
                if let (Some(player), Some(predictor)) = (
                    tick.player,
                    self.session
                        .as_mut()
                        .and_then(crate::session::Session::predictor_mut),
                ) {
                    player.apply(&mut predictor.state);
                    // The tick set the no-clip flag from spectator mode before it moved the
                    // player (vanilla 1.8.9's `EntityPlayer.onUpdate`); the record has no room
                    // for it.
                    predictor.state.no_clip = predictor.state.spectator;
                }
                // As the end of every tick: the local entity's packet fields follow the player.
                if let Some(session) = self.session.as_mut() {
                    session.sync_local_entity_packet_shadow();
                }
                // What every tick writes on the local player besides its physics: the head
                // follows the body's yaw (unless the player cannot move), the watched sprint flag
                // and the air supply.
                let air = self.player_hud.air;
                if let Some(session) = self.session.as_mut() {
                    let look = session
                        .predictor()
                        .map(|p| (p.state.yaw, p.state.sprinting, p.state.movement_blocked));
                    let local = &mut session.state_mut().local;
                    if let Some((yaw, sprinting, blocked)) = look {
                        if !blocked {
                            local.head_yaw = yaw;
                        }
                        let flags = match local.metadata.get(0) {
                            Some(mc_world::entity::MetadataValue::Byte(flags)) => *flags,
                            _ => 0,
                        };
                        let sprint = 1_i8 << 3;
                        let flags = if sprinting {
                            flags | sprint
                        } else {
                            flags & !sprint
                        };
                        local
                            .metadata
                            .set(0, mc_world::entity::MetadataValue::Byte(flags));
                    }
                    local
                        .metadata
                        .set(1, mc_world::entity::MetadataValue::Short(air as i16));
                }
                self.third_person_view = tick.third_person_view;
                if self.session.is_some() && self.held_slot() != tick.held_slot {
                    self.select_hotbar_slot(tick.held_slot);
                }
                if let Some(playback) = self.tw_play.playback.as_deref_mut() {
                    playback.last_keys = Some((tick.input, tick.keys.held));
                    playback.applied = TickPos::whole(tick.client_tick);
                }
            }
            // The client goes to the sub-tick's rate, sub-tick and fast
            // entities first (a change of rate converts what the client holds now), then the
            // record applies as a player record, and the records after it are coded against it.
            StateOp::SubTick { record } => {
                self.tps_replay_begin_sub_tick(
                    mc_physics::TickRate::Fast60,
                    record.sub,
                    &record.fast,
                );
                self.cs_apply_state(StateOp::Player {
                    tick: Box::new(record.tick.clone()),
                });
                // The physics' own fields as that sub-tick left them.
                if record.tick.player.is_some() {
                    if let Some(predictor) = self
                        .session
                        .as_mut()
                        .and_then(crate::session::Session::predictor_mut)
                    {
                        record.sub_step.apply(&mut predictor.state);
                    }
                }
                if let Some(playback) = self.tw_play.playback.as_deref_mut() {
                    playback.applied = record.position();
                    playback.sub_previous = Some(*record);
                }
            }
            StateOp::Sprint { amount } => {
                if let Some(predictor) = self
                    .session
                    .as_mut()
                    .and_then(crate::session::Session::predictor_mut)
                {
                    predictor.state.sprint_modifier_amount = amount;
                }
            }
            StateOp::End { popup_ticks } => {
                if let Some(playback) = self.tw_play.playback.as_deref_mut() {
                    playback.state_clock = None;
                }
                // The held item's name above the hotbar as it stood, not as a fresh switch.
                let held = self.held_item().cloned();
                let popup = held_item_popup_source(self.settings.held_item_tooltips, held.as_ref());
                let name = popup.map(|stack| held_item_popup_name(stack, &self.assets.language));
                self.hud
                    .update_held_item(popup, name.as_deref().unwrap_or(""));
                self.hud.highlight_ticks = if popup.is_some() {
                    i32::from(popup_ticks)
                } else {
                    0
                };
                // The view's per-tick eases (the hand's FOV with sprinting or Speed, the fog's
                // light) as they stand once the player's state has held a while, rather than
                // easing in from their defaults over the clip's first second.
                for _ in 0..40 {
                    self.update_fov_modifier_hand();
                }
                for _ in 0..200 {
                    self.tick_fog_light_smoothing();
                }
            }
        }
    }

    /// The plain countdowns `Client::tick` runs, run on for `ticks` ticks at once: the HUD's
    /// timers (titles, the action bar, the held-item name), the player's potion effects and hurt
    /// and death timers, the item pickup bob, and the world's clock. Arithmetic, not a loop of
    /// ticks: a clock record's count costs nothing however large (it is at most
    /// [`MAX_STATE_TICKS`]).
    fn cs_run_countdowns(&mut self, ticks: u64) {
        if ticks == 0 {
            return;
        }
        let counted = i32::try_from(ticks).unwrap_or(i32::MAX);
        hud_ticks(&mut self.hud, ticks);
        // `PotionEffect.onUpdate` takes one off a running effect each tick. The last of these
        // ticks is `Client::tick`'s own, which also refreshes the HUD's list of effects.
        for effect in self.active_effects.values_mut() {
            if effect.duration > 0 {
                effect.duration = effect.duration.saturating_sub(counted - 1).max(0);
            }
        }
        self.tick_potion_effects();
        // `ItemStack.updateAnimation`: down to zero, not past it.
        for animation in &mut self.player_hud.animations_to_go {
            if *animation > 0 {
                *animation = animation.saturating_sub(counted).max(0);
            }
        }
        self.last_lightning_bolt = self
            .last_lightning_bolt
            .saturating_sub(u8::try_from(ticks).unwrap_or(u8::MAX));
        if let Some(session) = self.session.as_mut() {
            if matches!(session.phase(), crate::session::Phase::Playing) {
                let state = session.state_mut();
                // The hurt and death timers all stop within this many ticks.
                for _ in 0..ticks.min(64) {
                    state.local.tick_living_state();
                }
                state.env.advance(ticks);
            }
        }
    }
}

/// `Hud::tick` run `ticks` times, at once: the update counter, and the overlay message's, the
/// held-item name's and the title's timers (a title running out clears its texts).
fn hud_ticks(hud: &mut mc_ui::screens::hud::Hud, ticks: u64) {
    // `ticks` wrapping increments of a Java `int`: the low 32 bits.
    hud.update_counter = hud.update_counter.wrapping_add(ticks as u32 as i32);
    let counted = i32::try_from(ticks).unwrap_or(i32::MAX);
    if hud.record_ticks > 0 {
        hud.record_ticks = hud.record_ticks.saturating_sub(counted).max(0);
    }
    if hud.highlight_ticks > 0 {
        hud.highlight_ticks = hud.highlight_ticks.saturating_sub(counted).max(0);
    }
    if hud.title_timer > 0 {
        if counted >= hud.title_timer {
            hud.title_timer = 0;
            hud.title.clear();
            hud.subtitle.clear();
        } else {
            hud.title_timer -= counted;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_protocol::play::s2c;

    /// Records in memory, as a session buffer's would be read.
    struct Records(Vec<Record>);

    impl RecordSource for Records {
        fn scan(
            &mut self,
            first: usize,
            visit: &mut dyn FnMut(usize, RecordRef<'_>) -> bool,
        ) -> Result<(), mc_replay::ReplayError> {
            for (index, record) in self.0.iter().enumerate().skip(first) {
                let view = RecordRef {
                    time: record.time,
                    stream: record.stream,
                    payload: &record.payload,
                };
                if !visit(index, view) {
                    break;
                }
            }
            Ok(())
        }
    }

    fn packet(time: ReplayTime, packet: &S2CPlay) -> Record {
        Record {
            time,
            stream: StreamId::Packet,
            payload: encode(packet),
        }
    }

    fn tick(time: ReplayTime, client_tick: u64) -> Record {
        let record = TickRecord {
            client_tick,
            input_allowed: true,
            keys: super::super::codec::KeyRecord::default(),
            input: mc_physics::state::MoveInput::default(),
            third_person_view: 0,
            held_slot: 0,
            player: None,
        };
        Record {
            time,
            stream: StreamId::Client(KIND_TICK),
            payload: record.encode(),
        }
    }

    fn join() -> S2CPlay {
        S2CPlay::JoinGame(s2c::JoinGame {
            entity_id: 7,
            hardcore_mode: false,
            game_mode: 0,
            dimension: 0,
            difficulty: 1,
            max_players: 20,
            level_type: "default".into(),
            reduced_debug_info: false,
        })
    }

    fn chunk(x: i32, z: i32, mask: u16, fill: u8) -> S2CPlay {
        S2CPlay::ChunkData(mc_protocol::chunk::ChunkData {
            chunk_x: x,
            chunk_z: z,
            ground_up_continuous: true,
            primary_bit_mask: mask,
            data: vec![fill; 64],
        })
    }

    fn zombie(id: i32, x: i32) -> S2CPlay {
        S2CPlay::SpawnMob(s2c::SpawnMob {
            entity_id: id,
            entity_type: 54,
            x,
            y: 64 * 32,
            z: 0,
            yaw: Angle(0),
            pitch: Angle(0),
            head_yaw: Angle(0),
            velocity_x: 0,
            velocity_y: 0,
            velocity_z: 0,
            metadata: Vec::new(),
        })
    }

    fn decoded(state: &[Record]) -> Vec<S2CPlay> {
        state
            .iter()
            .filter(|record| record.stream == StreamId::Packet)
            .map(|record| decode_packet(&record.payload).expect("decodes"))
            .collect()
    }

    fn build(records: Vec<Record>, start: ReplayTime) -> ClipStart {
        ClipStateBuilder::default()
            .build(&mut Records(records), (start, start + 1_000_000), start)
            .expect("a start")
    }

    /// A column loaded twice keeps its last load and the changes after it; an unloaded column
    /// and a destroyed entity leave nothing; an entity that walked is spawned where it stood;
    /// sounds, particles and moves are not state. The clip's own records start after the start.
    #[test]
    fn the_state_keeps_what_is_there_at_the_start_and_nothing_else() {
        let change = |x: i32, id: i32| {
            S2CPlay::BlockChange(s2c::BlockChange {
                position: mc_math::BlockPos::new(x, 70, 1),
                block_state_id: id,
            })
        };
        let sound = S2CPlay::SoundEffect(s2c::SoundEffect {
            sound_name: "random.click".into(),
            x_fixed: 0,
            y_fixed: 0,
            z_fixed: 0,
            volume: 1.0,
            pitch_quantized: 63,
        });
        let records = vec![
            packet(0, &join()),
            packet(0, &chunk(0, 0, 1, 1)),
            packet(0, &chunk(1, 0, 1, 1)),
            tick(0, 100),
            packet(50_000, &change(2, 16)),
            packet(50_000, &zombie(20, 0)),
            packet(50_000, &zombie(21, 0)),
            tick(50_000, 101),
            packet(100_000, &chunk(0, 0, 1, 2)),
            packet(100_000, &change(3, 32)),
            packet(100_000, &chunk(1, 0, 0, 0)),
            packet(
                100_000,
                &S2CPlay::EntityRelMove(s2c::EntityRelMove {
                    entity_id: 20,
                    delta_x: 32,
                    delta_y: 0,
                    delta_z: 0,
                    on_ground: true,
                }),
            ),
            packet(
                100_000,
                &S2CPlay::DestroyEntities(s2c::DestroyEntities {
                    entity_ids: vec![21],
                }),
            ),
            packet(100_000, &sound),
            tick(100_000, 102),
            // The clip.
            packet(200_000, &change(4, 48)),
            tick(200_000, 103),
        ];
        let start = build(records, 150_000);
        assert_eq!(start.keep_from, 15, "the clip's records start at its start");
        let state = decoded(&start.state);
        let chunks: Vec<(i32, i32, u8)> = state
            .iter()
            .filter_map(|packet| match packet {
                S2CPlay::ChunkData(chunk) => Some((chunk.chunk_x, chunk.chunk_z, chunk.data[0])),
                _ => None,
            })
            .collect();
        assert_eq!(
            chunks,
            vec![(0, 0, 2)],
            "the last load of the loaded column only"
        );
        let changes: Vec<i32> = state
            .iter()
            .filter_map(|packet| match packet {
                S2CPlay::BlockChange(change) => Some(change.position.x),
                _ => None,
            })
            .collect();
        assert_eq!(changes, vec![3], "only the change after the last load");
        let mobs: Vec<(i32, i32)> = state
            .iter()
            .filter_map(|packet| match packet {
                S2CPlay::SpawnMob(mob) => Some((mob.entity_id, mob.x)),
                _ => None,
            })
            .collect();
        assert_eq!(mobs, vec![(20, 32)], "the live zombie, where it stood");
        assert!(state.iter().any(|packet| matches!(
            packet,
            S2CPlay::EntityRelMove(movement) if movement.on_ground && movement.delta_x == 0
        )));
        assert!(!state
            .iter()
            .any(|packet| matches!(packet, S2CPlay::SoundEffect(_))));
        // The clock before the packets applied after the first tick, the player where its last
        // tick ran (after the packets before it: the last load of column 0 0 at tick 101), and
        // the end.
        let ops: Vec<StateOp> = start
            .state
            .iter()
            .filter(|record| record.stream == StreamId::Client(KIND_STATE))
            .filter_map(|record| StateOp::decode(&record.payload))
            .collect();
        assert!(matches!(
            ops.first(),
            Some(StateOp::Clock {
                client_tick: None,
                ticks_run: 0,
                time: -150_000,
            })
        ));
        assert!(ops.iter().any(|op| matches!(
            op,
            StateOp::Clock {
                client_tick: Some(100),
                ticks_run: 1,
                ..
            }
        )));
        assert!(ops
            .iter()
            .any(|op| matches!(op, StateOp::Player { tick } if tick.client_tick == 102)));
        assert!(matches!(ops.last(), Some(StateOp::End { popup_ticks: 0 })));
    }

    fn respawn(dimension: i32) -> S2CPlay {
        S2CPlay::Respawn(s2c::Respawn {
            dimension,
            difficulty: 1,
            game_mode: 0,
            level_type: "default".into(),
        })
    }

    fn mount(rider: i32, vehicle: i32) -> S2CPlay {
        S2CPlay::EntityAttach(s2c::EntityAttach {
            attach_type: s2c::AttachType::Vehicle,
            entity_id: rider,
            vehicle_entity_id: vehicle,
        })
    }

    /// One block along x.
    fn step(id: i32) -> S2CPlay {
        S2CPlay::EntityRelMove(s2c::EntityRelMove {
            entity_id: id,
            delta_x: 32,
            delta_y: 0,
            delta_z: 0,
            on_ground: true,
        })
    }

    /// The mobs of the state at the end of `packets` (id and x), and who rides whom.
    fn mobs_and_rides(packets: &[S2CPlay]) -> [Vec<(i32, i32)>; 2] {
        let mut records = vec![packet(0, &join()), tick(0, 100)];
        records.extend(packets.iter().map(|it| packet(50_000, it)));
        records.push(tick(50_000, 101));
        records.push(tick(150_000, 103));
        let state = decoded(&build(records, 100_000).state);
        let mobs = state.iter().filter_map(|packet| match packet {
            S2CPlay::SpawnMob(mob) => Some((mob.entity_id, mob.x)),
            _ => None,
        });
        let rides = state.iter().filter_map(|packet| match packet {
            S2CPlay::EntityAttach(attach) => Some((attach.entity_id, attach.vehicle_entity_id)),
            _ => None,
        });
        [mobs.collect(), rides.collect()]
    }

    /// A respawn in the same world replaces the player alone. A server that refreshes a skin
    /// with one spawns nobody again, so everybody stays, goes on moving and keeps their own
    /// ride; only the old player's ends. A stock server spawns everybody in sight again: they
    /// are there once, where the last spawn put them. Another world starts empty.
    #[test]
    fn a_respawn_in_the_same_world_leaves_everybody_else_in_the_state() {
        // The player rides the zombie 21; 22 rides 20.
        let before = [
            zombie(20, 0),
            zombie(21, 64),
            mount(7, 21),
            zombie(22, 96),
            mount(22, 20),
        ];
        let refreshed = [&before[..], &[respawn(0), step(20)]].concat();
        assert_eq!(
            mobs_and_rides(&refreshed),
            [vec![(20, 32), (21, 64), (22, 96)], vec![(22, 20)]],
        );
        // The next ride is the new player's own.
        let again = [&refreshed[..], &[mount(7, 21)]].concat();
        assert_eq!(mobs_and_rides(&again)[1], vec![(22, 20), (7, 21)]);

        let stock = [&before[..], &[respawn(0), zombie(20, 160), step(20)]].concat();
        assert_eq!(
            mobs_and_rides(&stock),
            [vec![(21, 64), (22, 96), (20, 192)], vec![]],
        );

        let elsewhere = [&before[..], &[respawn(-1), step(20)]].concat();
        assert_eq!(mobs_and_rides(&elsewhere), [vec![], vec![]]);
    }

    /// Who is there at `time` of a replay, where, on whose back, and what the player rides.
    fn entities_at(
        client: &mut Client,
        meta: mc_replay::ReplayMeta,
        records: Vec<Record>,
        time: ReplayTime,
    ) -> (Vec<String>, Option<i32>) {
        client.replay_open_records(meta, records).expect("opens");
        client.replay_render_at(time);
        let session = client.session.as_ref().expect("a session");
        let state = session.state();
        let mut seen: Vec<(i32, String)> = state
            .entities
            .iter()
            .map(|(id, entity)| {
                let place = entity.position(&state.world);
                (
                    id,
                    format!("{id} at {place} on {:?}", entity.riding_entity()),
                )
            })
            .collect();
        seen.sort_unstable_by_key(|(id, _)| *id);
        let own = session.riding();
        client.replay_close();
        (seen.into_iter().map(|(_, seen)| seen).collect(), own)
    }

    /// Played back: a clip that starts after a respawn in the same world shows everybody the
    /// recording shows, in the same places, whether or not the server spawned them again.
    #[test]
    fn a_clip_after_a_respawn_in_the_same_world_shows_everybody() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let refreshed = vec![
            (20, zombie(20, 16)),
            (20, zombie(21, 64)),
            (20, zombie(22, 96)),
            (30, mount(7, 21)),
            (30, mount(22, 20)),
            (50, respawn(0)),
            (60, step(20)),
        ];
        let mut stock = refreshed.clone();
        stock.extend([
            (61, zombie(20, 160)),
            (61, zombie(21, 64)),
            (61, zombie(22, 192)),
            (61, mount(22, 20)),
            (62, step(20)),
        ]);
        for (label, packets) in [("nobody again", refreshed), ("everybody again", stock)] {
            let (records, meta, end) = ticked(100, &packets);
            // Read five ticks into the clip: a rider takes its seat with the first one.
            let (start, later) = (80 * 50_000 + 10_000, 5 * 50_000);
            let full = entities_at(&mut client, meta.clone(), records.clone(), start + later);
            let (clip_meta, clip, clip_start) = cut_clip(&records, &meta, start, end);
            let in_clip = entities_at(&mut client, clip_meta, clip, clip_start + later);
            assert_eq!(full, in_clip, "{label}");
            assert_eq!((full.0.len(), full.1), (3, None), "{label}: {full:?}");
            assert!(full.0[2].ends_with("on Some(20)"), "{label}: {full:?}");
        }
    }

    /// Metadata, equipment and attributes keep only the packets that still set something; an
    /// effect removed is gone with its packets; a chat history keeps its messages.
    #[test]
    fn later_packets_make_earlier_ones_moot() {
        let metadata = |index: u8, value: i8| {
            S2CPlay::EntityMetadata(s2c::EntityMetadata {
                entity_id: 20,
                metadata: vec![mc_protocol::MetadataEntry {
                    index,
                    value: mc_protocol::MetadataValue::Byte(value),
                }],
            })
        };
        let effect = |id: i8| {
            S2CPlay::EntityEffect(s2c::EntityEffect {
                entity_id: 7,
                effect_id: id,
                amplifier: 0,
                duration: 200,
                show_particles: true,
            })
        };
        let chat = |text: &str| {
            S2CPlay::Chat(s2c::Chat {
                component: format!("{{\"text\":\"{text}\"}}"),
                position: 0,
            })
        };
        let records = vec![
            packet(0, &join()),
            packet(0, &zombie(20, 0)),
            packet(0, &metadata(0, 1)),
            packet(0, &metadata(2, 5)),
            packet(0, &metadata(0, 3)),
            packet(0, &effect(1)),
            packet(0, &effect(2)),
            packet(
                0,
                &S2CPlay::RemoveEntityEffect(s2c::RemoveEntityEffect {
                    entity_id: 7,
                    effect_id: 1,
                }),
            ),
            packet(0, &chat("one")),
            packet(0, &chat("two")),
            tick(0, 1),
        ];
        let state = decoded(&build(records, 10).state);
        let metadata: Vec<(u8, i8)> = state
            .iter()
            .filter_map(|packet| match packet {
                S2CPlay::EntityMetadata(m) => match m.metadata[0].value {
                    mc_protocol::MetadataValue::Byte(value) => Some((m.metadata[0].index, value)),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(metadata, vec![(2, 5), (0, 3)]);
        let effects: Vec<i8> = state
            .iter()
            .filter_map(|packet| match packet {
                S2CPlay::EntityEffect(effect) => Some(effect.effect_id),
                _ => None,
            })
            .collect();
        assert_eq!(effects, vec![2], "the removed effect is gone");
        assert!(!state
            .iter()
            .any(|packet| matches!(packet, S2CPlay::RemoveEntityEffect(_))));
        let chat = state
            .iter()
            .filter(|packet| matches!(packet, S2CPlay::Chat(_)))
            .count();
        assert_eq!(chat, 2, "the chat history stays");
    }

    /// An offline client with its game dir in a temp folder (`None`: no vanilla jar here).
    fn offline_client() -> Option<(Client, tempfile::TempDir)> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = crate::app::config::ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: crate::app::config::LoginMode::Offline("Dev".to_owned()),
            ..crate::app::config::ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
            return None;
        }
        let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        client.set_skin_downloads(false);
        Some((client, dir))
    }

    /// What the countdowns, clocks and a few other parts of a replay read at `time`: the HUD's
    /// timers and title, the world's clocks, chat (each line's text and age), the teams and their
    /// members, and the loaded columns.
    fn clocks_at(
        client: &mut Client,
        meta: mc_replay::ReplayMeta,
        records: Vec<Record>,
        time: ReplayTime,
    ) -> String {
        client.replay_open_records(meta, records).expect("opens");
        client.replay_render_at(time);
        let hud = &client.hud;
        let env = client.session.as_ref().map(|session| {
            let env = &session.state().env;
            (env.total_world_time, env.world_time, env.replay_clock())
        });
        let (teams, columns) = client
            .session
            .as_ref()
            .map_or_else(Default::default, |session| {
                let state = session.state();
                let mut teams: Vec<(String, Vec<String>)> = state
                    .scoreboard
                    .teams()
                    .map(|team| {
                        let mut members = team.members.clone();
                        members.sort();
                        (team.name.clone(), members)
                    })
                    .collect();
                teams.sort();
                let mut columns: Vec<(i32, i32)> = state
                    .world
                    .loaded_chunks()
                    .map(|(pos, _)| (pos.x, pos.z))
                    .collect();
                columns.sort_unstable();
                (teams, columns)
            });
        let seen = format!(
            "tick {} counter {} title {:?} {:?} {} times {} {} {} action bar {:?} {} world {:?} \
             chat {:?} teams {teams:?} columns {columns:?}",
            client.tick,
            hud.update_counter,
            hud.title,
            hud.subtitle,
            hud.title_timer,
            hud.title_fade_in,
            hud.title_display,
            hud.title_fade_out,
            hud.record_playing,
            hud.record_ticks,
            env,
            client
                .chat
                .lines()
                .iter()
                .map(|line| (line.updated_at, line.text.clone()))
                .collect::<Vec<_>>(),
        );
        client.replay_close();
        seen
    }

    /// A recording of `ticks` ticks (client ticks 501 on, one each 50 ms) after a join, a column
    /// and a time update, with `packets` applied before the tick they are listed at.
    fn ticked(
        ticks: u64,
        packets: &[(u64, S2CPlay)],
    ) -> (Vec<Record>, mc_replay::ReplayMeta, ReplayTime) {
        let time = S2CPlay::TimeUpdate(s2c::TimeUpdate {
            total_world_time: 1_000,
            world_time: 6_000,
        });
        let mut records = vec![
            packet(0, &join()),
            packet(0, &chunk(0, 0, 1, 1)),
            packet(0, &time),
            tick(0, 500),
        ];
        let mut at = 0;
        for n in 1..=ticks {
            at = n * 50_000;
            for (_, packet_at) in packets.iter().filter(|(when, _)| *when == n) {
                records.push(packet(at, packet_at));
            }
            records.push(tick(at, 500 + n));
        }
        let meta = mc_replay::ReplayMeta {
            duration: at,
            started_unix_ms: 1_700_000_000_000,
            ..mc_replay::ReplayMeta::default()
        };
        (records, meta, at)
    }

    /// The clip `ClipStateBuilder` cuts from `records` at `start` (to `end`), as the clip key
    /// writes it: its metadata, its records, and its start in its own clock.
    fn cut_clip(
        records: &[Record],
        meta: &mc_replay::ReplayMeta,
        start: ReplayTime,
        end: ReplayTime,
    ) -> (mc_replay::ReplayMeta, Vec<Record>, ReplayTime) {
        let cut = ClipStateBuilder::default()
            .build(&mut Records(records.to_vec()), (start, end), start)
            .expect("a start");
        let mut clip = cut.state.clone();
        let retimed = |mut record: Record| {
            record.time -= cut.base;
            record
        };
        clip.extend(cut.lead.iter().cloned().map(retimed));
        clip.extend(records[cut.keep_from..].iter().cloned().map(retimed));
        let mut clip_meta = meta.clone();
        clip_meta.kind = mc_replay::ReplayKind::Clip {
            start: start - cut.base,
            end: end - cut.base,
        };
        clip_meta.clock_base = meta.clock_base + cut.base;
        (clip_meta, clip, start - cut.base)
    }

    /// `packets` before a clip's start at tick 80 (a moment after it): the recording seeked
    /// there and the clip opened read the same ([`clocks_at`]).
    fn clip_reads_as_recorded(
        client: &mut Client,
        label: &str,
        packets: &[(u64, S2CPlay)],
    ) -> String {
        let (records, meta, end) = ticked(100, packets);
        let start = 80 * 50_000 + 10_000;
        let full = clocks_at(client, meta.clone(), records.clone(), start);
        let (clip_meta, clip, clip_start) = cut_clip(&records, &meta, start, end);
        let in_clip = clocks_at(client, clip_meta, clip, clip_start);
        assert_eq!(full, in_clip, "{label}");
        full
    }

    /// Played back: a clip's state leaves the countdowns and clocks where the recording's ticks
    /// left them. A title shown and a chat line received 20 ticks before the clip, an action bar
    /// 10 ticks before, the world clock after 40 ticks: the recording seeked to the clip's start
    /// and the clip opened read the same.
    #[test]
    fn a_state_leaves_the_countdowns_where_the_ticks_left_them() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let time = S2CPlay::TimeUpdate(s2c::TimeUpdate {
            total_world_time: 1_000,
            world_time: 6_000,
        });
        let times = S2CPlay::Title(s2c::Title::SetTimes {
            fade_in_ticks: 10,
            stay_ticks: 70,
            fade_out_ticks: 20,
        });
        let title = S2CPlay::Title(s2c::Title::SetTitle {
            text: "{\"text\":\"Round 2\"}".into(),
        });
        let chat = |position: i8, text: &str| {
            S2CPlay::Chat(s2c::Chat {
                component: format!("{{\"text\":\"{text}\"}}"),
                position,
            })
        };
        let mut records = vec![
            packet(0, &join()),
            packet(0, &chunk(0, 0, 1, 1)),
            packet(0, &time),
            tick(0, 500),
        ];
        let mut at = 0;
        for n in 1..=60u64 {
            at = n * 50_000;
            if n == 20 {
                records.push(packet(at, &times));
                records.push(packet(at, &title));
                records.push(packet(at, &chat(0, "gg")));
            }
            if n == 30 {
                records.push(packet(at, &chat(2, "+5 coins")));
            }
            records.push(tick(at, 500 + n));
        }
        let start = 40 * 50_000 + 10_000;
        let meta = mc_replay::ReplayMeta {
            duration: at,
            started_unix_ms: 1_700_000_000_000,
            ..mc_replay::ReplayMeta::default()
        };
        let full = clocks_at(&mut client, meta.clone(), records.clone(), start);

        let cut = ClipStateBuilder::default()
            .build(&mut Records(records.clone()), (start, at), start)
            .expect("a start");
        let mut clip_records = cut.state.clone();
        clip_records.extend(cut.lead.iter().cloned().map(|mut record| {
            record.time -= cut.base;
            record
        }));
        clip_records.extend(records[cut.keep_from..].iter().cloned().map(|mut record| {
            record.time -= cut.base;
            record
        }));
        let mut clip_meta = meta.clone();
        clip_meta.kind = mc_replay::ReplayKind::Clip {
            start: start - cut.base,
            end: at - cut.base,
        };
        clip_meta.clock_base = cut.base;
        let clip = clocks_at(
            &mut client,
            clip_meta.clone(),
            clip_records.clone(),
            start - cut.base,
        );
        assert_eq!(full, clip);
        assert!(full.contains("title \"Round 2"), "{full}");
        assert!(full.contains("+5 coins"), "{full}");

        // A clip cut from that clip (its state's clock records read as the recording's) shows
        // what the recording shows at its own start.
        let later = 50 * 50_000 + 10_000;
        let full_later = clocks_at(&mut client, meta, records, later);
        let in_clip = later - cut.base;
        let recut = ClipStateBuilder::default()
            .build(
                &mut Records(clip_records.clone()),
                (in_clip, at - cut.base),
                in_clip,
            )
            .expect("a start");
        let mut recut_records = recut.state.clone();
        recut_records.extend(recut.lead.iter().cloned().map(|mut record| {
            record.time -= recut.base;
            record
        }));
        recut_records.extend(
            clip_records[recut.keep_from..]
                .iter()
                .cloned()
                .map(|mut record| {
                    record.time -= recut.base;
                    record
                }),
        );
        let mut recut_meta = clip_meta;
        recut_meta.kind = mc_replay::ReplayKind::Clip {
            start: in_clip - recut.base,
            end: at - cut.base - recut.base,
        };
        recut_meta.clock_base += recut.base;
        let recut_seen = clocks_at(&mut client, recut_meta, recut_records, in_clip - recut.base);
        assert_eq!(full_later, recut_seen);
    }

    /// A clip whose state holds a clock record no recording could have (it says 2^32 ticks ran):
    /// the viewer opens it at once, and as if the record were not there. (Each tick of such a
    /// count used to be run on the game thread, one at a time.)
    #[test]
    fn a_clock_record_no_recording_could_have_does_not_stall_the_viewer() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let (records, meta, end) = ticked(60, &[]);
        let start = 40 * 50_000 + 10_000;
        let (clip_meta, clip, clip_start) = cut_clip(&records, &meta, start, end);
        let plain = clocks_at(&mut client, clip_meta.clone(), clip.clone(), clip_start);
        let end_op = clip
            .iter()
            .rposition(|record| record.stream == StreamId::Client(KIND_STATE))
            .expect("the state's end");
        let mut crafted = clip;
        crafted.insert(
            end_op,
            Record {
                time: 0,
                stream: StreamId::Client(KIND_STATE),
                payload: StateOp::Clock {
                    client_tick: None,
                    ticks_run: (1 << 32) + 7,
                    time: 0,
                }
                .encode(),
            },
        );
        let opened = std::time::Instant::now();
        let seen = clocks_at(&mut client, clip_meta, crafted, clip_start);
        let took = opened.elapsed();
        assert!(
            took < std::time::Duration::from_secs(10),
            "it took {took:?} to open"
        );
        assert_eq!(seen, plain);
    }

    /// Titles come out as vanilla's HUD leaves them, quirks included: a reset clears the title
    /// but keeps the subtitle and restarts the timer from the old times; a clear only sets the
    /// times to zero (the texts stay, nothing shows, and a later title shows for no time); new
    /// times restart a title still showing, and only then.
    #[test]
    fn titles_come_out_as_vanilla_leaves_them() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let text = |text: &str| format!("{{\"text\":\"{text}\"}}");
        let times = |fade_in_ticks, stay_ticks, fade_out_ticks| {
            S2CPlay::Title(s2c::Title::SetTimes {
                fade_in_ticks,
                stay_ticks,
                fade_out_ticks,
            })
        };
        let title = |t: &str| S2CPlay::Title(s2c::Title::SetTitle { text: text(t) });
        let subtitle = |t: &str| S2CPlay::Title(s2c::Title::SetSubtitle { text: text(t) });
        let reset = clip_reads_as_recorded(
            &mut client,
            "a reset",
            &[
                (40, times(10, 70, 20)),
                (40, subtitle("sub")),
                (40, title("one")),
                (60, S2CPlay::Title(s2c::Title::Reset)),
            ],
        );
        // The subtitle still shows, on the old times' timer.
        assert!(
            reset.contains("title \"\" \"sub")
                && !reset.contains("\" 0 times")
                && reset.contains("times 10 70 20"),
            "{reset}"
        );
        let clear = clip_reads_as_recorded(
            &mut client,
            "a clear",
            &[
                (20, times(10, 70, 20)),
                (20, subtitle("sub")),
                (20, title("one")),
                (40, S2CPlay::Title(s2c::Title::Clear)),
                (60, title("two")),
            ],
        );
        // The texts stay, on no time: nothing shows.
        assert!(
            clear.contains("title \"two") && clear.contains("\" 0 times 0 0 0"),
            "{clear}"
        );
        let late = clip_reads_as_recorded(
            &mut client,
            "new times after the title ran out",
            &[
                (20, times(0, 10, 0)),
                (20, title("short")),
                (60, times(5, 50, 5)),
            ],
        );
        assert!(late.contains("title \"\" \"\" 0 times 5 50 5"), "{late}");
    }

    /// A player one team took from another, then that team removed: the player is in no team,
    /// in the clip as in the recording (not back in the first).
    #[test]
    fn a_player_taken_by_a_team_that_goes_is_in_no_team() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let team = |name: &str, action: s2c::TeamsAction| {
            S2CPlay::Teams(s2c::Teams {
                team_name: name.into(),
                action,
            })
        };
        let info = || s2c::TeamInfo {
            display_name: "team".into(),
            prefix: String::new(),
            suffix: String::new(),
            friendly_flags: 0,
            name_tag_visibility: "always".into(),
            color: -1,
        };
        let seen = clip_reads_as_recorded(
            &mut client,
            "teams",
            &[
                (
                    20,
                    team(
                        "red",
                        s2c::TeamsAction::Create {
                            info: info(),
                            players: Vec::new(),
                        },
                    ),
                ),
                (
                    20,
                    team(
                        "blue",
                        s2c::TeamsAction::Create {
                            info: info(),
                            players: vec!["Steve".into()],
                        },
                    ),
                ),
                (
                    30,
                    team(
                        "red",
                        s2c::TeamsAction::AddPlayers {
                            players: vec!["Steve".into()],
                        },
                    ),
                ),
                (40, team("red", s2c::TeamsAction::Remove)),
            ],
        );
        assert!(seen.contains("teams [(\"blue\", [])]"), "{seen}");
    }

    /// A column a kept bulk loaded, unloaded twice: still unloaded in the clip (the second
    /// unload used to drop the first, and the bulk loaded the column again).
    #[test]
    fn a_column_unloaded_twice_stays_unloaded() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let bulk = S2CPlay::MapChunkBulk(mc_protocol::chunk::MapChunkBulk {
            has_sky_light: true,
            columns: [(3, 0, 1u16), (4, 0, 0)]
                .iter()
                .map(|&(x, z, mask)| mc_protocol::chunk::ChunkBulkColumn {
                    chunk_x: x,
                    chunk_z: z,
                    primary_bit_mask: mask,
                    data: vec![
                        3;
                        mc_protocol::chunk::extracted_data_size(
                            mask.count_ones(),
                            true,
                            true
                        )
                    ],
                })
                .collect(),
        });
        let seen = clip_reads_as_recorded(
            &mut client,
            "a double unload",
            &[(20, bulk), (30, chunk(4, 0, 0, 0)), (40, chunk(4, 0, 0, 0))],
        );
        assert!(
            seen.contains("(3, 0)") && !seen.contains("(4, 0)"),
            "{seen}"
        );
    }

    /// A sign update for a column that is not loaded: the client's "Unable to locate sign" line
    /// is in the clip's chat too.
    #[test]
    fn a_sign_update_nobody_can_place_leaves_its_chat_line() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let line = |t: &str| format!("{{\"text\":\"{t}\"}}");
        let seen = clip_reads_as_recorded(
            &mut client,
            "a sign in an unloaded column",
            &[(
                30,
                S2CPlay::UpdateSign(s2c::UpdateSign {
                    position: mc_math::BlockPos::new(100, 70, 100),
                    lines: [line("a"), line("b"), line("c"), line("d")],
                }),
            )],
        );
        assert!(
            seen.contains("Unable to locate sign at 100, 70, 100"),
            "{seen}"
        );
    }

    fn bulk(sky: bool, columns: &[(i32, i32)]) -> S2CPlay {
        S2CPlay::MapChunkBulk(mc_protocol::chunk::MapChunkBulk {
            has_sky_light: sky,
            columns: columns
                .iter()
                .map(|&(x, z)| mc_protocol::chunk::ChunkBulkColumn {
                    chunk_x: x,
                    chunk_z: z,
                    primary_bit_mask: 1,
                    data: vec![3; mc_protocol::chunk::extracted_data_size(1, sky, true)],
                })
                .collect(),
        })
    }

    /// A bulk whose sky light matches the world's splits into its columns, each then dropped
    /// on its own; one that does not stays whole, and an unload of one of its columns stays
    /// with it (the bulk would load that column again).
    #[test]
    fn bulks_split_into_columns_unless_the_world_reads_them_differently() {
        let records = vec![
            packet(0, &join()),
            packet(0, &bulk(true, &[(0, 0), (1, 0)])),
            packet(0, &chunk(1, 0, 0, 0)),
            packet(0, &bulk(false, &[(5, 5), (6, 5)])),
            packet(0, &chunk(6, 5, 0, 0)),
            tick(0, 1),
        ];
        let state = decoded(&build(records, 10).state);
        let summary: Vec<String> = state
            .iter()
            .filter_map(|packet| match packet {
                S2CPlay::ChunkData(chunk) => Some(format!(
                    "column {} {} mask {}",
                    chunk.chunk_x, chunk.chunk_z, chunk.primary_bit_mask
                )),
                S2CPlay::MapChunkBulk(bulk) => Some(format!("bulk {}", bulk.columns.len())),
                _ => None,
            })
            .collect();
        assert_eq!(
            summary,
            vec!["column 0 0 mask 1", "bulk 2", "column 6 5 mask 0"],
            "{state:?}"
        );
    }

    fn chunk_summary(state: &[Record]) -> Vec<String> {
        decoded(state)
            .iter()
            .filter_map(|packet| match packet {
                S2CPlay::ChunkData(chunk) => Some(format!(
                    "column {} {} mask {}",
                    chunk.chunk_x, chunk.chunk_z, chunk.primary_bit_mask
                )),
                S2CPlay::MapChunkBulk(bulk) => Some(format!("bulk {}", bulk.columns.len())),
                _ => None,
            })
            .collect()
    }

    /// A column a whole bulk loaded, then loaded on its own and unloaded: the bulk is kept for
    /// its other column, so the unload stays with it, however the column was loaded in between.
    #[test]
    fn an_unload_stays_while_any_kept_bulk_loads_the_column() {
        let own_load = vec![
            packet(0, &join()),
            packet(0, &bulk(false, &[(5, 5), (6, 5)])),
            packet(0, &chunk(6, 5, 0, 0)),
            packet(0, &chunk(6, 5, 1, 0)),
            packet(0, &chunk(6, 5, 0, 0)),
            tick(0, 1),
        ];
        let state = build(own_load, 10).state;
        assert_eq!(
            chunk_summary(&state),
            vec!["bulk 2", "column 6 5 mask 0"],
            "{:?}",
            decoded(&state)
        );

        let split_load = vec![
            packet(0, &join()),
            packet(0, &bulk(false, &[(5, 5), (6, 5)])),
            packet(0, &bulk(true, &[(6, 5), (7, 5)])),
            packet(0, &chunk(6, 5, 0, 0)),
            tick(0, 1),
        ];
        let state = build(split_load, 10).state;
        assert_eq!(
            chunk_summary(&state),
            vec!["bulk 2", "column 7 5 mask 1", "column 6 5 mask 0"],
            "{:?}",
            decoded(&state)
        );
    }

    /// A tick record with the player's sprint flag and countdown as that tick left them.
    fn sprint_tick(client_tick: u64, left: i32, sprinting: bool) -> Record {
        let mut state = mc_physics::state::PhysicsState::new_player(mc_math::DVec3::ZERO);
        state.sprinting_ticks_left = left;
        state.sprinting = sprinting;
        let record = TickRecord {
            client_tick,
            input_allowed: true,
            keys: super::super::codec::KeyRecord::default(),
            input: mc_physics::state::MoveInput::default(),
            third_person_view: 0,
            held_slot: 0,
            player: Some(PlayerStateRecord::capture(&state)),
        };
        Record {
            time: 0,
            stream: StreamId::Client(KIND_TICK),
            payload: record.encode(),
        }
    }

    /// The player's movement speed attribute, with or without a sprint entry.
    fn speed(sprint: Option<f64>) -> S2CPlay {
        S2CPlay::EntityProperties(s2c::EntityProperties {
            entity_id: 7,
            properties: vec![s2c::AttributePropertySnapshot {
                key: "generic.movementSpeed".into(),
                base_value: 0.1,
                modifiers: sprint
                    .map(|amount| s2c::AttributeModifierSnapshot {
                        uuid: uuid::Uuid::from_u128(0x662A6B8D_DA3E_4C1C_8813_96EA6097278D),
                        amount,
                        operation: s2c::AttributeModifierOperation::Multiply,
                    })
                    .into_iter()
                    .collect(),
            }],
        })
    }

    fn sprint_flag(sprinting: bool) -> S2CPlay {
        S2CPlay::EntityMetadata(s2c::EntityMetadata {
            entity_id: 7,
            metadata: vec![mc_protocol::MetadataEntry {
                index: 0,
                value: mc_protocol::MetadataValue::Byte(if sprinting { 0x08 } else { 0 }),
            }],
        })
    }

    /// The sprint entry a state gives the player: the one the last write
    /// before its last tick left, whether that was the player's own start or stop, an attribute
    /// packet, or a new player.
    #[test]
    fn a_state_gives_the_player_the_sprint_entry_its_last_write_left() {
        let boost = Some(mc_physics::state::SPRINT_SPEED_BOOST);
        let entry = |records: &[Record]| {
            let mut all = vec![packet(0, &join())];
            all.extend_from_slice(records);
            let state = build(all, 10).state;
            let ops: Vec<StateOp> = state
                .iter()
                .filter(|record| record.stream == StreamId::Client(KIND_STATE))
                .filter_map(|record| StateOp::decode(&record.payload))
                .collect();
            let at = ops
                .iter()
                .position(|op| matches!(op, StateOp::Player { .. }))
                .expect("a player record");
            match ops.get(at + 1) {
                Some(StateOp::Sprint { amount }) => *amount,
                other => panic!("no sprint entry after the player record: {other:?}"),
            }
        };
        // A start, and its countdown running.
        assert_eq!(
            entry(&[sprint_tick(1, 600, true), sprint_tick(2, 599, true)]),
            boost
        );
        // An attribute packet without the entry after the start (the server's view of an
        // earlier stop): gone, though the countdown runs on.
        assert_eq!(
            entry(&[
                sprint_tick(1, 600, true),
                packet(0, &speed(None)),
                sprint_tick(2, 599, true)
            ]),
            None
        );
        // A stop.
        assert_eq!(
            entry(&[sprint_tick(1, 600, true), sprint_tick(2, 0, false)]),
            None
        );
        // An attribute packet with the entry, then no start: its entry.
        assert_eq!(
            entry(&[packet(0, &speed(Some(0.25))), sprint_tick(1, 0, false)]),
            Some(0.25)
        );
        // An echoed flag the tick turned off: a stop, though the countdown was at 0.
        assert_eq!(
            entry(&[
                packet(0, &speed(Some(0.25))),
                sprint_tick(1, 0, false),
                packet(0, &sprint_flag(true)),
                sprint_tick(2, 0, false)
            ]),
            None
        );
        // An echoed flag the tick left on: no write.
        assert_eq!(
            entry(&[
                packet(0, &speed(Some(0.25))),
                sprint_tick(1, 0, false),
                packet(0, &sprint_flag(true)),
                sprint_tick(2, 0, true)
            ]),
            Some(0.25)
        );
        // A new player has none.
        assert_eq!(
            entry(&[
                sprint_tick(1, 600, true),
                packet(0, &respawn(0)),
                sprint_tick(2, 0, true)
            ]),
            None
        );
    }

    /// What a replay's player reads at `time`: health, the last hit, the hurt timers.
    fn hurt_at(
        client: &mut Client,
        meta: mc_replay::ReplayMeta,
        records: Vec<Record>,
        time: ReplayTime,
    ) -> String {
        client.replay_open_records(meta, records).expect("opens");
        client.replay_render_at(time);
        let seen = client.session.as_ref().map(|session| {
            let local = &session.state().local;
            format!(
                "health {} last damage {} hurt {} resistant {}",
                local.health, local.last_damage, local.hurt_time, local.hurt_resistant_time
            )
        });
        client.replay_close();
        format!("{seen:?}")
    }

    /// A hit, a regeneration and a hurt the health did not show (absorption took it) shortly
    /// before a clip: the clip's player has the health, the last hit and the hurt timers the
    /// recording's had at the clip's start.
    #[test]
    fn a_clips_player_has_the_hurt_timers_the_recording_had() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let health = |health: f32, food_level: i32| {
            S2CPlay::UpdateHealth(s2c::UpdateHealth {
                health,
                food_level,
                saturation_level: 5.0,
            })
        };
        let hurt = S2CPlay::EntityStatus(s2c::EntityStatus {
            entity_id: 7,
            opcode: 2,
        });
        let regenerated = vec![
            (60, health(20.0, 20)),
            (70, health(15.0, 20)),
            (76, health(16.0, 20)),
            (78, health(16.0, 19)),
        ];
        let mut hurt_after = regenerated.clone();
        hurt_after.push((79, hurt));
        for (label, packets) in [
            ("a regeneration after a hit", regenerated),
            ("a hurt after them", hurt_after),
        ] {
            let (records, meta, end) = ticked(100, &packets);
            let start = 80 * 50_000 + 10_000;
            let full = hurt_at(&mut client, meta.clone(), records.clone(), start);
            let (clip_meta, clip, clip_start) = cut_clip(&records, &meta, start, end);
            let in_clip = hurt_at(&mut client, clip_meta, clip, clip_start);
            assert_eq!(full, in_clip, "{label}");
            println!("{label}: {full}");
        }
    }

    /// A clip's player record leaves the local entity's packet fields where the end of a tick
    /// leaves them: on the player (here standing on the ground), not where the last packet
    /// before it left them.
    #[test]
    fn a_clips_player_record_leaves_the_packet_fields_on_the_player() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let feet = mc_math::DVec3::new(8.5, 65.0, 8.5);
        let mut standing = mc_physics::state::PhysicsState::new_player(feet);
        standing.on_ground = true;
        let player = PlayerStateRecord::capture(&standing);
        let (mut records, meta, end) = ticked(100, &[]);
        for record in &mut records {
            if record.stream == StreamId::Client(KIND_TICK) {
                let mut tick = TickRecord::decode(&record.payload).expect("a tick record");
                tick.player = Some(player);
                record.payload = tick.encode();
            }
        }
        let start = 80 * 50_000 + 10_000;
        let (clip_meta, clip, clip_start) = cut_clip(&records, &meta, start, end);
        client.replay_open_records(clip_meta, clip).expect("opens");
        client.replay_render_at(clip_start);
        let fields = client.session.as_ref().map(|session| {
            let local = &session.state().local;
            (local.on_ground, local.packet_position)
        });
        client.replay_close();
        assert_eq!(fields, Some((true, feet)));
    }

    /// A spectator is no-clip from a clip's first frame, as the recording's last tick left it:
    /// every tick sets the flag from spectator mode before it moves the player (vanilla 1.8.9's
    /// `EntityPlayer.onUpdate`), and the player record does not carry it.
    #[test]
    fn a_clips_spectator_is_no_clip_as_in_the_recording() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let own = uuid::Uuid::from_u128(7);
        let spectating =
            S2CPlay::PlayerListItem(s2c::PlayerListItem::AddPlayer(vec![s2c::AddPlayerEntry {
                uuid: own,
                username: "Dev".to_owned(),
                properties: Vec::new(),
                game_mode: s2c::GameMode::Spectator,
                ping: 0,
                display_name: None,
            }]));
        let feet = mc_math::DVec3::new(8.5, 65.0, 8.5);
        let player = PlayerStateRecord::capture(&mc_physics::state::PhysicsState::new_player(feet));
        let (mut records, mut meta, end) = ticked(100, &[(1, spectating)]);
        for record in &mut records {
            if record.stream == StreamId::Client(KIND_TICK) {
                let mut tick = TickRecord::decode(&record.payload).expect("a tick record");
                tick.player = Some(player);
                record.payload = tick.encode();
            }
        }
        meta.player_uuid = own.to_string();
        let no_clip = |client: &Client| {
            client
                .session
                .as_ref()
                .and_then(crate::session::Session::predictor)
                .map(|predictor| predictor.state.no_clip)
        };
        let start = 80 * 50_000 + 10_000;
        client
            .replay_open_records(meta.clone(), records.clone())
            .expect("opens");
        client.replay_render_at(start);
        let recorded = no_clip(&client);
        client.replay_close();
        let (clip_meta, clip, clip_start) = cut_clip(&records, &meta, start, end);
        client.replay_open_records(clip_meta, clip).expect("opens");
        client.replay_render_at(clip_start);
        let in_clip = no_clip(&client);
        client.replay_close();
        assert_eq!(recorded, Some(true), "the recording's ticks");
        assert_eq!(in_clip, recorded, "the clip");
    }

    /// Tab-list updates go once every entry in them is set again later; additions and
    /// removals stay.
    #[test]
    fn tab_list_updates_go_once_set_again() {
        use s2c::PlayerListItem as Item;
        let (a, b) = (uuid::Uuid::from_u128(1), uuid::Uuid::from_u128(2));
        let latency = |uuids: &[uuid::Uuid], ping: i32| {
            S2CPlay::PlayerListItem(Item::UpdateLatency(
                uuids
                    .iter()
                    .map(|uuid| s2c::UpdateLatencyEntry { uuid: *uuid, ping })
                    .collect(),
            ))
        };
        let add = S2CPlay::PlayerListItem(Item::AddPlayer(
            [a, b]
                .iter()
                .map(|uuid| s2c::AddPlayerEntry {
                    uuid: *uuid,
                    username: format!("p{}", uuid.as_u128()),
                    properties: Vec::new(),
                    game_mode: s2c::GameMode::Survival,
                    ping: 0,
                    display_name: None,
                })
                .collect(),
        ));
        let records = vec![
            packet(0, &join()),
            packet(0, &add),
            packet(0, &latency(&[a], 10)),
            packet(0, &latency(&[a, b], 20)),
            packet(0, &latency(&[a], 30)),
            tick(0, 1),
        ];
        let state = decoded(&build(records, 10).state);
        let pings: Vec<Vec<i32>> = state
            .iter()
            .filter_map(|packet| match packet {
                S2CPlay::PlayerListItem(Item::UpdateLatency(entries)) => {
                    Some(entries.iter().map(|entry| entry.ping).collect())
                }
                _ => None,
            })
            .collect();
        assert_eq!(pings, vec![vec![20, 20], vec![30]]);
        assert!(state
            .iter()
            .any(|packet| matches!(packet, S2CPlay::PlayerListItem(Item::AddPlayer(_)))));
    }

    fn hud_tag(payload: &[u8], tag: u8) -> Option<u32> {
        (payload.first() == Some(&tag)).then_some(u32::from(tag))
    }

    fn test_clicks(payload: &[u8]) -> Option<u32> {
        hud_tag(payload, 1)
    }

    fn test_fps(payload: &[u8]) -> Option<u32> {
        hud_tag(payload, 2)
    }

    /// A stand-in for HUD records: tag 1 a click (the last second counts), tag 2 the FPS (the
    /// last value counts).
    const TEST_CARRIED: &[Carry] = &[
        Carry {
            kind: 200,
            key: test_clicks,
            keep: Keep::Within(1_000_000),
        },
        Carry {
            kind: 200,
            key: test_fps,
            keep: Keep::Latest,
        },
    ];

    /// The carry table: the latest record of a kept kind goes into the state, the recent ones
    /// come along at their own times (the clip starts early enough for them), older ones and
    /// records no entry covers stay behind.
    #[test]
    fn a_state_carries_the_latest_and_the_recent_records_it_is_told_to() {
        let hud = |time, payload: &[u8]| Record {
            time,
            stream: StreamId::Client(200),
            payload: payload.to_vec(),
        };
        let records = vec![
            packet(0, &join()),
            hud(100_000, &[2, 30]),
            hud(500_000, &[1, 0]),
            tick(1_000_000, 1),
            hud(2_400_000, &[1, 1]),
            hud(2_900_000, &[1, 2]),
            hud(2_950_000, &[2, 60]),
            hud(2_960_000, &[7, 7]),
            tick(2_990_000, 2),
            hud(3_500_000, &[1, 3]),
            tick(3_500_000, 3),
        ];
        let start = 3_000_000;
        let cut = ClipStateBuilder::carrying(TEST_CARRIED)
            .build(&mut Records(records), (start, start + 1_000_000), start)
            .expect("a start");
        let carried: Vec<&[u8]> = cut
            .state
            .iter()
            .filter(|record| record.stream == StreamId::Client(200))
            .map(|record| record.payload.as_slice())
            .collect();
        assert_eq!(carried, vec![&[2u8, 60][..]], "the latest FPS only");
        let recent: Vec<(ReplayTime, &[u8])> = cut
            .lead
            .iter()
            .filter(|record| record.stream == StreamId::Client(200))
            .map(|record| (record.time, record.payload.as_slice()))
            .collect();
        assert_eq!(
            recent,
            vec![(2_400_000, &[1u8, 1][..]), (2_900_000, &[1, 2][..])],
            "the clicks of the second before the start, at their times"
        );
        assert_eq!(
            cut.base, 2_400_000,
            "the clip starts early enough to hold them"
        );
        assert_eq!(
            cut.keep_from, 9,
            "its own records from the click after the start"
        );
    }

    /// The real table carries the replay HUD's records (`mhud.rs`), so CPS, FPS and Toggle
    /// Sprint read at a clip's first frame as they did in the recording: the FPS and the Toggle
    /// Sprint status standing at the start, and every press whose record is at most 1.1 s
    /// older than the start, at its own time (the CPS counter's second, plus up to a frame for a
    /// press that came in after its record's time). An older press, a record this build cannot
    /// read and the clip's own records stay where they are.
    #[test]
    fn a_state_carries_the_replay_huds_records() {
        use super::super::mhud::{HudRecord, KIND_HUD};
        let hud = |time, record: HudRecord| {
            let mut payload = Vec::new();
            record.encode_into(&mut payload);
            Record {
                time,
                stream: StreamId::Client(KIND_HUD),
                payload,
            }
        };
        let click = |slot, lead_ms| HudRecord::Click { slot, lead_ms };
        let start = 5_000_000;
        let records = vec![
            packet(0, &join()),
            hud(100_000, HudRecord::Fps(30)),
            hud(200_000, HudRecord::Sprint(2)),
            hud(1_000_000, click(0, 0)),
            tick(1_000_000, 1),
            // 1.15 s before the start: outside the window.
            hud(3_850_000, click(0, 0)),
            // 1.05 s before: inside (a press 16 ms after its record's time).
            hud(3_950_000, click(1, -16)),
            hud(4_500_000, click(0, 3)),
            hud(4_800_000, HudRecord::Fps(144)),
            hud(4_900_000, HudRecord::Sprint(5)),
            // A version this build cannot read.
            Record {
                time: 4_950_000,
                stream: StreamId::Client(KIND_HUD),
                payload: vec![9, 2, 60],
            },
            tick(4_990_000, 2),
            hud(5_200_000, click(0, 0)),
            tick(5_200_000, 3),
        ];
        let cut = ClipStateBuilder::default()
            .build(&mut Records(records), (start, start + 1_000_000), start)
            .expect("a start");
        let huds = |records: &[Record]| -> Vec<(ReplayTime, Option<HudRecord>)> {
            records
                .iter()
                .filter(|record| record.stream == StreamId::Client(KIND_HUD))
                .map(|record| (record.time, HudRecord::decode(&record.payload)))
                .collect()
        };
        let mut standing: Vec<String> = huds(&cut.state)
            .into_iter()
            .map(|(_, record)| format!("{record:?}"))
            .collect();
        standing.sort();
        assert_eq!(
            standing,
            vec![
                format!("{:?}", Some(HudRecord::Fps(144))),
                format!("{:?}", Some(HudRecord::Sprint(5))),
            ],
            "the latest FPS and Toggle Sprint status, nothing else"
        );
        assert_eq!(
            huds(&cut.lead),
            vec![
                (3_950_000, Some(click(1, -16))),
                (4_500_000, Some(click(0, 3))),
            ],
            "the presses of the window before the start, at their times"
        );
        assert_eq!(cut.base, 3_950_000, "the clip starts early enough");
    }

    /// The real table carries the voice chat (`mc_replay::voice`): everybody in it, the groups and
    /// the rules as they are at the start, and the last tenth of a second of a talk that goes on,
    /// which the codec needs to sound as it did. What was said before that stays behind.
    #[test]
    fn a_state_carries_the_voice_chat() {
        use mc_replay::voice::{
            Group, Person, Reason, Roster, Rules, Speaker, VoiceFrame, VoiceRecord, KIND,
        };
        let voice = |time, payload: &[u8]| Record {
            time,
            stream: StreamId::Client(KIND),
            payload: payload.to_vec(),
        };
        let (robin, kim) = (Speaker::Account(0xA1), Speaker::Account(0xA2));
        let person = |name: &str, state| Person {
            name: name.to_owned(),
            state,
            entity: Some(11),
        };
        let mut told = Roster::default();
        let mut there = Roster {
            rules: Some(Rules {
                linear: true,
                range: 40,
                whisper_range: 6,
            }),
            ..Roster::default()
        };
        there
            .people
            .insert(robin, person("Robin", Person::IN_VOICE));
        there.people.insert(kim, person("Kim", Person::IN_VOICE));
        for (id, name) in [(3, "Blue"), (4, "Red")] {
            let name = name.to_owned();
            there.groups.insert(
                id,
                Group {
                    name,
                    ..Group::default()
                },
            );
        }
        let mut records = vec![packet(0, &join())];
        told.follow(&there, |payload| records.push(voice(100_000, payload)));
        records.push(tick(1_000_000, 1));
        // Kim left the voice chat since, and one of the groups is no more.
        there.people.insert(kim, person("Kim", 0));
        there.groups.remove(&4);
        told.follow(&there, |payload| records.push(voice(2_000_000, payload)));
        // Robin talks from half a second before the start until after it.
        for sequence in 0..40u16 {
            let frame = VoiceFrame {
                speaker: robin,
                offset: 30_000,
                sequence,
                reason: Reason::Nearby,
                whisper: false,
                last: false,
                group: 0,
                range: 40,
                position: None,
                packet: &[7; 40],
            };
            let mut payload = Vec::new();
            assert!(frame.encode_into(&mut payload));
            records.push(voice(2_510_000 + u64::from(sequence) * 20_000, &payload));
        }
        records.push(tick(2_990_000, 2));
        records.push(tick(3_200_000, 3));
        records.sort_by_key(|record| record.time);
        let start = 3_000_000;
        let cut = ClipStateBuilder::default()
            .build(&mut Records(records), (start, start + 1_000_000), start)
            .expect("a start");
        let of_voices = |record: &&Record| record.stream == StreamId::Client(KIND);
        let mut known = Roster::default();
        for record in cut.state.iter().filter(of_voices) {
            let record = VoiceRecord::decode(&record.payload).expect("a voice record");
            assert!(!matches!(record, VoiceRecord::Frame(_)));
            known.apply(&record);
        }
        assert_eq!(known, there, "what the clip says of everybody at its start");
        let run_up: Vec<(ReplayTime, u16)> = cut
            .lead
            .iter()
            .filter(of_voices)
            .map(|record| match VoiceRecord::decode(&record.payload) {
                Some(VoiceRecord::Frame(frame)) => (record.time, frame.sequence),
                other => panic!("no frame: {other:?}"),
            })
            .collect();
        let expected: Vec<(ReplayTime, u16)> = (0..5)
            .map(|n| (2_910_000 + u64::from(n) * 20_000, 20 + n))
            .collect();
        assert_eq!(
            run_up, expected,
            "the frames just before it, at their times"
        );
        assert_eq!(cut.base, 2_910_000, "the clip starts early enough");
    }

    #[test]
    fn state_records_round_trip() {
        for op in [
            StateOp::Clock {
                client_tick: Some(123_456),
                ticks_run: 789,
                time: -1_500_000,
            },
            StateOp::Clock {
                client_tick: None,
                ticks_run: 0,
                time: 7,
            },
            StateOp::Player {
                tick: Box::new(TickRecord::decode(&tick(0, 42).payload).expect("a tick")),
            },
            StateOp::SubTick {
                record: Box::new(SubTickRecord {
                    tick: TickRecord {
                        player: Some(PlayerStateRecord::capture(
                            &mc_physics::state::PhysicsState::new_player(mc_math::DVec3::new(
                                1.5, 64.0, -2.5,
                            )),
                        )),
                        ..TickRecord::decode(&tick(0, 42).payload).expect("a tick")
                    },
                    sub: 1,
                    fast: vec![-3, 7, 4_000],
                    sub_step: super::super::codec::SubStepRecord {
                        ground_window: 2,
                        ground_window_slipperiness: 0.6,
                        tick_phase: 1,
                        slime_hold: Some((-0.25, true)),
                        soul_sand_seen: 3,
                        plan: Some(super::super::codec::TickPlan {
                            step_gate_y: Some(64.0),
                            tick_floor_y: Some(64.0),
                            tick_end_y: Some(63.9),
                            tick_end_motion: -0.0784,
                            y_hold: None,
                            tick_collided_horizontally: true,
                            sub_tick_vel_y: -0.0784,
                        }),
                        ..Default::default()
                    },
                }),
            },
            StateOp::End { popup_ticks: 17 },
        ] {
            let bytes = op.encode();
            // Only a sub-tick's op gives its record to the decode chain.
            let sub_tick = match &op {
                StateOp::SubTick { record } => Some(record.as_ref().clone()),
                _ => None,
            };
            assert_eq!(StateOp::decode_sub_tick(&bytes), sub_tick);
            assert_eq!(StateOp::decode(&bytes), Some(op));
        }
        assert_eq!(StateOp::decode(&[]), None);
        assert_eq!(
            StateOp::decode(&[1, 9]),
            None,
            "an op this build does not know"
        );
    }

    /// A clock record no recording could have (more ticks than the longest recording holds, or
    /// a time outside it) is left out; the largest possible one is not.
    #[test]
    fn impossible_clock_records_are_left_out() {
        let clock = |ticks_run, time| {
            StateOp::decode(
                &StateOp::Clock {
                    client_tick: Some(1),
                    ticks_run,
                    time,
                }
                .encode(),
            )
        };
        let span = i64::try_from(mc_replay::MAX_META_TIME).expect("30 days of µs");
        assert!(clock(MAX_STATE_TICKS, 0).is_some());
        assert!(clock(1, -span).is_some());
        assert!(clock(1, span).is_some());
        assert_eq!(clock(MAX_STATE_TICKS + 1, 0), None);
        assert_eq!(clock(u64::MAX, 0), None);
        assert_eq!(clock(1, span + 1), None);
        assert_eq!(clock(1, -span - 1), None);
    }

    /// Running the HUD's countdowns on by `n` is `n` calls of `Hud::tick`: the counter (wrapping
    /// on the way), the overlay message's and the held-item name's timers, and a title that runs
    /// out on the way (its texts cleared) or does not.
    #[test]
    fn hud_ticks_are_that_many_hud_ticks() {
        let hud = || {
            let mut hud = mc_ui::screens::hud::Hud::new();
            hud.update_counter = i32::MAX - 3;
            hud.record_ticks = 10;
            hud.highlight_ticks = 40;
            hud.title_timer = 11;
            hud.title = "title".into();
            hud.subtitle = "sub".into();
            hud
        };
        let read = |hud: &mc_ui::screens::hud::Hud| {
            (
                hud.update_counter,
                hud.record_ticks,
                hud.highlight_ticks,
                hud.title_timer,
                hud.title.clone(),
                hud.subtitle.clone(),
            )
        };
        for ticks in [0u64, 1, 2, 9, 10, 11, 12, 60, 1_000] {
            let mut ticked = hud();
            for _ in 0..ticks {
                ticked.tick();
            }
            let mut counted = hud();
            hud_ticks(&mut counted, ticks);
            assert_eq!(read(&counted), read(&ticked), "{ticks} ticks");
        }
        // Past `i32::MAX` ticks: everything down to zero, the counter by the low 32 bits.
        let mut counted = hud();
        hud_ticks(&mut counted, (1 << 32) + 5);
        assert_eq!(
            read(&counted),
            (
                (i32::MAX - 3).wrapping_add(5),
                0,
                0,
                0,
                String::new(),
                String::new()
            )
        );
    }

    /// A full recording's records, of every kind the fold keeps:
    /// chunks, bulks split and whole, block changes, an explosion, entities that move, change
    /// and leave, a respawn in the same world, chat, health, the held slot, the scoreboard, a
    /// title, the recorded inventory and screen, F1, and ticks between them.
    fn recording_for_saved_states() -> Vec<Record> {
        let change = |x: i32, id: i32| {
            S2CPlay::BlockChange(s2c::BlockChange {
                position: mc_math::BlockPos::new(x, 70, 1),
                block_state_id: id,
            })
        };
        let chat = |text: &str| {
            S2CPlay::Chat(s2c::Chat {
                component: format!("{{\"text\":\"{text}\"}}"),
                position: 0,
            })
        };
        let health = |health: f32| {
            S2CPlay::UpdateHealth(s2c::UpdateHealth {
                health,
                food_level: 20,
                saturation_level: 5.0,
            })
        };
        let metadata = |value: i8| {
            S2CPlay::EntityMetadata(s2c::EntityMetadata {
                entity_id: 20,
                metadata: vec![mc_protocol::MetadataEntry {
                    index: 0,
                    value: mc_protocol::MetadataValue::Byte(value),
                }],
            })
        };
        let client = |time: ReplayTime, kind: u8, payload: Vec<u8>| Record {
            time,
            stream: StreamId::Client(kind),
            payload,
        };
        let hud_hidden = |hidden: bool| {
            let mut payload = Vec::new();
            EventRecord::HudHidden(hidden).encode_into(&mut payload);
            payload
        };
        let inventory = {
            let mut payload = Vec::new();
            InventoryRecord {
                slots: vec![(36, None), (37, None)],
            }
            .encode_into(&mut payload);
            payload
        };
        let screen = {
            let mut payload = Vec::new();
            ScreenRecord {
                state: Some(ScreenState::Inventory),
                pointer: Some((3, -4)),
                slots: Vec::new(),
                layout: None,
            }
            .encode_into(&mut payload);
            payload
        };
        vec![
            packet(0, &join()),
            client(0, KIND_EVENT, hud_hidden(false)),
            packet(0, &chunk(0, 0, 1, 1)),
            packet(0, &chunk(1, 0, 1, 1)),
            packet(0, &bulk(true, &[(2, 0), (3, 0), (4, 0)])),
            packet(0, &bulk(false, &[(5, 0), (6, 0)])),
            tick(0, 100),
            packet(50_000, &change(2, 16)),
            packet(50_000, &zombie(20, 0)),
            packet(50_000, &zombie(21, 0)),
            packet(50_000, &metadata(1)),
            packet(50_000, &chat("one")),
            packet(50_000, &health(20.0)),
            tick(50_000, 101),
            packet(100_000, &chunk(0, 0, 1, 2)),
            packet(100_000, &chunk(3, 0, 0, 0)),
            packet(100_000, &chunk(6, 0, 0, 0)),
            packet(100_000, &change(3, 32)),
            packet(
                100_000,
                &S2CPlay::EntityRelMove(s2c::EntityRelMove {
                    entity_id: 20,
                    delta_x: 32,
                    delta_y: 0,
                    delta_z: 0,
                    on_ground: true,
                }),
            ),
            packet(
                100_000,
                &S2CPlay::DestroyEntities(s2c::DestroyEntities {
                    entity_ids: vec![21],
                }),
            ),
            packet(100_000, &health(14.0)),
            packet(100_000, &metadata(3)),
            tick(100_000, 102),
            packet(
                150_000,
                &S2CPlay::Explosion(s2c::Explosion {
                    x: 33.5,
                    y: 70.0,
                    z: 1.5,
                    strength: 2.0,
                    affected_blocks: vec![
                        s2c::ExplosionAffectedBlock {
                            dx: 0,
                            dy: 0,
                            dz: 0,
                        },
                        s2c::ExplosionAffectedBlock {
                            dx: 1,
                            dy: 0,
                            dz: 0,
                        },
                    ],
                    motion_x: 0.0,
                    motion_y: 0.0,
                    motion_z: 0.0,
                }),
            ),
            packet(150_000, &chat("two")),
            packet(
                150_000,
                &S2CPlay::HeldItemChange(s2c::HeldItemChange { slot: 3 }),
            ),
            packet(
                150_000,
                &S2CPlay::ScoreboardObjective(s2c::ScoreboardObjective {
                    objective_name: "board".into(),
                    mode: s2c::ScoreboardObjectiveMode::Create {
                        display_name: "Board".into(),
                        render_type: s2c::ScoreboardRenderType::Integer,
                    },
                }),
            ),
            packet(
                150_000,
                &S2CPlay::UpdateScore(s2c::UpdateScore {
                    player_name: "line".into(),
                    objective_name: "board".into(),
                    action: s2c::UpdateScoreAction::Change { value: 4 },
                }),
            ),
            packet(
                150_000,
                &S2CPlay::Title(s2c::Title::SetTitle {
                    text: "{\"text\":\"go\"}".into(),
                }),
            ),
            client(150_000, KIND_INVENTORY, inventory),
            client(150_000, KIND_SCREEN, screen),
            tick(150_000, 103),
            packet(200_000, &chat("three")),
            packet(200_000, &mount(7, 20)),
            packet(200_000, &respawn(0)),
            packet(200_000, &step(20)),
            client(200_000, KIND_EVENT, hud_hidden(true)),
            packet(200_000, &health(15.0)),
            tick(200_000, 104),
            tick(250_000, 105),
        ]
    }

    /// A saved state names the file's records instead of holding
    /// them. Read back against the file, its items at every tick are exactly the records a
    /// clip's state cut at that tick holds (a clip with its time 0 at the file's, nothing
    /// carried), in the same order: the state a jump applies is the clip state, nothing less.
    #[test]
    fn a_saved_state_is_the_clip_state_at_its_tick_by_reference() {
        use super::super::saved_state::Item;
        let records = recording_for_saved_states();
        let resolve = |item: &Item| -> (StreamId, Vec<u8>) {
            match item {
                Item::Ref(place) => {
                    let record = &records[*place as usize];
                    assert_eq!(record.stream, StreamId::Packet, "a place names a packet");
                    (StreamId::Packet, record.payload.clone())
                }
                Item::Column(place, index) => {
                    let Ok(S2CPlay::MapChunkBulk(bulk)) =
                        decode_packet(&records[*place as usize].payload)
                    else {
                        panic!("a column of a bulk");
                    };
                    let column = bulk.columns[usize::from(*index)].clone();
                    (StreamId::Packet, encode(&bulk_column(column)))
                }
                Item::Packet(payload) => (StreamId::Packet, payload.clone()),
                Item::Client(kind, payload) => (StreamId::Client(*kind), payload.clone()),
                Item::Clock {
                    client_tick,
                    ticks_run,
                    time,
                } => (
                    StreamId::Client(KIND_STATE),
                    StateOp::Clock {
                        client_tick: *client_tick,
                        ticks_run: *ticks_run,
                        time: *time,
                    }
                    .encode(),
                ),
            }
        };
        let mut cuts = 0;
        for (cut, record) in records.iter().enumerate() {
            if record.stream != StreamId::Client(KIND_TICK) {
                continue;
            }
            cuts += 1;
            let mut clip = Fold {
                carried: &[],
                ..Fold::default()
            };
            let mut saved = Fold::for_saved_states();
            for (place, record) in records.iter().enumerate().take(cut + 1) {
                let view = RecordRef {
                    time: record.time,
                    stream: record.stream,
                    payload: &record.payload,
                };
                for fold in [&mut clip, &mut saved] {
                    fold.at(record.time);
                    if record.stream == StreamId::Client(KIND_TICK) {
                        fold.tick(TickRecord::decode(&record.payload).expect("a tick"));
                    } else {
                        fold.set_place(place as u64);
                        fold.record(&view);
                    }
                }
            }
            let items = saved.saved_items();
            assert!(
                items.iter().any(|item| matches!(item, Item::Ref(_))),
                "the saved state names records"
            );
            let (state, _) = clip.finish(0);
            let expected: Vec<(StreamId, Vec<u8>)> = state
                .into_iter()
                .map(|record| (record.stream, record.payload))
                .collect();
            let got: Vec<(StreamId, Vec<u8>)> = items.iter().map(resolve).collect();
            assert_eq!(got, expected, "the saved state at the tick record {cut}");
            // The fold goes on after a saved state: the next one sees the same records.
            let again: Vec<(StreamId, Vec<u8>)> = saved.saved_items().iter().map(resolve).collect();
            assert_eq!(again, got);
        }
        assert_eq!(cuts, 6);
    }

    /// The negative control: a fold that leaves one record out
    /// (the last load of a column) comes out different, so the comparison above can fail.
    #[test]
    fn a_saved_state_missing_a_record_differs_from_the_clip_state() {
        let records = recording_for_saved_states();
        let ticks: Vec<usize> = records
            .iter()
            .enumerate()
            .filter(|(_, record)| record.stream == StreamId::Client(KIND_TICK))
            .map(|(index, _)| index)
            .collect();
        let cut = ticks[3];
        let skipped = records
            .iter()
            .position(|record| {
                decode_packet(&record.payload).is_ok_and(|packet| {
                matches!(packet, S2CPlay::ChunkData(chunk) if chunk.data.first() == Some(&2))
            })
            })
            .expect("the column's second load");
        let fold_up_to = |skip: Option<usize>| {
            let mut fold = Fold::for_saved_states();
            for (place, record) in records.iter().enumerate().take(cut + 1) {
                if Some(place) == skip {
                    continue;
                }
                fold.at(record.time);
                if record.stream == StreamId::Client(KIND_TICK) {
                    fold.tick(TickRecord::decode(&record.payload).expect("a tick"));
                } else {
                    fold.set_place(place as u64);
                    fold.record(&RecordRef {
                        time: record.time,
                        stream: record.stream,
                        payload: &record.payload,
                    });
                }
            }
            fold.saved_items()
        };
        assert_ne!(fold_up_to(Some(skipped)), fold_up_to(None));
    }
}
