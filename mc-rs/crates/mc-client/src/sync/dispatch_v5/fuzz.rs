//! Hostile but decodable protocol-5 packets through the 1.7.10 handlers ([`apply_v5`]): never a
//! panic.
//!
//! The protocol-5 fuzz in `mc-protocol` stops at the decoder, and `sync::fuzz` builds 1.8.9
//! packets only. This one starts from what a 1.7.10 server really sends: the inbound packets of
//! the 1.7.10 oracle's recordings of the real 1.7.10 client (`tests/fixtures/v17_oracle/java17`),
//! plus [`seeds`], one or two packets of each kind no recording carries (the experience orb, maps,
//! particles, the scoreboard and teams, world events and sounds, block actions and break
//! animations, time, spawn position, a bed, a collection, a painting, statistics, a global
//! entity, a game state change). Each recording's packets and then the seeds are applied in order
//! to a fresh state (its join, chunks, spawns, windows), then mutated copies follow: bytes, and
//! four-byte windows, of a packet's body replaced with boundary values (zero, -1, the extremes,
//! the local player's entity id). Each copy is drawn kind first, then a packet of that kind, so
//! rare kinds are tried as often as common ones; S00, S08 and S40 are not drawn (`apply_v5` does
//! nothing with the first two and only reports the third). Only a copy the real decoder reads in
//! full reaches a handler, so a failure here is a crash a server can trigger. An `Err` is fine:
//! the session logs it and the connection goes on (module docs). A panic found and not yet fixed
//! is pinned in [`KNOWN_PANICS`] with its cause. No tick runs between packets, so the per-tick
//! ease of what they set is not reached here.

use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};

use mc_protocol::PacketBuffer;
use serde_json::Value;

use super::*;

const RECORDINGS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/v17_oracle/java17"
);

/// Mutated copies tried per recording.
const MUTATIONS: usize = 300;

/// Packet ids never drawn for mutation: S00 and S08 change nothing in `apply_v5` (the network
/// task answers the keep-alive, the session applies the position), S40 only reports.
const NOT_DRAWN: [i32; 3] = [0x00, 0x08, 0x40];

/// The panics this test finds today, each pinned as (packet kind, panic message, cause): every
/// other panic fails the test, and so does a pinned one that no longer happens (a fix: remove
/// its row).
const KNOWN_PANICS: &[(&str, &str, &str)] = &[];

/// A deterministic xorshift64* stream: every failure reproduces from its recording and step.
struct Stream(u64);

impl Stream {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).expect("below n")
    }
}

/// The packet id, its length on the wire and the packet, when the decoder reads all of `wire`.
fn decode(wire: &[u8]) -> Option<(i32, usize, S2CPlay5)> {
    let mut buf = PacketBuffer::from_slice(wire);
    let id = buf.read_varint().ok()?;
    let id_len = wire.len() - buf.remaining();
    let packet = S2CPlay5::read(id, &mut buf).ok()?;
    (buf.remaining() == 0).then_some((id, id_len, packet))
}

/// One to three replacements in `wire`'s body; the packet id stays.
fn mutate(stream: &mut Stream, wire: &[u8], id_len: usize, local: i32) -> Vec<u8> {
    let mut out = wire.to_vec();
    if out.len() <= id_len {
        return out;
    }
    for _ in 0..=stream.below(3) {
        let at = id_len + stream.below(out.len() - id_len);
        if stream.below(2) == 0 {
            out[at] = [0x00, 0xFF, 0x7F, 0x80, 0x01, stream.next() as u8][stream.below(6)];
        } else {
            // An int-sized window: a coordinate's, a count's or an entity id's extremes.
            let value = [0, -1, 1, i32::MAX, i32::MIN, local][stream.below(6)];
            for (slot, byte) in out[at..].iter_mut().zip(value.to_be_bytes()) {
                *slot = byte;
            }
        }
    }
    out
}

/// Every recording's inbound packets in the order its frames delivered them.
fn corpus() -> Vec<(String, Vec<Vec<u8>>)> {
    let mut recordings: Vec<(String, Vec<Vec<u8>>)> = std::fs::read_dir(RECORDINGS)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let name = path.file_stem()?.to_str()?.to_owned();
            let text = std::fs::read_to_string(&path).ok()?;
            let recording: Value = serde_json::from_str(&text).expect("a recording");
            let blobs: Vec<Vec<u8>> = recording["blobs"]
                .as_array()?
                .iter()
                .map(|blob| {
                    let text = blob.as_str().expect("a hex blob");
                    (0..text.len())
                        .step_by(2)
                        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex"))
                        .collect()
                })
                .collect();
            let packets = recording["frames"]
                .as_array()?
                .iter()
                .flat_map(|frame| frame["inbound"].as_array().cloned().unwrap_or_default())
                .map(|packet| {
                    let blob = packet["blob"].as_u64().expect("a blob index");
                    blobs[usize::try_from(blob).expect("an index")].clone()
                })
                .collect();
            Some((name, packets))
        })
        .collect();
    recordings.sort_by(|a, b| a.0.cmp(&b.0));
    recordings
}

/// Packets of the kinds no recording carries, near the recordings' player (entity 200 is the
/// remote player most of them spawn), as a 1.7.10 server writes them.
fn seeds(local: i32) -> Vec<S2CPlay5> {
    vec![
        S2CPlay5::SpawnExperienceOrb(s2c5::SpawnExperienceOrb {
            entity_id: 900,
            x: 8 * 32,
            y: 65 * 32,
            z: 10 * 32,
            xp_value: 7,
        }),
        S2CPlay5::CollectItem(s2c5::CollectItem {
            collected_entity_id: 900,
            collector_entity_id: local,
        }),
        S2CPlay5::Maps(s2c5::Maps {
            map_id: 0,
            data: vec![0, 10, 20, 34, 34, 18, 18],
        }),
        S2CPlay5::Particles(s2c5::Particles {
            particle_name: "iconcrack_276_0".to_owned(),
            x: 8.5,
            y: 65.0,
            z: 10.5,
            offset_x: 0.1,
            offset_y: 0.1,
            offset_z: 0.1,
            speed: 0.2,
            count: 8,
        }),
        S2CPlay5::Particles(s2c5::Particles {
            particle_name: "blockcrack_1_0".to_owned(),
            x: 8.5,
            y: 64.0,
            z: 10.5,
            offset_x: 0.0,
            offset_y: 0.0,
            offset_z: 0.0,
            speed: 0.0,
            count: 0,
        }),
        S2CPlay5::ScoreboardObjective(s2c5::ScoreboardObjective {
            objective_name: "kills".to_owned(),
            display_name: "Kills".to_owned(),
            mode: 0,
        }),
        S2CPlay5::UpdateScore(s2c5::UpdateScore {
            score_name: "Target".to_owned(),
            action: 0,
            objective_name: "kills".to_owned(),
            value: 3,
        }),
        S2CPlay5::DisplayScoreboard(s2c5::DisplayScoreboard {
            position: 1,
            score_name: "kills".to_owned(),
        }),
        S2CPlay5::Teams(s2c5::Teams {
            team_name: "red".to_owned(),
            mode: 0,
            display_name: "Red".to_owned(),
            prefix: "[R] ".to_owned(),
            suffix: String::new(),
            friendly_flags: 3,
            players: vec!["Target".to_owned(), "H1".to_owned()],
        }),
        S2CPlay5::TimeUpdate(s2c5::TimeUpdate {
            total_world_time: 24_000,
            world_time: 6_000,
        }),
        S2CPlay5::SpawnPosition(s2c5::SpawnPosition { x: 8, y: 64, z: 8 }),
        S2CPlay5::Effect(s2c5::Effect {
            effect_id: 2001,
            x: 8,
            y: 64,
            z: 10,
            data: 1,
            disable_relative_volume: false,
        }),
        S2CPlay5::SoundEffect(s2c5::SoundEffect {
            sound_name: "random.bow".to_owned(),
            x: 8 * 8,
            y: 65 * 8,
            z: 10 * 8,
            volume: 1.0,
            pitch: 63,
        }),
        S2CPlay5::BlockAction(s2c5::BlockAction {
            x: 8,
            y: 64,
            z: 10,
            data1: 1,
            data2: 1,
            block_id: 54,
        }),
        S2CPlay5::BlockBreakAnimation(s2c5::BlockBreakAnimation {
            breaker_id: 200,
            x: 8,
            y: 63,
            z: 10,
            progress: 5,
        }),
        S2CPlay5::UseBed(s2c5::UseBed {
            player_id: 200,
            x: 8,
            y: 64,
            z: 10,
        }),
        S2CPlay5::SpawnPainting(s2c5::SpawnPainting {
            entity_id: 901,
            title: "Kebab".to_owned(),
            x: 8,
            y: 65,
            z: 12,
            direction: 2,
        }),
        S2CPlay5::Statistics(s2c5::Statistics {
            entries: vec![("stat.jump".to_owned(), 4)],
        }),
        S2CPlay5::SpawnGlobalEntity(s2c5::SpawnGlobalEntity {
            entity_id: 902,
            kind: 1,
            x: 8 * 32,
            y: 64 * 32,
            z: 10 * 32,
        }),
        S2CPlay5::ChangeGameState(s2c5::ChangeGameState {
            reason: 1,
            value: 0.0,
        }),
    ]
}

/// `packet` on the wire: its VarInt id, then its body.
fn on_the_wire(packet: &S2CPlay5) -> Vec<u8> {
    let mut buf = PacketBuffer::new();
    buf.write_varint(packet.id());
    packet.write(&mut buf);
    buf.as_slice().to_vec()
}

/// The state after `packets` applied unmutated, and the local player's entity id.
fn replayed(packets: &[Vec<u8>]) -> (ClientState, i32) {
    let mut state = ClientState::new();
    let mut local = 0;
    for wire in packets {
        if let Some((_, _, packet)) = decode(wire) {
            if let S2CPlay5::JoinGame(join) = &packet {
                local = join.entity_id;
            }
            let _ = apply_v5(&mut state, packet, &mut Vec::new());
        }
    }
    (state, local)
}

/// Mutated packets from every recording through `apply_v5`: no panic but the pinned ones
/// ([`KNOWN_PANICS`]), every seed decodes, and enough copies reach the handlers. Prints how many
/// reached them, per packet id.
#[test]
fn mutated_recorded_packets_never_panic_the_1_7_10_handlers() {
    let recordings = corpus();
    if recordings.is_empty() {
        eprintln!("skip: no 1.7.10 recordings at {RECORDINGS}");
        return;
    }
    let mut tries = 0usize;
    let mut per_id: BTreeMap<i32, usize> = BTreeMap::new();
    let mut known = vec![0usize; KNOWN_PANICS.len()];
    let mut failures = Vec::new();
    for (index, (name, recorded)) in recordings.iter().enumerate() {
        let local = replayed(recorded).1;
        let mut packets = recorded.clone();
        for seed in seeds(local) {
            let bytes = on_the_wire(&seed);
            assert!(decode(&bytes).is_some(), "the seed {seed:?} decodes");
            packets.push(bytes);
        }
        // The kinds to draw from, each with its packets.
        let mut kinds: BTreeMap<i32, Vec<(usize, &[u8])>> = BTreeMap::new();
        for wire in &packets {
            if let Some((id, id_len, _)) = decode(wire) {
                if !NOT_DRAWN.contains(&id) {
                    kinds.entry(id).or_default().push((id_len, wire.as_slice()));
                }
            }
        }
        let kinds: Vec<Vec<(usize, &[u8])>> = kinds.into_values().collect();
        let mut state = replayed(&packets).0;
        let mut stream = Stream(0x9E37_79B9_7F4A_7C15 ^ (index as u64 + 1));
        for step in 0..MUTATIONS {
            let kind = &kinds[stream.below(kinds.len())];
            let (id_len, wire) = kind[stream.below(kind.len())];
            tries += 1;
            let mutated = mutate(&mut stream, wire, id_len, local);
            let Some((id, _, packet)) = decode(&mutated) else {
                continue;
            };
            *per_id.entry(id).or_default() += 1;
            let shown = format!("{packet:?}");
            let result = catch_unwind(AssertUnwindSafe(|| {
                let _ = apply_v5(&mut state, packet, &mut Vec::new());
            }));
            if let Err(panic) = result {
                let message = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                    .unwrap_or_default();
                let kind = shown.split('(').next().unwrap_or_default();
                match KNOWN_PANICS
                    .iter()
                    .position(|(known_kind, known_message, _)| {
                        kind == *known_kind && message == *known_message
                    }) {
                    Some(row) => known[row] += 1,
                    None => failures.push(format!("{name} step {step}: {message}\n  {shown:.400}")),
                }
                // A panic can leave the state half-updated: start the recording's state again.
                state = replayed(&packets).0;
            }
        }
    }
    for ((kind, message, why), hits) in KNOWN_PANICS.iter().zip(&known) {
        println!("known panic, {hits} times: {kind}: {message} ({why})");
        assert!(
            *hits > 0,
            "the pinned panic {kind}: {message} no longer happens: remove its row"
        );
    }
    let applied: usize = per_id.values().sum();
    let table: Vec<String> = per_id
        .iter()
        .map(|(id, count)| format!("0x{id:02X} {count}"))
        .collect();
    println!(
        "{} recordings, {tries} tries, {applied} mutated packets reached the handlers, {} packet \
         ids: {}",
        recordings.len(),
        per_id.len(),
        table.join(", ")
    );
    assert!(
        failures.is_empty(),
        "{} handler panics:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(
        applied >= 10 * recordings.len(),
        "only {applied} mutated packets decoded"
    );
}
