//! Where the local player is drawn between an S08 and the next tick, through the real client,
//! frame by frame at 144 fps (test only).
//!
//! java: `NetHandlerPlayClient.handlePlayerPosLook` places the player with
//! `Entity.setPositionAndRotation` (`:1275`), which assigns `prevPos` and `pos` but not
//! `lastTickPos`. The world, the entities and the player's own body are drawn from
//! `lastTickPos + (pos - lastTickPos) * partialTicks` (`RenderGlobal.setupTerrain`,
//! `RenderGlobal.renderEntities`, `RenderManager.cacheActiveRenderInfo`), so the view takes a part
//! of the shift at once and glides through the rest until the next tick. What vanilla lerps from
//! `prevPos` is at the new position at once: the crosshair (`Entity.getPositionEyes`), the
//! third-person camera's rays (`EntityRenderer.orientCamera`) and the block the fog and the FOV
//! ask for (`ActiveRenderInfo.projectViewFromEntity`).
//!
//! A server that moves the ground under a player sends such a shift every tick. Negative
//! control: the view that stands at the new position until the next tick, as this client drew it
//! before.
//!
//! A child of `visual` (its `Shell` and `frame`). Needs the vanilla jar; skips without it.

use super::*;
use mc_physics::PhysicsState;

/// All five of `S08PacketPlayerPosLook.EnumFlags`: x, y, z and both angles are relative.
const RELATIVE: u8 = 0x1F;

/// One tick's step of the ground: 4 blocks a second.
const SHIFT: DVec3 = DVec3::new(0.2, 0.0, 0.0);

fn s08(to: DVec3, flags: u8) -> S2CPlay {
    S2CPlay::PlayerPositionLook(s2c::PlayerPositionLook {
        x: to.x,
        y: to.y,
        z: to.z,
        yaw: 0.0,
        pitch: 0.0,
        flags,
    })
}

/// A client on a stone floor with room to walk along +Z and to be carried along +X.
fn on_wide_ground() -> Option<Rig> {
    let mut rig = Rig::new()?;
    let world = &mut rig
        .client
        .session
        .as_mut()
        .expect("session")
        .state_mut()
        .world;
    for x in -3..=15 {
        for z in -3..=15 {
            mc_render::terrain::fixture::place(world, BlockPos::new(x, 63, z), "minecraft:stone");
        }
    }
    Some(rig)
}

fn hold(rig: &mut Rig, key: &str) {
    let binding = rig.settings.keys.get(key).expect("binding").binding();
    rig.settings.keys.set_state(binding, true);
}

fn player(rig: &Rig) -> PhysicsState {
    rig.client
        .session
        .as_ref()
        .and_then(|session| session.predictor())
        .expect("player")
        .state
}

/// The packets of a frame that runs no tick: applied, and what the client answered.
fn packets_between_ticks(rig: &mut Rig) -> Vec<C2SPlay> {
    ShellApp::before_ticks(&mut rig.client, &mut rig.camera);
    let mut sent = Vec::new();
    while let Ok(message) = rig.to_net.try_recv() {
        if let ToNet::Send(packet) = message {
            sent.push(packet);
        }
    }
    sent
}

/// The camera `place_camera` leaves at `partial`.
fn view(rig: &Rig, partial: f32) -> Camera {
    let mut camera = rig.camera;
    rig.client.place_camera(&mut camera, partial);
    camera
}

/// The crosshair's eye at `partial`.
fn ray_eye(rig: &Rig, partial: f32) -> DVec3 {
    rig.client
        .render_pick_ray(partial, crate::session::LocalAimYaw::Camera)
        .expect("a local player")
        .0
}

#[track_caller]
fn assert_near(a: DVec3, b: DVec3, what: &str) {
    assert!((a - b).length() < 1e-9, "{what}: {a:?}, not {b:?}");
}

/// The view takes `partial` of the shift at once and all of it by the end of the tick, and the
/// step the player walks in that tick goes on under it. The physics, the C06 and the ticks after
/// are those of a player who only stands elsewhere.
#[test]
fn a_relative_s08_between_two_ticks_is_glided_through() {
    let (Some(mut rig), Some(mut unmoved)) = (on_wide_ground(), on_wide_ground()) else {
        return;
    };
    for rig in [&mut rig, &mut unmoved] {
        hold(rig, mc_render::input::keys::FORWARD);
        for _ in 0..10 {
            rig.world_tick();
        }
    }
    let before = player(&rig);
    let start = rig.client.camera_prev_pos.expect("a tick ran");
    let walked = before.pos - start;
    assert!(walked.z > 0.1, "walking: {walked:?}");
    let eye = before.eye_pos() - before.pos;

    rig.feed(s08(SHIFT, RELATIVE));
    let sent = packets_between_ticks(&mut rig);

    let after = player(&rig);
    assert_eq!(after.pos, before.pos + SHIFT);
    assert_eq!(after.vel, before.vel, "a relative axis keeps its motion");
    let [C2SPlay::PlayerPositionAndLook(answer)] = sent.as_slice() else {
        panic!("one C06 answers: {sent:?}");
    };
    assert_eq!(DVec3::new(answer.x, answer.y, answer.z), after.pos);
    assert!(!answer.on_ground);

    for partial in [0.0_f32, 0.25, 0.5, 0.75, 1.0] {
        assert_near(
            view(&rig, partial).pos,
            start + (walked + SHIFT) * f64::from(partial) + eye,
            "RenderManager.cacheActiveRenderInfo",
        );
    }

    for _ in 0..5 {
        rig.world_tick();
        unmoved.world_tick();
        let (moved, unmoved) = (player(&rig), player(&unmoved));
        assert_near(moved.pos, unmoved.pos + SHIFT, "the same walk");
        assert_near(moved.vel, unmoved.vel, "the same motion");
    }
}

/// `handlePlayerPosLook` places an absolute and a far one with the same call, and the view glides
/// through it as well.
#[test]
fn a_far_absolute_s08_is_glided_through_too() {
    let Some(mut rig) = on_wide_ground() else {
        return;
    };
    let start = rig.client.camera_prev_pos.expect("a tick ran");
    let to = DVec3::new(120.5, 80.0, -40.5);
    rig.feed(s08(to, 0));
    packets_between_ticks(&mut rig);
    let eye = player(&rig).eye_pos() - player(&rig).pos;
    for partial in [0.0_f32, 0.25, 1.0] {
        let want = start + (to - start) * f64::from(partial) + eye;
        assert_near(view(&rig, partial).pos, want, "RenderGlobal.setupTerrain");
        assert_near(ray_eye(&rig, partial), to + eye, "Entity.getPositionEyes");
    }
}

/// The first S08 in another dimension finds the new player where its constructor put it. There is
/// nothing to glide from: the first picture is drawn at the S08's position.
#[test]
fn the_first_s08_of_a_dimension_is_drawn_at_once() {
    let Some(mut rig) = on_wide_ground() else {
        return;
    };
    rig.feed(S2CPlay::Respawn(s2c::Respawn {
        dimension: -1,
        difficulty: 2,
        game_mode: 0,
        level_type: "default".into(),
    }));
    rig.world_tick();
    rig.world_tick();
    let to = DVec3::new(120.5, 80.0, -40.5);
    rig.feed(s08(to, 0));
    packets_between_ticks(&mut rig);
    assert_eq!(player(&rig).pos, to);
    for partial in [0.0_f32, 0.25, 1.0] {
        assert_eq!(view(&rig, partial).pos, player(&rig).eye_pos());
    }
}

/// What vanilla lerps from `prevPos` does not glide: the crosshair's ray starts at the new
/// position at once, the third-person camera's distance is measured from there, and the fog and
/// the FOV ask for the block there. The player's own body stays with the view.
#[test]
fn the_crosshair_and_the_other_readers_of_prev_pos_are_at_the_new_position_at_once() {
    let Some(mut rig) = on_wide_ground() else {
        return;
    };
    // A wall behind the player, within the third-person camera's four blocks.
    {
        let state = rig.client.session.as_mut().expect("session").state_mut();
        state.local.username = "Dev".to_owned();
        for x in -3..=3 {
            for y in 64..=70 {
                let pos = BlockPos::new(x, y, -2);
                mc_render::terrain::fixture::place(&mut state.world, pos, "minecraft:stone");
            }
        }
    }
    rig.client.mods.settings.set_enabled("nametags", true);
    let settings = &mut rig.client.mods.settings;
    settings.set_bool("nametags", "own_nametag", true);
    rig.client.x6_sync();
    hold(&mut rig, mc_render::input::keys::FORWARD);
    for _ in 0..3 {
        rig.world_tick();
    }
    for partial in [0.0_f32, 0.25, 1.0] {
        let eye = view(&rig, partial).pos;
        assert_eq!(ray_eye(&rig, partial), eye, "no S08: one point");
        assert_eq!(rig.client.prev_pos_lead(partial), DVec3::ZERO);
    }

    rig.feed(s08(DVec3::new(0.0, 0.0, 0.3), RELATIVE));
    packets_between_ticks(&mut rig);
    let exact = player(&rig).eye_pos();
    for partial in [0.0_f32, 0.25, 0.5, 1.0] {
        rig.client.third_person_view = 0;
        let eye = view(&rig, partial).pos;
        assert_eq!(ray_eye(&rig, partial), exact, "Entity.getPositionEyes");
        assert_eq!(eye == exact, partial == 1.0, "the view is on its way");
        // As `Client::frame` does before it places the camera.
        rig.client.view_lead = rig.client.prev_pos_lead(partial);
        assert_near(
            rig.client.fog_medium_point(eye),
            exact,
            "ActiveRenderInfo.projectViewFromEntity",
        );

        rig.client.third_person_view = 1;
        let session = rig.client.session.as_ref().expect("session");
        let distance = super::super::super::mods::w5_grass::third_person_camera_distance(
            &session.state().world,
            exact,
            0.0,
            0.0,
            1,
            false,
        );
        assert!(distance < 3.9, "the wall is behind: {distance}");
        assert_near(
            view(&rig, partial).pos,
            eye - interact::look_vector(0.0, 0.0) * distance,
            "EntityRenderer.orientCamera",
        );
        let label = rig.client.x6_own_nametag(session, partial);
        let feet = label.expect("the own label is on").1;
        assert_near(
            feet,
            eye - (exact - player(&rig).pos),
            "RenderManager.renderEntityStatic",
        );
    }
}

/// One frame of a ride.
#[derive(Clone, Copy, Debug)]
struct Seen {
    /// The camera.
    eye: DVec3,
    /// Where vanilla has it, kept beside the client from the physics' positions alone.
    vanilla: DVec3,
    /// The view that stands at an S08's position until the next tick.
    standing: DVec3,
}

/// `frames` frames at 144 fps with one relative S08 in every world tick, two frames into it.
fn ride(rig: &mut Rig, frames: u64, sub_ticks: u32) -> Vec<Seen> {
    let mut shell = Shell::new();
    let mut last_tick = rig.client.camera_prev_pos.expect("a tick ran");
    (1..=frames)
        .map(|index| {
            let mut start = player(rig).pos;
            if (10..15).contains(&(index * FRAME_STEP % FRAME_DIVISOR)) {
                rig.feed(s08(SHIFT, RELATIVE));
                start += SHIFT;
            }
            let frame = frame(rig, &mut shell, Shell::time(index, sub_ticks));
            if frame.ran.is_some() {
                // `World.updateEntityWithOptionalForce`: `lastTickPos = pos`, then the update.
                last_tick = start;
            }
            let state = player(rig);
            let eye = state.eye_pos() - state.pos;
            let partial = rig.client.tps_partial(frame.world);
            let glide = last_tick + (state.pos - last_tick) * f64::from(partial);
            Seen {
                eye: view(rig, frame.world).pos,
                vanilla: glide + eye,
                standing: glide + rig.client.prev_pos_lead(frame.world) + eye,
            }
        })
        .collect()
}

/// The most frames in a row that show the view where the frame before had it.
fn longest_stand(points: impl Iterator<Item = DVec3>) -> usize {
    let points: Vec<DVec3> = points.collect();
    let (mut run, mut longest) = (0, 0);
    for pair in points.windows(2) {
        run = if (pair[1] - pair[0]).length() < 1e-9 {
            run + 1
        } else {
            0
        };
        longest = longest.max(run);
    }
    longest
}

/// Walking and jumping on ground that moves by an S08 a tick: every picture is vanilla's, and
/// none stands still. The old view stood for the rest of each tick, the walk and the jump too.
#[test]
fn on_moving_ground_the_view_is_vanillas_in_every_frame() {
    for keys in [
        &[mc_render::input::keys::FORWARD][..],
        &[
            mc_render::input::keys::FORWARD,
            mc_render::input::keys::JUMP,
        ][..],
        &[][..],
    ] {
        let Some(mut rig) = on_wide_ground() else {
            return;
        };
        for key in keys {
            hold(&mut rig, key);
        }
        rig.world_tick();
        let seen = ride(&mut rig, 216, 1);
        for (index, seen) in seen.iter().enumerate() {
            assert_near(seen.eye, seen.vanilla, &format!("{keys:?}, frame {index}"));
        }
        let stands = longest_stand(seen.iter().map(|seen| seen.eye));
        let stood = longest_stand(seen.iter().map(|seen| seen.standing));
        assert!(stood >= 4, "{keys:?}: the old view stood for {stood}");
        if keys.is_empty() {
            // Only the ground moves: still between a tick and that tick's S08.
            assert!(stands <= 2, "stood for {stands} frames");
        } else {
            assert_eq!(stands, 0, "{keys:?}");
        }
    }
}

/// At 60 Hz the view glides to the end of the sub-tick the S08 came in, so no frame moves it
/// further than the view that took the whole shift at once.
#[test]
fn at_sixty_hertz_the_view_glides_through_the_sub_tick() {
    let Some(rig) = on_wide_ground() else {
        return;
    };
    let mut rig = rig.announced().fast();
    hold(&mut rig, mc_render::input::keys::FORWARD);
    rig.world_tick();
    let seen = ride(&mut rig, 216, 3);
    for (index, seen) in seen.iter().enumerate() {
        assert_near(seen.eye, seen.vanilla, &format!("frame {index}"));
    }
    let largest = |points: fn(&Seen) -> DVec3| {
        seen.windows(2)
            .map(|pair| (points(&pair[1]) - points(&pair[0])).length())
            .fold(0.0, f64::max)
    };
    let (glides, stands) = (largest(|seen| seen.eye), largest(|seen| seen.standing));
    assert!(glides <= stands + 1e-9, "{glides} a frame, over {stands}");
}
