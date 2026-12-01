//! The 1.7.10 middle-click pick: the item, damage value and subtype flag vanilla 1.7.10's
//! `Minecraft.middleClickMouse` takes from the block under the crosshair.
//!
//! A child of `interact::v5` (`interact_rules_v5.rs`), re-exported there; a 1.8.9 session never
//! calls it. Both versions ask a block the same three questions (java17
//! `client/Minecraft.java:2281-2290`, java18 `:2519-2533`), but 1.7.10's blocks answer some of
//! them differently: lapis ore picks with damage 4, dirt reads the raw metadata of whatever cell
//! was picked through the dirt item (farmland's moisture), the upper half of a double plant reads
//! the metadata of any block below it, and every item comes from 1.7.10's registry. The
//! inventory side (`InventoryPlayer.setCurrentItem`, the creative C10) is the same in both and
//! stays in the driver.
//!
//! `java17:` cites vanilla 1.7.10, `java18:` vanilla 1.8.9.

use mc_data::v5::{is_item_registered_v5, try_item_props_v5};
use mc_data::ItemId;
use mc_math::BlockPos;
use mc_world::{FlowerPotState, World};

use super::super::PickedItem;

/// The flower pot block, the one block whose own `getDamageValue` answers for any item it holds
/// (java17 `Block.isFlowerPot`, `block/BlockFlowerPot.java:116-119`).
const FLOWER_POT: u16 = 140;

/// The flower pot item, which an empty pot picks.
const FLOWER_POT_ITEM: u16 = 390;

/// java17: the block branch of `Minecraft.middleClickMouse` (`client/Minecraft.java:2269-2291`):
/// nothing for air; `Block.getItem(world, x, y, z)`, nothing when that is null; the item's
/// `getHasSubtypes()`; and `getDamageValue(world, x, y, z)` asked of the item's own block when the
/// item is an `ItemBlock` and the picked block is not a flower pot, else of the picked block.
/// Either way the damage value reads the picked cell, so a block picked through another block's
/// item gets that block's rule applied to its own metadata.
///
/// The metadata read is the stored state's, the decoded 1.7.10 cell
/// ([`mc_data::v5::state_from_v5`]). Where the decode changed the raw value, both pick alike (dirt
/// 1 and 0, the clamped sapling types) or only a command writes the raw one (dirt 3 and up,
/// farmland 8 and up, a variant number 1.7.10 has no block for).
#[must_use]
pub fn pick_block_item(world: &World, pos: BlockPos) -> Option<PickedItem> {
    let state = world.block_at(pos);
    if state.props().is_air() {
        return None;
    }
    let block = state.block().0;
    let item = block_item(world, pos, block, state.meta())?;
    // java17: `Item.getItemById` is null for an id 1.7.10 registers no item for: lit redstone ore
    // is the one block whose `getItem` is the default and whose id has no item
    // (`Item.registerItems`, `item/Item.java:251`).
    let props = try_item_props_v5(ItemId(item))?;
    // java17: `Item.registerItems` makes every block item an `ItemBlock` (or a subclass) under the
    // block's own id (`item/Item.java:252-399`), and no item from 256 up is one, so
    // `Block.getBlockFromItem` is the block with the item's id.
    let damage_block = if item < 256 && block != FLOWER_POT {
        item
    } else {
        block
    };
    Some(PickedItem {
        item_id: i16::try_from(item).ok()?,
        metadata: damage_value(world, pos, damage_block, state.meta()),
        meta_specific: props.has_subtypes,
    })
}

/// java17: `Block.getItem(World, int, int, int)`, by default `Item.getItemFromBlock(this)`
/// (`block/Block.java:998-1001`), the item with the block's id (`item/Item.java:72-75`), and its
/// overrides. `None` is the overrides' `Item.getItemById(0)`, which is null.
fn block_item(world: &World, pos: BlockPos, block: u16, meta: u8) -> Option<u16> {
    Some(match block {
        26 => 355,        // BlockBed: the bed
        59 => 295,        // BlockCrops.getSeed: wheat seeds
        141 => 391,       // BlockCarrot.getSeed: the carrot
        142 => 392,       // BlockPotato.getSeed: the potato
        60 => 3,          // BlockFarmland: the dirt item
        62 => 61,         // BlockFurnace: the unlit furnace
        63 | 68 => 323,   // BlockSign
        64 => 324,        // BlockDoor, not iron: the wooden door
        71 => 330,        // BlockDoor, iron: the iron door
        75 => 76,         // BlockRedstoneTorch: the lit torch
        83 => 338,        // BlockReed
        92 => 354,        // BlockCake
        93 | 94 => 356,   // BlockRedstoneRepeater
        55 => 331,        // BlockRedstoneWire: redstone
        99 => 39,         // BlockHugeMushroom: `getItemById(brown_mushroom + type)`
        100 => 40,        // BlockHugeMushroom: the red mushroom the same way
        104 => 361,       // BlockStem: pumpkin seeds
        105 => 362,       // BlockStem: melon seeds
        115 => 372,       // BlockNetherWart
        117 => 379,       // BlockBrewingStand
        118 => 380,       // BlockCauldron
        124 => 123,       // BlockRedstoneLight: the unlit lamp
        127 => 351,       // BlockCocoa: dye
        132 => 287,       // BlockTripWire: string
        144 => 397,       // BlockSkull
        149 | 150 => 404, // BlockRedstoneComparator
        // BlockSlab: a double slab picks its single slab.
        43 => 44,
        125 => 126,
        // BlockPistonExtension: the sticky piston for the sticky bit, else the piston.
        34 if meta & 8 != 0 => 29,
        34 => 33,
        // BlockFlowerPot: the planted item, else the flower pot.
        FLOWER_POT => world
            .tile_entity(pos)
            .and_then(|tile| tile.flower_pot())
            .and_then(potted_item)
            .unwrap_or(FLOWER_POT_ITEM),
        // BlockMobSpawner, BlockPistonMoving, BlockPortal, BlockEndPortal, BlockDragonEgg.
        52 | 36 | 90 | 119 | 122 => return None,
        _ => block,
    })
}

/// java17: `TileEntityFlowerPot.getFlowerPotItem()`, the `Item` id of the pot's NBT through
/// `Item.getItemById` (`tileentity/TileEntityFlowerPot.java:29-34`), null for an id 1.7.10 has no
/// item for.
fn potted_item(pot: &FlowerPotState) -> Option<u16> {
    u16::try_from(pot.item_id)
        .ok()
        .filter(|&id| is_item_registered_v5(ItemId(id)))
}

/// java17: `Block.getDamageValue(world, x, y, z)` of `block` asked about the picked cell, whose
/// metadata is `meta`: by default `damageDropped(meta)` (`block/Block.java:1003-1006`), which is
/// 0 (`:656-659`), and the overrides of either method listed here.
fn damage_value(world: &World, pos: BlockPos, block: u16, meta: u8) -> i16 {
    match block {
        // BlockDirt.getDamageValue (`block/BlockDirt.java:105-115`): the raw metadata, 1 as 0.
        // java18 returns the variant, and 0 for a cell that is not dirt.
        3 if meta == 1 => 0,
        3 => i16::from(meta),
        // `damageDropped` returns the metadata: BlockWood (5), BlockSand (12), BlockSandStone
        // (24), BlockColored (35, 159), BlockFlower (37, 38), BlockStainedGlass (95),
        // BlockStoneBrick (98), BlockWall (139), BlockStainedGlassPane (160), BlockCarpet (171);
        // `getDamageValue` does: BlockTallGrass (31), BlockSilverfish (97).
        5 | 12 | 24 | 31 | 35 | 37 | 38 | 95 | 97 | 98 | 139 | 159 | 160 | 171 => i16::from(meta),
        // BlockSapling.damageDropped (`block/BlockSapling.java:195-198`): clamp(meta & 7, 0, 5).
        6 => i16::from((meta & 7).min(5)),
        // BlockRotatedPillar.damageDropped (`block/BlockRotatedPillar.java:63-66`: both logs and
        // the hay bale), BlockLeaves.damageDropped (`block/BlockLeaves.java:288-291`) and
        // BlockNewLeaf.getDamageValue (`block/BlockNewLeaf.java:31-34`): meta & 3.
        17 | 18 | 161 | 162 | 170 => i16::from(meta & 3),
        // BlockOre.damageDropped (`block/BlockOre.java:84-87`): 4 for lapis ore. Only java18
        // overrides `getDamageValue` to return 0.
        21 => 4,
        // BlockSlab.getDamageValue (`block/BlockSlab.java:127-130`): damageDropped(meta) & 7.
        44 | 126 => i16::from(meta & 7),
        // BlockCocoa.getDamageValue (`block/BlockCocoa.java:179-182`): brown dye.
        127 => 3,
        // BlockFlowerPot.getDamageValue (`block/BlockFlowerPot.java:110-114`): the pot's data
        // when it holds an item, else 0.
        FLOWER_POT => world
            .tile_entity(pos)
            .and_then(|tile| tile.flower_pot())
            .filter(|pot| potted_item(pot).is_some())
            .map_or(0, |pot| pot.data as i16),
        // BlockSkull.getDamageValue (`block/BlockSkull.java:102-106`): the tile's skull type. The
        // client's world reads a skull without a received tile as type 0, the type of the tile
        // `World.getTileEntity` creates for it.
        144 => world
            .tile_entity(pos)
            .and_then(|tile| tile.skull())
            .map_or(0, |skull| i16::from(skull.skull_type)),
        // BlockAnvil.damageDropped (`block/BlockAnvil.java:112-115`): meta >> 2.
        145 => i16::from(meta >> 2),
        // BlockQuartz.damageDropped (`block/BlockQuartz.java:86-89`): the lying pillars as the
        // standing one.
        155 if meta == 3 || meta == 4 => 2,
        155 => i16::from(meta),
        // BlockDoublePlant.getDamageValue (`block/BlockDoublePlant.java:233-237`): the upper half
        // reads the metadata of the block below it, whatever block that is (java18 reads it only
        // from a double plant).
        175 if meta & 8 != 0 => i16::from(world.block_at(pos.down()).meta() & 7),
        175 => i16::from(meta & 7),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use mc_data::v5::state_from_v5;
    use mc_world::{SkullState, TileData, TileEntity, TileKind};

    use super::*;

    const POS: BlockPos = BlockPos::new(2, 64, 2);

    /// A loaded, all-air column holding the 1.7.10 cells `cells` (`(pos, id, meta)`), each stored
    /// as a 1.7.10 chunk stores it.
    fn world_of(cells: &[(BlockPos, u16, u8)]) -> World {
        let mut world = World::new();
        let bitmask = 0xFFFFu16;
        let data = vec![0u8; mc_world::expected_chunk_data_len(bitmask, true, true)];
        world
            .apply_chunk_data(POS.chunk_pos(), true, bitmask, &data)
            .expect("an empty column decodes");
        for &(pos, id, meta) in cells {
            world.set_block(pos, state_from_v5((id << 4) | u16::from(meta)));
        }
        world
    }

    fn pick(id: u16, meta: u8) -> Option<PickedItem> {
        pick_block_item(&world_of(&[(POS, id, meta)]), POS)
    }

    fn item(item_id: i16, metadata: i16, meta_specific: bool) -> Option<PickedItem> {
        Some(PickedItem {
            item_id,
            metadata,
            meta_specific,
        })
    }

    /// The cells whose pick 1.7.10's blocks answer differently from 1.8.9's (`java18`
    /// `BlockOre.getDamageValue` returns 0; `BlockDirt.getDamageValue` returns the variant, and 0
    /// for a cell that is not dirt).
    #[test]
    fn lapis_ore_dirt_and_farmland_pick_by_1_7_10_rules() {
        // BlockOre.damageDropped: lapis ore picks with damage 4; the item has no subtypes.
        assert_eq!(pick(21, 0), item(21, 4, false));
        // BlockDirt.getDamageValue: dirt 1 (written by 1.7.10's mega taiga, savanna M and mesa
        // terrain) picks plain dirt; podzol keeps its 2.
        assert_eq!(pick(3, 0), item(3, 0, true));
        assert_eq!(pick(3, 1), item(3, 0, true));
        assert_eq!(pick(3, 2), item(3, 2, true));
        // BlockFarmland picks the dirt item, whose block reads the farmland's moisture.
        assert_eq!(pick(60, 7), item(3, 7, true));
        assert_eq!(pick(60, 3), item(3, 3, true));
        assert_eq!(pick(60, 1), item(3, 0, true));
        assert_eq!(pick(60, 0), item(3, 0, true));
    }

    /// BlockSapling.damageDropped (`clamp(meta & 7, 0, 5)`) leaves the growth stage out, and
    /// lit redstone ore has no item (`Item.registerItems` excludes it; `BlockRedstoneOre` keeps
    /// the default `getItem`), so it picks nothing while the unlit ore picks itself.
    #[test]
    fn a_staged_sapling_picks_its_type_and_lit_redstone_ore_picks_nothing() {
        assert_eq!(pick(6, 1), item(6, 1, true));
        assert_eq!(pick(6, 9), item(6, 1, true));
        assert_eq!(pick(6, 13), item(6, 5, true));
        // 6/7 and 14/15 are stored as type 5 and draw as it; the pick clamps them to 5 too.
        assert_eq!(pick(6, 7), item(6, 5, true));
        assert_eq!(pick(6, 15), item(6, 5, true));
        assert_eq!(pick(74, 0), None);
        assert_eq!(pick(73, 0), item(73, 0, false));
    }

    /// Blocks picked through another block's item, which then answers with its own rule: the
    /// double slabs, the lit furnace, lamp and torch, the huge mushrooms, the piston head.
    #[test]
    fn a_block_picked_through_another_blocks_item_takes_that_blocks_damage_rule() {
        assert_eq!(pick(43, 5), item(44, 5, true));
        assert_eq!(pick(43, 8), item(44, 0, true));
        assert_eq!(pick(125, 9), item(126, 1, true));
        assert_eq!(pick(62, 3), item(61, 0, false));
        assert_eq!(pick(124, 0), item(123, 0, false));
        assert_eq!(pick(75, 3), item(76, 0, false));
        assert_eq!(pick(99, 14), item(39, 0, false));
        assert_eq!(pick(100, 5), item(40, 0, false));
        assert_eq!(pick(34, 9), item(29, 0, false));
        assert_eq!(pick(34, 1), item(33, 0, false));
        // Items from 256 up are not `ItemBlock`s: the picked block answers.
        assert_eq!(pick(127, 9), item(351, 3, true));
        assert_eq!(pick(59, 7), item(295, 0, false));
        assert_eq!(pick(93, 5), item(356, 0, false));
    }

    /// 1.7.10's stone and sponge items have no subtypes (`Item.registerItems` gives them a plain
    /// `ItemBlock`), and the blocks with a null `getItem` pick nothing.
    #[test]
    fn plain_items_and_blocks_without_an_item() {
        assert_eq!(pick(1, 0), item(1, 0, false));
        assert_eq!(pick(19, 0), item(19, 0, false));
        assert_eq!(pick(35, 14), item(35, 14, true));
        assert_eq!(pick(17, 13), item(17, 1, true));
        assert_eq!(pick(161, 5), item(161, 1, true));
        assert_eq!(pick(145, 9), item(145, 2, true));
        assert_eq!(pick(155, 4), item(155, 2, true));
        for id in [52, 36, 90, 119, 122] {
            assert_eq!(pick(id, 0), None, "block {id}");
        }
        assert_eq!(pick(0, 0), None);
    }

    /// BlockDoublePlant.getDamageValue: the upper half reads the metadata of whatever is below.
    #[test]
    fn the_upper_half_of_a_double_plant_reads_the_metadata_below_it() {
        let above = POS.up();
        let pick_upper = |below: (u16, u8)| {
            let world = world_of(&[(POS, below.0, below.1), (above, 175, 8)]);
            pick_block_item(&world, above)
        };
        assert_eq!(pick_upper((175, 4)), item(175, 4, true));
        assert_eq!(pick_upper((175, 0)), item(175, 0, true));
        // Not a double plant below: still its metadata, podzol's 2.
        assert_eq!(pick_upper((3, 2)), item(175, 2, true));
        assert_eq!(pick_upper((0, 0)), item(175, 0, true));
        assert_eq!(pick(175, 5), item(175, 5, true));
    }

    /// BlockFlowerPot and BlockSkull read their tile entities.
    #[test]
    fn flower_pots_and_skulls_read_their_tiles() {
        let mut world = world_of(&[(POS, FLOWER_POT, 0)]);
        assert_eq!(pick_block_item(&world, POS), item(390, 0, false));
        let mut pot = |item_id, data| {
            world.set_tile_entity(
                POS,
                TileEntity {
                    kind: TileKind::FlowerPot,
                    data: TileData::FlowerPot(FlowerPotState { item_id, data }),
                },
            );
            pick_block_item(&world, POS)
        };
        // A red tulip (red flower 4) picks itself with its data.
        assert_eq!(pot(38, 4), item(38, 4, true));
        // Prismarine shards are not a 1.7.10 item: an empty pot, and its data is not read.
        assert_eq!(pot(409, 4), item(390, 0, false));
        assert_eq!(pot(0, 0), item(390, 0, false));

        let mut world = world_of(&[(POS, 144, 1)]);
        assert_eq!(pick_block_item(&world, POS), item(397, 0, true));
        world.set_tile_entity(
            POS,
            TileEntity {
                kind: TileKind::Skull,
                data: TileData::Skull(SkullState {
                    skull_type: 4,
                    ..SkullState::default()
                }),
            },
        );
        assert_eq!(pick_block_item(&world, POS), item(397, 4, true));
    }
}
