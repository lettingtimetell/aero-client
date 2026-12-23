//! Ray Traced Shaders' picture and timing harness (`shaders_raytraced`, every preset up to path
//! tracing).
//!
//! Drives the real client over the SkyWars benchmark capture on a headless GPU (the rig of
//! `tw_classic_pictures.rs`, copied so the lanes never edit one file), builds a small night scene
//! beside the viewer (a pool, light blocks of every color, metal blocks, leaves, a cactus, grass
//! and flowers) and writes PNGs with the pack off and on, per preset, and of the leaves with fancy
//! and fast graphics. It fails on any GPU validation error, and checks that the ray-traced passes
//! really ran (their own exposure setting changes the frame). Skipped on a device without ray
//! queries.
//!
//! ```text
//! MC_TW_SA_PNG_DIR=<dir> MC_JARS_DIR=<jars> cargo test -p mc-client --test tw_raytraced_pictures \
//!     -- --ignored --nocapture --test-threads=1
//! MC_GPU_TIMING=1 ... raytraced_gpu_timings          (GPU time per phase at 1440p)
//! MC_TW_RT_PACK=<resource pack folder> ...           (either, with that pack selected)
//! MC_TW_RT_TILT=<degrees> ... raytraced_gpu_timings  (timings with that sun path tilt)
//! ```

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mc_client::app::campath::CameraScript;
use mc_client::app::config::LoginMode;
use mc_client::{Client, ClientConfig};
use mc_data::{BlockId, BlockState};
use mc_math::{BlockPos, DVec3};
use mc_physics::state::MoveInput;
use mc_render::{Camera, Gpu, GpuOptions, PhaseList};

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
const SETTLE_TICKS: u32 = 285;
const CAPTURE: &str =
    "../../optimization/scratch/skywars-scene-2026-11-05/captures/sw-mega-doubles-mid.mccap";
const RT: &str = "shaders_raytraced";
/// The presets in `preset` order (Custom left out).
const PRESETS: [&str; 5] = ["performance", "balanced", "high", "ultra", "path_traced"];

struct Rig {
    client: Client,
    gpu: Gpu,
    phases: PhaseList,
    camera: Camera,
    out: PathBuf,
    width: u32,
    height: u32,
    errors: Arc<Mutex<Vec<String>>>,
    _dir: tempfile::TempDir,
}

#[derive(Debug, Clone, Copy)]
struct Pose {
    feet: DVec3,
    yaw: f32,
    pitch: f32,
}

impl Rig {
    fn new(width: u32, height: u32) -> Option<Rig> {
        let out = PathBuf::from(std::env::var_os("MC_TW_SA_PNG_DIR")?);
        std::fs::create_dir_all(&out).ok()?;
        let capture = Path::new(env!("CARGO_MANIFEST_DIR")).join(CAPTURE);
        if !capture.is_file() {
            eprintln!("SKIP: no SkyWars capture at {}", capture.display());
            return None;
        }
        let dir = tempfile::tempdir().ok()?;
        let mut config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("BenchBot".to_owned()),
            replay: Some(capture),
            replay_step_micros: 50_000,
            replay_camera: CameraScript::Fixed,
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        // MC_TW_RT_PACK=<pack folder or zip>: render with that resource pack selected (its
        // normal and specular maps feed the ray tracer).
        let pack = std::env::var_os("MC_TW_RT_PACK").map(PathBuf::from);
        if let Some(pack) = &pack {
            let name = pack.file_name()?.to_string_lossy().into_owned();
            config.resource_pack_dir = pack.parent()?.to_path_buf();
            config.resource_pack_fallback_dir = None;
            std::fs::write(
                dir.path().join("options.txt"),
                format!("resourcePacks:[\"{name}\"]\n"),
            )
            .ok()?;
            eprintln!("resource pack: {name}");
        }
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("SKIP: no vanilla jar (set MC_JARS_DIR)");
            return None;
        }
        let mut gpu = Gpu::headless_ray_tracing(
            width,
            height,
            GpuOptions {
                vsync: false,
                sample_count: 1,
                low_power: false,
            },
        )
        .ok()?;
        if !gpu.supports_ray_tracing() {
            eprintln!("SKIP: this device has no ray queries");
            return None;
        }
        // Every GPU error is a failure here (the game's own handler would end the process).
        let errors = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&errors);
        gpu.device.on_uncaptured_error(Arc::new(move |e| {
            eprintln!("GPU ERROR: {e}");
            sink.lock().unwrap().push(e.to_string());
        }));
        let mut phases = PhaseList::new();
        let mut client = if pack.is_some() {
            // The game's own path: the atlas is baked at the device's texture limit, which a
            // high-resolution pack needs (the synchronous load keeps a 2048 fallback).
            let mut client = Client::new_deferred(config).expect("boot");
            client.install_loading_ui(&gpu, &mut phases, width, height);
            let mut camera = Camera::default();
            let mut frames = 0u64;
            while client.is_loading() && frames < 400 {
                frames += 1;
                client.step_loading(&gpu, &mut phases, width, height, frames * 200);
                client.frame(&gpu, &mut camera, 0.0);
                let frame = gpu.acquire().expect("acquire");
                phases.render(&gpu, frame.view(), &camera, 0.0);
                frame.present(&gpu.queue);
            }
            if let Some(error) = client.fatal_error() {
                panic!("the assets must load: {error}");
            }
            assert!(!client.is_loading(), "the deferred load must finish");
            client
        } else {
            let mut client =
                Client::new(config, &mut |_, _| {}).expect("the real assets must load");
            client.install(&gpu, &mut phases, width, height);
            client
        };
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
            errors,
            _dir: dir,
        })
    }

    fn render(&mut self) -> Vec<u8> {
        self.client.frame(&self.gpu, &mut self.camera, 1.0);
        let frame = self.gpu.acquire().expect("acquire");
        self.phases
            .render(&self.gpu, frame.view(), &self.camera, 1.0);
        let pixels = frame.read_pixels(&self.gpu).expect("read back");
        frame.present(&self.gpu.queue);
        pixels
    }

    fn render_only(&mut self) {
        self.client.frame(&self.gpu, &mut self.camera, 1.0);
        let frame = self.gpu.acquire().expect("acquire");
        self.phases
            .render(&self.gpu, frame.view(), &self.camera, 1.0);
        frame.present(&self.gpu.queue);
        // A headless frame has no swap chain to hold the CPU back: wait for it, or a slow GPU
        // queues hundreds of frames (a settle is 300) and their upload buffers pile up in memory.
        let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
    }

    fn tick(&mut self) {
        self.client.poll();
        self.client.tick(&MoveInput::default());
        self.render_only();
    }

    fn pose(&mut self, pose: Pose) {
        let session = self.client.session_mut().expect("a session");
        let predictor = session.predictor_mut().expect("a player");
        predictor.state.pos = pose.feet;
        predictor.state.yaw = pose.yaw;
        predictor.state.pitch = pose.pitch;
    }

    fn settings<R>(&mut self, edit: impl FnOnce(&mut mc_mods::ModSettings) -> R) {
        let _ = edit(self.client.mod_settings_mut());
    }

    /// Let a mesher-mode change land and the acceleration structures build, holding `pose`.
    fn settle(&mut self, pose: Pose) {
        for _ in 0..300 {
            self.pose(pose);
            self.render_only();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Render enough frames for the temporal accumulation to converge, then save the last one.
    fn shot(&mut self, name: &str, pose: Pose) -> Vec<u8> {
        for _ in 0..40 {
            self.pose(pose);
            self.render_only();
        }
        self.pose(pose);
        let pixels = self.render();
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

    fn set(&mut self, pos: BlockPos, state: BlockState) {
        let session = self.client.session_mut().expect("a session");
        session.state_mut().world.set_block(pos, state);
    }

    /// A small night street beside the viewer: a pool, a row of light blocks of every color,
    /// metal blocks to reflect them, and air above it all.
    fn build_scene(&mut self, ground: BlockPos) {
        let water = BlockState::new(BlockId(9), 0);
        for x in -6..=6 {
            for z in -2..=10 {
                for y in 1..6 {
                    self.set(
                        BlockPos::new(ground.x + x, ground.y + y, ground.z + z),
                        BlockState::AIR,
                    );
                }
                // A stone street to stand the lights on.
                self.set(
                    BlockPos::new(ground.x + x, ground.y, ground.z + z),
                    BlockState::new(BlockId(1), 0),
                );
            }
        }
        // A pool two blocks deep over sand, walled in with stone (the island may end below the
        // street).
        for x in -3..=3 {
            for z in 1..=6 {
                for y in [1, 2] {
                    self.set(
                        BlockPos::new(ground.x + x, ground.y - y, ground.z + z),
                        BlockState::new(BlockId(1), 0),
                    );
                }
            }
        }
        for x in -2..=2 {
            for z in 2..=5 {
                self.set(BlockPos::new(ground.x + x, ground.y, ground.z + z), water);
                self.set(
                    BlockPos::new(ground.x + x, ground.y - 1, ground.z + z),
                    water,
                );
                self.set(
                    BlockPos::new(ground.x + x, ground.y - 2, ground.z + z),
                    BlockState::new(BlockId(12), 0),
                );
            }
        }
        // Lights along the far side: glowstone, sea lantern, lit redstone lamp, a torch,
        // a jack o'lantern, still lava, lit redstone torches.
        let lights = [
            (-6, BlockState::new(BlockId(89), 0)),
            (-4, BlockState::new(BlockId(169), 0)),
            (-2, BlockState::new(BlockId(124), 0)),
            (0, BlockState::new(BlockId(50), 5)),
            (2, BlockState::new(BlockId(91), 2)),
            (4, BlockState::new(BlockId(76), 5)),
            (6, BlockState::new(BlockId(89), 0)),
        ];
        for (x, state) in lights {
            self.set(
                BlockPos::new(ground.x + x, ground.y + 1, ground.z + 8),
                state,
            );
        }
        self.set(
            BlockPos::new(ground.x + 5, ground.y, ground.z + 3),
            BlockState::new(BlockId(11), 0),
        );
        // Foliage at the left edge: a 2x2 pillar of oak leaves (the screenshot that showed holes
        // lit like day), a cactus at the right edge, grass and flowers along the near side.
        for y in 1..=5 {
            for (x, z) in [(6, 1), (6, 2), (5, 1), (5, 2)] {
                self.set(
                    BlockPos::new(ground.x + x, ground.y + y, ground.z + z),
                    BlockState::new(BlockId(18), 0),
                );
            }
        }
        for y in 1..=3 {
            self.set(
                BlockPos::new(ground.x - 6, ground.y + y, ground.z + 1),
                BlockState::new(BlockId(81), 0),
            );
        }
        for (x, state) in [
            (-3, BlockState::new(BlockId(31), 1)),
            (-2, BlockState::new(BlockId(38), 0)),
            (2, BlockState::new(BlockId(37), 0)),
            (3, BlockState::new(BlockId(31), 1)),
        ] {
            self.set(BlockPos::new(ground.x + x, ground.y + 1, ground.z), state);
        }
        // Metal and polished blocks beside the pool.
        for (x, id) in [(-4, 42), (-4, 41), (4, 57), (4, 155)] {
            let z = if id == 41 || id == 155 { 4 } else { 2 };
            self.set(
                BlockPos::new(ground.x + x, ground.y + 1, ground.z + z),
                BlockState::new(BlockId(id), 0),
            );
        }
        // A low glass wall between the pool and the lights, which show through it: plain glass,
        // light blue stained glass, plain panes and a red stained pane.
        let glass = [
            (-3, BlockState::new(BlockId(20), 0)),
            (-2, BlockState::new(BlockId(20), 0)),
            (-1, BlockState::new(BlockId(95), 3)),
            (0, BlockState::new(BlockId(20), 0)),
            (1, BlockState::new(BlockId(102), 0)),
            (2, BlockState::new(BlockId(102), 0)),
            (3, BlockState::new(BlockId(160), 14)),
        ];
        for (x, state) in glass {
            for y in 1..=2 {
                self.set(
                    BlockPos::new(ground.x + x, ground.y + y, ground.z + 6),
                    state,
                );
            }
        }
    }

    fn errors(&self) -> Vec<String> {
        self.errors.lock().unwrap().clone()
    }
}

fn time(s: &mut mc_mods::ModSettings, hours: f32) {
    s.set_enabled("time_changer", true);
    s.set_f32("time_changer", "time", hours);
}

fn differing(a: &[u8], b: &[u8]) -> f64 {
    let differ = a
        .chunks_exact(4)
        .zip(b.chunks_exact(4))
        .filter(|(p, q)| p[..3] != q[..3])
        .count();
    differ as f64 / (a.len() / 4) as f64
}

/// The mean absolute difference, in 0-255 levels per channel, over the columns left of `x_max`.
fn mean_delta(a: &[u8], b: &[u8], width: usize, x_max: usize) -> f64 {
    let (mut sum, mut n) = (0u64, 0u64);
    for (i, (p, q)) in a.chunks_exact(4).zip(b.chunks_exact(4)).enumerate() {
        if i % width < x_max {
            sum += (0..3).map(|c| u64::from(p[c].abs_diff(q[c]))).sum::<u64>();
            n += 3;
        }
    }
    sum as f64 / n.max(1) as f64
}

/// The mean absolute difference, in 0-255 levels per channel, inside a rectangle of pixels.
fn rect_delta(
    a: &[u8],
    b: &[u8],
    (xs, ys): (std::ops::Range<usize>, std::ops::Range<usize>),
) -> f64 {
    let width = WIDTH as usize;
    let (mut sum, mut n) = (0u64, 0u64);
    for y in ys {
        for x in xs.clone() {
            let i = (y * width + x) * 4;
            sum += (0..3)
                .map(|c| u64::from(a[i + c].abs_diff(b[i + c])))
                .sum::<u64>();
            n += 3;
        }
    }
    sum as f64 / n.max(1) as f64
}

/// How much the green channel varies (standard deviation, in 0-255 levels) in a rectangle of pixels.
fn contrast(pixels: &[u8], (xs, ys): (std::ops::Range<usize>, std::ops::Range<usize>)) -> f64 {
    let n = (xs.len() * ys.len()).max(1) as f64;
    let (mut sum, mut squares) = (0.0, 0.0);
    for y in ys {
        for x in xs.clone() {
            let green = f64::from(pixels[(y * WIDTH as usize + x) * 4 + 1]);
            sum += green;
            squares += green * green;
        }
    }
    (squares / n - (sum / n).powi(2)).max(0.0).sqrt()
}

#[test]
#[ignore = "writes PNGs of the real SkyWars scene; run by hand (see the module docs)"]
fn raytraced_pictures() {
    let Some(mut rig) = Rig::new(WIDTH, HEIGHT) else {
        return;
    };
    for _ in 0..SETTLE_TICKS {
        rig.tick();
    }
    let me = rig.viewer();
    eprintln!("viewer feet {me:?}");
    let ground = BlockPos::from_vec3(me + DVec3::new(0.0, -1.0, 6.0));
    rig.build_scene(ground);
    let street = Pose {
        feet: DVec3::new(
            f64::from(ground.x) + 0.5,
            f64::from(ground.y) + 1.0,
            f64::from(ground.z) - 1.5,
        ),
        yaw: 0.0,
        pitch: 16.0,
    };
    let vista = Pose {
        feet: me + DVec3::new(0.0, 6.0, -10.0),
        yaw: 0.0,
        pitch: 10.0,
    };

    rig.settings(|s| time(s, 0.0));
    rig.tick();
    rig.settle(street);
    let off = rig.shot("night_off_street", street);
    rig.shot("night_off_vista", vista);
    assert!(!rig.phases.scene_mode(), "no pack: no scene copy");

    rig.settings(|s| s.set_enabled(RT, true));
    rig.settle(street);
    let on = rig.shot("night_rt_street", street);
    rig.shot("night_rt_vista", vista);
    assert!(rig.phases.scene_mode(), "the pack draws");
    let changed = differing(&off, &on);
    eprintln!("night: ray traced vs vanilla {changed:.4}");
    assert!(changed > 0.3, "the pack changes the picture");

    // Only the ray-traced composite reads its exposure: a change proves the passes ran.
    rig.settings(|s| s.set_f32(RT, "exposure", 2.0));
    let brighter = rig.shot("night_rt_street_plus2", street);
    let by_exposure = differing(&on, &brighter);
    eprintln!("night: +2 stops changes {by_exposure:.4}");
    assert!(by_exposure > 0.2, "the ray-traced lighting ran");
    rig.settings(|s| s.set_f32(RT, "exposure", 0.0));

    // Foliage up close (fancy leaves): no holes lit like vanilla's day.
    let leaves = Pose {
        feet: DVec3::new(
            f64::from(ground.x) + 5.0,
            f64::from(ground.y) + 1.0,
            f64::from(ground.z) - 1.3,
        ),
        yaw: 0.0,
        pitch: -12.0,
    };
    rig.shot("night_rt_leaves", leaves);

    // Along the glass wall, where it reflects most.
    let glass = Pose {
        feet: DVec3::new(
            f64::from(ground.x) + 3.5,
            f64::from(ground.y) + 1.0,
            f64::from(ground.z) + 4.6,
        ),
        yaw: 70.0,
        pitch: 8.0,
    };
    let reflected = rig.shot("night_rt_glass", glass);
    // The left of this view is glass and street, no water: only the glass's reflections change.
    let (width, left) = (WIDTH as usize, WIDTH as usize * 2 / 5);
    let noise = mean_delta(
        &reflected,
        &rig.shot("night_rt_glass_again", glass),
        width,
        left,
    );
    rig.settings(|s| s.set_bool(RT, "water_reflections", false));
    let unreflected = rig.shot("night_rt_glass_unreflected", glass);
    rig.settings(|s| s.set_bool(RT, "water_reflections", true));
    let by_glass = mean_delta(&reflected, &unreflected, width, left);
    eprintln!("night: glass reflections change the left of the view by {by_glass:.3} levels (noise {noise:.3})");
    assert!(by_glass > 3.0 * noise + 0.3, "glass reflects");

    // Every preset, Performance to Path traced. A preset writes its quality settings.
    for (i, name) in PRESETS.iter().enumerate() {
        rig.settings(|s| s.set_choice(RT, "preset", i));
        rig.settle(street);
        rig.shot(&format!("night_preset{i}_{name}_street"), street);
        let s = rig.client.mod_settings_mut();
        assert_eq!(s.choice(RT, "preset"), i, "{name} stays picked");
        assert_eq!(s.bool(RT, "half_resolution"), i == 0, "{name}");
        assert_eq!(s.choice(RT, "lighting"), usize::from(i == 4), "{name}");
    }
    rig.shot("night_pt_vista", vista);
    rig.shot("night_pt_leaves", leaves);
    rig.settings(|s| s.set_choice(RT, "preset", 1));
    rig.settle(street);

    rig.settings(|s| time(s, 12.0));
    rig.tick();
    rig.settle(street);
    rig.shot("noon_rt_street", street);
    rig.shot("noon_rt_vista", vista);
    rig.shot("noon_rt_leaves", leaves);
    rig.shot("noon_rt_glass", glass);

    // Fast graphics: leaves are drawn opaque (the solid layer).
    rig.client.settings.fancy_graphics = false;
    rig.client
        .handle_action(mc_ui::screens::Action::SaveSettings);
    rig.settle(leaves);
    rig.shot("noon_rt_leaves_fast", leaves);
    rig.settings(|s| time(s, 0.0));
    rig.tick();
    rig.settle(leaves);
    rig.shot("night_rt_leaves_fast", leaves);
    rig.client.settings.fancy_graphics = true;
    rig.client
        .handle_action(mc_ui::screens::Action::SaveSettings);
    rig.settings(|s| time(s, 12.0));
    rig.tick();

    // Switching off frees everything and gives vanilla's frame back.
    rig.settings(|s| s.set_enabled(RT, false));
    rig.settle(street);
    rig.shot("noon_off_street", street);
    rig.shot("noon_off_glass", glass);
    assert!(!rig.phases.scene_mode(), "off again: no scene copy");

    let errors = rig.errors();
    assert!(errors.is_empty(), "GPU errors: {errors:#?}");
}

/// The water, the sun and the moon: the pool and the vista in the morning, at noon and just before
/// midnight, with half-resolution lighting and a bright night (the settings players use), beside
/// vanilla's water.
#[test]
#[ignore = "writes PNGs of the real SkyWars scene; run by hand (see the module docs)"]
fn raytraced_water_pictures() {
    let Some(mut rig) = Rig::new(WIDTH, HEIGHT) else {
        return;
    };
    for _ in 0..SETTLE_TICKS {
        rig.tick();
    }
    let me = rig.viewer();
    let ground = BlockPos::from_vec3(me + DVec3::new(0.0, -1.0, 6.0));
    rig.build_scene(ground);
    let at = |x: f64, y: f64, z: f64| {
        DVec3::new(
            f64::from(ground.x) + x,
            f64::from(ground.y) + y,
            f64::from(ground.z) + z,
        )
    };
    let pool = Pose {
        feet: at(0.5, 1.0, 0.3),
        yaw: 0.0,
        pitch: 38.0,
    };
    let low = Pose {
        feet: at(-1.5, 1.0, -1.5),
        yaw: 15.0,
        pitch: 12.0,
    };
    let vista = Pose {
        feet: me + DVec3::new(0.0, 6.0, -10.0),
        yaw: 0.0,
        pitch: 10.0,
    };
    rig.settings(|s| time(s, 9.0));
    rig.tick();
    rig.settle(pool);
    rig.shot("water_off_morning_pool", pool);
    rig.shot("water_off_morning_low", low);
    rig.settings(|s| {
        s.set_enabled(RT, true);
        s.set_bool(RT, "half_resolution", true);
        s.set_f32(RT, "paths", 2.0);
        s.set_f32(RT, "light_samples", 2.0);
        s.set_f32(RT, "ao_radius", 5.0);
        s.set_f32(RT, "exposure", 1.25);
        s.set_f32(RT, "night_brightness", 170.0);
        s.set_f32(RT, "moonlight", 100.0);
    });
    rig.settle(pool);
    for (hours, label) in [
        (9.0, "morning"),
        (12.0, "noon"),
        (15.5, "afternoon"),
        (23.75, "night"),
    ] {
        rig.settings(|s| time(s, hours));
        rig.tick();
        rig.settle(pool);
        rig.shot(&format!("water_rt_{label}_pool"), pool);
        rig.shot(&format!("water_rt_{label}_low"), low);
        rig.shot(&format!("water_rt_{label}_vista"), vista);
    }
    // Stained glass is not water: looking through the light blue glass block (the middle of this
    // view; no water behind it), the water's clarity changes nothing there.
    let through = Pose {
        feet: at(-0.5, 1.0, 4.3),
        yaw: 0.0,
        pitch: -5.0,
    };
    let clear = rig.shot("water_rt_night_through_glass", through);
    let again = rig.shot("water_rt_night_through_glass_again", through);
    rig.settings(|s| s.set_f32(RT, "water_clarity", 25.0));
    let murky = rig.shot("water_rt_night_through_glass_murky", through);
    rig.settings(|s| s.set_f32(RT, "water_clarity", 100.0));
    let block = (520..760, 320..560);
    let noise = rect_delta(&clear, &again, block.clone());
    let by_clarity = rect_delta(&clear, &murky, block);
    eprintln!(
        "through stained glass: water clarity changes {by_clarity:.3} levels (noise {noise:.3})"
    );
    assert!(
        by_clarity < 2.0 * noise + 0.5,
        "stained glass must not be drawn as water"
    );
    // Calm, murky water without caustics, and no tilt, for comparison.
    rig.settings(|s| {
        s.set_f32(RT, "water_waves", 0.0);
        s.set_f32(RT, "water_clarity", 25.0);
        s.set_bool(RT, "caustics", false);
        s.set_f32(RT, "sun_path_tilt", 0.0);
    });
    rig.shot("water_rt_night_calm_murky_pool", pool);
    let errors = rig.errors();
    assert!(errors.is_empty(), "GPU errors: {errors:#?}");
}

/// Daylight and rain on the street: the sun dries what "Wet streets" soaks by night, rain soaks it
/// by day too, the sun and the clouds' shadows follow their settings, and snow keeps its texture in
/// the sun.
#[test]
#[ignore = "writes PNGs of the real SkyWars scene; run by hand (see the module docs)"]
fn raytraced_daylight_pictures() {
    let Some(mut rig) = Rig::new(WIDTH, HEIGHT) else {
        return;
    };
    for _ in 0..SETTLE_TICKS {
        rig.tick();
    }
    let me = rig.viewer();
    let ground = BlockPos::from_vec3(me + DVec3::new(0.0, -1.0, 6.0));
    rig.build_scene(ground);
    let street = Pose {
        feet: DVec3::new(
            f64::from(ground.x) + 0.5,
            f64::from(ground.y) + 1.0,
            f64::from(ground.z) - 1.5,
        ),
        yaw: 0.0,
        pitch: 16.0,
    };
    // How far `edit` moves the street in front of the viewer, in levels, and how far apart two
    // pictures of the same settings are. Only the street: the glint on the sword in the hand, the
    // pool and the other players move with the clock, more so on a busy machine.
    let shows = |rig: &mut Rig, name: &str, edit: &dyn Fn(&mut mc_mods::ModSettings)| {
        rig.settle(street);
        let before = rig.shot(&format!("{name}_before"), street);
        let again = rig.shot(&format!("{name}_again"), street);
        rig.settings(|s| edit(s));
        rig.tick();
        let after = rig.shot(name, street);
        let (w, h) = (WIDTH as usize, HEIGHT as usize);
        let paving = (w * 9 / 40..w * 3 / 4, h * 28 / 45..h * 71 / 90);
        let change = rect_delta(&before, &after, paving.clone());
        let noise = rect_delta(&before, &again, paving);
        eprintln!("{name}: changes {change:.3} levels (noise {noise:.3})");
        (change, noise)
    };
    rig.settings(|s| {
        time(s, 12.0);
        s.set_enabled(RT, true);
        s.set_f32(RT, "wetness", 0.0);
        s.set_f32(RT, "cloud_shadows", 0.0);
    });
    rig.tick();
    let (change, noise) = shows(&mut rig, "day_noon_wet_streets", &|s| {
        s.set_f32(RT, "wetness", 100.0);
    });
    assert!(change < 2.0 * noise + 1.0, "dry in the midday sun");
    let (change, noise) = shows(&mut rig, "day_noon_more_sun", &|s| {
        s.set_f32(RT, "sunlight", 160.0);
    });
    assert!(change > 2.0 * noise + 2.0, "more sun shows");

    // A patch of snow (then stone again) under the viewer's feet.
    let pave = |rig: &mut Rig, block: BlockId| {
        for x in -2..=2 {
            for z in -2..=1 {
                let pos = BlockPos::new(ground.x + x, ground.y, ground.z + z);
                rig.set(pos, BlockState::new(block, 0));
            }
        }
    };
    let down = Pose {
        pitch: 75.0,
        ..street
    };
    let (w, h) = (WIDTH as usize, HEIGHT as usize);
    let middle = (w * 2 / 5..w * 3 / 5, h / 4..h * 3 / 4);
    pave(&mut rig, BlockId(80));
    let [plain, sunlit] = [false, true].map(|on| {
        rig.settings(|s| {
            s.set_enabled(RT, on);
            s.set_f32(RT, "wetness", 0.0);
            s.set_f32(RT, "sunlight", 100.0);
        });
        rig.settle(down);
        let name = if on {
            "day_noon_snow"
        } else {
            "day_noon_snow_off"
        };
        contrast(&rig.shot(name, down), middle.clone())
    });
    eprintln!("snow at noon: contrast {sunlit:.2}, {plain:.2} without the pack");
    assert!(sunlit > 0.5 * plain, "snow keeps its texture in the sun");
    pave(&mut rig, BlockId(1));

    rig.settings(|s| {
        time(s, 0.0);
        s.set_f32(RT, "wetness", 0.0);
        s.set_f32(RT, "sunlight", 100.0);
    });
    rig.tick();
    let (change, noise) = shows(&mut rig, "day_midnight_wet_streets", &|s| {
        s.set_f32(RT, "wetness", 100.0);
    });
    assert!(change > 2.0 * noise + 0.3, "wet at night");

    // The falling drops never lie still, so two pictures of the rain differ more.
    rig.settings(|s| {
        time(s, 12.0);
        s.set_f32(RT, "wetness", 0.0);
        s.set_bool(RT, "rain_wetness", false);
        s.set_enabled("weather_changer", true);
        s.set_choice("weather_changer", "weather", 2);
    });
    rig.tick();
    let (change, noise) = shows(&mut rig, "day_rain_soaks", &|s| {
        s.set_bool(RT, "rain_wetness", true);
    });
    assert!(change > 1.5 * noise + 1.0, "rain soaks the ground");
    let errors = rig.errors();
    assert!(errors.is_empty(), "GPU errors: {errors:#?}");
}

/// GPU time of the ray-traced passes at 2560x1440 at night on the real scene, from timestamp
/// queries.
#[test]
#[ignore = "GPU timing run; needs MC_GPU_TIMING=1 (see the module docs)"]
fn raytraced_gpu_timings() {
    if !mc_render::context::gpu_timing_requested() {
        eprintln!("SKIP: set MC_GPU_TIMING=1");
        return;
    }
    let Some(mut rig) = Rig::new(2560, 1440) else {
        return;
    };
    for _ in 0..SETTLE_TICKS {
        rig.tick();
    }
    let me = rig.viewer();
    let ground = BlockPos::from_vec3(me + DVec3::new(0.0, -1.0, 6.0));
    rig.build_scene(ground);
    let vista = Pose {
        feet: me + DVec3::new(0.0, 6.0, -10.0),
        yaw: 0.0,
        pitch: 10.0,
    };
    let frames = 240;
    let measure = |rig: &mut Rig, label: &str| {
        rig.settle(vista);
        let start = rig.phases.gpu_timings();
        for _ in 0..frames {
            rig.pose(vista);
            rig.render_only();
            // Wait for the frame: its timestamps resolve then (and frames never queue up).
            let _ = rig.gpu.device.poll(wgpu::PollType::wait_indefinitely());
        }
        let end = rig.phases.gpu_timings();
        let frame_ms = (end.frame_ns.total_ns - start.frame_ns.total_ns) as f64
            / (end.frame_ns.calls - start.frame_ns.calls).max(1) as f64
            / 1.0e6;
        eprintln!("[{label}] gpu.frame mean {frame_ms:.4} ms over {frames} frames");
        for (name, stats) in &end.scopes {
            let before = start
                .scopes
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, s)| *s)
                .unwrap_or_default();
            let calls = stats.calls - before.calls;
            if calls == 0 {
                continue;
            }
            let ms = (stats.total_ns - before.total_ns) as f64 / calls as f64 / 1.0e6;
            if name.contains("shaderpack") || ms > 0.05 {
                eprintln!("[{label}]   {name:<40} {ms:.4} ms ({calls} frames)");
            }
        }
    };
    rig.settings(|s| time(s, 0.0));
    if let Some(tilt) = std::env::var("MC_TW_RT_TILT")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
    {
        rig.settings(|s| s.set_f32(RT, "sun_path_tilt", tilt));
    }
    measure(&mut rig, "off");
    rig.settings(|s| s.set_enabled(RT, true));
    for (i, name) in PRESETS.iter().enumerate() {
        rig.settings(|s| s.set_choice(RT, "preset", i));
        measure(&mut rig, name);
    }
    let errors = rig.errors();
    assert!(errors.is_empty(), "GPU errors: {errors:#?}");
}
