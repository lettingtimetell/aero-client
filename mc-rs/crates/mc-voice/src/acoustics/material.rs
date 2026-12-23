//! What the blocks of the game are made of, how much of their cell they fill, and what they do to
//! sound.
//!
//! # How much of the sound a surface swallows
//!
//! Published absorption coefficients, measured in reverberation rooms at 125, 250, 500, 1000,
//! 2000 and 4000 Hz. Each band here is the mean of two neighbouring ones.
//!
//! - \[S\]: <https://sengpielaudio.com/calculator-RT60Coeff.htm>
//! - \[P\]: the materials database of pyroomacoustics,
//!   <https://pyroomacoustics.readthedocs.io/en/stable/pyroomacoustics.materials.database.html>
//! - \[B\]: <http://www.bobgolds.com/AbsorptionCoefficients.htm>
//! - \[E\]: M. D. Egan, Architectural Acoustics, 1988, pages 52 and 53, as quoted in
//!   <https://groups.google.com/g/alt.sci.physics.acoustics/c/5Lo0xsekZtg>
//! - \[K\]: G. W. C. Kaye and E. J. Evans, "The sound-absorbing properties of some common
//!   out-door materials", Proceedings of the Physical Society 52, 1940. Only its summary was at
//!   hand: loose soil and loose gravel absorb strongly, snow especially so, and everything more
//!   at high frequencies. The numbers of soil, grass, sand, snow, leaves and hay are estimates in
//!   its spirit, between the measured ones of gravel, carpet and wool.
//!
//! | Material | Taken from | 125 | 250 | 500 | 1000 | 2000 | 4000 |
//! |---|---|---|---|---|---|---|---|
//! | Stone | limestone walls \[P\] | .02 | .02 | .03 | .04 | .05 | .05 |
//! | Polished stone, metal, gems | marble or tile \[S\] | .01 | .01 | .01 | .01 | .02 | .02 |
//! | Bricks, cobblestone, clay | unglazed brick \[S\] | .03 | .03 | .03 | .04 | .05 | .07 |
//! | Mossy cobblestone | brickwork with deep pointing \[P\] | .08 | .09 | .12 | .16 | .22 | .24 |
//! | Netherrack, bookshelves | coarse concrete block \[S\] | .36 | .44 | .31 | .29 | .39 | .25 |
//! | Planks, logs | wooden lining on a frame \[P\], from 2000 Hz plywood panel \[S\] | .27 | .23 | .22 | .15 | .10 | .11 |
//! | Wooden doors | solid wooden door \[P\] | .14 | .10 | .06 | .08 | .10 | .10 |
//! | Glass | large panes of plate glass \[S\] | .18 | .06 | .04 | .03 | .02 | .02 |
//! | Glass panes | window \[S\] | .35 | .25 | .18 | .12 | .07 | .04 |
//! | Wool, sponge | 100 mm of sheep's wool \[B\], at most .95 | .44 | .87 | .95 | .93 | .95 | .95 |
//! | Carpet | carpet on concrete \[S\] | .02 | .06 | .14 | .37 | .60 | .65 |
//! | Beds | empty upholstered seats \[S\] | .49 | .66 | .80 | .88 | .82 | .70 |
//! | Slime | seats covered with leather \[P\] | .40 | .50 | .58 | .61 | .58 | .50 |
//! | Water, ice | water or ice \[S\] | .008 | .008 | .013 | .015 | .020 | .025 |
//! | Gravel | loose and moist, 4 inches \[E\] | .25 | .60 | .65 | .70 | .75 | .80 |
//! | Dirt, clay | estimate \[K\] | .15 | .25 | .40 | .55 | .60 | .60 |
//! | Grass | estimate \[K\] | .11 | .26 | .60 | .69 | .85 | .90 |
//! | Sand | estimate \[K\] | .15 | .35 | .40 | .50 | .55 | .80 |
//! | Snow | estimate \[K\] | .45 | .75 | .90 | .95 | .95 | .95 |
//! | Hay, mushrooms | estimate | .30 | .45 | .60 | .65 | .65 | .65 |
//! | Leaves | estimate: what they do not send back goes through | .20 | .40 | .50 | .60 | .65 | .65 |
//!
//! # How much gets through
//!
//! A real wall of stone a metre thick lets nothing through that anybody could hear. Nobody would
//! like that in a game, so these losses are chosen, not measured: they keep the order of real
//! materials and that high sound suffers more than low sound (the mass law), but a wall of one
//! block of stone leaves words that can just be made out.

use std::sync::OnceLock;

/// What a material does to sound, for low, middle and high sound
/// ([`BAND_HZ`](super::BAND_HZ)).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Material {
    /// The share of sound that a surface of it does not send back.
    pub(super) absorption: [f32; 3],
    /// What sound loses by getting in and out of it, in dB.
    pub(super) surface: [f32; 3],
    /// What it loses in a whole block of it, in dB.
    pub(super) depth: [f32; 3],
}

const fn material(octaves: [f32; 6], surface: [f32; 3], depth: [f32; 3]) -> Material {
    let [a, b, c, d, e, f] = octaves;
    Material {
        absorption: [(a + b) * 0.5, (c + d) * 0.5, (e + f) * 0.5],
        surface,
        depth,
    }
}

const HARD: ([f32; 3], [f32; 3]) = ([4.0, 8.0, 13.0], [5.0, 10.0, 18.0]);
const WOODEN: ([f32; 3], [f32; 3]) = ([2.0, 4.0, 7.0], [3.0, 6.0, 11.0]);
const LOOSE: ([f32; 3], [f32; 3]) = ([2.0, 5.0, 9.0], [5.0, 11.0, 20.0]);
const SOFT: ([f32; 3], [f32; 3]) = ([1.0, 2.0, 4.0], [3.0, 8.0, 18.0]);

const STONE: usize = 0;
const POLISHED: usize = 1;
const BRICK: usize = 2;
const MOSSY: usize = 3;
const POROUS: usize = 4;
const WOOD: usize = 5;
const BOARD: usize = 6;
const GLASS: usize = 7;
const PANE: usize = 8;
const METAL: usize = 9;
const WOOL: usize = 10;
const CARPET: usize = 11;
const BED: usize = 12;
const SLIME: usize = 13;
const WATER: usize = 14;
const ICE: usize = 15;
const GRAVEL: usize = 16;
const SOIL: usize = 17;
const GRASS: usize = 18;
const SAND: usize = 19;
const SNOW: usize = 20;
const HAY: usize = 21;
const LEAVES: usize = 22;

const MATERIALS: [Material; 23] = [
    material([0.02, 0.02, 0.03, 0.04, 0.05, 0.05], HARD.0, HARD.1),
    material([0.01, 0.01, 0.01, 0.01, 0.02, 0.02], HARD.0, HARD.1),
    material([0.03, 0.03, 0.03, 0.04, 0.05, 0.07], HARD.0, HARD.1),
    material([0.08, 0.09, 0.12, 0.16, 0.22, 0.24], HARD.0, HARD.1),
    material([0.36, 0.44, 0.31, 0.29, 0.39, 0.25], HARD.0, HARD.1),
    material([0.27, 0.23, 0.22, 0.15, 0.10, 0.11], WOODEN.0, WOODEN.1),
    material([0.14, 0.10, 0.06, 0.08, 0.10, 0.10], WOODEN.0, WOODEN.1),
    material(
        [0.18, 0.06, 0.04, 0.03, 0.02, 0.02],
        [3.0, 6.0, 9.0],
        [2.0, 4.0, 8.0],
    ),
    material(
        [0.35, 0.25, 0.18, 0.12, 0.07, 0.04],
        [3.0, 6.0, 9.0],
        [2.0, 4.0, 8.0],
    ),
    material(
        [0.01, 0.01, 0.01, 0.01, 0.02, 0.02],
        [5.0, 10.0, 15.0],
        [6.0, 12.0, 20.0],
    ),
    material([0.44, 0.87, 0.95, 0.93, 0.95, 0.95], SOFT.0, SOFT.1),
    material([0.02, 0.06, 0.14, 0.37, 0.60, 0.65], SOFT.0, SOFT.1),
    material([0.49, 0.66, 0.80, 0.88, 0.82, 0.70], SOFT.0, SOFT.1),
    material([0.40, 0.50, 0.58, 0.61, 0.58, 0.50], SOFT.0, SOFT.1),
    material(
        [0.008, 0.008, 0.013, 0.015, 0.020, 0.025],
        [3.0, 7.0, 12.0],
        [1.0, 3.0, 6.0],
    ),
    material(
        [0.008, 0.008, 0.013, 0.015, 0.020, 0.025],
        [3.0, 6.0, 9.0],
        [3.0, 7.0, 13.0],
    ),
    material([0.25, 0.60, 0.65, 0.70, 0.75, 0.80], LOOSE.0, LOOSE.1),
    material([0.15, 0.25, 0.40, 0.55, 0.60, 0.60], LOOSE.0, LOOSE.1),
    material([0.11, 0.26, 0.60, 0.69, 0.85, 0.90], LOOSE.0, LOOSE.1),
    material([0.15, 0.35, 0.40, 0.50, 0.55, 0.80], LOOSE.0, LOOSE.1),
    material([0.45, 0.75, 0.90, 0.95, 0.95, 0.95], SOFT.0, SOFT.1),
    material([0.30, 0.45, 0.60, 0.65, 0.65, 0.65], SOFT.0, SOFT.1),
    material(
        [0.20, 0.40, 0.50, 0.60, 0.65, 0.65],
        [0.0; 3],
        [0.5, 1.5, 4.0],
    ),
];

/// A box in sixteenths of a block: the lowest corner, then the highest.
pub(super) type Box16 = [u8; 6];

const ALL: Box16 = [0, 0, 0, 16, 16, 16];

/// How a block fills its cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Filling {
    /// Nothing that sound would notice.
    Nothing,
    /// All of it.
    Cube,
    /// The boxes.
    Boxes,
    /// The lowest box, with a liquid: heads can be in it.
    Liquid,
    /// A plate that stands upright somewhere in the cell, so thick (in sixteenths); which way
    /// depends on the blocks beside it, so it counts whichever way sound crosses the cell.
    Plate(u8),
    /// Bars with much air between them: they take away a little and send nothing back.
    Bars,
    /// Half a door. How it stands is only known together with the other half.
    Door,
}

/// A block as sound sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Look {
    pub(super) filling: Filling,
    material: u8,
    count: u8,
    boxes: [Box16; 2],
}

impl Look {
    const NOTHING: Look = Look {
        filling: Filling::Nothing,
        material: 0,
        count: 0,
        boxes: [ALL; 2],
    };

    const fn cube(material: usize) -> Look {
        Look {
            filling: Filling::Cube,
            material: material as u8,
            count: 1,
            boxes: [ALL; 2],
        }
    }

    const fn boxed(material: usize, only: Box16) -> Look {
        Look {
            filling: Filling::Boxes,
            material: material as u8,
            count: 1,
            boxes: [only; 2],
        }
    }

    /// Filled from the ground up to `high` sixteenths.
    const fn low(material: usize, high: u8) -> Look {
        Look::boxed(material, [0, 0, 0, 16, high, 16])
    }

    const fn special(material: usize, filling: Filling) -> Look {
        Look {
            filling,
            material: material as u8,
            count: 1,
            boxes: [ALL; 2],
        }
    }

    pub(super) fn material(&self) -> &'static Material {
        // The number comes from the table below; the remainder only spares a check that can fail.
        &MATERIALS[usize::from(self.material) % MATERIALS.len()]
    }

    pub(super) fn boxes(&self) -> &[Box16] {
        &self.boxes[..usize::from(self.count).min(2)]
    }
}

/// A plate of 3/16 at the side of a cell to which `facing` turns its back: how closed doors and
/// open trapdoors stand. 0 east, 1 south, 2 west, 3 north.
const fn plate(facing: u16) -> Box16 {
    match facing & 3 {
        0 => [0, 0, 0, 3, 16, 16],
        1 => [0, 0, 0, 16, 16, 3],
        2 => [13, 0, 0, 16, 16, 16],
        _ => [0, 0, 13, 16, 16, 16],
    }
}

/// A door as it stands, from the data values of its lower and its upper half.
pub(super) fn door(look: Look, lower: u16, upper: u16) -> Look {
    let facing = lower & 3;
    let open = lower & 4 != 0;
    let hinge = upper & 1 != 0;
    // An open door has turned to one of the neighbouring sides, around its hinge.
    let turned = match (open, hinge) {
        (false, _) => facing,
        (true, false) => facing + 1,
        (true, true) => facing + 3,
    };
    Look {
        filling: Filling::Boxes,
        boxes: [plate(turned); 2],
        ..look
    }
}

fn slab(material: usize, data: u16) -> Look {
    let half = if data & 8 == 0 {
        [0, 0, 0, 16, 8, 16]
    } else {
        [0, 8, 0, 16, 16, 16]
    };
    Look::boxed(material, half)
}

fn stairs(material: usize, data: u16) -> Look {
    let (half, rest) = if data & 4 == 0 {
        ((0, 8), (8, 16))
    } else {
        ((8, 16), (0, 8))
    };
    // The high side: east, west, south, north.
    let (low, high) = match data & 3 {
        0 => ([8, 0], [16, 16]),
        1 => ([0, 0], [8, 16]),
        2 => ([0, 8], [16, 16]),
        _ => ([0, 0], [16, 8]),
    };
    Look {
        filling: Filling::Boxes,
        material: material as u8,
        count: 2,
        boxes: [
            [0, half.0, 0, 16, half.1, 16],
            [low[0], rest.0, low[1], high[0], rest.1, high[1]],
        ],
    }
}

fn trapdoor(material: usize, data: u16) -> Look {
    let only = match (data & 4 != 0, data & 8 != 0) {
        // Open: north, south, west, east.
        (true, _) => plate([3, 1, 2, 0][usize::from(data & 3)]),
        (false, false) => [0, 0, 0, 16, 3, 16],
        (false, true) => [0, 13, 0, 16, 16, 16],
    };
    Look::boxed(material, only)
}

fn piston(data: u16) -> Look {
    if data & 8 == 0 {
        return Look::cube(WOOD);
    }
    // Pushed out, its head has left the cell: down, up, north, south, west, east.
    let only = match data & 7 {
        0 => [0, 4, 0, 16, 16, 16],
        1 => [0, 0, 0, 16, 12, 16],
        2 => [0, 0, 4, 16, 16, 16],
        3 => [0, 0, 0, 16, 16, 12],
        4 => [4, 0, 0, 16, 16, 16],
        5 => [0, 0, 0, 12, 16, 16],
        _ => ALL,
    };
    Look::boxed(WOOD, only)
}

fn piston_head(data: u16) -> Look {
    let only = match data & 7 {
        0 => [0, 0, 0, 16, 4, 16],
        1 => [0, 12, 0, 16, 16, 16],
        2 => [0, 0, 0, 16, 16, 4],
        3 => [0, 0, 12, 16, 16, 16],
        4 => [0, 0, 0, 4, 16, 16],
        _ => [12, 0, 0, 16, 16, 16],
    };
    Look::boxed(WOOD, only)
}

fn liquid(data: u16) -> Look {
    // Eight ninths high at its source, lower where it has flowed, full where it falls.
    let high = if data & 8 != 0 {
        16
    } else {
        ((8 - data) * 16).div_ceil(9) as u8
    };
    Look {
        filling: Filling::Liquid,
        ..Look::low(WATER, high)
    }
}

/// What the slabs of ids 43 and 44 are made of.
fn slab_material(data: u16) -> usize {
    match data & 7 {
        2 => WOOD,
        3..=6 => BRICK,
        7 => POLISHED,
        _ => STONE,
    }
}

/// The block with this id and data value.
fn look(id: u16, data: u16) -> Look {
    let bars = |material| Look::special(material, Filling::Bars);
    let door = |material| Look::special(material, Filling::Door);
    match id {
        // Air, plants, rails, torches, signs, buttons, plates, redstone, vines, webs, portals,
        // cakes, pots, heads, banners, the invisible barrier, and a block that a piston moves.
        0
        | 6
        | 27
        | 28
        | 30..=32
        | 36..=40
        | 50
        | 51
        | 55
        | 59
        | 63
        | 65
        | 66
        | 68..=70
        | 72
        | 75..=77
        | 83
        | 90
        | 92..=94
        | 104..=106
        | 111
        | 115
        | 117
        | 119
        | 127
        | 131
        | 132
        | 140..=144
        | 147..=150
        | 157
        | 166
        | 175..=177 => Look::NOTHING,
        1 => Look::cube(if matches!(data, 2 | 4 | 6) {
            POLISHED
        } else {
            STONE
        }),
        2 | 110 => Look::cube(GRASS),
        3 | 82 => Look::cube(SOIL),
        4 | 23 | 45 | 61 | 62 | 98 | 112 | 158 | 159 | 168 | 172 => Look::cube(BRICK),
        5 | 17 | 25 | 46 | 58 | 84 | 86 | 91 | 103 | 125 | 162 => Look::cube(WOOD),
        8..=11 => liquid(data),
        12 => Look::cube(SAND),
        13 => Look::cube(GRAVEL),
        18 | 161 => Look::cube(LEAVES),
        19 | 35 => Look::cube(WOOL),
        20 | 89 | 95 | 123 | 124 | 138 | 169 => Look::cube(GLASS),
        22 | 49 | 57 | 133 | 155 => Look::cube(POLISHED),
        26 => Look::low(BED, 9),
        29 | 33 => piston(data),
        34 => piston_head(data),
        41 | 42 | 118 | 137 | 152 => Look::cube(METAL),
        43 | 181 => Look::cube(if id == 43 { slab_material(data) } else { STONE }),
        44 => slab(slab_material(data), data),
        182 => slab(STONE, data),
        126 => slab(WOOD, data),
        47 | 87 | 153 => Look::cube(POROUS),
        48 => Look::cube(MOSSY),
        52 | 101 => bars(METAL),
        85 | 188..=192 => bars(WOOD),
        113 => bars(BRICK),
        // Gates that stand open are out of the way.
        107 | 183..=187 => {
            if data & 4 == 0 {
                bars(WOOD)
            } else {
                Look::NOTHING
            }
        }
        53 | 134..=136 | 163 | 164 => stairs(WOOD, data),
        67 | 108 | 109 | 114 => stairs(BRICK, data),
        128 | 180 => stairs(STONE, data),
        156 => stairs(POLISHED, data),
        54 | 146 => Look::boxed(WOOD, [1, 0, 1, 15, 14, 15]),
        130 => Look::boxed(POLISHED, [1, 0, 1, 15, 14, 15]),
        60 => Look::low(SOIL, 15),
        64 | 193..=197 => door(BOARD),
        71 => door(METAL),
        78 => Look::low(SNOW, 2 * ((data & 7) as u8 + 1)),
        80 => Look::cube(SNOW),
        79 | 174 => Look::cube(ICE),
        81 => Look::boxed(WOOD, [1, 0, 1, 15, 16, 15]),
        88 => Look::low(SAND, 14),
        96 => trapdoor(BOARD, data),
        167 => trapdoor(METAL, data),
        97 => Look::cube(if data == 0 { STONE } else { BRICK }),
        99 | 100 | 170 => Look::cube(HAY),
        102 | 160 => Look::special(PANE, Filling::Plate(2)),
        139 => Look::special(BRICK, Filling::Plate(6)),
        116 => Look::low(POLISHED, 12),
        120 => Look::low(STONE, 13),
        122 => Look::boxed(POLISHED, [1, 0, 1, 15, 16, 15]),
        145 => Look::boxed(METAL, [2, 0, 2, 14, 16, 14]),
        151 | 178 => Look::low(WOOD, 6),
        154 => Look::boxed(METAL, [0, 4, 0, 16, 16, 16]),
        165 => Look::cube(SLIME),
        171 => Look::low(CARPET, 1),
        // Stone, ores, sandstone, bedrock, the End, and whatever a newer game may have: a cube
        // that nobody knows is most likely a wall.
        _ => Look::cube(STONE),
    }
}

/// Every block with every data value.
pub(super) struct Looks(Vec<Look>);

impl Looks {
    pub(super) fn get() -> &'static Looks {
        static LOOKS: OnceLock<Looks> = OnceLock::new();
        LOOKS.get_or_init(|| {
            Looks(
                (0..4096)
                    .map(|state| look(state >> 4, state & 15))
                    .collect(),
            )
        })
    }

    /// The block with this state. Ids over 255 don't exist in the versions this is for.
    pub(super) fn of(&self, state: u16) -> &Look {
        self.0
            .get(usize::from(state))
            .unwrap_or(const { &Look::cube(STONE) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(id: u16, data: u16) -> &'static Look {
        Looks::get().of(id << 4 | data)
    }

    #[test]
    fn every_block_has_a_sensible_look() {
        for state in 0..=u16::MAX {
            let look = Looks::get().of(state);
            assert!(usize::from(look.material) < MATERIALS.len());
            for each in look.boxes() {
                for axis in 0..3 {
                    assert!(
                        each[axis] < each[axis + 3] && each[axis + 3] <= 16,
                        "{state}"
                    );
                }
            }
        }
        for material in &MATERIALS {
            for band in 0..3 {
                assert!((0.0..=0.95).contains(&material.absorption[band]));
            }
            // High sound never gets through better than low sound.
            for part in [material.surface, material.depth] {
                assert!(part[0] <= part[1] && part[1] <= part[2], "{part:?}");
            }
        }
    }

    #[test]
    fn blocks_are_what_they_look_like() {
        assert_eq!(at(0, 0).filling, Filling::Nothing);
        assert_eq!(at(50, 1).filling, Filling::Nothing);
        assert_eq!(at(35, 14), &Look::cube(WOOL));
        assert_eq!(at(1, 0), &Look::cube(STONE));
        assert_eq!(at(1, 4), &Look::cube(POLISHED));
        assert_eq!(at(44, 0).boxes(), [[0, 0, 0, 16, 8, 16]]);
        assert_eq!(at(44, 8 + 2).boxes(), [[0, 8, 0, 16, 16, 16]]);
        assert_eq!(at(44, 8 + 2).material(), &MATERIALS[WOOD]);
        // Stairs up to the east, and upside down up to the north.
        assert_eq!(
            at(53, 0).boxes(),
            [[0, 0, 0, 16, 8, 16], [8, 8, 0, 16, 16, 16]]
        );
        assert_eq!(
            at(67, 7).boxes(),
            [[0, 8, 0, 16, 16, 16], [0, 0, 0, 16, 8, 8]]
        );
        assert_eq!(at(78, 0).boxes(), [[0, 0, 0, 16, 2, 16]]);
        assert_eq!(at(78, 7).boxes(), [ALL]);
        // A trapdoor on the south side of a block, open.
        assert_eq!(at(96, 4 + 1).boxes(), [[0, 0, 0, 16, 16, 3]]);
        assert_eq!(at(9, 0).boxes(), [[0, 0, 0, 16, 15, 16]]);
        assert_eq!(at(9, 7).boxes(), [[0, 0, 0, 16, 2, 16]]);
        assert_eq!(at(9, 8).boxes(), [ALL]);
        // Blocks of a newer game.
        assert_eq!(at(255, 3), &Look::cube(STONE));
        assert_eq!(Looks::get().of(u16::MAX), &Look::cube(STONE));
    }

    #[test]
    fn doors_stand_as_in_the_game() {
        let base = *at(64, 0);
        assert_eq!(base.filling, Filling::Door);
        let stands = |lower, upper| door(base, lower, upper).boxes[0];
        // Closed: facing east, south, west, north.
        assert_eq!(stands(0, 8), [0, 0, 0, 3, 16, 16]);
        assert_eq!(stands(1, 9), [0, 0, 0, 16, 16, 3]);
        assert_eq!(stands(2, 8), [13, 0, 0, 16, 16, 16]);
        assert_eq!(stands(3, 9), [0, 0, 13, 16, 16, 16]);
        // Open, with the hinge on either side.
        assert_eq!(stands(4, 8), [0, 0, 0, 16, 16, 3]);
        assert_eq!(stands(4, 9), [0, 0, 13, 16, 16, 16]);
        assert_eq!(stands(5, 8), [13, 0, 0, 16, 16, 16]);
        assert_eq!(stands(5, 9), [0, 0, 0, 3, 16, 16]);
        assert_eq!(stands(6, 8), [0, 0, 13, 16, 16, 16]);
        assert_eq!(stands(6, 9), [0, 0, 0, 16, 16, 3]);
        assert_eq!(stands(7, 8), [0, 0, 0, 3, 16, 16]);
        assert_eq!(stands(7, 9), [13, 0, 0, 16, 16, 16]);
    }
}
