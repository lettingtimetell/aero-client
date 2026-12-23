//! The light list: the lights found in meshes, the grid against a plain reference on random
//! worlds, and which list is in use when.

use super::*;
use crate::terrain::vertex::TerrainVertex;

/// A small fixed generator: the same worlds on every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number in `0..n`.
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// A number in `lo..hi`.
    fn between(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// `count` light blocks at random places of a section, each block at most once.
fn random_section(random: &mut Random, count: usize) -> SectionLights {
    let mut blocks: Vec<u16> = (0..4096).collect();
    (0..count.min(4096))
        .map(|i| {
            let j = i + random.below((4096 - i) as u64) as usize;
            blocks.swap(i, j);
            let b = blocks[i];
            LightSrc {
                local: [(b & 15) as u8, (b >> 4 & 15) as u8, (b >> 8) as u8],
                kind: 1 + random.below(u64::from(material::light_kind::MAX)) as u8,
            }
        })
        .collect()
}

/// `sections` sections around `eye` with up to `most` light blocks each.
fn random_world(random: &mut Random, eye: DVec3, sections: usize, most: u64) -> LightSections {
    let mut world = LightSections::default();
    for _ in 0..sections {
        let block = |v: f64, spread: f64, random: &mut Random| {
            ((v + random.between(-spread, spread)) / 16.0).floor() as i32
        };
        let pos = ChunkSectionPos::new(
            block(eye.x, 190.0, random),
            block(eye.y, 110.0, random),
            block(eye.z, 190.0, random),
        );
        let count = 1 + random.below(most) as usize;
        world.insert(pos, random_section(random, count));
    }
    world
}

/// The grid by the plain rule, light by light and cell by cell, everything looked at.
fn reference(all: &LightSections, eye: DVec3, range_scale: f32) -> GridLists {
    let key = GridKey::around(eye, 0, range_scale);
    let (min, max) = (
        key.min,
        [0, 1, 2].map(|axis| key.min[axis] + GRID[axis] * CELL),
    );
    let reach = 16.0 * range_scale;
    let mut sections: Vec<_> = all.iter().collect();
    sections.sort_by_key(|(pos, _)| **pos);
    let mut lights: Vec<(f32, usize, GpuLight)> = Vec::new();
    for (pos, list) in sections {
        let o = pos.origin();
        let near = |lo: i32, hi: i32, v: i32| {
            f64::from(v + 16) + f64::from(reach) > f64::from(lo)
                && f64::from(v) - f64::from(reach) < f64::from(hi)
        };
        if !near(min[0], max[0], o.x) || !near(min[1], max[1], o.y) || !near(min[2], max[2], o.z) {
            continue;
        }
        for light in list.iter() {
            let (color, intensity, range, height, radius) = light_profile(light.kind);
            if intensity <= 0.0 {
                continue;
            }
            let weight = if light.kind == material::light_kind::LAVA {
                2.0
            } else {
                1.0
            };
            let world = [
                f64::from(o.x) + f64::from(light.local[0]) + 0.5,
                f64::from(o.y) + f64::from(light.local[1]) + f64::from(height),
                f64::from(o.z) + f64::from(light.local[2]) + 0.5,
            ];
            let d2 = (world[0] - eye.x).powi(2)
                + (world[1] - eye.y).powi(2)
                + (world[2] - eye.z).powi(2);
            lights.push((
                d2 as f32,
                lights.len(),
                GpuLight {
                    pos: [0, 1, 2].map(|axis| (world[axis] - f64::from(min[axis])) as f32),
                    range: range * range_scale,
                    color: color.map(|c| c * intensity * weight),
                    radius,
                },
            ));
        }
    }
    if lights.len() > MAX_LIGHTS {
        lights.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        lights.truncate(MAX_LIGHTS);
        lights.sort_by_key(|light| light.1);
    }
    let lights: Vec<GpuLight> = lights.into_iter().map(|(_, _, light)| light).collect();

    let mut slots = vec![Vec::<(f32, u32)>::new(); CELLS];
    let cell = CELL as f32;
    for (index, light) in lights.iter().enumerate() {
        let lo = |axis: usize| (((light.pos[axis] - light.range) / cell).floor() as i32).max(0);
        let hi = |axis: usize| {
            (((light.pos[axis] + light.range) / cell).floor() as i32).min(GRID[axis] - 1)
        };
        let strength = light.color[0].max(light.color[1]).max(light.color[2]);
        for cz in lo(2)..=hi(2) {
            for cy in lo(1)..=hi(1) {
                for cx in lo(0)..=hi(0) {
                    let c = [cx as f32, cy as f32, cz as f32];
                    // Distance from the light to the cell's box.
                    let mut d2 = 0.0f32;
                    for (corner, v) in c.into_iter().zip(light.pos) {
                        let a = corner * cell;
                        let b = a + cell;
                        let d = if v < a {
                            a - v
                        } else if v > b {
                            v - b
                        } else {
                            0.0
                        };
                        d2 += d * d;
                    }
                    if d2 > light.range * light.range {
                        continue;
                    }
                    let score = strength / (1.0 + d2);
                    let slots = &mut slots[(cx + GRID[0] * (cy + GRID[1] * cz)) as usize];
                    if slots.len() < MAX_PER_CELL {
                        slots.push((score, index as u32));
                    } else if let Some((weakest, _)) = slots
                        .iter()
                        .enumerate()
                        .min_by(|a, b| a.1 .0.total_cmp(&b.1 .0))
                        .map(|(i, s)| (i, s.0))
                        .filter(|&(_, s)| s < score)
                    {
                        slots[weakest] = (score, index as u32);
                    }
                }
            }
        }
    }
    let mut cells = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    for slots in &slots {
        cells.push((indices.len() as u32) << 8 | slots.len() as u32);
        indices.extend(slots.iter().map(|&(_, light)| light));
    }
    GridLists {
        key: Some(key),
        lights,
        cells,
        indices,
    }
}

/// The grid a builder makes of `world`.
fn built(builder: &mut Builder, world: &LightSections, eye: DVec3, range_scale: f32) -> GridLists {
    let key = GridKey::around(eye, 0, range_scale);
    let mut out = GridLists::default();
    builder.build(GridJob::gather(world, key, eye, range_scale), &mut out);
    out
}

fn assert_same(got: &GridLists, want: &GridLists, what: &str) {
    assert_eq!(got.key, want.key, "{what}");
    assert_eq!(got.lights.len(), want.lights.len(), "{what}: lights");
    assert!(got.lights == want.lights, "{what}: other lights");
    assert_eq!(got.cells.len(), CELLS, "{what}");
    for cell in 0..CELLS {
        let list = |g: &GridLists| {
            let (offset, count) = (
                (g.cells[cell] >> 8) as usize,
                (g.cells[cell] & 255) as usize,
            );
            g.indices[offset..offset + count].to_vec()
        };
        assert_eq!(list(got), list(want), "{what}: cell {cell}");
    }
    assert_eq!(got.indices.len(), want.indices.len(), "{what}: indices");
}

#[test]
fn the_grid_matches_the_plain_rule_on_random_worlds() {
    let mut random = Random(7);
    // One builder for all of them: nothing of a grid may leak into the next.
    let mut builder = Builder::new();
    for round in 0..24 {
        let eye = DVec3::new(
            random.between(-3000.0, 3000.0),
            random.between(0.0, 250.0),
            random.between(-3000.0, 3000.0),
        );
        let (sections, most) =
            [(0, 1), (3, 4), (60, 8), (400, 12), (500, 300), (900, 20)][round % 6];
        let range_scale = [1.0, 0.5, 1.4, 2.0][round % 4];
        let world = random_world(&mut random, eye, sections, most);
        let what = format!(
            "round {round}: {} sections of up to {most}, range {range_scale}",
            world.len()
        );
        let want = reference(&world, eye, range_scale);
        assert_same(&built(&mut builder, &world, eye, range_scale), &want, &what);
        if (sections, most) == (500, 300) {
            assert_eq!(want.lights.len(), MAX_LIGHTS, "{what}: this one overflows");
        }
    }
}

#[test]
fn a_lava_sea_matches_the_plain_rule() {
    // Equal lights at equal distances: which of them a cell lists is decided by their places.
    let mut world = LightSections::default();
    let sea: SectionLights = (0..8u8)
        .flat_map(|x| (0..8u8).map(move |z| (x, z)))
        .map(|(x, z)| LightSrc {
            local: [x * 2, 15, z * 2],
            kind: material::light_kind::LAVA,
        })
        .collect();
    for x in -11..11 {
        for z in -11..11 {
            world.insert(ChunkSectionPos::new(x, 1, z), Arc::clone(&sea));
        }
    }
    let mut builder = Builder::new();
    let mut previous: Option<GridLists> = None;
    for step in 0..6 {
        let eye = DVec3::new(3.0 + f64::from(step) * 8.0, 34.6, -5.0);
        let got = built(&mut builder, &world, eye, 1.0);
        assert_same(&got, &reference(&world, eye, 1.0), &format!("step {step}"));
        assert_eq!(got.lights.len(), MAX_LIGHTS);
        // The places around the eye keep their lights when the grid moves on.
        if let Some(old) = &previous {
            let at = |g: &GridLists, x: i32| {
                let min = g.key.unwrap().min;
                let cell = (x - min[0]) / CELL
                    + GRID[0] * ((34 - min[1]) / CELL + GRID[1] * (-min[2] / CELL));
                let (offset, count) = (g.cells[cell as usize] >> 8, g.cells[cell as usize] & 255);
                let mut places: Vec<[i32; 3]> = (offset..offset + count)
                    .map(|i| g.lights[g.indices[i as usize] as usize].pos)
                    .map(|pos| {
                        [0, 1, 2].map(|axis| (pos[axis] * 100.0).round() as i32 + min[axis] * 100)
                    })
                    .collect();
                places.sort_unstable();
                places
            };
            for x in [-24, 0, 8, 40] {
                assert_eq!(at(old, x), at(&got, x), "step {step}, x {x}");
            }
        }
        previous = Some(got);
    }
}

#[test]
fn a_world_full_of_lights_stays_within_the_limits() {
    let mut random = Random(3);
    let full = random_section(&mut random, 4096);
    let mut world = LightSections::default();
    for x in -10..10 {
        for y in 0..12 {
            for z in -10..10 {
                world.insert(ChunkSectionPos::new(x, y, z), Arc::clone(&full));
            }
        }
    }
    let eye = DVec3::new(1.0, 70.0, 1.0);
    let mut builder = Builder::new();
    let got = built(&mut builder, &world, eye, 2.0);
    assert_eq!(got.lights.len(), MAX_LIGHTS);
    assert!(got.indices.len() <= CELLS * MAX_PER_CELL);
    assert!(got
        .cells
        .iter()
        .all(|cell| cell & 255 <= MAX_PER_CELL as u32));
    // Only the lights of the hundred nearest sections were looked at, not all 19 million.
    let looked_at = builder.distances.len();
    assert!(looked_at < 100 * 4096, "{looked_at}");
    assert_same(&got, &reference(&world, eye, 2.0), "a full world");
}

/// `count` torches in one section's bottom layers.
fn torches(count: usize) -> SectionLights {
    (0..count)
        .map(|i| LightSrc {
            local: [(i % 16) as u8, (i / 256) as u8, (i / 16 % 16) as u8],
            kind: material::light_kind::TORCH,
        })
        .collect()
}

/// Frames until the worker's list is in use, a little apart like real ones.
fn frames_until_changed(
    lists: &mut LightLists,
    world: &LightSections,
    generation: u64,
    eye: DVec3,
) -> u32 {
    for frame in 1..2000 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        if lists.update(world, generation, eye, 1.0) {
            return frame;
        }
    }
    panic!("the worker never finished");
}

#[test]
fn a_short_list_is_there_in_the_same_frame() {
    let eye = DVec3::new(8.0, 70.0, 8.0);
    let mut world = LightSections::default();
    let mut lists = LightLists::new();
    assert!(lists.update(&world, 0, eye, 1.0), "the first grid, empty");
    assert_eq!(lists.current.lights.len(), 0);
    assert_eq!(lists.current.cells.len(), CELLS);
    assert!(!lists.update(&world, 0, eye, 1.0), "nothing changed");

    world.insert(ChunkSectionPos::new(0, 4, 0), torches(LIGHTS_AT_ONCE));
    assert!(lists.update(&world, 1, eye, 1.0));
    assert_eq!(lists.current.lights.len(), LIGHTS_AT_ONCE);
    assert!(lists.worker.is_none(), "short lists start no thread");
    // A step inside the cell changes nothing, one over the line moves the grid.
    assert!(!lists.update(&world, 1, eye + DVec3::new(3.0, 0.0, 0.0), 1.0));
    assert!(lists.update(&world, 1, eye + DVec3::new(8.0, 0.0, 0.0), 1.0));
    // Gone from the world, gone from the list.
    world.clear();
    assert!(lists.update(&world, 2, eye, 1.0));
    assert_eq!(lists.current.lights.len(), 0);
}

#[test]
fn a_long_list_comes_from_the_worker_and_the_old_one_stands_until_then() {
    let eye = DVec3::new(8.0, 70.0, 8.0);
    let mut world = LightSections::default();
    world.insert(ChunkSectionPos::new(0, 4, 0), torches(10));
    let mut lists = LightLists::new();
    assert!(lists.update(&world, 0, eye, 1.0));

    world.insert(ChunkSectionPos::new(1, 4, 0), torches(LIGHTS_AT_ONCE + 1));
    let before = lists.current.key;
    assert!(!lists.update(&world, 1, eye, 1.0), "handed to the worker");
    assert_eq!(lists.current.lights.len(), 10, "the old list stands, whole");
    assert_eq!(lists.current.key, before);
    frames_until_changed(&mut lists, &world, 1, eye);
    assert_eq!(lists.current.lights.len(), 10 + LIGHTS_AT_ONCE + 1);
    assert_same(
        &lists.current,
        &GridLists {
            key: lists.current.key,
            ..reference(&world, eye, 1.0)
        },
        "from the worker",
    );
    assert!(!lists.update(&world, 1, eye, 1.0), "nothing changed");
}

#[test]
fn changes_during_a_build_are_caught_up_with() {
    let eye = DVec3::new(8.0, 70.0, 8.0);
    let mut world = LightSections::default();
    let mut lists = LightLists::new();
    world.insert(ChunkSectionPos::new(0, 4, 0), torches(LIGHTS_AT_ONCE + 1));
    // A change every frame, faster than the lists come: each one that comes is used.
    let mut used = 0;
    for generation in 1..200 {
        world.insert(
            ChunkSectionPos::new(1, 4, 0),
            torches(1 + generation as usize),
        );
        used += u32::from(lists.update(&world, generation, eye, 1.0));
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(used >= 5, "{used} lists came during the changes");
    // Then the last state arrives.
    while lists.current.key != Some(GridKey::around(eye, 199, 1.0)) {
        frames_until_changed(&mut lists, &world, 199, eye);
    }
    assert_eq!(lists.current.lights.len(), LIGHTS_AT_ONCE + 1 + 200);
}

#[test]
fn an_old_long_list_never_replaces_a_newer_short_one() {
    let eye = DVec3::new(8.0, 40.0, 8.0);
    let mut world = LightSections::default();
    for x in -8..8 {
        for z in -8..8 {
            world.insert(ChunkSectionPos::new(x, 2, z), torches(64));
        }
    }
    let mut lists = LightLists::new();
    assert!(!lists.update(&world, 1, eye, 1.0), "handed to the worker");
    // Another world, or a teleport to where there are no lights: they go at once.
    world.clear();
    assert!(lists.update(&world, 2, eye, 1.0));
    assert_eq!(lists.current.lights.len(), 0);
    let key = lists.current.key;
    for _ in 0..300 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        assert!(
            !lists.update(&world, 2, eye, 1.0),
            "the old world's lights came back"
        );
        if lists.building.is_none() {
            break;
        }
    }
    assert!(lists.building.is_none(), "the worker finished");
    assert_eq!((lists.current.lights.len(), lists.current.key), (0, key));
}

/// At once: a long list is there in its own frame, also while the worker is still at another, and
/// what the worker brings later never comes into use.
#[test]
fn a_frame_that_must_not_wait_builds_its_own_long_list() {
    let eye = DVec3::new(8.0, 70.0, 8.0);
    let mut world = LightSections::default();
    let mut lists = LightLists::new();
    let nothing_comes = |lists: &mut LightLists, world: &LightSections| {
        for _ in 0..300 {
            assert!(!lists.update(world, 3, eye, 1.0), "nothing changed");
            if lists.building.is_none() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("the worker never finished");
    };
    for generation in 1..=3 {
        let lights = torches(LIGHTS_AT_ONCE + 1);
        world.insert(ChunkSectionPos::new(generation, 4, 0), lights);
        lists.at_once = generation > 1;
        let there = lists.update(&world, generation as u64, eye, 1.0);
        assert_eq!(there, generation > 1, "list {generation}");
    }
    let whole = GridLists {
        key: Some(GridKey::around(eye, 3, 1.0)),
        ..reference(&world, eye, 1.0)
    };
    assert_same(&lists.current, &whole, "built within the frame");
    nothing_comes(&mut lists, &world);

    // While the worker is at the very same list.
    lists.at_once = false;
    lists.current = GridLists::default();
    assert!(!lists.update(&world, 3, eye, 1.0), "handed to the worker");
    lists.at_once = true;
    assert!(lists.update(&world, 3, eye, 1.0));
    assert_same(&lists.current, &whole, "built within the frame");
    nothing_comes(&mut lists, &world);
    assert_same(&lists.current, &whole, "and it stays");
}

#[test]
fn a_dead_worker_is_replaced() {
    let eye = DVec3::new(8.0, 70.0, 8.0);
    let mut world = LightSections::default();
    world.insert(ChunkSectionPos::new(0, 4, 0), torches(LIGHTS_AT_ONCE + 1));
    let mut lists = LightLists::new();
    let (jobs, _) = mpsc::channel();
    let (_, done) = mpsc::channel();
    lists.worker = Some(Worker { jobs, done });
    lists.building = Some(GridKey::around(eye, 0, 1.0));
    frames_until_changed(&mut lists, &world, 1, eye);
    assert_eq!(lists.current.lights.len(), LIGHTS_AT_ONCE + 1);
}

#[test]
fn a_torch_and_a_glowstone_block_are_found_once_each() {
    let mut mesh = ChunkMesh::empty(ChunkSectionPos::new(0, 4, 0));
    let torch = [material::EMISSIVE, material::light_kind::TORCH];
    let v = |p: [f32; 3], meta: [u8; 2]| {
        TerrainVertex::new(p, [0.0, 0.0], [255; 4], [240, 0, meta[0], meta[1]])
    };
    // Two faces of a torch at (3, 2, 5) (inside the block, like the model's faces).
    for x in [3.45f32, 3.55] {
        mesh.cutout.push_quad([
            v([x, 2.0, 5.45], torch),
            v([x, 2.0, 5.55], torch),
            v([x, 2.6, 5.55], torch),
            v([x, 2.6, 5.45], torch),
        ]);
    }
    // The top face of glowstone at (7, 7, 7): on the block's boundary, facing up.
    let glow = [material::EMISSIVE, material::light_kind::GLOWSTONE];
    mesh.solid.push_quad([
        v([7.0, 8.0, 7.0], glow),
        v([7.0, 8.0, 8.0], glow),
        v([8.0, 8.0, 8.0], glow),
        v([8.0, 8.0, 7.0], glow),
    ]);
    let found = scan_lights(&mesh);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.contains(&LightSrc {
        local: [3, 2, 5],
        kind: material::light_kind::TORCH
    }));
    assert!(found.contains(&LightSrc {
        local: [7, 7, 7],
        kind: material::light_kind::GLOWSTONE
    }));
}

#[test]
fn every_light_kind_has_a_profile() {
    for kind in 1..=material::light_kind::MAX {
        let (color, intensity, range, ..) = light_profile(kind);
        assert!(intensity > 0.0 && range >= 7.0, "kind {kind}");
        assert!(color.iter().all(|c| (0.0..=1.0).contains(c)));
    }
}

/// How long the lists take to build, against the plain rule (`--ignored --nocapture`).
#[test]
#[ignore = "timing, for a release-like build"]
fn light_list_timings() {
    let mut random = Random(5);
    let eye = DVec3::new(3.0, 34.6, -5.0);
    let sea: SectionLights = (0..64u8)
        .map(|i| LightSrc {
            local: [i % 8 * 2, 15, i / 8 * 2],
            kind: material::light_kind::LAVA,
        })
        .collect();
    let mut worlds: Vec<(String, LightSections)> = Vec::new();
    for count in [30, 100, 250, 512, 1000, 4000, 8000, 16_000] {
        worlds.push((
            format!("{count} random torches"),
            random_world(&mut random, eye, count / 4, 7),
        ));
    }
    let mut lava = LightSections::default();
    for x in -11..11 {
        for z in -11..11 {
            lava.insert(ChunkSectionPos::new(x, 1, z), Arc::clone(&sea));
        }
    }
    worlds.push(("a lava sea".to_owned(), lava));
    let mut builder = Builder::new();
    for (name, world) in &worlds {
        let time = |f: &mut dyn FnMut()| {
            let mut took: Vec<f64> = (0..9)
                .map(|_| {
                    let start = std::time::Instant::now();
                    f();
                    start.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            took.sort_by(f64::total_cmp);
            took[4]
        };
        let mut lights = 0;
        let new = time(&mut || lights = built(&mut builder, world, eye, 1.0).lights.len());
        let old = time(&mut || drop(reference(world, eye, 1.0)));
        let key = GridKey::around(eye, 0, 1.0);
        let gather = time(&mut || drop(GridJob::gather(world, key, eye, 1.0)));
        eprintln!(
            "{name}: {lights} lights, {new:.3} ms (plain rule {old:.3}, snapshot {gather:.4})"
        );
    }
}
