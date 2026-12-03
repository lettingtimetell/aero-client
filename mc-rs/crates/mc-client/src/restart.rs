//! Restarting the game: start it again exactly as it was started, then quit.
//!
//! Video Settings offers a restart after a Graphics API change, because the GPU context is built
//! once, at startup ([`request`]). `main` records how the game was started before anything
//! changes it ([`StartCommand::capture`]: the program, its arguments, environment and working
//! folder; a packaged start changes the last two for itself) and, once the client has shut
//! down cleanly and saved everything, starts that again ([`StartCommand::spawn`]).
//!
//! The new process signs in the way the old one did: a packaged start finds the accounts saved
//! in the game, and a launcher's `--accessToken` arguments are passed again.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

/// Set by [`request`], read by `main` after the game loop ended.
static REQUESTED: AtomicBool = AtomicBool::new(false);

/// Ask for a restart once the game has quit (the caller quits it).
pub fn request() {
    REQUESTED.store(true, Ordering::Release);
}

/// Whether [`request`] was called in this process.
#[must_use]
pub fn requested() -> bool {
    REQUESTED.load(Ordering::Acquire)
}

/// How this process was started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartCommand {
    /// The program.
    pub program: PathBuf,
    /// The arguments after the program.
    pub args: Vec<OsString>,
    /// The whole environment.
    pub env: Vec<(OsString, OsString)>,
    /// The working folder.
    pub dir: Option<PathBuf>,
}

impl StartCommand {
    /// This process's start: call first thing in `main`, before anything changes the
    /// environment or the working folder. `None` when the running program can't be found.
    #[must_use]
    pub fn capture() -> Option<StartCommand> {
        Some(StartCommand {
            program: std::env::current_exe().ok()?,
            args: std::env::args_os().skip(1).collect(),
            env: std::env::vars_os().collect(),
            dir: std::env::current_dir().ok(),
        })
    }

    /// The command that starts the game again: the same program, arguments, environment and
    /// working folder. `quiet` (a packaged start, which writes its own logs) gives it no
    /// standard streams and no console window; otherwise it shares this process's console.
    #[must_use]
    pub fn command(&self, quiet: bool) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .env_clear()
            .envs(self.env.iter().cloned());
        if let Some(dir) = &self.dir {
            command.current_dir(dir);
        }
        if quiet {
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            // The program is this client. The shipped build is a windowed program, for which
            // Windows ignores the flag; it is passed as `Aero Client.exe` passes it when it starts
            // the client, so that no build started the packaged way opens a console window. A
            // start that is not quiet shares this process's console on purpose: a developer's
            // terminal keeps the new client's log.
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt as _;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                command.creation_flags(CREATE_NO_WINDOW);
            }
        }
        command
    }

    /// Start the game again ([`Self::command`]) without waiting for it.
    ///
    /// # Errors
    /// The program could not be started.
    pub fn spawn(&self, quiet: bool) -> std::io::Result<()> {
        self.command(quiet).spawn().map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_capture_is_this_process_and_the_command_repeats_it() {
        let start = StartCommand::capture().expect("the test binary is a file");
        assert_eq!(start.program, std::env::current_exe().unwrap());
        assert_eq!(
            start.args,
            std::env::args_os().skip(1).collect::<Vec<_>>(),
            "every argument, the program left out"
        );
        assert!(!start.env.is_empty());

        let start = StartCommand {
            program: PathBuf::from("game.exe"),
            args: vec!["--gameDir".into(), "a folder with spaces".into()],
            env: vec![("ONLY".into(), "this".into())],
            dir: Some(PathBuf::from("work")),
        };
        let command = start.command(true);
        assert_eq!(command.get_program(), "game.exe");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            ["--gameDir", "a folder with spaces"]
        );
        assert_eq!(
            command.get_current_dir(),
            Some(std::path::Path::new("work"))
        );
        let envs: Vec<_> = command.get_envs().collect();
        assert!(
            envs.contains(&(
                std::ffi::OsStr::new("ONLY"),
                Some(std::ffi::OsStr::new("this"))
            )),
            "{envs:?}"
        );
    }

    /// A started command really runs the recorded program with its arguments, in the recorded
    /// environment alone: the test binary runs itself with `--list` (libtest's own flag).
    #[test]
    fn a_restart_runs_the_program_with_the_recorded_start() {
        let mut env: Vec<(OsString, OsString)> = std::env::vars_os()
            .filter(|(name, _)| name.eq_ignore_ascii_case("SystemRoot"))
            .collect();
        env.push(("AERO_RESTART_TEST".into(), "1".into()));
        let start = StartCommand {
            program: std::env::current_exe().unwrap(),
            args: vec!["--list".into()],
            env,
            dir: std::env::current_dir().ok(),
        };
        let output = start
            .command(false)
            .stdout(Stdio::piped())
            .output()
            .expect("the test binary starts");
        assert!(output.status.success());
        let listed = String::from_utf8_lossy(&output.stdout);
        assert!(
            listed.contains("a_restart_runs_the_program_with_the_recorded_start"),
            "{listed}"
        );
        // The quiet start (a packaged one: no standard streams, no console window) runs it too.
        let quiet = start.command(true).status().expect("the quiet start runs");
        assert!(quiet.success());
    }

    #[test]
    fn a_request_is_remembered() {
        request();
        assert!(requested());
    }
}
