//! The two channels a recording keeps beside the voice chat: the microphone and desktop audio.
//!
//! Both are 24 kHz streams of 20 ms frames ([`mc_replay::mic`], [`mc_replay::desktop`]). A frame's
//! record says how long before it the frame's sound began. [`Recorded`] lists the frames by that
//! time, so a block of sound finds its frames at once, wherever the replay stands.

use mc_replay::{RecordStore, ReplayTime};

use super::play::BLOCK;
use super::tape::Block;

/// Samples per second of the two streams.
const RATE: i64 = mc_replay::desktop::SAMPLE_RATE as i64;
/// Samples of a frame.
const FRAME: i64 = mc_replay::desktop::FRAME_SAMPLES as i64;
/// Samples of a block at the streams' rate.
const BLOCK_24K: usize = BLOCK / 2;
/// The most frames played in a block. A recorder's frames follow each other, so a block touches two
/// of them.
const MOST_AT_ONCE: usize = 16;

/// The frames of one stream.
#[derive(Debug, Default)]
pub(crate) struct Recorded {
    /// The first sample of each frame, counted from replay time 0, and its record.
    frames: Vec<(i64, u32)>,
}

impl Recorded {
    /// Take a record of the stream.
    pub(crate) fn push(&mut self, time: ReplayTime, payload: &[u8], record: u32) {
        if let Some(lead) = payload.first_chunk::<4>() {
            let lead = u64::from(u32::from_le_bytes(*lead));
            let first = time.saturating_sub(lead).saturating_mul(RATE as u64) / 1_000_000;
            self.frames.push((first as i64, record));
        }
    }

    /// All records are there.
    pub(crate) fn sort(&mut self) {
        self.frames.sort_unstable();
        self.frames.shrink_to_fit();
    }

    /// Whether the recording has nothing of this stream.
    pub(crate) fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Add block number `block` of the stream to `out`, from the gain `from` at its start to the
    /// gain `to` at its end.
    pub(crate) fn add(
        &self,
        records: &RecordStore,
        block: i64,
        (from, to): (f32, f32),
        out: &mut Block,
        pcm: &mut Vec<i16>,
    ) {
        if from <= 0.0 && to <= 0.0 {
            return;
        }
        // One sample more, to come between the last one and the next.
        let mut mono = [0.0f32; BLOCK_24K + 1];
        let first = block * BLOCK_24K as i64;
        let end = first + mono.len() as i64;
        let start = self
            .frames
            .partition_point(|(start, _)| start + FRAME <= first);
        let mut any = false;
        for (start, record) in self.frames[start..].iter().take(MOST_AT_ONCE) {
            if *start >= end {
                break;
            }
            let payload = records.get(*record as usize).map(|record| record.payload);
            pcm.clear();
            if payload.is_none_or(|payload| mc_replay::mic::decode_record(payload, pcm).is_err()) {
                continue;
            }
            any = true;
            for (sample, at) in pcm.iter().zip(*start - first..) {
                if let Some(sum) = usize::try_from(at).ok().and_then(|at| mono.get_mut(at)) {
                    *sum += f32::from(*sample) / 32768.0;
                }
            }
        }
        if !any {
            return;
        }
        let step = (to - from) / BLOCK as f32;
        for (n, out) in out.iter_mut().enumerate() {
            let here = mono[n / 2];
            let value = if n % 2 == 0 {
                here
            } else {
                (here + mono[n / 2 + 1]) * 0.5
            };
            let value = value * (from + step * n as f32);
            out[0] += value;
            out[1] += value;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use mc_replay::{Record, StreamId};

    use super::*;

    /// `seconds` of a tone of `hz` at `level` (of 1), 20 ms in each record, as the recorder writes
    /// them: each record comes when its frame is over.
    pub(crate) fn tone(stream: StreamId, hz: f64, level: f64, seconds: f64) -> Vec<Record> {
        let mut codec = mc_replay::mic::AdpcmState::default();
        let mut packed = Vec::new();
        (0..(seconds * 50.0) as i64)
            .map(|frame| {
                let samples: Vec<i16> = (0..FRAME)
                    .map(|n| {
                        let turns = (frame * FRAME + n) as f64 * hz / RATE as f64;
                        ((turns * std::f64::consts::TAU).sin() * level * 32767.0) as i16
                    })
                    .collect();
                mc_replay::mic::encode_frame(&mut codec, &samples, &mut packed);
                let mut payload = 20_000_u32.to_le_bytes().to_vec();
                payload.extend_from_slice(&packed);
                Record {
                    time: (frame as u64 + 1) * 20_000,
                    stream,
                    payload,
                }
            })
            .collect()
    }

    fn listed(records: &RecordStore) -> Recorded {
        let mut recorded = Recorded::default();
        for (index, record) in records.iter().enumerate() {
            recorded.push(record.time, record.payload, index as u32);
        }
        recorded.sort();
        recorded
    }

    /// Every block has the tone at its time, and the blocks join without a seam.
    #[test]
    fn a_stream_is_heard_at_its_time() {
        let records = RecordStore::from_records(tone(StreamId::Mic, 500.0, 0.5, 1.0));
        let recorded = listed(&records);
        let mut pcm = Vec::new();
        let mut sound = Vec::new();
        for block in 0..110 {
            let mut out = [[0.0; 2]; BLOCK];
            recorded.add(&records, block, (0.5, 0.5), &mut out, &mut pcm);
            sound.extend(out.map(|sample| {
                assert_eq!(sample[0], sample[1]);
                sample[0]
            }));
        }
        let at = |n: usize| {
            let turns = n as f64 * 500.0 / 48_000.0;
            (turns * std::f64::consts::TAU).sin() as f32 * 0.25
        };
        for (n, sample) in sound[..47_990].iter().enumerate().skip(960) {
            assert!((sample - at(n)).abs() < 0.03, "sample {n}: {sample}");
        }
        assert!(sound[48_100..].iter().all(|sample| *sample == 0.0));
    }

    /// The gain glides over the block, and at 0 nothing is even unpacked.
    #[test]
    fn the_gain_glides_over_a_block() {
        let records = RecordStore::from_records(tone(StreamId::Desktop, 500.0, 0.5, 1.0));
        let recorded = listed(&records);
        let mut pcm = Vec::new();
        let mut full = [[0.0; 2]; BLOCK];
        recorded.add(&records, 50, (1.0, 1.0), &mut full, &mut pcm);
        let mut out = [[0.0; 2]; BLOCK];
        recorded.add(&records, 50, (0.0, 1.0), &mut out, &mut pcm);
        for (n, (out, full)) in std::iter::zip(out, full).enumerate() {
            let wanted = full[0] * n as f32 / BLOCK as f32;
            assert!((out[0] - wanted).abs() < 1e-6);
        }
        pcm.clear();
        let mut silent = [[0.0; 2]; BLOCK];
        recorded.add(&records, 50, (0.0, 0.0), &mut silent, &mut pcm);
        assert!(pcm.is_empty() && silent.as_flattened().iter().all(|sample| *sample == 0.0));
    }

    /// A record that is cut short or broken is silent.
    #[test]
    fn broken_records_are_silent() {
        let mut records = tone(StreamId::Mic, 500.0, 0.5, 0.2);
        records[2].payload.truncate(3);
        records[4].payload.truncate(9);
        let records = RecordStore::from_records(records);
        let recorded = listed(&records);
        let mut pcm = Vec::new();
        for block in -5..40 {
            let mut out = [[0.0; 2]; BLOCK];
            recorded.add(&records, block, (1.0, 1.0), &mut out, &mut pcm);
            if (4..6).contains(&block) || !(0..20).contains(&block) {
                // The last sample lies halfway to the first one of the next frame.
                let sound = out[..BLOCK - 1].as_flattened();
                assert!(sound.iter().all(|sample| *sample == 0.0), "block {block}");
            }
        }
    }

    /// No more frames are played in one moment than two streams have there.
    #[test]
    fn a_crowded_moment_is_not_played_whole() {
        let one = tone(StreamId::Mic, 500.0, 0.001, 0.02);
        let peak = |copies: usize| {
            let records = one.iter().cycle().take(copies).cloned().collect();
            let records = RecordStore::from_records(records);
            let recorded = listed(&records);
            let mut out = [[0.0; 2]; BLOCK];
            recorded.add(&records, 0, (1.0, 1.0), &mut out, &mut Vec::new());
            let sound = out.as_flattened().iter();
            sound.fold(0.0f32, |most, sample| most.max(sample.abs()))
        };
        let alone = peak(1);
        assert!(alone > 0.0);
        assert!((peak(3) - alone * 3.0).abs() < 1e-4);
        assert!(peak(5_000) < alone * 100.0, "{} {alone}", peak(5_000));
    }
}
