//! The lounge title scene: its behaviour, and the tools it is made with.
//!
//! The ignored tests need a graphics card and are run by hand:
//!
//! ```text
//! cargo test -p mc-render --test lounge_render -- --ignored --nocapture bake_light
//! cargo test -p mc-render --test lounge_render -- --ignored --nocapture render_pngs
//! MC_GPU_TIMING=1 cargo test -p mc-render --test lounge_render -- --ignored --nocapture gpu_cost
//! ```
//!
//! `bake_light` traces the light map from the layout (`tools/title-scenes/lounge_bake.wgsl`) and has to
//! run again after every change of the layout that moves a box, a stack or a lamp.
//!
//! All of them read the shader, the layout and the light map from the source tree **at run time**, or
//! from the files `LOUNGE_WGSL`, `LOUNGE_LAYOUT` and `LOUNGE_LIGHT` name, so an edit shows on the next
//! run without a build. Knobs: `LOUNGE_OUT` (folder for the PNGs), `LOUNGE_TAG` (their prefix),
//! `LOUNGE_TIMES` (`4,20.5`), `LOUNGE_SIZE` (`1920x1080`), `LOUNGE_SETTLE` (frames drawn before each
//! picture), `LOUNGE_RAYS` (per light map texel), `LOUNGE_BAKE_SHADER`. The vanilla jar comes from
//! `MC_JARS_DIR` (the `jars` folder).

use std::path::{Path, PathBuf};

use mc_render::loading_scene::lounge::{
    encode_light, light_job, texture_paths, LoungeScene, LoungeSources,
};
use mc_render::loading_scene::{JarTextures, LoadingCurtain, SceneFrame, CURTAIN_ORDER};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, RenderError};
use wgpu::util::DeviceExt;

fn crate_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn jar() -> Option<PathBuf> {
    let jars = std::env::var_os("MC_JARS_DIR")
        .map(PathBuf::from)
        .or_else(|| Some(crate_dir().ancestors().nth(3)?.join("MCP-919-main/jars")))?;
    let jar = jars.join("versions/1.8.9/1.8.9.jar");
    jar.is_file().then_some(jar)
}

fn number<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

fn size() -> (u32, u32) {
    std::env::var("LOUNGE_SIZE")
        .ok()
        .and_then(|s| {
            let (w, h) = s.split_once('x')?;
            Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
        })
        .unwrap_or((1920, 1080))
}

fn gpu_at(size: (u32, u32)) -> Option<Gpu> {
    let options = GpuOptions {
        vsync: false,
        sample_count: 1,
        low_power: false,
    };
    match Gpu::headless(size.0, size.1, options) {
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

/// The scene's three files as they are on disk now.
struct Files {
    wgsl: String,
    layout: String,
    light: Vec<u8>,
    light_path: PathBuf,
}

impl Files {
    fn read() -> Files {
        let source = |name: &str, default: &str| {
            std::env::var_os(name).map_or_else(
                || crate_dir().join("src/loading_scene").join(default),
                PathBuf::from,
            )
        };
        let light_path = source("LOUNGE_LIGHT", "lounge/light.png");
        Files {
            wgsl: std::fs::read_to_string(source("LOUNGE_WGSL", "lounge.wgsl")).expect("shader"),
            layout: std::fs::read_to_string(source("LOUNGE_LAYOUT", "lounge/layout.txt"))
                .expect("layout"),
            light: std::fs::read(&light_path).unwrap_or_default(),
            light_path,
        }
    }

    fn textures(&self) -> JarTextures {
        let paths = texture_paths(&self.layout).expect("the layout reads");
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
        jar().map_or_else(JarTextures::empty, |jar| JarTextures::load(&jar, &paths))
    }

    fn scene(&self, gpu: &Gpu) -> LoungeScene {
        let sources = LoungeSources {
            wgsl: &self.wgsl,
            layout: &self.layout,
            light: &self.light,
            thrift: match std::env::var("LOUNGE_THRIFT").as_deref() {
                Ok("1") => Some(true),
                Ok("0") => Some(false),
                _ => None,
            },
        };
        LoungeScene::with_sources(gpu, &self.textures(), &sources)
    }
}

/// The scene behind the title screen's own curtain, drawn offscreen.
struct Stage {
    gpu: Gpu,
    curtain: LoadingCurtain,
    phases: PhaseList,
}

impl Stage {
    fn new(gpu: Gpu, scene: LoungeScene) -> Stage {
        let curtain = LoadingCurtain::with_scene(&gpu, Box::new(scene), 0);
        let mut phases = PhaseList::new();
        phases.insert(CURTAIN_ORDER, curtain.phase());
        Stage {
            gpu,
            curtain,
            phases,
        }
    }

    fn draw(&mut self, t: f32) {
        let frame = SceneFrame {
            time_s: t.max(0.0),
            dt_s: 1.0 / 60.0,
            ..SceneFrame::default()
        };
        self.curtain.update(frame, 1.0);
        let target = self.gpu.acquire().expect("offscreen frame");
        self.phases
            .render(&self.gpu, target.view(), &Camera::default(), 0.0);
    }

    /// The picture at `t`, after `settle` frames up to it.
    fn picture(&mut self, t: f32, settle: u32) -> Vec<u8> {
        for k in (0..=settle).rev() {
            self.draw(t - k as f32 / 60.0);
        }
        self.gpu.read_pixels().expect("readback")
    }
}

fn save(path: &Path, pixels: &[u8], (w, h): (u32, u32)) {
    image::save_buffer(path, pixels, w, h, image::ExtendedColorType::Rgba8).expect("write a PNG");
    eprintln!("wrote {}", path.display());
}

#[test]
#[ignore = "writes review PNGs; run by hand"]
fn render_pngs() {
    let size = size();
    let Some(gpu) = gpu_at(size) else { return };
    let files = Files::read();
    let started = std::time::Instant::now();
    let scene = files.scene(&gpu);
    eprintln!(
        "built in {:?}, light map fits: {}",
        started.elapsed(),
        scene.light_fits()
    );
    let out = std::env::var_os("LOUNGE_OUT").map_or_else(std::env::temp_dir, PathBuf::from);
    std::fs::create_dir_all(&out).expect("the output folder");
    let tag = std::env::var("LOUNGE_TAG").unwrap_or_else(|_| "lounge".into());
    let mut stage = Stage::new(gpu, scene);
    let settle = number("LOUNGE_SETTLE", 40);
    let mut last = f32::MIN;
    for t in std::env::var("LOUNGE_TIMES")
        .unwrap_or_else(|_| "6".into())
        .split(',')
        .map(|t| t.trim().parse::<f32>().expect("a time"))
    {
        // Pictures a frame apart follow one another without starting over.
        let settle = if (0.0..0.1).contains(&(t - last)) {
            0
        } else {
            settle
        };
        last = t;
        let pixels = stage.picture(t, settle);
        save(&out.join(format!("{tag}-t{t:07.3}.png")), &pixels, size);
    }
}

/// GPU time per frame through the title screen's curtain, with `MC_GPU_TIMING=1`.
#[test]
#[ignore = "measures; run by hand with MC_GPU_TIMING=1"]
fn gpu_cost() {
    let size = size();
    let Some(gpu) = gpu_at(size) else { return };
    if !gpu.supports_gpu_timing() {
        eprintln!("skip: set MC_GPU_TIMING=1");
        return;
    }
    let scene = Files::read().scene(&gpu);
    let mut stage = Stage::new(gpu, scene);
    let frames = number("LOUNGE_FRAMES", 600);
    let mut cpu = std::time::Duration::ZERO;
    for i in 0..frames {
        let started = std::time::Instant::now();
        stage.draw(i as f32 / 144.0);
        if i > 30 {
            cpu += started.elapsed();
        }
        if i % 30 == 29 {
            let _ = stage.gpu.device.poll(wgpu::PollType::wait_indefinitely());
        }
    }
    let _ = stage.gpu.device.poll(wgpu::PollType::wait_indefinitely());
    stage.draw(10.0);
    eprintln!("{}", stage.phases.gpu_timings().format_table());
    eprintln!(
        "main thread: {:.3} ms a frame (test build)",
        cpu.as_secs_f64() * 1000.0 / f64::from(frames - 31)
    );
}

fn mean(px: &[u8]) -> f64 {
    let sum: u64 = px
        .chunks(4)
        .map(|p| u64::from(p[0]) + u64::from(p[1]) + u64::from(p[2]))
        .sum();
    sum as f64 / (px.len() / 4 * 3) as f64
}

/// Without a jar, too: a lit picture that moves, the same again after its memory was freed.
#[test]
fn it_shows_a_lit_room_that_moves() {
    for thrifty in [false, true] {
        a_lit_room_that_moves(thrifty);
    }
}

fn a_lit_room_that_moves(thrifty: bool) {
    let Some(gpu) = gpu_at((480, 270)) else {
        return;
    };
    let sources = LoungeSources {
        thrift: Some(thrifty),
        ..LoungeSources::shipped()
    };
    let scene = LoungeScene::with_sources(&gpu, &JarTextures::empty(), &sources);
    assert!(scene.light_fits());
    let mut stage = Stage::new(gpu, scene);
    let first = stage.picture(3.0, 24);
    let brightness = mean(&first);
    assert!(
        (8.0..140.0).contains(&brightness),
        "brightness {brightness}"
    );
    let brightest = first.iter().step_by(4).max().copied().unwrap_or(0);
    assert!(brightest > 200, "the glass glows: {brightest}");
    let later = stage.picture(33.0, 24);
    let moved = first
        .iter()
        .zip(&later)
        .filter(|(a, b)| a.abs_diff(**b) > 12)
        .count();
    assert!(moved > first.len() / 50, "only {moved} bytes changed");
    stage.curtain.release_gpu_memory();
    assert!(stage.curtain.gpu_memory_released());
    let again = stage.picture(3.0, 24);
    let off = first
        .iter()
        .zip(&again)
        .map(|(a, b)| f64::from(a.abs_diff(*b)))
        .sum::<f64>()
        / first.len() as f64;
    assert!(off < 6.0, "the picture came back different: {off}");
}

#[test]
fn any_window_size_draws() {
    for size in [(1, 1), (3, 700), (900, 2), (64, 48), (854, 480), (430, 180)] {
        let Some(gpu) = gpu_at(size) else { return };
        let scene =
            LoungeScene::with_sources(&gpu, &JarTextures::empty(), &LoungeSources::shipped());
        let mut stage = Stage::new(gpu, scene);
        let px = stage.picture(1.0, 3);
        assert_eq!(px.len(), (size.0 * size.1 * 4) as usize);
        assert!(px.chunks(4).all(|p| p[3] == 255), "{size:?}: a hole");
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BakeTexel {
    pos: [f32; 4],
    normal: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BakeBlock {
    lo: [f32; 4],
    hi: [f32; 4],
    bounce: [f32; 4],
    emit: [f32; 4],
    faces: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BakeLamp {
    what: [u32; 4],
    share: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BakeJob {
    origin: [f32; 4],
    dims: [u32; 4],
    batch: [u32; 4],
}

/// Traces the light map and writes `lounge/light.png` (or `LOUNGE_LIGHT`).
#[test]
#[ignore = "writes the light map; run by hand after changing the layout"]
#[allow(clippy::too_many_lines)] // Upload, trace in batches, read back, fill the borders, write.
fn bake_light() {
    let Some(gpu) = gpu_at((16, 16)) else { return };
    let files = Files::read();
    let job = light_job(&files.layout, &files.textures()).expect("the layout reads");
    let started = std::time::Instant::now();

    let inside = |p: glam::Vec3| {
        let e = 1.0e-4;
        job.occluders
            .iter()
            .any(|b| p.cmpgt(b.min + e).all() && p.cmplt(b.max - e).all())
    };
    let texels: Vec<BakeTexel> = job
        .texels
        .iter()
        .map(|t| BakeTexel {
            pos: t
                .pos
                .extend(if t.normal == glam::Vec3::ZERO {
                    1.0
                } else {
                    0.0
                })
                .to_array(),
            normal: t.normal.extend(0.0).to_array(),
        })
        .collect();
    let valid: Vec<bool> = job
        .texels
        .iter()
        .map(|t| !inside(t.pos + t.normal * 0.004))
        .collect();

    // Lamps, by the power of their shining faces.
    let mut lamps = Vec::new();
    let mut power = 0.0;
    for (i, b) in job.occluders.iter().enumerate() {
        let Some((_, strength, faces)) = b.emit else {
            continue;
        };
        let s = b.max - b.min;
        let areas = [s.y * s.z, s.x * s.z, s.x * s.y];
        for face in 0..6 {
            if faces & (1 << face) != 0 {
                power += areas[face / 2] * strength;
                lamps.push(BakeLamp {
                    what: [i as u32, face as u32, 0, 0],
                    share: [power, 0.0, 0.0, 0.0],
                });
            }
        }
    }
    for lamp in &mut lamps {
        lamp.share[0] /= power;
    }
    lamps.last_mut().expect("a lamp").share[0] = 1.0;
    let blocks: Vec<BakeBlock> = job
        .occluders
        .iter()
        .map(|b| {
            let mut emit = [0.0; 4];
            let (group, strength, faces) = b.emit.unwrap_or((0, 0.0, 0));
            emit[group as usize] = strength;
            let bounce = job
                .colours
                .map(|c| (b.albedo.dot(c) / c.element_sum().max(1.0e-6)).min(0.9));
            BakeBlock {
                lo: b.min.extend(0.0).to_array(),
                hi: b.max.extend(strength / power).to_array(),
                bounce,
                emit,
                faces: [faces, 0, 0, 0],
            }
        })
        .collect();

    // The blocks by one metre cell.
    let lo = job
        .occluders
        .iter()
        .fold(glam::Vec3::MAX, |a, b| a.min(b.min))
        .floor();
    let hi = job
        .occluders
        .iter()
        .fold(glam::Vec3::MIN, |a, b| a.max(b.max))
        .ceil();
    let dims = (hi - lo).as_uvec3();
    let mut cells = vec![Vec::<u32>::new(); (dims.x * dims.y * dims.z) as usize];
    for (i, b) in job.occluders.iter().enumerate() {
        let from = (b.min - lo - 0.001)
            .floor()
            .max(glam::Vec3::ZERO)
            .as_uvec3();
        let to = (b.max - lo + 0.001).floor().as_uvec3().min(dims - 1);
        for z in from.z..=to.z {
            for y in from.y..=to.y {
                for x in from.x..=to.x {
                    cells[(x + dims.x * (y + dims.y * z)) as usize].push(i as u32);
                }
            }
        }
    }
    let mut items: Vec<u32> = Vec::new();
    let cells: Vec<[u32; 2]> = cells
        .into_iter()
        .map(|list| {
            let start = items.len() as u32;
            items.extend(&list);
            [start, list.len() as u32]
        })
        .collect();

    let device = &gpu.device;
    let storage = |label, contents: &[u8]| {
        device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents,
            usage: wgpu::BufferUsages::STORAGE,
        })
    };
    let buffers = [
        storage("texels", bytemuck::cast_slice(&texels)),
        storage("blocks", bytemuck::cast_slice(&blocks)),
        storage("cells", bytemuck::cast_slice(&cells)),
        storage("items", bytemuck::cast_slice(&items)),
        storage("lamps", bytemuck::cast_slice(&lamps)),
    ];
    let bytes = (texels.len() * 16) as u64;
    let light = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("light"),
        size: bytes,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let back = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("read back"),
        size: bytes,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let uniform = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("job"),
        size: std::mem::size_of::<BakeJob>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let shader = std::env::var_os("LOUNGE_BAKE_SHADER").map_or_else(
        || crate_dir().join("../../tools/title-scenes/lounge_bake.wgsl"),
        PathBuf::from,
    );
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("bake"),
        source: wgpu::ShaderSource::Wgsl(
            std::fs::read_to_string(shader)
                .expect("the bake shader")
                .into(),
        ),
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("bake"),
        layout: None,
        module: &module,
        entry_point: Some("main"),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    });
    let resources = [&uniform].into_iter().chain(&buffers).chain([&light]);
    let entries: Vec<wgpu::BindGroupEntry<'_>> = (0..)
        .zip(resources)
        .map(|(binding, buffer)| wgpu::BindGroupEntry {
            binding,
            resource: buffer.as_entire_binding(),
        })
        .collect();
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("bake"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &entries,
    });
    let rays: u32 = number("LOUNGE_RAYS", 4096);
    let per_batch = 64;
    let step = 16_384;
    let count = texels.len() as u32;
    for pass in 0..rays.div_ceil(per_batch) {
        for first in (0..count).step_by(step) {
            let size = (count - first).min(step as u32);
            let job = BakeJob {
                origin: lo.extend(0.0).to_array(),
                dims: [dims.x, dims.y, dims.z, 0],
                batch: [first, size, pass + 1, per_batch],
            };
            gpu.queue
                .write_buffer(&uniform, 0, bytemuck::bytes_of(&job));
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            {
                let mut run = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
                run.set_pipeline(&pipeline);
                run.set_bind_group(0, &group, &[]);
                run.dispatch_workgroups(size.div_ceil(64), 1, 1);
            }
            gpu.queue.submit([enc.finish()]);
        }
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
    }
    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    enc.copy_buffer_to_buffer(&light, 0, &back, 0, bytes);
    gpu.queue.submit([enc.finish()]);
    back.slice(..)
        .map_async(wgpu::MapMode::Read, |r| r.expect("map"));
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    let measured: Vec<[f32; 4]> = back
        .slice(..)
        .get_mapped_range()
        .expect("mapped")
        .chunks_exact(16)
        .map(bytemuck::pod_read_unaligned)
        .collect();

    let total = (rays.div_ceil(per_batch) * per_batch) as f32;
    let (w, h) = (job.size.0 as usize, job.size.1 as usize);
    let mut map = vec![[0.0_f32; 4]; w * h];
    let mut chart = vec![0_u32; w * h];
    let mut known = vec![false; w * h];
    for ((texel, light), valid) in job.texels.iter().zip(&measured).zip(&valid) {
        let i = texel.index as usize;
        chart[i] = texel.chart;
        known[i] = *valid;
        if *valid {
            map[i] = light.map(|v| v / total);
        }
    }
    for (i, c) in &job.border {
        chart[*i as usize] = *c;
    }
    // Texels inside a neighbouring box take the light of the ones beside them on the same surface.
    for _ in 0..24 {
        let (old, was) = (map.clone(), known.clone());
        for i in 0..w * h {
            if known[i] || chart[i] == 0 {
                continue;
            }
            let (x, y) = ((i % w) as i32, (i / w) as i32);
            let mut sum = [0.0; 4];
            let mut n = 0.0;
            for (dx, dy) in [
                (-1, 0),
                (1, 0),
                (0, -1),
                (0, 1),
                (-1, -1),
                (1, 1),
                (-1, 1),
                (1, -1),
            ] {
                let (a, b) = (x + dx, y + dy);
                if a < 0 || b < 0 || a >= w as i32 || b >= h as i32 {
                    continue;
                }
                let j = b as usize * w + a as usize;
                if was[j] && chart[j] == chart[i] {
                    for (s, v) in sum.iter_mut().zip(old[j]) {
                        *s += v;
                    }
                    n += 1.0;
                }
            }
            if n > 0.0 {
                map[i] = sum.map(|s| s / n);
                known[i] = true;
            }
        }
    }
    for group in 0..4 {
        let most = map.iter().map(|l| l[group]).fold(0.0, f32::max);
        let sum: f32 = map.iter().map(|l| l[group]).sum();
        eprintln!(
            "group {group}: mean {:.4}, most {most:.3}",
            sum / count as f32
        );
    }
    // Twelve bits are finer than the picture shows and pack much better.
    let encoded: Vec<u16> = encode_light(&map).iter().map(|v| v & 0xFFF0).collect();
    let image = image::ImageBuffer::<image::Rgba<u16>, _>::from_raw(w as u32, h as u32, encoded)
        .expect("the map's size");
    image.save(&files.light_path).expect("write the light map");
    let unused = valid.iter().filter(|v| !**v).count();
    eprintln!(
        "{} texels ({unused} inside boxes) in {w}x{h}, {} boxes, {} lamp faces, {rays} rays: {:.1?}, {} bytes",
        count,
        blocks.len(),
        lamps.len(),
        started.elapsed(),
        std::fs::metadata(&files.light_path).map_or(0, |m| m.len()),
    );
}
