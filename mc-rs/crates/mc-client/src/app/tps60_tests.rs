//! The 60 TPS mode through the real client (test only): the shell's world-tick boundary and its
//! sub-ticks, what runs only at the world tick, the setting, the F3 line, the swing's length and
//! the held dig's effects.
//!
//! A child of `driver`, so it can drive the shell's tick and read `Client`'s fields. Needs the
//! vanilla jar (the real assets); skips without it.

use super::*;
use crate::net::channel::NetHandle;
use crate::net::{ToGame, ToNet};
use crate::tps::wire::{self, AckMode, ClientMessage, FastEntitiesOp, ServerMessage};
use mc_physics::TickRate;
use mc_protocol::play::{c2s, s2c, C2SPlay, S2CPlay};
use mc_render::{ShellApp, TickCtx};

/// A joined client on a stone floor at (0.5, 64, 0.5).
struct Rig {
    client: Client,
    to_net: tokio::sync::mpsc::UnboundedReceiver<ToNet>,
    to_game: tokio::sync::mpsc::Sender<ToGame>,
    settings: GameSettings,
    input: InputState,
    camera: Camera,
    ticks: u64,
    _dir: tempfile::TempDir,
}

impl Rig {
    fn new() -> Option<Rig> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: crate::app::config::LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout");
            return None;
        }
        let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        let (handle, to_game, to_net) = NetHandle::new_pair();
        let mut session = Session::new(handle, client.join_settings());
        to_game
            .try_send(ToGame::Packet(S2CPlay::JoinGame(s2c::JoinGame {
                entity_id: 1,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 2,
                max_players: 20,
                level_type: "default".into(),
                reduced_debug_info: false,
            })))
            .expect("channel");
        session.poll(16);
        let mut world = mc_render::terrain::fixture::blank_world(1);
        for x in -3..=3 {
            for z in -3..=3 {
                mc_render::terrain::fixture::place(
                    &mut world,
                    BlockPos::new(x, 63, z),
                    "minecraft:stone",
                );
            }
        }
        session.state_mut().world = world;
        client.session = Some(session);
        client.ui = Ui::InGame;
        let settings = client.settings.clone();
        let mut rig = Rig {
            client,
            to_net,
            to_game,
            settings,
            input: InputState::new(),
            camera: Camera::default(),
            ticks: 0,
            _dir: dir,
        };
        rig.feed(S2CPlay::PlayerPositionLook(s2c::PlayerPositionLook {
            x: 0.5,
            y: 64.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
            flags: 0,
        }));
        for _ in 0..3 {
            rig.world_tick();
        }
        Some(rig)
    }

    fn feed(&mut self, packet: S2CPlay) {
        self.to_game
            .try_send(ToGame::Packet(packet))
            .expect("channel");
    }

    /// One frame holding one world tick, as the shell runs it: `before_ticks` (the packets),
    /// the world-tick boundary, then every sub-tick it asked for. Returns what was sent.
    fn world_tick(&mut self) -> Vec<C2SPlay> {
        ShellApp::before_ticks(&mut self.client, &mut self.camera);
        let sub_ticks = ShellApp::world_tick_boundary(&mut self.client);
        for _ in 0..sub_ticks {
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
        let mut sent = Vec::new();
        while let Ok(message) = self.to_net.try_recv() {
            if let ToNet::Send(packet) = message {
                sent.push(packet);
            }
        }
        sent
    }

    /// The server announces its channel, the client answers, the server's WELCOME arrives; the
    /// wire is drained.
    fn announced(mut self) -> Rig {
        self.feed(plugin(wire::REGISTER_CHANNEL, b"AERO|TPS".to_vec()));
        self.feed(server(&ServerMessage::Welcome {
            spec_version: wire::SPEC_VERSION,
            flags: wire::FLAG_FAST60,
        }));
        self.world_tick();
        self
    }

    /// At 60 Hz since ACK(1, 1); the wire is drained.
    fn fast(mut self) -> Rig {
        self.feed(server(&ServerMessage::Enter {
            epoch: 1,
            sub_ticks: wire::SUB_TICKS,
        }));
        self.world_tick();
        assert_eq!(self.client.tps_rate(), TickRate::Fast60);
        self
    }
}

fn plugin(channel: &str, data: Vec<u8>) -> S2CPlay {
    S2CPlay::PluginMessage(s2c::PluginMessage {
        channel: channel.to_owned(),
        data,
    })
}

fn server(message: &ServerMessage) -> S2CPlay {
    plugin(wire::CHANNEL, message.encode())
}

fn tps_messages(sent: &[C2SPlay]) -> Vec<ClientMessage> {
    sent.iter()
        .filter_map(|packet| match packet {
            C2SPlay::PluginMessage(c2s::PluginMessage { channel, data })
                if channel == wire::CHANNEL =>
            {
                ClientMessage::decode(data).expect("decodes")
            }
            _ => None,
        })
        .collect()
}

fn is_movement(packet: &C2SPlay) -> bool {
    matches!(
        packet,
        C2SPlay::Player(_)
            | C2SPlay::PlayerPosition(_)
            | C2SPlay::PlayerLook(_)
            | C2SPlay::PlayerPositionAndLook(_)
    )
}

fn moves(sent: &[C2SPlay]) -> usize {
    sent.iter().filter(|packet| is_movement(packet)).count()
}

#[test]
fn without_an_announcement_every_tick_is_a_world_tick() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    let before = rig.client.tick;
    for _ in 0..10 {
        let sent = rig.world_tick();
        assert_eq!(moves(&sent), 1);
        assert!(tps_messages(&sent).is_empty(), "{sent:?}");
    }
    assert_eq!(rig.client.tick, before + 10);
    assert_eq!(rig.ticks, 13, "one shell tick per world tick");
    assert_eq!(rig.client.tps_rate(), TickRate::Vanilla);
    assert_eq!(rig.client.first_person_swing_ticks(), 6);
}

#[test]
fn at_sixty_hertz_the_world_ticks_once_per_three_sub_ticks() {
    let Some(rig) = Rig::new() else {
        return;
    };
    let mut rig = rig.announced();
    rig.feed(server(&ServerMessage::Enter {
        epoch: 4,
        sub_ticks: wire::SUB_TICKS,
    }));
    let world_before = rig.client.tick;
    let shell_before = rig.ticks;
    let sent = rig.world_tick();
    // The ACK leads; then the three sub-ticks' movement packets.
    assert!(
        matches!(&sent[0], C2SPlay::PluginMessage(message) if message.channel == wire::CHANNEL),
        "{sent:?}"
    );
    assert_eq!(
        tps_messages(&sent),
        vec![ClientMessage::Ack {
            epoch: 4,
            mode: AckMode::Fast60
        }]
    );
    assert_eq!(moves(&sent), 3);
    assert_eq!(rig.ticks - shell_before, 3);
    assert_eq!(rig.client.tick, world_before + 1, "one world tick");
    assert_eq!(rig.client.controller.tick_rate(), TickRate::Fast60);
    assert_eq!(rig.client.first_person_swing_ticks(), 18);

    for _ in 0..9 {
        assert_eq!(moves(&rig.world_tick()), 3);
    }
    assert_eq!(rig.client.tick, world_before + 10);

    rig.feed(server(&ServerMessage::Exit { epoch: 5 }));
    let sent = rig.world_tick();
    assert_eq!(
        tps_messages(&sent),
        vec![ClientMessage::Ack {
            epoch: 5,
            mode: AckMode::Vanilla
        }]
    );
    assert_eq!(moves(&sent), 1);
    assert_eq!(rig.client.tps_rate(), TickRate::Vanilla);
    assert_eq!(rig.client.controller.tick_rate(), TickRate::Vanilla);
    assert_eq!(rig.client.first_person_swing_ticks(), 6);
}

/// The client says version 2 in HELLO and never checks the server's version: a version-1 server
/// that sends ENTER still gets the whole switch, ACK first.
#[test]
fn a_version_one_server_still_switches_this_client() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    rig.feed(plugin(wire::REGISTER_CHANNEL, b"AERO|TPS".to_vec()));
    let sent = rig.world_tick();
    let hello: Vec<&[u8]> = sent
        .iter()
        .filter_map(|packet| match packet {
            C2SPlay::PluginMessage(c2s::PluginMessage { channel, data })
                if channel == wire::CHANNEL =>
            {
                Some(data.as_slice())
            }
            _ => None,
        })
        .collect();
    assert_eq!(hello, [[0x01, 0x02, 0x01].as_slice()], "HELLO(2, FAST60)");
    rig.feed(server(&ServerMessage::Welcome {
        spec_version: 1,
        flags: wire::FLAG_FAST60,
    }));
    rig.world_tick();
    assert_eq!(
        rig.client.tps_debug_line().as_deref(),
        Some("60 TPS: capable")
    );
    rig.feed(server(&ServerMessage::Enter {
        epoch: 1,
        sub_ticks: wire::SUB_TICKS,
    }));
    let sent = rig.world_tick();
    assert_eq!(
        tps_messages(&sent),
        vec![ClientMessage::Ack {
            epoch: 1,
            mode: AckMode::Fast60
        }]
    );
    assert_eq!(moves(&sent), 3);
    assert_eq!(rig.client.tps_rate(), TickRate::Fast60);
}

#[test]
fn the_setting_goes_out_as_hello() {
    let Some(rig) = Rig::new() else {
        return;
    };
    let mut rig = rig;
    rig.feed(plugin(wire::REGISTER_CHANNEL, b"AERO|TPS".to_vec()));
    let sent = rig.world_tick();
    assert_eq!(
        tps_messages(&sent),
        vec![ClientMessage::Hello {
            spec_version: wire::SPEC_VERSION,
            flags: wire::FLAG_FAST60
        }],
        "on by default"
    );
    rig.client
        .mods
        .settings
        .set_enabled(super::tps60::SETTING_ID, false);
    let sent = rig.world_tick();
    assert_eq!(
        tps_messages(&sent),
        vec![ClientMessage::Hello {
            spec_version: wire::SPEC_VERSION,
            flags: 0
        }]
    );
    // Off: an ENTER is not taken, even after the server's WELCOME.
    rig.feed(server(&ServerMessage::Welcome {
        spec_version: wire::SPEC_VERSION,
        flags: wire::FLAG_FAST60,
    }));
    rig.feed(server(&ServerMessage::Enter {
        epoch: 1,
        sub_ticks: wire::SUB_TICKS,
    }));
    let sent = rig.world_tick();
    assert!(tps_messages(&sent).is_empty(), "{sent:?}");
    assert_eq!(rig.client.tps_rate(), TickRate::Vanilla);
}

#[test]
fn the_f3_line_follows_the_mode() {
    let Some(rig) = Rig::new() else {
        return;
    };
    let mut rig = rig;
    assert_eq!(rig.client.tps_debug_line().as_deref(), Some("60 TPS: off"));
    rig = rig.announced();
    rig.feed(server(&ServerMessage::Welcome {
        spec_version: wire::SPEC_VERSION,
        flags: wire::FLAG_FAST60,
    }));
    rig.world_tick();
    assert_eq!(
        rig.client.tps_debug_line().as_deref(),
        Some("60 TPS: capable")
    );
    let mut rig = rig.fast();
    assert_eq!(
        rig.client.tps_debug_line().as_deref(),
        Some("60 TPS: 60 Hz, 0 fast entities")
    );
    rig.feed(server(&ServerMessage::FastEntities {
        op: FastEntitiesOp::Replace,
        ids: vec![5, 6],
    }));
    rig.world_tick();
    assert_eq!(
        rig.client.tps_debug_line().as_deref(),
        Some("60 TPS: 60 Hz, 2 fast entities")
    );
    rig.feed(server(&ServerMessage::FastEntities {
        op: FastEntitiesOp::Replace,
        ids: vec![5],
    }));
    rig.world_tick();
    assert_eq!(
        rig.client.tps_debug_line().as_deref(),
        Some("60 TPS: 60 Hz, 1 fast entity")
    );
    rig.client.session = None;
    assert_eq!(rig.client.tps_debug_line(), None);
}

#[test]
fn a_held_digs_effects_keep_one_per_world_tick() {
    let Some(rig) = Rig::new() else {
        return;
    };
    let mut rig = rig;
    for _ in 0..3 {
        assert!(rig.client.tps_dig_effects_due(), "every time at 20 Hz");
    }
    let mut rig = rig.announced().fast();
    assert!(rig.client.tps_dig_effects_due());
    assert!(!rig.client.tps_dig_effects_due());
    assert!(!rig.client.tps_dig_effects_due());
    rig.world_tick();
    assert!(rig.client.tps_dig_effects_due(), "the next world tick");
    assert!(!rig.client.tps_dig_effects_due());
}

#[test]
fn the_partial_is_the_sub_ticks_only_at_sixty_hertz() {
    let Some(rig) = Rig::new() else {
        return;
    };
    let mut rig = rig;
    ShellApp::sub_tick_partial(&mut rig.client, 0.25);
    for partial in [0.0, 0.3, 0.999] {
        assert_eq!(rig.client.tps_partial(partial).to_bits(), partial.to_bits());
    }
    let mut rig = rig.announced().fast();
    ShellApp::sub_tick_partial(&mut rig.client, 0.25);
    assert_eq!(rig.client.tps_partial(0.9), 0.25);
}

#[test]
fn leaving_the_server_goes_back_to_twenty_hertz() {
    let Some(rig) = Rig::new() else {
        return;
    };
    let mut rig = rig.announced().fast();
    rig.client.session = None;
    assert_eq!(ShellApp::world_tick_boundary(&mut rig.client), 1);
    assert_eq!(rig.client.tps_rate(), TickRate::Vanilla);
    assert_eq!(rig.client.controller.tick_rate(), TickRate::Vanilla);
}

fn respawn(dimension: i32) -> S2CPlay {
    S2CPlay::Respawn(s2c::Respawn {
        dimension,
        difficulty: 2,
        game_mode: 0,
        level_type: "default".into(),
    })
}

/// A proxy that moves the player to another server without a JoinGame (a Respawn into another
/// dimension and one back): the clock runs one tick per world tick again from the next boundary,
/// and nothing goes out on the channel.
#[test]
fn a_proxy_switch_without_join_game_brings_the_clock_back_to_twenty_hertz() {
    let Some(rig) = Rig::new() else {
        return;
    };
    let mut rig = rig.announced().fast();
    rig.feed(respawn(-1));
    rig.feed(respawn(0));
    rig.feed(plugin("MC|Brand", b"\x07vanilla".to_vec()));
    for _ in 0..20 {
        let shell_before = rig.ticks;
        let sent = rig.world_tick();
        assert_eq!(rig.ticks - shell_before, 1, "one shell tick per world tick");
        assert!(tps_messages(&sent).is_empty(), "{sent:?}");
        assert!(moves(&sent) <= 1, "{sent:?}");
        assert_eq!(rig.client.tps_rate(), TickRate::Vanilla);
        assert_eq!(rig.client.controller.tick_rate(), TickRate::Vanilla);
    }
    assert_eq!(rig.client.first_person_swing_ticks(), 6);
}

/// A pause is a full return to 20 Hz for the whole client: the clock, the controller's rate and
/// counters (converted as an EXIT converts them), the replay hold, the partials, the hand's swing
/// length, the player and what goes out end where an EXIT at the same moment leaves them; only
/// the ACK differs.
#[test]
fn a_pause_leaves_the_client_where_an_exit_leaves_it() {
    let after = |exit_too: bool| -> Option<(String, Vec<C2SPlay>)> {
        let mut rig = Rig::new()?.announced().fast();
        // Counters in sub-ticks: a right-click repeat delay (12) and a missed swing's lock-out
        // (30).
        rig.client.controller.note_right_click();
        rig.client.controller.note_missed_swing(false);
        rig.feed(respawn(-1));
        if exit_too {
            rig.feed(server(&ServerMessage::Exit { epoch: 2 }));
        }
        let mut sent = rig.world_tick();
        sent.retain(|packet| {
            !matches!(
                tps_messages(std::slice::from_ref(packet)).as_slice(),
                [ClientMessage::Ack { .. }]
            )
        });
        ShellApp::sub_tick_partial(&mut rig.client, 0.25);
        let session = rig.client.session.as_ref().expect("a session");
        let state = format!(
            "{:?}\n{:?}\n{:?}\n{}\n{}\n{:?}\n{:?}\n{:?}",
            rig.client.tps,
            rig.client.controller,
            rig.client.tps_rate(),
            rig.client.tps_partial(0.6),
            rig.client.first_person_swing_ticks(),
            session.tps().mode(),
            session.tps().fast_entities(),
            session.predictor(),
        );
        Some((state, sent))
    };
    let Some(exited) = after(true) else {
        return;
    };
    // Converted at the boundary (12 sub-ticks = 4 ticks, 30 = 10), then one 20 Hz tick.
    for converted in [
        "right_click_delay: 3",
        "left_click_counter: 9",
        "rate: Vanilla",
    ] {
        assert!(exited.0.contains(converted), "{converted}: {}", exited.0);
    }
    assert_eq!(after(false).expect("the same assets"), exited);
}

/// The third-person visuals (the own label, capes, looks) frame by frame at both rates.
#[path = "tps60_visual_tests.rs"]
mod visual;

/// The held sword while its durability changes in the middle of a block-hit, at both rates.
#[path = "held_item_fix_tests.rs"]
mod held_item_fix;
