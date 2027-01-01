//! The 60 TPS mode's sub-tick records played back.
//!
//! While the 60 TPS mode runs, a recording holds a [`SubTickRecord`] for every sub-tick instead
//! of a [`super::codec::TickRecord`] for every tick. Playback runs each one as the live client ran
//! it: before it, the client goes to the rate, the sub-tick and the fast entities the record
//! names (`Client::tps_replay_begin_sub_tick`, which at a change of rate converts what a live
//! switch converts), then the tick re-runs with the recorded input and its player state
//! replaces the simulated one, as at 20 Hz. A 20 Hz tick record after a 60 Hz stretch puts the
//! client back to the vanilla rate first. A recording without sub-tick records never reaches
//! any of this: it plays exactly as before.
//!
//! # Where playback is
//!
//! Positions are [`TickPos`]: the world tick and its last sub-tick run. A 20 Hz tick stands
//! where a world tick's last sub-tick would ([`TickPos::whole`]), so a 20 Hz replay compares
//! exactly as its plain tick counts did. The clock (`clock.rs`) gives the sub-tick a time needs
//! from the frame records, which carry the sub-tick they were drawn after and its partial.
//!
//! # The decode chain
//!
//! Most sub-tick records are coded against the one before them. Playback keeps the last one it
//! ran as the reference for the next (`Playback::sub_previous`; checkpoints copy it). Where that
//! is missing (a seek, a saved state or a clip's state landed inside a stretch), the reference
//! is rebuilt from the last full record before ([`reference_before`]): the recorder writes one at
//! least every [`SUB_TICK_FULL_EVERY`] world ticks. A clip whose state ends inside a stretch
//! holds that sub-tick's record in full in its state (`StateOp::SubTick`), and its chain starts
//! there.

use mc_replay::{RecordStore, StreamId};

use super::clip_state::{StateOp, KIND_STATE};
use super::codec::{
    SubTickRecord, TickPos, KIND_SUB_TICK, KIND_TICK, SUB_TICKS, SUB_TICK_FULL_EVERY,
};

/// The most sub-tick records followed back to a full one: two full intervals, so a reference
/// is found even past one damaged full record's stretch, and a damaged file costs little.
const CHAIN_WALK_LIMIT: usize = 2 * (SUB_TICK_FULL_EVERY as usize + 1) * SUB_TICKS as usize;
/// The most records of any kind looked at on the way: those sub-ticks take two seconds, in which a
/// crowded server and a thousand frames a second write some ten thousand.
const RECORD_WALK_LIMIT: usize = 1 << 17;

/// The world ticks a replay ran at 60 Hz (those with sub-tick records), as ranges in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FastTicks {
    /// Inclusive `(first, last)` world ticks.
    ranges: Vec<(u64, u64)>,
}

impl FastTicks {
    /// World tick `tick` has a sub-tick record (the records come in order).
    pub(crate) fn note(&mut self, tick: u64) {
        match self.ranges.last_mut() {
            Some((first, last)) if *first <= tick && tick <= last.saturating_add(1) => {
                *last = (*last).max(tick);
            }
            _ => self.ranges.push((tick, tick)),
        }
    }

    /// Whether world tick `tick` ran at 60 Hz.
    pub(crate) fn contains(&self, tick: u64) -> bool {
        let at = self.ranges.partition_point(|(_, last)| *last < tick);
        self.ranges.get(at).is_some_and(|(first, _)| *first <= tick)
    }

    /// Whether the replay has any 60 Hz play.
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }
}

/// Where the chain of the delta at `index` starts: the sub-tick records from the last full one
/// up to the one before `index` (last first), and the record a state holds when the chain starts
/// there instead (a clip's state that ends inside a stretch). `None` when a 20 Hz tick record ends
/// the stretch first, when the start lies further back than a recorder ever writes, or at damage.
fn chain_before(
    records: &RecordStore,
    index: usize,
) -> Option<(Vec<usize>, Option<SubTickRecord>)> {
    let mut chain = Vec::new();
    for at in (index.saturating_sub(RECORD_WALK_LIMIT)..index).rev() {
        let record = records.get(at)?;
        match record.stream {
            StreamId::Client(KIND_SUB_TICK) => {
                chain.push(at);
                if SubTickRecord::is_full(record.payload) {
                    return Some((chain, None));
                }
                if chain.len() > CHAIN_WALK_LIMIT {
                    return None;
                }
            }
            StreamId::Client(KIND_STATE) => {
                if let Some(state) = StateOp::decode_sub_tick(record.payload) {
                    return Some((chain, Some(state)));
                }
            }
            StreamId::Client(KIND_TICK) => return None,
            _ => {}
        }
    }
    None
}

/// The record a delta at `index` is coded against: the sub-tick record before it, decoded from
/// the start of its chain ([`chain_before`]).
pub(crate) fn reference_before(records: &RecordStore, index: usize) -> Option<SubTickRecord> {
    let (chain, mut previous) = chain_before(records, index)?;
    for at in chain.into_iter().rev() {
        let payload = records.get(at)?.payload;
        previous = Some(SubTickRecord::decode(payload, previous.as_ref())?);
    }
    previous
}

/// The sub-tick record at `index`: against `previous` when that is the record before it, else
/// against the reference rebuilt from the start of its chain ([`reference_before`]).
pub(crate) fn decode_at(
    records: &RecordStore,
    index: usize,
    previous: Option<&SubTickRecord>,
) -> Option<SubTickRecord> {
    let payload = records.get(index)?.payload;
    if let Some(record) = SubTickRecord::decode(payload, previous) {
        return Some(record);
    }
    if SubTickRecord::is_full(payload) {
        return None;
    }
    let reference = reference_before(records, index)?;
    SubTickRecord::decode(payload, Some(&reference))
}

/// Where the sub-tick record at `index` stands, read from the first bytes of its chain.
pub(crate) fn position_at(records: &RecordStore, index: usize) -> Option<TickPos> {
    let payload = records.get(index)?.payload;
    if SubTickRecord::is_full(payload) {
        return SubTickRecord::peek_position(payload, None);
    }
    let (chain, state) = chain_before(records, index)?;
    let mut position = state.map(|state| state.position());
    for at in chain.into_iter().rev() {
        position = Some(SubTickRecord::peek_position(
            records.get(at)?.payload,
            position,
        )?);
    }
    SubTickRecord::peek_position(payload, position)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sub-tick's place is read from the full record before it, past what else was recorded in
    /// between, but not from one that lies further back than any recorder leaves it.
    #[test]
    fn a_chain_is_followed_back_only_so_far() {
        let after = |others: usize| {
            let record = |stream, payload| mc_replay::Record {
                time: 0,
                stream,
                payload,
            };
            // A full record of world tick 7's first sub-tick, and the second one against it.
            let mut records = vec![record(StreamId::Client(KIND_SUB_TICK), vec![1, 4, 7])];
            records.resize(1 + others, record(StreamId::Packet, vec![1]));
            records.push(record(StreamId::Client(KIND_SUB_TICK), vec![1, 1, 7]));
            position_at(&RecordStore::from_records(records), 1 + others)
        };
        let second = Some(TickPos { tick: 7, sub: 1 });
        assert_eq!(after(0), second);
        assert_eq!(after(60_000), second);
        assert_eq!(after(200_000), None);
    }

    #[test]
    fn fast_ticks_are_ranges_of_world_ticks() {
        let mut fast = FastTicks::default();
        assert!(fast.is_empty());
        for tick in [5, 5, 5, 6, 6, 7, 20, 20, 21] {
            fast.note(tick);
        }
        assert_eq!(fast.ranges, vec![(5, 7), (20, 21)]);
        for (tick, inside) in [(4, false), (5, true), (7, true), (8, false), (19, false)] {
            assert_eq!(fast.contains(tick), inside, "tick {tick}");
        }
        assert!(fast.contains(21) && !fast.contains(22));
    }
}
