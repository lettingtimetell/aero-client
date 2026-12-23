//! Print what an `.aeroreplay` file holds, and optionally check its packets byte for byte
//! against the `.mccap` capture that drove the session it recorded.
//!
//! ```text
//! cargo run -p mc-replay --example inspect -- <file.aeroreplay> [<capture.mccap>]
//! ```

use std::collections::BTreeMap;
use std::io::Read as _;

use mc_replay::voice::{self, Reason, Speaker, VoiceRecord};
use mc_replay::{read_info, Reader, StreamId};

/// What a file holds of the voice chat. Who speaks is told by numbers, never by names.
#[derive(Default)]
struct Voices {
    speakers: BTreeMap<Speaker, Talk>,
    /// Records about people, groups and rules, and those that are none.
    others: [(&'static str, usize); 4],
}

/// One speaker's frames.
#[derive(Default)]
struct Talk {
    frames: usize,
    packet_bytes: usize,
    record_bytes: usize,
    /// Frames heard because the speaker was near, in a group, or made an announcement.
    reasons: [usize; 3],
    /// Frames that say where the speaker was.
    placed: usize,
    /// When something is said, in replay time (µs): each stretch without a pause, from and to.
    said: Vec<(i64, i64)>,
}

/// A shorter pause than this ends nothing, in µs.
const PAUSE: i64 = 300_000;

impl Voices {
    fn add(&mut self, time: u64, payload: &[u8]) {
        let (n, name) = match VoiceRecord::decode(payload) {
            Some(VoiceRecord::Frame(frame)) => {
                let talk = self.speakers.entry(frame.speaker).or_default();
                let from = time as i64 + frame.offset;
                match talk.said.last_mut() {
                    Some((_, to)) if from < *to + PAUSE => *to = from + 20_000,
                    _ => talk.said.push((from, from + 20_000)),
                }
                talk.frames += 1;
                talk.packet_bytes += frame.packet.len();
                talk.record_bytes += payload.len();
                talk.placed += usize::from(frame.position.is_some());
                talk.reasons[match frame.reason {
                    Reason::Nearby => 0,
                    Reason::Group => 1,
                    Reason::Announcement => 2,
                }] += 1;
                return;
            }
            Some(VoiceRecord::Person(_)) => (0, "people"),
            Some(VoiceRecord::Group(_)) => (1, "groups"),
            Some(VoiceRecord::Rules(_)) => (2, "rules"),
            None => (3, "unknown"),
        };
        self.others[n] = (name, self.others[n].1 + 1);
    }

    fn print(&self) {
        for (n, (speaker, talk)) in self.speakers.iter().enumerate() {
            let who = match speaker {
                Speaker::Own => "the recorded player".to_owned(),
                Speaker::Account(_) => format!("player {n}"),
                Speaker::Number(number) => format!("number {number}"),
            };
            let seconds = talk.frames as f64 * 0.02;
            println!(
                "  voice of {who}: {} frames ({seconds:.1} s), {} bytes of sound in {} bytes of \
                 records ({:.1} KB per minute); near {}, group {}, announcement {}, placed {}",
                talk.frames,
                talk.packet_bytes,
                talk.record_bytes,
                talk.record_bytes as f64 / 1000.0 / (seconds / 60.0),
                talk.reasons[0],
                talk.reasons[1],
                talk.reasons[2],
                talk.placed
            );
            let said = talk.said.iter().take(50);
            let said: Vec<String> = said
                .map(|(from, to)| format!("{:.3}-{:.3}", *from as f64 / 1e6, *to as f64 / 1e6))
                .collect();
            println!("    speaks at (s): {}", said.join(" "));
        }
        for (name, count) in self.others.iter().filter(|(_, count)| *count > 0) {
            println!("  voice chat, records about {name}: {count}");
        }
    }
}

/// The clientbound Play frames of a `.mccap` capture the client applies (see
/// `examples/compression.rs`).
fn clientbound_play(path: &str) -> Vec<Vec<u8>> {
    let bytes = std::fs::read(path).expect("read the capture");
    assert_eq!(&bytes[0..8], b"MCCAP001", "a .mccap capture");
    let be32 = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
    let compressed = bytes[9] & 1 != 0;
    let address_len = usize::from(u16::from_be_bytes([bytes[22], bytes[23]]));
    let at = 24 + address_len;
    let count = be32(at) as usize;
    let stored_len = be32(at + 8) as usize;
    let stored = &bytes[at + 12..at + 12 + stored_len];
    let payload = if compressed {
        let mut out = Vec::new();
        flate2::read::ZlibDecoder::new(stored)
            .read_to_end(&mut out)
            .expect("inflate");
        out
    } else {
        stored.to_vec()
    };
    let mut frames = Vec::new();
    let mut pos = 0;
    for _ in 0..count {
        let (direction, state) = (payload[pos], payload[pos + 1]);
        let len = u32::from_be_bytes(payload[pos + 10..pos + 14].try_into().expect("4")) as usize;
        let frame = payload[pos + 14..pos + 14 + len].to_vec();
        pos += 14 + len;
        if direction == 0 && state == 3 && !matches!(frame.first(), Some(0x00 | 0x40 | 0x46)) {
            frames.push(frame);
        }
    }
    frames
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: inspect <file.aeroreplay> [<capture.mccap>]");
        std::process::exit(2);
    };
    let info = read_info(path).expect("read the header and footer");
    let reader = Reader::open(path).expect("open");
    println!("file: {path} ({} bytes)", info.size_bytes);
    println!("recovered (no footer): {}", reader.recovered());
    println!("meta: {}", reader.meta().to_json());
    println!("window: {:?}", reader.meta().window());
    let blocks = reader.blocks();
    println!(
        "blocks: {} ({} prefix, {} keyframe)",
        blocks.len(),
        blocks.iter().filter(|b| b.prefix).count(),
        blocks.iter().filter(|b| b.keyframe).count()
    );
    let mut per_stream: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut packets = Vec::new();
    let mut voices = Voices::default();
    let mut last_time = 0;
    let mut ordered = true;
    for record in reader.records() {
        let record = record.expect("record");
        ordered &= record.time >= last_time;
        last_time = record.time;
        let key = match record.stream {
            StreamId::Client(kind) => format!("Client({kind})"),
            other => format!("{other:?}"),
        };
        let entry = per_stream.entry(key).or_default();
        entry.0 += 1;
        entry.1 += record.payload.len();
        if record.stream == StreamId::Client(voice::KIND) {
            voices.add(record.time, &record.payload);
        }
        if record.stream == StreamId::Packet {
            packets.push(record.payload);
        }
    }
    for (stream, (count, bytes)) in &per_stream {
        println!("  {stream}: {count} records, {bytes} bytes");
    }
    voices.print();
    println!(
        "times non-decreasing: {ordered}; last record at {:.3} s",
        last_time as f64 / 1e6
    );
    if let Some(capture) = args.get(1) {
        let expected = clientbound_play(capture);
        let same =
            packets.len() == expected.len() && packets.iter().zip(&expected).all(|(a, b)| a == b);
        let first_difference = packets.iter().zip(&expected).position(|(a, b)| a != b);
        println!(
            "against {capture}: {} packets recorded, {} applied from the capture; identical \
             byte for byte: {same} (first difference: {first_difference:?})",
            packets.len(),
            expected.len()
        );
        if !same {
            std::process::exit(1);
        }
    }
}
