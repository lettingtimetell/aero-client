//! Mods made of parts ([`mc_mods::groups`]): how their switches go together, and that every
//! settings file and profile keeps what the player had.

use mc_mods::catalog;
use mc_mods::groups::{self, GroupKind};
use mc_mods::mods::chat::HIDE_KEY;
use mc_mods::{ModSettings, OptionValue};
use serde_json::{json, Value};

fn load(json: Value) -> ModSettings {
    let (settings, report) = ModSettings::from_json_str(&json.to_string());
    assert!(!report.corrupt && report.warnings.is_empty(), "{report:?}");
    settings
}

fn reload(settings: &ModSettings) -> ModSettings {
    load(settings.to_json())
}

fn index(id: &str) -> usize {
    catalog::index_of(id).unwrap_or_else(|| panic!("{id}"))
}

/// The parts of `group` that are at work.
fn at_work(settings: &ModSettings, group: &str) -> Vec<&'static str> {
    let group = groups::group(group).expect("a group");
    let parts = group.parts.iter().map(|part| part.id);
    parts.filter(|id| settings.enabled(id)).collect()
}

const QUALITY: [&str; 3] = [
    "anti_aliasing",
    "anisotropic_filtering",
    "ambient_occlusion",
];

/// Out of the box every group is off, and its parts do what they always did out of the box.
#[test]
fn a_fresh_install_plays_as_before() {
    let settings = ModSettings::new();
    for group in groups::GROUPS {
        assert!(!settings.enabled(group.id), "{}", group.id);
        for part in group.parts {
            assert_eq!(settings.enabled(part.id), part.rest, "{}", part.id);
        }
        assert!(!settings.changed_at(index(group.id)), "{}", group.id);
    }
}

/// The first time a group is turned on, it does something at once; after that it goes back to
/// what was picked.
#[test]
fn turning_a_group_on_and_off_keeps_what_was_picked() {
    let mut settings = ModSettings::new();
    assert!(settings.set_enabled("image_quality", true));
    assert_eq!(at_work(&settings, "image_quality"), QUALITY);
    settings.set_enabled("ambient_occlusion", false);
    assert!(settings.enabled("image_quality"), "two are still on");
    // Off: nothing is at work, and the switches stay where they were.
    assert!(settings.set_enabled("image_quality", false));
    assert!(at_work(&settings, "image_quality").is_empty());
    assert!(settings.switch_at(index("anti_aliasing")));
    assert!(!settings.switch_at(index("ambient_occlusion")));
    // Also in the file: what is in force under each part, what was picked under the group.
    let json = settings.to_json();
    for id in QUALITY {
        assert_eq!(json["mods"][id]["enabled"], Value::Bool(false), "{id}");
    }
    let kept = json!({ "anti_aliasing": true, "anisotropic_filtering": true });
    assert_eq!(json["mods"]["image_quality"]["parts"], kept);
    let mut settings = reload(&settings);
    assert_eq!(settings.to_json(), json, "a second save is the same");
    assert!(at_work(&settings, "image_quality").is_empty());
    assert!(settings.set_enabled("image_quality", true));
    assert_eq!(at_work(&settings, "image_quality"), QUALITY[..2]);
    let json = settings.to_json();
    assert!(json["mods"]["image_quality"].get("parts").is_none());
}

/// The switch in the list always says whether the group does anything.
#[test]
fn a_part_turns_its_group_on_and_the_last_one_off_turns_it_off() {
    let mut settings = ModSettings::new();
    assert!(settings.set_enabled("auto_gg", true));
    assert!(settings.enabled("chat_messages"));
    assert_eq!(at_work(&settings, "chat_messages"), ["auto_gg"]);
    assert!(settings.set_enabled("auto_gg", false));
    assert!(!settings.enabled("chat_messages"));
    // Nothing is left of it, so turning the group on starts it afresh.
    settings.set_enabled("chat_messages", true);
    assert_eq!(
        at_work(&settings, "chat_messages"),
        ["chat_macros", "auto_gg"]
    );
    // While the group is off its parts are: turning one off is no change, and turning one on turns
    // on that one alone.
    settings.set_enabled("chat_messages", false);
    assert!(!settings.set_enabled("auto_gg", false), "off already");
    assert!(settings.set_enabled("auto_gg", true));
    assert_eq!(at_work(&settings, "chat_messages"), ["auto_gg"]);
    assert!(!settings.set_enabled("auto_gg", true), "on already");
}

/// Shaders: one pack at a time.
#[test]
fn shaders_have_one_pack_at_a_time() {
    let mut settings = ModSettings::new();
    let shaders = index("shaders");
    assert_eq!(settings.picked_at(shaders), None);
    settings.set_enabled("shaders", true);
    assert_eq!(at_work(&settings, "shaders"), ["shaders_classic"]);
    settings.set_enabled("shaders_raytraced", true);
    assert_eq!(at_work(&settings, "shaders"), ["shaders_raytraced"]);
    // Off keeps the pick, whichever switch it was.
    settings.set_enabled("shaders_raytraced", false);
    assert!(!settings.enabled("shaders") && at_work(&settings, "shaders").is_empty());
    assert_eq!(
        settings.picked_at(shaders),
        Some(index("shaders_raytraced"))
    );
    let mut settings = reload(&settings);
    assert_eq!(
        settings.picked_at(shaders),
        Some(index("shaders_raytraced"))
    );
    settings.set_enabled("shaders", true);
    assert_eq!(at_work(&settings, "shaders"), ["shaders_raytraced"]);
    // Turning off a pack that is not the one on changes nothing.
    assert!(!settings.set_enabled("shaders_dreamy", false));
    assert!(settings.enabled("shaders_raytraced"));
    // A file with several on (edited by hand) has the first.
    let settings = load(json!({ "format": 1, "mods": {
        "shaders_dreamy": { "enabled": true }, "shaders_raytraced": { "enabled": true } } }));
    assert_eq!(at_work(&settings, "shaders"), ["shaders_dreamy"]);
}

/// Sky off is the vanilla sky, whatever is picked inside; the vanilla sky's own settings turn the
/// group on when they change it.
#[test]
fn the_vanilla_sky_is_there_while_sky_is_off() {
    let mut settings = ModSettings::new();
    assert_eq!(at_work(&settings, "skies"), ["sky"]);
    let stars = || ("sky", mc_mods::mods::sky::STARS);
    let (sky, option) = stars();
    assert!(settings.bool(sky, option));
    settings.set_value(sky, option, OptionValue::Bool(false));
    assert!(settings.enabled("skies"), "no stars is not the vanilla sky");
    assert!(!settings.bool(sky, option));
    // Off: the stars are back; the choice waits.
    settings.set_enabled("skies", false);
    assert!(settings.enabled("sky") && settings.bool(sky, option));
    let mut settings = reload(&settings);
    assert!(!settings.enabled("skies"), "off stays off");
    assert!(settings.bool(sky, option));
    settings.set_enabled("skies", true);
    assert!(!settings.bool(sky, option));
    assert_eq!(
        at_work(&settings, "skies"),
        ["sky"],
        "only what was changed"
    );
    // Back to the game's own sky by hand: nothing is left to do.
    settings.set_value(sky, option, OptionValue::Bool(true));
    assert!(!settings.enabled("skies"));
    // No vanilla sky at all.
    settings.set_enabled("sky", false);
    assert!(settings.enabled("skies") && !settings.enabled("sky"));
    settings.set_enabled("skies", false);
    assert!(settings.enabled("sky"), "off is the vanilla sky");
    settings.set_enabled("skies", true);
    assert!(!settings.enabled("sky"));
}

/// The held item's name is vanilla's; hiding it is a change of the Vanilla HUD.
#[test]
fn hiding_the_item_name_is_kept_and_undone_by_the_group() {
    let settings = load(json!({ "format": 1, "mods": {
        "held_item_name": { "enabled": false } } }));
    assert!(settings.enabled("vanilla_hud"));
    assert!(!settings.enabled("held_item_name"));
    let mut settings = reload(&settings);
    assert!(settings.set_enabled("vanilla_hud", false));
    assert!(settings.enabled("held_item_name"));
    let mut settings = reload(&settings);
    settings.set_enabled("vanilla_hud", true);
    assert_eq!(at_work(&settings, "vanilla_hud"), [""; 0]);
}

/// A file from before the groups: everything plays exactly as it did, for every mod that is a part
/// now, on or off.
#[test]
fn an_older_file_plays_as_it_did() {
    for group in groups::GROUPS {
        for part in group.parts {
            for on in [false, true] {
                let settings = load(json!({ "format": 1, "mods": {
                    part.id: { "enabled": on } } }));
                assert_eq!(settings.enabled(part.id), on, "{}", part.id);
                assert_eq!(settings.enabled(group.id), on != part.rest, "{}", part.id);
                for other in group.parts.iter().filter(|other| other.id != part.id) {
                    assert_eq!(settings.enabled(other.id), other.rest, "{}", other.id);
                }
                // And it reads the same in a build from before the groups: each mod's own entry
                // says what it does.
                let mut json = settings.to_json();
                assert_eq!(json["mods"][part.id]["enabled"], Value::Bool(on));
                json["mods"].as_object_mut().unwrap().remove(group.id);
                assert_eq!(load(json).enabled(part.id), on);
            }
        }
    }
}

/// A file that went through an older build, which keeps the group's entry as it was and changes
/// only the parts': the parts count.
#[test]
fn what_an_older_build_changed_since_counts() {
    let mut settings = ModSettings::new();
    settings.set_enabled("image_quality", true);
    let mut json = settings.to_json();
    for id in QUALITY {
        json["mods"][id]["enabled"] = Value::Bool(false);
    }
    assert!(!load(json).enabled("image_quality"));
    settings.set_enabled("image_quality", false);
    let mut json = settings.to_json();
    json["mods"]["anti_aliasing"]["enabled"] = Value::Bool(true);
    let settings = load(json);
    assert!(settings.enabled("image_quality"));
    assert_eq!(at_work(&settings, "image_quality"), ["anti_aliasing"]);
}

/// A damaged group entry costs nothing but itself.
#[test]
fn a_damaged_group_entry_is_ignored() {
    for entry in [
        json!(null),
        json!(7),
        json!({ "enabled": "?", "parts": 3 }),
        json!({ "enabled": false, "parts": { "anti_aliasing": [], "zoom": true, "?": 1 } }),
    ] {
        let text = json!({ "format": 1, "mods": {
            "image_quality": entry, "zoom": { "enabled": false }, "fps": { "enabled": true } } });
        let (settings, report) = ModSettings::from_json_str(&text.to_string());
        assert!(!report.corrupt, "{text}");
        assert!(
            settings.enabled("fps") && !settings.enabled("zoom"),
            "{text}"
        );
        assert!(at_work(&settings, "image_quality").is_empty(), "{text}");
    }
}

/// Pins, "My setup" and "Reset to defaults" see the group.
#[test]
fn pins_changes_and_resets_are_the_groups() {
    let mut settings = load(json!({ "format": 1,
        "pinned": ["shaders_dreamy", "zoom", "shaders_classic", "toggle_chat"], "mods": {} }));
    assert_eq!(settings.pinned_ids(), ["shaders", "zoom", "chat"]);
    let quality = index("image_quality");
    assert!(settings.options_are_default_at(quality) && !settings.changed_at(quality));
    let changed = OptionValue::Choice(0);
    assert!(settings.set_value("ambient_occlusion", "quality", changed));
    assert!(!settings.options_are_default_at(quality) && settings.changed_at(quality));
    assert!(
        !settings.changed_at(index("ambient_occlusion")),
        "not listed"
    );
    assert!(settings.reset_options_at(quality));
    assert!(settings.options_are_default_at(quality) && !settings.changed_at(quality));
    assert!(!settings.reset_options_at(quality), "nothing left to reset");
}

/// What a profile would change is told by the names in the menu, and applying it gives all of it.
#[test]
fn a_profile_changes_groups() {
    let mut setup = ModSettings::new();
    setup.set_enabled("shaders_underwater", true);
    setup.set_enabled("titles", true);
    setup.set_enabled("vanilla_hud", false);
    let mut settings = ModSettings::new();
    settings.set_built_in("xp_orb_fix", false);
    let diff = settings.setup_diff(&setup);
    assert_eq!(diff.turns_on, [index("shaders")]);
    assert!(diff.turns_off.is_empty());
    assert_eq!(diff.settings, {
        let mut both = [index("shaders"), index("vanilla_hud")];
        both.sort_unstable();
        both
    });
    assert!(settings.apply_setup(&setup));
    assert!(settings.setup_eq(&setup));
    assert_eq!(at_work(&settings, "shaders"), ["shaders_underwater"]);
    settings.set_enabled("vanilla_hud", true);
    assert_eq!(
        at_work(&settings, "vanilla_hud"),
        ["titles", "held_item_name"]
    );
}

/// Every group and part comes back from a save as it was, on, off and off with its group.
#[test]
fn every_state_survives_a_save() {
    for group in groups::GROUPS {
        for part in group.parts {
            for (part_on, group_on) in [(true, true), (true, false), (false, true)] {
                let mut settings = ModSettings::new();
                settings.set_enabled(group.id, true);
                settings.set_enabled(part.id, part_on);
                settings.set_enabled(group.id, group_on);
                let again = reload(&settings);
                for id in group.parts.iter().map(|part| part.id).chain([group.id]) {
                    let i = index(id);
                    assert_eq!(again.enabled_at(i), settings.enabled_at(i), "{id}");
                    assert_eq!(again.switch_at(i), settings.switch_at(i), "{id}");
                }
                if group.kind == GroupKind::OneOf {
                    assert!(at_work(&settings, group.id).len() <= 1);
                }
            }
        }
    }
}

/// Toggle Chat's key is Chat's "Hide/show key" now, and works as before.
#[test]
fn the_toggle_chat_key_moves_to_chat() {
    let old = |on: bool, key: i32| {
        json!({ "format": 1, "mods": {
            "toggle_chat": { "enabled": on, "options": { "key": key } } } })
    };
    let settings = load(old(true, 35));
    assert_eq!(settings.key("chat", HIDE_KEY), 35);
    assert!(!settings.enabled("chat"), "the key needs no switch");
    assert!(settings.index_of("toggle_chat").is_none());
    // A second save and load keeps it, and a key taken away stays away.
    let mut settings = reload(&settings);
    assert_eq!(settings.key("chat", HIDE_KEY), 35);
    settings.set_value("chat", HIDE_KEY, OptionValue::Key(0));
    assert_eq!(reload(&settings).key("chat", HIDE_KEY), 0);
    // With the old mod off the key did nothing, so it does nothing now.
    assert_eq!(load(old(false, 35)).key("chat", HIDE_KEY), 0);
    assert_eq!(load(old(true, 0)).key("chat", HIDE_KEY), 0);
}
