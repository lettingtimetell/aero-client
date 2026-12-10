//! Raw Mouse Input (`raw_input`) starts off in a fresh setup: mouse look follows the Windows
//! pointer, as in vanilla 1.8.9 and 1.7.10. Earlier builds started it on, and a saved settings
//! file keeps the switch it was saved with: every save writes every mod's switch, so a player who
//! had it on, by choice or as the old default, keeps it on. Only a first start (no file) or a
//! file without the mod's entry takes the new default.

use mc_mods::ModSettings;
use serde_json::Value;

const ID: &str = "raw_input";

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
fn a_fresh_setup_starts_with_raw_mouse_input_off() {
    assert!(!ModSettings::new().enabled(ID));
    let (settings, report) = ModSettings::from_json_str("{}");
    assert!(report.warnings.is_empty(), "{report:?}");
    assert!(!settings.enabled(ID));
    // No settings file at all: a first start.
    let folder = TempFolder::new("raw-input-first-start");
    let (settings, report) = ModSettings::load(&folder.settings_file());
    assert!(report.file_missing, "{report:?}");
    assert!(!settings.enabled(ID));
}

#[test]
fn a_saved_switch_is_kept() {
    for saved in [false, true] {
        // Saved the way every build saves: the whole store, every mod's switch.
        let folder = TempFolder::new(&format!("raw-input-saved-{saved}"));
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

        // A file holding only this entry, as another build may write it.
        let text = format!(r#"{{"format":1,"mods":{{"{ID}":{{"enabled":{saved}}}}}}}"#);
        let (settings, report) = ModSettings::from_json_str(&text);
        assert!(report.warnings.is_empty(), "{report:?}");
        assert_eq!(settings.enabled(ID), saved, "saved {saved}");
    }
}

#[test]
fn every_save_writes_the_switch_so_on_survives_a_round_trip() {
    assert_eq!(
        ModSettings::new().to_json()["mods"][ID]["enabled"],
        Value::Bool(false),
        "written even at its default"
    );
    let mut settings = ModSettings::new();
    settings.set_enabled(ID, true);
    let (loaded, report) = ModSettings::from_json_str(&settings.to_json_string());
    assert!(report.warnings.is_empty(), "{report:?}");
    assert!(loaded.enabled(ID));
}

#[test]
fn a_file_without_the_entry_takes_the_new_default() {
    let text = r#"{"format":1,"mods":{"fps":{"enabled":true}}}"#;
    let (settings, report) = ModSettings::from_json_str(text);
    assert!(report.warnings.is_empty(), "{report:?}");
    assert!(settings.enabled("fps"), "the file's own switches load");
    assert!(!settings.enabled(ID));
}
