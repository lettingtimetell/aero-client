//! Whether UDP gets through: when to send a PING, and what a PONG says.
//!
//! - At the start a PING every 250 ms for 3 seconds; the first PONG means that both directions
//!   work.
//! - Then a PING every 5 seconds. One without an answer after a second is repeated every second,
//!   so that lost datagrams alone don't end UDP.
//! - Without a PONG for 10 seconds UDP counts as down. A PING every 10 seconds finds out when it
//!   works again.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

const COMING_UP: Duration = Duration::from_secs(3);
const COMING_UP_EVERY: Duration = Duration::from_millis(250);
const KEEP_UP_EVERY: Duration = Duration::from_secs(5);
const REPEAT_EVERY: Duration = Duration::from_secs(1);
const LOST_AFTER: Duration = Duration::from_secs(10);
const RETRY_EVERY: Duration = Duration::from_secs(10);
/// PINGs whose PONG still counts.
const REMEMBERED: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    ComingUp,
    Works,
    Down,
}

/// The state of one session's UDP.
#[derive(Debug)]
pub(crate) struct Link {
    phase: Phase,
    started: Instant,
    last_pong: Instant,
    /// The last PINGs and when they went out, the newest last.
    pings: VecDeque<(u32, Instant)>,
    /// A PONG has come since the last PING.
    answered: bool,
    next_id: u32,
    round_trip: Option<Duration>,
}

impl Link {
    pub(crate) fn new(now: Instant) -> Link {
        Link {
            phase: Phase::ComingUp,
            started: now,
            last_pong: now,
            pings: VecDeque::with_capacity(REMEMBERED),
            answered: false,
            next_id: 1,
            round_trip: None,
        }
    }

    /// Datagrams get through, both ways.
    pub(crate) fn works(&self) -> bool {
        self.phase == Phase::Works
    }

    /// Nothing gets through (any more).
    pub(crate) fn is_down(&self) -> bool {
        self.phase == Phase::Down
    }

    /// The way there and back, smoothed over the last PONGs.
    pub(crate) fn round_trip(&self) -> Option<Duration> {
        self.round_trip
    }

    /// The id of the PING that is due now, if one is.
    pub(crate) fn due(&mut self, now: Instant) -> Option<u32> {
        match self.phase {
            Phase::ComingUp if now.saturating_duration_since(self.started) >= COMING_UP => {
                self.phase = Phase::Down;
            }
            Phase::Works if now.saturating_duration_since(self.last_pong) >= LOST_AFTER => {
                self.phase = Phase::Down;
                self.round_trip = None;
            }
            _ => {}
        }
        let every = match self.phase {
            Phase::ComingUp => COMING_UP_EVERY,
            Phase::Works if self.answered => KEEP_UP_EVERY,
            Phase::Works => REPEAT_EVERY,
            Phase::Down => RETRY_EVERY,
        };
        let due = self
            .pings
            .back()
            .is_none_or(|(_, at)| now.saturating_duration_since(*at) >= every);
        due.then(|| self.ping(now))
    }

    /// The id for a PING that goes out now, whether one is due or not.
    pub(crate) fn ping(&mut self, now: Instant) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        if self.pings.len() == REMEMBERED {
            self.pings.pop_front();
        }
        self.pings.push_back((id, now));
        self.answered = false;
        id
    }

    /// A PONG came over UDP. False for one nobody asked for.
    pub(crate) fn on_pong(&mut self, id: u32, now: Instant) -> bool {
        let Some(at) = self.pings.iter().position(|(sent, _)| *sent == id) else {
            return false;
        };
        let took = now.saturating_duration_since(self.pings[at].1);
        // This one and older ones are settled; a copy of it says nothing new.
        self.pings.drain(..at);
        self.round_trip = Some(match self.round_trip {
            Some(before) => (before * 3 + took) / 4,
            None => took,
        });
        self.phase = Phase::Works;
        self.last_pong = now;
        self.answered = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// The times, in ms after the start, at which PINGs go out while nothing answers from `from`
    /// to `to`.
    fn pings(link: &mut Link, start: Instant, from: u64, to: u64) -> Vec<u64> {
        (from..to)
            .filter(|at| link.due(start + ms(*at)).is_some())
            .collect()
    }

    #[test]
    fn comes_up_with_the_first_pong() {
        let start = Instant::now();
        let mut link = Link::new(start);
        assert_eq!(link.due(start), Some(1));
        assert_eq!(link.due(start + ms(249)), None);
        assert_eq!(link.due(start + ms(250)), Some(2));
        assert!(!link.works());
        assert!(!link.on_pong(3, start + ms(255)), "nobody asked");
        assert!(link.on_pong(2, start + ms(260)));
        assert!(link.works());
        assert_eq!(link.round_trip(), Some(ms(10)));
        // The first PING's answer comes late and is no news.
        assert!(!link.on_pong(1, start + ms(270)));
        // From now on every 5 seconds, while they are answered.
        assert!(pings(&mut link, start, 260, 5_250).is_empty());
        assert_eq!(link.due(start + ms(5_250)), Some(3));
        assert!(link.on_pong(3, start + ms(5_290)));
        assert!(pings(&mut link, start, 5_290, 10_250).is_empty());
        assert_eq!(link.round_trip(), Some(ms(17) + Duration::from_micros(500)));
    }

    #[test]
    fn gives_up_after_three_seconds_and_keeps_trying() {
        let start = Instant::now();
        let mut link = Link::new(start);
        let sent = pings(&mut link, start, 0, 25_000);
        let mut expected: Vec<u64> = (0..12).map(|n| n * 250).collect();
        expected.extend([12_750, 22_750]);
        assert_eq!(sent, expected);
        assert!(link.is_down());
        let id = link.ping(start + ms(25_000));
        assert!(link.on_pong(id, start + ms(25_030)));
        assert!(link.works());
        assert!(!link.is_down());
    }

    #[test]
    fn a_lost_answer_is_asked_for_again_every_second() {
        let start = Instant::now();
        let mut link = Link::new(start);
        let id = link.due(start).expect("the first PING");
        assert!(link.on_pong(id, start));
        let sent = pings(&mut link, start, 0, 30_000);
        assert_eq!(sent, [5_000, 6_000, 7_000, 8_000, 9_000, 19_000, 29_000]);
        assert!(link.is_down());
        assert_eq!(link.round_trip(), None);
    }

    #[test]
    fn one_answer_among_many_is_enough() {
        let start = Instant::now();
        let mut link = Link::new(start);
        let id = link.due(start).expect("the first PING");
        assert!(link.on_pong(id, start));
        for second in 1..120u64 {
            let now = start + ms(second * 1000);
            if let Some(id) = link.due(now) {
                // Only every fourth PING comes back.
                if id % 4 == 0 {
                    assert!(link.on_pong(id, now + ms(20)));
                }
            }
            assert!(link.works(), "after {second} s");
        }
    }
}
