//! Aero Title Screen (id `aero_title`): the custom title screen, **always on**. Keep the `id`
//! stable (it is the settings-file key); the `category` line must name the mod's home in
//! `crate::menu_layout`, which decides where the menu lists it (a test keeps the two in step).
//!
//! The "Aero Client" title screen. One of three animated scenes behind it ("Menu scene"): a block greenhouse drawn by the real terrain renderer with vanilla
//! textures (`mc_render::menu_scene`), or the earlier Glass and Shore scenes
//! (`mc_render::loading_scene`); the title in Inter, and Multiplayer, Options, Language and Quit
//! Game as Aero glass buttons that pop in like the Shift+Tab menu's windows. While it shows, the
//! frame cap is the monitor's refresh rate instead of vanilla's 30 FPS. The loading screen before
//! it is the logo and a progress bar over a dark backdrop, with no minimum time.
//!
//! Always on ([`crate::settings::ALWAYS_ON`]; the user, 2026-11-25: "remove the option of
//! switching off the title screen"): the menu shows no switch for it, and a settings file or a
//! profile saved with it off loads it on. Its version slider is where the game version is
//! picked. Before, off showed vanilla's title screen (`mc_ui::screens::menu::MainMenuScreen`),
//! which the client now shows only to tests that ask for it.
//!
//! UI half: `mc_ui::screens::aero_title`. Client half: `mc-client/src/app/mods/aero_title.rs`.

use crate::category::Category;
use crate::descriptor::{ModDescriptor, OptionDescriptor, OptionKind, OptionValue};

/// "Logo style": how the "Aero Client" logo is drawn on the title
/// and loading screens. The choices are `mc_ui::screens::aero_title::font::LogoStyle`, in its
/// order (a test there checks they match). Italic, the default, is the user's "remove the shadow
/// and make it italics"; Classic is the logo before that.
pub const LOGO_STYLE: OptionDescriptor = OptionDescriptor {
    id: "logo_style",
    label: "Logo style",
    kind: OptionKind::Choice {
        choices: &["Italic", "Light italic", "Gradient", "Underline", "Classic"],
    },
    default: OptionValue::Choice(0),
    description: "How the Aero Client logo looks on the title and loading screens and in \
                  inventories. Classic is the original upright logo with a drop shadow.",
};

/// "Logo in inventories": the "Aero Client" logo, small and faint, in the bottom-right corner of
/// the screen while an inventory, a chest or another container is open, in the "Logo style"
/// above; left out while a large container would come close to it. On by default. Drawn by
/// `mc_ui::screens::container::inventory_logo`; client half:
/// `mc-client/src/app/mods/inventory_logo.rs`.
pub const INVENTORY_LOGO: OptionDescriptor = OptionDescriptor {
    id: "inventory_logo",
    label: "Logo in inventories",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(true),
    description: "The Aero Client logo, small and faint, in the bottom-right corner while an \
                  inventory, a chest or another container is open. It stays out of the way of \
                  large containers in small windows.",
};

/// "Menu scene": the animated scene behind the title screen.
/// Requested: "loading screens were supposed to be main menu screens, it just increases loading
/// time like this. please make it into 3 randomly selected main menus". The earlier two
/// loading scenes (Glass, Shore) joined the greenhouse as title-screen scenes. The choices are
/// `MenuChoice` in `mc-client/src/app/mods/nw_menu.rs`, in this order; Random picks one of the
/// three each time the game starts.
pub const MENU_SCENE: OptionDescriptor = OptionDescriptor {
    id: "menu_scene",
    label: "Menu scene",
    kind: OptionKind::Choice {
        choices: &[
            "Random",
            "Greenhouse",
            "Glass",
            "Shore",
            "Expo Hall",
            "Rain Garden",
            "Blue Lounge",
            "Sky Train",
        ],
    },
    default: OptionValue::Choice(0),
    description: "The animated scene behind the title screen: Greenhouse (a glass greenhouse \
                  built of blocks), Glass (a plant swaying behind frosted, wired glass), Shore \
                  (neon waves on a beach at night), Expo Hall (lit sails over a trade show at \
                  night), Rain Garden (a stairway garden in the evening rain), Blue Lounge (a dark \
                  bar with glowing glass), Sky Train (a train window over a bright glass city), or \
                  Random (one of them, picked each time the game starts).",
};

/// Option ids this mod no longer has. **Never reuse one**: a settings file saved by an older
/// build may still hold its value, which loads as an unknown key (kept for the round trip,
/// never a warning). `loading_screen` (Random, Glass, Shore, Classic) and `loading_min_time`
/// (default 2 s) were the earlier animated loading screen (2026-11-12); the night
/// wave of 2026-11-14 made its scenes title-screen scenes ([`MENU_SCENE`]) and the
/// loading screen fast again, with no minimum time. `client_brand` ("Tell servers you use Aero
/// Client", a toggle) existed for one build on 2026-11-22: the client now always tells servers
/// its name (`mc-client/src/app/mods/client_brand.rs`), so the option was removed.
pub const RETIRED_OPTION_IDS: &[&str] = &["loading_screen", "loading_min_time", "client_brand"];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "aero_title",
    name: "Aero Title Screen",
    category: Category::Interface,
    description: "The Aero Client title screen: one of seven animated scenes, glass buttons and \
                  smooth animation at your monitor's refresh rate, after a quick loading screen.",
    default_enabled: true,
    options: &[
        // (the earlier loading-screen options were here; their ids are
        // in `RETIRED_OPTION_IDS`)
        MENU_SCENE,
        LOGO_STYLE,
        INVENTORY_LOGO,
        ACCOUNTS,
        CHECK_FOR_UPDATES,
    ],
    hud_elements: &[],
};

/// "Accounts": opens the Accounts screen (add, switch or remove
/// Minecraft accounts). The title screen's account corner opens it too; this button keeps it
/// reachable from a world. A button stores nothing, so the id never appears in the settings
/// file.
pub const ACCOUNTS: OptionDescriptor = OptionDescriptor {
    id: "accounts",
    label: "Accounts",
    kind: OptionKind::Button { label: "Open" },
    default: OptionValue::Action,
    description: "Add, switch or remove your Minecraft accounts. The title screen's account \
                  corner (top right) opens the same screen.",
};

/// "Check automatically" (the id is from when it was called "Check for updates"): whether the
/// portable Aero Client asks GitHub for a newer release by itself, when the Aero title screen
/// first opens each launch and when it opens again once that check is 6 hours old, and shows a
/// card at the bottom left when there is one. On by default. Off, it asks only when the player
/// clicks "Check now" on the section's "Check for updates" row. Nothing is downloaded until the
/// player clicks Update (and a build without an update signing key only links the release page).
/// Builds from source never check. Client half: `mc-client/src/app/mods/w21_updater.rs`.
pub const CHECK_FOR_UPDATES: OptionDescriptor = OptionDescriptor {
    id: "check_for_updates",
    label: "Check automatically",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(true),
    description: UPDATES_DESCRIPTION,
};

/// [`CHECK_FOR_UPDATES`]'s description: the Windows package and the Linux archive update
/// themselves (`mc_update::install`).
#[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
const UPDATES_DESCRIPTION: &str = "Look for a new Aero Client version on GitHub each time the \
                                   game starts, and again on the title screen after 6 hours, and \
                                   show it at the bottom left of the title screen. Off: only when \
                                   you click Check now. Nothing is downloaded unless you click \
                                   Update.";

/// Elsewhere no package updates itself, and the option says so rather than promise a check that
/// never happens.
#[cfg(not(any(windows, all(target_os = "linux", target_arch = "x86_64"))))]
const UPDATES_DESCRIPTION: &str = "Not on this system yet: this version never checks for \
                                   updates. New versions are on Aero Client's releases page on \
                                   GitHub.";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::ModSettings;

    #[test]
    fn check_for_updates_is_a_toggle_on_by_default_under_updates() {
        assert_eq!(CHECK_FOR_UPDATES.id, "check_for_updates");
        assert_eq!(CHECK_FOR_UPDATES.label, "Check automatically");
        assert_eq!(CHECK_FOR_UPDATES.kind, OptionKind::Toggle);
        assert!(DESCRIPTOR.option("check_for_updates").is_some());
        let settings = ModSettings::new();
        assert!(
            settings.bool("aero_title", "check_for_updates"),
            "on by default"
        );
        let groups: Vec<_> = crate::menu_rules::groups_for("aero_title")
            .filter(|group| group.options.contains(&"check_for_updates"))
            .map(|group| group.title)
            .collect();
        assert_eq!(groups, ["Updates"]);
    }

    /// "Logo in inventories" is a toggle, on by default, under the Logo heading after the logo's
    /// style; a settings file from before it existed loads it on, with no warning.
    #[test]
    fn the_inventory_logo_is_a_toggle_on_by_default_under_logo() {
        assert_eq!(INVENTORY_LOGO.kind, OptionKind::Toggle);
        assert!(DESCRIPTOR.option("inventory_logo").is_some());
        assert!(
            ModSettings::new().bool("aero_title", "inventory_logo"),
            "on by default"
        );
        let groups: Vec<_> = crate::menu_rules::groups_for("aero_title")
            .filter(|group| group.options.contains(&"inventory_logo"))
            .map(|group| (group.title, group.options))
            .collect();
        assert_eq!(groups, [("Logo", &["logo_style", "inventory_logo"][..])]);
        let old = r#"{"mods":{"aero_title":{"enabled":true,"options":{"logo_style":"Gradient"}}}}"#;
        let (settings, report) = ModSettings::from_json_str(old);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert!(settings.bool("aero_title", "inventory_logo"));
    }

    /// The Windows package and the Linux archive update themselves, so there the option
    /// describes the check; it never says the updater is Windows only.
    #[test]
    fn check_for_updates_describes_the_check_where_packages_update_themselves() {
        if cfg!(any(
            windows,
            all(target_os = "linux", target_arch = "x86_64")
        )) {
            assert!(
                CHECK_FOR_UPDATES
                    .description
                    .starts_with("Look for a new Aero Client version on GitHub"),
                "{}",
                CHECK_FOR_UPDATES.description
            );
            // When it checks: each start, and after 6 hours in a long session; off, only when
            // asked; and never a download without a click.
            for says in [
                "each time the game starts",
                "after 6 hours",
                "Off: only when you click Check now",
                "Nothing is downloaded unless you click Update",
            ] {
                assert!(
                    CHECK_FOR_UPDATES.description.contains(says),
                    "{says}: {}",
                    CHECK_FOR_UPDATES.description
                );
            }
            assert!(!CHECK_FOR_UPDATES.description.contains("at most"));
        }
        assert!(!CHECK_FOR_UPDATES.description.contains("Windows only"));
    }

    /// The client always tells servers its name, so the one-build "Tell servers you use Aero
    /// Client" toggle is gone: no option, no menu row or heading, no search entry. A settings
    /// file saved by that build (the toggle off) still loads with no warning and keeps the old
    /// key for the round trip, like any retired id.
    #[test]
    fn the_retired_client_brand_toggle_is_gone_and_old_files_still_load() {
        assert!(DESCRIPTOR.option("client_brand").is_none());
        assert!(crate::menu_rules::groups_for("aero_title")
            .all(|group| !group.options.contains(&"client_brand") && group.title != "Privacy"));
        assert!(!crate::menu_rules::applies_while_off(
            "aero_title",
            "client_brand"
        ));
        let old = r#"{"mods":{"aero_title":{"enabled":true,"options":{"client_brand":false,"logo_style":"Gradient"}}}}"#;
        let (settings, report) = ModSettings::from_json_str(old);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert!(report.migrated.is_empty(), "{:?}", report.migrated);
        assert_eq!(
            settings.choice("aero_title", "logo_style"),
            2,
            "Gradient kept"
        );
        let saved = settings.to_json();
        assert_eq!(
            saved["mods"]["aero_title"]["options"]["client_brand"], false,
            "kept for the round trip"
        );
    }

    #[test]
    fn the_menu_scene_is_random_by_default_and_lists_every_scene() {
        assert_eq!(MENU_SCENE.id, "menu_scene");
        assert_eq!(MENU_SCENE.default, OptionValue::Choice(0));
        match MENU_SCENE.kind {
            OptionKind::Choice { choices } => {
                assert_eq!(
                    choices,
                    [
                        "Random",
                        "Greenhouse",
                        "Glass",
                        "Shore",
                        "Expo Hall",
                        "Rain Garden",
                        "Blue Lounge",
                        "Sky Train",
                    ]
                );
            }
            _ => panic!("Menu scene is a choice"),
        }
        let settings = ModSettings::new();
        assert!(settings.enabled("aero_title"), "on by default");
        assert_eq!(settings.choice("aero_title", "menu_scene"), 0, "Random");
    }

    /// The retired ids are gone and stay gone, and a settings entry written before then (both
    /// at their defaults, read from their settings file) still loads: no warning, no
    /// migration note, the new option at Random, the logo style kept, and the old keys kept for
    /// the round trip like any unknown key.
    #[test]
    fn retired_ids_are_never_reused_and_old_files_with_them_still_load() {
        for id in RETIRED_OPTION_IDS {
            assert!(DESCRIPTOR.option(id).is_none(), "{id} is retired");
        }
        for old in [
            r#"{"mods":{"aero_title":{"enabled":true,"options":{"loading_min_time":2.0,"loading_screen":"Random","logo_style":"Italic"}}}}"#,
            r#"{"mods":{"aero_title":{"enabled":true,"options":{"loading_min_time":0.5,"loading_screen":"Classic","logo_style":"Gradient"}}}}"#,
        ] {
            let (settings, report) = ModSettings::from_json_str(old);
            assert!(report.warnings.is_empty(), "{old}: {:?}", report.warnings);
            assert!(report.migrated.is_empty(), "{old}: {:?}", report.migrated);
            assert!(settings.enabled("aero_title"));
            assert_eq!(settings.choice("aero_title", "menu_scene"), 0, "Random");
            let style = if old.contains("Gradient") { 2 } else { 0 };
            assert_eq!(settings.choice("aero_title", "logo_style"), style);
            let saved = settings.to_json();
            let options = &saved["mods"]["aero_title"]["options"];
            assert_eq!(options["menu_scene"], "Random");
            assert!(options["loading_screen"].is_string(), "kept: {options}");
            assert!(options["loading_min_time"].is_number(), "kept: {options}");
            let (again, report) = ModSettings::from_json_str(&settings.to_json_string());
            assert!(report.warnings.is_empty() && report.migrated.is_empty());
            assert_eq!(again.to_json(), saved, "{old}: a stable round trip");
        }
    }

    /// The title screen is always on. A settings file that says it is off (saved by an older
    /// build, or edited by hand) loads it on with its options, warns about nothing (the log gets
    /// a migration note), and the next save says on.
    #[test]
    fn a_settings_file_that_says_off_loads_it_on_with_its_options() {
        let old = r#"{"mods":{"aero_title":{"enabled":false,"options":{"logo_style":"Gradient","menu_scene":"Shore","check_for_updates":false}}}}"#;
        let (settings, report) = ModSettings::from_json_str(old);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(report.migrated.len(), 1, "{:?}", report.migrated);
        assert!(report.migrated[0].starts_with("aero_title.enabled"));
        assert!(settings.enabled("aero_title"), "always on");
        assert_eq!(settings.choice("aero_title", "logo_style"), 2, "Gradient");
        assert_eq!(settings.choice("aero_title", "menu_scene"), 3, "Shore");
        assert!(!settings.bool("aero_title", "check_for_updates"));
        let saved = settings.to_json();
        let entry = &saved["mods"]["aero_title"];
        assert_eq!(entry["enabled"], true);
        assert_eq!(entry["options"]["logo_style"], "Gradient");
        assert_eq!(entry["options"]["menu_scene"], "Shore");
        assert_eq!(entry["options"]["check_for_updates"], false);
    }

    /// A player's file that says on (every file this mod ever wrote with its default) saves
    /// exactly as it was read.
    #[test]
    fn a_settings_file_that_says_on_saves_unchanged() {
        let mut settings = ModSettings::new();
        settings.set_choice("aero_title", "logo_style", 4);
        let file = settings.to_json_string();
        assert!(file.contains(r#""aero_title": {"#), "{file}");
        let (loaded, report) = ModSettings::from_json_str(&file);
        assert!(report.warnings.is_empty() && report.migrated.is_empty());
        assert_eq!(loaded.to_json_string(), file);
    }

    /// No setter switches it off: `set_enabled`, `set_enabled_at` (what the mod menu's switch,
    /// Space and the arrow keys call) and `toggle` leave it on and change nothing, so the
    /// client has nothing to save. Every other mod still switches both ways.
    #[test]
    fn no_setter_switches_it_off() {
        // Tries to switch the mod at the index off; returns what the setter reported.
        type Setter = fn(&mut ModSettings, usize) -> bool;
        let mut settings = ModSettings::new();
        let index = settings.index_of("aero_title").expect("in the catalog");
        let generation = settings.generation();
        let setters: [(&str, Setter); 3] = [
            ("set_enabled", |s: &mut ModSettings, _: usize| {
                s.set_enabled("aero_title", false)
            }),
            ("set_enabled_at", |s: &mut ModSettings, i: usize| {
                s.set_enabled_at(i, false)
            }),
            ("toggle", |s: &mut ModSettings, _: usize| {
                !s.toggle("aero_title")
            }),
        ];
        let mut switched_off = Vec::new();
        for (name, setter) in setters {
            let changed = setter(&mut settings, index);
            if changed || !settings.enabled("aero_title") || !settings.enabled_at(index) {
                switched_off.push(name);
                settings.set_enabled_at(index, true);
            }
        }
        assert!(switched_off.is_empty(), "switched it off: {switched_off:?}");
        assert_eq!(settings.generation(), generation, "nothing changed");
        assert!(!settings.set_enabled("aero_title", true), "already on");
        assert!(settings.always_on_at(index));
        for (m, descriptor) in crate::catalog::all().iter().enumerate() {
            let built_in = crate::groups::is_built_in(descriptor.id);
            if descriptor.id == "aero_title" || built_in {
                assert!(settings.always_on_at(m), "{}", descriptor.id);
                continue;
            }
            assert!(!settings.always_on_at(m), "{}", descriptor.id);
            let on = settings.enabled(descriptor.id);
            assert!(
                settings.set_enabled(descriptor.id, !on),
                "{}",
                descriptor.id
            );
            assert!(settings.set_enabled(descriptor.id, on), "{}", descriptor.id);
        }
    }

    /// Whole-setup profiles load every mod's switch, but never this one's off: a profile saved
    /// while it was off (by an older build) loads it on, warns about nothing and does not list it
    /// as a mod the profile turns off. "Fresh install" is the defaults (on). "Reset settings"
    /// resets its options and leaves it on.
    #[test]
    fn profiles_and_reset_never_switch_it_off() {
        let file = std::path::Path::new("Old.json");
        let text = r#"{"profile":{"name":"Old"},"mods":{"aero_title":{"enabled":false,"options":{"logo_style":"Classic"}},"fog":{"enabled":false}}}"#;
        let entry = crate::profiles::ProfileEntry::parse(file, text, crate::catalog::all());
        assert!(entry.warnings.is_empty(), "{:?}", entry.warnings);
        let setup = entry.setup.expect("a readable profile");
        let mut settings = ModSettings::new();
        let title = settings.index_of("aero_title").expect("in the catalog");
        let fog = settings.index_of("fog").expect("in the catalog");
        let diff = settings.setup_diff(&setup);
        assert_eq!(diff.turns_off, [fog], "only Fog goes off");
        assert!(settings.apply_setup(&setup));
        assert!(settings.enabled("aero_title"), "still on");
        assert!(!settings.enabled("fog"));
        assert_eq!(settings.choice("aero_title", "logo_style"), 4, "Classic");
        assert!(settings.apply_setup(&ModSettings::new()), "Fresh install");
        assert!(settings.enabled("aero_title"));
        settings.set_choice("aero_title", "logo_style", 2);
        assert!(settings.reset_options_at(title));
        assert!(settings.enabled("aero_title"), "a reset leaves it on");
        assert_eq!(settings.choice("aero_title", "logo_style"), 0);
    }
}
