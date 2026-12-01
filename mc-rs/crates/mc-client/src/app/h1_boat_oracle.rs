//! The boat differential oracle.
//!
//! `javaref/BoatDiffRef.java` rides, pushes, drops and collides boats in the real 1.8.9 client (the
//! movement oracle's headless harness) and records, frame by frame, the inbound packets, the
//! device events, every outbound packet, the local player's state, and each watched entity:
//! position, motion, rotation, the bounding box it keeps, and the boat's own fields. It also
//! records what the client played by itself that frame: level events, the local player's sounds
//! and the action bar message. `generate-boat-diff.ps1` writes the fixture.
//!
//! This replays the same frames through the Rust client (the parent module's replay) and compares
//! all of it, bit for bit but for the last bits of x and z ([`TRIG`]). Skips (prints `skip:`)
//! without the vanilla jar or the fixture; `H1_ONLY=<substring>` replays only the matching
//! scenarios, and `BOAT_FIXTURE=<path>` replays every scenario of another fixture (such as a run
//! with many more random seeds).

use super::*;

const BOAT_FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/h1_movement/boat_diff.bin"
);
const BOAT_MAGIC: &[u8; 8] = b"MCH1BT01";

/// How far apart the two clients' x and z may be.
///
/// A boat is steered with `Math.sin` and `Math.cos`, and the last bit of those is the JVM's own
/// affair: compiled code and the interpreter of one Java 8 differ, and a newer Java differs from
/// both. The fixture has the interpreter's (the generator runs with `-Xint`, so it is the same
/// every time). Nothing but x, z and the yaw made of them depends on that bit.
const TRIG: f64 = 1e-9;

/// `rust` is as good as `java` within [`TRIG`].
fn snap(java: f64, rust: &mut f64) {
    if (java - *rust).abs() < TRIG {
        *rust = java;
    }
}

/// One watched entity after a frame. java: the `Entity` and `EntityBoat` fields of these names.
#[derive(Debug, Clone, PartialEq)]
struct Watched {
    pos: [f64; 3],
    vel: [f64; 3],
    yaw: f32,
    pitch: f32,
    bounds: [f64; 6],
    on_ground: bool,
    empty: bool,
    fall_distance: f32,
    increments: i32,
    speed_multiplier: f64,
    time_since_hit: i32,
    damage_taken: f32,
    forward_direction: i32,
}

/// What the client played or showed by itself during a frame.
#[derive(Debug, Clone, PartialEq)]
enum Effect {
    /// `World.playAuxSFX(type, pos, data)`.
    Level { kind: i32, pos: [i32; 3], data: i32 },
    /// A sound of the local player (`EntityPlayerSP.playSound`).
    Sound { name: String, volume: f32 },
    /// `GuiIngame.setRecordPlaying(text, false)`.
    ActionBar(String),
}

struct BoatFrame {
    watched: Vec<Option<Watched>>,
    effects: Vec<Effect>,
}

struct BoatScenario {
    watch: Vec<i32>,
    frames: Vec<BoatFrame>,
}

struct BoatFixture {
    base: Fixture,
    rides: Vec<BoatScenario>,
}

fn read_text(r: &mut Reader<'_>) -> String {
    let len = usize::from(r.u16());
    String::from_utf8(r.take(len).to_vec()).expect("utf-8 text")
}

fn read_watched(r: &mut Reader<'_>) -> Option<Watched> {
    if r.u8() == 0 {
        return None;
    }
    let pos = [r.f64(), r.f64(), r.f64()];
    let vel = [r.f64(), r.f64(), r.f64()];
    let (yaw, pitch) = (r.f32(), r.f32());
    let bounds = [r.f64(), r.f64(), r.f64(), r.f64(), r.f64(), r.f64()];
    let flags = r.u8();
    Some(Watched {
        pos,
        vel,
        yaw,
        pitch,
        bounds,
        on_ground: flags & 1 != 0,
        empty: flags & 2 != 0,
        fall_distance: r.f32(),
        increments: r.i32(),
        speed_multiplier: r.f64(),
        time_since_hit: r.i32(),
        damage_taken: r.f32(),
        forward_direction: r.i32(),
    })
}

fn read_effect(r: &mut Reader<'_>) -> Effect {
    match r.u8() {
        0 => Effect::Level {
            kind: r.i32(),
            pos: [r.i32(), r.i32(), r.i32()],
            data: r.i32(),
        },
        1 => {
            let name = read_text(r);
            // The pitch of the splash and swim sounds is random, so the fixture has no pitches.
            let volume = r.f32();
            Effect::Sound { name, volume }
        }
        2 => Effect::ActionBar(read_text(r)),
        other => panic!("unknown effect kind {other}"),
    }
}

fn load_boats_from(path: &str) -> Option<BoatFixture> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("skip: no boat differential fixture at {path}: {error}");
            return None;
        }
    };
    let mut r = Reader {
        bytes: &bytes,
        at: 0,
    };
    assert_eq!(r.take(8), BOAT_MAGIC, "fixture magic");
    let blobs = (0..r.u32()).map(|_| r.len_prefixed()).collect();
    let mut scenarios = Vec::new();
    let mut rides = Vec::new();
    for _ in 0..r.u32() {
        let name = read_text(&mut r);
        let frame_count = r.u32();
        let watch: Vec<i32> = (0..r.u32()).map(|_| r.i32()).collect();
        let mut frames = Vec::new();
        let mut boat_frames = Vec::new();
        for _ in 0..frame_count {
            frames.push(read_frame(&mut r));
            let watched = watch.iter().map(|_| read_watched(&mut r)).collect();
            let effects = (0..r.u16()).map(|_| read_effect(&mut r)).collect();
            boat_frames.push(BoatFrame { watched, effects });
        }
        scenarios.push(Scenario { name, frames });
        rides.push(BoatScenario {
            watch,
            frames: boat_frames,
        });
    }
    assert_eq!(r.at, bytes.len(), "trailing fixture bytes");
    Some(BoatFixture {
        base: Fixture { blobs, scenarios },
        rides,
    })
}

/// The Rust client's copy of a watched entity.
fn rust_watched(client: &Client, id: i32) -> Option<Watched> {
    let state = client.session.as_ref()?.state();
    let tracked = state.entities.get_loaded(id)?;
    let world = &state.world;
    let pos = world
        .ecs
        .get::<&mc_world::Position>(tracked.entity)
        .ok()
        .map(|position| position.0)?;
    let vel = world
        .ecs
        .get::<&mc_world::Velocity>(tracked.entity)
        .map(|velocity| velocity.0)
        .unwrap_or_default();
    let (yaw, pitch) = world
        .ecs
        .get::<&mc_world::Rotation>(tracked.entity)
        .map(|rotation| (rotation.yaw, rotation.pitch))
        .unwrap_or_default();
    let bb = tracked.bounding_box(world);
    let boat = tracked.boat_probe();
    Some(Watched {
        pos: [pos.x, pos.y, pos.z],
        vel: [vel.x, vel.y, vel.z],
        yaw,
        pitch,
        bounds: [bb.min.x, bb.min.y, bb.min.z, bb.max.x, bb.max.y, bb.max.z],
        on_ground: tracked.on_ground,
        empty: boat.is_some_and(|boat| boat.empty),
        fall_distance: boat.map_or(0.0, |boat| boat.fall_distance),
        increments: boat.map_or(0, |boat| boat.increments),
        speed_multiplier: boat.map_or(0.0, |boat| boat.speed_multiplier),
        time_since_hit: boat.map_or(0, |boat| boat.wobble.time_since_hit),
        damage_taken: boat.map_or(0.0, |boat| boat.wobble.damage_taken),
        forward_direction: boat.map_or(0, |boat| boat.wobble.rock_direction),
    })
}

/// Every differing field of one entity. A boat is compared in full; for another entity only the
/// position is (its other fields are no boat's business).
fn watched_differences(java: &Watched, rust: &Watched, boat: bool) -> Vec<String> {
    let mut rust = rust.clone();
    for axis in [0, 2] {
        snap(java.pos[axis], &mut rust.pos[axis]);
        snap(java.vel[axis], &mut rust.vel[axis]);
        snap(java.bounds[axis], &mut rust.bounds[axis]);
        snap(java.bounds[axis + 3], &mut rust.bounds[axis + 3]);
    }
    if (java.yaw - rust.yaw).abs() < 1e-4 {
        rust.yaw = java.yaw;
    }
    let mut out = Vec::new();
    let mut f64s = |name: &str, j: &[f64], r: &[f64]| {
        for (index, (j, r)) in j.iter().zip(r).enumerate() {
            if j.to_bits() != r.to_bits() {
                out.push(format!("{name}[{index}]: java {j:?} rust {r:?}"));
            }
        }
    };
    f64s("pos", &java.pos, &rust.pos);
    if !boat {
        return out;
    }
    f64s("vel", &java.vel, &rust.vel);
    f64s("box", &java.bounds, &rust.bounds);
    f64s(
        "speedMultiplier",
        &[java.speed_multiplier],
        &[rust.speed_multiplier],
    );
    for (name, j, r) in [
        ("yaw", java.yaw, rust.yaw),
        ("pitch", java.pitch, rust.pitch),
        ("fallDistance", java.fall_distance, rust.fall_distance),
        ("damageTaken", java.damage_taken, rust.damage_taken),
    ] {
        if j.to_bits() != r.to_bits() {
            out.push(format!("{name}: java {j:?} rust {r:?}"));
        }
    }
    for (name, j, r) in [
        (
            "onGround",
            i32::from(java.on_ground),
            i32::from(rust.on_ground),
        ),
        ("isBoatEmpty", i32::from(java.empty), i32::from(rust.empty)),
        (
            "boatPosRotationIncrements",
            java.increments,
            rust.increments,
        ),
        ("timeSinceHit", java.time_since_hit, rust.time_since_hit),
        (
            "forwardDirection",
            java.forward_direction,
            rust.forward_direction,
        ),
    ] {
        if j != r {
            out.push(format!("{name}: java {j} rust {r}"));
        }
    }
    out
}

/// Every differing field of the local player.
fn player_differences(java: Option<&State>, rust: Option<State>) -> Vec<String> {
    match (java, rust) {
        (Some(java), Some(mut rust)) => {
            for axis in [0, 2] {
                snap(java.pos[axis], &mut rust.pos[axis]);
                snap(java.vel[axis], &mut rust.vel[axis]);
            }
            state_differences(java, &rust)
        }
        (None, None) => Vec::new(),
        (java, rust) => vec![format!(
            "presence: java {} rust {}",
            java.is_some(),
            rust.is_some()
        )],
    }
}

/// What the Rust client played or showed since the last call.
fn rust_effects(client: &mut Client) -> Vec<Effect> {
    let mut out: Vec<Effect> = client
        .audio
        .recent()
        .filter_map(|record| {
            let request = &record.request;
            let name = request.event.path.clone();
            (name.starts_with("game.") || name.starts_with("step.") || name.starts_with("dig."))
                .then_some(Effect::Sound {
                    name,
                    volume: request.volume,
                })
        })
        .collect();
    client.audio.clear_recent();
    // The same message again restarts its time.
    if client.hud.record_ticks > 0 {
        client.hud.record_ticks = 0;
        out.push(Effect::ActionBar(client.hud.record_playing.clone()));
    }
    out
}

/// Java's effects in the form the Rust client's show up in: a block break level event is the
/// block's break sound, and the mount message (the harness has no language file, so Java's is the
/// bare key) is whatever the client put in the action bar.
fn java_effects(effects: &[Effect]) -> Vec<String> {
    let mut out: Vec<String> = effects
        .iter()
        .map(|effect| match effect {
            Effect::Level {
                kind: 2001, data, ..
            } => {
                let block = mc_data::block_info(mc_data::BlockId((data & 4095) as u16));
                format!("sound {}", block.break_sound)
            }
            Effect::Level { kind, .. } => format!("level {kind}"),
            Effect::Sound { name, volume } => format!("sound {name} {volume}"),
            Effect::ActionBar(_) => "action bar".to_owned(),
        })
        .collect();
    out.sort();
    out
}

fn rust_effect_names(effects: &[Effect]) -> Vec<String> {
    let mut out: Vec<String> = effects
        .iter()
        .map(|effect| match effect {
            Effect::Sound { name, .. } if name.starts_with("dig.") => format!("sound {name}"),
            Effect::Sound { name, volume } => format!("sound {name} {volume}"),
            Effect::Level { kind, .. } => format!("level {kind}"),
            Effect::ActionBar(_) => "action bar".to_owned(),
        })
        .collect();
    out.sort();
    out
}

/// Replay one scenario: `None` without the jar, else what differs (empty when all of it matches).
fn replay_ride(fixture: &BoatFixture, index: usize) -> Option<String> {
    let scenario = &fixture.base.scenarios[index];
    let ride = &fixture.rides[index];
    let mut player: Option<String> = None;
    let mut entities: Option<String> = None;
    let mut effects: Option<String> = None;
    let outcome = replay_watching(
        &fixture.base,
        scenario,
        &|_| true,
        &|_, _| {},
        &mut |frame, client| {
            if player.is_none() {
                let java = scenario.frames[frame].state.as_ref();
                let differences = player_differences(java, rust_state(client));
                if !differences.is_empty() {
                    player = Some(format!(
                        "frame {frame}: the player differs\n      {}",
                        differences.join("\n      ")
                    ));
                }
            }
            for (id, java) in ride.watch.iter().zip(&ride.frames[frame].watched) {
                if entities.is_some() {
                    break;
                }
                let rust = rust_watched(client, *id);
                let boat = *id == 500 || *id == 501;
                match (java, &rust) {
                    (Some(j), Some(r)) => {
                        let differences = watched_differences(j, r, boat);
                        if !differences.is_empty() {
                            entities = Some(format!(
                                "frame {frame}: entity {id} differs\n      {}",
                                differences.join("\n      ")
                            ));
                        }
                    }
                    (None, None) => {}
                    (j, r) => {
                        entities = Some(format!(
                            "frame {frame}: entity {id} presence differs (java {}, rust {})",
                            j.is_some(),
                            r.is_some()
                        ));
                    }
                }
            }
            let java = java_effects(&ride.frames[frame].effects);
            let rust = rust_effect_names(&rust_effects(client));
            if effects.is_none() && java != rust {
                effects = Some(format!(
                    "frame {frame}: effects differ\n      java {java:?}\n      rust {rust:?}"
                ));
            }
        },
    )?;
    let mut report = String::new();
    // The replay's own comparison of the player is bit for bit; `player_differences` is this one's.
    for part in [outcome.packets, player, entities, effects]
        .into_iter()
        .flatten()
    {
        let _ = writeln!(report, "  {part}");
    }
    Some(report)
}

fn check_rides(fixture: &BoatFixture, names: &[&str]) {
    let only = std::env::var("H1_ONLY").ok();
    let mut report = String::new();
    let mut failures = 0;
    for name in names {
        if only
            .as_ref()
            .is_some_and(|only| !name.contains(only.as_str()))
        {
            continue;
        }
        let index = fixture
            .base
            .scenarios
            .iter()
            .position(|scenario| scenario.name == *name)
            .unwrap_or_else(|| panic!("the fixture has no scenario {name:?}; regenerate it"));
        let frames = fixture.base.scenarios[index].frames.len();
        match replay_ride(fixture, index) {
            None => return,
            Some(differences) if differences.is_empty() => {
                let _ = writeln!(report, "OK   {name} ({frames} frames match)");
            }
            Some(differences) => {
                failures += 1;
                let _ = writeln!(report, "FAIL {name} ({frames} frames)\n{differences}");
            }
        }
    }
    eprintln!("{report}");
    assert_eq!(
        failures, 0,
        "{failures} boat scenario(s) diverge from vanilla:\n{report}"
    );
}

/// Every scenario of the committed fixture, in one test: they share the real assets' load, and
/// the report lists them all.
#[test]
fn every_boat_scenario_matches_the_real_client() {
    let path = std::env::var("BOAT_FIXTURE").unwrap_or_else(|_| BOAT_FIXTURE.to_owned());
    let Some(fixture) = load_boats_from(&path) else {
        return;
    };
    let names: Vec<&str> = fixture
        .base
        .scenarios
        .iter()
        .map(|scenario| scenario.name.as_str())
        .collect();
    check_rides(&fixture, &names);
}
