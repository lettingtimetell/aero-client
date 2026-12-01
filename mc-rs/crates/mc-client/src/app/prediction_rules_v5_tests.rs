//! The 1.7.10 local predictions against the Java bodies they port, each with the 1.8.9 model's
//! answer for the same click where 1.8.9 has one (the negative control).

use super::*;

use crate::app::interact as v47;

fn state(name: &str, meta: u8) -> BlockState {
    BlockState::new(mc_data::block_by_name(name).expect(name), meta)
}

fn stack(id: i16, damage: i16) -> ItemStack {
    ItemStack {
        item_id: id,
        count: 1,
        damage,
        nbt: None,
    }
}

/// A loaded column at chunk (0, 0), every section present and empty, then `blocks`.
fn world_of(blocks: &[(BlockPos, BlockState)]) -> World {
    let mut world = World::new();
    let bitmask = u16::MAX;
    let data = vec![0u8; mc_world::expected_chunk_data_len(bitmask, true, true)];
    world
        .apply_chunk_data(BlockPos::new(8, 64, 8).chunk_pos(), true, bitmask, &data)
        .expect("an empty column decodes");
    for &(pos, block) in blocks {
        world.set_block(pos, block);
    }
    world
}

/// A player standing at the origin's column with `yaw`, eye at 65.62.
fn placer(yaw: f32) -> PlacerV5 {
    PlacerV5 {
        yaw,
        pos: DVec3::new(0.5, 65.62, 0.5),
        y_offset: 1.62,
    }
}

/// The single state a result places at `pos`, if any.
fn placed_at(result: &BlockUseResult, pos: BlockPos) -> Option<BlockState> {
    let placements: Vec<BlockUsePlacement> = match result {
        BlockUseResult::Consumed {
            placement: Some(placement),
            ..
        } => vec![*placement],
        BlockUseResult::ConsumedPair { placements, .. } => placements.to_vec(),
        BlockUseResult::ConsumedMany { placements, .. } => placements.clone(),
        _ => Vec::new(),
    };
    placements
        .into_iter()
        .find(|placement| placement.pos == pos)
        .map(|placement| placement.state)
}

#[test]
fn plain_item_blocks_drop_the_damage_and_the_subclasses_keep_it() {
    // java17 `Item.getMetadata` is 0 for a plain `ItemBlock` (stone has no variants in 1.7.10).
    assert_eq!(item_metadata(&stack(1, 3), BlockId(1)), 0);
    assert_eq!(item_metadata(&stack(35, 14), BlockId(35)), 14);
    assert_eq!(item_metadata(&stack(18, 1), BlockId(18)), 5);
    assert_eq!(item_metadata(&stack(145, 2), BlockId(145)), 8);
    assert_eq!(item_metadata(&stack(33, 0), BlockId(33)), 7);
    assert_eq!(item_metadata(&stack(50, 5), BlockId(50)), 0);
}

#[test]
fn a_huge_mushroom_block_is_placed_with_metadata_0_in_1_7_10() {
    // java17: a plain `ItemBlock`, whose `getMetadata` drops the stack's damage
    // (`item/Item.java:448-451`), and no huge-mushroom `onBlockPlaced`, so the block is set with
    // metadata 0 whatever the stack says. Vanilla 1.8.9 places the block's default state instead
    // (`BlockHugeMushroom.onBlockPlaced`); the 1.7.10 path keeps its own 0 whatever the 1.8.9
    // model writes.
    let floor = BlockPos::new(8, 64, 8);
    let world = world_of(&[(floor, state("stone", 0))]);
    let hit = DVec3::new(0.5, 1.0, 0.5);
    for id in [99, 100] {
        let damaged = stack(id, 5);
        let v5 = item_block_use(&world, floor, Facing::Up, hit, &placer(0.0), &damaged, &[]);
        assert_eq!(
            placed_at(&v5, floor.up()),
            Some(BlockState::new(BlockId(id as u16), 0)),
            "block {id}"
        );
        // Control: the 1.8.9 model (`item_block_delegate_use`) takes nothing from the damage
        // either; what it places instead is 1.8.9's own state for the block.
        let v47 = |stack: &ItemStack| {
            let result =
                v47::item_block_delegate_use(&world, floor, Facing::Up, 1.0, 0.0, stack, true, &[]);
            placed_at(&result, floor.up())
        };
        // java18 `BlockHugeMushroom.onBlockPlaced` returns the default state, ALL_OUTSIDE (14).
        assert_eq!(
            v47(&damaged),
            Some(BlockState::new(BlockId(id as u16), 14)),
            "control: 1.8.9, block {id}"
        );
        assert_eq!(
            v47(&damaged),
            v47(&stack(id, 0)),
            "control: 1.8.9, block {id}"
        );
    }
}

#[test]
fn a_foal_eats_1_7_10s_amounts() {
    // java17 `EntityHorse.interact`: wheat grows a foal by 60 (java18: 20), bread heals 7.0 and
    // grows it by 180; the classifier decided bread as wheat (java18 does not feed bread).
    let facts = v47::EntityInteractionFacts {
        base: v47::EntityInteractionState {
            child: true,
            ..Default::default()
        },
        rideable_occupancy: v47::RideableOccupancy::Empty,
        horse_tame: Some(false),
        horse_type: Some(0),
        horse_hurt: Some(true),
        ..Default::default()
    };
    let horse = Some(mc_data::EntityType::EntityHorse);
    let wheat = stack(296, 0);
    let control = v47::entity_local_interaction(horse, Some(&wheat), facts).expect("a feed");
    let amounts = |prediction: v47::EntityLocalInteraction| match prediction {
        v47::EntityLocalInteraction::Horse(horse) => (horse.heal, horse.growth),
        other => panic!("not a horse feed: {other:?}"),
    };
    assert_eq!(amounts(control), (2.0, 20), "negative control: 1.8.9");
    assert_eq!(amounts(horse_feed_v5(control, Some(296))), (2.0, 60));
    assert_eq!(amounts(horse_feed_v5(control, Some(297))), (7.0, 180));
    // An adult at full health gets no heal and no growth to replace.
    let adult = v47::EntityInteractionFacts {
        base: v47::EntityInteractionState::default(),
        horse_hurt: Some(false),
        ..facts
    };
    if let Some(prediction) = v47::entity_local_interaction(horse, Some(&wheat), adult) {
        assert_eq!(amounts(horse_feed_v5(prediction, Some(297))), (0.0, 0));
    }
}

#[test]
fn a_top_clicked_ladder_takes_1_7_10s_first_wall() {
    // Walls north (z - 1) and west (x - 1) of the target; the click is on the floor's top.
    // java17 `BlockLadder.onBlockPlaced` tries south, north, east, west: north wins (3).
    // java18 scans north, east, south, west for the support behind: the west wall (east-facing,
    // 5).
    let floor = BlockPos::new(8, 64, 8);
    let target = floor.up();
    let world = world_of(&[
        (floor, state("stone", 0)),
        (target.relative(Facing::North), state("stone", 0)),
        (target.relative(Facing::West), state("stone", 0)),
    ]);
    let ladder = stack(65, 0);
    let hit = DVec3::new(0.5, 1.0, 0.5);
    let v5 = item_block_use(&world, floor, Facing::Up, hit, &placer(0.0), &ladder, &[]);
    assert_eq!(placed_at(&v5, target), Some(state("ladder", 3)), "{v5:?}");
    let v47 = v47::item_block_delegate_use(&world, floor, Facing::Up, 1.0, 0.0, &ladder, true, &[]);
    assert_eq!(
        placed_at(&v47, target),
        Some(state("ladder", 5)),
        "negative control: 1.8.9"
    );
    // A clicked wall that holds the ladder wins in both.
    let wall = target.relative(Facing::West);
    let v5 = item_block_use(&world, wall, Facing::East, hit, &placer(0.0), &ladder, &[]);
    assert_eq!(placed_at(&v5, target), Some(state("ladder", 5)), "{v5:?}");
}

#[test]
fn a_torch_on_a_face_that_cannot_hold_it_stands_in_1_7_10() {
    // The torch goes on the west face of glass (not a normal cube); the stone north of the cell
    // lets it be placed. java17 `BlockTorch.onBlockPlaced` keeps the item's metadata, 0, drawn
    // and traced standing (stored as 5); java18 scans the walls and hangs it on the stone (3).
    let target = BlockPos::new(8, 65, 8);
    let glass = target.relative(Facing::East);
    let world = world_of(&[
        (glass, state("glass", 0)),
        (target.relative(Facing::North), state("stone", 0)),
    ]);
    let torch = stack(50, 0);
    let hit = DVec3::new(0.0, 0.5, 0.5);
    let v5 = item_block_use(&world, glass, Facing::West, hit, &placer(0.0), &torch, &[]);
    assert_eq!(placed_at(&v5, target), Some(state("torch", 5)), "{v5:?}");
    let v47 =
        v47::item_block_delegate_use(&world, glass, Facing::West, 0.5, 0.0, &torch, true, &[]);
    assert_eq!(
        placed_at(&v47, target),
        Some(state("torch", 3)),
        "negative control: 1.8.9"
    );
}

#[test]
fn a_button_set_into_falling_water_is_pressed_in_1_7_10() {
    // java17 `BlockButton.onBlockPlaced` adds the powered bit (8) of the cell it replaces, here
    // falling water (metadata 8); java18 places it unpowered.
    let target = BlockPos::new(8, 65, 8);
    let wall = target.relative(Facing::South);
    let world = world_of(&[(wall, state("stone", 0)), (target, state("water", 8))]);
    let button = stack(77, 0);
    let hit = DVec3::new(0.5, 0.5, 0.0);
    let v5 = item_block_use(&world, wall, Facing::North, hit, &placer(0.0), &button, &[]);
    assert_eq!(
        placed_at(&v5, target),
        Some(state("stone_button", 12)),
        "{v5:?}"
    );
    let v47 =
        v47::item_block_delegate_use(&world, wall, Facing::North, 0.5, 0.0, &button, true, &[]);
    assert_eq!(
        placed_at(&v47, target),
        Some(state("stone_button", 4)),
        "negative control: 1.8.9"
    );
}

#[test]
fn an_anvil_faces_the_1_7_10_way_with_the_same_axis() {
    // java17 `BlockAnvil.onBlockPlacedBy`: yaw 0 (quadrant 0) gives facing 3; java18's
    // `getHorizontalFacing().rotateY()` gives 1. Both are odd: the same box.
    let floor = BlockPos::new(8, 64, 8);
    let target = floor.up();
    let world = world_of(&[(floor, state("stone", 0))]);
    let anvil = stack(145, 1);
    let hit = DVec3::new(0.5, 1.0, 0.5);
    let v5 = item_block_use(&world, floor, Facing::Up, hit, &placer(0.0), &anvil, &[]);
    assert_eq!(
        placed_at(&v5, target),
        Some(state("anvil", 4 | 3)),
        "{v5:?}"
    );
    let v47 = v47::anvil_item_use(&world, floor, Facing::Up, &anvil, true, &[], 0.0);
    assert_eq!(
        placed_at(&v47, target),
        Some(state("anvil", 4 | 1)),
        "negative control: 1.8.9"
    );
}

#[test]
fn a_piston_beside_a_raised_player_faces_up_in_1_7_10() {
    // A player whose feet are 0.25 up (a two-layer snow layer), eye 65.87, places a piston at
    // y 64 beside it. java17 `determineOrientation` judges from `posY + 1.82 - yOffset` =
    // 66.07, more than 2 above 64: up (1). java18 judges from the eye, 1.87 above: horizontal.
    let floor = BlockPos::new(8, 63, 9);
    let target = floor.up();
    let world = world_of(&[(floor, state("stone", 0))]);
    let raised = PlacerV5 {
        yaw: 0.0,
        pos: DVec3::new(8.5, 65.87, 8.5),
        y_offset: 1.62,
    };
    let piston = stack(33, 0);
    let hit = DVec3::new(0.5, 1.0, 0.5);
    let v5 = item_block_use(&world, floor, Facing::Up, hit, &raised, &piston, &[]);
    assert_eq!(placed_at(&v5, target), Some(state("piston", 1)), "{v5:?}");
    let facing = v47::facing_from_entity(target, DVec3::new(8.5, 64.25, 8.5), 65.87, 0.0);
    assert_eq!(facing, Facing::North, "negative control: 1.8.9");
}

#[test]
fn a_double_plants_upper_half_faces_the_player_in_1_7_10() {
    // java17 `BlockDoublePlant.onBlockPlacedBy`: 8 | ((quadrant + 2) % 4); yaw 90 is quadrant 1,
    // so 11. java18 writes the default upper state, 10.
    let ground = BlockPos::new(8, 64, 8);
    let target = ground.up();
    let world = world_of(&[(ground, state("grass", 0))]);
    let sunflower = stack(175, 0);
    let hit = DVec3::new(0.5, 1.0, 0.5);
    let v5 = item_block_use(
        &world,
        ground,
        Facing::Up,
        hit,
        &placer(90.0),
        &sunflower,
        &[],
    );
    assert_eq!(
        placed_at(&v5, target),
        Some(state("double_plant", 0)),
        "{v5:?}"
    );
    assert_eq!(
        placed_at(&v5, target.up()),
        Some(state("double_plant", 11)),
        "{v5:?}"
    );
    let v47 =
        v47::item_block_delegate_use(&world, ground, Facing::Up, 1.0, 90.0, &sunflower, true, &[]);
    assert_eq!(
        placed_at(&v47, target.up()),
        Some(state("double_plant", 10)),
        "negative control: 1.8.9"
    );
}

#[test]
fn a_chest_beside_another_turns_only_across_the_pair_in_1_7_10() {
    let floor = BlockPos::new(8, 64, 8);
    let target = floor.up();
    let north = target.relative(Facing::North);
    let world = world_of(&[
        (floor, state("stone", 0)),
        (north.down(), state("stone", 0)),
        (north, state("chest", 2)),
    ]);
    let chest = stack(54, 0);
    let hit = DVec3::new(0.5, 1.0, 0.5);
    // Facing south along the pair (yaw 180): java17 `BlockChest.onBlockPlacedBy` writes nothing,
    // so the chest keeps the metadata it was set with, 0, stored facing north (2). java18 faces
    // the player (3).
    let v5 = item_block_use(&world, floor, Facing::Up, hit, &placer(180.0), &chest, &[]);
    assert_eq!(placed_at(&v5, target), Some(state("chest", 2)), "{v5:?}");
    assert_eq!(placed_at(&v5, north), None, "the other chest is left alone");
    let v47 =
        v47::item_block_delegate_use(&world, floor, Facing::Up, 1.0, 180.0, &chest, true, &[]);
    assert_eq!(
        placed_at(&v47, target),
        Some(state("chest", 3)),
        "negative control: 1.8.9"
    );
    // Facing across the pair (yaw 90, east-facing 5): both chests turn.
    let v5 = item_block_use(&world, floor, Facing::Up, hit, &placer(90.0), &chest, &[]);
    assert_eq!(placed_at(&v5, target), Some(state("chest", 5)), "{v5:?}");
    assert_eq!(placed_at(&v5, north), Some(state("chest", 5)), "{v5:?}");
}

#[test]
fn a_door_is_predicted_on_an_eight_layer_snow_layer_in_1_7_10() {
    // java17 `ItemDoor.onItemUse` puts the door one cell up and `BlockDoor.canPlaceBlockAt`
    // takes 1.7.10's solid top: eight layers hold it. java18's solid top is seven layers, so
    // its door is refused.
    let ground = BlockPos::new(8, 64, 8);
    let snow = ground.up();
    let world = world_of(&[(ground, state("stone", 0)), (snow, state("snow_layer", 7))]);
    let door = stack(324, 0);
    let v5 = door_item_use(&world, snow, Facing::Up, 0.0, &door);
    assert_eq!(
        placed_at(&v5, snow.up()),
        Some(state("wooden_door", 1)),
        "{v5:?}"
    );
    assert_eq!(
        placed_at(&v5, snow.up().up()),
        Some(state("wooden_door", 8))
    );
    assert_eq!(
        v47::door_item_use(&world, snow, Facing::Up, 0.0, &door, true),
        BlockUseResult::Rejected,
        "negative control: 1.8.9"
    );
}

#[test]
fn a_doors_facing_rounds_its_yaw_in_float() {
    // `floor((yaw + 180.0F) * 4.0F / 360.0F - 0.5D) & 3`: yaw 0 faces 1, 90 faces 2, -90 faces 0.
    let ground = BlockPos::new(8, 64, 8);
    let world = world_of(&[(ground, state("stone", 0))]);
    let door = stack(324, 0);
    for (yaw, facing) in [(0.0, 1), (90.0, 2), (180.0, 3), (-90.0, 0)] {
        let result = door_item_use(&world, ground, Facing::Up, yaw, &door);
        assert_eq!(
            placed_at(&result, ground.up()),
            Some(state("wooden_door", facing)),
            "yaw {yaw}"
        );
    }
}

#[test]
fn the_sixth_bite_eats_the_cake_in_1_7_10() {
    let pos = BlockPos::new(8, 65, 8);
    let mut world = world_of(&[(pos, state("cake", 4))]);
    assert!(eat_cake(&mut world, pos));
    assert_eq!(world.block_at(pos), state("cake", 5));
    assert!(eat_cake(&mut world, pos));
    assert_eq!(
        world.block_at(pos),
        BlockState::AIR,
        "java17: the sixth bite"
    );
    assert!(!eat_cake(&mut world, pos), "no cake left");
    // Negative control: 1.8.9 has a seventh slice.
    let mut world = world_of(&[(pos, state("cake", 5))]);
    assert!(world.consume_cake_slice(pos));
    assert_eq!(world.block_at(pos), state("cake", 6));
}

#[test]
fn an_upper_door_half_toggles_the_block_below_in_1_7_10() {
    // An upper door half (8) on white wool: java17 `BlockDoor.onBlockActivated` toggles the
    // open bit of the wool's metadata (0 -> 4, yellow) and consumes the click; java18 refuses.
    let wool = BlockPos::new(8, 64, 8);
    let upper = wool.up();
    let mut world = world_of(&[(wool, state("wool", 0)), (upper, state("wooden_door", 8))]);
    let mut control = world_of(&[(wool, state("wool", 0)), (upper, state("wooden_door", 8))]);
    let activation = activate_door(&mut world, upper).expect("a door");
    assert!(activation.consumed);
    assert_eq!(activation.effect.map(|effect| effect.id), Some(1003));
    assert_eq!(world.block_at(wool), state("wool", 4));
    let v47 = control.activate_door(upper).expect("a door");
    assert!(!v47.consumed, "negative control: 1.8.9");
    assert_eq!(control.block_at(wool), state("wool", 0));
}

#[test]
fn a_door_closes_with_sound_1003_in_1_7_10() {
    let lower = BlockPos::new(8, 64, 8);
    let blocks = [
        (lower, state("wooden_door", 4 | 1)),
        (lower.up(), state("wooden_door", 8)),
    ];
    let mut world = world_of(&blocks);
    let activation = activate_door(&mut world, lower.up()).expect("a door");
    assert_eq!(world.block_at(lower), state("wooden_door", 1), "closed");
    assert_eq!(activation.effect.map(|effect| effect.id), Some(1003));
    let mut control = world_of(&blocks);
    let v47 = control.activate_door(lower.up()).expect("a door");
    assert_eq!(
        v47.effect.map(|effect| effect.id),
        Some(1006),
        "negative control: 1.8.9"
    );
    assert_eq!(control.block_at(lower), state("wooden_door", 1));
}

#[test]
fn gates_trapdoors_and_comparators_follow_1_7_10() {
    let pos = BlockPos::new(8, 64, 8);
    // A closed gate facing south (0) opened by a player facing north (yaw 180): it turns to 2.
    let mut world = world_of(&[(pos, state("fence_gate", 0))]);
    let gate = activate_fence_gate(&mut world, pos, 180.0).expect("a gate");
    assert_eq!(world.block_at(pos), state("fence_gate", 4 | 2));
    assert_eq!(gate.effect.map(|effect| effect.id), Some(1003));
    let gate = activate_fence_gate(&mut world, pos, 180.0).expect("a gate");
    assert_eq!(world.block_at(pos), state("fence_gate", 2));
    assert_eq!(gate.effect.map(|effect| effect.id), Some(1003), "closing");
    // A trapdoor plays 1003 both ways.
    let mut world = world_of(&[(pos, state("trapdoor", 4))]);
    let trapdoor = activate_trapdoor(&mut world, pos).expect("a trapdoor");
    assert_eq!(world.block_at(pos), state("trapdoor", 0));
    assert_eq!(trapdoor.effect.map(|effect| effect.id), Some(1003));
    // The powered comparator gains its powered bit; java18 keeps the bit as it was.
    let mut world = world_of(&[(pos, state("powered_comparator", 2))]);
    let mut control = world_of(&[(pos, state("powered_comparator", 2))]);
    assert!(
        activate_comparator(&mut world, pos)
            .expect("a comparator")
            .consumed
    );
    assert_eq!(world.block_at(pos), state("powered_comparator", 8 | 4 | 2));
    let _ = v47::activate_comparator(&mut control, pos, true);
    assert_eq!(
        control.block_at(pos),
        state("powered_comparator", 4 | 2),
        "negative control: 1.8.9"
    );
}

#[test]
fn a_hoe_swings_on_podzol_in_1_7_10() {
    // java17 `ItemHoe.onItemUse` takes dirt of any metadata; java18 leaves podzol (2) alone.
    let pos = BlockPos::new(8, 64, 8);
    let world = world_of(&[(pos, state("dirt", 2))]);
    let hoe = stack(292, 0);
    assert!(matches!(
        hoe_item_use(&world, pos, Facing::Up, &hoe),
        HoeUseResult::Consumed { .. }
    ));
    assert_eq!(
        v47::hoe_item_use(&world, pos, Facing::Up, &hoe, true),
        HoeUseResult::Rejected,
        "negative control: 1.8.9"
    );
    // The bottom face and a covered block are refused in both.
    assert_eq!(
        hoe_item_use(&world, pos, Facing::Down, &hoe),
        HoeUseResult::Rejected
    );
}

#[test]
fn a_snow_item_adds_a_layer_from_any_face_in_1_7_10() {
    // A two-layer snow layer (metadata 1) clicked on its north face: java17 `ItemSnow.onItemUse`
    // adds a layer in place; java18 steps to the next cell.
    let ground = BlockPos::new(8, 63, 8);
    let snow = ground.up();
    let world = world_of(&[(ground, state("stone", 0)), (snow, state("snow_layer", 1))]);
    let item = stack(78, 0);
    let v5 = snow_item_use(&world, snow, &item, &[]);
    assert_eq!(placed_at(&v5, snow), Some(state("snow_layer", 2)), "{v5:?}");
    assert_eq!(
        v47::snow_item_use(&world, snow, Facing::North, &item, true, &[]),
        BlockUseResult::Delegate {
            pos: snow.relative(Facing::North)
        },
        "negative control: 1.8.9"
    );
    // A player inside the current (two-layer) box blocks the layer: `ItemBlock`'s rules follow.
    let standing = Aabb::from_bounds(8.2, 64.1, 8.2, 8.8, 65.9, 8.8);
    assert_eq!(
        snow_item_use(&world, snow, &item, &[standing]),
        BlockUseResult::Delegate { pos: snow }
    );
}

#[test]
fn a_slab_compares_the_raw_damage_in_1_7_10() {
    // A stone slab item with damage 8 on a bottom stone slab's top: java17 compares 8 with the
    // slab's `meta & 7`, 0, and does not merge; java18 compares the variant, `8 & 7`, and does.
    let pos = BlockPos::new(8, 64, 8);
    let world = world_of(&[(pos, state("stone_slab", 0))]);
    let item = stack(44, 8);
    assert_eq!(
        slab_item_use(&world, pos, Facing::Up, &item, &[]),
        BlockUseResult::Delegate { pos }
    );
    assert_eq!(
        placed_at(
            &v47::slab_item_use(&world, pos, Facing::Up, &item, true, &[]),
            pos
        ),
        Some(state("double_stone_slab", 0)),
        "negative control: 1.8.9"
    );
    // The matching damage merges in both.
    let item = stack(44, 0);
    assert_eq!(
        placed_at(&slab_item_use(&world, pos, Facing::Up, &item, &[]), pos),
        Some(state("double_stone_slab", 0))
    );
}

#[test]
fn dye_damage_is_compared_exactly_in_1_7_10() {
    // Damage 19 is neither bone meal (15) nor cocoa beans (3) to java17 `ItemDye.onItemUse`
    // (java18's `EnumDyeColor.byDyeDamage` refuses it too: out of range is black).
    let log = BlockPos::new(8, 64, 8);
    let world = world_of(&[(log, state("log", 3))]);
    let odd = stack(351, 19);
    assert_eq!(
        dye_item_use(&world, log, Facing::North, &odd),
        BlockUseResult::Rejected
    );
    let beans = stack(351, 3);
    assert_eq!(
        placed_at(
            &dye_item_use(&world, log, Facing::North, &beans),
            log.relative(Facing::North)
        ),
        Some(state("cocoa", 0))
    );
    // Control: cocoa beans plant the same pod in the 1.8.9 model.
    assert_eq!(
        placed_at(
            &v47::dye_item_use(&world, log, Facing::North, &beans, true),
            log.relative(Facing::North)
        ),
        Some(state("cocoa", 0)),
        "control: 1.8.9"
    );
}

#[test]
fn an_item_frame_hangs_on_the_clicked_block_in_1_7_10() {
    // An item frame on the north face of a repeater: java17 `EntityHanging.onValidSurface` wants
    // the clicked block solid (circuits is not), so nothing is used up; java18 hangs it in front
    // and accepts a diode as its wall.
    let repeater = BlockPos::new(8, 64, 8);
    let world = world_of(&[(repeater, state("unpowered_repeater", 0))]);
    let frame = stack(389, 0);
    let decremented = |result: BlockUseResult| match result {
        BlockUseResult::Consumed {
            placement: None,
            decrement_stack,
        } => decrement_stack,
        other => panic!("not a hanging use: {other:?}"),
    };
    assert!(!decremented(hanging_item_use(
        &world,
        repeater,
        Facing::North,
        &frame,
        &[],
        &[]
    )));
    assert!(
        decremented(v47::hanging_item_use(
            &world,
            repeater,
            Facing::North,
            &frame,
            true,
            &[]
        )),
        "negative control: 1.8.9"
    );
    // On stone it hangs in both; a vertical face is refused.
    let world = world_of(&[(repeater, state("stone", 0))]);
    assert!(decremented(hanging_item_use(
        &world,
        repeater,
        Facing::North,
        &frame,
        &[],
        &[]
    )));
    assert_eq!(
        hanging_item_use(&world, repeater, Facing::Up, &frame, &[], &[]),
        BlockUseResult::Rejected
    );
    // A hanging entity's box with depth in the way refuses it. (An item frame already in the same
    // place does not: both boxes are inverted on the facing axis and `intersectsWith` fails.)
    let pos = crate::sync::entities::tracker_v5::hanging_position_v5(repeater, 2, 9, 9);
    let other = super::super::hanging_bounding_box(pos, 2, 9, 9);
    assert!(!decremented(hanging_item_use(
        &world,
        repeater,
        Facing::North,
        &frame,
        &[],
        &[other.expand(0.1, 0.1, 0.1)]
    )));
}

#[test]
fn the_item_ray_starts_just_below_the_eye() {
    // `posY + 1.62D - (double)1.62F` for a standing player.
    let eye = DVec3::new(0.5, 65.62, 0.5);
    let start = item_ray_start(eye, eye, 1.62);
    assert_eq!(start.x, 0.5);
    assert_eq!(start.y, 65.62 + 1.62 - f64::from(1.62_f32));
    assert!(start.y < eye.y && eye.y - start.y < 1.0e-8, "{start:?}");
}

#[test]
fn buckets_ignore_adventure_rules_in_1_7_10() {
    // A water source two blocks ahead and below. java17 `EntityPlayer.canPlayerEdit` passes for
    // any held stack; the 1.8.9 model asks for `CanPlaceOn` without `allowEdit`.
    let water = BlockPos::new(0, 63, 2);
    let world = world_of(&[(water, state("water", 0))]);
    let eye = DVec3::new(0.5, 65.62, 0.5);
    let (yaw, pitch) = (0.0, 45.0);
    let bucket = stack(325, 0);
    assert_eq!(
        liquid_item_use(&world, eye, yaw, pitch, &bucket, false, 0),
        Some(LiquidUsePrediction::BucketFill {
            source: water,
            filled_item: WATER_BUCKET_ITEM_ID,
            preserve_held: false,
        })
    );
    assert_eq!(
        v47::liquid_item_use(&world, eye, yaw, pitch, &bucket, false, false),
        None,
        "negative control: 1.8.9 in adventure mode"
    );
}

#[test]
fn a_boat_needs_a_clear_box_and_an_eye_outside_every_entity() {
    // Water at y 63 two blocks ahead, hit through its top; the boat's box, shrunk by 0.1, spans
    // x -0.15..1.15, y 64.1..64.5, z 1.85..3.15 and meets nothing.
    let water = BlockPos::new(0, 63, 2);
    let mut world = world_of(&[(water, state("water", 0))]);
    let eye = DVec3::new(0.5, 65.62, 0.5);
    let boat = stack(333, 0);
    assert_eq!(
        boat_item_use(&world, eye, 0.0, 45.0, &boat, &[], &[]),
        Some(water)
    );
    // A stone block off the ray but inside the box refuses it.
    world.set_block(BlockPos::new(1, 64, 3), state("stone", 0));
    assert_eq!(boat_item_use(&world, eye, 0.0, 45.0, &boat, &[], &[]), None);
    world.set_block(BlockPos::new(1, 64, 3), BlockState::AIR);
    // So does an entity box there, or an entity box around the eye.
    let in_the_way = Aabb::from_bounds(0.0, 64.0, 2.0, 1.0, 65.0, 3.0);
    assert_eq!(
        boat_item_use(&world, eye, 0.0, 45.0, &boat, &[], &[in_the_way]),
        None
    );
    let around_the_eye = Aabb::from_bounds(0.0, 65.0, 0.0, 1.0, 66.0, 1.0);
    assert_eq!(
        boat_item_use(&world, eye, 0.0, 45.0, &boat, &[around_the_eye], &[]),
        None
    );
}

#[test]
fn a_cocoa_pod_faces_the_player_in_1_7_10() {
    // Only commands give the item, but java17 registers it as a plain `ItemBlock`:
    // `BlockCocoa.onBlockPlacedBy` turns the pod to the player's quadrant (yaw -90 is 3), and the
    // facing sets the pod's collision and pick box (`setBlockBoundsBasedOnState`).
    let floor = BlockPos::new(8, 64, 8);
    let world = world_of(&[(floor, state("stone", 0))]);
    let hit = DVec3::new(0.5, 1.0, 0.5);
    let pod = item_block_use(
        &world,
        floor,
        Facing::Up,
        hit,
        &placer(-90.0),
        &stack(127, 0),
        &[],
    );
    assert_eq!(
        placed_at(&pod, floor.up()),
        Some(placed_state(BlockId(127), 3)),
        "{pod:?}"
    );
}

#[test]
fn a_lit_furnace_faces_the_player_in_1_7_10() {
    // java17's lit furnace is a `BlockFurnace` like the unlit one, so `onBlockPlacedBy` turns
    // both to face the player (yaw 90 is quadrant 1: metadata 5).
    let floor = BlockPos::new(8, 64, 8);
    let world = world_of(&[(floor, state("stone", 0))]);
    let hit = DVec3::new(0.5, 1.0, 0.5);
    for id in [61, 62] {
        let furnace = item_block_use(
            &world,
            floor,
            Facing::Up,
            hit,
            &placer(90.0),
            &stack(id, 0),
            &[],
        );
        assert_eq!(
            placed_at(&furnace, floor.up()),
            Some(placed_state(BlockId(id as u16), 5)),
            "block {id}"
        );
    }
}
