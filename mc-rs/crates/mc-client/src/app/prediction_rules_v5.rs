//! The client-side bodies of vanilla 1.7.10's block and item callbacks that predict what a right
//! click does before the server answers: the blocks `ItemBlock`, `ItemReed`, `ItemDoor`,
//! `ItemSlab`, `ItemSnow`, `ItemDye`, the bucket family and the block activations write into the
//! client's world, and what `ItemHoe` and `ItemBoat` decide, where 1.7.10 differs from 1.8.9.
//!
//! A child of `interact::v5` (`interact_rules_v5.rs`), re-exported there; a 1.8.9 session never
//! calls anything here. The callers are the 1.7.10 clicks in `app/interact_v5.rs` and
//! `app/prediction_v5.rs`.
//!
//! The server corrects each prediction, but until its block change arrives the predicted block is
//! what the client collides with, picks and clicks next, and the predicted stack is what the next
//! C08 carries: a wrong prediction changes outbound packets, not only the picture.
//!
//! Every callback computes vanilla 1.7.10's raw metadata and stores it the way a 1.7.10 server's
//! block change for the same block and metadata is stored ([`placed_state`]), so the prediction
//! and the server's correction land on the same state.
//!
//! `java17:` cites vanilla 1.7.10, `java18:` vanilla 1.8.9.

use mc_data::{BlockId, BlockState, Material};
use mc_math::{Aabb, BlockPos, DVec3, Facing};
use mc_protocol::ItemStack;
use mc_world::world::{LocalBlockActivation, LocalBlockEffect};
use mc_world::World;

use super::super::{
    bonemeal_can_grow, look_vector, BlockUsePlacement, BlockUseResult, HoeUseResult,
    LiquidUsePrediction, BUCKET_ITEM_ID, FARMLAND_BLOCK_ID, GLASS_BOTTLE_ITEM, HOE_ITEM_IDS,
    LAVA_BUCKET_ITEM_ID, WATERLILY_BLOCK, WATERLILY_ITEM, WATER_BUCKET_ITEM_ID,
};
use super::{
    can_place_block_on_side_v5, can_place_entity_on_side, item_block_target, placed_block,
    raytrace_blocks_with_options,
};

/// The door, fence gate and trapdoor sound: java17 `RenderGlobal.playAuxSFX` case 1003
/// (`client/renderer/RenderGlobal.java:2158-2168`) plays `random.door_open` or
/// `random.door_close` at random. 1.7.10 has no 1006 and sends 1003 for opening and closing.
const DOOR_SOUND: i32 = 1003;

/// The state a 1.7.10 `World.setBlock(x, y, z, block, meta)` or `setBlockMetadataWithNotify`
/// leaves in the client's store: the metadata nibble (java17 `Chunk.setBlockIDWithMetadata`
/// keeps `meta & 15`, `world/chunk/Chunk.java:543-667`) through the remap a 1.7.10 block change
/// for the same block and metadata takes ([`mc_data::v5::state_from_v5_id_meta`]).
#[must_use]
pub fn placed_state(block: BlockId, meta: i32) -> BlockState {
    mc_data::v5::state_from_v5_id_meta(i32::from(block.0), meta)
}

/// `MathHelper.floor_double((double)(rotationYaw * 4.0F / 360.0F) + offset) & 3`: the quadrant
/// 1.7.10's placement callbacks read the player's yaw through, the product and quotient in
/// `float` and the sum in `double` (java18 rounds `yaw / 90.0D` in `double` where it uses
/// `EnumFacing.fromAngle`, which differs from this at the quadrant boundaries).
fn yaw_quadrant(yaw: f32, offset: f64) -> i32 {
    mc_math::floor_f64(f64::from(yaw * 4.0 / 360.0) + offset) & 3
}

/// What 1.7.10's placement callbacks read from the placing player.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacerV5 {
    /// java17: `rotationYaw`.
    pub yaw: f32,
    /// java17: `posX`, `posY` and `posZ`; the local player's `posY` is its eye
    /// (`minY + yOffset - yOffset2`).
    pub pos: DVec3,
    /// java17: `Entity.yOffset`, 1.62 for a living player.
    pub y_offset: f32,
}

/// java17: `Item.getMetadata(damage)` of the `ItemBlock` that places `placing`, the metadata
/// `ItemBlock.onItemUse` hands to `onBlockPlaced` (`item/ItemBlock.java:95`).
///
/// A plain `ItemBlock` returns 0 whatever the stack's damage (`item/Item.java:448-451`). The
/// subclasses `Item.registerItems` gives the other blocks (`item/Item.java:261-398`) pass the
/// damage on (`ItemCloth`, `ItemMultiTexture` and `ItemDoublePlant`, `ItemSlab`, `ItemColored`
/// and `ItemLilyPad`, `ItemSnow`), set the leaves' no-decay bit (`ItemLeaves`: `damage | 4`),
/// move it into the anvil's damage bits (`ItemAnvilBlock`: `damage << 2`) or replace it
/// (`ItemPiston`: 7). 1.8.9 also passes stone's and sponge's damage on, which 1.7.10 does not.
#[must_use]
pub fn item_metadata(stack: &ItemStack, placing: BlockId) -> i32 {
    let damage = i32::from(stack.damage);
    match placing.0 {
        // ItemCloth: wool, stained glass, stained clay, stained glass pane, carpet.
        35 | 95 | 159 | 160 | 171
        // ItemMultiTexture: dirt, planks, sapling, sand, log, sandstone, flowers, monster egg,
        // stone brick, cobblestone wall, quartz block, log2; ItemDoublePlant.
        | 3 | 5 | 6 | 12 | 17 | 24 | 37 | 38 | 97 | 98 | 139 | 155 | 162 | 175
        // ItemSlab, single and double.
        | 43 | 44 | 125 | 126
        // ItemColored (tall grass, vine), ItemLilyPad, ItemSnow.
        | 31 | 106 | 111 | 78 => damage,
        18 | 161 => damage | 4,
        145 => damage << 2,
        29 | 33 => 7,
        _ => 0,
    }
}

/// java17: `World.isBlockNormalCubeDefault(x, y, z, true)` (`world/World.java:2445-2465`) for a
/// horizontal neighbour of a placement: `getMaterial().isOpaque() && renderAsNormalBlock()`, true
/// for a column the client does not hold. It is 1.8.9's `World.isBlockNormalCube`
/// (`isOpaque() && isFullCube()`): `renderAsNormalBlock` and `isFullCube` agree for every block.
fn normal_cube_or_unloaded(world: &World, pos: BlockPos) -> bool {
    world.is_block_normal_cube(pos, true)
}

/// java17: `BlockTorch.canPlaceTorchOn` (`block/BlockTorch.java:43-54`): a solid top (1.7.10's
/// rule), a fence, a nether brick fence, glass or a cobblestone wall.
fn can_place_torch_on(world: &World, pos: BlockPos) -> bool {
    let state = world.block_at(pos);
    mc_data::v5::has_solid_top_surface_v5(state) || matches!(state.block().0, 85 | 113 | 20 | 139)
}

/// java17: `Block.onBlockPlaced(world, x, y, z, side, hitX, hitY, hitZ, meta)` (`return meta`)
/// and its 1.7.10 overrides, for `placing` set into `pos` from a click on `side` with the hit
/// offsets `hit` and the item metadata `meta`.
fn on_block_placed(
    world: &World,
    pos: BlockPos,
    side: Facing,
    hit: DVec3,
    meta: i32,
    placing: BlockId,
) -> i32 {
    let normal = |at: BlockPos| world.is_normal_cube_at(at);
    // The block the click was on, beside a placement on a horizontal face.
    let behind = pos.relative(side.opposite());
    // `side != 0 && (side == 1 || (double)hitY <= 0.5D)`: the lower half of a slab or stairs.
    let lower_half = side != Facing::Down && (side == Facing::Up || hit.y <= 0.5);
    match placing.0 {
        // `BlockButton.onBlockPlaced` (`block/BlockButton.java:58-81`): the clicked wall if it is
        // a normal cube, else the first of west, east, north, south (`findSolidSide`, `:88-91`),
        // plus the powered bit of whatever the cell held before.
        77 | 143 => {
            let replaced = i32::from(world.block_at(pos).meta());
            let on_clicked_wall = match side {
                Facing::North => 4,
                Facing::South => 3,
                Facing::West => 2,
                Facing::East => 1,
                Facing::Up | Facing::Down => 0,
            };
            let attached = if on_clicked_wall != 0 && normal(behind) {
                on_clicked_wall
            } else if normal(pos.relative(Facing::West)) {
                1
            } else if normal(pos.relative(Facing::East)) {
                2
            } else if normal(pos.relative(Facing::North)) {
                3
            } else if normal(pos.relative(Facing::South)) {
                4
            } else {
                1
            };
            attached + (replaced & 8)
        }
        // `BlockHopper.onBlockPlaced` (`block/BlockHopper.java:60-70`): the clicked face's
        // opposite, down for a top click.
        154 => match side.opposite() {
            Facing::Up => 0,
            facing => i32::from(facing.index()),
        },
        // `BlockLadder.onBlockPlaced` (`block/BlockLadder.java:82-107`), as written: each later
        // test runs only for the clicked side or while nothing matched yet, so the clicked wall
        // wins when it holds the ladder, else the first of south, north, east, west (1.8.9 scans
        // north, east, south, west, `BlockLadder.onBlockPlaced`).
        65 => {
            let mut placed = meta;
            if (meta == 0 || side == Facing::North) && normal(pos.relative(Facing::South)) {
                placed = 2;
            }
            if (placed == 0 || side == Facing::South) && normal(pos.relative(Facing::North)) {
                placed = 3;
            }
            if (placed == 0 || side == Facing::West) && normal(pos.relative(Facing::East)) {
                placed = 4;
            }
            if (placed == 0 || side == Facing::East) && normal(pos.relative(Facing::West)) {
                placed = 5;
            }
            placed
        }
        // `BlockLever.onBlockPlaced` (`block/BlockLever.java:53-90`): -1 when the clicked face
        // cannot hold it, which `setBlock` stores as 15.
        69 => {
            let mut attached = -1;
            if side == Facing::Down && normal(pos.up()) {
                attached = 0;
            }
            if side == Facing::Up
                && mc_data::v5::has_solid_top_surface_v5(world.block_at(pos.down()))
            {
                attached = 5;
            }
            if side.axis().is_horizontal() && normal(behind) {
                attached = match side {
                    Facing::North => 4,
                    Facing::South => 3,
                    Facing::West => 2,
                    _ => 1,
                };
            }
            attached + (meta & 8)
        }
        // `BlockQuartz.onBlockPlaced` (`block/BlockQuartz.java:61-83`): the pillar (2) takes the
        // clicked axis; every other metadata is kept as it is.
        155 if meta == 2 => match side.axis() {
            mc_math::Axis::Y => 2,
            mc_math::Axis::Z => 4,
            mc_math::Axis::X => 3,
        },
        // `BlockRotatedPillar.onBlockPlaced` (`block/BlockRotatedPillar.java:24-47`): logs and
        // hay bales.
        17 | 162 | 170 => {
            let axis = match side.axis() {
                mc_math::Axis::Y => 0,
                mc_math::Axis::Z => 8,
                mc_math::Axis::X => 4,
            };
            (meta & 3) | axis
        }
        // `BlockSlab.onBlockPlaced` (`block/BlockSlab.java:80-83`); a double slab keeps `meta`.
        44 | 126 if !lower_half => meta | 8,
        // `BlockStairs.onBlockPlaced` (`block/BlockStairs.java:477-480`).
        53 | 67 | 108 | 109 | 114 | 128 | 134 | 135 | 136 | 156 | 163 | 164 if !lower_half => {
            meta | 4
        }
        // `BlockTorch.onBlockPlaced` (`block/BlockTorch.java:61-89`), also the redstone torch:
        // the clicked face if it holds the torch, else the item's metadata, 0, which a 1.7.10
        // torch draws and traces standing (1.8.9 scans the walls instead).
        50 | 75 | 76 => {
            let mut placed = meta;
            if side == Facing::Up && can_place_torch_on(world, pos.down()) {
                placed = 5;
            }
            if side.axis().is_horizontal() && normal_cube_or_unloaded(world, behind) {
                placed = match side {
                    Facing::North => 4,
                    Facing::South => 3,
                    Facing::West => 2,
                    _ => 1,
                };
            }
            placed
        }
        // `BlockTrapDoor.onBlockPlaced` (`block/BlockTrapDoor.java:184-214`).
        96 => {
            let facing = match side {
                Facing::South => 1,
                Facing::West => 2,
                Facing::East => 3,
                _ => 0,
            };
            // `side != 1 && side != 0 && hitY > 0.5F`.
            if side.axis().is_horizontal() && hit.y as f32 > 0.5 {
                facing | 8
            } else {
                facing
            }
        }
        // `BlockTripWireHook.onBlockPlaced` (`block/BlockTripWireHook.java:58-83`).
        131 if side.axis().is_horizontal() && normal_cube_or_unloaded(world, behind) => {
            match side {
                Facing::North => 2,
                Facing::South => 0,
                Facing::West => 1,
                _ => 3,
            }
        }
        131 => 0,
        // `BlockVine.onBlockPlaced` (`block/BlockVine.java:344-367`).
        106 => match side {
            Facing::North => 1,
            Facing::South => 4,
            Facing::West => 8,
            Facing::East => 2,
            Facing::Up | Facing::Down => meta,
        },
        // `BlockCocoa.onBlockPlaced` (`block/BlockCocoa.java:134-142`): toward the clicked block,
        // a top or bottom click counting as the north face (`onBlockPlacedBy` overwrites it).
        127 => {
            let side = if side.axis().is_horizontal() {
                side
            } else {
                Facing::North
            };
            side.opposite().horizontal_index().map_or(0, i32::from)
        }
        _ => meta,
    }
}

/// java17: `BlockPistonBase.determineOrientation` (`block/BlockPistonBase.java:302-321`), shared
/// by `BlockDispenser.onBlockPlacedBy` (`block/BlockDispenser.java:182-191`): up or down from a
/// player standing within two blocks horizontally, judged from `posY + 1.82D - yOffset` (the
/// eye 0.2 higher; 1.8.9 judges from the eye itself, `BlockPistonBase.getFacingFromEntity`),
/// else the face toward the player.
fn determine_orientation(pos: BlockPos, placer: &PlacerV5) -> i32 {
    let near = |player: f64, block: i32| (player as f32 - block as f32).abs() < 2.0;
    if near(placer.pos.x, pos.x) && near(placer.pos.z, pos.z) {
        let eye = placer.pos.y + 1.82 - f64::from(placer.y_offset);
        if eye - f64::from(pos.y) > 2.0 {
            return 1;
        }
        if f64::from(pos.y) - eye > 0.0 {
            return 0;
        }
    }
    FACING_THE_PLAYER[yaw_quadrant(placer.yaw, 0.5) as usize]
}

/// The metadata 1.7.10's chests, furnaces, ender chests and pistons store to face a player whose
/// yaw quadrant is the index: north, east, south, west.
const FACING_THE_PLAYER: [i32; 4] = [2, 5, 3, 4];

/// What 1.7.10's `Block.onBlockPlacedBy` overrides write once the block is set: the block's own
/// metadata (`meta` is what `setBlock` stored) and, for a chest beside another chest or a double
/// plant, one more cell.
fn on_block_placed_by(
    world: &World,
    pos: BlockPos,
    meta: i32,
    placer: &PlacerV5,
    placing: BlockId,
) -> (i32, Option<BlockUsePlacement>) {
    let quadrant = yaw_quadrant(placer.yaw, 0.5);
    let facing_the_player = FACING_THE_PLAYER[quadrant as usize];
    let placed = match placing.0 {
        // `BlockAnvil.onBlockPlacedBy` (`block/BlockAnvil.java:66-91`): the damage bits kept,
        // the facing from `(quadrant + 1) % 4`, 180 degrees from 1.8.9's (`BlockAnvil.
        // onBlockPlaced`); the box is the same either way.
        145 => [2, 3, 0, 1][((quadrant + 1) % 4) as usize] | ((meta >> 2) << 2),
        54 | 146 => return chest_placed_by(world, pos, meta, facing_the_player, placing),
        // `BlockDispenser.onBlockPlacedBy` and `BlockPistonBase.onBlockPlacedBy`
        // (`block/BlockPistonBase.java:82-91`): dispenser, dropper, piston, sticky piston.
        23 | 158 | 29 | 33 => determine_orientation(pos, placer),
        // `BlockDoublePlant.onBlockPlacedBy` (`block/BlockDoublePlant.java:133-137`): the upper
        // half, its low bits the player's facing (1.8.9: always north, 2).
        175 => {
            let upper = pos.up();
            let extra = (upper.y < 256).then(|| BlockUsePlacement {
                pos: upper,
                state: placed_state(placing, 8 | ((quadrant + 2) % 4)),
            });
            return (meta, extra);
        }
        // `BlockEndPortalFrame.onBlockPlacedBy` (`block/BlockEndPortalFrame.java:85-89`).
        120 => (quadrant + 2) % 4,
        // `BlockEnderChest.onBlockPlacedBy` (`block/BlockEnderChest.java:59-84`) and
        // `BlockFurnace.onBlockPlacedBy` (`block/BlockFurnace.java:176-204`), the unlit and the
        // lit furnace both (`block/Block.java:239-240`).
        130 | 61 | 62 => facing_the_player,
        // `BlockCocoa.onBlockPlacedBy` (`block/BlockCocoa.java:128-132`): the player's quadrant,
        // which sets the pod's collision and pick box.
        127 => quadrant,
        // `BlockFenceGate.onBlockPlacedBy` (`block/BlockFenceGate.java:76-80`).
        107 => quadrant,
        // `BlockLever.onBlockPlacedBy` (`block/BlockLever.java:92-120`): a floor or ceiling lever
        // turns to the player's axis.
        69 => {
            let odd = quadrant & 1 != 0;
            let attached = match meta & 7 {
                5 if odd => 6,
                0 if !odd => 7,
                attached => attached,
            };
            attached | (meta & 8)
        }
        // `BlockPumpkin.onBlockPlacedBy` (`block/BlockPumpkin.java:114-118`), also the
        // jack-o'-lantern.
        86 | 91 => yaw_quadrant(placer.yaw, 2.5),
        // `BlockRedstoneDiode.onBlockPlacedBy` (`block/BlockRedstoneDiode.java:199-209`).
        93 | 149 => (quadrant + 2) % 4,
        // `BlockStairs.onBlockPlacedBy` (`block/BlockStairs.java:451-475`).
        53 | 67 | 108 | 109 | 114 | 128 | 134 | 135 | 136 | 156 | 163 | 164 => {
            [2, 1, 3, 0][quadrant as usize] | (meta & 4)
        }
        _ => meta,
    };
    (placed, None)
}

/// java17: `BlockChest.onBlockPlacedBy` (`block/BlockChest.java:108-160`): alone, the chest
/// faces the player; beside a chest of the same kind it turns itself and that chest to the
/// player only when the player faces across the pair, and otherwise keeps the metadata it was
/// set with (0, stored facing north) until the server's `onBlockAdded` answer arrives. 1.8.9
/// faces the player in every case (`BlockChest.onBlockPlaced`).
fn chest_placed_by(
    world: &World,
    pos: BlockPos,
    meta: i32,
    facing: i32,
    placing: BlockId,
) -> (i32, Option<BlockUsePlacement>) {
    let chest_at = |direction: Facing| {
        let at = pos.relative(direction);
        (world.block_at(at).block() == placing).then_some(at)
    };
    let along_z = chest_at(Facing::North).or_else(|| chest_at(Facing::South));
    let along_x = chest_at(Facing::West).or_else(|| chest_at(Facing::East));
    let turn = |other: BlockPos| {
        (
            facing,
            Some(BlockUsePlacement {
                pos: other,
                state: placed_state(placing, facing),
            }),
        )
    };
    match (along_z, along_x) {
        (None, None) => (facing, None),
        (Some(other), _) if matches!(facing, 4 | 5) => turn(other),
        (_, Some(other)) if matches!(facing, 2 | 3) => turn(other),
        _ => (meta, None),
    }
}

/// The writes of a 1.7.10 `ItemBlock.onItemUse` (`item/ItemBlock.java:40-114`) or
/// `ItemReed.onItemUse` (`item/ItemReed.java:19-77`) whose placement test passed, into `target`
/// from a click on `side`: `onBlockPlaced`, `setBlock`, then `onBlockPlacedBy` (`onBlockAdded`
/// runs only on the server, `world/chunk/Chunk.java:642-645`).
///
/// `item_meta` is [`item_metadata`] for an `ItemBlock`, 0 for an `ItemReed`. `setBlock` writes
/// nothing outside y 0..=255 or onto the same block and metadata (`Chunk.setBlockIDWithMetadata`
/// returns `false`), and then the stack is kept and `onBlockPlacedBy` skipped.
#[must_use]
pub fn item_block_placement(
    world: &World,
    target: BlockPos,
    side: Facing,
    hit: DVec3,
    placer: &PlacerV5,
    placing: BlockId,
    item_meta: i32,
) -> BlockUseResult {
    let unchanged = BlockUseResult::Consumed {
        placement: None,
        decrement_stack: false,
    };
    if !(0..256).contains(&target.y) {
        return unchanged;
    }
    let set = on_block_placed(world, target, side, hit, item_meta, placing) & 15;
    if world.block_at(target) == placed_state(placing, set) {
        return unchanged;
    }
    let (meta, extra) = on_block_placed_by(world, target, set, placer, placing);
    let placed = BlockUsePlacement {
        pos: target,
        state: placed_state(placing, meta),
    };
    match extra {
        Some(extra) => BlockUseResult::ConsumedPair {
            placements: [placed, extra],
            decrement_stack: true,
        },
        None => BlockUseResult::Consumed {
            placement: Some(placed),
            decrement_stack: true,
        },
    }
}

/// java17: `ItemBlock.onItemUse` (`item/ItemBlock.java:40-114`) from a click on `clicked_side` of
/// `hit_pos`: the cell [`item_block_target`] chooses, a full stack, no solid block at y 255, then
/// `World.canPlaceEntityOnSide` ([`can_place_entity_on_side`]) and [`item_block_placement`].
/// `blocking` is the entity boxes `checkNoEntityCollision` sees: not the placing player's, whom
/// `onItemUse` hands it as the entity to skip (`item/ItemBlock.java:93`), unlike the pre-click
/// test. `canPlayerEdit` passes for any held stack ([`super::can_player_edit`]).
#[must_use]
pub fn item_block_use(
    world: &World,
    hit_pos: BlockPos,
    clicked_side: Facing,
    hit: DVec3,
    placer: &PlacerV5,
    stack: &ItemStack,
    blocking: &[Aabb],
) -> BlockUseResult {
    let Some(placing) = placed_block(stack) else {
        return BlockUseResult::NotApplicable;
    };
    let (target, side) = item_block_target(world, hit_pos, clicked_side);
    if stack.count == 0
        || (target.y == 255 && mc_data::v5::material_v5(placing.default_state()).is_solid())
        || !can_place_entity_on_side(world, placing, target, side, blocking)
    {
        return BlockUseResult::Rejected;
    }
    item_block_placement(
        world,
        target,
        side,
        hit,
        placer,
        placing,
        item_metadata(stack, placing),
    )
}

/// java17: `ItemReed.onItemUse` (`item/ItemReed.java:19-77`) for the items that place string,
/// sugar cane, cake, a repeater, a brewing stand, a cauldron, a flower pot or a comparator
/// ([`super::super::item_reed_block`], the same eight in both versions): `ItemBlock`'s cell rule
/// and placement test (no entity is exempt), metadata from `onBlockPlaced(.., 0)`, and `true`
/// whether or not anything was placed.
#[must_use]
pub fn item_reed_use(
    world: &World,
    hit_pos: BlockPos,
    clicked_side: Facing,
    hit: DVec3,
    placer: &PlacerV5,
    stack: &ItemStack,
    blocking: &[Aabb],
) -> BlockUseResult {
    let Some(placing) = super::super::item_reed_block(stack) else {
        return BlockUseResult::NotApplicable;
    };
    let (target, side) = item_block_target(world, hit_pos, clicked_side);
    if stack.count == 0 {
        return BlockUseResult::Rejected;
    }
    if !can_place_entity_on_side(world, placing, target, side, blocking) {
        return BlockUseResult::Consumed {
            placement: None,
            decrement_stack: false,
        };
    }
    item_block_placement(world, target, side, hit, placer, placing, 0)
}

/// The two halves java17 `ItemDoor.placeDoorBlock` (`item/ItemDoor.java:64-104`) sets for a
/// door at `pos` facing `direction`: the lower half's metadata is the direction, the upper
/// half's 8 plus the hinge bit, and the hinge is on the side with a door of the same block
/// (and none on the other) or with more normal cubes, as 1.8.9 picks it (`ItemDoor.placeDoor`).
#[must_use]
pub fn door_halves(
    world: &World,
    pos: BlockPos,
    direction: i32,
    door: BlockId,
) -> [BlockUsePlacement; 2] {
    let (dx, dz) = match direction {
        0 => (0, 1),
        1 => (-1, 0),
        2 => (0, -1),
        3 => (1, 0),
        _ => (0, 0),
    };
    let minus = BlockPos::new(pos.x - dx, pos.y, pos.z - dz);
    let plus = BlockPos::new(pos.x + dx, pos.y, pos.z + dz);
    let cubes = |at: BlockPos| {
        i32::from(world.is_normal_cube_at(at)) + i32::from(world.is_normal_cube_at(at.up()))
    };
    let doors = |at: BlockPos| {
        world.block_at(at).block() == door || world.block_at(at.up()).block() == door
    };
    let hinge = (doors(minus) && !doors(plus)) || cubes(plus) > cubes(minus);
    [
        BlockUsePlacement {
            pos,
            state: placed_state(door, direction),
        },
        BlockUsePlacement {
            pos: pos.up(),
            state: placed_state(door, 8 | i32::from(hinge)),
        },
    ]
}

/// java17: `ItemDoor.onItemUse` (`item/ItemDoor.java:23-62`): a top face only, the door always
/// one cell up from the clicked block, `BlockDoor.canPlaceBlockAt` there
/// ([`can_place_block_on_side_v5`]), facing `floor((yaw + 180) * 4 / 360 - 0.5) & 3` (in `float`
/// up to the subtraction), both halves set ([`door_halves`]) and the stack decremented. 1.8.9
/// puts the door into a replaceable clicked block instead (`ItemDoor.onItemUse`).
#[must_use]
pub fn door_item_use(
    world: &World,
    hit_pos: BlockPos,
    side: Facing,
    yaw: f32,
    held: &ItemStack,
) -> BlockUseResult {
    let door = match held.item_id {
        324 => BlockId(64),
        330 => BlockId(71),
        _ => return BlockUseResult::NotApplicable,
    };
    let target = hit_pos.up();
    if side != Facing::Up || !can_place_block_on_side_v5(world, door, target, Facing::Up) {
        return BlockUseResult::Rejected;
    }
    let direction = mc_math::floor_f64(f64::from((yaw + 180.0) * 4.0 / 360.0) - 0.5) & 3;
    BlockUseResult::ConsumedPair {
        placements: door_halves(world, target, direction, door),
        decrement_stack: true,
    }
}

/// java17: `BlockCake.func_150036_b` (`block/BlockCake.java:95-111`) once `canEat(false)` has
/// passed, for both the right click and the left click: a bite raises the metadata by one and the
/// sixth (from metadata 5 up) removes the cake, where 1.8.9 has seven
/// (`BlockCake.eatCake`, `BITES < 6`). `false` if `pos` holds no cake.
pub fn eat_cake(world: &mut World, pos: BlockPos) -> bool {
    let cake = world.block_at(pos);
    if cake.block().0 != 92 {
        return false;
    }
    let bites = i32::from(cake.meta()) + 1;
    let after = if bites >= 6 {
        BlockState::AIR
    } else {
        placed_state(cake.block(), bites)
    };
    world.set_block(pos, after);
    true
}

/// The door sound of a 1.7.10 activation at `pos`.
fn door_sound(pos: BlockPos) -> Option<LocalBlockEffect> {
    Some(LocalBlockEffect {
        id: DOOR_SOUND,
        pos,
        data: 0,
    })
}

/// java17: `BlockDoor.onBlockActivated` (`block/BlockDoor.java:240-266`) on the client.
///
/// An iron door consumes the click and does nothing. A wooden door toggles the open bit of
/// `getFullMetadata`'s lower half (`:370-390`) and writes it into the clicked cell for a lower
/// half, or into the cell below for an upper half, whatever block is there, then plays 1003 and
/// consumes the click. 1.8.9 refuses an upper half whose lower half is not the same door
/// (`BlockDoor.onBlockActivated`), so its click is not consumed, and plays 1006 when closing.
pub fn activate_door(world: &mut World, pos: BlockPos) -> Option<LocalBlockActivation> {
    let clicked = world.block_at(pos);
    match clicked.block().0 {
        64 => {}
        71 => {
            return Some(LocalBlockActivation {
                consumed: true,
                effect: None,
            })
        }
        _ => return None,
    }
    let lower_pos = if clicked.meta() & 8 != 0 {
        pos.down()
    } else {
        pos
    };
    let lower = world.block_at(lower_pos);
    let toggled = (i32::from(lower.meta()) & 7) ^ 4;
    world.set_block(lower_pos, placed_state(lower.block(), toggled));
    Some(LocalBlockActivation {
        consumed: true,
        effect: door_sound(pos),
    })
}

/// java17: `BlockFenceGate.onBlockActivated` (`block/BlockFenceGate.java:82-105`): an open gate
/// closes; a closed gate opens, first turning to the player's facing when it faced the player;
/// 1003 either way. 1.8.9 reads the facing through `EnumFacing.fromAngle` (`double`) and plays
/// 1006 when closing.
pub fn activate_fence_gate(
    world: &mut World,
    pos: BlockPos,
    yaw: f32,
) -> Option<LocalBlockActivation> {
    let gate = world.block_at(pos);
    if gate.block().0 != 107 {
        return None;
    }
    let mut meta = i32::from(gate.meta());
    if meta & 4 != 0 {
        meta &= !4;
    } else {
        let facing = yaw_quadrant(yaw, 0.5);
        if meta & 3 == (facing + 2) % 4 {
            meta = facing;
        }
        meta |= 4;
    }
    world.set_block(pos, placed_state(gate.block(), meta));
    Some(LocalBlockActivation {
        consumed: true,
        effect: door_sound(pos),
    })
}

/// java17: `BlockTrapDoor.onBlockActivated` (`block/BlockTrapDoor.java:108-121`): the open bit
/// flips and 1003 plays (1.8.9 plays 1006 when closing). 1.7.10 has no iron trapdoor.
pub fn activate_trapdoor(world: &mut World, pos: BlockPos) -> Option<LocalBlockActivation> {
    let trapdoor = world.block_at(pos);
    if trapdoor.block().0 != 96 {
        return None;
    }
    world.set_block(
        pos,
        placed_state(trapdoor.block(), i32::from(trapdoor.meta()) ^ 4),
    );
    Some(LocalBlockActivation {
        consumed: true,
        effect: door_sound(pos),
    })
}

/// java17: `BlockRedstoneComparator.onBlockActivated` (`block/BlockRedstoneComparator.java:
/// 132-143`): the mode bit flips and the powered bit is set when the block is the powered
/// comparator (150) or the bit was set, with no edit-permission test. 1.8.9 keeps the powered bit
/// as it was. The output recomputation that follows (`func_149972_c`) is not modelled, as in
/// 1.8.9.
pub fn activate_comparator(world: &mut World, pos: BlockPos) -> Option<LocalBlockActivation> {
    let comparator = world.block_at(pos);
    let powered_block = match comparator.block().0 {
        149 => false,
        150 => true,
        _ => return None,
    };
    let meta = i32::from(comparator.meta());
    let powered = powered_block || meta & 8 != 0;
    let subtract = meta & 4 != 4;
    let toggled = (i32::from(subtract) << 2) | (i32::from(powered) << 3) | (meta & 3);
    world.set_block(pos, placed_state(comparator.block(), toggled));
    Some(LocalBlockActivation {
        consumed: true,
        effect: None,
    })
}

/// java17: `BlockFlowerPot.onBlockActivated` (`block/BlockFlowerPot.java:47-97`) also writes the
/// planted stack's damage into the pot's metadata (`setBlockMetadataWithNotify(.., damage)`),
/// which 1.8.9 does not; the plants a pot accepts are the same. Call after a consumed planting.
pub fn plant_flower_pot(world: &mut World, pos: BlockPos, planted: &ItemStack) {
    let pot = world.block_at(pos);
    if pot.block().0 == 140 {
        world.set_block(pos, placed_state(pot.block(), i32::from(planted.damage)));
    }
}

/// java17: `ItemHoe.onItemUse` (`item/ItemHoe.java:23-55`): any face but the bottom of grass or
/// dirt of any metadata with air above; on a client it returns `true` before writing anything
/// (the server tills). java18 leaves podzol alone and makes coarse dirt into dirt
/// (`ItemHoe.onItemUse`), so a 1.7.10 hoe on podzol swings where 1.8.9 sends a second C08.
#[must_use]
pub fn hoe_item_use(
    world: &World,
    hit_pos: BlockPos,
    side: Facing,
    held: &ItemStack,
) -> HoeUseResult {
    if !HOE_ITEM_IDS.contains(&held.item_id) {
        return HoeUseResult::NotApplicable;
    }
    let above = mc_data::v5::material_v5(world.block_at(hit_pos.up()));
    if side == Facing::Down
        || above != Material::Air
        || !matches!(world.block_at(hit_pos).block().0, 2 | 3)
    {
        return HoeUseResult::Rejected;
    }
    HoeUseResult::Consumed {
        target: hit_pos,
        state: FARMLAND_BLOCK_ID.default_state(),
    }
}

/// java17: `IGrowable.canFertilize` (`block/IGrowable.java:8`) on a client for bone meal: 1.8.9's
/// rules ([`bonemeal_can_grow`]) except a double plant's upper half, which reads the variant of
/// whatever block is below it (`BlockDoublePlant.canFertilize`, `block/BlockDoublePlant.java:
/// 239-243`, through `func_149885_e`, `:46-50`).
fn bonemeal_can_grow_v5(world: &World, pos: BlockPos) -> bool {
    let state = world.block_at(pos);
    if state.block().0 == 175 {
        let variant = if state.meta() & 8 != 0 {
            world.block_at(pos.down()).meta() & 7
        } else {
            state.meta() & 7
        };
        return !matches!(variant, 2 | 3);
    }
    bonemeal_can_grow(world, pos)
}

/// java17: `ItemDye.onItemUse` (`item/ItemDye.java:46-120`): bone meal is damage 15 exactly and
/// cocoa beans damage 3 exactly (1.8.9 maps the damage through `EnumDyeColor.byDyeDamage`);
/// bone meal returns `true` where something can grow, with no client-side change; cocoa beans on
/// a side face of a jungle log place a pod in the air beside it and return `true`.
#[must_use]
pub fn dye_item_use(
    world: &World,
    hit_pos: BlockPos,
    side: Facing,
    held: &ItemStack,
) -> BlockUseResult {
    if held.item_id != 351 {
        return BlockUseResult::NotApplicable;
    }
    let nothing = BlockUseResult::Consumed {
        placement: None,
        decrement_stack: false,
    };
    match held.damage {
        15 if bonemeal_can_grow_v5(world, hit_pos) => nothing,
        3 => {
            let log = world.block_at(hit_pos);
            if log.block().0 != 17 || log.meta() & 3 != 3 || !side.axis().is_horizontal() {
                return BlockUseResult::Rejected;
            }
            let target = hit_pos.relative(side);
            if !world.block_at(target).props().is_air() {
                return nothing;
            }
            // `BlockCocoa.onBlockPlaced` (`block/BlockCocoa.java:134-142`): the pod faces the log.
            let facing = side
                .opposite()
                .horizontal_index()
                .expect("a horizontal face has a horizontal opposite");
            BlockUseResult::Consumed {
                placement: Some(BlockUsePlacement {
                    pos: target,
                    state: placed_state(BlockId(127), i32::from(facing)),
                }),
                decrement_stack: true,
            }
        }
        _ => BlockUseResult::Rejected,
    }
}

/// java17: `ItemSnow.onItemUse` (`item/ItemSnow.java:17-49`): a click on any face of a snow layer
/// of up to seven layers adds one in that cell when no entity is in its current box; otherwise
/// [`BlockUseResult::Delegate`] with the clicked cell (`super.onItemUse`, `ItemBlock`'s rules).
/// 1.8.9 adds a layer only from a top click, steps to the next cell for any other face and tests
/// the taller box (`ItemSnow.onItemUse`).
#[must_use]
pub fn snow_item_use(
    world: &World,
    hit_pos: BlockPos,
    stack: &ItemStack,
    blocking: &[Aabb],
) -> BlockUseResult {
    if stack.item_id != 78 {
        return BlockUseResult::NotApplicable;
    }
    if stack.count == 0 {
        return BlockUseResult::Rejected;
    }
    let snow = world.block_at(hit_pos);
    if snow.block().0 == 78 {
        let meta = i32::from(snow.meta());
        let layers = meta & 7;
        if layers <= 6 {
            // `BlockSnow.getCollisionBoundingBoxFromPool` (`block/BlockSnow.java:36-41`): the
            // current height, `(float)y + (float)(meta & 7) * 0.125F`.
            let (x, y, z) = (
                f64::from(hit_pos.x),
                f64::from(hit_pos.y),
                f64::from(hit_pos.z),
            );
            let top = f64::from(hit_pos.y as f32 + layers as f32 * 0.125);
            let current = Aabb::from_bounds(x, y, z, x + 1.0, top, z + 1.0);
            if !blocking.iter().any(|other| current.intersects_with(other)) {
                return BlockUseResult::Consumed {
                    placement: Some(BlockUsePlacement {
                        pos: hit_pos,
                        state: placed_state(snow.block(), (layers + 1) | (meta & !7)),
                    }),
                    decrement_stack: true,
                };
            }
        }
    }
    BlockUseResult::Delegate { pos: hit_pos }
}

/// java17: `ItemSlab.onItemUse` (`item/ItemSlab.java:41-75`, `func_150946_a` `:132-182`): a slab
/// of the same kind clicked on its open face, or in the cell beyond the clicked face, becomes the
/// double slab, comparing the stack's raw damage with the slab's `meta & 7` (1.8.9 compares the
/// stack's variant, `damage & 7`); the merge returns `true` even when an entity is in the way.
/// Anything else, and a double-slab item, is [`BlockUseResult::Delegate`] with the clicked cell
/// (`super.onItemUse`).
#[must_use]
pub fn slab_item_use(
    world: &World,
    hit_pos: BlockPos,
    side: Facing,
    stack: &ItemStack,
    blocking: &[Aabb],
) -> BlockUseResult {
    let (single, double) = match stack.item_id {
        44 => (BlockId(44), BlockId(43)),
        126 => (BlockId(126), BlockId(125)),
        43 | 125 => return BlockUseResult::Delegate { pos: hit_pos },
        _ => return BlockUseResult::NotApplicable,
    };
    if stack.count == 0 {
        return BlockUseResult::Rejected;
    }
    let damage = i32::from(stack.damage);
    let clicked = world.block_at(hit_pos);
    let top = clicked.meta() & 8 != 0;
    if ((side == Facing::Up && !top) || (side == Facing::Down && top))
        && clicked.block() == single
        && i32::from(clicked.meta() & 7) == damage
    {
        return slab_merge(double, hit_pos, i32::from(clicked.meta() & 7), blocking);
    }
    let beyond = hit_pos.relative(side);
    let neighbour = world.block_at(beyond);
    if neighbour.block() == single && i32::from(neighbour.meta() & 7) == damage {
        return slab_merge(double, beyond, i32::from(neighbour.meta() & 7), blocking);
    }
    BlockUseResult::Delegate { pos: hit_pos }
}

/// The double slab set at `pos` unless an entity is in the full cube
/// (`checkNoEntityCollision(double.getCollisionBoundingBoxFromPool(..))`).
fn slab_merge(double: BlockId, pos: BlockPos, variant: i32, blocking: &[Aabb]) -> BlockUseResult {
    let (x, y, z) = (f64::from(pos.x), f64::from(pos.y), f64::from(pos.z));
    let cube = Aabb::from_bounds(x, y, z, x + 1.0, y + 1.0, z + 1.0);
    let placement =
        (!blocking.iter().any(|other| cube.intersects_with(other))).then(|| BlockUsePlacement {
            pos,
            state: placed_state(double, variant),
        });
    BlockUseResult::Consumed {
        decrement_stack: placement.is_some(),
        placement,
    }
}

/// java17: the start of the item ray, `Item.getMovingObjectPositionFromPlayer`
/// (`item/Item.java:628-646`) and `ItemBoat.onItemRightClick` (`item/ItemBoat.java:27-35`):
/// `prev + (pos - prev) * 1.0F` on each axis (the factor 1.0 is exact; the subtraction and sum
/// round), and `+ 1.62D - (double)yOffset` on the local player's eye-level `posY`, i.e. the eye
/// lowered by `1.62F`'s widening error (about 4.8E-9) for a living player. 1.8.9 starts at
/// `posY + getEyeHeight()` from the feet (`Item.getMovingObjectPositionFromPlayer`), so a
/// sneaking 1.7.10 player's ray starts 0.12 lower.
#[must_use]
pub fn item_ray_start(prev: DVec3, pos: DVec3, y_offset: f32) -> DVec3 {
    DVec3::new(
        prev.x + (pos.x - prev.x),
        prev.y + (pos.y - prev.y) + 1.62 - f64::from(y_offset),
        prev.z + (pos.z - prev.z),
    )
}

/// java17: the client-side bodies of `ItemBucket.onItemRightClick` (`item/ItemBucket.java:
/// 24-119`), `ItemGlassBottle.onItemRightClick` (`item/ItemGlassBottle.java:26-66`) and
/// `ItemLilyPad.onItemRightClick` (`item/ItemLilyPad.java:19-56`): the five-block item ray from
/// `start` (stopping on liquid sources for the empty bucket, the bottle and the lily pad; passing
/// blocks without a box for a full bucket), and what each does with the block it hits.
///
/// Against 1.8.9 ([`super::super::liquid_item_use_in_dimension`]): the ray starts at 1.7.10's
/// eye ([`item_ray_start`]) and walks 1.7.10's blocks ([`raytrace_blocks_with_options`]), and
/// `canPlayerEdit` passes for any held stack, adventure mode included. The rotation is the
/// current one; 1.7.10's `prevRotation + (rotation - prevRotation) * 1.0F` can differ from it by a
/// `float` rounding.
#[must_use]
pub fn liquid_item_use(
    world: &World,
    start: DVec3,
    yaw: f32,
    pitch: f32,
    held: &ItemStack,
    creative: bool,
    dimension: i32,
) -> Option<LiquidUsePrediction> {
    if held.count <= 0
        || !matches!(
            held.item_id,
            GLASS_BOTTLE_ITEM
                | WATERLILY_ITEM
                | BUCKET_ITEM_ID
                | WATER_BUCKET_ITEM_ID
                | LAVA_BUCKET_ITEM_ID
        )
    {
        return None;
    }
    let full = matches!(held.item_id, WATER_BUCKET_ITEM_ID | LAVA_BUCKET_ITEM_ID);
    let end = start + look_vector(yaw, pitch) * 5.0;
    let hit = raytrace_blocks_with_options(world, start, end, !full, full, false)?.as_block()?;
    let state = world.block_at(hit.pos);
    let material = mc_data::v5::material_v5(state);
    match held.item_id {
        BUCKET_ITEM_ID => {
            let filled_item = match material {
                Material::Water if state.meta() == 0 => WATER_BUCKET_ITEM_ID,
                Material::Lava if state.meta() == 0 => LAVA_BUCKET_ITEM_ID,
                _ => return None,
            };
            Some(LiquidUsePrediction::BucketFill {
                source: hit.pos,
                filled_item,
                preserve_held: creative,
            })
        }
        WATER_BUCKET_ITEM_ID | LAVA_BUCKET_ITEM_ID => {
            // `tryPlaceContainedLiquid` (`:142-181`): refused only into a solid block.
            let target = hit.pos.relative(hit.face);
            let destination = world.block_at(target);
            if !destination.props().is_air() && mc_data::v5::material_v5(destination).info().solid {
                return None;
            }
            let water = held.item_id == WATER_BUCKET_ITEM_ID;
            // `provider.isHellWorld`: water hisses away in the Nether.
            let state = (!water || dimension != -1).then(|| {
                let block = if water {
                    "flowing_water"
                } else {
                    "flowing_lava"
                };
                mc_data::block_by_name(block)
                    .expect("flowing liquids are registered")
                    .default_state()
            });
            Some(LiquidUsePrediction::BucketPour {
                target,
                state,
                replace_with_empty: !creative,
            })
        }
        GLASS_BOTTLE_ITEM => (material == Material::Water)
            .then_some(LiquidUsePrediction::GlassBottle { water: hit.pos }),
        _ => (material == Material::Water
            && state.meta() == 0
            && world.block_at(hit.pos.up()).props().is_air())
        .then_some(LiquidUsePrediction::LilyPad {
            water: hit.pos,
            place: hit.pos.up(),
            decrement_stack: !creative,
        }),
    }
}

/// java17: `ItemBoat.onItemRightClick` (`item/ItemBoat.java:25-104`) on a client: the boat is
/// spawned by the server only, but the stack is decremented outside creative when the ray from
/// `start` hits a block, `start` is in no collidable entity's box grown by its border
/// (`collidable`), and the new boat's box, shrunk by 0.1, meets no block and no entity box
/// (`spawn_entities`). The spawn cell, one below a snow layer, is returned.
///
/// Against 1.8.9 ([`super::super::boat_item_use`]): the ray starts at 1.7.10's eye
/// ([`item_ray_start`]) and walks 1.7.10's blocks, there is no world border, and the blocks are
/// 1.7.10's ([`meets_a_block`]); the caller's entity boxes and borders are 1.7.10's.
#[must_use]
pub fn boat_item_use(
    world: &World,
    start: DVec3,
    yaw: f32,
    pitch: f32,
    held: &ItemStack,
    collidable: &[Aabb],
    spawn_entities: &[Aabb],
) -> Option<BlockPos> {
    if held.item_id != 333 || held.count <= 0 {
        return None;
    }
    let end = start + look_vector(yaw, pitch) * 5.0;
    let hit = raytrace_blocks_with_options(world, start, end, true, false, false)?.as_block()?;
    if collidable.iter().any(|bounds| bounds.is_vec_inside(start)) {
        return None;
    }
    let spawn = if world.block_at(hit.pos).block().0 == 78 {
        hit.pos.down()
    } else {
        hit.pos
    };
    // `new EntityBoat(world, (double)((float)x + 0.5F), (double)((float)y + 1.0F), ..)`:
    // `setSize(1.5F, 0.6F)` and a box from `y`, then `expand(-0.1D, -0.1D, -0.1D)`.
    let x = f64::from(spawn.x as f32 + 0.5);
    let y = f64::from(spawn.y as f32 + 1.0);
    let z = f64::from(spawn.z as f32 + 0.5);
    let half = f64::from(1.5_f32 / 2.0);
    let boat = Aabb::from_bounds(
        x - half,
        y,
        z - half,
        x + half,
        y + f64::from(0.6_f32),
        z + half,
    )
    .expand(-0.1, -0.1, -0.1);
    if meets_a_block(world, &boat, true) || spawn_entities.iter().any(|b| b.intersects_with(&boat))
    {
        return None;
    }
    Some(spawn)
}

/// Whether java17 `World.getCollidingBoundingBoxes(entity, mask)` (`world/World.java:1302-1358`)
/// finds a block box: 1.7.10's block shapes ([`mc_physics::v5::collision`]) that `mask`
/// intersects (`mask.intersectsWith(box)`, which matters for a hanging entity's inverted box),
/// stone past the horizontal limit instead of a world border, and no box from a lily pad for a
/// `boat` (`BlockLilyPad.addCollisionBoxesToList`).
fn meets_a_block(world: &World, mask: &Aabb, boat: bool) -> bool {
    use mc_physics::v5::collision::{cake_box, carpet_box, fence_gate_box};
    const LIMIT: i32 = 30_000_000;
    let (x0, x1) = (
        mc_math::floor_f64(mask.min.x),
        mc_math::floor_f64(mask.max.x + 1.0),
    );
    let (y0, y1) = (
        mc_math::floor_f64(mask.min.y),
        mc_math::floor_f64(mask.max.y + 1.0),
    );
    let (z0, z1) = (
        mc_math::floor_f64(mask.min.z),
        mc_math::floor_f64(mask.max.z + 1.0),
    );
    for x in x0..x1 {
        for z in z0..z1 {
            let inside = (-LIMIT..LIMIT).contains(&x) && (-LIMIT..LIMIT).contains(&z);
            for y in y0.wrapping_sub(1)..y1 {
                let pos = BlockPos::new(x, y, z);
                if !inside {
                    let (fx, fy, fz) = (f64::from(x), f64::from(y), f64::from(z));
                    let stone = Aabb::from_bounds(fx, fy, fz, fx + 1.0, fy + 1.0, fz + 1.0);
                    if mask.intersects_with(&stone) {
                        return true;
                    }
                    continue;
                }
                let state = world.block_at(pos);
                let met = match state.block().0 {
                    0 => false,
                    id if boat && id == WATERLILY_BLOCK.0 => false,
                    92 => mask.intersects_with(&cake_box(pos, state.meta())),
                    171 => mask.intersects_with(&carpet_box(pos)),
                    107 => {
                        fence_gate_box(pos, state.meta()).is_some_and(|b| mask.intersects_with(&b))
                    }
                    _ => !mc_physics::collision::collision_boxes_at(world, pos, mask).is_empty(),
                };
                if met {
                    return true;
                }
            }
        }
    }
    false
}

/// java17: `ItemHangingEntity.onItemUse` (`item/ItemHangingEntity.java:22-56`) on a client: a side
/// face only (`Direction.facingToDirection`); the painting or item frame hangs on the clicked
/// block, and the stack is decremented when `EntityHanging.onValidSurface` passes, for a
/// painting when it passes for any art (its constructor picks among the arts that fit). 1.8.9
/// hangs it on the cell in front of the clicked block, with a centred box and no border, and also
/// takes a repeater as its wall ([`super::super::hanging_item_use`]). `vehicles` are the boats' and minecarts' boxes (the
/// entities whose `getBoundingBox` is not null) and `hanging` the other hanging entities' 1.7.10
/// boxes.
#[must_use]
pub fn hanging_item_use(
    world: &World,
    hit_pos: BlockPos,
    side: Facing,
    held: &ItemStack,
    vehicles: &[Aabb],
    hanging: &[Aabb],
) -> BlockUseResult {
    let painting = match held.item_id {
        321 => true,
        389 => false,
        _ => return BlockUseResult::NotApplicable,
    };
    let direction = match side {
        Facing::South => 0,
        Facing::West => 1,
        Facing::North => 2,
        Facing::East => 3,
        Facing::Up | Facing::Down => return BlockUseResult::Rejected,
    };
    let fits = |width: i32, height: i32| {
        hanging_surface_valid(world, hit_pos, direction, width, height, vehicles, hanging)
    };
    // java17: `EntityItemFrame.getWidthPixels`/`getHeightPixels` are 9 (`EntityItemFrame.java:
    // 58-66`); the arts are 1.8.9's.
    let valid = if painting {
        mc_render::entity::objects::ART
            .iter()
            .any(|art| fits(art.size_x, art.size_y))
    } else {
        fits(9, 9)
    };
    BlockUseResult::Consumed {
        placement: None,
        decrement_stack: valid,
    }
}

/// java17: `EntityHanging.onValidSurface` (`entity/EntityHanging.java:134-208`) for a hanging
/// entity of `width` x `height` pixels on the block `anchor` facing `direction`, placed by
/// `setDirection` (the position of
/// [`crate::sync::entities::tracker_v5::hanging_position_v5`] and the box of
/// [`super::hanging_bounding_box`], inverted on the facing axis): no block box and no vehicle box
/// in its box, a solid wall block behind every 16 pixels, and no other hanging entity in its box.
fn hanging_surface_valid(
    world: &World,
    anchor: BlockPos,
    direction: i32,
    width: i32,
    height: i32,
    vehicles: &[Aabb],
    hanging: &[Aabb],
) -> bool {
    let pos =
        crate::sync::entities::tracker_v5::hanging_position_v5(anchor, direction, width, height);
    let bounds = super::hanging_bounding_box(pos, direction, width, height);
    // `entity.getBoundingBox().intersectsWith(mask)`: the vehicle's box is the receiver.
    if meets_a_block(world, &bounds, false) || vehicles.iter().any(|b| b.intersects_with(&bounds)) {
        return false;
    }
    let across = (width / 16).max(1);
    let up = (height / 16).max(1);
    let half_width = f64::from(width as f32 / 32.0);
    let bottom = mc_math::floor_f64(pos.y - f64::from(height as f32 / 32.0));
    let wall = |step: i32, rise: i32| match direction {
        0 | 2 => BlockPos::new(
            mc_math::floor_f64(pos.x - half_width) + step,
            bottom + rise,
            anchor.z,
        ),
        _ => BlockPos::new(
            anchor.x,
            bottom + rise,
            mc_math::floor_f64(pos.z - half_width) + step,
        ),
    };
    for step in 0..across {
        for rise in 0..up {
            if !mc_data::v5::material_v5(world.block_at(wall(step, rise))).is_solid() {
                return false;
            }
        }
    }
    // `getEntitiesWithinAABBExcludingEntity(this, boundingBox)`: `entity.boundingBox
    // .intersectsWith(mask)`, any `EntityHanging` refuses.
    !hanging
        .iter()
        .any(|existing| existing.intersects_with(&bounds))
}

/// java17: `EntityHorse.interact`'s feed table (`entity/passive/EntityHorse.java:758-822`) where
/// it differs from 1.8.9's: wheat grows a foal by 60 (1.8.9: 20), and bread, which 1.8.9 does not
/// feed, heals 7.0 and grows a foal by 180. `fed` is the item the player held; the prediction is
/// the shared classifier's, which decided bread as wheat
/// ([`super::entity_classifier_inputs`]: every branch of the table decides on the same signs),
/// so only the amounts of the heal and growth it predicted are replaced. Temper is 3 for both.
#[must_use]
pub fn horse_feed_v5(
    prediction: super::super::EntityLocalInteraction,
    fed: Option<i16>,
) -> super::super::EntityLocalInteraction {
    use super::super::EntityLocalInteraction as Local;
    let Local::Horse(mut horse) = prediction else {
        return prediction;
    };
    let (heal, growth) = match fed {
        Some(super::super::WHEAT_ITEM_ID) => (2.0, 60),
        Some(super::BREAD_ITEM_ID) => (7.0, 180),
        _ => return prediction,
    };
    if horse.heal > 0.0 {
        horse.heal = heal;
    }
    if horse.growth > 0 {
        horse.growth = growth;
    }
    Local::Horse(horse)
}

impl super::super::PlayerController {
    /// Takes the first-click callback [`Self::click_block_v5`] recorded if it is a cake's (its
    /// position and the bites it had), for 1.7.10's six bites; any other callback stays for
    /// 1.8.9's applier, which 1.7.10 shares.
    pub fn take_cake_click_v5(&mut self) -> Option<(BlockPos, u8)> {
        match self.pending_block_click {
            Some(mc_world::world::LocalBlockClick::Cake { pos, bites }) => {
                self.pending_block_click = None;
                Some((pos, bites))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "prediction_rules_v5_tests.rs"]
mod tests;
