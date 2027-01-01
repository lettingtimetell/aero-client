//! Discord Rich Presence: "Playing Aero Client" on the player's Discord profile.
//!
//! Keep the `id` stable (it is the settings-file key).
//!
//! **Always on** ([`crate::groups::BUILT_IN`]) and not in the menu: "Share my activity" in Discord
//! is the switch, and it decides who sees it. The privacy policy describes this, so a change here
//! needs the policy changed first. While the Discord desktop app runs on the same PC, the profile
//! shows the Aero logo, "In game", "In the menus" or "Watching a replay" (never the server, never
//! the player's name), the time played and a button to aero-client.com. The protocol and the
//! background thread are the `mc-discord` crate; the client half is
//! `crates/mc-client/src/app/mods/discord_presence.rs`.

use crate::category::Category;
use crate::descriptor::ModDescriptor;

/// The mod's id. A settings-file key: never rename it.
pub const ID: &str = "discord_presence";

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: ID,
    name: "Discord Rich Presence",
    category: Category::Chat,
    description: "Shows Aero Client on your Discord profile while the Discord app runs: in game \
                  or in the menus (never the server), the time played and a link to \
                  aero-client.com. Your Discord activity settings decide who sees it.",
    default_enabled: true,
    options: &[],
    hud_elements: &[],
};
