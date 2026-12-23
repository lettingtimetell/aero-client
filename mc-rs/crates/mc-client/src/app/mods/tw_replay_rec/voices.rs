//! The voice chat while recording.
//!
//! Every voice the player hears, and their own, is kept frame by frame as the Opus packet it
//! travelled in ([`mc_replay::voice`]): nothing is unpacked or packed again, and every voice stays
//! its own.
//!
//! * The frames come from [`VoiceChat::keep_voices`] while **Voice chat in replays** is not
//!   "Nobody", the player is in a voice chat, and either a recording runs unpaused (they go into
//!   the file) or the clip key's session buffer runs (they go into a ring of the last 300 s; the
//!   buffer itself keeps whole worlds, and an hour of a crowd would fill it).
//! * Who is in the voice chat, the groups and the server's rules are written beside them when they
//!   change, but only once somebody was heard: a file nobody speaks in gets no record at all.
//! * A frame is pushed in the game frame that took it and says how much earlier or later its sound
//!   begins. A file leaves out what was said before it began, or while it was paused.
//! * With "Only my voice" nothing about anybody else is written, not even their names.
//! * A bug in here costs the voices of the replays of this connection, and neither the replays
//!   nor the voice chat ([`Client::rec_voices`]).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use mc_core::panic_scope::contain;
use mc_mods::ModSettings;
use mc_replay::voice::{
    is_frame, Group, Person, Reason, Roster, Rules, Speaker, VoiceFrame, VoiceRecord, KIND,
};
use mc_replay::{Record, ReplayTime, StreamId};
use mc_voice::{Falloff, KeepVoices, KeptFrame, KeptVoices, Kind, State, Status, VoiceChat};

use super::{ids, Client, Conn, Input, KEY_CLIP, MIC_RING_SPAN, MOD_ID};

/// How often the lists of people and groups are looked through for what changed.
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// How much of a talk before a clip's start goes along: the codec needs a few packets until it
/// sounds as it did.
const RUN_UP: ReplayTime = 100_000;
/// The ring grows by pieces of this size, up to [`MAX_CHUNKS`]: 48 MB, room for five minutes in
/// which 25 people never stop talking.
const CHUNK_BYTES: usize = 64 << 10;
const MAX_CHUNKS: usize = 768;

/// The option, read with the recorder's other ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct VoiceOptions {
    /// Whose voices are kept; `None`: nobody's.
    whose: Option<KeepVoices>,
}

impl VoiceOptions {
    pub(super) fn read(settings: &ModSettings) -> VoiceOptions {
        VoiceOptions {
            whose: match settings.choice(MOD_ID, ids::VOICE_CHAT) {
                0 => Some(KeepVoices::Everybody),
                1 => Some(KeepVoices::Own),
                _ => None,
            },
        }
    }
}

/// The voice chat as one session's recorder follows it.
#[derive(Debug)]
pub(super) struct Voices {
    whose: KeepVoices,
    source: Option<Source>,
    everyone: Everyone,
    /// The last 300 s while the clip key's buffer runs (session clock).
    ring: Ring,
    /// The record being written, used again.
    payload: Vec<u8>,
}

/// Where the frames come from.
#[derive(Debug)]
enum Source {
    Chat(KeptVoices),
    #[cfg(test)]
    Test(test_voices::TestVoices),
}

impl Source {
    fn take(&self) -> Option<KeptFrame> {
        match self {
            Source::Chat(voices) => voices.take(),
            #[cfg(test)]
            Source::Test(voices) => voices.take(),
        }
    }

    /// Whether nothing comes any more: the voice chat it belongs to is gone.
    fn is_over(&self) -> bool {
        match self {
            Source::Chat(voices) => voices.is_over(),
            #[cfg(test)]
            Source::Test(_) => false,
        }
    }
}

/// Who is in the voice chat now.
#[derive(Debug, Default)]
struct Everyone {
    roster: Roster,
    /// Grows with every change of the roster.
    revision: u64,
    looked: Option<Instant>,
}

impl Everyone {
    /// Take over the lists, if they changed.
    fn look(&mut self, chat: &VoiceChat, whose: KeepVoices) {
        let roster = roster_of(chat, whose, &self.roster);
        if roster != self.roster || self.revision == 0 {
            self.roster = roster;
            self.revision += 1;
        }
    }

    /// A frame names somebody, or a group, that the lists do not have (or no longer have).
    fn learn(&mut self, speaker: Speaker, kept: &KeptFrame) {
        if !kept.name.is_empty() && !self.roster.people.contains_key(&speaker) {
            let person = Person {
                name: kept.name.to_string(),
                ..Person::default()
            };
            self.roster.people.insert(speaker, person);
            self.revision += 1;
        }
        if kept.group != 0 && !self.roster.groups.contains_key(&kept.group) {
            let group = Group {
                name: kept.group_name.to_string(),
                ..Group::default()
            };
            self.roster.groups.insert(kept.group, group);
            self.revision += 1;
        }
    }
}

/// The voice chat's lists as a file has them. For "Only my voice" that is the player, the rules,
/// and those groups their frames named so far (which `known` has).
fn roster_of(chat: &VoiceChat, whose: KeepVoices, known: &Roster) -> Roster {
    let mut roster = Roster::default();
    let connected = *chat.status() == Status::Connected;
    let state = |bits: [(bool, u8); 4]| {
        bits.into_iter()
            .filter(|(on, _)| *on)
            .fold(0, |state, (_, bit)| state | bit)
    };
    let own = Person {
        state: state([
            (connected, Person::IN_VOICE),
            (chat.is_muted(), Person::MUTED),
            (chat.is_deafened(), Person::DEAFENED),
            (false, Person::SERVER_MUTED),
        ]),
        ..Person::default()
    };
    roster.people.insert(Speaker::Own, own);
    if connected {
        let rules = chat.rules();
        roster.rules = Some(Rules {
            linear: rules.falloff == Falloff::Linear,
            range: rules.range,
            whisper_range: rules.whisper_range,
        });
    }
    let everybody = whose == KeepVoices::Everybody;
    if everybody {
        for player in chat.players() {
            let person = Person {
                name: player.name.clone(),
                state: state([
                    (true, Person::IN_VOICE),
                    (player.state.has(State::MUTED), Person::MUTED),
                    (player.state.has(State::DEAFENED), Person::DEAFENED),
                    (player.state.has(State::SERVER_MUTED), Person::SERVER_MUTED),
                ]),
                entity: Some(player.entity),
            };
            let account = Speaker::Account(player.uuid.as_u128());
            roster.people.insert(account, person);
        }
    }
    for group in chat.groups() {
        if !everybody && !known.groups.contains_key(&group.id) {
            continue;
        }
        let members = group.members.iter().filter(|_| everybody);
        let group_now = Group {
            name: group.name.clone(),
            flags: group.flags,
            members: members
                .filter_map(|id| Some(chat.player(*id)?.uuid.as_u128()))
                .collect(),
        };
        roster.groups.insert(group.id, group_now);
    }
    roster
}

/// What a file (or the ring) already says about who is in the voice chat.
#[derive(Debug, Default)]
struct Told {
    roster: Roster,
    /// Which [`Everyone::revision`] that is; 0 while nobody was heard.
    revision: u64,
}

impl Told {
    /// Write what is new.
    fn follow(&mut self, everyone: &Everyone, push: impl FnMut(&[u8])) {
        if self.revision != everyone.revision {
            self.revision = everyone.revision;
            self.roster.follow(&everyone.roster, push);
        }
    }

    fn somebody_was_heard(&self) -> bool {
        self.revision != 0
    }
}

/// The voice chat in a recording's file.
#[derive(Debug, Default)]
pub(super) struct FileVoices {
    /// The session time from which on voices go into it. `None`: not yet, or paused.
    since: Option<ReplayTime>,
    paused: bool,
    told: Told,
}

impl FileVoices {
    /// Once a frame: whether voices go into the file now, and since when.
    fn follow_pause(&mut self, paused: bool, began: ReplayTime, now: ReplayTime) {
        if paused {
            self.since = None;
        } else if self.since.is_none() {
            self.since = Some(if self.paused { now } else { began });
        }
        self.paused |= paused;
    }
}

/// The last 300 s of records, for clips.
#[derive(Debug, Default)]
struct Ring {
    chunks: VecDeque<Chunk>,
    /// An emptied chunk, to be filled again.
    spare: Option<Chunk>,
    /// How many of the records are frames.
    frames: usize,
    /// Who was in the voice chat before the oldest record.
    before: Roster,
    told: Told,
}

/// A piece of the ring: records back to back.
#[derive(Debug, Default)]
struct Chunk {
    bytes: Vec<u8>,
    slots: Vec<Slot>,
}

#[derive(Debug, Clone, Copy)]
struct Slot {
    time: ReplayTime,
    /// Where the record ends in the chunk's bytes; it begins where the one before it ends.
    end: usize,
}

impl Chunk {
    fn records(&self) -> impl Iterator<Item = (ReplayTime, &[u8])> {
        let mut start = 0;
        self.slots.iter().map(move |slot| {
            let payload = &self.bytes[start..slot.end];
            start = slot.end;
            (slot.time, payload)
        })
    }
}

impl Ring {
    fn push(&mut self, time: ReplayTime, payload: &[u8]) {
        let fits = self
            .chunks
            .back()
            .is_some_and(|chunk| chunk.bytes.len() + payload.len() <= CHUNK_BYTES);
        if !fits {
            if self.chunks.len() >= MAX_CHUNKS {
                self.drop_oldest();
            }
            let chunk = self.spare.take().unwrap_or_else(|| Chunk {
                bytes: Vec::with_capacity(CHUNK_BYTES),
                slots: Vec::new(),
            });
            self.chunks.push_back(chunk);
        }
        let Some(chunk) = self.chunks.back_mut() else {
            return;
        };
        chunk.bytes.extend_from_slice(payload);
        let end = chunk.bytes.len();
        chunk.slots.push(Slot { time, end });
        self.frames += usize::from(is_frame(payload));
    }

    /// The oldest records go; what they said about people still holds.
    fn drop_oldest(&mut self) {
        let Some(mut chunk) = self.chunks.pop_front() else {
            return;
        };
        for (_, payload) in chunk.records() {
            if is_frame(payload) {
                self.frames -= 1;
            } else if let Some(record) = VoiceRecord::decode(payload) {
                self.before.apply(&record);
            }
        }
        chunk.bytes.clear();
        chunk.slots.clear();
        self.spare = Some(chunk);
    }

    /// Drop what no clip can reach any more, and everything once no voice is left.
    fn forget(&mut self, now: ReplayTime) {
        while self
            .chunks
            .front()
            .and_then(|chunk| chunk.slots.last())
            .is_some_and(|slot| slot.time + MIC_RING_SPAN < now)
        {
            self.drop_oldest();
        }
        if self.frames == 0 {
            self.clear();
        }
    }

    fn clear(&mut self) {
        if !self.chunks.is_empty() || self.told.somebody_was_heard() {
            *self = Ring::default();
        }
    }

    fn records(&self) -> impl Iterator<Item = (ReplayTime, &[u8])> {
        self.chunks.iter().flat_map(Chunk::records)
    }

    /// The records of a clip from `start` to `end`, appended to `out`: who was there at its start,
    /// a little of the talks that were going on (as a run-up), then its own. Nothing when nobody
    /// is heard in it.
    fn cut(&self, start: ReplayTime, end: ReplayTime, out: &mut Vec<Record>) {
        let heard = |(time, payload)| (start..=end).contains(&time) && is_frame(payload);
        if !self.records().any(heard) {
            return;
        }
        let run_up = start.saturating_sub(RUN_UP);
        let record = |time, payload: &[u8]| Record {
            time,
            stream: StreamId::Client(KIND),
            payload: payload.to_vec(),
        };
        let mut there = self.before.clone();
        let mut earlier = Vec::new();
        let mut own = Vec::new();
        for (time, payload) in self.records().take_while(|(time, _)| *time <= end) {
            if time >= start {
                own.push(record(time, payload));
                continue;
            }
            match VoiceRecord::decode(payload) {
                Some(VoiceRecord::Frame(mut frame)) if time >= run_up => {
                    // The clip may have no record before its start: the frame says itself how much
                    // earlier it began.
                    frame.offset -= (start - time) as i64;
                    let mut payload = Vec::new();
                    if frame.encode_into(&mut payload) {
                        earlier.push(record(start, &payload));
                    }
                }
                Some(VoiceRecord::Frame(_)) | None => {}
                Some(state) => there.apply(&state),
            }
        }
        Roster::default().follow(&there, |payload| out.push(record(start, payload)));
        out.append(&mut earlier);
        out.append(&mut own);
    }
}

/// The voices of a clip's `window` (session clock) of the world that began at `world`, appended to
/// `extra`, which the writer sorts by time and merges into the clip.
pub(super) fn add_to_clip(
    conn: &mut Conn,
    window: (ReplayTime, ReplayTime),
    world: ReplayTime,
    extra: &mut Vec<Record>,
) {
    let Some(voices) = conn.voices.as_ref() else {
        return;
    };
    let before = extra.len();
    if contain(|| voices.ring.cut(window.0.max(world), window.1, extra)).is_err() {
        extra.truncate(before);
        broke(conn);
    }
}

/// A bug showed: whatever it left behind is not used again.
fn broke(conn: &mut Conn) {
    tracing::error!("keeping the voice chat broke: replays go on without it until the next server");
    conn.voices = None;
    conn.voices_broke = true;
}

/// `at` on a clock that began at `started`, in microseconds; negative before it.
fn micros_since(started: Instant, at: Instant) -> i64 {
    let micros = |span: Duration| i64::try_from(span.as_micros()).unwrap_or(i64::MAX);
    match at.checked_duration_since(started) {
        Some(after) => micros(after),
        None => -micros(started.saturating_duration_since(at)),
    }
}

impl Voices {
    fn new(whose: KeepVoices) -> Voices {
        Voices {
            whose,
            source: None,
            everyone: Everyone::default(),
            ring: Ring::default(),
            payload: Vec::new(),
        }
    }

    fn take(&self) -> Option<KeptFrame> {
        self.source.as_ref().and_then(Source::take)
    }

    /// One frame into the file, the ring or both.
    fn keep(&mut self, kept: &KeptFrame, conn: &mut Conn, to_file: bool, to_ring: bool) {
        if self.whose == KeepVoices::Own && !kept.own {
            return;
        }
        let now = conn.now;
        let at = micros_since(conn.started, kept.at);
        let speaker = match kept.account {
            _ if kept.own => Speaker::Own,
            Some(account) => Speaker::Account(account.as_u128()),
            None => Speaker::Number(kept.speaker),
        };
        let frame = VoiceFrame {
            speaker,
            offset: at.saturating_sub_unsigned(now),
            sequence: kept.sequence,
            reason: match kept.kind {
                Kind::Nearby => Reason::Nearby,
                Kind::Group => Reason::Group,
                Kind::Announcement => Reason::Announcement,
            },
            whisper: kept.whisper,
            last: kept.last,
            group: kept.group,
            range: kept.range,
            position: kept.position,
            packet: &kept.opus,
        };
        if !frame.encode_into(&mut self.payload) {
            return;
        }
        self.everyone.learn(speaker, kept);
        if to_file {
            if let Some(recording) = conn.recording.as_mut() {
                let since = recording.voices.since;
                if since.is_some_and(|since| at >= since as i64) {
                    let time = recording.time(now);
                    let writer = &mut recording.writer;
                    let mut push =
                        |payload: &[u8]| writer.push(time, StreamId::Client(KIND), payload);
                    recording.voices.told.follow(&self.everyone, &mut push);
                    push(&self.payload);
                }
            }
        }
        if to_ring {
            self.tell_ring(now);
            self.ring.push(now, &self.payload);
        }
    }

    /// What changed about the people, into the ring.
    fn tell_ring(&mut self, now: ReplayTime) {
        let mut told = std::mem::take(&mut self.ring.told);
        told.follow(&self.everyone, |payload| self.ring.push(now, payload));
        self.ring.told = told;
    }

    /// What changed about the people since the last frame of a voice, into whatever holds voices.
    fn tell(&mut self, conn: &mut Conn, to_file: bool, to_ring: bool) {
        if to_file {
            if let Some(recording) = conn.recording.as_mut() {
                if recording.voices.told.somebody_was_heard() {
                    let time = recording.time(conn.now);
                    let writer = &mut recording.writer;
                    recording.voices.told.follow(&self.everyone, |payload| {
                        writer.push(time, StreamId::Client(KIND), payload);
                    });
                }
            }
        }
        if to_ring && self.ring.told.somebody_was_heard() {
            self.tell_ring(conn.now);
        }
    }
}

impl Client {
    /// The voice chat, each frame after the desktop audio. While nobody talks it is one look at
    /// an empty queue. A bug in it ends itself, not the recording and not the voice chat.
    pub(super) fn rec_voices(&mut self, now: Instant) {
        if self.rec.conn.as_ref().is_none_or(|conn| conn.voices_broke) {
            return;
        }
        if contain(|| self.rec_follow_voices(now)).is_err() {
            if let Some(conn) = self.rec.conn.as_deref_mut() {
                broke(conn);
            }
        }
    }

    fn rec_follow_voices(&mut self, now: Instant) {
        let whose = self.rec.voice_opts.whose;
        let clip_bound = self.rec.opts.keys[KEY_CLIP] != Input::Unbound;
        let Some(conn) = self.rec.conn.as_deref_mut() else {
            return;
        };
        let Some(whose) = whose else {
            // "Nobody": not what was kept for clips before, either.
            conn.voices = None;
            return;
        };
        let to_ring = clip_bound && conn.buffer.is_some();
        let session_now = conn.now;
        let mut to_file = false;
        if let Some(recording) = conn.recording.as_mut() {
            let paused = recording.paused_at.is_some();
            let began = recording.started_at;
            recording.voices.follow_pause(paused, began, session_now);
            to_file = !paused;
        }
        let mut voices = conn
            .voices
            .take()
            .filter(|voices| voices.whose == whose)
            .unwrap_or_else(|| Box::new(Voices::new(whose)));
        if !to_ring {
            voices.ring.clear();
        }
        if to_file || to_ring {
            if voices.source.is_none() {
                voices.source = self.rec_open_voices(whose);
            }
            self.rec_take_voices(&mut voices, now, to_file, to_ring);
            if voices.source.as_ref().is_some_and(Source::is_over) {
                // Another voice chat took its place: that one is asked next.
                voices.source = None;
            }
            voices.ring.forget(session_now);
        } else {
            voices.source = None;
        }
        if let Some(conn) = self.rec.conn.as_deref_mut() {
            conn.voices = Some(voices);
        }
    }

    /// Ask for the voices, once the player is in a voice chat (a fake one in tests).
    fn rec_open_voices(&mut self, whose: KeepVoices) -> Option<Source> {
        #[cfg(test)]
        if let Some(voices) = &self.rec.test_voices {
            return Some(Source::Test(voices.clone()));
        }
        if !self.voice.is_connected() {
            return None;
        }
        let voices = self.voice_chat()?.keep_voices(whose);
        tracing::info!(?whose, "replays keep the voice chat");
        Some(Source::Chat(voices))
    }

    /// Everything that was heard or said since the last frame.
    fn rec_take_voices(&mut self, voices: &mut Voices, now: Instant, to_file: bool, to_ring: bool) {
        let Some(conn) = self.rec.conn.as_deref_mut() else {
            return;
        };
        let mut next = voices.take();
        let in_file = conn.recording.as_ref();
        let somebody_was_heard = next.is_some()
            || to_file && in_file.is_some_and(|file| file.voices.told.somebody_was_heard())
            || to_ring && voices.ring.told.somebody_was_heard();
        if !somebody_was_heard {
            return;
        }
        let due = voices
            .everyone
            .looked
            .is_none_or(|at| now.saturating_duration_since(at) >= LOOK_EVERY);
        if due {
            voices.everyone.looked = Some(now);
            voices.everyone.look(&self.voice.chat, voices.whose);
        }
        while let Some(kept) = next {
            voices.keep(&kept, conn, to_file, to_ring);
            next = voices.take();
        }
        voices.tell(conn, to_file, to_ring);
    }
}

/// Voices for tests, given to the recorder instead of a voice chat's.
#[cfg(test)]
pub(super) mod test_voices {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex, PoisonError};

    use mc_voice::KeptFrame;

    /// Frames that wait for the recorder.
    #[derive(Debug, Clone, Default)]
    pub(in super::super) struct TestVoices(Arc<Mutex<VecDeque<KeptFrame>>>);

    /// A speaker whose frame is a bug.
    pub(in super::super) const BUG: u16 = 0xBAD;

    impl TestVoices {
        pub(in super::super) fn say(&self, frame: KeptFrame) {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push_back(frame);
        }

        pub(super) fn take(&self) -> Option<KeptFrame> {
            let frame = self
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front();
            assert!(frame.as_ref().is_none_or(|frame| frame.speaker != BUG));
            frame
        }

        pub(in super::super) fn waiting(&self) -> usize {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).len()
        }
    }
}
