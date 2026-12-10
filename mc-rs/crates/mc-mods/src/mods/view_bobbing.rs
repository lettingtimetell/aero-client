//! View Bobbing Strength (id `view_bobbing`): how strongly the view bobs as you walk.
//!
//! Added 2026-11-28. Keep the `id` stable (it is the settings-file key); the `category` line must
//! name the mod's home in `crate::menu_layout`, which decides where the menu lists it (a test
//! keeps the two in step).
//!
//! Scales vanilla's `EntityRenderer.setupViewBobbing` on the world camera and the held item alike:
//! the walk bob's amplitude (`cameraYaw`) and the tilt from moving up and down (`cameraPitch`) are
//! multiplied by `strength / 100`. Off, or on at 100 %, is vanilla's bob bit for bit (the client
//! does not even recompute it); 0 % is no bob at all. Video Settings' "View Bobbing" still decides
//! what bobs: ON the camera and the held item, Hand Only the held item alone, OFF nothing
//! (`mc_render::settings::ViewBobbing`). A mod rather than a row in Video Settings: that screen is
//! vanilla's, and `options.txt` is shared with vanilla, which drops keys it does not know. Client
//! half: `mc-client/src/app/mods/m3_controls.rs`.

use crate::category::Category;
use crate::descriptor::{ModDescriptor, OptionDescriptor, OptionKind, OptionValue};

static OPTIONS: [OptionDescriptor; 1] = [OptionDescriptor {
    id: "strength",
    label: "Strength",
    kind: OptionKind::Slider {
        min: 0.0,
        max: 200.0,
        step: 5.0,
        unit: "%",
        decimals: 0,
    },
    default: OptionValue::Float(100.0),
    description: "100% is vanilla, 0% no bob at all. View Bobbing in Video Settings must be ON or \
                  Hand Only.",
}];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "view_bobbing",
    name: "View Bobbing Strength",
    category: Category::Controls,
    description: "How strongly the camera and your hand bob as you walk. Off is vanilla's bob.",
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &[],
};
