//! A stand-in for the Discord app in tests: a named pipe server under a name Discord never uses
//! (`\\.\pipe\aero-discord-test-<process>-<n>-0`), answering the way Discord does and writing
//! down every connection and frame it sees. On Unix it is a socket in the temporary folder
//! (`aero-discord-test-<process>-<n>-0`).
//!
//! It serves one client at a time on the first name of its [`Endpoint`], and polls its pipe
//! instead of blocking in a read, so a test can hang up on the client at any moment.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::frame::{self, Frame, Stream, OP_CLOSE, OP_FRAME, OP_HANDSHAKE, OP_PING};
use crate::pipe::{Endpoint, PipeStream};
#[cfg(windows)]
use crate::sys::server;

/// What the mock saw, in order. Frames carry the connection's number (from 1) and their JSON.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Seen {
    /// A client opened the pipe.
    Connected(usize),
    /// A frame came in.
    Frame {
        conn: usize,
        op: u32,
        json: Value,
        at: Instant,
    },
    /// The connection ended (the client closed it, or the mock hung up).
    Closed(usize),
    /// How far the connection's client lets the pipe's server act as it (`Script::check_level`).
    /// Windows only.
    #[cfg_attr(not(windows), allow(dead_code))]
    Level(usize, u32),
}

/// How the mock answers.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Script {
    /// Answer a handshake with `CLOSE` 4000 "Invalid Client ID" and hang up, as Discord does
    /// for an unknown application.
    pub(crate) refuse: bool,
    /// Answer nothing at all.
    pub(crate) silent: bool,
    /// Send a `PING` right after the `READY`.
    pub(crate) ping: bool,
    /// Take the handshake, then hang up on every `SET_ACTIVITY` instead of answering it.
    pub(crate) drop_activity: bool,
    /// Before each answer to a `SET_ACTIVITY`: an event, and an answer to some other command.
    pub(crate) stale_first: bool,
    /// Wait this long before each answer to a `SET_ACTIVITY`.
    pub(crate) answer_delay: Duration,
    /// After the handshake, note the client's impersonation level ([`Seen::Level`]). Windows only.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) check_level: bool,
    /// Wait this long before the `READY`.
    pub(crate) ready_delay: Duration,
    /// Refuse the handshake (as `refuse` does) on the first this many connections.
    pub(crate) refuse_first: usize,
    /// Hold every answer to a `SET_ACTIVITY` until the test calls [`MockDiscord::release`].
    pub(crate) hold_answers: bool,
}

#[derive(Debug, Default)]
struct Shared {
    seen: Mutex<Vec<Seen>>,
    changed: Condvar,
    script: Mutex<Script>,
    hang_up: AtomicBool,
    stop: AtomicBool,
    released: AtomicBool,
}

impl Shared {
    fn note(&self, seen: Seen) {
        self.seen.lock().unwrap().push(seen);
        self.changed.notify_all();
    }
}

/// A running mock Discord.
pub(crate) struct MockDiscord {
    prefix: String,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl MockDiscord {
    /// A pipe prefix no other test (and never Discord) uses.
    #[cfg(windows)]
    pub(crate) fn unique_prefix() -> String {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        format!(
            r"\\.\pipe\aero-discord-test-{}-{}-",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// A socket path prefix no other test (and never Discord) uses, in the temporary folder.
    #[cfg(unix)]
    pub(crate) fn unique_prefix() -> String {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "aero-discord-test-{}-{}-",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        std::env::temp_dir()
            .join(name)
            .to_str()
            .expect("a Unicode temporary folder")
            .to_owned()
    }

    /// A mock under a fresh name.
    pub(crate) fn start(script: Script) -> Self {
        Self::start_at(Self::unique_prefix(), script)
    }

    /// A mock serving `{prefix}0`, ready (its pipe exists) when this returns.
    pub(crate) fn start_at(prefix: String, script: Script) -> Self {
        let shared = Arc::new(Shared::default());
        *shared.script.lock().unwrap() = script;
        let name = format!("{prefix}0");
        let (ready, listening) = mpsc::channel();
        let thread = {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("mock discord".into())
                .spawn(move || serve(&shared, &name, ready))
                .expect("mock thread")
        };
        listening
            .recv_timeout(Duration::from_secs(10))
            .expect("the mock's pipe is up");
        Self {
            prefix,
            shared,
            thread: Some(thread),
        }
    }

    /// The endpoint a presence under test connects to: three names, of which the mock serves the
    /// first.
    pub(crate) fn endpoint(&self) -> Endpoint {
        Endpoint::test(self.prefix.clone(), 3)
    }

    /// Ends the current connection from Discord's side.
    pub(crate) fn hang_up(&self) {
        self.shared.hang_up.store(true, Ordering::SeqCst);
    }

    /// Lets the held answers go (`Script::hold_answers`), this one and every later one.
    pub(crate) fn release(&self) {
        self.shared.released.store(true, Ordering::SeqCst);
    }

    /// Everything seen so far.
    pub(crate) fn seen(&self) -> Vec<Seen> {
        self.shared.seen.lock().unwrap().clone()
    }

    /// Waits up to `timeout` until `done` holds for what was seen, and returns it.
    ///
    /// # Panics
    ///
    /// With `what` and everything seen, when the time runs out.
    pub(crate) fn wait_for(
        &self,
        what: &str,
        timeout: Duration,
        done: impl Fn(&[Seen]) -> bool,
    ) -> Vec<Seen> {
        let deadline = Instant::now() + timeout;
        let mut seen = self.shared.seen.lock().unwrap();
        loop {
            if done(&seen) {
                return seen.clone();
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for {what}: {seen:#?}");
            seen = self.shared.changed.wait_timeout(seen, left).unwrap().0;
        }
    }
}

impl Drop for MockDiscord {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        let Some(thread) = self.thread.take() else {
            return;
        };
        let name = format!("{}0", self.prefix);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !thread.is_finished() && Instant::now() < deadline {
            // A server waiting for its next client wakes up when one comes.
            #[cfg(windows)]
            let _ = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&name);
            #[cfg(unix)]
            let _ = std::os::unix::net::UnixStream::connect(&name);
            std::thread::sleep(Duration::from_millis(5));
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

/// The server: one connection at a time from a listening socket, until stopped. The socket
/// file is gone again when it returns.
#[cfg(unix)]
fn serve(shared: &Shared, name: &str, ready: mpsc::Sender<()>) {
    let _ = std::fs::remove_file(name);
    let listener = std::os::unix::net::UnixListener::bind(name)
        .unwrap_or_else(|error| panic!("mock socket {name}: {error}"));
    let _ = ready.send(());
    let mut number = 0;
    for client in listener.incoming() {
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(client) = client else {
            continue;
        };
        number += 1;
        shared.hang_up.store(false, Ordering::SeqCst);
        shared.note(Seen::Connected(number));
        talk(shared, &mut PipeStream::from_socket(client), number);
        shared.note(Seen::Closed(number));
    }
    drop(listener);
    let _ = std::fs::remove_file(name);
}

/// The server: one pipe instance per client, until stopped.
#[cfg(windows)]
fn serve(shared: &Shared, name: &str, ready: mpsc::Sender<()>) {
    let mut number = 0;
    let mut ready = Some(ready);
    while !shared.stop.load(Ordering::SeqCst) {
        // The first instance must be the first of its name (an earlier mock's last one may still
        // linger until its client lets go); later ones may overlap the one before.
        let pipe = create_soon(name, number == 0);
        if let Some(ready) = ready.take() {
            let _ = ready.send(());
        }
        if server::accept(&pipe).is_err() || shared.stop.load(Ordering::SeqCst) {
            continue;
        }
        number += 1;
        shared.hang_up.store(false, Ordering::SeqCst);
        shared.note(Seen::Connected(number));
        talk(shared, &mut PipeStream::from_file(pipe), number);
        shared.note(Seen::Closed(number));
    }
}

/// A new instance of the pipe, retried for a while.
///
/// # Panics
///
/// When none could be made in 10 seconds.
#[cfg(windows)]
fn create_soon(name: &str, first: bool) -> std::fs::File {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match server::create(name, first) {
            Ok(pipe) => return pipe,
            Err(error) if Instant::now() >= deadline => panic!("mock pipe {name}: {error}"),
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

/// One connection, until the client closes it, the script ends it or the test hangs up.
fn talk(shared: &Shared, stream: &mut PipeStream, conn: usize) {
    loop {
        if shared.stop.load(Ordering::SeqCst) || shared.hang_up.swap(false, Ordering::SeqCst) {
            return;
        }
        match stream.available() {
            Err(_) => return,
            Ok(0) => {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            Ok(_) => {}
        }
        let Ok(Frame { op, body }) =
            frame::read_frame(stream, Instant::now() + Duration::from_secs(5))
        else {
            return;
        };
        let json: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        shared.note(Seen::Frame {
            conn,
            op,
            json: json.clone(),
            at: Instant::now(),
        });
        let script = *shared.script.lock().unwrap();
        if script.silent {
            continue;
        }
        let sent = match op {
            OP_HANDSHAKE if script.refuse || conn <= script.refuse_first => {
                let _ = frame::write_frame(
                    stream,
                    OP_CLOSE,
                    br#"{"code":4000,"message":"Invalid Client ID"}"#,
                );
                return;
            }
            OP_HANDSHAKE => {
                #[cfg(windows)]
                if script.check_level {
                    // Windows answers this only once the server has read from the pipe.
                    let level = server::client_impersonation_level(stream.file())
                        .unwrap_or_else(|error| panic!("the client's level: {error}"));
                    shared.note(Seen::Level(conn, level));
                }
                if !script.ready_delay.is_zero() {
                    std::thread::sleep(script.ready_delay);
                }
                let ready = json!({
                    "cmd": "DISPATCH",
                    "evt": "READY",
                    "nonce": null,
                    "data": {
                        "v": 1,
                        "config": { "environment": "test" },
                        "user": { "id": "1", "username": "mock" },
                    },
                });
                let mut sent = frame::write_frame(stream, OP_FRAME, ready.to_string().as_bytes());
                if script.ping && sent.is_ok() {
                    sent = frame::write_frame(stream, OP_PING, br#"{"ping":7}"#);
                }
                sent
            }
            OP_FRAME if script.drop_activity => return,
            OP_FRAME => answer(shared, stream, &json, script),
            OP_CLOSE => return,
            _ => Ok(()),
        };
        if sent.is_err() {
            return;
        }
    }
}

/// Answers the command `json` as Discord does, after what the script puts first.
fn answer(
    shared: &Shared,
    stream: &mut PipeStream,
    json: &Value,
    script: Script,
) -> std::io::Result<()> {
    while script.hold_answers && !shared.released.load(Ordering::SeqCst) {
        if shared.stop.load(Ordering::SeqCst) {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    if script.stale_first {
        let event = json!({ "cmd": "DISPATCH", "evt": "ACTIVITY_JOIN", "nonce": null, "data": {} });
        let other = json!({ "cmd": "SET_ACTIVITY", "evt": null, "nonce": "stale", "data": null });
        frame::write_frame(stream, OP_FRAME, event.to_string().as_bytes())?;
        frame::write_frame(stream, OP_FRAME, other.to_string().as_bytes())?;
    }
    if !script.answer_delay.is_zero() {
        std::thread::sleep(script.answer_delay);
    }
    let answer = json!({
        "cmd": json["cmd"],
        "evt": null,
        "nonce": json["nonce"],
        "data": json["args"].get("activity").cloned().unwrap_or(Value::Null),
    });
    frame::write_frame(stream, OP_FRAME, answer.to_string().as_bytes())
}
