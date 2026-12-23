//! From the microphone to packets: what the player says, cleaned, at one loudness, and only while
//! they want to be heard.
//!
//! - A key (push to talk or whisper) opens it at once, and it stays open for a short tail after the
//!   key. Nothing from before the key goes out, but for the 10 ms the noise suppression is late.
//! - The voice opens it when it is louder than the threshold. Then the last [`LEAD_IN`] blocks go
//!   out as well, so that the first syllable is whole, and it stays open over short pauses.
//! - A microphone that the player switched on works the same way, but with a threshold so low
//!   ([`SILENCE_DB`]) that only silence stays under it: nobody is shown as talking who is not.
//! - While nobody could hear the player and nobody looks at the level, the sound chain rests; only
//!   the last moments are kept, to start it with.

use std::collections::VecDeque;

use crate::chat::MicrophoneTest;
use crate::codec::{Encoder, FRAME};
use crate::filter::HighPass;
use crate::loudness::{glide, Leveller, Limiter};
use crate::mixer::BLOCK;
use crate::noise::Denoiser;
use crate::settings::{volume_gain, Activation, MicrophoneSettings};
use crate::wire::Target;
use crate::MicrophoneReading;

/// Blocks from before the voice opened the microphone: 80 ms.
const LEAD_IN: usize = 8;
/// Blocks the chain is started with after a rest.
const WARM_UP: usize = 12;
/// Blocks the chain goes on after it was needed last: 2 seconds.
const AWAKE: u32 = 200;
/// Rumble below this is no voice.
const LOWEST_HZ: f32 = 80.0;
/// The most dB the levelling adds or takes.
const UP_DB: f32 = 18.0;
const DOWN_DB: f32 = 20.0;
/// The loudest sample that is packed: -1 dBFS.
const CEILING: f32 = 0.89;
/// Quieter than this is silence, for a microphone that is switched on, and how long it goes on
/// being sent then: longer than a pause between two sentences.
const SILENCE_DB: f32 = -60.0;
const SILENT_FOR: u32 = 100;
/// The shown level falls by so many dB a block after a louder one: 60 dB a second.
const FALL_DB: f32 = 0.6;

/// What the keys, the rules and the settings say about talking right now.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Gate {
    /// Nobody may hear the player now: muted, forbidden, or not connected. Ends a talk at once.
    pub(crate) shut: bool,
    /// A key that opens the microphone is held.
    pub(crate) key: bool,
    /// The player switched the microphone on.
    pub(crate) open: bool,
    /// To whom the player speaks, as far as the server allows it.
    pub(crate) target: Target,
    pub(crate) test: MicrophoneTest,
}

/// 20 ms of the player's voice, packed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Said {
    /// It belongs to a microphone test: only the player themself may hear it.
    pub(crate) test: bool,
    pub(crate) sequence: u16,
    pub(crate) target: Target,
    pub(crate) last: bool,
    pub(crate) opus: Vec<u8>,
    /// How many blocks before the end of the newest one its sound begins.
    pub(crate) ago: u32,
}

/// The microphone's sound chain and what opens it.
pub(crate) struct Mic {
    settings: MicrophoneSettings,
    encoder: Encoder,
    high_pass: HighPass,
    denoiser: Denoiser,
    leveller: Leveller,
    limiter: Limiter<1>,
    /// The volume at the end of the last block.
    volume: f32,
    /// Untouched blocks from while the chain rests.
    raw: VecDeque<[f32; BLOCK]>,
    /// Finished blocks that were not sent, the newest last.
    ready: VecDeque<[f32; BLOCK]>,
    /// Blocks until the chain rests.
    awake: u32,
    /// The chain still holds sound that nobody may ever hear.
    secret: bool,
    /// The mean square of the last block.
    power: f32,
    level_db: f32,
    shown_db: f32,

    open: bool,
    /// The player had switched it on, as of the last block.
    switched_on: bool,
    /// The talk belongs to a microphone test.
    test: bool,
    target: Target,
    /// Blocks the microphone stays open without a key, and without a voice.
    key_left: u32,
    voice_left: u32,
    /// Blocks until a whisper may become loud again.
    whisper_left: u32,
    /// The first half of the next packet.
    half: Option<[f32; BLOCK]>,
    sequence: u16,
}

/// A setting in milliseconds, as blocks.
fn blocks(ms: u32) -> u32 {
    ms.min(10_000).div_ceil(10)
}

fn power(block: &[f32]) -> f32 {
    block.iter().map(|sample| sample * sample).sum::<f32>() / block.len().max(1) as f32
}

fn db(power: f32) -> f32 {
    (10.0 * (power + 1e-12).log10()).max(MicrophoneReading::SILENT_DB)
}

impl Mic {
    /// `sequence`: the number of the first packet. `None` only if the library refuses its own
    /// defaults.
    pub(crate) fn new(sequence: u16) -> Option<Mic> {
        Some(Mic {
            settings: MicrophoneSettings::default(),
            encoder: Encoder::new()?,
            high_pass: HighPass::new(LOWEST_HZ),
            denoiser: Denoiser::new(),
            leveller: Leveller::new(UP_DB, DOWN_DB),
            limiter: Limiter::new(CEILING),
            volume: 1.0,
            raw: VecDeque::with_capacity(WARM_UP + 1),
            ready: VecDeque::with_capacity(LEAD_IN + 1),
            awake: 0,
            secret: false,
            power: 0.0,
            level_db: MicrophoneReading::SILENT_DB,
            shown_db: MicrophoneReading::SILENT_DB,
            open: false,
            switched_on: false,
            test: false,
            target: Target::default(),
            key_left: 0,
            voice_left: 0,
            whisper_left: 0,
            half: None,
            sequence,
        })
    }

    pub(crate) fn set_settings(&mut self, settings: &MicrophoneSettings) {
        self.settings.clone_from(settings);
    }

    /// What the server allows, and whether packets may get lost on their way.
    pub(crate) fn set_limits(&mut self, kbps: u16, most: u16, lossy: bool) {
        self.encoder.set_limits(kbps, most);
        self.encoder.set_lossy(lossy);
    }

    /// The level for the player's meter, in dBFS: it falls more slowly than the sound.
    pub(crate) fn shown_db(&self) -> f32 {
        self.shown_db
    }

    /// Whether the player is heard now, and by whom.
    pub(crate) fn talking(&self) -> Option<Target> {
        self.open.then_some(self.target)
    }

    /// The device is closed: ends a talk, and forgets what was heard.
    pub(crate) fn close(&mut self, out: &mut Vec<Said>) {
        self.end(None, out);
        self.raw.clear();
        self.ready.clear();
        self.awake = 0;
        self.power = 0.0;
        self.level_db = MicrophoneReading::SILENT_DB;
        self.shown_db = MicrophoneReading::SILENT_DB;
    }

    /// Takes the next 10 ms from the device and appends the packets that are to be sent now.
    pub(crate) fn process(&mut self, block: &[f32; BLOCK], gate: &Gate, out: &mut Vec<Said>) {
        // Whatever a driver delivers.
        let block = block.map(|sample| {
            if sample.is_finite() {
                sample.clamp(-2.0, 2.0)
            } else {
                0.0
            }
        });
        let voice_mode = self.settings.activation == Activation::Voice;
        // The chain only takes away before the level is read, so the raw level is never lower.
        let raw_db = db(power(&block)) + 20.0 * (volume_gain(self.settings.volume) + 1e-6).log10();
        let threshold = self.threshold();
        let needed = gate.test != MicrophoneTest::Off
            || (!gate.shut && (gate.key || gate.open || (voice_mode && raw_db >= threshold - 6.0)))
            || self.open;
        if needed {
            self.awake = AWAKE;
        } else if self.awake > 0 {
            self.awake -= 1;
        }
        // Nothing from while it is shut is ever sent, also not as the start of a later word.
        if gate.shut {
            self.raw.clear();
            self.secret = true;
        } else if std::mem::take(&mut self.secret) {
            self.forget();
        }
        if self.awake == 0 {
            if !gate.shut {
                if self.raw.len() >= WARM_UP {
                    self.raw.pop_front();
                }
                self.raw.push_back(block);
            }
            self.ready.clear();
            self.power = 0.0;
            self.level_db = raw_db.max(MicrophoneReading::SILENT_DB);
            self.show();
            return;
        }
        for mut before in std::mem::take(&mut self.raw) {
            self.run(&mut before);
            self.keep(before);
        }
        let mut now = block;
        self.run(&mut now);
        self.show();
        self.keep(now);
        self.decide(gate, voice_mode, out);
    }

    /// The level that opens the microphone; a setting that is no number never does.
    fn threshold(&self) -> f32 {
        if self.settings.threshold_db.is_nan() {
            return f32::INFINITY;
        }
        self.settings.threshold_db
    }

    /// Forgets the last moments: the parts of the chain hold some of the sound for a while.
    fn forget(&mut self) {
        self.high_pass = HighPass::new(LOWEST_HZ);
        self.denoiser = Denoiser::new();
        self.limiter = Limiter::new(CEILING);
        self.power = 0.0;
    }

    /// The chain: everything that happens to the sound before it is packed.
    fn run(&mut self, block: &mut [f32; BLOCK]) {
        self.high_pass.process(block);
        let volume = volume_gain(self.settings.volume);
        glide(block, self.volume, volume);
        self.volume = volume;
        self.denoiser
            .process(block, self.settings.noise_suppression);
        let now = power(block);
        // Over 20 ms, so that a single click does not open the microphone.
        self.level_db = db((self.power + now) * 0.5);
        self.power = now;
        self.leveller.process(block, self.settings.auto_volume);
        let (sound, _) = block.as_chunks_mut::<1>();
        self.limiter.process(sound);
    }

    fn keep(&mut self, block: [f32; BLOCK]) {
        if self.ready.len() > LEAD_IN {
            self.ready.pop_front();
        }
        self.ready.push_back(block);
    }

    fn show(&mut self) {
        self.shown_db = self
            .level_db
            .max(self.shown_db - FALL_DB)
            .max(MicrophoneReading::SILENT_DB);
    }

    /// Opens and closes the microphone, and packs what goes out. The newest block is the last one
    /// of `ready`.
    fn decide(&mut self, gate: &Gate, voice_mode: bool, out: &mut Vec<Said>) {
        let mut target = gate.target;
        let test = gate.test != MicrophoneTest::Off;
        let was_on = std::mem::replace(&mut self.switched_on, gate.open && !gate.shut);
        if gate.shut || gate.test == MicrophoneTest::Level || (self.open && self.test != test) {
            // Not a word of a test may go to the others.
            self.end(None, out);
            self.ready.clear();
            return;
        }
        if gate.test == MicrophoneTest::Hear {
            // Only the player hears it.
            target = Target {
                nearby: true,
                ..Target::default()
            };
        }
        // On the test page no key is needed: in the push to talk mode it is always open.
        let key = gate.key || (gate.test == MicrophoneTest::Hear && !voice_mode);
        let tail = blocks(self.settings.tail_ms);
        let loud = gate.open && self.level_db >= SILENCE_DB;
        let voice = loud || (voice_mode && self.level_db >= self.threshold());
        if gate.open && !was_on {
            self.forget_what_was_before();
        } else if was_on && !gate.open {
            // Switched off: as if a key was released.
            self.voice_left = self.voice_left.min(tail);
        }

        // Whoever lets go of the whisper key is still saying the last syllable.
        self.whisper_left = if target.whisper {
            tail
        } else {
            self.whisper_left.saturating_sub(1)
        };
        if self.open && self.target.whisper && self.whisper_left > 0 {
            target.whisper = true;
        }

        self.key_left = if key {
            tail
        } else {
            self.key_left.saturating_sub(1)
        };
        self.voice_left = if loud {
            SILENT_FOR
        } else if voice {
            blocks(self.settings.hold_ms)
        } else {
            self.voice_left.saturating_sub(1)
        };
        let wanted = key || voice || (self.open && (self.key_left > 0 || self.voice_left > 0));
        if !(key || voice) && self.open {
            // The tail and the pauses belong to who heard the words before.
            target = self.target;
        }
        if !wanted || target.is_empty() {
            let last = self.ready.pop_back();
            self.end(last, out);
            self.ready.extend(last);
            return;
        }
        if !self.open {
            self.open = true;
            self.test = test;
            if !voice {
                self.forget_what_was_before();
            }
        }
        self.target = target;
        while let Some(block) = self.ready.pop_front() {
            if let Some(first) = self.half.take() {
                let ago = self.ready.len() as u32 + 2 + u32::from(self.denoiser.is_on());
                self.pack(&first, &block, false, ago, out);
            } else {
                self.half = Some(block);
            }
        }
    }

    /// What was said before the key was pressed is nobody's business.
    fn forget_what_was_before(&mut self) {
        while self.ready.len() > 1 {
            self.ready.pop_front();
        }
    }

    /// Ends the talk, if there is one. `last` is the sound right behind it, to fade out with.
    fn end(&mut self, last: Option<[f32; BLOCK]>, out: &mut Vec<Said>) {
        self.key_left = 0;
        self.voice_left = 0;
        self.whisper_left = 0;
        let half = self.half.take();
        if !std::mem::take(&mut self.open) {
            return;
        }
        if let (Some(first), Some(mut second)) = (half, last) {
            glide(&mut second, 1.0, 0.0);
            self.pack(&first, &second, true, 2, out);
        } else {
            let sequence = self.next();
            out.push(Said {
                test: self.test,
                sequence,
                target: self.target,
                last: true,
                opus: Vec::new(),
                ago: 1,
            });
        }
    }

    fn next(&mut self) -> u16 {
        let sequence = self.sequence;
        self.sequence = self.sequence.wrapping_add(1);
        sequence
    }

    fn pack(
        &mut self,
        first: &[f32; BLOCK],
        second: &[f32; BLOCK],
        last: bool,
        ago: u32,
        out: &mut Vec<Said>,
    ) {
        let mut frame = [0.0; FRAME];
        frame[..BLOCK].copy_from_slice(first);
        frame[BLOCK..].copy_from_slice(second);
        let opus = self.encoder.encode(&frame).to_vec();
        let sequence = self.next();
        if opus.is_empty() && !last {
            // The library failed; for the others the frame is lost.
            return;
        }
        out.push(Said {
            test: self.test,
            sequence,
            target: self.target,
            last,
            opus,
            ago,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{Decoder, RATE};
    use crate::loudness::gain_of_db;
    use crate::testing::{level_db, MadeUpVoice, Noise};

    const NEARBY: Target = Target {
        nearby: true,
        group: None,
        whisper: false,
    };
    const WHISPER: Target = Target {
        nearby: true,
        group: None,
        whisper: true,
    };

    fn mic(activation: Activation) -> Mic {
        let mut mic = Mic::new(65_530).expect("a microphone");
        // The tones of these tests are noise to it.
        mic.set_settings(&MicrophoneSettings {
            activation,
            noise_suppression: false,
            ..MicrophoneSettings::default()
        });
        mic
    }

    fn held(target: Target) -> Gate {
        Gate {
            key: true,
            target,
            ..Gate::default()
        }
    }

    fn released(target: Target) -> Gate {
        Gate {
            target,
            ..Gate::default()
        }
    }

    /// Runs blocks of `sound` with the gate that `gate` gives for each, and returns the packets
    /// of every block.
    fn run(mic: &mut Mic, sound: &[f32], gate: impl Fn(usize) -> Gate) -> Vec<Vec<Said>> {
        let (blocks, _) = sound.as_chunks::<BLOCK>();
        blocks
            .iter()
            .enumerate()
            .map(|(at, block)| {
                let mut out = Vec::new();
                mic.process(block, &gate(at), &mut out);
                out
            })
            .collect()
    }

    fn tone(blocks: usize, db: f32) -> Vec<f32> {
        let peak = gain_of_db(db) * std::f32::consts::SQRT_2;
        (0..blocks * BLOCK)
            .map(|at| (std::f32::consts::TAU * 440.0 * at as f32 / RATE as f32).sin() * peak)
            .collect()
    }

    #[test]
    fn a_key_opens_at_once_and_closes_after_the_tail() {
        let mut mic = mic(Activation::PushToTalk);
        let sound = tone(100, -20.0);
        let sent = run(&mut mic, &sound, |at| {
            if (10..30).contains(&at) {
                held(NEARBY)
            } else {
                released(NEARBY)
            }
        });
        assert!(sent[..11].iter().all(Vec::is_empty));
        // Blocks 10 to 29, and a tail of 200 ms: the last of the 20 packets fades out.
        let all: Vec<&Said> = sent.iter().flatten().collect();
        assert_eq!(all.len(), 20);
        assert!(all[..19].iter().all(|said| !said.last));
        assert!(all[19].last);
        assert!(!sent[11].is_empty() && !sent[49].is_empty());
        assert!(sent[50..].iter().all(Vec::is_empty));
        for (at, said) in all.iter().enumerate() {
            assert_eq!(said.sequence, 65_530u16.wrapping_add(at as u16));
            assert_eq!(said.target, NEARBY);
        }
        // The next talk goes on with the numbers.
        let more = run(&mut mic, &sound[..20 * BLOCK], |_| held(NEARBY)).concat();
        assert_eq!(more[0].sequence, 65_530u16.wrapping_add(20));
    }

    /// Switched on it goes on without a key, over the pauses between sentences, but silence is
    /// not sent; what came before the switch never is; and switched off it ends with a key's tail.
    #[test]
    fn a_microphone_that_is_switched_on_sends_all_but_silence() {
        let mut mic = mic(Activation::PushToTalk);
        let switched = |on: bool| Gate {
            open: on,
            target: NEARBY,
            ..Gate::default()
        };
        // Loud, a second of silence and a half, quiet but there, and loud when it is switched off.
        let mut sound = tone(60, -20.0);
        sound.extend(tone(150, -90.0));
        sound.extend(tone(100, -50.0));
        let sent = run(&mut mic, &sound, |at| switched((20..250).contains(&at)));
        let talks: Vec<usize> = sent
            .iter()
            .enumerate()
            .filter(|(_, said)| !said.is_empty())
            .map(|(at, _)| at)
            .collect();
        assert_eq!(talks.first(), Some(&21), "nothing from before");
        let pause = |from: usize, to: usize| sent[from..to].iter().all(Vec::is_empty);
        assert!(!pause(60, 150), "a second longer than the last word");
        assert!(pause(163, 208), "then silence");
        assert!(!pause(208, 214), "a quiet voice is heard");
        assert!(!pause(255, 269) && pause(271, 310), "the tail, and no more");
        let last: Vec<&Said> = sent.iter().flatten().filter(|said| said.last).collect();
        assert_eq!(last.len(), 2);
        // The key works beside it.
        let more = run(&mut mic, &tone(20, -90.0), |_| Gate {
            key: true,
            ..switched(false)
        });
        assert!(!more.concat().is_empty());
    }

    #[test]
    fn muting_ends_a_talk_at_once() {
        let mut mic = mic(Activation::PushToTalk);
        let sound = tone(40, -20.0);
        let sent = run(&mut mic, &sound, |at| Gate {
            shut: at >= 21,
            ..held(NEARBY)
        });
        let end = &sent[21];
        assert_eq!(end.len(), 1);
        assert!(end[0].last && end[0].opus.is_empty(), "nothing said after");
        assert!(sent[22..].iter().all(Vec::is_empty));
    }

    #[test]
    fn nothing_from_while_it_was_muted_is_ever_sent() {
        let words = tone(20, -20.0);
        // After a moment the chain is still awake, after four seconds it rests.
        for blocks in [1, 10, 400] {
            for activation in [Activation::Voice, Activation::PushToTalk] {
                let gate = |shut: bool| Gate {
                    shut,
                    key: activation == Activation::PushToTalk,
                    ..released(NEARBY)
                };
                let after = |muted: &[f32]| {
                    let mut mic = mic(activation);
                    mic.set_settings(&MicrophoneSettings {
                        activation,
                        // It learns how loud the player is, also while they are muted.
                        auto_volume: false,
                        ..MicrophoneSettings::default()
                    });
                    run(&mut mic, &words, |_| gate(false));
                    let sent = run(&mut mic, muted, |_| gate(true));
                    assert!(sent.iter().flatten().all(|said| said.opus.is_empty()));
                    run(&mut mic, &words, |_| gate(false)).concat()
                };
                // Whether the player whistled or was silent meanwhile: nobody can tell.
                let whistle: Vec<f32> = (0..blocks * BLOCK)
                    .map(|at| (std::f32::consts::TAU * 3000.0 * at as f32 / RATE as f32).sin())
                    .collect();
                let sent = after(&whistle);
                assert_eq!(sent, after(&vec![0.0; blocks * BLOCK]));
                assert!(sent.len() >= 9, "{} packets", sent.len());
            }
        }
    }

    #[test]
    fn a_voice_opens_with_its_first_syllable_and_holds_over_pauses() {
        let mut mic = mic(Activation::Voice);
        let mut sound = tone(50, -70.0);
        sound.extend(tone(20, -30.0));
        sound.extend(tone(30, -70.0));
        sound.extend(tone(20, -30.0));
        sound.extend(tone(80, -70.0));
        let sent = run(&mut mic, &sound, |_| released(NEARBY));
        assert!(sent[..50].iter().all(Vec::is_empty));
        // The lead-in comes at once with the first loud block.
        let first = sent
            .iter()
            .position(|said| !said.is_empty())
            .expect("a talk");
        assert!((50..52).contains(&first), "{first}");
        let ago: Vec<u32> = sent[first].iter().map(|said| said.ago).collect();
        assert_eq!(ago, [9, 7, 5, 3]);
        // The pause of 300 ms is no end; the one after the second word is, after 400 ms.
        let ends: Vec<usize> = (0..sent.len())
            .filter(|at| sent[*at].iter().any(|said| said.last))
            .collect();
        assert_eq!(ends.len(), 1);
        assert!((159..163).contains(&ends[0]), "{ends:?}");
        assert!(sent[ends[0] + 1..].iter().all(Vec::is_empty));
    }

    #[test]
    fn a_fan_does_not_open_the_microphone_but_a_voice_does() {
        let mut fan = Noise::new(6);
        let mut low = 0.0f32;
        let mut fan = |samples: usize| -> Vec<f32> {
            (0..samples)
                .map(|_| {
                    low += (fan.sample() - low) * 0.05;
                    low * 0.12
                })
                .collect()
        };
        let quiet = fan(3 * RATE);
        let mut talk = fan(5 * RATE);
        for (sample, voice) in talk.iter_mut().zip(MadeUpVoice::new(1).speak(5.0)) {
            *sample += voice;
        }
        for noise_suppression in [false, true] {
            let mut mic = mic(Activation::Voice);
            mic.set_settings(&MicrophoneSettings {
                activation: Activation::Voice,
                noise_suppression,
                ..MicrophoneSettings::default()
            });
            let threshold = MicrophoneSettings::default().threshold_db;
            assert!(level_db(&quiet) > threshold + 3.0, "{}", level_db(&quiet));
            let sent = run(&mut mic, &quiet, |_| released(NEARBY));
            // The network needs a moment to know the noise.
            let later = sent[100..].iter().flatten().count();
            if noise_suppression {
                assert_eq!(later, 0);
            } else {
                assert!(later > 90, "{later}");
            }
            let sent = run(&mut mic, &talk, |_| released(NEARBY));
            let words = sent.iter().flatten().count();
            assert!(words > 120, "{words} of 250 packets");
        }
    }

    #[test]
    fn who_whispers_is_not_loud_with_the_last_syllable() {
        for activation in [Activation::PushToTalk, Activation::Voice] {
            let mut mic = mic(activation);
            let sound = tone(80, -20.0);
            let sent = run(&mut mic, &sound, |at| {
                if (10..30).contains(&at) {
                    held(WHISPER)
                } else {
                    released(NEARBY)
                }
            });
            for (at, said) in sent.iter().enumerate() {
                for said in said {
                    if (11..49).contains(&at) {
                        assert_eq!(said.target, WHISPER, "block {at}");
                    } else if at > 51 {
                        // The voice alone keeps it open: loud again after the tail.
                        assert_eq!(said.target, NEARBY, "block {at}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_target_follows_while_the_key_is_held_but_not_in_the_tail() {
        let group = Target {
            group: Some(7),
            ..Target::default()
        };
        let mut mic = mic(Activation::PushToTalk);
        let sound = tone(80, -20.0);
        let sent = run(&mut mic, &sound, |at| match at {
            0..20 => held(NEARBY),
            20..40 => held(group),
            _ => released(NEARBY),
        });
        for (at, said) in sent.iter().enumerate() {
            for said in said {
                assert_eq!(said.target, if at < 20 { NEARBY } else { group }, "{at}");
            }
        }
        // To nobody, nothing is sent.
        let nobody = run(&mut mic, &sound, |_| held(Target::default()));
        assert!(nobody.iter().all(Vec::is_empty));
    }

    #[test]
    fn the_tests_send_nothing_to_anybody_or_all_to_the_player() {
        let sound = tone(40, -20.0);
        let mut mic = mic(Activation::PushToTalk);
        let test = |test| Gate {
            test,
            ..Gate::default()
        };
        let sent = run(&mut mic, &sound, |_| test(MicrophoneTest::Level));
        assert!(sent.iter().all(Vec::is_empty));
        assert!((mic.shown_db() + 20.0).abs() < 1.0, "{}", mic.shown_db());
        let sent = run(&mut mic, &sound, |_| test(MicrophoneTest::Hear)).concat();
        assert_eq!(sent.len(), 20);
        assert!(sent.iter().all(|said| said.test));
        // The end of the test ends the talk, also with a key held: no word of it goes out.
        let sent = run(&mut mic, &sound[..BLOCK], |_| held(NEARBY)).concat();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].test && sent[0].last && sent[0].opus.is_empty());
        let sent = run(&mut mic, &sound, |_| held(NEARBY)).concat();
        assert_eq!(sent.len(), 20);
        assert!(sent.iter().all(|said| !said.test));
    }

    #[test]
    fn what_is_said_arrives_at_the_common_level_whatever_the_microphone() {
        for db in [-38.0, -20.0, -8.0] {
            let speech = MadeUpVoice::new(5).speak(12.0);
            let gain = gain_of_db(db + 20.0);
            let sound: Vec<f32> = speech.iter().map(|sample| sample * gain).collect();
            let mut mic = mic(Activation::PushToTalk);
            let mut decoder = Decoder::new().expect("a decoder");
            let mut heard = Vec::new();
            for said in run(&mut mic, &sound, |_| held(NEARBY)).concat() {
                let mut frame = [0.0; FRAME];
                decoder.decode(&said.opus, &mut frame);
                heard.extend(frame);
            }
            let late = &heard[6 * RATE..];
            let spoken: Vec<f32> = late
                .chunks(BLOCK)
                .filter(|block| level_db(block) > -40.0)
                .flatten()
                .copied()
                .collect();
            let level = level_db(&spoken);
            assert!((-24.0..-16.0).contains(&level), "{db}: {level}");
        }
    }

    #[test]
    fn nonsense_from_a_driver_does_no_harm() {
        let mut noise = Noise::new(8);
        let mut mic = mic(Activation::Voice);
        mic.set_settings(&MicrophoneSettings {
            activation: Activation::Voice,
            threshold_db: -90.0,
            hold_ms: u32::MAX,
            tail_ms: u32::MAX,
            volume: f32::INFINITY,
            ..MicrophoneSettings::default()
        });
        let mut out = Vec::new();
        for round in 0..200 {
            let block = std::array::from_fn(|at| match (round + at) % 97 {
                0 => f32::NAN,
                1 => f32::INFINITY,
                2 => -1e30,
                _ => noise.sample() * 3.0,
            });
            mic.process(&block, &held(NEARBY), &mut out);
            assert!(mic.shown_db().is_finite());
        }
        assert!(out.iter().all(|said| said.opus.len() <= 1000));
        // And it recovers.
        let sent = run(&mut mic, &tone(20, -20.0), |_| held(NEARBY));
        assert_eq!(sent.concat().len(), 10);
        let mut no_number = mic;
        no_number.set_settings(&MicrophoneSettings {
            activation: Activation::Voice,
            threshold_db: f32::NAN,
            volume: f32::NAN,
            ..MicrophoneSettings::default()
        });
        out.clear();
        no_number.close(&mut out);
        let sent = run(&mut no_number, &tone(20, 0.0), |_| released(NEARBY));
        assert!(sent.iter().all(Vec::is_empty));
    }
}
