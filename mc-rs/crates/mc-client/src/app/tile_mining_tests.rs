//! Mining a chest, ender chest, sign or skull: everything but the picture of the crack (test only;
//! the picture is `tile_crack_tests.rs`).
//!
//! java: `Minecraft.sendClickBlockToController`, `PlayerControllerMP.onPlayerDamageBlock` and
//! `onPlayerDestroyBlock`, `EffectRenderer.addBlockHitEffects` and `addBlockDestroyEffects`,
//! `EntityDiggingFX`, `RenderGlobal.sendBlockBreakProgress` and `cleanupDamagedBlocks`.
//!
//! A child of `driver`, so it can call the private steps of one client tick. Needs the vanilla jar
//! (the baked sprites); skips without it.

use super::*;
use crate::net::ToGame;
use mc_data::{BlockId, BlockState};
use mc_math::Facing;
use mc_protocol::play::{s2c, C2SPlay, S2CPlay};
use mc_render::particle::{ParticleKind, ParticleSystem};

const CHEST: u16 = 54;
const STANDING_SIGN: u16 = 63;
const WALL_SIGN: u16 = 68;
const ENDER_CHEST: u16 = 130;
const SKULL: u16 = 144;
const TRAPPED_CHEST: u16 = 146;

/// The blocks with a tile entity renderer's crack, a metadata each, and what
/// `BlockModelShapes.getTexture` and `Block.registerBlocks` give them: the particle sprite, the
/// sound family, and whether `getRenderType()` is not `-1` (a sign's and a skull's is, so
/// `addBlockHitEffects` adds nothing).
const BLOCKS: [(u16, u8, &str, &str, bool); 6] = [
    (CHEST, 3, "planks_oak", "wood", true),
    (TRAPPED_CHEST, 3, "planks_oak", "wood", true),
    (ENDER_CHEST, 3, "obsidian", "stone", true),
    (STANDING_SIGN, 4, "planks_oak", "wood", false),
    (WALL_SIGN, 3, "planks_oak", "wood", false),
    (SKULL, 1, "soul_sand", "stone", false),
];

const POS: BlockPos = BlockPos { x: 3, y: 65, z: 4 };

/// A player in game at the origin with the crosshair on the block at [`POS`].
struct Rig {
    client: Client,
    to_net: tokio::sync::mpsc::UnboundedReceiver<crate::net::ToNet>,
    _to_game: tokio::sync::mpsc::Sender<ToGame>,
    _dir: tempfile::TempDir,
}

impl Rig {
    fn new(state: BlockState) -> Option<Rig> {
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
        let (handle, to_game, to_net) = crate::net::channel::NetHandle::new_pair();
        let mut session = Session::new(handle, crate::session::JoinSettings::default());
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
        session.tick(&MoveInput::default());
        if let Some(predictor) = session.predictor_mut() {
            predictor.state.set_position(DVec3::ZERO);
            predictor.state.prev_pos = DVec3::ZERO;
            predictor.state.on_ground = true;
        }
        let mut world = mc_render::terrain::fixture::blank_world(1);
        world.set_block(POS, state);
        session.state_mut().world = world;
        client.session = Some(session);
        client.hit = HitResult::Block(interact::BlockHit {
            pos: POS,
            face: Facing::Up,
            hit_vec: DVec3::new(3.5, 65.5, 4.5),
        });
        let mut rig = Rig {
            client,
            to_net,
            _to_game: to_game,
            _dir: dir,
        };
        rig.sent();
        Some(rig)
    }

    fn world(&mut self) -> &mut mc_world::World {
        &mut self
            .client
            .session
            .as_mut()
            .expect("session")
            .state_mut()
            .world
    }

    fn block(&mut self) -> BlockState {
        self.world().block_at(POS)
    }

    /// The packets since the last call, the ones a dig sends.
    fn sent(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(message) = self.to_net.try_recv() {
            let crate::net::ToNet::Send(packet) = message else {
                continue;
            };
            match packet {
                C2SPlay::Animation(_) => out.push("C0A".to_owned()),
                C2SPlay::PlayerDigging(dig) => out.push(format!("C07 {:?}", dig.status)),
                _ => {}
            }
        }
        out
    }

    /// `sendClickBlockToController(true)` and the crack it reports, once.
    fn hold_attack(&mut self) {
        self.client.send_click_block_to_controller(true);
        self.client.mirror_local_break_progress();
    }

    fn digging_particles(&self) -> usize {
        self.client
            .particles
            .particles()
            .iter()
            .filter(|particle| matches!(particle.kind, ParticleKind::Digging { .. }))
            .count()
    }

    /// The local player's crack.
    fn crack(&self) -> Option<u8> {
        let local = self
            .client
            .session
            .as_ref()
            .expect("session")
            .state()
            .local
            .entity_id;
        self.client
            .damaged_blocks
            .get(&local)
            .map(|entry| entry.stage)
    }
}

fn state(id: u16, meta: u8) -> BlockState {
    BlockState::new(BlockId(id), meta)
}

fn sprite_icon(name: &str) -> mc_render::particle::ParticleIcon {
    let location = mc_assets::ResourceLocation::minecraft(format!("textures/blocks/{name}"));
    let uv = mc_assets::model::sprite(&location).uv;
    mc_render::particle::ParticleIcon {
        min_u: uv.min_u,
        max_u: uv.max_u,
        min_v: uv.min_v,
        max_v: uv.max_v,
    }
}

/// java: `RenderGlobal.playAuxSFX` case 2001 -> `EffectRenderer.addBlockDestroyEffects`: 64
/// particles on the cell's 4x4x4 grid, of `BlockModelShapes.getTexture`'s sprite, 0.6 grey times
/// a white `colorMultiplier`, and the block's `dig.*` sound.
#[test]
fn breaking_one_of_them_throws_vanillas_particles_and_sound() {
    let mut wrong = Vec::new();
    let Some(mut rig) = Rig::new(state(CHEST, 3)) else {
        return;
    };
    // A banner's crack is the ordinary one, but its model is as built in as a chest's.
    let banners = [
        (176, 4, "planks_oak", "wood", false),
        (177, 3, "planks_oak", "wood", false),
    ];
    for (id, meta, sprite, sound, _) in BLOCKS.into_iter().chain(banners) {
        let block = state(id, meta);
        rig.world().set_block(POS, block);
        rig.client.particles = ParticleSystem::with_seed(11);
        rig.client.audio.clear_recent();
        rig.client.play_aux_sfx(2001, POS, block.to_java_state_id());
        let name = mc_data::block_info(BlockId(id)).name;
        let particles = rig.client.particles.particles();
        if particles.len() != 64 {
            wrong.push(format!("{name}: {} particles, not 64", particles.len()));
            continue;
        }
        let icon = sprite_icon(sprite);
        for (index, particle) in particles.iter().enumerate() {
            let (j, k, l) = (index / 16, index / 4 % 4, index % 4);
            let cell = |at: i32, i: usize| f64::from(at) + (i as f64 + 0.5) / 4.0;
            let at = DVec3::new(cell(POS.x, j), cell(POS.y, k), cell(POS.z, l));
            if particle.icon != Some(icon)
                || particle.color != [0.6, 0.6, 0.6, 1.0]
                || particle.pos != at
            {
                wrong.push(format!("{name}: particle {index} is {particle:?}"));
                break;
            }
        }
        let play = rig.client.audio.last_play().expect("the dig sound");
        assert_eq!(play.request.event.path, format!("dig.{sound}"), "{name}");
        assert_eq!(play.request.volume, 1.0, "{name}");
        assert_eq!(play.request.pitch, 0.8, "{name}");
        assert_eq!(
            play.request.position,
            Some(DVec3::new(3.5, 65.5, 4.5)),
            "{name}"
        );
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// One whole dig by hand, tick by tick: the swings, the packets, the hit particles, the hit
/// sounds, the crack's stages, and the last tick's burst.
///
/// java: `onPlayerDamageBlock` plays `step.*` at `stepSoundTickCounter % 4 == 0` before it counts,
/// and on the tick that breaks the block it has already set the cell to air when
/// `sendClickBlockToController` calls `addBlockHitEffects`, which then finds air (render type -1)
/// and adds nothing: the last tick's particles are the 64 of the break and no more.
#[test]
fn a_whole_dig_swings_sounds_cracks_and_scatters_as_vanillas() {
    let mut wrong = Vec::new();
    for (id, meta, _, sound, hit_particles) in BLOCKS {
        let Some(mut rig) = Rig::new(state(id, meta)) else {
            return;
        };
        let name = mc_data::block_info(BlockId(id)).name;
        // `Block.getPlayerRelativeBlockHardness`: bare hands, 1 / hardness / 30 (wood and
        // circuits need no tool; an ender chest's rock divides by 100).
        let hardness = block_hardness(id);
        let divisor = if id == ENDER_CHEST { 100.0 } else { 30.0 };
        let step = 1.0_f32 / hardness / divisor;
        rig.client.audio.clear_recent();
        let mut damage = 0.0_f32;
        let mut ticks = 0;
        let mut swings = 0;
        let mut sounds = 0;
        // The first call is `clickBlock`: START, no damage, no sound.
        loop {
            let before = rig.digging_particles();
            rig.hold_attack();
            let sent = rig.sent();
            swings += sent.iter().filter(|packet| *packet == "C0A").count();
            if ticks == 0 {
                assert_eq!(sent, ["C07 StartDestroyBlock", "C0A"], "{name}");
            } else {
                damage += step;
                if (ticks - 1) % 4 == 0 {
                    sounds += 1;
                }
            }
            ticks += 1;
            let added = rig.digging_particles() - before;
            if damage >= 1.0 {
                assert!(rig.block().props().is_air(), "{name}: broken at {ticks}");
                assert_eq!(sent, ["C07 StopDestroyBlock", "C0A"], "{name}");
                assert_eq!(rig.crack(), None, "{name}: the crack went with the block");
                if added != 64 {
                    wrong.push(format!(
                        "{name}: {added} particles on the last tick, not 64"
                    ));
                }
                break;
            }
            let want = usize::from(hit_particles);
            if added != want {
                wrong.push(format!("{name}: {added} hit particles at tick {ticks}"));
                break;
            }
            let stage = (damage * 10.0) as i32 - 1;
            assert_eq!(
                rig.crack(),
                u8::try_from(stage).ok(),
                "{name}: the crack at tick {ticks}"
            );
        }
        assert_eq!(swings, ticks, "{name}: one swing a tick");
        let steps = rig
            .client
            .audio
            .recent()
            .filter(|play| play.request.event.path == format!("step.{sound}"))
            .count();
        // The audio engine keeps a bounded number of recent plays; an ender chest's dig is long.
        assert!(
            steps == sounds || (steps < sounds && sounds > 40),
            "{name}: {steps} hit sounds of {sounds}"
        );
        let last = rig.client.audio.last_play().expect("the break sound");
        assert_eq!(last.request.event.path, format!("dig.{sound}"), "{name}");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `Block.registerBlocks`' `setHardness`.
fn block_hardness(id: u16) -> f32 {
    match id {
        CHEST | TRAPPED_CHEST => 2.5,
        ENDER_CHEST => 22.5,
        _ => 1.0,
    }
}

/// java: `onPlayerDamageBlock`'s creative branch and `clickBlock`'s instant-break branch destroy
/// the block before they return, so `addBlockHitEffects` finds air there too.
#[test]
fn an_instant_break_adds_no_hit_particle() {
    let mut wrong = Vec::new();
    for creative in [true, false] {
        // Survival: a torch breaks at once. Creative: anything does.
        let block = if creative {
            state(CHEST, 3)
        } else {
            state(50, 5)
        };
        let Some(mut rig) = Rig::new(block) else {
            return;
        };
        if creative {
            let session = rig.client.session.as_mut().expect("session");
            session.state_mut().local.game_mode = s2c::GameMode::Creative;
        }
        rig.hold_attack();
        assert!(rig.block().props().is_air());
        let added = rig.digging_particles();
        if added != 64 {
            wrong.push(format!("creative {creative}: {added} particles, not 64"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// java: `addBlockHitEffects` draws the particle's place from the six bounds the crosshair's own
/// ray left on the block (`BlockChest.setBlockBoundsBasedOnState`): a double chest's half reaches
/// its other half, so its particles do too.
#[test]
fn a_double_chests_hit_particles_use_the_halfs_own_bounds() {
    let icons = crate::app::particles::AtlasIcons;
    let Some(mut rig) = Rig::new(state(CHEST, 3)) else {
        return;
    };
    let mut wrong = Vec::new();
    let (low, high) = (0.0625_f64, 0.9375_f64);
    // (neighbour, meta, min x, max x, min z, max z)
    let halves = [
        (None, 3, low, high, low, high),
        (Some(POS.north()), 5, low, high, 0.0, high),
        (Some(POS.south()), 5, low, high, low, 1.0),
        (Some(POS.west()), 3, 0.0, high, low, high),
        (Some(POS.east()), 3, low, 1.0, low, high),
    ];
    for id in [CHEST, TRAPPED_CHEST] {
        for (neighbour, meta, min_x, max_x, min_z, max_z) in halves {
            let world = rig.world();
            *world = mc_render::terrain::fixture::blank_world(1);
            world.set_block(POS, state(id, meta));
            if let Some(pos) = neighbour {
                world.set_block(pos, state(id, meta));
            }
            for face in Facing::VALUES {
                let seed = 900 + i64::from(face.index());
                let mut system = ParticleSystem::with_seed(seed);
                assert!(mc_render::particle::packet::add_block_hit_effects(
                    &mut system,
                    rig.world(),
                    POS,
                    face,
                    &icons,
                ));
                let mut rng = mc_math::JavaRandom::new(seed);
                let mut at = [
                    (POS.x, min_x, max_x),
                    (POS.y, 0.0, 0.875),
                    (POS.z, min_z, max_z),
                ]
                .map(|(cell, min, max)| {
                    f64::from(cell) + rng.next_f64() * (max - min - 0.2) + 0.1 + min
                });
                match face {
                    Facing::Down => at[1] = f64::from(POS.y) - 0.1,
                    Facing::Up => at[1] = f64::from(POS.y) + 0.875 + 0.1,
                    Facing::North => at[2] = f64::from(POS.z) + min_z - 0.1,
                    Facing::South => at[2] = f64::from(POS.z) + max_z + 0.1,
                    Facing::West => at[0] = f64::from(POS.x) + min_x - 0.1,
                    Facing::East => at[0] = f64::from(POS.x) + max_x + 0.1,
                }
                let want = DVec3::from_array(at);
                let got = system.particles()[0].pos;
                if (got - want).length() > 1.0e-9 {
                    wrong.push(format!(
                        "block {id}, other half {neighbour:?}, {face:?}: at {got}, not {want}"
                    ));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of 60:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// java: `isHittingPosition` compares the position and the held item only, so a chest that
/// becomes half of a double chest while it is being mined (a neighbour placed, its own facing
/// changed by the server's block change) keeps its progress, its crack and its one START.
#[test]
fn a_chest_that_becomes_double_keeps_its_progress() {
    let Some(mut rig) = Rig::new(state(CHEST, 3)) else {
        return;
    };
    for _ in 0..40 {
        rig.hold_attack();
    }
    let crack = rig.crack();
    assert!(crack.is_some(), "40 of 76 ticks show a crack");
    rig.sent();
    rig.world().set_block(POS.west(), state(CHEST, 2));
    rig.world().set_block(POS, state(CHEST, 2));
    rig.hold_attack();
    assert!(rig.crack() >= crack, "{:?} >= {crack:?}", rig.crack());
    assert_eq!(rig.sent(), ["C0A"], "no ABORT and no second START");
    let mut ticks = 41;
    while !rig.block().props().is_air() {
        rig.hold_attack();
        ticks += 1;
        assert!(ticks < 200);
    }
    // One START tick and 1 / (1 / 2.5 / 30) = 75 damage ticks, in float.
    let step = 1.0_f32 / 2.5 / 30.0;
    let mut damage = 0.0_f32;
    let mut want = 1;
    while damage < 1.0 {
        damage += step;
        want += 1;
    }
    assert_eq!(ticks, want);
    // The other half stays, a single chest again, with no crack of its own.
    assert_eq!(rig.world().block_at(POS.west()).block(), BlockId(CHEST));
    assert!(rig.client.damaged_blocks.is_empty());
}

/// java: `sendBlockBreakProgress` stamps `cloudTickCounter`, and `updateClouds` advances it later
/// in the same `runTick` and then drops, every twentieth count, what is more than 400 old. So the
/// player's own crack and one reported by the server in the same tick expire together.
#[test]
fn the_players_own_crack_expires_with_the_tick_vanilla_counts_from() {
    let Some(mut rig) = Rig::new(state(CHEST, 3)) else {
        return;
    };
    // Packets are handled before the tick advances the counter.
    rig.client.tick = 19;
    rig.client
        .react_to_break_progress(&[ClientEvent::BlockBreakProgress {
            breaker_id: 77,
            position: POS,
            progress: 4,
        }]);
    let remote = rig.client.damaged_blocks[&77].updated_tick;
    // The tick: its counter goes up first, the player's controller runs, then the expiry.
    rig.client.tick += 1;
    for _ in 0..20 {
        rig.hold_attack();
    }
    assert!(rig.crack().is_some());
    let local = rig.client.damaged_blocks[&1].updated_tick;
    assert_eq!(local, remote, "both calls of one tick carry one stamp");
    let mut tick = 20;
    let mut gone = [None; 2];
    while gone.iter().any(Option::is_none) {
        cleanup_damaged_blocks(&mut rig.client.damaged_blocks, tick);
        for (slot, breaker) in gone.iter_mut().zip([77, 1]) {
            if slot.is_none() && !rig.client.damaged_blocks.contains_key(&breaker) {
                *slot = Some(tick);
            }
        }
        tick += 1;
        assert!(tick < 1_000);
    }
    // 420 - 19 = 401 > 400.
    assert_eq!(gone, [Some(420), Some(420)], "server's crack, own crack");
}
