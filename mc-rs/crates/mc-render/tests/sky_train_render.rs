//! The Sky Train title scene on the GPU.
//!
//! The tests that run by default check that it draws a sound picture at any size, that it moves
//! and that it gives its memory back; they skip without a GPU. The others are for looking at it:
//!
//! ```text
//! cargo test -p mc-render --test sky_train_render -- --ignored --nocapture render_pngs
//! MC_GPU_TIMING=1 cargo test -p mc-render --test sky_train_render -- --ignored --nocapture gpu_cost
//! ```
//!
//! Knobs: `SKY_TRAIN_DIR` (a folder with edited `sky_train.wgsl`, `scene.txt`, `models.png`,
//! `clouds.png`, `clouds.txt`, `cabin.png`; missing ones are the built-in ones), `SKY_TRAIN_OUT`
//! (where the pictures go), `SKY_TRAIN_TIMES` (`2,40.5`: seconds), `SKY_TRAIN_SIZE` (`1920x1080`),
//! `SKY_TRAIN_SEED`, `SKY_TRAIN_TAG` (the pictures' names), `SKY_TRAIN_OPENING` (begin with a good
//! view, as in the game).

use std::path::{Path, PathBuf};

use mc_render::loading_scene::sky_train::{Files, SkyTrainScene, JAR_TEXTURES};
use mc_render::loading_scene::{
    JarTextures, LoadingCurtain, Scene, SceneFrame, SceneInit, CURTAIN_ORDER, SCENE_FORMAT,
};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, RenderError};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("repository root")
        .to_path_buf()
}

fn textures() -> JarTextures {
    let jars = std::env::var_os("MC_JARS_DIR")
        .map_or_else(|| root().join("MCP-919-main").join("jars"), PathBuf::from);
    let jar = jars.join("versions").join("1.8.9").join("1.8.9.jar");
    if jar.is_file() {
        JarTextures::load(&jar, JAR_TEXTURES)
    } else {
        eprintln!("note: no 1.8.9 jar, using the stand-in textures");
        JarTextures::empty()
    }
}

fn gpu() -> Option<Gpu> {
    let options = GpuOptions {
        vsync: false,
        sample_count: 1,
        low_power: false,
    };
    match Gpu::headless(64, 64, options) {
        Ok(gpu) => {
            gpu.device
                .on_uncaptured_error(std::sync::Arc::new(|e| panic!("wgpu error: {e}")));
            Some(gpu)
        }
        Err(RenderError::NoAdapter) => {
            eprintln!("skip: no GPU");
            None
        }
        Err(e) => panic!("headless context: {e}"),
    }
}

fn setting(name: &str) -> Option<String> {
    std::env::var(format!("SKY_TRAIN_{name}")).ok()
}

fn seed() -> u32 {
    setting("SEED").and_then(|s| s.parse().ok()).unwrap_or(7)
}

fn scene(gpu: &Gpu, textures: &JarTextures) -> SkyTrainScene {
    let files = match setting("DIR") {
        Some(dir) => Files::from_dir(Path::new(&dir)),
        None => Files::built_in(),
    };
    let init = SceneInit {
        textures,
        seed: seed(),
    };
    let started = std::time::Instant::now();
    let scene = SkyTrainScene::with_files(gpu, files, &init, setting("OPENING").is_some());
    eprintln!("made in {:?}", started.elapsed());
    scene
}

/// One frame at `time` seconds, RGBA8.
fn frame(gpu: &Gpu, scene: &mut dyn Scene, time: f32, size: (u32, u32)) -> Vec<u8> {
    frame_after(gpu, scene, (time, 0.0), size)
}

/// One frame at `time` seconds, `step` seconds after the last one, RGBA8.
fn frame_after(
    gpu: &Gpu,
    scene: &mut dyn Scene,
    (time, step): (f32, f32),
    (width, height): (u32, u32),
) -> Vec<u8> {
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("sky train test"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: SCENE_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let mut enc = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    scene.render(
        gpu,
        &mut enc,
        &view,
        &SceneFrame {
            time_s: time,
            dt_s: step,
            width,
            height,
            seed: seed(),
            ..SceneFrame::default()
        },
    );
    let row = (width * 4).next_multiple_of(256);
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("sky train readback"),
        size: u64::from(row * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    enc.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    gpu.queue.submit([enc.finish()]);
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.expect("map"));
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let mapped = slice.get_mapped_range().expect("mapped");
    let mut out = Vec::with_capacity((width * height * 4) as usize);
    for line in mapped.chunks(row as usize) {
        out.extend_from_slice(&line[..(width * 4) as usize]);
    }
    out
}

/// Mean brightness (0..255) and how much the pixels differ from it.
fn spread(pixels: &[u8]) -> (f64, f64) {
    let n = (pixels.len() / 4) as f64;
    let light = |p: &[u8]| (f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])) / 3.0;
    let mean = pixels.chunks(4).map(light).sum::<f64>() / n;
    let spread = pixels
        .chunks(4)
        .map(|p| (light(p) - mean).powi(2))
        .sum::<f64>()
        / n;
    (mean, spread.sqrt())
}

#[test]
fn it_draws_a_bright_picture_that_moves() {
    let Some(gpu) = gpu() else { return };
    let mut scene = scene(&gpu, &textures());
    let size = (480, 270);
    let mut last: Option<Vec<u8>> = None;
    // Far into a long session too.
    for time in [1.0, 9.0, 60.0, 14_000.0] {
        let pixels = frame(&gpu, &mut scene, time, size);
        let (mean, contrast) = spread(&pixels);
        assert!((60.0..215.0).contains(&mean), "{time}: mean {mean}");
        assert!(contrast > 25.0, "{time}: contrast {contrast}");
        // A number that is not one would come out black in the finish.
        let black = pixels
            .chunks(4)
            .filter(|p| p[0] == 0 && p[1] == 0 && p[2] == 0);
        assert!(black.count() < 40, "{time}: black pixels");
        if let Some(last) = &last {
            let changed = pixels
                .chunks(4)
                .zip(last.chunks(4))
                .filter(|(a, b)| a[0].abs_diff(b[0]).max(a[1].abs_diff(b[1])) > 24)
                .count();
            assert!(changed > 6_000, "{time}: only {changed} pixels changed");
        }
        last = Some(pixels);
    }
}

#[test]
fn it_draws_at_any_size_and_gives_its_memory_back() {
    let Some(gpu) = gpu() else { return };
    let mut scene = scene(&gpu, &JarTextures::empty());
    for size in [
        (1, 1),
        (3, 700),
        (900, 2),
        (854, 480),
        (640, 480),
        (1290, 540),
    ] {
        let pixels = frame(&gpu, &mut scene, 3.0, size);
        assert_eq!(pixels.len(), (size.0 * size.1 * 4) as usize);
        assert!(pixels.chunks(4).all(|p| p[3] == 255));
        assert!(scene.holds_targets());
    }
    scene.release_gpu_memory();
    assert!(!scene.holds_targets());
    let pixels = frame(&gpu, &mut scene, 4.0, (320, 180));
    assert!(spread(&pixels).1 > 20.0);
}

#[test]
#[ignore = "writes pictures to look at"]
fn render_pngs() {
    let Some(gpu) = gpu() else { return };
    let size = setting("SIZE")
        .and_then(|s| {
            let (w, h) = s.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((1920, 1080));
    let out = PathBuf::from(setting("OUT").expect("SKY_TRAIN_OUT"));
    std::fs::create_dir_all(&out).expect("the output folder");
    let tag = setting("TAG").unwrap_or_else(|| "sky".to_owned());
    let mut scene = scene(&gpu, &textures());
    let mut last = 0.0;
    for time in setting("TIMES")
        .unwrap_or_else(|| "5".to_owned())
        .split(',')
    {
        let time: f32 = time.trim().parse().expect("a time");
        // Times close together are steps of one film.
        let step = if (time - last).abs() < 0.5 {
            time - last
        } else {
            0.0
        };
        last = time;
        let pixels = frame_after(&gpu, &mut scene, (time, step), size);
        let path = out.join(format!("{tag}-{time:07.2}.png"));
        image::save_buffer(
            &path,
            &pixels,
            size.0,
            size.1,
            image::ExtendedColorType::Rgba8,
        )
        .expect("write the picture");
        eprintln!("{} {:?}", path.display(), spread(&pixels));
    }
}

#[test]
#[ignore = "measures the GPU's time"]
fn gpu_cost() {
    let Some(mut gpu) = gpu() else { return };
    if !gpu.supports_gpu_timing() {
        eprintln!("skip: set MC_GPU_TIMING=1 (and the adapter must support timestamps)");
        return;
    }
    gpu.resize(1920, 1080);
    let scene = scene(&gpu, &textures());
    let mut curtain = LoadingCurtain::with_scene(&gpu, Box::new(scene), seed());
    let mut phases = PhaseList::new();
    phases.insert(CURTAIN_ORDER, curtain.phase());
    let camera = Camera::default();
    let start: f32 = setting("TIMES").and_then(|t| t.parse().ok()).unwrap_or(5.0);
    for i in 0..400 {
        curtain.update(
            SceneFrame {
                time_s: start + i as f32 / 60.0,
                dt_s: 1.0 / 60.0,
                ..SceneFrame::default()
            },
            1.0,
        );
        let target = gpu.acquire().expect("a frame");
        phases.render(&gpu, target.view(), &camera, 0.0);
        if i % 40 == 39 {
            let _ = gpu.device.poll(wgpu::PollType::wait_indefinitely());
        }
    }
    eprintln!("{}", phases.gpu_timings().format_table());
}
