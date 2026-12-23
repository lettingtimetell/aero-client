//! Turns the voices of a replay into sound, in blocks of 10 ms on the replay's clock.
//!
//! [`VoicePlayer`] feeds the frames of a [`ReplayVoices`] to [`mc_voice::Playback`], which is
//! the chain live voices go through. Its blocks lie on a grid that begins at replay time 0, so
//! two exports of the same stretch, or an export and a longer one around it, are made of the same
//! blocks.
//!
//! Sound that begins in the middle of a talk would begin softly, and without the echo of what was
//! said before. So [`VoicePlayer::begin`] starts some seconds earlier and throws those away. That
//! is a few milliseconds of work, and none where nobody spoke.

use mc_voice::acoustics::Scene;
use mc_voice::{Falloff, Kind, Person, Playback, PlaybackFrame, Rendered, SoundSettings};

use mc_replay::voice::Reason;

use super::{ReplayVoices, VoiceRecords};

/// Samples per second of everything here.
pub(crate) const RATE: u32 = Playback::RATE;
/// Samples of a block.
pub(crate) const BLOCK: usize = Playback::BLOCK;
/// A block in microseconds.
pub(crate) const BLOCK_US: i64 = 10_000;
/// How many blocks before their time the frames are handed over: the mixer wants them 10 ms
/// before, and looks for frames that follow a lost one.
const AHEAD: i64 = 4;

/// How much is played and thrown away before the first block that is wanted.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RunUp {
    /// At most this many blocks.
    blocks: i64,
    /// And no more than this many frames, all voices together.
    frames: usize,
}

impl RunUp {
    /// For a viewer who jumps: a second and more of what was said before, but never so much work
    /// that the picture stops for it.
    pub(crate) const VIEWER: RunUp = RunUp {
        blocks: 250,
        frames: 250,
    };
    /// For a video: everything before that could still matter.
    pub(crate) const EXPORT: RunUp = RunUp {
        blocks: 1_000,
        frames: usize::MAX,
    };

    /// How much replay time it reaches back at most, in microseconds.
    pub(crate) fn micros(self) -> i64 {
        // The block it begins with, and the one it is counted from.
        (self.blocks + 1) * BLOCK_US
    }
}

/// The block that `time` (µs) falls into.
pub(crate) fn block_of(time: i64) -> i64 {
    time.div_euclid(BLOCK_US)
}

/// Plays the voices of a replay block by block.
pub(crate) struct VoicePlayer {
    playback: Playback,
    /// The next block, counted from replay time 0.
    block: i64,
    /// The next frame of the list that was not handed over yet.
    next: usize,
    /// Where everybody is, until told otherwise.
    scene: Scene,
}

impl std::fmt::Debug for VoicePlayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoicePlayer")
            .field("block", &self.block)
            .field("next", &self.next)
            .finish_non_exhaustive()
    }
}

impl VoicePlayer {
    /// A player for `voices`, which begins with [`VoicePlayer::begin`].
    pub(crate) fn new(voices: &ReplayVoices, sound: &SoundSettings) -> VoicePlayer {
        let mut playback = Playback::new();
        playback.set_falloff(if voices.rules().linear {
            Falloff::Linear
        } else {
            Falloff::Natural
        });
        playback.set_settings(sound);
        VoicePlayer {
            playback,
            block: 0,
            next: 0,
            scene: Scene::default(),
        }
    }

    /// How the voices are to sound (the voice chat's own settings).
    pub(crate) fn set_sound(&mut self, sound: &SoundSettings) {
        self.playback.set_settings(sound);
    }

    /// The volume of a speaker, and whether they are muted.
    pub(crate) fn set_person(&mut self, speaker: u16, person: Person) {
        self.playback.set_voice(speaker, person);
    }

    /// Where the ears and the speakers are from the next block on.
    pub(crate) fn set_scene(&mut self, scene: &Scene) {
        self.scene.clone_from(scene);
    }

    /// Jump: the next block is `block`, as it sounds after the `run_up` before it.
    pub(crate) fn begin(
        &mut self,
        voices: &ReplayVoices,
        records: &impl VoiceRecords,
        block: i64,
        run_up: RunUp,
        each_voice: bool,
    ) {
        let first = voices.first_from((block - run_up.blocks) * BLOCK_US);
        let end = voices.first_from(block * BLOCK_US);
        let first = first.max(end.saturating_sub(run_up.frames));
        // Nothing sounds before the first frame.
        let from = match voices.time_of(first) {
            Some(at) if at < block * BLOCK_US => block_of(at),
            _ => block,
        };
        self.playback.reset(from as f64 / 100.0);
        self.block = from;
        self.next = first;
        while self.block < block {
            self.render(voices, records, each_voice);
        }
    }

    /// The number of the next block: it begins at this many times 10 ms of replay time.
    pub(crate) fn next_block(&self) -> i64 {
        self.block
    }

    /// The next 10 ms, on request with every voice alone as well.
    pub(crate) fn render(
        &mut self,
        voices: &ReplayVoices,
        records: &impl VoiceRecords,
        each_voice: bool,
    ) -> &Rendered {
        let until = (self.block + AHEAD) * BLOCK_US;
        while voices.time_of(self.next).is_some_and(|at| at < until) {
            if let Some(kept) = voices.frame(records, self.next) {
                let frame = &kept.frame;
                self.playback.feed(
                    kept.at as f64 / 1e6,
                    &PlaybackFrame {
                        voice: kept.speaker,
                        sequence: kept.sequence,
                        kind: match frame.reason {
                            Reason::Nearby => Kind::Nearby,
                            Reason::Group => Kind::Group,
                            Reason::Announcement => Kind::Announcement,
                        },
                        whisper: frame.whisper,
                        last: frame.last,
                        group: frame.group,
                        range: frame.range,
                        position: frame.position,
                        opus: frame.packet,
                    },
                );
            }
            self.next += 1;
        }
        // Again for every block: whoever began to speak a block ago gets their place with it.
        self.playback.set_scene(&self.scene);
        self.block += 1;
        self.playback.render_block(each_voice)
    }
}
