//! Eye heights in a 1.7.10 connection: the points XP orbs measure from and aim at, the living
//! air test of remote entities, and the remote players' `posY` that block spawners and the
//! enchanting table measure.
//!
//! 1.7.10 has five `getEyeHeight()` methods: `Entity`'s 0, `EntityLivingBase`'s
//! `height * 0.85F` (`entity/EntityLivingBase.java:1948-1951`), `EntityWolf`'s `height * 0.8F`
//! (`entity/passive/EntityWolf.java:266-269`), `EntityPlayer`'s 0.12F above its eye `posY`
//! (the local player, `mc_physics::v5::eye`) and `EntityOtherPlayerMP`'s 1.82F, whatever the
//! player is doing (`client/entity/EntityOtherPlayerMP.java:151-154`). 1.8.9's other overrides
//! (slimes, skeletons, cows, sheep, villagers...) do not exist there.
//!
//! An entity's `posY` is its box bottom plus its `yOffset`: the spawn constructor's
//! ([`mc_world::v5::geometry_v5`]), a quarter for an XP orb, half its 0.5F height
//! (`entity/item/EntityXPOrb.java:22-27`), 0 for living entities and remote players awake
//! (`client/entity/EntityOtherPlayerMP.java:26`, `:33-36`), 0.2F for a player in bed
//! (`EntityPlayer.sleepInBedAt`, `entity/player/EntityPlayer.java:1238`) and 0.1F for a dead
//! one (`EntityPlayer.onDeath`, `:610`): the tracker's [`current_y_offset_v5`].
//!
//! java17 `EntityXPOrb.onUpdate`'s pull (`entity/item/EntityXPOrb.java:99-126`) is java18's
//! with these heights: the orb measures from its `posY` and aims at `closestPlayer.posY +
//! closestPlayer.getEyeHeight()`. The session supplies the local player's two values
//! ([`LocalPlayerTarget::pos_y`](super::LocalPlayerTarget::pos_y),
//! [`LocalPlayerTarget::eye_position`](super::LocalPlayerTarget::eye_position)). 1.7.10 has no
//! spectators to leave out.

use mc_data::EntityType;
use mc_math::DVec3;
use mc_world::v5::REMOTE_PLAYER_GEOMETRY_V5;

use super::tracker_v5::current_y_offset_v5;
use super::{TrackedEntity, TrackedKind, XpClosestPlayer, XpPlayerCandidate};

/// The point a 1.7.10 XP orb whose box bottom is `box_bottom` measures and aims from: its
/// `posY`, a quarter higher. A 1.8.9 orb's is its box bottom.
pub(super) fn xp_orb_aim_origin(tracked: &TrackedEntity, box_bottom: DVec3) -> DVec3 {
    if tracked.v5.is_none() {
        return box_bottom;
    }
    DVec3::new(
        box_bottom.x,
        box_bottom.y + current_y_offset_v5(tracked),
        box_bottom.z,
    )
}

/// A remote player's `(posX, posY, posZ)` for `World.getClosestPlayer` (the block spawner and
/// the enchanting table): its box bottom in 1.8.9, plus its `yOffset` in 1.7.10.
pub(super) fn player_position(tracked: &TrackedEntity, box_bottom: DVec3) -> DVec3 {
    if tracked.v5.is_none() {
        return box_bottom;
    }
    DVec3::new(
        box_bottom.x,
        box_bottom.y + current_y_offset_v5(tracked),
        box_bottom.z,
    )
}

/// A remote 1.7.10 player as an XP orb's target: its `posY` and `posY + 1.82F`. `None` for a
/// 1.8.9 player.
pub(super) fn xp_candidate(
    network_id: i32,
    tracked: &TrackedEntity,
    box_bottom: DVec3,
) -> Option<XpPlayerCandidate> {
    tracked.v5.as_ref()?;
    let position = player_position(tracked, box_bottom);
    let eye_y = position.y + f64::from(REMOTE_PLAYER_GEOMETRY_V5.eye_height);
    Some(XpPlayerCandidate {
        id: XpClosestPlayer::Remote(network_id),
        position,
        eye_position: DVec3::new(position.x, eye_y, position.z),
        // Vanilla's; the caller applies the XP Orb Fix.
        aim_y: eye_y,
        spectator: false,
    })
}

/// `posY + getEyeHeight()` of a remote 1.7.10 living entity whose box bottom is at
/// `box_bottom_y`, the point `Entity.isInsideOfMaterial` samples (`entity/Entity.java:977-995`).
/// `None` for a 1.8.9 entity.
pub(super) fn living_eye_y(tracked: &TrackedEntity, box_bottom_y: f64) -> Option<f64> {
    tracked.v5.as_ref()?;
    // The live height, which a slime's size and an ageable's growth change after spawning.
    let eye_height = match tracked.kind {
        TrackedKind::Player => REMOTE_PLAYER_GEOMETRY_V5.eye_height,
        TrackedKind::Type(EntityType::Wolf) => tracked.height * 0.8,
        _ => tracked.height * 0.85,
    };
    Some(box_bottom_y + current_y_offset_v5(tracked) + f64::from(eye_height))
}

#[cfg(test)]
mod tests {
    use mc_data::{block_by_name, BlockState};
    use mc_math::BlockPos;
    use mc_world::entity::{Metadata, MetadataValue};
    use mc_world::World;

    use super::*;
    use crate::sync::entities::{EntityTracker, LocalPlayerTarget};
    use crate::sync::players::PlayerList;

    /// Spawns `kind` as network id 1 (a 1.8.9 entity) and 2 (made a 1.7.10 one) at
    /// `(0.5, 64, 0.5)`.
    fn pair(kind: TrackedKind) -> (World, EntityTracker) {
        let mut world = World::new();
        let mut tracker = EntityTracker::new();
        for id in [1, 2] {
            tracker.spawn(
                &mut world,
                id,
                kind,
                None,
                [16, 64 * 32, 16],
                0.0,
                0.0,
                DVec3::ZERO,
                Metadata::new(),
            );
        }
        assert!(tracker.init_v5(&world, 2, None));
        (world, tracker)
    }

    #[test]
    fn a_1_7_10_orb_measures_from_a_quarter_above_its_box_bottom() {
        let (_world, tracker) = pair(TrackedKind::Type(EntityType::XPOrb));
        let bottom = DVec3::new(0.5, 64.0, 0.5);
        // Control: a 1.8.9 orb measures from its box bottom.
        assert_eq!(xp_orb_aim_origin(tracker.get(1).unwrap(), bottom), bottom);
        assert_eq!(
            xp_orb_aim_origin(tracker.get(2).unwrap(), bottom),
            DVec3::new(0.5, 64.25, 0.5)
        );
    }

    #[test]
    fn a_remote_1_7_10_player_is_aimed_at_1_82_above_its_pos_y() {
        let (_world, mut tracker) = pair(TrackedKind::Player);
        let feet = DVec3::new(0.5, 64.0, 0.5);
        // Control: a 1.8.9 player keeps the shared candidate (1.62F, or its sneaking and sleeping
        // heights).
        assert!(xp_candidate(1, tracker.get(1).unwrap(), feet).is_none());

        let awake = xp_candidate(2, tracker.get(2).unwrap(), feet).expect("1.7.10");
        assert_eq!(awake.id, XpClosestPlayer::Remote(2));
        assert_eq!(awake.position, feet);
        assert_eq!(awake.eye_position.y, 64.0 + f64::from(1.82_f32));
        assert!(!awake.spectator);

        // In bed `posY` is 0.2F above the box bottom, and the eye height is still 1.82F.
        tracker.by_network_id.get_mut(&2).unwrap().sleeping = true;
        let asleep = xp_candidate(2, tracker.get(2).unwrap(), feet).expect("1.7.10");
        let pos_y = 64.0 + f64::from(0.2_f32);
        assert_eq!(asleep.position.y, pos_y);
        assert_eq!(asleep.eye_position.y, pos_y + f64::from(1.82_f32));
    }

    /// The XP Orb Fix in 1.7.10 (whose orbs aim at the eyes too): half way from the bottom of
    /// the box to `posY + getEyeHeight()`, 0.87 above the local player's feet (its eye `posY`
    /// 1.62 up plus 0.12) and 0.91 above a remote one's (1.82). Off is vanilla's eyes.
    #[test]
    fn the_xp_orb_fix_aims_at_a_1_7_10_players_body() {
        let (world, mut tracker) = pair(TrackedKind::Player);
        let feet = DVec3::new(3.0, 70.0, 3.0);
        let local = LocalPlayerTarget {
            position: feet,
            pos_y: feet.y + 1.62,
            eye_position: DVec3::new(feet.x, feet.y + 1.62 + 0.12, feet.z),
            spectator: false,
            width: 0.6,
            height: 1.8,
        };
        let aims = |tracker: &EntityTracker| {
            tracker
                .xp_player_candidates(&world, Some(local), &PlayerList::new())
                .iter()
                .map(|candidate| candidate.aim_y)
                .collect::<Vec<_>>()
        };
        let eye_1_7_10 = 64.0 + f64::from(1.82_f32);
        // The local player, the 1.8.9 control (id 1) and the 1.7.10 player (id 2).
        assert_eq!(
            aims(&tracker),
            vec![local.eye_position.y, 64.0 + f64::from(1.62_f32), eye_1_7_10]
        );
        tracker.set_xp_orbs_aim_at_body(true);
        let on = aims(&tracker);
        assert!((on[0] - (feet.y + 0.87)).abs() < 1e-9, "{on:?}");
        assert_eq!(on[1], 64.0 + f64::from(1.62_f32) * 0.5);
        assert_eq!(on[2], 64.0 + f64::from(1.82_f32) * 0.5);
    }

    #[test]
    fn remote_1_7_10_eyes_follow_the_three_1_7_10_rules() {
        // A remote player: 1.82F, even sneaking (1.8.9: 1.62F, 1.54F sneaking).
        let (_world, tracker) = pair(TrackedKind::Player);
        assert_eq!(living_eye_y(tracker.get(1).unwrap(), 64.0), None);
        assert_eq!(
            living_eye_y(tracker.get(2).unwrap(), 64.0),
            Some(64.0 + f64::from(1.82_f32))
        );
        // A wolf: `height * 0.8F`, as in 1.8.9.
        let (_world, tracker) = pair(TrackedKind::Type(EntityType::Wolf));
        let wolf = tracker.get(2).unwrap();
        assert_eq!(
            living_eye_y(wolf, 64.0),
            Some(64.0 + f64::from(wolf.height * 0.8))
        );
        // A cow: `height * 0.85F` (1.8.9's cow looks out at its full height).
        let (world, tracker) = pair(TrackedKind::Type(EntityType::Cow));
        let cow = tracker.get(2).unwrap();
        assert_eq!(
            living_eye_y(cow, 64.0),
            Some(64.0 + f64::from(cow.height * 0.85))
        );
        let cow_1_8_9 = tracker.get(1).unwrap();
        assert_eq!(cow_1_8_9.eye_height(&world), cow_1_8_9.height);
    }

    /// A spawner minecart's spin gate (java17 `MobSpawnerBaseLogic.isActivated`,
    /// `tileentity/MobSpawnerBaseLogic.java:57-60`) measures the local player's `posY`, which the
    /// session hands over as [`LocalPlayerTarget::pos_y`]: with the feet 17 under the cart's
    /// block centre, a 1.7.10 `posY` (the eye, 15.38 under it) starts the spin and a 1.8.9 one
    /// (the feet) does not.
    #[test]
    fn a_spawner_minecart_measures_the_local_players_pos_y() {
        let feet = DVec3::new(0.5, 47.5, 0.5);
        for (pos_y, spins) in [(feet.y + f64::from(1.62_f32), true), (feet.y, false)] {
            let mut world = World::new();
            let mut tracker = EntityTracker::new();
            // Its block centre is (0.5, 64.5, 0.5) and stays there while it falls this tick.
            tracker.spawn(
                &mut world,
                1,
                TrackedKind::Type(EntityType::MinecartSpawner),
                None,
                [16, 2064, 16],
                0.0,
                0.0,
                DVec3::ZERO,
                Metadata::new(),
            );
            let local = LocalPlayerTarget {
                position: feet,
                pos_y,
                eye_position: DVec3::new(feet.x, pos_y + 1.62, feet.z),
                spectator: false,
                width: 0.6,
                height: 1.8,
            };
            tracker.tick_interpolation_with_local_player(
                &mut world,
                Some(local),
                &PlayerList::new(),
            );
            let (_, _, rotation) = tracker
                .get(1)
                .unwrap()
                .mob_spawner_render_state()
                .expect("a spawner cart");
            assert_eq!(rotation > 0.0, spins, "posY {pos_y}");
        }
    }

    /// The remote air test (`Entity.isInsideOfMaterial`, `entity/Entity.java:977-995`) of a
    /// remote 1.7.10 player reads `posY + 1.82F`: under level-2 flowing water whose surface is
    /// 65.78, a player standing at 64 has a 1.8.9 eye under it (65.62, the air ticks down) and a
    /// 1.7.10 one above it (65.82, the air stays full).
    #[test]
    fn a_remote_1_7_10_players_air_test_reads_its_eye_1_82_above_the_feet() {
        let mut world = World::new();
        let water = BlockState::new(block_by_name("flowing_water").expect("water"), 2);
        mc_physics::scene::set_block(&mut world, BlockPos::new(0, 65, 0), water);
        let mut tracker = EntityTracker::new();
        for id in [1, 2] {
            let mut metadata = Metadata::new();
            metadata.set(1, MetadataValue::Short(300));
            tracker.spawn(
                &mut world,
                id,
                TrackedKind::Player,
                None,
                [16, 64 * 32, 16],
                0.0,
                0.0,
                DVec3::ZERO,
                metadata,
            );
        }
        assert!(tracker.init_v5(&world, 2, None));
        tracker.tick_interpolation(&mut world);
        assert_eq!(tracker.get(1).unwrap().air(), 299, "1.8.9");
        assert_eq!(tracker.get(2).unwrap().air(), 300, "1.7.10");
    }

    /// Block spawners and the enchanting table measure remote players' `posY` too
    /// (`World.getClosestPlayer`, `world/World.java:3248-3266`): 0.2F above the box of a 1.7.10
    /// player in bed, the box bottom of a 1.8.9 one.
    #[test]
    fn spawners_measure_a_sleeping_remote_1_7_10_player_from_its_pos_y() {
        let (world, mut tracker) = pair(TrackedKind::Player);
        for id in [1, 2] {
            tracker.by_network_id.get_mut(&id).unwrap().sleeping = true;
        }
        let positions = tracker.non_spectator_player_positions(&world, None, &PlayerList::new());
        assert_eq!(
            positions,
            vec![
                DVec3::new(0.5, 64.0, 0.5),
                DVec3::new(0.5, 64.0 + f64::from(0.2_f32), 0.5),
            ]
        );
    }

    /// java17 `EntityPlayer.updateItemUse` (`entity/player/EntityPlayer.java:340-370`) starts a
    /// remote player's eating crumbs from `posY + getEyeHeight()` (`:357`), 1.82F above its
    /// `posY` even sneaking (`client/entity/EntityOtherPlayerMP.java:151-154`); a 1.8.9 player's
    /// eye is 1.62F, 1.54F sneaking (the control).
    /// Looking straight down, every crumb starts 0.6 below that eye.
    #[test]
    fn a_remote_1_7_10_players_eating_crumbs_start_at_its_1_82_eye() {
        use mc_protocol::{ItemStack, MetadataEntry, MetadataValue as Wire};

        let apple = ItemStack {
            item_id: 260,
            count: 1,
            damage: 0,
            nbt: None,
        };
        let crumb_heights = |flags: i8, v5: bool| {
            let mut world = World::new();
            let mut tracker = EntityTracker::new();
            tracker.spawn(
                &mut world,
                1,
                TrackedKind::Player,
                None,
                [16, 64 * 32, 16],
                0.0,
                90.0,
                DVec3::ZERO,
                Metadata::new(),
            );
            if v5 {
                assert!(tracker.init_v5(&world, 1, None));
            }
            assert!(tracker.apply_equipment(1, 0, Some(apple.clone())));
            let flags = vec![MetadataEntry {
                index: 0,
                value: Wire::Byte(flags),
            }];
            assert!(tracker.apply_metadata(&mut world, 1, &flags));
            // The rising edge sets the count to 32; at 24, the tenth tick, five crumbs.
            for _ in 0..10 {
                tracker.tick_interpolation(&mut world);
            }
            let crumbs = tracker.take_particle_events();
            assert_eq!(crumbs.len(), 5);
            crumbs
                .iter()
                .map(|crumb| crumb.position.y)
                .collect::<Vec<_>>()
        };
        for (flags, eye_1_8_9) in [(0x10, 1.62_f32), (0x12, 1.54)] {
            let below_eye = |eye: f32| vec![64.0 + f64::from(eye) - 0.6; 5];
            assert_eq!(crumb_heights(flags, false), below_eye(eye_1_8_9), "1.8.9");
            assert_eq!(crumb_heights(flags, true), below_eye(1.82), "flags {flags}");
        }
    }
}
