//! The voice thread: it reads the network and the microphone, and keeps the output filled.
//!
//! The devices wake it whenever they brought or took sound. It never waits for the game's thread
//! nor the other way round: what the game wants and what the voice chat reports lie in two small
//! boxes that hold the newest state only, and both sides only ever try to open them. Audio that
//! travels on the game connection goes through two short queues that drop what does not fit.
//!
//! The thread ends by itself when there is no session and no microphone test.

use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::acoustics::{Listener, Scene};
use crate::chat::{MicrophoneReading, MicrophoneTest, Talk, Transport};
use crate::codec::RATE;
use crate::devices::{Backend, DeviceState, Input, Keeper, Output};
use crate::kept::{KeepVoices, Keeping, KeptFrame};
use crate::mic::{Gate, Mic, Said};
use crate::mixer::{Heard, Mixer, Speaker, BLOCK, MYSELF};
use crate::resample::Resampler;
use crate::settings::{Activation, MicrophoneSettings, SoundSettings};
use crate::stream::About;
use crate::udp::{Finder, Udp};
use crate::wire::{ClientPayload, Kind, Rules, ServerFrame, ServerPayload, Target, Welcome};

/// How unevenly frames come in the first moments, in seconds: over UDP, and over the game
/// connection, which carries them in lumps once a tick.
const UDP_LATE: f64 = 0.02;
const GAME_LATE: f64 = 0.06;
/// How long a muted microphone stays open: longer than a cough.
const MUTED_FOR: Duration = Duration::from_secs(10);
/// The thread ends when nothing was to be done for so long.
const IDLE_FOR: Duration = Duration::from_secs(1);
/// The longest wait for a device's call.
const DEVICE_WAIT: Duration = Duration::from_millis(10);
/// The wait while no device is open.
const WAIT: Duration = Duration::from_millis(5);
/// What the output holds beyond one of the device's calls, in seconds: at the start, and at
/// most. It grows by a step whenever the device had to go without.
const SPARE: f32 = 0.008;
const MOST_SPARE: f32 = 0.06;
const SPARE_STEP: f32 = 0.006;
/// The length of a [`BLOCK`].
const STEP: Duration = Duration::from_millis(10);
/// After so long without a gap the spare shrinks by a step again.
const CALM_FOR: Duration = Duration::from_secs(60);
/// How long the size of a call is remembered: some devices begin with a larger one.
const CALLS_FOR: Duration = Duration::from_secs(2);

/// A session as the voice thread needs it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Start {
    /// Every session has another number.
    pub(crate) number: u64,
    pub(crate) welcome: Welcome,
    /// Where the game is connected to; `None`: not directly, so there is no UDP.
    pub(crate) game: Option<IpAddr>,
}

/// A player whom the server listed.
#[derive(Debug, Clone)]
pub(crate) struct Somebody {
    /// The volume the player gave them, 0 when they are muted.
    pub(crate) gain: f32,
    pub(crate) account: Uuid,
    pub(crate) name: Arc<str>,
}

/// What changes rarely.
#[derive(Debug, Clone, Default)]
pub(crate) struct Config {
    pub(crate) session: Option<Arc<Start>>,
    pub(crate) rules: Rules,
    pub(crate) microphone: MicrophoneSettings,
    pub(crate) sound: SoundSettings,
    pub(crate) muted: bool,
    pub(crate) deafened: bool,
    pub(crate) test: MicrophoneTest,
    /// The groups the player may talk in.
    pub(crate) talk_groups: BTreeSet<u16>,
    /// Every player the server listed.
    pub(crate) people: HashMap<u16, Somebody>,
    /// The groups' names, and the gains of those whose volume the player changed.
    pub(crate) group_names: HashMap<u16, Arc<str>>,
    pub(crate) groups: HashMap<u16, f32>,
    /// Somebody who records the voices.
    pub(crate) keeping: Option<Keeping>,
    /// The thread is to panic, to see what comes of it.
    #[cfg(test)]
    pub(crate) breaks: bool,
}

/// What the game wants, the newest state only.
#[derive(Debug, Clone, Default)]
pub(crate) struct Wanted {
    pub(crate) config: Arc<Config>,
    pub(crate) talk: Talk,
    pub(crate) listener: Listener,
    /// A scene the voice thread has not taken yet.
    pub(crate) scene: Option<Arc<Scene>>,
    /// How often the player respawned in this session.
    pub(crate) respawns: u32,
}

/// What the voice thread reports, the newest state only.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Report {
    /// The session it is about, 0 for none.
    pub(crate) session: u64,
    pub(crate) transport: Transport,
    /// A PONG came over UDP lately.
    pub(crate) udp: bool,
    pub(crate) round_trip: Option<Duration>,
    /// The respawn after which the server showed over UDP that it is still the same.
    pub(crate) proven: u32,
    pub(crate) talking: Vec<Speaker>,
    pub(crate) needs_scene: bool,
    pub(crate) microphone: MicrophoneReading,
    pub(crate) output: DeviceState,
}

/// What both threads can reach.
#[derive(Debug, Default)]
pub(crate) struct Shared {
    wanted: Mutex<Wanted>,
    wanted_changed: AtomicBool,
    report: Mutex<Report>,
    report_changed: AtomicBool,
    /// The game wants the thread to end.
    over: AtomicBool,
    /// The thread broke.
    pub(crate) failed: AtomicBool,
}

impl Shared {
    /// The game's side: puts the newest state in the box. False when the voice thread has it in
    /// its hands just now.
    pub(crate) fn put_wanted(&self, wanted: &Wanted) -> bool {
        let mut place = match self.wanted.try_lock() {
            Ok(place) => place,
            Err(TryLockError::Poisoned(place)) => place.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        // A scene that was not taken yet is still worth taking.
        let scene = wanted.scene.clone().or_else(|| place.scene.take());
        place.clone_from(wanted);
        place.scene = scene;
        drop(place);
        self.wanted_changed.store(true, Ordering::Release);
        true
    }

    /// The game's side: the report, when there is a new one.
    pub(crate) fn take_report(&self, report: &mut Report) -> bool {
        if !self.report_changed.swap(false, Ordering::Acquire) {
            return false;
        }
        let place = match self.report.try_lock() {
            Ok(place) => place,
            Err(TryLockError::Poisoned(place)) => place.into_inner(),
            Err(TryLockError::WouldBlock) => {
                self.report_changed.store(true, Ordering::Release);
                return false;
            }
        };
        report.clone_from(&place);
        true
    }

    /// The game's side: the thread is to end now.
    pub(crate) fn end(&self) {
        self.over.store(true, Ordering::Release);
    }

    fn take_wanted(&self) -> Option<Wanted> {
        if !self.wanted_changed.swap(false, Ordering::Acquire) {
            return None;
        }
        let mut place = match self.wanted.try_lock() {
            Ok(place) => place,
            Err(TryLockError::Poisoned(place)) => place.into_inner(),
            Err(TryLockError::WouldBlock) => {
                self.wanted_changed.store(true, Ordering::Release);
                return None;
            }
        };
        let scene = place.scene.take();
        Some(Wanted {
            scene,
            ..place.clone()
        })
    }

    fn put_report(&self, report: &Report) -> bool {
        let mut place = match self.report.try_lock() {
            Ok(place) => place,
            Err(TryLockError::Poisoned(place)) => place.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        place.clone_from(report);
        drop(place);
        self.report_changed.store(true, Ordering::Release);
        true
    }
}

/// An open microphone.
struct Hearing {
    device: Input,
    resampler: Resampler,
    /// Sound at 48 kHz that is no whole block yet.
    sound: Vec<f32>,
}

/// An open output.
struct Playing {
    device: Output,
    resamplers: [Resampler; 2],
    /// Samples of one channel the ring can hold.
    room: usize,
    /// The largest call of the device in this and the last stretch of [`CALLS_FOR`], in samples
    /// of one channel.
    largest: [usize; 2],
    stretch: Instant,
    /// Seconds beyond one of the device's calls, and since when nothing was missing.
    spare: f32,
    calm_since: Instant,
    missed: u32,
    /// Both sides at the device's rate.
    sides: [Vec<f32>; 2],
}

struct Session {
    start: Arc<Start>,
    udp: Option<Udp>,
}

/// The voice thread's state.
pub(crate) struct Worker {
    shared: Arc<Shared>,
    from_game: Receiver<Vec<u8>>,
    to_game: SyncSender<Vec<u8>>,
    started: Instant,
    wanted: Wanted,
    session: Option<Session>,
    finder: Finder,
    microphone: Keeper<Input>,
    speakers: Keeper<Output>,
    hearing: Option<Hearing>,
    playing: Option<Playing>,
    mic: Mic,
    said: Vec<Said>,
    mixer: Mixer,
    /// The mix goes on without a device, so that the game still sees who talks: until when it is
    /// done.
    mixed_until: Instant,
    /// Since when nobody may hear the player.
    shut_since: Option<Instant>,
    /// Since when there is nothing to do.
    idle_since: Option<Instant>,
    /// The respawn the server was asked about, and the one it answered.
    asked: u32,
    proven: u32,
    reported: Report,
    /// What the packets are made for: kbit/s, bytes, over UDP.
    limits: (u16, u16, bool),
}

/// Runs the voice thread until it is not needed any more.
pub(crate) fn run(
    shared: Arc<Shared>,
    backend: &Arc<dyn Backend>,
    from_game: Receiver<Vec<u8>>,
    to_game: SyncSender<Vec<u8>>,
) {
    let Some(mut worker) = Worker::new(shared, backend, from_game, to_game, Instant::now()) else {
        panic!("the Opus library refuses its own settings");
    };
    while worker.turn(Instant::now()) {
        if worker.hearing.is_some() || worker.playing.is_some() {
            std::thread::park_timeout(DEVICE_WAIT);
        } else {
            std::thread::sleep(WAIT);
        }
    }
}

impl Worker {
    pub(crate) fn new(
        shared: Arc<Shared>,
        backend: &Arc<dyn Backend>,
        from_game: Receiver<Vec<u8>>,
        to_game: SyncSender<Vec<u8>>,
        now: Instant,
    ) -> Option<Worker> {
        let voice = std::thread::current();
        let microphone = {
            let (open, look) = (Arc::clone(backend), Arc::clone(backend));
            let voice = voice.clone();
            Keeper::new(
                "mc-voice-mic",
                move |name| open.open_input(name, voice.clone()),
                move |name| look.names().inputs.iter().any(|there| there == name),
            )
        };
        let speakers = {
            let (open, look) = (Arc::clone(backend), Arc::clone(backend));
            Keeper::new(
                "mc-voice-out",
                move |name| open.open_output(name, voice.clone()),
                move |name| look.names().outputs.iter().any(|there| there == name),
            )
        };
        Some(Worker {
            shared,
            from_game,
            to_game,
            started: now,
            wanted: Wanted::default(),
            session: None,
            finder: Finder::default(),
            microphone,
            speakers,
            hearing: None,
            playing: None,
            mic: Mic::new(0)?,
            said: Vec::new(),
            mixer: Mixer::new(),
            mixed_until: now,
            shut_since: None,
            idle_since: None,
            asked: 0,
            proven: 0,
            reported: Report::default(),
            limits: (0, 0, false),
        })
    }

    /// One turn. False when the thread is to end.
    pub(crate) fn turn(&mut self, now: Instant) -> bool {
        if self.shared.over.load(Ordering::Acquire) {
            return false;
        }
        if let Some(wanted) = self.shared.take_wanted() {
            self.want(wanted, now);
            #[cfg(test)]
            assert!(!self.wanted.config.breaks, "asked for by a test");
        }
        let kept =
            self.wanted.config.keeping.as_ref().is_some_and(|keeping| {
                keeping.whose == KeepVoices::Everybody && keeping.is_wanted()
            });
        self.mixer.keep(kept);
        self.receive(now);
        self.listen(now);
        self.play(now);
        self.hand_over();
        self.report();

        let busy = self.session.is_some() || self.wanted.config.test != MicrophoneTest::Off;
        if busy {
            self.idle_since = None;
            return true;
        }
        let since = *self.idle_since.get_or_insert(now);
        now.saturating_duration_since(since) < IDLE_FOR
    }

    fn seconds(&self, now: Instant) -> f64 {
        now.saturating_duration_since(self.started).as_secs_f64()
    }

    // ---- What the game wants --------------------------------------------------------------------

    fn want(&mut self, wanted: Wanted, now: Instant) {
        let changed = !Arc::ptr_eq(&wanted.config, &self.wanted.config);
        let scene = wanted.scene.clone();
        self.wanted = wanted;
        if changed {
            self.configure(now);
        }
        if let Some(scene) = scene {
            let seconds = self.seconds(now);
            self.mixer.set_scene(&scene, seconds);
        }
        self.mixer.set_listener(self.wanted.listener);
    }

    fn configure(&mut self, now: Instant) {
        let config = Arc::clone(&self.wanted.config);
        let running = self.session.as_ref().map(|session| session.start.number);
        let joined = running != config.session.as_ref().map(|start| start.number);
        if joined {
            self.mixer.clear();
            // What it looks up now goes on: there is no second thread before the first one is done.
            self.finder.forget();
            // The respawns before it have nothing to do with this session.
            self.asked = self.wanted.respawns;
            self.session = config.session.as_ref().map(|start| {
                let address = self.finder.find(start.number, &start.welcome, start.game);
                Session {
                    start: Arc::clone(start),
                    udp: address.map(|address| Udp::new(address, &start.welcome, now)),
                }
            });
        }
        self.mic.set_settings(&config.microphone);
        self.mixer.set_settings(config.sound.clone());
        self.mixer.set_falloff(config.rules.falloff);
        self.mixer.set_people(
            config
                .people
                .iter()
                .map(|(id, somebody)| (*id, somebody.gain)),
        );
        self.mixer
            .set_groups(config.groups.iter().map(|(id, gain)| (*id, *gain)));
        if config.deafened {
            self.mixer.forget_voices();
        }
        self.shut_since = if !self.is_shut() {
            None
        } else if joined {
            // Muted since before: the microphone does not even open.
            now.checked_sub(MUTED_FOR).or(Some(now))
        } else {
            self.shut_since.or(Some(now))
        };
    }

    /// Whether nobody may hear the player, whatever keys they hold.
    fn is_shut(&self) -> bool {
        let config = &self.wanted.config;
        config.session.is_none()
            || config.muted
            || config.deafened
            || !config.rules.may_speak()
            || !(config.rules.nearby() || self.may_talk_in_a_group())
    }

    fn may_talk_in_a_group(&self) -> bool {
        let config = &self.wanted.config;
        config.rules.groups() && !config.talk_groups.is_empty()
    }

    // ---- The network ----------------------------------------------------------------------------

    fn transport(&self) -> Transport {
        match &self.session {
            Some(session) if session.udp.as_ref().is_some_and(Udp::works) => Transport::Udp,
            Some(session) if session.start.welcome.game_connection_allowed() => {
                Transport::GameConnection
            }
            _ => Transport::None,
        }
    }

    fn receive(&mut self, now: Instant) {
        let seconds = self.seconds(now);
        let deafened = self.wanted.config.deafened;
        if let Some((number, address)) = self.finder.answer() {
            if let Some(session) = self
                .session
                .as_mut()
                .filter(|session| session.start.number == number)
            {
                session.udp = Some(Udp::new(address, &session.start.welcome, now));
            }
        }
        let Some(session) = self.session.as_mut() else {
            // What is left of the last session.
            while self.from_game.try_recv().is_ok() {}
            return;
        };
        let own_id = session.start.welcome.own_id;
        let mixer = &mut self.mixer;
        let mut hear = |frame: &ServerFrame<'_>, typical: f64| {
            if deafened || frame.speaker == own_id {
                return;
            }
            let heard = Heard {
                sequence: frame.sequence,
                about: About {
                    kind: frame.kind,
                    group: frame.group,
                    whisper: frame.whisper,
                    range: frame.range,
                    position: frame.position,
                },
                last: frame.last,
                opus: frame.opus,
            };
            mixer.push(u32::from(frame.speaker), &heard, seconds, typical);
        };
        if let Some(udp) = session.udp.as_mut() {
            if self.wanted.respawns != self.asked {
                self.asked = self.wanted.respawns;
                udp.ask(now);
            }
            udp.receive(now, |frame| hear(frame, UDP_LATE));
            udp.tick(now);
            if udp.proven() {
                self.proven = self.asked;
            }
        }
        for payload in self.from_game.try_iter() {
            if let Ok(ServerPayload::Frame(frame)) = ServerPayload::decode(&payload) {
                hear(&frame, GAME_LATE);
            }
        }
    }

    /// Sends the packets that the microphone made.
    fn send(&mut self, now: Instant) {
        let transport = self.transport();
        let seconds = self.seconds(now);
        for said in std::mem::take(&mut self.said) {
            if said.test {
                // Only the player hears it, the way it would arrive.
                let heard = Heard {
                    sequence: said.sequence,
                    about: About {
                        kind: Kind::Group,
                        group: 0,
                        whisper: false,
                        range: 0,
                        position: None,
                    },
                    last: said.last,
                    opus: &said.opus,
                };
                self.mixer.push(MYSELF, &heard, seconds, UDP_LATE);
                continue;
            }
            if transport == Transport::None {
                continue;
            }
            let mut payload = Vec::with_capacity(6 + said.opus.len());
            ClientPayload::Frame {
                sequence: said.sequence,
                target: said.target,
                last: said.last,
                opus: &said.opus,
            }
            .encode(&mut payload);
            match transport {
                Transport::Udp => {
                    if let Some(udp) = self
                        .session
                        .as_mut()
                        .and_then(|session| session.udp.as_mut())
                    {
                        udp.send(&payload);
                    }
                }
                // A full queue means that the game stands still: old words are no use later.
                Transport::GameConnection => drop(self.to_game.try_send(payload)),
                Transport::None => {}
            }
            self.keep_own(said, now);
        }
    }

    // ---- For recorders --------------------------------------------------------------------------

    /// Gives a frame of the player's own voice, which was just sent, to whoever records.
    fn keep_own(&self, said: Said, now: Instant) {
        let config = &self.wanted.config;
        let Some(keeping) = config
            .keeping
            .as_ref()
            .filter(|keeping| keeping.is_wanted())
        else {
            return;
        };
        let target = said.target;
        let group = target.group.unwrap_or(0);
        keeping.hand_over(KeptFrame {
            at: now.checked_sub(STEP * said.ago).unwrap_or(now),
            own: true,
            speaker: self
                .session
                .as_ref()
                .map_or(0, |session| session.start.welcome.own_id),
            account: None,
            name: Arc::default(),
            sequence: said.sequence,
            kind: if target.nearby {
                Kind::Nearby
            } else {
                Kind::Group
            },
            whisper: target.whisper,
            last: said.last,
            group,
            group_name: config.group_names.get(&group).cloned().unwrap_or_default(),
            range: match target {
                Target { nearby: false, .. } => 0,
                Target { whisper: true, .. } => config.rules.whisper_range,
                Target { .. } => config.rules.range,
            },
            position: None,
            opus: said.opus,
        });
    }

    /// Gives the frames that were played to whoever records.
    fn hand_over(&mut self) {
        let config = &self.wanted.config;
        for (key, taken) in self.mixer.taken() {
            let Some(keeping) = &config.keeping else {
                continue;
            };
            let speaker = u16::try_from(key).unwrap_or(0);
            let somebody = config.people.get(&speaker);
            let about = taken.about;
            keeping.hand_over(KeptFrame {
                at: self.started + Duration::from_secs_f64(taken.at.max(0.0)),
                own: false,
                speaker,
                account: somebody.map(|somebody| somebody.account),
                name: somebody
                    .map(|somebody| Arc::clone(&somebody.name))
                    .unwrap_or_default(),
                sequence: taken.sequence,
                kind: about.kind,
                whisper: about.whisper,
                last: taken.last,
                group: about.group,
                group_name: config
                    .group_names
                    .get(&about.group)
                    .cloned()
                    .unwrap_or_default(),
                range: about.range,
                position: about.position,
                opus: taken.opus,
            });
        }
    }

    // ---- The microphone -------------------------------------------------------------------------

    fn gate(&self) -> Gate {
        let config = &self.wanted.config;
        let talk = self.wanted.talk;
        let rules = &config.rules;
        let whisper = talk.whisper;
        Gate {
            shut: config.test == MicrophoneTest::Off
                && (self.is_shut() || self.transport() == Transport::None),
            key: talk.pressed || talk.whisper,
            open: talk.open,
            target: Target {
                // Who may not whisper is not loud instead.
                nearby: talk.nearby && rules.nearby() && (!whisper || rules.whisper()),
                group: talk
                    .group
                    .filter(|group| rules.groups() && config.talk_groups.contains(group)),
                whisper,
            },
            test: config.test,
        }
    }

    fn listen(&mut self, now: Instant) {
        let config = Arc::clone(&self.wanted.config);
        let test = config.test != MicrophoneTest::Off;
        let muted_long = self
            .shut_since
            .is_some_and(|since| now.saturating_duration_since(since) >= MUTED_FOR);
        let forbidden = config.session.is_none()
            || config.microphone.activation == Activation::Muted
            || !config.rules.may_speak()
            || !(config.rules.nearby() || self.may_talk_in_a_group());
        let wanted = test || !(forbidden || muted_long);
        self.microphone
            .want(wanted.then_some(config.microphone.device.as_str()));
        if let Some(device) = self.microphone.take() {
            self.hearing = Some(Hearing {
                resampler: Resampler::new(device.rate, RATE as u32),
                sound: Vec::with_capacity(4 * BLOCK),
                device,
            });
        }
        let gone = |hearing: &Hearing| {
            hearing.device.samples.is_abandoned() && hearing.device.samples.is_empty()
        };
        if !wanted || self.hearing.as_ref().is_some_and(gone) {
            self.hearing = None;
        }

        let limits = (
            config.rules.kbps,
            config.rules.frame_bytes,
            self.transport() == Transport::Udp,
        );
        // Without a server the test sounds as it usually would.
        let limits = if config.session.is_some() {
            limits
        } else {
            (40, 400, true)
        };
        if limits != self.limits {
            self.limits = limits;
            self.mic.set_limits(limits.0, limits.1, limits.2);
        }

        let gate = self.gate();
        if let Some(hearing) = &mut self.hearing {
            let ring = &mut hearing.device.samples;
            if let Ok(chunk) = ring.read_chunk(ring.slots()) {
                let (first, second) = chunk.as_slices();
                hearing.resampler.process(first, &mut hearing.sound);
                hearing.resampler.process(second, &mut hearing.sound);
                chunk.commit_all();
            }
            let (blocks, rest) = hearing.sound.as_chunks::<BLOCK>();
            for (at, block) in blocks.iter().enumerate() {
                let before = self.said.len();
                self.mic.process(block, &gate, &mut self.said);
                // The blocks after this one are older than now as well.
                let later = (blocks.len() - 1 - at) as u32;
                for said in &mut self.said[before..] {
                    said.ago += later;
                }
            }
            let done = hearing.sound.len() - rest.len();
            hearing.sound.drain(..done);
        } else {
            self.mic.close(&mut self.said);
        }
        self.send(now);
    }

    // ---- The output -----------------------------------------------------------------------------

    fn play(&mut self, now: Instant) {
        let config = Arc::clone(&self.wanted.config);
        let test = config.test == MicrophoneTest::Hear;
        let wanted = test || (config.session.is_some() && !config.deafened);
        self.speakers
            .want(wanted.then_some(config.sound.device.as_str()));
        if let Some(device) = self.speakers.take() {
            self.playing = Some(Playing::new(device, now));
        }
        if !wanted
            || self
                .playing
                .as_ref()
                .is_some_and(|playing| playing.device.samples.is_abandoned())
        {
            self.playing = None;
        }
        if !wanted {
            self.mixer.forget_voices();
            self.mixed_until = now;
            return;
        }
        let mut block = [[0.0; 2]; BLOCK];
        if let Some(playing) = &mut self.playing {
            let missing = playing.missing_blocks(now);
            for left in (0..missing).rev() {
                // The last block is mixed for now, the ones before it for a little earlier.
                let at = now.checked_sub(STEP * left).unwrap_or(now);
                let seconds = at.saturating_duration_since(self.started).as_secs_f64();
                self.mixer.mix(&mut block, seconds, None);
                playing.push(&block);
            }
            self.mixed_until = now;
            return;
        }
        if now.saturating_duration_since(self.mixed_until) > Duration::from_millis(200) {
            self.mixed_until = now;
        }
        while self.mixed_until + STEP <= now {
            self.mixed_until += STEP;
            let seconds = self.seconds(self.mixed_until);
            self.mixer.mix(&mut block, seconds, None);
        }
    }

    // ---- What the game sees ---------------------------------------------------------------------

    fn report(&mut self) {
        let config = &self.wanted.config;
        let session = self.session.as_ref();
        let udp = session.and_then(|session| session.udp.as_ref());
        let talking = self.mic.talking();
        let report = Report {
            session: session.map_or(0, |session| session.start.number),
            transport: self.transport(),
            udp: udp.is_some_and(Udp::works),
            round_trip: udp.and_then(Udp::round_trip),
            proven: self.proven,
            talking: self.mixer.speakers(),
            needs_scene: self.mixer.needs_scene(),
            microphone: MicrophoneReading {
                device: self.microphone.state(),
                level_db: self.mic.shown_db(),
                sending: talking.is_some() && config.test == MicrophoneTest::Off,
                target: talking.unwrap_or_default(),
            },
            output: self.speakers.state(),
        };
        if report != self.reported && self.shared.put_report(&report) {
            self.reported = report;
        }
    }
}

impl Playing {
    fn new(device: Output, now: Instant) -> Playing {
        let resampler = || Resampler::new(RATE as u32, device.rate);
        Playing {
            resamplers: [resampler(), resampler()],
            room: device.samples.buffer().capacity() / 2,
            largest: [0; 2],
            stretch: now,
            spare: SPARE,
            calm_since: now,
            missed: 0,
            sides: [Vec::new(), Vec::new()],
            device,
        }
    }

    /// How many blocks the ring needs now, so that the device never has to go without.
    fn missing_blocks(&mut self, now: Instant) -> u32 {
        let rate = self.device.rate as f32;
        let missed = self.device.signs.missed();
        if missed != self.missed {
            self.missed = missed;
            self.calm_since = now;
            self.spare = (self.spare + SPARE_STEP).min(MOST_SPARE);
        } else if now.saturating_duration_since(self.calm_since) >= CALM_FOR {
            self.calm_since = now;
            self.spare = (self.spare - SPARE_STEP).max(SPARE);
        }
        if now.saturating_duration_since(self.stretch) >= CALLS_FOR {
            self.stretch = now;
            self.largest = [0, self.largest[0]];
        }
        self.largest[0] = self.largest[0].max(self.device.signs.take_largest());
        let call = self.largest[0].max(self.largest[1]);
        let held = self.room - self.device.samples.slots() / 2;
        let block = rate / (RATE / BLOCK) as f32;
        // Whole blocks: with less than this much there is not enough for the next call.
        let enough = call as f32 + self.spare * rate;
        let enough = enough.min(self.room as f32 - 2.0 * block);
        ((enough - held as f32) / block).ceil().max(0.0) as u32
    }

    fn push(&mut self, block: &[[f32; 2]; BLOCK]) {
        for (side, resampler) in self.resamplers.iter_mut().enumerate() {
            let sound = block.map(|sample| sample[side]);
            self.sides[side].clear();
            resampler.process(&sound, &mut self.sides[side]);
        }
        for (left, right) in self.sides[0].iter().zip(&self.sides[1]) {
            if self.device.samples.slots() < 2 {
                break;
            }
            let _ = self.device.samples.push_entire_slice(&[*left, *right]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::booth::Booth;

    /// However often the server starts a session with a host's name, one lookup runs at a time.
    #[test]
    fn new_sessions_wait_for_the_lookup_that_runs() {
        let backend: Arc<dyn Backend> = Booth::new(0);
        let (_to_voice, from_game) = std::sync::mpsc::sync_channel(1);
        let (to_game, _from_voice) = std::sync::mpsc::sync_channel(1);
        let now = Instant::now();
        let mut worker = Worker::new(Arc::default(), &backend, from_game, to_game, now)
            .expect("the settings are fine");
        let session = |number| Start {
            number,
            welcome: Welcome {
                protocol: 1,
                session: 1,
                key_up: [1; 16],
                key_down: [2; 16],
                udp_port: 9,
                udp_host: "localhost".to_owned(),
                transport: 1,
                own_id: 1,
                rules: Rules::default(),
            },
            game: Some(std::net::Ipv4Addr::LOCALHOST.into()),
        };
        for number in 1..=20 {
            // The server ends every other one first.
            for start in [Some(session(number)), None]
                .into_iter()
                .take(1 + number as usize % 2)
            {
                let config = Config {
                    session: start.map(Arc::new),
                    ..Config::default()
                };
                let wanted = Wanted {
                    config: Arc::new(config),
                    ..Wanted::default()
                };
                worker.want(wanted, now);
                // Nobody has taken its answer yet.
                assert_eq!(worker.finder.looks_for(), Some(1), "session {number}");
            }
        }
        let start = Instant::now();
        while worker
            .session
            .as_ref()
            .is_none_or(|session| session.udp.is_none())
        {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "the newest is answered"
            );
            worker.receive(Instant::now());
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
