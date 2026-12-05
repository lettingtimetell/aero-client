//! The 1.7.10 player list with the `tab_list` mod's latency numbers, rendered with the jar's
//! font and read back. java17's cells have a fixed width and keep the score 5 pixels before the
//! 10-pixel ping icon; the numbers are wider than the icon, so in every cell the name and the
//! score must end before its number starts, and the number must stay on the cell's plate.
//!
//! `MC_V5_HUD_PNG_DIR=<dir>` also writes the frames there (`tab-1.7.10-numbers-*.png`) for a
//! look.
//! Skips (loudly) without a wgpu adapter or the jar; set `MC_JARS_DIR`.

use std::path::{Path, PathBuf};

use mc_assets::{ResourceManager, ZipResourcePack};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, PhaseOrder, RenderError};
use mc_ui::font::FontRenderer;
use mc_ui::screen_stack::ScreenCtx;
use mc_ui::screens::tab_list::{TabCellV5, TabGridV5, TabListOverlay, TabListStyle, TabPing};
use mc_ui::widget::{DrawList, ScaledResolution, UiPhase};

const W: u32 = 854;
const H: u32 = 480;
const SCALE: i32 = 2;
/// The scaled screen: 427 x 240.
const GUI_W: i32 = 427;

/// `§e`, the score.
const YELLOW: [u8; 3] = [0xFF, 0xFF, 0x55];
/// A latency from 300 to 599 ms; no name or score here is drawn in it.
const GOLD: [u8; 3] = [0xFF, 0xAA, 0x00];

fn gpu() -> Option<Gpu> {
    match Gpu::headless(
        W,
        H,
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

fn save(px: &[u8], name: &str) {
    let Some(dir) = std::env::var_os("MC_V5_HUD_PNG_DIR") else {
        return;
    };
    let dir = Path::new(&dir);
    std::fs::create_dir_all(dir).expect("the PNG folder");
    let image = image::RgbaImage::from_raw(W, H, px.to_vec()).expect("frame size");
    let path = dir.join(format!("{name}.png"));
    image.save(&path).expect("write the PNG");
    eprintln!("saved {}", path.display());
}

/// The framebuffer columns in GUI rows `y..y + 8` and columns `x0..x1` drawn exactly `color`.
fn columns_in(px: &[u8], (x0, x1): (i32, i32), y: i32, color: [u8; 3]) -> Vec<u32> {
    let (x0, x1) = ((x0 * SCALE) as u32, (x1 * SCALE) as u32);
    let (y0, y1) = ((y * SCALE) as u32, ((y + 8) * SCALE) as u32);
    (y0..y1)
        .flat_map(|fy| (x0..x1).map(move |fx| (fx, fy)))
        .filter(|&(fx, fy)| {
            let i = ((fy * W + fx) * 4) as usize;
            px[i..i + 3] == color
        })
        .map(|(fx, _)| fx)
        .collect()
}

const WHITE: [u8; 3] = [0xFF, 0xFF, 0xFF];

/// Players in the order the server listed them: name, the name's color, latency (all 300-599
/// ms: gold) and the list objective's points. The last name is too long for a 100-pixel cell.
const PLAYERS: [(&str, [u8; 3], i32, i32); 7] = [
    ("Zed", WHITE, 345, 3),
    ("\u{a7}cRedTeam", [0xFF, 0x55, 0x55], 420, 12),
    ("Alex", WHITE, 512, 0),
    ("\u{a7}9Blue_Knight", [0x55, 0x55, 0xFF], 599, 20),
    ("Noor", WHITE, 333, 7),
    ("Steve", WHITE, 456, 15),
    ("\u{a7}aLongestNameHere", [0x55, 0xFF, 0x55], 377, 9),
];

#[test]
fn latency_numbers_never_cover_a_1_7_10_score() {
    let Some(mut gpu) = gpu() else { return };
    let Some(rm) = resources() else {
        eprintln!("SKIP: 1.8.9.jar not found; set MC_JARS_DIR");
        return;
    };
    let mut font = FontRenderer::load(&rm, false, false).expect("the jar's font");
    for max_players in [20u8, 60] {
        let grid = TabGridV5::for_max_players(max_players);
        let mut overlay = TabListOverlay::default();
        overlay.style = TabListStyle {
            ping: TabPing::Numbers,
            ..TabListStyle::VANILLA
        };
        // What the client builds: the score only with java17's room after the name.
        overlay.refresh_v5((1, 1, max_players), || {
            PLAYERS
                .iter()
                .map(|&(name, _, ping_ms, points)| TabCellV5 {
                    name: name.to_owned(),
                    score: grid
                        .has_score_room(font.string_width(name))
                        .then(|| format!("\u{a7}e{points}")),
                    ping_ms,
                })
                .collect()
        });
        let resolution = ScaledResolution::new(W, H, SCALE, false);
        let ctx = ScreenCtx::new(resolution, 0.0);
        let mut d = DrawList::new();
        d.rect(0, 0, ctx.width, ctx.height, 0xFF64_7896);
        overlay.draw_v5(&mut d, &mut font, ctx.width, max_players);
        let mut phase = UiPhase::new(&gpu, W, H, SCALE, false);
        let missing = phase.renderer.ensure_list_textures(&gpu, &rm, &d);
        assert!(missing.is_empty(), "textures did not load: {missing:?}");
        phase.set_resolution(resolution);
        phase.submit(d);
        let mut phases = PhaseList::new();
        phases.clear_color = wgpu::Color::BLACK;
        phases.insert(PhaseOrder::UI, Box::new(phase));
        let frame = gpu.acquire().expect("acquire offscreen frame");
        phases.render(&gpu, frame.view(), &Camera::default(), 0.0);
        let px = gpu.read_pixels().expect("readback");
        save(&px, &format!("tab-1.7.10-numbers-max{max_players}"));

        let left = (GUI_W - grid.columns * grid.column_width) / 2;
        let mut scored = 0;
        for (index, (name, name_color, ..)) in PLAYERS.iter().enumerate() {
            let index = index as i32;
            let x = left + index % grid.columns * grid.column_width;
            let y = 10 + index / grid.columns * 9;
            // The cell's plate: `x .. x + width - 1`.
            let cell = (x, x + grid.column_width - 1);
            let latency = columns_in(&px, cell, y, GOLD);
            let score = columns_in(&px, cell, y, YELLOW);
            let first_latency = *latency.iter().min().expect("the latency is drawn");
            assert!(
                *latency.iter().max().unwrap() < ((x + grid.column_width - 1) * SCALE) as u32,
                "max {max_players}, {name}: the latency stays on the plate"
            );
            let last_name = *columns_in(&px, cell, y, *name_color)
                .iter()
                .max()
                .expect("the name is drawn");
            assert!(
                last_name < first_latency,
                "max {max_players}, {name}: the name ends at {last_name}, its latency starts at \
                 {first_latency}"
            );
            if let Some(&last_score) = score.iter().max() {
                scored += 1;
                assert!(
                    last_score < first_latency,
                    "max {max_players}, {name}: the score ends at {last_score}, its latency \
                     starts at {first_latency}"
                );
            }
        }
        assert!(scored >= 4, "max {max_players}: only {scored} scores drawn");
    }
}
