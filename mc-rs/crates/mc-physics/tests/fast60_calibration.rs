//! Calibration of the 60 TPS mode against vanilla.
//!
//! Every metric is measured with today's vanilla physics and with [`TickRate::Fast60`] under
//! both landing rules, on the same flat world and the same inputs, and printed as a table (run
//! with `--nocapture`). The default rule, [`Landing::TickAligned`], must match vanilla within
//! ±1% on every metric except the ones marked as deliberate differences, which say why.
//! [`Landing::Free`] is the alternative and is only reported.

use mc_data::{block_by_name, BlockState};
use mc_math::{BlockPos, DVec3};
use mc_physics::{tick_player, Landing, MoveInput, PhysicsState, TickRate};
use mc_world::World;

const FLOOR_Y: i32 = 63;
const FEET: f64 = 64.0;

/// java: the Speed potion's `generic.movementSpeed` modifier, operation 2, per level.
const SPEED_PER_LEVEL: f64 = 0.200_000_002_980_232_24;

/// A stone strip along +Z, wide enough for knockback and long enough for a minute of jumping.
fn floor() -> World {
    let stone = BlockState::new(block_by_name("stone").unwrap(), 0);
    let mut w = World::new();
    mc_physics::scene::fill(
        &mut w,
        BlockPos::new(-8, FLOOR_Y, -16),
        BlockPos::new(8, FLOOR_Y, 1400),
        stone,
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

    /// The value `jump_ticks` has right after a jump.
    fn jump_mark(self) -> i32 {
        match self {
            Mode::Vanilla => 10,
            Mode::Fast(_) => 30,
        }
    }
}

const MODES: [Mode; 3] = [
    Mode::Vanilla,
    Mode::Fast(Landing::TickAligned),
    Mode::Fast(Landing::Free),
];

struct Sim<'w> {
    w: &'w World,
    mode: Mode,
    s: PhysicsState,
    steps: usize,
    jumps: usize,
}

impl<'w> Sim<'w> {
    fn new(w: &'w World, mode: Mode, setup: impl FnOnce(&mut PhysicsState)) -> Self {
        let mut s = PhysicsState::new_player(DVec3::new(0.5, FEET, 0.5));
        s.on_ground = true;
        setup(&mut s);
        if let Mode::Fast(landing) = mode {
            s.set_tick_rate(TickRate::Fast60);
            s.landing = landing;
        }
        Sim {
            w,
            mode,
            s,
            steps: 0,
            jumps: 0,
        }
    }

    fn step(&mut self, input: &MoveInput) {
        tick_player(self.w, &mut self.s, input);
        self.steps += 1;
        if self.s.jump_ticks == self.mode.jump_mark() {
            self.jumps += 1;
        }
    }

    /// One vanilla tick of real time: one step, or three sub-ticks.
    fn tick(&mut self, input: &MoveInput) {
        for _ in 0..self.mode.steps_per_tick() {
            self.step(input);
        }
    }

    fn ticks(&mut self, n: usize, input: &MoveInput) {
        for _ in 0..n {
            self.tick(input);
        }
    }

    fn steps_per_second(&self) -> f64 {
        20.0 * self.mode.steps_per_tick() as f64
    }
}

#[derive(Clone, Copy, Default)]
struct Keys {
    forward: bool,
    left: bool,
    sprint: bool,
    sneak: bool,
    jump: bool,
    yaw: f32,
}

impl Keys {
    fn input(self) -> MoveInput {
        MoveInput {
            forward: self.forward,
            left: self.left,
            sprint: self.sprint,
            sneak: self.sneak,
            jump: self.jump,
            yaw: self.yaw,
            ..MoveInput::default()
        }
    }
}

const IDLE: Keys = Keys {
    forward: false,
    left: false,
    sprint: false,
    sneak: false,
    jump: false,
    yaw: 0.0,
};
const WALK: Keys = Keys {
    forward: true,
    ..IDLE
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
const JUMP: Keys = Keys { jump: true, ..IDLE };
/// Strafing left at yaw 90 moves along +Z.
const STRAFE: Keys = Keys {
    left: true,
    yaw: 90.0,
    ..IDLE
};

fn horizontal(d: DVec3) -> f64 {
    (d.x * d.x + d.z * d.z).sqrt()
}

fn no_setup(_: &mut PhysicsState) {}

fn speed_level(level: u8) -> impl Fn(&mut PhysicsState) {
    move |s: &mut PhysicsState| {
        s.movement_speed =
            mc_physics::state::WALK_SPEED * (1.0 + SPEED_PER_LEVEL * f64::from(level));
    }
}

fn jump_boost(level: u8) -> impl Fn(&mut PhysicsState) {
    move |s: &mut PhysicsState| s.jump_boost = Some(level as i8 - 1)
}

/// Blocks per second once the speed has settled.
fn top_speed(w: &World, mode: Mode, keys: Keys, setup: &dyn Fn(&mut PhysicsState)) -> f64 {
    let mut sim = Sim::new(w, mode, setup);
    let input = keys.input();
    sim.ticks(100, &input);
    let p0 = sim.s.pos;
    sim.ticks(100, &input);
    horizontal(sim.s.pos - p0) / 100.0 * 20.0
}

/// Holding sprint, forward and jump: average speed (blocks per second) and jumps per minute.
fn sprint_jumping(
    w: &World,
    mode: Mode,
    keys: Keys,
    setup: &dyn Fn(&mut PhysicsState),
) -> (f64, f64) {
    let mut sim = Sim::new(w, mode, setup);
    let input = keys.input();
    sim.ticks(60, &input);
    let p0 = sim.s.pos;
    let j0 = sim.jumps;
    sim.ticks(1200, &input);
    (
        horizontal(sim.s.pos - p0) / 1200.0 * 20.0,
        (sim.jumps - j0) as f64,
    )
}

struct Arc {
    /// Highest point above the start, sampled every step.
    apex: f64,
    /// Highest point sampled at tick boundaries only (vanilla's sampling).
    apex_ticks: f64,
    /// Seconds from the hit or take-off until on the ground again.
    air_time: f64,
    /// Horizontal distance at that moment.
    landing_distance: f64,
    /// Horizontal distance two seconds after the start, the slide included.
    distance_2s: f64,
}

/// A single jump from standing (jump held for one tick), or a knockback velocity applied at a
/// tick boundary to a player standing (`airborne == false`) or one block up in the air.
fn arc(
    w: &World,
    mode: Mode,
    kick: Option<DVec3>,
    airborne: bool,
    setup: &dyn Fn(&mut PhysicsState),
) -> Arc {
    let mut sim = Sim::new(w, mode, |s| {
        setup(s);
        if airborne {
            s.set_position(DVec3::new(0.5, FEET + 1.0, 0.5));
            s.on_ground = false;
        }
    });
    let idle = IDLE.input();
    if !airborne {
        sim.ticks(5, &idle);
    }
    let p0 = sim.s.pos;
    let start = sim.steps;
    let mut first = true;
    let mut apex = 0.0f64;
    let mut apex_ticks = 0.0f64;
    let mut landed: Option<(f64, f64)> = None;
    let per_tick = sim.mode.steps_per_tick();
    for _ in 0..40 {
        for sub in 0..per_tick {
            let input = match kick {
                None if first => JUMP.input(),
                _ => idle,
            };
            if first && sub == 0 {
                if let Some(v) = kick {
                    // java: S12 assigns the motion between ticks.
                    sim.s.vel = v;
                }
            }
            sim.step(&input);
            if sub + 1 == per_tick {
                first = false;
            }
            let rise = sim.s.pos.y - p0.y;
            apex = apex.max(rise);
            if sub + 1 == per_tick {
                apex_ticks = apex_ticks.max(rise);
            }
            if landed.is_none() && sim.s.on_ground && sim.steps - start > 1 {
                landed = Some((
                    (sim.steps - start) as f64 / sim.steps_per_second(),
                    horizontal(sim.s.pos - p0),
                ));
            }
        }
    }
    let (air_time, landing_distance) = landed.expect("lands within two seconds");
    Arc {
        apex,
        apex_ticks,
        air_time,
        landing_distance,
        distance_2s: horizontal(sim.s.pos - p0),
    }
}

/// From top sprint speed, release every key `extra` sub-ticks into a tick: the distance to a
/// standstill.
fn stopping(w: &World, mode: Mode, keys: Keys, extra: usize) -> f64 {
    let mut sim = Sim::new(w, mode, no_setup);
    let input = keys.input();
    sim.ticks(100, &input);
    for _ in 0..extra {
        sim.step(&input);
    }
    let p0 = sim.s.pos;
    sim.ticks(60, &IDLE.input());
    horizontal(sim.s.pos - p0)
}

/// From standing, distance covered after `ticks` ticks of holding `keys`.
fn from_rest(w: &World, mode: Mode, keys: Keys, ticks: usize) -> f64 {
    let mut sim = Sim::new(w, mode, no_setup);
    sim.ticks(5, &IDLE.input());
    let p0 = sim.s.pos;
    sim.ticks(ticks, &keys.input());
    horizontal(sim.s.pos - p0)
}

/// From top sprint speed, one tick holding jump: the horizontal distance of that tick and the
/// speed after it, relative to the sprint speed.
fn sprint_jump_take_off(w: &World, mode: Mode) -> (f64, f64) {
    let mut sim = Sim::new(w, mode, no_setup);
    sim.ticks(100, &SPRINT.input());
    let p0 = sim.s.pos;
    sim.ticks(1, &SPRINT.input());
    let sprint_step = horizontal(sim.s.pos - p0);
    let sprint_speed = horizontal(sim.s.vel);
    let p1 = sim.s.pos;
    sim.ticks(1, &SPRINT_JUMP.input());
    (
        horizontal(sim.s.pos - p1) / sprint_step,
        horizontal(sim.s.vel) / sprint_speed,
    )
}

struct Row {
    name: String,
    values: [f64; 3],
    /// Why FAST60 may differ from vanilla on this metric, if it may.
    deliberate: Option<&'static str>,
}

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

const FINER_LANDING: &str =
    "lands on the sub-tick the arc reaches the ground; vanilla only sees it at the next tick";
const FINER_SAMPLING: &str =
    "the highest sub-tick of the same arc; vanilla samples it three times less often";

#[test]
fn fast60_matches_vanilla() {
    let w = floor();
    let mut rows: Vec<Row> = Vec::new();
    let mut add = |name: &str, deliberate: Option<&'static str>, f: &dyn Fn(Mode) -> f64| {
        let values = MODES.map(f);
        rows.push(Row {
            name: name.to_owned(),
            values,
            deliberate,
        });
    };

    let none: &dyn Fn(&mut PhysicsState) = &no_setup;
    add("walk speed (b/s)", None, &|m| top_speed(&w, m, WALK, none));
    add("sprint speed (b/s)", None, &|m| {
        top_speed(&w, m, SPRINT, none)
    });
    add("sneak speed (b/s)", None, &|m| {
        top_speed(&w, m, SNEAK, none)
    });
    add("strafe speed (b/s)", None, &|m| {
        top_speed(&w, m, STRAFE, none)
    });
    for level in [1u8, 2] {
        let setup = speed_level(level);
        add(&format!("Speed {level} walk (b/s)"), None, &|m| {
            top_speed(&w, m, WALK, &setup)
        });
        add(&format!("Speed {level} sprint (b/s)"), None, &|m| {
            top_speed(&w, m, SPRINT, &setup)
        });
    }

    add("sprint-jump speed (b/s)", None, &|m| {
        sprint_jumping(&w, m, SPRINT_JUMP, none).0
    });
    add("sprint-jump jumps per minute", None, &|m| {
        sprint_jumping(&w, m, SPRINT_JUMP, none).1
    });
    add("jumps per minute, standing", None, &|m| {
        sprint_jumping(&w, m, JUMP, none).1
    });
    let speed2 = speed_level(2);
    add("Speed 2 sprint-jump speed (b/s)", None, &|m| {
        sprint_jumping(&w, m, SPRINT_JUMP, &speed2).0
    });
    add("jump tick distance / sprint tick", None, &|m| {
        sprint_jump_take_off(&w, m).0
    });
    add("speed after the jump tick / sprint", None, &|m| {
        sprint_jump_take_off(&w, m).1
    });

    for (label, setup) in [
        ("jump", None),
        ("Jump Boost 1 jump", Some(1u8)),
        ("Jump Boost 2 jump", Some(2u8)),
    ] {
        let boost = move |s: &mut PhysicsState| {
            if let Some(level) = setup {
                jump_boost(level)(s);
            }
        };
        add(&format!("{label}: apex at ticks (b)"), None, &|m| {
            arc(&w, m, None, false, &boost).apex_ticks
        });
        add(&format!("{label}: apex (b)"), Some(FINER_SAMPLING), &|m| {
            arc(&w, m, None, false, &boost).apex
        });
        add(
            &format!("{label}: air time (s)"),
            Some(FINER_LANDING),
            &|m| arc(&w, m, None, false, &boost).air_time,
        );
        add(&format!("{label}: jumps per minute"), None, &|m| {
            sprint_jumping(&w, m, JUMP, &boost).1
        });
    }

    add("walk stopping distance (b)", None, &|m| {
        stopping(&w, m, WALK, 0)
    });
    add("sprint stopping distance (b)", None, &|m| {
        stopping(&w, m, SPRINT, 0)
    });
    add("sprint stop, released 1 sub-tick in (b)", None, &|m| {
        stopping(&w, m, SPRINT, usize::from(m != Mode::Vanilla))
    });
    add("sprint stop, released 2 sub-ticks in (b)", None, &|m| {
        stopping(&w, m, SPRINT, if m == Mode::Vanilla { 0 } else { 2 })
    });
    add("strafe from rest, 0.25 s (b)", None, &|m| {
        from_rest(&w, m, STRAFE, 5)
    });
    add("strafe from rest, 0.5 s (b)", None, &|m| {
        from_rest(&w, m, STRAFE, 10)
    });
    add("sprint from rest, 0.25 s (b)", None, &|m| {
        from_rest(&w, m, SPRINT, 5)
    });

    // Knockback: the S12 velocity a victim receives (20 Hz units), along +Z.
    for (label, kick, airborne) in [
        ("ground hit", DVec3::new(0.0, 0.4, 0.4), false),
        ("air hit", DVec3::new(0.0, 0.4, 0.4), true),
        (
            "sprint hit (or Knockback 1)",
            DVec3::new(0.0, 0.5, 0.9),
            false,
        ),
        ("sprint + Knockback 1", DVec3::new(0.0, 0.5, 1.4), false),
        ("sprint + Knockback 2", DVec3::new(0.0, 0.5, 1.9), false),
        ("rod / snowball, airborne", DVec3::new(0.0, 0.4, 0.4), true),
        ("Punch 1 arrow", DVec3::new(0.0, 0.5, 1.0), false),
        ("Punch 2 arrow", DVec3::new(0.0, 0.5, 1.6), false),
    ] {
        let kick = Some(kick);
        add(&format!("KB {label}: distance after 2 s (b)"), None, &|m| {
            arc(&w, m, kick, airborne, none).distance_2s
        });
        add(&format!("KB {label}: apex at ticks (b)"), None, &|m| {
            arc(&w, m, kick, airborne, none).apex_ticks
        });
        add(
            &format!("KB {label}: apex (b)"),
            Some(FINER_SAMPLING),
            &|m| arc(&w, m, kick, airborne, none).apex,
        );
        add(
            &format!("KB {label}: air time (s)"),
            Some(FINER_LANDING),
            &|m| arc(&w, m, kick, airborne, none).air_time,
        );
        add(
            &format!("KB {label}: distance at landing (b)"),
            Some(FINER_LANDING),
            &|m| arc(&w, m, kick, airborne, none).landing_distance,
        );
    }

    println!(
        "{:<44} {:>12} {:>12} {:>8} {:>12} {:>8}",
        "metric", "vanilla", "aligned", "diff%", "free", "diff%"
    );
    let mut failures = Vec::new();
    for row in &rows {
        let [v, aligned, free] = row.values;
        let d_aligned = pct(aligned, v);
        let d_free = pct(free, v);
        println!(
            "{:<44} {:>12.6} {:>12.6} {:>+8.3} {:>12.6} {:>+8.3}{}",
            row.name,
            v,
            aligned,
            d_aligned,
            free,
            d_free,
            row.deliberate
                .map_or(String::new(), |why| format!("  [deliberate: {why}]"))
        );
        if row.deliberate.is_none() && d_aligned.abs() > 1.0 {
            failures.push(format!("{}: {d_aligned:+.3}%", row.name));
        }
    }
    assert!(
        failures.is_empty(),
        "the 60 TPS mode is more than 1% from vanilla on: {failures:#?}"
    );
}

// ---- liquids, ladders, webs and special floors ---------------------------------------------

fn state(name: &str) -> BlockState {
    BlockState::new(
        block_by_name(name).unwrap_or_else(|| panic!("no block {name}")),
        0,
    )
}

/// A floor of `name` instead of stone, as long as [`floor`].
fn strip(name: &str) -> World {
    let mut w = World::new();
    mc_physics::scene::fill(
        &mut w,
        BlockPos::new(-8, FLOOR_Y, -16),
        BlockPos::new(8, FLOOR_Y, 400),
        state(name),
    );
    w
}

/// A basin of still `liquid`, ten blocks deep (y 60 to 69), walled with stone.
fn pool(liquid: &str) -> World {
    let mut w = World::new();
    mc_physics::scene::fill(
        &mut w,
        BlockPos::new(-11, 59, -11),
        BlockPos::new(11, 69, 61),
        state("stone"),
    );
    mc_physics::scene::fill(
        &mut w,
        BlockPos::new(-10, 60, -10),
        BlockPos::new(10, 69, 60),
        state(liquid),
    );
    w
}

/// A ladder column on a stone wall straight ahead (+Z) of the start, sixteen blocks high.
fn ladder() -> World {
    let mut w = floor();
    mc_physics::scene::fill(
        &mut w,
        BlockPos::new(-2, 64, 2),
        BlockPos::new(2, 80, 2),
        state("stone"),
    );
    // Facing north (2): the ladder hangs on the south side of its block, on the wall.
    let ladder = BlockState::new(block_by_name("ladder").expect("ladder"), 2);
    mc_physics::scene::fill(
        &mut w,
        BlockPos::new(0, 64, 1),
        BlockPos::new(0, 79, 1),
        ladder,
    );
    w
}

/// Cobweb from the floor up to y 72, along +Z.
fn webs() -> World {
    let mut w = floor();
    mc_physics::scene::fill(
        &mut w,
        BlockPos::new(-3, 64, -3),
        BlockPos::new(3, 72, 40),
        state("web"),
    );
    w
}

/// Blocks per second, horizontal or vertical, over `measure` ticks after `warm` ticks of
/// holding `keys` from `start`.
fn speed_from(
    w: &World,
    mode: Mode,
    start: DVec3,
    keys: Keys,
    (warm, measure): (usize, usize),
    vertical: bool,
) -> f64 {
    let mut sim = Sim::new(w, mode, |s| {
        s.set_position(start);
        s.on_ground = false;
    });
    let input = keys.input();
    sim.ticks(warm, &input);
    let p0 = sim.s.pos;
    sim.ticks(measure, &input);
    let d = sim.s.pos - p0;
    let distance = if vertical { d.y } else { horizontal(d) };
    distance / measure as f64 * 20.0
}

/// Dropped from ten blocks above a floor: the apex of the first bounce, every step and at tick
/// boundaries, and the time from the drop to that apex. The bounce runs from leaving the floor
/// after the landing to the next landing.
fn bounce(w: &World, mode: Mode, keys: Keys) -> (f64, f64, f64) {
    let mut sim = Sim::new(w, mode, |s| {
        s.set_position(DVec3::new(0.5, FEET + 10.0, 0.5));
        s.on_ground = false;
    });
    let input = keys.input();
    let per_tick = sim.mode.steps_per_tick();
    let mut landed = false;
    let mut left = false;
    let mut apex = f64::MIN;
    let mut apex_ticks = f64::MIN;
    let mut apex_at = 0;
    'drop: for _ in 0..200 {
        for sub in 0..per_tick {
            sim.step(&input);
            if !landed {
                landed = sim.s.on_ground;
                continue;
            }
            if !left {
                left = !sim.s.on_ground;
                if !left {
                    continue;
                }
            }
            let rise = sim.s.pos.y - FEET;
            if rise > apex {
                apex = rise;
                apex_at = sim.steps;
            }
            if sub + 1 == per_tick {
                apex_ticks = apex_ticks.max(rise);
            }
            if sim.s.on_ground {
                // Down again: the first bounce is over.
                break 'drop;
            }
        }
    }
    (apex, apex_ticks, apex_at as f64 / sim.steps_per_second())
}

/// The other regimes (water, lava, ladders, webs, soul sand, ice, slime), measured and reported.
/// Where the 60 TPS step is exact in a regime the metric must stay within 1%; the approximations
/// are named.
#[test]
fn fast60_regimes() {
    let water = pool("water");
    let lava = pool("lava");
    let ladder = ladder();
    let webs = webs();
    let soul_sand = strip("soul_sand");
    let ice = strip("ice");
    let slime = strip("slime");
    let deep = DVec3::new(0.5, 64.5, 0.5);
    let high = DVec3::new(0.5, 68.0, 0.5);
    let low = DVec3::new(0.5, 60.0, 0.5);
    let ground = DVec3::new(0.5, FEET, 0.5);
    let mut rows: Vec<Row> = Vec::new();
    let mut add = |name: &str, deliberate: Option<&'static str>, f: &dyn Fn(Mode) -> f64| {
        rows.push(Row {
            name: name.to_owned(),
            values: MODES.map(f),
            deliberate,
        });
    };

    for (label, w) in [("water", &water), ("lava", &lava)] {
        add(&format!("{label}: swim forward (b/s)"), None, &|m| {
            speed_from(w, m, deep, WALK, (40, 60), false)
        });
        add(&format!("{label}: sink, idle (b/s)"), None, &|m| {
            speed_from(w, m, high, IDLE, (20, 40), true)
        });
        add(&format!("{label}: swim up, jump held (b/s)"), None, &|m| {
            speed_from(w, m, low, JUMP, (10, 30), true)
        });
    }
    add("ladder: climb, walking into it (b/s)", None, &|m| {
        speed_from(&ladder, m, ground, WALK, (10, 40), true)
    });
    add("ladder: climb, jump held (b/s)", None, &|m| {
        speed_from(&ladder, m, ground, SPRINT_JUMP, (10, 40), true)
    });
    add("ladder: slide down, idle (b/s)", None, &|m| {
        speed_from(&ladder, m, DVec3::new(0.5, 76.0, 1.5), IDLE, (10, 20), true)
    });
    add("web: walk (b/s)", None, &|m| {
        speed_from(&webs, m, ground, WALK, (20, 60), false)
    });
    add("web: sprint (b/s)", None, &|m| {
        speed_from(&webs, m, ground, SPRINT, (20, 60), false)
    });
    add("web: fall (b/s)", None, &|m| {
        speed_from(&webs, m, DVec3::new(0.5, 71.0, 0.5), IDLE, (10, 40), true)
    });
    add("soul sand: walk (b/s)", None, &|m| {
        top_speed(&soul_sand, m, WALK, &no_setup)
    });
    add("soul sand: sprint (b/s)", None, &|m| {
        top_speed(&soul_sand, m, SPRINT, &no_setup)
    });
    add("soul sand: sprint-jump (b/s)", None, &|m| {
        sprint_jumping(&soul_sand, m, SPRINT_JUMP, &no_setup).0
    });
    // Astride a seam the box overlaps two to four soul sand blocks, each another `0.4`.
    let seam = |s: &mut PhysicsState| s.set_position(DVec3::new(0.0, FEET, 0.5));
    add("soul sand: walk along a seam (b/s)", None, &|m| {
        top_speed(&soul_sand, m, WALK, &seam)
    });
    add("ice: sprint (b/s)", None, &|m| {
        top_speed(&ice, m, SPRINT, &no_setup)
    });
    add("ice: sprint-jump (b/s)", None, &|m| {
        sprint_jumping(&ice, m, SPRINT_JUMP, &no_setup).0
    });
    add("ice: sprint stopping distance (b)", None, &|m| {
        stopping(&ice, m, SPRINT, 0)
    });
    add("slime: walk (b/s)", None, &|m| {
        top_speed(&slime, m, WALK, &no_setup)
    });
    add("slime: sprint (b/s)", None, &|m| {
        top_speed(&slime, m, SPRINT, &no_setup)
    });
    // Holding jump: each landing's bounce is replaced by the next jump, a tick later.
    add("slime: sprint-jump (b/s)", None, &|m| {
        sprint_jumping(&slime, m, SPRINT_JUMP, &no_setup).0
    });
    add("slime: jumps per minute, standing", None, &|m| {
        sprint_jumping(&slime, m, JUMP, &no_setup).1
    });
    add(
        "slime: 10 block drop, bounce apex at ticks (b)",
        None,
        &|m| bounce(&slime, m, IDLE).1,
    );
    add(
        "slime: 10 block drop, bounce apex (b)",
        Some(FINER_SAMPLING),
        &|m| bounce(&slime, m, IDLE).0,
    );
    add(
        "slime: 10 block drop, time to bounce apex (s)",
        Some(FINER_SAMPLING),
        &|m| bounce(&slime, m, IDLE).2,
    );

    println!(
        "{:<48} {:>12} {:>12} {:>8} {:>12} {:>8}",
        "metric", "vanilla", "aligned", "diff%", "free", "diff%"
    );
    let mut failures = Vec::new();
    for row in &rows {
        let [v, aligned, free] = row.values;
        let d_aligned = pct(aligned, v);
        println!(
            "{:<48} {:>12.6} {:>12.6} {:>+8.3} {:>12.6} {:>+8.3}{}",
            row.name,
            v,
            aligned,
            d_aligned,
            free,
            pct(free, v),
            row.deliberate
                .map_or(String::new(), |why| format!("  [deliberate: {why}]"))
        );
        assert!(row.values.iter().all(|value| value.is_finite()));
        if row.deliberate.is_none() && d_aligned.abs() > 1.0 {
            failures.push(format!("{}: {d_aligned:+.3}%", row.name));
        }
    }
    assert!(
        failures.is_empty(),
        "the 60 TPS mode is more than 1% from vanilla on: {failures:#?}"
    );
}
