//! Bed Wars Resources: how many iron ingots, gold ingots, diamonds and emeralds you carry, each
//! summed over your inventory and hotbar, with its item icon.
//!
//! The stack on the cursor while an inventory or a shop is open counts too: it is still yours,
//! and it goes back into your inventory when the screen closes. Armor slots and the crafting grid
//! never hold these items in Bed Wars, and an open chest's own slots are not your inventory.

use crate::category::Category;
use crate::descriptor::{
    HudElementDescriptor, ModDescriptor, OptionDescriptor, OptionKind, OptionValue,
};
use crate::hud::{HudAnchor, HudPlacement};
use crate::presets;

/// The mod's id in the catalog and the settings file.
pub const ID: &str = "bedwars_resources";
/// Option: when to show the counter.
pub const SHOW: &str = "show";
/// [`SHOW`]: only during a Bed Wars game the server reports.
pub const SHOW_IN_BEDWARS: usize = 0;
/// [`SHOW`]: wherever you play.
pub const SHOW_ALWAYS: usize = 1;
/// Option: leave out resources you have none of.
pub const HIDE_EMPTY: &str = "hide_empty";
/// Option: a column or a row.
pub const LAYOUT: &str = "layout";
/// Option: each number in its resource's color.
pub const RESOURCE_COLORS: &str = "resource_colors";

static OPTIONS: [OptionDescriptor; 8] = [
    OptionDescriptor {
        id: SHOW,
        label: "Show",
        kind: OptionKind::Choice {
            choices: &["In Bed Wars", "Always"],
        },
        default: OptionValue::Choice(SHOW_IN_BEDWARS),
        description: "Only during a Hypixel Bed Wars game, or wherever you play.",
    },
    OptionDescriptor {
        id: HIDE_EMPTY,
        label: "Hide empty",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "Leaves out the resources you have none of.",
    },
    OptionDescriptor {
        id: LAYOUT,
        label: "Layout",
        kind: OptionKind::Choice {
            choices: &["Vertical", "Horizontal"],
        },
        default: OptionValue::Choice(0),
        description: "",
    },
    OptionDescriptor {
        id: RESOURCE_COLORS,
        label: "Resource colors",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "Each number in its resource's color: iron white, gold yellow, diamonds \
                      aqua, emeralds green.",
    },
    presets::TEXT_COLOR,
    presets::TEXT_SHADOW,
    presets::BACKGROUND,
    presets::BACKGROUND_COLOR,
];

/// Left of the hotbar (its left edge is the screen centre - 91).
static ELEMENTS: [HudElementDescriptor; 1] = [HudElementDescriptor {
    id: ID,
    name: "Bed Wars Resources",
    default_placement: HudPlacement::new(HudAnchor::BottomCenter, -116.0, -2.0),
}];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: ID,
    name: "Bed Wars Resources",
    category: Category::Hud,
    description: "Shows how many iron ingots, gold ingots, diamonds and emeralds you carry, \
                  added up over your inventory and hotbar.",
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &ELEMENTS,
};

/// The counted item ids, in display order: iron ingot, gold ingot, diamond, emerald. (The
/// client's tests check them against the item registry.)
pub const RESOURCE_ITEMS: [i16; 4] = [265, 266, 264, 388];
