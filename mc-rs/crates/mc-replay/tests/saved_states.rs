//! Saved states, end to end through the container: the saver sees every record the file holds,
//! numbered as a reader numbers them (its own states included), its states land in the file,
//! and a saver that panics stops only the states.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mc_replay::{
    Reader, Record, RecordRef, RecordStore, ReplayMeta, ReplayTime, StateSaver, StreamId, Writer,
    WriterOptions,
};

/// Small blocks, so a few hundred records make many blocks.
fn small_blocks() -> WriterOptions {
    WriterOptions {
        level: 3,
        block_bytes: 4096,
        block_interval: Duration::from_secs(3600),
        sync_interval: None,
    }
}

fn meta(title: &str) -> ReplayMeta {
    ReplayMeta {
        title: title.to_owned(),
        started_unix_ms: 1_700_000_000_000,
        ..ReplayMeta::default()
    }
}

/// What a saver saw: `(ordinal, record)`.
type Seen = Arc<Mutex<Vec<(u64, Record)>>>;

/// The state kind the test saver writes.
const STATE: StreamId = StreamId::Client(9);
/// The "tick" kind it cuts states after.
const TICK: StreamId = StreamId::Client(2);

/// Writes down every record, and returns a state after every `every`th tick record: its payload
/// names the tick's ordinal.
struct Notes {
    seen: Seen,
    every: u64,
    ticks: u64,
    panic_at: Option<u64>,
}

impl StateSaver for Notes {
    fn record(&mut self, ordinal: u64, record: RecordRef<'_>) -> Option<(StreamId, Vec<u8>)> {
        assert!(Some(ordinal) != self.panic_at, "the test saver's own panic");
        self.seen
            .lock()
            .expect("seen")
            .push((ordinal, record.to_record()));
        if record.stream != TICK {
            return None;
        }
        self.ticks += 1;
        (self.ticks.is_multiple_of(self.every))
            .then(|| (STATE, format!("state after {ordinal}").into_bytes()))
    }
}

fn notes(every: u64, panic_at: Option<u64>) -> (Box<Notes>, Seen) {
    let seen = Seen::default();
    let saver = Notes {
        seen: Arc::clone(&seen),
        every,
        ticks: 0,
        panic_at,
    };
    (Box::new(saver), seen)
}

/// Record `i`: a tick every fourth, packets otherwise, of varied sizes.
fn record(i: u64) -> (ReplayTime, StreamId, Vec<u8>) {
    let time = 1_000 + i * 12_500;
    if i % 4 == 3 {
        (time, TICK, i.to_le_bytes().to_vec())
    } else {
        let len = 10 + (i as usize * 37) % 300;
        (time, StreamId::Packet, vec![(i % 251) as u8; len])
    }
}

/// Seal and append until nothing moves for 100 ms: the saver has seen every record stored (its
/// own states too) and returned nothing more.
fn settle(writer: &mut Writer, seen: &Seen) {
    let until = Instant::now() + Duration::from_secs(10);
    let mut last = (usize::MAX, u64::MAX);
    let mut quiet = 0;
    while Instant::now() < until {
        writer.flush();
        writer.tick(Instant::now());
        let now = (seen.lock().expect("seen").len(), writer.stats().records);
        if now == last {
            quiet += 1;
            if quiet >= 20 {
                return;
            }
        } else {
            (last, quiet) = (now, 0);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the saver never caught up");
}

/// The records the saver saw are the file's, in its order, numbered from 0.
fn assert_seen_is_the_file(seen: &Seen, store: &RecordStore) {
    let seen = seen.lock().expect("seen");
    assert_eq!(
        seen.len(),
        store.len(),
        "every record reached the saver once"
    );
    for (index, (ordinal, record)) in seen.iter().enumerate() {
        assert_eq!(*ordinal, index as u64, "numbered in file order");
        let held = store.get(index).expect("in the file");
        assert_eq!(
            (held.time, held.stream, held.payload),
            (record.time, record.stream, record.payload.as_slice()),
            "record {index}"
        );
    }
}

/// The states in the file, each after the tick it was cut at.
fn assert_states_follow_their_ticks(store: &RecordStore) -> usize {
    let mut states = 0;
    for index in 0..store.len() {
        let record = store.get(index).expect("record");
        if record.stream != STATE {
            continue;
        }
        states += 1;
        let text = std::str::from_utf8(record.payload).expect("utf-8");
        let cut: usize = text
            .strip_prefix("state after ")
            .and_then(|n| n.parse().ok())
            .expect("a state names its tick");
        assert!(cut < index, "a state comes after its tick");
        assert_eq!(store.get(cut).expect("the tick").stream, TICK);
    }
    states
}

#[test]
fn the_saver_sees_every_record_numbered_as_the_file_holds_them() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("states.aeroreplay");
    let (saver, seen) = notes(10, None);
    let mut writer =
        Writer::create_with_states(&path, &meta("states"), small_blocks(), None, saver)
            .expect("writer");
    for i in 0..2_000 {
        let (time, stream, payload) = record(i);
        writer.push(time, stream, &payload);
        writer.tick(Instant::now());
        if i % 97 == 0 {
            writer.flush();
        }
    }
    settle(&mut writer, &seen);
    let states = writer.stats().states;
    writer
        .finish(meta("states"))
        .wait(Duration::from_secs(10))
        .expect("finished");

    let reader = Reader::open(&path).expect("open");
    let store = RecordStore::read_all(&reader).expect("records");
    assert_eq!(store.len() as u64, 2_000 + states);
    assert_seen_is_the_file(&seen, &store);
    let in_file = assert_states_follow_their_ticks(&store);
    assert_eq!(in_file as u64, states);
    // 500 ticks, a state every 10th.
    assert_eq!(states, 50, "every state the saver returned is in the file");
}

#[test]
fn a_recording_started_mid_world_numbers_its_prelude_too() {
    let dir = tempfile::tempdir().expect("tempdir");
    // The session buffer, with a world reset partway (what came before it is not kept).
    let mut buffer = Writer::memory(small_blocks(), 64 << 20);
    for i in 0..300 {
        let (time, stream, payload) = record(i);
        if i == 100 {
            buffer.keyframe();
        }
        buffer.push(time, stream, &payload);
    }
    let snapshot = buffer.snapshot();
    let prefix = vec![
        Record {
            time: 7,
            stream: StreamId::Packet,
            payload: b"sticky one".to_vec(),
        },
        Record {
            time: 9,
            stream: StreamId::Packet,
            payload: b"sticky two".to_vec(),
        },
    ];
    let path = dir.path().join("mid.aeroreplay");
    let (saver, seen) = notes(5, None);
    let mut writer = Writer::create_with_states(
        &path,
        &meta("mid"),
        small_blocks(),
        Some((prefix, snapshot)),
        saver,
    )
    .expect("writer");
    // The recording's own records go on in the buffer's clock, from its first block's time.
    let base = record(100).0;
    for i in 300..600 {
        let (time, stream, payload) = record(i);
        writer.push(time - base, stream, &payload);
        writer.tick(Instant::now());
    }
    settle(&mut writer, &seen);
    writer
        .finish(meta("mid"))
        .wait(Duration::from_secs(10))
        .expect("finished");

    let reader = Reader::open(&path).expect("open");
    let store = RecordStore::read_all(&reader).expect("records");
    let first = store.get(0).expect("the prefix");
    assert_eq!((first.time, first.payload), (0, b"sticky one".as_slice()));
    assert_eq!(store.get(2).expect("the buffer").time, 0, "retimed to 0");
    assert_seen_is_the_file(&seen, &store);
    assert!(assert_states_follow_their_ticks(&store) > 0);
}

#[test]
fn a_saver_that_panics_stops_the_states_and_not_the_recording() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("panic.aeroreplay");
    let (saver, seen) = notes(2, Some(40));
    let mut writer = Writer::create_with_states(&path, &meta("panic"), small_blocks(), None, saver)
        .expect("writer");
    for i in 0..400 {
        let (time, stream, payload) = record(i);
        writer.push(time, stream, &payload);
        writer.tick(Instant::now());
        if i % 50 == 0 {
            writer.flush();
        }
    }
    // Long enough for the saver to reach record 40 and stop.
    for _ in 0..100 {
        writer.flush();
        writer.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!writer.failed(), "the recording goes on");
    let states = writer.stats().states;
    let finished = writer
        .finish(meta("panic"))
        .wait(Duration::from_secs(10))
        .expect("finished");
    assert!(finished.bytes > 0);

    let reader = Reader::open(&path).expect("open");
    let store = RecordStore::read_all(&reader).expect("records");
    assert_eq!(
        store.len() as u64,
        400 + states,
        "every record pushed is in the file"
    );
    assert_eq!(
        seen.lock().expect("seen").len(),
        40,
        "nothing after the panic"
    );
    // Ticks 3, 7, ... before record 40: a state after every second, until the panic.
    assert_eq!(assert_states_follow_their_ticks(&store) as u64, states);
    assert!(states <= 5);
}

#[test]
fn a_file_without_a_saver_has_no_states() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("plain.aeroreplay");
    let mut writer = Writer::create(&path, &meta("plain"), small_blocks()).expect("writer");
    for i in 0..200 {
        let (time, stream, payload) = record(i);
        writer.push(time, stream, &payload);
        writer.tick(Instant::now());
    }
    assert_eq!(writer.stats().states, 0);
    writer
        .finish(meta("plain"))
        .wait(Duration::from_secs(10))
        .expect("finished");
    let reader = Reader::open(&path).expect("open");
    let store = RecordStore::read_all(&reader).expect("records");
    assert_eq!(store.len(), 200);
    assert_eq!(assert_states_follow_their_ticks(&store), 0);
}
