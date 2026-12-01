//! Clips that start from a saved state.
//!
//! A clip used to hold every record from the last world reset before its window, and the viewer
//! applied them all before the first frame: a 30 s clip of an hour in one world held the hour,
//! and opening it replayed the hour. Now the client hands over a [`SnapshotBuilder`]. It reads
//! the records before the clip's start once and returns the few that rebuild the state they
//! left behind (the world as it is at that moment, every entity where it is, the player, the
//! HUD): the clip's **state**. The file is that state (blocks flagged as a state prefix, all at
//! time 0), then only the records from the clip's start on.
//!
//! This crate still knows nothing about what the records mean: the builder decides what the
//! state is and where the clip's own records begin, the cutter writes what it returns. The
//! session buffer ([`crate::Writer::save_clip_with`]) and a finished file ([`cut_file_with`])
//! both end here.

use std::path::Path;

use crate::format::{self, BlockHeader, FLAG_PREFIX};
use crate::reader::{Reader, RecordRef};
use crate::writer::{append_block, finish_file, FileSink, Finished, Packer, StoredBlock};
use crate::{Record, ReplayError, ReplayKind, ReplayMeta, ReplayTime, StreamId};

/// How far past its window a state clip keeps the source's records (µs).
const TAIL_PAST_END: ReplayTime = 1_000_000;

/// The tag a clip that starts from a state carries in [`ReplayMeta::tags`] (its value is the
/// state's layout version, the builder's).
pub const STATE_TAG: &str = "clip.state";

/// The value of [`STATE_TAG`] on a clip that was to start from a state but holds the world's
/// whole history instead, as [`crate::Writer::save_clip`] writes it: its state could not be
/// built (the builder refused, or panicked), and the clip was saved the older way rather than
/// lost.
pub const STATE_FALLBACK: &str = "0";

/// The records a [`SnapshotBuilder`] reads: every record held, in order, numbered from 0 (a
/// session buffer's state prefix first, then its blocks; a file's records from its first).
pub trait RecordSource {
    /// Visit the records in order from index `first`, until `visit` returns `false` or they run
    /// out. Each call starts afresh, so a builder can read them more than once.
    ///
    /// # Errors
    ///
    /// A damaged block; the records visited before it were good.
    fn scan(
        &mut self,
        first: usize,
        visit: &mut dyn FnMut(usize, RecordRef<'_>) -> bool,
    ) -> Result<(), ReplayError>;
}

/// Where a clip begins, as a [`SnapshotBuilder`] decided it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClipStart {
    /// The records that rebuild the state at the clip's start, in the order they are applied.
    /// Written as the clip's state prefix at time 0 (their own times are not kept).
    pub state: Vec<Record>,
    /// The first source record the clip keeps as it is: it and every record after it follow
    /// the state, retimed so that [`ClipStart::base`] is 0.
    pub keep_from: usize,
    /// Records written between the state and the kept ones, at their own times (in the
    /// source's clock, not before `base`): what the clip needs at its first moment that is not
    /// state, such as the frame the window opens on.
    pub lead: Vec<Record>,
    /// The source time that becomes the clip's time 0. At most the window's start and the time
    /// of every lead and kept record.
    pub base: ReplayTime,
}

/// Builds a clip's state from the records before it (implemented by the client, which knows
/// what they mean). It runs on a helper thread, not the game's.
pub trait SnapshotBuilder: Send {
    /// Read `source` (as often as needed) and decide the clip's start for `window` (`start`,
    /// `end`, in the source's clock). The clip's time 0 ([`ClipStart::base`]) must be at or
    /// before `base_at_most`, which is at most the window's start and leaves room for audio
    /// recorded just before it.
    ///
    /// # Errors
    ///
    /// Why no clip can be made (the source is damaged, or holds nothing to start from). The
    /// message is shown to the player.
    fn build(
        &mut self,
        source: &mut dyn RecordSource,
        window: (ReplayTime, ReplayTime),
        base_at_most: ReplayTime,
    ) -> Result<ClipStart, String>;
}

/// When the sound in an audio record ([`StreamId::Mic`], [`StreamId::Desktop`]) began: its time
/// minus the lead its first four bytes give ([`crate::mic::decode_record`]).
pub(crate) fn audio_start(record: &Record) -> Option<ReplayTime> {
    if !matches!(record.stream, StreamId::Mic | StreamId::Desktop) {
        return None;
    }
    let lead = record.payload.get(..4)?;
    let lead = u32::from_le_bytes([lead[0], lead[1], lead[2], lead[3]]);
    Some(record.time.saturating_sub(u64::from(lead)))
}

/// What [`cut_file_with`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateCut {
    /// The file written.
    pub finished: Finished,
    /// The source time that became 0 in the clip.
    pub base_time: ReplayTime,
    /// Records in the clip's state.
    pub state_records: usize,
    /// The first source record kept as it is.
    pub kept_from: usize,
}

/// A session buffer's records: its state prefix (the records a world reset keeps, all at time
/// 0), then its blocks, timed from `origin` (their world reset) as a recording started there
/// would time them.
pub(crate) struct HeldSource<'a> {
    prefix: &'a [Record],
    blocks: &'a [StoredBlock],
    origin: ReplayTime,
    unpacker: format::Unpacker,
    raw: Vec<u8>,
}

impl<'a> HeldSource<'a> {
    pub(crate) fn new(
        prefix: &'a [Record],
        blocks: &'a [StoredBlock],
        origin: ReplayTime,
    ) -> HeldSource<'a> {
        HeldSource {
            prefix,
            blocks,
            origin,
            unpacker: format::Unpacker::default(),
            raw: Vec::new(),
        }
    }
}

impl RecordSource for HeldSource<'_> {
    fn scan(
        &mut self,
        first: usize,
        visit: &mut dyn FnMut(usize, RecordRef<'_>) -> bool,
    ) -> Result<(), ReplayError> {
        let mut index = 0usize;
        for record in self.prefix {
            if index >= first {
                let record = RecordRef {
                    time: record.time,
                    stream: record.stream,
                    payload: &record.payload,
                };
                if !visit(index, record) {
                    return Ok(());
                }
            }
            index += 1;
        }
        for block in self.blocks {
            let count = block.header.records as usize;
            // Blocks wholly before `first` are not even decompressed.
            if index + count <= first {
                index += count;
                continue;
            }
            self.unpacker
                .unpack(&block.header, &block.payload, &mut self.raw)?;
            let (mut pos, mut prev) = (0, block.header.first_time);
            for _ in 0..count {
                let (time, stream, range) = format::get_record(&self.raw, &mut pos, prev)?;
                prev = time;
                if index >= first {
                    let record = RecordRef {
                        time: time.saturating_sub(self.origin),
                        stream,
                        payload: &self.raw[range],
                    };
                    if !visit(index, record) {
                        return Ok(());
                    }
                }
                index += 1;
            }
        }
        Ok(())
    }
}

/// A finished (or recovered) file's records, from its first.
pub(crate) struct FileSource<'a> {
    reader: &'a Reader,
}

impl RecordSource for FileSource<'_> {
    fn scan(
        &mut self,
        first: usize,
        visit: &mut dyn FnMut(usize, RecordRef<'_>) -> bool,
    ) -> Result<(), ReplayError> {
        let blocks = self.reader.blocks();
        let (mut index, mut block) = (0usize, 0usize);
        while block < blocks.len() && index + blocks[block].records as usize <= first {
            index += blocks[block].records as usize;
            block += 1;
        }
        let mut cursor = self.reader.cursor();
        cursor.seek_block(block);
        while let Some(record) = cursor.next()? {
            if index >= first && !visit(index, record) {
                break;
            }
            index += 1;
        }
        Ok(())
    }
}

/// Cut `window` (`start`, `end`, in `reader`'s clock) out of a recording into a new file `out`
/// (it must not exist), starting from the state `builder` makes of the records before it.
/// [`crate::cut_file`] is the older cut, which keeps every record from the world reset before
/// the window.
///
/// The builder reads every record from the file's first, in the recording's protocol: check
/// [`ReplayMeta::protocol`] before handing a recording to a builder that reads one protocol only
/// (the client's reads 1.8.9's, 47). It folds the whole file into one state, so a recording
/// whose window comes after a later world reset (a second join, a trip to another dimension)
/// needs a builder that folds across it; the session buffer the clip key cuts from always
/// starts at its last world reset.
///
/// # Errors
///
/// The builder found no start (its message, as [`ReplayError::Corrupt`]), the source is damaged,
/// or `out` cannot be written.
pub fn cut_file_with(
    reader: &Reader,
    window: (ReplayTime, ReplayTime),
    out: &Path,
    builder: &mut dyn SnapshotBuilder,
) -> Result<StateCut, ReplayError> {
    let window = (window.0.min(window.1), window.0.max(window.1));
    let mut source = FileSource { reader };
    let start = builder
        .build(&mut source, window, window.0)
        .map_err(ReplayError::Corrupt)?;
    let mut packer = Packer::new(crate::WriterOptions::default().level);
    let (base_time, state_records, kept_from) = (start.base, start.state.len(), start.keep_from);
    let finished = write_state_clip(
        out,
        reader.meta().clone(),
        &mut packer,
        start,
        &mut source,
        window,
        &[],
    )?;
    Ok(StateCut {
        finished,
        base_time,
        state_records,
        kept_from,
    })
}

/// Write a clip that starts from a state: the header, `start.state` as state-prefix blocks at
/// time 0, then `start.lead` and every source record from `start.keep_from` on, retimed so that
/// `start.base` is 0, with `extra` (records kept outside the source, sorted by time, in the
/// source's clock) merged in by time, then the footer. `meta` is the source's; the clip's window,
/// length, world resets, markers and clock offset are filled in.
pub(crate) fn write_state_clip(
    path: &Path,
    mut meta: ReplayMeta,
    packer: &mut Packer,
    start: ClipStart,
    source: &mut dyn RecordSource,
    window: (ReplayTime, ReplayTime),
    extra: &[Record],
) -> Result<Finished, ReplayError> {
    let base = start.base.min(window.0);
    // The window ends where it was asked to, even past the last record ("the last 30 s" is
    // 30 s); it cannot start before the clip does.
    let end = window.1.max(base);
    let begin = window.0.clamp(base, end);
    meta.kind = ReplayKind::Clip {
        start: begin - base,
        end: end - base,
    };
    meta.view_start = begin - base;
    meta.clock_base = meta.clock_base.saturating_add(base);
    // The state rebuilds the world at 0; later resets keep their place.
    let mut resets = vec![0];
    resets.extend(
        meta.world_resets
            .iter()
            .filter(|&&t| t > base)
            .map(|&t| t - base),
    );
    meta.world_resets = resets;
    meta.markers.retain(|marker| marker.time >= base);
    for marker in &mut meta.markers {
        marker.time -= base;
    }
    meta.tags
        .entry(STATE_TAG.to_owned())
        .or_insert_with(|| "1".to_owned());

    let mut sink = FileSink::new(path.to_path_buf(), meta.clone());
    sink.open()?;
    // The state, every block of it flagged as a state prefix.
    let mut state = BlockEncoder::new(FLAG_PREFIX);
    for record in &start.state {
        state.push(&mut sink, packer, 0, record.stream, &record.payload)?;
    }
    state.flush(&mut sink, packer)?;

    let mut tail = BlockEncoder::new(0);
    let mut extra = extra
        .iter()
        .skip_while(|record| record.time < base)
        .peekable();
    let mut last = base;
    {
        let mut put = |time: ReplayTime, stream: StreamId, payload: &[u8]| {
            // Extra records go in ahead of the first record later than them.
            while let Some(record) = extra.next_if(|record| record.time < time) {
                last = last.max(record.time);
                tail.push(
                    &mut sink,
                    packer,
                    record.time - base,
                    record.stream,
                    &record.payload,
                )?;
            }
            last = last.max(time);
            tail.push(
                &mut sink,
                packer,
                time.saturating_sub(base),
                stream,
                payload,
            )
        };
        for record in &start.lead {
            put(record.time, record.stream, &record.payload)?;
        }
        let mut failed = None;
        // Records long after the window are of no use to it (a cut from a finished recording;
        // the session buffer ends at the window's end): a second past it leaves the frame and
        // the tick the playback clock reads there.
        let past = window.1.saturating_add(TAIL_PAST_END);
        source.scan(start.keep_from, &mut |_, record| {
            if record.time > past {
                return false;
            }
            match put(record.time, record.stream, record.payload) {
                Ok(()) => true,
                Err(error) => {
                    failed = Some(error);
                    false
                }
            }
        })?;
        if let Some(error) = failed {
            return Err(error);
        }
    }
    // What is left of the extra records comes after the last one.
    for record in extra {
        last = last.max(record.time);
        tail.push(
            &mut sink,
            packer,
            record.time - base,
            record.stream,
            &record.payload,
        )?;
    }
    tail.flush(&mut sink, packer)?;
    meta.duration = last.max(end) - base;
    finish_file(&mut sink, Some(meta), &crate::writer::Shared::default())
}

/// Packs records into blocks of about a megabyte as they come.
struct BlockEncoder {
    raw: Vec<u8>,
    count: u32,
    first: ReplayTime,
    prev: ReplayTime,
    streams: u16,
    flags: u8,
}

impl BlockEncoder {
    const BLOCK_BYTES: usize = 1 << 20;

    fn new(flags: u8) -> BlockEncoder {
        BlockEncoder {
            raw: Vec::new(),
            count: 0,
            first: 0,
            prev: 0,
            streams: 0,
            flags,
        }
    }

    fn push(
        &mut self,
        sink: &mut FileSink,
        packer: &mut Packer,
        time: ReplayTime,
        stream: StreamId,
        payload: &[u8],
    ) -> Result<(), ReplayError> {
        // Never back in time inside a file.
        let time = time.max(self.prev);
        if self.count == 0 {
            self.first = time;
            self.prev = time;
        }
        format::put_record(&mut self.raw, self.prev, time, stream, payload);
        self.prev = time;
        self.count += 1;
        self.streams |= stream.mask();
        if self.raw.len() >= Self::BLOCK_BYTES {
            self.flush(sink, packer)?;
        }
        Ok(())
    }

    fn flush(&mut self, sink: &mut FileSink, packer: &mut Packer) -> Result<(), ReplayError> {
        if self.count == 0 {
            return Ok(());
        }
        let (codec, payload) = packer.pack(&self.raw);
        let header = BlockHeader {
            stored_len: payload.len() as u32,
            raw_len: self.raw.len() as u32,
            records: self.count,
            first_time: self.first,
            last_time: self.prev,
            codec,
            flags: self.flags,
            streams: self.streams,
            payload_crc: crc32fast::hash(payload),
        };
        let payload = payload.to_vec();
        append_block(sink, &header, &payload)?;
        self.raw.clear();
        self.count = 0;
        self.streams = 0;
        Ok(())
    }
}
