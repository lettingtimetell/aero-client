//! Pictures of an ender dragon against the sky with each built-in shader pack, and of the
//! Underwater pack's refraction wobble.
//!
//! Drives the real client over the SkyWars benchmark capture on a headless GPU (as the packs'
//! own picture harnesses do), spawns an ender dragon in the sky in front of the camera, and
//! writes PNGs with every pack off and on.
//!
//! ```text
//! MC_SHD_PNG_DIR=<dir> MC_JARS_DIR=<jars> cargo test -p mc-client \
//!     --test shaderpack_dragon_pictures -- --ignored --nocapture --test-threads=1
//! ```
//!
//! `MC_SHD_MODS_JSON=<file>` starts the client with that mod settings file (every pack is then
//! switched on and off here, its other options kept).

use std::path::{Path, PathBuf};

use mc_client::app::campath::CameraScript;
use mc_client::app::config::LoginMode;
use mc_client::sync::TrackedKind;
use mc_client::{Client, ClientConfig};
use mc_data::EntityType;
use mc_math::DVec3;
use mc_physics::state::MoveInput;
use mc_render::{Camera, Gpu, GpuOptions, PhaseList};

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
/// Ticks to run before posing: the join, the chunks and the players have settled by 280.
const SETTLE_TICKS: u32 = 285;
/// The SkyWars benchmark capture, relative to this crate.
const CAPTURE: &str =
    "../../optimization/scratch/skywars-scene-2026-11-05/captures/sw-mega-doubles-mid.mccap";
const PACKS: [&str; 3] = ["shaders_classic", "shaders_dreamy", "shaders_underwater"];
const UNDERWATER: &str = "shaders_underwater";
/// A network id no capture entity uses.
const DRAGON_ID: i32 = 900_001;

struct Rig {
    client: Client,
    gpu: Gpu,
    phases: PhaseList,
    camera: Camera,
    out: PathBuf,
    width: u32,
    height: u32,
    _dir: tempfile::TempDir,
}

/// Where the camera stands and looks.
#[derive(Debug, Clone, Copy)]
struct Pose {
    feet: DVec3,
    yaw: f32,
    pitch: f32,
}

impl Pose {
    /// Stand at `feet` and look at `target`.
    fn looking_at(feet: DVec3, target: DVec3) -> Pose {
        let eye = feet + DVec3::new(0.0, 1.62, 0.0);
        let d = target - eye;
        let horizontal = (d.x * d.x + d.z * d.z).sqrt();
        Pose {
            feet,
            yaw: (-d.x).atan2(d.z).to_degrees() as f32,
            pitch: (-d.y).atan2(horizontal).to_degrees() as f32,
        }
    }
}

impl Rig {
    fn new(width: u32, height: u32) -> Option<Rig> {
        let out = PathBuf::from(std::env::var_os("MC_SHD_PNG_DIR")?);
        std::fs::create_dir_all(&out).ok()?;
        let capture = Path::new(env!("CARGO_MANIFEST_DIR")).join(CAPTURE);
        if !capture.is_file() {
            eprintln!("SKIP: no SkyWars capture at {}", capture.display());
            return None;
        }
        let dir = tempfile::tempdir().ok()?;
        if let Some(mods) = std::env::var_os("MC_SHD_MODS_JSON") {
            std::fs::copy(&mods, dir.path().join("mc-rs-mods.json")).expect("copy the mods file");
        }
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("BenchBot".to_owned()),
            replay: Some(capture),
            replay_step_micros: 50_000,
            replay_camera: CameraScript::Fixed,
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("SKIP: no vanilla jar (set MC_JARS_DIR)");
            return None;
        }
        let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        let gpu = Gpu::headless(
            width,
            height,
            GpuOptions {
                vsync: false,
                sample_count: 1,
                low_power: false,
            },
        )
        .ok()?;
        let mut phases = PhaseList::new();
        client.install(&gpu, &mut phases, width, height);
        client.connect("replay.invalid", 25565);
        let mut camera = Camera::default();
        camera.set_viewport(width, height);
        Some(Rig {
            client,
            gpu,
            phases,
            camera,
            out,
            width,
            height,
            _dir: dir,
        })
    }

    /// One frame without a tick and without a poll.
    fn render(&mut self) -> Vec<u8> {
        self.client.frame(&self.gpu, &mut self.camera, 1.0);
        let frame = self.gpu.acquire().expect("acquire");
        self.phases
            .render(&self.gpu, frame.view(), &self.camera, 1.0);
        let pixels = frame.read_pixels(&self.gpu).expect("read back");
        frame.present(&self.gpu.queue);
        pixels
    }

    /// One poll, one tick and one frame.
    fn tick(&mut self) {
        self.client.poll();
        self.client.tick(&MoveInput::default());
        self.client.frame(&self.gpu, &mut self.camera, 1.0);
        let frame = self.gpu.acquire().expect("acquire");
        self.phases
            .render(&self.gpu, frame.view(), &self.camera, 1.0);
        frame.present(&self.gpu.queue);
    }

    fn pose(&mut self, pose: Pose) {
        let session = self.client.session_mut().expect("a session");
        let predictor = session.predictor_mut().expect("a player");
        predictor.state.pos = pose.feet;
        predictor.state.yaw = pose.yaw;
        predictor.state.pitch = pose.pitch;
    }

    /// Render until the mesher is idle for a few frames. At most a minute.
    fn settle(&mut self, pose: Pose) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut quiet = 0;
        let mut frames = 0u32;
        let busy = |client: &Client| {
            client.mesh_queue_len()
                + client.mesh_queue_deferred_len()
                + client.mesh_queue_in_flight_len()
                + client
                    .render()
                    .map_or(0, |r| r.terrain.borrow().pending_ready_upload_count())
        };
        while std::time::Instant::now() < deadline && quiet < 5 {
            self.pose(pose);
            self.render();
            frames += 1;
            if frames.is_multiple_of(20) {
                self.tick();
            }
            quiet = if busy(&self.client) == 0 {
                quiet + 1
            } else {
                0
            };
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        eprintln!(
            "settled after {frames} frames (mesher backlog {})",
            busy(&self.client)
        );
    }

    fn settings<R>(&mut self, edit: impl FnOnce(&mut mc_mods::ModSettings) -> R) {
        let _ = edit(self.client.mod_settings_mut());
    }

    /// Render a few frames (settings reach the phases one frame late) and save the last one.
    fn shot(&mut self, name: &str, pose: Pose) -> Vec<u8> {
        let mut pixels = Vec::new();
        for _ in 0..6 {
            self.pose(pose);
            pixels = self.render();
        }
        let path = self.out.join(format!("{name}.png"));
        image::save_buffer(
            &path,
            &pixels,
            self.width,
            self.height,
            image::ColorType::Rgba8,
        )
        .expect("write png");
        eprintln!("wrote {}", path.display());
        pixels
    }

    fn viewer(&self) -> DVec3 {
        self.client
            .session()
            .and_then(|s| s.predictor())
            .map(|p| p.state.pos)
            .expect("the viewer exists")
    }

    /// Spawn (or move) an ender dragon with its feet at `pos`, turned to `yaw`.
    fn spawn_dragon(&mut self, pos: DVec3, yaw: f32) {
        let session = self.client.session_mut().expect("a session");
        let state = session.state_mut();
        let server = [
            (pos.x * 32.0).floor() as i32,
            (pos.y * 32.0).floor() as i32,
            (pos.z * 32.0).floor() as i32,
        ];
        state.entities.spawn(
            &mut state.world,
            DRAGON_ID,
            TrackedKind::Type(EntityType::EnderDragon),
            None,
            server,
            yaw,
            0.0,
            DVec3::ZERO,
            mc_world::Metadata::new(),
        );
    }

    fn despawn_dragon(&mut self) {
        let session = self.client.session_mut().expect("a session");
        let state = session.state_mut();
        state.entities.despawn(&mut state.world, DRAGON_ID);
    }
}

fn time(s: &mut mc_mods::ModSettings, hours: f32) {
    s.set_enabled("time_changer", true);
    s.set_f32("time_changer", "time", hours);
}

fn only_pack(s: &mut mc_mods::ModSettings, pack: Option<&str>) {
    for id in PACKS {
        s.set_enabled(id, Some(id) == pack);
    }
}

/// Where two frames differ: the frame dimmed, with differing pixels in red (brighter = larger).
/// Returns the number of differing pixels.
fn diff_mask(out: &Path, name: &str, a: &[u8], b: &[u8], width: u32, height: u32) -> usize {
    let mut mask = Vec::with_capacity(a.len());
    let mut count = 0;
    for (p, q) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        let d: u32 = (0..3).map(|c| u32::from(p[c].abs_diff(q[c]))).sum();
        if d > 0 {
            count += 1;
            mask.extend_from_slice(&[(64 + d * 8).min(255) as u8, 0, 0, 255]);
        } else {
            mask.extend_from_slice(&[p[0] / 4, p[1] / 4, p[2] / 4, 255]);
        }
    }
    let path = out.join(format!("{name}.png"));
    image::save_buffer(&path, &mask, width, height, image::ColorType::Rgba8).expect("write");
    count
}

/// One look at the dragon, with and without it, every pack off and on (the Underwater pack with
/// its wobble off and on). Writes each picture and, per setup, a mask of the pixels the dragon
/// changes: ideally the dragon's own pixels only.
fn dragon_set(rig: &mut Rig, label: &str, pose: Pose, dragon: DVec3, yaw: f32) {
    let mut setups: Vec<(String, Option<&str>, bool)> = vec![("off".to_owned(), None, false)];
    for pack in PACKS {
        setups.push((pack.to_owned(), Some(pack), false));
        if pack == UNDERWATER {
            setups.push((format!("{pack}_wobble"), Some(pack), true));
        }
    }
    for (name, pack, wobble) in setups {
        rig.settings(|s| {
            only_pack(s, pack);
            s.set_bool(UNDERWATER, "refraction", wobble);
        });
        if pack == Some(UNDERWATER) {
            let _ = mc_render::shaderpack::caustics::Caustics::default().wait();
        }
        rig.spawn_dragon(dragon, yaw);
        let with = rig.shot(&format!("{label}_{name}"), pose);
        rig.despawn_dragon();
        let without = rig.shot(&format!("{label}_{name}_nodragon"), pose);
        let (w, h) = (rig.width, rig.height);
        let changed = diff_mask(
            &rig.out,
            &format!("{label}_{name}_dragondiff"),
            &with,
            &without,
            w,
            h,
        );
        eprintln!("{label} {name}: the dragon changes {changed} pixels");
    }
    rig.settings(|s| {
        only_pack(s, None);
        s.set_bool(UNDERWATER, "refraction", false);
    });
}

#[test]
#[ignore = "writes PNGs of the real SkyWars scene; run by hand (see the module docs)"]
fn dragon_against_each_pack_sky() {
    let Some(mut rig) = Rig::new(WIDTH, HEIGHT) else {
        return;
    };
    rig.settings(|s| {
        s.set_enabled("vignette", false);
        // Its marine snow and shafts move every frame; keep them out of the diffs.
        s.set_bool(UNDERWATER, "marine_snow", false);
        s.set_bool(UNDERWATER, "light_shafts", false);
        only_pack(s, None);
        time(s, 12.5);
    });
    for _ in 0..SETTLE_TICKS {
        rig.tick();
    }
    let me = rig.viewer();
    eprintln!("viewer feet {me:?}");
    // In the open air well above the islands.
    let feet = me + DVec3::new(0.0, 30.0, -10.0);
    let dragon = feet + DVec3::new(-4.0, 16.0, 30.0);
    rig.settle(Pose::looking_at(feet, dragon));
    rig.spawn_dragon(dragon, 90.0);
    for _ in 0..3 {
        rig.tick();
    }
    let ahead = Pose::looking_at(feet, dragon + DVec3::new(0.0, 2.0, 0.0));
    dragon_set(&mut rig, "ahead", ahead, dragon, 90.0);
    // Right under it, looking up past it toward the noon sun.
    let below = dragon + DVec3::new(10.0, -24.0, -6.0);
    let up = Pose::looking_at(below, dragon + DVec3::new(0.0, 2.0, 0.0));
    dragon_set(&mut rig, "up", up, dragon, 30.0);
    // Far away (beyond the fog's start), the way it circles a lobby.
    let far = feet + DVec3::new(20.0, 30.0, 105.0);
    let distant = Pose::looking_at(feet, far + DVec3::new(0.0, 2.0, 0.0));
    dragon_set(&mut rig, "far", distant, far, 90.0);
}
