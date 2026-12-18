//! The 60 TPS PvP mode's client side (`crate::tps`): the sub-tick clock and its switch where a
//! world tick starts, which parts of a tick run every sub-tick, the setting, the F3 line, and
//! the partial the player's own view and body are drawn with.
//!
//! The shell runs [`Client`]'s tick once per sub-tick: three per 20 Hz world tick in the 60 TPS
//! mode. Every sub-tick runs the input and clicks, the interact controller, item use, the swing,
//! the player's physics with its movement packet, and the fast entities; the world tick (sub-tick
//! 0) also runs everything else, as vanilla's tick does. The rate only changes where a world
//! tick starts ([`Client::tps_world_tick_boundary`]).
//!
//! A replay runs its recorded ticks and sub-ticks itself: before each one it puts the client at
//! the rate, sub-tick and fast entities the recording had ([`Client::tps_replay_begin_sub_tick`]).
//!
//! At the vanilla rate every tick is a world tick (`SubTick::VANILLA`): each gate is open, every
//! partial is the frame's `partial_ticks`, and nothing here sends or changes anything.

use mc_physics::TickRate;
use mc_render::frame::FAST_SUB_TICKS;

use super::Client;
use crate::tps::{convert_count, LinkStatus, SubTick, SubTickClock};

/// The setting's id in the mod settings (`mc_mods::mods::tps60_pvp`).
pub(crate) const SETTING_ID: &str = "tps60_pvp";

/// The client's half of the 60 TPS mode (`Client::tps`). A replay's checkpoints copy it.
#[derive(Debug, Default, Clone)]
pub(crate) struct ClientTps {
    /// Which sub-tick runs, and at which rate.
    pub(crate) clock: SubTickClock,
    /// A held dig's hit particles and swing went out in this world tick. At 60 Hz they keep
    /// vanilla's one per world tick.
    dig_effects_done: bool,
    /// The setting as last read, with the settings generation it was read at.
    setting: Option<(u64, bool)>,
}

const _: () = assert!(FAST_SUB_TICKS == TickRate::Fast60.sub_ticks());

impl Client {
    /// Whether this tick runs the world tick's work: always at the vanilla rate.
    pub(crate) fn tps_world_tick(&self) -> bool {
        self.tps.clock.current().is_world_tick()
    }

    /// The rate the client runs at since the last world-tick boundary.
    pub(crate) fn tps_rate(&self) -> TickRate {
        self.tps.clock.rate()
    }

    /// The sub-tick running now, or the last one that ran ([`SubTick::VANILLA`] at the vanilla
    /// rate).
    pub(crate) fn tps_sub_tick(&self) -> SubTick {
        self.tps.clock.current()
    }

    /// The arm swing counts sub-ticks at 60 Hz: its length in ticks times this.
    pub(crate) fn tps_swing_scale(&self) -> i32 {
        self.tps.clock.rate().sub_ticks() as i32
    }

    /// The partial the player's own view and body are drawn with (the camera, the hand, the
    /// third-person body): `partial_ticks` at the vanilla rate, bit for bit; the sub-tick's at
    /// 60 Hz, as these move every sub-tick.
    pub(crate) fn tps_partial(&self, partial_ticks: f32) -> f32 {
        self.tps.clock.fast_partial(partial_ticks)
    }

    /// The player's "60 TPS PvP mode" setting.
    pub(crate) fn tps_setting_enabled(&mut self) -> bool {
        let generation = self.mods.settings.generation();
        match self.tps.setting {
            Some((seen, enabled)) if seen == generation => enabled,
            _ => {
                let enabled = self.mods.settings.enabled(SETTING_ID);
                self.tps.setting = Some((generation, enabled));
                enabled
            }
        }
    }

    /// Hand the setting to the session (a change sends a new HELLO once the server has
    /// announced the channel). Run before the frame's packets and at every world tick, so the
    /// HELLO that answers an announcement always carries the current setting.
    pub(crate) fn tps_push_setting(&mut self) {
        let enabled = self.tps_setting_enabled();
        if let Some(session) = self.session.as_mut() {
            session.set_tps_enabled(enabled);
        }
    }

    /// `ShellApp::world_tick_boundary`: a world tick starts. Apply the switch the server asked
    /// for (the predictor and the arm swing convert, the ACK goes out), then the client's own
    /// counters, and return the number of sub-ticks this world tick has.
    ///
    /// A replay being watched runs its recorded ticks itself, at the rate they were recorded
    /// at ([`Self::tps_replay_begin_sub_tick`]): the shell's timer stays at one tick per world
    /// tick, and the clock is left alone.
    pub(crate) fn tps_world_tick_boundary(&mut self) -> u32 {
        if self.tw_rb_owns_ticks() {
            return 1;
        }
        self.tps_push_setting();
        let rate = match self.session.as_mut() {
            Some(session) => {
                session.tps_world_tick_boundary();
                session.tps().mode()
            }
            None => TickRate::Vanilla,
        };
        let from = self.tps.clock.rate();
        if rate != from {
            if self.controller.tick_rate() != rate {
                self.controller.set_tick_rate(rate);
            }
            if let Some(render) = &self.render {
                render.first_person.with(|phase| {
                    let state = &mut phase.render_state;
                    state.swing_progress_int = convert_count(state.swing_progress_int, from, rate);
                });
            }
        }
        self.tps.clock.start_world_tick(rate);
        self.tps.dig_effects_done = false;
        rate.sub_ticks()
    }

    /// `ShellApp::sub_tick_partial`: the frame's sub-tick partial.
    pub(crate) fn tps_set_sub_partial(&mut self, partial: f32) {
        self.tps.clock.set_sub_partial(partial);
    }

    /// The start of each of the shell's ticks: count the sub-tick and tell the session. Returns
    /// whether the world tick's work runs.
    pub(crate) fn tps_begin_sub_tick(&mut self) -> bool {
        let sub_tick = self.tps.clock.begin();
        let rate = self.tps.clock.rate();
        // A controller made since the boundary (a respawn) takes the rate before it counts.
        if self.controller.tick_rate() != rate {
            self.controller.set_tick_rate(rate);
        }
        if let Some(session) = self.session.as_mut() {
            session.begin_tps_sub_tick(sub_tick);
        }
        sub_tick.is_world_tick()
    }

    /// The end of each of the shell's ticks: a teleport confirmation no movement packet took,
    /// and SYNC.
    pub(crate) fn tps_end_sub_tick(&mut self) {
        if let Some(session) = self.session.as_mut() {
            session.end_tps_sub_tick();
        }
    }

    /// A replay's recorded tick is about to run: put the client at the rate, the sub-tick and
    /// the fast entities it was recorded with. Where the rate changes this converts what a
    /// live boundary converts (the predictor, both arm swings, the controller); then the
    /// sub-tick starts as [`Self::tps_begin_sub_tick`] starts one. The clock is placed at `sub`
    /// itself, so a seek may land anywhere in a world tick. Returns whether the world tick's
    /// work runs.
    pub(crate) fn tps_replay_begin_sub_tick(
        &mut self,
        rate: TickRate,
        sub: u8,
        fast: &[i32],
    ) -> bool {
        let from = self.tps.clock.rate();
        if let Some(session) = self.session.as_mut() {
            session.tps_replay_sub_tick(rate, fast);
        }
        if rate != from {
            if self.controller.tick_rate() != rate {
                self.controller.set_tick_rate(rate);
            }
            if let Some(render) = &self.render {
                render.first_person.with(|phase| {
                    let state = &mut phase.render_state;
                    state.swing_progress_int = convert_count(state.swing_progress_int, from, rate);
                });
            }
        }
        if sub == 0 || rate != from {
            self.tps.dig_effects_done = false;
        }
        self.tps.clock.start_world_tick(rate);
        let mut sub_tick = self.tps.clock.begin();
        for _ in 0..sub.min(FAST_SUB_TICKS as u8 - 1) {
            sub_tick = self.tps.clock.begin();
        }
        if self.controller.tick_rate() != rate {
            self.controller.set_tick_rate(rate);
        }
        if let Some(session) = self.session.as_mut() {
            session.begin_tps_sub_tick(sub_tick);
        }
        sub_tick.is_world_tick()
    }

    /// A replay starts from its first record (it opens, or rebuilds): the client runs at the
    /// vanilla rate until the replay's own ticks say otherwise.
    pub(crate) fn tps_replay_reset(&mut self) {
        self.tps.clock = SubTickClock::default();
        self.tps.dig_effects_done = false;
        if self.controller.tick_rate() != TickRate::Vanilla {
            self.controller.set_tick_rate(TickRate::Vanilla);
        }
    }

    /// Whether a held dig's hit particles and swing (with its C0A) go out now: always at the
    /// vanilla rate, the first time in each world tick at 60 Hz.
    pub(crate) fn tps_dig_effects_due(&mut self) -> bool {
        if !self.tps.clock.rate().is_fast() {
            return true;
        }
        !std::mem::replace(&mut self.tps.dig_effects_done, true)
    }

    /// The F3 line: `None` without a 1.8.9 connection that could take part.
    pub(crate) fn tps_debug_line(&self) -> Option<String> {
        let tps = self.session.as_ref()?.tps();
        if !tps.is_eligible() {
            return None;
        }
        Some(match tps.status() {
            LinkStatus::Off => "60 TPS: off".to_owned(),
            LinkStatus::Capable => "60 TPS: capable".to_owned(),
            LinkStatus::Paused => "60 TPS: paused".to_owned(),
            LinkStatus::Fast60 { fast_entities } => {
                let noun = if fast_entities == 1 {
                    "entity"
                } else {
                    "entities"
                };
                format!("60 TPS: 60 Hz, {fast_entities} fast {noun}")
            }
        })
    }
}
