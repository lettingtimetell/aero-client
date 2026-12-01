//! Protocol-5 (1.7.10) captures replay through `mc-protocol`'s `v5` codec.
//!
//! A capture names its protocol in its header, and [`Replayer`] decodes by it: protocol 5 with
//! 1.7.10's packets. Every frame must decode, consume its bytes and re-encode to the captured
//! bytes, as every frame of a 1.8.9 capture must (`capture_replay.rs`).
//!
//! Real 1.7.10 traffic is private and never part of this repository: point `MC_V5_CAPTURES_DIR`
//! at a directory of captures to run [`real_1_7_10_captures_replay_clean`]; without it that test
//! skips. It reads `*.mccap` files whose header says protocol 5 (what the client's `MC_CAPTURE`
//! writes on a 1.7.10 connection) and `*.mc5cap` files of a protocol-5 test tool, which it
//! re-records into this crate's container first. The `mc5cap` layout: an 8-byte magic
//! `MC5WIRE\0`, a little-endian `u32` header length and a JSON header (`"protocol": 5`), then
//! records of `u8` direction (0 clientbound, 1 serverbound), `u8` state (0 handshaking,
//! 1 status, 2 login, 3 play), little-endian `u64` microseconds and `u32` length, and the frame
//! (VarInt id, body).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use mc_parity::capture::{state_from_tag, Capture, CaptureMeta, Recorder};
use mc_parity::replay::Decoded;
use mc_parity::{Direction, Replayer};
use mc_protocol::v5::chunk::MapChunkBulk;
use mc_protocol::v5::{self, c2s, s2c, C2SPlay5, S2CPlay5};
use mc_protocol::{handshake, login, State};
use mc_version::GameVersion;

/// The directory of private 1.7.10 captures.
const CAPTURES_ENV: &str = "MC_V5_CAPTURES_DIR";

fn play_s2c(packet: S2CPlay5) -> Decoded {
    Decoded::PlayClientboundV5(Box::new(packet))
}

fn play_c2s(packet: C2SPlay5) -> Decoded {
    Decoded::PlayServerboundV5(Box::new(packet))
}

/// A short 1.7.10 session through every state but status, with the packets whose protocol-5
/// bytes differ from 1.8.9's: the encryption pair's `i16`-prefixed arrays, the join without
/// 1.8.9's reduced-debug flag, a zlib chunk bulk, C04's stance and C0A's entity id.
fn session_1_7_10() -> Vec<(Direction, State, Decoded)> {
    let mut column = vec![1u8; 4096];
    column.extend(std::iter::repeat_n(0u8, 3 * 2048 + 256));
    let bulk = MapChunkBulk::from_raw(true, &[(0, 0, 1, 0, &column)]).expect("bulk");
    vec![
        (
            Direction::Serverbound,
            State::Handshaking,
            Decoded::Handshake(handshake::Handshake {
                protocol_version: 5,
                server_address: "localhost".into(),
                server_port: 25565,
                next_state: handshake::NextState::Login,
            }),
        ),
        (
            Direction::Serverbound,
            State::Login,
            Decoded::LoginStart(login::LoginStart {
                username: "Tester".into(),
            }),
        ),
        (
            Direction::Clientbound,
            State::Login,
            Decoded::EncryptionRequestV5(v5::login::EncryptionRequest {
                server_id: String::new(),
                public_key_der: vec![0x30, 0x81, 0x9F],
                verify_token: vec![1, 2, 3, 4],
            }),
        ),
        (
            Direction::Serverbound,
            State::Login,
            Decoded::EncryptionResponseV5(v5::login::EncryptionResponse {
                shared_secret_encrypted: vec![0xAB; 128],
                verify_token_encrypted: vec![0xCD; 128],
            }),
        ),
        (
            Direction::Clientbound,
            State::Login,
            Decoded::LoginSuccess(login::LoginSuccess {
                uuid: uuid::Uuid::from_u128(0x5eed),
                username: "Tester".into(),
            }),
        ),
        (
            Direction::Clientbound,
            State::Play,
            play_s2c(S2CPlay5::JoinGame(s2c::JoinGame {
                entity_id: 42,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 1,
                max_players: 20,
                level_type: "default".into(),
            })),
        ),
        (
            Direction::Clientbound,
            State::Play,
            play_s2c(S2CPlay5::MapChunkBulk(bulk)),
        ),
        (
            Direction::Clientbound,
            State::Play,
            play_s2c(S2CPlay5::KeepAlive(s2c::KeepAlive { id: 7 })),
        ),
        (
            Direction::Serverbound,
            State::Play,
            play_c2s(C2SPlay5::KeepAlive(c2s::KeepAlive { key: 7 })),
        ),
        (
            Direction::Serverbound,
            State::Play,
            play_c2s(C2SPlay5::PlayerPosition(c2s::PlayerPosition {
                x: 8.5,
                y: 64.0,
                stance: 65.62,
                z: 8.5,
                on_ground: true,
            })),
        ),
        (
            Direction::Serverbound,
            State::Play,
            play_c2s(C2SPlay5::Animation(c2s::Animation {
                entity_id: 42,
                animation_type: 1,
            })),
        ),
    ]
}

/// `frames` recorded as a capture whose header says `protocol`.
fn capture_of(protocol: i32, frames: &[(Direction, State, Decoded)]) -> Capture {
    let mut recorder = Recorder::new(CaptureMeta {
        protocol,
        address: "localhost:25565".into(),
        started_at_unix_millis: 0,
    });
    for (micros, (direction, state, packet)) in (0..).zip(frames) {
        recorder.record_at(*direction, *state, micros, &packet.encode());
    }
    recorder.finish()
}

#[test]
fn a_1_7_10_capture_replays_with_the_protocol_5_packets() {
    let session = session_1_7_10();
    // Through the container, as a file would be read.
    let bytes = capture_of(5, &session).encode().expect("encode");
    let capture = Capture::parse(&bytes).expect("parse");
    assert_eq!(capture.meta.protocol, 5);

    let replayer = Replayer::new(&capture);
    assert_eq!(replayer.version(), GameVersion::V1_7_10);
    let mut decoded = Vec::new();
    let report = replayer.run_with(|_, packet| decoded.push(packet.clone()));
    assert!(report.is_clean(), "{report:#?}");
    assert_eq!(report.byte_identical, session.len());
    let sent: Vec<Decoded> = session.into_iter().map(|(_, _, packet)| packet).collect();
    assert_eq!(decoded, sent);
    // The swing is protocol 5's: the entity id, then type 1.
    assert_eq!(
        capture.frames()[sent.len() - 1].payload,
        [0x0A, 0, 0, 0, 42, 1]
    );
    assert_eq!(Replayer::new(&capture).run(), report, "deterministic");
}

/// Negative control: the header decides. The same frames under protocol 47 do not replay
/// clean, while the frames both protocols share still do.
#[test]
fn the_same_frames_under_protocol_47_do_not_replay_clean() {
    let session = session_1_7_10();
    let capture = capture_of(47, &session);
    let replayer = Replayer::new(&capture);
    assert_eq!(replayer.version(), GameVersion::V1_8_9);
    let report = replayer.run();
    assert!(!report.is_clean(), "{report:#?}");

    let failed: BTreeSet<usize> = report
        .decode_failures
        .iter()
        .map(|failure| failure.frame)
        .chain(report.reencode_mismatches.iter().map(|m| m.frame))
        .collect();
    // The handshake, the login start and the login success are the same in both protocols.
    for shared in [0, 1, 4] {
        assert!(!failed.contains(&shared), "frame {shared}: {report:#?}");
    }
    // 1.8.9's C0A has no body: the id and the type are left unread.
    let swing = session.len() - 1;
    let mismatch = report
        .reencode_mismatches
        .iter()
        .find(|m| m.frame == swing)
        .unwrap_or_else(|| panic!("the swing replayed under protocol 47: {report:#?}"));
    assert_eq!(mismatch.unread, 5);
}

/// A `.mc5cap` file's frames re-recorded as a protocol-5 capture (layout in the module docs).
fn capture_from_mc5wire(bytes: &[u8], name: &str) -> Capture {
    assert_eq!(&bytes[..8], b"MC5WIRE\0", "{name}: magic");
    let header_len = u32::from_le_bytes(bytes[8..12].try_into().expect("4 bytes")) as usize;
    let header: serde_json::Value =
        serde_json::from_slice(&bytes[12..12 + header_len]).expect("JSON header");
    assert_eq!(header["protocol"], 5, "{name}: not a protocol-5 capture");
    let mut recorder = Recorder::new(CaptureMeta {
        protocol: 5,
        address: name.to_owned(),
        started_at_unix_millis: 0,
    });
    let mut at = 12 + header_len;
    while at < bytes.len() {
        let direction = Direction::from_tag(bytes[at]).expect("direction");
        let state = state_from_tag(bytes[at + 1]).expect("state");
        let micros = u64::from_le_bytes(bytes[at + 2..at + 10].try_into().expect("8 bytes"));
        let len = u32::from_le_bytes(bytes[at + 10..at + 14].try_into().expect("4 bytes")) as usize;
        recorder.record_at(direction, state, micros, &bytes[at + 14..at + 14 + len]);
        at += 14 + len;
    }
    recorder.finish()
}

/// One private capture as this crate's container would hold it: a `.mccap` as it is, a
/// `.mc5cap` re-recorded, encoded and parsed back.
fn read_capture(path: &Path) -> Capture {
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let bytes = std::fs::read(path).expect("read the capture");
    if path.extension().is_some_and(|x| x == "mccap") {
        return Capture::parse(&bytes).expect("parse the capture");
    }
    let encoded = capture_from_mc5wire(&bytes, &name)
        .encode()
        .expect("encode");
    Capture::parse(&encoded).expect("parse the re-recorded capture")
}

/// Real traffic with a vanilla 1.7.10 server: every frame decodes, consumes its bytes and
/// re-encodes to the captured bytes, gzip NBT included.
#[test]
fn real_1_7_10_captures_replay_clean() {
    let Some(dir) = std::env::var_os(CAPTURES_ENV).map(PathBuf::from) else {
        println!("skip: {CAPTURES_ENV} is not set");
        return;
    };
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect(CAPTURES_ENV)
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|x| x == "mc5cap" || x == "mccap")
        })
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "no .mc5cap or .mccap file in {CAPTURES_ENV}"
    );

    let (mut frames, mut seen) = (0, BTreeSet::new());
    let mut play_session = None;
    for path in &files {
        let name = path.file_name().unwrap_or(path.as_os_str());
        let capture = read_capture(path);
        assert_eq!(capture.meta.protocol, 5, "{name:?}: not a 1.7.10 capture");
        let replayer = Replayer::new(&capture);
        assert_eq!(replayer.version(), GameVersion::V1_7_10);
        let report = replayer.run();
        println!("{name:?}: {}", report.summary());
        assert!(
            report.decode_failures.is_empty(),
            "{name:?}: frames a real server sent did not decode:\n{:#?}",
            report.decode_failures
        );
        assert!(
            report.reencode_mismatches.is_empty(),
            "{name:?}: frames decoded but did not re-encode to the captured bytes:\n{:#?}",
            report.reencode_mismatches
        );
        assert!(report.is_clean(), "{name:?}: {}", report.summary());
        frames += report.frames;
        seen.extend(report.seen.keys().copied());
        if play_session.is_none() && capture.frames().iter().any(|f| f.state == State::Play) {
            play_session = Some(capture);
        }
    }
    println!(
        "{} captures, {frames} frames, {} distinct (state, direction, id)",
        files.len(),
        seen.len()
    );
    // Floors, so that "clean" cannot come to mean "clean and empty".
    assert!(frames > 300, "only {frames} frames");
    assert!(seen.len() >= 20, "only {} distinct packets", seen.len());

    // Negative control on real bytes: decoded as protocol 47, a session does not replay clean.
    let mut forced = play_session.expect("a capture that reaches the Play state");
    forced.meta.protocol = 47;
    let report = Replayer::new(&forced).run();
    println!(
        "{:?} as protocol 47: {}",
        forced.meta.address,
        report.summary()
    );
    assert!(!report.is_clean(), "{}", report.summary());
}
