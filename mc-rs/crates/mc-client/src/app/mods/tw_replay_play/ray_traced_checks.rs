//! The light of a ray traced pack in a replay: it gathers while the picture stands still, goes on
//! through everything that plays, and takes nothing along where the replay jumps. Test-only.
//!
//! They draw a small room of their own on a graphics card with ray queries, so they run by hand:
//!
//! ```text
//! MC_JARS_DIR=<jars> cargo test -p mc-client --lib ray_traced_checks -- --ignored --nocapture
//! ```
//!
//! With `MC_RT_CHECKS_DIR` set to a folder, some of their pictures are left there.

use mc_math::{BlockPos, DVec3};
use mc_physics::state::MoveInput;
use mc_protocol::chunk::{extracted_data_size, ChunkData};
use mc_protocol::play::{s2c, S2CPlay};
use mc_protocol::v5::{self, S2CPlay5};
use mc_protocol::PacketBuffer;
use mc_render::{Camera, Gpu, GpuOptions, PhaseList};
use mc_replay::{Record, ReplayMeta, ReplayTime, StreamId};
use mc_version::GameVersion;

use super::super::super::Client;
use super::codec::{FrameRecord, KeyRecord, TickRecord, KIND_FRAME, KIND_TICK};
use super::ReplayCameraMode;
use crate::app::config::{ClientConfig, LoginMode};

/// One tick of replay time (µs).
const TICK_US: ReplayTime = 50_000;
/// How long the replay is, and when its one lamp moves from the left wall to the right one.
const TICKS: u64 = 400;
const SWAP: ReplayTime = 10_000_000;
const AIR: i32 = 0;
const STONE: i32 = 1 << 4;
const GLOWSTONE: i32 = 89 << 4;
const QUARTZ: i32 = 155 << 4;
const LEFT: BlockPos = BlockPos::new(12, 67, 8);
const RIGHT: BlockPos = BlockPos::new(3, 67, 8);
/// Where the player stands: beside the camera, so that nothing of them is in the picture (the two
/// versions give somebody without a skin of their own a different one).
const STAND: DVec3 = DVec3::new(12.5, 65.0, 2.6);

/// What the server of the recording sends.
#[derive(Clone, Copy)]
enum Sent {
    Join,
    Night,
    /// Solid stone from y 64 to 79, with a closed room, a pillar in it, the lamp on the left and a
    /// floor that mirrors it inside the column at 0, 0.
    Column(i32, i32),
    Stand,
    Block(BlockPos, i32),
}

/// The block states of a column's section at y 64, in the order the server sends them.
fn blocks(chunk_x: i32, chunk_z: i32) -> Vec<i32> {
    let room = 2..14;
    let mut states = Vec::with_capacity(4096);
    for y in 64..80 {
        for z in 0..16 {
            for x in 0..16 {
                let inside = (chunk_x, chunk_z) == (0, 0) && room.contains(&x) && room.contains(&z);
                let hollow = inside && (65..70).contains(&y);
                states.push(match BlockPos::new(x, y, z) {
                    BlockPos { y: 64, .. } if inside => QUARTZ,
                    LEFT if hollow => GLOWSTONE,
                    BlockPos { x: 7, z: 9, .. } => STONE,
                    _ if hollow => AIR,
                    _ => STONE,
                });
            }
        }
    }
    states
}

impl Sent {
    fn to_1_8_9(self) -> S2CPlay {
        match self {
            Sent::Join => S2CPlay::JoinGame(s2c::JoinGame {
                entity_id: 7,
                hardcore_mode: false,
                game_mode: 1,
                dimension: 0,
                difficulty: 1,
                max_players: 20,
                level_type: "default".into(),
                reduced_debug_info: false,
            }),
            Sent::Night => S2CPlay::TimeUpdate(s2c::TimeUpdate {
                total_world_time: 0,
                world_time: -18_000,
            }),
            Sent::Column(chunk_x, chunk_z) => {
                let mut data = Vec::with_capacity(extracted_data_size(1, true, true));
                for state in blocks(chunk_x, chunk_z) {
                    data.extend_from_slice(&(state as u16).to_le_bytes());
                }
                // No light of the world's own: the rays bring all there is. Then the biomes,
                // plains.
                data.resize(data.len() + 2 * 2048, 0);
                data.resize(data.len() + 256, 1);
                assert_eq!(data.len(), extracted_data_size(1, true, true));
                S2CPlay::ChunkData(ChunkData {
                    chunk_x,
                    chunk_z,
                    ground_up_continuous: true,
                    primary_bit_mask: 1 << 4,
                    data,
                })
            }
            Sent::Stand => S2CPlay::PlayerPositionLook(s2c::PlayerPositionLook {
                x: STAND.x,
                y: STAND.y,
                z: STAND.z,
                yaw: 0.0,
                pitch: 0.0,
                flags: 0,
            }),
            Sent::Block(position, block_state_id) => S2CPlay::BlockChange(s2c::BlockChange {
                position,
                block_state_id,
            }),
        }
    }

    fn to_1_7_10(self) -> S2CPlay5 {
        match self {
            Sent::Join => S2CPlay5::JoinGame(v5::s2c::JoinGame {
                entity_id: 7,
                hardcore_mode: false,
                game_mode: 1,
                dimension: 0,
                difficulty: 1,
                max_players: 20,
                level_type: "default".into(),
            }),
            Sent::Night => S2CPlay5::TimeUpdate(v5::s2c::TimeUpdate {
                total_world_time: 0,
                world_time: -18_000,
            }),
            Sent::Column(chunk_x, chunk_z) => {
                let mut data: Vec<u8> = blocks(chunk_x, chunk_z)
                    .into_iter()
                    .map(|state| (state >> 4) as u8)
                    .collect();
                // The metadata and both lights, then the biomes.
                data.resize(data.len() + 3 * 2048, 0);
                data.resize(data.len() + 256, 1);
                S2CPlay5::ChunkData(v5::chunk::ChunkData::from_raw(
                    chunk_x,
                    chunk_z,
                    true,
                    1 << 4,
                    0,
                    &data,
                ))
            }
            Sent::Stand => S2CPlay5::PlayerPosLook(v5::s2c::PlayerPosLook {
                x: STAND.x,
                y: STAND.y + 1.62,
                z: STAND.z,
                yaw: 0.0,
                pitch: 0.0,
                on_ground: false,
            }),
            Sent::Block(at, state) => S2CPlay5::BlockChange(v5::s2c::BlockChange {
                x: at.x,
                y: at.y as u8,
                z: at.z,
                block_id: state >> 4,
                metadata: 0,
            }),
        }
    }

    /// As the recorder writes it on a connection of `version`: the id, then the body.
    fn record(self, time: ReplayTime, version: GameVersion) -> Record {
        let mut buf = PacketBuffer::new();
        if version.is_1_7_10() {
            let packet = self.to_1_7_10();
            buf.write_varint(packet.id());
            packet.write(&mut buf);
        } else {
            let packet = self.to_1_8_9();
            buf.write_varint(packet.id());
            packet.write(&mut buf);
        }
        Record {
            time,
            stream: StreamId::Packet,
            payload: buf.as_slice().to_vec(),
        }
    }
}

/// Twenty seconds in the room at night, three frames a tick.
fn recording(version: GameVersion) -> Vec<Record> {
    let mut start = vec![Sent::Join, Sent::Night];
    for x in -1..=1 {
        for z in -1..=1 {
            start.push(Sent::Column(x, z));
        }
    }
    start.push(Sent::Stand);
    let mut out: Vec<Record> = start
        .into_iter()
        .map(|sent| sent.record(0, version))
        .collect();
    for tick in 0..TICKS {
        let time = tick * TICK_US;
        if time == SWAP {
            for sent in [Sent::Block(LEFT, AIR), Sent::Block(RIGHT, GLOWSTONE)] {
                out.push(sent.record(time, version));
            }
        }
        out.push(Record {
            time,
            stream: StreamId::Client(KIND_TICK),
            payload: TickRecord {
                client_tick: tick,
                input_allowed: true,
                keys: KeyRecord::default(),
                input: MoveInput::default(),
                third_person_view: 0,
                held_slot: 0,
                player: None,
            }
            .encode(),
        });
        for third in 0..3 {
            out.push(Record {
                time: time + third * TICK_US / 3,
                stream: StreamId::Client(KIND_FRAME),
                payload: FrameRecord {
                    client_tick: tick,
                    partial: third as f32 / 3.0,
                    yaw: 0.0,
                    pitch: 0.0,
                    zoom: 1.0,
                    flags: 0,
                    glint_step_ms: 16,
                    vignette: None,
                    sub: None,
                }
                .encode(),
            });
        }
    }
    out
}

/// The room in the viewer, seen by a free camera that stands still.
struct Viewer {
    client: Client,
    gpu: Gpu,
    phases: PhaseList,
    camera: Camera,
    partial: f32,
    _dir: tempfile::TempDir,
}

impl Viewer {
    /// `None` without the vanilla jar or a card with ray queries.
    fn new(version: GameVersion) -> Option<Viewer> {
        let (width, height) = (320, 180);
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
            return None;
        }
        let gpu = Gpu::headless_ray_tracing(width, height, GpuOptions::default()).ok()?;
        if !gpu.supports_ray_tracing() {
            eprintln!("skip: no card with ray queries");
            return None;
        }
        let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        client.set_skin_downloads(false);
        client.mods.settings.set_enabled("shaders_raytraced", true);
        let mut phases = PhaseList::new();
        client.install(&gpu, &mut phases, width, height);
        client.set_replay_deterministic_mesh(true);
        let meta = ReplayMeta {
            protocol: version.protocol(),
            duration: TICKS * TICK_US,
            ..ReplayMeta::default()
        };
        client
            .replay_open_records(meta, recording(version))
            .expect("the replay opens");
        client.replay_set_camera_mode(ReplayCameraMode::Free);
        let mut camera = Camera::default();
        camera.set_viewport(width, height);
        let mut viewer = Viewer {
            client,
            gpu,
            phases,
            camera,
            partial: 0.0,
            _dir: dir,
        };
        viewer.go_to(8.5);
        Some(viewer)
    }

    /// Put the camera somewhere else along the wall it stands at.
    fn go_to(&mut self, x: f64) {
        self.client
            .replay_set_free_camera(DVec3::new(x, 67.4, 2.5), 0.0, 8.0);
    }

    /// Another picture of the moment it stands at.
    fn draw(&mut self) -> Vec<u8> {
        self.client.frame(&self.gpu, &mut self.camera, self.partial);
        let frame = self.gpu.acquire().expect("acquire");
        self.phases
            .render(&self.gpu, frame.view(), &self.camera, self.partial);
        let pixels = frame.read_pixels(&self.gpu).expect("read back");
        frame.present(&self.gpu.queue);
        pixels
    }

    /// The first picture at `seconds` that has the whole room in it.
    fn at(&mut self, seconds: f64) -> Vec<u8> {
        self.partial = self.client.replay_render_at((seconds * 1e6) as ReplayTime);
        for _ in 0..600 {
            let picture = self.draw();
            if self.client.replay_terrain_settled() && self.client.rays_have_the_world() {
                return picture;
            }
        }
        panic!("the room never came in at {seconds} s");
    }

    /// `frames` more pictures of the moment; the last one.
    fn stand(&mut self, frames: u32) -> Vec<u8> {
        for _ in 1..frames {
            self.draw();
        }
        self.draw()
    }
}

/// Leaves `picture` in the folder of `MC_RT_CHECKS_DIR`, if there is one.
fn keep(picture: &[u8], name: &str) {
    if let Some(dir) = std::env::var_os("MC_RT_CHECKS_DIR") {
        let file = std::path::Path::new(&dir).join(format!("{name}.png"));
        image::save_buffer(file, picture, 320, 180, image::ColorType::Rgba8).expect("written");
    }
}

/// The root mean square of `a - b`, in levels of 255.
fn error(a: &[u8], b: &[u8]) -> f64 {
    let squares = a
        .iter()
        .zip(b)
        .map(|(a, b)| f64::from(a.abs_diff(*b)).powi(2));
    (squares.sum::<f64>() / a.len() as f64).sqrt()
}

/// [`error`] of the pictures' averages over 10 x 10 pixels: grain counts little there, light in a
/// wrong place counts in full.
fn error_of_the_light(a: &[u8], b: &[u8]) -> f64 {
    let tiles = |picture: &[u8]| {
        let mut sums = vec![0.0; 32 * 18];
        for (i, pixel) in picture.chunks_exact(4).enumerate() {
            let (x, y) = (i % 320, i / 320);
            let light: f64 = pixel[..3].iter().map(|c| f64::from(*c)).sum();
            sums[y / 10 * 32 + x / 10] += light / 300.0;
        }
        sums
    };
    let (a, b) = (tiles(a), tiles(b));
    let squares: f64 = a.iter().zip(&b).map(|(a, b)| (a - b).powi(2)).sum();
    (squares / a.len() as f64).sqrt()
}

/// How much of `old` there still is in `seen`, which should look like `now`: 0 nothing, 1 all.
fn left_of(old: &[u8], now: &[u8], seen: &[u8]) -> f64 {
    let (mut along, mut whole) = (0.0, 0.0);
    for ((old, now), seen) in old.iter().zip(now).zip(seen) {
        let away = f64::from(*old) - f64::from(*now);
        along += (f64::from(*seen) - f64::from(*now)) * away;
        whole += away * away;
    }
    along / whole
}

#[test]
#[ignore = "draws on a graphics card with ray queries; run by hand"]
fn the_light_gathers_while_a_replay_stands_and_starts_over_where_it_jumps() {
    let Some(mut viewer) = Viewer::new(GameVersion::V1_8_9) else {
        return;
    };
    // Both lamps' light, gathered for long.
    viewer.at(5.0);
    let left = viewer.stand(1500);
    viewer.at(15.0);
    let right = viewer.stand(1500);
    let apart = error(&left, &right);
    eprintln!("the lamps' pictures are {apart:.2} levels apart");
    assert!(apart > 8.0, "each lamp lights the room its own way");

    // From one lamp's time into the other's and back: a first picture has grain, but none of the
    // light it comes from.
    let mut grain = 0.0;
    for (seconds, old, now) in [
        (5.0, &right, &left),
        (15.0, &left, &right),
        (5.0, &right, &left),
    ] {
        let first = viewer.at(seconds);
        let left_over = left_of(old, now, &first);
        grain = error(&first, now);
        eprintln!("to {seconds} s: {left_over:.3} of the old light, {grain:.2} levels of grain");
        assert!(
            left_over.abs() < 0.1,
            "{left_over} of the old light at {seconds} s"
        );
        viewer.stand(60);
    }

    // It plays a second, and stands: the grain goes away, and stays away.
    viewer.at(4.0);
    let mut picture = Vec::new();
    for frame in 1..=60 {
        picture = viewer.at(4.0 + f64::from(frame) / 60.0);
    }
    let playing = error(&picture, &left);
    let half_a_second = error(&viewer.stand(60), &left);
    let long = error(&viewer.stand(600), &left);
    eprintln!("grain: playing {playing:.3}, paused {half_a_second:.3}, for long {long:.3}");
    assert!(playing < 0.8 * grain, "playing on gathers light");
    assert!(half_a_second < 0.8 * playing, "a pause gathers more");
    assert!(long < 0.7 * half_a_second, "and ever more");

    // A step on goes on with it. A step back builds the world again: its light starts over, and
    // gathers just as well.
    let on = error(&viewer.at(5.0 + 1.0 / 60.0), &left);
    viewer.at(5.0);
    let back = error(&viewer.stand(120), &left);
    eprintln!("grain: a step on {on:.3}, a while after a step back {back:.3}");
    assert!(on < playing, "a step on keeps the light");
    assert!(back < half_a_second, "a step back starts over and gathers");
}

/// The lamp's mirror image lies elsewhere for another eye: none of it stays where it was when the
/// camera jumps (from behind the player to their eyes, say). The light on the walls goes on.
#[test]
#[ignore = "draws on a graphics card with ray queries; run by hand"]
fn a_jump_of_the_camera_leaves_no_reflection_behind() {
    let Some(mut viewer) = Viewer::new(GameVersion::V1_8_9) else {
        return;
    };
    viewer.at(5.0);
    let here = viewer.stand(1000);
    viewer.at(15.0);
    let after_a_cut = error_of_the_light(&viewer.at(5.0), &here);

    viewer.go_to(4.5);
    let there = viewer.stand(300);
    viewer.go_to(8.5);
    let after_a_jump = error_of_the_light(&viewer.draw(), &here);
    let apart = error_of_the_light(&there, &here);
    eprintln!(
        "the light after a cut {after_a_cut:.3}, after a jump {after_a_jump:.3}; the two places \
         {apart:.2} apart"
    );
    assert!(apart > 4.0, "the two places look different");
    assert!(
        after_a_jump < 1.5 * after_a_cut,
        "nothing stays where the other place saw it"
    );
}

#[test]
#[ignore = "draws on a graphics card with ray queries; run by hand"]
fn a_1_7_10_replay_is_lit_like_a_1_8_9_one() {
    let mut pictures = Vec::new();
    for version in [GameVersion::V1_8_9, GameVersion::V1_7_10] {
        let Some(mut viewer) = Viewer::new(version) else {
            return;
        };
        for seconds in [5.0, 15.0] {
            viewer.at(seconds);
            let picture = viewer.stand(600);
            keep(&picture, &format!("{version:?}-{seconds}"));
            pictures.push(picture);
        }
    }
    for (moment, name) in ["the lamp on the left", "on the right"].iter().enumerate() {
        let apart = error(&pictures[moment], &pictures[moment + 2]);
        eprintln!("{name}: the versions are {apart:.3} levels apart");
        assert!(apart < 0.5, "{name}: {apart} levels apart");
    }
}
