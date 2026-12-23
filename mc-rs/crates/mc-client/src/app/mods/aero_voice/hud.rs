//! What the voice chat shows while the player plays: their own microphone, who is talking, and
//! the speaker beside a talker's name in the world.
//!
//! The list of who is heard ([`Heard`]) is plain data. It comes from the server's voice chat; a
//! replay with voices can fill the same list, and everything here shows it the same way.

use mc_ui::modhud::elements::voice::{VoiceKind, VoiceMicrophoneState, VoiceTalker};
use mc_voice::{DeviceState, Kind, MicrophoneReading, Rules, Status, Talk, Talking, VoiceChat};

use super::super::super::Client;
use super::super::x9_aa::LOCAL_PLAYER_KEY;
use super::kept::Kept;
use super::{words, VoiceState};

/// Somebody who is heard now.
#[derive(Debug, Clone, Default)]
pub(crate) struct Heard {
    /// Their entity in the world, if they have one.
    pub(crate) entity: Option<i32>,
    /// What the HUD's list says about them.
    pub(crate) talker: VoiceTalker,
    /// The player muted them: the server still sends them, but nothing shows it.
    pub(crate) hidden: bool,
    /// Whom and what the texts above were looked up for.
    about: Option<(u16, Kind, u16, bool)>,
}

impl Heard {
    /// Somebody who talks in a watched replay.
    pub(crate) fn tell(
        &mut self,
        entity: Option<i32>,
        name: &str,
        (kind, whisper, group): (Kind, bool, &str),
        level: f32,
    ) {
        self.entity = entity;
        self.hidden = false;
        self.about = None;
        let talker = &mut self.talker;
        talker.level = level;
        talker.kind = shown_kind(kind);
        name.clone_into(&mut talker.name);
        let how = match kind {
            Kind::Nearby if whisper => words::WHISPER,
            Kind::Nearby => "",
            Kind::Group => group,
            Kind::Announcement if name == words::ANNOUNCEMENT => "",
            Kind::Announcement => words::ANNOUNCEMENT,
        };
        how.clone_into(&mut talker.how);
    }
}

fn shown_kind(kind: Kind) -> VoiceKind {
    match kind {
        Kind::Nearby => VoiceKind::Nearby,
        Kind::Group => VoiceKind::Group,
        Kind::Announcement => VoiceKind::Announcement,
    }
}

/// Follow who is talking: the levels, and the names of whoever is new. `again` looks every name up
/// once more (once a tick: names, groups and mutes can change while somebody talks).
pub(super) fn follow(heard: &mut Vec<Heard>, chat: &VoiceChat, kept: &Kept, again: bool) {
    let talking = chat.talking();
    heard.resize_with(talking.len(), Heard::default);
    for (heard, talking) in heard.iter_mut().zip(talking) {
        heard.talker.level = talking.level;
        let about = (talking.id, talking.kind, talking.group, talking.whisper);
        if again || heard.about != Some(about) {
            heard.about = Some(about);
            look_up(heard, talking, chat, kept);
        }
    }
}

fn look_up(heard: &mut Heard, talking: &Talking, chat: &VoiceChat, kept: &Kept) {
    let player = chat.player(talking.id);
    heard.entity = player.map(|player| player.entity);
    heard.hidden = player.is_some_and(|player| {
        let (percent, muted) = kept.person(player.uuid);
        muted || percent == 0
    });
    let talker = &mut heard.talker;
    talker.name.clear();
    talker.name.push_str(match player {
        Some(player) => &player.name,
        None => words::ANNOUNCEMENT,
    });
    talker.kind = shown_kind(talking.kind);
    let how = match talking.kind {
        Kind::Nearby => talking.whisper.then_some(words::WHISPER),
        Kind::Group => chat.group(talking.group).map(|group| group.name.as_str()),
        Kind::Announcement => player.map(|_| words::ANNOUNCEMENT),
    };
    talker.how.clear();
    talker.how.push_str(how.unwrap_or_default());
}

/// All that says how the player's own microphone stands.
pub(super) struct Own<'a> {
    pub(super) status: &'a Status,
    /// The server refused or ended the voice chat a moment ago.
    pub(super) just_ended: bool,
    /// Connected, but for a while voices can't travel.
    pub(super) no_way: bool,
    pub(super) rules: &'a Rules,
    /// The player only listens.
    pub(super) listens: bool,
    /// They pressed the key to talk all the same.
    pub(super) wants_to_talk: bool,
    pub(super) muted: bool,
    pub(super) deafened: bool,
    /// What the voices play on.
    pub(super) output: &'a DeviceState,
    pub(super) reading: &'a MicrophoneReading,
    /// What the keys say.
    pub(super) said: Talk,
}

/// How the player's own microphone stands, the worst first, with the words for it in `text`.
/// `None`: there is nothing to show. `group` names a group.
pub(super) fn own(
    facts: &Own<'_>,
    group: impl Fn(u16) -> Option<String>,
    text: &mut String,
) -> Option<VoiceMicrophoneState> {
    use VoiceMicrophoneState as State;
    text.clear();
    let mut is = |state: State, words: &str| {
        text.push_str(words);
        Some(state)
    };
    match facts.status {
        Status::Off | Status::NotOffered => return None,
        Status::Joining => return is(State::Silent, words::CONNECTING),
        Status::Connected => {}
        over => {
            return if facts.just_ended {
                is(State::Trouble, words::status(over))
            } else {
                None
            };
        }
    }
    if facts.no_way {
        return is(State::Trouble, words::NO_WAY);
    }
    if facts.deafened {
        return is(State::EveryoneMuted, words::EVERYONE_MUTED);
    }
    if let Some(trouble) = words::output_trouble(facts.output).filter(|_| !facts.reading.sending) {
        return is(State::Trouble, trouble);
    }
    if facts.listens {
        return if facts.wants_to_talk {
            is(State::Muted, words::HOW_TO_TALK)
        } else {
            Some(State::Listening)
        };
    }
    if !facts.rules.may_speak() {
        return is(State::Trouble, words::may_not_speak(facts.rules));
    }
    if facts.muted {
        return is(State::Muted, words::MUTED);
    }
    if let Some(trouble) = words::microphone_trouble(&facts.reading.device) {
        return is(State::Trouble, trouble);
    }
    if !facts.reading.sending {
        let nobody = words::nobody_to_talk_to(facts.said, facts.rules);
        return if facts.said.open {
            is(State::On, nobody.unwrap_or(words::ON))
        } else {
            is(State::Silent, nobody.unwrap_or_default())
        };
    }
    let target = facts.reading.target;
    if target.whisper {
        return is(State::Talking, words::WHISPER);
    }
    if target.nearby {
        is(State::Talking, words::NEARBY);
    }
    if let Some(name) = target.group.and_then(group) {
        if !text.is_empty() {
            text.push_str(" + ");
        }
        text.push_str(&name);
    }
    Some(State::Talking)
}

impl VoiceState {
    /// The speaker beside the name of `entity`: how loud it is and its color. `None` for whoever
    /// is silent. The player's own name, where one is drawn, is [`LOCAL_PLAYER_KEY`]'s.
    pub(crate) fn speaker_beside(&self, entity: i32) -> Option<(f32, u32)> {
        if let Some(talking) = &self.replay {
            return beside(talking, entity);
        }
        if !self.setup.name_icon {
            return None;
        }
        if entity == LOCAL_PLAYER_KEY {
            let reading = self.chat.microphone();
            let kind = if reading.target.nearby {
                VoiceKind::Nearby
            } else {
                VoiceKind::Group
            };
            return reading
                .sending
                .then(|| (mc_voice::meter(reading.level_db), kind.color()));
        }
        beside(&self.heard, entity)
    }
}

fn beside(heard: &[Heard], entity: i32) -> Option<(f32, u32)> {
    let mut heard = heard.iter();
    let heard = heard.find(|heard| heard.entity == Some(entity) && !heard.hidden)?;
    Some((heard.talker.level, heard.talker.kind.color()))
}

/// The HUD's list of whoever is heard.
fn list(shown: &mut Vec<VoiceTalker>, heard: &[Heard]) {
    let mut count = 0;
    for heard in heard.iter().filter(|heard| !heard.hidden) {
        if count == shown.len() {
            shown.push(VoiceTalker::default());
        }
        let place = &mut shown[count];
        place.name.clone_from(&heard.talker.name);
        place.how.clone_from(&heard.talker.how);
        place.kind = heard.talker.kind;
        place.level = heard.talker.level;
        count += 1;
    }
    shown.truncate(count);
}

impl Client {
    /// `fill_hud_data`'s Voice Chat step. A `bool` while the mod is off.
    pub(crate) fn voice_fill_hud(&mut self) {
        let hud = &mut self.mods.hud_data.voice;
        let voice = &self.voice;
        if let Some(talking) = &voice.replay {
            hud.microphone = None;
            list(&mut hud.talking, talking);
            return;
        }
        if !voice.is_on() {
            if hud.microphone.is_some() || !hud.talking.is_empty() {
                *hud = Default::default();
            }
            return;
        }
        let chat = &voice.chat;
        let reading = chat.microphone();
        let facts = Own {
            status: voice.status(),
            just_ended: voice.just_ended(),
            no_way: voice.no_way(),
            rules: chat.rules(),
            listens: voice.only_listens(),
            wants_to_talk: voice.wants_to_talk(),
            muted: chat.is_muted(),
            deafened: chat.is_deafened(),
            output: chat.output(),
            reading,
            said: voice.said,
        };
        let name = |id| chat.group(id).map(|group| group.name.clone());
        let microphone = hud.microphone.get_or_insert_with(Default::default);
        match own(&facts, name, &mut microphone.text) {
            Some(state) => {
                microphone.state = state;
                microphone.level = mc_voice::meter(reading.level_db);
            }
            None => hud.microphone = None,
        }
        list(&mut hud.talking, &voice.heard);
    }
}

#[cfg(test)]
mod tests {
    use mc_voice::{ByeReason, DeviceState, RefusedReason, Target};

    use super::*;

    fn rules(flags: u16) -> Rules {
        Rules {
            flags,
            ..Rules::default()
        }
    }

    const FREE: u16 = Rules::MAY_SPEAK | Rules::NEARBY | Rules::WHISPER | Rules::GROUPS;

    /// An ordinary moment: connected, and nobody holds a key.
    fn moment<'a>(rules: &'a Rules, reading: &'a MicrophoneReading) -> Own<'a> {
        Own {
            status: &Status::Connected,
            just_ended: false,
            no_way: false,
            rules,
            listens: false,
            wants_to_talk: false,
            muted: false,
            deafened: false,
            output: &DeviceState::Closed,
            reading,
            said: Talk::default(),
        }
    }

    /// What the HUD says then. The group 4 is called Builders.
    fn says(facts: &Own<'_>) -> (VoiceMicrophoneState, String) {
        let mut text = "old words".to_owned();
        let name = |id: u16| (id == 4).then(|| "Builders".to_owned());
        let state = own(facts, name, &mut text).expect("shown");
        (state, text)
    }

    #[test]
    fn nothing_is_shown_without_voice_chat() {
        let (free, silent) = (rules(FREE), MicrophoneReading::default());
        let refused = Status::Refused {
            reason: RefusedReason::Full,
            text: String::new(),
        };
        // A refusal is news for a moment only.
        for status in [Status::Off, Status::NotOffered, refused, Status::Failed] {
            let facts = Own {
                status: &status,
                muted: true,
                deafened: true,
                ..moment(&free, &silent)
            };
            let mut text = "old words".to_owned();
            assert_eq!(own(&facts, |_| None, &mut text), None);
            assert_eq!(text, "");
        }
    }

    /// Who only listens sees that, whatever the server says about speaking, and pressing the key
    /// to talk says how to change it.
    #[test]
    fn a_listener_is_told_how_to_talk() {
        use VoiceMicrophoneState::{EveryoneMuted, Listening, Muted, Trouble};
        let silent = MicrophoneReading::default();
        for rules in [rules(FREE), rules(0)] {
            let listener = || Own {
                listens: true,
                muted: true,
                ..moment(&rules, &silent)
            };
            assert_eq!(says(&listener()), (Listening, String::new()));
            let asks = Own {
                wants_to_talk: true,
                ..listener()
            };
            assert_eq!(says(&asks), (Muted, words::HOW_TO_TALK.to_owned()));
            // They hear nobody: that is worse.
            let missing = DeviceState::Missing;
            let deaf = Own {
                output: &missing,
                ..listener()
            };
            let words = "Voices have no sound output".to_owned();
            assert_eq!(says(&deaf), (Trouble, words));
            let everyone = Own {
                deafened: true,
                ..deaf
            };
            assert_eq!(says(&everyone).0, EveryoneMuted);
        }
    }

    /// A microphone that is switched on is never shown as a silent one.
    #[test]
    fn a_microphone_that_is_switched_on_says_so() {
        use VoiceMicrophoneState::{On, Talking};
        let (free, silent) = (rules(FREE), MicrophoneReading::default());
        let said = Talk {
            open: true,
            nearby: true,
            ..Talk::default()
        };
        let on = |reading| Own {
            said,
            ..moment(&free, reading)
        };
        assert_eq!(says(&on(&silent)), (On, "Microphone on".to_owned()));
        let sending = MicrophoneReading {
            sending: true,
            target: Target {
                nearby: true,
                ..Target::default()
            },
            ..MicrophoneReading::default()
        };
        assert_eq!(says(&on(&sending)), (Talking, "Nearby".to_owned()));
        let nobody = Own {
            said: Talk {
                nearby: false,
                ..said
            },
            ..on(&silent)
        };
        assert_eq!(says(&nobody), (On, "You are in no group".to_owned()));
    }

    #[test]
    fn a_refusal_and_the_end_are_said_in_the_servers_words_first() {
        use VoiceMicrophoneState::Trouble;
        let (free, silent) = (rules(FREE), MicrophoneReading::default());
        let with = |status: &Status| {
            says(&Own {
                status,
                just_ended: true,
                ..moment(&free, &silent)
            })
        };
        let refused = |text: &str| Status::Refused {
            reason: RefusedReason::Full,
            text: text.to_owned(),
        };
        assert_eq!(
            with(&refused("Come back later")),
            (Trouble, "Come back later".to_owned())
        );
        assert_eq!(
            with(&refused("")),
            (Trouble, "The voice chat is full".to_owned())
        );
        let ended = Status::Ended {
            reason: ByeReason::Stopped,
            text: String::new(),
        };
        assert_eq!(with(&ended), (Trouble, "Voice chat stopped".to_owned()));
        assert_eq!(with(&Status::Failed).0, Trouble);
        assert_eq!(with(&Status::Joining).0, VoiceMicrophoneState::Silent);
    }

    /// The worst thing wins: what the player hears first explains why nobody answers.
    #[test]
    fn the_states_come_in_their_order() {
        use VoiceMicrophoneState as S;
        let (free, silent) = (rules(FREE), MicrophoneReading::default());
        let ordinary = || moment(&free, &silent);
        assert_eq!(says(&ordinary()), (S::Silent, String::new()));
        let muted = Own {
            muted: true,
            ..ordinary()
        };
        assert_eq!(says(&muted).0, S::Muted);

        let told_why = Rules {
            notice: "You are muted: spam".to_owned(),
            ..rules(FREE & !Rules::MAY_SPEAK)
        };
        let by_server = || Own {
            muted: true,
            ..moment(&told_why, &silent)
        };
        let words_of_the_server = "You are muted: spam".to_owned();
        assert_eq!(says(&by_server()), (S::Trouble, words_of_the_server));
        let deafened = || Own {
            deafened: true,
            ..by_server()
        };
        assert_eq!(says(&deafened()).0, S::EveryoneMuted);
        let no_way = Own {
            no_way: true,
            ..deafened()
        };
        assert_eq!(says(&no_way), (S::Trouble, words::NO_WAY.to_owned()));

        let told_nothing = rules(FREE & !Rules::MAY_SPEAK);
        let (_, text) = says(&moment(&told_nothing, &silent));
        assert_eq!(text, "Muted by the server");
    }

    #[test]
    fn a_microphone_that_does_not_work_says_why() {
        let free = rules(FREE);
        for (device, works) in [
            (DeviceState::Closed, true),
            (DeviceState::Opening, true),
            (
                DeviceState::Open {
                    name: "Microphone".to_owned(),
                    instead: true,
                },
                true,
            ),
            (DeviceState::Missing, false),
            (DeviceState::Denied, false),
            (DeviceState::Disabled, false),
        ] {
            let reading = MicrophoneReading {
                device: device.clone(),
                ..MicrophoneReading::default()
            };
            let (state, text) = says(&moment(&free, &reading));
            assert_eq!(
                state == VoiceMicrophoneState::Silent,
                works,
                "{device:?}: {text}"
            );
            assert_eq!(text.is_empty(), works);
        }
    }

    #[test]
    fn talking_says_to_whom() {
        let free = rules(FREE);
        let to = |nearby, group, whisper| {
            let reading = MicrophoneReading {
                sending: true,
                target: Target {
                    nearby,
                    group,
                    whisper,
                },
                ..MicrophoneReading::default()
            };
            let (state, text) = says(&moment(&free, &reading));
            assert_eq!(state, VoiceMicrophoneState::Talking);
            text
        };
        assert_eq!(to(true, None, false), "Nearby");
        assert_eq!(to(true, Some(4), false), "Nearby + Builders");
        assert_eq!(to(false, Some(4), false), "Builders");
        assert_eq!(to(false, Some(9), false), "", "a group that is gone");
        assert_eq!(to(true, None, true), "Whisper");
    }

    /// A key that reaches nobody says why, instead of leaving the player to wonder.
    #[test]
    fn a_key_that_reaches_nobody_says_why() {
        let silent = MicrophoneReading::default();
        let pressed = |said: Talk, flags: u16| {
            let rules = rules(flags);
            let (state, text) = says(&Own {
                said,
                ..moment(&rules, &silent)
            });
            assert_eq!(state, VoiceMicrophoneState::Silent);
            text
        };
        let talk = Talk {
            pressed: true,
            open: false,
            whisper: false,
            nearby: true,
            group: None,
        };
        assert_eq!(pressed(talk, FREE), "", "it opens in a moment");
        let to_group = Talk {
            nearby: false,
            ..talk
        };
        assert_eq!(pressed(to_group, FREE), "You are in no group");
        let whisper = Talk {
            whisper: true,
            ..talk
        };
        let quiet = pressed(whisper, FREE & !Rules::WHISPER);
        assert_eq!(quiet, "Whispering is off on this server");
        assert_eq!(
            pressed(talk, FREE & !Rules::NEARBY),
            "Only groups can talk here"
        );
        let released = Talk {
            pressed: false,
            ..to_group
        };
        assert_eq!(pressed(released, FREE), "");
    }
}
