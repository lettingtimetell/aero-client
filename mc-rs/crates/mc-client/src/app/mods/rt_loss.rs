//! What a lost graphics device, or a graphics driver that ends the game, means for the Ray Traced
//! shader pack.
//!
//! Ray tracing is the hardest work this game gives a graphics card. A driver that gives up on it
//! takes the device away, and the game ends; one whose compiler fails on the pack's shaders can take
//! the whole game down with it. Started again with the pack still on, the game would only end the
//! same way. So the next start leaves the pack off, and its menu entry says why
//! ([`RayTracing::DeviceLost`], [`RayTracing::EndedWhileBuilding`]) until the player switches it on
//! again, which is a fresh try.
//!
//! `<gameDir>/ray-tracing-run.txt` carries this from one start to the next ([`Mark`]):
//!
//! - `state=building` while the graphics driver builds the pack's passes, which starts on the title
//!   screen: a driver that ends the game over them would do it at every start, before anybody could
//!   switch the pack off. Passes that are there, switching the pack off and every end that the game
//!   comes to by itself remove it. A killed process and a power cut leave it as well: that costs one
//!   switch in the menu.
//! - `state=running` while the pack ray traces a world. Leaving the world, switching the pack off
//!   and a normal end remove it. A start that finds it knows only that the last game ended some
//!   other way: a crash anywhere in it, a killed process, a power cut. The log says so, and nothing
//!   changes.
//! - `state=lost` from the moment the device is reported lost with the pack on. The thread that
//!   meets the loss writes it ([`DeviceHealth::on_loss`]): the frame loop may be stuck in the
//!   driver by then, and the driver may take the whole process down.
//! - `state=off` once a start has switched the pack off because of a lost device, and
//!   `state=off-building` because of a game that ended while the passes were being built.
//!
//! Only the game itself keeps the file ([`Client::ray_tracing_before_start`], from `main`). A client
//! in a test or a benchmark writes nothing.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use mc_mods::mods::shaders_raytraced::ID;
use mc_render::gpu_health::DeviceHealth;
use mc_render::{Gpu, RayTracing};

use super::graphics_api::StartCheck;
use super::ModRuntime;
use crate::app::Client;

/// The file, in the game folder.
pub(super) const RUN_FILE: &str = "ray-tracing-run.txt";

/// What the file says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// The graphics driver builds the pack's passes.
    Building,
    /// The pack ray traces a world.
    Running,
    /// The device was lost with the pack on.
    Lost,
    /// A start switched the pack off because the device was lost.
    Off,
    /// A start switched the pack off because the game had ended while the passes were being built.
    OffBuilding,
}

impl Mark {
    const ALL: [Self; 5] = [
        Self::Building,
        Self::Running,
        Self::Lost,
        Self::Off,
        Self::OffBuilding,
    ];

    fn as_str(self) -> &'static str {
        match self {
            Self::Building => "building",
            Self::Running => "running",
            Self::Lost => "lost",
            Self::Off => "off",
            Self::OffBuilding => "off-building",
        }
    }

    /// Why the pack is off after a start that found this mark; `None`: it is not off because of it.
    fn why_off(self) -> Option<RayTracing> {
        match self {
            Self::Lost | Self::Off => Some(RayTracing::DeviceLost),
            Self::Building | Self::OffBuilding => Some(RayTracing::EndedWhileBuilding),
            Self::Running => None,
        }
    }

    /// `None` for anything but a file this game wrote whole.
    fn parse(text: &str) -> Option<Self> {
        let state = text
            .lines()
            .find_map(|line| line.trim().strip_prefix("state="))?;
        Self::ALL.into_iter().find(|mark| mark.as_str() == state)
    }
}

/// What the graphics driver has to do for the pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Busy {
    /// It builds the pack's passes, for a world or ahead of one.
    Building,
    /// It ray traces a world.
    Tracing,
}

impl Busy {
    fn mark(self) -> Mark {
        match self {
            Self::Building => Mark::Building,
            Self::Tracing => Mark::Running,
        }
    }
}

/// The file, while this game keeps it.
#[derive(Debug, Default)]
struct RunFile {
    /// `None`: this game keeps none.
    path: Option<PathBuf>,
    /// What this game wrote last, or found and left there.
    mark: Option<Mark>,
}

impl RunFile {
    /// Say `mark`. In the game that lost its device nothing replaces that. Returns whether the file
    /// changed.
    fn write(&mut self, mark: Mark) -> bool {
        if self.mark == Some(Mark::Lost) || self.mark == Some(mark) {
            return false;
        }
        let Some(path) = &self.path else {
            return false;
        };
        if let Err(error) = std::fs::write(path, format!("state={}\n", mark.as_str())) {
            tracing::warn!(%error, mark = mark.as_str(), "could not write {RUN_FILE}");
            return false;
        }
        self.mark = Some(mark);
        true
    }

    /// Remove the file if it says `mark`. Another game in the same folder may have written it anew:
    /// its loss stays.
    fn remove(&mut self, mark: Mark) {
        if self.mark != Some(mark) {
            return;
        }
        self.mark = None;
        let Some(path) = &self.path else {
            return;
        };
        let says = std::fs::read_to_string(path).ok();
        if says.as_deref().and_then(Mark::parse) == Some(mark) {
            if let Err(error) = std::fs::remove_file(path) {
                tracing::warn!(%error, "could not remove {RUN_FILE}");
            }
        }
    }
}

/// The part the thread that meets a loss shares with the frame loop.
#[derive(Debug, Default)]
struct Shared {
    /// The pack is on and the device was made to ray trace: a loss is put down to the pack.
    to_blame: AtomicBool,
    file: Mutex<RunFile>,
}

impl Shared {
    fn file(&self) -> MutexGuard<'_, RunFile> {
        self.file.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The device was lost: with the pack on, note it for the next start. `start`, the graphics
    /// API's check of this start, then leaves the API alone: one suspect at a time, and a start
    /// without the pack will tell whether it was the API. On any thread; a second call changes
    /// nothing, but returns only once the first is done.
    fn device_lost(&self, start: &StartCheck) {
        if !self.to_blame.load(Ordering::Acquire) {
            return;
        }
        if self.file().write(Mark::Lost) {
            tracing::warn!(
                "the Ray Traced shader pack was on when the graphics device was lost: the next \
                 start leaves it off"
            );
        }
        start.excuse_api();
    }
}

/// The Ray Traced pack and the graphics device it runs on, in this game and the last one.
#[derive(Debug, Default)]
pub(super) struct RtLoss {
    shared: Arc<Shared>,
    /// The device ray traces: this game started with the pack on.
    device_traces: bool,
    /// What the driver had to do in the last frame.
    busy: Option<Busy>,
    /// Why the game switched the pack off, while nobody has switched it on since.
    switched_off: Option<RayTracing>,
}

impl RtLoss {
    /// Why the pack is off, for its menu entry, if the game itself switched it off.
    pub(super) fn switched_off(&self) -> Option<RayTracing> {
        self.switched_off
    }

    /// Before the window opens: act on what the last game left in `game_dir`, and keep the file
    /// from now on.
    fn start(&mut self, game_dir: &Path, mods: &mut ModRuntime) {
        let path = game_dir.join(RUN_FILE);
        let found = std::fs::read_to_string(&path).ok();
        let mark = found.as_deref().and_then(Mark::parse);
        if found.is_some() && mark.is_none() {
            // Damaged: it says nothing.
            let _ = std::fs::remove_file(&path);
        }
        let mut file = RunFile {
            path: Some(path),
            mark,
        };
        match mark {
            Some(found @ (Mark::Lost | Mark::Building)) => {
                let (off, happened) = if found == Mark::Lost {
                    let lost = "lost the graphics device with the Ray Traced shader pack on";
                    (Mark::Off, lost)
                } else {
                    let building =
                        "ended while the graphics driver built the Ray Traced shader pack's passes";
                    (Mark::OffBuilding, building)
                };
                tracing::warn!(
                    "the last game {happened}: the pack is off until it is switched on again"
                );
                // The settings first: a start that ends in between does this again.
                if mods.settings.set_enabled(ID, false) {
                    mods.flush();
                }
                file.mark = None;
                if !file.write(off) {
                    file.mark = Some(found);
                }
                self.switched_off = off.why_off();
            }
            Some(off @ (Mark::Off | Mark::OffBuilding)) => {
                if mods.settings.enabled(ID) {
                    // Switched on in the settings file: a fresh try all the same.
                    file.remove(off);
                } else {
                    self.switched_off = off.why_off();
                }
            }
            Some(Mark::Running) => {
                tracing::info!(
                    "the last game did not end normally while the Ray Traced shader pack ran; no \
                     lost graphics device was reported, so nothing changes"
                );
                file.remove(Mark::Running);
            }
            None => {}
        }
        *self.shared.file() = file;
    }

    /// The game has its graphics device, which ray traces or not. From now on the thread that meets
    /// a loss notes it.
    pub(super) fn context_ready(&mut self, traces: bool, device: &DeviceHealth, start: StartCheck) {
        self.device_traces = traces;
        // Such a device is only made for the pack.
        self.shared.to_blame.store(traces, Ordering::Release);
        let shared = Arc::clone(&self.shared);
        device.on_loss(move || shared.device_lost(&start));
    }

    /// [`Client::ray_tracing_shutdown`]. The mark of a world that is being traced stays: it is no
    /// more than a line in the next start's log.
    fn shut_down(&mut self) {
        if self.busy == Some(Busy::Building) {
            self.set_busy(None);
        }
    }

    /// The settings were read: the pack is on or off.
    pub(super) fn pack_switched(&mut self, on: bool) {
        self.shared
            .to_blame
            .store(on && self.device_traces, Ordering::Release);
        if !on {
            self.set_busy(None);
        } else if self.switched_off.take().is_some() {
            // The last game's end is dealt with, however the pack was switched on.
            let mut file = self.shared.file();
            if let Some(mark) = file.mark {
                file.remove(mark);
            }
        }
    }

    /// Each frame while a pack is on, before the driver gets the frame's work: what it has to do for
    /// the ray traced one. One compare, and a small file written or removed when it changes.
    pub(super) fn set_busy(&mut self, busy: Option<Busy>) {
        let before = std::mem::replace(&mut self.busy, busy);
        if before == busy {
            return;
        }
        let mut file = self.shared.file();
        if let Some(busy) = busy {
            file.write(busy.mark());
        } else if let Some(before) = before {
            file.remove(before.mark());
        }
    }
}

impl Client {
    /// Before the window opens (`main`), so before the shell asks whether to start with ray tracing:
    /// if the last game lost its graphics device with the Ray Traced pack on, or ended while the
    /// driver was building the pack's passes, the pack goes off.
    pub fn ray_tracing_before_start(&mut self) {
        self.tw_shaders
            .loss
            .start(&self.config.game_dir, &mut self.mods);
    }

    /// The GPU context exists (`ShellApp::init`): a loss is noted from now on.
    pub(crate) fn ray_tracing_context_ready(&mut self, gpu: &Gpu) {
        let start = self.graphics_api.start_check();
        let traces = gpu.supports_ray_tracing();
        let loss = &mut self.tw_shaders.loss;
        loss.context_ready(traces, gpu.device_health(), start);
    }

    /// `ShellApp::device_lost`: the frame loop has seen the loss, and the game is about to end. The
    /// thread that met the loss may still be noting it; this returns once that is done.
    pub(crate) fn ray_tracing_device_lost(&self) {
        let start = self.graphics_api.start_check();
        self.tw_shaders.loss.shared.device_lost(&start);
    }

    /// The game shuts down by itself, with an error or without ([`Client::shutdown`]): no graphics
    /// driver ended it over the pack's passes, even if they are still being built.
    pub(crate) fn ray_tracing_shutdown(&mut self) {
        self.tw_shaders.loss.shut_down();
    }

    /// The game ended normally (`main`).
    pub fn ray_tracing_ended_normally(&mut self) {
        self.tw_shaders.loss.set_busy(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wgpu::DeviceLostReason;

    /// One game folder across starts. A start that simply follows another one is a game that
    /// crashed, was killed or lost its power.
    struct Game {
        dir: tempfile::TempDir,
        mods: ModRuntime,
        loss: RtLoss,
        device: Arc<DeviceHealth>,
    }

    impl Game {
        /// A game folder with the pack on or off in the saved settings, and its first start.
        fn new(pack_on: bool) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut mods = ModRuntime::load(dir.path());
            mods.settings.set_enabled(ID, pack_on);
            mods.flush();
            let mut game = Self {
                dir,
                mods,
                loss: RtLoss::default(),
                device: Arc::default(),
            };
            game.start();
            game
        }

        /// A new process reads the folder and gets a device, which ray traces only if the pack is
        /// on by then.
        fn start(&mut self) {
            self.start_on(true);
        }

        /// [`Self::start`] on a graphics card (and API) that can ray trace, or one that can't.
        fn start_on(&mut self, card_traces: bool) {
            self.mods = ModRuntime::load(self.dir.path());
            self.loss = RtLoss::default();
            self.device = Arc::default();
            self.loss.start(self.dir.path(), &mut self.mods);
            let on = self.pack_on();
            self.loss
                .context_ready(card_traces && on, &self.device, StartCheck::default());
            self.loss.pack_switched(on);
        }

        /// The player moves the pack's switch.
        fn switch(&mut self, on: bool) {
            self.mods.settings.set_enabled(ID, on);
            self.mods.flush();
            self.loss.pack_switched(on);
        }

        fn pack_on(&self) -> bool {
            self.mods.settings.enabled(ID)
        }

        /// The driver reports the device lost, to a thread that is not the frame loop's.
        fn lose_device(&self) {
            let device = Arc::clone(&self.device);
            std::thread::spawn(move || {
                device.mark_lost(DeviceLostReason::Unknown, "Device is lost");
            })
            .join()
            .expect("the loss is noted without a panic");
        }

        fn file(&self) -> Option<String> {
            std::fs::read_to_string(self.dir.path().join(RUN_FILE)).ok()
        }
    }

    const BUILDING: Option<&str> = Some("state=building\n");
    const RUNNING: Option<&str> = Some("state=running\n");
    const LOST: Option<&str> = Some("state=lost\n");
    const OFF: Option<&str> = Some("state=off\n");
    const OFF_BUILDING: Option<&str> = Some("state=off-building\n");

    /// What the frame loop reports.
    const BUILDS: Option<Busy> = Some(Busy::Building);
    const TRACING: Option<Busy> = Some(Busy::Tracing);

    /// What the pack's menu entry says.
    const SAYS_LOST: Option<RayTracing> = Some(RayTracing::DeviceLost);
    const SAYS_ENDED: Option<RayTracing> = Some(RayTracing::EndedWhileBuilding);

    /// The whole way: the loss is on disk before the frame loop hears of it and stays there
    /// whatever the game still does; the next start switches the pack off, for good, and says so;
    /// so does the one after; switching the pack on is a fresh try.
    #[test]
    fn a_lost_device_leaves_the_pack_off_until_it_is_switched_on_again() {
        let mut game = Game::new(true);
        assert_eq!(game.file(), None, "nothing traced yet");
        game.loss.set_busy(TRACING);
        assert_eq!(game.file().as_deref(), RUNNING);
        game.lose_device();
        assert_eq!(game.file().as_deref(), LOST);
        game.loss.set_busy(None);
        game.loss.set_busy(TRACING);
        game.loss.pack_switched(false);
        game.loss.pack_switched(true);
        game.loss.shared.device_lost(&StartCheck::default());
        assert_eq!(game.file().as_deref(), LOST);
        assert_eq!(
            game.loss.switched_off(),
            None,
            "only the next start does that"
        );

        for _ in 0..2 {
            game.start();
            assert!(!game.pack_on());
            assert_eq!(game.loss.switched_off(), SAYS_LOST);
            assert_eq!(game.file().as_deref(), OFF);
        }
        let saved = ModRuntime::load(game.dir.path());
        assert!(!saved.settings.enabled(ID), "off in the settings file too");

        game.switch(true);
        assert_eq!(game.loss.switched_off(), None);
        assert_eq!(game.file(), None);
        game.start();
        assert!(game.pack_on() && game.loss.switched_off().is_none());
        game.loss.set_busy(TRACING);
        game.lose_device();
        game.start();
        assert!(!game.pack_on(), "once more");
        assert_eq!(game.loss.switched_off(), SAYS_LOST);
    }

    /// A device made for the pack may be lost before a world is traced: on the title screen, where
    /// the pack gets ready.
    #[test]
    fn a_loss_before_the_first_world_counts_too() {
        let mut game = Game::new(true);
        game.lose_device();
        assert_eq!(game.file().as_deref(), LOST);
        game.start();
        assert!(!game.pack_on());
        assert_eq!(game.loss.switched_off(), SAYS_LOST);
    }

    /// A driver that takes the whole game down while it builds the passes leaves nothing else
    /// behind. The next start switches the pack off, for good, and says so; so does the one after;
    /// switching the pack on is a fresh try, which may end the same way.
    #[test]
    fn a_game_that_ended_while_the_passes_were_built_leaves_the_pack_off() {
        let mut game = Game::new(true);
        game.loss.set_busy(BUILDS);
        assert_eq!(game.file().as_deref(), BUILDING);
        for _ in 0..2 {
            game.start();
            assert!(!game.pack_on());
            assert_eq!(game.loss.switched_off(), SAYS_ENDED);
            assert_eq!(game.file().as_deref(), OFF_BUILDING);
        }
        let saved = ModRuntime::load(game.dir.path());
        assert!(!saved.settings.enabled(ID), "off in the settings file too");

        game.switch(true);
        assert_eq!(game.loss.switched_off(), None);
        assert_eq!(game.file(), None);
        game.start();
        assert!(game.pack_on() && game.loss.switched_off().is_none());
        game.loss.set_busy(BUILDS);
        game.start();
        assert!(!game.pack_on(), "once more");
        assert_eq!(game.loss.switched_off(), SAYS_ENDED);
    }

    /// Passes that are there, the pack's switch and every end the game comes to by itself: no start
    /// after them blames the driver.
    #[test]
    fn passes_that_got_ready_or_were_given_up_leave_no_mark() {
        let mut game = Game::new(true);
        game.loss.set_busy(BUILDS);
        game.loss.set_busy(None);
        assert_eq!(game.file(), None, "ready on the title screen");
        game.loss.set_busy(BUILDS);
        game.loss.set_busy(TRACING);
        assert_eq!(game.file().as_deref(), RUNNING, "ready in a world");
        game.loss.shut_down();
        assert_eq!(
            game.file().as_deref(),
            RUNNING,
            "only a normal end removes a world's"
        );
        game.loss.set_busy(BUILDS);
        assert_eq!(game.file().as_deref(), BUILDING);
        game.loss.shut_down();
        assert_eq!(
            game.file(),
            None,
            "the window was closed, or an error was reported"
        );
        game.loss.set_busy(BUILDS);
        game.switch(false);
        assert_eq!(game.file(), None);
        game.switch(true);
        game.start();
        assert!(game.pack_on() && game.loss.switched_off().is_none());
    }

    /// A loss says more than an end, whichever comes last.
    #[test]
    fn a_device_lost_while_the_passes_are_built_is_a_lost_device() {
        let mut game = Game::new(true);
        game.loss.set_busy(BUILDS);
        game.lose_device();
        assert_eq!(game.file().as_deref(), LOST);
        game.loss.shut_down();
        game.loss.set_busy(BUILDS);
        assert_eq!(game.file().as_deref(), LOST);
        game.start();
        assert!(!game.pack_on());
        assert_eq!(game.loss.switched_off(), SAYS_LOST);
    }

    #[test]
    fn a_crash_a_kill_and_a_power_cut_blame_nothing() {
        let mut game = Game::new(true);
        game.loss.set_busy(TRACING);
        assert_eq!(game.file().as_deref(), RUNNING);
        game.start();
        assert!(game.pack_on() && game.loss.switched_off().is_none());
        assert_eq!(game.file(), None, "said once");
    }

    #[test]
    fn a_world_left_the_pack_off_and_a_normal_end_leave_no_mark() {
        let mut game = Game::new(true);
        for _ in 0..2 {
            game.loss.set_busy(TRACING);
            assert_eq!(game.file().as_deref(), RUNNING);
            game.loss.set_busy(None);
            assert_eq!(game.file(), None);
        }
        game.loss.set_busy(TRACING);
        game.switch(false);
        assert_eq!(game.file(), None);
    }

    /// A loss is the pack's only while the pack is on and the device was made to ray trace, and a
    /// device the game destroys itself is not lost.
    #[test]
    fn other_losses_are_not_the_packs() {
        let off = Game::new(false);
        off.lose_device();
        assert_eq!(off.file(), None, "the pack is off");

        let mut without = Game::new(true);
        without.start_on(false);
        without.lose_device();
        assert_eq!(without.file(), None, "a device without ray tracing");

        let mut switched = Game::new(true);
        switched.switch(false);
        switched.lose_device();
        assert_eq!(switched.file(), None, "switched off since");

        let destroyed = Game::new(true);
        destroyed.device.mark_lost(DeviceLostReason::Destroyed, "");
        assert_eq!(destroyed.file(), None);
    }

    #[test]
    fn a_damaged_file_says_nothing() {
        let mut game = Game::new(true);
        for text in [
            "",
            "state=",
            "state=lo",
            "lost",
            "state=lost?\n",
            "\0\0\0\0",
        ] {
            assert_eq!(Mark::parse(text), None, "{text:?}");
            std::fs::write(game.dir.path().join(RUN_FILE), text).expect("write");
            game.start();
            assert!(
                game.pack_on() && game.loss.switched_off().is_none(),
                "{text:?}"
            );
            assert_eq!(game.file(), None, "{text:?}");
        }
        for mark in Mark::ALL {
            let text = format!("state={}\r\n", mark.as_str());
            assert_eq!(Mark::parse(&text), Some(mark), "{text:?}");
        }
    }

    /// Switched on in the settings file instead of the menu.
    #[test]
    fn the_settings_file_can_switch_the_pack_on_again() {
        let mut game = Game::new(true);
        for says in [SAYS_LOST, SAYS_ENDED] {
            if says == SAYS_LOST {
                game.lose_device();
            } else {
                game.loss.set_busy(BUILDS);
            }
            game.start();
            assert_eq!(game.loss.switched_off(), says);
            let mut mods = ModRuntime::load(game.dir.path());
            mods.settings.set_enabled(ID, true);
            mods.flush();
            game.start();
            assert!(game.pack_on() && game.loss.switched_off().is_none());
            assert_eq!(game.file(), None);
        }
    }

    /// Two games in one folder: the one that ends normally leaves the other's loss there.
    #[test]
    fn another_games_loss_stays() {
        let mut first = Game::new(true);
        first.loss.set_busy(TRACING);
        std::fs::write(first.dir.path().join(RUN_FILE), "state=lost\n").expect("write");
        first.loss.set_busy(None);
        assert_eq!(first.file().as_deref(), LOST);
    }

    /// A client nobody called [`Client::ray_tracing_before_start`] on: a test, a benchmark.
    #[test]
    fn a_client_that_is_not_the_game_writes_nothing() {
        let mut loss = RtLoss::default();
        let device = DeviceHealth::default();
        loss.context_ready(true, &device, StartCheck::default());
        loss.pack_switched(true);
        loss.set_busy(BUILDS);
        loss.set_busy(TRACING);
        device.mark_lost(DeviceLostReason::Unknown, "Device is lost");
        assert_eq!(loss.shared.file().mark, None);
    }
}
