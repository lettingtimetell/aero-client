//! Which container version a file gets: version 1 for a recording without 60 Hz play, which
//! every build reads, and version 2 once it holds the 60 TPS mode's sub-tick records, which a
//! build without them turns down by name.

use std::path::Path;
use std::time::{Duration, Instant};

use mc_replay::{
    cut_file, read_info, Reader, Record, ReplayError, ReplayMeta, StreamId, Writer, WriterOptions,
    FORMAT_VERSION, FORMAT_VERSION_SUB_TICKS,
};

fn options() -> WriterOptions {
    WriterOptions {
        level: 3,
        block_bytes: 2048,
        block_interval: Duration::from_secs(3600),
        sync_interval: None,
    }
}

fn meta() -> ReplayMeta {
    ReplayMeta {
        title: "versions".to_owned(),
        started_unix_ms: 1_700_000_000_000,
        ..ReplayMeta::default()
    }
}

fn records(count: u64, from: u64) -> Vec<Record> {
    (from..from + count)
        .map(|i| Record {
            time: i * 16_667,
            stream: if i % 3 == 0 {
                StreamId::Packet
            } else {
                StreamId::Client(10)
            },
            payload: (0..(i % 50) as u8)
                .map(|b| b.wrapping_mul(31) ^ i as u8)
                .collect(),
        })
        .collect()
}

/// The container version in a file's header.
fn header_version(path: &Path) -> u16 {
    let bytes = std::fs::read(path).expect("read");
    u16::from_le_bytes([bytes[8], bytes[9]])
}

fn read_all(reader: &Reader) -> Vec<Record> {
    reader
        .records()
        .collect::<Result<Vec<_>, _>>()
        .expect("records")
}

/// Wait (up to 20 s) until `done` holds: the writer works on its own thread.
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_recording_without_sixty_hertz_play_stays_version_1() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plain.aeroreplay");
    let input = records(400, 0);
    let mut writer = Writer::create(&path, &meta(), options()).unwrap();
    for record in &input {
        writer.push(record.time, record.stream, &record.payload);
    }
    writer.finish(meta()).wait(Duration::from_secs(30)).unwrap();
    assert_eq!(header_version(&path), 1);
    let reader = Reader::open(&path).unwrap();
    assert_eq!(reader.meta().format_version, FORMAT_VERSION);
    assert_eq!(read_all(&reader), input);
}

#[test]
fn a_recording_that_reaches_sixty_hertz_is_marked_version_2_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fast.aeroreplay");
    let before = records(300, 0);
    let after = records(300, 300);
    let mut writer = Writer::create(&path, &meta(), options()).unwrap();
    for record in &before {
        writer.push(record.time, record.stream, &record.payload);
    }
    writer.flush();
    wait_until("the first blocks", || writer.stats().blocks > 3);
    assert_eq!(header_version(&path), 1, "plain so far");
    writer.raise_format_version(FORMAT_VERSION_SUB_TICKS);
    for record in &after {
        writer.push(record.time, record.stream, &record.payload);
    }
    writer.flush();
    wait_until("the mark", || header_version(&path) == 2);

    // A crash now leaves a file that says what it holds.
    let crashed = dir.path().join("crashed.aeroreplay");
    wait_until("every block", || {
        std::fs::copy(&path, &crashed).unwrap();
        Reader::open(&crashed).is_ok_and(|reader| read_all(&reader).len() == 600)
    });
    let reader = Reader::open(&crashed).unwrap();
    assert!(reader.recovered());
    assert_eq!(reader.meta().format_version, FORMAT_VERSION_SUB_TICKS);
    assert_eq!(
        read_info(&crashed).unwrap().meta.format_version,
        FORMAT_VERSION_SUB_TICKS
    );

    // Finished, even with final metadata that does not say so, it still does, and every record
    // came through the mark in place.
    writer.finish(meta()).wait(Duration::from_secs(30)).unwrap();
    assert_eq!(header_version(&path), 2);
    let reader = Reader::open(&path).unwrap();
    assert!(!reader.recovered());
    assert_eq!(reader.meta().format_version, FORMAT_VERSION_SUB_TICKS);
    let all: Vec<Record> = before.iter().chain(&after).cloned().collect();
    assert_eq!(read_all(&reader), all);

    // A clip cut from it is version 2 as well.
    let clip = dir.path().join("clip.aeroreplay");
    cut_file(&reader, (2_000_000, 8_000_000), &clip, |_| false).unwrap();
    assert_eq!(header_version(&clip), 2);
    assert_eq!(
        Reader::open(&clip).unwrap().meta().format_version,
        FORMAT_VERSION_SUB_TICKS
    );
}

#[test]
fn a_recording_created_with_sub_ticks_starts_as_version_2() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clip.aeroreplay");
    let mut fast = meta();
    fast.format_version = FORMAT_VERSION_SUB_TICKS;
    let mut writer = Writer::create(&path, &fast, options()).unwrap();
    for record in records(50, 0) {
        writer.push(record.time, record.stream, &record.payload);
    }
    writer.finish(fast).wait(Duration::from_secs(30)).unwrap();
    assert_eq!(header_version(&path), 2);
}

#[test]
fn a_file_newer_than_the_reader_is_turned_down_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("future.aeroreplay");
    let mut writer = Writer::create(&path, &meta(), options()).unwrap();
    for record in records(20, 0) {
        writer.push(record.time, record.stream, &record.payload);
    }
    writer.finish(meta()).wait(Duration::from_secs(30)).unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[8..10].copy_from_slice(&3u16.to_le_bytes());
    std::fs::write(&path, &bytes).unwrap();
    let Err(open) = Reader::open(&path) else {
        panic!("a version 3 file opened");
    };
    let Err(info) = read_info(&path) else {
        panic!("a version 3 file's info read");
    };
    for error in [open, info] {
        assert!(
            matches!(error, ReplayError::UnsupportedVersion(3)),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            "replay container version 3 is newer than this client understands"
        );
    }
}
