//! What the game thread is doing right now, for the log line about a slow frame.
//!
//! One clock per thread, off until [`start`]: only the game thread has one, so code that also
//! runs elsewhere can mark its part anywhere. [`switch`] books the time since the last call on the
//! part that was running and starts another; [`within`] does it for a block and goes back to the
//! part around it. So every moment belongs to exactly one part, and the parts of a frame add up to
//! the frame ([`take`]).
//!
//! A `switch` reads the clock once (about 30 ns), so mark whole stages of a frame, never something
//! that runs hundreds of times in it. Unlike [`profile_scope!`](crate::profile_scope) this runs in
//! every game: it is what a player's own log can say about a stutter.

use std::cell::Cell;
use std::time::{Duration, Instant};

/// A part of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FramePart {
    /// In no part below.
    Other,
    /// Outside the frame: the system's window messages.
    Window,
    /// Packets of the server, but for those of [`Self::Chunks`] and [`Self::Light`].
    Packets,
    /// The game's ticks.
    Tick,
    /// Changed blocks with their light, and the light's own upkeep.
    Light,
    /// Chunks that arrive, and their meshes on the way to the graphics card.
    Chunks,
    /// Players, mobs, items, chests and signs.
    Entities,
    /// The rest of preparing the picture: camera, sky, particles, effects.
    Scene,
    /// The interface.
    Interface,
    /// Writing down the graphics card's commands.
    Drawing,
    /// Waiting for the graphics card.
    Card,
    /// Waiting for the screen (vertical sync).
    Screen,
    /// Waiting for the frame limit.
    Limit,
}

/// How many [`FramePart`]s there are.
pub const PARTS: usize = 13;

impl FramePart {
    /// Every part, in the order of [`FrameTimes::parts`].
    pub const ALL: [Self; PARTS] = [
        Self::Other,
        Self::Window,
        Self::Packets,
        Self::Tick,
        Self::Light,
        Self::Chunks,
        Self::Entities,
        Self::Scene,
        Self::Interface,
        Self::Drawing,
        Self::Card,
        Self::Screen,
        Self::Limit,
    ];

    /// The part's name in the log.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Other => "in no known part",
            Self::Window => "window messages",
            Self::Packets => "server packets",
            Self::Tick => "game tick",
            Self::Light => "block changes and light",
            Self::Chunks => "chunks",
            Self::Entities => "entities",
            Self::Scene => "scene",
            Self::Interface => "interface",
            Self::Drawing => "drawing",
            Self::Card => "waiting for the graphics card",
            Self::Screen => "waiting for the screen",
            Self::Limit => "waiting for the frame limit",
        }
    }

    /// Whether the game thread had nothing to do in it.
    #[must_use]
    pub const fn is_wait(self) -> bool {
        matches!(self, Self::Card | Self::Screen | Self::Limit)
    }
}

/// The parts of one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameTimes {
    /// The time spent in each part, in the order of [`FramePart::ALL`].
    pub parts: [Duration; PARTS],
    /// Something in it was bound to take long ([`expect_a_long_frame`]).
    pub expected: bool,
}

impl FrameTimes {
    /// The whole frame.
    #[must_use]
    pub fn total(&self) -> Duration {
        self.parts.iter().sum()
    }
}

struct Clock {
    /// The start of the running part; `None` while this thread has no clock.
    since: Cell<Option<Instant>>,
    part: Cell<FramePart>,
    spent: [Cell<Duration>; PARTS],
    expected: Cell<bool>,
}

thread_local! {
    static CLOCK: Clock = const {
        Clock {
            since: Cell::new(None),
            part: Cell::new(FramePart::Other),
            spent: [const { Cell::new(Duration::ZERO) }; PARTS],
            expected: Cell::new(false),
        }
    };
}

/// Start this thread's clock in `part`, with nothing booked.
pub fn start(part: FramePart) {
    CLOCK.with(|clock| {
        clock
            .spent
            .iter()
            .for_each(|spent| spent.set(Duration::ZERO));
        clock.expected.set(false);
        clock.part.set(part);
        clock.since.set(Some(Instant::now()));
    });
}

/// Stop this thread's clock: marks cost next to nothing again.
pub fn stop() {
    CLOCK.with(|clock| clock.since.set(None));
}

/// End the running part and start `part`. Returns the one that ended.
pub fn switch(part: FramePart) -> FramePart {
    CLOCK.with(|clock| {
        let before = clock.part.get();
        if let Some(since) = clock.since.get() {
            let now = Instant::now();
            let spent = &clock.spent[before as usize];
            spent.set(spent.get() + now.duration_since(since));
            clock.since.set(Some(now));
            clock.part.set(part);
        }
        before
    })
}

/// [`switch`] to `part` until the returned guard is dropped, then back to the part before.
#[must_use = "the part ends when this is dropped"]
pub fn within(part: FramePart) -> Within {
    Within(switch(part))
}

/// The end of [`within`].
pub struct Within(FramePart);

impl Drop for Within {
    fn drop(&mut self) {
        switch(self.0);
    }
}

/// This frame does something once that takes long and isn't a stutter: joining a world, reading a
/// resource pack, a new window size.
pub fn expect_a_long_frame() {
    CLOCK.with(|clock| clock.expected.set(true));
}

/// End the frame: what was booked since the last call (or [`start`]), and `part` goes on running
/// as the first of the next frame. `None` while this thread has no clock.
pub fn take(part: FramePart) -> Option<FrameTimes> {
    switch(part);
    CLOCK.with(|clock| {
        clock.since.get()?;
        Some(FrameTimes {
            parts: std::array::from_fn(|index| clock.spent[index].replace(Duration::ZERO)),
            expected: clock.expected.replace(false),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    fn spent(times: &FrameTimes, part: FramePart) -> Duration {
        times.parts[part as usize]
    }

    #[test]
    fn the_parts_are_in_the_order_of_the_list() {
        for (index, part) in FramePart::ALL.into_iter().enumerate() {
            assert_eq!(part as usize, index);
        }
    }

    #[test]
    fn every_moment_belongs_to_the_innermost_part() {
        let began = Instant::now();
        start(FramePart::Window);
        switch(FramePart::Tick);
        wait(20);
        {
            let _light = within(FramePart::Light);
            wait(40);
        }
        wait(20);
        let times = take(FramePart::Window).expect("the clock runs");
        let wall = began.elapsed();
        assert!(spent(&times, FramePart::Tick) >= Duration::from_millis(38));
        assert!(spent(&times, FramePart::Light) >= Duration::from_millis(39));
        assert_eq!(spent(&times, FramePart::Chunks), Duration::ZERO);
        // Nothing is counted twice, nothing is left out.
        assert!(times.total() <= wall && times.total() + Duration::from_millis(5) > wall);
        assert!(!times.expected);

        expect_a_long_frame();
        let next = take(FramePart::Window).expect("the clock runs");
        assert!(
            next.expected,
            "the mark belongs to the frame it was made in"
        );
        assert!(next.total() < Duration::from_millis(20), "{next:?}");
        assert!(!take(FramePart::Window).expect("the clock runs").expected);
        stop();
    }

    #[test]
    fn a_thread_without_a_clock_books_nothing() {
        let _chunks = within(FramePart::Chunks);
        assert_eq!(take(FramePart::Window), None);
        assert_eq!(switch(FramePart::Tick), FramePart::Other, "nothing moved");
    }

    /// `cargo test -p mc-core --release -- --ignored --nocapture cost_of_a_mark`
    #[test]
    #[ignore = "timing"]
    fn cost_of_a_mark() {
        const MARKS: u32 = 2_000_000;
        for running in [false, true] {
            if running {
                start(FramePart::Other);
            }
            let began = Instant::now();
            for _ in 0..MARKS {
                std::hint::black_box(switch(std::hint::black_box(FramePart::Tick)));
            }
            let each = began.elapsed().as_secs_f64() * 1e9 / f64::from(MARKS);
            println!("a mark with the clock running: {running}: {each:.1} ns");
        }
        stop();
    }
}
