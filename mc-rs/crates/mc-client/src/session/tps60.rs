//! The session's side of the 60 TPS PvP mode (`crate::tps`): which connections take part, the
//! player's setting, the switch at a world-tick boundary, the teleport fold and the end of each
//! sub-tick (the fold's fallback and SYNC).
//!
//! At the vanilla rate nothing here sends anything or changes a value: the link stays at
//! [`TickRate::Vanilla`], [`Session::tps_world_tick_boundary`] finds nothing to apply, and the
//! fold never starts.

use mc_physics::prediction::Outbound;
use mc_physics::TickRate;
use mc_protocol::play::{c2s, C2SPlay};
use mc_version::GameVersion;

use super::Session;
use crate::outbound;
use crate::tps::{BoundarySwitch, SubTick, TpsLink};

impl Session {
    /// Only a live 1.8.9 connection that is not a replay takes part.
    pub(super) fn tps_eligible(&self) -> bool {
        self.version == GameVersion::V1_8_9 && self.replay_source().is_none() && !self.is_driven()
    }

    /// The connection's half of the handshake (status, mode, fast entities).
    #[must_use]
    pub(crate) fn tps(&self) -> &TpsLink {
        &self.tps
    }

    /// The player's "60 TPS PvP mode" setting. A change sends a new HELLO once the server has
    /// announced the channel.
    pub(crate) fn set_tps_enabled(&mut self, enabled: bool) {
        if let Some(hello) = self.tps.set_enabled(enabled) {
            self.send(hello);
        }
    }

    /// Where a world tick starts, before its input: apply the switch the server asked for. The
    /// predictor changes rate and the local arm swing converts its count, then the ACK goes out,
    /// ahead of the first movement packet at the new rate. Returns the switch for the client's
    /// own state (the clock, the controller, the first-person hand).
    pub(crate) fn tps_world_tick_boundary(&mut self) -> Option<BoundarySwitch> {
        let switch = self.tps.at_world_tick_boundary()?;
        if switch.changed {
            if let Some(predictor) = self.predictor.as_mut() {
                if predictor.tick_rate() != switch.rate {
                    predictor.set_tick_rate(switch.rate);
                }
            }
            self.convert_local_swing(switch.rate);
        }
        if let Some(ack) = switch.ack.clone() {
            self.send(ack);
        }
        Some(switch)
    }

    /// A replay's tick (`Client::tps_replay_begin_sub_tick`): the rate and the fast entities its
    /// recording ran with. Where the rate changes, the predictor and the local arm swing convert
    /// as at a live boundary; no handshake message goes anywhere.
    pub(crate) fn tps_replay_sub_tick(&mut self, rate: TickRate, fast: &[i32]) {
        if !self.tps.replay(rate, fast) {
            return;
        }
        if let Some(predictor) = self.predictor.as_mut() {
            if predictor.tick_rate() != rate {
                predictor.set_tick_rate(rate);
            }
        }
        self.convert_local_swing(rate);
    }

    /// The arm swing counts sub-ticks at 60 Hz: three times the count entering, a third
    /// (rounded up) leaving. Its start marker (-1) stays.
    fn convert_local_swing(&mut self, to: TickRate) {
        let from = if to.is_fast() {
            TickRate::Vanilla
        } else {
            TickRate::Fast60
        };
        self.local_swing_progress_int =
            crate::tps::convert_count(self.local_swing_progress_int, from, to);
        self.local_swing_animation_end =
            crate::tps::convert_count(self.local_swing_animation_end, from, to);
    }

    /// The start of each of the client's ticks: which sub-tick this is. A predictor made since
    /// the last one (a JoinGame or a respawn) takes the connection's rate before it moves.
    pub(crate) fn begin_tps_sub_tick(&mut self, sub_tick: SubTick) {
        self.tps_sub_tick = sub_tick;
        let rate = self.tps.mode();
        if let Some(predictor) = self.predictor.as_mut() {
            if predictor.tick_rate() != rate {
                predictor.set_tick_rate(rate);
            }
        }
    }

    /// Whether this tick starts a world tick: always at the vanilla rate.
    #[must_use]
    pub(crate) fn tps_world_tick(&self) -> bool {
        self.tps_sub_tick.is_world_tick()
    }

    /// The teleport fold: after a position correction at 60 Hz, this sub-tick's movement packet
    /// is the confirmation, so it carries the position and the look (a C06) whatever the
    /// thresholds chose. Its ground flag is the real one: it is an ordinary sub-tick packet.
    pub(super) fn fold_teleport_confirmation(&mut self, movement: Outbound) -> Outbound {
        if !self.tps.take_fold() {
            return movement;
        }
        let Some(state) = self.predictor.as_ref().map(|predictor| predictor.state) else {
            return movement;
        };
        match movement {
            Outbound::PositionLook { .. } => movement,
            Outbound::Ground { on_ground }
            | Outbound::Position { on_ground, .. }
            | Outbound::Look { on_ground, .. } => Outbound::PositionLook {
                pos: state.pos,
                yaw: state.yaw,
                pitch: state.pitch,
                on_ground,
            },
        }
    }

    /// A sub-tick between world ticks while riding. The vehicle and its C0C wait for the world
    /// tick, but the look (C05) still goes out, as a vanilla rider sends one every tick: the
    /// server places the player's tick by counting movement packets, three per world tick. A
    /// pending teleport confirmation goes out in its place (vanilla's C06).
    pub(super) fn riding_sub_tick_packet(&mut self) -> Option<C2SPlay> {
        let state = self.predictor.as_ref()?.state;
        let packet = if self.tps.take_fold() {
            outbound::confirm_position(state.pos, state.yaw, state.pitch)
        } else {
            C2SPlay::PlayerLook(c2s::PlayerLook {
                yaw: state.yaw,
                pitch: state.pitch,
                on_ground: state.on_ground,
            })
        };
        self.send(packet.clone());
        Some(packet)
    }

    /// The end of each of the client's ticks. A fold that no movement packet took (the player
    /// was not simulated, or rides) is confirmed now with vanilla's C06; then, after the last
    /// sub-tick of every twentieth world tick at 60 Hz, SYNC.
    pub(crate) fn end_tps_sub_tick(&mut self) {
        if self.tps.fold_pending() {
            if let Some(state) = self.predictor.as_ref().map(|predictor| predictor.state) {
                self.tps.take_fold();
                self.send(outbound::confirm_position(
                    state.pos,
                    state.yaw,
                    state.pitch,
                ));
            }
        }
        let sub_tick = self.tps_sub_tick;
        if let Some(sync) = self.tps.end_sub_tick(sub_tick.index, sub_tick.of) {
            self.send(sync);
        }
    }
}
