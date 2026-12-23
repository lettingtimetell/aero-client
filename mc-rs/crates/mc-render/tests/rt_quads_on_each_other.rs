//! Where the quads of a block lie on each other in one plane, a ray shows the one that the raster
//! shows: the last one drawn whose texel is there. A grass block has such sides (the dirt with a
//! green rim, and over it the rim in the biome's own colour), and so have resource packs' models
//! with a second texture on a side.
//!
//! The scene is a grass block in a savanna, whose grass is olive, beside a block of a made-up model:
//! red, over it a green frame that is clear inside, and over both a small blue patch. Skipped
//! without the vanilla jar (`MC_JARS_DIR`) and on a device without ray queries. `RT_QUADS_PNG_DIR`
//! keeps the pictures.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use mc_assets::{FolderResourcePack, ResourceManager, ZipResourcePack};
use mc_math::{BlockPos, ChunkPos, ChunkSectionPos, DVec3};
use mc_render::shaderpack::{
    CoreConfig, LightingSettings, PackFrame, PackId, RayTracingSettings, RtPhase, ShaderCore,
};
use mc_render::terrain::{fixture, mesh_section_with, MeshSettings, TerrainOptions, TerrainPhase};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList};
use mc_world::World;

const WIDTH: u32 = 480;
const HEIGHT: u32 = 240;
const SAVANNA: u8 = 35;
const GRASS: BlockPos = BlockPos::new(6, 20, 8);
const LAYERED: BlockPos = BlockPos::new(8, 20, 8);

fn jar() -> Option<PathBuf> {
    let dir = std::env::var_os("MC_JARS_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../MCP-919-main/jars"),
        PathBuf::from,
    );
    let jar = dir.join("versions/1.8.9/1.8.9.jar");
    jar.is_file().then_some(jar)
}

/// A resource pack that gives the monster spawner the made-up model.
fn write_pack(root: &Path) {
    let models = root.join("assets/minecraft/models/block");
    let textures = root.join("assets/minecraft/textures/blocks");
    std::fs::create_dir_all(&models).expect("models");
    std::fs::create_dir_all(&textures).expect("textures");
    let all = |texture: &str| {
        ["down", "up", "north", "south", "west", "east"]
            .map(|face| format!(r##""{face}": {{"texture": "#{texture}"}}"##))
            .join(", ")
    };
    let model = format!(
        r#"{{"textures": {{"particle": "blocks/red", "red": "blocks/red", "frame": "blocks/frame",
            "blue": "blocks/blue"}}, "elements": [
            {{"from": [0, 0, 0], "to": [16, 16, 16], "faces": {{{}}}}},
            {{"from": [0, 0, 0], "to": [16, 16, 16], "faces": {{{}}}}},
            {{"from": [2, 2, 0], "to": [8, 6, 16], "faces": {{{}}}}}]}}"#,
        all("red"),
        all("frame"),
        all("blue"),
    );
    std::fs::write(models.join("mob_spawner_cage.json"), model).expect("the model");
    let save = |name: &str, texel: &dyn Fn(u32, u32) -> [u8; 4]| {
        image::RgbaImage::from_fn(16, 16, |x, y| image::Rgba(texel(x, y)))
            .save(textures.join(name))
            .expect("a texture");
    };
    save("red.png", &|_, _| [220, 40, 40, 255]);
    save("blue.png", &|_, _| [40, 40, 220, 255]);
    save("frame.png", &|x, y| {
        let inside = (3..13).contains(&x) && (3..13).contains(&y);
        [40, 200, 40, if inside { 0 } else { 255 }]
    });
}

fn atlas() -> Option<mc_assets::Atlas> {
    let jar = jar()?;
    let pack = tempfile::tempdir().expect("a folder");
    write_pack(pack.path());
    let mut packs = ResourceManager::new();
    packs.push_pack(Box::new(ZipResourcePack::open(&jar).expect("the jar")));
    packs.push_pack(Box::new(
        FolderResourcePack::open(pack.path()).expect("the made-up pack"),
    ));
    let (assets, report) = mc_assets::bake_all(&packs, 2048).expect("the bake");
    assert!(report.is_clean(), "{:?}", report.failures);
    let atlas = assets.atlas.clone();
    mc_assets::model::install(assets);
    mc_render::terrain::tint::load_colormaps(&packs).expect("the biomes' colours");
    Some(atlas)
}

fn world() -> World {
    let mut world = World::new();
    world.set_has_sky_light(true);
    for x in -1..=1 {
        for z in -1..=1 {
            let column = fixture::blank_column_payload(true, SAVANNA);
            world
                .apply_chunk_data(ChunkPos::new(x, z), true, 0xffff, &column)
                .expect("a chunk");
        }
    }
    let stone = fixture::state_of("minecraft:stone");
    let (low, high) = (BlockPos::new(0, 18, 0), BlockPos::new(15, 18, 15));
    fixture::fill(&mut world, low, high, stone);
    fixture::place(&mut world, GRASS, "minecraft:grass");
    fixture::place(&mut world, LAYERED, "minecraft:mob_spawner");
    world
}

/// Before the two blocks' north sides.
fn camera() -> Camera {
    let mut camera = Camera {
        pos: DVec3::new(7.5, 20.7, 6.0),
        yaw: 0.0,
        pitch: 5.0,
        fov: 70.0,
        near: 0.05,
        far: 256.0,
        aspect: WIDTH as f32 / HEIGHT as f32,
        ..Camera::default()
    };
    camera.update();
    camera
}

/// The scene as the raster draws it, or lit by the ray-traced pack.
fn picture(gpu: &mut Gpu, atlas: &mc_assets::Atlas, rays: bool) -> Vec<u8> {
    let camera = camera();
    let mut phases = PhaseList::new();
    let terrain = TerrainPhase::install_with(gpu, atlas, TerrainOptions::default(), &mut phases);
    let core = ShaderCore::new();
    terrain.borrow_mut().set_shader_core(Some(core.clone()));
    for (order, phase) in RtPhase::set(core.clone(), Rc::clone(&terrain)) {
        phases.insert(order, Box::new(phase));
    }
    if rays {
        core.set_active(Some(PackId::RayTraced));
        core.set_config(CoreConfig {
            lighting: Some(LightingSettings::default()),
            ..CoreConfig::OFF
        });
        core.set_ray_tracing(Some(RayTracingSettings::default()));
        core.set_waits_for_ray_tracing(true);
    }
    let settings = MeshSettings {
        pack: core.mesh(),
        ..MeshSettings::default()
    };
    let world = world();
    let meshes = (0..3)
        .map(|y| mesh_section_with(&world, ChunkSectionPos::new(0, y, 0), settings))
        .collect();
    terrain.borrow_mut().render_distance = 8;
    let deferred = terrain.borrow_mut().upload_all(gpu, meshes, camera.pos);
    assert!(deferred.is_empty());
    for frame_index in 0..24 {
        core.set_frame(
            gpu,
            PackFrame {
                in_world: true,
                eye: camera.pos,
                view: camera.view,
                proj: camera.proj,
                width: WIDTH,
                height: HEIGHT,
                frame_index,
                ..PackFrame::default()
            },
        );
        let frame = gpu.acquire().expect("a frame");
        let index = phases.render(gpu, frame.view(), &camera, 0.0);
        gpu.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: None,
            })
            .expect("the frame's end");
    }
    assert_eq!(terrain.borrow().rt_allocated(), rays, "the rays' scene");
    gpu.read_pixels().expect("the picture")
}

/// The mean colour of the few pixels around a point of a block's north side, `x` and `y` in
/// texels from its lower corner.
fn colour(pixels: &[u8], block: BlockPos, x: f64, y: f64) -> [f32; 3] {
    let camera = camera();
    let point = DVec3::new(
        f64::from(block.x) + x / 16.0,
        f64::from(block.y) + y / 16.0,
        f64::from(block.z),
    );
    let clip = camera.view_proj() * (point - camera.pos).as_vec3().extend(1.0);
    let at = |ndc: f32, size: u32| ((ndc * 0.5 + 0.5) * size as f32) as usize;
    let px = at(clip.x / clip.w, WIDTH);
    let py = at(-clip.y / clip.w, HEIGHT);
    let mut sum = [0.0; 3];
    for y in py - 1..=py + 1 {
        for x in px - 1..=px + 1 {
            let texel = &pixels[(y * WIDTH as usize + x) * 4..];
            for (sum, &value) in sum.iter_mut().zip(texel) {
                *sum += f32::from(value) / 9.0;
            }
        }
    }
    sum
}

#[test]
fn a_ray_shows_the_quad_that_the_raster_shows() {
    let Ok(mut gpu) = Gpu::headless_ray_tracing(WIDTH, HEIGHT, GpuOptions::default()) else {
        eprintln!("SKIP: no graphics adapter");
        return;
    };
    if !gpu.supports_ray_tracing() {
        eprintln!("SKIP: no ray queries");
        return;
    }
    gpu.device
        .on_uncaptured_error(std::sync::Arc::new(|error| panic!("{error}")));
    let Some(atlas) = atlas() else {
        eprintln!("SKIP: no vanilla jar");
        return;
    };
    let raster = picture(&mut gpu, &atlas, false);
    let traced = picture(&mut gpu, &atlas, true);
    if let Some(dir) = std::env::var_os("RT_QUADS_PNG_DIR") {
        for (name, pixels) in [("raster", &raster), ("traced", &traced)] {
            let path = PathBuf::from(&dir).join(format!("{name}.png"));
            image::save_buffer(path, pixels, WIDTH, HEIGHT, image::ColorType::Rgba8)
                .expect("a picture");
        }
    }

    // How much red a colour has for its green says which texture it is, in any light: the
    // savanna's grass has as much of both, the green under it a third less red, the dirt more.
    let red = |[r, g, _]: [f32; 3]| r / g;
    for (y, part) in [(15.5, "rim"), (5.5, "dirt")] {
        for x in [2.5, 5.5, 8.5, 11.5, 14.5] {
            let there = [&raster, &traced].map(|pixels| red(colour(pixels, GRASS, x, y)));
            assert!(
                (there[0] - there[1]).abs() < 0.12,
                "the {part} at {x}: red over green {there:?} (raster, traced)"
            );
            assert!(there[0] > 0.95, "the {part} is no savanna's: {there:?}");
        }
    }

    // The made-up block: which of the three colours is the strongest.
    let strongest = |x: f64, y: f64| {
        let c = colour(&traced, LAYERED, x, y);
        let most = (0..3).max_by(|&a, &b| c[a].total_cmp(&c[b])).unwrap_or(0);
        ["red", "green", "blue"][most]
    };
    for (x, y, wanted) in [
        (8.0, 14.5, "green"),
        (14.5, 8.0, "green"),
        (11.0, 9.0, "red"),
        (5.0, 9.0, "red"),
        (6.0, 4.5, "blue"),
        // On the frame's own green.
        (2.5, 2.5, "blue"),
        (6.0, 2.5, "blue"),
    ] {
        assert_eq!(strongest(x, y), wanted, "at texel {x}, {y}");
    }
}
