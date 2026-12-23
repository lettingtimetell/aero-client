//! [`VoiceChat`]: the voice chat as the game sees it.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mc_core::panic_scope::contain;
use uuid::Uuid;

use crate::acoustics::{Listener, Scene};
use crate::devices::{backend, Backend, DeviceNames, DeviceState, Devices};
use crate::kept::{KeepVoices, Keeping, KeptVoices};
use crate::mixer::Speaker;
use crate::session::{Event, Invitation, Message, Order, RequestError, RequestId, Session, Status};
use crate::settings::{volume_gain, Activation, Person, Settings};
use crate::wire::{
    ClientMessage, Group, GroupChange, GroupOptions, Kind, Player, Rules, State, Target, CHANNEL,
    MAX_PAYLOADS, REGISTER, UNREGISTER,
};
use crate::worker::{self, Config, Report, Shared, Somebody, Start, Wanted};

/// How voices travel to and from the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Transport {
    /// Not at all (now): not connected, or UDP does not get through and the server does not
    /// allow the game connection.
    #[default]
    None,
    /// Over UDP, encrypted.
    Udp,
    /// Over the game connection: it works everywhere, 50 to 100 ms later.
    GameConnection,
}

/// What the player's keys say, and to whom they speak.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Talk {
    /// The push to talk key is held.
    pub pressed: bool,
    /// The player switched the microphone on, and it stays on until they switch it off. Silence
    /// is not sent, so that the others see who really speaks.
    pub open: bool,
    /// The whisper key is held; it opens the microphone like the push to talk key, and what is
    /// said nearby carries only as far as a whisper.
    pub whisper: bool,
    /// Speak to the players nearby.
    pub nearby: bool,
    /// Speak to this group.
    pub group: Option<u16>,
}

/// Somebody who is heard right now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Talking {
    /// The speaker's voice id ([`VoiceChat::player`]), 0 for sound a plugin plays.
    pub id: u16,
    /// Why the player hears them.
    pub kind: Kind,
    /// The group, 0 unless `kind` is [`Kind::Group`].
    pub group: u16,
    /// The speaker whispers.
    pub whisper: bool,
    /// How loud they speak now, 0 to 1, for a meter (before distance, walls and volumes; 0 for a
    /// moment of silence, and for somebody the player muted).
    pub level: f32,
    /// How far the voice carries in blocks; 0 when it is heard the same everywhere (groups,
    /// announcements without a place), and then the scene does not need the speaker.
    pub range: u8,
    /// Where the voice comes from, in the server's words: only when the player probably does not
    /// see the speaker's entity. An entity that is there is the better answer.
    pub position: Option<[f32; 3]>,
}

impl Talking {
    pub(crate) fn from_speaker(speaker: &Speaker) -> Option<Talking> {
        let about = speaker.about;
        let placed = about.has_a_place();
        Some(Talking {
            id: u16::try_from(speaker.key).ok()?,
            kind: about.kind,
            group: if about.kind == Kind::Group {
                about.group
            } else {
                0
            },
            whisper: about.whisper,
            level: speaker.level,
            range: if placed { about.range.max(1) } else { 0 },
            position: about.position.filter(|_| placed),
        })
    }
}

/// The player's own microphone right now.
#[derive(Debug, Clone, PartialEq)]
pub struct MicrophoneReading {
    /// How the device is doing. Closed whenever the microphone is not needed.
    pub device: DeviceState,
    /// How loud it is, in dBFS, as [`crate::MicrophoneSettings::threshold_db`] counts: after the
    /// volume and the noise suppression, before the levelling. [`crate::meter`] makes a bar of
    /// it. [`MicrophoneReading::SILENT_DB`] while the microphone is closed.
    pub level_db: f32,
    /// The player is heard now, by whom `target` says.
    pub sending: bool,
    /// To whom the player speaks while `sending`; the server's rules and the memberships are
    /// already applied.
    pub target: Target,
}

impl MicrophoneReading {
    /// The level of a closed microphone and of perfect silence.
    pub const SILENT_DB: f32 = -100.0;
}

impl Default for MicrophoneReading {
    fn default() -> Self {
        MicrophoneReading {
            device: DeviceState::Closed,
            level_db: MicrophoneReading::SILENT_DB,
            sending: false,
            target: Target::default(),
        }
    }
}

/// What the microphone test does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MicrophoneTest {
    /// Nothing: no test.
    #[default]
    Off,
    /// The microphone is open for its level; nothing is played or sent.
    Level,
    /// The player hears their own voice as others would get it; nothing is sent.
    Hear,
}

/// The most bytes of one message with audio: the game's own limit is 32,767.
const MOST_AUDIO: usize = 30_000;
/// Payloads that wait between the two threads: the game ticks every 50 ms.
const FROM_GAME: usize = 512;
const TO_GAME: usize = 128;
/// How long [`VoiceChat::shutdown`] waits for the devices to close.
const SHUTDOWN_WAIT: Duration = Duration::from_millis(300);

/// The voice thread, seen from the game's.
struct Running {
    shared: Arc<Shared>,
    thread: JoinHandle<()>,
    to_voice: SyncSender<Vec<u8>>,
    from_voice: Receiver<Vec<u8>>,
    /// It has not got the newest state yet.
    behind: bool,
}

/// The voice chat. One per running game.
///
/// Everything here is made for the game's main thread: no call waits for the network, a device or
/// another thread. With [`Settings::enabled`] off there is no thread, no socket and no device
/// (except during a microphone test).
pub struct VoiceChat {
    backend: Arc<dyn Backend>,
    session: Session,
    settings: Settings,
    status: Status,
    /// The voice thread broke; until the next server or until the mod is switched off and on.
    failed: bool,
    /// Where the game is connected to.
    server: Option<IpAddr>,
    persons: HashMap<Uuid, Person>,
    group_volumes: HashMap<u16, f32>,
    muted: bool,
    deafened: bool,

    config: Config,
    /// `config` has changed since it was put into `wanted`; the lists have changed since they
    /// were put into `config`.
    config_changed: bool,
    lists_changed: bool,
    wanted: Wanted,
    running: Option<Running>,
    report: Report,
    talking: Vec<Talking>,
    sessions: u64,

    messages: Vec<Message>,
    asked_devices: Option<Receiver<DeviceNames>>,
    names: DeviceNames,
}

impl VoiceChat {
    /// A voice chat that is off and knows no server yet.
    #[must_use]
    pub fn new(devices: Devices) -> VoiceChat {
        VoiceChat::with(backend(devices))
    }

    pub(crate) fn with(backend: Arc<dyn Backend>) -> VoiceChat {
        VoiceChat {
            backend,
            session: Session::default(),
            settings: Settings::default(),
            status: Status::default(),
            failed: false,
            server: None,
            persons: HashMap::new(),
            group_volumes: HashMap::new(),
            muted: false,
            deafened: false,
            config: Config::default(),
            config_changed: false,
            lists_changed: false,
            wanted: Wanted::default(),
            running: None,
            report: Report::default(),
            talking: Vec::new(),
            sessions: 0,
            messages: Vec::new(),
            asked_devices: None,
            names: DeviceNames::default(),
        }
    }

    // ---- The connection to the server -----------------------------------------------------------

    /// The game joined a server (its JoinGame packet arrived). Ends the last session.
    ///
    /// `server` is the address the game is connected to, where the voice chat's UDP goes as well
    /// (unless the server names another host). `None` when the game does not connect directly (a
    /// SOCKS proxy): then everything stays on the game connection, and nobody learns the player's
    /// own address.
    pub fn on_join_game(&mut self, server: Option<IpAddr>, _now: Instant) {
        self.server = server;
        self.failed = false;
        self.session.on_join_game(server.is_some());
        self.obey();
    }

    /// The server sent the player to another world, or respawned them. Behind a proxy this may
    /// be another server without voice chat: until the server shows that it still has it, nothing
    /// is sent on the game connection.
    pub fn on_respawn(&mut self, now: Instant) {
        self.session.on_respawn(now);
        self.obey();
    }

    /// A plugin message from the server, on any channel. True when it was the voice chat's own
    /// (on [`crate::wire::CHANNEL`]); `REGISTER` and `UNREGISTER` are read too, but others may
    /// want them as well.
    pub fn on_plugin_message(&mut self, channel: &str, data: &[u8], now: Instant) -> bool {
        match channel {
            CHANNEL => self.session.on_message(data, now),
            REGISTER => self.session.on_register(data),
            UNREGISTER => self.session.on_unregister(data),
            _ => return false,
        }
        self.obey();
        channel == CHANNEL
    }

    /// The game left the server.
    pub fn on_disconnect(&mut self) {
        self.server = None;
        self.messages.clear();
        self.session.on_disconnect();
        self.obey();
    }

    /// Once every game tick, also while nobody speaks: sends what is due (at most one message
    /// with audio) and notices what the voice thread reports.
    pub fn tick(&mut self, now: Instant) {
        self.read_report();
        if self
            .running
            .as_ref()
            .is_some_and(|running| running.shared.failed.load(Ordering::Acquire))
        {
            self.running = None;
            self.failed = true;
            self.session.leave();
        }
        let same_session = self.report.session == self.sessions && self.config.session.is_some();
        self.session
            .set_state_bit(State::UDP, same_session && self.report.udp);
        if same_session && self.report.proven == self.wanted.respawns {
            self.session.server_is_there();
        }
        self.session.tick(now);
        if let Some(names) = self
            .asked_devices
            .as_ref()
            .and_then(|answer| answer.try_recv().ok())
        {
            self.names = names;
            self.asked_devices = None;
        }
        if self
            .config
            .keeping
            .as_ref()
            .is_some_and(|keeping| !keeping.is_wanted())
        {
            self.config.keeping = None;
            self.config_changed = true;
        }
        self.obey();
        self.collect_audio();
        self.keep_running();
        self.publish();
    }

    /// Puts what the microphone made since the last tick into one message.
    fn collect_audio(&mut self) {
        let Some(running) = &self.running else {
            return;
        };
        let mut payloads = Vec::new();
        let mut bytes = 1;
        while payloads.len() < MAX_PAYLOADS && bytes < MOST_AUDIO {
            let Ok(payload) = running.from_voice.try_recv() else {
                break;
            };
            bytes += 2 + payload.len();
            payloads.push(payload);
        }
        // The server may be another one now; old words are no use later.
        if payloads.is_empty() || self.session.on_hold() || !self.session.connected() {
            return;
        }
        self.messages.push(Message {
            channel: CHANNEL,
            data: ClientMessage::Audio(payloads).encode(),
        });
    }

    /// Does what the session ordered.
    fn obey(&mut self) {
        for order in self.session.take_orders() {
            match order {
                Order::Start(welcome) => {
                    self.sessions += 1;
                    self.config.rules.clone_from(&welcome.rules);
                    self.config.session = Some(Arc::new(Start {
                        number: self.sessions,
                        welcome: *welcome,
                        game: self.server,
                    }));
                    self.group_volumes.clear();
                    self.config_changed = true;
                    self.lists_changed = true;
                    self.keep_running();
                }
                Order::Stop => {
                    self.config.session = None;
                    self.config.rules = Rules::default();
                    self.config_changed = true;
                    self.lists_changed = true;
                }
                Order::Rules => {
                    self.config.rules.clone_from(self.session.rules());
                    self.config_changed = true;
                }
                Order::Lists => self.lists_changed = true,
                Order::Audio(payloads) => {
                    if let Some(running) = &self.running {
                        for payload in payloads {
                            // A full queue: the voice thread is far behind, so these are old.
                            let _ = running.to_voice.try_send(payload);
                        }
                    }
                }
                Order::Respawned => self.wanted.respawns = self.wanted.respawns.wrapping_add(1),
            }
            if let Some(running) = &mut self.running {
                running.behind = true;
            }
        }
        for message in self.session.take_messages() {
            self.messages.push(message);
        }
        self.refresh_status();
    }

    fn refresh_status(&mut self) {
        let status = if self.failed && self.settings.enabled {
            Status::Failed
        } else {
            self.session.status()
        };
        if status != self.status {
            self.status = status;
        }
    }

    /// The messages to send to the server, in this order. After every [`VoiceChat::tick`]; taking
    /// them more often is fine.
    #[must_use]
    pub fn take_messages(&mut self) -> Vec<Message> {
        std::mem::take(&mut self.messages)
    }

    /// What happened since the last call.
    #[must_use]
    pub fn take_events(&mut self) -> Vec<Event> {
        self.session.take_events()
    }

    /// Ends everything: says goodbye to the server when [`VoiceChat::take_messages`] is still
    /// sent, closes the devices and stops the thread, waiting for it at most a moment. Dropping
    /// does the same.
    pub fn shutdown(&mut self) {
        self.session.leave();
        self.session.set_enabled(false);
        self.settings.enabled = false;
        self.config = Config::default();
        self.obey();
        if let Some(running) = self.running.take() {
            running.shared.end();
            running.thread.thread().unpark();
            let start = Instant::now();
            while !running.thread.is_finished() && start.elapsed() < SHUTDOWN_WAIT {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        self.report = Report::default();
        self.talking.clear();
    }

    // ---- The voice thread -----------------------------------------------------------------------

    /// Whether there is anything for the voice thread to do.
    fn is_needed(&self) -> bool {
        !self.failed && (self.config.session.is_some() || self.config.test != MicrophoneTest::Off)
    }

    /// Starts the voice thread when it is needed and not there, and forgets it when it has ended.
    fn keep_running(&mut self) {
        if self
            .running
            .as_ref()
            .is_some_and(|running| running.thread.is_finished())
        {
            if let Some(running) = self.running.take() {
                if running.shared.failed.load(Ordering::Acquire) {
                    self.running = Some(running);
                    return;
                }
            }
            self.forget_report();
        }
        if !self.is_needed() || self.running.is_some() {
            return;
        }
        let shared = Arc::new(Shared::default());
        let (to_voice, from_game) = mpsc::sync_channel(FROM_GAME);
        let (to_game, from_voice) = mpsc::sync_channel(TO_GAME);
        let theirs = Arc::clone(&shared);
        let devices = Arc::clone(&self.backend);
        let thread = std::thread::Builder::new()
            .name("mc-voice".to_owned())
            .spawn(move || {
                let shared = Arc::clone(&theirs);
                if contain(|| worker::run(shared, &devices, from_game, to_game)).is_err() {
                    tracing::error!("the voice chat broke and is off until the next server");
                    theirs.failed.store(true, Ordering::Release);
                }
            });
        match thread {
            Ok(thread) => {
                self.running = Some(Running {
                    shared,
                    thread,
                    to_voice,
                    from_voice,
                    behind: true,
                });
            }
            Err(error) => {
                tracing::error!("no thread for the voice chat: {error}");
                self.failed = true;
            }
        }
    }

    fn forget_report(&mut self) {
        self.report = Report::default();
        self.talking.clear();
    }

    /// Gives the newest state to the voice thread, if it lets go of the last one.
    fn publish(&mut self) {
        if std::mem::take(&mut self.lists_changed) {
            self.fill_lists();
            self.config_changed = true;
        }
        if std::mem::take(&mut self.config_changed) {
            self.wanted.config = Arc::new(self.config.clone());
            if let Some(running) = &mut self.running {
                running.behind = true;
            }
        }
        if let Some(running) = &mut self.running {
            if running.behind && running.shared.put_wanted(&self.wanted) {
                running.behind = false;
                self.wanted.scene = None;
            }
        }
    }

    /// Something in `wanted` changed.
    fn wants_more(&mut self) {
        if let Some(running) = &mut self.running {
            running.behind = true;
        }
    }

    fn fill_lists(&mut self) {
        self.config.people = self
            .session
            .players()
            .values()
            .map(|player| {
                let person = self.persons.get(&player.uuid).copied().unwrap_or_default();
                let somebody = Somebody {
                    gain: person.gain(),
                    account: player.uuid,
                    name: player.name.as_str().into(),
                };
                (player.id, somebody)
            })
            .collect();
        let groups = self.session.groups();
        self.config.talk_groups = groups
            .values()
            .filter(|group| group.may_talk())
            .map(|group| group.id)
            .collect();
        self.config.group_names = groups
            .values()
            .map(|group| (group.id, group.name.as_str().into()))
            .collect();
        self.config.groups = self
            .group_volumes
            .iter()
            .map(|(group, volume)| (*group, volume_gain(*volume)))
            .collect();
    }

    fn read_report(&mut self) {
        if let Some(running) = &self.running {
            if running.shared.take_report(&mut self.report) {
                self.talking.clear();
                self.talking
                    .extend(self.report.talking.iter().filter_map(Talking::from_speaker));
            }
        }
    }

    // ---- What the player sets -------------------------------------------------------------------

    /// The player's settings. Cheap when nothing changed; call it whenever they may have.
    /// Switching the mod on while the server has voice chat joins it, switching it off leaves.
    pub fn apply_settings(&mut self, settings: &Settings) {
        if *settings == self.settings {
            return;
        }
        let was_enabled = self.settings.enabled;
        self.settings.clone_from(settings);
        // Before anything goes out: the server's first word from the player says it.
        self.apply_silence();
        if settings.enabled != was_enabled {
            self.failed = false;
            self.session.set_enabled(settings.enabled);
        }
        self.config.microphone.clone_from(&settings.microphone);
        self.config.sound.clone_from(&settings.sound);
        self.config_changed = true;
        self.obey();
        self.keep_running();
        self.publish();
    }

    /// The settings in use.
    #[must_use]
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The volume of one person, by account id, and whether they are muted. Kept until it is set
    /// again, for everybody, also when they are not there; the default forgets the person.
    pub fn set_person(&mut self, account: Uuid, person: Person) {
        let changed = if person == Person::default() {
            self.persons.remove(&account).is_some()
        } else {
            self.persons.insert(account, person) != Some(person)
        };
        self.lists_changed |= changed;
    }

    /// The volume of one group (1 = 100 %), for this session.
    pub fn set_group_volume(&mut self, group: u16, volume: f32) {
        if self.group_volumes.insert(group, volume) != Some(volume) {
            self.lists_changed = true;
        }
    }

    /// The keys, and to whom the player speaks: every frame or tick.
    ///
    /// While a key is held (or the player speaks, with voice activation) a change counts at once.
    /// Letting go of the whisper key does not make the last syllable loud, and what is said just
    /// after a key is released goes to whoever heard the words before.
    pub fn set_talk(&mut self, talk: Talk) {
        if talk != self.wanted.talk {
            self.wanted.talk = talk;
            self.wants_more();
            self.publish();
        }
    }

    /// Mutes the player's microphone. Kept over servers.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.apply_silence();
    }

    /// Mutes everybody else, and with them the player's microphone: who hears nobody should not
    /// talk by mistake. Kept over servers.
    pub fn set_deafened(&mut self, deafened: bool) {
        self.deafened = deafened;
        self.apply_silence();
    }

    fn apply_silence(&mut self) {
        let muted = self.is_muted();
        if self.config.muted == muted && self.config.deafened == self.deafened {
            return;
        }
        self.config.muted = muted;
        self.config.deafened = self.deafened;
        self.config_changed = true;
        self.session
            .set_state_bit(State::MUTED, muted || self.deafened);
        self.session.set_state_bit(State::DEAFENED, self.deafened);
        self.publish();
    }

    /// Whether the player muted their microphone, or only listens ([`Activation::Muted`]).
    #[must_use]
    pub fn is_muted(&self) -> bool {
        self.muted || self.settings.microphone.activation == Activation::Muted
    }

    /// Whether the player mutes everybody.
    #[must_use]
    pub fn is_deafened(&self) -> bool {
        self.deafened
    }

    /// The test on the microphone page. It works without a server and while the mod is off;
    /// nothing is sent meanwhile. Switch it off when the page closes.
    pub fn set_microphone_test(&mut self, test: MicrophoneTest) {
        if self.config.test == test {
            return;
        }
        self.config.test = test;
        self.config_changed = true;
        self.keep_running();
        self.publish();
    }

    // ---- What the world does to the voices ------------------------------------------------------

    /// Whether somebody is heard whose place matters, so that [`VoiceChat::set_scene`] is worth
    /// its work. While false, the scene is not used.
    #[must_use]
    pub fn needs_scene(&self) -> bool {
        self.report.needs_scene
    }

    /// Where everybody is and what the world does to their voices: once a tick while
    /// [`VoiceChat::needs_scene`]. Everything glides from one scene to the next.
    pub fn set_scene(&mut self, scene: Scene) {
        self.wanted.listener = scene.listener;
        self.wanted.scene = Some(Arc::new(scene));
        self.wants_more();
        self.publish();
    }

    /// The player's ears alone, every frame, so that turning the head turns the voices at once.
    pub fn set_listener(&mut self, listener: Listener) {
        self.read_report();
        if listener != self.wanted.listener {
            self.wanted.listener = listener;
            self.wants_more();
        }
        self.publish();
    }

    // ---- Groups ---------------------------------------------------------------------------------

    /// Makes a group. A password only counts with [`GroupOptions::password`].
    pub fn create_group(
        &mut self,
        name: &str,
        options: GroupOptions,
        password: &str,
    ) -> Result<RequestId, RequestError> {
        let now = Instant::now();
        let request = self.session.create_group(name, options, password, now);
        self.obey();
        request
    }

    /// Joins an open group, with its password if it has one.
    pub fn join_group(&mut self, group: u16, password: &str) -> Result<RequestId, RequestError> {
        let now = Instant::now();
        let request = self.session.join_group(group, password, now);
        self.obey();
        request
    }

    /// Leaves a group.
    pub fn leave_group(&mut self, group: u16) -> Result<RequestId, RequestError> {
        let now = Instant::now();
        let request = self.session.leave_group(group, now);
        self.obey();
        request
    }

    /// Invites a player, by voice id, into a group of the player.
    pub fn invite(&mut self, group: u16, player: u16) -> Result<RequestId, RequestError> {
        let now = Instant::now();
        let request = self.session.invite(group, player, now);
        self.obey();
        request
    }

    /// Accepts or declines an invitation.
    pub fn answer(&mut self, group: u16, accept: bool) -> Result<RequestId, RequestError> {
        let now = Instant::now();
        let request = self.session.answer(group, accept, now);
        self.obey();
        request
    }

    /// Puts a member out of a group the player owns.
    pub fn kick(&mut self, group: u16, player: u16) -> Result<RequestId, RequestError> {
        let now = Instant::now();
        let request = self.session.kick(group, player, now);
        self.obey();
        request
    }

    /// Renames a group the player owns, changes its options, or gives it to another member.
    pub fn edit_group(
        &mut self,
        group: u16,
        change: GroupChange,
    ) -> Result<RequestId, RequestError> {
        let now = Instant::now();
        let request = self.session.edit_group(group, change, now);
        self.obey();
        request
    }

    // ---- For replays ----------------------------------------------------------------------------

    /// Hands every voice from now on to a recorder: each frame that is played, and each frame of
    /// the player's own voice that is sent. It goes on over servers and pauses until the recorder
    /// drops the returned end; calling it again ends the earlier one. Nothing is copied while
    /// nobody records.
    #[must_use]
    pub fn keep_voices(&mut self, whose: KeepVoices) -> KeptVoices {
        let (keeping, kept) = Keeping::new(whose);
        self.config.keeping = Some(keeping);
        self.config_changed = true;
        self.publish();
        kept
    }

    // ---- What to show ---------------------------------------------------------------------------

    /// How the voice chat stands.
    #[must_use]
    pub fn status(&self) -> &Status {
        &self.status
    }

    /// Whether this server has voice chat, also while the mod is off.
    #[must_use]
    pub fn offered(&self) -> bool {
        self.session.offered()
    }

    /// How voices travel now.
    #[must_use]
    pub fn transport(&self) -> Transport {
        if self.session.connected() {
            self.report.transport
        } else {
            Transport::None
        }
    }

    /// The last measured way to the voice server and back; `None` before the first answer.
    #[must_use]
    pub fn round_trip(&self) -> Option<Duration> {
        self.report.round_trip
    }

    /// What the player may do on this server. While they may not speak,
    /// [`Rules::notice`] says why. Nothing is allowed while not connected.
    #[must_use]
    pub fn rules(&self) -> &Rules {
        self.session.rules()
    }

    /// The player's own voice id, 0 while not connected.
    #[must_use]
    pub fn own_id(&self) -> u16 {
        self.session.own_id()
    }

    /// Everybody in the voice chat whom the server shows this player, by voice id; without the
    /// player themself.
    pub fn players(&self) -> impl Iterator<Item = &Player> {
        self.session.players().values()
    }

    /// One of [`VoiceChat::players`].
    #[must_use]
    pub fn player(&self, id: u16) -> Option<&Player> {
        self.session.players().get(&id)
    }

    /// The player's groups and the open ones, by group id.
    pub fn groups(&self) -> impl Iterator<Item = &Group> {
        self.session.groups().values()
    }

    /// One of [`VoiceChat::groups`].
    #[must_use]
    pub fn group(&self, id: u16) -> Option<&Group> {
        self.session.groups().get(&id)
    }

    /// The invitations that are still valid, the oldest first.
    #[must_use]
    pub fn invitations(&self) -> &[Invitation] {
        self.session.invitations()
    }

    /// Who is heard now, as of the last [`VoiceChat::tick`] or [`VoiceChat::set_listener`].
    #[must_use]
    pub fn talking(&self) -> &[Talking] {
        &self.talking
    }

    /// The player's own microphone.
    #[must_use]
    pub fn microphone(&self) -> &MicrophoneReading {
        &self.report.microphone
    }

    /// The device the voices are played on.
    #[must_use]
    pub fn output(&self) -> &DeviceState {
        &self.report.output
    }

    /// Asks the system for its devices again. The answer takes a moment and then shows in
    /// [`VoiceChat::device_names`].
    pub fn refresh_devices(&mut self) {
        if self.asked_devices.is_some() {
            return;
        }
        let (sender, answer) = mpsc::channel();
        let devices = Arc::clone(&self.backend);
        let asked = std::thread::Builder::new()
            .name("mc-voice-devices".to_owned())
            .spawn(move || {
                let _ = sender.send(contain(|| devices.names()).unwrap_or_default());
            });
        if asked.is_ok() {
            self.asked_devices = Some(answer);
        }
    }

    /// The devices the player can choose from; empty until the first
    /// [`VoiceChat::refresh_devices`] is answered.
    #[must_use]
    pub fn device_names(&self) -> &DeviceNames {
        &self.names
    }
}

/// What tests look at from outside.
#[cfg(test)]
impl VoiceChat {
    pub(crate) fn is_running(&self) -> bool {
        self.running.is_some()
    }

    pub(crate) fn is_keeping(&self) -> bool {
        self.config.keeping.is_some()
    }

    /// Makes the voice thread panic.
    pub(crate) fn break_thread(&mut self) {
        self.config.breaks = true;
        self.config_changed = true;
        self.publish();
        self.config.breaks = false;
    }
}

impl Drop for VoiceChat {
    fn drop(&mut self) {
        self.shutdown();
    }
}
