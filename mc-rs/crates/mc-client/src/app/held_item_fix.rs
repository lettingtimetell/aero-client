//! How the hand and the player's own F5 body are drawn while the held item's durability changes.
//!
//! A hit costs the sword durability, and the server answers it with the sword's new stack, often
//! while the swing is still going. Vanilla takes that stack for another item in two places, and
//! the client draws neither:
//!
//! * `ItemRenderer.updateEquippedItem` compares the damage value, so vanilla's hand sinks and
//!   rises again. Here a stack that differs from the drawn one only in durability takes its place
//!   at once ([`Client::held_item_fix_follows`]).
//! * `EntityPlayer.onUpdate` compares the stack object, so the block ends, and the held use
//!   button starts it again one to three ticks later, once `rightClickDelayTimer` has run out.
//!   Here the block stays drawn until then ([`Client::held_item_fix_tick`],
//!   [`Client::drawn_item_use`]).
//!
//! Every other change of the held stack (another item, an enchantment, a name, a count) is drawn
//! as vanilla draws it.
//!
//! Drawing only: the controller loses the use and starts it again exactly when vanilla does, so
//! the walking speed, the clicks and every packet are vanilla's. `app/held_item_fix_tests.rs`
//! plays fights with the hand drawn like this and, against the real client's traces, as vanilla
//! draws it.

use mc_protocol::ItemStack;

use super::Client;
use crate::app::first_person_equip::same_but_for_durability;
use crate::app::interact::{ItemUseAction, ItemUseRenderState};

/// The most ticks a block that ended is still drawn: `rightClickDelayTimer`'s four, after which
/// the held button has started it again, and one more.
const LONGEST_GAP: u64 = 5;

/// A block that ended because its sword's stack was replaced.
#[derive(Debug, Clone)]
struct EndedBlock {
    /// The use as it was drawn last.
    drawn: ItemUseRenderState,
    sword: ItemStack,
    slot: u8,
    /// The client tick that stops drawing it.
    until: u64,
}

/// What the ticks remember for the drawing (a replay checkpoint copies it with them).
#[derive(Debug, Clone, Default)]
pub(crate) struct HeldItemFixState {
    /// This tick's input found the use button down. The tick takes it, so one without input (a
    /// screen is open) counts as let go.
    use_button: bool,
    /// The block still drawn while the use button is about to start it again.
    block: Option<EndedBlock>,
    /// Draw the hand as vanilla does. Only the tests have it, to compare the hand with the real
    /// client's traces.
    #[cfg(test)]
    pub(crate) vanilla: bool,
}

impl HeldItemFixState {
    /// `handle_game_input`: whether the use button is down in this tick.
    pub(crate) fn note_use_button(&mut self, down: bool) {
        self.use_button = down;
    }
}

impl Client {
    /// `tick_first_person`, once vanilla's test found another stack than the drawn one: whether
    /// only its durability is another. The latch then holds it from this tick on, and the hand
    /// doesn't move.
    pub(crate) fn held_item_fix_follows(
        &mut self,
        held: Option<(u64, &ItemStack)>,
        slot: u8,
    ) -> bool {
        #[cfg(test)]
        if self.held_item_fix.vanilla {
            return false;
        }
        let follows = self.first_person_latch.durability_changed(held, slot);
        if follows {
            self.first_person_latch.follow(held, slot);
        }
        follows
    }

    /// `Client::tick`, right before the controller's own use tick and with its arguments: decides
    /// whether the block that tick ends, or one that ended before, stays drawn.
    ///
    /// It does while the use button is down and the same slot holds the same sword, whatever its
    /// durability, for at most [`LONGEST_GAP`] ticks.
    pub(crate) fn held_item_fix_tick(
        &mut self,
        held: Option<&ItemStack>,
        slot: u8,
        identity: Option<u64>,
    ) {
        let use_button = std::mem::take(&mut self.held_item_fix.use_button);
        let ended_before = self.held_item_fix.block.take();
        let block = if self
            .controller
            .item_in_use_matches_owner(held, slot, identity)
        {
            // The use goes on, or has started again.
            None
        } else if let Some((sword, used_slot)) = self.controller.item_in_use_owner() {
            // The controller ends this one now.
            self.controller
                .item_in_use_render_state()
                .filter(|use_state| use_state.action == ItemUseAction::Block)
                .map(|drawn| EndedBlock {
                    drawn,
                    sword: sword.clone(),
                    slot: used_slot,
                    until: self.tick + LONGEST_GAP,
                })
        } else {
            ended_before
        };
        #[cfg(test)]
        let block = block.filter(|_| !self.held_item_fix.vanilla);
        self.held_item_fix.block = block.filter(|block| {
            use_button
                && block.slot == slot
                && self.tick < block.until
                && held.is_some_and(|held| same_but_for_durability(&block.sword, held))
        });
    }

    /// The item use the hand and the player's own F5 body are drawn with: the controller's, or
    /// the block [`Self::held_item_fix_tick`] keeps between two of them.
    pub(crate) fn drawn_item_use(&self) -> Option<ItemUseRenderState> {
        let ended = self.held_item_fix.block.as_ref();
        self.controller
            .item_in_use_render_state()
            .or_else(|| ended.map(|block| block.drawn))
    }
}
