//! Work on a thread of its own that no frame may wait for.
//!
//! A graphics driver compiles every shader it has not kept from an earlier start, and the
//! ray-traced passes take it seconds. [`Making`] has that done while the game goes on.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

/// Something a thread is making, until [`Making::take`] hands it over.
///
/// Dropping it waits for the thread, which can be deep inside the graphics driver: the game must
/// not end around it. Work in several steps asks [`Wanted::still`] between them, so that it is a
/// short wait.
#[derive(Debug)]
pub(super) struct Making<T> {
    made: mpsc::Receiver<Result<T, String>>,
    dropped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Tells the thread whether its work is still wanted.
#[derive(Debug)]
pub(super) struct Wanted(Arc<AtomicBool>);

impl Wanted {
    /// `None` once nobody waits for the work any more: end it there (`?`).
    pub(super) fn still(&self) -> Option<()> {
        (!self.0.load(Ordering::Relaxed)).then_some(())
    }
}

impl<T: Send + 'static> Making<T> {
    /// Starts `work`; it may return `None` when it finds itself unwanted. A panic in it (a lost
    /// graphics device) is an error to [`Self::take`].
    pub(super) fn start(
        work: impl FnOnce(&Wanted) -> Option<Result<T, String>> + Send + 'static,
    ) -> Making<T> {
        let (send, made) = mpsc::channel();
        let dropped = Arc::new(AtomicBool::new(false));
        let wanted = Wanted(Arc::clone(&dropped));
        let failed = send.clone();
        let thread = std::thread::Builder::new()
            .name("mc-render making".to_owned())
            .spawn(move || {
                let made = mc_core::panic_scope::contain(|| work(&wanted));
                let made = made.unwrap_or_else(|_| Some(Err("the graphics driver failed".into())));
                if let Some(made) = made {
                    // Nobody may be there to take it any more.
                    let _ = send.send(made);
                }
            });
        let thread = thread
            .map_err(|error| failed.send(Err(format!("no thread for it: {error}"))))
            .ok();
        Making {
            made,
            dropped,
            thread,
        }
    }

    /// What was made, once it is there: handed over once. `wait`: waits for it.
    pub(super) fn take(&self, wait: bool) -> Option<Result<T, String>> {
        let ended = || Some(Err("the thread ended without it".to_owned()));
        if wait {
            self.made.recv().map_or_else(|_| ended(), Some)
        } else {
            match self.made.try_recv() {
                Ok(made) => Some(made),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => ended(),
            }
        }
    }
}

impl<T> Drop for Making<T> {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            // It caught its own panics.
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_is_handed_over_once_and_nobody_waits_for_it_unasked() {
        let (go, gate) = mpsc::channel::<()>();
        let making = Making::start(move |_| {
            gate.recv().ok()?;
            Some(Ok(7))
        });
        assert_eq!(making.take(false), None, "still at it");
        go.send(()).expect("the thread waits");
        assert_eq!(making.take(true), Some(Ok(7)));
        assert!(making.take(true).is_some_and(|again| again.is_err()));
    }

    #[test]
    fn work_that_fails_or_panics_is_an_error() {
        let failing = Making::<u32>::start(|_| Some(Err("rejected".to_owned())));
        assert_eq!(failing.take(true), Some(Err("rejected".to_owned())));
        let panicking = Making::<u32>::start(|_| panic!("the device is lost"));
        assert!(panicking.take(true).is_some_and(|made| made.is_err()));
    }

    #[test]
    fn dropping_it_ends_the_work_at_its_next_step() {
        let steps = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let (started, begun) = mpsc::channel();
        let counted = Arc::clone(&steps);
        let making = Making::<u32>::start(move |wanted| loop {
            counted.fetch_add(1, Ordering::Relaxed);
            let _ = started.send(());
            wanted.still()?;
            std::thread::sleep(std::time::Duration::from_millis(1));
        });
        begun.recv().expect("it started");
        drop(making);
        let at_the_end = steps.load(Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(steps.load(Ordering::Relaxed), at_the_end, "it is over");
    }
}
