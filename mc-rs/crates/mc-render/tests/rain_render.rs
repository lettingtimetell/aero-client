//! The render harness of the rain garden title scene, and its tests.
//!
//! The ignored tests render real frames through the curtain, as the title screen does:
//!
//! ```text
//! cargo test -p mc-render --test rain_render -- --ignored --nocapture render_pngs
//! MC_GPU_TIMING=1 cargo test -p mc-render --test rain_render -- --ignored --nocapture gpu_cost
//! ```
//!
//! The shader and the world are read **at run time** from `src/loading_scene/rain.wgsl` and
//! `src/loading_scene/rain/`, or from `RAIN_WGSL` and `RAIN_DATA` (a folder), so an edit shows without
//! a build. Knobs: `RAIN_OUT` (folder), `RAIN_TAG` (file prefix), `RAIN_TIMES` (`8,20.5`),
//! `RAIN_SIZE` (`1920x1080`), `RAIN_SCRIM` (the menu's shade on the left), `RAIN_MENU=1` (a rough
//! stand-in for the menu on top), `RAIN_CROP` (`x,y,w,h,zoom`: also write an enlarged part),
//! `RAIN_SEQUENCE` (`start,step,count`: a numbered sequence instead of `RAIN_TIMES`), `RAIN_FRAMES` (how
//! many frames `gpu_cost` draws), `RAIN_PIXELS` (`1166400`: draw with this many pixels at most, as another
//! graphics card would). The vanilla jar comes from `MC_JARS_DIR` or the repository's own copy.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use mc_render::loading_scene::rain::{RainAssets, RainScene, World};
use mc_render::loading_scene::{
    BackdropStyle, JarTextures, LoadingCurtain, SceneFrame, SceneInit, CURTAIN_ORDER,
};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, RenderError};

fn jar() -> Option<PathBuf> {
    let jars = std::env::var_os("MC_JARS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .ancestors()
                .nth(3)
                .expect("repository root")
                .join("MCP-919-main")
                .join("jars")
        });
    let jar = jars.join("versions").join("1.8.9").join("1.8.9.jar");
    jar.is_file().then_some(jar)
}

fn numbers(name: &str) -> Option<Vec<f32>> {
    let text = std::env::var(name).ok()?;
    let list: Vec<f32> = text
        .split([',', 'x'])
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    (!list.is_empty()).then_some(list)
}

fn size() -> (u32, u32) {
    match numbers("RAIN_SIZE").as_deref() {
        Some([w, h]) => (*w as u32, *h as u32),
        _ => (1920, 1080),
    }
}

fn gpu(size: (u32, u32)) -> Option<Gpu> {
    let options = GpuOptions {
        vsync: false,
        sample_count: 1,
        low_power: false,
    };
    match Gpu::headless(size.0, size.1, options) {
        Ok(gpu) => {
            gpu.device.on_uncaptured_error(std::sync::Arc::new(|e| {
                panic!("wgpu validation error: {e}")
            }));
            Some(gpu)
        }
        Err(RenderError::NoAdapter) => {
            eprintln!("skip: no GPU");
            None
        }
        Err(e) => panic!("headless context: {e}"),
    }
}

/// The scene's files as they are on disk now.
fn assets() -> RainAssets {
    let scene = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("loading_scene");
    let file = |name: &str, default: PathBuf| std::env::var_os(name).map_or(default, PathBuf::from);
    let wgsl = file("RAIN_WGSL", scene.join("rain.wgsl"));
    let data = file("RAIN_DATA", scene.join("rain"));
    let read = |path: PathBuf| std::fs::read(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    RainAssets {
        wgsl: Cow::Owned(String::from_utf8(read(wgsl)).expect("text")),
        world: Cow::Owned(read(data.join("world.png"))),
        light: Cow::Owned(read(data.join("light.png"))),
        most: numbers("RAIN_PIXELS").map(|v| f64::from(v[0])),
    }
}

/// The textures the world names, from the jar (none without one).
fn textures(assets: &RainAssets) -> JarTextures {
    let world = World::read(&assets.world).expect("a readable world file");
    let paths: Vec<String> = world
        .textures
        .iter()
        .map(|name| format!("textures/{name}.png"))
        .collect();
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    jar().map_or_else(JarTextures::empty, |jar| JarTextures::load(&jar, &paths))
}

/// A frame source: the scene behind the curtain, in a phase list of its own.
struct Stage {
    gpu: Gpu,
    curtain: LoadingCurtain,
    phases: PhaseList,
}

impl Stage {
    fn new(gpu: Gpu, assets: &RainAssets, textures: &JarTextures) -> Stage {
        let init = SceneInit { textures, seed: 1 };
        let started = std::time::Instant::now();
        let scene = RainScene::with_assets(&gpu, &init, assets);
        eprintln!(
            "{scene:?} built in {:.0} ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
        let mut curtain = LoadingCurtain::with_scene(&gpu, Box::new(scene), 1);
        curtain.set_style(BackdropStyle {
            mirror: false,
            scrim: numbers("RAIN_SCRIM").map_or(0.0, |v| v[0]),
        });
        let mut phases = PhaseList::new();
        phases.insert(CURTAIN_ORDER, curtain.phase());
        Stage {
            gpu,
            curtain,
            phases,
        }
    }

    fn draw(&mut self, time_s: f32) {
        self.curtain.update(
            SceneFrame {
                time_s,
                dt_s: 1.0 / 60.0,
                seed: 1,
                ..SceneFrame::default()
            },
            1.0,
        );
        let target = self.gpu.acquire().expect("offscreen frame");
        self.phases
            .render(&self.gpu, target.view(), &Camera::default(), 0.0);
    }

    fn frame(&mut self, time_s: f32) -> Vec<u8> {
        self.draw(time_s);
        self.gpu.read_pixels().expect("readback")
    }
}

/// A rough stand-in for the title screen's logo, buttons and corner texts.
fn draw_menu(picture: &mut image::RgbaImage) {
    let (w, h) = (picture.width() as f32, picture.height() as f32);
    let s = h / 1080.0;
    let mut plate = |x: f32, y: f32, pw: f32, ph: f32, colour: [f32; 3], a: f32| {
        for py in y.max(0.0) as u32..((y + ph).min(h)) as u32 {
            for px in x.max(0.0) as u32..((x + pw).min(w)) as u32 {
                let p = picture.get_pixel_mut(px, py);
                for k in 0..3 {
                    p[k] = (f32::from(p[k]) * (1.0 - a) + colour[k] * a) as u8;
                }
            }
        }
    };
    let white = [255.0; 3];
    let mut at = |x: f32, y: f32, pw: f32, ph: f32, a: f32| {
        plate(x * s, y * s, pw * s, ph * s, white, a);
    };
    // The logo's letters, as strokes of about its weight.
    for k in 0..11 {
        if k != 4 {
            at(140.0 + k as f32 * 50.0, 100.0, 11.0, 78.0, 0.95);
            at(140.0 + k as f32 * 50.0, 168.0, 30.0, 10.0, 0.95);
        }
    }
    for (k, y) in [246.0, 307.0, 375.0, 443.0, 511.0, 579.0, 665.0]
        .into_iter()
        .enumerate()
    {
        at(128.0, y, 340.0, 54.0, 0.08);
        at(128.0, y, 340.0, 1.5, 0.45);
        at(128.0, y + 53.0, 340.0, 1.5, 0.25);
        at(188.0, y + 22.0, 60.0 + 13.0 * (k % 4) as f32, 10.0, 0.95);
        at(150.0, y + 18.0, 20.0, 18.0, 0.6);
    }
    let right = w / s;
    at(right - 328.0, 108.0, 200.0, 54.0, 0.1);
    at(right - 272.0, 122.0, 104.0, 10.0, 0.95);
    at(right - 240.0, 986.0, 112.0, 40.0, 0.1);
    at(128.0, 1044.0, 94.0, 9.0, 0.8);
    at(right - 386.0, 1044.0, 258.0, 9.0, 0.8);
}

#[test]
#[ignore = "renders full-size PNGs for review; run by hand"]
fn render_pngs() {
    let (w, h) = size();
    let Some(gpu) = gpu((w, h)) else { return };
    let assets = assets();
    let textures = textures(&assets);
    let mut stage = Stage::new(gpu, &assets, &textures);
    let out = std::env::var_os("RAIN_OUT").map_or_else(std::env::temp_dir, PathBuf::from);
    std::fs::create_dir_all(&out).expect("the output folder");
    let tag = std::env::var("RAIN_TAG").unwrap_or_else(|_| "rain".to_owned());
    let menu = std::env::var_os("RAIN_MENU").is_some();
    let times = match numbers("RAIN_SEQUENCE").as_deref() {
        Some([start, step, count]) => (0..*count as u32)
            .map(|i| start + step * i as f32)
            .collect(),
        _ => numbers("RAIN_TIMES").unwrap_or_else(|| vec![8.0]),
    };
    for t in times {
        let mut picture =
            image::RgbaImage::from_raw(w, h, stage.frame(t)).expect("a frame's pixels");
        if menu {
            draw_menu(&mut picture);
        }
        let path = out.join(format!("{tag}-t{t:07.3}.png"));
        picture.save(&path).expect("png");
        eprintln!("wrote {}", path.display());
        if let Some([x, y, cw, ch, zoom]) = numbers("RAIN_CROP").as_deref() {
            let part =
                image::imageops::crop_imm(&picture, *x as u32, *y as u32, *cw as u32, *ch as u32)
                    .to_image();
            let zoom = *zoom as u32;
            let filter = image::imageops::FilterType::Nearest;
            let (pw, ph) = (part.width() * zoom, part.height() * zoom);
            image::imageops::resize(&part, pw, ph, filter)
                .save(out.join(format!("{tag}-t{t:07.3}-crop.png")))
                .expect("png");
        }
    }
}

/// The shipped scene in a small window, with stand-ins for the vanilla textures: no jar is needed.
fn small_stage(size: (u32, u32)) -> Option<Stage> {
    let gpu = gpu(size)?;
    let assets = RainAssets::default();
    Some(Stage::new(gpu, &assets, &JarTextures::empty()))
}

/// The bytes of GPU memory in use, where the backend counts them.
fn allocated(gpu: &Gpu) -> Option<u64> {
    let _ = gpu.device.poll(wgpu::PollType::wait_indefinitely());
    Some(
        gpu.device
            .generate_allocator_report()?
            .total_allocated_bytes,
    )
}

fn mean(pixels: &[u8]) -> f64 {
    let rgb = pixels.chunks_exact(4).flat_map(|p| &p[..3]);
    rgb.map(|&c| f64::from(c)).sum::<f64>() / (pixels.len() / 4 * 3) as f64
}

#[test]
fn the_garden_is_lit_keeps_moving_and_never_jumps() {
    let Some(mut stage) = small_stage((320, 180)) else {
        return;
    };
    let difference = |a: &[u8], b: &[u8]| {
        let sum: f64 = a
            .iter()
            .zip(b)
            .map(|(a, b)| f64::from(a.abs_diff(*b)))
            .sum();
        sum / a.len() as f64
    };
    // The start, the first minute, hours later: the clock never wraps.
    for start in [0.0_f32, 41.0, 3600.0, 36_000.0] {
        let first = stage.frame(start);
        let next = stage.frame(start + 1.0 / 60.0);
        let level = mean(&first);
        assert!((25.0..150.0).contains(&level), "at {start} s: mean {level}");
        assert!(first != next, "at {start} s the rain stands still");
        let step = difference(&first, &next);
        assert!(step < 12.0, "at {start} s the picture jumps: {step}");
        // The right side carries the lamps, the left stays calm behind the menu.
        let bright = |from: usize, to: usize| {
            let rows = first.chunks_exact(320 * 4);
            rows.flat_map(|row| row[from * 4..to * 4].chunks_exact(4))
                .filter(|p| p[0] > 200 && p[1] > 150)
                .count()
        };
        assert!(bright(110, 320) > bright(0, 110), "at {start} s");
    }
}

#[test]
fn any_window_size_draws() {
    let Some(mut stage) = small_stage((64, 64)) else {
        return;
    };
    for (w, h) in [(1, 1), (2, 300), (300, 2), (17, 9), (854, 480), (320, 90)] {
        stage.gpu.resize(w, h);
        stage.phases.resize(&stage.gpu, w, h);
        let picture = stage.frame(5.0);
        assert_eq!(picture.len(), (w * h * 4) as usize);
        assert!(mean(&picture) > 5.0, "{w}x{h} is black");
    }
}

#[test]
fn releasing_the_memory_frees_the_targets_and_the_next_frame_draws_again() {
    let Some(mut stage) = small_stage((1280, 720)) else {
        return;
    };
    let before = stage.frame(6.0);
    let full = allocated(&stage.gpu);
    stage.curtain.release_gpu_memory();
    let released = allocated(&stage.gpu);
    if let (Some(full), Some(released)) = (full, released) {
        // At 960x540 the multisampled targets alone are 24 MB.
        assert!(released + 24_000_000 < full, "{released} of {full} bytes");
    }
    assert_eq!(stage.frame(6.0), before, "the same picture afterwards");
}

/// GPU time per frame through the curtain, with `MC_GPU_TIMING=1`.
#[test]
#[ignore = "measures; run by hand with MC_GPU_TIMING=1"]
fn gpu_cost() {
    let Some(gpu) = gpu(size()) else { return };
    if !gpu.supports_gpu_timing() {
        eprintln!("skip: set MC_GPU_TIMING=1 (and the adapter must support timestamps)");
        return;
    }
    let assets = assets();
    let textures = textures(&assets);
    let mut stage = Stage::new(gpu, &assets, &textures);
    let frames = numbers("RAIN_FRAMES").map_or(600, |v| v[0] as u32);
    for i in 0..frames {
        stage.draw(3.0 + i as f32 / 144.0);
        if i % 30 == 29 {
            let _ = stage.gpu.device.poll(wgpu::PollType::wait_indefinitely());
        }
    }
    let _ = stage.gpu.device.poll(wgpu::PollType::wait_indefinitely());
    stage.draw(8.0);
    eprintln!("{}", stage.phases.gpu_timings().format_table());
    if let Some(all) = allocated(&stage.gpu) {
        stage.curtain.release_gpu_memory();
        let kept = allocated(&stage.gpu).unwrap_or(all);
        let mb = |bytes: u64| bytes as f64 / 1e6;
        eprintln!("GPU memory: {:.1} MB, {:.1} MB released", mb(all), mb(kept));
    }
}
