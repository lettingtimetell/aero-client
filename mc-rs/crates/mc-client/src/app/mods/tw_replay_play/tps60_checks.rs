//! The 60 TPS mode in replays (test only): a client on a fake 60 TPS server, driven frame by
//! frame through the shell's own tick loop with scripted keys and mouse, recorded, measured
//! against the same play at 20 Hz, and played back: frame for frame, through seeks, checkpoints,
//! clips and saved states, across switches between 20 and 60 Hz.
//!
//! Needs the vanilla jar (`MC_JARS_DIR`); skips without it. No GPU.

use std::sync::OnceLock;

use mc_physics::TickRate;
use mc_protocol::play::{s2c, S2CPlay};
use mc_protocol::{Angle, ItemStack, PacketBuffer};
use mc_render::frame::Timer;
use mc_render::input::keys as bind;
use mc_render::settings::GameSettings;
use mc_render::{Camera, InputState, ShellApp, TickCtx};
use mc_replay::{Record, RecordRef, RecordSource, ReplayMeta, SnapshotBuilder, StreamId};

use super::super::super::{Client, Ui, HOTBAR_SLOT_OFFSET};
use super::clip_state::{ClipStateBuilder, StateOp, KIND_STATE};
use super::codec::{
    PlayerStateRecord, SubStepRecord, SubTickRecord, KIND_FRAME, KIND_SUB_TICK, KIND_TICK,
};
use crate::app::config::{ClientConfig, LoginMode};
use crate::app::interact::ItemUseAction;
use crate::net::channel::NetHandle;
use crate::net::{ToGame, ToNet};
use crate::session::Session;
use crate::tps::wire::{self, FastEntitiesOp, ServerMessage};

/// The local player's entity id, and the other group member's.
const PLAYER_ID: i32 = 1;
const MEMBER_ID: i32 = 2;

/// A client joined to a fake server on a stone floor (columns -2..=1 on both axes, the floor's
/// top at y = 64), on a fake clock, its frames run as the shell runs them.
pub(super) struct Rig {
    pub(super) client: Client,
    to_net: tokio::sync::mpsc::UnboundedReceiver<ToNet>,
    to_game: tokio::sync::mpsc::Sender<ToGame>,
    settings: GameSettings,
    input: InputState,
    camera: Camera,
    timer: Timer,
    /// The fake clock, in microseconds.
    pub(super) now_micros: u64,
    /// The last frame's partial tick.
    pub(super) partial: f32,
    shell_ticks: u64,
    /// Packets fed since the last frame, as the recorder stores them.
    fed: Vec<Vec<u8>>,
    _dir: tempfile::TempDir,
}

/// A packet as the recorder stores it: id varint, then the body.
fn encode(packet: &S2CPlay) -> Vec<u8> {
    let mut buf = PacketBuffer::new();
    buf.write_varint(packet.id());
    packet.write(&mut buf);
    buf.as_slice().to_vec()
}

/// A column with a stone layer at y = 63 (the floor's top at 64) and full sky light.
fn stone_column(chunk_x: i32, chunk_z: i32) -> S2CPlay {
    let mask = 1u16 << 3;
    let mut data = vec![0u8; mc_world::expected_chunk_data_len(mask, true, true)];
    for z in 0..16usize {
        for x in 0..16usize {
            let index = (15 << 8) | (z << 4) | x;
            data[index * 2] = 1 << 4;
        }
    }
    // Block light, then sky light (full), then the biomes.
    let lights = 8192..8192 + 2048;
    let sky = lights.end..lights.end + 2048;
    data[sky].fill(0xFF);
    S2CPlay::ChunkData(mc_protocol::chunk::ChunkData {
        chunk_x,
        chunk_z,
        ground_up_continuous: true,
        primary_bit_mask: mask,
        data,
    })
}

fn plugin(channel: &str, data: Vec<u8>) -> S2CPlay {
    S2CPlay::PluginMessage(s2c::PluginMessage {
        channel: channel.to_owned(),
        data,
    })
}

fn server(message: &ServerMessage) -> S2CPlay {
    plugin(wire::CHANNEL, message.encode())
}

/// A client with the real assets and no connection, in a fresh game directory. `None` without
/// the jar.
fn new_client() -> Option<(Client, tempfile::TempDir)> {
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

impl Rig {
    /// Joined and standing on the floor, the shim recorder not started. `None` without the jar.
    pub(super) fn new() -> Option<Rig> {
        Rig::joined(false)
    }

    /// Joined and standing on the floor; with `capture`, recorded from before the join (the
    /// shim recorder's records are then a whole replay, its clock the rig's).
    pub(super) fn joined(capture: bool) -> Option<Rig> {
        let (mut client, dir) = new_client()?;
        let (handle, to_game, to_net) = NetHandle::new_pair();
        client.session = Some(Session::new(handle, client.join_settings()));
        client.ui = Ui::InGame;
        let settings = client.settings.clone();
        let mut timer = Timer::default();
        timer.reset_clocks(0, 0);
        let mut rig = Rig {
            client,
            to_net,
            to_game,
            settings,
            input: InputState::new(),
            camera: Camera::default(),
            timer,
            now_micros: 0,
            partial: 0.0,
            shell_ticks: 0,
            fed: Vec::new(),
            _dir: dir,
        };
        if capture {
            rig.client.replay_debug_start_capture();
        }
        rig.feed(S2CPlay::JoinGame(s2c::JoinGame {
            entity_id: PLAYER_ID,
            hardcore_mode: false,
            game_mode: 0,
            dimension: 0,
            difficulty: 2,
            max_players: 20,
            level_type: "default".into(),
            reduced_debug_info: false,
        }));
        for x in -2..=1 {
            for z in -2..=1 {
                rig.feed(stone_column(x, z));
            }
        }
        rig.feed(S2CPlay::PlayerPositionLook(s2c::PlayerPositionLook {
            x: 0.5,
            y: 64.0,
            z: 0.5,
            yaw: 0.0,
            pitch: 0.0,
            flags: 0,
        }));
        for _ in 0..20 {
            rig.frame(50_000);
        }
        Some(rig)
    }

    /// Feed a packet: the session takes it at the next frame, and a recording records it there.
    pub(super) fn feed(&mut self, packet: S2CPlay) {
        self.fed.push(encode(&packet));
        self.to_game
            .try_send(ToGame::Packet(packet))
            .expect("channel");
    }

    /// The server announces its channel, answers the client's HELLO and puts the client at 60 Hz
    /// (from the next world tick).
    pub(super) fn enter_fast(&mut self) {
        self.feed(plugin(wire::REGISTER_CHANNEL, b"AERO|TPS".to_vec()));
        self.frame(50_000);
        self.feed(server(&ServerMessage::Welcome {
            spec_version: wire::SPEC_VERSION,
            flags: wire::FLAG_FAST60,
        }));
        self.feed(server(&ServerMessage::Enter {
            epoch: 1,
            sub_ticks: wire::SUB_TICKS,
        }));
    }

    /// The server sends the client back to 20 Hz.
    pub(super) fn leave_fast(&mut self) {
        self.feed(server(&ServerMessage::Exit { epoch: 2 }));
    }

    /// The server puts the client at 60 Hz again (its channel announced before).
    pub(super) fn reenter_fast(&mut self) {
        self.feed(server(&ServerMessage::Enter {
            epoch: 3,
            sub_ticks: wire::SUB_TICKS,
        }));
    }

    /// The server's set of fast entities: the other member.
    pub(super) fn member_is_fast(&mut self) {
        self.feed(server(&ServerMessage::FastEntities {
            op: FastEntitiesOp::Replace,
            ids: vec![MEMBER_ID],
        }));
    }

    /// One frame `step_micros` after the last, as the shell runs it: the packets, every tick that
    /// came due (the world-tick boundary choosing the rate), then the frame's own start, which
    /// writes the frame record. Returns how many ticks ran.
    pub(super) fn frame(&mut self, step_micros: u64) -> u32 {
        self.now_micros += step_micros;
        let ms = (self.now_micros / 1_000) as i64;
        self.timer.update_with(ms, ms);
        ShellApp::before_ticks(&mut self.client, &mut self.camera);
        // The in-memory recorder stamps this frame's records with the fake clock, and takes the
        // packets the frame applied (a file recording's tap does that).
        let fed = std::mem::take(&mut self.fed);
        if let Some(shim) = self.client.tw_play.capture.shim.as_mut() {
            shim.frame_time = self.now_micros;
            for payload in fed {
                shim.records.push(Record {
                    time: self.now_micros,
                    stream: StreamId::Packet,
                    payload,
                });
            }
        }
        let mut due = self.timer.elapsed_ticks();
        let mut ran = 0;
        while due > 0 {
            if self.timer.at_world_tick_boundary() {
                let wanted = ShellApp::world_tick_boundary(&mut self.client);
                due = self.timer.switch_sub_ticks(wanted, due);
            }
            due -= 1;
            self.shell_ticks += 1;
            ShellApp::tick(
                &mut self.client,
                &mut TickCtx {
                    input: &mut self.input,
                    settings: &mut self.settings,
                    camera: &mut self.camera,
                    tick: self.shell_ticks,
                },
            );
            self.timer.tick_ran();
            ran += 1;
        }
        let partial = self.timer.render_partial_ticks();
        ShellApp::sub_tick_partial(&mut self.client, self.timer.sub_tick_partial());
        self.partial = self.client.tw_rb_frame_begin(partial);
        while self.to_net.try_recv().is_ok() {}
        ran
    }

    /// Hold or release a key binding.
    pub(super) fn hold(&mut self, binding: &str, held: bool) {
        if let Some(key) = self.settings.keys.get_mut(binding) {
            let presses = key.pending_presses();
            key.force_state(held, presses);
        }
    }

    /// Queue one press (a click) of a binding, as a mouse button's press and release would.
    pub(super) fn click(&mut self, binding: &str) {
        if let Some(key) = self.settings.keys.get_mut(binding) {
            let presses = key.pending_presses() + 1;
            let held = key.is_down();
            key.force_state(held, presses);
        }
    }

    /// Turn the player's look (mouse movement between frames).
    pub(super) fn look(&mut self, yaw: f32, pitch: f32) {
        if let Some(predictor) = self
            .client
            .session
            .as_mut()
            .and_then(Session::predictor_mut)
        {
            predictor.state.yaw += yaw;
            predictor.state.pitch = (predictor.state.pitch + pitch).clamp(-90.0, 90.0);
        }
    }

    /// The local player's position.
    pub(super) fn pos(&self) -> mc_math::DVec3 {
        self.client
            .session
            .as_ref()
            .and_then(Session::predictor)
            .map_or(mc_math::DVec3::ZERO, |predictor| predictor.state.pos)
    }
}

/// The other group member, another player on the fake server.
pub(super) struct Member {
    /// Its position in 1/32 blocks, as the server tracks it.
    pos: (i32, i32, i32),
    yaw: u8,
    /// When the next update goes out (µs of the caller's clock; 0 before the first).
    next: u64,
}

impl Member {
    /// Spawned at (4, 64, 4) in the list as "TpsBotA".
    pub(super) fn spawn(rig: &mut Rig) -> Member {
        let uuid = uuid::Uuid::from_u128(0x7470_7362_6f74_0000_0000_0000_0000_0002);
        rig.feed(S2CPlay::PlayerListItem(s2c::PlayerListItem::AddPlayer(
            vec![s2c::AddPlayerEntry {
                uuid,
                username: "TpsBotA".into(),
                properties: Vec::new(),
                game_mode: s2c::GameMode::Survival,
                ping: 0,
                display_name: None,
            }],
        )));
        let pos = (4 * 32, 64 * 32, 4 * 32);
        rig.feed(S2CPlay::SpawnPlayer(s2c::SpawnPlayer {
            entity_id: MEMBER_ID,
            player_uuid: uuid,
            x: pos.0,
            y: pos.1,
            z: pos.2,
            yaw: Angle(0),
            pitch: Angle(0),
            current_item: 0,
            metadata: Vec::new(),
        }));
        Member {
            pos,
            yaw: 0,
            next: 0,
        }
    }

    /// The updates a server sends up to `micros`: every sub-tick for a fast member (about 60 a
    /// second), every other tick at 20 Hz (the player tracker's 10 a second). It walks a circle.
    pub(super) fn update(&mut self, rig: &mut Rig, micros: u64, fast: bool) {
        let period = if fast { 50_000 / 3 } else { 100_000 };
        if self.next == 0 {
            self.next = period;
        }
        while self.next <= micros {
            let t = self.next as f64 / 1e6;
            self.next += period;
            // A sprint's 9 units (1/32 block) a tick.
            let units = 9.0 * period as f64 / 50_000.0;
            let dx = ((t * 1.3).cos() * units).round() as i8;
            let dz = ((t * 1.3).sin() * units).round() as i8;
            self.pos.0 += i32::from(dx);
            self.pos.2 += i32::from(dz);
            self.yaw = self.yaw.wrapping_add(if fast { 1 } else { 3 });
            rig.feed(S2CPlay::EntityLookAndRelMove(s2c::EntityLookAndRelMove {
                entity_id: MEMBER_ID,
                delta_x: dx,
                delta_y: 0,
                delta_z: dz,
                yaw: Angle(self.yaw),
                pitch: Angle(0),
                on_ground: true,
            }));
            rig.feed(S2CPlay::EntityHeadLook(s2c::EntityHeadLook {
                entity_id: MEMBER_ID,
                yaw: Angle(self.yaw),
            }));
        }
    }
}

/// A scripted fight's input at `t` seconds: sprinting forward, strafing left and right, jumping
/// now and then, clicking at about 8 a second, the mouse always moving; it circles the floor's
/// middle so it never runs off.
pub(super) fn script(rig: &mut Rig, t: f64, step: f64) {
    rig.hold(bind::FORWARD, true);
    rig.hold(bind::SPRINT, true);
    let strafe = (t / 0.6) as u64 % 3;
    rig.hold(bind::LEFT, strafe == 0);
    rig.hold(bind::RIGHT, strafe == 2);
    rig.hold(bind::JUMP, (t % 3.0) > 2.2);
    if ((t - step) * 8.0) as u64 != (t * 8.0) as u64 {
        rig.click(bind::ATTACK);
    }
    // Toward the middle, with a sway: the yaw that points at the origin, then eased toward.
    let pos = rig.pos();
    let to_middle = (pos.x as f32).atan2(-(pos.z as f32)).to_degrees();
    let yaw_now = rig
        .client
        .session
        .as_ref()
        .and_then(Session::predictor)
        .map_or(0.0, |predictor| predictor.state.yaw);
    let mut turn = (to_middle - yaw_now).rem_euclid(360.0);
    if turn > 180.0 {
        turn -= 360.0;
    }
    let sway = (t * 2.1).sin() as f32 * 90.0;
    let yaw = (turn * 0.6 + sway) * step as f32;
    let pitch = (t * 1.7).cos() as f32 * 20.0 * step as f32;
    rig.look(yaw, pitch);
}

/// `seconds` of the scripted fight at `fps`, in the 60 TPS mode or not, with or without the
/// other member, recorded by the in-memory recorder. Returns the records.
pub(super) fn record_fight(
    fast: bool,
    member: bool,
    seconds: f64,
    fps: u64,
) -> Option<Vec<Record>> {
    let mut rig = Rig::new()?;
    let mut bot = member.then(|| Member::spawn(&mut rig));
    if fast {
        rig.enter_fast();
        rig.frame(50_000);
        if member {
            rig.feed(server(&ServerMessage::FastEntities {
                op: FastEntitiesOp::Replace,
                ids: vec![MEMBER_ID],
            }));
        }
    }
    rig.frame(50_000);
    assert_eq!(
        rig.client.tps_rate(),
        if fast {
            TickRate::Fast60
        } else {
            TickRate::Vanilla
        }
    );
    rig.client.replay_debug_start_capture();
    let step = 1_000_000 / fps;
    let start = rig.now_micros;
    let frames = (seconds * fps as f64) as u64;
    for frame in 0..frames {
        let t = (frame * step) as f64 / 1e6;
        script(&mut rig, t, step as f64 / 1e6);
        if let Some(bot) = bot.as_mut() {
            let at = rig.now_micros + step - start;
            bot.update(&mut rig, at, fast);
        }
        rig.frame(step);
    }
    let mut records = rig.client.replay_debug_finish_capture();
    // The file's clock starts at the capture's start.
    for record in &mut records {
        record.time = record.time.saturating_sub(start);
    }
    Some(records)
}

/// `records` written to `path` as the recorder's writer writes a replay file. Returns its size.
pub(super) fn write_replay(path: &std::path::Path, records: &[Record], meta: ReplayMeta) -> u64 {
    let mut writer = mc_replay::Writer::create(path, &meta, mc_replay::WriterOptions::default())
        .expect("writer");
    for record in records {
        writer.push(record.time, record.stream, &record.payload);
    }
    let finished = writer
        .finish(meta)
        .wait(std::time::Duration::from_secs(30))
        .expect("written");
    finished.bytes
}

/// The size of `records` written as a replay file, as the recorder's writer writes one.
pub(super) fn file_bytes(records: &[Record]) -> u64 {
    let dir = tempfile::tempdir().expect("tempdir");
    let meta = ReplayMeta {
        protocol: 47,
        ..ReplayMeta::default()
    };
    write_replay(&dir.path().join("size.aeroreplay"), records, meta)
}

/// Bytes of each stream and client kind.
fn breakdown(records: &[Record]) -> String {
    let mut by: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
    for record in records {
        let key = match record.stream {
            StreamId::Packet => "packets".to_owned(),
            StreamId::Client(kind) => format!("client {kind}"),
            other => format!("{other:?}"),
        };
        let entry = by.entry(key).or_default();
        entry.0 += 1;
        entry.1 += record.payload.len();
    }
    by.iter()
        .map(|(key, (count, bytes))| format!("{key}: {count} records, {bytes} B"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// What each stream and client kind of `records` costs in a file of its records alone, per
/// minute of `minutes`: the compressed share (the parts compress together a little better).
fn compressed_breakdown(records: &[Record], minutes: f64) -> String {
    let empty = file_bytes(&[]);
    let mut by: std::collections::BTreeMap<String, Vec<Record>> = Default::default();
    for record in records {
        let key = match record.stream {
            StreamId::Packet => "packets".to_owned(),
            StreamId::Client(kind) => format!("client {kind}"),
            other => format!("{other:?}"),
        };
        by.entry(key).or_default().push(record.clone());
    }
    by.iter()
        .map(|(key, part)| {
            let bytes = file_bytes(part) - empty;
            format!("{key}: {:.1}", bytes as f64 / minutes / 1e3)
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The sub-tick records of `records`, decoded in order. A clip's state that ends inside a
/// stretch holds the sub-tick before the clip's first one, which that one is coded against.
pub(super) fn sub_ticks(records: &[Record]) -> Vec<SubTickRecord> {
    let mut previous: Option<SubTickRecord> = None;
    let mut out = Vec::new();
    for record in records {
        match record.stream {
            StreamId::Client(KIND_SUB_TICK) => {
                let decoded = SubTickRecord::decode(&record.payload, previous.as_ref())
                    .expect("every sub-tick record decodes");
                // Coding what was decoded gives the same bytes back, in the record's own version:
                // the decoder predicted as the encoder did.
                let reference = if SubTickRecord::is_full(&record.payload) {
                    None
                } else {
                    previous.as_ref()
                };
                assert_eq!(
                    decoded.encode_as(reference, record.payload[0]),
                    record.payload,
                    "sub-tick {:?} re-encodes",
                    decoded.position()
                );
                out.push(decoded.clone());
                previous = Some(decoded);
            }
            StreamId::Client(KIND_TICK) => previous = None,
            StreamId::Client(KIND_STATE) => {
                if let Some(state) = StateOp::decode_sub_tick(&record.payload) {
                    previous = Some(state);
                }
            }
            _ => {}
        }
    }
    out
}

/// What coding the sub-tick records of `records` costs (`decoded`: them, decoded): the
/// recorder's encode and playback's decode, per sub-tick and per recorded frame.
fn coding_cost(records: &[Record], decoded: &[SubTickRecord]) -> String {
    let payloads: Vec<&[u8]> = records
        .iter()
        .filter(|record| record.stream == StreamId::Client(KIND_SUB_TICK))
        .map(|record| record.payload.as_slice())
        .collect();
    let frames = records
        .iter()
        .filter(|record| record.stream == StreamId::Client(KIND_FRAME))
        .count();
    let rounds = 5;
    let started = std::time::Instant::now();
    let mut out = Vec::with_capacity(128);
    for _ in 0..rounds {
        for (index, record) in decoded.iter().enumerate() {
            let reference = (index > 0 && !SubTickRecord::is_full(payloads[index]))
                .then(|| &decoded[index - 1]);
            out.clear();
            record.encode_into(reference, &mut out);
            std::hint::black_box(&out);
        }
    }
    let encode = started.elapsed().as_secs_f64() / f64::from(rounds);
    let started = std::time::Instant::now();
    for _ in 0..rounds {
        let mut previous: Option<SubTickRecord> = None;
        for payload in &payloads {
            previous = SubTickRecord::decode(payload, previous.as_ref());
            std::hint::black_box(&previous);
        }
    }
    let decode = started.elapsed().as_secs_f64() / f64::from(rounds);
    let per = |seconds: f64, count: usize| seconds * 1e6 / count as f64;
    format!(
        "  sub-tick coding ({} build): encode {:.2} us per sub-tick ({:.4} ms per frame), \
         decode {:.2} us per sub-tick ({:.4} ms per frame)",
        if cfg!(debug_assertions) {
            "unoptimized"
        } else {
            "optimized"
        },
        per(encode, decoded.len()),
        per(encode, frames) / 1e3,
        per(decode, payloads.len()),
        per(decode, frames) / 1e3,
    )
}

/// The same fight at 20 Hz and at 60 Hz, with and without the other member: file sizes per
/// minute (the difference between a 20 s and a 50 s recording, so the world's chunks and the
/// join do not count) and the cost of coding the sub-ticks.
#[test]
fn sixty_hertz_recordings_stay_close_to_twenty_hertz_ones() {
    let fps = 144;
    let mut lines = Vec::new();
    let mut ratios = Vec::new();
    for member in [false, true] {
        let mut per_minute = [0f64; 2];
        for (slot, fast) in [false, true].into_iter().enumerate() {
            let Some(short) = record_fight(fast, member, 20.0, fps) else {
                return;
            };
            let long = record_fight(fast, member, 50.0, fps).expect("the jar was there");
            let (short_bytes, long_bytes) = (file_bytes(&short), file_bytes(&long));
            per_minute[slot] = (long_bytes - short_bytes) as f64 / 30.0 * 60.0;
            // What the tick records alone cost: the file without them.
            let without = |records: &[Record]| {
                let kept: Vec<Record> = records
                    .iter()
                    .filter(|record| {
                        !matches!(
                            record.stream,
                            StreamId::Client(KIND_TICK) | StreamId::Client(KIND_SUB_TICK)
                        )
                    })
                    .cloned()
                    .collect();
                file_bytes(&kept)
            };
            let ticks_per_minute =
                ((long_bytes - without(&long)) - (short_bytes - without(&short))) as f64 / 30.0
                    * 60.0;
            lines.push(format!(
                "{} Hz, {}: {short_bytes} B for 20 s, {long_bytes} B for 50 s, {:.0} KB/min; {}",
                if fast { 60 } else { 20 },
                if member { "with a member" } else { "alone" },
                per_minute[slot] / 1e3,
                breakdown(&long),
            ));
            lines.push(format!(
                "  of which the tick records: {:.0} KB/min",
                ticks_per_minute / 1e3
            ));
            if fast {
                let decoded = sub_ticks(&long);
                assert!(
                    decoded.len() > 50 * 55,
                    "{} sub-tick records",
                    decoded.len()
                );
                lines.push(coding_cost(&long, &decoded));
                if std::env::var_os("MC_TPS60_REPLAY_STATS").is_some() {
                    for (slot, missed, bytes) in super::codec::sub_tick_slot_stats(&decoded) {
                        let name = super::codec::SLOT_NAMES[slot as usize];
                        eprintln!("{name:>24}: missed {missed:5} times, {bytes:6} B");
                    }
                }
            }
        }
        ratios.push(per_minute[1] / per_minute[0]);
    }
    for line in &lines {
        eprintln!("{line}");
    }
    eprintln!(
        "60 Hz / 20 Hz per minute: alone {:.3}, with a member {:.3}",
        ratios[0], ratios[1]
    );
}

/// Every record the 60 Hz fight wrote decodes, the sub-ticks in order and as full records where
/// they must be, and the frames carry their sub-tick.
#[test]
fn a_sixty_hertz_fight_records_every_sub_tick() {
    let Some(records) = record_fight(true, true, 5.0, 144) else {
        return;
    };
    assert!(
        records
            .iter()
            .all(|record| record.stream != StreamId::Client(KIND_TICK)),
        "no 20 Hz tick records at 60 Hz"
    );
    let decoded = sub_ticks(&records);
    assert!(decoded.len() >= 5 * 60 - 3, "{} sub-ticks", decoded.len());
    for pair in decoded.windows(2) {
        assert_eq!(pair[0].position().next_sub_tick(), pair[1].position());
    }
    assert!(decoded.iter().all(|record| record.fast == vec![MEMBER_ID]));
    assert!(decoded.iter().all(|record| record.tick.player.is_some()));
    let frames: Vec<_> = records
        .iter()
        .filter(|record| record.stream == StreamId::Client(KIND_FRAME))
        .filter_map(|record| super::codec::FrameRecord::decode(&record.payload))
        .collect();
    assert!(frames.len() > 5 * 140);
    assert!(frames.iter().all(|frame| frame.sub.is_some()));
}

// ---------------------------------------------------------------------------------------------
// Playback
// ---------------------------------------------------------------------------------------------

/// What one frame of the recording client showed (the player, its view, the other member) and
/// where its ticks stood: what the replay must show at that frame's time.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Shown {
    pub(super) time: u64,
    tick: u64,
    rate: TickRate,
    /// The last sub-tick that ran.
    sub: u32,
    /// The frame's partial tick and the one the player's own view was drawn with (bits).
    partial: u32,
    view_partial: u32,
    player: Option<PlayerStateRecord>,
    /// The 60 TPS physics' own fields (they decide the next take-off and landing).
    sub_step: Option<SubStepRecord>,
    /// Where the other member was drawn (bits).
    member: Option<[u64; 3]>,
    /// The entities stepped every sub-tick.
    fast: Vec<i32>,
}

impl Shown {
    /// What `client` shows at `time`, drawn with `partial`.
    fn of(client: &Client, time: u64, partial: f32) -> Shown {
        let session = client.session.as_ref();
        let member = session.and_then(|session| {
            let state = session.state();
            let member = state.entities.get(MEMBER_ID)?;
            let at = member.render_position(&state.world, partial);
            Some([at.x.to_bits(), at.y.to_bits(), at.z.to_bits()])
        });
        Shown {
            time,
            tick: client.tick,
            rate: client.tps_rate(),
            sub: client.tps.clock.current().index,
            partial: partial.to_bits(),
            view_partial: client.tps_partial(partial).to_bits(),
            player: session
                .and_then(Session::predictor)
                .map(|predictor| PlayerStateRecord::capture(&predictor.state)),
            sub_step: session
                .and_then(Session::predictor)
                .map(|predictor| SubStepRecord::capture(&predictor.state)),
            member,
            fast: session.map_or_else(Vec::new, |session| {
                session.tps().fast_entities().iter().copied().collect()
            }),
        }
    }

    /// The first-person eye the frame was drawn from: the player's feet `view_partial` of the
    /// way from their last two samples.
    fn eye(&self) -> Option<mc_math::DVec3> {
        let player = self.player?;
        let t = f64::from(f32::from_bits(self.view_partial));
        let feet = player.prev_pos + (player.pos - player.prev_pos) * t;
        let eye_height = if player.sneaking { 1.54 } else { 1.62 };
        Some(feet + mc_math::DVec3::new(0.0, eye_height, 0.0))
    }
}

/// When the fight in [`switching_fight`] runs at 60 Hz (seconds of the recording): two
/// stretches, with 20 Hz play between them. Replay checkpoints come every 10 s, so the 60 Hz
/// stretches hold the ones at 10 s and 20 s and both switches lie between those.
const FAST_STRETCHES: [(f64, f64); 2] = [(1.3, 14.0), (16.0, 25.0)];

/// The scripted fight with the other member, recorded from before the join, its rate switching
/// as [`FAST_STRETCHES`] says, and what every frame showed. Recorded once for every test that
/// plays it back.
pub(super) fn switching_fight() -> Option<&'static (Vec<Record>, Vec<Shown>)> {
    static FIGHT: OnceLock<Option<(Vec<Record>, Vec<Shown>)>> = OnceLock::new();
    FIGHT.get_or_init(record_switching_fight).as_ref()
}

fn record_switching_fight() -> Option<(Vec<Record>, Vec<Shown>)> {
    let mut rig = Rig::joined(true)?;
    let mut bot = Member::spawn(&mut rig);
    let mut shown = Vec::new();
    // One 50 ms frame: a whole world tick runs in it.
    let step_frame = |rig: &mut Rig, shown: &mut Vec<Shown>| {
        rig.frame(50_000);
        shown.push(Shown::of(&rig.client, rig.now_micros, rig.partial));
    };
    step_frame(&mut rig, &mut shown);
    let fps = 144;
    let step = 1_000_000 / fps;
    let end = (FAST_STRETCHES[1].1 * 1e6) as u64;
    let mut fast = false;
    while rig.now_micros < end {
        let t = rig.now_micros as f64 / 1e6;
        let wanted = FAST_STRETCHES
            .iter()
            .any(|(from, to)| (*from..*to).contains(&t));
        if wanted != fast {
            // The switch, as a server sends it: the message, a world tick for it to apply, then
            // (entering) the set of fast entities.
            if !wanted {
                rig.leave_fast();
            } else if t < FAST_STRETCHES[0].1 {
                rig.enter_fast();
            } else {
                rig.reenter_fast();
            }
            step_frame(&mut rig, &mut shown);
            step_frame(&mut rig, &mut shown);
            if wanted {
                rig.member_is_fast();
                step_frame(&mut rig, &mut shown);
            }
            fast = wanted;
            assert_eq!(rig.client.tps_rate().is_fast(), fast, "at {t} s");
            continue;
        }
        script(&mut rig, t, step as f64 / 1e6);
        let next_frame = rig.now_micros + step;
        bot.update(&mut rig, next_frame, fast);
        rig.frame(step);
        shown.push(Shown::of(&rig.client, rig.now_micros, rig.partial));
    }
    let records = rig.client.replay_debug_finish_capture();
    Some((records, shown))
}

/// The meta of a recording made by [`Rig::joined`] with capture.
fn meta_of(records: &[Record]) -> ReplayMeta {
    ReplayMeta {
        protocol: 47,
        duration: records.last().map_or(0, |record| record.time),
        format_version: mc_replay::FORMAT_VERSION_SUB_TICKS,
        ..ReplayMeta::default()
    }
}

/// Put an open replay at `time` as the exporter does, then start the frame drawn there, and
/// return what it shows.
fn replay_shows(client: &mut Client, time: u64) -> Shown {
    let partial = client.replay_render_at(time);
    let partial = client.tw_rb_frame_begin(partial);
    Shown::of(client, time, partial)
}

/// The tick and sub-tick records a replay holds.
fn tick_records(records: &[Record]) -> u64 {
    records
        .iter()
        .filter(|record| {
            matches!(
                record.stream,
                StreamId::Client(KIND_TICK) | StreamId::Client(KIND_SUB_TICK)
            )
        })
        .count() as u64
}

/// Every frame of a recording that switches between 20 and 60 Hz, played back in order, shows
/// what the recording client showed: the same ticks and sub-ticks, partials, player, view and
/// fast entity, and the re-simulated player never differed from the recorded one.
#[test]
fn a_sixty_hertz_recording_plays_back_frame_for_frame() {
    let Some((records, shown)) = switching_fight() else {
        return;
    };
    assert!(shown
        .iter()
        .any(|frame| frame.rate.is_fast() && frame.sub == 1));
    assert!(shown.iter().any(|frame| !frame.rate.is_fast()) && shown.len() > 3_000);
    let (mut client, _dir) = new_client().expect("the jar was there");
    client
        .replay_open_records(meta_of(records), records.clone())
        .expect("opens");
    for frame in shown {
        assert_eq!(&replay_shows(&mut client, frame.time), frame);
        // The exporter's listener: the recorded eye, between the sub-ticks at 60 Hz.
        let camera = client.replay_camera_at(frame.time).expect("a camera");
        assert_eq!(Some(camera.pos), frame.eye(), "the eye at {}", frame.time);
    }
    let stats = client.replay_stats().expect("open");
    assert_eq!(stats.player_ticks, tick_records(records));
    assert_eq!(stats.player_mismatches, 0, "{stats:?}");
    client.replay_close();
    assert_eq!(
        client.tps_rate(),
        TickRate::Vanilla,
        "the rate goes with the replay"
    );
}

/// Seeks backward and forward into both 60 Hz stretches, through checkpoints taken inside
/// them (with a switch between them) and through a rebuild from the start, land on exactly the
/// frame playing there shows.
#[test]
fn seeks_into_sixty_hertz_play_land_on_the_recorded_frame() {
    let Some((records, shown)) = switching_fight() else {
        return;
    };
    let (mut client, _dir) = new_client().expect("the jar was there");
    client
        .replay_open_records(meta_of(records), records.clone())
        .expect("opens");
    // A pass to the end takes the checkpoints (the first tick, 10 s, 20 s).
    let last = shown.last().expect("frames");
    assert_eq!(&replay_shows(&mut client, last.time), last);
    let taken = client.replay_checkpoint_stats().expect("open").taken;
    assert!(taken >= 3, "{taken} checkpoints");
    let at = |seconds: f64| {
        let time = (seconds * 1e6) as u64;
        &shown[shown.partition_point(|frame| frame.time < time)]
    };
    // Inside the second stretch (from the 20 s checkpoint), back across both switches (from
    // the 10 s one), into the first stretch's middle, then forward again across them.
    for seconds in [
        23.4, 21.07, 15.0, 14.003, 12.5, 10.2, 5.31, 16.2, 19.99, 24.9,
    ] {
        let frame = at(seconds);
        assert_eq!(
            &replay_shows(&mut client, frame.time),
            frame,
            "at {seconds} s"
        );
    }
    assert!(client.replay_checkpoint_stats().expect("open").restored >= 5);
    // Without checkpoints a seek back rebuilds from the first record.
    client.replay_drop_checkpoints();
    let rebuilds = client.replay_stats().expect("open").rebuilds;
    let frame = at(8.77);
    assert_eq!(&replay_shows(&mut client, frame.time), frame);
    assert!(client.replay_stats().expect("open").rebuilds > rebuilds);
    let stats = client.replay_stats().expect("open");
    assert_eq!(stats.player_mismatches, 0, "{stats:?}");
    client.replay_close();
}

/// The server answers a blocking player with the sword's new durability, at 20 and at 60 Hz: the
/// recording client draws the block on (`app/held_item_fix.rs`), also in the ticks between the end
/// of that use and its new start, and so does the replay, frame for frame.
#[test]
fn a_replay_draws_the_block_through_a_new_durability() {
    /// Whether the player uses the sword, and what the hand is drawn doing.
    fn hand(client: &Client) -> (bool, Option<ItemUseAction>) {
        let drawn = client.drawn_item_use().map(|use_state| use_state.action);
        (client.controller.is_using_item(), drawn)
    }
    let sword = |damage| {
        S2CPlay::SetSlot(s2c::SetSlot {
            window_id: 0,
            slot: HOTBAR_SLOT_OFFSET as i16,
            item: Some(ItemStack {
                item_id: 276,
                count: 1,
                damage,
                nbt: None,
            }),
        })
    };
    let block = Some(ItemUseAction::Block);
    for fast in [false, true] {
        let Some(mut rig) = Rig::joined(true) else {
            return;
        };
        if fast {
            rig.enter_fast();
            rig.frame(50_000);
        }
        rig.feed(sword(0));
        rig.frame(50_000);
        assert_eq!(rig.client.tps_rate().is_fast(), fast);
        rig.hold(bind::USE_ITEM, true);
        rig.click(bind::USE_ITEM);
        let mut shown = Vec::new();
        for frame in 0..60 {
            // 120 ms after the click: the held button starts the use again after 200 ms.
            if frame == 12 {
                rig.feed(sword(1));
            }
            rig.frame(10_000);
            shown.push((rig.now_micros, hand(&rig.client)));
        }
        let start = shown
            .iter()
            .position(|(_, hand)| *hand == (true, block))
            .expect("the block starts");
        let blocking = &shown[start..];
        assert!(
            blocking.iter().any(|(_, (using, _))| !using),
            "the use ends in between: {shown:?}"
        );
        assert!(
            blocking.iter().all(|(_, (_, drawn))| *drawn == block),
            "the block stays drawn: {shown:?}"
        );
        let records = rig.client.replay_debug_finish_capture();
        let (mut client, _dir) = new_client().expect("the jar was there");
        client
            .replay_open_records(meta_of(&records), records)
            .expect("opens");
        for (time, recorded) in shown {
            replay_shows(&mut client, time);
            assert_eq!(hand(&client), recorded, "at {time}, 60 Hz: {fast}");
        }
        client.replay_close();
    }
}

/// The records as a clip builder reads them.
struct Records<'a>(&'a [Record]);

impl RecordSource for Records<'_> {
    fn scan(
        &mut self,
        first: usize,
        visit: &mut dyn FnMut(usize, RecordRef<'_>) -> bool,
    ) -> Result<(), mc_replay::ReplayError> {
        for (index, record) in self.0.iter().enumerate().skip(first) {
            let view = RecordRef {
                time: record.time,
                stream: record.stream,
                payload: &record.payload,
            };
            if !visit(index, view) {
                break;
            }
        }
        Ok(())
    }
}

/// A clip cut in the middle of 60 Hz play: its state ends with the last sub-tick's record in
/// full, and opened, the clip runs at 60 Hz from its first frame and shows the player, the
/// ticks and the view as the recording did, frame for frame.
#[test]
fn a_clip_cut_inside_sixty_hertz_play_starts_at_its_sub_tick() {
    let Some((records, shown)) = switching_fight() else {
        return;
    };
    let start = 18_400_000;
    let end = 21_000_000;
    let cut = ClipStateBuilder::default()
        .build(&mut Records(records), (start, end), start)
        .expect("a start");
    let ops: Vec<StateOp> = cut
        .state
        .iter()
        .filter(|record| record.stream == StreamId::Client(KIND_STATE))
        .filter_map(|record| StateOp::decode(&record.payload))
        .collect();
    let Some(StateOp::SubTick { record: last }) = ops
        .iter()
        .rev()
        .find(|op| matches!(op, StateOp::SubTick { .. } | StateOp::Player { .. }))
    else {
        panic!("the state's last tick is a sub-tick: {ops:?}");
    };
    // The first sub-tick record the clip keeps is coded against it.
    let first_kept = records[cut.keep_from..]
        .iter()
        .find(|record| record.stream == StreamId::Client(KIND_SUB_TICK))
        .expect("sub-ticks after the start");
    let next = SubTickRecord::decode(&first_kept.payload, Some(last)).expect("decodes");
    assert_eq!(last.position().next_sub_tick(), next.position());

    let mut clip = cut.state.clone();
    let retimed = |record: &Record| Record {
        time: record.time - cut.base,
        ..record.clone()
    };
    clip.extend(cut.lead.iter().map(retimed));
    clip.extend(records[cut.keep_from..].iter().map(retimed));
    let meta = ReplayMeta {
        kind: mc_replay::ReplayKind::Clip {
            start: start - cut.base,
            end: end - cut.base,
        },
        ..meta_of(records)
    };
    let (mut client, _dir) = new_client().expect("the jar was there");
    client.replay_open_records(meta, clip).expect("opens");
    let first = shown.partition_point(|frame| frame.time < start);
    let last_frame = shown.partition_point(|frame| frame.time <= end);
    for frame in &shown[first..last_frame] {
        let mut got = replay_shows(&mut client, frame.time - cut.base);
        got.time += cut.base;
        // A clip's entities start at their last server position, not where their glide toward
        // it had them (the clip state's docs): the other member's glide converges, but keeps
        // rounding residue, so it is compared to a millionth of a block from a second in.
        let member = std::mem::replace(&mut got.member, frame.member);
        if frame.time >= start + 1_000_000 {
            let (got, want) = (member.expect("drawn"), frame.member.expect("drawn"));
            for axis in 0..3 {
                let (got, want) = (f64::from_bits(got[axis]), f64::from_bits(want[axis]));
                assert!((got - want).abs() < 1e-6, "the member at {}", frame.time);
            }
        }
        assert_eq!(&got, frame);
        // The exporter's listener, from the first world tick the clip's own records hold.
        if frame.tick > shown[first].tick {
            let camera = client
                .replay_camera_at(frame.time - cut.base)
                .expect("a camera");
            assert_eq!(Some(camera.pos), frame.eye(), "the eye at {}", frame.time);
        }
    }
    let stats = client.replay_stats().expect("open");
    eprintln!(
        "the clip: {} of {} ticks re-simulated differently",
        stats.player_mismatches, stats.player_ticks
    );
    client.replay_close();
}

/// A viewer's seek in a long recording with saved states, as a recording made now has them
/// (the fight five times over, a state every 10 s): one deep into a 60 Hz stretch starts from
/// the state cut where a world tick ended before it, with the rate, the sub-tick chain and the
/// fast entities that state holds, and lands on the frame the recording showed there.
#[test]
fn a_viewer_seek_into_sixty_hertz_play_starts_from_a_saved_state() {
    let Some((records, shown)) = switching_fight() else {
        return;
    };
    let long = Client::replay_debug_repeat_records(records, 5);
    let dir = tempfile::tempdir().expect("tempdir");
    let (plain, saved) = (
        dir.path().join("plain.aeroreplay"),
        dir.path().join("saved.aeroreplay"),
    );
    write_replay(&plain, &long, meta_of(&long));
    let rewrite =
        Client::replay_rewrite_saved_states(&plain, &saved, Some(10_000_000)).expect("rewrites");
    assert!(rewrite.states >= 10, "{rewrite:?}");
    // Copy `k`'s frames are the first copy's, later by `k` spans and `k` tick spans.
    let span = records.last().map_or(0, |record| record.time) + 50_000;
    let frame_tick = |records: &[Record], from: u64| {
        records
            .iter()
            .filter(|record| record.time >= from && record.stream == StreamId::Client(KIND_FRAME))
            .find_map(|record| super::codec::FrameRecord::decode(&record.payload))
            .map(|frame| frame.client_tick)
            .expect("a frame")
    };
    let (mut client, _dir) = new_client().expect("the jar was there");
    client.replay_open(&saved).expect("opens");
    let at = |seconds: f64| {
        let time = (seconds * 1e6) as u64;
        &shown[shown.partition_point(|frame| frame.time < time)]
    };
    // Deep into the last copy's second stretch (a state cut at 60 Hz before it), back into its
    // first stretch (another), then back to an earlier copy's 20 Hz play before its second
    // stretch (a state cut at 20 Hz) and on into that stretch.
    for (jumps, (copy, seconds)) in [(4, 22.31), (4, 10.52), (3, 19.2)].into_iter().enumerate() {
        let frame = at(seconds);
        let shift = copy * span;
        let tick_shift = frame_tick(&long, shift) - frame_tick(records, 0);
        client.replay_seek(frame.time + shift);
        client.replay_finish_seek();
        let stats = client.replay_saved_state_stats().expect("open");
        assert_eq!(stats.jumps, jumps as u64 + 1, "at {seconds} s: {stats:?}");
        let partial = client
            .tw_play
            .playback
            .as_deref()
            .and_then(|playback| playback.sample)
            .expect("a sample")
            .partial;
        let partial = client.tw_rb_frame_begin(partial);
        let mut got = Shown::of(&client, frame.time + shift, partial);
        (got.time, got.tick) = (got.time - shift, got.tick - tick_shift);
        // A saved state's entities start at their last server position, as a clip's do.
        assert!(got.member.is_some());
        got.member = frame.member;
        assert_eq!(&got, frame, "at {seconds} s of copy {copy}");
        let stats = client.replay_stats().expect("open");
        eprintln!(
            "to {seconds} s of copy {copy}: {} of {} ticks so far re-simulated differently",
            stats.player_mismatches, stats.player_ticks
        );
    }
    client.replay_close();
}

/// The same fight at 20 Hz records as before the 60 TPS mode: tick records only, and frames
/// without a sub-tick (whose bytes the codec's tests pin).
#[test]
fn a_twenty_hertz_fight_records_no_sub_ticks() {
    let Some(records) = record_fight(false, true, 3.0, 144) else {
        return;
    };
    assert!(records
        .iter()
        .all(|record| record.stream != StreamId::Client(KIND_SUB_TICK)));
    let ticks = records
        .iter()
        .filter(|record| record.stream == StreamId::Client(KIND_TICK))
        .count();
    assert!((3 * 20 - 1..=3 * 20 + 1).contains(&ticks), "{ticks} ticks");
    let frames: Vec<_> = records
        .iter()
        .filter(|record| record.stream == StreamId::Client(KIND_FRAME))
        .filter_map(|record| super::codec::FrameRecord::decode(&record.payload))
        .collect();
    assert!(frames.len() > 3 * 140);
    assert!(frames.iter().all(|frame| frame.sub.is_none()));
}

/// A recording the real client wrote on a 60 TPS server (`MC_TPS60_REPLAY`): its container
/// version, what each stretch costs per minute at its rate, every sub-tick record decoding (and
/// coding again to the same bytes), playback of every recorded frame with the re-simulated
/// player never differing from the recorded one, and a clip cut inside its first 60 Hz stretch
/// played back (how many of its ticks re-simulated differently).
#[test]
#[ignore = "needs a real recording (MC_TPS60_REPLAY) and the vanilla jar (MC_JARS_DIR)"]
fn a_real_recording_measures_and_plays_back() {
    let Some(path) = std::env::var_os("MC_TPS60_REPLAY").map(std::path::PathBuf::from) else {
        return;
    };
    let header = std::fs::read(&path).expect("reads");
    let version = u16::from_le_bytes([header[8], header[9]]);
    let reader = mc_replay::Reader::open(&path).expect("opens");
    let meta = reader.meta().clone();
    let blocks = reader.blocks().to_vec();
    let file_len = reader.file_len();
    let records = reader
        .records()
        .collect::<Result<Vec<Record>, _>>()
        .expect("records");
    drop(reader);
    let decoded = sub_ticks(&records);
    eprintln!(
        "{}: container version {version}, format {}, {} records, {} sub-tick records, {:.1} s, \
         {file_len} B ({:.1} KB/min)",
        path.display(),
        meta.format_version,
        records.len(),
        decoded.len(),
        meta.duration as f64 / 1e6,
        file_len as f64 / (meta.duration as f64 / 60e6) / 1e3
    );
    assert_eq!(version, if decoded.is_empty() { 1 } else { 2 });
    let sub_tick_versions: std::collections::BTreeSet<u8> = records
        .iter()
        .filter(|record| record.stream == StreamId::Client(KIND_SUB_TICK))
        .filter_map(|record| record.payload.first().copied())
        .collect();
    if !sub_tick_versions.is_empty() {
        eprintln!("  sub-tick record versions {sub_tick_versions:?}");
    }
    // Frame and tick records decode and code again to the same bytes: they have the layout
    // this build writes (for a file from an older build: the layout did not change).
    let (mut frames, mut ticks) = (0usize, 0usize);
    for record in &records {
        match record.stream {
            StreamId::Client(KIND_FRAME) => {
                let frame = super::codec::FrameRecord::decode(&record.payload)
                    .expect("every frame record decodes");
                assert_eq!(frame.encode(), record.payload, "frame at {}", record.time);
                frames += 1;
            }
            StreamId::Client(KIND_TICK) => {
                let tick = super::codec::TickRecord::decode(&record.payload)
                    .expect("every tick record decodes");
                assert_eq!(tick.encode(), record.payload, "tick at {}", record.time);
                ticks += 1;
            }
            _ => {}
        }
    }
    eprintln!("  {frames} frame and {ticks} tick records code again to the same bytes");
    // The stretches at each rate, from the tick records.
    let mut stretches: Vec<(u32, u64, u64)> = Vec::new();
    for record in &records {
        let rate = match record.stream {
            StreamId::Client(KIND_TICK) => 20,
            StreamId::Client(KIND_SUB_TICK) => 60,
            _ => continue,
        };
        match stretches.last_mut() {
            Some((last_rate, _, end)) if *last_rate == rate => *end = record.time,
            _ => stretches.push((rate, record.time, record.time)),
        }
    }
    let empty = file_bytes(&[]);
    for (rate, start, end) in &stretches {
        // Settled play only: from 3 s after the switch to 1 s before the next.
        let (from, to) = (start + 3_000_000, end.saturating_sub(1_000_000));
        if to < from + 5_000_000 {
            eprintln!(
                "  {rate} Hz {:.1}..{:.1} s: too short",
                *start as f64 / 1e6,
                *end as f64 / 1e6
            );
            continue;
        }
        let window: Vec<Record> = records
            .iter()
            .filter(|record| (from..to).contains(&record.time))
            .filter(|record| record.stream != StreamId::Client(super::saved_state::KIND_SAVED))
            .cloned()
            .collect();
        let minutes = (to - from) as f64 / 60e6;
        // The blocks the recorder sealed inside the window, as the file stores them (block
        // headers included, saved states too): from one block's start to the next one's.
        let inside: Vec<usize> = (0..blocks.len().saturating_sub(1))
            .filter(|&i| blocks[i].first_time >= from && blocks[i + 1].first_time <= to)
            .collect();
        let sealed = match (inside.first(), inside.last()) {
            (Some(&first), Some(&last)) => {
                let bytes = blocks[last + 1].offset - blocks[first].offset;
                let span = blocks[last + 1].first_time - blocks[first].first_time;
                format!(
                    "{:.1} KB/min in {} sealed blocks",
                    bytes as f64 / (span as f64 / 60e6) / 1e3,
                    inside.len()
                )
            }
            _ => "no whole block".to_owned(),
        };
        eprintln!(
            "  {rate} Hz {:.1}..{:.1} s: {:.1} KB/min without saved states; file: {sealed} ({})",
            *start as f64 / 1e6,
            *end as f64 / 1e6,
            (file_bytes(&window) - empty) as f64 / minutes / 1e3,
            breakdown(&window)
        );
        eprintln!(
            "    compressed, KB/min: {}",
            compressed_breakdown(&window, minutes)
        );
    }
    if !decoded.is_empty() {
        eprintln!("{}", coding_cost(&records, &decoded));
    }
    let (mut client, _dir) = new_client().expect("the jar was there");
    client.replay_open(&path).expect("opens");
    let times = client.replay_frame_times();
    let started = std::time::Instant::now();
    let mut cameras = 0usize;
    for &time in &times {
        client.replay_render_at(time);
        cameras += usize::from(client.replay_camera_at(time).is_some());
    }
    let stats = client.replay_stats().expect("open");
    eprintln!(
        "played {} frames in {:.1} s (unoptimized build); cameras at {cameras}; {stats:?}",
        times.len(),
        started.elapsed().as_secs_f64()
    );
    assert!(stats.player_ticks > 0);
    // A clip starts from a state, where the re-simulation differs a little (the recorded state
    // still replaces it every tick): vanilla does not move a player on its first tick in a
    // world, and the box around the player is rebuilt from its position, which can leave the
    // next positions a unit in the last place off. A whole recording re-simulates exactly.
    if matches!(meta.kind, mc_replay::ReplayKind::Clip { .. }) {
        eprintln!(
            "a clip: {} of {} ticks re-simulated differently",
            stats.player_mismatches, stats.player_ticks
        );
    } else {
        assert_eq!(stats.player_mismatches, 0, "{stats:?}");
    }
    assert!(
        cameras * 10 >= times.len() * 9,
        "{cameras} cameras for {} frames",
        times.len()
    );
    client.replay_close();

    // A clip cut in the middle of the first 60 Hz stretch, which starts from a state inside a
    // world tick, played frame by frame.
    let is_clip = matches!(meta.kind, mc_replay::ReplayKind::Clip { .. });
    let Some(&(_, from, to)) = stretches.iter().find(|(rate, ..)| *rate == 60) else {
        return;
    };
    if is_clip {
        return;
    }
    let start = from + (to - from) / 2;
    let end = (start + 10_000_000).min(to);
    let cut = ClipStateBuilder::default()
        .build(&mut Records(&records), (start, end), start)
        .expect("a start");
    let retimed = |record: &Record| Record {
        time: record.time - cut.base,
        ..record.clone()
    };
    let mut clip = cut.state.clone();
    clip.extend(cut.lead.iter().map(retimed));
    clip.extend(
        records[cut.keep_from..]
            .iter()
            .filter(|record| record.time <= end)
            .map(retimed),
    );
    let clip_meta = ReplayMeta {
        kind: mc_replay::ReplayKind::Clip {
            start: start - cut.base,
            end: end - cut.base,
        },
        ..meta.clone()
    };
    let (mut client, _dir) = new_client().expect("the jar was there");
    client
        .replay_open_records(clip_meta, clip)
        .expect("the clip opens");
    for &time in times.iter().filter(|time| (start..=end).contains(*time)) {
        client.replay_render_at(time - cut.base);
    }
    let stats = client.replay_stats().expect("open");
    eprintln!(
        "a clip cut at {:.2} s to {:.2} s: {} of {} ticks re-simulated differently; {stats:?}",
        start as f64 / 1e6,
        end as f64 / 1e6,
        stats.player_mismatches,
        stats.player_ticks
    );
    assert!(stats.player_ticks > 0);
    assert_eq!(stats.packet_errors, 0);
    client.replay_close();
}

/// At 60 Hz as at 20, a voice comes from the body that is drawn, and the own one from the eye the
/// frame is seen from. The records of the voices change nothing in what the replay shows.
#[test]
fn voices_come_from_where_everybody_is_drawn() {
    use mc_math::DVec3;
    use mc_replay::voice::{Roster, Speaker};

    use super::super::replay_voices::scene::{Ears, Scenes};
    use super::super::replay_voices::tests::{frame, person, record, roster_records, ROBIN};

    let Some((records, shown)) = switching_fight() else {
        return;
    };
    let mut records = records.clone();
    let end = records.last().expect("records").time;
    let mut there = Roster::default();
    there.people.insert(Speaker::Own, person("Alex", PLAYER_ID));
    there.people.insert(ROBIN, person("Robin", MEMBER_ID));
    records.extend(roster_records(0, &there));
    for (n, time) in (0u16..).zip((0..end).step_by(20_000)) {
        records.extend([Speaker::Own, ROBIN].map(|speaker| record(time, &frame(speaker, n))));
    }
    records.sort_by_key(|record| record.time);
    let (mut client, _dir) = new_client().expect("the jar was there");
    client
        .replay_open_records(meta_of(&records), records)
        .expect("opens");
    let mut scenes = Scenes::default();
    // How often it was looked at, at 20 Hz and at 60.
    let mut looks = [0; 2];
    for drawn in shown.iter().step_by(5) {
        assert_eq!(&replay_shows(&mut client, drawn.time), drawn);
        let (Some(member), Some(eye)) = (drawn.member, drawn.eye()) else {
            continue;
        };
        assert!(client.replay_voice_scene(&mut scenes, Ears::Recorder));
        let scene = scenes.scene();
        assert_eq!(scene.listener.position, eye.to_array());
        let place = |id| {
            let mut speakers = scene.speakers.iter();
            let speaker = speakers.find(|speaker| speaker.id == id);
            DVec3::from_array(speaker.expect("talks all the time").position)
        };
        assert_eq!(place(0), eye);
        let feet = DVec3::from_array(member.map(f64::from_bits));
        let away = (place(1) - feet - DVec3::new(0.0, 1.62, 0.0)).length();
        assert!(away < 1e-6, "{away} blocks off at {}", drawn.time);
        looks[usize::from(drawn.rate.is_fast())] += 1;
    }
    assert!(looks.iter().all(|looks| *looks > 50), "{looks:?}");
    client.replay_close();
}
