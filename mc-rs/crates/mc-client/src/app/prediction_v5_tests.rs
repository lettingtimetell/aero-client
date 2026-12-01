//! A real `Client` (skipped without the vanilla jar) with a 1.7.10 session, each test with the
//! same click in a 1.8.9 session as its negative control where 1.8.9 differs.

use super::*;
use crate::net::{ToGame, ToNet};
use mc_protocol::play::C2SPlay;
use mc_version::GameVersion;

/// One packet the client queued, in either form.
#[derive(Debug)]
enum Sent {
    V47(C2SPlay),
    V5(C2SPlay5),
}

fn drained(to_net: &mut tokio::sync::mpsc::UnboundedReceiver<ToNet>) -> Vec<Sent> {
    let mut out = Vec::new();
    while let Ok(message) = to_net.try_recv() {
        match message {
            ToNet::Send(packet) => out.push(Sent::V47(packet)),
            ToNet::SendV5(packet) => out.push(Sent::V5(packet)),
            ToNet::Disconnect => {}
        }
    }
    out
}

/// The 1.7.10 C07s among `sent`, as `(status, x, y, z, face)`.
fn diggings(sent: &[Sent]) -> Vec<(u8, i32, u8, i32, u8)> {
    sent.iter()
        .filter_map(|sent| match sent {
            Sent::V5(C2SPlay5::PlayerDigging(dig)) => {
                Some((dig.status, dig.x, dig.y, dig.z, dig.face))
            }
            _ => None,
        })
        .collect()
}

/// The swings among `sent`. A 1.7.10 session builds its C0A at send time with the player's entity
/// id, so the swing arrives in the protocol-5 form.
fn swings(sent: &[Sent]) -> usize {
    sent.iter()
        .filter(|sent| {
            matches!(
                sent,
                Sent::V47(C2SPlay::Animation(_)) | Sent::V5(C2SPlay5::Animation(_))
            )
        })
        .count()
}

fn placements(sent: &[Sent]) -> usize {
    sent.iter()
        .filter(|sent| matches!(sent, Sent::V47(C2SPlay::PlayerBlockPlacement(_))))
        .count()
}

fn state(name: &str, meta: u8) -> mc_data::BlockState {
    mc_data::BlockState::new(mc_data::block_by_name(name).expect(name), meta)
}

fn stack(id: i16, count: i32, damage: i16) -> mc_protocol::ItemStack {
    mc_protocol::ItemStack {
        item_id: id,
        count,
        damage,
        nbt: None,
    }
}

/// The block the tests click, under the crosshair from above.
const TARGET: mc_math::BlockPos = mc_math::BlockPos::new(3, 65, 4);

/// A real client whose session plays `version`, its feet at `(0.5, 64, 0.5)` facing +Z, with
/// `blocks` in a blank world, `held` in the first hotbar slot and the crosshair on the top face
/// of [`TARGET`], as the 1.7.10 click tests set it up.
fn client_with(
    version: GameVersion,
    blocks: &[(mc_math::BlockPos, mc_data::BlockState)],
    held: Option<mc_protocol::ItemStack>,
) -> Option<(
    Client,
    tempfile::TempDir,
    tokio::sync::mpsc::UnboundedReceiver<ToNet>,
)> {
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
    let mut world = mc_render::terrain::fixture::blank_world(1);
    for &(pos, block) in blocks {
        world.set_block(pos, block);
    }
    let (handle, to_game, mut to_net) = crate::net::channel::NetHandle::new_pair();
    let mut session = Session::with_version(handle, JoinSettings::default(), version);
    to_game
        .try_send(ToGame::Packet(mc_protocol::play::S2CPlay::JoinGame(
            mc_protocol::play::s2c::JoinGame {
                entity_id: 1,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 2,
                max_players: 20,
                level_type: "default".into(),
                reduced_debug_info: false,
            },
        )))
        .expect("channel");
    session.poll(16);
    session.tick(&MoveInput::default());
    let feet = DVec3::new(0.5, 64.0, 0.5);
    if let Some(predictor) = session.predictor_mut() {
        predictor.state.set_position(feet);
        // A 1.7.10 player's eye-level `posY` follows (a no-op for a 1.8.9 predictor).
        let _ = predictor.set_position_v5(
            feet.x,
            feet.y + f64::from(mc_physics::v5::PLAYER_Y_OFFSET),
            feet.z,
        );
        predictor.state.prev_pos = feet;
        predictor.state.yaw = 0.0;
        predictor.state.pitch = 0.0;
    }
    session.state_mut().world = world;
    client.session = Some(session);
    client.ui = Ui::InGame;
    client.player_hud.selected_slot = 0;
    if let Some(held) = held {
        client
            .player_container
            .set_slot_contents(HOTBAR_SLOT_OFFSET, Some(held));
        client.refresh_hotbar();
    }
    client.hit = HitResult::Block(interact::BlockHit {
        pos: TARGET,
        face: mc_math::Facing::Up,
        hit_vec: DVec3::new(3.5, 66.0, 4.5),
    });
    let _ = drained(&mut to_net);
    Some((client, dir, to_net))
}

/// java17 `EntityPlayerSP.displayGUIBook` (`client/entity/EntityPlayerSP.java:351-363`) opens a
/// written book read-only on a right click; java18 opens it only for the server's `MC|BOpen`.
#[test]
fn a_written_book_opens_read_only_in_1_7_10() {
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let book = stack(387, 1, 0);
        let Some((mut client, _dir, mut to_net)) = client_with(version, &[], Some(book)) else {
            return;
        };
        client.hit = HitResult::Miss;
        client.right_click_mouse();
        let sent = drained(&mut to_net);
        assert_eq!(
            placements(&sent),
            1,
            "{version:?}: the untargeted C08: {sent:?}"
        );
        if version.is_1_7_10() {
            let Ui::Book(screen) = &client.ui else {
                panic!("1.7.10 opens the book");
            };
            assert!(!screen.is_unsigned(), "read-only");
        } else {
            assert!(
                matches!(client.ui, Ui::InGame),
                "negative control: 1.8.9 waits for MC|BOpen"
            );
        }
    }
}

/// The book screen opens inside the tick's input (the use key's `rightClickMouse`), so the same
/// tick's `sendClickBlockToController(false)` aborts a dig in progress (`C07(1, x, y, z, -1)`),
/// with the attack still held.
#[test]
fn a_written_book_opened_mid_dig_aborts_the_dig_in_1_7_10() {
    use mc_render::input::keys as bind;

    let blocks = [(TARGET, state("stone", 0))];
    let book = stack(387, 1, 0);
    let Some((mut client, _dir, mut to_net)) =
        client_with(GameVersion::V1_7_10, &blocks, Some(book))
    else {
        return;
    };
    client.send_click_block_to_controller(true);
    assert!(client.controller.hitting_block().is_some());
    let _ = drained(&mut to_net);
    let mut keys = client.settings.keys.clone();
    let attack = keys.get(bind::ATTACK).expect("attack binding").binding();
    keys.set_state(attack, true);
    while keys.take_pressed(bind::ATTACK) {}
    let use_item = keys.get(bind::USE_ITEM).expect("use binding").binding();
    keys.set_state(use_item, true);
    client.handle_game_input(&InputState::new(), &mut keys);
    let sent = drained(&mut to_net);
    assert!(matches!(client.ui, Ui::Book(_)), "{sent:?}");
    assert_eq!(diggings(&sent), vec![(1, 3, 65, 4, 0xFF)], "{sent:?}");
    assert!(client.controller.hitting_block().is_none());
}

/// java17 `EntityPlayer.canPlayerEdit` passes for any held stack, so a bucket fills in adventure
/// mode (`allowEdit` false); the 1.8.9 model asks the stack's `CanPlaceOn` and leaves the water.
#[test]
fn a_bucket_fills_in_adventure_mode_in_1_7_10() {
    let water = mc_math::BlockPos::new(0, 63, 2);
    let blocks = [(water, state("water", 0))];
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, _to_net)) =
            client_with(version, &blocks, Some(stack(325, 1, 0)))
        else {
            return;
        };
        if let Some(session) = client.session.as_mut() {
            session.state_mut().local.abilities.allow_edit = false;
            if let Some(predictor) = session.predictor_mut() {
                predictor.state.pitch = 45.0;
            }
        }
        client.hit = HitResult::Miss;
        client.right_click_mouse();
        let world_water = client
            .session
            .as_ref()
            .map(|session| session.state().world.block_at(water));
        let held = client.held_item().map(|stack| stack.item_id);
        if version.is_1_7_10() {
            assert_eq!(world_water, Some(mc_data::BlockState::AIR));
            assert_eq!(held, Some(interact::WATER_BUCKET_ITEM_ID));
        } else {
            assert_eq!(
                world_water,
                Some(state("water", 0)),
                "negative control: 1.8.9"
            );
            assert_eq!(held, Some(interact::BUCKET_ITEM_ID));
        }
    }
}

/// java17 `BlockCake.func_150036_b`: the sixth bite removes the cake, from a right click and
/// from a left click; java18 leaves a seventh slice (metadata 6).
#[test]
fn the_sixth_bite_eats_the_cake_in_1_7_10() {
    let blocks = [(TARGET, state("cake", 5))];
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        for left in [false, true] {
            let Some((mut client, _dir, _to_net)) = client_with(version, &blocks, None) else {
                return;
            };
            client.player_hud.food = 10;
            client.player_hud.saturation = 1.0;
            if left {
                client.click_mouse();
            } else {
                client.right_click_mouse();
            }
            let cake = client
                .session
                .as_ref()
                .map(|session| session.state().world.block_at(TARGET));
            let expected = if version.is_1_7_10() {
                mc_data::BlockState::AIR
            } else {
                state("cake", 6)
            };
            assert_eq!(cake, Some(expected), "{version:?}, left click {left}");
            assert_eq!(client.player_hud.food, 12, "{version:?}, left click {left}");
        }
    }
}

/// java17 `Item.registerItems` gives the carrot 4 and the baked potato 6 (`item/Item.java:215`,
/// `:217`), java18 3 and 5 (`item/Item.java:901`, `:903`); bread is 5 in both. The finished eat
/// adds them on the client (`ItemFood.onItemUseFinish` -> `FoodStats.addStats`, java17
/// `util/FoodStats.java:18-27`): food plus the heal, saturation plus heal x 0.6 x 2.
#[test]
fn a_finished_eat_adds_1_7_10_food_values_in_1_7_10() {
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        for (name, heal_1_7_10, heal_1_8_9) in
            [("carrot", 4, 3), ("baked_potato", 6, 5), ("bread", 5, 5)]
        {
            let id = mc_data::item_by_name(name).expect(name).0;
            let food = stack(i16::try_from(id).expect("id fits"), 4, 0);
            let Some((mut client, _dir, _to_net)) = client_with(version, &[], Some(food.clone()))
            else {
                return;
            };
            client.player_hud.food = 10;
            client.player_hud.saturation = 0.0;
            let identity = client.held_item_identity().expect("a held identity");
            client
                .controller
                .set_item_in_use_at_slot(food, 32, 0, identity);
            client.finish_local_item_use();
            let heal = if version.is_1_7_10() {
                heal_1_7_10
            } else {
                heal_1_8_9
            };
            let expected = (10 + heal, heal as f32 * 0.6 * 2.0);
            assert_eq!(
                (client.player_hud.food, client.player_hud.saturation),
                expected,
                "{version:?} {name}"
            );
            let local = &client.session.as_ref().expect("session").state().local;
            assert_eq!(
                (local.food_level, local.saturation),
                expected,
                "{version:?} {name}"
            );
        }
    }
}

/// java17 `BlockDoor.onBlockActivated` consumes a click on an upper half whose lower half is not
/// a door and writes the block below (wool 0 -> 4); java18 refuses it, so an empty hand does not
/// swing.
#[test]
fn an_upper_door_half_consumes_the_click_in_1_7_10() {
    let blocks = [
        (TARGET.down(), state("wool", 0)),
        (TARGET, state("wooden_door", 8)),
    ];
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, mut to_net)) = client_with(version, &blocks, None) else {
            return;
        };
        client.right_click_mouse();
        let sent = drained(&mut to_net);
        let wool = client
            .session
            .as_ref()
            .map(|session| session.state().world.block_at(TARGET.down()));
        if version.is_1_7_10() {
            assert_eq!(swings(&sent), 1, "{sent:?}");
            assert_eq!(wool, Some(state("wool", 4)));
        } else {
            assert_eq!(swings(&sent), 0, "negative control: 1.8.9: {sent:?}");
            assert_eq!(wool, Some(state("wool", 0)));
        }
    }
}

/// java17 `ItemHoe.onItemUse` returns true on podzol: a swing and no second C08; the 1.8.9
/// model refuses it and falls back to the untargeted C08.
#[test]
fn a_hoe_on_podzol_swings_in_1_7_10() {
    let blocks = [(TARGET, state("dirt", 2))];
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, mut to_net)) =
            client_with(version, &blocks, Some(stack(292, 1, 0)))
        else {
            return;
        };
        client.right_click_mouse();
        let sent = drained(&mut to_net);
        if version.is_1_7_10() {
            assert_eq!((placements(&sent), swings(&sent)), (1, 1), "{sent:?}");
        } else {
            assert_eq!(
                (placements(&sent), swings(&sent)),
                (2, 0),
                "negative control: 1.8.9: {sent:?}"
            );
        }
    }
}

/// The 1.7.10 ladder rule through the whole right click: from the floor's top in a corner with
/// walls north and west, java17 `BlockLadder.onBlockPlaced` takes the north wall (3); java18
/// the west one (5).
#[test]
fn a_ladder_from_the_floor_takes_1_7_10s_wall() {
    let cell = TARGET.up();
    let blocks = [
        (TARGET, state("stone", 0)),
        (cell.relative(mc_math::Facing::North), state("stone", 0)),
        (cell.relative(mc_math::Facing::West), state("stone", 0)),
    ];
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, mut to_net)) =
            client_with(version, &blocks, Some(stack(65, 64, 0)))
        else {
            return;
        };
        client.right_click_mouse();
        let sent = drained(&mut to_net);
        let ladder = client
            .session
            .as_ref()
            .map(|session| session.state().world.block_at(cell));
        let expected = if version.is_1_7_10() { 3 } else { 5 };
        assert_eq!(
            ladder,
            Some(state("ladder", expected)),
            "{version:?}: {sent:?}"
        );
        assert_eq!(swings(&sent), 1, "{version:?}: {sent:?}");
    }
}

/// The face byte of every C08 the client queued (255 for the untargeted one).
fn placement_faces(sent: &[Sent]) -> Vec<u8> {
    sent.iter()
        .filter_map(|sent| match sent {
            Sent::V47(C2SPlay::PlayerBlockPlacement(placement)) => {
                Some(placement.placed_block_direction)
            }
            _ => None,
        })
        .collect()
}

/// java17 `ItemBlock.onItemUse` hands the placing player to `canPlaceEntityOnSide` as the entity
/// `checkNoEntityCollision` skips (`ItemBlock.java:93`), and on a snow layer of two layers it
/// fills the next cell where the pre-click test (`func_150936_a`, null entity) checked the snow's
/// own: stone put on such a snow layer goes into the cell above it even with the player standing
/// in that cell. java18's pre-click test also checks the snow's cell, but its `onItemUse` passes
/// null (`ItemBlock.onItemUse`), so the player refuses the cell above after the targeted C08: no
/// swing, and the untargeted C08 follows.
#[test]
fn a_block_on_deep_snow_ignores_the_placing_player_in_1_7_10() {
    let above = TARGET.up();
    let blocks = [(TARGET, state("snow_layer", 1))];
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, mut to_net)) =
            client_with(version, &blocks, Some(stack(1, 64, 0)))
        else {
            return;
        };
        // The box overlaps the cell above the snow (x 3.95..4.55 against 3..4), not the snow's.
        let feet = DVec3::new(4.25, 66.0, 4.5);
        if let Some(predictor) = client.session.as_mut().and_then(Session::predictor_mut) {
            predictor.state.set_position(feet);
            let _ = predictor.set_position_v5(
                feet.x,
                feet.y + f64::from(mc_physics::v5::PLAYER_Y_OFFSET),
                feet.z,
            );
            predictor.state.prev_pos = feet;
        }
        client.hit = HitResult::Block(interact::BlockHit {
            pos: TARGET,
            face: mc_math::Facing::Up,
            hit_vec: DVec3::new(3.5, 65.25, 4.5),
        });
        client.right_click_mouse();
        let sent = drained(&mut to_net);
        let placed = client
            .session
            .as_ref()
            .map(|session| session.state().world.block_at(above));
        if version.is_1_7_10() {
            assert_eq!(placed, Some(state("stone", 0)), "{sent:?}");
            assert_eq!(placement_faces(&sent), vec![1], "{sent:?}");
            assert_eq!(swings(&sent), 1, "{sent:?}");
            assert_eq!(client.held_item().map(|stack| stack.count), Some(63));
        } else {
            assert_eq!(
                placed,
                Some(mc_data::BlockState::AIR),
                "negative control: 1.8.9"
            );
            assert_eq!(
                placement_faces(&sent),
                vec![1, 255],
                "negative control: {sent:?}"
            );
            assert_eq!(swings(&sent), 0, "negative control: {sent:?}");
        }
    }
}

/// java17 `EntityHorse.interact` grows a fed foal through `EntityAgeable.addGrowth` on the exact
/// age the 1.7.10 watcher carries (an int at index 12): wheat adds 60 * 20 ticks, so a newborn
/// foal stays a foal, a little larger (`getHorseSize` follows the age), and one 1000 ticks from
/// grown up becomes an adult. The 1.8.9 client knows only the age's sign and makes any fed foal
/// an adult (`EntityTracker::apply_client_horse_item`).
#[test]
fn a_fed_foal_grows_on_its_exact_age_in_1_7_10() {
    use mc_protocol::v5::{s2c as s2c5, MetadataEntry5, MetadataValue5, S2CPlay5};
    const HORSE: i32 = 40;
    for (age, adult) in [(-24_000, false), (-1_000, true)] {
        let Some((mut client, _dir, _to_net)) =
            client_with(GameVersion::V1_7_10, &[], Some(stack(296, 64, 0)))
        else {
            return;
        };
        let session = client.session.as_mut().expect("a session");
        crate::sync::dispatch_v5::apply_v5(
            session.state_mut(),
            S2CPlay5::SpawnMob(s2c5::SpawnMob {
                entity_id: HORSE,
                entity_type: 100,
                x: 3 * 32,
                y: 64 * 32,
                z: 3 * 32,
                yaw: mc_protocol::Angle(0),
                pitch: mc_protocol::Angle(0),
                head_yaw: mc_protocol::Angle(0),
                velocity_x: 0,
                velocity_y: 0,
                velocity_z: 0,
                metadata: vec![MetadataEntry5 {
                    index: 12,
                    value: MetadataValue5::Int(age),
                }],
            }),
            &mut Vec::new(),
        )
        .expect("the spawn applies");
        // A foal keeps its constructor's adult box until its first living update ends
        // (java17 `EntityAgeable.onLivingUpdate`); the feed compares with its newborn size.
        let state = session.state_mut();
        state.entities.tick_interpolation(&mut state.world);
        let tracked = session.state().entities.get(HORSE).expect("tracked");
        let (generation, born_width) = (tracked.entity, tracked.dimensions().0);
        let feed = interact::HorseItemInteraction {
            growth: 60,
            heal: 0.0,
            starts_in_love: false,
            temper_increase: 3,
            chest: false,
            decrement_stack: true,
        };
        client.apply_entity_local_prediction_v5(
            HORSE,
            generation,
            0,
            interact::EntityLocalInteraction::Horse(feed),
            Some(&stack(296, 64, 0)),
        );
        let state = client.session.as_ref().expect("a session").state();
        let tracked = state.entities.get(HORSE).expect("tracked");
        let sign = state
            .world
            .ecs
            .get::<&mc_world::entity::Metadata>(tracked.entity)
            .ok()
            .and_then(|metadata| metadata.get(12).cloned());
        let width = tracked.dimensions().0;
        if adult {
            assert_eq!(sign, Some(mc_world::entity::MetadataValue::Byte(0)));
            assert_eq!(width, 1.4, "an adult horse's width");
        } else {
            assert_eq!(sign, Some(mc_world::entity::MetadataValue::Byte(-1)));
            assert!(born_width < width && width < 1.4, "{born_width} -> {width}");
        }
        assert_eq!(client.held_item().map(|stack| stack.count), Some(63));
    }
}

/// java17's crosshair meets an entity's kept box (`EntityRenderer.getMouseOver` expands
/// `boundingBox`, `client/renderer/EntityRenderer.java:340`). A baby cow spawned at (1, 64, 2)
/// travels its first tick in its constructor's adult box (0.9 wide) and only then takes its baby
/// width, keeping the box's min corner (`EntityAgeable.onLivingUpdate:110-117`,
/// `Entity.setSize`, `entity/Entity.java:196-213`): its box is x 0.55..1.0, z 1.55..2.0 while its
/// position stays (1, 2). A ray through (0.56, 64.3, 1.56) is inside that box and outside the
/// centred one (even with the 0.1 border), so java17 picks the cow where a centred box would let
/// the ray reach the floor behind it.
#[test]
fn a_resized_1_7_10_baby_cow_is_picked_by_its_kept_box() {
    use mc_protocol::v5::{s2c as s2c5, MetadataEntry5, MetadataValue5, S2CPlay5};
    const COW: i32 = 41;
    let floor: Vec<_> = [(0, 1), (1, 1), (0, 2), (1, 2)]
        .into_iter()
        .map(|(x, z)| (mc_math::BlockPos::new(x, 63, z), state("stone", 0)))
        .collect();
    let Some((mut client, _dir, _to_net)) = client_with(GameVersion::V1_7_10, &floor, None) else {
        return;
    };
    let session = client.session.as_mut().expect("a session");
    crate::sync::dispatch_v5::apply_v5(
        session.state_mut(),
        S2CPlay5::SpawnMob(s2c5::SpawnMob {
            entity_id: COW,
            entity_type: 92,
            x: 32,
            y: 64 * 32,
            z: 2 * 32,
            yaw: mc_protocol::Angle(0),
            pitch: mc_protocol::Angle(0),
            head_yaw: mc_protocol::Angle(0),
            velocity_x: 0,
            velocity_y: 0,
            velocity_z: 0,
            metadata: vec![MetadataEntry5 {
                index: 12,
                value: MetadataValue5::Int(-24_000),
            }],
        }),
        &mut Vec::new(),
    )
    .expect("the spawn applies");
    let state = session.state_mut();
    state.entities.tick_interpolation(&mut state.world);
    let tracked = session.state().entities.get(COW).expect("tracked");
    let kept = tracked.bounding_box(&session.state().world);
    let near = |a: f64, b: f64| (a - b).abs() < 1.0e-6;
    assert!(
        near(kept.min.x, 0.55) && near(kept.min.z, 1.55),
        "the spawn box's min corner: {kept:?}"
    );
    assert!(
        near(kept.max.x, 1.0) && near(kept.max.z, 2.0),
        "the baby width from it: {kept:?}"
    );

    let eye = DVec3::new(0.5, 65.62, -0.5);
    let d = DVec3::new(0.56, 64.3, 1.56) - eye;
    let yaw = (-d.x).atan2(d.z).to_degrees() as f32;
    let pitch = (-d.y / d.length()).asin().to_degrees() as f32;
    let hit = client.pick_result_at_v5(eye, yaw, pitch);
    assert!(
        matches!(hit, Some(HitResult::Entity(ref e)) if e.network_id == COW),
        "{hit:?}"
    );
}
