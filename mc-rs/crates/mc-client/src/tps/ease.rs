//! Vanilla's per-tick eases at the sub-tick, for what steps every sub-tick in the 60 TPS mode
//! (the local player's body, the other members of its group).
//!
//! An ease that moves a fraction `k` of the way per tick moves `1 - (1 - k)^(1/3)` per sub-tick:
//! three sub-ticks then cover what one tick covers, and a second looks the same at either rate.
//! Thresholds on a tick's displacement take a third of the distance (a ninth of its square).

/// The body yaw's `0.3` chase of its target (`EntityLivingBase.updateDistance`): `1 - 0.7^(1/3)`.
pub const BODY_EASE: f32 = 0.112_096;

/// The `0.2` nudge of a body more than 50 degrees off the head: `1 - 0.8^(1/3)`.
pub const BODY_NUDGE: f32 = 0.071_682_23;

/// `limbSwingAmount`'s `0.4` chase of the walking speed: `1 - 0.6^(1/3)`.
pub const LIMB_EASE: f32 = 0.156_567_34;

/// The squared horizontal move above which a body turns to its walking direction: vanilla's
/// `0.0025F` for a tick, a ninth for a sub-tick's third of the move.
pub const BODY_MOVED_SQ: f32 = 0.002_500_000_2 / 9.0;

/// The cape's chase (`EntityPlayer.onUpdate`: `chasingPos += (pos - chasingPos) * 0.25`) for
/// one sub-tick, in its offset form. With `o` the chase's offset from the player and `d` the
/// player's move in the step, a tick makes `0.75 o - 0.75 d` of it; a sub-tick makes
/// `CAPE_KEEP o - CAPE_LAG d`, with `CAPE_KEEP` = `0.75^(1/3)` and `CAPE_LAG` = `9 (1 -
/// CAPE_KEEP)`. Three sub-ticks of equal moves then make one tick exactly: a cape settles three
/// ticks' move behind a player who walks or runs, as vanilla's does, and comes back at 0.75 per
/// tick after a stop. (The plain ease of the position, `1 - 0.75^(1/3)` per sub-tick, comes back
/// alike but settles 10% further behind, so a running player's cape would fly higher.)
pub const CAPE_KEEP: f64 = 0.908_560_296_416_069_8;

/// The share of a sub-tick's move the cape's chase falls behind by: `9 (1 - CAPE_KEEP)`.
pub const CAPE_LAG: f64 = 0.822_957_332_255_371_5;

/// `EntityPlayer`'s body damper (`updateDistance` with the player's head clamp) for one
/// sub-tick: the same steps as vanilla's with the eases above.
#[must_use]
pub fn player_update_distance(body_yaw: f32, candidate: f32, rotation_yaw: f32) -> f32 {
    let mut body = body_yaw;
    body += mc_math::wrap_degrees_f32(candidate - body) * BODY_EASE;
    let head_delta =
        mc_math::clamp_f32(mc_math::wrap_degrees_f32(rotation_yaw - body), -75.0, 75.0);
    body = rotation_yaw - head_delta;
    if head_delta * head_delta > 2_500.0 {
        body += head_delta * BODY_NUDGE;
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three sub-ticks of each ease cover one tick of vanilla's.
    #[test]
    fn three_sub_ticks_make_one_tick() {
        for (sub, tick) in [(BODY_EASE, 0.3_f64), (BODY_NUDGE, 0.2), (LIMB_EASE, 0.4)] {
            let left = (1.0 - f64::from(sub)).powi(3);
            assert!((left - (1.0 - tick)).abs() < 1e-6, "{sub} vs {tick}");
        }
        assert!((BODY_MOVED_SQ * 9.0 - 0.002_500_000_2).abs() < 1e-9);
    }

    /// The cape's two constants are the exact cube root of vanilla's tick.
    #[test]
    fn the_cape_constants_make_one_tick_in_three_sub_ticks() {
        assert!(
            (CAPE_KEEP.powi(3) - 0.75).abs() < 1e-15,
            "{}",
            CAPE_KEEP.powi(3)
        );
        assert!((CAPE_LAG - 9.0 * (1.0 - CAPE_KEEP)).abs() < 1e-15);
        // Offset `o`, a tick's move `d` split into three equal sub-tick moves.
        for (o, d) in [
            (0.0, 0.28),
            (-0.84, 0.28),
            (1.5, -0.1),
            (0.0, 0.0),
            (-3.0, 1.0),
        ] {
            let mut sub = o;
            for _ in 0..3 {
                sub = CAPE_KEEP * sub - CAPE_LAG * (d / 3.0);
            }
            let tick = 0.75 * o - 0.75 * d;
            assert!((sub - tick).abs() < 1e-12, "{o} {d}: {sub} vs {tick}");
        }
    }

    /// A body chasing a fixed target: after three sub-ticks it is where one vanilla tick puts
    /// it (the head clamp and nudge not involved).
    #[test]
    fn the_body_chase_matches_vanilla_per_world_tick() {
        let vanilla = {
            let mut body = 0.0_f32;
            body += mc_math::wrap_degrees_f32(40.0 - body) * 0.3;
            body
        };
        let mut body = 0.0_f32;
        for _ in 0..3 {
            body = player_update_distance(body, 40.0, body);
        }
        assert!((body - vanilla).abs() < 1e-3, "{body} vs {vanilla}");
    }
}
