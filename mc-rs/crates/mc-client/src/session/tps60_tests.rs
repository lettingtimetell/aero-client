//! The 60 TPS mode through a real [`Session`]: what goes out on the wire, in which order, at
//! which rate. The client's loop is driven by hand as the shell drives it: the world-tick
//! boundary, then each sub-tick's begin, tick and end.

use mc_physics::state::MoveInput;
use mc_physics::TickRate;
use mc_protocol::play::{c2s, s2c, C2SPlay, S2CPlay};
use mc_protocol::Angle;
use tokio::sync::mpsc::{Sender, UnboundedReceiver};

use super::{JoinSettings, Session};
use crate::net::{NetHandle, ToGame, ToNet};
use crate::tps::wire::{self, AckMode, ClientMessage, FastEntitiesOp, ServerMessage};
use crate::tps::SubTick;

type Rig = (Session, Sender<ToGame>, UnboundedReceiver<ToNet>);

fn join_game() -> S2CPlay {
    S2CPlay::JoinGame(s2c::JoinGame {
        entity_id: 3,
        hardcore_mode: false,
        game_mode: 0,
        dimension: 0,
        difficulty: 2,
        max_players: 20,
        level_type: "default".into(),
        reduced_debug_info: false,
    })
}

fn teleport(x: f64, y: f64, z: f64) -> S2CPlay {
    S2CPlay::PlayerPositionLook(s2c::PlayerPositionLook {
        x,
        y,
        z,
        yaw: 0.0,
        pitch: 0.0,
        flags: 0,
    })
}

fn plugin(channel: &str, data: Vec<u8>) -> S2CPlay {
    S2CPlay::PluginMessage(s2c::PluginMessage {
        channel: channel.to_owned(),
        data,
    })
}

/// The server's join announcement of its channels.
fn announcement() -> S2CPlay {
    plugin(wire::REGISTER_CHANNEL, b"TEST|OTHER\0AERO|TPS".to_vec())
}

fn server(message: &ServerMessage) -> S2CPlay {
    plugin(wire::CHANNEL, message.encode())
}

/// The server's answer to HELLO, which comes before any ENTER.
fn welcome() -> S2CPlay {
    server(&ServerMessage::Welcome {
        spec_version: wire::SPEC_VERSION,
        flags: wire::FLAG_FAST60,
    })
}

fn enter(epoch: i32) -> S2CPlay {
    server(&ServerMessage::Enter {
        epoch,
        sub_ticks: wire::SUB_TICKS,
    })
}

fn exit(epoch: i32) -> S2CPlay {
    server(&ServerMessage::Exit { epoch })
}

fn feed(rig: &mut Rig, packet: S2CPlay) {
    rig.1.try_send(ToGame::Packet(packet)).expect("room");
    rig.0.poll(64);
}

/// A joined session whose player is simulated (the first tick after JoinGame skips it) and
/// whose join traffic has been taken off the wire. `enabled` is the player's setting.
fn playing(enabled: bool) -> Rig {
    let (handle, to_game, to_net) = NetHandle::new_pair();
    let mut rig = (
        Session::new(handle, JoinSettings::default()),
        to_game,
        to_net,
    );
    rig.0.set_tps_enabled(enabled);
    feed(&mut rig, join_game());
    feed(&mut rig, teleport(8.5, 70.0, 8.5));
    assert_eq!(rig.0.tick(&MoveInput::default()), None);
    assert!(rig.0.player_is_simulated());
    drain(&mut rig);
    rig
}

/// One world tick as the client runs it: the boundary, then every sub-tick.
fn world_tick(session: &mut Session) {
    session.tps_world_tick_boundary();
    let of = session.tps().mode().sub_ticks();
    for index in 0..of {
        sub_tick(session, SubTick { index, of });
    }
}

fn sub_tick(session: &mut Session, sub_tick: SubTick) -> Option<C2SPlay> {
    session.begin_tps_sub_tick(sub_tick);
    let packet = session.tick(&MoveInput::default());
    session.end_tps_sub_tick();
    packet
}

/// What went out, in order.
#[derive(Clone, Debug, PartialEq)]
enum Out {
    Move(C2SPlay),
    Tps(ClientMessage),
    Register(Vec<u8>),
    Other(C2SPlay),
}

fn drain(rig: &mut Rig) -> Vec<Out> {
    let mut sent = Vec::new();
    while let Ok(command) = rig.2.try_recv() {
        let ToNet::Send(packet) = command else {
            continue;
        };
        sent.push(match packet {
            C2SPlay::Player(_)
            | C2SPlay::PlayerPosition(_)
            | C2SPlay::PlayerLook(_)
            | C2SPlay::PlayerPositionAndLook(_) => Out::Move(packet),
            C2SPlay::PluginMessage(c2s::PluginMessage { channel, data })
                if channel == wire::CHANNEL =>
            {
                Out::Tps(
                    ClientMessage::decode(&data)
                        .expect("decodes")
                        .expect("a known kind"),
                )
            }
            C2SPlay::PluginMessage(c2s::PluginMessage { channel, data })
                if channel == wire::REGISTER_CHANNEL =>
            {
                Out::Register(data)
            }
            other => Out::Other(other),
        });
    }
    sent
}

fn moves(sent: &[Out]) -> usize {
    sent.iter()
        .filter(|out| matches!(out, Out::Move(_)))
        .count()
}

fn ack(epoch: i32, mode: AckMode) -> Out {
    Out::Tps(ClientMessage::Ack { epoch, mode })
}

fn hello(flags: i32) -> Out {
    Out::Tps(ClientMessage::Hello {
        spec_version: wire::SPEC_VERSION,
        flags,
    })
}

/// A session at 60 Hz since ACK(`epoch`, 1), with the wire drained.
fn fast(epoch: i32) -> Rig {
    let mut rig = playing(true);
    feed(&mut rig, announcement());
    feed(&mut rig, welcome());
    feed(&mut rig, enter(epoch));
    world_tick(&mut rig.0);
    assert_eq!(rig.0.tps().mode(), TickRate::Fast60);
    drain(&mut rig);
    rig
}

fn predictor_rate(session: &Session) -> TickRate {
    session.predictor().expect("a player").tick_rate()
}

#[test]
fn a_server_that_never_announces_the_channel_gets_only_vanillas_packets() {
    let mut rig = playing(true);
    // Not announced: an ENTER is not even read.
    feed(&mut rig, enter(1));
    for _ in 0..30 {
        world_tick(&mut rig.0);
    }
    let sent = drain(&mut rig);
    assert_eq!(moves(&sent), 30, "one movement packet per tick");
    assert!(
        sent.iter()
            .all(|out| !matches!(out, Out::Tps(_) | Out::Register(_))),
        "{sent:?}"
    );
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
    assert_eq!(predictor_rate(&rig.0), TickRate::Vanilla);
}

#[test]
fn the_announcement_is_answered_with_register_and_hello() {
    for (enabled, flags) in [(true, wire::FLAG_FAST60), (false, 0)] {
        let mut rig = playing(enabled);
        feed(&mut rig, announcement());
        assert_eq!(
            drain(&mut rig),
            vec![Out::Register(b"AERO|TPS".to_vec()), hello(flags)],
            "setting on: {enabled}"
        );
    }
}

#[test]
fn a_setting_change_sends_a_new_hello_only_after_the_announcement() {
    let mut rig = playing(true);
    rig.0.set_tps_enabled(false);
    assert_eq!(drain(&mut rig), vec![]);
    feed(&mut rig, announcement());
    assert_eq!(drain(&mut rig)[1], hello(0));
    rig.0.set_tps_enabled(true);
    assert_eq!(drain(&mut rig), vec![hello(wire::FLAG_FAST60)]);
    // Unchanged: nothing.
    rig.0.set_tps_enabled(true);
    assert_eq!(drain(&mut rig), vec![]);
}

#[test]
fn enter_waits_for_the_boundary_and_its_ack_leads_the_first_sub_tick_packet() {
    let mut rig = playing(true);
    feed(&mut rig, announcement());
    feed(&mut rig, welcome());
    feed(&mut rig, enter(7));
    let sent = drain(&mut rig);
    assert!(
        !sent
            .iter()
            .any(|out| matches!(out, Out::Tps(ClientMessage::Ack { .. }))),
        "nothing before the boundary: {sent:?}"
    );
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);

    world_tick(&mut rig.0);
    let sent = drain(&mut rig);
    assert_eq!(sent.len(), 4, "{sent:?}");
    assert_eq!(sent[0], ack(7, AckMode::Fast60));
    assert_eq!(moves(&sent[1..]), 3, "three sub-tick packets: {sent:?}");
    assert_eq!(rig.0.tps().mode(), TickRate::Fast60);
    assert_eq!(predictor_rate(&rig.0), TickRate::Fast60);

    // From here on: three movement packets per world tick, nothing else.
    for _ in 0..5 {
        world_tick(&mut rig.0);
    }
    let sent = drain(&mut rig);
    assert_eq!((sent.len(), moves(&sent)), (15, 15), "{sent:?}");
}

#[test]
fn an_enter_with_another_sub_tick_count_or_with_the_setting_off_is_ignored() {
    let mut rig = playing(true);
    feed(&mut rig, announcement());
    feed(&mut rig, welcome());
    feed(
        &mut rig,
        server(&ServerMessage::Enter {
            epoch: 2,
            sub_ticks: 4,
        }),
    );
    world_tick(&mut rig.0);
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);

    let mut rig = playing(false);
    feed(&mut rig, announcement());
    feed(&mut rig, welcome());
    feed(&mut rig, enter(3));
    world_tick(&mut rig.0);
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
    let sent = drain(&mut rig);
    assert_eq!(moves(&sent), 1, "one for the tick: {sent:?}");
    assert!(!sent
        .iter()
        .any(|out| matches!(out, Out::Tps(ClientMessage::Ack { .. }))));
}

#[test]
fn sync_follows_the_last_sub_tick_packet_of_every_twentieth_world_tick() {
    let mut rig = fast(5);
    // The first 60 Hz world tick ran inside `fast`: 19 more make 20.
    for _ in 0..19 {
        world_tick(&mut rig.0);
    }
    let sent = drain(&mut rig);
    assert_eq!(sent.len(), 57 + 1, "{sent:?}");
    assert_eq!(moves(&sent), 57);
    assert_eq!(
        sent.last(),
        Some(&Out::Tps(ClientMessage::Sync {
            epoch: 5,
            moves: 60
        }))
    );
    for _ in 0..20 {
        world_tick(&mut rig.0);
    }
    let sent = drain(&mut rig);
    assert_eq!(moves(&sent), 60);
    assert_eq!(
        sent.last(),
        Some(&Out::Tps(ClientMessage::Sync {
            epoch: 5,
            moves: 120
        }))
    );
    assert_eq!(
        sent.iter()
            .filter(|out| matches!(out, Out::Tps(ClientMessage::Sync { .. })))
            .count(),
        1
    );
}

#[test]
fn exit_acks_before_the_first_twenty_hertz_packet() {
    let mut rig = fast(7);
    feed(&mut rig, exit(8));
    assert_eq!(rig.0.tps().mode(), TickRate::Fast60, "until the boundary");
    world_tick(&mut rig.0);
    let sent = drain(&mut rig);
    assert_eq!(sent[0], ack(8, AckMode::Vanilla));
    assert_eq!((sent.len(), moves(&sent)), (2, 1), "{sent:?}");
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
    assert_eq!(predictor_rate(&rig.0), TickRate::Vanilla);
    for _ in 0..40 {
        world_tick(&mut rig.0);
    }
    let sent = drain(&mut rig);
    assert_eq!(
        (sent.len(), moves(&sent)),
        (40, 40),
        "no SYNC at 20 Hz: {sent:?}"
    );
}

#[test]
fn a_repeated_enter_or_a_stray_exit_is_only_acknowledged() {
    let mut rig = fast(4);
    feed(&mut rig, enter(5));
    world_tick(&mut rig.0);
    let sent = drain(&mut rig);
    assert_eq!(sent[0], ack(5, AckMode::Fast60));
    assert_eq!((sent.len(), moves(&sent)), (4, 3));

    let mut rig = playing(true);
    feed(&mut rig, announcement());
    drain(&mut rig);
    feed(&mut rig, exit(6));
    world_tick(&mut rig.0);
    let sent = drain(&mut rig);
    assert_eq!(sent[0], ack(6, AckMode::Vanilla));
    assert_eq!((sent.len(), moves(&sent)), (2, 1), "{sent:?}");
}

#[test]
fn an_exit_right_after_an_enter_is_answered_at_the_boundary_without_a_switch() {
    let mut rig = playing(true);
    feed(&mut rig, announcement());
    feed(&mut rig, welcome());
    drain(&mut rig);
    feed(&mut rig, enter(1));
    feed(&mut rig, exit(2));
    world_tick(&mut rig.0);
    let sent = drain(&mut rig);
    assert_eq!(sent[0], ack(2, AckMode::Vanilla));
    assert_eq!((sent.len(), moves(&sent)), (2, 1), "{sent:?}");
    assert_eq!(predictor_rate(&rig.0), TickRate::Vanilla);
}

#[test]
fn a_correction_at_sixty_hertz_is_confirmed_by_the_next_sub_tick_packet() {
    let mut rig = fast(3);
    sub_tick(&mut rig.0, SubTick { index: 0, of: 3 });
    drain(&mut rig);
    feed(&mut rig, teleport(100.5, 90.0, -40.5));
    assert_eq!(moves(&drain(&mut rig)), 0, "no immediate C06 at 60 Hz");

    let packet = sub_tick(&mut rig.0, SubTick { index: 1, of: 3 });
    let Some(C2SPlay::PlayerPositionAndLook(confirm)) = packet else {
        panic!("the sub-tick packet must be the C06: {packet:?}");
    };
    assert_eq!((confirm.x, confirm.z), (100.5, -40.5));
    assert!((confirm.y - 90.0).abs() < 0.5, "{confirm:?}");
    let sent = drain(&mut rig);
    assert_eq!(moves(&sent), 1, "one packet for the sub-tick: {sent:?}");
    // The next one is an ordinary sub-tick packet again.
    let packet = sub_tick(&mut rig.0, SubTick { index: 2, of: 3 });
    assert!(
        !matches!(packet, Some(C2SPlay::PlayerPositionAndLook(_))),
        "{packet:?}"
    );

    // At 20 Hz the C06 goes out at once, as vanilla's does.
    let mut rig = playing(true);
    feed(&mut rig, teleport(100.5, 90.0, -40.5));
    let sent = drain(&mut rig);
    assert!(
        matches!(&sent[..], [Out::Move(C2SPlay::PlayerPositionAndLook(_))]),
        "{sent:?}"
    );
}

#[test]
fn the_sync_count_includes_the_folded_confirmation() {
    let mut rig = fast(9);
    feed(&mut rig, teleport(8.5, 70.0, 8.5));
    for _ in 0..19 {
        world_tick(&mut rig.0);
    }
    let sent = drain(&mut rig);
    assert_eq!(moves(&sent), 57, "the fold adds no packet: {sent:?}");
    assert_eq!(
        sent.last(),
        Some(&Out::Tps(ClientMessage::Sync {
            epoch: 9,
            moves: 60
        }))
    );
}

#[test]
fn the_players_timers_keep_the_world_tick_at_sixty_hertz() {
    let mut rig = fast(1);
    let before = rig.0.local_render.ticks_existed;
    for _ in 0..10 {
        world_tick(&mut rig.0);
    }
    assert_eq!(rig.0.local_render.ticks_existed, before + 10);
    assert_eq!(moves(&drain(&mut rig)), 30);
}

#[test]
fn a_new_join_game_drops_the_mode_without_an_ack_and_forgets_the_announcement() {
    let mut rig = fast(2);
    feed(&mut rig, join_game());
    drain(&mut rig);
    rig.0.tps_world_tick_boundary();
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
    assert_eq!(predictor_rate(&rig.0), TickRate::Vanilla);
    let sent = drain(&mut rig);
    assert!(
        !sent.iter().any(|out| matches!(out, Out::Tps(_))),
        "no ACK for a switch no server asked for: {sent:?}"
    );
    // The new server has not announced the channel: its ENTER is not read.
    feed(&mut rig, enter(1));
    rig.0.tps_world_tick_boundary();
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
    assert!(!drain(&mut rig).iter().any(|out| matches!(out, Out::Tps(_))));
}

#[test]
fn a_respawn_keeps_the_mode_and_drops_the_fast_entities() {
    let mut rig = fast(1);
    feed(
        &mut rig,
        server(&ServerMessage::FastEntities {
            op: FastEntitiesOp::Replace,
            ids: vec![42, 300],
        }),
    );
    assert_eq!(rig.0.tps().fast_entities().len(), 2);
    feed(
        &mut rig,
        S2CPlay::Respawn(s2c::Respawn {
            dimension: 0,
            difficulty: 2,
            game_mode: 0,
            level_type: "default".into(),
        }),
    );
    assert!(rig.0.tps().fast_entities().is_empty());
    rig.0.tps_world_tick_boundary();
    assert_eq!(rig.0.tps().mode(), TickRate::Fast60);
    // The new player moves at the connection's rate from its first sub-tick.
    rig.0.begin_tps_sub_tick(SubTick { index: 0, of: 3 });
    assert_eq!(predictor_rate(&rig.0), TickRate::Fast60);
}

/// Column (`chunk_x`, `chunk_z`) with a layer of stone at y = 64. An entity in a column the
/// client does not have waits for it before it ticks, as in `WorldClient`.
fn stone_column(chunk_x: i32, chunk_z: i32) -> S2CPlay {
    let floor_y = 64;
    let bitmask = 1u16 << (floor_y >> 4);
    let mut data = vec![0u8; mc_world::expected_chunk_data_len(bitmask, true, true)];
    let stone = mc_data::BlockState::new(
        mc_data::block_by_name("stone").expect("1.8.9 registers stone"),
        0,
    );
    // One little-endian u16 per cell, in `y << 8 | z << 4 | x` order.
    let local_y = (floor_y & 15) as usize;
    for cell in 0..256usize {
        let at = (local_y * 256 + cell) * 2;
        data[at] = (stone.id & 0xFF) as u8;
        data[at + 1] = (stone.id >> 8) as u8;
    }
    S2CPlay::ChunkData(mc_protocol::chunk::ChunkData {
        chunk_x,
        chunk_z,
        ground_up_continuous: true,
        primary_bit_mask: bitmask,
        data,
    })
}

fn spawn_player(id: i32) -> S2CPlay {
    S2CPlay::SpawnPlayer(s2c::SpawnPlayer {
        entity_id: id,
        player_uuid: uuid::Uuid::from_u128(id as u128),
        x: 0,
        y: 32 * 70,
        z: 0,
        yaw: Angle(0),
        pitch: Angle(0),
        current_item: 0,
        metadata: Vec::new(),
    })
}

fn move_entity_to(id: i32, x: f64) -> S2CPlay {
    S2CPlay::EntityTeleport(s2c::EntityTeleport {
        entity_id: id,
        x: (x * 32.0) as i32,
        y: 32 * 70,
        z: 0,
        yaw: Angle(0),
        pitch: Angle(0),
        on_ground: true,
    })
}

fn entity_x(session: &Session, id: i32, partial: Option<f32>) -> f64 {
    let state = session.state();
    let tracked = state.entities.get(id).expect("tracked");
    match partial {
        Some(partial) => tracked.render_position(&state.world, partial).x,
        None => tracked.position(&state.world).x,
    }
}

#[test]
fn a_fast_entity_moves_every_sub_tick_and_the_others_every_world_tick() {
    let mut rig = fast(1);
    feed(&mut rig, stone_column(0, 0));
    feed(&mut rig, spawn_player(42));
    feed(&mut rig, spawn_player(43));
    feed(
        &mut rig,
        server(&ServerMessage::FastEntities {
            op: FastEntitiesOp::Replace,
            ids: vec![42],
        }),
    );
    world_tick(&mut rig.0);
    // Both get the same teleport, eased over three steps.
    feed(&mut rig, move_entity_to(42, 3.0));
    feed(&mut rig, move_entity_to(43, 3.0));
    rig.0.tps_world_tick_boundary();

    sub_tick(&mut rig.0, SubTick { index: 0, of: 3 });
    assert_eq!(
        (entity_x(&rig.0, 42, None), entity_x(&rig.0, 43, None)),
        (1.0, 1.0)
    );
    sub_tick(&mut rig.0, SubTick { index: 1, of: 3 });
    assert_eq!(
        (entity_x(&rig.0, 42, None), entity_x(&rig.0, 43, None)),
        (2.0, 1.0)
    );
    // Halfway through sub-tick 1 is half of the world tick: the fast one is drawn halfway
    // through its sub-tick step, the other halfway through its world-tick step.
    assert_eq!(
        (
            entity_x(&rig.0, 42, Some(0.5)),
            entity_x(&rig.0, 43, Some(0.5))
        ),
        (1.5, 0.5)
    );
    sub_tick(&mut rig.0, SubTick { index: 2, of: 3 });
    assert_eq!(
        (entity_x(&rig.0, 42, None), entity_x(&rig.0, 43, None)),
        (3.0, 1.0)
    );
    assert_eq!(entity_x(&rig.0, 42, Some(1.0)), 3.0);

    // Out of the set: a world-tick entity again.
    feed(
        &mut rig,
        server(&ServerMessage::FastEntities {
            op: FastEntitiesOp::Remove,
            ids: vec![42],
        }),
    );
    world_tick(&mut rig.0);
    assert_eq!(entity_x(&rig.0, 42, Some(0.5)), 3.0);
    assert_eq!(entity_x(&rig.0, 43, None), 2.0);
}

#[test]
fn the_arm_swing_counts_sub_ticks_at_sixty_hertz() {
    let mut rig = playing(true);
    feed(&mut rig, announcement());
    feed(&mut rig, welcome());
    rig.0.note_local_swing(6);
    world_tick(&mut rig.0);
    world_tick(&mut rig.0);
    assert_eq!(
        (
            rig.0.local_swing_progress_int,
            rig.0.local_swing_animation_end
        ),
        (1, 6)
    );
    feed(&mut rig, enter(1));
    world_tick(&mut rig.0);
    // Converted at the boundary (1 tick = 3 sub-ticks, 6 ticks = 18), then three sub-ticks.
    assert_eq!(
        (
            rig.0.local_swing_progress_int,
            rig.0.local_swing_animation_end
        ),
        (6, 18)
    );
    assert_eq!(rig.0.local_render.swing_progress, 6.0 / 18.0);
    feed(&mut rig, exit(2));
    world_tick(&mut rig.0);
    // Back in ticks, rounded up: 6 sub-ticks = 2 ticks, then one tick.
    assert_eq!(
        (
            rig.0.local_swing_progress_int,
            rig.0.local_swing_animation_end
        ),
        (3, 6)
    );
}

/// Riding at 60 Hz: the vehicle and its C0C keep the world tick, and every sub-tick still sends
/// the look, so the server's count of movement packets stays three per world tick.
#[test]
fn a_rider_sends_the_look_every_sub_tick_and_steers_once_per_world_tick() {
    let mut rig = fast(1);
    {
        let state = rig.0.state_mut();
        state.entities.spawn(
            &mut state.world,
            42,
            crate::sync::TrackedKind::Type(mc_data::EntityType::Pig),
            None,
            [8 * 32, 70 * 32, 8 * 32],
            0.0,
            0.0,
            mc_math::DVec3::ZERO,
            mc_world::Metadata::new(),
        );
    }
    feed(
        &mut rig,
        S2CPlay::EntityAttach(s2c::EntityAttach {
            entity_id: 3,
            vehicle_entity_id: 42,
            attach_type: s2c::AttachType::Vehicle,
        }),
    );
    assert_eq!(rig.0.riding(), Some(42));
    drain(&mut rig);
    for _ in 0..2 {
        world_tick(&mut rig.0);
        let sent = drain(&mut rig);
        let kinds: Vec<&str> = sent
            .iter()
            .map(|out| match out {
                Out::Move(C2SPlay::PlayerLook(_)) => "look",
                Out::Other(C2SPlay::SteerVehicle(_)) => "steer",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["look", "steer", "look", "look"], "{sent:?}");
    }
}

#[test]
fn a_closed_connection_sends_nothing_more() {
    let mut rig = fast(1);
    rig.1
        .try_send(ToGame::Disconnected(
            crate::net::DisconnectReason::ClosedByClient,
        ))
        .expect("room");
    rig.0.poll(64);
    // No movement packet, no SYNC; the client then drops the session, and with it the mode
    // (`Client::tps_world_tick_boundary` finds no session and goes back to 20 Hz). The link
    // itself is back at 20 Hz from the next boundary, without an ACK.
    for _ in 0..20 {
        world_tick(&mut rig.0);
    }
    assert!(drain(&mut rig).is_empty());
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
    assert_eq!(predictor_rate(&rig.0), TickRate::Vanilla);
}

// What a server that does not know the mode may see after the client was at 60 Hz: proxy
// switches, world changes, and everything that ends or pauses the mode.

fn respawn(dimension: i32) -> S2CPlay {
    S2CPlay::Respawn(s2c::Respawn {
        dimension,
        difficulty: 2,
        game_mode: 0,
        level_type: "default".into(),
    })
}

fn replace(ids: Vec<i32>) -> S2CPlay {
    server(&ServerMessage::FastEntities {
        op: FastEntitiesOp::Replace,
        ids,
    })
}

fn nothing_on_the_channel(sent: &[Out]) -> bool {
    sent.iter()
        .all(|out| !matches!(out, Out::Tps(_) | Out::Register(_)))
}

/// A move to another server in the same dimension by a proxy that keeps the client's first
/// JoinGame, as a 1.8 client sees it: the player's debug-info status, a Respawn into another
/// dimension and one back (the client drops its world only on a dimension change), then the new
/// server's own join packets (its brand, a column, the S08).
fn proxy_switch() -> Vec<S2CPlay> {
    vec![
        S2CPlay::EntityStatus(s2c::EntityStatus {
            entity_id: 3,
            opcode: 23,
        }),
        respawn(-1),
        respawn(0),
        plugin("MC|Brand", b"\x07vanilla".to_vec()),
        stone_column(0, 0),
        teleport(8.5, 65.0, 8.5),
    ]
}

/// The 60 Hz world tick in which a SYNC is due at its last sub-tick, run up to the end of its
/// first sub-tick (`fast` ran the first 60 Hz world tick).
fn up_to_the_twentieth_world_ticks_first_sub_tick(rig: &mut Rig) {
    for _ in 0..18 {
        world_tick(&mut rig.0);
    }
    rig.0.tps_world_tick_boundary();
    sub_tick(&mut rig.0, SubTick { index: 0, of: 3 });
    drain(rig);
}

/// A proxy that moves the player to another server sends a 1.8 client no JoinGame, only
/// Respawns into another dimension. From the next world tick the client is back at 20 Hz, and
/// the new server, which may know nothing of the mode, sees one movement packet per tick and
/// nothing on the channel; its S08 is confirmed at once, as vanilla does.
#[test]
fn a_proxy_switch_without_join_game_goes_back_to_twenty_hertz() {
    let mut rig = fast(1);
    feed(&mut rig, replace(vec![42]));
    world_tick(&mut rig.0);
    drain(&mut rig);
    for packet in proxy_switch() {
        feed(&mut rig, packet);
    }
    let sent = drain(&mut rig);
    assert!(nothing_on_the_channel(&sent), "{sent:?}");
    assert!(
        matches!(
            &sent[..],
            [Out::Move(C2SPlay::PlayerPositionAndLook(confirm))] if confirm.y == 65.0
        ),
        "the S08's C06, at once: {sent:?}"
    );
    for _ in 0..60 {
        world_tick(&mut rig.0);
        assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
        assert_eq!(predictor_rate(&rig.0), TickRate::Vanilla);
    }
    let sent = drain(&mut rig);
    assert!(nothing_on_the_channel(&sent), "{sent:?}");
    // One a tick, but for the replacement player's first tick, which never moves it.
    assert_eq!(moves(&sent), 59, "{sent:?}");
    assert!(rig.0.tps().fast_entities().is_empty());
    assert!(!rig.0.tps().is_fast_entity(42));
}

/// A proxy that sends a JoinGame for the new server (then Respawns): also 20 Hz from the next
/// world tick, nothing on the channel.
#[test]
fn a_proxy_switch_with_join_game_goes_back_to_twenty_hertz() {
    let mut rig = fast(1);
    feed(&mut rig, join_game());
    for packet in proxy_switch() {
        feed(&mut rig, packet);
    }
    drain(&mut rig);
    for _ in 0..60 {
        world_tick(&mut rig.0);
        assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
    }
    let sent = drain(&mut rig);
    assert!(nothing_on_the_channel(&sent), "{sent:?}");
    assert_eq!(moves(&sent), 59, "{sent:?}");
}

/// A JoinGame between two sub-ticks: the rest of that world tick sends the new server no
/// sub-tick packet and no SYNC, and its S08 is confirmed at once.
#[test]
fn a_join_game_between_sub_ticks_sends_the_new_server_nothing_of_the_mode() {
    let mut rig = fast(1);
    up_to_the_twentieth_world_ticks_first_sub_tick(&mut rig);
    feed(&mut rig, join_game());
    feed(&mut rig, stone_column(0, 0));
    feed(&mut rig, teleport(8.5, 65.0, 8.5));
    let sent = drain(&mut rig);
    assert_eq!(moves(&sent), 1, "the S08's C06, at once: {sent:?}");
    sub_tick(&mut rig.0, SubTick { index: 1, of: 3 });
    sub_tick(&mut rig.0, SubTick { index: 2, of: 3 });
    assert_eq!(drain(&mut rig), vec![], "no sub-tick packet, no SYNC");
    world_tick(&mut rig.0);
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
    let sent = drain(&mut rig);
    assert!(nothing_on_the_channel(&sent), "{sent:?}");
    assert_eq!(moves(&sent), 1, "{sent:?}");
}

/// The same with a proxy switch that sends no JoinGame, between two sub-ticks.
#[test]
fn a_world_change_between_sub_ticks_moves_nobody_until_the_boundary() {
    let mut rig = fast(1);
    up_to_the_twentieth_world_ticks_first_sub_tick(&mut rig);
    for packet in proxy_switch() {
        feed(&mut rig, packet);
    }
    let sent = drain(&mut rig);
    assert_eq!(moves(&sent), 1, "the S08's C06, at once: {sent:?}");
    sub_tick(&mut rig.0, SubTick { index: 1, of: 3 });
    sub_tick(&mut rig.0, SubTick { index: 2, of: 3 });
    assert_eq!(drain(&mut rig), vec![], "no sub-tick packet, no SYNC");
    world_tick(&mut rig.0);
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
    assert!(nothing_on_the_channel(&drain(&mut rig)));
}

/// A death respawn on the same server, in the order the server sends it: the Respawn into
/// another dimension and back (a server may send a respawn in the same world that way),
/// the S08, then the FAST_ENTITIES(replace) the server sends at its next tracker run, read here
/// in the same frame. The mode goes on without a pause and without an ACK. The S08, which arrives
/// while the mode may still be dropping, is confirmed at once; the new player's first sub-tick,
/// which never moves it, sends nothing, so the server still counts three movement packets for the
/// world tick. (With a boundary between the two, see the test after this one.)
#[test]
fn a_respawn_the_server_confirms_in_the_same_batch_keeps_sixty_hertz() {
    let mut rig = fast(3);
    feed(&mut rig, respawn(-1));
    feed(&mut rig, respawn(0));
    feed(&mut rig, stone_column(0, 0));
    feed(&mut rig, teleport(8.5, 65.0, 8.5));
    feed(&mut rig, replace(vec![42]));
    world_tick(&mut rig.0);
    assert_eq!(rig.0.tps().mode(), TickRate::Fast60);
    assert_eq!(predictor_rate(&rig.0), TickRate::Fast60);
    assert!(rig.0.tps().is_fast_entity(42));
    let sent = drain(&mut rig);
    assert!(nothing_on_the_channel(&sent), "no ACK: {sent:?}");
    assert_eq!(moves(&sent), 3, "{sent:?}");
    assert!(
        matches!(&sent[0], Out::Move(C2SPlay::PlayerPositionAndLook(confirm)) if confirm.y == 65.0),
        "{sent:?}"
    );
    world_tick(&mut rig.0);
    assert_eq!(moves(&drain(&mut rig)), 3);
}

/// A respawn into another dimension that the server confirms only later: 20 Hz in between,
/// without an ACK or a SYNC; its FAST_ENTITIES(replace) brings 60 Hz back at the next boundary,
/// in the same epoch, without an ACK. The count of movement packets went on through the pause,
/// as the server's does.
#[test]
fn a_respawn_into_another_dimension_pauses_until_the_server_confirms() {
    let mut rig = fast(3);
    // `fast` sent ACK(3, 1) and three sub-tick packets.
    let mut since_ack = 3;
    feed(&mut rig, respawn(-1));
    feed(&mut rig, respawn(0));
    feed(&mut rig, stone_column(0, 0));
    feed(&mut rig, teleport(8.5, 65.0, 8.5));
    for _ in 0..3 {
        world_tick(&mut rig.0);
        assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
        assert_eq!(predictor_rate(&rig.0), TickRate::Vanilla);
    }
    let sent = drain(&mut rig);
    assert!(nothing_on_the_channel(&sent), "{sent:?}");
    // The S08's C06 at once, then one a tick but for the new player's first.
    assert_eq!(moves(&sent), 3, "{sent:?}");
    since_ack += moves(&sent);
    feed(&mut rig, replace(vec![]));
    world_tick(&mut rig.0);
    assert_eq!(rig.0.tps().mode(), TickRate::Fast60);
    assert_eq!(predictor_rate(&rig.0), TickRate::Fast60);
    let sent = drain(&mut rig);
    assert_eq!((sent.len(), moves(&sent)), (3, 3), "no ACK: {sent:?}");
    since_ack += 3;
    // Two 60 Hz world ticks so far (one in `fast`): the SYNC follows the twentieth.
    for _ in 0..18 {
        world_tick(&mut rig.0);
    }
    let sent = drain(&mut rig);
    since_ack += moves(&sent);
    assert_eq!(
        sent.last(),
        Some(&Out::Tps(ClientMessage::Sync {
            epoch: 3,
            moves: since_ack as i64
        })),
        "{sent:?}"
    );
}

/// An EXIT after a respawn into another dimension (the server's answer to a world change) is
/// acknowledged as usual, in the same batch or after the pause; a FAST_ENTITIES after it starts
/// nothing.
#[test]
fn an_exit_after_a_world_change_is_acknowledged_as_usual() {
    for later in [false, true] {
        let mut rig = fast(3);
        feed(&mut rig, respawn(-1));
        if later {
            world_tick(&mut rig.0);
            assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
            assert!(nothing_on_the_channel(&drain(&mut rig)));
        }
        feed(&mut rig, exit(4));
        world_tick(&mut rig.0);
        let sent = drain(&mut rig);
        assert_eq!(
            sent.first(),
            Some(&ack(4, AckMode::Vanilla)),
            "later: {later}, {sent:?}"
        );
        assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
        feed(&mut rig, replace(vec![1]));
        world_tick(&mut rig.0);
        assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
        assert!(nothing_on_the_channel(&drain(&mut rig)));
    }
}

/// An ENTER that came before a respawn into another dimension is dropped (a proxy may have moved
/// the player since): no ACK and no 60 Hz. The server's EXIT that follows (for a world change, or
/// after its ACK timeout) is acknowledged, and an ENTER after the change is taken.
#[test]
fn an_enter_from_before_a_world_change_is_dropped() {
    let mut rig = playing(true);
    feed(&mut rig, announcement());
    feed(&mut rig, welcome());
    feed(&mut rig, enter(1));
    feed(&mut rig, respawn(-1));
    drain(&mut rig);
    world_tick(&mut rig.0);
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
    assert!(nothing_on_the_channel(&drain(&mut rig)));
    feed(&mut rig, exit(2));
    world_tick(&mut rig.0);
    assert_eq!(drain(&mut rig).first(), Some(&ack(2, AckMode::Vanilla)));
    feed(&mut rig, enter(3));
    world_tick(&mut rig.0);
    assert_eq!(drain(&mut rig).first(), Some(&ack(3, AckMode::Fast60)));
    assert_eq!(rig.0.tps().mode(), TickRate::Fast60);
}

/// ENTER counts only after the server's WELCOME with the 60 Hz flag, which the server sends as
/// the answer to every HELLO.
#[test]
fn an_enter_without_a_welcome_is_ignored() {
    let mut rig = playing(true);
    feed(&mut rig, announcement());
    drain(&mut rig);
    feed(&mut rig, enter(1));
    world_tick(&mut rig.0);
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
    assert!(nothing_on_the_channel(&drain(&mut rig)));
    feed(
        &mut rig,
        server(&ServerMessage::Welcome {
            spec_version: wire::SPEC_VERSION,
            flags: 0,
        }),
    );
    feed(&mut rig, enter(3));
    world_tick(&mut rig.0);
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
    assert!(nothing_on_the_channel(&drain(&mut rig)));
    feed(&mut rig, welcome());
    feed(&mut rig, enter(5));
    world_tick(&mut rig.0);
    assert_eq!(drain(&mut rig).first(), Some(&ack(5, AckMode::Fast60)));
}

/// Nothing the server says on the channel counts before it announced the channel and the client
/// answered: no ACK for an EXIT, no "capable" for a WELCOME.
#[test]
fn nothing_on_the_channel_counts_before_the_announcement() {
    let mut rig = playing(true);
    feed(&mut rig, welcome());
    feed(&mut rig, exit(2));
    feed(&mut rig, replace(vec![1]));
    world_tick(&mut rig.0);
    let sent = drain(&mut rig);
    assert!(nothing_on_the_channel(&sent), "{sent:?}");
    assert_eq!(moves(&sent), 1, "{sent:?}");
    assert_eq!(rig.0.tps().status(), crate::tps::LinkStatus::Off);
}

/// The setting turned off at 60 Hz: the server answers the HELLO with an EXIT. Without one the
/// client still goes back to 20 Hz after 5 seconds (100 world ticks, the server's own ACK
/// timeout), without an ACK; a late EXIT is still acknowledged.
#[test]
fn the_setting_turned_off_ends_sixty_hertz_even_without_an_exit() {
    let mut rig = fast(1);
    rig.0.set_tps_enabled(false);
    assert_eq!(drain(&mut rig), vec![hello(0)]);
    for _ in 0..100 {
        world_tick(&mut rig.0);
    }
    assert_eq!(
        rig.0.tps().mode(),
        TickRate::Fast60,
        "5 seconds for the EXIT"
    );
    world_tick(&mut rig.0);
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
    assert_eq!(predictor_rate(&rig.0), TickRate::Vanilla);
    let sent = drain(&mut rig);
    assert!(
        !sent
            .iter()
            .any(|out| matches!(out, Out::Tps(ClientMessage::Ack { .. }))),
        "{sent:?}"
    );
    feed(&mut rig, exit(2));
    world_tick(&mut rig.0);
    assert_eq!(drain(&mut rig).first(), Some(&ack(2, AckMode::Vanilla)));

    // In time, the EXIT ends it as usual.
    let mut rig = fast(1);
    rig.0.set_tps_enabled(false);
    world_tick(&mut rig.0);
    feed(&mut rig, exit(2));
    drain(&mut rig);
    world_tick(&mut rig.0);
    assert_eq!(drain(&mut rig).first(), Some(&ack(2, AckMode::Vanilla)));
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
}

/// A hostile server cannot grow the fast-entity set without bound.
#[test]
fn the_fast_entity_set_is_bounded() {
    let mut rig = fast(1);
    feed(&mut rig, replace((0..5000).collect()));
    assert_eq!(
        rig.0.tps().fast_entities().len(),
        crate::tps::MAX_FAST_ENTITIES
    );
    feed(
        &mut rig,
        server(&ServerMessage::FastEntities {
            op: FastEntitiesOp::Add,
            ids: (5000..9000).collect(),
        }),
    );
    assert_eq!(
        rig.0.tps().fast_entities().len(),
        crate::tps::MAX_FAST_ENTITIES
    );
}

/// The server takes the channel back (an UNREGISTER that lists it): the link starts over as at a
/// new JoinGame, and the mode drops at the next boundary without an ACK. Another channel's
/// UNREGISTER changes nothing.
#[test]
fn an_unregister_of_the_channel_starts_over() {
    let mut rig = fast(1);
    feed(&mut rig, plugin("UNREGISTER", b"TEST|ONE".to_vec()));
    world_tick(&mut rig.0);
    assert_eq!(rig.0.tps().mode(), TickRate::Fast60);
    drain(&mut rig);
    feed(&mut rig, plugin("UNREGISTER", b"AERO|TPS".to_vec()));
    world_tick(&mut rig.0);
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
    assert!(nothing_on_the_channel(&drain(&mut rig)));
    // Forgotten: nothing is read until a new announcement.
    feed(&mut rig, welcome());
    feed(&mut rig, enter(3));
    world_tick(&mut rig.0);
    assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
    assert!(nothing_on_the_channel(&drain(&mut rig)));
}

/// `rig` gets a FAST_ENTITIES(replace) and must stay at 20 Hz, sending nothing on the channel.
fn a_replace_keeps_twenty_hertz(case: &str, mut rig: Rig) {
    drain(&mut rig);
    feed(&mut rig, replace(vec![42]));
    for _ in 0..2 {
        world_tick(&mut rig.0);
        assert_eq!(rig.0.tps().mode(), TickRate::Vanilla, "{case}");
    }
    assert!(!rig.0.tps().is_fast_entity(42), "{case}");
    let sent = drain(&mut rig);
    assert!(nothing_on_the_channel(&sent), "{case}: {sent:?}");
}

/// FAST_ENTITIES(replace) brings 60 Hz back only from a pause, in the paused epoch. It never
/// starts it: not at 20 Hz before or after the handshake, not after an EXIT or a dropped ENTER,
/// not with the setting off, and not after the link started over for a new server (a JoinGame,
/// a second announcement, an UNREGISTER).
#[test]
fn a_replace_never_starts_sixty_hertz() {
    a_replace_keeps_twenty_hertz("no announcement", playing(true));

    let mut rig = playing(true);
    feed(&mut rig, announcement());
    feed(&mut rig, welcome());
    a_replace_keeps_twenty_hertz("capable", rig);

    let mut rig = fast(1);
    feed(&mut rig, exit(2));
    world_tick(&mut rig.0);
    a_replace_keeps_twenty_hertz("after an EXIT", rig);

    let mut rig = playing(true);
    feed(&mut rig, announcement());
    feed(&mut rig, welcome());
    feed(&mut rig, enter(1));
    feed(&mut rig, respawn(-1));
    world_tick(&mut rig.0);
    a_replace_keeps_twenty_hertz("after a dropped ENTER", rig);

    let paused = || {
        let mut rig = fast(1);
        feed(&mut rig, respawn(-1));
        world_tick(&mut rig.0);
        assert_eq!(rig.0.tps().mode(), TickRate::Vanilla);
        rig
    };
    let mut rig = paused();
    rig.0.set_tps_enabled(false);
    a_replace_keeps_twenty_hertz("paused with the setting off", rig);

    let mut rig = paused();
    feed(&mut rig, join_game());
    a_replace_keeps_twenty_hertz("paused, then a JoinGame", rig);

    let mut rig = paused();
    feed(&mut rig, announcement());
    a_replace_keeps_twenty_hertz("paused, then a second announcement", rig);

    let mut rig = paused();
    feed(&mut rig, plugin("UNREGISTER", b"AERO|TPS".to_vec()));
    a_replace_keeps_twenty_hertz("paused, then an UNREGISTER", rig);
}

/// A pause is a full return to 20 Hz: the session ends where an EXIT at the same moment leaves
/// it (the player's rate and counters, the arm swing, a pending teleport fold, the fast set, the
/// packets); only the ACK differs.
#[test]
fn a_pause_leaves_the_session_where_an_exit_leaves_it() {
    let after = |exit_too: bool| {
        let mut rig = fast(1);
        feed(&mut rig, replace(vec![42]));
        // A teleport folded at 60 Hz, still waiting for its C06.
        feed(&mut rig, teleport(8.5, 75.0, 8.5));
        assert!(rig.0.tps().fold_pending());
        feed(&mut rig, respawn(-1));
        // A swing of the new player, begun in sub-ticks.
        rig.0.note_local_swing(18);
        if exit_too {
            feed(&mut rig, exit(2));
        }
        let mut sent = Vec::new();
        for _ in 0..3 {
            world_tick(&mut rig.0);
            sent.extend(drain(&mut rig));
        }
        sent.retain(|out| !matches!(out, Out::Tps(ClientMessage::Ack { .. })));
        (
            rig.0.tps().mode(),
            rig.0.tps().fast_entities().clone(),
            rig.0.tps().fold_pending(),
            format!("{:?}", rig.0.predictor()),
            (
                rig.0.local_swing_progress_int,
                rig.0.local_swing_animation_end,
            ),
            sent,
        )
    };
    let exited = after(true);
    assert_eq!(exited.0, TickRate::Vanilla);
    assert_eq!(after(false), exited);
}

fn feet(session: &Session) -> f64 {
    session.predictor().expect("a player").state.pos.y
}

fn block_change(position: mc_math::BlockPos, state: mc_data::BlockState) -> S2CPlay {
    S2CPlay::BlockChange(s2c::BlockChange {
        position,
        block_state_id: i32::from(state.id),
    })
}

/// The server's move check lets a box reach 1/16 of a block into a block, and a sub-tick of a fall
/// is shorter than that, so a set-back can point inside a block. The client stands on it.
#[test]
fn a_set_back_into_a_block_stands_on_it_at_sixty_hertz() {
    let sunk = 65.0 - 0.043_703;
    let mut rig = fast(3);
    feed(&mut rig, stone_column(0, 0));
    feed(&mut rig, teleport(8.5, sunk, 8.5));
    assert_eq!(feet(&rig.0), 65.0);
    drain(&mut rig);
    for index in 0..3 {
        let packet = sub_tick(&mut rig.0, SubTick { index, of: 3 });
        if index == 0 {
            let Some(C2SPlay::PlayerPositionAndLook(confirm)) = packet else {
                panic!("the sub-tick packet must be the C06: {packet:?}");
            };
            assert!((confirm.y - 65.0).abs() < 0.01, "{confirm:?}");
        }
    }
    for _ in 0..2 {
        world_tick(&mut rig.0);
    }
    assert_eq!(feet(&rig.0), 65.0);
    assert!(rig.0.predictor().expect("a player").state.on_ground);

    // Deeper than the server lets a box is the server's own choice (a plugin's teleport).
    feed(&mut rig, teleport(8.5, 64.9, 8.5));
    assert_eq!(feet(&rig.0), 64.9);

    // At 20 Hz a set-back stays what the server sent, as in vanilla.
    let mut rig = playing(true);
    feed(&mut rig, stone_column(0, 0));
    drain(&mut rig);
    feed(&mut rig, teleport(8.5, sunk, 8.5));
    assert_eq!(feet(&rig.0), sunk);
    let sent = drain(&mut rig);
    let [Out::Move(C2SPlay::PlayerPositionAndLook(confirm))] = &sent[..] else {
        panic!("vanilla's immediate C06: {sent:?}");
    };
    assert_eq!(confirm.y, sunk);
    world_tick(&mut rig.0);
    world_tick(&mut rig.0);
    assert!(feet(&rig.0) < sunk, "vanilla sinks on");
}

/// The block under the player goes at once when they break it; the server that refuses the break
/// sends it back a sub-tick or two later, around their feet.
#[test]
fn a_refused_break_puts_the_player_back_on_the_block_at_sixty_hertz() {
    let below = mc_math::BlockPos::new(8, 64, 8);
    for (rig, on_top) in [(fast(3), true), (playing(true), false)] {
        let mut rig = rig;
        feed(&mut rig, stone_column(0, 0));
        feed(&mut rig, teleport(8.5, 65.0, 8.5));
        for _ in 0..3 {
            world_tick(&mut rig.0);
        }
        assert_eq!(feet(&rig.0), 65.0);
        let stone = rig.0.state().world.block_at(below);
        assert_ne!(stone, mc_data::BlockState::AIR);
        rig.0
            .state_mut()
            .world
            .set_block(below, mc_data::BlockState::AIR);
        let of = rig.0.tps().mode().sub_ticks();
        for index in 0..of.min(2) {
            sub_tick(&mut rig.0, SubTick { index, of });
        }
        let sunk = feet(&rig.0);
        assert!(sunk < 65.0, "{sunk}");
        // The server's answer to a refused break: the air, then the block.
        feed(&mut rig, block_change(below, mc_data::BlockState::AIR));
        assert_eq!(feet(&rig.0), sunk);
        feed(&mut rig, block_change(below, stone));
        if on_top {
            assert_eq!(feet(&rig.0), 65.0);
            sub_tick(&mut rig.0, SubTick { index: 2, of });
            world_tick(&mut rig.0);
            assert_eq!(feet(&rig.0), 65.0);
            assert!(rig.0.predictor().expect("a player").state.on_ground);
        } else {
            assert_eq!(
                feet(&rig.0),
                sunk,
                "vanilla leaves the player where they are"
            );
        }
    }
}

/// A hit that arrives a sub-tick or two after the player has landed keeps the ground's friction
/// for a whole tick, as vanilla's does: it carries them as far at 60 Hz as at 20 Hz.
#[test]
fn a_hit_right_after_a_landing_carries_as_far_at_both_rates() {
    let hit = S2CPlay::EntityVelocity(s2c::EntityVelocity {
        entity_id: 3,
        motion_x: 0,
        motion_y: 2891,
        motion_z: 1600,
    });
    let on_ground = |rig: &Rig| rig.0.predictor().expect("a player").state.on_ground;
    let z = |rig: &Rig| rig.0.predictor().expect("a player").state.pos.z;
    let mut carried = Vec::new();
    for (fast_rate, phase, wait) in [
        (false, 0, 0),
        (true, 0, 0),
        (true, 1, 0),
        (true, 2, 0),
        (true, 0, 1),
        (true, 1, 1),
        (true, 2, 1),
    ] {
        let mut rig = if fast_rate { fast(3) } else { playing(true) };
        feed(&mut rig, stone_column(0, 0));
        feed(&mut rig, teleport(8.5, 65.0, 8.5));
        let of = rig.0.tps().mode().sub_ticks();
        let mut index = 0;
        let mut step = |rig: &mut Rig| {
            if index == 0 {
                rig.0.tps_world_tick_boundary();
            }
            sub_tick(&mut rig.0, SubTick { index, of });
            index = (index + 1) % of;
        };
        for _ in 0..9 + phase {
            step(&mut rig);
        }
        assert!(on_ground(&rig));
        feed(&mut rig, hit.clone());
        step(&mut rig);
        assert!(!on_ground(&rig));
        while !on_ground(&rig) {
            step(&mut rig);
        }
        for _ in 0..wait {
            step(&mut rig);
        }
        let from = z(&rig);
        feed(&mut rig, hit.clone());
        for _ in 0..5 * of {
            step(&mut rig);
        }
        carried.push(z(&rig) - from);
    }
    assert!(carried[0] > 0.5, "{carried:?}");
    for way in &carried {
        assert!((way - carried[0]).abs() < 1.0e-6, "{carried:?}");
    }
}
