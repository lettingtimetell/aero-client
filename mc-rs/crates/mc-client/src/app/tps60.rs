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
//!
//! The player's own view and body are drawn from the last sub-tick's start to its end, so a move
//! the physics makes in one sub-tick shows in one. A step-up (stairs, slabs, a landing on a
//! ledge) and a tick's whole Y taken first (a jump past the top of a block, a fall past the
//! bottom of a wall) are such moves where vanilla's tick draws them over 50 ms: they are drawn
//! that way here too, in a straight line over the three sub-ticks from their own
//! ([`Client::tps_view_lift`]). Only the drawing changes; the physics, the packets and the
//! tick's pick ray keep the sub-tick's position.

use mc_math::DVec3;
use mc_physics::TickRate;
use mc_render::frame::FAST_SUB_TICKS;

use super::{Client, Session};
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
    /// The vertical move of each of the last three sub-ticks, newest first, when it stepped up or
    /// took its tick's Y first; `0` for any other ([`Client::tps_note_view_y`]).
    view_y: [f64; 3],
    /// `Predictor::corrections` when [`ClientTps::view_y`] was written: a correction since drops
    /// what it holds.
    view_y_corrections: u64,
}

const _: () = assert!(FAST_SUB_TICKS == TickRate::Fast60.sub_ticks());

/// The largest vertical move of one sub-tick drawn over a world tick: a step-up is at most 0.6,
/// a tick's whole fall at most 3.92. A larger one is no move of the physics.
const MAX_VIEW_Y_MOVE: f64 = 4.0;

/// [`Client::tps_view_lift`]'s offset for the kept moves `[e0, e1, e2]` (newest first) at the
/// sub-tick partial `s`: `e0 * s / 3 - e0 * s`, `e1 * (1 + s) / 3 - e1` and
/// `e2 * (2 + s) / 3 - e2`, what each is shown less what the interpolation shows of it.
fn view_lift([e0, e1, e2]: [f64; 3], s: f64) -> f64 {
    -(2.0 * s * e0 + (2.0 - s) * e1 + (1.0 - s) * e2) / 3.0
}

/// How fast [`view_lift`] changes with `s`.
fn view_lift_rate([e0, e1, e2]: [f64; 3]) -> f64 {
    -(2.0 * e0 - e1 - e2) / 3.0
}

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

    /// After every sub-tick's player tick: keep the sub-tick's vertical move when it stepped up
    /// or took its tick's whole Y first (`stepped`, [`Session::take_view_y_step`]), so that it is
    /// drawn over a world tick; `0` otherwise. Nothing is kept at the vanilla rate, while riding,
    /// or without the start point the frame draws from ([`Client::camera_prev_pos`]), and a
    /// correction drops what was kept.
    pub(crate) fn tps_note_view_y(&mut self, stepped: bool) {
        let corrections = self.corrections();
        let fast = self.tps.clock.rate().is_fast();
        let dy = self
            .session
            .as_ref()
            .filter(|session| fast && session.riding().is_none())
            .and_then(Session::predictor)
            .zip(self.camera_prev_pos)
            .filter(|_| self.camera_prev_corrections == corrections)
            .map(|(predictor, prev)| predictor.state.pos.y - prev.y);
        if dy.is_none() || self.tps.view_y_corrections != corrections {
            self.tps.view_y = [0.0; 3];
            self.tps.view_y_corrections = corrections;
        }
        let Some(dy) = dy else {
            return;
        };
        let kept = if stepped && dy.abs() <= MAX_VIEW_Y_MOVE {
            dy
        } else {
            0.0
        };
        let [newest, older, _] = self.tps.view_y;
        self.tps.view_y = [kept, newest, older];
    }

    /// Forget the kept moves ([`Self::tps_note_view_y`]): the rate changed, or the player was
    /// placed anew.
    pub(crate) fn tps_clear_view_y(&mut self) {
        self.tps.view_y = [0.0; 3];
    }

    /// How far the player's own view and body are drawn from their interpolated point this
    /// frame, vertically, at the sub-tick partial `partial`: each kept move is shown a third at a
    /// time over the three sub-ticks from its own, in a straight line, as vanilla's tick draws
    /// it. `None` (draw the point as it is) at the vanilla rate, with nothing kept, without a
    /// start point, or after a correction (the view then glides to the end of its sub-tick).
    ///
    /// With `e0` the newest sub-tick's move, `e1` and `e2` the two before, and `s` the partial,
    /// the frame shows `e0 * s / 3`, `e1 * (1 + s) / 3` and `e2 * (2 + s) / 3` of them, where the
    /// interpolation alone shows `e0 * s`, `e1` and `e2`. A move is shown whole three sub-ticks
    /// after its own, and the offset is continuous where the sub-ticks meet.
    pub(crate) fn tps_view_lift(&self, partial: f32) -> Option<f64> {
        if self.tps.view_y == [0.0; 3] || !self.tps.clock.rate().is_fast() {
            return None;
        }
        let corrections = self.corrections();
        if self.camera_prev_pos.is_none()
            || self.camera_prev_corrections != corrections
            || self.tps.view_y_corrections != corrections
        {
            return None;
        }
        Some(view_lift(self.tps.view_y, f64::from(partial)))
    }

    /// How fast [`Self::tps_view_lift`] changes, per sub-tick (the motion vectors of the player's
    /// own body); `None` where it is `None`.
    pub(crate) fn tps_view_lift_rate(&self, partial: f32) -> Option<f64> {
        self.tps_view_lift(partial)?;
        Some(view_lift_rate(self.tps.view_y))
    }

    /// `point`, the player's own eye, feet or body drawn at the sub-tick partial `partial`, moved
    /// by [`Self::tps_view_lift`]; `point` itself, bit for bit, where that is `None`.
    pub(crate) fn tps_view_point(&self, point: DVec3, partial: f32) -> DVec3 {
        match self.tps_view_lift(partial) {
            Some(lift) => DVec3::new(point.x, point.y + lift, point.z),
            None => point,
        }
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
            self.tps_clear_view_y();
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
            self.tps_clear_view_y();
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
        self.tps_clear_view_y();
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

#[cfg(test)]
mod view_lift_tests {
    use super::{view_lift, view_lift_rate};

    /// What the frame shows of one move `e` at the sub-tick partial `s`, `k` sub-ticks after its
    /// own: the interpolation's part plus the offset.
    fn shown(e: f64, k: usize, s: f64) -> f64 {
        let mut kept = [0.0; 3];
        let interpolated = match k {
            0 => e * s,
            _ => e,
        };
        if k < 3 {
            kept[k] = e;
        }
        interpolated + view_lift(kept, s)
    }

    /// A move is shown in a straight line over the three sub-ticks from its own, `e * (k + s) / 3`,
    /// joins up where the sub-ticks meet, and is shown whole from then on.
    #[test]
    fn a_move_is_drawn_in_a_straight_line_over_three_sub_ticks() {
        for e in [0.5, -0.717_1, 0.248_1, 0.04] {
            for k in 0..3 {
                for step in 0..=10 {
                    let s = f64::from(step) / 10.0;
                    let want = e * (k as f64 + s) / 3.0;
                    assert!((shown(e, k, s) - want).abs() < 1e-12, "{e} {k} {s}");
                }
                assert!((shown(e, k, 1.0) - shown(e, k + 1, 0.0)).abs() < 1e-12);
            }
            for step in 0..=10 {
                assert_eq!(shown(e, 3, f64::from(step) / 10.0), e);
            }
        }
    }

    /// Moves of sub-ticks close together are each drawn as above: the offsets add.
    #[test]
    fn moves_close_together_add_up() {
        let (a, b, c) = (0.5, 0.25, -0.125);
        for step in 0..=10 {
            let s = f64::from(step) / 10.0;
            let alone = view_lift([a, 0.0, 0.0], s)
                + view_lift([0.0, b, 0.0], s)
                + view_lift([0.0, 0.0, c], s);
            assert!((view_lift([a, b, c], s) - alone).abs() < 1e-12);
        }
    }

    /// The rate is the offset's change per unit of the partial.
    #[test]
    fn the_rate_is_the_offsets_slope() {
        let kept = [0.5, -0.2, 0.3];
        let slope = view_lift(kept, 0.75) - view_lift(kept, 0.25);
        assert!((slope / 0.5 - view_lift_rate(kept)).abs() < 1e-12);
        assert_eq!(view_lift([0.0; 3], 0.4), 0.0);
    }
}
