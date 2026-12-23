//! Voices for replays: what a recorder gets of a running voice chat.

use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Weak};
use std::time::Instant;

use uuid::Uuid;

use crate::wire::Kind;

/// 20 ms of somebody's voice, as a replay keeps it and [`crate::Playback`] plays it.
#[derive(Debug, Clone, PartialEq)]
pub struct KeptFrame {
    /// When its sound begins: for the others when the player hears it, for the player's own voice
    /// when they said it.
    pub at: Instant,
    /// The player's own voice. Then `account` and `name` are empty: the game knows them.
    pub own: bool,
    /// The speaker's voice id in this session, 0 for sound a plugin plays (or for an announcer
    /// whom the player can't see).
    pub speaker: u16,
    /// The speaker's account.
    pub account: Option<Uuid>,
    /// The speaker's name; may be empty.
    pub name: Arc<str>,
    /// Grows by one with every frame of the speaker; a gap is a frame that was lost.
    pub sequence: u16,
    /// Why it is heard. The player's own voice is [`Kind::Nearby`] when it went to the players
    /// nearby, also if it went to a group as well.
    pub kind: Kind,
    /// The speaker whispers.
    pub whisper: bool,
    /// The last frame of a talk; its Opus packet may be empty.
    pub last: bool,
    /// The group, 0 for none.
    pub group: u16,
    /// The group's name; empty for none.
    pub group_name: Arc<str>,
    /// How far the voice carries, in blocks; 0 where distance does not matter.
    pub range: u8,
    /// Where the voice comes from, if the server said so.
    pub position: Option<[f32; 3]>,
    /// The Opus packet: 48 kHz, mono, 20 ms.
    pub opus: Vec<u8>,
}

/// Whose voices a recorder wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeepVoices {
    /// Only the player's own.
    Own,
    /// The player's own and everybody's whom they hear.
    Everybody,
}

/// The recorder's end: the frames since [`crate::VoiceChat::keep_voices`] was called. It works on
/// any thread. Dropping it ends the recording.
#[derive(Debug)]
pub struct KeptVoices {
    frames: Receiver<KeptFrame>,
    /// As long as this lives, somebody records.
    _alive: Arc<()>,
    /// As long as this lives, there is a voice chat that could hand over more.
    chat: Weak<()>,
}

/// Frames that wait for the recorder: some five seconds of a crowd. What does not fit is lost.
const WAITING: usize = 4096;

impl KeptVoices {
    /// The next frame, if there is one. Never waits.
    #[must_use]
    pub fn take(&self) -> Option<KeptFrame> {
        self.frames.try_recv().ok()
    }

    /// Whether the voice chat it came from is gone, or has another recorder now: what was not
    /// taken yet is all that comes.
    #[must_use]
    pub fn is_over(&self) -> bool {
        self.chat.strong_count() == 0
    }
}

/// The voice chat's end.
#[derive(Debug, Clone)]
pub(crate) struct Keeping {
    frames: SyncSender<KeptFrame>,
    alive: Weak<()>,
    _chat: Arc<()>,
    pub(crate) whose: KeepVoices,
}

impl Keeping {
    pub(crate) fn new(whose: KeepVoices) -> (Keeping, KeptVoices) {
        let (sender, frames) = sync_channel(WAITING);
        let alive = Arc::new(());
        let chat = Arc::new(());
        let kept = KeptVoices {
            frames,
            _alive: Arc::clone(&alive),
            chat: Arc::downgrade(&chat),
        };
        let keeping = Keeping {
            frames: sender,
            alive: Arc::downgrade(&alive),
            _chat: chat,
            whose,
        };
        (keeping, kept)
    }

    /// Whether the recorder is still there.
    pub(crate) fn is_wanted(&self) -> bool {
        self.alive.strong_count() > 0
    }

    pub(crate) fn hand_over(&self, frame: KeptFrame) {
        let _ = self.frames.try_send(frame);
    }
}
