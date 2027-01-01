//! The console writer behind [`init_tracing`](crate::init_tracing): formatted log lines are
//! handed to a background thread instead of being written to stdout on the thread that logged
//! them.
//!
//! `tracing_subscriber::fmt`'s default writer is `io::stdout()`, line-buffered, so every event
//! the filter lets through costs a synchronous `write` on the game thread. On Windows the client
//! is a console-subsystem binary, so that write is a `WriteConsoleW` round trip to the console
//! host; behind a launcher that captures stdout it is a pipe that blocks once the reader falls
//! behind. Several `warn!` sites fire once per packet or per sound (an unknown sound event from a
//! server-side resource pack, a rejected attribute modifier, a failing packet handler), which is
//! exactly when the frame can least afford it.
//!
//! What stays the same: the formatted bytes (the `fmt` layer still formats the event, with the
//! same ANSI setting, on the logging thread), their order (one FIFO channel, one consumer), and
//! the stream (stdout). What changes: the write happens on `mc-log-writer`, consecutive lines are
//! coalesced into one write, and a full channel drops lines rather than stalling the game — the
//! number dropped is reported in-band once the console catches up. [`flush`] drains the queue;
//! `mc-client`'s `main` calls it before printing a crash report and before exiting.
//!
//! A process whose standard output is a file it opened itself (the packaged start's
//! `latest-launch.log`) gives the writer its own handle to that file ([`write_to_file`]), and
//! the lines go there rather than through standard output. Standard output is one process-wide
//! setting that any library in the process can close or point elsewhere: a DLL whose C runtime
//! starts after the file became standard output takes it for its own `stdout`, and closing or
//! reopening that closes the file's handle. Rust's standard library treats a write to a closed
//! standard handle as a success, so a writer that went through standard output would lose every
//! line from then on without a trace. [`stats`] counts what was written, for a summary at exit.
//!
//! One deliberate change to the bytes: the current user's home folder (`C:\Users\<account>` on
//! Windows) is written as `%USERPROFILE%` (`~` elsewhere). These lines are meant to be shared:
//! the zip's launcher saves them as `latest-launch.log` and asks players to send it, and a shared
//! log should not name the Windows account. The worker does
//! the replacing, so the game thread never pays for it; [`redact_home`] gives a crash report the
//! same treatment.
//!
//! Std-only on purpose: `tracing-appender` would do the same job but adds a crate (and its
//! `time`/`crossbeam` dependencies) for ~100 lines of channel plumbing.

use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tracing_subscriber::fmt::MakeWriter;

/// Lines that may wait for the console before new ones are dropped. A formatted line is roughly
/// 100–200 bytes, so a full queue is about a megabyte.
const CAPACITY: usize = 8192;

/// Upper bound for one coalesced `write`; keeps a backlog from turning into one huge allocation.
const BATCH_BYTES: usize = 64 * 1024;

/// How large the log file may grow ([`write_to_file`]). Normal play logs a line now and then, and
/// nobody reads or sends a log this large.
const FILE_LIMIT_BYTES: u64 = 256 * 1024 * 1024;

enum Message {
    Line(Vec<u8>),
    /// Answered once every line queued before it has been written.
    Flush(SyncSender<()>),
}

/// The installed writer's queue, kept so [`flush`] can reach it.
static QUEUE: OnceLock<SyncSender<Message>> = OnceLock::new();
/// What the installed writer has done ([`stats`]).
static COUNTERS: Counters = Counters::new();
/// The file lines go to instead of standard output ([`write_to_file`]).
static FILE: OnceLock<File> = OnceLock::new();
/// The current user's home folder, read from the environment once (see the module docs).
static HOME: OnceLock<Option<HomeRedaction>> = OnceLock::new();

/// The writer's counts. One set for the installed writer; tests give the worker their own.
#[derive(Debug)]
struct Counters {
    /// Lines handed to the writer: queued, dropped, or written at once.
    logged: AtomicU64,
    /// Lines dropped because the queue was full; reported in-band by the worker.
    dropped: AtomicU64,
    /// Lines written without an error.
    written: AtomicU64,
    /// Bytes written without an error.
    written_bytes: AtomicU64,
    /// Lines whose write failed.
    failed: AtomicU64,
    /// Lines left out because the file had reached its size limit.
    over_limit: AtomicU64,
    /// The first failed write's error.
    first_error: OnceLock<String>,
}

impl Counters {
    const fn new() -> Self {
        Self {
            logged: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            written: AtomicU64::new(0),
            written_bytes: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            over_limit: AtomicU64::new(0),
            first_error: OnceLock::new(),
        }
    }

    /// Count `lines` lines, `bytes` long as written, by how their write went.
    fn record(&self, lines: u64, bytes: usize, result: &io::Result<()>) {
        match result {
            Ok(()) => {
                self.written.fetch_add(lines, Ordering::Relaxed);
                self.written_bytes
                    .fetch_add(u64::try_from(bytes).unwrap_or(u64::MAX), Ordering::Relaxed);
            }
            Err(error) => {
                self.failed.fetch_add(lines, Ordering::Relaxed);
                let _ = self.first_error.set(error.to_string());
            }
        }
    }

    fn stats(&self) -> Stats {
        Stats {
            logged: self.logged.load(Ordering::Relaxed),
            written: self.written.load(Ordering::Relaxed),
            written_bytes: self.written_bytes.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            over_limit: self.over_limit.load(Ordering::Relaxed),
            first_error: self.first_error.get().cloned(),
            to_file: FILE.get().is_some(),
        }
    }
}

/// What the log writer has done since the process started ([`stats`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    /// Lines handed to the writer.
    pub logged: u64,
    /// Lines written without an error.
    pub written: u64,
    /// Bytes written without an error: the lines as written (sign-in tokens and the home
    /// folder replaced) and the writer's own notices.
    pub written_bytes: u64,
    /// Lines dropped because the queue was full.
    pub dropped: u64,
    /// Lines whose write failed.
    pub failed: u64,
    /// Lines left out because the file had reached its size limit.
    pub over_limit: u64,
    /// The first failed write's error.
    pub first_error: Option<String>,
    /// Whether the lines go to the file given to [`write_to_file`] (else to standard output).
    pub to_file: bool,
}

impl Stats {
    /// Lines handed to the writer and not yet written, failed, dropped or left out: still queued,
    /// or in a write that has not returned.
    #[must_use]
    pub fn waiting(&self) -> u64 {
        self.logged.saturating_sub(
            self.written
                .saturating_add(self.failed)
                .saturating_add(self.dropped)
                .saturating_add(self.over_limit),
        )
    }
}

/// What the log writer has done since the process started: for a summary at exit, after
/// [`flush`].
#[must_use]
pub fn stats() -> Stats {
    COUNTERS.stats()
}

/// Write log lines to `file` from now on instead of standard output: for a process whose
/// standard output is a file it opened itself. Give the writer its own handle to that file
/// (`File::try_clone`), so code that closes or replaces the process's standard output cannot
/// silence the log (see the module docs). Lines already queued go to the file too. The file ends
/// at 256 MiB; the lines after that are only counted ([`Stats::over_limit`]).
///
/// Only the first call counts; it returns whether this one did.
pub fn write_to_file(file: File) -> bool {
    FILE.set(file).is_ok()
}

/// Where the lines go: the file given to [`write_to_file`], else standard output.
struct Output;

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match FILE.get() {
            Some(mut file) => file.write(buf),
            None => io::stdout().write(buf),
        }
    }

    /// One call to standard output's own `write_all`, which holds its lock for the whole batch.
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        match FILE.get() {
            Some(mut file) => file.write_all(buf),
            None => io::stdout().write_all(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match FILE.get() {
            Some(mut file) => file.flush(),
            None => io::stdout().flush(),
        }
    }
}

fn home() -> Option<&'static HomeRedaction> {
    HOME.get_or_init(HomeRedaction::from_env).as_ref()
}

/// `text` with the current user's home folder written as `%USERPROFILE%` (`~` off Windows), as
/// the log writer writes it: for text meant to be shared that does not pass through the writer,
/// such as a crash report.
#[must_use]
pub fn redact_home(text: &str) -> Cow<'_, str> {
    match home().and_then(|home| home.apply(text.as_bytes())) {
        // Whole folder names are swapped for ASCII, so the text stays valid UTF-8.
        Some(bytes) => Cow::Owned(
            String::from_utf8(bytes)
                .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()),
        ),
        None => Cow::Borrowed(text),
    }
}

/// `text` as it may be shared: every registered secret (a sign-in token, see
/// [`crate::secrets`]) replaced, then the home folder written as [`redact_home`] writes it. What
/// a crash report goes through, and the same treatment the log writer gives every line.
#[must_use]
pub fn redact_for_sharing(text: &str) -> Cow<'_, str> {
    match crate::secrets::scrub(text) {
        Cow::Borrowed(text) => redact_home(text),
        Cow::Owned(scrubbed) => Cow::Owned(redact_home(&scrubbed).into_owned()),
    }
}

/// The current user's home folder as it can appear in a log line, and what replaces it.
#[derive(Debug)]
struct HomeRedaction {
    /// The folder as written, with every `\` doubled (a path printed with `{:?}`), and with `/`.
    forms: Vec<Vec<u8>>,
    replacement: &'static [u8],
}

impl HomeRedaction {
    /// `USERPROFILE` (Windows), else `HOME`.
    fn from_env() -> Option<Self> {
        if let Some(home) = std::env::var_os("USERPROFILE").filter(|home| !home.is_empty()) {
            return Self::new(&home.to_string_lossy(), "%USERPROFILE%");
        }
        let home = std::env::var_os("HOME").filter(|home| !home.is_empty())?;
        Self::new(&home.to_string_lossy(), "~")
    }

    /// `None` for something too short to be a home folder (a drive root, `/`): redacting that
    /// would mangle every path in the log.
    fn new(home: &str, replacement: &'static str) -> Option<Self> {
        let home = home.trim_end_matches(['\\', '/']);
        let named = home
            .split(['\\', '/'])
            .filter(|part| !part.is_empty() && !part.ends_with(':'))
            .count();
        if named < 2 {
            return None;
        }
        let mut forms: Vec<Vec<u8>> = vec![home.as_bytes().to_vec()];
        for form in [home.replace('\\', "\\\\"), home.replace('\\', "/")] {
            if !forms
                .iter()
                .any(|known| known.eq_ignore_ascii_case(form.as_bytes()))
            {
                forms.push(form.into_bytes());
            }
        }
        Some(Self {
            forms,
            replacement: replacement.as_bytes(),
        })
    }

    /// `text` with every form of the folder replaced, or `None` (no allocation) when it holds
    /// none. ASCII case is ignored; a match must end where the folder's name ends.
    fn apply(&self, text: &[u8]) -> Option<Vec<u8>> {
        let mut current: Cow<'_, [u8]> = Cow::Borrowed(text);
        let mut changed = false;
        for form in &self.forms {
            if let Some(replaced) = replace_form(&current, form, self.replacement) {
                current = Cow::Owned(replaced);
                changed = true;
            }
        }
        changed.then(|| current.into_owned())
    }
}

/// Replace each case-insensitive occurrence of `form` that is not followed by a character that
/// would continue the folder's name (`C:\Users\abc` must not match inside `C:\Users\abcd`).
fn replace_form(text: &[u8], form: &[u8], replacement: &[u8]) -> Option<Vec<u8>> {
    if form.is_empty() || text.len() < form.len() {
        return None;
    }
    let mut out: Option<Vec<u8>> = None;
    let (mut copied, mut at) = (0, 0);
    while at + form.len() <= text.len() {
        let end = at + form.len();
        let continues = text.get(end).is_some_and(|&next| {
            next.is_ascii_alphanumeric() || matches!(next, b'_' | b'-' | 0x80..)
        });
        if !continues && text[at..end].eq_ignore_ascii_case(form) {
            let buffer = out.get_or_insert_with(|| Vec::with_capacity(text.len()));
            buffer.extend_from_slice(&text[copied..at]);
            buffer.extend_from_slice(replacement);
            copied = end;
            at = end;
        } else {
            at += 1;
        }
    }
    let mut buffer = out?;
    buffer.extend_from_slice(&text[copied..]);
    Some(buffer)
}

/// A [`MakeWriter`] that queues each formatted event for the `mc-log-writer` thread.
///
/// If that thread cannot be spawned the writer degrades to the old synchronous stdout write, so
/// logging never silently disappears.
#[derive(Debug, Clone)]
pub struct NonBlockingStdout {
    queue: Option<SyncSender<Message>>,
}

impl NonBlockingStdout {
    /// Spawn the writer thread (once per process) and return a writer feeding it.
    #[must_use]
    pub fn install() -> Self {
        if let Some(queue) = QUEUE.get() {
            return Self {
                queue: Some(queue.clone()),
            };
        }
        let (queue, receiver) = mpsc::sync_channel(CAPACITY);
        let spawned = std::thread::Builder::new()
            .name("mc-log-writer".to_owned())
            .spawn(move || run(&receiver, &mut Output, &COUNTERS, home(), &size_limit));
        match spawned {
            Ok(_) => {
                let queue = QUEUE.get_or_init(|| queue).clone();
                Self { queue: Some(queue) }
            }
            Err(_) => Self { queue: None },
        }
    }
}

impl<'a> MakeWriter<'a> for NonBlockingStdout {
    type Writer = EventWriter<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        EventWriter { owner: self }
    }
}

/// One event's writer. `fmt` formats the whole event first and then calls `write_all` once, so
/// each `write` here is one complete line.
#[derive(Debug)]
pub struct EventWriter<'a> {
    owner: &'a NonBlockingStdout,
}

impl Write for EventWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let Some(queue) = &self.owner.queue else {
            return write_now(buf);
        };
        match queue.try_send(Message::Line(buf.to_vec())) {
            Ok(()) => {
                COUNTERS.logged.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Full(_)) => {
                COUNTERS.logged.fetch_add(1, Ordering::Relaxed);
                COUNTERS.dropped.fetch_add(1, Ordering::Relaxed);
            }
            // The worker is gone (it only exits when every sender is dropped, which the
            // process-wide subscriber never does); keep the line rather than lose it.
            Err(TrySendError::Disconnected(_)) => return write_now(buf),
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The synchronous fallback when the worker is not running: the bytes the worker would write.
fn write_now(buf: &[u8]) -> io::Result<usize> {
    if buf.is_empty() {
        return Ok(0);
    }
    // Registered secrets first, then the home folder, as the worker does.
    let scrubbed = crate::secrets::scrub_bytes(buf);
    let text = scrubbed.as_deref().unwrap_or(buf);
    let redacted = home().and_then(|home| home.apply(text));
    let bytes = redacted.as_deref().unwrap_or(text);
    COUNTERS.logged.fetch_add(1, Ordering::Relaxed);
    let result = Output.write_all(bytes);
    COUNTERS.record(1, bytes.len(), &result);
    result.map(|()| buf.len())
}

/// How many bytes the current output takes: a console or a pipe any number, the file its limit.
fn size_limit() -> u64 {
    if FILE.get().is_some() {
        FILE_LIMIT_BYTES
    } else {
        u64::MAX
    }
}

/// The worker: write queued lines in order, coalescing whatever is already waiting.
/// `counters` are the counts the writers and the worker keep (a parameter so tests can isolate
/// them), `home` the folder written as its stand-in (see the module docs), and `limit` how many
/// bytes the output takes before the log ends with a notice.
fn run(
    receiver: &Receiver<Message>,
    out: &mut dyn Write,
    counters: &Counters,
    home: Option<&HomeRedaction>,
    limit: &dyn Fn() -> u64,
) {
    let mut batch: Vec<u8> = Vec::with_capacity(BATCH_BYTES);
    let mut acks: Vec<SyncSender<()>> = Vec::new();
    let mut reported = 0u64;
    let mut ended = false;
    while let Ok(first) = receiver.recv() {
        let mut next = Some(first);
        let mut lines = 0u64;
        while let Some(message) = next.take() {
            match message {
                Message::Line(line) => {
                    batch.extend_from_slice(&line);
                    lines += 1;
                }
                Message::Flush(ack) => acks.push(ack),
            }
            if batch.len() < BATCH_BYTES {
                next = receiver.try_recv().ok();
            }
        }
        if ended {
            counters.over_limit.fetch_add(lines, Ordering::Relaxed);
            batch.clear();
            for ack in acks.drain(..) {
                let _ = ack.send(());
            }
            continue;
        }
        let dropped = counters.dropped.load(Ordering::Relaxed);
        if dropped != reported {
            let _ = writeln!(
                batch,
                "mc-rs: {} log line(s) dropped because the console could not keep up",
                dropped - reported
            );
            reported = dropped;
        }
        if !batch.is_empty() {
            // A registered secret (a sign-in token) never reaches the console,
            // whatever line it was logged in. Scrubbed here, off the logging thread.
            if let Some(scrubbed) = crate::secrets::scrub_bytes(&batch) {
                batch.clear();
                batch.extend_from_slice(&scrubbed);
            }
            if let Some(redacted) = home.and_then(|home| home.apply(&batch)) {
                batch.clear();
                batch.extend_from_slice(&redacted);
            }
            let size = counters.written_bytes.load(Ordering::Relaxed);
            if size.saturating_add(batch.len() as u64) >= limit() {
                ended = true;
                batch.extend_from_slice(
                    b"mc-rs: the log has reached its size limit and ends here\n",
                );
            }
            // A failed write is only counted ([`stats`]), as `fmt` ignores errors for its
            // default stdout writer: there is nowhere better to report a broken console.
            let result = out.write_all(&batch).and_then(|()| out.flush());
            counters.record(lines, batch.len(), &result);
            batch.clear();
        }
        for ack in acks.drain(..) {
            let _ = ack.send(());
        }
    }
}

/// Block until every line logged before this call has been written, or `timeout` elapses.
///
/// A no-op when the background writer is not installed (tests, or a failed spawn).
pub fn flush(timeout: Duration) {
    let Some(queue) = QUEUE.get() else {
        return;
    };
    let deadline = Instant::now() + timeout;
    let (ack, done) = mpsc::sync_channel(1);
    let mut message = Message::Flush(ack);
    loop {
        match queue.try_send(message) {
            Ok(()) => break,
            Err(TrySendError::Full(returned)) => {
                if Instant::now() >= deadline {
                    return;
                }
                message = returned;
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(TrySendError::Disconnected(_)) => return,
        }
    }
    let _ = done.recv_timeout(deadline.saturating_duration_since(Instant::now()));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines come out in order, coalesced, and a flush is answered only after the lines queued
    /// before it were written.
    #[test]
    fn worker_writes_in_order_and_acknowledges_flush_after_prior_lines() {
        let (queue, receiver) = mpsc::sync_channel(16);
        for i in 0..5 {
            queue
                .send(Message::Line(format!("line {i}\n").into_bytes()))
                .unwrap();
        }
        let (ack, done) = mpsc::sync_channel(1);
        queue.send(Message::Flush(ack)).unwrap();
        queue.send(Message::Line(b"after\n".to_vec())).unwrap();
        drop(queue);

        let mut out: Vec<u8> = Vec::new();
        run(&receiver, &mut out, &Counters::new(), None, &|| u64::MAX);
        done.try_recv().expect("flush acknowledged");
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "line 0\nline 1\nline 2\nline 3\nline 4\nafter\n"
        );
    }

    /// Written lines and their bytes are counted as written; nothing is left waiting.
    #[test]
    fn the_worker_counts_what_it_wrote() {
        let counters = Counters::new();
        let (queue, receiver) = mpsc::sync_channel(8);
        for line in ["one\n", "two\n", "three\n"] {
            counters.logged.fetch_add(1, Ordering::Relaxed);
            queue.send(Message::Line(line.as_bytes().to_vec())).unwrap();
        }
        drop(queue);
        let mut out: Vec<u8> = Vec::new();
        run(&receiver, &mut out, &counters, None, &|| u64::MAX);
        let stats = counters.stats();
        assert_eq!((stats.logged, stats.written, stats.failed), (3, 3, 0));
        assert_eq!(stats.written_bytes, 14);
        assert_eq!((stats.waiting(), stats.first_error), (0, None));
    }

    /// An output that refuses every write: the lines are counted as failed with the first
    /// error, never as written.
    #[test]
    fn a_failing_output_is_counted_with_its_first_error() {
        struct Refuses;
        impl Write for Refuses {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("the output is gone"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let counters = Counters::new();
        let (queue, receiver) = mpsc::sync_channel(8);
        for line in ["one\n", "two\n"] {
            counters.logged.fetch_add(1, Ordering::Relaxed);
            queue.send(Message::Line(line.as_bytes().to_vec())).unwrap();
        }
        drop(queue);
        run(&receiver, &mut Refuses, &counters, None, &|| u64::MAX);
        let stats = counters.stats();
        assert_eq!(
            (stats.written, stats.written_bytes, stats.failed),
            (0, 0, 2)
        );
        assert_eq!(stats.first_error.as_deref(), Some("the output is gone"));
        assert_eq!(stats.waiting(), 0);
    }

    /// The log ends with a notice once its size limit is reached, however many lines still come;
    /// those are counted, and a flush is still answered.
    #[test]
    fn the_log_ends_at_its_size_limit() {
        const LINES: u64 = 40_000;
        const LIMIT: u64 = 300_000;
        let line = [b'x'; 99];
        let counters = Counters::new();
        let (queue, receiver) = mpsc::sync_channel(64);
        let mut out: Vec<u8> = Vec::new();
        let flushed = std::thread::scope(|scope| {
            let sender = scope.spawn(|| {
                for _ in 0..LINES {
                    counters.logged.fetch_add(1, Ordering::Relaxed);
                    let line = [&line[..], b"\n"].concat();
                    queue.send(Message::Line(line)).unwrap();
                }
                let (ack, done) = mpsc::sync_channel(1);
                queue.send(Message::Flush(ack)).unwrap();
                drop(queue);
                done.recv_timeout(Duration::from_secs(20)).is_ok()
            });
            run(&receiver, &mut out, &counters, None, &|| LIMIT);
            sender.join().unwrap()
        });
        assert!(flushed, "a flush after the end is answered");
        // One batch and the notice past the limit at most, of four megabytes logged.
        assert!(
            (out.len() as u64) < LIMIT + 2 * BATCH_BYTES as u64,
            "{} bytes",
            out.len()
        );
        assert!(out.ends_with(b"\nmc-rs: the log has reached its size limit and ends here\n"));
        let stats = counters.stats();
        assert_eq!(stats.written_bytes, out.len() as u64);
        assert!(stats.written > 0 && stats.over_limit > 0, "{stats:?}");
        assert_eq!(stats.written + stats.over_limit, LINES);
        assert_eq!(stats.waiting(), 0);
    }

    /// Lines handed over and not yet written, failed, dropped or left out are waiting.
    #[test]
    fn lines_not_accounted_for_are_waiting() {
        let stats = Stats {
            logged: 10,
            written: 4,
            failed: 1,
            dropped: 2,
            over_limit: 1,
            ..Stats::default()
        };
        assert_eq!(stats.waiting(), 2);
        assert_eq!(Stats::default().waiting(), 0);
    }

    /// A writer whose worker could not start writes straight through instead of losing lines.
    #[test]
    fn writer_without_a_worker_is_synchronous() {
        let writer = NonBlockingStdout { queue: None };
        let mut event = writer.make_writer();
        assert_eq!(event.write(b"").unwrap(), 0);
    }

    /// A full queue drops (and counts) rather than blocking the logging thread.
    #[test]
    fn a_full_queue_drops_instead_of_blocking() {
        let (queue, _receiver) = mpsc::sync_channel(1);
        let writer = NonBlockingStdout { queue: Some(queue) };
        let before = COUNTERS.dropped.load(Ordering::Relaxed);
        let mut event = writer.make_writer();
        assert_eq!(event.write(b"kept\n").unwrap(), 5);
        assert_eq!(event.write(b"dropped\n").unwrap(), 8);
        assert!(COUNTERS.dropped.load(Ordering::Relaxed) > before);
    }

    fn redacted(home: &HomeRedaction, text: &str) -> String {
        home.apply(text.as_bytes()).map_or_else(
            || text.to_owned(),
            |bytes| String::from_utf8(bytes).unwrap(),
        )
    }

    /// Every form a log line can hold the home folder in becomes its stand-in.
    #[test]
    fn every_form_of_the_home_folder_is_replaced() {
        let home = HomeRedaction::new(r"C:\Users\Someone", "%USERPROFILE%").unwrap();
        assert_eq!(
            redacted(
                &home,
                r"INFO saved path=C:\Users\Someone\Desktop\Aero Client\game\x.png"
            ),
            r"INFO saved path=%USERPROFILE%\Desktop\Aero Client\game\x.png"
        );
        assert_eq!(
            redacted(&home, r#"path="C:\\Users\\Someone\\AppData\\Roaming""#),
            r#"path="%USERPROFILE%\\AppData\\Roaming""#
        );
        assert_eq!(
            redacted(&home, "c:/users/SOMEONE/x and C:/Users/Someone"),
            "%USERPROFILE%/x and %USERPROFILE%"
        );
        assert_eq!(
            redacted(&home, r"two C:\Users\Someone\a C:\Users\Someone\b"),
            r"two %USERPROFILE%\a %USERPROFILE%\b"
        );
        assert_eq!(
            redacted(&home, r"end C:\Users\Someone."),
            r"end %USERPROFILE%."
        );
    }

    /// Another folder, or a longer name starting the same way, is left alone, and text around a
    /// non-ASCII name stays valid UTF-8.
    #[test]
    fn other_folders_and_longer_names_are_left_alone() {
        let home = HomeRedaction::new(r"C:\Users\Someone\", "%USERPROFILE%").unwrap();
        assert!(home.apply(br"C:\Users\Someone2\x").is_none());
        assert!(home.apply(br"C:\Users\Someone_old\x").is_none());
        assert!(home.apply(br"D:\Games\Aero Client\game").is_none());
        assert!(home.apply(b"").is_none());
        let accented = HomeRedaction::new(r"C:\Users\José", "%USERPROFILE%").unwrap();
        assert_eq!(
            redacted(&accented, r"größe C:\Users\José\Desktop ✓"),
            r"größe %USERPROFILE%\Desktop ✓"
        );
        assert!(accented.apply(r"C:\Users\Joséé\x".as_bytes()).is_none());
    }

    /// A drive root or `/` is never taken for a home folder: it would mangle every path.
    #[test]
    fn a_root_is_never_treated_as_a_home_folder() {
        assert!(HomeRedaction::new(r"C:\", "%USERPROFILE%").is_none());
        assert!(HomeRedaction::new("/", "~").is_none());
        assert!(HomeRedaction::new(r"C:\Users", "%USERPROFILE%").is_none());
        let unix = HomeRedaction::new("/home/someone", "~").unwrap();
        assert_eq!(
            redacted(&unix, "at /home/someone/.minecraft"),
            "at ~/.minecraft"
        );
    }

    /// The worker writes the home folder as its stand-in, in lines it coalesced.
    #[test]
    fn the_worker_writes_the_home_folder_as_its_stand_in() {
        let home = HomeRedaction::new(r"C:\Users\Someone", "%USERPROFILE%").unwrap();
        let (queue, receiver) = mpsc::sync_channel(4);
        queue
            .send(Message::Line(br"saved C:\Users\Someone\a.png".to_vec()))
            .unwrap();
        queue
            .send(Message::Line(b"\nnext C:/Users/Someone/b\n".to_vec()))
            .unwrap();
        drop(queue);
        let mut out: Vec<u8> = Vec::new();
        run(&receiver, &mut out, &Counters::new(), Some(&home), &|| {
            u64::MAX
        });
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "saved %USERPROFILE%\\a.png\nnext %USERPROFILE%/b\n"
        );
    }

    /// A registered token never reaches the console, in whichever line or
    /// batch it was logged, and the rest of each line is kept. Without the registration (the
    /// negative control) the same worker writes the token as it came.
    #[test]
    fn the_worker_never_writes_a_registered_secret() {
        let token = "eyJhbGciOiJSUzI1NiJ9.fake-logwriter-test-token.c2lnbmF0dXJl";
        let unregistered = "eyJhbGciOiJSUzI1NiJ9.fake-but-never-registered.c2lnbmF0dXJl";
        crate::secrets::register(token);
        let home = HomeRedaction::new(r"C:\Users\Someone", "%USERPROFILE%").unwrap();
        let (queue, receiver) = mpsc::sync_channel(4);
        queue
            .send(Message::Line(
                format!("INFO login token={token}\n").into_bytes(),
            ))
            .unwrap();
        queue
            .send(Message::Line(
                format!("WARN C:\\Users\\Someone\\x {token}{token} {unregistered}\n").into_bytes(),
            ))
            .unwrap();
        drop(queue);
        let mut out: Vec<u8> = Vec::new();
        run(&receiver, &mut out, &Counters::new(), Some(&home), &|| {
            u64::MAX
        });
        let out = String::from_utf8(out).unwrap();
        assert!(!out.contains(token), "{out}");
        assert_eq!(
            out,
            format!(
                "INFO login token=<redacted>\nWARN %USERPROFILE%\\x <redacted><redacted> \
                 {unregistered}\n"
            )
        );
        // What crash reports go through.
        assert_eq!(
            redact_for_sharing(&format!("Caused by: HTTP 401 {token}")),
            "Caused by: HTTP 401 <redacted>"
        );
        assert!(matches!(
            redact_for_sharing("nothing secret"),
            Cow::Borrowed("nothing secret")
        ));
    }
}
