//! Discord Rich Presence's client half (`mc_mods::mods::discord_presence`, always on): one
//! presence thread ([`mc_discord::Presence`]) for the run, started on the first frame, told where
//! the player is whenever that changes. Discord's own settings decide who sees it.
//!
//! | hook | where | cost |
//! |---|---|---|
//! | [`Client::discord_frame`] | end of `Client::frame` | a `u64` compare, two `bool`s, an enum compare |
//! | [`Client::discord_shutdown`] | `Client::shutdown` | waits up to [`SHUTDOWN_WAIT`] for the clear |
//!
//! * **What Discord learns:** a [`Status`] and nothing else: in the menus, in game (a world is
//!   loaded, whatever screen is over it: the pause menu, the inventory, chat), or watching a
//!   replay. The type has no room for a server's address or name or a player's name.
//! * **The switch** (the client's own; players have none): on, the thread starts on the next frame (the first time) or connects again,
//!   and finds Discord when it runs (now or later); off, it takes the activity down and closes
//!   the pipe at once, and the thread waits with no connection and no timer. One thread serves
//!   the whole run, so a quick off and on never leaves two of them talking to Discord. The game
//!   thread never waits on Discord, except up to [`SHUTDOWN_WAIT`] at the exit.
//! * **Who may show one:** only the game's own process. `main` allows it for a run a person plays
//!   ([`ClientConfig::is_unattended`] false: no `--frames`, no `--replay` capture, no diagnostic
//!   simulation). Tests, examples and benchmarks build a `Client` without that `main`, so they never
//!   reach the Discord app of the machine they run on; under `cfg(test)` the factory makes a fake.
//!   When the factory makes nothing, it is asked again only after the switch goes off and on.
//!
//! [`ClientConfig::is_unattended`]: crate::app::ClientConfig::is_unattended

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mc_discord::{Presence, Status};
use mc_mods::mods::discord_presence::ID;
use mc_mods::ModSettings;

use super::super::Client;

/// The longest the game's exit waits for Discord to take the activity down. Discord also takes it
/// down by itself when the pipe closes with the process.
const SHUTDOWN_WAIT: Duration = Duration::from_millis(500);

/// Makes the presence when the switch turns on: the status to show first and the session's start
/// (Unix milliseconds), or `None` when this process shows none.
type MakePresence = dyn FnMut(Status, Option<u64>) -> Option<Presence>;

/// The presence's maker: [`Presence::start_discord`] in the game.
pub(crate) struct PresenceFactory(pub(crate) Box<MakePresence>);

impl Default for PresenceFactory {
    fn default() -> Self {
        // A test that installs no factory of its own gets a fake, never the real presence.
        #[cfg(test)]
        {
            PresenceFactory(Box::new(|_, _| Some(Presence::fake().0)))
        }
        #[cfg(not(test))]
        {
            PresenceFactory(Box::new(Presence::start_discord))
        }
    }
}

impl std::fmt::Debug for PresenceFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PresenceFactory(..)")
    }
}

/// The mod's state on the client (`Client::discord_presence`).
#[derive(Debug, Default)]
pub(crate) struct DiscordState {
    /// The settings generation the switch was read at (`0`: never; the store starts at 1).
    seen: u64,
    enabled: bool,
    /// The factory was asked since the switch went on.
    asked: bool,
    /// The run's presence thread, once the switch has been on.
    presence: Option<Presence>,
    /// The status the presence was last given (`None` while the switch is off).
    told: Option<Status>,
    pub(crate) factory: PresenceFactory,
}

impl DiscordState {
    /// One frame: follow the switch, start, hide or show the presence, pass on a changed
    /// status. `start_ms` is asked for only when the presence starts.
    fn frame(
        &mut self,
        settings: &ModSettings,
        status: Status,
        start_ms: impl FnOnce() -> Option<u64>,
    ) {
        if self.seen != settings.generation() {
            self.seen = settings.generation();
            let enabled = settings.enabled(ID);
            if enabled != self.enabled {
                self.enabled = enabled;
                if !enabled {
                    // The thread takes the activity down and closes the pipe at once, then waits
                    // for the switch to come back on.
                    if let Some(presence) = &self.presence {
                        presence.hide();
                    }
                    self.told = None;
                    // A process that showed none may be asked again at the next switch-on.
                    self.asked = self.presence.is_some();
                }
            }
        }
        if !self.enabled {
            return;
        }
        match &self.presence {
            None if !self.asked => {
                self.asked = true;
                self.presence = (self.factory.0)(status, start_ms());
                self.told = self.presence.as_ref().map(|_| status);
            }
            Some(presence) if self.told != Some(status) => {
                presence.set(status);
                self.told = Some(status);
            }
            _ => {}
        }
    }

    /// The exit: clear and close, waiting up to [`SHUTDOWN_WAIT`]. `true` when nothing is left
    /// running.
    fn shutdown(&mut self) -> bool {
        self.told = None;
        self.presence
            .take()
            .is_none_or(|presence| presence.stop(SHUTDOWN_WAIT))
    }
}

/// Where the player is, as Discord is told.
fn status_of(watching_replay: bool, in_world: bool) -> Status {
    if watching_replay {
        Status::Replay
    } else if in_world {
        Status::InGame
    } else {
        Status::Menus
    }
}

/// The wall-clock time of `started`, in Unix milliseconds.
fn unix_ms_at(started: Instant) -> Option<u64> {
    let then = SystemTime::now().checked_sub(started.elapsed())?;
    u64::try_from(then.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}

impl Client {
    /// At the end of `Client::frame`: the switch, and where the player is.
    pub(crate) fn discord_frame(&mut self) {
        let status = status_of(
            self.tw_play.playback.is_some(),
            self.machine.state().is_in_world(),
        );
        let started = self.started;
        self.discord_presence
            .frame(&self.mods.settings, status, || unix_ms_at(started));
    }

    /// In `Client::shutdown`: the activity is cleared before the game ends.
    pub(crate) fn discord_shutdown(&mut self) {
        if !self.discord_presence.shutdown() {
            tracing::debug!("Discord Rich Presence: the clear was still on its way at the exit");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};
    use crate::app::state::Transition;
    use mc_discord::{Command, FakeLog};
    use std::cell::RefCell;
    use std::rc::Rc;

    /// What a recording factory was asked for, and the log of each fake it made.
    type Made = Rc<RefCell<Vec<(Status, Option<u64>, FakeLog)>>>;

    /// A factory that makes fakes (or, with `make` false, nothing) and keeps what it was asked.
    fn recording_factory(make: bool) -> (PresenceFactory, Made, Rc<RefCell<usize>>) {
        let made: Made = Rc::default();
        let asked = Rc::new(RefCell::new(0));
        let (made_in, asked_in) = (Rc::clone(&made), Rc::clone(&asked));
        let factory = PresenceFactory(Box::new(move |status, start| {
            *asked_in.borrow_mut() += 1;
            if !make {
                return None;
            }
            let (presence, log) = Presence::fake();
            made_in.borrow_mut().push((status, start, log));
            Some(presence)
        }));
        (factory, made, asked)
    }

    /// The commands the `n`th fake got since the last look.
    fn commands(made: &Made, n: usize) -> Vec<Command> {
        made.borrow()[n].2.take()
    }

    /// Settings with the switch on.
    fn switched_on() -> ModSettings {
        let mut settings = ModSettings::new();
        settings.set_built_in(ID, true);
        settings
    }

    /// Always on: a fresh client, and one whose settings file says off (an earlier build had a
    /// switch for it), start the presence on their first frame.
    #[test]
    fn every_client_starts_one_on_its_first_frame() {
        let (saved_off, _) = ModSettings::from_json_str(
            r#"{"format":1,"mods":{"discord_presence":{"enabled":false}}}"#,
        );
        for settings in [ModSettings::new(), saved_off] {
            let mut state = DiscordState::default();
            let (factory, made, asked) = recording_factory(true);
            state.factory = factory;
            state.frame(&settings, Status::Menus, || None);
            assert_eq!(*asked.borrow(), 1);
            assert_eq!(made.borrow()[0].0, Status::Menus);
        }
    }

    /// Switched off, it never starts anything, frame after frame.
    #[test]
    fn switched_off_it_starts_nothing() {
        let mut settings = ModSettings::new();
        settings.set_built_in(ID, false);
        let mut state = DiscordState::default();
        let (factory, _made, asked) = recording_factory(true);
        state.factory = factory;
        for status in [Status::Menus, Status::InGame, Status::Replay] {
            state.frame(&settings, status, || panic!("asked for the start"));
        }
        assert_eq!(*asked.borrow(), 0);
        assert!(state.presence.is_none());
    }

    /// Switched on: the first frame starts the presence with the status of the moment and the
    /// session's start; later frames pass on a status only when it changes.
    #[test]
    fn on_it_starts_once_and_passes_on_only_changes() {
        let settings = switched_on();
        let mut state = DiscordState::default();
        let (factory, made, asked) = recording_factory(true);
        state.factory = factory;

        state.frame(&settings, Status::Menus, || Some(1_764_370_000_000));
        assert_eq!(*asked.borrow(), 1);
        assert_eq!(made.borrow()[0].0, Status::Menus);
        assert_eq!(made.borrow()[0].1, Some(1_764_370_000_000));
        assert!(
            commands(&made, 0).is_empty(),
            "the first status went with the start"
        );

        state.frame(&settings, Status::Menus, || {
            panic!("asked for the start again")
        });
        assert!(
            commands(&made, 0).is_empty(),
            "nothing changed, nothing sent"
        );
        for _ in 0..3 {
            state.frame(&settings, Status::InGame, || None);
        }
        assert_eq!(commands(&made, 0), [Command::Show(Status::InGame)]);
        state.frame(&settings, Status::Replay, || None);
        state.frame(&settings, Status::Menus, || None);
        assert_eq!(
            commands(&made, 0),
            [Command::Show(Status::Replay), Command::Show(Status::Menus)]
        );
        assert_eq!(*asked.borrow(), 1, "started once");
    }

    /// Off takes the activity down at once; on again shows the status of that moment on the
    /// same thread, also when it is the status shown before the switch went off. However quickly
    /// the switch flips, there is only ever one presence.
    #[test]
    fn off_hides_at_once_and_on_shows_again_on_the_same_thread() {
        let mut settings = switched_on();
        let mut state = DiscordState::default();
        let (factory, made, asked) = recording_factory(true);
        state.factory = factory;
        state.frame(&settings, Status::InGame, || None);

        settings.set_built_in(ID, false);
        state.frame(&settings, Status::InGame, || None);
        assert_eq!(commands(&made, 0), [Command::Hide], "off: hidden at once");
        for status in [Status::Menus, Status::Replay, Status::InGame] {
            state.frame(&settings, status, || None);
        }
        assert!(commands(&made, 0).is_empty(), "nothing while off");

        settings.set_built_in(ID, true);
        state.frame(&settings, Status::InGame, || None);
        assert_eq!(
            commands(&made, 0),
            [Command::Show(Status::InGame)],
            "on again in the same status: shown again"
        );
        for _ in 0..5 {
            settings.set_built_in(ID, false);
            state.frame(&settings, Status::InGame, || None);
            assert_eq!(commands(&made, 0), [Command::Hide]);
            settings.set_built_in(ID, true);
            state.frame(&settings, Status::InGame, || None);
            assert_eq!(commands(&made, 0), [Command::Show(Status::InGame)]);
        }
        assert_eq!(*asked.borrow(), 1, "one presence for the run");
        assert_eq!(made.borrow().len(), 1);
    }

    /// A process that shows no presence (the factory makes none) is asked once per switch-on,
    /// not every frame.
    #[test]
    fn a_process_that_shows_none_is_asked_once_per_switch_on() {
        let mut settings = switched_on();
        let mut state = DiscordState::default();
        let (factory, _made, asked) = recording_factory(false);
        state.factory = factory;
        for n in 0..100 {
            let status = if n % 2 == 0 {
                Status::Menus
            } else {
                Status::InGame
            };
            state.frame(&settings, status, || None);
        }
        assert_eq!(*asked.borrow(), 1);
        settings.set_built_in(ID, false);
        state.frame(&settings, Status::Menus, || None);
        settings.set_built_in(ID, true);
        state.frame(&settings, Status::Menus, || None);
        state.frame(&settings, Status::Menus, || None);
        assert_eq!(*asked.borrow(), 2);
    }

    /// The exit stops a running presence (switched off or not); with none running it has nothing
    /// to wait for.
    #[test]
    fn the_exit_stops_it() {
        let mut settings = switched_on();
        let mut state = DiscordState::default();
        let (factory, made, _asked) = recording_factory(true);
        state.factory = factory;
        state.frame(&settings, Status::Menus, || None);
        settings.set_built_in(ID, false);
        state.frame(&settings, Status::Menus, || None);
        assert!(state.shutdown());
        assert_eq!(commands(&made, 0), [Command::Hide, Command::Stop]);
        assert!(state.shutdown(), "a second exit has nothing to do");
    }

    /// In tests the default factory makes a fake: switched on, a test client holds a presence
    /// that never had a thread, never the real one (which a test process can't start anyway).
    #[test]
    fn tests_get_a_fake_presence_by_default() {
        let settings = switched_on();
        let mut state = DiscordState::default();
        state.frame(&settings, Status::InGame, || None);
        assert!(state.presence.is_some(), "the default factory made a fake");
        assert!(state.shutdown(), "a fake stops at once");
    }

    /// A replay being watched comes first, then a loaded world, else the menus; the start is the
    /// wall clock of the client's start.
    #[test]
    fn where_the_player_is_and_since_when() {
        assert_eq!(status_of(false, false), Status::Menus);
        assert_eq!(status_of(false, true), Status::InGame);
        assert_eq!(status_of(true, true), Status::Replay);
        assert_eq!(status_of(true, false), Status::Replay);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("after 1970")
            .as_millis();
        let then = unix_ms_at(Instant::now()).expect("a time");
        assert!(u128::from(then).abs_diff(now) < 5_000, "{then} vs {now}");
    }

    /// Only a run a person plays may show the presence: `--frames`, a `--replay` capture and a
    /// diagnostic simulation make an unattended run, and `main` does not allow it there.
    #[test]
    fn unattended_runs_are_the_measured_and_scripted_ones() {
        let config = ClientConfig::default();
        assert!(
            !config.is_unattended(),
            "a plain start is played by a person"
        );
        let frames = ClientConfig {
            max_frames: Some(600),
            ..ClientConfig::default()
        };
        assert!(frames.is_unattended());
        let replay = ClientConfig {
            replay: Some("bench.mccap".into()),
            ..ClientConfig::default()
        };
        assert!(replay.is_unattended());
        let parsed = ClientConfig::parse_args(&["--frames", "5"]).expect("parses");
        assert!(parsed.is_unattended());
        let played = ClientConfig::parse_args(&["--server", "127.0.0.1"]).expect("parses");
        assert!(!played.is_unattended());
    }

    /// A real client on the real assets in a temp game dir, or `None` (skip) without the
    /// vanilla jar (`MC_JARS_DIR`).
    fn offline_client() -> Option<(Client, tempfile::TempDir)> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
            return None;
        }
        let client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        Some((client, dir))
    }

    /// Through a real client, switched on: the title screen is "in the menus", so is connecting,
    /// the world is "in game" (the server's name never goes anywhere: the status has no room for
    /// it), leaving it is "in the menus" again, and the client's exit stops the presence.
    #[test]
    fn a_real_client_tells_menus_then_in_game_then_menus_and_stops_at_the_exit() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        client.mods.settings.set_built_in(ID, true);
        let (factory, made, asked) = recording_factory(true);
        client.discord_presence.factory = factory;
        client.discord_frame();
        assert_eq!(*asked.borrow(), 1);
        assert_eq!(made.borrow()[0].0, Status::Menus);
        let start = made.borrow()[0].1.expect("a start time");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("after 1970")
            .as_millis();
        assert!(u128::from(start) <= now && now - u128::from(start) < 600_000);

        client
            .machine
            .apply(Transition::Connect {
                host: "play.example".to_owned(),
                port: 25_565,
            })
            .expect("menu -> connecting");
        client.discord_frame();
        assert!(
            commands(&made, 0).is_empty(),
            "connecting is still the menus"
        );
        client
            .machine
            .apply(Transition::Joined)
            .expect("connecting -> playing");
        client.discord_frame();
        client.discord_frame();
        assert_eq!(commands(&made, 0), [Command::Show(Status::InGame)]);
        client
            .machine
            .apply(Transition::LeaveWorld)
            .expect("playing -> menu");
        client.discord_frame();
        assert_eq!(commands(&made, 0), [Command::Show(Status::Menus)]);

        client.shutdown();
        assert_eq!(commands(&made, 0), [Command::Stop], "the exit stops it");
        assert_eq!(*asked.borrow(), 1);
    }

    /// The hook is wired into `Client::frame` itself: one real frame (headless GPU) of a client
    /// with the switch on starts the presence, "in the menus".
    #[test]
    fn a_real_frame_drives_the_presence() {
        // java: `Minecraft`'s default window, as the other headless frame tests use.
        const WIDTH: u32 = 854;
        const HEIGHT: u32 = 480;
        let Ok(gpu) = mc_render::Gpu::headless(
            WIDTH,
            HEIGHT,
            mc_render::GpuOptions {
                vsync: false,
                sample_count: 1,
                low_power: false,
            },
        ) else {
            eprintln!("skip: no wgpu adapter available on this machine");
            return;
        };
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        client.mods.settings.set_built_in(ID, true);
        let (factory, made, asked) = recording_factory(true);
        client.discord_presence.factory = factory;
        let mut phases = mc_render::PhaseList::new();
        client.install(&gpu, &mut phases, WIDTH, HEIGHT);
        let mut camera = crate::app::driver::menu_camera();
        client.frame(&gpu, &mut camera, 0.0);
        assert_eq!(*asked.borrow(), 1, "Client::frame drives the presence");
        assert_eq!(made.borrow()[0].0, Status::Menus);
    }
}
