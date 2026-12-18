//! Step-ups in the 60 TPS mode against vanilla: stairs, slabs and every other partial block.
//!
//! Every scenario runs the same inputs through vanilla's tick and through
//! [`TickRate::Fast60`] under both landing rules, on the same scene, and compares climb times,
//! speeds, stalls against a face, jump rates and the position at every tick boundary. The packets
//! each run sends also go through a replay of the server's move check. Run with `--nocapture`
//! for the tables; `STEP_TRACE=<scenario>` prints that scenario step by step.

use mc_data::{block_by_name, BlockState};
use mc_math::{BlockPos, DVec3};
use mc_physics::prediction::Outbound;
use mc_physics::{tick_player, Landing, MoveInput, PhysicsState, Predictor, TickRate};
use mc_world::World;

const FEET: f64 = 64.0;
/// The first step of every staircase, along +Z.
const Z0: i32 = 4;
/// Half the width of every scene, along X.
const HALF_WIDTH: i32 = 40;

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

/// A stone floor whose top is at [`FEET`], wide and long.
fn floor() -> World {
    let mut w = World::new();
    fill(
        &mut w,
        (-HALF_WIDTH, 63, -16),
        (HALF_WIDTH, 63, 160),
        block("stone", 0),
    );
    w
}

/// `n` stairs of `name` rising along +Z from `Z0`, each one block up and one block on, solid
/// stone under each, and a stone landing level with the last one's top.
fn staircase(name: &str, n: i32) -> World {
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
            block(name, 2),
        );
    }
    fill(
        &mut w,
        (-HALF_WIDTH, 64, Z0 + n),
        (HALF_WIDTH, 63 + n, Z0 + n + 30),
        stone,
    );
    w
}

/// `n` stairs going down along +Z: a stone platform `n` blocks high up to `Z0 - 1`, then the
/// stairs facing north (their upper step toward the platform), then the floor.
fn staircase_down(name: &str, n: i32) -> World {
    let mut w = floor();
    let stone = block("stone", 0);
    fill(
        &mut w,
        (-HALF_WIDTH, 64, -16),
        (HALF_WIDTH, 63 + n, Z0 - 1),
        stone,
    );
    for k in 0..n {
        // The stair at Z0 + k has its top at 64 + n - k: one lower each block on.
        let z = Z0 + k;
        let y = 63 + n - k;
        if y > 64 {
            fill(&mut w, (-HALF_WIDTH, 64, z), (HALF_WIDTH, y - 1, z), stone);
        }
        // meta 3: facing north, the upper step on the -Z side.
        fill(
            &mut w,
            (-HALF_WIDTH, y, z),
            (HALF_WIDTH, y, z),
            block(name, 3),
        );
    }
    w
}

/// A ramp of slabs rising half a block every block along +Z from `Z0`: a bottom slab, then a
/// full block, then a bottom slab on top of it, and so on, `n` rises in all, with a landing.
fn slab_ramp(n: i32) -> World {
    let mut w = floor();
    let stone = block("stone", 0);
    let slab = block("stone_slab", 0);
    for j in 0..n {
        let z = Z0 + j;
        // The top of this column is 64 + (j + 1) / 2 blocks.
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
    // The landing is level with the last rise.
    let top = n / 2;
    let z = Z0 + n;
    if n % 2 == 0 {
        fill(
            &mut w,
            (-HALF_WIDTH, 64, z),
            (HALF_WIDTH, 63 + top, z + 30),
            stone,
        );
    } else {
        fill(
            &mut w,
            (-HALF_WIDTH, 64, z),
            (HALF_WIDTH, 63 + top, z + 30),
            stone,
        );
        fill(
            &mut w,
            (-HALF_WIDTH, 64 + top, z),
            (HALF_WIDTH, 64 + top, z + 30),
            slab,
        );
    }
    w
}

/// A platform of `state` on the floor from `Z0` for `depth` blocks, then the floor again.
fn platform(state: BlockState, depth: i32) -> World {
    let mut w = floor();
    fill(
        &mut w,
        (-HALF_WIDTH, 64, Z0),
        (HALF_WIDTH, 64, Z0 + depth - 1),
        state,
    );
    w
}

/// A row of bottom slabs at `Z0`, then a platform of `state` one block high from `Z0 + 1`.
fn slab_then(state: BlockState, depth: i32) -> World {
    let mut w = floor();
    fill(
        &mut w,
        (-HALF_WIDTH, 64, Z0),
        (HALF_WIDTH, 64, Z0),
        block("stone_slab", 0),
    );
    fill(
        &mut w,
        (-HALF_WIDTH, 64, Z0 + 1),
        (HALF_WIDTH, 64, Z0 + depth),
        state,
    );
    w
}

/// The floor with a stone ceiling `gap` blocks above it from `Z0` on, 40 blocks long.
fn ceiling(gap: i32) -> World {
    let mut w = floor();
    fill(
        &mut w,
        (-HALF_WIDTH, 64 + gap, Z0),
        (HALF_WIDTH, 64 + gap, Z0 + 40),
        block("stone", 0),
    );
    w
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Vanilla,
    Fast(Landing),
}

impl Mode {
    fn steps_per_tick(self) -> usize {
        match self {
            Mode::Vanilla => 1,
            Mode::Fast(_) => 3,
        }
    }

    fn jump_mark(self) -> i32 {
        match self {
            Mode::Vanilla => 10,
            Mode::Fast(_) => 30,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Mode::Vanilla => "vanilla",
            Mode::Fast(Landing::TickAligned) => "aligned",
            Mode::Fast(Landing::Free) => "free",
        }
    }
}

const MODES: [Mode; 3] = [
    Mode::Vanilla,
    Mode::Fast(Landing::TickAligned),
    Mode::Fast(Landing::Free),
];

#[derive(Clone, Copy, Default)]
struct Keys {
    forward: bool,
    sprint: bool,
    sneak: bool,
    jump: bool,
    yaw: f32,
}

impl Keys {
    fn input(self, jump: bool) -> MoveInput {
        MoveInput {
            forward: self.forward,
            sprint: self.sprint,
            sneak: self.sneak,
            jump,
            yaw: self.yaw,
            ..MoveInput::default()
        }
    }
}

const WALK: Keys = Keys {
    forward: true,
    sprint: false,
    sneak: false,
    jump: false,
    yaw: 0.0,
};
const SPRINT: Keys = Keys {
    sprint: true,
    ..WALK
};
const SNEAK: Keys = Keys {
    sneak: true,
    ..WALK
};
const SPRINT_JUMP: Keys = Keys {
    jump: true,
    ..SPRINT
};

/// How the jump key is used.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Jump {
    /// As `Keys::jump` says, all the time.
    Held,
    /// Pressed on every step that starts on the ground and released in the air: a perfectly
    /// timed tap at each landing, so the cooldown always resets.
    TapOnLanding,
}

/// One step's outcome.
#[derive(Clone, Copy, Debug)]
struct Sample {
    pos: DVec3,
    vel: DVec3,
    on_ground: bool,
    collided_h: bool,
    jumped: bool,
    /// The 60 TPS bookkeeping after the step: tick phase, ground window, gate, floor, hold.
    phase: u8,
    window: u8,
    gate: bool,
    floor: bool,
    hold: bool,
}

struct Run {
    mode: Mode,
    samples: Vec<Sample>,
}

impl Run {
    fn steps_per_second(&self) -> f64 {
        20.0 * self.mode.steps_per_tick() as f64
    }

    /// The sample at the end of tick `t` (0-based).
    fn at_tick(&self, t: usize) -> &Sample {
        &self.samples[(t + 1) * self.mode.steps_per_tick() - 1]
    }

    fn ticks(&self) -> usize {
        self.samples.len() / self.mode.steps_per_tick()
    }

    /// The first tick at whose end the feet stand at height `y` or above, past `z`: the climb
    /// sampled at tick boundaries in every mode, so the modes compare like with like.
    fn tick_to_top(&self, y: f64, z: f64) -> Option<usize> {
        (0..self.ticks()).find(|&t| {
            let s = self.at_tick(t);
            s.on_ground && s.pos.y >= y - 1.0e-9 && s.pos.z >= z
        })
    }

    /// Steps until the feet are on the ground at height `y` or above, past `z`.
    fn time_to_top(&self, y: f64, z: f64) -> Option<f64> {
        self.samples
            .iter()
            .position(|s| s.on_ground && s.pos.y >= y - 1.0e-9 && s.pos.z >= z)
            .map(|i| (i + 1) as f64 / self.steps_per_second())
    }

    /// Steps with a horizontal collision before step `until`, in ticks of real time.
    fn stalled_ticks(&self, until: usize) -> f64 {
        self.samples[..until.min(self.samples.len())]
            .iter()
            .filter(|s| s.collided_h)
            .count() as f64
            / self.mode.steps_per_tick() as f64
    }

    fn jumps(&self, until: usize) -> usize {
        self.samples[..until.min(self.samples.len())]
            .iter()
            .filter(|s| s.jumped)
            .count()
    }
}

fn run(
    w: &World,
    mode: Mode,
    start: DVec3,
    keys: Keys,
    jump: Jump,
    ticks: usize,
    setup: &dyn Fn(&mut PhysicsState),
) -> Run {
    let mut s = PhysicsState::new_player(start);
    s.on_ground = true;
    setup(&mut s);
    if let Mode::Fast(landing) = mode {
        s.set_tick_rate(TickRate::Fast60);
        s.landing = landing;
    }
    // Standing still for a few ticks first, so every mode starts from its own resting state
    // (vanilla rests with `motionY = -0.0784` at its tick boundaries).
    let idle = MoveInput {
        yaw: keys.yaw,
        ..MoveInput::default()
    };
    for _ in 0..5 * mode.steps_per_tick() {
        tick_player(w, &mut s, &idle);
    }
    let mut samples = Vec::with_capacity(ticks * mode.steps_per_tick());
    for _ in 0..ticks * mode.steps_per_tick() {
        let pressed = match jump {
            Jump::Held => keys.jump,
            Jump::TapOnLanding => keys.jump && s.on_ground,
        };
        tick_player(w, &mut s, &keys.input(pressed));
        samples.push(Sample {
            pos: s.pos,
            vel: s.vel,
            on_ground: s.on_ground,
            collided_h: s.collided_horizontally,
            jumped: s.jump_ticks == mode.jump_mark(),
            phase: s.tick_phase,
            window: s.ground_window,
            gate: s.step_gate_y.is_some(),
            floor: s.tick_floor_y.is_some(),
            hold: s.y_hold.is_some(),
        });
    }
    Run { mode, samples }
}

fn no_setup(_: &mut PhysicsState) {}

fn pct(v: f64, base: f64) -> f64 {
    if base == 0.0 {
        if v == 0.0 {
            0.0
        } else {
            f64::INFINITY
        }
    } else {
        (v / base - 1.0) * 100.0
    }
}

/// The largest distance between vanilla's and a 60 TPS run's positions at the tick boundaries
/// of the first `ticks` ticks, and the first tick where they differ by more than `1e-9`.
fn tick_boundary_gap(vanilla: &Run, fast: &Run, ticks: usize) -> (f64, Option<usize>) {
    let mut worst = 0.0f64;
    let mut first = None;
    for t in 0..ticks.min(vanilla.ticks()).min(fast.ticks()) {
        let d = vanilla.at_tick(t).pos - fast.at_tick(t).pos;
        let gap = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
        if gap > 1.0e-9 && first.is_none() {
            first = Some(t);
        }
        worst = worst.max(gap);
    }
    (worst, first)
}

struct Scenario {
    name: &'static str,
    world: World,
    start: DVec3,
    keys: Keys,
    jump: Jump,
    ticks: usize,
    /// The climb is done when the feet stand at this height past this `z`.
    top: (f64, f64),
}

fn print_trace(name: &str, top: (f64, f64), runs: &[Run]) {
    println!("--- trace: {name} ---");
    let ticks = runs[0].ticks();
    for t in 0..ticks {
        let mut line = format!("t{t:>3}");
        for r in runs {
            let per = r.mode.steps_per_tick();
            for sub in 0..per {
                let s = &r.samples[t * per + sub];
                line.push_str(&format!(
                    " | {}{} z{:>8.4} y{:>8.4} vz{:>7.4} vy{:>7.4}{}{}{}{}",
                    r.mode.label().chars().next().unwrap(),
                    sub,
                    s.pos.z,
                    s.pos.y,
                    s.vel.z,
                    s.vel.y,
                    if s.on_ground { " G" } else { "  " },
                    if s.collided_h { "H" } else { " " },
                    if s.jumped { "J" } else { " " },
                    if per == 1 {
                        String::new()
                    } else {
                        format!(
                            " p{}w{}{}{}{}",
                            s.phase,
                            s.window,
                            if s.gate { "g" } else { "-" },
                            if s.floor { "f" } else { "-" },
                            if s.hold { "h" } else { "-" }
                        )
                    },
                ));
            }
        }
        println!("{line}");
        if runs
            .iter()
            .all(|r| r.at_tick(t).pos.z > top.1 + 2.0 && r.at_tick(t).on_ground)
        {
            break;
        }
    }
}

/// The measured scenes.
fn scenarios() -> Vec<Scenario> {
    let stairs = || staircase("oak_stairs", 12);
    let start = DVec3::new(0.5, FEET, 0.5);
    let top_stairs = (FEET + 12.0, f64::from(Z0 + 12) + 0.3);
    vec![
        Scenario {
            name: "stairs up: walk",
            world: stairs(),
            start,
            keys: WALK,
            jump: Jump::Held,
            ticks: 200,
            top: top_stairs,
        },
        Scenario {
            name: "stairs up: sprint",
            world: stairs(),
            start,
            keys: SPRINT,
            jump: Jump::Held,
            ticks: 200,
            top: top_stairs,
        },
        Scenario {
            name: "stairs up: sneak",
            world: stairs(),
            start,
            keys: SNEAK,
            jump: Jump::Held,
            ticks: 400,
            top: top_stairs,
        },
        Scenario {
            name: "stairs up: sprint-jump held",
            world: stairs(),
            start,
            keys: SPRINT_JUMP,
            jump: Jump::Held,
            ticks: 200,
            top: top_stairs,
        },
        Scenario {
            name: "stairs up: sprint-jump tapped",
            world: stairs(),
            start,
            keys: SPRINT_JUMP,
            jump: Jump::TapOnLanding,
            ticks: 200,
            top: top_stairs,
        },
        Scenario {
            name: "stairs up: walk-jump tapped",
            world: stairs(),
            start,
            keys: Keys { jump: true, ..WALK },
            jump: Jump::TapOnLanding,
            ticks: 200,
            top: top_stairs,
        },
        Scenario {
            name: "stairs up diagonal: sprint",
            world: stairs(),
            start,
            keys: Keys {
                yaw: -30.0,
                ..SPRINT
            },
            jump: Jump::Held,
            ticks: 200,
            top: top_stairs,
        },
        Scenario {
            name: "stairs up diagonal: sprint-jump tapped",
            world: stairs(),
            start,
            keys: Keys {
                yaw: -30.0,
                ..SPRINT_JUMP
            },
            jump: Jump::TapOnLanding,
            ticks: 200,
            top: top_stairs,
        },
        Scenario {
            name: "stairs down: walk",
            world: staircase_down("oak_stairs", 12),
            start: DVec3::new(0.5, FEET + 12.0, 0.5),
            keys: WALK,
            jump: Jump::Held,
            ticks: 200,
            top: (FEET, f64::from(Z0 + 12) + 0.3),
        },
        Scenario {
            name: "stairs down: sprint",
            world: staircase_down("oak_stairs", 12),
            start: DVec3::new(0.5, FEET + 12.0, 0.5),
            keys: SPRINT,
            jump: Jump::Held,
            ticks: 200,
            top: (FEET, f64::from(Z0 + 12) + 0.3),
        },
        Scenario {
            name: "stairs down: sprint-jump tapped",
            world: staircase_down("oak_stairs", 12),
            start: DVec3::new(0.5, FEET + 12.0, 0.5),
            keys: SPRINT_JUMP,
            jump: Jump::TapOnLanding,
            ticks: 200,
            top: (FEET, f64::from(Z0 + 12) + 0.3),
        },
        Scenario {
            name: "stairs down: sneak",
            world: staircase_down("oak_stairs", 12),
            start: DVec3::new(0.5, FEET + 12.0, 0.5),
            keys: SNEAK,
            jump: Jump::Held,
            ticks: 600,
            top: (FEET, f64::from(Z0 + 12) + 0.3),
        },
        Scenario {
            name: "slab ramp up: walk",
            world: slab_ramp(16),
            start,
            keys: WALK,
            jump: Jump::Held,
            ticks: 200,
            top: (FEET + 8.0, f64::from(Z0 + 16) + 0.3),
        },
        Scenario {
            name: "slab ramp up: sprint",
            world: slab_ramp(16),
            start,
            keys: SPRINT,
            jump: Jump::Held,
            ticks: 200,
            top: (FEET + 8.0, f64::from(Z0 + 16) + 0.3),
        },
        Scenario {
            name: "slab ramp up: sprint-jump tapped",
            world: slab_ramp(16),
            start,
            keys: SPRINT_JUMP,
            jump: Jump::TapOnLanding,
            ticks: 200,
            top: (FEET + 8.0, f64::from(Z0 + 16) + 0.3),
        },
        Scenario {
            name: "slab platform: sprint",
            world: platform(block("stone_slab", 0), 6),
            start,
            keys: SPRINT,
            jump: Jump::Held,
            ticks: 60,
            top: (FEET, f64::from(Z0 + 6) + 0.3),
        },
        Scenario {
            name: "carpet platform: sprint",
            world: platform(block("carpet", 0), 6),
            start,
            keys: SPRINT,
            jump: Jump::Held,
            ticks: 60,
            top: (FEET, f64::from(Z0 + 6) + 0.3),
        },
        Scenario {
            name: "snow layers (4): sprint",
            world: platform(block("snow_layer", 3), 6),
            start,
            keys: SPRINT,
            jump: Jump::Held,
            ticks: 60,
            top: (FEET, f64::from(Z0 + 6) + 0.3),
        },
        Scenario {
            name: "trapdoor platform: sprint",
            world: platform(block("trapdoor", 0), 6),
            start,
            keys: SPRINT,
            jump: Jump::Held,
            ticks: 60,
            top: (FEET, f64::from(Z0 + 6) + 0.3),
        },
        Scenario {
            name: "soul sand platform: sprint",
            world: platform(block("soul_sand", 0), 6),
            start,
            keys: SPRINT,
            jump: Jump::Held,
            ticks: 80,
            top: (FEET, f64::from(Z0 + 6) + 0.3),
        },
        Scenario {
            name: "farmland platform: sprint",
            world: platform(block("farmland", 0), 6),
            start,
            keys: SPRINT,
            jump: Jump::Held,
            ticks: 60,
            top: (FEET, f64::from(Z0 + 6) + 0.3),
        },
        Scenario {
            name: "slab then full block: walk",
            world: slab_then(block("stone", 0), 8),
            start,
            keys: WALK,
            jump: Jump::Held,
            ticks: 80,
            top: (FEET + 1.0, f64::from(Z0 + 2) + 0.3),
        },
        Scenario {
            name: "slab then fence: sprint-jump tapped",
            world: slab_then(block("fence", 0), 8),
            start,
            keys: SPRINT_JUMP,
            jump: Jump::TapOnLanding,
            ticks: 80,
            top: (FEET + 1.5, f64::from(Z0 + 2) + 0.3),
        },
        Scenario {
            name: "slab then wall: sprint-jump tapped",
            world: slab_then(block("cobblestone_wall", 0), 8),
            start,
            keys: SPRINT_JUMP,
            jump: Jump::TapOnLanding,
            ticks: 80,
            top: (FEET + 1.5, f64::from(Z0 + 2) + 0.3),
        },
        Scenario {
            name: "jump onto a slab platform: sprint-jump",
            world: platform(block("stone_slab", 0), 6),
            start,
            keys: SPRINT_JUMP,
            jump: Jump::Held,
            ticks: 60,
            top: (FEET, f64::from(Z0 + 6) + 0.3),
        },
        Scenario {
            name: "jump onto a full block: sprint-jump",
            world: platform(block("stone", 0), 6),
            start,
            keys: SPRINT_JUMP,
            jump: Jump::Held,
            ticks: 60,
            top: (FEET + 1.0, f64::from(Z0) + 0.3),
        },
        Scenario {
            name: "jump onto a stair row: sprint-jump",
            world: staircase("oak_stairs", 1),
            start,
            keys: SPRINT_JUMP,
            jump: Jump::Held,
            ticks: 60,
            top: (FEET + 1.0, f64::from(Z0 + 1) + 0.3),
        },
        Scenario {
            name: "head-hitter (2 high): sprint-jump held",
            world: ceiling(2),
            start,
            keys: SPRINT_JUMP,
            jump: Jump::Held,
            ticks: 200,
            top: (FEET, f64::from(Z0 + 30)),
        },
        Scenario {
            name: "head-hitter (2 high): sprint-jump tapped",
            world: ceiling(2),
            start,
            keys: SPRINT_JUMP,
            jump: Jump::TapOnLanding,
            ticks: 200,
            top: (FEET, f64::from(Z0 + 30)),
        },
        Scenario {
            name: "walk into a fence row (1.5)",
            world: platform(block("fence", 0), 3),
            start,
            keys: WALK,
            jump: Jump::Held,
            ticks: 40,
            top: (FEET + 1.5, f64::from(Z0) + 0.3),
        },
        Scenario {
            name: "sprint-jump into a wall row (1.5)",
            world: platform(block("cobblestone_wall", 0), 3),
            start,
            keys: SPRINT_JUMP,
            jump: Jump::Held,
            ticks: 40,
            top: (FEET + 1.5, f64::from(Z0) + 0.3),
        },
    ]
}

#[test]
fn step_ups_measured() {
    let mut scenarios = scenarios();
    let trace = std::env::var("STEP_TRACE").ok();
    println!(
        "{:<42} {:>7} {:>7} {:>7} | {:>6} {:>6} {:>7} | {:>6} {:>6} | {:>5} {:>5} | {:>8} {:>8} | {:>8} {:>8} {:>4}",
        "scenario",
        "v s",
        "60 s",
        "diff%",
        "v b/s",
        "60 b/s",
        "diff%",
        "v j/m",
        "60 j/m",
        "v st",
        "60 st",
        "sub s",
        "free s",
        "60 gap",
        "free gap",
        "at"
    );
    let mut failures = Vec::new();
    for sc in &mut scenarios {
        let runs: Vec<Run> = MODES
            .iter()
            .map(|&m| {
                run(
                    &sc.world, m, sc.start, sc.keys, sc.jump, sc.ticks, &no_setup,
                )
            })
            .collect();
        let top: Vec<Option<usize>> = runs
            .iter()
            .map(|r| r.tick_to_top(sc.top.0, sc.top.1))
            .collect();
        let seconds = |t: Option<usize>| t.map(|t| (t + 1) as f64 / 20.0);
        let steps = |r: &Run, t: Option<usize>| {
            t.map_or(r.samples.len(), |t| (t + 1) * r.mode.steps_per_tick())
        };
        let speed = |r: &Run, t: Option<usize>| {
            t.map(|t| {
                let d = r.at_tick(t).pos - sc.start;
                (d.x * d.x + d.z * d.z).sqrt() / ((t + 1) as f64 / 20.0)
            })
        };
        let per_minute = |r: &Run, t: Option<usize>| {
            t.map(|t| r.jumps(steps(r, Some(t))) as f64 * 60.0 / ((t + 1) as f64 / 20.0))
        };
        let [v, a, f] = [&runs[0], &runs[1], &runs[2]];
        let horizon = top[0].map_or(sc.ticks, |t| t + 6);
        let gaps = [
            tick_boundary_gap(v, a, horizon),
            tick_boundary_gap(v, f, horizon),
        ];
        let show = |x: Option<f64>, digits: usize| {
            x.map_or("never".to_owned(), |x| format!("{x:.digits$}"))
        };
        let diff = |x: Option<f64>, base: Option<f64>| match (x, base) {
            (Some(x), Some(b)) => format!("{:+.3}", pct(x, b)),
            _ => "-".to_owned(),
        };
        // The aligned run's first sub-tick on the top, for the finer landing it shows.
        let sub = a
            .time_to_top(sc.top.0, sc.top.1)
            .map_or("never".to_owned(), |t| format!("{t:.4}"));
        println!(
            "{:<42} {:>7} {:>7} {:>7} | {:>6} {:>6} {:>7} | {:>6} {:>6} | {:>5.2} {:>5.2} | {:>8} {:>8} | {:>8.5} {:>8.5} {:>4}",
            sc.name,
            show(seconds(top[0]), 2),
            show(seconds(top[1]), 2),
            diff(seconds(top[1]), seconds(top[0])),
            show(speed(v, top[0]), 3),
            show(speed(a, top[1]), 3),
            diff(speed(a, top[1]), speed(v, top[0])),
            show(per_minute(v, top[0]), 1),
            show(per_minute(a, top[1]), 1),
            v.stalled_ticks(steps(v, top[0])),
            a.stalled_ticks(steps(a, top[1])),
            sub,
            show(seconds(top[2]), 2),
            gaps[0].0,
            gaps[1].0,
            gaps[0].1.map_or("-".to_owned(), |t| t.to_string()),
        );
        if trace.as_deref() == Some(sc.name) {
            print_trace(sc.name, sc.top, &runs);
        }
        // The tick-aligned mode, the one the client runs, must be vanilla at every tick
        // boundary: the same climb, speed, jumps and stalls follow.
        if gaps[0].0 > 1.0e-9 {
            failures.push(format!(
                "{}: {:.6} b from vanilla at tick {}",
                sc.name,
                gaps[0].0,
                gaps[0].1.unwrap_or(0)
            ));
        }
        if top[0] != top[1] || v.jumps(steps(v, top[0])) != a.jumps(steps(a, top[1])) {
            failures.push(format!("{}: a different climb", sc.name));
        }
    }
    assert!(
        failures.is_empty(),
        "the 60 TPS step-ups differ from vanilla: {failures:#?}"
    );
}

/// One obstacle row at `Z0`, `depth` blocks deep, run into from a range of start points.
fn swept(name: &str, w: &World, keys: Keys, jump: Jump, ticks: usize) -> (usize, usize, f64) {
    let mut differ = 0;
    let mut runs = 0;
    let mut worst = 0.0f64;
    for (i, yaw) in (0..40).flat_map(|i| [0.0f32, -30.0, 45.0].map(|yaw| (i, yaw))) {
        let keys = Keys { yaw, ..keys };
        let start = DVec3::new(0.5, FEET, 0.5 - f64::from(i) * 0.05);
        let v = run(w, Mode::Vanilla, start, keys, jump, ticks, &no_setup);
        let a = run(
            w,
            Mode::Fast(Landing::TickAligned),
            start,
            keys,
            jump,
            ticks,
            &no_setup,
        );
        let (gap, first) = tick_boundary_gap(&v, &a, ticks);
        runs += 1;
        if let Some(first) = first {
            differ += 1;
            if std::env::var("STEP_SWEEP").as_deref() == Ok(name) {
                println!(
                    "  {name}: start z {:.2} yaw {yaw}: gap {gap:.4} from t{first}",
                    start.z
                );
                if std::env::var("STEP_SWEEP_AT").as_deref() == Ok(&format!("{:.2}", start.z)) {
                    print_trace(name, (FEET, 1.0e9), &[v, a]);
                }
            }
        }
        worst = worst.max(gap);
    }
    (differ, runs, worst)
}

#[test]
fn step_ups_swept_over_start_points() {
    let cases: Vec<(&str, World, Keys, Jump)> = vec![
        (
            "sprint-jump onto a full block",
            platform(block("stone", 0), 4),
            SPRINT_JUMP,
            Jump::Held,
        ),
        (
            "sprint-jump onto a slab",
            platform(block("stone_slab", 0), 4),
            SPRINT_JUMP,
            Jump::Held,
        ),
        (
            "sprint-jump onto stairs",
            staircase("oak_stairs", 1),
            SPRINT_JUMP,
            Jump::Held,
        ),
        (
            "sprint-jump onto a fence",
            slab_then(block("fence", 0), 3),
            SPRINT_JUMP,
            Jump::TapOnLanding,
        ),
        (
            "sprint-jump over 3 snow layers",
            platform(block("snow_layer", 2), 4),
            SPRINT_JUMP,
            Jump::Held,
        ),
        (
            "sprint-jump onto 7 snow layers",
            platform(block("snow_layer", 6), 4),
            SPRINT_JUMP,
            Jump::Held,
        ),
        (
            "walk-jump onto a full block",
            platform(block("stone", 0), 4),
            Keys { jump: true, ..WALK },
            Jump::Held,
        ),
        (
            "sprint off a full block",
            staircase_down("stone", 1),
            SPRINT,
            Jump::Held,
        ),
        (
            "sprint-jump off a full block",
            staircase_down("stone", 1),
            SPRINT_JUMP,
            Jump::Held,
        ),
        (
            "sprint-jump down stairs",
            staircase_down("oak_stairs", 4),
            SPRINT_JUMP,
            Jump::TapOnLanding,
        ),
        (
            "sprint-jump up a slab ramp",
            slab_ramp(6),
            SPRINT_JUMP,
            Jump::TapOnLanding,
        ),
        (
            "sprint-jump under a 2-high ceiling",
            ceiling(2),
            SPRINT_JUMP,
            Jump::Held,
        ),
        (
            "sprint-jump under a 3-high ceiling",
            ceiling(3),
            SPRINT_JUMP,
            Jump::Held,
        ),
        (
            "sneak off a full block",
            staircase_down("stone", 1),
            SNEAK,
            Jump::Held,
        ),
        (
            "sneak-jump onto a full block",
            platform(block("stone", 0), 4),
            Keys {
                jump: true,
                ..SNEAK
            },
            Jump::Held,
        ),
        (
            "walk up stairs",
            staircase("oak_stairs", 3),
            WALK,
            Jump::Held,
        ),
        (
            "sprint down stairs",
            staircase_down("oak_stairs", 3),
            SPRINT,
            Jump::Held,
        ),
    ];
    println!("{:<36} {:>8} {:>10}", "obstacle", "differ", "worst gap");
    let mut failures = Vec::new();
    for (name, w, keys, jump) in &cases {
        let (differ, runs, worst) = swept(name, w, *keys, *jump, 60);
        println!("{name:<36} {differ:>3}/{runs:<4} {worst:>10.5}");
        if differ > 0 {
            failures.push(format!("{name}: {differ} of {runs} start points"));
        }
    }
    assert!(
        failures.is_empty(),
        "the 60 TPS mode leaves vanilla's tick boundaries on: {failures:#?}"
    );
}

/// A knockback that arrives between two sub-ticks of a tick starts its own arc: the tick's plan,
/// made from the motion before it, neither holds the player down nor cancels the rise, even in
/// front of a carpet or a wall, where a sub-tick's move and the tick's meet the blocks
/// differently.
#[test]
fn knockback_between_sub_ticks_is_not_eaten() {
    let mut wall = floor();
    fill(
        &mut wall,
        (-HALF_WIDTH, 64, Z0),
        (HALF_WIDTH, 66, Z0 + 2),
        block("stone", 0),
    );
    let carpet = platform(block("carpet", 0), 1);
    for (w, scene) in [(&wall, "wall"), (&carpet, "carpet")] {
        for kick in [DVec3::new(0.0, 0.4, -0.4), DVec3::new(0.0, 0.4, 0.4)] {
            for (keys, label) in [(WALK, "walking"), (Keys::default(), "standing")] {
                for phase in 0..3 {
                    let start = DVec3::new(0.5, FEET, f64::from(Z0) - 0.35);
                    let mut s = PhysicsState::new_player(start);
                    s.on_ground = true;
                    s.set_tick_rate(TickRate::Fast60);
                    for _ in 0..15 + phase {
                        tick_player(w, &mut s, &Keys::default().input(false));
                    }
                    let y0 = s.pos.y;
                    s.vel = kick;
                    let mut ys = Vec::new();
                    for _ in 0..6 {
                        tick_player(w, &mut s, &keys.input(false));
                        ys.push(s.pos.y - y0);
                    }
                    assert!(
                        ys.windows(2).all(|p| p[1] > p[0]) && ys[0] > 0.0,
                        "{scene}, {label}, kick {kick:?} after sub-tick {phase}: the rise {ys:?}"
                    );
                }
            }
        }
    }
}

/// A teleport between sub-ticks ends the tick's plan. Ten blocks up, facing a wall, the next
/// sub-tick's step-up retry must not start where the tick started, on the open floor below.
#[test]
fn a_teleport_between_sub_ticks_ends_the_tick_plan() {
    let mut w = floor();
    let stone = block("stone", 0);
    let up = 10;
    fill(
        &mut w,
        (-HALF_WIDTH, 63 + up, -16),
        (HALF_WIDTH, 63 + up, Z0 - 1),
        stone,
    );
    fill(
        &mut w,
        (-HALF_WIDTH, 64 + up, Z0),
        (HALF_WIDTH, 66 + up, Z0 + 2),
        stone,
    );
    for phase in 0..3 {
        let mut s = PhysicsState::new_player(DVec3::new(0.5, FEET, 0.5));
        s.on_ground = true;
        s.set_tick_rate(TickRate::Fast60);
        for _ in 0..15 + phase {
            tick_player(&w, &mut s, &WALK.input(false));
        }
        let to = DVec3::new(0.5, FEET + f64::from(up), f64::from(Z0) - 0.31);
        s.set_position(to);
        for k in 0..9 {
            tick_player(&w, &mut s, &WALK.input(false));
            assert!(
                s.pos.y == to.y && s.pos.z < f64::from(Z0) - 0.29,
                "after sub-tick {phase}, step {k}: at {:?}",
                s.pos
            );
        }
    }
}

/// What a server's move check made of one run's packets.
#[derive(Default)]
struct Verdict {
    /// Packets that carried a position.
    moves: usize,
    /// "moved wrongly": the server's own move ended further than the threshold from the packet.
    wrong: usize,
    /// Moves the server would have sent back ("moved too quickly" included).
    sent_back: usize,
    /// The largest squared horizontal distance between the packet and the server's move.
    worst_sq: f64,
    /// Checked moves whose step-up gate was open on the server, and of those, the ones the
    /// packet's own ground flag would have left closed (the server's player tick opened them).
    gate_open: usize,
    gate_opened_by_tick: usize,
}

/// The server's copy of the player, as far as its move check reads it.
struct ServerPlayer {
    pos: DVec3,
    motion: DVec3,
    on_ground: bool,
}

impl ServerPlayer {
    /// `Entity.move` on the copy with its bookkeeping: an axis that collides loses its motion
    /// (`onLanded` cancels Y on the blocks of these scenes) and the ground flag is the move's.
    /// Returns where the move ends.
    fn moved(&mut self, w: &World, delta: DVec3, sneaking: bool) -> DVec3 {
        let mut bb = PhysicsState::new_player(self.pos).aabb();
        let r = mc_physics::move_entity_with_entities_full(
            w,
            &mut bb,
            delta,
            0.6,
            self.on_ground,
            sneaking,
            &[],
        );
        if r.applied.x != delta.x {
            self.motion.x = 0.0;
        }
        if r.applied.z != delta.z {
            self.motion.z = 0.0;
        }
        if r.collided_vertically {
            self.motion.y = 0.0;
        }
        self.on_ground = r.on_ground;
        DVec3::new(
            (bb.min.x + bb.max.x) / 2.0,
            bb.min.y,
            (bb.min.z + bb.max.z) / 2.0,
        )
    }

    /// java: `EntityPlayerMP.onUpdateEntity()`, the player tick the server runs for every flying
    /// packet before its check, with no input: the motion moves the copy from where the last
    /// packet put it, which is then put back, so all it leaves is the motion and the ground flag,
    /// the gate of the check's step-up. Every block of these scenes has the default
    /// slipperiness, 0.6.
    fn tick(&mut self, w: &World, sneaking: bool) {
        for m in [&mut self.motion.x, &mut self.motion.y, &mut self.motion.z] {
            if m.abs() < 0.005 {
                *m = 0.0;
            }
        }
        let f4 = if self.on_ground {
            0.6f32 * 0.91
        } else {
            0.91f32
        };
        let at = self.pos;
        self.moved(w, self.motion, sneaking);
        self.pos = at;
        self.motion.y -= 0.08;
        self.motion.y *= f64::from(0.98f32);
        self.motion.x *= f64::from(f4);
        self.motion.z *= f64::from(f4);
    }
}

/// Whether the player's box at `pos`, shrunk by `0.0625`, is clear of every block. java:
/// `worldserver.getCollidingBoundingBoxes(player, box.contract(f3, f3, f3)).isEmpty()`.
fn clear_at(w: &World, pos: DVec3) -> bool {
    let bb = PhysicsState::new_player(pos)
        .aabb()
        .contract(0.0625, 0.0625, 0.0625);
    let mut boxes = Vec::new();
    mc_physics::collision_boxes_in(w, &bb, &mut boxes);
    boxes.is_empty()
}

/// The 1.8 server's move check (java: `NetHandlerPlayServer.processPlayer`), replayed on the
/// packets a run sent, each with the sprint state the client had sent with it. For every flying
/// packet the server first ticks its copy of the player ([`ServerPlayer::tick`]). For a packet
/// with a position it then lets a grounded copy that the packet says left the ground jump
/// (`jump()`), and moves the copy from where the last packet put it by the packet's delta, with
/// vanilla's sweep and the copy's ground flag as the step-up gate; it compares X and Z with the
/// packet (Y is dropped: `d12 > -0.5D || d12 < 0.5D` always holds). Above `threshold` (squared;
/// vanilla's `0.0625`, which a server may raise) the move is "wrong", and a move that is wrong or
/// leaves the box in a block, when it was not in one, is sent back, as is one "too quick"
/// (`d15 - d14 > 100.0D`). The server then takes the packet's position and ground flag either
/// way.
fn server_replay(
    w: &World,
    start: DVec3,
    packets: &[(Outbound, bool)],
    sneaking: bool,
    yaw: f32,
    threshold: f64,
) -> Verdict {
    let mut verdict = Verdict::default();
    let mut server = ServerPlayer {
        pos: start,
        motion: DVec3::ZERO,
        on_ground: true,
    };
    let mut last_ground = true;
    for &(packet, sprinting) in packets {
        let (to, ground) = match packet {
            Outbound::Position { pos, on_ground }
            | Outbound::PositionLook { pos, on_ground, .. } => (Some(pos), on_ground),
            Outbound::Look { on_ground, .. } | Outbound::Ground { on_ground } => (None, on_ground),
        };
        server.tick(w, sneaking);
        let Some(to) = to else {
            server.on_ground = ground;
            last_ground = ground;
            continue;
        };
        verdict.moves += 1;
        let delta = to - server.pos;
        let too_quick = delta.length_squared() - server.motion.length_squared() > 100.0;
        let was_clear = clear_at(w, server.pos);
        if server.on_ground && !ground && delta.y > 0.0 {
            // java: `jump()`, motion 0.42 up and the sprint's 0.2 boost.
            server.motion.y = f64::from(0.42f32);
            if sprinting {
                let f = f64::from(yaw).to_radians();
                server.motion.x -= f.sin() * 0.2;
                server.motion.z += f.cos() * 0.2;
            }
        }
        if server.on_ground && (delta.x != 0.0 || delta.z != 0.0) {
            verdict.gate_open += 1;
            if !last_ground {
                verdict.gate_opened_by_tick += 1;
            }
        }
        let end = server.moved(w, delta, sneaking);
        server.on_ground = ground;
        last_ground = ground;
        let dx = to.x - end.x;
        let dz = to.z - end.z;
        let sq = dx * dx + dz * dz;
        verdict.worst_sq = verdict.worst_sq.max(sq);
        let wrong = sq > threshold;
        if wrong {
            verdict.wrong += 1;
        }
        server.pos = to;
        if too_quick || was_clear && (wrong || !clear_at(w, server.pos)) {
            verdict.sent_back += 1;
        }
    }
    verdict
}

/// The packets one run sends, each with the client's sprint state after the step that sent it:
/// [`run`]'s inputs through the client's own predictor.
fn packets(w: &World, mode: Mode, sc: &Scenario) -> Vec<(Outbound, bool)> {
    let mut s = PhysicsState::new_player(sc.start);
    s.on_ground = true;
    let mut predictor = Predictor::new(s);
    if let Mode::Fast(landing) = mode {
        predictor.set_tick_rate(TickRate::Fast60);
        predictor.state.landing = landing;
    }
    let idle = MoveInput {
        yaw: sc.keys.yaw,
        ..MoveInput::default()
    };
    let mut out = Vec::new();
    for _ in 0..5 * mode.steps_per_tick() {
        let packet = predictor.tick(w, &idle);
        out.push((packet, predictor.state.sprinting));
    }
    for _ in 0..sc.ticks * mode.steps_per_tick() {
        let pressed = match sc.jump {
            Jump::Held => sc.keys.jump,
            Jump::TapOnLanding => sc.keys.jump && predictor.state.on_ground,
        };
        let packet = predictor.tick(w, &sc.keys.input(pressed));
        out.push((packet, predictor.state.sprinting));
    }
    out
}

/// Every scene's packets pass the server's move check at vanilla's threshold, at 60 TPS (one
/// packet per sub-tick) as at 20; a lenient threshold of 1 changes nothing.
#[test]
fn a_stock_server_accepts_the_step_ups() {
    println!(
        "{:<42} {:>6} {:>6} {:>6} {:>10} {:>9} | {:>6} {:>6} {:>6} {:>10} {:>9}",
        "scenario",
        "v pkts",
        "wrong",
        "back",
        "worst",
        "gate/tick",
        "60 pkts",
        "wrong",
        "back",
        "worst",
        "gate/tick"
    );
    let mut failures = Vec::new();
    for sc in scenarios() {
        let mut row = format!("{:<42}", sc.name);
        for mode in [Mode::Vanilla, Mode::Fast(Landing::TickAligned)] {
            let sent = packets(&sc.world, mode, &sc);
            let replay = |threshold| {
                server_replay(
                    &sc.world,
                    sc.start,
                    &sent,
                    sc.keys.sneak,
                    sc.keys.yaw,
                    threshold,
                )
            };
            let stock = replay(0.0625);
            let lenient = replay(1.0);
            row.push_str(&format!(
                " {:>6} {:>6} {:>6} {:>10.2e} {:>9} |",
                stock.moves,
                stock.wrong,
                stock.sent_back,
                stock.worst_sq.sqrt(),
                format!("{}/{}", stock.gate_open, stock.gate_opened_by_tick)
            ));
            if stock.wrong + stock.sent_back + lenient.sent_back > 0 {
                failures.push(format!(
                    "{} ({}): {} wrong, {} sent back",
                    sc.name,
                    mode.label(),
                    stock.wrong,
                    stock.sent_back
                ));
            }
        }
        println!("{row}");
    }
    assert!(failures.is_empty(), "the server sends back: {failures:#?}");
}

/// The replayed check has teeth: a move into a wall is wrong and sent back, a move along it is
/// not.
#[test]
fn the_replayed_move_check_sends_back_a_move_into_a_wall() {
    let w = platform(block("stone", 0), 2);
    let start = DVec3::new(0.5, FEET, f64::from(Z0) - 0.31);
    let standing = (Outbound::Ground { on_ground: true }, false);
    let to = |d: DVec3| {
        (
            Outbound::Position {
                pos: start + d,
                on_ground: true,
            },
            false,
        )
    };
    let into = [standing, standing, to(DVec3::new(0.0, 0.0, 0.4))];
    let along = [standing, standing, to(DVec3::new(0.4, 0.0, 0.0))];
    let v = server_replay(&w, start, &into, false, 0.0, 0.0625);
    assert_eq!((v.moves, v.wrong, v.sent_back), (1, 1, 1));
    let v = server_replay(&w, start, &along, false, 0.0, 0.0625);
    assert_eq!((v.moves, v.wrong, v.sent_back), (1, 0, 0));
}
