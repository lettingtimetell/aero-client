//! Render harness and tests of the Expo Hall title screen scene.
//!
//! The ignored tests write PNGs for a human to look at, or measure:
//!
//! ```text
//! cargo test -p mc-render --test expo_render -- --ignored --nocapture render_pngs
//! MC_GPU_TIMING=1 cargo test -p mc-render --test expo_render -- --ignored --nocapture gpu_cost
//! ```
//!
//! The shader and the scene file are read **at run time** (`EXPO_WGSL`, `EXPO_SCENE`; the sources
//! by default), so an edit of either shows on the next run without a rebuild. Knobs: `EXPO_OUT`
//! (folder, default the system's temporary one), `EXPO_TAG` (file prefix), `EXPO_TIMES`
//! (`0,3.5,60`), `EXPO_SIZE` (`2560x1440`), `EXPO_STEP` and `EXPO_FRAMES` (so many frames from
//! every time on), `EXPO_SCRIM` (the title screen's own by default). The vanilla jar comes from
//! `MC_JARS_DIR`.

use std::path::{Path, PathBuf};

use mc_render::loading_scene::expo::{ExpoScene, JAR_TEXTURES};
use mc_render::loading_scene::{
    BackdropStyle, JarTextures, LoadingCurtain, SceneFrame, SceneInit, CURTAIN_ORDER,
};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, RenderError};

fn jar_textures() -> JarTextures {
    let jars = std::env::var_os("MC_JARS_DIR").map(PathBuf::from);
    let jar = jars.map(|j| j.join("versions").join("1.8.9").join("1.8.9.jar"));
    match jar.filter(|j| j.is_file()) {
        Some(jar) => JarTextures::load(&jar, JAR_TEXTURES),
        None => {
            eprintln!("note: no 1.8.9 jar, using the stand-in textures");
            JarTextures::empty()
        }
    }
}

fn env<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(default)
}

fn size() -> (u32, u32) {
    let spec = std::env::var("EXPO_SIZE").unwrap_or_default();
    spec.split_once('x')
        .and_then(|(w, h)| Some((w.trim().parse().ok()?, h.trim().parse().ok()?)))
        .unwrap_or((1920, 1080))
}

fn gpu(size: (u32, u32), samples: u32) -> Option<Gpu> {
    let options = GpuOptions {
        vsync: false,
        sample_count: samples,
        low_power: false,
    };
    match Gpu::headless(size.0, size.1, options) {
        Ok(g) => {
            g.device.on_uncaptured_error(std::sync::Arc::new(|e| {
                panic!("wgpu validation error: {e}")
            }));
            Some(g)
        }
        Err(RenderError::NoAdapter) => {
            eprintln!("skip: no GPU");
            None
        }
        Err(e) => panic!("headless context: {e}"),
    }
}

fn source(name: &str, file: &str) -> PathBuf {
    std::env::var_os(name).map_or_else(
        || {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/loading_scene")
                .join(file)
        },
        PathBuf::from,
    )
}

/// The scene from the files on disk, in the curtain that puts it under the title screen.
fn curtain(gpu: &Gpu) -> LoadingCurtain {
    let textures = jar_textures();
    let init = SceneInit {
        textures: &textures,
        seed: 7,
    };
    let wgsl = std::fs::read_to_string(source("EXPO_WGSL", "expo.wgsl")).expect("the shader");
    let data = std::fs::read(source("EXPO_SCENE", "expo/expo.bin")).expect("the scene file");
    let started = std::time::Instant::now();
    let scene = ExpoScene::with_parts(gpu, &init, &wgsl, &data);
    eprintln!("{scene:?} built in {:.1?}", started.elapsed());
    let mut curtain = LoadingCurtain::with_scene(gpu, Box::new(scene), 7);
    curtain.set_style(BackdropStyle {
        mirror: false,
        scrim: env("EXPO_SCRIM", 0.10),
    });
    curtain
}

/// A curtain in the frame's phases, ready to draw at any time.
struct Stage {
    gpu: Gpu,
    curtain: LoadingCurtain,
    phases: PhaseList,
}

impl Stage {
    fn new(gpu: Gpu) -> Stage {
        let curtain = curtain(&gpu);
        let mut phases = PhaseList::new();
        phases.insert(CURTAIN_ORDER, curtain.phase());
        Stage {
            gpu,
            curtain,
            phases,
        }
    }

    fn draw(&mut self, t: f32) {
        self.curtain.update(
            SceneFrame {
                time_s: t,
                dt_s: 1.0 / 60.0,
                loaded: true,
                progress: 1.0,
                seed: 7,
                ..SceneFrame::default()
            },
            1.0,
        );
        let target = self.gpu.acquire().expect("offscreen frame");
        self.phases
            .render(&self.gpu, target.view(), &Camera::default(), 0.0);
    }

    fn pixels(&mut self, t: f32) -> Vec<u8> {
        self.draw(t);
        self.gpu.read_pixels().expect("readback")
    }
}

/// The mean of the frame's middle values in a rectangle given in parts of the frame.
fn mean(px: &[u8], (w, h): (u32, u32), [x0, y0, x1, y1]: [f32; 4]) -> f32 {
    let (mut sum, mut count) = (0_u64, 0_u64);
    for y in (y0 * h as f32) as u32..(y1 * h as f32) as u32 {
        for x in (x0 * w as f32) as u32..(x1 * w as f32) as u32 {
            let i = ((y * w + x) * 4) as usize;
            sum += px[i..i + 3].iter().map(|&c| u64::from(c)).sum::<u64>();
            count += 3;
        }
    }
    sum as f32 / count.max(1) as f32
}

/// Bytes the device's allocator has handed out, on the backends that say.
fn allocated(gpu: &Gpu) -> Option<u64> {
    let _ = gpu.device.poll(wgpu::PollType::wait_indefinitely());
    let report = gpu.device.generate_allocator_report()?;
    Some(report.allocations.iter().map(|a| a.size).sum())
}

/// The picture is there, everywhere and without holes (one NaN would spread through the bloom as a
/// black patch), it is quiet and dark where the menu is and has its light on the right, it moves,
/// and it gives its screen-sized memory back and draws the same again afterwards.
#[test]
fn it_renders_moves_and_gives_its_memory_back() {
    let size = (640, 360);
    let Some(gpu) = gpu(size, 1) else { return };
    let mut stage = Stage::new(gpu);
    let first = stage.pixels(70.0);
    for row in 0..9 {
        for column in 0..16 {
            let (x, y) = (column as f32 / 16.0, row as f32 / 9.0);
            let tile = mean(&first, size, [x, y, x + 1.0 / 16.0, y + 1.0 / 9.0]);
            assert!(tile > 6.0, "tile {column}, {row} is black ({tile})");
        }
    }
    let menu = mean(&first, size, [0.05, 0.05, 0.28, 0.7]);
    let sail = mean(&first, size, [0.5, 0.2, 0.85, 0.5]);
    assert!(menu < 60.0 && sail > 80.0, "menu side {menu}, sail {sail}");

    let later = stage.pixels(73.0);
    let moved = first
        .iter()
        .zip(&later)
        .filter(|(a, b)| a.abs_diff(**b) > 24)
        .count();
    assert!(moved > first.len() / 200, "only {moved} bytes changed");

    let drawn = allocated(&stage.gpu);
    stage.curtain.release_gpu_memory();
    if let (Some(drawn), Some(released)) = (drawn, allocated(&stage.gpu)) {
        eprintln!("{drawn} bytes while it draws, {released} after giving back");
        // four samples of colour and depth alone, at 0.6 of the size
        assert!(drawn > released + 384 * 216 * 4 * 8);
    }
    let again = stage.pixels(73.0);
    assert!(mean(&again, size, [0.0, 0.0, 1.0, 1.0]) > 20.0);
}

/// Windows can be as small as a pixel and any shape.
#[test]
fn any_size_draws() {
    let Some(gpu) = gpu((64, 64), 1) else { return };
    let mut stage = Stage::new(gpu);
    for (w, h) in [
        (1, 1),
        (1, 700),
        (900, 1),
        (3, 2),
        (17, 9),
        (854, 480),
        (430, 180),
    ] {
        stage.gpu.resize(w, h);
        assert_eq!(stage.pixels(4.0).len(), (w * h * 4) as usize);
    }
}

#[test]
#[ignore = "writes review PNGs; run by hand"]
fn render_pngs() {
    let (w, h) = size();
    let Some(gpu) = gpu((w, h), 1) else { return };
    let mut stage = Stage::new(gpu);
    let out = std::env::var_os("EXPO_OUT").map_or_else(std::env::temp_dir, PathBuf::from);
    std::fs::create_dir_all(&out).expect("the output folder");
    let tag = std::env::var("EXPO_TAG").unwrap_or_else(|_| "expo".into());
    let times = std::env::var("EXPO_TIMES").unwrap_or_else(|_| "4".into());
    let (frames, step) = (env("EXPO_FRAMES", 1_u32), env("EXPO_STEP", 1.0_f32 / 60.0));
    for t in times
        .split(',')
        .map(|s| s.trim().parse::<f32>().expect("a time"))
    {
        for i in 0..frames {
            let t = t + i as f32 * step;
            let px = stage.pixels(t);
            let path = out.join(format!("{tag}-t{t:07.2}.png"));
            image::save_buffer(&path, &px, w, h, image::ColorType::Rgba8).expect("a PNG");
            eprintln!("wrote {}", path.display());
        }
    }
}

#[test]
#[ignore = "measures; run by hand with MC_GPU_TIMING=1"]
fn gpu_cost() {
    let Some(gpu) = gpu(size(), 1) else { return };
    if !gpu.supports_gpu_timing() {
        eprintln!("skip: set MC_GPU_TIMING=1 (and the adapter must support timestamps)");
        return;
    }
    let mut stage = Stage::new(gpu);
    for i in 0..600_u32 {
        stage.draw(4.0 + i as f32 / 60.0);
        if i % 60 == 59 {
            let _ = stage.gpu.device.poll(wgpu::PollType::wait_indefinitely());
        }
    }
    let _ = stage.gpu.device.poll(wgpu::PollType::wait_indefinitely());
    stage.draw(20.0);
    eprintln!("{}", stage.phases.gpu_timings().format_table());
    if let Some(bytes) = allocated(&stage.gpu) {
        eprintln!("{:.1} MB of graphics memory", bytes as f64 / 1e6);
    }
}
