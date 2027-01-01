//! The game's place among the programs that want the processor (Windows).
//!
//! While its window is in front, the game asks for the class "above normal", so that a browser, a
//! download or a virus scan doesn't take the processor in the middle of a frame. In the background
//! and minimized it is an ordinary program again. Never "high": that starves programs which record
//! or play sound. The terrain workers run below the game's own threads ([`below_the_game`]).
//!
//! A game that somebody started with another priority, or gave one in the Task Manager, keeps it.
//!
//! [`GAME_PRIORITY_ENV`] turns it off, or on whichever window is in front.

/// `0`: the priority is left alone. `1`: raised whether or not the window is in front, for tests
/// in a window nobody sees.
pub const GAME_PRIORITY_ENV: &str = "MC_GAME_PRIORITY";

/// [`GAME_PRIORITY_ENV`]: `None` when it isn't set.
fn forced() -> Option<bool> {
    static FORCED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *FORCED.get_or_init(|| {
        let value = std::env::var_os(GAME_PRIORITY_ENV)?;
        Some(value != "0")
    })
}

/// The priority of the game's process, as this shell last asked for it.
#[derive(Debug, Default)]
pub(crate) struct GamePriority {
    /// Whether the window was in front at the last call of [`Self::follow`].
    in_front: bool,
    /// The class is above normal because of us.
    raised: bool,
}

impl GamePriority {
    /// Called every frame: one comparison unless the window came to the front or left it.
    pub(crate) fn follow(&mut self, in_front: bool) {
        let in_front = forced().unwrap_or(in_front);
        if in_front == self.in_front {
            return;
        }
        self.in_front = in_front;
        if in_front {
            self.raised = system::change_class(system::NORMAL, system::ABOVE_NORMAL);
        } else if std::mem::take(&mut self.raised) {
            system::change_class(system::ABOVE_NORMAL, system::NORMAL);
        }
        tracing::debug!(in_front, raised = self.raised, "process priority");
    }
}

/// Let the calling thread run after the game's own ones when the processor is busy.
pub fn below_the_game() {
    if forced() != Some(false) {
        system::lower_this_thread();
    }
}

#[cfg(windows)]
mod system {
    /// `NORMAL_PRIORITY_CLASS`.
    pub(super) const NORMAL: u32 = 0x20;
    /// `ABOVE_NORMAL_PRIORITY_CLASS`.
    pub(super) const ABOVE_NORMAL: u32 = 0x8000;
    const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetPriorityClass(process: isize) -> u32;
        fn SetPriorityClass(process: isize, class: u32) -> i32;
        fn GetCurrentThread() -> isize;
        fn SetThreadPriority(thread: isize, priority: i32) -> i32;
        #[cfg(test)]
        fn GetThreadPriority(thread: isize) -> i32;
    }

    /// The process's priority class.
    pub(super) fn class() -> u32 {
        // SAFETY: the pseudo-handle of the calling process is always valid.
        unsafe { GetPriorityClass(GetCurrentProcess()) }
    }

    /// Give the process the class `to` if it has `from`; whether it did.
    pub(super) fn change_class(from: u32, to: u32) -> bool {
        // SAFETY: as in `class`.
        class() == from && unsafe { SetPriorityClass(GetCurrentProcess(), to) } != 0
    }

    pub(super) fn lower_this_thread() {
        // SAFETY: the pseudo-handle of the calling thread is always valid for that thread.
        // A refusal leaves the thread as it was.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    }

    #[cfg(test)]
    pub(super) fn this_thread() -> i32 {
        // SAFETY: as in `lower_this_thread`.
        unsafe { GetThreadPriority(GetCurrentThread()) }
    }
}

/// Elsewhere a program may not raise itself.
#[cfg(not(windows))]
mod system {
    pub(super) const NORMAL: u32 = 0;
    pub(super) const ABOVE_NORMAL: u32 = 1;

    pub(super) fn change_class(_from: u32, _to: u32) -> bool {
        false
    }

    pub(super) fn lower_this_thread() {}
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// One test: the class belongs to the whole process.
    #[test]
    fn the_class_follows_the_window_and_leaves_other_choices_alone() {
        if forced().is_some() {
            return;
        }
        let start = system::class();
        // The test runner itself may have been started with another class.
        if !system::change_class(start, system::NORMAL) {
            return;
        }
        let mut game = GamePriority::default();
        game.follow(false);
        assert_eq!(system::class(), system::NORMAL, "never in front yet");
        game.follow(true);
        assert_eq!(system::class(), system::ABOVE_NORMAL);
        game.follow(true);
        game.follow(false);
        assert_eq!(system::class(), system::NORMAL);

        // Somebody chose another one while the game was in front: it stays.
        const BELOW_NORMAL: u32 = 0x4000;
        game.follow(true);
        assert!(system::change_class(system::ABOVE_NORMAL, BELOW_NORMAL));
        game.follow(false);
        assert_eq!(system::class(), BELOW_NORMAL);
        game.follow(true);
        assert_eq!(system::class(), BELOW_NORMAL);
        game.follow(false);
        assert_eq!(system::class(), BELOW_NORMAL);
        system::change_class(BELOW_NORMAL, start);
    }

    #[test]
    fn a_terrain_worker_runs_below_the_game() {
        if forced().is_some() {
            return;
        }
        std::thread::spawn(|| {
            assert_eq!(system::this_thread(), 0);
            below_the_game();
            assert_eq!(system::this_thread(), -1);
        })
        .join()
        .expect("the worker");
        assert_eq!(system::this_thread(), 0, "only the calling thread changes");
    }
}
