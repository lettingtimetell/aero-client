//! A connection to the session bus (Linux): the socket, the handshake, `Hello`, and a reader thread
//! that hands each reply to the waiting call and each signal to a handler.
//!
//! One thread makes the calls (the media worker), one at a time; a reply that arrives after its
//! call gave up waiting is dropped by its serial. Dropping the connection shuts the socket down,
//! which ends the reader thread at once.

use std::ffi::OsStr;
use std::fmt;
use std::io::{self, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::address::{self, BusAddress};
use super::wire::{self, Kind, Message, Value, WireError};
use super::{auth, BUS_INTERFACE, BUS_NAME, BUS_PATH};

/// The longest the handshake, `Hello` and each write may take.
const IO_TIMEOUT: Duration = Duration::from_secs(2);

/// What the reader thread passes to the event handler.
#[derive(Debug)]
pub(crate) enum Event<'a> {
    /// A signal the bus delivered (the match rules decide which).
    Signal(&'a Message),
    /// The connection is gone: the bus closed it, it broke, or it was dropped. Sent once, last.
    Closed,
}

/// Why a call returned no reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CallError {
    /// The peer answered with an error (or with a reply that could not be read).
    Refused { name: String, text: String },
    /// No answer in time.
    Timeout,
    /// The connection is gone.
    Disconnected,
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CallError::Refused { name, text } if text.is_empty() => write!(f, "{name}"),
            CallError::Refused { name, text } => write!(f, "{name}: {text}"),
            CallError::Timeout => f.write_str("no reply in time"),
            CallError::Disconnected => f.write_str("the bus connection is gone"),
        }
    }
}

/// What the reader thread passes to the waiting call.
enum Reply {
    Message(Message),
    /// A reply to this serial arrived but could not be read.
    Unreadable(u32),
}

/// An open connection. Calls go out from the owning thread; replies and signals come in on the
/// reader thread.
pub(crate) struct Connection {
    writer: Arc<Mutex<UnixStream>>,
    /// Another handle to the socket, to shut it down without waiting for the writer.
    control: UnixStream,
    replies: mpsc::Receiver<Reply>,
    serials: Arc<AtomicU32>,
    alive: Arc<AtomicBool>,
    unique_name: String,
}

impl Connection {
    /// Connects to the first of `addresses` that accepts, then as [`Connection::start`].
    pub(crate) fn open<F>(
        addresses: &[BusAddress],
        uid: Option<u32>,
        on_event: F,
    ) -> io::Result<Self>
    where
        F: FnMut(Event<'_>) + Send + 'static,
    {
        let mut failure = io::Error::new(io::ErrorKind::NotFound, "no session bus address");
        for address in addresses {
            match connect(address) {
                Ok(stream) => return Self::start(stream, uid, on_event),
                Err(error) => failure = error,
            }
        }
        Err(failure)
    }

    /// Authenticates as `uid` on a connected `stream`, starts the reader thread, which calls
    /// `on_event` for each signal and once at the end, and says `Hello` to the bus.
    pub(crate) fn start<F>(stream: UnixStream, uid: Option<u32>, on_event: F) -> io::Result<Self>
    where
        F: FnMut(Event<'_>) + Send + 'static,
    {
        stream.set_read_timeout(Some(IO_TIMEOUT))?;
        stream.set_write_timeout(Some(IO_TIMEOUT))?;
        auth::authenticate(&mut &stream, uid)?;
        // From here the reader thread reads, and waits as long as the bus is quiet.
        stream.set_read_timeout(None)?;
        let reader = stream.try_clone()?;
        let control = stream.try_clone()?;
        let writer = Arc::new(Mutex::new(stream));
        let serials = Arc::new(AtomicU32::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let (reply_sender, replies) = mpsc::channel();
        let thread = ReaderThread {
            writer: Arc::clone(&writer),
            serials: Arc::clone(&serials),
            alive: Arc::clone(&alive),
            replies: reply_sender,
        };
        std::thread::Builder::new()
            .name("mc-media-dbus".to_owned())
            .spawn(move || thread.run(reader, on_event))?;
        let mut connection = Self {
            writer,
            control,
            replies,
            serials,
            alive,
            unique_name: String::new(),
        };
        let hello = Message::method_call(BUS_NAME, BUS_PATH, BUS_INTERFACE, "Hello", Vec::new());
        let reply = connection
            .call(hello, IO_TIMEOUT)
            .map_err(|error| io::Error::other(format!("Hello failed: {error}")))?;
        connection.unique_name = reply
            .body
            .first()
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Ok(connection)
    }

    /// The name the bus gave this connection (`:1.42`).
    pub(crate) fn unique_name(&self) -> &str {
        &self.unique_name
    }

    /// Whether the connection still works.
    pub(crate) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Sends a method call and waits up to `timeout` for its reply. An error reply is
    /// [`CallError::Refused`].
    pub(crate) fn call(
        &mut self,
        mut message: Message,
        timeout: Duration,
    ) -> Result<Message, CallError> {
        let serial = self.send(&mut message)?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.replies.recv_timeout(left) {
                Ok(Reply::Message(reply)) if reply.reply_serial == Some(serial) => {
                    return if reply.kind == Kind::Error {
                        Err(CallError::Refused {
                            name: reply.error_name.clone().unwrap_or_default(),
                            text: reply.error_text().to_owned(),
                        })
                    } else {
                        Ok(reply)
                    };
                }
                Ok(Reply::Unreadable(unreadable)) if unreadable == serial => {
                    return Err(CallError::Refused {
                        name: "an unreadable reply".to_owned(),
                        text: String::new(),
                    });
                }
                // A late reply to an earlier call that gave up waiting.
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(CallError::Timeout),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(CallError::Disconnected),
            }
        }
    }

    /// Sends `message` under a new serial, which it returns.
    pub(crate) fn send(&self, message: &mut Message) -> Result<u32, CallError> {
        if !self.is_alive() {
            return Err(CallError::Disconnected);
        }
        message.serial = next_serial(&self.serials);
        let bytes = message.encode().map_err(|error| CallError::Refused {
            name: "not sent".to_owned(),
            text: error.to_string(),
        })?;
        write_message(&self.writer, &self.alive, &bytes)?;
        Ok(message.serial)
    }
}

impl Drop for Connection {
    /// Shuts the socket down: the reader thread sees the end at once and stops.
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        let _ = self.control.shutdown(Shutdown::Both);
    }
}

/// The session bus addresses from this process's environment.
pub(crate) fn session_addresses() -> Vec<BusAddress> {
    let variable = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR");
    address::session(
        variable.as_deref(),
        runtime_dir.as_deref().map(OsStr::as_bytes),
    )
}

/// This process's effective user id, which the kernel reports to the bus.
pub(crate) fn effective_uid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    auth::effective_uid_from_status(&status)
}

fn connect(address: &BusAddress) -> io::Result<UnixStream> {
    match address {
        BusAddress::Path(path) => UnixStream::connect(Path::new(OsStr::from_bytes(path))),
        BusAddress::Abstract(name) => {
            use std::os::linux::net::SocketAddrExt;
            let address = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
            UnixStream::connect_addr(&address)
        }
    }
}

fn next_serial(serials: &AtomicU32) -> u32 {
    loop {
        // Serials wrap, skipping 0, which the protocol does not allow.
        let serial = serials.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if serial != 0 {
            return serial;
        }
    }
}

/// Writes one whole message; a failed write leaves the stream unusable, so it ends the connection.
fn write_message(
    writer: &Mutex<UnixStream>,
    alive: &AtomicBool,
    bytes: &[u8],
) -> Result<(), CallError> {
    let mut stream = writer.lock().unwrap_or_else(PoisonError::into_inner);
    if let Err(error) = stream.write_all(bytes) {
        tracing::debug!("D-Bus write failed: {error}");
        alive.store(false, Ordering::Release);
        let _ = stream.shutdown(Shutdown::Both);
        return Err(CallError::Disconnected);
    }
    Ok(())
}

/// Reads one whole message. `Ok(None)` when it was larger than [`wire::MAX_MESSAGE`] and was
/// skipped unread.
pub(crate) fn read_message(input: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut start = [0u8; 16];
    input.read_exact(&mut start)?;
    let length = wire::message_length(&start)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    let rest = length.saturating_sub(start.len());
    if length > wire::MAX_MESSAGE {
        let wanted = u64::try_from(rest).unwrap_or(u64::MAX);
        let skipped = io::copy(&mut input.take(wanted), &mut io::sink())?;
        if skipped < wanted {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        tracing::debug!("a {length}-byte D-Bus message was skipped");
        return Ok(None);
    }
    let mut bytes = vec![0u8; length];
    bytes[..start.len()].copy_from_slice(&start);
    input.read_exact(&mut bytes[start.len()..])?;
    Ok(Some(bytes))
}

/// The reader thread's share of the connection.
struct ReaderThread {
    writer: Arc<Mutex<UnixStream>>,
    serials: Arc<AtomicU32>,
    alive: Arc<AtomicBool>,
    replies: mpsc::Sender<Reply>,
}

impl ReaderThread {
    fn run<F: FnMut(Event<'_>)>(self, stream: UnixStream, mut on_event: F) {
        crate::worker::contain_panics_on_this_thread();
        let mut input = BufReader::with_capacity(16 << 10, stream);
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
            self.read_all(&mut input, &mut on_event);
        }));
        if outcome.is_err() {
            tracing::warn!("the D-Bus reader stopped after an internal error");
        }
        self.alive.store(false, Ordering::Release);
        let _ = input.get_ref().shutdown(Shutdown::Both);
        let _ = std::panic::catch_unwind(AssertUnwindSafe(|| on_event(Event::Closed)));
        // Returning drops the reply sender: a waiting call fails at once.
    }

    fn read_all(&self, input: &mut impl Read, on_event: &mut impl FnMut(Event<'_>)) {
        loop {
            let bytes = match read_message(input) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => continue,
                Err(error) => {
                    if error.kind() != io::ErrorKind::UnexpectedEof {
                        tracing::debug!("D-Bus connection ended: {error}");
                    }
                    return;
                }
            };
            match Message::decode(&bytes) {
                Ok(message) => match message.kind {
                    Kind::MethodReturn | Kind::Error => {
                        if self.replies.send(Reply::Message(message)).is_err() {
                            return;
                        }
                    }
                    Kind::Signal => on_event(Event::Signal(&message)),
                    Kind::MethodCall => self.answer(&message),
                },
                // Unknown message types are ignored, as the protocol asks.
                Err(WireError::UnknownKind) => {}
                Err(error) => {
                    tracing::debug!("an unreadable D-Bus message was skipped: {error}");
                    if let Some(serial) = Message::reply_serial_of(&bytes) {
                        let _ = self.replies.send(Reply::Unreadable(serial));
                    }
                }
            }
        }
    }

    /// Someone called a method on this connection: it offers none, but answers `Ping` (a liveness
    /// check some tools send) and says so to anything else, so callers need not time out.
    fn answer(&self, call: &Message) {
        if !call.expects_reply() {
            return;
        }
        let ping = call.interface.as_deref() == Some("org.freedesktop.DBus.Peer")
            && call.member.as_deref() == Some("Ping");
        let mut reply = if ping {
            Message::method_return(call, Vec::new())
        } else {
            Message::error(
                call,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "This connection offers no methods.",
            )
        };
        reply.serial = next_serial(&self.serials);
        if let Ok(bytes) = reply.encode() {
            let _ = write_message(&self.writer, &self.alive, &bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbus::testbus::TestBus;
    use crate::worker::tests::eventually;

    fn pair() -> (UnixStream, UnixStream) {
        UnixStream::pair().expect("socket pair")
    }

    /// A connection to a fake bus whose `handler` answers every call but `Hello`, and the events
    /// the connection reported.
    fn connect_to(
        handler: impl FnMut(&Message) -> Vec<Message> + Send + 'static,
    ) -> (Connection, TestBus, Arc<Mutex<Vec<String>>>) {
        let (client, server) = pair();
        let bus = TestBus::serve(server, handler);
        let events = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&events);
        let connection = Connection::start(client, Some(1000), move |event| {
            let text = match event {
                Event::Signal(message) => {
                    format!("signal {}", message.member.as_deref().unwrap_or_default())
                }
                Event::Closed => "closed".to_owned(),
            };
            seen.lock().unwrap().push(text);
        })
        .expect("connected");
        (connection, bus, events)
    }

    fn echo(call: &Message) -> Vec<Message> {
        vec![Message::method_return(call, call.body.clone())]
    }

    #[test]
    fn the_handshake_and_hello_give_a_unique_name_and_calls_get_their_replies() {
        let (mut connection, bus, _) = connect_to(echo);
        assert_eq!(connection.unique_name(), ":1.1");
        assert_eq!(bus.handshake(), "AUTH EXTERNAL 31303030");
        let call = Message::method_call(":1.9", "/p", "a.B", "Echo", vec![Value::U32(7)]);
        let reply = connection
            .call(call, Duration::from_secs(5))
            .expect("a reply");
        assert_eq!(reply.body, vec![Value::U32(7)]);
        assert!(connection.is_alive());
    }

    #[test]
    fn an_error_reply_is_refused_with_its_name_and_text() {
        let (mut connection, _bus, _) =
            connect_to(|call| vec![Message::error(call, "org.example.Error.Nope", "not today")]);
        let call = Message::method_call(":1.9", "/p", "a.B", "C", Vec::new());
        assert_eq!(
            connection.call(call, Duration::from_secs(5)),
            Err(CallError::Refused {
                name: "org.example.Error.Nope".to_owned(),
                text: "not today".to_owned()
            })
        );
    }

    #[test]
    fn a_silent_peer_times_out_and_its_late_reply_is_not_taken_for_the_next() {
        let held = Arc::new(Mutex::new(Vec::<Message>::new()));
        let keep = Arc::clone(&held);
        let (mut connection, bus, _) = connect_to(move |call| {
            if call.member.as_deref() == Some("Slow") {
                keep.lock().unwrap().push(call.clone());
                Vec::new()
            } else {
                echo(call)
            }
        });
        let slow = Message::method_call(":1.9", "/p", "a.B", "Slow", vec![Value::U32(1)]);
        let started = Instant::now();
        assert_eq!(
            connection.call(slow, Duration::from_millis(200)),
            Err(CallError::Timeout)
        );
        assert!(started.elapsed() >= Duration::from_millis(200));
        // The late reply arrives just before the next call's.
        let late = held.lock().unwrap().pop().expect("the slow call arrived");
        bus.emit(Message::method_return(&late, vec![Value::U32(1)]));
        let next = Message::method_call(":1.9", "/p", "a.B", "Echo", vec![Value::U32(2)]);
        let reply = connection.call(next, Duration::from_secs(5)).unwrap();
        assert_eq!(reply.body, vec![Value::U32(2)]);
    }

    #[test]
    fn signals_reach_the_handler_and_calls_to_this_connection_are_answered() {
        let (mut connection, bus, events) = connect_to(echo);
        bus.emit(Message::signal("/org/x", "org.x.Y", "Changed", Vec::new()));
        assert!(eventually(|| events
            .lock()
            .unwrap()
            .contains(&"signal Changed".to_owned())));
        // Another peer calls a method on this connection: an error comes back, a ping is answered.
        let mut call = Message::method_call(":1.1", "/", "org.x.Y", "Anything", Vec::new());
        call.sender = Some(":1.5".to_owned());
        bus.emit(call);
        let mut ping =
            Message::method_call(":1.1", "/", "org.freedesktop.DBus.Peer", "Ping", Vec::new());
        ping.sender = Some(":1.5".to_owned());
        bus.emit(ping);
        assert!(eventually(|| bus.received().len() >= 3));
        let received = bus.received();
        let answers: Vec<_> = received.iter().skip(1).collect();
        assert_eq!(answers[0].kind, Kind::Error);
        assert_eq!(
            answers[0].error_name.as_deref(),
            Some("org.freedesktop.DBus.Error.UnknownMethod")
        );
        assert_eq!(answers[0].destination.as_deref(), Some(":1.5"));
        assert_eq!(answers[1].kind, Kind::MethodReturn);
        // The connection still works.
        let call = Message::method_call(":1.9", "/p", "a.B", "Echo", vec![Value::Bool(true)]);
        assert!(connection.call(call, Duration::from_secs(5)).is_ok());
    }

    #[test]
    fn oversized_and_unreadable_messages_are_skipped_without_losing_the_stream() {
        let (mut connection, bus, events) = connect_to(echo);
        // A signal over the size limit: only its length is read, then it is skipped.
        let mut big = Message::signal(
            "/p",
            "a.B",
            "Big",
            vec![Value::Bytes(vec![7; wire::MAX_MESSAGE])],
        );
        big.serial = 1;
        bus.send_raw(&big.encode().unwrap());
        bus.emit(Message::signal("/p", "a.B", "After", Vec::new()));
        assert!(eventually(|| events
            .lock()
            .unwrap()
            .contains(&"signal After".to_owned())));
        assert!(!events.lock().unwrap().contains(&"signal Big".to_owned()));
        let call = Message::method_call(":1.9", "/p", "a.B", "Echo", vec![Value::I64(-5)]);
        let reply = connection.call(call, Duration::from_secs(5)).unwrap();
        assert_eq!(reply.body, vec![Value::I64(-5)]);
    }

    #[test]
    fn an_unreadable_reply_fails_its_call_at_once() {
        let (connection, bus, _) = connect_to(|_| Vec::new());
        let caller = std::thread::spawn(move || {
            let mut connection = connection;
            let started = Instant::now();
            let call = Message::method_call(":1.9", "/p", "a.B", "Broken", Vec::new());
            (
                connection.call(call, Duration::from_secs(10)),
                started.elapsed(),
            )
        });
        let is_broken = |message: &Message| message.member.as_deref() == Some("Broken");
        assert!(eventually(|| bus.received().iter().any(is_broken)));
        let call = bus.received().into_iter().find(is_broken).unwrap();
        // A reply whose header says its body is a `u32` but which carries one byte.
        let mut reply = Message::method_return(&call, vec![Value::Byte(1)]);
        reply.serial = 99;
        let mut bytes = reply.encode().unwrap();
        let field = [8, 1, b'g', 0, 1, b'y', 0];
        let at = bytes
            .windows(field.len())
            .position(|window| window == field)
            .expect("the signature header field");
        bytes[at + 5] = b'u';
        bus.send_raw(&bytes);
        let (result, elapsed) = caller.join().unwrap();
        assert!(
            matches!(result, Err(CallError::Refused { .. })),
            "{result:?}"
        );
        assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    }

    #[test]
    fn a_closed_bus_fails_calls_at_once_and_reports_closed() {
        let (mut connection, bus, events) = connect_to(echo);
        bus.close();
        assert!(eventually(|| events
            .lock()
            .unwrap()
            .contains(&"closed".to_owned())));
        assert!(!connection.is_alive());
        let started = Instant::now();
        let call = Message::method_call(":1.9", "/p", "a.B", "Echo", Vec::new());
        assert_eq!(
            connection.call(call, Duration::from_secs(5)),
            Err(CallError::Disconnected)
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn dropping_the_connection_ends_the_reader_thread() {
        let (connection, _bus, events) = connect_to(echo);
        drop(connection);
        assert!(eventually(
            || events.lock().unwrap().last() == Some(&"closed".to_owned())
        ));
    }

    #[test]
    fn a_bus_that_refuses_the_handshake_or_says_nothing_fails_to_connect() {
        let (client, server) = pair();
        let refuse = std::thread::spawn(move || {
            let mut server = server;
            let mut buffer = [0u8; 64];
            let _ = server.read(&mut buffer);
            let _ = server.write_all(b"REJECTED EXTERNAL\r\n");
        });
        let error = Connection::start(client, Some(1000), |_| {})
            .err()
            .expect("refused");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        refuse.join().unwrap();

        let (client, server) = pair();
        let started = Instant::now();
        let silent = Connection::start(client, Some(1000), |_| {});
        assert!(silent.is_err(), "no answer within the handshake timeout");
        assert!(started.elapsed() < IO_TIMEOUT * 3);
        drop(server);
    }

    #[test]
    fn nothing_is_listening_at_an_address() {
        let addresses = [
            BusAddress::Path(b"/nonexistent/mc-media-test/bus".to_vec()),
            BusAddress::Abstract(b"mc-media-test-nobody-listens-here".to_vec()),
        ];
        assert!(Connection::open(&addresses, None, |_| {}).is_err());
        assert!(Connection::open(&[], None, |_| {}).is_err());
    }

    #[test]
    fn an_abstract_address_connects() {
        use std::os::linux::net::SocketAddrExt;
        let name = format!("mc-media-test-{}-abstract", std::process::id());
        let address = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
        let listener = std::os::unix::net::UnixListener::bind_addr(&address).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            TestBus::serve(stream, echo)
        });
        let connection = Connection::open(&[BusAddress::Abstract(name.into_bytes())], None, |_| {})
            .expect("connected");
        let bus = server.join().unwrap();
        assert_eq!(connection.unique_name(), ":1.1");
        assert_eq!(
            bus.handshake(),
            "AUTH EXTERNAL",
            "no claim without a user id"
        );
    }

    #[test]
    fn the_effective_uid_is_found() {
        assert!(effective_uid().is_some());
    }
}
