//! Voice Chat (`mc_mods::mods::aero_voice`), the client half. The crate `mc-voice` knows the
//! protocol, the codec and the sound; this module knows the game.
//!
//! * **The server speaks first.** [`Client::voice_on_event`] shows the voice chat every JoinGame,
//!   Respawn and plugin message in the order the game applied them, in both protocol modes, and
//!   sends what it answers. A server that never announces the voice chat gets nothing, so the
//!   client's packets there are vanilla's. A replay or a capture never reaches it: only a session
//!   on a real server does.
//! * **Off.** With the mod off the voice chat only remembers whether the server offers one: no
//!   thread, no socket, no device, nothing sent. One line in the chat says that there is a voice
//!   chat, once per server, unless the player switched that off.
//! * **Listening.** Switched on, the player hears the others, and their own microphone stays
//!   closed until they chose how to talk and agreed to be heard.
//! * **The keys** ([`talk`]) count in the game and in screens without text. While the window is in
//!   the background nothing is said, neither with voice activation nor with a microphone that was
//!   switched on.
//! * **The world** ([`scene`]): the ears are the camera's, the voices come from the entities'
//!   heads. The game's own sounds can be in the same rooms ([`game_sounds`]).
//! * **Shown** by the HUD and the speaker beside a name ([`hud`]) and by the Voice screen
//!   ([`screen`]).
//! * **Kept** ([`kept`]) is what is no setting: people's volumes, and what the player did last.
//!
//! Passwords and keys never reach a log. Everything here runs on the game's thread and waits for
//! nothing. The game comes in through a few guarded calls ([`Client::voice_guarded`]): a bug costs
//! the voice chat until the next server, never the game.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mc_audio::WorldEffects;
use mc_core::panic_scope::contain;
use mc_mods::mods::aero_voice as options;
use mc_mods::{ModSettings, OptionValue};
use mc_render::input::Input;
use mc_render::{Camera, InputState};
use mc_ui::font::component::ChatComponent;
use mc_ui::screens::container::creative::CreativeTab;
use mc_ui::screens::modmenu::key_name;
use mc_voice::acoustics::{Listener, Place, Room, Surroundings};
use mc_voice::wire::{CHANNEL, REGISTER, UNREGISTER};
use mc_voice::{
    Activation, Devices, Event, Message, MicrophoneSettings, Settings, SoundSettings, Status, Talk,
    TestDevices, Transport, VoiceChat,
};

use super::super::{Client, Ui};
use crate::session::Session;
use crate::sync::ClientEvent;

mod game_sounds;
pub(crate) mod hud;
pub(crate) mod kept;
pub(crate) mod scene;
pub(crate) mod screen;
pub(crate) mod talk;
#[cfg(test)]
pub(crate) mod tests;
mod words;

use game_sounds::GameSounds;
use hud::Heard;
use kept::Kept;
use screen::Screen;
use talk::{GroupChoice, Held, Here, Keys, TalkTo, TalkWith, KEY_COUNT};

/// How many servers the line in the chat remembers.
const MOST_MENTIONED: usize = 64;
/// How long the HUD says that the server refused or ended the voice chat.
const NEWS: Duration = Duration::from_secs(10);
/// How long the HUD tells somebody who only listens how to talk, after they tried.
const HINT: Duration = Duration::from_secs(5);
/// How long the game stays quieter after the last voice: people breathe.
const STAYS_QUIET: Duration = Duration::from_millis(600);
/// How fast the game gets quieter when somebody talks, and louder again.
const QUIETER: Duration = Duration::from_millis(100);
const LOUDER: Duration = Duration::from_millis(500);
/// How long voices may have no way before the HUD says so: finding one takes up to 3 seconds.
const PATIENCE: Duration = Duration::from_secs(4);

/// How many lines the log gets about a server's voice chat in one go, and how long it takes until
/// there may be one more. A player who changes servers all evening needs a few lines a minute.
const MOST_LINES: u32 = 50;
const NEXT_LINE: Duration = Duration::from_secs(10);

/// Which lines about the voice chat still go to the log.
#[derive(Debug)]
struct LogLines {
    left: u32,
    /// Since when the next line is on its way.
    since: Instant,
}

impl LogLines {
    fn new(now: Instant) -> LogLines {
        LogLines {
            left: MOST_LINES,
            since: now,
        }
    }

    /// Whether one more line may be written now.
    fn allow(&mut self, now: Instant) -> bool {
        let passed = now.saturating_duration_since(self.since);
        let more = (passed.as_secs() / NEXT_LINE.as_secs()).min(MOST_LINES.into()) as u32;
        if more > 0 {
            self.left = (self.left + more).min(MOST_LINES);
            self.since = now;
        }
        let allowed = self.left > 0;
        self.left = self.left.saturating_sub(1);
        allowed
    }
}

/// The voice chat's side of the client (`Client::voice`).
pub(crate) struct VoiceState {
    /// The voice chat. Idle while the mod is off.
    pub(crate) chat: VoiceChat,
    /// A bug ended it: nothing more until the next server.
    broke: bool,
    /// People's volumes, muted or not, agreed or not.
    pub(crate) kept: Kept,
    /// The settings, as read at `seen`.
    setup: Setup,
    /// The settings' generation and [`Kept::revision`] when they were read (0: never; both start
    /// at 1).
    seen: (u64, u64),
    keys: Keys,
    /// The player switched the microphone on with the toggle key. It stays on until they switch
    /// it off or leave the server.
    open: bool,
    /// When the player pressed the key to talk although they only listen.
    tried: Option<Instant>,
    /// The group the player talks to.
    pub(crate) group: GroupChoice,
    /// The window is in front, or never told otherwise.
    focused: bool,
    /// What the voice chat was last told about the keys and to whom the player talks.
    said: Talk,
    /// Who is heard now, the one who began first at the front.
    pub(crate) heard: Vec<Heard>,
    /// Who talks in the replay that is watched, while it shows that: then the HUD and the names
    /// show them.
    pub(crate) replay: Option<Vec<Heard>>,
    /// When somebody was heard last.
    heard_last: Option<Instant>,
    /// When the server refused or ended the voice chat, or it broke.
    ended: Option<Instant>,
    /// Since when voices have no way to the server although the player takes part.
    no_way: Option<Instant>,
    /// How voices traveled at the last look, for the log.
    transport: Transport,
    /// The camera's ears, as of the last frame.
    ears: Listener,
    /// `None` once a bug in it showed ([`scene::look_around`]), until the next world.
    surroundings: Option<Surroundings>,
    /// The room around the ears, as of the last look.
    room: Room,
    /// What the world does to the game's own sounds.
    game_sounds: GameSounds,
    /// Room for the speakers' places.
    places: Vec<Place>,
    /// The servers whose voice chat the chat already mentioned in this run.
    mentioned: Vec<String>,
    /// How much of all this still goes to the log.
    log: LogLines,
    /// The Voice screen's side of it.
    screen: Screen,
}

impl VoiceState {
    /// A voice chat that is off, with what the last run kept in `game_dir`.
    pub(crate) fn new(game_dir: &Path) -> VoiceState {
        VoiceState {
            chat: VoiceChat::new(devices()),
            broke: false,
            kept: Kept::load(game_dir, own_dir(game_dir).as_deref()),
            setup: Setup::read(&ModSettings::new(), false, None),
            seen: (0, 0),
            keys: Keys::default(),
            open: false,
            tried: None,
            group: GroupChoice::default(),
            focused: true,
            said: Talk::default(),
            heard: Vec::new(),
            replay: None,
            heard_last: None,
            ended: None,
            no_way: None,
            transport: Transport::None,
            ears: Listener::default(),
            surroundings: Some(Surroundings::new()),
            room: Room::OPEN,
            game_sounds: GameSounds::default(),
            places: Vec::new(),
            mentioned: Vec::new(),
            log: LogLines::new(Instant::now()),
            screen: Screen::default(),
        }
    }

    /// The mod is on: the voice chat takes part where a server has one.
    pub(crate) fn is_on(&self) -> bool {
        self.setup.voice.enabled
    }

    /// The player chose a way to talk and has not agreed to be heard yet.
    fn must_ask(&self) -> bool {
        self.is_on() && !self.kept.agreed() && self.setup.talk_with != TalkWith::Nothing
    }

    /// The player hears the others, and nobody hears them.
    fn only_listens(&self) -> bool {
        self.setup.voice.microphone.activation == Activation::Muted
    }

    /// They tried to talk a moment ago all the same.
    fn wants_to_talk(&self) -> bool {
        self.tried.is_some_and(|at| at.elapsed() < HINT)
    }

    /// How the player wants to hear voices: a replay's sound the same.
    pub(crate) fn sound_settings(&self) -> &SoundSettings {
        &self.setup.voice.sound
    }

    /// What the mod menu shows of the voice chat, as [`Client::voice_menu_frame`] filled it in.
    pub(crate) fn menu_view(&self) -> &mc_ui::screens::modmenu::voice::VoiceView {
        &self.screen.view
    }

    /// How the voice chat stands.
    fn status(&self) -> &Status {
        if self.broke {
            &Status::Failed
        } else {
            self.chat.status()
        }
    }

    /// The player takes part in a server's voice chat now.
    pub(crate) fn is_connected(&self) -> bool {
        *self.chat.status() == Status::Connected
    }

    /// The server refused or ended the voice chat a moment ago.
    fn just_ended(&self) -> bool {
        self.ended.is_some_and(|at| at.elapsed() < NEWS)
    }

    /// Voices have had no way to the server for a while.
    fn no_way(&self) -> bool {
        self.no_way.is_some_and(|since| since.elapsed() >= PATIENCE)
    }

    /// Look at how the voice chat stands, once a tick.
    fn follow(&mut self, now: Instant) {
        let voice = self;
        voice.group.follow(voice.chat.groups());
        hud::follow(&mut voice.heard, &voice.chat, &voice.kept, true);
        if voice.heard.iter().any(|heard| !heard.hidden) {
            voice.heard_last = Some(now);
        }
        let transport = voice.chat.transport();
        if std::mem::replace(&mut voice.transport, transport) != transport && voice.log.allow(now) {
            tracing::info!("voice chat: transport {transport:?}");
        }
        let no_way = voice.is_connected() && transport == Transport::None;
        voice.no_way = no_way.then(|| voice.no_way.unwrap_or(now));
        if *voice.chat.status() == Status::Failed {
            voice.ended.get_or_insert(now);
        }
    }

    /// F3's line: how voices travel, and how long the way to the server and back takes. `None`
    /// while the voice chat is off or the server has none.
    pub(crate) fn debug_line(&self) -> Option<String> {
        let transport = self.chat.transport();
        let how = match self.status() {
            Status::Off | Status::NotOffered => return None,
            Status::Joining => "connecting",
            Status::Connected => match transport {
                Transport::Udp => "UDP",
                Transport::GameConnection => "game connection",
                Transport::None => "no connection",
            },
            Status::Refused { .. } => "refused",
            Status::Ended { .. } => "ended",
            Status::Failed => "broken",
        };
        let measured = self.chat.round_trip();
        Some(match measured.filter(|_| transport != Transport::None) {
            Some(time) => format!("Voice: {how}, {} ms", time.as_millis()),
            None => format!("Voice: {how}"),
        })
    }

    /// Tell the voice chat what the keys say.
    fn say(&mut self, said: Talk) {
        self.said = said;
        self.chat.set_talk(said);
    }
}

/// The devices for this run: the system's, or the test devices the environment names. A unit
/// test never sees a real one.
fn devices() -> Devices {
    match TestDevices::from_env() {
        Some(test) => Devices::Test(test),
        None if cfg!(test) => Devices::Test(TestDevices::default()),
        None => Devices::System,
    }
}

/// The player's own folder on this computer. A unit test's is in its game folder: it never touches
/// the real one.
fn own_dir(game_dir: &Path) -> Option<PathBuf> {
    if cfg!(test) {
        return Some(game_dir.join("own"));
    }
    mc_auth::config::config_dir().ok()
}

/// The mod's settings, as the client uses them.
#[derive(Debug, Clone, PartialEq)]
struct Setup {
    /// What `mc-voice` gets. Before the player agreed to be heard they only listen, whatever
    /// `talk_with` says.
    voice: Settings,
    talk_with: TalkWith,
    talk_to: TalkTo,
    keys: [Input; KEY_COUNT],
    /// How loud the game's own sounds are while somebody talks, 1 for as ever.
    game_volume: f32,
    /// How strongly the game's own sounds echo; `None`: not at all, as ever.
    game_echo: Option<f32>,
    /// Walls muffle the game's own sounds too.
    game_walls: bool,
    /// A speaker beside the name of whoever talks.
    name_icon: bool,
    /// Say in the chat that a server has voice chat while it is off here.
    notices: bool,
}

impl Setup {
    /// Read the settings. `game_device` is the output device the player chose for the game, where
    /// voices play as long as they have none of their own.
    fn read(settings: &ModSettings, agreed: bool, game_device: Option<&str>) -> Setup {
        let id = options::ID;
        let percent = |option| settings.f32(id, option) / 100.0;
        let own_device = settings.text(id, options::OUTPUT_DEVICE);
        let output = if own_device.is_empty() {
            game_device.unwrap_or_default()
        } else {
            own_device
        };
        let talk_with = match settings.choice(id, options::ACTIVATION) {
            options::PUSH_TO_TALK => TalkWith::Key,
            options::VOICE_ACTIVATION => TalkWith::Voice,
            options::TOGGLE_KEY => TalkWith::Toggle,
            _ => TalkWith::Nothing,
        };
        let microphone = MicrophoneSettings {
            device: settings.text(id, options::INPUT_DEVICE).to_owned(),
            activation: match talk_with {
                _ if !agreed => Activation::Muted,
                TalkWith::Nothing => Activation::Muted,
                TalkWith::Voice => Activation::Voice,
                TalkWith::Key | TalkWith::Toggle => Activation::PushToTalk,
            },
            threshold_db: settings.f32(id, options::THRESHOLD),
            hold_ms: (settings.f32(id, options::HOLD) * 1000.0).round() as u32,
            volume: percent(options::MICROPHONE_VOLUME),
            auto_volume: settings.bool(id, options::AUTO_VOLUME),
            noise_suppression: settings.bool(id, options::NOISE_SUPPRESSION),
            ..MicrophoneSettings::default()
        };
        let sound = SoundSettings {
            device: output.to_owned(),
            volume: percent(options::VOLUME),
            nearby: percent(options::NEARBY_VOLUME),
            groups: percent(options::GROUP_VOLUME),
            announcements: percent(options::ANNOUNCEMENT_VOLUME),
            even_out: settings.bool(id, options::EVEN_OUT),
            echo: if settings.choice(id, options::ECHO) == options::ECHO_OFF {
                0.0
            } else {
                percent(options::ECHO_STRENGTH)
            },
            muffling: settings.choice(id, options::MUFFLING) != options::MUFFLING_OFF,
            direction: settings.bool(id, options::DIRECTION),
        };
        Setup {
            voice: Settings {
                enabled: settings.enabled(id),
                microphone,
                sound,
            },
            talk_with,
            talk_to: match settings.choice(id, options::TALK_TO) {
                options::TALK_TO_NEARBY => TalkTo::Nearby,
                options::TALK_TO_GROUP => TalkTo::Group,
                _ => TalkTo::Both,
            },
            keys: options::KEYS.map(|key| Input::from_lwjgl(settings.key(id, key))),
            game_volume: 1.0 - percent(options::DUCKING),
            game_echo: (settings.choice(id, options::ECHO) == options::ECHO_ALL)
                .then(|| percent(options::ECHO_STRENGTH)),
            game_walls: settings.choice(id, options::MUFFLING) == options::MUFFLING_ALL,
            name_icon: settings.bool(id, options::NAME_ICON),
            notices: settings.bool(id, options::NOTICES),
        }
    }
}

/// The ways from the game into the voice chat.
impl Client {
    /// Do a part of the voice chat's work. A bug in it ends the voice chat until the next server,
    /// never the game.
    fn voice_guarded(&mut self, work: impl FnOnce(&mut Client)) {
        if !self.voice.broke && contain(|| work(self)).is_err() {
            tracing::error!("the voice chat broke and is off until the next server");
            self.voice_start_over();
        }
    }

    /// Nothing that a bug may have left half done is used again: a new voice chat takes the old
    /// one's place, which knows no server yet, and says what happened.
    fn voice_start_over(&mut self) {
        let fresh = Box::new(VoiceState::new(&self.config.game_dir));
        let VoiceState {
            chat,
            kept,
            setup,
            focused,
            mentioned,
            log,
            ..
        } = *std::mem::replace(&mut self.voice, fresh);
        let voice = &mut self.voice;
        voice.broke = true;
        voice.ended = Some(Instant::now());
        (voice.kept, voice.setup) = (kept, setup);
        (voice.focused, voice.mentioned, voice.log) = (focused, mentioned, log);
        voice.screen.view.on = voice.setup.voice.enabled;
        voice.screen.view.status = words::status(&Status::Failed).to_owned();
        voice.screen.view.help = words::help(&Status::Failed).to_owned();
        self.audio.set_ducking(1.0, LOUDER);
        self.audio.set_world_effects(WorldEffects::default());
        let goodbye = contain(move || {
            let mut chat = chat;
            chat.shutdown();
            chat.take_messages()
        });
        self.voice_send(goodbye.unwrap_or_default());
    }

    /// Every event the game applies, in order (`Client::react`): JoinGame, Respawn, the plugin
    /// messages the voice chat reads and the end of the connection. The answers go out at once.
    pub(crate) fn voice_on_event(&mut self, event: &ClientEvent) {
        if matches!(event, ClientEvent::JoinedGame(_)) {
            self.voice.broke = false;
        }
        self.voice_guarded(|client| client.voice_follow_event(event));
    }

    /// The world is gone: the player left, or was put out.
    pub(crate) fn voice_disconnect(&mut self) {
        self.voice_guarded(Client::voice_leave);
    }

    /// Once per world tick, also on the title screen (the microphone test).
    pub(crate) fn voice_tick(&mut self) {
        self.voice_guarded(Client::voice_step);
    }

    /// Once per frame before the game draws: the keys, and to whom the player talks.
    pub(crate) fn voice_shell_frame(&mut self, input: &InputState) {
        if !self.mods.events.is_empty() {
            self.voice_menu_button();
        }
        self.voice_guarded(|client| client.voice_look_at_the_keys(input));
    }

    /// Once per frame, with the camera the frame was drawn with: turning the head turns the
    /// voices at once. The newest levels of who talks come with it.
    pub(crate) fn voice_listener_frame(&mut self, camera: &Camera) {
        self.voice_guarded(|client| client.voice_turn_the_ears(camera));
    }

    /// Before the mod menu is laid out: what the player asked for on the Voice screen, and what
    /// the screen shows next. Only while the menu is up or still closing.
    pub(crate) fn voice_menu_frame(&mut self) {
        self.voice_guarded(Client::voice_fill_the_screen);
    }

    /// The window came to the front or went behind others.
    pub(crate) fn voice_focus_changed(&mut self, focused: bool) {
        self.voice.focused = focused;
        if !focused {
            self.voice_guarded(|client| client.voice.say(Talk::default()));
        }
    }

    /// The game ends: close the devices and write what is left.
    pub(crate) fn voice_shutdown(&mut self) {
        self.voice_guarded(|client| client.voice.chat.shutdown());
        self.voice.kept.flush();
    }
}

impl Client {
    /// Whether the session plays on a server the voice chat may talk to: never a capture or a
    /// replay.
    fn voice_may_talk_to_the_server(&self) -> bool {
        self.config.replay.is_none() && self.session.as_ref().is_some_and(Session::is_on_a_server)
    }

    fn voice_follow_event(&mut self, event: &ClientEvent) {
        match event {
            ClientEvent::JoinedGame(_) if self.voice_may_talk_to_the_server() => {
                self.voice_forget_server();
                let address = self.session.as_ref().and_then(Session::server_ip);
                self.voice_sync();
                self.voice.chat.on_join_game(address, Instant::now());
            }
            ClientEvent::Respawned { .. } if self.voice_may_talk_to_the_server() => {
                self.voice.surroundings = Some(Surroundings::new());
                self.voice.chat.on_respawn(Instant::now());
            }
            ClientEvent::PluginMessage { channel, data }
                if matches!(channel.as_str(), REGISTER | UNREGISTER | CHANNEL)
                    && self.voice_may_talk_to_the_server() =>
            {
                // An answer always goes by the settings of this moment.
                self.voice_sync();
                self.voice
                    .chat
                    .on_plugin_message(channel, data, Instant::now());
            }
            ClientEvent::Disconnected(_) => self.voice_leave(),
            _ => return,
        }
        self.voice_exchange();
    }

    fn voice_leave(&mut self) {
        self.voice.chat.on_disconnect();
        self.voice.open = false;
        self.voice_forget_server();
    }

    /// What belongs to one server alone.
    fn voice_forget_server(&mut self) {
        let voice = &mut self.voice;
        voice.group.reset();
        voice.surroundings = Some(Surroundings::new());
        voice.room = Room::OPEN;
        voice.heard.clear();
        voice.ended = None;
        voice.no_way = None;
    }

    /// Hand the settings to the voice chat when they changed: two `u64` compares otherwise.
    fn voice_sync(&mut self) {
        let seen = (self.mods.settings.generation(), self.voice.kept.revision());
        if self.voice.seen == seen {
            return;
        }
        self.voice_read_settings(seen);
    }

    fn voice_read_settings(&mut self, seen: (u64, u64)) {
        let first = self.voice.seen == (0, 0);
        let voice = &mut self.voice;
        voice.seen = seen;
        voice.setup = Setup::read(
            &self.mods.settings,
            voice.kept.agreed(),
            self.audio.output_device(),
        );
        if first {
            for known in voice.kept.people() {
                voice.chat.set_person(known.account, known.person());
            }
        }
        voice.chat.set_muted(voice.kept.muted());
        voice.chat.set_deafened(voice.kept.deafened());
        voice.chat.apply_settings(&voice.setup.voice);
        if !voice.only_listens() {
            voice.tried = None;
        }
        if !voice.is_on() || voice.setup.talk_with != TalkWith::Toggle {
            voice.open = false;
        }
        if !voice.is_on() {
            voice.keys.reset();
            voice.say(Talk::default());
            voice.heard.clear();
            voice.heard_last = None;
            voice.ended = None;
            self.audio.set_ducking(1.0, LOUDER);
        }
        self.voice_tell_the_game();
        // Switched off: the goodbye to the server.
        self.voice_exchange();
    }

    /// Send what the voice chat has for the server, and look at what happened.
    fn voice_exchange(&mut self) {
        let messages = self.voice.chat.take_messages();
        self.voice_send(messages);
        for event in self.voice.chat.take_events() {
            self.voice_happened(&event);
        }
    }

    fn voice_send(&mut self, messages: Vec<Message>) {
        if messages.is_empty() || !self.voice_may_talk_to_the_server() {
            return;
        }
        if let Some(session) = self.session.as_mut() {
            for message in messages {
                session.send_plugin_message(message.channel, message.data);
            }
        }
    }

    fn voice_happened(&mut self, event: &Event) {
        let is_news = matches!(
            event,
            Event::Connected | Event::Refused { .. } | Event::Ended { .. }
        );
        let log = is_news && self.voice.log.allow(Instant::now());
        match event {
            Event::Offered => self.voice_mention(),
            Event::Connected => {
                if log {
                    tracing::info!("voice chat: connected");
                }
                self.voice.ended = None;
                self.voice.screen.new_session();
            }
            // The server's own words stay out of the log: they may name somebody.
            Event::Refused { reason, .. } => {
                if log {
                    tracing::info!("voice chat: refused, {reason:?}");
                }
                self.voice.ended = Some(Instant::now());
            }
            Event::Ended { reason, .. } => {
                if log {
                    tracing::info!("voice chat: ended, {reason:?}");
                }
                self.voice.ended = Some(Instant::now());
            }
            Event::Result {
                request,
                code,
                text,
            } => self.voice.screen.result(*request, *code, text),
            _ => {}
        }
    }

    /// The server has voice chat and it is off here: say so once per server and run.
    fn voice_mention(&mut self) {
        if self.voice.is_on() || !self.voice.setup.notices {
            return;
        }
        let server = self.current_server_address.as_deref().unwrap_or_default();
        if self.voice.mentioned.iter().any(|known| known == server) {
            return;
        }
        if self.voice.mentioned.len() == MOST_MENTIONED {
            self.voice.mentioned.remove(0);
        }
        self.voice.mentioned.push(server.to_owned());
        let line = mention(&key_name(self.mods.settings.menu_key()));
        self.x2_chat_line(ChatComponent::text(line));
    }

    /// A tick's work: a few compares while the voice chat has nothing to do.
    fn voice_step(&mut self) {
        let now = Instant::now();
        self.voice_sync();
        self.voice.kept.save_when_due(now);
        if !(self.voice_screen_tick() || self.voice.is_on()) {
            return;
        }
        mc_core::profile_scope!("client.voice_tick");
        self.voice_follow_game_device();
        if self.voice.chat.needs_scene() || self.voice.game_sounds.echo() {
            self.voice_set_scene();
        }
        self.voice_tell_the_game();
        self.voice.chat.tick(now);
        self.voice_exchange();
        self.voice.follow(now);
        self.voice_quieten_the_game(now);
    }

    /// The game's own sounds give way while somebody is heard, as far as the player set it.
    fn voice_quieten_the_game(&mut self, now: Instant) {
        let voice = &self.voice;
        let heard = |at: Instant| now.saturating_duration_since(at) < STAYS_QUIET;
        if voice.is_on() && voice.heard_last.is_some_and(heard) {
            self.audio.set_ducking(voice.setup.game_volume, QUIETER);
        } else {
            self.audio.set_ducking(1.0, LOUDER);
        }
    }

    /// The player chose another output device for the game: voices without one of their own go
    /// there too.
    fn voice_follow_game_device(&mut self) {
        let own = self.mods.settings.text(options::ID, options::OUTPUT_DEVICE);
        if own.is_empty() {
            let game = self.audio.output_device().unwrap_or_default();
            if self.voice.setup.voice.sound.device != game {
                self.voice_read_settings(self.voice.seen);
            }
        }
    }

    fn voice_look_at_the_keys(&mut self, input: &InputState) {
        self.voice_sync();
        if !self.voice.is_on() {
            return;
        }
        let here = self.voice_keys_count();
        let down = self.voice.setup.keys.map(|key| input.is_down(key));
        let (held, pressed) = self.voice.keys.look(down, here);
        if self.voice.is_connected() {
            if pressed.mute {
                let silent = self.voice.chat.is_muted() || self.voice.chat.is_deafened();
                self.voice_set_muted(!silent);
            }
            if pressed.deafen {
                self.voice_set_deafened(!self.voice.chat.is_deafened());
            }
            if pressed.talk {
                self.voice_talk_key();
            }
        }
        if pressed.screen {
            self.voice_toggle_screen();
        }
        let voice = &mut self.voice;
        let said = if voice.focused {
            let held = Held {
                // With the toggle key only a press counts.
                talk: held.talk && voice.setup.talk_with != TalkWith::Toggle,
                ..held
            };
            talk::talk(held, voice.open, voice.setup.talk_to, voice.group.chosen())
        } else {
            Talk::default()
        };
        voice.say(said);
    }

    /// The key to talk was pressed. The toggle key switches the microphone on or off; whoever
    /// can't be heard yet learns how to change that.
    fn voice_talk_key(&mut self) {
        let voice = &mut self.voice;
        if voice.setup.talk_with == TalkWith::Nothing {
            voice.tried = Some(Instant::now());
        } else if voice.must_ask() {
            self.voice_open_screen();
        } else if voice.setup.talk_with == TalkWith::Toggle {
            let silent = voice.chat.is_muted() || voice.chat.is_deafened();
            voice.open = silent || !voice.open;
            if silent {
                self.voice_set_muted(false);
            }
        }
    }

    /// Whether a press of a voice key counts now: not while the player types or picks a key.
    fn voice_keys_count(&self) -> Here {
        let counts = match &self.ui {
            Ui::InGame | Ui::Pause(_) | Ui::GameOver(_) | Ui::Stats(_) | Ui::Achievements(_) => {
                true
            }
            // Another world loads: a word goes on through it.
            Ui::Loading => self.session.is_some(),
            Ui::Container(screen) => screen.anvil_rename_text().is_none(),
            Ui::Creative(screen) => screen.tab() != CreativeTab::Search,
            Ui::ModMenu(screen) => screen.voice_keys_count(),
            _ => false,
        };
        if !counts {
            Here::No
        } else if self.debug_f3_held {
            Here::BelongsToF3
        } else {
            Here::Counts
        }
    }

    /// Mute the microphone, or switch it on again; kept for the next start.
    pub(crate) fn voice_set_muted(&mut self, muted: bool) {
        self.voice.kept.set_muted(muted);
        // Who switches the microphone on wants to be heard, and hears the others with it.
        if !muted {
            self.voice.kept.set_deafened(false);
            if self.voice.setup.talk_with == TalkWith::Nothing {
                self.voice_talk_with(options::PUSH_TO_TALK);
            }
        }
        self.voice_sync();
        if !muted && self.voice.must_ask() {
            self.voice_open_screen();
        }
    }

    /// Choose how the player talks: a setting like any other.
    fn voice_talk_with(&mut self, choice: usize) {
        let choice = OptionValue::Choice(choice);
        let settings = &mut self.mods.settings;
        settings.set_value(options::ID, options::ACTIVATION, choice);
    }

    /// Mute everyone, or hear them again; kept for the next start.
    pub(crate) fn voice_set_deafened(&mut self, deafened: bool) {
        self.voice.kept.set_deafened(deafened);
        self.voice_sync();
    }
}

/// The line in the chat of a server that has voice chat while it is off here.
fn mention(menu_key: &str) -> String {
    format!(
        "This server has voice chat. To take part, press {menu_key} and turn on Voice Chat. \
         This message can be turned off there too."
    )
}
