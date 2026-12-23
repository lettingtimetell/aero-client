//! Keeps one device open for as long as it is wanted.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use mc_core::panic_scope::contain;

use super::{DeviceState, OpenError, Opened};

/// How often a running device is looked at.
const LOOK_EVERY: Duration = Duration::from_millis(250);
/// A device that has not called for so long is dead, whatever the system says.
const DEAD_AFTER: Duration = Duration::from_secs(3);
/// How long to wait before a device that is not there is tried again, and how often to look
/// whether the chosen one is back while another stands in for it.
const RETRY_EVERY: Duration = Duration::from_secs(3);

/// Opens a device by its name.
type Open<T> = Box<dyn Fn(&str) -> Result<Opened<T>, OpenError> + Send>;
/// Whether a device of this name is there.
type IsThere = Box<dyn Fn(&str) -> bool + Send>;

#[derive(Debug, Default)]
struct Wish {
    /// The device that is wanted; empty: the system's default. `None`: none.
    device: Option<String>,
    /// The keeper is gone.
    over: bool,
}

#[derive(Debug, Default)]
struct Shared {
    wish: Mutex<Wish>,
    changed: Condvar,
    state: Mutex<DeviceState>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The voice thread's side of a device that a thread of its own opens, watches and closes.
pub(crate) struct Keeper<T> {
    shared: Arc<Shared>,
    opened: Receiver<T>,
    /// Still to be started: the thread comes with the first wish.
    start: Option<(Open<T>, IsThere, Sender<T>)>,
    thread_name: &'static str,
}

impl<T: Send + 'static> Keeper<T> {
    pub(crate) fn new(
        thread_name: &'static str,
        open: impl Fn(&str) -> Result<Opened<T>, OpenError> + Send + 'static,
        is_there: impl Fn(&str) -> bool + Send + 'static,
    ) -> Keeper<T> {
        let (sender, opened) = mpsc::channel();
        Keeper {
            shared: Arc::default(),
            opened,
            start: Some((Box::new(open), Box::new(is_there), sender)),
            thread_name,
        }
    }

    /// Says which device is wanted now: `None` closes it, an empty name is the system's default.
    pub(crate) fn want(&mut self, device: Option<&str>) {
        {
            let mut wish = lock(&self.shared.wish);
            if wish.device.as_deref() == device {
                return;
            }
            wish.device = device.map(str::to_owned);
        }
        self.shared.changed.notify_all();
        if device.is_none() {
            return;
        }
        let Some((open, is_there, sender)) = self.start.take() else {
            return;
        };
        let shared = Arc::clone(&self.shared);
        let started = std::thread::Builder::new()
            .name(self.thread_name.to_owned())
            .spawn(move || {
                let kept = contain(|| keep(&shared, &open, &is_there, &sender));
                if kept.is_err() {
                    tracing::warn!("voice chat: a device's thread broke");
                    *lock(&shared.state) = DeviceState::Missing;
                }
            });
        if started.is_err() {
            *lock(&self.shared.state) = DeviceState::Missing;
        }
    }

    pub(crate) fn state(&self) -> DeviceState {
        lock(&self.shared.state).clone()
    }

    /// The end of a device that was opened since the last call. The one before it is dead.
    pub(crate) fn take(&self) -> Option<T> {
        self.opened.try_iter().last()
    }
}

impl<T> Drop for Keeper<T> {
    /// The thread closes the device and ends by itself: closing can take a while.
    fn drop(&mut self) {
        lock(&self.shared.wish).over = true;
        self.shared.changed.notify_all();
    }
}

/// An open device, for the thread that watches it.
struct Running {
    asked_for: String,
    instead: bool,
    signs: Arc<super::Signs>,
    calls: u32,
    called_at: Instant,
    looked_at: Instant,
    /// Dropping it closes the device.
    _stream: Box<dyn std::any::Any>,
}

/// Closes a device. The audio library can panic when the device goes away in the same moment.
fn close(running: &mut Option<Running>) {
    if contain(|| drop(running.take())).is_err() {
        tracing::debug!("voice chat: a device did not close cleanly");
    }
}

fn keep<T>(shared: &Shared, open: &Open<T>, is_there: &IsThere, sender: &Sender<T>) {
    let mut running: Option<Running> = None;
    // When to try again, after a device could not be opened.
    let mut retry: Option<(String, Instant)> = None;
    // What the log says already: a device that can't be opened is tried again every few seconds.
    let mut told: Option<OpenError> = None;
    loop {
        let device = {
            let wish = lock(&shared.wish);
            if wish.over {
                return;
            }
            wish.device.clone()
        };
        let now = Instant::now();
        let Some(device) = device else {
            close(&mut running);
            retry = None;
            *lock(&shared.state) = DeviceState::Closed;
            wait(shared, None, Duration::MAX);
            continue;
        };
        if let Some(open) = running.as_mut().filter(|open| open.asked_for == device) {
            let calls = open.signs.calls.load(Ordering::Relaxed);
            if calls != open.calls {
                open.calls = calls;
                open.called_at = now;
            }
            let dead = open.signs.broken.load(Ordering::Relaxed)
                || now.duration_since(open.called_at) > DEAD_AFTER;
            let back = open.instead && now.duration_since(open.looked_at) > RETRY_EVERY && {
                open.looked_at = now;
                is_there(&device)
            };
            if !dead && !back {
                wait(shared, Some(&device), LOOK_EVERY);
                continue;
            }
        } else if let Some((_, at)) = retry.as_ref().filter(|(name, _)| *name == device) {
            if let Some(left) = at.checked_duration_since(now) {
                wait(shared, Some(&device), left);
                continue;
            }
        }
        // Close the old one first: some devices can only be open once.
        close(&mut running);
        if retry.as_ref().is_none_or(|(name, _)| *name != device) {
            // Another try of the same one keeps what is said about it.
            *lock(&shared.state) = DeviceState::Opening;
        }
        let opened = contain(|| open(&device))
            .unwrap_or_else(|_| Err(OpenError::Missing("the audio library broke".to_owned())));
        let state = match opened {
            Ok(opened) => {
                told = None;
                let now = Instant::now();
                running = Some(Running {
                    asked_for: device,
                    instead: opened.instead,
                    signs: opened.signs,
                    calls: 0,
                    called_at: now,
                    looked_at: now,
                    _stream: opened.stream,
                });
                if sender.send(opened.end).is_err() {
                    return;
                }
                DeviceState::Open {
                    name: opened.name,
                    instead: opened.instead,
                }
            }
            Err(error) => {
                retry = Some((device, Instant::now() + RETRY_EVERY));
                if told.as_ref() != Some(&error) && error != OpenError::Disabled {
                    let thread = std::thread::current();
                    let which = thread.name().unwrap_or_default();
                    tracing::warn!("voice chat: {which} has no device: {error:?}");
                }
                let state = match &error {
                    OpenError::Missing(_) => DeviceState::Missing,
                    OpenError::Denied => DeviceState::Denied,
                    OpenError::Disabled => DeviceState::Disabled,
                };
                told = Some(error);
                state
            }
        };
        *lock(&shared.state) = state;
    }
}

/// Waits until something else than `device` is wanted, but no longer than `most`.
fn wait(shared: &Shared, device: Option<&str>, most: Duration) {
    let wish = lock(&shared.wish);
    let same = |wish: &mut Wish| !wish.over && wish.device.as_deref() == device;
    if most == Duration::MAX {
        drop(shared.changed.wait_while(wish, same));
    } else {
        drop(shared.changed.wait_timeout_while(wish, most, same));
    }
}

#[cfg(test)]
mod tests {
    use super::super::Signs;
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32};

    /// A device that notes when it closes, and may break then.
    struct Fake(Arc<AtomicU32>, bool);
    impl Drop for Fake {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
            assert!(!self.1, "breaks when it closes");
        }
    }

    struct World {
        keeper: Keeper<&'static str>,
        /// "Headset" is plugged in.
        plugged: Arc<AtomicBool>,
        open: Arc<AtomicU32>,
        signs: Arc<Mutex<Arc<Signs>>>,
    }

    fn world() -> World {
        let plugged = Arc::new(AtomicBool::new(true));
        let open = Arc::new(AtomicU32::new(0));
        let signs = Arc::new(Mutex::new(Arc::new(Signs::default())));
        let keeper = {
            let (plugged, open, signs) =
                (Arc::clone(&plugged), Arc::clone(&open), Arc::clone(&signs));
            let there = Arc::clone(&plugged);
            Keeper::new(
                "test-device",
                move |name| {
                    if name == "Locked" {
                        return Err(OpenError::Denied);
                    }
                    assert_ne!(name, "Cracked", "breaks when it opens");
                    let headset = name == "Headset" && plugged.load(Ordering::SeqCst);
                    assert_eq!(open.fetch_add(1, Ordering::SeqCst), 0, "one at a time");
                    let fresh = Arc::new(Signs::default());
                    *lock(&signs) = Arc::clone(&fresh);
                    let end = if headset { "Headset" } else { "Default" };
                    Ok(Opened {
                        end,
                        signs: fresh,
                        name: end.to_owned(),
                        instead: !headset && !name.is_empty(),
                        stream: Box::new(Fake(Arc::clone(&open), name == "Stuck")),
                    })
                },
                move |_| there.load(Ordering::SeqCst),
            )
        };
        World {
            keeper,
            plugged,
            open,
            signs,
        }
    }

    impl World {
        /// Waits until the keeper has this state, calling as a living device does.
        fn until(&self, what: &str, state: impl Fn(&DeviceState) -> bool) {
            let start = Instant::now();
            while !state(&self.keeper.state()) {
                assert!(
                    start.elapsed() < Duration::from_secs(20),
                    "{what}: {:?}",
                    self.keeper.state()
                );
                lock(&self.signs).called(1);
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    fn open_as(name: &str, instead: bool) -> impl Fn(&DeviceState) -> bool + '_ {
        move |state| {
            *state
                == DeviceState::Open {
                    name: name.to_owned(),
                    instead,
                }
        }
    }

    #[test]
    fn opens_what_is_wanted_and_closes_it_after() {
        let mut world = world();
        assert_eq!(world.keeper.state(), DeviceState::Closed);
        assert!(world.keeper.take().is_none());
        world.keeper.want(Some("Headset"));
        world.until("the headset", open_as("Headset", false));
        assert_eq!(world.keeper.take(), Some("Headset"));
        assert!(world.keeper.take().is_none());
        world.keeper.want(Some(""));
        world.until("the default", open_as("Default", false));
        assert_eq!(world.keeper.take(), Some("Default"));
        world.keeper.want(Some("Locked"));
        world.until("a locked one", |state| *state == DeviceState::Denied);
        assert_eq!(world.open.load(Ordering::SeqCst), 0);
        world.keeper.want(None);
        world.until("none", |state| *state == DeviceState::Closed);
        let open = Arc::clone(&world.open);
        world.keeper.want(Some(""));
        world.until("the default again", open_as("Default", false));
        drop(world);
        let start = Instant::now();
        while open.load(Ordering::SeqCst) > 0 {
            assert!(start.elapsed() < Duration::from_secs(20), "still open");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_device_that_goes_away_is_replaced_until_it_is_back() {
        let mut world = world();
        world.keeper.want(Some("Headset"));
        world.until("the headset", open_as("Headset", false));
        world.plugged.store(false, Ordering::SeqCst);
        lock(&world.signs).broken.store(true, Ordering::SeqCst);
        world.until("the default instead", open_as("Default", true));
        assert_eq!(world.keeper.take(), Some("Default"));
        world.plugged.store(true, Ordering::SeqCst);
        world.until("the headset again", open_as("Headset", false));
        assert_eq!(world.keeper.take(), Some("Headset"));
    }

    #[test]
    fn a_library_that_breaks_is_asked_again() {
        let mut world = world();
        world.keeper.want(Some("Cracked"));
        world.until("a broken one", |state| *state == DeviceState::Missing);
        world.keeper.want(Some("Stuck"));
        world.until("one that breaks later", open_as("Default", true));
        world.keeper.want(Some("Headset"));
        world.until("the headset", open_as("Headset", false));
        assert_eq!(world.keeper.take(), Some("Headset"));
        assert_eq!(world.open.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_device_that_falls_silent_is_opened_again() {
        let mut world = world();
        world.keeper.want(Some(""));
        world.until("the default", open_as("Default", false));
        assert_eq!(world.keeper.take(), Some("Default"));
        // No calls from now on.
        let start = Instant::now();
        while world.keeper.take().is_none() {
            assert!(start.elapsed() < Duration::from_secs(20), "never again");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(start.elapsed() > DEAD_AFTER / 2);
    }
}
