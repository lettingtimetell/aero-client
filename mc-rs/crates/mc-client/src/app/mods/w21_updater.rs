//! The updater on the Aero title screen.
//!
//! - Only a packaged portable install updates itself (`mc_update::install::portable_install`:
//!   `app\aero-install.json` next to the exe): the Windows package, and the Linux archive. Every
//!   development build skips all of this after one cached file check.
//! - "Check automatically" (Aero Title Screen > Updates, on by default; its id is
//!   `check_for_updates`) starts the updater thread the first time the Aero title screen draws,
//!   and the title screen sends the automatic check each time it shows
//!   ([`UpdateUi::title_shown`]): GitHub is asked once each launch, and again once that check is
//!   6 hours old (`mc_update::service`). Off: no thread, no request, no card, until the player
//!   clicks "Check now". Turned off while the thread runs, it stops the automatic checks only (a
//!   download the player started goes on).
//! - The "Check for updates" row at the end of the mod menu's Aero Title Screen section says how
//!   the last check went, and its "Check now" asks GitHub at once, with automatic checks on or
//!   off ([`Client::fill_update_row`], [`Client::update_menu_frame`]).
//!   On vanilla's title screen (shown to tests only) nothing is checked or shown.
//! - The card (`mc_ui::screens::aero_title::update_notice`, bottom left) shows what the updater
//!   says, and its buttons call back here: Update downloads (only a build with an update
//!   signing key installs; one without links the release page), "Restart to update" hands over
//!   to the update helper and quits (only from the title screen, so never with a world loaded).
//! - Per title-screen frame: one atomic load (the updater's generation), two more while a
//!   download runs; the view is rebuilt only when the status changes.

use mc_mods::{ModEvent, RowButton};
use mc_ui::screens::aero_title::update_notice::{NoticeButton, NoticeView, UpdateNotice};
use mc_update::service::{CheckState, ServiceConfig, Status, Updater};

use crate::app::Client;

/// The `aero_title` mod's option, "Check automatically".
pub(crate) const CHECK_OPTION: &str = "check_for_updates";

/// The mod whose menu section holds the "Check for updates" row.
const MENU_MOD_ID: &str = super::game_version::MENU_MOD_ID;
/// The "Check for updates" row's key in that section (the Game version row's is 1).
const UPDATE_ROW: u64 = 2;

/// The client's side of the updater (`AeroTitleState::update`).
#[derive(Debug, Default)]
pub(crate) struct UpdateUi {
    /// The updater thread, in a portable install: started by the first title screen while
    /// "Check automatically" is on, else by "Check now".
    updater: Option<Updater>,
    /// The settings generation the option was last read at (`0`: never).
    seen_settings: u64,
    /// "Check automatically", as last read.
    automatic: bool,
    /// A title screen showed, or automatic checks were turned on, since the last automatic check
    /// went to the updater.
    check_pending: bool,
    /// No updater this launch: not a portable install, or this build's update setup is unusable.
    unavailable: bool,
    /// The updater generation `row_status` is from.
    row_generation: u64,
    /// What the updater said, as the menu row last read it.
    row_status: Option<Status>,
    /// The updater generation `view` was built from.
    view_generation: u64,
    /// What the updater said last.
    status: Option<Status>,
    /// The card for `status`.
    view: Option<NoticeView>,
    /// "Later" on a ready update: hidden until the next launch (it stays staged).
    hidden_ready: Option<String>,
    /// Tests: a card shown without an updater, and its download progress (pictures).
    #[cfg(test)]
    pinned: Option<(u64, u64)>,
}

impl UpdateUi {
    /// Follow "Check automatically" when it changed (a `u64` compare per frame otherwise). Turned
    /// on (or read on the first time), it checks as a title screen showing does; turned off, the
    /// updater stays but gets no more automatic checks.
    fn follow_setting(&mut self, settings: &mc_mods::ModSettings) {
        let generation = settings.generation();
        if self.seen_settings == generation {
            return;
        }
        self.seen_settings = generation;
        let automatic = settings.bool("aero_title", CHECK_OPTION);
        if automatic && !self.automatic {
            self.check_pending = true;
        }
        self.automatic = automatic;
    }

    /// The Aero title screen just appeared: its next frame sends the automatic check, while
    /// automatic checks are on.
    pub(crate) fn title_shown(&mut self) {
        self.check_pending = true;
    }

    /// Whether this frame sends the automatic check (then it is no longer pending).
    fn take_automatic_check(&mut self) -> bool {
        let send = self.automatic && self.check_pending;
        if send {
            self.check_pending = false;
        }
        send
    }

    /// The updater, started first if it is not running: `None` outside a portable install or
    /// when this build's update setup is unusable (then not tried again this launch).
    fn start(&mut self) -> Option<&Updater> {
        if self.updater.is_none() && !self.unavailable {
            let started = mc_update::install::portable_install().map(|paths| {
                ServiceConfig::shipped().and_then(|config| {
                    if !config.can_install() {
                        tracing::info!(
                            "no update signing key in this build: updates are announced only"
                        );
                    }
                    Updater::start(paths.clone(), config)
                })
            });
            match started {
                Some(Ok(updater)) => self.updater = Some(updater),
                Some(Err(error)) => {
                    tracing::warn!(%error, "the updater is off this launch");
                    self.unavailable = true;
                }
                None => self.unavailable = true,
            }
        }
        self.updater.as_ref()
    }

    /// "Check now": start the updater if automatic checks are off, and ask GitHub at once. A
    /// ready update hidden with "Later" shows again.
    fn check_now(&mut self) {
        if self.hidden_ready.take().is_some() {
            self.view_generation = 0;
        }
        if let Some(updater) = self.start() {
            updater.check_now();
        }
    }

    /// Whether this build checks for updates at all: a portable install (one cached file check)
    /// whose update setup works.
    fn can_check(&self) -> bool {
        !self.unavailable && mc_update::install::portable_install().is_some()
    }

    /// The "Check for updates" row's badge, written into `badge`; whether the row offers "Check
    /// now". The status is read again only when the updater's generation changed.
    fn row_badge(&mut self, badge: &mut String) -> bool {
        let Some(updater) = self.updater.as_ref() else {
            return row_badge(CheckState::NotChecked, None, badge);
        };
        let generation = updater.generation();
        if generation != self.row_generation {
            self.row_generation = generation;
            self.row_status = Some(updater.status());
        }
        row_badge(updater.check_state(), self.row_status.as_ref(), badge)
    }

    /// The card for the updater's status.
    fn rebuild_view(&mut self, status: &Status, can_install: bool) {
        let hidden = |version: &str| self.hidden_ready.as_deref() == Some(version);
        self.view = match status {
            Status::Idle => None,
            Status::Available { version, notes_url } => {
                let mut buttons = Vec::with_capacity(3);
                if can_install {
                    buttons.push(NoticeButton::Update);
                }
                if notes_url.is_some() {
                    buttons.push(NoticeButton::ReleaseNotes);
                }
                buttons.push(NoticeButton::Later);
                Some(NoticeView {
                    title: format!("Aero Client {version} is available"),
                    detail: if can_install {
                        String::new()
                    } else {
                        "Get it from the release page.".to_owned()
                    },
                    progress: false,
                    buttons,
                })
            }
            Status::Downloading { version } => Some(NoticeView {
                title: format!("Downloading Aero Client {version}"),
                detail: String::new(),
                progress: true,
                buttons: vec![NoticeButton::Cancel],
            }),
            Status::Installing { version } => Some(NoticeView {
                title: format!("Installing Aero Client {version}"),
                detail: "Checking the download...".to_owned(),
                progress: false,
                buttons: Vec::new(),
            }),
            Status::Ready { version, .. } if hidden(version) => None,
            Status::Ready { version, .. } => Some(NoticeView {
                title: format!("Aero Client {version} is ready"),
                detail: "Restart Aero Client to finish updating.".to_owned(),
                progress: false,
                buttons: vec![NoticeButton::Restart, NoticeButton::Later],
            }),
            Status::Failed { version, message } => Some(NoticeView {
                title: format!("Couldn't update to {version}"),
                detail: (*message).to_owned(),
                progress: false,
                buttons: vec![NoticeButton::TryAgain, NoticeButton::Later],
            }),
            // "won't be offered again" only when it is not.
            Status::RolledBack {
                version,
                kept,
                offered_again: false,
            } => Some(NoticeView {
                title: format!("Aero Client {version} didn't start"),
                detail: format!("You're back on {kept}. It won't be offered again."),
                progress: false,
                buttons: vec![NoticeButton::Ok],
            }),
            Status::RolledBack {
                version,
                kept,
                offered_again: true,
            } => Some(NoticeView {
                title: format!("Aero Client {version} wasn't installed"),
                detail: format!("You're still on {kept}. It will be offered again."),
                progress: false,
                buttons: vec![NoticeButton::Ok],
            }),
        };
    }

    /// The release page of the version on offer.
    fn notes_url(&self) -> Option<&str> {
        match self.status.as_ref()? {
            Status::Available { notes_url, .. } | Status::Ready { notes_url, .. } => {
                notes_url.as_deref()
            }
            _ => None,
        }
    }
}

/// What the "Check for updates" row says after a check that ended in `check`, with the updater
/// saying `status`, written into `badge`; whether the row offers "Check now" (not while a check,
/// a download or an install runs). An update on offer comes first: the title screen's card is
/// where to take it.
fn row_badge(check: CheckState, status: Option<&Status>, badge: &mut String) -> bool {
    use std::fmt::Write as _;
    match (check, status) {
        (CheckState::Checking, _) => {
            badge.push_str("Checking...");
            false
        }
        (_, Some(Status::Downloading { version })) => {
            let _ = write!(badge, "Downloading {version}");
            false
        }
        (_, Some(Status::Installing { version })) => {
            let _ = write!(badge, "Installing {version}");
            false
        }
        (_, Some(Status::Ready { version, .. })) => {
            let _ = write!(badge, "{version} is ready");
            true
        }
        (_, Some(Status::Available { version, .. } | Status::Failed { version, .. })) => {
            let _ = write!(badge, "{version} is available");
            true
        }
        (CheckState::RateLimited, _) => {
            badge.push_str("Too many checks: try later");
            true
        }
        (CheckState::Failed, _) => {
            badge.push_str("Couldn't check");
            true
        }
        (CheckState::Checked, _) => {
            badge.push_str("Up to date");
            true
        }
        (CheckState::NotChecked, _) => {
            badge.push_str("Not checked yet");
            true
        }
    }
}

/// The card's generation while it shows a card of the client's own (`sync_notice`'s `other`):
/// the updater's generations, counted from 1, never reach these. The Graphics API's card...
pub(crate) const OTHER_CARD: u64 = u64::MAX;
/// ...and the memory limit's.
pub(crate) const MEMORY_CARD: u64 = u64::MAX - 1;

/// A card of the client's own, with its generation.
type OtherCard<'a> = Option<(u64, &'a NoticeView)>;

/// Give the card the updater's `view` as of `generation`, or `other` while the updater has
/// nothing to say. Cloned only when the card changes.
fn show(
    notice: &mut UpdateNotice,
    generation: u64,
    view: Option<&NoticeView>,
    other: OtherCard<'_>,
) {
    let (generation, view) = match (view, other) {
        (None, Some((other, card))) => (other, Some(card)),
        (view, _) => (generation, view),
    };
    if notice.generation() != generation {
        notice.set_view(generation, view.cloned());
    }
}

/// Bring the title screen's update card up to date (title-screen
/// frames only; see the module docs for the cost). `other` is a card of the client's own (the
/// Graphics API's, `graphics_api.rs`, or the memory limit's), shown while the updater has nothing
/// to say.
pub(crate) fn sync_notice(
    ui: &mut UpdateUi,
    notice: &mut UpdateNotice,
    settings: &mc_mods::ModSettings,
    other: OtherCard<'_>,
) {
    ui.follow_setting(settings);
    if ui.take_automatic_check() {
        if let Some(updater) = ui.start() {
            updater.check();
        }
    }
    #[cfg(test)]
    if let Some((done, total)) = ui.pinned {
        if notice.generation() != ui.view_generation {
            notice.set_view(ui.view_generation, ui.view.clone());
        }
        notice.set_progress(done, total);
        return;
    }
    let Some(updater) = ui.updater.as_ref() else {
        show(notice, 0, None, other);
        return;
    };
    let generation = updater.generation();
    let progress =
        matches!(ui.status, Some(Status::Downloading { .. })).then(|| updater.progress());
    if generation != ui.view_generation {
        let status = updater.status();
        let can_install = updater.can_install();
        ui.view_generation = generation;
        ui.rebuild_view(&status, can_install);
        ui.status = Some(status);
    }
    show(notice, ui.view_generation, ui.view.as_ref(), other);
    if let Some((done, total)) = progress {
        notice.set_progress(done, total);
    }
}

/// Open the release page in the player's browser (only `https://github.com/...`).
fn open_release_page(url: &str) {
    if !mc_update::github::release_page_ok(url) {
        return;
    }
    #[cfg(target_os = "windows")]
    {
        let spawned = std::process::Command::new("rundll32.exe")
            .arg("url.dll,FileProtocolHandler")
            .arg(url)
            .spawn();
        if let Err(error) = spawned {
            tracing::warn!(%error, "couldn't open the release page");
        }
    }
    // Linux: the desktop's browser, as the other links open there.
    #[cfg(target_os = "linux")]
    {
        if let Err(error) = std::process::Command::new("xdg-open").arg(url).spawn() {
            tracing::warn!(%error, "couldn't open the release page");
        }
    }
}

impl Client {
    /// The "Check for updates" row at the end of the mod menu's Aero Title Screen section, after
    /// the Game version row (`fill_game_version_row` begins the section's rows): how the last
    /// check went, and "Check now". Greyed, without the button, in a build that never checks.
    pub(crate) fn fill_update_row(&mut self, index: usize) {
        let ui = &mut self.aero.update;
        let Some(rows) = self.mods.rows.get_mut(index) else {
            return;
        };
        let row = rows.push(UPDATE_ROW);
        row.label.push_str("Check for updates");
        if !ui.can_check() {
            row.badge.push_str("Not in this build");
            row.muted = true;
            return;
        }
        if ui.row_badge(&mut row.badge) {
            row.buttons[0] = Some(RowButton::Text("Check now"));
        }
    }

    /// This frame's clicks on the row's "Check now" (a length test while no menu event is
    /// queued). From a world too: the check runs in the background, and an update it finds
    /// shows on the title screen.
    pub(crate) fn update_menu_frame(&mut self) {
        if self.mods.events.is_empty() {
            return;
        }
        let clicked = self.mods.events.iter().any(|event| {
            matches!(
                event,
                ModEvent::RowAction {
                    mod_id: MENU_MOD_ID,
                    row: UPDATE_ROW,
                    action: 0,
                }
            )
        });
        if clicked {
            self.aero.update.check_now();
        }
    }

    /// A mouse edge on the Aero title screen: `Some(true)` when the
    /// update card took it (a press on the card, or the release of one), `None` to let the rest
    /// of the screen have it.
    pub(crate) fn upd_title_mouse(&mut self, button: i32, pressed: bool) -> Option<bool> {
        let (screen, (x, y)) = self.aero.live_screen()?;
        let button = u8::try_from(button).ok()?;
        if pressed {
            return screen.notice.mouse_pressed(x, y, button).then_some(true);
        }
        if !screen.notice.has_press() {
            return None;
        }
        let card = screen.notice.generation();
        if let Some(clicked) = screen.notice.mouse_released(x, y, button) {
            self.play_button_press();
            match card {
                // The client's own cards have one button, OK.
                OTHER_CARD => self.graphics_api.dismiss_notice(),
                MEMORY_CARD => self.memory_limit.dismiss_card(),
                _ => self.upd_clicked(clicked),
            }
        }
        Some(true)
    }

    /// One of the card's buttons was clicked.
    fn upd_clicked(&mut self, clicked: NoticeButton) {
        let ui = &mut self.aero.update;
        let Some(updater) = ui.updater.as_ref() else {
            return;
        };
        match clicked {
            NoticeButton::Update | NoticeButton::TryAgain => updater.download(),
            NoticeButton::Cancel => updater.cancel(),
            NoticeButton::ReleaseNotes => {
                if let Some(url) = ui.notes_url() {
                    open_release_page(url);
                }
            }
            NoticeButton::Later => match ui.status.as_ref() {
                // Already downloaded: just not now (offered again next launch).
                Some(Status::Ready { version, .. }) => {
                    ui.hidden_ready = Some(version.clone());
                    ui.view = None;
                    ui.view_generation = 0;
                }
                _ => updater.later(),
            },
            NoticeButton::Ok => updater.dismiss_failure(),
            NoticeButton::Restart => {
                // Never with a world loaded (the card only shows on the title screen anyway).
                if self.session.is_some() {
                    return;
                }
                match updater.restart_to_update() {
                    Ok(()) => {
                        tracing::info!("restarting to update");
                        self.quit();
                    }
                    Err(error) => tracing::warn!(%error, "couldn't start the update"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(status: Status, can_install: bool) -> Option<NoticeView> {
        let mut ui = UpdateUi::default();
        ui.rebuild_view(&status, can_install);
        ui.view
    }

    #[test]
    fn each_status_has_its_card() {
        let notes = Some("https://github.com/o/r/releases/tag/v0.2.0".to_owned());
        let available = Status::Available {
            version: "0.2.0".to_owned(),
            notes_url: notes.clone(),
        };
        let card = view(available.clone(), true).unwrap();
        assert_eq!(card.title, "Aero Client 0.2.0 is available");
        assert_eq!(
            card.buttons,
            [
                NoticeButton::Update,
                NoticeButton::ReleaseNotes,
                NoticeButton::Later
            ]
        );
        // A build without a signing key only announces.
        let card = view(available, false).unwrap();
        assert_eq!(
            card.buttons,
            [NoticeButton::ReleaseNotes, NoticeButton::Later]
        );
        assert_eq!(card.detail, "Get it from the release page.");

        let card = view(
            Status::Downloading {
                version: "0.2.0".to_owned(),
            },
            true,
        )
        .unwrap();
        assert!(card.progress);
        assert_eq!(card.buttons, [NoticeButton::Cancel]);
        let card = view(
            Status::Ready {
                version: "0.2.0".to_owned(),
                notes_url: notes,
            },
            true,
        )
        .unwrap();
        assert_eq!(card.title, "Aero Client 0.2.0 is ready");
        assert_eq!(card.buttons, [NoticeButton::Restart, NoticeButton::Later]);
        let card = view(
            Status::RolledBack {
                version: "0.2.0".to_owned(),
                kept: "0.1.0".to_owned(),
                offered_again: false,
            },
            true,
        )
        .unwrap();
        assert_eq!(card.buttons, [NoticeButton::Ok]);
        assert!(
            card.detail.contains("won't be offered again"),
            "{}",
            card.detail
        );
        // Not applied for a passing reason: no such promise.
        let card = view(
            Status::RolledBack {
                version: "0.2.0".to_owned(),
                kept: "0.1.0".to_owned(),
                offered_again: true,
            },
            true,
        )
        .unwrap();
        assert_eq!(card.buttons, [NoticeButton::Ok]);
        assert!(!card.detail.contains("won't"), "{}", card.detail);
        assert_eq!(view(Status::Idle, true), None);
    }

    /// Pictures of the card on the real title screen (real assets, headless GPU), each status's
    /// card exactly as `rebuild_view` makes it, at 1080p and 1440p, plus one with the pointer on
    /// Update. Set `MC_UPD_REVIEW_DIR`; skips without it, the vanilla jar or a GPU adapter.
    #[test]
    fn update_card_review_renders() {
        use mc_render::{Gpu, GpuOptions, PhaseList};
        use std::time::Duration;

        use crate::app::config::{ClientConfig, LoginMode};

        let Some(out) = std::env::var_os("MC_UPD_REVIEW_DIR").map(std::path::PathBuf::from) else {
            eprintln!("skip: set MC_UPD_REVIEW_DIR to write the pictures");
            return;
        };
        std::fs::create_dir_all(&out).unwrap();
        let notes = Some("https://github.com/o/r/releases/tag/v0.2.0".to_owned());
        let v = |text: &str| text.to_owned();
        let cases: Vec<(&str, Status, bool, (u64, u64))> = vec![
            (
                "available",
                Status::Available {
                    version: v("0.2.0"),
                    notes_url: notes.clone(),
                },
                true,
                (0, 0),
            ),
            (
                "available-no-key",
                Status::Available {
                    version: v("0.2.0"),
                    notes_url: notes.clone(),
                },
                false,
                (0, 0),
            ),
            (
                "downloading",
                Status::Downloading {
                    version: v("0.2.0"),
                },
                true,
                (8_820_000, 21_000_000),
            ),
            (
                "ready",
                Status::Ready {
                    version: v("0.2.0"),
                    notes_url: notes.clone(),
                },
                true,
                (0, 0),
            ),
            (
                "failed",
                Status::Failed {
                    version: v("0.2.0"),
                    message: "The download was damaged. Try again.",
                },
                true,
                (0, 0),
            ),
            (
                "rolled-back",
                Status::RolledBack {
                    version: v("0.2.0"),
                    kept: v("0.1.0"),
                    offered_again: false,
                },
                true,
                (0, 0),
            ),
        ];
        // Also small and narrow windows, where the card (bottom left)
        // and the account corner (top right) are closest to the button column.
        for (w, h, tag) in [
            (1920_u32, 1080_u32, "1080p"),
            (2560, 1440, "1440p"),
            (1280, 720, "720p"),
            (854, 480, "480p"),
            (1024, 768, "1024x768"),
        ] {
            let options = GpuOptions {
                vsync: false,
                sample_count: 1,
                low_power: false,
            };
            let mut gpu = match Gpu::headless(w, h, options) {
                Ok(gpu) => gpu,
                Err(mc_render::RenderError::NoAdapter) => {
                    eprintln!("skip: no wgpu adapter");
                    return;
                }
                Err(error) => panic!("headless GPU: {error}"),
            };
            let dir = tempfile::tempdir().unwrap();
            let config = ClientConfig {
                game_dir: dir.path().to_path_buf(),
                login: LoginMode::Offline("Dev".to_owned()),
                ..ClientConfig::default()
            }
            .with_discovered_assets();
            if !config.version_jar.as_ref().is_some_and(|jar| jar.is_file()) {
                eprintln!("skip: no vanilla jar (set MC_JARS_DIR)");
                return;
            }
            let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets load");
            let mut phases = PhaseList::new();
            client.install(&gpu, &mut phases, w, h);
            let mut camera = crate::app::driver::menu_camera();
            camera.set_viewport(w, h);
            client.frame(&gpu, &mut camera, 0.0);
            let settled = (Duration::from_secs(12), Duration::from_secs(11));
            for (index, (name, status, can_install, progress)) in cases.iter().enumerate() {
                for hover in [false, true] {
                    if hover && *name != "available" {
                        continue;
                    }
                    let ui = &mut client.aero.update;
                    ui.rebuild_view(status, *can_install);
                    ui.status = Some(status.clone());
                    ui.view_generation = 1000 + index as u64 * 2 + u64::from(hover);
                    ui.pinned = Some(*progress);
                    client.aero.set_live_clocks(settled.0, settled.1);
                    client.frame(&gpu, &mut camera, 0.0);
                    if hover {
                        let (screen, _) = client.aero.live_screen().expect("title screen");
                        let (x, y) = screen.notice.button_rects()[0].center();
                        client.aero_title_pointer((f64::from(x), f64::from(y)));
                    }
                    // A few frames: uploads done, the card's own pop-in (200 ms, real time) and
                    // a hover eased in.
                    for _ in 0..3 {
                        client.aero.set_live_clocks(settled.0, settled.1);
                        client.frame(&gpu, &mut camera, 0.0);
                        std::thread::sleep(Duration::from_millis(120));
                    }
                    client.aero.set_live_clocks(settled.0, settled.1);
                    client.frame(&gpu, &mut camera, 0.0);
                    let card = client
                        .aero
                        .live_screen()
                        .and_then(|(screen, _)| screen.notice.card())
                        .expect("the card is on screen");
                    assert!(card.x > 0.0 && card.bottom() < h as f32, "{name}: {card:?}");
                    assert!(card.right() < w as f32 * 0.5, "{name}: left half");
                    assert!(card.y > h as f32 * 0.6, "{name}: bottom part: {card:?}");
                    let target = gpu.acquire().expect("offscreen frame");
                    phases.render(&gpu, target.view(), &camera, 0.0);
                    let pixels = gpu.read_pixels().expect("readback");
                    let suffix = if hover { "-hover" } else { "" };
                    let path = out.join(format!("update-card-{name}{suffix}-{tag}.png"));
                    image::save_buffer(&path, &pixels, w, h, image::ExtendedColorType::Rgba8)
                        .expect("write the PNG");
                    eprintln!("wrote {}", path.display());
                    client.aero_title_pointer((0.0, 0.0));
                }
            }
        }
    }

    /// "Check automatically" on: the first title-screen frame sends the automatic check, and so
    /// does the frame after each title screen shows, once. Off: none, however often the title
    /// screen shows; turned on again, one at once. The rules for when that asks GitHub are the
    /// updater's (`mc_update::service`).
    #[test]
    fn automatic_checks_follow_the_option_and_each_title_screen() {
        let mut settings = mc_mods::ModSettings::new();
        let mut ui = UpdateUi::default();
        ui.title_shown();
        ui.follow_setting(&settings);
        assert!(ui.take_automatic_check(), "the launch's first title screen");
        assert!(!ui.take_automatic_check(), "once");
        ui.title_shown();
        ui.follow_setting(&settings);
        assert!(ui.take_automatic_check(), "the title screen showed again");

        settings.set_bool("aero_title", CHECK_OPTION, false);
        ui.follow_setting(&settings);
        for _ in 0..3 {
            ui.title_shown();
            ui.follow_setting(&settings);
            assert!(!ui.take_automatic_check(), "off");
        }
        settings.set_bool("aero_title", CHECK_OPTION, true);
        ui.follow_setting(&settings);
        assert!(ui.take_automatic_check(), "turned on again");
        assert!(!ui.take_automatic_check());
        settings.set_bool("aero_title", CHECK_OPTION, false);
        ui.follow_setting(&settings);
        settings.set_bool("aero_title", CHECK_OPTION, true);
        ui.follow_setting(&settings);
        assert!(ui.take_automatic_check(), "each time it is turned on");
    }

    /// The row says how the last check went; "Check now" is offered except while a check, a
    /// download or an install runs. An update on offer comes before the check's outcome.
    #[test]
    fn the_update_row_says_how_the_last_check_went() {
        let badge = |check: CheckState, status: Option<Status>| {
            let mut text = String::new();
            let button = row_badge(check, status.as_ref(), &mut text);
            (text, button)
        };
        let v = |text: &str| text.to_owned();
        let said = |text: &str, button: bool| (v(text), button);
        assert_eq!(
            badge(CheckState::NotChecked, None),
            said("Not checked yet", true)
        );
        assert_eq!(
            badge(CheckState::Checking, Some(Status::Idle)),
            said("Checking...", false)
        );
        assert_eq!(
            badge(CheckState::Checked, Some(Status::Idle)),
            said("Up to date", true)
        );
        assert_eq!(
            badge(CheckState::Failed, Some(Status::Idle)),
            said("Couldn't check", true)
        );
        assert_eq!(
            badge(CheckState::RateLimited, Some(Status::Idle)),
            said("Too many checks: try later", true)
        );
        let available = Status::Available {
            version: v("0.2.0"),
            notes_url: None,
        };
        for check in [
            CheckState::Checked,
            CheckState::Failed,
            CheckState::RateLimited,
        ] {
            assert_eq!(
                badge(check, Some(available.clone())),
                said("0.2.0 is available", true),
                "{check:?}"
            );
        }
        assert_eq!(
            badge(CheckState::Checking, Some(available)),
            said("Checking...", false)
        );
        assert_eq!(
            badge(
                CheckState::Checked,
                Some(Status::Downloading {
                    version: v("0.2.0")
                })
            ),
            said("Downloading 0.2.0", false)
        );
        assert_eq!(
            badge(
                CheckState::Checked,
                Some(Status::Installing {
                    version: v("0.2.0")
                })
            ),
            said("Installing 0.2.0", false)
        );
        assert_eq!(
            badge(
                CheckState::Checked,
                Some(Status::Ready {
                    version: v("0.2.0"),
                    notes_url: None
                })
            ),
            said("0.2.0 is ready", true)
        );
        assert_eq!(
            badge(
                CheckState::Checked,
                Some(Status::Failed {
                    version: v("0.2.0"),
                    message: "The download was damaged. Try again."
                })
            ),
            said("0.2.0 is available", true)
        );
    }

    /// The row sits after the Game version row in the Aero Title Screen section. This test
    /// binary is no portable install, so it is greyed without a button; a click on "Check now"
    /// (as the menu sends it) still reaches the updater, which here finds no install, and
    /// clicks elsewhere do not.
    #[test]
    fn the_update_row_follows_the_game_version_row_and_its_click_reaches_the_updater() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = crate::app::config::ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: crate::app::config::LoginMode::Offline("Dev".to_owned()),
            ..crate::app::config::ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
            return;
        }
        let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        let index = client
            .mods
            .settings
            .index_of(MENU_MOD_ID)
            .expect("the title screen's mod");
        client.fill_menu_rows_at(index);
        let rows = client.mods.rows[index].rows();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].label, "Game version");
        let row = &rows[1];
        assert_eq!(row.key, UPDATE_ROW);
        assert_eq!(row.label, "Check for updates");
        assert_eq!(row.badge, "Not in this build");
        assert!(row.muted && row.buttons == [None, None] && !row.cycle);

        for other in [
            ModEvent::RowAction {
                mod_id: MENU_MOD_ID,
                row: 1,
                action: 0,
            },
            ModEvent::RowAction {
                mod_id: "waypoints",
                row: UPDATE_ROW,
                action: 0,
            },
            ModEvent::RowCycle {
                mod_id: MENU_MOD_ID,
                row: UPDATE_ROW,
                forward: true,
            },
        ] {
            client.mods.events.push(other);
            client.update_menu_frame();
            client.mods.events.clear();
            assert!(!client.aero.update.unavailable, "{other:?}");
        }
        client.mods.events.push(ModEvent::RowAction {
            mod_id: MENU_MOD_ID,
            row: UPDATE_ROW,
            action: 0,
        });
        client.update_menu_frame();
        assert!(
            client.aero.update.unavailable,
            "the click looked for an install"
        );
        assert!(client.aero.update.updater.is_none());
    }

    #[test]
    fn a_development_build_never_starts_the_updater() {
        // The test binary is not in a portable install: the option is on by default, and still
        // nothing starts.
        let settings = mc_mods::ModSettings::new();
        assert!(settings.bool("aero_title", CHECK_OPTION));
        let mut ui = UpdateUi::default();
        let mut notice = UpdateNotice::default();
        ui.title_shown();
        sync_notice(&mut ui, &mut notice, &settings, None);
        assert!(ui.updater.is_none());
        assert!(ui.unavailable);
        assert_eq!(notice.generation(), 0);
        // Nor does "Check now".
        ui.check_now();
        assert!(ui.updater.is_none());
        assert!(!ui.can_check());
    }

    /// A card of the client's own (the Graphics API's) shows while the updater has nothing to
    /// say, gives way to the updater's card, and comes back after it.
    #[test]
    fn the_clients_own_card_shows_while_the_updater_says_nothing() {
        let mut notice = UpdateNotice::default();
        let own = NoticeView {
            title: "DirectX 12 couldn't start on this PC".to_owned(),
            detail: String::new(),
            progress: false,
            buttons: vec![NoticeButton::Ok],
        };
        show(&mut notice, 0, None, None);
        assert_eq!(notice.generation(), 0, "nothing at all");
        show(&mut notice, 0, None, Some((OTHER_CARD, &own)));
        assert_eq!(notice.generation(), OTHER_CARD);
        let update = NoticeView {
            title: "Aero Client 9.9.9 is available".to_owned(),
            ..own.clone()
        };
        show(&mut notice, 5, Some(&update), Some((OTHER_CARD, &own)));
        assert_eq!(notice.generation(), 5, "the updater's card wins");
        show(&mut notice, 6, None, Some((OTHER_CARD, &own)));
        assert_eq!(notice.generation(), OTHER_CARD, "and gives the place back");
        show(&mut notice, 6, None, None);
        assert_eq!(notice.generation(), 6, "closed: the updater's (empty) card");
    }
}
