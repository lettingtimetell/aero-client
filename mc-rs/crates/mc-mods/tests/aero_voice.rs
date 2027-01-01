//! Voice Chat (`aero_voice`): off until the player switches it on, in the menu under Chat & Replay,
//! found by the words players use for it. The devices it uses stay on this computer: they are in
//! the settings file, but never in a profile of the whole setup and never a changed setting. An
//! entry of the older `voice_chat` mod stays an unknown mod's beside it.

use mc_mods::menu_layout;
use mc_mods::menu_rules::{applies_while_off, option_state_by_id, OptionState};
use mc_mods::menu_search::{Hit, SearchIndex};
use mc_mods::mods::aero_voice as voice;
use mc_mods::settings::is_runtime_state;
use mc_mods::{ModSettings, OptionValue};
use serde_json::Value;

const ID: &str = voice::ID;

#[test]
fn off_until_the_player_switches_it_on() {
    let settings = ModSettings::new();
    assert!(!settings.enabled(ID));
    // A file from before the mod existed, and an empty one.
    for text in [
        r#"{"format": 1, "mods": {"fps": {"enabled": true}}}"#,
        "{}",
        r#"{"format": 1, "mods": {}}"#,
    ] {
        let (settings, _) = ModSettings::from_json_str(text);
        assert!(!settings.enabled(ID), "{text}");
        assert_eq!(
            settings.choice(ID, voice::ACTIVATION),
            voice::MUTED,
            "{text}"
        );
    }
}

#[test]
fn it_is_in_chat_and_replay_and_found_by_the_words_players_use() {
    let home = menu_layout::home_category(ID).expect("in the menu");
    assert_eq!(home.title, "Chat & Replay");
    assert_eq!(
        home.section_of(ID).expect("a section").title,
        "Voice & recording"
    );
    let index = SearchIndex::new(mc_mods::catalog::all());
    let m = mc_mods::catalog::index_of(ID).expect("in the catalog");
    for words in [
        "voice",
        "voice chat",
        "voicechat",
        "proximity",
        "proximity chat",
        "microphone",
        "microphone source",
        "input device",
        "mic",
        "push to talk",
        "ptt",
        "whisper",
        "mute",
        "deafen",
        "echo",
    ] {
        let found = index.search(words, &[]);
        assert_eq!(
            found.best().map(Hit::mod_index),
            Some(m),
            "{words:?} finds Voice Chat"
        );
    }
}

/// The level and the time belong to voice activation, the strength to the echo; the line about a
/// server's voice chat is for players who have the mod off.
#[test]
fn settings_that_do_nothing_now_are_hidden_or_say_why() {
    let mut settings = ModSettings::new();
    settings.set_enabled(ID, true);
    let shown = |settings: &ModSettings, id| {
        matches!(option_state_by_id(settings, ID, id), OptionState::Shown)
    };
    assert!(!shown(&settings, voice::THRESHOLD));
    assert!(!shown(&settings, voice::HOLD));
    // Who only listens talks to nobody, with no key.
    let talking = [
        voice::TALK_TO,
        voice::KEY_TALK,
        voice::KEY_GROUP,
        voice::KEY_WHISPER,
    ];
    for (choice, talks) in [
        (voice::MUTED, false),
        (voice::PUSH_TO_TALK, true),
        (voice::VOICE_ACTIVATION, true),
        (voice::TOGGLE_KEY, true),
    ] {
        settings.set_choice(ID, voice::ACTIVATION, choice);
        for id in talking {
            assert_eq!(shown(&settings, id), talks, "{choice}: {id}");
        }
        for id in voice::DEVICES {
            assert!(shown(&settings, id), "{choice}: {id}");
        }
    }
    settings.set_choice(ID, voice::ACTIVATION, voice::VOICE_ACTIVATION);
    assert!(shown(&settings, voice::THRESHOLD));
    assert!(shown(&settings, voice::HOLD));
    assert!(shown(&settings, voice::ECHO_STRENGTH));
    settings.set_choice(ID, voice::ECHO, voice::ECHO_ALL);
    assert!(shown(&settings, voice::ECHO_STRENGTH));
    settings.set_choice(ID, voice::ECHO, voice::ECHO_OFF);
    assert!(!shown(&settings, voice::ECHO_STRENGTH));
    assert!(applies_while_off(ID, voice::NOTICES));
    assert!(!applies_while_off(ID, voice::VOLUME));
}

#[test]
fn everything_is_saved_and_read_again() {
    let mut settings = ModSettings::new();
    settings.set_enabled(ID, true);
    settings.set_choice(ID, voice::ACTIVATION, voice::VOICE_ACTIVATION);
    settings.set_f32(ID, voice::THRESHOLD, -38.0);
    settings.set_f32(ID, voice::HOLD, 1.2);
    settings.set_choice(ID, voice::TALK_TO, voice::TALK_TO_GROUP);
    settings.set_f32(ID, voice::VOLUME, 150.0);
    settings.set_f32(ID, voice::DUCKING, 40.0);
    settings.set_choice(ID, voice::ECHO, voice::ECHO_OFF);
    settings.set_choice(ID, voice::MUFFLING, voice::MUFFLING_ALL);
    settings.set_key(ID, voice::KEY_WHISPER, 34);
    settings.set_text(ID, voice::INPUT_DEVICE, "Microphone (2- Headset)");
    settings.set_text(ID, voice::OUTPUT_DEVICE, "Speakers & more (\u{fc}ber USB)");
    let (again, report) = ModSettings::from_json_str(&settings.to_json_string());
    assert!(report.warnings.is_empty(), "{report:?}");
    assert_eq!(again.to_json(), settings.to_json());
    assert_eq!(
        again.text(ID, voice::OUTPUT_DEVICE),
        "Speakers & more (\u{fc}ber USB)"
    );
    // A device's name has a bound, whatever the system calls it.
    settings.set_text(ID, voice::INPUT_DEVICE, &"x".repeat(5000));
    assert_eq!(
        settings.text(ID, voice::INPUT_DEVICE).chars().count(),
        voice::DEVICE_NAME_MAX
    );
}

#[test]
fn the_devices_stay_on_this_computer() {
    let mut settings = ModSettings::new();
    let m = settings.index_of(ID).expect("in the catalog");
    let (profile, _) = ModSettings::from_json_str(&settings.setup_json().to_string());
    settings.set_text(ID, voice::INPUT_DEVICE, "Desk microphone");
    settings.set_text(ID, voice::OUTPUT_DEVICE, "Headphones");
    for id in voice::DEVICES {
        assert!(is_runtime_state(ID, id), "{id}");
    }
    assert!(settings.options_are_default_at(m), "nothing was changed");
    assert!(
        settings.setup_eq(&profile),
        "a loaded profile stays current"
    );
    let shared = settings.setup_json().to_string();
    assert!(
        !shared.contains("Desk microphone") && !shared.contains("Headphones"),
        "a shared setup names no device"
    );
    // Loading a profile keeps this computer's devices.
    settings.set_f32(ID, voice::VOLUME, 50.0);
    assert!(settings.apply_setup(&profile));
    assert_eq!(settings.f32(ID, voice::VOLUME), 100.0);
    assert_eq!(settings.text(ID, voice::INPUT_DEVICE), "Desk microphone");
    assert_eq!(settings.text(ID, voice::OUTPUT_DEVICE), "Headphones");
}

/// A file from a build that still had the older mod: its entry is kept as it was, and none of it
/// becomes a setting of this one (the older mod being on does not switch this one on).
#[test]
fn the_older_mods_entry_stays_beside_it() {
    let old = r#"{"enabled": true, "options": {"activation": "Voice", "input_device": "Old mic",
        "key_ptt": 30, "muted": true, "voice_volume": 20.0}}"#;
    let text = format!(r#"{{"format": 1, "mods": {{"voice_chat": {old}}}}}"#);
    let (mut settings, report) = ModSettings::from_json_str(&text);
    assert!(report.warnings.is_empty(), "{report:?}");
    assert!(!settings.enabled(ID));
    assert_eq!(settings.text(ID, voice::INPUT_DEVICE), "");
    assert_eq!(settings.key(ID, voice::KEY_TALK), voice::DEFAULT_KEY_TALK);
    settings.set_enabled(ID, true);
    settings.set_f32(ID, voice::VOLUME, 80.0);
    let saved = settings.to_json();
    let old: Value = serde_json::from_str(old).expect("the old entry is JSON");
    assert_eq!(saved["mods"]["voice_chat"], old, "kept as it was");
    let (again, _) = ModSettings::from_json_str(&settings.to_json_string());
    assert!(again.enabled(ID));
    assert_eq!(
        again.value(ID, voice::VOLUME),
        Some(&OptionValue::Float(80.0))
    );
}
