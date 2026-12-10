//! Saved states in a recording.
//!
//! A viewer that seeks far into a long recording has to apply every record before the target,
//! from the first: minutes of work at the end of an hour. A recording can instead carry **saved
//! states**: every so often, a record that holds what the world, the player and the HUD were at
//! that moment, so a seek can start from the nearest one.
//!
//! This crate does not know what a state holds. The client hands the writer a [`StateSaver`];
//! the writer's worker gives it every record it stores, in file order and numbered from the
//! file's first ([`StateSaver::record`]), on a thread of its own (the **state thread**), so the
//! game thread does nothing but receive what the saver returns ([`crate::Writer::tick`], once per
//! frame) and append it as an ordinary record. The saver sees those records too once they are
//! stored, so its numbering always matches the file's: a state can name the records it is built
//! from by their place in the file instead of holding copies of them.
//!
//! A saver that panics, or that falls too far behind ([`MAX_PENDING_BYTES`]), stops the states
//! of that recording; the recording itself goes on unchanged.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};

use crate::format::{self, Unpacker};
use crate::reader::RecordRef;
use crate::writer::StoredBlock;
use crate::{Record, ReplayError, ReplayTime, StreamId};

/// The most record bytes the worker hands the state thread ahead of it. A saver this far behind
/// cannot keep its states current; the recording's states stop rather than its memory growing.
pub const MAX_PENDING_BYTES: usize = 64 << 20;

/// Builds saved states from a recording's records (implemented by the client, which knows what
/// they mean). It runs on a thread of its own, never the game's.
pub trait StateSaver: Send {
    /// One record the file holds, in file order: `ordinal` counts every record from the file's
    /// first (0), including the records this saver returned earlier, once they are stored.
    /// Returns a record to append to the file (its stream and payload) when one is due.
    fn record(&mut self, ordinal: u64, record: RecordRef<'_>) -> Option<(StreamId, Vec<u8>)>;
}

/// The records a saver returned, on their way to the game thread.
pub(crate) type Returned = mpsc::Receiver<(StreamId, Vec<u8>)>;

/// What the worker hands the state thread: the records of what it just stored.
pub(crate) enum Feed {
    /// One block as it was pushed: its raw records, its first time and its record count.
    Raw {
        raw: Vec<u8>,
        first_time: ReplayTime,
        records: u32,
    },
    /// Records written as they are (a recording's state prefix, all at time 0).
    Records(Vec<Record>),
    /// Compressed blocks copied into the file, each read with its first time minus `base` (as
    /// `crate::writer` retimes them).
    Stored {
        blocks: Vec<StoredBlock>,
        base: ReplayTime,
    },
}

/// The worker's end of the state thread.
pub(crate) struct StateFeed {
    tx: mpsc::Sender<Feed>,
    pending: Arc<AtomicUsize>,
    max_pending: usize,
}

impl StateFeed {
    /// Start the state thread for `saver`. Returns the worker's end and the game thread's: the
    /// records the saver returns, in order.
    pub(crate) fn start(
        saver: Box<dyn StateSaver>,
        max_pending: usize,
    ) -> Option<(StateFeed, Returned)> {
        let (tx, rx) = mpsc::channel::<Feed>();
        let (out_tx, out_rx) = mpsc::channel();
        let pending = Arc::new(AtomicUsize::new(0));
        let thread_pending = Arc::clone(&pending);
        let started = std::thread::Builder::new()
            .name("mc-rs replay states".into())
            .spawn(move || {
                crate::contained::run_helper(
                    "replay state saver",
                    || run(saver, &rx, &out_tx, &thread_pending),
                    |message| tracing::warn!(%message, "replay saved states stopped"),
                );
            });
        match started {
            Ok(_) => Some((
                StateFeed {
                    tx,
                    pending,
                    max_pending,
                },
                out_rx,
            )),
            Err(error) => {
                tracing::warn!(%error, "replay saved states: the thread did not start");
                None
            }
        }
    }

    /// Hand `feed` to the state thread. `false` when the states have stopped (the thread ended,
    /// or it is too far behind): the caller drops this feed.
    pub(crate) fn send(&self, feed: Feed) -> bool {
        let bytes = match &feed {
            Feed::Raw { raw, .. } => raw.len(),
            Feed::Records(records) => records.iter().map(|r| r.payload.len()).sum(),
            // Shared with the session buffer, not copied.
            Feed::Stored { .. } => 0,
        };
        let pending = self.pending.fetch_add(bytes, Ordering::Relaxed) + bytes;
        if pending > self.max_pending {
            tracing::warn!(
                pending,
                "replay saved states stopped: the saver fell too far behind"
            );
            return false;
        }
        self.tx.send(feed).is_ok()
    }
}

/// The state thread: every record, in order, through the saver.
fn run(
    mut saver: Box<dyn StateSaver>,
    rx: &mpsc::Receiver<Feed>,
    out: &mpsc::Sender<(StreamId, Vec<u8>)>,
    pending: &AtomicUsize,
) {
    let mut ordinal = 0u64;
    let mut unpacker = Unpacker::default();
    let mut raw = Vec::new();
    while let Ok(feed) = rx.recv() {
        let mut visit = |time: ReplayTime, stream: StreamId, payload: &[u8]| -> bool {
            let record = RecordRef {
                time,
                stream,
                payload,
            };
            let state = saver.record(ordinal, record);
            ordinal += 1;
            state.is_none_or(|state| out.send(state).is_ok())
        };
        let done = match feed {
            Feed::Raw {
                raw: block,
                first_time,
                records,
            } => {
                let done = records_of(&block, first_time, records, &mut visit);
                pending.fetch_sub(block.len(), Ordering::Relaxed);
                done
            }
            Feed::Records(records) => {
                let bytes = records.iter().map(|r| r.payload.len()).sum();
                let done = records
                    .iter()
                    .all(|record| visit(record.time, record.stream, &record.payload));
                pending.fetch_sub(bytes, Ordering::Relaxed);
                Ok(done)
            }
            Feed::Stored { blocks, base } => {
                let mut done = Ok(true);
                for block in &blocks {
                    done = unpacker
                        .unpack(&block.header, &block.payload, &mut raw)
                        .and_then(|()| {
                            let first = block.header.first_time.saturating_sub(base);
                            records_of(&raw, first, block.header.records, &mut visit)
                        });
                    if !matches!(done, Ok(true)) {
                        break;
                    }
                }
                done
            }
        };
        match done {
            Ok(true) => {}
            // The writer is gone (its recording finished): nothing more to save.
            Ok(false) => return,
            Err(error) => {
                tracing::warn!(%error, "replay saved states stopped: a stored block did not read");
                return;
            }
        }
    }
}

/// Visit the `count` records of a block's raw payload; `Ok(false)` once `visit` says stop.
fn records_of(
    raw: &[u8],
    first_time: ReplayTime,
    count: u32,
    visit: &mut dyn FnMut(ReplayTime, StreamId, &[u8]) -> bool,
) -> Result<bool, ReplayError> {
    let (mut pos, mut prev) = (0usize, first_time);
    for _ in 0..count {
        let (time, stream, range) = format::get_record(raw, &mut pos, prev)?;
        prev = time;
        if !visit(time, stream, &raw[range]) {
            return Ok(false);
        }
    }
    Ok(true)
}
