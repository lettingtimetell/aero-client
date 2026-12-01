//! Discord's IPC framing: an op code and a length, both 32-bit little-endian, then that many
//! bytes of JSON.
//!
//! The stream under it ([`Stream`]) says how many bytes are waiting and reads only those, so a
//! read never blocks: [`read_frame`] waits for the rest of a frame in short sleeps up to its
//! deadline. On Windows a blocking read on Discord's pipe could not be given a timeout, and a
//! second thread could not write while one waits (a synchronous handle runs one call at a time).

use std::io;
use std::time::{Duration, Instant};

/// `HANDSHAKE`: the first frame a client sends, `{"v":1,"client_id":"<application id>"}`.
pub(crate) const OP_HANDSHAKE: u32 = 0;
/// `FRAME`: every command, answer and event after the handshake.
pub(crate) const OP_FRAME: u32 = 1;
/// `CLOSE`: either side ends the connection; Discord's carries `{"code":..,"message":".."}`.
pub(crate) const OP_CLOSE: u32 = 2;
/// `PING`: answered with a [`OP_PONG`] that carries the same body.
pub(crate) const OP_PING: u32 = 3;
/// `PONG`: the answer to a [`OP_PING`].
pub(crate) const OP_PONG: u32 = 4;

/// The largest frame body accepted. Discord's frames are a few hundred bytes to a few KB (its
/// READY, an answer that repeats the activity); a larger length means the stream is out of step.
pub(crate) const MAX_BODY: usize = 1 << 20;

/// How long [`read_frame`] sleeps while nothing is waiting.
const POLL_STEP: Duration = Duration::from_millis(2);

/// One frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Frame {
    /// The op code ([`OP_FRAME`] and friends).
    pub(crate) op: u32,
    /// The JSON body, as sent.
    pub(crate) body: Vec<u8>,
}

/// A byte stream to or from Discord that never blocks on a read.
pub(crate) trait Stream {
    /// How many bytes can be read now without waiting. An error when the other side has gone
    /// (and everything it sent has been read).
    fn available(&mut self) -> io::Result<usize>;
    /// Reads at most `buf.len()` bytes, called only with no more than [`Stream::available`]
    /// reported, so it returns at once.
    fn read_some(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    /// Writes all of `bytes`.
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()>;
}

/// The bytes of one frame: the header, then `body`.
#[must_use]
pub(crate) fn encode(op: u32, body: &[u8]) -> Vec<u8> {
    let len = u32::try_from(body.len()).expect("a frame body fits in 32 bits");
    let mut bytes = Vec::with_capacity(8 + body.len());
    bytes.extend_from_slice(&op.to_le_bytes());
    bytes.extend_from_slice(&len.to_le_bytes());
    bytes.extend_from_slice(body);
    bytes
}

/// Writes one frame in one write (Discord reads it whole).
pub(crate) fn write_frame(stream: &mut impl Stream, op: u32, body: &[u8]) -> io::Result<()> {
    stream.write_all(&encode(op, body))
}

/// Reads one frame, waiting up to `deadline` for all of it.
///
/// # Errors
///
/// [`io::ErrorKind::TimedOut`] when it did not all come in time, `UnexpectedEof` or the stream's
/// own error when the other side went away, `InvalidData` for a length above [`MAX_BODY`]. After
/// any error the stream may be in the middle of a frame: the caller drops the connection.
pub(crate) fn read_frame(stream: &mut impl Stream, deadline: Instant) -> io::Result<Frame> {
    let mut header = [0_u8; 8];
    read_exact_by(stream, &mut header, deadline)?;
    let [o0, o1, o2, o3, l0, l1, l2, l3] = header;
    let op = u32::from_le_bytes([o0, o1, o2, o3]);
    let len = u32::from_le_bytes([l0, l1, l2, l3]) as usize;
    if len > MAX_BODY {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("a frame of {len} bytes"),
        ));
    }
    let mut body = vec![0_u8; len];
    read_exact_by(stream, &mut body, deadline)?;
    Ok(Frame { op, body })
}

/// Fills `buf` from what the stream has, sleeping [`POLL_STEP`] while it has nothing.
fn read_exact_by(stream: &mut impl Stream, buf: &mut [u8], deadline: Instant) -> io::Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        let waiting = stream.available()?;
        if waiting == 0 {
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(POLL_STEP);
            continue;
        }
        let end = buf.len().min(filled + waiting);
        let read = stream.read_some(&mut buf[filled..end])?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        filled += read;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    /// An in-memory stream: what `incoming` holds can be read, `closed` makes an empty stream
    /// fail like a pipe whose other end has gone, and writes land in `written`.
    #[derive(Debug, Default, Clone)]
    struct MemoryStream {
        incoming: Arc<Mutex<VecDeque<u8>>>,
        closed: Arc<Mutex<bool>>,
        written: Arc<Mutex<Vec<u8>>>,
    }

    impl MemoryStream {
        fn push(&self, bytes: &[u8]) {
            self.incoming.lock().unwrap().extend(bytes);
        }
    }

    impl Stream for MemoryStream {
        fn available(&mut self) -> io::Result<usize> {
            let waiting = self.incoming.lock().unwrap().len();
            if waiting == 0 && *self.closed.lock().unwrap() {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            Ok(waiting)
        }

        fn read_some(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut incoming = self.incoming.lock().unwrap();
            let count = buf.len().min(incoming.len());
            for (slot, byte) in buf.iter_mut().zip(incoming.drain(..count)) {
                *slot = byte;
            }
            Ok(count)
        }

        fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
            self.written.lock().unwrap().extend_from_slice(bytes);
            Ok(())
        }
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    /// The header is the op code then the body's length, both 32-bit little-endian, as
    /// Discord's RPC documentation shows for a handshake (`00 00 00 00`, then `2D 00 00 00` for
    /// 45 bytes).
    #[test]
    fn a_frame_is_the_op_and_the_length_little_endian_then_the_json() {
        assert_eq!(
            encode(OP_FRAME, b"{}"),
            [1, 0, 0, 0, 2, 0, 0, 0, b'{', b'}'],
            "op 1, length 2, the body"
        );
        let body = vec![b'x'; 45];
        let bytes = encode(OP_HANDSHAKE, &body);
        assert_eq!(bytes[..8], [0, 0, 0, 0, 0x2D, 0, 0, 0]);
        assert_eq!(bytes.len(), 8 + 45);
        let long = vec![b'y'; 0x0001_0203];
        assert_eq!(
            encode(OP_PONG, &long)[..8],
            [4, 0, 0, 0, 0x03, 0x02, 0x01, 0]
        );

        let mut stream = MemoryStream::default();
        write_frame(&mut stream, OP_PING, b"{\"n\":1}").unwrap();
        let written = stream.written.lock().unwrap().clone();
        assert_eq!(written, encode(OP_PING, b"{\"n\":1}"));
        stream.push(&written);
        assert_eq!(
            read_frame(&mut stream, soon()).unwrap(),
            Frame {
                op: OP_PING,
                body: b"{\"n\":1}".to_vec()
            }
        );
    }

    /// Frames read back one at a time from one buffer, and a frame that arrives in pieces
    /// (the header first, the body later) is waited for and put together.
    #[test]
    fn frames_read_back_in_order_and_a_split_frame_is_waited_for() {
        let mut stream = MemoryStream::default();
        stream.push(&encode(OP_FRAME, b"one"));
        stream.push(&encode(OP_CLOSE, b"two"));
        stream.push(&encode(OP_FRAME, b""));
        assert_eq!(read_frame(&mut stream, soon()).unwrap().body, b"one");
        let second = read_frame(&mut stream, soon()).unwrap();
        assert_eq!((second.op, second.body.as_slice()), (OP_CLOSE, &b"two"[..]));
        assert_eq!(read_frame(&mut stream, soon()).unwrap().body, b"");

        let bytes = encode(OP_FRAME, br#"{"evt":"READY"}"#);
        stream.push(&bytes[..5]);
        let later = stream.clone();
        let rest = bytes[5..].to_vec();
        let feeder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            later.push(&rest[..4]);
            std::thread::sleep(Duration::from_millis(30));
            later.push(&rest[4..]);
        });
        let frame = read_frame(&mut stream, soon()).unwrap();
        feeder.join().unwrap();
        assert_eq!(frame.body, br#"{"evt":"READY"}"#);
    }

    /// Nothing in time is a timeout, a stream that ends mid-frame is an error, and a length
    /// above the cap is refused before anything is allocated for it.
    #[test]
    fn a_late_a_cut_or_an_oversized_frame_is_an_error() {
        let mut stream = MemoryStream::default();
        let started = Instant::now();
        let late = read_frame(&mut stream, Instant::now() + Duration::from_millis(40));
        assert_eq!(late.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() >= Duration::from_millis(40));

        stream.push(&encode(OP_FRAME, b"cut short")[..10]);
        *stream.closed.lock().unwrap() = true;
        assert_eq!(
            read_frame(&mut stream, soon()).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );

        let mut huge = MemoryStream::default();
        let too_long = u32::try_from(MAX_BODY + 1).unwrap();
        huge.push(&OP_FRAME.to_le_bytes());
        huge.push(&too_long.to_le_bytes());
        assert_eq!(
            read_frame(&mut huge, soon()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
