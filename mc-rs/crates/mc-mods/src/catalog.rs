//! Every mod, in menu order (PLAN.md's table order).
//!
//! Adding a mod: create `src/mods/<id>.rs` with a `pub static DESCRIPTOR`, add `pub mod <id>;`
//! to `src/mods/mod.rs` and one line to [`ALL`] below. The tests at the bottom check the whole
//! catalog (unique ids, defaults that match their kinds, everything off by default).

use crate::category::Category;
use crate::descriptor::ModDescriptor;
use crate::groups;
use crate::mods;

/// The catalog. Within a window the menu lists mods in this order.
pub static ALL: [&ModDescriptor; 89] = [
    &mods::fps::DESCRIPTOR,
    &mods::cps::DESCRIPTOR,
    &mods::ping::DESCRIPTOR,
    &mods::coordinates::DESCRIPTOR,
    &mods::armor_status::DESCRIPTOR,
    &mods::potion_status::DESCRIPTOR,
    &mods::reach_display::DESCRIPTOR,
    &mods::item_info::DESCRIPTOR,
    // The healing potions you carry.
    &mods::pot_counter::DESCRIPTOR,
    &mods::keystrokes::DESCRIPTOR,
    &mods::spotify::DESCRIPTOR,
    // Bed Wars: the resources you carry, and the build limit.
    &groups::BED_WARS,
    &mods::bedwars_resources::DESCRIPTOR,
    &mods::build_height::DESCRIPTOR,
    &mods::old_animations::DESCRIPTOR,
    &mods::no_hurt_cam::DESCRIPTOR,
    &mods::tps60_pvp::DESCRIPTOR,
    // 1.7.10 mode: packets applied every frame, as in 1.8.9.
    &mods::hitfix::DESCRIPTOR,
    &mods::hitboxes::DESCRIPTOR,
    &mods::stuck_arrows::DESCRIPTOR,
    // Experience orbs fly to the body, not the eyes (new in 1.2.0).
    &mods::xp_orb_fix::DESCRIPTOR,
    &mods::item_renderer::DESCRIPTOR,
    &mods::particles::DESCRIPTOR,
    &mods::fullbright::DESCRIPTOR,
    &mods::connected_textures::DESCRIPTOR,
    &mods::time_changer::DESCRIPTOR,
    &mods::weather_changer::DESCRIPTOR,
    // The resource pack's sky and the vanilla one.
    &groups::SKIES,
    &mods::sky::DESCRIPTOR,
    &mods::custom_sky::DESCRIPTOR,
    &mods::fog::DESCRIPTOR,
    &mods::vignette::DESCRIPTOR,
    &mods::tall_grass::DESCRIPTOR,
    &mods::fire_height::DESCRIPTOR,
    &mods::block_overlay::DESCRIPTOR,
    &mods::crosshair::DESCRIPTOR,
    &mods::motion_blur::DESCRIPTOR,
    &mods::color_grading::DESCRIPTOR,
    // Three ways to a cleaner picture, and two to a faster one.
    &groups::IMAGE_QUALITY,
    &mods::ambient_occlusion::DESCRIPTOR,
    &mods::anti_aliasing::DESCRIPTOR,
    &mods::anisotropic_filtering::DESCRIPTOR,
    &mods::render_scale::DESCRIPTOR,
    &mods::entity_distance::DESCRIPTOR,
    &mods::volumetric_clouds::DESCRIPTOR,
    // The shader packs, one at a time.
    &groups::SHADERS,
    &mods::shaders_classic::DESCRIPTOR,
    &mods::shaders_dreamy::DESCRIPTOR,
    &mods::shaders_underwater::DESCRIPTOR,
    &mods::shaders_raytraced::DESCRIPTOR,
    &mods::menu_blur::DESCRIPTOR,
    &mods::super_secret_settings::DESCRIPTOR,
    &mods::toggle_sprint::DESCRIPTOR,
    &mods::zoom::DESCRIPTOR,
    &mods::dynamic_fov::DESCRIPTOR,
    // 2026-11-28.
    &mods::view_bobbing::DESCRIPTOR,
    &mods::modern_keybinds::DESCRIPTOR,
    // Messages sent with a key, or when a match ends.
    &groups::CHAT_MESSAGES,
    &mods::chat_macros::DESCRIPTOR,
    &mods::raw_input::DESCRIPTOR,
    // Next to Raw Mouse Input.
    &mods::aim_delay_fix::DESCRIPTOR,
    &mods::borderless_fullscreen::DESCRIPTOR,
    // Replay.
    &mods::replay::DESCRIPTOR,
    // The game's own boss bar, titles, action bar, item name and hunger bar.
    &groups::VANILLA_HUD,
    &mods::boss_bar::DESCRIPTOR,
    &mods::scoreboard::DESCRIPTOR,
    &mods::chat::DESCRIPTOR,
    // What a chat link or command does, in its tooltip (new in 1.2.0).
    &mods::safe_chat_links::DESCRIPTOR,
    // Voice chat on servers that have it.
    &mods::aero_voice::DESCRIPTOR,
    &mods::auto_gg::DESCRIPTOR,
    &mods::discord_presence::DESCRIPTOR,
    &mods::tab_list::DESCRIPTOR,
    &mods::titles::DESCRIPTOR,
    &mods::action_bar::DESCRIPTOR,
    // 2026-11-28.
    &mods::held_item_name::DESCRIPTOR,
    // The hunger bar's saturation, in yellow.
    &mods::saturation::DESCRIPTOR,
    &mods::scrollable_tooltips::DESCRIPTOR,
    &mods::centered_inventory::DESCRIPTOR,
    &mods::independent_gui::DESCRIPTOR,
    &mods::aero_title::DESCRIPTOR,
    &mods::smart_disconnect::DESCRIPTOR,
    // The death screen's Respawn works at once (new in 1.2.0).
    &mods::quick_respawn::DESCRIPTOR,
    &mods::waypoints::DESCRIPTOR,
    &mods::markers::DESCRIPTOR,
    &mods::nametags::DESCRIPTOR,
    &mods::skins_3d::DESCRIPTOR,
    // Slim arms at the shoulder's height (new in 1.2.0).
    &mods::slim_arm_fix::DESCRIPTOR,
    &mods::cape_physics::DESCRIPTOR,
    // A low frame cap while the window is in the background.
    &mods::background_fps::DESCRIPTOR,
];

/// Every mod, in menu order.
#[must_use]
pub fn all() -> &'static [&'static ModDescriptor] {
    &ALL
}

/// The mod with this id.
#[must_use]
pub fn find(id: &str) -> Option<&'static ModDescriptor> {
    ALL.iter().copied().find(|descriptor| descriptor.id == id)
}

/// Position of the mod with this id in [`all`].
#[must_use]
pub fn index_of(id: &str) -> Option<usize> {
    ALL.iter().position(|descriptor| descriptor.id == id)
}

/// The mods listed in one window, in order, with their catalog index.
pub fn in_category(category: Category) -> impl Iterator<Item = (usize, &'static ModDescriptor)> {
    ALL.iter()
        .copied()
        .enumerate()
        .filter(move |(_, descriptor)| descriptor.category == category)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn ids_are_unique_and_snake_case() {
        let mut seen = HashSet::new();
        for descriptor in all() {
            assert!(
                seen.insert(descriptor.id),
                "duplicate mod id {}",
                descriptor.id
            );
            assert!(
                descriptor
                    .id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                "{} is not snake_case",
                descriptor.id
            );
        }
    }

    /// These are ON by default because ON is vanilla or the established behaviour (F11
    /// borderless, and the vanilla features named as switches: fog, the vignette, tall grass, and
    /// dynamic FOV, once called "No Dynamic FOV"). `raw_input` (Raw Mouse Input) left the list:
    /// off, mouse look follows the Windows pointer as vanilla's does, and a saved settings file
    /// keeps its own switch.
    /// The Aero title screen is the one non-vanilla mod that defaults on: it is the client's title
    /// screen, always on (`settings::ALWAYS_ON`).
    /// Every other mod defaults off.
    ///
    /// `sky`, `stuck_arrows` and `modern_keybinds` joined the list later.
    /// 256-character chat remains on by default as an option inside Chat.
    /// `discord_presence` is always on (`crate::groups::BUILT_IN`): Discord's own activity
    /// settings decide who sees it.
    /// `background_fps` changes nothing while the game has the focus: it only lowers the frame
    /// rate while the window is in the background. `held_item_name` is vanilla's item name above
    /// the hotbar, named as a switch. `centered_inventory` keeps the inventory where it is
    /// without effects; on by default since 1.1.1. `old_animations` (1.7 Animations) is on out of
    /// the box at the request of the client's players; a saved settings file keeps its own switch.
    /// `aim_delay_fix`, `slim_arm_fix`, `xp_orb_fix`, `safe_chat_links` and `modern_keybinds` are
    /// always on (`crate::groups::BUILT_IN`). `tps60_pvp` (60 TPS PvP Mode) changes nothing until a
    /// server offers the mode. `quick_respawn` (new in 1.2.0) fixes one small vanilla annoyance: off
    /// is vanilla 1.8.9, and a saved off is kept. `hitfix` (HitFix) gives 1.7.10 mode
    /// 1.8.9's timing for the packets it receives; off is vanilla 1.7.10's, a saved off is kept,
    /// and a server can turn it off for its connection.
    const DEFAULT_ON: [&str; 22] = [
        "borderless_fullscreen",
        "fog",
        "vignette",
        "tall_grass",
        "dynamic_fov",
        "aero_title",
        "sky",
        "stuck_arrows",
        "modern_keybinds",
        "background_fps",
        "held_item_name",
        "centered_inventory",
        // Custom item textures on out of the box.
        "item_renderer",
        // 1.7 Animations on out of the box.
        "old_animations",
        // Aim Delay Fix on out of the box.
        "aim_delay_fix",
        // 60 TPS PvP Mode: on, it only answers a server that offers the mode.
        "tps60_pvp",
        // New in 1.2.0: four fixes, each on out of the box.
        "slim_arm_fix",
        "quick_respawn",
        "xp_orb_fix",
        "safe_chat_links",
        // 1.7.10 mode: packets applied every frame, as in 1.8.9.
        "hitfix",
        "discord_presence",
    ];

    /// Discord Rich Presence is always on and not in the menu: who sees it is picked in Discord.
    #[test]
    fn discord_rich_presence_is_built_in() {
        let descriptor = find("discord_presence").expect("Discord Rich Presence is in the catalog");
        assert_eq!(descriptor.name, "Discord Rich Presence");
        assert!(descriptor.default_enabled);
        assert!(groups::is_built_in(descriptor.id));
        assert_eq!(descriptor.category, Category::Chat);
        assert!(descriptor.options.is_empty() && descriptor.hud_elements.is_empty());
    }

    #[test]
    fn every_mod_is_off_by_default_except_the_ones_that_are_vanilla_or_todays_behaviour() {
        for descriptor in all() {
            assert_eq!(
                descriptor.default_enabled,
                DEFAULT_ON.contains(&descriptor.id),
                "{}: only {DEFAULT_ON:?} may default on",
                descriptor.id
            );
        }
    }

    /// A mod the player cannot switch off is in the catalog and on by default, so every store
    /// holds it on from the start.
    #[test]
    fn the_mods_that_are_always_on_exist_and_default_on() {
        assert_eq!(crate::settings::ALWAYS_ON[0], "aero_title");
        assert_eq!(crate::settings::ALWAYS_ON[1..], *groups::BUILT_IN);
        for id in crate::settings::ALWAYS_ON {
            let descriptor = find(id).unwrap_or_else(|| panic!("{id} is not in the catalog"));
            assert!(descriptor.default_enabled, "{id} defaults on");
        }
    }

    #[test]
    fn every_option_default_matches_its_kind_and_range() {
        for descriptor in all() {
            let mut ids = HashSet::new();
            for option in descriptor.options {
                assert!(
                    ids.insert(option.id),
                    "{}: duplicate option {}",
                    descriptor.id,
                    option.id
                );
                assert!(
                    option.kind.accepts(&option.default),
                    "{}.{}: default {:?} does not match {:?}",
                    descriptor.id,
                    option.id,
                    option.default,
                    option.kind
                );
                assert_eq!(
                    option
                        .kind
                        .sanitize(option.default.clone(), &option.default),
                    option.default,
                    "{}.{}: default is outside its own range",
                    descriptor.id,
                    option.id
                );
            }
            let mut elements = HashSet::new();
            for element in descriptor.hud_elements {
                assert!(
                    elements.insert(element.id),
                    "{}: duplicate HUD element {}",
                    descriptor.id,
                    element.id
                );
                assert_eq!(
                    element.default_placement,
                    element.default_placement.sanitized(),
                    "{}.{}: default placement out of range",
                    descriptor.id,
                    element.id
                );
            }
        }
    }

    #[test]
    fn every_window_has_mods_and_lookup_works() {
        for category in Category::ALL {
            assert!(
                in_category(category).next().is_some(),
                "{category:?} would be an empty window"
            );
        }
        assert_eq!(find("fps").map(|d| d.name), Some("FPS"));
        assert_eq!(index_of("fps"), Some(0));
        assert!(find("nope").is_none());
    }
}
