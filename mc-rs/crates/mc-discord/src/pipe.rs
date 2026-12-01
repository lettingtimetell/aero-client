//! Where the Discord app listens, and the connection to it.
//!
//! On Windows the desktop app serves `\\.\pipe\discord-ipc-0`, or the next free number up to 9
//! when another Discord (PTB, Canary) has that one; the client takes the first that opens. Other
//! platforms (a unix socket under `$XDG_RUNTIME_DIR` and friends) have no transport yet: Aero
//! Client ships for Windows only, and the presence stays off elsewhere.

use std::io;

#[cfg(windows)]
use crate::frame::Stream;

/// Discord's pipe names, without the number.
const DISCORD_PREFIX: &str = r"\\.\pipe\discord-ipc-";

/// The pipe names to try, in order: `prefix` followed by `0` to `count - 1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Endpoint {
    prefix: String,
    count: u8,
}

impl Endpoint {
    /// The Discord app's own pipes.
    ///
    /// # Panics
    ///
    /// In this crate's tests, which talk to a mock of their own under another name and must never
    /// reach the Discord app on the machine that runs them.
    pub(crate) fn discord() -> Self {
        #[cfg(test)]
        {
            panic!("a test never connects to the Discord app's own pipes")
        }
        #[cfg(not(test))]
        {
            Self {
                prefix: DISCORD_PREFIX.to_owned(),
                count: 10,
            }
        }
    }

    /// A test's pipes: `prefix` must be a name Discord never uses, in any case (Windows compares
    /// pipe names without regard to case).
    #[cfg(test)]
    pub(crate) fn test(prefix: String, count: u8) -> Self {
        assert!(
            !prefix.to_ascii_lowercase().contains("discord-ipc"),
            "a test pipe needs a name of its own: {prefix}"
        );
        Self { prefix, count }
    }

    /// Every name, in the order they are tried.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn names(&self) -> impl Iterator<Item = String> + '_ {
        (0..self.count).map(move |number| format!("{}{number}", self.prefix))
    }
}

/// An open connection to a Discord pipe.
#[cfg(windows)]
#[derive(Debug)]
pub(crate) struct PipeStream {
    file: std::fs::File,
}

#[cfg(all(windows, test))]
impl PipeStream {
    /// Wraps an open pipe handle (either end): the mock Discord's server end.
    pub(crate) fn from_file(file: std::fs::File) -> Self {
        Self { file }
    }

    /// The pipe handle, for the mock Discord's look at its client.
    pub(crate) fn file(&self) -> &std::fs::File {
        &self.file
    }
}

/// `SECURITY_IDENTIFICATION`: the impersonation level a pipe's server gets from this client.
/// Whoever serves the pipe (Discord, or another program that took its name) may learn who the
/// player is, but never act as them. The standard library adds `SECURITY_SQOS_PRESENT`.
#[cfg(windows)]
const SECURITY_IDENTIFICATION: u32 = 1 << 16;

/// Opens the first of `endpoint`'s pipes that exists and has room for a client.
///
/// # Errors
///
/// The last pipe's error when none opened (`NotFound` when Discord is not running).
#[cfg(windows)]
pub(crate) fn connect(endpoint: &Endpoint) -> io::Result<PipeStream> {
    use std::os::windows::fs::OpenOptionsExt as _;
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for name in endpoint.names() {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(&name)
        {
            Ok(file) => return Ok(PipeStream { file }),
            Err(error) => last = error,
        }
    }
    Err(last)
}

#[cfg(windows)]
impl Stream for PipeStream {
    fn available(&mut self) -> io::Result<usize> {
        crate::sys::bytes_waiting(&self.file).map(|count| count as usize)
    }

    fn read_some(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        io::Read::read(&mut self.file, buf)
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        io::Write::write_all(&mut self.file, bytes)
    }
}

/// No connection exists on this platform.
#[cfg(not(windows))]
#[derive(Debug)]
pub(crate) enum PipeStream {}

/// Always `Unsupported`: see the module's documentation.
#[cfg(not(windows))]
pub(crate) fn connect(_endpoint: &Endpoint) -> io::Result<PipeStream> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(windows))]
impl crate::frame::Stream for PipeStream {
    fn available(&mut self) -> io::Result<usize> {
        match *self {}
    }

    fn read_some(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        match *self {}
    }

    fn write_all(&mut self, _bytes: &[u8]) -> io::Result<()> {
        match *self {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names tried are Discord's ten, in order; a test's names are its own.
    #[test]
    fn discord_has_ten_pipes_and_a_test_pipe_has_a_name_of_its_own() {
        let production = Endpoint {
            prefix: DISCORD_PREFIX.to_owned(),
            count: 10,
        };
        let names: Vec<String> = production.names().collect();
        assert_eq!(names.len(), 10);
        assert_eq!(names[0], r"\\.\pipe\discord-ipc-0");
        assert_eq!(names[9], r"\\.\pipe\discord-ipc-9");
        let test = Endpoint::test(r"\\.\pipe\aero-discord-test-1-2-".to_owned(), 2);
        assert_eq!(
            test.names().collect::<Vec<_>>(),
            [
                r"\\.\pipe\aero-discord-test-1-2-0",
                r"\\.\pipe\aero-discord-test-1-2-1"
            ]
        );
    }

    /// A test that asked for Discord's own pipes would stop right there.
    #[test]
    #[should_panic(expected = "never connects to the Discord app")]
    fn a_test_can_never_reach_the_real_discord() {
        let _ = Endpoint::discord();
    }

    /// Nor can a test name one of Discord's pipes as its own.
    #[test]
    #[should_panic(expected = "a name of its own")]
    fn a_test_pipe_cannot_borrow_discords_name() {
        let _ = Endpoint::test(DISCORD_PREFIX.to_owned(), 1);
    }

    /// Not in another case either: Windows finds `Discord-IPC-0` under the same name.
    #[test]
    #[should_panic(expected = "a name of its own")]
    fn a_test_pipe_cannot_borrow_discords_name_in_another_case() {
        let _ = Endpoint::test(r"\\.\pipe\Discord-IPC-".to_owned(), 1);
    }
}
