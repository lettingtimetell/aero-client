//! 1.7.10 rules of the entities the client moves itself, where they are not 1.8.9's (the boat's
//! are [`super::boat_v5`]'s). Each applies to a 1.7.10 connection's entity only.
//!
//! * `posY`: a dropped item, XP orb, primed TNT, falling block, minecart, boat and ender crystal
//!   stand half their height (`yOffset`) above their box bottom in 1.7.10 (java17
//!   `Entity.moveEntity`, `entity/Entity.java:696`), and the client's own block lookups and void
//!   check read that `posY` ([`pos_y`]).
//! * An arrow in water keeps `0.8F` of its motion a tick (java17 `EntityArrow.onUpdate`,
//!   `entity/projectile/EntityArrow.java:425`), not 1.8.9's `0.6F` (java18 `:441`).
//! * A dropped item is pushed by flowing water once a tick: java17 `EntityItem.onUpdate`
//!   (`entity/item/EntityItem.java:70-132`) reaches its `handleWaterMovement` only through
//!   `Entity.onEntityUpdate`, where java18 calls it a second time after the drag (`:143`); and
//!   the java17 override only pushes, latching no `inWater` and making no splash (`:205-208`;
//!   java18 `:248-264`).
//! * A falling block removes its source block on the server only (java17
//!   `EntityFallingBlock.onUpdate`, `entity/item/EntityFallingBlock.java:96-110`); java18 removes
//!   it on the client's first tick too (`:94-105`).
//! * java17's boxes are not re-ordered after a negative `expand` or a `contract`
//!   (`util/AxisAlignedBB.java:13-26`, `:81-90`, `:260-269`), so the water probe of
//!   `Entity.handleWaterMovement` and the lava probe of `handleLavaMovement` of anything shorter
//!   than their insets are turned inside out and scan from above the box's own top, or nothing
//!   ([`water_probe`], [`is_in_lava_v5`]); java18's constructor re-orders them. The water probe
//!   is every entity's under 0.802 high but a dropped item's and an XP orb's, which probe their
//!   whole box (`entity/item/EntityItem.java:205-208`, `EntityXPOrb.java:154-157`): arrows, the
//!   boat, the fishing hook, throwables, small fireballs, wither skulls, eyes of ender, rockets
//!   and short mobs. The lava probe is what an item or an orb takes lava damage by.

use mc_data::{EntityType, Material};
use mc_math::Aabb;
use mc_physics::fluid::is_material_in_bb;
use mc_world::World;

use super::tracker_v5::y_offset_v5;
use super::{entity_bounding_box, TrackedEntity};

/// The motion an arrow in water keeps each tick in 1.7.10.
pub(super) const ARROW_WATER_DRAG_V5: f32 = 0.8;

/// java17 `AxisAlignedBB.expand(x, y, z)`: the sides moved out by the amounts and **not**
/// re-ordered, so a negative amount past half the box's size leaves `min` above `max`
/// (`util/AxisAlignedBB.java:81-90`; `getBoundingBox` assigns the six values as given, `:13-26`).
/// A world scan over such a box runs from `floor(min)` to `floor(max + 1)` exclusive, which is not
/// the range of the re-ordered box [`Aabb::expand`] gives.
pub(super) fn expand_v5(bb: &Aabb, x: f64, y: f64, z: f64) -> Aabb {
    bb.expand_as_given(x, y, z)
}

/// java17 `AxisAlignedBB.contract(x, y, z)`, not re-ordered either (`util/AxisAlignedBB.java:260-
/// 269`).
pub(super) fn contract_v5(bb: &Aabb, x: f64, y: f64, z: f64) -> Aabb {
    Aabb {
        min: mc_math::DVec3::new(bb.min.x + x, bb.min.y + y, bb.min.z + z),
        max: mc_math::DVec3::new(bb.max.x - x, bb.max.y - y, bb.max.z - z),
    }
}

/// java17 `Entity.handleWaterMovement`'s probe box (`entity/Entity.java:928`):
/// `boundingBox.expand(0.0D, -0.4000000059604645D, 0.0D).contract(0.001D, 0.001D, 0.001D)`.
pub(super) fn water_probe(bb: &Aabb) -> Aabb {
    contract_v5(
        &expand_v5(bb, 0.0, -0.400_000_005_960_464_5, 0.0),
        0.001,
        0.001,
        0.001,
    )
}

/// java17 `Entity.handleLavaMovement` for the box `bb` (`entity/Entity.java:1002-1005`): lava in
/// `boundingBox.expand(-0.10000000149011612D, -0.4000000059604645D, -0.10000000149011612D)`, not
/// re-ordered.
pub(super) fn is_in_lava_v5(world: &World, bb: &Aabb) -> bool {
    let probe = expand_v5(
        bb,
        -0.100_000_001_490_116_12,
        -0.400_000_005_960_464_5,
        -0.100_000_001_490_116_12,
    );
    is_material_in_bb(world, &probe, Material::Lava)
}

/// `Entity.inWater` as `Entity.handleWaterMovement` latches it for a 1.7.10 connection's entity:
/// [`water_probe`] of its box meets water. `None` for a 1.8.9 connection's entity, and for a
/// dropped item and an XP orb, whose overrides probe their whole box (`entity/item/
/// EntityItem.java:205-208`, `EntityXPOrb.java:154-157`), which no `expand` turns.
pub(super) fn in_water(world: &World, tracked: &TrackedEntity) -> Option<bool> {
    tracked.v5.as_ref()?;
    if matches!(
        tracked.kind.entity_type(),
        Some(EntityType::Item | EntityType::XPOrb)
    ) {
        return None;
    }
    let probe = water_probe(&entity_bounding_box(world, tracked));
    Some(is_material_in_bb(world, &probe, Material::Water))
}

/// `Entity.posY` of `tracked` whose box bottom is `box_bottom`: the box bottom plus the 1.7.10
/// `yOffset` for a 1.7.10 connection's entity (`posY = minY + yOffset - yOffset2`, `yOffset2`
/// being 0 for every entity but the local player), the box bottom itself for a 1.8.9 one. A boat
/// keeps the `posY` its last `setPosition` gave it ([`super::boat_v5`]).
pub(super) fn pos_y(tracked: &TrackedEntity, box_bottom: f64) -> f64 {
    if tracked.v5.is_some() {
        let kept = tracked
            .boat
            .and_then(|boat| super::boat_v5::pos_y(&boat, box_bottom));
        kept.unwrap_or_else(|| box_bottom + y_offset_v5(tracked.kind))
    } else {
        box_bottom
    }
}

#[cfg(test)]
mod tests {
    use mc_data::{block_by_name, BlockState, EntityType};
    use mc_math::{BlockPos, DVec3};
    use mc_world::entity::{Metadata, Position, Velocity};
    use mc_world::World;

    use super::super::{EntityTracker, TrackedKind};
    use super::*;
    use crate::sync::players::PlayerList;

    fn block(name: &str, meta: u8) -> BlockState {
        BlockState::new(block_by_name(name).expect(name), meta)
    }

    fn world_with(blocks: &[(BlockPos, BlockState)]) -> World {
        let mut world = World::new();
        world.load_empty_chunk(BlockPos::new(0, 0, 0).chunk_pos());
        for &(pos, state) in blocks {
            world.set_block(pos, state);
        }
        world
    }

    /// `kind` spawned as id 1 at the fixed-point `server_pos` with `motion`, made a 1.7.10
    /// connection's entity when `v5`.
    fn spawn(
        world: &mut World,
        tracker: &mut EntityTracker,
        kind: EntityType,
        server_pos: [i32; 3],
        motion: DVec3,
        v5: bool,
    ) -> mc_world::Entity {
        let entity = tracker.spawn(
            world,
            1,
            TrackedKind::Type(kind),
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
        entity
    }

    fn velocity(world: &World, entity: mc_world::Entity) -> DVec3 {
        world
            .ecs
            .get::<&Velocity>(entity)
            .map(|velocity| velocity.0)
            .unwrap()
    }

    #[test]
    fn pos_y_is_the_box_bottom_plus_the_1_7_10_y_offset() {
        for (kind, y_offset) in [
            (EntityType::Item, f64::from(0.125_f32)),
            (EntityType::Boat, f64::from(0.3_f32)),
            (EntityType::EnderCrystal, 1.0),
            (EntityType::Arrow, 0.0),
        ] {
            for v5 in [false, true] {
                let mut world = World::new();
                let mut tracker = EntityTracker::new();
                spawn(&mut world, &mut tracker, kind, [0; 3], DVec3::ZERO, v5);
                let want = if v5 { 10.0 + y_offset } else { 10.0 };
                assert_eq!(
                    pos_y(tracker.get(1).unwrap(), 10.0),
                    want,
                    "{kind:?} v5 {v5}"
                );
            }
        }
    }

    /// java17 `EntityArrow.java:425`: `0.8F` in water; java18 `:441`: `0.6F`.
    #[test]
    fn a_1_7_10_arrow_in_water_keeps_eight_tenths_of_its_motion() {
        let drag = |v5: bool| {
            let water: Vec<_> = (0..4)
                .map(|x| (BlockPos::new(x, 64, 0), block("water", 0)))
                .collect();
            let mut world = world_with(&water);
            let mut tracker = EntityTracker::new();
            let arrow = spawn(
                &mut world,
                &mut tracker,
                EntityType::Arrow,
                [16, 64 * 32 + 8, 16],
                DVec3::new(0.1, 0.0, 0.0),
                v5,
            );
            tracker.tick_interpolation(&mut world);
            velocity(&world, arrow).x
        };
        assert_eq!(drag(true), 0.1 * f64::from(0.8_f32));
        assert_eq!(drag(false), 0.1 * f64::from(0.6_f32));
    }

    /// java17's water probe (`Entity.handleWaterMovement`, `entity/Entity.java:928`:
    /// `boundingBox.expand(0, -0.4, 0).contract(0.001)`, neither re-ordered) is inside out for an
    /// arrow (0.5 high): from box bottom `b` it scans the cells from `floor(b + 0.401)` up to, not
    /// including, `floor(b + 1.099)`, none when `b`'s fraction is in [0.599, 0.901). An arrow at
    /// 64.75 over a water block is therefore dry in 1.7.10 and keeps its air drag, `0.99F`
    /// (`entity/projectile/EntityArrow.java:414-435`), where java18's re-ordered probe reaches the
    /// water and takes `0.6F`.
    #[test]
    fn a_1_7_10_arrow_probes_water_from_above_its_top() {
        let drag = |v5: bool| {
            let water: Vec<_> = (0..4)
                .map(|x| (BlockPos::new(x, 64, 0), block("water", 0)))
                .collect();
            let mut world = world_with(&water);
            let mut tracker = EntityTracker::new();
            let arrow = spawn(
                &mut world,
                &mut tracker,
                EntityType::Arrow,
                [16, 64 * 32 + 24, 16],
                DVec3::new(0.1, 0.0, 0.0),
                v5,
            );
            tracker.tick_interpolation(&mut world);
            velocity(&world, arrow).x
        };
        assert_eq!(drag(true), 0.1 * f64::from(0.99_f32));
        assert_eq!(drag(false), 0.1 * f64::from(0.6_f32));
    }

    /// The same inside-out probe for a 1.7.10 boat (0.6 high) at box bottom 64.6875 scans no
    /// cell, so the current in the water under it pushes it nothing, where java18's re-ordered
    /// probe reaches the water and pushes the coasting boat `0.014` along the current
    /// (`World.handleMaterialAcceleration`).
    #[test]
    fn a_1_7_10_boat_probes_water_from_above_its_top() {
        let drift = |v5: bool| {
            let mut world = world_with(&[
                (BlockPos::new(8, 64, 8), block("water", 0)),
                // A shallower east neighbour gives the source a +X current.
                (BlockPos::new(9, 64, 8), block("flowing_water", 1)),
            ]);
            let mut tracker = EntityTracker::new();
            let boat = spawn(
                &mut world,
                &mut tracker,
                EntityType::Boat,
                [8 * 32, 64 * 32 + 22, 8 * 32],
                DVec3::ZERO,
                v5,
            );
            tracker.tick_interpolation(&mut world);
            world
                .ecs
                .get::<&Position>(boat)
                .map(|position| position.0.x)
                .unwrap()
        };
        assert_eq!(drift(true), 8.0);
        assert_eq!(drift(false), 8.0 + 0.014);
    }

    /// java17 `EntityItem.onUpdate` pushes a dropped item along a current once a tick, before
    /// gravity; java18 pushes it again after the drag (`:143`).
    #[test]
    fn a_1_7_10_item_is_pushed_by_a_current_once_a_tick() {
        let push = |v5: bool| {
            let mut world = world_with(&[
                (BlockPos::new(0, 64, 0), block("water", 0)),
                // A shallower east neighbour gives the source a +X current.
                (BlockPos::new(1, 64, 0), block("flowing_water", 1)),
            ]);
            let mut tracker = EntityTracker::new();
            let item = spawn(
                &mut world,
                &mut tracker,
                EntityType::Item,
                [0, 64 * 32, 0],
                DVec3::ZERO,
                v5,
            );
            tracker.tick_interpolation(&mut world);
            velocity(&world, item).x
        };
        let once = 0.014 * f64::from(0.98_f32);
        assert_eq!(push(true), once);
        assert_eq!(push(false), once + 0.014, "1.8.9's second push");
    }

    /// java17 `EntityFallingBlock.onUpdate:96-110` removes the source block only on the server;
    /// java18 `:94-105` also on the client's first tick.
    #[test]
    fn a_1_7_10_falling_block_leaves_its_source_to_the_server() {
        let source = BlockPos::new(0, 64, 0);
        let sand = block("sand", 0);
        let after = |v5: bool| {
            let mut world = world_with(&[(source, sand)]);
            let mut tracker = EntityTracker::new();
            let falling = spawn(
                &mut world,
                &mut tracker,
                EntityType::FallingSand,
                [0, 64 * 32, 0],
                DVec3::ZERO,
                v5,
            );
            world
                .ecs
                .insert_one(
                    falling,
                    crate::app::entrender::ObjectData(sand.to_java_state_id()),
                )
                .unwrap();
            tracker.tick_interpolation(&mut world);
            world.block_at(source)
        };
        assert_eq!(after(true), sand);
        assert_eq!(after(false), BlockState::AIR);
    }

    /// java17 `EntityXPOrb.onUpdate:90` looks for lava at `floor(posY)`, a quarter block above the
    /// orb's box bottom: an orb whose box starts just under a lava block is thrown up.
    #[test]
    fn a_1_7_10_xp_orb_finds_lava_at_its_pos_y() {
        let rise = |v5: bool| {
            let mut world = world_with(&[(BlockPos::new(0, 64, 0), block("lava", 0))]);
            let mut tracker = EntityTracker::new();
            // Box bottom 63.8125: posY 64.0625 in 1.7.10.
            let orb = spawn(
                &mut world,
                &mut tracker,
                EntityType::XPOrb,
                [8, 2042, 8],
                DVec3::ZERO,
                v5,
            );
            // The lava a 1.8.9 orb's box reaches takes 4 + 1 of its 5 health and removes it after
            // this tick; more health keeps it to show where it looked.
            tracker.by_network_id.get_mut(&1).unwrap().xp_orb_health = 100;
            tracker.tick_interpolation(&mut world);
            velocity(&world, orb).y
        };
        assert_eq!(
            rise(true),
            0.200_000_002_980_232_24 * 0.980_000_019_073_486_3,
            "the lava impulse, then the drag"
        );
        assert!(rise(false) < 0.0, "1.8.9 looks at the air block below");
    }

    /// java17's lava test (`Entity.handleLavaMovement`, `entity/Entity.java:1002-1005`:
    /// `boundingBox.expand(-0.1, -0.4, -0.1)`, not re-ordered) is inside out for an item (0.25
    /// high) and an XP orb (0.5 high): it scans the cells from `floor(b + 0.4)` up to, not
    /// including, `floor(b + 0.85)` for an item and `floor(b + 1.1)` for an orb, so an item whose
    /// box bottom's fraction is outside [0.15, 0.6) and an orb whose fraction is in [0.6, 0.9)
    /// find no lava and take no lava damage from it. Each still takes the fire test's point a
    /// tick (`moveEntity`) and lasts five ticks there, not one as in 1.8.9 (4 + 1).
    #[test]
    fn a_1_7_10_item_or_orb_finds_lava_by_its_inside_out_box() {
        let health = |kind: EntityType, y: i32, v5: bool| {
            let mut world = world_with(&[
                (BlockPos::new(0, 63, 0), block("stone", 0)),
                (BlockPos::new(0, 64, 0), block("lava", 0)),
            ]);
            let mut tracker = EntityTracker::new();
            spawn(&mut world, &mut tracker, kind, [16, y, 16], DVec3::ZERO, v5);
            tracker.tick_interpolation(&mut world);
            tracker.get(1).map(|tracked| match kind {
                EntityType::Item => tracked.dropped_item_health,
                _ => tracked.xp_orb_health,
            })
        };
        // An item on the lava block's floor (fraction 0), an orb at 64.75 (fraction 0.75).
        for (kind, y) in [
            (EntityType::Item, 64 * 32),
            (EntityType::XPOrb, 64 * 32 + 24),
        ] {
            assert_eq!(
                health(kind, y, true),
                Some(4),
                "{kind:?}: the fire test only"
            );
            assert_eq!(
                health(kind, y, false),
                None,
                "{kind:?}: 1.8.9, lava and fire"
            );
        }
        // A quarter block up, both find the lava in 1.7.10 too.
        for kind in [EntityType::Item, EntityType::XPOrb] {
            assert_eq!(health(kind, 64 * 32 + 8, true), None, "{kind:?}");
        }
    }

    /// java17 `EntityEnderCrystal.onUpdate:49-57` lights `floor(posY)`, a block above the
    /// crystal's box bottom.
    #[test]
    fn a_1_7_10_ender_crystal_lights_the_block_at_its_pos_y() {
        let fire = block("fire", 0);
        let lit = |v5: bool| {
            let mut world = world_with(&[]);
            let mut tracker = EntityTracker::new();
            // Box bottom 63.5.
            spawn(
                &mut world,
                &mut tracker,
                EntityType::EnderCrystal,
                [16, 63 * 32 + 16, 16],
                DVec3::ZERO,
                v5,
            );
            tracker.tick_interpolation_with_local_player_in_dimension(
                &mut world,
                None,
                &PlayerList::new(),
                1,
            );
            (
                world.block_at(BlockPos::new(0, 64, 0)) == fire,
                world.block_at(BlockPos::new(0, 63, 0)) == fire,
            )
        };
        assert_eq!(lit(true), (true, false));
        assert_eq!(lit(false), (false, true));
    }
}
