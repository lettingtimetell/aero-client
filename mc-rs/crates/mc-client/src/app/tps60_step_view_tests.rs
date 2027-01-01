//! The 60 TPS mode's step-ups drawn over a world tick, through the real client, frame by frame
//! at 144 fps (test only).
//!
//! Walking up a slab and then a block, the player's own eye (the camera) and body (the F5 body,
//! `render_view_position`) rise together, never faster than vanilla's tick draws a half-block
//! step, trail the physics by at most two thirds of the step, and are back on the physics'
//! point within a world tick of each step. Jumping against a block, the tick that clears its top
//! rises no faster than the take-off. A correction in the middle of a step leaves nothing over.
//! At the vanilla rate every drawn point is the interpolation's, bit for bit. Negative controls:
//! the interpolation alone rises a half block within a sub-tick, and the jump's cleared tick
//! within one too.
//!
//! A child of `visual` (its `Shell` and `frame`). Needs the vanilla jar; skips without it.

use super::*;

/// A world tick at 144 fps is 36/5 frames: a step drawn over it rises this much a frame.
const HALF_STEP_PER_FRAME: f64 = 0.5 * FRAME_STEP as f64 / FRAME_DIVISOR as f64;

fn hold(rig: &mut Rig, key: &str) {
    let binding = rig.settings.keys.get(key).expect("binding").binding();
    rig.settings.keys.set_state(binding, true);
}

/// The rig's floor along +Z to z = 30, with `ahead` placed on it from z = 3 on, and forward held.
fn scene(rig: &mut Rig, ahead: &[(i32, &str)]) {
    let world = &mut rig
        .client
        .session
        .as_mut()
        .expect("session")
        .state_mut()
        .world;
    for x in -3..=3 {
        for z in -3..=30 {
            mc_render::terrain::fixture::place(world, BlockPos::new(x, 63, z), "minecraft:stone");
        }
        for &(z, name) in ahead {
            mc_render::terrain::fixture::place(world, BlockPos::new(x, 64, z), name);
        }
    }
    hold(rig, mc_render::input::keys::FORWARD);
}

/// A bottom slab at z = 3 and stone from z = 4: two half-block step-ups.
fn two_half_steps() -> Vec<(i32, &'static str)> {
    let mut ahead = vec![(3, "minecraft:stone_slab")];
    ahead.extend((4..=30).map(|z| (z, "minecraft:stone")));
    ahead
}

/// Bottom slabs from z = 3: one half-block step-up.
fn one_half_step() -> Vec<(i32, &'static str)> {
    (3..=30).map(|z| (z, "minecraft:stone_slab")).collect()
}

/// What one frame drew the player's own view and body at, beside the physics.
#[derive(Clone, Copy, Debug)]
struct Drawn {
    index: u64,
    /// The camera's eye (`place_camera`, first person).
    eye: DVec3,
    /// The body's feet (`render_view_position`).
    feet: DVec3,
    /// The interpolation alone: the feet the frame drew before step-ups were spread.
    interpolated: DVec3,
    /// The same from `lastTickPos`, which an S08 leaves: what the camera glides on until the next
    /// sub-tick.
    glide: DVec3,
    /// The physics' feet after the frame's ticks.
    physics: DVec3,
    /// The physics' eye height.
    eye_height: f64,
}

fn draw(rig: &mut Rig, index: u64, frame: Frame) -> Drawn {
    let mut camera = rig.camera;
    rig.client.place_camera(&mut camera, frame.world);
    let feet = rig.client.render_view_position(&camera, frame.world);
    let client = &rig.client;
    let predictor = client
        .session
        .as_ref()
        .and_then(|session| session.predictor())
        .expect("player");
    let interpolated = super::super::super::interpolated_feet(
        client
            .camera_prev_pos
            .filter(|_| client.camera_prev_corrections == predictor.corrections),
        &predictor.state,
        client.tps_partial(frame.world),
    );
    let glide = super::super::super::interpolated_feet(
        client.camera_prev_pos,
        &predictor.state,
        client.tps_partial(frame.world),
    );
    Drawn {
        index,
        eye: camera.pos,
        feet,
        interpolated,
        glide,
        physics: predictor.state.pos,
        eye_height: predictor.state.eye_pos().y - predictor.state.pos.y,
    }
}

/// `frames` frames of the shell at 144 fps from a world-tick boundary, each drawn.
fn play(rig: &mut Rig, frames: u64, sub_ticks: u32) -> Vec<Drawn> {
    let mut shell = Shell::new();
    (1..=frames)
        .map(|index| {
            let frame = frame(rig, &mut shell, Shell::time(index, sub_ticks));
            draw(rig, index, frame)
        })
        .collect()
}

/// The largest rise from one frame to the next.
fn largest_rise(values: impl IntoIterator<Item = f64>) -> f64 {
    let values: Vec<f64> = values.into_iter().collect();
    values
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .fold(0.0, f64::max)
}

#[test]
fn at_sixty_hertz_a_step_up_is_drawn_over_a_world_tick() {
    let Some(rig) = Rig::new() else {
        return;
    };
    let mut rig = rig.announced().fast();
    scene(&mut rig, &two_half_steps());
    let drawn = play(&mut rig, 288, 3);
    let last = drawn.last().expect("frames");
    assert!(
        (last.physics.y - 65.0).abs() < 1e-9 && last.feet == last.interpolated,
        "climbed both steps and settled: {last:?}"
    );

    // Negative control: the interpolation alone rises a half block within a sub-tick.
    let jolt = largest_rise(drawn.iter().map(|d| d.interpolated.y));
    assert!(
        jolt > 0.15,
        "the interpolation's largest rise a frame: {jolt}"
    );

    // The partials are `f32`: a frame's rise is exact to about 1e-8.
    let rise = largest_rise(drawn.iter().map(|d| d.eye.y));
    assert!(
        rise <= HALF_STEP_PER_FRAME + 1e-6,
        "the eye rose {rise} in a frame, over {HALF_STEP_PER_FRAME}"
    );
    for d in &drawn {
        assert!(
            (d.eye.y - d.feet.y - d.eye_height).abs() < 1e-9 && d.eye.x == d.feet.x,
            "frame {}: the camera and the body part: {d:?}",
            d.index
        );
        let lag = d.interpolated.y - d.feet.y;
        assert!(
            (-1e-12..=0.5 * 2.0 / 3.0 + 1e-9).contains(&lag),
            "frame {}: drawn {lag} below the interpolation",
            d.index
        );
    }
    // Back on the physics' point within a world tick (36/5 frames) of each step.
    let mut behind = 0;
    for d in &drawn {
        if d.feet == d.interpolated {
            behind = 0;
        } else {
            behind += 1;
            assert!(behind <= 8, "frame {}: still behind the step", d.index);
        }
    }
}

#[test]
fn at_the_vanilla_rate_the_view_and_body_are_the_interpolation() {
    let Some(mut rig) = Rig::new() else {
        return;
    };
    scene(&mut rig, &two_half_steps());
    let drawn = play(&mut rig, 288, 1);
    assert!((drawn.last().expect("frames").physics.y - 65.0).abs() < 1e-9);
    for d in &drawn {
        assert_eq!(d.feet, d.interpolated, "frame {}", d.index);
        assert_eq!(
            d.eye.y,
            d.interpolated.y + d.eye_height,
            "frame {}",
            d.index
        );
    }
}

/// A correction in the middle of a step: from the frame that applies it on, the view and body
/// are the interpolation's again, with nothing of the step left over.
#[test]
fn a_correction_in_the_middle_of_a_step_leaves_nothing_over() {
    let Some(rig) = Rig::new() else {
        return;
    };
    let mut rig = rig.announced().fast();
    scene(&mut rig, &one_half_step());
    let mut shell = Shell::new();
    let mut corrected = None;
    for index in 1..=288 {
        let frame = frame(&mut rig, &mut shell, Shell::time(index, 3));
        let d = draw(&mut rig, index, frame);
        match corrected {
            None if d.feet != d.interpolated => {
                // Mid-step: the server puts the player back where the physics stands.
                rig.feed(S2CPlay::PlayerPositionLook(s2c::PlayerPositionLook {
                    x: d.physics.x,
                    y: d.physics.y,
                    z: d.physics.z,
                    yaw: 0.0,
                    pitch: 0.0,
                    flags: 0,
                }));
                corrected = Some(index);
            }
            Some(at) if index > at => {
                assert_eq!(d.feet, d.interpolated, "frame {index}");
                assert_eq!(d.eye.y, d.glide.y + d.eye_height, "frame {index}");
            }
            _ => {}
        }
    }
    assert!(corrected.is_some(), "no step was being drawn");
}

/// The replay's "small snap" jumping up a block: against a one-block wall, holding forward and
/// jump, the tick that clears the top moves its whole rise in one sub-tick and holds. Drawn over
/// the tick, the eye rises no faster than at the take-off; the interpolation alone rises faster.
#[test]
fn at_sixty_hertz_a_jump_up_a_block_rises_no_faster_than_its_take_off() {
    let Some(rig) = Rig::new() else {
        return;
    };
    let mut rig = rig.announced().fast();
    let wall: Vec<(i32, &str)> = (2..=30).map(|z| (z, "minecraft:stone")).collect();
    scene(&mut rig, &wall);
    // Walk into the wall, then jump.
    let _ = play(&mut rig, 72, 3);
    hold(&mut rig, mc_render::input::keys::JUMP);
    let drawn = play(&mut rig, 144, 3);
    assert!(
        drawn.iter().any(|d| d.physics.y >= 65.0) && drawn[0].physics.y < 64.5,
        "jumped onto the block"
    );
    // A frame is 5/12 of a sub-tick. The take-off's sub-tick rises about 0.15 (0.0625 a frame);
    // the cleared tick's 0.248 in one sub-tick would be 0.103 a frame.
    let per_frame =
        |sub_tick_rise: f64| sub_tick_rise * (FRAME_STEP * 3) as f64 / FRAME_DIVISOR as f64;
    let rise = largest_rise(drawn.iter().map(|d| d.eye.y));
    assert!(rise <= per_frame(0.16), "the eye rose {rise} in a frame");
    let jolt = largest_rise(drawn.iter().map(|d| d.interpolated.y));
    assert!(
        jolt > per_frame(0.22),
        "the interpolation's largest rise a frame: {jolt}"
    );
}
