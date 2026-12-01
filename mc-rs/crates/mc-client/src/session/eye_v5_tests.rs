//! The 1.7.10 player's eye in the session's shared checks: the rain test of the local fire tail
//! and the points XP orbs measure from and aim at, each next to a 1.8.9 session as the control.
//!
//! The 1.7.10 local player's `posY` is its eye (`mc_physics::v5`), a remote player's is its feet
//! (java17 `EntityOtherPlayerMP` sets `yOffset = 0.0F`,
//! `client/entity/EntityOtherPlayerMP.java:26, 35`) and an XP orb's is its box bottom plus 0.25
//! (`entity/item/EntityXPOrb.java:22-27`).

use mc_data::{block_by_name, BlockState, EntityType};
use mc_math::{BlockPos, DVec3};
use mc_physics::prediction::Predictor;
use mc_physics::state::{MoveInput, PhysicsState};
use mc_protocol::play::s2c::GameStateReason;
use mc_version::GameVersion;
use mc_world::entity::{Metadata, Velocity};
use tokio::sync::mpsc::{Sender, UnboundedReceiver};

use super::{JoinSettings, Phase, Session};
use crate::net::channel::NetHandle;
use crate::net::{ToGame, ToNet};
use crate::sync::TrackedKind;

type Rig = (Session, Sender<ToGame>, UnboundedReceiver<ToNet>);

const VERSIONS: [GameVersion; 2] = [GameVersion::V1_7_10, GameVersion::V1_8_9];

/// A session in play on a stone floor (top at y 64), its player standing at `(0.5, 64, 0.5)`
/// and ticked twice, so a 1.7.10 player is the 1.7.10 one and has landed.
fn rig(version: GameVersion) -> Rig {
    let (handle, to_game, to_net) = NetHandle::new_pair();
    let mut session = Session::with_version(handle, JoinSettings::default(), version);
    session.phase = Phase::Playing;
    session.state.local.entity_id = 3;
    mc_physics::scene::fill(
        &mut session.state.world,
        BlockPos::new(-4, 63, -4),
        BlockPos::new(4, 63, 4),
        stone(),
    );
    session.predictor = Some(Predictor::new(PhysicsState::new_player(DVec3::new(
        0.5, 64.0, 0.5,
    ))));
    session.tick(&MoveInput::default());
    session.tick(&MoveInput::default());
    assert_eq!(
        session.predictor().map(|p| p.v5().is_some()),
        Some(version.is_1_7_10())
    );
    (session, to_game, to_net)
}

fn stone() -> BlockState {
    BlockState::new(block_by_name("stone").expect("stone"), 0)
}

/// java17 `Entity.moveEntity`'s fire tail (`entity/Entity.java:777-801`) asks `isWet()`
/// (`:916-919`): rain at `floor(posY)` or `floor(posY + height)`. For the 1.7.10 player that is
/// its eye (65.62) and 67.42: under a roof right above its head, the first cell is covered but
/// the second is above the roof and in the rain. The 1.8.9 player samples its feet (64) and 65.8,
/// both covered, so only it stays dry and its client fire counter starts in the fire.
#[test]
fn the_1_7_10_rain_test_samples_the_eye_and_a_player_height_above_it() {
    for version in VERSIONS {
        let (mut session, _to_game, _to_net) = rig(version);
        let world = &mut session.state.world;
        mc_physics::scene::set_block(world, BlockPos::new(0, 66, 0), stone());
        let fire = BlockState::new(block_by_name("fire").expect("fire"), 0);
        mc_physics::scene::set_block(world, BlockPos::new(0, 64, 0), fire);
        for (y, rains) in [(64, false), (65, false), (67, true)] {
            assert_eq!(
                world.is_raining_at(BlockPos::new(0, y, 0), true),
                rains,
                "y {y}"
            );
        }

        // Dry weather: the fire counter starts in both versions.
        session.tick(&MoveInput::default());
        assert_eq!(session.local_fire, 1, "{version}: dry");

        session
            .state
            .env
            .apply_game_state(GameStateReason::BeginRaining, 0.0);
        session.tick(&MoveInput::default());
        let predictor = session.predictor().expect("player");
        assert_eq!(predictor.state.pos.y, 64.0, "{version}: standing");
        let expected = if version.is_1_7_10() { 0 } else { 1 };
        assert_eq!(session.local_fire, expected, "{version}: raining");
    }
}

/// An XP orb in the air three blocks from the player, ticked once.
fn orb_after_one_tick(session: &mut Session) -> DVec3 {
    const ORB: i32 = 50;
    let v5 = session.version().is_1_7_10();
    let state = &mut session.state;
    let entity = state.entities.spawn(
        &mut state.world,
        ORB,
        TrackedKind::Type(EntityType::XPOrb),
        None,
        [112, 66 * 32, 16],
        0.0,
        0.0,
        DVec3::ZERO,
        Metadata::new(),
    );
    if v5 {
        assert!(state.entities.init_v5(&state.world, ORB, None));
    }
    session.tick(&MoveInput::default());
    session
        .state
        .world
        .ecs
        .get::<&Velocity>(entity)
        .expect("the orb")
        .0
}

/// java17 `EntityXPOrb.onUpdate` (`entity/item/EntityXPOrb.java:76-152`) for one tick in the air
/// with no motion: gravity, the pull toward `target_y` from the orb's `orb_y`, then the drag.
fn pulled(orb: DVec3, orb_y: f64, player: DVec3, target_y: f64) -> DVec3 {
    let d1 = (player.x - orb.x) / 8.0;
    let d2 = (target_y - orb_y) / 8.0;
    let d3 = (player.z - orb.z) / 8.0;
    let d4 = (d1 * d1 + d2 * d2 + d3 * d3).sqrt();
    let mut d5 = 1.0 - d4;
    assert!(d5 > 0.0, "within reach");
    d5 *= d5;
    let motion = DVec3::new(
        d1 / d4 * d5 * 0.1,
        -0.029_999_999_329_447_746 + d2 / d4 * d5 * 0.1,
        d3 / d4 * d5 * 0.1,
    );
    DVec3::new(
        motion.x * f64::from(0.98_f32),
        motion.y * 0.980_000_019_073_486_3,
        motion.z * f64::from(0.98_f32),
    )
}

fn assert_bits(actual: DVec3, expected: DVec3, what: &str) {
    assert_eq!(
        (actual.x.to_bits(), actual.y.to_bits(), actual.z.to_bits()),
        (
            expected.x.to_bits(),
            expected.y.to_bits(),
            expected.z.to_bits()
        ),
        "{what}: {actual:?} vs {expected:?}"
    );
}

/// java17 aims at `closestPlayer.posY + getEyeHeight()` from the orb's `posY`: the local
/// player's eye plus `EntityPlayer.getEyeHeight()`'s 0.12F (`entity/player/EntityPlayer.java:
/// 842-845`), from the orb's box bottom plus 0.25. java18 aims at the feet plus 1.62F from the
/// box bottom.
#[test]
fn a_1_7_10_orb_aims_from_its_centre_at_twelve_hundredths_above_the_local_eye() {
    for version in VERSIONS {
        let (mut session, _to_game, _to_net) = rig(version);
        let velocity = orb_after_one_tick(&mut session);
        let predictor = session.predictor().expect("player");
        let feet = predictor.state.pos;
        let orb = DVec3::new(3.5, 66.0, 0.5);
        let expected = match predictor.v5() {
            Some(v5) => pulled(
                orb,
                66.0 + f64::from(0.25_f32),
                feet,
                v5.pos_y() + f64::from(0.12_f32),
            ),
            None => pulled(orb, 66.0, feet, predictor.state.eye_pos().y),
        };
        assert_bits(velocity, expected, &version.to_string());
    }
}

/// A remote 1.7.10 player's `posY` is its feet and `EntityOtherPlayerMP.getEyeHeight()` is
/// 1.82F (`client/entity/EntityOtherPlayerMP.java:151-154`); java18's remote player has the same
/// 1.62F eye height as the local one.
#[test]
fn a_1_7_10_orb_aims_at_a_remote_players_feet_plus_1_82() {
    for version in VERSIONS {
        let (mut session, _to_game, _to_net) = rig(version);
        // Nearer to the orb than the local player, so the orb picks it.
        let remote = DVec3::new(2.5, 64.0, 0.5);
        let state = &mut session.state;
        state.entities.spawn(
            &mut state.world,
            60,
            TrackedKind::Player,
            None,
            [80, 64 * 32, 16],
            0.0,
            0.0,
            DVec3::ZERO,
            Metadata::new(),
        );
        if version.is_1_7_10() {
            assert!(state.entities.init_v5(&state.world, 60, None));
        }
        let velocity = orb_after_one_tick(&mut session);
        let orb = DVec3::new(3.5, 66.0, 0.5);
        let expected = if version.is_1_7_10() {
            pulled(
                orb,
                66.0 + f64::from(0.25_f32),
                remote,
                remote.y + f64::from(1.82_f32),
            )
        } else {
            pulled(orb, 66.0, remote, remote.y + f64::from(1.62_f32))
        };
        assert_bits(velocity, expected, &version.to_string());
    }
}
