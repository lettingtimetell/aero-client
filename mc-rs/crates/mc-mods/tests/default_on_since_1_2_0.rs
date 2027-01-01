//! The switches 1.2.0 added that start on, an exception to the rule that a mod starts off: 60 TPS
//! PvP Mode (`tps60_pvp`) and Quick Respawn (`quick_respawn`). The other three it added (Slim Arm
//! Fix, XP Orb Fix and Safe Chat Links) are always on now and have no switch.
//!
//! A fresh setup, a first start (no settings file) and a file an earlier build saved, which has
//! no entry for them (every 1.1.4 file), all have them on. A saved switch is kept: every save
//! writes every mod's switch, so a player who turned one off keeps it off.

use mc_mods::ModSettings;
use serde_json::Value;

/// The switches 1.2.0 added, all on by default.
const NEW_IN_1_2_0: [&str; 2] = ["tps60_pvp", "quick_respawn"];

/// What it added that is always on now.
const BUILT_IN: [&str; 3] = ["slim_arm_fix", "xp_orb_fix", "safe_chat_links"];

/// A fresh folder in the temp directory, removed when dropped.
struct TempFolder(std::path::PathBuf);

impl TempFolder {
    fn new(name: &str) -> TempFolder {
        let dir = std::env::temp_dir().join(format!("mc-mods-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp folder");
        TempFolder(dir)
    }

    /// Where the game keeps the settings in this folder.
    fn settings_file(&self) -> std::path::PathBuf {
        self.0.join(mc_mods::SETTINGS_FILE_NAME)
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn every_new_switch_is_in_the_catalog_and_on_by_default() {
    for id in NEW_IN_1_2_0 {
        let descriptor = mc_mods::catalog::find(id).unwrap_or_else(|| panic!("{id} is missing"));
        assert!(descriptor.default_enabled, "{id}");
        assert!(
            descriptor.options.is_empty() && descriptor.hud_elements.is_empty(),
            "{id} is a plain switch"
        );
        assert!(
            descriptor.description.starts_with("On: "),
            "{id} says what On does"
        );
        assert!(
            descriptor.description.contains("Off: "),
            "{id} says what Off does"
        );
        assert_eq!(
            mc_mods::menu_layout::default_on_note(descriptor),
            Some("On by default in Aero."),
            "{id}"
        );
    }
}

#[test]
fn a_fresh_setup_and_a_first_start_have_them_on() {
    let fresh = ModSettings::new();
    let (empty, report) = ModSettings::from_json_str("{}");
    assert!(report.warnings.is_empty(), "{report:?}");
    // No settings file at all: a first start.
    let folder = TempFolder::new("new-in-1-2-0-first-start");
    let (first_start, report) = ModSettings::load(&folder.settings_file());
    assert!(report.file_missing, "{report:?}");
    for id in NEW_IN_1_2_0 {
        assert!(fresh.enabled(id), "{id}: fresh");
        assert!(empty.enabled(id), "{id}: empty file");
        assert!(first_start.enabled(id), "{id}: first start");
    }
}

#[test]
fn a_file_1_1_4_saved_has_them_on() {
    // Saved the way every build saves, every mod it knew, but none of the 1.2.0 switches: the
    // shape of every 1.1.4 file. A few of its own switches are flipped, to see them load.
    let mut old = ModSettings::new().to_json();
    let mods = old["mods"]
        .as_object_mut()
        .expect("the file lists the mods");
    for id in NEW_IN_1_2_0 {
        assert!(mods.remove(id).is_some(), "today's save writes {id}");
    }
    mods.insert(
        "raw_input".to_owned(),
        serde_json::json!({ "enabled": true }),
    );
    mods.insert(
        "vignette".to_owned(),
        serde_json::json!({ "enabled": false }),
    );
    let (settings, report) = ModSettings::from_json_str(&old.to_string());
    assert!(report.warnings.is_empty(), "{report:?}");
    assert!(
        settings.enabled("raw_input"),
        "the file's own switches load"
    );
    assert!(
        !settings.enabled("vignette"),
        "a saved off of an older switch is kept"
    );
    for id in NEW_IN_1_2_0 {
        assert!(settings.enabled(id), "{id}");
    }

    // A short file, as a player who changed one switch somewhere has it.
    let text = r#"{"format":1,"mods":{"fps":{"enabled":true}}}"#;
    let (settings, report) = ModSettings::from_json_str(text);
    assert!(report.warnings.is_empty(), "{report:?}");
    assert!(settings.enabled("fps"));
    for id in NEW_IN_1_2_0 {
        assert!(settings.enabled(id), "{id}: short file");
    }
}

#[test]
fn a_saved_switch_is_kept() {
    for id in NEW_IN_1_2_0 {
        for saved in [false, true] {
            let folder = TempFolder::new(&format!("new-in-1-2-0-{id}-{saved}"));
            let mut settings = ModSettings::new();
            settings.set_enabled(id, saved);
            settings.save(&folder.settings_file()).expect("save");
            let text = std::fs::read_to_string(folder.settings_file()).expect("read back");
            let json: Value = serde_json::from_str(&text).expect("the file is JSON");
            assert_eq!(
                json["mods"][id]["enabled"],
                Value::Bool(saved),
                "the file holds the switch"
            );
            let (loaded, report) = ModSettings::load(&folder.settings_file());
            assert!(
                !report.file_missing && report.warnings.is_empty(),
                "{report:?}"
            );
            assert_eq!(loaded.enabled(id), saved, "{id}: saved {saved}");
            // Only that switch changed: the other new ones are still on.
            for other in NEW_IN_1_2_0.iter().filter(|other| **other != id) {
                assert!(loaded.enabled(other), "{id} saved {saved}: {other}");
            }
        }
    }
}

/// A file where a player had switched one of the three off has it on, and says so when saved.
#[test]
fn what_is_always_on_now_ignores_a_saved_off() {
    for id in BUILT_IN {
        let text = format!(r#"{{"format":1,"mods":{{"{id}":{{"enabled":false}}}}}}"#);
        let (settings, report) = ModSettings::from_json_str(&text);
        assert!(report.warnings.is_empty(), "{report:?}");
        assert!(settings.enabled(id), "{id}");
        assert_eq!(settings.to_json()["mods"][id]["enabled"], Value::Bool(true));
    }
}

/// Where the menu lists each one: with the settings a player would look through for it.
#[test]
fn each_new_switch_sits_where_a_player_looks_for_it() {
    use mc_mods::menu_layout::{category, home_category};
    let section = |id: &str| {
        let home = home_category(id).unwrap_or_else(|| panic!("{id} is not placed"));
        let section = home.section_of(id).expect("a section");
        (home.id, section.title)
    };
    assert_eq!(section("tps60_pvp"), ("pvp", "Feel"));
    assert_eq!(section("quick_respawn"), ("interface", "Inventory & menus"));
    for id in BUILT_IN {
        assert!(home_category(id).is_none(), "{id} is not in the menu");
    }
    // Quick Respawn follows Confirm Disconnect.
    let menus = category("interface")
        .expect("Interface")
        .section_of("smart_disconnect")
        .expect("Inventory & menus");
    let at = menus
        .mods
        .iter()
        .position(|id| *id == "smart_disconnect")
        .expect("listed");
    assert_eq!(menus.mods.get(at + 1), Some(&"quick_respawn"));
}
