//! Voice Chat: talk to the players near you and in groups, on servers that have voice chat.
//!
//! The server decides who hears whom, which groups there are and how far voices carry; the player
//! decides about everything they hear (volumes, echo, walls) and about their microphone. The mod
//! is off by default, and with it off nothing is sent, no thread runs and no device is open; the
//! one thing left is a line in the chat when a server offers voice chat ([`NOTICES`]). Switched
//! on, the player only listens at first ([`MUTED`]): their microphone stays closed until they
//! choose how to talk.
//!
//! The client half is `mc-client`'s `app/mods/aero_voice`, the network, the codec and the sound
//! are the crate `mc-voice`, and the Voice screen is `mc-ui`'s `screens/modmenu/voice`.
//!
//! An older build had a mod called `voice_chat`; its entry in a settings file stays what it is, an
//! unknown mod's.

use crate::category::Category;
use crate::descriptor::{
    HudElementDescriptor, ModDescriptor, OptionDescriptor, OptionKind, OptionValue, SliderLabel,
};
use crate::hud::{HudAnchor, HudPlacement};
use crate::presets;

/// The mod's id in the catalog and the settings file.
pub const ID: &str = "aero_voice";

/// The HUD element with the player's own microphone.
pub const MICROPHONE_ELEMENT: &str = "microphone";
/// The HUD element with the list of who is talking.
pub const TALKING_ELEMENT: &str = "talking";

/// Button: open the Voice screen.
pub const OPEN_SCREEN: &str = "open_screen";

// ---- talking -------------------------------------------------------------------------------------

/// What opens the microphone: a key, the voice itself, or nothing.
pub const ACTIVATION: &str = "activation";
/// [`ACTIVATION`]: while the key is held.
pub const PUSH_TO_TALK: usize = 0;
/// [`ACTIVATION`]: while the player speaks.
pub const VOICE_ACTIVATION: usize = 1;
/// [`ACTIVATION`]: never, the player only listens.
pub const MUTED: usize = 2;
/// [`ACTIVATION`]: from one press of the key to the next.
pub const TOGGLE_KEY: usize = 3;
/// Voice activation: the level that counts as speech, in dBFS.
pub const THRESHOLD: &str = "threshold";
/// Voice activation: how long the microphone stays open after the last word, in seconds.
pub const HOLD: &str = "hold";
/// To whom the player speaks.
pub const TALK_TO: &str = "talk_to";
/// [`TALK_TO`]: the players nearby and the group.
pub const TALK_TO_BOTH: usize = 0;
/// [`TALK_TO`]: the players nearby only.
pub const TALK_TO_NEARBY: usize = 1;
/// [`TALK_TO`]: the group only.
pub const TALK_TO_GROUP: usize = 2;

// ---- the microphone ------------------------------------------------------------------------------

/// The microphone's volume in percent.
pub const MICROPHONE_VOLUME: &str = "microphone_volume";
/// Bring the player's own voice to an even loudness.
pub const AUTO_VOLUME: &str = "auto_volume";
/// Remove background noise.
pub const NOISE_SUPPRESSION: &str = "noise_suppression";

// ---- keys ----------------------------------------------------------------------------------------

/// The key to talk: held, or pressed for on and off ([`ACTIVATION`]).
pub const KEY_TALK: &str = "key_talk";
/// V, free in vanilla and in every other mod.
pub const DEFAULT_KEY_TALK: i32 = 47;
/// Talk to the group only, whatever [`TALK_TO`] says.
pub const KEY_GROUP: &str = "key_group";
/// Whisper: only players very close hear it.
pub const KEY_WHISPER: &str = "key_whisper";
/// Mute the microphone, or switch it on again.
pub const KEY_MUTE: &str = "key_mute";
/// Mute everyone, or hear them again.
pub const KEY_DEAFEN: &str = "key_deafen";
/// Open the Voice screen.
pub const KEY_SCREEN: &str = "key_screen";
/// Every key of the mod.
pub const KEYS: [&str; 6] = [
    KEY_TALK,
    KEY_GROUP,
    KEY_WHISPER,
    KEY_MUTE,
    KEY_DEAFEN,
    KEY_SCREEN,
];

// ---- sound ---------------------------------------------------------------------------------------

/// The volume of all voices in percent.
pub const VOLUME: &str = "volume";
/// The volume of players nearby.
pub const NEARBY_VOLUME: &str = "nearby_volume";
/// The volume of groups.
pub const GROUP_VOLUME: &str = "group_volume";
/// The volume of the server's announcements.
pub const ANNOUNCEMENT_VOLUME: &str = "announcement_volume";
/// Bring everybody to one loudness.
pub const EVEN_OUT: &str = "even_out";
/// How much quieter the game's own sounds get while somebody talks, in percent.
pub const DUCKING: &str = "ducking";
/// What echoes.
pub const ECHO: &str = "echo";
/// [`ECHO`]: nothing.
pub const ECHO_OFF: usize = 0;
/// [`ECHO`]: voices.
pub const ECHO_VOICES: usize = 1;
/// [`ECHO`]: voices, and the game's own sounds that have a place in the world.
pub const ECHO_ALL: usize = 2;
/// How strongly rooms echo, in percent.
pub const ECHO_STRENGTH: &str = "echo_strength";
/// What walls muffle.
pub const MUFFLING: &str = "muffling";
/// [`MUFFLING`]: nothing.
pub const MUFFLING_OFF: usize = 0;
/// [`MUFFLING`]: voices.
pub const MUFFLING_VOICES: usize = 1;
/// [`MUFFLING`]: voices, and the game's own sounds that have a place in the world.
pub const MUFFLING_ALL: usize = 2;
/// Voices come from where the speaker is.
pub const DIRECTION: &str = "direction";

// ---- on screen -----------------------------------------------------------------------------------

/// A small speaker beside the name of whoever talks.
pub const NAME_ICON: &str = "name_icon";
/// Keep the microphone on the HUD while the player is silent too.
pub const SHOW_SILENT: &str = "show_silent";
/// Say in the chat when a server has voice chat while the mod is off.
pub const NOTICES: &str = "notices";

// ---- devices -------------------------------------------------------------------------------------

/// The microphone's device by name; empty: the system's.
pub const INPUT_DEVICE: &str = "input_device";
/// The device voices play on by name; empty: the game's.
pub const OUTPUT_DEVICE: &str = "output_device";
/// The longest device name kept.
pub const DEVICE_NAME_MAX: usize = 256;
/// The devices: they belong to this computer, so they never count as a changed setting and never
/// go into a profile of the whole setup, which players share.
///
/// What the player did last (muted, agreed to be heard, the volume of each person) is not in the
/// settings at all: "Reset to defaults" would switch a muted microphone on.
pub const DEVICES: [&str; 2] = [INPUT_DEVICE, OUTPUT_DEVICE];

/// What the world does something to: [`ECHO`] and [`MUFFLING`].
const AFFECTED: &[&str] = &["Off", "Voices", "Voices and game sounds"];

/// Volumes, in percent.
const fn volume(
    id: &'static str,
    label: &'static str,
    description: &'static str,
) -> OptionDescriptor {
    OptionDescriptor {
        id,
        label,
        kind: OptionKind::Slider {
            min: 0.0,
            max: 200.0,
            step: 5.0,
            unit: "%",
            decimals: 0,
        },
        default: OptionValue::Float(100.0),
        description,
    }
}

const fn toggle(
    id: &'static str,
    label: &'static str,
    default: bool,
    description: &'static str,
) -> OptionDescriptor {
    OptionDescriptor {
        id,
        label,
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(default),
        description,
    }
}

const fn key(
    id: &'static str,
    label: &'static str,
    default: i32,
    description: &'static str,
) -> OptionDescriptor {
    OptionDescriptor {
        id,
        label,
        kind: OptionKind::Keybind,
        default: OptionValue::Key(default),
        description,
    }
}

const fn device(
    id: &'static str,
    label: &'static str,
    usual: &'static str,
    description: &'static str,
) -> OptionDescriptor {
    OptionDescriptor {
        id,
        label,
        kind: OptionKind::Device {
            usual,
            max_len: DEVICE_NAME_MAX,
        },
        default: OptionValue::Text(std::borrow::Cow::Borrowed("")),
        description,
    }
}

/// [`DUCKING`]'s badge: "Off", or how much quieter ("40%").
fn ducking_label(value: f32, out: &mut String) {
    use std::fmt::Write as _;
    let percent = value.round() as i32;
    if percent <= 0 {
        out.push_str("Off");
    } else {
        let _ = write!(out, "{percent}%");
    }
}

static OPTIONS: [OptionDescriptor; 33] = [
    OptionDescriptor {
        id: OPEN_SCREEN,
        label: "Voice screen",
        kind: OptionKind::Button {
            label: "Open the Voice screen",
        },
        default: OptionValue::Action,
        description: "People, groups, sound and your microphone, with a volume for everybody.",
    },
    OptionDescriptor {
        id: ACTIVATION,
        label: "Talk with",
        kind: OptionKind::Choice {
            choices: &["Push to talk", "Voice activation", "Muted", "Toggle key"],
        },
        default: OptionValue::Choice(MUTED),
        description: "Muted: you only listen, and your microphone stays closed. With the others \
                      Aero Client keeps it ready on a server with voice chat, and sends what you \
                      say while you hold the key, whenever you're loud enough, or from one press \
                      of the key to the next.",
    },
    OptionDescriptor {
        id: THRESHOLD,
        label: "Send above",
        kind: OptionKind::Slider {
            min: -60.0,
            max: -10.0,
            step: 1.0,
            unit: " dB",
            decimals: 0,
        },
        default: OptionValue::Float(-45.0),
        description: "Voice activation sends what is louder than this. The Voice screen's \
                      Microphone page shows it on the meter beside your own level.",
    },
    OptionDescriptor {
        id: HOLD,
        label: "Keep sending for",
        kind: OptionKind::Slider {
            min: 0.1,
            max: 2.0,
            step: 0.1,
            unit: " s",
            decimals: 1,
        },
        default: OptionValue::Float(0.4),
        description: "Voice activation keeps the microphone open for this long after a word, so \
                      the ends of sentences aren't cut off.",
    },
    OptionDescriptor {
        id: TALK_TO,
        label: "You talk to",
        kind: OptionKind::Choice {
            choices: &["Nearby and group", "Nearby", "Group"],
        },
        default: OptionValue::Choice(TALK_TO_BOTH),
        description: "Who hears you: the players near you, your group, or both. The Voice \
                      screen's Groups page has the group you talk to.",
    },
    device(
        INPUT_DEVICE,
        "Microphone",
        "System default",
        "Which microphone the others hear you through.",
    ),
    volume(
        MICROPHONE_VOLUME,
        "Microphone volume",
        "How loud you are for everybody.",
    ),
    toggle(
        AUTO_VOLUME,
        "Automatic volume",
        true,
        "Keeps your voice at an even loudness, whether you speak softly or lean in.",
    ),
    toggle(
        NOISE_SUPPRESSION,
        "Noise suppression",
        true,
        "Takes fans, keyboards and other background noise out of your microphone.",
    ),
    key(
        KEY_TALK,
        "Talk",
        DEFAULT_KEY_TALK,
        "Hold it to talk. If you talk with the toggle key, press it to switch your microphone on, \
         and again to switch it off. It works in the game, in inventories and on the Voice \
         screen, not while you type.",
    ),
    key(
        KEY_GROUP,
        "Talk to your group only",
        0,
        "Hold it to talk to your group without the players near you hearing it.",
    ),
    key(
        KEY_WHISPER,
        "Whisper",
        0,
        "Hold it to talk so quietly that only players right beside you hear it.",
    ),
    key(
        KEY_MUTE,
        "Mute microphone",
        0,
        "Mutes your microphone, or switches it on again.",
    ),
    key(
        KEY_DEAFEN,
        "Mute everyone",
        0,
        "Mutes every voice, and your microphone with them. The second press takes it back: your \
         microphone is as it was before.",
    ),
    key(
        KEY_SCREEN,
        "Open the Voice screen",
        0,
        "People, groups, sound and your microphone. The button at the top opens it too.",
    ),
    device(
        OUTPUT_DEVICE,
        "Voices play on",
        "The same as the game",
        "Another output keeps voices apart from the game, for example for a stream.",
    ),
    volume(VOLUME, "All voices", "The volume of everybody together."),
    volume(
        NEARBY_VOLUME,
        "People near you",
        "The volume of players you hear because they are close.",
    ),
    volume(
        GROUP_VOLUME,
        "Groups",
        "The volume of your groups. The Voice screen has one for each group too.",
    ),
    volume(
        ANNOUNCEMENT_VOLUME,
        "Announcements",
        "The volume of what the server plays to everybody.",
    ),
    toggle(
        EVEN_OUT,
        "Even out voices",
        true,
        "Brings quiet and loud people to about the same loudness.",
    ),
    OptionDescriptor {
        id: DUCKING,
        label: "Lower game sounds while others talk",
        kind: OptionKind::SliderLabeled {
            min: 0.0,
            max: 90.0,
            step: 5.0,
            label: SliderLabel(ducking_label),
        },
        default: OptionValue::Float(0.0),
        description: "How much quieter the game's own sounds are while you hear a voice.",
    },
    OptionDescriptor {
        id: ECHO,
        label: "Echo",
        kind: OptionKind::Choice { choices: AFFECTED },
        default: OptionValue::Choice(ECHO_VOICES),
        description: "Voices echo as the place around you does: a cave more than a house, stone \
                      more than wool, and open fields not at all. The game's own sounds can \
                      echo with them.",
    },
    OptionDescriptor {
        id: ECHO_STRENGTH,
        label: "Echo strength",
        kind: OptionKind::Slider {
            min: 10.0,
            max: 200.0,
            step: 5.0,
            unit: "%",
            decimals: 0,
        },
        default: OptionValue::Float(100.0),
        description: "100% is as the place would really sound.",
    },
    OptionDescriptor {
        id: MUFFLING,
        label: "Muffled by walls",
        kind: OptionKind::Choice { choices: AFFECTED },
        default: OptionValue::Choice(MUFFLING_VOICES),
        description: "A voice behind a wall sounds dull and quiet, behind stone more than behind \
                      wood. The game's own sounds can too.",
    },
    toggle(
        DIRECTION,
        "Voices have a direction",
        true,
        "You hear on which side of you somebody talks. Best with headphones.",
    ),
    toggle(
        NAME_ICON,
        "Speaker beside the name of who talks",
        true,
        "Above the head of a player who talks. Never where the name itself is hidden.",
    ),
    toggle(
        SHOW_SILENT,
        "Show your microphone while silent",
        true,
        "Keeps your microphone on the HUD, faintly, while you don't talk.",
    ),
    toggle(
        NOTICES,
        "Say when a server has voice chat",
        true,
        "One line in your chat per server while Voice Chat is off. Only you see it.",
    ),
    presets::TEXT_COLOR,
    presets::TEXT_SHADOW,
    // "Chat background" in the menu's search means the chat's.
    OptionDescriptor {
        label: "HUD background",
        ..presets::BACKGROUND
    },
    presets::BACKGROUND_COLOR,
];

/// The bottom right corner: the microphone, and above it the list of who talks, which grows
/// upwards.
static ELEMENTS: [HudElementDescriptor; 2] = [
    HudElementDescriptor {
        id: MICROPHONE_ELEMENT,
        name: "Your microphone",
        default_placement: HudPlacement::new(HudAnchor::BottomRight, -2.0, -2.0),
    },
    HudElementDescriptor {
        id: TALKING_ELEMENT,
        name: "Who is talking",
        default_placement: HudPlacement::new(HudAnchor::BottomRight, -2.0, -18.0),
    },
];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: ID,
    name: "Voice Chat",
    category: Category::Interface,
    description: "Talk to players near you and in groups, on servers with voice chat. Other \
                  players can hear you and can record what you say, for example in their \
                  replays.",
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &ELEMENTS,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn default_of(id: &str) -> &'static OptionValue {
        &DESCRIPTOR
            .option(id)
            .unwrap_or_else(|| panic!("{id} is an option"))
            .default
    }

    #[test]
    fn off_by_default_and_then_the_player_only_listens() {
        assert!(!DESCRIPTOR.default_enabled);
        assert_eq!(*default_of(ACTIVATION), OptionValue::Choice(MUTED));
        assert_eq!(*default_of(TALK_TO), OptionValue::Choice(TALK_TO_BOTH));
        assert_eq!(
            DESCRIPTOR.option(ACTIVATION).map(|option| option.kind),
            Some(OptionKind::Choice {
                choices: &["Push to talk", "Voice activation", "Muted", "Toggle key"]
            })
        );
        assert_eq!(
            (PUSH_TO_TALK, VOICE_ACTIVATION, MUTED, TOGGLE_KEY),
            (0, 1, 2, 3)
        );
        assert_eq!(*default_of(NOTICES), OptionValue::Bool(true));
        assert_eq!(*default_of(DUCKING), OptionValue::Float(0.0));
        for id in DEVICES {
            assert!(
                matches!(default_of(id), OptionValue::Text(text) if text.is_empty()),
                "{id} starts empty"
            );
        }
    }

    /// Others can record what the player says: the text the player reads first says so.
    #[test]
    fn the_description_says_that_others_can_record() {
        assert!(DESCRIPTOR.description.contains("can hear you"));
        assert!(DESCRIPTOR.description.contains("can record what you say"));
    }

    /// V to talk; no other mod starts with it, and every other key starts unset.
    #[test]
    fn the_default_key_is_free_and_the_others_are_not_set() {
        assert_eq!(*default_of(KEY_TALK), OptionValue::Key(DEFAULT_KEY_TALK));
        for id in KEYS.into_iter().filter(|id| *id != KEY_TALK) {
            assert_eq!(*default_of(id), OptionValue::Key(0), "{id}");
        }
        for descriptor in crate::catalog::all() {
            if descriptor.id == ID {
                continue;
            }
            for option in descriptor.options {
                assert_ne!(
                    option.default,
                    OptionValue::Key(DEFAULT_KEY_TALK),
                    "{}: {}",
                    descriptor.id,
                    option.id
                );
            }
        }
        let keys = DESCRIPTOR
            .options
            .iter()
            .filter(|option| option.kind == OptionKind::Keybind)
            .map(|option| option.id);
        assert!(keys.eq(KEYS), "KEYS lists every key");
    }

    #[test]
    fn the_volumes_go_to_twice_as_loud_and_start_as_they_are() {
        for id in [
            MICROPHONE_VOLUME,
            VOLUME,
            NEARBY_VOLUME,
            GROUP_VOLUME,
            ANNOUNCEMENT_VOLUME,
        ] {
            let option = DESCRIPTOR.option(id).expect("a volume");
            assert!(
                matches!(option.kind, OptionKind::Slider { min, max, .. } if min == 0.0 && max == 200.0),
                "{id}"
            );
            assert_eq!(option.default, OptionValue::Float(100.0), "{id}");
        }
    }

    #[test]
    fn the_ducking_badge_reads_as_what_it_does() {
        let text = |value| {
            let mut out = String::new();
            ducking_label(value, &mut out);
            out
        };
        assert_eq!(text(0.0), "Off");
        assert_eq!(text(40.0), "40%");
    }
}
