//! A frame-time harness for mid-game play. No vanilla equivalent: a measurement aid.
//!
//! `MC_REPLAY_BENCH` watches one replay at real time in the recorded player's own view (the
//! viewer's POV camera: the recorded movement, look and HUD, applied by the ordinary playback
//! code), optionally with scripted mouse flicks added to the recorded look, and labels every
//! frame of a frame trace (`MC_FRAME_TRACE`) so mid-game frames can be told apart from the load,
//! a join or a teleport. Read once; unset, every hook is one cached load.
//!
//! `key=value` pairs separated by `;`:
//!
//! | key | meaning | default |
//! |---|---|---|
//! | `file` | the replay (`.aeroreplay`) | required |
//! | `start` | where the measured window starts, seconds into the replay's visible part | 0 |
//! | `seconds` | the measured window's length | 60 |
//! | `warm` | seconds played at real time before `start` (the seek lands there) | 15 |
//! | `exclude` | seconds after a join, a respawn or a teleport whose frames are excluded | 10 |
//! | `teleport` | blocks a position correction must move the player to count as a teleport | 16 |
//! | `flicks` | a seed: scripted flicks added to the recorded look (absent: none) | none |
//! | `spins` | a seed: scripted spins added to the recorded look instead (see below) | none |
//! | `flick_every` | mean seconds between two flicks, or between the end of one spin and the next | 1.6 |
//! | `out` | a CSV with one row per traced frame, and `<out>.events.csv` | none |
//! | `exit` | `1`: quit once the window is done | 0 |
//! | `spans` | with `MC_PROFILE` on: every profiled scope's self time in each window frame whose game-thread work took at least this many ms, into `<out>.spans.csv` (diagnostic: it copies the profiler's totals every frame) | none |
//!
//! The trace's `phase` column then reads: `bench_load` before the warm-up, `bench_warm` during
//! it, `bench_mid` in the window, `bench_flick` in the window while a flick is under way,
//! `bench_excl` in the window within `exclude` seconds of an excluding event, `bench_done` after
//! the window.
//!
//! `spins` turns the camera hard instead, each move ending where it started, one kind after the
//! other, each labelled while it runs: `bench_spin360` (one or two whole turns one way at 1-4
//! turns a second, then back as fast), `bench_swing180` (four or six 180-degree swings, out and
//! back, 150 ms each), `bench_snap90` (four 90-degree snaps of 50 ms one way, then four back,
//! each held 100-200 ms), `bench_vflip` (straight up to straight down and back, two to four
//! times, 200 ms each way), `bench_sky` and `bench_ground` (straight up or down, one turn at two
//! turns a second and back). The CSV's `frame_index` is the trace's, and each row also has the game thread's
//! work in the frame (wall µs and CPU cycles from the frame's start to the end of its render):
//! on a machine other programs keep busy, the cycles say how much work a slow frame was.
//!
//! What differs from live play, on purpose or not:
//!
//! * Replay checkpoints are off (they copy the world every few seconds of replay time while a
//!   replay plays; live play never does).
//! * Packets are decoded on the game thread (live: on the network thread). Run with
//!   `MC_W21_MW_REPLAY_IN_FILE=0` so large packets are not read back from the file's compressed
//!   blocks on the game thread either.
//! * The replay recorder is idle while a replay plays (live play with Replay on records).
//! * The Background FPS cap is ignored while the harness runs, so it can run unfocused.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

use mc_protocol::play::s2c;
use mc_protocol::play::S2CPlay;
use mc_protocol::{Packet as _, PacketBuffer};
use mc_replay::{ReplayTime, StreamId};

use super::mods::tw_replay_play::codec::{FrameRecord, TickRecord, KIND_FRAME, KIND_TICK};
use super::mods::tw_replay_play::ReplayCameraMode;
use super::{Client, Ui};

/// The environment variable.
pub const ENV: &str = "MC_REPLAY_BENCH";

/// One second, in replay time.
const SECOND: f64 = 1e6;

/// What the harness was asked to do.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Spec {
    file: PathBuf,
    start: f64,
    seconds: f64,
    warm: f64,
    exclude: f64,
    teleport_blocks: f64,
    flicks: Option<u64>,
    spins: Option<u64>,
    flick_every: f64,
    out: Option<PathBuf>,
    exit: bool,
    spans: Option<f64>,
}

impl Spec {
    fn parse(value: &str) -> Result<Spec, String> {
        let mut spec = Spec {
            file: PathBuf::new(),
            start: 0.0,
            seconds: 60.0,
            warm: 15.0,
            exclude: 10.0,
            teleport_blocks: 16.0,
            flicks: None,
            spins: None,
            flick_every: 1.6,
            out: None,
            exit: false,
            spans: None,
        };
        let number = |key: &str, value: &str| -> Result<f64, String> {
            value
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.0)
                .ok_or_else(|| format!("{ENV}: `{key}` must be a number of at least 0"))
        };
        for pair in value.split(';').filter(|pair| !pair.trim().is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let (key, value) = (key.trim(), value.trim());
            match key {
                "file" => spec.file = PathBuf::from(value),
                "start" => spec.start = number(key, value)?,
                "seconds" => spec.seconds = number(key, value)?,
                "warm" => spec.warm = number(key, value)?,
                "exclude" => spec.exclude = number(key, value)?,
                "teleport" => spec.teleport_blocks = number(key, value)?,
                "flicks" => {
                    spec.flicks = Some(
                        value
                            .parse()
                            .map_err(|_| format!("{ENV}: `flicks` must be a whole number"))?,
                    );
                }
                "spins" => {
                    spec.spins = Some(
                        value
                            .parse()
                            .map_err(|_| format!("{ENV}: `spins` must be a whole number"))?,
                    );
                }
                "flick_every" => spec.flick_every = number(key, value)?.max(0.2),
                "out" => spec.out = Some(PathBuf::from(value)),
                "exit" => spec.exit = value == "1",
                "spans" => spec.spans = Some(number(key, value)?),
                other => return Err(format!("{ENV}: unknown key `{other}`")),
            }
        }
        if spec.file.as_os_str().is_empty() {
            return Err(format!("{ENV}: `file` is required"));
        }
        if spec.flicks.is_some() && spec.spins.is_some() {
            return Err(format!("{ENV}: `flicks` and `spins` exclude each other"));
        }
        Ok(spec)
    }
}

/// Where the harness is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Waiting for the title screen.
    Opening,
    /// The replay is open; its first seek (to the visible part) runs.
    Opened,
    /// Seeking to the warm-up's start.
    Seeking,
    /// Playing at real time.
    Playing,
    /// The window is over.
    Done,
}

/// An event after which frames are excluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EventKind {
    /// `JoinGame`.
    Join,
    /// `Respawn` (death, or another dimension).
    Respawn,
    /// A position correction that moved the player at least `teleport` blocks.
    Teleport,
}

impl EventKind {
    fn name(self) -> &'static str {
        match self {
            Self::Join => "join",
            Self::Respawn => "respawn",
            Self::Teleport => "teleport",
        }
    }
}

/// One traced frame.
#[derive(Debug, Clone, Copy)]
struct Row {
    /// The frame trace's `frame_index` of this frame.
    trace_index: u64,
    replay: ReplayTime,
    label: &'static str,
    flick: (f32, f32),
    /// The game thread from the start of the frame to the end of its render (ticks, frame
    /// build, recording): wall time (µs) and CPU cycles. A frame preempted by another program
    /// has many more microseconds than its cycles say.
    work_us: f32,
    work_cycles: u64,
    /// The game thread's cycles over the whole iteration, from the previous traced present
    /// (the event loop, presenting, pacing included).
    iteration_cycles: u64,
}

struct Bench {
    spec: Spec,
    stage: Stage,
    /// The replay's visible part starts here (absolute replay time).
    base: ReplayTime,
    /// Excluding events, absolute replay time, in order.
    events: Vec<(ReplayTime, EventKind)>,
    flicks: Vec<Flick>,
    /// `spins`: the scripted moves, in order.
    moves: Vec<Move>,
    /// This frame's label and flick offset (set by the frame hook).
    label: &'static str,
    flick: (f32, f32),
    replay: ReplayTime,
    rows: Vec<Row>,
    opened_at: Option<Instant>,
    /// Traced presents so far, the first one (the trace's anchor, with no row) included.
    traced: u64,
    /// This frame's start: wall clock and the game thread's cycles.
    frame_start: Option<(Instant, u64)>,
    /// This frame's work (see [`Row::work_us`]), once its render ended.
    work: (f32, u64),
    /// The game thread's cycles at the previous traced present.
    last_traced_cycles: Option<u64>,
    /// `spans`: every profiled scope's self time and calls at the previous traced present.
    span_totals: Vec<(&'static str, u64, u64)>,
    /// `spans`: the slow window frames' scopes (trace index, work ms, (scope, self ns, calls)).
    span_rows: Vec<SpanRow>,
}

/// One slow frame's profiled scopes (`spans`).
struct SpanRow {
    trace_index: u64,
    work_ms: f32,
    scopes: Vec<(&'static str, u64, u64)>,
}

thread_local! {
    static BENCH: RefCell<Option<Bench>> = const { RefCell::new(None) };
}

/// Whether `MC_REPLAY_BENCH` is set (read once, logged once if it does not parse).
fn requested() -> Option<&'static Spec> {
    static SPEC: OnceLock<Option<Spec>> = OnceLock::new();
    SPEC.get_or_init(|| {
        let value = std::env::var(ENV).ok()?;
        match Spec::parse(&value) {
            Ok(spec) => {
                tracing::warn!("{ENV}: frame-time harness on (measurement aid)");
                Some(spec)
            }
            Err(error) => {
                tracing::error!(%error, "{ENV} ignored");
                None
            }
        }
    })
    .as_ref()
}

/// Whether the harness is running (Background FPS then leaves the frame rate alone).
pub(crate) fn active() -> bool {
    requested().is_some()
}

/// The trace label of the frame being drawn, while the harness runs.
pub(crate) fn label() -> Option<&'static str> {
    requested()?;
    BENCH.with(|bench| bench.borrow().as_ref().map(|bench| bench.label))
}

impl Bench {
    fn new(spec: &Spec) -> Bench {
        Bench {
            spec: spec.clone(),
            stage: Stage::Opening,
            base: 0,
            events: Vec::new(),
            flicks: Vec::new(),
            moves: Vec::new(),
            label: "bench_load",
            flick: (0.0, 0.0),
            replay: 0,
            rows: Vec::with_capacity(1 << 20),
            opened_at: None,
            traced: 0,
            frame_start: None,
            work: (0.0, 0),
            last_traced_cycles: None,
            span_totals: Vec::new(),
            span_rows: Vec::new(),
        }
    }

    /// `spans`: the profiler's per-scope totals since the previous traced present, kept for a
    /// window frame whose game-thread work reached the threshold.
    fn note_spans(&mut self, trace_index: Option<u64>) {
        let Some(threshold_ms) = self.spec.spans else {
            return;
        };
        if !mc_core::profile::enabled() {
            return;
        }
        let totals: Vec<(&'static str, u64, u64)> = mc_core::profile::snapshot()
            .into_iter()
            .map(|(name, stats)| (name, stats.self_ns, stats.calls))
            .collect();
        let in_window = in_window(self.label);
        let work_ms = self.work.0 / 1e3;
        if let (Some(trace_index), true, true) =
            (trace_index, in_window, f64::from(work_ms) >= threshold_ms)
        {
            let mut scopes: Vec<(&'static str, u64, u64)> = totals
                .iter()
                .filter_map(|(name, self_ns, calls)| {
                    let (before_ns, before_calls) = self
                        .span_totals
                        .iter()
                        .find(|(known, _, _)| std::ptr::eq(*known, *name))
                        .map_or((0, 0), |(_, ns, calls)| (*ns, *calls));
                    let self_ns = self_ns.saturating_sub(before_ns);
                    (self_ns > 0).then_some((*name, self_ns, calls.saturating_sub(before_calls)))
                })
                .collect();
            scopes.sort_by_key(|(_, self_ns, _)| std::cmp::Reverse(*self_ns));
            scopes.truncate(20);
            self.span_rows.push(SpanRow {
                trace_index,
                work_ms,
                scopes,
            });
        }
        self.span_totals = totals;
    }
}

/// Whether a frame with this label lies in the measured window.
fn in_window(label: &str) -> bool {
    !matches!(label, "bench_load" | "bench_warm" | "bench_done")
}

/// Run `f` on the harness's state (made on first use) while `MC_REPLAY_BENCH` is set.
fn with_bench(f: impl FnOnce(&mut Bench)) {
    let Some(spec) = requested() else {
        return;
    };
    BENCH.with(|bench| f(bench.borrow_mut().get_or_insert_with(|| Bench::new(spec))));
}

/// The start of a frame (from `ShellApp::begin_diagnostic_frame`, traced runs only).
pub(crate) fn note_frame_start() {
    with_bench(|bench| {
        let cycles = mc_render::thread_cycles::current_thread_cycles().unwrap_or(0);
        bench.frame_start = Some((Instant::now(), cycles));
        bench.work = (0.0, 0);
    });
}

/// The end of a frame's render, before it is presented (from `ShellApp::after_render`).
pub(crate) fn note_after_render() {
    with_bench(|bench| {
        if let Some((at, cycles)) = bench.frame_start {
            let now = mc_render::thread_cycles::current_thread_cycles().unwrap_or(0);
            bench.work = (at.elapsed().as_secs_f32() * 1e6, now.saturating_sub(cycles));
        }
    });
}

/// Note the frame being traced (from `ShellApp::diagnostic_work`, once per traced present).
pub(crate) fn note_traced_frame() {
    with_bench(|bench| {
        let cycles = mc_render::thread_cycles::current_thread_cycles().unwrap_or(0);
        let iteration_cycles = bench
            .last_traced_cycles
            .map_or(0, |last| cycles.saturating_sub(last));
        bench.last_traced_cycles = Some(cycles);
        // The trace has no row for its first present (the anchor of its first interval).
        let trace_index = bench.traced.checked_sub(1);
        bench.traced += 1;
        bench.note_spans(trace_index);
        if let (Some(trace_index), false) = (trace_index, bench.stage == Stage::Opening) {
            let row = Row {
                trace_index,
                replay: bench.replay,
                label: bench.label,
                flick: bench.flick,
                work_us: bench.work.0,
                work_cycles: bench.work.1,
                iteration_cycles,
            };
            bench.rows.push(row);
        }
    });
}

/// The scripted flick's (or spin's) offset to the recorded look at replay time `time` (yaw,
/// pitch degrees): `None` while none is under way (and always while the harness is off), so the
/// recorded look is then used exactly as it is.
pub(crate) fn flick_offset(time: ReplayTime) -> Option<(f32, f32)> {
    requested()?;
    BENCH.with(|bench| {
        let bench = bench.borrow();
        let bench = bench
            .as_ref()
            .filter(|bench| bench.stage == Stage::Playing)?;
        let offset = bench.scripted_at(time).0;
        (offset != (0.0, 0.0)).then_some(offset)
    })
}

impl Bench {
    /// The scripted offset at `time` and, while a spin is under way, its label.
    fn scripted_at(&self, time: ReplayTime) -> ((f32, f32), Option<&'static str>) {
        if self.moves.is_empty() {
            (offset_at(&self.flicks, time), None)
        } else {
            match move_at(&self.moves, time) {
                Some((offset, kind)) => (offset, Some(kind.label())),
                None => ((0.0, 0.0), None),
            }
        }
    }
}

impl Client {
    /// Once per frame (from `ShellApp::frame`): the harness's next step. One cached load while
    /// `MC_REPLAY_BENCH` is unset.
    pub(crate) fn replay_bench_frame(&mut self) {
        let Some(spec) = requested() else {
            return;
        };
        let mut bench = BENCH
            .with(|bench| bench.borrow_mut().take())
            .unwrap_or_else(|| Bench::new(spec));
        self.replay_bench_step(&mut bench);
        BENCH.with(|slot| *slot.borrow_mut() = Some(bench));
    }

    fn replay_bench_step(&mut self, bench: &mut Bench) {
        let window_start = |bench: &Bench| bench.base + (bench.spec.start * SECOND) as ReplayTime;
        let window_end =
            |bench: &Bench| window_start(bench) + (bench.spec.seconds * SECOND) as ReplayTime;
        match bench.stage {
            Stage::Opening => {
                let title_up =
                    matches!(self.ui, Ui::MainMenu(_)) && self.tw_loading_frame_cap().is_none();
                if !title_up {
                    return;
                }
                bench.events = match scan_events(&bench.spec.file, bench.spec.teleport_blocks) {
                    Ok(events) => events,
                    Err(error) => {
                        tracing::error!(%error, "{ENV}: the replay could not be read");
                        self.replay_bench_finish(bench, false);
                        return;
                    }
                };
                if let Err(error) = self.replay_open(&bench.spec.file) {
                    tracing::error!(%error, "{ENV}: the replay could not be opened");
                    self.replay_bench_finish(bench, false);
                    return;
                }
                self.replay_checkpoints_off("a frame-time measurement");
                self.replay_set_camera_mode(ReplayCameraMode::Pov);
                self.replay_set_speed(1.0);
                bench.base = self.replay_view_range().0;
                bench.opened_at = Some(Instant::now());
                bench.stage = Stage::Opened;
            }
            Stage::Opened => {
                if self.replay_seek_progress().is_some() {
                    return;
                }
                let warm_start = window_start(bench)
                    .saturating_sub((bench.spec.warm * SECOND) as ReplayTime)
                    .max(bench.base);
                // The measured world is the one playing reaches.
                self.replay_seek_exact(warm_start);
                if let Some(seed) = bench.spec.flicks {
                    bench.flicks = flick_script(
                        seed,
                        window_start(bench),
                        window_end(bench),
                        bench.spec.flick_every,
                    );
                }
                if let Some(seed) = bench.spec.spins {
                    bench.moves = spin_script(
                        seed,
                        window_start(bench),
                        window_end(bench),
                        bench.spec.flick_every,
                    );
                }
                bench.stage = Stage::Seeking;
            }
            Stage::Seeking => {
                if self.replay_seek_progress().is_some() {
                    return;
                }
                self.replay_play();
                bench.stage = Stage::Playing;
                tracing::info!(
                    seconds = bench.opened_at.map_or(0.0, |at| at.elapsed().as_secs_f64()),
                    "{ENV}: playing"
                );
            }
            Stage::Playing => {
                let now = self.replay_time();
                let start = window_start(bench);
                let end = window_end(bench);
                // A run whose player stands inside an opaque block when the window starts would
                // measure the in-wall overlay over an almost empty frame: refuse it.
                if bench.replay < start && now >= start && self.replay_bench_player_in_wall() {
                    tracing::error!(
                        "{ENV}: the player's eye is inside an opaque block at the window's start; \
                         run refused"
                    );
                    self.replay_bench_finish(bench, false);
                    return;
                }
                bench.replay = now;
                let (offset, spin) = bench.scripted_at(now);
                bench.flick = offset;
                bench.label = if now < start {
                    "bench_warm"
                } else if now >= end || !self.replay_is_playing() {
                    "bench_done"
                } else if excluded(&bench.events, now, bench.spec.exclude) {
                    "bench_excl"
                } else if let Some(spin) = spin {
                    spin
                } else if bench.flick != (0.0, 0.0) {
                    "bench_flick"
                } else {
                    "bench_mid"
                };
                if bench.label == "bench_done" {
                    self.replay_bench_finish(bench, true);
                }
            }
            Stage::Done => {}
        }
    }

    /// Whether the replayed player's eye is inside a visually opaque block (vanilla's in-wall
    /// test, `Entity.isEntityInsideOpaqueBlock`), which would draw the in-wall overlay.
    fn replay_bench_player_in_wall(&self) -> bool {
        let Some(session) = self.session.as_ref() else {
            return false;
        };
        let Some(predictor) = session.predictor() else {
            return false;
        };
        let state = &predictor.state;
        let eye_height = (state.eye_pos().y - state.pos.y) as f32;
        mc_physics::opaque::is_entity_inside_opaque_block(
            &session.state().world,
            state.pos,
            eye_height,
            state.width,
            state.no_clip || state.spectator,
        )
    }

    /// The window is over (or the harness could not start): write the CSVs, log a summary,
    /// and quit if asked.
    fn replay_bench_finish(&mut self, bench: &mut Bench, completed: bool) {
        bench.stage = Stage::Done;
        bench.label = "bench_done";
        let mut counts: Vec<(&'static str, usize)> = Vec::new();
        for row in &bench.rows {
            match counts.iter_mut().find(|(label, _)| *label == row.label) {
                Some((_, count)) => *count += 1,
                None => counts.push((row.label, 1)),
            }
        }
        let stats = self.replay_stats();
        tracing::info!(
            completed,
            ?counts,
            ticks = stats.as_ref().map(|s| s.ticks),
            packets = stats.as_ref().map(|s| s.packets),
            player_mismatches = stats.as_ref().map(|s| s.player_mismatches),
            "{ENV}: done"
        );
        if let Some(out) = bench.spec.out.as_deref() {
            if let Err(error) = write_csvs(out, bench) {
                tracing::error!(%error, "{ENV}: the CSV could not be written");
            }
        }
        if bench.spec.exit {
            self.quit();
        }
    }
}

fn write_csvs(out: &Path, bench: &Bench) -> std::io::Result<()> {
    let mut text = String::with_capacity(bench.rows.len() * 64 + 128);
    text.push_str(
        "frame_index,replay_ms,window_ms,label,flick_yaw,flick_pitch,work_us,work_kcycles,\
         iteration_kcycles\n",
    );
    let start = bench.base + (bench.spec.start * SECOND) as ReplayTime;
    for row in &bench.rows {
        let _ = writeln!(
            text,
            "{},{:.3},{:.3},{},{:.3},{:.3},{:.1},{:.1},{:.1}",
            row.trace_index,
            row.replay.saturating_sub(bench.base) as f64 / 1e3,
            (row.replay as f64 - start as f64) / 1e3,
            row.label,
            row.flick.0,
            row.flick.1,
            row.work_us,
            row.work_cycles as f64 / 1e3,
            row.iteration_cycles as f64 / 1e3,
        );
    }
    std::fs::write(out, text)?;
    let mut events = String::from("replay_ms,kind\n");
    for (time, kind) in &bench.events {
        let _ = writeln!(
            events,
            "{:.3},{}",
            time.saturating_sub(bench.base) as f64 / 1e3,
            kind.name()
        );
    }
    let mut path = out.as_os_str().to_owned();
    path.push(".events.csv");
    std::fs::write(PathBuf::from(path), events)?;
    if bench.spec.spans.is_some() {
        let mut spans = String::from("frame_index,work_ms,scopes (name:self_us:calls)\n");
        for row in &bench.span_rows {
            let _ = write!(spans, "{},{:.3},", row.trace_index, row.work_ms);
            for (name, self_ns, calls) in &row.scopes {
                let _ = write!(spans, "{name}:{:.1}:{calls} ", *self_ns as f64 / 1e3);
            }
            spans.push('\n');
        }
        let mut path = out.as_os_str().to_owned();
        path.push(".spans.csv");
        std::fs::write(PathBuf::from(path), spans)?;
    }
    Ok(())
}

/// Whether `time` is within `exclude` seconds after an event.
fn excluded(events: &[(ReplayTime, EventKind)], time: ReplayTime, exclude: f64) -> bool {
    let span = (exclude * SECOND) as ReplayTime;
    // The last event at or before `time`.
    let index = events.partition_point(|(at, _)| *at <= time);
    index > 0 && time - events[index - 1].0 < span
}

// ---- the replay's excluding events ------------------------------------------------------------

/// The joins, respawns and teleports of a replay, in order (absolute replay time).
fn scan_events(path: &Path, teleport_blocks: f64) -> Result<Vec<(ReplayTime, EventKind)>, String> {
    let reader = mc_replay::Reader::open(path).map_err(|error| error.to_string())?;
    let protocol_5 = reader.meta().protocol == 5;
    let mut events = Vec::new();
    let mut last_pos: Option<mc_math::DVec3> = None;
    for record in reader.records() {
        let record = record.map_err(|error| error.to_string())?;
        match record.stream {
            StreamId::Client(KIND_TICK) => {
                if let Some(player) = TickRecord::decode(&record.payload).and_then(|t| t.player) {
                    last_pos = Some(player.pos);
                }
            }
            StreamId::Packet => {
                let Some((id, body)) = split_id(&record.payload) else {
                    continue;
                };
                if id == s2c::JoinGame::ID {
                    events.push((record.time, EventKind::Join));
                } else if id == s2c::Respawn::ID {
                    events.push((record.time, EventKind::Respawn));
                } else if id == s2c::PlayerPositionLook::ID {
                    // A 1.7.10 recording's correction has another layout: every one counts.
                    let moved = if protocol_5 {
                        f64::INFINITY
                    } else {
                        match S2CPlay::read(id, &mut PacketBuffer::from_slice(body)) {
                            Ok(S2CPlay::PlayerPositionLook(pos)) => {
                                teleport_distance(&pos, last_pos)
                            }
                            _ => continue,
                        }
                    };
                    if moved >= teleport_blocks {
                        events.push((record.time, EventKind::Teleport));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(events)
}

/// How far a position correction moves the player from where its last tick left it (infinite
/// before the first tick: the first placement in a world).
fn teleport_distance(pos: &s2c::PlayerPositionLook, last: Option<mc_math::DVec3>) -> f64 {
    let Some(last) = last else {
        return f64::INFINITY;
    };
    let axis = |relative: bool, value: f64, from: f64| if relative { value } else { value - from };
    let dx = axis(pos.flags & 1 != 0, pos.x, last.x);
    let dy = axis(pos.flags & 2 != 0, pos.y, last.y);
    let dz = axis(pos.flags & 4 != 0, pos.z, last.z);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// A recorded packet's id and body.
fn split_id(payload: &[u8]) -> Option<(i32, &[u8])> {
    let mut id = 0i32;
    for (index, byte) in payload.iter().enumerate().take(5) {
        id |= i32::from(byte & 0x7F) << (7 * index);
        if byte & 0x80 == 0 {
            return Some((id, &payload[index + 1..]));
        }
    }
    None
}

// ---- scripted flicks --------------------------------------------------------------------------

/// One scripted flick: the look turns by `(yaw, pitch)` over `out` µs, holds, and turns back
/// over `back` µs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Flick {
    start: ReplayTime,
    out: ReplayTime,
    hold: ReplayTime,
    back: ReplayTime,
    yaw: f32,
    pitch: f32,
}

impl Flick {
    fn end(&self) -> ReplayTime {
        self.start + self.out + self.hold + self.back
    }
}

/// SplitMix64: a small seeded generator, so a seed always gives the same script.
struct SplitMix(u64);

impl SplitMix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[low, high)`.
    fn range(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * ((self.next() >> 11) as f64 / (1u64 << 53) as f64)
    }
}

/// The flicks of a window: yaw swings of 90-180 degrees (either way) turned in 50-100 ms, held
/// 100-600 ms and turned back as fast; every other one also swings the pitch by 15-60 degrees.
/// Flicks start `every` seconds apart on average (0.5x-1.5x), never overlapping.
pub(crate) fn flick_script(
    seed: u64,
    start: ReplayTime,
    end: ReplayTime,
    every: f64,
) -> Vec<Flick> {
    let mut rng = SplitMix(seed ^ 0x464C_4943_4B53_2121);
    let mut flicks = Vec::new();
    let ms = |value: f64| (value * 1e3) as ReplayTime;
    let mut at = start + ms(rng.range(0.2, 1.0) * every * 1e3);
    while at < end {
        let sign = |rng: &mut SplitMix| if rng.next() & 1 == 0 { 1.0 } else { -1.0 };
        let yaw = (rng.range(90.0, 180.0) * sign(&mut rng)) as f32;
        let pitch = if rng.next() & 1 == 0 {
            (rng.range(15.0, 60.0) * sign(&mut rng)) as f32
        } else {
            0.0
        };
        let flick = Flick {
            start: at,
            out: ms(rng.range(50.0, 100.0)),
            hold: ms(rng.range(100.0, 600.0)),
            back: ms(rng.range(50.0, 100.0)),
            yaw,
            pitch,
        };
        let gap = ms(rng.range(0.5, 1.5) * every * 1e3);
        at = (flick.start + gap).max(flick.end() + ms(100.0));
        if flick.end() <= end {
            flicks.push(flick);
        }
    }
    flicks
}

/// The offset of the flick under way at `time` (zero between flicks).
fn offset_at(flicks: &[Flick], time: ReplayTime) -> (f32, f32) {
    let index = flicks.partition_point(|flick| flick.start <= time);
    let Some(flick) = index.checked_sub(1).map(|i| &flicks[i]) else {
        return (0.0, 0.0);
    };
    if time >= flick.end() {
        return (0.0, 0.0);
    }
    let into = time - flick.start;
    // A smooth turn: the speed rises and falls like a hand's (half a cosine).
    let ease = |done: ReplayTime, of: ReplayTime| {
        let u = (done as f64 / of.max(1) as f64).clamp(0.0, 1.0);
        (0.5 - 0.5 * (std::f64::consts::PI * u).cos()) as f32
    };
    let amount = if into < flick.out {
        ease(into, flick.out)
    } else if into < flick.out + flick.hold {
        1.0
    } else {
        1.0 - ease(into - flick.out - flick.hold, flick.back)
    };
    // Never exactly zero inside a flick, so the frame is labelled as one.
    let amount = amount.max(1e-6);
    (flick.yaw * amount, flick.pitch * amount)
}

// ---- scripted spins ---------------------------------------------------------------------------

/// The kinds of move [`spin_script`] takes in turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MoveKind {
    /// One or two whole turns one way at 1-4 turns a second, then back as fast.
    Spin360,
    /// Four or six 180-degree swings, out and back, 150 ms each.
    Swing180,
    /// Four 90-degree snaps of 50 ms one way, each held 100-200 ms, then four back.
    Snap90,
    /// Straight up to straight down and back, two to four times, 200 ms each way.
    VFlip,
    /// Straight up, one turn at two turns a second, and back.
    Sky,
    /// Straight down, one turn at two turns a second, and back.
    Ground,
}

impl MoveKind {
    const ALL: [MoveKind; 6] = [
        Self::Spin360,
        Self::Swing180,
        Self::Snap90,
        Self::VFlip,
        Self::Sky,
        Self::Ground,
    ];

    /// The trace label of a frame while this move runs.
    fn label(self) -> &'static str {
        match self {
            Self::Spin360 => "bench_spin360",
            Self::Swing180 => "bench_swing180",
            Self::Snap90 => "bench_snap90",
            Self::VFlip => "bench_vflip",
            Self::Sky => "bench_sky",
            Self::Ground => "bench_ground",
        }
    }
}

/// One stretch of a move: the offset goes from where the stretch before left it to `(yaw,
/// pitch)` over `duration` µs, at a steady rate or eased like a hand's turn (half a cosine).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Leg {
    duration: ReplayTime,
    yaw: f32,
    pitch: f32,
    eased: bool,
}

/// One scripted spin: stretches that start and end at no offset. A pitch offset of 180 degrees
/// either way looks straight up or down from any recorded pitch (the look clamps it).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Move {
    kind: MoveKind,
    start: ReplayTime,
    legs: Vec<Leg>,
}

impl Move {
    fn end(&self) -> ReplayTime {
        self.start + self.legs.iter().map(|leg| leg.duration).sum::<ReplayTime>()
    }

    /// The offset `into` µs after the start; `None` once the move is over.
    fn offset(&self, into: ReplayTime) -> Option<(f32, f32)> {
        let mut from = (0.0_f32, 0.0_f32);
        let mut at: ReplayTime = 0;
        for leg in &self.legs {
            if into < at + leg.duration {
                let u = (into - at) as f64 / leg.duration.max(1) as f64;
                let u = if leg.eased {
                    0.5 - 0.5 * (std::f64::consts::PI * u).cos()
                } else {
                    u
                } as f32;
                return Some((
                    from.0 + (leg.yaw - from.0) * u,
                    from.1 + (leg.pitch - from.1) * u,
                ));
            }
            at += leg.duration;
            from = (leg.yaw, leg.pitch);
        }
        None
    }
}

/// The spins of a window: the kinds of [`MoveKind`] in turn, each from and back to the recorded
/// look, `every` seconds apart on average (0.5x-1.5x, from the end of one to the start of the
/// next), never overlapping, each inside the window.
pub(crate) fn spin_script(seed: u64, start: ReplayTime, end: ReplayTime, every: f64) -> Vec<Move> {
    let mut rng = SplitMix(seed ^ 0x5350_494E_5321_2121);
    let ms = |value: f64| (value * 1e3) as ReplayTime;
    let leg = |duration: ReplayTime, yaw: f32, pitch: f32, eased: bool| Leg {
        duration,
        yaw,
        pitch,
        eased,
    };
    let mut moves = Vec::new();
    let mut at = start + ms(rng.range(0.2, 1.0) * every * 1e3);
    let mut index = 0;
    while at < end {
        let kind = MoveKind::ALL[index % MoveKind::ALL.len()];
        index += 1;
        let sign = if rng.next() & 1 == 0 { 1.0 } else { -1.0 };
        let legs = match kind {
            MoveKind::Spin360 => {
                let rate = rng.range(1.0, 4.0);
                let turns = 1 + rng.next() % 2;
                let each = ms(turns as f64 / rate * 1e3);
                let yaw = sign * 360.0 * turns as f32;
                vec![leg(each, yaw, 0.0, false), leg(each, 0.0, 0.0, false)]
            }
            MoveKind::Swing180 => {
                let pairs = 2 + rng.next() % 2;
                (0..pairs)
                    .flat_map(|_| {
                        [
                            leg(ms(150.0), sign * 180.0, 0.0, true),
                            leg(ms(150.0), 0.0, 0.0, true),
                        ]
                    })
                    .collect()
            }
            MoveKind::Snap90 => {
                let mut legs = Vec::new();
                for step in (1..=4).chain((0..4).rev()) {
                    let yaw = sign * 90.0 * step as f32;
                    legs.push(leg(ms(50.0), yaw, 0.0, true));
                    if step != 0 {
                        legs.push(leg(ms(rng.range(100.0, 200.0)), yaw, 0.0, false));
                    }
                }
                legs
            }
            MoveKind::VFlip => {
                let flips = 2 + rng.next() % 3;
                let mut legs = vec![leg(ms(150.0), 0.0, -180.0, true)];
                for flip in 0..flips {
                    let pitch = if flip % 2 == 0 { 180.0 } else { -180.0 };
                    legs.push(leg(ms(200.0), 0.0, pitch, true));
                }
                legs.push(leg(ms(150.0), 0.0, 0.0, true));
                legs
            }
            MoveKind::Sky | MoveKind::Ground => {
                let pitch = if kind == MoveKind::Sky { -180.0 } else { 180.0 };
                vec![
                    leg(ms(150.0), 0.0, pitch, true),
                    leg(ms(500.0), sign * 360.0, pitch, false),
                    leg(ms(500.0), 0.0, pitch, false),
                    leg(ms(150.0), 0.0, 0.0, true),
                ]
            }
        };
        let spin = Move {
            kind,
            start: at,
            legs,
        };
        let gap = ms(rng.range(0.5, 1.5) * every * 1e3);
        at = spin.end() + gap;
        if spin.end() <= end {
            moves.push(spin);
        }
    }
    moves
}

/// The offset and kind of the move under way at `time` (`None` between moves).
fn move_at(moves: &[Move], time: ReplayTime) -> Option<((f32, f32), MoveKind)> {
    let index = moves.partition_point(|spin| spin.start <= time);
    let spin = &moves[index.checked_sub(1)?];
    spin.offset(time - spin.start)
        .map(|offset| (offset, spin.kind))
}

// ---- a replay's contents, for choosing windows ------------------------------------------------

/// One second of a replay (see [`scan`]).
#[derive(Debug, Clone, Default)]
pub struct ScanSecond {
    /// Packets applied.
    pub packets: u32,
    /// `ChunkData` and `MapChunkBulk`.
    pub chunks: u32,
    /// Spawned entities (players, objects, mobs, orbs, paintings).
    pub spawns: u32,
    /// Entities destroyed.
    pub destroyed: u32,
    /// Entities hurt (`EntityStatus` 2, or the hurt animation).
    pub hurts: u32,
    /// Arm swings.
    pub swings: u32,
    /// Velocity packets.
    pub velocity: u32,
    /// Block and multi-block changes.
    pub block_changes: u32,
    /// Particle packets.
    pub particles: u32,
    /// Chat, title and scoreboard packets.
    pub text: u32,
    /// Frame records (the recording's frames, at most one per 2 ms).
    pub frames: u32,
    /// The longest gap between two frame records that ended in this second (ms).
    pub max_gap_ms: f64,
    /// The fastest the recorded look turned, over at least 10 ms (degrees per second).
    pub max_turn: f64,
    /// Blocks the player moved.
    pub moved: f64,
    /// Excluding events.
    pub events: u32,
}

/// A recorded frame that took long: the gap between two frame records.
#[derive(Debug, Clone)]
pub struct ScanGap {
    /// The slow frame's start (replay time, ms into the visible part).
    pub at_ms: f64,
    /// The gap (ms): the slow frame took at least this minus 2 ms.
    pub gap_ms: f64,
    /// Packets applied in the slow frame, by kind.
    pub packets: String,
    /// Ticks run in the slow frame.
    pub ticks: u32,
}

/// What [`scan`] found.
#[derive(Debug, Clone, Default)]
pub struct Scan {
    /// The recording client's version.
    pub client_version: String,
    /// The protocol.
    pub protocol: i32,
    /// The visible part's start (absolute, µs).
    pub base: ReplayTime,
    /// One entry per second of the visible part.
    pub seconds: Vec<ScanSecond>,
    /// Excluding events (ms into the visible part, kind).
    pub events: Vec<(f64, &'static str)>,
    /// Frame-record gaps of 4 ms or more.
    pub gaps: Vec<ScanGap>,
    /// Distinct player entities spawned.
    pub players: usize,
    /// Every gap between two frame records (ms), for the recording's own frame-time spread.
    pub all_gaps_ms: Vec<f64>,
}

/// Read a replay and summarise it per second: what arrived, how the player moved and turned,
/// and where the recording's own frames were slow. Packets before the visible part are ignored.
pub fn scan(path: &Path, teleport_blocks: f64) -> Result<Scan, String> {
    let reader = mc_replay::Reader::open(path).map_err(|error| error.to_string())?;
    let meta = reader.meta().clone();
    let base = meta.view_start;
    let mut out = Scan {
        client_version: meta.client_version.clone(),
        protocol: meta.protocol,
        base,
        ..Scan::default()
    };
    let protocol_5 = meta.protocol == 5;
    let mut players = std::collections::HashSet::new();
    let mut last_pos: Option<mc_math::DVec3> = None;
    let mut last_frame: Option<(ReplayTime, f32, f32)> = None;
    // Records are stamped with the start of the frame that applied them, and frames closer than
    // 2 ms to the last recorded one leave no frame record. So the records of the frame a gap
    // closes are the last ones stamped before the frame record that ends the gap: `previous`.
    let mut current = FrameRecords::default();
    let mut previous = FrameRecords::default();
    let mut turn_from: Option<(ReplayTime, f32)> = None;
    let second = |time: ReplayTime, out: &mut Scan| -> Option<usize> {
        let at = time.checked_sub(base)? / 1_000_000;
        let at = usize::try_from(at).ok()?;
        if out.seconds.len() <= at {
            out.seconds.resize(at + 1, ScanSecond::default());
        }
        Some(at)
    };
    for record in reader.records() {
        let record = record.map_err(|error| error.to_string())?;
        if current.time != Some(record.time) {
            previous = std::mem::take(&mut current);
            current.time = Some(record.time);
        }
        match record.stream {
            StreamId::Client(KIND_TICK) => {
                current.ticks += 1;
                if let Some(player) = TickRecord::decode(&record.payload).and_then(|t| t.player) {
                    if let (Some(last), Some(at)) = (last_pos, second(record.time, &mut out)) {
                        let step = (player.pos - last).length();
                        if step < 20.0 {
                            out.seconds[at].moved += step;
                        }
                    }
                    last_pos = Some(player.pos);
                }
            }
            StreamId::Client(KIND_FRAME) => {
                let Some(frame) = FrameRecord::decode(&record.payload) else {
                    continue;
                };
                let Some(at) = second(record.time, &mut out) else {
                    last_frame = Some((record.time, frame.yaw, frame.pitch));
                    continue;
                };
                out.seconds[at].frames += 1;
                if let Some((time, _, _)) = last_frame {
                    let gap_ms = (record.time - time) as f64 / 1e3;
                    out.all_gaps_ms.push(gap_ms);
                    let slot = &mut out.seconds[at];
                    slot.max_gap_ms = slot.max_gap_ms.max(gap_ms);
                    if gap_ms >= 4.0 {
                        let slow = previous.time.filter(|slow| *slow >= time);
                        out.gaps.push(ScanGap {
                            at_ms: slow.unwrap_or(time).saturating_sub(base) as f64 / 1e3,
                            gap_ms,
                            packets: slow
                                .map(|_| summarise_packets(&previous.packets))
                                .unwrap_or_default(),
                            ticks: slow.map_or(0, |_| previous.ticks),
                        });
                    }
                }
                // Turn speed over at least 10 ms.
                match turn_from {
                    Some((from, yaw)) if record.time - from >= 10_000 => {
                        let seconds = (record.time - from) as f64 / 1e6;
                        let turn = f64::from((frame.yaw - yaw).abs()) / seconds;
                        let slot = &mut out.seconds[at];
                        slot.max_turn = slot.max_turn.max(turn);
                        turn_from = Some((record.time, frame.yaw));
                    }
                    None => turn_from = Some((record.time, frame.yaw)),
                    _ => {}
                }
                last_frame = Some((record.time, frame.yaw, frame.pitch));
            }
            StreamId::Packet => {
                let Some((id, body)) = split_id(&record.payload) else {
                    continue;
                };
                match current.packets.iter_mut().find(|(known, _)| *known == id) {
                    Some((_, count)) => *count += 1,
                    None => current.packets.push((id, 1)),
                }
                let Some(at) = second(record.time, &mut out) else {
                    continue;
                };
                let decoded = if protocol_5 {
                    None
                } else {
                    S2CPlay::read(id, &mut PacketBuffer::from_slice(body)).ok()
                };
                let slot = &mut out.seconds[at];
                slot.packets += 1;
                match decoded {
                    Some(S2CPlay::ChunkData(_) | S2CPlay::MapChunkBulk(_)) => slot.chunks += 1,
                    Some(S2CPlay::SpawnPlayer(spawn)) => {
                        slot.spawns += 1;
                        players.insert(spawn.player_uuid);
                    }
                    Some(
                        S2CPlay::SpawnObject(_)
                        | S2CPlay::SpawnMob(_)
                        | S2CPlay::SpawnExperienceOrb(_)
                        | S2CPlay::SpawnPainting(_),
                    ) => slot.spawns += 1,
                    Some(S2CPlay::DestroyEntities(destroy)) => {
                        slot.destroyed += destroy.entity_ids.len() as u32;
                    }
                    Some(S2CPlay::EntityStatus(status)) if status.opcode == 2 => slot.hurts += 1,
                    Some(S2CPlay::Animation(animation)) => match animation.animation_type {
                        0 => slot.swings += 1,
                        1 => slot.hurts += 1,
                        _ => {}
                    },
                    Some(S2CPlay::EntityVelocity(_)) => slot.velocity += 1,
                    Some(S2CPlay::BlockChange(_) | S2CPlay::MultiBlockChange(_)) => {
                        slot.block_changes += 1;
                    }
                    Some(S2CPlay::Particles(_)) => slot.particles += 1,
                    Some(
                        S2CPlay::Chat(_)
                        | S2CPlay::Title(_)
                        | S2CPlay::UpdateScore(_)
                        | S2CPlay::ScoreboardObjective(_)
                        | S2CPlay::Teams(_),
                    ) => slot.text += 1,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    for (time, kind) in scan_events(path, teleport_blocks)? {
        if time >= base {
            out.events.push(((time - base) as f64 / 1e3, kind.name()));
            if let Some(at) = second(time, &mut out) {
                out.seconds[at].events += 1;
            }
        }
    }
    out.players = players.len();
    Ok(out)
}

/// The records stamped with one frame's start time.
#[derive(Debug, Default)]
struct FrameRecords {
    time: Option<ReplayTime>,
    /// `(packet id, count)`.
    packets: Vec<(i32, u32)>,
    ticks: u32,
}

/// `0xID x count` pairs.
fn summarise_packets(packets: &[(i32, u32)]) -> String {
    let mut text = String::new();
    for (id, count) in packets {
        if !text.is_empty() {
            text.push(' ');
        }
        let _ = write!(text, "0x{id:02X}x{count}");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spec_reads_every_key_and_refuses_unknown_ones() {
        let spec = Spec::parse(
            "file=a.aeroreplay;start=120;seconds=30;warm=5;exclude=8;teleport=12;flicks=7;\
             flick_every=2;out=f.csv;exit=1;spans=1.5",
        )
        .unwrap();
        assert_eq!(spec.file, PathBuf::from("a.aeroreplay"));
        assert_eq!((spec.start, spec.seconds, spec.warm), (120.0, 30.0, 5.0));
        assert_eq!((spec.exclude, spec.teleport_blocks), (8.0, 12.0));
        assert_eq!((spec.flicks, spec.flick_every), (Some(7), 2.0));
        assert_eq!(spec.out, Some(PathBuf::from("f.csv")));
        assert!(spec.exit);
        assert_eq!(spec.spans, Some(1.5));
        assert!(Spec::parse("start=1").is_err(), "the file is required");
        assert!(Spec::parse("file=a;nope=1").is_err());
        assert!(Spec::parse("file=a;start=-1").is_err());
    }

    #[test]
    fn a_seed_always_gives_the_same_flicks_and_they_stay_in_bounds() {
        let start = 10_000_000;
        let end = 70_000_000;
        let a = flick_script(7, start, end, 1.6);
        assert_eq!(a, flick_script(7, start, end, 1.6));
        assert_ne!(a, flick_script(8, start, end, 1.6));
        assert!(
            a.len() >= 20,
            "about one per 1.6 s over 60 s, got {}",
            a.len()
        );
        for pair in a.windows(2) {
            assert!(pair[0].end() <= pair[1].start, "flicks never overlap");
        }
        for flick in &a {
            assert!((start..end).contains(&flick.start) && flick.end() <= end);
            assert!((90.0..=180.0).contains(&flick.yaw.abs()));
            assert!(flick.pitch == 0.0 || (15.0..=60.0).contains(&flick.pitch.abs()));
            assert!((50_000..=100_000).contains(&flick.out));
            assert!((50_000..=100_000).contains(&flick.back));
        }
    }

    #[test]
    fn a_flick_turns_out_holds_and_turns_back() {
        let flick = Flick {
            start: 1_000_000,
            out: 50_000,
            hold: 200_000,
            back: 100_000,
            yaw: 180.0,
            pitch: -30.0,
        };
        let flicks = [flick];
        assert_eq!(offset_at(&flicks, 999_999), (0.0, 0.0));
        let (yaw, _) = offset_at(&flicks, 1_000_000);
        assert!(
            yaw > 0.0 && yaw < 0.01,
            "starts from (almost) nothing: {yaw}"
        );
        let (yaw, pitch) = offset_at(&flicks, 1_025_000);
        assert!(
            (yaw - 90.0).abs() < 0.01 && (pitch + 15.0).abs() < 0.01,
            "half way: {yaw}"
        );
        assert_eq!(offset_at(&flicks, 1_100_000), (180.0, -30.0));
        let (yaw, _) = offset_at(&flicks, 1_300_000);
        assert!((yaw - 90.0).abs() < 0.01, "half way back: {yaw}");
        assert_eq!(offset_at(&flicks, 1_350_000), (0.0, 0.0));
    }

    #[test]
    fn spins_read_their_seed_and_exclude_flicks() {
        let spec = Spec::parse("file=a;spins=3;flick_every=1").unwrap();
        assert_eq!(
            (spec.spins, spec.flicks, spec.flick_every),
            (Some(3), None, 1.0)
        );
        assert!(Spec::parse("file=a;spins=3;flicks=7").is_err());
        assert!(Spec::parse("file=a;spins=x").is_err());
    }

    #[test]
    fn a_seed_always_gives_the_same_spins_and_each_ends_on_the_recorded_look() {
        let start = 10_000_000;
        let end = 70_000_000;
        let a = spin_script(5, start, end, 1.6);
        assert_eq!(a, spin_script(5, start, end, 1.6));
        assert_ne!(a, spin_script(6, start, end, 1.6));
        for kind in MoveKind::ALL {
            assert!(
                a.iter().any(|spin| spin.kind == kind),
                "{kind:?} is in a 60 s window"
            );
        }
        for pair in a.windows(2) {
            assert!(pair[0].end() <= pair[1].start, "moves never overlap");
        }
        for spin in &a {
            assert!((start..end).contains(&spin.start) && spin.end() <= end);
            let last = spin.legs.last().unwrap();
            assert_eq!(
                (last.yaw, last.pitch),
                (0.0, 0.0),
                "{:?} ends where it started",
                spin.kind
            );
            assert_eq!(spin.offset(0), Some((0.0, 0.0)));
            assert_eq!(spin.offset(spin.end() - spin.start), None);
            // Smooth: at most 3 degrees between two frames 1 ms apart (the fastest stretches,
            // a 90-degree snap in 50 ms and a 360-degree flip offset in 200 ms, peak at 2.83).
            let mut previous = (0.0_f32, 0.0_f32);
            for into in (0..spin.end() - spin.start).step_by(1_000) {
                let now = spin.offset(into).unwrap();
                assert!(
                    (now.0 - previous.0).abs() <= 3.0 && (now.1 - previous.1).abs() <= 3.0,
                    "{:?} jumps at {into} us: {previous:?} -> {now:?}",
                    spin.kind
                );
                previous = now;
            }
        }
    }

    #[test]
    fn a_frame_inside_a_spin_gets_its_kind_and_the_sky_looks_straight_up() {
        let moves = spin_script(5, 0, 60_000_000, 1.6);
        let first = &moves[0];
        let middle = first.start + (first.end() - first.start) / 2;
        let (_, kind) = move_at(&moves, middle).unwrap();
        assert_eq!((kind, kind.label()), (MoveKind::Spin360, "bench_spin360"));
        assert!(move_at(&moves, first.start - 1).is_none());
        assert!(move_at(&moves, first.end()).is_none());
        let sky = moves
            .iter()
            .find(|spin| spin.kind == MoveKind::Sky)
            .unwrap();
        let ((_, pitch), kind) = move_at(&moves, sky.start + 400_000).unwrap();
        assert_eq!((pitch, kind.label()), (-180.0, "bench_sky"));
        let ground = moves
            .iter()
            .find(|spin| spin.kind == MoveKind::Ground)
            .unwrap();
        let ((_, pitch), _) = move_at(&moves, ground.start + 400_000).unwrap();
        assert_eq!(pitch, 180.0);
    }

    #[test]
    fn frames_within_the_span_after_an_event_are_excluded() {
        let events = [
            (5_000_000, EventKind::Join),
            (40_000_000, EventKind::Teleport),
        ];
        assert!(!excluded(&events, 4_999_999, 10.0));
        assert!(excluded(&events, 5_000_000, 10.0));
        assert!(excluded(&events, 14_999_999, 10.0));
        assert!(!excluded(&events, 15_000_000, 10.0));
        assert!(excluded(&events, 41_000_000, 10.0));
        assert!(!excluded(&events, 50_000_000, 10.0));
    }

    #[test]
    fn a_correction_counts_by_how_far_it_moves_the_player() {
        let from = mc_math::DVec3::new(10.0, 64.0, 10.0);
        let absolute = s2c::PlayerPositionLook {
            x: 13.0,
            y: 68.0,
            z: 10.0,
            yaw: 0.0,
            pitch: 0.0,
            flags: 0,
        };
        assert!((teleport_distance(&absolute, Some(from)) - 5.0).abs() < 1e-9);
        let relative = s2c::PlayerPositionLook {
            x: 0.0,
            y: 0.0,
            z: 30.0,
            flags: 0b111,
            ..absolute
        };
        assert!((teleport_distance(&relative, Some(from)) - 30.0).abs() < 1e-9);
        assert!(teleport_distance(&absolute, None).is_infinite());
    }
}
