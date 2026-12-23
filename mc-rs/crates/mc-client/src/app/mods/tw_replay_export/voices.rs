//! The voice chat in an exported video.
//!
//! It is played as the viewer plays it: by the same [`VoicePlayer`], with the volumes and mutes of
//! the viewer's Sound menu, heard from where the pictures are taken ([`SceneLog`]). Whoever is
//! muted there is nowhere in the export.
//!
//! On request everybody is on their own as well ([`Solo`]), in an audio track, in a file or both: as
//! heard, or plain, which is the voice as it was said, without volumes, distance, direction, walls
//! and echo.
//!
//! What comes out depends on the replay and the settings alone, never on how fast the export runs:
//! two exports of the same range are the same.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use mc_core::panic_scope::contain;
use mc_mods::mods::replay::export_people_tracks;
use mc_replay::ReplayTime;
use mc_video::AacBitrate;
use mc_voice::acoustics::Scene;
use mc_voice::{Person, Playback, SoundSettings};

use super::super::super::Client;
use super::super::replay_voices::people::People;
use super::super::replay_voices::play::{RunUp, VoicePlayer, BLOCK, BLOCK_US, RATE};
use super::super::replay_voices::{PackedRecords, ReplayVoices, VoiceRecords};
use super::{ExportPhase, ExportRequest, ExportTarget};

/// A block of sound, left and right.
type Block = [[f32; 2]; BLOCK];

/// How long a frame sounds, in µs: one that began so long before the range is still heard in it.
const FRAME_US: i64 = 20_000;
/// Frames that begin so long after the range are taken along, in µs: a frame that was lost can be
/// restored from the one after it.
const LOOK_AHEAD_US: i64 = 100_000;

/// The most files for people; everybody else shares one more.
const MOST_FILES: usize = 64;

/// Where the ears and the heads are in the pictures of a running export. The frames write it, and
/// the encoder's thread reads it.
///
/// A picture's scene holds from its own time to that of the next. The encoder asks for the sound up
/// to a picture once it has that picture, so what it finds here never depends on who is faster.
#[derive(Debug, Default)]
pub(crate) struct SceneLog(Mutex<VecDeque<(i64, Scene)>>);

impl SceneLog {
    fn log(&self) -> MutexGuard<'_, VecDeque<(i64, Scene)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The scene of the picture at `time`. (The same picture may be drawn more than once.)
    pub(crate) fn note(&self, time: ReplayTime, scene: &Scene) {
        // It counts for the blocks that begin at its time or later: the first of them.
        let block = (time as i64 + BLOCK_US - 1).div_euclid(BLOCK_US);
        let mut log = self.log();
        match log.back_mut() {
            Some((last, noted)) if *last >= block => noted.clone_from(scene),
            _ => log.push_back((block, scene.clone())),
        }
    }

    /// The scene for `block`, which is no earlier than the one asked for before. The first scene
    /// holds for everything before it too.
    fn at(&self, block: i64, scene: &mut Scene) {
        let mut log = self.log();
        while log.get(1).is_some_and(|(next, _)| *next <= block) {
            log.pop_front();
        }
        if let Some((_, noted)) = log.front() {
            scene.clone_from(noted);
        }
    }

    /// The export begins (again).
    fn clear(&self) {
        self.log().clear();
    }
}

/// A channel of its own: one person's, or that of several.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Solo {
    pub(super) name: String,
    speakers: Vec<u16>,
    /// It is an audio track of the video.
    pub(super) track: bool,
    /// It is a file beside the video.
    pub(super) file: bool,
}

/// What an export wants of the voice chat.
pub(super) struct Wanted<'a> {
    /// The range, in replay time (µs).
    pub(super) range: Range<ReplayTime>,
    /// What the Sound menu says about everybody.
    pub(super) people: &'a People,
    /// The microphone's channel is in the video: it has the recorded player's voice already.
    pub(super) microphone: bool,
    /// The volume of the voice chat.
    pub(super) gain: f32,
    /// How voices are to sound (the voice chat's own settings).
    pub(super) sound: &'a SoundSettings,
    /// The most audio tracks for people, and the most files; 0: none.
    pub(super) tracks: usize,
    pub(super) files: usize,
    /// Voices on their own are plain.
    pub(super) plain: bool,
}

/// All that the encoder's thread needs to play the voice chat of a range.
#[derive(Debug)]
pub(super) struct VoicePlan {
    voices: ReplayVoices,
    records: PackedRecords,
    sound: SoundSettings,
    /// How everybody is heard, by the speaker's number.
    people: Vec<Person>,
    gain: f32,
    plain: bool,
    solos: Vec<Solo>,
    scenes: SceneLog,
}

/// `people`, each with a channel of their own, as long as no more than `most` come out: the last
/// one has everybody else then.
fn split(people: &[u16], name: impl Fn(u16) -> String, most: usize) -> Vec<(String, Vec<u16>)> {
    let alone = if people.len() <= most {
        people.len()
    } else {
        most.saturating_sub(1)
    };
    let (alone, others) = people.split_at(alone);
    let mut channels: Vec<_> = alone.iter().map(|id| (name(*id), vec![*id])).collect();
    if !others.is_empty() && most > 0 {
        let name = if channels.is_empty() {
            "Voice chat"
        } else {
            "Others"
        };
        channels.push((name.to_owned(), others.to_vec()));
    }
    channels
}

impl VoicePlan {
    /// The voices of a replay that are heard in the range; `None` if nobody is.
    pub(super) fn new(
        voices: &ReplayVoices,
        records: &impl VoiceRecords,
        wanted: &Wanted<'_>,
    ) -> Option<VoicePlan> {
        let (start, end) = (wanted.range.start as i64, wanted.range.end as i64);
        // [`ChatMix`] begins a block early.
        let from = start - BLOCK_US - RunUp::EXPORT.micros();
        let people: Vec<Person> = (0..voices.speakers().len() as u16)
            .map(|speaker| wanted.people.person(speaker, wanted.microphone))
            .collect();
        let is_heard = |speaker: &u16| {
            let person = &people[usize::from(*speaker)];
            !person.muted && person.volume > 0.0
        };
        // Whoever spoke just before the range can still echo in it.
        if wanted.gain <= 0.0 || !voices.speakers_in(from, end).iter().any(is_heard) {
            return None;
        }
        let speak = voices.speakers_in(start - FRAME_US, end);
        let order = wanted.people.order().iter().copied();
        let heard: Vec<u16> = order
            .filter(|speaker| speak.contains(speaker) && is_heard(speaker))
            .collect();
        let name = |speaker| wanted.people.name(speaker).to_owned();
        let mut solos: Vec<Solo> = split(&heard, name, wanted.tracks)
            .into_iter()
            .map(|(name, speakers)| Solo {
                name,
                speakers,
                track: true,
                file: false,
            })
            .collect();
        for (name, speakers) in split(&heard, name, wanted.files) {
            match solos.iter_mut().find(|solo| solo.speakers == speakers) {
                Some(solo) => solo.file = true,
                None => solos.push(Solo {
                    name,
                    speakers,
                    track: false,
                    file: true,
                }),
            }
        }
        let (voices, records) = voices.cut(records, from, end + LOOK_AHEAD_US);
        Some(VoicePlan {
            voices,
            records,
            sound: wanted.sound.clone(),
            people,
            gain: wanted.gain,
            plain: wanted.plain,
            solos,
            scenes: SceneLog::default(),
        })
    }

    /// The channels of their own. Those that are tracks come first, in the tracks' order.
    pub(super) fn solos(&self) -> &[Solo] {
        &self.solos
    }

    /// Whether the voices on their own are the same left and right.
    pub(super) fn is_plain(&self) -> bool {
        self.plain
    }

    /// Where the pictures say where everybody is.
    pub(super) fn scenes(&self) -> &SceneLog {
        &self.scenes
    }
}

/// The most audio tracks for people in the video of `request`. Whoever speaks least shares the last
/// one.
fn most_tracks(request: &ExportRequest) -> usize {
    if !request.separate_tracks {
        return 0;
    }
    let others = [request.game_audio, request.mic, request.desktop];
    let free = export_people_tracks(others.iter().filter(|on| **on).count());
    match request.target {
        ExportTarget::Quality(_) => free,
        // They get a quarter of a file with a limit at most, or the picture has nothing left.
        ExportTarget::MaxBytes(bytes) => {
            let seconds = request.end.saturating_sub(request.start) as f64 / 1e6;
            let track = f64::from(AacBitrate::Kbps128.bytes_per_second()) * seconds.max(1.0);
            ((bytes as f64 * 0.25 / track) as usize).clamp(1, free)
        }
    }
}

/// The picture of an export that is being drawn.
pub(crate) struct Exported<'a> {
    /// Where its scene goes.
    pub(crate) scenes: &'a SceneLog,
    pub(crate) time: ReplayTime,
    /// It is the video's first one.
    pub(crate) first: bool,
}

impl Client {
    /// The voices of the export that `request` asks for, with the volumes and mutes of the viewer;
    /// `None` if nobody is heard. A bug in them leaves them out, and costs nothing else.
    pub(super) fn tw_export_voice_plan(
        &mut self,
        request: &ExportRequest,
    ) -> Option<Arc<VoicePlan>> {
        if !request.voices {
            return None;
        }
        contain(|| self.export_voices(request)).unwrap_or_else(|_| {
            tracing::error!("export: the voice chat broke, and is left out");
            None
        })
    }

    fn export_voices(&mut self, request: &ExportRequest) -> Option<Arc<VoicePlan>> {
        let people = self.replay_people();
        let (voices, records) = self.replay_voices()?;
        let wanted = Wanted {
            range: request.start..request.end,
            people: &people,
            // As in the viewer: it is there, and not turned down to nothing.
            microphone: !voices.microphone.is_empty() && request.mic && request.mic_volume > 0.0,
            gain: request.voice_volume.clamp(0.0, 2.0),
            sound: self.voice.sound_settings(),
            tracks: most_tracks(request),
            files: if request.separate_files {
                MOST_FILES
            } else {
                0
            },
            plain: request.plain_voices,
        };
        VoicePlan::new(voices, records, &wanted).map(Arc::new)
    }

    /// The picture that is being drawn, if it goes into a video with voices.
    pub(crate) fn exported_picture(&self) -> Option<Exported<'_>> {
        let job = self.tw_export.job.as_deref()?;
        let chat = job.audio.as_ref()?.chat.as_ref()?;
        (job.phase == ExportPhase::Rendering).then_some(Exported {
            scenes: chat.scenes(),
            time: job.frame_time,
            first: job.sub_next == 0,
        })
    }
}

/// A solo's sound, held back until the mix has the same moment: there every voice comes a little
/// later than on its own ([`Playback::MIX_DELAY`]). So all channels of an export fit together.
struct HeldBack {
    block: Block,
    next: [[f32; 2]; Playback::MIX_DELAY],
}

impl HeldBack {
    const SILENT: HeldBack = HeldBack {
        block: [[0.0; 2]; BLOCK],
        next: [[0.0; 2]; Playback::MIX_DELAY],
    };

    /// The player's next block: what fits of it is in `block`, behind what was held back before.
    fn push(&mut self, sound: &Block) {
        let (now, next) = sound.split_at(BLOCK - Playback::MIX_DELAY);
        let (before, rest) = self.block.split_at_mut(Playback::MIX_DELAY);
        before.copy_from_slice(&self.next);
        rest.copy_from_slice(now);
        self.next.copy_from_slice(next);
    }
}

/// The voice chat of an export while it is mixed, on the encoder's thread.
pub(super) struct ChatMix {
    plan: Arc<VoicePlan>,
    player: VoicePlayer,
    /// The export's first sample is somewhere in the first block.
    begun: bool,
    first: i64,
    scene: Scene,
    /// The block that is given out, and how much of it is gone.
    mix: Block,
    gone: usize,
    /// The same block of every solo, and what the last [`ChatMix::add_to`] took of it.
    blocks: Vec<HeldBack>,
    solos: Vec<Vec<f32>>,
}

impl std::fmt::Debug for ChatMix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatMix")
            .field("player", &self.player)
            .field("solos", &self.plan.solos.len())
            .finish_non_exhaustive()
    }
}

impl ChatMix {
    /// The voices from `start` on. The pictures begin (again) there too.
    pub(super) fn new(plan: &Arc<VoicePlan>, start: ReplayTime) -> ChatMix {
        plan.scenes.clear();
        let mut player = VoicePlayer::new(&plan.voices, &plan.sound);
        for (speaker, person) in (0u16..).zip(&plan.people) {
            player.set_person(speaker, *person);
        }
        let first = u128::from(start) * u128::from(RATE) / 1_000_000;
        ChatMix {
            plan: Arc::clone(plan),
            player,
            begun: false,
            first: first as i64,
            scene: Scene::default(),
            mix: [[0.0; 2]; BLOCK],
            gone: 0,
            blocks: plan.solos.iter().map(|_| HeldBack::SILENT).collect(),
            solos: vec![Vec::new(); plan.solos.len()],
        }
    }

    /// Add the next samples to `out`, left and right in turns. [`ChatMix::sound_of`] has what each
    /// solo has to do with them.
    pub(super) fn add_to(&mut self, out: &mut [f32]) {
        self.solos.iter_mut().for_each(Vec::clear);
        if !self.begun {
            // Only now: by then the first picture has said where everybody is.
            self.begun = true;
            let block = self.first.div_euclid(BLOCK as i64);
            self.plan.scenes.at(block, &mut self.scene);
            self.player.set_scene(&self.scene);
            let each_voice = !self.plan.solos.is_empty();
            let (voices, records) = (&self.plan.voices, &self.plan.records);
            // The block before has the first samples of the solos.
            self.player
                .begin(voices, records, block - 1, RunUp::EXPORT, each_voice);
            self.render();
            self.render();
            self.gone = self.first.rem_euclid(BLOCK as i64) as usize;
        }
        let mut rest = out;
        while rest.len() >= 2 {
            if self.gone == BLOCK {
                self.render();
                self.gone = 0;
            }
            let count = (BLOCK - self.gone).min(rest.len() / 2);
            let now = self.gone..self.gone + count;
            let (here, later) = rest.split_at_mut(count * 2);
            for (out, sample) in here.iter_mut().zip(self.mix[now.clone()].as_flattened()) {
                *out += sample;
            }
            for (solo, held) in std::iter::zip(&mut self.solos, &self.blocks) {
                solo.extend_from_slice(held.block[now.clone()].as_flattened());
            }
            self.gone += count;
            rest = later;
        }
    }

    /// The people's own channels.
    pub(super) fn solos(&self) -> &[Solo] {
        self.plan.solos()
    }

    /// What solo `index` has in the samples of the last [`ChatMix::add_to`].
    pub(super) fn sound_of(&self, index: usize) -> &[f32] {
        &self.solos[index]
    }

    /// The next block of everything.
    fn render(&mut self) {
        let plan = &*self.plan;
        plan.scenes.at(self.player.next_block(), &mut self.scene);
        self.player.set_scene(&self.scene);
        let each_voice = !plan.solos.is_empty();
        let rendered = self.player.render(&plan.voices, &plan.records, each_voice);
        for (out, sample) in std::iter::zip(&mut self.mix, &rendered.mix) {
            *out = sample.map(|side| side * plan.gain);
        }
        for (held, solo) in std::iter::zip(&mut self.blocks, &plan.solos) {
            let mut block = [[0.0; 2]; BLOCK];
            let voices = rendered.voices.iter();
            for voice in voices.filter(|voice| solo.speakers.contains(&voice.voice)) {
                if plan.plain {
                    for (out, sample) in std::iter::zip(&mut block, &voice.dry) {
                        out[0] += sample;
                        out[1] += sample;
                    }
                } else {
                    for (out, sample) in std::iter::zip(&mut block, &voice.heard) {
                        out[0] += sample[0] * plan.gain;
                        out[1] += sample[1] * plan.gain;
                    }
                }
            }
            held.push(&block);
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use mc_replay::voice::{Reason, Roster, Speaker, VoiceFrame};
    use mc_replay::{Record, RecordStore};
    use mc_voice::acoustics::{Listener, Place, Surroundings};

    use super::super::super::replay_voices::tests::{
        frame, person, record, roster_records, tone_packets, KIM, ROBIN,
    };
    use super::*;

    /// A replay in which some people talk at the same time, each with a tone of their own.
    pub(in super::super) struct Talk {
        pub(in super::super) records: RecordStore,
        pub(in super::super) voices: ReplayVoices,
        pub(in super::super) people: People,
    }

    impl Talk {
        /// `(who, their name, their tone, from and to in seconds)`.
        pub(in super::super) fn new(said: &[(Speaker, &str, f64, f64, f64)]) -> Talk {
            let mut there = Roster::default();
            for (entity, (speaker, name, ..)) in (10..).zip(said) {
                there.people.insert(*speaker, person(name, entity));
            }
            let mut records = roster_records(0, &there);
            for (speaker, _, hz, from, to) in said {
                records.extend(says(*speaker, *hz, *from, *to));
            }
            records.sort_by_key(|record| record.time);
            let records = RecordStore::from_records(records);
            let voices = ReplayVoices::index(&records);
            let people = People::new(&voices, |_| Person::default());
            Talk {
                records,
                voices,
                people,
            }
        }

        fn number(&self, name: &str) -> u16 {
            let mut order = self.people.order().iter().copied();
            let found = order.find(|speaker| self.people.name(*speaker) == name);
            found.expect("speaks")
        }

        pub(in super::super) fn plan(
            &self,
            range: Range<ReplayTime>,
            how: impl FnOnce(&mut Wanted<'_>),
        ) -> Option<Arc<VoicePlan>> {
            let sound = SoundSettings::default();
            let mut wanted = Wanted {
                range,
                people: &self.people,
                microphone: false,
                gain: 1.0,
                sound: &sound,
                tracks: 0,
                files: 0,
                plain: false,
            };
            how(&mut wanted);
            VoicePlan::new(&self.voices, &self.records, &wanted).map(Arc::new)
        }
    }

    /// A tone of `hz` as nearby speech, 8 blocks to the side of nowhere.
    fn says(speaker: Speaker, hz: f64, from: f64, to: f64) -> Vec<Record> {
        let start = (from * 1e6) as u64;
        let packets = tone_packets(hz, 0.25, to - from);
        (0u16..)
            .zip(&packets)
            .map(|(n, packet)| {
                let said = VoiceFrame {
                    reason: Reason::Nearby,
                    range: 48,
                    packet,
                    ..frame(speaker, n)
                };
                record(start + u64::from(n) * 20_000, &said)
            })
            .collect()
    }

    pub(in super::super) fn three() -> Talk {
        Talk::new(&[
            (Speaker::Own, "Alex", 700.0, 1.0, 5.0),
            (ROBIN, "Robin", 300.0, 0.0, 6.0),
            (KIM, "Kim", 400.0, 2.0, 5.5),
        ])
    }

    /// Everybody stands in a field, the ears in the middle; `x` moves everybody but the ears.
    pub(in super::super) fn field(talk: &Talk, x: f64) -> Scene {
        let listener = Listener {
            position: [0.0, 65.0, 0.0],
            yaw: 0.0,
            pitch: 0.0,
        };
        let places: Vec<Place> = (0..talk.voices.speakers().len() as u16)
            .map(|id| Place {
                id,
                position: [x + f64::from(id) * 2.0, 65.0, 3.0],
            })
            .collect();
        let ground = |_: i32, y: i32, _: i32| u16::from(y < 64);
        let mut scene = Scene::default();
        let mut surroundings = Surroundings::default();
        for _ in 0..8 {
            scene = surroundings.step(&ground, listener, &places);
        }
        scene
    }

    /// How strong a tone of `hz` is on the left of `sound` (left and right in turns), 1 for a full
    /// one.
    pub(in super::super) fn strength(sound: &[f32], hz: f64) -> f64 {
        let (mut a, mut b) = (0.0, 0.0);
        for (n, sample) in sound.iter().step_by(2).enumerate() {
            let turn = n as f64 * hz * std::f64::consts::TAU / f64::from(RATE);
            a += f64::from(*sample) * turn.cos();
            b += f64::from(*sample) * turn.sin();
        }
        (a * a + b * b).sqrt() * 4.0 / sound.len() as f64
    }

    /// The whole range, `chunk` samples at a time: the mix and every solo.
    fn all(plan: &Arc<VoicePlan>, start: u64, end: u64, chunk: usize) -> Vec<Vec<f32>> {
        let mut mix = ChatMix::new(plan, start);
        plan.scenes.note(start, &SCENE.with(Clone::clone));
        let samples = ((end - start) * u64::from(RATE) / 1_000_000) as usize;
        let mut sounds = vec![Vec::new(); plan.solos().len() + 1];
        let mut left = samples;
        while left > 0 {
            let now = left.min(chunk);
            let mut out = vec![0.0; now * 2];
            mix.add_to(&mut out);
            sounds[0].extend(out);
            for (solo, sound) in sounds[1..].iter_mut().enumerate() {
                assert_eq!(mix.sound_of(solo).len(), now * 2);
                sound.extend(mix.sound_of(solo));
            }
            left -= now;
        }
        sounds
    }

    thread_local! {
        static SCENE: Scene = field(&three(), 1.0);
    }

    /// The video has what the viewer plays: the same samples as the viewer's own player makes of
    /// the same blocks, from a start in the middle of a talk and of a block.
    #[test]
    fn it_sounds_like_the_viewer() {
        let talk = three();
        let (start, end) = (3_004_321, 4_500_000);
        let plan = talk.plan(start..end, |wanted| wanted.gain = 0.5);
        let sound = all(&plan.expect("they speak"), start, end, 4096).remove(0);
        let mut viewer = VoicePlayer::new(&talk.voices, &SoundSettings::default());
        for speaker in 0..3 {
            viewer.set_person(speaker, Person::default());
        }
        viewer.set_scene(&SCENE.with(Clone::clone));
        viewer.begin(&talk.voices, &talk.records, 300, RunUp::EXPORT, false);
        let mut expected = Vec::new();
        while expected.len() < sound.len() + 2 * BLOCK {
            let block = viewer.render(&talk.voices, &talk.records, false);
            expected.extend(block.mix.as_flattened().iter().map(|sample| sample * 0.5));
        }
        let first = (start * 48 / 1000) as usize % BLOCK;
        assert_eq!(first, 207, "in the middle of a block");
        let expected = &expected[first * 2..][..sound.len()];
        assert!(strength(&sound, 300.0) > 0.01, "there is something");
        assert!(sound == expected, "the same samples");
    }

    /// The first samples are as loud as the later ones: nobody fades in at the cut.
    #[test]
    fn it_begins_in_the_middle_of_a_talk() {
        let talk = three();
        let plan = talk.plan(3_000_000..5_000_000, |_| ());
        let sound = all(&plan.expect("they speak"), 3_000_000, 5_000_000, 4096).remove(0);
        let level = |from: usize| strength(&sound[from * 2..][..9600], 300.0);
        let (first, later) = (level(0), level(24_000));
        assert!((first / later - 1.0).abs() < 0.1, "{first} and {later}");
    }

    /// Whatever pieces the encoder asks for, and whenever: the samples are the same.
    #[test]
    fn two_exports_are_the_same() {
        let talk = three();
        let range = 1_500_000..3_250_000;
        let sounds: Vec<_> = [4096, 4096, 1, 777]
            .iter()
            .map(|chunk| {
                let plan = talk.plan(range.clone(), |wanted| {
                    wanted.tracks = 9;
                    wanted.files = 9;
                });
                all(&plan.expect("they speak"), range.start, range.end, *chunk)
            })
            .collect();
        assert_eq!(sounds[0].len(), 4, "the mix and three people");
        for (n, other) in sounds.iter().enumerate().skip(1) {
            assert!(*other == sounds[0], "export {n} is another");
        }
    }

    /// Everybody's channel has their voice and nobody else's, and all of them together are the
    /// mix.
    #[test]
    fn everybody_has_a_channel_of_their_own() {
        let mut talk = three();
        // Too quiet together for the mix's limiter.
        for speaker in 0..3 {
            talk.people.set(speaker, false, 0.6, false);
        }
        let range = 3_000_000..4_000_000;
        let plan = talk.plan(range.clone(), |wanted| {
            wanted.tracks = 9;
            wanted.gain = 0.8;
        });
        let plan = plan.expect("they speak");
        let names: Vec<_> = plan.solos().iter().map(|solo| solo.name.as_str()).collect();
        assert_eq!(names, ["Alex", "Robin", "Kim"]);
        assert!(plan.solos().iter().all(|solo| solo.track && !solo.file));
        let sounds = all(&plan, range.start, range.end, 4096);
        for (solo, own) in [(1, 700.0), (2, 300.0), (3, 400.0)] {
            for hz in [300.0, 400.0, 700.0] {
                let level = strength(&sounds[solo], hz);
                if hz == own {
                    assert!(level > 0.01, "{level} of {hz} in {solo}");
                } else {
                    assert!(level < 0.0005, "{level} of {hz} in {solo}");
                }
            }
        }
        for (n, mixed) in sounds[0].iter().enumerate() {
            let sum: f32 = sounds[1..].iter().map(|solo| solo[n]).sum();
            assert!((sum - mixed).abs() < 3e-5, "{sum} and {mixed} at {n}");
        }
    }

    /// Plain is the voice as it was said, however far away, quiet and echoing it is in the mix.
    #[test]
    fn a_plain_voice_has_no_distance_and_no_volume() {
        let mut talk = three();
        let robin = talk.number("Robin");
        talk.people.set(robin, false, 0.4, false);
        let range = 3_000_000..4_000_000;
        let mut levels = Vec::new();
        for plain in [false, true] {
            let plan = talk.plan(range.clone(), |wanted| {
                wanted.files = 9;
                wanted.gain = 0.5;
                wanted.plain = plain;
            });
            let sounds = all(&plan.expect("they speak"), range.start, range.end, 4096);
            levels.push(strength(&sounds[2], 300.0));
            let sides = sounds[2].chunks_exact(2).all(|both| both[0] == both[1]);
            assert_eq!(sides, plain, "plain is the same left and right");
            assert!(strength(&sounds[2], 400.0) < 0.0005);
        }
        assert!((0.1..0.5).contains(&levels[1]), "{levels:?}");
        // Robin's volume of 0.4 is a gain of 0.16; then the channel's volume and the distance. The
        // ear that is turned to him hears up to 2 dB more.
        let share = levels[0] / levels[1];
        let most = 0.16 * 0.5 * 1.26;
        assert!((most * 0.5..most).contains(&share), "{share} of {levels:?}");
    }

    /// Whoever is muted in the viewer is not in the export at all, nor is the own voice twice.
    #[test]
    fn a_muted_person_is_nowhere() {
        let mut talk = three();
        let range = 3_000_000..4_000_000;
        let names = |talk: &Talk, microphone| -> (Vec<String>, Vec<bool>) {
            let plan = talk.plan(range.clone(), |wanted| {
                wanted.tracks = 9;
                wanted.files = 9;
                wanted.microphone = microphone;
            });
            let Some(plan) = plan else {
                return (Vec::new(), Vec::new());
            };
            let names = plan.solos().iter().map(|solo| solo.name.clone()).collect();
            let sound = all(&plan, range.start, range.end, 4096).remove(0);
            let tones = [700.0, 300.0, 400.0].map(|hz| strength(&sound, hz) > 0.01);
            (names, tones.to_vec())
        };
        // The microphone has Alex already.
        assert_eq!(names(&talk, true).0, ["Robin", "Kim"]);
        assert_eq!(names(&talk, true).1, [false, true, true]);
        let kim = talk.number("Kim");
        talk.people.set(kim, true, 1.0, false);
        assert_eq!(names(&talk, false).0, ["Alex", "Robin"]);
        assert_eq!(names(&talk, false).1, [true, true, false]);
        talk.people.set_only(Some(kim));
        assert_eq!(names(&talk, false).0, ["Kim"]);
        assert_eq!(names(&talk, false).1, [false, false, true]);
        talk.people.set_only(None);
        for speaker in 0..3 {
            talk.people.set(speaker, true, 1.0, false);
        }
        assert!(names(&talk, false).0.is_empty(), "nobody: no plan at all");
    }

    /// Only people who speak in the range get a channel. An echo from before it is in the mix.
    #[test]
    fn whoever_is_silent_in_the_range_has_no_channel() {
        let talk = three();
        let named = |range: Range<u64>| {
            let plan = talk.plan(range, |wanted| wanted.tracks = 9)?;
            let solos = plan.solos().iter();
            Some(solos.map(|solo| solo.name.clone()).collect::<Vec<_>>())
        };
        let of = |names: &[&str]| Some(names.iter().map(|name| (*name).to_owned()).collect());
        assert_eq!(named(0..900_000), of(&["Robin"]));
        assert_eq!(named(5_200_000..5_400_000), of(&["Robin", "Kim"]));
        // Alex's last frame ends at 5.0 seconds.
        assert_eq!(named(4_990_000..5_400_000), of(&["Alex", "Robin", "Kim"]));
        assert_eq!(named(6_100_000..7_000_000), of(&[]));
        assert_eq!(named(16_100_000..17_000_000), None);
        assert!(talk.plan(0..900_000, |wanted| wanted.gain = 0.0).is_none());
    }

    /// Too many people for the tracks: the last track has everybody who speaks least. The files
    /// have everybody.
    #[test]
    fn some_share_a_track_when_there_are_too_many() {
        let said: Vec<_> = (0..7u16)
            .map(|n| {
                let hz = 300.0 + 100.0 * f64::from(n);
                let until = 3.0 - 0.1 * f64::from(n);
                (Speaker::Number(n + 1), "", hz, 0.0, until)
            })
            .collect();
        let talk = Talk::new(&said);
        let range = 1_000_000..2_000_000;
        let plan = talk.plan(range.clone(), |wanted| {
            wanted.tracks = 3;
            wanted.files = 100;
        });
        let plan = plan.expect("they speak");
        let solos = plan.solos();
        let shown: Vec<_> = solos
            .iter()
            .map(|solo| (solo.name.as_str(), solo.track, solo.file))
            .collect();
        assert_eq!(
            shown,
            [
                ("Unknown player 1", true, true),
                ("Unknown player 2", true, true),
                ("Others", true, false),
                ("Unknown player 3", false, true),
                ("Unknown player 4", false, true),
                ("Unknown player 5", false, true),
                ("Unknown player 6", false, true),
                ("Unknown player 7", false, true),
            ]
        );
        let mut mix = ChatMix::new(&plan, range.start);
        plan.scenes.note(range.start, &field(&talk, 1.0));
        let mut out = vec![0.0; 48_000];
        mix.add_to(&mut out);
        for n in 0..7 {
            let level = strength(&mix.sound_of(2)[9_600..], 300.0 + 100.0 * f64::from(n));
            assert_eq!(level > 0.002, n >= 2, "{level} of {n}");
        }
        // One track for all of them has no "others".
        let one = talk.plan(range, |wanted| wanted.tracks = 1);
        let one = one.expect("they speak");
        assert_eq!(one.solos().len(), 1);
        assert_eq!(one.solos()[0].name, "Voice chat");
    }

    /// A picture says where everybody is from its own time on, whoever is faster.
    #[test]
    fn everybody_is_where_the_picture_shows_them() {
        let talk = three();
        let scenes: Vec<Scene> = (0..4).map(|x| field(&talk, f64::from(x))).collect();
        let log = SceneLog::default();
        let mut now = Scene::default();
        log.at(5, &mut now);
        assert_eq!(now, Scene::default(), "nothing is known yet");
        log.note(33_333, &scenes[0]);
        log.at(0, &mut now);
        assert_eq!(now, scenes[0], "the first one holds before its time");
        // Two in the same block, one drawn twice, one at the edge of a block.
        log.note(51_000, &scenes[3]);
        log.note(59_000, &scenes[1]);
        log.note(59_000, &scenes[1]);
        log.note(80_000, &scenes[2]);
        for (block, scene) in [(4, 0), (5, 0), (6, 1), (7, 1), (8, 2), (90, 2)] {
            log.at(block, &mut now);
            assert_eq!(now, scenes[scene], "block {block}");
        }
        log.clear();
        log.note(10_000, &scenes[3]);
        log.at(0, &mut now);
        assert_eq!(now, scenes[3], "another pass begins at its start");
    }

    /// Somebody walks from one side to the other: the sound goes with them.
    #[test]
    fn a_voice_moves_with_its_speaker() {
        let talk = Talk::new(&[(ROBIN, "Robin", 300.0, 0.0, 4.0)]);
        let plan = talk.plan(0..4_000_000, |_| ()).expect("Robin speaks");
        let mut mix = ChatMix::new(&plan, 0);
        let mut sides = Vec::new();
        for picture in 0..60u64 {
            let x = f64::from(picture as u32) / 59.0 * 20.0 - 10.0;
            plan.scenes.note(picture * 50_000, &field(&talk, x));
            // The sound up to this picture.
            if picture > 0 {
                let mut out = vec![0.0; 4_800];
                mix.add_to(&mut out);
                let right: Vec<f32> = out.iter().skip(1).chain(&[0.0]).copied().collect();
                sides.push(strength(&out, 300.0) - strength(&right, 300.0));
            }
        }
        // Yaw 0 looks along +z: +x is on the left.
        assert!(sides[5] < 0.0, "from the right: {sides:?}");
        assert!(sides[55] > 0.0, "to the left: {sides:?}");
    }
}
