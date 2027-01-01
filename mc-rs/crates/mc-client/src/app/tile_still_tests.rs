//! Closed chests, signs and heads drawn from their kept shapes, against the same frames with every
//! model built anew (test only): equal to the byte.
//!
//! A child of `tile_crack_tests`, whose client it drives. Needs the vanilla jar and a GPU adapter;
//! skips without either.

use super::*;
use crate::app::tiles::STILL_TILES_OFF;

/// One frame each way, which must be one picture and the same geometry. `still` of the tile
/// entities in view stand still.
fn same(rig: &mut Rig, camera: &Camera, still: usize, what: &str) -> Vec<u8> {
    let kept = rig.frame(camera);
    let (kept_vertices, count) = geometry(rig);
    assert_eq!(count, still, "{what}: drawn from a kept shape");
    STILL_TILES_OFF.set(true);
    let built = rig.frame(camera);
    let (built_vertices, count) = geometry(rig);
    assert_eq!(count, 0, "{what}: all built anew");
    STILL_TILES_OFF.set(false);
    let different = kept.iter().zip(&built).filter(|(a, b)| a != b).count();
    assert_eq!(different, 0, "{what}: bytes that differ");
    assert_eq!(kept_vertices, built_vertices, "{what}: vertices");
    kept
}

/// The frame's tile entity vertices, and how many tile entities are drawn from a kept shape.
fn geometry(rig: &Rig) -> (usize, usize) {
    let tiles = rig.client.tiles.as_ref().expect("installed");
    tiles.with(|phase| (phase.vertex_count(), phase.still_count()))
}

/// The pixels something was drawn on.
fn drawn(frame: &[u8]) -> usize {
    (0..SIZE * SIZE)
        .filter(|&i| {
            let got = pixel_of(frame, i);
            got.iter()
                .zip(CLEAR)
                .any(|(&a, b)| a.abs_diff(b) > TOLERANCE)
        })
        .count()
}

/// Cameras around the scenes below, none of them at a round position.
fn cameras() -> Vec<Camera> {
    [
        ([1.7531, 66.3177, 6.9113], [3.0, 64.4, 0.5], 70.0),
        ([-1.2903, 65.0719, -3.3377], [3.0, 64.5, 0.5], 60.0),
        ([8.6171, 65.9301, 2.7219], [3.0, 64.3, 0.5], 60.0),
        ([3.1417, 70.7183, 0.5772], [3.0, 64.0, 0.6], 60.0),
        ([31.4159, 75.2653, 38.9793], [3.0, 64.4, 0.5], 9.0),
    ]
    .map(|(eye, target, fov)| looking_at(eye, target, fov))
    .to_vec()
}

/// A row along X, a block of air between two.
fn row(blocks: &[(u16, u8)]) -> Scene {
    let row: Vec<_> = blocks
        .iter()
        .enumerate()
        .map(|(i, &(id, meta))| ((i as i32 * 2 - 2, 64, 0), id, meta))
        .collect();
    scene(&row)
}

#[test]
fn chests_of_every_kind_are_the_same_picture() {
    let Some(mut rig) = Rig::new() else { return };
    for id in [CHEST, TRAPPED_CHEST, ENDER_CHEST] {
        for christmas in [false, true] {
            rig.client.tile_models.christmas = christmas;
            rig.set(&row(&[(id, 2), (id, 3), (id, 4), (id, 5), (id, 3)]));
            for camera in cameras() {
                let frame = same(&mut rig, &camera, 5, &format!("{id} christmas {christmas}"));
                assert!(drawn(&frame) > 1_000, "{id}: the chests are in view");
            }
        }
    }
    rig.client.tile_models.christmas = false;
    for id in [CHEST, TRAPPED_CHEST] {
        for meta in 2..=5 {
            let mut pairs = scene(&[]);
            for (x, z, dx, dz) in [(-1, 0, 1, 0), (2, 0, 0, 1), (4, 1, 1, 0), (7, 0, 0, 1)] {
                pairs.blocks.insert((x, 64, z), (id, meta));
                pairs.blocks.insert((x + dx, 64, z + dz), (id, meta));
            }
            rig.set(&pairs);
            for camera in cameras() {
                same(&mut rig, &camera, 4, &format!("double {id} {meta}"));
            }
        }
    }
}

/// A lid on its way up or down is built as before, among chests that stand still, and the chest
/// stands still again once it is shut.
#[test]
fn a_chest_that_opens_and_closes_is_the_same_picture() {
    let Some(mut rig) = Rig::new() else { return };
    rig.set(&row(&[
        (CHEST, 3),
        (CHEST, 3),
        (ENDER_CHEST, 3),
        (CHEST, 2),
    ]));
    let camera = looking_at([1.7531, 66.3177, 6.9113], [1.5, 64.4, 0.5], 60.0);
    let shut = same(&mut rig, &camera, 4, "shut");
    let mut last = shut.clone();
    for (prev, lid) in [(0.0, 0.1), (0.1, 0.2), (0.9, 1.0), (1.0, 1.0), (0.1, 0.0)] {
        for x in [0, 2] {
            let pos = BlockPos::new(x, 64, 0);
            let entity = rig.world().tile_entity_or_create(pos).expect("a chest");
            let mc_world::TileData::Chest(chest) = &mut entity.data else {
                panic!("a chest");
            };
            (chest.prev_lid_angle, chest.lid_angle) = (prev, lid);
        }
        let frame = same(&mut rig, &camera, 2, &format!("lid {prev} to {lid}"));
        // `partialTicks` is one here, so the last step already shows the shut chest.
        assert_eq!(frame == shut, lid == 0.0, "lid {lid}");
        assert!(frame != last || lid == 1.0, "lid {lid} shows");
        last = frame;
    }
    for x in [0, 2] {
        let entity = rig.world().tile_entity_or_create(BlockPos::new(x, 64, 0));
        let Some(mc_world::TileData::Chest(chest)) = entity.map(|entity| &mut entity.data) else {
            panic!("a chest");
        };
        chest.prev_lid_angle = 0.0;
    }
    assert!(same(&mut rig, &camera, 4, "shut again") == shut);
}

/// A chest that gets a neighbour, or loses it, changes its model in the same frame.
#[test]
fn a_chest_that_becomes_double_is_the_same_picture() {
    let Some(mut rig) = Rig::new() else { return };
    let camera = looking_at([1.7531, 66.3177, 5.9113], [1.0, 64.4, 0.5], 50.0);
    rig.set(&scene(&[((0, 64, 0), CHEST, 3)]));
    let single = same(&mut rig, &camera, 1, "single");
    let beside = BlockPos::new(1, 64, 0);
    rig.world()
        .set_block(beside, BlockState::new(BlockId(CHEST), 3));
    let double = same(&mut rig, &camera, 1, "double");
    assert!(double != single);
    rig.world().set_block(beside, BlockState::AIR);
    assert!(same(&mut rig, &camera, 1, "single again") == single);
}

/// Every sign, with plain, coloured, styled and wide text, and after each thing that changes it.
#[test]
fn signs_and_their_text_are_the_same_picture() {
    let Some(mut rig) = Rig::new() else { return };
    let lines = [
        "\u{a7}c\u{a7}lBold red",
        "\u{a7}n\u{a7}munder\u{a7}r plain",
        "\u{a7}a\u{a7}oslanted \u{263a}",
        "a line that is far too wide for a sign",
    ];
    let mut signs: Vec<(u16, u8)> = (0..16).map(|meta| (STANDING_SIGN, meta)).collect();
    signs.extend((2..=5).map(|meta| (WALL_SIGN, meta)));
    for part in signs.chunks(5) {
        rig.set(&row(part));
        for i in 0..part.len() as i32 {
            let pos = BlockPos::new(i * 2 - 2, 64, 0);
            assert!(rig.world().apply_sign_text(pos, lines.map(str::to_owned)));
        }
        for camera in cameras() {
            same(&mut rig, &camera, part.len(), &format!("signs {part:?}"));
        }
    }

    // One sign, close enough to read.
    rig.set(&scene(&[((0, 64, 0), WALL_SIGN, 3)]));
    let camera = looking_at([0.2571, 64.6113, 1.1939], [0.5, 64.5, 0.0], 50.0);
    let pos = BlockPos::new(0, 64, 0);
    let blank = same(&mut rig, &camera, 1, "blank");
    let mut seen = vec![blank];
    let mut new = |frame: Vec<u8>, what: &str| {
        assert!(!seen.contains(&frame), "{what} shows");
        seen.push(frame);
    };
    assert!(rig.world().apply_sign_text(pos, lines.map(str::to_owned)));
    new(same(&mut rig, &camera, 1, "text"), "the text");
    let other = ["", "one line", "", ""];
    assert!(rig.world().apply_sign_text(pos, other.map(str::to_owned)));
    new(same(&mut rig, &camera, 1, "other text"), "another text");
    rig.world().set_has_sky_light(false);
    for level in [12_u8, 4] {
        let block = mc_world::SkyBlock::Block;
        rig.world().set_light_for(block, pos, level);
        new(same(&mut rig, &camera, 1, "light"), "the light");
    }
    {
        let sign = rig.world().tile_entity_or_create(pos).expect("a sign");
        let mc_world::TileData::Sign(sign) = &mut sign.data else {
            panic!("a sign");
        };
        sign.line_being_edited = 1;
    }
    new(same(&mut rig, &camera, 1, "edited"), "the cursor");
    rig.world()
        .set_block(pos, BlockState::new(BlockId(WALL_SIGN), 2));
    rig.world()
        .set_block(pos, BlockState::new(BlockId(STANDING_SIGN), 1));
    same(&mut rig, &camera, 1, "another sign in its place");
}

/// A sign that is not in view for a while, or all signs under another font, start over.
#[test]
fn a_signs_kept_text_is_dropped_when_it_is_out_of_view() {
    let Some(mut rig) = Rig::new() else { return };
    rig.set(&scene(&[((0, 64, 0), WALL_SIGN, 3)]));
    let camera = looking_at([0.2571, 64.6113, 1.1939], [0.5, 64.5, 0.0], 50.0);
    let pos = BlockPos::new(0, 64, 0);
    let lines = ["one", "two", "three", "four"].map(str::to_owned);
    assert!(rig.world().apply_sign_text(pos, lines));
    let frame = same(&mut rig, &camera, 1, "in view");
    assert_eq!(rig.client.sign_text_cache.kept_signs(), 1);
    let far = looking_at([0.5, 64.6, 90.0], [0.5, 64.5, 0.0], 50.0);
    for _ in 0..300 {
        rig.client.upload_tile_entities(&rig.gpu, &far, 1.0);
    }
    assert_eq!(rig.client.sign_text_cache.kept_signs(), 0);
    assert!(same(&mut rig, &camera, 1, "in view again") == frame);
}

/// Every head on every side, and a player's head before and after its skin has arrived.
#[test]
fn heads_are_the_same_picture() {
    let Some(mut rig) = Rig::new() else { return };
    for kind in 0..=5 {
        for rotation in [0, 3, 15] {
            let heads = Scene {
                skull: (kind, rotation),
                ..row(&[(SKULL, 1), (SKULL, 2), (SKULL, 3), (SKULL, 4), (SKULL, 5)])
            };
            rig.set(&heads);
            for camera in cameras() {
                same(&mut rig, &camera, 5, &format!("head {kind} {rotation}"));
            }
        }
    }

    let id = uuid::Uuid::from_u128(0x0011_2233_4455_4677_8899_aabb_ccdd_eeff);
    rig.set(&Scene {
        skull: (3, 2),
        ..scene(&[((0, 64, 0), SKULL, 1)])
    });
    {
        let pos = BlockPos::new(0, 64, 0);
        let entity = rig.world().tile_entity_or_create(pos).expect("a head");
        let mc_world::TileData::Skull(skull) = &mut entity.data else {
            panic!("a head");
        };
        skull.owner_profile = Some(mc_auth::GameProfile {
            id: Some(id),
            name: "Dev".to_owned(),
            properties: Vec::new(),
        });
    }
    let camera = looking_at([1.0127, 64.9173, 1.7719], [0.5, 64.25, 0.5], 40.0);
    let early = same(&mut rig, &camera, 1, "before the skin");
    let key = format!("mc-render/entity/skin/{id}");
    let skin = mc_render::entity::SkinTexture {
        rgba: (0..64 * 64)
            .flat_map(|i| [(i % 251) as u8, (i / 64) as u8, 200, 255])
            .collect(),
        layout: mc_render::entity::skin::SkinLayout::Modern64x64,
        model: mc_render::entity::skin::SkinModel::default_for_uuid(id.as_u128()),
    };
    mc_render::entity::skin::publish_shared_skin(&key, &skin);
    let late = same(&mut rig, &camera, 1, "after the skin");
    assert!(early != late, "the skin shows");
}

/// A mined chest or sign is built anew for its cracks, whatever stands still around it.
#[test]
fn mined_ones_among_the_others_are_the_same_picture() {
    let Some(mut rig) = Rig::new() else { return };
    rig.set(&row(&[
        (CHEST, 3),
        (ENDER_CHEST, 3),
        (STANDING_SIGN, 1),
        (SKULL, 1),
        (CHEST, 3),
    ]));
    let camera = looking_at([1.7531, 66.3177, 6.9113], [2.5, 64.4, 0.5], 60.0);
    let mut last = same(&mut rig, &camera, 5, "whole");
    for (mined, (breaker, x)) in [(7, -2), (8, 0), (9, 2), (10, 4)].into_iter().enumerate() {
        rig.breaking(breaker, (x, 64, 0), 6);
        let what = format!("{breaker} mines");
        let frame = same(&mut rig, &camera, 4 - mined, &what);
        assert!(frame != last, "{breaker}'s crack shows");
        last = frame;
    }
}

/// Everything at once from forty places, as a moving player sees it, and in the light of its own
/// block.
#[test]
fn a_mixed_scene_is_the_same_picture_from_everywhere() {
    let Some(mut rig) = Rig::new() else { return };
    let mut mixed = scene(&[]);
    let kinds = [
        (CHEST, 3),
        (STANDING_SIGN, 5),
        (SKULL, 1),
        (ENDER_CHEST, 4),
        (STANDING_SIGN, 5),
        (SKULL, 1),
        (TRAPPED_CHEST, 2),
        (CHEST, 5),
        (STANDING_SIGN, 14),
    ];
    // Each touches the next: a chest beside a chest of the other kind stays single.
    for (i, kind) in kinds.iter().cycle().take(27).enumerate() {
        let i = i as i32;
        mixed
            .blocks
            .insert((i % 9, 64 + i / 9 * 2, i / 9 * 3 - 3), *kind);
    }
    mixed.skull = (4, 11);
    rig.set(&mixed);
    let at: Vec<BlockPos> = mixed
        .blocks
        .keys()
        .map(|&(x, y, z)| BlockPos::new(x, y, z))
        .collect();
    let world = rig.world();
    world.set_has_sky_light(false);
    for (i, &pos) in at.iter().enumerate() {
        world.set_light_for(mc_world::SkyBlock::Block, pos, (i % 16) as u8);
        if world.block_at(pos).block().0 == STANDING_SIGN {
            let lines = ["one", "\u{a7}4\u{a7}ltwo", "", "four"];
            assert!(world.apply_sign_text(pos, lines.map(str::to_owned)));
        }
    }
    let mut seen = Vec::new();
    for step in 0..40 {
        let t = f64::from(step) * 0.7303;
        let eye = [
            4.5 + 9.31 * t.sin(),
            65.62 + 4.17 * (t * 0.37).cos(),
            8.77 * t.cos(),
        ];
        let camera = looking_at(eye, [4.1, 66.0, 0.3], 70.0);
        let frame = same(&mut rig, &camera, 27, &format!("from {eye:?}"));
        assert!(drawn(&frame) > 500, "{eye:?}: something is in view");
        assert!(!seen.contains(&frame));
        seen.push(frame);
    }
}

/// The 64-block limit is where it was, for a chest, a sign with its text and a head.
#[test]
fn the_distance_limit_is_the_same() {
    let Some(mut rig) = Rig::new() else { return };
    for (id, meta) in [(CHEST, 3), (WALL_SIGN, 3), (SKULL, 1)] {
        rig.set(&scene(&[((0, 64, 0), id, meta)]));
        if id == WALL_SIGN {
            let lines = ["far", "away", "", ""].map(str::to_owned);
            assert!(rig.world().apply_sign_text(BlockPos::new(0, 64, 0), lines));
        }
        for (distance, still) in [(31.0, 1), (63.9, 1), (64.1, 0), (90.0, 0)] {
            let camera = looking_at([0.5, 64.5, 0.5 + distance], [0.5, 64.4, 0.5], 2.0);
            let frame = same(&mut rig, &camera, still, &format!("{id} at {distance}"));
            assert_eq!(drawn(&frame) > 0, still == 1, "{id} at {distance}");
        }
    }
}

/// Another font lays every sign out again: Force Unicode Font switched on and off.
#[test]
fn a_sign_follows_the_font() {
    let Some(mut rig) = Rig::new() else { return };
    rig.set(&scene(&[((0, 64, 0), WALL_SIGN, 3)]));
    let camera = looking_at([0.2571, 64.6113, 1.1939], [0.5, 64.5, 0.0], 50.0);
    let lines = ["one", "\u{a7}ntwo", "three", "four"].map(str::to_owned);
    assert!(rig.world().apply_sign_text(BlockPos::new(0, 64, 0), lines));
    let plain = same(&mut rig, &camera, 1, "the usual font");
    let unicode = rig.client.font.unicode_flag();
    rig.client.font.set_unicode_flag(!unicode);
    let other = same(&mut rig, &camera, 1, "the other font");
    assert!(other != plain, "the font shows");
    rig.client.font.set_unicode_flag(unicode);
    assert!(same(&mut rig, &camera, 1, "the usual font again") == plain);
}

/// A resource pack in this game folder with other chests, signs and heads, and with letters of
/// another width.
fn write_pack(game: &std::path::Path) {
    let pack = game.join("resourcepacks").join("Repaint");
    let textures = pack.join("assets/minecraft/textures");
    for folder in ["entity/chest", "entity/skeleton", "font"] {
        std::fs::create_dir_all(textures.join(folder)).expect("a folder");
    }
    let about = br#"{"pack":{"pack_format":1,"description":"repaint"}}"#;
    std::fs::write(pack.join("pack.mcmeta"), about).expect("pack.mcmeta");
    for (file, width, height) in [
        ("entity/chest/normal.png", 64, 64),
        ("entity/chest/normal_double.png", 128, 64),
        ("entity/chest/ender.png", 64, 64),
        ("entity/sign.png", 64, 32),
        ("entity/skeleton/skeleton.png", 64, 32),
    ] {
        image::RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([(x * 3 % 256) as u8, (y * 7 % 256) as u8, 90, 255])
        })
        .save(textures.join(file))
        .expect(file);
    }
    image::RgbaImage::from_fn(128, 128, |x, y| {
        let ink = x % 8 < 3 && y % 8 < 7;
        image::Rgba([255, 255, 255, if ink { 255 } else { 0 }])
    })
    .save(textures.join("font/ascii.png"))
    .expect("ascii.png");
}

/// Other resource packs, and the old ones again, put in place beside the game or inside one
/// frame: the picture is the one of a game that started with them, the old one stays until then,
/// and the stages that drew it are gone with all they had on the graphics card.
#[test]
fn new_resource_packs_are_the_same_picture_as_a_fresh_start() {
    const VIEW: usize = 6;
    let look = [
        looking_at([1.7531, 66.3177, 6.9113], [2.0, 64.4, 0.5], 70.0),
        looking_at([1.8127, 65.0713, 2.3719], [1.5, 64.6, 0.5], 45.0),
    ];
    let prepare = |rig: &mut Rig| {
        rig.set(&scene(&[
            ((-2, 64, 0), CHEST, 3),
            ((-1, 64, 0), CHEST, 3),
            ((1, 64, 0), STANDING_SIGN, 1),
            ((3, 64, 0), SKULL, 1),
            ((4, 64, 0), ENDER_CHEST, 3),
            ((5, 64, 0), CHEST, 3),
            ((0, 65, 0), WALL_SIGN, 3),
        ]));
        for pos in [BlockPos::new(1, 64, 0), BlockPos::new(0, 65, 0)] {
            let lines = ["Hello", "\u{a7}4\u{a7}lil W", "\u{a7}n12:30", "|.|"];
            assert!(rig.world().apply_sign_text(pos, lines.map(str::to_owned)));
        }
    };
    let pictures = |rig: &mut Rig, what: &str| {
        Rig::only_tiles(&mut rig.phases);
        look.each_ref().map(|camera| same(rig, camera, VIEW, what))
    };
    let started_with_it = {
        let Some(mut rig) = Rig::start(|game| {
            write_pack(game);
            let options = game.join("options.txt");
            std::fs::write(options, "resourcePacks:[\"Repaint\"]\n").expect("options.txt");
        }) else {
            return;
        };
        prepare(&mut rig);
        pictures(&mut rig, "started with the pack")
    };
    let Some(mut rig) = Rig::start(write_pack) else {
        return;
    };
    prepare(&mut rig);
    let started_without = pictures(&mut rig, "started without");
    assert!(started_with_it[0] != started_without[0]);
    assert!(started_with_it[1] != started_without[1]);

    let mut shown = &started_without;
    for (beside, packs, expected) in [
        (true, vec!["Repaint".to_owned()], &started_with_it),
        (true, vec![], &started_without),
        (false, vec!["Repaint".to_owned()], &started_with_it),
        (false, vec![], &started_without),
    ] {
        let what = format!("{packs:?}, beside the game: {beside}");
        let old_tiles = std::rc::Rc::downgrade(&rig.client.tiles.as_ref().expect("installed").0);
        let render = rig.client.render.as_ref().expect("installed");
        let old_nameplates = std::rc::Rc::downgrade(&render.nameplates.0);
        rig.client.settings.resource_packs = packs;
        if beside {
            rig.client.schedule_pack_reload();
            rig.client.change_packs(&rig.gpu, &mut rig.phases);
            let started = std::time::Instant::now();
            let mut before = 0;
            while rig.client.is_changing_packs() {
                assert!(started.elapsed().as_secs() < 120, "{what}: never ready");
                let frame = rig.frame(&look[before % 2]);
                assert!(
                    frame == shown[before % 2],
                    "{what}: the old packs until then"
                );
                before += 1;
                rig.client.mesh_for_new_packs(&rig.gpu, &look[0]);
                rig.client.change_packs(&rig.gpu, &mut rig.phases);
            }
            assert!(before > 0);
        } else {
            rig.client
                .reload_resource_packs(Some(&rig.gpu), Some(&mut rig.phases), &mut |_, _| {})
                .expect("reload");
        }
        assert!(
            old_tiles.upgrade().is_none(),
            "{what}: chests, signs, heads"
        );
        assert!(old_nameplates.upgrade().is_none(), "{what}: letters");
        let now = pictures(&mut rig, &what);
        assert!(now == *expected, "{what}: as after a fresh start");
        shown = expected;
    }
}

/// What `upload_tile_entities` costs both ways, in turns. Run by hand in an optimised build:
/// `cargo test --profile perf-ab -p mc-client --lib still_tile_cost -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn still_tile_cost() {
    let Some(mut rig) = Rig::new() else { return };
    let camera = looking_at([8.0, 72.0, 24.0], [8.0, 64.0, 0.0], 80.0);
    let grid = |id, meta| {
        let blocks: Vec<_> = (0..64)
            .map(|i| ((i % 8 * 2, 64, i / 8 * 2), id, meta))
            .collect();
        scene(&blocks)
    };
    let mut double = scene(&[]);
    for i in 0..64 {
        for x in 0..2 {
            let at = (i % 8 * 3 + x, 64, i / 8 * 2);
            double.blocks.insert(at, (CHEST, 3));
        }
    }
    let skull = Scene {
        skull: (3, 5),
        ..grid(SKULL, 1)
    };
    for (what, scene) in [
        ("64 chests", grid(CHEST, 3)),
        ("64 double chests", double),
        ("64 signs", grid(WALL_SIGN, 3)),
        ("64 heads", skull),
    ] {
        rig.set(&scene);
        if what == "64 signs" {
            for &(x, y, z) in scene.blocks.keys() {
                let lines = [
                    "[Lobby 12]",
                    "\u{a7}2Mega Doubles",
                    "12 of 24",
                    "\u{a7}lclick to join",
                ];
                let pos = BlockPos::new(x, y, z);
                assert!(rig.world().apply_sign_text(pos, lines.map(str::to_owned)));
            }
        }
        rig.frame(&camera);
        let mut micros = [Vec::new(), Vec::new()];
        for round in 0..400 {
            for turn in 0..2 {
                let off = (round + turn) % 2 == 1;
                STILL_TILES_OFF.set(off);
                for warm in [true, false] {
                    let render = rig.client.render.as_ref().expect("installed");
                    render.nameplates.with(|phase| phase.begin());
                    let start = std::time::Instant::now();
                    rig.client.upload_tile_entities(&rig.gpu, &camera, 1.0);
                    if !warm {
                        micros[usize::from(off)].push(start.elapsed().as_secs_f64() * 1e6);
                    }
                }
                STILL_TILES_OFF.set(false);
                // Sends the frame's uploads off, as a frame would.
                rig.gpu.queue.submit([]);
            }
        }
        let [kept, built] = micros.map(|mut all| {
            all.sort_by(f64::total_cmp);
            all[all.len() / 2]
        });
        eprintln!("{what}: {built:.1} us built anew, {kept:.1} us kept");
    }
}
