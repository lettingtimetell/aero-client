//! The GUI on monitors that are not 1080 lines high.
//!
//! Aero's GUI scale follows the monitor: what a 1920x1080 screen shows at Small, Normal, Large or
//! Extra Large is what every other 16:9 screen shows at the same setting, magnified. These tests
//! draw real screens through the real `UI 800` phase on a headless device and read them back.
//!
//! Skips (loudly) when there is no wgpu adapter or the vanilla jar is absent (`MC_JARS_DIR`).
//! With `MC_GUI_SCALE_PNG_DIR=<dir>` every picture is also written there.

use std::ops::Range;
use std::path::{Path, PathBuf};

use mc_assets::{bake_all, install, Language, ResourceLocation, ResourceManager, ZipResourcePack};
use mc_mods::{HudAnchor, HudPlacement, ModSettings};
use mc_nbt::{Nbt, NbtCompound};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, PhaseOrder, RenderError};
use mc_ui::font::component::ChatComponent;
use mc_ui::font::FontRenderer;
use mc_ui::modhud::{HudCtx, HudData, HudKeys, ModHud};
use mc_ui::screen_stack::{Screen, ScreenCtx};
use mc_ui::screens::chat::{ChatLayout, ChatLog, ChatScreen};
use mc_ui::screens::container::stack_ext::ItemStack;
use mc_ui::screens::container::{ContainerScreen, CreativeScreen};
use mc_ui::screens::debug::{DebugInfo, DebugOverlay};
use mc_ui::screens::hud::{Hud, PlayerHud, Sidebar};
use mc_ui::screens::menu::MainMenuScreen;
use mc_ui::screens::multiplayer::server_data::ServerList;
use mc_ui::screens::multiplayer::{MultiplayerScreen, ServerEntry};
use mc_ui::screens::options::controls::ControlsScreen;
use mc_ui::screens::options::{OptionListScreen, OptionsScreen};
use mc_ui::screens::pause::PauseScreen;
use mc_ui::screens::stats::{AchievementGrid, AchievementNode, AchievementsScreen};
use mc_ui::screens::tab_list::{TabListOverlay, TabRow};
use mc_ui::widget::{DrawList, ScaledResolution, Transform, UiDepth, UiPhase, UiTexture};

fn gpu(width: u32, height: u32) -> Option<Gpu> {
    match Gpu::headless(
        width,
        height,
        GpuOptions {
            vsync: false,
            sample_count: 1,
            low_power: false,
        },
    ) {
        Ok(g) => Some(g),
        Err(RenderError::NoAdapter) => {
            eprintln!("SKIP: no wgpu adapter available on this machine");
            None
        }
        Err(e) => panic!("headless context creation failed: {e}"),
    }
}

fn jars_dir() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("MC_JARS_DIR") {
        let p = PathBuf::from(dir);
        return p.is_dir().then_some(p);
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3)?;
    let p = root.join("MCP-919-main").join("jars");
    p.is_dir().then_some(p)
}

fn resources() -> Option<ResourceManager> {
    let jar = jars_dir()?.join("versions").join("1.8.9").join("1.8.9.jar");
    if !jar.is_file() {
        eprintln!("SKIP: 1.8.9.jar not found; set MC_JARS_DIR to the jars/ directory");
        return None;
    }
    let mut rm = ResourceManager::new();
    rm.push_pack(Box::new(ZipResourcePack::open(&jar).ok()?));
    Some(rm)
}

/// One frame of `phase` over black, read back as RGBA rows.
fn show(gpu: &mut Gpu, phase: UiPhase) -> Vec<u8> {
    let mut phases = PhaseList::new();
    phases.clear_color = wgpu::Color::BLACK;
    phases.insert(PhaseOrder::UI, Box::new(phase));
    let target = gpu.acquire().expect("acquire offscreen frame");
    phases.render(gpu, target.view(), &Camera::default(), 0.0);
    gpu.read_pixels().expect("readback")
}

/// Everything a scene needs: the device, the jar's art, the baked item atlas and the font.
struct Rig {
    gpu: Gpu,
    rm: ResourceManager,
    atlas: mc_assets::Atlas,
    font: FontRenderer,
    lang: Language,
    /// Draw as a frame that mixes whole and fractional scales.
    mixed: bool,
}

fn atlas_key() -> UiTexture {
    UiTexture::Resource(ResourceLocation::minecraft("mc-ui/gui-scale-atlas"))
}

impl Rig {
    fn new() -> Option<Self> {
        let rm = resources()?;
        let gpu = gpu(64, 64)?;
        let (baked, _report) = bake_all(&rm, 4096).expect("bake_all against the real jar");
        let atlas = baked.atlas.clone();
        install(baked);
        mc_render::entity::item::pin_item_glint_clock(Some(4_321));
        let font = FontRenderer::load(&rm, false, false).expect("font");
        let lang = Language::load(&rm, &["en_US"]);
        Some(Self {
            gpu,
            rm,
            atlas,
            font,
            lang,
            mixed: false,
        })
    }

    /// `list` drawn by the UI phase at `res`.
    fn render(&mut self, res: ScaledResolution, list: DrawList) -> Vec<u8> {
        let (w, h) = res.display_size();
        let (w, h) = (w as u32, h as u32);
        self.gpu.resize(w, h);
        let mut phase = UiPhase::new(&self.gpu, w, h, 1, false);
        phase.renderer.upload(
            &self.gpu,
            atlas_key(),
            &self.atlas.texture,
            self.atlas.w,
            self.atlas.h,
        );
        let missing = phase
            .renderer
            .ensure_list_textures(&self.gpu, &self.rm, &list);
        assert!(missing.is_empty(), "textures did not load: {missing:?}");
        phase.set_resolution(res);
        phase.set_mixed_scales(self.mixed);
        phase.submit(list);
        show(&mut self.gpu, phase)
    }

    fn scene(&mut self, scene: Scene, res: ScaledResolution) -> Vec<u8> {
        let list = self.list(scene, res);
        self.render(res, list)
    }
}

fn png_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("MC_GUI_SCALE_PNG_DIR")?);
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

fn save_png(name: &str, frame: &[u8], width: u32, height: u32) {
    let Some(dir) = png_dir() else { return };
    let path = dir.join(name);
    image::save_buffer(&path, frame, width, height, image::ColorType::Rgba8)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
}

// ---------------------------------------------------------------------------------------------
// The scenes: real screens, the same at every resolution.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scene {
    /// The in-game HUD: hotbar with items, hearts, armour, food, XP, crosshair, boss bar, sidebar,
    /// closed chat, mod HUD elements.
    Hud,
    /// The survival inventory with items, a carried stack and the preview.
    Inventory,
    /// A chest with items in every row and a tooltip.
    Chest,
    /// The options menu over the dirt background.
    Options,
    /// The video settings list.
    Video,
    /// The open chat with typed text.
    ChatOpen,
    /// A tooltip alone, over a light background.
    Tooltip,
    /// The tab list.
    Tab,
    /// The vanilla title screen's widgets.
    Title,
    /// The server list.
    Servers,
    /// The pause menu.
    Pause,
    /// The F3 screen with its frame graph.
    Debug,
    /// The achievements map.
    Achievements,
    /// The controls list.
    Controls,
    /// The creative inventory.
    Creative,
}

impl Scene {
    const ALL: [Scene; 15] = [
        Scene::Hud,
        Scene::Inventory,
        Scene::Chest,
        Scene::Options,
        Scene::Video,
        Scene::ChatOpen,
        Scene::Tooltip,
        Scene::Tab,
        Scene::Title,
        Scene::Servers,
        Scene::Pause,
        Scene::Debug,
        Scene::Achievements,
        Scene::Controls,
        Scene::Creative,
    ];

    fn name(self) -> &'static str {
        match self {
            Scene::Hud => "hud",
            Scene::Inventory => "inventory",
            Scene::Chest => "chest",
            Scene::Options => "options",
            Scene::Video => "video",
            Scene::ChatOpen => "chat",
            Scene::Tooltip => "tooltip",
            Scene::Tab => "tab",
            Scene::Title => "title",
            Scene::Servers => "servers",
            Scene::Pause => "pause",
            Scene::Debug => "debug",
            Scene::Achievements => "achievements",
            Scene::Controls => "controls",
            Scene::Creative => "creative",
        }
    }
}

/// The four settings: `guiScale` and the name the menu shows.
const SETTINGS: [(i32, &str); 4] = [(1, "small"), (2, "normal"), (3, "large"), (0, "xl")];

fn stack(name: &str, count: i32, damage: i16, enchanted: bool) -> ItemStack {
    let id = mc_data::item_by_name(name).unwrap_or_else(|| panic!("{name} is a 1.8.9 item"));
    let nbt = enchanted.then(|| {
        let mut entry = NbtCompound::new();
        entry.insert("id", Nbt::Short(16));
        entry.insert("lvl", Nbt::Short(3));
        let mut root = NbtCompound::new();
        root.insert("ench", Nbt::list(vec![Nbt::Compound(entry)]));
        root
    });
    ItemStack {
        item_id: id.0 as i16,
        count,
        damage,
        nbt,
    }
}

/// A dim, varied backdrop so shadows and plates read as they do over a world. Bands are whole
/// GUI pixels, so the backdrop itself is the same picture at every magnification.
fn backdrop(d: &mut DrawList, w: i32, h: i32) {
    let bands = 12;
    for band in 0..bands {
        let b = band as u32;
        let shade = 0xFF00_0000u32 | ((30 + b * 9) << 16) | ((60 + b * 8) << 8) | (90 + b * 6);
        d.rect(0, band * h / bands, w, (band + 1) * h / bands, shade);
    }
    d.rect(0, h * 2 / 3, w, h, 0xFF2E_5A24);
}

fn chat_log(font: &FontRenderer, layout: &ChatLayout, lang: &Language, n: usize) -> ChatLog {
    let mut log = ChatLog::new();
    let samples = [
        "\u{a7}6[MVP\u{a7}c+\u{a7}6] Sky_Builder\u{a7}f: gg",
        "\u{a7}aYou have \u{a7}e5 \u{a7}aseconds to choose a kit!",
        "\u{a7}7Cages open in: \u{a7}c3 \u{a7}7seconds!",
        "\u{a7}eThe quick brown fox jumps over the lazy dog. gjpqy_",
        "\u{a7}b[VIP] \u{a7}bAlex\u{a7}f: anyone want to team? Qq Gg Jj Yy",
        "\u{a7}cYou were killed by Steve! \u{a7}7(\u{a7}c+0 coins\u{a7}7)",
        "\u{a7}d\u{a7}lMEGA \u{a7}r\u{a7}fSkyWars \u{a7}8- \u{a7}7\u{a7}oitalic \u{a7}nunderline",
    ];
    for i in 0..n {
        log.add_message(
            ChatComponent::text(samples[i % samples.len()]),
            0,
            1000,
            layout,
            font,
            lang,
            false,
        );
    }
    log
}

fn sidebar() -> Sidebar {
    Sidebar::from_scores(
        "\u{a7}e\u{a7}lSKYWARS",
        &[
            ("\u{a7}ewww.example.net".to_owned(), 1),
            (" ".to_owned(), 2),
            ("Mode: \u{a7}aNormal".to_owned(), 3),
            ("Map: \u{a7}aOnionring".to_owned(), 4),
            ("  ".to_owned(), 5),
            ("Kills: \u{a7}a3".to_owned(), 6),
            ("Players left: \u{a7}a7".to_owned(), 7),
            ("   ".to_owned(), 8),
            ("Next Event:".to_owned(), 9),
            ("\u{a7}aRefill 1:52".to_owned(), 10),
        ],
        str::to_owned,
    )
}

fn hotbar() -> [Option<ItemStack>; 9] {
    [
        Some(stack("diamond_sword", 1, 0, true)),
        Some(stack("bow", 1, 120, false)),
        Some(stack("fishing_rod", 1, 0, false)),
        Some(stack("ender_pearl", 16, 0, false)),
        Some(stack("stone", 64, 0, false)),
        Some(stack("golden_apple", 2, 0, false)),
        Some(stack("water_bucket", 1, 0, false)),
        Some(stack("wool", 12, 14, false)),
        None,
    ]
}

fn mod_hud(d: &mut DrawList, font: &mut FontRenderer, ctx: &ScreenCtx, pixel_scale: f32) {
    let mut settings = ModSettings::new();
    for (id, element, anchor, x, y, scale) in [
        ("fps", "fps", HudAnchor::TopLeft, 2.0, 2.0, 1.0),
        ("cps", "cps", HudAnchor::TopLeft, 2.0, 20.0, 1.0),
        (
            "coordinates",
            "coordinates",
            HudAnchor::TopLeft,
            2.0,
            40.0,
            1.0,
        ),
        (
            "keystrokes",
            "keystrokes",
            HudAnchor::TopLeft,
            2.0,
            90.0,
            1.0,
        ),
    ] {
        settings.set_enabled(id, true);
        let mut p = HudPlacement::new(anchor, x, y);
        p.scale = scale;
        settings.set_placement(id, element, p);
    }
    let mut hud = ModHud::new();
    hud.sync(&settings);
    let data = HudData {
        now_ms: 10_000,
        tick: 200,
        fps: 487,
        cps_left: 12,
        cps_right: 4,
        position: [128.7, 64.0, -301.2],
        keys: HudKeys {
            forward: true,
            attack: true,
            ..HudKeys::default()
        },
        ..HudData::default()
    };
    hud.draw(
        &HudCtx {
            data: &data,
            settings: &settings,
            screen: (ctx.width as f32, ctx.height as f32),
            pixel_scale,
            editing: false,
        },
        font,
        d,
    );
}

/// Physical pixels per GUI pixel of `res`.
fn pixel_scale(res: &ScaledResolution) -> f32 {
    let (w, _) = res.display_size();
    (f64::from(w) / res.scaled_width_f64()) as f32
}

/// A list as the live frame's (`Client::build_ui`).
fn new_list() -> DrawList {
    let mut d = DrawList::new();
    d.enable_solid_merging();
    d.enable_item_sliver_culling();
    d
}

fn draw_scene(
    scene: Scene,
    d: &mut DrawList,
    font: &mut FontRenderer,
    ctx: &ScreenCtx,
    lang: &Language,
) {
    let (w, h) = (ctx.width, ctx.height);
    match scene {
        Scene::Hud => {
            backdrop(d, w, h);
            let mut hud = Hud::new();
            hud.set_boss_status(150.0, 300.0, "\u{a7}dEnder Dragon", false);
            hud.set_record_playing("\u{a7}aAction bar: +12 coins", false);
            hud.held_item_name = "\u{a7}bDiamond Sword".to_owned();
            hud.highlight_ticks = 30;
            let state = PlayerHud {
                health: 13.0,
                absorption: 4.0,
                armor: 14,
                food: 15,
                experience: 0.6,
                experience_level: 27,
                selected_slot: 3,
                hotbar: hotbar(),
                ..PlayerHud::default()
            };
            hud.draw(d, font, Some(&atlas_key()), ctx, &state);
            hud.draw_scoreboard(d, font, ctx, &sidebar());
            mod_hud(d, font, ctx, pixel_scale(&ctx.resolution));
            let layout = ChatLayout::from_settings(&mc_render::GameSettings::default());
            let log = chat_log(font, &layout, lang, 8);
            log.draw(d, font, ctx, 1010, &layout, false);
        }
        Scene::Inventory | Scene::Chest => {
            backdrop(d, w, h);
            let mut screen = if scene == Scene::Inventory {
                ContainerScreen::player(0)
            } else {
                ContainerScreen::chest(1, 6, "Large Chest")
            };
            screen.atlas = atlas_key();
            screen.init(ctx);
            let items = [
                stack("diamond_helmet", 1, 0, true),
                stack("diamond_chestplate", 1, 0, false),
                stack("diamond_leggings", 1, 0, false),
                stack("diamond_boots", 1, 80, false),
                stack("diamond_sword", 1, 0, true),
                stack("bow", 1, 200, false),
                stack("stone", 64, 0, false),
                stack("wool", 48, 11, false),
                stack("chest", 3, 0, false),
                stack("golden_apple", 5, 1, false),
                stack("potion", 1, 16_421, false),
                stack("arrow", 64, 0, false),
                stack("ender_pearl", 16, 0, false),
                stack("planks", 32, 2, false),
                stack("glass", 20, 0, false),
                stack("torch", 64, 0, false),
            ];
            let slots = screen.container.slots().len();
            for slot in 0..slots {
                // The inventory's first five slots are its crafting grid.
                if (scene == Scene::Inventory && slot < 5) || slot % 3 == 2 {
                    continue;
                }
                let item = items[(slot * 7) % items.len()].clone();
                screen.container.set_slot_contents(slot, Some(item));
            }
            if scene == Scene::Inventory {
                screen
                    .container
                    .set_cursor(Some(stack("diamond_pickaxe", 1, 300, false)));
            }
            // Over the first hotbar slot (a chest: its tooltip shows).
            let slot = &screen.container.slots()[slots - 9];
            let mouse = (
                screen.gui_left() + slot.x + 8,
                screen.gui_top() + slot.y + 8,
            );
            screen.draw(d, font, ctx, mouse);
        }
        Scene::Options => {
            let mut screen = OptionsScreen::new(false);
            screen.init(ctx, &mc_render::GameSettings::default(), lang);
            screen.draw(d, font, ctx, (w / 2, h / 2), lang);
        }
        Scene::Video => {
            let mut screen = OptionListScreen::video(false);
            screen.init(ctx, &mc_render::GameSettings::default(), lang);
            screen.draw(d, font, ctx, (w / 2 - 40, h / 2), lang);
        }
        Scene::ChatOpen => {
            backdrop(d, w, h);
            let layout = ChatLayout::from_settings(&mc_render::GameSettings::default());
            let log = chat_log(font, &layout, lang, 30);
            log.draw(d, font, ctx, 1010, &layout, true);
            let mut screen = ChatScreen::new("/msg Notch Hello! gjpqy_", 0, font);
            screen.init(ctx);
            screen.draw(d, font, ctx);
        }
        Scene::Tooltip => {
            d.rect(0, 0, w, h, 0xFFC8_D8E8);
            let lines = [
                "\u{a7}bDiamond Sword".to_owned(),
                "\u{a7}7Sharpness II".to_owned(),
                String::new(),
                "\u{a7}9+7 Attack Damage".to_owned(),
            ];
            for (x, y) in [(w / 2 + 20, h / 2 - 40), (30, 60), (w / 2 + 21, h - 60)] {
                mc_ui::screens::container::tooltip_box::draw(d, font, &lines, x, y, w, h);
            }
        }
        Scene::Tab => {
            backdrop(d, w, h);
            let mut rows: Vec<TabRow> = [
                "Sky_Builder",
                "Notch",
                "jeb_",
                "Dinnerbone",
                "Grumm",
                "Jumpy",
                "Steve",
                "Alex",
                "xX_Gamer_Xx",
                "qwertyuiopgj",
                "Player_With_Long_Name",
                "Yy_Jj_Gg",
            ]
            .iter()
            .enumerate()
            .map(|(i, name)| TabRow::new(*name, 20 + 37 * i as i32))
            .collect();
            mc_ui::screens::tab_list::sort_rows(&mut rows);
            let mut tab = TabListOverlay::new();
            tab.update(true, 0);
            tab.draw(
                d,
                font,
                w,
                &rows,
                Some("\u{a7}bYou are playing on \u{a7}e\u{a7}lMC.EXAMPLE.NET"),
                Some("\u{a7}aRanks, Boosters & MORE! \u{a7}c\u{a7}lSTORE.EXAMPLE.NET"),
                None,
                false,
            );
        }
        Scene::Title => {
            let mut menu = MainMenuScreen::new("");
            menu.init(ctx, lang);
            menu.draw(d, font, ctx, (0, 0), 0, 0);
        }
        Scene::Servers => {
            let mut list = ServerList::new();
            for (name, address) in [("A server", "a.example"), ("Another one", "b.example")] {
                list.add(ServerEntry::new(name, address));
            }
            let mut screen = MultiplayerScreen::new(list);
            screen.init(ctx, lang);
            screen.draw(d, font, ctx, (10, 10), lang, 0);
        }
        Scene::Pause => {
            backdrop(d, w, h);
            let mut screen = PauseScreen::new();
            screen.init(ctx, lang);
            screen.draw(d, font, ctx, (w / 2, h / 2), lang);
        }
        Scene::Debug => {
            backdrop(d, w, h);
            let mut overlay = DebugOverlay::new();
            overlay.visible = true;
            for ms in 0..240 {
                overlay.record_frame_time(0.004 + f32::from(ms as u8 % 17) * 0.001);
            }
            overlay.draw(d, font, ctx, &DebugInfo::default(), None);
            overlay.draw_lagometer(d, font, ctx, overlay.frame_timer(), 120);
        }
        Scene::Achievements => {
            let node = |key: &str, column, row, parent: Option<&str>, unlocked| AchievementNode {
                key: key.to_owned(),
                column,
                row,
                parent: parent.map(str::to_owned),
                unlocked,
                special: column == 4,
                icon: Some(stack("book", 1, 0, false)),
            };
            let mut screen = AchievementsScreen::new(AchievementGrid::new(vec![
                node("achievement.openInventory", 0, 0, None, true),
                node(
                    "achievement.mineWood",
                    2,
                    1,
                    Some("achievement.openInventory"),
                    true,
                ),
                node(
                    "achievement.buildWorkBench",
                    4,
                    -1,
                    Some("achievement.mineWood"),
                    false,
                ),
            ]));
            screen.init(ctx, lang);
            // The map, and not the spinner before it, which turns with the clock.
            screen.done_loading();
            screen.draw(d, font, Some(&atlas_key()), ctx, (10, 10), lang);
        }
        Scene::Controls => {
            let settings = mc_render::GameSettings::default();
            let mut screen = ControlsScreen::new(&settings.keys, false);
            screen.init(ctx, &settings, font, lang);
            screen.draw(d, font, ctx, (w / 2, h / 2), &settings, lang);
        }
        Scene::Creative => {
            backdrop(d, w, h);
            let mut screen = CreativeScreen::new();
            screen.atlas = atlas_key();
            screen.init(ctx);
            screen.set_tab(0);
            screen.draw(d, font, ctx, (w / 2 - 70, h / 2 - 40));
        }
    }
}

/// The 1080p pictures of every scene at every setting, for before/after comparisons: with
/// `MC_GUI_SCALE_PNG_DIR` set they are written as `<scene>-1920x1080-<setting>.png`. They are
/// compared by hand: this only checks that each was drawn (the numbers behind them are pinned by
/// `tests/fixtures/gui_scale/monitor_1080.txt`).
#[test]
fn pictures_at_1080p() {
    let Some(mut rig) = Rig::new() else { return };
    for (gui, setting) in SETTINGS {
        let res = ScaledResolution::new(1920, 1080, gui, false);
        for scene in Scene::ALL {
            let frame = rig.scene(scene, res);
            assert!(
                frame.chunks_exact(4).any(|p| p[0] > 180 && p[1] > 180),
                "{scene:?} at {setting}: nothing bright was drawn"
            );
            save_png(
                &format!("{}-1920x1080-{setting}.png", scene.name()),
                &frame,
                1920,
                1080,
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Other monitors: the 1080p picture, magnified.

/// How `to` pixels are made of `from` pixels by a box filter: for each target pixel the first
/// source pixel and the share of each.
fn shares(from: u32, to: u32) -> Vec<(usize, Vec<f32>)> {
    let step = f64::from(from) / f64::from(to);
    (0..to)
        .map(|i| {
            let (a, b) = (f64::from(i) * step, f64::from(i + 1) * step);
            let (first, last) = ((a + 1e-9).floor(), (b - 1e-9).ceil());
            let weights = (first as u32..last as u32)
                .map(|p| ((f64::from(p) + 1.0).min(b) - f64::from(p).max(a)) / step)
                .map(|w| w as f32)
                .collect();
            (first as usize, weights)
        })
        .collect()
}

/// `frame` (`sw` x `sh` RGBA) resized to `dw` x `dh` with a box filter: every target pixel is the
/// average of the source pixels inside it, by the area they cover. The picture a monitor with
/// `dh` lines should show when one with `sh` lines shows `frame`.
fn magnified(frame: &[u8], (sw, sh): (u32, u32), (dw, dh): (u32, u32)) -> Vec<u8> {
    let stride = sw as usize * 4;
    let mut out = Vec::with_capacity((dw * dh * 4) as usize);
    if (dw, dh) == (2 * sw, 2 * sh) {
        for row in frame.chunks_exact(stride) {
            let wide: Vec<u8> = row.chunks_exact(4).flat_map(|p| [p, p].concat()).collect();
            out.extend_from_slice(&wide);
            out.extend_from_slice(&wide);
        }
        return out;
    }
    let (columns, rows) = (shares(sw, dw), shares(sh, dh));
    let mut line = vec![0.0f32; stride];
    for (first, weights) in &rows {
        line.fill(0.0);
        for (i, weight) in weights.iter().enumerate() {
            let row = &frame[(first + i) * stride..(first + i + 1) * stride];
            for (sum, &v) in line.iter_mut().zip(row) {
                *sum += f32::from(v) * weight;
            }
        }
        for (first, weights) in &columns {
            let mut sum = [0.0f32; 4];
            for (pixel, weight) in line[first * 4..].chunks_exact(4).zip(weights) {
                for (s, v) in sum.iter_mut().zip(pixel) {
                    *s += v * weight;
                }
            }
            out.extend(sum.map(|v| (v + 0.5) as u8));
        }
    }
    out
}

/// How far two frames are apart outside `mask`.
#[derive(Debug, Default, Clone, Copy)]
struct Apart {
    /// The largest difference of any channel.
    most: u8,
    /// Pixels off by more than 2, 8, 24 and 64 levels.
    over: [usize; 4],
    /// The first pixel with the largest difference.
    at: (usize, usize),
}

fn apart(a: &[u8], b: &[u8], width: u32, mask: &[bool]) -> Apart {
    assert_eq!(a.len(), b.len());
    let mut out = Apart::default();
    let stride = width as usize * 4;
    for (y, (p, q)) in a
        .chunks_exact(stride)
        .zip(b.chunks_exact(stride))
        .enumerate()
    {
        if p == q {
            continue;
        }
        for (x, (p, q)) in p.chunks_exact(4).zip(q.chunks_exact(4)).enumerate() {
            if p == q || mask.get(y * width as usize + x).copied().unwrap_or(false) {
                continue;
            }
            let d = (0..3).map(|c| p[c].abs_diff(q[c])).max().unwrap_or(0);
            if d > out.most {
                out.most = d;
                out.at = (x, y);
            }
            for (count, limit) in out.over.iter_mut().zip([2, 8, 24, 64]) {
                *count += usize::from(d > limit);
            }
        }
    }
    out
}

/// `|a - b|`, brightened, for the eye.
fn difference(a: &[u8], b: &[u8]) -> Vec<u8> {
    a.chunks_exact(4)
        .zip(b.chunks_exact(4))
        .flat_map(|(p, q)| {
            let d = |c: usize| (u16::from(p[c].abs_diff(q[c])) * 4).min(255) as u8;
            [d(0), d(1), d(2), 255]
        })
        .collect()
}

impl Rig {
    /// A texture's size in texels.
    fn texture_size(&self, texture: &UiTexture) -> (u32, u32) {
        let location = match texture {
            UiTexture::Solid => return (1, 1),
            UiTexture::Font(font) => font.location(),
            UiTexture::Resource(_) if *texture == atlas_key() => {
                return (self.atlas.w, self.atlas.h)
            }
            UiTexture::Resource(location) => location.clone(),
        };
        let bytes = self.rm.load(&location).expect("a texture the list uses");
        let image = image::load_from_memory(&bytes).expect("a PNG");
        (image.width(), image.height())
    }

    /// The pixels of a `target` frame of `list` that are not the `reference` frame's magnified, by
    /// design: item models and previews (tilted faces are sampled nearest at either size, and a
    /// flat icon's outermost pixels are the rasteriser's), slanted text and other bare triangles,
    /// and art whose texels are not whole pixels of the reference frame, which is uneven there.
    fn own_detail(
        &self,
        list: &DrawList,
        reference: &ScaledResolution,
        target: &ScaledResolution,
    ) -> Vec<bool> {
        let (w, h) = target.display_size();
        let mut mask = vec![false; (w * h) as usize];
        let scale = target.pixel_scale();
        let mut cover = |corners: &[[f32; 2]]| {
            let span = |axis: usize, limit: i32| {
                let at = |v: &[f32; 2]| f64::from(v[axis]) * scale;
                let lo = corners.iter().map(at).fold(f64::MAX, f64::min);
                let hi = corners.iter().map(at).fold(f64::MIN, f64::max);
                let lo = (lo.floor() as i32 - 1).clamp(0, limit);
                let hi = (hi.ceil() as i32 + 1).clamp(lo, limit);
                lo as usize..hi as usize
            };
            let columns = span(0, w);
            for y in span(1, h) {
                let row = y * w as usize;
                mask[row + columns.start..row + columns.end].fill(true);
            }
        };
        for batch in list.batches() {
            let vertices = &list.vertices()[batch.range.clone()];
            let overlay = batch.depth == UiDepth::Overlay;
            let size = self.texture_size(&batch.texture);
            let mut at = 0;
            while at + 3 <= vertices.len() {
                let quad = vertices.get(at..at + 6).filter(|v| {
                    v[3] == v[1]
                        && v[5] == v[2]
                        && v[0].pos[0] == v[1].pos[0]
                        && v[0].pos[1] == v[2].pos[1]
                });
                let Some(v) = quad.filter(|_| overlay) else {
                    cover(&[0, 1, 2].map(|i| vertices[at + i].pos));
                    at += 3;
                    continue;
                };
                at += 6;
                if v[0].uv[0] < -32_768.0 || batch.texture == UiTexture::Solid {
                    continue;
                }
                let whole = |axis: usize, texels: u32| {
                    let pixels = f64::from((v[4].pos[axis] - v[0].pos[axis]).abs())
                        * reference.pixel_scale();
                    let texels =
                        f64::from((v[4].uv[axis] - v[0].uv[axis]).abs()) * f64::from(texels);
                    let each = pixels / texels;
                    each > 0.9 && (each - each.round()).abs() < 0.02 * each
                };
                if !whole(0, size.0) || !whole(1, size.1) {
                    cover(&[v[0].pos, v[4].pos]);
                }
            }
        }
        mask
    }

    fn list(&mut self, scene: Scene, res: ScaledResolution) -> DrawList {
        let mut list = new_list();
        let ctx = ScreenCtx::new(res, 0.0);
        draw_scene(scene, &mut list, &mut self.font, &ctx, &self.lang);
        list
    }

    /// `scene` on a 1920x1080 screen and on a `w` x `h` one at the same setting: how far the
    /// second is from the first magnified, outside what differs by design. Writes both pictures
    /// and the difference with `MC_GUI_SCALE_PNG_DIR`.
    fn on_screen(
        &mut self,
        scene: Scene,
        (gui, setting): (i32, &str),
        (w, h): (u32, u32),
    ) -> Apart {
        let reference = ScaledResolution::new(1920, 1080, gui, false);
        let target = ScaledResolution::on_monitor(w, h, gui, false, h);
        assert_eq!(
            (reference.scaled_width(), reference.scaled_height()),
            (target.scaled_width(), target.scaled_height()),
            "a 16:9 screen has the 1080p layout"
        );
        let list = self.list(scene, target);
        let mask = self.own_detail(&list, &reference, &target);
        let frame = self.render(target, list);
        let small = self.scene(scene, reference);
        let ideal = magnified(&small, (1920, 1080), (w, h));
        let shown = mask.iter().filter(|&&masked| !masked).count();
        assert!(
            shown * 2 > mask.len(),
            "{scene:?} at {setting}: most of it counts"
        );
        if png_dir().is_some() {
            let name = |what: &str| format!("{}-{w}x{h}-{setting}{what}.png", scene.name());
            save_png(&name(""), &frame, w, h);
            save_png(&name("-ideal"), &ideal, w, h);
            save_png(&name("-diff"), &difference(&frame, &ideal), w, h);
        }
        apart(&frame, &ideal, w, &mask)
    }
}

/// The screens the pictures at other monitors are compared on.
const COMPARED: [Scene; 7] = [
    Scene::Hud,
    Scene::Inventory,
    Scene::Options,
    Scene::ChatOpen,
    Scene::Tooltip,
    Scene::Tab,
    Scene::Servers,
];

/// A 4K screen shows every pixel of the 1080p picture as two by two, at every setting (a gradient
/// in finer steps).
#[test]
fn a_4k_screen_shows_the_1080p_picture_doubled() {
    let Some(mut rig) = Rig::new() else { return };
    for setting in SETTINGS {
        for scene in [Scene::Hud, Scene::Inventory, Scene::ChatOpen, Scene::Tab] {
            let apart = rig.on_screen(scene, setting, (3840, 2160));
            assert!(apart.most <= 1, "{scene:?} at {}: {apart:?}", setting.1);
        }
    }
}

/// A 1440p screen shows the 1080p picture magnified by 4/3: sizes, places and shades. What is left
/// are pixels in which two sprites meet or overlap that are not one surface (a heart and the next,
/// text over a slider's knob), each with its share of them.
#[test]
fn a_1440p_screen_shows_the_1080p_picture_magnified() {
    let Some(mut rig) = Rig::new() else { return };
    for setting in SETTINGS {
        for scene in COMPARED {
            let apart = rig.on_screen(scene, setting, (2560, 1440));
            // Of 3.7 million pixels.
            assert!(
                apart.most <= 64 && apart.over[2] <= 400 && apart.over[1] <= 6_000,
                "{scene:?} at {}: {apart:?}",
                setting.1
            );
        }
    }
}

/// A window too small for 320x240 GUI pixels on its monitor shows what it would on a 1080-line one,
/// to the pixel.
#[test]
fn a_window_too_small_for_its_monitor_shows_vanillas_picture() {
    let Some(mut rig) = Rig::new() else { return };
    for (w, h, lines) in [(600, 400, 2160), (854, 480, 2880)] {
        for (gui, setting) in SETTINGS {
            let target = ScaledResolution::on_monitor(w, h, gui, false, lines);
            let reference = ScaledResolution::new(w, h, gui, false);
            for scene in COMPARED {
                let shown = rig.scene(scene, target);
                assert!(
                    shown == rig.scene(scene, reference),
                    "{scene:?} at {setting}, {w}x{h} on {lines} lines"
                );
                assert!(
                    shown.chunks_exact(4).any(|p| p[0] > 100),
                    "something was drawn"
                );
            }
        }
    }
}

/// A frame that holds surfaces of other scales is the same picture where the scale is whole (to a
/// few levels where a sprite's texture coordinates are inset into its texels, as in the empty
/// armour slots; GPUs round that blend differently, and an RX 7900 XTX is 5 levels off there).
/// Only a few pixels may differ by more than 2 levels: the RX 7900 XTX, an AMD iGPU and an NVIDIA
/// card each have 34 in the inventory, and on the last two every other scene is within 1 level.
#[test]
fn a_frame_of_mixed_scales_leaves_the_whole_ones_alone() {
    let Some(mut rig) = Rig::new() else { return };
    let res = ScaledResolution::new(1920, 1080, 2, false);
    for scene in Scene::ALL {
        let list = rig.list(scene, res);
        let mask = rig.own_detail(&list, &res, &res);
        let plain = rig.scene(scene, res);
        rig.mixed = true;
        let mixed = rig.scene(scene, res);
        rig.mixed = false;
        let apart = apart(&plain, &mixed, 1920, &mask);
        assert!(
            apart.most <= 8 && apart.over[0] <= 64,
            "{scene:?}: {apart:?}"
        );
    }
}

/// An inventory at Normal in a 1440p GUI at Large (4 pixels a GUI pixel, a whole scale) is the
/// picture a client at Normal shows, through the larger surface's coordinates.
#[test]
fn a_container_of_its_own_scale_is_drawn_like_one_of_the_guis() {
    let Some(mut rig) = Rig::new() else { return };
    let at = |gui| ScaledResolution::on_monitor(2560, 1440, gui, false, 1440);
    let (whole, own) = (at(3), at(2));
    assert!(!whole.is_fractional() && own.is_fractional());
    let direct = rig.scene(Scene::Chest, own);
    let mut list = new_list();
    list.push_transform(own.transform_to(whole));
    let ctx = ScreenCtx::new(own, 0.0);
    draw_scene(Scene::Chest, &mut list, &mut rig.font, &ctx, &rig.lang);
    list.pop_transform();
    rig.mixed = true;
    let mixed = rig.render(whole, list);
    save_png("container-own-scale.png", &direct, 2560, 1440);
    save_png("container-own-scale-mixed.png", &mixed, 2560, 1440);
    let apart = apart(&direct, &mixed, 2560, &[]);
    assert!(apart.most <= 2, "{apart:?}");
}

// ---------------------------------------------------------------------------------------------
// Other monitors: every pixel of a GUI pixel counts the same.

/// Lists made by hand, drawn by a UI phase on a headless device.
struct Canvas {
    gpu: Gpu,
    width: usize,
    pixels: Vec<u8>,
}

impl Canvas {
    fn new() -> Option<Self> {
        Some(Self {
            gpu: gpu(64, 64)?,
            width: 0,
            pixels: Vec::new(),
        })
    }

    /// Draw `list` over black; `sheet` is a texture it uses.
    fn draw(&mut self, res: ScaledResolution, list: DrawList, sheet: Option<(&UiTexture, &[u8])>) {
        let (w, h) = res.display_size();
        self.gpu.resize(w as u32, h as u32);
        let mut phase = UiPhase::new(&self.gpu, w as u32, h as u32, 1, false);
        if let Some((key, rgba)) = sheet {
            phase
                .renderer
                .upload(&self.gpu, key.clone(), rgba, 256, 256);
        }
        phase.set_resolution(res);
        phase.submit(list);
        self.pixels = show(&mut self.gpu, phase);
        self.width = w as usize;
    }

    fn pixel(&self, x: usize, y: usize) -> [u8; 3] {
        let at = (y * self.width + x) * 4;
        [self.pixels[at], self.pixels[at + 1], self.pixels[at + 2]]
    }

    /// The light in a rectangle of pixels, as the number of white pixels that would make it.
    fn light(&self, xs: Range<usize>, ys: Range<usize>) -> f32 {
        ys.flat_map(|y| xs.clone().map(move |x| (x, y)))
            .map(|(x, y)| f32::from(self.pixel(x, y)[0]) / 255.0)
            .sum()
    }
}

/// The lines of monitors people have, all but 1080 and its multiples.
const LINES: [u32; 7] = [720, 768, 900, 1050, 1200, 1440, 1600];

/// The smallest window in which `gui` is the scale a monitor of `lines` lines magnifies.
fn window_on(lines: u32, gui: i32) -> ScaledResolution {
    let pixels = |gui_pixels: u32| (gui_pixels * gui as u32 * lines).div_ceil(1080);
    let res = ScaledResolution::on_monitor(pixels(320), pixels(240), gui, false, lines);
    assert_eq!(res.scale_factor(), gui);
    res
}

/// The whole pixels GUI pixels `from..to` touch.
fn touched(res: &ScaledResolution, from: i32, to: i32) -> Range<usize> {
    let at = |gui: i32| f64::from(gui) * res.pixel_scale();
    (at(from) + 1e-6).floor() as usize..(at(to) - 1e-6).ceil() as usize
}

/// A line one GUI pixel wide is as heavy wherever on the screen it falls, down or across: the
/// scale, spread over the pixels it touches.
#[test]
fn a_line_is_as_heavy_wherever_it_falls() {
    let Some(mut canvas) = Canvas::new() else {
        return;
    };
    for lines in LINES {
        for gui in 1..=3 {
            let res = window_on(lines, gui);
            let mut d = DrawList::new();
            for i in 0..44 {
                d.rect(7 * i + 3, 0, 7 * i + 4, 100, 0xFFFF_FFFF);
            }
            for i in 0..18 {
                d.rect(0, 7 * i + 110, 300, 7 * i + 111, 0xFFFF_FFFF);
            }
            canvas.draw(res, d, None);
            let scale = res.pixel_scale() as f32;
            let row = touched(&res, 50, 51).start;
            for i in 0..44 {
                let light = canvas.light(touched(&res, 7 * i + 3, 7 * i + 4), row..row + 1);
                assert!(
                    (light - scale).abs() < 0.02,
                    "{lines} lines at {gui}, column {i}: {light} of {scale}"
                );
            }
            let column = touched(&res, 150, 151).start;
            for i in 0..18 {
                let across = column..column + 1;
                let light = canvas.light(across, touched(&res, 7 * i + 110, 7 * i + 111));
                assert!(
                    (light - scale).abs() < 0.02,
                    "{lines} lines at {gui}, row {i}: {light} of {scale}"
                );
            }
        }
    }
}

/// A sprite's texels are as even as lines are, and the sprites around it in its sheet do not show,
/// at any place and at a HUD element's own scale too.
#[test]
fn a_sprite_is_even_and_shows_nothing_of_its_neighbours() {
    let Some(mut canvas) = Canvas::new() else {
        return;
    };
    // Stripes of white and black texels at (24, 40), eight by eight; pure green all around.
    let key = UiTexture::Resource(ResourceLocation::minecraft("mc-ui/gui-scale-stripes"));
    let sheet: Vec<u8> = (0..256 * 256)
        .flat_map(|i| {
            let (x, y) = (i % 256 - 24, i / 256 - 40);
            match (0..8).contains(&x) && (0..8).contains(&y) {
                true if x % 2 == 0 => [255, 255, 255, 255],
                true => [0, 0, 0, 255],
                false => [0, 255, 0, 255],
            }
        })
        .collect();
    for lines in LINES {
        let res = window_on(lines, 2);
        let mut d = DrawList::new();
        for i in 0..16 {
            d.blit(&key, 5 + 13 * i, 3 + 11 * i, 24, 40, 8, 8);
        }
        for i in 0..8 {
            let at = Transform::translate(100.3 + 17.0 * i as f32, 5.7 + 7.0 * i as f32);
            d.with_transform(at.then_scale(0.7), |d| d.blit(&key, 0, 0, 24, 40, 8, 8));
        }
        canvas.draw(res, d, Some((&key, &sheet)));
        for (i, p) in canvas.pixels.chunks_exact(4).enumerate() {
            let (x, y) = (i % canvas.width, i / canvas.width);
            assert!(
                p[1] <= p[0].saturating_add(2),
                "{lines} lines: the neighbouring sprite at ({x}, {y}): {p:?}"
            );
        }
        let scale = res.pixel_scale() as f32;
        for i in 0..16 {
            let row = touched(&res, 6 + 11 * i, 7 + 11 * i).start;
            for stripe in [0, 2, 4, 6] {
                let x = 5 + 13 * i + stripe;
                let light = canvas.light(touched(&res, x, x + 1), row..row + 1);
                assert!(
                    (light - scale).abs() < 0.03,
                    "{lines} lines, sprite {i}, stripe {stripe}: {light} of {scale}"
                );
            }
        }
    }
}

/// A plate drawn in parts (the rows of the chat, the strips of a tooltip, the halves of a button)
/// is the plate drawn in one, opaque or translucent: no line shows where the parts meet.
#[test]
fn the_parts_of_a_plate_meet_without_a_line() {
    let Some(mut canvas) = Canvas::new() else {
        return;
    };
    for lines in LINES {
        for gui in 1..=3 {
            let res = window_on(lines, gui);
            for color in [0xFF66_99CCu32, 0x8066_99CC, 0x40FF_FFFF] {
                let cuts: [(&[i32], &[i32], u8); 3] = [
                    (&[10, 41, 77, 110], &[20, 71], 1),
                    (&[10, 110], &[20, 37, 54, 71], 1),
                    // Where four parts meet in one pixel it is only almost the same.
                    (&[10, 41, 77, 110], &[20, 37, 54, 71], 8),
                ];
                for (columns, rows, allowed) in cuts {
                    let picture = |canvas: &mut Canvas, columns: &[i32], rows: &[i32]| {
                        let mut d = DrawList::new();
                        d.rect(0, 0, 320, 240, 0xFF20_4020);
                        for y in rows.windows(2) {
                            for x in columns.windows(2) {
                                d.rect(x[0], y[0], x[1], y[1], color);
                            }
                        }
                        canvas.draw(res, d, None);
                        canvas.pixels.clone()
                    };
                    let one = picture(&mut canvas, &[10, 110], &[20, 71]);
                    let parts = picture(&mut canvas, columns, rows);
                    // (The plate's own outermost pixels, where a meeting edge ends, aside.)
                    let (x, y) = (touched(&res, 10, 110), touched(&res, 20, 71));
                    let mask: Vec<bool> = (0..one.len() / 4)
                        .map(|i| {
                            let (px, py) = (i % canvas.width, i / canvas.width);
                            [x.start, x.end - 1].contains(&px) || [y.start, y.end - 1].contains(&py)
                        })
                        .collect();
                    let apart = apart(&one, &parts, canvas.width as u32, &mask);
                    assert!(
                        apart.most <= allowed,
                        "{lines} lines at {gui}, {color:08X}, {columns:?} by {rows:?}: {apart:?}"
                    );
                }
            }
        }
    }
}

/// Text stays the text: averaged over each GUI pixel, a letter's ink is ink and its gaps are gaps.
/// (Below two pixels a GUI pixel one alone among its opposites keeps less than half of its own
/// average, in any magnified picture: a few of those are let pass.)
#[test]
fn text_reads_the_same_on_every_monitor() {
    let Some(mut rig) = Rig::new() else { return };
    const TEXT: &str = "The quick brown fox 0123456789 \u{a7}lgjpqy";
    let picture = |rig: &mut Rig, res: ScaledResolution, shadow: bool| -> Vec<bool> {
        let mut d = DrawList::new();
        d.rect(0, 0, 320, 240, 0xFF00_0000);
        for (line, x) in [(0, 2.0), (1, 3.0), (2, 7.0)] {
            let y = 3.0 + 11.0 * line as f32;
            rig.font
                .draw_string(&mut d, TEXT, x, y, 0x00FF_FFFF, shadow);
        }
        let frame = rig.render(res, d);
        let (w, _) = res.display_size();
        // Ink: more than halfway from the shadow's grey (or the ground's black) to white.
        let least = if shadow { 159.0 } else { 127.5 };
        let mut ink = Vec::new();
        for y in 0..40 {
            for x in 0..300 {
                let span = |v: i32| {
                    let s = res.pixel_scale();
                    (f64::from(v) * s, f64::from(v + 1) * s)
                };
                let ((x0, x1), (y0, y1)) = (span(x), span(y));
                let (mut sum, mut area) = (0.0, 0.0);
                for py in touched(&res, y, y + 1) {
                    for px in touched(&res, x, x + 1) {
                        let part = |p: usize, lo: f64, hi: f64| {
                            (p as f64 + 1.0).min(hi) - (p as f64).max(lo)
                        };
                        let share = part(px, x0, x1) * part(py, y0, y1);
                        sum += f64::from(frame[(py * w as usize + px) * 4]) * share;
                        area += share;
                    }
                }
                ink.push(sum / area > least);
            }
        }
        ink
    };
    for shadow in [false, true] {
        let want = picture(&mut rig, ScaledResolution::new(640, 480, 2, false), shadow);
        assert!(want.iter().filter(|&&ink| ink).count() > 1000);
        for lines in LINES {
            let got = picture(&mut rig, window_on(lines, 2), shadow);
            let wrong = got.iter().zip(&want).filter(|(a, b)| a != b).count();
            let allowed = if lines >= 1080 { 0 } else { 60 };
            assert!(wrong <= allowed, "{lines} lines, shadow {shadow}: {wrong}");
        }
    }
}

/// Windows, the lines of the monitor they are on, and the setting.
const WINDOWS: [(u32, u32, u32, i32); 7] = [
    (2560, 1440, 1440, 1),
    (2560, 1440, 1440, 2),
    (2560, 1440, 1440, 0),
    (3840, 2160, 2160, 3),
    (1366, 768, 768, 2),
    (1281, 1023, 1440, 1),
    (1921, 1077, 1440, 3),
];

/// The first physical pixel whose centre is past GUI coordinate `gui`: where what is drawn from
/// there on starts to be most of a pixel.
fn first_pixel(res: &ScaledResolution, gui: i32) -> f64 {
    (f64::from(gui) * res.pixel_scale() - 0.5).ceil()
}

/// Every slot of a chest takes the pointer on the pixels its 18 by 18 frame covers, and so leaves
/// its neighbours theirs.
#[test]
fn a_slot_takes_the_pointer_where_its_frame_is_drawn() {
    for (w, h, lines, gui) in WINDOWS {
        let res = ScaledResolution::on_monitor(w, h, gui, false, lines);
        let mut screen = ContainerScreen::chest(1, 6, "Large Chest");
        screen.init(&ScreenCtx::new(res, 0.0));
        for slot in screen.container.slots() {
            let (left, top) = (
                screen.gui_left() + slot.x - 1,
                screen.gui_top() + slot.y - 1,
            );
            let (x0, x1) = (first_pixel(&res, left), first_pixel(&res, left + 18) - 1.0);
            let (y0, y1) = (first_pixel(&res, top), first_pixel(&res, top + 18) - 1.0);
            let middle = (((x0 + x1) * 0.5).floor(), ((y0 + y1) * 0.5).floor());
            for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1), middle] {
                let (mouse_x, mouse_y) = res.cursor_to_gui(x, y);
                assert_eq!(
                    screen.slot_at_position(mouse_x, mouse_y),
                    Some(slot.id),
                    "{w}x{h} on {lines} lines at {gui}: ({x}, {y})"
                );
            }
        }
    }
}

/// A button lights up exactly where it is drawn: with the pointer on the outermost pixels that are
/// mostly its own, and not on the next ones out.
#[test]
fn a_button_is_lit_exactly_where_it_is_drawn() {
    let Some(mut rig) = Rig::new() else { return };
    for (w, h, lines, gui) in WINDOWS {
        let res = ScaledResolution::on_monitor(w, h, gui, false, lines);
        let ctx = ScreenCtx::new(res, 0.0);
        let mut screen = OptionsScreen::new(false);
        screen.init(&ctx, &mc_render::GameSettings::default(), &rig.lang);
        let mut list = |mouse: (i32, i32)| {
            let mut d = DrawList::new();
            screen.draw(&mut d, &mut rig.font, &ctx, mouse, &rig.lang);
            d
        };
        // "Done" is 200 wide and 20 high, centred, 144 below a sixth of the height (one row above
        // vanilla's 168: Aero's options screen has no Snooper Settings row).
        let (left, top) = (res.scaled_width() / 2 - 100, res.scaled_height() / 6 + 144);
        let dark = list((-9, -9));
        let lit = list((left + 100, top + 10));
        assert_ne!(
            dark.vertices(),
            lit.vertices(),
            "the button shows the pointer"
        );
        let (x0, x1) = (first_pixel(&res, left), first_pixel(&res, left + 200) - 1.0);
        let (y0, y1) = (first_pixel(&res, top), first_pixel(&res, top + 20) - 1.0);
        let (x, y) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
        for (at, hit) in [
            ((x0, y.floor()), true),
            ((x1, y.floor()), true),
            ((x.floor(), y0), true),
            ((x.floor(), y1), true),
            ((x0 - 1.0, y.floor()), false),
            ((x1 + 1.0, y.floor()), false),
            ((x.floor(), y0 - 1.0), false),
            ((x.floor(), y1 + 1.0), false),
        ] {
            let shown = list(res.cursor_to_gui(at.0, at.1));
            let want = if hit { &lit } else { &dark };
            assert_eq!(
                shown.vertices(),
                want.vertices(),
                "{w}x{h} on {lines} lines at {gui}: {at:?}"
            );
        }
    }
}
