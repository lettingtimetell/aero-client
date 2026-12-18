//! One connection's half of the 60 TPS handshake.
//!
//! - The server speaks first: its `REGISTER` after JoinGame lists `AERO|TPS`. Only then does the
//!   client send `REGISTER AERO|TPS` and HELLO with the player's setting (and a new HELLO when
//!   the setting changes). A server that never announces the channel gets nothing, so the
//!   client's packets stay vanilla's.
//! - A new JoinGame on the connection, a second announcement (a proxy moved the player to another
//!   server, which knows nothing of this mode), an `UNREGISTER` of the channel or a disconnect
//!   starts over: the mode drops to 20 Hz at the next boundary without an ACK.
//! - A respawn into another dimension pauses the mode. Every proxy switch on 1.8 sends one, and
//!   the server behind it may never have heard of the channel: from the next boundary the client
//!   runs at 20 Hz without an ACK and without SYNC, and an ENTER that came before the respawn is
//!   dropped. The server's FAST_ENTITIES(replace), which it sends after an ACTIVE member's
//!   respawn or world change, brings 60 Hz back in the same epoch, again without an ACK; an EXIT
//!   is acknowledged as usual. A respawn into the same dimension only empties the fast set.
//! - Nothing the server says on the channel counts before its announcement was answered.
//! - WELCOME tells the client the server supports the mode (shown on F3); an ENTER counts only
//!   after one with the 60 Hz flag.
//! - ENTER and EXIT wait for the next world-tick boundary. There the clock switches, and the
//!   ACK goes out before the first movement packet at the new rate. An ENTER while already at
//!   60 Hz, or an EXIT at 20 Hz, is only acknowledged.
//! - With the setting turned off at 60 Hz the server answers the new HELLO with an EXIT; without
//!   one in [`OPT_OUT_WORLD_TICKS`] the client drops the mode on its own, without an ACK.
//! - At 60 Hz every movement packet is counted; after every twentieth world tick's last
//!   sub-tick, SYNC reports the count.
//! - FAST_ENTITIES keeps the set of entities stepped every sub-tick.
//! - A position correction at 60 Hz is confirmed by the next sub-tick's movement packet, sent as
//!   a C06, instead of an immediate C06 (the teleport fold), so that every movement packet the
//!   server counts is a sub-tick packet.
//!
//! The link only ever runs on a live 1.8.9 connection that is not a replay.

use std::collections::BTreeSet;

use mc_physics::TickRate;
use mc_protocol::play::{c2s, C2SPlay};

use super::wire::{
    self, AckMode, ClientMessage, FastEntitiesOp, ServerMessage, FLAG_FAST60, SPEC_VERSION,
    SUB_TICKS,
};

/// World ticks between two SYNC messages.
pub const SYNC_WORLD_TICKS: u64 = 20;

/// The most entities the fast-entity set holds. A group is a handful of players; the limit only
/// keeps a hostile server from growing the set without end.
pub const MAX_FAST_ENTITIES: usize = 1024;

/// World ticks the client waits at 60 Hz, with the setting off, for the server's EXIT before it
/// drops the mode on its own: the server's own ACK timeout (5 seconds).
pub const OPT_OUT_WORLD_TICKS: u32 = 100;

/// What the F3 screen shows about the mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkStatus {
    /// The server has not said it supports the mode, or the setting is off.
    Off,
    /// WELCOME with the 60 Hz flag arrived; the client runs at 20 Hz.
    Capable,
    /// A respawn into another dimension paused the 60 Hz mode until the server confirms it; the
    /// client runs at 20 Hz.
    Paused,
    /// The client runs at 60 Hz.
    Fast60 {
        /// How many entities are stepped every sub-tick.
        fast_entities: usize,
    },
}

/// A switch the server asked for, waiting for the next world-tick boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pending {
    epoch: i32,
    to: TickRate,
}

/// What a world-tick boundary did.
#[derive(Clone, Debug, PartialEq)]
pub struct BoundarySwitch {
    /// The rate from this world tick on.
    pub rate: TickRate,
    /// Whether the rate changed, so counters convert. `false` for an ENTER at 60 Hz or an EXIT
    /// at 20 Hz, which are only acknowledged.
    pub changed: bool,
    /// The ACK to send now, before this tick's movement packet. `None` when the link changes
    /// the rate on its own (a start-over for a new server, a pause after a respawn into another
    /// dimension and its end, the drop after an unanswered opt-out), which no server asked for.
    pub ack: Option<C2SPlay>,
}

/// The handshake state of one connection.
#[derive(Clone, Debug)]
pub struct TpsLink {
    /// A live 1.8.9 connection that is not a replay: the only kind that takes part. Set at
    /// JoinGame.
    eligible: bool,
    /// The player's "60 TPS PvP mode" setting.
    enabled: bool,
    /// The server announced the channel since the last JoinGame, and REGISTER and HELLO went
    /// out.
    hello_sent: bool,
    /// The 60 Hz bit of the last WELCOME, once one arrived.
    server_fast60: Option<bool>,
    /// The rate the client runs at since the last boundary.
    mode: TickRate,
    /// The latest ENTER or EXIT, waiting for the next boundary.
    pending: Option<Pending>,
    /// The epoch of the last ACK(…, 1) while the server holds this connection to it: from that
    /// ACK to the ACK of an EXIT, a start-over, or the client's own drop after an opt-out the
    /// server never answered. The server counts this connection's movement packets meanwhile.
    active_epoch: Option<i32>,
    /// A respawn into another dimension since the server last confirmed the 60 Hz mode: the
    /// client runs at 20 Hz until the server's FAST_ENTITIES(replace) or EXIT.
    paused: bool,
    /// World ticks at 60 Hz since the setting went off ([`OPT_OUT_WORLD_TICKS`]).
    opted_out_ticks: u32,
    /// Movement packets sent since that ACK.
    moves: i64,
    /// World ticks completed at 60 Hz since that ACK.
    world_ticks: u64,
    /// The fast-entity set (network ids).
    fast_entities: BTreeSet<i32>,
    /// A correction arrived at 60 Hz: the next movement packet is a C06.
    fold_pending: bool,
    /// Malformed messages on the channel; only the first is logged.
    malformed: u32,
}

impl TpsLink {
    /// A link for a new connection, with the player's setting. It takes part from the first
    /// JoinGame that says it may ([`Self::on_join_game`]).
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        Self {
            eligible: false,
            enabled,
            hello_sent: false,
            server_fast60: None,
            mode: TickRate::Vanilla,
            pending: None,
            active_epoch: None,
            paused: false,
            opted_out_ticks: 0,
            moves: 0,
            world_ticks: 0,
            fast_entities: BTreeSet::new(),
            fold_pending: false,
            malformed: 0,
        }
    }

    /// Whether this connection takes part at all.
    #[must_use]
    pub fn is_eligible(&self) -> bool {
        self.eligible
    }

    /// The rate the client runs at since the last world-tick boundary.
    #[must_use]
    pub fn mode(&self) -> TickRate {
        self.mode
    }

    /// The F3 summary.
    #[must_use]
    pub fn status(&self) -> LinkStatus {
        if self.mode.is_fast() {
            return LinkStatus::Fast60 {
                fast_entities: self.fast_entities.len(),
            };
        }
        if self.paused {
            return LinkStatus::Paused;
        }
        if self.eligible && self.enabled && self.server_fast60 == Some(true) {
            LinkStatus::Capable
        } else {
            LinkStatus::Off
        }
    }

    /// Whether network entity `id` is stepped every sub-tick.
    #[must_use]
    pub fn is_fast_entity(&self, id: i32) -> bool {
        self.mode.is_fast() && self.fast_entities.contains(&id)
    }

    /// The fast-entity set: empty unless the client runs at 60 Hz.
    #[must_use]
    pub fn fast_entities(&self) -> &BTreeSet<i32> {
        static NONE: BTreeSet<i32> = BTreeSet::new();
        if self.mode.is_fast() {
            &self.fast_entities
        } else {
            &NONE
        }
    }

    /// Whether the client still runs at 60 Hz but drops to 20 Hz at the next boundary for a
    /// reason no server asked for: a new server (a JoinGame, a second announcement, an
    /// `UNREGISTER`, a disconnect) or a respawn into another dimension. Until then nobody moves
    /// between world ticks and a correction is confirmed at once, so a server that may count 20
    /// movement packets a second gets no sub-tick packet.
    ///
    /// A link that never takes part (a replay's) never drops: the replay sets the rate its
    /// recording ran at before every tick ([`Self::replay`]), and no server counts anything.
    #[must_use]
    pub fn dropping(&self) -> bool {
        self.eligible && self.mode.is_fast() && (self.active_epoch.is_none() || self.paused)
    }

    /// A JoinGame (after the client's brand went out). `eligible` is false for 1.7.10, replays
    /// and driven sessions, which never send or act on anything.
    ///
    /// A JoinGame after the first one on this connection comes from a proxy that moved the
    /// player to another server: the announcement is forgotten, and a 60 Hz mode drops at the
    /// next boundary without an ACK.
    pub fn on_join_game(&mut self, eligible: bool) {
        self.eligible = eligible;
        self.start_over();
    }

    /// Forget everything one server said: a switch on its way is dropped, the count and SYNC stop
    /// at once, and a 60 Hz mode drops at the next boundary without an ACK.
    fn start_over(&mut self) {
        self.pending = None;
        self.stop_counting();
        self.hello_sent = false;
        self.server_fast60 = None;
        self.fast_entities.clear();
        self.fold_pending = false;
    }

    /// The connection closed: nothing more goes out, and the mode drops at the next boundary.
    pub fn on_disconnect(&mut self) {
        self.start_over();
    }

    /// The server's `UNREGISTER` (S3F). When it lists `AERO|TPS` the server takes the channel
    /// back: the link starts over as at a new JoinGame.
    pub fn on_server_unregister(&mut self, payload: &[u8]) {
        if self.eligible && wire::lists_channel(payload) {
            self.start_over();
        }
    }

    /// A respawn into another dimension. Every proxy switch on 1.8 sends one, and the server
    /// behind it may never have heard of the channel: an ENTER that came before it is dropped,
    /// and a 60 Hz mode pauses from the next boundary until this server's FAST_ENTITIES(replace)
    /// says the player is still in its group. A waiting EXIT stays, to be acknowledged.
    pub fn on_world_change(&mut self) {
        if self.pending.is_some_and(|pending| pending.to.is_fast()) {
            self.pending = None;
        }
        if self.active_epoch.is_some() {
            self.paused = true;
        }
        self.fast_entities.clear();
    }

    /// The server's `REGISTER` (S3F). When it lists `AERO|TPS`, returns `REGISTER AERO|TPS` and
    /// HELLO, to send now; otherwise nothing.
    ///
    /// A second announcement on the same connection comes from another server behind a proxy,
    /// which knows nothing of this connection's mode: the link starts over as at a JoinGame and
    /// says HELLO again.
    pub fn on_server_register(&mut self, payload: &[u8]) -> Vec<C2SPlay> {
        if !self.eligible || !wire::lists_channel(payload) {
            return Vec::new();
        }
        if self.hello_sent {
            self.start_over();
        }
        self.hello_sent = true;
        vec![
            C2SPlay::PluginMessage(c2s::PluginMessage {
                channel: wire::REGISTER_CHANNEL.to_owned(),
                data: wire::register_payload(),
            }),
            self.hello(),
        ]
    }

    /// Whether the server announced the channel and HELLO went out.
    #[must_use]
    pub fn hello_sent(&self) -> bool {
        self.hello_sent
    }

    fn hello(&self) -> C2SPlay {
        message(ClientMessage::Hello {
            spec_version: SPEC_VERSION,
            flags: if self.enabled { FLAG_FAST60 } else { 0 },
        })
    }

    /// The setting changed. Returns the new HELLO when the server announced the channel.
    ///
    /// Turning it off drops an ENTER that has not been applied yet; at 60 Hz the server answers
    /// the new HELLO with an EXIT.
    pub fn set_enabled(&mut self, enabled: bool) -> Option<C2SPlay> {
        if self.enabled == enabled {
            return None;
        }
        self.enabled = enabled;
        if !enabled && self.pending.is_some_and(|pending| pending.to.is_fast()) {
            self.pending = None;
        }
        (self.eligible && self.hello_sent).then(|| self.hello())
    }

    /// Apply a message from the server. Nothing counts before the server announced the channel
    /// and HELLO went out: a server that never did gets no ACK.
    pub fn on_message(&mut self, message: ServerMessage) {
        if !self.eligible || !self.hello_sent {
            return;
        }
        match message {
            ServerMessage::Welcome { flags, .. } => {
                self.server_fast60 = Some(flags & FLAG_FAST60 != 0);
            }
            ServerMessage::Enter { epoch, sub_ticks } => {
                // Only after this client said HELLO with the setting on and the server answered
                // that it supports the mode.
                if sub_ticks == SUB_TICKS && self.enabled && self.server_fast60 == Some(true) {
                    self.pending = Some(Pending {
                        epoch,
                        to: TickRate::Fast60,
                    });
                }
            }
            ServerMessage::Exit { epoch } => {
                self.pending = Some(Pending {
                    epoch,
                    to: TickRate::Vanilla,
                });
            }
            ServerMessage::FastEntities { op, ids } => {
                // The set exists only while the server holds this connection at 60 Hz; it sends
                // it in full after every ACK(…, 1), so anything that arrives at 20 Hz is stale.
                if self.active_epoch.is_none() {
                    return;
                }
                match op {
                    FastEntitiesOp::Replace => {
                        // After a respawn into another dimension this is the server saying the
                        // player is still in its group: the pause ends at the next boundary
                        // (with the setting on; off, the server's EXIT is on its way).
                        if self.enabled {
                            self.paused = false;
                        }
                        self.fast_entities.clear();
                        self.add_fast_entities(ids);
                    }
                    FastEntitiesOp::Add if !self.paused => self.add_fast_entities(ids),
                    FastEntitiesOp::Remove if !self.paused => {
                        for id in ids {
                            self.fast_entities.remove(&id);
                        }
                    }
                    // A pause waits for the whole set.
                    FastEntitiesOp::Add | FastEntitiesOp::Remove => {}
                }
            }
        }
    }

    fn add_fast_entities(&mut self, ids: Vec<i32>) {
        for id in ids {
            if self.fast_entities.len() >= MAX_FAST_ENTITIES {
                break;
            }
            self.fast_entities.insert(id);
        }
    }

    /// Decode and apply an `AERO|TPS` payload. A malformed one is ignored; the first of a
    /// connection is logged.
    pub fn on_payload(&mut self, data: &[u8]) {
        match ServerMessage::decode(data) {
            Ok(Some(message)) => self.on_message(message),
            Ok(None) => {}
            Err(error) => {
                self.malformed = self.malformed.saturating_add(1);
                if self.malformed == 1 {
                    tracing::warn!(
                        %error,
                        "ignoring a malformed 60 TPS message (later ones are not logged)"
                    );
                }
            }
        }
    }

    /// A respawn or a world change: the server sends the set again.
    pub fn clear_fast_entities(&mut self) {
        self.fast_entities.clear();
    }

    /// A replay's tick: the rate and the fast entities its recording ran with, which the replay
    /// sets before each of its ticks (its link never takes part: nothing is sent, and no SYNC
    /// is counted). Returns whether the rate changed. A connection that takes part keeps its
    /// own.
    pub fn replay(&mut self, rate: TickRate, fast: &[i32]) -> bool {
        if self.eligible {
            return false;
        }
        let changed = self.mode != rate;
        self.mode = rate;
        if !self.fast_entities.iter().eq(fast.iter()) {
            self.fast_entities.clear();
            self.fast_entities.extend(fast.iter().copied());
        }
        changed
    }

    /// Run at every world-tick boundary, before that tick's input. Applies a waiting ENTER or
    /// EXIT (with its ACK), and the rate the link stands at: 60 Hz while the server holds the
    /// connection to an ACK(…, 1) and no respawn into another dimension paused it, else 20 Hz.
    /// A start-over, a pause, its end and the drop after an unanswered opt-out change the rate
    /// without an ACK, as no server asked for them.
    pub fn at_world_tick_boundary(&mut self) -> Option<BoundarySwitch> {
        let ack = self.pending.take().map(|pending| {
            let mode = if pending.to.is_fast() {
                // The server counts this connection's movement packets from this ACK on.
                self.active_epoch = Some(pending.epoch);
                self.paused = false;
                self.moves = 0;
                self.world_ticks = 0;
                AckMode::Fast60
            } else {
                self.stop_counting();
                AckMode::Vanilla
            };
            message(ClientMessage::Ack {
                epoch: pending.epoch,
                mode,
            })
        });
        self.watch_opt_out();
        let rate = if self.active_epoch.is_some() && !self.paused {
            TickRate::Fast60
        } else {
            TickRate::Vanilla
        };
        let changed = rate != self.mode;
        self.mode = rate;
        if !rate.is_fast() {
            // The set exists only at 60 Hz.
            self.fast_entities.clear();
        }
        (changed || ack.is_some()).then_some(BoundarySwitch { rate, changed, ack })
    }

    /// The server no longer holds this connection to an ACK(…, 1).
    fn stop_counting(&mut self) {
        self.active_epoch = None;
        self.paused = false;
        self.opted_out_ticks = 0;
        self.moves = 0;
        self.world_ticks = 0;
    }

    /// With the setting off the server answers the new HELLO with an EXIT. A server that never
    /// does still gets 20 Hz after [`OPT_OUT_WORLD_TICKS`]: the client stops on its own, without
    /// an ACK (a late EXIT is still acknowledged).
    fn watch_opt_out(&mut self) {
        if self.enabled || self.active_epoch.is_none() {
            self.opted_out_ticks = 0;
            return;
        }
        self.opted_out_ticks += 1;
        if self.opted_out_ticks > OPT_OUT_WORLD_TICKS {
            self.stop_counting();
        }
    }

    /// Count a movement packet (C03 to C06) that went out. The server counts every one from its
    /// ACK(…, 1) on, a pause's too.
    pub fn note_movement_packet(&mut self) {
        if self.active_epoch.is_some() {
            self.moves += 1;
        }
    }

    /// Run at the end of every sub-tick. Returns the SYNC due after the last sub-tick of every
    /// twentieth world tick at 60 Hz. Nothing goes out while the mode drops or pauses.
    pub fn end_sub_tick(&mut self, index: u32, of: u32) -> Option<C2SPlay> {
        if !self.mode.is_fast() || self.paused || index + 1 != of {
            return None;
        }
        let epoch = self.active_epoch?;
        self.world_ticks += 1;
        self.world_ticks.is_multiple_of(SYNC_WORLD_TICKS).then(|| {
            message(ClientMessage::Sync {
                epoch,
                moves: self.moves,
            })
        })
    }

    /// A position correction (S08) arrived. Returns whether the immediate C06 reply is folded
    /// into the next movement packet (at 60 Hz) instead of being sent now. While the mode drops
    /// ([`Self::dropping`]) the C06 goes out at once, as vanilla's does, with any fold before it.
    pub fn fold_position_correction(&mut self) -> bool {
        if self.dropping() {
            self.fold_pending = false;
        } else if self.mode.is_fast() {
            self.fold_pending = true;
        }
        self.fold_pending
    }

    /// Whether the next movement packet must be a C06 (and clear the request).
    pub fn take_fold(&mut self) -> bool {
        std::mem::take(&mut self.fold_pending)
    }

    /// Whether a fold is still waiting for a movement packet.
    #[must_use]
    pub fn fold_pending(&self) -> bool {
        self.fold_pending
    }
}

fn message(message: ClientMessage) -> C2SPlay {
    C2SPlay::PluginMessage(c2s::PluginMessage {
        channel: wire::CHANNEL.to_owned(),
        data: message.encode(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(packet: &C2SPlay) -> (&str, ClientMessage) {
        let C2SPlay::PluginMessage(message) = packet else {
            panic!("not a plugin message: {packet:?}");
        };
        let decoded = ClientMessage::decode(&message.data)
            .expect("decodes")
            .expect("known kind");
        (message.channel.as_str(), decoded)
    }

    /// A joined connection whose server announced the channel and answered HELLO with WELCOME.
    fn live() -> TpsLink {
        live_with_server_version(SPEC_VERSION)
    }

    /// [`live`] with a server that speaks `version` in its WELCOME.
    fn live_with_server_version(version: i32) -> TpsLink {
        let mut link = TpsLink::new(true);
        link.on_join_game(true);
        assert_eq!(link.on_server_register(b"AERO|TPS\0").len(), 2);
        link.on_message(ServerMessage::Welcome {
            spec_version: version,
            flags: FLAG_FAST60,
        });
        link
    }

    /// At 60 Hz since ACK(`epoch`, 1).
    fn fast(epoch: i32) -> TpsLink {
        let mut link = live();
        enter(&mut link, epoch);
        assert!(link.at_world_tick_boundary().unwrap().changed);
        link
    }

    fn replace(link: &mut TpsLink, ids: Vec<i32>) {
        link.on_message(ServerMessage::FastEntities {
            op: FastEntitiesOp::Replace,
            ids,
        });
    }

    fn enter(link: &mut TpsLink, epoch: i32) {
        link.on_message(ServerMessage::Enter {
            epoch,
            sub_ticks: SUB_TICKS,
        });
    }

    #[test]
    fn nothing_goes_out_until_the_server_announces_the_channel() {
        let mut link = TpsLink::new(true);
        link.on_join_game(true);
        assert!(link.on_server_register(b"TEST|ONE\0TEST|TWO\0").is_empty());
        assert!(!link.hello_sent());
        assert_eq!(link.set_enabled(false), None, "no HELLO to a silent server");
        assert_eq!(link.set_enabled(true), None);
        // An ENTER without a HELLO is ignored.
        enter(&mut link, 1);
        assert_eq!(link.at_world_tick_boundary(), None);
        assert_eq!(link.status(), LinkStatus::Off);
    }

    #[test]
    fn the_announcement_registers_the_channel_then_says_hello_with_the_setting() {
        let mut link = TpsLink::new(true);
        link.on_join_game(true);
        let sent = link.on_server_register(b"TEST|ONE\0AERO|TPS\0");
        assert_eq!(sent.len(), 2);
        let C2SPlay::PluginMessage(register) = &sent[0] else {
            panic!("{:?}", sent[0]);
        };
        assert_eq!(register.channel, "REGISTER");
        assert_eq!(register.data, b"AERO|TPS");
        assert_eq!(
            payload(&sent[1]),
            (
                "AERO|TPS",
                ClientMessage::Hello {
                    spec_version: SPEC_VERSION,
                    flags: 1
                }
            )
        );
        // With the setting off it still answers the announcement: HELLO(2, 0).
        let mut off = TpsLink::new(false);
        off.on_join_game(true);
        let sent = off.on_server_register(b"AERO|TPS");
        assert_eq!(
            payload(&sent[1]).1,
            ClientMessage::Hello {
                spec_version: SPEC_VERSION,
                flags: 0
            }
        );
    }

    /// This client speaks version 2 of the contract: a version-2 server takes only clients of
    /// version 2 or later into a group, which leaves version-1 clients at 20 Hz.
    #[test]
    fn hello_says_version_two() {
        assert_eq!(SPEC_VERSION, 2);
        for (enabled, bytes) in [(true, [0x01, 0x02, 0x01]), (false, [0x01, 0x02, 0x00])] {
            let mut link = TpsLink::new(enabled);
            link.on_join_game(true);
            let sent = link.on_server_register(b"AERO|TPS");
            let C2SPlay::PluginMessage(hello) = &sent[1] else {
                panic!("{:?}", sent[1]);
            };
            assert_eq!(hello.channel, "AERO|TPS");
            assert_eq!(hello.data, bytes, "setting {enabled}");
            let changed = link.set_enabled(!enabled).expect("a new HELLO");
            let C2SPlay::PluginMessage(changed) = &changed else {
                panic!("{changed:?}");
            };
            assert_eq!(changed.data[..2], [0x01, 0x02], "setting {}", !enabled);
        }
    }

    /// The client never checks the server's version: a server of version 1, 2 or a later one
    /// gets the same answer to its WELCOME and ENTER.
    #[test]
    fn any_server_version_lets_enter_through() {
        for version in [1, 2, 3, 300] {
            let mut link = live_with_server_version(version);
            assert_eq!(link.status(), LinkStatus::Capable, "version {version}");
            enter(&mut link, 1);
            let switch = link.at_world_tick_boundary().expect("a switch");
            assert_eq!(switch.rate, TickRate::Fast60, "version {version}");
            assert!(switch.changed, "version {version}");
            assert_eq!(
                payload(switch.ack.as_ref().expect("an ACK")).1,
                ClientMessage::Ack {
                    epoch: 1,
                    mode: AckMode::Fast60
                },
                "version {version}"
            );
            assert_eq!(
                link.status(),
                LinkStatus::Fast60 { fast_entities: 0 },
                "version {version}"
            );
            link.on_message(ServerMessage::Exit { epoch: 2 });
            let switch = link.at_world_tick_boundary().expect("a switch back");
            assert_eq!(switch.rate, TickRate::Vanilla, "version {version}");
            assert_eq!(
                payload(switch.ack.as_ref().expect("an ACK")).1,
                ClientMessage::Ack {
                    epoch: 2,
                    mode: AckMode::Vanilla
                },
                "version {version}"
            );
        }
    }

    #[test]
    fn an_ineligible_connection_sends_and_applies_nothing() {
        let mut link = TpsLink::new(true);
        link.on_join_game(false);
        assert!(link.on_server_register(b"AERO|TPS").is_empty());
        enter(&mut link, 1);
        assert_eq!(link.at_world_tick_boundary(), None);
        assert_eq!(link.mode(), TickRate::Vanilla);
        assert_eq!(link.set_enabled(false), None);
        assert_eq!(link.status(), LinkStatus::Off);
    }

    #[test]
    fn changing_the_setting_sends_a_new_hello() {
        let mut link = TpsLink::new(true);
        link.on_join_game(true);
        // Nothing before the announcement: its HELLO carries the value of that moment.
        assert_eq!(link.set_enabled(false), None);
        link.on_server_register(b"AERO|TPS");
        let hello = link.set_enabled(true).expect("a new HELLO");
        assert_eq!(
            payload(&hello).1,
            ClientMessage::Hello {
                spec_version: SPEC_VERSION,
                flags: 1
            }
        );
        assert_eq!(link.set_enabled(true), None, "no change, nothing sent");
    }

    #[test]
    fn enter_waits_for_the_boundary_and_acks_once() {
        let mut link = live();
        link.on_message(ServerMessage::Welcome {
            spec_version: SPEC_VERSION,
            flags: FLAG_FAST60,
        });
        assert_eq!(link.status(), LinkStatus::Capable);
        enter(&mut link, 7);
        // Nothing changes before the boundary.
        assert_eq!(link.mode(), TickRate::Vanilla);
        let switch = link.at_world_tick_boundary().expect("a switch");
        assert_eq!(switch.rate, TickRate::Fast60);
        assert!(switch.changed);
        assert_eq!(
            payload(switch.ack.as_ref().unwrap()).1,
            ClientMessage::Ack {
                epoch: 7,
                mode: AckMode::Fast60
            }
        );
        assert_eq!(link.mode(), TickRate::Fast60);
        assert_eq!(link.at_world_tick_boundary(), None, "applied once");
        assert_eq!(link.status(), LinkStatus::Fast60 { fast_entities: 0 });
    }

    #[test]
    fn exit_switches_back_and_clears_the_fast_set() {
        let mut link = live();
        enter(&mut link, 1);
        link.at_world_tick_boundary();
        link.on_message(ServerMessage::FastEntities {
            op: FastEntitiesOp::Replace,
            ids: vec![42, 300],
        });
        assert!(link.is_fast_entity(42));
        link.on_message(ServerMessage::Exit { epoch: 2 });
        assert!(link.is_fast_entity(42), "still 60 Hz until the boundary");
        let switch = link.at_world_tick_boundary().unwrap();
        assert_eq!(switch.rate, TickRate::Vanilla);
        assert!(switch.changed);
        assert_eq!(
            payload(switch.ack.as_ref().unwrap()).1,
            ClientMessage::Ack {
                epoch: 2,
                mode: AckMode::Vanilla
            }
        );
        assert!(link.fast_entities().is_empty());
        assert!(!link.is_fast_entity(42));
    }

    #[test]
    fn a_repeated_enter_or_a_stray_exit_is_only_acknowledged() {
        let mut link = live();
        link.on_message(ServerMessage::Exit { epoch: 1 });
        let switch = link.at_world_tick_boundary().unwrap();
        assert!(!switch.changed);
        assert_eq!(switch.rate, TickRate::Vanilla);
        assert!(switch.ack.is_some());
        enter(&mut link, 2);
        assert!(link.at_world_tick_boundary().unwrap().changed);
        enter(&mut link, 3);
        let again = link.at_world_tick_boundary().unwrap();
        assert!(!again.changed);
        assert_eq!(again.rate, TickRate::Fast60);
        assert_eq!(
            payload(again.ack.as_ref().unwrap()).1,
            ClientMessage::Ack {
                epoch: 3,
                mode: AckMode::Fast60
            }
        );
    }

    #[test]
    fn the_latest_request_wins_before_the_boundary() {
        let mut link = live();
        enter(&mut link, 1);
        link.on_message(ServerMessage::Exit { epoch: 2 });
        let switch = link.at_world_tick_boundary().unwrap();
        assert!(!switch.changed);
        assert_eq!(
            payload(switch.ack.as_ref().unwrap()).1,
            ClientMessage::Ack {
                epoch: 2,
                mode: AckMode::Vanilla
            }
        );
    }

    #[test]
    fn enter_with_another_sub_tick_count_or_while_opted_out_is_ignored() {
        let mut link = live();
        link.on_message(ServerMessage::Enter {
            epoch: 1,
            sub_ticks: 2,
        });
        assert_eq!(link.at_world_tick_boundary(), None);
        link.set_enabled(false);
        enter(&mut link, 2);
        assert_eq!(link.at_world_tick_boundary(), None);
        // Turning the setting off drops an ENTER that has not been applied.
        link.set_enabled(true);
        enter(&mut link, 3);
        link.set_enabled(false);
        assert_eq!(link.at_world_tick_boundary(), None);
    }

    #[test]
    fn fast_entities_follow_replace_add_and_remove_only_at_60_hz() {
        let mut link = live();
        link.on_message(ServerMessage::FastEntities {
            op: FastEntitiesOp::Replace,
            ids: vec![1],
        });
        assert!(link.fast_entities().is_empty(), "stale at 20 Hz");
        enter(&mut link, 1);
        link.at_world_tick_boundary();
        link.on_message(ServerMessage::FastEntities {
            op: FastEntitiesOp::Replace,
            ids: vec![42, 300],
        });
        link.on_message(ServerMessage::FastEntities {
            op: FastEntitiesOp::Add,
            ids: vec![7],
        });
        link.on_message(ServerMessage::FastEntities {
            op: FastEntitiesOp::Remove,
            ids: vec![42],
        });
        assert_eq!(
            link.fast_entities().iter().copied().collect::<Vec<_>>(),
            vec![7, 300]
        );
        assert_eq!(link.status(), LinkStatus::Fast60 { fast_entities: 2 });
        link.clear_fast_entities();
        assert!(link.fast_entities().is_empty());
    }

    /// SYNC goes out after the last sub-tick of every twentieth world tick, with the movement
    /// packets counted since the ACK: a multiple of 3 when every sub-tick sent one.
    #[test]
    fn sync_reports_the_count_every_twenty_world_ticks() {
        let mut link = live();
        enter(&mut link, 5);
        link.at_world_tick_boundary();
        let mut syncs = Vec::new();
        for world_tick in 1..=40_u32 {
            for s in 0..3 {
                link.note_movement_packet();
                if let Some(sync) = link.end_sub_tick(s, 3) {
                    syncs.push((world_tick, s, payload(&sync).1));
                }
            }
        }
        assert_eq!(
            syncs,
            vec![
                (
                    20,
                    2,
                    ClientMessage::Sync {
                        epoch: 5,
                        moves: 60
                    }
                ),
                (
                    40,
                    2,
                    ClientMessage::Sync {
                        epoch: 5,
                        moves: 120
                    }
                ),
            ]
        );
        // A new ENTER restarts the count, as the server does at its ACK.
        enter(&mut link, 9);
        link.at_world_tick_boundary();
        link.note_movement_packet();
        let mut sync = None;
        for _ in 0..20 {
            for s in 0..3 {
                sync = link.end_sub_tick(s, 3).or(sync);
            }
        }
        assert_eq!(
            payload(sync.as_ref().unwrap()).1,
            ClientMessage::Sync { epoch: 9, moves: 1 }
        );
    }

    #[test]
    fn nothing_is_counted_or_synced_at_20_hz() {
        let mut link = live();
        for _ in 0..100 {
            link.note_movement_packet();
            assert_eq!(link.end_sub_tick(0, 1), None);
        }
    }

    #[test]
    fn the_teleport_fold_applies_only_at_60_hz() {
        let mut link = live();
        assert!(!link.fold_position_correction(), "20 Hz confirms at once");
        assert!(!link.take_fold());
        enter(&mut link, 1);
        link.at_world_tick_boundary();
        assert!(link.fold_position_correction());
        assert!(link.fold_pending());
        assert!(link.take_fold());
        assert!(!link.take_fold(), "one C06 per fold");
    }

    #[test]
    fn a_new_join_drops_the_mode_at_the_next_boundary_without_an_ack() {
        let mut link = live();
        enter(&mut link, 1);
        link.at_world_tick_boundary();
        link.on_message(ServerMessage::FastEntities {
            op: FastEntitiesOp::Replace,
            ids: vec![3],
        });
        link.fold_position_correction();
        link.on_join_game(true);
        assert!(link.fast_entities().is_empty());
        assert!(!link.fold_pending());
        // The announcement is forgotten: no HELLO until the new server's REGISTER.
        assert!(!link.hello_sent());
        assert_eq!(link.set_enabled(false), None);
        let switch = link.at_world_tick_boundary().unwrap();
        assert_eq!(
            switch,
            BoundarySwitch {
                rate: TickRate::Vanilla,
                changed: true,
                ack: None
            }
        );
        assert_eq!(link.at_world_tick_boundary(), None);
        assert_eq!(link.on_server_register(b"AERO|TPS").len(), 2);
    }

    #[test]
    fn a_second_announcement_starts_over_and_says_hello_again() {
        let mut link = live();
        link.on_message(ServerMessage::Welcome {
            spec_version: SPEC_VERSION,
            flags: FLAG_FAST60,
        });
        enter(&mut link, 4);
        link.at_world_tick_boundary();
        assert_eq!(link.mode(), TickRate::Fast60);
        let sent = link.on_server_register(b"AERO|TPS\0");
        assert_eq!(sent.len(), 2, "REGISTER and HELLO to the new server");
        assert_eq!(link.status(), LinkStatus::Fast60 { fast_entities: 0 });
        let switch = link.at_world_tick_boundary().unwrap();
        assert_eq!(switch.ack, None, "the new server never asked for this mode");
        assert_eq!(switch.rate, TickRate::Vanilla);
        assert_eq!(link.status(), LinkStatus::Off, "until its WELCOME");
    }

    /// The server's rule after an ENTER that timed out or a removal: EXIT(e+1) follows ENTER(e),
    /// and the client acknowledges both in order whatever it had applied.
    #[test]
    fn an_exit_right_after_an_enter_is_handled_either_way() {
        // Already switched (ACK(1, 1) sent): back at the next boundary with ACK(2, 0).
        let mut link = live();
        enter(&mut link, 1);
        assert!(link.at_world_tick_boundary().unwrap().changed);
        link.on_message(ServerMessage::Exit { epoch: 2 });
        let back = link.at_world_tick_boundary().unwrap();
        assert!(back.changed);
        assert_eq!(
            payload(back.ack.as_ref().unwrap()).1,
            ClientMessage::Ack {
                epoch: 2,
                mode: AckMode::Vanilla
            }
        );
        // Not switched yet: only ACK(2, 0), nothing converted.
        let mut link = live();
        enter(&mut link, 1);
        link.on_message(ServerMessage::Exit { epoch: 2 });
        let only = link.at_world_tick_boundary().unwrap();
        assert!(!only.changed);
        assert_eq!(only.rate, TickRate::Vanilla);
        assert_eq!(
            payload(only.ack.as_ref().unwrap()).1,
            ClientMessage::Ack {
                epoch: 2,
                mode: AckMode::Vanilla
            }
        );
    }

    /// The pause switches exactly as an EXIT does (the same rate, counters converted), only
    /// without the ACK; it sends nothing, counts on, and ends with the server's REPLACE.
    #[test]
    fn a_world_change_pauses_like_an_exit_without_its_ack() {
        let mut exited = fast(1);
        exited.on_message(ServerMessage::Exit { epoch: 2 });
        let exit = exited.at_world_tick_boundary().unwrap();

        let mut link = fast(1);
        replace(&mut link, vec![42]);
        link.on_world_change();
        assert!(link.fast_entities().is_empty());
        assert!(link.dropping());
        assert_eq!(link.status(), LinkStatus::Fast60 { fast_entities: 0 });
        let pause = link.at_world_tick_boundary().unwrap();
        assert_eq!(
            pause,
            BoundarySwitch {
                ack: None,
                ..exit.clone()
            }
        );
        assert!(exit.ack.is_some());
        assert_eq!(link.mode(), TickRate::Vanilla);
        assert_eq!(link.status(), LinkStatus::Paused);
        assert!(!link.dropping());
        // 20 Hz, silent: no SYNC, no fold; the packets still count (the server counts them).
        for _ in 0..40 {
            link.note_movement_packet();
            assert_eq!(link.end_sub_tick(0, 1), None);
            assert_eq!(link.at_world_tick_boundary(), None);
        }
        assert!(!link.fold_position_correction());
        // ADD and REMOVE wait for the whole set; the REPLACE resumes at the next boundary.
        link.on_message(ServerMessage::FastEntities {
            op: FastEntitiesOp::Add,
            ids: vec![7],
        });
        replace(&mut link, vec![9]);
        assert!(link.fast_entities().is_empty(), "still 20 Hz");
        let resume = link.at_world_tick_boundary().unwrap();
        assert_eq!(
            resume,
            BoundarySwitch {
                rate: TickRate::Fast60,
                changed: true,
                ack: None
            }
        );
        assert_eq!(
            link.fast_entities().iter().copied().collect::<Vec<_>>(),
            vec![9]
        );
        // The same epoch, and the count went on through the pause.
        let mut sync = None;
        for _ in 0..20 {
            for s in 0..3 {
                sync = link.end_sub_tick(s, 3).or(sync);
            }
        }
        assert_eq!(
            payload(sync.as_ref().unwrap()).1,
            ClientMessage::Sync {
                epoch: 1,
                moves: 40
            }
        );
    }

    #[test]
    fn a_world_change_confirmed_before_the_boundary_changes_nothing() {
        let mut link = fast(1);
        link.on_world_change();
        replace(&mut link, vec![5]);
        assert_eq!(link.at_world_tick_boundary(), None);
        assert_eq!(link.mode(), TickRate::Fast60);
        assert!(link.is_fast_entity(5));
        // A respawn into the same dimension only empties the set.
        link.clear_fast_entities();
        assert_eq!(link.at_world_tick_boundary(), None);
        assert_eq!(link.mode(), TickRate::Fast60);
    }

    /// An ENTER from before the world change is dropped; an EXIT is kept and acknowledged; both
    /// end at 20 Hz.
    #[test]
    fn a_world_change_drops_an_enter_and_keeps_an_exit() {
        let mut link = live();
        enter(&mut link, 1);
        link.on_world_change();
        assert_eq!(link.at_world_tick_boundary(), None);
        assert_eq!(link.mode(), TickRate::Vanilla);
        assert_eq!(link.status(), LinkStatus::Capable);

        let mut link = fast(1);
        link.on_message(ServerMessage::Exit { epoch: 2 });
        link.on_world_change();
        let switch = link.at_world_tick_boundary().unwrap();
        assert_eq!(switch.rate, TickRate::Vanilla);
        assert!(switch.changed);
        assert_eq!(
            payload(switch.ack.as_ref().unwrap()).1,
            ClientMessage::Ack {
                epoch: 2,
                mode: AckMode::Vanilla
            }
        );
        assert_eq!(link.status(), LinkStatus::Capable);
        // A pause that an EXIT ends: only the ACK, nothing converts twice.
        let mut link = fast(1);
        link.on_world_change();
        link.at_world_tick_boundary();
        link.on_message(ServerMessage::Exit { epoch: 2 });
        let switch = link.at_world_tick_boundary().unwrap();
        assert!(!switch.changed);
        assert!(switch.ack.is_some());
        replace(&mut link, vec![1]);
        assert_eq!(link.at_world_tick_boundary(), None);
        assert_eq!(link.mode(), TickRate::Vanilla);
    }

    /// FAST_ENTITIES(replace) never starts 60 Hz: not before the handshake, not when capable, not
    /// after an EXIT, a start-over or a dropped ENTER, and not with the setting off.
    #[test]
    fn a_replace_resumes_only_a_pause() {
        let mut cases = Vec::new();
        let mut link = TpsLink::new(true);
        link.on_join_game(true);
        cases.push(("not announced", link));
        cases.push(("capable", live()));
        let mut link = fast(1);
        link.on_message(ServerMessage::Exit { epoch: 2 });
        link.at_world_tick_boundary();
        cases.push(("after an EXIT", link));
        let mut link = live();
        enter(&mut link, 1);
        link.on_world_change();
        link.at_world_tick_boundary();
        cases.push(("after a dropped ENTER", link));
        for (name, start_over) in [
            ("JoinGame", 0),
            ("second announcement", 1),
            ("UNREGISTER", 2),
            ("disconnect", 3),
        ] {
            let mut link = fast(1);
            link.on_world_change();
            link.at_world_tick_boundary();
            match start_over {
                0 => link.on_join_game(true),
                1 => {
                    link.on_server_register(b"AERO|TPS");
                }
                2 => link.on_server_unregister(b"AERO|TPS"),
                _ => link.on_disconnect(),
            }
            cases.push((name, link));
        }
        let mut link = fast(1);
        link.on_world_change();
        link.at_world_tick_boundary();
        link.set_enabled(false);
        cases.push(("paused with the setting off", link));
        for (name, mut link) in cases {
            replace(&mut link, vec![3]);
            link.at_world_tick_boundary();
            assert_eq!(link.mode(), TickRate::Vanilla, "{name}");
            assert!(!link.is_fast_entity(3), "{name}");
        }
    }

    #[test]
    fn enter_needs_the_servers_welcome() {
        let mut link = TpsLink::new(true);
        link.on_join_game(true);
        link.on_server_register(b"AERO|TPS");
        enter(&mut link, 1);
        assert_eq!(link.at_world_tick_boundary(), None);
        link.on_message(ServerMessage::Welcome {
            spec_version: SPEC_VERSION,
            flags: 0,
        });
        enter(&mut link, 3);
        assert_eq!(link.at_world_tick_boundary(), None);
        link.on_message(ServerMessage::Welcome {
            spec_version: SPEC_VERSION,
            flags: FLAG_FAST60,
        });
        enter(&mut link, 5);
        assert!(link.at_world_tick_boundary().unwrap().changed);
    }

    #[test]
    fn nothing_from_the_server_counts_before_its_announcement() {
        let mut link = TpsLink::new(true);
        link.on_join_game(true);
        link.on_message(ServerMessage::Welcome {
            spec_version: SPEC_VERSION,
            flags: FLAG_FAST60,
        });
        link.on_message(ServerMessage::Exit { epoch: 2 });
        assert_eq!(link.at_world_tick_boundary(), None, "no ACK");
        assert_eq!(link.status(), LinkStatus::Off);
    }

    /// A start-over (here a JoinGame) between sub-ticks stops the count and SYNC at once, the
    /// remaining sub-ticks drop (no fold), and the boundary goes to 20 Hz without an ACK.
    #[test]
    fn a_start_over_between_sub_ticks_stops_everything_at_once() {
        let mut link = fast(1);
        for _ in 0..19 {
            for s in 0..3 {
                link.note_movement_packet();
                assert_eq!(link.end_sub_tick(s, 3), None);
            }
        }
        link.on_join_game(true);
        assert!(link.dropping());
        assert!(!link.fold_position_correction());
        link.note_movement_packet();
        assert_eq!(link.end_sub_tick(2, 3), None, "no SYNC to the new server");
        assert_eq!(
            link.at_world_tick_boundary(),
            Some(BoundarySwitch {
                rate: TickRate::Vanilla,
                changed: true,
                ack: None
            })
        );
        assert!(!link.dropping());
    }

    /// The setting off at 60 Hz: the new HELLO goes out, and without the server's EXIT the mode
    /// still drops after [`OPT_OUT_WORLD_TICKS`] world ticks, without an ACK.
    #[test]
    fn an_unanswered_opt_out_drops_the_mode_on_its_own() {
        let mut link = fast(1);
        assert!(link.set_enabled(false).is_some());
        for _ in 0..OPT_OUT_WORLD_TICKS {
            assert_eq!(link.at_world_tick_boundary(), None);
        }
        assert_eq!(link.mode(), TickRate::Fast60);
        assert_eq!(
            link.at_world_tick_boundary(),
            Some(BoundarySwitch {
                rate: TickRate::Vanilla,
                changed: true,
                ack: None
            })
        );
        // A late EXIT is acknowledged; turning the setting on again starts nothing by itself.
        link.on_message(ServerMessage::Exit { epoch: 2 });
        assert!(link.at_world_tick_boundary().unwrap().ack.is_some());
        assert!(link.set_enabled(true).is_some());
        assert_eq!(link.at_world_tick_boundary(), None);
        assert_eq!(link.mode(), TickRate::Vanilla);
    }

    #[test]
    fn the_fast_set_is_bounded_and_garbage_is_logged_once() {
        let mut link = fast(1);
        replace(&mut link, (0..5000).collect());
        assert_eq!(link.fast_entities().len(), MAX_FAST_ENTITIES);
        link.on_message(ServerMessage::FastEntities {
            op: FastEntitiesOp::Add,
            ids: vec![-1, -2],
        });
        assert_eq!(link.fast_entities().len(), MAX_FAST_ENTITIES);
        for _ in 0..1000 {
            link.on_payload(&[0x84, 0x00, 0x05]);
        }
        assert_eq!(link.malformed, 1000);
        assert_eq!(link.mode(), TickRate::Fast60);
    }

    /// Only an `UNREGISTER` that lists the channel starts over.
    #[test]
    fn an_unregister_of_another_channel_changes_nothing() {
        let mut link = fast(1);
        link.on_server_unregister(b"TEST|ONE\0TEST|TWO");
        assert_eq!(link.at_world_tick_boundary(), None);
        assert!(link.hello_sent());
        link.on_server_unregister(b"TEST|ONE\0AERO|TPS");
        assert!(!link.hello_sent());
        assert!(link.at_world_tick_boundary().unwrap().changed);
        assert_eq!(link.mode(), TickRate::Vanilla);
    }
}
