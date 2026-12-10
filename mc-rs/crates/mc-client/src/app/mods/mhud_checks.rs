//! View Bobbing Strength and Held Item Name against the vanilla code they change (2026-11-28),
//! and View Bobbing's Hand Only against vanilla's ON and OFF. Test-only.

use mc_math::DVec3;
use mc_render::entity::Mat4;
use mc_render::settings::ViewBobbing;
use mc_ui::screen_stack::ScreenCtx;
use mc_ui::widget::DrawList;
use mc_version::GameVersion;

use super::super::{menu_camera, Client};
use crate::app::config::{ClientConfig, LoginMode};

/// An offline client with its game dir in a temp folder (`None`: no vanilla jar here).
fn offline_client() -> Option<(Client, tempfile::TempDir)> {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = ClientConfig {
        game_dir: dir.path().to_path_buf(),
        login: LoginMode::Offline("Dev".to_owned()),
        ..ClientConfig::default()
    }
    .with_discovered_assets();
    if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
        eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
        return None;
    }
    let client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
    Some((client, dir))
}

/// A joined session (the local player exists). Keep the returned receiver alive: it is where the
/// session's packets go.
fn join(client: &mut Client) -> tokio::sync::mpsc::UnboundedReceiver<crate::net::ToNet> {
    join_as(client, GameVersion::V1_8_9)
}

/// [`join`], on a connection playing `version`.
fn join_as(
    client: &mut Client,
    version: GameVersion,
) -> tokio::sync::mpsc::UnboundedReceiver<crate::net::ToNet> {
    let (handle, to_game, to_net) = crate::net::channel::NetHandle::new_pair();
    let mut session = crate::session::Session::with_version(
        handle,
        crate::session::JoinSettings::default(),
        version,
    );
    to_game
        .try_send(crate::net::ToGame::Packet(
            mc_protocol::play::S2CPlay::JoinGame(mc_protocol::play::s2c::JoinGame {
                entity_id: 1,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 2,
                max_players: 20,
                level_type: "default".into(),
                reduced_debug_info: false,
            }),
        ))
        .expect("channel");
    session.poll(16);
    let predictor = session
        .predictor_mut()
        .expect("JoinGame builds the predictor");
    predictor.state.pos = DVec3::new(0.5, 64.0, 0.5);
    predictor.state.prev_pos = predictor.state.pos;
    client.session = Some(session);
    to_net
}

/// The local player mid-stride, between two ticks of `EntityPlayer.cameraYaw` (the bob's
/// amplitude) and `cameraPitch` (the tilt from moving up or down).
fn walking(client: &mut Client, camera_yaw: [f32; 2], camera_pitch: [f32; 2]) {
    let state = &mut client
        .session
        .as_mut()
        .and_then(|session| session.predictor_mut())
        .expect("joined")
        .state;
    state.prev_distance_walked_modified = 3.1;
    state.distance_walked_modified = 3.7;
    state.prev_camera_yaw = camera_yaw[0];
    state.camera_yaw = camera_yaw[1];
    state.prev_camera_pitch = camera_pitch[0];
    state.camera_pitch = camera_pitch[1];
}

/// The world camera's view matrix this frame, as `Client::frame` places it (the mods' settings
/// read as `m3_shell_frame` reads them first in every frame).
fn view(client: &mut Client) -> Mat4 {
    client.m3.sync(&client.mods.settings);
    let mut camera = menu_camera();
    client.place_camera(&mut camera, 0.37);
    camera.view
}

fn bits(matrix: Mat4) -> [u32; 16] {
    matrix.to_cols_array().map(f32::to_bits)
}

/// View Bobbing Strength scales vanilla's bob the way `setupViewBobbing` applies it: the amplitude
/// and the tilt. At 100 % (its default) the camera is vanilla's bit for bit; at 50 % it is exactly
/// vanilla's for a player whose amplitude and tilt are half as large (halving a float is exact);
/// at 0 % it is the camera with vanilla's View Bobbing off; at 200 % twice the amplitude and tilt.
#[test]
fn view_bobbing_strength_scales_vanillas_bob() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    let _net = join(&mut client);
    let (stride_yaw, stride_pitch) = ([0.08_f32, 0.1], [0.4_f32, 0.6]);
    walking(&mut client, stride_yaw, stride_pitch);
    let vanilla = view(&mut client);
    let scaled = |by: f32| (stride_yaw.map(|v| v * by), stride_pitch.map(|v| v * by));

    client.mods.settings.set_enabled("view_bobbing", true);
    assert_eq!(bits(view(&mut client)), bits(vanilla), "100% is vanilla");

    for by in [0.5_f32, 2.0] {
        client
            .mods
            .settings
            .set_f32("view_bobbing", "strength", by * 100.0);
        let strength = view(&mut client);
        client.mods.settings.set_enabled("view_bobbing", false);
        let (yaw, pitch) = scaled(by);
        walking(&mut client, yaw, pitch);
        let expected = view(&mut client);
        walking(&mut client, stride_yaw, stride_pitch);
        client.mods.settings.set_enabled("view_bobbing", true);
        assert_eq!(bits(strength), bits(expected), "{}%", by * 100.0);
        assert_ne!(bits(strength), bits(vanilla), "{}% moves it", by * 100.0);
    }

    client
        .mods
        .settings
        .set_f32("view_bobbing", "strength", 0.0);
    let none = view(&mut client);
    client.mods.settings.set_enabled("view_bobbing", false);
    client.settings.view_bobbing = false;
    let off = view(&mut client);
    assert_eq!(none, off, "0% is no bob at all");
    // Vanilla's switch still rules: off is off, whatever the strength.
    client.mods.settings.set_enabled("view_bobbing", true);
    client
        .mods
        .settings
        .set_f32("view_bobbing", "strength", 200.0);
    assert_eq!(bits(view(&mut client)), bits(off));
    // The setting starts at today's bob.
    let fresh = mc_mods::ModSettings::new();
    assert_eq!(fresh.f32("view_bobbing", "strength"), 100.0, "the default");
    assert!(!fresh.enabled("view_bobbing"), "off by default");
}

/// The held item bobs with the same strength (`renderHand`'s `setupViewBobbing`): the matrix the
/// hand's render phase gets is vanilla's at 100 %, and at 50 % and 200 % exactly vanilla's for a
/// player whose amplitude and tilt are half or twice as large. The phase needs a GPU.
#[test]
fn the_held_items_bob_follows_the_strength() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    let gpu = match mc_render::Gpu::headless(64, 64, mc_render::GpuOptions::default()) {
        Ok(gpu) => gpu,
        Err(error) => {
            eprintln!("skip: no GPU adapter: {error}");
            return;
        }
    };
    let mut phases = mc_render::PhaseList::new();
    client.install(&gpu, &mut phases, 64, 64);
    let _net = join(&mut client);
    let (stride_yaw, stride_pitch) = ([0.08_f32, 0.1], [0.4_f32, 0.6]);
    // `Client::frame`: the settings as `m3_shell_frame` read them, then the hand's inputs.
    let hand = |client: &mut Client, camera_yaw: [f32; 2], camera_pitch: [f32; 2]| {
        walking(client, camera_yaw, camera_pitch);
        client.m3.sync(&client.mods.settings);
        client.drive_first_person(0.37);
        client
            .render
            .as_ref()
            .expect("installed")
            .first_person
            .with(|phase| phase.view_bobbing)
    };
    let vanilla = hand(&mut client, stride_yaw, stride_pitch);
    client.mods.settings.set_enabled("view_bobbing", true);
    assert_eq!(
        bits(hand(&mut client, stride_yaw, stride_pitch)),
        bits(vanilla),
        "100% is vanilla"
    );
    for by in [0.5_f32, 2.0] {
        client.mods.settings.set_enabled("view_bobbing", true);
        client
            .mods
            .settings
            .set_f32("view_bobbing", "strength", by * 100.0);
        let strength = hand(&mut client, stride_yaw, stride_pitch);
        client.mods.settings.set_enabled("view_bobbing", false);
        let scaled = |values: [f32; 2]| values.map(|value| value * by);
        let expected = hand(&mut client, scaled(stride_yaw), scaled(stride_pitch));
        assert_eq!(bits(strength), bits(expected), "{}%", by * 100.0);
        assert_ne!(bits(strength), bits(vanilla), "{}% moves it", by * 100.0);
    }
}

/// The held item follows the same strength as the world camera: in both of vanilla's
/// `setupViewBobbing` sites (`setupCameraTransform` and `renderHand`) the bob is the
/// strength's matrix, the closure's result, never computed and then dropped.
#[test]
fn both_bob_sites_use_the_strengths_matrix() {
    let source = include_str!("../driver.rs");
    let site = |start: &str, end: &str| {
        let (_, rest) = source.split_once(start).expect("a bob site's start");
        rest.split_once(end).expect("a bob site's end").0.to_owned()
    };
    let hand = site(
        "fn drive_first_person(&self, partial_ticks: f32) {",
        "let [prev_arm_yaw, arm_yaw, prev_arm_pitch, arm_pitch] = arm;",
    );
    let camera = site(
        "fn place_camera(&self, camera: &mut Camera, partial_ticks: f32) {",
        "let portal = portal_camera_transform(",
    );
    for (name, body) in [
        ("the held item's bob site", hand),
        ("the world camera's bob site", camera),
    ] {
        let (before, after) = body
            .split_once("self.view_bob(vanilla, state, partial_ticks)")
            .unwrap_or_else(|| panic!("{name}: the bob goes through View Bobbing Strength"));
        assert!(
            before.contains("let vanilla = view_bobbing_transform(state, partial_ticks);"),
            "{name}: from vanilla's bob"
        );
        assert!(
            after.trim_start().starts_with('}'),
            "{name}: the strength's matrix is what the closure returns"
        );
    }
}

/// The local player mid-way through the hurt shake (`EntityLivingBase.hurtTime` 7 of 10).
fn hurt(client: &mut Client) {
    let local = &mut client.session.as_mut().expect("joined").state_mut().local;
    local.hurt_time = 7;
    local.max_hurt_time = 10;
}

/// The mods a View Bobbing case turns on, all off.
fn bob_mods_off(client: &mut Client) {
    for id in ["view_bobbing", "no_hurt_cam", "old_animations", "zoom"] {
        client.mods.settings.set_enabled(id, false);
    }
}

/// Set up one View Bobbing case on top of the cases before it.
fn bob_case(client: &mut Client, case: &str) {
    let settings = &mut client.mods.settings;
    match case {
        "View Bobbing Strength 200%" => {
            settings.set_enabled("view_bobbing", true);
            settings.set_f32("view_bobbing", "strength", 200.0);
        }
        "hurt shake" => hurt(client),
        "No Hurt Cam 50%" => {
            settings.set_enabled("no_hurt_cam", true);
            settings.set_f32("no_hurt_cam", "intensity", 50.0);
        }
        "1.7 Animations" => {
            settings.set_enabled("old_animations", true);
        }
        "zoomed" => {
            settings.set_enabled("zoom", true);
            settings.set_bool("zoom", mc_mods::mods::zoom::SHOW_HAND, true);
            client.m3.sync(&client.mods.settings);
            client.m3.zoom.drive(true, 1.0);
            assert!(client.m3.zoom.active, "zoomed");
        }
        _ => {}
    }
}

/// View Bobbing: Hand Only keeps the world camera still. Walking, its camera is OFF's bit for bit
/// and ON's is not, in 1.8.9 and 1.7.10, at View Bobbing Strength's 200 %, and during the hurt
/// shake, which still plays (vanilla's `setupCameraTransform` runs `hurtCameraEffect` whatever
/// `viewBobbing` says) and which No Hurt Cam still scales.
#[test]
fn hand_only_keeps_the_world_camera_still() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    fn camera(client: &mut Client, mode: ViewBobbing) -> [u32; 16] {
        client.settings.set_view_bobbing_mode(mode);
        bits(view(client))
    }
    for version in GameVersion::ALL {
        let _net = join_as(&mut client, version);
        walking(&mut client, [0.08, 0.1], [0.4, 0.6]);
        bob_mods_off(&mut client);
        let unhurt = camera(&mut client, ViewBobbing::Off);
        for case in [
            "vanilla",
            "View Bobbing Strength 200%",
            "hurt shake",
            "No Hurt Cam 50%",
        ] {
            bob_case(&mut client, case);
            let still = camera(&mut client, ViewBobbing::Off);
            assert_ne!(
                camera(&mut client, ViewBobbing::On),
                still,
                "{version:?}, {case}: ON bobs the camera"
            );
            assert_eq!(
                camera(&mut client, ViewBobbing::HandOnly),
                still,
                "{version:?}, {case}: Hand Only's camera is OFF's"
            );
            if case == "hurt shake" {
                assert_ne!(
                    still, unhurt,
                    "{version:?}: the hurt shake moves the camera"
                );
            }
        }
    }
}

/// View Bobbing: Hand Only bobs the held item exactly as ON does: the matrix the hand's render
/// phase gets is ON's bit for bit and OFF's is not, in 1.8.9 and 1.7.10, at View Bobbing
/// Strength's 200 %, during the hurt shake, with No Hurt Cam, with 1.7 Animations on and zoomed
/// with the held item shown. The phase needs a GPU.
#[test]
fn hand_only_bobs_the_held_item_as_on_does() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    let gpu = match mc_render::Gpu::headless(64, 64, mc_render::GpuOptions::default()) {
        Ok(gpu) => gpu,
        Err(error) => {
            eprintln!("skip: no GPU adapter: {error}");
            return;
        }
    };
    let mut phases = mc_render::PhaseList::new();
    client.install(&gpu, &mut phases, 64, 64);
    // `Client::frame`: the settings as `m3_shell_frame` and `m5_frame_camera` read them, then the
    // hand's inputs.
    fn hand(client: &mut Client, mode: ViewBobbing) -> [u32; 16] {
        client.settings.set_view_bobbing_mode(mode);
        client.m3.sync(&client.mods.settings);
        client.m5_frame_camera(&mut menu_camera(), 0.37);
        client.drive_first_person(0.37);
        bits(
            client
                .render
                .as_ref()
                .expect("installed")
                .first_person
                .with(|phase| phase.view_bobbing),
        )
    }
    for version in GameVersion::ALL {
        let _net = join_as(&mut client, version);
        walking(&mut client, [0.08, 0.1], [0.4, 0.6]);
        bob_mods_off(&mut client);
        for case in [
            "vanilla",
            "View Bobbing Strength 200%",
            "hurt shake",
            "No Hurt Cam 50%",
            "1.7 Animations",
            "zoomed",
        ] {
            bob_case(&mut client, case);
            let bobbing = hand(&mut client, ViewBobbing::On);
            assert_ne!(
                hand(&mut client, ViewBobbing::Off),
                bobbing,
                "{version:?}, {case}: ON bobs the hand"
            );
            assert_eq!(
                hand(&mut client, ViewBobbing::HandOnly),
                bobbing,
                "{version:?}, {case}: Hand Only's hand is ON's"
            );
        }
        assert!(
            client
                .render
                .as_ref()
                .expect("installed")
                .first_person
                .with(|phase| phase.old_animations.is_some()),
            "{version:?}: the hand took 1.7 Animations' path"
        );
    }
}

/// Held Item Name, on by default (vanilla), off hides the name vanilla shows above the hotbar for
/// two seconds after you switch items.
#[test]
fn held_item_name_hides_the_name_above_the_hotbar() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    let _net = join(&mut client);
    let ctx = ScreenCtx::new(client.screen_resolution(854, 480), 0.0);
    let draw = |client: &mut Client, highlight_ticks: i32| {
        client.hud.held_item_name = "Diamond Sword".to_owned();
        client.hud.highlight_ticks = highlight_ticks;
        // `Client::frame`: the mod hooks, then `build_ui` draws the vanilla HUD.
        client.m1_frame();
        let mut list = DrawList::new();
        client
            .hud
            .draw(&mut list, &mut client.font, None, &ctx, &client.player_hud);
        list
    };
    let without_name = draw(&mut client, 0);
    assert!(
        draw(&mut client, 40) != without_name,
        "on (the default): the name is drawn"
    );
    client.mods.settings.set_enabled("held_item_name", false);
    assert!(
        draw(&mut client, 40) == without_name,
        "off: the name is not drawn"
    );
    assert_eq!(client.hud.highlight_ticks, 40, "its timer is untouched");
    client.mods.settings.set_enabled("held_item_name", true);
    assert!(draw(&mut client, 40) != without_name, "on again: drawn");
}
