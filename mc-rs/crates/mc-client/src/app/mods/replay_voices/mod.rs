//! The voice chat in a replay: who speaks when, played again as it was heard.
//!
//! A recording keeps every voice as the Opus packets it travelled in, each voice on its own
//! ([`mc_replay::voice`]). When a replay opens, [`ReplayVoices::index`] lists its frames by the
//! time their sound begins and gives every speaker a number of their own, whatever the voice ids
//! were in the sessions it was recorded in. Nothing after that depends on how the replay reached
//! its time: a seek only looks up another place in the list.
//!
//! * [`play`] turns the frames into sound with [`mc_voice::Playback`], the chain live voices go
//!   through, in blocks of 10 ms of replay time. The viewer and the exporter use the same player,
//!   so an export sounds like the viewer. [`recorded`] does the same for the microphone's and the
//!   desktop's channel.
//! * [`tape`] plays the viewer's blocks at the speed of the picture, in step with it.
//! * [`scene`] says where the heads are and what stands between them: the bodies the replay
//!   shows, heard from the camera (or by the recorded player's ears, if the viewer chose that).
//! * [`people`] is what the viewer's Sound menu sets: a volume, a mute and "only this one" for each
//!   speaker. It begins with the volumes of the player's own voice chat.
//! * [`hud`] shows who is talking, in the Voice Chat mod's list and beside the names.
//!
//! A replay is a file somebody can send around: speakers are counted up to a limit, names are
//! cleaned by the decoder, and a frame that makes no sense is left out.

#[cfg(test)]
mod client_checks;
pub(crate) mod hud;
pub(crate) mod people;
pub(crate) mod play;
pub(crate) mod recorded;
pub(crate) mod scene;
pub(crate) mod tape;

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};

use mc_replay::voice::{Reason, Rules, Speaker, VoiceFrame, VoiceRecord, KIND};
use mc_replay::{RecordStore, ReplayTime, StreamId};

use recorded::Recorded;

/// The most speakers of a replay; the frames of any more are left out.
const MAX_SPEAKERS: usize = 1000;
/// How long somebody counts as talking after their last frame began, in microseconds: a gap of a
/// few lost frames is no end.
const STILL_TALKS: i64 = 120_000;
/// Where a speaker's frame numbers go on after a break in them, which another session or a server
/// that counts anew leaves: far enough that the frame is no late copy to the mixer.
const NEW_NUMBERS: u16 = 500;
/// The largest gap in a speaker's frame numbers that is taken for frames that were lost.
const LOST_FRAMES: u16 = 50;
/// How many frames are looked at to find who talks: some 90 people who all talk at once. A file can
/// have any number of them in one moment.
const LOOKED_AT: usize = 4096;
/// Sound that claims to be later than this (35 years, in microseconds) is left out.
const LAST_TIME: ReplayTime = 1 << 50;

/// Every voice of a replay, and the two channels beside them.
#[derive(Debug, Default)]
pub(crate) struct ReplayVoices {
    /// Another one for every index that is made.
    id: u64,
    pub(crate) microphone: Recorded,
    pub(crate) desktop: Recorded,
    speakers: Vec<ReplaySpeaker>,
    /// By the time their sound begins.
    frames: Vec<FrameAt>,
    /// A group's names, each with the time it got it.
    groups: HashMap<u16, Vec<(ReplayTime, String)>>,
    rules: Rules,
}

/// Somebody who speaks in a replay. Their number is their place in [`ReplayVoices::speakers`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReplaySpeaker {
    /// Who.
    pub(crate) who: Speaker,
    /// Their name, as the voice chat had it last; may be empty.
    pub(crate) name: String,
    /// How many frames of 20 ms they say.
    pub(crate) frames: u32,
    /// Their entity in the world, each with the time from which it was theirs.
    entities: Vec<(ReplayTime, i32)>,
}

impl ReplaySpeaker {
    fn new(who: Speaker) -> ReplaySpeaker {
        ReplaySpeaker {
            who,
            name: String::new(),
            frames: 0,
            entities: Vec::new(),
        }
    }

    /// The player who recorded.
    pub(crate) fn is_own(&self) -> bool {
        self.who == Speaker::Own
    }

    /// The entity that is them at `time`: the last one named before, or else the first after it.
    pub(crate) fn entity_at(&self, time: ReplayTime) -> Option<i32> {
        let next = self.entities.partition_point(|(from, _)| *from <= time);
        let known = next.saturating_sub(1);
        self.entities.get(known).map(|(_, entity)| *entity)
    }
}

/// A frame's place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrameAt {
    /// When its sound begins, in replay time (µs); the first ones of a clip begin before 0.
    at: i64,
    /// The record that holds it.
    record: u32,
    speaker: u16,
    /// Its number among the speaker's frames, over all sessions.
    sequence: u16,
}

/// Where the records of the frames are kept.
pub(crate) trait VoiceRecords {
    /// The payload of record `index`.
    fn payload(&self, index: usize) -> &[u8];
}

impl VoiceRecords for RecordStore {
    fn payload(&self, index: usize) -> &[u8] {
        self.get(index).map_or(&[], |record| record.payload)
    }
}

/// One frame, ready to be played.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ReplayFrame<'a> {
    /// When its sound begins, in replay time (µs).
    pub(crate) at: i64,
    /// Whose it is: the number of a [`ReplaySpeaker`].
    pub(crate) speaker: u16,
    /// Its number among the speaker's frames, over all sessions.
    pub(crate) sequence: u16,
    /// The rest of it. (Its own speaker and sequence are those of the session.)
    pub(crate) frame: VoiceFrame<'a>,
}

/// Somebody who talks at a moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TalksNow {
    /// The number of a [`ReplaySpeaker`].
    pub(crate) speaker: u16,
    pub(crate) reason: Reason,
    pub(crate) whisper: bool,
    pub(crate) group: u16,
    /// How far the voice carries, in blocks; 0 where distance does not matter.
    pub(crate) range: u8,
    /// Where it comes from, if the server said so.
    pub(crate) position: Option<[f32; 3]>,
    /// The number of the frame that says so: their latest one.
    pub(crate) frame: usize,
}

impl ReplayVoices {
    /// List the voices of a replay. One look at each record's stream for a replay without any.
    pub(crate) fn index(records: &RecordStore) -> ReplayVoices {
        static MADE: AtomicU64 = AtomicU64::new(0);
        let mut voices = ReplayVoices {
            id: MADE.fetch_add(1, Ordering::Relaxed) + 1,
            ..ReplayVoices::default()
        };
        let mut numbers: HashMap<Speaker, u16> = HashMap::new();
        // What is told of people who have not spoken yet.
        let mut told: BTreeMap<Speaker, (String, Vec<(ReplayTime, i32)>)> = BTreeMap::new();
        for (index, record) in (0u32..).zip(records.iter()) {
            match record.stream {
                StreamId::Client(KIND) if record.time < LAST_TIME => {}
                StreamId::Mic if record.time < LAST_TIME => {
                    voices.microphone.push(record.time, record.payload, index);
                    continue;
                }
                StreamId::Desktop if record.time < LAST_TIME => {
                    voices.desktop.push(record.time, record.payload, index);
                    continue;
                }
                _ => continue,
            }
            match VoiceRecord::decode(record.payload) {
                Some(VoiceRecord::Frame(frame)) => {
                    let speaker = match numbers.get(&frame.speaker) {
                        Some(number) => *number,
                        None if voices.speakers.len() >= MAX_SPEAKERS => continue,
                        None => {
                            let number = voices.speakers.len() as u16;
                            numbers.insert(frame.speaker, number);
                            voices.speakers.push(ReplaySpeaker::new(frame.speaker));
                            number
                        }
                    };
                    voices.speakers[usize::from(speaker)].frames += 1;
                    voices.frames.push(FrameAt {
                        at: record.time as i64 + frame.offset,
                        record: index,
                        speaker,
                        sequence: frame.sequence,
                    });
                }
                Some(VoiceRecord::Person(person)) => {
                    let known = told.len() < mc_replay::voice::MAX_PEOPLE
                        || told.contains_key(&person.speaker);
                    if known {
                        let (name, entities) = told.entry(person.speaker).or_default();
                        if !person.person.name.is_empty() {
                            *name = person.person.name;
                        }
                        if let Some(entity) = person.person.entity {
                            if entities.last().is_none_or(|(_, last)| *last != entity) {
                                entities.push((record.time, entity));
                            }
                        }
                    }
                }
                Some(VoiceRecord::Group(group)) => {
                    if let Some(now) = group.group {
                        let names = voices.groups.entry(group.id).or_default();
                        if names.last().is_none_or(|(_, last)| *last != now.name) {
                            names.push((record.time, now.name));
                        }
                    }
                }
                Some(VoiceRecord::Rules(rules)) => voices.rules = rules,
                None => {}
            }
        }
        for speaker in &mut voices.speakers {
            if let Some((name, entities)) = told.remove(&speaker.who) {
                speaker.name = name;
                speaker.entities = entities;
            }
        }
        voices.frames.sort_by_key(|frame| frame.at);
        voices.number_frames();
        voices.frames.shrink_to_fit();
        voices.microphone.sort();
        voices.desktop.sort();
        voices
    }

    /// Tells this replay's voices from those of any other that was opened; never 0.
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// Number every speaker's frames through, over all sessions: gaps of lost frames stay, a new
    /// count goes on well after the one before it.
    fn number_frames(&mut self) {
        // Per speaker: the number a frame had, and the one it got.
        let mut last: Vec<Option<(u16, u16)>> = vec![None; self.speakers.len()];
        for frame in &mut self.frames {
            let last = &mut last[usize::from(frame.speaker)];
            let had = frame.sequence;
            frame.sequence = match *last {
                None => 0,
                Some((before, got)) => {
                    let step = had.wrapping_sub(before);
                    let step = if (1..=LOST_FRAMES).contains(&step) {
                        step
                    } else {
                        NEW_NUMBERS
                    };
                    got.wrapping_add(step)
                }
            };
            *last = Some((had, frame.sequence));
        }
    }

    /// Whether anybody speaks in the replay.
    pub(crate) fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Everybody who speaks. A speaker's number is their place in it.
    pub(crate) fn speakers(&self) -> &[ReplaySpeaker] {
        &self.speakers
    }

    /// How voices get quieter with distance.
    pub(crate) fn rules(&self) -> Rules {
        self.rules
    }

    /// The name of a group at `time`; empty for one the replay has no name for.
    pub(crate) fn group_name(&self, group: u16, time: ReplayTime) -> &str {
        let Some(names) = self.groups.get(&group) else {
            return "";
        };
        let next = names.partition_point(|(from, _)| *from <= time);
        let known = next.saturating_sub(1);
        names.get(known).map_or("", |(_, name)| name)
    }

    /// The first frame whose sound begins at `at` or later (the number of frames if there is
    /// none).
    pub(crate) fn first_from(&self, at: i64) -> usize {
        self.frames.partition_point(|frame| frame.at < at)
    }

    /// Frame `index`, unless it is past the end.
    pub(crate) fn time_of(&self, index: usize) -> Option<i64> {
        self.frames.get(index).map(|frame| frame.at)
    }

    /// Frame `index` with its packet, from the `records` the index was made of.
    pub(crate) fn frame<'a>(
        &self,
        records: &'a impl VoiceRecords,
        index: usize,
    ) -> Option<ReplayFrame<'a>> {
        let place = self.frames.get(index)?;
        match VoiceRecord::decode(records.payload(place.record as usize)) {
            Some(VoiceRecord::Frame(frame)) => Some(ReplayFrame {
                at: place.at,
                speaker: place.speaker,
                sequence: place.sequence,
                frame,
            }),
            _ => None,
        }
    }

    /// Who begins to speak, or goes on, from `from` to `to`: every speaker once, in the order of
    /// their numbers, with what is said of their latest frame. `out` is cleared first.
    pub(crate) fn who_talks(
        &self,
        records: &impl VoiceRecords,
        from: i64,
        to: i64,
        out: &mut Vec<TalksNow>,
    ) {
        out.clear();
        let (first, end) = (self.first_from(from), self.first_from(to));
        // From the latest one back: the first of a speaker that turns up is the one that counts.
        for index in (first..end).rev().take(LOOKED_AT) {
            let speaker = self.frames[index].speaker;
            if out.iter().any(|talks| talks.speaker == speaker) {
                continue;
            }
            let Some(ReplayFrame { frame, .. }) = self.frame(records, index) else {
                continue;
            };
            out.push(TalksNow {
                speaker,
                reason: frame.reason,
                whisper: frame.whisper,
                group: frame.group,
                range: frame.range,
                position: frame.position,
                frame: index,
            });
        }
        // Whose latest frame comes last changes all the time while two talk at once.
        out.sort_unstable_by_key(|talks| talks.speaker);
    }

    /// The numbers of the frame `last` of `speaker` and of those before it in the same talk, at
    /// most `most` of them, in their order.
    pub(crate) fn last_frames(&self, speaker: u16, last: usize, most: usize) -> Vec<usize> {
        let Some(until) = self.time_of(last) else {
            return Vec::new();
        };
        // A few more than fit without a gap: some of them can be missing.
        let from = until - (most as i64 + 2) * 20_000;
        let of_speaker = |index: &usize| self.frames[*index].speaker == speaker;
        let mut frames: Vec<usize> = (self.first_from(from)..=last)
            .rev()
            .take(LOOKED_AT)
            .filter(of_speaker)
            .take(most)
            .collect();
        frames.reverse();
        frames
    }

    /// Who is talking at `time`.
    pub(crate) fn talking_at(
        &self,
        records: &impl VoiceRecords,
        time: ReplayTime,
        out: &mut Vec<TalksNow>,
    ) {
        let now = time as i64;
        self.who_talks(records, now - STILL_TALKS, now + 1, out);
    }

    /// The frames whose sound begins from `from` to `to`, with a copy of their packets: what an
    /// export needs of the voices. The speakers keep their numbers.
    pub(crate) fn cut(
        &self,
        records: &impl VoiceRecords,
        from: i64,
        to: i64,
    ) -> (ReplayVoices, PackedRecords) {
        let mut packed = PackedRecords::default();
        let (first, end) = (self.first_from(from), self.first_from(to));
        let frames = self.frames[first..end]
            .iter()
            .enumerate()
            .map(|(number, frame)| {
                packed.push(records.payload(frame.record as usize));
                FrameAt {
                    record: number as u32,
                    ..*frame
                }
            })
            .collect();
        let voices = ReplayVoices {
            id: self.id,
            speakers: self.speakers.clone(),
            frames,
            groups: self.groups.clone(),
            rules: self.rules,
            ..ReplayVoices::default()
        };
        (voices, packed)
    }

    /// Who speaks from `from` to `to`, by number, each once.
    pub(crate) fn speakers_in(&self, from: i64, to: i64) -> Vec<u16> {
        let mut heard = vec![false; self.speakers.len()];
        for frame in &self.frames[self.first_from(from)..self.first_from(to)] {
            heard[usize::from(frame.speaker)] = true;
        }
        let speakers = heard.iter().enumerate().filter(|(_, heard)| **heard);
        speakers.map(|(number, _)| number as u16).collect()
    }
}

/// Records' payloads back to back, away from their replay.
#[derive(Debug, Default, Clone)]
pub(crate) struct PackedRecords {
    bytes: Vec<u8>,
    ends: Vec<usize>,
}

impl PackedRecords {
    fn push(&mut self, payload: &[u8]) {
        self.bytes.extend_from_slice(payload);
        self.ends.push(self.bytes.len());
    }
}

impl VoiceRecords for PackedRecords {
    fn payload(&self, index: usize) -> &[u8] {
        let Some(end) = self.ends.get(index) else {
            return &[];
        };
        let start = index.checked_sub(1).map_or(0, |before| self.ends[before]);
        &self.bytes[start..*end]
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use mc_replay::voice::{Group, Person, Roster};
    use mc_replay::Record;

    use super::*;

    pub(crate) const ROBIN: Speaker = Speaker::Account(0xA1);
    pub(crate) const KIM: Speaker = Speaker::Account(0xA2);

    /// A frame of `speaker`, which carries 48 blocks.
    pub(crate) fn frame(speaker: Speaker, sequence: u16) -> VoiceFrame<'static> {
        VoiceFrame {
            speaker,
            offset: 0,
            sequence,
            reason: Reason::Nearby,
            whisper: false,
            last: false,
            group: 0,
            range: 48,
            position: None,
            packet: &[],
        }
    }

    pub(crate) fn record(time: ReplayTime, frame: &VoiceFrame<'_>) -> Record {
        let mut payload = Vec::new();
        assert!(frame.encode_into(&mut payload));
        Record {
            time,
            stream: StreamId::Client(KIND),
            payload,
        }
    }

    /// The records that say who is there.
    pub(crate) fn roster_records(time: ReplayTime, there: &Roster) -> Vec<Record> {
        let mut records = Vec::new();
        Roster::default().follow(there, |payload| {
            records.push(Record {
                time,
                stream: StreamId::Client(KIND),
                payload: payload.to_vec(),
            });
        });
        records
    }

    pub(crate) fn person(name: &str, entity: i32) -> Person {
        Person {
            name: name.to_owned(),
            state: Person::IN_VOICE,
            entity: Some(entity),
        }
    }

    /// Packets of 20 ms with `sound` in them: one channel, 48,000 samples a second.
    pub(crate) fn packed(sound: &[f32]) -> Vec<Vec<u8>> {
        use opus_rs::{Application, OpusEncoder};
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).expect("an encoder");
        encoder.bitrate_bps = 64_000;
        let pack = |frame: &[f32]| {
            let mut packet = vec![0; mc_replay::voice::MAX_PACKET];
            let length = encoder.encode(frame, 960, &mut packet).expect("a packet");
            packet.truncate(length);
            packet
        };
        sound.chunks_exact(960).map(pack).collect()
    }

    /// `seconds` of a tone of `hz` at `level` (of 1), in packets.
    pub(crate) fn tone_packets(hz: f64, level: f64, seconds: f64) -> Vec<Vec<u8>> {
        let turn = hz * std::f64::consts::TAU / 48_000.0;
        let samples = 0..(seconds * 48_000.0) as u32;
        let sound: Vec<f32> = samples
            .map(|n| ((f64::from(n) * turn).sin() * level) as f32)
            .collect();
        packed(&sound)
    }

    fn names_and_frames(voices: &ReplayVoices) -> Vec<(&str, u32)> {
        voices
            .speakers()
            .iter()
            .map(|speaker| (speaker.name.as_str(), speaker.frames))
            .collect()
    }

    #[test]
    fn the_index_knows_who_speaks_when() {
        let mut there = Roster::default();
        there.people.insert(ROBIN, person("Robin", 11));
        there.people.insert(KIM, person("Kim", 12));
        // Alex is in the voice chat and never says a word.
        there.people.insert(Speaker::Account(9), person("Alex", 13));
        let group = |name: &str| Group {
            name: name.to_owned(),
            ..Group::default()
        };
        there.groups.insert(3, group("Blue"));
        there.rules = Some(Rules {
            linear: true,
            range: 40,
            whisper_range: 6,
        });
        let mut records = roster_records(1_000_000, &there);
        for n in 0..50u16 {
            let time = 1_000_000 + u64::from(n) * 20_000;
            let robin = VoiceFrame {
                offset: 35_000,
                ..frame(ROBIN, 100 + n)
            };
            records.push(record(time, &robin));
            if n >= 25 {
                let kim = VoiceFrame {
                    reason: Reason::Group,
                    group: 3,
                    range: 0,
                    ..frame(KIM, n)
                };
                records.push(record(time, &kim));
            }
        }
        // Kim dies and gets another body; the group is renamed; a stranger's record is damaged.
        there.people.insert(KIM, person("Kim", 77));
        there.groups.insert(3, group("Red"));
        records.extend(roster_records(5_000_000, &there));
        records.push(Record {
            time: 5_000_000,
            stream: StreamId::Client(KIND),
            payload: vec![1, 1, 0xFF],
        });
        let store = RecordStore::from_records(records);
        let voices = ReplayVoices::index(&store);
        assert_eq!(names_and_frames(&voices), [("Robin", 50), ("Kim", 25)]);
        assert_eq!(voices.rules().range, 40);
        assert_eq!(
            [900_000, 1_000_000, 4_999_999, 5_000_000, 9_000_000]
                .map(|time| voices.speakers()[1].entity_at(time)),
            [Some(12), Some(12), Some(12), Some(77), Some(77)]
        );
        assert_eq!(voices.group_name(3, 1_500_000), "Blue");
        assert_eq!(voices.group_name(3, 5_500_000), "Red");
        assert_eq!(voices.group_name(4, 5_500_000), "");

        // Who talks when.
        let at = |time| {
            let mut talks = Vec::new();
            voices.talking_at(&store, time, &mut talks);
            talks
                .iter()
                .map(|talks| (talks.speaker, talks.reason, talks.group, talks.range))
                .collect::<Vec<_>>()
        };
        assert_eq!(at(1_000_000), []);
        assert_eq!(at(1_035_000), [(0, Reason::Nearby, 0, 48)]);
        let both = [(0, Reason::Nearby, 0, 48), (1, Reason::Group, 3, 0)];
        // Either of them can have the latest frame.
        assert_eq!(at(1_700_000), both);
        assert_eq!(at(1_716_000), both);
        assert_eq!(at(3_000_000), []);
        assert_eq!(voices.speakers_in(0, 1_300_000), [0]);
        assert_eq!(voices.speakers_in(0, 1_600_000), [0, 1]);
    }

    /// Lost frames stay lost, and a count that begins again goes on after the one before it.
    #[test]
    fn frame_numbers_go_on_over_sessions() {
        let mut records = Vec::new();
        let said = [
            (0, 65_533),
            (1, 65_534),
            (2, 65_535),
            // Two were lost, over the end of the numbers.
            (5, 2),
            (6, 3),
            // Another session.
            (500, 0),
            (501, 1),
            // And one that counts on from far away.
            (900, 7_000),
        ];
        for (step, sequence) in said {
            records.push(record(step * 20_000, &frame(ROBIN, sequence)));
        }
        let store = RecordStore::from_records(records);
        let voices = ReplayVoices::index(&store);
        let numbers: Vec<u16> = voices.frames.iter().map(|frame| frame.sequence).collect();
        assert_eq!(numbers, [0, 1, 2, 5, 6, 506, 507, 1007]);
    }

    /// Half an hour without a pause: the numbers run over their end, and no frame looks lost.
    #[test]
    fn a_long_talk_has_no_gaps() {
        let frames = 90_000u32;
        let records = (0..frames)
            .map(|n| record(u64::from(n) * 20_000, &frame(ROBIN, n as u16)))
            .collect();
        let store = RecordStore::from_records(records);
        let voices = ReplayVoices::index(&store);
        assert_eq!(voices.speakers()[0].frames, frames);
        let numbers = voices.frames.windows(2);
        let mut steps = numbers.map(|two| two[1].sequence.wrapping_sub(two[0].sequence));
        assert!(steps.all(|step| step == 1));
        // The place of a moment is found, also far behind the end of the numbers.
        let late = voices.first_from(1_500_000_001);
        assert_eq!((late, voices.time_of(late)), (75_001, Some(1_500_020_000)));
        assert_eq!(voices.first_from(i64::MAX), 90_000);
        assert_eq!(voices.time_of(90_000), None);
    }

    /// What an hour costs in which five people talk all the time: to open it, to jump in it, and
    /// to see who talks.
    #[test]
    #[ignore = "a measurement, run by hand"]
    fn what_a_long_replay_costs() {
        use std::time::Instant;
        let packets = tone_packets(400.0, 0.3, 1.0);
        let hour = 3_600 * 50u32;
        let mut records = Vec::with_capacity(5 * hour as usize);
        for n in 0..hour {
            for account in 0..5 {
                let said = VoiceFrame {
                    packet: &packets[n as usize % packets.len()],
                    ..frame(Speaker::Account(account), n as u16)
                };
                records.push(record(u64::from(n) * 20_000, &said));
            }
        }
        let bytes: usize = records.iter().map(|record| record.payload.len()).sum();
        let store = RecordStore::from_records(records);
        let ms = |since: Instant| since.elapsed().as_secs_f64() * 1000.0;
        let begun = Instant::now();
        let voices = ReplayVoices::index(&store);
        let index = ms(begun);
        // Places all over the hour, in no order.
        let place = |n: u64| (n * 1_618_033_989) % 3_590_000_000;
        let mut talks = Vec::new();
        let begun = Instant::now();
        for n in 0..1000 {
            voices.talking_at(&store, place(n), &mut talks);
            assert!(talks.len() == 5 || place(n) < 20_000);
        }
        let looks = ms(begun);
        let sound = mc_voice::SoundSettings::default();
        let mut player = play::VoicePlayer::new(&voices, &sound);
        let begun = Instant::now();
        for n in 0..100 {
            let block = place(n) as i64 / 10_000;
            player.begin(&voices, &store, block, play::RunUp::VIEWER, false);
        }
        println!(
            "{} frames, {:.1} MB: opened in {index:.0} ms; who talks {:.3} ms; a jump {:.2} ms",
            voices.frames.len(),
            bytes as f64 / 1e6,
            looks / 1000.0,
            ms(begun) / 100.0,
        );
    }

    /// A file with more frames in one moment than people can say: the last ones are looked at.
    #[test]
    fn a_crowded_moment_is_not_searched_through() {
        let mut records = vec![record(0, &frame(KIM, 0))];
        records.extend((0..10_000u16).map(|n| record(1_000, &frame(ROBIN, n))));
        let store = RecordStore::from_records(records);
        let voices = ReplayVoices::index(&store);
        let mut talks = Vec::new();
        voices.talking_at(&store, 1_000, &mut talks);
        let speaks: Vec<Speaker> = talks
            .iter()
            .map(|talks| voices.speakers()[usize::from(talks.speaker)].who)
            .collect();
        assert_eq!(speaks, [ROBIN]);
        assert_eq!(voices.last_frames(1, 10_000, 3), [9_998, 9_999, 10_000]);
        assert!(voices.last_frames(0, 10_000, 3).is_empty());
    }

    /// A copy of a stretch has the same frames under the same numbers.
    #[test]
    fn a_cut_has_the_same_frames() {
        let packets: Vec<Vec<u8>> = (0..100u8).map(|n| vec![n; usize::from(n % 7)]).collect();
        let mut records = Vec::new();
        for (n, packet) in packets.iter().enumerate() {
            let speaker = if n % 3 == 0 { KIM } else { ROBIN };
            let frame = VoiceFrame {
                packet,
                ..frame(speaker, n as u16)
            };
            records.push(record(n as u64 * 10_000, &frame));
        }
        let store = RecordStore::from_records(records);
        let voices = ReplayVoices::index(&store);
        let (cut, packed) = voices.cut(&store, 200_000, 500_000);
        assert_eq!(cut.speakers(), voices.speakers());
        for index in 0..30 {
            assert_eq!(
                cut.frame(&packed, index),
                voices.frame(&store, index + 20),
                "frame {index}"
            );
        }
        assert_eq!(cut.frame(&packed, 30), None);
    }

    /// More voices than there can be players: the first ones count.
    #[test]
    fn there_is_a_limit_to_the_speakers() {
        let records = (0..1_500u16)
            .map(|n| record(u64::from(n), &frame(Speaker::Number(n), 0)))
            .collect();
        let store = RecordStore::from_records(records);
        let voices = ReplayVoices::index(&store);
        assert_eq!(voices.speakers().len(), MAX_SPEAKERS);
        assert_eq!(voices.frames.len(), MAX_SPEAKERS);
    }
}
