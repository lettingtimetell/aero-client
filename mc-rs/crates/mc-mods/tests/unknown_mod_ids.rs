//! A settings file (or a setup profile) can name a mod this build does not have: one removed
//! since, or one from a newer build. It must still load: no warning, nothing corrupt, every other
//! mod's values intact, the unknown entry and a pin of it kept verbatim (the store writes unknown
//! mods back, so a build that has the mod finds its settings again), and nothing of it in the
//! catalog, the menu or its search.
//!
//! The id below is made up and must never become a real mod's id.

use mc_mods::{catalog, menu_layout, menu_rules, ModSettings};
use serde_json::Value;

const ID: &str = "retired_test_mod";

/// The entry as an older build would have saved it, with every kind of value.
const ENTRY: &str = r##"{"enabled": true, "options": {"darkness": 75.0,
    "height": 110.0, "manual_height": true, "mode": "Fancy", "color": "#FF00FF00"}}"##;

/// Every key under `input` is in `output` with an equal value (numbers to f32 precision: the
/// store keeps sliders as `f32`). `path` names the spot for the failure message.
fn assert_contains(input: &Value, output: &Value, path: &str, problems: &mut Vec<String>) {
    match (input, output) {
        (Value::Object(want), Value::Object(have)) => {
            for (key, value) in want {
                let at = format!("{path}.{key}");
                match have.get(key) {
                    Some(found) => assert_contains(value, found, &at, problems),
                    None => problems.push(format!("{at}: missing after load")),
                }
            }
        }
        (Value::Number(want), Value::Number(have)) => {
            let (want, have) = (want.as_f64().unwrap(), have.as_f64().unwrap());
            if (want - have).abs() > 1e-5 * want.abs().max(1.0) {
                problems.push(format!("{path}: {want} became {have}"));
            }
        }
        (want, have) if want == have => {}
        (want, have) => problems.push(format!("{path}: {want} became {have}")),
    }
}

#[test]
fn a_file_with_an_unknown_mod_loads_everything_else() {
    let text = format!(
        r#"{{
            "format": 1,
            "pinned": ["zoom", "{ID}"],
            "mods": {{
                "fps": {{ "enabled": true }},
                "block_overlay": {{ "enabled": true }},
                "zoom": {{ "enabled": true, "options": {{ "key": 47 }} }},
                "{ID}": {ENTRY},
                "tall_grass": {{ "enabled": true }}
            }}
        }}"#
    );
    let input: Value = serde_json::from_str(&text).expect("the test file is JSON");
    let (settings, report) = ModSettings::from_json_str(&text);
    assert!(!report.corrupt && !report.file_missing, "{report:?}");
    assert!(
        report.warnings.is_empty(),
        "load warnings: {:?}",
        report.warnings
    );
    assert!(settings.index_of(ID).is_none(), "the mod is unknown");
    assert!(!settings.enabled(ID), "an unknown id reads as off");
    for id in ["fps", "block_overlay", "zoom", "tall_grass"] {
        assert!(settings.enabled(id), "{id} still on");
    }
    assert_eq!(
        settings.key("zoom", "key"),
        47,
        "an option next to the unknown mod was read"
    );
    let output = settings.to_json();
    let mut problems = Vec::new();
    assert_contains(&input, &output, "$", &mut problems);
    assert!(problems.is_empty(), "values changed on load: {problems:#?}");
    // The unknown entry is written back exactly as it was read.
    assert_eq!(output["mods"][ID], input["mods"][ID]);
    // And a second save/load round trip is stable.
    let (again, report) = ModSettings::from_json_str(&settings.to_json_string());
    assert!(report.warnings.is_empty(), "{report:?}");
    assert_eq!(again.to_json(), output, "round trip changed the file");
    // The pin is kept for the round trip but names no mod: My setup shows only zoom.
    assert_eq!(settings.pinned_ids(), ["zoom", ID]);
    let pinned: Vec<_> = (0..settings.catalog().len())
        .filter(|&index| settings.pinned_at(index))
        .map(|index| settings.catalog()[index].id)
        .collect();
    assert_eq!(pinned, ["zoom"]);
}

/// The same entry in a setup profile (the settings file's format): loading the profile applies
/// every known mod and leaves the unknown one alone.
#[test]
fn a_profile_with_an_unknown_mod_applies_cleanly() {
    let profile = format!(
        r#"{{"profile": {{"name": "Old setup", "saved": 1762990000}}, "format": 1,
            "mods": {{"fps": {{"enabled": true}}, "{ID}": {ENTRY}}}}}"#
    );
    let (setup, report) = ModSettings::from_json_str(&profile);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    let mut store = ModSettings::new();
    assert!(!store.enabled("fps"));
    assert!(store.apply_setup(&setup), "the profile changes something");
    assert!(store.enabled("fps"));
    assert!(store.index_of(ID).is_none());
    assert!(store.setup_eq(&setup), "applied in full");
}

/// The made-up id is in none of the catalog, the menu's placement, summaries or rules.
#[test]
fn the_catalog_and_menu_do_not_know_it() {
    assert!(catalog::find(ID).is_none());
    assert!(menu_layout::meta(ID).is_none());
    assert!(menu_layout::home_category(ID).is_none());
    assert!(menu_rules::RULES.iter().all(|rule| rule.mod_id != ID));
    assert!(menu_rules::GROUPS.iter().all(|group| group.mod_id != ID));
    assert!(menu_layout::OPTION_KEYWORDS
        .iter()
        .all(|(mod_id, _, _)| *mod_id != ID));
}
