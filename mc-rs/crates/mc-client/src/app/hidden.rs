//! Players and dropped items that stand wholly behind solid blocks are not drawn: nobody could
//! see a pixel of them. `MC_HIDDEN_ENTITIES=0` draws them all.
//!
//! One exception: very rarely a closed wall is drawn with a hairline gap, a single pixel wide.
//! That pixel then shows what is behind the body instead of the body.
//!
//! Only the drawing of the body and what it wears and holds is left out. Name tags, hit boxes,
//! the entity counts of the debug screen and what mods show for an entity have their own walks,
//! which ask nothing here, and a player's skin and cape are still asked for.
//!
//! [`CoverView`] answers exactly, for a box: the lines of sight to every point of it end in the
//! terrain this frame draws. So the box must hold everything the entity draws ([`Reach`]), and
//! whoever draws in a way that this module does not know is always drawn. An entity comes back
//! in the very frame in which a point of its box is no longer covered, and goes when it was
//! covered in two frames in a row.

use std::time::Instant;

use mc_assets::BakedModel;
use mc_math::{DVec3, Vec3};
use mc_protocol::ItemStack;
use mc_render::entity::item::{emit_dropped_item, DroppedItem};
use mc_render::entity::{EntityVertex, Mat4};
use mc_render::terrain::CoverView;
use mc_world::Entity;

use crate::sync::entities::{NetworkIdMap, TrackedEntity};

/// Whoever is nearer than this to the camera is always drawn, in blocks.
const NEAR: f64 = 6.0;
/// How long an entity in sight stays unchecked, at most about this many seconds.
const CHECK_EVERY: f64 = 0.010;
/// The most frames an entity in sight stays unchecked.
const MOST_FRAMES: u64 = 16;

/// How far around the point it stands on an entity's body draws, in blocks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Reach {
    /// To every side.
    side: f32,
    /// Below and above the point.
    bottom: f32,
    top: f32,
}

impl Reach {
    /// A player's body with armour, arms and legs in any pose.
    const PLAYER: Self = Self {
        side: 1.15,
        bottom: -0.3,
        top: 2.4,
    };
    /// The flames around a burning dropped item.
    const ITEM: Self = Self {
        side: 0.4,
        bottom: -0.1,
        top: 0.8,
    };

    fn and(self, other: Self) -> Self {
        Self {
            side: self.side.max(other.side),
            bottom: self.bottom.min(other.bottom),
            top: self.top.max(other.top),
        }
    }
}

/// The shadow's size under a player and under a dropped item.
const PLAYER_SHADOW: f64 = 0.5;
const ITEM_SHADOW: f64 = 0.15;

/// The box around an entity's shadow: whole block sides on the ground below it, up to one and a
/// half blocks below somebody who jumps.
fn shadow_box(position: DVec3, size: f64) -> (DVec3, DVec3) {
    let min = (position - DVec3::splat(size)).floor();
    let max = (position + DVec3::splat(size)).floor() + DVec3::ONE;
    (min, DVec3::new(max.x, position.y.floor() + 0.05, max.z))
}

/// What a player wears and carries that reaches out of the body.
pub(crate) struct Outfit<'a> {
    pub held: Option<&'a ItemStack>,
    pub on_head: Option<&'a ItemStack>,
    pub cape: bool,
    pub burning: bool,
    /// Arrows that stick in the body.
    pub arrows: bool,
}

/// An entity that was covered when it was last checked.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Covered {
    entity: Entity,
    /// The frame of that check.
    frame: u64,
}

/// Which entities this frame leaves out.
pub(crate) struct HiddenEntities {
    on: bool,
    /// Whether this frame may leave anything out.
    active: bool,
    frame: u64,
    began: Option<Instant>,
    /// An entity in sight is checked in every so many frames.
    every: u64,
    /// Nothing is kept of those in sight, so with nobody covered nothing is looked up.
    covered: NetworkIdMap<Covered>,
    reaches: ItemReaches,
}

impl Default for HiddenEntities {
    fn default() -> Self {
        Self {
            on: std::env::var_os("MC_HIDDEN_ENTITIES").is_none_or(|value| value != "0"),
            active: false,
            frame: 0,
            began: None,
            every: 1,
            covered: NetworkIdMap::default(),
            reaches: ItemReaches::default(),
        }
    }
}

impl HiddenEntities {
    /// Starts a frame. `allowed` is false while more than the picture through the player's own
    /// eyes depends on the entities.
    pub(crate) fn begin(&mut self, allowed: bool) {
        self.active = self.on && allowed;
        if !self.active {
            self.covered.clear();
            self.began = None;
            return;
        }
        let now = Instant::now();
        let took = self
            .began
            .replace(now)
            .map_or(CHECK_EVERY, |before| (now - before).as_secs_f64());
        self.every = ((CHECK_EVERY / took.max(1e-6)) as u64).clamp(1, MOST_FRAMES);
        self.frame += 1;
        // Those that left the world or the view.
        if self.frame.is_multiple_of(1024) {
            let frame = self.frame;
            self.covered.retain(|_, covered| covered.frame + 1 == frame);
        }
    }

    /// Whether this frame may leave anything out.
    pub(crate) fn active(&self) -> bool {
        self.active
    }

    /// Whether to leave out the player `tracked`, who is drawn at `position`. `hand` is asked for
    /// the model of the item in the hand and its matrix, relative to `camera`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn player<'v, 'c: 'v>(
        &mut self,
        id: i32,
        tracked: &TrackedEntity,
        position: DVec3,
        camera: DVec3,
        outfit: &Outfit<'_>,
        hand: impl FnOnce(&ItemStack) -> Option<(&'static BakedModel, Mat4)>,
        view: impl FnOnce() -> Option<&'v CoverView<'c>>,
    ) -> bool {
        if !self.is_due(id, tracked.entity) {
            return false;
        }
        let covered = stands(tracked)
            && view().is_some_and(|view| {
                far_enough(view, position)
                    && player_reach(outfit)
                        .is_some_and(|reach| covers(view, position, reach, PLAYER_SHADOW))
                    && outfit.held.is_none_or(|stack| {
                        self.reaches
                            .held(stack, camera, hand)
                            .is_some_and(|around| {
                                around.is_none_or(|(min, max)| view.hides(min, max))
                            })
                    })
            });
        self.note(id, tracked.entity, covered)
    }

    /// Whether to leave out the dropped item `tracked`, a stack of `stack` that lies at
    /// `position`.
    pub(crate) fn item<'v, 'c: 'v>(
        &mut self,
        id: i32,
        tracked: &TrackedEntity,
        position: DVec3,
        stack: impl FnOnce() -> Option<ItemStack>,
        view: impl FnOnce() -> Option<&'v CoverView<'c>>,
    ) -> bool {
        if !self.is_due(id, tracked.entity) {
            return false;
        }
        let covered = view().is_some_and(|view| {
            far_enough(view, position)
                && stack()
                    .and_then(|stack| self.reaches.dropped(&stack))
                    .is_some_and(|reach| covers(view, position, reach, ITEM_SHADOW))
        });
        self.note(id, tracked.entity, covered)
    }

    /// Whether to check the entity in this frame: one that was covered in the last frame always,
    /// any other now and then. When not, it is drawn.
    fn is_due(&self, id: i32, entity: Entity) -> bool {
        let number = self.frame + u64::from(id.unsigned_abs());
        self.active
            && (number.is_multiple_of(self.every)
                || !self.covered.is_empty()
                    && self
                        .covered
                        .get(&id)
                        .is_some_and(|before| self.in_last_frame(before, entity)))
    }

    fn in_last_frame(&self, covered: &Covered, entity: Entity) -> bool {
        covered.entity == entity && covered.frame + 1 == self.frame
    }

    /// Notes a check's answer; whether the entity is left out.
    fn note(&mut self, id: i32, entity: Entity, covered: bool) -> bool {
        if !covered {
            self.covered.remove(&id);
            return false;
        }
        let now = Covered {
            entity,
            frame: self.frame,
        };
        let before = self.covered.insert(id, now);
        before.is_some_and(|before| self.in_last_frame(&before, entity))
    }
}

/// How far a standing player with this outfit draws, without the item in the hand; `None` when
/// that is not known.
fn player_reach(outfit: &Outfit<'_>) -> Option<Reach> {
    if let Some(stack) = outfit.on_head {
        let item = mc_data::ItemId(u16::try_from(stack.item_id).ok()?);
        // Everything but armour is a model of its own there.
        item.try_props()?.armor_slot?;
    }
    let mut reach = Reach::PLAYER;
    let mut also = |side, bottom, top| {
        reach = reach.and(Reach { side, bottom, top });
    };
    if outfit.cape {
        also(1.5, -0.6, 2.6);
    }
    if outfit.arrows {
        also(1.5, -1.1, 2.9);
    }
    if outfit.burning {
        also(1.0, -0.3, 2.9);
    }
    Some(reach)
}

/// Whether the player stands upright on the ground or in the air, so that [`Reach`] fits.
fn stands(tracked: &TrackedEntity) -> bool {
    tracked.render.death_time == 0
        && !tracked.sleeping
        && tracked.riding_entity.is_none()
        && !tracked.render.entity.riding
        && !tracked.render.entity.child
        // These two are drawn head down.
        && !matches!(tracked.player_username(), Some("Dinnerbone" | "Grumm"))
}

fn far_enough(view: &CoverView<'_>, position: DVec3) -> bool {
    (position - view.eye()).length_squared() >= NEAR * NEAR
}

/// Whether the body and the shadow of an entity at `position` are out of sight.
fn covers(view: &CoverView<'_>, position: DVec3, reach: Reach, shadow: f64) -> bool {
    let side = f64::from(reach.side);
    let (from, to) = shadow_box(position, shadow);
    view.hides(
        position + DVec3::new(-side, f64::from(reach.bottom), -side),
        position + DVec3::new(side, f64::from(reach.top), side),
    ) && view.hides(from, to)
}

/// How far the items' models reach, by the model's address: a loaded model is never freed.
#[derive(Default)]
struct ItemReaches {
    /// The corners of the box around a held item, before its matrix.
    held: mc_core::FastMap<usize, (Vec3, Vec3)>,
    dropped: mc_core::FastMap<usize, Reach>,
    vertices: Vec<EntityVertex>,
}

impl ItemReaches {
    /// The most items a table holds before it starts over.
    const MOST: usize = 4096;

    /// The box around `stack` in the hand that `hand` puts it in, or `Some(None)` when nothing of
    /// it is drawn. `None` when that is not known.
    fn held(
        &mut self,
        stack: &ItemStack,
        camera: DVec3,
        hand: impl FnOnce(&ItemStack) -> Option<(&'static BakedModel, Mat4)>,
    ) -> Option<Option<(DVec3, DVec3)>> {
        if is_drawn_by_code(stack) {
            return None;
        }
        let Some((model, matrix)) = hand(stack) else {
            return Some(None);
        };
        if mc_render::entity::tilepass::is_builtin_entity_model(model) {
            return None;
        }
        let (from, to) = self.held_model(stack, model);
        let corners: [Vec3; 8] = std::array::from_fn(|corner| {
            let side = |bit: usize, axis: usize| {
                if corner & bit == 0 {
                    from[axis]
                } else {
                    to[axis]
                }
            };
            matrix.transform_point3(Vec3::new(side(1, 0), side(2, 1), side(4, 2)))
        });
        let min = corners.into_iter().fold(Vec3::MAX, Vec3::min) - Vec3::splat(0.01);
        let max = corners.into_iter().fold(Vec3::MIN, Vec3::max) + Vec3::splat(0.01);
        let at = |corner: Vec3| camera + DVec3::from(corner.to_array().map(f64::from));
        Some(Some((at(min), at(max))))
    }

    fn held_model(&mut self, stack: &ItemStack, model: &'static BakedModel) -> (Vec3, Vec3) {
        let key = std::ptr::from_ref(model) as usize;
        if let Some(corners) = self.held.get(&key) {
            return *corners;
        }
        self.vertices.clear();
        super::driver::emit_held_item_model(stack, model, Mat4::IDENTITY, &mut self.vertices);
        let points = || self.vertices.iter().map(|vertex| Vec3::from(vertex.pos));
        let corners = (
            points().reduce(Vec3::min).unwrap_or(Vec3::ZERO),
            points().reduce(Vec3::max).unwrap_or(Vec3::ZERO),
        );
        if self.held.len() >= Self::MOST {
            self.held.clear();
        }
        self.held.insert(key, corners);
        corners
    }

    /// How far a dropped stack reaches; `None` when that is not known.
    fn dropped(&mut self, stack: &ItemStack) -> Option<Reach> {
        let item = mc_data::ItemId(u16::try_from(stack.item_id).ok()?);
        item.try_props()?;
        if is_drawn_by_code(stack) {
            return None;
        }
        let model = mc_ui::screens::container::stack_ext::item_model(item, stack, None);
        if mc_render::entity::tilepass::is_builtin_entity_model(model) {
            return None;
        }
        let key = std::ptr::from_ref(model) as usize;
        if let Some(reach) = self.dropped.get(&key) {
            return Some(*reach);
        }
        // The most copies that a stack shows.
        let item = DroppedItem {
            stack_size: 64,
            gui_3d: model.gui_3d,
            ground_scale: model.transforms.ground.scale,
            ..DroppedItem::default()
        };
        self.vertices.clear();
        emit_dropped_item(&item, model, Mat4::IDENTITY, 0.0, &mut self.vertices);
        let mut reach = Reach::ITEM;
        for vertex in &self.vertices {
            let [x, y, z] = vertex.pos;
            // It spins, and floats up and down by up to a fifth of a block.
            reach = reach.and(Reach {
                side: x.hypot(z) + 0.05,
                bottom: y - 0.25,
                top: y + 0.25,
            });
        }
        if self.dropped.len() >= Self::MOST {
            self.dropped.clear();
        }
        self.dropped.insert(key, reach);
        Some(reach)
    }
}

/// Whether the item is no model of its own but a chest, a banner or a head that code draws.
fn is_drawn_by_code(stack: &ItemStack) -> bool {
    crate::app::tiles::builtin_tile_item_from_stack(stack).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active() -> HiddenEntities {
        HiddenEntities {
            on: true,
            ..HiddenEntities::default()
        }
    }

    fn entity(number: u64) -> Entity {
        Entity::from_bits(1 << 32 | number).expect("an entity")
    }

    /// One frame in which the entity is checked, if it is due; whether it is left out.
    fn frame(hidden: &mut HiddenEntities, who: Entity, covered: bool) -> bool {
        hidden.begin(true);
        hidden.every = 1;
        hidden.is_due(7, who) && hidden.note(7, who, covered)
    }

    #[test]
    fn it_goes_after_two_covered_checks_and_comes_back_at_once() {
        let who = entity(1);
        let mut hidden = active();
        let mut frame = |covered| frame(&mut hidden, who, covered);
        assert!(!frame(true));
        assert!(frame(true));
        assert!(frame(true));
        assert!(!frame(false));
        assert!(!frame(true));
        assert!(frame(true));
    }

    #[test]
    fn whoever_was_not_covered_in_the_last_frame_is_drawn() {
        let (who, other) = (entity(1), entity(2));
        let mut hidden = active();
        assert!(!frame(&mut hidden, who, true));
        assert!(frame(&mut hidden, who, true));
        // Another entity with the same number.
        assert!(!frame(&mut hidden, other, true));
        assert!(frame(&mut hidden, other, true));
        // One that was out of the view for a frame.
        hidden.begin(true);
        assert!(!frame(&mut hidden, other, true));
        assert!(frame(&mut hidden, other, true));
        // Nothing is left out while it is not allowed, nor right after.
        hidden.begin(false);
        assert!(!hidden.is_due(7, other));
        assert!(!frame(&mut hidden, other, true));
        assert!(frame(&mut hidden, other, true));
    }

    #[test]
    fn those_in_sight_are_checked_now_and_then_and_covered_ones_in_every_frame() {
        let who = entity(1);
        let mut hidden = active();
        let mut checks = 0;
        for _ in 0..80 {
            hidden.begin(true);
            hidden.every = 8;
            if hidden.is_due(3, who) {
                checks += 1;
                hidden.note(3, who, false);
            }
        }
        assert_eq!(checks, 10);
        assert!(hidden.covered.is_empty());
        hidden.note(3, who, true);
        for _ in 0..80 {
            hidden.begin(true);
            hidden.every = 8;
            assert!(hidden.is_due(3, who));
            assert!(hidden.note(3, who, true));
        }
        // Whoever is gone is forgotten.
        for _ in 0..1024 {
            hidden.begin(true);
        }
        assert!(hidden.covered.is_empty());
    }

    fn stack(name: &str) -> ItemStack {
        ItemStack {
            item_id: mc_data::item_by_name(name).expect("an item").0 as i16,
            count: 1,
            damage: 0,
            nbt: None,
        }
    }

    #[test]
    fn a_player_with_something_unknown_on_the_head_or_in_the_hand_is_always_drawn() {
        let reach = |on_head: Option<&ItemStack>| {
            player_reach(&Outfit {
                held: None,
                on_head,
                cape: false,
                burning: false,
                arrows: false,
            })
        };
        assert_eq!(reach(None), Some(Reach::PLAYER));
        assert_eq!(
            reach(Some(&stack("minecraft:iron_helmet"))),
            Some(Reach::PLAYER)
        );
        for name in ["minecraft:skull", "minecraft:chest", "minecraft:pumpkin"] {
            assert_eq!(reach(Some(&stack(name))), None, "{name}");
        }
        let mut reaches = ItemReaches::default();
        for name in ["minecraft:skull", "minecraft:chest", "minecraft:banner"] {
            let held = reaches.held(&stack(name), DVec3::ZERO, |_| None);
            assert_eq!(held, None, "{name}");
            assert_eq!(reaches.dropped(&stack(name)), None, "{name}");
        }
    }

    #[test]
    fn the_shadows_box_holds_every_block_side_it_can_lie_on() {
        let (min, max) = shadow_box(DVec3::new(0.4, 64.0, 0.7), PLAYER_SHADOW);
        assert_eq!(min, DVec3::new(-1.0, 63.0, 0.0));
        assert_eq!((max.x, max.z), (1.0, 2.0));
        assert!(max.y > 64.0 + 0.015_625);
        // In a jump the ground is up to a block and a half below.
        let (min, _) = shadow_box(DVec3::new(0.4, 65.45, 0.7), PLAYER_SHADOW);
        assert_eq!(min.y, 64.0);
    }
}
