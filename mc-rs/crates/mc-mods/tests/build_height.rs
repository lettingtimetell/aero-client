//! Build Height is back, under its old id. A settings file saved by the earlier Build Height mod
//! (or a setup profile holding it) loads with the same choices: on or off, Darkness, Custom
//! height and Highest block Y, with no warning and the other mods intact. The new settings start
//! at their defaults. The menu lists it, and search finds it by the words people use.
//!
//! `BUILD_HEIGHT_MODS_JSON=<path>` also checks a real file (a copy, never a file a client is
//! using): every value in it must come back out of `to_json()` unchanged.

use mc_mods::mods::build_height::{
    BOTTOM_LAYER, DARKEN, DARKNESS, HEIGHT, ID, MANUAL_HEIGHT, SHOW_COUNT,
};
use mc_mods::{catalog, menu_layout, ModSettings};
use serde_json::Value;

/// The `build_height` entry as the earlier mod saved it, every option set away from its default.
const OLD_ENTRY: &str = r#"{"enabled": true, "options": {"darkness": 75.0,
    "height": 110.0, "manual_height": true}}"#;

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

/// Load `text`: no warning, every value in it comes back out, and a second round trip is stable.
fn check_file(text: &str) -> (ModSettings, Value) {
    let input: Value = serde_json::from_str(text).expect("the test file is JSON");
    let (settings, report) = ModSettings::from_json_str(text);
    assert!(!report.corrupt && !report.file_missing, "{report:?}");
    assert!(
        report.warnings.is_empty(),
        "load warnings: {:?}",
        report.warnings
    );
    let output = settings.to_json();
    let mut problems = Vec::new();
    assert_contains(&input, &output, "$", &mut problems);
    assert!(problems.is_empty(), "values changed on load: {problems:#?}");
    let (again, report) = ModSettings::from_json_str(&settings.to_json_string());
    assert!(report.warnings.is_empty(), "{report:?}");
    assert_eq!(again.to_json(), output, "round trip changed the file");
    (settings, input)
}

#[test]
fn a_file_from_the_earlier_mod_keeps_its_choices() {
    let text = format!(
        r#"{{
            "format": 1,
            "pinned": ["zoom"],
            "mods": {{
                "fps": {{ "enabled": true }},
                "zoom": {{ "enabled": true, "options": {{ "key": 47 }} }},
                "build_height": {OLD_ENTRY},
                "tall_grass": {{ "enabled": true }}
            }}
        }}"#
    );
    let (settings, _) = check_file(&text);
    assert!(settings.index_of(ID).is_some(), "the mod is known again");
    assert!(settings.enabled(ID));
    assert_eq!(settings.f32(ID, DARKNESS), 75.0);
    assert_eq!(settings.f32(ID, HEIGHT), 110.0);
    assert!(settings.bool(ID, MANUAL_HEIGHT));
    // The new settings start at their defaults.
    assert!(settings.bool(ID, SHOW_COUNT));
    assert!(settings.bool(ID, DARKEN));
    assert!(!settings.bool(ID, BOTTOM_LAYER));
    for id in ["fps", "zoom", "tall_grass"] {
        assert!(settings.enabled(id), "{id} still on");
    }
    assert_eq!(settings.key("zoom", "key"), 47);
    // It is on, so the mod it is a part of is.
    assert!(settings.enabled("bed_wars"));
}

/// A pin on it pins the mod it is a part of now.
#[test]
fn a_pin_on_the_earlier_mod_pins_bed_wars() {
    let text = r#"{"format": 1, "pinned": ["zoom", "build_height"], "mods": {}}"#;
    let (settings, report) = ModSettings::from_json_str(text);
    assert!(report.warnings.is_empty(), "{report:?}");
    assert_eq!(settings.pinned_ids(), ["zoom", "bed_wars"]);
}

/// The shape of a typical saved entry: on, Darkness 50, Highest block Y 95, Custom height off.
#[test]
fn a_typical_saved_entry_reads_back() {
    let text = r#"{"format": 1, "mods": {"build_height": {"enabled": true, "options":
        {"darkness": 50.0, "height": 95.0, "manual_height": false}}}}"#;
    let (settings, _) = check_file(text);
    assert!(settings.enabled(ID));
    assert_eq!(settings.f32(ID, DARKNESS), 50.0);
    assert_eq!(settings.f32(ID, HEIGHT), 95.0);
    assert!(!settings.bool(ID, MANUAL_HEIGHT));
}

/// The same entry in a setup profile applies in full.
#[test]
fn a_profile_with_the_earlier_mod_applies() {
    let profile = format!(
        r#"{{"profile": {{"name": "Old setup", "saved": 1762990000}}, "format": 1,
            "mods": {{"fps": {{"enabled": true}}, "build_height": {OLD_ENTRY}}}}}"#
    );
    let (setup, report) = ModSettings::from_json_str(&profile);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    let mut store = ModSettings::new();
    assert!(!store.enabled(ID));
    assert!(store.apply_setup(&setup), "the profile changes something");
    assert!(store.enabled("fps") && store.enabled(ID));
    assert_eq!(store.f32(ID, HEIGHT), 110.0);
    assert!(store.setup_eq(&setup), "applied in full");
}

/// The menu lists Bed Wars under HUD, with both readouts in it, and search finds it by the words
/// people use for either.
#[test]
fn the_menu_lists_and_finds_bed_wars() {
    let group = mc_mods::groups::group("bed_wars").expect("the mod");
    let parts: Vec<_> = group.parts.iter().map(|part| part.id).collect();
    assert_eq!(parts, ["bedwars_resources", ID]);
    let home = menu_layout::home_category("bed_wars").expect("placed");
    assert_eq!(home.id, "hud");
    for id in parts {
        assert!(catalog::find(id).is_some(), "{id}");
        assert!(menu_layout::home_category(id).is_none(), "{id}: a part");
        let meta = menu_layout::meta(id).expect("a summary");
        assert!(meta.keywords.contains(&"bedwars"), "{id}");
    }
    let words = menu_layout::meta(ID).expect("a summary").keywords;
    for word in ["height limit", "build height", "pillar"] {
        assert!(words.contains(&word), "{word}");
    }
}

#[test]
fn a_real_settings_file_copy_loads_with_the_same_values() {
    let Some(path) = std::env::var_os("BUILD_HEIGHT_MODS_JSON") else {
        eprintln!("SKIP: BUILD_HEIGHT_MODS_JSON unset");
        return;
    };
    let text = std::fs::read_to_string(&path).expect("readable copy");
    let (settings, input) = check_file(&text);
    let mods = input["mods"].as_object().expect("mods object");
    let mut enabled = 0;
    let mut values = 0;
    for (id, entry) in mods {
        if settings.index_of(id).is_none() {
            continue;
        }
        if entry["enabled"].as_bool() == Some(true) {
            assert!(settings.enabled(id), "{id} still on");
            enabled += 1;
        }
        values += entry
            .get("options")
            .and_then(Value::as_object)
            .map_or(0, serde_json::Map::len);
    }
    eprintln!(
        "loaded the copy: {} mods in the file ({enabled} known ones on), {values} option values \
         intact; build_height on: {}, darkness {}, height {}, custom height {}",
        mods.len(),
        settings.enabled(ID),
        settings.f32(ID, DARKNESS),
        settings.f32(ID, HEIGHT),
        settings.bool(ID, MANUAL_HEIGHT)
    );
}
