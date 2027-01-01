//! The on-screen mods in a replay show the recorded player, not the viewer (2026-11-28).
//! Test-only.
//!
//! The replays here are built record by record, the HUD records byte by byte as a recording
//! client of this build writes them (`mhud.rs`), so every check also runs against a build that
//! knows nothing of them.

use mc_math::DVec3;
use mc_physics::state::MoveInput;
use mc_protocol::play::S2CPlay;
use mc_protocol::PacketBuffer;
use mc_replay::{Record, RecordStore, ReplayMeta, ReplayTime, StreamId};
use mc_ui::modhud::elements::toggle_sprint::SprintStatus;
use mc_ui::modhud::HudData;

use super::super::super::{Client, Ui};
use super::codec::{FrameRecord, KeyRecord, TickRecord, KIND_FRAME, KIND_SESSION, KIND_TICK};
use super::mhud::{HudRecord, ReplayHud};
use crate::app::config::{ClientConfig, LoginMode};

/// The HUD records' kind (`mhud::KIND_HUD`), spelled out: the replays here are written byte by
/// byte.
const KIND_HUD: u8 = 16;
/// One tick of replay time (µs).
const TICK_US: ReplayTime = 50_000;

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
    let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
    client.set_skin_downloads(false);
    Some((client, dir))
}

/// A live session with the local player (JoinGame applied). Keep the returned receiver alive:
/// it is where the session's packets go.
fn join(client: &mut Client) -> tokio::sync::mpsc::UnboundedReceiver<crate::net::ToNet> {
    let (handle, to_game, to_net) = crate::net::channel::NetHandle::new_pair();
    let mut session = crate::session::Session::new(handle, crate::session::JoinSettings::default());
    to_game
        .try_send(crate::net::ToGame::Packet(join_game_packet()))
        .expect("channel");
    session.poll(16);
    assert!(session.predictor().is_some(), "JoinGame builds the player");
    client.session = Some(session);
    to_net
}

fn join_game_packet() -> S2CPlay {
    S2CPlay::JoinGame(mc_protocol::play::s2c::JoinGame {
        entity_id: 1,
        hardcore_mode: false,
        game_mode: 0,
        dimension: 0,
        difficulty: 2,
        max_players: 20,
        level_type: "default".into(),
        reduced_debug_info: false,
    })
}

// ---- records, byte by byte ------------------------------------------------------------------

fn varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn svarint(out: &mut Vec<u8>, value: i64) {
    varint(out, ((value << 1) ^ (value >> 63)) as u64);
}

/// A session record: the playback engine's fields, then (`hud_records`) the byte this build adds
/// to say the recording writes HUD records. An older build ends after the glint clock.
fn session(hud_records: bool) -> Vec<u8> {
    let mut out = vec![1];
    varint(&mut out, 0); // client tick
    out.extend_from_slice(&1_i64.to_le_bytes()); // particle seed
    out.extend_from_slice(&0_i64.to_le_bytes()); // entity seed
    out.push(0); // third person view
    out.extend_from_slice(&70.0_f32.to_bits().to_le_bytes()); // fov
    out.push(1); // view bobbing
    out.push(0); // F1
    varint(&mut out, 0); // glint clock
    if hud_records {
        out.push(1);
    }
    out
}

/// A counted press of `slot` (0 attack, 1 use) that came in `lead_ms` before the frame whose
/// time the record carries (negative: during that frame).
fn click(slot: u8, lead_ms: i64) -> Vec<u8> {
    let mut out = vec![1, 1, slot];
    svarint(&mut out, lead_ms);
    out
}

/// The recording client's FPS counter changed to `value`.
fn fps(value: u32) -> Vec<u8> {
    let mut out = vec![1, 2];
    varint(&mut out, u64::from(value));
    out
}

/// Toggle Sprint's text changed: 0 = the recording client had the mod off, else the
/// `SprintStatus` variant's index plus one.
fn sprint(code: u8) -> Vec<u8> {
    vec![1, 3, code]
}

fn client_record(time: ReplayTime, kind: u8, payload: Vec<u8>) -> Record {
    Record {
        time,
        stream: StreamId::Client(kind),
        payload,
    }
}

fn tick(client_tick: u64, attack: u8, use_item: u8) -> Vec<u8> {
    tick_taking_input(client_tick, attack, use_item, true)
}

/// [`tick`], run under a screen that takes game input (`input_allowed`) or not.
fn tick_taking_input(client_tick: u64, attack: u8, use_item: u8, input_allowed: bool) -> Vec<u8> {
    let mut presses = Vec::new();
    if attack > 0 {
        presses.push((0, attack));
    }
    if use_item > 0 {
        presses.push((1, use_item));
    }
    TickRecord {
        client_tick,
        input_allowed,
        keys: KeyRecord {
            presses,
            ..KeyRecord::default()
        },
        input: MoveInput::default(),
        third_person_view: 0,
        held_slot: 0,
        player: None,
    }
    .encode()
}

fn frame(client_tick: u64) -> Vec<u8> {
    FrameRecord {
        client_tick,
        partial: 0.0,
        yaw: 0.0,
        pitch: 0.0,
        zoom: 1.0,
        flags: 0,
        glint_step_ms: 50,
        vignette: None,
        sub: None,
    }
    .encode()
}

/// A recording's frames and ticks for `seconds`: one frame per tick, tick `k` (with
/// `presses(k)` attack and use presses) and its frame at `k` * 50 ms, after a session record
/// (`hud_records`: of this build) at the start.
fn timeline(seconds: u64, hud_records: bool, presses: impl Fn(u64) -> (u8, u8)) -> Vec<Record> {
    let mut out = vec![
        client_record(0, KIND_SESSION, session(hud_records)),
        client_record(0, KIND_FRAME, frame(0)),
    ];
    for k in 1..=seconds * 20 {
        let time = k * TICK_US;
        let (attack, use_item) = presses(k);
        out.push(client_record(time, KIND_TICK, tick(k, attack, use_item)));
        out.push(client_record(time, KIND_FRAME, frame(k)));
    }
    out
}

fn join_game_record() -> Record {
    let packet = join_game_packet();
    let mut buf = PacketBuffer::new();
    buf.write_varint(packet.id());
    packet.write(&mut buf);
    Record {
        time: 0,
        stream: StreamId::Packet,
        payload: buf.as_slice().to_vec(),
    }
}

/// Open `records` (sorted by time, stream order kept within a time) as a replay `seconds` long.
fn open(client: &mut Client, mut records: Vec<Record>, seconds: u64) {
    records.sort_by_key(|record| record.time);
    let meta = ReplayMeta {
        duration: seconds * 1_000_000,
        ..ReplayMeta::default()
    };
    client.replay_open_records(meta, records).expect("opens");
}

/// The HUD data the mods draw from, with the replay at `time`.
fn hud_at(client: &mut Client, time: ReplayTime) -> &HudData {
    client.replay_render_at(time);
    client.fill_hud_data();
    &client.mods.hud_data
}

/// What the live counter shows at `at` for presses received at `clicks`: the ones less than a
/// second old (`m1_hud`'s ring drops a press exactly 1000 ms old).
fn window_count(clicks: &[ReplayTime], at: ReplayTime) -> u32 {
    clicks
        .iter()
        .filter(|&&click| click <= at && click + 1_000_000 > at)
        .count() as u32
}

// ---- CPS --------------------------------------------------------------------------------------

/// The CPS counter. A replay recorded by this build carries each counted press with
/// when it came in, and the counter shows at every moment what the live counter showed: here on
/// both sides of every press and of every one-second window edge. The tick records hold no
/// presses on purpose: the click records are what counts.
#[test]
fn the_cps_counter_shows_the_recorded_players_clicks() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    client.mods.settings.set_enabled("cps", true);
    // (slot, ms the press came in, ms of the frame that handled it). The record carries the
    // frame's time and how long before it the press came in; the last attack came in during
    // its frame (a negative lead).
    let clicks: [(u8, u64, u64); 9] = [
        (0, 100, 100),
        (0, 237, 250),
        (0, 402, 450),
        (1, 610, 650),
        (0, 1_300, 1_300),
        (0, 1_349, 1_350),
        (1, 1_701, 1_750),
        (0, 2_050, 2_100),
        (0, 1_377, 1_350),
    ];
    let mut records = timeline(3, true, |_| (0, 0));
    for (slot, at, handled) in clicks {
        records.push(client_record(
            handled * 1000,
            KIND_HUD,
            click(slot, handled as i64 - at as i64),
        ));
    }
    open(&mut client, records, 3);
    let times = |slot: u8| -> Vec<ReplayTime> {
        clicks
            .iter()
            .filter(|click| click.0 == slot)
            .map(|click| click.1 * 1000)
            .collect()
    };
    let (attack, use_item) = (times(0), times(1));
    for at_ms in [
        0, 99, 100, 101, 236, 237, 500, 1_099, 1_100, 1_101, 1_236, 1_237, 1_300, 1_376, 1_377,
        1_402, 1_500, 1_609, 1_610, 1_611, 2_049, 2_050, 2_299, 2_300, 2_301, 2_377, 2_378, 2_700,
        3_000,
    ] {
        let at = at_ms * 1000;
        let data = hud_at(&mut client, at);
        assert_eq!(
            (data.cps_left, data.cps_right),
            (window_count(&attack, at), window_count(&use_item, at)),
            "CPS at {at_ms} ms"
        );
    }
    // Keystrokes lights a mouse key for one frame when the count of presses moved: it moves by
    // the presses passed since the last frame, and never back.
    let base = hud_at(&mut client, 0).click_presses;
    let first = hud_at(&mut client, 1_000_000).click_presses;
    assert_eq!(
        first,
        [base[0] + 3, base[1] + 1],
        "100, 237, 402 and 610 ms"
    );
    let back = hud_at(&mut client, 500_000).click_presses;
    assert_eq!(back, first, "a seek back moves nothing");
    let later = hud_at(&mut client, 1_400_000).click_presses;
    assert_eq!(later, [first[0] + 3, first[1] + 1], "500 to 1400 ms again");
    client.replay_close();
}

/// A crafted or damaged click record (replay files are shared) whose lead puts the press far
/// past the end of any recording: it never counts, and the replay plays on (never a panic).
#[test]
fn a_click_record_past_the_end_of_time_never_counts_or_panics() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    client.mods.settings.set_enabled("cps", true);
    let mut records = timeline(2, true, |_| (0, 0));
    records.push(client_record(500_000, KIND_HUD, click(0, -(1_i64 << 62))));
    records.push(client_record(600_000, KIND_HUD, click(1, 0)));
    open(&mut client, records, 2);
    let data = hud_at(&mut client, 1_000_000);
    assert_eq!(
        (data.cps_left, data.cps_right),
        (0, 1),
        "the press past the end never counts; the sound one does"
    );
    client.replay_close();
}

/// A key counts once in each tick record, and the presses that are kept have a limit far above what
/// a day of clicking gives.
#[test]
fn presses_that_nobody_made_do_not_fill_the_memory() {
    let mut payload = tick(1, 0, 0);
    let claims = TickRecord {
        keys: KeyRecord {
            presses: vec![(0, 255); 17],
            ..KeyRecord::default()
        },
        ..TickRecord::decode(&payload).expect("a tick")
    };
    payload = claims.encode();
    let index = |ticks: usize| {
        let records = vec![client_record(0, KIND_TICK, payload.clone()); ticks];
        ReplayHud::index(&RecordStore::from_records(records))
    };
    assert_eq!(index(1).pressed(), [255, 0]);
    assert_eq!(index(20_000).pressed(), [4 << 20, 0]);
}

/// A replay recorded before the click records: the counter falls back to the presses its tick
/// records carry (the attack and use bindings' queued presses, at the tick that took them, up to
/// a tick after they came in). The FPS counter stays the viewer's there (nothing recorded it).
#[test]
fn an_older_replay_counts_the_presses_its_ticks_took() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    client.mods.settings.set_enabled("cps", true);
    let presses = |k: u64| match k {
        3 => (2, 0),
        10 => (1, 1),
        30 => (1, 0),
        45 => (0, 2),
        _ => (0, 0),
    };
    open(&mut client, timeline(3, false, presses), 3);
    let at_ticks = |slot: usize| -> Vec<ReplayTime> {
        (1..=60u64)
            .flat_map(|k| {
                let (attack, use_item) = presses(k);
                let count = if slot == 0 { attack } else { use_item };
                std::iter::repeat_n(k * TICK_US, usize::from(count))
            })
            .collect()
    };
    let (attack, use_item) = (at_ticks(0), at_ticks(1));
    for at_ms in [
        0, 149, 150, 151, 499, 500, 1_000, 1_149, 1_150, 1_151, 1_499, 1_500, 2_249, 2_250, 2_251,
        2_499, 2_500, 2_501, 3_000,
    ] {
        let at = at_ms * 1000;
        client.debug_fps.fps = 75;
        let data = hud_at(&mut client, at);
        assert_eq!(
            (data.cps_left, data.cps_right),
            (window_count(&attack, at), window_count(&use_item, at)),
            "CPS at {at_ms} ms"
        );
        assert_eq!(data.fps, 75, "an older replay has no FPS: the viewer's");
    }
    client.replay_close();
}

/// A recording of this build says so in its session record: one that holds no click records had
/// no counted presses, whatever its tick records queued (attack bound to a key, say).
#[test]
fn a_recording_with_hud_records_but_no_click_records_had_no_clicks() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    client.mods.settings.set_enabled("cps", true);
    let presses = |k: u64| if k == 3 { (2, 0) } else { (0, 0) };
    open(&mut client, timeline(2, true, presses), 2);
    let data = hud_at(&mut client, 200_000);
    assert_eq!((data.cps_left, data.cps_right), (0, 0));
    client.replay_close();
}

/// An older replay: a tick under a screen that takes no game input drops its queued presses
/// (`handle_game_input`), so they never reached the game and never count.
#[test]
fn an_older_replay_counts_no_presses_from_ticks_under_a_screen() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    client.mods.settings.set_enabled("cps", true);
    let presses = |k: u64| match k {
        3 => (2, 0),
        5 => (1, 0),
        _ => (0, 0),
    };
    let mut records = timeline(2, false, presses);
    for record in &mut records {
        if record.stream == StreamId::Client(KIND_TICK) && record.time == 3 * TICK_US {
            record.payload = tick_taking_input(3, 2, 0, false);
        }
    }
    open(&mut client, records, 2);
    let data = hud_at(&mut client, 300_000);
    assert_eq!(
        (data.cps_left, data.cps_right),
        (1, 0),
        "tick 5's press only"
    );
    client.replay_close();
}

/// The viewer's own clicks (on the replay's controls, or anywhere) are not the recorded
/// player's: they never count while a replay is open, and count again once it is closed.
#[test]
fn the_viewers_clicks_never_count_in_a_replay() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    client.mods.settings.set_enabled("cps", true);
    open(&mut client, timeline(2, true, |_| (0, 0)), 2);
    client.replay_render_at(1_000_000);
    // What a replay is watched under.
    client.ui = Ui::InGame;
    for at in [10, 20, 30] {
        client.m1_mouse_press(0, at);
    }
    client.fill_hud_data();
    assert_eq!(
        client.mods.hud_data.cps_left, 0,
        "the replay has no clicks there"
    );
    client.replay_close();
    client.ui = Ui::InGame;
    client.m1_mouse_press(0, 40);
    client.fill_hud_data();
    assert_eq!(client.mods.hud_data.cps_left, 1, "live play counts again");
}

/// Keystrokes in a replay shows the recorded player's keys from the first frame on: before the
/// replay's first tick ran (just opened, or sought back to its start) nothing is held, whatever
/// the viewer holds.
#[test]
fn keystrokes_never_shows_the_viewers_keys_in_a_replay() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    client.mods.settings.set_enabled("keystrokes", true);
    open(&mut client, timeline(2, true, |_| (0, 0)), 2);
    client.replay_render_at(0);
    // The viewer holds W (the free camera's forward key).
    let mut keys = mc_render::KeyBindings::vanilla();
    keys.set_state(
        mc_render::input::Input::Key(winit::keyboard::KeyCode::KeyW),
        true,
    );
    client.sample_mod_keys(&keys);
    assert!(client.mods.hud_data.keys.forward, "sampled: the viewer's W");
    client.tw_rb_frame_begin(0.0);
    assert!(
        !client.mods.hud_data.keys.forward,
        "the recorded player held nothing"
    );
    client.replay_close();
}

/// End to end: a live game recorded by the in-memory recorder, with CPS off while recording (the
/// recording keeps the presses whatever the viewer turns on later), the FPS counter changing
/// once and Toggle Sprint's toggle on, then watched by a viewer whose own FPS and toggle differ:
/// the counters show the recorded player's.
#[test]
fn a_recording_plays_back_with_its_cps_fps_and_sprint_status() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    let _net = join(&mut client);
    client.ui = Ui::InGame;
    client.mods.settings.set_enabled("toggle_sprint", true);
    client
        .mods
        .settings
        .set_text("toggle_sprint", "sprint_toggled", "on");
    client.debug_fps.fps = 144;
    client.replay_debug_start_capture();
    // (frame, mouse button): left is attack, right is use. Twenty frames a second.
    let clicks: [(u64, u16); 8] = [
        (2, 0),
        (3, 0),
        (5, 1),
        (8, 0),
        (21, 0),
        (22, 0),
        (23, 1),
        (40, 0),
    ];
    for frame in 0..60u64 {
        if frame == 30 {
            client.debug_fps.fps = 60;
        }
        client.tw_rb_before_ticks();
        client
            .tw_play
            .capture
            .shim
            .as_mut()
            .expect("recording")
            .frame_time = frame * TICK_US;
        for (at, button) in clicks {
            if at == frame {
                client.m1_mouse_press(button, 1_000 + frame * 50);
            }
        }
        client.tw_rb_frame_begin(0.0);
        client.m3_frame();
    }
    let records = client.replay_debug_finish_capture();
    // The viewer: another FPS, the toggle off, the counters on.
    client.session = None;
    client.debug_fps.fps = 30;
    client
        .mods
        .settings
        .set_text("toggle_sprint", "sprint_toggled", "off");
    client.mods.settings.set_enabled("cps", true);
    open(&mut client, records, 3);
    let times = |button: u16| -> Vec<ReplayTime> {
        clicks
            .iter()
            .filter(|click| click.1 == button)
            .map(|click| click.0 * TICK_US)
            .collect()
    };
    let (attack, use_item) = (times(0), times(1));
    // A press is received a moment after its frame began here (the test runs in microseconds),
    // so these times stay clear of every press and window edge by a few milliseconds.
    for at_ms in [
        60, 125, 260, 425, 1_040, 1_125, 1_175, 1_160, 1_420, 2_110, 2_160, 2_990,
    ] {
        let at = at_ms * 1000;
        let data = hud_at(&mut client, at);
        assert_eq!(
            (data.cps_left, data.cps_right),
            (window_count(&attack, at), window_count(&use_item, at)),
            "CPS at {at_ms} ms"
        );
        assert_eq!(
            data.fps,
            if at_ms < 1_500 { 144 } else { 60 },
            "FPS at {at_ms} ms"
        );
        client.m3_frame();
        assert_eq!(
            client.mods.hud_data.sprint_status,
            SprintStatus::SprintToggled,
            "Toggle Sprint at {at_ms} ms"
        );
    }
    client.replay_close();
}

/// A recording split at a world reset (a new sink, so a new session record): the new part
/// carries the FPS and Toggle Sprint records again, though neither value changed.
#[test]
fn a_new_session_record_writes_fps_and_sprint_again() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    let _net = join(&mut client);
    client.ui = Ui::InGame;
    client.mods.settings.set_enabled("toggle_sprint", true);
    client.debug_fps.fps = 144;
    client.replay_debug_start_capture();
    let frames = |client: &mut Client| {
        for _ in 0..3 {
            client.tw_rb_before_ticks();
            client.tw_rb_frame_begin(0.0);
            client.m3_frame();
        }
    };
    frames(&mut client);
    {
        // A new sink starts (as at a world reset); what came before went to the old file.
        let shim = client.tw_play.capture.shim.as_mut().expect("recording");
        shim.generation += 1;
        shim.records.clear();
    }
    frames(&mut client);
    let records = client.replay_debug_finish_capture();
    assert!(
        records
            .iter()
            .any(|record| record.stream == StreamId::Client(KIND_SESSION)),
        "the new part starts with a session record"
    );
    let hud: Vec<HudRecord> = records
        .iter()
        .filter(|record| record.stream == StreamId::Client(KIND_HUD))
        .filter_map(|record| HudRecord::decode(&record.payload))
        .collect();
    assert!(hud.contains(&HudRecord::Fps(144)), "{hud:?}");
    assert!(
        hud.iter()
            .any(|record| matches!(record, HudRecord::Sprint(_))),
        "{hud:?}"
    );
}

// ---- reach ------------------------------------------------------------------------------------

/// The reach display's "Reset after" runs on replay time, as it ran on the recording's clock:
/// a hit is as old as the replay time since it, however long the viewer paused or whatever
/// speed they watch at. A seek back to before the hit shows no hit (the replayed world never
/// had it yet); a seek forward shows the last hit before the new time.
#[test]
fn the_reach_display_ages_in_replay_time_and_never_shows_a_later_hit() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    // A client that has run for a minute, as one showing a replay has: the HUD's clock
    // (`HudData::now_ms`, from the client's start) is then longer than any age checked here.
    client.started = client
        .started
        .checked_sub(std::time::Duration::from_secs(60))
        .expect("a clock a minute old");
    client.mods.settings.set_enabled("reach_display", true);
    let mut records = vec![join_game_record()];
    records.extend(timeline(10, true, |_| (0, 0)));
    open(&mut client, records, 10);
    client.replay_render_at(2_000_000);
    let eye = client
        .session
        .as_ref()
        .and_then(|session| session.render_view_eye_position(1.0))
        .expect("the replayed player");
    // `click_mouse` attacking an entity 2.5 blocks ahead, as a replayed tick does.
    client.m1_note_attack(eye + DVec3::new(0.0, 0.0, 2.5));
    client.fill_hud_data();
    let data = &client.mods.hud_data;
    let reach = data.reach.expect("the hit shows");
    assert!((reach.distance - 2.5).abs() < 1e-6, "{reach:?}");
    assert_eq!(data.now_ms - reach.at_ms, 0, "just now");
    let data = hud_at(&mut client, 6_000_000);
    let reach = data.reach.expect("still the last hit");
    assert_eq!(
        data.now_ms - reach.at_ms,
        4_000,
        "four seconds of replay time old"
    );
    assert_eq!(
        hud_at(&mut client, 1_000_000).reach,
        None,
        "before the hit there was none"
    );
    let data = hud_at(&mut client, 2_500_000);
    let reach = data.reach.expect("after it again");
    assert_eq!(data.now_ms - reach.at_ms, 500);
    client.replay_close();
}

// ---- toggle sprint ----------------------------------------------------------------------------

/// Toggle Sprint's text in a replay is the recorded player's: a replay of this build carries the
/// status the recording client showed; an older replay, or one recorded with Toggle Sprint off,
/// shows what the replayed player did (here: nothing, standing still), never the viewer's toggle.
#[test]
fn toggle_sprint_shows_the_recorded_status_not_the_viewers() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    client.mods.settings.set_enabled("toggle_sprint", true);
    // (HUD records, the recorded status code, the viewer's toggle, what shows)
    let cases = [
        (false, None, "on", SprintStatus::Hidden),
        (true, Some(6), "off", SprintStatus::SprintToggled),
        (true, Some(0), "on", SprintStatus::Hidden),
    ];
    for (hud_records, code, viewer, expected) in cases {
        client
            .mods
            .settings
            .set_text("toggle_sprint", "sprint_toggled", viewer);
        let mut records = timeline(2, hud_records, |_| (0, 0));
        if let Some(code) = code {
            records.push(client_record(0, KIND_HUD, sprint(code)));
        }
        open(&mut client, records, 2);
        client.replay_render_at(1_000_000);
        client.m3_frame();
        assert_eq!(
            client.mods.hud_data.sprint_status, expected,
            "HUD records {hud_records}, recorded {code:?}, the viewer's toggle {viewer}"
        );
        client.replay_close();
    }
}

/// The FPS counter shows what the recording client's showed, from its own records.
#[test]
fn the_fps_counter_shows_the_recordings_fps() {
    let Some((mut client, _dir)) = offline_client() else {
        return;
    };
    client.mods.settings.set_enabled("fps", true);
    let mut records = timeline(3, true, |_| (0, 0));
    records.push(client_record(0, KIND_HUD, fps(240)));
    records.push(client_record(1_200_000, KIND_HUD, fps(97)));
    records.push(client_record(2_000_000, KIND_HUD, fps(1_003)));
    open(&mut client, records, 3);
    client.debug_fps.fps = 30;
    for (at_ms, expected) in [
        (0, 240),
        (1_199, 240),
        (1_200, 97),
        (1_999, 97),
        (2_000, 1_003),
        (3_000, 1_003),
        (500, 240),
    ] {
        assert_eq!(
            hud_at(&mut client, at_ms * 1000).fps,
            expected,
            "at {at_ms} ms"
        );
    }
    client.replay_close();
}
