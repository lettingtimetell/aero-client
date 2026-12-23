//! The world's list of entities, and the chunk column each of them is filed in.
//!
//! No entity ever waits for a column. The client's chunk provider says that it has every one
//! (`ChunkProviderClient.chunkExists` is `true`) and hands out a blank one for those the server has
//! not sent, so a spawn packet puts its entity into `World.loadedEntityList` at once, and from then
//! on it ticks. That is how two players who are teleported to the same far place find each other:
//! each follows the other's packets there before the column has come.
//!
//! A missing column does two things. Whatever asks for the entities *at a place* asks the chunks,
//! and a blank one holds none: such an entity is not drawn (in 1.8.9; 1.7.10 draws the whole list),
//! aimed at, hit or collided with ([`TrackedEntity::in_column`]). And a column that unloads takes its
//! entities out of the list, where the end of the next world tick puts the living ones back
//! ([`EntityTracker::unload_in_chunk`], [`EntityTracker::reenter`]).
//!
//! java18 `World.java:1149-1178`, `:1656-1729`, `:1855-1947`,
//! `client/multiplayer/WorldClient.java:76-87`, `:173-252`; java17 `World.java:1201-1230`,
//! `:1674-1749`, `:1851-1943`, `WorldClient.java:65-76`, `:148-228`.

use std::collections::VecDeque;

use mc_math::{BlockPos, ChunkPos, DVec3};
use mc_world::World;

use super::{current_position, current_rotation, EntityTracker, TrackedEntity, TrackedKind};

/// How many entities go back into the list at the end of a world tick.
const RE_ENTRIES_PER_TICK: usize = 10;

impl TrackedEntity {
    /// File it in the column under `position`, which ends each of its updates
    /// (`World.updateEntityWithOptionalForce`, java18 `World.java:1910-1930`, java17 `:1906-1926`).
    ///
    /// Unlike the original on purpose: there an entity that stood in a section when its column
    /// went, and still does when it comes back, is in none of the new chunk's lists, and stays
    /// invisible until it crosses the border of a section; here it is there whenever its column is.
    pub(super) fn file(&mut self, world: &World, position: DVec3) {
        let column = BlockPos::from_vec3(position).chunk_pos();
        if !self.in_column || column != self.column {
            self.column = column;
            self.in_column = world.is_chunk_loaded(column);
        }
    }

    /// The first update of an entity that spawned where no column was only files it: a blank chunk
    /// does not set `Entity.addedToChunk`, without which there is no `onUpdate`. The filing sets it,
    /// column or not (java18 `World.java:1863-1930`, java17 `:1859-1926`).
    pub(super) fn file_first(&mut self, world: &World) {
        self.added_to_chunk = true;
        let position = current_position(world, self);
        (self.prev_rotation_yaw, self.prev_rotation_pitch) = current_rotation(world, self);
        self.last_tick_pos = position;
        self.file(world, position);
    }

    /// `Entity.isEntityAlive`, of an entity that is still here: what is watched of its health now,
    /// which [`Self::is_dying`] follows in its next update.
    fn is_alive(&self, world: &World) -> bool {
        let health = self.with_watched(world, |watched| watched.health());
        health.flatten().map_or(!self.dying, |health| health > 0.0)
    }

    /// Whether a world tick updates it by itself: it is in the list, and [`Self::file_first`] is
    /// behind it.
    pub(super) fn ticks(&self) -> bool {
        self.listed && self.added_to_chunk
    }
}

impl EntityTracker {
    /// The entities in the world's list, in its order (java: `World.loadedEntityList`): those that
    /// tick, with everything that walks this list in the original.
    ///
    /// The order is that of joining it, not of the ids: a server hands ids out as it likes. What
    /// asks for the entities at a place takes [`Self::iter_in_columns`].
    pub fn iter(&self) -> impl Iterator<Item = (i32, &TrackedEntity)> {
        self.iteration_order
            .iter()
            .filter_map(|id| self.by_network_id.get(id).map(|tracked| (*id, tracked)))
    }

    /// The entities in the list that are filed in a loaded column, in the list's order: those the
    /// chunks' own lists hold, which the world's queries by place ask (java:
    /// `World.getEntitiesWithinAABBExcludingEntity`, `World.getEntitiesWithinAABB`).
    pub fn iter_in_columns(&self) -> impl Iterator<Item = (i32, &TrackedEntity)> {
        self.iter().filter(|(_, tracked)| tracked.in_column)
    }

    /// Every entity here: the list, then those an unloaded column took out of it.
    pub(crate) fn iter_all(&self) -> impl Iterator<Item = (i32, &TrackedEntity)> {
        self.iteration_order
            .iter()
            .chain(&self.reentry)
            .filter_map(|id| self.by_network_id.get(id).map(|tracked| (*id, tracked)))
    }

    /// Every remote player here (java: `World.playerEntities`, which an unloading column does not
    /// touch).
    pub(crate) fn players(&self) -> impl Iterator<Item = (i32, &TrackedEntity)> {
        self.iter_all()
            .filter(|(_, tracked)| tracked.kind == TrackedKind::Player)
    }

    /// The entity with this id, if a query by place can find it ([`Self::iter_in_columns`]).
    #[must_use]
    pub(crate) fn get_in_column(&self, network_id: i32) -> Option<&TrackedEntity> {
        self.by_network_id
            .get(&network_id)
            .filter(|tracked| tracked.in_column)
    }

    /// Whether the entity stands in a loaded column, where it can be seen, aimed at, hit and
    /// collided with. It ticks either way.
    #[must_use]
    pub fn is_resident(&self, network_id: i32) -> bool {
        self.get_in_column(network_id).is_some()
    }

    /// How many entities wait for a world tick to put them back into the list
    /// ([`Self::reenter`]).
    #[must_use]
    pub fn reentry_count(&self) -> usize {
        self.reentry.len()
    }

    /// Append an entity to the list, behind every entity in it.
    pub(super) fn join_list(&mut self, network_id: i32) {
        self.list_seq += 1;
        if let Some(tracked) = self.by_network_id.get_mut(&network_id) {
            tracked.list_seq = self.list_seq;
            tracked.listed = true;
        }
        self.iteration_order.push(network_id);
    }

    /// File a new entity where its constructor put it. Without a column there its first update is
    /// left out ([`TrackedEntity::file_first`]).
    pub(super) fn file_spawn(&mut self, world: &World, network_id: i32) {
        if let Some(tracked) = self.by_network_id.get_mut(&network_id) {
            tracked.in_column = false;
            tracked.file(world, current_position(world, tracked));
            tracked.added_to_chunk = tracked.in_column;
        }
    }

    /// A column unloads: the entities filed in it, wherever a packet has put them since, leave the
    /// list and wait for the end of the next world tick. They stay the same entities, with all they
    /// have, and packets go on reaching them.
    pub fn unload_in_chunk(&mut self, chunk: ChunkPos) {
        mc_core::profile_scope!("tracker.unload_in_chunk");
        let (records, reentry) = (&mut self.by_network_id, &mut self.reentry);
        self.iteration_order.retain(|id| {
            let Some(tracked) = records
                .get_mut(id)
                .filter(|tracked| tracked.in_column && tracked.column == chunk)
            else {
                return true;
            };
            tracked.in_column = false;
            tracked.listed = false;
            tracked.just_unloaded = true;
            reentry.push_back(*id);
            false
        });
    }

    /// The end of a world tick (`WorldClient.tick`, after the entities' updates): ten of the
    /// entities that unloaded columns took out of the list go back into it, behind everything in it.
    /// So each of them misses one update, and one more for every ten in front of it; then it ticks
    /// again, wherever it is.
    ///
    /// The original takes them out of a hash set, in the order of their ids' hashes. Here the first
    /// to leave is the first to come back.
    pub(super) fn reenter(&mut self, world: &World) {
        for _ in 0..RE_ENTRIES_PER_TICK {
            let Some(network_id) = self.reentry.pop_front() else {
                return;
            };
            self.join_list(network_id);
            if let Some(tracked) = self.by_network_id.get_mut(&network_id) {
                tracked.file(world, current_position(world, tracked));
            }
        }
    }

    /// The vehicle that updates this rider: a rider's update runs inside that of what it sits on, if
    /// the two name each other (java18 `World.java:1683-1692`, `:1934-1938`). So the place in the
    /// list decides only for what sits on nothing, and with it for all that sit on it.
    fn updated_by(&self, rider: i32) -> Option<i32> {
        let vehicle = self.by_network_id.get(&rider)?.riding_entity?;
        let named = self.by_network_id.get(&vehicle)?.ridden_by;
        (named == Some(rider)).then_some(vehicle)
    }

    /// The riders the next world tick leaves out: those above an entity that is out of the list.
    fn riders_sitting_out(&self) -> mc_core::FastSet<i32> {
        let mut out = mc_core::FastSet::default();
        for &waiting in &self.reentry {
            if self.updated_by(waiting).is_some() {
                continue;
            }
            let mut seat = waiting;
            while let Some(rider) = self.by_network_id.get(&seat).and_then(|v| v.ridden_by) {
                if self.updated_by(rider) != Some(seat) || !out.insert(rider) {
                    break;
                }
                seat = rider;
            }
        }
        out
    }

    /// The start of a world tick, which returns the riders it leaves out.
    ///
    /// Of those that a column took out of the list since the last one only the living come back;
    /// who is dead by now leaves for good (`WorldClient.onEntityRemoved`, java18 `:209-226`, java17
    /// `:181-203`). And a rider that is out of the list itself, on a vehicle that has its update,
    /// has one too: it goes back at once.
    pub(super) fn settle(&mut self, world: &mut World) -> mc_core::FastSet<i32> {
        let mut dead = Vec::new();
        for id in &self.reentry {
            let Some(tracked) = self.by_network_id.get_mut(id) else {
                continue;
            };
            if std::mem::take(&mut tracked.just_unloaded) && !tracked.is_alive(world) {
                dead.push(*id);
            }
        }
        self.despawn_dead(world, &dead);

        let out = self.riders_sitting_out();
        let (back, waiting): (VecDeque<i32>, VecDeque<i32>) = self
            .reentry
            .iter()
            .copied()
            .partition(|id| self.updated_by(*id).is_some() && !out.contains(id));
        self.reentry = waiting;
        for network_id in back {
            self.join_list(network_id);
        }
        out
    }

    /// Whether the next world tick leaves this entity out: an unloaded column took it, or what it
    /// sits on, out of the list.
    pub(crate) fn sits_out(&self, network_id: i32) -> bool {
        match self.updated_by(network_id) {
            Some(_) => self.riders_sitting_out().contains(&network_id),
            None => self
                .by_network_id
                .get(&network_id)
                .is_some_and(|tracked| !tracked.listed),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use mc_data::EntityType;
    use mc_protocol::play::s2c::{AttachType, EntityAttach};
    use mc_world::entity::{Metadata, MetadataValue, Position, Velocity};
    use mc_world::Entity;
    use uuid::Uuid;

    use super::*;
    use crate::sync::players::PlayerList;

    const PIG: TrackedKind = TrackedKind::Type(EntityType::Pig);
    const ITEM: TrackedKind = TrackedKind::Type(EntityType::Item);
    const BOAT: TrackedKind = TrackedKind::Type(EntityType::Boat);
    const NOBODY: [i32; 0] = [];

    /// A world and its entities, moved by packets and ticks.
    struct Scene {
        world: World,
        tracker: EntityTracker,
    }

    impl Scene {
        /// With these columns loaded.
        fn new(columns: &[ChunkPos]) -> Self {
            let mut world = World::new();
            for &column in columns {
                world.load_empty_chunk(column);
            }
            Self {
                world,
                tracker: EntityTracker::new(),
            }
        }

        fn spawn(&mut self, id: i32, kind: TrackedKind, at: [f64; 3]) -> Entity {
            self.tracker.spawn_packet(
                &mut self.world,
                id,
                kind,
                (kind == TrackedKind::Player).then(|| Uuid::from_u128(id as u128)),
                at.map(|v| (v * 32.0) as i32),
                0.0,
                0.0,
                DVec3::ZERO,
                Metadata::new(),
            )
        }

        fn teleport(&mut self, id: i32, to: [f64; 3]) {
            let to = to.map(|v| (v * 32.0) as i32);
            let known = self
                .tracker
                .apply_teleport(&mut self.world, id, to, 0.0, 0.0);
            assert!(known);
        }

        fn mount(&mut self, rider: i32, vehicle: i32) {
            let attach = EntityAttach {
                entity_id: rider,
                vehicle_entity_id: vehicle,
                attach_type: AttachType::Vehicle,
            };
            assert!(self.tracker.apply_entity_attach(&mut self.world, &attach));
        }

        fn unload(&mut self, column: ChunkPos) {
            self.world.unload_chunk(column);
            self.tracker.unload_in_chunk(column);
        }

        /// The status that starts its death animation.
        fn kill(&mut self, id: i32) {
            assert!(self.tracker.apply_status_in_world(&self.world, id, 3));
        }

        fn tick(&mut self) {
            self.tracker.tick_interpolation(&mut self.world);
            self.check();
        }

        fn list(&self) -> Vec<i32> {
            self.tracker.iter().map(|(id, _)| id).collect()
        }

        fn seen(&self) -> Vec<i32> {
            self.tracker.iter_in_columns().map(|(id, _)| id).collect()
        }

        fn get(&self, id: i32) -> &TrackedEntity {
            self.tracker.get(id).expect("tracked")
        }

        fn place(&self, id: i32) -> DVec3 {
            current_position(&self.world, self.get(id))
        }

        /// How many updates it has had.
        fn age(&self, id: i32) -> u32 {
            self.get(id).render.ticks_existed
        }

        /// Every id is in exactly one of the list and the queue, and knows which.
        fn check(&self) {
            let mut all: Vec<i32> = self.tracker.iter_all().map(|(id, _)| id).collect();
            all.sort_unstable();
            all.dedup();
            assert_eq!(all.len(), self.tracker.len());
            let places = self.tracker.iteration_order.len() + self.tracker.reentry.len();
            assert_eq!(places, all.len());
            assert!(self.tracker.iter().all(|(_, tracked)| tracked.listed));
            for id in &self.tracker.reentry {
                let tracked = self.get(*id);
                assert!(!tracked.listed && !tracked.in_column, "{id}");
            }
        }
    }

    /// Two players are teleported to the same far place, and each hears of the other before the
    /// column there comes: the entity is in the world at once, follows its packets through the
    /// missing columns, and stands in the new one the tick after it came.
    #[test]
    fn an_entity_in_a_missing_column_follows_its_packets() {
        let mut scene = Scene::new(&[]);
        let entity = scene.spawn(7, TrackedKind::Player, [8.5, 70.0, 8.5]);
        assert_eq!(scene.list(), [7], "in the world's list at once");
        assert_eq!(scene.seen(), NOBODY, "but nowhere to be seen");
        assert_eq!(scene.tracker.reentry_count(), 0, "it waits for nothing");

        let far = DVec3::new(1608.5, 70.0, 1608.5);
        scene.teleport(7, far.to_array());
        for _ in 0..4 {
            scene.tick();
        }
        assert!((scene.place(7) - far).length() < 1e-9);
        assert_eq!(scene.seen(), NOBODY, "that column has not come either");

        scene.world.load_empty_chunk(ChunkPos::new(100, 100));
        scene.tick();
        assert_eq!(scene.seen(), [7], "it stood still, and is there");
        assert!(scene.tracker.is_resident(7));
        assert_eq!(scene.get(7).entity, entity);
    }

    /// `EmptyChunk.addEntity` leaves `Entity.addedToChunk` alone, and an entity without it is only
    /// filed (java18 `World.java:1869`, `:1914-1930`): its updates begin one tick later than those
    /// of an entity whose column is there.
    #[test]
    fn an_entity_spawned_without_a_column_misses_its_first_update() {
        for column in [false, true] {
            let columns = [ChunkPos::new(0, 0)];
            let mut scene = Scene::new(&columns[..usize::from(column)]);
            scene.spawn(1, ITEM, [8.5, 70.0, 8.5]);
            let missed = u32::from(!column);
            for tick in 1..=3 {
                scene.tick();
                assert_eq!(scene.age(1), tick - missed, "column {column}");
                assert_eq!(scene.place(1).y < 70.0, tick > missed, "column {column}");
            }
        }
    }

    /// Out there an item finds no block to rest on: it falls until the void takes it, as in the
    /// original (`Entity.onEntityUpdate`).
    #[test]
    fn an_item_in_a_missing_column_falls_into_the_void() {
        let mut scene = Scene::new(&[]);
        scene.spawn(1, ITEM, [8.5, 70.0, 8.5]);
        let mut ticks = 0;
        while scene.tracker.get(1).is_some() {
            scene.tick();
            ticks += 1;
            assert!(ticks < 200, "it still falls");
        }
        assert!(scene.tracker.is_empty() && scene.list().is_empty());
    }

    /// An unloading column takes its entities out of the list in the list's order. The end of the
    /// next world tick puts ten of them back, behind everything in it, and so on: each misses one
    /// update, and one more for every ten in front of it.
    #[test]
    fn an_unloaded_columns_entities_come_back_ten_a_tick_behind_the_others() {
        let (gone, stays) = (ChunkPos::new(0, 0), ChunkPos::new(3, 0));
        let mut scene = Scene::new(&[gone, stays]);
        // Ids against the order of joining; 24 and 12 stand in the other column.
        for id in (1..=24).rev() {
            let x = if id % 12 == 0 { 56.0 } else { 8.0 };
            scene.spawn(id, PIG, [x, 70.0, 8.0]);
        }
        scene.tick();
        scene.unload(gone);
        let left: Vec<i32> = (1..=24).rev().filter(|id| id % 12 != 0).collect();
        assert_eq!(scene.tracker.reentry, left);
        assert_eq!(scene.list(), [24, 12]);
        assert!(!scene.tracker.is_resident(1), "at once, not at the tick");
        assert!(scene.tracker.get(1).is_some(), "packets still reach it");

        for (tick, back) in [(1, 10), (2, 20), (3, 22), (4, 22)] {
            scene.tick();
            let expected: Vec<i32> = [24, 12]
                .into_iter()
                .chain(left[..back].iter().copied())
                .collect();
            assert_eq!(scene.list(), expected, "tick {tick}");
            assert_eq!(scene.seen(), [24, 12], "their column is away");
            assert_eq!(scene.tracker.reentry_count(), 22 - back);
        }
        assert_eq!(scene.age(24), 5);
        for (index, id) in left.iter().enumerate() {
            let missed = 1 + index as u32 / 10;
            assert_eq!(scene.age(*id), 5 - missed, "entity {id}");
        }
    }

    /// A column that goes and comes back in one burst of packets still costs its entities one
    /// update, and no more. They are the same entities, with all they had.
    #[test]
    fn a_column_that_is_sent_anew_brings_its_entities_back_after_one_tick() {
        let column = ChunkPos::new(0, 0);
        let mut scene = Scene::new(&[column]);
        let mut metadata = Metadata::new();
        metadata.set(2, MetadataValue::Str("Named".to_owned()));
        let entity = scene.tracker.spawn_packet(
            &mut scene.world,
            1,
            PIG,
            None,
            [8 * 32, 70 * 32, 8 * 32],
            30.0,
            0.0,
            DVec3::ZERO,
            metadata,
        );
        scene.tick();

        scene.unload(column);
        scene.world.load_empty_chunk(column);
        assert_eq!((scene.list(), scene.age(1)), (vec![], 1));
        scene.tick();
        assert_eq!((scene.seen(), scene.age(1)), (vec![1], 1));
        scene.tick();
        assert_eq!((scene.seen(), scene.age(1)), (vec![1], 2));
        assert_eq!(scene.get(1).entity, entity);
        let name = scene.get(1).with_watched(&scene.world, |watched| {
            watched.custom_name().map(str::to_owned)
        });
        assert_eq!(name.flatten().as_deref(), Some("Named"));
    }

    /// A column sent again over itself replaces the chunk and takes nobody out of the world. The
    /// original's new chunk has no entities in its lists; here they go on being seen.
    #[test]
    fn a_column_over_a_loaded_one_changes_nothing() {
        let column = ChunkPos::new(0, 0);
        let mut scene = Scene::new(&[column]);
        scene.spawn(1, PIG, [8.0, 70.0, 8.0]);
        scene.tick();
        scene.world.load_empty_chunk(column);
        assert_eq!(scene.seen(), [1]);
        scene.tick();
        assert_eq!((scene.seen(), scene.age(1)), (vec![1], 2));
    }

    /// A packet's place counts from the end of the next update on, for both columns: until then the
    /// one the entity left still takes it, and the one it came to does not (`Entity.chunkCoordX`).
    #[test]
    fn an_entity_is_filed_at_the_end_of_its_update() {
        let (here, there) = (ChunkPos::new(0, 0), ChunkPos::new(-1, 0));
        // A snowball takes a packet's place at once. This one is a 32nd of a block over the border.
        let ball = TrackedKind::Type(EntityType::Snowball);
        let over = [-1.0 / 32.0, 70.0, 8.0];
        for updated in [false, true] {
            let mut scene = Scene::new(&[here, there]);
            scene.spawn(1, ball, [1.0, 70.0, 8.0]);
            scene.tick();
            scene.teleport(1, over);
            assert!(scene.place(1).x < 0.0);
            let (mut filed, mut other) = (here, there);
            if updated {
                scene.tick();
                (filed, other) = (other, filed);
            }
            scene.unload(other);
            assert_eq!(scene.list(), [1], "it is filed in the other column");
            scene.unload(filed);
            assert_eq!((scene.list(), scene.tracker.reentry_count()), (vec![], 1));
        }
    }

    /// The column of a place is that of its floored block, below zero too. An unload lets no ride
    /// go, whichever of the two it takes.
    #[test]
    fn an_unload_floors_the_places_and_ends_no_ride() {
        let (west, east) = (ChunkPos::new(-1, -1), ChunkPos::new(0, 0));
        let mut scene = Scene::new(&[west, east, ChunkPos::new(-2, -2)]);
        let (below, above) = (-1.0 / 32.0, 0.0);
        for (id, at) in [(1, below), (2, above), (3, above), (4, below)] {
            scene.spawn(id, PIG, [at, 70.0, at]);
        }
        scene.spawn(5, PIG, [-16.0 + below, 70.0, -16.0 + below]);
        scene.mount(2, 1);
        scene.mount(4, 3);
        scene.unload(west);
        assert_eq!(scene.tracker.reentry, [1, 4]);
        assert_eq!(scene.list(), [2, 3, 5]);
        for _ in 0..2 {
            for (rider, vehicle) in [(2, 1), (4, 3)] {
                assert_eq!(scene.get(rider).riding_entity(), Some(vehicle));
                assert_eq!(scene.get(vehicle).ridden_by, Some(rider));
            }
            scene.tick();
        }
    }

    /// An unload of a column nobody sent takes nobody (`ChunkProviderClient.unloadChunk` asks the
    /// blank chunk, which is empty).
    #[test]
    fn an_unload_without_a_column_takes_nobody() {
        let mut scene = Scene::new(&[]);
        scene.spawn(1, PIG, [8.0, 70.0, 8.0]);
        for _ in 0..3 {
            scene.unload(ChunkPos::new(0, 0));
            assert_eq!(scene.list(), [1]);
            scene.tick();
        }
        assert_eq!(scene.age(1), 2, "all but the first update");
    }

    /// `WorldClient.onEntityRemoved` keeps the living alone, and asks at the start of the next world
    /// tick: who is dead by then leaves for good, whether it died before its column went or after it
    /// in the same burst. One that is killed while it waits longer comes back like the others, and
    /// dies in the list.
    #[test]
    fn a_dying_entity_leaves_with_its_column() {
        let column = ChunkPos::new(0, 0);
        let mut scene = Scene::new(&[column]);
        for id in 1..=16 {
            scene.spawn(id, PIG, [8.0, 70.0, 8.0]);
        }
        let set_health = |scene: &mut Scene, id: i32, health: f32| {
            let entity = scene.get(id).entity;
            let mut metadata = scene.world.ecs.get::<&mut Metadata>(entity).unwrap();
            metadata.set(6, MetadataValue::Float(health));
        };
        for id in 1..=16 {
            set_health(&mut scene, id, 10.0);
        }
        scene.tick();
        scene.kill(2);
        scene.tick();
        set_health(&mut scene, 3, 0.0);
        scene.kill(4);
        // Healed before the tick asks.
        scene.kill(5);
        scene.unload(column);
        set_health(&mut scene, 5, 1.0);
        set_health(&mut scene, 6, 0.0);
        scene.kill(7);
        assert_eq!(scene.tracker.reentry_count(), 16, "a packet drops nobody");
        scene.tick();
        assert_eq!(scene.list(), [1, 5, 8, 9, 10, 11, 12, 13, 14, 15]);
        assert_eq!(scene.tracker.len(), 11, "2, 3, 4, 6 and 7 are gone");

        assert_eq!(scene.tracker.reentry, [16]);
        scene.kill(16);
        scene.tick();
        assert_eq!(scene.list().last(), Some(&16));
        for _ in 0..19 {
            scene.tick();
            assert!(scene.get(16).is_dying());
        }
        scene.tick();
        assert_eq!(scene.list(), [1, 5, 8, 9, 10, 11, 12, 13, 14, 15]);
        assert_eq!(scene.tracker.len(), 10);
    }

    /// An entity out of the list is still the one its id names: a move reaches it, a removal takes
    /// it out of the queue, and a spawn under its id leaves nothing of it behind.
    #[test]
    fn packets_reach_an_entity_that_is_out_of_the_list() {
        for batch in [false, true] {
            let column = ChunkPos::new(0, 0);
            let mut scene = Scene::new(&[column]);
            let old: Vec<Entity> = (1..=4)
                .map(|id| scene.spawn(id, PIG, [8.0, 70.0, 8.0]))
                .collect();
            scene.tick();
            scene.unload(column);
            scene.teleport(1, [24.0, 70.0, 8.0]);
            if batch {
                let gone = scene.tracker.despawn_many(&mut scene.world, &[2, 3, 9]);
                assert_eq!(gone, [true, true, false]);
            } else {
                assert!(scene.tracker.despawn(&mut scene.world, 2));
                assert!(scene.tracker.despawn(&mut scene.world, 3));
            }
            assert_eq!(scene.tracker.reentry, [1, 4]);
            assert_ne!(scene.spawn(4, ITEM, [40.0, 70.0, 8.0]), old[3]);
            assert!(scene.world.ecs.get::<&Position>(old[3]).is_err());
            assert_eq!((scene.list(), scene.tracker.reentry_count()), (vec![4], 1));
            for _ in 0..4 {
                scene.tick();
            }
            assert_eq!(scene.list(), [4, 1]);
            assert!((scene.place(1) - DVec3::new(24.0, 70.0, 8.0)).length() < 1e-9);
            scene.tracker.clear();
            assert_eq!((scene.tracker.len(), scene.tracker.reentry_count()), (0, 0));
        }
    }

    /// A rider's update runs inside its vehicle's (java18 `World.java:1683-1692`, `:1934-1938`):
    /// while the vehicle is out of the list nobody updates the rider, nor whoever sits on it; and a
    /// rider that is out of it on a vehicle that is not misses nothing.
    #[test]
    fn a_vehicles_place_in_the_list_decides_for_its_riders() {
        let (left, right) = (ChunkPos::new(0, 0), ChunkPos::new(1, 0));
        let mut scene = Scene::new(&[left, right]);
        // A boat seats its rider 0.4 blocks ahead: here in the next column. 1 sits on that rider.
        scene.spawn(1, PIG, [16.2, 70.0, 8.0]);
        scene.spawn(2, PIG, [16.2, 70.0, 8.0]);
        scene.spawn(3, BOAT, [15.8, 70.0, 8.0]);
        scene.spawn(4, PIG, [20.0, 70.0, 8.0]);
        scene.spawn(5, PIG, [20.0, 70.0, 8.0]);
        for (rider, vehicle) in [(1, 2), (2, 3), (4, 5)] {
            scene.mount(rider, vehicle);
        }
        let ages = |scene: &Scene| [1, 2, 3, 4, 5].map(|id| scene.age(id));
        let out = |scene: &Scene| [1, 2, 3, 4, 5, 99].map(|id| scene.tracker.sits_out(id));
        scene.tick();
        scene.unload(left);
        assert_eq!(scene.list(), [1, 2, 4, 5]);
        assert_eq!(scene.seen(), [1, 2, 4, 5]);
        assert_eq!(out(&scene), [true, true, true, false, false, false]);
        scene.tick();
        assert_eq!(ages(&scene), [1, 1, 1, 2, 2]);
        assert_eq!(scene.list(), [1, 2, 4, 5, 3]);
        assert_eq!(out(&scene), [false; 6]);
        scene.tick();
        assert_eq!(ages(&scene), [2, 2, 2, 3, 3]);

        // The boat goes up, and the column of the others goes.
        let seat = scene.place(2).y - scene.place(3).y;
        scene.teleport(3, [15.8, 75.0, 8.0]);
        scene.unload(right);
        assert_eq!(scene.list(), [3]);
        assert_eq!(out(&scene), [false, false, false, true, true, false]);
        scene.tick();
        assert_eq!(ages(&scene), [3, 3, 3, 3, 3]);
        assert!(scene.place(3).y > 70.5);
        assert!((scene.place(2).y - scene.place(3).y - seat).abs() < 1e-9);
        assert_eq!(scene.list(), [3, 1, 2, 4, 5]);
        assert_eq!(scene.seen(), NOBODY);
        scene.tick();
        assert_eq!(ages(&scene), [4, 4, 4, 4, 4]);
    }

    /// The first update of an entity that spawned where no column was only files it, on a vehicle
    /// too: a rider keeps its place, and the next tick seats it. Whoever sits on it is seated on it
    /// there, and a vehicle's own first update holds no rider up (java18 `World.java:1863-1941`).
    #[test]
    fn a_riders_first_update_does_not_seat_it() {
        let mut scene = Scene::new(&[ChunkPos::new(0, 0)]);
        // 3 sits on 2, which sits on the boat 1; and 4 on the boat 5. 2 and 5 miss their first
        // update.
        scene.spawn(1, BOAT, [8.0, 70.0, 8.0]);
        scene.spawn(2, PIG, [40.0, 70.0, 8.0]);
        scene.spawn(3, PIG, [8.0, 70.0, 8.0]);
        scene.spawn(4, PIG, [8.0, 70.0, 8.0]);
        scene.spawn(5, BOAT, [24.0, 70.0, 8.0]);
        for (rider, vehicle) in [(2, 1), (3, 2), (4, 5)] {
            scene.mount(rider, vehicle);
        }
        let column = |scene: &Scene, id: i32| (scene.place(id).x / 16.0).floor() as i32;
        let columns = |scene: &Scene| [1, 2, 3, 4, 5].map(|id| column(scene, id));
        scene.tick();
        assert_eq!([1, 2, 3, 4, 5].map(|id| scene.age(id)), [1, 0, 1, 1, 0]);
        assert_eq!(scene.place(2), DVec3::new(40.0, 70.0, 8.0));
        assert_eq!(columns(&scene), [0, 2, 2, 1, 1]);
        scene.tick();
        assert_eq!([1, 2, 3, 4, 5].map(|id| scene.age(id)), [2, 1, 2, 2, 1]);
        assert_eq!(columns(&scene), [0, 0, 0, 1, 1]);
        assert_eq!(scene.seen(), [1, 2, 3]);
    }

    /// The members of a 60 TPS group also step between world ticks. One that the next world tick
    /// leaves out does not step before it either, and goes on after it, still a member. Each step
    /// files it, as an update does.
    #[test]
    fn a_fast_member_waits_for_the_world_tick_that_brings_it_back() {
        let column = ChunkPos::new(0, 0);
        let fast = BTreeSet::from([1, 2]);
        let mut scene = Scene::new(&[column]);
        scene.spawn(1, TrackedKind::Player, [8.0, 70.0, 8.0]);
        let sub_tick = |scene: &mut Scene, index: u32| {
            scene.tracker.set_fast_entities(&fast, index);
            if index == 0 {
                scene.tick();
            } else {
                scene.tracker.tick_fast_entities(&mut scene.world);
            }
        };
        sub_tick(&mut scene, 0);
        scene.teleport(1, [11.0, 70.0, 8.0]);
        sub_tick(&mut scene, 1);
        assert_eq!(scene.place(1).x, 9.0);
        scene.unload(column);
        // Spawned where no column is, it has its first update to come.
        scene.spawn(2, TrackedKind::Player, [8.0, 70.0, 8.0]);
        scene.teleport(2, [11.0, 70.0, 8.0]);
        for (index, x) in [(2, [9.0, 8.0]), (0, [9.0, 8.0]), (1, [10.0, 9.0])] {
            sub_tick(&mut scene, index);
            assert_eq!([1, 2].map(|id| scene.place(id).x), x, "sub-tick {index}");
        }
        scene.world.load_empty_chunk(column);
        assert_eq!(scene.seen(), NOBODY);
        sub_tick(&mut scene, 2);
        assert_eq!([1, 2].map(|id| scene.place(id).x), [11.0, 10.0]);
        assert_eq!(scene.seen(), [2, 1]);
        assert!([1, 2].iter().all(|&id| scene.get(id).tps_fast));
    }

    /// What asks by place finds nobody in a missing column: the boats a move stops at, every box a
    /// query meets, and a dragon's parts.
    #[test]
    fn nothing_meets_an_entity_in_a_missing_column() {
        let (left, right) = (ChunkPos::new(0, 0), ChunkPos::new(1, 0));
        let mut scene = Scene::new(&[left]);
        let dragon = TrackedKind::Type(EntityType::EnderDragon);
        scene.spawn(1, BOAT, [8.0, 70.0, 8.0]);
        scene.spawn(2, BOAT, [24.0, 70.0, 8.0]);
        scene.spawn(100, dragon, [8.0, 90.0, 8.0]);
        scene.spawn(200, dragon, [24.0, 90.0, 8.0]);
        scene.tick();
        let met = |scene: &Scene| {
            let (tracker, world) = (&scene.tracker, &scene.world);
            let players = PlayerList::new();
            let boats = tracker.local_sweep_collision_candidates(world, -1, &players);
            let parts = tracker.dragon_parts();
            let mut dragons: Vec<i32> = parts.iter().map(|part| part.parent_network_id).collect();
            dragons.dedup();
            let all = tracker.collision_candidates(world, -1, &players);
            (boats.len(), dragons, all.len())
        };
        assert_eq!(met(&scene), (1, vec![100], 2 + 7));
        assert!(scene.tracker.dragon_part(201).is_some(), "a part by its id");
        scene.world.load_empty_chunk(right);
        scene.tick();
        assert_eq!(met(&scene), (2, vec![100, 200], 4 + 14));
        scene.unload(left);
        assert_eq!(met(&scene), (1, vec![200], 2 + 7));
    }

    /// `World.playerEntities` is not the list: an unloading column leaves it alone, so XP orbs and
    /// spawners go on finding its players.
    #[test]
    fn the_players_stay_known_while_their_column_is_away() {
        let column = ChunkPos::new(0, 0);
        let mut scene = Scene::new(&[column]);
        scene.spawn(1, PIG, [8.0, 70.0, 8.0]);
        scene.spawn(2, TrackedKind::Player, [9.0, 70.0, 8.0]);
        scene.tick();
        scene.unload(column);
        assert_eq!(scene.list(), NOBODY);
        let (tracker, world) = (&scene.tracker, &scene.world);
        let players = PlayerList::new();
        let ids: Vec<i32> = tracker.players().map(|(id, _)| id).collect();
        assert_eq!(ids, [2]);
        assert_eq!(tracker.xp_player_candidates(world, None, &players).len(), 1);
        assert_eq!(
            tracker.non_spectator_player_positions(world, None, &players),
            [DVec3::new(9.0, 70.0, 8.0)]
        );
    }

    /// Entities come, move, unload with their columns, come back and go, at random, against the
    /// rule written down plainly: who is in the list, in which order, who can be seen, and how many
    /// updates each has had.
    #[test]
    fn random_columns_and_moves_match_the_rule() {
        struct Stream(u64);
        impl Stream {
            fn below(&mut self, n: usize) -> usize {
                self.0 ^= self.0 >> 12;
                self.0 ^= self.0 << 25;
                self.0 ^= self.0 >> 27;
                (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % n
            }
        }
        /// What the rule says of one entity.
        #[derive(Clone, Copy)]
        struct Model {
            id: i32,
            /// The column it stands in, and the one it is filed in.
            now: usize,
            filed: usize,
            seen: bool,
            added: bool,
            age: u32,
        }
        impl Model {
            fn file(&mut self, loaded: &[bool; 4]) {
                self.filed = self.now;
                self.seen = loaded[self.now];
            }
        }
        // An entity that stands still between its packets and takes their place at once.
        let kind = TrackedKind::Type(EntityType::EyeOfEnderSignal);
        let place = |column: usize| [column as f64 * 16.0 + 8.0, 70.0, 8.0];
        for seed in 1..60_u64 {
            let mut stream = Stream(seed);
            let mut scene = Scene::new(&[]);
            let mut list: Vec<Model> = Vec::new();
            let mut queue: VecDeque<Model> = VecDeque::new();
            let mut loaded = [false; 4];
            for step in 0..400 {
                let (id, x) = (stream.below(30) as i32, stream.below(4));
                let column = ChunkPos::new(x as i32, 0);
                match stream.below(10) {
                    0 | 1 => {
                        scene.spawn(id, kind, place(x));
                        list.retain(|model| model.id != id);
                        queue.retain(|model| model.id != id);
                        list.push(Model {
                            id,
                            now: x,
                            filed: x,
                            seen: loaded[x],
                            added: loaded[x],
                            age: 0,
                        });
                    }
                    2 | 3 => {
                        if let Some(model) = list.iter_mut().chain(&mut queue).find(|m| m.id == id)
                        {
                            model.now = x;
                            scene.teleport(id, place(x));
                            let entity = scene.get(id).entity;
                            let mut motion = scene.world.ecs.get::<&mut Velocity>(entity).unwrap();
                            motion.0 = DVec3::ZERO;
                        }
                    }
                    4 => {
                        let known = scene.tracker.get(id).is_some();
                        assert_eq!(scene.tracker.despawn(&mut scene.world, id), known);
                        list.retain(|model| model.id != id);
                        queue.retain(|model| model.id != id);
                    }
                    5 => {
                        scene.world.load_empty_chunk(column);
                        loaded[x] = true;
                    }
                    6 => {
                        scene.unload(column);
                        loaded[x] = false;
                        list.retain(|model| {
                            let taken = model.seen && model.filed == x;
                            if taken {
                                queue.push_back(Model {
                                    seen: false,
                                    ..*model
                                });
                            }
                            !taken
                        });
                    }
                    _ => {
                        scene.tick();
                        for model in &mut list {
                            model.age += u32::from(model.added);
                            model.added = true;
                            model.file(&loaded);
                        }
                        for mut model in queue.drain(..queue.len().min(10)) {
                            model.file(&loaded);
                            list.push(model);
                        }
                    }
                }
                let what = format!("seed {seed}, step {step}");
                let ids: Vec<i32> = list.iter().map(|model| model.id).collect();
                assert_eq!(scene.list(), ids, "{what}");
                let seen = list.iter().filter(|model| model.seen);
                let ids: Vec<i32> = seen.map(|model| model.id).collect();
                assert_eq!(scene.seen(), ids, "{what}");
                let ids: Vec<i32> = queue.iter().map(|model| model.id).collect();
                assert_eq!(scene.tracker.reentry, ids, "{what}");
                for model in list.iter().chain(&queue) {
                    assert_eq!(scene.age(model.id), model.age, "{what}: {}", model.id);
                }
                scene.check();
            }
        }
    }
}
