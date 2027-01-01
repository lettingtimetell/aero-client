//! A block the player breaks and the server puts back, in the 60 TPS mode and at the vanilla rate.
//!
//! The client's [`Predictor`] plays against a model of the server's move check (java:
//! `NetHandlerPlayServer.processPlayer`) over a connection with a delay. The client takes a block
//! away at once, as vanilla does; the server refuses the break, answers with the block, and
//! refuses and sets back every move into it. Every scenario runs over many offsets between the
//! two clocks. Run with `--nocapture` for the tables.

use std::collections::VecDeque;

use mc_data::{block_by_name, BlockState};
use mc_math::{BlockPos, DVec3};
use mc_physics::prediction::Outbound;
use mc_physics::{MoveInput, PhysicsState, PositionCorrection, Predictor, TickRate};
use mc_world::World;

/// Microseconds.
type Micros = i64;

const WORLD_TICK: Micros = 50_000;
/// How long a run goes on after the break.
const WATCHED: Micros = 2_500_000;
/// A run that is still under the block's top this long before its end, or still being set back,
/// is stuck: every other one is over in under half a second.
const LATE: Micros = 1_000_000;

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

/// What a client sends, as far as the check reads it.
#[derive(Clone, Copy)]
enum ToServer {
    Change(BlockPos),
    Move(Outbound),
}

/// What the server answers.
#[derive(Clone, Copy)]
enum ToClient {
    Block(BlockPos, BlockState),
    SetBack(DVec3),
}

/// The server's copy of the player and its move check.
struct Server {
    pos: DVec3,
    /// java: `lastPosX/Y/Z`, where a set-back goes.
    last: DVec3,
    /// java: `hasMoved`: false from a set-back until a packet comes from near its target.
    confirmed: bool,
    ticks: u32,
    last_checked: u32,
}

impl Server {
    fn clear(w: &World, pos: DVec3) -> bool {
        let bb = PhysicsState::new_player(pos)
            .aabb()
            .contract(0.0625, 0.0625, 0.0625);
        let mut boxes = Vec::new();
        mc_physics::collision_boxes_in(w, &bb, &mut boxes);
        boxes.is_empty()
    }

    fn set_back(&mut self) -> ToClient {
        self.pos = self.last;
        self.confirmed = false;
        ToClient::SetBack(self.last)
    }

    fn movement(&mut self, w: &World, packet: Outbound) -> Option<ToClient> {
        let to = match packet {
            Outbound::Position { pos, .. } | Outbound::PositionLook { pos, .. } => Some(pos),
            Outbound::Look { .. } | Outbound::Ground { .. } => None,
        };
        if to.is_some_and(|to| (to - self.last).length_squared() < 0.25) {
            self.confirmed = true;
        }
        if !self.confirmed {
            return (self.ticks - self.last_checked > 20).then(|| self.set_back());
        }
        self.last_checked = self.ticks;
        self.last = self.pos;
        let to = to.unwrap_or(self.pos);
        let was_clear = Self::clear(w, self.pos);
        let mut bb = PhysicsState::new_player(self.pos).aabb();
        mc_physics::move_entity_with(w, &mut bb, to - self.pos, 0.6, true, false);
        let dx = to.x - (bb.min.x + bb.max.x) / 2.0;
        let dz = to.z - (bb.min.z + bb.max.z) / 2.0;
        let wrong = dx * dx + dz * dz > 0.0625;
        self.pos = to;
        (was_clear && (wrong || !Self::clear(w, to))).then(|| self.set_back())
    }
}

/// One player and one change of a block the server refuses. The server's world and the client's
/// are the same but for that block.
struct Scenario {
    world: World,
    client_world: World,
    start: DVec3,
    keys: MoveInput,
    changed: BlockPos,
    /// What the client makes of the block at once: air for a break.
    becomes: BlockState,
}

/// How the client plays.
#[derive(Clone, Copy, PartialEq)]
enum Client {
    Vanilla,
    /// The 60 TPS mode, with or without [`Predictor::leave_overlap`].
    Fast {
        leaves_overlaps: bool,
    },
}

#[derive(Clone, Copy, Debug, Default)]
struct Outcome {
    /// From the change to the last step the player spent below `top`; `None` when that is the
    /// end of the run.
    out_after: Option<Micros>,
    deepest: f64,
    set_backs: usize,
    /// Set-backs in the last second of the run.
    late_set_backs: usize,
    end: DVec3,
}

/// Plays one scenario. `top` is the height the player should be back on. `offset` is how much the
/// client's clock is behind the server's, `lead` how many client steps it stands or moves before
/// the change.
fn play(
    sc: &mut Scenario,
    client: Client,
    round_trip: Micros,
    offset: Micros,
    lead: u32,
    top: f64,
) -> Outcome {
    let one_way = round_trip / 2;
    let fast = client != Client::Vanilla;
    let steps = if fast { 3 } else { 1 };
    let world = &mut sc.client_world;
    world.set_block(sc.changed, sc.world.block_at(sc.changed));
    let mut state = PhysicsState::new_player(sc.start);
    state.on_ground = true;
    let mut predictor = Predictor::new(state);
    if fast {
        predictor.set_tick_rate(TickRate::Fast60);
    }
    let mut server = Server {
        pos: sc.start,
        last: sc.start,
        confirmed: true,
        ticks: 0,
        last_checked: 0,
    };
    let mut up: VecDeque<(Micros, ToServer)> = VecDeque::new();
    let mut down: VecDeque<(Micros, ToClient)> = VecDeque::new();
    let mut outcome = Outcome::default();
    let time = |step: u32| Micros::from(step) * WORLD_TICK / steps;
    let (mut client_step, mut server_step) = (0u32, 0u32);
    let changed_at = offset + time(lead);
    let end = changed_at + WATCHED;
    let mut below = None;
    loop {
        let client_time = offset + time(client_step);
        let server_time = time(server_step);
        if client_time.min(server_time) > end {
            break;
        }
        if server_time <= client_time {
            server.ticks = server_step / steps as u32;
            server_step += 1;
            while up.front().is_some_and(|(at, _)| *at <= server_time) {
                let (_, packet) = up.pop_front().expect("a packet");
                match packet {
                    ToServer::Change(pos) => {
                        // A server may send the air first and the block it keeps right after it.
                        for state in [BlockState::AIR, sc.world.block_at(pos)] {
                            down.push_back((server_time + one_way, ToClient::Block(pos, state)));
                        }
                    }
                    ToServer::Move(packet) => {
                        if let Some(answer) = server.movement(&sc.world, packet) {
                            down.push_back((server_time + one_way, answer));
                        }
                    }
                }
            }
            continue;
        }
        let mut confirm = false;
        while down.front().is_some_and(|(at, _)| *at <= client_time) {
            let (_, packet) = down.pop_front().expect("a packet");
            match packet {
                ToClient::Block(pos, state) => world.set_block(pos, state),
                ToClient::SetBack(pos) => {
                    outcome.set_backs += 1;
                    if client_time > end - LATE {
                        outcome.late_set_backs += 1;
                    }
                    predictor.apply_correction(&PositionCorrection::from_packet(
                        pos.x, pos.y, pos.z, 0.0, 0.0, 0,
                    ));
                    if fast {
                        confirm = true;
                    } else {
                        up.push_back((
                            client_time + one_way,
                            ToServer::Move(Outbound::PositionLook {
                                pos: predictor.state.pos,
                                yaw: 0.0,
                                pitch: 0.0,
                                on_ground: false,
                            }),
                        ));
                    }
                }
            }
            if client
                == (Client::Fast {
                    leaves_overlaps: true,
                })
            {
                predictor.leave_overlap(world);
            }
        }
        if client_step == lead {
            world.set_block(sc.changed, sc.becomes);
            up.push_back((client_time + one_way, ToServer::Change(sc.changed)));
        }
        let mut packet = predictor.tick(world, &sc.keys);
        if confirm {
            // The sub-tick's movement packet is the confirmation.
            packet = Outbound::PositionLook {
                pos: predictor.state.pos,
                yaw: 0.0,
                pitch: 0.0,
                on_ground: predictor.state.on_ground,
            };
        }
        up.push_back((client_time + one_way, ToServer::Move(packet)));
        if client_step >= lead {
            let depth = top - predictor.state.pos.y;
            outcome.deepest = outcome.deepest.max(depth);
            if depth > 1e-9 {
                below = Some(client_time - changed_at);
            }
        }
        client_step += 1;
    }
    outcome.end = predictor.state.pos;
    let stuck = below.is_some_and(|at| at > WATCHED - LATE);
    outcome.out_after = (!stuck).then(|| below.map_or(0, |at| at + WORLD_TICK / steps));
    outcome
}

/// Many offsets between the clocks and moments of the break, for one scenario and round trip.
struct Table {
    runs: usize,
    stuck: usize,
    median_ms: f64,
    worst_ms: f64,
    deepest: f64,
    set_backs: f64,
    late_set_backs: usize,
}

fn sample(sc: &mut Scenario, client: Client, round_trip: Micros, top: f64) -> Table {
    let mut outcomes = Vec::new();
    let steps = if client == Client::Vanilla { 1 } else { 3 };
    for offset in 0..4 {
        for lead in 0..13 {
            let lead = 20 * steps + lead * steps + offset % steps;
            outcomes.push(play(
                sc,
                client,
                round_trip,
                Micros::from(offset) * 12_100 + 300,
                lead,
                top,
            ));
        }
    }
    let mut out: Vec<Micros> = outcomes.iter().filter_map(|o| o.out_after).collect();
    out.sort_unstable();
    let ms = |at: Option<&Micros>| at.map_or(f64::NAN, |us| *us as f64 / 1_000.0);
    Table {
        runs: outcomes.len(),
        stuck: outcomes.len() - out.len(),
        median_ms: ms(out.get(out.len() / 2)),
        worst_ms: ms(out.last()),
        deepest: outcomes.iter().map(|o| o.deepest).fold(0.0, f64::max),
        set_backs: outcomes.iter().map(|o| o.set_backs).sum::<usize>() as f64
            / outcomes.len() as f64,
        late_set_backs: outcomes.iter().map(|o| o.late_set_backs).sum(),
    }
}

const CLIENTS: [(&str, Client); 3] = [
    ("20 Hz", Client::Vanilla),
    (
        "60 Hz before",
        Client::Fast {
            leaves_overlaps: false,
        },
    ),
    (
        "60 Hz",
        Client::Fast {
            leaves_overlaps: true,
        },
    ),
];
const ROUND_TRIPS: [Micros; 4] = [0, 30_000, 80_000, 150_000];

fn print(name: &str, client: &str, round_trip: Micros, t: &Table) {
    println!(
        "{name:<26} {client:<13} {:>4} ms: stuck {:>3} of {}, out after {:>6.1} ms (worst {:>6.1}), \
         deepest {:.3}, set-backs {:.1}, in the last second {}",
        round_trip / 1_000,
        t.stuck,
        t.runs,
        t.median_ms,
        t.worst_ms,
        t.deepest,
        t.set_backs,
        t.late_set_backs
    );
}

/// Two corners, both included, and what fills the space between them.
type Fill = ((i32, i32, i32), (i32, i32, i32), BlockState);

/// The player standing still at `start`, about to break the block at (0, 63, 0), in the world
/// `fills` make.
fn scene(fills: &[Fill], start: DVec3) -> Scenario {
    let build = || {
        let mut world = World::new();
        for &(from, to, state) in fills {
            fill(&mut world, from, to, state);
        }
        world
    };
    Scenario {
        world: build(),
        client_world: build(),
        start,
        keys: MoveInput::default(),
        changed: BlockPos::new(0, 63, 0),
        becomes: BlockState::AIR,
    }
}

/// A floor of `state` on stone, its top at `63 + height`, and the player on the middle block.
fn floor_of(state: BlockState, height: f64) -> Scenario {
    scene(
        &[
            ((-40, 58, -40), (40, 62, 40), block("stone", 0)),
            ((-40, 63, -40), (40, 63, 40), state),
        ],
        DVec3::new(0.5, 63.0 + height, 0.5),
    )
}

/// A single column of stone over nothing.
fn pillar() -> Scenario {
    let stone = block("stone", 0);
    scene(
        &[
            ((-40, 40, -40), (40, 40, 40), stone),
            ((0, 41, 0), (0, 63, 0), stone),
        ],
        DVec3::new(0.5, 64.0, 0.5),
    )
}

#[test]
fn a_block_the_server_puts_back_carries_the_player_again() {
    let mut scenarios = vec![
        ("standing on stone", floor_of(block("stone", 0), 1.0), 64.0),
        (
            "standing on a slab",
            floor_of(block("stone_slab", 0), 0.5),
            63.5,
        ),
        (
            "standing on a chest",
            floor_of(block("ender_chest", 2), 0.875),
            63.875,
        ),
    ];
    let jump = MoveInput {
        jump: true,
        ..MoveInput::default()
    };
    let mut jumping = floor_of(block("stone", 0), 1.0);
    jumping.keys = jump;
    scenarios.push(("jump held", jumping, 64.0));
    // Only the broken block carries the player.
    let stone = block("stone", 0);
    let edge = scene(
        &[
            ((-40, 58, -40), (40, 62, 40), stone),
            ((-40, 63, -40), (40, 63, 0), stone),
        ],
        DVec3::new(0.5, 64.0, 1.2),
    );
    scenarios.push(("at the block's edge", edge, 64.0));
    let mut sneaking = pillar();
    sneaking.keys.sneak = true;
    scenarios.push(("sneaking on a pillar", sneaking, 64.0));

    for (name, sc, top) in &mut scenarios {
        for round_trip in ROUND_TRIPS {
            let [vanilla, before, now] = CLIENTS.map(|(client_name, client)| {
                let table = sample(sc, client, round_trip, *top);
                print(name, client_name, round_trip, &table);
                table
            });
            let what = format!("{name}, {} ms", round_trip / 1_000);
            assert!(before.stuck > 0, "{what}: the model shows the trap");
            assert_eq!(now.stuck, 0, "{what}: never stuck");
            assert_eq!(now.late_set_backs, 0, "{what}: the set-backs end");
            assert!(
                now.stuck <= vanilla.stuck && now.worst_ms <= vanilla.worst_ms.max(0.0) + 50.0,
                "{what}: out no later than at 20 Hz"
            );
        }
    }
}

/// Walking, sprinting and jumping on while the block under the feet goes and comes back: the
/// player ends on the floor, and no set-back follows the last answer.
#[test]
fn walking_on_over_a_refused_hole_ends_on_the_floor() {
    let forward = MoveInput {
        forward: true,
        ..MoveInput::default()
    };
    for (name, keys) in [
        ("walking", forward),
        (
            "sprint jumping",
            MoveInput {
                sprint: true,
                jump: true,
                ..forward
            },
        ),
        (
            "sneaking forward",
            MoveInput {
                sneak: true,
                ..forward
            },
        ),
    ] {
        let mut sc = floor_of(block("stone", 0), 1.0);
        sc.keys = keys;
        sc.start.z = -36.5;
        for round_trip in ROUND_TRIPS {
            for (client_name, client) in CLIENTS {
                let steps = if client == Client::Vanilla { 1 } else { 3 };
                let (mut stuck, mut set_backs, mut late, mut runs) = (0, 0, 0, 0);
                for n in 0..36 {
                    let lead = 30 * steps + n * steps + n % steps;
                    // Where the player is at the break: a dry run up to it.
                    let mut state = PhysicsState::new_player(sc.start);
                    state.on_ground = true;
                    let mut dry = Predictor::new(state);
                    if client != Client::Vanilla {
                        dry.set_tick_rate(TickRate::Fast60);
                    }
                    for _ in 0..lead {
                        dry.tick(&sc.world, &sc.keys);
                    }
                    let z = dry.state.pos.z.floor() as i32;
                    let offset = Micros::from(n) * 7_100 % WORLD_TICK;
                    sc.changed = BlockPos::new(0, 63, z);
                    let o = play(&mut sc, client, round_trip, offset, lead, 64.0);
                    sc.client_world
                        .set_block(sc.changed, sc.world.block_at(sc.changed));
                    runs += 1;
                    stuck += usize::from(o.out_after.is_none());
                    set_backs += o.set_backs;
                    late += o.late_set_backs;
                }
                println!(
                    "{name:<18} {client_name:<13} {:>4} ms: stuck {stuck:>2} of {runs}, set-backs \
                     {:.1}, in the last second {late}",
                    round_trip / 1_000,
                    set_backs as f64 / runs as f64
                );
                if client
                    == (Client::Fast {
                        leaves_overlaps: true,
                    })
                {
                    assert_eq!((stuck, late), (0, 0), "{name}, {round_trip}");
                }
            }
        }
    }
}

/// A block placed under the falling player, and a web around them, that the server refuses: they
/// come down on the floor below, with no set-back at either rate.
#[test]
fn a_refused_placement_lets_the_player_down() {
    for (name, placed) in [("stone", "stone"), ("web", "web")] {
        let mut sc = floor_of(block("stone", 0), 1.0);
        sc.start.y = 65.3;
        sc.changed = BlockPos::new(0, 64, 0);
        sc.becomes = block(placed, 0);
        for round_trip in ROUND_TRIPS {
            for (client_name, client) in CLIENTS {
                for offset in 0..4 {
                    for lead in 0..3 {
                        let o = play(&mut sc, client, round_trip, offset * 12_100, lead, 64.0);
                        assert_eq!(o.set_backs, 0, "{name}, {client_name}, {round_trip}: {o:?}");
                        assert_eq!(o.end.y, 64.0, "{name}, {client_name}, {round_trip}: {o:?}");
                    }
                }
            }
        }
    }
}

/// A wall whose break the server refuses while the player walks against it: the same trap,
/// sideways. The set-backs must end while the key is still held, with the player beside the wall.
#[test]
fn a_wall_the_server_puts_back_stops_the_player_again() {
    let stone = block("stone", 0);
    for (name, sprint, sneak) in [
        ("walking", false, false),
        ("sprinting", true, false),
        ("sneaking", false, true),
    ] {
        // The block at the player's head is gone already, so that the way opens with the one at
        // their feet.
        let mut sc = scene(
            &[
                ((-40, 58, -40), (40, 63, 40), stone),
                ((-40, 64, 2), (40, 67, 6), stone),
                ((0, 65, 2), (0, 65, 2), BlockState::AIR),
            ],
            DVec3::new(0.5, 64.0, 0.5),
        );
        sc.changed = BlockPos::new(0, 64, 2);
        sc.keys = MoveInput {
            forward: true,
            sprint,
            sneak,
            ..MoveInput::default()
        };
        for round_trip in ROUND_TRIPS {
            for (client_name, client) in CLIENTS {
                let (mut late, mut runs, mut inside, mut set_backs) = (0, 0, 0, 0);
                for offset in 0..4 {
                    for lead in 60..66 {
                        let o = play(&mut sc, client, round_trip, offset * 12_100, lead, 64.0);
                        runs += 1;
                        late += o.late_set_backs;
                        set_backs += o.set_backs;
                        inside += usize::from(o.end.z > 1.7 + 1e-6);
                    }
                }
                println!(
                    "against a wall, {name:<10} {client_name:<13} {:>4} ms: inside the wall {inside:>2} \
                     of {runs}, set-backs {:.1}, in the last second {late}",
                    round_trip / 1_000,
                    set_backs as f64 / runs as f64
                );
                if client
                    == (Client::Fast {
                        leaves_overlaps: true,
                    })
                {
                    assert_eq!((inside, late), (0, 0), "{name}, {round_trip}");
                }
            }
        }
    }
}
