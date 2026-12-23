//! The achievements of a recorded game in its replay: the panel of an unlock runs on the
//! recording's clock, the hint to open the inventory is the viewer's own and stays away, and the
//! client's own notices, which use the same panel, stay on the PC's clock. Test-only.

use std::time::{Duration, Instant};

use mc_physics::state::MoveInput;
use mc_protocol::play::s2c::{JoinGame, StatisticEntry, Statistics};
use mc_protocol::play::S2CPlay;
use mc_protocol::PacketBuffer;
use mc_replay::{Record, ReplayMeta, ReplayTime, StreamId};
use mc_ui::screen_stack::ScreenCtx;
use mc_ui::screens::stats::AchievementToast;
use mc_ui::widget::DrawList;

use super::super::super::{atlas_texture_key, Client};
use super::codec::{FrameRecord, KeyRecord, TickRecord, KIND_FRAME, KIND_TICK};
use crate::app::config::{ClientConfig, LoginMode};

const TICK_US: ReplayTime = 50_000;
/// The recording ran at 45 frames a second.
const FRAME_US: ReplayTime = 22_222;
const FRAMES: u64 = 900;
/// The recorded frame that brings the unlock. A tick runs in it that was due 22 ms earlier, so a
/// replay's frame in between needs that tick, and with it the unlock before its time.
const UNLOCK_FRAME: u64 = 226;
const UNLOCK: ReplayTime = UNLOCK_FRAME * FRAME_US;

/// Twenty seconds on a server that counts achievements: none yet as the player joins, and the
/// first one, for the opened inventory, at [`UNLOCK`].
fn recording() -> Vec<Record> {
    let packet = |packet: S2CPlay| {
        let mut buf = PacketBuffer::new();
        buf.write_varint(packet.id());
        packet.write(&mut buf);
        (StreamId::Packet, buf.as_slice().to_vec())
    };
    let statistics = |entries| packet(S2CPlay::Statistics(Statistics { entries }));
    let mut records = Vec::new();
    let mut ran = 0;
    for frame in 0..FRAMES {
        let time = frame * FRAME_US;
        let mut push = |(stream, payload)| {
            records.push(Record {
                time,
                stream,
                payload,
            });
        };
        match frame {
            0 => push(packet(S2CPlay::JoinGame(JoinGame {
                entity_id: 1,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 2,
                max_players: 20,
                level_type: "default".to_owned(),
                reduced_debug_info: false,
            }))),
            1 => push(statistics(Vec::new())),
            UNLOCK_FRAME => push(statistics(vec![StatisticEntry {
                stat_id: "achievement.openInventory".to_owned(),
                value: 1,
            }])),
            _ => {}
        }
        let client_tick = time / TICK_US;
        if client_tick > ran {
            ran = client_tick;
            let tick = TickRecord {
                client_tick,
                input_allowed: true,
                keys: KeyRecord::default(),
                input: MoveInput::default(),
                third_person_view: 0,
                held_slot: 0,
                player: None,
            };
            push((StreamId::Client(KIND_TICK), tick.encode()));
        }
        let drawn = FrameRecord {
            client_tick,
            partial: (time % TICK_US) as f32 / TICK_US as f32,
            yaw: 0.0,
            pitch: 0.0,
            zoom: 1.0,
            flags: 0,
            glint_step_ms: 22,
            vignette: None,
            sub: None,
        };
        push((StreamId::Client(KIND_FRAME), drawn.encode()));
    }
    records
}

/// The recording, opened in a client of its own. `None` without the vanilla jar.
fn watching() -> Option<(Client, tempfile::TempDir)> {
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
    let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
    client.set_skin_downloads(false);
    client
        .replay_open_records(ReplayMeta::default(), recording())
        .expect("the replay opens");
    Some((client, dir))
}

fn pc_ms(client: &Client) -> i64 {
    client.started.elapsed().as_millis() as i64
}

/// The height the panel is drawn at in this frame, unless it is still or again out of sight.
fn panel(client: &mut Client) -> Option<i32> {
    let ctx = ScreenCtx::new(client.resolution(854, 480), 0.0);
    let now_ms = pc_ms(client);
    let mut list = DrawList::new();
    client.draw_achievement_toast(&mut list, &atlas_texture_key(), &ctx, now_ms);
    let first = list.vertices().first()?;
    Some(first.pos[1] as i32).filter(|y| *y > -36)
}

/// The same `time` into the game itself.
fn as_in_the_game(time: ReplayTime) -> Option<i32> {
    let mut toast = AchievementToast::default();
    toast.display("", "", None, (UNLOCK / 1_000) as i64);
    toast.panel_y((time / 1_000) as i64).filter(|y| *y > -36)
}

#[test]
fn an_unlock_shows_for_three_seconds_of_the_replay_at_any_frame_rate() {
    let Some((mut client, _dir)) = watching() else {
        return;
    };
    for rate in [24, 60, 144] {
        let mut frames = 0u64;
        for frame in 0..5 * rate {
            let time = 4_000_000 + frame * 1_000_000 / rate;
            client.replay_render_at(time);
            let panel = panel(&mut client);
            assert_eq!(panel, as_in_the_game(time), "{rate} a second, at {time}");
            frames += u64::from(panel.is_some());
        }
        assert!(
            frames.abs_diff(3 * rate) <= 1,
            "{frames} at {rate} a second"
        );
    }
}

#[test]
fn a_jump_into_an_unlock_shows_it_as_playing_there_does() {
    let Some((mut client, _dir)) = watching() else {
        return;
    };
    let mut drawn = 0;
    for from in [1_000_000, 15_000_000] {
        for after in [100_000, 1_500_000, 2_900_000, 3_100_000] {
            let to = UNLOCK + after;
            client.replay_render_at(from);
            assert_eq!(panel(&mut client), None);
            client.replay_render_at(to);
            assert_eq!(panel(&mut client), as_in_the_game(to), "{from} to {to}");

            // As a viewer: every moment on the way is drawn.
            client.replay_render_at(from);
            client.replay_seek(to);
            while client.replay_seek_progress().is_some() {
                client.tw_rb_seek_slice(Instant::now());
                let _ = panel(&mut client);
                drawn += 1;
            }
            assert_eq!(panel(&mut client), as_in_the_game(to), "{from} to {to}");
        }
    }
    assert!(drawn > 16, "jumps of several frames: {drawn} for all eight");
}

#[test]
fn an_unlock_stands_in_a_paused_replay_and_a_notice_goes_away() {
    let Some((mut client, _dir)) = watching() else {
        return;
    };
    client.replay_render_at(UNLOCK + 1_000_000);
    assert_eq!(panel(&mut client), Some(0));
    client.started -= Duration::from_secs(10);
    client.tw_rb_playback_frame();
    assert_eq!(panel(&mut client), Some(0), "the replay stands still");

    let now_ms = pc_ms(&client);
    let toast = &mut client.achievement_toast;
    toast.display("Clip saved", "", None, now_ms);
    client.started -= Duration::from_secs(1);
    client.tw_rb_playback_frame();
    assert_eq!(panel(&mut client), Some(0), "the notice");
    client.started -= Duration::from_secs(3);
    client.tw_rb_playback_frame();
    assert_eq!(panel(&mut client), None);
    assert_eq!(client.replay_time(), UNLOCK + 1_000_000);
}

#[test]
fn the_viewers_hint_and_its_option_stay_out_of_a_replay() {
    let Some((mut client, dir)) = watching() else {
        return;
    };
    let options = dir.path().join("options.txt");
    let saved = std::fs::read(&options).ok();
    assert!(client.settings.show_inventory_achievement_hint);
    for time in (0..4_900_000).step_by(100_000) {
        client.replay_render_at(time);
        assert!(!client.achievement_toast.is_active(), "at {time}");
    }
    client.replay_render_at(UNLOCK);
    assert!(client.achievement_toast.is_active(), "the recorded unlock");
    assert!(client.settings.show_inventory_achievement_hint);
    assert_eq!(std::fs::read(&options).ok(), saved, "nothing is saved");
}

#[test]
fn a_video_shows_the_unlocks_of_the_replay_and_no_notice() {
    let Some((mut client, _dir)) = watching() else {
        return;
    };
    let now_ms = pc_ms(&client);
    let toast = &mut client.achievement_toast;
    toast.display("Clip saved", "", None, now_ms);
    client.started -= Duration::from_secs(1);
    assert_eq!(panel(&mut client), Some(0));
    client.tw_export_start_for_test();
    assert_eq!(panel(&mut client), None);
    client.replay_render_at(UNLOCK + 1_000_000);
    assert_eq!(panel(&mut client), Some(0));
    client.export_cancel();
}
