//! "Color scores by health" (the `tab_list` and `nametags` mods), rendered with the jar's font
//! and read back. Off, the list's scores are vanilla's yellow and the line under a name is
//! white; on, each score takes the color for its share of the max health
//! (`modvisual::health_color_code`): dark green above it, then green, yellow, gold and red by
//! quarters.
//!
//! `MC_HEALTH_COLORS_PNG_DIR=<dir>` also writes the frames there (`tab-off.png`, `tab-on.png`,
//! `nametags-off.png`, `nametags-on.png`) for a look.
//! Skips (loudly) without a wgpu adapter or the jar; set `MC_JARS_DIR`.

use std::path::{Path, PathBuf};

use glam::Vec3;
use mc_assets::{ResourceManager, ZipResourcePack};
use mc_render::entity::{Nameplate, NameplatePhase};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, PhaseOrder, RenderError};
use mc_ui::font::{FontData, FontRenderer};
use mc_ui::modvisual::health_color_code;
use mc_ui::nameplate::{self, NameplateRequest};
use mc_ui::screen_stack::ScreenCtx;
use mc_ui::screens::tab_list::{
    sort_rows, TabListOverlay, TabListStyle, TabObjective, TabRenderType, TabRow,
};
use mc_ui::widget::{DrawList, ScaledResolution, UiPhase};

/// The list's frame: the smallest that vanilla's normal GUI scale (2) keeps at 2, 320 x 240
/// GUI pixels.
const TAB: (u32, u32) = (640, 480);
const SCALE: i32 = 2;
/// The labels' frame.
const TAGS: (u32, u32) = (480, 200);

const DARK_GREEN: [u8; 3] = [0x00, 0xAA, 0x00];
const GREEN: [u8; 3] = [0x55, 0xFF, 0x55];
const YELLOW: [u8; 3] = [0xFF, 0xFF, 0x55];
const GOLD: [u8; 3] = [0xFF, 0xAA, 0x00];
const RED: [u8; 3] = [0xFF, 0x55, 0x55];
const WHITE: [u8; 3] = [0xFF, 0xFF, 0xFF];

fn gpu((w, h): (u32, u32)) -> Option<Gpu> {
    match Gpu::headless(
        w,
        h,
        GpuOptions {
            vsync: false,
            sample_count: 1,
            low_power: false,
        },
    ) {
        Ok(gpu) => Some(gpu),
        Err(RenderError::NoAdapter) => {
            eprintln!("SKIP: no wgpu adapter available on this machine");
            None
        }
        Err(error) => panic!("headless context creation failed: {error}"),
    }
}

fn resources() -> Option<ResourceManager> {
    let dir = match std::env::var("MC_JARS_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(_) => Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)?
            .join("MCP-919-main")
            .join("jars"),
    };
    let jar = dir.join("versions").join("1.8.9").join("1.8.9.jar");
    let mut rm = ResourceManager::new();
    rm.push_pack(Box::new(ZipResourcePack::open(&jar).ok()?));
    Some(rm)
}

fn save(px: &[u8], (w, h): (u32, u32), name: &str) {
    let Some(dir) = std::env::var_os("MC_HEALTH_COLORS_PNG_DIR") else {
        return;
    };
    let dir = Path::new(&dir);
    std::fs::create_dir_all(dir).expect("the PNG folder");
    let image = image::RgbaImage::from_raw(w, h, px.to_vec()).expect("frame size");
    let path = dir.join(format!("{name}.png"));
    image.save(&path).expect("write the PNG");
    eprintln!("saved {}", path.display());
}

/// How many pixels of a `w` x `h` frame in rows `y0..y1` and columns `x0..x1` are exactly
/// `color`.
fn count(
    px: &[u8],
    (w, h): (u32, u32),
    (x0, x1): (u32, u32),
    (y0, y1): (u32, u32),
    color: [u8; 3],
) -> usize {
    (y0..y1.min(h))
        .flat_map(|y| (x0..x1.min(w)).map(move |x| ((y * w + x) * 4) as usize))
        .filter(|&i| px[i..i + 3] == color)
        .count()
}

/// Players named in health order, with their health scores: one per color band at 20 max.
const PLAYERS: [(&str, i32); 5] = [
    ("Ava", 24),
    ("Ben", 19),
    ("Cleo", 13),
    ("Dan", 8),
    ("Eli", 3),
];

/// The 1.8.9 list with a `health` objective in the list slot, drawn with `style`.
fn render_tab(
    gpu: &mut Gpu,
    rm: &ResourceManager,
    font: &mut FontRenderer,
    style: TabListStyle,
) -> Vec<u8> {
    let resolution = ScaledResolution::new(TAB.0, TAB.1, SCALE, false);
    let ctx = ScreenCtx::new(resolution, 0.0);
    assert_eq!((ctx.width, ctx.height), (320, 240), "the GUI scale is 2");
    let mut rows: Vec<TabRow> = PLAYERS
        .iter()
        .map(|&(name, score)| {
            let mut row = TabRow::new(name, 40);
            row.score = Some(score);
            row
        })
        .collect();
    sort_rows(&mut rows);
    let objective = TabObjective {
        display_name: "health".into(),
        render_type: TabRenderType::Integer,
    };
    let mut overlay = TabListOverlay::new();
    overlay.style = style;
    // What the client hands over every frame: your own max health.
    overlay.set_max_health(20.0);
    let mut d = DrawList::new();
    d.rect(0, 0, ctx.width, ctx.height, 0xFF64_7896);
    overlay.draw(
        &mut d,
        font,
        ctx.width,
        &rows,
        None,
        None,
        Some(&objective),
        false,
    );
    let mut phase = UiPhase::new(gpu, TAB.0, TAB.1, SCALE, false);
    let missing = phase.renderer.ensure_list_textures(gpu, rm, &d);
    assert!(missing.is_empty(), "textures did not load: {missing:?}");
    phase.set_resolution(resolution);
    phase.submit(d);
    let mut phases = PhaseList::new();
    phases.clear_color = wgpu::Color::BLACK;
    phases.insert(PhaseOrder::UI, Box::new(phase));
    let frame = gpu.acquire().expect("acquire offscreen frame");
    phases.render(gpu, frame.view(), &Camera::default(), 0.0);
    gpu.read_pixels().expect("readback")
}

/// java: `GuiPlayerTabOverlay.drawScoreboardValues` writes an integer score as
/// `EnumChatFormatting.YELLOW + "" + i`. On, the digits take the band's color instead; the
/// names stay white.
#[test]
fn the_tab_lists_scores_take_the_health_colors_only_while_on() {
    let Some(mut gpu) = gpu(TAB) else { return };
    let Some(rm) = resources() else {
        eprintln!("SKIP: 1.8.9.jar not found; set MC_JARS_DIR");
        return;
    };
    let mut font = FontRenderer::load(&rm, false, false).expect("the jar's font");
    let off = render_tab(&mut gpu, &rm, &mut font, TabListStyle::VANILLA);
    save(&off, TAB, "tab-off");
    let on = render_tab(
        &mut gpu,
        &rm,
        &mut font,
        TabListStyle {
            health_colors: true,
            ..TabListStyle::VANILLA
        },
    );
    save(&on, TAB, "tab-on");

    // java: one column `i + j + 13` wide (widest name, widest " <score>", the ping icon and its
    // gaps), centred; the ping bars are its last 11 pixels and are left out of the counts.
    let name_width = PLAYERS
        .iter()
        .map(|(name, _)| font.string_width(name))
        .max()
        .unwrap();
    let score_width = PLAYERS
        .iter()
        .map(|(_, score)| font.string_width(&format!(" {score}")))
        .max()
        .unwrap();
    let column_width = name_width + score_width + 13;
    let left = (TAB.0 as i32 / SCALE) / 2 - column_width / 2;
    let columns = (
        (left * SCALE) as u32,
        ((left + column_width - 11) * SCALE) as u32,
    );

    let bands = [DARK_GREEN, GREEN, YELLOW, GOLD, RED];
    // No header: the rows start at GUI y 10 and are 9 apart.
    for (index, ((name, score), color)) in PLAYERS.iter().zip(bands).enumerate() {
        let top = (10 + 9 * index as u32) * SCALE as u32;
        let row = (top, top + 8 * SCALE as u32);
        assert!(
            count(&off, TAB, columns, row, YELLOW) > 8,
            "off: {name}'s {score} is vanilla's yellow"
        );
        assert!(
            count(&on, TAB, columns, row, color) > 8,
            "on: {name}'s {score} is {color:?}"
        );
        assert!(
            count(&on, TAB, columns, row, WHITE) > 8,
            "on: {name}'s name stays white"
        );
        for other in bands.iter().filter(|&&other| other != color) {
            assert_eq!(
                count(&on, TAB, columns, row, *other),
                0,
                "on: {name}'s row has no {other:?}"
            );
        }
        if color != YELLOW {
            assert_eq!(
                count(&off, TAB, columns, row, color),
                0,
                "off: no {color:?} in {name}'s row"
            );
        }
    }
}

fn vanilla_font(rm: &ResourceManager) -> Option<FontRenderer> {
    match FontData::load(rm) {
        Ok(data) => Some(FontRenderer::new(data, false, false)),
        Err(error) => {
            eprintln!("SKIP: vanilla font unavailable: {error}");
            None
        }
    }
}

/// Labels for three players side by side, each with a below-name line from `line(points)`.
fn render_nametags(
    gpu: &mut Gpu,
    font: &mut FontRenderer,
    line: impl Fn(i32) -> String,
) -> Vec<u8> {
    let mut cam = Camera::default();
    cam.set_viewport(TAGS.0, TAGS.1);
    cam.update();
    // One label pixel is three framebuffer pixels at this distance (see `nameplate_3d.rs`).
    let distance =
        cam.proj.x_axis.x * TAGS.0 as f32 * mc_render::entity::nameplate::NAMEPLATE_SCALE / 6.0;
    let mut phase = NameplatePhase::new(gpu);
    nameplate::upload_ascii_font(&mut phase, gpu, font.data());
    phase.begin();
    for (index, (name, points)) in [("Ava", 19), ("Ben", 12), ("Cleo", 4)]
        .into_iter()
        .enumerate()
    {
        let plate = Nameplate {
            text: name.to_owned(),
            // Left to right in the frame: this camera has +x on its left.
            rel: Vec3::new((1.0 - index as f32) * 1.1, -0.6, distance),
            height: 0.0,
            child: false,
            sneaking: false,
        };
        let score = line(points);
        nameplate::build(
            font,
            &NameplateRequest {
                plate: &plate,
                view_yaw: cam.yaw,
                view_pitch: cam.pitch,
                distance_sq: 25.0,
                score: Some(&score),
            },
        )
        .expect("a label five blocks away is in range")
        .submit(&mut phase);
    }
    phase.finish(gpu);
    let mut phases = PhaseList::new();
    phases.clear_color = wgpu::Color {
        r: 0.39,
        g: 0.47,
        b: 0.59,
        a: 1.0,
    };
    phases.insert(PhaseOrder::UI, Box::new(phase));
    let frame = gpu.acquire().expect("acquire offscreen frame");
    phases.render(gpu, frame.view(), &cam, 0.0);
    frame.present(&gpu.queue);
    gpu.read_pixels().expect("read back")
}

/// java: `RenderPlayer.renderOffsetLivingLabel` draws `points + " " + displayName` in the
/// label's white. On, the client puts the band's code in front of the points and `§r` after
/// them (`Scoreboard::below_name_line_colored`), so only the points change color.
#[test]
fn the_line_under_a_name_takes_the_health_color_only_while_on() {
    let Some(mut gpu) = gpu(TAGS) else { return };
    let Some(rm) = resources() else {
        eprintln!("SKIP: 1.8.9.jar not found; set MC_JARS_DIR");
        return;
    };
    let Some(mut font) = vanilla_font(&rm) else {
        return;
    };
    let off = render_nametags(&mut gpu, &mut font, |points| format!("{points} HP"));
    save(&off, TAGS, "nametags-off");
    let on = render_nametags(&mut gpu, &mut font, |points| {
        format!("{}{points}\u{a7}r HP", health_color_code(points, 20.0))
    });
    save(&on, TAGS, "nametags-on");
    // The same lines without the reset, for comparison: the code would color the objective's
    // name too.
    let whole = render_nametags(&mut gpu, &mut font, |points| {
        format!("{}{points} HP", health_color_code(points, 20.0))
    });

    let (w, h) = TAGS;
    for color in [GREEN, YELLOW, RED] {
        assert_eq!(
            count(&off, TAGS, (0, w), (0, h), color),
            0,
            "off: no {color:?}"
        );
    }
    // Left to right: 19, 12 and 4 of 20.
    let thirds = [(0, w / 3), (w / 3, 2 * w / 3), (2 * w / 3, w)];
    for (third, color) in thirds.into_iter().zip([GREEN, YELLOW, RED]) {
        let colored = count(&on, TAGS, third, (0, h), color);
        let white = count(&on, TAGS, third, (0, h), WHITE);
        assert!(colored > 20, "on: {color:?} in {third:?}");
        assert!(white > 20, "on: the name above stays white in {third:?}");
        // The same glyphs as off, each white or in the band's color.
        assert_eq!(
            colored + white,
            count(&off, TAGS, third, (0, h), WHITE),
            "on: the same glyphs as off in {third:?}"
        );
        // Only the points: the objective's name after them stays white.
        assert!(
            colored < count(&whole, TAGS, third, (0, h), color),
            "on: the objective's name is not {color:?} in {third:?}"
        );
    }
}
