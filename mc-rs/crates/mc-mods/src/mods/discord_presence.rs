//! Discord Rich Presence: "Playing Aero Client" on the player's Discord profile.
//!
//! Keep the `id` stable (it is the settings-file key); the `category` line must name the mod's
//! home in `crate::menu_layout`, which decides where the menu lists it (a test keeps the two in
//! step).
//!
//! **Off by default.** On, it shares what the player does with Discord, and the privacy policy
//! promises that such a feature stays off until the player switches it on: turning it on by
//! default is this file's `default_enabled`, and needs the policy changed first. While it is on
//! and the Discord desktop app runs on the same PC, the profile shows the Aero logo, "In game",
//! "In the menus" or "Watching a replay" (never the server, never the player's name), the time
//! played and a button to aero-client.com. Off clears the activity at once and closes the
//! connection; a game that never has it on never opens Discord's pipe. The protocol and the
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
    category: Category::Interface,
    description: "Shows Aero Client on your Discord profile while the Discord app runs: in game \
                  or in the menus (never the server), the time played and a link to \
                  aero-client.com. Your Discord activity settings decide who sees it.",
    default_enabled: false,
    options: &[],
    hud_elements: &[],
};
