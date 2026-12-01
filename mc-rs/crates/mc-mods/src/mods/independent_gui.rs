//! Separate inventory/container and hotbar sizing without changing the global GUI scale.
use serde_json::{Map, Value};

use crate::category::Category;
use crate::descriptor::{ModDescriptor, OptionDescriptor, OptionKind, OptionValue};

/// Default follows Video Settings; the other choices are its GUI Scale's four sizes, smallest
/// first. Saved by label.
pub const SCALES: &[&str] = &["Default", "Small", "Normal", "Large", EXTRA_LARGE];

/// The largest size (`guiScale` 0).
const EXTRA_LARGE: &str = "Extra Large";
/// What older builds called it, in the settings file too.
const LEGACY_EXTRA_LARGE: &str = "Auto";

/// The `guiScale` a choice of [`SCALES`] stands for; `None` for Default.
#[must_use]
pub fn gui_scale(choice: usize) -> Option<i32> {
    match choice {
        0 => None,
        1..=3 => Some(choice as i32),
        _ => Some(0),
    }
}

/// Reads an entry saved before "Auto" was renamed "Extra Large" (and moved to the end of the
/// list): the same size under its new name, in the mod's settings and in its saved profiles.
#[must_use]
pub fn migrate_legacy(entry: &Map<String, Value>) -> Option<(Map<String, Value>, String)> {
    let mut rewritten = entry.clone();
    let mut renamed = rename_extra_large(rewritten.get_mut("options"));
    if let Some(Value::Array(profiles)) = rewritten.get_mut("profiles") {
        for profile in profiles {
            renamed |= rename_extra_large(profile.get_mut("options"));
        }
    }
    let note =
        format!("independent_gui: \"{LEGACY_EXTRA_LARGE}\" is now called \"{EXTRA_LARGE}\", kept");
    renamed.then_some((rewritten, note))
}

/// Renames the size in one `options` object; whether it held any.
fn rename_extra_large(options: Option<&mut Value>) -> bool {
    let Some(Value::Object(options)) = options else {
        return false;
    };
    let mut renamed = false;
    for option in &OPTIONS {
        if let Some(Value::String(label)) = options.get_mut(option.id) {
            if label.trim().eq_ignore_ascii_case(LEGACY_EXTRA_LARGE) {
                *label = EXTRA_LARGE.into();
                renamed = true;
            }
        }
    }
    renamed
}

static OPTIONS: [OptionDescriptor; 2] = [
    OptionDescriptor {
        id: "inventory_scale",
        label: "Inventory / crafting scale",
        kind: OptionKind::Choice { choices: SCALES },
        default: OptionValue::Choice(0),
        description: "Size of inventory, crafting, creative and other container screens.",
    },
    OptionDescriptor {
        id: "hotbar_scale",
        label: "Hotbar scale",
        kind: OptionKind::Choice { choices: SCALES },
        default: OptionValue::Choice(0),
        description: "Size of the hotbar, health/food, XP and their captions. Other HUDs keep their own size.",
    },
];

/// The opt-in catalog entry. Disabling it restores the global GUI scale for both surfaces.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "independent_gui",
    name: "Independent GUI Scale",
    category: Category::Interface,
    description: "Set inventory and hotbar sizes independently of each other and the other menus.",
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &[],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::ModSettings;

    /// The labels in `mc-rs-mods.json` as older builds wrote them, and what they load as.
    #[test]
    fn scales_saved_with_the_old_names_keep_their_size() {
        for (label, gui_scale_value) in [
            ("Default", None),
            ("Auto", Some(0)),
            ("auto", Some(0)),
            (" Auto ", Some(0)),
            ("Small", Some(1)),
            ("Normal", Some(2)),
            ("Large", Some(3)),
        ] {
            let saved = format!(
                r#"{{"format":1,"mods":{{"independent_gui":{{"enabled":true,
                    "options":{{"inventory_scale":"{label}","hotbar_scale":"Small"}},
                    "profiles":[{{"name":"Mine","options":{{"hotbar_scale":"{label}"}}}}]}}}}}}"#
            );
            let (mut settings, report) = ModSettings::from_json_str(&saved);
            assert!(!report.corrupt && report.warnings.is_empty(), "{report:?}");
            let choice = settings.choice("independent_gui", "inventory_scale");
            assert_eq!(gui_scale(choice), gui_scale_value, "{label}");
            assert_eq!(
                gui_scale(settings.choice("independent_gui", "hotbar_scale")),
                Some(1)
            );
            assert_eq!(
                report.migrated.len(),
                usize::from(gui_scale_value == Some(0))
            );
            // Saved again, it carries today's name and needs no migration.
            let (again, report) = ModSettings::from_json_str(&settings.to_json_string());
            assert!(report.warnings.is_empty() && report.migrated.is_empty());
            assert_eq!(again.choice("independent_gui", "inventory_scale"), choice);
            // The mod's own saved profile kept its size too.
            let index = settings
                .catalog()
                .iter()
                .position(|d| d.id == "independent_gui")
                .expect("in the catalog");
            let _ = settings.load_profile_at(index, 0);
            assert_eq!(
                gui_scale(settings.choice("independent_gui", "hotbar_scale")),
                gui_scale_value,
                "{label} in a profile"
            );
        }
    }

    /// Small, Normal, Large, Extra Large: the menu's order, which is also the sizes' order, with
    /// Default first.
    #[test]
    fn the_choices_are_the_video_settings_sizes_smallest_first() {
        assert_eq!(
            SCALES,
            ["Default", "Small", "Normal", "Large", "Extra Large"]
        );
        let scales: Vec<Option<i32>> = (0..SCALES.len()).map(gui_scale).collect();
        assert_eq!(scales, [None, Some(1), Some(2), Some(3), Some(0)]);
        // An index from a hand edit past the end is the largest, never a panic.
        assert_eq!(gui_scale(99), Some(0));
        let mut settings = ModSettings::new();
        for (i, label) in SCALES.iter().enumerate() {
            settings.set_choice("independent_gui", "hotbar_scale", i);
            assert_eq!(
                settings.choice_label("independent_gui", "hotbar_scale"),
                *label
            );
        }
    }

    /// An entry that names no renamed size is left alone (no note, no rewrite).
    #[test]
    fn todays_entries_are_not_rewritten() {
        for text in [
            r#"{"enabled":true,"options":{"inventory_scale":"Extra Large"}}"#,
            r#"{"enabled":true,"options":{"inventory_scale":2}}"#,
            r#"{"options":[1],"profiles":{}}"#,
            r#"{"enabled":"Auto"}"#,
            "{}",
        ] {
            let Ok(Value::Object(entry)) = serde_json::from_str::<Value>(text) else {
                panic!("{text}");
            };
            assert!(migrate_legacy(&entry).is_none(), "{text}");
        }
    }
}
