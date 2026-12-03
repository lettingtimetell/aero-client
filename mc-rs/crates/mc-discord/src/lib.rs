#![warn(missing_docs)]
// Every `unsafe` call is in `sys` (Windows only), which allows it.
#![deny(unsafe_code)]

//! Discord Rich Presence for Aero Client: "Playing Aero Client" on the player's Discord profile,
//! with the logo, whether they are in game or in the menus, the time played and a button to
//! aero-client.com.
//!
//! The game talks only to the Discord desktop app on the same PC, through the app's local IPC
//! pipe: no account, no token, nothing over the network from the game itself. The Discord app
//! then passes the activity on to Discord, which shows it to the people who can see the player's
//! Discord activity (their friends, and members of servers they share, depending on their Discord
//! settings). Discord shows it under the name of the application the handshake names: Aero
//! Client's own ([`DEFAULT_APP_ID`]).
//!
//! # What the activity says
//!
//! [`Status`] (in the menus, in game, watching a replay), the logo with "Aero Client" as its
//! hover text, the start of the session (Discord counts the time from it) and one button,
//! "Visit aero-client.com". The activity is built from those and the build's constants only:
//! nothing from the game (a server's address or name, a player's name) has a way in. Discord is
//! also told the game's process id, which it uses to take the activity down when the game ends.
//!
//! # The protocol
//!
//! Discord's RPC documentation ("IPC transport"): the desktop app serves the named pipes
//! `\\.\pipe\discord-ipc-0` to `-9` (on Linux and macOS, Unix sockets of those names in its
//! runtime or temporary folder). Every message is a frame: a 32-bit little-endian op code
//! (0 handshake, 1 frame, 2 close, 3 ping, 4 pong), a 32-bit little-endian length, then JSON. The
//! client sends the handshake `{"v":1,"client_id":"<application id>"}` and Discord answers with
//! a `READY` event; then `SET_ACTIVITY` commands (`{"cmd":"SET_ACTIVITY","args":{"pid":..,
//! "activity":{..}},"nonce":".."}`) each get an answer with the same nonce. A `SET_ACTIVITY`
//! without an activity clears it, and so does closing the pipe.
//!
//! # Threads
//!
//! [`Presence`] is a handle on one thread (`worker`) that serves the whole run: the pipe, the
//! waits and the retries live there, so the game thread only ever sends a message.
//! [`Presence::hide`] takes the activity down and lets the pipe go while the thread waits for the
//! next [`Presence::set`]. The thread runs inside `mc_core::panic_scope::contain`: a bug in it
//! ends the presence, never the game. Nothing here shows an error to the player; the log gets a
//! line when a connection is made or lost.
//!
//! # Who may start it
//!
//! Only a process whose `main` called [`allow_in_this_process`]: the game's own `main` does, for
//! a run a person plays. Tests, examples and benchmarks build the client without that `main`,
//! so they never reach the Discord app of the machine they run on, and this crate's own tests
//! cannot even name Discord's pipes.
//!
//! # Build and run time
//!
//! * `AERO_DISCORD_APP_ID` (build time, optional): another application's id, for a build of its
//!   own. It must be a Discord application id (digits), or the build stops.
//! * `AERO_DISCORD_LARGE_IMAGE` (build time, optional): another logo, as the key of an art asset
//!   uploaded to the application or an image URL. Default: [`DEFAULT_LARGE_IMAGE`].
//! * `MC_NO_DISCORD` (run time): anything but empty or `0` keeps the presence off, for a run that
//!   shares a desktop with a test or a measurement. Cargo run from inside `mc-rs` (the tests,
//!   `cargo run`) gets `MC_NO_DISCORD=1` from the workspace's `.cargo/config.toml` (cargo reads it
//!   from its working directory up); a run that wants the presence sets `MC_NO_DISCORD=0` itself.

mod activity;
mod frame;
mod pipe;
#[cfg(windows)]
mod sys;
mod worker;

#[cfg(all(test, any(windows, unix)))]
mod mock;
#[cfg(all(test, any(windows, unix)))]
mod tests;

use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

pub use activity::{Status, BUTTON_LABEL, DEFAULT_LARGE_IMAGE, LARGE_TEXT, WEBSITE};
pub use worker::Command;

use activity::Look;
use pipe::Endpoint;
use worker::{Timing, Worker};

/// The Discord application registered for Aero Client: its name, "Aero Client", is what
/// profiles show, and its art assets hold the logo. An application id is public.
pub const DEFAULT_APP_ID: &str = "1576376946198188084";

/// `AERO_DISCORD_APP_ID` of the `cargo build` that compiled this crate: when set and not empty,
/// it replaces [`DEFAULT_APP_ID`]. A value that is not an application id stops the build.
pub const APP_ID_OVERRIDE: Option<&str> = option_env!("AERO_DISCORD_APP_ID");

/// `AERO_DISCORD_LARGE_IMAGE` at build time, if set: replaces [`DEFAULT_LARGE_IMAGE`].
pub const LARGE_IMAGE_OVERRIDE: Option<&str> = option_env!("AERO_DISCORD_LARGE_IMAGE");

/// Set to anything but empty or `0` to keep the presence off in this run.
pub const NO_DISCORD_ENV: &str = "MC_NO_DISCORD";

const _: () = assert!(
    match APP_ID_OVERRIDE {
        Some(id) => id.is_empty() || is_app_id(id),
        None => true,
    },
    "AERO_DISCORD_APP_ID must be a Discord application id: 1 to 20 digits"
);

/// Whether `text` is a Discord application id (a snowflake): 1 to 20 ASCII digits.
#[must_use]
pub const fn is_app_id(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.is_empty() || bytes.len() > 20 {
        return false;
    }
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_digit() {
            return false;
        }
        index += 1;
    }
    true
}

/// The application id the handshake names: [`APP_ID_OVERRIDE`] when set, else
/// [`DEFAULT_APP_ID`].
#[must_use]
pub fn app_id() -> &'static str {
    APP_ID_OVERRIDE
        .filter(|id| !id.is_empty())
        .unwrap_or(DEFAULT_APP_ID)
}

/// The logo the activity names: [`LARGE_IMAGE_OVERRIDE`] when it is not blank, else
/// [`DEFAULT_LARGE_IMAGE`].
#[must_use]
pub fn large_image() -> &'static str {
    LARGE_IMAGE_OVERRIDE
        .map(str::trim)
        .filter(|image| !image.is_empty())
        .unwrap_or(DEFAULT_LARGE_IMAGE)
}

/// Whether this process may show a presence (see [`allow_in_this_process`]).
static ALLOWED: AtomicBool = AtomicBool::new(false);

/// Lets this process show Discord Rich Presence. The game's `main` calls it for a run a person
/// plays, and nothing else should: until it is called, [`Presence::start_discord`] starts nothing.
pub fn allow_in_this_process() {
    ALLOWED.store(true, Ordering::SeqCst);
}

/// Whether [`allow_in_this_process`] was called.
#[must_use]
pub fn allowed_in_this_process() -> bool {
    ALLOWED.load(Ordering::SeqCst)
}

/// Whether [`NO_DISCORD_ENV`]'s value asks for no presence.
fn off_by_environment(value: Option<&OsStr>) -> bool {
    value.is_some_and(|value| !value.is_empty() && value != "0")
}

/// Why a presence may not start: `allowed` is [`allowed_in_this_process`], `transport` whether
/// this platform has one, `no_discord` the value of [`NO_DISCORD_ENV`]. `None` when it may.
fn blocked(allowed: bool, transport: bool, no_discord: Option<&OsStr>) -> Option<&'static str> {
    if !allowed {
        Some("not allowed in this process")
    } else if !transport {
        Some("no transport on this platform")
    } else if off_by_environment(no_discord) {
        Some("MC_NO_DISCORD is set")
    } else {
        None
    }
}

/// The game's handle on the presence thread. Dropping it stops the thread (which clears the
/// activity) without waiting; [`Presence::stop`] waits.
#[derive(Debug)]
pub struct Presence {
    commands: Sender<Command>,
    /// Disconnected once the thread has ended (nothing is ever sent on it).
    finished: Receiver<()>,
    /// The thread, for the test of its panic containment.
    #[cfg(test)]
    thread: Option<std::thread::JoinHandle<()>>,
    stopped: bool,
}

impl Presence {
    /// Starts the presence on the Discord app's own pipes, showing `status` as soon as Discord is
    /// found (now, or whenever it starts). `start_ms` is the session's start in Unix
    /// milliseconds, for the time played.
    ///
    /// `None` (nothing started, nothing opened) in a process that did not
    /// [`allow_in_this_process`], on a platform without a transport (anything but Windows and
    /// Unix), with [`NO_DISCORD_ENV`] set, or if the thread could not start.
    #[must_use]
    pub fn start_discord(status: Status, start_ms: Option<u64>) -> Option<Self> {
        let no_discord = std::env::var_os(NO_DISCORD_ENV);
        if let Some(why) = blocked(
            allowed_in_this_process(),
            cfg!(any(windows, unix)),
            no_discord.as_deref(),
        ) {
            tracing::info!("Discord Rich Presence: off ({why})");
            return None;
        }
        let look = Look {
            app_id: app_id().to_owned(),
            large_image: large_image().to_owned(),
            start_ms,
        };
        match Self::start(look, Endpoint::discord(), Timing::DISCORD, status) {
            Ok(presence) => Some(presence),
            Err(error) => {
                tracing::warn!("Discord Rich Presence: no thread: {error}");
                None
            }
        }
    }

    /// Starts the thread against `endpoint`.
    pub(crate) fn start(
        look: Look,
        endpoint: Endpoint,
        timing: Timing,
        status: Status,
    ) -> std::io::Result<Self> {
        let (commands, receiver) = mpsc::channel();
        let (finished_sender, finished) = mpsc::channel();
        let worker = Worker::new(look, endpoint, timing, status, receiver, finished_sender);
        let thread = std::thread::Builder::new()
            .name("mc-rs discord presence".into())
            .spawn(move || {
                // The client's panic hook takes an uncontained panic on any thread for the game's
                // crash. A bug in here only ends the presence: the pipe closes as the thread
                // unwinds, and Discord takes the activity down.
                if mc_core::panic_scope::contain(move || worker.run()).is_err() {
                    tracing::warn!("Discord Rich Presence: its thread failed; off until a restart");
                }
            })?;
        #[cfg(not(test))]
        drop(thread);
        Ok(Self {
            commands,
            finished,
            #[cfg(test)]
            thread: Some(thread),
            stopped: false,
        })
    }

    /// A presence with no thread: what it is told is kept in the [`FakeLog`] for a test to read.
    #[must_use]
    pub fn fake() -> (Self, FakeLog) {
        let (commands, receiver) = mpsc::channel();
        // The sender goes at once: a fake has no thread to wait for.
        let (_, finished) = mpsc::channel();
        (
            Self {
                commands,
                finished,
                #[cfg(test)]
                thread: None,
                stopped: false,
            },
            FakeLog { commands: receiver },
        )
    }

    /// Shows `status` (sent once Discord is found, and only if Discord does not show it already).
    /// After a [`Presence::hide`], it connects again.
    pub fn set(&self, status: Status) {
        let _ = self.commands.send(Command::Show(status));
    }

    /// Takes the activity down and closes the pipe (the switch went off). The thread stays, with
    /// no connection and no timer, until the next [`Presence::set`].
    pub fn hide(&self) {
        let _ = self.commands.send(Command::Hide);
    }

    /// Clears the activity, closes the pipe and waits up to `wait` for the thread to finish.
    /// `true` when it finished in time; otherwise it finishes on its own (and the pipe, closed
    /// with the process at the latest, clears the activity anyway).
    pub fn stop(mut self, wait: Duration) -> bool {
        self.stopped = true;
        let _ = self.commands.send(Command::Stop);
        !matches!(
            self.finished.recv_timeout(wait),
            Err(RecvTimeoutError::Timeout)
        )
    }

    /// Waits for the thread and returns how it ended.
    #[cfg(test)]
    pub(crate) fn join_for_test(&mut self) -> std::thread::Result<()> {
        self.thread.take().expect("a thread").join()
    }
}

impl Drop for Presence {
    /// Tells the thread to clear and stop, and returns at once.
    fn drop(&mut self) {
        if !self.stopped {
            let _ = self.commands.send(Command::Stop);
        }
    }
}

/// What a [`Presence::fake`] was told.
#[derive(Debug)]
pub struct FakeLog {
    commands: Receiver<Command>,
}

impl FakeLog {
    /// Every command since the last call, oldest first.
    #[must_use]
    pub fn take(&self) -> Vec<Command> {
        self.commands.try_iter().collect()
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    /// Every build names the application registered for Aero Client unless it was given another,
    /// and the logo is the art asset uploaded to it.
    #[test]
    fn the_registered_application_and_its_logo_are_built_in() {
        assert_eq!(DEFAULT_APP_ID, "1576376946198188084");
        assert!(is_app_id(DEFAULT_APP_ID));
        assert_eq!(DEFAULT_LARGE_IMAGE, "aero_logo");
        if APP_ID_OVERRIDE.is_none_or(str::is_empty) {
            assert_eq!(app_id(), DEFAULT_APP_ID);
        }
        if LARGE_IMAGE_OVERRIDE.is_none_or(|image| image.trim().is_empty()) {
            assert_eq!(large_image(), "aero_logo");
        }
    }

    /// An application id is a snowflake: digits only, at most 20 of them.
    #[test]
    fn only_a_number_is_an_application_id() {
        for good in ["1", "42", "123456789012345678", "18446744073709551615"] {
            assert!(is_app_id(good), "{good:?}");
        }
        for bad in [
            "",
            " 42",
            "123456789012345678901",
            "12a4",
            "-1",
            "1 2",
            "١٢٣",
        ] {
            assert!(!is_app_id(bad), "{bad:?}");
        }
    }

    /// `MC_NO_DISCORD` reads like `MC_NO_AUDIO`: anything but empty or `0` means off.
    #[test]
    fn the_environment_switch_reads_like_the_other_off_switches() {
        assert!(!off_by_environment(None));
        assert!(!off_by_environment(Some(OsStr::new(""))));
        assert!(!off_by_environment(Some(OsStr::new("0"))));
        assert!(off_by_environment(Some(OsStr::new("1"))));
        assert!(off_by_environment(Some(OsStr::new("yes"))));
    }

    /// The decision, whatever this shell's `MC_NO_DISCORD`: a process that was not allowed never
    /// starts one, with the switch set or not; an allowed one on Windows starts one unless the
    /// switch is set.
    #[test]
    fn only_an_allowed_process_on_windows_without_the_switch_starts_one() {
        let on = Some(OsStr::new("1"));
        let zero = Some(OsStr::new("0"));
        for no_discord in [None, zero, on] {
            assert_eq!(
                blocked(false, true, no_discord),
                Some("not allowed in this process"),
                "{no_discord:?}"
            );
        }
        assert_eq!(
            blocked(true, false, None),
            Some("no transport on this platform")
        );
        assert_eq!(blocked(true, true, on), Some("MC_NO_DISCORD is set"));
        assert_eq!(blocked(true, true, zero), None);
        assert_eq!(blocked(true, true, None), None);
    }

    /// A process whose `main` never allowed it (every test, example and benchmark) gets no
    /// presence, so it never opens a Discord pipe, whatever the build's application id.
    #[test]
    fn a_process_that_was_not_allowed_never_starts_one() {
        assert!(!allowed_in_this_process());
        assert!(Presence::start_discord(Status::Menus, None).is_none());
        assert!(Presence::start_discord(Status::InGame, Some(1)).is_none());
    }

    /// Cargo run from inside `mc-rs` (the tests, `cargo run`) gets `MC_NO_DISCORD=1` from the
    /// workspace's `.cargo/config.toml`, as it gets `MC_NO_AUDIO=1`, unless its environment sets
    /// the variable itself.
    #[test]
    fn cargo_runs_keep_the_presence_off_by_default() {
        let config = include_str!("../../../.cargo/config.toml");
        let env = config.split("[env]").nth(1).expect("an [env] table");
        let env = env.split("\n[").next().unwrap_or(env);
        assert!(
            env.lines()
                .any(|line| line.trim() == r#"MC_NO_DISCORD = "1""#),
            "[env]{env}"
        );
    }

    /// The fake keeps what it is told, in order, and a stop never waits for it.
    #[test]
    fn the_fake_keeps_every_command_and_stops_at_once() {
        let (presence, log) = Presence::fake();
        presence.set(Status::InGame);
        presence.hide();
        presence.set(Status::Menus);
        assert_eq!(
            log.take(),
            [
                Command::Show(Status::InGame),
                Command::Hide,
                Command::Show(Status::Menus)
            ]
        );
        assert!(log.take().is_empty());
        assert!(presence.stop(Duration::from_secs(60)));
        assert_eq!(log.take(), [Command::Stop]);
        let (dropped, log) = Presence::fake();
        drop(dropped);
        assert_eq!(log.take(), [Command::Stop], "a drop stops it too");
    }
}
