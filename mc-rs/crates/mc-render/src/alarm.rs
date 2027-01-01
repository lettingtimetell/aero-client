//! A wait that ends at a point in time, or earlier when another thread rings.
//!
//! The ordinary waits with a time limit (a channel's, a condition variable's) wake up to 15 ms late
//! on Windows, where a sleeping thread that only looks around now and then notices the other
//! thread late. This one waits for both at once, on a high-resolution timer, without keeping the
//! processor busy.

use std::sync::Arc;
use std::time::{Duration, Instant};

/// Cloned for the thread that rings.
#[derive(Debug, Clone)]
pub(crate) struct Alarm(Arc<system::Alarm>);

impl Alarm {
    /// `None` where the system has no such timer (before Windows 10, 1803).
    pub(crate) fn new() -> Option<Self> {
        system::Alarm::new().map(|alarm| Self(Arc::new(alarm)))
    }

    /// End the wait running now, or else the next one.
    pub(crate) fn ring(&self) {
        self.0.ring();
    }

    /// Wait until `until`, or until the other thread rings. May also return early for no reason.
    pub(crate) fn wait_until(&self, until: Instant) {
        let left = until.saturating_duration_since(Instant::now());
        if left > Duration::ZERO {
            self.0.wait(left);
        }
    }
}

#[cfg(windows)]
mod system {
    use std::time::Duration;

    const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 2;
    const TIMER_ALL_ACCESS: u32 = 0x1F_0003;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateEventW(security: *const u8, manual: i32, set: i32, name: *const u16) -> isize;
        fn SetEvent(event: isize) -> i32;
        fn CreateWaitableTimerExW(
            security: *const u8,
            name: *const u16,
            flags: u32,
            access: u32,
        ) -> isize;
        fn SetWaitableTimer(
            timer: isize,
            due: *const i64,
            period: i32,
            routine: *const u8,
            argument: *const u8,
            resume: i32,
        ) -> i32;
        fn WaitForMultipleObjects(count: u32, handles: *const isize, all: i32, ms: u32) -> u32;
        fn CloseHandle(handle: isize) -> i32;
    }

    /// An event that resets itself, and a timer that resets itself.
    #[derive(Debug)]
    pub(super) struct Alarm {
        bell: isize,
        timer: isize,
    }

    impl Alarm {
        pub(super) fn new() -> Option<Self> {
            // SAFETY: no security attributes and no name, which both calls allow; the handles
            // are owned by the value and closed when it is dropped.
            unsafe {
                let bell = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
                if bell == 0 {
                    return None;
                }
                let timer = CreateWaitableTimerExW(
                    std::ptr::null(),
                    std::ptr::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS,
                );
                if timer == 0 {
                    CloseHandle(bell);
                    return None;
                }
                Some(Self { bell, timer })
            }
        }

        pub(super) fn ring(&self) {
            // SAFETY: the event lives as long as `self`.
            unsafe { SetEvent(self.bell) };
        }

        pub(super) fn wait(&self, left: Duration) {
            // In steps of 100 ns; negative: from now.
            let due = -i64::try_from(left.as_nanos() / 100)
                .unwrap_or(i64::MAX)
                .max(1);
            // The timer ends the wait. Should it fail to, this does.
            let at_most = u32::try_from(left.as_millis()).map_or(1000, |ms| ms.min(1000)) + 20;
            // SAFETY: both handles live as long as `self`, `due` outlives the call that reads
            // it, and no completion routine is given.
            unsafe {
                if SetWaitableTimer(self.timer, &due, 0, std::ptr::null(), std::ptr::null(), 0) != 0
                {
                    WaitForMultipleObjects(2, [self.bell, self.timer].as_ptr(), 0, at_most);
                }
            }
        }
    }

    impl Drop for Alarm {
        fn drop(&mut self) {
            // SAFETY: created in `new`, closed only here.
            unsafe {
                CloseHandle(self.timer);
                CloseHandle(self.bell);
            }
        }
    }
}

/// Elsewhere a condition variable is precise enough.
#[cfg(not(windows))]
mod system {
    use std::sync::{Condvar, Mutex, PoisonError};
    use std::time::Duration;

    #[derive(Debug, Default)]
    pub(super) struct Alarm {
        rung: Mutex<bool>,
        bell: Condvar,
    }

    impl Alarm {
        #[allow(clippy::unnecessary_wraps)] // Windows may have none.
        pub(super) fn new() -> Option<Self> {
            Some(Self::default())
        }

        pub(super) fn ring(&self) {
            *self.rung.lock().unwrap_or_else(PoisonError::into_inner) = true;
            self.bell.notify_one();
        }

        pub(super) fn wait(&self, left: Duration) {
            let rung = self.rung.lock().unwrap_or_else(PoisonError::into_inner);
            let (mut rung, _) = self
                .bell
                .wait_timeout_while(rung, left, |rung| !*rung)
                .unwrap_or_else(PoisonError::into_inner);
            *rung = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_wakes_at_the_time_and_not_much_later() {
        let Some(alarm) = Alarm::new() else {
            return;
        };
        let mut late = Vec::new();
        for wait_us in [400, 1500, 3000, 7000] {
            for _ in 0..5 {
                let until = Instant::now() + Duration::from_micros(wait_us);
                while Instant::now() < until {
                    alarm.wait_until(until);
                }
                late.push(until.elapsed());
            }
        }
        late.sort();
        // The median: a busy machine may hold a thread up now and then.
        let median = late[late.len() / 2];
        assert!(median < Duration::from_millis(3), "late by {late:?}");
    }

    #[test]
    fn ringing_ends_the_wait_even_when_it_came_first() {
        let Some(alarm) = Alarm::new() else {
            return;
        };
        let far = || Instant::now() + Duration::from_millis(900);
        let ringer = alarm.clone();
        let started = Instant::now();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            ringer.ring();
        });
        alarm.wait_until(far());
        thread.join().expect("the other thread");
        alarm.ring();
        alarm.wait_until(far());
        assert!(started.elapsed() < Duration::from_millis(600));

        // A ring counts once, and a time that is over isn't waited for.
        let until = Instant::now() + Duration::from_millis(20);
        while Instant::now() < until {
            alarm.wait_until(until);
        }
        alarm.wait_until(started);
    }
}
