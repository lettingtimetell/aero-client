//! Items drawn from shapes the graphics card keeps (`mc_render::entity::item_shape`) against the
//! same items worked out corner by corner, on a real GPU with real item models: the 1.8.9 jar's
//! own, and a pack whose swords, bow and potion are 32x32 or 128x128.
//!
//! * The player's own hand: vanilla's mesh, 1.7's edges and the closed mesh, plain and enchanted,
//!   across equip, swing, block and bow poses, with the two halves of a tinted potion.
//!
//! Every byte must be equal. Skips (loudly) without a wgpu adapter or the vanilla jar; set
//! `MC_JARS_DIR`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Mutex, PoisonError};

use mc_assets::{Atlas, BakedModel, FolderResourcePack, ResourceManager, ZipResourcePack};
use mc_render::entity::item::pin_item_glint_clock;
use mc_render::entity::item_shape::set_min_faces;
use mc_render::pipeline::{FirstPersonPhase, FirstPersonUseAction};
use mc_render::sky::lightmap::LightmapParams;
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, PhaseOrder, RenderError, RenderPhase};

const W: u32 = 640;
const H: u32 = 360;
/// The foil scrolls with the wall clock: pinned, at a time as large as the real one's.
const TIME_MS: u64 = 1_730_000_123_456;

/// The installed models, the smallest shape and the foil's clock are the whole program's.
static INSTALLED: Mutex<()> = Mutex::new(());

fn gpu(sample_count: u32) -> Option<Gpu> {
    let options = GpuOptions {
        vsync: false,
        sample_count,
        low_power: false,
    };
    match Gpu::headless(W, H, options) {
        Ok(gpu) => Some(gpu),
        Err(RenderError::NoAdapter) => {
            eprintln!("SKIP: no wgpu adapter available on this machine");
            None
        }
        Err(error) => panic!("headless context creation failed: {error}"),
    }
}

/// The vanilla jar, or `None` (said loudly) when it is not here.
fn vanilla_jar() -> Option<PathBuf> {
    let jar = std::env::var_os("MC_JARS_DIR")
        .map(|dir| PathBuf::from(dir).join("versions/1.8.9/1.8.9.jar"))
        .filter(|jar| jar.is_file());
    if jar.is_none() {
        eprintln!("SKIP: no vanilla jar; set MC_JARS_DIR");
    }
    jar
}

/// Bake and install the jar with a pack over it: these item textures, enlarged this many times.
fn install(jar: &Path, enlarged: &[(&str, u32)]) -> (ResourceManager, Atlas) {
    let mut rm = ResourceManager::new();
    rm.push_pack(Box::new(ZipResourcePack::open(jar).expect("open the jar")));
    let pack = tempfile::tempdir().expect("a temporary pack folder");
    let textures = pack.path().join("assets/minecraft/textures/items");
    std::fs::create_dir_all(&textures).expect("pack folders");
    let meta = r#"{"pack":{"pack_format":1,"description":"test"}}"#;
    std::fs::write(pack.path().join("pack.mcmeta"), meta).expect("pack.mcmeta");
    for &(name, scale) in enlarged {
        let location = mc_assets::ResourceLocation::minecraft(format!("textures/items/{name}.png"));
        let (rgba, w, h, _) = rm.load_png_rgba(&location).expect("a vanilla texture");
        let plain = image::RgbaImage::from_raw(w, h, rgba).expect("RGBA8");
        // A sharp picture has an outline as fine as its texels, and so an edge in most rows and
        // columns: move every row by its own few texels. Every texel gets its own shade, so that a
        // corner in the wrong place shows inside a face too.
        let sharp = image::RgbaImage::from_fn(w * scale, h * scale, |x, y| {
            let moved = if scale >= 8 { x + y * 5 % 7 } else { x };
            let Some(&(mut texel)) = plain.get_pixel_checked(moved / scale, y / scale) else {
                return image::Rgba([0; 4]);
            };
            for channel in &mut texel.0[..3] {
                *channel = channel.saturating_sub(((x * 7 + y * 13) % 32) as u8);
            }
            texel
        });
        sharp
            .save(textures.join(format!("{name}.png")))
            .expect("item texture");
    }
    rm.push_pack(Box::new(
        FolderResourcePack::open(pack.path()).expect("open the pack"),
    ));
    let (baked, _report) = mc_assets::bake_all(&rm, 8192).expect("bake");
    let atlas = baked.atlas.clone();
    mc_assets::model::reinstall(baked);
    (rm, atlas)
}

const PACK: [(&str, u32); 8] = [
    ("iron_sword", 8),
    ("diamond_sword", 2),
    ("bow_standby", 8),
    ("bow_pulling_0", 8),
    ("bow_pulling_1", 8),
    ("bow_pulling_2", 8),
    ("potion_bottle_drinkable", 8),
    ("potion_overlay", 8),
];

fn item(name: &str) -> mc_data::ItemId {
    mc_data::item_by_name(name).expect("a real 1.8.9 item")
}

/// The client's `Shared`: the list owns one handle, the test keeps the other.
struct Handle<P>(Rc<RefCell<P>>);

impl<P: RenderPhase> RenderPhase for Handle<P> {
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
        "test"
    }

    fn enabled(&self) -> bool {
        self.0.borrow().enabled()
    }
}

fn draw<P: RenderPhase + 'static>(
    gpu: &mut Gpu,
    phase: &Rc<RefCell<P>>,
    order: PhaseOrder,
    camera: &Camera,
) -> Vec<u8> {
    let mut phases = PhaseList::new();
    phases.clear_color = wgpu::Color {
        r: 0.4,
        g: 0.5,
        b: 0.6,
        a: 1.0,
    };
    phases.insert(order, Box::new(Handle(phase.clone())));
    let frame = gpu.acquire().expect("acquire offscreen frame");
    phases.render(gpu, frame.view(), camera, 0.0);
    frame.present(&gpu.queue);
    gpu.read_pixels().expect("readback")
}

/// Differing pixels and the largest difference of one channel.
fn difference(a: &[u8], b: &[u8]) -> (usize, u8) {
    assert_eq!(a.len(), b.len());
    a.chunks_exact(4)
        .zip(b.chunks_exact(4))
        .filter(|(a, b)| a != b)
        .fold((0, 0), |(count, most), (a, b)| {
            let most = a
                .iter()
                .zip(b)
                .map(|(a, b)| a.abs_diff(*b))
                .fold(most, u8::max);
            (count + 1, most)
        })
}

/// Pixels that are not the background's.
fn covered(pixels: &[u8]) -> usize {
    pixels
        .chunks_exact(4)
        .filter(|pixel| *pixel != &pixels[..4])
        .count()
}

#[test]
fn the_hand_draws_a_kept_shape_as_it_draws_every_corner() {
    let _installed = INSTALLED.lock().unwrap_or_else(PoisonError::into_inner);
    let (Some(mut gpu), Some(jar)) = (gpu(1), vanilla_jar()) else {
        return;
    };
    eprintln!("{:?}", gpu.adapter_info());
    pin_item_glint_clock(Some(TIME_MS));
    let (rm, atlas) = install(&jar, &PACK);
    let mut phase = FirstPersonPhase::new(&gpu);
    phase.set_atlas(&gpu, &atlas);
    phase.load_glint_texture(&gpu, &rm);
    phase.set_lightmap_params(LightmapParams {
        sun_brightness: 0.7,
        ..LightmapParams::default()
    });
    phase.combined_light = (13 << 20) | (6 << 4);
    let phase = Rc::new(RefCell::new(phase));

    let bow = item("bow");
    let mut models: Vec<(String, BakedModel)> = [
        "iron_sword",
        "diamond_sword",
        "golden_sword",
        "potion",
        "stone",
        "compass",
    ]
    .iter()
    .map(|name| {
        let model = mc_assets::item_model_for(item(name)).clone();
        ((*name).to_owned(), model)
    })
    .collect();
    for stage in 1..=3_u16 {
        let model = mc_assets::item_model_for_variant(bow, stage).clone();
        models.push((format!("bow {stage}"), model));
    }
    let mut camera = Camera::default();
    camera.set_viewport(W, H);
    let (mut compared, mut from_shapes, mut meshes) = (0, 0, 0);
    let mut failures = Vec::new();
    for (name, model) in &models {
        for (old_edges, sealed) in [(false, false), (true, false), (false, true)] {
            for glint in [false, true] {
                {
                    let mut phase = phase.borrow_mut();
                    phase.old_item_edges = old_edges;
                    phase.seal_item_edges = sealed;
                    phase.set_item_model(Some(model.clone()), model.gui_3d);
                    phase.set_item_glint_enabled(glint);
                    phase.set_item_tint_snapshot(vec![0x38_5D_C6, 0xFF_FF_FF]);
                }
                meshes += 1;
                let action = if name.starts_with("bow") {
                    FirstPersonUseAction::Bow
                } else {
                    FirstPersonUseAction::Block
                };
                for (equipped, swing, action, used, fov, pitch) in [
                    (1.0, 0.0, FirstPersonUseAction::Idle, 0, 70.0, 0.0),
                    (0.61, 0.0, FirstPersonUseAction::Idle, 0, 70.0, 31.7),
                    (1.0, 0.37, FirstPersonUseAction::Idle, 0, 95.0, -48.3),
                    (1.0, 0.0, action, 13, 70.0, 12.9),
                ] {
                    {
                        let mut phase = phase.borrow_mut();
                        let state = &mut phase.render_state;
                        state.prev_equipped_progress = equipped;
                        state.equipped_progress = equipped;
                        state.prev_swing_progress = swing;
                        state.swing_progress = swing;
                        state.use_action = action;
                        state.max_item_use_duration = 72_000;
                        state.item_use_count = 72_000 - used;
                    }
                    camera.hand_fov = fov;
                    camera.pitch = pitch;
                    camera.yaw = 147.3;
                    camera.update();
                    set_min_faces(usize::MAX);
                    let corners = draw(&mut gpu, &phase, PhaseOrder::FIRST_PERSON, &camera);
                    assert!(!phase.borrow().item_drawn_from_kept_shape());
                    set_min_faces(0);
                    let shape = draw(&mut gpu, &phase, PhaseOrder::FIRST_PERSON, &camera);
                    from_shapes += usize::from(phase.borrow().item_drawn_from_kept_shape());
                    compared += 1;
                    assert!(covered(&corners) > 500, "{name}: in the picture");
                    let (pixels, most) = difference(&corners, &shape);
                    if pixels != 0 {
                        failures.push(format!(
                            "{name} old edges {old_edges} sealed {sealed} foil {glint} at \
                             {equipped} {swing} {action:?}: {pixels} pixels, by up to {most}"
                        ));
                    }
                }
            }
        }
    }
    eprintln!(
        "{compared} pairs of pictures of {meshes} held items, {from_shapes} from kept shapes, \
         {} differ",
        failures.len()
    );
    assert_eq!(from_shapes, compared, "every item here can be a shape");
    assert!(failures.is_empty(), "{failures:#?}");
}
