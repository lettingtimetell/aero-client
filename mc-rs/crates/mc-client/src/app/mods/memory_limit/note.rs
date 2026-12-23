//! `<gameDir>/memory-limit.txt`: what a game that ran out of the memory it may use leaves for the
//! next start.
//!
//! The watch thread writes it when the game comes close to its cap, where a refused allocation can
//! end the process without another word, and when the game closes itself. It is gone again once the
//! memory has recovered, the game has ended in another way or the player has read why, so a start
//! that finds it can tell the player why the last game ended.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use mc_render::memory_limit::in_words;
use mc_ui::screens::aero_title::update_notice::{NoticeButton, NoticeView};

use super::rules::Reason;

/// The file, in the game folder.
pub(super) const FILE: &str = "memory-limit.txt";

/// What the file says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Entry {
    /// The game closed itself, rather than being close to its cap when it ended.
    pub closed: bool,
    pub reason: Reason,
    /// What the game used and what it was allowed, in bytes.
    pub used: u64,
    pub limit: u64,
}

impl Entry {
    fn text(&self) -> String {
        let state = if self.closed { "closed" } else { "near" };
        let reason = match self.reason {
            Reason::Limit => "limit",
            Reason::PcFull => "pc",
        };
        format!(
            "state={state}\nreason={reason}\nused={}\nlimit={}\n",
            self.used, self.limit
        )
    }

    /// `None` for anything but a file this game wrote whole.
    fn parse(text: &str) -> Option<Self> {
        let value = |key: &str| {
            text.lines()
                .find_map(|line| line.trim().strip_prefix(key)?.strip_prefix('='))
        };
        Some(Self {
            closed: match value("state")? {
                "closed" => true,
                "near" => false,
                _ => return None,
            },
            reason: match value("reason")? {
                "limit" => Reason::Limit,
                "pc" => Reason::PcFull,
                _ => return None,
            },
            used: value("used")?.parse().ok()?,
            limit: value("limit")?.parse().ok()?,
        })
    }

    /// What was in use and what was allowed, in a sentence or two.
    pub(super) fn sentence(&self) -> String {
        let used = in_words(self.used);
        match self.reason {
            Reason::Limit => format!(
                "It was using {used} of memory and the limit is {}.",
                in_words(self.limit)
            ),
            Reason::PcFull => {
                format!("It was using {used} and your PC was running out of memory.")
            }
        }
    }

    /// The title screen's card in the next game.
    pub(super) fn card(&self) -> NoticeView {
        let title = if self.closed {
            "Aero closed itself last time"
        } else {
            "Aero ran out of memory last time"
        };
        NoticeView {
            title: title.to_owned(),
            detail: self.sentence(),
            progress: false,
            buttons: vec![NoticeButton::Ok],
        }
    }

    /// The message right after a game that closed itself.
    pub(super) fn message(&self) -> String {
        format!(
            "Aero Client closed itself to protect your PC.\n\n{}\n\nIf this keeps happening, send \
             latest-launch.log when you ask for help.",
            self.sentence()
        )
    }
}

/// Take the file in `game_dir` away: the player knows what it says.
pub(super) fn forget(game_dir: &Path) {
    if let Err(error) = std::fs::remove_file(game_dir.join(FILE)) {
        tracing::warn!(%error, "could not remove {FILE}");
    }
}

/// The file, while this game keeps one.
#[derive(Debug, Default)]
pub(super) struct Note {
    /// `None`: a test or a tool, which writes nothing.
    path: Option<PathBuf>,
    /// What this game wrote.
    written: Mutex<Option<Entry>>,
}

impl Note {
    /// Keep the file in `game_dir` from now on; what the last game left there, which is taken away.
    pub(super) fn open(game_dir: &Path) -> (Self, Option<Entry>) {
        let path = game_dir.join(FILE);
        let found = std::fs::read_to_string(&path).ok();
        if found.is_some() {
            let _ = std::fs::remove_file(&path);
        }
        let note = Self {
            path: Some(path),
            written: Mutex::default(),
        };
        (note, found.as_deref().and_then(Entry::parse))
    }

    /// Write `entry` for the next start.
    pub(super) fn write(&self, entry: Entry) {
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(path) = self.path.as_ref().filter(|_| *written != Some(entry)) else {
            return;
        };
        match std::fs::write(path, entry.text()) {
            Ok(()) => *written = Some(entry),
            Err(error) => tracing::warn!(%error, "could not write {FILE}"),
        }
    }

    /// Take away what this game wrote: it is no longer true.
    pub(super) fn remove(&self) {
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(path) = self.path.as_ref().filter(|_| written.take().is_some()) {
            if let Err(error) = std::fs::remove_file(path) {
                tracing::warn!(%error, "could not remove {FILE}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_render::memory_limit::{GIB, MIB};

    const NEAR: Entry = Entry {
        closed: false,
        reason: Reason::Limit,
        used: 15 * GIB,
        limit: 12 * GIB,
    };

    /// What a game leaves, the next start reads once.
    #[test]
    fn the_next_start_learns_what_happened_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (note, found) = Note::open(dir.path());
        assert_eq!(found, None);
        note.write(NEAR);
        let closed = Entry {
            closed: true,
            reason: Reason::PcFull,
            used: 5325 * MIB,
            limit: 7 * GIB,
        };
        note.write(closed);
        drop(note);

        let (_, found) = Note::open(dir.path());
        assert_eq!(found, Some(closed));
        assert_eq!(Note::open(dir.path()).1, None, "told once");
    }

    /// Memory that recovers takes the note away; a damaged file says nothing.
    #[test]
    fn a_recovered_game_and_a_damaged_file_leave_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (note, _) = Note::open(dir.path());
        note.write(NEAR);
        note.remove();
        note.remove();
        assert!(!dir.path().join(FILE).exists());

        for damaged in ["", "state=near\nreason=limit\nused=12", "state=what\n"] {
            std::fs::write(dir.path().join(FILE), damaged).expect("write");
            assert_eq!(Note::open(dir.path()).1, None, "{damaged:?}");
            assert!(!dir.path().join(FILE).exists());
        }
        Note::default().write(NEAR);
    }

    #[test]
    fn the_texts_name_the_figures() {
        let card = NEAR.card();
        assert_eq!(card.title, "Aero ran out of memory last time");
        assert_eq!(
            card.detail,
            "It was using 15 GB of memory and the limit is 12 GB."
        );
        let closed = Entry {
            closed: true,
            reason: Reason::PcFull,
            ..NEAR
        };
        assert_eq!(closed.card().title, "Aero closed itself last time");
        assert!(closed
            .message()
            .contains("It was using 15 GB and your PC was running out of memory."));
    }
}
