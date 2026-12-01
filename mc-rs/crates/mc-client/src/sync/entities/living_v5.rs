//! Remote living entities between packets on a 1.7.10 client.
//!
//! java17 `EntityLivingBase.onLivingUpdate` (`entity/EntityLivingBase.java:1675-1780`) ends in
//! `moveEntityWithHeading` (`:1770`, body `:1345-1487`) with no server-world gate, so a 1.7.10
//! client moves every remote mob itself between packets: after the packet ease it applies the
//! mob's `S12` motion against the blocks, with gravity, friction, water, lava and ladders (java18
//! gates all of that with `isServerWorld()`, `EntityLivingBase.java:1604`, so a 1.8.9 client
//! only decays the motion). A mob's AI runs only on the server (java17 `:1725`), so on a client
//! `moveStrafing` and `moveForward` stay 0 (`moveFlying` adds nothing) and `isJumping` stays
//! false. That moves the mob's box between packets, and with it what the player's picks, attacks
//! and uses hit.
//!
//! The rules, in java17's order, for a 1.7.10 connection's remote living entity other than a
//! player (`EntityOtherPlayerMP` has its own `onLivingUpdate`) and the dragon (its own too):
//!
//! * the base tick's `handleWaterMovement` pushes the motion along a current
//!   (`entity/Entity.java:367`, `World.handleMaterialAcceleration`, `world/World.java:2084-2135`;
//!   `isPushedByWater()` is true for everything but a flying player, `Entity.java:2030-2033`);
//! * a wither's motion Y keeps `0.6000000238418579` before the living update, a falling blaze's
//!   `0.6` (`boss/EntityWither.java:114`, `monster/EntityBlaze.java:84-87`);
//! * `motion *= 0.98` unless the packet ease ran, then each axis below `0.005` is zeroed
//!   (`EntityLivingBase.java:1682-1714`);
//! * the travel: in water `x0.800000011920929`, `-0.02` and the ledge hop; in lava (a magma
//!   cube's `handleLavaMovement` is false, `monster/EntityMagmaCube.java:118-121`) `x0.5`,
//!   `-0.02` and the hop; on land the ladder clamp, the move, the `0.2` climb, gravity `0.08`
//!   (`-0.1` or `0` over a column the client has not received), `x0.9800000190734863` on Y and
//!   the ground friction sampled before the move on X and Z (`:1349-1473`);
//! * the move (`Entity.moveEntity`, `Entity.java:457-806`): a web met last move slows it
//!   (`:474-483`); the 1.7.10 sweep with the entity's step, 0.5 for a living one
//!   (`EntityLivingBase.java:124`), 1.0 for an enderman (`monster/EntityEnderman.java:38`); then
//!   `EntityLivingBase.updateFallState` looks for water again when the mob was not in water
//!   (`EntityLivingBase.java:147-176`: push, splash, `inWater`); the blocked axes' motion is
//!   zeroed; webs and soul sand act (`Entity.java:767`, `:813-847`), except that a spider or a
//!   wither ignores webs (`setInWeb` is empty: `monster/EntitySpider.java:134`,
//!   `boss/EntityWither.java:375`);
//! * a spider climbs while its watched climbing bit is set (`monster/EntitySpider.java:129-132`),
//!   a horse never (`passive/EntityHorse.java:1652-1655`), anything else on a ladder or vine at
//!   its feet (`EntityLivingBase.java:965-972`);
//! * the classes with their own travel: a squid only moves by its motion
//!   (`passive/EntitySquid.java:161-164`) and its `isInWater()` is a probe that pushes it along a
//!   current (`:82-85`), asked once more after the travel (`:107`); a ghast flies
//!   (`entity/EntityFlying.java:19-73`: no gravity, the friction on all three axes, no second
//!   water probe); a horse ridden by a living entity and saddled moves only on the server
//!   (`passive/EntityHorse.java:1183-1257`), its jump included (no client sets its jump power);
//! * a chicken's falling motion keeps `0.6` after the living update
//!   (`passive/EntityChicken.java:84-87`), and a bat after its whole update keeps
//!   `0.6000000238418579` of its fall or, hanging, snaps its `posY` but not its box
//!   (`passive/EntityBat.java:95-108`);
//! * an enderman that is wet or burning tries one random teleport every client tick
//!   (`monster/EntityEnderman.java:199-205`), and only indirect damage (an arrow) makes it try
//!   more (`:391-420`, 64 tries); in-wall, void and drowning damage do not;
//! * a snow golem lays snow layers at its feet into the client's own world
//!   (`monster/EntitySnowman.java:50-77`, [`lay_snow`]).
//!
//! java17's boxes are not re-ordered after a negative `expand` (`util/AxisAlignedBB.java:13-26`,
//! `:81-90`), so the water and lava probes of a mob shorter than their insets scan from above the
//! box's own top ([`expand_v5`], as for every 1.7.10 entity); 1.8.9 re-orders them.
//!
//! A rider's update starts from rest: java17 `Entity.updateRidden` (`entity/Entity.java:1465-
//! 1476`) zeroes its motion and then runs the whole update, travel included, before its vehicle
//! seats it with `setPosition` (the tracker's rider pass), so only the motion and flags its
//! travel leaves outlast the tick. Not modelled, being sounds or silent on a client: the step and
//! swim sounds (and the swim sound's two random draws), a mob's step lighting redstone ore, its
//! fall distance, and an enderman's client-side screaming flag.

use mc_data::{BlockId, BlockState, EntityType, Material};
use mc_math::{floor_f64, Aabb, BlockPos, DVec3};
use mc_physics::fluid::material_acceleration_vel;
use mc_physics::v5::collision::{collision_boxes, is_any_liquid};
use mc_physics::EntityCollisionCandidate;
use mc_render::sky::{ColumnEnvironment, WorldColumns};
use mc_world::entity::{Position, Velocity};
use mc_world::World;

use super::simulated_v5::{expand_v5, is_in_lava_v5, water_probe};
use super::{
    collide_with_blocks, current_position, entity_bounding_box, is_wet, position_from_entity_aabb,
    queue_enderman_portal_plume, queue_enderman_teleport_burst, queue_water_entry_particles,
    take_web, EntityParticleEvent, TrackedEntity,
};

/// java17: `EntityLivingBase`'s step height (`entity/EntityLivingBase.java:124`).
const STEP: f32 = mc_physics::v5::STEP_HEIGHT;
/// java17: `EntityEnderman`'s step height (`entity/monster/EntityEnderman.java:38`).
const ENDERMAN_STEP: f32 = 1.0;
/// `minecraft:ladder` and `minecraft:vine` (the same ids in a 1.7.10 world).
const LADDER: u16 = 65;
const VINE: u16 = 106;
/// `minecraft:snow_layer`, `minecraft:ice` and `minecraft:packed_ice` (the same ids in a 1.7.10
/// world).
const SNOW_LAYER: u16 = 78;
const ICE: u16 = 79;
const PACKED_ICE: u16 = 174;

/// The box a 1.7.10 living entity keeps, with the position and size it was kept at.
///
/// java17 keeps an entity's box across ticks: `moveEntity` offsets it and derives the position
/// from it (`entity/Entity.java:567-598`, `:695-697`), and only `setPosition` builds a new one
/// (`:249-257`: the spawn, the packet ease, a teleport). So a mob sliding between packets carries
/// its box edges' own rounding and stands at their midpoint; a hanging bat, whose `posY` alone is
/// snapped (`passive/EntityBat.java:99-103`), stands above its box; and `setSize` keeps the box's
/// min corner (`:196-213`; it re-centres only on a server), so a resized mob's next move takes
/// its position from an off-centre box. The record applies while the entity is still at that
/// position and no ease has run since.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct MovedBox {
    bb: Aabb,
    size: (f32, f32),
    at: DVec3,
}

/// The kept box of `tracked` standing at `position` ([`MovedBox`]), if it still applies: the box
/// as kept, or, after a resize, java17 `Entity.setSize`'s (`entity/Entity.java:196-213`): the same
/// min corner with the new width and height. A slime's or magma cube's resize is left centred:
/// its first one starts from the random size its constructor rolls (`1 << rand.nextInt(3)`,
/// `monster/EntitySlime.java`), which the client cannot know.
pub(super) fn kept_box(tracked: &TrackedEntity, position: DVec3) -> Option<Aabb> {
    let moved = tracked.v5.as_ref()?.moved_box?;
    if moved.at != position {
        return None;
    }
    let (width, height) = tracked.dimensions();
    if moved.size == (width, height) {
        return Some(moved.bb);
    }
    if matches!(
        tracked.kind.entity_type(),
        Some(EntityType::Slime | EntityType::LavaSlime)
    ) {
        return None;
    }
    let min = moved.bb.min;
    Some(Aabb {
        min,
        max: DVec3::new(
            min.x + f64::from(width),
            min.y + f64::from(height),
            min.z + f64::from(width),
        ),
    })
}

/// Records the box `setPosition` built for a freshly spawned 1.7.10 remote mob, so that a resize
/// before its first move keeps that box's min corner ([`kept_box`]). Nothing for anything else.
pub(super) fn keep_spawn_box(world: &World, tracked: &mut TrackedEntity) {
    if remote_mob_v5(tracked).is_none() {
        return;
    }
    let bb = entity_bounding_box(world, tracked);
    let at = current_position(world, tracked);
    keep(world, tracked, bb, at);
}

/// The type of `tracked` when it is a 1.7.10 connection's remote mob: a living entity other than
/// a player and the dragon. Only these take the rules above.
fn remote_mob_v5(tracked: &TrackedEntity) -> Option<EntityType> {
    tracked.v5.as_ref()?;
    let entity_type = tracked.kind.entity_type()?;
    (entity_type.is_living() && entity_type != EntityType::EnderDragon).then_some(entity_type)
}

/// The base tick's `handleWaterMovement` push (`entity/Entity.java:367`) for a 1.7.10 remote mob
/// in water: `0.014` along the current it meets (nothing in still water).
pub(super) fn push_by_current(world: &World, tracked: &TrackedEntity) {
    if !tracked.in_water || remote_mob_v5(tracked).is_none() {
        return;
    }
    let probe = water_probe(&entity_bounding_box(world, tracked));
    if let Ok(mut velocity) = world.ecs.get::<&mut Velocity>(tracked.entity) {
        material_acceleration_vel(world, &probe, Material::Water, false, &mut velocity.0);
    }
}

/// java17 `EntitySquid.isInWater()` (`passive/EntitySquid.java:82-85`):
/// `handleMaterialAcceleration` over the box shrunk by `0.6000000238418579` at the top and
/// bottom, which (a squid being 0.95 high) runs from above its own top; the call pushes the
/// squid along a current. `motion` is the motion it pushes.
fn squid_probe(world: &World, bb: &Aabb, motion: &mut DVec3) -> bool {
    let probe = expand_v5(bb, 0.0, -0.600_000_023_841_857_9, 0.0);
    material_acceleration_vel(world, &probe, Material::Water, false, motion)
}

/// `EntitySquid.isInWater()` as `EntityWaterMob.onEntityUpdate` asks it for the air: a 1.7.10
/// squid's own probe, which pushes it ([`squid_probe`]); `None` for every other entity, which
/// keeps the shared probe.
pub(super) fn squid_is_in_water(world: &World, tracked: &TrackedEntity) -> Option<bool> {
    if remote_mob_v5(tracked) != Some(EntityType::Squid) {
        return None;
    }
    let bb = entity_bounding_box(world, tracked);
    let mut velocity = world.ecs.get::<&mut Velocity>(tracked.entity).ok()?;
    Some(squid_probe(world, &bb, &mut velocity.0))
}

/// One 1.7.10 remote mob's living update after the packet ease: java17
/// `EntityLivingBase.onLivingUpdate` from the motion decay through the travel, with the class
/// rules around it (module docs). `interpolating` is whether the ease ran this tick, `obstacles`
/// are the boats a move meets ([`super::boat_boxes`]). Returns false for every entity these rules
/// are not for, which keeps the shared path.
pub(super) fn advance_living_motion(
    world: &mut World,
    tracked: &mut TrackedEntity,
    interpolating: bool,
    obstacles: &[EntityCollisionCandidate],
    particle_events: &mut Vec<EntityParticleEvent>,
) -> bool {
    let Some(entity_type) = remote_mob_v5(tracked) else {
        return false;
    };
    let Some(mut motion) = world.ecs.get::<&Velocity>(tracked.entity).ok().map(|v| v.0) else {
        return true;
    };

    // Before `super.onLivingUpdate()`.
    match entity_type {
        EntityType::WitherBoss => motion.y *= 0.600_000_023_841_857_9,
        EntityType::Blaze if !tracked.on_ground && motion.y < 0.0 => motion.y *= 0.6,
        _ => {}
    }

    // java17 `EntityLivingBase.java:1694-1714`.
    if !interpolating {
        motion *= 0.98;
    }
    if motion.x.abs() < 0.005 {
        motion.x = 0.0;
    }
    if motion.y.abs() < 0.005 {
        motion.y = 0.0;
    }
    if motion.z.abs() < 0.005 {
        motion.z = 0.0;
    }

    if interpolating {
        // The ease placed the entity with `setPosition`, which builds a new box.
        if let Some(v5) = tracked.v5.as_mut() {
            v5.moved_box = None;
        }
    }
    match entity_type {
        EntityType::Squid => travel_squid(world, tracked, &mut motion, obstacles, particle_events),
        EntityType::Ghast => travel_flying(world, tracked, &mut motion, obstacles, particle_events),
        EntityType::EntityHorse if ridden_and_saddled(world, tracked) => ridden_horse(tracked),
        _ => travel(
            world,
            tracked,
            entity_type,
            &mut motion,
            obstacles,
            particle_events,
        ),
    }
    // java17 `EntityBat.onUpdate` after the living update (`passive/EntityBat.java:99-103`): a
    // hanging bat's `posY` snaps to the top of its block while its box stays where the travel
    // left it (the shared tail clears its motion and finds the snap already made).
    if entity_type == EntityType::Bat
        && tracked
            .with_watched(world, |watched| watched.is_bat_hanging())
            .unwrap_or(false)
    {
        let bb = entity_bounding_box(world, tracked);
        let pos = current_position(world, tracked);
        let y = f64::from(floor_f64(pos.y)) + 1.0 - f64::from(tracked.height);
        keep(world, tracked, bb, DVec3::new(pos.x, y, pos.z));
    }
    // java17 `Entity.updateRidden` (`entity/Entity.java:1478-1480`): right after the rider's
    // update its vehicle seats it with `setPosition`, which builds a new box.
    if tracked.riding_entity.is_some() {
        if let Some(v5) = tracked.v5.as_mut() {
            v5.moved_box = None;
        }
    }

    if let Ok(mut velocity) = world.ecs.get::<&mut Velocity>(tracked.entity) {
        velocity.0 = motion;
    }
    if entity_type == EntityType::SnowMan {
        lay_snow(world, tracked);
    }
    true
}

/// java17 `EntitySnowman.onLivingUpdate` after the living update (`monster/EntitySnowman.java:
/// 50-77`), which has no client check (java18 adds one, `EntitySnowman.java:53`): a 1.7.10 client
/// writes a snow layer into its own world in each of the four blocks at the golem's feet level,
/// a quarter block either way from its centre, that is air, cold enough
/// (`getFloatTemperature < 0.8F`) and on something a layer stands on
/// (`BlockSnow.canPlaceBlockAt`); the server's block changes follow later. The drowning and
/// burning damage before it do nothing on a client.
fn lay_snow(world: &mut World, tracked: &TrackedEntity) {
    let pos = current_position(world, tracked);
    let y = floor_f64(pos.y);
    for corner in 0..4 {
        let dx = f64::from((corner % 2 * 2 - 1) as f32 * 0.25);
        let dz = f64::from((corner / 2 % 2 * 2 - 1) as f32 * 0.25);
        let at = BlockPos::new(floor_f64(pos.x + dx), y, floor_f64(pos.z + dz));
        if world.block_at(at).props().material == Material::Air
            && WorldColumns(world).temperature_at(at.x, at.y, at.z) < 0.8
            && snow_layer_fits(world, at)
        {
            world.set_block(at, BlockState::new(BlockId(SNOW_LAYER), 0));
        }
    }
}

/// java17 `BlockSnow.canPlaceBlockAt` (`block/BlockSnow.java:70-74`) at `at`: not on ice or
/// packed ice; on leaves, on a full block of snow layers, or on an opaque cube whose material
/// blocks movement. The block table answers `isOpaqueCube`, `blocksMovement` and the leaves
/// material as java17 does for every block a 1.7.10 world holds: a 1.7.10 cell keeps its block
/// through the remap, and the two versions' answers agree block for block.
fn snow_layer_fits(world: &World, at: BlockPos) -> bool {
    let below = world.block_at(BlockPos::new(at.x, at.y - 1, at.z));
    let props = below.props();
    match below.block().0 {
        ICE | PACKED_ICE => false,
        _ if props.material == Material::Leaves => true,
        SNOW_LAYER if below.meta() & 7 == 7 => true,
        _ => props.opaque_cube && props.blocks_movement(),
    }
}

/// java17 `EntityHorse.moveEntityWithHeading`'s gate (`passive/EntityHorse.java:1185`): a living
/// rider (`riddenByEntity instanceof EntityLivingBase`: the local player, or a tracked rider that
/// [`note_rider`] found living) and a saddle.
fn ridden_and_saddled(world: &World, tracked: &TrackedEntity) -> bool {
    let living_rider = tracked.local_rider_occupied
        || (tracked.ridden_by.is_some() && tracked.v5.as_ref().is_some_and(|v5| v5.rider_living));
    living_rider
        && tracked
            .with_watched(world, |watched| watched.horse().is_some_and(|h| h.saddled))
            .unwrap_or(false)
}

/// Notes on a 1.7.10 connection's `vehicle` whether the entity that got on it (an `S1B`) is a
/// living one, which its ridden horse rule asks ([`ridden_and_saddled`]); only a command or a
/// non-vanilla server seats anything else on a horse. Nothing for a 1.8.9 connection's vehicle.
pub(super) fn note_rider(vehicle: &mut TrackedEntity, living: bool) {
    if let Some(v5) = vehicle.v5.as_mut() {
        v5.rider_living = living;
    }
}

/// The client half of java17 `EntityHorse.moveEntityWithHeading`'s ridden branch
/// (`passive/EntityHorse.java:1183-1257`): the horse moves only on the server, and its jump never
/// fires on a client, whose `jumpPower` stays 0: only the server sets it, from the rider's C0B
/// (`network/NetHandlerPlayServer.java:736`; `EntityClientPlayerMP.sendHorseJump` only sends the
/// packet, `client/entity/EntityClientPlayerMP.java:243-246`). A jump power handed to the horse
/// is dropped unused.
fn ridden_horse(tracked: &mut TrackedEntity) {
    tracked.horse_jump_power = 0.0;
    tracked.horse_jump_forward = 0.0;
    tracked.horse_jumping = false;
}

/// Ends a travel: the position is the moved box's midpoint and bottom, and the box is kept.
fn place(world: &World, tracked: &mut TrackedEntity, bb: Aabb) {
    keep(world, tracked, bb, position_from_entity_aabb(&bb));
}

/// Puts `tracked` at `at` and keeps `bb` as its box there ([`MovedBox`]).
fn keep(world: &World, tracked: &mut TrackedEntity, bb: Aabb, at: DVec3) {
    let size = tracked.dimensions();
    if let Ok(mut position) = world.ecs.get::<&mut Position>(tracked.entity) {
        position.0 = at;
    }
    if let Some(v5) = tracked.v5.as_mut() {
        v5.moved_box = Some(MovedBox { bb, size, at });
    }
}

/// java17 `EntityLivingBase.moveEntityWithHeading` (`entity/EntityLivingBase.java:1345-1473`)
/// with no strafe or forward input.
fn travel(
    world: &World,
    tracked: &mut TrackedEntity,
    entity_type: EntityType,
    motion: &mut DVec3,
    obstacles: &[EntityCollisionCandidate],
    particle_events: &mut Vec<EntityParticleEvent>,
) {
    // `posX`/`posY`/`posZ` (a mob's `posY` is its box bottom) and the box: the kept one
    // ([`MovedBox`]) or the one `setPosition` builds.
    let pos = current_position(world, tracked);
    let mut bb = entity_bounding_box(world, tracked);
    let step = if entity_type == EntityType::Enderman {
        ENDERMAN_STEP
    } else {
        STEP
    };
    let water_after_move = if entity_type == EntityType::Bat {
        // java17 `EntityBat.updateFallState` is empty (`passive/EntityBat.java:172`).
        WaterAfterMove::None
    } else {
        WaterAfterMove::Living
    };
    let water = tracked.in_water;
    // java17 `EntityMagmaCube.handleLavaMovement` is false (`:118-121`).
    let lava = !water && entity_type != EntityType::LavaSlime && is_in_lava_v5(world, &bb);
    if water || lava {
        // `var8`, the `posY` before the move.
        let var8 = pos.y;
        let collided = move_living(
            world,
            tracked,
            entity_type,
            &mut bb,
            motion,
            step,
            water_after_move,
            obstacles,
            particle_events,
        );
        let drag = if water { 0.800_000_011_920_929 } else { 0.5 };
        motion.x *= drag;
        motion.y *= drag;
        motion.z *= drag;
        motion.y -= 0.02;
        // java17 `:1359-1362`, `:1374-1377`: `motionY + 0.6000000238418579D - posY + var8`.
        let lift = DVec3::new(
            motion.x,
            motion.y + 0.600_000_023_841_857_9 - bb.min.y + var8,
            motion.z,
        );
        if collided && is_offset_free_of_liquid(world, &bb, lift) {
            motion.y = 0.300_000_011_920_928_96;
        }
    } else {
        // java17 `:1381-1406`: the friction of the ground before the move (`moveFlying` between
        // its two samples adds nothing without input).
        let friction = ground_friction(world, tracked.on_ground, pos, &bb);
        if on_ladder(world, tracked, entity_type, pos, &bb) {
            let limit = f64::from(0.15_f32);
            motion.x = motion.x.clamp(-limit, limit);
            motion.z = motion.z.clamp(-limit, limit);
            if motion.y < -0.15 {
                motion.y = -0.15;
            }
        }
        let collided = move_living(
            world,
            tracked,
            entity_type,
            &mut bb,
            motion,
            step,
            water_after_move,
            obstacles,
            particle_events,
        );
        let pos = position_from_entity_aabb(&bb);
        if collided && on_ladder(world, tracked, entity_type, pos, &bb) {
            motion.y = 0.2;
        }
        if column_received(world, pos) {
            motion.y -= 0.08;
        } else if pos.y > 0.0 {
            motion.y = -0.1;
        } else {
            motion.y = 0.0;
        }
        motion.y *= 0.980_000_019_073_486_3;
        motion.x *= f64::from(friction);
        motion.z *= f64::from(friction);
    }
    place(world, tracked, bb);
}

/// java17 `EntitySquid.moveEntityWithHeading` (`passive/EntitySquid.java:161-164`): the motion,
/// moved; then the `isInWater()` probe the squid's update asks after it (`:107`), which pushes.
fn travel_squid(
    world: &World,
    tracked: &mut TrackedEntity,
    motion: &mut DVec3,
    obstacles: &[EntityCollisionCandidate],
    particle_events: &mut Vec<EntityParticleEvent>,
) {
    let mut bb = entity_bounding_box(world, tracked);
    move_living(
        world,
        tracked,
        EntityType::Squid,
        &mut bb,
        motion,
        STEP,
        WaterAfterMove::Squid,
        obstacles,
        particle_events,
    );
    place(world, tracked, bb);
    squid_probe(world, &bb, motion);
}

/// java17 `EntityFlying.moveEntityWithHeading` (`entity/EntityFlying.java:19-73`) with no input:
/// no gravity; `0.800000011920929` in water, `0.5` in lava, else the friction of the ground
/// before the move, on all three axes. `updateFallState` is empty (`:17`).
fn travel_flying(
    world: &World,
    tracked: &mut TrackedEntity,
    motion: &mut DVec3,
    obstacles: &[EntityCollisionCandidate],
    particle_events: &mut Vec<EntityParticleEvent>,
) {
    let pos = current_position(world, tracked);
    let mut bb = entity_bounding_box(world, tracked);
    let drag = if tracked.in_water {
        0.800_000_011_920_929
    } else if is_in_lava_v5(world, &bb) {
        0.5
    } else {
        f64::from(ground_friction(world, tracked.on_ground, pos, &bb))
    };
    move_living(
        world,
        tracked,
        EntityType::Ghast,
        &mut bb,
        motion,
        STEP,
        WaterAfterMove::None,
        obstacles,
        particle_events,
    );
    *motion *= drag;
    place(world, tracked, bb);
}

/// Which water probe `updateFallState` runs after a move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaterAfterMove {
    /// An empty `updateFallState` (a ghast, a bat).
    None,
    /// `EntityLivingBase.updateFallState`: `if (!isInWater()) handleWaterMovement()`.
    Living,
    /// The same with the squid's own `isInWater()` probe ([`squid_probe`]).
    Squid,
}

/// java17 `Entity.moveEntity` (`entity/Entity.java:457-806`) for a remote mob moved by `motion`:
/// the web, the 1.7.10 sweep with `step`, the ground, `updateFallState`'s water probe, the blocked
/// axes' motion zeroed, then webs and soul sand. Returns `isCollidedHorizontally`.
#[allow(clippy::too_many_arguments)]
fn move_living(
    world: &World,
    tracked: &mut TrackedEntity,
    entity_type: EntityType,
    bb: &mut Aabb,
    motion: &mut DVec3,
    step: f32,
    water_after_move: WaterAfterMove,
    obstacles: &[EntityCollisionCandidate],
    particle_events: &mut Vec<EntityParticleEvent>,
) -> bool {
    let requested = match take_web(&mut tracked.in_web, *motion) {
        Some(scaled) => {
            *motion = DVec3::ZERO;
            scaled
        }
        None => *motion,
    };
    let moved = mc_physics::v5::movement::move_entity_box(
        world,
        bb,
        requested,
        step,
        tracked.on_ground,
        obstacles,
    );
    tracked.on_ground = moved.on_ground;

    // java17 `:702` -> `EntityLivingBase.updateFallState` (`:147-153`).
    match water_after_move {
        WaterAfterMove::None => {}
        WaterAfterMove::Living => {
            if !tracked.in_water {
                handle_water_movement(world, tracked, bb, motion, particle_events);
            }
        }
        WaterAfterMove::Squid => {
            if !squid_probe(world, bb, motion) {
                handle_water_movement(world, tracked, bb, motion, particle_events);
            }
        }
    }

    // java17 `:704-717`.
    if moved.applied.x != requested.x {
        motion.x = 0.0;
    }
    if moved.applied.y != requested.y {
        motion.y = 0.0;
    }
    if moved.applied.z != requested.z {
        motion.z = 0.0;
    }

    // java17 `:767` -> `doBlockCollisions`; a spider's and a wither's `setInWeb` is empty.
    let mut web = false;
    collide_with_blocks(world, bb, &mut web, motion);
    let ignores_webs = matches!(
        entity_type,
        EntityType::Spider | EntityType::CaveSpider | EntityType::WitherBoss
    );
    if web && !ignores_webs {
        tracked.in_web = true;
    }
    moved.collided_horizontally
}

/// java17 `Entity.handleWaterMovement` (`entity/Entity.java:926-975`) at the moved box `bb`: the
/// current's push, and on entering water (not on the first update) the splash and its random
/// draws, then `inWater`.
fn handle_water_movement(
    world: &World,
    tracked: &mut TrackedEntity,
    bb: &Aabb,
    motion: &mut DVec3,
    particle_events: &mut Vec<EntityParticleEvent>,
) {
    let wet = material_acceleration_vel(world, &water_probe(bb), Material::Water, false, motion);
    if wet {
        if !tracked.in_water && !tracked.first_update {
            queue_water_entry_particles(
                &mut tracked.particle_random,
                position_from_entity_aabb(bb),
                tracked.width,
                f64::from(floor_f64(bb.min.y)),
                *motion,
                particle_events,
            );
        }
        tracked.fire = 0;
    }
    tracked.in_water = wet;
}

/// java17 `Entity.isOffsetPositionInLiquid` (`entity/Entity.java:450-455`) for the box `bb`: the
/// offset box meets no collision box and no liquid (1.7.10's `isAnyLiquid`).
fn is_offset_free_of_liquid(world: &World, bb: &Aabb, offset: DVec3) -> bool {
    let moved = bb.offset_as_given(offset.x, offset.y, offset.z);
    let mut boxes = Vec::new();
    collision_boxes(world, &moved, &[], &mut boxes);
    boxes.is_empty() && !is_any_liquid(world, &moved)
}

/// java17: `0.91F`, or on the ground the slipperiness of the block at `floor(posX)`,
/// `floor(boundingBox.minY) - 1`, `floor(posZ)` times `0.91F`
/// (`entity/EntityLivingBase.java:1381-1386`).
fn ground_friction(world: &World, on_ground: bool, pos: DVec3, bb: &Aabb) -> f32 {
    if !on_ground {
        return 0.91;
    }
    let below = BlockPos::new(floor_f64(pos.x), floor_f64(bb.min.y) - 1, floor_f64(pos.z));
    world.block_at(below).props().slipperiness * 0.91
}

/// java17 `isOnLadder` for a remote mob at `pos` with the box `bb` (module docs).
fn on_ladder(
    world: &World,
    tracked: &TrackedEntity,
    entity_type: EntityType,
    pos: DVec3,
    bb: &Aabb,
) -> bool {
    match entity_type {
        EntityType::Spider | EntityType::CaveSpider => tracked
            .with_watched(world, |watched| watched.is_climbing())
            .unwrap_or(false),
        EntityType::EntityHorse => false,
        _ => {
            let feet = BlockPos::new(floor_f64(pos.x), floor_f64(bb.min.y), floor_f64(pos.z));
            matches!(world.block_at(feet).block().0, LADDER | VINE)
        }
    }
}

/// Whether the client has the column at `(int)posX, (int)posZ` (the casts truncate toward zero):
/// java17 `EntityLivingBase.java:1454` asks `blockExists` (always true on a client,
/// `ChunkProviderClient.chunkExists`) and the chunk's `isChunkLoaded`, false for the blank chunk
/// of a column the server never sent.
fn column_received(world: &World, pos: DVec3) -> bool {
    world.is_chunk_loaded(BlockPos::new(pos.x as i32, 0, pos.z as i32).chunk_pos())
}

/// java17 `EntityEnderman.onLivingUpdate` before `super.onLivingUpdate()`, on a client
/// (`monster/EntityEnderman.java:121-213`): the two portal particles from where the enderman
/// stands (`:181-184`), then, wet or burning, one random teleport every tick (`:199-205`), in
/// that order of their random draws. `isBurning()` is the watched fire flag: the client's own fire
/// count was put out by the base tick (`EntityLivingBase.java:194-197`).
pub(super) fn before_living_update(
    world: &World,
    tracked: &mut TrackedEntity,
    raining: bool,
    particle_events: &mut Vec<EntityParticleEvent>,
) {
    if remote_mob_v5(tracked) != Some(EntityType::Enderman) {
        return;
    }
    let position = current_position(world, tracked);
    queue_enderman_portal_plume(tracked, position, particle_events);
    let burning = tracked
        .with_watched(world, |watched| watched.is_burning())
        .unwrap_or(false);
    if is_wet(world, tracked, raining) || burning {
        teleport_randomly(world, tracked, particle_events);
    }
}

/// java17 `EntityEnderman.attackEntityFrom` for an indirect source such as an arrow
/// (`monster/EntityEnderman.java:406-417`): up to 64 random teleports, the first that lands ends
/// it. `None` for anything but a 1.7.10 enderman, which keeps the shared rule.
pub(super) fn teleport_after_indirect_damage(
    world: &World,
    tracked: &mut TrackedEntity,
    particle_events: &mut Vec<EntityParticleEvent>,
) -> Option<bool> {
    if remote_mob_v5(tracked) != Some(EntityType::Enderman) {
        return None;
    }
    Some((0..64).any(|_| teleport_randomly(world, tracked, particle_events)))
}

/// java17 `EntityEnderman.teleportRandomly` / `teleportTo` (`monster/EntityEnderman.java:247-325`):
/// a spot up to 32 blocks away each way, lowered onto the first block below that blocks movement
/// in a column whose `y` is in the world (`blockExists`; every column exists on a client), kept if
/// the box there meets no 1.7.10 collision box and no liquid. Either way `setPosition` builds a
/// new box (the old position again on a miss). A landing leaves the packet ease as it was: the
/// rest of it continues from the new spot.
fn teleport_randomly(
    world: &World,
    tracked: &mut TrackedEntity,
    particle_events: &mut Vec<EntityParticleEvent>,
) -> bool {
    let old = current_position(world, tracked);
    let x = old.x + (tracked.particle_random.next_f64() - 0.5) * 64.0;
    let mut y = old.y + f64::from(tracked.particle_random.next_i32_bound(64) - 32);
    let z = old.z + (tracked.particle_random.next_f64() - 0.5) * 64.0;
    if let Some(v5) = tracked.v5.as_mut() {
        v5.moved_box = None;
    }

    let column = (floor_f64(x), floor_f64(z));
    let mut block_y = floor_f64(y);
    let mut grounded = false;
    if (0..256).contains(&block_y) {
        while !grounded && block_y > 0 {
            let below = BlockPos::new(column.0, block_y - 1, column.1);
            if world.block_at(below).props().blocks_movement() {
                grounded = true;
            } else {
                y -= 1.0;
                block_y -= 1;
            }
        }
    }
    let landed = grounded && {
        let (width, height) = tracked.dimensions();
        let half = f64::from(width / 2.0);
        let bb = Aabb::from_bounds(
            x - half,
            y,
            z - half,
            x + half,
            y + f64::from(height),
            z + half,
        );
        let mut boxes = Vec::new();
        collision_boxes(world, &bb, &[], &mut boxes);
        boxes.is_empty() && !is_any_liquid(world, &bb)
    };
    if !landed {
        return false;
    }
    let to = DVec3::new(x, y, z);
    if let Ok(mut position) = world.ecs.get::<&mut Position>(tracked.entity) {
        position.0 = to;
    }
    queue_enderman_teleport_burst(tracked, old, to, particle_events);
    true
}

#[cfg(test)]
impl super::EntityTracker {
    /// Makes `network_id` a 1.8.9 connection's entity, which a client does not move between
    /// packets: the negative control of the replays that compare 1.7.10 mobs.
    pub(crate) fn stop_travel_v5(&mut self, network_id: i32) {
        if let Some(tracked) = self.by_network_id.get_mut(&network_id) {
            tracked.v5 = None;
        }
    }
}

impl TrackedEntity {
    /// `Entity.boundingBox` of an entity whose box follows its position: the box a moving boat
    /// or a 1.7.10 mob kept ([`MovedBox`]), else the one `setPosition` builds. What 1.7.10's pick
    /// tests (java17 `EntityRenderer.getMouseOver` reads `boundingBox`), and what the replays
    /// that compare entities read as its box bottom.
    #[must_use]
    pub(crate) fn bounding_box(&self, world: &World) -> Aabb {
        entity_bounding_box(world, self)
    }
}

#[cfg(test)]
impl TrackedEntity {
    /// `Entity.riddenByEntity`'s id: a tracked rider's, or `local` when the local player rides.
    #[must_use]
    pub(crate) fn rider_id(&self, local: i32) -> Option<i32> {
        self.ridden_by
            .or(self.local_rider_occupied.then_some(local))
    }
}

#[cfg(test)]
mod tests {
    use mc_data::{block_by_name, BlockState};
    use mc_math::{ChunkPos, JavaRandom};
    use mc_world::entity::{Metadata, MetadataValue};

    use super::super::{
        enderman_indirect_damage_teleport_with_candidates,
        enderman_teleport_randomly_with_candidates, EntityTracker, TrackedKind,
    };
    use super::*;

    fn block(name: &str, meta: u8) -> BlockState {
        BlockState::new(block_by_name(name).expect(name), meta)
    }

    /// Chunks `-radius..=radius` loaded around the origin, with `blocks` set.
    fn world_with(radius: i32, blocks: &[(BlockPos, BlockState)]) -> World {
        let mut world = World::new();
        for x in -radius..=radius {
            for z in -radius..=radius {
                world.load_empty_chunk(ChunkPos::new(x, z));
            }
        }
        for &(pos, state) in blocks {
            world.set_block(pos, state);
        }
        world
    }

    /// A stone floor whose top is `y = 64` under every block from `-extent` to `extent`.
    fn floor(extent: i32) -> Vec<(BlockPos, BlockState)> {
        let mut blocks = Vec::new();
        for x in -extent..extent {
            for z in -extent..extent {
                blocks.push((BlockPos::new(x, 63, z), block("stone", 0)));
            }
        }
        blocks
    }

    /// A one-block water channel along `z = 8` at `y = 64` whose level rises by one per block
    /// toward +X (`x` 0 to 7), between stone walls on a stone floor: the current is +X wherever
    /// a box meets only its middle blocks.
    fn channel() -> Vec<(BlockPos, BlockState)> {
        let mut blocks = Vec::new();
        for x in -1..9 {
            blocks.push((BlockPos::new(x, 63, 8), block("stone", 0)));
            blocks.push((BlockPos::new(x, 64, 7), block("stone", 0)));
            blocks.push((BlockPos::new(x, 64, 9), block("stone", 0)));
        }
        for x in 0..8_u8 {
            blocks.push((
                BlockPos::new(i32::from(x), 64, 8),
                block("flowing_water", x),
            ));
        }
        blocks
    }

    /// `kind` spawned as `id` at `pos` with `motion` and `metadata`, a 1.7.10 connection's entity
    /// when `v5`.
    #[allow(clippy::too_many_arguments)]
    fn spawn_id(
        world: &mut World,
        tracker: &mut EntityTracker,
        id: i32,
        kind: EntityType,
        pos: DVec3,
        motion: DVec3,
        metadata: Metadata,
        v5: bool,
    ) -> mc_world::Entity {
        let fixed = |v: f64| (v * 32.0).round() as i32;
        let entity = tracker.spawn(
            world,
            id,
            TrackedKind::Type(kind),
            None,
            [fixed(pos.x), fixed(pos.y), fixed(pos.z)],
            0.0,
            0.0,
            motion,
            metadata,
        );
        if v5 {
            assert!(tracker.init_v5(world, id, None));
        }
        entity
    }

    /// [`spawn_id`] as id 1.
    fn spawn(
        world: &mut World,
        tracker: &mut EntityTracker,
        kind: EntityType,
        pos: DVec3,
        motion: DVec3,
        metadata: Metadata,
        v5: bool,
    ) -> mc_world::Entity {
        spawn_id(world, tracker, 1, kind, pos, motion, metadata, v5)
    }

    fn position(world: &World, entity: mc_world::Entity) -> DVec3 {
        world.ecs.get::<&Position>(entity).unwrap().0
    }

    fn velocity(world: &World, entity: mc_world::Entity) -> DVec3 {
        world.ecs.get::<&Velocity>(entity).unwrap().0
    }

    /// One mob through `ticks` ticks in a world of `blocks`: its position and motion after them.
    fn run(
        blocks: &[(BlockPos, BlockState)],
        kind: EntityType,
        pos: DVec3,
        motion: DVec3,
        metadata: Metadata,
        v5: bool,
        ticks: usize,
    ) -> (DVec3, DVec3) {
        let mut world = world_with(1, blocks);
        let mut tracker = EntityTracker::new();
        let entity = spawn(&mut world, &mut tracker, kind, pos, motion, metadata, v5);
        for _ in 0..ticks {
            tracker.tick_interpolation(&mut world);
        }
        (position(&world, entity), velocity(&world, entity))
    }

    /// java17's dead zone (`EntityLivingBase.java:1701-1714`) on one axis.
    fn dead_zone(v: f64) -> f64 {
        if v.abs() < 0.005 {
            0.0
        } else {
            v
        }
    }

    /// java17 `EntityLivingBase.onLivingUpdate` and `moveEntityWithHeading` for a zombie falling
    /// from rest, three ticks; a dying one falls the same (its update runs until `deathTime`
    /// reaches 20). A 1.8.9 client leaves it where the packet put it.
    #[test]
    fn a_1_7_10_mob_falls_between_packets() {
        let (mut min_y, mut vy) = (70.0_f64, 0.0_f64);
        for _ in 0..3 {
            vy = dead_zone(vy * 0.98);
            min_y += vy;
            vy = (vy - 0.08) * 0.980_000_019_073_486_3;
        }
        for dying in [false, true] {
            let mut metadata = Metadata::new();
            if dying {
                metadata.set(6, MetadataValue::Float(0.0));
            }
            let fall = |v5| {
                run(
                    &[],
                    EntityType::Zombie,
                    DVec3::new(8.5, 70.0, 8.5),
                    DVec3::ZERO,
                    metadata.clone(),
                    v5,
                    3,
                )
            };
            let (pos, motion) = fall(true);
            assert_eq!((pos.y, motion.y), (min_y, vy), "dying {dying}");
            assert_eq!(fall(false).0.y, 70.0, "dying {dying}");
        }
    }

    /// A knocked-back zombie slides on the ground with java17's friction, the ground sampled
    /// before each move, and keeps its own box: the position is the moved box's midpoint
    /// (`Entity.java:695`). From this start a box rebuilt around the position before each move
    /// would end one bit off on either ground.
    #[test]
    fn a_1_7_10_mob_slides_with_its_knockback_and_keeps_its_box() {
        for (ground, slipperiness) in [("stone", 0.6_f32), ("ice", 0.98_f32)] {
            let mut blocks = floor(16);
            for x in 0..16 {
                blocks.push((BlockPos::new(x, 63, 8), block(ground, 0)));
            }
            let start = DVec3::new(3.031_25, 64.0, 8.5);
            let half = f64::from(0.6_f32 / 2.0);
            let (mut min_x, mut max_x) = (start.x - half, start.x + half);
            let (mut vx, mut vy, mut on_ground) = (0.375_f64, 0.0_f64, false);
            for _ in 0..4 {
                vx = dead_zone(vx * 0.98);
                vy = dead_zone(vy * 0.98);
                let friction = if on_ground { slipperiness * 0.91 } else { 0.91 };
                // The floor stops any fall at once; the box stays at y 64.
                on_ground = vy < 0.0;
                if on_ground {
                    vy = 0.0;
                }
                min_x += vx;
                max_x += vx;
                vy = (vy - 0.08) * 0.980_000_019_073_486_3;
                vx *= f64::from(friction);
            }
            let slide = |v5| {
                let mut world = world_with(1, &blocks);
                let mut tracker = EntityTracker::new();
                let zombie = spawn(
                    &mut world,
                    &mut tracker,
                    EntityType::Zombie,
                    start,
                    DVec3::new(0.375, 0.0, 0.0),
                    Metadata::new(),
                    v5,
                );
                for _ in 0..4 {
                    tracker.tick_interpolation(&mut world);
                }
                let bb = entity_bounding_box(&world, tracker.get(1).unwrap());
                (position(&world, zombie), velocity(&world, zombie), bb)
            };
            let (pos, motion, bb) = slide(true);
            assert_eq!((pos.x, motion.x), ((min_x + max_x) / 2.0, vx), "{ground}");
            assert_eq!(
                (bb.min.x, bb.max.x),
                (min_x, max_x),
                "{ground}: the kept box"
            );
            assert_eq!(slide(false).0.x, start.x, "{ground}");
        }
    }

    /// In still water: `x0.800000011920929`, then `-0.02` (java17 `:1349-1363`).
    #[test]
    fn a_1_7_10_mob_sinks_slowly_in_still_water() {
        let mut blocks = floor(16);
        for x in 0..16 {
            for z in 0..16 {
                for y in 64..67 {
                    blocks.push((BlockPos::new(x, y, z), block("water", 0)));
                }
            }
        }
        let (mut min_y, mut vy) = (64.5_f64, 0.0_f64);
        for _ in 0..3 {
            vy = dead_zone(vy * 0.98);
            min_y += vy;
            vy = vy * 0.800_000_011_920_929 - 0.02;
        }
        let sink = |v5| {
            run(
                &blocks,
                EntityType::Zombie,
                DVec3::new(8.5, 64.5, 8.5),
                DVec3::ZERO,
                Metadata::new(),
                v5,
                3,
            )
        };
        let (pos, motion) = sink(true);
        assert_eq!((pos.y, motion.y), (min_y, vy));
        assert_eq!(sink(false).0.y, 64.5);
    }

    /// The base tick's `handleWaterMovement` pushes a 1.7.10 mob along a current
    /// (`Entity.java:367`); a 1.8.9 client pushes no living entity.
    #[test]
    fn a_1_7_10_mob_drifts_with_a_current() {
        let drift = |v5| {
            run(
                &channel(),
                EntityType::Zombie,
                DVec3::new(4.5, 64.0, 8.5),
                DVec3::ZERO,
                Metadata::new(),
                v5,
                1,
            )
            .1
            .x
        };
        assert_eq!(drift(true), 0.014 * 0.98 * 0.800_000_011_920_929);
        assert_eq!(drift(false), 0.0);
    }

    /// A squid's `isInWater()` probe pushes it too, four times a tick in a current: the base
    /// tick, the water mob's air test, `updateFallState` after the move and the squid's own
    /// update after the travel (`EntitySquid.java:82-85`, `:107`; `EntityWaterMob`). A 1.8.9
    /// squid is never pushed (java18 `EntityWaterMob.isPushedByWater`).
    #[test]
    fn a_1_7_10_squid_drifts_with_a_current() {
        let drift = |v5| {
            run(
                &channel(),
                EntityType::Squid,
                DVec3::new(4.5, 64.0, 8.5),
                DVec3::ZERO,
                Metadata::new(),
                v5,
                1,
            )
            .1
            .x
        };
        assert_eq!(drift(true), (0.014 + 0.014) * 0.98 + 0.014 + 0.014);
        assert_eq!(drift(false), 0.0);
    }

    /// A zombie walking into a ladder's own box at its feet: the speed clamp `0.15F`, then the
    /// `0.2` climb after the horizontal collision (java17 `:1408-1452`).
    #[test]
    fn a_1_7_10_mob_climbs_a_ladder_it_walks_into() {
        let mut blocks = floor(16);
        // Facing west: the ladder's box is the east eighth of its block.
        blocks.push((BlockPos::new(4, 64, 8), block("ladder", 4)));
        let climb = |v5| {
            run(
                &blocks,
                EntityType::Zombie,
                DVec3::new(4.5, 64.0, 8.5),
                DVec3::new(0.3, 0.0, 0.0),
                Metadata::new(),
                v5,
                1,
            )
            .1
        };
        let motion = climb(true);
        assert_eq!(motion.y, (0.2 - 0.08) * 0.980_000_019_073_486_3);
        assert_eq!(motion.x, 0.0, "blocked by the ladder");
        assert_eq!(climb(false).y, 0.0);
    }

    /// A spider climbs while its watched bit says so, wherever it is
    /// (`EntitySpider.java:129-132`): its fall is clamped to `-0.15`.
    #[test]
    fn a_1_7_10_spider_climbs_by_its_watched_bit() {
        let fall = |climbing: bool| {
            let mut metadata = Metadata::new();
            metadata.set(16, MetadataValue::Byte(i8::from(climbing)));
            run(
                &[],
                EntityType::Spider,
                DVec3::new(8.5, 70.0, 8.5),
                DVec3::new(0.0, -0.5, 0.0),
                metadata,
                true,
                1,
            )
        };
        let (pos, motion) = fall(true);
        assert_eq!(pos.y, 70.0 - 0.15);
        assert_eq!(motion.y, (-0.15 - 0.08) * 0.980_000_019_073_486_3);
        assert_eq!(fall(false).0.y, 70.0 + -0.5 * 0.98);
    }

    /// Over a column the client has not received (the `(int)` of a negative `posX` above -1 is
    /// column 0), gravity is replaced by a pinned `-0.1` (java17 `:1454-1468`).
    #[test]
    fn a_1_7_10_mob_over_an_unsent_column_sinks_at_a_tenth() {
        let pinned = |x: f64| {
            let mut world = World::new();
            world.load_empty_chunk(ChunkPos::new(-1, 0));
            let mut tracker = EntityTracker::new();
            let zombie = spawn(
                &mut world,
                &mut tracker,
                EntityType::Zombie,
                DVec3::new(x, 70.0, 8.5),
                DVec3::ZERO,
                Metadata::new(),
                true,
            );
            tracker.tick_interpolation(&mut world);
            velocity(&world, zombie).y
        };
        assert_eq!(pinned(-0.5), -0.1 * 0.980_000_019_073_486_3);
        assert_eq!(pinned(-1.5), -0.08 * 0.980_000_019_073_486_3);
    }

    /// A web the move ends in holds the next move, except a spider's, whose `setInWeb` is empty
    /// (`EntitySpider.java:134`; the wither's too, `EntityWither.java:375`).
    #[test]
    fn a_web_holds_a_1_7_10_zombie_but_not_a_spider() {
        let mut blocks = floor(16);
        blocks.push((BlockPos::new(4, 64, 8), block("web", 0)));
        let held = |kind, v5| {
            let mut world = world_with(1, &blocks);
            let mut tracker = EntityTracker::new();
            spawn(
                &mut world,
                &mut tracker,
                kind,
                DVec3::new(4.5, 64.0, 8.5),
                DVec3::ZERO,
                Metadata::new(),
                v5,
            );
            tracker.tick_interpolation(&mut world);
            tracker.get(1).unwrap().in_web
        };
        assert!(held(EntityType::Zombie, true));
        assert!(!held(EntityType::Spider, true));
        assert!(!held(EntityType::Zombie, false));
    }

    /// Soul sand keeps `0.4` of the motion across (`BlockSoulSand.java:25-29`), inside the move
    /// and before the friction.
    #[test]
    fn soul_sand_slows_a_1_7_10_mob() {
        let mut blocks = floor(16);
        blocks.push((BlockPos::new(4, 63, 8), block("soul_sand", 0)));
        let slowed = |v5| {
            run(
                &blocks,
                EntityType::Zombie,
                DVec3::new(4.5, 63.875, 8.5),
                DVec3::new(0.2, 0.0, 0.0),
                Metadata::new(),
                v5,
                1,
            )
            .1
            .x
        };
        assert_eq!(slowed(true), 0.2 * 0.98 * 0.4 * f64::from(0.91_f32));
        assert_eq!(slowed(false), 0.2 * 0.98);
    }

    /// An enderman steps a full block (`EntityEnderman.java:38`); a zombie's 0.5 does not.
    #[test]
    fn a_1_7_10_enderman_steps_a_full_block() {
        let mut blocks = floor(16);
        blocks.push((BlockPos::new(5, 64, 8), block("stone", 0)));
        let climbed = |kind| {
            let mut world = world_with(1, &blocks);
            let mut tracker = EntityTracker::new();
            let mob = spawn(
                &mut world,
                &mut tracker,
                kind,
                DVec3::new(4.5, 64.0, 8.5),
                DVec3::ZERO,
                Metadata::new(),
                true,
            );
            // Two ticks to land, then a push into the block.
            tracker.tick_interpolation(&mut world);
            tracker.tick_interpolation(&mut world);
            assert!(tracker.get(1).unwrap().on_ground);
            tracker.apply_velocity(&mut world, 1, [2000, 0, 0]);
            tracker.tick_interpolation(&mut world);
            position(&world, mob).y
        };
        assert_eq!(climbed(EntityType::Enderman), 65.0);
        assert_eq!(climbed(EntityType::Zombie), 64.0);
    }

    /// A living mob's step is 0.5 (java17 `EntityLivingBase.java:124`; 1.8.9's is 0.6): a zombie
    /// knocked into a bed (0.5625 high, `block/BlockBed.java:206`) stops against its side, where
    /// 0.6 would put it on top, and one knocked into a bottom slab (0.5 high) steps onto it.
    #[test]
    fn a_1_7_10_mob_steps_half_a_block() {
        let mut blocks = floor(16);
        blocks.push((BlockPos::new(5, 64, 8), block("bed", 0)));
        blocks.push((BlockPos::new(5, 64, 10), block("stone_slab", 0)));
        let knocked = |z: f64| {
            let mut world = world_with(1, &blocks);
            let mut tracker = EntityTracker::new();
            let zombie = spawn(
                &mut world,
                &mut tracker,
                EntityType::Zombie,
                DVec3::new(4.0, 64.0, z),
                DVec3::new(0.4, 0.0, 0.0),
                Metadata::new(),
                true,
            );
            for _ in 0..5 {
                tracker.tick_interpolation(&mut world);
            }
            position(&world, zombie)
        };
        let bed = knocked(8.5);
        assert_eq!(bed.y, 64.0, "on the floor: {bed}");
        assert!(bed.x < 4.71, "stopped by the bed's side: {bed}");
        assert_eq!(knocked(10.5).y, 64.5, "on the slab");
    }

    /// A magma cube's `handleLavaMovement` is false (`EntityMagmaCube.java:118-121`): in lava it
    /// falls as on land, where a slime takes the lava branch (`x0.5`, `-0.02`). Both are 1.7.10
    /// size 1, `0.6` high, so the lava probe's box is turned inside out ([`expand_v5`]).
    #[test]
    fn a_1_7_10_magma_cube_ignores_lava() {
        let mut blocks = floor(16);
        for x in 0..16 {
            for z in 0..16 {
                blocks.push((BlockPos::new(x, 64, z), block("lava", 0)));
                blocks.push((BlockPos::new(x, 65, z), block("lava", 0)));
            }
        }
        let fall = |kind| {
            let mut metadata = Metadata::new();
            metadata.set(16, MetadataValue::Byte(1));
            run(
                &blocks,
                kind,
                DVec3::new(8.5, 64.5, 8.5),
                DVec3::ZERO,
                metadata,
                true,
                1,
            )
            .1
            .y
        };
        assert_eq!(fall(EntityType::Slime), -0.02);
        assert_eq!(fall(EntityType::LavaSlime), -0.08 * 0.980_000_019_073_486_3);
    }

    /// A falling blaze keeps the double `0.6` of its motion before its living update, a falling
    /// chicken after it (java17 `EntityBlaze.java:84-87`, `EntityChicken.java:84-87`), not
    /// `0.6000000238418579`.
    #[test]
    fn a_falling_1_7_10_blaze_and_chicken_keep_six_tenths() {
        let fall = |kind| {
            run(
                &[],
                kind,
                DVec3::new(8.5, 70.0, 8.5),
                DVec3::new(0.0, -0.5, 0.0),
                Metadata::new(),
                true,
                1,
            )
            .1
            .y
        };
        let blaze = -0.5 * 0.6 * 0.98;
        assert_eq!(
            fall(EntityType::Blaze),
            (blaze - 0.08) * 0.980_000_019_073_486_3
        );
        let chicken = (-0.5 * 0.98 - 0.08) * 0.980_000_019_073_486_3;
        assert_eq!(fall(EntityType::Chicken), chicken * 0.6);
    }

    /// A ghast flies: no gravity, the air friction on all three axes (`EntityFlying.java:19-73`).
    #[test]
    fn a_1_7_10_ghast_floats() {
        let (pos, motion) = run(
            &[],
            EntityType::Ghast,
            DVec3::new(8.5, 70.0, 8.5),
            DVec3::new(0.0, -0.1, 0.0),
            Metadata::new(),
            true,
            1,
        );
        assert_eq!(pos.y, 70.0 + -0.1 * 0.98);
        assert_eq!(motion.y, -0.1 * 0.98 * f64::from(0.91_f32));
    }

    /// A horse ridden and saddled moves only on the server (`EntityHorse.java:1183-1257`); ridden
    /// bare, or saddled and not ridden, it falls like any mob.
    #[test]
    fn a_ridden_saddled_1_7_10_horse_moves_only_on_the_server() {
        let fall = |ridden: bool, saddled: bool| {
            let mut world = world_with(1, &[]);
            let mut tracker = EntityTracker::new();
            let mut metadata = Metadata::new();
            metadata.set(16, MetadataValue::Int(if saddled { 4 } else { 0 }));
            let horse = spawn(
                &mut world,
                &mut tracker,
                EntityType::EntityHorse,
                DVec3::new(8.5, 70.0, 8.5),
                DVec3::new(0.0, -0.5, 0.0),
                metadata,
                true,
            );
            tracker.set_local_boat_rider(ridden.then_some(1));
            tracker.tick_interpolation(&mut world);
            position(&world, horse).y
        };
        assert_eq!(fall(true, true), 70.0);
        assert_eq!(fall(true, false), 70.0 + -0.5 * 0.98);
        assert_eq!(fall(false, true), 70.0 + -0.5 * 0.98);
    }

    /// java17 and java18 `EntityHorse.moveEntityWithHeading` (java17 `passive/EntityHorse.java:
    /// 1183-1190`, java18 `:1306-1313`; no client check) turn a saddled horse ridden by a living
    /// entity to the rider's yaw (its previous yaw too) and half its pitch, `% 360`
    /// (`setRotation`), its head and body yaw on that yaw. The horse updates before its rider,
    /// so it takes the rotation the rider had before its own update; the player who rides one
    /// turns it the same way. An unsaddled horse (the control) keeps its own rotation.
    #[test]
    fn a_saddled_horse_turns_to_its_rider() {
        let rotation = |world: &World, entity| {
            let rotation = world
                .ecs
                .get::<&mc_world::entity::Rotation>(entity)
                .map(|rotation| *rotation)
                .unwrap();
            (rotation.yaw, rotation.pitch)
        };
        for v5 in [false, true] {
            for saddled in [true, false] {
                let mut world = world_with(1, &floor(16));
                let mut tracker = EntityTracker::new();
                let zombie = spawn(
                    &mut world,
                    &mut tracker,
                    EntityType::Zombie,
                    DVec3::new(8.5, 64.0, 8.5),
                    DVec3::ZERO,
                    Metadata::new(),
                    v5,
                );
                {
                    let mut turned = world
                        .ecs
                        .get::<&mut mc_world::entity::Rotation>(zombie)
                        .unwrap();
                    turned.yaw = 400.0;
                    turned.pitch = 50.0;
                }
                let mut metadata = Metadata::new();
                metadata.set(16, MetadataValue::Int(if saddled { 4 } else { 0 }));
                let horse = spawn_id(
                    &mut world,
                    &mut tracker,
                    2,
                    EntityType::EntityHorse,
                    DVec3::new(8.5, 64.0, 8.5),
                    DVec3::ZERO,
                    metadata,
                    v5,
                );
                mount(&mut world, &mut tracker, 1, 2);
                tracker.tick_interpolation(&mut world);
                let tracked = tracker.get(2).unwrap();
                if !saddled {
                    assert_eq!(rotation(&world, horse), (0.0, 0.0), "v5 {v5}: unsaddled");
                    continue;
                }
                assert_eq!(rotation(&world, horse), (40.0, 25.0), "v5 {v5}");
                assert_eq!(tracked.prev_rotation_yaw, 400.0, "v5 {v5}");
                assert_eq!(
                    (tracked.render.head_yaw, tracked.render.body_yaw),
                    (40.0, 40.0),
                    "v5 {v5}"
                );
                tracker.turn_horse_to_local_rider(&world, 2, -30.0, 10.0);
                assert_eq!(rotation(&world, horse), (-30.0, 5.0), "v5 {v5}: the player");
            }
        }
    }

    /// The horse updates before its rider (`World.updateEntityWithOptionalForce` updates a rider
    /// after its vehicle), so it takes the rotation the rider had before the rider's own update
    /// in the tick: a look packet that turns the rider during the tick reaches the horse a tick
    /// later. Both versions.
    #[test]
    fn a_saddled_horse_takes_its_riders_rotation_from_before_its_update() {
        let rotation = |world: &World, entity| {
            let rotation = world
                .ecs
                .get::<&mc_world::entity::Rotation>(entity)
                .map(|rotation| *rotation)
                .unwrap();
            (rotation.yaw, rotation.pitch)
        };
        for v5 in [false, true] {
            let mut world = world_with(1, &floor(16));
            let mut tracker = EntityTracker::new();
            let zombie = spawn(
                &mut world,
                &mut tracker,
                EntityType::Zombie,
                DVec3::new(8.5, 64.0, 8.5),
                DVec3::ZERO,
                Metadata::new(),
                v5,
            );
            let mut metadata = Metadata::new();
            metadata.set(16, MetadataValue::Int(4));
            let horse = spawn_id(
                &mut world,
                &mut tracker,
                2,
                EntityType::EntityHorse,
                DVec3::new(8.5, 64.0, 8.5),
                DVec3::ZERO,
                metadata,
                v5,
            );
            mount(&mut world, &mut tracker, 1, 2);
            tracker.tick_interpolation(&mut world);
            let turned = if v5 {
                tracker.apply_relative_move_v5(&mut world, 1, [0, 0, 0], Some((90.0, 30.0)))
            } else {
                tracker.apply_relative_move(&mut world, 1, [0, 0, 0], Some((90.0, 30.0)))
            };
            assert!(turned);
            let before = rotation(&world, zombie);
            tracker.tick_interpolation(&mut world);
            assert_ne!(
                rotation(&world, zombie),
                before,
                "v5 {v5}: the rider turns in its update"
            );
            assert_eq!(
                rotation(&world, horse),
                (before.0 % 360.0, before.1 * 0.5 % 360.0),
                "v5 {v5}: the rider's rotation from before its update"
            );
        }
    }

    /// A client never sets a ridden horse's jump power (only the server does, from the rider's
    /// C0B), so a 1.7.10 horse takes no jump impulse on the client: its motion only decays. (The
    /// shared path, which 1.7.10 horses took before, applies the power the session hands it.)
    #[test]
    fn a_ridden_1_7_10_horse_takes_no_client_jump() {
        let jump = |v5: bool| {
            let mut world = world_with(1, &floor(16));
            let mut tracker = EntityTracker::new();
            let mut metadata = Metadata::new();
            metadata.set(16, MetadataValue::Int(4));
            let horse = spawn(
                &mut world,
                &mut tracker,
                EntityType::EntityHorse,
                DVec3::new(8.5, 64.0, 8.5),
                DVec3::ZERO,
                metadata,
                v5,
            );
            tracker.by_network_id.get_mut(&1).unwrap().on_ground = true;
            tracker.set_local_boat_rider(Some(1));
            assert!(tracker.apply_local_horse_jump(1, 1.0, 1.0, 0.0));
            tracker.tick_interpolation(&mut world);
            (
                velocity(&world, horse).y,
                tracker.get(1).unwrap().horse_jump_power,
            )
        };
        assert_eq!(jump(true), (0.0, 0.0));
        assert!(jump(false).0 > 0.5, "1.8.9: {:?}", jump(false));
    }

    /// The ridden horse's rule needs a living rider (`riddenByEntity instanceof
    /// EntityLivingBase`, `EntityHorse.java:1185`): under a zombie a saddled horse moves only on
    /// the server; under a minecart (which only a command or a non-vanilla server seats there) it
    /// falls like any mob.
    #[test]
    fn a_saddled_1_7_10_horse_needs_a_living_rider() {
        let fall = |rider: EntityType| {
            let mut world = world_with(1, &[]);
            let mut tracker = EntityTracker::new();
            let mut metadata = Metadata::new();
            metadata.set(16, MetadataValue::Int(4));
            let horse = spawn(
                &mut world,
                &mut tracker,
                EntityType::EntityHorse,
                DVec3::new(8.5, 70.0, 8.5),
                DVec3::new(0.0, -0.5, 0.0),
                metadata,
                true,
            );
            spawn_id(
                &mut world,
                &mut tracker,
                2,
                rider,
                DVec3::new(8.5, 72.0, 8.5),
                DVec3::ZERO,
                Metadata::new(),
                true,
            );
            mount(&mut world, &mut tracker, 2, 1);
            tracker.tick_interpolation(&mut world);
            position(&world, horse).y
        };
        assert_eq!(fall(EntityType::Zombie), 70.0);
        assert_eq!(fall(EntityType::MinecartRideable), 70.0 + -0.5 * 0.98);
    }

    /// `rider` gets on `vehicle` (an `S1B`; `-1`: off).
    fn mount(world: &mut World, tracker: &mut EntityTracker, rider: i32, vehicle: i32) {
        assert!(tracker.apply_entity_attach(
            world,
            &mc_protocol::play::s2c::EntityAttach {
                entity_id: rider,
                vehicle_entity_id: vehicle,
                attach_type: mc_protocol::play::s2c::AttachType::Vehicle,
            },
        ));
    }

    /// A rider's update starts from rest and then runs in full (java17 `Entity.updateRidden`,
    /// `Entity.java:1465-1476`): a zombie mounted while knocked leaves the tick with only its own
    /// travel's fall, `(0 - 0.08) * 0.9800000190734863`. A 1.8.9 connection's rider starts from
    /// rest too (java18 `Entity.updateRidden`, `:1880-1891`) and only decays that, so it leaves
    /// the tick at rest.
    #[test]
    fn a_1_7_10_rider_starts_each_tick_at_rest() {
        let knock = DVec3::new(0.5, 0.3, -0.2);
        let ride = |v5: bool| {
            let mut world = world_with(1, &[]);
            let mut tracker = EntityTracker::new();
            let zombie = spawn(
                &mut world,
                &mut tracker,
                EntityType::Zombie,
                DVec3::new(8.5, 70.0, 8.5),
                knock,
                Metadata::new(),
                v5,
            );
            spawn_id(
                &mut world,
                &mut tracker,
                2,
                EntityType::Pig,
                DVec3::new(8.5, 70.0, 8.5),
                DVec3::ZERO,
                Metadata::new(),
                v5,
            );
            mount(&mut world, &mut tracker, 1, 2);
            tracker.tick_interpolation(&mut world);
            velocity(&world, zombie)
        };
        assert_eq!(
            ride(true),
            DVec3::new(0.0, (0.0 - 0.08) * 0.980_000_019_073_486_3, 0.0)
        );
        assert_eq!(ride(false), DVec3::ZERO);
    }

    /// A 1.8.9 client moves a squid by its motion (java18 `EntitySquid.moveEntityWithHeading`,
    /// no client check), and a riding one starts each tick at rest (java18 `Entity.updateRidden`,
    /// `entity/Entity.java:1880-1891`), so the knock it had when it got on is gone: off its
    /// vehicle, it stays where the dismount put it.
    #[test]
    fn a_1_8_9_squid_keeps_no_motion_from_before_its_ride() {
        let mut world = world_with(1, &[]);
        let mut tracker = EntityTracker::new();
        let squid = spawn(
            &mut world,
            &mut tracker,
            EntityType::Squid,
            DVec3::new(8.5, 70.0, 8.5),
            DVec3::new(0.5, 0.3, -0.2),
            Metadata::new(),
            false,
        );
        spawn_id(
            &mut world,
            &mut tracker,
            2,
            EntityType::Pig,
            DVec3::new(8.5, 70.0, 8.5),
            DVec3::ZERO,
            Metadata::new(),
            false,
        );
        mount(&mut world, &mut tracker, 1, 2);
        tracker.tick_interpolation(&mut world);
        assert_eq!(velocity(&world, squid), DVec3::ZERO, "riding");
        mount(&mut world, &mut tracker, 1, -1);
        let dismounted = position(&world, squid);
        tracker.tick_interpolation(&mut world);
        assert_eq!(position(&world, squid), dismounted);
        assert_eq!(velocity(&world, squid), DVec3::ZERO);
    }

    /// A rider in a current is pushed from rest every tick, so nothing builds up while it rides
    /// (java17's recording `mobs_jockey_in_current` shows the same motion every ridden tick):
    /// zeroed, pushed `0.014`, decayed, the water's drag and its `-0.02`. Dismounted onto the
    /// minecart's top, out of the water, its first free tick decays that once more and takes the
    /// air's friction.
    #[test]
    fn a_1_7_10_rider_in_a_current_gathers_no_motion() {
        let mut world = world_with(1, &channel());
        let mut tracker = EntityTracker::new();
        let zombie = spawn(
            &mut world,
            &mut tracker,
            EntityType::Zombie,
            DVec3::new(3.5, 64.0, 8.5),
            DVec3::ZERO,
            Metadata::new(),
            true,
        );
        spawn_id(
            &mut world,
            &mut tracker,
            2,
            EntityType::MinecartRideable,
            DVec3::new(3.5, 64.0, 8.5),
            DVec3::ZERO,
            Metadata::new(),
            true,
        );
        mount(&mut world, &mut tracker, 1, 2);
        let ridden = DVec3::new(0.014 * 0.98 * 0.800_000_011_920_929, -0.02, 0.0);
        for tick in 0..40 {
            tracker.tick_interpolation(&mut world);
            assert_eq!(velocity(&world, zombie), ridden, "tick {tick}");
        }
        mount(&mut world, &mut tracker, 1, -1);
        assert!(!tracker.get(1).unwrap().on_ground);
        tracker.tick_interpolation(&mut world);
        assert_eq!(
            velocity(&world, zombie).x,
            ridden.x * 0.98 * f64::from(0.91_f32)
        );
    }

    /// java17 `Entity.setSize` keeps the box's min corner (`Entity.java:196-213`) and the next
    /// move takes the position from that box. A baby cow travels its first tick in its
    /// constructor's adult box (0.9 wide) and takes its baby width (0.45) after it
    /// (`EntityAgeable.onLivingUpdate:110-117`), so its second tick moves it 0.225 toward -X and
    /// -Z; a wither skeleton takes its 0.72 before its first move (`EntitySkeleton.java:156-159`)
    /// and moves 0.06 the other way. java17's recording `mobs_resize_keeps_corner` has the same
    /// numbers. A 1.8.9 connection's mobs stay where the packet put them.
    #[test]
    fn a_1_7_10_resize_keeps_the_min_corner() {
        let ticks = |kind: EntityType, metadata: Metadata, age: Option<i32>, v5: bool| {
            let mut world = world_with(1, &floor(16));
            let mut tracker = EntityTracker::new();
            let mob = spawn(
                &mut world,
                &mut tracker,
                kind,
                DVec3::new(4.5, 64.0, 12.5),
                DVec3::ZERO,
                metadata,
                false,
            );
            if v5 {
                assert!(tracker.init_v5(&world, 1, age));
            }
            (0..3)
                .map(|_| {
                    tracker.tick_interpolation(&mut world);
                    position(&world, mob)
                })
                .collect::<Vec<_>>()
        };
        // The resized box: the old one's min corner, the new width.
        let moved = |x: f64, old: f32, new: f32| {
            let min = x - f64::from(old / 2.0);
            (min + (min + f64::from(new))) / 2.0
        };

        let cow = ticks(EntityType::Cow, Metadata::new(), Some(-24_000), true);
        let x = moved(4.5, 0.9, 0.45);
        let z = moved(12.5, 0.9, 0.45);
        assert_eq!(
            (cow[0].x, cow[0].z),
            (4.5, 12.5),
            "the first tick's adult box"
        );
        assert_eq!((cow[1].x, cow[1].z), (x, z), "the second tick");
        assert_eq!((cow[2].x, cow[2].z), (x, z), "kept");
        assert_eq!(x, 4.275_000_005_960_464_5, "java17's recording");

        let mut wither = Metadata::new();
        wither.set(13, MetadataValue::Byte(1));
        let skeleton = ticks(EntityType::Skeleton, wither.clone(), None, true);
        let x = moved(4.5, 0.6, 0.72);
        assert_eq!((skeleton[0].x, skeleton[2].x), (x, x), "the first tick");
        assert_eq!(
            moved(12.5, 0.6, 0.72),
            12.560_000_002_384_186,
            "java17's recording"
        );

        for (kind, metadata) in [
            (EntityType::Cow, Metadata::new()),
            (EntityType::Skeleton, wither),
        ] {
            let still = ticks(kind, metadata, None, false);
            assert!(
                still.iter().all(|p| (p.x, p.z) == (4.5, 12.5)),
                "1.8.9: {still:?}"
            );
        }
    }

    /// java17's probe box is not re-ordered: a chicken (0.7 high) whose feet are 0.65625 into a
    /// water block probes from above its own top and finds no water, where 1.8.9's re-ordered
    /// box finds the block.
    #[test]
    fn a_short_1_7_10_mob_probes_water_from_above_its_top() {
        let mut blocks = floor(16);
        blocks.push((BlockPos::new(8, 63, 8), block("water", 0)));
        let wet = |v5| {
            let mut world = world_with(1, &blocks);
            let mut tracker = EntityTracker::new();
            spawn(
                &mut world,
                &mut tracker,
                EntityType::Chicken,
                DVec3::new(8.5, 63.656_25, 8.5),
                DVec3::ZERO,
                Metadata::new(),
                v5,
            );
            tracker.tick_interpolation(&mut world);
            tracker.get(1).unwrap().in_water
        };
        assert!(!wet(true));
        assert!(wet(false));
    }

    /// A seeded enderman on a wide floor, burning per its watched flag and with a stone block
    /// at its eye when `eye_in_wall`, over ten ticks: whether it ever jumped more than a block.
    fn enderman_teleports(v5: bool, burning: bool, eye_in_wall: bool) -> bool {
        let mut blocks = floor(32);
        if eye_in_wall {
            blocks.push((BlockPos::new(8, 66, 8), block("stone", 0)));
        }
        let mut world = world_with(2, &blocks);
        let mut tracker = EntityTracker::with_random_seed(0x4d6f_6254);
        let mut metadata = Metadata::new();
        metadata.set(0, MetadataValue::Byte(i8::from(burning)));
        let enderman = spawn(
            &mut world,
            &mut tracker,
            EntityType::Enderman,
            DVec3::new(8.5, 64.0, 8.5),
            DVec3::ZERO,
            metadata,
            v5,
        );
        (0..10).any(|_| {
            let before = position(&world, enderman);
            tracker.tick_interpolation(&mut world);
            let after = position(&world, enderman);
            (after.x - before.x).abs() > 1.0 || (after.z - before.z).abs() > 1.0
        })
    }

    /// A burning 1.7.10 enderman tries a teleport every tick (`EntityEnderman.java:199-205`); a
    /// 1.8.9 client teleports one only when it takes damage.
    #[test]
    fn a_burning_1_7_10_enderman_teleports() {
        assert!(enderman_teleports(true, true, false));
        assert!(!enderman_teleports(true, false, false));
        assert!(!enderman_teleports(false, true, false));
    }

    /// In-wall damage teleports a 1.8.9 enderman (java18's unblockable-source branch); java17's
    /// `attackEntityFrom` has none.
    #[test]
    fn a_1_7_10_enderman_takes_no_teleport_from_a_wall() {
        assert!(enderman_teleports(false, false, true));
        assert!(!enderman_teleports(true, false, true));
    }

    /// A wet 1.7.10 enderman tries a teleport every client tick too (`EntityEnderman.java:199-
    /// 205`, `isWet()`): standing in water, or in the rain under the open sky. A 1.8.9 client
    /// teleports a wet one in neither case (java18 moved it to the server's `updateAITasks`).
    #[test]
    fn a_wet_1_7_10_enderman_teleports() {
        let jumped = |v5: bool, water: bool, raining: bool| {
            let mut blocks = floor(32);
            if water {
                blocks.push((BlockPos::new(8, 64, 8), block("water", 0)));
            }
            let mut world = world_with(2, &blocks);
            let mut tracker = EntityTracker::with_random_seed(0x4d6f_6254);
            let enderman = spawn(
                &mut world,
                &mut tracker,
                EntityType::Enderman,
                DVec3::new(8.5, 64.0, 8.5),
                DVec3::ZERO,
                Metadata::new(),
                v5,
            );
            let players = crate::sync::players::PlayerList::new();
            (0..10).any(|_| {
                let before = position(&world, enderman);
                tracker.tick_interpolation_with_local_player_in_dimension_and_weather(
                    &mut world, None, &players, 0, raining,
                );
                let after = position(&world, enderman);
                (after.x - before.x).abs() > 1.0 || (after.z - before.z).abs() > 1.0
            })
        };
        assert!(jumped(true, true, false), "in water");
        assert!(jumped(true, false, true), "in the rain");
        assert!(!jumped(true, false, false), "dry");
        assert!(!jumped(false, true, false), "1.8.9, in water");
        assert!(!jumped(false, false, true), "1.8.9, in the rain");
    }

    /// An indirect hit (an arrow) makes a 1.7.10 enderman try up to 64 random teleports
    /// (`EntityEnderman.java:406-417`, [`teleport_after_indirect_damage`]); its landing leaves the
    /// packet ease running, where 1.8.9's teleport ends the ease.
    #[test]
    fn an_arrow_hit_teleports_a_1_7_10_enderman_and_keeps_its_ease() {
        let hit = |v5: bool| {
            let mut world = world_with(2, &floor(32));
            let mut tracker = EntityTracker::new();
            let enderman = spawn(
                &mut world,
                &mut tracker,
                EntityType::Enderman,
                DVec3::new(0.5, 64.0, 0.5),
                DVec3::ZERO,
                Metadata::new(),
                v5,
            );
            let tracked = tracker.by_network_id.get_mut(&1).unwrap();
            tracked.particle_random = JavaRandom::new(0x4d6f_6254);
            tracked.interpolation_steps = 2;
            let start = position(&world, enderman);
            let landed = enderman_indirect_damage_teleport_with_candidates(
                &world,
                tracked,
                &[],
                &mut Vec::new(),
            );
            let moved = position(&world, enderman) != start;
            (landed, moved, tracked.interpolation_steps)
        };
        assert_eq!(hit(true), (true, true, 2));
        assert_eq!(hit(false), (true, true, 0));
    }

    /// A fishing hook that hits an enderman deals it `causeThrownDamage`, indirect damage, on a
    /// client too (java17 `EntityFishHook.java:272`, java18 `:297`), and the enderman answers it
    /// with the same 64 teleport tries as an arrow's (java17 `EntityEnderman.java:406-420`, java18
    /// `:387-401`): in both versions it lands somewhere else in the hook's tick. A zombie in its
    /// place (the control) stays put.
    #[test]
    fn a_fishing_hook_hit_teleports_an_enderman() {
        let hit = |v5: bool, kind: EntityType| {
            let mut world = world_with(2, &floor(32));
            let mut tracker = EntityTracker::new();
            let target = spawn(
                &mut world,
                &mut tracker,
                kind,
                DVec3::new(0.5, 64.0, 0.5),
                DVec3::ZERO,
                Metadata::new(),
                v5,
            );
            tracker.by_network_id.get_mut(&1).unwrap().particle_random =
                JavaRandom::new(0x4d6f_6254);
            tracker.spawn(
                &mut world,
                90,
                TrackedKind::FishingBobber,
                None,
                [-48, 65 * 32, 16],
                0.0,
                0.0,
                DVec3::new(2.0, 0.0, 0.0),
                Metadata::new(),
            );
            if v5 {
                assert!(tracker.init_v5(&world, 90, None));
            }
            let start = position(&world, target);
            tracker.tick_interpolation(&mut world);
            let end = position(&world, target);
            (end.x - start.x).abs() > 1.0 || (end.z - start.z).abs() > 1.0
        };
        for v5 in [false, true] {
            assert!(hit(v5, EntityType::Enderman), "v5 {v5}");
            assert!(!hit(v5, EntityType::Zombie), "v5 {v5}: the control");
        }
    }

    /// The 1.7.10 teleport lands by 1.7.10's shapes: on carpet, whose 1.7.10 box is flat at its
    /// base, where 1.8.9's sixteenth-high carpet refuses the spot. The draws are java17's (three
    /// for the spot, then the burst), and the packet ease carries on from the landing.
    #[test]
    fn a_1_7_10_enderman_lands_on_carpet_and_keeps_its_ease() {
        let mut blocks = floor(32);
        for x in -32..32 {
            for z in -32..32 {
                blocks.push((BlockPos::new(x, 64, z), block("carpet", 0)));
            }
        }
        let mut world = world_with(2, &blocks);
        let mut tracker = EntityTracker::new();
        spawn(
            &mut world,
            &mut tracker,
            EntityType::Enderman,
            DVec3::new(0.5, 64.0, 0.5),
            DVec3::ZERO,
            Metadata::new(),
            true,
        );
        // A seed whose spot is above the carpet.
        let seed = (0_i64..)
            .find(|&seed| {
                let mut oracle = JavaRandom::new(seed);
                let x = 0.5 + (oracle.next_f64() - 0.5) * 64.0;
                let up = oracle.next_i32_bound(64) >= 32;
                let z = 0.5 + (oracle.next_f64() - 0.5) * 64.0;
                up && x < 32.0 && z < 32.0
            })
            .unwrap();
        let mut oracle = JavaRandom::new(seed);
        let x = 0.5 + (oracle.next_f64() - 0.5) * 64.0;
        oracle.next_i32_bound(64);
        let z = 0.5 + (oracle.next_f64() - 0.5) * 64.0;
        for _ in 0..128 {
            for _ in 0..3 {
                oracle.next_f32();
            }
            for _ in 0..3 {
                oracle.next_f64();
            }
        }

        let tracked = tracker.by_network_id.get_mut(&1).unwrap();
        tracked.particle_random = JavaRandom::new(seed);
        tracked.interpolation_steps = 2;
        let mut events = Vec::new();
        assert!(teleport_randomly(&world, tracked, &mut events));
        assert_eq!(position(&world, tracked.entity), DVec3::new(x, 64.0, z));
        assert_eq!(tracked.particle_random.raw_seed(), oracle.raw_seed());
        assert_eq!(events.len(), 128);
        assert_eq!(tracked.interpolation_steps, 2);

        // 1.8.9's teleport refuses the same spot.
        let start = DVec3::new(0.5, 64.0, 0.5);
        world.ecs.get::<&mut Position>(tracked.entity).unwrap().0 = start;
        tracked.particle_random = JavaRandom::new(seed);
        assert!(!enderman_teleport_randomly_with_candidates(
            &world,
            tracked,
            &[],
            &mut Vec::new()
        ));
        assert_eq!(position(&world, tracked.entity), start);
    }

    /// A remote snow golem lays snow on a 1.7.10 client (java17 `EntitySnowman.java:50-77`; java18
    /// adds a client check): on a plains floor above y 64, where the height cools the biome below
    /// `0.8`, its feet block takes a snow layer; at y 64 the plains' own `0.8` is too warm, and a
    /// 1.8.9 client lays none. (java17's recording `mobs_snow_golem_snow` shows the C08 the
    /// layer then takes.)
    #[test]
    fn a_1_7_10_snow_golem_lays_snow() {
        let laid = |v5: bool, top: i32| {
            let mut blocks = Vec::new();
            for x in 0..16 {
                for z in 0..16 {
                    blocks.push((BlockPos::new(x, top - 1, z), block("stone", 0)));
                }
            }
            let mut world = world_with(1, &blocks);
            world.set_biome_source(mc_world::world::BiomeSource::FlatPlains);
            let mut tracker = EntityTracker::new();
            spawn(
                &mut world,
                &mut tracker,
                EntityType::SnowMan,
                DVec3::new(8.5, f64::from(top), 8.5),
                DVec3::ZERO,
                Metadata::new(),
                v5,
            );
            tracker.tick_interpolation(&mut world);
            world.block_at(BlockPos::new(8, top, 8))
        };
        assert_eq!(laid(true, 70), block("snow_layer", 0));
        assert_eq!(
            laid(true, 64).block().0,
            0,
            "the plains are too warm at y 64"
        );
        assert_eq!(laid(false, 70).block().0, 0, "1.8.9");
    }

    /// Each of the four points a quarter block either way from the golem's centre is tested on
    /// its own (java17 `EntitySnowman.java:67-75`), each against `BlockSnow.canPlaceBlockAt` for
    /// the block under it (`block/BlockSnow.java:70-74`). A golem at x/z 8.09375 has its corners
    /// over stone (8, 8), ice (7, 8), glass (8, 7) and leaves (7, 7): a layer goes over the stone
    /// (an opaque cube that blocks movement) and the leaves, none over the ice (refused by name) or
    /// the glass (not an opaque cube).
    #[test]
    fn a_1_7_10_snow_golem_needs_a_holding_block_at_each_corner() {
        let blocks = vec![
            (BlockPos::new(8, 69, 8), block("stone", 0)),
            (BlockPos::new(7, 69, 8), block("ice", 0)),
            (BlockPos::new(8, 69, 7), block("glass", 0)),
            (BlockPos::new(7, 69, 7), block("leaves", 0)),
        ];
        let mut world = world_with(1, &blocks);
        world.set_biome_source(mc_world::world::BiomeSource::FlatPlains);
        let mut tracker = EntityTracker::new();
        spawn(
            &mut world,
            &mut tracker,
            EntityType::SnowMan,
            DVec3::new(8.093_75, 70.0, 8.093_75),
            DVec3::ZERO,
            Metadata::new(),
            true,
        );
        tracker.tick_interpolation(&mut world);
        let snow = |x: i32, z: i32| world.block_at(BlockPos::new(x, 70, z)).block().0 == SNOW_LAYER;
        assert!(snow(8, 8) && snow(7, 7), "stone and leaves hold a layer");
        assert!(!snow(7, 8) && !snow(8, 7), "ice and glass do not");
    }

    /// The per-tick cost of 100 1.7.10 arrows stuck in the floor among 200 1.7.10 zombies, over
    /// 200 ticks: a stuck arrow searches for no entity, so it needs no copy of the candidates
    /// with their kept boxes (a debug build's timings; run with `--ignored --nocapture`).
    #[test]
    #[ignore = "a timing report"]
    fn report_the_cost_of_stuck_1_7_10_arrows() {
        let fixed = |v: f64| (v * 32.0).round() as i32;
        let mut world = world_with(2, &floor(32));
        let mut tracker = EntityTracker::new();
        for i in 0..200 {
            let pos = DVec3::new(
                f64::from(i % 20) - 10.0 + 0.5,
                64.0,
                f64::from(i / 20) - 10.0 + 0.5,
            );
            spawn_id(
                &mut world,
                &mut tracker,
                1000 + i,
                EntityType::Zombie,
                pos,
                DVec3::ZERO,
                Metadata::new(),
                true,
            );
        }
        for i in 0..100 {
            let (x, z) = (
                12.3 + f64::from(i % 10) * 1.5,
                12.3 + f64::from(i / 10) * 1.5,
            );
            tracker.spawn(
                &mut world,
                5000 + i,
                TrackedKind::Type(EntityType::Arrow),
                None,
                [fixed(x), fixed(66.0), fixed(z)],
                0.0,
                0.0,
                DVec3::new(0.0, -1.5, 0.0),
                Metadata::new(),
            );
            assert!(tracker.init_v5(&world, 5000 + i, None));
        }
        for _ in 0..20 {
            tracker.tick_interpolation(&mut world);
        }
        let stuck = (0..100)
            .filter(|i| {
                tracker.get(5000 + i).is_some_and(|arrow| {
                    world
                        .ecs
                        .get::<&super::super::ArrowFlight>(arrow.entity)
                        .is_ok_and(|flight| flight.embedded.is_some())
                })
            })
            .count();
        let start = std::time::Instant::now();
        for _ in 0..200 {
            tracker.tick_interpolation(&mut world);
        }
        println!("{stuck} stuck arrows: {:?} per tick", start.elapsed() / 200);
    }

    /// The per-tick cost of 300 remote mobs, half of them sliding, over 100 ticks, with and
    /// without 1.7.10's travel (a debug build's timings; run with `--ignored --nocapture`).
    #[test]
    #[ignore = "a timing report"]
    fn report_the_cost_of_300_travelling_mobs() {
        for v5 in [false, true] {
            let mut world = world_with(2, &floor(32));
            let mut tracker = EntityTracker::new();
            for id in 0..300 {
                let x = f64::from(id % 20) * 2.0 - 20.0 + 0.5;
                let z = f64::from(id / 20) * 2.0 - 15.0 + 0.5;
                let motion = if id % 2 == 0 {
                    DVec3::new(0.2, 0.3, -0.1)
                } else {
                    DVec3::ZERO
                };
                spawn_id(
                    &mut world,
                    &mut tracker,
                    id + 1,
                    EntityType::Zombie,
                    DVec3::new(x, 64.0, z),
                    motion,
                    Metadata::new(),
                    v5,
                );
            }
            let start = std::time::Instant::now();
            for _ in 0..100 {
                tracker.tick_interpolation(&mut world);
            }
            let per_tick = start.elapsed() / 100;
            println!("1.7.10 {v5}: {per_tick:?} per tick for 300 mobs");
        }
    }
}
