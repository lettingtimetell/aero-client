//! The presence's thread: finds Discord, keeps its activity in step with the newest status the
//! game sent, takes it down when the switch goes off, and clears it on the way out.
//!
//! One thread serves a whole run: switching the presence off ([`Command::Hide`]) clears the
//! activity and closes the pipe, and the thread then sleeps until the switch comes back on, so two
//! threads never talk to Discord at once and Discord's update limit holds across switches.
//!
//! * **Discord not running:** one try every [`Timing::retry`] (a failed open of a pipe name, which
//!   costs next to nothing), and no log line. When Discord starts, the next try connects.
//! * **Connected:** a status Discord does not show yet is sent (the newest one only), within
//!   Discord's limit of 5 updates per 20 seconds; nothing is sent while the status stays the
//!   same. Every [`Timing::poll`] the pipe is checked: a `PING` is answered, and a closed pipe
//!   (Discord quit or restarted) starts the search again, after which the status is sent anew.
//! * **Refused or broken** (an unknown application id, a Discord that stopped answering, a server
//!   that takes the handshake but drops every update): the next try waits twice as long each
//!   time, up to [`Timing::backoff_max`], until Discord answers an update again. The log gets the
//!   first failure of such a run of failures; the rest go to the debug level.
//! * **Hidden** (the switch off): no connection, no timer; the thread waits for a command.
//! * **Stop** (the game closing): the activity is cleared and the pipe closed. Discord also clears
//!   a closed connection's activity itself, so a game that dies leaves none.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, Instant};

use crate::activity::{self, Answer, Look, Status};
use crate::frame::{self, Frame, Stream, OP_CLOSE, OP_FRAME, OP_HANDSHAKE, OP_PING, OP_PONG};
use crate::pipe::{self, Endpoint, PipeStream};

/// What the game asks of the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Show this status (replaces any status not sent yet), connecting to Discord if need be.
    Show(Status),
    /// Clear the activity and close the pipe, then wait for the next [`Command::Show`].
    Hide,
    /// Clear the activity, close the pipe and end the thread.
    Stop,
}

/// The worker's clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Timing {
    /// The wait before the next try while no Discord pipe opens.
    pub(crate) retry: Duration,
    /// The longest wait after refused or broken connections ([`Timing::retry`] doubled each time).
    pub(crate) backoff_max: Duration,
    /// How often a connected pipe is checked for a ping or a close.
    pub(crate) poll: Duration,
    /// The longest wait for Discord's answer to the handshake or a command.
    pub(crate) reply: Duration,
    /// The longest wait for the answer to a clear.
    pub(crate) clear_reply: Duration,
    /// At most this many updates (clears included)...
    pub(crate) burst: usize,
    /// ...in any window of this long.
    pub(crate) window: Duration,
}

impl Timing {
    /// The game's timing. 5 updates per 20 seconds is the limit Discord gives for activities.
    pub(crate) const DISCORD: Timing = Timing {
        retry: Duration::from_secs(5),
        backoff_max: Duration::from_secs(60),
        poll: Duration::from_secs(2),
        reply: Duration::from_secs(5),
        clear_reply: Duration::from_millis(500),
        burst: 5,
        window: Duration::from_secs(20),
    };
}

/// An application id that makes the thread panic at once, for the test of its containment.
#[cfg(test)]
pub(crate) const PANIC_FOR_TEST: &str = "panic-for-test";

/// An application id whose thread counts its passes in [`PASSES_FOR_TEST`], for the test that a
/// hidden thread has no timer.
#[cfg(test)]
pub(crate) const COUNT_PASSES_FOR_TEST: &str = "count-passes-for-test";

/// The passes of threads whose application id is [`COUNT_PASSES_FOR_TEST`].
#[cfg(test)]
pub(crate) static PASSES_FOR_TEST: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Why a connection could not be used.
#[derive(Debug)]
enum Failure {
    /// No pipe opened: Discord is not running.
    Absent,
    /// Discord refused, went quiet or broke the protocol.
    Broken(String),
}

/// The thread's state.
pub(crate) struct Worker {
    endpoint: Endpoint,
    look: Look,
    timing: Timing,
    pid: u32,
    commands: Receiver<Command>,
    /// Dropped when the thread ends, which is what [`crate::Presence::stop`] waits for.
    _finished: Sender<()>,
    /// The newest status the game asked for; `None` while hidden.
    want: Option<Status>,
    conn: Option<PipeStream>,
    /// What Discord shows for this connection (`None`: nothing yet).
    shown: Option<Status>,
    next_connect: Instant,
    next_poll: Instant,
    /// Refused or broken connections since Discord last answered an update.
    failures: u32,
    /// When the latest updates went out (at most [`Timing::burst`] of them).
    sent: VecDeque<Instant>,
    nonce: u64,
    /// A stop came while the thread was busy (connecting): the run ends after this pass.
    stopping: bool,
}

impl Worker {
    pub(crate) fn new(
        look: Look,
        endpoint: Endpoint,
        timing: Timing,
        status: Status,
        commands: Receiver<Command>,
        finished: Sender<()>,
    ) -> Self {
        let now = Instant::now();
        Self {
            endpoint,
            look,
            timing,
            pid: std::process::id(),
            commands,
            _finished: finished,
            want: Some(status),
            conn: None,
            shown: None,
            next_connect: now,
            next_poll: now,
            failures: 0,
            sent: VecDeque::new(),
            nonce: 0,
            stopping: false,
        }
    }

    /// The thread: until a stop (or the game's end of the channel going away).
    pub(crate) fn run(mut self) {
        #[cfg(test)]
        fail_if_asked(&self.look);
        loop {
            #[cfg(test)]
            count_pass(&self.look);
            self.step();
            if self.stopping {
                break;
            }
            let first = match self.wait(Instant::now()) {
                Some(wait) => match self.commands.recv_timeout(wait) {
                    Ok(command) => command,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                // Hidden, with no connection: nothing to do until the game says something.
                None => match self.commands.recv() {
                    Ok(command) => command,
                    Err(_) => break,
                },
            };
            if !self.take(first) {
                break;
            }
        }
        self.hide();
    }

    /// Applies `first` and every command already queued behind it (the newest status wins).
    /// `false` on a stop.
    fn take(&mut self, first: Command) -> bool {
        self.apply(first) && self.drain()
    }

    /// Applies every command already queued (the newest status wins). `false` on a stop.
    fn drain(&mut self) -> bool {
        loop {
            match self.commands.try_recv() {
                Ok(command) => {
                    if !self.apply(command) {
                        return false;
                    }
                }
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return false,
            }
        }
    }

    /// Applies one command. `false` on a stop.
    fn apply(&mut self, command: Command) -> bool {
        match command {
            Command::Show(status) => self.want = Some(status),
            Command::Hide => self.want = None,
            Command::Stop => return false,
        }
        true
    }

    /// One pass: take the activity down while hidden; otherwise connect when due, send a status
    /// Discord does not show yet, and check the pipe.
    fn step(&mut self) {
        if self.want.is_none() {
            self.hide();
            return;
        }
        if self.conn.is_none() {
            let now = Instant::now();
            if now < self.next_connect {
                return;
            }
            match self.connect() {
                Ok(stream) => {
                    tracing::info!("Discord Rich Presence: connected");
                    self.conn = Some(stream);
                    self.shown = None;
                    self.next_poll = Instant::now() + self.timing.poll;
                    // What the game said while the handshake took its time comes first: after a
                    // switch-off nothing is sent, and a stop ends the thread without an update.
                    if !self.drain() {
                        self.stopping = true;
                        return;
                    }
                }
                Err(Failure::Absent) => {
                    self.next_connect = now + self.timing.retry;
                    return;
                }
                Err(Failure::Broken(why)) => {
                    self.lost(&why);
                    return;
                }
            }
        }
        let Some(want) = self.want else {
            self.hide();
            return;
        };
        if self.shown != Some(want) && self.update_due().is_none_or(|due| Instant::now() >= due) {
            let sent_at = Instant::now();
            match self.request(Some(want), self.timing.reply) {
                Ok(()) => {
                    self.shown = Some(want);
                    self.record(sent_at);
                    // Discord took an update: the next failure starts the waits from the shortest.
                    self.failures = 0;
                }
                Err(why) => {
                    self.lost(&why);
                    return;
                }
            }
        }
        if Instant::now() >= self.next_poll {
            if let Err(why) = self.poll() {
                self.lost(&why);
                return;
            }
            self.next_poll = Instant::now() + self.timing.poll;
        }
    }

    /// How long the thread may sleep before the next thing it has to do; `None` while hidden
    /// (until a command comes).
    fn wait(&self, now: Instant) -> Option<Duration> {
        // Hidden: no timer at all.
        self.want?;
        let due = if self.conn.is_none() {
            self.next_connect
        } else if self.shown != self.want {
            self.update_due().unwrap_or(now).min(self.next_poll)
        } else {
            self.next_poll
        };
        Some(due.saturating_duration_since(now))
    }

    /// When the next update may go out, `None` when it may go now: the window holds
    /// [`Timing::burst`] updates already, and the oldest must leave it first.
    fn update_due(&self) -> Option<Instant> {
        if self.sent.len() < self.timing.burst {
            return None;
        }
        self.sent.front().map(|oldest| *oldest + self.timing.window)
    }

    /// Counts an update (or a clear) that went out at `at` in the window.
    fn record(&mut self, at: Instant) {
        self.sent.push_back(at);
        while self.sent.len() > self.timing.burst {
            self.sent.pop_front();
        }
    }

    /// The connection is gone or useless: drop it and try again later, later each time.
    fn lost(&mut self, why: &str) {
        self.conn = None;
        self.shown = None;
        self.failures = self.failures.saturating_add(1);
        let doubled = self
            .timing
            .retry
            .saturating_mul(1_u32 << self.failures.saturating_sub(1).min(16));
        self.next_connect = Instant::now() + doubled.min(self.timing.backoff_max);
        if self.failures == 1 {
            tracing::info!("Discord Rich Presence: no connection ({why}); will try again");
        } else {
            tracing::debug!("Discord Rich Presence: no connection ({why}); will try again");
        }
    }

    /// Takes the activity down and lets the pipe go: a clear for what this connection shows
    /// (counted in the update window, never held back by it), then the close.
    fn hide(&mut self) {
        if self.conn.is_some() && self.shown.is_some() {
            let sent_at = Instant::now();
            // Whatever the answer, the pipe closes next, and Discord clears the activity of a
            // closed connection anyway.
            if self.request(None, self.timing.clear_reply).is_ok() {
                self.record(sent_at);
            }
        }
        self.shown = None;
        if self.conn.take().is_some() {
            tracing::info!("Discord Rich Presence: cleared and closed");
        }
    }

    /// Opens a Discord pipe and shakes hands: the handshake, then Discord's READY.
    fn connect(&self) -> Result<PipeStream, Failure> {
        let mut stream = pipe::connect(&self.endpoint).map_err(|_| Failure::Absent)?;
        let broken = |error: std::io::Error| Failure::Broken(error.to_string());
        frame::write_frame(
            &mut stream,
            OP_HANDSHAKE,
            &activity::handshake(&self.look.app_id),
        )
        .map_err(broken)?;
        let deadline = Instant::now() + self.timing.reply;
        loop {
            let Frame { op, body } = frame::read_frame(&mut stream, deadline).map_err(broken)?;
            match op {
                OP_FRAME => match Answer::read(&body).event.as_deref() {
                    Some("READY") => return Ok(stream),
                    Some("ERROR") => {
                        return Err(Failure::Broken(format!(
                            "Discord refused the handshake, {}",
                            activity::refusal(&body)
                        )))
                    }
                    _ => {}
                },
                OP_PING => frame::write_frame(&mut stream, OP_PONG, &body).map_err(broken)?,
                OP_PONG => {}
                OP_CLOSE => {
                    return Err(Failure::Broken(format!(
                        "Discord closed the connection, {}",
                        activity::refusal(&body)
                    )))
                }
                other => return Err(Failure::Broken(format!("op {other} during the handshake"))),
            }
        }
    }

    /// Sends `SET_ACTIVITY` (`None` clears) and waits up to `wait` for its answer: the frame with
    /// the command's nonce (events and answers to other commands are passed over). An answer that
    /// refuses the activity is logged and taken as done: sending it again would be refused again.
    fn request(&mut self, status: Option<Status>, wait: Duration) -> Result<(), String> {
        let Some(stream) = self.conn.as_mut() else {
            return Err("not connected".to_owned());
        };
        self.nonce += 1;
        let nonce = self.nonce.to_string();
        let body = activity::set_activity(self.pid, &nonce, &self.look, status);
        frame::write_frame(stream, OP_FRAME, &body).map_err(|error| error.to_string())?;
        let deadline = Instant::now() + wait;
        loop {
            let Frame { op, body } =
                frame::read_frame(stream, deadline).map_err(|error| error.to_string())?;
            match op {
                OP_FRAME => {
                    let answer = Answer::read(&body);
                    if answer.nonce.as_deref() == Some(nonce.as_str()) {
                        if answer.event.as_deref() == Some("ERROR") {
                            tracing::warn!(
                                "Discord Rich Presence: Discord refused the activity, {}",
                                activity::refusal(&body)
                            );
                        }
                        return Ok(());
                    }
                }
                OP_PING => {
                    frame::write_frame(stream, OP_PONG, &body)
                        .map_err(|error| error.to_string())?;
                }
                OP_PONG => {}
                OP_CLOSE => {
                    return Err(format!(
                        "Discord closed the connection, {}",
                        activity::refusal(&body)
                    ))
                }
                other => return Err(format!("op {other}")),
            }
        }
    }

    /// Reads whatever Discord sent unasked: a `PING` is answered, a `CLOSE` or a broken pipe is
    /// an error, anything else (an event, a late answer) is dropped.
    fn poll(&mut self) -> Result<(), String> {
        let reply = self.timing.reply;
        let Some(stream) = self.conn.as_mut() else {
            return Ok(());
        };
        loop {
            if stream.available().map_err(|error| error.to_string())? == 0 {
                return Ok(());
            }
            let Frame { op, body } = frame::read_frame(stream, Instant::now() + reply)
                .map_err(|error| error.to_string())?;
            match op {
                OP_PING => {
                    frame::write_frame(stream, OP_PONG, &body)
                        .map_err(|error| error.to_string())?;
                }
                OP_CLOSE => {
                    return Err(format!(
                        "Discord closed the connection, {}",
                        activity::refusal(&body)
                    ))
                }
                OP_FRAME | OP_PONG => {}
                other => return Err(format!("op {other}")),
            }
        }
    }
}

/// Panics when `look` names [`PANIC_FOR_TEST`].
#[cfg(test)]
fn fail_if_asked(look: &Look) {
    assert!(
        look.app_id != PANIC_FOR_TEST,
        "a test asked the presence's thread to fail"
    );
}

/// Counts a pass of the run loop when `look` names [`COUNT_PASSES_FOR_TEST`].
#[cfg(test)]
fn count_pass(look: &Look) {
    if look.app_id == COUNT_PASSES_FOR_TEST {
        PASSES_FOR_TEST.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}
