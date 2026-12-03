//! Item Renderer: how held items are drawn.
//!
//! Keep the `id` stable (it is the settings-file key); the
//! `category` line must name the mod's home in `crate::menu_layout`, which decides where the
//! menu lists it (a test keeps the two in step).
//!
//! Every option is visual only. The render half is `mc_render::pipeline::sealed_item`
//! ("Seal item edges") and `mc_assets::cit` with `mc_assets::model::item_model_for_stack`
//! ("Custom item textures"); the client glue is `mc-client/src/app/mods/nw_rfx.rs` and
//! `mc-client/src/app/mods/cit.rs`.

use crate::category::Category;
use crate::descriptor::{ModDescriptor, OptionDescriptor, OptionKind, OptionValue};

/// The "Seal item edges" option id.
pub const SEAL_EDGES: &str = "seal_edges";

/// The "Custom item textures" option id.
pub const CUSTOM_TEXTURES: &str = "custom_textures";

/// The "Glint on tile entity items" option id.
pub const TILE_ITEM_GLINT: &str = "tile_item_glint";

/// The sub-options, in menu order.
static OPTIONS: &[OptionDescriptor] = &[
    // 1.8.9's flat held items get their outline from the alpha test and their side walls from
    // geometry, and the two disagree by a fraction of a pixel: a dotted see-through hairline
    // along the edges, in vanilla too. On, the held item is drawn as a closed mesh instead. See
    // `mc_render::pipeline::sealed_item`.
    OptionDescriptor {
        id: SEAL_EDGES,
        label: "Seal item edges",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "Closes the tiny see-through cracks along the edges of the item in your \
                      hand, where you can see behind it. Items on the ground are unchanged.",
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
        default: OptionValue::Bool(true),
        description: "Shows the enchantment glint on enchanted heads, skulls, chests, ender \
                      chests and banners, which vanilla never draws: in your hand, worn, in \
                      the inventory, dropped and in item frames.",
    },
];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "item_renderer",
    name: "Item Renderer",
    category: Category::Pvp,
    description: "Changes how items are drawn: no see-through cracks along held items' \
                  edges, resource packs' custom item textures, and the enchantment glint \
                  on heads, chests and banners. Visual only.",
    default_enabled: false,
    options: OPTIONS,
    hud_elements: &[],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_off_with_every_option_on() {
        assert_eq!(DESCRIPTOR.id, "item_renderer");
        assert!(!DESCRIPTOR.default_enabled, "vanilla stays vanilla");
        let ids: Vec<_> = DESCRIPTOR.options.iter().map(|option| option.id).collect();
        assert_eq!(ids, [SEAL_EDGES, CUSTOM_TEXTURES, TILE_ITEM_GLINT]);
        for option in DESCRIPTOR.options {
            assert_eq!(option.kind, OptionKind::Toggle, "{}", option.id);
            assert_eq!(option.default, OptionValue::Bool(true), "{}", option.id);
        }
    }
}
