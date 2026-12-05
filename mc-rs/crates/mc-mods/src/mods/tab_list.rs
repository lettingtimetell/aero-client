//! Tab List: Edit the player list: header, footer, ping and health colors.
//!
//! Keep the `id` stable (it is the settings-file key); the
//! `category` line must name the mod's home in `crate::menu_layout`, which decides where the
//! menu lists it (a test keeps the two in step).
//!
//! Everything is applied inside `mc_ui::screens::tab_list::TabListOverlay::draw` through its
//! `TabListStyle`; with the mod off the style is vanilla's and the draw is unchanged.
//!
//! **Color scores by health** ([`HEALTH_COLORS`], off by default) draws each number score (an
//! objective with the INTEGER render type, and every list objective in 1.7.10) in a color for
//! its share of your own max health instead of vanilla's yellow
//! (`mc_ui::screens::tab_list::health_color_code`). The client cannot tell what an objective
//! counts, so kills or levels are colored too, as the option text says. The hearts column
//! (HEARTS, how a vanilla 1.8.9 server sends a `health` objective) is left as it is.

use crate::category::Category;
use crate::descriptor::{ModDescriptor, OptionDescriptor, OptionKind, OptionValue};

/// The `ping` choices, in order. Index 0 is vanilla's five-bar icon.
pub const PING_CHOICES: &[&str] = &["Bars", "Numbers", "Hidden"];

/// "Color scores by health"'s option id. A settings-file key: never rename it.
pub const HEALTH_COLORS: &str = "health_colors";

static OPTIONS: [OptionDescriptor; 7] = [
    OptionDescriptor {
        id: "header",
        label: "Show header",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "The server's text above the names.",
    },
    OptionDescriptor {
        id: "footer",
        label: "Show footer",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "The server's text below the names.",
    },
    OptionDescriptor {
        id: "ping",
        label: "Ping",
        kind: OptionKind::Choice {
            choices: PING_CHOICES,
        },
        default: OptionValue::Choice(1),
        description: "Bars (vanilla), the latency in ms colored by quality, or nothing.",
    },
    OptionDescriptor {
        id: HEALTH_COLORS,
        label: "Color scores by health",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(false),
        description: "Number scores in the list take a color by how they compare with your \
                      max health, instead of yellow: dark green above it, then green, yellow, \
                      gold and red. Any number is colored, kills too. Hearts are left as they \
                      are.",
    },
    OptionDescriptor {
        id: "background_color",
        label: "Background color",
        kind: OptionKind::Color { alpha: true },
        default: OptionValue::Color(0x8000_0000),
        description: "Color and opacity of the header, footer and outer panel.",
    },
    OptionDescriptor {
        id: "row_color",
        label: "Row color",
        kind: OptionKind::Color { alpha: true },
        default: OptionValue::Color(0x20FF_FFFF),
        description: "Color and opacity behind each player row.",
    },
    OptionDescriptor {
        id: "background_opacity",
        label: "Overall opacity",
        kind: OptionKind::Slider {
            min: 0.0,
            max: 100.0,
            step: 5.0,
            unit: "%",
            decimals: 0,
        },
        default: OptionValue::Float(100.0),
        description: "Opacity of the dark panel and row plates. 100% is vanilla.",
    },
];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "tab_list",
    name: "Tab List",
    category: Category::Interface,
    description: "Hide the header or footer, show ping as numbers or hide it, color scores by \
                  health.",
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &[],
};
