//! What the viewer's Sound menu sets for each speaker of a replay: a volume, a mute, and "only this
//! one".
//!
//! It begins with the volumes and mutes of the player's own voice chat and counts for one viewing.
//! An export takes what is set at its start, so it sounds like the viewer.
//!
//! The recorded player's own voice can be in a replay twice: in the voice chat and in the
//! microphone's channel. It is never heard twice by itself: while the microphone's channel is
//! heard, the voice chat's copy is silent, until the player turns it on.

use mc_replay::voice::Speaker;
use mc_voice::{Person, MAX_VOLUME};
use uuid::Uuid;

use super::ReplayVoices;

/// Whether a speaker is silent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mute {
    Off,
    On,
    /// As long as the microphone's channel is heard: it has the same voice.
    WhileMicrophone,
}

#[derive(Debug, Clone, PartialEq)]
struct Setting {
    name: String,
    volume: f32,
    mute: Mute,
}

/// The speakers of the watched replay, as the player wants to hear them.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct People {
    /// By the speaker's number.
    settings: Vec<Setting>,
    /// Only this one is heard.
    only: Option<u16>,
    /// The speakers' numbers as the menu lists them.
    order: Vec<u16>,
    /// Somebody is to be heard in another way than before.
    changed: bool,
}

impl People {
    /// Everybody who speaks in `voices`. `known` says what the player set for an account in their
    /// own voice chat.
    pub(crate) fn new(voices: &ReplayVoices, known: impl Fn(Uuid) -> Person) -> People {
        let speakers = voices.speakers();
        let mut nameless = 0;
        let settings = speakers
            .iter()
            .map(|speaker| {
                let person = match speaker.who {
                    Speaker::Account(account) => known(Uuid::from_u128(account)),
                    _ => Person::default(),
                };
                let mute = match (speaker.is_own(), person.muted) {
                    (true, _) => Mute::WhileMicrophone,
                    (false, true) => Mute::On,
                    (false, false) => Mute::Off,
                };
                let name = match speaker.who {
                    _ if !speaker.name.is_empty() => speaker.name.clone(),
                    Speaker::Own => "Recorded player".to_owned(),
                    // What a server plays to everybody has no speaker.
                    Speaker::Number(0) => "Announcement".to_owned(),
                    _ => {
                        nameless += 1;
                        format!("Unknown player {nameless}")
                    }
                };
                Setting {
                    name,
                    volume: person.volume.clamp(0.0, MAX_VOLUME),
                    mute,
                }
            })
            .collect();
        let mut order: Vec<u16> = (0..speakers.len() as u16).collect();
        order.sort_by_key(|number| {
            let speaker = &speakers[usize::from(*number)];
            (!speaker.is_own(), std::cmp::Reverse(speaker.frames))
        });
        People {
            settings,
            only: None,
            order,
            changed: true,
        }
    }

    /// Whether anything about how they are heard changed since this was asked last.
    pub(crate) fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// The speakers as the menu lists them: the recorded player, then whoever speaks most.
    pub(crate) fn order(&self) -> &[u16] {
        &self.order
    }

    /// The name of a speaker; never empty.
    pub(crate) fn name(&self, speaker: u16) -> &str {
        self.settings
            .get(usize::from(speaker))
            .map_or("", |setting| setting.name.as_str())
    }

    /// The replay's player list calls them `name`.
    pub(crate) fn set_name(&mut self, speaker: u16, name: &str) {
        if let Some(setting) = self.settings.get_mut(usize::from(speaker)) {
            if !name.is_empty() && setting.name != name {
                name.clone_into(&mut setting.name);
            }
        }
    }

    /// How a speaker is heard, while the microphone's channel is heard or not. Everybody is silent
    /// but the one who was chosen with "only this one".
    pub(crate) fn person(&self, speaker: u16, microphone: bool) -> Person {
        let Some(setting) = self.settings.get(usize::from(speaker)) else {
            return Person::default();
        };
        let muted = match self.only {
            Some(only) => only != speaker,
            None => match setting.mute {
                Mute::Off => false,
                Mute::On => true,
                Mute::WhileMicrophone => microphone,
            },
        };
        Person {
            volume: setting.volume,
            muted,
        }
    }

    /// Whether a speaker is silent only because the microphone's channel has their voice.
    pub(crate) fn is_doubled(&self, speaker: u16, microphone: bool) -> bool {
        let setting = self.settings.get(usize::from(speaker));
        microphone
            && self.only.is_none()
            && setting.is_some_and(|setting| setting.mute == Mute::WhileMicrophone)
    }

    /// The player set a speaker's volume and mute.
    pub(crate) fn set(&mut self, speaker: u16, muted: bool, volume: f32, microphone: bool) {
        let was = self.person(speaker, microphone).muted;
        let Some(setting) = self.settings.get_mut(usize::from(speaker)) else {
            return;
        };
        if volume.is_finite() {
            setting.volume = volume.clamp(0.0, MAX_VOLUME);
        }
        // A new volume alone leaves the rule for a voice that is there twice as it is.
        if muted != was {
            setting.mute = if muted { Mute::On } else { Mute::Off };
            // Whoever mutes or unmutes somebody is done with hearing only one.
            self.only = None;
        }
        self.changed = true;
    }

    /// Hear only this speaker, or everybody again.
    pub(crate) fn set_only(&mut self, speaker: Option<u16>) {
        self.only = speaker.filter(|speaker| usize::from(*speaker) < self.settings.len());
        self.changed = true;
    }

    /// Who is heard alone.
    pub(crate) fn only(&self) -> Option<u16> {
        self.only
    }
}

#[cfg(test)]
mod tests {
    use mc_replay::voice::Roster;
    use mc_replay::RecordStore;

    use super::super::tests::{frame, person, record, roster_records, KIM, ROBIN};
    use super::*;

    /// The recorded player Alex says little, Kim most, and a stranger without a name a word.
    fn replay() -> ReplayVoices {
        let mut there = Roster::default();
        there.people.insert(Speaker::Own, person("Alex", 10));
        there.people.insert(ROBIN, person("Robin", 11));
        there.people.insert(KIM, person("Kim", 12));
        let mut records = roster_records(0, &there);
        let said = [
            (ROBIN, 20),
            (Speaker::Number(7), 1),
            (KIM, 60),
            (Speaker::Own, 5),
            (Speaker::Number(0), 2),
        ];
        for (speaker, frames) in said {
            for n in 0..frames {
                records.push(record(u64::from(n) * 20_000, &frame(speaker, n)));
            }
        }
        ReplayVoices::index(&RecordStore::from_records(records))
    }

    fn heard(people: &People, microphone: bool) -> Vec<&str> {
        let heard = |speaker: &&u16| !people.person(**speaker, microphone).muted;
        let order = people.order().iter().filter(heard);
        order.map(|speaker| people.name(*speaker)).collect()
    }

    fn number(people: &People, name: &str) -> u16 {
        let mut order = people.order().iter().copied();
        order.find(|n| people.name(*n) == name).expect("is there")
    }

    #[test]
    fn the_recorded_player_comes_first_and_everybody_has_a_name() {
        let people = People::new(&replay(), |_| Person::default());
        assert_eq!(
            heard(&people, false),
            ["Alex", "Kim", "Robin", "Announcement", "Unknown player 1"]
        );
    }

    /// The own voice is there twice: it is heard once, whichever channel is on.
    #[test]
    fn the_own_voice_is_never_heard_twice_by_itself() {
        let mut people = People::new(&replay(), |_| Person::default());
        let alex = number(&people, "Alex");
        assert!(!people.person(alex, false).muted);
        assert!(people.person(alex, true).muted);
        assert!(people.is_doubled(alex, true) && !people.is_doubled(alex, false));
        // Another volume does not turn it on.
        people.set(alex, true, 1.5, true);
        assert!(people.is_doubled(alex, true));
        assert_eq!(people.person(alex, false).volume, 1.5);
        // The player does, and then it stays on.
        people.set(alex, false, 1.5, true);
        assert!(!people.person(alex, true).muted && !people.is_doubled(alex, true));
        // And off is off, with the microphone's channel or without.
        people.set(alex, true, 1.5, true);
        assert!(people.person(alex, false).muted && !people.is_doubled(alex, true));
        // Kim's voice is there once, whatever the microphone does.
        assert!(!people.person(number(&people, "Kim"), true).muted);
    }

    #[test]
    fn only_one_is_heard_until_somebody_is_muted_or_unmuted() {
        let mut people = People::new(&replay(), |_| Person::default());
        let (alex, robin, kim) = (
            number(&people, "Alex"),
            number(&people, "Robin"),
            number(&people, "Kim"),
        );
        people.set(kim, true, 1.0, false);
        people.set_only(Some(robin));
        assert_eq!(heard(&people, false), ["Robin"]);
        // Louder or quieter changes nothing of it.
        people.set(robin, false, 2.0, false);
        assert_eq!(heard(&people, false), ["Robin"]);
        people.set_only(None);
        assert_eq!(
            heard(&people, false),
            ["Alex", "Robin", "Announcement", "Unknown player 1"]
        );
        // The own voice alone is heard although the microphone has it too.
        people.set_only(Some(alex));
        assert_eq!(heard(&people, true), ["Alex"]);
        // Kim too: with everybody else again.
        people.set(kim, false, 1.0, false);
        assert_eq!(people.only(), None);
        assert_eq!(heard(&people, false).len(), 5);
        // Nobody of this replay.
        people.set_only(Some(900));
        assert_eq!(people.only(), None);
        people.set(900, true, 1.0, false);
    }

    /// Volumes and mutes of the player's own voice chat, as far as they are about these people.
    #[test]
    fn it_begins_with_the_volumes_of_the_voice_chat() {
        let known = |account: Uuid| match Speaker::Account(account.as_u128()) {
            ROBIN => Person {
                volume: 0.5,
                muted: false,
            },
            _ => Person {
                volume: 9.0,
                muted: true,
            },
        };
        let people = People::new(&replay(), known);
        let of = |name| people.person(number(&people, name), false);
        assert_eq!((of("Robin").volume, of("Robin").muted), (0.5, false));
        assert_eq!((of("Kim").volume, of("Kim").muted), (MAX_VOLUME, true));
        assert_eq!((of("Alex").volume, of("Alex").muted), (1.0, false));
        assert_eq!(of("Unknown player 1"), Person::default());
    }

    /// The list of the players has the last word on a name, but never an empty one.
    #[test]
    fn names_follow_the_player_list() {
        let mut people = People::new(&replay(), |_| Person::default());
        let robin = number(&people, "Robin");
        people.set_name(robin, "Rio");
        people.set_name(robin, "");
        people.set_name(901, "Nobody");
        assert_eq!(people.name(robin), "Rio");
        assert_eq!(people.name(901), "");
    }
}
