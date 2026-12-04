//! Item Renderer's "Sealed edges" (on by default with the mod;
//! `mc_render::pipeline::FirstPersonPhase::seal_item_edges`) on a real GPU with the real 1.8.9
//! jar.
//!
//! A flat held item's front and back planes get their outline from the alpha test, its side walls
//! from the rasteriser, and the two disagree by a fraction of a pixel: a dotted see-through
//! hairline along the item's edges, in vanilla too. Sealed, the held item is drawn as
//! a closed mesh, one box per solid texel. Real vanilla items are drawn held in first person over
//! a magenta clear, with the option off (vanilla 1.8.9) and on, plain and enchanted:
//!
//! * Inside the item (pixels whose colour matches all four neighbours) nothing changes, foil
//!   included; only the outline may move by the sub-pixel the alpha test and the geometry
//!   disagreed by.
//! * The cracks close: across a sweep of poses, next to no pinhole is left on a stick or a
//!   sword. The bow's one-texel pockets can still show slivers of background at steep angles.
//! * A GUI-3D item (a block) is not sealed and is byte-identical.
//! * An animated item whose outline changes between frames keeps walls along the outline of the
//!   frame on screen (a resource pack's glowing sword).
//! * An HD resource pack's item past the quad budget keeps vanilla's mesh, byte-identical.
//! * Holding an item again reuses its sealed mesh, and turning the option off drops them all.
//!
//! With `MC_RFX_PNG_DIR` set, a zoomed before/after strip per item is written there, the filled
//! pixels in green. Skips (loudly) without a wgpu adapter or the vanilla jar; set `MC_JARS_DIR`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Mutex, PoisonError};

use mc_assets::{Atlas, BakedModel, FolderResourcePack, ResourceManager, ZipResourcePack};
use mc_render::pipeline::FirstPersonPhase;
use mc_render::{
    Camera, Gpu, GpuOptions, PhaseList, PhaseOrder, RenderError, RenderPhase, SceneTextures,
};

const W: u32 = 640;
const H: u32 = 360;
const MAGENTA: [u8; 3] = [255, 0, 255];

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

fn jars_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("MC_JARS_DIR") {
        let dir = PathBuf::from(dir);
        return dir.is_dir().then_some(dir);
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3)?;
    let dir = root.join("MCP-919-main").join("jars");
    dir.is_dir().then_some(dir)
}

/// The client's `Shared`: the list owns one handle, the test keeps the other.
#[derive(Clone)]
struct Handle(Rc<RefCell<FirstPersonPhase>>);

impl RenderPhase for Handle {
    fn record(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        cam: &Camera,
    ) {
        self.0.borrow_mut().record(gpu, enc, view, cam);
    }

    fn name(&self) -> &'static str {
        "first-person"
    }

    fn enabled(&self) -> bool {
        self.0.borrow().enabled()
    }

    fn needs_scene_color(&self) -> bool {
        self.0.borrow().needs_scene_color()
    }

    fn record_scene(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        cam: &Camera,
        scene: &SceneTextures<'_>,
    ) {
        self.0.borrow_mut().record_scene(gpu, enc, view, cam, scene);
    }
}

/// One held-item draw.
struct Frame {
    pixels: Vec<u8>,
    sealed: bool,
}

/// Render `model` held in first person, fully raised, over magenta.
fn render_held(
    gpu: &mut Gpu,
    rm: &ResourceManager,
    atlas: &Atlas,
    model: BakedModel,
    glint: bool,
    seal: bool,
) -> Frame {
    let gui_3d = model.gui_3d;
    let mut phase = FirstPersonPhase::new(gpu);
    phase.set_atlas(gpu, atlas);
    phase.load_glint_texture(gpu, rm);
    phase.set_item_model(Some(model), gui_3d);
    phase.set_item_glint_enabled(glint);
    let (eq, swing, fov) = POSE.with(|p| p.get());
    phase.old_item_edges = OLD_EDGES.with(|old| old.get());
    phase.render_state.prev_equipped_progress = eq;
    phase.render_state.equipped_progress = eq;
    phase.render_state.swing_progress = swing;
    phase.render_state.prev_swing_progress = swing;
    phase.seal_item_edges = seal;
    let handle = Handle(Rc::new(RefCell::new(phase)));

    let mut camera = Camera::default();
    camera.set_viewport(W, H);
    // Closer than the game's default, so the item's edges are long runs of screen pixels.
    camera.hand_fov = fov;
    let mut phases = PhaseList::new();
    phases.clear_color = wgpu::Color {
        r: 1.0,
        g: 0.0,
        b: 1.0,
        a: 1.0,
    };
    phases.insert(PhaseOrder::FIRST_PERSON, Box::new(handle.clone()));
    let frame = gpu.acquire().expect("acquire offscreen frame");
    phases.render(gpu, frame.view(), &camera, 0.0);
    let pixels = gpu.read_pixels().expect("readback");
    let phase = handle.0.borrow();
    Frame {
        pixels,
        sealed: phase.item_drawn_with_sealed_edges(),
    }
}

thread_local! {
    /// The held pose `render_held` draws: equipped progress, swing progress and hand FOV. The
    /// default is the item at rest, close to the camera.
    static POSE: std::cell::Cell<(f32, f32, f32)> = const { std::cell::Cell::new((1.0, 0.0, 70.0)) };
    /// 1.7 Animations' "1.7 item edges" on (the 1.7-edged copy, drawn solid).
    static OLD_EDGES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Clear pixels with item pixels on all four sides: a see-through pinhole, where the face's
/// alpha-tested outline and the side wall beyond it missed each other. A texture's real notches
/// are a texel wide, several pixels on a held item, and a notch in the item's stair-stepped
/// outline is open on at least one side, so neither counts.
fn pinholes(px: &[u8]) -> usize {
    let mut n = 0;
    for y in 1..H - 1 {
        for x in 1..W - 1 {
            if !is_magenta(px, (y * W + x) as usize) {
                continue;
            }
            n += usize::from(neighbours(x, y).all(|j| !is_magenta(px, j)));
        }
    }
    n
}

/// The four side neighbours of an interior pixel, as indices.
fn neighbours(x: u32, y: u32) -> impl Iterator<Item = usize> {
    [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)]
        .into_iter()
        .map(move |(dx, dy)| ((y as i32 + dy) as u32 * W + (x as i32 + dx) as u32) as usize)
}

/// Whether `vanilla`'s pixel `i` has a side neighbour of another colour (or the background).
fn on_a_colour_boundary(vanilla: &[u8], i: usize) -> bool {
    let (x, y) = (i as u32 % W, i as u32 / W);
    if x == 0 || y == 0 || x == W - 1 || y == H - 1 {
        return true;
    }
    let own = &vanilla[i * 4..i * 4 + 3];
    neighbours(x, y).any(|j| &vanilla[j * 4..j * 4 + 3] != own)
}

fn is_magenta(pixels: &[u8], index: usize) -> bool {
    pixels[index * 4..index * 4 + 3] == MAGENTA
}

/// Write a zoomed before/after strip of the item's bounding box, filled pixels in green.
fn save_png(dir: &Path, name: &str, vanilla: &[u8], sealed: &[u8]) {
    std::fs::create_dir_all(dir).expect("png dir");
    let (mut x0, mut y0, mut x1, mut y1) = (W, H, 0, 0);
    for y in 0..H {
        for x in 0..W {
            if !is_magenta(sealed, (y * W + x) as usize) {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    if x1 < x0 {
        return;
    }
    let (cw, ch) = (x1 - x0 + 1, y1 - y0 + 1);
    const ZOOM: u32 = 3;
    const GAP: u32 = 12;
    let mut strip = image::RgbaImage::from_pixel(
        cw * ZOOM * 2 + GAP,
        ch * ZOOM,
        image::Rgba([40, 40, 40, 255]),
    );
    for (panel, pixels) in [vanilla, sealed].into_iter().enumerate() {
        let left = panel as u32 * (cw * ZOOM + GAP);
        for y in 0..ch * ZOOM {
            for x in 0..cw * ZOOM {
                let index = ((y0 + y / ZOOM) * W + x0 + x / ZOOM) as usize;
                let filled = panel == 1 && is_magenta(vanilla, index) && !is_magenta(sealed, index);
                let i = index * 4;
                let p = if filled {
                    [0, 255, 0, 255]
                } else {
                    [pixels[i], pixels[i + 1], pixels[i + 2], 255]
                };
                strip.put_pixel(left + x, y, image::Rgba(p));
            }
        }
    }
    strip
        .save(dir.join(format!("seal_edges_{name}.png")))
        .expect("save");
}

/// The baked models are installed globally: one test at a time may install and draw them.
static INSTALLED: Mutex<()> = Mutex::new(());

#[test]
fn sealed_edges_close_the_cracks_and_keep_the_item_inside() {
    let _installed = INSTALLED.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(mut gpu) = gpu() else {
        return;
    };
    let Some(jar) = vanilla_jar() else {
        return;
    };
    let (rm, atlas) = install_with_pack(&jar, None);
    let model = |name: &str| {
        let id = mc_data::item_by_name(name).expect("a real 1.8.9 item");
        mc_assets::item_model_for(id).clone()
    };
    // The foil scrolls with the wall clock: pin it, so the off and on frames show the same foil.
    mc_render::entity::item::pin_item_glint_clock(Some(1_234));
    let pixels = (W * H) as usize;
    let png_dir = std::env::var_os("MC_RFX_PNG_DIR").map(PathBuf::from);

    // Control: a block is drawn as a cube, not planes and walls, and is left alone.
    let stone = model("stone");
    assert!(stone.gui_3d, "stone is a GUI-3D model");
    let off = render_held(&mut gpu, &rm, &atlas, stone.clone(), false, false);
    let on = render_held(&mut gpu, &rm, &atlas, stone, false, true);
    assert!(!on.sealed, "a block must keep the vanilla path");
    assert_eq!(off.pixels, on.pixels, "the option changed a held block");

    for name in ["bow", "diamond_pickaxe", "iron_sword", "stick", "compass"] {
        let item = model(name);
        assert!(!item.gui_3d, "{name}: a flat generated model");
        let off = render_held(&mut gpu, &rm, &atlas, item.clone(), false, false);
        let on = render_held(&mut gpu, &rm, &atlas, item.clone(), false, true);
        assert!(!off.sealed, "{name}: off is vanilla");
        assert!(on.sealed, "{name}: on seals a flat item");
        let off_glint = render_held(&mut gpu, &rm, &atlas, item.clone(), true, false);
        let on_glint = render_held(&mut gpu, &rm, &atlas, item.clone(), true, true);

        // Inside the item every pixel is exactly vanilla's.
        let inside_changed = (0..pixels)
            .filter(|&i| !is_magenta(&off.pixels, i) && !on_a_colour_boundary(&off.pixels, i))
            .filter(|&i| off.pixels[i * 4..i * 4 + 3] != on.pixels[i * 4..i * 4 + 3])
            .count();
        // The foil covers the sealed item as it covers vanilla's. (On the side walls it differs
        // slightly: vanilla stretches a wall's UV across its whole run of texels.)
        let foiled = |plain: &Frame, glint: &Frame| {
            (0..pixels)
                .filter(|&i| !is_magenta(&plain.pixels, i))
                .filter(|&i| plain.pixels[i * 4..i * 4 + 3] != glint.pixels[i * 4..i * 4 + 3])
                .count()
        };
        let (foil_off, foil_on) = (foiled(&off, &off_glint), foiled(&on, &on_glint));
        let (before, after) = (pinholes(&off.pixels), pinholes(&on.pixels));
        eprintln!(
            "{name}: pinholes {before} -> {after}, inside changed {inside_changed}, \
             foiled pixels {foil_off} -> {foil_on}"
        );
        if let Some(dir) = &png_dir {
            save_png(dir, name, &off.pixels, &on.pixels);
            save_png(
                dir,
                &format!("{name}_glint"),
                &off_glint.pixels,
                &on_glint.pixels,
            );
        }
        assert_eq!(inside_changed, 0, "{name}: the item's inside changed");
        assert!(
            after <= before,
            "{name}: sealing opened pinholes: {before} -> {after}"
        );
        assert!(
            foil_on * 100 >= foil_off * 98,
            "{name}: the foil lost coverage: {foil_off} -> {foil_on}"
        );
    }

    // In play the item bobs, swings and sits under other FOVs, so the cracks land on different
    // pixels every frame: across a sweep of poses they must close. What a tilted item may still
    // show is real: the item is one texel thick, so at a steep angle the view through a one-texel
    // pocket inside its outline (the bow's) narrows to a sliver of background. A stick and a
    // sword have no such pockets, so on them nothing may stay open.
    for (name, max_left) in [("stick", 0.0), ("iron_sword", 0.02), ("bow", 0.25)] {
        let item = model(name);
        for old_edges in [false, true] {
            OLD_EDGES.with(|old| old.set(old_edges));
            let (mut open_before, mut open_after) = (0, 0);
            for equipped in [1.0f32, 0.97, 0.93, 0.9, 0.85] {
                for swing in [0.0f32, 0.1, 0.3] {
                    for fov in [70.0f32, 85.0] {
                        POSE.with(|pose| pose.set((equipped, swing, fov)));
                        let off = render_held(&mut gpu, &rm, &atlas, item.clone(), false, false);
                        let on = render_held(&mut gpu, &rm, &atlas, item.clone(), false, true);
                        open_before += pinholes(&off.pixels);
                        open_after += pinholes(&on.pixels);
                    }
                }
            }
            POSE.with(|pose| pose.set((1.0, 0.0, 70.0)));
            eprintln!(
                "{name} pose sweep (1.7 edges {old_edges}): pinholes {open_before} -> {open_after}"
            );
            assert!(open_before > 0, "{name}: vanilla shows no cracks to close");
            assert!(
                open_after as f32 <= open_before as f32 * max_left,
                "{name}: the cracks must close (1.7 edges {old_edges}):                  {open_before} -> {open_after}"
            );
        }
    }
    OLD_EDGES.with(|old| old.set(false));
}

/// The vanilla jar, or `None` (said loudly) when it is not here.
fn vanilla_jar() -> Option<PathBuf> {
    let jar = jars_dir()
        .map(|dir| dir.join("versions").join("1.8.9").join("1.8.9.jar"))
        .filter(|jar| jar.is_file());
    if jar.is_none() {
        eprintln!("SKIP: no vanilla jar; set MC_JARS_DIR");
    }
    jar
}

/// The jar's resources, unbaked (to read vanilla textures from).
fn jar_resources(jar: &Path) -> ResourceManager {
    let mut rm = ResourceManager::new();
    rm.push_pack(Box::new(ZipResourcePack::open(jar).expect("open the jar")));
    rm
}

/// Bake and install the jar, with the resource-pack folder `pack` over it. It replaces whatever
/// another test installed (`mc_assets::install` keeps the first install, as the game's start
/// does; a reload replaces it).
fn install_with_pack(jar: &Path, pack: Option<&Path>) -> (ResourceManager, Atlas) {
    let mut rm = jar_resources(jar);
    if let Some(pack) = pack {
        rm.push_pack(Box::new(
            FolderResourcePack::open(pack).expect("open the pack"),
        ));
    }
    let (baked, _report) = mc_assets::bake_all(&rm, 4096).expect("bake");
    let atlas = baked.atlas.clone();
    mc_assets::model::reinstall(baked);
    (rm, atlas)
}

/// Write a resource pack into `dir` with the given item textures: `(name, image, .mcmeta text)`.
fn write_pack(dir: &Path, items: &[(&str, &image::RgbaImage, Option<&str>)]) {
    let textures = dir.join("assets/minecraft/textures/items");
    std::fs::create_dir_all(&textures).expect("pack folders");
    let meta = r#"{"pack":{"pack_format":1,"description":"test"}}"#;
    std::fs::write(dir.join("pack.mcmeta"), meta).expect("pack.mcmeta");
    for (name, image, animation) in items {
        image
            .save(textures.join(format!("{name}.png")))
            .expect("item texture");
        if let Some(animation) = animation {
            std::fs::write(textures.join(format!("{name}.png.mcmeta")), animation)
                .expect("item .mcmeta");
        }
    }
}

/// A vanilla item texture.
fn vanilla_texture(rm: &ResourceManager, name: &str) -> image::RgbaImage {
    let location = mc_assets::ResourceLocation::minecraft(&format!("textures/items/{name}.png"));
    let (rgba, width, height, _) = rm.load_png_rgba(&location).expect("a vanilla texture");
    image::RgbaImage::from_raw(width, height, rgba).expect("RGBA8")
}

fn item(name: &str) -> mc_data::ItemId {
    mc_data::item_by_name(name).expect("a real 1.8.9 item")
}

/// The 24 held poses `(equipped, swing, hand FOV)` the outline checks sweep.
fn pose_sweep() -> Vec<(f32, f32, f32)> {
    [1.0f32, 0.93, 0.85]
        .iter()
        .flat_map(|&equipped| [0.0f32, 0.15, 0.3, 0.5].map(move |swing| (equipped, swing)))
        .flat_map(|(equipped, swing)| [70.0f32, 90.0].map(move |fov| (equipped, swing, fov)))
        .collect()
}

/// Over [`pose_sweep`]: how many pixels vanilla draws are left see-through by the sealed item.
fn opened_over_poses(
    gpu: &mut Gpu,
    rm: &ResourceManager,
    atlas: &Atlas,
    model: &BakedModel,
) -> usize {
    let mut opened = 0;
    for pose in pose_sweep() {
        POSE.with(|p| p.set(pose));
        let off = render_held(gpu, rm, atlas, model.clone(), false, false);
        let on = render_held(gpu, rm, atlas, model.clone(), false, true);
        assert!(on.sealed, "the item is sealed");
        opened += (0..(W * H) as usize)
            .filter(|&i| !is_magenta(&off.pixels, i) && is_magenta(&on.pixels, i))
            .count();
    }
    POSE.with(|p| p.set((1.0, 0.0, 70.0)));
    opened
}

/// A resource pack's animated item whose outline changes: frame 0 is the iron sword, frame 1
/// adds a one-texel glow around it. With frame 0 on screen, the sword's own outline must be
/// walled as the still sword's is: walling only the outline of both frames together left the
/// sword's edges see-through (about 2,000 pixels a pose here).
#[test]
fn an_animated_item_keeps_walls_along_the_outline_on_screen() {
    let _installed = INSTALLED.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(mut gpu) = gpu() else {
        return;
    };
    let Some(jar) = vanilla_jar() else {
        return;
    };
    mc_render::entity::item::pin_item_glint_clock(Some(1_234));
    let sword = item("iron_sword");

    // The still sword: the outline's own sub-pixel give and take is the baseline.
    let (rm, atlas) = install_with_pack(&jar, None);
    let still = opened_over_poses(&mut gpu, &rm, &atlas, mc_assets::item_model_for(sword));

    let plain = vanilla_texture(&rm, "iron_sword");
    let (w, h) = plain.dimensions();
    let solid = |x: i64, y: i64| {
        (0..i64::from(w)).contains(&x)
            && (0..i64::from(h)).contains(&y)
            && plain.get_pixel(x as u32, y as u32)[3] > 0
    };
    let glow = image::RgbaImage::from_fn(w, h, |x, y| {
        let (x, y) = (i64::from(x), i64::from(y));
        let ring = !solid(x, y)
            && [(1, 0), (-1, 0), (0, 1), (0, -1)]
                .iter()
                .any(|(dx, dy)| solid(x + dx, y + dy));
        if ring {
            image::Rgba([120, 200, 255, 255])
        } else {
            *plain.get_pixel(x as u32, y as u32)
        }
    });
    let strip = image::RgbaImage::from_fn(w, h * 2, |x, y| {
        if y < h {
            *plain.get_pixel(x, y)
        } else {
            *glow.get_pixel(x, y - h)
        }
    });
    let pack = tempfile::tempdir().expect("a temporary pack folder");
    let animation = r#"{"animation":{"frametime":10}}"#;
    write_pack(pack.path(), &[("iron_sword", &strip, Some(animation))]);
    let (rm, atlas) = install_with_pack(&jar, Some(pack.path()));
    let model = mc_assets::item_model_for(sword);
    let frames = mc_assets::model::sprite_frames_at_uv(&model.particle_uv.expect("a sprite"))
        .map(|(frames, _, _)| frames.len());
    assert_eq!(frames, Some(2), "the pack's sword is animated");
    let animated = opened_over_poses(&mut gpu, &rm, &atlas, model);
    eprintln!(
        "pixels left see-through over {} poses: still sword {still}, animated sword {animated}",
        pose_sweep().len()
    );
    assert!(
        animated <= still * 2 + 100,
        "the animated sword's edges opened: {still} -> {animated}"
    );
}

/// An HD resource pack's swords: the 32x32 one is sealed; the 128x128 and 512x512 ones, whose
/// closed mesh would pass the quad budget, keep vanilla's mesh, pixel for pixel.
#[test]
fn hd_items_past_the_quad_budget_keep_vanillas_mesh() {
    let _installed = INSTALLED.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(mut gpu) = gpu() else {
        return;
    };
    let Some(jar) = vanilla_jar() else {
        return;
    };
    let vanilla = jar_resources(&jar);
    // (item, its texture, how many times 16x16, sealed)
    let swords = [
        ("golden_sword", "gold_sword", 2u32, true),
        ("iron_sword", "iron_sword", 8, false),
        ("diamond_sword", "diamond_sword", 32, false),
    ];
    let textures: Vec<(&str, image::RgbaImage)> = swords
        .iter()
        .map(|&(_, texture, scale, _)| {
            let plain = vanilla_texture(&vanilla, texture);
            let (w, h) = (plain.width() * scale, plain.height() * scale);
            let hd = image::imageops::resize(&plain, w, h, image::imageops::FilterType::Nearest);
            (texture, hd)
        })
        .collect();
    let pack = tempfile::tempdir().expect("a temporary pack folder");
    let items: Vec<_> = textures
        .iter()
        .map(|(name, image)| (*name, image, None::<&str>))
        .collect();
    write_pack(pack.path(), &items);
    let (rm, atlas) = install_with_pack(&jar, Some(pack.path()));
    mc_render::entity::item::pin_item_glint_clock(Some(1_234));
    for (name, _, scale, sealed) in swords {
        let model = mc_assets::item_model_for(item(name)).clone();
        for glint in [false, true] {
            let off = render_held(&mut gpu, &rm, &atlas, model.clone(), glint, false);
            let on = render_held(&mut gpu, &rm, &atlas, model.clone(), glint, true);
            let size = 16 * scale;
            assert_eq!(on.sealed, sealed, "{name} at {size}x{size}");
            if !sealed {
                assert!(
                    off.pixels == on.pixels,
                    "{name} at {size}x{size}: vanilla's mesh, so vanilla's pixels"
                );
            }
        }
    }
}

/// Draw `handle`'s phase once over magenta and read the frame back.
fn render_phase(gpu: &mut Gpu, handle: &Handle) -> Vec<u8> {
    let mut camera = Camera::default();
    camera.set_viewport(W, H);
    camera.hand_fov = 70.0;
    let mut phases = PhaseList::new();
    phases.clear_color = wgpu::Color {
        r: 1.0,
        g: 0.0,
        b: 1.0,
        a: 1.0,
    };
    phases.insert(PhaseOrder::FIRST_PERSON, Box::new(handle.clone()));
    let frame = gpu.acquire().expect("acquire offscreen frame");
    phases.render(gpu, frame.view(), &camera, 0.0);
    gpu.read_pixels().expect("readback")
}

/// Latch `model` in `handle`'s phase, as the client does at an equip swap, and draw it.
fn hold(gpu: &mut Gpu, handle: &Handle, model: &BakedModel) -> Vec<u8> {
    handle
        .0
        .borrow_mut()
        .set_item_model(Some(model.clone()), model.gui_3d);
    let pixels = render_phase(gpu, handle);
    assert!(handle.0.borrow().item_drawn_with_sealed_edges());
    pixels
}

/// One phase holding items in turn, as in play: switching back to an item, or a bow drawing
/// through its stages again, reuses the kept sealed mesh (the same pixels, nothing more kept);
/// turning the option off draws vanilla's mesh and drops every copy.
#[test]
fn holding_an_item_again_reuses_its_sealed_mesh() {
    let _installed = INSTALLED.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(mut gpu) = gpu() else {
        return;
    };
    let Some(jar) = vanilla_jar() else {
        return;
    };
    let (rm, atlas) = install_with_pack(&jar, None);
    mc_render::entity::item::pin_item_glint_clock(Some(1_234));
    let mut phase = FirstPersonPhase::new(&gpu);
    phase.set_atlas(&gpu, &atlas);
    phase.load_glint_texture(&gpu, &rm);
    phase.render_state.prev_equipped_progress = 1.0;
    phase.render_state.equipped_progress = 1.0;
    phase.seal_item_edges = true;
    let handle = Handle(Rc::new(RefCell::new(phase)));
    let kept = |handle: &Handle| handle.0.borrow().sealed_models_kept();

    let sword = mc_assets::item_model_for(item("iron_sword")).clone();
    let pickaxe = mc_assets::item_model_for(item("diamond_pickaxe")).clone();
    let first = hold(&mut gpu, &handle, &sword);
    let _ = hold(&mut gpu, &handle, &pickaxe);
    let again = hold(&mut gpu, &handle, &sword);
    assert!(first == again, "the kept sword draws as it did first");
    assert_eq!(kept(&handle), 2);

    let bow = item("bow");
    let stages: Vec<BakedModel> = std::iter::once(mc_assets::item_model_for(bow).clone())
        .chain((1..=3u16).map(|stage| mc_assets::item_model_for_variant(bow, stage).clone()))
        .collect();
    let drawn: Vec<Vec<u8>> = stages
        .iter()
        .map(|stage| hold(&mut gpu, &handle, stage))
        .collect();
    let redrawn: Vec<Vec<u8>> = stages
        .iter()
        .map(|stage| hold(&mut gpu, &handle, stage))
        .collect();
    assert!(
        drawn == redrawn,
        "a second draw of the bow reuses its stages"
    );
    assert_eq!(kept(&handle), 2 + stages.len());

    handle.0.borrow_mut().seal_item_edges = false;
    let _ = render_phase(&mut gpu, &handle);
    assert!(!handle.0.borrow().item_drawn_with_sealed_edges());
    assert_eq!(kept(&handle), 0, "off: the copies are dropped");
}
