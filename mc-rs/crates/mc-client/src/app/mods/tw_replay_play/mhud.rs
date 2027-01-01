//! The on-screen mods in a replay show the recorded player, never the viewer (2026-11-28).
//!
//! Some of them showed the viewer's own state, the CPS counter worst of all. What a replay got
//! wrong, and where it comes from now:
//!
//! * **CPS** (and the CPS line and click flash of **Keystrokes**) counted the *viewer's* presses:
//!   a replay is watched under `Ui::InGame`, so every click on its controls was a "press that
//!   reached the game", and the recorded player's clicks were never counted at all. Now the
//!   viewer's presses are ignored while a replay is open, and the counter counts the recorded
//!   presses, each when it came in, from the click records below (a replay recorded before them:
//!   the presses its tick records took, at their tick).
//! * **FPS** showed the viewer's frame rate. Now the recording client's, from the FPS records (a
//!   replay recorded before them keeps the viewer's: nothing else knows it).
//! * **Reach Display** stamped a replayed hit with the wall clock: its "Reset after" ran on the
//!   viewer's time (paused or slowed down the hit vanished early, an export got it wrong) and a
//!   seek back kept showing a hit from later in the replay. Now the replayed ticks' hits go into
//!   the replay's own list on replay time ([`ReplayHud::note_reach`]), and the display shows the
//!   last one before the replay's time, as old as it is in replay time.
//! * **Toggle Sprint** showed the viewer's toggle ("Sprinting (Toggled)" over a replay of someone
//!   standing still). Now the recording client's status, from the toggle-sprint records (a replay
//!   recorded before them, or with the mod off: what the replayed player did, with no toggle).
//! * **Keystrokes** showed the viewer's keys until the replay's first tick ran; now nothing.
//!
//! Every other on-screen mod already showed the recorded player: their numbers come from the
//! replayed packets and ticks (position, look, armor, held item, effects, ping from the tab list,
//! scoreboard, boss bar, titles, action bar).
//!
//! # The HUD records (`StreamId::Client(`[`KIND_HUD`]`)`)
//!
//! | tag | record | written |
//! |---|---|---|
//! | 1 | click | each press the CPS counter counts (`m1_mouse_press`), whatever mods are on |
//! | 2 | FPS | the FPS counter's value, at the first frame after a session record, then on change |
//! | 3 | Toggle Sprint | its status (0: the mod is off), after a session record, then on change |
//!
//! A payload is a version byte, a tag byte, then the fields, in `codec.rs`'s encoding. A click
//! carries how long before its frame's time the press came in (`lead_ms`, negative when it came
//! in during the frame), so it lands in replay time where the live counter put it. A reader
//! skips tags and versions it does not know, and the playback loop skips this kind (it applies
//! only the kinds it knows), so the records change nothing in what a replay re-runs, and a replay
//! with them plays in older builds as before.
//!
//! A [`SessionRecord`]'s trailing `hud` byte says the recording writes these records: only then
//! is the absence of click records the absence of clicks.
//!
//! # Playback
//!
//! The records are indexed when the replay opens ([`ReplayHud::index`]), so nothing here depends
//! on how the replay reached its time: no seek, rebuild or checkpoint restore has state of this
//! module to carry. The replayed hits are noted as the ticks re-run them, and a tick that runs
//! again after a seek notes the same hit again.

use mc_replay::{RecordStore, ReplayTime, StreamId, MAX_META_TIME};
use mc_ui::modhud::elements::toggle_sprint::SprintStatus;
use mc_ui::modhud::{HudData, HudReach};

use super::super::super::Client;
use super::super::m1_hud::{M1State, RING};
use super::codec::{Reader, SessionRecord, TickRecord, Writer, KIND_SESSION, KIND_TICK};
use super::ReplayPlayState;

/// The HUD records' kind. Not the next free number: the playback engine's own kinds stay
/// together below it.
pub(crate) const KIND_HUD: u8 = 16;
/// [`SessionRecord`]'s `hud` byte in a recording that writes the HUD records.
pub(crate) const HUD_RECORDS_VERSION: u8 = 1;
/// How long a press counts, the live counter's one second (µs).
const CPS_WINDOW_US: ReplayTime = 1_000_000;
/// The most presses of a button taken from tick records: a day of 40 a second.
const MOST_TICK_PRESSES: usize = 4 << 20;
/// The Toggle Sprint statuses by record code minus one (0 is "the mod is off").
const SPRINT_STATUSES: [SprintStatus; 8] = [
    SprintStatus::Hidden,
    SprintStatus::Flying,
    SprintStatus::Riding,
    SprintStatus::SneakToggled,
    SprintStatus::SneakHeld,
    SprintStatus::SprintToggled,
    SprintStatus::SprintHeld,
    SprintStatus::SprintVanilla,
];

/// One HUD record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HudRecord {
    /// A press of `slot` (0 attack, 1 use) the CPS counter counted, received `lead_ms` before
    /// the time the record carries (its frame's).
    Click { slot: u8, lead_ms: i64 },
    /// The FPS counter's value.
    Fps(u32),
    /// Toggle Sprint's status: 0 = the mod was off, else a [`SPRINT_STATUSES`] index plus one.
    Sprint(u8),
}

impl HudRecord {
    const VERSION: u8 = 1;
    const TAG_CLICK: u8 = 1;
    const TAG_FPS: u8 = 2;
    const TAG_SPRINT: u8 = 3;

    /// Encode into a reused buffer (cleared first).
    pub(crate) fn encode_into(&self, out: &mut Vec<u8>) {
        let mut w = Writer::reuse(out);
        w.u8(Self::VERSION);
        match *self {
            HudRecord::Click { slot, lead_ms } => {
                w.u8(Self::TAG_CLICK);
                w.u8(slot);
                w.svarint(lead_ms);
            }
            HudRecord::Fps(fps) => {
                w.u8(Self::TAG_FPS);
                w.varint(u64::from(fps));
            }
            HudRecord::Sprint(code) => {
                w.u8(Self::TAG_SPRINT);
                w.u8(code);
            }
        }
    }

    /// `None` for an unknown version or tag, or a record cut short.
    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        if r.u8() != Self::VERSION {
            return None;
        }
        let record = match r.u8() {
            Self::TAG_CLICK => HudRecord::Click {
                slot: r.u8(),
                lead_ms: r.svarint(),
            },
            Self::TAG_FPS => HudRecord::Fps(u32::try_from(r.varint()).unwrap_or(u32::MAX)),
            Self::TAG_SPRINT => HudRecord::Sprint(r.u8()),
            _ => return None,
        };
        (!r.short()).then_some(record)
    }
}

/// A Toggle Sprint status as a record code (`None`: the mod is off).
fn sprint_code(status: Option<SprintStatus>) -> u8 {
    status
        .and_then(|status| SPRINT_STATUSES.iter().position(|known| *known == status))
        .map_or(0, |index| index as u8 + 1)
}

/// A record code as a Toggle Sprint status (`None`: the mod was off).
fn sprint_status(code: u8) -> Option<SprintStatus> {
    SPRINT_STATUSES
        .get(usize::from(code.checked_sub(1)?))
        .copied()
}

/// The value of the last entry at or before `at`, or of the first one when `at` is before all.
fn last_at<T: Copy>(list: &[(ReplayTime, T)], at: ReplayTime) -> Option<T> {
    let after = list.partition_point(|(time, _)| *time <= at);
    list.get(after.saturating_sub(1)).map(|(_, value)| *value)
}

// ---------------------------------------------------------------------------------------------
// Recording
// ---------------------------------------------------------------------------------------------

/// What the recorder last wrote (`Capture::mh`).
#[derive(Debug, Default)]
pub(crate) struct HudCapture {
    /// The client clock (ms, `Client::started`) when this frame's records were stamped: a
    /// press's lead is measured from it.
    frame_ms: u64,
    /// The FPS value the last FPS record carried; `None` writes the next frame's.
    fps: Option<u32>,
    /// The code the last Toggle Sprint record carried; `None` writes the next one.
    sprint: Option<u8>,
}

impl HudCapture {
    /// A new session record: the next frame writes the FPS and Toggle Sprint records afresh.
    pub(super) fn restart(&mut self) {
        self.fps = None;
        self.sprint = None;
    }
}

impl Client {
    /// Whether a HUD record written now is kept: a recording (or the clip buffer) takes records
    /// and is not paused. Three `bool` tests.
    pub(crate) fn mh_recording(&self) -> bool {
        self.tw_rb_capturing() && !self.tw_rb_paused()
    }

    /// `tw_rb_before_ticks` while recording: the client clock as this frame's records are
    /// stamped (the replay recorder took the frame's time just before).
    pub(super) fn mh_capture_frame_start(&mut self) {
        if self.tw_rb_capturing() {
            self.tw_play.capture.mh.frame_ms = self.started.elapsed().as_millis() as u64;
        }
    }

    /// `m1_mouse_press`: a press of `slot` (0 attack, 1 use) the CPS counter counts, received at
    /// `stamp_ms` on the client clock. Recorded whatever mods are on: the viewer may turn the
    /// counter on later.
    pub(crate) fn mh_capture_click(&mut self, slot: u8, stamp_ms: u64) {
        if !self.mh_recording() {
            return;
        }
        let lead_ms = self.tw_play.capture.mh.frame_ms as i64 - stamp_ms as i64;
        let record = HudRecord::Click { slot, lead_ms };
        self.tw_rb_push_with(KIND_HUD, |out| record.encode_into(out));
    }

    /// `tw_rb_capture_frame`, once the frame is not paused: the FPS counter when it changed.
    pub(super) fn mh_capture_fps(&mut self) {
        let fps = self.debug_fps.fps;
        if self.tw_play.capture.mh.fps == Some(fps) {
            return;
        }
        self.tw_play.capture.mh.fps = Some(fps);
        let record = HudRecord::Fps(fps);
        self.tw_rb_push_with(KIND_HUD, |out| record.encode_into(out));
    }

    /// `m3_frame`, once Toggle Sprint's text is set: its status when it changed (`None`: the mod
    /// is off).
    pub(crate) fn mh_capture_sprint(&mut self, status: Option<SprintStatus>) {
        if !self.mh_recording() {
            return;
        }
        let code = sprint_code(status);
        if self.tw_play.capture.mh.sprint == Some(code) {
            return;
        }
        self.tw_play.capture.mh.sprint = Some(code);
        let record = HudRecord::Sprint(code);
        self.tw_rb_push_with(KIND_HUD, |out| record.encode_into(out));
    }
}

// ---------------------------------------------------------------------------------------------
// Playback
// ---------------------------------------------------------------------------------------------

/// A replay's HUD facts, indexed when it opens (`Playback::hud`).
#[derive(Debug, Default)]
pub(crate) struct ReplayHud {
    /// Every counted press of attack and of use: when it came in (replay time), sorted.
    clicks: [Vec<ReplayTime>; 2],
    /// The FPS counter's values `(time, fps)`, in order; empty in a replay recorded before them.
    fps: Vec<(ReplayTime, u32)>,
    /// Toggle Sprint's status codes `(time, code)`, in order.
    sprint: Vec<(ReplayTime, u8)>,
    /// The melee hits the replayed ticks made `(time, distance)`, sorted, one per time.
    reaches: Vec<(ReplayTime, f64)>,
    /// The replay time Keystrokes' press count last moved to.
    presses_at: Option<ReplayTime>,
}

impl ReplayHud {
    /// Index a replay's HUD records. A replay without them (recorded before they existed) counts
    /// the presses of attack and use its tick records took, at their tick.
    pub(crate) fn index(records: &RecordStore) -> Self {
        let mut hud = ReplayHud::default();
        let mut recorded = false;
        for record in records.iter() {
            match record.stream {
                StreamId::Client(KIND_SESSION) => {
                    recorded |= SessionRecord::decode(record.payload)
                        .is_some_and(|session| session.hud >= HUD_RECORDS_VERSION);
                }
                StreamId::Client(KIND_HUD) => {
                    recorded = true;
                    match HudRecord::decode(record.payload) {
                        Some(HudRecord::Click { slot, lead_ms }) => {
                            // A press before the file's start counts from its start; one past
                            // the longest recording the format holds is damage and never counts.
                            let at = i128::from(record.time) - i128::from(lead_ms) * 1000;
                            let at = u64::try_from(at.max(0))
                                .ok()
                                .filter(|at| *at <= MAX_META_TIME);
                            if let (Some(at), Some(clicks)) =
                                (at, hud.clicks.get_mut(usize::from(slot)))
                            {
                                clicks.push(at);
                            }
                        }
                        Some(HudRecord::Fps(fps)) => hud.fps.push((record.time, fps)),
                        Some(HudRecord::Sprint(code)) => hud.sprint.push((record.time, code)),
                        None => {}
                    }
                }
                _ => {}
            }
        }
        if !recorded {
            for record in records.iter() {
                if record.stream != StreamId::Client(KIND_TICK) {
                    continue;
                }
                // Under a screen that takes no game input a tick drops its queued presses
                // (`handle_game_input`): none of them reached the game.
                let Some(tick) =
                    TickRecord::decode(record.payload).filter(|tick| tick.input_allowed)
                else {
                    continue;
                };
                // `RECORDED_BINDINGS` 0 and 1: attack and use, each at most once in a record.
                let presses = &tick.keys.presses;
                for (binding, clicks) in hud.clicks.iter_mut().enumerate() {
                    let count = presses
                        .iter()
                        .find(|(pressed, _)| usize::from(*pressed) == binding)
                        .map_or(0, |(_, count)| usize::from(*count))
                        .min(MOST_TICK_PRESSES - clicks.len());
                    clicks.extend(std::iter::repeat_n(record.time, count));
                }
            }
        }
        for clicks in &mut hud.clicks {
            clicks.sort_unstable();
        }
        hud
    }

    /// How many presses of attack and of use it holds.
    #[cfg(test)]
    pub(super) fn pressed(&self) -> [usize; 2] {
        [self.clicks[0].len(), self.clicks[1].len()]
    }

    /// The presses of `slot` less than a second old at `at`: what the live counter showed then,
    /// which keeps a button's newest [`RING`] presses.
    fn cps(&self, slot: usize, at: ReplayTime) -> u32 {
        let clicks = &self.clicks[slot];
        let up_to = clicks.partition_point(|&time| time <= at);
        let gone = clicks.partition_point(|&time| time.saturating_add(CPS_WINDOW_US) <= at);
        u32::try_from(up_to.saturating_sub(gone).min(RING)).unwrap_or(u32::MAX)
    }

    /// The presses of `slot` in `(from, to]`.
    fn presses_between(&self, slot: usize, from: ReplayTime, to: ReplayTime) -> u64 {
        let clicks = &self.clicks[slot];
        (clicks.partition_point(|&time| time <= to) - clicks.partition_point(|&time| time <= from))
            as u64
    }

    /// A melee hit a replayed tick made at `at`. The last one at a time wins (two attacks in one
    /// tick, as live), and a tick run again after a seek notes the same hit again.
    pub(crate) fn note_reach(&mut self, at: ReplayTime, distance: f64) {
        let index = self.reaches.partition_point(|(time, _)| *time < at);
        match self.reaches.get_mut(index) {
            Some(hit) if hit.0 == at => hit.1 = distance,
            _ => self.reaches.insert(index, (at, distance)),
        }
    }

    /// The last hit at or before `at`, as the reach display reads it at `now_ms`: stamped as
    /// long before `now_ms` as it came before `at` in replay time. (An age beyond the HUD clock
    /// itself, a client started less than that long ago, is clamped to the clock's start; the
    /// display's reset is at most ten seconds and the menus alone take longer.)
    fn reach(&self, at: ReplayTime, now_ms: u64) -> Option<HudReach> {
        let after = self.reaches.partition_point(|(time, _)| *time <= at);
        let (time, distance) = *self.reaches.get(after.checked_sub(1)?)?;
        Some(HudReach {
            distance,
            at_ms: now_ms.saturating_sub((at - time) / 1000),
        })
    }
}

/// `fill_hud_data`, right after `M1State::publish`: while a replay is watched, the recorded
/// player's clicks, FPS and reach replace the viewer's. One `Option` test otherwise.
pub(crate) fn fill_hud(play: &mut ReplayPlayState, m1: &mut M1State, data: &mut HudData) {
    let Some(playback) = play.playback.as_deref_mut() else {
        return;
    };
    let at = playback.time;
    let hud = &mut playback.hud;
    data.cps_left = hud.cps(0, at);
    data.cps_right = hud.cps(1, at);
    // Keystrokes lights a mouse key for a frame when the press count moved: by the recorded
    // presses passed since the last frame (a seek back passes none). The count is the live
    // counter's (`M1State`), so it never jumps when the replay opens or closes.
    let moved = match hud.presses_at {
        Some(from) if from < at => [
            hud.presses_between(0, from, at),
            hud.presses_between(1, from, at),
        ],
        _ => [0, 0],
    };
    hud.presses_at = Some(at);
    data.click_presses = m1.replay_presses(moved);
    if let Some(fps) = last_at(&hud.fps, at) {
        data.fps = fps;
    }
    data.reach = hud.reach(at, data.now_ms);
}

impl Client {
    /// `m1_note_attack` while a replay is watched: a replayed tick's hit, `distance` blocks away,
    /// goes into the replay's list at the replayed world's time.
    pub(crate) fn mh_replay_note_reach(&mut self, distance: f64) {
        let Some(at) = self.mh_replay_clock() else {
            return;
        };
        if let Some(playback) = self.tw_play.playback.as_deref_mut() {
            playback.hud.note_reach(at, distance);
        }
    }

    /// The replay time of the record being applied, or of the frame drawn: the replayed world's
    /// clock (`nw_rq.rs`, whole milliseconds), measured from that clock's own reading at replay
    /// time 0, so it stays replay time whatever the clock is based on.
    fn mh_replay_clock(&self) -> Option<ReplayTime> {
        let playback = self.tw_play.playback.as_deref()?;
        let millis = self.session.as_ref()?.state().env.replay_clock()?;
        let origin = super::nw_rq::replay_clock_millis(&playback.meta, 0);
        u64::try_from(millis.saturating_sub(origin))
            .ok()
            .map(|millis| millis.saturating_mul(1000))
    }

    /// `m3_frame` while a replay is watched: Toggle Sprint's status as the recording client
    /// showed it, or, from a recording with the mod off (or older than its records), what the
    /// replayed player did with no toggle. `None` when no replay is open.
    pub(crate) fn mh_replay_sprint_status(
        &self,
        flying: bool,
        riding: bool,
        sprinting: bool,
    ) -> Option<SprintStatus> {
        let playback = self.tw_play.playback.as_deref()?;
        let recorded = last_at(&playback.hud.sprint, playback.time).and_then(sprint_status);
        Some(recorded.unwrap_or_else(|| {
            let (sneak, sprint) = playback
                .last_keys
                .map_or((false, false), |(input, _)| (input.sneak, input.sprint));
            super::super::m3_controls::untoggled_status(flying, riding, sprinting, sneak, sprint)
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip_and_unknown_ones_are_skipped() {
        for record in [
            HudRecord::Click {
                slot: 0,
                lead_ms: 7,
            },
            HudRecord::Click {
                slot: 1,
                lead_ms: -3,
            },
            HudRecord::Fps(0),
            HudRecord::Fps(1_250),
            HudRecord::Sprint(0),
            HudRecord::Sprint(8),
        ] {
            let mut bytes = Vec::new();
            record.encode_into(&mut bytes);
            assert_eq!(HudRecord::decode(&bytes), Some(record));
            assert_eq!(
                HudRecord::decode(&bytes[..bytes.len() - 1]),
                None,
                "cut short"
            );
        }
        assert_eq!(HudRecord::decode(&[1, 99, 0]), None, "an unknown tag");
        assert_eq!(HudRecord::decode(&[2, 2, 60]), None, "an unknown version");
        assert_eq!(HudRecord::decode(&[]), None);
    }

    #[test]
    fn every_sprint_status_has_a_code_and_off_is_zero() {
        assert_eq!(sprint_code(None), 0);
        assert_eq!(sprint_status(0), None);
        for status in SPRINT_STATUSES {
            let code = sprint_code(Some(status));
            assert_ne!(code, 0);
            assert_eq!(sprint_status(code), Some(status));
        }
        assert_eq!(sprint_status(9), None, "a code from a newer build");
    }

    #[test]
    fn the_window_and_the_reach_list_follow_the_live_rules() {
        let hud = ReplayHud {
            clicks: [vec![0, 500_000, 1_000_000, 1_000_000], vec![]],
            ..ReplayHud::default()
        };
        assert_eq!(hud.cps(0, 0), 1);
        assert_eq!(hud.cps(0, 999_999), 2);
        assert_eq!(
            hud.cps(0, 1_000_000),
            3,
            "the first press left exactly 1000 ms on"
        );
        assert_eq!(hud.cps(0, 1_500_000), 2);
        assert_eq!(hud.cps(0, 2_000_000), 0);
        assert_eq!(hud.cps(1, 1_000_000), 0);
        assert_eq!(hud.presses_between(0, 0, 1_000_000), 3);
        assert_eq!(hud.presses_between(0, 1_000_000, 5_000_000), 0);

        let mut hud = ReplayHud::default();
        hud.note_reach(2_000_000, 2.5);
        hud.note_reach(1_000_000, 3.0);
        hud.note_reach(2_000_000, 2.75);
        assert_eq!(hud.reaches, [(1_000_000, 3.0), (2_000_000, 2.75)]);
        assert_eq!(hud.reach(999_999, 50_000), None);
        assert_eq!(
            hud.reach(1_500_000, 50_000),
            Some(HudReach {
                distance: 3.0,
                at_ms: 49_500
            })
        );
        assert_eq!(
            hud.reach(9_000_000, 5_000),
            Some(HudReach {
                distance: 2.75,
                at_ms: 0
            }),
            "older than the HUD clock itself: as old as can be"
        );
        assert_eq!(last_at(&[(5, 1), (9, 2)], 0), Some(1), "before the first");
        assert_eq!(last_at(&[(5, 1), (9, 2)], 9), Some(2));
        assert_eq!(last_at::<u8>(&[], 9), None);
    }

    /// 100 presses inside 100 ms (a macro): the live counter keeps a button's newest 64, so it
    /// showed 64, then 63 once the oldest it kept was a second old. A replay shows the same.
    #[test]
    fn a_second_counts_no_more_presses_than_the_live_counter_keeps() {
        let hud = ReplayHud {
            clicks: [(0..100).map(|i| 5_000_000 + i * 1_000).collect(), vec![]],
            ..ReplayHud::default()
        };
        assert_eq!(hud.cps(0, 5_100_000), 64);
        assert_eq!(hud.cps(0, 6_036_000), 63);
        assert_eq!(hud.cps(0, 6_098_000), 1);
    }
}
