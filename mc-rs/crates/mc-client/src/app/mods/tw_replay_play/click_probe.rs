//! Test-only: what the clicks in a window of a real replay did, tick by tick.
//!
//! A full replay holds the server's packets and, for every client tick, the key bindings at the
//! start of the tick and the player's state after it. Playback re-runs each tick through the
//! game's own input code, so the probe can ask the client, after every replayed tick, what the
//! crosshair was on, what the dig and the item use were doing, and which packets the tick queued
//! (a watched replay sends nothing; [`crate::net::channel::SENT_TAP`] keeps a copy).
//!
//! ```text
//! MC_JARS_DIR=<jars> MC_CLICK_PROBE=<file.aeroreplay> MC_CLICK_PROBE_FROM=11.7 \
//!   MC_CLICK_PROBE_TO=15.0 [MC_CLICK_PROBE_MODS=<mc-rs-mods.json>] \
//!   cargo test -p mc-client --lib -- --ignored --nocapture click_probe
//! ```
//!
//! `FROM`/`TO`: seconds into the replay's visible part, as the viewer's timeline shows them.
//! `MODS`: the recording player's mod settings (the re-run ticks use the probe's own settings,
//! and some mods change what a click does). The output names no player and prints no chat.

use mc_math::{BlockPos, DVec3};
use mc_protocol::play::{C2SPlay, S2CPlay};
use mc_replay::StreamId;

use super::super::super::interact::{self, HitResult};
use super::super::super::Client;
use super::codec::{TickRecord, KIND_TICK};
use super::decode_packet;
use super::gui::{GuiRecord, ScreenState, KIND_SCREEN};
use crate::app::config::{ClientConfig, LoginMode};
use crate::session::LocalAimYaw;

/// The chest's selection box inside its cell (vanilla 1.8.9's
/// `BlockChest.setBlockBoundsBasedOnState`, a single chest): 1/16 in from each side, 14/16 high.
const CHEST_BOX: [f64; 6] = [0.0625, 0.0, 0.0625, 0.9375, 0.875, 0.9375];

/// Survival block reach (vanilla 1.8.9's `PlayerControllerMP.getBlockReachDistance`).
const REACH: f64 = 4.5;

fn probe_client(mods: Option<&std::ffi::OsStr>) -> Option<(Client, tempfile::TempDir)> {
    let dir = tempfile::tempdir().expect("tempdir");
    if let Some(mods) = mods {
        let settings = std::fs::read_to_string(mods).expect("read MC_CLICK_PROBE_MODS");
        std::fs::write(dir.path().join(mc_mods::SETTINGS_FILE_NAME), settings)
            .expect("write the probe's mod settings");
    }
    let config = ClientConfig {
        game_dir: dir.path().to_path_buf(),
        login: LoginMode::Offline("Probe".to_owned()),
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

fn env_seconds(name: &str) -> Option<f64> {
    std::env::var(name).ok()?.trim().parse().ok()
}

/// Where the segment `eye..eye + look * REACH` enters the box, as a distance from the eye.
fn ray_box(eye: DVec3, look: DVec3, min: DVec3, max: DVec3) -> Option<f64> {
    let (mut near, mut far) = (0.0_f64, REACH);
    for (o, d, lo, hi) in [
        (eye.x, look.x, min.x, max.x),
        (eye.y, look.y, min.y, max.y),
        (eye.z, look.z, min.z, max.z),
    ] {
        if d.abs() < 1e-12 {
            if o < lo || o > hi {
                return None;
            }
            continue;
        }
        let (a, b) = ((lo - o) / d, (hi - o) / d);
        let (a, b) = if a < b { (a, b) } else { (b, a) };
        near = near.max(a);
        far = far.min(b);
        if near > far {
            return None;
        }
    }
    Some(near)
}

/// How far the segment passes from the box at its closest (0 when it goes through).
fn ray_gap(eye: DVec3, look: DVec3, min: DVec3, max: DVec3) -> f64 {
    (0..=450)
        .map(|step| {
            let p = eye + look * (f64::from(step) / 100.0);
            let dx = (min.x - p.x).max(0.0).max(p.x - max.x);
            let dy = (min.y - p.y).max(0.0).max(p.y - max.y);
            let dz = (min.z - p.z).max(0.0).max(p.z - max.z);
            (dx * dx + dy * dy + dz * dz).sqrt()
        })
        .fold(f64::INFINITY, f64::min)
}

/// The yaw and pitch that look from `eye` at `target` (the inverse of vanilla 1.8.9's
/// `Entity.getLook`).
fn aim_at(eye: DVec3, target: DVec3) -> (f64, f64) {
    let d = target - eye;
    let yaw = (-d.x).atan2(d.z).to_degrees();
    let pitch = (-d.y).atan2((d.x * d.x + d.z * d.z).sqrt()).to_degrees();
    (yaw, pitch)
}

fn wrap_degrees(value: f64) -> f64 {
    let mut value = value % 360.0;
    if value >= 180.0 {
        value -= 360.0;
    }
    if value < -180.0 {
        value += 360.0;
    }
    value
}

fn key_text(record: &TickRecord, index: u8, letter: &str) -> String {
    let held = record.keys.held & (1 << index) != 0;
    let presses = record
        .keys
        .presses
        .iter()
        .find(|(i, _)| *i == index)
        .map_or(0, |(_, n)| *n);
    match (held, presses) {
        (false, 0) => String::new(),
        (true, 0) => format!("{letter}held "),
        (held, n) => format!("{letter}{}x{n} ", if held { "held+press" } else { "press" }),
    }
}

fn screen_text(state: &ScreenState) -> String {
    match state {
        ScreenState::None => "none".to_owned(),
        // Never the typed text.
        ScreenState::Chat { .. } => "chat".to_owned(),
        ScreenState::Inventory => "inventory".to_owned(),
        ScreenState::Container { window_id } => format!("container {window_id}"),
        ScreenState::Creative => "creative".to_owned(),
        ScreenState::Pause => "pause".to_owned(),
        ScreenState::ModMenu => "mod menu".to_owned(),
        ScreenState::Other { name } => format!("other {name}"),
    }
}

fn sent_text(packet: &C2SPlay) -> Option<String> {
    Some(match packet {
        C2SPlay::PlayerBlockPlacement(p) => format!(
            "C08 place pos=({},{},{}) face={} item={} cursor=({},{},{})",
            p.position.x,
            p.position.y,
            p.position.z,
            p.placed_block_direction,
            p.stack
                .as_ref()
                .map_or("none".to_owned(), |s| format!("{}x{}", s.item_id, s.count)),
            p.cursor_x,
            p.cursor_y,
            p.cursor_z
        ),
        C2SPlay::PlayerDigging(p) => format!(
            "C07 {:?} pos=({},{},{}) face={:?}",
            p.status, p.position.x, p.position.y, p.position.z, p.face
        ),
        C2SPlay::UseEntity(p) => format!("C02 entity={} {:?}", p.entity_id, p.action),
        C2SPlay::Animation(_) => "C0A swing".to_owned(),
        C2SPlay::HeldItemChange(p) => format!("C09 slot={:?}", p),
        C2SPlay::CloseWindow(p) => format!("C0D close window {}", p.window_id),
        C2SPlay::ClickWindow(p) => format!(
            "C0E click window={} slot={} button={} mode={}",
            p.window_id, p.slot_id, p.used_button, p.mode
        ),
        C2SPlay::EntityAction(p) => format!("C0B {:?}", p.action),
        C2SPlay::PlayerPositionAndLook(p) => format!(
            "C06 pos=({:.3},{:.3},{:.3}) look=({:.2},{:.2}) ground={}",
            p.x, p.y, p.z, p.yaw, p.pitch, p.on_ground
        ),
        C2SPlay::PlayerLook(p) => format!(
            "C05 look=({:.2},{:.2}) ground={}",
            p.yaw, p.pitch, p.on_ground
        ),
        C2SPlay::PlayerPosition(p) => format!(
            "C04 pos=({:.3},{:.3},{:.3}) ground={}",
            p.x, p.y, p.z, p.on_ground
        ),
        C2SPlay::Player(_) => "C03".to_owned(),
        // Chat, plugin channels, settings: nothing a click makes, and chat names people.
        C2SPlay::ChatMessage(_) | C2SPlay::PluginMessage(_) | C2SPlay::ClientSettings(_) => {
            return None
        }
        other => format!("{other:?}"),
    })
}

fn received_text(packet: &S2CPlay, near: impl Fn(BlockPos) -> bool) -> Option<String> {
    Some(match packet {
        S2CPlay::OpenWindow(p) => format!(
            "S2D open window {} type={} slots={}",
            p.window_id, p.inventory_type, p.slot_count
        ),
        S2CPlay::CloseWindow(p) => format!("S2E close window {}", p.window_id),
        S2CPlay::BlockAction(p) if near(p.position) => format!(
            "S24 block action ({},{},{}) {} {} block={}",
            p.position.x, p.position.y, p.position.z, p.data1, p.data2, p.block_id
        ),
        S2CPlay::BlockChange(p) if near(p.position) => format!(
            "S23 block change ({},{},{}) state={} (id {} meta {})",
            p.position.x,
            p.position.y,
            p.position.z,
            p.block_state_id,
            p.block_state_id >> 4,
            p.block_state_id & 15
        ),
        S2CPlay::SoundEffect(p) => format!(
            "S29 sound {} at ({:.1},{:.1},{:.1})",
            p.sound_name,
            f64::from(p.x_fixed) / 8.0,
            f64::from(p.y_fixed) / 8.0,
            f64::from(p.z_fixed) / 8.0
        ),
        S2CPlay::PlayerPositionLook(p) => format!(
            "S08 teleport ({:.3},{:.3},{:.3}) look=({:.2},{:.2})",
            p.x, p.y, p.z, p.yaw, p.pitch
        ),
        S2CPlay::WindowItems(p) => format!("S30 window items {}", p.window_id),
        S2CPlay::SetSlot(p) if p.window_id != 0 => {
            format!("S2F set slot window={} slot={}", p.window_id, p.slot)
        }
        S2CPlay::ConfirmTransaction(p) => format!("S32 transaction {p:?}"),
        S2CPlay::HeldItemChange(p) => format!("S09 held slot {p:?}"),
        _ => return None,
    })
}

/// One metadata list without its text: a string shows only its length, so a name tag or a
/// hologram prints nothing anyone wrote.
fn metadata_text(metadata: &mc_protocol::metadata::Metadata) -> String {
    use mc_protocol::metadata::MetadataValue;
    metadata
        .iter()
        .map(|entry| {
            let value = match &entry.value {
                MetadataValue::Byte(v) => format!("b{v:#04x}"),
                MetadataValue::Short(v) => format!("s{v}"),
                MetadataValue::Int(v) => format!("i{v}"),
                MetadataValue::Float(v) => format!("f{v}"),
                MetadataValue::String(v) => format!("str(len {})", v.len()),
                MetadataValue::ItemStack(v) => v
                    .as_ref()
                    .map_or("item(none)".to_owned(), |s| format!("item({})", s.item_id)),
                MetadataValue::BlockPos(p) => format!("pos({},{},{})", p.x, p.y, p.z),
                MetadataValue::Rotations(a, b, c) => format!("rot({a},{b},{c})"),
            };
            format!("{}={value}", entry.index)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The packets about one entity (`MC_CLICK_PROBE_ENTITY`): spawn, moves, flags, removal.
fn entity_text(packet: &S2CPlay, id: i32) -> Option<String> {
    let fixed = |v: i32| f64::from(v) / 32.0;
    Some(match packet {
        S2CPlay::SpawnObject(p) if p.entity_id == id => format!(
            "S0E spawn object type {} at ({:.3},{:.3},{:.3}) data {}",
            p.object_type,
            fixed(p.x),
            fixed(p.y),
            fixed(p.z),
            p.data
        ),
        S2CPlay::SpawnMob(p) if p.entity_id == id => format!(
            "S0F spawn mob type {} at ({:.3},{:.3},{:.3}) {}",
            p.entity_type,
            fixed(p.x),
            fixed(p.y),
            fixed(p.z),
            metadata_text(&p.metadata)
        ),
        S2CPlay::EntityMetadata(p) if p.entity_id == id => {
            format!("S1C metadata {}", metadata_text(&p.metadata))
        }
        S2CPlay::EntityTeleport(p) if p.entity_id == id => format!(
            "S18 teleport ({:.3},{:.3},{:.3})",
            fixed(p.x),
            fixed(p.y),
            fixed(p.z)
        ),
        S2CPlay::EntityRelMove(p) if p.entity_id == id => {
            format!("S15 move ({},{},{})/32", p.delta_x, p.delta_y, p.delta_z)
        }
        S2CPlay::EntityLookAndRelMove(p) if p.entity_id == id => {
            format!("S17 move ({},{},{})/32", p.delta_x, p.delta_y, p.delta_z)
        }
        S2CPlay::EntityAttach(p) if p.entity_id == id || p.vehicle_entity_id == id => format!(
            "S1B attach {} to {} {:?}",
            p.entity_id, p.vehicle_entity_id, p.attach_type
        ),
        S2CPlay::DestroyEntities(p) if p.entity_ids.contains(&id) => "S13 destroy".to_owned(),
        _ => return None,
    })
}

/// The last recorded tick playback has re-run.
fn applied_ticks(client: &Client) -> u64 {
    client
        .tw_play
        .playback
        .as_deref()
        .map_or(0, |playback| playback.applied_ticks)
}

/// The compact form of one replayed tick: the buttons, the held item, the crosshair, the dig,
/// the item use, the player's own crack and the dig and click packets.
fn compact_line(client: &Client, seconds: f64, tick: &TickRecord, sent: &[C2SPlay], ran: u64) {
    let attack = key_text(tick, 0, "A:");
    let use_key = key_text(tick, 1, "U:");
    let controller = &client.controller;
    let local = client
        .session
        .as_ref()
        .map_or(-1, |s| s.state().local.entity_id);
    let crack = client.damaged_blocks.get(&local);
    if attack.is_empty() && use_key.is_empty() && !controller.is_using_item() && crack.is_none() {
        return;
    }
    let hit = match client.hit {
        HitResult::Miss => "miss".to_owned(),
        HitResult::Block(b) => format!("({},{},{})", b.pos.x, b.pos.y, b.pos.z),
        HitResult::Entity(_) => "entity".to_owned(),
    };
    let dig = controller
        .hitting_block()
        .map_or("-".to_owned(), |p| format!("({},{},{})", p.x, p.y, p.z));
    let crack = crack.map_or("-".to_owned(), |c| {
        format!("{}@({},{},{})", c.stage, c.pos.x, c.pos.y, c.pos.z)
    });
    let packets: Vec<String> = sent
        .iter()
        .filter(|p| {
            matches!(
                p,
                C2SPlay::PlayerDigging(_)
                    | C2SPlay::PlayerBlockPlacement(_)
                    | C2SPlay::Animation(_)
                    | C2SPlay::HeldItemChange(_)
                    | C2SPlay::UseEntity(_)
            )
        })
        .filter_map(sent_text)
        .collect();
    // A step that ran no tick, or two, is marked: its packets are not this tick's alone.
    let ran = if ran == 1 {
        String::new()
    } else {
        format!(" ran{ran}")
    };
    println!(
        "{seconds:8.3} t{}{ran} {attack}{use_key}item {} food {} hit {hit} dig {dig} dmg {:.2} \
         dt {} using {} letgo {} crack {crack} | {}",
        tick.client_tick,
        client.held_item().map_or(-1, |s| i32::from(s.item_id)),
        client.player_hud.food,
        controller.damage(),
        controller.dig_ticks(),
        u8::from(controller.is_using_item()),
        u8::from(client.x4_lets_go_of_attack()),
        packets.join(", ")
    );
}

#[test]
#[ignore = "needs a real replay (MC_CLICK_PROBE) and the vanilla jar (MC_JARS_DIR)"]
fn click_probe() {
    let Some(path) = std::env::var_os("MC_CLICK_PROBE") else {
        eprintln!("skip: set MC_CLICK_PROBE");
        return;
    };
    let from = env_seconds("MC_CLICK_PROBE_FROM").unwrap_or(0.0);
    let to = env_seconds("MC_CLICK_PROBE_TO").unwrap_or(from + 5.0);
    let mods = std::env::var_os("MC_CLICK_PROBE_MODS");
    // One line per tick that holds attack or use, has an item in use or shows the player's
    // crack, instead of the full report.
    let compact = std::env::var_os("MC_CLICK_PROBE_COMPACT").is_some();
    let Some((mut client, _dir)) = probe_client(mods.as_deref()) else {
        return;
    };
    let reader = mc_replay::Reader::open(&path).expect("the replay opens");
    let records: Vec<mc_replay::Record> = reader.records().map(|r| r.expect("record")).collect();
    client
        .replay_open(std::path::Path::new(&path))
        .expect("replay_open");
    let view_start = client.replay_view_range().0;
    let at = |seconds: f64| view_start + (seconds * 1e6) as u64;
    let (lo, hi) = (at(from), at(to));
    println!(
        "window {from:.2}..{to:.2} s (replay {:.3}..{:.3} s)",
        lo as f64 / 1e6,
        hi as f64 / 1e6
    );
    // One entity's whole story up to the window's end.
    let watched: Option<i32> = std::env::var("MC_CLICK_PROBE_ENTITY")
        .ok()
        .and_then(|v| v.trim().parse().ok());
    if let Some(id) = watched {
        for record in records
            .iter()
            .filter(|r| r.stream == StreamId::Packet && r.time <= hi)
        {
            if let Some(text) = decode_packet(&record.payload)
                .ok()
                .and_then(|packet| entity_text(&packet, id))
            {
                println!(
                    "entity {id} {:.3} s: {text}",
                    (record.time as f64 - view_start as f64) / 1e6
                );
            }
        }
    }

    // Every packet sent from here on is copied to the tap.
    crate::net::channel::SENT_TAP.with(|tap| *tap.borrow_mut() = Some(Vec::new()));
    let take_sent = || {
        crate::net::channel::SENT_TAP.with(|tap| {
            tap.borrow_mut()
                .as_mut()
                .map(std::mem::take)
                .unwrap_or_default()
        })
    };

    // The world up to just before the window.
    client.replay_render_at(lo.saturating_sub(1));
    take_sent();

    // The chests near the player at the window's start.
    let mut chests: Vec<BlockPos> = Vec::new();
    if let Some(session) = client.session.as_ref() {
        let world = &session.state().world;
        if let Some(predictor) = session.predictor() {
            let p = predictor.state.pos;
            let (px, py, pz) = (p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32);
            for x in px - 8..=px + 8 {
                for y in py - 6..=py + 6 {
                    for z in pz - 8..=pz + 8 {
                        let pos = BlockPos::new(x, y, z);
                        if matches!(world.block_at(pos).block().0, 54 | 146 | 130) {
                            chests.push(pos);
                        }
                    }
                }
            }
            println!(
                "player at ({:.3},{:.3},{:.3}); chests within 8: {:?}",
                p.x, p.y, p.z, chests
            );
        }
    }
    let near = |pos: BlockPos| {
        chests.iter().any(|c| {
            (c.x - pos.x).abs() <= 2 && (c.y - pos.y).abs() <= 2 && (c.z - pos.z).abs() <= 2
        })
    };

    let mut screen = ScreenState::None;
    let mut cursor = records.partition_point(|r| r.time < lo.saturating_sub(1));
    // The look the next tick picks with: the eye and head yaw after the previous tick, the pitch
    // the next tick's input carries. With Aim Delay Fix on the yaw is the input's too: playback
    // turns the player to the recorded look before the tick's pick.
    let aim = client.m3_local_aim_yaw();
    println!(
        "aim: {aim:?} (Aim Delay Fix {})",
        aim == LocalAimYaw::Camera
    );
    let mut pick_base: Option<(DVec3, f32)> = client
        .session
        .as_ref()
        .and_then(|session| session.tick_pick_ray(LocalAimYaw::Head))
        .map(|(eye, yaw, _)| (eye, yaw));
    let mut tick_times: Vec<(u64, TickRecord)> = records
        .iter()
        .filter(|r| r.stream == StreamId::Client(KIND_TICK) && r.time >= lo && r.time <= hi)
        .filter_map(|r| TickRecord::decode(&r.payload).map(|t| (r.time, t)))
        .collect();
    tick_times.dedup_by_key(|(_, t)| t.client_tick);
    for (time, tick) in tick_times {
        // What arrived (and what the recording's screen was) up to and including this tick.
        let mut received = Vec::new();
        while cursor < records.len() && records[cursor].time <= time {
            let record = &records[cursor];
            match record.stream {
                StreamId::Packet => {
                    if let Ok(packet) = decode_packet(&record.payload) {
                        if let Some(text) = received_text(&packet, near) {
                            received.push(format!("{:.3} {text}", record.time as f64 / 1e6));
                        }
                    }
                }
                StreamId::Client(KIND_SCREEN) => {
                    if let Some(GuiRecord::Screen(s)) =
                        GuiRecord::decode(KIND_SCREEN, &record.payload)
                    {
                        if let Some(state) = s.state {
                            received.push(format!(
                                "{:.3} screen -> {}",
                                record.time as f64 / 1e6,
                                screen_text(&state)
                            ));
                            screen = state;
                        }
                    }
                }
                _ => {}
            }
            cursor += 1;
        }
        let pick = pick_base.map(|(eye, head_yaw)| {
            let yaw = match aim {
                LocalAimYaw::Head => head_yaw,
                LocalAimYaw::Camera => tick.input.yaw,
            };
            (eye, yaw, tick.input.pitch)
        });
        // Playback runs a tick once its frame clock (the recorded frames) has passed it, which
        // can be a little after the tick's own record: step on a millisecond at a time until
        // this tick has run, so each line holds exactly this tick's packets.
        let before = applied_ticks(&client);
        let mut render_time = time;
        client.replay_render_at(render_time);
        while applied_ticks(&client) < tick.client_tick && render_time < time + 100_000 {
            render_time += 1_000;
            client.replay_render_at(render_time);
        }
        let ran = applied_ticks(&client).saturating_sub(before);
        let sent = take_sent();
        let seconds = (time - view_start) as f64 / 1e6;
        if compact {
            compact_line(&client, seconds, &tick, &sent, ran);
            continue;
        }
        if ran != 1 {
            println!("    (this step ran {ran} ticks)");
        }
        println!(
            "--- {seconds:.3} s  tick {}  {}{}slot {}  input_allowed {}  screen {}  sneak {}",
            tick.client_tick,
            key_text(&tick, 0, "ATTACK "),
            key_text(&tick, 1, "USE "),
            tick.held_slot,
            tick.input_allowed,
            screen_text(&screen),
            tick.input.sneak,
        );
        for line in &received {
            println!("    recv {line}");
        }
        if let Some((eye, yaw, pitch)) = pick {
            let look = interact::look_vector(yaw, pitch);
            let which = match aim {
                LocalAimYaw::Head => "head yaw",
                LocalAimYaw::Camera => "camera yaw",
            };
            println!(
                "    pick eye ({:.3},{:.3},{:.3}) {which} {yaw:.2} pitch {pitch:.2} \
                 (frame yaw {:.2})",
                eye.x, eye.y, eye.z, tick.input.yaw
            );
            for chest in &chests {
                let base = DVec3::new(f64::from(chest.x), f64::from(chest.y), f64::from(chest.z));
                let min = base + DVec3::new(CHEST_BOX[0], CHEST_BOX[1], CHEST_BOX[2]);
                let max = base + DVec3::new(CHEST_BOX[3], CHEST_BOX[4], CHEST_BOX[5]);
                let centre = base + DVec3::new(0.5, 0.4375, 0.5);
                let (want_yaw, want_pitch) = aim_at(eye, centre);
                let distance = (centre - eye).length();
                match ray_box(eye, look, min, max) {
                    Some(d) => println!(
                        "    chest ({},{},{}): ray enters at {d:.3} (centre {distance:.2} away)",
                        chest.x, chest.y, chest.z
                    ),
                    None => println!(
                        "    chest ({},{},{}): ray misses by {:.3} (centre {distance:.2} away; \
                         off by yaw {:.2} pitch {:.2})",
                        chest.x,
                        chest.y,
                        chest.z,
                        ray_gap(eye, look, min, max),
                        wrap_degrees(f64::from(yaw) - want_yaw),
                        f64::from(pitch) - want_pitch
                    ),
                }
                // A click picks with the previous tick's yaw; the screen already showed this
                // tick's. What the same click would have met with the yaw on screen:
                let pressed = tick.keys.presses.iter().any(|(i, n)| *i <= 1 && *n > 0);
                if pressed && (tick.input.yaw - yaw).abs() > 1e-3 {
                    let now = interact::look_vector(tick.input.yaw, pitch);
                    match ray_box(eye, now, min, max) {
                        Some(d) => println!(
                            "      with the yaw on screen ({:.2}): ray enters at {d:.3}",
                            tick.input.yaw
                        ),
                        None => println!(
                            "      with the yaw on screen ({:.2}): ray misses by {:.3}",
                            tick.input.yaw,
                            ray_gap(eye, now, min, max)
                        ),
                    }
                }
            }
        }
        let hit = match client.hit {
            HitResult::Miss => "miss".to_owned(),
            HitResult::Block(b) => {
                let id = client
                    .session
                    .as_ref()
                    .map_or(0, |s| s.state().world.block_at(b.pos).block().0);
                format!(
                    "block ({},{},{}) id {id} face {:?} at ({:.3},{:.3},{:.3})",
                    b.pos.x, b.pos.y, b.pos.z, b.face, b.hit_vec.x, b.hit_vec.y, b.hit_vec.z
                )
            }
            HitResult::Entity(e) => {
                let kind = client.session.as_ref().and_then(|s| {
                    let world = &s.state().world;
                    s.state().entities.get(e.network_id).map(|t| {
                        let pos = t.position(world);
                        let (width, height) = t.dimensions();
                        let stand = t
                            .with_watched(world, |w| w.armor_stand())
                            .flatten()
                            .map(|a| format!(" small {} marker {}", a.small, a.marker))
                            .unwrap_or_default();
                        format!(
                            "{:?} at ({:.3},{:.3},{:.3}) size {width}x{height}{stand}",
                            t.kind, pos.x, pos.y, pos.z
                        )
                    })
                });
                format!("entity {} {}", e.network_id, kind.unwrap_or_default())
            }
        };
        println!("    hit {hit}");
        println!(
            "    after: hitting {:?} damage {:.3} dig ticks {} using {} use repeat ready {} \
             left ready {} let-go {}",
            client.controller.hitting_block(),
            client.controller.damage(),
            client.controller.dig_ticks(),
            client.controller.is_using_item(),
            client.controller.right_click_ready(),
            client.controller.left_click_ready(),
            client.x4_lets_go_of_attack(),
        );
        for packet in &sent {
            if let Some(text) = sent_text(packet) {
                println!("    sent {text}");
            }
        }
        pick_base = client
            .session
            .as_ref()
            .and_then(|session| session.tick_pick_ray(LocalAimYaw::Head))
            .map(|(eye, yaw, _)| (eye, yaw));
    }
    crate::net::channel::SENT_TAP.with(|tap| *tap.borrow_mut() = None);
}
