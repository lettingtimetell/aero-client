//! The local player's simulation rate: vanilla 20 ticks per second, or the 60 TPS PvP mode.
//!
//! In [`TickRate::Fast60`] a server that supports the `AERO|TPS` channel has put the player in a
//! group whose members run movement and combat at 60 sub-ticks per second (three per vanilla
//! tick) and see each other at that rate. Everything else (the world, other entities, potion and
//! fire timers) stays on the 20 Hz world tick.
//!
//! Two rules hold in both modes:
//! - Velocities and every value that crosses the wire keep vanilla's 20 Hz units (blocks per
//!   vanilla tick, durations in vanilla ticks). Only the cadence changes.
//! - [`TickRate::Vanilla`] is the 1.8.9 code path, bit for bit. Nothing may change its results.

/// How often the local player is simulated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TickRate {
    /// One simulation step per 20 Hz world tick: vanilla 1.8.9.
    #[default]
    Vanilla,
    /// Three simulation steps (sub-ticks) per 20 Hz world tick: 60 per second.
    Fast60,
}

impl TickRate {
    /// Simulation steps per 20 Hz world tick: 1 for vanilla, 3 for the 60 TPS mode.
    #[must_use]
    pub const fn sub_ticks(self) -> u32 {
        match self {
            Self::Vanilla => 1,
            Self::Fast60 => 3,
        }
    }

    /// Simulation steps per second.
    #[must_use]
    pub const fn steps_per_second(self) -> u32 {
        20 * self.sub_ticks()
    }

    /// Whether this is the 60 TPS mode.
    #[must_use]
    pub const fn is_fast(self) -> bool {
        matches!(self, Self::Fast60)
    }

    /// A duration of `vanilla_ticks` 20 Hz ticks, counted in this rate's steps: unchanged in
    /// vanilla, three times as many sub-ticks in the 60 TPS mode (the same real time).
    #[must_use]
    pub const fn ticks(self, vanilla_ticks: i32) -> i32 {
        vanilla_ticks * self.sub_ticks() as i32
    }

    /// Converts a countdown (ticks or sub-ticks *left*) from `self`'s steps to `to`'s.
    ///
    /// Entering the 60 TPS mode a remaining count `c` becomes `3c`; leaving it, `ceil(c / 3)`,
    /// so nothing completes early. The same rate leaves `c` alone. Negative counts (an item-use
    /// countdown keeps going below zero until the server finishes the use) round toward zero
    /// the same way: `ceil(-4 / 3) = -1`.
    #[must_use]
    pub const fn convert_countdown(self, to: Self, c: i32) -> i32 {
        match (self, to) {
            (Self::Vanilla, Self::Fast60) => c.saturating_mul(3),
            (Self::Fast60, Self::Vanilla) => ceil_div3(c),
            _ => c,
        }
    }

    /// Converts a count-up (steps *elapsed*) from `self`'s steps to `to`'s: `3c` entering the
    /// 60 TPS mode and `floor(c / 3)` leaving it, so an elapsed count never overstates the time.
    #[must_use]
    pub const fn convert_elapsed(self, to: Self, c: i32) -> i32 {
        match (self, to) {
            (Self::Vanilla, Self::Fast60) => c.saturating_mul(3),
            (Self::Fast60, Self::Vanilla) => c.div_euclid(3),
            _ => c,
        }
    }
}

/// `ceil(c / 3)` for any sign.
const fn ceil_div3(c: i32) -> i32 {
    let q = c.div_euclid(3);
    if c.rem_euclid(3) == 0 {
        q
    } else {
        q + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vanilla_is_the_default_and_runs_one_step_per_tick() {
        assert_eq!(TickRate::default(), TickRate::Vanilla);
        assert_eq!(TickRate::Vanilla.sub_ticks(), 1);
        assert_eq!(TickRate::Vanilla.steps_per_second(), 20);
        assert!(!TickRate::Vanilla.is_fast());
    }

    #[test]
    fn fast_mode_runs_three_steps_per_tick() {
        assert_eq!(TickRate::Fast60.sub_ticks(), 3);
        assert_eq!(TickRate::Fast60.steps_per_second(), 60);
        assert!(TickRate::Fast60.is_fast());
    }

    #[test]
    fn durations_scale_to_the_same_real_time() {
        assert_eq!(TickRate::Vanilla.ticks(10), 10);
        assert_eq!(TickRate::Fast60.ticks(10), 30);
        assert_eq!(TickRate::Fast60.ticks(7), 21);
        assert_eq!(TickRate::Fast60.ticks(600), 1800);
    }

    /// Spec: a remaining count `c` becomes `3c` entering and `ceil(c/3)` leaving, so nothing
    /// completes early; an unchanged rate converts nothing.
    #[test]
    fn countdowns_convert_without_completing_early() {
        let (v, f) = (TickRate::Vanilla, TickRate::Fast60);
        assert_eq!(v.convert_countdown(f, 4), 12);
        assert_eq!(v.convert_countdown(v, 4), 4);
        assert_eq!(f.convert_countdown(f, 4), 4);
        for (sub_ticks, ticks) in [(0, 0), (1, 1), (2, 1), (3, 1), (4, 2), (12, 4), (13, 5)] {
            assert_eq!(
                f.convert_countdown(v, sub_ticks),
                ticks,
                "{sub_ticks} sub-ticks"
            );
        }
        // Below zero (an item use the server has not finished yet) still rounds up.
        for (sub_ticks, ticks) in [(-1, 0), (-2, 0), (-3, -1), (-4, -1), (-6, -2)] {
            assert_eq!(
                f.convert_countdown(v, sub_ticks),
                ticks,
                "{sub_ticks} sub-ticks"
            );
        }
        // A round trip never shortens a countdown.
        for c in -10..40 {
            assert!(f.convert_countdown(v, v.convert_countdown(f, c)) == c);
            assert!(v.convert_countdown(f, f.convert_countdown(v, c)) >= c);
        }
    }

    #[test]
    fn elapsed_counts_never_overstate_the_time() {
        let (v, f) = (TickRate::Vanilla, TickRate::Fast60);
        assert_eq!(v.convert_elapsed(f, 5), 15);
        for (sub_ticks, ticks) in [(0, 0), (2, 0), (3, 1), (5, 1), (6, 2)] {
            assert_eq!(f.convert_elapsed(v, sub_ticks), ticks);
        }
        assert_eq!(f.convert_elapsed(f, 5), 5);
    }
}
