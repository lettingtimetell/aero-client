//! The 60 TPS mode's fast entities: the other members of the local player's group, whose
//! movement the server sends every sub-tick.
//!
//! Between world ticks they step on their own ([`EntityTracker::tick_fast_entities`]): one step
//! of the packet ease, so it covers three sub-ticks instead of three ticks, and their look. At
//! the world tick the ordinary walk steps them like everything else, and reads their one
//! sub-tick of movement at the world tick's scale for the limbs and the body
//! (`advance_render_state`). Their body, limbs, arm swing and timers stay on the world tick.
//!
//! The frame draws them with the sub-tick partial ([`TrackedEntity::render_pos`],
//! [`TrackedEntity::render_params`]). At the vanilla rate the set is empty and nothing here runs.

use std::collections::BTreeSet;

use mc_world::World;

use super::{
    advance_packet_interpolation, current_position, current_rotation, EntityTracker, TrackedEntity,
    TrackedKind,
};

impl EntityTracker {
    /// The fast entities from here on, and the sub-tick about to step them (0 is the world
    /// tick's walk). Called at every sub-tick; with an empty set before and after, it does
    /// nothing.
    pub(crate) fn set_fast_entities(&mut self, fast: &BTreeSet<i32>, sub_index: u32) {
        if fast.is_empty() && self.fast_entities.is_empty() {
            return;
        }
        if *fast != self.fast_entities {
            for id in &self.fast_entities {
                if !fast.contains(id) {
                    if let Some(tracked) = self.by_network_id.get_mut(id) {
                        tracked.tps_fast = false;
                    }
                }
            }
            self.fast_entities = fast.clone();
        }
        let index = u8::try_from(sub_index).unwrap_or(0);
        for id in &self.fast_entities {
            if let Some(tracked) = self.by_network_id.get_mut(id) {
                // A reused id is a new entity: it is fast if it is a player the set names.
                tracked.tps_fast = steps_every_sub_tick(tracked);
                tracked.tps_sub_index = index;
            }
        }
    }

    /// Step every fast entity one sub-tick, between world ticks. One that the next world tick does
    /// not update either ([`TrackedEntity::ticks`]) waits with it.
    pub(crate) fn tick_fast_entities(&mut self, world: &mut World) {
        for id in &self.fast_entities {
            let Some(tracked) = self.by_network_id.get_mut(id) else {
                continue;
            };
            if tracked.tps_fast && tracked.ticks() {
                step(world, tracked);
                tracked.file(world, current_position(world, tracked));
            }
        }
    }
}

/// Which entities step every sub-tick: the group's players. Their projectiles are not fast yet.
fn steps_every_sub_tick(tracked: &TrackedEntity) -> bool {
    tracked.kind == TrackedKind::Player
}

/// One sub-tick of a fast entity: the previous samples the frame interpolates from, then the
/// packet ease's step and the pitch it turned to. The head yaw is the head-look packet's, which
/// arrives as it is.
fn step(world: &mut World, tracked: &mut TrackedEntity) {
    let (yaw, pitch) = current_rotation(world, tracked);
    tracked.prev_rotation_yaw = yaw;
    tracked.prev_rotation_pitch = pitch;
    tracked.last_tick_pos = current_position(world, tracked);
    tracked.render.prev_head_yaw = tracked.render.head_yaw;
    tracked.render.prev_pitch = tracked.render.pitch;
    advance_packet_interpolation(world, tracked);
    tracked.render.pitch = current_rotation(world, tracked).1;
}
