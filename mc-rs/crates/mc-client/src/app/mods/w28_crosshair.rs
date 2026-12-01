//! The Crosshair mod's custom images.
//!
//! The "Custom image" style draws a PNG file from the [`IMAGE_FOLDER`] folder of the game
//! directory, at most 64 x 64 pixels. While the mod's settings show that style, a row under them
//! names the chosen file: a click on the name picks the next PNG in the folder (a right-click the
//! previous one), "Folder" opens the folder (creating it first) and the refresh button lists it
//! again and re-reads the chosen file. The choice is the `image` option.
//! [`Client::w28_crosshair_image`] hands mc-ui the decoded image every frame; without a usable file it hands `None` and the
//! style draws the Cross. Nothing here crashes on a bad file: it is refused, logged, and named in
//! the row. The Star style needs nothing here (`mc_ui::modvisual::STAR_PATTERN`).
//!
//! Cost: with the Crosshair mod off or another style, one `Option` test per frame (and a length
//! test of the menu events); the folder is read only while its row is on screen (at most once a
//! second) and when asked.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mc_mods::mods::crosshair::{IMAGE, IMAGE_FOLDER, STYLE, STYLE_IMAGE};
use mc_mods::{ModEvent, RowButton, RowIcon};
use mc_ui::modvisual::{CrosshairImage, CrosshairStyle, CustomCrosshair};

use super::super::Client;

/// The Crosshair mod's catalog id.
const CROSSHAIR: &str = "crosshair";
/// The image row's key in the Crosshair mod's dynamic rows.
const ROW_IMAGE: u64 = 1;
/// The key of the row under it that says what is wrong (no files, an unusable file).
const ROW_NOTE: u64 = 2;
/// The image row's buttons: open the folder, list it again.
const ACTION_FOLDER: u8 = 0;
const ACTION_REFRESH: u8 = 1;
/// A row not filled for this long went off screen (the settings were closed, or another
/// mod's were shown): the next fill reads the folder again.
const RESHOWN_AFTER: Duration = Duration::from_millis(500);
/// At most this many PNG files are offered.
const MAX_LISTED: usize = 500;
/// A bigger file is not read: a 64 x 64 PNG is a few kilobytes.
const MAX_FILE_BYTES: u64 = 1 << 20;
/// What the note row says when the folder holds no PNG file.
const NOTE_NO_FILES: &str = "No PNG files yet: put them in the crosshairs folder (Folder opens it)";

/// The chosen crosshair image, decoded, and the folder listing the row cycles through
/// (`Client::w28_crosshair`).
#[derive(Debug, Default)]
pub(crate) struct CrosshairImages {
    /// The file name `image` and `problem` belong to; `None` until a load was tried.
    loaded: Option<String>,
    /// The decoded image while the file is usable.
    image: Option<Arc<CrosshairImage>>,
    /// Why the chosen file is not drawn (for the note row); empty when it is.
    problem: String,
    /// The folder's PNG files, sorted by name.
    listing: Vec<String>,
    /// Whether `listing` is current. Cleared when the row comes on screen, on Refresh,
    /// after Folder and before a cycle; never by time while the row stays on screen.
    listed: bool,
    /// When the row was last filled (the menu fills it every frame it is on screen).
    shown_at: Option<Instant>,
    /// Read the chosen file again on the next frame (the refresh button).
    reload: bool,
}

/// The folder custom crosshair images are read from.
pub(crate) fn image_folder(game_dir: &Path) -> PathBuf {
    game_dir.join(IMAGE_FOLDER)
}

/// A plain file name inside the folder: no separator, drive or parent reference, so a settings
/// file edited by hand can only ever name a file in the crosshairs folder.
fn plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 120
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':'])
}

/// Whether `name` is offered in the row: a plain file name ending in `.png` (any case).
fn listed_name(name: &str) -> bool {
    plain_file_name(name) && name.len() > 4 && name.to_ascii_lowercase().ends_with(".png")
}

/// The PNG files in `folder`, sorted by name without regard to case; empty when the folder
/// does not exist or cannot be read.
fn list_pngs(folder: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| listed_name(name))
        .collect();
    names.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then(a.cmp(b)));
    names.truncate(MAX_LISTED);
    names
}

/// Read and decode `name` from `folder`. The error is the short reason the row shows.
fn load_image(folder: &Path, name: &str) -> Result<CrosshairImage, String> {
    if !plain_file_name(name) {
        return Err(format!(
            "\"{name}\" is not a file name in the crosshairs folder"
        ));
    }
    let path = folder.join(name);
    let metadata =
        std::fs::metadata(&path).map_err(|_| format!("{name} is not in the crosshairs folder"))?;
    // A folder or a device with that name is not read.
    if !metadata.is_file() {
        return Err(format!("{name} is not a file"));
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(format!("{name} is too big for a crosshair"));
    }
    let bytes = std::fs::read(&path).map_err(|error| format!("{name} can't be read: {error}"))?;
    CrosshairImage::from_png(&bytes).map_err(|error| {
        tracing::warn!(file = %name, %error, "custom crosshair image refused");
        format!("{name} can't be used: a PNG of at most 64x64 pixels with a visible pixel")
    })
}

/// The file after (or before) `current` in `listing`, wrapping; the first (or last) one when
/// `current` is not listed. `None` for an empty listing.
fn cycle(listing: &[String], current: &str, forward: bool) -> Option<String> {
    let last = listing.len().checked_sub(1)?;
    let next = match listing.iter().position(|name| name == current) {
        Some(i) if forward => (i + 1) % listing.len(),
        Some(i) => i.checked_sub(1).unwrap_or(last),
        None if forward => 0,
        None => last,
    };
    listing.get(next).cloned()
}

impl CrosshairImages {
    /// Read the folder if the listing is not current.
    fn refresh_listing(&mut self, folder: &Path) {
        if !self.listed {
            self.listing = list_pngs(folder);
            self.listed = true;
        }
    }

    /// The image for `name` in `game_dir`'s folder, decoded on the first frame it is asked for
    /// (and again after a refresh); `None` while it is unusable. Every other frame is a compare
    /// and a reference count, with no allocation.
    fn image_for(&mut self, game_dir: &Path, name: &str) -> Option<Arc<CrosshairImage>> {
        if self.reload || self.loaded.as_deref() != Some(name) {
            self.reload = false;
            self.loaded = Some(name.to_owned());
            self.problem.clear();
            self.image = None;
            if name.is_empty() {
                self.problem.push_str("No image picked yet");
            } else {
                match load_image(&image_folder(game_dir), name) {
                    Ok(image) => self.image = Some(Arc::new(image)),
                    Err(problem) => self.problem = problem,
                }
            }
        }
        self.image.clone()
    }
}

impl Client {
    /// In `mod_m4_frame`, once per frame with this frame's crosshair
    /// (`None` while the mod is off): act on the image row's clicks, then return the picked
    /// image while the Image style is chosen and its file is usable, else `None` (that style
    /// then draws the Cross).
    pub(crate) fn w28_crosshair_image(
        &mut self,
        crosshair: Option<CustomCrosshair>,
    ) -> Option<Arc<CrosshairImage>> {
        if !self.mods.events.is_empty() {
            self.w28_crosshair_events();
        }
        if crosshair.map(|c| c.style) != Some(CrosshairStyle::Image) {
            return None;
        }
        let name = self.mods.settings.text(CROSSHAIR, IMAGE);
        self.w28_crosshair.image_for(&self.config.game_dir, name)
    }

    /// This frame's clicks on the image row: the name cycles through the folder's PNG files,
    /// "Folder" opens the folder, refresh lists it again and re-reads the chosen file.
    fn w28_crosshair_events(&mut self) {
        let events: Vec<ModEvent> = self
            .mods
            .events
            .iter()
            .copied()
            .filter(|event| event.mod_id() == CROSSHAIR)
            .collect();
        let folder = image_folder(&self.config.game_dir);
        for event in events {
            match event {
                ModEvent::RowCycle {
                    row: ROW_IMAGE,
                    forward,
                    ..
                } => {
                    let images = &mut self.w28_crosshair;
                    images.listed = false;
                    images.refresh_listing(&folder);
                    let current = self.mods.settings.text(CROSSHAIR, IMAGE);
                    if let Some(next) = cycle(&images.listing, current, forward) {
                        self.mods.settings.set_text(CROSSHAIR, IMAGE, &next);
                    }
                }
                ModEvent::RowAction {
                    row: ROW_IMAGE,
                    action: ACTION_FOLDER,
                    ..
                } => {
                    if let Err(error) = std::fs::create_dir_all(&folder) {
                        tracing::warn!(%error, "the crosshairs folder could not be created");
                    }
                    if let Err(error) = super::super::open_external_target(&folder) {
                        tracing::warn!(%error, "the crosshairs folder could not be opened");
                    }
                    // The player is about to add files: list the folder again.
                    self.w28_crosshair.listed = false;
                }
                ModEvent::RowAction {
                    row: ROW_IMAGE,
                    action: ACTION_REFRESH,
                    ..
                } => {
                    self.w28_crosshair.listed = false;
                    self.w28_crosshair.reload = true;
                }
                _ => {}
            }
        }
    }

    /// The Crosshair mod's dynamic rows (`fill_menu_rows_at`): with the Image style chosen, the
    /// picked file (a cycling badge, "Folder" and refresh buttons) and, when it cannot be
    /// drawn or the folder is empty, a greyed note saying why. Other styles: no rows.
    pub(crate) fn fill_crosshair_rows(&mut self, index: usize) {
        self.fill_crosshair_rows_at(index, Instant::now());
    }

    /// [`Self::fill_crosshair_rows`] at the time `now`.
    fn fill_crosshair_rows_at(&mut self, index: usize, now: Instant) {
        let image_style = self.mods.settings.choice(CROSSHAIR, STYLE) == STYLE_IMAGE;
        if image_style {
            // The row comes on screen: read the folder, once, and not again while it stays
            // there (Refresh, Folder and a cycle read it on demand).
            let images = &mut self.w28_crosshair;
            let off_screen = images
                .shown_at
                .is_none_or(|at| now.saturating_duration_since(at) > RESHOWN_AFTER);
            if off_screen {
                images.listed = false;
            }
            images.shown_at = Some(now);
            images.refresh_listing(&image_folder(&self.config.game_dir));
        }
        let Some(rows) = self.mods.rows.get_mut(index) else {
            return;
        };
        rows.begin();
        if !image_style {
            return;
        }
        let name = self.mods.settings.text(CROSSHAIR, IMAGE);
        let images = &self.w28_crosshair;
        let row = rows.push(ROW_IMAGE);
        row.label.push_str("Image file");
        row.badge
            .push_str(if name.is_empty() { "None" } else { name });
        row.cycle = true;
        row.buttons = [
            Some(RowButton::Text("Folder")),
            Some(RowButton::Icon(RowIcon::Refresh)),
        ];
        let note = if images.listing.is_empty() {
            NOTE_NO_FILES
        } else if images.loaded.as_deref() == Some(name) {
            images.problem.as_str()
        } else {
            ""
        };
        if !note.is_empty() {
            let row = rows.push(ROW_NOTE);
            row.label.push_str(note);
            row.muted = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};

    /// A client on the real assets in a fresh game directory. `None` = skip without the
    /// vanilla jar (`MC_JARS_DIR`).
    fn client() -> Option<(Client, tempfile::TempDir)> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("SKIP: no vanilla jar in this checkout");
            return None;
        }
        let client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        Some((client, dir))
    }

    /// A PNG of `pixels` (`0xAARRGGBB`, row by row).
    fn png(width: u32, height: u32, pixels: &[u32]) -> Vec<u8> {
        let rgba: Vec<u8> = pixels
            .iter()
            .flat_map(|&argb| {
                let [a, r, g, b] = argb.to_be_bytes();
                [r, g, b, a]
            })
            .collect();
        let image = image::RgbaImage::from_raw(width, height, rgba).expect("pixels fit");
        let mut out = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("encode");
        out.into_inner()
    }

    fn image_crosshair() -> Option<CustomCrosshair> {
        Some(CustomCrosshair {
            length: 4,
            gap: 2,
            thickness: 1,
            dot: false,
            color: None,
            show_in_f5: true,
            style: CrosshairStyle::Image,
            scale: 1,
        })
    }

    #[test]
    fn only_plain_png_names_are_listed_and_loaded() {
        for good in ["a.png", "My Crosshair.PNG", "x.Png"] {
            assert!(listed_name(good), "{good}");
        }
        for bad in [
            "", ".png", "a.jpg", "../a.png", "a/b.png", "a\\b.png", "C:a.png", "..",
        ] {
            assert!(!listed_name(bad), "{bad}");
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let error = load_image(dir.path(), "../escape.png").expect_err("a path is refused");
        assert!(error.contains("not a file name"), "{error}");
    }

    #[test]
    fn the_listing_is_sorted_without_case_and_skips_other_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        for name in ["b.png", "A.png", "c.txt", "a2.PNG"] {
            std::fs::write(dir.path().join(name), b"x").expect("write");
        }
        std::fs::create_dir(dir.path().join("folder.png")).expect("mkdir");
        assert_eq!(list_pngs(dir.path()), ["A.png", "a2.PNG", "b.png"]);
        assert!(list_pngs(&dir.path().join("missing")).is_empty());
    }

    #[test]
    fn cycling_wraps_both_ways_and_starts_at_an_end() {
        let listing = ["a.png", "b.png", "c.png"].map(str::to_owned).to_vec();
        assert_eq!(cycle(&listing, "a.png", true).as_deref(), Some("b.png"));
        assert_eq!(cycle(&listing, "c.png", true).as_deref(), Some("a.png"));
        assert_eq!(cycle(&listing, "a.png", false).as_deref(), Some("c.png"));
        assert_eq!(cycle(&listing, "", true).as_deref(), Some("a.png"));
        assert_eq!(cycle(&listing, "gone.png", false).as_deref(), Some("c.png"));
        assert_eq!(cycle(&[], "a.png", true), None);
    }

    /// A PNG dropped into the game directory's crosshairs folder and picked in
    /// the menu row reaches the HUD with its own pixels; a bad file and a missing one give
    /// `None`, so the style draws the Cross, and the row says why. Nothing crashes.
    #[test]
    fn a_picked_png_reaches_the_hud_and_a_bad_or_missing_one_falls_back() {
        let Some((mut client, dir)) = client() else {
            return;
        };
        let folder = image_folder(dir.path());
        assert_eq!(folder, dir.path().join("crosshairs"));

        // The Cross (and the mod off) never touch the folder or an image.
        assert!(client.w28_crosshair_image(None).is_none());
        let cross = image_crosshair().map(|c| CustomCrosshair {
            style: CrosshairStyle::Cross,
            ..c
        });
        assert!(client.w28_crosshair_image(cross).is_none());

        // No file picked yet: nothing to draw.
        assert!(client.w28_crosshair_image(image_crosshair()).is_none());

        // The player drops two files in and picks the first one by clicking the row's badge.
        std::fs::create_dir_all(&folder).expect("mkdir");
        std::fs::write(folder.join("dot.png"), png(1, 1, &[0xFF00_FF00])).expect("write");
        std::fs::write(folder.join("plus.png"), png(3, 1, &[0xFFFF_FFFF; 3])).expect("write");
        let index = client.mods.settings.index_of(CROSSHAIR).expect("crosshair");
        client
            .mods
            .settings
            .set_choice(CROSSHAIR, STYLE, STYLE_IMAGE);
        client.mods.events.push(ModEvent::RowCycle {
            mod_id: CROSSHAIR,
            row: ROW_IMAGE,
            forward: true,
        });
        let image = client
            .w28_crosshair_image(image_crosshair())
            .expect("the picked image");
        assert_eq!(client.mods.settings.text(CROSSHAIR, IMAGE), "dot.png");
        let rects: Vec<_> = image.rects(50, 30, 1).collect();
        assert_eq!(rects, [([50, 30, 51, 31], 0xFF00_FF00)]);
        client.mods.events.clear();
        // The next click picks the next file; a right-click goes back.
        client.mods.events.push(ModEvent::RowCycle {
            mod_id: CROSSHAIR,
            row: ROW_IMAGE,
            forward: true,
        });
        let plus = client.w28_crosshair_image(image_crosshair()).expect("plus");
        assert_eq!((plus.width(), plus.height()), (3, 1));
        client.mods.events.clear();

        // The row names the file and shows no note while it is fine.
        client.fill_crosshair_rows(index);
        let rows = client.mods.rows[index].rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0].label.as_str(), rows[0].badge.as_str()),
            ("Image file", "plus.png")
        );
        assert!(rows[0].cycle);

        // The file goes bad on disk; refresh re-reads it: refused, the Cross is drawn, and the
        // row says why.
        std::fs::write(folder.join("plus.png"), b"not a png").expect("overwrite");
        client.mods.events.push(ModEvent::RowAction {
            mod_id: CROSSHAIR,
            row: ROW_IMAGE,
            action: ACTION_REFRESH,
        });
        assert!(client.w28_crosshair_image(image_crosshair()).is_none());
        client.mods.events.clear();
        client.fill_crosshair_rows(index);
        let rows = client.mods.rows[index].rows();
        assert_eq!(rows.len(), 2);
        assert!(rows[1].label.contains("can't be used"), "{}", rows[1].label);
        assert!(rows[1].muted);

        // A name the folder does not have (the settings file says so) falls back too.
        client
            .mods
            .settings
            .set_text(CROSSHAIR, IMAGE, "deleted.png");
        assert!(client.w28_crosshair_image(image_crosshair()).is_none());

        // "Folder" creates and opens the folder.
        std::fs::remove_dir_all(&folder).expect("rm");
        let _ = crate::app::driver::take_opened_external_targets();
        client.mods.events.push(ModEvent::RowAction {
            mod_id: CROSSHAIR,
            row: ROW_IMAGE,
            action: ACTION_FOLDER,
        });
        let _ = client.w28_crosshair_image(image_crosshair());
        client.mods.events.clear();
        assert!(folder.is_dir());
        assert_eq!(crate::app::driver::take_opened_external_targets(), [folder]);
        // An empty folder: the row says where to put files.
        client.fill_crosshair_rows(index);
        let rows = client.mods.rows[index].rows();
        assert_eq!(rows[1].label, NOTE_NO_FILES);

        // Other styles have no rows.
        client.mods.settings.set_choice(CROSSHAIR, STYLE, 0);
        client.fill_crosshair_rows(index);
        assert!(client.mods.rows[index].is_empty());
    }

    /// The folder is read when the row comes on screen, on Refresh, after Folder and when the
    /// name is cycled; not again while the row stays on screen (the menu fills it every frame
    /// on the render thread).
    #[test]
    fn the_folder_is_read_when_the_row_is_shown_not_while_it_stays_on_screen() {
        let Some((mut client, dir)) = client() else {
            return;
        };
        let folder = image_folder(dir.path());
        std::fs::create_dir_all(&folder).expect("mkdir");
        std::fs::write(folder.join("a.png"), png(1, 1, &[0xFFFF_FFFF])).expect("write");
        let index = client.mods.settings.index_of(CROSSHAIR).expect("crosshair");
        client
            .mods
            .settings
            .set_choice(CROSSHAIR, STYLE, STYLE_IMAGE);
        let start = Instant::now();
        client.fill_crosshair_rows_at(index, start);
        assert_eq!(client.w28_crosshair.listing, ["a.png"]);

        // The row stays on screen for three seconds of frames: the folder is not read again.
        std::fs::write(folder.join("b.png"), png(1, 1, &[0xFFFF_FFFF])).expect("write");
        for frame in 1..=180u64 {
            client.fill_crosshair_rows_at(index, start + Duration::from_millis(16 * frame));
        }
        assert_eq!(client.w28_crosshair.listing, ["a.png"]);

        // The settings close and open again later: read again.
        client.fill_crosshair_rows_at(index, start + Duration::from_secs(10));
        assert_eq!(client.w28_crosshair.listing, ["a.png", "b.png"]);

        // Refresh reads it at once, while the row stays on screen.
        std::fs::write(folder.join("c.png"), png(1, 1, &[0xFFFF_FFFF])).expect("write");
        client.mods.events.push(ModEvent::RowAction {
            mod_id: CROSSHAIR,
            row: ROW_IMAGE,
            action: ACTION_REFRESH,
        });
        let _ = client.w28_crosshair_image(image_crosshair());
        client.mods.events.clear();
        client.fill_crosshair_rows_at(index, start + Duration::from_millis(10_016));
        assert_eq!(client.w28_crosshair.listing, ["a.png", "b.png", "c.png"]);
    }

    /// Only a regular file is read: a folder (or a device) with a PNG's name is refused.
    #[test]
    fn a_folder_named_like_a_png_is_refused_without_reading_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("dir.png")).expect("mkdir");
        let error = load_image(dir.path(), "dir.png").expect_err("a folder is refused");
        assert!(error.contains("is not a file"), "{error}");
    }

    /// The hooks are wired: the image in `mod_m4_frame`, the rows in `fill_menu_rows_at`.
    #[test]
    fn every_hook_is_wired_once() {
        let m4 = include_str!("m4_visual.rs");
        assert_eq!(
            m4.matches(
                "self.hud.custom_crosshair_image = self.w28_crosshair_image(custom_crosshair);"
            )
            .count(),
            1
        );
        let mods = include_str!("mod.rs");
        assert_eq!(mods.matches("self.fill_crosshair_rows(index);").count(), 1);
    }
}
