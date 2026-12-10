//! Now Playing (id `spotify`, its name until 2026-11-22; searching "spotify" still finds it): a
//! now-playing HUD widget with cover art, progress and playback
//! controls.
//!
//! Keep the `id` stable (it is the settings-file key); the `category` line must name the
//! mod's home in `crate::menu_layout`, which decides where the menu lists it (a test keeps the
//! two in step).
//!
//! * The data source is the `mc-media` crate: the Windows media session, which needs
//!   no login and works with Spotify Free (on Linux, the MPRIS players on the session D-Bus).
//!   The client starts it only while this mod is on.
//! * The widget is `mc-ui/src/modhud/elements/spotify.rs`; the client glue (hub lifecycle, the
//!   cover texture, clicks and keys) is `mc-client/src/app/mods/w9_spotify.rs`.
//! * The buttons are clickable while chat is open (a free cursor over an undimmed HUD, where a
//!   click outside the chat box does nothing in vanilla). The three keys are optional and
//!   unbound by default; they work in game only.

use crate::category::Category;
use crate::descriptor::{
    HudElementDescriptor, ModDescriptor, OptionDescriptor, OptionKind, OptionValue,
};
use crate::hud::{HudAnchor, HudPlacement};

/// Option ids (the widget and the client read them by these names).
pub mod ids {
    /// `0` Minecraft, `1` Aero (the mod menu's glass look).
    pub const STYLE: &str = "style";
    /// When the control row shows: `0` always, `1` only while chat is open, `2` never.
    pub const CONTROLS: &str = "controls";
    /// The background panel's opacity as a percentage ("Background opacity"; the id is older
    /// than that label, from when it faded the whole widget).
    pub const OPACITY: &str = "opacity";
    /// Draw the album cover.
    pub const SHOW_COVER: &str = "show_cover";
    /// Draw the progress bar and the times.
    pub const SHOW_PROGRESS: &str = "show_progress";
    /// `0` Spotify's desktop app only, `1` whatever Windows considers the current player (on
    /// Linux, any MPRIS player, one that plays first).
    pub const SOURCE: &str = "source";
    /// Optional play/pause key (LWJGL code, `0` = unbound).
    pub const KEY_PLAY_PAUSE: &str = "key_play_pause";
    /// Optional next-track key.
    pub const KEY_NEXT: &str = "key_next";
    /// Optional previous-track key.
    pub const KEY_PREVIOUS: &str = "key_previous";
    /// Linux only: download a cover that the player gives only as a web address.
    #[cfg(target_os = "linux")]
    pub const WEB_COVERS: &str = "web_covers";
}

/// The `style` choices, in index order.
pub const STYLES: &[&str] = &["Minecraft", "Aero"];
/// The `controls` choices, in index order.
pub const CONTROLS: &[&str] = &["Always", "Chat open", "Never"];
/// The `source` choices, in index order.
pub const SOURCES: &[&str] = &["Spotify", "Any player"];

const STYLE_OPTION: OptionDescriptor = OptionDescriptor {
    id: ids::STYLE,
    label: "Style",
    kind: OptionKind::Choice { choices: STYLES },
    default: OptionValue::Choice(0),
    description: "Minecraft: the font and a dark panel like chat. Aero: the menu's glass.",
};

const OPACITY_OPTION: OptionDescriptor = OptionDescriptor {
    id: ids::OPACITY,
    label: "Background opacity",
    kind: OptionKind::Slider {
        min: 0.0,
        max: 100.0,
        step: 5.0,
        unit: "%",
        decimals: 0,
    },
    default: OptionValue::Float(100.0),
    description: "How see-through the panel behind the widget is. The text, cover, \
                  progress bar and controls always stay fully visible.",
};

const CONTROLS_OPTION: OptionDescriptor = OptionDescriptor {
    id: ids::CONTROLS,
    label: "Controls",
    kind: OptionKind::Choice { choices: CONTROLS },
    default: OptionValue::Choice(0),
    description: "Previous, play/pause, next and volume. Open chat to click them.",
};

const SHOW_COVER_OPTION: OptionDescriptor = OptionDescriptor {
    id: ids::SHOW_COVER,
    label: "Album cover",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(true),
    description: "",
};

/// On by default: a cover the player gives as a web address comes from the server the player
/// itself shows it from, so the download tells that server little it did not know.
#[cfg(target_os = "linux")]
const WEB_COVERS_OPTION: OptionDescriptor = OptionDescriptor {
    id: ids::WEB_COVERS,
    label: "Online covers",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(true),
    description: "Download a cover the player only has online, straight from its web \
                  address (no account details or cookies are sent). Off: only covers saved \
                  on this computer show.",
};

const SHOW_PROGRESS_OPTION: OptionDescriptor = OptionDescriptor {
    id: ids::SHOW_PROGRESS,
    label: "Progress bar",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(true),
    description: "",
};

const SOURCE_OPTION: OptionDescriptor = OptionDescriptor {
    id: ids::SOURCE,
    label: "Source",
    kind: OptionKind::Choice { choices: SOURCES },
    default: OptionValue::Choice(0),
    description: SOURCE_DESCRIPTION,
};

const KEY_PLAY_PAUSE_OPTION: OptionDescriptor = OptionDescriptor {
    id: ids::KEY_PLAY_PAUSE,
    label: "Play/pause key",
    kind: OptionKind::Keybind,
    default: OptionValue::Key(0),
    description: "Optional. Works in game, not while typing.",
};

const KEY_NEXT_OPTION: OptionDescriptor = OptionDescriptor {
    id: ids::KEY_NEXT,
    label: "Next track key",
    kind: OptionKind::Keybind,
    default: OptionValue::Key(0),
    description: "",
};

const KEY_PREVIOUS_OPTION: OptionDescriptor = OptionDescriptor {
    id: ids::KEY_PREVIOUS,
    label: "Previous track key",
    kind: OptionKind::Keybind,
    default: OptionValue::Key(0),
    description: "",
};

/// The options, in the menu's order.
#[cfg(not(target_os = "linux"))]
static OPTIONS: [OptionDescriptor; 9] = [
    STYLE_OPTION,
    OPACITY_OPTION,
    CONTROLS_OPTION,
    SHOW_COVER_OPTION,
    SHOW_PROGRESS_OPTION,
    SOURCE_OPTION,
    KEY_PLAY_PAUSE_OPTION,
    KEY_NEXT_OPTION,
    KEY_PREVIOUS_OPTION,
];

/// On Linux "Online covers" follows "Album cover": players there give some covers only as web
/// addresses (Windows' media session hands over the picture itself).
#[cfg(target_os = "linux")]
static OPTIONS: [OptionDescriptor; 10] = [
    STYLE_OPTION,
    OPACITY_OPTION,
    CONTROLS_OPTION,
    SHOW_COVER_OPTION,
    WEB_COVERS_OPTION,
    SHOW_PROGRESS_OPTION,
    SOURCE_OPTION,
    KEY_PLAY_PAUSE_OPTION,
    KEY_NEXT_OPTION,
    KEY_PREVIOUS_OPTION,
];

static HUD: [HudElementDescriptor; 1] = [HudElementDescriptor {
    id: "spotify",
    name: "Now Playing",
    // Bottom right, clear of the chat input line (the bottom 14 GUI pixels while chat is
    // open, which is when the buttons are clickable).
    default_placement: HudPlacement::new(HudAnchor::BottomRight, -2.0, -16.0),
}];

/// The catalog entry's description.
#[cfg(windows)]
const DESCRIPTION: &str = "The song that's playing, with the cover and progress: from Spotify, or \
                           from whatever player your media controls show. Open chat to click \
                           play/pause, skip or the volume.";

/// On Linux `mc-media` follows MPRIS players, the source of the desktop's media controls. A cover
/// the player gives only as a web address is downloaded while "Online covers" is on: the text
/// says so.
#[cfg(target_os = "linux")]
const DESCRIPTION: &str = "The song that's playing, with the cover and progress: from Spotify, or \
                           from whatever player your desktop's media controls show. A cover the \
                           player only has online is downloaded (see Online covers). Open chat \
                           to click play/pause, skip or the volume.";

/// Elsewhere `mc-media` has no player source (Windows' media controls and Linux's MPRIS only), and
/// the mod says so rather than show nothing without a word.
#[cfg(not(any(windows, target_os = "linux")))]
const DESCRIPTION: &str = "Windows and Linux only for now: on this system it finds no player and \
                           shows nothing. On Windows and Linux: the song that's playing, with the \
                           cover and progress, from Spotify or your media controls.";

/// The `source` option's description.
#[cfg(not(target_os = "linux"))]
const SOURCE_DESCRIPTION: &str = "Spotify only, or whatever Windows shows in its media controls.";

/// On Linux "any player" is any MPRIS player, the ones the desktop's media controls show.
#[cfg(target_os = "linux")]
const SOURCE_DESCRIPTION: &str = "Spotify only, or whatever player your desktop's media controls \
                                  show.";

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "spotify",
    name: "Now Playing",
    category: Category::Hud,
    description: DESCRIPTION,
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &HUD,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn online_covers_is_a_linux_option_after_the_cover_and_on_by_default() {
        let shown: Vec<_> = DESCRIPTOR.options.iter().map(|option| option.id).collect();
        #[allow(unused_mut)]
        let mut expected = vec![
            ids::STYLE,
            ids::OPACITY,
            ids::CONTROLS,
            ids::SHOW_COVER,
            ids::SHOW_PROGRESS,
            ids::SOURCE,
            ids::KEY_PLAY_PAUSE,
            ids::KEY_NEXT,
            ids::KEY_PREVIOUS,
        ];
        #[cfg(target_os = "linux")]
        {
            expected.insert(4, ids::WEB_COVERS);
            let option = DESCRIPTOR.option(ids::WEB_COVERS).expect("a Linux option");
            assert_eq!(option.kind, OptionKind::Toggle);
            assert_eq!(option.default, OptionValue::Bool(true));
            assert!(!option.description.is_empty());
        }
        assert_eq!(shown, expected);
    }
}
