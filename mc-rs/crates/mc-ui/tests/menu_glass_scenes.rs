//! The mod menu's glass over game scenes, rendered for real (wgpu, the vanilla font from the jar).
//!
//! `every_view_over_the_scenes` draws the menu's views under a wgpu validation scope. With
//! `MC_MENU_PNG_DIR=<dir>` it saves every frame there for a human look, over the pictures of
//! `MC_MENU_SCENES=<dir>` (`bg-*.png`, of any size) if that is set, else over drawn scenes.
//! `MC_MENU_SIZES=1280x720,1920x1080` picks other sizes, `MC_MENU_VIEWS=pvp,search` only some
//! views.
//!
//! `white_text_reads_on_the_glass_over_any_scene` and `the_glass_hides_the_games_pixels_not_its_colors`
//! measure the glass alone, without its text.
//!
//! Needs the vanilla jar (`MC_JARS_DIR`) and a GPU adapter; skips loudly without either.

use std::future::Future;
use std::time::{Duration, Instant};

use mc_mods::{DynamicRows, ModSettings};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, PhaseOrder, RenderError, RenderPhase};
use mc_ui::font::FontRenderer;
use mc_ui::modhud::ModHud;
use mc_ui::screens::modmenu::glass::{GlassFrame, ModMenuPhase};
use mc_ui::screens::modmenu::lens::GlassKind;
use mc_ui::screens::modmenu::text::{MenuText, ATLAS_SIZE};
use mc_ui::screens::modmenu::voice::{VoiceMay, VoicePage, VoicePerson, VoicePlace, VoiceView};
use mc_ui::screens::modmenu::{MenuEnv, MenuInput, ModMenuScreen, View};
use mc_ui::widget::DrawList;

/// wgpu's native error-scope futures are ready at once; poll without an executor.
fn ready<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    for _ in 0..1000 {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return value;
        }
        std::thread::yield_now();
    }
    panic!("the error scope never resolved");
}

fn jar_assets() -> Option<mc_assets::ResourceManager> {
    let jars = std::path::PathBuf::from(std::env::var_os("MC_JARS_DIR")?);
    let jar = jars.join("versions").join("1.8.9").join("1.8.9.jar");
    let pack = mc_assets::ZipResourcePack::open(&jar).ok()?;
    let mut rm = mc_assets::ResourceManager::new();
    rm.push_pack(Box::new(pack));
    Some(rm)
}

/// A picture of a game, `size` pixels large, opaque RGBA.
struct Scene {
    name: String,
    size: (u32, u32),
    rgba: Vec<u8>,
}

/// Cheap noise in `0..1` for a pixel.
fn noise(x: u32, y: u32) -> f32 {
    let n = x.wrapping_mul(374_761_393) ^ y.wrapping_mul(668_265_263);
    let n = (n ^ (n >> 13)).wrapping_mul(1_274_126_177);
    ((n ^ (n >> 16)) & 0xFFFF) as f32 / 65_535.0
}

/// Drawn scenes: a bright sky over grass, snow under a white sky, and a dark cave.
fn drawn_scenes() -> Vec<Scene> {
    let size = (960_u32, 540_u32);
    let draw = |name: &str, pixel: &dyn Fn(u32, u32) -> [f32; 3]| {
        let mut rgba = Vec::with_capacity((size.0 * size.1 * 4) as usize);
        for y in 0..size.1 {
            for x in 0..size.0 {
                let c = pixel(x, y);
                rgba.extend(c.map(|v| (v.clamp(0.0, 1.0) * 255.0) as u8));
                rgba.push(255);
            }
        }
        Scene {
            name: name.to_owned(),
            size,
            rgba,
        }
    };
    vec![
        draw("day", &|x, y| {
            let block = noise(x / 6, y / 6);
            if y < 300 {
                let t = y as f32 / 300.0;
                [0.46 + 0.28 * t, 0.65 + 0.18 * t, 1.0]
            } else {
                [
                    0.30 + 0.12 * block,
                    0.52 + 0.16 * block,
                    0.20 + 0.08 * block,
                ]
            }
        }),
        draw("snow", &|x, y| {
            let block = noise(x / 9, y / 9);
            if y < 200 {
                [0.90, 0.94, 1.0]
            } else {
                [0.93 + 0.05 * block, 0.95 + 0.05 * block, 0.98]
            }
        }),
        draw("cave", &|x, y| {
            let block = noise(x / 8, y / 8);
            [
                0.05 + 0.05 * block,
                0.05 + 0.05 * block,
                0.07 + 0.05 * block,
            ]
        }),
    ]
}

/// The pictures to draw over: `MC_MENU_SCENES`' files, or the drawn scenes.
fn scenes() -> Vec<Scene> {
    let Some(dir) = std::env::var_os("MC_MENU_SCENES") else {
        return drawn_scenes();
    };
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .expect("the scenes' folder")
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("bg-") && name.ends_with(".png"))
        })
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let picture = image::open(&path).expect("a picture").to_rgba8();
            Scene {
                name: path.file_stem().unwrap().to_string_lossy()[3..].to_owned(),
                size: picture.dimensions(),
                rgba: picture.into_raw(),
            }
        })
        .collect()
}

const BACKDROP_WGSL: &str = r"
@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;
struct Out { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> }
@vertex fn vs(@builtin(vertex_index) i: u32) -> Out {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var out: Out;
    out.pos = vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    out.uv = uv;
    return out;
}
@fragment fn fs(in: Out) -> @location(0) vec4<f32> {
    return textureSampleLevel(picture, smp, in.uv, 0.0);
}
";

/// Draws a scene over the whole frame, where the game would be.
struct Backdrop {
    pipeline: wgpu::RenderPipeline,
    group: wgpu::BindGroup,
}

impl Backdrop {
    fn new(gpu: &Gpu, scene: &Scene) -> Backdrop {
        let device = &gpu.device;
        let size = wgpu::Extent3d {
            width: scene.size.0,
            height: scene.size.1,
            depth_or_array_layers: 1,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("backdrop"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        gpu.queue.write_texture(
            texture.as_image_copy(),
            &scene.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(scene.size.0 * 4),
                rows_per_image: None,
            },
            size,
        );
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("backdrop"),
            source: wgpu::ShaderSource::Wgsl(BACKDROP_WGSL.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("backdrop"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(gpu.config.format.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("backdrop"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &texture.create_view(&wgpu::TextureViewDescriptor::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        Backdrop { pipeline, group }
    }
}

impl RenderPhase for Backdrop {
    fn record(
        &mut self,
        _gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        _cam: &Camera,
    ) {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("backdrop"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..wgpu::RenderPassDescriptor::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.group, &[]);
        pass.draw(0..3, 0..1);
    }
}

struct Menu {
    settings: ModSettings,
    hud: ModHud,
    rows: Vec<DynamicRows>,
    events: Vec<mc_mods::ModEvent>,
    text: MenuText,
    font: FontRenderer,
    screen: ModMenuScreen,
    size: (u32, u32),
    t0: Instant,
    game: mc_ui::screens::modmenu::MenuGame<'static>,
}

impl Menu {
    fn new(rm: &mc_assets::ResourceManager, size: (u32, u32)) -> Menu {
        let settings = ModSettings::new();
        let t0 = Instant::now();
        Menu {
            rows: vec![DynamicRows::default(); settings.catalog().len()],
            screen: ModMenuScreen::new(settings.catalog(), t0),
            settings,
            hud: ModHud::new(),
            events: Vec::new(),
            text: MenuText::load(),
            font: FontRenderer::load(rm, false, false).expect("vanilla font"),
            size,
            t0,
            game: mc_ui::screens::modmenu::MenuGame::default(),
        }
    }

    fn at(&self, ms: u64) -> Instant {
        self.t0 + Duration::from_millis(ms)
    }

    fn gui_scale(&self) -> f32 {
        // Vanilla's automatic GUI scale: the largest that keeps 320x240.
        let (w, h) = self.size;
        let mut scale = 1;
        while w / (scale + 1) >= 320 && h / (scale + 1) >= 240 {
            scale += 1;
        }
        scale as f32
    }

    fn build(&mut self, ms: u64) -> (DrawList, GlassFrame) {
        let mut list = DrawList::new();
        let frame = self.build_into(ms, &mut list);
        (list, frame)
    }

    fn build_into(&mut self, ms: u64, list: &mut DrawList) -> GlassFrame {
        let now = self.at(ms);
        let gui_scale = self.gui_scale();
        let mut env = MenuEnv {
            text: &mut self.text,
            mc_font: &mut self.font,
            settings: &self.settings,
            rows: &self.rows,
            hud: &self.hud,
            screen: (self.size.0 as f32, self.size.1 as f32),
            gui_scale,
            now,
            time_s: 1.5,
            game: self.game,
        };
        self.screen.build(&mut env, list)
    }

    fn input(&mut self, ms: u64) -> MenuInput<'_> {
        let now = self.t0 + Duration::from_millis(ms);
        let scale = self.gui_scale();
        MenuInput {
            settings: &mut self.settings,
            hud: &mut self.hud,
            events: &mut self.events,
            gui_screen: (self.size.0 as f32 / scale, self.size.1 as f32 / scale),
            gui_scale: scale,
            now,
            alt: false,
            shift: false,
        }
    }

    fn type_text(&mut self, text: &str, ms: u64) {
        for c in text.chars() {
            self.key(30, Some(c), ms);
        }
    }

    fn key(&mut self, code: i32, typed: Option<char>, ms: u64) {
        let mut screen = std::mem::replace(&mut self.screen, ModMenuScreen::new(&[], self.t0));
        {
            let mut input = self.input(ms);
            screen.key(code, typed, &mut input);
        }
        self.screen = screen;
    }

    /// Move the pointer to `(x, y)`.
    fn hover(&mut self, (x, y): (f32, f32)) {
        let mut screen = std::mem::replace(&mut self.screen, ModMenuScreen::new(&[], self.t0));
        {
            let mut input = self.input(500);
            screen.pointer_moved(x, y, &mut input);
        }
        self.screen = screen;
    }

    fn click(&mut self, (x, y): (f32, f32), ms: u64) {
        let mut screen = std::mem::replace(&mut self.screen, ModMenuScreen::new(&[], self.t0));
        {
            let mut input = self.input(ms);
            screen.mouse_pressed(x, y, 0, &mut input);
            screen.mouse_released(x, y, 0, &mut input);
        }
        self.screen = screen;
    }

    fn open_view(&mut self, view: View, ms: u64) {
        let nav = self
            .screen
            .nav_rect(view)
            .expect("the entry is in window 1");
        self.click(nav.center(), ms);
        self.build(ms);
    }

    /// Open a mod's settings as a player does: search its name, click the result, Esc, then its
    /// home category in window 1.
    fn open_mod(&mut self, mod_id: &str, ms: u64) {
        let m = self.settings.index_of(mod_id).expect("mod");
        let listed = mc_mods::groups::home_id(mod_id);
        let home = mc_mods::menu_layout::CATEGORIES
            .iter()
            .position(|category| {
                category
                    .sections
                    .iter()
                    .any(|section| section.mods.contains(&listed))
            })
            .and_then(|c| u8::try_from(c).ok())
            .expect("placed in a category");
        let name = self.settings.catalog()[m].name;
        self.type_text(name, ms);
        self.build(ms);
        let row = self.screen.row_rect(m).expect("a search result");
        self.click((row.x + row.w * 0.3, row.y + row.h * 0.5), ms);
        self.key(1, None, ms);
        self.build(ms);
        self.open_view(View::Category(home), ms);
        let selected = self.settings.index_of(listed);
        assert_eq!(self.screen.selected(), selected, "{mod_id} open");
    }

    /// Frames from `from` to `to` ms (animations and eased scrolling), returning the last.
    fn settle(&mut self, from: u64, to: u64) -> (DrawList, GlassFrame) {
        let mut last = self.build(from);
        for ms in (from + 16..=to).step_by(16) {
            last = self.build(ms);
        }
        last
    }
}

/// What draws the menu's frame over `scene`.
fn phases(
    gpu: &mut Gpu,
    rm: &mc_assets::ResourceManager,
    menu: &mut Menu,
    scene: &Scene,
    list: DrawList,
    frame: GlassFrame,
) -> PhaseList {
    let backdrop = Backdrop::new(gpu, scene);
    let mut phase = ModMenuPhase::new(gpu);
    menu.text.mark_dirty();
    if let Some(pixels) = menu.text.take_upload() {
        phase.upload_atlas(gpu, pixels, ATLAS_SIZE);
    }
    if !menu.text.is_segoe() {
        let _ = phase.renderer.ensure_list_textures(gpu, rm, &list);
    }
    phase.submit(list, frame);
    let mut phases = PhaseList::new();
    phases.clear_color = wgpu::Color::BLACK;
    phases.insert(PhaseOrder::UI, Box::new(backdrop));
    phases.insert(PhaseOrder(PhaseOrder::UI.0 + 50), Box::new(phase));
    phases
}

/// The menu's frame over `scene`.
fn render(
    gpu: &mut Gpu,
    rm: &mc_assets::ResourceManager,
    menu: &mut Menu,
    scene: &Scene,
    list: DrawList,
    frame: GlassFrame,
) -> Vec<u8> {
    let scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut phases = phases(gpu, rm, menu, scene, list, frame);
    let target = gpu.acquire().expect("acquire offscreen frame");
    phases.render(gpu, target.view(), &Camera::default(), 0.0);
    if let Some(error) = ready(scope.pop()) {
        panic!("wgpu validation error drawing the menu: {error}");
    }
    gpu.read_pixels().expect("readback")
}

/// A voice chat with a few people.
fn voice() -> &'static VoiceView {
    let person = |account, name: &str, place, level| VoicePerson {
        account,
        id: u16::try_from(account).ok(),
        name: name.to_owned(),
        place,
        percent: 100,
        level,
        ..VoicePerson::default()
    };
    Box::leak(Box::new(VoiceView {
        on: true,
        connected: true,
        status: "In the voice chat".to_owned(),
        may: VoiceMay {
            nearby: true,
            groups: true,
            create: true,
            closed_circles: false,
        },
        people: vec![
            person(1, "Quill", VoicePlace::Near, Some(0.6)),
            person(2, "Lantern", VoicePlace::Near, None),
            person(3, "Hollow", VoicePlace::Here, None),
        ],
        ..VoiceView::default()
    }))
}

/// Bring `menu` (just opened) to the view `name`; the returned time is when it is still again.
fn show(menu: &mut Menu, name: &str) -> u64 {
    menu.settle(0, 500);
    let category = |title: &str| {
        mc_mods::menu_layout::CATEGORIES
            .iter()
            .position(|category| category.title.starts_with(title))
            .and_then(|c| u8::try_from(c).ok())
            .map_or(View::MySetup, View::Category)
    };
    match name {
        "setup" => {}
        "all" => menu.open_view(View::AllMods, 500),
        "keys" => menu.open_view(View::Keybinds, 500),
        "profiles" => menu.open_view(View::Profiles, 500),
        "search" => {
            menu.type_text("sword", 500);
            menu.build(500);
        }
        // "find_rtx" searches for "rtx".
        find if find.starts_with("find_") => {
            menu.type_text(&find[5..].replace('_', " "), 500);
            menu.build(500);
        }
        "hover" => {
            let category = category("World");
            let at = menu
                .screen
                .nav_rect(category)
                .expect("on the wheel")
                .center();
            menu.open_mod("keystrokes", 500);
            menu.hover(at);
        }
        // A color's sliders, opened with its swatch.
        "color" => {
            menu.open_mod("keystrokes", 500);
            let s = mc_ui::screens::modmenu::px_per_dip((menu.size.0 as f32, menu.size.1 as f32));
            menu.click((1439.0 * s, 472.0 * s), 500);
        }
        "world" => menu.game.no_world = true,
        "voice" => {
            let view = View::Voice(VoicePage::People);
            menu.game.voice = Some(voice());
            menu.settle(500, 600);
            menu.open_view(view, 600);
        }
        "hud" => {
            let at = menu.screen.edit_hud_rect().expect("in the dock").center();
            menu.click(at, 500);
        }
        title if title.starts_with(char::is_uppercase) => {
            menu.open_view(category(title), 500);
        }
        mod_id => menu.open_mod(mod_id, 500),
    }
    1200
}

fn sizes() -> Vec<(u32, u32)> {
    let Ok(sizes) = std::env::var("MC_MENU_SIZES") else {
        return vec![(1280, 720), (1920, 1080)];
    };
    sizes
        .split(',')
        .map(|size| {
            let (w, h) = size.split_once('x').expect("WIDTHxHEIGHT");
            (w.parse().expect("width"), h.parse().expect("height"))
        })
        .collect()
}

#[test]
fn every_view_over_the_scenes() {
    let Some(rm) = jar_assets() else {
        eprintln!("SKIP: no vanilla jar (set MC_JARS_DIR)");
        return;
    };
    let views = std::env::var("MC_MENU_VIEWS").unwrap_or_else(|_| {
        "setup,keystrokes,color,search,keys,profiles,hover,voice,world,hud".to_owned()
    });
    let scenes = scenes();
    let folder = std::env::var_os("MC_MENU_PNG_DIR");
    for size in sizes() {
        let options = GpuOptions {
            vsync: false,
            sample_count: 1,
            low_power: false,
        };
        let mut gpu = match Gpu::headless(size.0, size.1, options) {
            Ok(g) => g,
            Err(RenderError::NoAdapter) => {
                eprintln!("SKIP: no wgpu adapter available on this machine");
                return;
            }
            Err(e) => panic!("headless context creation failed: {e}"),
        };
        for view in views.split(',') {
            let mut menu = Menu::new(&rm, size);
            let from = show(&mut menu, view);
            let (list, frame) = menu.settle(from, from + 800);
            assert!(frame.elements.len() > 2, "{view}: glass");
            for scene in &scenes {
                let list = list.clone();
                let px = render(&mut gpu, &rm, &mut menu, scene, list, frame.clone());
                if let Some(folder) = &folder {
                    let (w, h) = size;
                    let name = format!("{view}-{}-{w}x{h}.png", scene.name);
                    let path = std::path::Path::new(folder).join(name);
                    image::save_buffer(&path, &px, w, h, image::ExtendedColorType::Rgba8)
                        .expect("write the PNG");
                }
            }
        }
    }
}

/// What the open menu costs per frame: the processor's time to lay it out and, with
/// `MC_GPU_TIMING=1`, the graphics card's time for its parts. For an optimised build.
#[test]
#[ignore = "a measurement"]
fn what_the_menu_costs() {
    let rm = jar_assets().expect("the vanilla jar (MC_JARS_DIR)");
    let views = std::env::var("MC_MENU_VIEWS").unwrap_or_else(|_| "setup,all,keystrokes".into());
    let scene = &drawn_scenes()[0];
    for size in sizes() {
        let options = GpuOptions {
            vsync: false,
            sample_count: 1,
            low_power: false,
        };
        let mut gpu = Gpu::headless(size.0, size.1, options).expect("a graphics card");
        for view in views.split(',') {
            let mut menu = Menu::new(&rm, size);
            let from = show(&mut menu, view);
            let (list, frame) = menu.settle(from, from + 800);
            let layouts =
                std::env::var("MC_MENU_LAYOUTS").map_or(3000, |n| n.parse().expect("a number"));
            let mut spare = list.clone();
            let start = Instant::now();
            for i in 0..layouts {
                spare.clear();
                std::hint::black_box(menu.build_into(from + 800 + i % 4, &mut spare));
            }
            let each = start.elapsed().as_secs_f64() * 1e3 / layouts as f64;
            eprintln!(
                "{view} {}x{}: layout {each:.3} ms, {} vertices, {} batches, {} glass",
                size.0,
                size.1,
                list.vertices().len(),
                list.batches().len(),
                frame.elements.len()
            );
            let mut bare = frame.clone();
            bare.elements.clear();
            let mut panes = frame.clone();
            panes.elements.retain(|e| e.kind == GlassKind::Panel);
            let mut pieces = frame.clone();
            pieces.elements.retain(|e| e.kind != GlassKind::Panel);
            for (part, list, frame) in [
                ("everything", list.clone(), frame.clone()),
                ("no text", DrawList::new(), frame.clone()),
                ("panes", DrawList::new(), panes),
                ("pieces", DrawList::new(), pieces),
                ("backdrop", DrawList::new(), bare),
            ] {
                let mut frame = frame;
                if list.is_empty() {
                    for element in &mut frame.elements {
                        element.at = 0;
                    }
                }
                let mut phases = phases(&mut gpu, &rm, &mut menu, scene, list, frame);
                for _ in 0..60 {
                    let target = gpu.acquire().expect("a frame");
                    phases.render(&gpu, target.view(), &Camera::default(), 0.0);
                    let _ = gpu.device.poll(wgpu::PollType::wait_indefinitely());
                }
                let timings = phases.gpu_timings();
                for (name, stats) in &timings.scopes {
                    if *name == "modmenu" {
                        eprintln!("  {part}: {:.3} ms", stats.mean_ns() / 1e6);
                    }
                }
            }
        }
    }
}

/// The relative luminance of an sRGB colour (WCAG 2).
fn luminance(rgb: [f32; 3]) -> f32 {
    let [r, g, b] = rgb.map(|v| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// The contrast ratio of white text of this opacity with the glass under it.
fn contrast(under: [f32; 3], opacity: f32) -> f32 {
    let text = under.map(|v| v + (1.0 - v) * opacity);
    (luminance(text) + 0.05) / (luminance(under) + 0.05)
}

/// What the soft shadow around a text leaves of the glass right next to its letters: its three layers
/// take 0.20, 0.20 and 0.26, and overlap under most of a letter.
const UNDER_TEXT: f32 = 0.75;

/// The menu's white text reads on its glass over a bright sky, snow and a dark cave. A mod's name
/// has a contrast of at least 3.8 nearly everywhere, even over pure white snow, and the smaller line
/// under it (76% white) one of 3; on a highlighted row or a button, 3.2 where its gloss is brightest.
/// Half of each is above 4.5. The text's own soft shadow counts, a little under its real depth.
#[test]
fn white_text_reads_on_the_glass_over_any_scene() {
    let Some(rm) = jar_assets() else {
        eprintln!("SKIP: no vanilla jar (set MC_JARS_DIR)");
        return;
    };
    let size = (1280, 720);
    let options = GpuOptions {
        vsync: false,
        sample_count: 1,
        low_power: false,
    };
    let mut gpu = match Gpu::headless(size.0, size.1, options) {
        Ok(g) => g,
        Err(RenderError::NoAdapter) => {
            eprintln!("SKIP: no wgpu adapter available on this machine");
            return;
        }
        Err(e) => panic!("headless context creation failed: {e}"),
    };
    let mut menu = Menu::new(&rm, size);
    let (_, mut frame) = menu.settle(0, 1000);
    // The glass without any text on it.
    for element in &mut frame.elements {
        element.at = 0;
    }
    let panes: Vec<_> = frame
        .elements
        .iter()
        .filter(|e| e.kind == GlassKind::Panel)
        .map(|e| (e.rect, e.radius))
        .collect();
    // What lies on the panes: rows and buttons, switches and sliders. The wheel's lit slice counts
    // as a part of its pane.
    let pieces: Vec<_> = frame
        .elements
        .iter()
        .filter(|e| e.kind != GlassKind::Panel && e.slice.is_none())
        .map(|e| (e.kind, e.rect))
        .collect();
    assert_eq!(panes.len(), 5);
    let mut unreadable = Vec::new();
    for scene in scenes() {
        let px = render(
            &mut gpu,
            &rm,
            &mut menu,
            &scene,
            DrawList::new(),
            frame.clone(),
        );
        let at = |x: f32, y: f32| {
            let i = ((y as u32 * size.0 + x as u32) * 4) as usize;
            [0, 1, 2].map(|k| UNDER_TEXT * f32::from(px[i + k]) / 255.0)
        };
        let (mut plain, mut lit) = (Vec::new(), Vec::new());
        for (rect, radius) in &panes {
            // Text stays clear of the bevel; the round wheel and the pill's ends are left out.
            let inner = rect.inset(16.0);
            for x in (0..inner.w as u32).step_by(3).map(|x| inner.x + x as f32) {
                for y in (0..inner.h as u32).step_by(3).map(|y| inner.y + y as f32) {
                    let c = rect.center();
                    let round = rect.w == rect.h && (x - c.0).hypot(y - c.1) > radius - 16.0;
                    if !round && !pieces.iter().any(|(_, r)| r.inset(-3.0).contains(x, y)) {
                        plain.push(at(x, y));
                    }
                }
            }
        }
        for (_, rect) in pieces.iter().filter(|(kind, _)| *kind == GlassKind::Raised) {
            // The text is in the middle of a row or a button, never at its edges.
            let inner = rect.inset(rect.h * 0.25);
            for x in (0..inner.w as u32).step_by(2).map(|x| inner.x + x as f32) {
                for y in (0..inner.h as u32).step_by(2).map(|y| inner.y + y as f32) {
                    lit.push(at(x, y));
                }
            }
        }
        for (place, samples, opacity, wanted) in [
            ("the pane", &plain, 1.0, 3.8),
            ("the pane", &plain, 0.76, 3.0),
            ("a lit piece", &lit, 1.0, 3.2),
        ] {
            assert!(samples.len() > 500, "{} samples", samples.len());
            let mut ratios: Vec<f32> = samples.iter().map(|&c| contrast(c, opacity)).collect();
            ratios.sort_by(f32::total_cmp);
            let low = ratios[ratios.len() / 50];
            let middle = ratios[ratios.len() / 2];
            eprintln!(
                "{}: text at {opacity} on {place}: 2% below {low:.2}, middle {middle:.2}",
                scene.name
            );
            if low < wanted || middle < 4.5 {
                unreadable.push(format!("{}, {opacity} on {place}: {low:.2}", scene.name));
            }
        }
    }
    assert!(unreadable.is_empty(), "{unreadable:#?}");
}

/// The game behind the glass is soft shapes and colours, never the blocks' own pixels: over a floor
/// of noisy squares, neighbouring pixels of a pane are nearly equal. Grass still looks green and a
/// sky blue through it.
#[test]
fn the_glass_hides_the_games_pixels_not_its_colors() {
    let Some(rm) = jar_assets() else {
        eprintln!("SKIP: no vanilla jar (set MC_JARS_DIR)");
        return;
    };
    let size = (1920, 1080);
    let options = GpuOptions {
        vsync: false,
        sample_count: 1,
        low_power: false,
    };
    let mut gpu = match Gpu::headless(size.0, size.1, options) {
        Ok(g) => g,
        Err(RenderError::NoAdapter) => {
            eprintln!("SKIP: no wgpu adapter available on this machine");
            return;
        }
        Err(e) => panic!("headless context creation failed: {e}"),
    };
    let mut menu = Menu::new(&rm, size);
    let (_, mut frame) = menu.settle(0, 1000);
    frame.elements.retain(|e| e.kind == GlassKind::Panel);
    for element in &mut frame.elements {
        element.at = 0;
    }
    let details = frame.elements.last().expect("the settings window").rect;
    let day = &drawn_scenes()[0];
    let px = render(&mut gpu, &rm, &mut menu, day, DrawList::new(), frame);
    let at = |x: u32, y: u32| {
        let i = ((y * size.0 + x) * 4) as usize;
        [0, 1, 2].map(|k| i32::from(px[i + k]))
    };
    // The largest step between neighbours along a row of pixels.
    let step = |x0: u32, x1: u32, y: u32| {
        (x0..x1)
            .map(|x| (at(x + 1, y)[1] - at(x, y)[1]).abs())
            .max()
            .unwrap()
    };
    let (left, right) = (details.x as u32 + 40, details.right() as u32 - 40);
    // The floor starts at 600 of 1080.
    let (inside, outside) = (step(left, right, 800), step(4, 150, 800));
    assert!(outside >= 10, "the scene has pixels to hide: {outside}");
    assert!(inside <= 3, "pixels show through the glass: {inside}");
    let grass = at((left + right) / 2, 800);
    assert!(grass[1] > grass[0] + 6, "the floor is green: {grass:?}");
    let sky = at((left + right) / 2, 400);
    assert!(sky[2] > sky[0] + 30, "the sky is blue: {sky:?}");
}
