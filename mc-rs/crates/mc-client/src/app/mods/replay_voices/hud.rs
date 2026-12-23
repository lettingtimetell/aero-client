//! Who is talking in the watched replay: for the Voice Chat mod's list on the screen, for the
//! speakers beside the names in the world, and for the marks in the viewer's Sound menu.
//!
//! It comes from the replay's frames, not from what is played: it is right while the replay stands
//! still, in slow motion, with every voice muted, and in every picture of an exported video. How
//! loud somebody is comes from their packets, unpacked once more for the meter alone.

use mc_replay::voice::{tidy_name, Reason, Speaker};
use mc_replay::RecordStore;
use mc_voice::{Kind, PacketMeter};
use uuid::Uuid;

use super::super::super::Client;
use super::super::aero_voice::hud::Heard;
use super::super::x9_aa::LOCAL_PLAYER_KEY;
use super::people::People;
use super::{ReplayVoices, TalksNow};

/// How many packets a meter gets when it begins in the middle of a talk.
const MEASURED_FIRST: usize = 3;

/// Somebody who is talking.
pub(crate) struct Talker {
    /// Who, and how.
    pub(crate) talk: TalksNow,
    /// How loud, 0 to 1.
    pub(crate) level: f32,
    meter: PacketMeter,
    /// The last frame the meter got.
    measured: Option<usize>,
}

/// Who is talking now, the one who began first at the front.
#[derive(Default)]
pub(crate) struct Talkers {
    talking: Vec<Talker>,
    found: Vec<TalksNow>,
}

impl std::fmt::Debug for Talkers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let talking = self.talking.iter().map(|talker| talker.talk.speaker);
        f.debug_list().entries(talking).finish()
    }
}

impl std::ops::Deref for Talkers {
    type Target = [Talker];

    fn deref(&self) -> &[Talker] {
        &self.talking
    }
}

impl Talkers {
    /// Look at who talks at `time`, and say whether there is somebody new. The same time finds the
    /// same people; whoever goes on talking keeps their place in the list.
    pub(crate) fn follow(
        &mut self,
        voices: &ReplayVoices,
        records: &RecordStore,
        time: u64,
    ) -> bool {
        let Talkers { talking, found } = self;
        voices.talking_at(records, time, found);
        talking.retain(|talker| found.iter().any(|now| now.speaker == talker.talk.speaker));
        let went_on = talking.len();
        for now in found {
            match talking.iter_mut().find(|t| t.talk.speaker == now.speaker) {
                Some(talker) => talker.talk = *now,
                None => talking.push(Talker {
                    talk: *now,
                    level: 0.0,
                    meter: PacketMeter::new(),
                    measured: None,
                }),
            }
        }
        let new = talking.len() > went_on;
        for talker in talking {
            talker.measure(voices, records);
        }
        new
    }

    /// Nobody: another replay, or one without voices.
    pub(crate) fn clear(&mut self) {
        self.talking.clear();
    }

    /// How loud `speaker` is, 0 to 1; `None` for whoever is silent.
    pub(crate) fn level(&self, speaker: u16) -> Option<f32> {
        let mut talking = self.talking.iter();
        let talker = talking.find(|talker| talker.talk.speaker == speaker)?;
        Some(talker.level)
    }
}

impl Talker {
    /// Give the meter the packets up to the one that is heard now.
    fn measure(&mut self, voices: &ReplayVoices, records: &RecordStore) {
        if self.measured == Some(self.talk.frame) {
            return;
        }
        let frames = voices.last_frames(self.talk.speaker, self.talk.frame, MEASURED_FIRST);
        // The frames after the last one, if that is close; from here on otherwise.
        let last = frames
            .iter()
            .position(|frame| Some(*frame) == self.measured);
        if last.is_none() {
            self.meter = PacketMeter::new();
        }
        for frame in &frames[last.map_or(0, |last| last + 1)..] {
            if let Some(kept) = voices.frame(records, *frame) {
                self.level = self.meter.take(kept.frame.packet);
            }
        }
        self.measured = Some(self.talk.frame);
    }
}

/// The list of who talks, as the Voice Chat mod shows it. Whoever is muted for this viewing is not
/// in it.
pub(crate) fn fill(
    heard: &mut Vec<Heard>,
    talkers: &Talkers,
    voices: &ReplayVoices,
    people: &People,
    time: u64,
) {
    let mut shown = 0;
    for Talker { talk, level, .. } in talkers.iter() {
        // A voice that is there twice is heard, in one channel or the other.
        if people.person(talk.speaker, false).muted {
            continue;
        }
        if shown == heard.len() {
            heard.push(Heard::default());
        }
        let speaker = &voices.speakers()[usize::from(talk.speaker)];
        let entity = if speaker.is_own() {
            Some(LOCAL_PLAYER_KEY)
        } else {
            speaker.entity_at(time)
        };
        let kind = match talk.reason {
            Reason::Nearby => Kind::Nearby,
            Reason::Group => Kind::Group,
            Reason::Announcement => Kind::Announcement,
        };
        let how = (kind, talk.whisper, voices.group_name(talk.group, time));
        heard[shown].tell(entity, people.name(talk.speaker), how, *level);
        shown += 1;
    }
    heard.truncate(shown);
}

impl Client {
    /// The names of the replay's player list for the speakers who are in it, by their accounts:
    /// a server may show other names there than the voice chat has.
    pub(crate) fn replay_voice_names(&self, voices: &ReplayVoices, people: &mut People) {
        let players = self
            .session
            .as_ref()
            .map(|session| &session.state().players);
        for (number, speaker) in (0..).zip(voices.speakers()) {
            let account = match speaker.who {
                Speaker::Account(account) => Some(Uuid::from_u128(account)),
                Speaker::Own => {
                    let Some(meta) = self.replay_meta() else {
                        continue;
                    };
                    people.set_name(number, &tidy_name(&meta.player_name));
                    Uuid::parse_str(&meta.player_uuid).ok()
                }
                Speaker::Number(_) => None,
            };
            let listed = account.and_then(|account| players?.get(&account));
            if let Some(player) = listed {
                people.set_name(number, &player.username);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use mc_replay::voice::{Group, Roster, VoiceFrame};
    use mc_ui::modhud::elements::voice::VoiceKind;
    use mc_voice::Person;

    use super::super::tests::{frame, person, record, roster_records, KIM, ROBIN};
    use super::*;

    /// Alex, who recorded, and Robin talk at once from 1 s on, Kim whispers from 2 s to 3 s.
    fn replay() -> (RecordStore, ReplayVoices) {
        let mut there = Roster::default();
        there.people.insert(Speaker::Own, person("Alex", 10));
        there.people.insert(ROBIN, person("Robin", 11));
        there.people.insert(KIM, person("Kim", 12));
        let blue = Group {
            name: "Blue".to_owned(),
            ..Group::default()
        };
        there.groups.insert(3, blue);
        let mut records = roster_records(0, &there);
        for n in 50..200u16 {
            let time = u64::from(n) * 20_000;
            records.push(record(time, &frame(Speaker::Own, n)));
            let in_group = VoiceFrame {
                reason: Reason::Group,
                group: 3,
                range: 0,
                ..frame(ROBIN, n)
            };
            records.push(record(time, &in_group));
            if (100..150).contains(&n) {
                let whisper = VoiceFrame {
                    whisper: true,
                    ..frame(KIM, n)
                };
                records.push(record(time, &whisper));
            }
        }
        let records = RecordStore::from_records(records);
        let voices = ReplayVoices::index(&records);
        (records, voices)
    }

    fn list(heard: &[Heard]) -> Vec<(&str, &str, VoiceKind, Option<i32>)> {
        heard
            .iter()
            .map(|heard| {
                let talker = &heard.talker;
                (&*talker.name, &*talker.how, talker.kind, heard.entity)
            })
            .collect()
    }

    #[test]
    fn the_list_says_who_talks_and_how() {
        let (records, voices) = replay();
        let mut people = People::new(&voices, |_| Person::default());
        let mut talkers = Talkers::default();
        let mut heard = Vec::new();
        let mut at = |people: &People, time: u64| {
            talkers.follow(&voices, &records, time);
            fill(&mut heard, &talkers, &voices, people, time);
            let all = list(&heard);
            all.iter()
                .map(|(name, how, kind, entity)| {
                    (name.to_string(), how.to_string(), *kind, *entity)
                })
                .collect::<Vec<_>>()
        };
        let alex = || {
            let me = Some(LOCAL_PLAYER_KEY);
            ("Alex".to_owned(), String::new(), VoiceKind::Nearby, me)
        };
        let robin = || {
            let blue = "Blue".to_owned();
            ("Robin".to_owned(), blue, VoiceKind::Group, Some(11))
        };
        assert_eq!(at(&people, 500_000), []);
        assert_eq!(at(&people, 1_500_000), [alex(), robin()]);
        let kim = at(&people, 2_500_000)
            .into_iter()
            .find(|(name, ..)| name == "Kim")
            .expect("Kim whispers");
        assert_eq!((kim.1.as_str(), kim.3), ("Whisper", Some(12)));
        // Going back is like coming from anywhere else.
        assert_eq!(at(&people, 1_500_000), [alex(), robin()]);
        assert_eq!(at(&people, 5_000_000), []);
        // The muted one is not in it; the own voice is, also while the microphone has it.
        let robin_number = people.order().iter().copied();
        let robin_number = robin_number
            .into_iter()
            .find(|n| people.name(*n) == "Robin")
            .expect("Robin");
        people.set(robin_number, true, 1.0, true);
        assert_eq!(at(&people, 1_500_000), [alex()]);
    }

    /// Two who talk at once begin their frames at different moments: the list stays as it is.
    #[test]
    fn whoever_goes_on_talking_keeps_their_place() {
        let mut records = Vec::new();
        for n in 0..100u16 {
            let time = u64::from(n) * 20_000;
            records.push(record(time, &frame(ROBIN, n)));
            if n >= 10 {
                records.push(record(time + 10_000, &frame(KIM, n)));
            }
        }
        let records = RecordStore::from_records(records);
        let voices = ReplayVoices::index(&records);
        let mut talkers = Talkers::default();
        for time in (400_000..1_900_000).step_by(7_000) {
            talkers.follow(&voices, &records, time);
            let order: Vec<u16> = talkers.iter().map(|t| t.talk.speaker).collect();
            assert_eq!(order, [0, 1], "at {time}");
        }
        assert_eq!(talkers.level(0), Some(0.0), "packets without a sound");
        assert_eq!(talkers.level(2), None);
    }
}
