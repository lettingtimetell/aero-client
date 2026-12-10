//! Aim Delay Fix (`aim_delay_fix`) starts on, an exception to the rule that a mod starts off.
//! A fresh setup, a first start (no settings file) and a file an
//! earlier build saved, which has no entry for the mod, all have it on. A saved switch is kept:
//! every save writes every mod's switch, so a player who turned it off keeps it off.

use mc_mods::ModSettings;
use serde_json::Value;

const ID: &str = "aim_delay_fix";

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
fn a_fresh_setup_and_a_first_start_have_it_on() {
    assert!(ModSettings::new().enabled(ID));
    let (settings, report) = ModSettings::from_json_str("{}");
    assert!(report.warnings.is_empty(), "{report:?}");
    assert!(settings.enabled(ID));
    // No settings file at all: a first start.
    let folder = TempFolder::new("aim-delay-first-start");
    let (settings, report) = ModSettings::load(&folder.settings_file());
    assert!(report.file_missing, "{report:?}");
    assert!(settings.enabled(ID));
}

#[test]
fn a_file_an_earlier_build_saved_has_it_on() {
    // Saved the way every build saves, every mod it knew, but without this one.
    let mut old = ModSettings::new().to_json();
    let mods = old["mods"]
        .as_object_mut()
        .expect("the file lists the mods");
    assert!(mods.remove(ID).is_some(), "today's save writes the entry");
    mods.insert(
        "raw_input".to_owned(),
        serde_json::json!({ "enabled": true }),
    );
    let (settings, report) = ModSettings::from_json_str(&old.to_string());
    assert!(report.warnings.is_empty(), "{report:?}");
    assert!(
        settings.enabled("raw_input"),
        "the file's own switches load"
    );
    assert!(settings.enabled(ID));

    // A short file, as a player who changed one switch somewhere has it.
    let text = r#"{"format":1,"mods":{"fps":{"enabled":true}}}"#;
    let (settings, report) = ModSettings::from_json_str(text);
    assert!(report.warnings.is_empty(), "{report:?}");
    assert!(settings.enabled("fps"));
    assert!(settings.enabled(ID));
}

#[test]
fn a_saved_switch_is_kept() {
    for saved in [false, true] {
        let folder = TempFolder::new(&format!("aim-delay-saved-{saved}"));
        let mut settings = ModSettings::new();
        settings.set_enabled(ID, saved);
        settings.save(&folder.settings_file()).expect("save");
        let text = std::fs::read_to_string(folder.settings_file()).expect("read back");
        let json: Value = serde_json::from_str(&text).expect("the file is JSON");
        assert_eq!(
            json["mods"][ID]["enabled"],
            Value::Bool(saved),
            "the file holds the switch"
        );
        let (loaded, report) = ModSettings::load(&folder.settings_file());
        assert!(
            !report.file_missing && report.warnings.is_empty(),
            "{report:?}"
        );
        assert_eq!(loaded.enabled(ID), saved, "saved {saved}");
    }
}
