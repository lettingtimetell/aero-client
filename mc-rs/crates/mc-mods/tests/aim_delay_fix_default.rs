//! Aim Delay Fix (`aim_delay_fix`) is always on: in a fresh setup, on a first start (no settings
//! file), in a file from before it existed, and in a file that says it is off (a build where it
//! was a mod with a switch wrote that).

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
fn a_file_with_it_off_has_it_on() {
    let text = r#"{"format":1,"mods":{"aim_delay_fix":{"enabled":false}}}"#;
    let (mut settings, report) = ModSettings::from_json_str(text);
    assert!(report.warnings.is_empty(), "{report:?}");
    assert!(settings.enabled(ID));
    assert!(!settings.set_enabled(ID, false), "no switch turns it off");
    assert!(settings.enabled(ID));
    // The next save says on.
    assert_eq!(settings.to_json()["mods"][ID]["enabled"], Value::Bool(true));
}

/// The tests that compare the client with the unmodified game switch it off; that is not kept.
#[test]
fn a_test_can_switch_it_off_for_itself() {
    let mut settings = ModSettings::new();
    settings.set_built_in(ID, false);
    assert!(!settings.enabled(ID));
    let (again, _) = ModSettings::from_json_str(&settings.to_json_string());
    assert!(again.enabled(ID));
    settings.set_built_in("zoom", true);
    assert!(!settings.enabled("zoom"), "only what is built in");
}
