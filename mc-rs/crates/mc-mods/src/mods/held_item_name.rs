//! Held Item Name (id `held_item_name`): vanilla's item name above the hotbar, **on by default**
//! (on is vanilla).
//!
//! Added 2026-11-28. Keep the `id` stable (it is the settings-file key); the `category` line must
//! name the mod's home in `crate::menu_layout`, which decides where the menu lists it (a test
//! keeps the two in step).
//!
//! Off skips `GuiIngame.renderSelectedItem`: the name of the item just selected, shown above the
//! hotbar for two seconds, is not drawn. Its timer still runs, so Held Item Info's "Fade with item
//! name" keeps working. No options.
//!
//! Renderer half: `mc_ui::screens::hud::Hud::hide_held_item_name`. Client half:
//! `mc-client/src/app/mods/m1_hud.rs`.

use crate::category::Category;
use crate::descriptor::ModDescriptor;

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "held_item_name",
    name: "Held Item Name",
    category: Category::Interface,
    description: "The name of the item you switch to, shown above the hotbar for two seconds. \
                  Turn it off to hide it.",
    default_enabled: true,
    options: &[],
    hud_elements: &[],
};
