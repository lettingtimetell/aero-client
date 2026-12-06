//! The client side of the D-Bus handshake, after the D-Bus Specification's "Authentication
//! Protocol", with the EXTERNAL mechanism: the kernel tells the bus which user is at the other end
//! of a Unix socket, and the client claims that user (or leaves the bus to use what the kernel
//! said). A session bus on Linux offers it.

use std::io::{self, Read, Write};

/// The longest handshake line read. The bus's lines are short (`OK` and a 32-digit GUID).
const MAX_LINE: usize = 1024;

/// The most server lines read before the handshake is given up.
const MAX_ROUNDS: usize = 4;

/// Runs the handshake on a fresh connection, up to and including `BEGIN`: after it, the stream
/// carries binary messages. `uid` is the effective user id to claim; `None` sends no claim, and
/// the bus then uses the socket's credentials.
pub(crate) fn authenticate<S: Read + Write>(stream: &mut S, uid: Option<u32>) -> io::Result<()> {
    // The leading nul byte is where some systems pass credentials; Linux reads them from the
    // socket itself.
    let mut first = b"\0AUTH EXTERNAL".to_vec();
    if let Some(uid) = uid {
        first.push(b' ');
        for byte in uid.to_string().bytes() {
            first.extend_from_slice(format!("{byte:02x}").as_bytes());
        }
    }
    first.extend_from_slice(b"\r\n");
    stream.write_all(&first)?;
    for _ in 0..MAX_ROUNDS {
        let line = read_line(stream)?;
        let command = line.split(' ').next().unwrap_or_default();
        match command {
            "OK" => {
                stream.write_all(b"BEGIN\r\n")?;
                stream.flush()?;
                return Ok(());
            }
            // The bus asks for the claim it did not get: answer with none, so it uses the
            // socket's credentials.
            "DATA" => stream.write_all(b"DATA\r\n")?,
            "REJECTED" => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("the bus refused the handshake ({line})"),
                ))
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unexpected handshake line: {line:?}"),
                ))
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "the handshake did not finish",
    ))
}

/// One `\r\n`-terminated line, without its terminator.
fn read_line<R: Read>(stream: &mut R) -> io::Result<String> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        stream.read_exact(&mut byte)?;
        if byte[0] == b'\n' {
            break;
        }
        if line.len() == MAX_LINE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "an overlong handshake line",
            ));
        }
        line.push(byte[0]);
    }
    if line.pop() != Some(b'\r') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "a handshake line without its carriage return",
        ));
    }
    String::from_utf8(line).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not text"))
}

/// The effective user id from the text of `/proc/self/status` (its `Uid:` line holds the real,
/// effective, saved and file-system ids; the kernel reports the effective one to the bus).
pub(crate) fn effective_uid_from_status(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|ids| ids.split_whitespace().nth(1))
        .and_then(|id| id.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bus that answers with `script` and records what the client wrote.
    struct ScriptedBus {
        script: io::Cursor<Vec<u8>>,
        written: Vec<u8>,
    }

    impl ScriptedBus {
        fn new(script: &str) -> Self {
            Self {
                script: io::Cursor::new(script.as_bytes().to_vec()),
                written: Vec::new(),
            }
        }

        fn written(&self) -> String {
            String::from_utf8_lossy(&self.written).into_owned()
        }
    }

    impl Read for ScriptedBus {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.script.read(buffer)
        }
    }

    impl Write for ScriptedBus {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn the_user_id_is_claimed_in_hex_and_ok_leads_to_begin() {
        let mut bus = ScriptedBus::new("OK 0123456789abcdef0123456789abcdef\r\n");
        authenticate(&mut bus, Some(1000)).expect("accepted");
        // "1000" as ASCII digits, hex-encoded, as libdbus and sd-bus send it.
        assert_eq!(bus.written(), "\0AUTH EXTERNAL 31303030\r\nBEGIN\r\n");
    }

    #[test]
    fn without_a_user_id_the_bus_asks_and_gets_an_empty_answer() {
        let mut bus = ScriptedBus::new("DATA\r\nOK 0123\r\n");
        authenticate(&mut bus, None).expect("accepted");
        assert_eq!(bus.written(), "\0AUTH EXTERNAL\r\nDATA\r\nBEGIN\r\n");
    }

    #[test]
    fn refusals_errors_and_broken_lines_fail() {
        let rejected = authenticate(
            &mut ScriptedBus::new("REJECTED DBUS_COOKIE_SHA1\r\n"),
            Some(1),
        );
        assert_eq!(
            rejected.unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        let error = authenticate(&mut ScriptedBus::new("ERROR bad\r\n"), Some(1));
        assert_eq!(error.unwrap_err().kind(), io::ErrorKind::InvalidData);
        let eof = authenticate(&mut ScriptedBus::new("OK 01"), Some(1));
        assert_eq!(eof.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        let bare = authenticate(&mut ScriptedBus::new("OK 01\n"), Some(1));
        assert_eq!(bare.unwrap_err().kind(), io::ErrorKind::InvalidData);
        let long = "DATA ".to_owned() + &"a".repeat(MAX_LINE) + "\r\n";
        let overlong = authenticate(&mut ScriptedBus::new(&long), Some(1));
        assert_eq!(overlong.unwrap_err().kind(), io::ErrorKind::InvalidData);
        let endless = authenticate(&mut ScriptedBus::new(&"DATA\r\n".repeat(10)), None);
        assert!(endless.is_err(), "a bus that never says OK");
    }

    #[test]
    fn the_effective_uid_is_read_from_the_status_text() {
        let status =
            "Name:\tmc-client\nUmask:\t0022\nUid:\t1000\t1001\t1000\t1000\nGid:\t1\t1\t1\t1\n";
        assert_eq!(effective_uid_from_status(status), Some(1001));
        assert_eq!(effective_uid_from_status("Uid:\t0\n"), None, "a cut line");
        assert_eq!(effective_uid_from_status("Name:\tx\n"), None);
    }
}
