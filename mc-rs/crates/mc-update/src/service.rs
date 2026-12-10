//! The updater as the client runs it: one background thread that checks, downloads, verifies and
//! stages, and a [`Status`] the title screen reads.
//!
//! Nothing here touches the frame: the title screen compares [`Updater::generation`] (one atomic
//! load) and takes the status lock only when it changed; the download's progress is two relaxed
//! atomic loads while it is shown. Outside a portable install the client never creates an
//! [`Updater`]. With automatic checks off it creates one only when the player clicks "Check now";
//! until then no thread exists and nothing is read or sent.
//!
//! When GitHub is asked (`check_due`): by the automatic check ([`Updater::check`], sent each
//! time the title screen shows) the first time each launch, however recent the last launch's
//! check, and again once this launch's last check is [`ServiceConfig::check_interval`] old; by
//! "Check now" ([`Updater::check_now`]) at once. After GitHub answers that this address asks too
//! often, neither asks until the interval has passed.
//!
//! The thread never panics on bad input (every failure is a [`UpdateError`] turned into a status
//! and a log line), because the client's panic hook would report any panic as a game crash.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use crate::error::UpdateError;
use crate::github::{self, ReleaseInfo};
use crate::helper;
use crate::install::{InstallPaths, Platform};
use crate::net::{self, HttpPolicy, Progress};
use crate::stage::{self, Limits};
use crate::state::{self, StagedUpdate, UpdateState};
use crate::verify;
use crate::version::{self, Version};

/// What the title screen's update card shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Nothing.
    Idle,
    /// A newer release can be downloaded: "Aero Client 0.2.0 is available".
    Available {
        /// Its version.
        version: String,
        /// Its release page.
        notes_url: Option<String>,
    },
    /// Downloading ([`Updater::progress`]).
    Downloading {
        /// Its version.
        version: String,
    },
    /// Checking and unpacking the download.
    Installing {
        /// Its version.
        version: String,
    },
    /// Staged: "Restart to update".
    Ready {
        /// Its version.
        version: String,
        /// Its release page.
        notes_url: Option<String>,
    },
    /// The download or its checks failed.
    Failed {
        /// Its version.
        version: String,
        /// [`UpdateError::player_message`].
        message: &'static str,
    },
    /// The last restart did not apply an update, or rolled it back.
    RolledBack {
        /// The version that did not work.
        version: String,
        /// The version running now.
        kept: String,
        /// Whether it can be offered again: it was not applied for a
        /// passing reason (a file held open during the swap, staged files that changed) rather
        /// than marked as failing on this PC (it did not start, or failed its self-test).
        offered_again: bool,
    },
}

/// How the last check went, for the menu's "Check for updates" row ([`Updater::check_state`]).
/// What a check found is in [`Status`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum CheckState {
    /// Not checked yet this launch.
    #[default]
    NotChecked,
    /// Asking GitHub now.
    Checking,
    /// GitHub answered.
    Checked,
    /// GitHub could not be reached, or its answer could not be read.
    Failed,
    /// GitHub answered that this address asks too often: no check, automatic or asked for,
    /// until [`ServiceConfig::check_interval`] has passed.
    RateLimited,
}

impl CheckState {
    fn from_u8(value: u8) -> CheckState {
        match value {
            1 => CheckState::Checking,
            2 => CheckState::Checked,
            3 => CheckState::Failed,
            4 => CheckState::RateLimited,
            _ => CheckState::NotChecked,
        }
    }
}

/// How the updater is set up.
#[derive(Debug, Clone)]
pub struct ServiceConfig {
    /// `owner/name`.
    pub repo: String,
    /// Which URLs may be fetched.
    pub policy: HttpPolicy,
    /// The Ed25519 key releases must be signed with (`None`: no signature needed).
    pub public_key: Option<[u8; 32]>,
    /// This build's version.
    pub current: Version,
    /// How old this launch's last check must be before the automatic check asks again, and how
    /// long a rate limit from GitHub holds off every check.
    pub check_interval: Duration,
    /// Install releases verified by their SHA-256 alone when there is no `public_key`. Never in
    /// the shipped configuration: both hashes come from the same GitHub release, so whoever can
    /// publish a release could ship code to every player. Without a key the shipped updater
    /// only tells the player about a new version and links its release page.
    pub allow_unsigned_install: bool,
}

impl ServiceConfig {
    /// The shipped configuration: [`crate::REPO`] on GitHub, the compiled-in key (without one,
    /// notify only). An unusable repository name or a malformed compiled-in key is an error, and
    /// the client then never starts the updater (it fails closed).
    pub fn shipped() -> Result<ServiceConfig, UpdateError> {
        if !github::valid_repo(crate::REPO) {
            return Err(UpdateError::BadRelease(
                "the build's repository name is not owner/name".to_owned(),
            ));
        }
        Ok(ServiceConfig {
            repo: crate::REPO.to_owned(),
            policy: shipped_policy()?,
            public_key: verify::compiled_public_key()?,
            current: version::current(),
            check_interval: crate::CHECK_INTERVAL,
            allow_unsigned_install: false,
        })
    }

    /// Whether this configuration downloads and installs updates (a key is compiled in), or
    /// only tells the player about them.
    #[must_use]
    pub fn can_install(&self) -> bool {
        self.public_key.is_some() || self.allow_unsigned_install
    }
}

/// Where the shipped configuration fetches from: GitHub ([`HttpPolicy::github`]).
#[cfg(not(feature = "test-release-server"))]
#[allow(clippy::unnecessary_wraps)]
fn shipped_policy() -> Result<HttpPolicy, UpdateError> {
    Ok(HttpPolicy::github())
}

/// Where a build with the `test-release-server` feature (never a shipped one) fetches from:
/// the test release server [`net::TEST_SERVER_ENV`] names, else GitHub like a shipped build. A
/// value that is not `http://127.0.0.1:<port>` turns the updater off.
#[cfg(feature = "test-release-server")]
fn shipped_policy() -> Result<HttpPolicy, UpdateError> {
    Ok(net::test_server_policy()?.unwrap_or_else(HttpPolicy::github))
}

struct Shared {
    generation: AtomicU64,
    status: Mutex<Status>,
    progress: Progress,
    cancel: AtomicBool,
    /// Commands the worker has finished (tests wait on it).
    processed: AtomicU64,
    /// A [`CheckState`].
    check: AtomicU8,
}

impl Shared {
    fn set_check(&self, state: CheckState) {
        self.check.store(state as u8, Ordering::Release);
    }

    fn set(&self, status: Status) {
        let mut current = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != status {
            *current = status;
            self.generation.fetch_add(1, Ordering::Release);
        }
    }

    fn get(&self) -> Status {
        self.status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

enum Command {
    Check {
        /// "Check now": the interval does not hold it off.
        manual: bool,
    },
    Download,
    Later,
    DismissFailure,
    Shutdown,
}

/// The client's handle on the updater thread. Dropping it stops the thread (a download in
/// progress is cancelled).
pub struct Updater {
    shared: Arc<Shared>,
    commands: mpsc::Sender<Command>,
    paths: InstallPaths,
    can_install: bool,
}

impl std::fmt::Debug for Updater {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Updater")
            .field("status", &self.shared.get())
            .finish_non_exhaustive()
    }
}

impl Updater {
    /// Start the updater thread for the install at `paths`. It first shows what the saved state
    /// holds (a rolled-back update, a staged one, one found by an earlier check) and then waits
    /// for [`Updater::check`], [`Updater::check_now`] or [`Updater::download`].
    pub fn start(paths: InstallPaths, config: ServiceConfig) -> Result<Updater, UpdateError> {
        let shared = Arc::new(Shared {
            generation: AtomicU64::new(1),
            status: Mutex::new(Status::Idle),
            progress: Progress::default(),
            cancel: AtomicBool::new(false),
            processed: AtomicU64::new(0),
            check: AtomicU8::new(CheckState::NotChecked as u8),
        });
        let (commands, receiver) = mpsc::channel();
        let can_install = config.can_install();
        let worker = Worker {
            paths: paths.clone(),
            config,
            shared: Arc::clone(&shared),
            runtime: None,
            http: None,
            asked_unix: None,
        };
        std::thread::Builder::new()
            .name("aero-updater".to_owned())
            .spawn(move || worker.run(&receiver))
            .map_err(|error| UpdateError::io("starting the updater thread", error))?;
        Ok(Updater {
            shared,
            commands,
            paths,
            can_install,
        })
    }

    /// Whether Update can download and install (a key is compiled in), or the card only links
    /// the release page ([`ServiceConfig::can_install`]).
    #[must_use]
    pub fn can_install(&self) -> bool {
        self.can_install
    }

    /// Changes whenever [`Updater::status`] does (one atomic load).
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Acquire)
    }

    /// What to show now.
    #[must_use]
    pub fn status(&self) -> Status {
        self.shared.get()
    }

    /// Commands the updater thread has finished (tests).
    #[cfg(test)]
    pub(crate) fn processed(&self) -> u64 {
        self.shared.processed.load(Ordering::Acquire)
    }

    /// `(bytes received, bytes expected)` of the download.
    #[must_use]
    pub fn progress(&self) -> (u64, u64) {
        (
            self.shared.progress.done.load(Ordering::Relaxed),
            self.shared.progress.total.load(Ordering::Relaxed),
        )
    }

    /// The automatic check, which the client sends each time its title screen shows: ask GitHub
    /// if this launch has not asked yet (however recent the last launch's check), or this
    /// launch's last check is [`ServiceConfig::check_interval`] old. Not while a rate limit
    /// holds.
    pub fn check(&self) {
        let _ = self.commands.send(Command::Check { manual: false });
    }

    /// "Check now": ask GitHub at once, whatever the interval says (only a rate limit holds it
    /// off), and offer a version the player said "Later" to again. [`Updater::check_state`] says
    /// [`CheckState::Checking`] from this call on; a call while it does is ignored.
    pub fn check_now(&self) {
        let checking = CheckState::Checking as u8;
        if self.shared.check.swap(checking, Ordering::AcqRel) == checking {
            return;
        }
        if self.commands.send(Command::Check { manual: true }).is_err() {
            self.shared.set_check(CheckState::Failed);
        }
    }

    /// How the last check went.
    #[must_use]
    pub fn check_state(&self) -> CheckState {
        CheckState::from_u8(self.shared.check.load(Ordering::Acquire))
    }

    /// Download, verify and stage the available release (the player clicked Update).
    pub fn download(&self) {
        self.shared.cancel.store(false, Ordering::Relaxed);
        let _ = self.commands.send(Command::Download);
    }

    /// Stop the download in progress.
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }

    /// The player said "Later": this version is not offered again.
    pub fn later(&self) {
        let _ = self.commands.send(Command::Later);
    }

    /// The player read the "couldn't update" message.
    pub fn dismiss_failure(&self) {
        let _ = self.commands.send(Command::DismissFailure);
    }

    /// "Restart to update": start the helper (a copy of this client) that applies the staged
    /// update once this process has exited. The caller quits the game right after `Ok`, and
    /// must only call this with no world loaded.
    pub fn restart_to_update(&self) -> Result<(), UpdateError> {
        let Status::Ready { version, .. } = self.status() else {
            return Err(UpdateError::Apply("no update is ready".to_owned()));
        };
        let staged = self.paths.staged_exe(&version);
        if !staged.is_file() {
            return Err(UpdateError::Apply("the staged update is gone".to_owned()));
        }
        helper::install_helper(&self.paths)?;
        helper::spawn_helper(&self.paths, helper::APPLY_FLAG, Some(&version))
            .map_err(|error| UpdateError::io("starting the update helper", error))
    }
}

impl Drop for Updater {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
        let _ = self.commands.send(Command::Shutdown);
    }
}

struct Worker {
    paths: InstallPaths,
    config: ServiceConfig,
    shared: Arc<Shared>,
    runtime: Option<tokio::runtime::Runtime>,
    http: Option<reqwest::Client>,
    /// When this launch last asked GitHub (Unix seconds).
    asked_unix: Option<u64>,
}

/// Whether a check asks GitHub ([`check_due`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Due {
    /// Ask now.
    Ask,
    /// The automatic check, while this launch's last check is under the interval old.
    Recent,
    /// GitHub's rate limit holds until the interval has passed.
    RateLimited,
}

/// Whether `then` is under `interval` seconds before `now` (a time after `now`, left by a clock
/// that went back, is not).
fn within(then: u64, now: u64, interval: u64) -> bool {
    then <= now && now - then < interval
}

/// When a check asks GitHub, at `now`: never while a rate limit GitHub answered with
/// (`rate_limited_unix`) is under `interval` old; "Check now" (`manual`) otherwise always; the
/// automatic check when this launch has not asked yet (`asked_unix`), whatever the last launch
/// did, or once this launch's last check is `interval` old.
fn check_due(
    rate_limited_unix: Option<u64>,
    asked_unix: Option<u64>,
    now: u64,
    interval: u64,
    manual: bool,
) -> Due {
    if rate_limited_unix.is_some_and(|then| within(then, now, interval)) {
        Due::RateLimited
    } else if !manual && asked_unix.is_some_and(|then| within(then, now, interval)) {
        Due::Recent
    } else {
        Due::Ask
    }
}

/// A release read back from `state.json` is checked again before it is used (the file is in the
/// install folder, and anyone can edit it): the archive's name must be the one its version gives
/// for the install's `platform` (it becomes a file name), and its size within the cap. URLs are
/// checked again when fetched.
fn saved_release_ok(release: &ReleaseInfo, platform: Platform) -> bool {
    let name = version::parse_release_tag(&release.version).map(|v| platform.asset_name(&v));
    name.as_deref() == Some(release.zip.name.as_str())
        && (1..=github::MAX_ZIP_BYTES).contains(&release.zip.size)
}

/// The worker's current-thread runtime, built on first use (a field-level borrow, so the rest of
/// the worker stays usable while it runs a request).
fn ensure_runtime(
    slot: &mut Option<tokio::runtime::Runtime>,
) -> Result<&tokio::runtime::Runtime, UpdateError> {
    if slot.is_none() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| UpdateError::io("starting the updater's runtime", error))?;
        *slot = Some(runtime);
    }
    slot.as_ref()
        .ok_or_else(|| UpdateError::Apply("no runtime".to_owned()))
}

impl Worker {
    fn run(mut self, commands: &mpsc::Receiver<Command>) {
        self.show_saved();
        self.shared.processed.fetch_add(1, Ordering::Release);
        while let Ok(command) = commands.recv() {
            match command {
                Command::Check { manual } => self.check(manual),
                Command::Download => self.download(),
                Command::Later => self.later(),
                Command::DismissFailure => self.dismiss_failure(),
                Command::Shutdown => break,
            }
            // Commands are rare (a title screen shown, a click): between them the thread holds no
            // runtime, connection pool or TLS state, only its stack. Rebuilt in milliseconds.
            self.http = None;
            self.runtime = None;
            self.shared.processed.fetch_add(1, Ordering::Release);
        }
    }

    fn newer(&self, version: &str) -> bool {
        version::parse_release_tag(version)
            .is_some_and(|version| version::is_newer(&version, &self.config.current))
    }

    /// The saved state, before any network: a failed update to report once, else an offer.
    fn show_saved(&mut self) {
        let failure = state::update(&self.paths, |state| {
            let failure = state
                .last_failure
                .as_mut()
                .filter(|failure| !failure.shown)?;
            failure.shown = true;
            let bad = state.bad_versions.contains(&failure.version);
            Some((failure.clone(), !bad))
        });
        if let Ok(Some((failure, offered_again))) = failure {
            self.shared.set(Status::RolledBack {
                version: failure.version,
                kept: failure.kept_version,
                offered_again,
            });
            return;
        }
        self.show_offer(&state::read(&self.paths));
    }

    /// The staged update ("Restart to update"), else the release found earlier, else nothing.
    fn show_offer(&self, state: &UpdateState) {
        let notes = |version: &str| {
            state
                .known_release
                .as_ref()
                .filter(|release| release.version == version)
                .and_then(|release| release.notes_url.clone())
        };
        if let Some(staged) = &state.staged {
            let exe = self.paths.staged_exe(&staged.version);
            if self.newer(&staged.version) && state.may_offer(&staged.version) && exe.is_file() {
                self.shared.set(Status::Ready {
                    version: staged.version.clone(),
                    notes_url: notes(&staged.version),
                });
                return;
            }
        }
        match &state.known_release {
            Some(release) if self.newer(&release.version) && state.may_offer(&release.version) => {
                self.shared.set(Status::Available {
                    version: release.version.clone(),
                    notes_url: release.notes_url.clone(),
                });
            }
            _ => self.shared.set(Status::Idle),
        }
    }

    fn http(&mut self) -> Result<reqwest::Client, UpdateError> {
        if self.http.is_none() {
            self.http = Some(net::client(&self.config.policy)?);
        }
        self.http
            .clone()
            .ok_or_else(|| UpdateError::Apply("no HTTP client".to_owned()))
    }

    /// A check ([`check_due`] says whether it asks GitHub). "Check now" (`manual`) also offers a
    /// version the player said "Later" to again.
    fn check(&mut self, manual: bool) {
        let now = crate::now_unix();
        let interval = self.config.check_interval.as_secs();
        let rate_limited = state::read(&self.paths).rate_limited_unix;
        match check_due(rate_limited, self.asked_unix, now, interval, manual) {
            Due::Ask => {}
            Due::Recent => return,
            Due::RateLimited => {
                self.shared.set_check(CheckState::RateLimited);
                return;
            }
        }
        self.asked_unix = Some(now);
        self.shared.set_check(CheckState::Checking);
        match self.fetch_release() {
            Ok(found) => {
                let saved = state::update(&self.paths, |state| {
                    state.last_check_unix = Some(now);
                    state.rate_limited_unix = None;
                    if manual {
                        state.dismissed_version = None;
                    }
                    state.known_release = found;
                    state.clone()
                });
                let showing_offer =
                    matches!(self.shared.get(), Status::Idle | Status::Available { .. });
                if let (Ok(state), true) = (saved, showing_offer) {
                    self.show_offer(&state);
                }
                self.shared.set_check(CheckState::Checked);
            }
            Err(UpdateError::RateLimited) => {
                tracing::info!("update check rate limited; next try after the interval");
                let _ = state::update(&self.paths, |state| {
                    state.last_check_unix = Some(now);
                    state.rate_limited_unix = Some(now);
                });
                self.shared.set_check(CheckState::RateLimited);
            }
            Err(error) => {
                tracing::info!(%error, "update check failed");
                self.shared.set_check(CheckState::Failed);
            }
        }
    }

    fn fetch_release(&mut self) -> Result<Option<ReleaseInfo>, UpdateError> {
        let http = self.http()?;
        let policy = self.config.policy.clone();
        let repo = self.config.repo.clone();
        let json = ensure_runtime(&mut self.runtime)?
            .block_on(net::fetch_latest_release(&http, &policy, &repo))?;
        let Some(json) = json else {
            return Ok(None);
        };
        let release = github::parse_release(&json)?;
        github::choose_release_for(
            &release,
            &self.config.current,
            &policy,
            self.config.public_key.is_some(),
            self.paths.platform,
        )
    }

    fn download(&mut self) {
        if !self.config.can_install() {
            tracing::warn!("no update signing key in this build: updates are announced only");
            return;
        }
        let state = state::read(&self.paths);
        let Some(release) = state.known_release.clone().filter(|release| {
            self.newer(&release.version) && saved_release_ok(release, self.paths.platform)
        }) else {
            return;
        };
        let version = release.version.clone();
        self.shared.set(Status::Downloading {
            version: version.clone(),
        });
        match self.download_and_stage(&release) {
            Ok(staged) => {
                let _ = state::update(&self.paths, |state| state.staged = Some(staged));
                tracing::info!(version = %version, "update ready");
                self.shared.set(Status::Ready {
                    version,
                    notes_url: release.notes_url.clone(),
                });
            }
            Err(error) => {
                let _ = std::fs::remove_dir_all(self.paths.download_dir());
                let _ = std::fs::remove_dir_all(self.paths.staging_root());
                if matches!(error, UpdateError::Cancelled) {
                    self.shared.set(Status::Available {
                        version,
                        notes_url: release.notes_url.clone(),
                    });
                } else {
                    tracing::warn!(%error, version = %version, "update download failed");
                    self.shared.set(Status::Failed {
                        version,
                        message: error.player_message(),
                    });
                }
            }
        }
    }

    fn download_and_stage(&mut self, release: &ReleaseInfo) -> Result<StagedUpdate, UpdateError> {
        let http = self.http()?;
        let policy = self.config.policy.clone();
        let key = self.config.public_key;
        let shared = Arc::clone(&self.shared);
        let download_dir = self.paths.download_dir();
        let _ = std::fs::remove_dir_all(&download_dir);
        std::fs::create_dir_all(&download_dir)
            .map_err(|error| UpdateError::io("creating the download folder", error))?;
        let part = download_dir.join(format!("{}.part", release.zip.name));
        let runtime = ensure_runtime(&mut self.runtime)?;
        let sha256 = runtime.block_on(net::download(
            &http,
            &policy,
            &release.zip.url,
            release.zip.size,
            &part,
            &shared.progress,
            &shared.cancel,
        ))?;
        let expected = match (&release.sha256, &release.sha256_asset) {
            (Some(hash), _) => hash.clone(),
            (None, Some(asset)) => {
                let bytes = runtime.block_on(net::fetch_small(&http, &policy, &asset.url))?;
                verify::parse_sha256_sidecar(&bytes, &release.zip.name)?
            }
            (None, None) => {
                return Err(UpdateError::BadRelease("no published SHA-256".to_owned()));
            }
        };
        if sha256 != expected {
            return Err(UpdateError::ChecksumMismatch);
        }
        if let Some(key) = key {
            let asset = release
                .signature_asset
                .as_ref()
                .ok_or_else(|| UpdateError::Signature("the .sig asset is missing".to_owned()))?;
            let bytes = runtime.block_on(net::fetch_small(&http, &policy, &asset.url))?;
            let signature = verify::parse_signature(&bytes)?;
            let message = verify::signed_message(&release.zip.name, &release.version, &sha256);
            verify::verify_signature(&key, message.as_bytes(), &signature)?;
        }
        shared.set(Status::Installing {
            version: release.version.clone(),
        });
        let zip = download_dir.join(&release.zip.name);
        std::fs::rename(&part, &zip)
            .map_err(|error| UpdateError::io("keeping the verified download", error))?;
        let _ = std::fs::remove_dir_all(self.paths.staging_root());
        let dest = self.paths.staging_dir(&release.version);
        let staged = stage::stage_release_for(
            &zip,
            &dest,
            &release.version,
            &Limits::default(),
            self.paths.platform,
        )?;
        let _ = std::fs::remove_dir_all(&download_dir);
        tracing::info!(
            version = %release.version,
            files = staged.files,
            bytes = staged.bytes,
            "update staged"
        );
        Ok(StagedUpdate {
            version: release.version.clone(),
            exe_sha256: staged.exe_sha256,
            zip_sha256: sha256,
        })
    }

    fn later(&mut self) {
        let version = match self.shared.get() {
            Status::Available { version, .. }
            | Status::Ready { version, .. }
            | Status::Failed { version, .. } => version,
            _ => return,
        };
        let _ = state::update(&self.paths, |state| {
            state.dismissed_version = Some(version);
        });
        self.shared.set(Status::Idle);
    }

    fn dismiss_failure(&mut self) {
        let _ = state::update(&self.paths, |state| {
            if let Some(failure) = &mut state.last_failure {
                failure.shown = true;
            }
        });
        self.show_offer(&state::read(&self.paths));
    }
}

#[cfg(test)]
mod tests {
    use super::{check_due, CheckState, Due};

    const HOUR: u64 = 60 * 60;
    const INTERVAL: u64 = 6 * HOUR;
    const NOW: u64 = 1_800_000_000;

    /// The automatic check asks once each launch whatever the last launch did, then again once
    /// this launch's check is the interval old; "Check now" asks whenever; a rate limit holds
    /// both off for the interval.
    #[test]
    fn checks_ask_each_launch_then_per_interval_and_never_under_a_rate_limit() {
        // A new launch has not asked yet (the age of the saved last check plays no part).
        assert_eq!(check_due(None, None, NOW, INTERVAL, false), Due::Ask);
        // The same launch: not again until its check is the interval old.
        for asked in [NOW, NOW - HOUR, NOW - INTERVAL + 1] {
            assert_eq!(
                check_due(None, Some(asked), NOW, INTERVAL, false),
                Due::Recent,
                "{}",
                NOW - asked
            );
            assert_eq!(
                check_due(None, Some(asked), NOW, INTERVAL, true),
                Due::Ask,
                "Check now"
            );
        }
        assert_eq!(
            check_due(None, Some(NOW - INTERVAL), NOW, INTERVAL, false),
            Due::Ask
        );
        // A rate limit holds off both, in this launch or a new one, for the interval.
        for manual in [false, true] {
            for asked in [None, Some(NOW - INTERVAL)] {
                assert_eq!(
                    check_due(Some(NOW - HOUR), asked, NOW, INTERVAL, manual),
                    Due::RateLimited
                );
                assert_eq!(
                    check_due(Some(NOW - INTERVAL + 1), asked, NOW, INTERVAL, manual),
                    Due::RateLimited
                );
                assert_eq!(
                    check_due(Some(NOW - INTERVAL), asked, NOW, INTERVAL, manual),
                    Due::Ask
                );
            }
        }
        // Times after now, left by a clock that went back, hold nothing off.
        assert_eq!(
            check_due(Some(NOW + HOUR), Some(NOW + HOUR), NOW, INTERVAL, false),
            Due::Ask
        );
    }

    #[test]
    fn check_states_survive_the_atomic() {
        for state in [
            CheckState::NotChecked,
            CheckState::Checking,
            CheckState::Checked,
            CheckState::Failed,
            CheckState::RateLimited,
        ] {
            assert_eq!(CheckState::from_u8(state as u8), state);
        }
        assert_eq!(CheckState::default(), CheckState::NotChecked);
    }
}
