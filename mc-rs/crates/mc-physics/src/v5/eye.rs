//! The 1.7.10 local player's eye-level tests.
//!
//! java17's `EntityPlayer.getEyeHeight()` is `0.12F` (`entity/player/EntityPlayer.java:842-845`)
//! and the local player's `posY` is already its eye (see [`super`]), so every
//! `posY + getEyeHeight()` test of a 1.7.10 player samples 0.12 above its eye. java18's player
//! adds its eye height (`1.62F`, less `0.08F` while sneaking, `0.2F` in bed; java18
//! `EntityPlayer.getEyeHeight`) to its feet and samples the eye itself.

use mc_data::Material;
use mc_math::DVec3;
use mc_world::World;

use super::PlayerV5;
use crate::prediction::Predictor;
use crate::state::PhysicsState;

/// java17: `EntityPlayer.getEyeHeight()` (`entity/player/EntityPlayer.java:842-845`), how far
/// above the local player's `posY` (its eye) its eye-level tests sample: the 1.7.10 entity
/// table's value for the local player.
pub const EYE_HEIGHT: f32 = mc_world::v5::LOCAL_PLAYER_GEOMETRY_V5.eye_height;

/// java17: `Entity.isInsideOfMaterial(material)` (`entity/Entity.java:977-995`) for the 1.7.10
/// local player whose `posY` (its eye) is `pos_y`: the block at `posY + 0.12F` is of `material`
/// and the point is below that block's rendered liquid surface. The breath countdown, the HUD's
/// bubbles, the underwater overlay and the dig speed ask it.
///
/// The block row is `floor_float((float)floor_double(y))`, which is `floor_double(y)` for every
/// height a world can have; the rest is 1.8.9's test ([`crate::player::is_inside_of_material`])
/// at the 1.7.10 point.
#[must_use]
pub fn is_inside_of_material(w: &World, x: f64, pos_y: f64, z: f64, material: Material) -> bool {
    crate::player::is_inside_of_material_at(w, x, pos_y + f64::from(EYE_HEIGHT), z, material)
}

impl Predictor {
    /// The local player's `(posX, posY, posZ)`: its feet in 1.8.9 ([`PhysicsState::pos`]), its
    /// eye in 1.7.10 ([`PlayerV5::eye_position`]).
    #[must_use]
    pub fn entity_position(&self) -> DVec3 {
        self.v5()
            .map_or(self.state.pos, |v5| v5.eye_position(&self.state))
    }

    /// The local player's `(posX, posY + getEyeHeight(), posZ)`: [`PhysicsState::eye_pos`] in
    /// 1.8.9 (which leaves out java18's 0.2F in bed), 0.12 above its eye in 1.7.10
    /// ([`PlayerV5::eye_level_position`]).
    #[must_use]
    pub fn eye_level_position(&self) -> DVec3 {
        self.v5().map_or_else(
            || self.state.eye_pos(),
            |v5| v5.eye_level_position(&self.state),
        )
    }
}

impl PlayerV5 {
    /// java17: the local player's `posY + (double)getEyeHeight()`, 0.12 above its eye: the point
    /// its eye-level tests sample and XP orbs aim at (`entity/item/EntityXPOrb.java:114`).
    #[must_use]
    pub fn eye_level_y(&self) -> f64 {
        self.pos_y() + f64::from(EYE_HEIGHT)
    }

    /// `(posX, posY + getEyeHeight(), posZ)`: [`PlayerV5::eye_level_y`] over the player's `s`.
    #[must_use]
    pub fn eye_level_position(&self, s: &PhysicsState) -> DVec3 {
        DVec3::new(s.pos.x, self.eye_level_y(), s.pos.z)
    }

    /// [`is_inside_of_material`] for this player over its `s`.
    #[must_use]
    pub fn is_inside_of_material(&self, w: &World, s: &PhysicsState, material: Material) -> bool {
        is_inside_of_material(w, s.pos.x, self.pos_y(), s.pos.z, material)
    }
}

#[cfg(test)]
mod tests {
    use super::super::DEATH_Y_OFFSET;
    use super::*;
    use mc_data::{block_by_name, BlockState};
    use mc_math::BlockPos;

    /// Still liquid in the two rows `y = 60` and `61`, so the surface is the top of row 61.
    fn pool(liquid: &str) -> World {
        let mut w = World::new();
        let state = BlockState::new(block_by_name(liquid).unwrap(), 0);
        for x in -2..3 {
            for z in -2..3 {
                for y in 60..62 {
                    crate::scene::set_block(&mut w, BlockPos::new(x, y, z), state);
                }
            }
        }
        w
    }

    #[test]
    fn the_1_7_10_test_point_is_twelve_hundredths_above_the_eye() {
        let w = pool("water");
        // Feet at 60.3: the 1.8.9 eye is at 61.92, under the surface (62.0); the 1.7.10 point
        // is at 60.3 + 1.62F + 0.12F = 62.04, in the air above the pool.
        let s = PhysicsState::new_player(DVec3::new(0.5, 60.3, 0.5));
        let v = PlayerV5::at_feet(&s);
        // `(minY + (double)1.62F) + (double)0.12F`, in Java's order.
        assert_eq!(
            v.eye_level_y(),
            60.3 + f64::from(1.62_f32) + f64::from(0.12_f32)
        );
        assert_eq!(
            v.eye_level_position(&s),
            DVec3::new(0.5, v.eye_level_y(), 0.5)
        );
        assert!(!v.is_inside_of_material(&w, &s, Material::Water));
        // Control: java18's point, the eye itself.
        assert!(crate::player::is_inside_of_material(
            &w,
            &s,
            Material::Water
        ));

        // Deeper, both versions are under water.
        let s = PhysicsState::new_player(DVec3::new(0.5, 60.0, 0.5));
        let v = PlayerV5::at_feet(&s);
        assert!(v.is_inside_of_material(&w, &s, Material::Water));
        assert!(crate::player::is_inside_of_material(
            &w,
            &s,
            Material::Water
        ));
    }

    #[test]
    fn the_predictor_gives_each_versions_pos_y_and_eye_level() {
        let state = PhysicsState::new_player(DVec3::new(0.5, 64.0, 0.5));
        let old = Predictor::new(state);
        assert_eq!(old.entity_position(), state.pos);
        assert_eq!(old.eye_level_position(), state.eye_pos());
        let new = Predictor::new_v5(state);
        let eye = 64.0 + f64::from(1.62_f32);
        assert_eq!(new.entity_position(), DVec3::new(0.5, eye, 0.5));
        assert_eq!(
            new.eye_level_position(),
            DVec3::new(0.5, eye + f64::from(0.12_f32), 0.5)
        );
    }

    #[test]
    fn the_1_7_10_test_follows_the_eye_pos_y_and_the_material() {
        let w = pool("lava");
        // 60.2 + 1.62F + 0.12F = 61.94: inside the lava row 61, and not in water.
        let s = PhysicsState::new_player(DVec3::new(0.5, 60.2, 0.5));
        let v = PlayerV5::at_feet(&s);
        assert!(v.is_inside_of_material(&w, &s, Material::Lava));
        assert!(!v.is_inside_of_material(&w, &s, Material::Water));

        // A sneaking player's eye `posY` is `yOffset2` lower, and the test follows it: one raise
        // to 0.2F, then `posY` derived again as `moveEntity` derives it.
        let s = PhysicsState::new_player(DVec3::new(0.5, 60.3, 0.5));
        let mut sneaking = PlayerV5::at_feet(&s);
        // Standing: 62.04, above the surface.
        assert!(!sneaking.is_inside_of_material(&w, &s, Material::Lava));
        sneaking.raise_for_sneak(true);
        sneaking.derive_pos_y(s.aabb().min.y);
        // 60.3 + 1.62F - 0.2F + 0.12F = 61.84.
        assert!(sneaking.is_inside_of_material(&w, &s, Material::Lava));

        // A dying player's `yOffset` is 0.1F; the point follows once `posY` is derived again.
        let s = PhysicsState::new_player(DVec3::new(0.5, 60.5, 0.5));
        let mut dying = PlayerV5::at_feet(&s);
        // Standing: 60.5 + 1.62F + 0.12F = 62.24.
        assert!(!dying.is_inside_of_material(&w, &s, Material::Lava));
        dying.set_y_offset(DEATH_Y_OFFSET);
        assert!(
            !dying.is_inside_of_material(&w, &s, Material::Lava),
            "java17 writes the field and nothing else"
        );
        dying.derive_pos_y(s.aabb().min.y);
        // 60.5 + 0.1F + 0.12F = 60.72.
        assert!(dying.is_inside_of_material(&w, &s, Material::Lava));
    }
}
