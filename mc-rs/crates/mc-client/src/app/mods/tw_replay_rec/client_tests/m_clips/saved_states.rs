//! A full recording's saved states (`tw_replay_play/saved_state.rs`): the
//! SkyWars scene, recorded by the real recorder as for the clip tests ([`super::record_scene`]),
//! then:
//!
//! 1. **The recorder writes them:** the recording (about 80 s) holds a saved state, cut right
//!    after a tick record at least one interval in.
//! 2. **Copies:** the recording rewritten with a state every 5 s, and without any; both hold
//!    exactly the recording's other records, in order.
//! 3. **A jump shows what playing there shows:** at targets after a state, a viewer's seek
//!    starts from the state, and the viewer shows what an exact seek (from the first record)
//!    shows there: the digest of [`super::seen`] (every block and biome of every loaded column,
//!    the mobs and players with equipment and metadata, the player, inventory, effects, hotbar,
//!    titles, chat, tab list, scoreboard, the world's clock, weather and border), and every mob
//!    and player that finished gliding drawn exactly where the exact world draws it (one still
//!    gliding glides from where the state put it: how far apart is printed; see
//!    [`super::assert_same`]).
//! 4. **Containment:** after the jump no checkpoint is taken, and an exact seek
//!    (`replay_render_at`, what exports use) starts again from an exact point and shows exactly
//!    what a fresh viewer shows.
//! 5. **Files without states and clips** seek exactly as before; a clip cut from a file with
//!    states never starts from one.
//! 6. **A damaged state** is passed over for the one before it.
//!
//! Needs the vanilla jar (`MC_JARS_DIR`) and the SkyWars capture (in the tree, or
//! `MC_SKYWARS_CAPTURE`); no GPU, no network.
//!
//! [`jumps_in_a_long_recording_show_what_playing_there_shows`] (ignored) does part 3 at many
//! targets of any long full recording.

use std::path::Path;

use mc_replay::{Library, Reader, Record, ReplayKind, ReplayTime, StreamId};

use super::super::super::super::tw_replay_play::codec::KIND_TICK;
use super::super::super::super::tw_replay_play::saved_state::{
    decode_cut, DEFAULT_INTERVAL, KIND_SAVED,
};
use super::{assert_same, quiet_client, record_scene, seen, seen_at, Client, Start};

/// The copy the jumps are tested on has a state every 5 s.
const COPY_INTERVAL: ReplayTime = 5_000_000;
/// Where the viewer seeks (µs): each a little after a state of the copy, and more than the jump
/// margin (a minute) past the replay's start, so the seek starts from the state.
const TARGETS: [ReplayTime; 3] = [66_350_000, 71_950_000, 76_650_000];

fn records_of(path: &Path) -> Vec<Record> {
    let reader = Reader::open(path).expect("the replay opens");
    reader
        .records()
        .map(|record| record.expect("a record"))
        .collect()
}

fn without_states(records: &[Record]) -> Vec<Record> {
    records
        .iter()
        .filter(|record| record.stream != StreamId::Client(KIND_SAVED))
        .cloned()
        .collect()
}

/// The first place two record lists differ, if they do.
fn first_mismatch(a: &[Record], b: &[Record]) -> Option<String> {
    if let Some(index) = a.iter().zip(b).position(|(x, y)| x != y) {
        return Some(format!(
            "record {index}: {:?} at {} against {:?} at {}",
            a[index].stream, a[index].time, b[index].stream, b[index].time
        ));
    }
    (a.len() != b.len()).then(|| format!("{} records against {}", a.len(), b.len()))
}

/// A viewer of `path` that opened it, let the opening finish, then sought to `time` as the
/// timeline does (finished at once).
fn viewer_after_seek(path: &Path, time: ReplayTime) -> (Client, tempfile::TempDir) {
    let Some((mut viewer, dir)) = quiet_client() else {
        panic!("the vanilla jar went missing");
    };
    viewer.replay_open(path).expect("the replay opens");
    viewer.replay_finish_seek();
    viewer.replay_seek(time);
    viewer.replay_finish_seek();
    (viewer, dir)
}

fn seconds(time: ReplayTime) -> String {
    format!("{:.2} s", time as f64 / 1e6)
}

/// The whole proof (see the module docs).
#[test]
fn saved_states_are_written_used_and_kept_from_exact_seeks() {
    let Some(dir) = record_scene() else {
        return;
    };
    let recordings = Library::new(dir.path()).list_dir(false);
    assert_eq!(recordings.len(), 1, "{recordings:?}");
    let recording = recordings[0].path.clone();

    // 1. The recorder writes them.
    let records = records_of(&recording);
    let cuts: Vec<_> = records
        .iter()
        .filter(|record| record.stream == StreamId::Client(KIND_SAVED))
        .map(|record| decode_cut(&record.payload).expect("a state this build reads"))
        .collect();
    assert!(
        !cuts.is_empty(),
        "the recording holds a saved state (the scene lasts {})",
        seconds(records.last().map_or(0, |record| record.time))
    );
    for cut in &cuts {
        let tick = &records[usize::try_from(cut.record).expect("a place")];
        assert_eq!(tick.stream, StreamId::Client(KIND_TICK), "{cut:?}");
        assert_eq!(tick.time, cut.time, "{cut:?}");
        assert!(cut.time >= DEFAULT_INTERVAL, "{cut:?}");
    }
    let (viewer, _viewer_dir) = viewer_after_seek(&recording, 0);
    let live = viewer.replay_saved_state_stats().expect("open");
    assert_eq!(live.states, cuts.len(), "every state is one a seek can use");
    drop(viewer);

    // 2. Copies: a state every 5 s, and none.
    let copy = dir.path().join("with-states.aeroreplay");
    let plain = dir.path().join("without-states.aeroreplay");
    let written = Client::replay_rewrite_saved_states(&recording, &copy, Some(COPY_INTERVAL))
        .expect("the copy with states");
    let none =
        Client::replay_rewrite_saved_states(&recording, &plain, None).expect("the plain copy");
    println!("with states: {written:?}\nwithout: {none:?}");
    assert_eq!(none.states, 0);
    assert!(written.states >= 12, "{written:?}");
    let plain_records = records_of(&plain);
    let copy_records = records_of(&copy);
    assert_eq!(
        first_mismatch(&plain_records, &without_states(&records)),
        None,
        "the plain copy is the recording without its states"
    );
    assert_eq!(
        first_mismatch(&without_states(&copy_records), &plain_records),
        None,
        "the copy is the recording with other states"
    );

    // 3. A jump shows what playing there shows.
    for target in TARGETS {
        let what = format!("a jump to {}", seconds(target));
        let (viewer, _viewer_dir) = viewer_after_seek(&copy, target);
        let stats = viewer.replay_saved_state_stats().expect("open");
        assert_eq!(stats.states as u64, written.states, "{what}");
        assert_eq!(stats.jumps, 1, "{what}: it started from a state: {stats:?}");
        assert!(stats.approximate, "{what}");
        assert_eq!(viewer.replay_time(), target, "{what}");
        println!("{what}: the state took {:.1} ms", stats.jump_ms_last);
        assert_same(
            &seen_at(&copy, Some(target)),
            &seen(&viewer),
            Start::Jump,
            &what,
        );
    }

    // 4. Containment: nothing exact comes from the approximate world.
    let (mut viewer, _viewer_dir) = viewer_after_seek(&copy, TARGETS[0]);
    let taken = viewer.replay_checkpoint_stats().expect("open").taken;
    viewer.replay_seek(TARGETS[1]);
    viewer.replay_finish_seek();
    let stats = viewer.replay_saved_state_stats().expect("open");
    assert_eq!(
        stats.jumps, 1,
        "6 s on, the seek goes on from the world as it is"
    );
    assert!(stats.approximate, "still the state's world");
    assert_eq!(
        viewer.replay_checkpoint_stats().expect("open").taken,
        taken,
        "no checkpoint from an approximate world"
    );
    let before = viewer.replay_stats().expect("open").rebuilds;
    let restored = viewer.replay_checkpoint_stats().expect("open").restored;
    viewer.replay_render_at(TARGETS[1]);
    let stats = viewer.replay_saved_state_stats().expect("open");
    assert!(!stats.approximate, "an exact seek leaves an exact world");
    assert_eq!(stats.jumps, 1, "an exact seek never starts from a state");
    assert!(
        viewer.replay_stats().expect("open").rebuilds > before
            || viewer.replay_checkpoint_stats().expect("open").restored > restored,
        "it started again from the first record or a checkpoint"
    );
    assert!(
        viewer.replay_checkpoint_stats().expect("open").taken > taken,
        "the same stretch played exactly takes checkpoints"
    );
    assert_same(
        &seen_at(&copy, Some(TARGETS[1])),
        &seen(&viewer),
        Start::History,
        "an exact seek after a jump",
    );
    drop(viewer);

    // 5. Files without states seek as before; a clip never starts from one.
    let (viewer, _viewer_dir) = viewer_after_seek(&plain, TARGETS[2]);
    let stats = viewer.replay_saved_state_stats().expect("open");
    assert_eq!((stats.states, stats.jumps), (0, 0), "{stats:?}");
    assert!(!stats.approximate);
    assert_same(
        &seen_at(&plain, Some(TARGETS[2])),
        &seen(&viewer),
        Start::History,
        "a file without states",
    );
    drop(viewer);
    let clip = dir.path().join("clip-of-the-copy.aeroreplay");
    let source = Reader::open(&copy).expect("the copy opens");
    mc_replay::cut_file(&source, (40_000_000, 76_000_000), &clip, |_| true).expect("the clip");
    assert!(
        records_of(&clip)
            .iter()
            .any(|record| record.stream == StreamId::Client(KIND_SAVED)),
        "the clip carries the copy's states"
    );
    let Some((mut viewer, _viewer_dir)) = quiet_client() else {
        panic!("the vanilla jar went missing");
    };
    viewer.replay_open(&clip).expect("the clip opens");
    assert!(matches!(
        viewer.replay_meta().expect("open").kind,
        ReplayKind::Clip { .. }
    ));
    viewer.replay_finish_seek();
    viewer.replay_seek(viewer.replay_view_range().1);
    viewer.replay_finish_seek();
    let stats = viewer.replay_saved_state_stats().expect("open");
    assert_eq!((stats.states, stats.jumps), (0, 0), "a clip: {stats:?}");
    drop(viewer);

    // 6. A damaged state is passed over for the one before it.
    let meta = Reader::open(&copy).expect("the copy opens").meta().clone();
    let mut damaged = copy_records;
    let last = damaged
        .iter()
        .rposition(|record| record.stream == StreamId::Client(KIND_SAVED))
        .expect("a state");
    let cut = decode_cut(&damaged[last].payload).expect("a state");
    let len = damaged[last].payload.len();
    damaged[last].payload.truncate(len - 3);
    let target = cut.time + 1_000_000;
    let Some((mut viewer, _viewer_dir)) = quiet_client() else {
        panic!("the vanilla jar went missing");
    };
    viewer
        .replay_open_records(meta, damaged)
        .expect("the replay opens");
    viewer.replay_finish_seek();
    viewer.replay_seek(target);
    viewer.replay_finish_seek();
    let stats = viewer.replay_saved_state_stats().expect("open");
    assert_eq!(stats.damaged, 1, "{stats:?}");
    assert_eq!(stats.jumps, 1, "the state before it: {stats:?}");
    assert_same(
        &seen_at(&copy, Some(target)),
        &seen(&viewer),
        Start::Jump,
        "past a damaged state",
    );
}

/// Part 3 at many targets of a long full recording, named by `MC_REPLAY_STATES_DIFF`: a copy of
/// it with a state every `MC_REPLAY_STATES_DIFF_INTERVAL` seconds (60 when unset), and, at each
/// state and 1 s, a third and five sixths of an interval after it, a viewer that jumps there
/// (from the start, every time; one whose state is within the jump margin of the start seeks
/// exactly, and is compared as such) against one that played there from the first record. Every
/// target is compared; those that differ are listed at the end. Takes minutes: run it in an
/// optimised build (`--profile perf-ab`).
#[test]
#[ignore = "needs a long recording: MC_REPLAY_STATES_DIFF=<path>"]
fn jumps_in_a_long_recording_show_what_playing_there_shows() {
    let Ok(source) = std::env::var("MC_REPLAY_STATES_DIFF") else {
        println!("MC_REPLAY_STATES_DIFF names no recording");
        return;
    };
    let interval = std::env::var("MC_REPLAY_STATES_DIFF_INTERVAL")
        .ok()
        .and_then(|seconds| seconds.parse::<u64>().ok())
        .unwrap_or(60)
        * 1_000_000;
    let dir = tempfile::tempdir().expect("a temporary folder");
    let copy = dir.path().join("with-states.aeroreplay");
    let written = Client::replay_rewrite_saved_states(Path::new(&source), &copy, Some(interval))
        .expect("the copy with states");
    println!("{written:?}");
    let reader = Reader::open(&copy).expect("the copy opens");
    let mut cuts = Vec::new();
    let mut end = 0;
    for record in reader.records() {
        let record = record.expect("a record");
        end = end.max(record.time);
        if record.stream == StreamId::Client(KIND_SAVED) {
            cuts.push(
                decode_cut(&record.payload)
                    .expect("a state this build reads")
                    .time,
            );
        }
    }
    drop(reader);
    let mut targets: Vec<ReplayTime> = cuts
        .iter()
        .flat_map(|cut| [0, 1_000_000, interval / 3, interval * 5 / 6].map(|after| cut + after))
        .filter(|target| *target < end)
        .collect();
    targets.sort_unstable();
    targets.dedup();
    println!(
        "{} states, {} targets, the recording ends at {}",
        cuts.len(),
        targets.len(),
        seconds(end)
    );

    let Some((mut exact, _exact_dir)) = quiet_client() else {
        panic!("the vanilla jar went missing");
    };
    exact.replay_open(&copy).expect("the copy opens");
    let Some((mut jumper, _jumper_dir)) = quiet_client() else {
        panic!("the vanilla jar went missing");
    };
    jumper.replay_open(&copy).expect("the copy opens");
    jumper.replay_finish_seek();
    let start = jumper.replay_view_range().0;
    let mut failed = Vec::new();
    let mut jump_ms = Vec::new();
    let mut exact_seeks = 0;
    for target in targets {
        exact.replay_render_at(target);
        assert_eq!(exact.replay_time(), target, "the exact seek to {target}");
        let before = jumper.replay_saved_state_stats().expect("open").jumps;
        jumper.replay_seek(start);
        jumper.replay_finish_seek();
        jumper.replay_seek(target);
        jumper.replay_finish_seek();
        assert_eq!(
            jumper.replay_time(),
            target,
            "the viewer's seek to {target}"
        );
        let stats = jumper.replay_saved_state_stats().expect("open");
        // A state within the jump margin of the start: the seek stays exact.
        let (start_rule, what) = if stats.jumps > before {
            jump_ms.push(stats.jump_ms_last);
            (Start::Jump, format!("a jump to {}", seconds(target)))
        } else {
            exact_seeks += 1;
            (Start::History, format!("a seek to {}", seconds(target)))
        };
        let (left, right) = (seen(&exact), seen(&jumper));
        let same = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_same(&left, &right, start_rule, &what);
        }));
        if same.is_err() {
            failed.push(what);
        }
    }
    jump_ms.sort_by(f64::total_cmp);
    println!(
        "jumps: {} ({exact_seeks} seeks near the start stayed exact), the state took {:.1} ms \
         at the median, {:.1} ms at most",
        jump_ms.len(),
        jump_ms.get(jump_ms.len() / 2).copied().unwrap_or(0.0),
        jump_ms.last().copied().unwrap_or(0.0)
    );
    assert!(!jump_ms.is_empty(), "no seek started from a state");
    assert!(failed.is_empty(), "{} differ: {failed:?}", failed.len());
}
