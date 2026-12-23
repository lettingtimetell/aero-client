//! Boats as obstacles to the other entities.
//!
//! `World.getCollidingBoundingBoxes` adds to the blocks the box of every entity around whose
//! `getCollisionBoundingBox()` is not null (java18 `World.java:1307-1325`, java17 `:1335-1350`),
//! and the only such entity a client moves others against is a boat. So a dropped item, an
//! experience orb, primed TNT, a falling block, a rocket, a fishing hook, a squid or a ghast, and
//! in 1.7.10 any mob, comes to rest on a boat or against its side, as the player does. The same
//! list lifts an entity that a packet puts into a boat onto it (`Entity.setPositionAndRotation2`,
//! java18 `:2013-2034`, java17 `:1589-1612`).

use mc_data::EntityType;
use mc_math::{Aabb, Axis, DVec3};
use mc_physics::EntityCollisionCandidate;
use mc_world::entity::Velocity;
use mc_world::tileent::PistonPush;
use mc_world::World;
use uuid::Uuid;

use super::{
    entity_bounding_box, has_local_collision_box, move_boat, projectile_v5,
    ArrowCollisionCandidate, BoatNeighbours, EntityTracker, PlayerList, TrackedEntity, TrackedKind,
};

/// An entity a packet removed (an S13, a pickup, a spawn that takes its id), which its chunk's list
/// still holds: `World.removeEntity` only marks it dead, and `World.updateEntities` takes it out of
/// the list as its walk comes to its place (java18 `World.java:1199-1219`, `:1714-1727`; java17
/// `:1248-1268`, `:1735-1746`), so until then every move meets it where it was: the local player's,
/// whose turn comes first, and those of the entities listed before it.
#[derive(Debug, Clone, Copy)]
pub(super) struct RemovedEntity {
    /// Its [`TrackedEntity::list_seq`].
    list_seq: u64,
    bb: Aabb,
    boat: bool,
    /// A player's, whose game mode the 1.8.9 query asks.
    player: Option<Uuid>,
}

impl RemovedEntity {
    /// What it is to a move other than a boat's: an obstacle if it was a boat.
    pub(super) fn obstacle(&self) -> Option<EntityCollisionCandidate> {
        self.boat
            .then(|| EntityCollisionCandidate::new(self.bb, Some(self.bb)))
    }
}

/// The boxes of the boats in loaded columns at this point of the entity walk: a boat listed before a
/// mover is met where it now is, one listed after it where it was. Empty without a boat, and then it
/// costs nothing.
#[derive(Debug, Default)]
pub(super) struct BoatBoxes {
    /// The boats' network ids, one per box.
    pub(super) ids: Vec<i32>,
    /// The boats' boxes, then those of the removed boats the walk has not come to.
    pub(super) boxes: Vec<EntityCollisionCandidate>,
    /// Those boats' places in the list, the first of them last: there the walk takes them off.
    removed_boats: Vec<u64>,
    /// The other removed entities' places and boxes, which are in the way of a boat alone; the
    /// first of them last.
    pub(super) removed_others: Vec<(u64, Aabb)>,
}

impl BoatBoxes {
    /// The boats' boxes before the walk.
    pub(super) fn gather(tracker: &EntityTracker, world: &World, players: &PlayerList) -> Self {
        let mut boats = Self::default();
        for (network_id, tracked) in tracker.iter_in_columns() {
            if has_local_collision_box(tracked.kind) {
                let bb = entity_bounding_box(world, tracked);
                boats.ids.push(network_id);
                boats
                    .boxes
                    .push(EntityCollisionCandidate::new(bb, Some(bb)));
            }
        }
        let mut removed: Vec<&RemovedEntity> = tracker.removed.iter().collect();
        removed.sort_unstable_by_key(|gone| std::cmp::Reverse(gone.list_seq));
        for gone in removed {
            if let Some(obstacle) = gone.obstacle() {
                boats.boxes.push(obstacle);
                boats.removed_boats.push(gone.list_seq);
            } else if !gone.spectates(players) {
                boats.removed_others.push((gone.list_seq, gone.bb));
            }
        }
        boats
    }

    /// The walk has come to the entity at `list_seq`: what was removed before it is out of the
    /// lists.
    pub(super) fn come_to(&mut self, list_seq: u64) {
        while let Some(&(place, _)) = self.removed_others.last() {
            if place > list_seq {
                break;
            }
            self.removed_others.pop();
        }
        while let Some(&place) = self.removed_boats.last() {
            if place >= list_seq {
                break;
            }
            self.removed_boats.pop();
            self.boxes.pop();
        }
    }

    /// A boat's turn in the walk is over: the next movers meet it where it now is.
    pub(super) fn moved(&mut self, world: &World, network_id: i32, boat: &TrackedEntity) {
        if let Some(index) = self.ids.iter().position(|&id| id == network_id) {
            let bb = entity_bounding_box(world, boat);
            self.boxes[index] = EntityCollisionCandidate::new(bb, Some(bb));
        }
    }

    /// The box the boat `network_id` has now.
    pub(super) fn of(
        ids: &[i32],
        boxes: &[EntityCollisionCandidate],
        network_id: i32,
    ) -> Option<Aabb> {
        let index = ids.iter().position(|&id| id == network_id)?;
        boxes.get(index)?.collision_box
    }
}

impl TrackedEntity {
    /// Whether it is a boat the client moves.
    pub(super) fn asks(&self) -> bool {
        self.boat.is_some_and(|boat| !boat.empty)
    }
}

impl RemovedEntity {
    /// `EntitySelectors.NOT_SPECTATING`, which a 1.7.10 query does not have.
    fn spectates(&self, players: &PlayerList) -> bool {
        self.player.is_some_and(|uuid| {
            players
                .get(&uuid)
                .is_some_and(|info| info.game_mode == mc_protocol::play::s2c::GameMode::Spectator)
        })
    }
}

impl EntityTracker {
    /// `TileEntityPiston.launchWithSlimeBlock` (java18 `:97-145`; java17 `:86-118`) on the
    /// boats in a moving block's way. Java moves every entity there, on a client too; the server's
    /// own moves bring the other kinds along, but a boat the client moves ignores those, which
    /// come in steps of less than a block. `local_player` is the player's box, `None` for a
    /// spectator. Returns how far the boat that carries him had fallen, if the push landed it: it
    /// calls `fall` on him.
    pub(crate) fn push_boats(
        &mut self,
        world: &World,
        players: &PlayerList,
        local_player: Option<Aabb>,
        push: &PistonPush,
    ) -> Option<f32> {
        let in_its_way = |id: &i32| {
            self.get_in_column(*id)
                .is_some_and(|boat| entity_bounding_box(world, boat).intersects_with(&push.area))
        };
        let mut hit: Vec<i32> = self
            .boats
            .iter()
            .copied()
            .filter(|id| in_its_way(id))
            .collect();
        if hit.is_empty() {
            return None;
        }
        let mut local_fall = None;
        hit.sort_by_key(|id| self.get(*id).map(|boat| boat.list_seq));
        let (x, y, z) = push.facing.offset();
        let spectators = self.spectator_players(players);
        for network_id in hit {
            if push.slime {
                let Some(boat) = self.get(network_id) else {
                    continue;
                };
                if let Ok(mut velocity) = world.ecs.get::<&mut Velocity>(boat.entity) {
                    match push.facing.axis() {
                        Axis::X => velocity.0.x = f64::from(x),
                        Axis::Y => velocity.0.y = f64::from(y),
                        Axis::Z => velocity.0.z = f64::from(z),
                    }
                }
                continue;
            }
            let boats = BoatBoxes::gather(self, world, players);
            let mut candidates = self.arrow_collision_candidates(world);
            let Some(v5) = self.get(network_id).map(|boat| boat.v5.is_some()) else {
                continue;
            };
            if v5 {
                candidates = self.projectile_candidates_v5(world, &candidates);
            }
            let border = self.collision_border;
            let Some(tracked) = self.by_network_id.get_mut(&network_id) else {
                continue;
            };
            let Some(mut boat) = tracked.boat else {
                continue;
            };
            let motion = world.ecs.get::<&Velocity>(tracked.entity).map(|v| v.0);
            let mut velocity = motion.unwrap_or(DVec3::ZERO);
            let distance = f64::from(push.amount);
            let by = DVec3::new(
                distance * f64::from(x),
                distance * f64::from(y),
                distance * f64::from(z),
            );
            let neighbours = BoatNeighbours {
                candidates: &candidates,
                local_player,
                spectators: &spectators,
                border,
                boat_ids: &boats.ids,
                boats: &boats.boxes,
                removed: &[],
            };
            let (_, landed) = move_boat(world, tracked, &mut boat, by, &mut velocity, neighbours);
            tracked.boat = Some(boat);
            if let Ok(mut component) = world.ecs.get::<&mut Velocity>(tracked.entity) {
                component.0 = velocity;
            }
            // `Entity.fall` calls the rider's.
            if landed.is_some() && tracked.local_rider_occupied {
                local_fall = landed;
            }
        }
        local_fall
    }

    /// How many boats the client moves: those ask for every entity in their way.
    pub(super) fn boats_that_ask(&self) -> usize {
        let boats = self.boats.iter().filter_map(|id| self.get(*id));
        boats.filter(|boat| boat.asks()).count()
    }

    /// A packet is about to remove `network_id`: note what its chunk's list goes on holding until
    /// the walk comes to it ([`RemovedEntity`]), if it is a boat or there is a boat for which the
    /// client asks ([`Self::boats_that_ask`]).
    pub(super) fn keep_removed_until_its_turn(
        &mut self,
        world: &World,
        network_id: i32,
        boats_that_ask: impl FnOnce(&Self) -> usize,
    ) {
        if self.boats.is_empty() {
            return;
        }
        let Some(tracked) = self.get_in_column(network_id) else {
            return;
        };
        let boat = has_local_collision_box(tracked.kind);
        if !boat && boats_that_ask(self) == 0 {
            return;
        }
        let v5 = tracked.v5.is_some();
        let kept = boat || v5;
        let candidate = ArrowCollisionCandidate {
            network_id,
            entity: tracked.entity,
            kind: tracked.kind,
            dead: false,
            marker: false,
            width: tracked.width,
            height: tracked.height,
            kept: kept.then(|| entity_bounding_box(world, tracked)),
        };
        let bb = if boat {
            candidate.kept
        } else {
            projectile_v5::collision_bounds(world, v5, candidate)
        };
        let Some(bb) = bb else {
            return;
        };
        let gone = RemovedEntity {
            list_seq: tracked.list_seq,
            bb,
            boat,
            player: tracked
                .uuid
                .filter(|_| !v5 && tracked.kind == TrackedKind::Player),
        };
        self.removed.push(gone);
    }

    /// The boats' boxes for the lift of an entity a packet snaps. Nothing for a kind that eases or
    /// is not lifted (a living entity, a boat or minecart, an arrow, a painting, a hook).
    pub(super) fn boats_to_lift_over(&self, world: &World, network_id: i32) -> Vec<Aabb> {
        if self.boats.is_empty() && self.removed.is_empty() {
            return Vec::new();
        }
        let lifted = match self.by_network_id.get(&network_id).map(|e| e.kind) {
            Some(TrackedKind::Type(EntityType::Arrow | EntityType::Painting)) => false,
            Some(kind @ TrackedKind::Type(_)) => {
                !kind.interpolates() && !kind.is_minecart() && !has_local_collision_box(kind)
            }
            _ => false,
        };
        if !lifted {
            return Vec::new();
        }
        let gone = self.removed.iter().filter(|gone| gone.boat);
        self.boats
            .iter()
            .filter_map(|id| self.get_in_column(*id))
            .map(|boat| entity_bounding_box(world, boat))
            .chain(gone.map(|gone| gone.bb))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use mc_data::EntityType;
    use mc_math::{BlockPos, ChunkPos, DVec3};
    use mc_world::entity::{Metadata, Position, Velocity};
    use mc_world::World;

    use super::super::{entity_bounding_box, EntityTracker, LocalBoatRider, TrackedKind};
    use super::BoatBoxes;
    use crate::sync::players::PlayerList;

    fn spawn(
        tracker: &mut EntityTracker,
        world: &mut World,
        id: i32,
        kind: TrackedKind,
        v5: bool,
        at: DVec3,
    ) -> mc_world::Entity {
        let entity = tracker.spawn(
            world,
            id,
            kind,
            None,
            [0, 0, 0],
            0.0,
            0.0,
            DVec3::ZERO,
            Metadata::new(),
        );
        if v5 {
            assert!(tracker.init_v5(world, id, None));
        }
        world.ecs.get::<&mut Position>(entity).unwrap().0 = at;
        entity
    }

    /// Every entity a client moves stops on a boat under it and at a boat beside it (java18
    /// `World.java:1307-1325`, java17 `:1335-1350`), as it does not without the boat.
    #[test]
    fn moving_entities_stop_at_a_boat() {
        let fall = |kind: TrackedKind, v5: bool, boat: bool| {
            let mut world = World::new();
            world.load_empty_chunk(BlockPos::new(0, 0, 0).chunk_pos());
            let mut tracker = EntityTracker::new();
            // The boat's box spans 5..5.6 and 7.25..8.75.
            if boat {
                let at = DVec3::new(8.0, 5.0, 8.0);
                spawn(
                    &mut tracker,
                    &mut world,
                    1,
                    TrackedKind::Type(EntityType::Boat),
                    v5,
                    at,
                );
            }
            let at = DVec3::new(8.0, 5.7, 8.0);
            let entity = spawn(&mut tracker, &mut world, 2, kind, v5, at);
            world.ecs.get::<&mut Velocity>(entity).unwrap().0 = DVec3::new(0.0, -0.2, 0.0);
            tracker.tick_interpolation(&mut world);
            let y = world.ecs.get::<&Position>(entity).unwrap().0.y;
            (y, tracker.get(2).unwrap().on_ground)
        };
        use EntityType as T;
        let moved = [
            (T::Item, false),
            (T::Item, true),
            (T::XPOrb, false),
            (T::XPOrb, true),
            (T::PrimedTnt, false),
            (T::PrimedTnt, true),
            (T::FallingSand, false),
            (T::FallingSand, true),
            (T::FireworksRocketEntity, false),
            (T::FireworksRocketEntity, true),
            (T::Squid, false),
            (T::Squid, true),
            (T::Ghast, false),
            (T::Ghast, true),
            (T::Pig, true),
            (T::Zombie, true),
        ];
        let kinds = moved
            .into_iter()
            .map(|(kind, v5)| (TrackedKind::Type(kind), v5))
            .chain([false, true].map(|v5| (TrackedKind::FishingBobber, v5)));
        for (kind, v5) in kinds {
            let (y, on_ground) = fall(kind, v5, true);
            assert!((y - 5.6).abs() < 1e-6, "{kind:?} v5 {v5}: rests at {y}");
            assert!(on_ground, "{kind:?} v5 {v5}");
            let (y, on_ground) = fall(kind, v5, false);
            assert!(y < 5.56, "{kind:?} v5 {v5}: without a boat it is at {y}");
            assert!(!on_ground, "{kind:?} v5 {v5}");
        }
        // A 1.8.9 mob does not move between its packets.
        let (y, _) = fall(TrackedKind::Type(T::Pig), false, true);
        assert_eq!(y, 5.7);
    }

    /// The walk's order: an item listed after a boat meets it where its own update took it, one
    /// listed before it where it was.
    #[test]
    fn a_boat_is_met_where_the_walk_has_it() {
        let run = |item_first: bool| {
            let mut world = World::new();
            world.load_empty_chunk(BlockPos::new(0, 0, 0).chunk_pos());
            let mut tracker = EntityTracker::new();
            let item = TrackedKind::Type(EntityType::Item);
            let boat = TrackedKind::Type(EntityType::Boat);
            let (above, below) = (DVec3::new(8.0, 5.7, 8.0), DVec3::new(8.0, 5.0, 8.0));
            let item = if item_first {
                let entity = spawn(&mut tracker, &mut world, 2, item, false, above);
                spawn(&mut tracker, &mut world, 1, boat, false, below);
                entity
            } else {
                spawn(&mut tracker, &mut world, 1, boat, false, below);
                spawn(&mut tracker, &mut world, 2, item, false, above)
            };
            let boat = tracker.get(1).unwrap().entity;
            world.ecs.get::<&mut Velocity>(boat).unwrap().0 = DVec3::new(0.0, -0.125, 0.0);
            world.ecs.get::<&mut Velocity>(item).unwrap().0 = DVec3::new(0.0, -0.5, 0.0);
            tracker.tick_interpolation(&mut world);
            let y = world.ecs.get::<&Position>(item).unwrap().0.y;
            y
        };
        assert!(
            (run(true) - 5.6).abs() < 1e-6,
            "listed before: {}",
            run(true)
        );
        assert!(
            (run(false) - 5.475).abs() < 1e-6,
            "listed after: {}",
            run(false)
        );
    }

    /// A packet that puts an entity into a boat lifts it onto the boat (java18 `Entity.java:
    /// 2013-2034`, java17 `:1589-1612`): a throwable or a fireball, which do not collide on their
    /// own flight. Arrows override the setter without the lift, and no query finds a boat that left
    /// or whose column did.
    #[test]
    fn a_packet_lifts_a_snapped_entity_onto_a_boat() {
        for v5 in [false, true] {
            let mut world = World::new();
            let column = BlockPos::new(0, 0, 0).chunk_pos();
            world.load_empty_chunk(column);
            let mut tracker = EntityTracker::new();
            let boat = TrackedKind::Type(EntityType::Boat);
            // The boat's box spans 5..5.6 and 7.25..8.75.
            spawn(
                &mut tracker,
                &mut world,
                1,
                boat,
                v5,
                DVec3::new(8.0, 5.0, 8.0),
            );
            for (id, kind) in [(2, EntityType::Snowball), (3, EntityType::Arrow)] {
                let at = DVec3::new(8.0, 9.0, 8.0);
                spawn(
                    &mut tracker,
                    &mut world,
                    id,
                    TrackedKind::Type(kind),
                    v5,
                    at,
                );
            }
            let teleport = |tracker: &mut EntityTracker, world: &mut World, id: i32, z: i32| {
                let to = [8 * 32, 5 * 32 + 8, z];
                let applied = if v5 {
                    tracker.apply_teleport_v5(world, id, to, 0.0, 0.0)
                } else {
                    tracker.apply_teleport(world, id, to, 0.0, 0.0)
                };
                assert!(applied);
                let entity = tracker.get(id).unwrap().entity;
                let y = world.ecs.get::<&Position>(entity).unwrap().0.y;
                y
            };
            let sent = 5.25 + if v5 { 0.015_625 } else { 0.0 };
            let top = 5.0 + f64::from(EntityType::Boat.info().height);
            assert_eq!(
                teleport(&mut tracker, &mut world, 2, 8 * 32),
                top,
                "v5 {v5}"
            );
            assert_eq!(
                teleport(&mut tracker, &mut world, 3, 8 * 32),
                sent,
                "v5 {v5}"
            );
            // Beside the boat, its narrowed box clear of it.
            assert_eq!(teleport(&mut tracker, &mut world, 2, 284), sent, "v5 {v5}");
            let moved = if v5 {
                tracker.apply_relative_move_v5(&mut world, 2, [0, 0, -28], None)
            } else {
                tracker.apply_relative_move(&mut world, 2, [0, 0, -28], None)
            };
            assert!(moved);
            let snowball = tracker.get(2).unwrap().entity;
            assert_eq!(world.ecs.get::<&Position>(snowball).unwrap().0.y, top);

            world.unload_chunk(column);
            tracker.unload_in_chunk(column);
            assert_eq!(
                teleport(&mut tracker, &mut world, 2, 8 * 32),
                sent,
                "v5 {v5}"
            );
            // All of them miss the update that puts them back into the list.
            world.load_empty_chunk(column);
            tracker.tick_interpolation(&mut world);
            assert_eq!(
                teleport(&mut tracker, &mut world, 2, 8 * 32),
                top,
                "v5 {v5}"
            );
            // Gone, and the tick that still held it over.
            assert!(tracker.despawn(&mut world, 1));
            tracker.tick_interpolation(&mut world);
            assert_eq!(
                teleport(&mut tracker, &mut world, 2, 8 * 32),
                sent,
                "v5 {v5}"
            );
        }
    }

    /// `World.removeEntity` leaves the entity in its chunk's list until the walk comes to its place
    /// (java18 `World.java:1199-1219`, `:1714-1727`; java17 `:1248-1268`, `:1735-1746`). So in the
    /// tick after a packet took a boat the local player and the entities listed before the boat
    /// still rest on it, those listed after it fall, and from the next tick on everyone does.
    #[test]
    fn a_removed_boat_carries_until_its_turn() {
        for v5 in [false, true] {
            for (batch, reused) in [(false, false), (true, false), (false, true)] {
                let mut world = World::new();
                world.load_empty_chunk(BlockPos::new(0, 0, 0).chunk_pos());
                let mut tracker = EntityTracker::new();
                let item = TrackedKind::Type(EntityType::Item);
                let boat = TrackedKind::Type(EntityType::Boat);
                let top = 5.0 + f64::from(EntityType::Boat.info().height);
                let at = |x: f64| DVec3::new(x, top, 8.0);
                let before = spawn(&mut tracker, &mut world, 2, item, v5, at(7.6));
                let place = DVec3::new(8.0, 5.0, 8.0);
                spawn(&mut tracker, &mut world, 1, boat, v5, place);
                let after = spawn(&mut tracker, &mut world, 3, item, v5, at(8.4));
                let far = DVec3::new(40.0, 5.0, 8.0);
                spawn(&mut tracker, &mut world, 4, item, v5, far);
                let y = |world: &World, entity| world.ecs.get::<&Position>(entity).unwrap().0.y;
                let obstacles = |tracker: &EntityTracker, world: &World| {
                    let players = PlayerList::new();
                    tracker
                        .local_sweep_collision_candidates(world, -1, &players)
                        .len()
                };
                tracker.tick_interpolation(&mut world);
                assert_eq!((y(&world, before), y(&world, after)), (top, top));
                assert_eq!(obstacles(&tracker, &world), 1);

                if reused {
                    let far = DVec3::new(48.0, 5.0, 8.0);
                    spawn(&mut tracker, &mut world, 1, item, v5, far);
                } else if batch {
                    assert_eq!(tracker.despawn_many(&mut world, &[4, 1]), [true, true]);
                } else {
                    assert!(tracker.despawn(&mut world, 1));
                }
                assert_eq!(obstacles(&tracker, &world), 1, "to the local player");
                tracker.tick_interpolation(&mut world);
                assert_eq!(y(&world, before), top, "listed before it");
                assert!(y(&world, after) < top, "listed after it");
                assert_eq!(obstacles(&tracker, &world), 0);
                tracker.tick_interpolation(&mut world);
                assert!(y(&world, before) < top);
            }
        }
    }

    /// To a boat the client moves every entity is an obstacle, so a removed one is in its way for
    /// its next turn when it is listed before it, and not when it is listed after it. Without such
    /// a boat nothing is kept of what is no boat.
    #[test]
    fn a_removed_entity_stops_a_boat_until_its_turn() {
        for v5 in [false, true] {
            let drive = |boat_first: bool, removed: bool, ridden: bool| {
                let mut world = World::new();
                let mut tracker = EntityTracker::new();
                let boat = TrackedKind::Type(EntityType::Boat);
                let pig = TrackedKind::Type(EntityType::Pig);
                let (at, wall) = (DVec3::new(8.0, 5.0, 8.0), DVec3::new(9.3, 5.0, 8.0));
                if !boat_first {
                    spawn(&mut tracker, &mut world, 2, pig, v5, wall);
                }
                let mine = spawn(&mut tracker, &mut world, 1, boat, v5, at);
                if boat_first {
                    spawn(&mut tracker, &mut world, 2, pig, v5, wall);
                }
                tracker.set_local_boat_rider(ridden.then_some(1));
                if removed {
                    assert!(tracker.despawn(&mut world, 2));
                }
                assert_eq!(tracker.removed.len(), usize::from(removed && ridden));
                world.ecs.get::<&mut Velocity>(mine).unwrap().0 = DVec3::new(0.3, 0.0, 0.0);
                tracker.tick_interpolation(&mut world);
                assert!(tracker.removed.is_empty());
                let x = world.ecs.get::<&Position>(mine).unwrap().0.x;
                x
            };
            assert!(drive(true, false, true) < 8.2, "stopped by the pig");
            assert!(drive(true, true, true) < 8.2, "still in its chunk's list");
            assert!(drive(false, true, true) > 8.2, "out of it");
            drive(true, true, false);
        }
    }

    /// `TileEntityPiston.launchWithSlimeBlock` (java18 `:97-145`; java17 `:86-118`): a moving
    /// block calls `moveEntity` on every boat in its way, empty or not, which the usual things
    /// stop and slow; a slime block sets the motion on its axis instead.
    #[test]
    fn a_piston_pushes_the_boats_in_its_way() {
        use mc_data::{block_by_name, BlockState};
        use mc_math::{Aabb, Facing};
        use mc_world::tileent::PistonPush;

        let block = |name: &str| BlockState::new(block_by_name(name).expect(name), 0);
        let run = |v5: bool, ridden: bool, slime: bool, place: Option<(BlockPos, &str)>| {
            let mut world = World::new();
            world.load_empty_chunk(BlockPos::new(0, 0, 0).chunk_pos());
            for x in 0..15 {
                world.set_block(BlockPos::new(x, 4, 8), block("stone"));
            }
            if let Some((at, name)) = place {
                world.set_block(at, block(name));
            }
            let mut tracker = EntityTracker::new();
            let boat = TrackedKind::Type(EntityType::Boat);
            // Boxes 6.25..7.75 and, out of the way, 2.25..3.75.
            let at = DVec3::new(7.0, 5.0, 8.5);
            let mine = spawn(&mut tracker, &mut world, 1, boat, v5, at);
            let far = DVec3::new(3.0, 5.0, 8.5);
            let other = spawn(&mut tracker, &mut world, 2, boat, v5, far);
            if ridden {
                tracker.set_local_boat_rider(Some(1));
                world.ecs.get::<&mut Velocity>(mine).unwrap().0 = DVec3::ZERO;
                tracker.tick_interpolation(&mut world);
            }
            let motion = DVec3::new(0.0, 0.0, 0.0625);
            world.ecs.get::<&mut Velocity>(mine).unwrap().0 = motion;
            let push = PistonPush {
                area: Aabb::from_bounds(6.0, 5.0, 8.0, 6.5, 6.0, 9.0),
                slime,
                facing: Facing::East,
                amount: 0.5625,
            };
            tracker.push_boats(&world, &PlayerList::new(), None, &push);
            let x = |entity| world.ecs.get::<&Position>(entity).unwrap().0.x;
            assert_eq!(x(other), 3.0, "out of its way");
            let velocity = world.ecs.get::<&Velocity>(mine).unwrap().0;
            (
                x(mine),
                velocity,
                entity_bounding_box(&world, tracker.get(1).unwrap()),
            )
        };
        let motion = DVec3::new(0.0, 0.0, 0.0625);
        let wall = Some((BlockPos::new(8, 5, 8), "stone"));
        for v5 in [false, true] {
            for ridden in [false, true] {
                let (x, velocity, bb) = run(v5, ridden, false, None);
                assert_eq!((x, velocity), (7.5625, motion), "v5 {v5}, ridden {ridden}");
                assert_eq!((bb.min.x, bb.max.x), (6.8125, 8.3125));
                let (x, velocity, _) = run(v5, ridden, false, wall);
                assert_eq!((x, velocity), (7.25, motion), "to the wall");
            }
            // A boat in a web when the block comes: a quarter of the way, and its motion is gone.
            let web = Some((BlockPos::new(7, 5, 8), "web"));
            let (x, velocity, _) = run(v5, true, false, web);
            assert_eq!((x, velocity), (7.140625, DVec3::ZERO), "v5 {v5}");
        }
        let (x, velocity, _) = run(false, true, true, None);
        assert_eq!((x, velocity), (7.0, DVec3::new(1.0, 0.0, 0.0625)), "slime");
    }

    /// java18 `TileEntityPiston.launchWithSlimeBlock:118-134`: an extending slime block sets the
    /// motion of every boat in its way on its own axis and leaves the rest of it: one the client
    /// moves, whoever sits in it, and an empty one, whose update then goes that far and keeps 0.99
    /// of it (0.95 up and down; `EntityBoat.onUpdate:305-324`).
    #[test]
    fn a_slime_block_throws_the_boats_in_its_way() {
        use mc_math::{Aabb, Facing};
        use mc_world::tileent::PistonPush;

        use Facing::{Down, East, North, South, Up, West};
        for facing in [Down, Up, North, South, West, East] {
            for ridden in [false, true] {
                let mut world = World::new();
                world.load_empty_chunk(BlockPos::new(0, 0, 0).chunk_pos());
                let mut tracker = EntityTracker::new();
                let boat = TrackedKind::Type(EntityType::Boat);
                let start = DVec3::new(7.0, 100.0, 8.5);
                let boat = spawn(&mut tracker, &mut world, 1, boat, false, start);
                tracker.set_local_boat_rider(ridden.then_some(1));
                let motion = DVec3::new(0.03125, 0.0625, 0.125);
                world.ecs.get::<&mut Velocity>(boat).unwrap().0 = motion;
                let push = PistonPush {
                    area: Aabb::from_bounds(6.0, 100.0, 8.0, 6.5, 101.0, 9.0),
                    slime: true,
                    facing,
                    amount: 0.5625,
                };
                let landed = tracker.push_boats(&world, &PlayerList::new(), None, &push);
                assert_eq!(landed, None);
                let (x, y, z) = facing.offset();
                let thrown = DVec3::new(
                    if x == 0 { motion.x } else { f64::from(x) },
                    if y == 0 { motion.y } else { f64::from(y) },
                    if z == 0 { motion.z } else { f64::from(z) },
                );
                let what = format!("{facing:?}, ridden {ridden}");
                let at = |world: &World| world.ecs.get::<&Position>(boat).unwrap().0;
                let velocity = |world: &World| world.ecs.get::<&Velocity>(boat).unwrap().0;
                assert_eq!((at(&world), velocity(&world)), (start, thrown), "{what}");
                if !ridden {
                    tracker.tick_interpolation(&mut world);
                    assert_eq!(at(&world), start + thrown, "{what}");
                    let kept = DVec3::new(
                        thrown.x * 0.990_000_009_536_743_2,
                        thrown.y * 0.949_999_988_079_071,
                        thrown.z * 0.990_000_009_536_743_2,
                    );
                    assert_eq!(velocity(&world), kept, "{what}");
                }
            }
        }
    }

    /// A piston that pushes a falling boat onto the ground ends its fall, as its own move would
    /// (`Entity.moveEntity` calls `updateFallState`): one of more than 3 blocks reaches the local
    /// player it carries, and only once.
    #[test]
    fn a_piston_lands_a_boat() {
        use mc_data::{block_by_name, BlockState};
        use mc_math::{Aabb, Facing};
        use mc_world::tileent::PistonPush;

        let run = |v5: bool, ticks: u32, ridden: bool| {
            let mut world = World::new();
            world.load_empty_chunk(BlockPos::new(0, 0, 0).chunk_pos());
            let stone = BlockState::new(block_by_name("stone").expect("stone"), 0);
            for x in 6..11 {
                for z in 6..11 {
                    world.set_block(BlockPos::new(x, 4, z), stone);
                }
            }
            let mut tracker = EntityTracker::new();
            let boat = TrackedKind::Type(EntityType::Boat);
            let start = DVec3::new(8.5, 5.25 + 0.5 * f64::from(ticks), 8.5);
            let boat = spawn(&mut tracker, &mut world, 1, boat, v5, start);
            tracker.set_local_boat_rider(Some(1));
            for _ in 0..ticks {
                // The tick's own 0.04 down comes on top.
                let fall = DVec3::new(0.0, -0.5 + 0.039_999_999_105_930_33, 0.0);
                world.ecs.get::<&mut Velocity>(boat).unwrap().0 = fall;
                tracker.tick_interpolation(&mut world);
                assert_eq!(tracker.take_local_fall(), None, "in the air");
            }
            if !ridden {
                tracker.set_local_boat_rider(None);
            }
            let push = PistonPush {
                area: Aabb::from_bounds(8.0, 5.0, 8.0, 9.0, 7.0, 9.0),
                slime: false,
                facing: Facing::Down,
                amount: 0.5625,
            };
            let mut land = || tracker.push_boats(&world, &PlayerList::new(), None, &push);
            let falls = (land(), land());
            let y = world.ecs.get::<&Position>(boat).unwrap().0.y;
            assert_eq!(y, 5.0, "v5 {v5}");
            falls
        };
        for v5 in [false, true] {
            assert_eq!(run(v5, 8, true), (Some(4.0), None), "v5 {v5}");
            assert_eq!(run(v5, 6, true), (None, None), "v5 {v5}: 3 blocks");
            assert_eq!(run(v5, 8, false), (None, None), "v5 {v5}: nobody in it");
        }
    }

    /// The walk takes what was removed before each entity's place out of its chunk's list, in
    /// whatever order the packets removed it, and nothing behind that place.
    #[test]
    fn the_walk_comes_to_the_removed_in_the_lists_order() {
        for order in [[2, 4, 6, 8], [8, 6, 4, 2], [6, 8, 2, 4]] {
            let mut world = World::new();
            let mut tracker = EntityTracker::new();
            for id in 1..=9 {
                let kind = match id {
                    2 | 6 | 9 => EntityType::Boat,
                    _ => EntityType::Pig,
                };
                let at = DVec3::new(f64::from(id) * 4.0, 5.0, 8.0);
                spawn(
                    &mut tracker,
                    &mut world,
                    id,
                    TrackedKind::Type(kind),
                    false,
                    at,
                );
            }
            // A boat the client moves asks for whatever goes.
            tracker.set_local_boat_rider(Some(9));
            assert_eq!(tracker.despawn_many(&mut world, &order), [true; 4]);
            let mut boats = BoatBoxes::gather(&tracker, &world, &PlayerList::new());
            assert_eq!(boats.ids, [9]);
            let id_at = |bb: mc_math::Aabb| ((bb.min.x + bb.max.x) / 8.0).round() as i32;
            for live in [1, 3, 5, 7, 9] {
                boats.come_to(tracker.get(live).unwrap().list_seq);
                let others = boats.removed_others.iter().map(|&(_, bb)| id_at(bb));
                let gone_boats = boats.boxes[1..].iter().map(|boat| id_at(boat.query_box));
                let mut left: Vec<i32> = gone_boats.chain(others).collect();
                left.sort_unstable();
                let behind: Vec<i32> = [2, 4, 6, 8].into_iter().filter(|&id| id > live).collect();
                assert_eq!(left, behind, "{order:?} at {live}");
            }
        }
    }

    /// A boat meets another boat's `boundingBox`, which the other's own move left
    /// (`Entity.resetPositionToBB`), not the box its position would build: the two differ in the
    /// last bits.
    #[test]
    fn a_boat_meets_another_boats_own_box() {
        let boat = TrackedKind::Type(EntityType::Boat);
        for v5 in [false, true] {
            let mut differed = false;
            for step in 1..60 {
                let mut world = World::new();
                for x in 0..2 {
                    world.load_empty_chunk(ChunkPos::new(x, 0));
                }
                let mut tracker = EntityTracker::new();
                let moving = DVec3::new(0.1 + f64::from(step) * 0.37, 5.0, 0.0);
                let other = spawn(&mut tracker, &mut world, 2, boat, v5, moving);
                let mine = DVec3::new(moving.x + 2.0, 5.0, 0.0);
                let mine = spawn(&mut tracker, &mut world, 1, boat, v5, mine);
                // The other boat moves once under its own physics, then mine drives into it.
                tracker.set_local_boat_rider(Some(2));
                world.ecs.get::<&mut Velocity>(other).unwrap().0 = DVec3::new(0.013, 0.0, 0.0);
                tracker.tick_interpolation(&mut world);
                tracker.set_local_boat_rider(Some(1));
                let wall = entity_bounding_box(&world, tracker.get(2).unwrap()).max.x;
                let x = world.ecs.get::<&Position>(other).unwrap().0.x;
                differed |= wall != x + 0.75;
                for _ in 0..3 {
                    world.ecs.get::<&mut Velocity>(other).unwrap().0 = DVec3::ZERO;
                    world.ecs.get::<&mut Velocity>(mine).unwrap().0 = DVec3::new(-0.35, 0.0, 0.0);
                    let rider = LocalBoatRider {
                        vehicle_id: 1,
                        yaw: 0.0,
                        move_strafing: 0.0,
                        move_forward: 0.0,
                    };
                    let y = world.ecs.get::<&Position>(other).unwrap().0.y;
                    world.ecs.get::<&mut Position>(mine).unwrap().0.y = y;
                    tracker
                        .tick_interpolation_with_local_player_in_dimension_and_weather_with_riders(
                            &mut world,
                            None,
                            &PlayerList::new(),
                            0,
                            false,
                            Some(rider),
                            None,
                        );
                }
                let bb = entity_bounding_box(&world, tracker.get(1).unwrap());
                assert_eq!(bb.min.x, wall, "v5 {v5}, step {step}");
            }
            assert!(differed, "the case must tell the two boxes apart");
        }
    }
}
