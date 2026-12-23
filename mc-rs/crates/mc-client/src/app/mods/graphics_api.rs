//! The Graphics API option's client half (Video Settings, Windows only): what the running
//! session tells the option, the restart it offers, what happens when the chosen API can't
//! start, and the start check that keeps a crash at startup from repeating.
//!
//! - **The option** is `GameSettings::graphics_api` (`graphicsApi` in `options.txt`), read once
//!   when the shell builds the GPU context (`Gpu::for_window_choosing`); `MC_GPU_BACKEND` wins.
//!   [`Client::graphics_api_status`] gives Video Settings what the session runs on.
//! - **Restart now** ([`Client::graphics_api_restart`]) leaves the world or replay, asks `main`
//!   to start the game again the way it was started (`crate::restart`) and quits.
//! - **The screen mode**: on NVIDIA, Auto's API follows how the game starts (borderless
//!   fullscreen without vsync: DirectX 12; otherwise Vulkan). Moving the Borderless Fullscreen
//!   switch in the mod menu offers a restart over the menu when that changes the API the next
//!   start runs on away from this session's ([`Client::graphics_api_borderless_frame`]). F11 and
//!   VSync never ask: Video Settings' option shows the API the next start runs on, with its own
//!   Restart now.
//! - **DirectX 12's compiled shaders** are kept in `<gameDir>/cache/dx12-shaders` between starts
//!   ([`Client::graphics_api_before_start`]), so only a first start (or the first after an update
//!   that changed a shader) compiles them; `MC_DX12_SHADER_CACHE=0` keeps none.
//! - **Can't start**: an explicit API with no adapter, device or surface on this PC falls back to
//!   the other API inside the context. The option then goes back to Auto, and the title screen's
//!   card says what happened ([`Client::graphics_api_context_ready`]).
//! - **The start check**: from just before the window opens until the game has run loaded (the
//!   title screen, or a world started from the command line) for [`START_CHECK_SETTLE`], or
//!   exits without a crash, `<gameDir>/graphics-api-start.txt` says where the start is
//!   ([`StartRecord`]): before the GPU context, opening it on an API (the context names each API
//!   before it opens it), or running on an API; and whether a crash in that time was the GPU's
//!   (the panic hook asks [`is_gpu_panic`]; a lost device is, unless the Ray Traced shader pack
//!   was on, which then answers for it: `rt_loss.rs`). The next start blames the API named there
//!   only for a GPU failure ([`StartRecord::failed_api`]): a crash while that API was being opened
//!   (a graphics driver that crashes or hangs leaves nothing else behind), or a GPU crash while it
//!   ran. Any other crash, a killed process or a power cut changes nothing.
//! - **What a GPU failure changes** ([`plan_start`]): the API is remembered in
//!   `<gameDir>/graphics-api-failed.txt` ([`FailedApis`]). An explicit choice switches to the
//!   other API for good; Auto keeps the player's choice and uses the other API from then on
//!   ([`Client::graphics_api_request`]). Once both have failed nothing switches again: Vulkan,
//!   the platform default, and a card that says so. Choosing a remembered API again forgets its
//!   failure. Off Windows, or with `MC_GPU_BACKEND` set, none of this runs.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError, Weak};
use std::time::{Duration, Instant};

use mc_render::context::{
    auto_api_for, backend_label, recommended_api, AutoByStart, BackendOverride, GraphicsApiReport,
};
use mc_render::settings::GameSettings;
use mc_render::RenderError;
use mc_ui::screens::aero_title::update_notice::{NoticeButton, NoticeView};
use mc_ui::screens::options::graphics_api::{borderless_offer, GraphicsApiStatus, RestartLeaves};
use mc_ui::screens::yes_no::YesNoScreen;

use crate::app::driver::Ui;
use crate::app::Client;

/// The start check's file, in the game folder.
pub(crate) const START_CHECK_FILE: &str = "graphics-api-start.txt";

/// The graphics APIs a start on this PC failed on, one per line, in the game folder
/// ([`FailedApis`]).
pub(crate) const FAILED_APIS_FILE: &str = "graphics-api-failed.txt";

/// The folder in the game folder's `cache` that DirectX 12's compiled shaders are kept in.
pub(crate) const DX12_SHADER_CACHE_DIR: &str = "dx12-shaders";

/// Where DirectX 12 keeps the shaders it compiled, given `MC_DX12_SHADER_CACHE`'s value (`env`):
/// `<gameDir>/cache/dx12-shaders`, or nowhere with `0` (a start that compiles every shader, to
/// compare with).
fn dx12_shader_cache(game_dir: &Path, env: Option<&OsStr>) -> Option<PathBuf> {
    (env != Some(OsStr::new("0"))).then(|| game_dir.join("cache").join(DX12_SHADER_CACHE_DIR))
}

/// How long the game runs loaded before the start check is removed. A GPU that fails on the
/// first heavy frames (a lost device half a second into the title screen) still fails the start.
pub(crate) const START_CHECK_SETTLE: Duration = Duration::from_secs(5);

/// How often the panic hook tries for a start check another thread is writing, a millisecond
/// apart, before it leaves the crash unmarked.
const FAULT_LOCK_ATTEMPTS: u32 = 50;

/// The restart offer's buttons wake after this many client ticks (half a second), so a quick
/// second click on the switch cannot land on Restart now.
const OFFER_ARM_TICKS: i32 = 10;

/// The client's side of the Graphics API option.
#[derive(Debug, Default)]
pub(crate) struct GraphicsApiState {
    /// What Video Settings shows; `None` until the GPU context exists.
    status: Option<GraphicsApiStatus>,
    /// The title screen's card, until the player closes it: why the API changed.
    notice: Option<NoticeView>,
    /// The graphics APIs that failed at a start here, as this start left them.
    failed: FailedApis,
    /// This start's check, shared with the panic hook.
    check: StartCheck,
    /// The start check is still kept (one flag test per frame once it is gone).
    checking: bool,
    /// When the first frame after the load was drawn, while the start check is on.
    loaded_since: Option<Instant>,
    /// The Borderless Fullscreen switch as the last frame saw it (`None` before the first).
    borderless_seen: Option<bool>,
}

impl GraphicsApiState {
    /// The card to show on the title screen, if any.
    pub(crate) fn notice(&self) -> Option<&NoticeView> {
        self.notice.as_ref()
    }

    /// This start's check, for what learns of a lost device on another thread.
    pub(super) fn start_check(&self) -> StartCheck {
        self.check.clone()
    }

    /// The player closed the card.
    pub(crate) fn dismiss_notice(&mut self) {
        self.notice = None;
    }

    /// Before the window opens: act on the start check a start that ended early left (and on
    /// what failed before), then arm the check for this start. `settings` is the player's
    /// options, saved to `options` when an explicit choice is switched.
    fn check_start(&mut self, game_dir: &Path, settings: &mut GameSettings, options: &Path) {
        if !option_applies() {
            return;
        }
        let path = game_dir.join(START_CHECK_FILE);
        let record = std::fs::read_to_string(&path)
            .ok()
            .as_deref()
            .and_then(StartRecord::parse);
        let failed_last_time = record.and_then(StartRecord::failed_api);
        match (record, failed_last_time) {
            (_, Some(api)) => tracing::warn!(
                api = api.label(),
                "the last start failed on this graphics API's GPU work"
            ),
            (Some(record), None) => tracing::info!(
                ?record,
                "the last start ended early, not because of the graphics API: nothing changes"
            ),
            (None, None) => {}
        }
        let before = FailedApis::load(game_dir);
        let plan = plan_start(settings.graphics_api, before, failed_last_time);
        if plan.setting != settings.graphics_api {
            settings.graphics_api = plan.setting;
            save_options(settings, options);
        }
        if plan.failed != before {
            plan.failed.save(game_dir);
        }
        self.failed = plan.failed;
        if let Some(notice) = plan.notice {
            self.notice = Some(notice.view());
        }
        self.checking = self.check.arm(path, StartRecord::BEFORE_CONTEXT);
    }

    /// The API a start with the option at `setting` asks the GPU context for: an explicit choice,
    /// or for Auto the API it uses after a failure ([`FailedApis::auto_request`]).
    fn request(&self, setting: BackendOverride) -> BackendOverride {
        match setting {
            BackendOverride::Auto if option_applies() => self.failed.auto_request(),
            other => other,
        }
    }

    /// The GPU context is about to open `backend` (`None`: several at once).
    fn opening(&self, backend: Option<wgpu::Backend>) {
        if !self.checking {
            return;
        }
        self.check.update(|record| {
            record.phase = StartPhase::Context;
            record.api = backend.and_then(BackendOverride::for_backend);
        });
    }

    /// The GPU context exists ([`ContextFacts`], and how its API was chosen): what Video Settings
    /// shows; an explicit choice that could not start goes back to Auto and the title screen
    /// says so; the start check now runs on the API in use.
    fn context_ready(
        &mut self,
        context: &ContextFacts,
        report: GraphicsApiReport,
        settings: &mut GameSettings,
        (game_dir, options): (&Path, &Path),
    ) {
        let windows = cfg!(windows);
        // Auto's choice for each kind of start (borderless fullscreen without vsync or not): the
        // vendor table's, without an API that failed at a start here. What a start with Auto
        // really ran on, or what an explicit choice fell back to (the option is then back on
        // Auto), is Auto's choice for this start; when it is not the table's (no driver for
        // that API here, or it could not start), the table is not to be trusted for the other
        // kind of start either, and Auto stays on that API.
        let table = |borderless_without_vsync| {
            self.failed.auto_choice(auto_api_for(
                context.vendor,
                windows,
                borderless_without_vsync,
            ))
        };
        let mut auto_by_start = AutoByStart {
            borderless_without_vsync: table(true),
            otherwise: table(false),
        };
        let started_with_auto =
            report.env.unwrap_or(settings.graphics_api) == BackendOverride::Auto;
        if started_with_auto || report.fell_back_from.is_some() {
            if let Some(ran) = BackendOverride::for_backend(context.backend) {
                if report.fell_back_from.is_some()
                    || ran != auto_by_start.for_start(report.borderless_without_vsync)
                {
                    auto_by_start = AutoByStart::always(ran);
                }
            }
        }
        self.status = Some(GraphicsApiStatus {
            active: context.backend,
            adapter: context.adapter.clone(),
            auto_by_start,
            recommended: recommended_api(context.vendor, windows),
            env: report.env,
            fell_back_from: report.fell_back_from,
            borderless_without_vsync: report.borderless_without_vsync,
            // Filled in when Video Settings asks (`Client::graphics_api_status`).
            exclusive_fullscreen: false,
            now_borderless_without_vsync: report.borderless_without_vsync,
        });
        if !option_applies() {
            return;
        }
        if let Some(failed) = report.fell_back_from {
            if settings.graphics_api != BackendOverride::Auto {
                settings.graphics_api = BackendOverride::Auto;
                save_options(settings, options);
                self.notice = Some(notice_for(
                    failed,
                    backend_label(context.backend),
                    true,
                    false,
                ));
            } else if !self.failed.contains(failed) {
                // Auto (which never falls back in this sense by itself) asked for the API it uses
                // after a failure, and that one cannot start here at all: both are out, and Auto
                // rests on Vulkan without switching again.
                self.failed = self.failed.with(failed);
                self.failed.save(game_dir);
            }
        }
        if self.checking {
            self.check.update(|record| {
                record.phase = StartPhase::Running;
                record.api = BackendOverride::for_backend(context.backend);
            });
        }
    }

    /// A frame drawn with nothing loading: once the game has run loaded for
    /// [`START_CHECK_SETTLE`], the start check is removed. A flag test once it is gone.
    fn frame_loaded(&mut self) {
        if !self.checking {
            return;
        }
        let since = *self.loaded_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= START_CHECK_SETTLE {
            self.confirmed();
        }
    }

    /// This start's API is not to blame: the start check is removed.
    fn confirmed(&mut self) {
        if std::mem::take(&mut self.checking) {
            self.check.remove();
        }
    }

    /// The game loop ended with `error`: a lost device is the GPU failing, and the start check
    /// stays to say so; any other error is not a crash on this start's API (the window, or a
    /// context that no API could start: the context tried each one), and the check is removed.
    fn run_failed(&mut self, error: &RenderError) {
        if matches!(innermost(error), RenderError::DeviceLost(_)) {
            self.check.note_fault(StartFault::Gpu);
        } else {
            self.confirmed();
        }
    }
}

/// What the client keeps of the GPU context it got.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ContextFacts {
    /// The API it runs on.
    backend: wgpu::Backend,
    /// The adapter's PCI vendor id.
    vendor: u32,
    /// The GPU's name, as the driver gives it.
    adapter: String,
}

/// The error a render error wraps (adapter facts aside).
fn innermost(error: &RenderError) -> &RenderError {
    match error {
        RenderError::WithAdapter { source, .. } => innermost(source),
        other => other,
    }
}

/// Save `options.txt`; a failure is logged (the game goes on with the change in memory).
fn save_options(settings: &GameSettings, options: &Path) {
    if let Err(error) = settings.save(options) {
        tracing::warn!(%error, "could not save options.txt");
    }
}

/// Whether the option and the start check apply in this process: on Windows, without
/// `MC_GPU_BACKEND` deciding instead.
fn option_applies() -> bool {
    cfg!(windows) && BackendOverride::env_value().is_none()
}

// ---- The start check's record ---------------------------------------------------------------

/// Where a start is, as its check records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartPhase {
    /// No graphics API opened yet (the window is being made).
    Window,
    /// Opening the GPU context on the record's API: its instance, adapters or device.
    Context,
    /// The context runs on the record's API: the game loads, then runs its first seconds.
    Running,
}

impl StartPhase {
    const ALL: [Self; 3] = [Self::Window, Self::Context, Self::Running];

    fn as_str(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Context => "context",
            Self::Running => "running",
        }
    }
}

/// A crash during a checked start: the first one, as the panic hook or a lost device left it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartFault {
    /// The GPU's ([`is_gpu_panic`], or a lost device).
    Gpu,
    /// Any other crash, and a lost device that something else answers for
    /// ([`StartCheck::excuse_api`]).
    Other,
}

impl StartFault {
    const ALL: [Self; 2] = [Self::Gpu, Self::Other];

    fn as_str(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::Other => "other",
        }
    }
}

/// What the start check's file says: `phase=…`, `api=…` while one is known, `fault=…` once a
/// crash was recorded, one per line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StartRecord {
    pub(crate) phase: StartPhase,
    /// The API being opened or in use: Vulkan or DirectX 12; `None` while it is not known
    /// (several opened at once, or another API).
    pub(crate) api: Option<BackendOverride>,
    /// The first crash of the start, once one was recorded.
    pub(crate) fault: Option<StartFault>,
}

impl StartRecord {
    /// A start that has opened no graphics API yet.
    const BEFORE_CONTEXT: Self = Self {
        phase: StartPhase::Window,
        api: None,
        fault: None,
    };

    fn to_text(self) -> String {
        let mut text = format!("phase={}\n", self.phase.as_str());
        if let Some(api) = self.api {
            text.push_str(&format!("api={}\n", api.as_str()));
        }
        if let Some(fault) = self.fault {
            text.push_str(&format!("fault={}\n", fault.as_str()));
        }
        text
    }

    /// Read a start check's file; `None` when it is not one (damaged, or written by a build that
    /// did not record the phase: it then blames nothing).
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (mut phase, mut api, mut fault) = (None, None, None);
        for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
            let value = value.trim();
            match key.trim() {
                "phase" => phase = StartPhase::ALL.into_iter().find(|p| p.as_str() == value),
                "api" => {
                    api = BackendOverride::parse(value).filter(|api| *api != BackendOverride::Auto);
                }
                "fault" => fault = StartFault::ALL.into_iter().find(|f| f.as_str() == value),
                _ => {}
            }
        }
        Some(Self {
            phase: phase?,
            api,
            fault,
        })
    }

    /// The API a start that left this record failed on, when the failure was the GPU's: the API
    /// being opened when the start ended, unless the panic hook saw a crash that was not the
    /// GPU's (a graphics driver that crashes or hangs leaves nothing else behind); or the API in
    /// use when a GPU crash or a lost device ended it. Before the context, after a crash that was
    /// not the GPU's, or with no API known: `None`.
    #[must_use]
    pub(crate) fn failed_api(self) -> Option<BackendOverride> {
        let the_gpus = match self.phase {
            StartPhase::Window => false,
            StartPhase::Context => self.fault != Some(StartFault::Other),
            StartPhase::Running => self.fault == Some(StartFault::Gpu),
        };
        if the_gpus {
            self.api
        } else {
            None
        }
    }
}

/// This start's check while it is kept: its file and what the file says.
#[derive(Debug)]
struct ActiveCheck {
    path: PathBuf,
    record: StartRecord,
}

/// Where a start check lives while it is kept.
type CheckSlot = Mutex<Option<ActiveCheck>>;

/// This start's check, shared with the panic hook ([`note_crash`]), which runs on whichever
/// thread panicked. Empty before the check is armed and once it is removed.
#[derive(Debug, Default, Clone)]
pub(super) struct StartCheck(Arc<CheckSlot>);

impl StartCheck {
    fn lock(&self) -> MutexGuard<'_, Option<ActiveCheck>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Write `record` as this start's check at `path`. `false` when it could not be written: no
    /// check is kept then.
    fn arm(&self, path: PathBuf, record: StartRecord) -> bool {
        let written = std::fs::write(&path, record.to_text()).is_ok();
        *self.lock() = written.then_some(ActiveCheck { path, record });
        written
    }

    /// Change the record, rewriting the file when it changed.
    fn update(&self, change: impl FnOnce(&mut StartRecord)) {
        Self::change(&mut self.lock(), change);
    }

    fn change(slot: &mut Option<ActiveCheck>, edit: impl FnOnce(&mut StartRecord)) {
        let Some(active) = slot.as_mut() else {
            return;
        };
        let before = active.record;
        edit(&mut active.record);
        if active.record == before {
            return;
        }
        if let Err(error) = std::fs::write(&active.path, active.record.to_text()) {
            // A file left saying less than the truth could blame an API wrongly: stop checking.
            tracing::warn!(%error, "could not update the graphics API start check; removing it");
            let _ = std::fs::remove_file(&active.path);
            *slot = None;
        }
    }

    /// A crash during this start; the first one is kept. Called from the panic hook too, on any
    /// thread: a check the panicking thread holds itself (a panic while the file is written) is
    /// not waited for, and neither is one another thread holds for longer than a few
    /// milliseconds.
    fn note_fault(&self, fault: StartFault) {
        let mark = |slot: &mut Option<ActiveCheck>| {
            Self::change(slot, |record| {
                record.fault.get_or_insert(fault);
            });
        };
        for _ in 0..FAULT_LOCK_ATTEMPTS {
            match self.0.try_lock() {
                Ok(mut slot) => return mark(&mut slot),
                Err(TryLockError::Poisoned(poisoned)) => return mark(&mut poisoned.into_inner()),
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    /// The device was lost, and something else than the graphics API answers for it: this start's
    /// API is not blamed, whatever crashes after this. On any thread, as [`Self::note_fault`].
    pub(super) fn excuse_api(&self) {
        self.note_fault(StartFault::Other);
    }

    /// Remove the file; the check ends.
    fn remove(&self) {
        let Some(active) = self.lock().take() else {
            return;
        };
        if let Err(error) = std::fs::remove_file(&active.path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(%error, "could not remove the graphics API start check");
            }
        }
    }

    /// What the file says now; `None` once the check ended.
    #[cfg(test)]
    fn record(&self) -> Option<StartRecord> {
        self.lock().as_ref().map(|active| active.record)
    }
}

/// The start check the panic hook marks: the game's own, armed by
/// [`Client::graphics_api_before_start`]. A test's client is never registered here, so another
/// test's deliberate panic cannot mark it.
static CRASH_WATCH: Mutex<Option<Weak<CheckSlot>>> = Mutex::new(None);

/// The panic hook (`crash::install_panic_hook`, a crash that is not contained): while a start
/// is checked, mark whether the crash at `file` saying `message` is the GPU's. The first crash
/// decides.
pub(crate) fn note_crash(file: Option<&str>, message: &str) {
    let watched = CRASH_WATCH
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(Weak::upgrade);
    if let Some(check) = watched {
        note_crash_in(&StartCheck(check), file, message);
    }
}

fn note_crash_in(check: &StartCheck, file: Option<&str>, message: &str) {
    let fault = if is_gpu_panic(file, message) {
        StartFault::Gpu
    } else {
        StartFault::Other
    };
    check.note_fault(fault);
}

// ---- Which crashes are the GPU's ------------------------------------------------------------

/// The crates a panic is the GPU's inside of: wgpu and its core, hardware and type layers, the
/// shader translator, the DirectX 12 memory allocators and the Vulkan bindings.
const GPU_CRATES: [&str; 10] = [
    "wgpu",
    "wgpu-core",
    "wgpu-hal",
    "wgpu-types",
    "wgpu-naga-bridge",
    "naga",
    "naga-types",
    "gpu-allocator",
    "range-alloc",
    "ash",
];

/// The renderer's device code: its files that hold the device, its queue and their health.
const RENDERER_DEVICE_FILES: [&str; 4] =
    ["context.rs", "gpu_health.rs", "frame_pipe.rs", "upload.rs"];

/// Whether a panic at `file` (its location) saying `message` is the GPU failing: raised inside
/// the graphics library ([`GPU_CRATES`]) or the renderer's device code, or wgpu's own report of
/// a validation, out-of-memory or internal error (a rejected shader or pipeline among them),
/// wherever it was raised. A bounds check wgpu makes for its caller is located at the caller and
/// stays the caller's.
#[must_use]
pub(crate) fn is_gpu_panic(file: Option<&str>, message: &str) -> bool {
    message.starts_with("wgpu error:") || file.is_some_and(is_gpu_source)
}

/// Whether a source path is a [`GPU_CRATES`] crate's (`<crate>/src/…`: in cargo's registry
/// `<crate>-<version>`, vendored or in a git checkout `<crate>`) or a
/// [`RENDERER_DEVICE_FILES`] file of the renderer. Absolute in a development build, starting at
/// the remapped `cargo` or `mc-rs` folder in a packaged one; either separator.
fn is_gpu_source(file: &str) -> bool {
    let parts: Vec<&str> = file
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    let in_gpu_crate = parts.windows(2).any(|pair| {
        pair[1] == "src" && GPU_CRATES.iter().any(|name| is_crate_folder(pair[0], name))
    });
    let device_code = matches!(
        parts.as_slice(),
        [.., "mc-render", "src", name] if RENDERER_DEVICE_FILES.contains(name)
    );
    in_gpu_crate || device_code
}

/// Whether `folder` holds crate `name`: `name` itself, or `name-<version>`.
fn is_crate_folder(folder: &str, name: &str) -> bool {
    folder.strip_prefix(name).is_some_and(|rest| {
        rest.is_empty()
            || rest
                .strip_prefix('-')
                .is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit()))
    })
}

// ---- What failed before, and what a start does about it -------------------------------------

/// The graphics APIs a start on this PC failed on (a GPU failure, [`StartRecord::failed_api`]),
/// kept in [`FAILED_APIS_FILE`]: Auto stops using them, and an explicit choice is switched at
/// most once because of them ([`plan_start`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct FailedApis {
    vulkan: bool,
    dx12: bool,
}

impl FailedApis {
    /// Whether `api` failed (never Auto).
    #[must_use]
    pub(crate) fn contains(self, api: BackendOverride) -> bool {
        match api {
            BackendOverride::Vulkan => self.vulkan,
            BackendOverride::Dx12 => self.dx12,
            BackendOverride::Auto => false,
        }
    }

    #[must_use]
    fn with(self, api: BackendOverride) -> Self {
        self.set(api, true)
    }

    #[must_use]
    fn without(self, api: BackendOverride) -> Self {
        self.set(api, false)
    }

    fn set(mut self, api: BackendOverride, failed: bool) -> Self {
        match api {
            BackendOverride::Vulkan => self.vulkan = failed,
            BackendOverride::Dx12 => self.dx12 = failed,
            BackendOverride::Auto => {}
        }
        self
    }

    /// What a start with Auto asks the GPU context for: Auto itself, or the API that has not
    /// failed; Vulkan, the platform default, once both have.
    #[must_use]
    pub(crate) fn auto_request(self) -> BackendOverride {
        match (self.vulkan, self.dx12) {
            (false, false) => BackendOverride::Auto,
            (true, false) => BackendOverride::Dx12,
            (false, true) | (true, true) => BackendOverride::Vulkan,
        }
    }

    /// What Auto runs on, given what it picks with nothing failed (`otherwise`).
    #[must_use]
    fn auto_choice(self, otherwise: BackendOverride) -> BackendOverride {
        match self.auto_request() {
            BackendOverride::Auto => otherwise,
            api => api,
        }
    }

    fn parse(text: &str) -> Self {
        text.lines()
            .filter_map(BackendOverride::parse)
            .fold(Self::default(), Self::with)
    }

    fn to_text(self) -> String {
        [BackendOverride::Vulkan, BackendOverride::Dx12]
            .into_iter()
            .filter(|&api| self.contains(api))
            .map(|api| format!("{}\n", api.as_str()))
            .collect()
    }

    /// The game folder's record; nothing failed when there is none.
    #[must_use]
    pub(crate) fn load(game_dir: &Path) -> Self {
        std::fs::read_to_string(game_dir.join(FAILED_APIS_FILE))
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    /// Keep this as the game folder's record (none when nothing failed).
    fn save(self, game_dir: &Path) {
        let path = game_dir.join(FAILED_APIS_FILE);
        let result = if self == Self::default() {
            match std::fs::remove_file(&path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                other => other,
            }
        } else {
            mc_core::durable::write_atomic(&path, self.to_text().as_bytes())
        };
        if let Err(error) = result {
            tracing::warn!(%error, "could not save which graphics APIs failed to start");
        }
    }
}

/// What a start does about the last start's failure ([`plan_start`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StartPlan {
    /// The option from now on.
    pub(crate) setting: BackendOverride,
    /// What failed, from now on.
    pub(crate) failed: FailedApis,
    /// The title screen's card.
    pub(crate) notice: Option<StartNotice>,
}

/// The title screen's card after a start failed on its graphics API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StartNotice {
    /// The explicit choice `failed` was switched to `instead` for good.
    Switched {
        failed: BackendOverride,
        instead: BackendOverride,
    },
    /// Auto, still the option, uses `instead` from now on.
    AutoLearned {
        failed: BackendOverride,
        instead: BackendOverride,
    },
    /// Both APIs failed: Vulkan from now on, and nothing switches any more.
    BothFailed,
}

impl StartNotice {
    /// The card.
    #[must_use]
    pub(crate) fn view(self) -> NoticeView {
        let card = |title: String, detail: String| NoticeView {
            title,
            detail,
            progress: false,
            buttons: vec![NoticeButton::Ok],
        };
        match self {
            Self::Switched { failed, instead } => notice_for(failed, instead.label(), false, true),
            Self::AutoLearned { failed, instead } => card(
                format!("{} didn't start last time", failed.label()),
                format!(
                    "Auto uses {} from now on (Video Settings > Graphics API).",
                    instead.label()
                ),
            ),
            Self::BothFailed => card(
                "Neither Vulkan nor DirectX 12 started".to_owned(),
                "Aero Client is using Vulkan. Updating your graphics driver may help.".to_owned(),
            ),
        }
    }
}

/// What a start does with the API the last start failed on (`failed_last_time`,
/// [`StartRecord::failed_api`]) and the ones that failed before (`failed`), for the option
/// `setting`:
///
/// - an explicit choice of a remembered API forgets it first: the player asked for it again;
/// - the API that failed is remembered;
/// - once both are remembered nothing switches any more: Vulkan, the platform default (an
///   explicit choice is set to it, Auto uses it), and a card that says both failed;
/// - otherwise an explicit choice switches to the other API for good, and Auto stays the option
///   and uses the other API from now on ([`FailedApis::auto_request`]).
#[must_use]
pub(crate) fn plan_start(
    setting: BackendOverride,
    failed: FailedApis,
    failed_last_time: Option<BackendOverride>,
) -> StartPlan {
    let mut failed = match setting {
        BackendOverride::Auto => failed,
        chosen => failed.without(chosen),
    };
    let Some(api) = failed_last_time else {
        return StartPlan {
            setting,
            failed,
            notice: None,
        };
    };
    failed = failed.with(api);
    let instead = api.other();
    let auto = setting == BackendOverride::Auto;
    if failed.contains(instead) {
        return StartPlan {
            setting: if auto {
                setting
            } else {
                BackendOverride::Vulkan
            },
            failed,
            notice: Some(StartNotice::BothFailed),
        };
    }
    StartPlan {
        setting: if auto { setting } else { instead },
        failed,
        notice: Some(if auto {
            StartNotice::AutoLearned {
                failed: api,
                instead,
            }
        } else {
            StartNotice::Switched {
                failed: api,
                instead,
            }
        }),
    }
}

/// The card after `failed` could not start and `used` runs instead; `back_to_auto` when the
/// option went back to Auto (otherwise it was set to `used`).
#[must_use]
pub(crate) fn notice_for(
    failed: BackendOverride,
    used: &str,
    back_to_auto: bool,
    last_time: bool,
) -> NoticeView {
    let title = if last_time {
        format!("{} didn't start last time", failed.label())
    } else {
        format!("{} couldn't start on this PC", failed.label())
    };
    let detail = if back_to_auto {
        format!("Aero Client is using {used}. Graphics API is back on Auto.")
    } else {
        format!("Aero Client is using {used} now (Video Settings > Graphics API).")
    };
    NoticeView {
        title,
        detail,
        progress: false,
        buttons: vec![NoticeButton::Ok],
    }
}

impl Client {
    /// Before the window opens (`main`): act on a start check left by a start that failed on its
    /// graphics API (and on what failed before), then arm the check for this start, which the
    /// panic hook marks from now on. DirectX 12 keeps its compiled shaders in the game folder.
    pub fn graphics_api_before_start(&mut self) {
        mc_render::context::set_dx12_shader_cache_dir(dx12_shader_cache(
            &self.config.game_dir,
            std::env::var_os("MC_DX12_SHADER_CACHE").as_deref(),
        ));
        self.graphics_api_check_start();
        *CRASH_WATCH.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(Arc::downgrade(&self.graphics_api.check.0));
    }

    /// [`Client::graphics_api_before_start`] without the panic hook's part.
    fn graphics_api_check_start(&mut self) {
        let options = self.config.options_path();
        self.graphics_api
            .check_start(&self.config.game_dir, &mut self.settings, &options);
    }

    /// The API the GPU context is asked for (`main`, after
    /// [`Client::graphics_api_before_start`]): the option, or for Auto the API it uses after a
    /// failure. `MC_GPU_BACKEND` still wins inside the context.
    #[must_use]
    pub fn graphics_api_request(&self) -> BackendOverride {
        self.graphics_api.request(self.settings.graphics_api)
    }

    /// `ShellApp::graphics_api_opening`: the GPU context is about to open `backend`.
    pub(crate) fn graphics_api_opening_backend(&mut self, backend: Option<wgpu::Backend>) {
        self.graphics_api.opening(backend);
    }

    /// The GPU context exists (`ShellApp::init`): remember what the session runs on for Video
    /// Settings; an explicit API that could not start puts the option back to Auto, and the
    /// title screen says so. The start check now names the API in use.
    pub(crate) fn graphics_api_context_ready(&mut self, gpu: &mc_render::Gpu) {
        let info = gpu.adapter_info();
        let context = ContextFacts {
            backend: info.backend,
            vendor: info.vendor,
            adapter: info.name.clone(),
        };
        let options = self.config.options_path();
        self.graphics_api.context_ready(
            &context,
            gpu.graphics_api(),
            &mut self.settings,
            (&self.config.game_dir, &options),
        );
    }

    /// A frame drawn with nothing loading (the shell's frame): once the game has run loaded for
    /// [`START_CHECK_SETTLE`], the start check is removed. A flag test once it is gone.
    pub(crate) fn graphics_api_frame_loaded(&mut self) {
        self.graphics_api.frame_loaded();
    }

    /// The game has run loaded for [`START_CHECK_SETTLE`] ([`Client::graphics_api_frame_loaded`]),
    /// or it ended without a crash or with a failure that is not the GPU's (`main`): this start's
    /// API is not to blame, and the start check is removed. A flag test once it is gone.
    pub fn graphics_api_start_confirmed(&mut self) {
        self.graphics_api.confirmed();
    }

    /// `ShellApp::device_lost`: the GPU failed; the start check, while kept, says so.
    pub(crate) fn graphics_api_device_lost(&mut self) {
        self.graphics_api.check.note_fault(StartFault::Gpu);
    }

    /// The game loop ended with `error` (`main`): a lost device leaves the start check saying the
    /// GPU failed; any other error removes it ([`Client::graphics_api_start_confirmed`]).
    pub fn graphics_api_run_failed(&mut self, error: &RenderError) {
        self.graphics_api.run_failed(error);
    }

    /// What Video Settings' Graphics API option shows besides the setting, with the screen mode
    /// the game is in now; `None` off Windows (the option is hidden there) and before the GPU
    /// context exists.
    pub(crate) fn graphics_api_status(&self) -> Option<GraphicsApiStatus> {
        if !cfg!(windows) {
            return None;
        }
        let mut status = self.graphics_api.status.clone()?;
        status.exclusive_fullscreen = self.m3.exclusive_fullscreen;
        status.refresh_screen_mode(&self.settings);
        Some(status)
    }

    /// Video Settings' Restart now (`Action::RestartGame`), and the restart offer's: leave the
    /// world or replay, then quit with a restart asked for; `main` starts the game again once
    /// everything is saved.
    pub(crate) fn graphics_api_restart(&mut self) {
        tracing::info!("restarting to apply the graphics API");
        crate::restart::request();
        if self.session.is_some() {
            self.disconnect();
        }
        self.quit();
    }

    /// Once a frame, after `Client::m3_frame` read the mod settings: when the Borderless
    /// Fullscreen switch moved in the mod menu and that changed the API Auto runs on from the
    /// next start away from this session's ([`GraphicsApiStatus::borderless_switch_offer`]),
    /// the restart offer goes over the menu. One `bool` compare while the switch stays put.
    pub(crate) fn graphics_api_borderless_frame(&mut self) {
        let borderless = !self.m3.exclusive_fullscreen;
        if self.graphics_api.borderless_seen.replace(borderless) != Some(!borderless) {
            return;
        }
        if !matches!(self.ui, Ui::ModMenu(_)) {
            return;
        }
        let offer = self
            .graphics_api_status()
            .and_then(|status| status.borderless_switch_offer(&self.settings, borderless));
        if let Some(api) = offer {
            self.offer_graphics_api_restart(api);
        }
    }

    /// Put the restart offer for `api` over the screen that is up (the mod menu). Its buttons
    /// wake after [`OFFER_ARM_TICKS`].
    fn offer_graphics_api_restart(&mut self, api: BackendOverride) {
        let leaves = if self.tw_play.playback.is_some() {
            RestartLeaves::Replay
        } else if self.session.is_some() {
            RestartLeaves::Server
        } else {
            RestartLeaves::Nothing
        };
        tracing::info!(
            api = api.label(),
            "the screen mode changes the graphics API of the next start: restart offered"
        );
        let offer = borderless_offer(api, leaves);
        // Dimmed over what the menu was over, which keeps drawing: the world, or the title
        // screen's scene (`Client::mod_menu_over_title`). Never vanilla's dirt.
        let mut question =
            YesNoScreen::new(offer.title, offer.detail, offer.restart, offer.not_now, 0)
                .with_world_loaded(true);
        question.set_button_delay(OFFER_ARM_TICKS);
        let parent = std::mem::replace(&mut self.ui, Ui::Loading);
        self.ui = Ui::ConfirmRestart(Box::new(question), Box::new(parent));
    }

    /// Close the restart offer (Not now, Escape): the mod menu it covered comes back as it was,
    /// and the game runs on.
    pub(crate) fn graphics_api_close_restart_offer(&mut self) {
        match std::mem::replace(&mut self.ui, Ui::Loading) {
            Ui::ConfirmRestart(_, parent) => {
                self.ui = *parent;
                // Its render phase went off while the offer covered it.
                if matches!(self.ui, Ui::ModMenu(_)) {
                    self.mods.menu_live = true;
                }
            }
            other => self.ui = other,
        }
    }

    /// After a click: act on the restart offer's answer, once.
    pub(crate) fn graphics_api_drain_restart_offer(&mut self) {
        let answer = match &mut self.ui {
            Ui::ConfirmRestart(question, _) => question.take_result(),
            _ => None,
        };
        match answer {
            Some(answer) if answer.confirmed => self.graphics_api_restart(),
            Some(_) => self.graphics_api_close_restart_offer(),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};
    use mc_render::context::{AMD_VENDOR_ID, NVIDIA_VENDOR_ID};

    fn offline_client() -> Option<(Client, tempfile::TempDir)> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
            return None;
        }
        let client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        Some((client, dir))
    }

    /// One game folder across starts: each [`Game::start`] is a new process's start, and a
    /// start that is simply left (no confirmation) is a process that crashed or was killed.
    struct Game {
        dir: tempfile::TempDir,
        settings: GameSettings,
        state: GraphicsApiState,
    }

    impl Game {
        /// A game folder whose `options.txt` says `setting`; `None` (skip) where the option does
        /// not apply.
        fn new(setting: BackendOverride) -> Option<Self> {
            if !option_applies() {
                eprintln!("skip: not Windows, or MC_GPU_BACKEND decides");
                return None;
            }
            let dir = tempfile::tempdir().expect("tempdir");
            let settings = GameSettings {
                graphics_api: setting,
                ..GameSettings::default()
            };
            settings
                .save(&dir.path().join("options.txt"))
                .expect("options.txt");
            Some(Self {
                dir,
                settings,
                state: GraphicsApiState::default(),
            })
        }

        fn options(&self) -> PathBuf {
            self.dir.path().join("options.txt")
        }

        /// A new process starts: reads `options.txt` and the start check.
        fn start(&mut self) {
            self.settings = GameSettings::load(&self.options()).expect("options.txt");
            self.state = GraphicsApiState::default();
            let options = self.options();
            self.state
                .check_start(self.dir.path(), &mut self.settings, &options);
        }

        /// The option as saved.
        fn saved_setting(&self) -> BackendOverride {
            GameSettings::load(&self.options())
                .expect("options.txt")
                .graphics_api
        }

        /// The GPU context asks for this start's API and opens it (Auto on an AMD GPU looks with
        /// Vulkan first, then opens DirectX 12), then exists on `backend`.
        fn context(&mut self, backend: wgpu::Backend, vendor: u32) {
            self.state.opening(Some(wgpu::Backend::Vulkan));
            self.state.opening(Some(backend));
            self.context_exists(backend, vendor, None);
        }

        fn context_exists(
            &mut self,
            backend: wgpu::Backend,
            vendor: u32,
            fell_back_from: Option<BackendOverride>,
        ) {
            self.context_exists_starting(backend, vendor, fell_back_from, false);
        }

        /// [`Self::context_exists`] for a start in borderless fullscreen without vsync or not.
        fn context_exists_starting(
            &mut self,
            backend: wgpu::Backend,
            vendor: u32,
            fell_back_from: Option<BackendOverride>,
            borderless_without_vsync: bool,
        ) {
            let report = GraphicsApiReport {
                setting: self.state.request(self.settings.graphics_api),
                env: None,
                fell_back_from,
                borderless_without_vsync,
            };
            let context = ContextFacts {
                backend,
                vendor,
                adapter: "Test GPU".to_owned(),
            };
            let options = self.options();
            self.state.context_ready(
                &context,
                report,
                &mut self.settings,
                (self.dir.path(), &options),
            );
        }

        /// The panic hook saw a crash at `file` saying `message`.
        fn crash(&self, file: &str, message: &str) {
            note_crash_in(&self.state.check, Some(file), message);
        }

        fn check_file(&self) -> PathBuf {
            self.dir.path().join(START_CHECK_FILE)
        }

        fn card_title(&self) -> Option<String> {
            self.state.notice().map(|card| card.title.clone())
        }
    }

    /// A panic location inside wgpu (a validation error's), as a packaged build names it.
    const WGPU_FILE: &str =
        "cargo/registry/src/index.crates.io-1949cf8c6b5b557f/wgpu-30.0.0/src/backend/wgpu_core.rs";
    /// A panic location in the game's own code (an index out of bounds in a tick).
    const GAME_FILE: &str = "crates\\mc-client\\src\\app\\driver.rs";

    /// DirectX 12's compiled shaders go to the game folder's cache, unless `MC_DX12_SHADER_CACHE`
    /// is `0`.
    #[test]
    fn dx12_shaders_are_kept_in_the_game_folders_cache_unless_turned_off() {
        let game = Path::new("game");
        let kept = Some(game.join("cache").join("dx12-shaders"));
        assert_eq!(dx12_shader_cache(game, None), kept);
        assert_eq!(dx12_shader_cache(game, Some(OsStr::new("1"))), kept);
        assert_eq!(dx12_shader_cache(game, Some(OsStr::new(""))), kept);
        assert_eq!(dx12_shader_cache(game, Some(OsStr::new("0"))), None);
    }

    /// Restart now asks `main` for a restart and quits the game.
    #[test]
    fn restart_now_asks_for_a_restart_and_quits() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        assert!(client.running());
        client.handle_action(mc_ui::screens::Action::RestartGame);
        assert!(crate::restart::requested());
        assert!(!client.running(), "the game quits");
    }

    /// A session on an NVIDIA GPU with the option on Auto, in fullscreen without vsync, that runs
    /// on `backend` and started in borderless fullscreen without vsync or not.
    fn nvidia_session(client: &mut Client, backend: wgpu::Backend, borderless_start: bool) {
        client.settings.graphics_api = BackendOverride::Auto;
        client.settings.fullscreen = true;
        client.settings.enable_vsync = false;
        let context = ContextFacts {
            backend,
            vendor: NVIDIA_VENDOR_ID,
            adapter: "Test GPU".to_owned(),
        };
        let report = GraphicsApiReport {
            setting: BackendOverride::Auto,
            env: None,
            fell_back_from: None,
            borderless_without_vsync: borderless_start,
        };
        let game_dir = client.config.game_dir.clone();
        let options = client.config.options_path();
        client.graphics_api.context_ready(
            &context,
            report,
            &mut client.settings,
            (&game_dir, &options),
        );
    }

    /// The Borderless Fullscreen switch moves, and a frame follows.
    fn switch_borderless(client: &mut Client, on: bool) {
        client
            .mods
            .settings
            .set_enabled(mc_mods::mods::borderless_fullscreen::DESCRIPTOR.id, on);
        client.m3.sync(&client.mods.settings);
        client.graphics_api_borderless_frame();
    }

    fn offered(client: &Client) -> bool {
        matches!(&client.ui, Ui::ConfirmRestart(_, parent) if matches!(**parent, Ui::ModMenu(_)))
    }

    /// Lay the offer out as a frame does, click one of its buttons, and drain the answer.
    fn click_offer(client: &mut Client, restart: bool) {
        let ctx = mc_ui::screen_stack::ScreenCtx::new(client.resolution(854, 480), 0.0);
        if let Ui::ConfirmRestart(question, _) = &mut client.ui {
            question.resize_keeping_delay(ctx.width, ctx.height);
        }
        let x = if restart {
            ctx.width / 2 - 155
        } else {
            ctx.width / 2 + 5
        };
        client.cursor = (x + 1, ctx.height / 6 + 96 + 1);
        client.mouse_clicked(0, ctx);
    }

    fn arm_offer(client: &mut Client) {
        let input = mc_physics::state::MoveInput::default();
        for _ in 0..OFFER_ARM_TICKS {
            client.tick(&input);
        }
    }

    /// On an NVIDIA GPU with Auto, in fullscreen without vsync: turning Borderless Fullscreen
    /// off on a DirectX 12 session offers Vulkan over the mod menu, and on again on a Vulkan
    /// session offers DirectX 12. Escape and Not now bring the same menu back and the game runs
    /// on; a click before the buttons wake does nothing; Restart now restarts. A switch back to
    /// what this session runs on, a window, VSync, an explicit API, or a switch outside the mod
    /// menu offer nothing.
    #[test]
    fn the_borderless_switch_offers_a_restart_over_the_mod_menu() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        nvidia_session(&mut client, wgpu::Backend::Dx12, true);
        client.open_mod_menu(Instant::now());
        client.graphics_api_borderless_frame();
        switch_borderless(&mut client, false);
        if !cfg!(windows) {
            assert!(matches!(client.ui, Ui::ModMenu(_)), "Windows only");
            return;
        }
        assert!(offered(&client), "Vulkan offered: {}", client.ui.name());
        assert_eq!(client.ui.name(), "confirm_restart");
        assert!(client.ui.is_clients_own() && client.ui.shows_world());
        // Over the title screen, its scene keeps running behind the offer as behind the menu.
        assert!(client.mod_menu_over_title());

        // Escape: the same menu again, drawn again.
        client.mods.menu_live = false;
        client.key_pressed(escape());
        assert!(matches!(client.ui, Ui::ModMenu(_)));
        assert!(client.mods.menu_live);
        // On again: the next start is DirectX 12, as this session is.
        switch_borderless(&mut client, true);
        assert!(matches!(client.ui, Ui::ModMenu(_)));

        // Off again: offered. Too early, then Not now once armed.
        switch_borderless(&mut client, false);
        assert!(offered(&client));
        click_offer(&mut client, false);
        assert!(offered(&client), "not armed yet");
        arm_offer(&mut client);
        click_offer(&mut client, false);
        assert!(matches!(client.ui, Ui::ModMenu(_)), "Not now");
        assert!(client.running());

        // Nothing where the switch does not decide the API, or outside the mod menu.
        switch_borderless(&mut client, true);
        for (fullscreen, vsync, setting) in [
            (false, false, BackendOverride::Auto),
            (true, true, BackendOverride::Auto),
            (true, false, BackendOverride::Dx12),
        ] {
            client.settings.fullscreen = fullscreen;
            client.settings.enable_vsync = vsync;
            client.settings.graphics_api = setting;
            for on in [false, true] {
                switch_borderless(&mut client, on);
                assert!(
                    matches!(client.ui, Ui::ModMenu(_)),
                    "fullscreen={fullscreen} vsync={vsync} {setting:?} switch={on}"
                );
            }
        }
        nvidia_session(&mut client, wgpu::Backend::Dx12, true);
        client.close_mod_menu(Instant::now());
        switch_borderless(&mut client, false);
        assert!(
            matches!(client.ui, Ui::InGame | Ui::MainMenu(_)),
            "{}",
            client.ui.name()
        );

        // A Vulkan session (started in real fullscreen): on offers DirectX 12; Restart now.
        nvidia_session(&mut client, wgpu::Backend::Vulkan, false);
        client.open_mod_menu(Instant::now());
        switch_borderless(&mut client, true);
        assert!(offered(&client), "DirectX 12 offered");
        arm_offer(&mut client);
        click_offer(&mut client, true);
        assert!(crate::restart::requested());
        assert!(!client.running(), "the game quits to restart");
    }

    fn escape() -> crate::app::input::KeyPress {
        crate::app::input::KeyPress {
            sequence: 0,
            code: winit::keyboard::KeyCode::Escape,
            lwjgl: mc_ui::widget::keys::ESCAPE,
            typed: None,
            mods: mc_ui::widget::keys::Modifiers::NONE,
            repeat: false,
        }
    }

    /// A crash during the load or the first seconds that is not the GPU's (the game's own panic,
    /// or a process that just ended there: killed, a power cut) leaves the API alone, on an
    /// explicit choice and on Auto alike.
    #[test]
    fn a_crash_that_is_not_the_gpus_switches_nothing() {
        for setting in [BackendOverride::Dx12, BackendOverride::Auto] {
            let Some(mut game) = Game::new(setting) else {
                return;
            };
            game.start();
            game.context(wgpu::Backend::Dx12, AMD_VENDOR_ID);
            game.crash(
                GAME_FILE,
                "index out of bounds: the len is 3 but the index is 7",
            );
            game.start();
            assert_eq!(game.saved_setting(), setting, "{setting:?}: a game crash");
            assert_eq!(game.card_title(), None, "{setting:?}");
            assert_eq!(game.state.request(setting), setting, "{setting:?}");
            assert_eq!(FailedApis::load(game.dir.path()), FailedApis::default());

            // Ended while running, with no crash recorded at all.
            game.context(wgpu::Backend::Dx12, AMD_VENDOR_ID);
            game.start();
            assert_eq!(game.saved_setting(), setting, "{setting:?}: killed");
            assert_eq!(game.card_title(), None, "{setting:?}");
            assert_eq!(FailedApis::load(game.dir.path()), FailedApis::default());

            // Ended before the GPU context: nothing was opened.
            game.start();
            assert_eq!(
                game.saved_setting(),
                setting,
                "{setting:?}: before the context"
            );
            assert_eq!(FailedApis::load(game.dir.path()), FailedApis::default());
        }
    }

    /// A start that never got past opening its explicit API (a driver that crashes or hangs
    /// there leaves nothing else) switches to the other API for good, saved, says so, and is
    /// remembered; so does a GPU crash once that API runs.
    #[test]
    fn a_gpu_crash_while_the_context_is_made_switches_the_api() {
        let Some(mut game) = Game::new(BackendOverride::Dx12) else {
            return;
        };
        game.start();
        game.state.opening(Some(wgpu::Backend::Dx12));
        game.start();
        assert_eq!(game.saved_setting(), BackendOverride::Vulkan);
        assert_eq!(
            game.card_title().as_deref(),
            Some("DirectX 12 didn't start last time")
        );
        assert_eq!(
            game.state.notice().map(|card| card.detail.as_str()),
            Some("Aero Client is using Vulkan now (Video Settings > Graphics API).")
        );
        assert!(
            FailedApis::load(game.dir.path()).contains(BackendOverride::Dx12),
            "remembered"
        );
        assert_eq!(
            game.state.check.record(),
            Some(StartRecord::BEFORE_CONTEXT),
            "this start is checked"
        );

        // The same for a GPU crash in the first seconds on an explicit Vulkan.
        let Some(mut game) = Game::new(BackendOverride::Vulkan) else {
            return;
        };
        game.start();
        game.context(wgpu::Backend::Vulkan, NVIDIA_VENDOR_ID);
        game.crash(WGPU_FILE, "wgpu error: Validation Error\n\nCaused by: ...");
        game.start();
        assert_eq!(game.saved_setting(), BackendOverride::Dx12);
        assert_eq!(
            game.card_title().as_deref(),
            Some("Vulkan didn't start last time")
        );
    }

    /// On an NVIDIA GPU, what Video Settings says Auto runs on follows the start: DirectX 12
    /// for borderless fullscreen without vsync (Vulkan goes through the desktop compositor
    /// there), Vulkan otherwise; and a start with Auto shows the API it really ran on.
    #[test]
    fn auto_on_nvidia_follows_a_start_in_borderless_fullscreen_without_vsync() {
        for (borderless_without_vsync, auto) in [
            (false, BackendOverride::Vulkan),
            (true, BackendOverride::Dx12),
        ] {
            let Some(mut game) = Game::new(BackendOverride::Vulkan) else {
                return;
            };
            game.start();
            game.state.opening(Some(wgpu::Backend::Vulkan));
            game.context_exists_starting(
                wgpu::Backend::Vulkan,
                NVIDIA_VENDOR_ID,
                None,
                borderless_without_vsync,
            );
            let status = game.state.status.clone().expect("status");
            assert_eq!(status.runs_on(BackendOverride::Auto), auto);
            assert_eq!(status.borderless_without_vsync, borderless_without_vsync);
            assert_eq!(
                status.restart_needed(BackendOverride::Auto),
                auto == BackendOverride::Dx12
            );

            let Some(mut game) = Game::new(BackendOverride::Auto) else {
                return;
            };
            game.start();
            game.state.opening(Some(wgpu::Backend::Vulkan));
            game.state.opening(auto.backend());
            game.context_exists_starting(
                auto.backend().expect("an API"),
                NVIDIA_VENDOR_ID,
                None,
                borderless_without_vsync,
            );
            let status = game.state.status.clone().expect("status");
            assert_eq!(status.runs_on(BackendOverride::Auto), auto);
            assert!(!status.restart_needed(BackendOverride::Auto));
        }
    }

    /// Auto on DirectX 12 (an AMD GPU) whose start failed on it: Auto stays the option, uses
    /// Vulkan from the next start on, and the title screen says so; Video Settings shows
    /// "Auto (Vulkan)". A crash while DirectX 12 opened and a GPU crash once it ran both count.
    #[test]
    fn auto_on_directx_12_that_fails_uses_vulkan_from_then_on() {
        for crash_while_opening in [true, false] {
            let Some(mut game) = Game::new(BackendOverride::Auto) else {
                return;
            };
            game.start();
            assert_eq!(
                game.state.request(BackendOverride::Auto),
                BackendOverride::Auto
            );
            if crash_while_opening {
                // Auto finds the GPU with Vulkan, then opens it with DirectX 12: the crash.
                game.state.opening(Some(wgpu::Backend::Vulkan));
                game.state.opening(Some(wgpu::Backend::Dx12));
            } else {
                game.context(wgpu::Backend::Dx12, AMD_VENDOR_ID);
                game.crash(WGPU_FILE, "Error in Surface::get_current_texture_view: ...");
            }
            game.start();
            assert_eq!(
                game.saved_setting(),
                BackendOverride::Auto,
                "the player's choice"
            );
            assert_eq!(
                game.state.request(BackendOverride::Auto),
                BackendOverride::Vulkan,
                "Auto uses Vulkan"
            );
            assert_eq!(
                game.card_title().as_deref(),
                Some("DirectX 12 didn't start last time")
            );
            assert_eq!(
                game.state.notice().map(|card| card.detail.as_str()),
                Some("Auto uses Vulkan from now on (Video Settings > Graphics API).")
            );
            game.context_exists(wgpu::Backend::Vulkan, AMD_VENDOR_ID, None);
            let status = game.state.status.clone().expect("status");
            assert_eq!(
                status.runs_on(BackendOverride::Auto),
                BackendOverride::Vulkan
            );
            assert!(!status.restart_needed(BackendOverride::Auto));

            // And at every start after that, with no card.
            game.state.confirmed();
            game.start();
            assert_eq!(
                game.state.request(BackendOverride::Auto),
                BackendOverride::Vulkan
            );
            assert_eq!(game.card_title(), None);
        }
    }

    /// After one switch, the other API failing too does not switch back: the client stays on
    /// Vulkan, the platform default, and says both failed, at that start and every one after.
    /// On an explicit choice and on Auto.
    #[test]
    fn a_second_failure_does_not_flip_back() {
        let Some(mut game) = Game::new(BackendOverride::Dx12) else {
            return;
        };
        game.start();
        game.state.opening(Some(wgpu::Backend::Dx12));
        game.start();
        assert_eq!(game.saved_setting(), BackendOverride::Vulkan);
        for _ in 0..3 {
            game.context(wgpu::Backend::Vulkan, AMD_VENDOR_ID);
            game.crash(WGPU_FILE, "wgpu error: Validation Error");
            game.start();
            assert_eq!(
                game.saved_setting(),
                BackendOverride::Vulkan,
                "no flip back"
            );
            assert_eq!(
                game.card_title().as_deref(),
                Some("Neither Vulkan nor DirectX 12 started")
            );
        }

        // An explicit Vulkan switched to DirectX 12, which fails too: back to Vulkan once, then
        // it stays.
        let Some(mut game) = Game::new(BackendOverride::Vulkan) else {
            return;
        };
        game.start();
        game.state.opening(Some(wgpu::Backend::Vulkan));
        game.start();
        assert_eq!(game.saved_setting(), BackendOverride::Dx12);
        game.state.opening(Some(wgpu::Backend::Dx12));
        game.start();
        assert_eq!(game.saved_setting(), BackendOverride::Vulkan);
        assert_eq!(
            game.card_title().as_deref(),
            Some("Neither Vulkan nor DirectX 12 started")
        );
        game.state.opening(Some(wgpu::Backend::Vulkan));
        game.start();
        assert_eq!(game.saved_setting(), BackendOverride::Vulkan, "no flip");

        // Auto: DirectX 12 fails, then Vulkan: Auto stays Vulkan.
        let Some(mut game) = Game::new(BackendOverride::Auto) else {
            return;
        };
        game.start();
        game.context(wgpu::Backend::Dx12, AMD_VENDOR_ID);
        game.crash(WGPU_FILE, "wgpu error: Validation Error");
        game.start();
        assert_eq!(
            game.state.request(BackendOverride::Auto),
            BackendOverride::Vulkan
        );
        game.state.opening(Some(wgpu::Backend::Vulkan));
        game.start();
        assert_eq!(game.saved_setting(), BackendOverride::Auto);
        assert_eq!(
            game.state.request(BackendOverride::Auto),
            BackendOverride::Vulkan,
            "no flip back to DirectX 12"
        );
        assert_eq!(
            game.card_title().as_deref(),
            Some("Neither Vulkan nor DirectX 12 started")
        );
    }

    /// Auto stopped using DirectX 12, and Vulkan cannot start here at all (the context falls
    /// back to DirectX 12): both are out, so a later failure says both failed instead of sending
    /// Auto back and forth.
    #[test]
    fn auto_whose_other_api_cannot_start_rests_on_vulkan() {
        let Some(mut game) = Game::new(BackendOverride::Auto) else {
            return;
        };
        game.start();
        game.state.opening(Some(wgpu::Backend::Dx12));
        game.start();
        assert_eq!(
            game.state.request(BackendOverride::Auto),
            BackendOverride::Vulkan
        );
        game.state.opening(Some(wgpu::Backend::Vulkan));
        game.state.opening(Some(wgpu::Backend::Dx12));
        game.context_exists(
            wgpu::Backend::Dx12,
            AMD_VENDOR_ID,
            Some(BackendOverride::Vulkan),
        );
        assert_eq!(
            game.saved_setting(),
            BackendOverride::Auto,
            "the option stays"
        );
        assert_eq!(
            game.card_title().as_deref(),
            Some("DirectX 12 didn't start last time"),
            "no other card"
        );
        let failed = FailedApis::load(game.dir.path());
        assert!(failed.contains(BackendOverride::Vulkan) && failed.contains(BackendOverride::Dx12));
        game.crash(WGPU_FILE, "wgpu error: Validation Error");
        game.start();
        assert_eq!(
            game.state.request(BackendOverride::Auto),
            BackendOverride::Vulkan
        );
        assert_eq!(
            game.card_title().as_deref(),
            Some("Neither Vulkan nor DirectX 12 started")
        );
    }

    /// Choosing DirectX 12 explicitly after Auto stopped using it forgets the failure: that
    /// start asks for DirectX 12, and Auto picks it again afterwards.
    #[test]
    fn choosing_directx_12_again_clears_autos_memory() {
        let Some(mut game) = Game::new(BackendOverride::Auto) else {
            return;
        };
        game.start();
        game.state.opening(Some(wgpu::Backend::Dx12));
        game.start();
        assert_eq!(
            game.state.request(BackendOverride::Auto),
            BackendOverride::Vulkan
        );
        game.state.confirmed();

        // Video Settings: DirectX 12, then a restart.
        game.settings.graphics_api = BackendOverride::Dx12;
        game.settings.save(&game.options()).expect("options.txt");
        game.start();
        assert_eq!(
            game.state.request(BackendOverride::Dx12),
            BackendOverride::Dx12
        );
        assert_eq!(FailedApis::load(game.dir.path()), FailedApis::default());
        assert!(
            !game.dir.path().join(FAILED_APIS_FILE).exists(),
            "nothing left to remember"
        );
        game.state.confirmed();

        // Back to Auto: DirectX 12 again on this AMD GPU.
        game.settings.graphics_api = BackendOverride::Auto;
        game.settings.save(&game.options()).expect("options.txt");
        game.start();
        assert_eq!(
            game.state.request(BackendOverride::Auto),
            BackendOverride::Auto
        );
    }

    /// A lost device in the first seconds is the GPU failing: the check stays and blames the
    /// API. Any other way the game loop ends with an error (no API could start at all, a window
    /// that could not be made) removes the check.
    #[test]
    fn a_lost_device_blames_the_api_and_other_loop_errors_clear_the_check() {
        let Some(mut game) = Game::new(BackendOverride::Dx12) else {
            return;
        };
        game.start();
        game.context(wgpu::Backend::Dx12, AMD_VENDOR_ID);
        game.state
            .run_failed(&RenderError::DeviceLost("the driver was reset".to_owned()));
        assert!(game.check_file().exists());
        game.start();
        assert_eq!(game.saved_setting(), BackendOverride::Vulkan);

        game.state.opening(Some(wgpu::Backend::Vulkan));
        game.state.run_failed(&RenderError::NoAdapter);
        assert!(
            !game.check_file().exists(),
            "no API could start: nothing to blame"
        );
        game.start();
        assert_eq!(game.saved_setting(), BackendOverride::Vulkan);
        assert_eq!(game.card_title(), None);
    }

    /// A device lost with the Ray Traced shader pack on is put down to the pack: the thread that
    /// meets the loss tells the start check first, and what follows (the frame loop's stop, panics
    /// over buffers that came back broken) no longer blames the API. Without the pack it does.
    #[test]
    fn a_loss_the_ray_traced_pack_answers_for_does_not_blame_the_api() {
        for pack_traces in [true, false] {
            let Some(mut game) = Game::new(BackendOverride::Vulkan) else {
                return;
            };
            game.start();
            game.context(wgpu::Backend::Vulkan, AMD_VENDOR_ID);
            let mut pack = super::super::rt_loss::RtLoss::default();
            let device = mc_render::gpu_health::DeviceHealth::default();
            pack.context_ready(pack_traces, &device, game.state.start_check());
            device.mark_lost(wgpu::DeviceLostReason::Unknown, "Device is lost");
            game.crash(WGPU_FILE, "wgpu error: Validation Error");
            let lost = RenderError::DeviceLost("Device is lost".to_owned());
            game.state.run_failed(&lost);
            game.start();
            let (setting, card) = if pack_traces {
                (BackendOverride::Vulkan, None)
            } else {
                (
                    BackendOverride::Dx12,
                    Some("Vulkan didn't start last time".to_owned()),
                )
            };
            assert_eq!(
                game.saved_setting(),
                setting,
                "the pack traces: {pack_traces}"
            );
            assert_eq!(game.card_title(), card);
        }
    }

    /// The first crash decides: a game crash followed by a GPU panic (a consequence) is the
    /// game's; and a crash that is not the GPU's while the context is made blames nothing.
    #[test]
    fn the_first_crash_decides() {
        let Some(mut game) = Game::new(BackendOverride::Dx12) else {
            return;
        };
        game.start();
        game.context(wgpu::Backend::Dx12, AMD_VENDOR_ID);
        game.crash(GAME_FILE, "a tick failed");
        game.crash(WGPU_FILE, "wgpu error: Validation Error");
        game.start();
        assert_eq!(game.saved_setting(), BackendOverride::Dx12);

        game.state.opening(Some(wgpu::Backend::Dx12));
        game.crash(
            GAME_FILE,
            "another thread failed while the context was made",
        );
        game.start();
        assert_eq!(game.saved_setting(), BackendOverride::Dx12);
        assert_eq!(game.card_title(), None);
    }

    /// Through the game's real panic hook, on another thread: while a start is checked, wgpu's
    /// error report marks the check as the GPU's (and the next start switches), the game's own
    /// panic as not (and nothing switches).
    #[test]
    fn the_panic_hook_marks_the_start_check() {
        let _hook = crate::app::crash::HOOK_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (message, gpu) in [
            ("wgpu error: Validation Error (a test's)", true),
            ("a test's game crash", false),
        ] {
            let Some(mut game) = Game::new(BackendOverride::Dx12) else {
                return;
            };
            game.start();
            game.context(wgpu::Backend::Dx12, AMD_VENDOR_ID);
            // What `Client::graphics_api_before_start` registers.
            *CRASH_WATCH.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(Arc::downgrade(&game.state.check.0));
            let _ = crate::app::crash::take_recorded_crash();
            crate::app::crash::install_panic_hook();
            let joined = std::thread::spawn(move || panic!("{message}")).join();
            let _ = std::panic::take_hook();
            let _ = crate::app::crash::take_recorded_crash();
            *CRASH_WATCH.lock().unwrap_or_else(PoisonError::into_inner) = None;
            assert!(joined.is_err(), "the thread panicked");
            let expected = if gpu {
                StartFault::Gpu
            } else {
                StartFault::Other
            };
            assert_eq!(
                game.state.check.record().and_then(|record| record.fault),
                Some(expected),
                "{message}"
            );
            game.start();
            let switched = if gpu {
                BackendOverride::Vulkan
            } else {
                BackendOverride::Dx12
            };
            assert_eq!(game.saved_setting(), switched, "{message}");
        }
    }

    /// The start check stays through the first seconds after the load, so a GPU that fails on
    /// the first heavy frames still fails the start; after them it is removed.
    #[test]
    fn the_start_check_outlasts_the_first_seconds_after_the_load() {
        let Some(mut game) = Game::new(BackendOverride::Auto) else {
            return;
        };
        game.start();
        assert!(game.check_file().exists());
        game.state.frame_loaded();
        game.state.frame_loaded();
        assert!(
            game.check_file().exists(),
            "the first frames after the load keep the check"
        );
        game.state.loaded_since = Some(Instant::now() - START_CHECK_SETTLE);
        game.state.frame_loaded();
        assert!(
            !game.check_file().exists(),
            "a game that ran loaded that long started fine"
        );
        assert!(!game.state.checking);
        assert_eq!(game.state.check.record(), None);
    }

    /// The client's own path through the real `Client`: a start check left by a start that
    /// crashed while DirectX 12 opened switches the option (saved), says so on the title screen,
    /// and checks itself; a start that works removes the check.
    #[test]
    fn a_start_check_left_behind_switches_the_api_and_says_so() {
        if !option_applies() {
            eprintln!("skip: not Windows, or MC_GPU_BACKEND decides");
            return;
        }
        let Some((mut client, dir)) = offline_client() else {
            return;
        };
        let check = dir.path().join(START_CHECK_FILE);
        client.settings.graphics_api = BackendOverride::Dx12;
        std::fs::write(&check, "phase=context\napi=dx12\n").unwrap();
        client.graphics_api_check_start();
        assert_eq!(client.settings.graphics_api, BackendOverride::Vulkan);
        assert_eq!(client.graphics_api_request(), BackendOverride::Vulkan);
        let card = client
            .graphics_api
            .notice()
            .expect("the title screen's card");
        assert_eq!(card.title, "DirectX 12 didn't start last time");
        let saved = std::fs::read_to_string(dir.path().join("options.txt")).unwrap();
        assert!(
            saved.lines().any(|line| line == "graphicsApi:vulkan"),
            "{saved}"
        );
        assert_eq!(
            std::fs::read_to_string(&check).unwrap(),
            "phase=window\n",
            "this start is checked"
        );
        client.graphics_api_opening_backend(Some(wgpu::Backend::Vulkan));
        assert_eq!(
            std::fs::read_to_string(&check).unwrap(),
            "phase=context\napi=vulkan\n"
        );

        client.graphics_api_start_confirmed();
        assert!(!check.exists(), "a start that works removes the check");
        client.graphics_api.dismiss_notice();
        assert!(client.graphics_api.notice().is_none());

        // No check left: nothing changes but the new check.
        client.graphics_api_check_start();
        assert_eq!(client.settings.graphics_api, BackendOverride::Vulkan);
        assert!(client.graphics_api.notice().is_none());
        assert!(check.exists());
    }

    /// The record's file round-trips, and only a GPU failure names an API: anything opened when
    /// the start ended unless a crash that was not the GPU's ended it; while running, only a GPU
    /// crash. A file from a build that did not record the phase blames nothing.
    #[test]
    fn only_a_gpu_failure_names_an_api() {
        use BackendOverride::{Dx12, Vulkan};
        let record = |phase, api, fault| StartRecord { phase, api, fault };
        for phase in StartPhase::ALL {
            for api in [None, Some(Vulkan), Some(Dx12)] {
                for fault in [None, Some(StartFault::Gpu), Some(StartFault::Other)] {
                    let made = record(phase, api, fault);
                    assert_eq!(StartRecord::parse(&made.to_text()), Some(made));
                }
            }
        }
        let opening = record(StartPhase::Context, Some(Dx12), None);
        assert_eq!(opening.failed_api(), Some(Dx12), "a driver crash or hang");
        assert_eq!(
            record(StartPhase::Context, Some(Dx12), Some(StartFault::Gpu)).failed_api(),
            Some(Dx12)
        );
        assert_eq!(
            record(StartPhase::Context, Some(Dx12), Some(StartFault::Other)).failed_api(),
            None
        );
        assert_eq!(record(StartPhase::Context, None, None).failed_api(), None);
        assert_eq!(
            record(StartPhase::Running, Some(Vulkan), None).failed_api(),
            None
        );
        assert_eq!(
            record(StartPhase::Running, Some(Vulkan), Some(StartFault::Gpu)).failed_api(),
            Some(Vulkan)
        );
        assert_eq!(
            record(StartPhase::Running, Some(Vulkan), Some(StartFault::Other)).failed_api(),
            None
        );
        assert_eq!(
            record(StartPhase::Window, Some(Vulkan), Some(StartFault::Gpu)).failed_api(),
            None
        );
        for old in [
            "dx12",
            "vulkan",
            "auto",
            "",
            "garbage",
            "phase=sideways\napi=dx12",
        ] {
            assert_eq!(StartRecord::parse(old), None, "{old:?}");
        }
        assert_eq!(
            StartRecord::parse("phase=context\napi=auto\n"),
            Some(record(StartPhase::Context, None, None)),
            "Auto is not an API"
        );
    }

    /// A panic is the GPU's when it is raised inside wgpu, its layers or the shader translator
    /// (registry, vendored or git, either separator) or the renderer's device code, or when it
    /// is wgpu's own error report; never the game's code, another library, or a folder that only
    /// shares a name.
    #[test]
    fn gpu_panics_are_told_apart_by_where_they_are_raised() {
        for file in [
            WGPU_FILE,
            "X:\\build\\cargo\\registry\\src\\index.crates.io-1949cf8c6b5b557f\\wgpu-core-30.0.0\\src\\device\\resource.rs",
            "mc-rs\\vendor\\wgpu-hal\\src\\dx12\\device.rs",
            "/build/cargo/registry/src/index.crates.io-1949cf8c6b5b557f/naga-30.0.0/src/back/hlsl/writer.rs",
            "cargo/registry/src/index.crates.io-1949cf8c6b5b557f/wgpu-30.0.0/src/util/device.rs",
            "cargo/git/checkouts/wgpu-53e70f8674b08dd4/8a5f3c1/wgpu-hal/src/vulkan/instance.rs",
            "cargo/registry/src/index.crates.io-1949cf8c6b5b557f/ash-0.38.0+1.3.281/src/instance.rs",
            "crates\\mc-render\\src\\context.rs",
            "mc-rs/crates/mc-render/src/gpu_health.rs",
        ] {
            assert!(is_gpu_panic(Some(file), "boom"), "{file}");
        }
        for file in [
            GAME_FILE,
            "crates\\mc-render\\src\\terrain\\mesh.rs",
            "crates/mc-render/src/shell.rs",
            "cargo/registry/src/index.crates.io-1949cf8c6b5b557f/kira-0.12.0/src/backend/cpal/desktop.rs",
            "cargo/registry/src/index.crates.io-1949cf8c6b5b557f/wgpu-profiler-0.18.0/src/lib.rs",
            "X:\\work\\ash\\project\\crates\\mc-client\\src\\main.rs",
            "/rustc/abc/library/core/src/option.rs",
        ] {
            assert!(!is_gpu_panic(Some(file), "boom"), "{file}");
        }
        assert!(is_gpu_panic(
            Some(GAME_FILE),
            "wgpu error: Validation Error\n\nCaused by:\n  In Device::create_render_pipeline"
        ));
        assert!(!is_gpu_panic(None, "Box<dyn Any>"));
    }

    /// What a start does, for every option, failure and memory.
    #[test]
    fn plan_start_switches_once_and_auto_learns() {
        use BackendOverride::{Auto, Dx12, Vulkan};
        let none = FailedApis::default();
        let dx12 = none.with(Dx12);
        let vulkan = none.with(Vulkan);
        let both = dx12.with(Vulkan);
        let plan = plan_start;

        // Nothing failed last time: nothing changes, but an explicit choice of a remembered
        // API forgets it.
        assert_eq!(
            plan(Auto, dx12, None),
            StartPlan {
                setting: Auto,
                failed: dx12,
                notice: None
            }
        );
        assert_eq!(plan(Dx12, dx12, None).failed, none);
        assert_eq!(plan(Vulkan, dx12, None).failed, dx12);

        assert_eq!(
            plan(Dx12, none, Some(Dx12)),
            StartPlan {
                setting: Vulkan,
                failed: dx12,
                notice: Some(StartNotice::Switched {
                    failed: Dx12,
                    instead: Vulkan
                })
            }
        );
        assert_eq!(
            plan(Auto, none, Some(Dx12)),
            StartPlan {
                setting: Auto,
                failed: dx12,
                notice: Some(StartNotice::AutoLearned {
                    failed: Dx12,
                    instead: Vulkan
                })
            }
        );
        assert_eq!(
            plan(Auto, none, Some(Vulkan)).notice,
            Some(StartNotice::AutoLearned {
                failed: Vulkan,
                instead: Dx12
            })
        );
        for (setting, failed, last, rests_on) in [
            (Vulkan, dx12, Some(Vulkan), Vulkan),
            (Dx12, vulkan, Some(Dx12), Vulkan),
            (Auto, dx12, Some(Vulkan), Auto),
            (Auto, both, Some(Vulkan), Auto),
        ] {
            assert_eq!(
                plan(setting, failed, last),
                StartPlan {
                    setting: rests_on,
                    failed: both,
                    notice: Some(StartNotice::BothFailed)
                },
                "{setting:?} {failed:?} {last:?}"
            );
        }
        // A remembered API chosen again and failing again: switched once more.
        assert_eq!(plan(Dx12, dx12, Some(Dx12)).setting, Vulkan);
        assert_eq!(none.auto_request(), Auto);
        assert_eq!(dx12.auto_request(), Vulkan);
        assert_eq!(vulkan.auto_request(), Dx12);
        assert_eq!(both.auto_request(), Vulkan);
        for failed in [none, dx12, vulkan, both] {
            assert_eq!(FailedApis::parse(&failed.to_text()), failed);
        }
    }

    #[test]
    fn the_cards_say_what_happened() {
        let card = notice_for(BackendOverride::Dx12, "Vulkan", true, false);
        assert_eq!(card.title, "DirectX 12 couldn't start on this PC");
        assert_eq!(
            card.detail,
            "Aero Client is using Vulkan. Graphics API is back on Auto."
        );
        assert_eq!(card.buttons, [NoticeButton::Ok]);
        let card = notice_for(BackendOverride::Vulkan, "DirectX 12", false, true);
        assert_eq!(card.title, "Vulkan didn't start last time");
        assert_eq!(
            card.detail,
            "Aero Client is using DirectX 12 now (Video Settings > Graphics API)."
        );
        let card = StartNotice::BothFailed.view();
        assert_eq!(card.title, "Neither Vulkan nor DirectX 12 started");
        assert_eq!(
            card.detail,
            "Aero Client is using Vulkan. Updating your graphics driver may help."
        );
        assert_eq!(card.buttons, [NoticeButton::Ok]);
    }
}
