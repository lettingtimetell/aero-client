//! The tracker's packet seams for a 1.7.10 connection.
//!
//! A 1.7.10 entity's `posY` is its box bottom plus `yOffset` (java17 `Entity.setPosition`,
//! `entity/Entity.java:249-257`), and that `posY` is what a 1.7.10 server encodes: the box centre
//! for boats, minecarts, dropped items, XP orbs, primed TNT, falling blocks and ender crystals
//! (`yOffset = height / 2`), the box bottom for everything else. The tracker keeps the client's
//! box-bottom model, so every 1.7.10 position is converted here, as the 1.7.10 handlers and
//! setters compute it:
//!
//! * `serverPosX/Y/Z` keep the wire value (relative moves add to it, as in 1.7.10);
//! * a relative move targets `serverPos / 32`, a teleport `serverPos / 32 + 1/64` on Y with no
//!   dead zone (java17 `NetHandlerPlayClient.handleEntityMovement` / `handleEntityTeleport`,
//!   `client/network/NetHandlerPlayClient.java:482-524`), and the box bottom is that `posY`
//!   minus the entity's `yOffset`, which is what `setPosition` makes of it;
//! * neither packet carries an on-ground flag, so the stored one is left alone;
//! * the setter runs without 1.8.9's teleport flag: 1.7.10's `setPositionAndRotation2` has none,
//!   so a ridden boat eases a teleport like any other move (java17
//!   `entity/item/EntityBoat.java:136-165`, java18's non-teleport branch).
//!
//! A spawn's position is the constructor's, which the dispatcher computes and installs with
//! [`EntityTracker::place_spawn_v5`]. Living entities, players and every other kind have
//! `yOffset` 0, so for them nothing differs from the wire, except a sleeping player's 0.2
//! ([`sleep_in_bed_v5`]).

use mc_data::{BlockId, EntityType};
use mc_math::{Aabb, BlockPos, DVec3, Facing};
use mc_physics::v5::{DEATH_Y_OFFSET, SLEEP_Y_OFFSET};
use mc_protocol::MetadataEntry;
use mc_world::entity::{EntityKind, Metadata, Position, Rotation, Velocity};
use mc_world::World;

use super::{
    current_position, current_rotation, item_frame_hanging_position, merge_registered_metadata,
    painting_target_position, remote_bed_feet_offset, remote_bed_render_offset, set_target,
    EntityTracker, TrackedEntity, TrackedKind, Watched, FIXED_POINT_SCALE,
};
use crate::session::movement_v5::{bed_direction_v5, block_v5, safe_bed_exit_v5};

/// java17: `Blocks.bed`.
const BED: BlockId = BlockId(26);

/// What a 1.7.10 connection keeps for an entity beyond the 1.8.9 record.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TrackedV5 {
    /// The spawn constructor's width and height ([`mc_world::v5::geometry_v5`]).
    base: (f32, f32),
    /// Whether a remote player's last `yOffset` write was its death's 0.1F
    /// ([`EntityTracker::die_v5`]); a sleep or a wake writes it again.
    died: bool,
    /// The last growing age the server sent (an `EntityAgeable`'s watched index 12).
    age: Option<i32>,
    /// A hanging entity's position as java17 `EntityHanging.setDirection` puts it.
    hanging: Option<DVec3>,
    /// A remote mob's box as its last travel left it ([`super::living_v5::MovedBox`]).
    pub(super) moved_box: Option<super::living_v5::MovedBox>,
    /// Whether the entity that last got on this one is a living entity (java17's ridden horse
    /// asks, [`super::living_v5::note_rider`]).
    pub(super) rider_living: bool,
}

impl TrackedV5 {
    /// java17 `EntityHorse.getHorseSize()` (`entity/passive/EntityHorse.java:205-209`) at the last
    /// growing age the server sent: 1 for an adult.
    pub(crate) fn horse_size(&self) -> f32 {
        mc_world::v5::ageable_scale_v5(EntityType::EntityHorse, self.age.unwrap_or(0))
    }
}

/// The position java17 `EntityHanging.setDirection` (`entity/EntityHanging.java:39-107`) gives a
/// hanging entity on the wall block `anchor` (1.7.10 hangs from the block it was placed against;
/// 1.8.9 from the block in front of it) facing `direction` (0 south, 1 west, 2 north, 3 east),
/// `width` and `height` in pixels: the block centre, 0.5625 out of the wall, and half a block
/// along the wall and up for a 32 or 64 pixel side, in `float` as Java computes it.
#[must_use]
pub(crate) fn hanging_position_v5(
    anchor: BlockPos,
    direction: i32,
    width: i32,
    height: i32,
) -> DVec3 {
    const OUT_OF_THE_WALL: f32 = 0.5625;
    // `func_70517_b`: 0.5 for 32 and 64 pixels, else 0.
    let centring = |pixels: i32| {
        if pixels == 32 || pixels == 64 {
            0.5_f32
        } else {
            0.0
        }
    };
    let mut x = anchor.x as f32 + 0.5;
    let mut y = anchor.y as f32 + 0.5;
    let mut z = anchor.z as f32 + 0.5;
    match direction {
        0 => {
            z += OUT_OF_THE_WALL;
            x += centring(width);
        }
        1 => {
            x -= OUT_OF_THE_WALL;
            z += centring(width);
        }
        2 => {
            z -= OUT_OF_THE_WALL;
            x -= centring(width);
        }
        3 => {
            x += OUT_OF_THE_WALL;
            z -= centring(width);
        }
        _ => {}
    }
    y += centring(height);
    DVec3::new(f64::from(x), f64::from(y), f64::from(z))
}

/// A 1.7.10 entity's size for this client tick, where its 1.7.10 class sets it every tick on a
/// client: a slime from its size (java17 `EntitySlime.onUpdate:124-128`, `0.6F * size`), an
/// ageable from its growing age (`EntityAgeable.onLivingUpdate:114-117`,
/// [`mc_world::v5::ageable_scale_v5`]); everything else keeps its constructor size. Nothing for a
/// 1.8.9 connection's entities.
pub(crate) fn refresh_living_dimensions_v5(world: &World, tracked: &mut TrackedEntity) {
    let Some(v5) = tracked.v5.as_deref().copied() else {
        return;
    };
    let Some(entity_type) = tracked.kind.entity_type() else {
        return;
    };
    let (width, height) = match entity_type {
        EntityType::Slime | EntityType::LavaSlime => {
            let Some(size) = tracked.with_watched(world, |watched| watched.slime_size()) else {
                return;
            };
            mc_world::v5::slime_dimensions_v5(size)
        }
        EntityType::Skeleton => return,
        _ => {
            let scale = mc_world::v5::ageable_scale_v5(entity_type, v5.age.unwrap_or(0));
            (v5.base.0 * scale, v5.base.1 * scale)
        }
    };
    tracked.width = width;
    tracked.height = height;
}

/// java17 `EntitySkeleton.onLivingUpdate` (`entity/monster/EntitySkeleton.java:156-159`): a
/// remote wither skeleton (type byte 1) takes `0.72F x 2.34F` every tick (1.8.9: 2.535 high); a
/// normal one keeps its box. Nothing for a 1.8.9 connection's entities.
pub(crate) fn refresh_skeleton_dimensions_v5(world: &World, tracked: &mut TrackedEntity) {
    if tracked.v5.is_none() || tracked.kind.entity_type() != Some(EntityType::Skeleton) {
        return;
    }
    if tracked.with_watched(world, |watched| watched.skeleton_type()) == Some(1) {
        (tracked.width, tracked.height) = mc_world::v5::WITHER_SKELETON_DIMENSIONS_V5;
    }
}

/// The position a 1.7.10 hanging entity keeps in place of the 1.8.9 block-anchored one.
#[must_use]
pub(crate) fn hanging_v5(tracked: &TrackedEntity) -> Option<DVec3> {
    tracked.v5.as_ref().and_then(|v5| v5.hanging)
}

/// The pose a 1.7.10 item frame at `position` is drawn from. java17 `RenderItemFrame.doRender`
/// (`client/renderer/tileentity/RenderItemFrame.java:43-52`) draws the frame at the centre of
/// the block in front of its wall, as java18's does (`:50-57`); this client's frame renderer
/// finds that centre from the 1.8.9 pose (`EntityHanging.updateBoundingBox`, 0.46875 short of
/// it), and the 1.7.10 pose ([`hanging_position_v5`]) is 1/32 further out, which would part the
/// frame from the wall. So the frame is drawn from the 1.8.9 pose of the block the 1.7.10 pose
/// is in, the block in front of the wall. `None` for any other entity and for a 1.8.9
/// connection's frames.
#[must_use]
pub(crate) fn item_frame_render_pose_v5(
    tracked: &TrackedEntity,
    position: DVec3,
    facing: Facing,
) -> Option<DVec3> {
    hanging_v5(tracked)?;
    Some(item_frame_hanging_position(
        BlockPos::from_vec3(position),
        facing,
    ))
}

/// Marks a 1.7.10 hanging entity that a move or teleport placed: java17's `setPosition` gave it
/// the plain box of its `setSize(0.5F, 0.5F)` (`entity/Entity.java:249-257`), which replaces the
/// `setDirection` box of its spawn for good, for the crosshair, item use and projectiles alike
/// ([`crate::app::interact::v5::entity_bounding_box`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HangingMovedV5;

/// A move or teleport of a 1.7.10 hanging entity. A vanilla 1.7.10 server sends one rarely: it
/// tracks hanging entities with an update interval of `Integer.MAX_VALUE` but still sends a
/// teleport once 400 watcher changes have passed (java17 `EntityTracker.java:159-161`,
/// `EntityTrackerEntry.java:158-198`). No hanging class overrides the setter in 1.7.10, so it is
/// `Entity.setPositionAndRotation2` (`entity/Entity.java:1589-1611`):
/// `setPosition` with `EntityHanging`'s 0.5 x 0.5 box, `setRotation`, then up out of any block
/// the box (narrowed by 1/32 on X and Z) overlaps. java18's painting and item-frame setters (a
/// block-anchored pose) do not apply. From then on the entity has that box ([`HangingMovedV5`]).
fn move_hanging_v5(
    world: &mut World,
    tracked: &mut TrackedEntity,
    target: DVec3,
    yaw: f32,
    pitch: f32,
) {
    const HALF_WIDTH: f32 = 0.5 / 2.0;
    const HEIGHT: f32 = 0.5;
    let half = f64::from(HALF_WIDTH);
    let bounds = Aabb::from_bounds(
        target.x - half,
        target.y,
        target.z - half,
        target.x + half,
        target.y + f64::from(HEIGHT),
        target.z + half,
    );
    let mut collisions = Vec::new();
    mc_physics::v5::collision::collision_boxes(
        world,
        &bounds.contract(0.031_25, 0.0, 0.031_25),
        &[],
        &mut collisions,
    );
    let mut position = target;
    if !collisions.is_empty() {
        let top = collisions.iter().fold(0.0, |top, collision| {
            if collision.max.y > top {
                collision.max.y
            } else {
                top
            }
        });
        position.y += top - bounds.min.y;
    }
    if let Some(v5) = tracked.v5.as_mut() {
        v5.hanging = Some(position);
    }
    let _ = world.ecs.insert_one(tracked.entity, HangingMovedV5);
    let (yaw, pitch) = (yaw % 360.0, pitch % 360.0);
    if let Ok(mut current) = world.ecs.get::<&mut Position>(tracked.entity) {
        current.0 = position;
    }
    if let Ok(mut rotation) = world.ecs.get::<&mut Rotation>(tracked.entity) {
        rotation.yaw = yaw;
        rotation.pitch = pitch;
    }
    tracked.target_pos = position;
    tracked.target_yaw = yaw;
    tracked.target_pitch = pitch;
    tracked.interpolation_steps = 0;
}

/// Where a 1.7.10 vehicle at `vehicle_position` (its box bottom in this rider pass) seats a
/// remote rider: the rider's box bottom. `None` for a 1.8.9 connection's vehicle, and for a
/// vehicle 1.7.10 has no seat for (a player), where the 1.8.9 seat applies.
///
/// java17 `Entity.updateRiderPosition` (`entity/Entity.java:1533-1539`):
/// `rider.setPosition(posX, posY + getMountedYOffset() + rider.getYOffset(), posZ)`. The vehicle
/// side (its `posY`, `getMountedYOffset`, the boat's, chicken's and horse's own seats) is the
/// local rider's ([`super::rider_v5::rider_seat_v5`]); the rider side is `getYOffset()`:
/// `yOffset - 0.5F` for a player (`entity/player/EntityPlayer.java:1047-1050`), `yOffset - 0.5D`
/// for a skeleton (`entity/monster/EntitySkeleton.java:368-371`), else `yOffset` (no other
/// 1.7.10 class overrides it; java18's zombie and silverfish offsets do not apply). The
/// rider's `setPosition` then takes its `yOffset` off again.
pub(crate) fn mounted_position_v5(
    world: &World,
    rider: &TrackedEntity,
    vehicle: &TrackedEntity,
    vehicle_position: DVec3,
) -> Option<DVec3> {
    vehicle.v5.as_ref()?;
    let rider_y_offset = current_y_offset_v5(rider);
    let rider_get_y_offset = match rider.kind {
        TrackedKind::Player => f64::from(rider_y_offset as f32 - 0.5_f32),
        TrackedKind::Type(EntityType::Skeleton) => rider_y_offset - 0.5,
        _ => rider_y_offset,
    };
    let seat =
        super::rider_v5::rider_seat_v5(world, vehicle, vehicle_position, rider_get_y_offset)?;
    Some(DVec3::new(
        seat.x,
        box_bottom(seat.y, rider_y_offset),
        seat.z,
    ))
}

/// The `mc-world` kind of a tracked kind.
#[must_use]
pub(crate) fn entity_kind_v5(kind: TrackedKind) -> EntityKind {
    match kind {
        TrackedKind::Type(t) => EntityKind::Type(t),
        TrackedKind::Player => EntityKind::Player,
        TrackedKind::FishingBobber => EntityKind::FishingBobber,
    }
}

/// `Entity.yOffset` as a 1.7.10 client's spawn constructor leaves it, widened as Java widens it
/// (`(double)this.yOffset`). 0 for every kind but the seven half-height ones, and for kinds
/// 1.7.10 does not have.
#[must_use]
pub(crate) fn y_offset_v5(kind: TrackedKind) -> f64 {
    mc_world::v5::geometry_v5(entity_kind_v5(kind)).map_or(0.0, |g| f64::from(g.y_offset))
}

/// `Entity.yOffset` of a tracked 1.7.10 entity now: its kind's ([`y_offset_v5`]), 0.2F for a
/// sleeping player, which java17 `EntityPlayer.sleepInBedAt` sets (`entity/player/
/// EntityPlayer.java:1238`) and `wakeUpPlayer` takes back with `resetHeight()` (0 for a remote
/// player, `client/entity/EntityOtherPlayerMP.java:33-36`), or 0.1F for a player since its
/// death (`EntityPlayer.onDeath`, `:610`) until a sleep or a wake writes it again.
#[must_use]
pub(crate) fn current_y_offset_v5(tracked: &TrackedEntity) -> f64 {
    if tracked.v5.as_ref().is_some_and(|v5| v5.died) {
        f64::from(DEATH_Y_OFFSET)
    } else if tracked.kind == TrackedKind::Player && tracked.sleeping {
        f64::from(SLEEP_Y_OFFSET)
    } else {
        y_offset_v5(tracked.kind)
    }
}

/// java17 `EntityPlayer.sleepInBedAt` (`entity/player/EntityPlayer.java:1198-1284`) on a remote
/// player of a 1.7.10 connection, after the dismount the 1.8.9 path shares: `setSize(0.2F,
/// 0.2F)`, `yOffset = 0.2F` (`:1238`, kept until the wake, so a move while asleep also lands 0.2
/// below its `posY`: [`current_y_offset_v5`]) and `setPosition((float)x + dx, (float)y +
/// 0.9375F, (float)z + dz)` (`:1266`, `:1270`), whose box starts 0.2 lower: 0.05 above the feet
/// 1.8.9 gives a sleeper (`y + 0.6875F`, java18 `EntityPlayer.trySleep:1560`).
///
/// `dx`, `dz` and the render offset (`func_71013_b`) follow the bed's direction (`meta & 3`)
/// whenever `World.blockExists(x, y, z)` holds, which on a client is `0 <= y < 256` alone (java17
/// `ChunkProviderClient.chunkExists` returns `true`): a bed in a column never sent reads metadata
/// 0 and faces south, where 1.8.9 centres the player. Outside that range (a bed above y 127
/// arrives as a negative byte in 1.7.10's `S0A`) the player is centred and keeps its render
/// offset. `false`, with nothing done, for a 1.8.9 connection's player.
pub(crate) fn sleep_in_bed_v5(
    world: &mut World,
    tracked: &mut TrackedEntity,
    bed: BlockPos,
) -> bool {
    let Some(v5) = tracked.v5.as_mut() else {
        return false;
    };
    // The 0.2F replaces a death's 0.1F.
    v5.died = false;
    let facing = (0..256)
        .contains(&bed.y)
        .then(|| Facing::from_horizontal(i32::from(bed_direction_v5(world, bed))));
    let (dx, dz) = facing.map_or((0.5, 0.5), remote_bed_feet_offset);
    let position = DVec3::new(
        f64::from(bed.x as f32 + dx as f32),
        box_bottom(f64::from(bed.y as f32 + 0.9375), f64::from(SLEEP_Y_OFFSET)),
        f64::from(bed.z as f32 + dz as f32),
    );
    if let Ok(mut current) = world.ecs.get::<&mut Position>(tracked.entity) {
        current.0 = position;
    }
    if let Ok(mut velocity) = world.ecs.get::<&mut Velocity>(tracked.entity) {
        velocity.0 = DVec3::ZERO;
    }
    tracked.width = 0.2;
    tracked.height = 0.2;
    tracked.target_pos = position;
    tracked.interpolation_steps = 0;
    tracked.sleeping = true;
    tracked.sleeping_at = Some(bed);
    if let Some(facing) = facing {
        tracked.render_offset = remote_bed_render_offset(facing);
    }
    true
}

/// java17 `EntityPlayer.wakeUpPlayer(false, false, false)` (`entity/player/EntityPlayer.java:
/// 1310-1350`), as animation 2 runs it on a remote player of a 1.7.10 connection: `setSize(0.6F,
/// 1.8F)`, `resetHeight()` (`yOffset` 0 again) and, while a bed is still at the sleeping spot,
/// `setPosition(ex + 0.5F, (float)ey + yOffset + 0.1F, ez + 0.5F)` (`:1327`) at 1.7.10's safe
/// exit ([`safe_bed_exit_v5`]: cells whose blocks are not opaque, where 1.8.9 asks for not
/// solid) or one block up. The render offset stays, as java17 keeps `field_71079_bU` and
/// `field_71089_bV` (they draw only while asleep). `false`, with nothing done, for a 1.8.9
/// connection's player.
pub(crate) fn wake_up_v5(world: &mut World, tracked: &mut TrackedEntity) -> bool {
    let Some(v5) = tracked.v5.as_mut() else {
        return false;
    };
    // `resetHeight()` also ends a death's 0.1F.
    v5.died = false;
    tracked.width = tracked.base_width;
    tracked.height = tracked.base_height;
    if let Some(bed) = tracked.sleeping_at {
        if block_v5(world, bed).block() == BED {
            let exit = safe_bed_exit_v5(world, bed).unwrap_or_else(|| bed.up());
            // The reset `yOffset` is 0, so adding it changes nothing.
            let position = DVec3::new(
                f64::from(exit.x as f32 + 0.5),
                f64::from(exit.y as f32 + 0.1),
                f64::from(exit.z as f32 + 0.5),
            );
            if let Ok(mut current) = world.ecs.get::<&mut Position>(tracked.entity) {
                current.0 = position;
            }
            tracked.target_pos = position;
            tracked.interpolation_steps = 0;
        }
    }
    tracked.sleeping = false;
    true
}

/// The box bottom a 1.7.10 move gives an entity whose `posY` target is `pos_y`: `setPosition`'s
/// `y - (double)yOffset + (double)ySize`, with `ySize` 0 for every remote entity.
fn box_bottom(pos_y: f64, y_offset: f64) -> f64 {
    pos_y - y_offset
}

/// The box bottom java17 `Entity.setLocationAndAngles(x, y, z, ..)` gives an entity
/// (`entity/Entity.java:1093-1101`): `setPosition(x, y + (double)yOffset, z)`.
pub(crate) fn located_box_bottom_v5(tracked: &TrackedEntity, y: f64) -> f64 {
    let y_offset = current_y_offset_v5(tracked);
    box_bottom(y + y_offset, y_offset)
}

/// The box bottom of an object right after its 1.7.10 spawn constructor, for the `posY`
/// argument `y` the handler passes (`serverPosY / 32`, or the raw value for an XP orb).
///
/// java17: `EntityBoat(World, x, y, z)` calls `setPosition(x, y + yOffset, z)`
/// (`entity/item/EntityBoat.java:70-73`), so its box starts at `y` (up to rounding); every other
/// half-height constructor calls `setPosition(x, y, z)` (`EntityMinecart.java:106-109`,
/// `EntityTNTPrimed.java:22-25`, `EntityEnderCrystal.java:27-30`, `EntityItem.java:31-38`,
/// `EntityFallingBlock.java:46-57`, `EntityXPOrb.java:22-27`), so its box starts `yOffset` below.
#[must_use]
pub(crate) fn spawn_box_bottom_v5(kind: EntityType, y: f64) -> f64 {
    let y_offset = y_offset_v5(TrackedKind::Type(kind));
    if kind == EntityType::Boat {
        box_bottom(y + y_offset, y_offset)
    } else {
        box_bottom(y, y_offset)
    }
}

impl EntityTracker {
    /// Make a freshly spawned generation a 1.7.10 one: its constructor size from
    /// [`mc_world::v5::geometry_v5`] (a slime's watched size at once, its constructor's being
    /// random), its growing age from the spawn's metadata (`None`: the watcher's default 0), and
    /// a remote mob's spawn box kept. An ageable takes its age's size at the end of its first
    /// living update and a wither skeleton its own at the start of it, as java17 sizes them
    /// (`EntityAgeable.onLivingUpdate:110-117`, `EntitySkeleton.onLivingUpdate:156-159`), each
    /// keeping the box's min corner ([`super::living_v5::MovedBox`]).
    pub(crate) fn init_v5(&mut self, world: &World, network_id: i32, age: Option<i32>) -> bool {
        let Some(tracked) = self.by_network_id.get_mut(&network_id) else {
            return false;
        };
        let base = mc_world::v5::geometry_v5(entity_kind_v5(tracked.kind))
            .map_or((tracked.base_width, tracked.base_height), |geometry| {
                (geometry.width, geometry.height)
            });
        tracked.v5 = Some(Box::new(TrackedV5 {
            base,
            died: false,
            age,
            hanging: None,
            moved_box: None,
            rider_living: false,
        }));
        (tracked.base_width, tracked.base_height) = base;
        (tracked.width, tracked.height) = base;
        if matches!(
            tracked.kind.entity_type(),
            Some(EntityType::Slime | EntityType::LavaSlime)
        ) {
            refresh_living_dimensions_v5(world, tracked);
        }
        super::living_v5::keep_spawn_box(world, tracked);
        true
    }

    /// Keep the growing age a 1.7.10 `S1C` carried; the client tick sizes the entity from it.
    pub(crate) fn set_age_v5(&mut self, network_id: i32, age: i32) {
        if let Some(v5) = self
            .by_network_id
            .get_mut(&network_id)
            .and_then(|tracked| tracked.v5.as_mut())
        {
            v5.age = Some(age);
        }
    }

    /// The end of java17 `EntityPlayer.onDeath` (`entity/player/EntityPlayer.java:583-612`) on a
    /// remote player of a 1.7.10 connection, run by `S19` opcode 3 after the pose the 1.8.9 path
    /// gives it (`setSize(0.2F, 0.2F)`, `setPosition(posX, posY, posZ)` with the old `yOffset`,
    /// the kick): `yOffset = 0.1F` (`:610`). It stays until a sleep or a wake writes it again
    /// ([`current_y_offset_v5`]), so the server's moves of the body land 0.1 below their `posY`.
    ///
    /// `posY` stays where it was, and the box follows the new offset at the next `setPosition`
    /// (the next step of `EntityOtherPlayerMP.onLivingUpdate`'s ease), while the body is drawn at
    /// `posY - yOffset` at once (`RenderPlayer.doRender`, `client/renderer/entity/
    /// RenderPlayer.java:138`). The tracker keeps box bottoms, so it moves the position, the
    /// eased-to target and the previous tick's position by the change in offset here: the steps
    /// of an ease under way and the drawing then match java17's; only a body that is not easing
    /// is picked at its new box until a move reaches it, where java17 still has the old one.
    /// `false` for anything but a 1.7.10 connection's remote player.
    pub(crate) fn die_v5(&mut self, world: &World, network_id: i32) -> bool {
        let Some(tracked) = self.by_network_id.get_mut(&network_id) else {
            return false;
        };
        if tracked.kind != TrackedKind::Player {
            return false;
        }
        let before = current_y_offset_v5(tracked);
        let Some(v5) = tracked.v5.as_mut() else {
            return false;
        };
        v5.died = true;
        let shift = DVec3::new(0.0, before - current_y_offset_v5(tracked), 0.0);
        if let Ok(mut current) = world.ecs.get::<&mut Position>(tracked.entity) {
            current.0 += shift;
        }
        tracked.target_pos += shift;
        tracked.last_tick_pos += shift;
        true
    }

    /// java17 `EntityAgeable.addGrowth` (`entity/EntityAgeable.java:79-90`), run on the client by
    /// a local feed prediction: the growing age the server last sent rises by `growth * 20`,
    /// capped at 0, then `setGrowingAge` stores it (index 12 keeps its sign, as every 1.7.10 age
    /// is stored) and resizes the entity. A foal is still a foal unless it was near grown up,
    /// where 1.8.9's client, which knows only the sign, makes any foal an adult
    /// ([`EntityTracker::apply_client_horse_item`]). `false` for another generation or an entity
    /// a 1.8.9 connection spawned.
    pub(crate) fn add_growth_v5(
        &mut self,
        world: &mut World,
        network_id: i32,
        expected_entity: mc_world::Entity,
        growth: i32,
    ) -> bool {
        let Some(tracked) = self.by_network_id.get_mut(&network_id) else {
            return false;
        };
        if tracked.entity != expected_entity {
            return false;
        }
        let Some(v5) = tracked.v5.as_mut() else {
            return false;
        };
        let age = v5
            .age
            .unwrap_or(0)
            .wrapping_add(growth.wrapping_mul(20))
            .min(0);
        v5.age = Some(age);
        if let Ok(mut metadata) = world.ecs.get::<&mut Metadata>(expected_entity) {
            metadata.set(
                12,
                mc_world::entity::MetadataValue::Byte(age.signum() as i8),
            );
        }
        refresh_living_dimensions_v5(world, tracked);
        true
    }

    /// Put a 1.7.10 hanging entity where `EntityHanging.setDirection` puts it
    /// ([`hanging_position_v5`]); the tracker then keeps it there instead of deriving the 1.8.9
    /// position from its block. The frame's column is where it now is (0.5625 out of the wall, so
    /// possibly the next column), as for any other spawn ([`Self::rehome_v5`]).
    pub(crate) fn place_hanging_v5(
        &mut self,
        world: &mut World,
        network_id: i32,
        position: DVec3,
    ) -> bool {
        let Some(tracked) = self.by_network_id.get_mut(&network_id) else {
            return false;
        };
        let Some(v5) = tracked.v5.as_mut() else {
            return false;
        };
        v5.hanging = Some(position);
        if let Ok(mut current) = world.ecs.get::<&mut Position>(tracked.entity) {
            current.0 = position;
        }
        tracked.target_pos = position;
        tracked.last_tick_pos = position;
        self.rehome_v5(world, network_id, position);
        true
    }

    /// File a generation under the column of `position`, its new place: resident if that column
    /// is loaded, else queued for it, the rule the tracker's spawn queue applies to every spawn
    /// (see [`Self::readmit_if_loaded_v5`] for how 1.7.10 itself differs).
    fn rehome_v5(&mut self, world: &World, network_id: i32, position: DVec3) {
        let chunk = BlockPos::from_vec3(position).chunk_pos();
        let Some(tracked) = self.by_network_id.get_mut(&network_id) else {
            return;
        };
        if tracked.resident {
            tracked.resident_chunk = chunk;
            if !world.is_chunk_loaded(chunk) {
                self.park_entity(network_id, chunk);
            }
        } else if world.is_chunk_loaded(chunk) {
            self.unqueue_parked(network_id);
            if let Some(tracked) = self.by_network_id.get_mut(&network_id) {
                tracked.resident = true;
                tracked.resident_chunk = chunk;
            }
            self.join_list(network_id);
        } else {
            self.unqueue_parked(network_id);
            if let Some(tracked) = self.by_network_id.get_mut(&network_id) {
                tracked.resident_chunk = chunk;
            }
            self.pending_by_chunk
                .entry(chunk)
                .or_default()
                .push(network_id);
        }
    }

    /// java17 `NHPC.handleEntityMetadata` on a tracked entity: [`Self::apply_metadata`] entry by
    /// entry, except that a slime's or magma cube's size byte (16) has no watcher callback in
    /// 1.7.10 (`DataWatcher.updateWatchedObjectsFromList` calls `func_145781_i`, which only
    /// `EntityHanging` and `EntityMinecartCommandBlock` override; java17
    /// `entity/DataWatcher.java:322-341`): the byte is stored without 1.8.9's resize, yaw snap
    /// and splash (java18 `EntitySlime.onDataWatcherUpdate`), and the client tick sizes the slime
    /// from it ([`refresh_living_dimensions_v5`]).
    pub(crate) fn apply_metadata_v5(
        &mut self,
        world: &mut World,
        network_id: i32,
        entries: &[MetadataEntry],
    ) -> bool {
        let Some(tracked) = self.by_network_id.get(&network_id) else {
            return false;
        };
        let slime = matches!(
            tracked.kind,
            TrackedKind::Type(EntityType::Slime | EntityType::LavaSlime)
        );
        for entry in entries {
            if !slime || entry.index != 16 {
                if !self.apply_metadata_entry(world, network_id, std::slice::from_ref(entry)) {
                    return false;
                }
                continue;
            }
            let Some(tracked) = self.by_network_id.get_mut(&network_id) else {
                return false;
            };
            let Ok(mut metadata) = world.ecs.get::<&mut Metadata>(tracked.entity) else {
                return false;
            };
            merge_registered_metadata(tracked.kind, &mut metadata, std::slice::from_ref(entry));
            tracked.status_sound_slime_size = Watched::new(tracked.kind, &metadata).slime_size();
        }
        // java17's renderers read the watcher live too (`RendererLivingEntity.renderModel`).
        self.refresh_live_watched_facts(world, network_id);
        true
    }

    /// `S14`-`S17` for a remote entity: java17 `handleEntityMovement` (`:508-524`). `delta` is
    /// added to the integer server position; `look` is the packet's rotation when it carries one
    /// (else the entity's current one, as in 1.8.9).
    pub(crate) fn apply_relative_move_v5(
        &mut self,
        world: &mut World,
        network_id: i32,
        delta: [i8; 3],
        look: Option<(f32, f32)>,
    ) -> bool {
        let boats = self.boats_to_lift_over(world, network_id);
        let Some(tracked) = self.by_network_id.get_mut(&network_id) else {
            return false;
        };
        for (server, step) in tracked.server_pos.iter_mut().zip(delta) {
            *server = server.wrapping_add(i32::from(step));
        }
        if tracked.kind.entity_type() == Some(EntityType::ItemFrame) {
            tracked.item_frame_anchor = Some(BlockPos::from_vec3(tracked.server_position()));
        }
        let (yaw, pitch) = look.unwrap_or_else(|| current_rotation(world, tracked));
        let server = tracked.server_position();
        let target = DVec3::new(
            server.x,
            box_bottom(server.y, current_y_offset_v5(tracked)),
            server.z,
        );
        if hanging_v5(tracked).is_some() {
            move_hanging_v5(world, tracked, target, yaw, pitch);
        } else {
            let target = painting_target_position(world, tracked, target);
            let taken = set_target(world, tracked, target, yaw, pitch, false, &boats);
            if let Some(boat) = tracked.boat.as_mut().filter(|_| taken) {
                boat.target_pos_y_v5 = server.y;
            }
        }
        self.readmit_if_loaded_v5(world, network_id);
        true
    }

    /// `S18` for a remote entity: java17 `handleEntityTeleport` (`:482-498`). The target is
    /// `y / 32 + 0.015625` whatever the current position; the yaw and pitch are the packet's.
    pub(crate) fn apply_teleport_v5(
        &mut self,
        world: &mut World,
        network_id: i32,
        server_pos: [i32; 3],
        yaw: f32,
        pitch: f32,
    ) -> bool {
        let boats = self.boats_to_lift_over(world, network_id);
        let Some(tracked) = self.by_network_id.get_mut(&network_id) else {
            return false;
        };
        tracked.server_pos = server_pos;
        if tracked.kind.entity_type() == Some(EntityType::ItemFrame) {
            tracked.item_frame_anchor = Some(BlockPos::from_vec3(tracked.server_position()));
        }
        let pos_y = f64::from(server_pos[1]) / FIXED_POINT_SCALE + 0.015_625;
        let target = DVec3::new(
            f64::from(server_pos[0]) / FIXED_POINT_SCALE,
            box_bottom(pos_y, current_y_offset_v5(tracked)),
            f64::from(server_pos[2]) / FIXED_POINT_SCALE,
        );
        if hanging_v5(tracked).is_some() {
            move_hanging_v5(world, tracked, target, yaw, pitch);
        } else {
            let target = painting_target_position(world, tracked, target);
            let taken = set_target(world, tracked, target, yaw, pitch, false, &boats);
            if let Some(boat) = tracked.boat.as_mut().filter(|_| taken) {
                boat.target_pos_y_v5 = pos_y;
            }
        }
        self.readmit_if_loaded_v5(world, network_id);
        true
    }

    /// Put a freshly spawned generation where its 1.7.10 constructor put it (`position` is the
    /// box bottom), keeping its wire `serverPos`. The spawn queue follows the new position
    /// ([`Self::rehome_v5`]).
    pub(crate) fn place_spawn_v5(
        &mut self,
        world: &mut World,
        network_id: i32,
        position: DVec3,
    ) -> bool {
        let Some(tracked) = self.by_network_id.get_mut(&network_id) else {
            return false;
        };
        if let Ok(mut current) = world.ecs.get::<&mut Position>(tracked.entity) {
            current.0 = position;
        }
        tracked.target_pos = position;
        tracked.last_tick_pos = position;
        let spawn_y = tracked.server_position().y;
        if let Some(boat) = tracked.boat.as_mut() {
            boat.target_pos = position;
            // The constructor's `setPosition(x, y + (double)yOffset, z)`.
            super::boat_v5::set_pos_y(boat, spawn_y + y_offset_v5(tracked.kind));
        }
        if let Some(minecart) = tracked.minecart.as_mut() {
            minecart.target_pos = position;
        }
        self.rehome_v5(world, network_id, position);
        true
    }

    /// The head yaw of a 1.7.10 `S0F`: java17 `handleSpawnMob` (`:737`) sets
    /// `rotationYawHead` only. `renderYawOffset` keeps its field default, 0 (java17
    /// `EntityLivingBase.<init>` does not set it), where 1.8.9 also turns the body to the head.
    pub(crate) fn apply_spawn_head_look_v5(&mut self, network_id: i32, head_yaw: f32) -> bool {
        let Some(tracked) = self.by_network_id.get_mut(&network_id) else {
            return false;
        };
        tracked.head_yaw = head_yaw;
        tracked.render.head_yaw = head_yaw;
        tracked.render.prev_head_yaw = head_yaw;
        tracked.render.body_yaw = 0.0;
        tracked.render.prev_body_yaw = 0.0;
        tracked.body.prev_render_yaw_head = head_yaw;
        true
    }

    /// A queued generation that a move put into a loaded column joins the world.
    ///
    /// 1.7.10 queues nothing: its client chunk provider reports every column present (java17
    /// `ChunkProviderClient.chunkExists`, `client/multiplayer/ChunkProviderClient.java:33-36`), so
    /// an entity spawned where the server sent no column, such as an XP orb at its raw
    /// coordinates, ticks out there until a move brings it back. This tracker keeps such a
    /// generation in its spawn queue, unticked, and lets it in here, once a move puts it in a
    /// column the player has: what the player sees is the same; the motion it would have gathered
    /// out there is not modelled.
    fn readmit_if_loaded_v5(&mut self, world: &World, network_id: i32) {
        let Some(tracked) = self.by_network_id.get(&network_id) else {
            return;
        };
        if tracked.resident {
            return;
        }
        let chunk = BlockPos::from_vec3(current_position(world, tracked)).chunk_pos();
        if world.is_chunk_loaded(chunk) {
            let _ = self.activate_chunk(world, chunk);
        }
    }
}

#[cfg(test)]
mod tests {
    use mc_data::{block_by_name, BlockState};
    use mc_math::ChunkPos;
    use uuid::Uuid;

    use super::*;

    const BED_AT: BlockPos = BlockPos::new(8, 65, 8);
    const PLAYER: i32 = 44;

    /// Column (0, 0) loaded with stone at y 64 under x and z 7..=9, a bed foot facing `direction`
    /// at [`BED_AT`] and a remote player above it, a 1.7.10 connection's when `v5`.
    fn bedroom(direction: u8, v5: bool) -> (World, EntityTracker) {
        let mut world = World::new();
        world.load_empty_chunk(ChunkPos::new(0, 0));
        let stone = BlockState::new(block_by_name("stone").expect("stone"), 0);
        for x in 7..=9 {
            for z in 7..=9 {
                world.set_block(BlockPos::new(x, 64, z), stone);
            }
        }
        let bed = BlockState::new(block_by_name("bed").expect("bed"), direction);
        world.set_block(BED_AT, bed);
        let mut tracker = EntityTracker::new();
        tracker.spawn(
            &mut world,
            PLAYER,
            TrackedKind::Player,
            Some(Uuid::from_u128(44)),
            [8 * 32, 70 * 32, 8 * 32],
            0.0,
            0.0,
            DVec3::ZERO,
            Metadata::new(),
        );
        if v5 {
            assert!(tracker.init_v5(&world, PLAYER, None));
        }
        (world, tracker)
    }

    fn position(world: &World, tracker: &EntityTracker) -> DVec3 {
        let tracked = tracker.get(PLAYER).expect("tracked");
        world
            .ecs
            .get::<&Position>(tracked.entity)
            .expect("position")
            .0
    }

    /// java17 `EntityPlayer.sleepInBedAt`: the sleeper's `posY` is `(float)y + 0.9375F` with
    /// `yOffset` 0.2F, so its box starts at `y + 0.9375 - 0.2F`, 0.05 above java18's `y +
    /// 0.6875F` (the control); x and z are summed in `float`, the render offset follows the bed.
    #[test]
    fn a_remote_1_7_10_sleeper_lies_0_05_higher() {
        let box_bottom = f64::from(65.0_f32 + 0.9375) - f64::from(0.2_f32);
        for (direction, (dx, dz), render_offset) in [
            (0, (0.5_f32, 0.9_f32), DVec3::new(0.0, 0.0, -1.8)),
            (1, (0.1, 0.5), DVec3::new(1.8, 0.0, 0.0)),
            (2, (0.5, 0.1), DVec3::new(0.0, 0.0, 1.8)),
            (3, (0.9, 0.5), DVec3::new(-1.8, 0.0, 0.0)),
        ] {
            let (mut world, mut tracker) = bedroom(direction, true);
            assert!(tracker.enter_bed(&mut world, PLAYER, BED_AT));
            let expected = DVec3::new(f64::from(8.0_f32 + dx), box_bottom, f64::from(8.0_f32 + dz));
            assert_eq!(
                position(&world, &tracker),
                expected,
                "direction {direction}"
            );
            let tracked = tracker.get(PLAYER).expect("tracked");
            assert_eq!(tracked.target_pos, expected);
            assert!(tracked.sleeping);
            assert_eq!(tracked.sleeping_at, Some(BED_AT));
            assert_eq!(tracked.dimensions(), (0.2, 0.2));
            assert_eq!(tracked.render_offset, render_offset);

            let (mut world, mut tracker) = bedroom(direction, false);
            assert!(tracker.enter_bed(&mut world, PLAYER, BED_AT));
            let control = position(&world, &tracker).y;
            assert_eq!(control, 65.6875, "1.8.9 control");
            assert!((box_bottom - control - 0.05).abs() < 1e-6);
        }
    }

    /// java17 reads the bed's direction whenever `0 <= y < 256` (a client's
    /// `World.blockExists`): in a column never sent the bed reads metadata 0 and the sleeper lies
    /// south, where 1.8.9 centres it (the control). Outside that range (a bed above y 127 comes as
    /// a negative byte) the sleeper is centred and keeps the render offset it had.
    #[test]
    fn a_1_7_10_sleeper_faces_south_in_an_unsent_column_and_is_centred_out_of_range() {
        let unsent = BlockPos::new(100, 65, 100);
        let (mut world, mut tracker) = bedroom(1, true);
        assert!(tracker.enter_bed(&mut world, PLAYER, unsent));
        let lying = position(&world, &tracker);
        assert_eq!((lying.x, lying.z), (100.5, f64::from(100.0_f32 + 0.9)));
        let south = DVec3::new(0.0, 0.0, -1.8);
        assert_eq!(tracker.get(PLAYER).expect("tracked").render_offset, south);

        let negative = BlockPos::new(8, -56, 8);
        assert!(tracker.enter_bed(&mut world, PLAYER, negative));
        let centred = DVec3::new(8.5, f64::from(-56.0_f32 + 0.9375) - f64::from(0.2_f32), 8.5);
        assert_eq!(position(&world, &tracker), centred);
        let tracked = tracker.get(PLAYER).expect("tracked");
        assert_eq!(tracked.render_offset, south, "kept");

        let (mut world, mut tracker) = bedroom(1, false);
        assert!(tracker.enter_bed(&mut world, PLAYER, unsent));
        let lying = position(&world, &tracker);
        assert_eq!((lying.x, lying.z), (100.5, 100.5), "1.8.9 control");
    }

    /// java17 keeps `yOffset` at 0.2F while the player sleeps, so the server's teleport or move
    /// of the sleeper lands 0.2 below its `posY`; the wake's `resetHeight()` makes it 0 again.
    #[test]
    fn a_sleeping_1_7_10_player_moves_0_2_below_its_pos_y() {
        let (mut world, mut tracker) = bedroom(0, true);
        assert!(tracker.enter_bed(&mut world, PLAYER, BED_AT));
        // The server's sleeper is at `posY` 65.9375, sent as `floor(65.9375 * 32)`.
        let server = [8 * 32 + 16, 2110, 8 * 32 + 29];
        let sleep_offset = f64::from(0.2_f32);
        assert!(tracker.apply_teleport_v5(&mut world, PLAYER, server, 0.0, 0.0));
        let target = |tracker: &EntityTracker| tracker.get(PLAYER).expect("tracked").target_pos.y;
        assert_eq!(target(&tracker), 2110.0 / 32.0 + 0.015_625 - sleep_offset);
        assert!(tracker.apply_relative_move_v5(&mut world, PLAYER, [0, 0, 0], None));
        assert_eq!(target(&tracker), 2110.0 / 32.0 - sleep_offset);

        assert!(tracker.wake_from_bed(&mut world, PLAYER));
        assert!(tracker.apply_relative_move_v5(&mut world, PLAYER, [0, 0, 0], None));
        assert_eq!(target(&tracker), 2110.0 / 32.0, "awake: no offset");
    }

    /// java17 `EntityPlayer.onDeath` leaves `posY` and sets `yOffset = 0.1F`; the next step of
    /// the ease (`EntityOtherPlayerMP.onLivingUpdate`) puts the box at the eased `posY` minus
    /// 0.1F. A later sleep writes 0.2F and a wake 0 (`resetHeight`); a death in bed takes the
    /// box from 0.2F to 0.1F below `posY`. A 1.8.9 connection's player has no `yOffset` (the
    /// control).
    #[test]
    fn a_dying_1_7_10_player_takes_yoffset_0_1_until_a_sleep_or_a_wake() {
        let death = f64::from(0.1_f32);
        let (mut world, mut tracker) = bedroom(0, true);
        let y_offset =
            |tracker: &EntityTracker| current_y_offset_v5(tracker.get(PLAYER).expect("tracked"));
        // Easing from `posY` 70 to 71 when the status arrives.
        assert!(tracker.apply_teleport_v5(&mut world, PLAYER, [256, 71 * 32, 256], 0.0, 0.0));
        let goal = 71.015_625;
        assert!(tracker.die_v5(&world, PLAYER));
        assert_eq!(y_offset(&tracker), death);
        assert_eq!(
            position(&world, &tracker).y,
            70.0 - death,
            "drawn 0.1 lower at once"
        );
        // java17 draws `lastTickPosY + (posY - lastTickPosY) * partialTicks - yOffset`
        // (`RenderManager.renderEntityStatic`, `client/renderer/entity/RenderManager.java:252`;
        // `RenderPlayer.doRender` `:138`), and the death keeps both positions: every frame of
        // the death tick is drawn 0.1 lower too.
        let tracked = tracker.get(PLAYER).expect("tracked");
        for partial_ticks in [0.0, 0.5] {
            let drawn = tracked.render_position(&world, partial_ticks).y;
            assert_eq!(drawn, 70.0 - death, "a frame at {partial_ticks}");
        }
        tracker.tick_interpolation(&mut world);
        let java_step = 70.0 + (goal - 70.0) / 3.0 - death;
        assert!((position(&world, &tracker).y - java_step).abs() < 1e-12);
        assert!(
            tracker.die_v5(&world, PLAYER),
            "a second status 3 changes nothing"
        );
        assert!((position(&world, &tracker).y - java_step).abs() < 1e-12);

        assert!(tracker.enter_bed(&mut world, PLAYER, BED_AT));
        assert_eq!(y_offset(&tracker), f64::from(0.2_f32));
        let in_bed = position(&world, &tracker).y;
        assert!(tracker.die_v5(&world, PLAYER));
        assert_eq!(y_offset(&tracker), death, "a death in bed");
        assert_eq!(
            position(&world, &tracker).y,
            in_bed + (f64::from(0.2_f32) - death)
        );
        assert!(tracker.wake_from_bed(&mut world, PLAYER));
        assert_eq!(y_offset(&tracker), 0.0, "the wake's resetHeight");

        let (world, mut tracker) = bedroom(0, false);
        assert!(!tracker.die_v5(&world, PLAYER));
        assert_eq!(position(&world, &tracker).y, 70.0, "1.8.9 control");
    }

    /// java17 `RenderItemFrame.doRender` draws a frame at the centre of the block in front of its
    /// wall: a 1.7.10 frame, posed 1/32 further out than 1.8.9's, is drawn from the 1.8.9 pose of
    /// that block, to which the renderer adds 0.46875 to reach the centre. A 1.8.9 frame (the
    /// control) has no 1.7.10 pose and keeps its own.
    #[test]
    fn a_1_7_10_item_frame_is_drawn_against_its_wall() {
        let mut world = World::new();
        world.load_empty_chunk(ChunkPos::new(0, 0));
        let mut tracker = EntityTracker::new();
        let wall = BlockPos::new(5, 70, 5);
        let frame = TrackedKind::Type(EntityType::ItemFrame);
        for (direction, facing) in [
            (0, Facing::South),
            (1, Facing::West),
            (2, Facing::North),
            (3, Facing::East),
        ] {
            tracker.spawn(
                &mut world,
                60,
                frame,
                None,
                [5 * 32, 70 * 32, 5 * 32],
                0.0,
                0.0,
                DVec3::ZERO,
                Metadata::new(),
            );
            let tracked = tracker.get(60).expect("tracked");
            let control = item_frame_render_pose_v5(tracked, DVec3::ZERO, facing);
            assert_eq!(control, None, "a 1.8.9 frame");

            assert!(tracker.init_v5(&world, 60, None));
            let pose = hanging_position_v5(wall, direction, 9, 9);
            assert!(tracker.place_hanging_v5(&mut world, 60, pose));
            let tracked = tracker.get(60).expect("tracked");
            let drawn = item_frame_render_pose_v5(tracked, pose, facing).expect("a 1.7.10 frame");
            let (dx, _, dz) = facing.offset();
            let out = DVec3::new(f64::from(dx), 0.0, f64::from(dz));
            let front = wall.offset(facing, 1);
            let centre = DVec3::new(
                f64::from(front.x) + 0.5,
                f64::from(front.y) + 0.5,
                f64::from(front.z) + 0.5,
            );
            assert_eq!(drawn + out * 0.46875, centre, "{facing:?}");
            assert_eq!(pose - drawn, out * 0.03125, "{facing:?}");
        }
    }

    /// java17 `BlockBed.getSafeExitLocation` frees a cell whose two blocks are not opaque: glass
    /// in the first cell takes the waking 1.7.10 player, where java18 (not solid, the control)
    /// moves on to the next cell. Both stand 0.1 above the cell's floor, summed in `float`.
    #[test]
    fn a_waking_1_7_10_player_takes_the_1_7_10_safe_exit() {
        let glass = BlockState::new(block_by_name("glass").expect("glass"), 0);
        for (v5, exit_z) in [(true, 7.5), (false, 8.5)] {
            let (mut world, mut tracker) = bedroom(0, v5);
            world.set_block(BlockPos::new(7, 65, 7), glass);
            assert!(tracker.enter_bed(&mut world, PLAYER, BED_AT));
            assert!(tracker.wake_from_bed(&mut world, PLAYER));
            let tracked = tracker.get(PLAYER).expect("tracked");
            assert!(!tracked.sleeping);
            assert_eq!(tracked.dimensions(), (0.6, 1.8));
            let exit = DVec3::new(7.5, f64::from(65.0_f32 + 0.1), exit_z);
            assert_eq!(position(&world, &tracker), exit, "1.7.10: {v5}");
            assert_eq!(tracker.get(PLAYER).expect("tracked").target_pos, exit);
        }
    }
}
