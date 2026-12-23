//! `ItemRenderer.updateEquippedItem`'s test of whether the hand still holds the
//! stack it is drawing, with Java's object identity.
//!
//! Vanilla latches `itemToRender`, an `ItemStack` *object*, and every tick compares it with the
//! inventory's current stack by `getIsItemStackEqual` (item, count, damage and NBT). An object
//! compared with itself is always equal, so a stack the client mutates in place never starts the
//! equip animation by itself: a placed block's `--stackSize`, a sword's hit damage, a bow's shot
//! damage, a thrown snowball, eaten food. A server `S2FPacketSetSlot` instead puts a *new* object
//! in the slot that is equal only by value; after one, the latched object is stale, and the next
//! in-place write does re-equip.
//!
//! mc-rs's player container gives each slot object an identity
//! (`Container::slot_stack_identity`): a replacement renews it, an in-place write
//! (`Container::set_slot_contents_in_place`) keeps it. [`EquipLatch`] holds the latched object's
//! identity and value; the value follows in-place writes while that object is still the slot's,
//! and freezes once it has been replaced, as a Java reference would.
//!
//! Before this, mc-rs keyed the animation on the held stack's *value*, so every predicted
//! placement, hit, shot or throw looked like a new item: the block in hand sank and rose over six
//! ticks per placement while bridging, where vanilla snaps it down and raises it over three
//! (`resetEquippedProgress`). The tests replay `javaref/HeldEquipTraceRef.java`'s traces of the
//! real `ItemRenderer`.
//!
//! 1.7.10 asks for the drawn object itself, in the slot it was raised in, and draws another object
//! with its item and damage in its place at once ([`EquipLatch::matches_v5`],
//! [`EquipLatch::takes_over_v5`]). So a server's echo of a placed block or a hit leaves nothing
//! behind for the next one, while switching between two equal stacks does sink the hand, one tick
//! late.
//!
//! The client asks one thing more once vanilla's test has found another stack: whether only its
//! durability is another ([`EquipLatch::durability_changed`]). If so it latches the new stack
//! without the animation ([`EquipLatch::follow`], `app/held_item_fix.rs`).

use mc_protocol::ItemStack;
use mc_ui::screens::container::stack_ext::is_stack_damageable;

/// Java's `itemToRender` reference: the latched object's identity and its value.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EquipLatch {
    /// The latched object's container identity; meaningless while `value` is `None`.
    identity: u64,
    /// The latched object's value; `None` is Java's `itemToRender == null`.
    value: Option<ItemStack>,
    /// The hotbar slot the latched stack was last found in. Vanilla's test doesn't read it.
    slot: u8,
    /// The render phases were rebuilt (a resource reload): the new
    /// first-person phase has no model for the latched stack yet.
    model_stale: bool,
}

impl EquipLatch {
    /// The first-person phase was rebuilt without the latched stack's
    /// model; the next tick that still holds the latched stack selects it again (no equip edge).
    pub fn mark_model_stale(&mut self) {
        self.model_stale = true;
    }

    /// Whether the latched stack's model must be selected again, clearing
    /// the mark.
    pub fn take_model_stale(&mut self) -> bool {
        std::mem::take(&mut self.model_stale)
    }

    /// `itemToRender.getIsItemStackEqual(current)` with `updateEquippedItem`'s null cases (both
    /// null is equal, one null is not). `current` is the `(identity, stack)` of the held `slot`.
    ///
    /// When `current` is the latched object itself it is equal by definition, and its value is
    /// refreshed: Java's reference sees every in-place write.
    pub fn matches(&mut self, current: Option<(u64, &ItemStack)>, slot: u8) -> bool {
        let equal = match (&mut self.value, current) {
            (None, None) => true,
            (Some(latched), Some((identity, stack))) if identity == self.identity => {
                if latched != stack {
                    *latched = stack.clone();
                }
                true
            }
            (Some(latched), Some((_, stack))) => latched == stack,
            _ => false,
        };
        if equal {
            self.slot = slot;
        }
        equal
    }

    /// [`Self::matches`] by 1.7.10's rule: the latched object itself, in the slot it was raised in
    /// (`raised_here`: `equippedItemSlot` is the held slot).
    ///
    /// java17: `ItemRenderer.updateEquippedItem` (`client/renderer/ItemRenderer.java:653`).
    pub fn matches_v5(&mut self, current: Option<(u64, &ItemStack)>, raised_here: bool) -> bool {
        match (&mut self.value, current) {
            (None, None) => true,
            (Some(latched), Some((identity, stack))) if identity == self.identity => {
                if latched != stack {
                    *latched = stack.clone();
                }
                raised_here
            }
            _ => false,
        }
    }

    /// 1.7.10's second look, once [`Self::matches_v5`] said no: another object with the latched
    /// one's item and damage, whatever its count and tags, is drawn in its place from now on
    /// (`itemToRender = var2`). It is still not raised in its slot, which the next tick finds.
    pub fn takes_over_v5(&mut self, current: Option<(u64, &ItemStack)>, slot: u8) -> bool {
        let takes_over = match (&self.value, current) {
            (Some(latched), Some((identity, stack))) => {
                identity != self.identity
                    && latched.item_id == stack.item_id
                    && latched.damage == stack.damage
            }
            _ => false,
        };
        if takes_over {
            self.follow(current, slot);
        }
        takes_over
    }

    /// Whether `current`, which [`Self::matches`] found to be another stack, is the latched one
    /// with another durability, in the slot the latched one was found in: what a server puts
    /// there after a hit. The same item in another slot is another item.
    #[must_use]
    pub fn durability_changed(&self, current: Option<(u64, &ItemStack)>, slot: u8) -> bool {
        match (&self.value, current) {
            (Some(latched), Some((_, stack))) => {
                self.slot == slot
                    && latched.damage != stack.damage
                    && same_but_for_durability(latched, stack)
            }
            _ => false,
        }
    }

    /// Latch `current` at once, without the equip animation. Its model is selected again in the
    /// same tick: a custom item texture may depend on the damage.
    pub fn follow(&mut self, current: Option<(u64, &ItemStack)>, slot: u8) {
        self.latch(current, slot);
        self.mark_model_stale();
    }

    /// Latch `current`, as `updateEquippedItem` does once `equippedProgress < 0.1`.
    pub fn latch(&mut self, current: Option<(u64, &ItemStack)>, slot: u8) {
        self.slot = slot;
        match current {
            Some((identity, stack)) => {
                self.identity = identity;
                if self.value.as_ref() != Some(stack) {
                    self.value = Some(stack.clone());
                }
            }
            None => {
                self.identity = 0;
                self.value = None;
            }
        }
    }

    /// The latched stack's value, `None` for an empty hand.
    #[must_use]
    pub fn value(&self) -> Option<&ItemStack> {
        self.value.as_ref()
    }
}

/// Whether `new` is `old` with, at most, another durability: the same item, count and tags, and
/// another damage value only where that is wear (`ItemStack.isItemStackDamageable`: not on a
/// potion, a block or an unbreakable sword). But for the count, it is how vanilla decides whether
/// to show the held item's name again (`GuiIngame.updateTick`).
#[must_use]
pub fn same_but_for_durability(old: &ItemStack, new: &ItemStack) -> bool {
    old.item_id == new.item_id
        && old.count == new.count
        && old.nbt == new.nbt
        && (old.damage == new.damage || is_stack_damageable(new))
}

/// Whether this tick re-selects the first-person model from the held stack.
///
/// java: `RenderItem.renderItemModelForEntity` looks the model up from `itemToRender` every frame,
/// so a bow follows its pull state (`bow_pulling_N`) and a rod its hook (`fishing_rod_cast`) for
/// as long as it is the latched stack, and a stack changes model at the equip swap. While another
/// stack is still lowering out of the hand (`latch_matches` false), an incoming bow or rod must
/// wait for the swap like anything else: refreshing from the held stack then would draw the
/// incoming item in the outgoing one's place.
#[must_use]
pub fn refreshes_held_model(
    swapped: bool,
    held_bow: bool,
    held_rod: bool,
    latch_matches: bool,
) -> bool {
    swapped || ((held_bow || held_rod) && latch_matches)
}

/// `Minecraft.rightClickMouse`'s tail after `onPlayerRightClick` on a non-air block:
///
/// ```text
/// if (itemstack == null) return;
/// if (itemstack.stackSize == 0) mainInventory[currentItem] = null;
/// else if (itemstack.stackSize != i || playerController.isInCreativeMode())
///     itemRenderer.resetEquippedProgress();
/// ```
///
/// `before` and `after` are the held slot's `(identity, count)` around the call. The Java
/// `itemstack` is the object captured before it; an emptied slot is that object at size 0, and a
/// slot holding a different object leaves the captured one unchanged.
#[must_use]
pub fn block_click_resets_equip(
    before: Option<(u64, i32)>,
    after: Option<(u64, i32)>,
    creative: bool,
) -> bool {
    let Some((object, count_before)) = before else {
        return false;
    };
    let count_after = match after {
        None => 0,
        Some((identity, count)) if identity == object => count,
        Some(_) => count_before,
    };
    count_after != 0 && (count_after != count_before || creative)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_render::pipeline::FirstPersonRenderState;
    use mc_version::GameVersion;

    /// One tick of `HeldEquipTraceRef`: `[prevEquippedProgress, equippedProgress, latched object
    /// is the slot's (1/0)]`.
    type Tick = [f32; 3];

    struct JavaTrace {
        name: &'static str,
        ticks: &'static [Tick],
    }

    // Generated by crates/mc-client/javaref/HeldEquipTraceRef.java; do not edit by hand.
    const JAVA_TRACES: &[JavaTrace] = &[
        JavaTrace {
            name: "bridge_with_echo",
            ticks: &[
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
            ],
        },
        JavaTrace {
            name: "bridge_no_echo",
            ticks: &[
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
            ],
        },
        JavaTrace {
            name: "bridge_last_block",
            ticks: &[
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 0.6, 0.0],
                [0.6, 0.20000002, 0.0],
                [0.20000002, 0.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
            ],
        },
        JavaTrace {
            name: "sword_hits",
            ticks: &[
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.0, 0.6, 0.0],
                [0.6, 0.20000002, 0.0],
                [0.20000002, 0.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 0.6, 0.0],
                [0.6, 0.20000002, 0.0],
                [0.20000002, 0.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
            ],
        },
        JavaTrace {
            name: "snowball_throws",
            ticks: &[
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
            ],
        },
        JavaTrace {
            name: "slot_switch",
            ticks: &[
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
                [1.0, 0.6, 0.0],
                [0.6, 0.20000002, 0.0],
                [0.20000002, 0.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 0.6, 0.0],
                [0.6, 0.20000002, 0.0],
                [0.20000002, 0.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
            ],
        },
    ];

    // The same file's output on the 1.7.10 classes; do not edit by hand.
    const JAVA17_TRACES: &[JavaTrace] = &[
        JavaTrace {
            name: "bridge_with_echo",
            ticks: &[
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
            ],
        },
        JavaTrace {
            name: "bridge_no_echo",
            ticks: &[
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
            ],
        },
        JavaTrace {
            name: "bridge_last_block",
            ticks: &[
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 0.6, 0.0],
                [0.6, 0.20000002, 0.0],
                [0.20000002, 0.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
            ],
        },
        JavaTrace {
            name: "sword_hits",
            ticks: &[
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 0.6, 0.0],
                [0.6, 0.20000002, 0.0],
                [0.20000002, 0.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
            ],
        },
        JavaTrace {
            name: "snowball_throws",
            ticks: &[
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
            ],
        },
        JavaTrace {
            name: "slot_switch",
            ticks: &[
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 0.6, 1.0],
                [0.6, 0.20000002, 1.0],
                [0.20000002, 0.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 0.6, 0.0],
                [0.6, 0.20000002, 0.0],
                [0.20000002, 0.0, 1.0],
                [0.0, 0.4, 1.0],
                [0.4, 0.8, 1.0],
                [0.8, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
            ],
        },
    ];

    /// The same scheduled events `HeldEquipTraceRef` replays.
    #[derive(Clone, Copy)]
    enum Event {
        /// `rightClickMouse`, BLOCK branch: an ItemBlock placement.
        Place,
        /// `sendUseItem`: a thrown snowball.
        Throw,
        /// `attackTargetEntityWithCurrentItem` on a player: one point of sword damage.
        Hit,
        /// A server `SetSlot` for the held slot with this count and damage.
        SetSlot(i32, i16),
        /// A hotbar key.
        Select(usize),
    }

    fn stack(name: &str, count: i32, damage: i16) -> ItemStack {
        let id = mc_data::item_by_name(name).expect("a real 1.8.9 item");
        ItemStack {
            item_id: id.0 as i16,
            count,
            damage,
            nbt: None,
        }
    }

    const HOTBAR: usize = crate::app::driver::HOTBAR_SLOT_OFFSET;

    /// Replay one scenario through the pieces the driver uses, in `Minecraft.runTick`'s order:
    /// server packets, then input, then `updateEquippedItem` (`Client::tick_first_person`), by a
    /// version's rule. `follow`: a new durability is latched as the client does
    /// (`app/held_item_fix.rs`), not as vanilla.
    fn replay(
        version: GameVersion,
        follow: bool,
        slots: &[(usize, ItemStack)],
        events: &[(usize, Event)],
        ticks: usize,
    ) -> Vec<Tick> {
        let mut container = mc_ui::screens::container::player_container(0);
        for (slot, stack) in slots {
            container.set_slot_contents(HOTBAR + slot, Some(stack.clone()));
        }
        let mut selected = 0usize;
        let mut latch = EquipLatch::default();
        let mut state = FirstPersonRenderState::default();
        let held = |container: &mc_ui::screens::container::Container, selected: usize| {
            let index = HOTBAR + selected;
            container
                .slot_stack(index)
                .cloned()
                .map(|stack| (container.slot_stack_identity(index).unwrap_or(0), stack))
        };
        let update = |container: &mc_ui::screens::container::Container,
                      selected: usize,
                      latch: &mut EquipLatch,
                      state: &mut FirstPersonRenderState| {
            let current = held(container, selected);
            let current_ref = current.as_ref().map(|(id, stack)| (*id, stack));
            let slot = selected as u8;
            let v5 = version.is_1_7_10();
            let mut matches = if v5 {
                latch.matches_v5(current_ref, state.equipped_item_slot == i32::from(slot))
            } else {
                latch.matches(current_ref, slot)
            };
            let identity = current.as_ref().map(|(id, _)| *id);
            let mut followed = !matches && v5 && latch.takes_over_v5(current_ref, slot);
            if !matches && !followed && follow && latch.durability_changed(current_ref, slot) {
                latch.follow(current_ref, slot);
                followed = true;
            }
            if followed {
                state.item_to_render = identity;
                matches = true;
            }
            if state.update_equipped_item_matching(matches, identity, selected as i32) {
                latch.latch(current_ref, slot);
            }
        };
        // Settle like the Java trace: the starting stack fully raised and latched.
        for _ in 0..4 {
            update(&container, selected, &mut latch, &mut state);
        }
        let mut out = Vec::new();
        for tick in 0..ticks {
            for (_, event) in events.iter().filter(|(at, _)| *at == tick) {
                if let Event::SetSlot(count, damage) = *event {
                    let item = container
                        .slot_stack(HOTBAR + selected)
                        .map_or(0, |stack| stack.item_id);
                    container.set_slot_contents(
                        HOTBAR + selected,
                        Some(ItemStack {
                            item_id: item,
                            count,
                            damage,
                            nbt: None,
                        }),
                    );
                }
            }
            for (_, event) in events.iter().filter(|(at, _)| *at == tick) {
                let index = HOTBAR + selected;
                match *event {
                    Event::SetSlot(..) => {}
                    Event::Select(slot) => selected = slot,
                    Event::Place => {
                        let before = held(&container, selected).map(|(id, s)| (id, s.count));
                        let mut placed = container.slot_stack(index).cloned().expect("a block");
                        placed.count -= 1;
                        container.set_slot_contents_in_place(
                            index,
                            (placed.count > 0).then_some(placed),
                        );
                        let after = held(&container, selected).map(|(id, s)| (id, s.count));
                        if block_click_resets_equip(before, after, false) {
                            state.reset_equipped_progress();
                        }
                    }
                    Event::Throw => {
                        let mut thrown = container.slot_stack(index).cloned().expect("a stack");
                        thrown.count -= 1;
                        container.set_slot_contents_in_place(
                            index,
                            (thrown.count > 0).then_some(thrown),
                        );
                        state.reset_equipped_progress2();
                    }
                    Event::Hit => {
                        let mut sword = container.slot_stack(index).cloned().expect("a sword");
                        sword.damage += 1;
                        container.set_slot_contents_in_place(index, Some(sword));
                    }
                }
            }
            update(&container, selected, &mut latch, &mut state);
            let current = held(&container, selected).map(|(id, _)| id);
            let latched_is_slots = state.item_to_render == current;
            out.push([
                state.prev_equipped_progress,
                state.equipped_progress,
                f32::from(u8::from(latched_is_slots)),
            ]);
        }
        out
    }

    /// Plays one scenario by both versions' rules, each against its own trace.
    fn assert_matches_java(
        name: &str,
        slots: &[(usize, ItemStack)],
        events: &[(usize, Event)],
        ticks: usize,
    ) {
        for (version, traces) in [
            (GameVersion::V1_8_9, JAVA_TRACES),
            (GameVersion::V1_7_10, JAVA17_TRACES),
        ] {
            let java = traces
                .iter()
                .find(|trace| trace.name == name)
                .expect("a Java trace");
            let what = format!("{} {name}", version.name());
            let ours = replay(version, false, slots, events, ticks);
            assert_eq!(ours.len(), java.ticks.len(), "{what}: tick count");
            for (tick, (ours, java)) in ours.iter().zip(java.ticks).enumerate() {
                assert_eq!(
                    (ours[0].to_bits(), ours[1].to_bits()),
                    (java[0].to_bits(), java[1].to_bits()),
                    "{what} tick {tick}: equip ({}, {}) vs Java ({}, {})",
                    ours[0],
                    ours[1],
                    java[0],
                    java[1]
                );
                assert_eq!(
                    ours[2], java[2],
                    "{what} tick {tick}: is the latched object the slot's object?"
                );
            }
        }
    }

    #[test]
    fn bridging_snaps_the_block_down_like_java() {
        let wool = stack("wool", 64, 0);
        let placements = [2, 6, 10, 14].map(|tick| (tick, Event::Place));
        let echoes = [(5, 63), (9, 62), (13, 61), (17, 60)]
            .map(|(tick, count)| (tick, Event::SetSlot(count, 0)));
        let events: Vec<_> = placements.into_iter().chain(echoes).collect();
        assert_matches_java("bridge_with_echo", &[(0, wool.clone())], &events, 26);
        let events = [2, 6, 10].map(|tick| (tick, Event::Place));
        assert_matches_java("bridge_no_echo", &[(0, wool)], &events, 14);
        let last = [(0, stack("wool", 1, 0))];
        assert_matches_java("bridge_last_block", &last, &[(2, Event::Place)], 10);
    }

    #[test]
    fn sword_hits_reequip_only_after_a_stale_echo_like_java() {
        let events = [
            (2, Event::Hit),
            (4, Event::Hit),
            (5, Event::SetSlot(1, 1)),
            (5, Event::Hit),
            (7, Event::Hit),
            (9, Event::Hit),
            (10, Event::Hit),
            (12, Event::Hit),
            (15, Event::SetSlot(1, 2)),
            (14, Event::Hit),
        ];
        assert_matches_java("sword_hits", &[(0, stack("iron_sword", 1, 0))], &events, 22);
    }

    /// The hits that sink vanilla's sword (1.7.10's once, 1.8.9's twice) leave the client's up.
    /// What isn't durability moves the hand as in vanilla: placed blocks, thrown snowballs, and
    /// other slots, the same sword in one of them included.
    #[test]
    fn the_hand_follows_a_swords_durability_and_nothing_else() {
        for (version, sinks) in [(GameVersion::V1_8_9, 2), (GameVersion::V1_7_10, 1)] {
            follows_a_swords_durability_and_nothing_else(version, sinks);
        }
    }

    fn follows_a_swords_durability_and_nothing_else(version: GameVersion, sinks: usize) {
        let hits = [
            (2, Event::Hit),
            (4, Event::Hit),
            (5, Event::SetSlot(1, 1)),
            (5, Event::Hit),
            (7, Event::Hit),
            (12, Event::Hit),
            (15, Event::SetSlot(1, 2)),
        ];
        let sword = |damage| stack("iron_sword", 1, damage);
        let fixed = replay(version, true, &[(0, sword(0))], &hits, 22);
        assert!(
            fixed.iter().all(|tick| tick[..2] == [1.0, 1.0]),
            "{fixed:?}"
        );
        let vanilla = replay(version, false, &[(0, sword(0))], &hits, 22);
        let sank = vanilla.iter().filter(|tick| tick[1] == 0.0).count();
        assert_eq!(sank, sinks, "{}", version.name());

        let wool = [(0, stack("wool", 64, 0))];
        let bridge = [
            (2, Event::Place),
            (5, Event::SetSlot(63, 0)),
            (6, Event::Place),
            (9, Event::SetSlot(60, 0)),
        ];
        let snowballs = [(0, stack("snowball", 16, 0))];
        let throws = [
            (2, Event::Throw),
            (5, Event::SetSlot(15, 0)),
            (7, Event::Throw),
        ];
        let swords = [(0, sword(0)), (1, sword(5)), (2, stack("bow", 1, 0))];
        let switches = [
            (3, Event::Select(1)),
            (12, Event::Select(2)),
            (20, Event::Select(0)),
        ];
        for (slots, events) in [
            (&wool[..], &bridge[..]),
            (&snowballs[..], &throws[..]),
            (&swords[..], &switches[..]),
        ] {
            assert_eq!(
                replay(version, true, slots, events, 30),
                replay(version, false, slots, events, 30),
                "{}",
                version.name()
            );
        }
    }

    /// Wear is the only difference that counts: another item, count or tag is another stack, and
    /// so is another damage value on a stack that doesn't wear.
    #[test]
    fn only_wear_is_the_same_stack_with_another_durability() {
        let tagged = |damage, snbt: &str| ItemStack {
            nbt: Some(mc_nbt::parse_snbt_compound(snbt).expect("a compound")),
            ..stack("diamond_sword", 1, damage)
        };
        let sharp = "{ench:[{id:16s,lvl:5s}]}";
        let sword = |damage| stack("diamond_sword", 1, damage);
        for (old, new) in [
            (sword(3), sword(3)),
            (sword(3), sword(4)),
            (sword(4), sword(3)),
            (tagged(3, sharp), tagged(9, sharp)),
            (stack("bow", 1, 0), stack("bow", 1, 1)),
            (tagged(3, "{Unbreakable:1b}"), tagged(3, "{Unbreakable:1b}")),
        ] {
            assert!(same_but_for_durability(&old, &new), "{old:?} -> {new:?}");
        }
        for (old, new) in [
            (sword(3), stack("iron_sword", 1, 3)),
            (sword(3), stack("diamond_sword", 2, 3)),
            (sword(3), tagged(3, sharp)),
            (tagged(3, sharp), sword(4)),
            (
                tagged(3, sharp),
                tagged(4, "{ench:[{id:16s,lvl:5s}],display:{Name:\"Blade\"}}"),
            ),
            (tagged(3, "{Unbreakable:1b}"), tagged(4, "{Unbreakable:1b}")),
            // Metadata, not wear: another potion, another wool.
            (stack("potion", 1, 16_421), stack("potion", 1, 16_453)),
            (stack("wool", 1, 1), stack("wool", 1, 2)),
        ] {
            assert!(!same_but_for_durability(&old, &new), "{old:?} -> {new:?}");
        }
    }

    #[test]
    fn snowball_throws_rise_at_once_like_java() {
        let events = [
            (2, Event::Throw),
            (5, Event::SetSlot(15, 0)),
            (7, Event::Throw),
            (10, Event::SetSlot(14, 0)),
            (12, Event::Throw),
        ];
        assert_matches_java(
            "snowball_throws",
            &[(0, stack("snowball", 16, 0))],
            &events,
            18,
        );
    }

    /// (1.7.10's does, a tick late.)
    #[test]
    fn switching_between_equal_stacks_does_not_animate_like_java() {
        let slots = [
            (0, stack("iron_sword", 1, 0)),
            (1, stack("iron_sword", 1, 0)),
            (2, stack("bow", 1, 0)),
        ];
        let events = [
            (3, Event::Select(1)),
            (8, Event::Select(2)),
            (16, Event::Select(0)),
        ];
        assert_matches_java("slot_switch", &slots, &events, 24);
    }

    /// Switching from a sword to a bow: the sword lowers out of the hand before the bow (and its
    /// pull model) comes up. Before, the bow's per-tick pull refresh replaced the sword at once.
    #[test]
    fn an_incoming_bow_waits_for_the_swap() {
        // Sword still latched and lowering, bow selected.
        assert!(!refreshes_held_model(false, true, false, false));
        // The swap edge installs the bow.
        assert!(refreshes_held_model(true, true, false, false));
        // From then on its pull state is refreshed every tick, as is a held rod's hook.
        assert!(refreshes_held_model(false, true, false, true));
        assert!(refreshes_held_model(false, false, true, true));
        assert!(!refreshes_held_model(false, false, true, false));
        // Ordinary items change model only at the swap.
        assert!(!refreshes_held_model(false, false, false, true));
    }

    /// Item 6 ("swapping an item into the held slot doesn't show it"),
    /// through the container click machine, [`EquipLatch`] and the renderer state, in the
    /// driver's order. A different stack clicked into the held slot (a mode-0 swap, a mode-2
    /// number key) lowers the old item and swaps the model in, as a hotbar switch does; a
    /// shift-click that merges more of the same block into the held stack does not animate
    /// (Java: `stackSize +=` on the very object `itemToRender` holds).
    #[test]
    fn a_stack_swapped_into_the_held_slot_reequips_and_a_merge_does_not() {
        use mc_ui::screens::container::Container;
        let held = |container: &Container| {
            container
                .slot_stack(HOTBAR)
                .cloned()
                .map(|stack| (container.slot_stack_identity(HOTBAR).unwrap_or(0), stack))
        };
        // One `updateEquippedItem`; returns whether the model swapped this tick.
        let update =
            |container: &Container, latch: &mut EquipLatch, state: &mut FirstPersonRenderState| {
                let current = held(container);
                let current_ref = current.as_ref().map(|(id, stack)| (*id, stack));
                let matches = latch.matches(current_ref, 0);
                let identity = current.as_ref().map(|(id, _)| *id);
                let swapped = state.update_equipped_item_matching(matches, identity, 0);
                if swapped {
                    latch.latch(current_ref, 0);
                }
                swapped
            };
        // Ticks until the model swaps (`None`: it never does), and the lowest progress seen.
        let run =
            |container: &Container, latch: &mut EquipLatch, state: &mut FirstPersonRenderState| {
                let mut lowest = state.equipped_progress;
                for tick in 0..8 {
                    let swapped = update(container, latch, state);
                    lowest = lowest.min(state.equipped_progress);
                    if swapped {
                        return (Some(tick), lowest);
                    }
                }
                (None, lowest)
            };

        let mut container = mc_ui::screens::container::player_container(0);
        container.set_slot_contents(HOTBAR, Some(stack("iron_sword", 1, 0)));
        container.set_slot_contents(9, Some(stack("bow", 1, 0)));
        container.set_slot_contents(10, Some(stack("wool", 32, 0)));
        container.set_slot_contents(11, Some(stack("wool", 8, 0)));
        let mut latch = EquipLatch::default();
        let mut state = FirstPersonRenderState::default();
        for _ in 0..4 {
            update(&container, &mut latch, &mut state);
        }
        assert_eq!(latch.value(), Some(&stack("iron_sword", 1, 0)));

        // Mode 0: pick the bow up, click it onto the sword (they swap), put the sword down.
        container.slot_click(9, 0, 0, false);
        container.slot_click(HOTBAR as i32, 0, 0, false);
        container.slot_click(12, 0, 0, false);
        let (swapped, lowest) = run(&container, &mut latch, &mut state);
        assert!(swapped.is_some(), "the bow is drawn in the hand");
        assert!(lowest < 0.1, "the sword lowered out first: {lowest}");
        assert_eq!(latch.value(), Some(&stack("bow", 1, 0)));
        assert_eq!(
            run(&container, &mut latch, &mut state).0,
            None,
            "then it settles"
        );

        // Mode 2: hover the sword in slot 12 and press hotbar key 1.
        container.slot_click(12, 0, 2, false);
        let (swapped, _) = run(&container, &mut latch, &mut state);
        assert!(swapped.is_some(), "the number-key swap draws the sword");
        assert_eq!(latch.value(), Some(&stack("iron_sword", 1, 0)));
        for _ in 0..4 {
            update(&container, &mut latch, &mut state);
        }

        // Mode 0 again, with blocks: swap 32 wool into the hand, then shift-click 8 more.
        container.slot_click(10, 0, 0, false);
        container.slot_click(HOTBAR as i32, 0, 0, false);
        container.slot_click(10, 0, 0, false);
        assert!(run(&container, &mut latch, &mut state).0.is_some());
        for _ in 0..4 {
            update(&container, &mut latch, &mut state);
        }
        assert_eq!(state.equipped_progress, 1.0);
        container.slot_click(11, 0, 1, false);
        assert_eq!(container.slot_stack(HOTBAR), Some(&stack("wool", 40, 0)));
        let (swapped, lowest) = run(&container, &mut latch, &mut state);
        assert_eq!(
            swapped, None,
            "a merge into the held stack is the same object"
        );
        assert_eq!(lowest, 1.0, "and does not dip");
        assert_eq!(
            latch.value(),
            Some(&stack("wool", 40, 0)),
            "the latch follows it"
        );
    }

    #[test]
    fn block_click_reset_follows_right_click_mouse() {
        // A placement: the same object, one fewer.
        assert!(block_click_resets_equip(
            Some((7, 64)),
            Some((7, 63)),
            false
        ));
        // Nothing placed: no reset in survival, always in creative.
        assert!(!block_click_resets_equip(
            Some((7, 64)),
            Some((7, 64)),
            false
        ));
        assert!(block_click_resets_equip(Some((7, 64)), Some((7, 64)), true));
        // The last block: the slot is nulled instead, no reset.
        assert!(!block_click_resets_equip(Some((7, 1)), None, true));
        // An empty hand returns early.
        assert!(!block_click_resets_equip(None, Some((9, 1)), true));
        // A different object in the slot leaves the captured stack's size unchanged.
        assert!(!block_click_resets_equip(
            Some((7, 64)),
            Some((8, 12)),
            false
        ));
    }
}
