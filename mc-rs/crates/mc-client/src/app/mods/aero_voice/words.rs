//! The voice chat's own words, for the HUD and the Voice screen: used where the server sends no
//! text of its own.

use mc_voice::{
    ByeReason, DeviceState, RefusedReason, RequestError, ResultCode, Rules, Status, Talk,
};

/// Talking to whoever is near.
pub(super) const NEARBY: &str = "Nearby";
/// The player or somebody else whispers.
pub(super) const WHISPER: &str = "Whisper";
/// Somebody speaks to everybody, and the name of a voice that is no player here.
pub(super) const ANNOUNCEMENT: &str = "Announcement";
/// The server was asked and has not answered.
pub(super) const CONNECTING: &str = "Connecting";
/// Connected, but no way for voices.
pub(super) const NO_WAY: &str = "No connection for voices";
/// The player muted the microphone.
pub(super) const MUTED: &str = "Muted";
/// The player switched the microphone on.
pub(super) const ON: &str = "Microphone on";
/// The key to talk was pressed by somebody who only listens.
pub(super) const HOW_TO_TALK: &str = "Muted. To talk, change \"Talk with\"";
/// The player muted everyone.
pub(super) const EVERYONE_MUTED: &str = "Everyone is muted";
/// The title screen, or a replay.
pub(super) const NO_SERVER: &str = "You are not on a server";
/// Somebody whose name was never seen.
pub(super) const NAMELESS: &str = "Unknown player";
/// The player invited somebody.
pub(super) const INVITED: &str = "Invitation sent";
/// The player changed a group.
pub(super) const CHANGED: &str = "Changed";

/// How the voice chat stands: the server's words where it sent some. Ours fit on the HUD.
pub(super) fn status(status: &Status) -> &str {
    match status {
        Status::Refused { text, .. } | Status::Ended { text, .. } if !text.is_empty() => text,
        Status::Off => "Voice Chat is off",
        Status::NotOffered => "This server has no voice chat",
        Status::Joining => CONNECTING,
        Status::Connected => "Connected",
        Status::Refused { reason, .. } => match reason {
            RefusedReason::Protocol => "Voice chat needs another version",
            RefusedReason::NotPermitted => "You can't use the voice chat here",
            RefusedReason::Full => "The voice chat is full",
            RefusedReason::SwitchedOff => "The voice chat is switched off here",
            RefusedReason::Other(_) => "The voice chat didn't let you in",
        },
        Status::Ended { reason, .. } => match reason {
            ByeReason::Stopped => "Voice chat stopped",
            ByeReason::Removed => "You were removed from voice chat",
            ByeReason::None | ByeReason::Other(_) => "The voice chat has ended",
        },
        Status::Failed => "Voice chat stopped working",
    }
}

/// What more there is to say about it, for the Voice screen; empty for nothing.
pub(super) fn help(status: &Status) -> &'static str {
    match status {
        Status::Refused {
            reason: RefusedReason::Protocol,
            ..
        } => "This server's voice chat is for an older or a newer Aero Client.",
        Status::Failed => "It starts again on the next server.",
        _ => "",
    }
}

/// Why the player may not speak.
pub(super) fn may_not_speak(rules: &Rules) -> &str {
    if rules.notice.is_empty() {
        "Muted by the server"
    } else {
        &rules.notice
    }
}

/// What is wrong with the microphone, `None` for one that works or may still come.
pub(super) fn microphone_trouble(device: &DeviceState) -> Option<&'static str> {
    match device {
        DeviceState::Closed | DeviceState::Opening | DeviceState::Open { .. } => None,
        DeviceState::Missing | DeviceState::Disabled => Some("No microphone"),
        DeviceState::Denied => Some("Your system blocks the microphone"),
    }
}

/// Why the player hears nobody, `None` while they would. Voices that are switched off for the
/// whole run (a test) are no trouble.
pub(super) fn output_trouble(device: &DeviceState) -> Option<&'static str> {
    match device {
        DeviceState::Missing => Some("Voices have no sound output"),
        DeviceState::Denied => Some("Your system blocks the sound output"),
        _ => None,
    }
}

/// Why nobody would hear the player, who holds a key to talk or switched the microphone on.
/// `None` while somebody would.
pub(super) fn nobody_to_talk_to(said: Talk, rules: &Rules) -> Option<&'static str> {
    if !(said.pressed || said.open || said.whisper) || said.group.is_some() {
        None
    } else if said.whisper && !rules.whisper() {
        Some("Whispering is off on this server")
    } else if !said.nearby {
        Some("You are in no group")
    } else if !rules.nearby() {
        Some("Only groups can talk here")
    } else {
        None
    }
}

/// Why the server did not do what the player asked for.
pub(super) fn did_not_work(code: ResultCode) -> &'static str {
    match code {
        ResultCode::Done => "",
        ResultCode::NotAllowed => "You can't do that here",
        ResultCode::NoSuchGroup => "This group is gone",
        ResultCode::WrongPassword => "Wrong password",
        ResultCode::Full => "This group is full",
        ResultCode::BadName => "This name isn't possible",
        ResultCode::AlreadyInGroup => "Leave your group first",
        ResultCode::NoSuchPlayer => "This player isn't in the voice chat",
        ResultCode::TooManyRequests => "That was too fast. Try again in a moment",
        ResultCode::Other(_) => "That didn't work",
        ResultCode::NoAnswer => "The server didn't answer",
    }
}

/// Why something was not even asked for.
pub(super) fn can_not(error: RequestError) -> &'static str {
    match error {
        RequestError::NotConnected => "You are not connected to a voice chat",
        RequestError::NotAllowed => "You can't do that here",
        RequestError::BadName => "This name isn't possible",
        RequestError::BadPassword => "This password isn't possible",
        RequestError::TooMany => "That was too fast. Try again in a moment",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The HUD cuts a text after 190 pixels. The longest of these has 35 letters and 180 pixels.
    #[test]
    fn the_words_for_every_state_fit_on_the_hud() {
        let refused = [
            RefusedReason::Protocol,
            RefusedReason::NotPermitted,
            RefusedReason::Full,
            RefusedReason::SwitchedOff,
            RefusedReason::Other(9),
        ];
        let ended = [
            ByeReason::Stopped,
            ByeReason::Removed,
            ByeReason::None,
            ByeReason::Other(9),
        ];
        let text = String::new;
        let refused = refused.map(|reason| Status::Refused {
            reason,
            text: text(),
        });
        let ended = ended.map(|reason| Status::Ended {
            reason,
            text: text(),
        });
        let ours = [Status::Joining, Status::Connected, Status::Failed];
        for state in refused.iter().chain(&ended).chain(&ours) {
            let words = status(state);
            assert!((1..=35).contains(&words.len()), "{words}");
        }
        for device in [DeviceState::Missing, DeviceState::Denied] {
            let words = output_trouble(&device).expect("trouble");
            assert!((1..=35).contains(&words.len()), "{words}");
        }
        assert!(HOW_TO_TALK.len() <= 35);
        assert!(!help(&Status::Failed).is_empty());
        assert!(help(&Status::Connected).is_empty());
    }
}
