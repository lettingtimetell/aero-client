//! The crate's one `unsafe` call on Unix (the crate root denies `unsafe_code` elsewhere).
#![allow(unsafe_code)]

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd as _;

/// Make `out` this process's standard output and `err` its standard error: descriptors 1 and 2
/// become copies of theirs, so everything written to them from here on (Rust's `println!` and
/// `eprintln!`, the log writer, a panic message, and C libraries too) lands in the files. The
/// files themselves can then be closed.
///
/// # Errors
///
/// The system refused (nothing changed when the first one fails).
pub(crate) fn set_std_files(out: File, err: File) -> io::Result<()> {
    use std::io::Write as _;
    // What Rust holds for the old output goes there first.
    let _ = io::stdout().flush();
    for (file, target) in [(&out, 1), (&err, 2)] {
        // SAFETY: `dup2` takes two descriptor numbers and no pointers. The source stays open for
        // the call (`file` is borrowed), and the target is one of the standard descriptors,
        // which nothing in this process owns as a Rust value that could be closed under it.
        let result = unsafe { libc::dup2(file.as_raw_fd(), target) };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;

    /// In a child process (this test binary, run again for this one test): what it writes to
    /// its standard output and error after the switch is in the two files.
    #[test]
    fn standard_output_and_error_land_in_the_files() {
        const CHILD_ENV: &str = "MC_SHELL_UNIX_REDIRECT_CHILD";
        if let Some(dir) = std::env::var_os(CHILD_ENV) {
            let dir = std::path::PathBuf::from(dir);
            let out = File::create(dir.join("out.log")).unwrap();
            let err = File::create(dir.join("err.log")).unwrap();
            set_std_files(out, err).unwrap();
            println!("to the output");
            eprintln!("to the errors");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "unix::tests::standard_output_and_error_land_in_the_files",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD_ENV, dir.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        let read = |name: &str| {
            let mut text = String::new();
            File::open(dir.path().join(name))
                .unwrap()
                .read_to_string(&mut text)
                .unwrap();
            text
        };
        assert!(
            read("out.log").contains("to the output"),
            "{}",
            read("out.log")
        );
        assert!(
            read("err.log").contains("to the errors"),
            "{}",
            read("err.log")
        );
        assert!(!read("out.log").contains("to the errors"));
    }
}
