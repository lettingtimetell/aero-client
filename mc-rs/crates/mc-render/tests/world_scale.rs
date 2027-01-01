//! The world drawn smaller than the window and stretched over it (`pipeline/world_scale.rs`):
//! which phases draw at which size, that the picture stretches cleanly, and that text which stays
//! sharp still hides behind the world.

use std::cell::RefCell;
use std::rc::Rc;

use mc_render::pipeline::world_scale::WORLD_END;
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, PhaseOrder, RenderError, RenderPhase};

const WIDTH: u32 = 240;
const HEIGHT: u32 = 160;

fn headless(sample_count: u32) -> Option<Gpu> {
    let options = GpuOptions {
        vsync: false,
        sample_count,
        low_power: false,
    };
    match Gpu::headless(WIDTH, HEIGHT, options) {
        Ok(gpu) => {
            gpu.device
                .on_uncaptured_error(std::sync::Arc::new(|e| panic!("wgpu: {e}")));
            Some(gpu)
        }
        Err(RenderError::NoAdapter) => {
            eprintln!("SKIP: no wgpu adapter on this machine");
            None
        }
        Err(e) => panic!("headless context creation failed: {e}"),
    }
}

/// What a phase was given: its name, the frame's size, the target's, and the scene's.
type Drawn = (&'static str, (u32, u32), (u32, u32), Option<(u32, u32)>);

#[derive(Default)]
struct Log {
    drawn: Vec<Drawn>,
    told: Vec<(&'static str, (u32, u32))>,
}

/// Runs a fragment shader over the whole picture, with `depth(uv)` as its depth.
struct Paint {
    name: &'static str,
    pipeline: wgpu::RenderPipeline,
    scene: bool,
    sharp: bool,
    enabled: bool,
    log: Rc<RefCell<Log>>,
}

impl Paint {
    /// `color` and `depth` are WGSL expressions of `uv` (0..1, down) and `pos` (pixels).
    fn new(
        gpu: &Gpu,
        name: &'static str,
        color: &str,
        depth: &str,
        log: &Rc<RefCell<Log>>,
    ) -> Self {
        let source = format!(
            "struct V {{ @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> }};
@vertex fn vs(@builtin(vertex_index) i: u32) -> V {{
    var c = array<vec2<f32>, 3>(vec2<f32>(-1.0, -3.0), vec2<f32>(-1.0, 1.0), vec2<f32>(3.0, 1.0));
    return V(vec4<f32>(c[i], 0.0, 1.0), vec2<f32>(c[i].x * 0.5 + 0.5, 0.5 - c[i].y * 0.5));
}}
struct F {{ @location(0) color: vec4<f32>, @builtin(frag_depth) depth: f32 }};
@fragment fn fs(v: V) -> F {{
    let uv = v.uv;
    let pos = v.pos.xy;
    return F({color}, {depth});
}}"
        );
        let shader = gpu
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(name),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
        let layout = gpu
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(name),
                bind_group_layouts: &[],
                immediate_size: 0,
            });
        let pipeline = gpu
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(name),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: mc_render::DEPTH_FORMAT,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState {
                    count: gpu.sample_count(),
                    ..Default::default()
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: gpu.config.format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            });
        Self {
            name,
            pipeline,
            scene: false,
            sharp: false,
            enabled: true,
            log: Rc::clone(log),
        }
    }

    fn sharp(mut self) -> Self {
        self.sharp = true;
        self
    }

    fn reads_scene(mut self) -> Self {
        self.scene = true;
        self
    }

    fn draw(
        &self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        scene: Option<(u32, u32)>,
    ) {
        let size = |t: &wgpu::Texture| (t.width(), t.height());
        assert_eq!(size(gpu.depth_texture()), size(view.texture()));
        self.log.borrow_mut().drawn.push((
            self.name,
            (gpu.config.width, gpu.config.height),
            size(view.texture()),
            scene,
        ));
        let mut pass = gpu.begin_pass(enc, view, self.name, mc_render::DepthAttachment::Shared);
        pass.set_pipeline(&self.pipeline);
        pass.draw(0..3, 0..1);
    }
}

impl RenderPhase for Paint {
    fn record(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        _cam: &Camera,
    ) {
        self.draw(gpu, enc, view, None);
    }

    fn record_scene(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        _cam: &Camera,
        scene: &mc_render::SceneTextures<'_>,
    ) {
        self.draw(gpu, enc, view, Some((scene.width, scene.height)));
    }

    fn name(&self) -> &'static str {
        self.name
    }

    fn enabled(&self) -> bool {
        self.enabled
    }

    fn needs_scene_color(&self) -> bool {
        self.scene
    }

    fn stays_sharp(&self) -> bool {
        self.sharp
    }

    fn resize(&mut self, _gpu: &Gpu, width: u32, height: u32) {
        self.log
            .borrow_mut()
            .told
            .push((self.name, (width, height)));
    }
}

fn frame(gpu: &mut Gpu, phases: &mut PhaseList) -> Vec<[u8; 4]> {
    let frame = gpu.acquire().expect("acquire");
    phases.render(gpu, frame.view(), &Camera::default(), 0.0);
    drop(frame);
    let pixels = gpu.read_pixels().expect("readback");
    pixels
        .chunks_exact(4)
        .map(|p| [p[0], p[1], p[2], p[3]])
        .collect()
}

fn at(pixels: &[[u8; 4]], x: u32, y: u32) -> [u8; 4] {
    pixels[(y * WIDTH + x) as usize]
}

const RED: &str = "vec4<f32>(1.0, 0.0, 0.0, 1.0)";
const GREEN: &str = "vec4<f32>(0.0, 1.0, 0.0, 1.0)";
const NOTHING: &str = "vec4<f32>(0.0, 0.0, 0.0, 0.0)";

#[test]
fn the_world_draws_smaller_and_everything_after_it_at_the_windows_size() {
    let Some(mut gpu) = headless(1) else {
        return;
    };
    let log = Rc::new(RefCell::new(Log::default()));
    let mut phases = PhaseList::new();
    let paint = |name, color| Paint::new(&gpu, name, color, "0.5", &log);
    phases.insert(PhaseOrder::TERRAIN_SOLID, Box::new(paint("world", RED)));
    phases.insert(
        PhaseOrder::TEMPORAL_AA,
        Box::new(paint("world reads", NOTHING).reads_scene()),
    );
    phases.insert(WORLD_END, Box::new(paint("labels", NOTHING)));
    phases.insert(
        PhaseOrder::POST,
        Box::new(paint("post reads", NOTHING).reads_scene()),
    );
    phases.insert(PhaseOrder::UI, Box::new(paint("ui", NOTHING)));

    let full = (WIDTH, HEIGHT);
    let drawn_at = |world: (u32, u32)| -> Vec<Drawn> {
        vec![
            ("world", world, world, None),
            ("world reads", world, world, Some(world)),
            ("labels", full, full, None),
            ("post reads", full, full, Some(full)),
            ("ui", full, full, None),
        ]
    };
    let take = |log: &Rc<RefCell<Log>>| std::mem::take(&mut *log.borrow_mut());

    frame(&mut gpu, &mut phases);
    let first = take(&log);
    assert_eq!(first.drawn, drawn_at(full), "100 %, the start value");
    assert!(first.told.is_empty());

    for (percent, size) in [(50, (120, 80)), (75, (180, 120)), (67, (161, 107))] {
        phases.set_world_scale(percent);
        for repeat in [false, true] {
            frame(&mut gpu, &mut phases);
            let seen = take(&log);
            assert_eq!(seen.drawn, drawn_at(size), "{percent} %");
            let told = if repeat {
                vec![]
            } else {
                vec![("world", size), ("world reads", size)]
            };
            assert_eq!(seen.told, told, "told once, and only the world's phases");
        }
    }

    // The window changes: everybody hears of it, then the world of its share.
    gpu.resize(200, 100);
    phases.resize(&gpu, 200, 100);
    take(&log);
    frame(&mut gpu, &mut phases);
    let seen = take(&log);
    assert_eq!(seen.drawn[0].1, (134, 67));
    assert_eq!(seen.drawn[4].1, (200, 100));
    assert_eq!(
        seen.told,
        [("world", (134, 67)), ("world reads", (134, 67))]
    );

    // Off again: the window's size, told once.
    phases.set_world_scale(100);
    frame(&mut gpu, &mut phases);
    let seen = take(&log);
    assert!(seen.drawn.iter().all(|d| d.1 == (200, 100)));
    assert_eq!(
        seen.told,
        [("world", (200, 100)), ("world reads", (200, 100))]
    );
}

#[test]
fn an_export_msaa_and_a_frame_without_a_world_are_drawn_at_full_size() {
    let Some(mut gpu) = headless(1) else {
        return;
    };
    let log = Rc::new(RefCell::new(Log::default()));
    let mut phases = PhaseList::new();
    phases.insert(
        PhaseOrder::SKY,
        Box::new(Paint::new(&gpu, "world", RED, "0.5", &log)),
    );
    phases.set_world_scale(50);
    assert!(phases.draws_world_smaller(&gpu));
    gpu.set_render_override(Some((320, 200)));
    assert!(!phases.draws_world_smaller(&gpu), "a video's frame");
    frame(&mut gpu, &mut phases);
    assert_eq!(log.borrow().drawn[0].1, (320, 200));
    gpu.set_render_override(None);
    assert!(phases.draws_world_smaller(&gpu));

    if let Some(msaa) = headless(4).filter(|gpu| gpu.sample_count() > 1) {
        assert!(!phases.draws_world_smaller(&msaa), "MSAA");
    }

    phases.clear();
    let mut off = Paint::new(&gpu, "off", RED, "0.5", &log);
    off.enabled = false;
    phases.insert(PhaseOrder::SKY, Box::new(off));
    phases.insert(
        PhaseOrder::UI,
        Box::new(Paint::new(&gpu, "menu", GREEN, "0.5", &log)),
    );
    assert!(!phases.draws_world_smaller(&gpu), "a menu without a world");
}

/// An edge between two colours stays an edge: one or two pixels wide, never brighter or darker
/// than the colours beside it, and flat colour stays the same byte.
#[test]
fn stretching_keeps_edges_narrow_and_flat_colour_exact() {
    let Some(mut gpu) = headless(1) else {
        return;
    };
    let log = Rc::new(RefCell::new(Log::default()));
    // Grey 60 and 200, changing at x = 1/2 and again down at y = 1/2.
    let checks =
        "vec4<f32>(vec3<f32>(select(60.0, 200.0, (uv.x < 0.5) != (uv.y < 0.5)) / 255.0), 1.0)";
    for percent in [50, 67, 75] {
        let mut phases = PhaseList::new();
        phases.insert(
            PhaseOrder::SKY,
            Box::new(Paint::new(&gpu, "world", checks, "0.5", &log)),
        );
        phases.set_world_scale(percent);
        let pixels = frame(&mut gpu, &mut phases);
        assert!(
            pixels.iter().all(|p| (60..=200).contains(&p[0])),
            "{percent} %: a halo"
        );
        let mut between = 0;
        for x in 0..WIDTH {
            let p = at(&pixels, x, HEIGHT / 4)[0];
            let near = x.abs_diff(WIDTH / 2) <= 3;
            if !near {
                assert_eq!(
                    p,
                    if x < WIDTH / 2 { 60 } else { 200 },
                    "{percent} % at {x}"
                );
            } else if p != 60 && p != 200 {
                between += 1;
            }
        }
        assert!(
            between <= 4,
            "{percent} %: the edge is {between} pixels wide"
        );
    }
}

/// Text that stays sharp is drawn at the window's size and still hides behind the world: in front
/// of a tilted surface by a hair it is whole, behind it, it is gone, and what the world draws after
/// it doesn't hide it.
#[test]
fn sharp_text_hides_behind_the_world_and_only_there() {
    let Some(mut gpu) = headless(1) else {
        return;
    };
    // A tilted surface on the left two thirds, the far plane beyond.
    let wall = "select(1.0, 0.3 + 0.2 * uv.x + 0.1 * uv.y, uv.x < 0.6667)";
    for percent in [50, 67, 75] {
        // In front by a millionth; behind by one; a stripe pattern of single pixels.
        for (offset, visible) in [("-0.000002", true), ("+0.000002", false)] {
            let log = Rc::new(RefCell::new(Log::default()));
            let text_depth = format!("0.3 + 0.2 * uv.x + 0.1 * uv.y {offset}");
            let stripes = "vec4<f32>(0.0, 1.0, 0.0, select(0.0, 1.0, u32(pos.x) % 2u == 0u))";
            let mut phases = PhaseList::new();
            phases.insert(
                PhaseOrder::TERRAIN_SOLID,
                Box::new(Paint::new(&gpu, "wall", RED, wall, &log)),
            );
            phases.insert(
                PhaseOrder(345),
                Box::new(Paint::new(&gpu, "text", stripes, &text_depth, &log).sharp()),
            );
            // Closer than both, over everything: as glass between the eye and the text.
            phases.insert(
                PhaseOrder::TERRAIN_TRANSLUCENT,
                Box::new(Paint::new(&gpu, "glass", NOTHING, "0.01", &log)),
            );
            phases.set_world_scale(percent);
            let pixels = frame(&mut gpu, &mut phases);
            let sizes: Vec<_> = log.borrow().drawn.iter().map(|d| (d.0, d.1)).collect();
            assert_eq!(sizes[2], ("text", (WIDTH, HEIGHT)), "last, at full size");
            let mut wrong = 0;
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    // Nothing is said about the surface's own edge.
                    if x.abs_diff(WIDTH * 2 / 3) <= 3 || x % 2 == 1 {
                        continue;
                    }
                    let shown = at(&pixels, x, y)[1] == 255;
                    let on_wall = x < WIDTH * 2 / 3;
                    wrong += u32::from(shown != (visible || !on_wall));
                }
            }
            assert_eq!(wrong, 0, "{percent} %, offset {offset}");
        }
    }
}
