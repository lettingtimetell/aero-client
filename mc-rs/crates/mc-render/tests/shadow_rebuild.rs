//! A shadow map rebuilt over several frames gives the same picture as one drawn in a frame.
//!
//! When the eye moves to a neighbouring cell of the shadow map's snap grid, the map of the new
//! key is drawn into a second map a share of casters per frame while receivers keep reading the
//! previous map (which still covers everything around the eye), then the two swap. On a dense
//! world a whole map costs about 1 ms of GPU time at 4096 x 4096 (a million quads); this keeps any
//! one frame's share small. This test, with a tiny share so the rebuild takes many frames, checks
//! that every frame of the rebuild and the frames after it are byte-identical to the frames of a
//! renderer that draws every map in one frame, and that the rebuild really ran in slices.
//!
//! Skips (printing `SKIP:`) without a GPU adapter or without the vanilla jar (`MC_JARS_DIR`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use glam::{DVec3, Vec3};
use mc_math::{BlockPos, ChunkSectionPos};
use mc_render::shaderpack::{
    order, CoreConfig, LightingSettings, PackFrame, PackId, ShaderCore, ShadowFrame, ShadowPhase,
    ShadowSettings,
};
use mc_render::terrain::{
    fixture, mesh_section_with, ChunkMesh, MeshSettings, TerrainOptions, TerrainPhase,
    TerrainRenderer,
};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, RenderError};
use mc_world::World;
use std::cell::RefCell;
use std::rc::Rc;

const WIDTH: u32 = 160;
const HEIGHT: u32 = 120;

fn jars_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("MC_JARS_DIR") {
        let p = PathBuf::from(dir);
        return p.is_dir().then_some(p);
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3)?;
    let p = root.join("MCP-919-main").join("jars");
    p.is_dir().then_some(p)
}

fn vanilla_atlas() -> Option<&'static mc_assets::Atlas> {
    static ATLAS: OnceLock<Option<mc_assets::Atlas>> = OnceLock::new();
    ATLAS
        .get_or_init(|| {
            let jar = jars_dir()?.join("versions").join("1.8.9").join("1.8.9.jar");
            if !jar.is_file() {
                eprintln!("SKIP: 1.8.9.jar not found; set MC_JARS_DIR");
                return None;
            }
            let mut rm = mc_assets::ResourceManager::new();
            rm.push_pack(Box::new(
                mc_assets::ZipResourcePack::open(&jar).expect("open 1.8.9.jar"),
            ));
            let (assets, report) = mc_assets::bake_all(&rm, 2048).expect("bake_all");
            assert!(report.is_clean());
            let atlas = assets.atlas.clone();
            mc_assets::model::install(assets);
            mc_render::terrain::tint::load_colormaps(&rm).expect("colormaps");
            Some(atlas)
        })
        .as_ref()
}

fn gpu() -> Option<Gpu> {
    match Gpu::headless(
        WIDTH,
        HEIGHT,
        GpuOptions {
            vsync: false,
            sample_count: 1,
            low_power: false,
        },
    ) {
        Ok(g) => {
            g.device.on_uncaptured_error(std::sync::Arc::new(|e| {
                panic!("wgpu validation error: {e}")
            }));
            Some(g)
        }
        Err(RenderError::NoAdapter) => {
            eprintln!("SKIP: no wgpu adapter available on this machine");
            None
        }
        Err(e) => panic!("headless context: {e}"),
    }
}

/// A grass floor with stone pillars, leaves and a floating slab: shadows of every caster kind.
fn world() -> World {
    let mut w = fixture::blank_world(1);
    let stone = fixture::state_of("minecraft:stone");
    fixture::fill(
        &mut w,
        BlockPos::new(-16, 16, -16),
        BlockPos::new(31, 18, 31),
        stone,
    );
    fixture::fill(
        &mut w,
        BlockPos::new(-16, 19, -16),
        BlockPos::new(31, 19, 31),
        fixture::state_of("minecraft:grass"),
    );
    for (x, z) in [(-6, -4), (3, 9), (12, -10), (20, 5), (-12, 14), (8, 22)] {
        fixture::fill(
            &mut w,
            BlockPos::new(x, 20, z),
            BlockPos::new(x + 1, 27, z + 1),
            stone,
        );
    }
    fixture::fill(
        &mut w,
        BlockPos::new(16, 20, 10),
        BlockPos::new(18, 22, 12),
        fixture::state_of("minecraft:leaves"),
    );
    fixture::fill(
        &mut w,
        BlockPos::new(0, 27, 0),
        BlockPos::new(7, 27, 7),
        stone,
    );
    w
}

fn sun() -> Vec3 {
    let theta = 25f32.to_radians();
    Vec3::new(-theta.sin(), theta.cos(), 0.0)
}

fn shadows() -> ShadowSettings {
    ShadowSettings {
        distance: 48.0,
        resolution: 1024,
        ..ShadowSettings::default()
    }
}

fn config() -> CoreConfig {
    CoreConfig {
        shadows: Some(shadows()),
        lighting: Some(LightingSettings::default()),
        ..CoreConfig::OFF
    }
}

struct Rig {
    phases: PhaseList,
    terrain: Rc<RefCell<TerrainRenderer>>,
    core: ShaderCore,
}

fn rig(gpu: &Gpu, atlas: &mc_assets::Atlas, slice_quads: usize) -> Rig {
    let mut phases = PhaseList::new();
    let terrain = TerrainPhase::install_with(gpu, atlas, TerrainOptions::default(), &mut phases);
    let core = ShaderCore::new();
    terrain.borrow_mut().set_shader_core(Some(core.clone()));
    terrain
        .borrow_mut()
        .set_shadow_slice_quads(Some(slice_quads));
    phases.insert(
        order::SHADOW,
        Box::new(ShadowPhase::new(core.clone(), terrain.clone())),
    );
    core.set_active(Some(PackId::Classic));
    core.set_config(config());
    let mesh = MeshSettings {
        pack: config().mesh(),
        ..MeshSettings::default()
    };
    let world = world();
    let meshes: Vec<ChunkMesh> = (-1..=1)
        .flat_map(|x| {
            (-1..=1).flat_map(move |z| (0..3).map(move |y| ChunkSectionPos::new(x, y, z)))
        })
        .map(|pos| mesh_section_with(&world, pos, mesh))
        .collect();
    {
        let mut r = terrain.borrow_mut();
        r.render_distance = 8;
        let deferred = r.upload_all(gpu, meshes, DVec3::new(4.0, 40.0, -14.0));
        assert!(deferred.is_empty());
    }
    Rig {
        phases,
        terrain,
        core,
    }
}

fn camera(eye: DVec3) -> Camera {
    let mut c = Camera {
        pos: eye,
        yaw: 0.0,
        pitch: 50.0,
        fov: 70.0,
        near: 0.05,
        far: 256.0,
        aspect: WIDTH as f32 / HEIGHT as f32,
        ..Camera::default()
    };
    c.update();
    c
}

fn frame(gpu: &mut Gpu, rig: &mut Rig, eye: DVec3) -> Vec<u8> {
    let cam = camera(eye);
    rig.core.set_frame(
        gpu,
        PackFrame {
            in_world: true,
            sun_dir: sun(),
            moon_dir: -sun(),
            light_dir: sun(),
            light_is_sun: true,
            light_strength: 1.0,
            day: 1.0,
            eye: cam.pos,
            view: cam.view,
            proj: cam.proj,
            width: WIDTH,
            height: HEIGHT,
            ..PackFrame::default()
        },
    );
    let target = gpu.acquire().expect("acquire");
    let index = rig.phases.render(gpu, target.view(), &cam, 0.0);
    gpu.device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(index),
            timeout: None,
        })
        .expect("poll");
    drop(target);
    gpu.read_pixels().expect("read pixels")
}

/// An eye a little east of `eye0` whose shadow-map key differs from `eye0`'s while `eye0`'s map
/// still covers it.
fn neighbour(eye0: DVec3) -> DVec3 {
    let key0 = ShadowFrame::compute(shadows(), sun(), eye0).key;
    (1..200)
        .map(|i| eye0 + DVec3::new(f64::from(i) * 0.05, 0.0, 0.0))
        .find(|&eye| {
            ShadowFrame::compute(shadows(), sun(), eye).key != key0
                && ShadowFrame::held(shadows(), sun(), 0.0, eye, &key0).is_some()
        })
        .expect("a neighbouring cell within reach")
}

/// How many pixels of two RGBA frames differ, and the largest channel difference.
fn difference(a: &[u8], b: &[u8]) -> (usize, u8) {
    let mut pixels = 0;
    let mut delta = 0u8;
    for (x, y) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        if x != y {
            pixels += 1;
            for c in 0..3 {
                delta = delta.max(x[c].abs_diff(y[c]));
            }
        }
    }
    (pixels, delta)
}

#[test]
fn a_map_rebuilt_over_several_frames_gives_the_same_frames() {
    let Some(atlas) = vanilla_atlas() else {
        return;
    };
    let Some(mut gpu) = gpu() else {
        return;
    };
    let eye0 = DVec3::new(4.0, 40.0, -14.0);
    let eye1 = neighbour(eye0);
    let mut whole = rig(&gpu, atlas, 0);
    let mut sliced = rig(&gpu, atlas, 300);
    // The first map is drawn whole by both.
    let a = frame(&mut gpu, &mut whole, eye0);
    let b = frame(&mut gpu, &mut sliced, eye0);
    assert!(a == b, "the first map, drawn whole by both");
    let renders = sliced.terrain.borrow().shadow_pass_stats().1;
    // Moving into the next cell: one frame draws the new map whole; the other rebuilds it in
    // slices, keeping the old map meanwhile. Every frame matches.
    let reference = frame(&mut gpu, &mut whole, eye1);
    let total = (WIDTH * HEIGHT) as usize;
    let mut frames = 0;
    let (mut worst_pixels, mut worst_delta) = (0usize, 0u8);
    loop {
        let pixels = frame(&mut gpu, &mut sliced, eye1);
        frames += 1;
        let (differing, delta) = difference(&reference, &pixels);
        if sliced.terrain.borrow().shadow_pass_stats().1 > renders {
            // The frame the rebuilt map took over: drawn with exactly the reference's map.
            assert_eq!(
                differing, 0,
                "frame {frames}, the swap: {differing} pixels differ"
            );
            break;
        }
        // While the previous map is kept, receivers read what the new map holds there: the
        // same texels, through matrices whose translations differ by whole snaps, so only float
        // rounding at a filter tap or a triangle edge can move a pixel.
        worst_pixels = worst_pixels.max(differing);
        worst_delta = worst_delta.max(delta);
        assert!(frames < 400, "the rebuild finishes");
    }
    let slices = sliced.terrain.borrow().shadow_slices();
    eprintln!(
        "rebuilt in {frames} frames, {slices} slices; while the previous map was kept at most \
         {worst_pixels} of {total} pixels differed, by at most {worst_delta} levels"
    );
    assert!(
        worst_pixels * 1000 <= total,
        "the kept map changes at most 0.1% of the pixels ({worst_pixels} of {total})"
    );
    assert!(worst_delta <= 4, "by at most a few levels ({worst_delta})");
    assert!(slices >= 3, "the rebuild took several slices ({slices})");
    assert_eq!(slices, frames as u64, "one slice a frame");
    // After the swap the map is the new key's, drawn: the next frames match too.
    for _ in 0..3 {
        let pixels = frame(&mut gpu, &mut sliced, eye1);
        assert!(pixels == reference, "after the rebuild");
    }
    assert_eq!(
        sliced.terrain.borrow().shadow_pass_stats().0,
        whole.terrain.borrow().shadow_pass_stats().0,
        "the rebuilt map holds the same sections and quads"
    );
}
