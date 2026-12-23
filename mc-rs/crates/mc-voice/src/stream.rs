//! One speaker's frames, turned into a steady stream of sound.
//!
//! Frames come unevenly: over UDP a few milliseconds early or late, over the game connection in
//! lumps every 50 ms. They are held back as long as nearly all of them need, and no longer. The
//! measure is how long after its best possible arrival a frame is played. When that is more than
//! the frames of the last seconds needed, the sound is shortened by single pitch periods, and
//! when it is less it is lengthened the same way: the pitch stays, and no word is lost.
//!
//! - A frame that is not there when it is due is made up from the sound before it. If it was
//!   only late it is still played, and the delay it caused is worked off afterwards. If a later
//!   frame shows that it is lost, the rough copy in that frame replaces it, if there is one.
//!   Where frames get lost often, they are held back one frame longer, so that the copy is there
//!   in time.
//! - After 100 ms without a frame the sound has faded out, and the stream waits for the next one.
//! - Every beginning is faded in and every end faded out, so that neither clicks.

use std::collections::{BTreeMap, VecDeque};

use crate::codec::{Decoder, FRAME, RATE};
use crate::wire::Kind;

/// Seconds of a frame.
const FRAME_SECONDS: f64 = FRAME as f64 / RATE as f64;
/// Samples made up at a time while it is open whether a frame is late or lost: 10 ms.
const STEP: usize = FRAME / 2;
/// Samples made up in a row before the stream gives up: 100 ms.
const MOST_MADE_UP: usize = 5 * FRAME;
/// The most frames held back, 2 seconds.
const MOST_HELD: usize = 100;
/// A number further ahead than this belongs to something new.
const JUMP: i16 = 500;
/// How far back a late frame can be told from a new beginning.
const LATE: i16 = -100;
/// The fades at the beginning and the end of a talk: 5 and 10 ms.
const FADE_IN: usize = RATE / 200;
const FADE_OUT: usize = RATE / 100;

/// What the server says about a frame besides its sound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct About {
    pub(crate) kind: Kind,
    pub(crate) group: u16,
    pub(crate) whisper: bool,
    pub(crate) range: u8,
    pub(crate) position: Option<[f32; 3]>,
}

struct Packet {
    about: About,
    last: bool,
    opus: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Nobody talks.
    Idle,
    /// Frames are there and are held back for a moment.
    Waiting,
    Playing,
    /// The last frame of the talk is unpacked; what is left of it is still played.
    Ending,
}

/// A speaker's stream.
pub(crate) struct Stream {
    decoder: Decoder,
    packets: BTreeMap<u64, Packet>,
    /// The highest number so far. Numbers go on where the 16 bits of the protocol wrap.
    newest: Option<u64>,
    /// The first number of the newest talk, and the one after its last frame once that came.
    talk_from: u64,
    talk_after: u64,
    /// The next frame to play.
    next: u64,
    phase: Phase,
    /// Unpacked sound; from `played` on it is still to be played.
    sound: Vec<f32>,
    played: usize,
    /// Samples made up since the last real frame.
    made_up: usize,
    delays: Delays,
    about: Option<About>,
    /// The next unpacked frame has nothing before it.
    begins: bool,
    /// Frames pass without being unpacked, because nobody would hear them.
    unheard: bool,
    /// Somebody keeps the frames that are played, and those since they were asked for last.
    keep: bool,
    taken: Vec<Taken>,
    counts: Counts,
}

/// A frame that was played, for whoever keeps it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Taken {
    pub(crate) sequence: u16,
    pub(crate) about: About,
    pub(crate) last: bool,
    pub(crate) opus: Vec<u8>,
    /// When its sound begins, in seconds.
    pub(crate) at: f64,
}

/// What happened to a stream so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    /// Frames played.
    pub(crate) played: u32,
    /// Frames that were lost, rebuilt or made up.
    pub(crate) lost: u32,
    /// Frames that came after their time was over.
    pub(crate) late: u32,
    /// How often 10 ms were made up because nothing was there.
    pub(crate) waited: u32,
}

impl Stream {
    pub(crate) fn new() -> Option<Stream> {
        Some(Stream {
            decoder: Decoder::new()?,
            packets: BTreeMap::new(),
            newest: None,
            talk_from: 0,
            talk_after: 0,
            next: 0,
            phase: Phase::Idle,
            sound: Vec::with_capacity(12 * FRAME),
            played: 0,
            made_up: 0,
            delays: Delays::default(),
            about: None,
            begins: true,
            unheard: false,
            keep: false,
            taken: Vec::new(),
            counts: Counts::default(),
        })
    }

    /// Nobody talks, and nothing waits.
    pub(crate) fn is_idle(&self) -> bool {
        self.phase == Phase::Idle
    }

    /// What the server said about the frame that is played, or about the first one that waits.
    pub(crate) fn about(&self) -> Option<&About> {
        self.about.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn counts(&self) -> Counts {
        self.counts
    }

    /// Whether the frames that are played from now on are kept for [`Stream::taken`].
    pub(crate) fn keep(&mut self, keep: bool) {
        self.keep = keep;
    }

    /// The frames played since this was asked last.
    pub(crate) fn taken(&mut self) -> std::vec::Drain<'_, Taken> {
        self.taken.drain(..)
    }

    /// How long frames are held back, in seconds.
    #[cfg(test)]
    pub(crate) fn target(&self) -> f64 {
        self.delays.target()
    }

    /// Takes a frame that arrived at `now` (seconds). `typical` is how unevenly frames usually
    /// come on this way, in seconds: what a new stream starts with.
    pub(crate) fn push(
        &mut self,
        sequence: u16,
        about: About,
        last: bool,
        opus: &[u8],
        now: f64,
        typical: f64,
    ) {
        let Some(number) = self.number(sequence) else {
            return;
        };
        if self.phase == Phase::Idle || number >= self.talk_after {
            // A new talk: silence is not sent, so its times have nothing to do with the last.
            self.delays.begin(typical);
            self.talk_from = number;
            self.talk_after = u64::MAX;
        }
        self.delays
            .arrived(now - number as f64 * FRAME_SECONDS, now);
        self.newest = Some(self.newest.map_or(number, |newest| newest.max(number)));
        if last {
            self.talk_after = number + 1;
        }
        let playing = matches!(self.phase, Phase::Playing | Phase::Ending);
        if playing && number < self.next {
            self.counts.late += 1;
            return;
        }
        self.packets.entry(number).or_insert_with(|| Packet {
            about,
            last,
            opus: opus.to_vec(),
        });
        if self.packets.len() > MOST_HELD {
            self.packets.pop_first();
        }
        match self.phase {
            Phase::Idle => self.wait(),
            Phase::Waiting => self.next = self.first_held().unwrap_or(number),
            Phase::Playing | Phase::Ending => {}
        }
    }

    /// The frame's number among all of the stream, or `None` for a late copy that is no use.
    fn number(&mut self, sequence: u16) -> Option<u64> {
        let Some(newest) = self.newest else {
            return Some((1 << 20) + u64::from(sequence));
        };
        let ahead = sequence.wrapping_sub(newest as u16) as i16;
        let idle = self.phase == Phase::Idle;
        if ahead > 0 && (idle || ahead <= JUMP) {
            return Some(newest + u64::from(ahead.unsigned_abs()));
        }
        if ahead <= 0 && ahead > LATE {
            if idle {
                return None;
            }
            return Some(newest - u64::from(ahead.unsigned_abs()));
        }
        // Another count begins, for example another sound that a plugin plays.
        self.packets.clear();
        self.stop();
        Some(newest + 65_536 + u64::from(ahead as u16))
    }

    fn first_held(&self) -> Option<u64> {
        self.packets.first_key_value().map(|(number, _)| *number)
    }

    /// The sound of the talk is over.
    fn stop(&mut self) {
        self.phase = Phase::Idle;
        self.sound.clear();
        self.played = 0;
        self.made_up = 0;
        self.begins = true;
    }

    /// Goes on with the frames that are held, if there are any.
    fn wait(&mut self) {
        self.stop();
        if let Some((number, packet)) = self.packets.first_key_value() {
            self.next = *number;
            self.about = Some(packet.about);
            self.phase = Phase::Waiting;
        }
    }

    /// How long after its best possible arrival the next frame is due, when `ready` samples come
    /// before it.
    fn behind(&self, now: f64, ready: usize) -> f64 {
        now + ready as f64 / RATE as f64 - self.delays.best - self.next as f64 * FRAME_SECONDS
    }

    /// Fills `out` with the stream's next sound. False when it is silent.
    pub(crate) fn pull(&mut self, out: &mut [f32], now: f64) -> bool {
        if self.unheard {
            // The decoder has missed something, so its next frame starts from nothing.
            self.unheard = false;
            self.begins = true;
        }
        let ready = self.advance(out.len(), now);
        out[..ready].copy_from_slice(&self.sound[self.played..self.played + ready]);
        out[ready..].fill(0.0);
        self.passed(ready);
        ready > 0
    }

    /// Lets `samples` pass without unpacking them, for a voice nobody would hear in the crowd.
    pub(crate) fn pass(&mut self, samples: usize, now: f64) {
        self.unheard = true;
        let ready = self.advance(samples, now);
        self.passed(ready);
    }

    /// Unpacks what is needed for the next `wanted` samples, and says how many there are.
    fn advance(&mut self, wanted: usize, now: f64) -> usize {
        // A microsecond early is not early: the times are sums that are not exact.
        if self.phase == Phase::Waiting && self.behind(now, 0) >= self.delays.target() - 1e-6 {
            self.phase = Phase::Playing;
        }
        while self.phase == Phase::Playing && self.sound.len() - self.played < wanted {
            self.unpack(now, self.sound.len() - self.played);
        }
        (self.sound.len() - self.played).min(wanted)
    }

    /// `samples` were played.
    fn passed(&mut self, samples: usize) {
        self.played += samples;
        if self.phase == Phase::Ending && self.played == self.sound.len() {
            // Frames of the next talk may be there already.
            self.wait();
        }
        if self.played > 8 * FRAME {
            self.sound.drain(..self.played);
            self.played = 0;
        }
    }

    /// Adds sound: the next frame, or what replaces it. `ready` samples are still to be played
    /// before it.
    fn unpack(&mut self, now: f64, ready: usize) {
        let Some(first) = self.first_held() else {
            self.counts.waited += 1;
            self.make_up(STEP);
            return;
        };
        let missing = usize::try_from(first.saturating_sub(self.next)).unwrap_or(usize::MAX);
        if missing > 0 && missing <= MOST_MADE_UP / FRAME && self.made_up < missing * FRAME {
            // A frame is lost, since later ones are there.
            self.counts.lost += 1;
            if missing == 1 {
                self.delays.due(true);
                self.next = first;
                let mut frame = [0.0; FRAME];
                if let (false, Some(packet)) = (self.unheard, self.packets.get(&first)) {
                    self.decoder.recover(&packet.opus, &mut frame);
                }
                self.sound.extend_from_slice(&frame);
            } else {
                self.next += 1;
                self.make_up(FRAME);
            }
            self.made_up = 0;
            return;
        }
        // What was made up while nothing was there already stands for the lost ones.
        self.counts.lost += u32::try_from(missing).unwrap_or(u32::MAX);
        if missing > 0 {
            self.delays.due(true);
        }
        self.next = first;
        // A talk that is still played has other times than the newest one.
        let mut excess = if self.next >= self.talk_from {
            self.behind(now, ready) - self.delays.target()
        } else {
            0.0
        };
        if excess > 0.4 {
            // Hopelessly late, after a long pause of the connection: the oldest are left out.
            let skip = ((excess - 0.1) / FRAME_SECONDS) as u64;
            let kept = self.packets.split_off(&(self.next + skip));
            if let Some((number, _)) = kept.first_key_value() {
                self.counts.lost += u32::try_from(*number - self.next).unwrap_or(u32::MAX);
                self.next = *number;
                self.packets = kept;
                excess = 0.0;
            }
        }
        let Some(packet) = self.packets.remove(&self.next) else {
            // All of them were that late.
            self.packets.clear();
            self.finish();
            return;
        };
        let sequence = self.next as u16;
        self.next += 1;
        self.counts.played += 1;
        self.delays.due(false);
        self.made_up = 0;
        self.about = Some(packet.about);
        let mut frame = [0.0; FRAME];
        let empty = packet.last && packet.opus.is_empty();
        if !(self.unheard || empty) {
            self.decoder.decode(&packet.opus, &mut frame);
        }
        if self.keep {
            self.taken.push(Taken {
                sequence,
                about: packet.about,
                last: packet.last,
                opus: packet.opus,
                at: now + ready as f64 / RATE as f64,
            });
        }
        if empty {
            self.make_up(STEP);
            self.finish();
            return;
        }
        if self.begins {
            self.begins = false;
            for (at, sample) in frame[..FADE_IN].iter_mut().enumerate() {
                *sample *= at as f32 / FADE_IN as f32;
            }
        }
        if packet.last {
            self.sound.extend_from_slice(&frame);
            self.finish();
        } else if excess > 0.015 {
            shorten(&frame, excess > 0.06, &mut self.sound);
        } else if excess < -0.005 {
            lengthen(&frame, excess < -0.03, &mut self.sound);
        } else {
            self.sound.extend_from_slice(&frame);
        }
    }

    /// Goes on for `samples` without a frame, and gives up after a while.
    fn make_up(&mut self, samples: usize) {
        if !self.unheard {
            let mut frame = [0.0; FRAME];
            self.decoder.conceal(&mut frame[..samples]);
            self.sound.extend_from_slice(&frame[..samples]);
        } else {
            self.sound.resize(self.sound.len() + samples, 0.0);
        }
        self.made_up += samples;
        if self.made_up >= MOST_MADE_UP {
            self.finish();
        }
    }

    /// The sound ends with what is there.
    fn finish(&mut self) {
        let from = self.sound.len().saturating_sub(FADE_OUT).max(self.played);
        let length = self.sound.len() - from;
        for (at, sample) in self.sound[from..].iter_mut().enumerate() {
            *sample *= 1.0 - (at + 1) as f32 / length as f32;
        }
        self.phase = Phase::Ending;
    }
}

const BINS: usize = 100;
/// Seconds.
const BIN: f64 = 0.005;
/// The share of the frames that must be there in time.
const IN_TIME: f32 = 0.97;
/// Frames the shares remember.
const MEMORY: f32 = 150.0;
/// How long the best arrival is remembered, in seconds.
const BEST_FOR: f64 = 3.0;
/// Added to what the frames need: the sound is made in steps, not continuously.
const MARGIN: f64 = 0.005;
/// Where so many of the frames get lost, it is worth waiting for the next frame and the copy in
/// it; and where so few do, no longer.
const MANY_LOST: f32 = 0.015;
const FEW_LOST: f32 = 0.004;
/// Most of the frames come within this share of the others.
const MOSTLY: f32 = 0.8;
/// Frames the share of the lost ones remembers: 5 seconds.
const LOSS_MEMORY: f32 = 250.0;

/// How unevenly the frames of a stream come.
#[derive(Debug)]
struct Delays {
    /// When the frames of the last seconds came, and what that says: the arrival less the time
    /// the frame's number stands for.
    recent: VecDeque<(f64, f64)>,
    /// The lowest of them: a frame that was not held up on its way.
    best: f64,
    /// How much later than that the frames came, as shares of all, in steps of [`BIN`].
    shares: [f32; BINS],
    /// Frames counted so far, up to the memory's length.
    counted: f32,
    /// The share of the frames that were lost, and whether to wait for their copies.
    lost: f32,
    copies: bool,
}

impl Default for Delays {
    fn default() -> Self {
        Delays {
            recent: VecDeque::with_capacity(200),
            best: 0.0,
            shares: [0.0; BINS],
            counted: 0.0,
            lost: 0.0,
            copies: false,
        }
    }
}

impl Delays {
    /// A talk begins.
    fn begin(&mut self, typical: f64) {
        self.recent.clear();
        if self.counted == 0.0 {
            self.shares[bin(typical)] = 1.0;
            self.counted = 1.0;
        }
    }

    fn arrived(&mut self, offset: f64, now: f64) {
        while self.recent.len() >= 200
            || self
                .recent
                .front()
                .is_some_and(|(at, _)| now - at > BEST_FOR)
        {
            self.recent.pop_front();
        }
        self.recent.push_back((now, offset));
        self.best = self
            .recent
            .iter()
            .fold(offset, |best, (_, offset)| best.min(*offset));
        self.counted = (self.counted + 1.0).min(MEMORY);
        let share = 1.0 / self.counted;
        for old in &mut self.shares {
            *old *= 1.0 - share;
        }
        self.shares[bin(offset - self.best)] += share;
    }

    /// Another frame was due, and is `lost` or not.
    fn due(&mut self, lost: bool) {
        self.lost += (f32::from(lost) - self.lost) / LOSS_MEMORY;
        self.copies = self.lost > if self.copies { FEW_LOST } else { MANY_LOST };
    }

    /// How long frames have to be held back, in seconds.
    fn target(&self) -> f64 {
        let all = self.come_within(IN_TIME);
        let copies = if self.copies {
            FRAME_SECONDS + self.come_within(MOSTLY)
        } else {
            0.0
        };
        all.max(copies) + MARGIN
    }

    /// How long after the best one this share of the frames came, in seconds.
    fn come_within(&self, share: f32) -> f64 {
        let mut late = 1.0 - share;
        for (at, share) in self.shares.iter().enumerate().rev() {
            late -= share;
            if late < 0.0 {
                return (at + 1) as f64 * BIN;
            }
        }
        BIN
    }
}

fn bin(delay: f64) -> usize {
    ((delay / BIN) as usize).min(BINS - 1)
}

/// The shortest and longest pitch period looked for: 400 and 80 Hz.
const SHORTEST: usize = RATE / 400;
const LONGEST: usize = RATE / 80;
/// Samples over which two periods blend: 5 ms.
const BLEND: usize = RATE / 200;

/// Adds the frame to `out` without one of its pitch periods. A sound without a pitch stays as it
/// is unless it `must` get shorter.
fn shorten(frame: &[f32; FRAME], must: bool, out: &mut Vec<f32>) {
    let Some(period) = period(frame, must) else {
        out.extend_from_slice(frame);
        return;
    };
    out.extend((0..BLEND).map(|at| {
        let blend = at as f32 / BLEND as f32;
        frame[at] * (1.0 - blend) + frame[at + period] * blend
    }));
    out.extend_from_slice(&frame[BLEND + period..]);
}

/// Adds the frame to `out` with one of its pitch periods twice.
fn lengthen(frame: &[f32; FRAME], must: bool, out: &mut Vec<f32>) {
    let Some(period) = period(frame, must) else {
        out.extend_from_slice(frame);
        return;
    };
    out.extend_from_slice(&frame[..period]);
    out.extend((0..BLEND).map(|at| {
        let blend = at as f32 / BLEND as f32;
        frame[at + period] * (1.0 - blend) + frame[at] * blend
    }));
    out.extend_from_slice(&frame[BLEND..]);
}

/// The distance after which the start of the frame repeats itself best, if it does.
fn period(frame: &[f32; FRAME], must: bool) -> Option<usize> {
    // How alike the start and the part `lag` later are: 1 = the same, whatever their loudness.
    let alike = |lag: usize, step: usize| {
        let (mut both, mut first, mut second) = (0.0f32, 1e-9f32, 1e-9f32);
        for at in (0..BLEND).step_by(step) {
            let (a, b) = (frame[at], frame[at + lag]);
            both += a * b;
            first += a * a;
            second += b * b;
        }
        both / (first * second).sqrt()
    };
    // Every fourth sample finds the place, all of them the exact one.
    let mut best = (f32::NEG_INFINITY, SHORTEST);
    for lag in (SHORTEST..=LONGEST).step_by(3) {
        let likeness = alike(lag, 4);
        if likeness > best.0 {
            best = (likeness, lag);
        }
    }
    let around = best.1.saturating_sub(2).max(SHORTEST)..=(best.1 + 2).min(LONGEST);
    best.0 = f32::NEG_INFINITY;
    for lag in around {
        let likeness = alike(lag, 1);
        if likeness > best.0 {
            best = (likeness, lag);
        }
    }
    let energy: f32 = frame.iter().map(|sample| sample * sample).sum();
    // Where it is nearly silent, any cut will do (about -56 dBFS).
    let silent = energy < FRAME as f32 * 2.5e-6;
    (must || silent || best.0 > 0.75).then_some(best.1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{unpacked, Encoder};
    use crate::testing::{chord, delay, largest_bend, level_db, MadeUpVoice, Noise};

    const BLOCK: usize = RATE / 100;
    const NEARBY: About = About {
        kind: Kind::Nearby,
        group: 0,
        whisper: false,
        range: 48,
        position: None,
    };

    /// A frame on its way.
    #[derive(Debug, Clone)]
    struct Arrival {
        at: f64,
        sequence: u16,
        last: bool,
        opus: Vec<u8>,
    }

    /// Packs a talk that begins at `start`. Every frame arrives as soon as it is complete.
    fn pack(sound: &[f32], start: f64, first: u16) -> Vec<Arrival> {
        let mut encoder = Encoder::new().expect("an encoder");
        encoder.set_limits(40, 400);
        encoder.set_lossy(true);
        let (frames, _) = sound.as_chunks::<FRAME>();
        frames
            .iter()
            .enumerate()
            .map(|(at, frame)| Arrival {
                at: start + (at + 1) as f64 * FRAME_SECONDS,
                sequence: first.wrapping_add(at as u16),
                last: at + 1 == frames.len(),
                opus: encoder.encode(frame).to_vec(),
            })
            .collect()
    }

    /// What a stream plays of these frames from the time 0 on.
    fn play(stream: &mut Stream, arrivals: &[Arrival], seconds: f64, typical: f64) -> Vec<f32> {
        let mut arrivals: Vec<&Arrival> = arrivals.iter().collect();
        arrivals.sort_by(|a, b| a.at.total_cmp(&b.at));
        let mut arrivals = arrivals.into_iter().peekable();
        let mut heard = Vec::new();
        for block in 0..(seconds * 100.0).round() as u32 {
            let now = f64::from(block) * 0.01;
            while let Some(frame) = arrivals.next_if(|frame| frame.at <= now + 1e-9) {
                stream.push(
                    frame.sequence,
                    NEARBY,
                    frame.last,
                    &frame.opus,
                    frame.at,
                    typical,
                );
            }
            let mut out = [9.0; BLOCK];
            let sounds = stream.pull(&mut out, now);
            assert!(sounds || out.iter().all(|sample| *sample == 0.0));
            heard.extend(out);
        }
        heard
    }

    /// The sound of these frames as it would be without a network.
    fn whole(arrivals: &[Arrival]) -> Vec<f32> {
        unpacked(arrivals.iter().map(|frame| &frame.opus))
    }

    fn stream() -> Stream {
        Stream::new().expect("a stream")
    }

    #[test]
    fn even_frames_are_hardly_held_back() {
        let said = MadeUpVoice::new(1).speak(4.0);
        let frames = pack(&said, 0.0, 65_500);
        let mut stream = stream();
        let heard = play(&mut stream, &frames, 5.0, 0.0);
        let counts = stream.counts();
        assert_eq!((counts.played, counts.lost, counts.late), (200, 0, 0));
        assert_eq!(counts.waited, 0);
        assert!(stream.is_idle());
        // 20 ms for the frame and 10 for the stream, and nothing happens to the sound.
        let (ms, likeness) = delay(&whole(&frames), &heard, 0.5, 3.0, 200.0);
        assert!(
            (ms - 30.0).abs() < 0.2 && likeness > 0.999,
            "{ms} {likeness}"
        );
        // The codec itself needs 6.5 ms.
        let (ms, _) = delay(&said, &heard, 0.5, 3.0, 200.0);
        assert!((35.0..38.0).contains(&ms), "{ms}");
    }

    #[test]
    fn uneven_frames_are_held_back_as_long_as_they_need() {
        let said = MadeUpVoice::new(2).speak(20.0);
        let mut noise = Noise::new(3);
        let mut frames = pack(&said, 0.0, 0);
        for frame in &mut frames {
            frame.at += f64::from(noise.between(0.0, 0.03));
        }
        let mut stream = stream();
        let heard = play(&mut stream, &frames, 21.0, 0.02);
        let counts = stream.counts();
        assert_eq!(counts.lost, 0, "{counts:?}");
        assert!(counts.waited < 40, "{counts:?} of 2000");
        assert!(
            (0.025..0.045).contains(&stream.target()),
            "{}",
            stream.target()
        );
        let (ms, likeness) = delay(&said, &heard, 14.0, 5.0, 200.0);
        assert!((50.0..85.0).contains(&ms), "{ms} {likeness}");
    }

    #[test]
    fn lumps_every_50_ms_play_without_gaps() {
        let said = MadeUpVoice::new(3).speak(15.0);
        let mut frames = pack(&said, 0.0, 0);
        for frame in &mut frames {
            frame.at = (frame.at / 0.05 - 1e-6).ceil() * 0.05;
        }
        let mut stream = stream();
        let heard = play(&mut stream, &frames, 16.0, 0.06);
        let counts = stream.counts();
        assert_eq!((counts.lost, counts.waited), (0, 0), "{counts:?}");
        let (ms, likeness) = delay(&said, &heard, 10.0, 4.0, 200.0);
        assert!((50.0..100.0).contains(&ms), "{ms} {likeness}");
    }

    #[test]
    fn lost_frames_leave_no_holes() {
        let said = chord(10 * RATE);
        let frames = pack(&said, 0.0, 0);
        let mut noise = Noise::new(5);
        let some: Vec<Arrival> = frames
            .iter()
            .filter(|_| noise.share() > 0.1)
            .cloned()
            .collect();
        let mut stream = stream();
        let heard = play(&mut stream, &some, 11.0, 0.0);
        let counts = stream.counts();
        assert_eq!(counts.played as usize, some.len());
        assert_eq!(counts.lost as usize, frames.len() - some.len());
        let usual = level_db(&said);
        let levels: Vec<f32> = heard[RATE / 10..9 * RATE]
            .chunks(BLOCK)
            .map(|piece| level_db(piece) - usual)
            .collect();
        let (least, most) = levels
            .iter()
            .fold((0.0f32, 0.0f32), |(least, most), level| {
                (least.min(*level), most.max(*level))
            });
        // A tone has no copies (they are for speech), and what is made up gets softer with every
        // frame that is missing in a row, but there is never nothing.
        assert!(least > -20.0 && most < 3.0, "{least} to {most} dB");
    }

    #[test]
    fn where_frames_get_lost_their_copies_replace_them() {
        let said = MadeUpVoice::new(3).speak(14.0);
        let frames = pack(&said, 0.0, 0);
        let mut noise = Noise::new(6);
        let some: Vec<Arrival> = frames
            .iter()
            .filter(|_| noise.share() > 0.05)
            .cloned()
            .collect();
        let mut stream = stream();
        assert!(stream.target() < 0.015);
        let heard = play(&mut stream, &some, 15.0, 0.0);
        assert!(
            (0.025..0.045).contains(&stream.target()),
            "{}",
            stream.target()
        );
        let whole = whole(&frames);
        let (ms, likeness) = delay(&whole, &heard, 8.0, 5.0, 200.0);
        assert!(
            (43.0..70.0).contains(&ms) && likeness > 0.9,
            "{ms} {likeness}"
        );
        // Without a loss nothing is held back for it.
        let mut stream = Stream::new().expect("a stream");
        play(&mut stream, &frames, 15.0, 0.0);
        assert!(stream.target() < 0.015);
    }

    #[test]
    fn nothing_clicks() {
        let said = chord(6 * RATE);
        // Without anything happening, for comparison.
        let calm = play(&mut stream(), &pack(&said, 0.0, 0), 6.5, 0.0);
        let usual = largest_bend(&calm[RATE / 2..5 * RATE]);
        assert!(usual < 0.01, "{usual}");
        for run in 0..8u64 {
            let mut noise = Noise::new(run);
            let late = noise.between(0.0, 0.08);
            let mut frames = pack(&said[..4 * RATE], 0.0, 0);
            // A second talk right after a pause.
            frames.extend(pack(&said[..2 * RATE], 4.3, 200));
            frames.retain(|_| noise.share() > 0.04);
            for frame in &mut frames {
                frame.at += f64::from(noise.between(0.0, late));
            }
            let mut stream = stream();
            let heard = play(&mut stream, &frames, 7.5, 0.02);
            let bend = largest_bend(&heard);
            assert!(bend < 0.03, "run {run}: {bend}, {:?}", stream.counts());
        }
    }

    #[test]
    fn a_talk_that_just_stops_fades_out() {
        let said = chord(2 * RATE);
        let mut frames = pack(&said, 0.0, 0);
        frames.truncate(50);
        let mut stream = stream();
        let heard = play(&mut stream, &frames, 3.0, 0.0);
        assert!(stream.is_idle());
        assert!(largest_bend(&heard) < 0.03);
        assert!(level_db(&heard[RATE + RATE / 5..]) < -150.0);
        // It goes on where it was, and is heard at once.
        let more: Vec<Arrival> = pack(&said, 1.0, 50);
        let heard = play(&mut stream, &more, 3.5, 0.0);
        assert!(level_db(&heard[RATE + RATE / 10..RATE + RATE / 5]) > -30.0);
    }

    #[test]
    fn after_a_pause_of_the_connection_it_catches_up() {
        let said = MadeUpVoice::new(4).speak(12.0);
        let mut frames = pack(&said, 0.0, 0);
        for frame in &mut frames {
            if (3.0..4.0).contains(&frame.at) {
                frame.at = 4.0;
            }
        }
        let mut stream = stream();
        let heard = play(&mut stream, &frames, 13.0, 0.0);
        // Most of the second is left out, not played a second late.
        assert!(stream.counts().lost > 20, "{:?}", stream.counts());
        let (ms, likeness) = delay(&whole(&frames), &heard, 8.0, 3.0, 1200.0);
        assert!(ms < 75.0 && likeness > 0.8, "{ms} {likeness}");
    }

    #[test]
    fn a_frame_that_nobody_hears_is_not_unpacked_and_costs_nothing() {
        let said = chord(4 * RATE);
        let frames = pack(&said, 0.0, 0);
        let mut stream = stream();
        for frame in &frames[..100] {
            stream.push(
                frame.sequence,
                NEARBY,
                frame.last,
                &frame.opus,
                frame.at,
                0.0,
            );
            for half in 0..2 {
                stream.pass(BLOCK, frame.at + f64::from(half) * 0.01);
            }
        }
        // Then it is heard in the middle of its words.
        let mut heard = Vec::new();
        for frame in &frames[100..] {
            stream.push(
                frame.sequence,
                NEARBY,
                frame.last,
                &frame.opus,
                frame.at,
                0.0,
            );
            for half in 0..2 {
                let mut out = [0.0; BLOCK];
                stream.pull(&mut out, frame.at + f64::from(half) * 0.01);
                heard.extend(out);
            }
        }
        assert_eq!(stream.counts().played, 200);
        assert!(largest_bend(&heard) < 0.03, "{}", largest_bend(&heard));
        assert!((level_db(&heard[RATE / 4..RATE]) - level_db(&said)).abs() < 1.5);
    }

    #[test]
    fn whoever_keeps_the_frames_gets_every_one_with_its_time() {
        let said = MadeUpVoice::new(5).speak(6.0);
        let mut noise = Noise::new(9);
        let mut frames = pack(&said, 0.0, 65_400);
        for frame in &mut frames {
            frame.at += f64::from(noise.between(0.0, 0.02));
        }
        let mut stream = stream();
        stream.keep(true);
        let heard = play(&mut stream, &frames, 7.0, 0.0);
        let taken: Vec<Taken> = stream.taken().collect();
        assert_eq!(taken.len(), 300);
        for (taken, frame) in taken.iter().zip(&frames) {
            assert_eq!(taken.sequence, frame.sequence);
            assert_eq!((taken.last, &taken.opus), (frame.last, &frame.opus));
            assert!(taken.at + 1e-9 >= frame.at, "not before it came");
        }
        // Played by those times, it is the same sound again.
        let again: Vec<Arrival> = taken
            .iter()
            .map(|taken| Arrival {
                at: taken.at - 0.01,
                sequence: taken.sequence,
                last: taken.last,
                opus: taken.opus.clone(),
            })
            .collect();
        let copy = play(&mut Stream::new().expect("a stream"), &again, 7.0, 0.0);
        let whole = whole(&frames);
        let (ms, _) = delay(&whole, &heard, 3.0, 2.5, 200.0);
        let (copy_ms, likeness) = delay(&whole, &copy, 3.0, 2.5, 200.0);
        assert!(
            (ms - copy_ms).abs() < 20.0 && likeness > 0.8,
            "{ms} {copy_ms} {likeness}"
        );
    }

    #[test]
    fn whatever_comes_it_stays_whole_and_small() {
        let good = pack(&MadeUpVoice::new(6).speak(2.0), 0.0, 0);
        for run in 0..6u64 {
            let mut noise = Noise::new(100 + run);
            let mut stream = stream();
            let mut now = 0.0;
            let mut sequence = 0u16;
            for _ in 0..4000 {
                for _ in 0..(noise.share() * 3.0) as u32 {
                    sequence = if noise.share() < 0.05 {
                        (noise.share() * 65_535.0) as u16
                    } else {
                        sequence.wrapping_add((noise.share() * 4.0) as u16)
                    };
                    let mut opus = good[(noise.share() * 99.0) as usize].opus.clone();
                    if noise.share() < 0.3 {
                        opus.truncate((noise.share() * 90.0) as usize);
                        for byte in &mut opus {
                            if noise.share() < 0.2 {
                                *byte = (noise.share() * 255.0) as u8;
                            }
                        }
                    }
                    let last = noise.share() < 0.05;
                    let typical = f64::from(noise.between(0.0, 0.1));
                    stream.push(sequence, NEARBY, last, &opus, now, typical);
                }
                assert!(stream.packets.len() <= MOST_HELD);
                let mut out = [0.0; BLOCK];
                if noise.share() < 0.2 {
                    stream.pass(BLOCK, now);
                } else {
                    stream.pull(&mut out, now);
                }
                assert!(out.iter().all(|sample| sample.abs() <= 1.5));
                assert!(stream.sound.len() < 40 * FRAME, "{}", stream.sound.len());
                now += if noise.share() < 0.01 { 3.0 } else { 0.01 };
            }
        }
    }

    #[test]
    fn a_period_more_or_less_keeps_the_pitch() {
        let sound = chord(FRAME);
        let frame: [f32; FRAME] = sound.try_into().expect("a frame");
        let mut shorter = Vec::new();
        shorten(&frame, false, &mut shorter);
        let mut longer = Vec::new();
        lengthen(&frame, false, &mut longer);
        // 130 Hz: a period of 369 samples.
        assert!(
            (FRAME - shorter.len()).abs_diff(369) < 5,
            "{}",
            shorter.len()
        );
        assert!((longer.len() - FRAME).abs_diff(369) < 5, "{}", longer.len());
        assert!(largest_bend(&shorter) < 0.004, "{}", largest_bend(&shorter));
        assert!(largest_bend(&longer) < 0.004, "{}", largest_bend(&longer));
        assert_eq!((shorter[0], longer[0]), (frame[0], frame[0]));
        assert_eq!(shorter.last(), frame.last());
        assert_eq!(longer.last(), frame.last());
        // A hiss has no period: it stays, unless it has to go.
        let mut noise = Noise::new(1);
        let hiss: [f32; FRAME] = std::array::from_fn(|_| noise.sample() * 0.3);
        let mut same = Vec::new();
        shorten(&hiss, false, &mut same);
        assert_eq!(same, hiss);
        same.clear();
        shorten(&hiss, true, &mut same);
        assert!(same.len() < FRAME);
    }
}
