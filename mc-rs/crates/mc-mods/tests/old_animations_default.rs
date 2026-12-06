//! 1.7 Animations (`old_animations`) starts on in a fresh setup, and a saved settings file keeps
//! the switch it was saved with: an explicit "off" stays off. Every save writes every mod's
//! switch, so only a file without the mod's entry, or an entry without `enabled`, takes the new
//! default.

use mc_mods::ModSettings;
use serde_json::Value;

const ID: &str = "old_animations";

#[test]
fn a_fresh_setup_starts_with_1_7_animations_on() {
    assert!(ModSettings::new().enabled(ID));
    let (settings, report) = ModSettings::from_json_str("{}");
    assert!(report.warnings.is_empty(), "{report:?}");
    assert!(settings.enabled(ID));
}

#[test]
fn a_saved_switch_is_kept() {
    for saved in [false, true] {
        let text = format!(r#"{{"format":1,"mods":{{"{ID}":{{"enabled":{saved}}}}}}}"#);
        let (settings, report) = ModSettings::from_json_str(&text);
        assert!(report.warnings.is_empty(), "{report:?}");
        assert_eq!(settings.enabled(ID), saved, "saved {saved}");
    }
}

#[test]
fn every_save_writes_the_switch_so_off_survives_a_round_trip() {
    assert_eq!(
        ModSettings::new().to_json()["mods"][ID]["enabled"],
        Value::Bool(true),
        "written even at its default"
    );
    let mut settings = ModSettings::new();
    settings.set_enabled(ID, false);
    let (loaded, report) = ModSettings::from_json_str(&settings.to_json_string());
    assert!(report.warnings.is_empty(), "{report:?}");
    assert!(!loaded.enabled(ID));
}

#[test]
fn an_entry_without_a_switch_takes_the_new_default_and_keeps_its_options() {
    let text = format!(r#"{{"format":1,"mods":{{"{ID}":{{"options":{{"bow":false}}}}}}}}"#);
    let (settings, report) = ModSettings::from_json_str(&text);
    assert!(report.warnings.is_empty(), "{report:?}");
    assert!(settings.enabled(ID));
    assert!(!settings.bool(ID, "bow"));
    assert!(
        settings.bool(ID, "blockhit"),
        "the other options keep theirs"
    );
}
