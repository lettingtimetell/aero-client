//! A graphics change made while the world is still being meshed must not lose sections.
//!
//! A mesher setting (Fancy/Fast, smooth lighting, Connected Textures, Tall Grass, a shader pack's
//! mesher mode) re-meshes every section on screen: the queue cancels the meshes it is building,
//! finished meshes waiting for upload are dropped, and the sections that have GPU buffers are
//! queued again. A section that was being meshed for the first time, or again after a resource
//! reload (which drops every buffer), had no buffer yet, so nothing queued it again: it stayed
//! invisible, a hole in the world, until a block in it changed. Seen with Connected Textures
//! switched on (a reload) and its mode changed a moment later: the far chunks never came back.
//! java: `RenderGlobal.loadRenderers` rebuilds every `RenderChunk` of the view area.

mod common;

use std::time::{Duration, Instant};

use common::{config, gpu, pump, pump_until, serve_join, CHUNK};
use mc_client::app::Client;
use mc_math::ChunkPos;
use mc_physics::state::MoveInput;
use mc_protocol::play::s2c;
use mc_render::PhaseList;
use mc_ui::screens::Action;
use tokio::net::TcpListener;

const WIDTH: u32 = 854;
const HEIGHT: u32 = 480;
const PLAYER: i32 = 55;
/// Chunks around spawn, each with a stone floor in section 0: one section to mesh per chunk.
const RADIUS: i32 = 6;

fn idle(client: &Client) -> bool {
    client.mesh_queue_len() == 0
        && client.mesh_queue_in_flight_len() == 0
        && client.mesh_queue_deferred_len() == 0
}

/// Resource reloads one after another while the world is being meshed again (the Mipmap Levels
/// slider moved twice, a pack switched while chunks load after joining, F3+T pressed twice): a
/// reload drops every buffer and the old terrain renderer with the finished meshes still waiting
/// for upload in it. Those sections had no buffer to be queued again from: holes in the world
/// (seen after a Mipmap Levels 4 -> 0 -> 2 -> 4 round trip: everything past the nearest chunks
/// was gone). java: `RenderGlobal.loadRenderers` rebuilds every `RenderChunk` of the view area.
#[test]
fn reloads_in_a_row_keep_every_section() {
    meshed_world(|client, gpu, phases, camera, expected| {
        let still = MoveInput::default();
        let mut progress = |_: &str, _: i32| {};
        for frames in [0, 1, 2, 3, 1, 0, 2] {
            client
                .reload_resource_packs(Some(gpu), Some(phases), &mut progress)
                .expect("the reload succeeds");
            for _ in 0..frames {
                pump(client, gpu, phases, camera, &still);
            }
        }
        settle(client, gpu, phases, camera, &still);
        assert_eq!(
            client.uploaded_section_count(),
            expected,
            "every floor section is meshed again after the reloads"
        );
    });
}

/// Packs that change beside the game: what is on screen stays until the new packs are in place,
/// and the first picture with them has every section again, meshed with the new models. The same
/// when a second change follows at once.
#[test]
fn packs_that_change_beside_the_game_keep_every_section() {
    meshed_world(|client, gpu, phases, camera, expected| {
        let still = MoveInput {
            pitch: common::SPAWN_PITCH,
            ..MoveInput::default()
        };
        let packs = tempfile::tempdir().expect("packs");
        repaint_stone(packs.path(), "Magenta", [255, 0, 255]);
        client.config.resource_pack_dir = packs.path().to_path_buf();
        settle(client, gpu, phases, camera, &still);
        // Some of the HUD's pixels.
        assert!(magenta(gpu) < 1_000);
        for (selected, again_after) in [(true, None), (false, None), (true, Some(2))] {
            let before = magenta(gpu);
            client.settings.resource_packs = if selected {
                vec!["Magenta".to_owned()]
            } else {
                Vec::new()
            };
            let mut frames = 0;
            client.schedule_pack_reload();
            loop {
                client.change_packs(gpu, phases);
                pump(client, gpu, phases, camera, &still);
                assert_eq!(client.uploaded_section_count(), expected);
                if !client.is_changing_packs() {
                    break;
                }
                assert_eq!(
                    magenta(gpu),
                    before,
                    "the old packs until then (new: {selected})"
                );
                frames += 1;
                if again_after == Some(frames) {
                    client.schedule_pack_reload();
                }
            }
            assert!(frames > 0, "the game went on meanwhile");
            let first = magenta(gpu);
            assert_eq!(first > 10_000, selected, "{first} pixels of the new stone");
            settle(client, gpu, phases, camera, &still);
            assert_eq!(client.uploaded_section_count(), expected);
            assert_eq!(
                magenta(gpu),
                first,
                "nothing came later (packs: {selected})"
            );
        }

        // Leaving the world while its sections are meshed for the new packs.
        client.settings.resource_packs.clear();
        client.schedule_pack_reload();
        let deadline = Instant::now() + Duration::from_secs(60);
        while !client.is_meshing_for_new_packs() {
            client.change_packs(gpu, phases);
            assert!(client.is_changing_packs() && Instant::now() < deadline);
            pump(client, gpu, phases, camera, &still);
        }
        client.disconnect();
        while client.is_changing_packs() {
            assert!(Instant::now() < deadline);
            pump(client, gpu, phases, camera, &still);
            client.change_packs(gpu, phases);
        }
        pump(client, gpu, phases, camera, &still);
        assert_eq!(client.uploaded_section_count(), 0);
        assert_eq!(client.mesh_queue_len(), 0);
    });
}

/// How many pixels of the last picture are magenta, in any light. The lowest rows don't count:
/// the bar that shows the change's progress covers some of them.
fn magenta(gpu: &mc_render::Gpu) -> usize {
    let picture = gpu.read_pixels().expect("readback");
    let texels = picture.chunks_exact(4);
    texels
        .take((WIDTH * (HEIGHT - 60)) as usize)
        .filter(|texel| texel[0] > 40 && texel[2] > 40 && texel[1] < texel[0] / 4)
        .count()
}

/// A folder pack whose stone is one flat colour.
fn repaint_stone(packs: &std::path::Path, name: &str, rgb: [u8; 3]) {
    let blocks = packs.join(name).join("assets/minecraft/textures/blocks");
    std::fs::create_dir_all(&blocks).expect("mkdir");
    std::fs::write(
        packs.join(name).join("pack.mcmeta"),
        br#"{"pack":{"pack_format":1,"description":"stone"}}"#,
    )
    .expect("mcmeta");
    image::RgbaImage::from_pixel(16, 16, image::Rgba([rgb[0], rgb[1], rgb[2], 255]))
        .save(blocks.join("stone.png"))
        .expect("stone.png");
}

fn settle(
    client: &mut Client,
    gpu: &mut mc_render::Gpu,
    phases: &mut PhaseList,
    camera: &mut mc_render::Camera,
    still: &MoveInput,
) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !idle(client) {
        pump(client, gpu, phases, camera, still);
        assert!(Instant::now() < deadline, "the mesh queue never went idle");
    }
    for _ in 0..60 {
        pump(client, gpu, phases, camera, still);
    }
}

/// Join a loopback server with a floor of chunks, wait until every section is meshed, run
/// `scenario` with the number of meshed sections, then leave.
fn meshed_world(
    scenario: impl FnOnce(
        &mut Client,
        &mut mc_render::Gpu,
        &mut PhaseList,
        &mut mc_render::Camera,
        usize,
    ),
) {
    let Some(mut gpu) = gpu(WIDTH, HEIGHT) else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(config) = config(dir.path(), "Dev") else {
        eprintln!("skip: no vanilla jar in this checkout");
        return;
    };
    let mut client = Client::new(config, &mut |_, _| {}).expect("start");
    let mut phases = PhaseList::new();
    client.install(&gpu, &mut phases, WIDTH, HEIGHT);
    let mut camera = mc_client::app::driver::menu_camera();
    camera.set_viewport(WIDTH, HEIGHT);
    let listener = client
        .runtime()
        .handle()
        .block_on(TcpListener::bind("127.0.0.1:0"))
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let chunks: Vec<ChunkPos> = (-RADIUS..=RADIUS)
        .flat_map(|x| (-RADIUS..=RADIUS).map(move |z| ChunkPos { x, z }))
        .collect();
    let server = client.runtime().handle().spawn(async move {
        let mut peer = serve_join(&listener, PLAYER, &chunks, 0b1).await;
        // Noon, and a negative time stands still: the light and the fog stay the same.
        peer.send(&s2c::TimeUpdate {
            total_world_time: 6000,
            world_time: -6000,
        })
        .await;
        peer.drain_until_closed().await;
    });
    client.connect("127.0.0.1", port);
    let still = MoveInput::default();
    pump_until(
        &mut client,
        &mut gpu,
        &mut phases,
        &mut camera,
        &still,
        Duration::from_secs(60),
        "every floor section meshed",
        |client| {
            client.ui.name() == "in_game"
                && client
                    .session()
                    .is_some_and(|session| session.world().is_chunk_loaded(CHUNK))
                && idle(client)
                && client.uploaded_section_count() > 0
        },
    );
    for _ in 0..60 {
        pump(&mut client, &mut gpu, &mut phases, &mut camera, &still);
    }
    let expected = client.uploaded_section_count();
    assert!(expected > 100, "most floor sections are meshed: {expected}");
    scenario(&mut client, &mut gpu, &mut phases, &mut camera, expected);
    client.disconnect();
    for _ in 0..5 {
        pump(&mut client, &mut gpu, &mut phases, &mut camera, &still);
    }
    let _ = client
        .runtime()
        .handle()
        .block_on(async { tokio::time::timeout(Duration::from_secs(10), server).await });
}

#[test]
fn a_graphics_change_during_meshing_keeps_every_section() {
    let Some(mut gpu) = gpu(WIDTH, HEIGHT) else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let Some(config) = config(dir.path(), "Dev") else {
        eprintln!("skip: no vanilla jar in this checkout");
        return;
    };
    let mut client = Client::new(config, &mut |_, _| {}).expect("start");
    let mut phases = PhaseList::new();
    client.install(&gpu, &mut phases, WIDTH, HEIGHT);
    let mut camera = mc_client::app::driver::menu_camera();
    camera.set_viewport(WIDTH, HEIGHT);

    let listener = client
        .runtime()
        .handle()
        .block_on(TcpListener::bind("127.0.0.1:0"))
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let chunks: Vec<ChunkPos> = (-RADIUS..=RADIUS)
        .flat_map(|x| (-RADIUS..=RADIUS).map(move |z| ChunkPos { x, z }))
        .collect();
    let server = client.runtime().handle().spawn(async move {
        let mut peer = serve_join(&listener, PLAYER, &chunks, 0b1).await;
        peer.drain_until_closed().await;
    });

    client.connect("127.0.0.1", port);
    let still = MoveInput::default();
    pump_until(
        &mut client,
        &mut gpu,
        &mut phases,
        &mut camera,
        &still,
        Duration::from_secs(60),
        "every floor section meshed",
        |client| {
            client.ui.name() == "in_game"
                && client
                    .session()
                    .is_some_and(|session| session.world().is_chunk_loaded(CHUNK))
                && idle(client)
                && client.uploaded_section_count() > 0
        },
    );
    for _ in 0..60 {
        pump(&mut client, &mut gpu, &mut phases, &mut camera, &still);
    }
    let expected = client.uploaded_section_count();
    assert!(expected > 100, "most floor sections are meshed: {expected}");

    // A reload (every buffer dropped, every section queued again), then graphics changes while
    // that re-mesh is under way, a few times.
    let mut progress = |_: &str, _: i32| {};
    for round in 0..4 {
        client
            .reload_resource_packs(Some(&gpu), Some(&mut phases), &mut progress)
            .expect("the reload succeeds");
        for _ in 0..=round {
            pump(&mut client, &mut gpu, &mut phases, &mut camera, &still);
        }
        client.settings.ambient_occlusion = if client.settings.ambient_occlusion > 0 {
            0
        } else {
            2
        };
        client.handle_action(Action::SaveSettings);
        pump(&mut client, &mut gpu, &mut phases, &mut camera, &still);
        client.settings.fancy_graphics = !client.settings.fancy_graphics;
        client.handle_action(Action::SaveSettings);
    }

    let deadline = Instant::now() + Duration::from_secs(60);
    while !idle(&client) {
        pump(&mut client, &mut gpu, &mut phases, &mut camera, &still);
        assert!(Instant::now() < deadline, "the mesh queue never went idle");
    }
    for _ in 0..60 {
        pump(&mut client, &mut gpu, &mut phases, &mut camera, &still);
    }
    assert_eq!(
        client.uploaded_section_count(),
        expected,
        "every floor section is meshed again after the graphics changes"
    );

    client.disconnect();
    for _ in 0..5 {
        pump(&mut client, &mut gpu, &mut phases, &mut camera, &still);
    }
    let _ = client
        .runtime()
        .handle()
        .block_on(async { tokio::time::timeout(Duration::from_secs(10), server).await });
}
