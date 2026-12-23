//! Voice chat in replays: the records that keep the voices the recording player heard, and their
//! own voice.
//!
//! # The records ([`crate::StreamId::Client`] of [`KIND`])
//!
//! They are client records rather than a stream of their own: a reader skips the records of a
//! client kind it does not know, while a stream tag it does not know makes the whole block
//! unreadable to it. So a replay with voices opens in clients from before them, without the
//! voices.
//!
//! A payload is a version byte, a tag byte, then the fields, little-endian, with LEB128 varints:
//!
//! | tag | record | written |
//! |---|---|---|
//! | 1 | [`VoiceFrame`]: 20 ms of one voice as an Opus packet | for every frame that was heard or said |
//! | 2 | [`PersonRecord`]: who is in the voice chat, their name and state | when it changes |
//! | 3 | [`GroupRecord`]: a group, its name and members | when it changes |
//! | 4 | [`Rules`]: how voices get quieter with distance | when they change |
//!
//! * Every frame names its speaker's account itself. Repeated bytes cost next to nothing in the
//!   compressed blocks, and a clip, or a file with a damaged block, never holds a voice whose owner
//!   nobody can tell.
//! * Tags 2 to 4 are written only once a file holds a frame: a recording in which nobody speaks
//!   gets none of these records. [`Roster`] keeps what they add up to, on both sides.
//! * A frame's sound begins at the record's time plus [`VoiceFrame::offset`]: a voice that is heard
//!   comes a few milliseconds before the speakers play it, the player's own a few after they said
//!   it.
//!
//! # Reading
//!
//! Replays are passed around, so everything read here is checked: a packet is never longer than
//! [`MAX_PACKET`], names are cut and cleaned ([`tidy_name`]), positions and times that no recording
//! can hold are refused. A payload with an unknown version or tag, or one that ends early, is no
//! record ([`VoiceRecord::decode`] gives `None`). A frame may carry a block of bytes a later build
//! added ([`FLAG_MORE`]), which is skipped.

use std::collections::BTreeMap;

use crate::format::{get_varint, put_varint};

/// The kind of these client records ([`crate::StreamId::Client`]).
pub const KIND: u8 = 17;

/// The version byte this build writes and reads.
const VERSION: u8 = 1;

const TAG_FRAME: u8 = 1;
const TAG_PERSON: u8 = 2;
const TAG_GROUP: u8 = 3;
const TAG_RULES: u8 = 4;

/// The longest Opus packet of a frame, in bytes (the voice chat's own limit).
pub const MAX_PACKET: usize = 1000;
/// The longest name kept of a person or a group, in characters.
pub const MAX_NAME_CHARS: usize = 48;
/// The most members kept of a group.
pub const MAX_MEMBERS: usize = 256;
/// The most people, and the most groups, a [`Roster`] keeps.
pub const MAX_PEOPLE: usize = 4096;
/// The furthest a frame's sound can lie from its record's time, in microseconds: a client that
/// stood still for a while takes what waited all at once.
pub const MAX_OFFSET: i64 = 60_000_000;
/// The longest name in a payload, in bytes: [`MAX_NAME_CHARS`] characters of UTF-8.
const MAX_NAME_BYTES: u64 = MAX_NAME_CHARS as u64 * 4;
/// Positions outside the world's border (and a margin) are no positions.
const MAX_COORDINATE: f32 = 32_000_000.0;

const KIND_BITS: u8 = 0b11;
const FLAG_WHISPER: u8 = 1 << 2;
const FLAG_LAST: u8 = 1 << 3;
const FLAG_POSITION: u8 = 1 << 4;
const WHO_SHIFT: u32 = 5;
/// A frame's flag for bytes a later build added: a varint length and that many bytes before the
/// packet, which this build skips.
pub const FLAG_MORE: u8 = 1 << 7;

const WHO_OWN: u8 = 0;
const WHO_ACCOUNT: u8 = 1;
const WHO_NUMBER: u8 = 2;

/// Whose voice it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Speaker {
    /// The player who recorded.
    Own,
    /// A player, by account id.
    Account(u128),
    /// Nobody the recording client knew by account: sound the server plays, or a speaker it was
    /// not told about. The number tells them apart within one session.
    Number(u16),
}

/// Why a voice is heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Reason {
    /// The speaker is near the player.
    #[default]
    Nearby,
    /// The player and the speaker share a group.
    Group,
    /// An announcement to everybody.
    Announcement,
}

/// 20 ms of one voice.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VoiceFrame<'a> {
    /// Whose voice it is.
    pub speaker: Speaker,
    /// When its sound begins, in microseconds after the record's time (negative: before it).
    pub offset: i64,
    /// Grows by one with every frame of the speaker; a gap is a frame that was lost.
    pub sequence: u16,
    /// Why it is heard.
    pub reason: Reason,
    /// The speaker whispers.
    pub whisper: bool,
    /// The last frame of a talk; its packet may be empty.
    pub last: bool,
    /// The group, 0 for none.
    pub group: u16,
    /// How far the voice carries, in blocks; 0 where distance does not matter.
    pub range: u8,
    /// Where the voice comes from, if the server said so.
    pub position: Option<[f32; 3]>,
    /// The Opus packet: 48 kHz, mono, 20 ms.
    pub packet: &'a [u8],
}

impl VoiceFrame<'_> {
    /// The payload, into `out` (cleared first). `false` for a frame no reader would take: a packet
    /// longer than [`MAX_PACKET`] or a sound further than [`MAX_OFFSET`] from its record.
    pub fn encode_into(&self, out: &mut Vec<u8>) -> bool {
        out.clear();
        let far = self.offset.unsigned_abs() > MAX_OFFSET.unsigned_abs();
        if self.packet.len() > MAX_PACKET || far {
            return false;
        }
        let position = self.position.filter(is_place);
        let mut flags = match self.reason {
            Reason::Nearby => 0,
            Reason::Group => 1,
            Reason::Announcement => 2,
        };
        for (on, flag) in [
            (self.whisper, FLAG_WHISPER),
            (self.last, FLAG_LAST),
            (position.is_some(), FLAG_POSITION),
        ] {
            if on {
                flags |= flag;
            }
        }
        let who = match self.speaker {
            Speaker::Own => WHO_OWN,
            Speaker::Account(_) => WHO_ACCOUNT,
            Speaker::Number(_) => WHO_NUMBER,
        };
        out.extend_from_slice(&[VERSION, TAG_FRAME, flags | (who << WHO_SHIFT)]);
        put_speaker(out, self.speaker);
        // What stays the same from frame to frame first: it compresses away.
        out.push(self.range);
        put_varint(out, u64::from(self.group));
        put_varint(out, u64::from(self.sequence));
        put_signed(out, self.offset);
        if let Some(position) = position {
            for axis in position {
                out.extend_from_slice(&axis.to_le_bytes());
            }
        }
        out.extend_from_slice(self.packet);
        true
    }
}

/// Somebody in the voice chat, or no longer in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonRecord {
    /// Who.
    pub speaker: Speaker,
    /// Their name and state from now on.
    pub person: Person,
}

/// A group, or that it is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupRecord {
    /// The group's number.
    pub id: u16,
    /// What it is from now on; `None`: it is gone.
    pub group: Option<Group>,
}

/// What is known of one person.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Person {
    /// Their name; may be empty.
    pub name: String,
    /// [`Person::IN_VOICE`], [`Person::MUTED`], [`Person::DEAFENED`], [`Person::SERVER_MUTED`].
    pub state: u8,
    /// Their entity in the world, if the server named one.
    pub entity: Option<i32>,
}

impl Person {
    /// They are in the voice chat (without it: they left, or were never listed).
    pub const IN_VOICE: u8 = 1;
    /// They muted their microphone.
    pub const MUTED: u8 = 1 << 1;
    /// They hear nobody.
    pub const DEAFENED: u8 = 1 << 2;
    /// The server muted them.
    pub const SERVER_MUTED: u8 = 1 << 3;
}

/// What is known of one group.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Group {
    /// Its name.
    pub name: String,
    /// The voice chat's flags of the group.
    pub flags: u8,
    /// The other members' accounts, where the player could see them.
    pub members: Vec<u128>,
}

/// How voices get quieter with distance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rules {
    /// Evenly quieter up to the edge of the range, rather than as sound in the open.
    pub linear: bool,
    /// How far the recording player's voice carried, in blocks.
    pub range: u8,
    /// How far their whisper carried, in blocks.
    pub whisper_range: u8,
}

/// One record, as read.
#[derive(Debug, Clone, PartialEq)]
pub enum VoiceRecord<'a> {
    /// 20 ms of a voice.
    Frame(VoiceFrame<'a>),
    /// Somebody's name or state changed.
    Person(PersonRecord),
    /// A group changed.
    Group(GroupRecord),
    /// The rules changed.
    Rules(Rules),
}

impl<'a> VoiceRecord<'a> {
    /// Read a payload. `None` for one this build does not know, or one that makes no sense.
    #[must_use]
    pub fn decode(payload: &'a [u8]) -> Option<VoiceRecord<'a>> {
        let [version, tag, rest @ ..] = payload else {
            return None;
        };
        if *version != VERSION {
            return None;
        }
        match *tag {
            TAG_FRAME => frame(rest).map(VoiceRecord::Frame),
            TAG_PERSON => person(rest).map(VoiceRecord::Person),
            TAG_GROUP => group(rest).map(VoiceRecord::Group),
            TAG_RULES => match *rest {
                [linear, range, whisper_range, ..] => Some(VoiceRecord::Rules(Rules {
                    linear: linear != 0,
                    range,
                    whisper_range,
                })),
                _ => None,
            },
            _ => None,
        }
    }
}

/// Which record a payload that is no frame tells the state of: two payloads with the same key
/// replace each other, the later one counts. `None` for frames and for what is no record.
#[must_use]
pub fn state_key(payload: &[u8]) -> Option<u32> {
    let key = |tag: u8, bytes: &[u8]| {
        let mut hash = crc32fast::Hasher::new();
        hash.update(&[tag]);
        hash.update(bytes);
        Some(hash.finalize())
    };
    match VoiceRecord::decode(payload)? {
        VoiceRecord::Frame(_) => None,
        VoiceRecord::Person(record) => {
            let mut who = Vec::with_capacity(17);
            who.push(who_of(record.speaker));
            put_speaker(&mut who, record.speaker);
            key(TAG_PERSON, &who)
        }
        VoiceRecord::Group(record) => key(TAG_GROUP, &record.id.to_le_bytes()),
        VoiceRecord::Rules(_) => key(TAG_RULES, &[]),
    }
}

/// Whether a payload is a frame ([`VoiceFrame`]), without reading all of it.
#[must_use]
pub fn is_frame(payload: &[u8]) -> bool {
    matches!(payload, [VERSION, TAG_FRAME, ..])
}

/// Who is in the voice chat, its groups and its rules at one moment: what the records 2 to 4 of
/// a file add up to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Roster {
    /// Everybody seen, also those who left since.
    pub people: BTreeMap<Speaker, Person>,
    /// The groups there are.
    pub groups: BTreeMap<u16, Group>,
    /// The rules, once known.
    pub rules: Option<Rules>,
}

impl Roster {
    /// Become `to`, and give the payload of every record that says so to `each`.
    ///
    /// People who are not in `to` any more stay, as somebody who left.
    pub fn follow(&mut self, to: &Roster, mut each: impl FnMut(&[u8])) {
        let mut out = Vec::new();
        if let Some(rules) = to.rules.filter(|_| to.rules != self.rules) {
            self.rules = Some(rules);
            out.extend_from_slice(&[
                VERSION,
                TAG_RULES,
                u8::from(rules.linear),
                rules.range,
                rules.whisper_range,
            ]);
            each(&out);
        }
        for (speaker, person) in &to.people {
            if self.set_person(*speaker, person, &mut out) {
                each(&out);
            }
        }
        let left: Vec<(Speaker, Person)> = self
            .people
            .iter()
            .filter(|(speaker, person)| person.state != 0 && !to.people.contains_key(speaker))
            .map(|(speaker, person)| {
                let person = Person {
                    name: person.name.clone(),
                    ..Person::default()
                };
                (*speaker, person)
            })
            .collect();
        for (speaker, person) in &left {
            if self.set_person(*speaker, person, &mut out) {
                each(&out);
            }
        }
        for (id, group) in &to.groups {
            if self.set_group(*id, Some(group), &mut out) {
                each(&out);
            }
        }
        let gone: Vec<u16> = self
            .groups
            .keys()
            .filter(|id| !to.groups.contains_key(id))
            .copied()
            .collect();
        for id in gone {
            if self.set_group(id, None, &mut out) {
                each(&out);
            }
        }
    }

    /// Note somebody's name and state. `true` when that is new: `out` then holds the payload that
    /// says so.
    pub fn set_person(&mut self, speaker: Speaker, person: &Person, out: &mut Vec<u8>) -> bool {
        let person = Person {
            name: tidy_name(&person.name),
            ..*person
        };
        if self.people.get(&speaker) == Some(&person) || !self.has_room_for(speaker) {
            return false;
        }
        out.clear();
        out.extend_from_slice(&[VERSION, TAG_PERSON, who_of(speaker)]);
        put_speaker(out, speaker);
        out.push(person.state);
        // 0 says none; the number itself is moved up by one.
        let entity = person.entity.map_or(0, |id| u64::from(id as u32) + 1);
        put_varint(out, entity);
        put_text(out, &person.name);
        self.people.insert(speaker, person);
        true
    }

    /// Whether somebody can be noted. Past [`MAX_PEOPLE`] one who left makes room for them.
    fn has_room_for(&mut self, speaker: Speaker) -> bool {
        if self.people.len() < MAX_PEOPLE || self.people.contains_key(&speaker) {
            return true;
        }
        let left = self
            .people
            .iter()
            .find(|(_, person)| person.state == 0)
            .map(|(speaker, _)| *speaker);
        left.is_some_and(|speaker| self.people.remove(&speaker).is_some())
    }

    /// Note a group, or that it is gone. `true` when that is new: `out` then holds the payload
    /// that says so.
    pub fn set_group(&mut self, id: u16, group: Option<&Group>, out: &mut Vec<u8>) -> bool {
        let Some(group) = group else {
            if self.groups.remove(&id).is_none() {
                return false;
            }
            out.clear();
            out.extend_from_slice(&[VERSION, TAG_GROUP]);
            put_varint(out, u64::from(id));
            out.push(0);
            return true;
        };
        let group = Group {
            name: tidy_name(&group.name),
            flags: group.flags,
            members: group.members.iter().take(MAX_MEMBERS).copied().collect(),
        };
        match self.groups.get(&id) {
            Some(known) if *known == group => return false,
            None if self.groups.len() >= MAX_PEOPLE => return false,
            _ => {}
        }
        out.clear();
        out.extend_from_slice(&[VERSION, TAG_GROUP]);
        put_varint(out, u64::from(id));
        out.extend_from_slice(&[1, group.flags]);
        put_text(out, &group.name);
        put_varint(out, group.members.len() as u64);
        for member in &group.members {
            out.extend_from_slice(&member.to_be_bytes());
        }
        self.groups.insert(id, group);
        true
    }

    /// Take over what a record says. Frames change nothing.
    pub fn apply(&mut self, record: &VoiceRecord<'_>) {
        match record {
            VoiceRecord::Frame(_) => {}
            VoiceRecord::Person(PersonRecord { speaker, person }) => {
                if self.has_room_for(*speaker) {
                    self.people.insert(*speaker, person.clone());
                }
            }
            VoiceRecord::Group(GroupRecord {
                id,
                group: Some(group),
            }) => {
                if self.groups.len() < MAX_PEOPLE || self.groups.contains_key(id) {
                    self.groups.insert(*id, group.clone());
                }
            }
            VoiceRecord::Group(GroupRecord { id, group: None }) => {
                self.groups.remove(id);
            }
            VoiceRecord::Rules(rules) => self.rules = Some(*rules),
        }
    }
}

/// A name fit to be kept and shown: no control characters, no characters that turn text around or
/// that nobody sees, no colour codes, at most [`MAX_NAME_CHARS`] characters.
#[must_use]
pub fn tidy_name(name: &str) -> String {
    let mut tidy = String::with_capacity(name.len().min(MAX_NAME_CHARS));
    let mut chars = name.chars();
    let mut kept = 0;
    while let Some(c) = chars.next() {
        if c == '\u{a7}' {
            // A colour code: the sign and the character after it.
            chars.next();
            continue;
        }
        let unseen = matches!(
            c,
            '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{feff}'
        );
        if c.is_control() || unseen {
            continue;
        }
        if kept == MAX_NAME_CHARS {
            break;
        }
        tidy.push(c);
        kept += 1;
    }
    let trimmed = tidy.trim();
    if trimmed.len() == tidy.len() {
        tidy
    } else {
        trimmed.to_owned()
    }
}

fn is_place(position: &[f32; 3]) -> bool {
    position
        .iter()
        .all(|axis| axis.is_finite() && axis.abs() <= MAX_COORDINATE)
}

fn who_of(speaker: Speaker) -> u8 {
    match speaker {
        Speaker::Own => WHO_OWN,
        Speaker::Account(_) => WHO_ACCOUNT,
        Speaker::Number(_) => WHO_NUMBER,
    }
}

fn put_speaker(out: &mut Vec<u8>, speaker: Speaker) {
    match speaker {
        Speaker::Own => {}
        Speaker::Account(account) => out.extend_from_slice(&account.to_be_bytes()),
        Speaker::Number(number) => out.extend_from_slice(&number.to_le_bytes()),
    }
}

fn put_signed(out: &mut Vec<u8>, value: i64) {
    put_varint(out, ((value << 1) ^ (value >> 63)) as u64);
}

fn put_text(out: &mut Vec<u8>, text: &str) {
    put_varint(out, text.len() as u64);
    out.extend_from_slice(text.as_bytes());
}

/// The next `n` bytes, which `rest` then no longer has.
fn take<'a>(rest: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    if rest.len() < n {
        return None;
    }
    let (taken, left) = rest.split_at(n);
    *rest = left;
    Some(taken)
}

fn take_u8(rest: &mut &[u8]) -> Option<u8> {
    take(rest, 1).map(|bytes| bytes[0])
}

fn take_varint(rest: &mut &[u8]) -> Option<u64> {
    let mut at = 0;
    let value = get_varint(rest, &mut at)?;
    *rest = rest.get(at..)?;
    Some(value)
}

fn take_u16(rest: &mut &[u8]) -> Option<u16> {
    u16::try_from(take_varint(rest)?).ok()
}

fn take_account(rest: &mut &[u8]) -> Option<u128> {
    let bytes: [u8; 16] = take(rest, 16)?.try_into().ok()?;
    Some(u128::from_be_bytes(bytes))
}

fn take_speaker(rest: &mut &[u8], who: u8) -> Option<Speaker> {
    match who {
        WHO_OWN => Some(Speaker::Own),
        WHO_ACCOUNT => take_account(rest).map(Speaker::Account),
        WHO_NUMBER => {
            let bytes: [u8; 2] = take(rest, 2)?.try_into().ok()?;
            Some(Speaker::Number(u16::from_le_bytes(bytes)))
        }
        _ => None,
    }
}

fn take_name(rest: &mut &[u8]) -> Option<String> {
    let length = take_varint(rest)?;
    if length > MAX_NAME_BYTES {
        return None;
    }
    let bytes = take(rest, length as usize)?;
    Some(tidy_name(&String::from_utf8_lossy(bytes)))
}

fn frame(mut rest: &[u8]) -> Option<VoiceFrame<'_>> {
    let rest = &mut rest;
    let flags = take_u8(rest)?;
    let reason = match flags & KIND_BITS {
        0 => Reason::Nearby,
        1 => Reason::Group,
        2 => Reason::Announcement,
        _ => return None,
    };
    let speaker = take_speaker(rest, (flags >> WHO_SHIFT) & 0b11)?;
    let range = take_u8(rest)?;
    let group = take_u16(rest)?;
    let sequence = take_u16(rest)?;
    let offset = take_varint(rest)?;
    let offset = (offset >> 1) as i64 ^ -((offset & 1) as i64);
    if !(-MAX_OFFSET..=MAX_OFFSET).contains(&offset) {
        return None;
    }
    let position = if flags & FLAG_POSITION == 0 {
        None
    } else {
        let mut position = [0.0f32; 3];
        for axis in &mut position {
            *axis = f32::from_le_bytes(take(rest, 4)?.try_into().ok()?);
        }
        Some(position).filter(is_place)
    };
    if flags & FLAG_MORE != 0 {
        let length = usize::try_from(take_varint(rest)?).ok()?;
        take(rest, length)?;
    }
    let packet = *rest;
    if packet.len() > MAX_PACKET {
        return None;
    }
    Some(VoiceFrame {
        speaker,
        offset,
        sequence,
        reason,
        whisper: flags & FLAG_WHISPER != 0,
        last: flags & FLAG_LAST != 0,
        group,
        range,
        position,
        packet,
    })
}

fn person(mut rest: &[u8]) -> Option<PersonRecord> {
    let rest = &mut rest;
    let who = take_u8(rest)?;
    let speaker = take_speaker(rest, who)?;
    let state = take_u8(rest)?;
    let entity = match take_varint(rest)? {
        0 => None,
        id => Some(u32::try_from(id - 1).ok()? as i32),
    };
    let name = take_name(rest)?;
    Some(PersonRecord {
        speaker,
        person: Person {
            name,
            state,
            entity,
        },
    })
}

fn group(mut rest: &[u8]) -> Option<GroupRecord> {
    let rest = &mut rest;
    let id = take_u16(rest)?;
    if take_u8(rest)? == 0 {
        return Some(GroupRecord { id, group: None });
    }
    let flags = take_u8(rest)?;
    let name = take_name(rest)?;
    let count = usize::try_from(take_varint(rest)?).ok()?;
    if count > MAX_MEMBERS {
        return None;
    }
    // As many as there are bytes for: the count alone allocates nothing.
    let mut members = Vec::with_capacity(count.min(rest.len() / 16));
    for _ in 0..count {
        members.push(take_account(rest)?);
    }
    Some(GroupRecord {
        id,
        group: Some(Group {
            name,
            flags,
            members,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_of(speaker: Speaker) -> VoiceFrame<'static> {
        VoiceFrame {
            speaker,
            offset: 0,
            sequence: 0,
            reason: Reason::Nearby,
            whisper: false,
            last: false,
            group: 0,
            range: 48,
            position: None,
            packet: &[1, 2, 3],
        }
    }

    fn round(frame: VoiceFrame<'_>) {
        let mut out = vec![9; 5];
        assert!(frame.encode_into(&mut out));
        assert!(is_frame(&out));
        assert_eq!(state_key(&out), None);
        assert_eq!(VoiceRecord::decode(&out), Some(VoiceRecord::Frame(frame)));
    }

    #[test]
    fn frames_come_back_as_they_were() {
        let longest = [0xA5; MAX_PACKET];
        for speaker in [
            Speaker::Own,
            Speaker::Account(0x0123_4567_89AB_CDEF_0011_2233_4455_6677),
            Speaker::Account(u128::MAX),
            Speaker::Number(0),
            Speaker::Number(u16::MAX),
        ] {
            round(frame_of(speaker));
            for reason in [Reason::Nearby, Reason::Group, Reason::Announcement] {
                for bits in 0..8u8 {
                    round(VoiceFrame {
                        offset: if bits & 1 == 0 { -43_210 } else { 12_345 },
                        sequence: 65_535 - u16::from(bits),
                        reason,
                        whisper: bits & 1 != 0,
                        last: bits & 2 != 0,
                        group: u16::from(bits) * 900,
                        range: 255,
                        position: (bits & 4 != 0).then_some([-1.5, 70.25, 29_999_999.0]),
                        packet: if bits & 2 != 0 { &[] } else { &longest },
                        ..frame_of(speaker)
                    });
                }
            }
        }
        for offset in [0, 1, -1, MAX_OFFSET, -MAX_OFFSET] {
            round(VoiceFrame {
                offset,
                ..frame_of(Speaker::Own)
            });
        }
    }

    /// What a reader refuses is not written either.
    #[test]
    fn a_frame_nobody_could_read_is_not_written() {
        let mut out = Vec::new();
        let long = [0; MAX_PACKET + 1];
        assert!(!VoiceFrame {
            packet: &long,
            ..frame_of(Speaker::Own)
        }
        .encode_into(&mut out));
        assert!(out.is_empty());
        for offset in [
            MAX_OFFSET + 1,
            -MAX_OFFSET - 1,
            i64::MAX,
            i64::MIN + 1,
            i64::MIN,
        ] {
            assert!(!VoiceFrame {
                offset,
                ..frame_of(Speaker::Own)
            }
            .encode_into(&mut out));
        }
        // A place outside the world is none; the voice itself stays.
        for position in [
            [f32::NAN, 0.0, 0.0],
            [0.0, f32::INFINITY, 0.0],
            [0.0, 0.0, -4e7],
        ] {
            assert!(VoiceFrame {
                position: Some(position),
                ..frame_of(Speaker::Own)
            }
            .encode_into(&mut out));
            let Some(VoiceRecord::Frame(frame)) = VoiceRecord::decode(&out) else {
                panic!("still a frame");
            };
            assert_eq!(frame.position, None);
            assert_eq!(frame.packet, [1, 2, 3]);
        }
    }

    /// Bytes a later build adds to a frame are skipped, and the packet is still found.
    #[test]
    fn a_later_builds_extra_bytes_are_skipped() {
        let frame = VoiceFrame {
            position: Some([1.0, 2.0, 3.0]),
            ..frame_of(Speaker::Account(7))
        };
        let mut plain = Vec::new();
        assert!(frame.encode_into(&mut plain));
        let head = plain.len() - frame.packet.len();
        let mut more = plain[..head].to_vec();
        more[2] |= FLAG_MORE;
        put_varint(&mut more, 200);
        more.extend_from_slice(&[0xEE; 200]);
        more.extend_from_slice(frame.packet);
        assert_eq!(VoiceRecord::decode(&more), Some(VoiceRecord::Frame(frame)));
        // More of them than there are bytes: no record.
        let mut short = plain[..head].to_vec();
        short[2] |= FLAG_MORE;
        put_varint(&mut short, 4_000_000_000);
        assert_eq!(VoiceRecord::decode(&short), None);
    }

    fn some_person(name: &str, state: u8) -> Person {
        Person {
            name: name.to_owned(),
            state,
            entity: (state != 0).then_some(1_234_567),
        }
    }

    /// Follow a roster through a session; a reader that applies the records has the same one.
    #[test]
    fn a_roster_is_told_only_what_changed() {
        let mut written = Roster::default();
        let mut read = Roster::default();
        let mut step = |read: &mut Roster, to: &Roster| {
            let mut records = Vec::new();
            written.follow(to, |payload| records.push(payload.to_vec()));
            for payload in &records {
                let record = VoiceRecord::decode(payload).expect("a record");
                assert!(!is_frame(payload));
                assert!(state_key(payload).is_some());
                read.apply(&record);
            }
            assert_eq!(*read, written);
            records.len()
        };
        let robin = Speaker::Account(1);
        let kim = Speaker::Account(2);
        let mut now = Roster {
            rules: Some(Rules {
                linear: true,
                range: 48,
                whisper_range: 8,
            }),
            ..Roster::default()
        };
        now.people
            .insert(robin, some_person("Robin", Person::IN_VOICE));
        now.people.insert(kim, some_person("Kim", Person::IN_VOICE));
        now.groups.insert(
            7,
            Group {
                name: "Blue".to_owned(),
                flags: 9,
                members: vec![1, 2],
            },
        );
        assert_eq!(step(&mut read, &now), 4);
        assert_eq!(step(&mut read, &now), 0, "nothing changed");
        now.people.insert(
            kim,
            some_person("Kim", Person::IN_VOICE | Person::MUTED | Person::DEAFENED),
        );
        assert_eq!(step(&mut read, &now), 1);
        // Kim leaves; her name stays known.
        now.people.remove(&kim);
        assert_eq!(step(&mut read, &now), 1);
        assert_eq!(read.people[&kim], some_person("Kim", 0));
        assert_eq!(step(&mut read, &now), 0, "she left once");
        now.groups.clear();
        assert_eq!(step(&mut read, &now), 1);
        assert!(read.groups.is_empty());
        now.rules = Some(Rules::default());
        assert_eq!(step(&mut read, &now), 1);
        assert_eq!(read.rules, Some(Rules::default()));
    }

    #[test]
    fn a_person_keeps_their_entity() {
        for entity in [
            None,
            Some(0),
            Some(77),
            Some(i32::MAX),
            Some(-1),
            Some(i32::MIN),
        ] {
            let person = Person {
                entity,
                ..some_person("Robin", 1)
            };
            let mut out = Vec::new();
            assert!(Roster::default().set_person(Speaker::Account(1), &person, &mut out));
            let Some(VoiceRecord::Person(read)) = VoiceRecord::decode(&out) else {
                panic!("a person");
            };
            assert_eq!(read.person, person);
        }
    }

    #[test]
    fn records_about_the_same_thing_have_one_key() {
        let mut roster = Roster::default();
        let mut key = |speaker, name: &str| {
            let mut out = Vec::new();
            assert!(roster.set_person(speaker, &some_person(name, 1), &mut out));
            state_key(&out).expect("a key")
        };
        let robin = key(Speaker::Account(1), "Robin");
        assert_eq!(robin, key(Speaker::Account(1), "Robin the Second"));
        assert_ne!(robin, key(Speaker::Account(2), "Robin"));
        assert_ne!(key(Speaker::Own, "Me"), key(Speaker::Number(0), "Me"));
        let mut groups = Roster::default();
        let mut group = |id, there: bool| {
            let mut out = Vec::new();
            assert!(groups.set_group(id, there.then(Group::default).as_ref(), &mut out));
            state_key(&out).expect("a key")
        };
        let blue = group(3, true);
        assert_eq!(blue, group(3, false), "gone replaces there");
        assert_ne!(blue, group(4, true));
        assert_ne!(blue, robin);
    }

    #[test]
    fn names_are_tidy_on_both_sides() {
        assert_eq!(tidy_name("  Robin\n"), "Robin");
        assert_eq!(tidy_name("\u{a7}cRed\u{a7}r Team"), "Red Team");
        assert_eq!(tidy_name("evil\u{202e}gnp.exe\u{200b}"), "evilgnp.exe");
        assert_eq!(tidy_name("\u{a7}"), "");
        let long: String = "\u{1F600}".repeat(200);
        assert_eq!(tidy_name(&long).chars().count(), MAX_NAME_CHARS);
        let mut roster = Roster::default();
        let mut out = Vec::new();
        assert!(roster.set_person(Speaker::Own, &some_person(&long, 1), &mut out));
        let Some(VoiceRecord::Person(read)) = VoiceRecord::decode(&out) else {
            panic!("a person");
        };
        assert_eq!(read.person.name.chars().count(), MAX_NAME_CHARS);
        // One written by somebody else, longer than any this build writes.
        let mut crafted = vec![VERSION, TAG_PERSON, WHO_OWN, 1, 0];
        put_text(&mut crafted, &"x".repeat(10_000));
        assert_eq!(VoiceRecord::decode(&crafted), None);
        // And one that is no UTF-8.
        let broken = [VERSION, TAG_PERSON, WHO_OWN, 1, 0, 3, 0xFF, b'a', 0xC0];
        let Some(VoiceRecord::Person(read)) = VoiceRecord::decode(&broken) else {
            panic!("a person");
        };
        assert_eq!(read.person.name, "\u{fffd}a\u{fffd}");
    }

    #[test]
    fn there_is_an_end_to_the_people() {
        let mut roster = Roster::default();
        let mut out = Vec::new();
        for n in 0..MAX_PEOPLE as u128 {
            assert!(roster.set_person(Speaker::Account(n), &some_person("a", 1), &mut out));
        }
        assert!(!roster.set_person(Speaker::Account(u128::MAX), &some_person("a", 1), &mut out));
        assert!(
            roster.set_person(Speaker::Account(5), &some_person("b", 1), &mut out),
            "who is known can still change"
        );
        let mut read = roster.clone();
        let late = |n| {
            VoiceRecord::Person(PersonRecord {
                speaker: Speaker::Account(u128::MAX - n),
                person: some_person("late", 1),
            })
        };
        read.apply(&late(0));
        assert_eq!(read, roster);
        // Somebody left: there is room for one more, on both sides alike.
        assert!(roster.set_person(Speaker::Account(9), &some_person("a", 0), &mut out));
        read.apply(&VoiceRecord::decode(&out).expect("a record"));
        for n in 0..2 {
            let VoiceRecord::Person(record) = late(n) else {
                unreachable!()
            };
            let noted = roster.set_person(record.speaker, &record.person, &mut out);
            assert_eq!(noted, n == 0, "room for one");
            read.apply(&late(n));
        }
        assert_eq!(read, roster);
        assert_eq!(roster.people.len(), MAX_PEOPLE);
        // A crowd that claims to be larger than its bytes.
        let mut crafted = vec![VERSION, TAG_GROUP, 1, 1, 0, 0];
        put_varint(&mut crafted, u64::MAX);
        assert_eq!(VoiceRecord::decode(&crafted), None);
        let mut crafted = vec![VERSION, TAG_GROUP, 1, 1, 0, 0];
        put_varint(&mut crafted, 200);
        assert_eq!(VoiceRecord::decode(&crafted), None);
    }

    /// Any bytes: no panic, and what is taken for a frame keeps to the limits.
    #[test]
    fn damaged_payloads_never_panic() {
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut out = Vec::new();
        assert!(VoiceFrame {
            position: Some([1.0, 2.0, 3.0]),
            group: 300,
            offset: -20_000,
            ..frame_of(Speaker::Account(99))
        }
        .encode_into(&mut out));
        let mut roster = Roster::default();
        let (mut person, mut group) = (Vec::new(), Vec::new());
        assert!(roster.set_person(Speaker::Number(3), &some_person("Robin", 1), &mut person));
        let blue = Group {
            name: "Blue".to_owned(),
            flags: 1,
            members: vec![4, 5, 6],
        };
        assert!(roster.set_group(9, Some(&blue), &mut group));
        let seeds = [out, person, group, vec![VERSION, TAG_RULES, 1, 48, 8]];
        for seed in &seeds {
            assert!(VoiceRecord::decode(seed).is_some());
            // Cut anywhere.
            for length in 0..seed.len() {
                let _ = VoiceRecord::decode(&seed[..length]);
                let _ = state_key(&seed[..length]);
            }
        }
        for round in 0..60_000 {
            let mut bytes = seeds[round % seeds.len()].clone();
            for _ in 0..1 + next() % 4 {
                let at = next() as usize % bytes.len();
                bytes[at] = next() as u8;
            }
            if next() % 3 == 0 {
                bytes.truncate(next() as usize % (bytes.len() + 1));
            }
            let _ = state_key(&bytes);
            match VoiceRecord::decode(&bytes) {
                Some(VoiceRecord::Frame(frame)) => {
                    assert!(frame.packet.len() <= MAX_PACKET);
                    assert!(frame.offset.abs() <= MAX_OFFSET);
                    assert!(frame.position.is_none_or(|p| is_place(&p)));
                }
                Some(VoiceRecord::Person(record)) => {
                    assert!(record.person.name.chars().count() <= MAX_NAME_CHARS);
                }
                Some(VoiceRecord::Group(record)) => {
                    assert!(record
                        .group
                        .is_none_or(|group| group.members.len() <= MAX_MEMBERS));
                }
                Some(VoiceRecord::Rules(_)) | None => {}
            }
        }
    }
}
