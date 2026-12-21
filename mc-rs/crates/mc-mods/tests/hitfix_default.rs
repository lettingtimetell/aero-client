//! HitFix (`hitfix`) starts on, an exception to the rule that a mod starts off: a fresh setup,
//! a first start (no settings file) and a file an earlier build saved, which has no entry for
//! it (every 1.2.0 file), all have it on. A saved switch is kept: every save writes every mod's
//! switch, so a player who turned it off keeps it off.

use mc_mods::ModSettings;
use serde_json::Value;

const ID: &str = "hitfix";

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
fn hitfix_is_a_plain_switch_on_by_default() {
    let descriptor = mc_mods::catalog::find(ID).expect("in the catalog");
    assert_eq!(descriptor.name, "HitFix");
    assert!(descriptor.default_enabled);
    assert!(
        descriptor.options.is_empty() && descriptor.hud_elements.is_empty(),
        "a plain switch"
    );
    assert!(
        descriptor.description.starts_with("On: "),
        "says what On does"
    );
    assert!(
        descriptor.description.contains("Off: "),
        "says what Off does"
    );
    assert!(
        descriptor.description.contains("1.7.10"),
        "says which mode it changes"
    );
    assert_eq!(
        mc_mods::menu_layout::default_on_note(descriptor),
        Some("On by default in Aero.")
    );
}

#[test]
fn a_fresh_setup_and_a_first_start_have_it_on() {
    let fresh = ModSettings::new();
    let (empty, report) = ModSettings::from_json_str("{}");
    assert!(report.warnings.is_empty(), "{report:?}");
    let folder = TempFolder::new("hitfix-first-start");
    let (first_start, report) = ModSettings::load(&folder.settings_file());
    assert!(report.file_missing, "{report:?}");
    assert!(fresh.enabled(ID), "fresh");
    assert!(empty.enabled(ID), "empty file");
    assert!(first_start.enabled(ID), "first start");
}

#[test]
fn a_file_1_2_0_saved_has_it_on() {
    // Saved the way every build saves, every mod it knew, but no HitFix: the shape of every
    // 1.2.0 file. One of its own switches is flipped, to see it load.
    let mut old = ModSettings::new().to_json();
    let mods = old["mods"]
        .as_object_mut()
        .expect("the file lists the mods");
    assert!(mods.remove(ID).is_some(), "today's save writes it");
    mods.insert(
        "tps60_pvp".to_owned(),
        serde_json::json!({ "enabled": false }),
    );
    let (settings, report) = ModSettings::from_json_str(&old.to_string());
    assert!(report.warnings.is_empty(), "{report:?}");
    assert!(
        !settings.enabled("tps60_pvp"),
        "the file's own switches load"
    );
    assert!(settings.enabled(ID));

    // A short file, as a player who changed one switch somewhere has it.
    let text = r#"{"format":1,"mods":{"fps":{"enabled":true}}}"#;
    let (settings, report) = ModSettings::from_json_str(text);
    assert!(report.warnings.is_empty(), "{report:?}");
    assert!(settings.enabled(ID), "short file");
}

#[test]
fn a_saved_switch_is_kept() {
    for saved in [false, true] {
        let folder = TempFolder::new(&format!("hitfix-saved-{saved}"));
        let mut settings = ModSettings::new();
        settings.set_enabled(ID, saved);
        settings.save(&folder.settings_file()).expect("save");
        let text = std::fs::read_to_string(folder.settings_file()).expect("read back");
        let json: Value = serde_json::from_str(&text).expect("the file is JSON");
        assert_eq!(
            json["mods"][ID]["enabled"],
            Value::Bool(saved),
            "the file holds it"
        );
        let (loaded, report) = ModSettings::load(&folder.settings_file());
        assert!(
            !report.file_missing && report.warnings.is_empty(),
            "{report:?}"
        );
        assert_eq!(loaded.enabled(ID), saved, "saved {saved}");
    }
}

/// The menu lists it in PvP > Feel, after 60 TPS PvP Mode, and a search for what it fixes finds
/// it.
#[test]
fn hitfix_sits_with_the_pvp_feel_switches() {
    use mc_mods::menu_layout::home_category;
    let home = home_category(ID).expect("placed");
    assert_eq!(home.id, "pvp");
    let section = home.section_of(ID).expect("a section");
    assert_eq!(section.title, "Feel");
    let at = section
        .mods
        .iter()
        .position(|id| *id == "tps60_pvp")
        .expect("60 TPS PvP Mode is listed");
    assert_eq!(section.mods.get(at + 1), Some(&ID));
}
