//! The 1.7.10 player's eye and the portal rule on the real client (real assets, an offline
//! session on channels the test holds), each next to a 1.8.9 session as the control: the
//! head-in-water test behind the HUD's bubbles, the air countdown and the underwater overlay; the
//! fog and FOV medium; a dead player's air; the effects placed at `posY` or `posY +
//! getEyeHeight()` (drowning bubbles, the arrow-hit sound, eating crumbs, broken-item cracks);
//! block spawners; the particle cull measured from `posY` (mobs' potion swirls, a wither's
//! smoke) and a picked-up item's flight to `posY`; where a landing boat is heard; and the screens
//! a portal closes. Each test goes through the producer's own entry point. Every test skips
//! (prints "skip:") without the vanilla jar, like the driver's own tests.

use std::time::Instant;

use mc_data::{block_by_name, BlockState};
use mc_math::{BlockPos, DVec3};
use mc_physics::prediction::Predictor;
use mc_physics::state::{MoveInput, PhysicsState};
use mc_protocol::connection::LoginOutcome;
use mc_protocol::play::s2c::GameStateReason;
use mc_protocol::play::{s2c as s2c47, C2SPlay, S2CPlay};
use mc_protocol::v5::{s2c as s2c5, C2SPlay5, S2CPlay5};
use mc_protocol::ItemStack;
use mc_render::sky::CameraMedium;
use mc_render::Camera;
use mc_ui::screens::book::BookScreen;
use mc_ui::screens::chat::ChatScreen;
use mc_ui::screens::container::v5::open_window_v47;
use mc_ui::screens::pause::PauseScreen;
use mc_ui::screens::sign::{CommandBlockScreen, CommandBlockTarget, EditSignScreen};
use mc_ui::screens::Action;
use mc_version::GameVersion;
use mc_world::entity::MetadataValue;
use tokio::sync::mpsc::{Sender, UnboundedReceiver};

use crate::app::config::{ClientConfig, LoginMode};
use crate::app::driver::{Client, Ui};
use crate::app::interact::ItemUseAction;
use crate::net::{NetHandle, ToGame, ToNet};
use crate::session::{JoinSettings, Session};
use crate::sync::entities::TrackedKind;
use crate::sync::watched::Watched;
use crate::sync::{ClientEvent, WindowEvent};

type Harness = (
    Client,
    tempfile::TempDir,
    Sender<ToGame>,
    UnboundedReceiver<ToNet>,
);

const VERSIONS: [GameVersion; 2] = [GameVersion::V1_7_10, GameVersion::V1_8_9];

/// A client with an offline `version` session that has joined a world (`Dev`, entity 27).
fn joined(version: GameVersion) -> Option<Harness> {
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
    to_game
        .try_send(ToGame::Connected(LoginOutcome {
            uuid: uuid::Uuid::from_u128(7),
            username: "Dev".to_owned(),
            compression_threshold: None,
            encrypted: false,
        }))
        .expect("room");
    let join = match version {
        GameVersion::V1_7_10 => ToGame::PacketV5(Box::new(S2CPlay5::JoinGame(s2c5::JoinGame {
            entity_id: 27,
            hardcore_mode: false,
            game_mode: 0,
            dimension: 0,
            difficulty: 2,
            max_players: 60,
            level_type: "flat".to_owned(),
        }))),
        GameVersion::V1_8_9 => ToGame::Packet(S2CPlay::JoinGame(s2c47::JoinGame {
            entity_id: 27,
            hardcore_mode: false,
            game_mode: 0,
            dimension: 0,
            difficulty: 2,
            max_players: 60,
            level_type: "flat".to_owned(),
            reduced_debug_info: false,
        })),
    };
    to_game.try_send(join).expect("room");
    client.poll_in_place();
    client.drain_v5_before_world(&mut Camera::default());
    assert!(
        client
            .session
            .as_ref()
            .is_some_and(|session| session.phase().is_live()),
        "joined"
    );
    Some((client, dir, to_game, to_net))
}

/// A serverbound packet, in either of the session's two forms.
#[derive(Debug)]
enum Sent {
    V47(C2SPlay),
    V5(C2SPlay5),
}

/// Every serverbound packet queued since the last call, in order.
fn sent(to_net: &mut UnboundedReceiver<ToNet>) -> Vec<Sent> {
    let mut packets = Vec::new();
    while let Ok(message) = to_net.try_recv() {
        match message {
            ToNet::Send(packet) => packets.push(Sent::V47(packet)),
            ToNet::SendV5(packet) => packets.push(Sent::V5(packet)),
            _ => {}
        }
    }
    packets
}

fn session(client: &mut Client) -> &mut Session {
    client.session.as_mut().expect("joined")
}

/// Stands the session's player (its version's kind) with its feet at `feet`.
fn place(client: &mut Client, feet: DVec3) {
    let session = session(client);
    let state = PhysicsState::new_player(feet);
    let predictor = if session.version().is_1_7_10() {
        Predictor::new_v5(state)
    } else {
        Predictor::new(state)
    };
    *session.predictor_mut().expect("player") = predictor;
}

/// Still water in the rows 60 and 61 around the origin: the surface is the top of row 61.
fn pool(client: &mut Client) {
    let water = BlockState::new(block_by_name("water").expect("water"), 0);
    mc_physics::scene::fill(
        &mut session(client).state_mut().world,
        BlockPos::new(-2, 60, -2),
        BlockPos::new(2, 61, 2),
        water,
    );
}

/// java17 `Entity.isInsideOfMaterial` (`entity/Entity.java:977-995`) samples `posY + 0.12F`, the
/// eye plus `EntityPlayer.getEyeHeight()` (`entity/player/EntityPlayer.java:842-845`); java18
/// (`entity/Entity.java:1196-1214`) the eye itself. With the feet at 60.3 the 1.8.9 eye (61.92)
/// is under the surface (62) and the 1.7.10 point (62.04) is not: in 1.7.10 no bubbles, no
/// countdown (`client/gui/GuiIngame.java:793`, `entity/EntityLivingBase.java:204`) and no
/// underwater overlay (`client/renderer/ItemRenderer.java:554`).
#[test]
fn the_1_7_10_head_test_samples_twelve_hundredths_above_the_eye() {
    for version in VERSIONS {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        pool(&mut client);
        place(&mut client, DVec3::new(0.5, 60.3, 0.5));
        let under = !version.is_1_7_10();
        assert_eq!(
            matches!(client.eye_medium(), CameraMedium::Water),
            under,
            "{version}"
        );
        client.tick_air_supply();
        assert_eq!(client.player_hud.underwater, under, "{version}");
        assert_eq!(
            client.player_hud.air,
            if under { 299 } else { 300 },
            "{version}"
        );

        // Deeper, both versions are under water: 1.7.10 starts counting, 1.8.9 goes on.
        place(&mut client, DVec3::new(0.5, 60.0, 0.5));
        assert!(
            matches!(client.eye_medium(), CameraMedium::Water),
            "{version}"
        );
        client.tick_air_supply();
        assert!(client.player_hud.underwater, "{version}");
        assert_eq!(
            client.player_hud.air,
            if under { 298 } else { 299 },
            "{version}"
        );
    }
}

/// The fog and the FOV take their medium where java17's `ActiveRenderInfo.projectViewFromEntity`
/// puts it, the camera plus `getEyeHeight()` (`client/renderer/ActiveRenderInfo.java:53-62`):
/// 0.12 above a camera at 61.92 is out of the pool, as the head test above is.
#[test]
fn the_1_7_10_fog_and_fov_take_their_medium_twelve_hundredths_above_the_camera() {
    for version in VERSIONS {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        pool(&mut client);
        let camera = DVec3::new(0.5, 60.3 + f64::from(1.62_f32), 0.5);
        let point = client.fog_medium_point(camera);
        let medium = super::super::camera_medium_at(&session(&mut client).state().world, point);
        if version.is_1_7_10() {
            assert_eq!(point.y, camera.y + f64::from(0.12_f32));
            assert_eq!(medium, CameraMedium::Air);
        } else {
            assert_eq!(point, camera);
            assert_eq!(medium, CameraMedium::Water);
        }
    }
}

/// The world and hand FOV squeeze (java17 `EntityRenderer.getFOVModifier`, `:431`) asks
/// `ActiveRenderInfo.getBlockAtEntityViewpoint`, which samples 0.12 above the camera in 1.7.10:
/// a camera 0.08 under the surface squeezes the view in 1.8.9 and not in 1.7.10.
#[test]
fn the_1_7_10_fov_squeeze_takes_its_medium_twelve_hundredths_above_the_camera() {
    for version in VERSIONS {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        pool(&mut client);
        let camera = DVec3::new(0.5, 60.3 + f64::from(1.62_f32), 0.5);
        let squeezed = !version.is_1_7_10();
        let hand = client.hand_fov(camera, 1.0);
        assert_eq!(
            hand < mc_render::frame::HAND_FOV,
            squeezed,
            "{version}: hand {hand}"
        );
        let world = client.fov_modifier(camera, 1.0);
        let dry = client.fov_modifier(DVec3::new(0.5, 70.0, 0.5), 1.0);
        assert_eq!(
            world < dry,
            squeezed,
            "{version}: world {world} vs dry {dry}"
        );
    }
}

/// `posY + getEyeHeight()` of a player standing with its feet at `feet`: 0.12F above the 1.7.10
/// eye (`minY + 1.62F`), the 1.8.9 eye itself.
fn eye_level(version: GameVersion, feet: DVec3) -> DVec3 {
    let eye = feet.y + f64::from(1.62_f32);
    let y = if version.is_1_7_10() {
        eye + f64::from(0.12_f32)
    } else {
        eye
    };
    DVec3::new(feet.x, y, feet.z)
}

/// java17 `NetHandlerPlayClient.handleChangeGameState` reason 6
/// (`client/network/NetHandlerPlayClient.java:1248`) plays the hit sound at the local player's
/// `posY + getEyeHeight()`, 0.12 above the 1.7.10 eye; java18 at the eye.
#[test]
fn the_arrow_hit_sound_plays_at_each_versions_eye_level() {
    for version in VERSIONS {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        let feet = DVec3::new(4.25, 65.0, -2.75);
        place(&mut client, feet);
        client.audio.clear_recent();
        client.react(&ClientEvent::GameState {
            reason: GameStateReason::ArrowHittingPlayer,
            value: 0.0,
        });
        let hit = client.audio.last_play().expect("the hit sound");
        assert_eq!(hit.request.event.path, "random.successful_hit");
        assert_eq!(
            hit.request.position,
            Some(eye_level(version, feet)),
            "{version}"
        );
    }
}

/// A stone floor whose top is 64 around (8, 8), a boat over it that the player sits in, and how
/// high its bottom is above the floor.
fn boat_above_a_floor(
    client: &mut Client,
    to_game: &Sender<ToGame>,
    height: f64,
) -> mc_world::Entity {
    const BOAT: i32 = 40;
    let stone = BlockState::new(block_by_name("stone").expect("stone"), 0);
    let version = session(client).version();
    let at = DVec3::new(9.0, 64.0 + height, 8.5);
    let state = session(client).state_mut();
    state.world.load_empty_chunk(mc_math::ChunkPos::new(0, 0));
    mc_physics::scene::fill(
        &mut state.world,
        BlockPos::new(4, 63, 4),
        BlockPos::new(12, 63, 12),
        stone,
    );
    let boat = state.entities.spawn(
        &mut state.world,
        BOAT,
        TrackedKind::Type(mc_data::EntityType::Boat),
        None,
        [9 * 32, 64 * 32, 8 * 32 + 16],
        0.0,
        0.0,
        DVec3::ZERO,
        mc_world::entity::Metadata::new(),
    );
    if version.is_1_7_10() {
        assert!(state.entities.init_v5(&state.world, BOAT, None));
    }
    let place_boat = |client: &mut Client| {
        let ecs = &session(client).state().world.ecs;
        ecs.get::<&mut mc_world::Position>(boat).expect("boat").0 = at;
    };
    place_boat(client);
    place(client, at);
    let attach = match version {
        GameVersion::V1_7_10 => {
            ToGame::PacketV5(Box::new(S2CPlay5::EntityAttach(s2c5::EntityAttach {
                entity_id: 27,
                vehicle_entity_id: BOAT,
                leash: 0,
            })))
        }
        GameVersion::V1_8_9 => ToGame::Packet(S2CPlay::EntityAttach(s2c47::EntityAttach {
            entity_id: 27,
            vehicle_entity_id: BOAT,
            attach_type: s2c47::AttachType::Vehicle,
        })),
    };
    to_game.try_send(attach).expect("room");
    client.poll_in_place();
    client.drain_v5_in_world(&mut Camera::default());
    assert_eq!(session(client).riding(), Some(BOAT), "{version}");
    place_boat(client);
    boat
}

/// The sounds of a fall and of a step since the last `clear_recent`, with their places.
fn fall_sounds(client: &Client) -> Vec<(String, Option<DVec3>)> {
    client
        .audio
        .recent()
        .map(|play| (play.request.event.path.clone(), play.request.position))
        .filter(|(path, _)| path.contains("hurt.fall") || path.starts_with("step."))
        .collect()
}

/// A boat that lands calls `fall` on its rider inside its own update (`EntityBoat.updateFallState`,
/// java18 `:531-564`, java17 `:474-507`), before the rider's own one seats it on where the boat
/// went. So `EntityLivingBase.fall` (java18 `:1151-1172`, java17 `:979-1001`) plays its sounds
/// where the rider sat before the boat's last move, and looks for the ground under that seat: a
/// boat that comes down fast is heard without the thump. The seat is 0.65 under the bottom of a
/// 1.8.9 boat and 0.5 under that of a 1.7.10 one, so a last move of 0.775 tells the two apart.
#[test]
fn a_landing_boat_is_heard_where_its_rider_sat() {
    for version in VERSIONS {
        for (last_move, thumps) in [(0.65, true), (0.775, !version.is_1_7_10()), (0.875, false)] {
            let Some((mut client, _dir, to_game, _to_net)) = joined(version) else {
                return;
            };
            let what = format!("{version}, {last_move}");
            let boat = boat_above_a_floor(&mut client, &to_game, 4.0 * 0.9 + last_move);
            let mut landed = None;
            for _ in 0..6 {
                // The tick's own 0.04 down comes on top.
                let fall = DVec3::new(0.0, -0.9 + 0.039_999_999_105_930_33, 0.0);
                let ecs = &session(&mut client).state().world.ecs;
                ecs.get::<&mut mc_world::Velocity>(boat).expect("boat").0 = fall;
                let seat = session(&mut client).predictor().expect("player").state.pos;
                client.audio.clear_recent();
                client.tick(&MoveInput::default());
                let heard = fall_sounds(&client);
                if !heard.is_empty() {
                    let now = session(&mut client).predictor().expect("player").state.pos;
                    assert!(now.y < seat.y - 0.6, "{what}: the boat took him along");
                    landed = Some((seat, heard));
                    break;
                }
            }
            let (seat, heard) = landed.expect("the boat lands and is heard");
            let mut expected = vec![("game.player.hurt.fall.small".to_owned(), Some(seat))];
            if thumps {
                expected.push(("step.stone".to_owned(), Some(seat)));
            }
            assert_eq!(heard, expected, "{what}");
        }
    }
}

/// A piston that pushes a falling boat down onto the floor lands it as its own move would:
/// `TileEntityPiston` calls `moveEntity` (java18 `:97-145`, java17 `:86-118`), and that calls
/// `updateFallState`. The rider hears it where he sits by then, after the tick's entities.
#[test]
fn a_boat_that_a_piston_lands_is_heard() {
    for version in VERSIONS {
        let Some((mut client, _dir, to_game, _to_net)) = joined(version) else {
            return;
        };
        let boat = boat_above_a_floor(&mut client, &to_game, 4.0 * 0.9 + 0.45);
        let step = |client: &mut Client, by: f64| {
            let fall = DVec3::new(0.0, -by + 0.039_999_999_105_930_33, 0.0);
            let ecs = &session(client).state().world.ecs;
            ecs.get::<&mut mc_world::Velocity>(boat).expect("boat").0 = fall;
            client.audio.clear_recent();
            client.tick(&MoveInput::default());
            fall_sounds(client)
        };
        for _ in 0..4 {
            assert_eq!(step(&mut client, 0.9), [], "{version}: in the air");
        }
        // Facing down over the boat's side, clear of its rider.
        let base = BlockPos::new(8, 66, 8);
        let down = mc_math::Facing::Down.index();
        let piston = mc_data::BlockId(mc_world::tileent::PISTON_ID);
        let world = &mut session(&mut client).state_mut().world;
        mc_physics::scene::set_block(world, base, BlockState::new(piston, down));
        client.react_to_block_action(&s2c47::BlockAction {
            position: base,
            data1: 0,
            data2: down,
            block_id: i32::from(mc_world::tileent::PISTON_ID),
        });
        // It hangs while the head comes out, half a block a tick.
        assert_eq!(step(&mut client, 0.0), [], "{version}: above the boat");
        let heard = step(&mut client, 0.0);
        let ecs = &session(&mut client).state().world.ecs;
        let y = ecs.get::<&mc_world::Position>(boat).expect("boat").0.y;
        assert_eq!(y, 64.0, "{version}: the piston pushed it onto the floor");
        let seat = session(&mut client).predictor().expect("player").state.pos;
        let expected = [
            ("game.player.hurt.fall.small".to_owned(), Some(seat)),
            ("step.stone".to_owned(), Some(seat)),
        ];
        assert_eq!(heard, expected, "{version}");
    }
}

/// The eight drowning bubbles start at `posY` (java17 `entity/EntityLivingBase.java:219`, java18
/// `:312`): the 1.7.10 player's eye, the 1.8.9 player's feet.
#[test]
fn the_drowning_bubbles_start_at_each_versions_pos_y() {
    for version in VERSIONS {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        pool(&mut client);
        let feet = DVec3::new(0.5, 60.0, 0.5);
        place(&mut client, feet);
        session(&mut client)
            .state_mut()
            .local
            .metadata
            .set(1, MetadataValue::Short(-19));
        let base = if version.is_1_7_10() {
            DVec3::new(feet.x, feet.y + f64::from(1.62_f32), feet.z)
        } else {
            feet
        };
        let mut random = mc_math::JavaRandom::new(0);
        let expected: Vec<DVec3> = (0..8)
            .map(|_| {
                let x = random.next_f32() - random.next_f32();
                let y = random.next_f32() - random.next_f32();
                let z = random.next_f32() - random.next_f32();
                base + DVec3::new(f64::from(x), f64::from(y), f64::from(z))
            })
            .collect();
        client.respiration_rng = mc_math::JavaRandom::new(0);
        let before = client.particles.len();
        client.tick_air_supply();
        assert_eq!(client.player_hud.air, 0, "{version}");
        let bubbles: Vec<DVec3> = client.particles.particles()[before..]
            .iter()
            .map(|bubble| bubble.pos)
            .collect();
        assert_eq!(bubbles, expected, "{version}");
    }
}

/// The eating crumbs (java17 `entity/player/EntityPlayer.java:357`) and a broken item's cracks
/// (`entity/EntityLivingBase.java:876`) start at `posY + getEyeHeight()`: with the same random
/// draws, every 1.7.10 particle is 0.12 above its 1.8.9 twin.
#[test]
fn eating_crumbs_and_broken_item_cracks_start_at_each_versions_eye_level() {
    let feet = DVec3::new(0.5, 64.0, 0.5);
    let mut runs = Vec::new();
    for version in VERSIONS {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        place(&mut client, feet);
        client.item_use_rng = mc_math::JavaRandom::new(1);
        client.item_use_math_rng = mc_math::JavaRandom::new(2);
        client.bow_break_world_rng = mc_math::JavaRandom::new(3);
        client.bow_break_entity_rng = mc_math::JavaRandom::new(4);
        client.particles.clear();
        let apple = ItemStack {
            item_id: 260,
            count: 1,
            damage: 0,
            nbt: None,
        };
        client.emit_local_item_use_presentation(&apple, ItemUseAction::Eat, 5);
        let bow = ItemStack {
            item_id: 261,
            ..apple
        };
        client.emit_local_broken_bow_presentation(&bow);
        let positions: Vec<DVec3> = client
            .particles
            .particles()
            .iter()
            .map(|particle| particle.pos)
            .collect();
        assert_eq!(positions.len(), 10, "{version}: five crumbs, five cracks");
        runs.push(positions);
    }
    let lift = eye_level(GameVersion::V1_7_10, feet).y - eye_level(GameVersion::V1_8_9, feet).y;
    for (v5, v47) in runs[0].iter().zip(&runs[1]) {
        assert_eq!((v5.x, v5.z), (v47.x, v47.z));
        assert!(
            (v5.y - v47.y - lift).abs() < 1e-9,
            "{v5:?} is not 0.12 above {v47:?}"
        );
    }
}

/// java17 `EntityLivingBase.onEntityUpdate` (`entity/EntityLivingBase.java:204-234`):
/// `if (isEntityAlive() && isInsideOfMaterial(water)) { ... } else setAir(300)`, so a dead
/// player's air is 300 again. java18 (`entity/EntityLivingBase.java:295-326`) resets it only
/// while the player is alive and leaves a dead player's air where it was.
#[test]
fn a_dead_1_7_10_player_gets_its_air_back() {
    for version in VERSIONS {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        pool(&mut client);
        place(&mut client, DVec3::new(0.5, 60.0, 0.5));
        let local = &mut session(&mut client).state_mut().local;
        local.health = 0.0;
        local.metadata.set(1, MetadataValue::Short(120));
        client.tick_air_supply();
        assert!(
            client.player_hud.underwater,
            "{version}: the bubbles still show"
        );
        let expected = if version.is_1_7_10() { 300 } else { 120 };
        assert_eq!(client.player_hud.air, expected, "{version}");
        let metadata = &session(&mut client).state().local.metadata;
        assert_eq!(
            i32::from(Watched::new(TrackedKind::Player, metadata).air()),
            expected,
            "{version}: the watched value"
        );
    }
}

fn in_portal(client: &mut Client) {
    session(client)
        .predictor_mut()
        .expect("player")
        .state
        .in_portal = true;
}

fn open_pause(client: &mut Client) {
    client.show_screen(Some(Ui::Pause(Box::new(PauseScreen::new()))));
}

fn open_options(client: &mut Client) {
    open_pause(client);
    client.handle_action(Action::OpenOptions);
}

fn open_sign(client: &mut Client) {
    let editor = EditSignScreen::new(BlockPos::new(0, 64, 0), Default::default());
    client.show_screen(Some(Ui::EditSign(Box::new(editor))));
}

fn open_chat(client: &mut Client) {
    let chat = ChatScreen::new("", 0, &client.font);
    client.show_screen(Some(Ui::Chat(Box::new(chat))));
}

fn open_chest(client: &mut Client) {
    let lowered = open_window_v47(&s2c5::OpenWindow {
        window_id: 3,
        inventory_type: 0,
        title: String::new(),
        slot_count: 27,
        use_provided_title: false,
        entity_id: 0,
    })
    .expect("a chest");
    client.react_to_window(&WindowEvent::Open(lowered));
}

fn open_mod_menu(client: &mut Client) {
    client.open_mod_menu(Instant::now());
}

fn open_book(client: &mut Client) {
    let book = ItemStack {
        item_id: 386,
        count: 1,
        damage: 0,
        nbt: None,
    };
    client.show_screen(Some(Ui::Book(Box::new(BookScreen::new(book, "Dev", true)))));
}

fn open_command_block(client: &mut Client) {
    let target = CommandBlockTarget::Block {
        position: BlockPos::new(0, 64, 0),
    };
    let editor = CommandBlockScreen::new(target, "", false, None);
    client.show_screen(Some(Ui::CommandBlock(Box::new(editor))));
}

fn open_replay_browser(client: &mut Client) {
    client.open_replay_browser();
}

/// A screen, how to open it, and whether a portal closes it in (1.7.10, 1.8.9).
type PortalCase = (&'static str, fn(&mut Client), (bool, bool));

/// Standing in a portal, java17 closes whatever screen is open
/// (`client/entity/EntityPlayerSP.java:120-125`), java18 only a screen whose
/// `doesGuiPauseGame()` is false (`client/entity/EntityPlayerSP.java:734-739`): a container or
/// the chat, not the pause menu, the options or the sign editor. `displayGuiScreen(null)` sends
/// nothing itself: a container closes locally with no C0D (only
/// `EntityClientPlayerMP.closeScreen` sends one, `client/entity/EntityClientPlayerMP.java:
/// 202-206`), and the sign editor's `onGuiClosed` sends its C12 (`client/gui/inventory/
/// GuiEditSign.java:37-48`); the book and the command block close silently. The mod menu and the
/// replay browser are the client's own and keep 1.8.9's rule.
#[test]
fn a_1_7_10_portal_closes_every_vanilla_screen() {
    let cases: [PortalCase; 9] = [
        ("pause", open_pause, (true, false)),
        ("options", open_options, (true, false)),
        ("sign", open_sign, (true, false)),
        ("book", open_book, (true, false)),
        ("command block", open_command_block, (true, false)),
        ("chat", open_chat, (true, true)),
        ("chest", open_chest, (true, true)),
        ("mod menu", open_mod_menu, (false, false)),
        ("replay browser", open_replay_browser, (false, false)),
    ];
    for version in VERSIONS {
        let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
            return;
        };
        for (name, open, (closes_1_7_10, closes_1_8_9)) in cases {
            client.show_screen(None);
            open(&mut client);
            assert!(!matches!(client.ui, Ui::InGame), "{version} {name}: opened");
            sent(&mut to_net);
            in_portal(&mut client);
            client.tick_portal_prologue();
            let closed = if version.is_1_7_10() {
                closes_1_7_10
            } else {
                closes_1_8_9
            };
            assert_eq!(
                matches!(client.ui, Ui::InGame),
                closed,
                "{version} {name}: {}",
                client.ui.name()
            );
            let packets = sent(&mut to_net);
            assert!(
                !packets.iter().any(|packet| matches!(
                    packet,
                    Sent::V47(C2SPlay::CloseWindow(_)) | Sent::V5(C2SPlay5::CloseWindow(_))
                )),
                "{version} {name}: no C0D"
            );
            match (name, closed) {
                ("sign", true) => assert!(
                    matches!(packets.as_slice(), [Sent::V5(C2SPlay5::UpdateSign(_))]),
                    "{version} {name}: {packets:?}"
                ),
                _ => assert!(packets.is_empty(), "{version} {name}: {packets:?}"),
            }
        }
    }
}

/// The rest of the 1.7.10 portal rule: a server pack's progress screen (`GuiScreenWorking`)
/// closes and its download goes on, an options screen leaves no parent behind, and a dead player
/// gets the death screen again (`Minecraft.displayGuiScreen`, `client/Minecraft.java:750-788`),
/// all without a packet. 1.8.9 keeps the first two open (they pause the game) and rebuilds the
/// death screen too (`GuiGameOver` does not pause).
#[test]
fn a_1_7_10_portal_also_closes_the_pack_progress_and_options_and_rebuilds_the_death_screen() {
    for version in VERSIONS {
        let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
            return;
        };
        let v5 = version.is_1_7_10();

        client.show_screen(None);
        client.begin_server_resource_pack_progress();
        client.pending_server_resource_pack_hash = Some(String::new());
        sent(&mut to_net);
        in_portal(&mut client);
        client.tick_portal_prologue();
        assert_eq!(
            matches!(client.ui, Ui::InGame),
            v5,
            "{version}: pack progress"
        );
        assert_eq!(client.server_pack_progress.is_none(), v5, "{version}");
        assert!(
            client.pending_server_resource_pack_hash.is_some(),
            "{version}: the download goes on"
        );

        client.drop_server_resource_pack_progress();
        client.show_screen(None);
        open_options(&mut client);
        in_portal(&mut client);
        client.tick_portal_prologue();
        assert_eq!(matches!(client.ui, Ui::InGame), v5, "{version}: options");
        assert_eq!(client.options_parents.is_empty(), v5, "{version}");

        client.show_screen(None);
        session(&mut client).state_mut().local.health = 0.0;
        client.show_screen(None);
        assert!(matches!(client.ui, Ui::GameOver(_)), "{version}");
        in_portal(&mut client);
        client.tick_portal_prologue();
        assert!(matches!(client.ui, Ui::GameOver(_)), "{version}: death");
        let packets = sent(&mut to_net);
        assert!(packets.is_empty(), "{version}: {packets:?}");
    }
}

/// Block spawners (java17 `MobSpawnerBaseLogic.isActivated`,
/// `tileentity/MobSpawnerBaseLogic.java:57-60`) and the enchanting table
/// (`tileentity/TileEntityEnchantmentTable.java:48`) find players with `World.getClosestPlayer`
/// (`world/World.java:3248-3266`), which measures `posY`: with the feet 17 under a spawner's
/// centre and the 1.7.10 eye 15.38 under it, the 1.7.10 player starts it and the 1.8.9 one, whose
/// feet java18 measures, does not.
#[test]
fn block_spawners_measure_each_versions_pos_y() {
    for version in VERSIONS {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        place(&mut client, DVec3::new(0.5, 47.5, 0.5));
        let spawner = BlockPos::new(0, 64, 0);
        let world = &mut session(&mut client).state_mut().world;
        let block = BlockState::new(block_by_name("mob_spawner").expect("spawner"), 0);
        mc_physics::scene::set_block(world, spawner, block);
        assert!(world.tile_entity_or_create(spawner).is_some());
        client.tick_tile_entities();
        let rotation = session(&mut client)
            .state()
            .world
            .tile_entity(spawner)
            .and_then(|tile| tile.spawner())
            .expect("the spawner")
            .mob_rotation;
        assert_eq!(rotation > 0.0, version.is_1_7_10(), "{version}: {rotation}");
    }
}

/// java17 `RenderGlobal.doSpawnParticle` (`client/renderer/RenderGlobal.java:1836-1880`) culls a
/// particle more than 16 blocks from the player's `posY`, its eye; java18
/// (`RenderGlobal.spawnEntityFX:2081-2098`) from its feet. The potion swirls of chickens standing
/// 16.5 above the feet, 14.88 above the 1.7.10 eye, show in a 1.7.10 session's tick and not in a
/// 1.8.9 one's.
#[test]
fn remote_potion_swirls_are_culled_from_each_versions_pos_y() {
    let feet = DVec3::new(0.5, 64.0, 0.5);
    for version in VERSIONS {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        place(&mut client, feet);
        let state = session(&mut client).state_mut();
        state.world.load_empty_chunk(mc_math::ChunkPos::new(0, 0));
        let mut metadata = mc_world::entity::Metadata::new();
        metadata.set(7, MetadataValue::Int(0x00ff_0000));
        for id in 60..76 {
            state.entities.spawn(
                &mut state.world,
                id,
                TrackedKind::Type(mc_data::EntityType::Chicken),
                None,
                [16, 64 * 32 + 528, 16],
                0.0,
                0.0,
                DVec3::ZERO,
                metadata.clone(),
            );
        }
        *client.particles.rng_mut() = mc_math::JavaRandom::new(3);
        client.tick(&MoveInput::default());
        let swirls = client
            .particles
            .particles()
            .iter()
            .filter(|particle| particle.pos.y > feet.y + 10.0)
            .count();
        assert_eq!(swirls > 0, version.is_1_7_10(), "{version}: {swirls}");
    }
}

/// A wither's head smoke (java17 `EntityWither.onLivingUpdate`, `World.spawnParticle` at
/// `entity/boss/EntityWither.java:201`) is culled from the same origin. With the wither 13.8125
/// above the feet, its middle head's smoke is about 16.8 above the feet and 15.2 above the 1.7.10
/// eye, its side heads' 16.07 and 14.45 away: from the same random draws, a 1.7.10 player sees all
/// three, more than a 1.8.9 player does.
#[test]
fn wither_smoke_is_culled_from_each_versions_pos_y() {
    let feet = DVec3::new(0.5, 64.0, 0.5);
    let mut shown = Vec::new();
    for version in VERSIONS {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        place(&mut client, feet);
        let state = session(&mut client).state_mut();
        state.world.load_empty_chunk(mc_math::ChunkPos::new(0, 0));
        let mut metadata = mc_world::entity::Metadata::new();
        metadata.set(20, MetadataValue::Int(0));
        state.entities.spawn(
            &mut state.world,
            70,
            TrackedKind::Type(mc_data::EntityType::WitherBoss),
            None,
            [16, 64 * 32 + 442, 16],
            0.0,
            0.0,
            DVec3::ZERO,
            metadata,
        );
        *state.entities.particle_random_mut(70).expect("the wither") = mc_math::JavaRandom::new(5);
        let before = client.particles.len();
        client.tick_wither_particles();
        shown.push(client.particles.len() - before);
    }
    if let [seventeen, eighteen] = shown[..] {
        assert_eq!(seventeen, 3, "1.7.10: {shown:?}");
        assert!(eighteen < seventeen, "1.8.9: {shown:?}");
    }
}

/// java17 `handleCollectItem` (`client/network/NetHandlerPlayClient.java:658-682`) flies a
/// collected item to the collector's `posY - 0.5F`, java18 (`:841`) to its `posY + 0.5F`: the
/// item the 1.7.10 player picks up ends its flight 1.12 above its feet (its eye less half a
/// block), the 1.8.9 player's half a block above them.
#[test]
fn a_picked_up_item_flies_to_each_versions_collector_height() {
    let feet = DVec3::new(0.5, 64.0, 0.5);
    for version in VERSIONS {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        place(&mut client, feet);
        let state = session(&mut client).state_mut();
        state.world.load_empty_chunk(mc_math::ChunkPos::new(0, 0));
        state.entities.spawn(
            &mut state.world,
            41,
            TrackedKind::Type(mc_data::EntityType::Item),
            None,
            [80, 64 * 32, 16],
            0.0,
            0.0,
            DVec3::ZERO,
            mc_world::entity::Metadata::new(),
        );
        assert!(state
            .entities
            .capture_item_collected_source(&state.world, 41));
        client.react(&ClientEvent::ItemCollected {
            collected: 41,
            collector: 27,
        });
        let mut effect = client
            .pickup_effects
            .last()
            .cloned()
            .expect("the item flies");
        // The last frame of the last tick: the flight's end.
        effect.age = 2;
        let end = crate::app::entrender::pickup_effect_position(&effect, 1.0);
        let lift = if version.is_1_7_10() {
            f64::from(1.62_f32) - 0.5
        } else {
            0.5
        };
        let expected = DVec3::new(feet.x, feet.y + lift, feet.z);
        assert!((end - expected).length() < 1e-9, "{version}: {end:?}");
    }
}

/// The C12 of a sign the portal closes leaves inside the player's tick, before that tick's
/// movement packet: java17's `onLivingUpdate` runs before `sendMotionUpdates`
/// (`client/entity/EntityClientPlayerMP.java:68-84`).
#[test]
fn a_portal_closed_1_7_10_sign_sends_its_lines_before_the_movement_packet() {
    let Some((mut client, _dir, _to_game, mut to_net)) = joined(GameVersion::V1_7_10) else {
        return;
    };
    place(&mut client, DVec3::new(0.5, 64.0, 0.5));
    // The first tick adds the player to its chunk; `onUpdate` (and so the portal block) runs
    // from the second.
    client.tick(&MoveInput::default());
    open_sign(&mut client);
    sent(&mut to_net);
    in_portal(&mut client);
    client.tick(&MoveInput::default());
    assert!(matches!(client.ui, Ui::InGame), "{}", client.ui.name());
    let packets = sent(&mut to_net);
    let position = |wanted: fn(&Sent) -> bool| packets.iter().position(wanted);
    let sign = position(|p| matches!(p, Sent::V5(C2SPlay5::UpdateSign(_))));
    let movement = position(|p| {
        matches!(
            p,
            Sent::V5(
                C2SPlay5::Player(_)
                    | C2SPlay5::PlayerPosition(_)
                    | C2SPlay5::PlayerLook(_)
                    | C2SPlay5::PlayerPositionAndLook(_)
            )
        )
    });
    assert!(
        matches!((sign, movement), (Some(sign), Some(movement)) if sign < movement),
        "{packets:?}"
    );
}

/// The drops of one rain pass around `centre`, as the client's next pass samples them.
fn rain_drops(client: &Client, centre: DVec3) -> usize {
    let session = client.session.as_ref().expect("joined");
    mc_render::sky::add_rain_particles(
        &session.state().world,
        centre,
        i64::from(client.tick as i32),
        client.settings.fancy_graphics,
        client.settings.particles,
        session.state().env.rain_strength,
        client.rain_sound_counter,
    )
    .effects
    .iter()
    .filter(|effect| matches!(effect, mc_world::world::AmbientEffect::Particle(_)))
    .count()
}

/// java17 `EntityRenderer.addRainParticles` (`client/renderer/EntityRenderer.java:1358-1430`)
/// samples rain impacts within 10 blocks of the block at the player's `posX/posY/posZ`, the
/// eye's, and adds every drop straight to the effect renderer: no 16-block cull and no
/// particle-setting coin. java18 (`:1511-1584`, the control) samples around the feet's block
/// and spawns through the gate. Under a roof 11 blocks above the feet's block and 10 above the
/// eye's, with particles "Decreased", a 1.7.10 session draws every drop of the pass around the
/// eye and a 1.8.9 session none.
#[test]
fn a_1_7_10_rain_pass_is_centred_on_the_eye_and_drawn_ungated() {
    let feet = DVec3::new(0.5, 64.0, 0.5);
    let eye = DVec3::new(feet.x, feet.y + f64::from(1.62_f32), feet.z);
    for version in VERSIONS {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        place(&mut client, feet);
        let stone = BlockState::new(block_by_name("stone").expect("stone"), 0);
        let state = session(&mut client).state_mut();
        let (from, to) = (BlockPos::new(-10, 74, -10), BlockPos::new(10, 74, 10));
        mc_physics::scene::fill(&mut state.world, from, to, stone);
        state.env.rain_strength = 1.0;
        client.settings.fancy_graphics = true;
        client.settings.particles = 1;
        let (around_eye, around_feet) = (rain_drops(&client, eye), rain_drops(&client, feet));
        assert!(around_eye > 0, "{version}: no drop under the roof");
        assert_eq!(
            around_feet, 0,
            "{version}: the roof is out of the feet's window"
        );
        let before = client.particles.len();
        client.tick_rain_particles();
        let drawn = client.particles.len() - before;
        let expected = if version.is_1_7_10() { around_eye } else { 0 };
        assert_eq!(drawn, expected, "{version}");
    }
}

/// A server's text prompt: S23 turns a block into a sign, S33 fills its lines, S36 opens the
/// editor on it, in one batch. In java18 and java17 alike `Chunk.setBlockState` creates the
/// `TileEntitySign` with the block, `handleUpdateSign` copies the lines into it and
/// `handleSignEditorOpen` reuses it, so the editor opens on the server's lines (1.7.10 sends
/// them as plain strings). A standing and a wall sign; then an S33 and S36 at stone, where the
/// lines are refused ("Unable to locate sign") and the editor opens on a blank detached sign,
/// leaving the stone alone.
#[test]
fn a_server_text_prompt_opens_the_editor_on_its_lines_in_each_version() {
    let shown = ["", "^^^^^^^^^^^^^^^", "Enter a name", "for the shop"].map(str::to_owned);
    let prompt = BlockPos::new(3, 70, 5);
    let stone = BlockPos::new(4, 70, 5);
    for version in VERSIONS {
        let Some((mut client, _dir, to_game, _to_net)) = joined(version) else {
            return;
        };
        {
            let world = &mut session(&mut client).state_mut().world;
            world.load_empty_chunk(mc_math::ChunkPos::new(0, 0));
            let block = BlockState::new(block_by_name("stone").expect("stone"), 0);
            world.set_block(stone, block);
        }
        // S23 (unless `block` is `None`), S33 and S36 at `at`, in `version`'s packets, then the
        // frame poll and the tick's 1.7.10 drain.
        let deliver = |client: &mut Client, at: BlockPos, block: Option<(u16, u8)>| {
            let mut packets = Vec::new();
            match version {
                GameVersion::V1_8_9 => {
                    if let Some((id, meta)) = block {
                        packets.push(ToGame::Packet(S2CPlay::BlockChange(s2c47::BlockChange {
                            position: at,
                            block_state_id: i32::from(id) << 4 | i32::from(meta),
                        })));
                    }
                    let lines = [
                        r#""""#.to_owned(),
                        r#"{"text":"^^^^^^^^^^^^^^^"}"#.to_owned(),
                        r#"{"extra":["Enter a name"],"text":""}"#.to_owned(),
                        r#"{"text":"for the shop"}"#.to_owned(),
                    ];
                    packets.push(ToGame::Packet(S2CPlay::UpdateSign(s2c47::UpdateSign {
                        position: at,
                        lines,
                    })));
                    packets.push(ToGame::Packet(S2CPlay::SignEditorOpen(
                        s2c47::SignEditorOpen { position: at },
                    )));
                }
                GameVersion::V1_7_10 => {
                    if let Some((id, meta)) = block {
                        packets.push(ToGame::PacketV5(Box::new(S2CPlay5::BlockChange(
                            s2c5::BlockChange {
                                x: at.x,
                                y: at.y as u8,
                                z: at.z,
                                block_id: i32::from(id),
                                metadata: meta,
                            },
                        ))));
                    }
                    packets.push(ToGame::PacketV5(Box::new(S2CPlay5::UpdateSign(
                        s2c5::UpdateSign {
                            x: at.x,
                            y: at.y as i16,
                            z: at.z,
                            lines: shown.clone(),
                        },
                    ))));
                    packets.push(ToGame::PacketV5(Box::new(S2CPlay5::SignEditorOpen(
                        s2c5::SignEditorOpen {
                            x: at.x,
                            y: at.y,
                            z: at.z,
                        },
                    ))));
                }
            }
            for packet in packets {
                to_game.try_send(packet).expect("room");
            }
            client.poll_in_place();
            client.drain_v5_in_world(&mut Camera::default());
        };

        for block in [(63, 8), (68, 3)] {
            deliver(&mut client, prompt, Some(block));
            let Ui::EditSign(screen) = &client.ui else {
                panic!("{version} {block:?}: no sign editor, {}", client.ui.name());
            };
            assert_eq!(screen.position(), prompt, "{version} {block:?}");
            assert_eq!(
                screen.raw_lines(),
                shown,
                "{version} {block:?}: the editor must open on the server's lines"
            );
            let world = &session(&mut client).state().world;
            let placed = world.block_at(prompt);
            assert_eq!((placed.block().0, placed.meta()), block, "{version}");
            assert!(
                world
                    .tile_entity(prompt)
                    .and_then(mc_world::TileEntity::sign)
                    .is_some(),
                "{version} {block:?}: the S23 sign owns a live tile"
            );
            client.show_screen(None);
        }

        deliver(&mut client, stone, None);
        let Ui::EditSign(screen) = &client.ui else {
            panic!(
                "{version}: no sign editor at the stone, {}",
                client.ui.name()
            );
        };
        assert_eq!(screen.position(), stone, "{version}");
        assert_eq!(screen.raw_lines(), <[String; 4]>::default(), "{version}");
        let world = &session(&mut client).state().world;
        assert_eq!(world.block_at(stone).block().0, 1, "{version}");
        assert!(world.tile_entity(stone).is_none(), "{version}");
        client.show_screen(None);
    }
}
