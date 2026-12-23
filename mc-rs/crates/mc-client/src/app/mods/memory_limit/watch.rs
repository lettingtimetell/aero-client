//! The thread that watches the game's memory. It looks every two seconds, more often when
//! something moves, asks the rules ([`super::rules`]) what to do, writes the report into the log
//! and moves the system's cap.
//!
//! What touches the game is left to the game thread, between two frames ([`Watch::orders`]). A
//! frame costs it one compare ([`Watch::tell`]) and one load.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use mc_render::memory_limit::cap::{self, Woken};
use mc_render::memory_limit::look::{Card, Look, Reader};
use mc_render::memory_limit::{in_words, MemoryLimit, MIB};
use mc_render::w21_mr::graphics_use;

use super::note::{Entry, Note};
use super::report;
use super::rules::{Act, Cap, Game, Reason, Rules, Warning};

/// Test switch: `off` leaves only the system's cap, so that a test sees what it does by itself.
const REACTIONS_ENV: &str = "MC_MEMORY_REACTIONS";
/// Test switch: as if programs could commit only this many megabytes more, counted from the first
/// look, so that no test has to fill up a real PC.
const ROOM_ENV: &str = "MC_MEMORY_ROOM";

/// The exit code of a game that is ended at its cap (`STATUS_NO_MEMORY`).
const NO_MEMORY: u32 = 0xC000_0017;

/// The cap follows the figures in steps of this much.
const CAP_STEP: u64 = 64 * MIB;

/// Something for the game thread to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Order {
    /// [`Act::Warn`], [`Act::Leave`], [`Act::Settled`] or [`Act::Close`].
    pub act: Act,
    /// What the game used, and what it was allowed then.
    pub used: u64,
    pub limit: u64,
    /// The graphics memory in use and its budget.
    pub graphics: (u64, u64),
}

/// What the option on Video Settings shows of a running game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Status {
    pub ram: u64,
    pub auto: u64,
    /// `None` while the limit is off: nothing looks then.
    pub used: Option<u64>,
}

#[derive(Debug, Default)]
struct Shared {
    /// The option and what the game is doing ([`pack`]).
    state: AtomicU32,
    /// There are orders.
    waiting: AtomicBool,
    orders: Mutex<Vec<Order>>,
    /// The PC's memory, what Auto allows and what is in use; 0 while unknown.
    ram: AtomicU64,
    auto: AtomicU64,
    used: AtomicU64,
    /// For the report's list of graphics resources, until the game drops its device.
    device: Mutex<Option<wgpu::Device>>,
}

impl Shared {
    fn orders(&self) -> MutexGuard<'_, Vec<Order>> {
        self.orders.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn device(&self) -> MutexGuard<'_, Option<wgpu::Device>> {
        self.device.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn give(&self, order: Order) {
        self.orders().push(order);
        self.waiting.store(true, Ordering::Release);
    }
}

const OFF: u32 = 0xFFFF;
const IN_WORLD: u32 = 1 << 16;
const LOADING: u32 = 1 << 17;
const FOCUSED: u32 = 1 << 18;

/// The option and what the game is doing in one word.
pub(super) fn pack(setting: MemoryLimit, game: Game) -> u32 {
    let setting = match setting {
        MemoryLimit::Auto => 0,
        MemoryLimit::Gigabytes(gigabytes) => u32::from(gigabytes),
        MemoryLimit::Off => OFF,
    };
    let flag = |on: bool, bit: u32| if on { bit } else { 0 };
    setting
        | flag(game.in_world, IN_WORLD)
        | flag(game.loading, LOADING)
        | flag(game.focused, FOCUSED)
}

fn unpack(state: u32) -> (MemoryLimit, Game) {
    let setting = match state & OFF {
        0 => MemoryLimit::Auto,
        OFF => MemoryLimit::Off,
        gigabytes => MemoryLimit::Gigabytes(gigabytes as u16),
    };
    let game = Game {
        in_world: state & IN_WORLD != 0,
        loading: state & LOADING != 0,
        focused: state & FOCUSED != 0,
    };
    (setting, game)
}

/// The game thread's end of the watch.
#[derive(Debug)]
pub(super) struct Watch {
    shared: Arc<Shared>,
    /// What [`Self::tell`] said last.
    told: u32,
}

impl Watch {
    /// Watch from now on, on a thread that lives as long as the process. `state` is the first word
    /// for [`Self::tell`]. `None` when the thread cannot be started.
    pub(super) fn start(
        state: u32,
        card: Card,
        device: wgpu::Device,
        note: Arc<Note>,
    ) -> Option<Self> {
        let shared = Arc::new(Shared {
            state: AtomicU32::new(state),
            device: Mutex::new(Some(device)),
            ..Shared::default()
        });
        let reacts = std::env::var_os(REACTIONS_ENV).is_none_or(|value| value != "off");
        let theirs = Arc::clone(&shared);
        let started = std::thread::Builder::new()
            .name("memory watch".to_owned())
            .spawn(move || Watcher::new(theirs, note, reacts).run(card));
        if let Err(error) = started {
            tracing::warn!(%error, "no thread to watch the memory: there is no memory limit");
            return None;
        }
        Some(Self {
            shared,
            told: state,
        })
    }

    /// Without a thread, for tests of the game's side.
    #[cfg(test)]
    pub(super) fn idle(state: u32) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: AtomicU32::new(state),
                ..Shared::default()
            }),
            told: state,
        }
    }

    /// Leave an order as the thread does.
    #[cfg(test)]
    pub(super) fn give(&self, order: Order) {
        self.shared.give(order);
    }

    /// The word the thread reads now.
    #[cfg(test)]
    pub(super) fn state(&self) -> u32 {
        self.shared.state.load(Ordering::Acquire)
    }

    /// Once a frame: the option and what the game is doing. The thread looks at once when that
    /// changes.
    pub(super) fn tell(&mut self, state: u32) {
        if self.told != state {
            self.told = state;
            self.shared.state.store(state, Ordering::Release);
            cap::wake();
        }
    }

    /// Once a frame: what is to be done now, in this order.
    pub(super) fn orders(&self) -> Vec<Order> {
        if !self.shared.waiting.load(Ordering::Relaxed) {
            return Vec::new();
        }
        self.shared.waiting.store(false, Ordering::Relaxed);
        std::mem::take(&mut *self.shared.orders())
    }

    /// For Video Settings; `None` until the first look, and where the system says nothing.
    pub(super) fn status(&self) -> Option<Status> {
        let read = |value: &AtomicU64| value.load(Ordering::Relaxed);
        let ram = read(&self.shared.ram);
        (ram != 0).then(|| Status {
            ram,
            auto: read(&self.shared.auto),
            used: Some(read(&self.shared.used)).filter(|used| *used != 0),
        })
    }

    /// The graphics device, for the leak test.
    pub(super) fn device(&self) -> Option<wgpu::Device> {
        self.shared.device().clone()
    }

    /// The game drops its graphics device: so does the thread.
    pub(super) fn release_device(&self) {
        self.shared.device().take();
    }
}

/// The system's cap, kept where the rules want it.
#[derive(Debug, Default)]
struct Keeper {
    /// Whether the system has one for us; `None` before the first limit.
    there: Option<bool>,
    at: Option<Cap>,
}

impl Keeper {
    fn keep(&mut self, wanted: Option<Cap>) {
        let Some(wanted) = wanted else {
            self.at = None;
            // Whatever is there, a raised one too.
            if cap::current().is_some() {
                cap::set(None, 0);
            }
            return;
        };
        let there = *self.there.get_or_insert_with(|| match cap::install() {
            Ok(()) => true,
            Err(error) => {
                tracing::info!(error, "the memory limit works without a cap by the system");
                false
            }
        });
        let near =
            |at: Cap| at.commit.abs_diff(wanted.commit) < CAP_STEP && at.reserve == wanted.reserve;
        if there && (cap::raised() || !self.at.is_some_and(near)) {
            cap::set(Some(wanted.commit), wanted.reserve);
            self.at = Some(wanted);
        }
    }

    fn raise(&mut self, from: Cap) {
        if self.there == Some(true) {
            cap::raise_from(from.commit, from.reserve);
            self.at = None;
        }
    }
}

/// A PC with little memory left, for a test ([`ROOM_ENV`]).
struct SmallPc {
    /// Bytes.
    room: u64,
    /// What the game had committed at the first look.
    first: Option<u64>,
}

impl SmallPc {
    fn from_env() -> Option<Self> {
        let megabytes = std::env::var(ROOM_ENV).ok()?.parse::<u64>().ok()?;
        tracing::warn!(
            megabytes,
            "memory limit: as if the PC had only this much left"
        );
        Some(Self {
            room: megabytes * MIB,
            first: None,
        })
    }

    fn pretend(&mut self, look: &mut Look) {
        let first = *self.first.get_or_insert(look.committed);
        if let Some(pc) = &mut look.pc {
            pc.can_commit = self
                .room
                .saturating_sub(look.committed.saturating_sub(first));
        }
    }
}

/// The thread's side.
struct Watcher {
    shared: Arc<Shared>,
    note: Arc<Note>,
    /// The steps are taken; off, only the cap works.
    reacts: bool,
    cap: Keeper,
}

impl Watcher {
    fn new(shared: Arc<Shared>, note: Arc<Note>, reacts: bool) -> Self {
        Self {
            shared,
            note,
            reacts,
            cap: Keeper::default(),
        }
    }

    fn run(mut self, card: Card) {
        let mut reader = Reader::new(Some(card));
        let Some(ram) = reader.look().and_then(|look| look.pc).map(|pc| pc.ram) else {
            tracing::info!("this system does not say how much memory is in use: no memory limit");
            return;
        };
        self.shared.ram.store(ram, Ordering::Relaxed);
        let mut small_pc = SmallPc::from_env();
        let clock = Instant::now();
        let mut rules = Rules::new(self.state().0, ram);
        let mut last = 0;
        let mut told = None;
        let mut woken = Woken::Time;
        loop {
            let (setting, game) = self.state();
            if setting == MemoryLimit::Off {
                rules.set(setting, last);
                self.note.remove();
                self.cap.keep(None);
                self.shared.auto.store(rules.auto(), Ordering::Relaxed);
                self.shared.used.store(0, Ordering::Relaxed);
                if told.replace(setting) != Some(setting) {
                    tracing::info!("memory limit: off");
                }
                woken = cap::wait(Duration::from_secs(600));
                continue;
            }
            let Some(mut look) = reader.look() else {
                woken = cap::wait(Duration::from_secs(2));
                continue;
            };
            if let Some(pc) = &mut small_pc {
                pc.pretend(&mut look);
            }
            let used = look.used();
            rules.set(setting, used);
            let now = clock.elapsed();
            // The allocator raised the cap when a request was refused.
            let hit = woken == Woken::CapHit || (cap::raised() && !rules.cap_stays());
            let acts = rules.step(now, &look, game, hit);
            let limit = rules.limit().unwrap_or(u64::MAX);
            for act in acts {
                self.carry_out(act, &look, limit);
            }
            if !rules.cap_stays() {
                self.note.remove();
                self.cap.keep(rules.cap(now, &look, game));
            }
            self.shared.auto.store(rules.auto(), Ordering::Relaxed);
            self.shared.used.store(used, Ordering::Relaxed);
            if told.replace(setting) != Some(setting) {
                tracing::info!(
                    "memory limit: {} ({}); in use: {}; the PC has {}",
                    setting.label(),
                    in_words(limit),
                    in_words(used),
                    in_words(ram)
                );
            }
            let wait = rules.next_look(&look, used.saturating_sub(last));
            last = used;
            woken = cap::wait(wait);
        }
    }

    fn state(&self) -> (MemoryLimit, Game) {
        unpack(self.shared.state.load(Ordering::Acquire))
    }

    fn carry_out(&mut self, act: Act, look: &Look, limit: u64) {
        if !self.reacts {
            tracing::warn!(
                ?act,
                used = look.used(),
                "memory limit: not done, for a test"
            );
            return;
        }
        let entry = |closed, reason| Entry {
            closed,
            reason,
            used: look.used(),
            limit,
        };
        match act {
            Act::Raise(from, reason) => {
                self.cap.raise(from);
                tracing::warn!(
                    "the game is close to its memory cap of {}: {} more, once",
                    in_words(from.commit),
                    in_words(from.reserve)
                );
                self.note.write(entry(false, reason));
                return;
            }
            Act::End => {
                tracing::error!("the game stays at its memory cap and does not react: ending it");
                mc_core::flush_logs();
                cap::end_process(NO_MEMORY);
            }
            Act::Settled { helped } => tracing::warn!(
                "{} in use after leaving the world: {}",
                in_words(look.used()),
                if helped {
                    "the memory is free again"
                } else {
                    "most of it was not the world's"
                }
            ),
            Act::Warn(warning) => self.report(
                match warning {
                    Warning::High => "the game's memory is filling up",
                    Warning::Growing => "the game's memory has grown for minutes without a pause",
                    Warning::PcShort => "the PC is low on memory",
                    Warning::Graphics => "the graphics memory is full",
                },
                look,
                limit,
            ),
            Act::Leave(reason) => self.report(
                match reason {
                    Reason::Limit => "memory limit reached: leaving the world",
                    Reason::PcFull => "the PC runs out of memory: leaving the world",
                },
                look,
                limit,
            ),
            Act::Close(reason) => {
                self.note.write(entry(true, reason));
                self.report(
                    match reason {
                        Reason::Limit => "close to the memory cap: closing the game",
                        Reason::PcFull => "the PC runs out of memory: closing the game",
                    },
                    look,
                    limit,
                );
            }
        }
        self.shared.give(Order {
            act,
            used: look.used(),
            limit,
            graphics: look
                .graphics
                .map_or((0, 0), |graphics| (graphics.used, graphics.budget)),
        });
    }

    /// The memory report, for the log. It comes before the order for the game thread, while what
    /// holds the memory is still there.
    fn report(&self, title: &str, look: &Look, limit: u64) {
        let graphics = self.shared.device().as_ref().and_then(graphics_use);
        tracing::warn!("{title}");
        for line in report::lines(look, limit, graphics.as_ref()) {
            tracing::warn!("memory: {line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shared_word_reads_back() {
        for setting in [
            MemoryLimit::Auto,
            MemoryLimit::Off,
            MemoryLimit::Gigabytes(1),
            MemoryLimit::Gigabytes(1024),
        ] {
            for bits in 0..8 {
                let game = Game {
                    in_world: bits & 1 != 0,
                    loading: bits & 2 != 0,
                    focused: bits & 4 != 0,
                };
                assert_eq!(unpack(pack(setting, game)), (setting, game));
            }
        }
    }

    /// A system that refuses the cap (or has none) is asked once; everything else goes on without.
    #[test]
    fn a_refused_cap_is_left_alone() {
        let cap = Cap {
            commit: 1,
            reserve: 1,
        };
        let mut keeper = Keeper {
            there: Some(false),
            at: None,
        };
        // Had it been set, this process would end at its next allocation.
        keeper.keep(Some(cap));
        keeper.raise(cap);
        keeper.keep(None);
        assert_eq!((keeper.there, keeper.at), (Some(false), None));
        assert!(!cap::raised());
    }

    /// Off means off: no cap stays, a raised one neither. In a process of its own, because the cap
    /// is the whole process's.
    #[cfg(windows)]
    #[test]
    fn off_takes_a_raised_cap_away() {
        const ALONE: &str = "MC_MEMORY_KEEPER_TEST";
        if std::env::var_os(ALONE).is_none() {
            let (_, here) = module_path!().split_once("::").expect("a module");
            let program = std::env::current_exe().expect("this test binary");
            let output = std::process::Command::new(program)
                .args(["--exact", &format!("{here}::off_takes_a_raised_cap_away")])
                .env(ALONE, "1")
                .output()
                .expect("it starts");
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && text.contains("1 passed"),
                "{output:?}"
            );
            return;
        }
        let wanted = Cap {
            commit: 64 << 30,
            reserve: 1 << 30,
        };
        let mut keeper = Keeper::default();
        keeper.keep(Some(wanted));
        assert_eq!(cap::current(), Some(wanted.commit));
        keeper.raise(wanted);
        assert!(cap::raised());
        keeper.keep(None);
        assert_eq!(cap::current(), None);
        keeper.keep(Some(wanted));
        assert_eq!(cap::current(), Some(wanted.commit));
    }

    #[test]
    fn orders_come_once_and_in_their_order() {
        let watch = Watch::idle(0);
        assert!(watch.orders().is_empty());
        let order = |act| Order {
            act,
            used: 3,
            limit: 2,
            graphics: (0, 0),
        };
        let (first, second) = (
            order(Act::Leave(Reason::Limit)),
            order(Act::Settled { helped: true }),
        );
        watch.give(first);
        watch.give(second);
        assert_eq!(watch.orders(), [first, second]);
        assert!(watch.orders().is_empty());
    }
}
