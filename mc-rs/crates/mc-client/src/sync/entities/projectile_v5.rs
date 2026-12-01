//! 1.7.10 rules of the traces of the projectiles the client moves itself: arrows, the fishing hook
//! and the throwables (their motion, drag and block shapes are [`super::simulated_v5`]'s and
//! `mc_physics::v5`'s). Each applies to a 1.7.10 connection's projectile only.
//!
//! * **Blocks** are traced by java17 `World.rayTraceBlocks` (`world/World.java:937-1151`), the walk
//!   the 1.7.10 crosshair uses ([`crate::app::interact::v5::raytrace_blocks_with_options`]). It
//!   compares a step parameter of zero as it is, where java18 turns it into `-1.0E-4`
//!   (`World.java:997-1010`), so a segment through an exact block edge can alternate between the
//!   two cells beside the edge for the walk's whole budget and find nothing; it traces an
//!   ascending powered rail by its flat box and a block a piston is moving by the carried block's
//!   box. An arrow passes `false, true, false` (`entity/projectile/EntityArrow.java:218`), the hook
//!   and the throwables the two-argument overload, `false, false, false`
//!   (`entity/projectile/EntityFishHook.java:226`, `EntityThrowable.java:158`,
//!   `World.java:927-930`), the same flags as in java18.
//! * **The nearest entity** is the one at the smallest `Vec3.distanceTo` (java17
//!   `EntityArrow.java:245`, `EntityFishHook.java:252`), a `float` square root (`util/Vec3.java:
//!   71-77`): two intercepts whose distances round to the same `float` tie, and the earlier
//!   candidate keeps the hit, where java18 compares the exact squared distances
//!   (`EntityArrow.java:262`, `EntityFishHook.java:277`).
//! * **The entity boxes** they inflate by `0.3F` are 1.7.10's (`EntityArrow.java:240`,
//!   `EntityFishHook.java:247`), the ones the 1.7.10 crosshair picks: an item frame is 9 pixels
//!   wide where java18's is 12, a frame's or painting's sides are 1/32 in, and a leash knot keeps
//!   its `setSize(0.5F, 0.5F)` box (`entity/EntityHanging.java:39-107`,
//!   `entity/item/EntityItemFrame.java:58-66`, `entity/EntityLeashKnot.java:21-32`).
//! * **An egg** that hits a block makes eight motionless `snowballpoof` particles and draws no
//!   random number (java17 `EntityEgg.onImpact`, `entity/projectile/EntityEgg.java:53-56`); java18
//!   makes eight egg `ITEM_CRACK` particles with random speeds (`:57-62`).
//!
//! The rest of these traces is the same in both versions: the intercept arithmetic
//! (`Block.collisionRayTrace`, `AxisAlignedBB.calculateIntercept`, `Vec3.getIntermediateWith*`),
//! which blocks stop a ray (`canStopRayTrace`, java18 `canCollideCheck`), the 0.3 inflation of
//! the entity boxes, and the ray bounds of every block state a vanilla server writes apart from
//! the two above (fences, panes, walls, stairs, slabs, carpet and cake included).

use mc_math::{Aabb, DVec3};
use mc_world::entity::Position;
use mc_world::World;

use super::{ArrowCollisionCandidate, EntityParticleArgs, EntityParticleEvent, SNOWBALL};
use crate::app::interact::BlockHit;

/// The block a 1.7.10 arrow's motion segment hits (java17 `EntityArrow.java:218`).
pub(super) fn arrow_block_hit(world: &World, start: DVec3, end: DVec3) -> Option<BlockHit> {
    crate::app::interact::v5::raytrace_blocks_with_options(world, start, end, false, true, false)
        .and_then(|trace| trace.as_block())
}

/// The block a 1.7.10 fishing hook's or throwable's motion segment hits (java17
/// `EntityFishHook.java:226`, `EntityThrowable.java:158`: `rayTraceBlocks(start, end)`).
pub(super) fn block_hit(world: &World, start: DVec3, end: DVec3) -> Option<BlockHit> {
    crate::app::interact::v5::raytrace_blocks_with_options(world, start, end, false, false, false)
        .and_then(|trace| trace.as_block())
}

/// The distance an arrow or a fishing hook orders its entity intercepts by: java17's `float`
/// `Vec3.distanceTo` (`(double)(float)Math.sqrt(..)`) for a 1.7.10 connection's projectile,
/// java18's exact `Vec3.squareDistanceTo` for a 1.8.9 one.
pub(super) fn intercept_distance(v5: bool, start: DVec3, hit: DVec3) -> f64 {
    let squared = (hit - start).length_squared();
    if v5 {
        f64::from(mc_math::sqrt_d(squared))
    } else {
        squared
    }
}

/// The box an arrow or a fishing hook meets `candidate` at, before its `0.3F` inflation: a 1.7.10
/// connection's projectile meets 1.7.10's box, the one the 1.7.10 crosshair picks
/// ([`crate::app::interact::v5::entity_bounding_box`]), a 1.8.9 one java18's
/// ([`super::arrow_collision_bounds`]). The box a 1.7.10 projectile meets is the one the entity
/// keeps (`Entity.boundingBox`: a moved mob's or boat's, a resized mob's off-centre one), which
/// the walk hands it in the candidate at the projectile's turn; without one, the box
/// `setPosition` builds at the candidate's position.
pub(super) fn collision_bounds(
    world: &World,
    v5: bool,
    candidate: ArrowCollisionCandidate,
) -> Option<Aabb> {
    if !v5 {
        return super::arrow_collision_bounds(world, candidate);
    }
    let position = world.ecs.get::<&Position>(candidate.entity).ok()?.0;
    let kept = candidate.kept.unwrap_or_else(|| {
        let half = f64::from(candidate.width / 2.0);
        Aabb::from_bounds_as_given(
            position.x - half,
            position.y,
            position.z - half,
            position.x + half,
            position.y + f64::from(candidate.height),
            position.z + half,
        )
    });
    Some(crate::app::interact::v5::entity_bounding_box(
        world,
        candidate.entity,
        candidate.kind.entity_type(),
        position,
        kept,
    ))
}

/// `bounds` inflated by the `0.3F` of an arrow's or hook's entity test, re-ordered in 1.8.9 and
/// left as it is in 1.7.10, where a box of negative size meets nothing.
pub(super) fn inflated(v5: bool, bounds: &Aabb) -> Aabb {
    let by = f64::from(0.3_f32);
    if v5 {
        bounds.expand_as_given(by, by, by)
    } else {
        bounds.expand(by, by, by)
    }
}

/// A 1.7.10 egg's block impact: eight motionless `snowballpoof` particles where the egg is.
pub(super) fn egg_impact(position: DVec3, particle_events: &mut Vec<EntityParticleEvent>) {
    for _ in 0..8 {
        particle_events.push(EntityParticleEvent {
            particle_id: SNOWBALL,
            position,
            velocity: DVec3::ZERO,
            args: EntityParticleArgs::EMPTY,
        });
    }
}

#[cfg(test)]
mod tests {
    use mc_data::{block_by_name, BlockState, EntityType};
    use mc_math::{BlockPos, ChunkPos, Facing};
    use mc_world::entity::{Metadata, Velocity};

    use super::super::{
        arrow_entity_hit, projectile_block_hit, ArrowFlight, EntityTracker, TrackedKind, ITEM_CRACK,
    };
    use super::*;

    // The expected values below are the real classes': `javaref/RayTraceV17Ref.java` (1.7.10) and
    // `javaref/RayTraceV18Ref.java` (1.8.9), same case names.

    fn world_with(blocks: &[(BlockPos, &str, u8)]) -> World {
        let mut world = World::new();
        for x in -1..=1 {
            for z in -1..=1 {
                world.load_empty_chunk(ChunkPos::new(x, z));
            }
        }
        for &(pos, name, meta) in blocks {
            world.set_block(pos, BlockState::new(block_by_name(name).expect(name), meta));
        }
        world
    }

    /// `kind` spawned as `id` at the fixed-point `server_pos` with `motion`, made a 1.7.10
    /// connection's entity when `v5`.
    fn spawn(
        world: &mut World,
        tracker: &mut EntityTracker,
        id: i32,
        kind: TrackedKind,
        server_pos: [i32; 3],
        motion: DVec3,
        v5: bool,
    ) -> mc_world::Entity {
        let entity = tracker.spawn(
            world,
            id,
            kind,
            None,
            server_pos,
            0.0,
            0.0,
            motion,
            Metadata::new(),
        );
        if v5 {
            assert!(tracker.init_v5(world, id, None));
        }
        entity
    }

    fn arrow(
        world: &mut World,
        tracker: &mut EntityTracker,
        at: [i32; 3],
        motion: DVec3,
        v5: bool,
    ) {
        spawn(
            world,
            tracker,
            60,
            TrackedKind::Type(EntityType::Arrow),
            at,
            motion,
            v5,
        );
    }

    /// Position and motion bits after each of `ticks` ticks.
    fn trace(
        world: &mut World,
        tracker: &mut EntityTracker,
        id: i32,
        ticks: usize,
    ) -> Vec<[[u64; 3]; 2]> {
        let bits = |v: DVec3| [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()];
        (0..ticks)
            .map(|_| {
                tracker.tick_interpolation(world);
                let entity = tracker.get(id).expect("the entity is still tracked").entity;
                [
                    bits(world.ecs.get::<&Position>(entity).unwrap().0),
                    bits(world.ecs.get::<&Velocity>(entity).unwrap().0),
                ]
            })
            .collect()
    }

    fn embedded(world: &World, tracker: &EntityTracker) -> bool {
        let entity = tracker.get(60).unwrap().entity;
        world
            .ecs
            .get::<&ArrowFlight>(entity)
            .unwrap()
            .embedded
            .is_some()
    }

    /// An item frame (id 61) hung on the north face of `wall` (java17 direction 2) where each
    /// version's spawn puts it: 1.8.9 hangs it from the block in front of the wall, 1.7.10 from
    /// the wall, 0.5625 out of it.
    fn item_frame(world: &mut World, tracker: &mut EntityTracker, wall: BlockPos, v5: bool) {
        let anchor = if v5 {
            wall
        } else {
            wall.offset(Facing::North, 1)
        };
        let entity = spawn(
            world,
            tracker,
            61,
            TrackedKind::Type(EntityType::ItemFrame),
            [anchor.x * 32, anchor.y * 32, anchor.z * 32],
            DVec3::ZERO,
            false,
        );
        world
            .ecs
            .insert_one(entity, mc_world::ItemFrameFacing(Facing::North))
            .unwrap();
        world
            .ecs
            .insert_one(entity, crate::app::entrender::ObjectData(2))
            .unwrap();
        if v5 {
            assert!(tracker.init_v5(world, 61, None));
            let pose = super::super::tracker_v5::hanging_position_v5(wall, 2, 9, 9);
            assert!(tracker.place_hanging_v5(world, 61, pose));
        }
    }

    /// The arrow and hook sweeps' snapshot of entity `id`.
    fn candidate(tracker: &EntityTracker, id: i32) -> ArrowCollisionCandidate {
        let tracked = tracker.get(id).unwrap();
        let (width, height) = tracked.dimensions();
        ArrowCollisionCandidate {
            network_id: id,
            entity: tracked.entity,
            kind: tracked.kind,
            dead: false,
            marker: false,
            width,
            height,
            kept: None,
        }
    }

    fn moving_stone(world: &mut World, pos: BlockPos) {
        world.set_tile_entity(
            pos,
            mc_world::TileEntity {
                kind: mc_world::TileKind::Piston,
                data: mc_world::TileData::Piston(mc_world::tileent::PistonState {
                    piston_state: BlockState::new(block_by_name("stone").unwrap(), 0),
                    facing: Facing::East,
                    extending: true,
                    should_head_be_rendered: false,
                    progress: 0.5,
                    last_progress: 0.5,
                }),
            },
        );
    }

    /// A segment down-west through the edge of a stone block's top face (`edge_arrow`,
    /// `edge_hook`): java18 nudges the zero step that the edge makes and reaches the stone's top
    /// face; java17 steps back and forth between the two air cells beside the edge until its
    /// budget runs out. Upward-east through the same edge no step is zero and both versions hit
    /// the west face (`edge_up_arrow`).
    #[test]
    fn a_segment_through_a_block_edge_finds_no_block_in_1_7_10() {
        let world = world_with(&[(BlockPos::new(9, 9, 0), "stone", 0)]);
        let (start, end) = (DVec3::new(10.5, 10.5, 0.5), DVec3::new(9.5, 9.5, 0.5));
        let java18 = Some(BlockHit {
            pos: BlockPos::new(9, 9, 0),
            face: Facing::Up,
            hit_vec: DVec3::new(f64::from_bits(0x4023_fff9_7272_373d), 10.0, 0.5),
        });
        assert_eq!(
            super::super::arrow_block_hit(&world, false, start, end),
            java18
        );
        assert_eq!(projectile_block_hit(&world, false, start, end), java18);
        assert_eq!(
            super::super::arrow_block_hit(&world, true, start, end),
            None
        );
        assert_eq!(projectile_block_hit(&world, true, start, end), None);

        let up = Some(BlockHit {
            pos: BlockPos::new(9, 9, 0),
            face: Facing::West,
            hit_vec: DVec3::new(9.0, 9.0, 0.5),
        });
        let (start, end) = (DVec3::new(8.5, 8.5, 0.5), DVec3::new(9.5, 9.5, 0.5));
        for v5 in [false, true] {
            assert_eq!(
                super::super::arrow_block_hit(&world, v5, start, end),
                up,
                "v5 {v5}"
            );
        }
    }

    /// The arrow on that edge (`arrow_edge`): java18 sticks in the stone's top on the first tick;
    /// java17 flies into the stone and sticks on the second tick, tracing out of the block it
    /// starts in.
    #[test]
    fn an_arrow_through_a_block_edge_sticks_a_tick_later_in_1_7_10() {
        for (v5, expected) in [
            (
                false,
                vec![[
                    [
                        0x4024_1213_c5b5_34bf,
                        0x4024_1219_dd0f_adc2,
                        0x3fe0_0000_0000_0000,
                    ],
                    [0xbfdf_aee4_270a_5f00, 0xbfe1_70a3_da00_0000, 0],
                ]],
            ),
            (
                true,
                vec![
                    [
                        [
                            0x4023_0000_0000_0000,
                            0x4023_0000_0000_0000,
                            0x3fe0_0000_0000_0000,
                        ],
                        [0xbfef_ae14_8000_0000, 0xbff0_a3d7_0d00_0000, 0],
                    ],
                    [
                        [
                            0x4022_1df5_5a8d_ffb5,
                            0x4022_128a_cba8_c517,
                            0x3fe0_0000_0000_0000,
                        ],
                        [0xbfde_282c_1ecb_3980, 0xbfe1_70a3_da00_0000, 0],
                    ],
                ],
            ),
        ] {
            let mut world = world_with(&[(BlockPos::new(9, 9, 0), "stone", 0)]);
            let mut tracker = EntityTracker::new();
            arrow(
                &mut world,
                &mut tracker,
                [336, 336, 16],
                DVec3::new(-1.0, -1.0, 0.0),
                v5,
            );
            let ticks = trace(&mut world, &mut tracker, 60, expected.len());
            assert_eq!(ticks, expected, "v5 {v5}");
            assert!(embedded(&world, &tracker), "v5 {v5}");
        }
    }

    /// A stone block a piston is pushing east, half way (`moving_arrow`, `arrow_moving_block`):
    /// 1.7.10 traces its box, shifted back by half a block, and the arrow sticks in it; java18's
    /// moving block returns no hit and the arrow flies through.
    #[test]
    fn a_1_7_10_arrow_sticks_in_a_block_a_piston_is_moving() {
        let pos = BlockPos::new(0, 64, 0);
        for v5 in [false, true] {
            let mut world = world_with(&[(pos, "piston_extension", 0)]);
            moving_stone(&mut world, pos);
            let (start, end) = (DVec3::new(2.0, 64.5, 0.5), DVec3::new(-1.0, 64.5, 0.5));
            let hit = super::super::arrow_block_hit(&world, v5, start, end);
            let expected = v5.then_some(BlockHit {
                pos,
                face: Facing::East,
                hit_vec: DVec3::new(0.5, 64.5, 0.5),
            });
            assert_eq!(hit, expected, "v5 {v5}");

            let mut tracker = EntityTracker::new();
            arrow(
                &mut world,
                &mut tracker,
                [64, 64 * 32 + 16, 16],
                DVec3::new(-1.5, 0.0, 0.0),
                v5,
            );
            let x = if v5 {
                0x3fe1_9999_9a00_0000
            } else {
                0x3fe0_0000_0000_0000
            };
            assert_eq!(
                trace(&mut world, &mut tracker, 60, 1),
                [[
                    [x, 0x4050_2000_0000_0000, 0x3fe0_0000_0000_0000],
                    [0xbff7_c28f_6000_0000, 0xbfa9_9999_a000_0000, 0],
                ]],
                "v5 {v5}"
            );
            assert_eq!(embedded(&world, &tracker), v5, "v5 {v5}");
        }
    }

    /// An ascending powered rail (meta 10): the hook traces it in both versions, java17 by its flat
    /// 0.125 box (`rail_high_hook`, `rail_low_hook`); an arrow skips it in both, a rail having no
    /// collision box (`rail_low_arrow`). Over it the 1.7.10 hook flies on and java18's lands
    /// (`hook_powered_rail`).
    #[test]
    fn a_1_7_10_hook_flies_over_an_ascending_powered_rail() {
        let rail = BlockPos::new(0, 64, 0);
        let at = |y: f64| (DVec3::new(-0.5, y, 0.5), DVec3::new(0.5, y, 0.5));
        let face = |y: f64| BlockHit {
            pos: rail,
            face: Facing::West,
            hit_vec: DVec3::new(0.0, y, 0.5),
        };
        for v5 in [false, true] {
            let mut world = world_with(&[(rail, "golden_rail", 10)]);
            let (start, end) = at(64.3125);
            let high = projectile_block_hit(&world, v5, start, end);
            assert_eq!(high, (!v5).then_some(face(64.3125)), "v5 {v5}");
            let (start, end) = at(64.0625);
            assert_eq!(
                projectile_block_hit(&world, v5, start, end),
                Some(face(64.0625))
            );
            assert_eq!(super::super::arrow_block_hit(&world, v5, start, end), None);

            let mut tracker = EntityTracker::new();
            spawn(
                &mut world,
                &mut tracker,
                90,
                TrackedKind::FishingBobber,
                [-16, 64 * 32 + 10, 16],
                DVec3::new(1.0, 0.0, 0.0),
                v5,
            );
            let expected = if v5 {
                [
                    [
                        0x3fe0_0000_0000_0000,
                        0x4050_1400_0000_0000,
                        0x3fe0_0000_0000_0000,
                    ],
                    [0x3fed_70a3_e000_0000, 0xbfa2_d773_17a7_86c0, 0],
                ]
            } else {
                [
                    [
                        0xbfe0_0000_0000_0000,
                        0x4050_1400_0000_0000,
                        0x3fe0_0000_0000_0000,
                    ],
                    [0x3ff0_0000_0000_0000, 0, 0],
                ]
            };
            assert_eq!(
                trace(&mut world, &mut tracker, 90, 1),
                [expected],
                "v5 {v5}"
            );
            assert_eq!(tracker.get(90).unwrap().fishing_flight.in_ground, !v5);
        }
    }

    /// Two intercepts whose distances, 1.75 and 1.75 + 2^-40, are one `float` (`arrow_float_tie`):
    /// java17 keeps the boat listed first, java18 takes the nearer pig. (On a client the boat
    /// accepts the hit and the arrow dies; the pig refuses it and the arrow bounces.)
    #[test]
    fn intercepts_at_one_float_distance_tie_in_1_7_10() {
        let mut world = world_with(&[]);
        let mut tracker = EntityTracker::new();
        let boat = spawn(
            &mut world,
            &mut tracker,
            61,
            TrackedKind::Type(EntityType::Boat),
            [0, 64 * 32, 16],
            DVec3::ZERO,
            false,
        );
        let pig = spawn(
            &mut world,
            &mut tracker,
            62,
            TrackedKind::Type(EntityType::Pig),
            [96, 64 * 32, 16],
            DVec3::ZERO,
            false,
        );
        // The boat's box starts 2^-40 past the pig's (java: `boat minX 0x4004666668000800`,
        // `pig minX 0x4004666668000000`); inflated by 0.3F they start at 2.25 + 2^-40 and 2.25.
        let two_to_minus_40 = f64::from_bits(0x3d70_0000_0000_0000);
        world.ecs.get::<&mut Position>(boat).unwrap().0 =
            DVec3::new(3.300_000_011_920_929 + two_to_minus_40, 64.0, 0.5);
        let candidate = |id: i32, entity: mc_world::Entity, kind: EntityType| {
            let (width, height) = tracker.get(id).unwrap().dimensions();
            ArrowCollisionCandidate {
                network_id: id,
                entity,
                kind: TrackedKind::Type(kind),
                dead: false,
                marker: false,
                width,
                height,
                kept: None,
            }
        };
        let candidates = [
            candidate(61, boat, EntityType::Boat),
            candidate(62, pig, EntityType::Pig),
        ];
        assert_eq!(
            world.ecs.get::<&Position>(boat).unwrap().0.x - 0.75,
            f64::from_bits(0x4004_6666_6800_0800)
        );
        let start = DVec3::new(0.5, 64.25, 0.5);
        let end = DVec3::new(2.5, 64.25, 0.5);
        for (id, v5) in [(60, false), (63, true)] {
            spawn(
                &mut world,
                &mut tracker,
                id,
                TrackedKind::Type(EntityType::Arrow),
                [16, 64 * 32 + 8, 16],
                DVec3::ZERO,
                v5,
            );
            let shot = tracker.get(id).unwrap();
            let hit = arrow_entity_hit(&world, shot, start, end, 1, &candidates, None);
            assert_eq!(hit, Some(if v5 { 61 } else { 62 }), "v5 {v5}");
        }
        let face = |x: f64| DVec3::new(x, 64.25, 0.5);
        assert_eq!(
            intercept_distance(true, start, face(2.25)),
            intercept_distance(true, start, face(2.25 + two_to_minus_40)),
        );
        assert!(
            intercept_distance(false, start, face(2.25))
                < intercept_distance(false, start, face(2.25 + two_to_minus_40))
        );
    }

    /// A teleport (`S18`) puts a 1.7.10 item frame where java17's `setPositionAndRotation2` does,
    /// and its `setPosition` builds the box anew from the frame's `setSize(0.5F, 0.5F)`
    /// (`entity/Entity.java:249-257`, `:1589-1611`; no hanging class overrides either), so from
    /// then on arrows and hooks meet the plain 0.5 x 0.5 box, not the `setDirection` plate of its
    /// spawn (as the crosshair and item use do: the same box).
    #[test]
    fn a_teleported_1_7_10_item_frame_has_the_set_position_box() {
        let wall = BlockPos::new(0, 64, 0);
        let mut world = world_with(&[(wall, "stone", 0)]);
        let mut tracker = EntityTracker::new();
        item_frame(&mut world, &mut tracker, wall, true);
        let spawned = collision_bounds(&world, true, candidate(&tracker, 61)).unwrap();
        assert!(
            spawned.min.z > spawned.max.z,
            "the plate's thin axis is inside out"
        );
        // To (3.5, 70, 3.5), in the air: java17's S18 target is `y / 32 + 0.015625`.
        assert!(tracker.apply_teleport_v5(&mut world, 61, [112, 70 * 32, 112], 0.0, 0.0));
        let moved = collision_bounds(&world, true, candidate(&tracker, 61)).unwrap();
        assert_eq!(
            moved,
            crate::app::interact::size_bounding_box(DVec3::new(3.5, 70.015_625, 3.5), 0.5, 0.5)
        );
    }

    /// An item frame on the north face of stone at (0, 64, 0) and arrows flying south beside it
    /// (`BOX frame`, `arrow_frame_at_*`): java17's 9-pixel frame spans x 0.25 to 0.75, its sides
    /// 1/32 in and its thin axis inverted, 1.05 once inflated by `0.3F`; java18's 12-pixel plate
    /// spans x 0.125 to 0.875 (1.175). The arrow at x 1.03125 hits the frame in both versions (a
    /// client's frame accepts the hit and the arrow dies), the one at x 1.09375 flies past the
    /// 1.7.10 frame.
    #[test]
    fn a_1_7_10_arrow_meets_an_item_frame_at_its_1_7_10_box() {
        let wall = BlockPos::new(0, 64, 0);
        for v5 in [false, true] {
            for x in [33, 35] {
                let mut world = world_with(&[(wall, "stone", 0)]);
                let mut tracker = EntityTracker::new();
                item_frame(&mut world, &mut tracker, wall, v5);
                let frame = if v5 {
                    Aabb {
                        min: DVec3::new(0.25, 64.25, -0.046_875),
                        max: DVec3::new(0.75, 64.75, -0.078_125),
                    }
                } else {
                    Aabb {
                        min: DVec3::new(0.125, 64.125, -0.0625),
                        max: DVec3::new(0.875, 64.875, 0.0),
                    }
                };
                assert_eq!(
                    collision_bounds(&world, v5, candidate(&tracker, 61)),
                    Some(frame),
                    "v5 {v5}"
                );
                arrow(
                    &mut world,
                    &mut tracker,
                    [x, 64 * 32 + 16, -48],
                    DVec3::new(0.0, 0.0, 2.0),
                    v5,
                );
                if v5 && x == 35 {
                    assert_eq!(
                        trace(&mut world, &mut tracker, 60, 1),
                        [[
                            [
                                0x3ff1_8000_0000_0000,
                                0x4050_2000_0000_0000,
                                0x3fe0_0000_0000_0000,
                            ],
                            [0, 0xbfa9_9999_a000_0000, 0x3fff_ae14_8000_0000],
                        ]],
                        "the 1.7.10 arrow flies past the frame"
                    );
                } else {
                    tracker.tick_interpolation(&mut world);
                    assert!(
                        tracker.get(60).is_none(),
                        "v5 {v5}, x {x}/32: the frame takes the hit and the arrow is gone"
                    );
                }
            }
        }
    }

    /// A leash knot on (0, 64, 0) and arrows flying south through its column (`BOX knot`,
    /// `arrow_knot_at_*`): java17's knot keeps its `setSize(0.5F, 0.5F)` box, y 64.5 to 65 (64.2 to
    /// 65.3 inflated); java18's constructor box is y 64.375 to 64.875 (64.075 to 65.175) and 3/16
    /// either side of the centre. The arrow at y 64.125 hits only the 1.8.9 knot, the one at y
    /// 65.25 only the 1.7.10 knot (a client's knot accepts the hit and the arrow dies).
    #[test]
    fn a_1_7_10_arrow_meets_a_leash_knot_at_its_set_size_box() {
        // (y in 32nds, its bits, hit in 1.7.10, hit in 1.8.9)
        let cases = [
            (64 * 32 + 4, 0x4050_0800_0000_0000, false, true),
            (65 * 32 + 8, 0x4050_5000_0000_0000, true, false),
        ];
        for v5 in [false, true] {
            for (y, y_bits, hit17, hit18) in cases {
                let mut world = world_with(&[]);
                let mut tracker = EntityTracker::new();
                spawn(
                    &mut world,
                    &mut tracker,
                    61,
                    TrackedKind::Type(EntityType::LeashKnot),
                    [0, 64 * 32, 0],
                    DVec3::ZERO,
                    v5,
                );
                let knot = if v5 {
                    Aabb {
                        min: DVec3::new(0.25, 64.5, 0.25),
                        max: DVec3::new(0.75, 65.0, 0.75),
                    }
                } else {
                    Aabb {
                        min: DVec3::new(0.3125, 64.375, 0.3125),
                        max: DVec3::new(0.6875, 64.875, 0.6875),
                    }
                };
                assert_eq!(
                    collision_bounds(&world, v5, candidate(&tracker, 61)),
                    Some(knot),
                    "v5 {v5}"
                );
                arrow(
                    &mut world,
                    &mut tracker,
                    [16, y, -48],
                    DVec3::new(0.0, 0.0, 2.0),
                    v5,
                );
                if (v5 && hit17) || (!v5 && hit18) {
                    tracker.tick_interpolation(&mut world);
                    assert!(
                        tracker.get(60).is_none(),
                        "v5 {v5}, y {y}/32: the knot takes the hit and the arrow is gone"
                    );
                } else {
                    assert_eq!(
                        trace(&mut world, &mut tracker, 60, 1),
                        [[
                            [0x3fe0_0000_0000_0000, y_bits, 0x3fe0_0000_0000_0000],
                            [0, 0xbfa9_9999_a000_0000, 0x3fff_ae14_8000_0000],
                        ]],
                        "v5 {v5}, y {y}/32: the arrow flies past the knot"
                    );
                }
            }
        }
    }

    /// The fishing hook flying south on the item frame's rim, with stone at (1, 64, 0) behind it
    /// (`hook_frame_side`): java18's hook hits the 12-pixel frame, so no block latches it and it
    /// moves up to the wall; java17's passes the 9-pixel frame, and the block hit latches it in
    /// the ground where it is.
    #[test]
    fn a_1_7_10_hook_passes_an_item_frame_and_latches_on_the_wall_behind_it() {
        let wall = BlockPos::new(0, 64, 0);
        for v5 in [false, true] {
            let mut world =
                world_with(&[(wall, "stone", 0), (BlockPos::new(1, 64, 0), "stone", 0)]);
            let mut tracker = EntityTracker::new();
            item_frame(&mut world, &mut tracker, wall, v5);
            spawn(
                &mut world,
                &mut tracker,
                90,
                TrackedKind::FishingBobber,
                [35, 64 * 32 + 16, -48],
                DVec3::new(0.0, 0.0, 2.0),
                v5,
            );
            let expected = if v5 {
                [
                    [
                        0x3ff1_8000_0000_0000,
                        0x4050_2000_0000_0000,
                        0xbff8_0000_0000_0000,
                    ],
                    [0, 0, 0x4000_0000_0000_0000],
                ]
            } else {
                [
                    [
                        0x3ff1_8000_0000_0000,
                        0x4050_2000_0000_0000,
                        0xbfc0_0000_0000_0000,
                    ],
                    [0, 0xbf94_7ae1_4000_0000, 0],
                ]
            };
            assert_eq!(
                trace(&mut world, &mut tracker, 90, 1),
                [expected],
                "v5 {v5}"
            );
            assert_eq!(tracker.get(90).unwrap().fishing_flight.in_ground, v5);
        }
    }

    /// Shapes the two versions trace alike (`fence_arm_arrow`, `fence_open_side_arrow`,
    /// `carpet_arrow`, `stairs_step_arrow`): a connected fence's arm and its open side, carpet's
    /// sixteenth (1.7.10's zero-height carpet collision box still counts as a box) and a stair's
    /// step.
    #[test]
    fn fences_carpet_and_stairs_trace_alike_in_both_versions() {
        let hit = |x: i32, face: Facing, hit: [f64; 3]| {
            Some(BlockHit {
                pos: BlockPos::new(x, 64, 0),
                face,
                hit_vec: DVec3::new(hit[0], hit[1], hit[2]),
            })
        };
        let cases = [
            (
                vec![
                    (BlockPos::new(0, 64, 0), "fence", 0),
                    (BlockPos::new(1, 64, 0), "fence", 0),
                ],
                [[0.75, 64.5, -0.5], [0.75, 64.5, 1.5]],
                hit(0, Facing::North, [0.75, 64.5, 0.375]),
            ),
            (
                vec![
                    (BlockPos::new(0, 64, 0), "fence", 0),
                    (BlockPos::new(1, 64, 0), "fence", 0),
                ],
                [[0.25, 64.5, -0.5], [0.25, 64.5, 1.5]],
                None,
            ),
            (
                vec![(BlockPos::new(0, 64, 0), "carpet", 0)],
                [[-0.5, 64.03125, 0.5], [1.5, 64.03125, 0.5]],
                hit(0, Facing::West, [0.0, 64.03125, 0.5]),
            ),
            (
                vec![(BlockPos::new(0, 64, 0), "oak_stairs", 0)],
                [[-0.5, 64.75, 0.5], [1.5, 64.75, 0.5]],
                hit(0, Facing::West, [0.5, 64.75, 0.5]),
            ),
        ];
        for (blocks, [start, end], expected) in cases {
            let world = world_with(&blocks);
            let start = DVec3::new(start[0], start[1], start[2]);
            let end = DVec3::new(end[0], end[1], end[2]);
            for v5 in [false, true] {
                assert_eq!(
                    super::super::arrow_block_hit(&world, v5, start, end),
                    expected,
                    "{blocks:?} v5 {v5}"
                );
            }
        }
    }

    /// A snowball on the block edge (`edge_hook`, the same two-argument trace): java18's trace
    /// hits the stone and the snowball makes its eight impact particles; java17's finds nothing.
    #[test]
    fn a_1_7_10_snowball_through_a_block_edge_makes_no_impact() {
        for v5 in [false, true] {
            let mut world = world_with(&[(BlockPos::new(9, 9, 0), "stone", 0)]);
            let mut tracker = EntityTracker::new();
            spawn(
                &mut world,
                &mut tracker,
                12,
                TrackedKind::Type(EntityType::Snowball),
                [336, 336, 16],
                DVec3::new(-1.0, -1.0, 0.0),
                v5,
            );
            tracker.tick_interpolation(&mut world);
            let impacts = tracker
                .take_particle_events()
                .iter()
                .filter(|event| event.particle_id == SNOWBALL)
                .count();
            assert_eq!(impacts, if v5 { 0 } else { 8 }, "v5 {v5}");
        }
    }

    /// java17 `EntityEgg.onImpact:53-56`: eight motionless `snowballpoof` particles and no random
    /// draw; java18 `:57-62`: eight egg `ITEM_CRACK` with three random speeds each.
    #[test]
    fn a_1_7_10_egg_impact_makes_eight_still_snowball_particles() {
        for v5 in [false, true] {
            let mut world = world_with(&[(BlockPos::new(1, 64, 0), "stone", 0)]);
            let mut tracker = EntityTracker::new();
            spawn(
                &mut world,
                &mut tracker,
                12,
                TrackedKind::Type(EntityType::ThrownEgg),
                [16, 64 * 32 + 16, 16],
                DVec3::new(1.0, 0.0, 0.0),
                v5,
            );
            let seed = 0x00e9_9eed;
            tracker.by_network_id.get_mut(&12).unwrap().particle_random =
                mc_math::JavaRandom::new(seed);
            tracker.tick_interpolation(&mut world);
            let events = tracker.take_particle_events();
            assert_eq!(events.len(), 8, "v5 {v5}");
            let mut fresh = mc_math::JavaRandom::new(seed);
            if v5 {
                assert!(events.iter().all(|event| event.particle_id == SNOWBALL
                    && event.velocity == DVec3::ZERO
                    && event.position == DVec3::new(0.5, 64.5, 0.5)));
                assert_eq!(
                    tracker
                        .by_network_id
                        .get_mut(&12)
                        .unwrap()
                        .particle_random
                        .next_f32(),
                    fresh.next_f32(),
                    "no draw"
                );
            } else {
                assert!(events.iter().all(|event| event.particle_id == ITEM_CRACK));
            }
        }
    }

    /// A 1.7.10 arrow flies through the horse of a floating text (age -1700000), whose inflated
    /// box is inside out (`EntityArrow.java:240`); it bounces off a horse of an ordinary age.
    #[test]
    fn a_1_7_10_arrow_flies_through_a_floating_texts_horse() {
        let vx = |age: i32| {
            let mut world = world_with(&[]);
            let mut tracker = EntityTracker::new();
            tracker.spawn(
                &mut world,
                41,
                TrackedKind::Type(EntityType::EntityHorse),
                None,
                [64, 100 * 32, 16],
                0.0,
                0.0,
                DVec3::ZERO,
                Metadata::new(),
            );
            assert!(tracker.init_v5(&world, 41, Some(age)));
            let horse = tracker.by_network_id.get_mut(&41).unwrap();
            super::super::tracker_v5::refresh_living_dimensions_v5(&world, horse);
            let y = if age < -24_000 { 70 } else { 100 };
            arrow(
                &mut world,
                &mut tracker,
                [0, y * 32 + 16, 16],
                DVec3::new(1.0, 0.0, 0.0),
                true,
            );
            for _ in 0..3 {
                tracker.tick_interpolation(&mut world);
            }
            let entity = tracker.get(60).expect("the arrow").entity;
            let velocity = world.ecs.get::<&Velocity>(entity).unwrap().0;
            velocity.x
        };
        assert!(vx(-1_700_000) > 0.9, "it flies on");
        assert!(vx(0) < 0.0, "the control bounces");
    }

    /// A 1.7.10 arrow meets an entity's own box, `entity1.boundingBox` (java17
    /// `entity/projectile/EntityArrow.java:240`). A baby cow that took its baby size at the end of
    /// its first tick keeps its spawn box's min corner (`Entity.setSize`, `entity/Entity.java:
    /// 196-213`): x 0.55 to 1.0 around a position still at x 1, until its next move. An arrow at
    /// x 0.375 that reaches it first in the next tick hits that box (a cow refuses the damage on a
    /// client, so the arrow bounces back), where the box centred on the position would let it
    /// pass. 1.8.9 sizes a baby at its spawn, centred, and its arrow passes.
    #[test]
    fn a_1_7_10_arrow_meets_a_resized_mobs_kept_box() {
        let vz = |v5: bool| {
            let floor: Vec<_> = (-1..3)
                .flat_map(|x| (-1..4).map(move |z| (BlockPos::new(x, 63, z), "stone", 0)))
                .collect();
            let mut world = world_with(&floor);
            let mut tracker = EntityTracker::new();
            // The arrow is first in the tick's order, so it sweeps the cow before the cow moves.
            arrow(
                &mut world,
                &mut tracker,
                [12, 64 * 32 + 8, 0],
                DVec3::new(0.0, 0.0, 1.0),
                v5,
            );
            let mut metadata = Metadata::new();
            if !v5 {
                metadata.set(12, mc_world::entity::MetadataValue::Byte(-1));
            }
            tracker.spawn(
                &mut world,
                41,
                TrackedKind::Type(EntityType::Cow),
                None,
                [32, 64 * 32, 64],
                0.0,
                0.0,
                DVec3::ZERO,
                metadata,
            );
            if v5 {
                assert!(tracker.init_v5(&world, 41, Some(-24_000)));
            }
            // The arrow flies to z 1, short of the cow's adult box; the cow takes its baby size.
            tracker.tick_interpolation(&mut world);
            // The arrow reaches the cow.
            tracker.tick_interpolation(&mut world);
            let entity = tracker.get(60).expect("the arrow").entity;
            world
                .ecs
                .get::<&Velocity>(entity)
                .map(|velocity| velocity.0.z)
                .unwrap()
        };
        assert!(vz(true) < 0.0, "1.7.10: the kept box stops the arrow");
        assert!(vz(false) > 0.0, "1.8.9: the centred baby box lets it pass");
    }
}
