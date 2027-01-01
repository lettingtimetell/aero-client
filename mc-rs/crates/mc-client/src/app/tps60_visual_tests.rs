//! The 60 TPS mode's third-person visuals through the real client, frame by frame (test only).
//!
//! The shell's loop is run as it runs at 144 fps: the packets, the ticks that came due (a
//! sub-tick each at 60 Hz), the frame's two partials. Each frame then asks the client where it
//! draws the player's own label, its body and its cape, and a fast entity's body, cape and look.
//! At 60 Hz everything drawn with a player stays on its body and moves as smoothly as the body;
//! at the vanilla rate every value is the one 1.1.4 drew, bit for bit. Each 60 Hz test also
//! replays the old code beside the new as a negative control.
//!
//! A child of `tps60_tests` (its `Rig`). Needs the vanilla jar; skips without it.

use super::*;
use crate::app::appearance::{cape_body_yaw, local_cape_walk};
use mc_protocol::Angle;
use mc_render::entity::layers::{cape_angles, CapeState};

/// Frames at 144 fps are 5/36 of a world tick apart.
const FRAME_STEP: u64 = 5;
const FRAME_DIVISOR: u64 = 36;

/// The shell's tick count and where the next world tick starts.
struct Shell {
    ran: u64,
    next_sub: u32,
    sub_ticks: u32,
}

impl Shell {
    /// At a world-tick boundary (where `Rig::world_tick` leaves the client).
    fn new() -> Self {
        Self {
            ran: 0,
            next_sub: 0,
            sub_ticks: 1,
        }
    }

    /// Frame `index`'s time in ticks of the client's rate (sub-ticks at 60 Hz), as a fraction.
    fn time(index: u64, sub_ticks: u32) -> (u64, u64) {
        (index * FRAME_STEP * u64::from(sub_ticks), FRAME_DIVISOR)
    }

    /// How many ticks frame `time` runs.
    fn due(&self, time: (u64, u64)) -> u64 {
        (time.0 / time.1).saturating_sub(self.ran)
    }
}

/// What one frame ran and drew with.
#[derive(Clone, Copy, Debug)]
struct Frame {
    /// The sub-tick the frame ran, if it ran one (one at most at 144 fps).
    ran: Option<crate::tps::SubTick>,
    /// The world tick's partial (`partial_ticks`) and the sub-tick's.
    world: f32,
    sub: f32,
}

/// One shell frame at `time`: `before_ticks` (the packets), the ticks due by then with the
/// world-tick boundary before each world tick's first, then the sub-tick's partial.
fn frame(rig: &mut Rig, shell: &mut Shell, time: (u64, u64)) -> Frame {
    ShellApp::before_ticks(&mut rig.client, &mut rig.camera);
    let mut ran = None;
    for _ in 0..shell.due(time) {
        assert!(ran.is_none(), "one tick per frame at 144 fps");
        if shell.next_sub == 0 {
            shell.sub_ticks = ShellApp::world_tick_boundary(&mut rig.client);
        }
        rig.ticks += 1;
        ShellApp::tick(
            &mut rig.client,
            &mut TickCtx {
                input: &mut rig.input,
                settings: &mut rig.settings,
                camera: &mut rig.camera,
                tick: rig.ticks,
            },
        );
        shell.ran += 1;
        shell.next_sub = (shell.next_sub + 1) % shell.sub_ticks;
        ran = Some(rig.client.tps_sub_tick());
    }
    let sub = (time.0 % time.1) as f32 / time.1 as f32;
    ShellApp::sub_tick_partial(&mut rig.client, sub);
    let last = (shell.next_sub + shell.sub_ticks - 1) % shell.sub_ticks;
    Frame {
        ran,
        world: (last as f32 + sub) / shell.sub_ticks as f32,
        sub,
    }
}

/// A stone floor from z = -3 to 30 to walk along (the rig's is 7 x 7), the player in third
/// person with the Nametags mod's own label and the Cape Physics mod's cloth on, holding
/// forward.
fn walking_in_third_person(rig: &mut Rig) {
    {
        let state = rig.client.session.as_mut().expect("session").state_mut();
        // The rig skips the login, which names the player; the own label needs a name.
        state.local.username = "TpsBotA".to_owned();
        let world = &mut state.world;
        for x in -3..=3 {
            for z in -3..=30 {
                mc_render::terrain::fixture::place(
                    world,
                    BlockPos::new(x, 63, z),
                    "minecraft:stone",
                );
            }
        }
    }
    rig.client.third_person_view = 1;
    rig.client.mods.settings.set_enabled("nametags", true);
    rig.client
        .mods
        .settings
        .set_bool("nametags", "own_nametag", true);
    rig.client.x6_sync();
    rig.client
        .mods
        .settings
        .set_enabled(super::super::mods::x5_cosmetics::CAPE_PHYSICS, true);
    let forward = rig
        .settings
        .keys
        .get(mc_render::input::keys::FORWARD)
        .expect("binding")
        .binding();
    rig.settings.keys.set_state(forward, true);
    // One world tick hands the cloth's settings to the capes (`x5_tick`) and starts the walk;
    // the client is left at a world-tick boundary.
    rig.world_tick();
}

/// The local player as one frame draws it.
#[derive(Clone, Copy, Debug)]
struct LocalDraw {
    /// The F5 body's feet (`render_view_position`, the point the driver draws the body at).
    feet: DVec3,
    /// The own label's feet (`x6_own_nametag`).
    label: DVec3,
    /// The label as the old code placed it: the frame's world partial on the sub-tick samples.
    old_label: DVec3,
    /// The F5 cape's inputs (`local_cape_state`, as the driver samples it).
    cape: CapeState,
    /// The 1.1.4 cape sample from the same history: `cape_state` with the frame's partial.
    vanilla_cape: CapeState,
}

fn draw_local(rig: &mut Rig, frame: Frame) -> LocalDraw {
    let client = &mut rig.client;
    let feet = client.render_view_position(&rig.camera, frame.world);
    let body_partial = client.tps_partial(frame.world);
    let session = client.session.as_ref().expect("session");
    let label = client
        .x6_own_nametag(session, frame.world)
        .expect("the own label is on")
        .1;
    let predictor = session.predictor().expect("player");
    let old_label = super::super::interpolated_feet(
        client
            .camera_prev_pos
            .filter(|_| client.camera_prev_corrections == predictor.corrections),
        &predictor.state,
        frame.world,
    );
    let uuid = session.state().local.uuid;
    let state = predictor.state;
    let render = session.local_render_state();
    let cape = client.appearance.local_cape_state(
        uuid,
        client.tick,
        &state,
        render,
        feet,
        body_partial,
        frame.world,
        false,
    );
    let camera_yaw =
        state.prev_camera_yaw + (state.camera_yaw - state.prev_camera_yaw) * frame.world;
    let vanilla_cape = client.appearance.cape_state(
        uuid,
        client.tick,
        state.pos,
        feet,
        frame.world,
        cape_body_yaw(render, frame.world),
        camera_yaw,
        local_cape_walk(&state, frame.world),
        false,
    );
    LocalDraw {
        feet,
        label,
        old_label,
        cape,
        vanilla_cape,
    }
}

fn local_uuid(rig: &Rig) -> uuid::Uuid {
    rig.client
        .session
        .as_ref()
        .expect("session")
        .state()
        .local
        .uuid
}

fn local_position(rig: &Rig) -> DVec3 {
    rig.client
        .session
        .as_ref()
        .and_then(|session| session.predictor())
        .expect("player")
        .state
        .pos
}

/// The largest step back between two frames in a sequence that should only go forward.
fn largest_step_back(values: impl IntoIterator<Item = f64>) -> f64 {
    let values: Vec<f64> = values.into_iter().collect();
    values
        .windows(2)
        .map(|pair| pair[0] - pair[1])
        .fold(0.0, f64::max)
}

/// How far a value that should hold still moves: its largest minus its smallest.
fn spread(values: impl IntoIterator<Item = f64>) -> f64 {
    let (low, high) = values
        .into_iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
            (low.min(value), high.max(value))
        });
    high - low
}

/// The own nametag and cape in F5 must not shake when moving at 60 TPS. Walking in
/// third person at 60 Hz, frame by frame: the label sits on the body's own point in every
/// frame, the body and the cape's chase only go forward, and once the walk is steady the
/// chase trails the body by vanilla's three ticks of movement in every frame, so the cape's
/// angle holds still. Negative controls: the old label (world partial) only goes forward but
/// shakes about the body by more than half a sub-tick's move, and the old chase (stepped at the
/// world tick, sampled with the sub-tick's partial) runs back.
#[test]
fn at_sixty_hertz_the_own_label_and_cape_move_with_the_body_in_every_frame() {
    let Some(rig) = Rig::new() else {
        return;
    };
    let mut rig = rig.announced().fast();
    walking_in_third_person(&mut rig);
    let uuid = local_uuid(&rig);
    let mut old_chase = rig
        .client
        .appearance
        .cape_chase(uuid)
        .expect("the tick keeps the local chase");
    let mut shell = Shell::new();
    let mut draws = Vec::new();
    let mut old_clocks = Vec::new();
    // (frame, sub-tick moves of the last world tick) for the settled check.
    let mut moves = Vec::new();
    for index in 1..=504 {
        let before = local_position(&rig);
        let frame = frame(&mut rig, &mut shell, Shell::time(index, 3));
        if let Some(sub_tick) = frame.ran {
            assert_eq!(sub_tick.of, 3);
            let position = local_position(&rig);
            moves.push(position.z - before.z);
            if sub_tick.is_world_tick() {
                old_chase.tick(position, rig.client.tick);
            }
        }
        let draw = draw_local(&mut rig, frame);
        let old = old_chase.state(draw.feet, frame.sub, 0.0, 0.0, 0.0, false);
        draws.push((index, frame, draw, draw.feet.z + old.chase_dz));
        // The old cloth clock: the world tick's count with the sub-tick's partial.
        old_clocks.push((rig.client.tick as f64 + f64::from(frame.sub)) * 0.05);
    }
    // Walking began: about 3.5 seconds of +z.
    let walked = draws.last().unwrap().2.feet.z - draws[0].2.feet.z;
    assert!(walked > 10.0, "walked {walked}");
    for (index, _, draw, _) in &draws {
        assert_eq!(
            draw.label, draw.feet,
            "frame {index}: the label is on the body"
        );
    }
    // The Cape Physics mod's cloth runs on the world tick's clock, forward in every frame.
    let clock = largest_step_back(
        draws
            .iter()
            .map(|draw| draw.2.cape.cloth.expect("the cloth is on").time_seconds),
    );
    assert!(clock <= 0.0, "the cloth's clock ran back by {clock}");
    let body = largest_step_back(draws.iter().map(|draw| draw.2.feet.z));
    assert!(body <= 0.0, "the body ran back by {body}");
    let chase = largest_step_back(
        draws
            .iter()
            .map(|draw| draw.2.feet.z + draw.2.cape.chase_dz),
    );
    assert!(chase <= 1e-12, "the cape's chase ran back by {chase}");
    // Settled: the last second. The chase trails by three ticks of movement (vanilla's offset)
    // and the chase's part of the cape's angle (the walk's bob aside) holds.
    let speed = 3.0 * moves.last().copied().unwrap();
    assert!(speed > 0.2, "walking speed {speed} blocks per tick");
    let settled = &draws[draws.len() - 144..];
    let chase_angle = |cape: &CapeState| {
        cape_angles(&CapeState {
            camera_yaw: 0.0,
            ..*cape
        })
        .0
    };
    let angle = chase_angle(&settled[0].2.cape);
    for (index, _, draw, _) in settled {
        assert!(
            (draw.cape.chase_dz + 3.0 * speed).abs() < 1e-5,
            "frame {index}: offset {} for speed {speed}",
            draw.cape.chase_dz
        );
        assert!(
            (chase_angle(&draw.cape) - angle).abs() < 1e-3,
            "frame {index}: angle {} vs {angle}",
            chase_angle(&draw.cape)
        );
    }
    // The negative controls: what the old code drew.
    let sub_move = speed / 3.0;
    let old_label = spread(
        settled
            .iter()
            .map(|draw| draw.2.old_label.z - draw.2.feet.z),
    );
    assert!(old_label > 0.5 * sub_move, "old label shook by {old_label}");
    let old_cape = largest_step_back(draws.iter().map(|draw| draw.3));
    assert!(old_cape > 0.05, "old cape chase: {old_cape}");
    let old_clock = largest_step_back(old_clocks);
    assert!(old_clock > 0.02, "old cloth clock: {old_clock}");
    // What the steady walk's cape angle did, in degrees: held, and the old flick.
    let new_swing = spread(
        settled
            .iter()
            .map(|(_, _, draw, _)| f64::from(chase_angle(&draw.cape))),
    );
    let old_swing = spread(settled.iter().map(|(_, _, draw, old)| {
        f64::from(chase_angle(&CapeState {
            chase_dz: old - draw.feet.z,
            ..draw.cape
        }))
    }));
    assert!(old_swing > 2.0, "the old cape swung by {old_swing} degrees");
    eprintln!(
        "60 Hz walk, {speed:.4} blocks a tick: the label is on the body in every frame (the old \
         one shook by {old_label:.4}); the cape's angle swung {new_swing:.6} degrees (the old \
         one {old_swing:.2}); the old chase ran back by {old_cape:.4}, the old cloth clock by \
         {old_clock:.4} s"
    );
}

/// The 20 TPS guarantee for the same walk at the vanilla rate: the label, the body, the cape's
/// sample and its history are 1.1.4's, bit for bit, in every frame.
#[test]
fn at_the_vanilla_rate_the_own_label_and_cape_are_unchanged() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    walking_in_third_person(&mut rig);
    let uuid = local_uuid(&rig);
    let mut vanilla_chase = rig
        .client
        .appearance
        .cape_chase(uuid)
        .expect("the tick keeps the local chase");
    let mut shell = Shell::new();
    for index in 1..=216 {
        let frame = frame(&mut rig, &mut shell, Shell::time(index, 1));
        if let Some(sub_tick) = frame.ran {
            assert_eq!(sub_tick, crate::tps::SubTick::VANILLA);
            vanilla_chase.tick(local_position(&rig), rig.client.tick);
            assert_eq!(rig.client.appearance.cape_chase(uuid), Some(vanilla_chase));
        }
        assert_eq!(frame.world.to_bits(), frame.sub.to_bits());
        let draw = draw_local(&mut rig, frame);
        for (axis, (label, old)) in draw
            .label
            .to_array()
            .into_iter()
            .zip(draw.old_label.to_array())
            .enumerate()
        {
            assert_eq!(label.to_bits(), old.to_bits(), "frame {index} axis {axis}");
        }
        assert_eq!(draw.label, draw.feet);
        assert_eq!(draw.cape, draw.vanilla_cape, "frame {index}");
    }
    let walked = local_position(&rig).z - 0.5;
    assert!(walked > 5.0, "walked {walked}");
}

/// A second player, in the local player's group: spawned, then moved one step along +x and
/// turned every sub-tick, as a 60 Hz server sends it.
const FAST_ID: i32 = 42;

fn spawn_fast_player(rig: &mut Rig) {
    rig.feed(S2CPlay::SpawnPlayer(s2c::SpawnPlayer {
        entity_id: FAST_ID,
        player_uuid: uuid::Uuid::from_u128(FAST_ID as u128),
        x: 0,
        y: 32 * 64,
        z: 32 * 2,
        yaw: Angle(0),
        pitch: Angle(0),
        current_item: 0,
        metadata: Vec::new(),
    }));
    rig.feed(server(&ServerMessage::FastEntities {
        op: FastEntitiesOp::Replace,
        ids: vec![FAST_ID],
    }));
    rig.world_tick();
}

/// The packets for the fast player's `step`-th sub-tick: four 32nds of a block along +x, and a
/// 256th of a turn every second sub-tick (to 147 degrees: the yaw never wraps).
fn move_fast_player(rig: &mut Rig, step: u64) {
    let turn = Angle((step / 2).min(105) as u8);
    rig.feed(S2CPlay::EntityTeleport(s2c::EntityTeleport {
        entity_id: FAST_ID,
        x: (step * 4) as i32,
        y: 32 * 64,
        z: 32 * 2,
        yaw: turn,
        pitch: Angle(0),
        on_ground: true,
    }));
    rig.feed(S2CPlay::EntityHeadLook(s2c::EntityHeadLook {
        entity_id: FAST_ID,
        yaw: turn,
    }));
}

/// The fast player as one frame draws it.
#[derive(Clone, Copy, Debug)]
struct FastDraw {
    /// Where its body is drawn (`render_position`).
    position: DVec3,
    /// Its cape's inputs, sampled as the driver samples a tracked player's.
    cape: CapeState,
    /// The F3+B look line's yaw and the Hitboxes mod's (head) yaw, as drawn.
    look_yaw: f32,
    head_yaw: f32,
    /// The look line's yaw with the frame's world partial (the old code).
    old_look_yaw: f32,
}

fn draw_fast(rig: &mut Rig, frame: Frame) -> FastDraw {
    let client = &mut rig.client;
    let session = client.session.as_ref().expect("session");
    let state = session.state();
    let tracked = state.entities.get(FAST_ID).expect("tracked");
    let position = tracked.render_position(&state.world, frame.world);
    let current = tracked.position(&state.world);
    let yaw = state
        .world
        .ecs
        .get::<&mc_world::Rotation>(tracked.entity)
        .map(|rotation| rotation.yaw)
        .expect("rotation");
    // The driver's call for a tracked player's cape (`upload_entities`).
    let cape = client.appearance.sub_ticked_cape_state(
        tracked.uuid.expect("uuid"),
        client.tick,
        current,
        position,
        tracked.step_partial(frame.world),
        frame.world,
        cape_body_yaw(&tracked.render, frame.world),
        0.0,
        0.0,
        false,
    );
    let lerp =
        |previous: f32, current: f32, partial: f32| previous + (current - previous) * partial;
    let look = tracked.step_partial(frame.world);
    FastDraw {
        position,
        cape,
        look_yaw: lerp(tracked.prev_rotation_yaw, yaw, look),
        head_yaw: lerp(tracked.render.prev_head_yaw, tracked.render.head_yaw, look),
        old_look_yaw: lerp(tracked.prev_rotation_yaw, yaw, frame.world),
    }
}

/// A fast entity at 60 Hz, frame by frame: its body, its cape's chase, its look (the F3+B line,
/// the Hitboxes mod's line) and a spectator's view of it only go forward, and the chase trails
/// the body by vanilla's three ticks of movement. Negative controls: the old look line (world
/// partial) swings about the smooth one, and the old chase (world tick) trailed by 11/3 ticks.
#[test]
fn at_sixty_hertz_a_fast_players_cape_and_look_move_with_its_body_in_every_frame() {
    let Some(rig) = Rig::new() else {
        return;
    };
    let mut rig = rig.announced().fast();
    spawn_fast_player(&mut rig);
    let uuid = uuid::Uuid::from_u128(FAST_ID as u128);
    let mut old_chase = rig
        .client
        .appearance
        .cape_chase(uuid)
        .expect("the tick keeps every player's chase");
    let mut shell = Shell::new();
    let mut draws = Vec::new();
    let mut view_yaws = Vec::new();
    let mut step = 0;
    for index in 1..=504 {
        let time = Shell::time(index, 3);
        for _ in 0..shell.due(time) {
            step += 1;
            move_fast_player(&mut rig, step);
        }
        let frame = frame(&mut rig, &mut shell, time);
        let session = rig.client.session.as_ref().expect("session");
        let tracked = session.state().entities.get(FAST_ID).expect("tracked");
        assert!(tracked.tps_fast, "a fast entity");
        if frame.ran.is_some_and(|sub_tick| sub_tick.is_world_tick()) {
            old_chase.tick(tracked.position(&session.state().world), rig.client.tick);
        }
        let draw = draw_fast(&mut rig, frame);
        let old = old_chase.state(draw.position, frame.world, 0.0, 0.0, 0.0, false);
        // A spectator looking out of it (`S43PacketCamera`).
        let session = rig.client.session.as_mut().expect("session");
        session.set_render_view_entity(FAST_ID);
        view_yaws.push(f64::from(
            session.render_view_rotation(frame.world).expect("view").0,
        ));
        let local_id = session.state().local.entity_id;
        session.set_render_view_entity(local_id);
        draws.push((index, draw, old.chase_dx));
    }
    let moved = draws.last().unwrap().1.position.x - draws[0].1.position.x;
    assert!(moved > 20.0, "moved {moved}");
    let forward = |values: Vec<f64>, what: &str| {
        let back = largest_step_back(values);
        assert!(back <= 1e-6, "{what} ran back by {back}");
    };
    forward(draws.iter().map(|d| d.1.position.x).collect(), "the body");
    forward(
        draws
            .iter()
            .map(|d| d.1.position.x + d.1.cape.chase_dx)
            .collect(),
        "the cape's chase",
    );
    forward(
        draws.iter().map(|d| f64::from(d.1.look_yaw)).collect(),
        "the look line",
    );
    forward(
        draws.iter().map(|d| f64::from(d.1.head_yaw)).collect(),
        "the head line",
    );
    forward(view_yaws.clone(), "the spectator's view");
    // Settled (one step of 4/32 per sub-tick): vanilla's offset, three ticks of movement.
    let speed = 3.0 * 4.0 / 32.0;
    for (index, draw, old) in &draws[draws.len() - 144..] {
        assert!(
            (draw.cape.chase_dx + 3.0 * speed).abs() < 1e-5,
            "frame {index}: {}",
            draw.cape.chase_dx
        );
        assert!(
            (old + 11.0 / 3.0 * speed).abs() < 1e-5,
            "frame {index}: the old offset {old}"
        );
    }
    // The old look line (the world partial on the sub-tick's samples) only goes forward too,
    // but swings about the smooth one by more than a third of a sub-tick's turn (a 256th of a
    // turn every second sub-tick).
    let old_look = spread(
        draws
            .iter()
            .map(|d| f64::from(d.1.old_look_yaw - d.1.look_yaw)),
    );
    assert!(
        old_look > 360.0 / 256.0 / 3.0,
        "old look line swung by {old_look}"
    );
    eprintln!(
        "60 Hz fast player, {speed:.4} blocks a tick: the cape trails by {:.4} (vanilla {:.4}, \
         the old chase {:.4}); the old look line swung by {old_look:.3} degrees",
        -draws.last().unwrap().1.cape.chase_dx,
        3.0 * speed,
        -draws.last().unwrap().2,
    );
}

/// The 20 TPS guarantee for another player: not fast, so it is sampled with the frame's
/// partial and its chase is vanilla's tick, bit for bit.
#[test]
fn at_the_vanilla_rate_another_players_cape_is_unchanged() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    rig.feed(S2CPlay::SpawnPlayer(s2c::SpawnPlayer {
        entity_id: FAST_ID,
        player_uuid: uuid::Uuid::from_u128(FAST_ID as u128),
        x: 0,
        y: 32 * 64,
        z: 32 * 2,
        yaw: Angle(0),
        pitch: Angle(0),
        current_item: 0,
        metadata: Vec::new(),
    }));
    rig.world_tick();
    let uuid = uuid::Uuid::from_u128(FAST_ID as u128);
    let mut vanilla_chase = rig.client.appearance.cape_chase(uuid).expect("chase");
    let mut shell = Shell::new();
    let mut step = 0;
    for index in 1..=216 {
        let time = Shell::time(index, 1);
        for _ in 0..shell.due(time) {
            step += 1;
            move_fast_player(&mut rig, step);
        }
        let frame = frame(&mut rig, &mut shell, time);
        let session = rig.client.session.as_ref().expect("session");
        let state = session.state();
        let tracked = state.entities.get(FAST_ID).expect("tracked");
        assert!(!tracked.tps_fast);
        assert_eq!(
            tracked.step_partial(frame.world).to_bits(),
            frame.world.to_bits()
        );
        if frame.ran.is_some() {
            vanilla_chase.tick(tracked.position(&state.world), rig.client.tick);
            assert_eq!(rig.client.appearance.cape_chase(uuid), Some(vanilla_chase));
        }
        let draw = draw_fast(&mut rig, frame);
        let session = rig.client.session.as_ref().expect("session");
        let state = session.state();
        let tracked = state.entities.get(FAST_ID).expect("tracked");
        let vanilla = rig.client.appearance.cape_state(
            uuid,
            rig.client.tick,
            tracked.position(&state.world),
            draw.position,
            frame.world,
            cape_body_yaw(&tracked.render, frame.world),
            0.0,
            0.0,
            false,
        );
        assert_eq!(draw.cape, vanilla, "frame {index}");
        assert_eq!(draw.look_yaw.to_bits(), draw.old_look_yaw.to_bits());
    }
}

/// The leash's holder end and the fishing line's angler, for a player who turns and moves every
/// sub-tick: taken at the sub-tick's partial as both ends (`LocalLeashHolder::look_at`), the
/// leash is drawn where the sub-tick's partial puts it whatever world partial it is given.
#[test]
fn a_leash_holder_taken_at_a_partial_draws_there_at_any_partial() {
    let holder = crate::app::entrender::LocalLeashHolder {
        network_id: 1,
        position: DVec3::new(0.0, 64.0, 0.0),
        tick_position: DVec3::new(0.0, 64.0, 0.0),
        width: 0.6,
        height: 1.8,
        prev_yaw: 30.0,
        yaw: 36.0,
        prev_pitch: 10.0,
        pitch: 4.0,
        eye_height: 1.62,
    };
    let anchor = |holder: crate::app::entrender::LocalLeashHolder, partial: f32| {
        super::super::leash_holder_anchor(
            holder.position,
            holder.prev_yaw,
            holder.yaw,
            holder.prev_pitch,
            holder.pitch,
            holder.eye_height,
            false,
            partial,
        )
    };
    for partial in [0.0_f32, 0.4, 1.0] {
        let expected = anchor(holder, partial);
        let taken = holder.look_at(partial);
        for world in [0.0_f32, 0.5, 0.95] {
            assert!((anchor(taken, world) - expected).length() < 1e-6);
        }
    }
    // The same holder at a whole world partial, as the vanilla rate never collapses it.
    assert_eq!(holder.look_at(0.0).yaw, holder.prev_yaw);
}

/// Step-ups drawn over a world tick, frame by frame at both rates.
#[path = "tps60_step_view_tests.rs"]
mod step_view;

/// The view between an S08 and the next tick, frame by frame at both rates.
#[path = "s08_view_tests.rs"]
mod s08_view;
