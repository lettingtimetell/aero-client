//! How often the open menu is laid out again. Laying it out takes a good part of a fast frame, and
//! most frames would only draw the very same menu: while nothing in it moves the last layout is
//! drawn again, over the glass, which follows the game in every frame.
//!
//! A click or a key is answered in its own frame. What moves (an animation, the pointer) is laid
//! out up to [`MOVING`] apart, more often than any screen shows it. A menu that came out the same
//! twice in a row is looked at again every [`STILL`], for what changes by itself: a blinking caret,
//! a level meter, a note that runs out.

use std::time::{Duration, Instant};

/// The shortest time between two layouts of a menu in motion.
pub const MOVING: Duration = Duration::from_millis(2);
/// The longest time a menu that stands still goes without a new layout.
pub const STILL: Duration = Duration::from_millis(16);

/// When to lay the menu out next.
#[derive(Debug, Default)]
pub struct Pace {
    /// When it was laid out last.
    at: Option<Instant>,
    /// Something was pressed, or the window changed.
    woken: bool,
    /// The pointer moved since.
    pointer: bool,
    /// The last layout came out like the one before it.
    still: bool,
}

impl Pace {
    /// Something was pressed, or the window changed: the next frame lays the menu out.
    pub fn wake(&mut self) {
        self.woken = true;
    }

    /// The pointer moved.
    pub fn pointer_moved(&mut self) {
        self.pointer = true;
    }

    /// Whether the frame at `now` lays the menu out, or draws the last layout again.
    #[must_use]
    pub fn due(&self, now: Instant) -> bool {
        let gap = if self.still && !self.pointer {
            STILL
        } else {
            MOVING
        };
        self.woken
            || self
                .at
                .is_none_or(|at| now.saturating_duration_since(at) >= gap)
    }

    /// The menu was laid out at `now`, and it is not what the last layout was (`changed`).
    pub fn laid_out(&mut self, now: Instant, changed: bool) {
        *self = Pace {
            at: Some(now),
            woken: false,
            pointer: false,
            still: !changed,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_menu_in_motion_is_laid_out_often_and_a_still_one_now_and_then() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut pace = Pace::default();
        assert!(pace.due(at(0)), "the first frame");
        pace.laid_out(at(0), true);
        assert!(!pace.due(at(1)));
        assert!(pace.due(at(2)), "it moves");
        pace.laid_out(at(2), false);
        assert!(!pace.due(at(17)), "it stands still");
        assert!(pace.due(at(18)), "something may have changed by itself");
    }

    #[test]
    fn a_click_is_answered_at_once_and_the_pointer_soon() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut pace = Pace::default();
        pace.laid_out(at(0), false);
        assert!(!pace.due(at(3)));
        pace.pointer_moved();
        assert!(pace.due(at(3)));
        assert!(!pace.due(at(1)), "not in every frame");
        pace.wake();
        assert!(pace.due(at(0)));
        pace.laid_out(at(3), false);
        assert!(!pace.due(at(6)), "answered");
    }
}
