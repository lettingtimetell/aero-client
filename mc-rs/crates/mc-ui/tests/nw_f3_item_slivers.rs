//! [`DrawList::enable_item_sliver_culling`] is pixel-identical.
//!
//! Every item in the 1.8.9 registry (plus metadata variants with extra layers or tints) is drawn
//! as a GUI icon in a grid, plain and with an enchantment glint, at GUI scales 1, 2 and 3 and
//! under HUD-element transforms (scales 0.5 to 1.5 at a whole-pixel offset, like a placed mod HUD
//! element). Each page is rendered twice through the real `UI 800` phase: once with sliver
//! culling off (every quad) and once on. The frames must be byte-identical and the culled lists
//! much smaller (the culling really ran). A negative control drops one real icon and must change
//! the frame, so the comparison can see a missing quad.
//!
//! The same for icons of 16 to 256 texels made from the vanilla ones with ragged outlines and
//! see-through texels, whose edges run along every texel line: as slots with counts, durability
//! bars and glints, an animated icon in a later frame, whole and fractional interface scales,
//! odd window sizes, the hotbar's pop, HUD elements at fractional places, and a turned icon.
//!
//! The glint clock is pinned, so both renders use the same foil UVs.
//!
//! `MC_NW_F3_PNG_DIR=<dir>` also writes the first page of every configuration for a human look.
//! Skips (loudly) when there is no wgpu adapter or the vanilla jar is absent.

use std::path::{Path, PathBuf};

use mc_assets::{
    bake_all, model::reinstall, FolderResourcePack, ResourceLocation, ResourceManager,
    ZipResourcePack,
};
use mc_nbt::{Nbt, NbtCompound};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, PhaseOrder, RenderError};
use mc_ui::font::FontRenderer;
use mc_ui::screens::container::render::{draw_item_icon_tinted, draw_item_in_slot};
use mc_ui::screens::container::stack_ext::ItemStack;
use mc_ui::widget::{DrawList, ScaledResolution, Transform, UiPhase, UiTexture};

const W: u32 = 1280;
const H: u32 = 960;
/// One slot: an icon is 16 GUI pixels, plus a 2-pixel gap.
const CELL: f32 = 18.0;

/// The installed models and the glint clock belong to the whole process: one test at a time.
fn alone() -> std::sync::MutexGuard<'static, ()> {
    static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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
        return None;
    }
    let mut rm = ResourceManager::new();
    rm.push_pack(Box::new(ZipResourcePack::open(&jar).ok()?));
    Some(rm)
}

fn atlas_key() -> UiTexture {
    UiTexture::Resource(ResourceLocation::minecraft("mc-ui/nw-f3-item-atlas"))
}

fn render(
    gpu: &mut Gpu,
    rm: &ResourceManager,
    atlas: &mc_assets::Atlas,
    gui_scale: i32,
    list: DrawList,
) -> Vec<u8> {
    render_at(
        gpu,
        rm,
        atlas,
        ScaledResolution::new(W, H, gui_scale, false),
        list,
    )
}

fn render_at(
    gpu: &mut Gpu,
    rm: &ResourceManager,
    atlas: &mc_assets::Atlas,
    resolution: ScaledResolution,
    list: DrawList,
) -> Vec<u8> {
    let (w, h) = resolution.display_size();
    let (w, h) = (w as u32, h as u32);
    gpu.resize(w, h);
    let mut phase = UiPhase::new(gpu, w, h, 1, false);
    phase
        .renderer
        .upload(gpu, atlas_key(), &atlas.texture, atlas.w, atlas.h);
    // A texture that cannot load (a builtin item's entity sheet) falls back to white in both
    // renders alike, so it does not weaken the comparison.
    let _ = phase.renderer.ensure_list_textures(gpu, rm, &list);
    phase.set_resolution(resolution);
    phase.submit(list);
    let mut phases = PhaseList::new();
    phases.clear_color = wgpu::Color::BLACK;
    phases.insert(PhaseOrder::UI, Box::new(phase));
    let frame = gpu.acquire().expect("acquire offscreen frame");
    phases.render(gpu, frame.view(), &Camera::default(), 0.0);
    gpu.read_pixels().expect("readback")
}

fn enchanted(mut stack: ItemStack) -> ItemStack {
    let mut entry = NbtCompound::new();
    entry.insert("id", Nbt::Short(16));
    entry.insert("lvl", Nbt::Short(3));
    let mut root = NbtCompound::new();
    root.insert("ench", Nbt::list(vec![Nbt::Compound(entry)]));
    stack.nbt = Some(root);
    stack
}

/// Every registered item at damage 0, plus variants whose icons have extra layers or tints:
/// potions (splash and drinkable), spawn eggs, dyes, golden apple 1, a damaged bow and sword.
fn all_stacks() -> Vec<ItemStack> {
    let mut stacks: Vec<ItemStack> = mc_data::item::items()
        .iter()
        .map(|props| ItemStack {
            item_id: props.id.0 as i16,
            count: 1,
            damage: 0,
            nbt: None,
        })
        .collect();
    let named = |name: &str, damage: i16| ItemStack {
        item_id: mc_data::item_by_name(name)
            .unwrap_or_else(|| panic!("{name} is a 1.8.9 item"))
            .0 as i16,
        count: 1,
        damage,
        nbt: None,
    };
    for (name, damage) in [
        ("potion", 8193),
        ("potion", 16417),
        ("potion", 8226),
        ("spawn_egg", 50),
        ("spawn_egg", 90),
        ("spawn_egg", 120),
        ("dye", 1),
        ("dye", 4),
        ("dye", 15),
        ("golden_apple", 1),
        ("bow", 200),
        ("diamond_sword", 1200),
        ("leather_chestplate", 0),
        ("fishing_rod", 0),
        ("filled_map", 0),
    ] {
        stacks.push(named(name, damage));
    }
    stacks
}

/// The configurations: (GUI scale, HUD element scale). Every element is translated to a whole
/// GUI pixel first, as `ModHud` places it.
const CONFIGS: [(i32, f32); 12] = [
    (1, 1.0),
    (2, 1.0),
    (3, 1.0),
    (3, 0.5),
    (3, 0.7),
    (3, 0.75),
    (3, 0.8),
    (3, 1.25),
    (3, 1.5),
    (2, 0.7),
    (2, 1.5),
    (1, 0.6),
];

/// Draw `stacks` as one page of the grid into a list (culling per `cull`).
fn page(
    stacks: &[ItemStack],
    columns: usize,
    element_scale: f32,
    cull: bool,
    skip: Option<usize>,
) -> DrawList {
    let mut list = DrawList::new();
    if cull {
        list.enable_item_sliver_culling();
    }
    list.push_transform(Transform::translate(3.0, 5.0).then_scale(element_scale));
    for (index, stack) in stacks.iter().enumerate() {
        if skip == Some(index) {
            continue;
        }
        let x = (index % columns) as f32 * CELL;
        let y = (index / columns) as f32 * CELL;
        draw_item_icon_tinted(
            &mut list,
            &atlas_key(),
            x as i32,
            y as i32,
            stack,
            0xFFFF_FFFF,
        );
    }
    list.pop_transform();
    list
}

#[test]
fn sliver_culling_leaves_every_item_icon_pixel_identical() {
    let _alone = alone();
    let Some(mut gpu) = gpu() else { return };
    let Some(rm) = resources() else {
        eprintln!("SKIP: 1.8.9.jar not found");
        return;
    };
    let (baked, _report) = bake_all(&rm, 4096).expect("bake_all against the real jar");
    let atlas = baked.atlas.clone();
    reinstall(baked);
    // Both renders of a page must see the same foil UVs.
    mc_render::entity::item::pin_item_glint_clock(Some(1_234));
    let png_dir = std::env::var_os("MC_NW_F3_PNG_DIR").map(PathBuf::from);

    let plain = all_stacks();
    let shiny: Vec<ItemStack> = plain.iter().cloned().map(enchanted).collect();
    let mut checked_pages = 0;
    let (mut vertices_off, mut vertices_on) = (0_usize, 0_usize);
    for (gui_scale, element_scale) in CONFIGS {
        let gui_w = W as f32 / gui_scale as f32;
        let gui_h = H as f32 / gui_scale as f32;
        let columns = (((gui_w - 8.0) / element_scale) / CELL).floor().max(1.0) as usize;
        let rows = (((gui_h - 8.0) / element_scale) / CELL).floor().max(1.0) as usize;
        for (set_name, set) in [("plain", &plain), ("glint", &shiny)] {
            for (page_index, chunk) in set.chunks(columns * rows).enumerate() {
                let off = page(chunk, columns, element_scale, false, None);
                let on = page(chunk, columns, element_scale, true, None);
                vertices_off += off.vertices().len();
                vertices_on += on.vertices().len();
                let frame_off = render(&mut gpu, &rm, &atlas, gui_scale, off);
                let frame_on = render(&mut gpu, &rm, &atlas, gui_scale, on);
                let differing = frame_off
                    .chunks_exact(4)
                    .zip(frame_on.chunks_exact(4))
                    .filter(|(a, b)| a != b)
                    .count();
                assert_eq!(
                    differing, 0,
                    "GUI scale {gui_scale}, element scale {element_scale}, {set_name} page \
                     {page_index}: {differing} pixels differ with sliver culling on"
                );
                if page_index == 0 {
                    if let Some(dir) = &png_dir {
                        std::fs::create_dir_all(dir).expect("png dir");
                        let name = format!("items-gui{gui_scale}-x{element_scale}-{set_name}.png");
                        image::save_buffer(
                            dir.join(name),
                            &frame_on,
                            W,
                            H,
                            image::ExtendedColorType::Rgba8,
                        )
                        .expect("save png");
                    }
                }
                checked_pages += 1;
            }
        }
    }
    eprintln!(
        "{checked_pages} pages identical; UI vertices {vertices_off} -> {vertices_on} ({:.1}%)",
        100.0 * vertices_on as f64 / vertices_off as f64
    );
    assert!(checked_pages >= 24, "only {checked_pages} pages compared");
    assert!(
        vertices_on * 3 < vertices_off,
        "culling barely ran: {vertices_off} -> {vertices_on} vertices"
    );

    // Negative control: one real icon fewer must show, so a dropped front card cannot hide.
    let sword = plain
        .iter()
        .position(|stack| {
            Some(stack.item_id) == mc_data::item_by_name("diamond_sword").map(|id| id.0 as i16)
        })
        .expect("a diamond sword in the registry");
    let chunk = &plain[..(sword + 1).min(plain.len())];
    let full = render(&mut gpu, &rm, &atlas, 3, page(chunk, 23, 1.0, true, None));
    let missing = render(
        &mut gpu,
        &rm,
        &atlas,
        3,
        page(chunk, 23, 1.0, true, Some(sword)),
    );
    let differing = full
        .chunks_exact(4)
        .zip(missing.chunks_exact(4))
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        differing > 50,
        "the comparison cannot see a missing sword icon ({differing} pixels differ)"
    );
    mc_render::entity::item::pin_item_glint_clock(None);
}

/// The textures of [`ragged_pack`]: tools, armour with a dyed layer, bottles, food.
const RAGGED: [&str; 24] = [
    "diamond_sword",
    "iron_sword",
    "bow_standby",
    "bow_pulling_0",
    "arrow",
    "fishing_rod_uncast",
    "diamond_pickaxe",
    "gold_axe",
    "flint_and_steel",
    "leather_chestplate",
    "leather_chestplate_overlay",
    "diamond_helmet",
    "iron_boots",
    "potion_bottle_drinkable",
    "potion_bottle_splash",
    "potion_overlay",
    "apple",
    "apple_golden",
    "beef_cooked",
    "ender_pearl",
    "snowball",
    "string",
    "stick",
    "feather",
];

/// Vanilla's icons `size` texels wide, with outlines and holes that have an edge on every texel
/// line and see-through texels beside them. The apple is animated: three frames whose outlines
/// differ.
fn ragged_pack(rm: &ResourceManager, size: u32, dir: &Path) {
    let textures = dir.join("assets/minecraft/textures/items");
    std::fs::create_dir_all(&textures).expect("pack folder");
    let scale = size / 16;
    for name in RAGGED {
        let location = ResourceLocation::minecraft(format!("textures/items/{name}.png"));
        let (rgba, w, h, _) = rm.load_png_rgba(&location).expect("a vanilla icon");
        assert_eq!((w, h), (16, 16), "{name}");
        let frames = if name == "apple" { 3 } else { 1 };
        let mut out = image::RgbaImage::new(size, size * frames);
        for (x, y, texel) in out.enumerate_pixels_mut() {
            let (frame, y) = (y / size, y % size);
            let from = (((y / scale) * 16 + x / scale) * 4) as usize;
            texel.0.copy_from_slice(&rgba[from..from + 4]);
            // Deterministic noise: one texel in eleven is missing, one in seven see-through.
            let mut noise = (x + 1).wrapping_mul(73_856_093)
                ^ (y + 1).wrapping_mul(19_349_663)
                ^ (frame + 1).wrapping_mul(83_492_791);
            noise ^= noise >> 13;
            noise = noise.wrapping_mul(0x5BD1_E995);
            noise ^= noise >> 15;
            if noise.is_multiple_of(11) {
                texel.0[3] = 0;
            } else if noise.is_multiple_of(7) && texel.0[3] > 0 {
                texel.0[3] = 90;
            }
        }
        out.save(textures.join(format!("{name}.png")))
            .expect("save the icon");
    }
    std::fs::write(
        textures.join("apple.png.mcmeta"),
        r#"{"animation":{"frametime":2}}"#,
    )
    .expect("save the animation");
}

/// Put frame `frame` of the animated icon into the atlas, as the texture animation does.
fn show_frame(atlas: &mut mc_assets::Atlas, frame: usize) {
    let apple = ResourceLocation::minecraft("textures/items/apple");
    let sprite = mc_assets::sprite(&apple);
    assert_eq!(sprite.frames.len(), 3);
    let x = (sprite.uv.min_u * atlas.w as f32) as usize;
    let y = (sprite.uv.min_v * atlas.h as f32) as usize;
    let row = sprite.width as usize * 4;
    for (line, texels) in sprite.frames[frame].rgba.chunks_exact(row).enumerate() {
        let at = ((y + line) * atlas.w as usize + x) * 4;
        atlas.texture[at..at + row].copy_from_slice(texels);
    }
}

/// How the icons of a page are placed: one transform for each.
fn placements() -> Vec<(&'static str, Transform)> {
    vec![
        ("slot", Transform::IDENTITY),
        ("whole pixels", Transform::translate(37.0, 21.0)),
        ("fraction", Transform::translate(10.3, 7.65)),
        ("element", Transform::translate(181.0, 5.0).then_scale(0.7)),
        (
            "large element",
            Transform::translate(2.5, 90.25).then_scale(1.25),
        ),
        // The hotbar's pop: squeezed across, stretched down.
        (
            "pop",
            Transform::translate(40.0, 60.0)
                .then_scale_xy(1.0 / 1.37, 2.37 / 2.0)
                .then_translate(-40.0, -60.0),
        ),
        // Here nothing is certain, and every quad stays.
        (
            "turned",
            Transform::translate(200.0, 100.0).concat(Transform::rotate_degrees(20.0)),
        ),
    ]
}

#[test]
fn icons_of_every_size_are_pixel_identical_without_their_edges() {
    let _alone = alone();
    let Some(mut gpu) = gpu() else { return };
    let Some(vanilla) = resources() else {
        eprintln!("SKIP: 1.8.9.jar not found");
        return;
    };
    let mut font = FontRenderer::load(&vanilla, false, false).expect("font");
    let named = |name: &str, count: i32, damage: i16| ItemStack {
        item_id: mc_data::item_by_name(name).expect("a 1.8.9 item").0 as i16,
        count,
        damage,
        nbt: None,
    };
    let stacks = [
        named("diamond_sword", 1, 700),
        enchanted(named("diamond_sword", 1, 0)),
        enchanted(named("iron_sword", 1, 100)),
        named("bow", 1, 200),
        enchanted(named("bow", 1, 0)),
        named("arrow", 64, 0),
        enchanted(named("fishing_rod", 1, 20)),
        named("diamond_pickaxe", 1, 0),
        named("golden_axe", 1, 5),
        named("flint_and_steel", 1, 30),
        enchanted(named("leather_chestplate", 1, 40)),
        named("diamond_helmet", 1, 0),
        named("iron_boots", 1, 60),
        named("potion", 1, 8193),
        enchanted(named("potion", 3, 16417)),
        named("apple", 12, 0),
        enchanted(named("apple", 2, 0)),
        named("golden_apple", 5, 0),
        named("cooked_beef", 64, 0),
        named("ender_pearl", 16, 0),
        named("snowball", 16, 0),
        named("string", 7, 0),
        named("stick", 1, 0),
        named("feather", 1, 0),
    ];
    let resolutions = [
        ScaledResolution::new(1280, 960, 1, false),
        ScaledResolution::new(1283, 721, 2, false),
        ScaledResolution::new(1281, 1079, 3, false),
        ScaledResolution::new(1366, 1025, 4, false),
        // 4/3 and 8/3 pixels to a GUI pixel.
        ScaledResolution::on_monitor(1281, 961, 1, false, 1440),
        ScaledResolution::on_monitor(1280, 961, 2, false, 1440),
    ];
    mc_render::entity::item::pin_item_glint_clock(Some(1_234));
    let page = |font: &mut FontRenderer, transform: Transform, first: (i32, i32), cull: bool| {
        let mut list = DrawList::new();
        if cull {
            list.enable_item_sliver_culling();
        }
        list.push_transform(transform);
        for (index, stack) in (0..).zip(&stacks) {
            let (x, y) = (first.0 + index % 8 * 18, first.1 + index / 8 * 18);
            draw_item_in_slot(&mut list, &atlas_key(), font, x, y, stack);
        }
        list.pop_transform();
        list
    };
    for size in [16, 32, 64, 128, 256] {
        let dir = tempfile::tempdir().expect("temporary folder");
        ragged_pack(&vanilla, size, dir.path());
        let mut rm = resources().expect("the jar opened a moment ago");
        rm.push_pack(Box::new(
            FolderResourcePack::open(dir.path()).expect("the pack"),
        ));
        let (baked, _report) = bake_all(&rm, 8192).expect("bake");
        let mut atlas = baked.atlas.clone();
        reinstall(baked);
        show_frame(&mut atlas, 1);
        let (mut pages, mut kept) = (0, Vec::new());
        for resolution in resolutions {
            for (name, transform) in placements() {
                // Slots at the screen's corner, where the numbers are small, and further in.
                for first in [(0, 1), (91, 47)] {
                    let off = page(&mut font, transform, first, false);
                    let on = page(&mut font, transform, first, true);
                    let share = on.vertices().len() as f32 / off.vertices().len() as f32;
                    if name == "turned" {
                        assert_eq!(on, off, "a turned icon keeps every quad");
                    } else {
                        kept.push(share);
                    }
                    let frame_off = render_at(&mut gpu, &rm, &atlas, resolution, off);
                    let frame_on = render_at(&mut gpu, &rm, &atlas, resolution, on);
                    let differing = frame_off
                        .chunks_exact(4)
                        .zip(frame_on.chunks_exact(4))
                        .filter(|(a, b)| a != b)
                        .count();
                    assert_eq!(
                        differing, 0,
                        "{size}x icons, {name} from {first:?}, {resolution:?}: {differing} pixels \
                         differ without the edges"
                    );
                    assert!(
                        frame_on.chunks_exact(4).any(|pixel| pixel[0] > 100),
                        "{name} from {first:?}, {resolution:?}: nothing was drawn"
                    );
                    pages += 1;
                }
            }
        }
        let most = kept.iter().copied().fold(0.0, f32::max);
        let mean = kept.iter().sum::<f32>() / kept.len() as f32;
        eprintln!(
            "{size}x icons: {pages} pages identical; vertices kept {:.2}% on average, at most \
             {:.2}%",
            100.0 * mean,
            100.0 * most
        );
        assert!(mean < 0.2, "{size}x icons keep {mean} of their vertices");
    }
    mc_render::entity::item::pin_item_glint_clock(None);
}
