//! The cap that the operating system enforces on the game's memory, for a leak that outruns
//! everything the game does about it.
//!
//! On Windows the process puts itself into a job object whose only limit is the memory it may
//! commit ([`set`]). Past it Windows refuses the allocation, so the worst case is the game and
//! never the PC. Programs the game starts are not in the job (`SILENT_BREAKAWAY_OK`): an updater
//! or a restarted game is not limited by it.
//!
//! **A refused allocation must not be the end by itself.** Rust's own allocations end the process
//! when they fail, and graphics drivers and system libraries take a refusal badly. So the cap has
//! a **reserve**: the first time it is hit it moves up by that much ([`raise`]), which gives the
//! game room to leave the world in good order. Two sides do that:
//! - the watch thread, which waits on the job's own messages ([`wait`]) and also raises the cap
//!   when the game comes close to it;
//! - the game's allocator, for the moment between two looks: before mimalloc gives up on a refused
//!   allocation it asks for memory to be freed (`mi_register_deferred_free` with `force`) and
//!   tries once more. That call raises the cap. Nothing is put around the allocator, so an
//!   allocation that succeeds costs what it always cost.
//!
//! Elsewhere the system has no such cap; there the watch thread alone keeps the limit.

use std::time::Duration;

/// Why [`wait`] returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Woken {
    /// Windows refused an allocation because of the cap. It says so only the first time.
    CapHit,
    /// [`wake`] was called, or the allocator raised the cap.
    Called,
    /// The time was up.
    Time,
}

/// Ready the cap for this process: its job object, whose messages [`wait`] waits for, and the
/// allocator's second try. The cap itself is off until [`set`]. Call it once, from the watch
/// thread. `Err` says why there can be no cap here (the watch works without).
///
/// # Errors
/// Windows's own error text when it refuses the job, for example because a tool that started the
/// game put it into one that allows no other.
pub fn install() -> Result<(), String> {
    #[cfg(windows)]
    {
        job::install()
    }
    #[cfg(not(windows))]
    {
        Err("only Windows has one".to_owned())
    }
}

/// Let the process commit at most `cap` bytes (`None`: as much as it likes), and `reserve` more
/// the first time it hits that ([`raise`]). Sets the cap back down after a raise.
pub fn set(cap: Option<u64>, reserve: u64) {
    #[cfg(windows)]
    job::set(cap, reserve);
    #[cfg(not(windows))]
    let _ = (cap, reserve);
}

/// Move the cap up by its reserve, once until the next [`set`]. Whether it is raised now.
pub fn raise() -> bool {
    #[cfg(windows)]
    {
        job::raise()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// [`set`] and [`raise`] in one step, for a game that is close to the cap: whatever the cap is
/// now, it is `cap` and its `reserve` afterwards, and raised.
pub fn raise_from(cap: u64, reserve: u64) {
    #[cfg(windows)]
    job::raise_from(cap, reserve);
    #[cfg(not(windows))]
    let _ = (cap, reserve);
}

/// Whether the cap has been raised since the last [`set`].
#[must_use]
pub fn raised() -> bool {
    #[cfg(windows)]
    {
        job::raised()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// What the process may commit at the moment, raise included; `None` without a cap.
#[must_use]
pub fn current() -> Option<u64> {
    #[cfg(windows)]
    {
        job::current()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Wait up to `time` for something to do. For the watch thread only.
#[must_use]
pub fn wait(time: Duration) -> Woken {
    #[cfg(windows)]
    {
        job::wait(time)
    }
    #[cfg(not(windows))]
    {
        elsewhere::wait(time)
    }
}

/// End the watch thread's [`wait`] now.
pub fn wake() {
    #[cfg(windows)]
    job::wake();
    #[cfg(not(windows))]
    elsewhere::wake();
}

/// End the process at once with `code`, without running anything else of it: for a game that no
/// longer reacts while its memory grows.
pub fn end_process(code: u32) -> ! {
    #[cfg(windows)]
    job::end_process(code);
    #[cfg(not(windows))]
    std::process::exit(code as i32 & 0xFF)
}

/// Commit and use `bytes` of memory past the game's allocator, the way a driver or a library
/// does, and never give it back. For tests of the memory limit. Whether the system gave it.
pub fn take_outside_the_allocator(bytes: usize) -> bool {
    #[cfg(windows)]
    {
        job::take_outside_the_allocator(bytes)
    }
    #[cfg(not(windows))]
    {
        std::mem::forget(vec![1_u8; bytes]);
        true
    }
}

/// The watch thread's clock where there is no job to wait on.
#[cfg(not(windows))]
mod elsewhere {
    use super::Woken;
    use std::sync::{Condvar, Mutex, PoisonError};
    use std::time::Duration;

    static CALLED: Mutex<bool> = Mutex::new(false);
    static CALL: Condvar = Condvar::new();

    pub(super) fn wait(time: Duration) -> Woken {
        let called = CALLED.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut called, _) = CALL
            .wait_timeout_while(called, time, |called| !*called)
            .unwrap_or_else(PoisonError::into_inner);
        if std::mem::take(&mut *called) {
            Woken::Called
        } else {
            Woken::Time
        }
    }

    pub(super) fn wake() {
        *CALLED.lock().unwrap_or_else(PoisonError::into_inner) = true;
        CALL.notify_all();
    }
}

#[cfg(windows)]
mod job {
    use super::Woken;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
    use std::time::Duration;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        per_process_user_time: i64,
        per_job_user_time: i64,
        flags: u32,
        minimum_working_set: usize,
        maximum_working_set: usize,
        active_processes: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    /// `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`.
    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io_counters: [u64; 6],
        process_memory: usize,
        job_memory: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(std::mem::size_of::<ExtendedLimits>() == 144);

    #[repr(C)]
    struct CompletionPort {
        key: *mut c_void,
        port: isize,
    }

    const LIMIT_PROCESS_MEMORY: u32 = 0x0000_0100;
    const LIMIT_SILENT_BREAKAWAY_OK: u32 = 0x0000_1000;
    const INFO_COMPLETION_PORT: i32 = 7;
    const INFO_EXTENDED_LIMITS: i32 = 9;
    /// The job's message that a process asked for more than its limit.
    const MESSAGE_PROCESS_MEMORY_LIMIT: u32 = 9;
    /// Our own message, far from the job's numbers.
    const MESSAGE_CALLED: u32 = 0x4000_0000;
    const INVALID_HANDLE_VALUE: isize = -1;
    const MEM_COMMIT_RESERVE: u32 = 0x3000;
    const PAGE_READWRITE: u32 = 4;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn CreateJobObjectW(security: *const c_void, name: *const u16) -> isize;
        fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
        fn SetInformationJobObject(job: isize, class: i32, info: *const c_void, size: u32) -> i32;
        fn CreateIoCompletionPort(file: isize, port: isize, key: usize, threads: u32) -> isize;
        fn GetQueuedCompletionStatus(
            port: isize,
            bytes: *mut u32,
            key: *mut usize,
            overlapped: *mut *mut c_void,
            milliseconds: u32,
        ) -> i32;
        fn PostQueuedCompletionStatus(
            port: isize,
            bytes: u32,
            key: usize,
            overlapped: *mut c_void,
        ) -> i32;
        fn CloseHandle(handle: isize) -> i32;
        fn TerminateProcess(process: isize, code: u32) -> i32;
        fn VirtualAlloc(address: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
    }

    /// The job this process is in; 0 until [`install`] (and after a refusal).
    static JOB: AtomicIsize = AtomicIsize::new(0);
    /// Where the job's messages and ours arrive; 0 until [`port`] is first asked for.
    static PORT: AtomicIsize = AtomicIsize::new(0);

    /// The cap in bytes, raise included; 0 is none.
    static CAP: AtomicU64 = AtomicU64::new(0);
    static RESERVE: AtomicU64 = AtomicU64::new(0);
    static RAISED: AtomicBool = AtomicBool::new(false);
    /// Held while the three above change. The allocator's side may come from any thread in the
    /// middle of an allocation, so nothing allocates while it is held.
    static CHANGING: AtomicBool = AtomicBool::new(false);

    struct Change;

    impl Change {
        fn begin() -> Self {
            while CHANGING
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                std::thread::yield_now();
            }
            Self
        }
    }

    impl Drop for Change {
        fn drop(&mut self) {
            CHANGING.store(false, Ordering::Release);
        }
    }

    /// The port for messages, made the first time; 0 when Windows gives none.
    fn port() -> isize {
        let port = PORT.load(Ordering::Acquire);
        if port != 0 {
            return port;
        }
        // SAFETY: a new port that belongs to no file; its handle is kept for the whole process.
        let made = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, 0, 0, 1) };
        match PORT.compare_exchange(0, made, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => made,
            Err(other) => {
                // SAFETY: the port made above, which another thread was faster with and nobody
                // else has seen.
                unsafe { CloseHandle(made) };
                other
            }
        }
    }

    pub(super) fn install() -> Result<(), String> {
        // SAFETY: an unnamed job with default security; its handle is kept for the whole process,
        // so the job lives as long as it does.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job == 0 {
            return Err(refusal("creating the job"));
        }
        // Without a limit first: joining changes nothing until `set`.
        if !apply(job, 0) {
            return Err(refusal("setting up the job"));
        }
        let port = port();
        if port != 0 {
            let messages = CompletionPort {
                key: std::ptr::null_mut(),
                port,
            };
            // SAFETY: the structure this class takes, with a live port. Without messages the watch
            // thread's own looks remain, so a refusal is no error.
            unsafe {
                SetInformationJobObject(
                    job,
                    INFO_COMPLETION_PORT,
                    std::ptr::from_ref(&messages).cast(),
                    std::mem::size_of::<CompletionPort>() as u32,
                )
            };
        }
        // SAFETY: this process joins a job that it owns. A process that is in a job already gets
        // this one nested inside it.
        if unsafe { AssignProcessToJobObject(job, GetCurrentProcess()) } == 0 {
            return Err(refusal("joining the job"));
        }
        JOB.store(job, Ordering::Release);
        #[cfg(feature = "mimalloc")]
        allocator::ask_before_giving_up();
        Ok(())
    }

    fn refusal(what: &str) -> String {
        format!("{what}: {}", std::io::Error::last_os_error())
    }

    /// Give the job `cap` bytes per process (0: no limit).
    fn apply(job: isize, cap: u64) -> bool {
        let mut limits = ExtendedLimits::default();
        limits.basic.flags = LIMIT_SILENT_BREAKAWAY_OK;
        if cap != 0 {
            limits.basic.flags |= LIMIT_PROCESS_MEMORY;
            limits.process_memory = usize::try_from(cap).unwrap_or(usize::MAX);
        }
        // SAFETY: the structure this class takes and its size; the job's handle is live.
        let ok = unsafe {
            SetInformationJobObject(
                job,
                INFO_EXTENDED_LIMITS,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of::<ExtendedLimits>() as u32,
            )
        };
        ok != 0
    }

    pub(super) fn set(cap: Option<u64>, reserve: u64) {
        let job = JOB.load(Ordering::Acquire);
        if job == 0 {
            return;
        }
        let cap = cap.unwrap_or(0);
        let _changing = Change::begin();
        if apply(job, cap) {
            CAP.store(cap, Ordering::Relaxed);
            RESERVE.store(reserve, Ordering::Relaxed);
            RAISED.store(false, Ordering::Release);
        }
    }

    pub(super) fn raise() -> bool {
        let job = JOB.load(Ordering::Acquire);
        if job == 0 {
            return false;
        }
        let _changing = Change::begin();
        let cap = CAP.load(Ordering::Relaxed);
        if cap == 0 {
            return false;
        }
        if !RAISED.load(Ordering::Acquire) {
            let raised = cap.saturating_add(RESERVE.load(Ordering::Relaxed));
            if !apply(job, raised) {
                return false;
            }
            CAP.store(raised, Ordering::Relaxed);
            RAISED.store(true, Ordering::Release);
            wake();
        }
        true
    }

    pub(super) fn raise_from(cap: u64, reserve: u64) {
        let job = JOB.load(Ordering::Acquire);
        if job == 0 {
            return;
        }
        let _changing = Change::begin();
        let raised = cap.saturating_add(reserve);
        if apply(job, raised) {
            CAP.store(raised, Ordering::Relaxed);
            RESERVE.store(reserve, Ordering::Relaxed);
            RAISED.store(true, Ordering::Release);
        }
    }

    pub(super) fn raised() -> bool {
        RAISED.load(Ordering::Acquire)
    }

    pub(super) fn current() -> Option<u64> {
        Some(CAP.load(Ordering::Relaxed)).filter(|cap| *cap != 0)
    }

    pub(super) fn wait(time: Duration) -> Woken {
        let port = port();
        if port == 0 {
            std::thread::sleep(time);
            return Woken::Time;
        }
        let ends = std::time::Instant::now() + time;
        loop {
            let left = ends.saturating_duration_since(std::time::Instant::now());
            let milliseconds = u32::try_from(left.as_millis()).unwrap_or(u32::MAX - 1);
            let (mut message, mut key, mut overlapped) = (0_u32, 0_usize, std::ptr::null_mut());
            // SAFETY: a live port and three out-parameters. The job's messages carry a process id
            // where files have a structure; it is never followed.
            let ok = unsafe {
                GetQueuedCompletionStatus(
                    port,
                    &mut message,
                    &mut key,
                    &mut overlapped,
                    milliseconds,
                )
            };
            if ok == 0 {
                return Woken::Time;
            }
            match message {
                MESSAGE_PROCESS_MEMORY_LIMIT => return Woken::CapHit,
                MESSAGE_CALLED => return Woken::Called,
                // The job also reports processes that start and end.
                _ => {}
            }
        }
    }

    pub(super) fn wake() {
        // Also from the allocator's side, in the middle of an allocation: the port exists by then.
        let port = port();
        if port != 0 {
            // SAFETY: a live port; the message carries no pointer.
            unsafe { PostQueuedCompletionStatus(port, MESSAGE_CALLED, 0, std::ptr::null_mut()) };
        }
    }

    pub(super) fn end_process(code: u32) -> ! {
        // SAFETY: ends this process; the call does not return for the calling process.
        unsafe { TerminateProcess(GetCurrentProcess(), code) };
        std::process::abort()
    }

    pub(super) fn take_outside_the_allocator(bytes: usize) -> bool {
        // SAFETY: a new range of this process, written within its bounds and never freed.
        unsafe {
            let start = VirtualAlloc(
                std::ptr::null_mut(),
                bytes,
                MEM_COMMIT_RESERVE,
                PAGE_READWRITE,
            );
            if start.is_null() {
                return false;
            }
            for offset in (0..bytes).step_by(4096) {
                start.cast::<u8>().add(offset).write_volatile(1);
            }
        }
        true
    }

    /// The game's allocator asks for memory before it gives up on an allocation.
    #[cfg(feature = "mimalloc")]
    mod allocator {
        use super::{Ordering, CAP, RESERVE};
        use libmimalloc_sys as _;
        use std::ffi::c_void;

        const ERROR_COMMITMENT_LIMIT: u32 = 1455;

        type DeferredFree = extern "C" fn(force: bool, heartbeat: u64, argument: *mut c_void);

        extern "C" {
            /// Registers the function mimalloc calls now and then so that a program can free
            /// memory it has put off freeing: with `force` when everything possible is to be
            /// freed, which includes the moment before it tries a refused allocation again.
            fn mi_register_deferred_free(function: DeferredFree, argument: *mut c_void);
        }

        #[link(name = "kernel32")]
        extern "system" {
            fn GetLastError() -> u32;
        }

        extern "C" fn memory_wanted(force: bool, _heartbeat: u64, _argument: *mut c_void) {
            if force {
                raise_if_refused();
            }
        }

        pub(super) fn ask_before_giving_up() {
            // SAFETY: a function of the documented signature that lives as long as the process.
            // It may come from any thread in the middle of an allocation and while a thread ends:
            // it allocates nothing and uses no thread-local storage.
            unsafe { mi_register_deferred_free(memory_wanted, std::ptr::null_mut()) };
        }

        /// Raise the cap if the cap is why memory is wanted.
        fn raise_if_refused() {
            let cap = CAP.load(Ordering::Relaxed);
            if cap == 0 {
                return;
            }
            // Raised already, or by another thread at this moment: the reserve is for this
            // allocation too.
            if !super::raised() {
                // SAFETY: reads this thread's last error, which mimalloc's refused request set.
                let refused = unsafe { GetLastError() } == ERROR_COMMITMENT_LIMIT;
                let committed = crate::w21_mb::process_memory().map_or(0, |memory| memory.private);
                // The same question comes with every full collect (when a world is left, when a
                // thread ends). Then the cap is far away and nothing happens.
                let near = committed.saturating_add(RESERVE.load(Ordering::Relaxed) / 2) >= cap;
                if !near && !(refused && committed >= cap / 2) {
                    return;
                }
            }
            super::raise();
        }
    }
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn a_call_ends_the_wait() {
        wake();
        assert_eq!(wait(Duration::from_secs(5)), Woken::Called);
        assert_eq!(wait(Duration::from_millis(1)), Woken::Time);
    }
}
