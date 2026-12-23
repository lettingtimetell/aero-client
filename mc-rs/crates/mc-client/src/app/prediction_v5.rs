//! 1.7.10 support: the client half of vanilla 1.7.10's local predictions (the rules are
//! `interact::v5`'s, in `prediction_rules_v5.rs`): the right click with an item whose
//! client-side `onItemRightClick` differs from 1.8.9's (buckets, the glass bottle, the lily pad,
//! the boat, the written book), the cake's six bites, and the player and entity facts those rules
//! read. A child of `interact_v5` (the driver's 1.7.10 clicks) for `Client`'s private state.

use super::*;

/// The items whose client-side `onItemRightClick` 1.7.10 runs differently from 1.8.9: the empty,
/// water and lava buckets, the lily pad and the glass bottle (their item ray), the boat (its ray
/// and spawn test) and the written book (1.7.10 opens it on the client).
fn right_click_differs_v5(item_id: i16) -> bool {
    matches!(item_id, 111 | 325 | 326 | 327 | 333 | 374 | 387)
}

impl Client {
    /// The placing player as 1.7.10's placement callbacks read it: the current yaw, `posX` and
    /// `posZ`, the eye-level `posY` and `yOffset` of the 1.7.10 predictor (java17
    /// `EntityClientPlayerMP`).
    pub(super) fn placer_v5(&self) -> interact::v5::PlacerV5 {
        let predictor = self.session.as_ref().and_then(Session::predictor);
        let Some(predictor) = predictor else {
            return interact::v5::PlacerV5 {
                yaw: 0.0,
                pos: DVec3::ZERO,
                y_offset: mc_physics::v5::PLAYER_Y_OFFSET,
            };
        };
        let state = &predictor.state;
        let (pos_y, y_offset) = predictor.v5().map_or(
            (
                state.pos.y + f64::from(mc_physics::v5::PLAYER_Y_OFFSET),
                mc_physics::v5::PLAYER_Y_OFFSET,
            ),
            |v5| (v5.pos_y(), v5.y_offset()),
        );
        interact::v5::PlacerV5 {
            yaw: state.yaw,
            pos: DVec3::new(state.pos.x, pos_y, state.pos.z),
            y_offset,
        }
    }

    /// The boxes java17 `ItemBlock.onItemUse`'s `canPlaceEntityOnSide(.., player, ..)` checks
    /// (`item/ItemBlock.java:93`): `checkNoEntityCollision` skips the entity it is handed
    /// (`world/World.java:1950-1965`), so there the placing player never blocks its own block.
    /// The pre-click test (`func_150936_a`), `ItemReed` and the merges of `ItemSlab` and
    /// `ItemSnow` pass null and see `blocking` whole. The two tests pick different cells only on
    /// a snow layer of two or more layers: the pre-click test checks the snow's own cell,
    /// `onItemUse` the next cell along the clicked side.
    pub(super) fn item_block_blockers_v5(&self, blocking: &[mc_math::Aabb]) -> Vec<mc_math::Aabb> {
        let player = self
            .session
            .as_ref()
            .and_then(Session::predictor)
            .map(|predictor| predictor.state.aabb());
        let mut others = blocking.to_vec();
        if let Some(index) = player.and_then(|player| others.iter().position(|b| *b == player)) {
            others.remove(index);
        }
        others
    }

    /// The start of the 1.7.10 item ray ([`interact::v5::item_ray_start`]) from the predictor's
    /// previous and current position, `posY` being the eye in both.
    fn item_ray_start_v5(&self) -> Option<DVec3> {
        let predictor = self.session.as_ref().and_then(Session::predictor)?;
        let state = &predictor.state;
        let (prev_y, pos_y, y_offset) = predictor.v5().map_or_else(
            || {
                let eye = f64::from(mc_physics::v5::PLAYER_Y_OFFSET);
                (
                    state.prev_pos.y + eye,
                    state.pos.y + eye,
                    mc_physics::v5::PLAYER_Y_OFFSET,
                )
            },
            |v5| (v5.prev_pos_y(), v5.pos_y(), v5.y_offset()),
        );
        Some(interact::v5::item_ray_start(
            DVec3::new(state.prev_pos.x, prev_y, state.prev_pos.z),
            DVec3::new(state.pos.x, pos_y, state.pos.z),
            y_offset,
        ))
    }

    /// java17: `PlayerControllerMP.sendUseItem` (`client/multiplayer/PlayerControllerMP.java:
    /// 344-366`) in a 1.7.10 session: `syncCurrentPlayItem`, the untargeted C08, then
    /// `ItemStack.useItemRightClick`. The items of [`right_click_differs_v5`] run 1.7.10's
    /// client-side `onItemRightClick` here; every other item goes through 1.8.9's
    /// [`Self::send_use_item`], whose item bodies 1.7.10 shares.
    ///
    /// * buckets, the glass bottle and the lily pad: [`interact::v5::liquid_item_use`] from the
    ///   1.7.10 item ray's start ([`Self::item_ray_start_v5`]);
    /// * the boat: [`interact::v5::boat_item_use`], with 1.7.10's entity boxes and borders;
    /// * the written book: `ItemEditableBook.onItemRightClick` calls `displayGUIBook`
    ///   (`item/ItemEditableBook.java:67-71`), and 1.7.10's `EntityPlayerSP.displayGUIBook`
    ///   opens a written book read-only (`client/entity/EntityPlayerSP.java:351-363`), where
    ///   1.8.9 waits for the server's `MC|BOpen`, which a 1.7.10 server never sends.
    pub(super) fn send_use_item_v5(&mut self, held: Option<mc_protocol::ItemStack>) {
        let Some(stack) = held
            .clone()
            .filter(|stack| right_click_differs_v5(stack.item_id))
        else {
            return self.send_use_item(held);
        };
        let slot = self.held_slot();
        let creative = self.is_creative();
        // `useItemRightClick` runs after the C08, on the world the C08 left; read it first, as
        // `send_use_item` does, because the packet borrows the session.
        let start = self.item_ray_start_v5();
        let look = self
            .session
            .as_ref()
            .and_then(Session::predictor)
            .map(|predictor| (predictor.state.yaw, predictor.state.pitch));
        let liquid = self.session.as_ref().zip(start).zip(look).and_then(
            |((session, start), (yaw, pitch))| {
                interact::v5::liquid_item_use(
                    &session.state().world,
                    start,
                    yaw,
                    pitch,
                    &stack,
                    creative,
                    session.state().local.dimension,
                )
            },
        );
        let boat = if stack.item_id == 333 {
            let collidable = self.boat_eye_obstacles_v5();
            let entities = self.entity_boxes_v5();
            self.session.as_ref().zip(start).zip(look).and_then(
                |((session, start), (yaw, pitch))| {
                    interact::v5::boat_item_use(
                        &session.state().world,
                        start,
                        yaw,
                        pitch,
                        &stack,
                        &collidable,
                        &entities,
                    )
                },
            )
        } else {
            None
        };
        if let Some(session) = &mut self.session {
            session.player_action(move |out, packets| out.use_item(slot, held, packets));
        }
        if let Some(prediction) = liquid {
            self.apply_liquid_prediction(slot, prediction, Some(&stack));
        } else if boat.is_some() && !creative {
            // java17 `ItemBoat.onItemRightClick`: `--itemStackIn.stackSize` outside creative;
            // `sendUseItem` then reports the change (`rightClickMouse` resets the equip).
            self.decrement_selected_stack_v5(Some(&stack));
            if let Some(render) = &self.render {
                render
                    .first_person
                    .with(|phase| phase.render_state.reset_equipped_progress2());
            }
        }
        if stack.item_id == 387 {
            let author = self
                .session
                .as_ref()
                .map(|session| session.state().local.username.clone())
                .unwrap_or_default();
            self.show_screen(Some(Ui::Book(Box::new(BookScreen::new(
                stack, author, false,
            )))));
        }
    }

    /// The 1.7.10 box at the tick ([`interact::v5::entity_bounding_box`]) of every entity in a loaded
    /// column, with what `canBeCollidedWith` needs, and the local player's box.
    fn entity_boxes_with_kinds_v5(
        &self,
    ) -> Vec<(mc_math::Aabb, Option<mc_data::EntityType>, bool)> {
        let Some(session) = &self.session else {
            return Vec::new();
        };
        let world = &session.state().world;
        let local = session.state().local.entity_id;
        let mut boxes: Vec<_> = session
            .state()
            .entities
            .iter_in_columns()
            .filter(|(network_id, _)| *network_id != local)
            .filter_map(|(_, tracked)| {
                let kind = tracked.kind.entity_type();
                if kind.is_none() && tracked.uuid.is_none() {
                    return None;
                }
                let pos = tracked.position(world);
                let bounds = interact::v5::entity_bounding_box(
                    world,
                    tracked.entity,
                    kind,
                    pos,
                    tracked.bounding_box(world),
                );
                let collidable = interact::can_be_collided_with(
                    kind,
                    interact::CollisionState {
                        dead: tracked.render.death_time >= interact::DEATH_ANIMATION_TICKS,
                        marker: false,
                    },
                );
                Some((bounds, kind, collidable))
            })
            .collect();
        if let Some(predictor) = session.predictor() {
            // `EntityLivingBase.canBeCollidedWith` is `!isDead`; the local player is excluded
            // from the eye test by `getEntitiesWithinAABBExcludingEntity(player, ..)` but is in
            // the new boat's collision query.
            boxes.push((predictor.state.aabb(), None, false));
        }
        boxes
    }

    /// The boxes java17 `ItemBoat.onItemRightClick` (`item/ItemBoat.java:44-60`) tests the ray's
    /// start against: each other entity that `canBeCollidedWith`, its box grown by its 1.7.10
    /// `getCollisionBorderSize` ([`interact::v5::collision_border_size`]: 0.1 for an item frame,
    /// whose 1.8.9 border is 0).
    fn boat_eye_obstacles_v5(&self) -> Vec<mc_math::Aabb> {
        self.entity_boxes_with_kinds_v5()
            .into_iter()
            .filter(|(_, _, collidable)| *collidable)
            .map(|(bounds, kind, _)| {
                let border = f64::from(interact::v5::collision_border_size(kind));
                bounds.expand_as_given(border, border, border)
            })
            .collect()
    }

    /// Every entity box the new boat's `getCollidingBoundingBoxes` meets: the boat's
    /// `getCollisionBox(other)` is the other entity's box, for any entity (java17
    /// `EntityBoat.getCollisionBox`, `World.getCollidingBoundingBoxes`, `world/World.java:
    /// 1340-1356`), the local player's included.
    fn entity_boxes_v5(&self) -> Vec<mc_math::Aabb> {
        self.entity_boxes_with_kinds_v5()
            .into_iter()
            .map(|(bounds, _, _)| bounds)
            .collect()
    }

    /// [`Self::apply_entity_local_prediction`] with 1.7.10's foal growth: java17 `EntityHorse.
    /// interact` grows a foal through `EntityAgeable.addGrowth` on the exact age the 1.7.10
    /// watcher carries ([`crate::sync::EntityTracker::add_growth_v5`]), so a fed foal stays a
    /// foal unless it was near grown up; the heal, temper, love and chest are 1.8.9's
    /// (`EntityTracker::apply_client_horse_item`). Every other prediction is 1.8.9's.
    pub(super) fn apply_entity_local_prediction_v5(
        &mut self,
        network_id: i32,
        generation: mc_world::Entity,
        slot: u8,
        prediction: interact::EntityLocalInteraction,
        held: Option<&mc_protocol::ItemStack>,
    ) {
        let interact::EntityLocalInteraction::Horse(horse) = prediction else {
            return self
                .apply_entity_local_prediction(network_id, generation, slot, prediction, held);
        };
        let applied = self.session.as_mut().is_some_and(|session| {
            let state = session.state_mut();
            let rest = state.entities.apply_client_horse_item(
                &mut state.world,
                network_id,
                generation,
                0,
                horse.heal,
                horse.starts_in_love,
                horse.temper_increase,
                horse.chest,
            );
            let grown = horse.growth > 0
                && state.entities.add_growth_v5(
                    &mut state.world,
                    network_id,
                    generation,
                    horse.growth,
                );
            rest || grown
        });
        if applied && horse.decrement_stack {
            self.decrement_entity_stack(slot, held);
        }
    }

    /// The boxes java17 `EntityHanging.onValidSurface` meets besides blocks: the boats' and
    /// minecarts' (the only 1.7.10 entities whose `getBoundingBox` is not null, `EntityBoat`,
    /// `EntityMinecart`), then every other hanging entity's (paintings, item frames, leash knots),
    /// all as 1.7.10 builds them ([`interact::v5::entity_bounding_box`]).
    pub(super) fn hanging_item_boxes_v5(&self) -> (Vec<mc_math::Aabb>, Vec<mc_math::Aabb>) {
        use mc_data::EntityType as E;
        let mut vehicles = Vec::new();
        let mut hanging = Vec::new();
        for (bounds, kind, _) in self.entity_boxes_with_kinds_v5() {
            match kind {
                Some(
                    E::Boat
                    | E::MinecartRideable
                    | E::MinecartChest
                    | E::MinecartFurnace
                    | E::MinecartTNT
                    | E::MinecartHopper
                    | E::MinecartSpawner
                    | E::MinecartCommandBlock,
                ) => vehicles.push(bounds),
                Some(E::Painting | E::ItemFrame | E::LeashKnot) => hanging.push(bounds),
                _ => {}
            }
        }
        (vehicles, hanging)
    }

    /// java17: `BlockCake.onBlockActivated` (`block/BlockCake.java:84-88`) on the client: the
    /// click is consumed, and a hungry, vulnerable player (`EntityPlayer.canEat(false)`, the
    /// same as 1.8.9's) eats a slice ([`interact::v5::eat_cake`]: six bites) and gains
    /// `addStats(2, 0.1F)`. `false` if `pos` holds no cake.
    pub(super) fn activate_cake_v5(&mut self, pos: mc_math::BlockPos) -> bool {
        let Some(session) = self.session.as_ref() else {
            return false;
        };
        if session.state().world.block_at(pos).block().0 != 92 {
            return false;
        }
        if self.player_hud.food >= 20 || session.state().local.abilities.invulnerable {
            return true;
        }
        self.eat_cake_v5(pos);
        true
    }

    /// The bite itself: the block (`func_150036_b`'s six bites) and the food stats.
    fn eat_cake_v5(&mut self, pos: mc_math::BlockPos) {
        let food = interact::cake_food_stats(self.player_hud.food, self.player_hud.saturation);
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if interact::v5::eat_cake(&mut session.state_mut().world, pos) {
            session.state_mut().local.food_level = food.food_level;
            session.state_mut().local.saturation = food.saturation;
            self.player_hud.food = food.food_level;
            self.player_hud.saturation = food.saturation;
        }
    }

    /// [`Self::apply_local_block_click`] with 1.7.10's cake: `BlockCake.onBlockClicked`
    /// (`block/BlockCake.java:90-93`) takes the same six bites as the right click. The other
    /// first-click callbacks (redstone ore, dragon egg) are 1.8.9's, which 1.7.10 shares.
    pub(super) fn apply_local_block_click_v5(&mut self) {
        let Some((pos, bites)) = self.controller.take_cake_click_v5() else {
            return self.apply_local_block_click();
        };
        let invulnerable = self
            .session
            .as_ref()
            .is_some_and(|session| session.state().local.abilities.invulnerable);
        if self.player_hud.food >= 20 || invulnerable {
            return;
        }
        // A server block change since the click names another state: nothing to eat.
        let current = self
            .session
            .as_ref()
            .map(|session| session.state().world.block_at(pos));
        if current.is_some_and(|state| state.block().0 == 92 && state.meta() & 7 == bites) {
            self.eat_cake_v5(pos);
        }
    }
}

#[cfg(test)]
#[path = "prediction_v5_tests.rs"]
mod tests;
