//! Item Renderer: how items are drawn.
//!
//! Keep the `id` stable (it is the settings-file key); the
//! `category` line must name the mod's home in `crate::menu_layout`, which decides where the
//! menu lists it (a test keeps the two in step).
//!
//! Every option is visual only. The render half is `mc_render::pipeline::sealed_item` ("Sealed
//! edges"), `mc_assets::cit` with `mc_assets::model::item_model_for_stack` ("Custom item
//! textures") and `mc_render::entity::item` ("Glint on tile entity items"); the client glue is
//! `mc-client/src/app/mods/nw_rfx.rs`, `mc-client/src/app/mods/cit.rs` and, for "Shiny potions",
//! `mc-client/src/app/mods/m4_visual.rs`.

use serde_json::{Map, Value};

use crate::category::Category;
use crate::descriptor::{ModDescriptor, OptionDescriptor, OptionKind, OptionValue};

/// The "Sealed edges" option id.
pub const SEALED_EDGES: &str = "sealed_edges";

/// The "Custom item textures" option id.
pub const CUSTOM_TEXTURES: &str = "custom_textures";

/// The "Glint on tile entity items" option id.
pub const TILE_ITEM_GLINT: &str = "tile_item_glint";

/// The "Shiny potions" option id (the former Shiny Pots mod).
pub const SHINY_POTIONS: &str = "shiny_potions";

/// The "Glow area" option id: where "Shiny potions" draws the glint.
pub const SHINY_POTIONS_AREA: &str = "shiny_potions_area";

/// `shiny_potions_area` choice index: the 16x16 item icon.
pub const AREA_ITEM_BOX: usize = 0;
/// `shiny_potions_area` choice index: 1.7's 20x20 square, two pixels past the icon on every
/// side.
pub const AREA_WHOLE_SLOT: usize = 1;

/// The id the Shiny Pots mod was saved under before it became "Shiny potions". Its entry is
/// read once by [`migrate_shiny_pots`] and not saved again.
pub const LEGACY_SHINY_POTS_ID: &str = "shiny_pots";

/// The sub-options, in menu order.
static OPTIONS: &[OptionDescriptor] = &[
    // The held item drawn as a closed mesh. See `mc_render::pipeline::sealed_item`.
    OptionDescriptor {
        id: SEALED_EDGES,
        label: "Sealed edges",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "Closes the hairline cracks along the edges of the item in your hand; its \
                      edges may shift by a pixel. Off, your held item is drawn as in vanilla.",
    },
    // Resource packs' `cit` folders: item textures chosen by name, damage, enchantments or
    // other item data. See `mc_assets::cit`.
    OptionDescriptor {
        id: CUSTOM_TEXTURES,
        label: "Custom item textures",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "Uses your resource packs' custom item textures: different textures for \
                      items by name, stack size, damage or enchantments, armor and potion \
                      textures. Turning it on reloads resources once.",
    },
    // Vanilla draws these through the tile-entity item path, which skips the enchantment glint.
    OptionDescriptor {
        id: TILE_ITEM_GLINT,
        label: "Glint on tile entity items",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(false),
        description: "Shows the enchantment glint on enchanted heads, skulls, chests, ender \
                      chests and banners, which vanilla never draws: in your hand, worn, in \
                      the inventory, dropped and in item frames.",
    },
    // The former Shiny Pots mod: 1.7 drew a potion's glint over its whole slot.
    OptionDescriptor {
        id: SHINY_POTIONS,
        label: "Shiny potions",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(false),
        description: "Potions in your inventory glint the way 1.7 drew them.",
    },
    OptionDescriptor {
        id: SHINY_POTIONS_AREA,
        label: "Glow area",
        kind: OptionKind::Choice {
            choices: &["Item box", "Whole slot"],
        },
        default: OptionValue::Choice(AREA_ITEM_BOX),
        description: "Item box covers the 16x16 icon; Whole slot is 1.7's 20x20 square.",
    },
];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "item_renderer",
    name: "Item Renderer",
    category: Category::Visuals,
    description: "Changes how items are drawn: closes the hairline cracks on your held item \
                  (its edges may shift by a pixel), uses your resource packs' custom item \
                  textures, and can add the enchantment glint to heads, chests and banners and \
                  1.7's shiny potions. Visual only.",
    default_enabled: true,
    options: OPTIONS,
    hud_elements: &[],
};

/// What a saved Shiny Pots entry carries over: `Some(area)` (an index into
/// `shiny_potions_area`) when the mod was on, `None` when it was off or the entry is unreadable.
/// A Shiny Pots that was on turns Item Renderer and its "Shiny potions" on with the same area.
#[must_use]
pub fn migrate_shiny_pots(entry: &Value) -> Option<usize> {
    let entry: &Map<String, Value> = entry.as_object()?;
    if entry.get("enabled").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    // The area was saved as its choice label ("Whole slot") or, by older builds, its index.
    let area = entry
        .get("options")
        .and_then(Value::as_object)
        .and_then(|options| options.get("area"));
    let whole_slot = match area {
        Some(Value::String(label)) => label.eq_ignore_ascii_case("Whole slot"),
        Some(Value::Number(n)) => n.as_u64() == Some(AREA_WHOLE_SLOT as u64),
        _ => false,
    };
    Some(if whole_slot {
        AREA_WHOLE_SLOT
    } else {
        AREA_ITEM_BOX
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_on_with_sealed_edges_and_custom_textures_on() {
        assert_eq!(DESCRIPTOR.id, "item_renderer");
        assert!(DESCRIPTOR.default_enabled);
        let ids: Vec<_> = DESCRIPTOR.options.iter().map(|option| option.id).collect();
        assert_eq!(
            ids,
            [
                SEALED_EDGES,
                CUSTOM_TEXTURES,
                TILE_ITEM_GLINT,
                SHINY_POTIONS,
                SHINY_POTIONS_AREA
            ]
        );
        let default = |id: &str| {
            DESCRIPTOR
                .options
                .iter()
                .find(|o| o.id == id)
                .unwrap()
                .default
                .clone()
        };
        assert_eq!(default(SEALED_EDGES), OptionValue::Bool(true));
        assert_eq!(default(CUSTOM_TEXTURES), OptionValue::Bool(true));
        assert_eq!(default(TILE_ITEM_GLINT), OptionValue::Bool(false));
        assert_eq!(default(SHINY_POTIONS), OptionValue::Bool(false));
        assert_eq!(
            default(SHINY_POTIONS_AREA),
            OptionValue::Choice(AREA_ITEM_BOX)
        );
    }

    /// Sealing closes the hairline cracks but moves the outline by up to a pixel, and both
    /// texts say so rather than promising no see-through pixel at all.
    #[test]
    fn the_texts_say_what_sealed_edges_change() {
        let option = DESCRIPTOR
            .options
            .iter()
            .find(|option| option.id == SEALED_EDGES)
            .unwrap();
        for text in [DESCRIPTOR.description, option.description] {
            assert!(text.contains("hairline cracks"), "{text}");
            assert!(text.contains("may shift by a pixel"), "{text}");
            assert!(!text.contains("no see-through"), "{text}");
        }
    }

    #[test]
    fn a_shiny_pots_entry_carries_over_only_when_it_was_on() {
        use serde_json::json;
        assert_eq!(
            migrate_shiny_pots(&json!({"enabled": true})),
            Some(AREA_ITEM_BOX)
        );
        assert_eq!(
            migrate_shiny_pots(&json!({"enabled": true, "options": {"area": "Whole slot"}})),
            Some(AREA_WHOLE_SLOT)
        );
        assert_eq!(
            migrate_shiny_pots(&json!({"enabled": true, "options": {"area": 1}})),
            Some(AREA_WHOLE_SLOT)
        );
        assert_eq!(
            migrate_shiny_pots(&json!({"enabled": false, "options": {"area": "Whole slot"}})),
            None
        );
        assert_eq!(migrate_shiny_pots(&json!({})), None);
        assert_eq!(migrate_shiny_pots(&json!("on")), None);
    }
}
