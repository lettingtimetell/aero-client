//! The voice chat through the real client, in both protocol modes (test only): what goes to which
//! server, the line in the chat, the keys, and what the settings become.
//!
//! The tests with a client need the vanilla jar (the real assets) and skip without it.

use mc_mods::OptionValue;
use mc_protocol::connection::LoginOutcome;
use mc_protocol::play::{c2s, s2c as s2c47, C2SPlay, S2CPlay};
use mc_protocol::v5::{s2c as s2c5, C2SPlay5, S2CPlay5};
use mc_render::{Camera, ShellApp, TickCtx};
use mc_version::GameVersion;
use mc_voice::wire::{ClientMessage, Falloff, ListChange, ServerMessage, Welcome};
use mc_voice::{ByeReason, Group, GroupOptions, Rules, State, Talk};
use tokio::sync::mpsc::{Sender, UnboundedReceiver};
use winit::keyboard::KeyCode;

use super::*;
use crate::app::config::{ClientConfig, LoginMode};
use crate::net::{NetHandle, ToGame, ToNet};
use crate::session::JoinSettings;

mod screen;

const BOTH: [GameVersion; 2] = [GameVersion::V1_8_9, GameVersion::V1_7_10];
/// What a server with the plugin lists in its `REGISTER`, among others.
const ANNOUNCEMENT: &[u8] = b"OTHER|A\0aero:voice\0Another";

/// A group with the player in it.
pub(crate) fn group(id: u16, by_server: bool, may_talk: bool) -> Group {
    let mut flags = Group::MEMBER | Group::MAY_LEAVE;
    if by_server {
        flags |= Group::BY_SERVER;
    }
    if may_talk {
        flags |= Group::MAY_TALK;
    }
    Group {
        id,
        name: format!("Group {id}"),
        flags,
        owner: 0,
        count: 1,
        members: vec![1],
    }
}

/// Rules that allow everything.
fn everything() -> Rules {
    Rules {
        flags: Rules::MAY_SPEAK
            | Rules::NEARBY
            | Rules::WHISPER
            | Rules::GROUPS
            | Rules::MAY_CREATE
            | Rules::MAY_CREATE_CLOSED,
        range: 48,
        whisper_range: 8,
        falloff: Falloff::Natural,
        kbps: 64,
        frame_bytes: 1000,
        notice: String::new(),
    }
}

/// A session over the game connection.
fn welcome() -> ServerMessage {
    ServerMessage::Welcome(Box::new(Welcome {
        protocol: 1,
        session: 7,
        key_up: [1; 16],
        key_down: [2; 16],
        udp_port: 0,
        udp_host: String::new(),
        transport: 1,
        own_id: 1,
        rules: everything(),
    }))
}

/// A client in game on a server, with what the join queued already drained.
struct Rig {
    client: Client,
    version: GameVersion,
    to_game: Sender<ToGame>,
    to_net: UnboundedReceiver<ToNet>,
    settings: mc_render::GameSettings,
    input: InputState,
    camera: Camera,
    ticks: u64,
    _dir: tempfile::TempDir,
}

impl Rig {
    fn new(version: GameVersion) -> Option<Rig> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout");
            return None;
        }
        let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        let (handle, to_game, to_net) = NetHandle::new_pair();
        client.session = Some(Session::with_version(
            handle,
            JoinSettings::default(),
            version,
        ));
        let settings = client.settings.clone();
        let mut rig = Rig {
            client,
            version,
            to_game,
            to_net,
            settings,
            input: InputState::new(),
            camera: Camera::default(),
            ticks: 0,
            _dir: dir,
        };
        rig.feed(ToGame::Connected(LoginOutcome {
            uuid: uuid::Uuid::from_u128(7),
            username: "Dev".to_owned(),
            compression_threshold: None,
            encrypted: false,
        }));
        rig.join();
        rig.apply();
        assert!(
            rig.client
                .session
                .as_ref()
                .is_some_and(|session| session.phase().is_live()),
            "joined"
        );
        let mut world = mc_render::terrain::fixture::blank_world(1);
        for (x, z) in (-3..=3).flat_map(|x| (-3..=3).map(move |z| (x, z))) {
            let stone = mc_math::BlockPos::new(x, 63, z);
            mc_render::terrain::fixture::place(&mut world, stone, "minecraft:stone");
        }
        if let Some(session) = rig.client.session.as_mut() {
            session.state_mut().world = world;
        }
        rig.client.ui = Ui::InGame;
        rig.tick();
        Some(rig)
    }

    fn is_old(&self) -> bool {
        self.version == GameVersion::V1_7_10
    }

    fn feed(&self, message: ToGame) {
        self.to_game.try_send(message).expect("room");
    }

    /// The JoinGame packet.
    fn join(&self) {
        let level_type = "flat".to_owned();
        self.feed(if self.is_old() {
            ToGame::PacketV5(Box::new(S2CPlay5::JoinGame(s2c5::JoinGame {
                entity_id: 27,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 2,
                max_players: 60,
                level_type,
            })))
        } else {
            ToGame::Packet(S2CPlay::JoinGame(s2c47::JoinGame {
                entity_id: 27,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 2,
                max_players: 60,
                level_type,
                reduced_debug_info: false,
            }))
        });
    }

    fn respawn(&self, dimension: i32) {
        let level_type = "flat".to_owned();
        self.feed(if self.is_old() {
            ToGame::PacketV5(Box::new(S2CPlay5::Respawn(s2c5::Respawn {
                dimension,
                difficulty: 2,
                game_mode: 0,
                level_type,
            })))
        } else {
            ToGame::Packet(S2CPlay::Respawn(s2c47::Respawn {
                dimension,
                difficulty: 2,
                game_mode: 0,
                level_type,
            }))
        });
    }

    /// A plugin message from the server.
    fn plugin(&self, channel: &str, data: &[u8]) {
        let (channel, data) = (channel.to_owned(), data.to_vec());
        self.feed(if self.is_old() {
            ToGame::PacketV5(Box::new(S2CPlay5::PluginMessage(s2c5::PluginMessage {
                channel,
                data,
            })))
        } else {
            ToGame::Packet(S2CPlay::PluginMessage(s2c47::PluginMessage {
                channel,
                data,
            }))
        });
    }

    fn server(&self, message: &ServerMessage) {
        self.plugin(CHANNEL, &message.encode());
    }

    /// Apply what arrived, as a frame and then a tick do.
    fn apply(&mut self) {
        self.client.poll_in_place();
        self.client.drain_v5_before_world(&mut self.camera);
    }

    /// One frame with one tick, as the shell runs it. Everything that was sent since the last one.
    fn tick(&mut self) -> Vec<ToNet> {
        self.client.voice_shell_frame(&self.input);
        ShellApp::before_ticks(&mut self.client, &mut self.camera);
        for _ in 0..ShellApp::world_tick_boundary(&mut self.client) {
            self.ticks += 1;
            ShellApp::tick(
                &mut self.client,
                &mut TickCtx {
                    input: &mut self.input,
                    settings: &mut self.settings,
                    camera: &mut self.camera,
                    tick: self.ticks,
                },
            );
        }
        std::iter::from_fn(|| self.to_net.try_recv().ok()).collect()
    }

    /// Switch the mod, for a player who agreed to be heard and talks with the key.
    fn switch(&mut self, on: bool) {
        self.client.mods.settings.set_enabled(options::ID, on);
        self.client.voice.kept.set_agreed(true);
        self.talk_with(options::PUSH_TO_TALK);
    }

    fn talk_with(&mut self, choice: usize) {
        self.client.mods.settings.set_value(
            options::ID,
            options::ACTIVATION,
            OptionValue::Choice(choice),
        );
    }

    fn talks_with(&self) -> usize {
        self.client
            .mods
            .settings
            .choice(options::ID, options::ACTIVATION)
    }

    fn set_key(&mut self, option: &str, lwjgl: i32) {
        self.client
            .mods
            .settings
            .set_value(options::ID, option, OptionValue::Key(lwjgl));
    }

    fn key(&mut self, code: KeyCode, down: bool) {
        self.input.on_key(code, down, false);
    }

    /// Press and let go, a frame each.
    fn press(&mut self, code: KeyCode) {
        self.key(code, true);
        self.client.voice_shell_frame(&self.input);
        self.key(code, false);
        self.client.voice_shell_frame(&self.input);
    }

    /// The lines in the chat that mention voice chat.
    fn mentions(&self) -> usize {
        self.client
            .chat
            .lines()
            .iter()
            .filter(|line| mc_ui::font::strip_formatting(&line.text).contains("voice chat"))
            .count()
    }

    /// Taking part in a server's voice chat, with nothing left on the wire.
    fn connected(version: GameVersion) -> Option<Rig> {
        let mut rig = Rig::new(version)?;
        rig.switch(true);
        rig.plugin(REGISTER, ANNOUNCEMENT);
        rig.tick();
        rig.server(&welcome());
        rig.tick();
        assert!(rig.client.voice.is_connected(), "{version:?}");
        Some(rig)
    }
}

/// The plugin messages that are the voice chat's: its channel's, and a `REGISTER` that names it.
fn voice_messages(sent: &[ToNet]) -> Vec<(&str, &[u8])> {
    sent.iter()
        .filter_map(|message| match message {
            ToNet::Send(C2SPlay::PluginMessage(c2s::PluginMessage { channel, data })) => {
                Some((channel.as_str(), data.as_slice()))
            }
            ToNet::SendV5(C2SPlay5::PluginMessage(message)) => {
                Some((message.channel.as_str(), message.data.as_slice()))
            }
            _ => None,
        })
        .filter(|(channel, _)| [REGISTER, UNREGISTER, CHANNEL].contains(channel))
        .collect()
}

/// The messages on the voice chat's own channel.
fn said(sent: &[ToNet]) -> Vec<ClientMessage> {
    voice_messages(sent)
        .into_iter()
        .filter(|(channel, _)| *channel == CHANNEL)
        .map(|(_, data)| ClientMessage::decode(data).expect("decodes"))
        .collect()
}

/// Where the server never announces the voice chat, the client sends exactly what it sends
/// without the mod: over joins, respawns, other plugins' messages, keys and a change of windows.
#[test]
fn a_server_without_voice_chat_gets_the_same_packets_as_without_the_mod() {
    for version in BOTH {
        let mut runs = Vec::new();
        for on in [false, true] {
            let Some(mut rig) = Rig::new(version) else {
                return;
            };
            rig.switch(on);
            let mut sent = rig.tick();
            rig.plugin(REGISTER, b"OTHER|A\0Another\0aero:voices");
            rig.plugin("MC|Brand", b"\x06Server");
            rig.plugin("aero:voices", &[1, 2, 3]);
            sent.extend(rig.tick());
            rig.key(KeyCode::KeyV, true);
            for dimension in [-1, 0] {
                rig.respawn(dimension);
                sent.extend(rig.tick());
            }
            rig.key(KeyCode::KeyV, false);
            rig.client.voice_focus_changed(false);
            sent.extend(rig.tick());
            rig.client.voice_focus_changed(true);
            rig.plugin(UNREGISTER, b"OTHER|A");
            sent.extend(rig.tick());
            assert_eq!(voice_messages(&sent), [], "{version:?}, mod on: {on}");
            assert!(!rig.client.voice.chat.offered());
            assert_eq!(rig.mentions(), 0);
            runs.push(format!("{sent:?}"));
        }
        assert_eq!(runs[0], runs[1], "{version:?}");
    }
}

/// With the mod off a server with voice chat gets the packets of one without it.
#[test]
fn with_the_mod_off_the_server_gets_nothing() {
    for version in BOTH {
        let mut runs = Vec::new();
        for announced in [false, true] {
            let Some(mut rig) = Rig::new(version) else {
                return;
            };
            rig.switch(false);
            if announced {
                rig.plugin(REGISTER, ANNOUNCEMENT);
                rig.server(&ServerMessage::Ready);
            }
            rig.key(KeyCode::KeyV, true);
            let sent: Vec<ToNet> = (0..4).flat_map(|_| rig.tick()).collect();
            assert_eq!(voice_messages(&sent), [], "{version:?}");
            assert_eq!(rig.client.voice.chat.offered(), announced, "{version:?}");
            assert_eq!(rig.client.voice.said, Talk::default(), "{version:?}");
            runs.push(format!("{sent:?}"));
        }
        assert_eq!(runs[0], runs[1], "{version:?}");
    }
}

/// The announcement is answered at once: `REGISTER`, then HELLO, each of them once.
#[test]
fn the_announcement_is_answered_with_register_and_hello() {
    for version in BOTH {
        let Some(mut rig) = Rig::new(version) else {
            return;
        };
        rig.switch(true);
        assert_eq!(voice_messages(&rig.tick()), []);
        rig.plugin(REGISTER, ANNOUNCEMENT);
        let sent = rig.tick();
        let messages = voice_messages(&sent);
        assert_eq!(messages.len(), 2, "{version:?}: {messages:?}");
        assert_eq!(messages[0], (REGISTER, CHANNEL.as_bytes()), "{version:?}");
        assert_eq!(
            said(&sent),
            [ClientMessage::Hello {
                lowest: 1,
                highest: 1,
                state: State(0),
                // No address in this test, so no UDP either.
                capabilities: 0,
            }],
            "{version:?}"
        );
        assert_eq!(*rig.client.voice.chat.status(), Status::Joining);
        assert_eq!(voice_messages(&rig.tick()), [], "{version:?}: once");
        rig.server(&welcome());
        rig.tick();
        assert!(rig.client.voice.is_connected(), "{version:?}");
        assert_eq!(rig.mentions(), 0, "{version:?}: it is on, nothing to say");
        // Another server, or the same one again: from the start.
        rig.join();
        assert_eq!(voice_messages(&rig.tick()), [], "{version:?}");
        assert!(!rig.client.voice.is_connected(), "{version:?}");
        rig.plugin(REGISTER, ANNOUNCEMENT);
        assert_eq!(voice_messages(&rig.tick()).len(), 2, "{version:?}");
    }
}

/// Switched on for the first time, the player only listens. Nobody is heard before they agreed
/// to it, whatever the settings say.
#[test]
fn the_player_listens_until_they_choose_to_talk_and_agree() {
    let Some(mut rig) = Rig::new(GameVersion::V1_8_9) else {
        return;
    };
    rig.client.mods.settings.set_enabled(options::ID, true);
    rig.plugin(REGISTER, ANNOUNCEMENT);
    assert_eq!(voice_messages(&rig.tick()).len(), 2, "it takes part");
    rig.server(&welcome());
    let sent = rig.tick();
    let muted = ClientMessage::State(State(State::MUTED));
    assert!(said(&sent).iter().all(|message| *message == muted));
    let listens = |rig: &Rig| rig.client.voice.only_listens() && rig.client.voice.chat.is_muted();
    assert!(listens(&rig) && !rig.client.voice.must_ask());
    // The key to talk says how to change that.
    assert!(!rig.client.voice.wants_to_talk());
    rig.press(KeyCode::KeyV);
    assert!(rig.client.voice.wants_to_talk());
    assert!(matches!(rig.client.ui, Ui::InGame));
    // They choose the key, but have not agreed yet: the key asks them.
    rig.talk_with(options::PUSH_TO_TALK);
    rig.tick();
    assert!(listens(&rig) && rig.client.voice.must_ask());
    rig.press(KeyCode::KeyV);
    assert!(matches!(rig.client.ui, Ui::ModMenu(_)), "the question");
    rig.client.ui = Ui::InGame;
    rig.client.voice.kept.set_agreed(true);
    assert_eq!(said(&rig.tick()), [ClientMessage::State(State(0))]);
    assert!(!listens(&rig) && !rig.client.voice.must_ask());
    // And back to listening.
    rig.talk_with(options::MUTED);
    assert_eq!(said(&rig.tick()), [muted]);
    assert!(listens(&rig));
}

/// Somebody who only listens switches their microphone on: they talk with the key from then on.
#[test]
fn unmuting_a_listener_chooses_the_key() {
    const M: i32 = 50;
    let Some(mut rig) = Rig::connected(GameVersion::V1_8_9) else {
        return;
    };
    rig.set_key(options::KEY_MUTE, M);
    for agreed in [true, false] {
        rig.client.voice.kept.set_agreed(agreed);
        rig.talk_with(options::MUTED);
        rig.tick();
        assert!(rig.client.voice.chat.is_muted());
        rig.press(KeyCode::KeyM);
        assert_eq!(rig.talks_with(), options::PUSH_TO_TALK);
        assert_eq!(rig.client.voice.chat.is_muted(), !agreed);
        let asked = matches!(rig.client.ui, Ui::ModMenu(_));
        assert_eq!(asked, !agreed, "only who never agreed is asked");
    }
}

/// The toggle key: a press switches the microphone on, the next one off. It stays on in another
/// world of the server, not behind other windows, and never for the next server.
#[test]
fn the_toggle_key_switches_the_microphone_on_and_off() {
    for version in BOTH {
        let Some(mut rig) = Rig::connected(version) else {
            return;
        };
        rig.talk_with(options::TOGGLE_KEY);
        rig.tick();
        let open = |rig: &Rig| rig.client.voice.said.open;
        assert!(!open(&rig) && !rig.client.voice.only_listens());
        rig.key(KeyCode::KeyV, true);
        rig.tick();
        let on = Talk {
            open: true,
            nearby: true,
            ..Talk::default()
        };
        assert_eq!(rig.client.voice.said, on, "{version:?}");
        rig.key(KeyCode::KeyV, false);
        rig.tick();
        assert!(open(&rig), "{version:?}: without holding it");
        // Typing is no press, and does not switch it off.
        rig.client.open_chat("");
        rig.press(KeyCode::KeyV);
        assert!(open(&rig), "{version:?}: typing");
        rig.client.ui = Ui::InGame;
        rig.tick();
        rig.client.voice_focus_changed(false);
        assert!(!open(&rig), "{version:?}: another window is in front");
        rig.client.voice_focus_changed(true);
        rig.tick();
        assert!(open(&rig), "{version:?}: back again");
        rig.press(KeyCode::KeyV);
        assert!(!open(&rig), "{version:?}: the second press");
        // A muted microphone: the press switches it on.
        rig.client.voice_set_muted(true);
        rig.press(KeyCode::KeyV);
        assert!(open(&rig) && !rig.client.voice.chat.is_muted());
        rig.press(KeyCode::KeyV);
        rig.press(KeyCode::KeyV);
        assert!(open(&rig));
        // Another way to talk, and another server.
        rig.talk_with(options::PUSH_TO_TALK);
        rig.tick();
        rig.talk_with(options::TOGGLE_KEY);
        rig.tick();
        assert!(!open(&rig), "{version:?}");
        rig.press(KeyCode::KeyV);
        assert!(open(&rig));
        rig.client.voice_disconnect();
        assert!(!rig.client.voice.open, "{version:?}: left");
    }
}

#[test]
fn switching_it_off_says_goodbye_and_on_again_hello() {
    for version in BOTH {
        let Some(mut rig) = Rig::connected(version) else {
            return;
        };
        rig.switch(false);
        let sent = rig.tick();
        assert_eq!(said(&sent), [ClientMessage::Bye], "{version:?}");
        assert_eq!(voice_messages(&rig.tick()), [], "{version:?}");
        rig.switch(true);
        let sent = rig.tick();
        assert_eq!(voice_messages(&sent).len(), 1, "{version:?}: registered");
        assert!(
            matches!(said(&sent)[..], [ClientMessage::Hello { .. }]),
            "{version:?}"
        );
    }
}

/// The player hears no more of it on this server, and the game goes on. The next server has the
/// voice chat again, with everything the player had set.
#[test]
fn a_bug_is_the_end_of_the_voice_chat_and_not_of_the_game() {
    for version in BOTH {
        let Some(mut rig) = Rig::connected(version) else {
            return;
        };
        rig.client.voice_set_muted(true);
        rig.key(KeyCode::KeyV, true);
        rig.tick();
        rig.client.voice_guarded(|_| panic!("a bug"));
        assert_eq!(said(&rig.tick()), [ClientMessage::Bye], "{version:?}");
        assert!(!rig.client.voice.is_connected(), "{version:?}");
        // The HUD says what happened, and so does the Voice screen.
        let words = words::status(&Status::Failed);
        rig.client.voice_fill_hud();
        let hud = &rig.client.mods.hud_data.voice;
        assert!(hud.talking.is_empty());
        let shown = hud.microphone.as_ref().map(|own| own.text.as_str());
        assert_eq!(shown, Some(words), "{version:?}");
        assert_eq!(rig.client.voice.menu_view().status, words);
        // What this server still sends changes nothing.
        rig.plugin(REGISTER, ANNOUNCEMENT);
        rig.server(&welcome());
        assert_eq!(voice_messages(&rig.tick()), [], "{version:?}");
        rig.client.voice_listener_frame(&Camera::default());
        assert!(!rig.client.voice.is_connected() && !rig.client.voice.said.pressed);
        rig.join();
        rig.plugin(REGISTER, ANNOUNCEMENT);
        assert_eq!(voice_messages(&rig.tick()).len(), 2, "{version:?}");
        rig.server(&welcome());
        rig.tick();
        assert!(rig.client.voice.is_connected(), "{version:?}");
        assert!(rig.client.voice.chat.is_muted(), "{version:?}: still");
        rig.press(KeyCode::KeyV);
        rig.key(KeyCode::KeyV, true);
        rig.tick();
        assert!(rig.client.voice.said.pressed, "{version:?}");
    }
}

/// However often a voice chat starts and ends, the log gets a few lines about it.
#[test]
fn a_restless_server_does_not_fill_the_log() {
    #[derive(Clone, Default)]
    struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("the log").extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let Some(mut rig) = Rig::connected(GameVersion::V1_8_9) else {
        return;
    };
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        for _ in 0..100 {
            for _ in 0..5 {
                rig.server(&ServerMessage::Bye {
                    reason: ByeReason::Stopped,
                    text: String::new(),
                });
                rig.server(&ServerMessage::Ready);
                rig.server(&welcome());
            }
            // The same goes after another join.
            rig.join();
            rig.plugin(REGISTER, ANNOUNCEMENT);
            rig.server(&welcome());
            rig.tick();
        }
    });
    assert!(rig.client.voice.is_connected(), "it still follows");
    let text = String::from_utf8(log.0.lock().expect("the log").clone()).expect("text");
    let lines = text
        .lines()
        .filter(|line| line.contains("voice chat:"))
        .count();
    let most = MOST_LINES as usize;
    assert!((2..=most + 10).contains(&lines), "{lines} lines");
}

/// Lines that nobody wrote for a while may be written later, but never more than so many at once.
#[test]
fn the_log_has_room_again_later() {
    let start = Instant::now();
    let mut log = LogLines::new(start);
    let mut written = |now: Instant| (0..1000).filter(|_| log.allow(now)).count();
    let most = MOST_LINES as usize;
    assert_eq!(written(start), most);
    assert_eq!(written(start + NEXT_LINE / 2), 0);
    assert_eq!(written(start + NEXT_LINE), 1);
    assert_eq!(written(start + NEXT_LINE * 4), 3);
    assert_eq!(written(start + NEXT_LINE * 100_000), most);
}

/// Behind a proxy a respawn may be another server: silence until this one says something.
#[test]
fn after_a_respawn_it_is_silent_until_the_server_speaks() {
    for version in BOTH {
        let Some(mut rig) = Rig::connected(version) else {
            return;
        };
        rig.respawn(-1);
        rig.client.voice_set_muted(true);
        assert_eq!(voice_messages(&rig.tick()), [], "{version:?}");
        assert_eq!(voice_messages(&rig.tick()), [], "{version:?}");
        rig.server(&ServerMessage::Players(ListChange::Replace(Vec::new())));
        assert_eq!(
            said(&rig.tick()),
            [ClientMessage::State(State(State::MUTED))],
            "{version:?}"
        );
    }
}

/// A replay and a capture can hold a server's announcement; nobody is asked or told anything.
#[test]
fn a_replay_never_reaches_it() {
    for version in BOTH {
        let Some(mut rig) = Rig::new(version) else {
            return;
        };
        for on in [false, true] {
            rig.switch(on);
            let mut session =
                Session::with_version(NetHandle::driven(), JoinSettings::default(), version);
            // The packets themselves are the rig's; only the connection is another kind.
            let live = std::mem::replace(rig.client.session.as_mut().expect("a session"), {
                session.state_mut().world = mc_render::terrain::fixture::blank_world(1);
                session
            });
            for event in [
                ClientEvent::PluginMessage {
                    channel: REGISTER.to_owned(),
                    data: ANNOUNCEMENT.to_vec(),
                },
                ClientEvent::PluginMessage {
                    channel: CHANNEL.to_owned(),
                    data: ServerMessage::Ready.encode(),
                },
            ] {
                rig.client.react(&event);
            }
            assert!(!rig.client.voice.chat.offered(), "{version:?}, on: {on}");
            rig.client.session = Some(live);
            assert_eq!(rig.mentions(), 0, "{version:?}, on: {on}");
        }
        // The capture's flag alone is enough.
        rig.client.config.replay = Some("a.mccap".into());
        rig.plugin(REGISTER, ANNOUNCEMENT);
        assert_eq!(voice_messages(&rig.tick()), [], "{version:?}");
        assert!(!rig.client.voice.chat.offered(), "{version:?}");
    }
}

/// One line per server while it is off, none once the player switched that off, and the line
/// names the key that opens the menu.
#[test]
fn a_server_with_voice_chat_is_mentioned_once() {
    let Some(mut rig) = Rig::new(GameVersion::V1_8_9) else {
        return;
    };
    let announce = |rig: &mut Rig, server: &str| {
        rig.client.current_server_address = Some(server.to_owned());
        rig.join();
        rig.plugin(REGISTER, ANNOUNCEMENT);
        rig.tick();
        rig.mentions()
    };
    assert_eq!(announce(&mut rig, "one.example"), 1);
    assert_eq!(announce(&mut rig, "one.example"), 1, "again: not twice");
    assert_eq!(announce(&mut rig, "two.example"), 2);
    let menu_key = key_name(rig.client.mods.settings.menu_key());
    assert!(rig
        .client
        .chat
        .lines()
        .iter()
        .any(|line| mc_ui::font::strip_formatting(&line.text).contains(&menu_key)));
    rig.client
        .mods
        .settings
        .set_value(options::ID, options::NOTICES, OptionValue::Bool(false));
    assert_eq!(announce(&mut rig, "three.example"), 2, "switched off");
    rig.switch(true);
    assert_eq!(announce(&mut rig, "four.example"), 2, "nothing to say");
}

/// Push to talk works in the game and in an inventory, not while the player types.
#[test]
fn the_key_talks_in_the_game_and_never_while_typing() {
    for version in BOTH {
        let Some(mut rig) = Rig::connected(version) else {
            return;
        };
        rig.tick();
        assert!(!rig.client.voice.said.pressed);
        rig.key(KeyCode::KeyV, true);
        rig.tick();
        assert_eq!(
            rig.client.voice.said,
            Talk {
                pressed: true,
                open: false,
                whisper: false,
                nearby: true,
                group: None,
            },
            "{version:?}"
        );
        rig.client.open_chat("");
        rig.tick();
        assert!(!rig.client.voice.said.pressed, "{version:?}: typing");
        rig.client.ui = Ui::InGame;
        rig.tick();
        assert!(!rig.client.voice.said.pressed, "{version:?}: still typed");
        rig.key(KeyCode::KeyV, false);
        rig.tick();
        rig.key(KeyCode::KeyV, true);
        rig.tick();
        assert!(rig.client.voice.said.pressed, "{version:?}: a new press");
    }
}

/// In the background nothing is said at all, with voice activation neither: the voice chat gets
/// nobody to talk to.
#[test]
fn nothing_is_said_in_the_background() {
    let Some(mut rig) = Rig::connected(GameVersion::V1_8_9) else {
        return;
    };
    rig.client.mods.settings.set_value(
        options::ID,
        options::ACTIVATION,
        OptionValue::Choice(options::VOICE_ACTIVATION),
    );
    rig.tick();
    assert!(rig.client.voice.said.nearby, "whoever is near hears it");
    rig.client.voice_focus_changed(false);
    assert_eq!(rig.client.voice.said, Talk::default(), "at once");
    rig.key(KeyCode::KeyV, true);
    rig.tick();
    assert_eq!(rig.client.voice.said, Talk::default());
    rig.client.voice_focus_changed(true);
    rig.tick();
    assert!(rig.client.voice.said.nearby);
}

/// Mute and "mute everyone" work while the voice chat runs, tell the server, and are kept.
#[test]
fn mute_and_mute_everyone_tell_the_server_and_are_kept() {
    const M: i32 = 50;
    const N: i32 = 49;
    let Some(mut rig) = Rig::new(GameVersion::V1_8_9) else {
        return;
    };
    rig.switch(true);
    rig.set_key(options::KEY_MUTE, M);
    rig.set_key(options::KEY_DEAFEN, N);
    rig.tick();
    rig.press(KeyCode::KeyM);
    assert!(!rig.client.voice.kept.muted(), "no voice chat, no key");
    rig.plugin(REGISTER, ANNOUNCEMENT);
    rig.tick();
    rig.server(&welcome());
    rig.tick();
    let state = |bits: u8| [ClientMessage::State(State(bits))];
    rig.press(KeyCode::KeyM);
    assert!(rig.client.voice.kept.muted() && rig.client.voice.chat.is_muted());
    assert_eq!(said(&rig.tick()), state(State::MUTED));
    rig.press(KeyCode::KeyM);
    assert!(!rig.client.voice.kept.muted());
    assert_eq!(said(&rig.tick()), state(0));
    rig.press(KeyCode::KeyN);
    assert!(rig.client.voice.kept.deafened() && !rig.client.voice.kept.muted());
    assert_eq!(said(&rig.tick()), state(State::MUTED | State::DEAFENED));
    // The microphone's key while everybody is muted: both on again.
    rig.press(KeyCode::KeyM);
    assert!(!rig.client.voice.kept.deafened() && !rig.client.voice.kept.muted());
    assert_eq!(said(&rig.tick()), state(0));
    rig.press(KeyCode::KeyN);
    rig.client.voice_shutdown();
    let next = VoiceState::new(&rig.client.config.game_dir);
    assert!(next.kept.deafened() && next.kept.agreed());
}

/// The group the player talks to follows their groups, and the keys narrow it down.
#[test]
fn the_players_group_is_talked_to() {
    const G: i32 = 34;
    let Some(mut rig) = Rig::connected(GameVersion::V1_8_9) else {
        return;
    };
    rig.set_key(options::KEY_GROUP, G);
    rig.server(&ServerMessage::Groups(ListChange::Replace(vec![
        group(3, true, true),
        group(4, false, true),
    ])));
    rig.tick();
    rig.tick();
    assert_eq!(rig.client.voice.said.group, Some(4), "their own one");
    assert!(rig.client.voice.said.nearby);
    rig.key(KeyCode::KeyG, true);
    rig.tick();
    assert_eq!(
        rig.client.voice.said,
        Talk {
            pressed: true,
            open: false,
            whisper: false,
            nearby: false,
            group: Some(4),
        }
    );
    rig.key(KeyCode::KeyG, false);
    rig.server(&ServerMessage::Groups(ListChange::Remove(vec![4])));
    rig.tick();
    rig.tick();
    assert_eq!(rig.client.voice.said.group, Some(3));
    // Gone with the server.
    rig.client.voice_disconnect();
    assert_eq!(rig.client.voice.group.chosen(), None);
}

/// Requests about groups go out with the next tick.
#[test]
fn a_new_group_is_asked_for_with_the_next_tick() {
    let Some(mut rig) = Rig::connected(GameVersion::V1_7_10) else {
        return;
    };
    let options = GroupOptions {
        open: true,
        password: true,
        closed_circle: false,
    };
    rig.client
        .voice
        .chat
        .create_group("Builders", options, "secret")
        .expect("allowed");
    let sent = rig.tick();
    assert!(
        matches!(
            &said(&sent)[..],
            [ClientMessage::GroupCreate { name, password, .. }]
                if name == "Builders" && password == "secret"
        ),
        "a group, with its password"
    );
}

/// Every setting arrives where it belongs.
#[test]
fn the_settings_reach_the_voice_chat() {
    let id = options::ID;
    let mut settings = ModSettings::new();
    let mut first = Settings::default();
    first.microphone.activation = Activation::Muted;
    assert_eq!(
        Setup::read(&settings, true, None).voice,
        first,
        "the mod's defaults are the voice chat's, but off, and the player only listens"
    );
    let mut with = |choice, agreed| {
        let choice = OptionValue::Choice(choice);
        settings.set_value(id, options::ACTIVATION, choice);
        let setup = Setup::read(&settings, agreed, None);
        (setup.talk_with, setup.voice.microphone.activation)
    };
    for (choice, talk_with, activation) in [
        (options::PUSH_TO_TALK, TalkWith::Key, Activation::PushToTalk),
        (
            options::VOICE_ACTIVATION,
            TalkWith::Voice,
            Activation::Voice,
        ),
        (options::MUTED, TalkWith::Nothing, Activation::Muted),
        (
            options::TOGGLE_KEY,
            TalkWith::Toggle,
            Activation::PushToTalk,
        ),
    ] {
        assert_eq!(with(choice, true), (talk_with, activation));
        assert_eq!(with(choice, false), (talk_with, Activation::Muted));
    }
    settings.set_enabled(id, true);
    assert!(Setup::read(&settings, false, None).voice.enabled);
    assert!(Setup::read(&settings, true, None).voice.enabled);

    let float = OptionValue::Float;
    let off = OptionValue::Bool(false);
    for (option, value) in [
        (
            options::ACTIVATION,
            OptionValue::Choice(options::VOICE_ACTIVATION),
        ),
        (options::THRESHOLD, float(-30.0)),
        (options::HOLD, float(1.0)),
        (
            options::TALK_TO,
            OptionValue::Choice(options::TALK_TO_GROUP),
        ),
        (options::MICROPHONE_VOLUME, float(150.0)),
        (options::AUTO_VOLUME, off.clone()),
        (options::NOISE_SUPPRESSION, off.clone()),
        (options::VOLUME, float(80.0)),
        (options::NEARBY_VOLUME, float(60.0)),
        (options::GROUP_VOLUME, float(120.0)),
        (options::ANNOUNCEMENT_VOLUME, float(40.0)),
        (options::EVEN_OUT, off.clone()),
        (options::ECHO_STRENGTH, float(50.0)),
        (
            options::MUFFLING,
            OptionValue::Choice(options::MUFFLING_OFF),
        ),
        (options::DIRECTION, off.clone()),
        (options::NOTICES, off),
        (
            options::INPUT_DEVICE,
            OptionValue::Text("Desk microphone".into()),
        ),
    ] {
        assert!(settings.set_value(id, option, value), "{option} changed");
    }
    let setup = Setup::read(&settings, true, Some("Speakers"));
    assert_eq!(
        setup.voice,
        Settings {
            enabled: true,
            microphone: MicrophoneSettings {
                device: "Desk microphone".to_owned(),
                activation: Activation::Voice,
                threshold_db: -30.0,
                hold_ms: 1000,
                volume: 1.5,
                auto_volume: false,
                noise_suppression: false,
                ..MicrophoneSettings::default()
            },
            sound: SoundSettings {
                device: "Speakers".to_owned(),
                volume: 0.8,
                nearby: 0.6,
                groups: 1.2,
                announcements: 0.4,
                even_out: false,
                echo: 0.5,
                muffling: false,
                direction: false,
            },
        }
    );
    assert_eq!(setup.talk_to, TalkTo::Group);
    assert!(!setup.notices);
    assert!(setup.game_echo.is_none() && !setup.game_walls);

    // The game's own sounds too, as strong as the voices' echo.
    for (option, all) in [
        (options::ECHO, options::ECHO_ALL),
        (options::MUFFLING, options::MUFFLING_ALL),
    ] {
        settings.set_value(id, option, OptionValue::Choice(all));
    }
    let both = Setup::read(&settings, true, None);
    assert_eq!((both.game_echo, both.game_walls), (Some(0.5), true));
    assert_eq!(both.voice.sound.echo, 0.5);
    assert!(both.voice.sound.muffling);

    // Off is no echo, and a device of their own keeps voices apart from the game.
    settings.set_value(id, options::ECHO, OptionValue::Choice(options::ECHO_OFF));
    settings.set_value(
        id,
        options::OUTPUT_DEVICE,
        OptionValue::Text("Headset".into()),
    );
    let sound = Setup::read(&settings, true, Some("Speakers")).voice.sound;
    assert_eq!(sound.device, "Headset");
    assert!(sound.echo.abs() < f32::EPSILON);
}

/// F3 says how the voice chat stands, and nothing at all where there is none.
#[test]
fn the_f3_line_follows_the_voice_chat() {
    for version in BOTH {
        let Some(mut rig) = Rig::new(version) else {
            return;
        };
        let line = |rig: &Rig| rig.client.voice.debug_line();
        rig.plugin(REGISTER, ANNOUNCEMENT);
        rig.tick();
        assert_eq!(line(&rig), None, "{version:?}: off");
        rig.switch(true);
        rig.tick();
        assert_eq!(line(&rig).as_deref(), Some("Voice: connecting"));
        rig.server(&welcome());
        rig.tick();
        let connected = line(&rig).expect("a line");
        assert!(
            ["Voice: no connection", "Voice: game connection"]
                .iter()
                .any(|start| connected.starts_with(start)),
            "{version:?}: {connected}"
        );
        rig.server(&ServerMessage::Bye {
            reason: mc_voice::ByeReason::Removed,
            text: "words of the server".to_owned(),
        });
        rig.tick();
        assert_eq!(line(&rig).as_deref(), Some("Voice: ended"), "{version:?}");
        rig.join();
        rig.tick();
        assert_eq!(line(&rig), None, "{version:?}: not announced yet");
    }
}

/// A unit test never opens a real device.
#[test]
fn tests_never_see_a_real_device() {
    assert!(matches!(devices(), Devices::Test(_)));
}
