//! The replay viewer's sound channels.
//!
//! A replay keeps four sound channels apart: the game's own sounds (sound events, replayed
//! through the game's audio engine by the playback), the microphone and desktop audio (both
//! recorded as 24 kHz streams, `mc_replay::mic` / `mc_replay::desktop`), and the voice chat, with
//! every voice on its own ([`super::replay_voices`]). While a replay is watched:
//!
//! * the microphone, desktop audio and the voices play through an output of their own
//!   ([`mc_replay::voice_out::VoiceOutput`]) on the device the game plays on. They are one
//!   programme of 10 ms blocks on the replay's clock ([`Sound`]), which a tape plays in step with
//!   the picture ([`super::replay_voices::tape`]): it follows play, pause and seeks without a
//!   click and without old sound after a jump; at another speed it runs faster or slower like a
//!   tape (outside 0.25x-4x it is silent);
//! * every channel has a volume, the Replay mod's **Game sound volume**, **Microphone volume**,
//!   **Desktop audio volume** and **Voice chat volume** (shared with exports), and a mute in the
//!   viewer's Sound menu (for this viewing), on top of the game's master volume. The game
//!   channel's volume can lower its sounds, not raise them past the game's own sound settings;
//! * in the voice chat every person has a volume, a mute and "only this one" as well, for this
//!   viewing ([`super::replay_voices::people`]);
//! * nothing opens while no replay with a recorded stream or a voice is watched or while an export
//!   runs (an export mixes the channels into the file instead), and `MC_NO_AUDIO` keeps it closed;
//! * a bug in any of it costs this replay its recorded sound, never the game
//!   ([`Client::replay_sound_guarded`]).
//!
//! Cost outside a replay: one `Option` test a frame.

use std::time::Instant;

use mc_audio::SoundCategory;
use mc_core::panic_scope::contain;
use mc_mods::mods::aero_voice;
use mc_mods::mods::replay::ids;
use mc_mods::ModSettings;
use mc_replay::voice_out::VoiceOutput;
use mc_replay::{RecordStore, ReplayTime};
use mc_ui::screens::replay::{ReplayPerson, ReplayVoiceChat};
use mc_voice::{Person, SoundSettings};
use uuid::Uuid;

use super::super::Client;
use super::aero_voice::hud::Heard;
use super::replay_voices::hud::{fill, Talkers};
use super::replay_voices::people::People;
use super::replay_voices::play::{RunUp, VoicePlayer, BLOCK, RATE};
use super::replay_voices::scene::{Ears, Scenes};
use super::replay_voices::tape::{Block, Moment, Pace, Programme, Tape, Way};
use super::replay_voices::ReplayVoices;

/// The speeds at which the recorded sound is heard.
const SPEEDS: std::ops::RangeInclusive<f64> = 0.25..=4.0;

/// The channels, in the viewer's and the export's order.
pub(crate) const GAME: usize = 0;
pub(crate) const MIC: usize = 1;
pub(crate) const DESKTOP: usize = 2;
pub(crate) const VOICES: usize = 3;
pub(crate) const CHANNELS: usize = 4;

/// The volume option of each channel.
const VOLUMES: [&str; CHANNELS] = [
    ids::GAME_VOLUME,
    ids::MIC_VOLUME,
    ids::DESKTOP_VOLUME,
    ids::VOICE_VOLUME,
];

/// The field on [`Client`] (`nw_re_voice`).
#[derive(Debug, Default)]
pub(crate) struct VoiceState {
    /// The viewer's mutes (this viewing).
    muted: [bool; CHANNELS],
    /// The Replay mod's options, read when the settings change: the channel volumes (0..=2),
    /// whose ears hear the voices, and whether the replay shows who talks.
    volumes: [f32; CHANNELS],
    ears: Ears,
    shows_talking: bool,
    seen: Option<u64>,

    /// The replay in which a bug showed ([`ReplayVoices::id`]; 0: none): it is silent.
    broke: u64,
    /// The replay whose voices the following is about; 0: none.
    watching: u64,
    /// What the Sound menu sets for each person.
    people: People,
    talkers: Talkers,
    scenes: Scenes,

    out: Option<VoiceOutput>,
    tape: Tape,
    pace: Pace,
    player: Player,
    /// When the last frame was, while the tape runs.
    last_frame: Option<Instant>,
    /// The samples for the device, used again.
    stereo: Vec<f32>,
    /// Tests: an output with no device, used instead of the real one.
    #[cfg(test)]
    test_out: Option<VoiceOutput>,
}

/// What makes the programme's blocks, apart from the replay itself.
#[derive(Debug, Default)]
struct Player {
    /// The voices' player, once they are heard.
    voices: Option<VoicePlayer>,
    /// Whether the microphone's channel was heard when the people's volumes were set.
    microphone: bool,
    /// How the voices are to sound.
    sound: SoundSettings,
    /// The gains of the last block, and the ones to go to.
    was: [f32; CHANNELS],
    gains: [f32; CHANNELS],
    /// The next block.
    block: i64,
    pcm: Vec<i16>,
}

/// The replay's own sound, 10 ms at a time: the microphone, desktop audio and the voices.
struct Sound<'a> {
    voices: &'a ReplayVoices,
    records: &'a RecordStore,
    player: &'a mut Player,
}

impl Programme for Sound<'_> {
    fn begin(&mut self, block: i64) {
        self.player.block = block;
        // It begins as loud as it is to be: only later changes glide.
        self.player.was = self.player.gains;
    }

    fn render(&mut self, out: &mut Block) {
        let Player {
            voices,
            was,
            gains,
            block,
            pcm,
            ..
        } = &mut *self.player;
        *out = [[0.0; 2]; BLOCK];
        let glide = |channel: usize| (was[channel], gains[channel]);
        let recorded = [
            (MIC, &self.voices.microphone),
            (DESKTOP, &self.voices.desktop),
        ];
        for (channel, stream) in recorded {
            stream.add(self.records, *block, glide(channel), out, pcm);
        }
        let (from, to) = glide(VOICES);
        if let (Some(player), true) = (voices, from > 0.0 || to > 0.0) {
            if player.next_block() != *block {
                player.begin(self.voices, self.records, *block, RunUp::VIEWER, false);
            }
            let rendered = player.render(self.voices, self.records, false);
            let step = (to - from) / BLOCK as f32;
            for (n, (out, voices)) in std::iter::zip(out, &rendered.mix).enumerate() {
                let gain = from + step * n as f32;
                out[0] += voices[0] * gain;
                out[1] += voices[1] * gain;
            }
        }
        *was = *gains;
        *block += 1;
    }
}

/// The replay as a frame shows it.
struct Picture<'a> {
    voices: &'a ReplayVoices,
    records: &'a RecordStore,
    time: ReplayTime,
    /// It moves on, at `speed`.
    plays: bool,
    speed: f64,
    /// When the frame is made.
    now: Instant,
}

/// Which channels a replay has a sound of its own for (the game's is not one of them).
fn channels_of(voices: &ReplayVoices) -> [bool; CHANNELS] {
    let mut has = [false; CHANNELS];
    has[MIC] = !voices.microphone.is_empty();
    has[DESKTOP] = !voices.desktop.is_empty();
    has[VOICES] = !voices.is_empty();
    has
}

impl VoiceState {
    /// The output (an output with no device in tests), on `device` or else on the system's.
    fn open_output(&mut self, device: Option<&str>) -> VoiceOutput {
        #[cfg(test)]
        if let Some(out) = self.test_out.take() {
            return out;
        }
        VoiceOutput::start(device)
    }

    /// How loud every channel is now, `master` for all of them: one that the replay does not have
    /// is silent like one that is muted.
    fn set_gains(&mut self, voices: &ReplayVoices, master: f32) {
        let has = channels_of(voices);
        self.player.gains = std::array::from_fn(|channel| {
            if has[channel] && !self.muted[channel] {
                self.volumes[channel] * master
            } else {
                0.0
            }
        });
    }

    /// Whether the player hears the microphone's channel, in a replay that has one.
    fn microphone_heard(&self, voices: &ReplayVoices) -> bool {
        !voices.microphone.is_empty() && !self.muted[MIC] && self.volumes[MIC] > 0.0
    }

    /// Another replay is watched: nothing of the one before counts any more.
    fn open(&mut self, voices: &ReplayVoices, known: impl Fn(Uuid) -> Person) {
        self.watching = voices.id();
        self.people = People::new(voices, known);
        self.talkers.clear();
        self.scenes.clear();
        self.tape.clear();
        self.player = Player::default();
        if let Some(out) = &self.out {
            out.clear();
        }
    }

    /// Close the output, and forget what was played.
    fn reset(&mut self) {
        if self.out.take().is_some() {
            tracing::debug!("replay voice output closed");
        }
        self.tape.clear();
        self.player.voices = None;
        self.last_frame = None;
    }

    /// Give the voices' player what the Sound menu and the voice chat's settings say.
    fn set_up_voices(&mut self, voices: &ReplayVoices, sound: &SoundSettings) {
        let microphone = self.microphone_heard(voices);
        let player = &mut self.player;
        let new = player.voices.is_none();
        let chain = player
            .voices
            .get_or_insert_with(|| VoicePlayer::new(voices, sound));
        if player.sound != *sound {
            player.sound.clone_from(sound);
            chain.set_sound(sound);
        }
        // Both are looked at every time: a change counts once.
        let changed = self.people.take_changed() | (player.microphone != microphone);
        if new || changed {
            player.microphone = microphone;
            for speaker in 0..voices.speakers().len() as u16 {
                chain.set_person(speaker, self.people.person(speaker, microphone));
            }
        }
        chain.set_scene(self.scenes.scene());
    }

    /// Keep the device filled with what belongs to `picture`. `device` is where the game plays.
    fn play(&mut self, picture: &Picture<'_>, device: Option<&str>) {
        let gains = &self.player.gains;
        let heard = [MIC, DESKTOP, VOICES].iter().any(|c| gains[*c] > 0.0);
        if !(picture.plays && heard && SPEEDS.contains(&picture.speed)) {
            if let Some(out) = &self.out {
                out.hold(true);
            }
            self.last_frame = None;
            return;
        }
        if self.out.is_none() {
            tracing::info!(time_us = picture.time, "replay voice output opening");
            self.out = Some(self.open_output(device));
        }
        let Some(out) = &self.out else { return };
        let rate = f64::from(out.rate());
        if rate <= 0.0 {
            // It opens: that takes some frames.
            return;
        }
        let last = self.last_frame.replace(picture.now);
        let after = last.map(|last| picture.now.saturating_duration_since(last).as_secs_f64());
        self.pace.frame(after.unwrap_or(0.0));
        let mut now = Moment {
            time: picture.time as f64,
            speed: picture.speed,
            queued: out.queued_frames() as f64 / rate,
            latency: out.latency(),
        };
        let mut way = Pace::look(&self.tape, &now);
        // It stood still, and the replay is elsewhere by now: what waits is of no use.
        if last.is_none() && way == Way::Place {
            way = Way::Jump;
        }
        if way == Way::Jump {
            out.clear();
            now.queued = 0.0;
        }
        let mut sound = Sound {
            voices: picture.voices,
            records: picture.records,
            player: &mut self.player,
        };
        let speed = match way {
            Way::On(speed) => speed,
            Way::Place | Way::Jump => {
                self.tape.place(now.due(), &mut sound);
                now.speed
            }
        };
        let more = ((self.pace.waiting() - now.queued).max(0.0) * rate) as usize;
        let ratio = speed * f64::from(RATE) / rate;
        self.stereo.clear();
        self.tape.play(more, ratio, &mut sound, &mut self.stereo);
        out.push(&self.stereo);
        out.hold(false);
    }

    /// The Replay mod's options, when the settings changed.
    fn sync(&mut self, settings: &ModSettings) {
        let generation = settings.generation();
        if self.seen == Some(generation) {
            return;
        }
        self.seen = Some(generation);
        self.volumes = VOLUMES.map(|id| (settings.f32("replay", id) / 100.0).clamp(0.0, 2.0));
        self.ears = match settings.choice("replay", ids::VOICE_EARS) {
            0 => Ears::Camera,
            _ => Ears::Recorder,
        };
        self.shows_talking = settings.bool("replay", ids::VOICE_TALKING);
    }
}

impl Client {
    /// Do a part of the work for a replay's own sound. A bug in it ends that for this replay, and
    /// nothing else: whatever it left half done is not used again.
    pub(super) fn replay_sound_guarded(&mut self, work: impl FnOnce(&mut Client)) {
        let watched = self.replay_voices().map_or(0, |(voices, _)| voices.id());
        if watched == 0 || watched == self.nw_re_voice.broke {
            return;
        }
        if contain(|| work(self)).is_err() {
            tracing::error!("the recorded sound of a replay broke: it goes on without");
            self.nw_re_voice = VoiceState {
                broke: watched,
                ..VoiceState::default()
            };
            self.voice.replay = None;
            self.mods.hud.show_also(None);
        }
    }

    /// Once a frame while a replay is watched, when its camera stands: who talks, where they are,
    /// and what the HUD shows of it.
    pub(crate) fn replay_voices_frame(&mut self) {
        self.replay_sound_guarded(Client::follow_who_talks);
    }

    fn follow_who_talks(&mut self) {
        let mut state = std::mem::take(&mut self.nw_re_voice);
        let mut shown = self.voice.replay.take().unwrap_or_default();
        let shows = self.look_at_voices(&mut state, &mut shown);
        self.voice.replay = shows.then_some(shown);
        let list = (aero_voice::ID, aero_voice::TALKING_ELEMENT);
        self.mods.hud.show_also(shows.then_some(list));
        self.nw_re_voice = state;
    }

    /// If this is another replay than before: who speaks in it, with the volumes of the player's
    /// own voice chat.
    fn meet_speakers(&self, state: &mut VoiceState) {
        let Some((voices, _)) = self.replay_voices() else {
            return;
        };
        if state.watching == voices.id() {
            return;
        }
        state.open(voices, |account| {
            let (percent, muted) = self.voice.kept.person(account);
            Person {
                volume: f32::from(percent) / 100.0,
                muted,
            }
        });
        self.replay_voice_names(voices, &mut state.people);
    }

    /// What the Sound menu says about everybody who speaks in the replay, for an export.
    pub(crate) fn replay_people(&mut self) -> People {
        let mut state = std::mem::take(&mut self.nw_re_voice);
        self.meet_speakers(&mut state);
        let people = state.people.clone();
        self.nw_re_voice = state;
        people
    }

    /// Whether the HUD and the names show who is in `shown`.
    fn look_at_voices(&self, state: &mut VoiceState, shown: &mut Vec<Heard>) -> bool {
        let Some((voices, records)) = self.replay_voices() else {
            return false;
        };
        state.sync(&self.mods.settings);
        self.meet_speakers(state);
        if voices.is_empty() {
            return false;
        }
        mc_core::profile_scope!("client.replay_voices");
        let time = self.replay_time();
        let exported = self.exported_picture();
        if exported.as_ref().is_some_and(|picture| picture.first) {
            // What was watched before has no part in the video: it is the same every time.
            state.talkers.clear();
            state.scenes.clear();
        }
        if state.talkers.follow(voices, records, time) {
            self.replay_voice_names(voices, &mut state.people);
        }
        let looked = self.replay_voice_scene(&mut state.scenes, state.ears);
        if let (Some(picture), true) = (exported, looked) {
            picture.scenes.note(picture.time, state.scenes.scene());
        }
        if state.shows_talking {
            fill(shown, &state.talkers, voices, &state.people, time);
        }
        state.shows_talking
    }

    /// Once a frame (`Client::frame`): play the recorded sound of the replay
    /// being watched. One `Option` test while none is.
    pub(crate) fn nw_re_voice_frame(&mut self) {
        if !self.replay_is_active() {
            if self.nw_re_voice.watching != 0 {
                self.nw_re_voice.reset();
                self.nw_re_voice.muted = [false; CHANNELS];
                self.nw_re_voice.watching = 0;
                self.voice.replay = None;
                self.mods.hud.show_also(None);
            }
            return;
        }
        self.replay_sound_guarded(|client| {
            let mut state = std::mem::take(&mut client.nw_re_voice);
            client.play_replay_sound(&mut state, Instant::now());
            client.nw_re_voice = state;
        });
    }

    fn play_replay_sound(&self, state: &mut VoiceState, now: Instant) {
        // What goes to a file in place of the device is heard by nobody.
        let into_file = mc_replay::voice_out::test_file().is_some();
        #[cfg(test)]
        let into_file = into_file || state.test_out.is_some() || state.out.is_some();
        let silent = self.audio.is_silent() && !into_file;
        let Some((voices, records)) = self.replay_voices() else {
            return;
        };
        if !channels_of(voices).contains(&true) || silent || self.export_running() {
            state.reset();
            return;
        }
        mc_core::profile_scope!("client.replay_sound");
        state.sync(&self.mods.settings);
        let master = self.audio.categories.get(SoundCategory::Master);
        state.set_gains(voices, master.clamp(0.0, 1.0));
        if !voices.is_empty() {
            state.set_up_voices(voices, self.voice.sound_settings());
        }
        let picture = Picture {
            voices,
            records,
            time: self.replay_time(),
            plays: self.replay_is_playing() && self.replay_seek_progress().is_none(),
            speed: f64::from(self.replay_speed()),
            now,
        };
        state.play(&picture, self.audio.output_device());
    }

    /// The gain for a replayed game sound in the viewer: the game sound
    /// volume (lowering only), 0 while muted. Read per replayed sound (the playback).
    pub(crate) fn nw_re_game_gain(&mut self) -> f32 {
        self.nw_re_voice.sync(&self.mods.settings);
        if self.nw_re_voice.muted[GAME] {
            0.0
        } else {
            self.nw_re_voice.volumes[GAME].min(1.0)
        }
    }

    /// The viewer's Sound menu changed a channel: its mute (this viewing) and its volume (the
    /// Replay mod's option, saved).
    pub(crate) fn nw_re_set_channel(&mut self, channel: usize, muted: bool, volume: f32) {
        let Some(slot) = self.nw_re_voice.muted.get_mut(channel) else {
            return;
        };
        *slot = muted;
        let id = VOLUMES[channel];
        let percent = (volume * 100.0).clamp(0.0, 200.0).round();
        if (self.mods.settings.f32("replay", id) - percent).abs() > 0.1 {
            self.mods.settings.set_f32("replay", id, percent);
        }
    }

    /// The channels for the viewer's Sound menu when a replay opens: `(muted, volume 0..=2)` per
    /// channel. Mutes are for one viewing, so they start off here.
    pub(crate) fn nw_re_channels(&mut self) -> [(bool, f32); CHANNELS] {
        let mut state = std::mem::take(&mut self.nw_re_voice);
        state.muted = [false; CHANNELS];
        state.sync(&self.mods.settings);
        self.meet_speakers(&mut state);
        self.nw_re_voice = state;
        self.nw_re_voice.volumes.map(|volume| (false, volume))
    }

    /// The watched replay's voice chat for the Sound menu: everybody who speaks, how they are heard
    /// and who is talking.
    pub(crate) fn replay_voice_chat(&self) -> ReplayVoiceChat {
        let state = &self.nw_re_voice;
        let Some((voices, _)) = self.replay_voices() else {
            return ReplayVoiceChat::default();
        };
        let microphone = state.microphone_heard(voices);
        let people = &state.people;
        let person = |speaker: &u16| {
            let person = people.person(*speaker, microphone);
            ReplayPerson {
                id: *speaker,
                name: people.name(*speaker).to_owned(),
                muted: person.muted,
                volume: person.volume,
                only: people.only() == Some(*speaker),
                in_microphone: people.is_doubled(*speaker, microphone),
                talking: state.talkers.level(*speaker),
            }
        };
        ReplayVoiceChat {
            people: people.order().iter().map(person).collect(),
            from_player: state.ears == Ears::Recorder,
            shows_talking: state.shows_talking,
        }
    }

    /// The Sound menu set a person's mute and volume, for this viewing.
    pub(crate) fn replay_set_person(&mut self, speaker: u16, muted: bool, volume: f32) {
        let microphone = self
            .replay_voices()
            .is_some_and(|(voices, _)| self.nw_re_voice.microphone_heard(voices));
        let people = &mut self.nw_re_voice.people;
        people.set(speaker, muted, volume, microphone);
    }

    /// The Sound menu's "only this one"; `None`: everybody again.
    pub(crate) fn replay_set_only(&mut self, speaker: Option<u16>) {
        self.nw_re_voice.people.set_only(speaker);
    }

    /// The Sound menu chose whose ears hear voices nearby (the Replay mod's option).
    pub(crate) fn replay_set_ears(&mut self, from_player: bool) {
        let choice = usize::from(from_player);
        self.mods
            .settings
            .set_choice("replay", ids::VOICE_EARS, choice);
        self.nw_re_voice.sync(&self.mods.settings);
    }

    /// The Sound menu switched who is talking on or off (the Replay mod's option).
    pub(crate) fn replay_set_shows_talking(&mut self, shows: bool) {
        self.mods
            .settings
            .set_bool("replay", ids::VOICE_TALKING, shows);
        self.nw_re_voice.sync(&self.mods.settings);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use mc_replay::voice::{Roster, Speaker, VoiceFrame};
    use mc_replay::{Record, StreamId};

    use super::super::replay_voices::recorded::tests::tone;
    use super::super::replay_voices::tests::{
        frame, packed, person, record, roster_records, tone_packets, KIM, ROBIN,
    };
    use super::*;

    /// The device's rate in the tests.
    const DEVICE: u32 = 48_000;

    /// A replay and a viewer with a device that only the test plays.
    struct Watching {
        records: RecordStore,
        voices: ReplayVoices,
        state: VoiceState,
        now: Instant,
        /// What the device played, left side.
        heard: Vec<f32>,
        time: f64,
        speed: f64,
        plays: bool,
    }

    impl Watching {
        fn new(mut records: Vec<Record>) -> Watching {
            records.sort_by_key(|record| record.time);
            let records = RecordStore::from_records(records);
            let voices = ReplayVoices::index(&records);
            let mut state = VoiceState {
                volumes: [1.0; CHANNELS],
                test_out: Some(VoiceOutput::fake(DEVICE)),
                ..VoiceState::default()
            };
            state.open(&voices, |_| Person::default());
            Watching {
                records,
                voices,
                state,
                now: Instant::now(),
                heard: Vec::new(),
                time: 0.0,
                speed: 1.0,
                plays: true,
            }
        }

        /// One frame, `ms` after the last one: the device played on, the replay moved on.
        fn frame(&mut self, ms: f64) {
            let samples = (ms * f64::from(DEVICE) / 1000.0).round() as usize;
            let played = match &self.state.out {
                Some(out) => out.play(samples),
                None => vec![0.0; samples * 2],
            };
            self.heard.extend(played.iter().step_by(2));
            self.now += Duration::from_secs_f64(ms / 1000.0);
            if self.plays {
                self.time += ms * 1000.0 * self.speed;
            }
            let sound = SoundSettings {
                echo: 0.0,
                even_out: false,
                ..SoundSettings::default()
            };
            let state = &mut self.state;
            state.set_gains(&self.voices, 1.0);
            if !self.voices.is_empty() {
                state.set_up_voices(&self.voices, &sound);
            }
            let picture = Picture {
                voices: &self.voices,
                records: &self.records,
                time: self.time as u64,
                plays: self.plays,
                speed: self.speed,
                now: self.now,
            };
            state.play(&picture, None);
        }

        /// `seconds` of frames, 60 a second.
        fn watch(&mut self, seconds: f64) {
            for _ in 0..(seconds * 60.0).round() as usize {
                self.frame(1000.0 / 60.0);
            }
        }

        /// The last `seconds` that were heard.
        fn last(&self, seconds: f64) -> &[f32] {
            let samples = (seconds * f64::from(DEVICE)) as usize;
            &self.heard[self.heard.len() - samples..]
        }
    }

    /// How strong a tone of `hz` is in `sound`, 1 for a full one.
    fn strength(sound: &[f32], hz: f64) -> f64 {
        let (mut a, mut b) = (0.0, 0.0);
        for (n, sample) in sound.iter().enumerate() {
            let turn = n as f64 * hz * std::f64::consts::TAU / f64::from(DEVICE);
            a += f64::from(*sample) * turn.cos();
            b += f64::from(*sample) * turn.sin();
        }
        (a * a + b * b).sqrt() * 2.0 / sound.len() as f64
    }

    fn is_silent(sound: &[f32]) -> bool {
        sound.iter().all(|sample| sample.abs() < 1e-4)
    }

    /// `speaker` says `packets` in a group, from `from` seconds on.
    fn says(speaker: Speaker, packets: &[Vec<u8>], from: f64) -> Vec<Record> {
        let start = (from * 1e6) as u64;
        (0u16..)
            .zip(packets)
            .map(|(n, packet)| {
                let said = VoiceFrame {
                    reason: mc_replay::voice::Reason::Group,
                    range: 0,
                    packet,
                    ..frame(speaker, n)
                };
                record(start + u64::from(n) * 20_000, &said)
            })
            .collect()
    }

    fn roster() -> Vec<Record> {
        let mut there = Roster::default();
        there.people.insert(Speaker::Own, person("Alex", 10));
        there.people.insert(ROBIN, person("Robin", 11));
        there.people.insert(KIM, person("Kim", 12));
        roster_records(0, &there)
    }

    /// The largest bend of a curve: a click is a bend that a tone has not.
    fn bend(sound: &[f32]) -> f32 {
        let bends = sound.windows(3).map(|w| (w[0] - 2.0 * w[1] + w[2]).abs());
        bends.fold(0.0, f32::max)
    }

    /// The microphone, desktop audio and the voices are heard together, each with its volume and
    /// its mute, and nothing is played before the first frame or while everything is off.
    #[test]
    fn every_channel_has_its_volume_and_its_mute() {
        let mut records = roster();
        records.extend(tone(StreamId::Mic, 500.0, 0.25, 6.0));
        records.extend(tone(StreamId::Desktop, 900.0, 0.25, 6.0));
        records.extend(says(ROBIN, &tone_packets(300.0, 0.25, 6.0), 0.0));
        let mut replay = Watching::new(records);
        replay.time = 1e6;
        replay.watch(1.0);
        let tones =
            |replay: &Watching| [500.0, 900.0, 300.0].map(|hz| strength(replay.last(0.5), hz));
        let [mic, desktop, voice] = tones(&replay);
        for level in [mic, desktop, voice] {
            assert!((0.2..0.3).contains(&level), "{mic} {desktop} {voice}");
        }
        replay.state.volumes[MIC] = 0.5;
        replay.state.muted[DESKTOP] = true;
        replay.watch(1.0);
        let [half, none, same] = tones(&replay);
        assert!((half - mic * 0.5).abs() < 0.02, "{half} of {mic}");
        assert!(none < 0.01, "{none}");
        assert!((same - voice).abs() < 0.02, "{same} of {voice}");
        replay.state.muted = [true; CHANNELS];
        replay.watch(1.0);
        assert!(is_silent(replay.last(0.5)));
        // Back on: from where the picture is now.
        replay.state.muted = [false, true, true, false];
        replay.watch(1.0);
        assert!(strength(replay.last(0.5), 300.0) > 0.2);
        assert!(strength(replay.last(0.5), 500.0) < 0.01);
    }

    /// Everybody has a volume and a mute of their own, and the own voice is heard once.
    #[test]
    fn every_person_has_a_volume_and_the_own_voice_is_heard_once() {
        let mut records = roster();
        records.extend(tone(StreamId::Mic, 500.0, 0.25, 9.0));
        for (speaker, hz) in [(Speaker::Own, 700.0), (ROBIN, 300.0), (KIM, 400.0)] {
            records.extend(says(speaker, &tone_packets(hz, 0.25, 9.0), 0.0));
        }
        let mut replay = Watching::new(records);
        replay.watch(1.0);
        let order = replay.state.people.order().to_vec();
        let [own, robin, kim] = ["Alex", "Robin", "Kim"].map(|name| {
            let mut order = order.iter().copied();
            let found = order.find(|n| replay.state.people.name(*n) == name);
            found.expect("speaks")
        });
        let voice = |replay: &Watching, hz| strength(replay.last(0.4), hz);
        // The microphone has Alex already.
        assert!(voice(&replay, 700.0) < 0.01 && voice(&replay, 500.0) > 0.2);
        let robin_was = voice(&replay, 300.0);
        assert!(robin_was > 0.2 && voice(&replay, 400.0) > 0.2);

        replay.state.people.set(robin, false, 0.5, true);
        replay.state.people.set(kim, true, 1.0, true);
        replay.watch(1.0);
        let quarter = voice(&replay, 300.0) / robin_was;
        assert!((quarter - 0.25).abs() < 0.03, "half the volume: {quarter}");
        assert!(voice(&replay, 400.0) < 0.01);
        // Without the microphone's channel, the voice chat has Alex.
        replay.state.muted[MIC] = true;
        replay.watch(1.0);
        assert!(voice(&replay, 700.0) > 0.2 && voice(&replay, 500.0) < 0.01);
        // Only Kim, who was muted.
        replay.state.people.set_only(Some(kim));
        replay.watch(1.0);
        assert!(voice(&replay, 400.0) > 0.2);
        assert!(voice(&replay, 300.0) < 0.01 && voice(&replay, 700.0) < 0.01);
        replay.state.people.set_only(None);
        // The player wants both of Alex.
        replay.state.muted[MIC] = false;
        replay.state.people.set(own, false, 1.0, true);
        replay.watch(1.0);
        assert!(voice(&replay, 700.0) > 0.2 && voice(&replay, 500.0) > 0.2);
    }

    /// What is heard belongs to the picture of that moment, at every speed: a voice whose pitch
    /// rises all the time says by its pitch which moment it is.
    #[test]
    fn a_voice_is_in_step_with_the_picture() {
        let pitch = |second: f64| 300.0 + 400.0 * second;
        let mut turns = 0.0;
        let rises: Vec<f32> = (0..6 * RATE)
            .map(|n| {
                let rate = f64::from(RATE);
                turns += pitch(f64::from(n) / rate) / rate;
                ((turns * std::f64::consts::TAU).sin() * 0.25) as f32
            })
            .collect();
        let mut records = roster();
        records.extend(says(ROBIN, &packed(&rises), 0.0));
        for speed in [0.5, 1.0, 2.0] {
            let mut replay = Watching::new(records.clone());
            replay.speed = speed;
            replay.time = 2e6;
            replay.watch(1.5);
            // What the device played last ended at this moment of the replay.
            let sound = replay.last(0.04);
            let expected = pitch(replay.time / 1e6 - 0.02 * speed);
            let of = |off: &f64| strength(sound, (expected + 400.0 * off) * speed);
            let offs = (-200..=200).map(|n| f64::from(n) / 1000.0);
            let off = offs.max_by(|a, b| of(a).total_cmp(&of(b))).expect("some");
            println!("at {speed}: {:.0} ms too early", off * 1000.0);
            assert!(of(&off) > 0.1, "it is heard");
            assert!(off.abs() < 0.04, "{off} s off at {speed}");
        }
    }

    /// The replay stops, jumps, changes its speed and ends: nothing clicks, nothing old is heard,
    /// and it is silent whenever the picture does not run.
    #[test]
    fn pause_seek_and_speed_make_no_noise() {
        let mut records = roster();
        records.extend(says(ROBIN, &tone_packets(300.0, 0.25, 4.0), 0.0));
        records.extend(says(ROBIN, &tone_packets(600.0, 0.25, 4.0), 10.0));
        let mut replay = Watching::new(records);
        replay.time = 1e6;
        replay.watch(0.5);
        assert!(strength(replay.last(0.2), 300.0) > 0.2);
        let own = bend(replay.last(0.2));
        let from = replay.heard.len();

        replay.plays = false;
        replay.watch(0.5);
        assert!(is_silent(replay.last(0.4)), "paused");
        replay.plays = true;
        replay.watch(0.5);
        assert!(strength(replay.last(0.3), 300.0) > 0.2, "goes on");
        // Tick by tick while it stands still: silent, and right again afterwards.
        replay.plays = false;
        for _ in 0..10 {
            replay.time += 50_000.0;
            replay.watch(0.05);
        }
        assert!(is_silent(replay.last(0.4)));
        replay.plays = true;
        // A jump while it plays: 600 Hz at once, and no 300 Hz after some milliseconds.
        replay.time = 11e6;
        replay.frame(16.0);
        replay.frame(16.0);
        replay.watch(0.3);
        let after = replay.last(0.28);
        assert!(strength(after, 600.0) > 0.2 && strength(after, 300.0) < 0.02);
        // Back, and at another speed.
        replay.time = 1e6;
        replay.speed = 2.0;
        replay.watch(0.4);
        assert!(
            strength(replay.last(0.2), 600.0) > 0.2,
            "300 Hz twice as fast"
        );
        replay.speed = 8.0;
        replay.watch(0.2);
        assert!(is_silent(replay.last(0.1)), "too fast to hear");
        replay.speed = 1.0;
        // Over the end of everything.
        replay.time = 13.8e6;
        replay.watch(1.0);
        assert!(is_silent(replay.last(0.5)), "nobody speaks any more");
        let bends = bend(&replay.heard[from..]);
        assert!(bends < own * 4.0 + 0.01, "{bends} against {own}");
        assert!(replay.heard.iter().all(|sample| sample.abs() < 0.6));
    }

    /// The game stands still for a moment: the sound does too, and is where the picture is then.
    #[test]
    fn a_long_frame_is_made_up_for() {
        let mut records = roster();
        records.extend(says(ROBIN, &tone_packets(300.0, 0.25, 10.0), 0.0));
        let mut replay = Watching::new(records);
        replay.watch(1.0);
        for ms in [250.0, 900.0, 60.0, 100.0] {
            replay.frame(ms);
            replay.watch(0.4);
            assert!(strength(replay.last(0.2), 300.0) > 0.2, "after {ms} ms");
            let out = replay.state.out.as_ref().expect("open");
            let now = Moment {
                time: replay.time,
                speed: 1.0,
                queued: out.queued_frames() as f64 / f64::from(DEVICE),
                latency: 0.0,
            };
            assert!(matches!(Pace::look(&replay.state.tape, &now), Way::On(_)));
        }
    }

    /// Nobody hears it: nothing is unpacked, and the device is not even opened.
    #[test]
    fn what_nobody_hears_costs_nothing() {
        let mut records = roster();
        records.extend(says(ROBIN, &tone_packets(300.0, 0.25, 2.0), 0.0));
        let mut replay = Watching::new(records);
        replay.state.muted[VOICES] = true;
        replay.watch(0.5);
        assert!(replay.state.out.is_none());
        assert_eq!(replay.state.tape.time(), None);
    }
}
