//! Knockback in the 60 TPS mode against vanilla: the same motion from the server must carry the
//! player the same way, whatever sub-tick it arrives on.

use mc_data::{block_by_name, BlockState};
use mc_math::{BlockPos, DVec3};
use mc_physics::{tick_player, MoveInput, PhysicsState, TickRate};
use mc_world::World;

const FEET: f64 = 64.0;

/// Motions of hits: with and without a sprint, on somebody who stands and somebody who falls.
const HITS: [DVec3; 5] = [
    DVec3::new(0.0, 0.3614, 0.5275),
    DVec3::new(0.0, 0.3614, -0.9495),
    DVec3::new(0.12, 0.3608, 0.38),
    DVec3::new(0.0, 0.4608, 0.9),
    DVec3::new(-0.6, 0.2765, 0.3),
];

fn floor(block: &str) -> World {
    let mut w = World::new();
    mc_physics::scene::fill(
        &mut w,
        BlockPos::new(-64, 63, -64),
        BlockPos::new(64, 63, 64),
        BlockState::new(block_by_name(block).unwrap(), 0),
    );
    w
}

fn player(feet: f64, rate: TickRate) -> PhysicsState {
    let mut s = PhysicsState::new_player(DVec3::new(0.5, feet, 0.5));
    s.on_ground = feet == FEET;
    s.set_tick_rate(rate);
    s
}

/// The way of each of the next `ticks` ticks, measured from the hit.
fn arc(w: &World, s: &mut PhysicsState, input: &MoveInput, ticks: usize) -> Vec<DVec3> {
    let from = s.pos;
    let steps = if s.tick_rate == TickRate::Fast60 {
        3
    } else {
        1
    };
    (0..ticks)
        .map(|_| {
            for _ in 0..steps {
                tick_player(w, s, input);
            }
            s.pos - from
        })
        .collect()
}

/// Vanilla's arc of a hit on somebody at the floor's height, on the ground or just above it.
fn vanilla_arc(
    w: &World,
    hit: DVec3,
    input: &MoveInput,
    ticks: usize,
    on_ground: bool,
) -> Vec<DVec3> {
    let mut s = player(FEET, TickRate::Vanilla);
    s.on_ground = on_ground;
    s.set_velocity(hit);
    arc(w, &mut s, input, ticks)
}

/// Whether vanilla's player would still be in the air: the tick of the landing has two of its
/// three sub-ticks left.
fn lands_later_in_vanilla(s: &PhysicsState) -> bool {
    s.on_ground && s.ground_window == 0 && s.tick_phase == 1
}

fn assert_same(what: &str, got: &[DVec3], want: &[DVec3]) {
    for (tick, (g, w)) in got.iter().zip(want).enumerate() {
        let off = (*g - *w).length();
        assert!(
            off < 1.0e-9,
            "{what}, tick {}: {g:?}, vanilla {w:?}",
            tick + 1
        );
    }
}

/// The hits of a combo: the first leaves the ground on any sub-tick of the player's tick, the
/// second follows a landing by 0, 1, 2 or more sub-ticks.
#[test]
fn a_hit_after_a_landing_flies_as_in_vanilla() {
    let idle = MoveInput::default();
    for block in ["stone", "ice"] {
        let w = floor(block);
        for hit in HITS {
            let want = [false, true].map(|ground| vanilla_arc(&w, hit, &idle, 20, ground));
            for phase in 0..3 {
                for wait in 0..5 {
                    let mut s = player(FEET, TickRate::Fast60);
                    for _ in 0..9 + phase {
                        tick_player(&w, &mut s, &idle);
                    }
                    let label = format!("{block}, {hit:?}, phase {phase}");
                    s.set_velocity(hit);
                    let mut steps = 0;
                    while steps == 0 || !s.on_ground {
                        tick_player(&w, &mut s, &idle);
                        steps += 1;
                        assert!(steps < 60, "{label}: no landing");
                    }
                    for _ in 0..wait {
                        tick_player(&w, &mut s, &idle);
                    }
                    let want = &want[usize::from(!lands_later_in_vanilla(&s))];
                    s.set_velocity(hit);
                    let got = arc(&w, &mut s, &idle, 20);
                    assert_same(
                        &format!("{label}, {wait} sub-ticks after landing"),
                        &got,
                        want,
                    );
                }
            }
        }
    }
}

/// The same after a fall and after a jump, which can end early in a tick: the ground counts from
/// the last sub-tick of that tick on.
#[test]
fn a_hit_after_a_fall_or_a_jump_flies_as_in_vanilla() {
    let w = floor("stone");
    let idle = MoveInput::default();
    let hit = HITS[0];
    let want = [false, true].map(|ground| vanilla_arc(&w, hit, &idle, 20, ground));
    let mut in_the_air = 0;
    for height in [0.0, 1.0, 1.7, 2.3, 3.0] {
        for wait in 0..3 {
            let mut s = player(FEET + height, TickRate::Fast60);
            let jump = MoveInput {
                jump: height == 0.0,
                ..idle
            };
            tick_player(&w, &mut s, &jump);
            while !s.on_ground {
                tick_player(&w, &mut s, &idle);
            }
            for _ in 0..wait {
                tick_player(&w, &mut s, &idle);
            }
            let in_air = lands_later_in_vanilla(&s);
            in_the_air += u32::from(in_air);
            assert!(!in_air || wait == 0, "from {height}, {wait} sub-ticks");
            s.set_velocity(hit);
            let got = arc(&w, &mut s, &idle, 20);
            assert_same(
                &format!("from {height}, {wait} sub-ticks"),
                &got,
                &want[usize::from(!in_air)],
            );
        }
    }
    assert!(in_the_air > 0, "no landing early in a tick");
}

/// A hit on somebody in the air: the arc is vanilla's from that height, on any sub-tick after the
/// tick of the take-off.
#[test]
fn a_hit_in_the_air_flies_as_in_vanilla() {
    let w = floor("stone");
    let idle = MoveInput::default();
    for hit in HITS {
        for sub_ticks in 3..=20 {
            let mut s = player(FEET, TickRate::Fast60);
            s.set_velocity(DVec3::new(0.0, 0.42, 0.2));
            for _ in 0..sub_ticks {
                tick_player(&w, &mut s, &idle);
            }
            let mut v = player(s.pos.y, TickRate::Vanilla);
            v.set_position(s.pos);
            v.set_velocity(hit);
            s.set_velocity(hit);
            let (got, want) = (arc(&w, &mut s, &idle, 6), arc(&w, &mut v, &idle, 6));
            assert_same(&format!("{hit:?} after {sub_ticks}"), &got, &want);
        }
    }
}

/// Within the tick of a jump, vanilla's hit comes either before the jump, on the ground, or after
/// it, in the air. A hit between the two carries the player a way between those two.
#[test]
fn a_hit_within_the_tick_of_a_jump_flies_between_vanillas_two_ways() {
    let w = floor("stone");
    let idle = MoveInput::default();
    let jump = MoveInput { jump: true, ..idle };
    let hit = HITS[0];
    let [air, ground] =
        [false, true].map(|on_ground| vanilla_arc(&w, hit, &idle, 6, on_ground)[5].z);
    let mut last = ground;
    for sub_ticks in 1..=3 {
        let mut s = player(FEET, TickRate::Fast60);
        for _ in 0..sub_ticks {
            tick_player(&w, &mut s, &jump);
        }
        s.set_velocity(hit);
        let way = arc(&w, &mut s, &idle, 6)[5].z;
        assert!(way > last, "after {sub_ticks}: {ground} {last} {way} {air}");
        last = way;
    }
    assert!((last - air).abs() < 1.0e-9, "{last} {air}");
}

/// A jump on the tick of the hit takes the hit's place, as in vanilla, also right after a landing.
#[test]
fn a_jump_with_the_hit_counts_as_in_vanilla() {
    let w = floor("stone");
    let idle = MoveInput::default();
    let jump = MoveInput {
        jump: true,
        forward: true,
        sprint: true,
        ..idle
    };
    for hit in HITS {
        let want = [false, true].map(|ground| vanilla_arc(&w, hit, &jump, 8, ground));
        for height in [1.0, 1.7, 2.3, 3.0] {
            for wait in 0..5 {
                let mut s = player(FEET + height, TickRate::Fast60);
                while !s.on_ground {
                    tick_player(&w, &mut s, &idle);
                }
                for _ in 0..wait {
                    tick_player(&w, &mut s, &idle);
                }
                let want = &want[usize::from(!lands_later_in_vanilla(&s))];
                s.set_velocity(hit);
                let got = arc(&w, &mut s, &jump, 8);
                assert_same(&format!("{hit:?}, {height}, {wait} sub-ticks"), &got, want);
            }
        }
    }
}

/// A hit ends what a tick on slime or at a step still holds back; it never eats the motion.
#[test]
fn a_hit_on_slime_rises_at_once() {
    let w = floor("slime");
    let idle = MoveInput::default();
    for sub_ticks in 0..60 {
        let mut s = player(FEET + 1.0, TickRate::Fast60);
        for _ in 0..sub_ticks {
            tick_player(&w, &mut s, &idle);
        }
        let from = s.pos.y;
        s.set_velocity(HITS[0]);
        let mut last = from;
        for _ in 0..9 {
            tick_player(&w, &mut s, &idle);
            assert!(
                s.pos.y > last,
                "after {sub_ticks}: {from} {last} {}",
                s.pos.y
            );
            last = s.pos.y;
        }
    }
}

/// At 20 Hz the motion is assigned and nothing else changes.
#[test]
fn vanilla_only_assigns_the_motion() {
    let w = floor("stone");
    let idle = MoveInput::default();
    for ticks in 0..15 {
        let mut s = player(FEET + 1.0, TickRate::Vanilla);
        for _ in 0..ticks {
            tick_player(&w, &mut s, &idle);
        }
        let mut assigned = s;
        assigned.vel = HITS[0];
        s.set_velocity(HITS[0]);
        assert_eq!(s, assigned);
    }
}
