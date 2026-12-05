//! The 1.7.10 player list with the `tab_list` mod's latency numbers, rendered with the jar's
//! font and read back. java17's cells have a fixed width and keep the score 5 pixels before the
//! 10-pixel ping icon; the numbers are wider than the icon, so in every cell the name and the
//! score must end before its number starts, a score pushed left must start clear of its name,
//! and the number must stay on the cell's plate.
//!
//! `MC_V5_HUD_PNG_DIR=<dir>` also writes the frames there (`tab-1.7.10-numbers-*.png`) for a
//! look.
//! Skips (loudly) without a wgpu adapter or the jar; set `MC_JARS_DIR`.

use std::path::{Path, PathBuf};

use mc_assets::{ResourceManager, ZipResourcePack};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, PhaseOrder, RenderError};
use mc_ui::font::FontRenderer;
use mc_ui::screen_stack::ScreenCtx;
use mc_ui::screens::tab_list::{
    ping_number_color, TabCellV5, TabGridV5, TabListOverlay, TabListStyle, TabPing,
};
use mc_ui::widget::{DrawList, ScaledResolution, UiPhase};

const W: u32 = 854;
const H: u32 = 480;
const SCALE: i32 = 2;
/// The scaled screen: 427 x 240.
const GUI_W: i32 = 427;

/// `§e`, the score.
const YELLOW: [u8; 3] = [0xFF, 0xFF, 0x55];

/// The color a latency is written in: gold from 300 to 599 ms, dark red from a second. No name
/// or score here is drawn in either.
fn latency_color(ping_ms: i32) -> [u8; 3] {
    let [_, r, g, b] = ping_number_color(ping_ms).to_be_bytes();
    [r, g, b]
}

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
/// ms) and the list objective's points. The last name is too long for a 100-pixel cell.
const PLAYERS: [(&str, [u8; 3], i32, i32); 7] = [
    ("Zed", WHITE, 345, 3),
    ("\u{a7}cRedTeam", [0xFF, 0x55, 0x55], 420, 12),
    ("Alex", WHITE, 512, 0),
    ("\u{a7}9Blue_Knight", [0x55, 0x55, 0xFF], 599, 20),
    ("Noor", WHITE, 333, 7),
    ("Steve", WHITE, 456, 15),
    ("\u{a7}aLongestNameHere", [0x55, 0xFF, 0x55], 377, 9),
];

/// A player on a bad connection: a five-digit latency, the widest a 1.7.10 server can send (its
/// player list packet carries a `short`).
const LAGGING: (&str, [u8; 3], i32, i32) = ("Lagger", WHITE, 32_767, 5);

#[test]
fn latency_numbers_never_cover_a_1_7_10_score() {
    let Some(mut gpu) = gpu() else { return };
    let Some(rm) = resources() else {
        eprintln!("SKIP: 1.8.9.jar not found; set MC_JARS_DIR");
        return;
    };
    let mut font = FontRenderer::load(&rm, false, false).expect("the jar's font");
    // The slots, whether the lagging player is listed, and how many scores show. The widest
    // number pushes every score left, and a pushed score needs java17's room after its name
    // and must start 2 pixels past it, so fewer show in narrower cells: at 60 slots
    // `Blue_Knight`'s would touch its name, and the five-digit number leaves none at 100.
    let scenes = [
        (20u8, false, 7),
        (60, false, 5),
        (80, false, 4),
        (100, false, 1),
        (20, true, 8),
        (60, true, 6),
        (80, true, 3),
        (100, true, 0),
    ];
    for (max_players, lagging, scores) in scenes {
        let players: Vec<_> = PLAYERS
            .iter()
            .copied()
            .chain(lagging.then_some(LAGGING))
            .collect();
        let scene = format!(
            "max {max_players}{}",
            if lagging { ", lagging" } else { "" }
        );
        let grid = TabGridV5::for_max_players(max_players);
        let mut overlay = TabListOverlay::default();
        overlay.style = TabListStyle {
            ping: TabPing::Numbers,
            ..TabListStyle::VANILLA
        };
        // What the client builds: the score only with java17's room after the name.
        overlay.refresh_v5((1, 1, max_players), || {
            players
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
        let lagging_suffix = if lagging { "-lagging" } else { "" };
        save(
            &px,
            &format!("tab-1.7.10-numbers-max{max_players}{lagging_suffix}"),
        );

        let left = (GUI_W - grid.columns * grid.column_width) / 2;
        // The GUI pixel a framebuffer column belongs to.
        let gui = |column: u32| column as i32 / SCALE;
        let mut scored = Vec::new();
        for (index, &(name, name_color, ping_ms, _)) in players.iter().enumerate() {
            let index = index as i32;
            let x = left + index % grid.columns * grid.column_width;
            let y = 10 + index / grid.columns * 9;
            // The cell's plate: `x .. x + width - 1`.
            let cell = (x, x + grid.column_width - 1);
            let latency = columns_in(&px, cell, y, latency_color(ping_ms));
            let score = columns_in(&px, cell, y, YELLOW);
            let first_latency = *latency.iter().min().expect("the latency is drawn");
            assert!(
                *latency.iter().max().unwrap() < ((x + grid.column_width - 1) * SCALE) as u32,
                "{scene}, {name}: the latency stays on the plate"
            );
            let last_name = *columns_in(&px, cell, y, name_color)
                .iter()
                .max()
                .expect("the name is drawn");
            // After a name's last pixel come its shadow's and then at least 2 clear ones.
            assert!(
                gui(first_latency) - gui(last_name) > 3,
                "{scene}, {name}: the name ends at {}, its latency starts at {}",
                gui(last_name),
                gui(first_latency)
            );
            if let (Some(&first_score), Some(&last_score)) =
                (score.iter().min(), score.iter().max())
            {
                scored.push(name);
                assert!(
                    last_score < first_latency,
                    "{scene}, {name}: the score ends at {last_score}, its latency starts at \
                     {first_latency}"
                );
                assert!(
                    gui(first_score) - gui(last_name) > 3,
                    "{scene}, {name}: the name ends at {}, its score starts at {}",
                    gui(last_name),
                    gui(first_score)
                );
            }
        }
        assert_eq!(scored.len(), scores, "{scene}: scores drawn for {scored:?}");
    }
}
