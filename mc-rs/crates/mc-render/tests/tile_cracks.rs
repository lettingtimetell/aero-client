//! The tile entities' breaking cracks (`TilePhase::push_crack`, `TileCracks`) in isolation: one
//! camera-facing quad, a crack sheet of the test's own, every number worked out by hand.
//!
//! java: `RenderGlobal.preRenderDamagedBlocks:1797-1807` around the tile entity renderers:
//! `tryBlendFuncSeparate(774, 768, 1, 0)`, `doPolygonOffset(-3, -3)`, `alphaFunc(516, 0.1)`, under
//! the standard item lighting and the tile entity's lightmap; the sheet is a `SimpleTexture`, so
//! it repeats and is not filtered. `mc-client`'s `tile_crack_tests.rs` compares whole chests,
//! signs and skulls with a model of that pipeline, pixel for pixel.
//!
//! Skips cleanly with no GPU adapter.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::rc::Rc;

use mc_assets::{ResourceLocation, ResourceManager, ResourcePack};
use mc_render::entity::tilepass::{
    crack_blend_state, CrackFaces, TileBlend, DESTROY_STAGE_TEXTURES, NO_PACKED_LIGHT,
};
use mc_render::entity::{NameplatePass, NameplatePhase, NameplateVertex, TilePhase, TileVertex};
use mc_render::sky::lightmap::{Lightmap, LightmapParams};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, PhaseOrder, RenderError, RenderPhase};

const SIDE: u32 = 64;
/// `enableStandardItemLighting` on a face turned to a camera that looks south:
/// `0.4 + 0.6 * 0.7 / |(0.2, 1, -0.7)|`.
const SOUTHWARD: f32 = 0.4 + 0.6 * 0.565_916_5;

fn headless() -> Option<Gpu> {
    match Gpu::headless(
        SIDE,
        SIDE,
        GpuOptions {
            vsync: false,
            sample_count: 1,
            low_power: false,
        },
    ) {
        Ok(gpu) => Some(gpu),
        Err(RenderError::NoAdapter) => {
            eprintln!("skip: no wgpu adapter available on this machine");
            None
        }
        Err(error) => panic!("headless context creation failed: {error}"),
    }
}

/// A pack of files in memory.
struct Pack(HashMap<String, Vec<u8>>);

impl ResourcePack for Pack {
    fn open(&self, l: &ResourceLocation) -> Option<Box<dyn Read>> {
        let bytes = self.0.get(&l.path)?.clone();
        Some(Box::new(Cursor::new(bytes)))
    }

    fn contains(&self, l: &ResourceLocation) -> bool {
        self.0.contains_key(&l.path)
    }

    fn namespaces(&self) -> Vec<String> {
        vec!["minecraft".to_owned()]
    }
}

fn png(width: u32, texels: &[[u8; 4]]) -> Vec<u8> {
    let height = texels.len() as u32 / width;
    let image = image::RgbaImage::from_raw(width, height, texels.concat()).expect("a full sheet");
    let mut bytes = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
        .expect("PNG");
    bytes
}

fn resources(files: &[(&str, Vec<u8>)]) -> ResourceManager {
    let mut manager = ResourceManager::new();
    manager.push_pack(Box::new(Pack(
        files
            .iter()
            .map(|(path, bytes)| ((*path).to_owned(), bytes.clone()))
            .collect(),
    )));
    manager
}

/// The client registers its phases through a shared handle; so does this.
struct Tiles(Rc<RefCell<TilePhase>>);

impl RenderPhase for Tiles {
    fn name(&self) -> &'static str {
        "tile entities"
    }

    fn record(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        cam: &Camera,
    ) {
        self.0.borrow_mut().record(gpu, enc, view, cam);
    }
}

/// A two-block square, two blocks south of the eye and facing it, counter-clockwise on screen.
/// `uv` is the texture coordinate of its bottom right corner (the top left one is 0, 0).
fn quad(z: f32, uv: f32, light: f32, packed_light: u32) -> Vec<TileVertex> {
    // Looking south, east is on the left.
    let corner = |x: f32, y: f32, u: f32, v: f32| TileVertex {
        pos: [x, y, z],
        uv: [u, v],
        normal: [0.0, 0.0, -1.0],
        light,
        packed_light,
        ..TileVertex::default()
    };
    let [bl, br, tr, tl] = [
        corner(1.0, -1.0, 0.0, uv),
        corner(-1.0, -1.0, uv, uv),
        corner(-1.0, 1.0, uv, 0.0),
        corner(1.0, 1.0, 0.0, 0.0),
    ];
    vec![bl, br, tr, bl, tr, tl]
}

/// The camera that sees exactly the quad at z 2: the half height is one block at two blocks.
fn camera() -> Camera {
    let mut camera = Camera {
        fov: (2.0 * (0.5_f32).atan()).to_degrees(),
        ..Camera::default()
    };
    camera.set_viewport(SIDE, SIDE);
    camera.update();
    camera
}

fn render(gpu: &mut Gpu, mut phases: PhaseList) -> Vec<u8> {
    phases.clear_color = wgpu::Color::BLACK;
    let frame = gpu.acquire().expect("an offscreen frame");
    phases.render(gpu, frame.view(), &camera(), 0.0);
    frame.present(&gpu.queue);
    gpu.read_pixels().expect("the frame's pixels")
}

fn phases(tiles: &Rc<RefCell<TilePhase>>) -> PhaseList {
    let mut phases = PhaseList::new();
    phases.insert(PhaseOrder::ENTITIES, Box::new(Tiles(Rc::clone(tiles))));
    TilePhase::install_cracks(tiles, &mut phases);
    phases
}

/// The pixel in the middle of cell `(x, y)` of a `cells`-by-`cells` grid over the frame.
fn cell(frame: &[u8], cells: u32, x: u32, y: u32) -> [u8; 4] {
    let at = |v: u32| (v * 2 + 1) * SIDE / (cells * 2);
    let i = ((at(y) * SIDE + at(x)) * 4) as usize;
    [frame[i], frame[i + 1], frame[i + 2], frame[i + 3]]
}

fn near(got: [u8; 4], want: [f32; 3]) -> bool {
    (0..3).all(|c| (f32::from(got[c]) - want[c] * 255.0).abs() <= 1.0)
}

const BASE: [u8; 4] = [200, 150, 40, 255];
/// A four-by-four sheet: vanilla's two crack colours, a texel just above the alpha test, one just
/// under it, vanilla's alpha-1 white between the cracks, and colours of their own.
const SHEET: [[u8; 4]; 16] = [
    [61, 61, 61, 255],
    [155, 155, 155, 255],
    [255, 255, 255, 1],
    [90, 200, 30, 255],
    [10, 60, 240, 26],
    [10, 60, 240, 25],
    [255, 255, 255, 255],
    [0, 0, 0, 255],
    [61, 155, 61, 255],
    [128, 128, 128, 255],
    [255, 255, 255, 0],
    [1, 2, 3, 255],
    [200, 100, 50, 255],
    [155, 155, 155, 128],
    [40, 80, 120, 255],
    [255, 0, 255, 255],
];

fn unit(v: u8) -> f32 {
    f32::from(v) / 255.0
}

/// What vanilla's state leaves of `base` under `texel`, with `lit` the lighting times the lightmap.
fn blended(base: [f32; 3], texel: [u8; 4], lit: [f32; 3]) -> [f32; 3] {
    if unit(texel[3]) <= 0.1 {
        return base;
    }
    std::array::from_fn(|c| (2.0 * unit(texel[c]) * lit[c] * base[c]).min(1.0))
}

#[test]
fn a_crack_multiplies_by_twice_its_lit_colour_and_keeps_the_alpha_test() {
    let Some(mut gpu) = headless() else { return };
    let resources = resources(&[(DESTROY_STAGE_TEXTURES[3], png(4, &SHEET))]);
    for light in [1.0_f32, 0.4] {
        let mut phase = TilePhase::new(&gpu);
        phase.upload_texture(&gpu, "base", &BASE, 1, 1);
        assert!(phase.load_crack_texture(&gpu, &resources, 3));
        phase.begin();
        let surface = quad(2.0, 1.0, light, NO_PACKED_LIGHT);
        phase.push("base", &surface);
        phase.push_crack(3, CrackFaces::Front, 0, &surface);
        phase.finish(&gpu);
        assert_eq!(phase.crack_counts(), (6, 1));
        let tiles = Rc::new(RefCell::new(phase));
        let frame = render(&mut gpu, phases(&tiles));
        let lit = SOUTHWARD * light;
        let base: [f32; 3] = std::array::from_fn(|c| unit(BASE[c]) * lit);
        for (index, &texel) in SHEET.iter().enumerate() {
            let (x, y) = (index as u32 % 4, index as u32 / 4);
            let got = cell(&frame, 4, x, y);
            let want = blended(base, texel, [lit; 3]);
            assert!(
                near(got, want),
                "light {light}, texel {x},{y} {texel:?}: {got:?}, not {want:?}"
            );
        }
        // `GL_ONE, GL_ZERO` for the alpha: what is drawn leaves its own alpha behind.
        assert_eq!(cell(&frame, 4, 1, 3)[3], 128);
        assert_eq!(cell(&frame, 4, 0, 0)[3], 255);
    }
}

/// The crack is lit by the same lightmap texel as the surface under it, channel by channel.
#[test]
fn a_crack_takes_the_coloured_lightmap_of_its_tile_entity() {
    let Some(mut gpu) = headless() else { return };
    let resources = resources(&[(DESTROY_STAGE_TEXTURES[0], png(1, &[[155, 155, 155, 255]]))]);
    let table = Lightmap::generate(LightmapParams {
        sun_brightness: 0.3,
        ..LightmapParams::default()
    });
    for (sky, block) in [(15_u8, 0_u8), (4, 9), (0, 14)] {
        let packed = u32::from(sky) << 20 | u32::from(block) << 4;
        let texel = table.sample(sky, block);
        let mut phase = TilePhase::new(&gpu);
        phase.set_lightmap(&gpu, &table);
        phase.upload_texture(&gpu, "base", &[255, 255, 255, 255], 1, 1);
        assert!(phase.load_crack_texture(&gpu, &resources, 0));
        phase.begin();
        let surface = quad(2.0, 1.0, 1.0, packed);
        phase.push("base", &surface);
        phase.push_crack(0, CrackFaces::Front, 0, &surface);
        phase.finish(&gpu);
        let tiles = Rc::new(RefCell::new(phase));
        let frame = render(&mut gpu, phases(&tiles));
        let lit: [f32; 3] = std::array::from_fn(|c| unit(texel[c]) * SOUTHWARD);
        let want = blended(lit, [155, 155, 155, 255], lit);
        let got = cell(&frame, 4, 2, 2);
        assert!(
            near(got, want),
            "sky {sky}, block {block}: {got:?}, not {want:?}"
        );
    }
}

/// `GL_REPEAT` on both axes and `GL_NEAREST`: the texture matrix runs the sheet four or eight
/// times over a model's own sheet, and a clamp would draw its last texel instead.
#[test]
fn the_crack_sheet_repeats_and_is_not_filtered() {
    let Some(mut gpu) = headless() else { return };
    let resources = resources(&[(
        DESTROY_STAGE_TEXTURES[9],
        png(
            2,
            &[
                [61, 61, 61, 255],
                [155, 155, 155, 255],
                [200, 100, 50, 255],
                [255, 255, 255, 1],
            ],
        ),
    )]);
    let mut phase = TilePhase::new(&gpu);
    phase.upload_texture(&gpu, "base", &BASE, 1, 1);
    assert!(phase.load_crack_texture(&gpu, &resources, 9));
    phase.begin();
    phase.push("base", &quad(2.0, 1.0, 1.0, NO_PACKED_LIGHT));
    // Four sheets across, eight texels.
    phase.push_crack(
        9,
        CrackFaces::Front,
        0,
        &quad(2.0, 4.0, 1.0, NO_PACKED_LIGHT),
    );
    phase.finish(&gpu);
    let tiles = Rc::new(RefCell::new(phase));
    let frame = render(&mut gpu, phases(&tiles));
    let base: [f32; 3] = std::array::from_fn(|c| unit(BASE[c]) * SOUTHWARD);
    let texels = [
        [[61, 61, 61, 255], [155, 155, 155, 255]],
        [[200, 100, 50, 255], [255, 255, 255, 1]],
    ];
    for y in 0..8 {
        for x in 0..8 {
            let texel = texels[y as usize % 2][x as usize % 2];
            let want = blended(base, texel, [SOUTHWARD; 3]);
            let got = cell(&frame, 8, x, y);
            assert!(near(got, want), "texel {x},{y}: {got:?}, not {want:?}");
        }
    }
}

/// `GL_CULL_FACE` for chests and signs; `disableCull()` for skulls.
#[test]
fn a_crack_is_drawn_on_the_faces_its_renderer_draws() {
    let Some(mut gpu) = headless() else { return };
    let resources = resources(&[(DESTROY_STAGE_TEXTURES[1], png(1, &[[61, 61, 61, 255]]))]);
    let front = quad(2.0, 1.0, 1.0, NO_PACKED_LIGHT);
    // The same face wound the other way: its back is to the camera.
    let back: Vec<TileVertex> = front.chunks(3).flat_map(|t| [t[0], t[2], t[1]]).collect();
    for (faces, surface, drawn) in [
        (CrackFaces::Front, &front, true),
        (CrackFaces::Front, &back, false),
        (CrackFaces::Both, &front, true),
        (CrackFaces::Both, &back, true),
    ] {
        let mut phase = TilePhase::new(&gpu);
        phase.upload_texture(&gpu, "base", &BASE, 1, 1);
        assert!(phase.load_crack_texture(&gpu, &resources, 1));
        phase.begin();
        phase.push("base", &front);
        phase.push_crack(1, faces, 0, surface);
        phase.finish(&gpu);
        let tiles = Rc::new(RefCell::new(phase));
        let frame = render(&mut gpu, phases(&tiles));
        let base: [f32; 3] = std::array::from_fn(|c| unit(BASE[c]) * SOUTHWARD);
        let want = if drawn {
            blended(base, [61, 61, 61, 255], [SOUTHWARD; 3])
        } else {
            base
        };
        let got = cell(&frame, 4, 1, 1);
        assert!(near(got, want), "{faces:?}: {got:?}, not {want:?}");
    }
}

/// One crack per breaker, in the order they were queued, each into what the last one left: the
/// light texel first may saturate, the dark one first may not.
#[test]
fn cracks_multiply_one_after_another_in_queue_order() {
    let Some(mut gpu) = headless() else { return };
    let resources = resources(&[
        (DESTROY_STAGE_TEXTURES[2], png(1, &[[255, 255, 255, 255]])),
        (DESTROY_STAGE_TEXTURES[7], png(1, &[[61, 61, 61, 255]])),
    ]);
    let surface = quad(2.0, 1.0, 1.0, NO_PACKED_LIGHT);
    let base = [unit(200) * SOUTHWARD; 3];
    let white = [255, 255, 255, 255];
    let dark = [61, 61, 61, 255];
    for stages in [vec![2, 7], vec![7, 2], vec![7, 7], vec![2, 2, 7]] {
        let mut phase = TilePhase::new(&gpu);
        phase.upload_texture(&gpu, "base", &[200, 200, 200, 255], 1, 1);
        phase.begin();
        phase.push("base", &surface);
        let mut want = base;
        for &stage in &stages {
            assert!(phase.load_crack_texture(&gpu, &resources, stage));
            phase.push_crack(stage, CrackFaces::Front, 0, &surface);
            let texel = if stage == 2 { white } else { dark };
            want = blended(want, texel, [SOUTHWARD; 3]);
            // The target holds eight bits between two draws.
            want = want.map(|v| (v * 255.0).round() / 255.0);
        }
        phase.finish(&gpu);
        let tiles = Rc::new(RefCell::new(phase));
        let frame = render(&mut gpu, phases(&tiles));
        let got = cell(&frame, 4, 1, 1);
        assert!(near(got, want), "{stages:?}: {got:?}, not {want:?}");
    }
}

/// java: `renderEntities` draws every tile entity, then the cracks: one queued before another
/// tile entity still lands after it, and never on one that is in front.
#[test]
fn cracks_come_after_every_tile_entity_and_behind_what_hides_them() {
    let Some(mut gpu) = headless() else { return };
    let resources = resources(&[(DESTROY_STAGE_TEXTURES[4], png(1, &[[61, 61, 61, 255]]))]);
    let surface = quad(2.0, 1.0, 1.0, NO_PACKED_LIGHT);
    let base: [f32; 3] = std::array::from_fn(|c| unit(BASE[c]) * SOUTHWARD);
    // A moving piston's translucent carrier over the same surface is drawn first, whatever the
    // order they were queued in.
    let mut phase = TilePhase::new(&gpu);
    phase.upload_texture(&gpu, "base", &BASE, 1, 1);
    phase.upload_texture(&gpu, "glass", &[255, 255, 255, 128], 1, 1);
    assert!(phase.load_crack_texture(&gpu, &resources, 4));
    phase.begin();
    phase.push("base", &surface);
    phase.push_crack(4, CrackFaces::Front, 0, &surface);
    phase.push_blended("glass", TileBlend::Translucent, &surface);
    phase.finish(&gpu);
    let tiles = Rc::new(RefCell::new(phase));
    let frame = render(&mut gpu, phases(&tiles));
    let under: [f32; 3] = std::array::from_fn(|c| base[c] + (1.0 - base[c]) * unit(128));
    let under = under.map(|v| (v * 255.0).round() / 255.0);
    let want = blended(under, [61, 61, 61, 255], [SOUTHWARD; 3]);
    let got = cell(&frame, 4, 1, 1);
    assert!(near(got, want), "after the carrier: {got:?}, not {want:?}");

    // Something nearer hides it.
    let mut phase = TilePhase::new(&gpu);
    phase.upload_texture(&gpu, "base", &BASE, 1, 1);
    phase.upload_texture(&gpu, "wall", &[255, 255, 255, 255], 1, 1);
    assert!(phase.load_crack_texture(&gpu, &resources, 4));
    phase.begin();
    phase.push("base", &surface);
    phase.push("wall", &quad(1.75, 1.0, 1.0, NO_PACKED_LIGHT));
    phase.push_crack(4, CrackFaces::Front, 0, &surface);
    phase.finish(&gpu);
    let tiles = Rc::new(RefCell::new(phase));
    let frame = render(&mut gpu, phases(&tiles));
    let got = cell(&frame, 4, 1, 1);
    assert!(near(got, [SOUTHWARD; 3]), "hidden: {got:?}");

    // Sign text (the name tag phase's, 345) is under the crack, as `TileEntitySignRenderer` draws
    // it before the damaged-block loop.
    let mut phase = TilePhase::new(&gpu);
    phase.upload_texture(&gpu, "base", &BASE, 1, 1);
    assert!(phase.load_crack_texture(&gpu, &resources, 4));
    phase.begin();
    phase.push("base", &surface);
    phase.push_crack(4, CrackFaces::Front, 0, &surface);
    phase.finish(&gpu);
    let tiles = Rc::new(RefCell::new(phase));
    let mut text = NameplatePhase::new(&gpu);
    text.begin();
    let ink: Vec<NameplateVertex> = quad(1.99, 1.0, 1.0, NO_PACKED_LIGHT)
        .iter()
        .map(|v| NameplateVertex {
            pos: v.pos,
            color: [0.2, 0.4, 0.8, 1.0],
        })
        .collect();
    text.push(NameplatePass::SignText, &ink);
    text.finish(&gpu);
    let mut list = phases(&tiles);
    list.insert(PhaseOrder(345), Box::new(text));
    let frame = render(&mut gpu, list);
    let want = blended([0.2, 0.4, 0.8], [61, 61, 61, 255], [SOUTHWARD; 3]);
    let got = cell(&frame, 4, 1, 1);
    assert!(near(got, want), "over the text: {got:?}, not {want:?}");
}

/// The order is vanilla's: after the name tags and the sign text, before the selection box and
/// the ordinary blocks' cracks.
#[test]
fn the_cracks_record_between_the_sign_text_and_the_block_overlay() {
    assert!(TilePhase::CRACK_ORDER > PhaseOrder::ENTITIES);
    assert!(TilePhase::CRACK_ORDER > PhaseOrder::AMBIENT_OCCLUSION);
    assert!(TilePhase::CRACK_ORDER > PhaseOrder(345), "the sign text");
    assert!(TilePhase::CRACK_ORDER < PhaseOrder::BLOCK_OVERLAY);
    assert!(PhaseOrder::BLOCK_OVERLAY < PhaseOrder::PARTICLES);
    assert!(PhaseOrder::BLOCK_OVERLAY < PhaseOrder::TERRAIN_TRANSLUCENT);
}

/// A server can name any number of breakers: the queue stops at a size every device's buffers
/// allow, instead of failing there.
#[test]
fn a_flood_of_cracks_stops_before_the_buffer_does() {
    let Some(gpu) = headless() else { return };
    let resources = resources(&[(DESTROY_STAGE_TEXTURES[0], png(1, &[[61, 61, 61, 255]]))]);
    let mut phase = TilePhase::new(&gpu);
    assert!(phase.load_crack_texture(&gpu, &resources, 0));
    let chest = quad(2.0, 1.0, 1.0, NO_PACKED_LIGHT)[..6].repeat(18);
    phase.begin();
    for _ in 0..100_000 {
        phase.push_crack(0, CrackFaces::Front, 0, &chest);
    }
    let (vertices, draws) = phase.crack_counts();
    assert!(
        (1_000_000..=1 << 20).contains(&vertices),
        "{vertices} vertices queued"
    );
    assert_eq!(draws, 1);
    phase.finish(&gpu);
}

/// java: `TextureManager.loadTexture` binds `TextureUtil.missingTexture` for a sheet it cannot
/// read; an illegal stage draws nothing; nothing mined costs no phase.
#[test]
fn a_missing_sheet_an_illegal_stage_and_no_crack_at_all() {
    let Some(mut gpu) = headless() else { return };
    let surface = quad(2.0, 1.0, 1.0, NO_PACKED_LIGHT);
    let nothing = resources(&[]);
    let mut phase = TilePhase::new(&gpu);
    phase.upload_texture(&gpu, "base", &BASE, 1, 1);
    assert!(!phase.load_crack_texture(&gpu, &nothing, 5));
    assert!(!phase.load_crack_texture(&gpu, &nothing, 10));
    phase.begin();
    phase.push("base", &surface);
    phase.push_crack(10, CrackFaces::Front, 0, &surface);
    phase.push_crack(255, CrackFaces::Front, 0, &surface);
    phase.push_crack(5, CrackFaces::Front, 0, &[]);
    assert_eq!(phase.crack_counts(), (0, 0));
    phase.push_crack(5, CrackFaces::Front, 0, &surface);
    phase.finish(&gpu);
    let tiles = Rc::new(RefCell::new(phase));
    let frame = render(&mut gpu, phases(&tiles));
    let base: [f32; 3] = std::array::from_fn(|c| unit(BASE[c]) * SOUTHWARD);
    // The checkerboard: 0xF800F8 in the top left eighth, black beside it.
    let want = blended(base, [0xF8, 0, 0xF8, 255], [SOUTHWARD; 3]);
    assert!(
        near(cell(&frame, 2, 0, 0), want),
        "{:?}",
        cell(&frame, 2, 0, 0)
    );
    assert!(near(cell(&frame, 2, 1, 0), [0.0; 3]));

    tiles.borrow_mut().begin();
    tiles.borrow_mut().push("base", &surface);
    tiles.borrow_mut().finish(&gpu);
    let mut list = phases(&tiles);
    assert_eq!(list.names().last(), Some("tile entity cracks"));
    list.remove_named("tile entities");
    let frame = render(&mut gpu, list);
    assert!(
        frame.chunks(4).all(|p| p[..3] == [0, 0, 0]),
        "the last frame's cracks are gone"
    );
}

#[test]
fn the_crack_blend_is_try_blend_func_separate_774_768_1_0() {
    let blend = crack_blend_state();
    assert_eq!(blend.color.src_factor, wgpu::BlendFactor::Dst);
    assert_eq!(blend.color.dst_factor, wgpu::BlendFactor::Src);
    assert_eq!(blend.color.operation, wgpu::BlendOperation::Add);
    assert_eq!(blend.alpha.src_factor, wgpu::BlendFactor::One);
    assert_eq!(blend.alpha.dst_factor, wgpu::BlendFactor::Zero);
    assert_eq!(blend.alpha.operation, wgpu::BlendOperation::Add);
}
