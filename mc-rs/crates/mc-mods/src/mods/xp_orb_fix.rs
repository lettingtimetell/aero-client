//! XP Orb Fix: experience orbs fly to the middle of the player's body instead of the eyes.
//!
//! New in 1.2.0. Keep the `id` stable (it is the settings-file key); the `category` line must
//! name the mod's home in `crate::menu_layout`, which decides where the menu lists it (a test
//! keeps the two in step).
//!
//! **ON by default**, an exception to "a mod starts off". Vanilla 1.8.9's `EntityXPOrb.onUpdate`
//! pulls an orb toward `closestPlayer.posY + getEyeHeight()`, the eyes, so orbs gather in front
//! of the camera. ON aims at half that height, the middle of the body (`posY +
//! getEyeHeight() / 2`). 1.7.10's orb aims the same way (`closestPlayer.posY +
//! getEyeHeight()`, with its own heights: the local player's `posY` is its eye there), so 1.7.10
//! mode gets the same fix: the point halfway between the feet and the point 1.7.10 aims at.
//! Every player an orb can follow, the local one and the others, is aimed the same way.
//!
//! Only the client's own copy of an orb moves differently, between the server's updates: the
//! server moves the real orb and decides when it is picked up, and nothing is sent. OFF is
//! vanilla. The client side is `mc-client`'s `app/mods/xp_orb_fix.rs` and the entity tracker's
//! `set_xp_orbs_aim_at_body`. A saved settings file keeps its switch; one without this entry
//! takes ON (`tests/default_on_since_1_2_0.rs`).

use crate::category::Category;
use crate::descriptor::ModDescriptor;

/// The catalog entry's description.
const DESCRIPTION: &str = "On: experience orbs fly to the middle of your body, so they no \
                           longer fly into your face. Off: like vanilla, they fly toward your \
                           eyes. Only their path on your screen changes: the server still \
                           decides when you pick them up.";

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "xp_orb_fix",
    name: "XP Orb Fix",
    category: Category::Pvp,
    description: DESCRIPTION,
    default_enabled: true,
    options: &[],
    hud_elements: &[],
};
