//! Leaving out the block faces that point away from the eye changes no pixel.
//!
//! A world of random blocks of every shape (plants, stairs, panes, water, rails...) is drawn from
//! a path of eyes, once with all faces and once without those turned away: above, below, inside,
//! exactly level with block tops, across section borders, and with the eye pushed off the camera's
//! position as view bobbing does. Every picture must be the same to the byte, and far fewer faces
//! must have been sent, or the comparison would say nothing.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mc_math::{BlockPos, ChunkSectionPos, DVec3};
use mc_render::terrain::{fixture, mesh_section, TerrainOptions, TerrainPhase};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, RenderError};
use mc_world::World;

const WIDTH: u32 = 320;
const HEIGHT: u32 = 240;
/// Chunks from the middle to the edge of the world.
const RADIUS: i32 = 3;

fn jars_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("MC_JARS_DIR") {
        let p = PathBuf::from(dir);
        return p.is_dir().then_some(p);
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3)?;
    let p = root.join("MCP-919-main").join("jars");
    p.is_dir().then_some(p)
}

fn vanilla_atlas() -> Option<mc_assets::Atlas> {
    let jar = jars_dir()?.join("versions").join("1.8.9").join("1.8.9.jar");
    if !jar.is_file() {
        eprintln!("skip: 1.8.9.jar not found; set MC_JARS_DIR");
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
}

fn gpu() -> Option<Gpu> {
    let options = GpuOptions {
        vsync: false,
        sample_count: 1,
        low_power: false,
    };
    match Gpu::headless(WIDTH, HEIGHT, options) {
        Ok(gpu) => {
            gpu.device
                .on_uncaptured_error(std::sync::Arc::new(|e| panic!("wgpu: {e}")));
            Some(gpu)
        }
        Err(RenderError::NoAdapter) => {
            eprintln!("skip: no graphics card");
            None
        }
        Err(e) => panic!("headless context: {e}"),
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Hills with everything on them, and islands of loose blocks above.
fn world(random: &mut Random) -> World {
    let mut world = fixture::blank_world(RADIUS);
    let state = |name: &str, meta: u64| {
        let block = mc_data::block_by_name(name).unwrap_or_else(|| panic!("{name}"));
        mc_data::BlockState::new(block, meta as _)
    };
    let edge = RADIUS * 16;
    let (stone, dirt, grass) = (
        state("minecraft:stone", 0),
        state("minecraft:dirt", 0),
        state("minecraft:grass", 0),
    );
    let shapes = [
        ("minecraft:oak_stairs", 8),
        ("minecraft:stone_brick_stairs", 8),
        ("minecraft:stone_slab", 16),
        ("minecraft:fence", 1),
        ("minecraft:cobblestone_wall", 2),
        ("minecraft:glass_pane", 1),
        ("minecraft:iron_bars", 1),
        ("minecraft:glass", 1),
        ("minecraft:stained_glass", 16),
        ("minecraft:leaves", 4),
        ("minecraft:log", 12),
        ("minecraft:snow_layer", 8),
        ("minecraft:carpet", 16),
        ("minecraft:torch", 6),
        ("minecraft:ladder", 6),
        ("minecraft:rail", 10),
        ("minecraft:tallgrass", 3),
        ("minecraft:red_flower", 9),
        ("minecraft:wheat", 8),
        ("minecraft:cactus", 1),
        ("minecraft:vine", 16),
        ("minecraft:web", 1),
        ("minecraft:trapdoor", 16),
        ("minecraft:anvil", 12),
        ("minecraft:enchanting_table", 1),
        ("minecraft:cauldron", 4),
        ("minecraft:hopper", 6),
        ("minecraft:flowing_water", 8),
        ("minecraft:water", 1),
        ("minecraft:lava", 1),
        ("minecraft:ice", 1),
        ("minecraft:redstone_wire", 16),
        ("minecraft:waterlily", 1),
        ("minecraft:cocoa", 12),
    ];
    for x in -edge..edge + 16 {
        for z in -edge..edge + 16 {
            let wave = (f64::from(x) * 0.13).sin() + (f64::from(z) * 0.17).cos();
            let top = 60 + (wave * 5.0) as i32;
            for y in top - 6..top - 1 {
                world.set_block(BlockPos::new(x, y, z), stone);
            }
            world.set_block(BlockPos::new(x, top - 1, z), dirt);
            world.set_block(BlockPos::new(x, top, z), grass);
            if random.below(4) == 0 {
                let (name, metas) = shapes[random.below(shapes.len() as u64) as usize];
                let meta = random.below(metas);
                world.set_block(BlockPos::new(x, top + 1, z), state(name, meta));
                if random.below(3) == 0 {
                    let (name, metas) = shapes[random.below(shapes.len() as u64) as usize];
                    let meta = random.below(metas);
                    world.set_block(BlockPos::new(x, top + 2, z), state(name, meta));
                }
            }
        }
    }
    for _ in 0..3000 {
        let at = |random: &mut Random| random.below((edge * 2 + 16) as u64) as i32 - edge;
        let pos = BlockPos::new(at(random), 74 + random.below(28) as i32, at(random));
        let (name, metas) = shapes[random.below(shapes.len() as u64) as usize];
        let meta = random.below(metas);
        world.set_block(pos, state(name, meta));
    }
    world
}

/// A path of eyes with small and large steps between them.
fn cameras(random: &mut Random) -> Vec<Camera> {
    let mut cameras = Vec::new();
    let mut pos = DVec3::new(8.0, 66.62, 8.0);
    for step in 0..90 {
        pos = match step % 6 {
            // Somewhere else altogether, also outside the world and below it.
            0 => DVec3::new(
                (random.unit() - 0.5) * 150.0,
                20.0 + random.unit() * 100.0,
                (random.unit() - 0.5) * 150.0,
            ),
            // Exactly on block corners, where faces are seen from the very edge.
            1 => DVec3::new(pos.x.round(), pos.y.round(), pos.z.round()),
            // On a section's border.
            2 => DVec3::new((pos.x / 16.0).round() * 16.0, pos.y, pos.z),
            3 => pos + DVec3::new(0.001, -0.02, 0.03),
            4 => DVec3::new(pos.x, 64.0 + random.unit() * 0.02 - 0.01, pos.z),
            _ => {
                pos + DVec3::new(
                    random.unit() * 9.0,
                    random.unit() * 3.0,
                    -random.unit() * 9.0,
                )
            }
        };
        let mut camera = Camera {
            pos,
            yaw: random.unit() as f32 * 360.0,
            pitch: random.unit() as f32 * 100.0 - 50.0,
            fov: [30.0, 70.0, 110.0][random.below(3) as usize],
            near: 0.05,
            far: 256.0,
            aspect: WIDTH as f32 / HEIGHT as f32,
            ..Camera::default()
        };
        camera.update();
        if step % 2 == 1 {
            // View bobbing: the eye leaves the camera's position by up to a tenth of a block.
            let by = |random: &mut Random| random.unit() as f32 * 0.2 - 0.1;
            let bob = glam::Vec3::new(by(random), by(random), by(random));
            camera.view = glam::Mat4::from_translation(bob)
                * glam::Mat4::from_rotation_z(by(random))
                * camera.view;
        }
        cameras.push(camera);
    }
    cameras
}

struct Run {
    pictures: Vec<Vec<u8>>,
    quads: usize,
    draws: usize,
}

fn draw(
    gpu: &mut Gpu,
    atlas: &mc_assets::Atlas,
    world: &World,
    cameras: &[Camera],
    skip: bool,
    arena: bool,
    joined: bool,
) -> Run {
    let mut phases = PhaseList::new();
    phases.clear_color = wgpu::Color {
        r: 0.4,
        g: 0.6,
        b: 0.9,
        a: 1.0,
    };
    let shared = TerrainPhase::install_with(gpu, atlas, TerrainOptions::default(), &mut phases);
    {
        let mut terrain = shared.borrow_mut();
        terrain.set_multi_draw_indirect(joined);
        terrain.set_face_skip(skip);
        terrain.render_distance = 12;
        terrain.smart_culling = false;
        let sections = (-RADIUS..=RADIUS).flat_map(|x| {
            (-RADIUS..=RADIUS).flat_map(move |z| (3..7).map(move |y| ChunkSectionPos::new(x, y, z)))
        });
        let meshes: Vec<_> = sections.map(|pos| mesh_section(world, pos)).collect();
        let eye = cameras[0].pos;
        if arena {
            let end = Instant::now() + Duration::from_secs(3600);
            let result = terrain.upload_all_with_deadline_retaining(gpu, meshes, eye, end);
            assert!(result.retained_positions().is_empty());
        } else {
            assert!(terrain.upload_all(gpu, meshes, eye).is_empty());
        }
    }
    let mut run = Run {
        pictures: Vec::new(),
        quads: 0,
        draws: 0,
    };
    for camera in cameras {
        // The translucent layer is sorted on another thread: here, before the picture.
        shared.borrow_mut().resort_translucent(gpu, camera.pos);
        // Twice, because lists may wait for the next frame.
        for _ in 0..2 {
            let frame = gpu.acquire().expect("acquire");
            phases.render(gpu, frame.view(), camera, 0.0);
            run.pictures.push(gpu.read_pixels().expect("readback"));
            let stats = shared.borrow().stats();
            run.quads += stats.quads;
            run.draws += stats.draw_calls;
        }
    }
    run
}

#[test]
fn leaving_out_the_faces_turned_away_changes_no_pixel() {
    let Some(atlas) = vanilla_atlas() else { return };
    let Some(mut gpu) = gpu() else { return };
    let mut random = Random(20);
    let world = world(&mut random);
    let cameras = cameras(&mut random);
    let whole = draw(&mut gpu, &atlas, &world, &cameras, false, true, false);
    let drawn = whole
        .pictures
        .iter()
        .filter(|picture| picture.chunks_exact(4).any(|p| p != &picture[..4]))
        .count();
    assert!(drawn > cameras.len(), "only {drawn} pictures show anything");
    for (arena, joined) in [(true, false), (true, true), (false, false)] {
        let skipping = draw(&mut gpu, &atlas, &world, &cameras, true, arena, joined);
        eprintln!(
            "arena {arena}, joined {joined}: {} of {} quads, {} of {} draws",
            skipping.quads, whole.quads, skipping.draws, whole.draws
        );
        for (at, (a, b)) in whole.pictures.iter().zip(&skipping.pictures).enumerate() {
            let differ = a
                .chunks_exact(4)
                .zip(b.chunks_exact(4))
                .filter(|(a, b)| a != b);
            assert_eq!(
                differ.count(),
                0,
                "picture {at}, eye {:?}",
                cameras[at / 2].pos
            );
        }
        assert!(
            skipping.quads * 10 < whole.quads * 8,
            "{} of {} quads",
            skipping.quads,
            whole.quads
        );
        assert!(joined || skipping.draws <= whole.draws);
    }
}
