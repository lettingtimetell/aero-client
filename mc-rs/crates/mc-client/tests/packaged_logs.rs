//! The packaged start's `latest-launch.log` keeps every log line, even when something in the
//! process points standard output elsewhere or closes it after the start sent it to the file,
//! and the summary line at the end of `latest-launch.errors.log` says what happened.
//!
//! The packaged start makes the log file the process's standard output
//! (`Packaged::open_logs`). Standard output is one process-wide setting that any library in the
//! process can change: a DLL whose C runtime starts later takes the log file as its descriptor 1
//! and may close it or point it at `NUL`. Rust treats a write to a closed standard handle as a
//! success, so a log writer that writes through standard output loses every line from then on
//! without a trace. The log writer gets a handle of its own to the file instead.
//!
//! Its own `main` (no test harness): standard output is process-wide, so each scenario runs in a
//! child process (this same binary, started again with [`CHILD_ENV`]); the parent reads the
//! files it left.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use mc_client::packaged::Packaged;

/// Set for the child: the portable folder (`<dir>\Aero Client`) to start in.
const CHILD_ENV: &str = "MC_PACKAGED_LOGS_TEST_ROOT";
/// Set for the child: what happens to standard output halfway, [`REPLACE`] or [`CLOSE`].
const SCENARIO_ENV: &str = "MC_PACKAGED_LOGS_TEST_SCENARIO";
/// Standard output and error are pointed at two other files.
const REPLACE: &str = "replace";
/// Standard output's handle (descriptor 1) is closed under it.
const CLOSE: &str = "close";

/// The file the child points standard output at halfway, in the test's own folder.
const REPLACED_OUT: &str = "replaced-out.txt";
/// The file the child points standard error at halfway.
const REPLACED_ERR: &str = "replaced-err.txt";

const BEFORE: &str = "a line before standard output changed";
const AFTER: &str = "a line after standard output changed";

fn main() -> ExitCode {
    if let Some(root) = std::env::var_os(CHILD_ENV) {
        let scenario = std::env::var(SCENARIO_ENV).unwrap_or_default();
        child(Path::new(&root), &scenario);
        return ExitCode::SUCCESS;
    }
    let tests: [(&str, fn()); 2] = [
        (
            "log_lines_reach_the_file_after_standard_output_is_replaced",
            log_lines_reach_the_file_after_standard_output_is_replaced,
        ),
        (
            "log_lines_reach_the_file_after_standard_output_is_closed",
            log_lines_reach_the_file_after_standard_output_is_closed,
        ),
    ];
    let mut failed = 0;
    for (name, test) in tests {
        match std::panic::catch_unwind(test) {
            Ok(()) => println!("test {name} ... ok"),
            Err(_) => {
                println!("test {name} ... FAILED");
                failed += 1;
            }
        }
    }
    println!(
        "\ntest result: {}. {} passed; {failed} failed",
        if failed == 0 { "ok" } else { "FAILED" },
        tests.len() - failed
    );
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// The child: the packaged start's logs and log writer, as `main` sets them up; a line; then
/// standard output changed as `scenario` says (what a library in the process can do); another
/// line; and the exit, as `main` ends: the last flush, then the log files' summary.
fn child(root: &Path, scenario: &str) {
    let packaged = Packaged {
        root: root.to_path_buf(),
    };
    let files = packaged.open_logs().expect("the logs folder");
    assert!(files.is_some(), "the log files were not opened");
    mc_core::init_tracing();
    tracing::info!("{BEFORE}");
    mc_core::flush_logs();

    match scenario {
        REPLACE => {
            let elsewhere = root.parent().expect("the test folder");
            let out = std::fs::File::create(elsewhere.join(REPLACED_OUT)).expect("other output");
            let err = std::fs::File::create(elsewhere.join(REPLACED_ERR)).expect("other errors");
            mc_shell::stdio::redirect(out, err).expect("standard output replaced");
        }
        CLOSE => close_standard_output(),
        other => panic!("no scenario {other:?}"),
    }
    tracing::info!("{AFTER}");
    mc_core::flush_logs();
    drop(files);
}

/// What a C runtime that took the log file for its own `stdout` does when it closes it.
#[cfg(windows)]
fn close_standard_output() {
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};
    let handle = std::io::stdout().as_raw_handle();
    assert!(!handle.is_null(), "no standard output to close");
    // SAFETY: the handle is the log file's, which `open_logs` stored as standard output and
    // nothing in this process owns as a Rust value; closing it under standard output is the
    // point.
    drop(unsafe { std::fs::File::from_raw_handle(handle) });
}

/// What a C library does when it closes descriptor 1.
#[cfg(unix)]
fn close_standard_output() {
    use std::os::fd::FromRawFd as _;
    // SAFETY: descriptor 1 is not owned by any Rust value in this process (`open_logs` made it
    // a copy of the log file's); closing it is the point.
    drop(unsafe { std::fs::File::from_raw_fd(1) });
}

/// Both lines are in `latest-launch.log`, the second is not in the file standard output was
/// pointed at, and the summary says where both streams went.
fn log_lines_reach_the_file_after_standard_output_is_replaced() {
    let dir = tempfile::tempdir().expect("temporary folder");
    let root = run_child(dir.path(), REPLACE);
    let log = read(&root.join("game").join("logs").join("latest-launch.log"));
    let replaced = read(&dir.path().join(REPLACED_OUT));
    assert!(log.contains(BEFORE), "latest-launch.log: {log:?}");
    assert!(
        log.contains(AFTER),
        "the line after the change is not in latest-launch.log: {log:?}; the other output got \
         {replaced:?}"
    );
    assert!(
        !replaced.contains(AFTER),
        "the log line went to the other output: {replaced:?}"
    );
    let summary = summary(&root, &log);
    assert!(
        summary.contains("; standard output: another file, ")
            && summary.contains(REPLACED_OUT)
            && summary.contains("; standard error: another file, ")
            && summary.contains(REPLACED_ERR),
        "{summary}"
    );
}

/// Both lines are in `latest-launch.log`, and the summary says standard output was closed.
fn log_lines_reach_the_file_after_standard_output_is_closed() {
    let dir = tempfile::tempdir().expect("temporary folder");
    let root = run_child(dir.path(), CLOSE);
    let log = read(&root.join("game").join("logs").join("latest-launch.log"));
    assert!(log.contains(BEFORE), "latest-launch.log: {log:?}");
    assert!(
        log.contains(AFTER),
        "the line after standard output was closed is not in latest-launch.log: {log:?}"
    );
    let summary = summary(&root, &log);
    assert!(
        summary.contains(
            "; standard output: a closed handle; standard error: latest-launch.errors.log"
        ),
        "{summary}"
    );
}

/// Run the child for `scenario` in a portable folder made in `dir`; the folder.
fn run_child(dir: &Path, scenario: &str) -> PathBuf {
    let root = package(dir);
    let status = Command::new(std::env::current_exe().expect("this test"))
        .env(CHILD_ENV, &root)
        .env(SCENARIO_ENV, scenario)
        .env("RUST_LOG", "info")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("the child starts");
    let errors = read(
        &root
            .join("game")
            .join("logs")
            .join("latest-launch.errors.log"),
    );
    assert!(
        status.success(),
        "the child failed: {status}; its errors: {errors}"
    );
    root
}

/// The summary line at the end of `latest-launch.errors.log`, checked against `log`: the two
/// lines written, every byte of the file.
fn summary(root: &Path, log: &str) -> String {
    let errors = read(
        &root
            .join("game")
            .join("logs")
            .join("latest-launch.errors.log"),
    );
    let summary = errors
        .lines()
        .find(|line| line.starts_with("mc-rs log: "))
        .unwrap_or_else(|| panic!("no summary in latest-launch.errors.log: {errors:?}"))
        .to_owned();
    let expected = format!(
        "mc-rs log: 2 lines written to latest-launch.log ({} bytes; the file holds {} bytes); ",
        log.len(),
        log.len()
    );
    assert!(summary.starts_with(&expected), "{summary}");
    summary
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// A portable folder in `dir`: `Aero Client` with its `app` folder. No packaging marker: the
/// child builds its `Packaged` directly rather than through `Packaged::detect`.
fn package(dir: &Path) -> PathBuf {
    let root = dir.join("Aero Client");
    std::fs::create_dir_all(root.join("app")).expect("app folder");
    root
}
