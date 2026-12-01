//! The villager's trade window: the offers, the selected one and the trade the inputs make, as
//! `InventoryMerchant` and `SlotMerchantResult` compute them on the client. A child of `model`,
//! for [`Container`]'s private state.
//!
//! The window holds the one offer list the screen draws too: vanilla's `GuiMerchant` and
//! `InventoryMerchant` both read the merchant's `MerchantRecipeList` (`IMerchant.getRecipes`),
//! so a trade that uses an offer up shows on the screen at once.
//!
//! Both versions run the same algorithm (java18 `MerchantRecipeList.canRecipeBeUsed:25-46`,
//! `InventoryMerchant.resetRecipeAndSlots:198-249` and
//! `SlotMerchantResult.onPickupFromSlot:70-99`; java17 `:21-42`, `:149-200` and `:51-79`). They
//! differ in two places:
//!
//! - What an offered stack needs to pay for a wanted one: 1.7.10 compares the item and the count
//!   ([`super::v5::merchant_stack_matches_v5`]); 1.8.9 also wants the damage and every tag the
//!   offer names (`MerchantRecipeList.func_181078_a:48-51`, [`super::merchant_stack_matches`]).
//! - A trade uses its offer up on the client in 1.8.9 (`NpcMerchant.useRecipe:49-52` calls
//!   `incrementToolUses`), never in 1.7.10 (java17 `NpcMerchant.useRecipe` is empty,
//!   `entity/NpcMerchant.java:39`), where only the server's next list says so.

use mc_version::GameVersion;

use super::v5::merchant_stack_matches_v5;
use super::{all_registered, merchant_stack_matches, Container, ContainerKind, MerchantRecipe};
use crate::screens::container::stack_ext::ItemStack;

/// A merchant window's trade state: the client's `MerchantRecipeList`, the selected offer
/// (`InventoryMerchant.currentRecipeIndex`) and the offer the output came from
/// (`InventoryMerchant.currentRecipe`).
#[derive(Debug, Clone, PartialEq, Default)]
pub(super) struct Merchant {
    /// The offers `MC|TrList` delivered; `None` before any (`getRecipes` is null then).
    offers: Option<Vec<MerchantRecipe>>,
    /// The selected offer's index.
    selected: usize,
    /// The offer whose result the output slot shows.
    current: Option<CurrentOffer>,
}

/// `InventoryMerchant.currentRecipe`: an object of the list the last reset searched. A new
/// list leaves it in place, no longer part of the list the window holds.
#[derive(Debug, Clone, PartialEq)]
enum CurrentOffer {
    /// The offer at this index of the window's list.
    Listed(usize),
    /// An offer of a list the window no longer holds.
    Detached(Box<MerchantRecipe>),
}

impl Merchant {
    fn offers(&self) -> &[MerchantRecipe] {
        self.offers.as_deref().unwrap_or_default()
    }

    /// `MerchantRecipeList.canRecipeBeUsed`: with an offer past the first selected, that offer
    /// alone; with the first selected (or an index past the list), the first offer of the whole
    /// list that `first` and `second` pay for, used up or not.
    fn can_recipe_be_used(
        &self,
        version: GameVersion,
        first: &ItemStack,
        second: Option<&ItemStack>,
    ) -> Option<usize> {
        let offers = self.offers();
        let pays = |offer: &MerchantRecipe| {
            stack_pays(version, first, &offer.buy_a)
                && match (&offer.buy_b, second) {
                    (None, None) => true,
                    (Some(wanted), Some(second)) => stack_pays(version, second, wanted),
                    _ => false,
                }
        };
        if self.selected > 0 && self.selected < offers.len() {
            return pays(&offers[self.selected]).then_some(self.selected);
        }
        offers.iter().position(pays)
    }

    fn current_offer(&self) -> Option<&MerchantRecipe> {
        match self.current.as_ref()? {
            CurrentOffer::Listed(index) => self.offers().get(*index),
            CurrentOffer::Detached(offer) => Some(offer.as_ref()),
        }
    }
}

/// Whether `input` pays for the offer's `wanted` stack in `version`.
fn stack_pays(version: GameVersion, input: &ItemStack, wanted: &ItemStack) -> bool {
    match version {
        GameVersion::V1_8_9 => merchant_stack_matches(input, wanted),
        GameVersion::V1_7_10 => merchant_stack_matches_v5(input, wanted),
    }
}

/// `MerchantRecipe.isRecipeDisabled`: used up (the decoded `MC|TrList` marks a disabled offer).
fn offer_disabled(offer: &MerchantRecipe) -> bool {
    offer.disabled || offer.uses >= offer.max_uses
}

impl Container {
    /// A merchant window's offers, empty before the server sends any. The screen draws these:
    /// they are the list the window trades with, local uses included.
    #[must_use]
    pub fn merchant_offers(&self) -> &[MerchantRecipe] {
        self.merchant.offers()
    }

    /// Install a whole offer list with `selected` as the selected offer, then run the reset a
    /// page change runs. With the first offer selected, a trade any offer of the list makes
    /// shows (`canRecipeBeUsed`).
    ///
    /// Test setup: it starts the window over. The session takes `MC|TrList` through
    /// [`Self::receive_merchant_offers`], which keeps the output and the offer it came from as
    /// vanilla does; this replaces both.
    pub fn set_merchant_offers(&mut self, offers: &[MerchantRecipe], selected: usize) {
        if self.kind != ContainerKind::Merchant {
            return;
        }
        self.merchant = Merchant {
            offers: Some(offers.to_vec()),
            selected,
            current: None,
        };
        self.recompute_merchant_result();
    }

    /// A window given one offer holds a list of that one (none: an empty list). Test setup, as
    /// [`Self::set_merchant_offers`].
    pub fn set_merchant_recipe(&mut self, recipe: Option<MerchantRecipe>) {
        self.set_merchant_offers(recipe.as_slice(), 0);
    }

    /// A new offer list, taken as vanilla takes `MC|TrList`: it only replaces the list
    /// (`NetHandlerPlayClient.handleCustomPayload` -> `NpcMerchant.setRecipes`, java18
    /// `:1826-1850` and `NpcMerchant.java:44-47`, java17 `:1407-1421` and `:34-37`), so the
    /// output and the offer it came from stay until the next reset. `selected` is the page the
    /// screen shows.
    pub fn receive_merchant_offers(&mut self, offers: Vec<MerchantRecipe>, selected: usize) {
        if self.kind != ContainerKind::Merchant {
            return;
        }
        if let Some(CurrentOffer::Listed(index)) = self.merchant.current {
            self.merchant.current = self
                .merchant
                .offers()
                .get(index)
                .map(|offer| CurrentOffer::Detached(Box::new(offer.clone())));
        }
        self.merchant.offers = Some(offers);
        self.merchant.selected = selected;
    }

    /// `InventoryMerchant.setCurrentRecipeIndex` (java18 `:256-260`): another page, then the
    /// reset.
    pub fn select_merchant_offer(&mut self, index: usize) {
        if self.kind != ContainerKind::Merchant {
            return;
        }
        self.merchant.selected = index;
        self.recompute_merchant_result();
    }

    /// `InventoryMerchant.resetRecipeAndSlots`: the inputs in slot order (the second alone when
    /// the first slot is empty), then swapped; an offer found but used up counts as none.
    /// Before any offer list the output stays.
    pub(super) fn recompute_merchant_result(&mut self) {
        if self.kind != ContainerKind::Merchant {
            return;
        }
        // A stack the item table does not know is shown, never simulated.
        if !all_registered(self.version, &self.items[..2]) {
            return;
        }
        let (first, second) = match (self.items[0].clone(), self.items[1].clone()) {
            (None, second) => (second, None),
            inputs => inputs,
        };
        self.merchant.current = None;
        let Some(first) = first else {
            self.items[2] = None;
            return;
        };
        let Some(offers) = self.merchant.offers.as_deref() else {
            return;
        };
        let version = self.version;
        let usable = |a: &ItemStack, b: Option<&ItemStack>| {
            self.merchant
                .can_recipe_be_used(version, a, b)
                .filter(|&index| !offer_disabled(&offers[index]))
        };
        let found = usable(&first, second.as_ref()).or_else(|| {
            second
                .as_ref()
                .and_then(|second| usable(second, Some(&first)))
        });
        self.items[2] = found.map(|index| offers[index].sell.clone());
        self.merchant.current = found.map(CurrentOffer::Listed);
    }

    /// A merchant window's three slots before a click, for
    /// [`Self::recompute_merchant_after_click`]; `None` for any other window.
    pub(super) fn merchant_slots_snapshot(&self) -> Option<[Option<ItemStack>; 3]> {
        (self.kind == ContainerKind::Merchant).then(|| {
            [
                self.items[0].clone(),
                self.items[1].clone(),
                self.items[2].clone(),
            ]
        })
    }

    /// The reset a click runs. Vanilla resets the trade whenever one of the window's slots
    /// changes (`Slot.putStack` and `onSlotChanged` reach `InventoryMerchant.markDirty`, and its
    /// `decrStackSize` resets for an input), and a left or right click on one of them always ends
    /// with `onSlotChanged`, changed or not (`Container.slotClick`, java18 `:386`, java17
    /// `:374`). A click anywhere else leaves the output, and the offer it came from, as they are.
    pub(super) fn recompute_merchant_after_click(
        &mut self,
        before: Option<[Option<ItemStack>; 3]>,
        clicked_a_merchant_slot: bool,
    ) {
        let Some(before) = before else {
            return;
        };
        if clicked_a_merchant_slot || self.items[..3] != before {
            self.recompute_merchant_result();
        }
    }

    /// `SlotMerchantResult.onPickupFromSlot`: the offer the output came from
    /// (`getCurrentRecipe`) is paid in either orientation (`doTrade`), the trade is counted
    /// (`IMerchant.useRecipe`, see the module doc) and the emptied inputs run the reset.
    pub(super) fn pickup_merchant_result(&mut self) {
        if self.kind != ContainerKind::Merchant {
            return;
        }
        let Some(offer) = self.merchant.current_offer().cloned() else {
            return;
        };
        if !(self.merchant_do_trade(&offer, 0, 1) || self.merchant_do_trade(&offer, 1, 0)) {
            return;
        }
        // `incrementToolUses` on the offer object: the window's list sees it only while the
        // offer is still one of its own.
        if self.version == GameVersion::V1_8_9 {
            if let Some(CurrentOffer::Listed(index)) = self.merchant.current {
                if let Some(used) = self.merchant.offers.as_mut().and_then(|o| o.get_mut(index)) {
                    used.uses = used.uses.saturating_add(1);
                }
            }
        }
        // java: an input whose `stackSize <= 0` is written back as `null`.
        for input in 0..2 {
            if self.items[input]
                .as_ref()
                .is_some_and(|stack| stack.count <= 0)
            {
                self.items[input] = None;
            }
        }
        self.recompute_merchant_result();
    }
}

#[cfg(test)]
mod tests {
    use mc_protocol::play::s2c;

    use super::*;
    use crate::screens::container::container_for_open_window;

    /// A villager window of `version`.
    fn villager(version: GameVersion) -> Container {
        let packet = s2c::OpenWindow {
            window_id: 4,
            inventory_type: "minecraft:villager".to_owned(),
            window_title: r#"{"text":"Villager"}"#.to_owned(),
            slot_count: 3,
            entity_id: None,
        };
        container_for_open_window(&packet)
            .expect("a villager window")
            .with_game_version(version)
    }

    fn item(item_id: i16, count: i32) -> ItemStack {
        ItemStack {
            item_id,
            count,
            damage: 0,
            nbt: None,
        }
    }

    fn offer(buy_a: ItemStack, sell: ItemStack, max_uses: i32) -> MerchantRecipe {
        MerchantRecipe {
            buy_a,
            buy_b: None,
            sell,
            uses: 0,
            max_uses,
            disabled: false,
        }
    }

    /// java18 `SlotMerchantResult.onPickupFromSlot:82` counts the trade on the offer the
    /// output came from, which on the first page can be a later one; 1.7.10 counts nothing.
    #[test]
    fn a_trade_counts_on_the_offer_it_came_from_in_1_8_9_only() {
        let offers = [
            offer(item(35, 16), item(388, 1), 7),
            offer(item(263, 18), item(264, 1), 7),
        ];
        for (version, uses) in [
            (GameVersion::V1_8_9, [0, 1]),
            (GameVersion::V1_7_10, [0, 0]),
        ] {
            let mut window = villager(version);
            window.set_merchant_offers(&offers, 0);
            window.set_slot_contents(0, Some(item(263, 18)));
            assert_eq!(window.slot_stack(2), Some(&item(264, 1)), "{version}");
            assert_eq!(window.slot_click(2, 0, 0, false), Some(item(264, 1)));
            let counted: Vec<i32> = window.merchant_offers().iter().map(|o| o.uses).collect();
            assert_eq!(counted, uses, "{version}");
        }
    }

    /// A new list detaches the offer the output came from: its click still pays that offer,
    /// and a 1.8.9 use counts on nothing the window holds.
    #[test]
    fn a_new_list_keeps_the_output_and_pays_the_old_offer() {
        let old = [offer(item(263, 18), item(264, 1), 7)];
        let new = vec![offer(item(263, 20), item(264, 1), 7)];
        let mut window = villager(GameVersion::V1_8_9);
        window.set_merchant_offers(&old, 0);
        window.set_slot_contents(0, Some(item(263, 18)));
        window.receive_merchant_offers(new.clone(), 0);
        assert_eq!(window.slot_stack(2), Some(&item(264, 1)), "kept");
        assert_eq!(window.slot_click(2, 0, 0, false), Some(item(264, 1)));
        assert_eq!(window.slot_stack(0), None, "the old 18 paid");
        assert_eq!(window.merchant_offers(), new.as_slice(), "no use counted");
    }
}
