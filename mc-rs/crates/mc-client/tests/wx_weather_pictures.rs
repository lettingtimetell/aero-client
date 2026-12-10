//! The Weather Changer and the Classic and Dreamy packs' rain and snow: pictures and GPU cost.
//!
//! Drives the real client over the SkyWars benchmark capture (`sw-mega-doubles-mid`) on a
//! headless GPU (the rig of `tw_classic_pictures.rs`, copied so the two files never conflict),
//! forces the weather with the Weather Changer and the time with the Time Changer, and writes
//! PNGs for vanilla (no pack), Classic and Dreamy: rain by day and night, a thunderstorm and its
//! lightning, snow by day and night. The packs' wet ground and snow cover build up over real
//! seconds (the bench capture runs on the wall clock), so the run waits for them.
//!
//! ```text
//! MC_WX_PNG_DIR=<dir> MC_JARS_DIR=<jars> cargo test -p mc-client --test wx_weather_pictures \
//!     -- --ignored --nocapture --test-threads=1 weather_pictures
//! MC_GPU_TIMING=1 ... weather_gpu_timings          (GPU time per phase at 1080p)
//! ```
//!
//! It also checks on the real frame that the packs' weather owns nothing while no pack runs, and
//! that switching a pack on and off again during rain leaves vanilla's frame as it was.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mc_client::app::campath::CameraScript;
use mc_client::app::config::LoginMode;
use mc_client::{Client, ClientConfig};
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
const CLASSIC: &str = "shaders_classic";
const DREAMY: &str = "shaders_dreamy";
const WEATHER: &str = "weather_changer";
/// `weather_changer`'s choices.
const RAIN: usize = 2;
const THUNDER: usize = 3;
const SNOW: usize = 4;

struct Rig {
    client: Client,
    gpu: Gpu,
    phases: PhaseList,
    camera: Camera,
    out: Option<PathBuf>,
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

impl Rig {
    fn new(width: u32, height: u32, out: Option<PathBuf>) -> Option<Rig> {
        if let Some(out) = &out {
            std::fs::create_dir_all(out).ok()?;
        }
        let capture = Path::new(env!("CARGO_MANIFEST_DIR")).join(CAPTURE);
        if !capture.is_file() {
            eprintln!("SKIP: no SkyWars capture at {}", capture.display());
            return None;
        }
        let dir = tempfile::tempdir().ok()?;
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
        eprintln!("adapter: {:?}", gpu.adapter_info());
        let mut phases = PhaseList::new();
        client.install(&gpu, &mut phases, width, height);
        // The capture's fight hits the viewer: keep its hurt tilt out of the pictures.
        client.mod_settings_mut().set_enabled("no_hurt_cam", true);
        // The HUD vignette eases by time (vanilla 1.8.9's 1% a frame at 60 FPS), from full
        // strength: in frames drawn as fast as the GPU goes it would still be easing at the
        // edges, by an amount that depends on the machine. Nothing here looks at it.
        client.mod_settings_mut().set_enabled("vignette", false);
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

    /// One frame without a tick and without a poll, so the scene holds still.
    fn render(&mut self) -> Vec<u8> {
        self.client.frame(&self.gpu, &mut self.camera, 1.0);
        let frame = self.gpu.acquire().expect("acquire");
        self.phases
            .render(&self.gpu, frame.view(), &self.camera, 1.0);
        let pixels = frame.read_pixels(&self.gpu).expect("read back");
        frame.present(&self.gpu.queue);
        pixels
    }

    /// One frame, no read-back.
    fn render_only(&mut self) {
        self.client.frame(&self.gpu, &mut self.camera, 1.0);
        let frame = self.gpu.acquire().expect("acquire");
        self.phases
            .render(&self.gpu, frame.view(), &self.camera, 1.0);
        frame.present(&self.gpu.queue);
    }

    /// One poll, one tick and one frame.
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

    /// Let a mesher-mode change land (a pack's mesh re-meshes the world over a few hundred
    /// frames). Renders only.
    fn settle_meshes(&mut self) {
        for _ in 0..300 {
            self.render_only();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Render for `seconds` of wall clock at `pose`, so the wet ground and the snow cover (eased
    /// on the render clock) build up.
    fn wait(&mut self, seconds: f64, pose: Pose) {
        let start = Instant::now();
        while start.elapsed().as_secs_f64() < seconds {
            self.pose(pose);
            self.render_only();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Render a few frames (settings reach the phases one frame late) and save the last one.
    fn shot(&mut self, name: &str, pose: Pose) -> Vec<u8> {
        let mut pixels = Vec::new();
        for _ in 0..6 {
            self.pose(pose);
            pixels = self.render();
        }
        if let Some(out) = &self.out {
            let path = out.join(format!("{name}.png"));
            image::save_buffer(
                &path,
                &pixels,
                self.width,
                self.height,
                image::ColorType::Rgba8,
            )
            .expect("write png");
            eprintln!("wrote {}", path.display());
        }
        pixels
    }

    fn viewer(&self) -> DVec3 {
        self.client
            .session()
            .and_then(|s| s.predictor())
            .map(|p| p.state.pos)
            .expect("the viewer exists")
    }

    /// Show `hours` (Time Changer) and tick twice: the client hands the renderer the time of day
    /// once a tick.
    fn hours(&mut self, hours: f32) {
        self.settings(|s| time(s, hours));
        self.tick();
        self.tick();
    }
}

fn time(s: &mut mc_mods::ModSettings, hours: f32) {
    s.set_enabled("time_changer", true);
    s.set_f32("time_changer", "time", hours);
}

fn weather(s: &mut mc_mods::ModSettings, choice: usize) {
    s.set_enabled(WEATHER, true);
    s.set_choice(WEATHER, "weather", choice);
}

fn pack(s: &mut mc_mods::ModSettings, id: Option<&str>) {
    s.set_enabled(CLASSIC, id == Some(CLASSIC));
    s.set_enabled(DREAMY, id == Some(DREAMY));
}

/// The share of pixels that differ between two frames.
fn differing(a: &[u8], b: &[u8]) -> f64 {
    let differ = a
        .chunks_exact(4)
        .zip(b.chunks_exact(4))
        .filter(|(p, q)| p[..3] != q[..3])
        .count();
    differ as f64 / (a.len() / 4) as f64
}

/// The poses: across the map toward mid, and down at the plaza's floor in front of the viewer.
fn poses(me: DVec3) -> (Pose, Pose) {
    let vista = Pose {
        feet: me + DVec3::new(0.0, 6.0, -10.0),
        yaw: 0.0,
        pitch: 10.0,
    };
    let ground = Pose {
        feet: me + DVec3::new(0.0, 0.0, -3.0),
        yaw: 0.0,
        pitch: 32.0,
    };
    (vista, ground)
}

#[test]
#[ignore = "writes PNGs of the real SkyWars scene; run by hand (see the module docs)"]
fn weather_pictures() {
    let Some(out) = std::env::var_os("MC_WX_PNG_DIR").map(PathBuf::from) else {
        eprintln!("SKIP: set MC_WX_PNG_DIR");
        return;
    };
    let Some(mut rig) = Rig::new(WIDTH, HEIGHT, Some(out)) else {
        return;
    };
    for _ in 0..SETTLE_TICKS {
        rig.tick();
    }
    let me = rig.viewer();
    eprintln!("viewer feet {me:?}");
    let (vista, ground) = poses(me);

    // Vanilla: the curtain, the Weather Changer's weather, no pack.
    rig.settings(|s| {
        pack(s, None);
        s.set_enabled(WEATHER, false);
    });
    rig.hours(12.0);
    rig.settle_meshes();
    let clear = rig.shot("vanilla_clear_day", vista);
    rig.settings(|s| weather(s, RAIN));
    let rain = rig.shot("vanilla_rain_day", vista);
    assert!(
        differing(&clear, &rain) > 0.05,
        "the Weather Changer's rain shows"
    );
    assert!(
        !rig.client.pack_weather_allocated(),
        "no pack: nothing held"
    );
    rig.hours(0.0);
    rig.shot("vanilla_rain_night", vista);
    rig.settings(|s| weather(s, THUNDER));
    rig.hours(15.0);
    rig.shot("vanilla_thunder", vista);
    rig.settings(|s| weather(s, SNOW));
    rig.hours(12.0);
    rig.shot("vanilla_snow_day", vista);
    rig.hours(0.0);
    rig.shot("vanilla_snow_night", vista);

    // Vanilla rain, a pack on and off again: vanilla's frame comes back as it was.
    rig.settings(|s| weather(s, RAIN));
    rig.hours(12.0);
    let before = rig.shot("vanilla_rain_day_before", vista);
    let again_same = differing(&before, &rig.shot("vanilla_rain_day_before_2", vista));
    rig.settings(|s| pack(s, Some(CLASSIC)));
    rig.settle_meshes();
    rig.shot("classic_rain_day_between", vista);
    assert!(
        rig.client.pack_weather_allocated(),
        "the pack's weather is made with the pack"
    );
    rig.settings(|s| pack(s, None));
    rig.settle_meshes();
    let after = rig.shot("vanilla_rain_day_after", vista);
    let d = differing(&before, &after);
    eprintln!("vanilla rain: off again vs off {d:.5} (vanilla vs vanilla {again_same:.5})");
    assert!(
        d <= again_same.max(0.002) * 1.5 + 0.002,
        "switching a pack off restores vanilla's rain ({d})"
    );
    assert!(!rig.client.pack_weather_allocated(), "pack off: released");

    for (id, name) in [(CLASSIC, "classic"), (DREAMY, "dreamy")] {
        rig.settings(|s| {
            pack(s, Some(id));
            s.set_enabled(WEATHER, false);
        });
        rig.hours(12.0);
        rig.settle_meshes();
        rig.shot(&format!("{name}_clear_day"), vista);
        rig.shot(&format!("{name}_clear_day_ground"), ground);

        // Rain: the ground wets within seconds.
        rig.settings(|s| weather(s, RAIN));
        rig.shot(&format!("{name}_rain_day_first_second"), vista);
        rig.wait(25.0, vista);
        rig.shot(&format!("{name}_rain_day"), vista);
        rig.shot(&format!("{name}_rain_day_ground"), ground);
        rig.hours(0.0);
        rig.shot(&format!("{name}_rain_night"), vista);
        rig.shot(&format!("{name}_rain_night_ground"), ground);
        rig.hours(18.3);
        rig.shot(&format!("{name}_rain_dusk"), vista);

        // Thunder: darker, then a strike of the mod's own lightning.
        rig.settings(|s| weather(s, THUNDER));
        rig.hours(15.0);
        rig.shot(&format!("{name}_thunder"), vista);
        let mut struck = false;
        for _ in 0..1200 {
            rig.client.poll();
            rig.client.tick(&MoveInput::default());
            if rig.client.last_lightning_bolt() == 2 {
                struck = true;
                break;
            }
            rig.render_only();
        }
        if struck {
            // The tick's flash is at its brightest on the frames right after it.
            let mut pixels = Vec::new();
            for _ in 0..2 {
                rig.pose(vista);
                pixels = rig.render();
            }
            if let Some(out) = &rig.out {
                let path = out.join(format!("{name}_thunder_flash.png"));
                image::save_buffer(&path, &pixels, WIDTH, HEIGHT, image::ColorType::Rgba8)
                    .expect("write png");
                eprintln!("wrote {}", path.display());
            }
        } else {
            eprintln!("{name}: no strike in 1200 ticks");
        }

        // Snow: flakes at once, the cover over a minute.
        rig.settings(|s| weather(s, SNOW));
        // A bolt lives for a few ticks and may strike again: let the storm's last one finish
        // (its flash would light the snow pictures).
        for _ in 0..60 {
            rig.tick();
        }
        rig.hours(12.0);
        rig.wait(4.0, vista);
        rig.shot(&format!("{name}_snow_day_first_seconds"), vista);
        rig.wait(70.0, vista);
        rig.shot(&format!("{name}_snow_day"), vista);
        rig.shot(&format!("{name}_snow_day_ground"), ground);
        rig.hours(0.0);
        rig.shot(&format!("{name}_snow_night"), vista);
        rig.shot(&format!("{name}_snow_night_ground"), ground);
    }
}

/// GPU time of the packs' weather at 1080p on the real SkyWars scene, from timestamp queries:
/// the frame's mean GPU time clear, in rain and in snow (same pose, no ticks), and the weather's
/// own phases. Timings are provisional.
#[test]
#[ignore = "GPU timing run; needs MC_GPU_TIMING=1 (see the module docs)"]
fn weather_gpu_timings() {
    if !mc_render::context::gpu_timing_requested() {
        eprintln!("SKIP: set MC_GPU_TIMING=1");
        return;
    }
    let Some(mut rig) = Rig::new(1920, 1080, None) else {
        return;
    };
    for _ in 0..SETTLE_TICKS {
        rig.tick();
    }
    let (vista, _) = poses(rig.viewer());
    let frames = 600;
    let measure = |rig: &mut Rig, label: &str| {
        // Two seconds of continuous frames first: after the waits the GPU has clocked down.
        let warm = Instant::now();
        while warm.elapsed() < Duration::from_secs(2) {
            rig.pose(vista);
            rig.render_only();
        }
        let start = rig.phases.gpu_timings();
        let cpu = Instant::now();
        // The client's own CPU work per frame (`Client::frame`: the weather glue and the column
        // map included), apart from recording and submitting the phases.
        let mut build = Duration::ZERO;
        for _ in 0..frames {
            rig.pose(vista);
            let t = Instant::now();
            rig.client.frame(&rig.gpu, &mut rig.camera, 1.0);
            build += t.elapsed();
            let frame = rig.gpu.acquire().expect("acquire");
            rig.phases.render(&rig.gpu, frame.view(), &rig.camera, 1.0);
            frame.present(&rig.gpu.queue);
        }
        let cpu_ms = cpu.elapsed().as_secs_f64() * 1000.0 / f64::from(frames);
        let build_ms = build.as_secs_f64() * 1000.0 / f64::from(frames);
        let end = rig.phases.gpu_timings();
        // The timer resolves only some frames when they come fast: average over those.
        let sampled = (end.frame_ns.calls - start.frame_ns.calls).max(1) as f64;
        let frame_ms = (end.frame_ns.total_ns - start.frame_ns.total_ns) as f64 / sampled / 1.0e6;
        eprintln!(
            "[{label}] gpu.frame mean {frame_ms:.4} ms ({sampled} frames timed), wall \
             {cpu_ms:.3} ms/frame, Client::frame {build_ms:.4} ms"
        );
        let mut ours = 0.0;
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
            let total_ms = (stats.total_ns - before.total_ns) as f64 / 1.0e6;
            if name.starts_with("shaderpack/weather") {
                ours += total_ms / sampled;
            }
            eprintln!(
                "[{label}]   {name:<40} {:.4} ms a frame ({calls} timed)",
                total_ms / sampled
            );
        }
        eprintln!("[{label}] the packs' weather passes: {ours:.4} ms a frame");
        frame_ms
    };
    rig.settings(|s| {
        pack(s, None);
        weather(s, RAIN);
    });
    rig.hours(15.0);
    rig.settle_meshes();
    let vanilla_rain = measure(&mut rig, "vanilla rain");
    for (id, name) in [(CLASSIC, "classic"), (DREAMY, "dreamy")] {
        // Each pack starts from nothing: no pack (its weather released), clear.
        rig.settings(|s| {
            pack(s, None);
            s.set_enabled(WEATHER, false);
        });
        rig.settle_meshes();
        assert!(!rig.client.pack_weather_allocated());
        rig.settings(|s| pack(s, Some(id)));
        rig.settle_meshes();
        let clear = measure(&mut rig, &format!("{name} clear"));
        rig.settings(|s| weather(s, RAIN));
        rig.wait(25.0, vista);
        let rain = measure(&mut rig, &format!("{name} rain"));
        rig.settings(|s| weather(s, THUNDER));
        let storm = measure(&mut rig, &format!("{name} thunder"));
        rig.settings(|s| weather(s, SNOW));
        rig.wait(70.0, vista);
        let snow = measure(&mut rig, &format!("{name} snow"));
        // The frame means also move with the packs' own sun work (shadows, rays), which rain
        // and snow dim; the weather's own cost is its two phases (printed per state above).
        eprintln!(
            "{name}: frame {clear:.4} ms clear, {rain:.4} rain, {storm:.4} thunder, \
             {snow:.4} snow (provisional)"
        );
    }
    eprintln!("vanilla rain frame {vanilla_rain:.4} ms (reference)");
}
