//! The 60 TPS PvP mode: the `AERO|TPS` channel, the handshake, and the client's sub-tick clock.
//!
//! A server that supports the mode puts players into groups. A member's client runs its input,
//! clicks, item use, swing, local physics and movement packet three times per 20 Hz world tick
//! (60 sub-ticks per second), and steps the other members ("fast entities") at the same rate.
//! Everything else (the world, other entities, the HUD, screens, particles, sounds, and potion,
//! fire, air and hurt timers) stays on the world tick, which runs at sub-tick 0.
//!
//! Every vanilla packet keeps its format and its 20 Hz units; only the cadence changes. Vanilla
//! mode is the 1.8.9 path, unchanged: one sub-tick per world tick, so every gate is open.
//!
//! - [`wire`]: the channel's messages, byte for byte.
//! - [`link`]: one connection's handshake state.
//! - [`SubTickClock`]: which sub-tick the client is running.

pub mod ease;
pub mod link;
pub mod wire;

use mc_physics::TickRate;

pub use link::{BoundarySwitch, LinkStatus, TpsLink, MAX_FAST_ENTITIES};

/// A count of ticks in the unit of `to`: three sub-ticks per tick entering the 60 TPS mode, a
/// third of the sub-ticks (rounded up) leaving it. Zero and negative values (markers, such as a
/// swing's -1 "starts at the next tick") stay as they are, and so does everything when the rate
/// does not change.
#[must_use]
pub fn convert_count(count: i32, from: TickRate, to: TickRate) -> i32 {
    if count <= 0 || from == to {
        return count;
    }
    if to.is_fast() {
        count.saturating_mul(3)
    } else {
        count / 3 + i32::from(count % 3 != 0)
    }
}

/// Which sub-tick of the 20 Hz world tick is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubTick {
    /// `0..of`. The world tick's work runs at 0.
    pub index: u32,
    /// Sub-ticks per world tick: 1 in vanilla, 3 at 60 Hz.
    pub of: u32,
}

impl SubTick {
    /// A vanilla tick: the only sub-tick of its world tick.
    pub const VANILLA: Self = Self { index: 0, of: 1 };

    /// Whether this sub-tick runs the world tick's work (always true in vanilla).
    #[must_use]
    pub const fn is_world_tick(self) -> bool {
        self.index == 0
    }

    /// Whether this is the world tick's last sub-tick (always true in vanilla).
    #[must_use]
    pub const fn is_last(self) -> bool {
        self.index + 1 == self.of
    }
}

impl Default for SubTick {
    fn default() -> Self {
        Self::VANILLA
    }
}

/// The client's half of the sub-tick clock.
///
/// The shell's timer decides how many sub-ticks run in a frame; the client decides the rate,
/// at world-tick boundaries only ([`Self::start_world_tick`]), and counts the sub-ticks it runs
/// ([`Self::begin`]) so that every part of a tick knows whether the world tick runs.
#[derive(Clone, Copy, Debug)]
pub struct SubTickClock {
    rate: TickRate,
    /// The index the next sub-tick gets.
    next: u32,
    /// The sub-tick running now (or the last one that ran).
    current: SubTick,
    /// The frame's fraction of the way from the last sub-tick to the next.
    sub_partial: f32,
}

impl Default for SubTickClock {
    fn default() -> Self {
        Self {
            rate: TickRate::Vanilla,
            next: 0,
            current: SubTick::VANILLA,
            sub_partial: 0.0,
        }
    }
}

impl SubTickClock {
    /// The rate the clock runs at.
    #[must_use]
    pub fn rate(&self) -> TickRate {
        self.rate
    }

    /// Whether the next sub-tick starts a world tick.
    #[must_use]
    pub fn at_world_tick_boundary(&self) -> bool {
        self.next == 0
    }

    /// A world tick starts here, at `rate`: the next sub-tick is its first. The shell decides
    /// where world ticks start (`ShellApp::world_tick_boundary`), so this also keeps the count
    /// in step with it.
    pub fn start_world_tick(&mut self, rate: TickRate) {
        self.rate = rate;
        self.next = 0;
    }

    /// Start a sub-tick and return which one it is.
    pub fn begin(&mut self) -> SubTick {
        let of = self.rate.sub_ticks();
        let index = self.next % of;
        self.next = (index + 1) % of;
        self.current = SubTick { index, of };
        self.current
    }

    /// The sub-tick running now, or the last one that ran. [`SubTick::VANILLA`] until the first
    /// [`Self::begin`], so code run outside the shell's loop sees a whole tick.
    #[must_use]
    pub fn current(&self) -> SubTick {
        self.current
    }

    /// Record the frame's sub-tick partial (the shell's).
    pub fn set_sub_partial(&mut self, partial: f32) {
        self.sub_partial = partial;
    }

    /// The partial the camera, first person, the local player's model and fast entities use:
    /// the frame's `partial_ticks` in vanilla (bit for bit), the sub-tick partial at 60 Hz.
    #[must_use]
    pub fn fast_partial(&self, partial_ticks: f32) -> f32 {
        if self.rate.is_fast() {
            self.sub_partial
        } else {
            partial_ticks
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vanilla_runs_only_world_ticks() {
        let mut clock = SubTickClock::default();
        assert_eq!(clock.current(), SubTick::VANILLA);
        for _ in 0..5 {
            assert!(clock.at_world_tick_boundary());
            let tick = clock.begin();
            assert_eq!(tick, SubTick::VANILLA);
            assert!(tick.is_world_tick() && tick.is_last());
        }
        assert_eq!(clock.fast_partial(0.25), 0.25);
    }

    #[test]
    fn fast60_runs_three_sub_ticks_per_world_tick() {
        let mut clock = SubTickClock::default();
        clock.start_world_tick(TickRate::Fast60);
        let mut seen = Vec::new();
        for _ in 0..6 {
            let boundary = clock.at_world_tick_boundary();
            let tick = clock.begin();
            seen.push((boundary, tick.index, tick.is_world_tick(), tick.is_last()));
        }
        assert_eq!(
            seen,
            vec![
                (true, 0, true, false),
                (false, 1, false, false),
                (false, 2, false, true),
                (true, 0, true, false),
                (false, 1, false, false),
                (false, 2, false, true),
            ]
        );
        clock.set_sub_partial(0.75);
        assert_eq!(clock.fast_partial(0.25), 0.75);
        clock.start_world_tick(TickRate::Vanilla);
        assert_eq!(clock.fast_partial(0.25), 0.25);
        assert_eq!(clock.begin(), SubTick::VANILLA);
    }

    #[test]
    fn counts_convert_three_to_one_and_keep_their_markers() {
        let (vanilla, fast) = (TickRate::Vanilla, TickRate::Fast60);
        assert_eq!(convert_count(4, vanilla, fast), 12);
        assert_eq!(convert_count(6, vanilla, fast), 18);
        assert_eq!(convert_count(12, fast, vanilla), 4);
        assert_eq!(convert_count(13, fast, vanilla), 5, "rounded up");
        assert_eq!(convert_count(1, fast, vanilla), 1);
        for (from, to) in [(vanilla, fast), (fast, vanilla)] {
            assert_eq!(convert_count(0, from, to), 0);
            assert_eq!(convert_count(-1, from, to), -1, "a swing's start marker");
        }
        assert_eq!(convert_count(7, fast, fast), 7);
        assert_eq!(convert_count(7, vanilla, vanilla), 7);
    }

    #[test]
    fn a_world_tick_start_realigns_the_count() {
        let mut clock = SubTickClock::default();
        clock.start_world_tick(TickRate::Fast60);
        clock.begin();
        assert!(!clock.at_world_tick_boundary());
        // The shell says a world tick starts: the next sub-tick is its first.
        clock.start_world_tick(TickRate::Fast60);
        assert_eq!(clock.begin().index, 0);
    }
}
