//! Centered Inventory: keeps the survival and creative inventories centred when you have
//! potion effects (vanilla shifts them right to make room for the effect list).
//!
//! Keep the `id` stable (it is the settings-file key); the
//! `category` line must name the mod's home in `crate::menu_layout`, which decides where the
//! menu lists it (a test keeps the two in step).
//!
//! The effect list stays where
//! vanilla draws it relative to the inventory (`guiLeft - 124`), i.e. immediately left of the
//! centred inventory; `show_effects` off hides it.
//!
//! On by default (the user, 2026-12-02). A saved settings file lists every mod with its
//! switch, so a file written while the default was off keeps the mod off; a fresh install, a
//! file without the entry and "Reset" in the menu get it on.

use crate::category::Category;
use crate::descriptor::{ModDescriptor, OptionDescriptor, OptionKind, OptionValue};

static OPTIONS: [OptionDescriptor; 1] = [OptionDescriptor {
    id: "show_effects",
    label: "Show effects beside inventory",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(true),
    description: "Off hides the effect panels (e.g. with the Status Effects HUD on).",
}];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "centered_inventory",
    name: "Centered Inventory",
    category: Category::Interface,
    description: "Keeps the inventory centered when you have potion effects.",
    default_enabled: true,
    options: &OPTIONS,
    hud_elements: &[],
};

#[cfg(test)]
mod tests {
    use crate::ModSettings;

    const ID: &str = "centered_inventory";

    /// A fresh install has it on, showing the effects beside the inventory.
    #[test]
    fn a_fresh_install_has_it_on() {
        let settings = ModSettings::new();
        assert!(settings.enabled(ID));
        assert!(settings.bool(ID, "show_effects"));
    }

    /// A saved switch is kept either way; only a file without the entry takes the default.
    #[test]
    fn a_saved_switch_is_kept_and_a_missing_entry_takes_the_default() {
        let (off, report) = ModSettings::from_json_str(
            r#"{"format":1,"mods":{"centered_inventory":{"enabled":false}}}"#,
        );
        assert!(!off.enabled(ID), "saved off stays off");
        assert!(report.migrated.is_empty() && report.warnings.is_empty());
        let (on, _) = ModSettings::from_json_str(
            r#"{"format":1,"mods":{"centered_inventory":{"enabled":true}}}"#,
        );
        assert!(on.enabled(ID));
        let (absent, report) = ModSettings::from_json_str(r#"{"format":1,"mods":{}}"#);
        assert!(absent.enabled(ID), "no entry: the default");
        assert!(report.migrated.is_empty());
    }
}
