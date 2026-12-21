//! Pot Counter: how many healing potions you carry, summed over your inventory and hotbar, with
//! the splash potion of Healing's icon.
//!
//! A potion heals when Instant Health is among its effects as its tooltip lists them: the
//! effects its damage value names (Healing at any level, whatever the other bits say), or the
//! custom effects a server wrote on it, which replace those. It is a splash potion when its
//! damage value has the splash bit ([`is_splash`]). 1.7.10 decodes Healing from the same bits as
//! 1.8.9, so both versions count alike.
//!
//! The stack on the cursor while an inventory or a chest is open counts too: it is still in your
//! hands. Armor and crafting slots and an open chest's own slots are not your inventory.

use crate::category::Category;
use crate::descriptor::{
    HudElementDescriptor, ModDescriptor, OptionDescriptor, OptionKind, OptionValue,
};
use crate::hud::{HudAnchor, HudPlacement};
use crate::presets;

/// The mod's id in the catalog and the settings file.
pub const ID: &str = "pot_counter";
/// Option: which healing potions count.
pub const COUNT: &str = "count";
/// [`COUNT`]: splash potions only.
pub const COUNT_SPLASH: usize = 0;
/// [`COUNT`]: splash potions and the ones you drink.
pub const COUNT_ALL: usize = 1;
/// Option: draw nothing while you carry none.
pub const HIDE_EMPTY: &str = "hide_empty";

static OPTIONS: [OptionDescriptor; 6] = [
    OptionDescriptor {
        id: COUNT,
        label: "Count",
        kind: OptionKind::Choice {
            choices: &["Splash only", "Splash and drinkable"],
        },
        default: OptionValue::Choice(COUNT_SPLASH),
        description: "Splash potions of Healing only, or the ones you drink too.",
    },
    OptionDescriptor {
        id: HIDE_EMPTY,
        label: "Hide at zero",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(false),
        description: "Hides the counter while you carry no healing potions.",
    },
    presets::TEXT_COLOR,
    presets::TEXT_SHADOW,
    presets::BACKGROUND,
    presets::BACKGROUND_COLOR,
];

/// The bottom-left corner: below the chat's newest line and left of the hotbar, clear of the
/// counters beside it. The chat's input line covers it only while you type.
static ELEMENTS: [HudElementDescriptor; 1] = [HudElementDescriptor {
    id: ID,
    name: "Pot Counter",
    default_placement: HudPlacement::new(HudAnchor::BottomLeft, 2.0, -2.0),
}];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: ID,
    name: "Pot Counter",
    category: Category::Hud,
    description: "Shows how many healing potions you carry, added up over your inventory and \
                  hotbar.",
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &ELEMENTS,
};

/// The potion item's id, the same in 1.8.9 and 1.7.10. (The client's tests check it against the
/// item registry.)
pub const POTION_ITEM: i16 = 373;
/// Instant Health's potion effect id.
pub const INSTANT_HEALTH: u8 = 6;
/// The splash bit of a potion's damage value.
pub const SPLASH_BIT: i16 = 0x4000;
/// The icon's damage value: Splash Potion of Healing II, the potion fighting kits carry.
pub const ICON_DAMAGE: i16 = 16_421;

/// Whether a potion with this damage value is a splash potion: vanilla's `ItemPotion.isSplash`,
/// the same in 1.8.9 and 1.7.10.
#[must_use]
pub const fn is_splash(damage: i16) -> bool {
    damage & SPLASH_BIT != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splash_is_bit_fourteen_of_the_damage_value() {
        assert!(is_splash(ICON_DAMAGE));
        assert!(is_splash(16_389), "Healing I");
        assert!(is_splash(16_384), "a splash water bottle");
        assert!(!is_splash(8_229), "drinkable Healing II");
        assert!(!is_splash(0), "a water bottle");
        // The sign bit and the drinkable bit beside it change nothing.
        assert!(is_splash(ICON_DAMAGE | 0x2000));
        assert!(is_splash(i16::MIN | ICON_DAMAGE));
        assert!(!is_splash(i16::MIN | 8_229));
    }

    #[test]
    fn the_options_and_their_defaults() {
        let option = |id: &str| {
            DESCRIPTOR
                .option(id)
                .unwrap_or_else(|| panic!("{id} is an option"))
        };
        assert_eq!(
            option(COUNT).kind,
            OptionKind::Choice {
                choices: &["Splash only", "Splash and drinkable"]
            }
        );
        assert_eq!(option(COUNT).default, OptionValue::Choice(COUNT_SPLASH));
        assert_eq!(option(HIDE_EMPTY).default, OptionValue::Bool(false));
        for preset in [
            presets::TEXT_COLOR_ID,
            presets::TEXT_SHADOW_ID,
            presets::BACKGROUND_ID,
            presets::BACKGROUND_COLOR_ID,
        ] {
            assert!(DESCRIPTOR.option(preset).is_some(), "{preset}");
        }
        assert!(
            DESCRIPTOR.option(presets::BRACKETS_ID).is_none(),
            "an icon and a number, no brackets"
        );
        assert!(!DESCRIPTOR.default_enabled);
        assert_eq!(DESCRIPTOR.hud_elements.len(), 1);
        assert_eq!(DESCRIPTOR.hud_elements[0].id, ID);
    }
}
