//! Plays the voices of a replay: the same chain as for live voices, without a network, a device
//! or a thread.

use std::collections::{hash_map, BTreeMap, HashMap};

use crate::acoustics::{Listener, Scene};
use crate::chat::Talking;
use crate::codec::{Decoder, FRAME, RATE};
use crate::loudness::Limiter;
use crate::mixer::{level_after, Heard, Mixer, Stem, BLOCK};
use crate::settings::{volume_gain, Person, SoundSettings};
use crate::stream::About;
use crate::wire::{Falloff, Kind, MAX_OPUS};

/// How long before its time a frame goes into the mixer, in seconds, and when it counts as having
/// come: the mixer holds it back for 10 ms at least, and a little more leaves no doubt.
const AHEAD: f64 = 0.01;
const HELD: f64 = 0.012;
/// The most frames that wait for their time: 20 minutes of one voice.
const MOST_WAITING: usize = 60_000;

/// 20 ms of a voice for [`Playback`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlaybackFrame<'a> {
    /// Whose voice it is: a number the caller gives every person. It is
    /// [`Talking::id`], [`RenderedVoice::voice`] and [`crate::acoustics::Place::id`].
    pub voice: u16,
    /// Grows by one with every frame of the voice; a gap is a frame that was lost.
    pub sequence: u16,
    /// Why it was heard.
    pub kind: Kind,
    /// The speaker whispered.
    pub whisper: bool,
    /// The last frame of a talk; its Opus packet may be empty.
    pub last: bool,
    /// The group, 0 for none.
    pub group: u16,
    /// How far the voice carries, in blocks.
    pub range: u8,
    /// Where it came from, if the server said so.
    pub position: Option<[f32; 3]>,
    /// The Opus packet.
    pub opus: &'a [u8],
}

/// One voice of a [`Rendered`] block alone.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedVoice {
    /// Whose it is ([`PlaybackFrame::voice`]).
    pub voice: u16,
    /// The voice as it was said, one channel: without volumes, distance, walls, direction and
    /// echo, only evened out (if [`SoundSettings::even_out`] is on).
    pub dry: [f32; Playback::BLOCK],
    /// Its part of the mix, left and right, with its own echo, before the mix's limiter. All of
    /// them together are the mix, which is [`Playback::MIX_DELAY`] samples later, as long as that is
    /// not too loud.
    pub heard: [[f32; 2]; Playback::BLOCK],
}

/// 10 ms of sound.
#[derive(Debug, Clone, PartialEq)]
pub struct Rendered {
    /// What the listener hears, left and right.
    pub mix: [[f32; 2]; Playback::BLOCK],
    /// Everybody who is heard in it, if that was asked for, also those of whom only the echo is
    /// left. Who is missing is silent.
    pub voices: Vec<RenderedVoice>,
}

struct Waiting {
    about: About,
    voice: u16,
    sequence: u16,
    last: bool,
    opus: Vec<u8>,
}

/// Plays kept voices again, with a clock of its own that only moves while something is rendered.
///
/// It makes no difference whether a second of sound takes a second (a viewer) or some
/// milliseconds (an export). The same calls always give the same samples.
///
/// ```
/// use mc_voice::{Kind, Playback, PlaybackFrame};
///
/// let mut playback = Playback::new();
/// // Any time before it is to be heard, 10 ms at the latest:
/// playback.feed(0.5, &PlaybackFrame {
///     voice: 1,
///     sequence: 0,
///     kind: Kind::Group,
///     whisper: false,
///     last: true,
///     group: 3,
///     range: 0,
///     position: None,
///     opus: &[],
/// });
/// let mut sound = [[0.0f32; 2]; 800];
/// playback.render(&mut sound);
/// ```
pub struct Playback {
    mixer: Mixer,
    /// Blocks since the clock was set, and what it was set to, in seconds.
    blocks: u64,
    start: f64,
    /// Frames whose time has not come, by time (in microseconds) and in the order they came.
    waiting: BTreeMap<(i64, u64), Waiting>,
    fed: u64,
    people: HashMap<u16, f32>,
    groups: HashMap<u16, f32>,
    /// `people` or `groups` changed.
    changed: bool,
    stems: Vec<Stem>,
    /// The last block, and how much of it was given out.
    rendered: Rendered,
    given: usize,
}

impl Default for Playback {
    fn default() -> Self {
        Playback::new()
    }
}

impl Playback {
    /// Samples per second.
    pub const RATE: u32 = RATE as u32;
    /// Samples of a [`Rendered`] block: 10 ms.
    pub const BLOCK: usize = BLOCK;
    /// How many samples later a voice is in [`Rendered::mix`] than on its own: the mix's limiter
    /// looks ahead.
    pub const MIX_DELAY: usize = Limiter::<2>::DELAY;

    /// A playback whose clock stands at 0.
    #[must_use]
    pub fn new() -> Playback {
        Playback {
            mixer: Mixer::new(),
            blocks: 0,
            start: 0.0,
            waiting: BTreeMap::new(),
            fed: 0,
            people: HashMap::new(),
            groups: HashMap::new(),
            changed: false,
            stems: Vec::new(),
            rendered: Rendered {
                mix: [[0.0; 2]; BLOCK],
                voices: Vec::new(),
            },
            given: BLOCK,
        }
    }

    /// How the listener wants to hear voices. The device in it is not used.
    pub fn set_settings(&mut self, sound: &SoundSettings) {
        self.mixer.set_settings(sound.clone());
    }

    /// How voices get quieter with distance on the server of this replay
    /// ([`crate::Rules::falloff`]).
    pub fn set_falloff(&mut self, falloff: Falloff) {
        self.mixer.set_falloff(falloff);
    }

    /// The volume of one voice, and whether it is muted.
    pub fn set_voice(&mut self, voice: u16, person: Person) {
        self.people.insert(voice, person.gain());
        self.changed = true;
    }

    /// The volume of one group (1 = 100 %).
    pub fn set_group_volume(&mut self, group: u16, volume: f32) {
        self.groups.insert(group, volume_gain(volume));
        self.changed = true;
    }

    /// Where the listener and the speakers are and what the world does to the voices, from now on
    /// (as [`crate::VoiceChat::set_scene`]).
    pub fn set_scene(&mut self, scene: &Scene) {
        let now = self.next_block();
        self.mixer.set_scene(scene, now);
    }

    /// The listener's ears alone.
    pub fn set_listener(&mut self, listener: Listener) {
        self.mixer.set_listener(listener);
    }

    /// Takes a frame whose sound is to begin at `at` seconds on this clock. The order does not
    /// matter, but it has to come at least 10 ms before its time. False when it is not taken: too
    /// many wait already, or it is not possible at all.
    pub fn feed(&mut self, at: f64, frame: &PlaybackFrame<'_>) -> bool {
        let possible = at.is_finite()
            && at.abs() < 1e9
            && frame.opus.len() <= MAX_OPUS
            && frame
                .position
                .is_none_or(|at| at.iter().all(|value| value.is_finite()));
        if !possible || self.waiting.len() >= MOST_WAITING {
            return false;
        }
        self.fed += 1;
        let waiting = Waiting {
            about: About {
                kind: frame.kind,
                group: frame.group,
                whisper: frame.whisper,
                range: frame.range,
                position: frame.position,
            },
            voice: frame.voice,
            sequence: frame.sequence,
            last: frame.last,
            opus: frame.opus.to_vec(),
        };
        let key = ((at * 1e6).round() as i64, self.fed);
        self.waiting.insert(key, waiting);
        if let hash_map::Entry::Vacant(place) = self.people.entry(frame.voice) {
            place.insert(1.0);
            self.changed = true;
        }
        true
    }

    /// Jumps: the clock stands at `at` seconds, every frame that was fed is forgotten and nobody
    /// is heard. The settings and the volumes stay.
    ///
    /// After a jump into the middle of a talk the voice begins softly, and how loud each voice
    /// usually is has to be learned again: whoever needs the first moments as they were begins
    /// some seconds earlier and throws them away. That takes milliseconds.
    pub fn reset(&mut self, at: f64) {
        self.start = if at.is_finite() { at } else { 0.0 };
        self.blocks = 0;
        self.waiting.clear();
        self.mixer.forget_sound();
        self.given = BLOCK;
        self.rendered.voices.clear();
    }

    /// The time of the next sample that [`Playback::render`] gives, in seconds.
    #[must_use]
    pub fn time(&self) -> f64 {
        self.next_block() - (BLOCK - self.given) as f64 / RATE as f64
    }

    /// When the next block begins.
    fn next_block(&self) -> f64 {
        self.start + (self.blocks * BLOCK as u64) as f64 / RATE as f64
    }

    /// The next samples of the mix, as many as `out` has room for.
    pub fn render(&mut self, out: &mut [[f32; 2]]) {
        let mut done = 0;
        while done < out.len() {
            if self.given == BLOCK {
                self.make_block(false);
                self.given = 0;
            }
            let count = (out.len() - done).min(BLOCK - self.given);
            out[done..done + count]
                .copy_from_slice(&self.rendered.mix[self.given..self.given + count]);
            self.given += count;
            done += count;
        }
    }

    /// The next 10 ms, on request with every voice alone as well. (What is left of the last block
    /// after a [`Playback::render`] is skipped.)
    ///
    /// Ask for every voice from the start or not at all: the echo of a voice alone begins with
    /// the first block it was asked for.
    pub fn render_block(&mut self, each_voice: bool) -> &Rendered {
        self.make_block(each_voice);
        self.given = BLOCK;
        &self.rendered
    }

    fn make_block(&mut self, each_voice: bool) {
        if std::mem::take(&mut self.changed) {
            self.mixer
                .set_people(self.people.iter().map(|(voice, gain)| (*voice, *gain)));
            self.mixer
                .set_groups(self.groups.iter().map(|(group, gain)| (*group, *gain)));
        }
        let now = self.next_block();
        let due = ((now + AHEAD) * 1e6).round() as i64;
        while let Some(entry) = self.waiting.first_entry() {
            if entry.key().0 > due {
                break;
            }
            let at = entry.key().0 as f64 / 1e6;
            let frame = entry.remove();
            let heard = Heard {
                sequence: frame.sequence,
                about: frame.about,
                last: frame.last,
                opus: &frame.opus,
            };
            self.mixer
                .push(u32::from(frame.voice), &heard, at - HELD, 0.0);
        }
        self.blocks += 1;
        self.rendered.voices.clear();
        if each_voice {
            self.stems.clear();
            self.mixer
                .mix(&mut self.rendered.mix, now, Some(&mut self.stems));
            self.rendered
                .voices
                .extend(self.stems.drain(..).filter_map(|stem| {
                    Some(RenderedVoice {
                        voice: u16::try_from(stem.key).ok()?,
                        dry: stem.dry,
                        heard: stem.heard,
                    })
                }));
        } else {
            self.mixer.mix(&mut self.rendered.mix, now, None);
        }
    }

    /// Whether somebody is heard whose place matters, so that [`Playback::set_scene`] is worth its
    /// work.
    #[must_use]
    pub fn needs_scene(&self) -> bool {
        self.mixer.needs_scene()
    }

    /// Who is heard now.
    #[must_use]
    pub fn talking(&self) -> Vec<Talking> {
        self.mixer
            .speakers()
            .iter()
            .filter_map(Talking::from_speaker)
            .collect()
    }
}

/// How loud a voice is, for a meter, from its packets alone: a replay shows who talks also while
/// it is not heard. Every voice needs a meter of its own.
pub struct PacketMeter {
    decoder: Option<Decoder>,
    sound: [f32; FRAME],
    level: f32,
}

impl Default for PacketMeter {
    fn default() -> Self {
        PacketMeter::new()
    }
}

impl PacketMeter {
    /// A meter that shows silence. The first two or three packets of a talk, or of a place in the
    /// middle of one, are measured roughly.
    #[must_use]
    pub fn new() -> PacketMeter {
        PacketMeter {
            decoder: Decoder::new(),
            sound: [0.0; FRAME],
            level: 0.0,
        }
    }

    /// Takes the voice's next packet and says how loud it is then, 0 to 1 like
    /// [`Talking::level`].
    pub fn take(&mut self, opus: &[u8]) -> f32 {
        match &mut self.decoder {
            Some(decoder) if !opus.is_empty() => decoder.decode(opus, &mut self.sound),
            _ => self.sound.fill(0.0),
        }
        self.level = level_after(&self.sound, self.level);
        self.level
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acoustics::{Room, SpeakerScene, Walls};
    use crate::codec::{unpacked, Encoder, FRAME};
    use crate::testing::{chord, delay, largest_bend, level_db, MadeUpVoice};

    /// A voice of a replay: its sound, and its packets.
    struct Recorded {
        packets: Vec<Vec<u8>>,
        /// What is in them.
        sound: Vec<f32>,
    }

    fn recorded(sound: Vec<f32>) -> Recorded {
        let mut encoder = Encoder::new().expect("an encoder");
        let (frames, _) = sound.as_chunks::<FRAME>();
        let packets: Vec<Vec<u8>> = frames
            .iter()
            .map(|frame| encoder.encode(frame).to_vec())
            .collect();
        let sound = unpacked(&packets);
        Recorded { packets, sound }
    }

    impl Recorded {
        /// Feeds every frame of it from the time `from` on. The first one begins at 0.
        fn feed(&self, playback: &mut Playback, voice: u16, kind: Kind, from: f64) {
            for (at, opus) in self.packets.iter().enumerate() {
                let time = at as f64 * 0.02;
                if time < from {
                    continue;
                }
                let frame = PlaybackFrame {
                    voice,
                    sequence: at as u16,
                    kind,
                    whisper: false,
                    last: at + 1 == self.packets.len(),
                    group: 0,
                    range: 32,
                    position: None,
                    opus,
                };
                assert!(playback.feed(time, &frame));
            }
        }
    }

    fn left(sound: &[[f32; 2]]) -> Vec<f32> {
        sound.iter().map(|sample| sample[0]).collect()
    }

    fn scene(places: &[(u16, [f64; 3])]) -> Scene {
        Scene {
            speakers: places
                .iter()
                .map(|(id, position)| SpeakerScene {
                    id: *id,
                    position: *position,
                    walls: Walls {
                        gain: [0.9, 0.7, 0.5],
                    },
                    room: Room::OPEN,
                })
                .collect(),
            ..Scene::default()
        }
    }

    #[test]
    fn a_voice_is_heard_at_its_time() {
        let voice = recorded(MadeUpVoice::new(1).speak(6.0));
        let mut playback = Playback::new();
        voice.feed(&mut playback, 1, Kind::Group, 0.0);
        let mut heard = vec![[0.0; 2]; 7 * RATE];
        for piece in heard.chunks_mut(735) {
            playback.render(piece);
        }
        assert!((playback.time() - 7.0).abs() < 1e-3);
        let (ms, likeness) = delay(&voice.sound, &left(&heard), 1.0, 4.0, 200.0);
        // Only the limiter looks 1.3 ms ahead; the evening out changes the sound a little.
        assert!(
            (1.0..1.7).contains(&ms) && likeness > 0.95,
            "{ms} {likeness}"
        );
        assert!(playback.talking().is_empty());
    }

    /// The bar of the packets alone is the bar of the voice that is played, and it falls when the
    /// talk is over. A meter that begins in the middle is right after three packets.
    #[test]
    fn a_meter_shows_a_voice_that_is_not_played() {
        let voice = recorded(MadeUpVoice::new(3).speak(4.0));
        let mut playback = Playback::new();
        playback.set_settings(&SoundSettings {
            even_out: false,
            ..SoundSettings::default()
        });
        voice.feed(&mut playback, 1, Kind::Group, 0.0);
        let mut heard = Vec::new();
        for _ in 0..200 {
            playback.render_block(false);
            playback.render_block(false);
            heard.push(playback.talking().first().map_or(0.0, |one| one.level));
        }
        let mut meter = PacketMeter::new();
        let shown: Vec<f32> = voice.packets.iter().map(|p| meter.take(p)).collect();
        let off = |shown: &[f32], heard: &[f32]| {
            let off = std::iter::zip(shown, heard).map(|(shown, heard)| (shown - heard).abs());
            off.sum::<f32>() / shown.len() as f32
        };
        assert!(heard.iter().any(|level| *level > 0.7), "somebody speaks");
        assert!(off(&shown, &heard) < 0.05, "{}", off(&shown, &heard));
        let mut late = PacketMeter::new();
        let rest: Vec<f32> = voice.packets[80..].iter().map(|p| late.take(p)).collect();
        let once = off(&rest[3..], &shown[83..]);
        assert!(once < 0.03, "{once}");
        // The end of a talk has no sound in it; and nothing that is broken shows as loud.
        let last = meter.take(&[]);
        assert!(last < shown[shown.len() - 1].max(0.1));
        for _ in 0..12 {
            meter.take(&[]);
        }
        assert_eq!(meter.take(&[]), 0.0);
        assert!(PacketMeter::new().take(&[0xFF, 0xFF, 0xFF]) < 0.2);
    }

    #[test]
    fn the_same_calls_give_the_same_samples() {
        let voices: Vec<Recorded> = (1..=5)
            .map(|voice| recorded(MadeUpVoice::new(voice).speak(4.0)))
            .collect();
        let run = |each: bool| {
            let mut playback = Playback::new();
            for (voice, recorded) in voices.iter().enumerate() {
                recorded.feed(&mut playback, voice as u16 + 1, Kind::Nearby, 0.0);
            }
            let mut mix = Vec::new();
            let mut stems = Vec::new();
            for block in 0..450 {
                if block % 5 == 0 {
                    let at = f64::from(block) * 0.02;
                    playback.set_scene(&scene(&[
                        (1, [at, 0.0, 3.0]),
                        (2, [2.0, 0.0, -at]),
                        (3, [0.0, 5.0, 0.0]),
                        (4, [-at, 0.0, 0.0]),
                        (5, [1.0, 0.0, 1.0]),
                    ]));
                }
                let rendered = playback.render_block(each);
                mix.extend(rendered.mix);
                stems.extend(rendered.voices.clone());
            }
            (mix, stems)
        };
        let (mix, stems) = run(true);
        let (again, stems_again) = run(true);
        assert!(level_db(&left(&mix)) > -40.0);
        assert_eq!(mix, again);
        assert_eq!(stems, stems_again);
        // Asking for each voice does not change the mix either.
        assert_eq!(run(false).0, mix);
    }

    #[test]
    fn after_a_jump_nothing_old_is_heard_and_nothing_clicks() {
        let voice = recorded(chord(8 * RATE));
        let mut playback = Playback::new();
        voice.feed(&mut playback, 1, Kind::Group, 0.0);
        let mut heard = vec![[0.0; 2]; 2 * RATE];
        playback.render(&mut heard);
        assert_eq!(playback.talking().len(), 1);

        // To a place where nobody speaks: silence at once.
        playback.reset(100.0);
        assert!((playback.time() - 100.0).abs() < 1e-9);
        assert!(playback.talking().is_empty());
        playback.render(&mut heard);
        assert!(heard.iter().flatten().all(|sample| *sample == 0.0));

        // Into the middle of the talk, as often as a hand can drag a slider.
        for jump in 0..12 {
            let to = 5.0 - f64::from(jump) * 0.313;
            playback.reset(to);
            voice.feed(&mut playback, 1, Kind::Group, to);
            let mut heard = vec![[0.0; 2]; RATE / 4];
            playback.render(&mut heard);
            let sound = left(&heard);
            assert!(largest_bend(&sound) < 0.02, "{}", largest_bend(&sound));
            assert_eq!(sound[0], 0.0);
            assert!(level_db(&sound[RATE / 10..]) > -30.0, "it is heard again");
        }
    }

    #[test]
    fn one_can_be_muted_and_one_turned_up() {
        let voice = recorded(chord(6 * RATE));
        let mut playback = Playback::new();
        playback.set_settings(&SoundSettings {
            even_out: false,
            ..SoundSettings::default()
        });
        voice.feed(&mut playback, 1, Kind::Group, 0.0);
        let level = |playback: &mut Playback| {
            let mut heard = vec![[0.0; 2]; RATE];
            playback.render(&mut heard);
            level_db(&left(&heard[RATE / 2..]))
        };
        let full = level(&mut playback);
        playback.set_voice(
            1,
            Person {
                volume: 0.5,
                muted: false,
            },
        );
        assert!((level(&mut playback) - full + 12.0).abs() < 0.3);
        playback.set_voice(
            1,
            Person {
                volume: 1.0,
                muted: true,
            },
        );
        assert!(level(&mut playback) < -120.0);
        playback.set_voice(1, Person::default());
        playback.set_group_volume(0, 0.5);
        assert!((level(&mut playback) - full + 12.0).abs() < 0.3);
    }

    #[test]
    fn every_voice_alone_has_its_echo_and_the_same_sound_as_in_the_mix() {
        let voices = [1, 2].map(|voice| recorded(MadeUpVoice::new(voice).speak(3.0)));
        let cave = Room {
            decay: [2.0, 1.6, 1.0],
            size: 5.0,
            nearest: 2.0,
            strength: 1.0,
        };
        let mut scene = scene(&[(1, [3.0, 0.0, 1.0]), (2, [-2.0, 0.0, 5.0])]);
        scene.room = cave;
        for speaker in &mut scene.speakers {
            speaker.room = cave;
        }
        let mut playback = Playback::new();
        for (voice, recorded) in (1..).zip(&voices) {
            recorded.feed(&mut playback, voice, Kind::Nearby, 0.0);
        }
        let mut sum = Vec::new();
        let mut mix = Vec::new();
        let mut ringing = 0;
        for block in 0..600 {
            if block % 5 == 0 {
                playback.set_scene(&scene);
            }
            let rendered = playback.render_block(true);
            mix.extend(rendered.mix);
            let mut all = [[0.0f32; 2]; Playback::BLOCK];
            for voice in &rendered.voices {
                for (sum, sample) in all.iter_mut().zip(&voice.heard) {
                    sum[0] += sample[0];
                    sum[1] += sample[1];
                }
                ringing += usize::from(voice.dry == [0.0; Playback::BLOCK]);
            }
            sum.extend(all);
        }
        // The mix has gone through its limiter.
        for (mixed, added) in mix[Limiter::<2>::DELAY..].iter().zip(&sum) {
            assert!((mixed[0] - added[0]).abs() < 1e-4 && (mixed[1] - added[1]).abs() < 1e-4);
        }
        assert!(ringing > 100, "{ringing} blocks of echo alone");
        assert!(
            playback.render_block(true).voices.is_empty(),
            "silent at last"
        );
    }

    #[test]
    fn nonsense_is_not_taken() {
        let mut playback = Playback::new();
        let good = PlaybackFrame {
            voice: 1,
            sequence: 0,
            kind: Kind::Nearby,
            whisper: false,
            last: false,
            group: 0,
            range: 0,
            position: None,
            opus: &[1, 2, 3],
        };
        for at in [f64::NAN, f64::INFINITY, -1e300] {
            assert!(!playback.feed(at, &good));
        }
        let nowhere = PlaybackFrame {
            position: Some([f32::NAN; 3]),
            ..good
        };
        assert!(!playback.feed(1.0, &nowhere));
        let too_long = PlaybackFrame {
            opus: &[0; MAX_OPUS + 1],
            ..good
        };
        assert!(!playback.feed(1.0, &too_long));
        // Broken packets, some of them long over, and a clock that is no number.
        for at in 0..100 {
            assert!(playback.feed(f64::from(at) * 0.01 - 0.5, &good));
        }
        let mut heard = vec![[0.0; 2]; RATE];
        playback.render(&mut heard);
        assert!(heard.iter().flatten().all(|sample| sample.is_finite()));
        playback.reset(f64::NAN);
        assert_eq!(playback.time(), 0.0);
        let mut taken = 0;
        while playback.feed(1e6, &good) {
            taken += 1;
        }
        assert_eq!(taken, MOST_WAITING);
    }
}
