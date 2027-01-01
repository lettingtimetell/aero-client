//! A log line for a frame that took much longer than usual: how long, and which parts of the frame
//! took the time ([`mc_core::frame_parts`]).
//!
//! Always on, so that the log of somebody whose game stutters says where to look. It costs a few
//! clock reads per frame and prints at most [`LINES_PER_MINUTE`] lines a minute, then one line
//! that counts the rest. A line holds times and the names of the parts and nothing else.
//!
//! Only frames in a running game count ([`crate::shell::ShellApp::slow_frames_matter`]), in a
//! window that is in front: not loading, not a menu's, and nothing in the first seconds after
//! something that is bound to take long ([`mc_core::frame_parts::expect_a_long_frame`]).

use std::fmt::Write;
use std::time::{Duration, Instant};

use mc_core::frame_parts::{FramePart, FrameTimes};

/// A slow frame takes at least this much longer than usual...
const LONGER_BY: Duration = Duration::from_millis(3);
/// ...and at least this many times as long.
const TIMES_USUAL: f64 = 1.8;
/// What a frame usually takes is a running mean over about this many frames.
const USUAL_OVER: f64 = 64.0;
/// So many frames are looked at before any is called slow.
const LEARN: u32 = 120;
/// Nothing is slow in this time after loading or anything else that takes long once.
const SETTLE: Duration = Duration::from_secs(5);
const MINUTE: Duration = Duration::from_secs(60);
/// Lines in one minute, besides the one that counts the rest.
const LINES_PER_MINUTE: u32 = 4;
/// A line names the parts that took this share of the frame.
const WORTH_NAMING: f64 = 0.1;

/// Watches the frames of one window.
#[derive(Debug, Default)]
pub(crate) struct SlowFrames {
    /// What a frame usually takes, in seconds.
    usual: f64,
    /// The frames [`Self::usual`] was learnt from, up to [`LEARN`].
    learnt: u32,
    /// Since when nothing out of the ordinary goes on.
    settled: Option<Instant>,
    /// The start of the minute of the last line.
    minute: Option<Instant>,
    lines: u32,
    /// Slow frames without a line in this minute, and the longest of them.
    more: u32,
    longest: Option<(Duration, FramePart)>,
    /// The game thread's processor cycles at the end of the last frame.
    cycles: Option<u64>,
    /// How many of them the processor makes in a second, as far as any frame has shown.
    cycle_rate: f64,
}

impl SlowFrames {
    /// Take one finished frame in. `matters`: it was drawn in a running game, in front. `cycles`:
    /// the thread's processor cycles so far ([`crate::thread_cycles`]).
    ///
    /// Returns the line for the log, if there is one to write.
    pub(crate) fn frame(
        &mut self,
        now: Instant,
        times: &FrameTimes,
        matters: bool,
        cycles: Option<u64>,
    ) -> Option<String> {
        let total = times.total();
        let ran = self.ran(total, cycles);
        if !matters || times.expected {
            self.settled = None;
        } else if self.settled.is_none() {
            self.settled = Some(now);
        }
        let settled = self
            .settled
            .is_some_and(|since| now.saturating_duration_since(since) >= SETTLE);
        if !settled {
            // What is usual may be different afterwards: another world, another window size.
            self.learnt = 0;
            return self.rest(now);
        }
        let seconds = total.as_secs_f64();
        let slow = self.learnt >= LEARN
            && seconds > self.usual + LONGER_BY.as_secs_f64()
            && seconds > self.usual * TIMES_USUAL;
        let usual = self.usual;
        if self.learnt == 0 {
            self.usual = seconds;
        }
        // One long frame must not make the next ones usual.
        self.usual += (seconds.min(self.usual * 2.0) - self.usual) / USUAL_OVER;
        self.learnt = (self.learnt + 1).min(LEARN);
        if !slow {
            return self.rest(now);
        }
        let rest = self.rest(now);
        if self.minute.is_none() {
            self.minute = Some(now);
        }
        if self.lines >= LINES_PER_MINUTE {
            self.more += 1;
            if self.longest.is_none_or(|(longest, _)| total > longest) {
                self.longest = Some((total, main_part(times)));
            }
            return rest;
        }
        self.lines += 1;
        let line = describe(times, usual, ran);
        Some(match rest {
            Some(rest) => format!("{rest}; {line}"),
            None => line,
        })
    }

    /// How long the thread was running in a frame of `total`, once the processor's rate is known.
    fn ran(&mut self, total: Duration, cycles: Option<u64>) -> Option<Duration> {
        let before = std::mem::replace(&mut self.cycles, cycles);
        let spent = cycles?.checked_sub(before?)? as f64;
        let seconds = total.as_secs_f64();
        // A thread that never stopped for a whole frame shows the rate; no thread can show more.
        // Very short frames are left out: the two clocks aren't read at the same moment.
        if seconds >= 100e-6 {
            self.cycle_rate = self.cycle_rate.max(spent / seconds);
        }
        (self.cycle_rate > 0.0)
            .then(|| Duration::from_secs_f64((spent / self.cycle_rate).min(seconds)))
    }

    /// The line that counts the slow frames without one of their own, when their minute is over.
    fn rest(&mut self, now: Instant) -> Option<String> {
        let started = self.minute?;
        if now.saturating_duration_since(started) < MINUTE {
            return None;
        }
        self.minute = None;
        self.lines = 0;
        let more = std::mem::take(&mut self.more);
        let (longest, part) = self.longest.take()?;
        Some(format!(
            "{more} more slow frame{} in that minute, the longest {:.1} ms ({})",
            if more == 1 { "" } else { "s" },
            millis(longest),
            part.name(),
        ))
    }
}

fn millis(time: Duration) -> f64 {
    time.as_secs_f64() * 1e3
}

/// The part that took the longest.
fn main_part(times: &FrameTimes) -> FramePart {
    FramePart::ALL
        .into_iter()
        .max_by_key(|&part| times.parts[part as usize])
        .unwrap_or(FramePart::Other)
}

/// "slow frame: 8.4 ms instead of 0.3 (chunks 6.9, game tick 1.1)". When the thread stood still for
/// most of the time without waiting for anything, the system had taken it off the processor, and
/// the part it happened in is not to blame: "..., the game itself ran for 0.4 ms".
fn describe(times: &FrameTimes, usual: f64, ran: Option<Duration>) -> String {
    let total = times.total();
    let mut parts = FramePart::ALL.map(|part| (times.parts[part as usize], part));
    parts.sort_by_key(|&(time, _)| std::cmp::Reverse(time));
    let mut line = format!(
        "slow frame: {:.1} ms instead of {:.1} (",
        millis(total),
        usual * 1e3
    );
    let named = parts.iter().enumerate().take_while(|(index, (time, _))| {
        *index == 0 || time.as_secs_f64() >= total.as_secs_f64() * WORTH_NAMING
    });
    for (index, (time, part)) in named {
        let comma = if index == 0 { "" } else { ", " };
        let _ = write!(line, "{comma}{} {:.1}", part.name(), millis(*time));
    }
    line.push(')');
    let waits: Duration = parts
        .iter()
        .filter(|(_, part)| part.is_wait())
        .map(|(time, _)| *time)
        .sum();
    if let Some(ran) = ran {
        // Its own waits (and the time the waits' loops ran) are no loss.
        let stood = total.saturating_sub(ran).saturating_sub(waits);
        if stood * 2 > total {
            let _ = write!(line, ", the game itself ran for {:.1} ms", millis(ran));
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_core::frame_parts::PARTS;

    const GHZ: f64 = 3e9;

    fn us(us: u64) -> Duration {
        Duration::from_micros(us)
    }

    fn times(parts: &[(FramePart, u64)]) -> FrameTimes {
        let mut out = FrameTimes {
            parts: [Duration::ZERO; PARTS],
            expected: false,
        };
        for &(part, time) in parts {
            out.parts[part as usize] = us(time);
        }
        out
    }

    /// A game at 300 us a frame, with a clock of its own.
    struct Game {
        watch: SlowFrames,
        now: Instant,
        cycles: u64,
        lines: Vec<String>,
    }

    impl Game {
        fn new() -> Self {
            Self {
                watch: SlowFrames::default(),
                now: Instant::now(),
                cycles: 1_000,
                lines: Vec::new(),
            }
        }

        /// A frame in which the thread ran for `ran` us.
        fn frame(&mut self, times: &FrameTimes, matters: bool, ran: u64) {
            self.now += times.total();
            self.cycles += (us(ran).as_secs_f64() * GHZ) as u64;
            let line = self
                .watch
                .frame(self.now, times, matters, Some(self.cycles));
            self.lines.extend(line);
        }

        fn usual(&mut self, seconds: u64) {
            let usual = times(&[(FramePart::Scene, 200), (FramePart::Drawing, 100)]);
            for _ in 0..seconds * 1_000_000 / 300 + 1 {
                self.frame(&usual, true, 300);
            }
        }

        fn taken(&mut self) -> Vec<String> {
            std::mem::take(&mut self.lines)
        }
    }

    #[test]
    fn a_slow_frame_says_how_long_and_where() {
        let mut game = Game::new();
        game.usual(6);
        assert_eq!(game.taken(), Vec::<String>::new());
        let chunks = times(&[
            (FramePart::Chunks, 6_900),
            (FramePart::Tick, 1_100),
            (FramePart::Scene, 200),
            (FramePart::Drawing, 200),
        ]);
        game.frame(&chunks, true, 8_400);
        assert_eq!(
            game.taken(),
            ["slow frame: 8.4 ms instead of 0.3 (chunks 6.9, game tick 1.1)"]
        );
        // Twice as long as usual, but nothing anybody could notice.
        game.frame(&times(&[(FramePart::Tick, 3_200)]), true, 3_200);
        // The thread stood still in the middle of a part.
        game.frame(&times(&[(FramePart::Interface, 5_000)]), true, 400);
        assert_eq!(
            game.taken(),
            ["slow frame: 5.0 ms instead of 0.3 (interface 5.0), \
              the game itself ran for 0.4 ms"]
        );
        // A wait is what it says.
        game.frame(&times(&[(FramePart::Screen, 5_000)]), true, 100);
        assert_eq!(
            game.taken(),
            ["slow frame: 5.0 ms instead of 0.3 (waiting for the screen 5.0)"]
        );
    }

    #[test]
    fn at_a_low_frame_rate_a_frame_must_be_much_longer() {
        let mut game = Game::new();
        let usual = times(&[(FramePart::Screen, 16_667)]);
        for _ in 0..600 {
            game.frame(&usual, true, 100);
        }
        game.frame(&times(&[(FramePart::Screen, 25_000)]), true, 100);
        assert_eq!(game.taken(), Vec::<String>::new());
        // One missed refresh.
        game.frame(&times(&[(FramePart::Screen, 33_333)]), true, 100);
        assert_eq!(game.taken().len(), 1);
    }

    #[test]
    fn four_lines_a_minute_and_one_that_counts_the_rest() {
        let mut game = Game::new();
        game.usual(6);
        let slow = |time| times(&[(FramePart::Entities, time)]);
        for time in [9_000, 9_000, 9_000, 9_000, 9_000, 14_000, 12_000] {
            game.frame(&slow(time), true, time);
            game.usual(1);
        }
        assert_eq!(game.taken().len(), 4);
        game.usual(60);
        assert_eq!(
            game.taken(),
            ["3 more slow frames in that minute, the longest 14.0 ms (entities)"]
        );
        // A new minute starts with the next slow frame.
        game.usual(60);
        game.frame(&slow(9_000), true, 9_000);
        assert_eq!(game.taken().len(), 1);
        game.usual(61);
        assert_eq!(game.taken(), Vec::<String>::new(), "nothing was left out");
    }

    #[test]
    fn loading_menus_and_the_background_are_quiet() {
        let mut game = Game::new();
        game.usual(6);
        let slow = times(&[(FramePart::Chunks, 50_000)]);
        for _ in 0..50 {
            game.frame(&slow, false, 50_000);
        }
        // Back in the game: the first seconds don't count either.
        game.frame(&slow, true, 50_000);
        game.usual(4);
        game.frame(&slow, true, 50_000);
        assert_eq!(game.taken(), Vec::<String>::new());
        game.usual(2);
        game.frame(&slow, true, 50_000);
        assert_eq!(game.taken().len(), 1);
        // A frame that was bound to take long, and the seconds after it.
        let expected = FrameTimes {
            expected: true,
            ..slow
        };
        game.frame(&expected, true, 50_000);
        game.usual(4);
        game.frame(&slow, true, 50_000);
        assert_eq!(game.taken(), Vec::<String>::new());
    }

    #[test]
    fn a_line_holds_nothing_but_times_and_part_names() {
        let mut game = Game::new();
        game.usual(6);
        let every = times(&FramePart::ALL.map(|part| (part, 1_000)));
        game.frame(&every, true, 13_000);
        let line = game.taken().remove(0);
        let mut rest = line.replace("slow frame: ", "").replace("instead of", "");
        for part in FramePart::ALL {
            rest = rest.replace(part.name(), "");
        }
        assert!(
            !rest.replace("ms", "").contains(|c: char| c.is_alphabetic()),
            "{line}"
        );
    }

    /// `cargo test -p mc-render --profile dist --lib -- --ignored --nocapture cost_per_frame`
    #[test]
    #[ignore = "timing"]
    fn cost_per_frame() {
        use mc_core::frame_parts;
        const FRAMES: u32 = 200_000;
        // A few more marks than a frame in a game makes.
        const MARKS: usize = 24;
        let mut watch = SlowFrames::default();
        frame_parts::start(FramePart::Window);
        let began = Instant::now();
        for _ in 0..FRAMES {
            for index in 0..MARKS {
                frame_parts::switch(std::hint::black_box(FramePart::ALL[index % PARTS]));
            }
            let times = frame_parts::take(FramePart::Window).expect("the clock runs");
            let cycles = crate::thread_cycles::current_thread_cycles();
            std::hint::black_box(watch.frame(Instant::now(), &times, true, cycles));
        }
        let each = began.elapsed().as_secs_f64() * 1e9 / f64::from(FRAMES);
        frame_parts::stop();
        println!("{MARKS} marks and the verdict: {each:.0} ns per frame");
    }
}
