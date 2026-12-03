//! The calling thread's CPU cycles so far: a frame-time measurement aid that, unlike a clock, is
//! blind to the time the thread spent preempted by other programs or waiting.
//!
//! Windows' `QueryThreadCycleTime` counts the time-stamp counter's ticks while the thread runs,
//! so on a busy machine a frame's cycles still say how much work the frame was, where its wall
//! time also says how long other programs held the core.

/// The calling thread's cycle count so far, or `None` off Windows or if the call fails.
#[must_use]
pub fn current_thread_cycles() -> Option<u64> {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentThread() -> isize;
            fn QueryThreadCycleTime(thread: isize, cycles: *mut u64) -> i32;
        }
        let mut cycles = 0u64;
        // SAFETY: `GetCurrentThread` returns the calling thread's pseudo-handle, which is always
        // valid for that thread, and `cycles` is a live, writable `u64`.
        let ok = unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut cycles) };
        (ok != 0).then_some(cycles)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_thread_counts_cycles() {
        let Some(before) = current_thread_cycles() else {
            return;
        };
        let mut x = 1u64;
        for i in 0..1_000_000u64 {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(i);
        }
        std::hint::black_box(x);
        let after = current_thread_cycles().unwrap();
        assert!(after > before, "{before} -> {after}");
    }
}
