//! Where the Discord app listens, and the connection to it.
//!
//! On Windows the desktop app serves `\\.\pipe\discord-ipc-0`, or the next free number up to 9
//! when another Discord (PTB, Canary) has that one; the client takes the first that opens. On
//! Linux and macOS it serves a Unix socket of the same name in its runtime or temporary folder
//! ([`discord_folders`]; the Flatpak and Snap packages one folder further down), and the client
//! takes the first socket that accepts.

use std::io;

#[cfg(any(windows, unix))]
use crate::frame::Stream;

/// Discord's pipe names, without the number.
#[cfg(windows)]
const DISCORD_PREFIX: &str = r"\\.\pipe\discord-ipc-";

/// Discord's socket names, without the number, in each of [`discord_folders`].
#[cfg(not(windows))]
const DISCORD_PREFIX: &str = "discord-ipc-";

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

/// The folders the Discord app puts its socket in, in the order they are tried: its runtime folder
/// and the temporary-folder variables Discord's own SDK reads (`XDG_RUNTIME_DIR`, `TMPDIR`, `TMP`,
/// `TEMP`; `var` gives their values), then `/tmp`, each also with the sandboxed packages'
/// subfolders (Flatpak's `app/com.discordapp.Discord`, Snap's `snap.discord`). A value that is
/// not a full path is skipped, and a folder is tried once.
#[cfg(unix)]
pub(crate) fn discord_folders(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;
    let mut bases: Vec<PathBuf> = Vec::new();
    let named = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
        .into_iter()
        .filter_map(|name| var(name).map(PathBuf::from));
    for base in named.chain(std::iter::once(PathBuf::from("/tmp"))) {
        if base.is_absolute() && !bases.contains(&base) {
            bases.push(base);
        }
    }
    bases
        .into_iter()
        .flat_map(|base| {
            [
                base.clone(),
                base.join("app").join("com.discordapp.Discord"),
                base.join("snap.discord"),
            ]
        })
        .collect()
}

#[cfg(unix)]
impl Endpoint {
    /// Every socket path, in the order they are tried: Discord's names in each of `folders`, or
    /// a test's names as they are (a full path prefix of its own).
    pub(crate) fn paths(&self, folders: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
        if self.prefix.starts_with('/') {
            return self.names().map(std::path::PathBuf::from).collect();
        }
        folders
            .iter()
            .flat_map(|folder| self.names().map(move |name| folder.join(name)))
            .collect()
    }
}

/// An open connection to a Discord socket.
#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct PipeStream {
    socket: std::os::unix::net::UnixStream,
    /// What [`Stream::available`] read ahead and [`Stream::read_some`] has not handed out yet.
    pending: std::collections::VecDeque<u8>,
    /// The other side has closed: nothing comes after `pending`.
    ended: bool,
}

#[cfg(unix)]
impl PipeStream {
    /// Wraps a connected socket (either end; the tests' mock Discord has the other).
    pub(crate) fn from_socket(socket: std::os::unix::net::UnixStream) -> Self {
        Self {
            socket,
            pending: std::collections::VecDeque::new(),
            ended: false,
        }
    }

    /// One read of what is waiting, without waiting. The socket is non-blocking only while this
    /// runs, so writes stay plain blocking writes.
    fn read_ahead(&mut self) -> io::Result<()> {
        let mut chunk = [0_u8; 4096];
        self.socket.set_nonblocking(true)?;
        let read = loop {
            match io::Read::read(&mut self.socket, &mut chunk) {
                Ok(0) => {
                    self.ended = true;
                    break Ok(());
                }
                Ok(count) => {
                    self.pending.extend(&chunk[..count]);
                    break Ok(());
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => break Err(error),
            }
        };
        self.socket.set_nonblocking(false)?;
        read
    }
}

/// Connects to the first of `endpoint`'s sockets that accepts.
///
/// # Errors
///
/// The last socket's error when none accepted (`NotFound` when Discord is not running).
#[cfg(unix)]
pub(crate) fn connect(endpoint: &Endpoint) -> io::Result<PipeStream> {
    let folders = discord_folders(|name| std::env::var_os(name));
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for path in endpoint.paths(&folders) {
        match std::os::unix::net::UnixStream::connect(&path) {
            Ok(socket) => return Ok(PipeStream::from_socket(socket)),
            Err(error) => last = error,
        }
    }
    Err(last)
}

#[cfg(unix)]
impl Stream for PipeStream {
    fn available(&mut self) -> io::Result<usize> {
        if !self.ended {
            self.read_ahead()?;
        }
        if self.ended && self.pending.is_empty() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(self.pending.len())
    }

    fn read_some(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = buf.len().min(self.pending.len());
        for (slot, byte) in buf.iter_mut().zip(self.pending.drain(..count)) {
            *slot = byte;
        }
        Ok(count)
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        io::Write::write_all(&mut self.socket, bytes)
    }
}

/// No connection exists on this platform.
#[cfg(not(any(windows, unix)))]
#[derive(Debug)]
pub(crate) enum PipeStream {}

/// Always `Unsupported`: see the module's documentation.
#[cfg(not(any(windows, unix)))]
pub(crate) fn connect(_endpoint: &Endpoint) -> io::Result<PipeStream> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(any(windows, unix)))]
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
    #[cfg(windows)]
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

    /// Unix: Discord's ten names in each folder, the runtime folder first, then the temporary
    /// ones and `/tmp`, each with the Flatpak and Snap subfolders; an unset, relative or repeated
    /// folder is skipped. A test's names are full paths of its own.
    #[cfg(unix)]
    #[test]
    fn discord_has_ten_sockets_in_each_folder_and_a_test_socket_has_a_path_of_its_own() {
        use std::path::PathBuf;
        let env = |name: &str| match name {
            "XDG_RUNTIME_DIR" => Some("/run/user/1000".into()),
            "TMPDIR" => Some("relative/tmp".into()),
            "TMP" => Some("/tmp".into()),
            _ => None,
        };
        let folders = discord_folders(env);
        let expected: Vec<PathBuf> = [
            "/run/user/1000",
            "/run/user/1000/app/com.discordapp.Discord",
            "/run/user/1000/snap.discord",
            "/tmp",
            "/tmp/app/com.discordapp.Discord",
            "/tmp/snap.discord",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(folders, expected);
        assert_eq!(
            discord_folders(|_| None),
            [
                PathBuf::from("/tmp"),
                PathBuf::from("/tmp/app/com.discordapp.Discord"),
                PathBuf::from("/tmp/snap.discord")
            ]
        );

        let production = Endpoint {
            prefix: DISCORD_PREFIX.to_owned(),
            count: 10,
        };
        let paths = production.paths(&folders);
        assert_eq!(paths.len(), 60);
        assert_eq!(paths[0], PathBuf::from("/run/user/1000/discord-ipc-0"));
        assert_eq!(paths[9], PathBuf::from("/run/user/1000/discord-ipc-9"));
        assert_eq!(
            paths[10],
            PathBuf::from("/run/user/1000/app/com.discordapp.Discord/discord-ipc-0")
        );
        assert_eq!(paths[59], PathBuf::from("/tmp/snap.discord/discord-ipc-9"));

        let test = Endpoint::test("/tmp/x/aero-discord-test-1-2-".to_owned(), 2);
        assert_eq!(
            test.paths(&folders),
            [
                PathBuf::from("/tmp/x/aero-discord-test-1-2-0"),
                PathBuf::from("/tmp/x/aero-discord-test-1-2-1")
            ]
        );
    }

    /// Unix: what arrives in pieces is read ahead without waiting and handed out in order, and
    /// the other side closing is an error once everything it sent has been read.
    #[cfg(unix)]
    #[test]
    fn a_socket_is_read_without_waiting_and_its_end_is_an_error_after_the_last_byte() {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().expect("a socket pair");
        let mut stream = PipeStream::from_socket(ours);
        let mut other = PipeStream::from_socket(theirs);
        assert_eq!(stream.available().expect("nothing yet"), 0);
        other.write_all(b"hello").expect("write");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while stream.available().expect("open") < 5 {
            assert!(std::time::Instant::now() < deadline, "the bytes never came");
        }
        let mut buf = [0_u8; 3];
        assert_eq!(stream.read_some(&mut buf).expect("read"), 3);
        assert_eq!(&buf, b"hel");
        drop(other);
        let mut rest = [0_u8; 8];
        assert_eq!(stream.available().expect("two bytes are left"), 2);
        assert_eq!(stream.read_some(&mut rest).expect("read"), 2);
        assert_eq!(&rest[..2], b"lo");
        assert!(stream.available().is_err(), "the other side is gone");
        stream.write_all(b"x").expect_err("nobody reads it");
    }
}
