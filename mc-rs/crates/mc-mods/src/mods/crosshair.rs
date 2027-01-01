//! Crosshair: Changes the crosshair's shape, size and colour.
//!
//! Keep the `id` stable (it is the settings-file key); the
//! `category` line must name the mod's home in `crate::menu_layout`, which decides where the
//! menu lists it (a test keeps the two in step).
//!
//! A [`STYLE`] choice. "Cross" is the arms-and-dot crosshair (arm length, gap, thickness, dot)
//! and the default. "Star" is a fixed 11 x 11 pixel four-pointed star with hollow spots
//! (`mc_ui::modvisual::STAR_PATTERN`). "Custom image" draws a PNG from the [`IMAGE_FOLDER`]
//! folder in the game directory, picked in the mod's settings (`image` holds the file name);
//! a missing or unreadable file draws the Cross instead. [`SCALE`] sizes the Star and the image
//! in whole GUI pixels per pattern pixel. The client half is `mc-client/src/app/mods/m4_visual.rs`.

use std::borrow::Cow;

use crate::category::Category;
use crate::descriptor::{ModDescriptor, OptionDescriptor, OptionKind, OptionValue};

/// `color_mode` choice index: white rectangles drawn with vanilla's inverting blend.
pub const COLOR_MODE_INVERTED: usize = 0;
/// `color_mode` choice index: rectangles in the `color` option, alpha blended.
pub const COLOR_MODE_CUSTOM: usize = 1;

/// The style option's id. A settings-file key: never rename it.
pub const STYLE: &str = "style";
/// [`STYLE`] choice index: the arms-and-dot cross (the default).
pub const STYLE_CROSS: usize = 0;
/// [`STYLE`] choice index: the star.
pub const STYLE_STAR: usize = 1;
/// [`STYLE`] choice index: a PNG from [`IMAGE_FOLDER`].
pub const STYLE_IMAGE: usize = 2;
/// The scale option's id: GUI pixels per pixel of the Star or the image.
pub const SCALE: &str = "scale";
/// The largest [`SCALE`].
pub const SCALE_MAX: f32 = 4.0;
/// The custom image option's id: the PNG's file name inside [`IMAGE_FOLDER`] (empty: none).
pub const IMAGE: &str = "image";
/// The folder in the game directory that holds custom crosshair images.
pub const IMAGE_FOLDER: &str = "crosshairs";

/// Sizes are GUI pixels, so the crosshair follows the GUI scale like the vanilla sprite.
static OPTIONS: [OptionDescriptor; 10] = [
    OptionDescriptor {
        id: STYLE,
        label: "Style",
        // Persisted by label.
        kind: OptionKind::Choice {
            choices: &["Cross", "Star", "Custom image"],
        },
        default: OptionValue::Choice(STYLE_CROSS),
        description: "Cross: arms and a dot you size below. Star: a small four-pointed star. \
                      Custom image: a PNG from the crosshairs folder in your game folder.",
    },
    OptionDescriptor {
        id: SCALE,
        label: "Scale",
        kind: OptionKind::Slider {
            min: 1.0,
            max: SCALE_MAX,
            step: 1.0,
            unit: "x",
            decimals: 0,
        },
        default: OptionValue::Float(1.0),
        description: "Draws each pixel of the star or image this many GUI pixels wide.",
    },
    OptionDescriptor {
        id: "length",
        label: "Arm length",
        kind: OptionKind::Slider {
            min: 0.0,
            max: 10.0,
            step: 1.0,
            unit: " px",
            decimals: 0,
        },
        default: OptionValue::Float(4.0),
        description: "How long each arm is. 0 draws no arms (only the dot, with Center dot on).",
    },
    OptionDescriptor {
        id: "gap",
        label: "Gap",
        kind: OptionKind::Slider {
            min: 0.0,
            max: 8.0,
            step: 1.0,
            unit: " px",
            decimals: 0,
        },
        default: OptionValue::Float(2.0),
        description: "Space between the center and each arm.",
    },
    OptionDescriptor {
        id: "thickness",
        label: "Thickness",
        kind: OptionKind::Slider {
            min: 1.0,
            max: 4.0,
            step: 1.0,
            unit: " px",
            decimals: 0,
        },
        default: OptionValue::Float(1.0),
        description: "",
    },
    OptionDescriptor {
        id: "dot",
        label: "Center dot",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(false),
        description: "",
    },
    OptionDescriptor {
        id: "color_mode",
        label: "Color",
        // Persisted by label: files saved as "Custom colour" still load (settings.rs reads a
        // choice label in either spelling).
        kind: OptionKind::Choice {
            choices: &["Inverted", "Custom color"],
        },
        default: OptionValue::Choice(COLOR_MODE_INVERTED),
        description: "Inverted flips the colors behind it, like vanilla. Custom color uses the \
                      color below.",
    },
    OptionDescriptor {
        id: "color",
        label: "Custom color",
        kind: OptionKind::Color { alpha: true },
        default: OptionValue::Color(0xFFFF_FFFF),
        description: "The crosshair's color and opacity.",
    },
    OptionDescriptor {
        id: "show_in_f5",
        label: "Show in third person",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "",
    },
    // Picked in a row the client adds under the settings (it lists the folder's PNG files).
    OptionDescriptor {
        id: IMAGE,
        label: "Image file",
        kind: OptionKind::HiddenText { max_len: 120 },
        default: OptionValue::Text(Cow::Borrowed("")),
        description: "",
    },
];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "crosshair",
    name: "Crosshair",
    category: Category::Interface,
    description: "Changes the crosshair's shape, size and color, or draws a star or your own \
                  image.",
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &[],
};

#[cfg(test)]
mod tests {
    use super::*;

    /// The choice is persisted by its label, and files saved
    /// before the wave say "Custom colour". They must still load as Custom color.
    #[test]
    fn a_file_saved_with_the_uk_label_keeps_custom_color() {
        let text = r##"{"format": 1, "mods": {"crosshair": {"enabled": true,
                      "options": {"color_mode": "Custom colour", "color": "#FFFF5555"}}}}"##;
        let (settings, report) = crate::settings::ModSettings::from_json_str(text);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(
            settings.choice("crosshair", "color_mode"),
            COLOR_MODE_CUSTOM
        );
        assert_eq!(settings.color("crosshair", "color"), 0xFFFF_5555);
        // Saving writes today's label.
        let saved = settings.to_json_string();
        assert!(saved.contains("\"Custom color\""), "{saved}");
        let (again, _) = crate::settings::ModSettings::from_json_str(&saved);
        assert_eq!(again.choice("crosshair", "color_mode"), COLOR_MODE_CUSTOM);
    }

    /// The Cross is the default, so a settings file without a style draws the Cross with its
    /// saved sizes; the style, scale and image file persist.
    #[test]
    fn the_cross_stays_the_default_and_the_style_scale_and_image_persist() {
        let style = DESCRIPTOR.option(STYLE).expect("style");
        assert_eq!(style.default, OptionValue::Choice(STYLE_CROSS));
        assert!(matches!(
            style.kind,
            OptionKind::Choice { choices } if choices == ["Cross", "Star", "Custom image"]
        ));
        let old = r##"{"format": 1, "mods": {"crosshair": {"enabled": true,
                     "options": {"length": 6, "gap": 1}}}}"##;
        let (settings, report) = crate::settings::ModSettings::from_json_str(old);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(settings.choice("crosshair", STYLE), STYLE_CROSS);
        assert_eq!(settings.f32("crosshair", SCALE), 1.0);
        assert_eq!(settings.text("crosshair", IMAGE), "");

        let mut settings = settings;
        settings.set_choice("crosshair", STYLE, STYLE_IMAGE);
        settings.set_f32("crosshair", SCALE, 3.0);
        settings.set_text("crosshair", IMAGE, "my crosshair.png");
        let saved = settings.to_json_string();
        assert!(saved.contains("\"Custom image\""), "{saved}");
        let (again, _) = crate::settings::ModSettings::from_json_str(&saved);
        assert_eq!(again.choice("crosshair", STYLE), STYLE_IMAGE);
        assert_eq!(again.f32("crosshair", SCALE), 3.0);
        assert_eq!(again.text("crosshair", IMAGE), "my crosshair.png");
        // The scale is whole GUI pixels, 1x to 4x.
        let mut clamped = again;
        clamped.set_f32("crosshair", SCALE, 9.0);
        assert_eq!(clamped.f32("crosshair", SCALE), SCALE_MAX);
    }

    /// Each style shows only the settings it uses: the Cross its arms and dot, the Star and the
    /// image a scale; an image keeps its own colors.
    #[test]
    fn each_style_shows_only_its_own_settings() {
        use crate::menu_rules::{option_state_by_id, OptionState};
        let mut settings = crate::settings::ModSettings::new();
        settings.set_choice("crosshair", "color_mode", COLOR_MODE_CUSTOM);
        let shown = |settings: &crate::settings::ModSettings| -> Vec<&'static str> {
            DESCRIPTOR
                .options
                .iter()
                .filter(|option| option.kind.is_visible())
                .filter(|option| {
                    option_state_by_id(settings, "crosshair", option.id) == OptionState::Shown
                })
                .map(|option| option.id)
                .collect()
        };
        assert_eq!(
            shown(&settings),
            [
                STYLE,
                "length",
                "gap",
                "thickness",
                "dot",
                "color_mode",
                "color",
                "show_in_f5"
            ]
        );
        settings.set_choice("crosshair", STYLE, STYLE_STAR);
        assert_eq!(
            shown(&settings),
            [STYLE, SCALE, "color_mode", "color", "show_in_f5"]
        );
        settings.set_choice("crosshair", STYLE, STYLE_IMAGE);
        assert_eq!(shown(&settings), [STYLE, SCALE, "show_in_f5"]);
    }
}
