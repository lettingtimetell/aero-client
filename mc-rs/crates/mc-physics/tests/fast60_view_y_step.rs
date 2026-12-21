//! The 60 TPS mode marks the sub-ticks whose vertical move vanilla's tick draws over its whole
//! tick ([`PhysicsState::view_y_step`]): a step-up (stairs, slabs, a landing on a ledge), and a
//! tick's whole Y taken in one sub-tick (a jump past the top of a block, a fall past the bottom
//! of a wall). The client draws those moves over a world tick; the mark changes nothing else.
//!
//! Each test runs real scenes and checks that every sub-tick moving the player up or down by
//! more than its share of the motion is marked, that a mark always goes with such a move, and
//! that nothing is marked in plain motion or at the vanilla rate.

use mc_data::{block_by_name, BlockState};
use mc_math::{BlockPos, DVec3};
use mc_physics::{tick_player, Landing, MoveInput, PhysicsState, TickRate};
use mc_world::World;

/// The first block of every obstacle, along +Z.
const Z0: i32 = 4;
/// Half the width of every scene, along X.
const HALF_WIDTH: i32 = 8;

fn block(name: &str, meta: u8) -> BlockState {
    BlockState::new(
        block_by_name(name).unwrap_or_else(|| panic!("no block {name}")),
        meta,
    )
}

fn fill(w: &mut World, from: (i32, i32, i32), to: (i32, i32, i32), state: BlockState) {
    mc_physics::scene::fill(
        w,
        BlockPos::new(from.0, from.1, from.2),
        BlockPos::new(to.0, to.1, to.2),
        state,
    );
}

/// A stone floor whose top is at y = 64.
fn floor() -> World {
    let mut w = World::new();
    fill(
        &mut w,
        (-HALF_WIDTH, 63, -16),
        (HALF_WIDTH, 63, 80),
        block("stone", 0),
    );
    w
}

/// Half a block up every block along +Z from `Z0`, `rises` times, by bottom slabs and full
/// blocks, then a landing level with the last rise.
fn slab_ramp(rises: i32) -> World {
    let mut w = floor();
    let stone = block("stone", 0);
    let slab = block("stone_slab", 0);
    for j in 0..rises {
        let z = Z0 + j;
        let full = (j + 1) / 2;
        if full > 0 {
            fill(
                &mut w,
                (-HALF_WIDTH, 64, z),
                (HALF_WIDTH, 63 + full, z),
                stone,
            );
        }
        if j % 2 == 0 {
            fill(
                &mut w,
                (-HALF_WIDTH, 64 + full, z),
                (HALF_WIDTH, 64 + full, z),
                slab,
            );
        }
    }
    let top = rises / 2;
    let z = Z0 + rises;
    fill(
        &mut w,
        (-HALF_WIDTH, 64, z),
        (HALF_WIDTH, 63 + top, z + 30),
        stone,
    );
    if rises % 2 == 1 {
        fill(
            &mut w,
            (-HALF_WIDTH, 64 + top, z),
            (HALF_WIDTH, 64 + top, z + 30),
            slab,
        );
    }
    w
}

/// `n` oak stairs rising along +Z from `Z0` (each two half-block steps), then a landing.
fn staircase(n: i32) -> World {
    let mut w = floor();
    let stone = block("stone", 0);
    for k in 0..n {
        let z = Z0 + k;
        if k > 0 {
            fill(&mut w, (-HALF_WIDTH, 64, z), (HALF_WIDTH, 63 + k, z), stone);
        }
        // meta 2: facing south, the upper step on the +Z side.
        fill(
            &mut w,
            (-HALF_WIDTH, 64 + k, z),
            (HALF_WIDTH, 64 + k, z),
            block("oak_stairs", 2),
        );
    }
    fill(
        &mut w,
        (-HALF_WIDTH, 64, Z0 + n),
        (HALF_WIDTH, 63 + n, Z0 + 40),
        stone,
    );
    w
}

/// A one-block-high stone wall across the floor at `Z0`, with its top a landing.
fn block_wall() -> World {
    let mut w = floor();
    fill(
        &mut w,
        (-HALF_WIDTH, 64, Z0),
        (HALF_WIDTH, 64, Z0 + 30),
        block("stone", 0),
    );
    w
}

/// A stone wall at `Z0` from y = 68 to 79 hanging over four blocks of air above the floor: a
/// player sliding down its face can move under it once the top of the box is below y = 68.
fn overhang() -> World {
    let mut w = floor();
    fill(
        &mut w,
        (-HALF_WIDTH, 68, Z0),
        (HALF_WIDTH, 79, Z0 + 6),
        block("stone", 0),
    );
    w
}

/// How a run is stepped: vanilla's tick, or the 60 TPS mode under one landing rule.
#[derive(Clone, Copy, Debug)]
enum Mode {
    Vanilla,
    Fast(Landing),
}

const MODES: [Mode; 3] = [
    Mode::Vanilla,
    Mode::Fast(Landing::TickAligned),
    Mode::Fast(Landing::Free),
];

impl Mode {
    fn steps_per_tick(self) -> usize {
        match self {
            Mode::Vanilla => 1,
            Mode::Fast(_) => 3,
        }
    }

    fn is_fast(self) -> bool {
        matches!(self, Mode::Fast(_))
    }
}

#[derive(Clone, Copy)]
struct Keys {
    forward: bool,
    sprint: bool,
    jump: bool,
}

const WALK: Keys = Keys {
    forward: true,
    sprint: false,
    jump: false,
};
const SPRINT: Keys = Keys {
    sprint: true,
    ..WALK
};
const SPRINT_JUMP: Keys = Keys {
    jump: true,
    ..SPRINT
};
const JUMP_FORWARD: Keys = Keys { jump: true, ..WALK };
/// Standing still, to settle into the resting state first (a tick that starts with no vertical
/// motion rises and sinks a little inside itself).
const IDLE: Keys = Keys {
    forward: false,
    sprint: false,
    jump: false,
};

/// One step of a run.
#[derive(Clone, Copy, Debug)]
struct Step {
    dy: f64,
    /// The vertical motion before and after the step (20 Hz units at both rates).
    vel_before: f64,
    vel_after: f64,
    marked: bool,
    /// The step started holding the player at the height its tick's Y ended (the 60 TPS mode).
    hold_began: bool,
}

impl Step {
    /// A vertical move larger than the step's share of the motion: a third of a tick's motion
    /// at 60 Hz, all of it at the vanilla rate.
    fn beyond_share(self, mode: Mode) -> bool {
        let share = self.vel_before.abs().max(self.vel_after.abs()) / mode.steps_per_tick() as f64;
        self.dy.abs() > share + 0.05
    }
}

/// Runs `ticks` world ticks from `start` (standing on the ground, or in the air with
/// `airborne`), the keys held the whole time.
fn run(w: &World, mode: Mode, start: DVec3, airborne: bool, keys: Keys, ticks: usize) -> Vec<Step> {
    run_phases(w, mode, start, airborne, &[(keys, ticks)])
}

/// [`run`] with the keys changing: each phase's keys held for its ticks, in order.
fn run_phases(
    w: &World,
    mode: Mode,
    start: DVec3,
    airborne: bool,
    phases: &[(Keys, usize)],
) -> Vec<Step> {
    let mut s = PhysicsState::new_player(start);
    s.on_ground = !airborne;
    if let Mode::Fast(landing) = mode {
        s.set_tick_rate(TickRate::Fast60);
        s.landing = landing;
    }
    let mut steps = Vec::new();
    for &(keys, ticks) in phases {
        let input = MoveInput {
            forward: keys.forward,
            sprint: keys.sprint,
            jump: keys.jump,
            ..MoveInput::default()
        };
        for _ in 0..ticks * mode.steps_per_tick() {
            let (y, vel_before, held) = (s.pos.y, s.vel.y, s.y_hold.is_some());
            tick_player(w, &mut s, &input);
            steps.push(Step {
                dy: s.pos.y - y,
                vel_before,
                vel_after: s.vel.y,
                marked: s.view_y_step,
                hold_began: !held && s.y_hold.is_some(),
            });
        }
    }
    steps
}

/// The marks of a run with the index of each, for messages.
fn marks(steps: &[Step]) -> Vec<(usize, f64)> {
    steps
        .iter()
        .enumerate()
        .filter(|(_, step)| step.marked)
        .map(|(i, step)| (i, step.dy))
        .collect()
}

/// At the vanilla rate nothing is ever marked; at 60 Hz every move beyond its share is marked.
fn check_marks_cover_the_large_moves(name: &str, mode: Mode, steps: &[Step]) {
    if !mode.is_fast() {
        assert!(
            marks(steps).is_empty(),
            "{name} {mode:?}: marked at the vanilla rate: {:?}",
            marks(steps)
        );
        return;
    }
    for (i, step) in steps.iter().enumerate() {
        if step.beyond_share(mode) {
            assert!(
                step.marked,
                "{name} {mode:?}: sub-tick {i} moved {:+.4} (motion {:+.4} -> {:+.4}) unmarked",
                step.dy, step.vel_before, step.vel_after
            );
        }
    }
}

#[test]
fn plain_running_and_jumping_is_never_marked() {
    let w = floor();
    for mode in MODES {
        for (name, keys, ticks) in [
            ("walk", WALK, 40),
            ("sprint", SPRINT, 40),
            ("sprint-jump", SPRINT_JUMP, 120),
            (
                "jump in place",
                Keys {
                    forward: false,
                    ..SPRINT_JUMP
                },
                60,
            ),
        ] {
            let steps = run(&w, mode, DVec3::new(0.5, 64.0, -10.0), false, keys, ticks);
            assert!(
                marks(&steps).is_empty(),
                "{name} {mode:?}: marked on flat ground: {:?}",
                marks(&steps)
            );
            check_marks_cover_the_large_moves(name, mode, &steps);
        }
    }
}

/// Walking up slabs and stairs, every half-block step-up is one marked sub-tick, and nothing
/// else is marked. Sprint-jumping up them (step-ups at take-off, during the rise and at landing,
/// and falls onto a step's side taken first) every move beyond its share is marked, and every
/// mark moved the player.
#[test]
fn step_ups_on_slabs_and_stairs_are_marked() {
    for (name, w, rises) in [("slab ramp", slab_ramp(6), 6), ("stairs", staircase(4), 8)] {
        for mode in MODES {
            let walk = run(&w, mode, DVec3::new(0.5, 64.0, 1.5), false, WALK, 80);
            check_marks_cover_the_large_moves(name, mode, &walk);
            if mode.is_fast() {
                let marked = marks(&walk);
                assert_eq!(marked.len(), rises, "{name} {mode:?}: {marked:?}");
                for (i, dy) in marked {
                    assert!(
                        (dy - 0.5).abs() < 1.0e-6,
                        "{name} {mode:?}: sub-tick {i} marked with {dy:+.6}, not a half-block step"
                    );
                }
            }

            let jump = run(&w, mode, DVec3::new(0.5, 64.0, 1.5), false, SPRINT_JUMP, 80);
            check_marks_cover_the_large_moves(name, mode, &jump);
            if mode.is_fast() {
                let marked = marks(&jump);
                assert!(
                    !marked.is_empty(),
                    "{name} {mode:?}: sprint-jumping marked nothing"
                );
                for (i, dy) in marked {
                    assert!(dy != 0.0, "{name} {mode:?}: sub-tick {i} marked, not moved");
                }
            }
        }
    }
}

/// The replay's "small snap" jumping up a block: standing against a one-block wall holding
/// forward, the jump's third tick (0.7532 -> 1.0013 above the floor) clears the top only at its
/// end, so the 60 TPS mode takes that tick's whole Y in its first sub-tick and holds the other
/// two. That sub-tick is marked; the tick ends where vanilla's does.
#[test]
fn a_jump_against_a_block_takes_its_tick_y_first_and_is_marked() {
    let w = block_wall();
    // Walked into the wall first, so that the collision leaves the box on its face (a box
    // placed there by hand overlaps it by the width's float rounding, and passes through).
    let start = DVec3::new(0.5, 64.0, f64::from(Z0) - 1.0);
    // Vanilla's arc: 0.42F, then (motion - 0.08) * 0.98F each tick.
    let second_tick_end = 0.419_999_986_886_978_15 + 0.333_199_993_634_223_8;
    let third_tick_move = 0.248_135_998_590_945_76;
    for mode in MODES {
        let steps = run_phases(
            &w,
            mode,
            start,
            false,
            &[(IDLE, 5), (WALK, 10), (JUMP_FORWARD, 30)],
        );
        let walk = 5 * mode.steps_per_tick()..15 * mode.steps_per_tick();
        let walk_moves: Vec<(usize, f64)> = steps[walk.clone()]
            .iter()
            .enumerate()
            .filter(|(_, s)| s.dy != 0.0)
            .map(|(i, s)| (i, s.dy))
            .collect();
        assert!(
            walk_moves.is_empty(),
            "{mode:?}: walked into the wall on the floor, but moved {walk_moves:?}"
        );
        check_marks_cover_the_large_moves("jump against a block", mode, &steps);
        if !mode.is_fast() {
            continue;
        }
        let take_off = walk.end
            + steps[walk.end..]
                .iter()
                .position(|step| step.dy > 0.0)
                .expect("the player jumps");
        let marked = marks(&steps);
        assert_eq!(
            marked.len(),
            1,
            "{mode:?}: only the jump past the top: {marked:?}"
        );
        let (first, dy) = marked[0];
        assert_eq!(
            first,
            take_off + 6,
            "{mode:?}: the third tick's first sub-tick"
        );
        assert!(
            (dy - third_tick_move).abs() < 1.0e-6,
            "{mode:?}: the marked sub-tick moved {dy:+.9}"
        );
        assert_eq!(steps[first + 1].dy, 0.0, "{mode:?}: held");
        assert_eq!(steps[first + 2].dy, 0.0, "{mode:?}: held");
        let before = steps[take_off..first].iter().map(|s| s.dy).sum::<f64>();
        assert!(
            (before - second_tick_end).abs() < 1.0e-6,
            "{mode:?}: two ticks of the arc end {before:.9} above the floor"
        );
    }
}

/// The replay's snap falling along a wall: sliding down a face while holding into it, the tick
/// in which the box's top passes the face's lower edge in its second or third sub-step takes
/// its whole Y in the first and moves under the wall, as vanilla's tick does. That sub-tick is
/// marked. Over a sweep of start heights every such fall is marked and nothing else is.
#[test]
fn a_fall_past_the_bottom_of_a_wall_takes_its_tick_y_first_and_is_marked() {
    let w = overhang();
    let mut y_first_falls = 0;
    for mode in MODES {
        for k in 0..40 {
            // A little off the face, held into it: on the face within a few ticks.
            let start = DVec3::new(0.5, 72.0 + f64::from(k) * 0.025, f64::from(Z0) - 0.5);
            let steps = run(&w, mode, start, true, WALK, 40);
            let name = format!("fall from {:.3}", start.y);
            check_marks_cover_the_large_moves(&name, mode, &steps);
            if !mode.is_fast() {
                continue;
            }
            for (i, step) in steps.iter().enumerate() {
                let y_first_fall = step.hold_began && step.dy < 0.0;
                if y_first_fall {
                    y_first_falls += 1;
                }
                assert_eq!(
                    step.marked, y_first_fall,
                    "{name} {mode:?}: sub-tick {i} {step:?}"
                );
            }
        }
    }
    assert!(y_first_falls > 0, "the sweep never took a fall's Y first");
}
