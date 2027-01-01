//! No step-up of the 60 TPS mode ends inside a block.
//!
//! A step-up's retry starts at the height where the tick started. After a step onto a block in
//! the same tick that place is inside the block, and where a ceiling beside the player is too low
//! for the whole lift, the player must still end on top of it.

use mc_data::{block_by_name, BlockState};
use mc_math::{BlockPos, DVec3};
use mc_physics::{tick_player, MoveInput, PhysicsState, TickRate};
use mc_world::World;

fn block(name: &str, meta: u8) -> BlockState {
    BlockState::new(block_by_name(name).unwrap(), meta)
}

fn is_inside_a_block(world: &World, s: &PhysicsState) -> bool {
    let mut boxes = Vec::new();
    let body = s.aabb().contract(0.002, 0.002, 0.002);
    mc_physics::collision_boxes_in(world, &body, &mut boxes);
    !boxes.is_empty()
}

/// Onto a slab beside a ceiling two blocks above the floor, from many places and in many
/// directions.
#[test]
fn a_step_beside_a_low_ceiling_ends_on_the_slab() {
    let p = BlockPos::new;
    let mut world = World::new();
    for (from, to, what) in [
        (p(-8, 63, -8), p(8, 63, 8), block("stone", 0)),
        (p(0, 64, 1), p(0, 64, 3), block("stone_slab", 0)),
        (p(-1, 66, -2), p(-1, 66, 3), block("stone", 0)),
    ] {
        mc_physics::scene::fill(&mut world, from, to, what);
    }
    let mut climbed = 0;
    for place in 0..40 {
        for turn in 0..16 {
            for phase in 0..3 {
                let x = 0.05 + f64::from(place) * 0.02;
                let mut s = PhysicsState::new_player(DVec3::new(x, 64.0, -0.6));
                s.set_tick_rate(TickRate::Fast60);
                let input = MoveInput {
                    forward: true,
                    sprint: true,
                    yaw: 5.0 + turn as f32 * 5.0,
                    ..MoveInput::default()
                };
                for step in 0..60 {
                    // The keys go down at every phase of a tick.
                    let keys = if step < 6 + phase {
                        MoveInput::default()
                    } else {
                        input
                    };
                    tick_player(&world, &mut s, &keys);
                    assert!(
                        !is_inside_a_block(&world, &s),
                        "from x {x}, yaw {}, phase {phase}: inside a block at {:?} after step {step}",
                        input.yaw,
                        s.pos
                    );
                    climbed += usize::from(s.on_ground && s.pos.y == 64.5);
                }
            }
        }
    }
    assert!(
        climbed > 1000,
        "too few of them step onto the slab: {climbed}"
    );
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn range(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * ((self.next() >> 11) as f64 / (1u64 << 53) as f64)
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }
}

/// Random players among random stones, slabs and stairs. The first four got into a block before
/// the retry started on top of it.
#[test]
fn random_players_end_in_no_block() {
    let p = BlockPos::new;
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let mut fills = vec![
        (p(-32, 63, -32), p(95, 63, 95), block("stone", 0)),
        (p(-1, 64, -1), p(64, 80, -1), block("stone", 0)),
        (p(-1, 64, 64), p(64, 80, 64), block("stone", 0)),
        (p(-1, 64, -1), p(-1, 80, 64), block("stone", 0)),
        (p(64, 64, -1), p(64, 80, 64), block("stone", 0)),
    ];
    for _ in 0..1100 {
        let (x, y, z) = (
            random.below(61) as i32,
            64 + random.below(4) as i32,
            random.below(61) as i32,
        );
        let long = random.below(4) as i32;
        let end = if random.below(2) == 0 {
            p(x + long, y, z)
        } else {
            p(x, y, z + long)
        };
        let kinds = [
            block("stone", 0),
            block("stone", 0),
            block("stone_slab", 0),
            block("stone_slab", 8),
            block("oak_stairs", random.below(8) as u8),
        ];
        fills.push((p(x, y, z), end, kinds[random.below(5)]));
    }
    let mut world = World::new();
    mc_physics::scene::fill_static(&mut world, fills);

    let mut seeds = vec![
        4_289_038_696_497_752_305,
        13_819_139_619_375_262_960,
        12_112_033_164_928_530_017,
        6_522_073_765_071_164_210,
    ];
    seeds.extend((1..=20u64).map(|n| n.wrapping_mul(0x9e37_79b9_7f4a_7c15)));
    let mut walked = 0;
    for seed in seeds {
        let mut random = Random(seed);
        for _ in 0..8 {
            random.next();
        }
        let mut s = PhysicsState::new_player(DVec3::new(
            random.range(1.0, 62.0),
            64.0 + random.range(0.0, 5.0),
            random.range(1.0, 62.0),
        ));
        s.tick_rate = TickRate::Fast60;
        if is_inside_a_block(&world, &s) {
            continue;
        }
        walked += 1;
        let mut input = MoveInput::default();
        for tick in 0..1200 {
            if random.below(12) == 0 {
                input = MoveInput {
                    forward: random.below(8) > 0,
                    left: random.below(5) == 0,
                    sprint: random.below(3) > 0,
                    jump: random.below(3) == 0,
                    sneak: random.below(8) == 0,
                    yaw: random.range(-180.0, 180.0) as f32,
                    ..MoveInput::default()
                };
            }
            for step in 0..3 {
                let before = s.pos;
                tick_player(&world, &mut s, &input);
                assert!(
                    !is_inside_a_block(&world, &s),
                    "player {seed}, tick {tick}, step {step}: from {before:?} into a block at {:?}",
                    s.pos
                );
            }
        }
    }
    assert!(walked >= 15, "too few players found room: {walked}");
}
