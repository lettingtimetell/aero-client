//! Clips that start from a state, end to end through the container. The builder here is a
//! stand-in for the client's (it keeps every record before the window as the state); what is
//! checked is what the container makes of what a builder returns.

use std::time::Duration;

use mc_replay::{
    cut_file_with, ClipStart, Reader, Record, RecordRef, RecordSource, ReplayError, ReplayKind,
    ReplayMeta, ReplayTime, SnapshotBuilder, StreamId, Writer, WriterOptions, STATE_FALLBACK,
    STATE_TAG,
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

/// Keeps every record up to the window's start as the state (marked, so the test can tell),
/// and the clip's own records from the first one after it. The lead is the last `Client(3)`
/// record before the start, at its own time.
#[derive(Default)]
struct KeepBefore {
    /// What it saw: the source's times, to check they are the buffer's from its world reset.
    first_time: Option<ReplayTime>,
}

impl SnapshotBuilder for KeepBefore {
    fn build(
        &mut self,
        source: &mut dyn RecordSource,
        window: (ReplayTime, ReplayTime),
        base_at_most: ReplayTime,
    ) -> Result<ClipStart, String> {
        let mut state = Vec::new();
        let mut lead = None;
        let mut keep_from = None;
        source
            .scan(0, &mut |index, record: RecordRef<'_>| {
                self.first_time.get_or_insert(record.time);
                if record.time > window.0 {
                    keep_from = Some(index);
                    return false;
                }
                if record.stream == StreamId::Client(3) {
                    lead = Some(record.to_record());
                }
                let mut payload = b"state=".to_vec();
                payload.extend_from_slice(record.payload);
                state.push(Record {
                    time: 0,
                    stream: record.stream,
                    payload,
                });
                true
            })
            .map_err(|error| error.to_string())?;
        let base = lead
            .as_ref()
            .map_or(window.0, |record| record.time)
            .min(base_at_most);
        Ok(ClipStart {
            state,
            keep_from: keep_from.unwrap_or(usize::MAX),
            lead: lead.into_iter().collect(),
            base,
        })
    }
}

/// Refuses, or panics.
struct Refuses(bool);

impl SnapshotBuilder for Refuses {
    fn build(
        &mut self,
        _source: &mut dyn RecordSource,
        _window: (ReplayTime, ReplayTime),
        _base_at_most: ReplayTime,
    ) -> Result<ClipStart, String> {
        if self.0 {
            panic!("the builder broke");
        }
        Err("nothing to start from".into())
    }
}

/// A session buffer at 5 s into the session: a world reset, then 30 s of packets (one every
/// 100 ms) with a frame record every 500 ms.
fn buffer() -> (Writer, Vec<Record>) {
    let mut buffer = Writer::memory(small_blocks(), 64 << 20);
    let mut world = Vec::new();
    buffer.keyframe();
    for i in 0..300u64 {
        let time = 5_000_000 + i * 100_000;
        let packet = Record {
            time,
            stream: StreamId::Packet,
            payload: vec![(i % 251) as u8; 40],
        };
        buffer.push(packet.time, packet.stream, &packet.payload);
        world.push(packet);
        if i % 5 == 4 {
            let frame = Record {
                time,
                stream: StreamId::Client(3),
                payload: format!("frame {i}").into_bytes(),
            };
            buffer.push(frame.time, frame.stream, &frame.payload);
            world.push(frame);
        }
    }
    (buffer, world)
}

/// From the session buffer: the file holds the builder's state as prefix blocks at time 0, its
/// lead, then exactly the buffer's records from where it said, timed from the clip's 0; the
/// window, length, clock offset, markers and world resets follow the clip's 0; audio kept
/// outside the buffer is merged in by time, from its own start on.
#[test]
fn a_state_clip_holds_the_state_then_only_its_own_records() {
    let dir = tempfile::tempdir().unwrap();
    let (mut writer, world) = buffer();
    let prefix = vec![Record {
        time: 0,
        stream: StreamId::Packet,
        payload: b"\x01join".to_vec(),
    }];
    // The clip key at 30 s of session time keeps 20-30 s (15-25 s from the world reset).
    let window = (20_000_000, 30_000_000);
    let mut clip_meta = meta("clip");
    clip_meta.world_resets = vec![5_000_000];
    clip_meta.markers = vec![
        mc_replay::Marker {
            time: 10_000_000,
            label: "before".into(),
        },
        mc_replay::Marker {
            time: 25_000_000,
            label: "inside".into(),
        },
    ];
    // Microphone records from 19.99 s, each 20 ms long (their lead says so).
    let mic: Vec<Record> = (0..300u64)
        .map(|i| {
            let mut payload = 20_000u32.to_le_bytes().to_vec();
            payload.push((i % 256) as u8);
            Record {
                time: 20_010_000 + i * 20_000,
                stream: StreamId::Mic,
                payload,
            }
        })
        .collect();
    let path = dir.path().join("clips").join("state.aeroreplay");
    let finished = writer
        .save_clip_with(
            &path,
            clip_meta,
            prefix.clone(),
            window,
            mic.clone(),
            Box::new(KeepBefore::default()),
        )
        .wait(Duration::from_secs(10))
        .expect("the clip");

    // The clip's 0 is the last frame record at or before the start (14.9 s from the reset),
    // or where the first microphone record's sound began (14.99 s) if that were earlier.
    let base = 14_900_000u64;
    let meta = &finished.meta;
    assert_eq!(
        meta.kind,
        ReplayKind::Clip {
            start: 15_000_000 - base,
            end: 25_000_000 - base
        }
    );
    assert_eq!(meta.clock_base, base, "the recording's clock reads on");
    assert_eq!(meta.world_resets, vec![0]);
    assert_eq!(meta.markers.len(), 1, "{:?}", meta.markers);
    assert_eq!(meta.markers[0].time, 25_000_000 - 5_000_000 - base);
    assert_eq!(meta.tags.get(STATE_TAG).map(String::as_str), Some("1"));

    let reader = Reader::open(&path).expect("opens");
    let blocks = reader.blocks();
    assert!(blocks[0].prefix, "the state comes first");
    let state_records: usize = blocks
        .iter()
        .take_while(|block| block.prefix)
        .map(|block| block.records as usize)
        .sum();
    let records: Vec<Record> = reader.records().map(|r| r.expect("record")).collect();
    let (state, own) = records.split_at(state_records);
    assert_eq!(
        state[0].payload, b"state=\x01join",
        "the prefix went to the builder first"
    );
    assert!(state
        .iter()
        .all(|r| r.time == 0 && r.payload.starts_with(b"state=")));
    assert_eq!(
        state.len(),
        1 + world.iter().filter(|r| r.time <= 20_000_000).count()
    );
    // The lead, then the buffer's records after the start, each at its time from the clip's 0,
    // with the microphone merged in.
    assert_eq!(own[0].stream, StreamId::Client(3));
    assert_eq!(own[0].time, 0, "the lead is the clip's 0");
    let packets: Vec<(u64, Vec<u8>)> = own
        .iter()
        .filter(|r| r.stream != StreamId::Mic)
        .skip(1)
        .map(|r| (r.time, r.payload.clone()))
        .collect();
    // ...up to a second past the window's end.
    let expected: Vec<(u64, Vec<u8>)> = world
        .iter()
        .filter(|r| r.time > 20_000_000 && r.time <= 31_000_000)
        .map(|r| (r.time - 5_000_000 - base, r.payload.clone()))
        .collect();
    assert_eq!(packets, expected, "only the clip's own records, in order");
    let mics: Vec<(u64, Vec<u8>)> = own
        .iter()
        .filter(|r| r.stream == StreamId::Mic)
        .map(|r| (r.time, r.payload.clone()))
        .collect();
    let expected_mics: Vec<(u64, Vec<u8>)> = mic
        .iter()
        .map(|r| (r.time - 5_000_000 - base, r.payload.clone()))
        .collect();
    assert_eq!(mics, expected_mics);
    assert!(own.windows(2).all(|w| w[0].time <= w[1].time), "time order");
    assert_eq!(meta.duration, 31_000_000 - 5_000_000 - base);
}

/// A builder that finds no start, or one that panics (contained: not the game's crash), costs
/// the clip its state, not the moment: the clip is saved the older way, from the same buffer
/// (the world's whole history, the window marked in it), and its tag says so. The buffer goes
/// on.
#[test]
fn a_builder_that_fails_or_panics_leaves_the_clip_with_the_whole_world() {
    let dir = tempfile::tempdir().unwrap();
    let (mut writer, world) = buffer();
    for (name, panics) in [("refused", false), ("panicked", true)] {
        let path = dir.path().join(format!("{name}.aeroreplay"));
        let mut asked = meta(name);
        asked.tags.insert(STATE_TAG.to_owned(), "1".to_owned());
        let result = writer
            .save_clip_with(
                &path,
                asked,
                Vec::new(),
                (20_000_000, 30_000_000),
                Vec::new(),
                Box::new(Refuses(panics)),
            )
            .wait(Duration::from_secs(10));
        let finished = result.unwrap_or_else(|error| panic!("a clip for {name}: {error}"));
        assert_eq!(finished.path, path);
        let reader = Reader::open(&path).expect("the clip opens");
        let meta = reader.meta();
        assert_eq!(
            meta.tags.get(STATE_TAG).map(String::as_str),
            Some(STATE_FALLBACK),
            "{name}: it says it holds the whole world"
        );
        // The buffer's world reset is the clip's 0.
        assert_eq!(meta.window(), (15_000_000, 25_000_000), "{name}");
        assert_eq!(meta.clock_base, 0, "{name}");
        let records: Vec<(u64, Vec<u8>)> = reader
            .records()
            .map(|record| record.expect("a record"))
            .map(|record| (record.time, record.payload))
            .collect();
        let expected: Vec<(u64, Vec<u8>)> = world
            .iter()
            .map(|record| (record.time - 5_000_000, record.payload.clone()))
            .collect();
        assert_eq!(records, expected, "{name}: every record the buffer held");
    }
    writer.push(40_000_000, StreamId::Packet, b"later");
    assert!(!writer.failed(), "the buffer goes on");
}

/// From a finished recording: the same, with the recording's own clock (no world reset to
/// time from) and its clock offset added to the clip's.
#[test]
fn a_file_cut_with_a_builder_starts_from_its_state() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("full.aeroreplay");
    let mut writer = Writer::create(&source, &meta("full"), small_blocks()).expect("create");
    let mut world = Vec::new();
    for i in 0..200u64 {
        let record = Record {
            time: i * 100_000,
            stream: if i % 4 == 0 {
                StreamId::Client(3)
            } else {
                StreamId::Packet
            },
            payload: vec![(i % 251) as u8; 30],
        };
        writer.push(record.time, record.stream, &record.payload);
        world.push(record);
    }
    let mut full_meta = meta("full");
    full_meta.duration = 19_900_000;
    full_meta.clock_base = 1_000;
    writer
        .finish(full_meta)
        .wait(Duration::from_secs(10))
        .expect("finished");
    let reader = Reader::open(&source).expect("opens");
    let out = dir.path().join("cut.aeroreplay");
    let mut builder = KeepBefore::default();
    let cut =
        cut_file_with(&reader, (10_050_000, 15_000_000), &out, &mut builder).expect("the cut");
    assert_eq!(builder.first_time, Some(0));
    // The last frame record at or before 10.05 s is the one at 10.0 s.
    assert_eq!(cut.base_time, 10_000_000);
    assert_eq!(cut.state_records, 101);
    assert_eq!(
        cut.finished.meta.kind,
        ReplayKind::Clip {
            start: 50_000,
            end: 5_000_000
        }
    );
    assert_eq!(cut.finished.meta.clock_base, 1_000 + 10_000_000);
    let clip = Reader::open(&out).expect("opens");
    let records: Vec<Record> = clip.records().map(|r| r.expect("record")).collect();
    let own: Vec<(u64, Vec<u8>)> = records[cut.state_records + 1..]
        .iter()
        .map(|r| (r.time, r.payload.clone()))
        .collect();
    let expected: Vec<(u64, Vec<u8>)> = world
        .iter()
        .filter(|r| r.time > 10_050_000 && r.time <= 16_000_000)
        .map(|r| (r.time - 10_000_000, r.payload.clone()))
        .collect();
    assert_eq!(
        own, expected,
        "its own records, up to a second past its end"
    );
}

/// The error a cut reports when its builder refuses.
#[test]
fn a_file_cut_reports_a_builder_that_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("full.aeroreplay");
    let mut writer = Writer::create(&source, &meta("full"), small_blocks()).expect("create");
    writer.push(0, StreamId::Packet, b"\x01join");
    writer
        .finish(meta("full"))
        .wait(Duration::from_secs(10))
        .expect("finished");
    let reader = Reader::open(&source).expect("opens");
    let out = dir.path().join("cut.aeroreplay");
    let error = cut_file_with(&reader, (0, 1), &out, &mut Refuses(false)).expect_err("refused");
    assert!(
        matches!(&error, ReplayError::Corrupt(message) if message == "nothing to start from"),
        "{error}"
    );
    assert!(!out.exists());
}
