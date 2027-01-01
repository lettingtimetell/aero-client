//! The way back from selected resource packs that end every start.
//!
//! A pack that causes an error while the game loads is dropped there and then
//! (`GameAssets::revert_to_default_packs`). One that ends the whole process (no memory left, a
//! crash inside the graphics driver) leaves nothing that could react to it: the packs stay
//! selected in `options.txt`, and every later start would load them and end the same way.
//!
//! So a start with resource packs selected writes [`START_CHECK_FILE`] before it reads them: how
//! many starts in a row got no further with this selection, and the selection. The file goes
//! away once the game has run loaded for [`START_CHECK_SETTLE`], or closes normally. After
//! [`FAILED_STARTS`] such starts the next one runs with the default packs, and the selection is
//! cleared, as vanilla clears it for packs it cannot load.

use std::path::{Path, PathBuf};
use std::time::Instant;

use mc_render::settings::GameSettings;

use crate::app::driver::mods::graphics_api::START_CHECK_SETTLE;

/// The check's file, in the game folder.
const START_CHECK_FILE: &str = "resource-packs-start.txt";

/// How many starts in a row must end while loading before the packs are dropped. More than one:
/// a power cut or a game closed from the task manager says nothing about the packs. One more
/// than two: a graphics API that fails at the start is switched after the first failure.
const FAILED_STARTS: u32 = 3;

/// This start's check; empty without selected packs, and once the start has worked.
#[derive(Debug, Default)]
pub(crate) struct PackStartCheck {
    file: Option<PathBuf>,
    /// When the first frame after the load was drawn.
    loaded_since: Option<Instant>,
}

impl PackStartCheck {
    /// Before the selected packs are read. `true` when the starts before this one all ended while
    /// loading this selection: it is cleared in `settings`, for the caller to save.
    pub(crate) fn before_start(game_dir: &Path, settings: &mut GameSettings) -> (Self, bool) {
        let file = game_dir.join(START_CHECK_FILE);
        if settings.resource_packs.is_empty() {
            let _ = std::fs::remove_file(&file);
            return (Self::default(), false);
        }
        let selection = selection_line(settings);
        let failed = std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| failed_starts(&text, &selection))
            .unwrap_or(0);
        if failed >= FAILED_STARTS {
            tracing::warn!(
                packs = ?settings.resource_packs,
                failed,
                "the last starts all ended while loading these resource packs; starting without them"
            );
            clear_selection(settings);
            let _ = std::fs::remove_file(&file);
            return (Self::default(), true);
        }
        if let Err(error) = std::fs::write(&file, format!("{}\n{selection}\n", failed + 1)) {
            tracing::warn!(%error, "could not write the resource packs' start check");
            return (Self::default(), false);
        }
        let check = Self {
            file: Some(file),
            loaded_since: None,
        };
        (check, false)
    }

    /// A frame drawn with nothing loading.
    pub(crate) fn frame_loaded(&mut self) {
        if self.file.is_none() {
            return;
        }
        let since = *self.loaded_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= START_CHECK_SETTLE {
            self.confirmed();
        }
    }

    /// The packs did not end this start.
    pub(crate) fn confirmed(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// java: what `Minecraft.refreshResources` clears for packs it could not load.
pub(crate) fn clear_selection(settings: &mut GameSettings) {
    settings.resource_packs.clear();
    settings.incompatible_resource_packs.clear();
}

/// The selection as one line (JSON escapes a line break in a name).
fn selection_line(settings: &GameSettings) -> String {
    serde_json::to_string(&settings.resource_packs).unwrap_or_default()
}

/// How many starts in a row `text` counts for `selection`; `None` for another selection's file
/// or a damaged one.
fn failed_starts(text: &str, selection: &str) -> Option<u32> {
    let (count, rest) = text.split_once('\n')?;
    (rest.trim_end_matches(['\r', '\n']) == selection)
        .then(|| count.trim().parse().ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected(packs: &[&str]) -> GameSettings {
        GameSettings {
            resource_packs: packs.iter().map(|&pack| pack.to_owned()).collect(),
            incompatible_resource_packs: packs.iter().map(|&pack| pack.to_owned()).collect(),
            ..GameSettings::default()
        }
    }

    /// Starts that never get past the load, as a process that ends there leaves them.
    fn dies_while_loading(dir: &Path, packs: &[&str]) -> bool {
        let mut settings = selected(packs);
        let (_check, dropped) = PackStartCheck::before_start(dir, &mut settings);
        assert_eq!(dropped, settings.resource_packs.is_empty());
        assert_eq!(dropped, settings.incompatible_resource_packs.is_empty());
        dropped
    }

    #[test]
    fn packs_that_end_every_start_are_dropped_after_three() {
        let dir = tempfile::tempdir().expect("tempdir");
        for _ in 0..FAILED_STARTS {
            assert!(!dies_while_loading(dir.path(), &["Heavy.zip", "a\nb"]));
        }
        assert!(dies_while_loading(dir.path(), &["Heavy.zip", "a\nb"]));
        assert!(!dir.path().join(START_CHECK_FILE).exists());
        // Selected again by the player: it gets its three starts again.
        assert!(!dies_while_loading(dir.path(), &["Heavy.zip", "a\nb"]));
    }

    #[test]
    fn a_start_that_worked_or_other_packs_begin_the_count_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        for _ in 1..FAILED_STARTS {
            assert!(!dies_while_loading(dir.path(), &["Heavy.zip"]));
        }
        let mut settings = selected(&["Heavy.zip"]);
        let (mut check, dropped) = PackStartCheck::before_start(dir.path(), &mut settings);
        assert!(!dropped);
        check.frame_loaded();
        assert!(
            dir.path().join(START_CHECK_FILE).exists(),
            "one frame is not a start that worked"
        );
        check.loaded_since = Instant::now().checked_sub(START_CHECK_SETTLE);
        check.frame_loaded();
        assert!(!dir.path().join(START_CHECK_FILE).exists());

        for _ in 0..FAILED_STARTS {
            assert!(!dies_while_loading(dir.path(), &["Heavy.zip"]));
        }
        assert!(!dies_while_loading(dir.path(), &["Other.zip"]));
        std::fs::write(dir.path().join(START_CHECK_FILE), "not a count").expect("write");
        assert!(!dies_while_loading(dir.path(), &["Other.zip"]));
    }

    #[test]
    fn without_packs_there_is_no_check() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(!dies_while_loading(dir.path(), &["Heavy.zip"]));
        let (check, dropped) =
            PackStartCheck::before_start(dir.path(), &mut GameSettings::default());
        assert!(!dropped && check.file.is_none());
        assert!(!dir.path().join(START_CHECK_FILE).exists());
    }
}
