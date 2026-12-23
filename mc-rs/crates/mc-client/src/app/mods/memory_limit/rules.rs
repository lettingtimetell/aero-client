//! What the memory limit does, and when: rules over the figures alone, without a clock, a thread or
//! a game, so that tests can feed them any PC and any leak.
//!
//! In order, each at most once until the memory has recovered:
//! 1. **Warn** at four fifths of the limit, or when the memory has grown without a pause for two
//!    minutes: free what can be freed, write a report into the log, tell the player once.
//! 2. **Leave** the world at the limit. Only once: when that frees little, what grows does not
//!    belong to the world, and leaving another one would not help.
//! 3. **Close** the game when it comes close to the cap all the same or the PC runs out, and
//!    **end** it when it stays at the raised cap without reacting.
//!
//! What must not set them off: a large world that fills up and then stays as it is, a resource pack
//! that takes far more while it loads than afterwards ([`Game::loading`]), a limit set below what
//! the game needs in its menus, other programs that use up the PC's memory, and a page file that
//! Windows makes larger when it is needed.

use std::collections::VecDeque;
use std::time::Duration;

use mc_render::memory_limit::look::Look;
use mc_render::memory_limit::{auto_bytes, MemoryLimit, GIB, MIB};

/// With Auto, a world may always take this much on top of what the game takes in the menus, so that
/// a large resource pack never makes every world too big. The heaviest honest world measured takes
/// 4.2 GB.
const WORLD_ROOM: u64 = 5 * GIB;
/// The same with a size the player set: the game must stay usable in its menus at least.
const LEAST_ROOM: u64 = GIB;

/// Step 1 at this share of the limit, once it has lasted [`HIGH_FOR`].
const HIGH_PERCENT: u64 = 80;
const HIGH_FOR: Duration = Duration::from_secs(4);
/// Growth alone is worth a word only above this share of the limit.
const GROWING_PERCENT: u64 = 60;
/// Below this share of the limit the memory has recovered, and every step may come again.
const RECOVERED_PERCENT: u64 = 70;
/// Step 2 when the use has stayed at the limit this long.
const OVER_FOR: Duration = Duration::from_secs(2);
/// At least this many looks in a row say so before a step acts on them.
const LOOKS: u32 = 3;

/// After the world is left, how long its memory may take to come back...
const SETTLE: Duration = Duration::from_secs(6);
/// ...and when the use still grows and is near the cap.
const SETTLE_LEAST: Duration = Duration::from_millis(1500);
/// How long after loading its resources the game still counts as loading: the memory goes back and
/// the graphics card takes over the textures.
const LOADING_TAIL: Duration = Duration::from_secs(8);
/// A load that lasts longer than this is no longer one. Large packs take minutes on a slow disk.
const LOADING_MOST: Duration = Duration::from_secs(1200);

/// The PC is about to run out when programs can commit less than this.
const PC_SHORT: u64 = GIB;
/// Then the game is the one to act only if it is large itself...
const PC_LARGE: u64 = 2 * GIB;
/// ...has grown this much within [`PC_RECENT`]...
const PC_GREW: u64 = 512 * MIB;
const PC_RECENT: Duration = Duration::from_secs(30);
/// ...and at the pace of the last [`PC_PACE`] would fill the rest within twice that time, or the
/// rest is down to [`PC_LAST`].
const PC_PACE: Duration = Duration::from_secs(5);
const PC_LAST: u64 = 256 * MIB;
/// While the game loads its resources, and once it is the one that fills the PC up, the cap leaves
/// the PC this much.
const PC_KEEP: u64 = 512 * MIB;

/// Graphics memory over its budget for this long is worth a word.
const GRAPHICS_FOR: Duration = Duration::from_secs(10);
/// How much more of the graphics card's memory the game may take from one look to the next, as
/// when ray tracing is switched on: the cap leaves room for that.
const CARD_ROOM: u64 = 4 * GIB;

/// At the raised cap for this long: the game does not react any more.
const END_FOR: Duration = Duration::from_secs(3);
/// This close to the raised cap, or to the end of the PC's memory, an ordinary allocation can
/// already be refused.
const END_NEAR: u64 = 32 * MIB;

/// Growth counts as steady when each of these stretches is above the one before it.
const STRETCHES: usize = 8;
const STRETCH: Duration = Duration::from_secs(15);

/// What the game is doing at a look.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Game {
    /// A world or a replay is open.
    pub in_world: bool,
    /// The game loads its resources: at its start, for a resource pack, for a shader pack.
    pub loading: bool,
    /// Its window has the focus.
    pub focused: bool,
}

/// Why the player hears about the memory while they play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Warning {
    /// Most of the limit is used.
    High,
    /// The use has grown for minutes without a pause.
    Growing,
    /// The PC runs out, and the game is not why.
    PcShort,
    /// The graphics card's memory is full.
    Graphics,
}

/// Why the world is left or the game closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reason {
    /// The game used as much as the limit allows.
    Limit,
    /// The PC was about to run out because the game kept growing.
    PcFull,
}

/// What to do after a look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Act {
    /// Step 1.
    Warn(Warning),
    /// Step 2.
    Leave(Reason),
    /// Some seconds after [`Act::Leave`]: whether that freed the memory.
    Settled { helped: bool },
    /// Move the cap up by its reserve now; what the cap protects.
    Raise(Cap, Reason),
    /// Step 3, in good order.
    Close(Reason),
    /// The game stays at the raised cap and does not react: end the process.
    End,
}

/// The cap for the operating system to enforce: what the process may commit, and how much more
/// the first time it hits that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Cap {
    pub commit: u64,
    pub reserve: u64,
}

/// Where the cap is once it has been raised. The game that comes this far and stays there for
/// [`END_FOR`] does not react any more.
#[derive(Debug, Clone, Copy)]
struct Raised {
    /// What the process may commit.
    commit: u64,
    /// What it may use of the PC's memory, without the graphics card's own; no bound when the cap
    /// protects a PC that has little left.
    used: u64,
}

impl Raised {
    fn reached(self, look: &Look) -> bool {
        look.committed + END_NEAR >= self.commit || look.used() + END_NEAR >= self.used
    }
}

/// How long and how often something has been so without a break.
#[derive(Debug, Clone, Copy, Default)]
struct Lasting {
    since: Option<Duration>,
    looks: u32,
}

impl Lasting {
    /// Note whether it is so at `now`; whether it has been for `time` and [`LOOKS`] looks.
    fn note(&mut self, now: Duration, so: bool, time: Duration) -> bool {
        if !so {
            *self = Self::default();
            return false;
        }
        let since = *self.since.get_or_insert(now);
        self.looks += 1;
        self.looks >= LOOKS && now.saturating_sub(since) >= time
    }
}

/// One look of the last minutes.
#[derive(Debug, Clone, Copy)]
struct Past {
    at: Duration,
    /// What the limit counts.
    used: u64,
    /// With the graphics card's own memory: what the PC has to stand for.
    committed: u64,
}

/// The figures of the last minutes, one about every two seconds.
#[derive(Debug, Default)]
struct Trail {
    looks: VecDeque<Past>,
}

impl Trail {
    const EVERY: Duration = Duration::from_millis(1900);

    fn note(&mut self, past: Past) {
        if self
            .looks
            .back()
            .is_some_and(|last| past.at.saturating_sub(last.at) < Self::EVERY)
        {
            return;
        }
        self.looks.push_back(past);
        let keep = STRETCH * (STRETCHES as u32 + 1);
        while self
            .looks
            .front()
            .is_some_and(|first| past.at.saturating_sub(first.at) > keep)
        {
            self.looks.pop_front();
        }
    }

    fn clear(&mut self) {
        self.looks.clear();
    }

    /// How far `committed` is above the least of the last `time`.
    fn grew(&self, now: Duration, time: Duration, committed: u64) -> u64 {
        self.looks
            .iter()
            .filter(|past| now.saturating_sub(past.at) <= time)
            .map(|past| past.committed)
            .min()
            .map_or(0, |least| committed.saturating_sub(least))
    }

    /// How much the use has risen over [`STRETCHES`] stretches, if it rose without a pause: the
    /// least of each stretch is clearly above the least of the one before. A world that fills up
    /// rises for a few stretches and then stops; joining and leaving goes up and down.
    fn steady_rise(&self, now: Duration) -> Option<u64> {
        let start = now.checked_sub(STRETCH * STRETCHES as u32)?;
        if self.looks.front()?.at > start + Self::EVERY {
            return None;
        }
        let mut least = [u64::MAX; STRETCHES];
        for past in &self.looks {
            if let Some(since) = past.at.checked_sub(start) {
                let stretch = (since.as_millis() / STRETCH.as_millis()) as usize;
                let least = &mut least[stretch.min(STRETCHES - 1)];
                *least = (*least).min(past.used);
            }
        }
        let rise = least[STRETCHES - 1].checked_sub(least[0])?;
        // Every step does at least a quarter of its share, so one jump is no steady growth.
        let step = rise / (STRETCHES as u64 - 1) / 4;
        least
            .windows(2)
            .all(|pair| pair[1] != u64::MAX && pair[1] >= pair[0].saturating_add(step.max(1)))
            .then_some(rise)
    }
}

/// The time after [`Act::Leave`], until it is clear what that freed.
#[derive(Debug, Clone, Copy)]
struct Settling {
    since: Duration,
    reason: Reason,
    /// The game has left. One that hangs has not.
    out: bool,
}

/// The memory limit's state from one look to the next.
#[derive(Debug)]
pub(super) struct Rules {
    setting: MemoryLimit,
    /// The PC's memory.
    ram: u64,
    /// The least the game has used outside a world since it last loaded its resources.
    menu_level: Option<u64>,
    /// The least the game has used since the player set a limit that was too low for the world
    /// being played: that world may be played on.
    set_at: Option<u64>,
    loading_since: Option<Duration>,
    loaded_at: Option<Duration>,
    trail: Trail,
    high: Lasting,
    over: Lasting,
    short: Lasting,
    graphics_full: Lasting,
    at_end: Lasting,
    /// What was in use when step 1 came; `None` before it and once the memory has recovered.
    warned_at: Option<u64>,
    /// What was in use when step 2 came; `None` before it and once the memory has recovered.
    left_at: Option<u64>,
    settling: Option<Settling>,
    /// What stayed in use after a leave that freed little: the cap starts above it.
    settled_at: u64,
    /// Where the raised cap is, once it was close.
    raised_to: Option<Raised>,
    /// The game fills the PC up: the cap leaves the PC [`PC_KEEP`].
    fills_pc: bool,
    /// Step 3 has come.
    closed: bool,
    /// One notice of each of these per game.
    told_pc: bool,
    told_graphics: bool,
}

impl Rules {
    pub(super) fn new(setting: MemoryLimit, ram: u64) -> Self {
        Self {
            setting,
            ram,
            menu_level: None,
            set_at: None,
            loading_since: None,
            loaded_at: None,
            trail: Trail::default(),
            high: Lasting::default(),
            over: Lasting::default(),
            short: Lasting::default(),
            graphics_full: Lasting::default(),
            at_end: Lasting::default(),
            warned_at: None,
            left_at: None,
            settling: None,
            settled_at: 0,
            raised_to: None,
            fills_pc: false,
            closed: false,
            told_pc: false,
            told_graphics: false,
        }
    }

    /// The player changed the option while the game uses `used`: it applies at once, and the steps
    /// may come again under it. A limit below what is in use does not end the world that is being
    /// played.
    pub(super) fn set(&mut self, setting: MemoryLimit, used: u64) {
        if self.setting == setting || self.closed {
            return;
        }
        *self = Self {
            menu_level: self.menu_level,
            set_at: self.too_low(setting, used).then_some(used),
            loading_since: self.loading_since,
            loaded_at: self.loaded_at,
            told_pc: self.told_pc,
            told_graphics: self.told_graphics,
            ..Self::new(setting, self.ram)
        };
    }

    /// Whether `used` is close to the limit `setting` stands for, or above it.
    fn too_low(&self, setting: MemoryLimit, used: u64) -> bool {
        setting
            .bytes(self.ram)
            .is_some_and(|limit| used >= limit / 100 * RECOVERED_PERCENT)
    }

    /// What Auto allows now, in bytes.
    pub(super) fn auto(&self) -> u64 {
        let auto = auto_bytes(self.ram);
        self.menu_level
            .map_or(auto, |level| auto.max(level + WORLD_ROOM))
    }

    /// The limit in force, in bytes; `None` when it is off.
    pub(super) fn limit(&self) -> Option<u64> {
        let limit = match self.setting {
            MemoryLimit::Auto => self.auto(),
            fixed => fixed
                .bytes(self.ram)?
                .max(self.menu_level.map_or(0, |level| level + LEAST_ROOM)),
        };
        Some(limit.max(self.set_at.map_or(0, |used| used + LEAST_ROOM)))
    }

    /// Whether the cap is raised, or may no longer be moved: it stays where it is then.
    pub(super) fn cap_stays(&self) -> bool {
        self.raised_to.is_some() || self.closed
    }

    /// How far above the limit the cap is.
    fn headroom(limit: u64) -> u64 {
        (limit / 4).clamp(GIB, 4 * GIB)
    }

    /// How much the cap moves up once.
    fn reserve(limit: u64) -> u64 {
        (Self::headroom(limit) / 2).clamp(512 * MIB, GIB)
    }

    /// The graphics card's own memory: what the game has on it, and room for a jump. Windows counts
    /// it into what the process commits, so the cap has to leave room for it, but not for all of a
    /// large card: a leak in the PC's memory would have that room too.
    fn card(look: &Look) -> u64 {
        look.graphics.map_or(0, |graphics| {
            let jump = graphics.budget.min(graphics.used + CARD_ROOM);
            graphics.used.max(jump).min(graphics.card)
        })
    }

    /// The cap for this look, and what it protects: the limit, or a PC that has little left.
    fn line(&self, limit: u64, look: &Look, loading: bool) -> (Cap, Reason) {
        let card = Self::card(look);
        let reserve = Self::reserve(limit);
        let own = Cap {
            commit: (limit + Self::headroom(limit)).max(self.settled_at + 2 * reserve) + card,
            reserve,
        };
        let Some(pc) = look.pc.filter(|_| loading || self.fills_pc) else {
            return (own, Reason::Limit);
        };
        // All that the PC has to give, but never less than a game of an ordinary size needs, and
        // while it loads what the graphics card may take over at once.
        let room = pc.can_commit.min(64 * GIB);
        let least = PC_LARGE + if loading { card } else { look.on_card() };
        let pc = Cap {
            commit: (look.committed + room.saturating_sub(PC_KEEP)).max(least),
            reserve: reserve.min((room / 2).max(128 * MIB)),
        };
        // A resource pack may take that much while it loads.
        if loading || pc.commit < own.commit {
            (pc, Reason::PcFull)
        } else {
            (own, Reason::Limit)
        }
    }

    /// The cap for the system to enforce from this look on.
    pub(super) fn cap(&self, now: Duration, look: &Look, game: Game) -> Option<Cap> {
        let limit = self.limit()?;
        Some(self.line(limit, look, self.is_loading(now, game)).0)
    }

    /// Whether the game loads its resources, or has just done so.
    fn is_loading(&self, now: Duration, game: Game) -> bool {
        if game.loading {
            return self
                .loading_since
                .is_none_or(|since| now.saturating_sub(since) < LOADING_MOST);
        }
        self.loaded_at
            .is_some_and(|at| now.saturating_sub(at) < LOADING_TAIL)
    }

    /// How long until the next look: two seconds in normal play, less when something moves.
    pub(super) fn next_look(&self, look: &Look, grew: u64) -> Duration {
        let Some(limit) = self.limit() else {
            return Duration::from_secs(2);
        };
        let used = look.used();
        let room = look.pc.map_or(u64::MAX, |pc| pc.can_commit);
        let near = used >= limit / 10 * 9 || room < 2 * PC_SHORT;
        if near || self.settling.is_some() || self.raised_to.is_some() {
            Duration::from_millis(250)
        } else if used >= limit / 10 * 7 || room < 4 * PC_SHORT || grew >= 256 * MIB {
            Duration::from_millis(500)
        } else {
            Duration::from_secs(2)
        }
    }

    /// One look at `now` (any clock that only goes forward). `cap_hit`: the system refused an
    /// allocation because of the cap, or the allocator raised it.
    pub(super) fn step(
        &mut self,
        now: Duration,
        look: &Look,
        game: Game,
        cap_hit: bool,
    ) -> Vec<Act> {
        let mut acts = Vec::new();
        if self.limit().is_none() {
            return acts;
        }
        // For a game that was told to leave or to close and has not, the end of the PC's memory is
        // as good as the raised cap: the PC may have less left than that.
        let told = self.closed || self.settling.is_some_and(|settling| !settling.out);
        let pc_full = look.pc.is_some_and(|pc| pc.can_commit < END_NEAR);
        let at_end = self
            .raised_to
            .is_some_and(|raised| raised.reached(look) || (told && pc_full));
        if self.at_end.note(now, at_end, END_FOR) {
            acts.push(Act::End);
            return acts;
        }
        if self.closed {
            return acts;
        }
        if game.loading {
            if self.loading_since.is_none() {
                self.loading_since = Some(now);
                self.menu_level = None;
                self.trail.clear();
            }
        } else if self.loading_since.take().is_some() {
            self.loaded_at = Some(now);
        }
        let loading = self.is_loading(now, game);
        let used = look.used();
        if !loading && self.left_at.is_none() {
            // A world that was joined while the game loaded: what is in use now, until the menus
            // tell it better.
            let level = self.menu_level.get_or_insert(used);
            if !game.in_world {
                *level = used.min(*level);
            }
        }
        if let Some(least) = self.set_at {
            let least = least.min(used);
            let holds = game.in_world && self.too_low(self.setting, least);
            self.set_at = holds.then_some(least);
        }
        let Some(limit) = self.limit() else {
            return acts;
        };
        if loading {
            self.high = Lasting::default();
            self.over = Lasting::default();
        } else {
            self.trail.note(Past {
                at: now,
                used,
                committed: look.committed,
            });
        }

        if let Some(settling) = &mut self.settling {
            settling.out |= !game.in_world;
        }
        let mut close = self.close_to_the_cap(limit, look, loading, cap_hit);
        if self.settle(now, look, limit, (loading, close.is_some()), &mut acts) {
            // The cap has moved: what is in use now is where it starts from.
            close = self.close_to_the_cap(limit, look, loading, false);
        }
        if self.settling.is_none()
            && self.is_low(used, limit)
            && self.left_at.is_none_or(|then| used < then / 4 * 3)
        {
            self.left_at = None;
            self.raised_to = None;
            self.fills_pc = false;
            self.settled_at = 0;
            // A warning by growth alone comes far below the limit: it stands until a good part of
            // what it was about is gone.
            if self.warned_at.is_some_and(|then| used < then / 4 * 3) {
                self.warned_at = None;
            }
        }

        // Close to the cap: no time for the other steps.
        if let Some((cap, reason)) = close {
            self.raise(cap, reason, look, &mut acts);
            if self.settling.is_none() {
                return self.last_steps(now, used, game, reason, acts);
            }
        }
        if self.pc_runs_out(now, look, used, loading, &mut acts) {
            self.fills_pc = true;
            if !self.may_leave(game) {
                // The game closes. Should it hang, the cap keeps the rest of the PC's memory free
                // and ends it.
                let (cap, reason) = self.line(limit, look, loading);
                self.raise(cap, reason, look, &mut acts);
            }
            return self.last_steps(now, used, game, Reason::PcFull, acts);
        }
        if loading {
            return acts;
        }

        let over = self.over.note(now, used >= limit, OVER_FOR);
        if over && self.may_leave(game) {
            return self.last_steps(now, used, game, Reason::Limit, acts);
        }

        let high = self
            .high
            .note(now, used >= limit / 100 * HIGH_PERCENT, HIGH_FOR);
        if self.warned_at.is_none() {
            let growing = used >= limit / 100 * GROWING_PERCENT
                && self
                    .trail
                    .steady_rise(now)
                    .is_some_and(|rise| rise >= (limit / 12).max(GIB));
            if high || growing {
                self.warned_at = Some(used);
                acts.push(Act::Warn(if high {
                    Warning::High
                } else {
                    Warning::Growing
                }));
            }
        }
        self.graphics(now, look, game, &mut acts);
        acts
    }

    /// The cap and what it protects, if the game is close to it.
    fn close_to_the_cap(
        &self,
        limit: u64,
        look: &Look,
        loading: bool,
        cap_hit: bool,
    ) -> Option<(Cap, Reason)> {
        let (cap, reason) = self.line(limit, look, loading);
        // The system's own message counts only with figures that fit it: it may arrive when the
        // world's memory is long free again, and one enormous request that the system refused is no
        // reason to leave.
        let hit = cap_hit && look.committed + 2 * cap.reserve >= cap.commit;
        // What the graphics card holds is not the PC's: the figures alone count without it.
        let near = reason == Reason::Limit
            && !loading
            && look.used() + cap.reserve >= cap.commit - Self::card(look);
        (hit || near).then_some((cap, reason))
    }

    /// Move the cap up by its reserve, unless that has been done.
    fn raise(&mut self, cap: Cap, reason: Reason, look: &Look, acts: &mut Vec<Act>) {
        if self.raised_to.is_some() {
            return;
        }
        let commit = cap.commit + cap.reserve;
        self.raised_to = Some(Raised {
            commit,
            used: match reason {
                Reason::Limit => commit - Self::card(look),
                Reason::PcFull => u64::MAX,
            },
        });
        acts.push(Act::Raise(cap, reason));
    }

    /// Whether there is a world to leave, and that has not been tried since the memory last
    /// recovered.
    fn may_leave(&self, game: Game) -> bool {
        game.in_world && self.left_at.is_none()
    }

    /// Whether `used` is far enough below the limit, or back at what the menus take.
    fn is_low(&self, used: u64, limit: u64) -> bool {
        let menus = self.menu_level.map_or(0, |level| level + 256 * MIB);
        used < (limit / 100 * RECOVERED_PERCENT).max(menus)
    }

    /// Leave the world if that is still to be tried, or else close.
    fn last_steps(
        &mut self,
        now: Duration,
        used: u64,
        game: Game,
        reason: Reason,
        mut acts: Vec<Act>,
    ) -> Vec<Act> {
        if self.may_leave(game) {
            self.left_at = Some(used);
            self.warned_at.get_or_insert(used);
            self.settling = Some(Settling {
                since: now,
                reason,
                out: false,
            });
            acts.push(Act::Leave(reason));
        } else {
            self.closed = true;
            acts.push(Act::Close(reason));
        }
        acts
    }

    /// Some seconds after the world was left: what that did; whether it is clear now. Sooner when
    /// the use is `near` the cap again, later while a server's resource pack is taken off.
    fn settle(
        &mut self,
        now: Duration,
        look: &Look,
        limit: u64,
        (loading, near): (bool, bool),
        acts: &mut Vec<Act>,
    ) -> bool {
        let Some(Settling { since, reason, .. }) = self.settling.filter(|settling| settling.out)
        else {
            return false;
        };
        let used = look.used();
        let room = look.pc.map_or(u64::MAX, |pc| pc.can_commit);
        let fell = self.left_at.is_some_and(|then| used + PC_GREW <= then);
        let helped =
            self.is_low(used, limit) && (reason == Reason::Limit || fell || room >= 2 * PC_SHORT);
        let waited = now.saturating_sub(since);
        let done = helped || waited >= SETTLE || (near && waited >= SETTLE_LEAST);
        if !done || (loading && !near) {
            return false;
        }
        self.settling = None;
        self.settled_at = if helped { 0 } else { used };
        self.raised_to = None;
        self.fills_pc &= !helped;
        self.trail.clear();
        self.over = Lasting::default();
        self.high = Lasting::default();
        acts.push(Act::Settled { helped });
        true
    }

    /// The PC is about to run out of memory: whether the game itself is why and has to act. When
    /// it is not, the player gets a word, once.
    fn pc_runs_out(
        &mut self,
        now: Duration,
        look: &Look,
        used: u64,
        loading: bool,
        acts: &mut Vec<Act>,
    ) -> bool {
        let Some(room) = look.pc.map(|pc| pc.can_commit) else {
            return false;
        };
        let short = self
            .short
            .note(now, room < PC_SHORT, Duration::from_millis(500));
        if !short || self.settling.is_some() || loading {
            return false;
        }
        let grew = |time| self.trail.grew(now, time, look.committed);
        let fills = used >= PC_LARGE
            && grew(PC_RECENT) >= PC_GREW
            && (grew(PC_PACE) * 2 >= room || room < PC_LAST);
        if fills {
            // Leaving once more would not help. The cap keeps the PC's last memory free.
            return self.left_at.is_none() || room < PC_LAST;
        }
        if !self.told_pc && self.left_at.is_none() {
            self.told_pc = true;
            acts.push(Act::Warn(Warning::PcShort));
        }
        false
    }

    /// More graphics memory in use than Windows gives the game, while it is the one played.
    fn graphics(&mut self, now: Duration, look: &Look, game: Game, acts: &mut Vec<Act>) {
        // Windows lowers the budget of a game in the background: that says nothing.
        let full = game.focused
            && game.in_world
            && look
                .graphics
                .is_some_and(|graphics| graphics.budget > 0 && graphics.used > graphics.budget);
        if self.graphics_full.note(now, full, GRAPHICS_FOR) && !self.told_graphics {
            self.told_graphics = true;
            acts.push(Act::Warn(Warning::Graphics));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_render::memory_limit::look::{Graphics, Pc};

    /// [`Act::Raise`] as [`Pretend::steps`] gives it.
    const RAISE: Act = Act::Raise(
        Cap {
            commit: 0,
            reserve: 0,
        },
        Reason::Limit,
    );

    const PC_8: u64 = 8_457_486_336;
    const PC_16: u64 = 17_031_991_296;

    /// A PC, the game on it and the clock.
    struct Pretend {
        rules: Rules,
        now: Duration,
        game: Game,
        pc: Pc,
        graphics: Option<Graphics>,
        acts: Vec<(u64, Act)>,
        last: u64,
    }

    impl Pretend {
        /// A PC with `ram` and a page file with room, the game loaded and in the menus at 740 MB.
        fn new(setting: MemoryLimit, ram: u64) -> Self {
            let mut this = Self {
                rules: Rules::new(setting, ram),
                now: Duration::ZERO,
                game: Game {
                    in_world: false,
                    loading: true,
                    focused: true,
                },
                pc: Pc {
                    ram,
                    ram_free: ram / 2,
                    committed: ram / 2,
                    commit_limit: ram + 4 * GIB,
                    can_commit: 3 * ram,
                },
                graphics: None,
                acts: Vec::new(),
                last: 0,
            };
            this.look(500 * MIB);
            this.game.loading = false;
            this.stay(740 * MIB, 20);
            assert!(this.acts.is_empty());
            this
        }

        fn look(&mut self, committed: u64) {
            self.look_with(committed, false);
        }

        fn look_with(&mut self, committed: u64, cap_hit: bool) {
            let look = Look {
                committed,
                resident: 0,
                graphics: self.graphics,
                pc: Some(self.pc),
            };
            let acts = self.rules.step(self.now, &look, self.game, cap_hit);
            let at = self.now.as_secs();
            self.acts.extend(acts.into_iter().map(|act| (at, act)));
            let wait = self
                .rules
                .next_look(&look, committed.saturating_sub(self.last));
            self.last = committed;
            self.now += wait;
        }

        /// `committed` for `seconds`.
        fn stay(&mut self, committed: u64, seconds: u64) {
            self.go(seconds, |_| committed);
        }

        /// `seconds` along a curve over the seconds since its start.
        fn go(&mut self, seconds: u64, curve: impl Fn(f64) -> u64) {
            let start = self.now;
            while self.now - start < Duration::from_secs(seconds) {
                self.look(curve((self.now - start).as_secs_f64()));
            }
        }

        /// From `from` by `rate` MB a second, until something other than a warning happens or
        /// `most` is reached; the bytes at the end.
        fn leak(&mut self, from: u64, rate: u64, most: u64) -> u64 {
            let start = self.now;
            let had = self.steps().len();
            loop {
                let grown = (self.now - start).as_millis() as u64 * rate * MIB / 1000;
                if from + grown >= most || self.steps().len() > had {
                    return from + grown;
                }
                self.look(from + grown);
            }
        }

        fn enter(&mut self) {
            self.game.in_world = true;
        }

        fn leave(&mut self) {
            self.game.in_world = false;
        }

        fn warnings(&self) -> Vec<Warning> {
            self.acts
                .iter()
                .filter_map(|(_, act)| match act {
                    Act::Warn(warning) => Some(*warning),
                    _ => None,
                })
                .collect()
        }

        /// Everything but the warnings.
        fn steps(&self) -> Vec<Act> {
            self.acts
                .iter()
                .map(|(_, act)| match act {
                    Act::Raise(..) => RAISE,
                    act => *act,
                })
                .filter(|act| !matches!(act, Act::Warn(_)))
                .collect()
        }
    }

    /// The heaviest honest world, on an 8 GB PC whose graphics chip shares its memory: 100 MB a
    /// second for forty seconds, then flat, with the ups and downs of a flight on top.
    #[test]
    fn the_heaviest_world_sets_nothing_off_on_a_small_pc() {
        let mut pc = Pretend::new(MemoryLimit::Auto, PC_8);
        assert_eq!(pc.rules.limit(), Some(7 * GIB));
        pc.enter();
        pc.go(40, |s| 740 * MIB + (s * 104.0) as u64 * MIB);
        pc.go(1800, |s| {
            4_800 * MIB + ((s * 0.7).sin() * 99.0 + 99.0) as u64 * MIB
        });
        assert!(pc.acts.is_empty(), "{:?}", pc.acts);
    }

    /// Path tracing at the largest render distance commits 8.6 GB, 6.6 of them the graphics card's
    /// own: far below the 7 GB of a small PC.
    #[test]
    fn the_graphics_cards_own_memory_sets_nothing_off() {
        let mut pc = Pretend::new(MemoryLimit::Auto, PC_8);
        pc.graphics = Some(Graphics {
            used: 6_614 * MIB,
            budget: 7 * GIB,
            shared: 648 * MIB,
            card: 8 * GIB,
        });
        pc.enter();
        pc.stay(8_584 * MIB, 600);
        assert!(pc.acts.is_empty(), "{:?}", pc.acts);
        let look = Look {
            committed: 8_584 * MIB,
            graphics: pc.graphics,
            pc: Some(pc.pc),
            ..Look::default()
        };
        let cap = pc.rules.cap(pc.now, &look, pc.game).expect("a cap");
        assert_eq!(cap.commit, 7 * GIB + 7 * GIB / 4 + 7 * GIB);
    }

    /// A 1024x pack takes 12.5 GB while it loads and keeps 8.5 GB: loading sets nothing off, the
    /// cap makes room for it, and a world on top of it is still a world like any other.
    #[test]
    fn a_huge_resource_pack_loads_and_plays() {
        let mut pc = Pretend::new(MemoryLimit::Auto, PC_8);
        pc.game.loading = true;
        pc.go(20, |s| 740 * MIB + (s * 588.0) as u64 * MIB);
        let look = Look {
            committed: 12_500 * MIB,
            pc: Some(pc.pc),
            ..Look::default()
        };
        let cap = pc.rules.cap(pc.now, &look, pc.game).expect("a cap");
        assert!(cap.commit > 30 * GIB, "{cap:?}");
        pc.stay(12_500 * MIB, 5);
        pc.game.loading = false;
        pc.stay(9_500 * MIB, 6);
        pc.stay(8_536 * MIB, 60);
        assert_eq!(pc.rules.limit(), Some(8_536 * MIB + 5 * GIB));
        pc.enter();
        pc.go(40, |s| 8_536 * MIB + (s * 25.0) as u64 * MIB);
        pc.stay(9_500 * MIB, 600);
        assert!(pc.acts.is_empty(), "{:?}", pc.acts);
    }

    /// The leak that this limit is for: 32 MB a second. One warning, one leave at the limit, and
    /// when the world's memory comes back everything starts over.
    #[test]
    fn a_leak_in_the_world_warns_once_and_leaves_once_and_may_do_so_again() {
        let mut pc = Pretend::new(MemoryLimit::Auto, PC_16);
        for round in 1..=2 {
            pc.enter();
            let at = pc.leak(1_200 * MIB, 32, 20 * GIB);
            assert!((12 * GIB..12 * GIB + 200 * MIB).contains(&at), "{at}");
            pc.leave();
            pc.stay(1_000 * MIB, 30);
            assert_eq!(pc.warnings().len(), round);
            assert_eq!(
                pc.steps()[2 * (round - 1)..],
                [Act::Leave(Reason::Limit), Act::Settled { helped: true }]
            );
        }
        // The warning came minutes before the end, by the growth alone.
        assert_eq!(pc.warnings()[0], Warning::Growing);
        let at = |wanted: Act| pc.acts.iter().find(|(_, act)| *act == wanted).unwrap().0;
        let lead = at(Act::Leave(Reason::Limit)) - at(Act::Warn(Warning::Growing));
        assert!(lead > 60, "{lead} seconds");
    }

    /// A leak that is not the world's: it is left once, the player hears that it did not help and
    /// can play on; no second leave, and the game closes only where the cap is.
    #[test]
    fn a_leak_elsewhere_leaves_once_and_closes_at_the_cap() {
        let mut pc = Pretend::new(MemoryLimit::Auto, PC_16);
        pc.enter();
        let at = pc.leak(1_200 * MIB, 50, 20 * GIB);
        pc.leave();
        pc.stay(at, 60);
        pc.enter();
        pc.stay(at + 300 * MIB, 600);
        assert_eq!(
            pc.steps(),
            [Act::Leave(Reason::Limit), Act::Settled { helped: false }]
        );
        assert_eq!(pc.warnings().len(), 1);
        let at = pc.leak(at + 300 * MIB, 50, 20 * GIB);
        assert_eq!(pc.steps()[2..], [RAISE, Act::Close(Reason::Limit)]);
        assert!(at < 15 * GIB, "{at}");
        pc.stay(at, 60);
        assert_eq!(pc.steps().len(), 4, "nothing after the close");
    }

    /// What stays after a leave may already be close to the cap, as when a small limit was set: as
    /// long as it does not grow, the player plays on. A leak that goes on ends at the cap, which
    /// has moved once and no further.
    #[test]
    fn a_leave_that_freed_little_near_the_cap_lets_the_player_play_on() {
        let mut pc = Pretend::new(MemoryLimit::Gigabytes(4), PC_16);
        pc.enter();
        pc.go(40, |s| 740 * MIB + (s * 104.0) as u64 * MIB);
        pc.leave();
        pc.stay(4_800 * MIB, 60);
        pc.enter();
        pc.stay(4_900 * MIB, 600);
        assert_eq!(
            pc.steps(),
            [
                Act::Leave(Reason::Limit),
                RAISE,
                Act::Settled { helped: false }
            ]
        );
        let at = pc.leak(4_900 * MIB, 200, 20 * GIB);
        assert_eq!(pc.steps()[3..], [RAISE, Act::Close(Reason::Limit)]);
        assert!(at < 5_700 * MIB, "{at}");
    }

    /// 200 MB a second that no leave stops: from the limit to the close it takes little more than
    /// the room above the limit.
    #[test]
    fn a_fast_leak_that_goes_on_is_closed_soon() {
        let mut pc = Pretend::new(MemoryLimit::Gigabytes(2), PC_16);
        pc.enter();
        let mut at = pc.leak(1_000 * MIB, 200, 20 * GIB);
        pc.leave();
        while !pc.steps().contains(&Act::Close(Reason::Limit)) {
            at += 50 * MIB;
            assert!(at < 4 * GIB, "{:?}", pc.steps());
            pc.look(at);
        }
        assert_eq!(
            pc.steps(),
            [
                Act::Leave(Reason::Limit),
                RAISE,
                Act::Settled { helped: false },
                RAISE,
                Act::Close(Reason::Limit)
            ]
        );
    }

    /// In the menus there is no world to leave: a warning, then the close at the cap.
    #[test]
    fn a_leak_in_the_menus_closes_at_the_cap() {
        let mut pc = Pretend::new(MemoryLimit::Auto, PC_8);
        let at = pc.leak(740 * MIB, 100, 20 * GIB);
        assert_eq!(pc.steps(), [RAISE, Act::Close(Reason::Limit)]);
        assert_eq!(pc.warnings().len(), 1);
        assert!(at < 7 * GIB + 7 * GIB / 4, "{at}");
    }

    /// 200 MB a second under the smallest sensible limit: the world is left before the cap.
    #[test]
    fn a_fast_leak_is_left_before_the_cap() {
        let mut pc = Pretend::new(MemoryLimit::Gigabytes(2), PC_16);
        pc.enter();
        let at = pc.leak(1_000 * MIB, 200, 20 * GIB);
        assert_eq!(pc.steps(), [Act::Leave(Reason::Limit)]);
        assert!((2 * GIB..2 * GIB + 512 * MIB).contains(&at), "{at}");
    }

    /// The system's message that the cap was hit counts at once, before the use has stayed over
    /// the limit for long. A message that comes late, after the world's memory is free again, or
    /// about one enormous request in normal play, does nothing.
    #[test]
    fn a_hit_cap_acts_at_once() {
        let mut pc = Pretend::new(MemoryLimit::Gigabytes(2), PC_16);
        pc.enter();
        pc.stay(1_000 * MIB, 10);
        pc.look_with(1_000 * MIB, true);
        assert!(pc.acts.is_empty(), "{:?}", pc.acts);
        pc.look_with(2_200 * MIB, true);
        assert_eq!(pc.steps(), [RAISE, Act::Leave(Reason::Limit)]);
        pc.leave();
        pc.look_with(2_200 * MIB, true);
        assert_eq!(pc.steps().len(), 2, "the same hit once more");
        pc.look_with(1_000 * MIB, true);
        pc.look_with(1_000 * MIB, true);
        pc.enter();
        pc.look_with(1_000 * MIB, true);
        assert_eq!(pc.steps()[2..], [Act::Settled { helped: true }]);
    }

    /// A short peak above the limit is no reason to leave.
    #[test]
    fn a_short_peak_is_let_through() {
        let mut pc = Pretend::new(MemoryLimit::Gigabytes(4), PC_16);
        pc.enter();
        pc.stay(3_000 * MIB, 60);
        pc.go(1, |_| 4_300 * MIB);
        pc.stay(3_000 * MIB, 60);
        assert!(pc.acts.is_empty(), "{:?}", pc.acts);
    }

    /// Joining and leaving, and one large jump, are no steady growth.
    #[test]
    fn ups_and_downs_are_no_growth() {
        let mut pc = Pretend::new(MemoryLimit::Auto, PC_8);
        pc.enter();
        pc.go(900, |s| 1_200 * MIB + ((s % 40.0) * 80.0) as u64 * MIB);
        pc.stay(1_500 * MIB, 200);
        pc.stay(4_900 * MIB, 200);
        assert!(pc.acts.is_empty(), "{:?}", pc.acts);
    }

    /// Other programs use the PC's memory up: one word, no leave, however often it happens.
    #[test]
    fn other_programs_get_nobody_thrown_out() {
        let mut pc = Pretend::new(MemoryLimit::Auto, PC_16);
        pc.enter();
        pc.stay(3_000 * MIB, 60);
        for _ in 0..5 {
            pc.pc.can_commit = 300 * MIB;
            pc.stay(3_000 * MIB, 60);
            pc.pc.can_commit = 10 * GIB;
            pc.stay(3_000 * MIB, 60);
        }
        assert_eq!(pc.warnings(), [Warning::PcShort]);
        assert!(pc.steps().is_empty());
    }

    /// Without a page file the PC's end comes before the limit: a game that is large and still
    /// growing leaves, one that has stopped growing does not.
    #[test]
    fn a_pc_without_a_page_file_is_kept_from_running_out() {
        let mut pc = Pretend::new(MemoryLimit::Auto, PC_16);
        pc.enter();
        let start = pc.now;
        while pc.steps().is_empty() && pc.now - start < Duration::from_secs(600) {
            let grown = (pc.now - start).as_millis() as u64 * 100 * MIB / 1000;
            pc.pc.can_commit = (8 * GIB).saturating_sub(grown);
            pc.look(1_200 * MIB + grown);
        }
        assert_eq!(pc.steps(), [Act::Leave(Reason::PcFull)]);
        assert!(pc.pc.can_commit > 700 * MIB, "{}", pc.pc.can_commit);

        let mut calm = Pretend::new(MemoryLimit::Auto, PC_16);
        calm.enter();
        calm.go(40, |s| 740 * MIB + (s * 100.0) as u64 * MIB);
        calm.stay(4_740 * MIB, 60);
        calm.pc.can_commit = 600 * MIB;
        calm.stay(4_740 * MIB, 600);
        assert!(calm.steps().is_empty(), "{:?}", calm.steps());
    }

    /// Graphics memory over its budget: one word while the game is played, none in the background.
    #[test]
    fn full_graphics_memory_gets_one_word() {
        let mut pc = Pretend::new(MemoryLimit::Auto, PC_16);
        pc.enter();
        let full = Graphics {
            used: 6 * GIB,
            budget: 5 * GIB,
            shared: 2 * GIB,
            card: 6 * GIB,
        };
        pc.graphics = Some(full);
        pc.game.focused = false;
        pc.stay(8 * GIB, 60);
        assert!(pc.acts.is_empty(), "{:?}", pc.acts);
        pc.game.focused = true;
        pc.stay(8 * GIB, 5);
        assert!(pc.acts.is_empty(), "not at once: {:?}", pc.acts);
        pc.stay(8 * GIB, 600);
        assert_eq!(pc.warnings(), [Warning::Graphics]);
        assert!(pc.steps().is_empty());
    }

    /// Off does nothing, and a limit set in a running game acts by its own figures.
    #[test]
    fn the_option_applies_at_once() {
        let mut pc = Pretend::new(MemoryLimit::Off, PC_8);
        pc.enter();
        pc.stay(30 * GIB, 60);
        assert!(pc.acts.is_empty());
        let look = Look::default();
        assert_eq!(pc.rules.cap(pc.now, &look, pc.game), None);
        pc.rules.set(MemoryLimit::Gigabytes(4), 2_000 * MIB);
        assert_eq!(pc.rules.limit(), Some(4 * GIB));
        pc.stay(3_000 * MIB, 60);
        assert!(pc.acts.is_empty());
        let at = pc.leak(3_000 * MIB, 50, 20 * GIB);
        assert_eq!(pc.steps(), [Act::Leave(Reason::Limit)]);
        assert!(at < 4_400 * MIB, "{at}");
    }

    /// The player clicks through the sizes and stops at one below what the world takes: they are
    /// not thrown out for a click. The world may take a little more, a leak in it still ends, and
    /// the next world plays under the limit as it was set.
    #[test]
    fn a_limit_below_the_use_does_not_end_the_world() {
        let mut pc = Pretend::new(MemoryLimit::Auto, PC_16);
        pc.enter();
        pc.stay(4_800 * MIB, 60);
        pc.rules.set(MemoryLimit::Gigabytes(3), 4_800 * MIB);
        pc.stay(4_900 * MIB, 600);
        assert!(pc.steps().is_empty(), "{:?}", pc.steps());
        pc.leave();
        pc.stay(900 * MIB, 20);
        assert_eq!(pc.rules.limit(), Some(3 * GIB));

        pc.enter();
        pc.stay(2_000 * MIB, 20);
        pc.rules.set(MemoryLimit::Gigabytes(4), 2_000 * MIB);
        pc.rules.set(MemoryLimit::Gigabytes(3), 2_900 * MIB);
        let at = pc.leak(2_900 * MIB, 50, 20 * GIB);
        assert_eq!(pc.steps(), [Act::Leave(Reason::Limit)]);
        assert!(at < 4_300 * MIB, "{at}");
    }

    /// A limit below what the game needs before any world is open must not close it in its menus:
    /// nobody could change the option back.
    #[test]
    fn a_limit_below_the_menus_leaves_the_game_usable() {
        let mut pc = Pretend::new(MemoryLimit::Gigabytes(4), PC_16);
        pc.game.loading = true;
        pc.go(20, |s| 740 * MIB + (s * 588.0) as u64 * MIB);
        pc.game.loading = false;
        pc.stay(8_536 * MIB, 600);
        assert_eq!(pc.rules.limit(), Some(8_536 * MIB + GIB));
        assert!(pc.steps().is_empty(), "{:?}", pc.steps());
        assert!(pc.warnings().len() <= 1, "{:?}", pc.warnings());
    }

    /// Straight into a server from the start, or a pack switched on in a world: there is no level
    /// of the menus yet, and the large pack is still no leak.
    #[test]
    fn a_huge_resource_pack_in_a_world_that_was_joined_at_the_start() {
        let mut pc = Pretend::new(MemoryLimit::Auto, PC_8);
        pc.game.loading = true;
        pc.enter();
        pc.go(20, |s| 740 * MIB + (s * 588.0) as u64 * MIB);
        pc.game.loading = false;
        pc.stay(9_000 * MIB, 8);
        pc.go(40, |s| 9_000 * MIB + (s * 50.0) as u64 * MIB);
        pc.stay(11_000 * MIB, 600);
        assert!(pc.acts.is_empty(), "{:?}", pc.acts);
    }

    /// After a leave because the PC ran out, one that freed little is not tried again: the cap
    /// keeps the PC's last memory free, and the game closes only when that is reached.
    #[test]
    fn a_pc_that_stays_full_gets_no_second_leave() {
        let mut pc = Pretend::new(MemoryLimit::Auto, PC_16);
        pc.enter();
        let mut used = 1_200 * MIB;
        let mut room = 6 * GIB;
        while pc.steps().is_empty() {
            used += 50 * MIB;
            room = room.saturating_sub(50 * MIB);
            pc.pc.can_commit = room;
            pc.look(used);
        }
        assert_eq!(pc.steps(), [Act::Leave(Reason::PcFull)]);
        pc.leave();
        pc.stay(used, 10);
        assert_eq!(pc.steps()[1..], [Act::Settled { helped: false }]);
        pc.enter();
        pc.stay(used + 60 * MIB, 300);
        assert_eq!(pc.steps().len(), 2, "{:?}", pc.steps());
        let look = Look {
            committed: used + 60 * MIB,
            pc: Some(pc.pc),
            ..Look::default()
        };
        let cap = pc.rules.cap(pc.now, &look, pc.game).expect("a cap");
        assert_eq!(cap.commit, look.committed + pc.pc.can_commit - PC_KEEP);
        while pc.steps().len() == 2 && room > 0 {
            used += 50 * MIB;
            room = room.saturating_sub(50 * MIB);
            pc.pc.can_commit = room;
            pc.look(used);
        }
        assert_eq!(pc.steps()[2..], [RAISE, Act::Close(Reason::PcFull)]);
        assert!(room > 0);
    }

    /// The game hangs at the raised cap: the process is ended, and only then.
    #[test]
    fn a_game_that_hangs_at_the_cap_is_ended() {
        let mut pc = Pretend::new(MemoryLimit::Gigabytes(2), PC_16);
        pc.enter();
        pc.look_with(2_900 * MIB, true);
        let Some((_, Act::Raise(cap, Reason::Limit))) = pc.acts.first().copied() else {
            panic!("{:?}", pc.acts);
        };
        assert_eq!((cap.commit, cap.reserve), (3 * GIB, 512 * MIB));
        // It leaves the world late: nothing is ended while there is room.
        pc.stay(3_300 * MIB, 5);
        assert!(!pc.steps().contains(&Act::End), "{:?}", pc.steps());
        pc.stay(cap.commit + cap.reserve - 10 * MIB, 5);
        assert_eq!(pc.steps().last(), Some(&Act::End));
    }

    /// A game that hangs and leaks on a PC with less left than the limit allows is ended while the
    /// PC still has memory: in its menus and in a world, whatever the graphics card. A leak that
    /// fills the PC between two looks ends as well. The cap refuses here as Windows does.
    #[test]
    fn a_game_that_hangs_is_ended_before_the_pc_runs_out() {
        let card = Graphics {
            used: 500 * MIB,
            budget: 15 * GIB,
            shared: 0,
            card: 16 * GIB,
        };
        for case in 0..12 {
            let graphics = (case % 2 == 0).then_some(card);
            let in_world = case % 4 < 2;
            let rate = [100, 1000, 4000][case / 4];
            let mut pc = Pretend::new(MemoryLimit::Auto, PC_16);
            pc.graphics = graphics;
            pc.game.in_world = in_world;
            let mut committed = 900 * MIB + graphics.map_or(0, |card| card.used);
            let mut room = 3 * GIB;
            // What the process may commit, and how much more once.
            let (mut most, mut reserve, mut hit) = (u64::MAX, 0, false);
            while pc.steps().last() != Some(&Act::End) {
                let (now, seen) = (pc.now, pc.acts.len());
                pc.pc.can_commit = room;
                pc.look_with(committed, hit);
                hit = false;
                for (_, act) in &pc.acts[seen..] {
                    if let Act::Raise(from, _) = act {
                        (most, reserve) = (from.commit + from.reserve, 0);
                    }
                }
                if !pc.rules.cap_stays() {
                    let look = Look {
                        committed,
                        graphics,
                        pc: Some(pc.pc),
                        ..Look::default()
                    };
                    let cap = pc.rules.cap(now, &look, pc.game).expect("a cap");
                    (most, reserve) = (cap.commit, cap.reserve);
                }
                let wants = (pc.now - now).as_millis() as u64 * rate * MIB / 1000;
                if committed + wants > most && reserve > 0 {
                    (most, reserve, hit) = (most + reserve, 0, true);
                }
                let gets = wants.min(most.saturating_sub(committed)).min(room);
                room -= gets;
                committed += gets;
                assert!(
                    (room > 0 || rate == 4000) && pc.now < Duration::from_secs(120),
                    "{in_world}, {rate} MB/s, {graphics:?}: {:?}",
                    pc.acts
                );
            }
        }
    }

    /// A large graphics card gives a leak in the PC's memory no more room: the cap follows what the
    /// game has on the card, with room for ray tracing to start, and a game that hangs is ended by
    /// what it holds in the PC's memory.
    #[test]
    fn a_large_graphics_card_makes_no_room_for_a_leak() {
        let mut pc = Pretend::new(MemoryLimit::Auto, PC_16);
        pc.graphics = Some(Graphics {
            used: GIB,
            budget: 23 * GIB,
            shared: 0,
            card: 24 * GIB,
        });
        pc.enter();
        pc.stay(3 * GIB, 10);
        let look = Look {
            committed: 3 * GIB,
            graphics: pc.graphics,
            pc: Some(pc.pc),
            ..Look::default()
        };
        let cap = pc.rules.cap(pc.now, &look, pc.game).expect("a cap");
        assert_eq!(cap.commit, (12 + 3 + 1 + 4) * GIB);

        let mut committed = 3 * GIB;
        while !pc.steps().contains(&Act::End) {
            committed += 100 * MIB;
            assert!(committed < 19 * GIB, "{:?}", pc.steps());
            pc.look(committed);
        }
        assert_eq!(
            pc.steps(),
            [Act::Leave(Reason::Limit), RAISE, Act::End],
            "it never left"
        );
        assert!(committed > 17 * GIB, "{committed}");
    }

    /// The looks are two seconds apart in normal play and close together only near an edge.
    #[test]
    fn looks_are_rare_in_normal_play() {
        let rules = Rules::new(MemoryLimit::Auto, PC_16);
        let look = |committed, can_commit| Look {
            committed,
            pc: Some(Pc {
                can_commit,
                ..Pc::default()
            }),
            ..Look::default()
        };
        let next = |committed, can_commit, grew| {
            rules
                .next_look(&look(committed, can_commit), grew)
                .as_millis()
        };
        assert_eq!(next(2 * GIB, 20 * GIB, 0), 2000);
        assert_eq!(next(2 * GIB, 20 * GIB, 300 * MIB), 500);
        assert_eq!(next(9 * GIB, 20 * GIB, 0), 500);
        assert_eq!(next(11 * GIB, 20 * GIB, 0), 250);
        assert_eq!(next(2 * GIB, GIB, 0), 250);
    }
}
