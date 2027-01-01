//! Everything the player hears: one voice for each speaker, brought to one loudness, put in its
//! place in the world, and added up.
//!
//! The mixer has no clock and no thread. Whoever drives it says what time it is, so live voices
//! and those of a replay go through the same code, and the same input always gives the same sound.

use std::collections::{BTreeMap, HashMap};

use crate::acoustics::{Listener, Room, Scene, SpeakerScene, Walls};
use crate::codec::RATE;
use crate::direction::{distance, seen, Ears, Seen};
use crate::filter::{sane, toward, Muffler};
use crate::loudness::{distance_gain, glide, peak, Leveller, Limiter};
use crate::meter;
use crate::reverb::{Blend, Shape, Tail, STEP};
use crate::settings::{volume_gain, SoundSettings, MAX_VOLUME};
use crate::stream::{About, Stream, Taken};
use crate::wire::{Falloff, Kind};

/// The mix is made in blocks of 10 ms.
pub(crate) const BLOCK: usize = RATE / 100;
const BLOCK_SECONDS: f32 = BLOCK as f32 / RATE as f32;

/// Speakers whose frames are kept, and those of them that are unpacked and heard at once: in a
/// crowd nobody can tell more voices apart.
const MOST_VOICES: usize = 64;
pub(crate) const MOST_HEARD: usize = 16;
/// A voice that is silent for so long is forgotten, in seconds. One that the server never listed
/// is forgotten sooner.
const FORGET_AFTER: f64 = 60.0;
const FORGET_UNKNOWN: f64 = 2.0;
/// How long the start of a talk waits for the game to say where the speaker is, in seconds, so
/// that nobody far away begins loud.
const WAIT_FOR_PLACE: f64 = 0.12;
/// A place from longer ago says nothing about a new talk, in seconds.
const PLACE_HOLDS: f64 = 0.5;
/// Quieter than this a voice is not heard at all: -66 dB.
const INAUDIBLE: f32 = 0.0005;
/// How much of the way to its new loudness a voice goes in a block: 30 ms for most of it.
const GAIN_SPEED: f32 = 0.28;
/// Voices are evened out by at most so many dB.
const UP_DB: f32 = 12.0;
const DOWN_DB: f32 = 20.0;
/// The loudest sample that goes to the output: -1 dBFS.
const CEILING: f32 = 0.89;
/// How strongly somebody outside is heard in the echo of the room that the listener is in.
const FROM_OUTSIDE: f32 = 0.5;

/// The key of the player's own voice in the microphone test. Other keys are voice ids.
pub(crate) const MYSELF: u32 = 1 << 16;

/// A frame of somebody's voice.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Heard<'a> {
    pub(crate) sequence: u16,
    pub(crate) about: About,
    pub(crate) last: bool,
    pub(crate) opus: &'a [u8],
}

struct Voice {
    stream: Stream,
    leveller: Leveller,
    muffler: Muffler<1>,
    ears: Ears,
    /// How loud the voice was at the end of the last block, what the walls let through, and
    /// whether the voice was unpacked for it.
    loudness: Loudness,
    walls: [f32; 3],
    heard: bool,
    /// What still sounds of this voice alone, while every voice is wanted alone.
    tail: Option<Box<Tail>>,
    /// How loud the speaker is now, 0 to 1.
    level: f32,
    /// What the game said about the speaker's place last, and when, in seconds.
    scene: Option<SpeakerScene>,
    placed: f64,
    /// When the talk began, and when the last frame came, in seconds.
    since: f64,
    active: f64,
}

/// How loud a voice is by itself, and in the echo.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Loudness {
    voice: f32,
    echo: f32,
}

/// A gain on its way to another, one block later.
fn closer(now: f32, goal: f32) -> f32 {
    let next = now + (goal - now) * GAIN_SPEED;
    if (goal - next).abs() < 1e-5 {
        goal
    } else {
        next
    }
}

/// Somebody who is heard now, as [`crate::Talking`] shows it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Speaker {
    pub(crate) key: u32,
    pub(crate) about: About,
    pub(crate) level: f32,
}

/// One voice of a block alone.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Stem {
    pub(crate) key: u32,
    /// The voice as it was said, only evened out.
    pub(crate) dry: [f32; BLOCK],
    /// Its part of the mix, with its echo.
    pub(crate) heard: [[f32; 2]; BLOCK],
    /// What it says into the room.
    said: [f32; BLOCK],
}

impl Stem {
    fn silent(key: u32) -> Stem {
        Stem {
            key,
            dry: [0.0; BLOCK],
            heard: [[0.0; 2]; BLOCK],
            said: [0.0; BLOCK],
        }
    }
}

/// The mixer.
pub(crate) struct Mixer {
    voices: BTreeMap<u32, Voice>,
    settings: SoundSettings,
    falloff: Falloff,
    /// The gain of everybody the server listed, by voice id. Who is not in it is not heard yet:
    /// the player may have muted them.
    people: HashMap<u32, f32>,
    groups: HashMap<u16, f32>,
    listener: Listener,
    /// The room around the listener, the one that everybody's echo is made for, and what is said
    /// into it in this block.
    room: Room,
    blend: Blend,
    said: [f32; BLOCK],
    /// How that room sounds, what still sounds in it, and how loud the player hears it.
    shape: Shape,
    tail: Tail,
    echo: f32,
    limiter: Limiter<2>,
    /// Blocks since the limiter had anything to do.
    quiet: u32,
    /// Somebody keeps the frames that are played.
    keep: bool,
    taken: Vec<(u32, Taken)>,
    /// Working space.
    ranks: Vec<(f32, u32)>,
}

/// How high a voice's bar stands after these samples, 0 to 1, when it stood at `before`.
pub(crate) fn level_after(samples: &[f32], before: f32) -> f32 {
    // A peak is about 12 dB over the level of its words; the bar falls within 200 ms.
    let level = meter(20.0 * (peak(samples) + 1e-6).log10() - 6.0);
    let fallen = before - 5.0 * samples.len() as f32 / RATE as f32;
    level.max(fallen)
}

impl About {
    /// Whether it matters where the voice comes from.
    pub(crate) fn has_a_place(&self) -> bool {
        match self.kind {
            Kind::Nearby => true,
            Kind::Group => false,
            Kind::Announcement => self.position.is_some(),
        }
    }
}

impl Voice {
    fn new(now: f64) -> Option<Voice> {
        Some(Voice {
            stream: Stream::new()?,
            leveller: Leveller::new(UP_DB, DOWN_DB),
            muffler: Muffler::new(RATE as f32),
            ears: Ears::new(),
            loudness: Loudness::default(),
            walls: [1.0; 3],
            heard: false,
            tail: None,
            level: 0.0,
            scene: None,
            placed: f64::NEG_INFINITY,
            since: now,
            active: now,
        })
    }

    /// Whether a talk that begins has no place yet although it needs one.
    fn waits_for_its_place(&self, now: f64) -> bool {
        !self.heard
            && now - self.since < WAIT_FOR_PLACE
            && self
                .stream
                .about()
                .is_some_and(|about| about.has_a_place() && self.position(about).is_none())
    }

    /// The room around the speaker, as far as anybody knows. An announcement comes from its own
    /// place, and about that one nobody knows.
    fn room(&self, about: &About) -> Option<Room> {
        self.scene
            .filter(|_| about.kind != Kind::Announcement)
            .map(|scene| scene.room)
    }

    /// Where the voice comes from, as far as anybody knows.
    fn position(&self, about: &About) -> Option<[f64; 3]> {
        let said = about.position.map(|at| at.map(f64::from));
        let shown = self.scene.map(|scene| scene.position);
        match about.kind {
            // An announcement comes from its place, wherever the speaker is.
            Kind::Announcement => said,
            _ => shown.or(said),
        }
    }
}

impl Mixer {
    pub(crate) fn new() -> Mixer {
        Mixer {
            voices: BTreeMap::new(),
            settings: SoundSettings::default(),
            falloff: Falloff::default(),
            people: HashMap::new(),
            groups: HashMap::new(),
            listener: Listener::default(),
            room: Room::OPEN,
            blend: Blend::default(),
            said: [0.0; BLOCK],
            shape: Shape::new(RATE as f32),
            tail: Tail::new(RATE as f32),
            echo: 0.0,
            limiter: Limiter::new(CEILING),
            quiet: 0,
            keep: false,
            taken: Vec::new(),
            ranks: Vec::with_capacity(MOST_VOICES),
        }
    }

    pub(crate) fn set_settings(&mut self, settings: SoundSettings) {
        self.settings = settings;
        if self.settings.echo.is_nan() {
            self.settings.echo = 1.0;
        }
    }

    pub(crate) fn set_falloff(&mut self, falloff: Falloff) {
        self.falloff = falloff;
    }

    /// The gain of everybody the server listed, 0 for the muted ones.
    pub(crate) fn set_people(&mut self, people: impl Iterator<Item = (u16, f32)>) {
        self.people.clear();
        self.people
            .extend(people.map(|(id, gain)| (u32::from(id), gain)));
    }

    pub(crate) fn set_groups(&mut self, groups: impl Iterator<Item = (u16, f32)>) {
        self.groups.clear();
        self.groups.extend(groups);
    }

    pub(crate) fn set_listener(&mut self, listener: Listener) {
        self.listener = listener;
    }

    pub(crate) fn set_scene(&mut self, scene: &Scene, now: f64) {
        // A strength that is no number is none.
        let sane_room = |room: Room| Room {
            strength: if room.strength.is_nan() {
                0.0
            } else {
                room.strength.clamp(0.0, 1.0)
            },
            ..room
        };
        self.listener = scene.listener;
        self.room = sane_room(scene.room);
        for speaker in &scene.speakers {
            if let Some(voice) = self.voices.get_mut(&u32::from(speaker.id)) {
                voice.scene = Some(SpeakerScene {
                    walls: Walls {
                        gain: speaker.walls.gain.map(sane),
                    },
                    room: sane_room(speaker.room),
                    ..*speaker
                });
                voice.placed = now;
            }
        }
    }

    /// The session ended.
    pub(crate) fn clear(&mut self) {
        self.forget_voices();
        self.people.clear();
        self.groups.clear();
        self.taken.clear();
    }

    /// Nobody is heard any more, whatever they were saying, and nothing echoes.
    pub(crate) fn forget_voices(&mut self) {
        self.voices.clear();
        self.tail.clear();
    }

    /// Nobody is heard and nothing rings on, also not what was mixed already: a jump in time.
    pub(crate) fn forget_sound(&mut self) {
        self.forget_voices();
        self.shape = Shape::new(RATE as f32);
        self.limiter = Limiter::new(CEILING);
        self.quiet = 0;
        self.taken.clear();
    }

    /// Whether the frames that are played from now on are kept for [`Mixer::taken`].
    pub(crate) fn keep(&mut self, keep: bool) {
        self.keep = keep;
    }

    /// The frames that were played since this was asked last, by voice. People whom the player
    /// muted are not played, so theirs are not among them.
    pub(crate) fn taken(&mut self) -> std::vec::Drain<'_, (u32, Taken)> {
        self.taken.drain(..)
    }

    /// A frame came at `now` (seconds). `typical` is how unevenly frames come on this way.
    pub(crate) fn push(&mut self, key: u32, frame: &Heard<'_>, now: f64, typical: f64) {
        if !self.voices.contains_key(&key) {
            if self.voices.len() >= MOST_VOICES {
                // Room for somebody who talks, in place of the one who is silent the longest.
                let silent = self
                    .voices
                    .iter()
                    .filter(|(_, voice)| voice.stream.is_idle())
                    .min_by(|(_, a), (_, b)| a.active.total_cmp(&b.active))
                    .map(|(key, _)| *key);
                let Some(silent) = silent else {
                    return;
                };
                self.voices.remove(&silent);
            }
            let Some(voice) = Voice::new(now) else {
                return;
            };
            self.voices.insert(key, voice);
        }
        if let Some(voice) = self.voices.get_mut(&key) {
            if voice.stream.is_idle() {
                voice.since = now;
                if now - voice.placed > PLACE_HOLDS {
                    voice.scene = None;
                }
            }
            voice.active = now;
            voice.stream.push(
                frame.sequence,
                frame.about,
                frame.last,
                frame.opus,
                now,
                typical,
            );
        }
    }

    /// Whether nobody is heard, nobody is about to be, and nothing echoes.
    pub(crate) fn is_silent(&self) -> bool {
        self.tail.is_silent() && self.voices.values().all(|voice| voice.stream.is_idle())
    }

    /// Whether the speaker may be played: the player's own choice for them is known.
    fn is_known(&self, key: u32) -> bool {
        key == 0 || key == MYSELF || self.people.contains_key(&key)
    }

    /// Everybody who is heard now or is about to be.
    fn active(&self) -> impl Iterator<Item = (u32, &Voice, &About)> {
        self.voices
            .iter()
            .filter(|(key, voice)| !voice.stream.is_idle() && self.is_known(**key))
            .filter_map(|(key, voice)| Some((*key, voice, voice.stream.about()?)))
    }

    /// Whether anybody is heard whose place matters.
    pub(crate) fn needs_scene(&self) -> bool {
        self.active().any(|(_, _, about)| about.has_a_place())
    }

    /// Everybody who is heard now, the first to begin first.
    pub(crate) fn speakers(&self) -> Vec<Speaker> {
        let mut speakers: Vec<(f64, Speaker)> = self
            .active()
            .filter(|(key, _, _)| *key != MYSELF)
            .map(|(key, voice, about)| {
                let speaker = Speaker {
                    key,
                    about: *about,
                    level: voice.level,
                };
                (voice.since, speaker)
            })
            .collect();
        speakers.sort_by(|(a, _), (b, _)| a.total_cmp(b));
        speakers.into_iter().map(|(_, speaker)| speaker).collect()
    }

    /// The gain the player gave this speaker. Sound that a plugin plays has no player.
    fn person_gain(&self, key: u32) -> f32 {
        let unknown = if key == 0 || key == MYSELF { 1.0 } else { 0.0 };
        self.people.get(&key).copied().unwrap_or(unknown)
    }

    /// The loudness a voice should have now.
    fn wanted(&self, key: u32, voice: &Voice) -> Loudness {
        let Some(about) = voice.stream.about() else {
            return Loudness::default();
        };
        if key == MYSELF {
            return Loudness {
                voice: volume_gain(self.settings.volume),
                echo: 0.0,
            };
        }
        let kind = match about.kind {
            Kind::Nearby => volume_gain(self.settings.nearby),
            Kind::Group => {
                let group = self.groups.get(&about.group).copied().unwrap_or(1.0);
                volume_gain(self.settings.groups) * group
            }
            Kind::Announcement => volume_gain(self.settings.announcements),
        };
        let way = if about.has_a_place() {
            let range = about.range.max(1);
            let distance = match voice.position(about) {
                Some(at) => distance(&self.listener, at),
                // Not known: neither close nor far.
                None => f32::from(range) * 0.4,
            };
            distance_gain(self.falloff, distance, range)
        } else {
            1.0
        };
        let volume = volume_gain(self.settings.volume) * kind * self.person_gain(key);
        // The echo of a room comes from all of its walls, so it gets quieter more slowly than
        // the voice.
        let echo = if about.has_a_place() && self.settings.echo > 0.0 {
            let strength = voice.room(about).map_or(self.room.strength, |room| {
                room.strength.max(FROM_OUTSIDE * self.room.strength)
            });
            volume * way.sqrt() * strength
        } else {
            0.0
        };
        Loudness {
            voice: volume * way,
            echo,
        }
    }

    /// Makes the next 10 ms, which begin at `now` (seconds). With `stems` every voice that is not
    /// muted is also given alone, however far away and however many there are.
    pub(crate) fn mix(
        &mut self,
        out: &mut [[f32; 2]; BLOCK],
        now: f64,
        mut stems: Option<&mut Vec<Stem>>,
    ) {
        *out = [[0.0; 2]; BLOCK];
        self.said = [0.0; BLOCK];
        self.blend = Blend::default();
        if stems.is_none() {
            self.voices.values_mut().for_each(|voice| voice.tail = None);
        }
        let people = &self.people;
        self.voices.retain(|key, voice| {
            let known = *key == 0 || *key == MYSELF || people.contains_key(key);
            let patience = if known { FORGET_AFTER } else { FORGET_UNKNOWN };
            now - voice.active < patience
        });

        // In a crowd only the loudest are heard. Who is heard already stays a little longer.
        let mut ranks = std::mem::take(&mut self.ranks);
        ranks.clear();
        ranks.extend(
            self.active()
                .filter(|(_, voice, _)| !voice.waits_for_its_place(now))
                .map(|(key, voice, _)| {
                    let gain = self.wanted(key, voice).voice;
                    (if voice.heard { gain * 1.4 } else { gain }, key)
                }),
        );
        ranks.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        for (at, (rank, key)) in ranks.iter().enumerate() {
            let audible = if stems.is_some() {
                self.person_gain(*key) > 0.0
            } else {
                at < MOST_HEARD && *rank > INAUDIBLE
            };
            let wanted = self
                .voices
                .get(key)
                .filter(|_| audible)
                .map(|voice| self.wanted(*key, voice));
            self.add(*key, wanted, out, now, stems.as_deref_mut());
        }
        self.ranks = ranks;
        self.add_echo(out, stems);

        // Nothing in, nothing out: the limiter rests once it has given back what it held.
        if self.is_silent() {
            self.quiet = self.quiet.saturating_add(1);
        } else {
            self.quiet = 0;
        }
        if self.quiet < 3 {
            self.limiter.process(out);
        }
    }

    /// Adds one voice to the mix; `wanted` is none for one that is not to be heard.
    fn add(
        &mut self,
        key: u32,
        wanted: Option<Loudness>,
        out: &mut [[f32; 2]; BLOCK],
        now: f64,
        stems: Option<&mut Vec<Stem>>,
    ) {
        let audible = wanted.is_some();
        let wanted = wanted.unwrap_or_default();
        let keep = self.keep && key != MYSELF && self.person_gain(key) > 0.0;
        let listener = self.listener;
        let settings = &self.settings;
        let Some(voice) = self.voices.get_mut(&key) else {
            return;
        };
        voice.stream.keep(keep);
        if !audible && !voice.heard {
            voice.stream.pass(BLOCK, now);
            voice.level = 0.0;
            self.taken
                .extend(voice.stream.taken().map(|taken| (key, taken)));
            return;
        }
        let mut block = [0.0; BLOCK];
        let sounds = voice.stream.pull(&mut block, now);
        self.taken
            .extend(voice.stream.taken().map(|taken| (key, taken)));
        let Some(about) = voice.stream.about().copied() else {
            return;
        };
        let to_side = if settings.direction && about.has_a_place() {
            voice
                .position(&about)
                .map_or(Seen::CENTRE, |at| seen(&listener, at))
        } else {
            Seen::CENTRE
        };
        let walls = match voice.scene {
            Some(scene) if settings.muffling && about.has_a_place() => scene.walls.gain,
            _ => [1.0; 3],
        };
        if !voice.heard {
            // It begins where and how it is; only later changes glide.
            voice.loudness = wanted;
            voice.ears.reset(to_side);
            voice.walls = walls;
            voice.muffler.reset(walls);
        }
        if !sounds {
            // Frames wait, or the talk is over.
            voice.level = (voice.level - 6.0 * BLOCK_SECONDS).max(0.0);
            voice.heard = false;
            return;
        }
        voice.leveller.process(&mut block, settings.even_out);

        voice.level = level_after(&block, voice.level);

        let before = voice.loudness;
        voice.loudness = if audible {
            Loudness {
                voice: closer(before.voice, wanted.voice),
                echo: closer(before.echo, wanted.echo),
            }
        } else {
            Loudness::default()
        };
        voice.heard = audible;
        let mut stem = stems.is_some().then(|| Stem {
            dry: block,
            ..Stem::silent(key)
        });
        voice.walls = toward(voice.walls, walls, BLOCK_SECONDS);
        voice.muffler.process(block.as_chunks_mut().0, voice.walls);
        if before.echo + voice.loudness.echo > 0.0 {
            let mut said = block;
            glide(&mut said, before.echo, voice.loudness.echo);
            for (sum, sample) in self.said.iter_mut().zip(&said) {
                *sum += sample;
            }
            if let Some(room) = voice.room(&about) {
                self.blend.add(&room, voice.loudness.echo * room.strength);
            }
            let here = voice.loudness.echo * FROM_OUTSIDE * self.room.strength;
            self.blend.add(&self.room, here);
            if let Some(stem) = &mut stem {
                stem.said = said;
                voice
                    .tail
                    .get_or_insert_with(|| Box::new(Tail::new(RATE as f32)));
            }
        }
        glide(&mut block, before.voice, voice.loudness.voice);
        if let (Some(stems), Some(mut stem)) = (stems, stem) {
            voice.ears.add(&block, to_side, &mut stem.heard);
            for (sum, sample) in out.iter_mut().zip(&stem.heard) {
                sum[0] += sample[0];
                sum[1] += sample[1];
            }
            stems.push(stem);
        } else {
            voice.ears.add(&block, to_side, out);
        }
    }

    /// Adds what the room makes of this block and of what was said before, to the mix and to
    /// each voice alone.
    fn add_echo(&mut self, out: &mut [[f32; 2]; BLOCK], mut stems: Option<&mut Vec<Stem>>) {
        let room = self.blend.room();
        if room.is_none() && self.tail.is_silent() {
            // Then nothing is left of a single voice either.
            let tails = self
                .voices
                .values_mut()
                .filter_map(|voice| voice.tail.as_mut());
            tails.for_each(|tail| tail.clear());
            return;
        }
        if let Some(room) = room {
            self.shape.set(&room);
        }
        if let Some(stems) = &mut stems {
            // Who has stopped is still heard from the walls.
            for (key, voice) in &self.voices {
                let sounds = voice.tail.as_ref().is_some_and(|tail| !tail.is_silent());
                if sounds && stems.iter().all(|stem| stem.key != *key) {
                    stems.push(Stem::silent(*key));
                }
            }
        }
        let wanted = self.settings.echo.clamp(0.0, MAX_VOLUME);
        if self.tail.is_silent() {
            // Nothing sounds yet that could notice a sudden change.
            self.shape.settle();
            self.echo = wanted;
        }
        let from = self.echo;
        self.echo = closer(from, wanted);
        for start in (0..BLOCK).step_by(STEP) {
            let part = start..(start + STEP).min(BLOCK);
            let step = self.shape.step(part.len());
            let gain = [part.start, part.end]
                .map(|at| from + (self.echo - from) * at as f32 / BLOCK as f32);
            self.tail.step(
                &step,
                &self.said[part.clone()],
                gain,
                &mut out[part.clone()],
            );
            for stem in stems.iter_mut().flat_map(|stems| stems.iter_mut()) {
                let voice = self.voices.get_mut(&stem.key);
                if let Some(tail) = voice.and_then(|voice| voice.tail.as_mut()) {
                    let said = &stem.said[part.clone()];
                    tail.step(&step, said, gain, &mut stem.heard[part.clone()]);
                }
            }
        }
        if self.echo == 0.0 {
            self.tail.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acoustics::{Room, Walls};
    use crate::codec::{Encoder, FRAME};
    use crate::settings::Person;
    use crate::testing::{chord, largest_bend, level_db, MadeUpVoice, Noise};

    const NEARBY: About = About {
        kind: Kind::Nearby,
        group: 0,
        whisper: false,
        range: 32,
        position: None,
    };
    const IN_GROUP: About = About {
        kind: Kind::Group,
        group: 3,
        range: 0,
        ..NEARBY
    };

    /// Everything as it comes, for exact levels.
    fn plain() -> SoundSettings {
        SoundSettings {
            even_out: false,
            echo: 0.0,
            muffling: false,
            direction: false,
            ..SoundSettings::default()
        }
    }

    fn pack(sound: &[f32]) -> Vec<Vec<u8>> {
        let mut encoder = Encoder::new().expect("an encoder");
        let (frames, _) = sound.as_chunks::<FRAME>();
        frames
            .iter()
            .map(|frame| encoder.encode(frame).to_vec())
            .collect()
    }

    /// Speakers who all say the same, and who hears them.
    struct Stage {
        mixer: Mixer,
        speakers: Vec<(u32, About)>,
        frames: Vec<Vec<u8>>,
        blocks: u32,
        /// Every speaker's place, sent as a scene every 50 ms, and the room around the listener.
        places: Vec<SpeakerScene>,
        room: Room,
    }

    impl Stage {
        fn new(speakers: &[(u32, About)], frames: Vec<Vec<u8>>) -> Stage {
            let mut mixer = Mixer::new();
            mixer.set_settings(plain());
            mixer.set_people(speakers.iter().map(|(key, _)| (*key as u16, 1.0)));
            Stage {
                mixer,
                speakers: speakers.to_vec(),
                frames,
                blocks: 0,
                places: Vec::new(),
                room: Room::OPEN,
            }
        }

        fn now(&self) -> f64 {
            f64::from(self.blocks) * 0.01
        }

        /// The next `blocks` blocks.
        fn play(&mut self, blocks: u32, mut stems: Option<&mut Vec<Vec<Stem>>>) -> Vec<[f32; 2]> {
            let mut heard = Vec::new();
            for _ in 0..blocks {
                let now = self.now();
                if self.blocks.is_multiple_of(2) {
                    let at = self.blocks as usize / 2;
                    if let Some(opus) = self.frames.get(at) {
                        for (key, about) in &self.speakers {
                            let frame = Heard {
                                sequence: at as u16,
                                about: *about,
                                last: at + 1 == self.frames.len(),
                                opus,
                            };
                            self.mixer.push(*key, &frame, now, 0.0);
                        }
                    }
                }
                if self.blocks.is_multiple_of(5) && !self.places.is_empty() {
                    let scene = Scene {
                        room: self.room,
                        speakers: self.places.clone(),
                        ..Scene::default()
                    };
                    self.mixer.set_scene(&scene, now);
                }
                let mut block = [[9.0; 2]; BLOCK];
                if let Some(stems) = stems.as_deref_mut() {
                    let mut now_stems = Vec::new();
                    self.mixer.mix(&mut block, now, Some(&mut now_stems));
                    stems.push(now_stems);
                } else {
                    self.mixer.mix(&mut block, now, None);
                }
                heard.extend(block);
                self.blocks += 1;
            }
            heard
        }

        /// The level of the left side over the next half second.
        fn level(&mut self) -> f32 {
            level_db(&left(&self.play(50, None)))
        }
    }

    fn left(sound: &[[f32; 2]]) -> Vec<f32> {
        sound.iter().map(|sample| sample[0]).collect()
    }

    fn at(id: u16, position: [f64; 3]) -> SpeakerScene {
        SpeakerScene {
            id,
            position,
            walls: Walls::NONE,
            room: Room::OPEN,
        }
    }

    const CAVE: Room = Room {
        decay: [3.0, 2.4, 1.4],
        size: 6.0,
        nearest: 3.0,
        strength: 1.0,
    };

    /// Noise as deep as a voice. A chord would not do: an echo answers a single tone louder or
    /// softer, as its resonances happen to lie.
    fn murmur(samples: usize) -> Vec<f32> {
        let mut noise = Noise::new(21);
        let mut low = [0.0f32; 2];
        (0..samples)
            .map(|_| {
                low[0] += (noise.sample() - low[0]) * 0.06;
                low[1] += (low[0] - low[1]) * 0.06;
                low[1]
            })
            .collect()
    }

    /// Somebody murmurs for two seconds three blocks away, both in this room; then, the level
    /// over each of the next half seconds.
    fn afterwards(about: About, room: Room, echo: f32) -> [f32; 3] {
        let mut stage = Stage::new(&[(1, about)], pack(&murmur(2 * RATE)));
        stage.mixer.set_settings(SoundSettings { echo, ..plain() });
        stage.places = vec![SpeakerScene {
            room,
            ..at(1, [0.0, 0.0, 3.0])
        }];
        stage.room = room;
        stage.play(210, None);
        let levels = std::array::from_fn(|_| stage.level());
        // However long it rings, it ends.
        stage.play(800, None);
        assert!(stage.mixer.is_silent());
        assert_eq!(stage.play(1, None), vec![[0.0; 2]; BLOCK]);
        levels
    }

    #[test]
    fn a_cave_answers_and_a_field_does_not() {
        let cave = afterwards(NEARBY, CAVE, 1.0);
        let said = level_db(&murmur(RATE));
        assert!(
            (-20.0..-5.0).contains(&(cave[0] - said)),
            "{cave:?} after {said}"
        );
        // 60 dB in 2.4 to 3 seconds are 10 to 12.5 dB in half a second.
        for two in cave.windows(2) {
            assert!((9.0..13.5).contains(&(two[0] - two[1])), "{cave:?}");
        }
        let half = afterwards(NEARBY, CAVE, 0.5);
        assert!((cave[0] - half[0] - 6.0).abs() < 0.5, "{cave:?} {half:?}");
        for silent in [
            afterwards(NEARBY, Room::OPEN, 1.0),
            // The player does not want any.
            afterwards(NEARBY, CAVE, 0.0),
            // A group is in the ear, not in the room.
            afterwards(IN_GROUP, CAVE, 1.0),
        ] {
            assert!(silent[0] < -120.0, "{silent:?}");
        }
    }

    #[test]
    fn who_is_outside_is_heard_a_little_in_the_room_of_the_listener() {
        let with = |speaker: Room, listener: Room| {
            let mut stage = Stage::new(&[(1, NEARBY)], pack(&chord(2 * RATE)));
            stage.mixer.set_settings(SoundSettings {
                echo: 1.0,
                ..plain()
            });
            stage.places = vec![SpeakerScene {
                room: speaker,
                ..at(1, [0.0, 0.0, 3.0])
            }];
            stage.room = listener;
            stage.play(210, None);
            stage.level()
        };
        let both = with(CAVE, CAVE);
        assert!((with(CAVE, Room::OPEN) - both).abs() < 0.5);
        assert!((both - with(Room::OPEN, CAVE) - 6.0).abs() < 0.5);
    }

    #[test]
    fn a_scene_that_is_no_scene_does_no_harm() {
        let mut stage = Stage::new(&[(1, NEARBY)], pack(&chord(3 * RATE)));
        stage.mixer.set_settings(SoundSettings::default());
        let strange = [f32::NAN, f32::INFINITY, -1.0, 1e30];
        for (at_once, value) in strange.into_iter().enumerate() {
            stage.room = Room {
                decay: [value; 3],
                size: value,
                nearest: value,
                strength: value,
            };
            stage.places = vec![SpeakerScene {
                room: stage.room,
                walls: Walls { gain: [value; 3] },
                ..at(1, [f64::from(value), 0.0, at_once as f64])
            }];
            for sample in stage.play(40, None).iter().flatten() {
                assert!(sample.is_finite() && sample.abs() <= CEILING + 1e-6);
            }
        }
        // And everything is as it should be afterwards.
        stage.room = CAVE;
        stage.places = vec![SpeakerScene {
            room: CAVE,
            ..at(1, [0.0, 0.0, 3.0])
        }];
        stage.play(30, None);
        assert!(stage.level() > -30.0);
    }

    #[test]
    fn volumes_multiply() {
        let mut stage = Stage::new(&[(1, IN_GROUP)], pack(&chord(8 * RATE)));
        stage.play(30, None);
        let full = stage.level();
        assert!((full - level_db(&chord(RATE))).abs() < 1.0, "{full} dB");
        let settings = |volume, groups, nearby| SoundSettings {
            volume,
            groups,
            nearby,
            ..plain()
        };
        let change = |stage: &mut Stage| {
            stage.play(30, None);
            stage.level() - full
        };
        let near = |level: f32, expected: f32| (level - expected).abs() < 0.3;
        stage.mixer.set_settings(settings(0.5, 1.0, 1.0));
        assert!(near(change(&mut stage), -12.0));
        stage.mixer.set_settings(settings(0.5, 2.0, 0.0));
        assert!(near(change(&mut stage), 0.0));
        stage.mixer.set_settings(plain());
        stage.mixer.set_groups([(3, 0.25), (4, 0.0)].into_iter());
        assert!(near(change(&mut stage), -12.0));
        let half = Person {
            volume: 0.5,
            muted: false,
        };
        stage.mixer.set_people([(1, half.gain())].into_iter());
        assert!(near(change(&mut stage), -24.0));
        let muted = Person {
            volume: 1.0,
            muted: true,
        };
        stage.mixer.set_people([(1, muted.gain())].into_iter());
        assert!(change(&mut stage) < -120.0);
        // Still shown as somebody who talks.
        let speakers = stage.mixer.speakers();
        assert_eq!((speakers[0].key, speakers[0].level), (1, 0.0));
    }

    #[test]
    fn distance_counts_as_the_server_says() {
        let mut stage = Stage::new(&[(1, NEARBY)], pack(&chord(8 * RATE)));
        stage.places = vec![at(1, [0.0; 3])];
        stage.play(30, None);
        let full = stage.level();
        for (falloff, blocks) in [
            (Falloff::Natural, 8.0),
            (Falloff::Natural, 20.0),
            (Falloff::Linear, 16.0),
            (Falloff::Linear, 31.0),
        ] {
            stage.mixer.set_falloff(falloff);
            stage.places = vec![at(1, [0.0, 0.0, blocks])];
            stage.play(40, None);
            let change = stage.level() - full;
            let expected = 20.0 * distance_gain(falloff, blocks as f32, 32).log10();
            assert!((change - expected).abs() < 0.3, "{change} {expected}");
        }
        stage.places = vec![at(1, [0.0, 0.0, 33.0])];
        stage.play(40, None);
        assert!(stage.level() < -120.0);
        assert!(stage.mixer.needs_scene());
        assert_eq!(stage.mixer.speakers().len(), 1);
    }

    #[test]
    fn nobody_far_away_begins_loud() {
        // The game answers 50 ms after the first word.
        let mut stage = Stage::new(&[(1, NEARBY)], pack(&chord(2 * RATE)));
        let mut heard = stage.play(5, None);
        stage.places = vec![at(1, [0.0, 0.0, 31.9])];
        heard.extend(stage.play(60, None));
        let quiet = 20.0 * distance_gain(Falloff::Natural, 31.9, 32).log10();
        let level = level_db(&left(&heard)) - level_db(&chord(RATE));
        assert!(level < quiet + 0.5, "{level} {quiet}");

        // Without an answer the voice begins all the same, as if from the middle of its range.
        let mut stage = Stage::new(&[(1, NEARBY)], pack(&chord(2 * RATE)));
        assert!(level_db(&left(&stage.play(11, None))) < -120.0);
        stage.play(10, None);
        let level = stage.level() - level_db(&chord(RATE));
        let expected = 20.0 * distance_gain(Falloff::Natural, 0.4 * 32.0, 32).log10();
        assert!((level - expected).abs() < 1.0, "{level} {expected}");

        // The server's own word counts when the game knows nothing.
        let said = About {
            position: Some([0.0, 0.0, 20.0]),
            ..NEARBY
        };
        let mut stage = Stage::new(&[(1, said)], pack(&chord(2 * RATE)));
        stage.play(20, None);
        let level = stage.level() - level_db(&chord(RATE));
        let expected = 20.0 * distance_gain(Falloff::Natural, 20.0, 32).log10();
        assert!((level - expected).abs() < 1.0, "{level} {expected}");
    }

    #[test]
    fn a_stranger_is_not_heard_and_is_forgotten() {
        let mut stage = Stage::new(&[(1, IN_GROUP), (2, IN_GROUP)], pack(&chord(RATE)));
        stage.mixer.set_people([(2, 1.0)].into_iter());
        stage.play(30, None);
        let speakers = stage.mixer.speakers();
        assert_eq!(speakers.len(), 1);
        assert_eq!(speakers[0].key, 2);
        assert_eq!(stage.mixer.voices.len(), 2);
        stage.play(300, None);
        assert_eq!(stage.mixer.voices.len(), 1, "one the server never listed");
        stage.play(6000, None);
        assert!(stage.mixer.voices.is_empty());
        // Sound that a plugin plays needs no name.
        let mut stage = Stage::new(&[(0, IN_GROUP)], pack(&chord(RATE)));
        stage.mixer.set_people([].into_iter());
        stage.play(20, None);
        assert!(stage.level() > -30.0);
    }

    #[test]
    fn in_a_crowd_the_loudest_are_heard_and_nothing_clips() {
        let speakers: Vec<(u32, About)> = (1..=80).map(|key| (key, NEARBY)).collect();
        let mut stage = Stage::new(&speakers, pack(&MadeUpVoice::new(1).speak(6.0)));
        // The higher the number, the closer.
        stage.places = (1..=80u16)
            .map(|id| at(id, [0.0, 0.0, 28.0 - f64::from(id) * 0.35]))
            .collect();
        let heard = stage.play(550, None);
        assert_eq!(stage.mixer.voices.len(), MOST_VOICES);
        let loud: Vec<u32> = stage
            .mixer
            .voices
            .iter()
            .filter(|(_, voice)| voice.heard)
            .map(|(key, _)| *key)
            .collect();
        assert!(loud.len() <= MOST_HEARD, "{}", loud.len());
        assert!(loud.contains(&64) && !loud.contains(&1), "{loud:?}");
        assert_eq!(stage.mixer.speakers().len(), MOST_VOICES);
        for sample in heard.iter().flatten() {
            assert!(sample.is_finite() && sample.abs() <= CEILING + 1e-6);
        }
        assert!(level_db(&left(&heard)) > -30.0);
    }

    /// Damaged packets, places that are nowhere and settings that change all the time: whatever
    /// comes in, nothing that goes out is louder than the limit.
    #[test]
    fn whatever_comes_in_nothing_goes_out_too_loud() {
        const WILD: [f32; 9] = [
            0.0,
            1.0,
            2.0,
            -7.0,
            40.0,
            1e30,
            f32::MAX,
            f32::INFINITY,
            f32::NAN,
        ];
        let mut noise = Noise::new(77);
        let mut pick = move |most: usize| (noise.share() * most as f32) as usize % most;
        let scream: Vec<f32> = {
            let mut noise = Noise::new(5);
            (0..2 * RATE).map(|_| noise.sample().signum()).collect()
        };
        let packets = [
            pack(&scream),
            pack(&chord(RATE)),
            pack(&vec![0.0; RATE / 2]),
        ];
        let mut mixer = Mixer::new();
        let mut sequence = [0u16; 12];
        let mut heard = 0;
        for block in 0..3000 {
            let now = f64::from(block) * 0.01;
            if block % 9 == 0 {
                mixer.set_settings(SoundSettings {
                    volume: WILD[pick(9)],
                    nearby: WILD[pick(9)],
                    groups: WILD[pick(9)],
                    announcements: WILD[pick(9)],
                    even_out: pick(2) == 0,
                    echo: WILD[pick(9)],
                    muffling: pick(2) == 0,
                    direction: pick(2) == 0,
                    ..SoundSettings::default()
                });
                mixer.set_people((1..=12).map(|id| (id, volume_gain(WILD[pick(9)]))));
                mixer.set_groups((0..3).map(|id| (id, volume_gain(WILD[pick(9)]))));
                mixer.set_falloff([Falloff::Natural, Falloff::Linear][pick(2)]);
            }
            if block % 5 == 0 {
                let mut place = || std::array::from_fn(|_| f64::from(WILD[pick(9)]));
                let ears = Listener {
                    position: place(),
                    ..Listener::default()
                };
                let places: Vec<[f64; 3]> = (0..12).map(|_| place()).collect();
                let speakers = (1..=12).zip(places).map(|(id, position)| SpeakerScene {
                    room: CAVE,
                    walls: Walls {
                        gain: position.map(|value| value as f32),
                    },
                    ..at(id, position)
                });
                let scene = Scene {
                    listener: ears,
                    room: CAVE,
                    speakers: speakers.collect(),
                };
                mixer.set_scene(&scene, now);
            }
            for (key, sequence) in (1..).zip(&mut sequence).filter(|_| block % 2 == 0) {
                let packets = &packets[pick(3)];
                let mut opus = packets[pick(packets.len())].clone();
                if pick(4) == 0 {
                    for _ in 0..3 {
                        let which = pick(opus.len());
                        opus[which] = pick(256) as u8;
                    }
                    opus.truncate(1 + pick(opus.len()));
                }
                *sequence = sequence.wrapping_add([1, 1, 1, 1, 1, 1, 1, 0, 3, 30_000][pick(10)]);
                let frame = Heard {
                    sequence: *sequence,
                    about: About {
                        kind: [Kind::Nearby, Kind::Group, Kind::Announcement][pick(3)],
                        group: pick(3) as u16,
                        whisper: pick(5) == 0,
                        range: [0, 1, 32, 255][pick(4)],
                        position: (pick(3) == 0).then(|| [(); 3].map(|()| WILD[pick(9)])),
                    },
                    last: pick(40) == 0,
                    opus: &opus,
                };
                mixer.push(key, &frame, now, 0.0);
            }
            let mut out = [[9.0; 2]; BLOCK];
            mixer.mix(&mut out, now, None);
            for sample in out.iter().flatten() {
                assert!(
                    sample.is_finite() && sample.abs() <= CEILING + 1e-6,
                    "{sample} in block {block}"
                );
            }
            heard += usize::from(peak(out.as_flattened()) > 0.5 * CEILING);
        }
        assert!(heard > 300, "too quiet to mean anything: {heard} blocks");
    }

    #[test]
    fn every_voice_alone_adds_up_to_the_mix() {
        let speakers = [
            (1, NEARBY),
            (2, NEARBY),
            (3, IN_GROUP),
            (4, NEARBY),
            (5, IN_GROUP),
        ];
        let mut stage = Stage::new(&speakers, pack(&chord(3 * RATE)));
        stage.mixer.set_settings(SoundSettings {
            volume: 0.6,
            ..SoundSettings::default()
        });
        // The fourth is out of reach, the fifth muted.
        stage
            .mixer
            .set_people([(1, 1.0), (2, 0.5), (3, 1.0), (4, 1.0), (5, 0.0)].into_iter());
        stage.room = CAVE;
        let place = |id, position| SpeakerScene {
            room: CAVE,
            ..at(id, position)
        };
        stage.places = vec![
            place(1, [3.0, 0.0, 0.0]),
            place(2, [-6.0, 0.0, 2.0]),
            place(4, [0.0, 0.0, 40.0]),
        ];
        let mut stems = Vec::new();
        let mut mix = stage.play(250, Some(&mut stems));
        assert_eq!(stage.mixer.speakers().len(), 5);
        // To the end of the talk, and then the echo.
        mix.extend(stage.play(150, Some(&mut stems)));
        assert!(stage.mixer.speakers().is_empty());
        let mut sum = vec![[0.0f32; 2]; mix.len()];
        for (block, stems) in stems.iter().enumerate() {
            for stem in stems {
                for (at, sample) in stem.heard.iter().enumerate() {
                    sum[block * BLOCK + at][0] += sample[0];
                    sum[block * BLOCK + at][1] += sample[1];
                }
            }
        }
        // Only the limiter's delay lies between them.
        let delay = Limiter::<2>::DELAY;
        for (at, sample) in mix.iter().enumerate().skip(delay) {
            for side in 0..2 {
                let wrong = sample[side] - sum[at - delay][side];
                assert!(wrong.abs() < 3e-5, "{wrong} at {at}");
            }
        }
        let later: Vec<u32> = stems[200].iter().map(|stem| stem.key).collect();
        assert_eq!(
            later,
            [3, 1, 2, 4],
            "the loudest first, without the muted one"
        );
        let fourth = stems[200].iter().find(|stem| stem.key == 4);
        let fourth = fourth.expect("the one out of reach");
        assert!(level_db(&fourth.dry) > -30.0);
        assert!(level_db(&left(&fourth.heard)) < -120.0);
        // Who has stopped is still heard from the walls.
        let last = &stems[330];
        assert_eq!(last.iter().map(|stem| stem.key).collect::<Vec<_>>(), [1, 2]);
        for stem in last {
            assert_eq!(stem.dry, [0.0; BLOCK]);
            assert!(level_db(&left(&stem.heard)) > -70.0);
        }
    }

    #[test]
    fn a_jump_in_the_world_does_not_click() {
        let mut stage = Stage::new(&[(1, NEARBY)], pack(&chord(6 * RATE)));
        stage.mixer.set_settings(SoundSettings::default());
        stage.places = vec![at(1, [2.0, 0.0, 0.0])];
        let mut heard = stage.play(60, None);
        let usual = largest_bend(&left(&heard[RATE / 4..]));
        let behind_a_wall = SpeakerScene {
            walls: Walls {
                gain: [0.4, 0.1, 0.03],
            },
            ..at(1, [2.0, 0.0, 0.0])
        };
        for place in [
            at(1, [-2.0, 0.0, 0.0]),
            at(1, [0.0, 0.0, 30.0]),
            at(1, [0.1, 0.0, 0.0]),
            behind_a_wall,
            at(1, [2.0, 0.0, 0.0]),
            at(1, [900.0, 0.0, 0.0]),
            at(1, [-1.0, 0.0, -1.0]),
        ] {
            stage.places = vec![place];
            heard.extend(stage.play(40, None));
        }
        // The codec's own first moments are not quiet enough for this.
        let heard = left(&heard[RATE / 5..]);
        let bends: Vec<f32> = heard.chunks(RATE / 5).map(largest_bend).collect();
        for bend in &bends {
            assert!(*bend < 3.0 * usual + 0.003, "{bends:?}, usually {usual}");
        }
    }

    #[test]
    fn an_announcement_is_heard_everywhere_unless_it_has_a_place() {
        let announcement = About {
            kind: Kind::Announcement,
            ..NEARBY
        };
        let placed = About {
            position: Some([0.0, 0.0, 24.0]),
            ..announcement
        };
        let mut stage = Stage::new(&[(1, announcement)], pack(&chord(3 * RATE)));
        stage.places = vec![at(1, [0.0, 0.0, 500.0])];
        stage.play(20, None);
        assert!((stage.level() - level_db(&chord(RATE))).abs() < 1.0);
        assert!(!stage.mixer.needs_scene());
        let mut stage = Stage::new(&[(1, placed)], pack(&chord(3 * RATE)));
        stage.places = vec![at(1, [0.0, 0.0, 500.0])];
        stage.play(20, None);
        let level = stage.level() - level_db(&chord(RATE));
        let expected = 20.0 * distance_gain(Falloff::Natural, 24.0, 32).log10();
        assert!((level - expected).abs() < 1.0, "{level} {expected}");
    }

    #[test]
    fn whoever_keeps_the_frames_gets_the_played_ones() {
        let frames = pack(&chord(RATE));
        let mut stage = Stage::new(
            &[(1, IN_GROUP), (2, IN_GROUP), (3, IN_GROUP)],
            frames.clone(),
        );
        stage
            .mixer
            .set_people([(1, 1.0), (2, 0.0), (3, 1.0)].into_iter());
        stage.play(120, None);
        assert_eq!(stage.mixer.taken().count(), 0, "nobody asked");
        stage.blocks = 0;
        stage.mixer.forget_voices();
        stage.mixer.keep(true);
        stage.play(120, None);
        let taken: Vec<(u32, Taken)> = stage.mixer.taken().collect();
        for key in [1, 3] {
            let own: Vec<&Taken> = taken
                .iter()
                .filter(|(of, _)| *of == key)
                .map(|(_, taken)| taken)
                .collect();
            assert_eq!(own.len(), frames.len());
            for (at, (taken, opus)) in own.iter().zip(&frames).enumerate() {
                assert_eq!((usize::from(taken.sequence), &taken.opus), (at, opus));
                let expected = at as f64 * 0.02 + 0.01;
                assert!(
                    (taken.at - expected).abs() < 0.011,
                    "{} {expected}",
                    taken.at
                );
            }
        }
        assert!(taken.iter().all(|(key, _)| *key != 2), "muted");
        assert_eq!(stage.mixer.taken().count(), 0);
    }

    #[test]
    fn after_a_jump_in_time_nothing_old_is_left() {
        let mut stage = Stage::new(&[(1, IN_GROUP)], pack(&chord(2 * RATE)));
        stage.play(50, None);
        stage.mixer.forget_sound();
        let mut block = [[9.0; 2]; BLOCK];
        for _ in 0..5 {
            stage.mixer.mix(&mut block, 100.0, None);
            assert_eq!(block, [[0.0; 2]; BLOCK]);
        }
        assert!(stage.mixer.is_silent());
    }
}
