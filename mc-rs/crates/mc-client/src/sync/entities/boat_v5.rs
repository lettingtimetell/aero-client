//! The 1.7.10 client branch of `EntityBoat.onUpdate`, where it is not 1.8.9's.
//!
//! java17 `EntityBoat.onUpdate` (`entity/item/EntityBoat.java:174-434`) takes the same steps as
//! java18's, apart from four, which a 1.7.10 connection's boat takes from [`BOAT_RULES_V5`]:
//!
//! * the wake appears above a speed of `0.26249999999999996D` (`:211`), not `0.2975D`;
//! * a horizontal collision skips the tick's drag above a pre-move speed of `0.2D` (`:362`), not
//!   `0.2975D` (the server breaks the boat there; on the client only the drag is skipped);
//! * the heading is `Math.atan2` (`:393`), the exact function, not `MathHelper.atan2`'s table;
//! * `moveEntity` is the 1.7.10 sweep, with 1.7.10's block shapes.
//!
//! The rest of the 1.7.10 client side is handled elsewhere: its `setPositionAndRotation2`
//! (`:136-165`) has no teleport snap and its movement handlers set no ground flag
//! ([`super::tracker_v5`]), and the rider sits where [`super::rider_v5`] puts it.
//!
//! A boat the client does not move eases and coasts by `posY`, 0.3F above its box bottom
//! (`:236-262`), and every `setPosition` takes the box from there (`entity/Entity.java:249-257`),
//! so its box bottom and its rider's seat come from that sum and not from each other. The tracker
//! keeps box bottoms; [`set_pos_y`] notes the `posY` beside them.

use mc_math::{Aabb, DVec3};
use mc_physics::movement::MoverBorder;
use mc_physics::{EntityCollisionCandidate, MoveResult};
use mc_world::World;

use super::{BoatRules, BoatTickState};

/// java17: `EntityBoat`'s `yOffset`, `height / 2.0F` (`entity/item/EntityBoat.java:40`).
const Y_OFFSET: f64 = (0.6_f32 / 2.0) as f64;

/// `Entity.setPosition(.., pos_y, ..)` for a boat: the box bottom it gets, with the `posY` noted.
pub(super) fn set_pos_y(boat: &mut BoatTickState, pos_y: f64) -> f64 {
    let box_bottom = pos_y - Y_OFFSET;
    boat.pos_y_v5 = Some((pos_y, box_bottom));
    box_bottom
}

/// The `posY` [`set_pos_y`] noted, while the box bottom is still the one it came to.
pub(super) fn pos_y(boat: &BoatTickState, box_bottom: f64) -> Option<f64> {
    boat.pos_y_v5
        .filter(|&(_, bottom)| bottom == box_bottom)
        .map(|(pos_y, _)| pos_y)
}

/// The 1.7.10 [`BoatRules`].
pub(super) const BOAT_RULES_V5: BoatRules = BoatRules {
    wake_speed: 0.262_499_999_999_999_96,
    hard_collision_speed: 0.2,
    heading: mc_math::math_helper::strict_atan2,
    sweep: sweep_boat_v5,
};

/// java17 `Entity.moveEntity` with the boat's parameters: no step height, never sneaking, lily
/// pads left out. 1.7.10 has no world border.
fn sweep_boat_v5(
    world: &World,
    bb: &mut Aabb,
    motion: DVec3,
    on_ground: bool,
    entities: &[EntityCollisionCandidate],
    _border: Option<MoverBorder<'_>>,
) -> MoveResult {
    mc_physics::v5::movement::move_boat_box(world, bb, motion, on_ground, entities)
}

#[cfg(test)]
mod tests {
    use mc_data::{block_by_name, BlockState, EntityType};
    use mc_math::BlockPos;
    use mc_world::entity::{Metadata, Position, Velocity};

    use super::super::{EntityTracker, TrackedKind, BOAT_RULES};
    use super::*;

    fn block(name: &str) -> BlockState {
        BlockState::new(block_by_name(name).expect(name), 0)
    }

    /// A boat spawned at `server_pos` (fixed point) with `motion`, made a 1.7.10 connection's
    /// boat when `v5`, and occupied by the local player when `occupied`.
    fn boat(
        world: &mut World,
        tracker: &mut EntityTracker,
        server_pos: [i32; 3],
        motion: DVec3,
        v5: bool,
        occupied: bool,
    ) -> mc_world::Entity {
        let entity = tracker.spawn(
            world,
            1,
            TrackedKind::Type(EntityType::Boat),
            None,
            server_pos,
            0.0,
            0.0,
            motion,
            Metadata::new(),
        );
        if v5 {
            assert!(tracker.init_v5(world, 1, None));
        }
        if occupied {
            tracker.set_local_boat_rider(Some(1));
        }
        entity
    }

    /// java17 `EntityBoat.onUpdate:236-272`: an empty boat eases and coasts by its `posY`
    /// (`setPosition(.., posY + .., ..)`), and its box starts 0.3F below whatever that comes to;
    /// so does its rider's seat (`Entity.updateRiderPosition:1533-1539`). Doing it by box bottoms
    /// rounds differently now and then.
    #[test]
    fn an_empty_1_7_10_boat_eases_and_coasts_by_its_pos_y() {
        let y_offset = f64::from(0.6_f32 / 2.0);
        assert_eq!(Y_OFFSET, y_offset);
        let mut told_apart = [false; 2];
        for step in 0..40 {
            let mut world = World::new();
            world.load_empty_chunk(BlockPos::new(0, 0, 0).chunk_pos());
            let mut tracker = EntityTracker::new();
            // Under y 64, where the box bottom and the `posY` round on different grids.
            let spawn_y = 63 * 32 + 22 + step % 10;
            let motion = DVec3::new(0.0, 0.0011 * f64::from(step + 1), 0.0);
            let boat = boat(
                &mut world,
                &mut tracker,
                [0, spawn_y, 0],
                motion,
                true,
                false,
            );
            world.ecs.get::<&mut Velocity>(boat).unwrap().0 = motion;
            let y = f64::from(spawn_y) / 32.0;
            // The spawn constructor: `setPosition(x, y + (double)yOffset, z)`.
            let mut pos_y = y + y_offset;
            let at = DVec3::new(0.0, pos_y - y_offset, 0.0);
            assert!(tracker.place_spawn_v5(&mut world, 1, at));
            let check = |world: &World, tracker: &EntityTracker, pos_y: f64, what: &str| {
                let bottom = world.ecs.get::<&Position>(boat).unwrap().0.y;
                assert_eq!(bottom, pos_y - y_offset, "{what}, step {step}");
                let seat = tracker.local_rider_eye_v5(world, 1, 0.0).unwrap().y;
                let seat_want = pos_y + -0.300_000_011_920_928_96 + 0.0;
                assert_eq!(seat, seat_want, "{what}, step {step}");
                bottom
            };
            let mut bottom = check(&world, &tracker, pos_y, "spawn");
            let mut velocity = motion.y;
            for _ in 0..6 {
                tracker.tick_interpolation(&mut world);
                pos_y += velocity;
                bottom += velocity;
                velocity *= 0.949_999_988_079_071;
                told_apart[0] |= bottom != check(&world, &tracker, pos_y, "coast");
            }
            // A move, then a teleport: `boatY` is the packet's `posY`, the latter's 1/64 higher.
            for teleport in [false, true] {
                let target = if teleport {
                    let to = [0, spawn_y + 23, 0];
                    assert!(tracker.apply_teleport_v5(&mut world, 1, to, 0.0, 0.0));
                    f64::from(spawn_y + 23) / 32.0 + 0.015_625
                } else {
                    assert!(tracker.apply_relative_move_v5(&mut world, 1, [0, 11, 0], None));
                    f64::from(spawn_y + 11) / 32.0
                };
                let target_bottom = target - y_offset;
                bottom = world.ecs.get::<&Position>(boat).unwrap().0.y;
                for left in (1..=8).rev() {
                    tracker.tick_interpolation(&mut world);
                    pos_y += (target - pos_y) / f64::from(left);
                    bottom += (target_bottom - bottom) / f64::from(left);
                    told_apart[1] |= bottom != check(&world, &tracker, pos_y, "ease");
                }
            }
        }
        assert_eq!(told_apart, [true, true], "the case must tell the two apart");
    }

    #[test]
    fn the_heading_is_the_exact_atan2() {
        // Prev minus current position one tick into a left turn: off both axes, so the table
        // and the exact function round differently.
        let (dz, dx) = (-0.120_084_431_855_835_6, -0.009_461_608_718_064_4);
        let exact = (BOAT_RULES_V5.heading)(dz, dx);
        assert_eq!(
            exact.to_bits(),
            mc_math::math_helper::strict_atan2(dz, dx).to_bits()
        );
        assert_ne!(
            exact.to_bits(),
            (BOAT_RULES.heading)(dz, dx).to_bits(),
            "1.8.9 keeps MathHelper.atan2's table"
        );
    }

    /// java17 `:362` skips the drag after a horizontal collision above `0.2D`; java18 `:410`
    /// only above `0.2975D`. A ridden boat hitting a wall at 0.226 keeps its motion in 1.7.10.
    #[test]
    fn a_1_7_10_boat_hitting_a_wall_above_a_fifth_skips_the_drag() {
        let run = |v5: bool| {
            let mut world = World::new();
            world.load_empty_chunk(BlockPos::new(0, 0, 0).chunk_pos());
            for x in -1..=1 {
                for z in -1..=1 {
                    world.set_block(BlockPos::new(x, 1, z), block("water"));
                }
            }
            world.set_block(BlockPos::new(1, 1, 0), block("stone"));
            let mut tracker = EntityTracker::new();
            // x = 3/32: the boat's side is 0.15625 from the wall, nearer than its 0.22 step.
            let entity = boat(
                &mut world,
                &mut tracker,
                [3, 32, 0],
                DVec3::new(0.22, 0.0, 0.05),
                v5,
                true,
            );
            tracker.tick_interpolation(&mut world);
            let velocity = world.ecs.get::<&Velocity>(entity).unwrap().0;
            assert_eq!(velocity.x, 0.0, "the wall stops the boat");
            velocity.z
        };
        assert_eq!(run(true), 0.05, "1.7.10: no drag on the collision tick");
        assert_eq!(
            run(false),
            0.05 * 0.990_000_009_536_743_2,
            "1.8.9: below 0.2975 the drag applies"
        );
    }

    /// java17 `:211`: the wake from a speed of 0.2625 (java18 `:265`: 0.2975), empty boat or not.
    #[test]
    fn a_1_7_10_boat_throws_its_wake_from_a_slower_speed() {
        let wake = |v5: bool| {
            let mut world = World::new();
            let mut tracker = EntityTracker::new();
            boat(
                &mut world,
                &mut tracker,
                [0, 0, 0],
                DVec3::new(0.28, 0.0, 0.0),
                v5,
                false,
            );
            tracker.tick_interpolation(&mut world);
            tracker.take_particle_events().len()
        };
        // `k < 1 + 0.28 * 60` iterations.
        assert_eq!(wake(true), 18);
        assert_eq!(wake(false), 0);
    }

    /// java17 `:227`, `:233`: the splashes rise at `posY - 0.125D`, `posY` being 0.3 above a 1.7.10
    /// boat's box bottom (1.8.9: the box bottom).
    #[test]
    fn a_1_7_10_boat_splashes_from_its_pos_y() {
        let heights = |v5: bool| {
            let mut world = World::new();
            let mut tracker = EntityTracker::new();
            boat(
                &mut world,
                &mut tracker,
                [0, 0, 0],
                DVec3::new(0.4, 0.0, 0.0),
                v5,
                false,
            );
            tracker.tick_interpolation(&mut world);
            let events = tracker.take_particle_events();
            assert!(!events.is_empty());
            events
                .iter()
                .map(|event| event.position.y)
                .reduce(|a, b| if a == b { a } else { f64::NAN })
                .unwrap()
        };
        assert_eq!(heights(true), f64::from(0.3_f32) - 0.125);
        assert_eq!(heights(false), -0.125);
    }

    /// java17 `:330-351` looks for snow and lily pads in the rows `floor(posY)` and the one above,
    /// and a 1.7.10 boat's `posY` is its box bottom plus 0.3: a ridden boat resting on 7-layer
    /// snow (top 0.75 above its block) samples the two rows above the snow and keeps it, where
    /// 1.8.9's boat (java18 `:377-399`, `posY` = the box bottom) clears it and drops.
    #[test]
    fn a_1_7_10_boat_looks_for_snow_from_its_pos_y() {
        let snow_pos = BlockPos::new(0, 1, 0);
        let snow = BlockState::new(block_by_name("snow_layer").expect("snow_layer"), 6);
        let after = |v5: bool| {
            let mut world = World::new();
            world.load_empty_chunk(BlockPos::new(0, 0, 0).chunk_pos());
            world.set_block(BlockPos::new(0, 0, 0), block("stone"));
            world.set_block(snow_pos, snow);
            let mut tracker = EntityTracker::new();
            // Box bottom 1.75, on the snow's top.
            let entity = boat(
                &mut world,
                &mut tracker,
                [16, 56, 16],
                DVec3::ZERO,
                v5,
                true,
            );
            tracker.tick_interpolation(&mut world);
            let position = world.ecs.get::<&Position>(entity).unwrap().0;
            (world.block_at(snow_pos), position.y)
        };
        assert_eq!(after(true), (snow, 1.75));
        assert_eq!(
            after(false),
            (BlockState::AIR, 1.75 - 0.039_999_999_105_930_33),
            "1.8.9 clears the snow it rests on and falls"
        );
    }

    /// The 1.7.10 sweep: a carpet collides as a zero-height box at its base, so a ridden boat
    /// coming down on one lands on the carpet's block line, not a sixteenth above it.
    #[test]
    fn a_1_7_10_boat_lands_on_a_carpet_at_its_base() {
        let land = |v5: bool| {
            let mut world = World::new();
            world.load_empty_chunk(BlockPos::new(0, 0, 0).chunk_pos());
            for x in -1..=1 {
                for z in -1..=1 {
                    world.set_block(BlockPos::new(x, 0, z), block("stone"));
                    world.set_block(BlockPos::new(x, 1, z), block("carpet"));
                }
            }
            let mut tracker = EntityTracker::new();
            // y = 1 + 4/32, falling 0.2 a tick.
            let entity = boat(
                &mut world,
                &mut tracker,
                [0, 36, 0],
                DVec3::new(0.0, -0.2, 0.0),
                v5,
                true,
            );
            tracker.tick_interpolation(&mut world);
            let position = world.ecs.get::<&Position>(entity).unwrap().0;
            position.y
        };
        assert_eq!(land(true), 1.0);
        assert_eq!(land(false), 1.0625, "1.8.9's carpet is a sixteenth high");
    }
}
