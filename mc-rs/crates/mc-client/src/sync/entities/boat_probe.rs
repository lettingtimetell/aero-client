//! The boat fields the differential oracle (`app/h1_boat_oracle.rs`) compares with the real client's.

use super::*;

/// The boat fields compared with Java's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BoatProbe {
    /// java: `EntityBoat.isBoatEmpty`.
    pub(crate) empty: bool,
    /// java: `Entity.fallDistance`.
    pub(crate) fall_distance: f32,
    /// java: `EntityBoat.boatPosRotationIncrements`.
    pub(crate) increments: i32,
    /// java: `EntityBoat.speedMultiplier`.
    pub(crate) speed_multiplier: f64,
    /// java: watchers 17, 18 and 19.
    pub(crate) wobble: DamageWobble,
}

impl TrackedEntity {
    pub(crate) fn boat_probe(&self) -> Option<BoatProbe> {
        self.boat.map(|boat| BoatProbe {
            empty: boat.empty,
            fall_distance: boat.fall_distance,
            increments: boat.position_rotation_increments,
            speed_multiplier: boat.speed_multiplier,
            wobble: boat.damage_wobble,
        })
    }
}
