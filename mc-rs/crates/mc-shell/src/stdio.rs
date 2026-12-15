//! Sending this process's standard output and error to files, and checking later where they
//! point.
//!
//! Rust's standard library asks Windows for the standard handles at every write, so once they
//! are replaced, `println!`, `eprintln!`, the log writer and a panic message all land in the new
//! files. Code in C libraries that writes through the C runtime's own descriptors is not
//! redirected when that runtime started with the process (it copied the handles then). A C
//! runtime that starts later, in a DLL loaded after the switch, copies the files' handles
//! instead, and closing or reopening its `stdout` closes the handle the process's standard
//! output still names. [`target`] tells, at any time, whether a stream still points at its file.
//! On Unix descriptors 1 and 2 themselves are replaced, so C libraries' output moves too.

use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::Duration;

/// Make `out` this process's standard output and `err` its standard error, for the rest of its
/// life (the files are never closed).
///
/// # Errors
///
/// The system refused (nothing changed when the first one fails), and on platforms other than
/// Windows and Unix.
pub fn redirect(out: File, err: File) -> io::Result<()> {
    #[cfg(windows)]
    {
        crate::sys::set_std_handles(out, err)
    }
    #[cfg(unix)]
    {
        crate::unix::set_std_files(out, err)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (out, err);
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// One of the process's standard streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    /// Standard output.
    Output,
    /// Standard error.
    Error,
}

/// What a standard stream points at, next to the file [`redirect`] sent it to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// That file.
    TheFile,
    /// Another file, with its path when the system gives one.
    OtherFile(Option<PathBuf>),
    /// A pipe.
    Pipe,
    /// A console, or a device such as `NUL`.
    Device,
    /// Nothing: no handle is set (what a C runtime closing its `stdout` leaves on Windows).
    Unset,
    /// A handle or descriptor that is not an open file: closed, or reused for something else.
    Closed,
    /// It could not be told: the check did not finish in time, or this platform has none.
    Unknown,
}

/// What `stream` points at now, compared with `file`.
///
/// The check runs on a thread of its own and gives up after `timeout` with
/// [`Target::Unknown`]: on Windows a question about a pipe can wait for a write another thread is
/// blocked in, and a check made on the way out must not hold the exit up. The file is shared
/// with that thread, not copied: a new handle could take the number of a closed standard handle
/// and then be taken for it.
#[must_use]
pub fn target(stream: Stream, file: &Arc<File>, timeout: Duration) -> Target {
    let file = Arc::clone(file);
    let (answer, answered) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("mc-std-check".to_owned())
        .spawn(move || {
            let _ = answer.send(check(stream, &file));
        });
    if spawned.is_err() {
        return Target::Unknown;
    }
    answered.recv_timeout(timeout).unwrap_or(Target::Unknown)
}

#[cfg(windows)]
fn check(stream: Stream, file: &File) -> Target {
    crate::sys::std_target(stream, file)
}

/// Descriptor 1 or 2 through `/proc/self/fd`, whose entries resolve to the open file.
#[cfg(target_os = "linux")]
fn check(stream: Stream, file: &File) -> Target {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};

    let fd = match stream {
        Stream::Output => 1,
        Stream::Error => 2,
    };
    let entry = PathBuf::from(format!("/proc/self/fd/{fd}"));
    let Ok(theirs) = std::fs::metadata(&entry) else {
        return Target::Closed;
    };
    let kind = theirs.file_type();
    if kind.is_fifo() || kind.is_socket() {
        return Target::Pipe;
    }
    if kind.is_char_device() || kind.is_block_device() {
        return Target::Device;
    }
    match file.metadata() {
        Ok(ours) if ours.dev() == theirs.dev() && ours.ino() == theirs.ino() => Target::TheFile,
        _ => Target::OtherFile(std::fs::read_link(&entry).ok()),
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn check(_: Stream, _: &File) -> Target {
    Target::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file that is neither standard stream is never taken for one. (The streams themselves
    /// are the test runner's; what they are varies, so only this is certain.)
    #[test]
    fn a_file_that_is_not_the_stream_is_not_taken_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = Arc::new(File::create(dir.path().join("not-a-stream.log")).unwrap());
        for stream in [Stream::Output, Stream::Error] {
            let found = target(stream, &file, Duration::from_secs(10));
            assert_ne!(found, Target::TheFile, "{stream:?}");
        }
    }
}
