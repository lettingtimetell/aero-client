//! The window shell and the game loop.
//!
//! java: `client/Minecraft.java` — `run`, `runGameLoop`, `runTick`, and the display plumbing.
//! Rewritten rather than transliterated: winit 0.30 drives the loop through
//! [`winit::application::ApplicationHandler`], so there is no `while (running)` of our own.
//!
//! What is preserved exactly is the **shape** of vanilla's loop, because everything downstream
//! depends on it:
//!
//! ```text
//! per frame:  timer.update()
//!             app.before_ticks()                                  // drain scheduled work
//!             for _ in 0..timer.elapsed_ticks() { app.tick() }     // fixed 20 TPS
//!             app.frame(partial_ticks = timer.render_partial_ticks())
//!             phases.render()                                       // render rate, uncoupled
//!             present, then optionally sleep to the frame cap
//!             (a window in the background waits in the event loop instead; see
//!             `ShellApp::background_frame_cap`)
//! ```
//!
//! Ticks and frames are independent: at 200 FPS most frames run zero ticks, and at 5 FPS a frame
//! runs several. Interpolating with `partial_ticks` is what keeps motion smooth across that.
//!
//! In the 60 TPS PvP mode every tick of that loop is a sub-tick, three per 20 Hz world tick. The
//! app picks the rate only where a world tick starts ([`ShellApp::world_tick_boundary`]), and
//! gets the sub-tick partial ([`ShellApp::sub_tick_partial`]) beside `partial_ticks`, which keeps
//! meaning the world tick's. With one sub-tick per world tick nothing differs from the loop
//! above.
//!
//! # Not hanging
//!
//! [`ShellConfig::max_frames`] and [`ShellConfig::max_duration`] bound the loop. Automation must
//! set at least one of them — a windowed event loop with neither will run until the user closes
//! the window, which in a non-interactive session means forever.

// Shell startup and the frame loop expose the same rich public error used by GPU setup. Keeping
// that Result shape avoids an API-breaking box solely for clippy's size heuristic.
#![allow(clippy::result_large_err)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use mc_core::frame_parts::{self, FramePart};
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{DeviceEvent, DeviceId, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{CursorGrabMode, Fullscreen, Window, WindowId};

use crate::background_wait::{background_cap, BackgroundWait, LoopStep};
use crate::context::PresentPreference;
use crate::device_loss::{DeviceLossReport, WindowChange, WindowChanges};
use crate::frame::telemetry::{FramePhase, FrameTelemetry, FrameWorkStats, PhaseTimings};
use crate::frame::{
    Camera, DiagnosticTimerError, FrameLimiter, FrameStats, FrameTimeSummary, Timer,
};
use crate::input::{CursorMode, InputState};
use crate::pipeline::PhaseList;
use crate::settings::GameSettings;
use crate::window_icon::WindowIcon;
use crate::{AcquiredFrame, Gpu, RenderError};

/// How the app wants the swap chain to present, polled once per frame through
/// [`ShellApp::wants_present`] (C1-10 / KNOBS-2).
///
/// Before this existed the shell built the GPU from its startup settings clone and never looked
/// again, so the in-game VSync button changed F3 and `options.txt` but not the swap chain until a
/// restart. MSAA is deliberately absent: a sample-count change invalidates every pipeline and
/// needs a phase re-install, so `msaaSamples` stays a startup-only, `options.txt`-only key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresentRequest {
    /// `enableVsync`. Decides the mode while `preference` is [`PresentPreference::Auto`].
    pub vsync: bool,
    /// `presentMode`.
    pub preference: PresentPreference,
    /// `frameLatency`; see [`crate::context::DEFAULT_FRAME_LATENCY`].
    pub frame_latency: u32,
}

impl PresentRequest {
    /// The request `settings` describe.
    #[must_use]
    pub fn from_settings(settings: &GameSettings) -> Self {
        Self {
            vsync: settings.enable_vsync,
            preference: settings.present_mode,
            frame_latency: settings.frame_latency,
        }
    }

    /// Reconfigure `gpu` for this request. Only touches the surface if the resolved mode or the
    /// latency differs from what is configured; returns the mode now configured.
    pub fn apply(self, gpu: &mut Gpu) -> wgpu::PresentMode {
        gpu.set_present_options(self.preference, self.vsync, self.frame_latency)
    }

    /// Whether this request presents without vsync: a frame goes to the screen as soon as it
    /// is done (`Immediate`, or Auto with `enableVsync` off), not at the next refresh.
    #[must_use]
    pub fn without_vsync(self) -> bool {
        match self.preference {
            PresentPreference::Auto => !self.vsync,
            PresentPreference::Immediate => true,
            PresentPreference::Fifo
            | PresentPreference::FifoRelaxed
            | PresentPreference::Mailbox => false,
        }
    }
}

/// Whether the game starts in borderless fullscreen without vsync, which the Graphics API's
/// Auto goes by ([`crate::context::ApiRecommendation::for_start`]): `fullscreen` is
/// [`ShellApp::wants_fullscreen`], `exclusive` [`ShellApp::wants_exclusive_fullscreen`] and
/// `present` [`ShellApp::wants_present`] at startup. With the live values it says how the next
/// start begins (Video Settings' Graphics API option and its restart offer).
#[must_use]
pub fn starts_borderless_without_vsync(
    fullscreen: Option<bool>,
    exclusive: bool,
    present: PresentRequest,
) -> bool {
    fullscreen == Some(true) && !exclusive && present.without_vsync()
}

/// How the shell should open its window and when it should stop.
#[derive(Debug, Clone)]
pub struct ShellConfig {
    /// Window title.
    pub title: String,
    /// Initial inner size in logical pixels.
    pub width: u32,
    /// Initial inner height in logical pixels.
    pub height: u32,
    /// Stop after this many presented frames. `None` runs until the window closes.
    pub max_frames: Option<u64>,
    /// Stop after this much wall time. `None` runs until the window closes.
    pub max_duration: Option<Duration>,
    /// Grab the cursor as soon as the window opens.
    pub grab_cursor_on_start: bool,
    /// The window's icon (the title bar, the taskbar and Alt+Tab), at several sizes; the shell
    /// picks each for the display scaling. `None` leaves the system's default icon.
    pub icon: Option<WindowIcon>,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            title: "Aero Client".into(),
            width: 854,
            height: 480,
            max_frames: None,
            max_duration: None,
            grab_cursor_on_start: false,
            icon: None,
        }
    }
}

/// State handed to [`ShellApp::tick`], once per fixed 20 TPS tick (once per sub-tick in the
/// 60 TPS mode).
pub struct TickCtx<'a> {
    /// Raw device state. Reading held keys here is how movement input is sampled.
    pub input: &'a mut InputState,
    /// Settings, including [`GameSettings::keys`] for the rebindable actions.
    pub settings: &'a mut GameSettings,
    /// The camera. Set position and orientation from tick-rate state; the shell interpolates
    /// nothing on your behalf, so store previous/current yourself if you need smoothing.
    pub camera: &'a mut Camera,
    /// Ticks elapsed since the shell started.
    pub tick: u64,
}

/// State handed to [`ShellApp::frame`], once per rendered frame before phases record.
pub struct FrameCtx<'a> {
    /// The GPU context.
    pub gpu: &'a Gpu,
    /// The phase list, **mutable**, so phases can be registered, removed or rebuilt after
    /// [`ShellApp::init`] has run.
    ///
    /// This is what makes two things possible that `init`-only registration cannot express:
    ///
    /// * **Loading with the window open.** An app can register just a UI phase in `init`, draw a
    ///   progress screen, and do the expensive asset load in slices across `frame` calls — the
    ///   shell presents between every one of them — then register the rest of the phases here
    ///   once the assets exist. Under the old contract every asset had to be loaded *before*
    ///   `Shell::run` was even called, so there was no window to show progress on.
    /// * **Resource-pack reload.** A re-stitched block atlas cannot be pushed into a phase that
    ///   captured the old one in a bind group; [`PhaseList::clear`] plus re-registration is the
    ///   only honest answer, and it needs `&mut PhaseList` outside `init`.
    ///
    /// Changes take effect for **this** frame: the shell records the list immediately after
    /// `frame` returns. A phase registered here has not had
    /// [`RenderPhase::resize`](crate::RenderPhase::resize) called, so build it at
    /// `gpu.config.width`/`height`.
    pub phases: &'a mut PhaseList,
    /// The camera to finish positioning for this frame. The shell calls
    /// [`Camera::update`](crate::Camera::update) after this returns.
    pub camera: &'a mut Camera,
    /// Raw device state, mutable so a controller can drain
    /// [`InputState::look_delta`](crate::InputState::look_delta) here.
    pub input: &'a mut InputState,
    /// Settings.
    pub settings: &'a GameSettings,
    /// Fraction of the way to the next tick, `0.0..1.0`. Interpolate everything with this.
    pub partial_ticks: f32,
    /// Frame-rate counters.
    pub stats: &'a FrameStats,
}

/// Explicit simulation-clock policy for a deterministic diagnostic run.
///
/// This controls only the game timer that produces fixed ticks and render interpolation. It does
/// not replace the wall clocks used by presentation, frame limiting, frame-trace measurement,
/// shutdown bounds, or event-loop watchdogs. Ordinary replay and live runs return `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticClock {
    /// Advance the simulation by this many exact microseconds, retaining a sub-tick remainder.
    Step {
        /// Exact simulation microseconds to advance for this frame.
        micros: u64,
    },
    /// Run no simulation ticks and render with zero interpolation for this frame.
    Frozen,
    /// Abort the diagnostic run because a declared deterministic barrier is not satisfied.
    ///
    /// The client supplies a stable reason from the state observed by the preceding completed
    /// frame; the shell records it as a frame-trace failure instead of extending warmup based on
    /// variable completion time.
    Invalid(&'static str),
}

/// What the shell drives. Every method has a default, so a smoke test can implement none of them.
pub trait ShellApp {
    /// The window system the window opened on, once, before the GPU context is made. Some
    /// settings do nothing on some systems (on Wayland no program moves the pointer, and there is
    /// no exclusive fullscreen); the client's mod menu says so.
    ///
    /// Defaults to doing nothing, so an app that never asks behaves exactly as before.
    fn window_system(&mut self, _system: WindowSystem) {}
    /// While the GPU context is being made, before [`Self::init`]: the backend it is about to
    /// open (its instance and adapters, then the device), again for each one it tries; `None`
    /// when it opens several at once and wgpu chooses ([`Gpu::for_window_choosing`]). For a
    /// record that names the API a crash inside a graphics driver happened in.
    fn graphics_api_opening(&mut self, _backend: Option<wgpu::Backend>) {}
    /// Whether this start asks the graphics card for hardware ray tracing, where it has it
    /// ([`crate::ray_tracing`]). Read once, before the GPU context is made: a device cannot gain
    /// it later.
    ///
    /// Defaults to no, which makes the same device as if ray tracing did not exist.
    fn wants_ray_tracing(&self) -> bool {
        false
    }
    /// Called once, after the GPU context exists and before the first frame. Register phases here.
    fn init(&mut self, _gpu: &Gpu, _phases: &mut PhaseList) {}
    /// Apply main-thread work that became ready since the previous frame, before any game tick.
    ///
    /// java: `Minecraft.runGameLoop` drains `scheduledTasks` after updating the timer and before
    /// its `for (elapsedTicks) runTick()` loop. Network packet handlers are scheduled through
    /// that queue, so moving this hook after [`Self::tick`] changes which world state the tick
    /// observes. It is called once per rendered loop even when `elapsed_ticks == 0`.
    fn before_ticks(&mut self, _camera: &mut Camera) {}
    /// Called before every [`Self::tick`] that starts a 20 Hz world tick (every tick at the
    /// vanilla rate, every third in the 60 TPS mode): the number of ticks per world tick from
    /// here on, 1 or [`crate::frame::FAST_SUB_TICKS`]. The only place the rate changes; the
    /// ticks still due this frame are converted ([`crate::frame::Timer::switch_sub_ticks`]).
    ///
    /// Defaults to 1, the vanilla loop.
    fn world_tick_boundary(&mut self) -> u32 {
        1
    }
    /// Called at a fixed 20 TPS, zero or more times per frame. In the 60 TPS mode each call is
    /// one sub-tick, 60 a second.
    fn tick(&mut self, _ctx: &mut TickCtx<'_>) {}
    /// Called once per rendered frame, right before [`Self::frame`]: the fraction of the way
    /// from the last tick to the next. The same value as [`FrameCtx::partial_ticks`] at the
    /// vanilla rate; in the 60 TPS mode the sub-tick's, while `partial_ticks` stays the world
    /// tick's.
    fn sub_tick_partial(&mut self, _partial: f32) {}
    /// Called once per raw keyboard event, in the order winit delivered it, before the frame the
    /// event landed in is processed.
    ///
    /// [`InputState`] only remembers whether a key is held **now**, which is enough for the
    /// rebindable actions but not for two things an app may still need: a key pressed *and*
    /// released inside a single frame is invisible to polling no matter how often it checks, and
    /// there is no way to recover the OS's own typed character —
    /// [`KeyEvent::text`](winit::event::KeyEvent::text), which honours the user's real keyboard
    /// layout — from held state at all, because held state was never text to begin with. This
    /// hands the event straight through instead, so neither is lost.
    ///
    /// java: has no analogue of its own — LWJGL 2's buffered `Keyboard.next()` queue is what
    /// this exists to give the app equivalent access to, now that winit's polled `InputState`
    /// has replaced it.
    fn on_key_event(&mut self, _event: &winit::event::KeyEvent, _sequence: u64) {}
    /// Whether the player's keys and mouse buttons still reach the app while
    /// [`Self::diagnostic_clock`] steps the simulation.
    ///
    /// A stepped clock normally keeps every OS input event from the app: a diagnostic run must
    /// not depend on what happens at the keyboard. An app whose stepped clock is a job the player
    /// may stop (a video export: Esc cancels it, any key or click stops an automatic one) returns
    /// `true` while that job runs. Its key events then still reach [`Self::on_key_event`] and its
    /// mouse buttons [`Self::on_clock_driven_mouse_button`]; the held keys and buttons stay clear,
    /// as on every stepped frame. The default keeps every stepped run deaf to the OS.
    fn input_while_clock_driven(&self) -> bool {
        false
    }
    /// A mouse button edge while [`Self::diagnostic_clock`] steps the simulation and
    /// [`Self::input_while_clock_driven`] lets input through (`pressed` is `false` for a
    /// release). Nothing by default.
    fn on_clock_driven_mouse_button(&mut self, _button: winit::event::MouseButton, _pressed: bool) {
    }
    /// Called whenever the OS window gains or loses focus, after the shell has reconciled its
    /// own raw input state and released every game key binding on loss.
    ///
    /// java: `Minecraft.setIngameNotInFocus` releases input and cancels an active block dig;
    /// `setIngameFocus` reinstalls the long left-click lockout. Apps that do not own a player
    /// controller can keep the default no-op.
    fn on_focus_changed(&mut self, _focused: bool) {}
    /// Whether device edges may reach the game key bindings.
    ///
    /// java: `KeyBinding.setKeyBindState`/`onTick` in `Minecraft.runTick`. They sit inside the
    /// `currentScreen == null || currentScreen.allowUserInput` block, but an open screen's
    /// `handleInput()` has already drained every LWJGL event by then, so in effect this is
    /// `currentScreen == null`, `GuiInventory` included. Implementors must call
    /// [`KeyBindings::unpress_all`] when changing this from `true` to `false`; the shell then
    /// discards both press and release edges until game input is allowed again.
    ///
    /// The default keeps non-game shell clients backwards-compatible.
    fn game_input_allowed(&self) -> bool {
        true
    }
    /// The effective frame cap for this frame.
    ///
    /// The app may combine live settings with menu/focus policy. The default preserves the
    /// configured vanilla max-FPS value for apps that own no dynamic UI state.
    fn effective_frame_cap(&self, settings: &GameSettings, _focused: bool) -> Option<u32> {
        settings.framerate_limit()
    }
    /// The frame cap while the window is in the background: another window
    /// has the focus, or (`minimized`) the window is minimized. `None`, the default: no cap of its
    /// own, and the frame is paced exactly as a focused one.
    ///
    /// With a cap, the shell paces the frame at the lower of this and
    /// [`Self::effective_frame_cap`], and waits for the next one in the event loop instead of the
    /// limiter's sleep, so the focus coming back, or a restore, starts it at once. Asked only
    /// while the window is in the background. A window opened with [`BACKGROUND_WINDOW_ENV`]
    /// never hears of its focus, so a benchmark in a background window keeps its frame rate
    /// (minimized, it draws nothing anyway, and is capped like any other).
    fn background_frame_cap(&self, _minimized: bool) -> Option<u32> {
        None
    }
    /// Whether a frame that takes much longer than usual is worth a line in the log now: a game
    /// runs, and nothing is loading. The default never asks for one.
    fn slow_frames_matter(&self) -> bool {
        false
    }
    /// Called once per rendered frame, before phases record.
    fn frame(&mut self, _ctx: &mut FrameCtx<'_>) {}
    /// Label the current application state for an explicitly enabled frame trace.
    ///
    /// This hook is called only when `MC_FRAME_TRACE` is enabled. Labels describe
    /// application state and do not assert benchmark readiness or determinism.
    fn diagnostic_phase(&self) -> &'static str {
        "shell"
    }
    /// Select an explicit simulation clock for this frame.
    ///
    /// The hook is read immediately before the shell updates its timer, so an app can choose
    /// `Frozen` from the state reached by the preceding frame. `None` preserves the ordinary
    /// host-monotonic `Timer::update` path exactly. This hook controls simulation cadence only;
    /// present, limiter, measurement, and run-duration wall clocks remain live.
    fn diagnostic_clock(&self) -> Option<DiagnosticClock> {
        None
    }
    /// Enable application work counters for an explicitly requested diagnostic draw.
    ///
    /// This hook is skipped when tracing is disabled. It must preserve simulation
    /// and rendering behavior; only diagnostic counter collection may change.
    fn begin_diagnostic_frame(&mut self) {}
    /// Snapshot available work counters after rendering an explicitly traced draw.
    /// Missing counters stay absent instead of being represented as zero work.
    fn diagnostic_work(&self) -> FrameWorkStats {
        FrameWorkStats::default()
    }
    /// Finalize the camera before recording phases. Scalar-only apps get the usual matrix
    /// rebuild. Apps that prepare their matrices in `frame` must preserve those matrices here;
    /// rebuilding them would discard view-space effects such as Java's first-person offset.
    fn finalize_camera(&mut self, camera: &mut Camera) {
        camera.update();
    }
    /// Called after every phase has recorded and submitted the frame, but before the acquired
    /// surface texture is presented.
    ///
    /// This narrow seam is intentionally separate from [`Self::frame`]: screenshot/readback
    /// consumers need the composited, post/UI image and must copy the still-acquired surface
    /// texture before [`AcquiredFrame::present`] consumes it. The default is a no-op for apps
    /// that do not need frame readback.
    fn after_render(&mut self, _gpu: &Gpu, _frame: &AcquiredFrame) {}
    /// Video export: render frames offscreen at
    /// this size instead of to the window ([`Gpu::set_render_override`]). Checked once per frame
    /// before anything else; the shell resizes the phases, the camera and the app
    /// ([`Self::resized`]) when it changes, exactly as for a window resize. While it is `Some`,
    /// nothing is presented: [`Self::after_render`] sees the offscreen frame, and the window
    /// shows what [`Self::draw_window_preview`] draws.
    ///
    /// Defaults to `None`: the normal path, unchanged.
    fn offscreen_render_size(&self) -> Option<(u32, u32)> {
        None
    }
    /// Switching to [`Self::offscreen_render_size`] failed: the GPU had no
    /// memory for the targets at that size (or refused them). The shell is back at the window's
    /// size; the app must stop asking for that size (an export fails with `error`), or the next
    /// frame tries again.
    fn offscreen_failed(&mut self, _error: &str) {}
    /// The GPU device was lost and the shell stops this frame with
    /// [`RenderError::DeviceLost`], before any other hook runs: the app ends what it was doing on
    /// the GPU (a video export deletes its unfinished file) and may give the text for the crash
    /// report instead of the driver's bare `reason` (an export names its fix). Default: the
    /// reason alone.
    fn device_lost(&mut self, _reason: &str) -> Option<String> {
        None
    }
    /// The GPU device was lost: what the shell saw then ([`DeviceLossReport`]: the thread that
    /// met the loss, the swap chain, the window and its recent changes), given just before
    /// [`Self::device_lost`], for the crash report. Default: nothing.
    fn device_lost_report(&mut self, _report: &DeviceLossReport) {}
    /// While rendering offscreen: whether to refresh the window this iteration.
    fn wants_window_preview(&self) -> bool {
        false
    }
    /// While rendering offscreen: draw the window's picture into `window` (the
    /// window's own image, [`Gpu::window_size`]) after the offscreen `frame` was rendered and
    /// [`Self::after_render`] ran. The shell presents it.
    fn draw_window_preview(&mut self, _gpu: &Gpu, _frame: &AcquiredFrame, _window: &AcquiredFrame) {
    }
    /// Whether the loop should keep going. Checked after every frame.
    ///
    /// java: `Minecraft.running` — the flag `Minecraft.shutdown()` clears, which is how the main
    /// menu's Quit button and `GuiIngameMenu`'s "Save and Quit" actually end the process. Without
    /// this the shell only stops when the *window* closes or a [`ShellConfig`] bound is hit, so an
    /// in-game Quit had nowhere to land.
    ///
    /// Defaults to `true`, so an app that never asks to stop behaves exactly as before.
    fn keep_running(&self) -> bool {
        true
    }
    /// Whether the OS window's fullscreen state should change, checked once per frame.
    ///
    /// `Some(true)`/`Some(false)` requests fullscreen/windowed; `None` leaves the window alone.
    /// It is safe, and expected, to return `Some` unconditionally with whatever the app's own
    /// setting currently is — the shell only calls [`Window::set_fullscreen`] when the request
    /// actually differs from what it last applied, so this does not fight the OS every frame.
    ///
    /// Before this existed there was no way for an app to reach the `winit::window::Window` at
    /// all, so a setting like a fullscreen flag could be flipped and saved but never acted on.
    /// java: this is what lets `Minecraft.toggleFullscreen` (`:1643`) — which reaches AWT's
    /// `Display.setFullscreen` directly — have a real effect here too.
    ///
    /// Defaults to `None`, so an app that never asks for fullscreen behaves exactly as before.
    fn wants_fullscreen(&self) -> Option<bool> {
        None
    }
    /// Whether fullscreen should be an exclusive video-mode switch (LWJGL 2's) rather than the
    /// borderless window, checked with [`Self::wants_fullscreen`]. A change while fullscreen
    /// re-applies it.
    ///
    /// Defaults to `false`, the borderless window every app had before this existed (the client's Borderless Fullscreen mod is ON by default, and only turning it off
    /// asks for exclusive).
    fn wants_exclusive_fullscreen(&self) -> bool {
        false
    }
    /// How the swap chain should present, checked once per frame before acquisition.
    ///
    /// Same contract as [`Self::wants_fullscreen`]: return `Some` unconditionally with the live
    /// settings; the shell reconfigures only when the request differs from what it last applied,
    /// so an unchanged request costs one comparison. `None` (the default) keeps whatever the
    /// shell built the context with, which is the behaviour from before this hook existed.
    fn wants_present(&self) -> Option<PresentRequest> {
        None
    }
    /// Called after the window resizes and the GPU context has been reconfigured.
    fn resized(&mut self, _gpu: &Gpu, _width: u32, _height: u32) {}
    /// The refresh rate of the monitor the window is on, in millihertz (`None` when the platform
    /// does not report one). Called before the first frame and again whenever it changes: the
    /// window moved to another monitor, or a fullscreen switch changed the display mode. The
    /// client's Aero title screen caps its frame rate to it.
    ///
    /// Defaults to doing nothing, so an app that never asks behaves exactly as before.
    fn monitor_refresh_changed(&mut self, _refresh_millihertz: Option<u32>) {}
    /// The size in physical pixels of the monitor the window is on (`None` when the platform does
    /// not report one). Called before the first frame and again whenever it changes: the window
    /// moved to another monitor, or the monitor's resolution changed. The client sizes its GUI by
    /// the monitor's height.
    ///
    /// Defaults to doing nothing, so an app that never asks behaves exactly as before.
    fn monitor_size_changed(&mut self, _size: Option<(u32, u32)>) {}
    /// The window's scale factor (the desktop's display scaling, 1.0 at 100%). Called before the
    /// first frame and again whenever it changes (a move to a monitor with other scaling, or a
    /// change of the setting). The replay viewer draws the recorded mouse pointer at the size
    /// the desktop's own pointer has at it.
    ///
    /// Defaults to doing nothing, so an app that never asks behaves exactly as before.
    fn window_scale_changed(&mut self, _scale_factor: f64) {}
    /// Called once as the loop exits — the place to save settings.
    fn shutdown(&mut self, _settings: &GameSettings) {}
}

/// What a completed [`Shell::run`] reports back.
#[derive(Debug, Clone)]
pub struct RunSummary {
    /// Frames presented.
    pub frames: u64,
    /// Game ticks run.
    pub ticks: u64,
    /// Wall time the loop ran for.
    pub elapsed: Duration,
    /// Mean frames per second across the run.
    ///
    /// A reciprocal, and therefore a bad unit for reasoning about a frame budget: 1000 → 2000 fps
    /// and 2000 → 4000 fps read as the same doubling but are 0.5 ms and 0.25 ms of reclaimed
    /// budget. Quote [`RunSummary::frame_time`]'s milliseconds for anything but a headline.
    pub average_fps: f32,
    /// Most recent one-second FPS sample.
    pub last_fps: u32,
    /// The whole run's frame-time distribution in milliseconds — mean, sd, min, p50, p95, p99,
    /// p99.9, max, and the `n` they cover.
    ///
    /// `average_fps` is a mean and a mean cannot see a hitch; §1.5 measured a 0.5 ms mean against
    /// a 3.16 ms worst frame. This is the field that can tell those apart.
    pub frame_time: FrameTimeSummary,
    /// Adapter name and backend, for the report.
    pub adapter: String,
    /// Structured adapter facts retained for crash-report enrichment.
    pub adapter_facts: Option<crate::AdapterFacts>,
    /// The swap-chain present mode the run actually used.
    ///
    /// The *resolved* mode, not the requested preference: an unsupported request falls back, and
    /// a measurement that reports what it asked for rather than what it got is not a measurement.
    /// `None` for a run that never got as far as creating a context.
    pub present_mode: Option<wgpu::PresentMode>,
    /// Per-phase GPU timestamps. Empty unless `MC_GPU_TIMING` was set.
    pub gpu: crate::pipeline::GpuTimings,
    /// Per presented frame: from the start of its loop iteration (where ticks and the frame build
    /// read input) until its `present` call returned, in milliseconds. The CPU side of input
    /// latency; GPU execution and scan-out come after it and are not included. Comparable between
    /// the serial loop and the pipelined paths, which is what it is for.
    pub input_to_present: FrameTimeSummary,
}

/// Opens the window, owns the GPU context, and runs the loop.
pub struct Shell;

impl Shell {
    /// Run until the window closes or a [`ShellConfig`] bound is hit.
    ///
    /// Must be called from the main thread — winit requires it on macOS and Windows.
    ///
    /// # Errors
    /// [`RenderError::EventLoop`] if the loop cannot start, [`RenderError::Window`] if the window
    /// cannot be created, or whatever [`Gpu::for_window`] failed with.
    pub fn run<A: ShellApp>(
        config: ShellConfig,
        settings: GameSettings,
        app: &mut A,
    ) -> Result<RunSummary, RenderError> {
        let event_loop = EventLoop::new().map_err(|e| RenderError::EventLoop(e.to_string()))?;
        // Poll, not Wait: the game redraws continuously rather than only on OS-requested repaints.
        event_loop.set_control_flow(ControlFlow::Poll);

        let mut runner = Runner {
            config,
            app,
            settings,
            input: InputState::new(),
            camera: Camera::default(),
            timer: Timer::default(),
            stats: FrameStats::new(),
            limiter: FrameLimiter::new(),
            focused: true,
            priority: crate::priority::GamePriority::default(),
            background_window: background_window_requested(),
            background_input: background_input_requested(),
            phases: PhaseList::new(),
            state: None,
            next_input_sequence: 0,
            ticks: 0,
            started: Instant::now(),
            failure: None,
            adapter: String::new(),
            adapter_facts: None,
            present_mode: None,
            trace: FrameTelemetry::from_env()
                .map_err(|error| RenderError::FrameTrace(error.to_string()))?,
            pending_resize: None,
            present_thread: None,
            pipelined_submit: false,
            decouple_target: None,
            drew_frame: false,
            wait_part: FramePart::Card,
            slow_frames: crate::slow_frames::SlowFrames::default(),
            input_to_present: InputToPresent::new(),
            // The first frame reports the monitor the window opened on.
            monitor_dirty: true,
            reported_refresh: None,
            reported_monitor_size: None,
            reported_scale: None,
            background: BackgroundWait::default(),
            icon_sizes: None,
            panicked: None,
            window_changes: WindowChanges::default(),
        };

        let loop_result = event_loop.run_app(&mut runner);
        // A panic `Runner::contain` caught: the loop ended at once; it goes on from here, as
        // winit's own resume would have.
        if let Some(payload) = runner.panicked.take() {
            std::panic::resume_unwind(payload);
        }
        // Archiving an opt-in trace occurs after the run and is not part of its elapsed time.
        let elapsed = runner.started.elapsed();
        // The measurement aid's summaries, in the bench's line format.
        for (label, phase) in &runner.input_to_present.phases {
            eprintln!("mc-rs input-to-present [{label}]: {}", phase.summary());
        }
        if let Some(mut trace) = runner.trace.take() {
            if loop_result.is_err() {
                trace.record_failure("event loop failed");
            } else if runner.failure.is_some() {
                trace.record_failure("shell failed");
            }
            match trace.finalize(loop_result.is_ok() && runner.failure.is_none()) {
                Ok(report) if report.completed => {}
                Ok(_) => {
                    runner.failure.get_or_insert_with(|| {
                        RenderError::FrameTrace(
                            "capture is incomplete; inspect its metadata".into(),
                        )
                    });
                }
                Err(error) => {
                    runner
                        .failure
                        .get_or_insert_with(|| RenderError::FrameTrace(error.to_string()));
                }
            }
        }
        if let Err(error) = loop_result {
            let error = RenderError::EventLoop(error.to_string());
            return Err(match runner.adapter_facts {
                Some(facts) => error.with_adapter(facts),
                None => error,
            });
        }

        if let Some(err) = runner.failure {
            return Err(match runner.adapter_facts {
                Some(facts) => err.with_adapter(facts),
                None => err,
            });
        }
        Ok(RunSummary {
            frames: runner.stats.total_frames(),
            ticks: runner.ticks,
            elapsed,
            average_fps: runner.stats.average_fps(),
            last_fps: runner.stats.fps(),
            frame_time: runner.stats.frame_time(),
            adapter: runner.adapter,
            adapter_facts: runner.adapter_facts,
            present_mode: runner.present_mode,
            gpu: runner.phases.gpu_timings(),
            input_to_present: runner.input_to_present.summary(),
        })
    }
}

/// A monitor's size in physical pixels, or `None` when it cannot be read. winit's own query panics
/// when the monitor is gone, and that is exactly when windows are moved, resized and refocused.
#[cfg(windows)]
fn monitor_size(monitor: &winit::monitor::MonitorHandle) -> Option<(u32, u32)> {
    use winit::platform::windows::MonitorHandleExtWindows;

    monitor_info::size(monitor.hmonitor())
}

/// The other platforms' queries cannot fail.
#[cfg(not(windows))]
fn monitor_size(monitor: &winit::monitor::MonitorHandle) -> Option<(u32, u32)> {
    Some(monitor.size().into())
}

/// The one Win32 call [`monitor_size`] needs.
#[cfg(windows)]
mod monitor_info {
    use std::ffi::c_void;

    /// `RECT`, in physical pixels.
    #[repr(C)]
    #[derive(Debug, Default, Clone, Copy)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    /// `MONITORINFO`.
    #[repr(C)]
    #[derive(Debug, Default, Clone, Copy)]
    struct Info {
        size: u32,
        monitor: Rect,
        work: Rect,
        flags: u32,
    }

    #[link(name = "user32")]
    extern "system" {
        /// `BOOL GetMonitorInfoW(HMONITOR hMonitor, LPMONITORINFO lpmi)`.
        fn GetMonitorInfoW(monitor: *mut c_void, info: *mut Info) -> i32;
    }

    /// The monitor's rectangle, `None` when it is gone.
    pub(super) fn size(handle: isize) -> Option<(u32, u32)> {
        let mut info = Info {
            size: std::mem::size_of::<Info>() as u32,
            ..Info::default()
        };
        // SAFETY: `info` is an initialised `MONITORINFO` that says its own size and outlives the
        // call; a stale handle makes the call fail, which is what the result says.
        let found = unsafe { GetMonitorInfoW(handle as *mut c_void, &mut info) } != 0;
        let rect = info.monitor;
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        (found && width > 0 && height > 0).then_some((width as u32, height as u32))
    }
}

/// Records `now` as the value last reported to the app and says whether it is news: nothing was
/// reported yet, or something else was.
fn newly_reported<T: PartialEq + Copy>(reported: &mut Option<T>, now: T) -> bool {
    reported.replace(now) != Some(now)
}

/// What [`loss_report`] takes from the runner besides the window and the GPU.
struct LossContext<'a> {
    started: Instant,
    frames: u64,
    focused: bool,
    submit: &'static str,
    backend: Option<&'a crate::AdapterFacts>,
    changes: &'a WindowChanges,
}

/// Where frames are submitted and presented: `paced` is `None` without a present thread, else
/// whether that thread paces its frames.
fn submit_path(paced: Option<bool>, pipelined_submit: bool) -> &'static str {
    match paced {
        None => "main thread",
        Some(true) if pipelined_submit => "present thread, paced",
        Some(false) if pipelined_submit => "present thread",
        Some(_) => "main thread, presented on the present thread",
    }
}

/// The device-loss report: what the window, the swap chain and the device-lost record say now.
fn loss_report(state: &Live, reason: &str, context: LossContext<'_>) -> DeviceLossReport {
    let now = Instant::now();
    let notice = state.gpu.device_health().notice();
    let mut changes = context.changes.clone();
    if let (times, Some(at)) = state.gpu.swap_chain_outdated() {
        changes.set(WindowChange::SwapChainRebuilt, at, times);
    }
    let (width, height) = state.gpu.window_size();
    let fullscreen = match (state.applied_fullscreen, state.exclusive_active) {
        (Some(true), true) => "exclusive fullscreen",
        (Some(true), false) => "borderless fullscreen",
        _ => "windowed",
    };
    DeviceLossReport {
        reason: reason.to_owned(),
        thread: notice.as_ref().map(|notice| notice.thread.clone()),
        noticed_after: notice.map(|notice| now.saturating_duration_since(notice.at)),
        uptime: now.saturating_duration_since(context.started),
        frames: context.frames,
        window_system: format!("{:?}", state.window_system),
        backend: context.backend.map_or_else(
            || "(unknown)".to_owned(),
            |facts| format!("{}, driver {}", facts.backend, facts.driver),
        ),
        present_mode: format!("{:?}", state.gpu.present_mode()),
        frame_latency: state.gpu.frame_latency(),
        swap_chain: format!("{width}x{height} {:?}", state.gpu.config.format),
        submit: context.submit.to_owned(),
        scale_factor: state.window.scale_factor(),
        fullscreen: fullscreen.to_owned(),
        focused: context.focused,
        recent_changes: changes.recent(now),
        gpu_memory: crate::gpu_health::GpuMemory::of(&state.gpu.device)
            .map(|memory| memory.to_string()),
    }
}

struct Live {
    window: Arc<Window>,
    gpu: Gpu,
    /// The window system the window is on ([`WindowSystem::of`]).
    window_system: WindowSystem,
    /// Wayland: the locked pointer's position hint is due ([`LockHint`]).
    lock_hint: LockHint,
    /// Wayland: a refused pointer lock was logged (once a run; it would be every screen closed).
    lock_refusal_logged: bool,
    /// Wayland: the missing exclusive fullscreen was logged (once a run).
    exclusive_refusal_logged: bool,
    /// A display-mode change is waiting for this desktop to get the input back, and that was
    /// logged ([`apply_fullscreen`]; once per wait).
    display_mode_wait_logged: bool,
    applied_cursor: Option<CursorMode>,
    /// The fullscreen state the window was last set to, so `apply_fullscreen` only calls
    /// `Window::set_fullscreen` when [`ShellApp::wants_fullscreen`] actually changes.
    applied_fullscreen: Option<bool>,
    /// The fullscreen kind last *requested* ([`ShellApp::wants_exclusive_fullscreen`]), kept
    /// even when exclusive fell back to borderless, so a missing video mode is not retried
    /// every frame.
    applied_exclusive: bool,
    /// The present request the swap chain was last configured for, so `apply_present` only
    /// reconfigures when [`ShellApp::wants_present`] actually changes.
    applied_present: Option<PresentRequest>,
    /// Whether the OS-pointer look grab (Raw Mouse Input off) is applied; see
    /// `apply_pointer_look`.
    applied_os_pointer: bool,
    /// A fully transparent cursor: the OS-pointer look hides the pointer with it, because winit
    /// clips a *hidden* grabbed pointer to one pixel and it could then not move at all.
    blank_cursor: Option<winit::window::CustomCursor>,
    /// A focus loss released the game's grab ([`release_grab_on_focus_loss`]):
    /// the next grab centres the pointer first, as LWJGL 2's `updateCursor` does on reactivation.
    regrab_centre: bool,
    /// The last frame released the grab with a re-centre (Windows): the next frame reads where
    /// the pointer is, once ([`settle_release_pointer`]).
    release_settle: bool,
    /// The window is in real (exclusive) fullscreen, as `apply_fullscreen` last set it: not the
    /// borderless fallback, not while suspended.
    exclusive_active: bool,
    /// Real fullscreen gave the desktop back when the window lost focus
    /// ([`suspend_exclusive_fullscreen`]); it comes back when the window has focus again.
    exclusive_suspended: bool,
    /// The plan [`guard_clip`] last worked to.
    clip_plan: ClipPlan,
    /// The clip [`guard_clip`] last saw in place for the game (or put there).
    clip_ours: Option<ClipRect>,
    /// When [`guard_clip`] last read the clip back.
    clip_checked_at: Option<Instant>,
    /// How many times [`guard_clip`] has put back a clip something else dropped.
    clip_repairs: u32,
}

struct Runner<'a, A: ShellApp> {
    config: ShellConfig,
    app: &'a mut A,
    settings: GameSettings,
    input: InputState,
    camera: Camera,
    timer: Timer,
    stats: FrameStats,
    limiter: FrameLimiter,
    /// See [`BACKGROUND_WINDOW_ENV`].
    background_window: bool,
    /// See [`BACKGROUND_INPUT_ENV`]: only read while `background_window` is set.
    background_input: bool,
    focused: bool,
    priority: crate::priority::GamePriority,
    phases: PhaseList,
    state: Option<Live>,
    /// One receipt-order counter shared by keyboard, mouse-button, and wheel ingress.
    next_input_sequence: u64,
    ticks: u64,
    started: Instant,
    failure: Option<RenderError>,
    adapter: String,
    adapter_facts: Option<crate::AdapterFacts>,
    present_mode: Option<wgpu::PresentMode>,
    trace: Option<FrameTelemetry>,
    /// The newest `Resized` size not yet applied (PRESENT-9). A drag or a fullscreen switch
    /// delivers a burst of these; only the last one before a frame is applied.
    pending_resize: Option<PhysicalSize<u32>>,
    /// `Some` only when [`PIPELINED_PRESENT_ENV`] or [`PIPELINED_SUBMIT_ENV`] asked for it
    /// (#14 step 1a).
    present_thread: Option<PresentThread>,
    /// [`PIPELINED_SUBMIT_ENV`] (#14 step 1b): frames are finished and submitted on the present
    /// thread. Only acted on while `present_thread` exists.
    pipelined_submit: bool,
    /// Where pipelined frames are recorded before their image exists
    /// ([`W18_OB_DECOUPLE_ENV`]); `None` until the first such frame and whenever that path is off.
    decouple_target: Option<DecoupleTarget>,
    /// The last `draw` presented (or, offscreen, completed) a frame: the
    /// next one may be drawn from `about_to_wait` ([`W18_OB_DIRECT_DRAW_ENV`]).
    drew_frame: bool,
    /// What a wait for the present thread or the swap chain is for in this frame.
    wait_part: FramePart,
    slow_frames: crate::slow_frames::SlowFrames,
    /// See [`RunSummary::input_to_present`] (and its per-phase samples).
    input_to_present: InputToPresent,
    /// The window's monitor may have changed (start, a move, a DPI change, a resize, a fullscreen
    /// switch): re-read its refresh rate before the next frame. See
    /// [`ShellApp::monitor_refresh_changed`].
    monitor_dirty: bool,
    /// The refresh rate last reported to the app (`None`: nothing reported yet).
    reported_refresh: Option<Option<u32>>,
    /// The monitor size last reported to the app (`None`: nothing reported yet).
    reported_monitor_size: Option<Option<(u32, u32)>>,
    /// The scale factor last reported to the app (`None`: nothing yet).
    reported_scale: Option<f64>,
    /// Whether the window is minimized, and the next frame's wait while the
    /// window is in the background ([`ShellApp::background_frame_cap`]).
    background: BackgroundWait,
    /// The pixel sizes ([`WindowIcon::target_sizes`]) the window icon was last set for; `None`
    /// until it has been set (and always without [`ShellConfig::icon`]).
    icon_sizes: Option<(u32, u32)>,
    /// A panic in a handler winit calls while it waits, held until `run_app` returns (see
    /// [`Runner::contain`]).
    panicked: Option<Box<dyn std::any::Any + Send>>,
    /// The window's recent changes, for a device-loss report.
    window_changes: WindowChanges,
}

impl<A: ShellApp> Runner<'_, A> {
    /// Sets the window icon again when the window's display scaling now wants other sizes (a move
    /// to a screen with another scaling, or the scaling changed). A plain move costs a scale-factor
    /// read and a comparison.
    fn refresh_window_icon(&mut self) {
        let (Some(icon), Some(live)) = (self.config.icon.as_ref(), self.state.as_ref()) else {
            return;
        };
        let sizes = WindowIcon::target_sizes(live.window.scale_factor());
        if self.icon_sizes != Some(sizes) {
            icon.apply(&live.window);
            self.icon_sizes = Some(sizes);
        }
    }

    fn start(&mut self, event_loop: &ActiveEventLoop) -> Result<(), RenderError> {
        let attrs = Window::default_attributes()
            .with_active(!self.background_window)
            .with_title(self.config.title.clone())
            .with_inner_size(winit::dpi::LogicalSize::new(
                self.config.width,
                self.config.height,
            ));
        // Linux: the id that ties the window to its `.desktop` entry (name and icon).
        #[cfg(all(unix, not(target_os = "macos")))]
        let attrs = crate::window_icon::with_desktop_id(attrs);
        let window = Arc::new(
            event_loop
                .create_window(attrs)
                .map_err(|e| RenderError::Window(e.to_string()))?,
        );
        // The size a screen-open re-centres the GUI cursor in; `Resized` keeps it current.
        let inner = window.inner_size();
        self.input.set_window_size(inner.width, inner.height);
        // Which window system winit picked (one Linux build runs on Wayland and on X11): the
        // pointer and fullscreen work differently on each.
        let window_system = WindowSystem::of(&window);
        tracing::info!(?window_system, "window system");
        self.input
            .set_os_pointer_look_available(window_system.moves_pointer());
        self.app.window_system(window_system);

        // The window's icon, at the sizes this screen's scaling wants (re-picked when it changes).
        if let Some(icon) = &self.config.icon {
            icon.apply(&window);
            self.icon_sizes = Some(WindowIcon::target_sizes(window.scale_factor()));
        }

        // Diagnostic for the frame-pacing question: `shell.acquire` was measured at
        // ~2.8-3 ms/frame under `PresentMode::AutoVsync`, far under a 60 Hz refresh's ~16.7 ms.
        // Logging the monitor winit actually sees turns "is this display just high-refresh" into
        // something a log line answers. `current_monitor` needs the window to exist, so this runs
        // right after `create_window` rather than before.
        if let Some(monitor) = window.current_monitor() {
            tracing::info!(
                monitor = ?monitor.name(),
                refresh_rate_millihertz = ?monitor.refresh_rate_millihertz(),
                size = ?monitor.size(),
                "current monitor",
            );
        } else {
            tracing::info!("window.current_monitor() returned None — no monitor info available");
        }

        // `presentMode` and `graphicsApi` are carried separately from `gpu_options()` because
        // `GpuOptions` is a struct-literal type across five crates' tests; see
        // `Gpu::for_window_with`.
        let borderless_without_vsync = starts_borderless_without_vsync(
            self.app.wants_fullscreen(),
            self.app.wants_exclusive_fullscreen(),
            self.app
                .wants_present()
                .unwrap_or_else(|| PresentRequest::from_settings(&self.settings)),
        );
        let ray_tracing = self.app.wants_ray_tracing();
        let mut gpu = Gpu::for_window_choosing(
            Arc::clone(&window),
            self.settings.gpu_options(),
            self.settings.present_mode,
            self.settings.graphics_api,
            borderless_without_vsync,
            ray_tracing,
            &mut |backend| self.app.graphics_api_opening(backend),
        )?;
        // `frameLatency` is not a `for_window_with` argument (that signature is shared with
        // tests). With the default latency this is a comparison and no reconfigure, so the
        // default path is exactly the pre-existing one.
        let initial_present = PresentRequest::from_settings(&self.settings);
        initial_present.apply(&mut gpu);
        let info = gpu.adapter_info();
        self.adapter_facts = Some(crate::AdapterFacts::from_info(&info));
        self.adapter = format!("{} ({:?})", info.name, info.backend);
        self.present_mode = Some(gpu.present_mode());
        tracing::info!(
            adapter = %self.adapter,
            present_mode = ?gpu.present_mode(),
            graphics_api = ?gpu.graphics_api(),
            "gpu context ready",
        );

        self.camera
            .set_viewport(gpu.config.width, gpu.config.height);
        // The slider's range, as every other reader of this value:
        // options.txt is read unclamped, as vanilla's `loadOptions` reads it.
        self.camera
            .set_view_distance_chunks(self.settings.render_distance_chunks.clamp(2, 32) as u32);
        self.camera.fov = self.settings.fov;
        self.camera.update();

        self.app.init(&gpu, &mut self.phases);
        self.timer.reset_clocks(0, 0);
        self.started = Instant::now();
        self.stats = FrameStats::new();
        self.limiter.reset();

        if self.config.grab_cursor_on_start {
            self.input.request_cursor(CursorMode::Grabbed);
        }
        // #14 step 1a, opt-in. Not on GL, whose context is the one backend where acquiring and
        // presenting off the creating thread is not something wgpu promises. Step 1b (the frame's
        // finish and submit on the same thread) needs it, so asking for 1b starts it too.
        let pipelined_submit = pipelined_submit_requested();
        if (pipelined_present_requested() || pipelined_submit) && info.backend != wgpu::Backend::Gl
        {
            if let Some(surface) = gpu.shared_surface() {
                match PresentThread::spawn(
                    surface,
                    gpu.device.clone(),
                    gpu.queue.ungated().clone(),
                    gpu.frame_pipe(),
                    Arc::clone(&window),
                ) {
                    Ok(thread) => {
                        tracing::info!(pipelined_submit, "pipelined present thread started");
                        self.present_thread = Some(thread);
                        self.pipelined_submit = pipelined_submit;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "pipelined present thread unavailable; presenting inline");
                    }
                }
            }
        }
        // A 1x1 transparent icon, for Raw Mouse Input off (`apply_pointer_look`). Creating it is
        // the only cost of that mode while it is unused.
        let blank_cursor = winit::window::CustomCursor::from_rgba(vec![0_u8; 4], 1, 1, 0, 0)
            .ok()
            .map(|source| event_loop.create_custom_cursor(source));
        self.state = Some(Live {
            window,
            gpu,
            window_system,
            lock_hint: LockHint::default(),
            lock_refusal_logged: false,
            exclusive_refusal_logged: false,
            display_mode_wait_logged: false,
            applied_cursor: None,
            applied_fullscreen: None,
            applied_exclusive: false,
            applied_present: Some(initial_present),
            applied_os_pointer: false,
            blank_cursor,
            regrab_centre: false,
            release_settle: false,
            exclusive_active: false,
            exclusive_suspended: false,
            clip_plan: ClipPlan::NotOurs,
            clip_ours: None,
            clip_checked_at: None,
            clip_repairs: 0,
        });
        Ok(())
    }

    /// Apply the newest pending `Resized` size once (PRESENT-9). Phases and the app are resized
    /// only when the GPU actually rebuilt its attachments: a repeated size, or the 0×0 Windows
    /// reports while minimised, used to rebuild fog's bind group and the UI projection anyway.
    fn apply_pending_resize(&mut self) {
        let Some(size) = self.pending_resize.take() else {
            return;
        };
        let Some(state) = self.state.as_mut() else {
            return;
        };
        frame_parts::expect_a_long_frame();
        // `configure` panics while a surface texture is alive; take back any pre-acquired one
        // (only when this size configures the swap chain).
        // If the present thread has not answered yet, keep the size for the next frame.
        let Some(rebuilt) = resize_swap_chain(
            &mut state.gpu,
            self.present_thread.as_mut(),
            size.width,
            size.height,
        ) else {
            self.pending_resize = Some(size);
            return;
        };
        // From the configured size, which never goes to 0×0: a minimised window used to leave
        // the camera with a zero-area viewport until the restore.
        self.camera
            .set_viewport(state.gpu.config.width, state.gpu.config.height);
        // Refresh even while an app is loading and prepares no world camera.
        // Active clients compose their view effects again in the next frame.
        self.camera.update();
        if rebuilt {
            self.phases
                .resize(&state.gpu, state.gpu.config.width, state.gpu.config.height);
            self.app
                .resized(&state.gpu, state.gpu.config.width, state.gpu.config.height);
        }
    }

    /// Switch rendering offscreen, or back to the window, when the app asks
    /// ([`ShellApp::offscreen_render_size`]). One comparison when nothing changes. Returns
    /// `false` when the switch must wait a frame (the present thread still holds an image).
    fn apply_offscreen_request(&mut self) -> bool {
        let wanted = self.app.offscreen_render_size();
        let Some(state) = self.state.as_mut() else {
            return true;
        };
        if wanted == state.gpu.render_override() {
            return true;
        }
        // The window's image is acquired on this thread while offscreen (for the preview), and
        // by the present thread again afterwards: it must hold none across the switch.
        if !self
            .present_thread
            .as_mut()
            .is_none_or(PresentThread::quiesce)
        {
            return false;
        }
        // Going offscreen, the present thread has just dropped any
        // image it held without presenting it, and a dropped image is not always given back:
        // every acquire of the window's preview then waited out its whole timeout, a second per
        // exported frame from the second export of a session on. A fresh swap chain has all its
        // images. Once per export start.
        let rebuilt =
            wanted.is_some() && self.present_thread.is_some() && state.gpu.rebuild_swap_chain();
        // Back to the window, or minimised: an image still lost is given back
        // now, or at the next configure point.
        settle_lost_image(&mut state.gpu, self.present_thread.as_mut(), rebuilt);
        // Every target at the export's size is made here. A size the GPU has
        // no memory for (an 8K export with post effects on a 4 GB card) was a panic in wgpu's
        // default error handler; the scopes catch it, the window's size comes back and the app
        // hears why. Only on a switch, never per frame.
        let device = state.gpu.device.clone();
        let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let invalid = device.push_error_scope(wgpu::ErrorFilter::Validation);
        if state.gpu.set_render_override(wanted) {
            let (width, height) = (state.gpu.config.width, state.gpu.config.height);
            tracing::info!(?wanted, width, height, "offscreen rendering switched");
            self.camera.set_viewport(width, height);
            self.camera.update();
            self.phases.resize(&state.gpu, width, height);
            self.app.resized(&state.gpu, width, height);
        }
        let invalid = pollster::block_on(invalid.pop());
        let failed = pollster::block_on(oom.pop()).or(invalid);
        if let (Some(error), Some(_)) = (failed, wanted) {
            tracing::warn!(%error, ?wanted, "offscreen rendering failed; back to the window");
            if state.gpu.set_render_override(None) {
                let (width, height) = (state.gpu.config.width, state.gpu.config.height);
                self.camera.set_viewport(width, height);
                self.camera.update();
                self.phases.resize(&state.gpu, width, height);
                self.app.resized(&state.gpu, width, height);
            }
            self.app.offscreen_failed(&error.to_string());
        }
        true
    }

    /// Tell the app the window's monitor refresh rate and size when they may have changed. One
    /// `bool` test on every other frame; the OS query runs only after a move, a DPI change, a
    /// resize, a focus gain (the display settings may have changed meanwhile) or a fullscreen
    /// switch, and the app hears only real changes.
    fn report_monitor_refresh(&mut self) {
        if !std::mem::take(&mut self.monitor_dirty) {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let monitor = state.window.current_monitor();
        let refresh = monitor
            .as_ref()
            .and_then(|monitor| monitor.refresh_rate_millihertz());
        let size = monitor.as_ref().and_then(monitor_size);
        // A monitor that cannot be read right now (unplugged, changing mode) keeps the last answer:
        // a guess would resize the GUI under the player.
        let unreadable = size.is_none() && matches!(self.reported_monitor_size, Some(Some(_)));
        // Read on the same occasions (a DPI change sets the flag too).
        let scale = state.window.scale_factor();
        if !unreadable && newly_reported(&mut self.reported_monitor_size, size) {
            tracing::info!(?size, "window monitor size");
            self.app.monitor_size_changed(size);
        }
        if self.reported_refresh != Some(refresh) {
            self.reported_refresh = Some(refresh);
            tracing::info!(refresh_rate_millihertz = ?refresh, "window monitor refresh rate");
            self.app.monitor_refresh_changed(refresh);
        }
        if self.reported_scale != Some(scale) {
            self.reported_scale = Some(scale);
            // With a fractional desktop scale, a swap chain smaller than the window's physical
            // size would be magnified by the compositor: the sizes tell.
            tracing::info!(
                scale,
                window = ?state.window.inner_size(),
                swap_chain = ?state.gpu.window_size(),
                "window scale factor"
            );
            self.app.window_scale_changed(scale);
        }
    }

    fn should_stop(&self) -> bool {
        !self.app.keep_running()
            || self
                .config
                .max_frames
                .is_some_and(|n| self.stats.total_frames() >= n)
            || self
                .config
                .max_duration
                .is_some_and(|d| self.started.elapsed() >= d)
    }

    /// One iteration of vanilla's `runGameLoop`.
    ///
    /// Every stage is inside its own [`profile_scope!`](mc_core::profile_scope), because "the
    /// frame takes 14 ms" is not a finding — the five stages below are the first partition that
    /// can *be* a finding, and four of them are outside the app entirely. `shell.acquire` and
    /// `shell.present` in particular are where a swap-chain that is pacing us shows up, and no
    /// amount of instrumenting the client would have found that.
    fn draw(&mut self) {
        mc_core::profile_scope!("shell.draw");
        frame_parts::switch(FramePart::Other);
        // The time since the last frame that was shown says nothing if one in between wasn't.
        if !self.drew_frame {
            frame_parts::expect_a_long_frame();
        }
        // Set again once this call presents a frame.
        self.drew_frame = false;
        // The start of the input-to-present span (`RunSummary::input_to_present`): ticks and the
        // frame build below read input after this point.
        let iteration_started = Instant::now();
        self.priority
            .follow(self.focused && !self.background_window);
        // Before the timer and every app hook, exactly where the eager `Resized` handler used to
        // have run by this point (window events are delivered before `RedrawRequested`).
        self.apply_pending_resize();
        // Raw Mouse Input off: read the pointer and re-centre it now, right after the event
        // pump, as LWJGL 2's `Display.update` polls the mouse after pumping messages; the ticks
        // and the frame's look come after this (`poll_pointer_look`). After a release, where
        // the pointer really is (`settle_release_pointer`).
        if !self.background_window {
            if let Some(state) = self.state.as_mut() {
                poll_pointer_look(state, &mut self.input);
                settle_release_pointer(state, &mut self.input, self.focused);
            }
        }
        // Before this frame's cap is read (one `bool` test unless it moved).
        self.report_monitor_refresh();
        // One comparison unless a video export starts or ends.
        if !self.apply_offscreen_request() {
            return;
        }
        let Some(state) = self.state.as_mut() else {
            return;
        };
        // A lost device draws nothing again, and wgpu raises no error for what is
        // made on it: the next mapped buffer anywhere panicked (an AMD PC's export crash). Stop the loop with the driver's reason instead; `main` turns it into
        // a crash report. One atomic load per frame.
        if state.gpu.is_device_lost() {
            let reason = state
                .gpu
                .device_lost()
                .unwrap_or_else(|| "no reason given".to_owned());
            // What the shell saw, for the log and the crash report: wgpu gives no more than the
            // reason.
            let report = loss_report(
                state,
                &reason,
                LossContext {
                    started: self.started,
                    frames: self.stats.total_frames(),
                    focused: self.focused,
                    submit: submit_path(
                        self.present_thread.as_ref().map(|thread| thread.pacing),
                        self.pipelined_submit,
                    ),
                    backend: self.adapter_facts.as_ref(),
                    changes: &self.window_changes,
                },
            );
            tracing::error!(
                %reason,
                report = %report.summary(),
                "the GPU device was lost; stopping"
            );
            self.app.device_lost_report(&report);
            // The app's words when it has any (a running export names its fix).
            let message = self.app.device_lost(&reason).unwrap_or(reason);
            self.failure = Some(RenderError::DeviceLost(message));
            return;
        }
        // Evaluate this before any timer update or app simulation hook. A diagnostic client can
        // therefore freeze from the state observed at the end of the prior frame.
        let diagnostic_clock = self.app.diagnostic_clock();
        if diagnostic_clock.is_some() {
            // Discard held/raw device state accumulated before entering diagnostic mode.
            // Synthetic diagnostic input, if any, is owned by the client and does not arrive via
            // this OS-facing shell state.
            self.input.clear_held();
            self.settings.keys.unpress_all();
        }
        if self.trace.is_some() {
            self.app.begin_diagnostic_frame();
        }
        // One emptiness test while the measurement aid is unset.
        if !self.input_to_present.phases.is_empty() {
            let current = self.trace.as_ref().map(|_| self.app.diagnostic_phase());
            self.input_to_present.current = current.and_then(|current| {
                self.input_to_present
                    .phases
                    .iter()
                    .position(|(wanted, _)| wanted == current)
            });
        }
        // Clock reads and retained samples exist only in explicitly requested diagnostic runs.
        // Phase durations describe this draw. Present-to-present intervals include the prior
        // draw's limiter and event-loop work, so the phase row is not an additive partition.
        let mut trace_clock = self.trace.as_ref().map(|_| Instant::now());
        let mut trace_phases = PhaseTimings::default();

        if let Some(DiagnosticClock::Invalid(reason)) = diagnostic_clock {
            if let Some(trace) = self.trace.as_mut() {
                trace.record_failure(reason);
            }
            self.failure = Some(RenderError::FrameTrace(format!(
                "diagnostic simulation barrier failed: {reason}"
            )));
            return;
        }

        // Fixed-rate ticks first, then exactly one render. java: Minecraft.runGameLoop. An
        // explicitly selected diagnostic clock never reads a host clock; `None` retains the
        // ordinary live/replay behavior.
        if let Err(error) = advance_simulation_clock(&mut self.timer, diagnostic_clock) {
            if let Some(trace) = self.trace.as_mut() {
                trace.record_failure("diagnostic simulation clock rejected");
            }
            self.failure = Some(RenderError::FrameTrace(format!(
                "diagnostic simulation clock failed: {error}"
            )));
            return;
        }
        {
            mc_core::profile_scope!("shell.before_ticks");
            frame_parts::switch(FramePart::Packets);
            self.app.before_ticks(&mut self.camera);
        }
        trace_phase_boundary(&mut trace_clock, &mut trace_phases, FramePhase::BeforeTicks);
        {
            mc_core::profile_scope!("shell.ticks");
            frame_parts::switch(FramePart::Tick);
            // One tick per due tick, a sub-tick each in the 60 TPS mode. The app picks the rate
            // only where a world tick starts; the ticks still due are converted there.
            let mut due = self.timer.elapsed_ticks();
            while due > 0 {
                if self.timer.at_world_tick_boundary() {
                    let wanted = self.app.world_tick_boundary();
                    due = self.timer.switch_sub_ticks(wanted, due);
                }
                due -= 1;
                self.ticks += 1;
                self.app.tick(&mut TickCtx {
                    input: &mut self.input,
                    settings: &mut self.settings,
                    camera: &mut self.camera,
                    tick: self.ticks,
                });
                self.timer.tick_ran();
            }
        }
        trace_phase_boundary(&mut trace_clock, &mut trace_phases, FramePhase::Ticks);

        let partial_ticks = self.timer.render_partial_ticks();
        self.app.sub_tick_partial(self.timer.sub_tick_partial());
        {
            mc_core::profile_scope!("shell.app_frame");
            frame_parts::switch(FramePart::Scene);
            self.app.frame(&mut FrameCtx {
                gpu: &state.gpu,
                // Disjoint fields of `self`, so the borrow checker splits this cleanly: `state`
                // is `self.state`, the phase list is `self.phases`.
                phases: &mut self.phases,
                camera: &mut self.camera,
                input: &mut self.input,
                settings: &self.settings,
                partial_ticks,
                stats: &self.stats,
            });
        }
        trace_phase_boundary(&mut trace_clock, &mut trace_phases, FramePhase::AppFrame);
        frame_parts::switch(FramePart::Other);
        self.app.finalize_camera(&mut self.camera);

        if !self.background_window {
            apply_cursor(state, &mut self.input, self.focused);
            apply_pointer_look(state, &mut self.input, self.focused);
        }
        // A fullscreen switch can change the display mode.
        let fullscreen_before = (state.applied_fullscreen, state.applied_exclusive);
        let exclusive = exclusive_wanted(
            self.app.wants_exclusive_fullscreen(),
            state.exclusive_suspended,
        );
        let exclusive = exclusive_available(state, exclusive);
        apply_fullscreen(state, self.app.wants_fullscreen(), exclusive);
        if (state.applied_fullscreen, state.applied_exclusive) != fullscreen_before {
            self.monitor_dirty = true;
            frame_parts::expect_a_long_frame();
        }
        // After the grab and the fullscreen switch, which move the window and set
        // the clip, so the check sees this frame's client area.
        if !self.background_window {
            guard_clip(state, &mut self.input, self.focused, Instant::now());
        }
        // C1-10: before `acquire`, because `Surface::configure` panics while a surface texture
        // is alive. An unchanged request is one comparison.
        if let Some(want) = present_reconciliation(state.applied_present, self.app.wants_present())
        {
            // With a present thread, configure only once it holds no image (else: next frame).
            // A request that configures nothing keeps the image.
            frame_parts::expect_a_long_frame();
            if let Some(mode) = apply_present(state, self.present_thread.as_mut(), want) {
                self.present_mode = Some(mode);
            } else {
                // Retried next frame even if the request goes back to the
                // applied one meanwhile, so an image the late answer dropped is given back.
                state.applied_present = None;
            }
        }
        trace_phase_boundary(&mut trace_clock, &mut trace_phases, FramePhase::Camera);

        // While a video export renders offscreen, frames come from (and stay
        // in) the offscreen target; the present thread is left idle.
        let offscreen = state.gpu.render_override().is_some();
        // While the GPU sets the frame rate, the image path (see `GPU_BOUND_IMAGE_PATH_ENV`).
        let refresh_wait = present_mode_waits_for_refresh(state.gpu.config.present_mode);
        self.wait_part = if refresh_wait {
            FramePart::Screen
        } else {
            FramePart::Card
        };
        let gpu_bound = !offscreen
            && self
                .present_thread
                .as_mut()
                .is_some_and(|thread| thread.gpu_bound_frame(refresh_wait));
        // Record this frame now, into the decoupled target, and wait for its
        // image afterwards (see `W18_OB_DECOUPLE_ENV`). Not with GPU timestamps, whose frames are
        // submitted on this thread as soon as they are recorded.
        let mut early: Option<wgpu::CommandEncoder> = None;
        if !offscreen
            && self.pipelined_submit
            && self.present_thread.is_some()
            && decouple_requested()
            && !crate::w18_ob_ab::off(crate::w18_ob_ab::DECOUPLE)
            && state
                .gpu
                .config
                .usage
                .contains(wgpu::TextureUsages::COPY_DST)
            && !crate::context::gpu_timing_requested()
            && !gpu_bound
        {
            let target = match self.decouple_target.take() {
                Some(target) if target.matches(&state.gpu) => target,
                _ => DecoupleTarget::new(&state.gpu),
            };
            {
                mc_core::profile_scope!("shell.phases_render");
                let _drawing = frame_parts::within(FramePart::Drawing);
                early = self.phases.record_unsubmitted(
                    &state.gpu,
                    &target.view,
                    &self.camera,
                    partial_ticks,
                );
            }
            self.decouple_target = Some(target);
            trace_phase_boundary(&mut trace_clock, &mut trace_phases, FramePhase::Render);
        } else if !crate::w18_ob_ab::off(crate::w18_ob_ab::DECOUPLE) && !gpu_bound {
            // The path is off: nothing keeps the target alive. (The measurement aid's off
            // frames keep it, and so do GPU-bound frames, so the frames after them do not
            // rebuild it.)
            self.decouple_target = None;
        }
        // Hand the recorded frame to the present thread now, without waiting
        // for its image (see `W19_O1_HANDOFF_ENV`); the image path below otherwise.
        if early.is_some()
            && handoff_requested()
            && self.decouple_target.is_some()
            && self
                .present_thread
                .as_ref()
                .is_some_and(PresentThread::can_hand_off)
        {
            if let (Some(enc), Some(thread), Some(target)) = (
                early.take(),
                self.present_thread.as_mut(),
                self.decouple_target.as_ref(),
            ) {
                // Pending behind the frames already handed off, without waiting for their submits.
                state.gpu.defer_frame_for_handoff(enc);
                trace_phase_boundary(&mut trace_clock, &mut trace_phases, FramePhase::Acquire);
                {
                    // The frame as recorded holds the bytes its image will hold.
                    mc_core::profile_scope!("shell.after_render");
                    let frame = AcquiredFrame::from_recorded_target(
                        target.texture.clone(),
                        target.view.clone(),
                    );
                    self.app.after_render(&state.gpu, &frame);
                }
                trace_phase_boundary(&mut trace_clock, &mut trace_phases, FramePhase::AfterRender);
                let handed = {
                    mc_core::profile_scope!("shell.present");
                    let _wait = frame_parts::within(self.wait_part);
                    thread.hand_off(
                        &mut state.gpu,
                        &target.texture,
                        iteration_started,
                        &mut self.input_to_present,
                    )
                };
                let skipped = thread.take_skipped();
                let dead = thread.is_dead();
                if let Some(trace) = self.trace.as_mut() {
                    for _ in 0..skipped {
                        trace.acquire_skipped();
                    }
                }
                if dead {
                    tracing::error!(
                        "pipelined present thread stopped; presenting inline from now on"
                    );
                    self.present_thread = None;
                    state.gpu.frame_pipe().abandon();
                }
                if !handed {
                    // The gated queue submits the frame, in order, with no image to show it in,
                    // as for an unavailable image.
                    state.gpu.flush_staged_writes();
                    if let Some(trace) = self.trace.as_mut() {
                        trace.acquire_skipped();
                    }
                    mc_core::profile_scope!("shell.limiter");
                    // Or the event loop's wait, for a window in the background.
                    if !self.pace_in_background() {
                        self.limiter
                            .wait(self.app.effective_frame_cap(&self.settings, self.focused));
                    }
                    return;
                }
                self.end_iteration(trace_clock, trace_phases, true);
                return;
            }
        }
        let acquired = {
            mc_core::profile_scope!("shell.acquire");
            let _wait = frame_parts::within(self.wait_part);
            match self.present_thread.as_mut() {
                Some(thread) if !offscreen => thread.take_frame(
                    &mut state.gpu,
                    &mut self.input_to_present,
                    iteration_started.elapsed(),
                ),
                _ => state.gpu.acquire(),
            }
        };
        if self
            .present_thread
            .as_ref()
            .is_some_and(PresentThread::is_dead)
        {
            tracing::error!("pipelined present thread stopped; presenting inline from now on");
            self.present_thread = None;
            // A frame it was handed is gone; queue calls must not wait for its submit.
            state.gpu.frame_pipe().abandon();
        }
        trace_phase_boundary(&mut trace_clock, &mut trace_phases, FramePhase::Acquire);
        let frame = match acquired {
            Ok(frame) => frame,
            // Occluded or timed out: skip this frame rather than stalling the loop.
            Err(RenderError::FrameUnavailable) => {
                if let Some(trace) = self.trace.as_mut() {
                    trace.acquire_skipped();
                }
                // A frame already recorded for an image that never came is
                // submitted with its staged writes (it only draws into the decoupled target).
                if let Some(enc) = early.take() {
                    state.gpu.submit_frame(enc.finish());
                }
                // PRESENT-7. `app.frame` has already staged this iteration's buffer writes and
                // nothing will be recorded; submit them now instead of letting every skipped
                // iteration's staging pile up until the window is visible again.
                state.gpu.flush_staged_writes();
                // java: `runGameLoop` calls `Display.sync(getLimitFramerate())` on every loop,
                // presented or not. Skipping it here made an occluded window spin uncapped.
                // Uncapped stays uncapped (`None` returns at once), as in vanilla.
                {
                    mc_core::profile_scope!("shell.limiter");
                    // Or the event loop's wait, for a window in the background
                    // (a minimized window lands here on every frame).
                    if !self.pace_in_background() {
                        self.limiter
                            .wait(self.app.effective_frame_cap(&self.settings, self.focused));
                    }
                }
                return;
            }
            Err(e) => {
                tracing::error!(error = %e, "frame acquisition failed");
                if let Some(enc) = early.take() {
                    state.gpu.submit_frame(enc.finish());
                }
                self.failure = Some(e);
                return;
            }
        };

        let pipelined_submit = self.pipelined_submit && self.present_thread.is_some() && !offscreen;
        // The frame recorded above goes into its image with one copy, in the
        // same encoder, and is left pending exactly as `render_deferred` leaves it (or, if the
        // present thread has just stopped, submitted here as the serial loop does). If the copy
        // cannot be made (the image does not match what was recorded: a reconfiguration between
        // the two), the recorded work is submitted with its staged uploads and this image is
        // skipped, as an unavailable one is; the next frame records at the new size. Phases are
        // never recorded twice in one frame.
        let mut recorded = false;
        if let Some(mut enc) = early.take() {
            let copied = match (
                self.decouple_target.as_ref(),
                frame.color_texture(&state.gpu),
            ) {
                (Some(target), Some(image)) => target.copy_into(&mut enc, image),
                _ => false,
            };
            if !copied {
                state.gpu.submit_frame(enc.finish());
                if let Some(trace) = self.trace.as_mut() {
                    trace.acquire_skipped();
                }
                drop(frame);
                mc_core::profile_scope!("shell.limiter");
                // Or the event loop's wait, for a window in the background.
                if !self.pace_in_background() {
                    self.limiter
                        .wait(self.app.effective_frame_cap(&self.settings, self.focused));
                }
                return;
            }
            if pipelined_submit {
                state.gpu.defer_frame(enc);
            } else {
                state.gpu.submit_frame(enc.finish());
            }
            recorded = true;
        }
        if !recorded {
            {
                mc_core::profile_scope!("shell.phases_render");
                let _drawing = frame_parts::within(FramePart::Drawing);
                if pipelined_submit {
                    self.phases.render_deferred(
                        &state.gpu,
                        frame.view(),
                        &self.camera,
                        partial_ticks,
                    );
                } else {
                    self.phases
                        .render(&state.gpu, frame.view(), &self.camera, partial_ticks);
                }
            }
            trace_phase_boundary(&mut trace_clock, &mut trace_phases, FramePhase::Render);
        }
        {
            mc_core::profile_scope!("shell.after_render");
            self.app.after_render(&state.gpu, &frame);
        }
        trace_phase_boundary(&mut trace_clock, &mut trace_phases, FramePhase::AfterRender);
        if offscreen {
            // The frame stays offscreen (presenting it is a no-op); the window
            // shows the app's preview when it asks for one.
            mc_core::profile_scope!("shell.present");
            if self.app.wants_window_preview() {
                if let Ok(window) = state.gpu.acquire_window() {
                    self.app.draw_window_preview(&state.gpu, &frame, &window);
                    state.window.pre_present_notify();
                    window.present(&state.gpu.queue);
                }
            }
            drop(frame);
        } else {
            mc_core::profile_scope!("shell.present");
            let _wait = frame_parts::within(self.wait_part);
            match self.present_thread.as_mut() {
                // #14 step 1a: the thread presents and pre-acquires the next image while this
                // thread runs the next iteration's ticks and frame build. Step 1b: it first
                // finishes and submits the frame `render_deferred` left pending (`None` if an
                // `after_render` readback already had to submit it here).
                Some(thread) => {
                    let pending = if pipelined_submit {
                        state.gpu.take_pending_frame()
                    } else {
                        None
                    };
                    thread.present(frame, pending, iteration_started, &state.gpu);
                }
                None => {
                    state.window.pre_present_notify();
                    frame.present(&state.gpu.queue);
                    self.input_to_present.record(iteration_started.elapsed());
                }
            }
        }
        self.end_iteration(trace_clock, trace_phases, pipelined_submit);
    }

    /// The end of a presented iteration, shared by the image path and the hand-off:
    /// the frame counters, the frame cap and the pacing, and the trace row.
    fn end_iteration(
        &mut self,
        mut trace_clock: Option<Instant>,
        mut trace_phases: PhaseTimings,
        pipelined_submit: bool,
    ) {
        trace_phase_boundary(&mut trace_clock, &mut trace_phases, FramePhase::Present);
        let completed_present = trace_clock;
        self.drew_frame = true;
        // One cached load unless the measurement aid is on.
        crate::w18_ob_ab::frame_presented();

        if self.stats.frame() {
            // The running totals let a log measure the game's speed: ticks per second of wall
            // time between two of these lines (20 at any frame rate of 2 FPS or more).
            tracing::debug!(
                fps = self.stats.fps(),
                frames = self.stats.total_frames(),
                ticks = self.ticks,
                "fps"
            );
        }
        // java: Minecraft.runGameLoop — Display.sync(getLimitFramerate()). See `frame_cap`.
        {
            mc_core::profile_scope!("shell.limiter");
            frame_parts::switch(FramePart::Limit);
            // Or the event loop's wait, for a window in the background.
            if !self.pace_in_background() {
                self.limiter
                    .wait(self.app.effective_frame_cap(&self.settings, self.focused));
            }
            frame_parts::switch(self.wait_part);
            // Step 1b pacing, after the cap: hold this iteration's end until the present thread
            // is nearly done, so the event loop pumps the input that arrives meanwhile and the
            // next iteration reads it, instead of reading older input and waiting for the image.
            if pipelined_submit {
                if let Some(thread) = self.present_thread.as_mut() {
                    // At most one handed-off frame ahead of the next one.
                    if let Some(state) = self.state.as_mut() {
                        thread.settle_handoffs(&mut state.gpu, &mut self.input_to_present);
                    }
                    thread.pace();
                }
            }
        }
        trace_phase_boundary(&mut trace_clock, &mut trace_phases, FramePhase::Limiter);
        self.watch_for_slow_frames();
        if let (Some(trace), Some(presented_at)) = (self.trace.as_mut(), completed_present) {
            if let Err(error) = trace.record_present_with_work(
                presented_at,
                self.app.diagnostic_phase(),
                trace_phases,
                self.app.diagnostic_work(),
            ) {
                trace.record_failure("invalid shell timing sequence");
                self.failure = Some(RenderError::FrameTrace(error.to_string()));
            }
        }
    }

    /// The end of a frame for the log line about slow ones ([`crate::slow_frames`]); the time
    /// until the next call of [`Self::draw`] is the system's.
    fn watch_for_slow_frames(&mut self) {
        let Some(times) = frame_parts::take(FramePart::Window) else {
            frame_parts::start(FramePart::Window);
            return;
        };
        // A test's window is never in front.
        let in_front = self.focused || self.background_window;
        let offscreen = self
            .state
            .as_ref()
            .is_none_or(|state| state.gpu.render_override().is_some());
        let line = self.slow_frames.frame(
            Instant::now(),
            &times,
            in_front && !offscreen && self.app.slow_frames_matter(),
            crate::thread_cycles::current_thread_cycles(),
        );
        if let Some(line) = line {
            tracing::info!("{line}");
        }
    }

    /// The frame cap of a window in the background, at the end of an iteration.
    /// The window is not focused, or it is minimized, and the app has a background cap
    /// ([`ShellApp::background_frame_cap`]): the next frame is scheduled at the lower of the two
    /// caps and waited for in the event loop (`about_to_wait`), where the focus coming back or a
    /// restore starts it at once. Returns `false` after a `bool` test for a focused window, and
    /// whenever the app has no background cap: the limiter then paces the frame as before.
    fn pace_in_background(&mut self) -> bool {
        let (app, settings, focused) = (&self.app, &self.settings, self.focused);
        let Some(cap) = background_cap(
            focused,
            self.background.minimized(),
            |minimized| app.background_frame_cap(minimized),
            || app.effective_frame_cap(settings, focused),
        ) else {
            return false;
        };
        self.background.schedule(cap, Instant::now());
        true
    }
}

/// Dispatch one shell simulation-clock update. The `None` arm is deliberately the ordinary
/// host-clock path; explicit diagnostic modes are the only arms that avoid a clock read.
fn advance_simulation_clock(
    timer: &mut Timer,
    clock: Option<DiagnosticClock>,
) -> Result<(), DiagnosticTimerError> {
    match clock {
        None => {
            timer.update();
            Ok(())
        }
        Some(DiagnosticClock::Step { micros }) => timer.advance_diagnostic_micros(micros),
        Some(DiagnosticClock::Frozen) => {
            timer.update_diagnostic_frozen();
            Ok(())
        }
        Some(DiagnosticClock::Invalid(_)) => {
            unreachable!("invalid diagnostic clocks are rejected by Runner::draw before dispatch")
        }
    }
}

/// Advance an enabled diagnostic clock without reading the clock in the ordinary path.
fn trace_phase_boundary(clock: &mut Option<Instant>, phases: &mut PhaseTimings, phase: FramePhase) {
    if let Some(previous) = clock.as_mut() {
        let now = Instant::now();
        phases.set(phase, now.duration_since(*previous));
        *previous = now;
    }
}

/// Set to anything but empty or `0` for a run that shares a desktop with someone working, such as
/// a benchmark batch: the window opens without taking focus, never captures the cursor, and
/// ignores keyboard and mouse input.
///
/// The cursor is the point of it, but ignoring input matters just as much for the numbers: with a
/// grabbed mouse, the person's own hand moved a "fixed" benchmark camera and changed the scene.
pub const BACKGROUND_WINDOW_ENV: &str = "MC_BACKGROUND_WINDOW";

fn background_window_requested() -> bool {
    std::env::var_os(BACKGROUND_WINDOW_ENV).is_some_and(|value| !value.is_empty() && value != "0")
}

/// Set to anything but empty or `0`, together with [`BACKGROUND_WINDOW_ENV`], for an automated
/// end-to-end run that plays through window messages posted to a window on a desktop nobody sees:
/// the background window then takes its keyboard, mouse button, wheel and pointer position events
/// as a focused window does. Everything else stays as [`BACKGROUND_WINDOW_ENV`] has it: the
/// window never takes focus, never captures, clips or moves the cursor, and ignores raw mouse
/// motion (which follows the physical mouse wherever the window is), so the camera only turns by
/// teleports. Without [`BACKGROUND_WINDOW_ENV`] this does nothing.
pub const BACKGROUND_INPUT_ENV: &str = "MC_BACKGROUND_INPUT";

fn background_input_requested() -> bool {
    std::env::var_os(BACKGROUND_INPUT_ENV).is_some_and(|value| !value.is_empty() && value != "0")
}

/// The frame cap to hand [`FrameLimiter::wait`] this frame.
///
/// # This is a correctness fix, not an optimisation
///
/// This used to read "`None` when vsync is on, otherwise `maxFps`", on the reasoning that the
/// presentation engine already paces us and sleeping again would only add latency. That reasoning
/// is not vanilla's, and it made a `maxFps:120` setting do nothing: a measurement found
/// three runs at **359.8 / 359.7 / 359.8 fps** — the display's refresh rate — with
/// `enableVsync:true, maxFps:120` set.
///
/// java: `Minecraft.runGameLoop` ends with
///
/// ```java
/// if (this.isFramerateLimitBelowMax()) {
///     Display.sync(this.getLimitFramerate());
/// }
/// ```
///
/// and `isFramerateLimitBelowMax` is `this.gameSettings.limitFramerate < 260`. Vsync is nowhere in
/// that condition. LWJGL's `Display.setVSyncEnabled` and `Display.sync` are independent knobs and
/// 1.8.9 runs both: with vsync on and `maxFps:120` on a 360 Hz display, vanilla renders 120 frames
/// a second, each presented on a vblank. So does this, now.
///
/// The `>= 260` unlimited sentinel is `FRAMERATE_UNLIMITED` and lives in
/// [`GameSettings::framerate_limit`](crate::settings::GameSettings::framerate_limit), which
/// already implements exactly `isFramerateLimitBelowMax`; this function is now only the statement
/// that vsync does not enter into it.
#[cfg(test)]
fn frame_cap(settings: &GameSettings) -> Option<u32> {
    settings.framerate_limit()
}

/// The window system a window is on. The pointer and fullscreen work differently on each, and one
/// Linux build runs on Wayland and on X11 (winit picks Wayland when the desktop offers it), so only
/// the window itself can say which applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowSystem {
    /// Windows.
    Windows,
    /// A Wayland compositor: most Linux desktops today (KDE Plasma, GNOME and others).
    Wayland,
    /// X11, which includes an X11 program on a Wayland desktop (through XWayland).
    X11,
    /// macOS.
    MacOs,
    /// Anything else winit runs on.
    Other,
}

impl WindowSystem {
    /// The window system `window` is on.
    #[must_use]
    pub fn of(window: &Window) -> WindowSystem {
        use winit::raw_window_handle::HasWindowHandle;
        match window.window_handle() {
            Ok(handle) => WindowSystem::from_raw(&handle.as_raw()),
            Err(_) => WindowSystem::Other,
        }
    }

    /// The window system a raw window handle belongs to.
    #[must_use]
    pub fn from_raw(handle: &winit::raw_window_handle::RawWindowHandle) -> WindowSystem {
        use winit::raw_window_handle::RawWindowHandle;
        match handle {
            RawWindowHandle::Win32(_) => WindowSystem::Windows,
            RawWindowHandle::Wayland(_) => WindowSystem::Wayland,
            RawWindowHandle::Xlib(_) | RawWindowHandle::Xcb(_) => WindowSystem::X11,
            RawWindowHandle::AppKit(_) => WindowSystem::MacOs,
            _ => WindowSystem::Other,
        }
    }

    /// Whether a program may move the pointer whenever it likes (`Window::set_cursor_position`).
    /// Raw Mouse Input off needs that: it warps the pointer back to the window centre after
    /// every frame with motion. So does a screen's re-centre as the game lets go of the pointer.
    ///
    /// Not on Wayland: there winit can only give a locked pointer a position hint, which the
    /// compositor applies when the lock ends ([`LockHint`]). So on Wayland the game's grab is
    /// always the lock and the look always reads relative motion, as with Raw Mouse Input on.
    #[must_use]
    pub fn moves_pointer(self) -> bool {
        self != WindowSystem::Wayland
    }

    /// Whether real (exclusive) fullscreen, a video-mode switch, exists. Not on Wayland: winit
    /// ignores `Fullscreen::Exclusive` there and leaves the window as it was, so fullscreen is
    /// always the borderless kind.
    #[must_use]
    pub fn has_exclusive_fullscreen(self) -> bool {
        self != WindowSystem::Wayland
    }
}

/// `focused` is the window's focus: An unfocused window never holds the OS
/// pointer, whatever the game asks for ([`cursor_plan`]).
fn apply_cursor(state: &mut Live, input: &mut InputState, focused: bool) {
    let Some(requested) = input.cursor_mode() else {
        return;
    };
    // Taken even when the mode is already applied: a screen closed by a tick and another opened
    // by the same frame's input pass never reached the window as a grab, but `InputState` has
    // already put the GUI cursor at the centre, so the OS pointer must follow it there.
    let recentre = input.take_cursor_recentre();
    let plan = cursor_plan(
        requested,
        focused,
        state.applied_cursor,
        recentre,
        state.regrab_centre,
    );
    match plan {
        CursorPlan::Keep => {}
        CursorPlan::Grab { centre_first } => {
            // Back from another window with the grab still wanted: LWJGL 2's
            // `updateCursor` centres the pointer before it clips it. `Locked` pins the pointer
            // where it is, which after Alt-Tab can be outside the window (another monitor), where
            // a click would land in another application. The release left no clip, so the warp
            // is not clamped.
            state.regrab_centre = false;
            if centre_first {
                warp_to_release_point(&state.window);
            }
            // Locked is the mode we want. winit 0.30 implements it on Windows too, as a 1x1
            // `ClipCursor` rect at the pointer (see the Free arm); Confined is the fallback for
            // backends without it, such as X11 ([`grab_fallback`]).
            let grabbed = state
                .window
                .set_cursor_grab(CursorGrabMode::Locked)
                .or_else(|refused| match grab_fallback(state.window_system) {
                    Some(mode) => state.window.set_cursor_grab(mode),
                    None => Err(refused),
                });
            match grabbed {
                // A new lock: on Wayland its position hint goes out with this frame.
                Ok(()) => state.lock_hint.renew(state.window_system),
                // A Wayland compositor without pointer constraints refuses every grab: say so
                // once. The pointer stays hidden over the window and free to leave it; look
                // still reads relative motion while the pointer is over the window.
                Err(e) if !state.window_system.moves_pointer() => {
                    if !std::mem::replace(&mut state.lock_refusal_logged, true) {
                        tracing::warn!(
                            error = %e,
                            "the compositor cannot lock the pointer (no pointer-constraints \
                             support): in game the pointer can leave the window"
                        );
                    }
                }
                Err(e) => tracing::warn!(error = %e, "cursor grab unavailable"),
            }
            state.window.set_cursor_visible(false);
            state.applied_cursor = Some(CursorMode::Grabbed);
        }
        CursorPlan::Free { recentre } => {
            // java: MouseHelper.ungrabMouseCursor warps to the centre, then releases. Only a
            // focused grabbed -> free edge asks for the warp (`InputState::request_cursor`).
            //
            // The order has to depend on the platform. On Windows, winit 0.30 implements
            // `Locked` as a 1x1 `ClipCursor` rect at the pointer, and `SetCursorPos` is clamped
            // to an active clip while still returning success. So LWJGL's warp-first order moved
            // nothing there, and every screen opened wherever the last grab had caught the
            // pointer (the 2026-11-07 "cursor doesn't go back to the middle" report). Release
            // first on Windows; the cursor is still hidden, so the warp is not seen.
            //
            // The other platforms keep LWJGL's order; X11 and macOS accept either.
            #[cfg(not(windows))]
            if recentre {
                // Not on Wayland, where no program may move the pointer: the lock's position
                // hint, set while the lock was held, puts it at the centre ([`LockHint`]).
                if state.window_system.moves_pointer() {
                    warp_to_release_point(&state.window);
                }
            }
            // The focus event already released a grab; should one ever still
            // be applied while unfocused, winit cannot drop its clip, so do it here too.
            if !focused && state.applied_cursor == Some(CursorMode::Grabbed) {
                os_cursor::release_clip();
            }
            let _ = state.window.set_cursor_grab(CursorGrabMode::None);
            #[cfg(windows)]
            if recentre {
                warp_to_release_point(&state.window);
                state.release_settle = true;
            }
            state.window.set_cursor_visible(true);
            state.applied_cursor = Some(CursorMode::Free);
        }
    }
    refresh_lock_hint(state);
}

/// Send the locked pointer's position hint (the release point) when [`LockHint`] has one due:
/// one `bool` test a frame otherwise, and nothing but on Wayland. Sent while the game holds the
/// lock, it is committed with this frame and is where the compositor puts the pointer when a
/// screen opens.
fn refresh_lock_hint(state: &mut Live) {
    if !state.lock_hint.take_due(state.applied_cursor) {
        return;
    }
    let size = state.window.inner_size();
    if size.width == 0 || size.height == 0 {
        return;
    }
    if let Err(e) = state.window.set_cursor_position(cursor_centre(size)) {
        // No lock yet: the pointer is outside the window, and winit takes the lock as it enters
        // (`CursorEntered` asks for the hint again).
        tracing::debug!(error = %e, "no pointer lock to give a position hint yet");
    }
}

/// What [`apply_cursor`] does to the OS pointer this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CursorPlan {
    /// The pointer is already as it should be.
    Keep,
    /// Grab (hide and lock) it, warping it to the window centre first when `centre_first`.
    Grab { centre_first: bool },
    /// Release (show and free) it, warping it to the release point when `recentre`.
    Free { recentre: bool },
}

/// The OS pointer follows the game's request while the window has focus and
/// is free otherwise. `applied` is the mode last applied, `recentre` a pending release re-centre
/// ([`InputState::take_cursor_recentre`]), `regrab_centre` a focus loss released the grab since.
///
/// java (LWJGL 2.9.4, `WindowsDisplay`): `shouldGrab()` is `!isMinimized && isFocused &&
/// Mouse.isGrabbed()`, `updateClipping` clips only while focused (else `resetCursorClipping`), and
/// `updateCursor` centres the pointer whenever it grabs. The request itself (`Mouse.isGrabbed()`,
/// vanilla's `inGameHasFocus`) is not touched by a focus loss: the pause menu that
/// `EntityRenderer.updateCameraAndRender` opens after 500 ms of lost focus is what ungrabs it,
/// and without that menu (`pauseOnLostFocus:false`) refocusing grabs again.
///
/// The centring is Windows-only, where the 1x1 `Locked` clip would otherwise keep the pointer
/// wherever Alt-Tab left it; elsewhere a warp can fail (Wayland) and is not needed.
fn cursor_plan(
    requested: CursorMode,
    focused: bool,
    applied: Option<CursorMode>,
    recentre: bool,
    regrab_centre: bool,
) -> CursorPlan {
    if !focused {
        // Never re-centre for an unfocused window: the pointer is another application's then.
        return if applied == Some(CursorMode::Free) {
            CursorPlan::Keep
        } else {
            CursorPlan::Free { recentre: false }
        };
    }
    match requested {
        CursorMode::Grabbed if applied == Some(CursorMode::Grabbed) => CursorPlan::Keep,
        CursorMode::Grabbed => CursorPlan::Grab {
            centre_first: regrab_centre && cfg!(windows),
        },
        CursorMode::Free if applied == Some(CursorMode::Free) && !recentre => CursorPlan::Keep,
        CursorMode::Free => CursorPlan::Free { recentre },
    }
}

/// The grab [`apply_cursor`] asks for when the window system refuses `Locked`: `Confined`, which
/// is what X11 offers (winit 0.30 has no `Locked` there). Not where no program may move the pointer
/// ([`WindowSystem::moves_pointer`]): a confined pointer that cannot be re-centred stops at the
/// window's edge, and on Wayland a compositor that refuses the lock has no confinement either
/// (both are its pointer-constraints protocol).
fn grab_fallback(system: WindowSystem) -> Option<CursorGrabMode> {
    system.moves_pointer().then_some(CursorGrabMode::Confined)
}

/// The locked pointer's position hint, the one way to re-centre the pointer as a screen opens
/// where no program may move it ([`WindowSystem::moves_pointer`]): on Wayland, winit's
/// `set_cursor_position` only sets the hint of a locked pointer (`zwp_locked_pointer_v1`), and
/// the compositor puts the pointer there when the lock ends.
///
/// The protocol makes the hint double-buffered state that takes effect with the window's next
/// commit (a presented frame). KWin keeps it that way, and ends a lock at once when it is
/// destroyed, at the hint last committed: a hint set just before the unlock (LWJGL's
/// warp-then-release order, which the shell used to keep there) arrived too late, and the pointer
/// stayed where the lock had held it, the last spot in the previous screen. (Mutter takes the
/// hint at once, so either order works there.) So the hint is set while the lock is held: as soon
/// as it is taken, and again when its target moves (a resize or a scale change) or winit takes a
/// new lock (it does as the pointer enters the window).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct LockHint {
    due: bool,
}

impl LockHint {
    /// A new lock or a new centre: send the hint with the next frame, where the hint is the
    /// re-centre.
    fn renew(&mut self, system: WindowSystem) {
        self.due |= !system.moves_pointer();
    }

    /// Whether to send the hint now (one is due and the game holds the grab); clears it.
    fn take_due(&mut self, applied: Option<CursorMode>) -> bool {
        let send = self.due && applied == Some(CursorMode::Grabbed);
        self.due &= !send;
        send
    }
}

/// Whether a focus loss has a grab to give back: the game's grab, or the
/// OS-pointer look's confinement (Raw Mouse Input off). Without one, any clip is someone else's.
fn focus_loss_releases(applied: Option<CursorMode>, applied_os_pointer: bool) -> bool {
    applied == Some(CursorMode::Grabbed) || applied_os_pointer
}

/// The window lost focus (the Windows key's Start menu, Alt-Tab, a click on
/// another monitor): give the pointer back at once, as LWJGL 2's `appActivate(false)` does
/// through `updateCursor`/`updateClipping`. Bug report: "pressing the
/// windows key traps your mouse in full screen". Returns whether it released a grab.
///
/// Synchronous, from the focus event: a minimised window may get no frame to do it in. winit
/// 0.30's own release is not enough on Windows: its `refresh_os_cursor` changes the clip only while
/// the window is the active one, which it no longer is, so `set_cursor_grab(None)` from here (or
/// from the 500 ms pause menu, as before this fix) left the one-pixel `Locked` clip in place and
/// the pointer trapped. [`os_cursor::release_clip`] is LWJGL's `resetCursorClipping`.
fn release_grab_on_focus_loss(
    window: &Window,
    applied_cursor: &mut Option<CursorMode>,
    applied_os_pointer: &mut bool,
) -> bool {
    if !focus_loss_releases(*applied_cursor, *applied_os_pointer) {
        return false;
    }
    let _ = window.set_cursor_grab(CursorGrabMode::None);
    if *applied_os_pointer {
        window.set_cursor(winit::window::CursorIcon::Default);
        *applied_os_pointer = false;
    }
    window.set_cursor_visible(true);
    os_cursor::release_clip();
    *applied_cursor = Some(CursorMode::Free);
    true
}

/// A screen rectangle in physical pixels, laid out as Win32's `RECT` (`ClipCursor`,
/// `GetClipCursor`): left and top inside, right and bottom just outside.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct ClipRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl ClipRect {
    /// The one-pixel rectangle at the centre, where winit pins a hidden grabbed pointer
    /// (`refresh_os_cursor`'s `(left + right) / 2`).
    fn centre_pixel(self) -> ClipRect {
        let (x, y) = ((self.left + self.right) / 2, (self.top + self.bottom) / 2);
        ClipRect {
            left: x,
            top: y,
            right: x + 1,
            bottom: y + 1,
        }
    }

    fn contains_rect(self, other: ClipRect) -> bool {
        other.left >= self.left
            && other.top >= self.top
            && other.right <= self.right
            && other.bottom <= self.bottom
    }
}

/// The Win32 calls winit 0.30 does not make: the clip of an inactive window,
/// and reading and re-asserting the clip, the foreground test and minimising
/// without activation.
#[cfg(windows)]
mod os_cursor {
    use std::ffi::c_void;

    pub(super) use super::ClipRect as Rect;

    #[link(name = "user32")]
    extern "system" {
        /// `BOOL ClipCursor(const RECT *lpRect)`.
        fn ClipCursor(rect: *const c_void) -> i32;
        /// `BOOL GetClipCursor(LPRECT lpRect)`.
        fn GetClipCursor(rect: *mut Rect) -> i32;
        /// `HWND GetForegroundWindow()`.
        fn GetForegroundWindow() -> *mut c_void;
        /// `BOOL ShowWindow(HWND hWnd, int nCmdShow)`.
        fn ShowWindow(window: *mut c_void, command: i32) -> i32;
        /// `BOOL GetCursorPos(LPPOINT lpPoint)`.
        fn GetCursorPos(point: *mut Point) -> i32;
        /// `BOOL ScreenToClient(HWND hWnd, LPPOINT lpPoint)`.
        fn ScreenToClient(window: *mut c_void, point: *mut Point) -> i32;
        /// `HDESK OpenInputDesktop(DWORD dwFlags, BOOL fInherit, ACCESS_MASK dwDesiredAccess)`.
        fn OpenInputDesktop(flags: u32, inherit: i32, access: u32) -> *mut c_void;
        /// `HDESK GetThreadDesktop(DWORD dwThreadId)`.
        fn GetThreadDesktop(thread: u32) -> *mut c_void;
        /// `BOOL CloseDesktop(HDESK hDesktop)`.
        fn CloseDesktop(desktop: *mut c_void) -> i32;
        /// `BOOL GetUserObjectInformationW(HANDLE hObj, int nIndex, PVOID pvInfo, DWORD nLength,
        /// LPDWORD lpnLengthNeeded)`.
        fn GetUserObjectInformationW(
            object: *mut c_void,
            index: i32,
            info: *mut c_void,
            length: u32,
            needed: *mut u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        /// `DWORD GetCurrentThreadId()`.
        fn GetCurrentThreadId() -> u32;
    }

    /// `DESKTOP_READOBJECTS`: enough to read a desktop's name.
    const DESKTOP_READOBJECTS: u32 = 0x0001;

    /// `UOI_NAME`.
    const UOI_NAME: i32 = 2;

    /// A desktop's name (`Default`, `Winlogon`...), or `None` when Windows will not say.
    fn desktop_name(desktop: *mut c_void) -> Option<Vec<u16>> {
        let mut name = [0_u16; 256];
        let mut needed = 0_u32;
        // SAFETY: `name` is writable for the byte length passed, and `needed` is writable.
        let read = unsafe {
            GetUserObjectInformationW(
                desktop,
                UOI_NAME,
                name.as_mut_ptr().cast(),
                std::mem::size_of_val(&name) as u32,
                &mut needed,
            )
        } != 0;
        read.then(|| name.iter().copied().take_while(|&unit| unit != 0).collect())
    }

    /// Whether this thread's desktop is the one with the keyboard, the mouse and the screen.
    /// Windows changes the display mode for no other: not for a desktop nobody sees, and not for
    /// the player's own while the lock screen, Ctrl+Alt+Del or an administrator prompt has the
    /// input (`OpenInputDesktop` is refused then). `true` when the names cannot be read.
    pub(super) fn on_input_desktop() -> bool {
        // SAFETY: handle queries only. The input desktop's handle is closed here; the thread's
        // desktop handle belongs to Windows and is not closed.
        unsafe {
            let input = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
            if input.is_null() {
                return false;
            }
            let ours = GetThreadDesktop(GetCurrentThreadId());
            let same = match (desktop_name(input), desktop_name(ours)) {
                (Some(input), Some(ours)) => input == ours,
                _ => true,
            };
            CloseDesktop(input);
            same
        }
    }

    /// Win32's `POINT`.
    #[repr(C)]
    #[derive(Default)]
    struct Point {
        x: i32,
        y: i32,
    }

    /// Where the pointer is, in `window`'s (an `HWND`) client pixels. Reads only; `None` when
    /// Windows will not say (another desktop has the input).
    pub(super) fn pointer_in_client(window: isize) -> Option<(i32, i32)> {
        let mut point = Point::default();
        // SAFETY: `point` is a valid, writable `POINT` for both calls; a stale handle only makes
        // the second fail.
        let read = unsafe {
            GetCursorPos(&mut point) != 0 && ScreenToClient(window as *mut c_void, &mut point) != 0
        };
        read.then_some((point.x, point.y))
    }

    /// `SW_SHOWMINNOACTIVE`: minimised, and no other window is activated by it.
    const SW_SHOWMINNOACTIVE: i32 = 7;

    /// `ClipCursor(NULL)`: the pointer may go anywhere on the desktop again.
    pub(super) fn release_clip() {
        // SAFETY: a null rectangle is the documented "no clip" argument; nothing is read or kept.
        if unsafe { ClipCursor(std::ptr::null()) } == 0 {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "could not release the cursor clip"
            );
        }
    }

    /// Clip the pointer to `rect` (screen pixels). Windows moves a pointer outside it inside.
    pub(super) fn set_clip(rect: Rect) -> bool {
        // SAFETY: `rect` is a valid, initialised `RECT` that outlives the call; Windows copies it.
        unsafe { ClipCursor(std::ptr::from_ref(&rect).cast()) != 0 }
    }

    /// The current clip rectangle (the whole virtual desktop when nothing is clipped).
    pub(super) fn clip() -> Option<Rect> {
        let mut rect = Rect::default();
        // SAFETY: `rect` is a valid, writable `RECT` for the duration of the call.
        (unsafe { GetClipCursor(&mut rect) } != 0).then_some(rect)
    }

    /// Whether `window` (an `HWND`) is the foreground window.
    pub(super) fn is_foreground(window: isize) -> bool {
        // SAFETY: no arguments; the result is only compared.
        unsafe { GetForegroundWindow() as isize == window }
    }

    /// Minimise `window` (an `HWND`) without activating it or any other window (LWJGL 2's
    /// `showWindow(hwnd, SW_SHOWMINNOACTIVE)`).
    pub(super) fn minimise_without_activating(window: isize) {
        // SAFETY: a stale handle only makes the call fail; nothing is read or kept.
        unsafe { ShowWindow(window as *mut c_void, SW_SHOWMINNOACTIVE) };
    }
}

/// The focus test that leaves a clip behind is in winit's Windows backend; the other platforms
/// need nothing beyond `set_cursor_grab(None)`, and the clip guard has nothing to read there.
#[cfg(not(windows))]
mod os_cursor {
    pub(super) use super::ClipRect as Rect;

    pub(super) fn release_clip() {}

    pub(super) fn set_clip(_rect: Rect) -> bool {
        false
    }

    pub(super) fn clip() -> Option<Rect> {
        None
    }

    pub(super) fn is_foreground(_window: isize) -> bool {
        true
    }

    pub(super) fn minimise_without_activating(_window: isize) {}

    pub(super) fn pointer_in_client(_window: isize) -> Option<(i32, i32)> {
        None
    }

    pub(super) fn on_input_desktop() -> bool {
        true
    }
}

/// The window's `HWND`, as an integer.
#[cfg(windows)]
fn window_hwnd(window: &Window) -> Option<isize> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

#[cfg(not(windows))]
fn window_hwnd(_window: &Window) -> Option<isize> {
    None
}

/// Whether the window is the foreground one (LWJGL 2's `getForegroundWindow() == getHwnd()`
/// before it clips). Always true where there is nothing to ask.
fn window_is_foreground(window: &Window) -> bool {
    window_hwnd(window).map_or(!cfg!(windows), os_cursor::is_foreground)
}

/// The client area in screen pixels, `None` while it has no size (minimised).
fn client_rect(window: &Window) -> Option<ClipRect> {
    let origin = window.inner_position().ok()?;
    let size = window.inner_size();
    if size.width == 0 || size.height == 0 {
        return None;
    }
    Some(ClipRect {
        left: origin.x,
        top: origin.y,
        right: origin.x.saturating_add(i32::try_from(size.width).ok()?),
        bottom: origin.y.saturating_add(i32::try_from(size.height).ok()?),
    })
}

/// What the pointer's clip should be this frame ([`guard_clip`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipPlan {
    /// The window is not the active one: the pointer is another application's.
    NotOurs,
    /// No clip of the game's: a free pointer in a window or in borderless fullscreen.
    Free,
    /// The client rectangle: the OS-pointer look (Raw Mouse Input off) in game, and real
    /// (exclusive) fullscreen whatever the pointer does.
    Client,
    /// One pixel inside the client rectangle: the grab with raw input (`Locked`).
    Pixel,
}

/// The clip the game's pointer state needs. `exclusive` is real fullscreen as
/// applied (not its borderless fallback, not suspended by a focus loss).
///
/// java (LWJGL 2.9.4, `WindowsDisplay.updateClipping`): it clips while
/// `(Display.isFullscreen() || Mouse.isGrabbed()) && !isMinimized && isFocused && foreground`,
/// to the client rectangle; a grabbed pointer is also re-centred on every poll.
fn clip_plan(
    focused: bool,
    applied: Option<CursorMode>,
    applied_os_pointer: bool,
    exclusive: bool,
) -> ClipPlan {
    if !focused {
        ClipPlan::NotOurs
    } else if applied_os_pointer {
        ClipPlan::Client
    } else if applied == Some(CursorMode::Grabbed) {
        ClipPlan::Pixel
    } else if exclusive {
        ClipPlan::Client
    } else {
        ClipPlan::Free
    }
}

/// What [`guard_clip`] does about the clip it found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipFix {
    /// It is what the plan needs, or not the game's to change.
    Keep,
    /// Clip to this rectangle: the clip the plan needs is missing, stale or elsewhere.
    Set(ClipRect),
    /// Give back a clip the game set and no longer needs.
    Release,
}

/// Compare the clip found (`current`; the whole virtual desktop when there is
/// none) with what `plan` needs over the client area `client`. `ours` is the clip the guard last
/// saw in place for the game.
///
/// A raw-input grab accepts any one-pixel clip inside the client area, which is what winit's
/// `Locked` sets wherever the pointer was; anything else (no clip, a stale one, a one-pixel clip
/// on another monitor) is replaced by the centre pixel. The OS-pointer look and real fullscreen
/// need exactly the client rectangle: a window that moved or resized (a fullscreen switch) needs
/// the new one.
fn clip_fix(
    plan: ClipPlan,
    current: ClipRect,
    client: ClipRect,
    ours: Option<ClipRect>,
) -> ClipFix {
    match plan {
        ClipPlan::NotOurs => ClipFix::Keep,
        ClipPlan::Free if ours == Some(current) => ClipFix::Release,
        ClipPlan::Free => ClipFix::Keep,
        ClipPlan::Client if current == client => ClipFix::Keep,
        ClipPlan::Client => ClipFix::Set(client),
        ClipPlan::Pixel => {
            let one_pixel = current.right - current.left == 1 && current.bottom - current.top == 1;
            if one_pixel && client.contains_rect(current) {
                ClipFix::Keep
            } else {
                ClipFix::Set(client.centre_pixel())
            }
        }
    }
}

/// How often [`guard_clip`] reads the clip back while the game holds one.
const CLIP_CHECK_INTERVAL: Duration = Duration::from_millis(4);

/// Whether the clip is due a check: the plan changed, it was never checked, or the
/// last check is [`CLIP_CHECK_INTERVAL`] old.
fn clip_check_due(last: Option<Instant>, now: Instant, plan_changed: bool) -> bool {
    plan_changed || last.is_none_or(|at| now.saturating_duration_since(at) >= CLIP_CHECK_INTERVAL)
}

/// Keep the pointer in the window while the game holds it, in every window mode
/// and with Raw Mouse Input on or off, and in real fullscreen also while it is free.
///
/// winit sets the clip only when the game changes its grab (and on the pointer entering or
/// leaving the client area), and only while the window is the active one. Nothing puts a clip
/// back that Windows or another program dropped in between, and the clip of a raw-input grab
/// (`Locked`) is re-taken at wherever the pointer then is, which may be another monitor; the
/// OS-pointer look only warps the pointer back after a frame that saw it move inside the window.
/// So a pointer that got out during a fast flick stayed out, and the next click went to whatever
/// was under it. This reads the clip back every [`CLIP_CHECK_INTERVAL`] and puts the right one
/// back (Windows then moves the pointer inside it), as LWJGL 2's `updateClipping` asserted it.
fn guard_clip(state: &mut Live, input: &mut InputState, focused: bool, now: Instant) {
    let plan = clip_plan(
        focused,
        state.applied_cursor,
        state.applied_os_pointer,
        state.exclusive_active,
    );
    let changed = plan != state.clip_plan;
    state.clip_plan = plan;
    // A free pointer the game never clipped, or an inactive window: one compare per frame.
    if plan == ClipPlan::NotOurs || (plan == ClipPlan::Free && state.clip_ours.is_none()) {
        return;
    }
    if !clip_check_due(state.clip_checked_at, now, changed) {
        return;
    }
    state.clip_checked_at = Some(now);
    if state.window.is_minimized() == Some(true) || !window_is_foreground(&state.window) {
        return;
    }
    let (Some(current), Some(client)) = (os_cursor::clip(), client_rect(&state.window)) else {
        return;
    };
    match clip_fix(plan, current, client, state.clip_ours) {
        ClipFix::Keep => {
            state.clip_ours = (plan != ClipPlan::Free).then_some(current);
        }
        ClipFix::Set(rect) => {
            if !os_cursor::set_clip(rect) {
                // Once per plan: a refusal would otherwise be logged 250 times a second.
                if changed {
                    tracing::warn!(
                        error = %std::io::Error::last_os_error(),
                        "could not clip the cursor to the window"
                    );
                }
                return;
            }
            // In place at the last check and gone now: something else dropped it. Logged at the
            // 1st, 2nd, 4th, 8th... repair, so a program that keeps dropping it cannot flood the log.
            if !changed && state.clip_ours.is_some() {
                state.clip_repairs = state.clip_repairs.saturating_add(1);
                if state.clip_repairs.is_power_of_two() {
                    tracing::info!(
                        ?plan,
                        ?current,
                        ?rect,
                        repairs = state.clip_repairs,
                        "cursor clip was lost; put back"
                    );
                }
            }
            state.clip_ours = Some(rect);
            // The look measures motion from the last warp: start again from the centre, not
            // from wherever the clip put a pointer that had got out.
            if plan == ClipPlan::Client && state.applied_os_pointer {
                recentre_pointer(&mut state.window, input);
            }
        }
        ClipFix::Release => {
            os_cursor::release_clip();
            state.clip_ours = None;
        }
    }
}

/// Move the OS pointer to vanilla's release point. `inner_size` is physical pixels, as
/// `Display.getWidth/getHeight` are. Where the window system says where the pointer is
/// (Windows), the warp is then checked ([`confirm_warp`]).
fn warp_to_release_point(window: &Arc<Window>) {
    let centre = cursor_centre(window.inner_size());
    if let Err(e) = window.set_cursor_position(centre) {
        // Winit cannot move the pointer on several backends. Releasing/showing the cursor must
        // still succeed there.
        tracing::warn!(error = %e, "cursor re-centre unavailable while ungrabbing");
        return;
    }
    confirm_warp(&mut Arc::clone(window), centre);
}

/// Read the pointer back right after a warp to `to`, and if it is not there, warp again: one
/// pixel aside, then to `to`, as SDL's `WIN_SetCursorPos` does because Windows can ignore a
/// `SetCursorPos` that still reports success. One read where the warp worked; nothing where the
/// window system does not say where the pointer is.
fn confirm_warp(window: &mut impl PointerWindow, to: PhysicalPosition<i32>) {
    let target = (f64::from(to.x), f64::from(to.y));
    if window.pointer().is_none_or(|at| at == target) {
        return;
    }
    window.warp(PhysicalPosition::new(to.x.saturating_add(1), to.y));
    window.warp(to);
    if let Some(at) = window.pointer().filter(|&at| at != target) {
        tracing::debug!(?to, ?at, "the pointer did not reach the release point");
    }
}

/// The frame after a re-centred release, right after the event pump: where the pointer is, if
/// it is in the window, replaces the last `CursorMoved`. Once per release, only while the
/// window has focus and the pointer is still free.
fn settle_release_pointer(state: &mut Live, input: &mut InputState, focused: bool) {
    if !std::mem::take(&mut state.release_settle)
        || !focused
        || state.applied_cursor != Some(CursorMode::Free)
    {
        return;
    }
    let size = state.window.inner_size();
    settle_release(&state.window, input, size);
}

/// A move event from before the release warp can reach the window after it: Windows 10 and
/// later do not always post one for `SetCursorPos`, so nothing comes after it to correct it, and
/// the screen's cursor would wait where the pointer no longer is until the hand moves. The
/// pointer's position (`GetCursorPos`) is the one to use. Nothing where the window system does
/// not say, or for a pointer outside the window's `size`, which no move event would report.
fn settle_release(window: &impl PointerWindow, input: &mut InputState, size: PhysicalSize<u32>) {
    let Some((x, y)) = window.pointer() else {
        return;
    };
    if (0.0..f64::from(size.width)).contains(&x) && (0.0..f64::from(size.height)).contains(&y) {
        input.on_cursor_moved(x, y);
    }
}

/// The physical-pixel target of vanilla's
/// `Mouse.setCursorPosition(Display.getWidth() / 2, Display.getHeight() / 2)`, in winit's
/// top-left frame. It is [`cursor_release_point`](crate::input::cursor_release_point), the same
/// point `InputState` gives the GUI cursor, so the GUI and the OS pointer agree.
///
/// This is deliberately a pure helper: opening a real winit window is not viable in unit tests,
/// while the dimensions and Java's truncation rule are the part of the contract we need to pin.
fn cursor_centre(size: PhysicalSize<u32>) -> PhysicalPosition<i32> {
    let (x, y) = crate::input::cursor_release_point(size.width, size.height);
    // Both coordinates are at most u32::MAX / 2, so they fit an i32.
    PhysicalPosition::new(x as i32, y as i32)
}

/// Whether [`apply_fullscreen`] needs to call `Window::set_fullscreen`, and with what, given the
/// state it last applied and what the app is asking for this frame.
///
/// Split out as a pure function so the dedupe logic — the part a test can prove without opening
/// a real window — has one: `apply_fullscreen` itself needs a live [`Window`] and so cannot be
/// unit tested here.
fn fullscreen_reconciliation(applied: Option<bool>, wants: Option<bool>) -> Option<bool> {
    let want = wants?;
    if applied == Some(want) {
        return None;
    }
    Some(want)
}

/// Reconcile the OS window's fullscreen state with [`ShellApp::wants_fullscreen`].
///
/// java: this is the other half of `Minecraft.toggleFullscreen` (`:1643`) — `mc-client`'s
/// `toggle_fullscreen` only flips and saves the setting; this is what actually reaches the
/// window, every frame, regardless of what triggered the change.
fn apply_fullscreen(state: &mut Live, wants: Option<bool>, exclusive: bool) {
    let Some(kind) = fullscreen_change(
        state.applied_fullscreen,
        state.applied_exclusive,
        wants,
        exclusive,
    ) else {
        state.display_mode_wait_logged = false;
        return;
    };
    // Into or out of real fullscreen is a display-mode change. Windows refuses those to a desktop
    // without the input (the lock screen, Ctrl+Alt+Del or an administrator prompt is up, or nobody
    // sees this desktop), and winit panics on the refusal. The change waits for the input instead:
    // the next frames try again, as LWJGL 2's `appActivate` sets the mode again on reactivation.
    if switches_display_mode(state.exclusive_active, kind) && !os_cursor::on_input_desktop() {
        if !std::mem::replace(&mut state.display_mode_wait_logged, true) {
            tracing::info!(
                ?kind,
                "the display mode changes when this desktop has the input"
            );
        }
        if kind == FullscreenKind::Exclusive {
            // Borderless until then: fullscreen without a display-mode change. The next frames
            // still ask for real fullscreen, as `applied_exclusive` says borderless.
            state
                .window
                .set_fullscreen(Some(Fullscreen::Borderless(None)));
            state.applied_fullscreen = Some(true);
            state.applied_exclusive = false;
        }
        return;
    }
    state.display_mode_wait_logged = false;
    // Borderless is mc-rs's F11 and the default: no mode switch, instant alt-tab, and the
    // Independent Flip fast path where the API gets it (DirectX 12; Vulkan on NVIDIA only with
    // the driver's DXGI-layered present method: `context::API_RECOMMENDATIONS`). Exclusive is the
    // opt-in LWJGL 2 behaviour (Borderless Fullscreen off): `Display.setFullscreen`
    // switches the display mode with `ChangeDisplaySettings(CDS_FULLSCREEN)`.
    let fullscreen = match kind {
        FullscreenKind::Windowed => None,
        FullscreenKind::Borderless => Some(Fullscreen::Borderless(None)),
        FullscreenKind::Exclusive => match exclusive_video_mode(&state.window) {
            Some(mode) => Some(Fullscreen::Exclusive(mode)),
            None => {
                tracing::warn!("no video mode for exclusive fullscreen; using borderless");
                Some(Fullscreen::Borderless(None))
            }
        },
    };
    let exclusive_now = matches!(fullscreen, Some(Fullscreen::Exclusive(_)));
    if state.exclusive_active || exclusive_now {
        // winit asserts that `ChangeDisplaySettingsExW` succeeded. A refusal is not the game's
        // crash: vanilla 1.8.9's `Minecraft.toggleFullscreen` logs a failed
        // `Display.setFullscreen` ("Couldn't toggle fullscreen") and goes on.
        let window = &state.window;
        if let Err(payload) = mc_core::panic_scope::contain(|| window.set_fullscreen(fullscreen)) {
            let reason = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or_default();
            tracing::warn!(?kind, reason, "the display mode could not be changed");
            settle_refused_fullscreen(window, kind, exclusive_now);
            state.exclusive_active = false;
            state.applied_fullscreen = Some(kind != FullscreenKind::Windowed);
            state.applied_exclusive =
                exclusive_settled_after_refusal(exclusive, os_cursor::on_input_desktop());
            return;
        }
    } else {
        state.window.set_fullscreen(fullscreen);
    }
    state.exclusive_active = exclusive_now;
    state.applied_fullscreen = Some(kind != FullscreenKind::Windowed);
    state.applied_exclusive = exclusive;
}

/// Whether [`apply_fullscreen`]'s `kind` goes into or out of real fullscreen from the state it
/// last set (`exclusive_active`): a display-mode change, which needs this desktop to have the
/// input (`os_cursor::on_input_desktop`).
fn switches_display_mode(exclusive_active: bool, kind: FullscreenKind) -> bool {
    exclusive_active != (kind == FullscreenKind::Exclusive)
}

/// After winit refused a display-mode change ([`apply_fullscreen`]), make the window what was
/// asked for, without real fullscreen: borderless, or windowed for
/// [`FullscreenKind::Windowed`]. `entering`: the refused change was into real fullscreen.
///
/// winit (0.30) records the new fullscreen state before it changes the display mode, and its
/// assert comes before it restyles or moves the window: after a refusal the window and the
/// display mode are as they were, while winit counts the window as changed. Into real
/// fullscreen, winit counts it as exclusive, so going back out restores the display mode first
/// (nothing to restore; refused again only when the input is gone). Otherwise winit has to be
/// made to restyle the window: through the other non-exclusive state and back, two changes
/// that touch no display mode and so cannot be refused. A refused exit leaves the display mode
/// that real fullscreen set (the monitor's own size and refresh rate) until the game exits,
/// when Windows restores it, or until the next real fullscreen.
fn settle_refused_fullscreen(window: &Window, kind: FullscreenKind, entering: bool) {
    let target = (kind != FullscreenKind::Windowed).then_some(Fullscreen::Borderless(None));
    if entering {
        let back_out = target.clone();
        if mc_core::panic_scope::contain(|| window.set_fullscreen(back_out)).is_ok() {
            return;
        }
    }
    let other = match target {
        Some(_) => None,
        None => Some(Fullscreen::Borderless(None)),
    };
    let _ = mc_core::panic_scope::contain(|| {
        window.set_fullscreen(other);
        window.set_fullscreen(target);
    });
}

/// What [`apply_fullscreen`] records as applied for real fullscreen (`applied_exclusive`) after
/// a refusal. Refused while this desktop has no input (it went away after the check): not
/// applied, so the next frames ask again and wait for the input. Refused with the input here:
/// applied as asked, so it is not retried every frame; the window stays borderless until F11
/// or the Borderless Fullscreen setting asks again.
fn exclusive_settled_after_refusal(exclusive: bool, has_input: bool) -> bool {
    exclusive && has_input
}

/// Whether the frame's [`apply_fullscreen`] asks for real fullscreen: what the app asks for,
/// unless a focus loss suspended it ([`suspend_exclusive_fullscreen`]).
fn exclusive_wanted(requested: bool, suspended: bool) -> bool {
    requested && !suspended
}

/// `wanted` ([`exclusive_wanted`]) where the window system has real fullscreen. Wayland has
/// none ([`WindowSystem::has_exclusive_fullscreen`]): winit would ignore the request and leave
/// the window windowed, and the focus-loss suspension would minimise it. Fullscreen is
/// borderless there instead, and the log says why once.
fn exclusive_available(state: &mut Live, wanted: bool) -> bool {
    if !wanted || state.window_system.has_exclusive_fullscreen() {
        return wanted;
    }
    if !std::mem::replace(&mut state.exclusive_refusal_logged, true) {
        tracing::info!("Wayland has no exclusive fullscreen: fullscreen is borderless");
    }
    false
}

/// Real (exclusive) fullscreen gives the desktop back when the window loses focus (Alt+Tab, the
/// Windows key, a click on another monitor).
///
/// java (LWJGL 2.9.4, `WindowsDisplay.appActivate(false)` while `Display.isFullscreen()`):
/// `showWindow(hwnd, SW_SHOWMINNOACTIVE)` and `resetDisplayMode()`. winit leaves an exclusive
/// window in its video mode and topmost when it loses focus, so after Alt+Tab the game still
/// covered the window Alt+Tab had switched to. This switches to borderless (winit restores the
/// desktop's own display mode and drops the topmost style) and minimises without activating
/// anything; [`resume_exclusive_fullscreen`] and the next frame's [`apply_fullscreen`] bring it
/// back. Does nothing outside real fullscreen. Returns whether it suspended.
fn suspend_exclusive_fullscreen(state: &mut Live, wants: Option<bool>) -> bool {
    if !state.exclusive_active {
        return false;
    }
    state.exclusive_suspended = true;
    // The window is in real fullscreen, so the app wants fullscreen unless it says otherwise.
    apply_fullscreen(state, Some(wants.unwrap_or(true)), false);
    match window_hwnd(&state.window) {
        Some(hwnd) => os_cursor::minimise_without_activating(hwnd),
        None => state.window.set_minimized(true),
    }
    true
}

/// The window has focus again after [`suspend_exclusive_fullscreen`]: let the next frame's
/// [`apply_fullscreen`] switch back to real fullscreen, from a restored window (LWJGL 2's
/// `appActivate(true)`: `restoreDisplayMode()`, `showWindow(hwnd, SW_RESTORE)`).
fn resume_exclusive_fullscreen(state: &mut Live) {
    if !std::mem::take(&mut state.exclusive_suspended) {
        return;
    }
    if state.window.is_minimized() == Some(true) {
        state.window.set_minimized(false);
    }
}

/// What [`apply_fullscreen`] hands `Window::set_fullscreen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FullscreenKind {
    Windowed,
    Borderless,
    Exclusive,
}

/// The fullscreen change [`apply_fullscreen`] must make, if any: [`fullscreen_reconciliation`]'s
/// dedupe, plus a re-apply when the window is already fullscreen and the requested kind
/// ([`ShellApp::wants_exclusive_fullscreen`]) changed. Pure, for the same reason.
fn fullscreen_change(
    applied: Option<bool>,
    applied_exclusive: bool,
    wants: Option<bool>,
    exclusive: bool,
) -> Option<FullscreenKind> {
    let want = match fullscreen_reconciliation(applied, wants) {
        Some(want) => want,
        None if wants == Some(true) && applied_exclusive != exclusive => true,
        None => return None,
    };
    Some(match (want, exclusive) {
        (false, _) => FullscreenKind::Windowed,
        (true, false) => FullscreenKind::Borderless,
        (true, true) => FullscreenKind::Exclusive,
    })
}

/// The window's monitor's video mode for exclusive fullscreen: see [`pick_video_mode`].
fn exclusive_video_mode(window: &Window) -> Option<winit::monitor::VideoModeHandle> {
    let monitor = window.current_monitor()?;
    let modes: Vec<winit::monitor::VideoModeHandle> = monitor.video_modes().collect();
    let keys: Vec<(PhysicalSize<u32>, u16, u32)> = modes
        .iter()
        .map(|mode| {
            (
                mode.size(),
                mode.bit_depth(),
                mode.refresh_rate_millihertz(),
            )
        })
        .collect();
    let index = pick_video_mode(&keys, monitor.size(), monitor.refresh_rate_millihertz())?;
    modes.into_iter().nth(index)
}

/// Index of the exclusive video mode among `(size, bit depth, refresh mHz)` entries: the
/// monitor's own resolution (no rescale, as LWJGL's desktop mode), at its current refresh
/// rate if offered (a 360 Hz display stays at 360 Hz), else the highest refresh, then the
/// highest bit depth. `None` when no mode has the monitor's size.
fn pick_video_mode(
    modes: &[(PhysicalSize<u32>, u16, u32)],
    size: PhysicalSize<u32>,
    current_refresh_millihertz: Option<u32>,
) -> Option<usize> {
    modes
        .iter()
        .enumerate()
        .filter(|(_, (mode_size, _, _))| *mode_size == size)
        .max_by_key(|(_, (_, depth, refresh))| {
            (
                current_refresh_millihertz == Some(*refresh),
                *refresh,
                *depth,
            )
        })
        .map(|(index, _)| index)
}

/// Raw Mouse Input off: LWJGL 2's grabbed mouse on Windows. While the game holds
/// the grab and [`InputState::os_pointer_look`] is on, the pointer is confined to the client
/// rectangle and hidden by a blank icon, so it can move and report `CursorMoved`; the poll at
/// the top of every frame ([`poll_pointer_look`]) warps it back to the centre once it moved.
/// This takes and leaves the mode. With raw input on, or where the window system cannot move
/// the pointer (Wayland), it is one `bool` test per frame.
///
/// winit clips a grabbed pointer to a single pixel whenever it is hidden (`Locked` always;
/// `Confined` with `set_cursor_visible(false)` too: winit-0.30.13 `refresh_os_cursor`), which
/// is why this cannot simply ask for `Confined`.
fn apply_pointer_look(state: &mut Live, input: &mut InputState, focused: bool) {
    if !input.os_pointer_look() && !state.applied_os_pointer {
        return;
    }
    let want = input.os_pointer_look() && state.applied_cursor == Some(CursorMode::Grabbed);
    if want != state.applied_os_pointer {
        state.applied_os_pointer = want;
        if want {
            if let Err(e) = state.window.set_cursor_grab(CursorGrabMode::Confined) {
                tracing::warn!(error = %e, "pointer confinement unavailable");
            }
            match &state.blank_cursor {
                Some(blank) => state.window.set_cursor(blank.clone()),
                // Look still works; the arrow just stays visible.
                None => tracing::warn!("no blank cursor; the pointer stays visible in game"),
            }
            state.window.set_cursor_visible(true);
            recentre_pointer(&mut state.window, input);
        } else {
            state.window.set_cursor(winit::window::CursorIcon::Default);
            if state.applied_cursor == Some(CursorMode::Grabbed) {
                // Back to raw input while still in game: redo the ordinary grab.
                state.applied_cursor = None;
                apply_cursor(state, input, focused);
            }
        }
    }
}

/// Raw Mouse Input off, at the top of every frame, right after the event pump: LWJGL 2's
/// `WindowsMouse.poll`, which `Display.update` runs just after pumping the window's messages.
/// The pointer's motion since the last poll joins the look delta, and a pointer that moved goes
/// back to the centre now, before the ticks and the frame's look ([`poll_pointer`]).
///
/// The warp used to follow the frame's look read instead, after the ticks and the client's
/// frame. A warp throws away whatever the pointer did since the last position the game read,
/// so every frame lost the motion made while the CPU worked on it: a share that grows as the
/// frame rate drops, which is how the look got slower at low frame rates. As LWJGL 2's, the
/// warp is skipped while another window is in front (`centerCursor`'s foreground test).
fn poll_pointer_look(state: &mut Live, input: &mut InputState) {
    if !state.applied_os_pointer || !window_is_foreground(&state.window) {
        return;
    }
    poll_pointer(&mut state.window, input);
}

/// What the OS-pointer look needs from a window, so the poll and the warp run the same code on
/// the live window and on the tests' pointer doubles.
trait PointerWindow {
    /// Where the look warps the pointer, in physical client pixels ([`look_centre`]).
    fn look_centre(&self) -> PhysicalPosition<i32>;
    /// Where the pointer is now, in physical client pixels, if the window system says.
    fn pointer(&self) -> Option<(f64, f64)>;
    /// Move the pointer to `to`; `false` if the window system refused.
    fn warp(&mut self, to: PhysicalPosition<i32>) -> bool;
}

/// The live window, as `Live` holds it.
impl PointerWindow for Arc<Window> {
    fn look_centre(&self) -> PhysicalPosition<i32> {
        client_rect(self).map_or_else(
            || {
                let size = self.inner_size();
                PhysicalPosition::new((size.width / 2) as i32, (size.height / 2) as i32)
            },
            look_centre,
        )
    }

    /// Windows' `GetCursorPos`; nothing elsewhere, where the look reads `CursorMoved` alone.
    fn pointer(&self) -> Option<(f64, f64)> {
        let (x, y) = os_cursor::pointer_in_client(window_hwnd(self)?)?;
        Some((f64::from(x), f64::from(y)))
    }

    fn warp(&mut self, to: PhysicalPosition<i32>) -> bool {
        match self.set_cursor_position(to) {
            Ok(()) => true,
            Err(e) => {
                tracing::debug!(error = %e, "pointer re-centre unavailable");
                false
            }
        }
    }
}

/// The poll itself ([`InputState::poll_pointer`]) and, when the pointer moved since the last
/// one, the warp back to the centre.
fn poll_pointer(window: &mut impl PointerWindow, input: &mut InputState) {
    if input.poll_pointer(window.pointer()) {
        recentre_pointer(window, input);
    }
}

/// Warp the pointer to the window centre and measure the next OS-pointer delta from there
/// (LWJGL's `WindowsDisplay.centerCursor`).
fn recentre_pointer(window: &mut impl PointerWindow, input: &mut InputState) {
    let centre = window.look_centre();
    if window.warp(centre) {
        input.pointer_recentred(f64::from(centre.x), f64::from(centre.y));
    } else {
        // The pointer stayed put: measure from its last known position.
        let (x, y) = input.cursor();
        input.pointer_recentred(x, y);
    }
}

/// The OS-pointer look's centre for a client rectangle on screen, in client pixels, as LWJGL
/// 2's `WindowsDisplay.centerCursor` computes it: `((left + right) / 2, (top + bottom) / 2)` on
/// screen, Java's truncating division. For a window at the desktop's origin that is
/// `(width / 2, height / 2)`, one row below the release point ([`cursor_centre`]) when the
/// height is even.
fn look_centre(rect: ClipRect) -> PhysicalPosition<i32> {
    let middle = |low: i32, high: i32| (i64::from(low) + i64::from(high)) / 2 - i64::from(low);
    PhysicalPosition::new(
        i32::try_from(middle(rect.left, rect.right)).unwrap_or(0),
        i32::try_from(middle(rect.top, rect.bottom)).unwrap_or(0),
    )
}

/// Whether [`apply_present`] needs to reconfigure, and for what. The same dedupe as
/// [`fullscreen_reconciliation`], kept pure for the same reason.
fn present_reconciliation(
    applied: Option<PresentRequest>,
    wants: Option<PresentRequest>,
) -> Option<PresentRequest> {
    let want = wants?;
    if applied == Some(want) {
        return None;
    }
    Some(want)
}

/// Apply a changed [`ShellApp::wants_present`] request (C1-10), already deduplicated by
/// [`present_reconciliation`]. Returns the newly configured mode, for
/// [`RunSummary::present_mode`], or `None` when the present thread did not give its image back
/// in time (try again next frame; see [`apply_present_request`]).
fn apply_present(
    state: &mut Live,
    thread: Option<&mut PresentThread>,
    want: PresentRequest,
) -> Option<wgpu::PresentMode> {
    let mode = apply_present_request(&mut state.gpu, thread, want)?;
    tracing::info!(
        vsync = want.vsync,
        preference = want.preference.as_str(),
        frame_latency = state.gpu.frame_latency(),
        present_mode = ?mode,
        "present options applied",
    );
    state.applied_present = Some(want);
    Some(mode)
}

/// The swap-chain half of a present request at its configure point:
/// `None` when the present thread did not give its image back in time, else the mode now
/// configured. As for a resize ([`resize_swap_chain`]), the thread's image is taken back only
/// when the request configures the swap chain (another mode or latency) or an image is already
/// lost: the VSync button with an explicit `presentMode` changes the request but not the mode,
/// and dropped an image each time.
fn apply_present_request(
    gpu: &mut Gpu,
    mut thread: Option<&mut PresentThread>,
    want: PresentRequest,
) -> Option<wgpu::PresentMode> {
    let configures = gpu.present_options_configure(want.preference, want.vsync, want.frame_latency);
    if !take_back_image(thread.as_deref_mut(), configures) {
        return None;
    }
    let mode = want.apply(gpu);
    settle_lost_image(gpu, thread, configures);
    Some(mode)
}

/// The swap-chain half of a pending resize (PRESENT-9): `None` when
/// the present thread did not give its image back in time (keep the size for the next frame),
/// else whether the GPU rebuilt its attachments ([`Gpu::resize`]).
///
/// The thread's image is taken back only when this size configures the swap chain (a new size
/// with an area) or an image is already lost. An image dropped without a present is not given
/// back to a Vulkan swap chain (wgpu's discard does nothing there) until the next configure, and
/// a repeated size (Windows sends one on a restore and on frame changes) or a minimised window's
/// 0×0 configures nothing: each dropped one, and from the second on no frame reached the screen.
fn resize_swap_chain(
    gpu: &mut Gpu,
    mut thread: Option<&mut PresentThread>,
    width: u32,
    height: u32,
) -> Option<bool> {
    let configures = gpu.resize_configures(width, height);
    if !take_back_image(thread.as_deref_mut(), configures) {
        return None;
    }
    let rebuilt = gpu.resize(width, height);
    settle_lost_image(gpu, thread, configures);
    Some(rebuilt)
}

/// Before a configure point: take back the present thread's image
/// ([`PresentThread::quiesce`]) when the swap chain is about to be configured (`configures`) or
/// an image is already lost ([`PresentThread::lost_image`]). `false` when the thread did not
/// answer in time. Nothing to take back without a thread (serial presenting, headless).
fn take_back_image(thread: Option<&mut PresentThread>, configures: bool) -> bool {
    match thread {
        Some(thread) if configures || thread.lost_image => thread.quiesce(),
        _ => true,
    }
}

/// After a configure point, once no image is held: the swap chain was
/// configured (`configured`) and has every image again; or an image the present thread dropped
/// since is still lost, and a configure now gives it back. Not while minimised (a zero-area
/// surface cannot be configured): the configure point of the restore does it then.
fn settle_lost_image(gpu: &mut Gpu, thread: Option<&mut PresentThread>, configured: bool) {
    if let Some(thread) = thread {
        if configured || (thread.lost_image && gpu.rebuild_swap_chain()) {
            thread.lost_image = false;
        }
    }
}

/// Set to anything but empty or `0` to present from a dedicated thread (#14 step 1a, opt-in).
///
/// The main thread keeps everything it did before — ticks, `ShellApp::frame`, recording **and
/// `queue.submit`** — so every `queue.write_*` of a frame is flushed by that frame's own submit
/// on this thread before the next frame writes anything (the write-leak hazard that blocks a
/// submit thread until the upload ring exists). Only `present` and the *next* frame's
/// `get_current_texture` (the vblank / frame-latency wait) move to the thread, overlapping the
/// next iteration's ticks and frame build. No frame of latency is added: the image is still
/// taken right before recording, after input was sampled, as `Gpu::acquire` did.
pub const PIPELINED_PRESENT_ENV: &str = "MC_PIPELINED_PRESENT";

fn pipelined_present_requested() -> bool {
    std::env::var_os(PIPELINED_PRESENT_ENV).is_some_and(|value| !value.is_empty() && value != "0")
}

/// Set to anything but empty or `0` to also finish and submit each frame on the present thread
/// (#14 step 1b, opt-in; starts the present thread of [`PIPELINED_PRESENT_ENV`] too).
///
/// The main thread records the frame exactly as before and leaves it pending
/// ([`PhaseList::render_deferred`]); the present thread runs its `finish()` (wgpu's encoding of
/// every recorded pass) and `submit`, then presents, overlapping the next iteration's ticks and
/// frame build. Every main-thread queue call is ordered after that submit by
/// [`crate::frame_pipe::GatedQueue`], so writes and frames reach the GPU in the serial loop's
/// order; see [`crate::frame_pipe`].
pub const PIPELINED_SUBMIT_ENV: &str = "MC_PIPELINED_SUBMIT";

fn pipelined_submit_requested() -> bool {
    std::env::var_os(PIPELINED_SUBMIT_ENV).is_some_and(|value| !value.is_empty() && value != "0")
}

/// Set to `0` to turn off step 1b's iteration pacing ([`PresentThread::pace`]), for A/B runs.
pub const PIPELINED_PACE_ENV: &str = "MC_PIPELINED_PACE";

fn pipelined_pace_requested() -> bool {
    std::env::var_os(PIPELINED_PACE_ENV).is_none_or(|value| value != "0")
}

/// Set to `0` to record each pipelined frame straight into its swap-chain
/// image again. Read once.
///
/// With [`PIPELINED_SUBMIT_ENV`] on, the main thread needed the next swap-chain image before it
/// could record a single pass, and that image comes from the present thread only after it has
/// finished, submitted and presented the previous frame and acquired the next image. So the two
/// threads took turns: the present thread's work, then the main thread's recording, then the
/// present thread again. Now the frame is recorded into [`DecoupleTarget`] (the frame's size and
/// format) before the main thread waits for the image, and the image only receives one copy of
/// it, appended to the same command encoder. Recording overlaps the present thread's work on the
/// previous frame. Every pass writes the same bytes into the same format, and the copy is exact,
/// so the image is byte-for-byte what it was. While the GPU sets the frame rate, frames are
/// recorded straight into their image instead ([`GPU_BOUND_IMAGE_PATH_ENV`]).
pub const W18_OB_DECOUPLE_ENV: &str = "MC_W18_OB_DECOUPLE";

/// Whether pipelined frames are recorded before their image exists: the
/// pipelined submit is on and [`W18_OB_DECOUPLE_ENV`] is not `0`. [`Gpu::for_window_with`] asks
/// the swap chain for `COPY_DST` only when this holds, so with the switch off (or without the
/// pipelined submit) the surface is configured exactly as before.
pub(crate) fn decouple_requested() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        pipelined_submit_requested()
            && std::env::var_os(W18_OB_DECOUPLE_ENV).is_none_or(|value| value != "0")
    })
}

/// Set to `0` to have every frame drawn from the window's
/// `RedrawRequested` event again. Read once.
///
/// The loop asked for each frame with `Window::request_redraw` from `about_to_wait`, and the
/// operating system then had to synthesise a paint message, which the event loop fetched and
/// dispatched to the window as `RedrawRequested`: a round trip through the window system per
/// frame, on the main thread, between two frames. Now, while frames are being presented, the next
/// one is drawn straight from `about_to_wait`. That is the same point in the loop (after every
/// pending window event has been delivered, and the paint message has the lowest priority, so it
/// came after them too). The first frame, and every frame after one that presented nothing (a
/// minimised or occluded window), still go through `request_redraw`, and a paint the system
/// sends on its own (an exposed or resized window) still draws.
pub const W18_OB_DIRECT_DRAW_ENV: &str = "MC_W18_OB_DIRECT_DRAW";

/// Whether [`W18_OB_DIRECT_DRAW_ENV`] leaves frames drawn from
/// `about_to_wait` (it is not `0`). Read once.
fn direct_draw_requested() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os(W18_OB_DIRECT_DRAW_ENV).is_none_or(|value| value != "0"))
}

/// Set to `0` to read a frame's input before the wait for its image, not after, while the GPU sets
/// the frame rate ([`PresentThread::wait_for_input_time`]). Read once.
pub const LATE_INPUT_ENV: &str = "MC_LATE_INPUT";

fn late_input_requested() -> bool {
    std::env::var_os(LATE_INPUT_ENV).is_none_or(|value| value != "0")
}

/// Set to `0` to have the main thread wait for each pipelined frame's
/// swap-chain image again. Read once.
///
/// With [`W18_OB_DECOUPLE_ENV`] a frame is recorded before its image exists, but the main thread
/// still waited for that image before handing the frame off, and the present thread hands an
/// image over only after it has finished, submitted and presented the previous frame and
/// acquired the next image. So the threads still took turns once per frame: the present
/// thread's work, a wake-up of each thread and the main thread's copy step, in a row. Now the
/// main thread hands the frame off as soon as it is recorded. The present thread keeps the image
/// it acquires after each present, appends the copy of the frame into it (the same exact copy)
/// and presents it. A frame may wait behind the one being presented only while the present
/// thread is expected to be free within [`PresentThread::PACE_LIMIT`] (never with vsync or a
/// GPU-bound frame, whose waits are longer); the pacing steers that wait to the few microseconds
/// it steered the image wait to. Frames that cannot be handed off (the first one, any after an
/// unavailable or outdated image, a resize) take the image path as before.
pub const W19_O1_HANDOFF_ENV: &str = "MC_W19_O1_HANDOFF";

/// Whether pipelined frames are handed off before their image: the decoupled
/// recording is on ([`decouple_requested`]) and [`W19_O1_HANDOFF_ENV`] is not `0`. Read once.
fn handoff_requested() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        decouple_requested()
            && std::env::var_os(W19_O1_HANDOFF_ENV).is_none_or(|value| value != "0")
    })
}

/// Set to `0` so a handed-off frame never waits behind the one being presented
/// (the main thread then waits for that one to be done, as it waited for its image). A
/// measurement aid for [`W19_O1_HANDOFF_ENV`]. Read once.
pub const W19_O1_HANDOFF_QUEUE_ENV: &str = "MC_W19_O1_HANDOFF_QUEUE";

fn handoff_queue_requested() -> bool {
    std::env::var_os(W19_O1_HANDOFF_QUEUE_ENV).is_none_or(|value| value != "0")
}

/// Set to `0` to keep recording pipelined frames into [`DecoupleTarget`] while the GPU sets the
/// frame rate, as before. Read once.
///
/// The decoupled recording ([`W18_OB_DECOUPLE_ENV`]) lets the main thread record a frame while
/// the present thread still works on the one before, which is what counts while the CPU sets the
/// frame rate. While the GPU does, the main thread waits for the GPU either way, and the copy of
/// each recorded frame into its swap-chain image is GPU work of its own (a read and a write of
/// the whole frame), which a slow GPU pays for in frame time. So while the present thread spends
/// most of each frame blocked in the swap chain's present and acquire calls ([`GpuBoundGate`])
/// and the swap chain does not wait for the refresh (whose waits look the same), frames are
/// recorded straight into their swap-chain image (the image path), without the copy. The image
/// holds the same bytes either way.
pub const GPU_BOUND_IMAGE_PATH_ENV: &str = "MC_W14_SPIN_GPU_BOUND";

/// Whether a GPU-bound present thread may switch pipelined frames to the image path: the
/// decoupled recording is on ([`decouple_requested`]) and [`GPU_BOUND_IMAGE_PATH_ENV`] is not
/// `0`. Read once.
fn gpu_bound_image_path_requested() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        decouple_requested()
            && std::env::var_os(GPU_BOUND_IMAGE_PATH_ENV).is_none_or(|value| value != "0")
    })
}

/// Whether `mode` waits for the display's refresh: the present thread's waits then say nothing
/// about the GPU.
fn present_mode_waits_for_refresh(mode: wgpu::PresentMode) -> bool {
    matches!(
        mode,
        wgpu::PresentMode::Fifo | wgpu::PresentMode::FifoRelaxed | wgpu::PresentMode::AutoVsync
    )
}

/// Whether the GPU sets the frame rate ([`GPU_BOUND_IMAGE_PATH_ENV`]), judged from the time the
/// present thread spends blocked in the swap chain's present and acquire calls per presented
/// frame, as a running mean ([`PresentThread::fold`]). It turns on once that mean has stayed
/// above [`Self::ENTER`] for [`Self::FRAMES`] frames in a row, and off once it has stayed below
/// [`Self::LEAVE`] as long, so a load near either line does not switch paths back and forth.
#[derive(Debug, Default)]
struct GpuBoundGate {
    /// The running mean, in seconds.
    mean: Option<f64>,
    /// Frames in a row past the line that would switch the state.
    run: u32,
    on: bool,
    /// Switches so far.
    switches: u32,
}

impl GpuBoundGate {
    /// Twice [`PresentThread::PACE_LIMIT`]. While the GPU keeps up, a present and an acquire
    /// take tens of microseconds.
    const ENTER: f64 = 1.0e-3;
    /// [`PresentThread::PACE_LIMIT`].
    const LEAVE: f64 = 0.5e-3;
    const FRAMES: u32 = 60;
    /// Switches that are logged; later ones are only counted.
    const LOGGED: u32 = 16;

    /// Fold in one presented frame's blocked time. Returns the new state when it changes.
    fn observe(&mut self, blocked: Duration) -> Option<bool> {
        PresentThread::fold(&mut self.mean, blocked);
        let mean = self.mean.unwrap_or_default();
        let past = if self.on {
            mean < Self::LEAVE
        } else {
            mean > Self::ENTER
        };
        if !past {
            self.run = 0;
            return None;
        }
        self.run += 1;
        if self.run < Self::FRAMES {
            return None;
        }
        self.run = 0;
        self.on = !self.on;
        self.switches = self.switches.saturating_add(1);
        log_gpu_bound_switch(self, "blocked time");
        Some(self.on)
    }

    /// Start over, not GPU-bound and with no samples (the swap chain waits for the refresh).
    fn reset(&mut self) {
        self.mean = None;
        self.run = 0;
        if std::mem::take(&mut self.on) {
            self.switches = self.switches.saturating_add(1);
            log_gpu_bound_switch(self, "vsync");
        }
    }
}

/// Log a switch of [`GpuBoundGate`], the first [`GpuBoundGate::LOGGED`] times.
fn log_gpu_bound_switch(gate: &GpuBoundGate, cause: &str) {
    if gate.switches > GpuBoundGate::LOGGED {
        return;
    }
    let blocked_ms = gate.mean.unwrap_or_default() * 1e3;
    let switches = gate.switches;
    if gate.on {
        tracing::info!(
            blocked_ms,
            switches,
            cause,
            "present path: GPU-bound, frames are recorded straight into their swap-chain images"
        );
    } else {
        tracing::info!(
            blocked_ms,
            switches,
            cause,
            "present path: not GPU-bound, frames are recorded into the decoupled target"
        );
    }
    if switches == GpuBoundGate::LOGGED {
        tracing::info!("present path: later switches are not logged");
    }
}

/// The work a hand-off brings the present thread.
enum HandedFrame {
    /// The frame as recorded: the thread appends the copy into the image and finishes it.
    Pending(crate::frame_pipe::PendingFrame),
    /// A readback on the main thread already submitted the frame: the copy alone, in an encoder
    /// of its own.
    Submitted,
}

/// Set to diagnostic phase labels ([`ShellApp::diagnostic_phase`], such as the SkyWars bench's
/// `sw_join,sw_fight,sw_tail`, comma-separated) to also keep the input-to-present samples that
/// arrive while a traced run (`MC_FRAME_TRACE`) is in each of those phases, and print one summary
/// per phase on stderr when the run ends. A measurement aid: the run-wide summary
/// ([`RunSummary::input_to_present`]) mixes in a bench run's loading frames, which are more than
/// one percent of it and so decide its p99. Unset: nothing is kept, read or printed.
pub const W19_O1_I2P_PHASE_ENV: &str = "MC_W19_O1_I2P_PHASE";

/// The shell's input-to-present samples ([`RunSummary::input_to_present`]), and
/// those of each diagnostic phase [`W19_O1_I2P_PHASE_ENV`] names.
struct InputToPresent {
    all: crate::frame::FrameTimeHistogram,
    phases: Vec<(String, crate::frame::FrameTimeHistogram)>,
    /// The entry of `phases` the frame being drawn belongs to.
    current: Option<usize>,
}

impl InputToPresent {
    fn new() -> Self {
        let phases = std::env::var(W19_O1_I2P_PHASE_ENV)
            .map(|labels| {
                labels
                    .split(',')
                    .map(str::trim)
                    .filter(|label| !label.is_empty())
                    .map(|label| (label.to_owned(), crate::frame::FrameTimeHistogram::new()))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            all: crate::frame::FrameTimeHistogram::new(),
            phases,
            current: None,
        }
    }

    fn record(&mut self, latency: Duration) {
        self.all.record(latency);
        if let Some(index) = self.current {
            self.phases[index].1.record(latency);
        }
    }

    fn summary(&self) -> FrameTimeSummary {
        self.all.summary()
    }
}

/// Whether `image` can receive a copy of `recorded`: the same size and format,
/// and copyable into. False after a reconfiguration between recording and the image.
fn recorded_copy_fits(recorded: &wgpu::Texture, image: &wgpu::Texture) -> bool {
    image.size() == recorded.size()
        && image.format() == recorded.format()
        && image.usage().contains(wgpu::TextureUsages::COPY_DST)
}

/// Append the copy of `recorded` (the frame as recorded) into `image`. The
/// caller has checked [`recorded_copy_fits`].
fn copy_recorded_frame(
    enc: &mut wgpu::CommandEncoder,
    recorded: &wgpu::Texture,
    image: &wgpu::Texture,
) {
    enc.copy_texture_to_texture(
        recorded.as_image_copy(),
        image.as_image_copy(),
        recorded.size(),
    );
}

/// `a - b` in seconds: negative when `a` is earlier than `b`.
fn seconds_between(a: Instant, b: Instant) -> f64 {
    if a >= b {
        (a - b).as_secs_f64()
    } else {
        -(b - a).as_secs_f64()
    }
}

/// The colour target a pipelined frame is recorded into before its image is
/// acquired. Single-sampled like the image it stands in for (with MSAA it is the resolve target,
/// where the image sat), the frame's size and format, and copyable from: for the copy into the
/// image and for scene-mode snapshots, which then draw straight into it as they did into the
/// image. Built on first use, rebuilt when the frame's size or format changes.
struct DecoupleTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

impl DecoupleTarget {
    fn new(gpu: &Gpu) -> Self {
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mc-render frame target (recorded before the image)"),
            size: wgpu::Extent3d {
                width: gpu.config.width.max(1),
                height: gpu.config.height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: gpu.config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self { texture, view }
    }

    fn matches(&self, gpu: &Gpu) -> bool {
        self.texture.format() == gpu.config.format
            && self.texture.width() == gpu.config.width.max(1)
            && self.texture.height() == gpu.config.height.max(1)
    }

    /// Append the copy of this target into `image` to `enc`. `false`, with nothing recorded, when
    /// the two differ in size or format (a resize between recording and the image).
    fn copy_into(&self, enc: &mut wgpu::CommandEncoder, image: &wgpu::Texture) -> bool {
        // The same check and copy the present thread makes for a hand-off.
        if !recorded_copy_fits(&self.texture, image) {
            return false;
        }
        copy_recorded_frame(enc, &self.texture, image);
        true
    }
}

/// A command for the present thread. Each one is answered by exactly one [`Acquired`], except
/// `Exit`.
enum PresentCmd {
    /// Acquire the next image (first frame, or after [`PresentThread::quiesce`]).
    Acquire,
    /// Present this image, then acquire the next one. `frame` is its still-unsubmitted work
    /// (step 1b), which is finished and submitted first; `None` when the main thread already
    /// submitted it. `started` is the iteration's start, for [`RunSummary::input_to_present`].
    Present {
        texture: wgpu::SurfaceTexture,
        frame: Option<crate::frame_pipe::PendingFrame>,
        started: Instant,
    },
    /// Copy `recorded` (the frame as recorded) into an image, submit, present,
    /// then acquire the next image and keep it ([`W19_O1_HANDOFF_ENV`]). The image is `image`
    /// when the main thread brings one (the answer to the frame before), else the one the thread
    /// kept, else a fresh one. `frame` is the frame's work ([`HandedFrame`]).
    /// Answered with [`Acquired::Held`] or why no image is kept, never with an image.
    Handoff {
        frame: HandedFrame,
        recorded: wgpu::Texture,
        image: Option<wgpu::SurfaceTexture>,
        started: Instant,
        handed_at: Instant,
    },
    /// Drop the image the thread keeps, so the main thread may configure the
    /// surface. Answered with [`Acquired::Unavailable`].
    Release,
    Exit,
}

/// The present thread's answer: the next frame's image, or why there is none.
enum Acquired {
    Frame(wgpu::SurfaceTexture),
    /// The thread keeps the next image for the next hand-off.
    Held,
    /// Occluded, timed out or a validation error: skip the frame, as `Gpu::acquire` does.
    Unavailable,
    /// Outdated or lost: the main thread reconfigures (the thread is idle and holds nothing).
    Reconfigure,
}

/// One answer of the present thread, in the order of the commands.
struct Answer {
    /// The next image or why there is none (see [`Acquired`]).
    next: Acquired,
    /// How long the image just presented took from its iteration's start (`None`: nothing
    /// presented).
    presented: Option<Duration>,
    /// How long the thread worked on this command (submit, present, acquire).
    busy: Duration,
    /// How much of `busy` the thread spent blocked in the swap chain's present and acquire calls
    /// ([`GpuBoundGate`]).
    blocked: Duration,
    /// When it answered.
    answered: Instant,
    /// For a hand-off: when the thread was free minus when the frame was
    /// handed off, in seconds. Positive: the frame waited behind the one before; negative: the
    /// thread waited for the frame.
    queue_error: Option<f64>,
    /// A hand-off that found no image to show its frame in (its work was still
    /// submitted).
    skipped: bool,
}

/// #14 step 1a: presents frames and pre-acquires the next image off the main thread.
///
/// Protocol: at most one command is outstanding. `outstanding` is true from sending `Acquire`
/// or `Present` until its [`Acquired`] has been received, and the thread holds a surface texture
/// only inside that window. [`Self::quiesce`] closes the window (dropping an unpresented image,
/// which wgpu allows), which is what makes any `Surface::configure` on the main thread safe.
///
/// Hand-offs ([`PresentCmd::Handoff`], [`W19_O1_HANDOFF_ENV`]) are answered
/// without an image, and up to two may be in flight (`in_flight`): one being presented and one
/// waiting. Either `outstanding` or `in_flight` is set, never both (answers come in command
/// order). After a hand-off the thread keeps the next image (`holds_image`); [`Self::quiesce`]
/// collects every answer and has the thread drop it ([`PresentCmd::Release`]).
struct PresentThread {
    cmd: std::sync::mpsc::Sender<PresentCmd>,
    ready: std::sync::mpsc::Receiver<Answer>,
    /// An answer received while waiting for the time to read input ([`Self::wait_for_input_time`]):
    /// the next one to be taken.
    early_answer: Option<Answer>,
    /// The thread rings it after each answer (`None`: [`LATE_INPUT_ENV`] is off, or no such timer).
    alarm: Option<crate::alarm::Alarm>,
    outstanding: bool,
    /// Hand-offs and releases sent and not yet answered.
    in_flight: u8,
    /// The last answer collected says the thread keeps an image.
    holds_image: bool,
    /// [`Self::quiesce`] dropped an image without presenting it since the shell
    /// last configured the swap chain. A Vulkan swap chain gets such an image back only from a
    /// configure (wgpu's discard does nothing there), so the next configure point makes one
    /// ([`settle_lost_image`]).
    lost_image: bool,
    /// The last answer collected brought or kept an image, so the next frame
    /// may be handed off. False at the start and after an unavailable or outdated image, a skipped
    /// hand-off or a release: the next frame then takes the image path, which deals with those.
    image_ok: bool,
    /// Hand-offs answered as skipped and not yet reported to the frame trace.
    skipped: u32,
    /// [`W19_O1_HANDOFF_QUEUE_ENV`].
    queue: bool,
    /// When the last hand-off answer collected was sent: the thread was done
    /// with that frame then (see [`Self::pace`]).
    last_answered: Option<Instant>,
    dead: bool,
    join: Option<std::thread::JoinHandle<()>>,
    /// Step 1b pacing (see [`Self::pace`]): when the last `Present` was sent, and running means
    /// of the thread's busy time per command and of the main thread's lead (iteration start to
    /// [`Self::take_frame`]), in seconds.
    handed_at: Option<Instant>,
    busy_mean: Option<f64>,
    lead_mean: Option<f64>,
    /// Feedback on top of the two means, in seconds: grows while frames still wait for their
    /// image after reading input, shrinks while the thread sits idle waiting for the frame.
    pace_correction: f64,
    pacing: bool,
    /// [`GPU_BOUND_IMAGE_PATH_ENV`] (`None`: off, or no decoupled recording).
    gpu_bound: Option<GpuBoundGate>,
    /// The swap chain waits for the refresh, as of the last [`Self::gpu_bound_frame`].
    refresh_wait: bool,
}

impl PresentThread {
    fn spawn(
        surface: Arc<wgpu::Surface<'static>>,
        device: wgpu::Device,
        queue: wgpu::Queue,
        pipe: Arc<crate::frame_pipe::FramePipe>,
        window: Arc<Window>,
    ) -> std::io::Result<Self> {
        let (cmd, commands) = std::sync::mpsc::channel::<PresentCmd>();
        // Room for the answers of two hand-offs in flight.
        let (answers, ready) = std::sync::mpsc::sync_channel::<Answer>(2);
        let alarm = late_input_requested()
            .then(crate::alarm::Alarm::new)
            .flatten();
        let bell = alarm.clone();
        let join = std::thread::Builder::new()
            .name("mc-render present".into())
            .spawn(move || {
                // However this thread ends (an `Exit`, a closed channel, or a panic in a frame's
                // finish, submit or present), the main thread must stop waiting for submits that
                // will never come.
                struct AbandonOnExit(Arc<crate::frame_pipe::FramePipe>);
                impl Drop for AbandonOnExit {
                    fn drop(&mut self) {
                        self.0.abandon();
                    }
                }
                let _abandon = AbandonOnExit(Arc::clone(&pipe));
                let acquire = |blocked: &mut Duration| {
                    let asked = Instant::now();
                    let next = match surface.get_current_texture() {
                        wgpu::CurrentSurfaceTexture::Success(tex)
                        | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => Acquired::Frame(tex),
                        wgpu::CurrentSurfaceTexture::Outdated
                        | wgpu::CurrentSurfaceTexture::Lost => Acquired::Reconfigure,
                        _ => Acquired::Unavailable,
                    };
                    *blocked += asked.elapsed();
                    next
                };
                // The image kept after a hand-off, and when this thread last
                // answered (a hand-off's queue error is measured from it).
                let mut held: Option<wgpu::SurfaceTexture> = None;
                let mut free_since: Option<Instant> = None;
                while let Ok(command) = commands.recv() {
                    let began = Instant::now();
                    let mut presented = None;
                    let mut queue_error = None;
                    let mut skipped = false;
                    let mut blocked = Duration::ZERO;
                    let next = match command {
                        // An image kept after a hand-off is the next image.
                        PresentCmd::Acquire => match held.take() {
                            Some(texture) => Acquired::Frame(texture),
                            None => {
                                mc_core::profile_scope!("present_thread.acquire");
                                acquire(&mut blocked)
                            }
                        },
                        PresentCmd::Present {
                            texture,
                            frame,
                            started,
                        } => {
                            if let Some(frame) = frame {
                                mc_core::profile_scope!("present_thread.submit");
                                pipe.submit_handed(&queue, frame);
                            }
                            {
                                mc_core::profile_scope!("present_thread.present");
                                window.pre_present_notify();
                                let presenting = Instant::now();
                                queue.present(texture);
                                blocked += presenting.elapsed();
                                presented = Some(started.elapsed());
                            }
                            mc_core::profile_scope!("present_thread.acquire");
                            acquire(&mut blocked)
                        }
                        PresentCmd::Handoff {
                            frame,
                            recorded,
                            image,
                            started,
                            handed_at,
                        } => {
                            queue_error = free_since.map(|free| seconds_between(free, handed_at));
                            let image = match image.or_else(|| held.take()) {
                                Some(texture) => Acquired::Frame(texture),
                                None => {
                                    mc_core::profile_scope!("present_thread.acquire");
                                    acquire(&mut blocked)
                                }
                            };
                            match image {
                                Acquired::Frame(texture)
                                    if recorded_copy_fits(&recorded, &texture.texture) =>
                                {
                                    {
                                        mc_core::profile_scope!("present_thread.submit");
                                        let image = &texture.texture;
                                        match frame {
                                            HandedFrame::Pending(frame) => {
                                                pipe.submit_handed_with(&queue, frame, |enc| {
                                                    copy_recorded_frame(enc, &recorded, image);
                                                });
                                            }
                                            // A readback on the main thread submitted the frame:
                                            // the copy goes on its own, still counted.
                                            HandedFrame::Submitted => {
                                                let mut enc = device.create_command_encoder(
                                                    &wgpu::CommandEncoderDescriptor {
                                                        label: Some("mc-render frame copy"),
                                                    },
                                                );
                                                copy_recorded_frame(&mut enc, &recorded, image);
                                                pipe.submit_bare_handoff(
                                                    &queue,
                                                    Some(enc.finish()),
                                                );
                                            }
                                        }
                                    }
                                    {
                                        mc_core::profile_scope!("present_thread.present");
                                        window.pre_present_notify();
                                        let presenting = Instant::now();
                                        queue.present(texture);
                                        blocked += presenting.elapsed();
                                        presented = Some(started.elapsed());
                                    }
                                    let next = {
                                        mc_core::profile_scope!("present_thread.acquire");
                                        acquire(&mut blocked)
                                    };
                                    match next {
                                        Acquired::Frame(texture) => {
                                            held = Some(texture);
                                            Acquired::Held
                                        }
                                        failure => failure,
                                    }
                                }
                                // No image to show the frame in, or one that no longer fits it (a
                                // reconfiguration in between, dropped unpresented): the frame's
                                // work still goes to the GPU, without the copy, and the main
                                // thread takes the image path next.
                                failure => {
                                    match frame {
                                        HandedFrame::Pending(frame) => {
                                            pipe.submit_handed(&queue, frame);
                                        }
                                        HandedFrame::Submitted => {
                                            pipe.submit_bare_handoff(&queue, None);
                                        }
                                    }
                                    skipped = true;
                                    match failure {
                                        Acquired::Reconfigure => Acquired::Reconfigure,
                                        _ => Acquired::Unavailable,
                                    }
                                }
                            }
                        }
                        PresentCmd::Release => {
                            held = None;
                            Acquired::Unavailable
                        }
                        PresentCmd::Exit => break,
                    };
                    let answered = Instant::now();
                    free_since = Some(answered);
                    let answer = Answer {
                        next,
                        presented,
                        busy: answered - began,
                        blocked,
                        answered,
                        queue_error,
                        skipped,
                    };
                    if answers.send(answer).is_err() {
                        break;
                    }
                    if let Some(bell) = &bell {
                        bell.ring();
                    }
                }
            })?;
        Ok(Self {
            cmd,
            ready,
            early_answer: None,
            alarm,
            outstanding: false,
            in_flight: 0,
            holds_image: false,
            lost_image: false,
            image_ok: false,
            skipped: 0,
            queue: handoff_queue_requested(),
            last_answered: None,
            dead: false,
            join: Some(join),
            handed_at: None,
            busy_mean: None,
            lead_mean: None,
            pace_correction: 0.0,
            pacing: pipelined_pace_requested(),
            gpu_bound: gpu_bound_image_path_requested().then(GpuBoundGate::default),
            refresh_wait: false,
        })
    }

    /// Margin by which [`Self::pace`] starts an iteration before the thread is expected to be
    /// done: a little waiting for the image is cheaper than an idle present thread.
    const PACE_MARGIN: Duration = Duration::from_micros(25);
    /// Longest pacing wait. A longer expected wait (vsync, where the thread's busy time is mostly
    /// the wait for the next refresh) is not paced at all: spinning through it would burn a core,
    /// and the image wait it would move is not a CPU-side cost of this path.
    const PACE_LIMIT: Duration = Duration::from_micros(500);
    /// The wait for the image (after input was read) that the feedback steers towards.
    const PACE_TARGET_WAIT: Duration = Duration::from_micros(5);

    /// Step 1b: hold the end of this iteration until the present thread is about to be done with
    /// the frame just handed to it. Input reaches this loop only through window events, which
    /// winit delivers between iterations, so without this the next iteration starts at once,
    /// reads the input pumped so far, and then waits in [`Self::take_frame`] for its image: that
    /// wait sits between reading input and presenting. With it, the same wait comes before the
    /// event loop pumps input, and the image is ready (within [`Self::PACE_MARGIN`]) when the
    /// next frame needs it. Throughput is the same either way.
    ///
    /// The thread is expected to finish `busy` after the hand-off, and the next iteration needs
    /// `lead` from its start to its `take_frame`; both are running means, plus a feedback term.
    /// A busy-wait: the delays are tens to hundreds of microseconds, far below the OS sleep
    /// granularity. Longer ones ([`Self::PACE_LIMIT`]) while the GPU sets the frame rate are
    /// [`Self::wait_for_input_time`]'s; with vsync they are not paced.
    fn pace(&mut self) {
        // A hand-off in flight counts like an outstanding present.
        if !self.pacing || (!self.outstanding && self.in_flight == 0) {
            return;
        }
        let (Some(handed_at), Some(busy), Some(lead)) =
            (self.handed_at, self.busy_mean, self.lead_mean)
        else {
            return;
        };
        if let (Some(alarm), true) = (
            self.alarm.clone(),
            self.gpu_bound.as_ref().is_some_and(|gate| gate.on),
        ) {
            self.wait_for_input_time(&alarm, handed_at, busy, lead);
            return;
        }
        let delay = Duration::from_secs_f64((busy - lead + self.pace_correction).max(0.0));
        let Some(delay) = delay.checked_sub(Self::PACE_MARGIN) else {
            return;
        };
        if delay > Self::PACE_LIMIT {
            return;
        }
        // A handed-off frame that waited behind the one before starts when
        // the thread finished that one, not when it was handed off.
        let base = match self.last_answered {
            Some(answered) if self.in_flight > 0 => handed_at.max(answered),
            _ => handed_at,
        };
        let start = base + delay;
        if Instant::now() >= start {
            return;
        }
        mc_core::profile_scope!("shell.pace");
        while Instant::now() < start {
            std::hint::spin_loop();
        }
    }

    /// How much earlier than needed [`Self::wait_for_input_time`] ends: the timer's lateness, and
    /// the thread's answers that come a little before the usual time.
    const INPUT_MARGIN: Duration = Duration::from_micros(500);
    /// Its longest wait. A present thread that takes longer than this is no steady frame rate.
    const INPUT_WAIT_LIMIT: Duration = Duration::from_millis(100);

    /// [`Self::pace`] where the present thread waits long for each frame's image, for a GPU that
    /// sets the frame rate. Without it the next frame reads its input right after the hand-off, is
    /// recorded, and then waits for that image, up to a whole frame with old input. With it the
    /// same wait comes first.
    ///
    /// The wait keeps no core busy, and it ends when the thread answers early. The GPU still works
    /// on the frame before when the image comes, so a hand-off that is a little late costs nothing.
    fn wait_for_input_time(
        &mut self,
        alarm: &crate::alarm::Alarm,
        handed_at: Instant,
        busy: f64,
        lead: f64,
    ) {
        let delay = Duration::from_secs_f64((busy - lead).max(0.0))
            .min(Self::INPUT_WAIT_LIMIT)
            .saturating_sub(Self::INPUT_MARGIN);
        let until = handed_at + delay;
        mc_core::profile_scope!("shell.wait_for_input_time");
        while self.early_answer.is_none() && Instant::now() < until {
            self.early_answer = self.ready.try_recv().ok();
            if self.early_answer.is_none() {
                alarm.wait_until(until);
            }
        }
    }

    /// The thread's next answer, if it is there.
    fn answer_now(&mut self) -> Option<Answer> {
        self.early_answer
            .take()
            .or_else(|| self.ready.try_recv().ok())
    }

    /// The thread's next answer, waiting for it up to `limit`.
    fn answer_within(
        &mut self,
        limit: Duration,
    ) -> Result<Answer, std::sync::mpsc::RecvTimeoutError> {
        match self.early_answer.take() {
            Some(answer) => Ok(answer),
            None => self.ready.recv_timeout(limit),
        }
    }

    /// Fold one sample into a running mean (exponential, 1/16 weight).
    fn fold(mean: &mut Option<f64>, sample: Duration) {
        let sample = sample.as_secs_f64();
        *mean = Some(match *mean {
            Some(mean) => mean + (sample - mean) / 16.0,
            None => sample,
        });
    }

    /// Fold one presented frame's blocked time into [`Self::gpu_bound`] (not while the swap
    /// chain waits for the refresh).
    fn observe_blocked(&mut self, blocked: Duration) {
        if let (Some(gate), false) = (self.gpu_bound.as_mut(), self.refresh_wait) {
            gate.observe(blocked);
        }
    }

    /// Whether this frame takes the image path because the GPU sets the frame rate
    /// ([`GPU_BOUND_IMAGE_PATH_ENV`]). With `refresh_wait` (the swap chain waits for the refresh,
    /// whose waits look the same) never, and the state starts over.
    fn gpu_bound_frame(&mut self, refresh_wait: bool) -> bool {
        self.refresh_wait = refresh_wait;
        let Some(gate) = self.gpu_bound.as_mut() else {
            return false;
        };
        if refresh_wait {
            gate.reset();
            return false;
        }
        gate.on
    }

    /// How long the main thread waits for the thread's answer before skipping the frame and
    /// returning to the event loop. A present can need the window thread to pump a message
    /// (DXGI and some Vulkan drivers send window messages); blocking here forever would
    /// deadlock, while returning lets winit pump it. Normal waits are at most one refresh.
    const ANSWER_TIMEOUT: Duration = Duration::from_millis(250);

    /// The image to record this frame into. Blocks only while the thread is still acquiring it —
    /// the same wait `Gpu::acquire` did at this point of the frame.
    fn take_frame(
        &mut self,
        gpu: &mut Gpu,
        input_to_present: &mut InputToPresent,
        lead: Duration,
    ) -> Result<AcquiredFrame, RenderError> {
        Self::fold(&mut self.lead_mean, lead);
        // Answers come in command order: collect the hand-offs first.
        if !self.collect_in_flight(gpu, input_to_present, 0) {
            return Err(RenderError::FrameUnavailable);
        }
        if !self.outstanding {
            if self.cmd.send(PresentCmd::Acquire).is_err() {
                self.dead = true;
                return Err(RenderError::FrameUnavailable);
            }
            self.outstanding = true;
        }
        let asked = Instant::now();
        let answer = match self.answer_within(Self::ANSWER_TIMEOUT) {
            Ok(answer) => answer,
            // Still outstanding: skip this frame and collect the answer next time.
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                return Err(RenderError::FrameUnavailable);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                self.outstanding = false;
                self.dead = true;
                return Err(RenderError::FrameUnavailable);
            }
        };
        self.outstanding = false;
        // Whatever the thread kept went into this answer.
        self.holds_image = false;
        let Answer {
            next: answer,
            presented,
            busy,
            blocked,
            answered,
            ..
        } = answer;
        if let Some(latency) = presented {
            input_to_present.record(latency);
            Self::fold(&mut self.busy_mean, busy);
            self.observe_blocked(blocked);
            if self.pacing {
                // Positive: this frame read input, then waited for its image (start later).
                // Negative: the image waited for this frame (start earlier).
                let error = if answered > asked {
                    (answered - asked).as_secs_f64()
                } else {
                    -(asked - answered).as_secs_f64()
                };
                // One long frame (a tick, a hitch) must not swing the next hundred: each frame's
                // say is capped.
                let step = (error - Self::PACE_TARGET_WAIT.as_secs_f64()).clamp(-50e-6, 50e-6);
                let limit = Self::PACE_LIMIT.as_secs_f64();
                self.pace_correction = (self.pace_correction + step / 8.0).clamp(-limit, limit);
            }
        }
        // The next frame may be handed off once this one brought an image.
        self.image_ok = matches!(answer, Acquired::Frame(_));
        match answer {
            Acquired::Frame(tex) => {
                gpu.note_acquired();
                Ok(AcquiredFrame::from_surface_texture(tex))
            }
            Acquired::Reconfigure => {
                gpu.reconfigure_after_failed_acquire();
                Err(RenderError::FrameUnavailable)
            }
            // `Held` answers only hand-offs, never an `Acquire` or a `Present`.
            Acquired::Unavailable | Acquired::Held => Err(RenderError::FrameUnavailable),
        }
    }

    /// Whether the next frame may be handed off before its image: the thread
    /// is alive and the last answer brought or kept an image, or an answer that may bring one is
    /// still on its way.
    fn can_hand_off(&self) -> bool {
        !self.dead && (self.image_ok || self.outstanding)
    }

    /// Hand-offs answered as skipped since the last call, for the frame trace.
    fn take_skipped(&mut self) -> u32 {
        std::mem::take(&mut self.skipped)
    }

    /// At the end of an iteration, before the next one reads input: wait until
    /// at most one handed-off frame is ahead of it, the one being presented. Two are in flight
    /// after a hand-off that queued behind the frame before; when the present thread is slow on
    /// that frame (a long present or acquire), starting the next iteration at once would make its
    /// frame wait behind both, a full frame of the thread's work after reading input. Waiting
    /// here, before input is read (as the pacing does), costs no input-to-present time; with one
    /// frame or none in flight it returns at once.
    fn settle_handoffs(&mut self, gpu: &mut Gpu, input_to_present: &mut InputToPresent) {
        if self.in_flight >= 2 {
            mc_core::profile_scope!("shell.settle_handoffs");
            // On a timeout the next hand-off waits as before.
            let _ = self.collect_in_flight(gpu, input_to_present, 1);
        }
    }

    /// Fold one hand-off's (or release's) answer in: its latency sample, the
    /// pacing feedback, and what the thread now keeps.
    fn absorb(&mut self, answer: Answer, gpu: &mut Gpu, input_to_present: &mut InputToPresent) {
        self.in_flight = self.in_flight.saturating_sub(1);
        if let Some(latency) = answer.presented {
            input_to_present.record(latency);
            Self::fold(&mut self.busy_mean, answer.busy);
            self.observe_blocked(answer.blocked);
        }
        if let (true, Some(error)) = (self.pacing, answer.queue_error) {
            // As in `take_frame`: positive, the frame waited behind the one before (start later);
            // negative, the thread waited for the frame (start earlier). Capped per frame.
            let step = (error - Self::PACE_TARGET_WAIT.as_secs_f64()).clamp(-50e-6, 50e-6);
            let limit = Self::PACE_LIMIT.as_secs_f64();
            self.pace_correction = (self.pace_correction + step / 8.0).clamp(-limit, limit);
        }
        if answer.skipped {
            self.skipped = self.skipped.saturating_add(1);
        }
        self.last_answered = Some(answer.answered);
        self.holds_image = matches!(answer.next, Acquired::Held);
        if self.holds_image {
            gpu.note_acquired();
        }
        // An unavailable or outdated image, or a skipped frame: the next frame takes the image
        // path, whose acquire skips or reconfigures as it always did.
        self.image_ok = self.holds_image && !answer.skipped;
    }

    /// Collect answers of hand-offs (and releases) until at most `keep` are in
    /// flight: those already there without waiting, the rest waiting up to
    /// [`Self::ANSWER_TIMEOUT`] each. `false` when one did not come in time (the caller skips the
    /// frame and the event loop pumps messages) or the thread is gone.
    fn collect_in_flight(
        &mut self,
        gpu: &mut Gpu,
        input_to_present: &mut InputToPresent,
        keep: u8,
    ) -> bool {
        while self.in_flight > 0 {
            match self.answer_now() {
                Some(answer) => self.absorb(answer, gpu, input_to_present),
                None => break,
            }
        }
        while self.in_flight > keep {
            match self.answer_within(Self::ANSWER_TIMEOUT) {
                Ok(answer) => self.absorb(answer, gpu, input_to_present),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return false,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.in_flight = 0;
                    self.dead = true;
                    return false;
                }
            }
        }
        true
    }

    /// Hand the frame left pending on `gpu` (recorded into `recorded`) to the
    /// thread, which copies it into an image and presents it. Returns `false`, with the frame
    /// still pending, when it could not be handed off: the thread did not answer in time, is
    /// gone, or the image it was to bring is unavailable. The caller then submits the frame
    /// through the gated queue (which keeps the order) and skips the image, as for an
    /// unavailable one.
    ///
    /// A frame may wait behind the one being presented only while the thread's work on a frame
    /// is within [`Self::PACE_LIMIT`]; otherwise (vsync, a GPU-bound frame) the main thread waits
    /// here for the frame before to be done, after recording, as it waited for its image.
    fn hand_off(
        &mut self,
        gpu: &mut Gpu,
        recorded: &wgpu::Texture,
        started: Instant,
        input_to_present: &mut InputToPresent,
    ) -> bool {
        Self::fold(&mut self.lead_mean, started.elapsed());
        // The frame before went the image way: its answer brings this frame's image.
        let mut image = None;
        if self.outstanding {
            let asked = Instant::now();
            let answer = match self.answer_within(Self::ANSWER_TIMEOUT) {
                Ok(answer) => answer,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return false,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.outstanding = false;
                    self.dead = true;
                    return false;
                }
            };
            self.outstanding = false;
            if let Some(latency) = answer.presented {
                input_to_present.record(latency);
                Self::fold(&mut self.busy_mean, answer.busy);
                self.observe_blocked(answer.blocked);
                if self.pacing {
                    let error = seconds_between(answer.answered, asked);
                    let step = (error - Self::PACE_TARGET_WAIT.as_secs_f64()).clamp(-50e-6, 50e-6);
                    let limit = Self::PACE_LIMIT.as_secs_f64();
                    self.pace_correction = (self.pace_correction + step / 8.0).clamp(-limit, limit);
                }
            }
            match answer.next {
                Acquired::Frame(texture) => {
                    gpu.note_acquired();
                    self.image_ok = true;
                    image = Some(texture);
                }
                Acquired::Reconfigure => {
                    // The thread is idle and holds nothing, as `take_frame` requires.
                    self.image_ok = false;
                    gpu.reconfigure_after_failed_acquire();
                    return false;
                }
                Acquired::Unavailable | Acquired::Held => {
                    self.image_ok = false;
                    return false;
                }
            }
        }
        let room = if self.queue
            && self
                .busy_mean
                .is_some_and(|busy| busy <= Self::PACE_LIMIT.as_secs_f64())
        {
            1
        } else {
            0
        };
        if !self.collect_in_flight(gpu, input_to_present, room) {
            // An image brought above is dropped unpresented, which wgpu allows.
            return false;
        }
        let pipe = gpu.queue.pipe();
        let frame = match pipe.take_for_handoff() {
            Some(frame) => HandedFrame::Pending(frame),
            None => {
                pipe.count_bare_handoff();
                HandedFrame::Submitted
            }
        };
        let handed_at = Instant::now();
        let command = PresentCmd::Handoff {
            frame,
            recorded: recorded.clone(),
            image,
            started,
            handed_at,
        };
        match self.cmd.send(command) {
            Ok(()) => {
                self.in_flight += 1;
                self.handed_at = Some(handed_at);
                true
            }
            Err(std::sync::mpsc::SendError(command)) => {
                // The thread is gone: submit what it would have, so the handed-off count stays
                // honest, and report the frame as not handed (nothing is left to present it).
                if let PresentCmd::Handoff { frame, .. } = command {
                    match frame {
                        HandedFrame::Pending(frame) => {
                            pipe.submit_handed(gpu.queue.ungated(), frame);
                        }
                        HandedFrame::Submitted => {
                            pipe.submit_bare_handoff(gpu.queue.ungated(), None);
                        }
                    }
                }
                self.dead = true;
                false
            }
        }
    }

    /// Present `frame`, whose work the main thread has already submitted, and start acquiring
    /// the next image.
    fn present(
        &mut self,
        frame: AcquiredFrame,
        pending: Option<crate::frame_pipe::PendingFrame>,
        started: Instant,
        gpu: &Gpu,
    ) {
        let Some(texture) = frame.into_surface_texture() else {
            // Headless: nothing to present, but a pending frame still has to be submitted.
            if let Some(pending) = pending {
                gpu.frame_pipe().submit_handed(gpu.queue.ungated(), pending);
            }
            return;
        };
        let command = PresentCmd::Present {
            texture,
            frame: pending,
            started,
        };
        match self.cmd.send(command) {
            Ok(()) => {
                self.outstanding = true;
                self.handed_at = Some(Instant::now());
            }
            Err(std::sync::mpsc::SendError(command)) => {
                // The thread is gone: submit (and drop the image of) what it would have taken, so
                // the handed-off count stays honest and nothing is lost.
                if let PresentCmd::Present {
                    frame: Some(pending),
                    ..
                } = command
                {
                    gpu.frame_pipe().submit_handed(gpu.queue.ungated(), pending);
                }
                self.dead = true;
            }
        }
    }

    /// Wait for the outstanding answer and drop any image in it, so the thread holds no surface
    /// texture. Required before every `Surface::configure`. Returns `false` if the answer did
    /// not arrive within [`Self::ANSWER_TIMEOUT`]; the caller must then not configure this frame
    /// (it retries on the next one, after the event loop has pumped messages).
    ///
    /// A dropped image is lost to a Vulkan swap chain until its next configure,
    /// so this is called only right before one ([`take_back_image`]), and every drop sets
    /// [`Self::lost_image`].
    fn quiesce(&mut self) -> bool {
        // Collect the hand-offs in flight (their latency samples go with them,
        // as the image answer's does below), then have the thread drop the image it keeps. The
        // next frame takes the image path.
        loop {
            while self.in_flight > 0 {
                match self.answer_within(Self::ANSWER_TIMEOUT) {
                    Ok(answer) => {
                        self.in_flight -= 1;
                        self.image_ok = false;
                        self.holds_image = matches!(answer.next, Acquired::Held);
                        self.skipped = self.skipped.saturating_add(u32::from(answer.skipped));
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return false,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        self.in_flight = 0;
                        self.holds_image = false;
                        self.dead = true;
                        return true;
                    }
                }
            }
            if !self.holds_image {
                break;
            }
            if self.cmd.send(PresentCmd::Release).is_err() {
                self.holds_image = false;
                self.dead = true;
                return true;
            }
            // Answered with `Unavailable`: the loop above then sees nothing kept.
            self.in_flight = 1;
            // The thread drops the image it keeps.
            self.lost_image = true;
        }
        if !self.outstanding {
            return true;
        }
        match self.answer_within(Self::ANSWER_TIMEOUT) {
            // Dropping an unpresented image discards it, which wgpu allows. The answer's latency
            // sample goes with it: one sample lost around a reconfigure.
            Ok(answer) => {
                self.outstanding = false;
                // The image in the answer is dropped here.
                if matches!(answer.next, Acquired::Frame(_)) {
                    self.lost_image = true;
                }
                true
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => false,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                self.outstanding = false;
                self.dead = true;
                true
            }
        }
    }

    /// The thread exited or panicked; the shell falls back to presenting inline.
    fn is_dead(&self) -> bool {
        self.dead
    }
}

impl Drop for PresentThread {
    fn drop(&mut self) {
        // Shutdown. A thread stuck in a present that waits on this (no longer pumping) window
        // thread is left detached rather than joined forever; the process is exiting anyway.
        // Every answer still owed: an image answer and the hand-offs.
        let owed =
            u8::from(std::mem::take(&mut self.outstanding)) + std::mem::take(&mut self.in_flight);
        for _ in 0..owed {
            if self.answer_within(Duration::from_secs(1)).is_err() {
                return;
            }
        }
        let _ = self.cmd.send(PresentCmd::Exit);
        if let Some(join) = self.join.take() {
            // The same for a present that is still running when the
            // exit comes (a driver stuck in it): the settings are saved by now, so wait a moment,
            // then leave the thread to the process exit. It holds its own references to what it
            // uses, so nothing it touches is freed under it.
            if !join_within(join, PRESENT_THREAD_EXIT_WAIT) {
                tracing::warn!("the present thread did not stop in time; exiting without it");
            }
        }
    }
}

/// How long an exiting shell waits for its present thread to stop.
const PRESENT_THREAD_EXIT_WAIT: Duration = Duration::from_secs(2);

/// Join `join` if its thread ends within `wait`; otherwise leave it
/// running (detached) and return `false`.
fn join_within(join: std::thread::JoinHandle<()>, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    while !join.is_finished() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let _ = join.join();
    true
}

impl<A: ShellApp> Runner<'_, A> {
    /// Run `f`; a panic in it ends the event loop at once and is resumed when `run_app` returns.
    ///
    /// For the handlers winit (0.30, Windows) calls while it waits for messages: `resumed` and
    /// `about_to_wait`, where frames are drawn. winit catches a panic in any handler but resumes
    /// it only after it next dispatches a window message; after a panic in these, with no
    /// message to follow (a window in the background, a player who does not touch the mouse),
    /// its loop polled on with every handler skipped: a frozen window, no crash report, and a
    /// process that never exits (a fatal wgpu error in a frame did exactly that).
    fn contain(&mut self, event_loop: &ActiveEventLoop, f: impl FnOnce(&mut Self)) {
        if self.panicked.is_some() {
            event_loop.exit();
            return;
        }
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        if let Err(payload) = caught {
            self.panicked = Some(payload);
            event_loop.exit();
        }
    }
}

impl<A: ShellApp> ApplicationHandler for Runner<'_, A> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.state.is_some() {
            return;
        }
        let mut started = Ok(());
        self.contain(event_loop, |this| started = this.start(event_loop));
        if let Err(e) = started {
            tracing::error!(error = %e, "shell startup failed");
            self.failure = Some(e);
            event_loop.exit();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        if background_drops(self.background_window, self.background_input, &event) {
            return;
        }
        // For a device-loss report: a resize, a scale change, a focus change and so on.
        if let Some(change) = WindowChange::of(&event) {
            self.window_changes.note(change);
        }
        match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => event_loop.exit(),

            WindowEvent::Resized(size) => {
                // PRESENT-9: keep only the newest size; `draw` applies it once, first thing.
                // Every `Gpu::resize` drains the GPU and rebuilds the swap chain, depth and MSAA
                // targets, so applying each event of a drag or fullscreen burst was a stall each.
                if self.state.is_some() {
                    self.pending_resize = Some(size);
                }
                // Not deferred: the release re-centre must use the window's real size, the same
                // `inner_size` `apply_cursor` warps within.
                self.input.set_window_size(size.width, size.height);
                // A minimized window reports a zero size. Being minimized or
                // restored ends a background wait: the next frame starts now, at its new cap.
                let minimized = size.width == 0 || size.height == 0;
                if self.background.set_minimized(minimized) {
                    tracing::debug!(minimized, "background frame woken");
                }
                // A fullscreen switch resizes; so does a maximise elsewhere.
                self.monitor_dirty = true;
                // Wayland: the pointer lock's position hint aims at the old centre.
                if let Some(state) = self.state.as_mut() {
                    state.lock_hint.renew(state.window_system);
                }
            }

            // The window may now be on another monitor.
            WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.monitor_dirty = true;
                self.refresh_window_icon();
                // Wayland: the hint is in the window's logical pixels, which a new scale moves.
                if let Some(state) = self.state.as_mut() {
                    state.lock_hint.renew(state.window_system);
                }
            }

            // Wayland: winit takes the pointer lock again as the pointer enters the window (a new
            // lock, without the old one's position hint), or for the first time if the grab was
            // asked for while the pointer was outside.
            WindowEvent::CursorEntered { .. } => {
                if let Some(state) = self.state.as_mut() {
                    state.lock_hint.renew(state.window_system);
                }
            }

            WindowEvent::Focused(focused) => {
                self.focused = focused;
                // The focus changed: a frame waiting in the background starts
                // now (the first frame after Alt-Tab never waits for the background cap).
                if self.background.wake() {
                    tracing::debug!(focused, "background frame woken");
                }
                self.input.on_focus(focused);
                // Display settings (the monitor's resolution) are changed in another window.
                if focused {
                    self.monitor_dirty = true;
                }
                if !focused {
                    // The pointer goes back to the desktop now; the next
                    // focused frame grabs again if the game still wants it (`apply_cursor`).
                    if let Some(state) = self.state.as_mut() {
                        state.regrab_centre |= release_grab_on_focus_loss(
                            &state.window,
                            &mut state.applied_cursor,
                            &mut state.applied_os_pointer,
                        );
                        // And the clip the guard holds (real fullscreen's), if it
                        // is still the one in place: the window now in front may have set its own.
                        if let Some(ours) = state.clip_ours.take() {
                            if os_cursor::clip() == Some(ours) {
                                os_cursor::release_clip();
                            }
                        }
                        // Real fullscreen gives the desktop back (LWJGL 2's `appActivate`).
                        if suspend_exclusive_fullscreen(state, self.app.wants_fullscreen()) {
                            self.monitor_dirty = true;
                        }
                    }
                    self.settings.keys.unpress_all();
                } else if let Some(state) = self.state.as_mut() {
                    resume_exclusive_fullscreen(state);
                }
                // Focus still updates shell-owned cursor/input state, but deterministic diagnostic
                // mode must not feed OS focus transitions into player/session decisions.
                if self.app.diagnostic_clock().is_none() {
                    self.app.on_focus_changed(focused);
                }
            }

            WindowEvent::KeyboardInput { event, .. } => {
                // The app sees the raw event first — before it is folded into `InputState`'s
                // polled held-set below — so `ShellApp::on_key_event` observes every press and
                // release in the exact order winit delivered them.
                if self.focused && self.app.diagnostic_clock().is_none() {
                    let sequence = self.next_input_sequence;
                    self.next_input_sequence = self.next_input_sequence.wrapping_add(1);
                    self.app.on_key_event(&event, sequence);
                    if let winit::keyboard::PhysicalKey::Code(code) = event.physical_key {
                        // Held keys and bindings together (a Shift key-up on Windows lets go of
                        // both Shift keys in each).
                        crate::input::apply_key_edge(
                            &mut self.input,
                            &mut self.settings.keys,
                            code,
                            event.state.is_pressed(),
                            event.repeat,
                            self.app.game_input_allowed(),
                        );
                    }
                } else if self.focused && self.app.input_while_clock_driven() {
                    // A stepped clock the player may stop (a video export: Esc cancels it): the
                    // app's key hook only. The held state stays clear for the stepped frames.
                    let sequence = self.next_input_sequence;
                    self.next_input_sequence = self.next_input_sequence.wrapping_add(1);
                    self.app.on_key_event(&event, sequence);
                }
            }

            WindowEvent::MouseInput { button, state, .. } => {
                if self.focused && self.app.diagnostic_clock().is_none() {
                    let sequence = self.next_input_sequence;
                    self.next_input_sequence = self.next_input_sequence.wrapping_add(1);
                    let pressed = state.is_pressed();
                    let input = self
                        .input
                        .on_mouse_button_with_sequence(button, pressed, sequence);
                    self.settings.keys.set_state_when_input_allowed(
                        input,
                        pressed,
                        self.app.game_input_allowed(),
                    );
                } else if self.focused && self.app.input_while_clock_driven() {
                    // As for keys: a click on a stepped clock the player may stop (an automatic
                    // clip export) reaches the app's hook, never the held state.
                    self.app
                        .on_clock_driven_mouse_button(button, state.is_pressed());
                }
            }

            WindowEvent::MouseWheel { delta, .. } => {
                if self.focused && self.app.diagnostic_clock().is_none() {
                    let sequence = self.next_input_sequence;
                    self.next_input_sequence = self.next_input_sequence.wrapping_add(1);
                    self.input.on_scroll_with_sequence(delta, sequence);
                }
            }

            WindowEvent::CursorMoved { position, .. } => {
                if self.app.diagnostic_clock().is_none() {
                    self.input.on_cursor_moved(position.x, position.y);
                }
            }

            WindowEvent::RedrawRequested => {
                self.draw();
                if self.failure.is_some() || self.should_stop() {
                    event_loop.exit();
                }
            }

            _ => {}
        }
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if self.background_window {
            return;
        }
        if self.focused && self.app.diagnostic_clock().is_none() {
            if let DeviceEvent::MouseMotion { delta } = event {
                self.input.on_raw_motion(delta.0, delta.1);
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // The watchdog also lives here so a run bounded by max_duration still exits when the
        // window is minimised and no redraws are being delivered.
        if self.should_stop() {
            event_loop.exit();
            return;
        }
        // A window in the background waits for its next frame here, not in a
        // sleep, so a window event (the focus coming back, a restore) starts that frame at once.
        // One test while no background frame waits.
        if self.background.active() {
            match self.background.step(Instant::now()) {
                LoopStep::WaitUntil(due) => {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(due));
                    return;
                }
                LoopStep::Resume => {
                    // At most the background cap's rate, and only with this module's debug on.
                    tracing::debug!("background frame");
                    event_loop.set_control_flow(ControlFlow::Poll);
                }
                LoopStep::Run => {}
            }
        }
        // While frames are being presented, draw the next one here, after
        // every pending window event has been delivered, exactly where its `RedrawRequested`
        // would have arrived (see `W18_OB_DIRECT_DRAW_ENV`). Otherwise (the first frame, a
        // minimised or occluded window, a skipped frame) ask for a redraw as before.
        if self.drew_frame
            && direct_draw_requested()
            && !crate::w18_ob_ab::off(crate::w18_ob_ab::DIRECT_DRAW)
        {
            self.contain(event_loop, Self::draw);
            if self.panicked.is_some() {
                return;
            }
            if self.failure.is_some() || self.should_stop() {
                event_loop.exit();
            }
            return;
        }
        if let Some(state) = self.state.as_ref() {
            state.window.request_redraw();
        }
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        // After a panic the app is left to the panic's report, as when winit skipped this.
        if self.panicked.is_none() {
            self.app.shutdown(&self.settings);
        }
        // Join the present thread (it shares the surface and queue) before the context drops.
        self.present_thread = None;
        self.state = None;
    }
}

/// A minimal free-fly camera driver for development and smoke tests.
///
/// **Not the player controller.** Real movement — collision, friction, step-up, prediction — is
/// S13's `mc-physics`, and this deliberately implements none of it. It exists so the shell and
/// S11's mesher can be flown around before a server connection exists.
#[derive(Debug, Clone)]
pub struct DebugFlyCamera {
    /// Blocks per second at normal speed.
    pub speed: f64,
    /// Multiplier while sprint is held.
    pub sprint_multiplier: f64,
}

impl Default for DebugFlyCamera {
    fn default() -> Self {
        Self {
            speed: 10.0,
            sprint_multiplier: 4.0,
        }
    }
}

impl DebugFlyCamera {
    /// Apply one frame of look and movement. Call from [`ShellApp::frame`].
    pub fn update(&self, ctx: &mut FrameCtx<'_>, dt: f32) {
        let (yaw, pitch) = ctx
            .input
            .look_delta_raw(ctx.settings.mouse_sensitivity, ctx.settings.invert_mouse);
        ctx.camera.turn_mouse(yaw, pitch);

        let keys = &ctx.settings.keys;
        let mut forward = 0.0;
        let mut strafe = 0.0;
        let mut lift = 0.0;
        if keys.is_down(crate::input::keys::FORWARD) {
            forward += 1.0;
        }
        if keys.is_down(crate::input::keys::BACK) {
            forward -= 1.0;
        }
        if keys.is_down(crate::input::keys::RIGHT) {
            strafe += 1.0;
        }
        if keys.is_down(crate::input::keys::LEFT) {
            strafe -= 1.0;
        }
        if keys.is_down(crate::input::keys::JUMP) {
            lift += 1.0;
        }
        if keys.is_down(crate::input::keys::SNEAK) {
            lift -= 1.0;
        }

        if forward == 0.0 && strafe == 0.0 && lift == 0.0 {
            return;
        }
        let speed = if keys.is_down(crate::input::keys::SPRINT) {
            self.speed * self.sprint_multiplier
        } else {
            self.speed
        } * f64::from(dt);

        let yaw_rad = f64::from(ctx.camera.yaw).to_radians();
        let (sin, cos) = yaw_rad.sin_cos();
        // java: Entity.moveFlying — forward is (-sin, cos), strafe is the perpendicular.
        let dx = -sin * forward + cos * strafe;
        let dz = cos * forward + sin * strafe;
        ctx.camera.pos += glam::DVec3::new(dx, lift, dz) * speed;
    }
}

/// Whether a window event comes from the person at the desktop rather than from the window itself.
fn is_user_input(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::Focused(_)
            | WindowEvent::KeyboardInput { .. }
            | WindowEvent::ModifiersChanged(_)
            | WindowEvent::Ime(_)
            | WindowEvent::MouseInput { .. }
            | WindowEvent::MouseWheel { .. }
            | WindowEvent::CursorMoved { .. }
            | WindowEvent::CursorEntered { .. }
            | WindowEvent::CursorLeft { .. }
            | WindowEvent::DroppedFile(_)
            | WindowEvent::HoveredFile(_)
            | WindowEvent::HoveredFileCancelled
            | WindowEvent::Touch(_)
    )
}

/// The input events a background window takes when [`BACKGROUND_INPUT_ENV`] is set: keys, mouse
/// buttons, the wheel and the pointer position inside the window. Focus changes and the pointer
/// entering or leaving stay out, so the window keeps the focus state it started with.
fn is_posted_input(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::KeyboardInput { .. }
            | WindowEvent::ModifiersChanged(_)
            | WindowEvent::MouseInput { .. }
            | WindowEvent::MouseWheel { .. }
            | WindowEvent::CursorMoved { .. }
    )
}

/// Whether a window opened with [`BACKGROUND_WINDOW_ENV`] ignores this event.
fn background_drops(background_window: bool, background_input: bool, event: &WindowEvent) -> bool {
    background_window && is_user_input(event) && !(background_input && is_posted_input(event))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_background_window_takes_posted_input_only_when_asked() {
        let device_id = winit::event::DeviceId::dummy();
        let click = WindowEvent::MouseInput {
            device_id,
            state: winit::event::ElementState::Pressed,
            button: winit::event::MouseButton::Left,
        };
        let wheel = WindowEvent::MouseWheel {
            device_id,
            delta: winit::event::MouseScrollDelta::LineDelta(0.0, 1.0),
            phase: winit::event::TouchPhase::Moved,
        };
        let pointer = WindowEvent::CursorMoved {
            device_id,
            position: winit::dpi::PhysicalPosition::new(10.0, 20.0),
        };
        let modifiers = WindowEvent::ModifiersChanged(winit::event::Modifiers::default());
        let focus = WindowEvent::Focused(true);
        let entered = WindowEvent::CursorEntered { device_id };
        let resize = WindowEvent::Resized(winit::dpi::PhysicalSize::new(854, 480));

        for event in [
            &click, &wheel, &pointer, &modifiers, &focus, &entered, &resize,
        ] {
            assert!(!background_drops(false, false, event), "{event:?}");
            assert!(!background_drops(false, true, event), "{event:?}");
        }
        for event in [&click, &wheel, &pointer, &modifiers, &focus, &entered] {
            assert!(background_drops(true, false, event), "{event:?}");
        }
        for event in [&click, &wheel, &pointer, &modifiers] {
            assert!(!background_drops(true, true, event), "{event:?}");
        }
        assert!(background_drops(true, true, &focus));
        assert!(background_drops(true, true, &entered));
        assert!(!background_drops(true, false, &resize));
        assert!(!background_drops(true, true, &resize));
    }

    /// A `ShellApp` that overrides nothing — the shape every existing implementor has for the
    /// methods added over time.
    struct Bare;
    impl ShellApp for Bare {}

    /// A present thread that does not stop (a driver stuck in a
    /// present) no longer holds the exit: the join gives up after the wait, where `join()`
    /// waited for as long as the thread ran (the control: 3 s here, forever for a stuck one).
    #[test]
    fn an_exiting_shell_waits_a_bounded_time_for_its_present_thread() {
        let quick = std::thread::spawn(|| std::thread::sleep(Duration::from_millis(20)));
        assert!(
            join_within(quick, Duration::from_secs(2)),
            "a thread that stops is joined"
        );

        let stuck = || std::thread::spawn(|| std::thread::sleep(Duration::from_secs(3)));
        let started = Instant::now();
        assert!(!join_within(stuck(), Duration::from_millis(200)));
        let bounded = started.elapsed();
        assert!(
            bounded < Duration::from_secs(1),
            "gave up after {bounded:?}"
        );

        let started = Instant::now();
        let _ = stuck().join();
        assert!(
            started.elapsed() >= Duration::from_secs(2),
            "the control: a plain join waits for the thread"
        );
    }

    #[test]
    fn scalar_only_apps_still_rebuild_the_camera_after_frame() {
        let mut camera = Camera::default();
        let previous = camera.view;
        camera.yaw = 45.0;
        Bare.finalize_camera(&mut camera);
        assert_ne!(camera.view, previous);
        let mut expected = camera;
        expected.update();
        assert_eq!(camera.view, expected.view);
        assert_eq!(camera.proj, expected.proj);
    }

    /// The additions to this trait are all *provided*, so an app written before any of them
    /// existed is unaffected: it never registers a phase from `frame`, it never asks the loop to
    /// stop, and it never asks for fullscreen — `on_key_event` cannot be exercised the same way
    /// (see below), but its default body is the same empty `{}` as every other provided hook.
    #[test]
    fn the_added_shell_app_methods_default_to_the_old_behaviour() {
        let app = Bare;
        assert!(
            app.keep_running(),
            "an app that does not opt in must run until the window closes or a ShellConfig \
             bound is hit, exactly as before"
        );
        assert_eq!(
            app.wants_fullscreen(),
            None,
            "an app that never asks for fullscreen must leave the window alone, exactly as \
            before this hook existed"
        );
        assert_eq!(
            app.diagnostic_clock(),
            None,
            "ordinary apps, including ordinary replay, must retain the host-clock timer path"
        );
        // A monitor report is a no-op for an app that does not listen.
        let mut listener = Bare;
        listener.monitor_refresh_changed(Some(144_000));
        listener.monitor_refresh_changed(None);
        listener.monitor_size_changed(Some((2560, 1440)));
        listener.monitor_size_changed(None);
        // So is the window system's.
        listener.window_system(WindowSystem::Wayland);
        // No background cap: an unfocused or minimized window is paced by
        // the limiter at `effective_frame_cap`, exactly as before.
        assert_eq!(app.background_frame_cap(false), None);
        assert_eq!(app.background_frame_cap(true), None);
    }

    #[test]
    fn diagnostic_clock_dispatch_uses_exact_step_and_repeatable_freeze() {
        let mut timer = Timer::new(crate::frame::TICKS_PER_SECOND);
        advance_simulation_clock(&mut timer, Some(DiagnosticClock::Step { micros: 25_000 }))
            .expect("valid diagnostic step");
        assert_eq!(timer.elapsed_ticks(), 0);
        assert_eq!(timer.render_partial_ticks(), 0.5);

        advance_simulation_clock(&mut timer, Some(DiagnosticClock::Frozen))
            .expect("freeze has no failure mode");
        advance_simulation_clock(&mut timer, Some(DiagnosticClock::Frozen))
            .expect("freeze is repeatable");
        assert_eq!(timer.elapsed_ticks(), 0);
        assert_eq!(timer.render_partial_ticks(), 0.0);

        advance_simulation_clock(&mut timer, Some(DiagnosticClock::Step { micros: 25_000 }))
            .expect("remainder resumes after freeze");
        assert_eq!(timer.elapsed_ticks(), 1);
        assert_eq!(timer.render_partial_ticks(), 0.0);
    }

    #[test]
    fn diagnostic_clock_rejection_is_mapped_to_frame_trace_failure() {
        let source = include_str!("shell.rs");
        let draw = source
            .split_once("let diagnostic_clock = self.app.diagnostic_clock();")
            .expect("draw evaluates the diagnostic clock")
            .1
            .split_once("fn apply_cursor")
            .expect("end of Runner::draw region")
            .0;
        let update = draw
            .find("advance_simulation_clock")
            .expect("draw dispatches the selected clock");
        let error = draw
            .find("RenderError::FrameTrace(format!(")
            .expect("invalid diagnostic clock becomes a frame-trace error");
        let before_ticks = draw
            .find("self.app.before_ticks")
            .expect("app polling hook");
        assert!(error < update && update < before_ticks);

        let mut timer = Timer::new(crate::frame::TICKS_PER_SECOND);
        assert!(
            advance_simulation_clock(&mut timer, Some(DiagnosticClock::Step { micros: 0 }))
                .is_err()
        );
        assert_eq!(timer.elapsed_ticks(), 0);
    }

    #[test]
    fn diagnostic_mode_keeps_shell_focus_state_but_suppresses_os_input_to_the_app() {
        let source = include_str!("shell.rs");
        let focus = source
            .split_once("WindowEvent::Focused(focused) =>")
            .expect("focus event arm")
            .1
            .split_once("WindowEvent::KeyboardInput")
            .expect("end of focus event arm")
            .0;
        assert!(focus.contains("self.input.on_focus(focused)"));
        assert!(focus.contains("self.app.diagnostic_clock().is_none()"));

        let keyboard = source
            .split_once("WindowEvent::KeyboardInput")
            .expect("keyboard event arm")
            .1
            .split_once("WindowEvent::MouseInput")
            .expect("end of keyboard event arm")
            .0;
        let mouse = source
            .split_once("WindowEvent::MouseInput")
            .expect("mouse event arm")
            .1
            .split_once("WindowEvent::MouseWheel")
            .expect("end of mouse event arm")
            .0;
        let motion = source
            .split_once("fn device_event")
            .expect("device event hook")
            .1
            .split_once("fn about_to_wait")
            .expect("end of device event hook")
            .0;
        assert!(keyboard.contains("self.app.diagnostic_clock().is_none()"));
        assert!(mouse.contains("self.app.diagnostic_clock().is_none()"));
        assert!(motion.contains("self.app.diagnostic_clock().is_none()"));
    }

    /// A video export steps the clock like a diagnostic run, and the shell used to keep every
    /// key and click from the app while it ran: the export panel's "Esc to cancel" never
    /// cancelled, and nothing stopped an automatic clip export. While the app says a stepped
    /// clock is a job the player may stop, its keys reach `on_key_event` and its buttons
    /// `on_clock_driven_mouse_button`, and nothing else (the held state stays clear). A run that
    /// says nothing, every diagnostic run, stays deaf to the OS.
    #[test]
    fn a_stepped_clock_the_player_may_stop_still_hears_its_keys_and_clicks() {
        assert!(
            !Bare.input_while_clock_driven(),
            "by default a stepped run hears nothing"
        );
        // The click hook does nothing for an app that does not listen.
        Bare.on_clock_driven_mouse_button(winit::event::MouseButton::Left, true);
        let source = include_str!("shell.rs");
        let arm = |start: &str, end: &str| -> String {
            source
                .split_once(start)
                .expect("event arm")
                .1
                .split_once(end)
                .expect("end of the event arm")
                .0
                .to_owned()
        };
        let keyboard = arm("WindowEvent::KeyboardInput", "WindowEvent::MouseInput");
        let mouse = arm("WindowEvent::MouseInput", "WindowEvent::MouseWheel");
        for (name, body, hook) in [
            (
                "keyboard",
                &keyboard,
                "self.app.on_key_event(&event, sequence);",
            ),
            (
                "mouse",
                &mouse,
                ".on_clock_driven_mouse_button(button, state.is_pressed());",
            ),
        ] {
            let (_, stepped) = body
                .split_once("} else if self.focused && self.app.input_while_clock_driven() {")
                .unwrap_or_else(|| panic!("the {name} arm has no branch for a stepped clock"));
            assert!(stepped.contains(hook), "{name}: the app's hook");
            assert!(
                !stepped.contains("self.input.") && !stepped.contains("apply_key_edge"),
                "{name}: the held state stays clear"
            );
        }
    }

    /// `Minecraft.runGameLoop:1104-1121` drains scheduled work before entering the elapsed-tick
    /// loop. This source-order test deliberately fails if the hook is removed or put back after
    /// ticks; constructing a real `Runner` here would require a window and GPU for an ordering
    /// property that is entirely local to `Runner::draw`.
    #[test]
    fn scheduled_work_is_applied_before_ticks_and_the_frame() {
        let source = include_str!("shell.rs");
        let draw = source
            .split_once("fn draw(&mut self)")
            .expect("Runner::draw")
            .1
            .split_once("fn apply_cursor")
            .expect("end of Runner::draw region")
            .0;
        let scheduled = draw
            .find("self.app.before_ticks")
            .expect("before-ticks hook");
        let tick = draw.find("self.app.tick").expect("fixed-rate tick call");
        let frame = draw.find("self.app.frame").expect("render-frame call");
        assert!(
            scheduled < tick && tick < frame,
            "{scheduled} {tick} {frame}"
        );
    }

    /// The 60 TPS mode's loop contract, in the same source-order style: the rate is asked for
    /// only where a world tick starts, before that tick runs; every tick that runs is recorded
    /// on the timer; the sub-tick partial reaches the app after the ticks and before the frame.
    #[test]
    fn the_rate_is_chosen_at_world_tick_boundaries_and_the_sub_partial_precedes_the_frame() {
        let source = include_str!("shell.rs");
        let draw = source
            .split_once("fn draw(&mut self)")
            .expect("Runner::draw")
            .1
            .split_once("fn apply_cursor")
            .expect("end of Runner::draw region")
            .0;
        let at = |needle: &str| draw.find(needle).unwrap_or_else(|| panic!("{needle}"));
        let boundary = at("if self.timer.at_world_tick_boundary() {");
        let wanted = at("self.app.world_tick_boundary()");
        let switch = at("self.timer.switch_sub_ticks(wanted, due)");
        let tick = at("self.app.tick(&mut TickCtx {");
        let ran = at("self.timer.tick_ran();");
        let sub = at("self.app.sub_tick_partial(self.timer.sub_tick_partial());");
        let frame = at("self.app.frame(&mut FrameCtx {");
        assert!(boundary < wanted && wanted < switch && switch < tick);
        assert!(tick < ran && ran < sub && sub < frame);
        assert_eq!(draw.matches("self.app.world_tick_boundary()").count(), 1);
        assert_eq!(draw.matches("self.timer.tick_ran();").count(), 1);
    }

    /// A synthetic winit focus event cannot be built without a real event loop, so keep the
    /// focus boundary as a CPU-only source-order contract. The shell must clear its own state and
    /// binding latches before notifying the app, and unfocused device events must not re-arm them.
    #[test]
    fn focus_loss_reconciles_shell_state_before_the_app_and_gates_device_edges() {
        let source = include_str!("shell.rs");
        let focused = source
            .split_once("WindowEvent::Focused(focused) =>")
            .expect("focus event arm")
            .1
            .split_once("WindowEvent::KeyboardInput")
            .expect("end of focus arm")
            .0;
        let raw = focused
            .find("self.input.on_focus")
            .expect("raw input reset");
        let bindings = focused
            .find("self.settings.keys.unpress_all")
            .expect("binding reset");
        let callback = focused
            .find("self.app.on_focus_changed")
            .expect("client focus callback");
        assert!(raw < bindings && bindings < callback);

        let keyboard = source
            .split_once("WindowEvent::KeyboardInput")
            .expect("keyboard arm")
            .1
            .split_once("WindowEvent::MouseInput")
            .expect("end of keyboard arm")
            .0;
        let mouse = source
            .split_once("WindowEvent::MouseInput")
            .expect("mouse arm")
            .1
            .split_once("WindowEvent::MouseWheel")
            .expect("end of mouse arm")
            .0;
        let motion = source
            .split_once("fn device_event")
            .expect("device-event hook")
            .1
            .split_once("fn about_to_wait")
            .expect("end of device-event hook")
            .0;
        assert!(keyboard.contains("if self.focused"));
        assert!(mouse.contains("if self.focused"));
        assert!(motion.contains("if self.focused"));
    }

    /// The keyboard arm hands each key edge, after the app, to `input::apply_key_edge` and to
    /// nothing else, so the held keys and the bindings follow Windows' one key-up for both Shift
    /// keys in both versions (the rule itself is tested in `input.rs`; a key event cannot be built
    /// outside winit, so the wiring is read from the source).
    #[test]
    fn the_keyboard_arm_applies_key_edges_through_apply_key_edge() {
        let source = include_str!("shell.rs");
        let keyboard = source
            .split_once("WindowEvent::KeyboardInput")
            .expect("keyboard arm")
            .1
            .split_once("WindowEvent::MouseInput")
            .expect("end of keyboard arm")
            .0;
        let app = keyboard.find("self.app.on_key_event(").expect("app hook");
        let shell = keyboard
            .find("crate::input::apply_key_edge(")
            .expect("edge");
        assert!(app < shell, "{app} {shell}");
        assert_eq!(keyboard.matches("apply_key_edge(").count(), 1);
        assert!(!keyboard.contains(".on_key(") && !keyboard.contains(".set_state"));
    }

    /// The frame cap is app-owned because the live client can switch between the worldless
    /// 30-FPS menu cap and its current settings after the shell's startup settings were cloned.
    /// Keep this CPU-only source contract beside the other `Runner::draw` ordering control so a
    /// cached/static cap cannot silently replace the dynamic hook.
    #[test]
    fn runner_draw_uses_the_dynamic_app_frame_cap_before_waiting() {
        let source = include_str!("shell.rs");
        let draw = source
            .split_once("fn draw(&mut self)")
            .expect("Runner::draw")
            .1
            .split_once("fn apply_cursor")
            .expect("end of Runner::draw region")
            .0;
        let dynamic_cap = draw
            .find("self.app.effective_frame_cap(&self.settings, self.focused)")
            .expect("dynamic app frame-cap hook");
        let limiter = draw.find("self.limiter").expect("frame limiter receiver");
        assert!(limiter < dynamic_cap, "{limiter} {dynamic_cap}");
    }

    /// The monitor refresh rate reaches the app before the frame whose cap
    /// reads it, and every event that can move the window to another monitor or change its mode
    /// re-arms the check. Source-order, like the frame-cap contract above: a `Runner` needs a
    /// real window.
    #[test]
    fn the_monitor_refresh_is_reported_before_the_frame_and_rechecked_after_moves() {
        let source = include_str!("shell.rs");
        let draw = source
            .split_once("fn draw(&mut self)")
            .expect("Runner::draw")
            .1
            .split_once("fn apply_cursor")
            .expect("end of Runner::draw region")
            .0;
        let report = draw
            .find("self.report_monitor_refresh();")
            .expect("monitor report in draw");
        let frame = draw.find("self.app.frame").expect("render-frame call");
        let cap = draw
            .find("self.app.effective_frame_cap(&self.settings, self.focused)")
            .expect("dynamic app frame-cap hook");
        assert!(report < frame && report < cap, "{report} {frame} {cap}");
        let events = source
            .split_once("fn window_event(")
            .expect("window events")
            .1
            .split_once("WindowEvent::Focused(focused) =>")
            .expect("before the focus arm")
            .0;
        assert!(events.contains("WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged"));
        assert_eq!(events.matches("self.monitor_dirty = true;").count(), 2);
        assert!(draw.contains("!= fullscreen_before"));
    }

    /// A monitor that is gone has no size, rather than a panic: winit's own query would unwrap a
    /// failed `GetMonitorInfoW`.
    #[cfg(windows)]
    #[test]
    fn a_monitor_that_is_gone_has_no_size() {
        for handle in [0, 0x1234, -1] {
            assert_eq!(monitor_info::size(handle), None, "{handle}");
        }
    }

    /// The monitor's size reaches the app in the same report, before the first frame, and only
    /// when it changed: a window moved to a monitor of another size (or whose resolution changed)
    /// is news, one moved about on its own monitor is not.
    #[test]
    fn the_monitor_size_is_reported_with_the_refresh_rate_and_only_when_it_changes() {
        let source = include_str!("shell.rs");
        let report = source
            .split_once("fn report_monitor_refresh(&mut self)")
            .expect("the report")
            .1
            .split_once("fn should_stop")
            .expect("its end")
            .0;
        let size = report
            .find("self.app.monitor_size_changed(size);")
            .expect("the size report");
        let refresh = report
            .find("self.app.monitor_refresh_changed(refresh);")
            .expect("the refresh report");
        assert!(size < refresh);
        assert!(report.contains("newly_reported(&mut self.reported_monitor_size, size)"));
        // Coming back to the window asks again: the display settings may have changed.
        let focused = source
            .split_once("WindowEvent::Focused(focused) =>")
            .expect("the focus arm")
            .1
            .split_once("WindowEvent::KeyboardInput")
            .expect("its end")
            .0;
        assert!(focused.contains("if focused {\n                    self.monitor_dirty = true;"));

        let mut reported = None;
        let told: Vec<bool> = [
            Some((1920, 1080)),
            Some((1920, 1080)),
            Some((2560, 1440)),
            Some((2560, 1440)),
            None,
            None,
            Some((1920, 1080)),
        ]
        .into_iter()
        .map(|size: Option<(u32, u32)>| newly_reported(&mut reported, size))
        .collect();
        assert_eq!(told, [true, false, true, false, true, false, true]);
        assert_eq!(reported, Some(Some((1920, 1080))));
        assert!(
            newly_reported(&mut None, None::<(u32, u32)>),
            "a platform without monitors is told once too"
        );
    }

    /// `winit::event::KeyEvent` cannot be constructed outside the `winit` crate — its
    /// `platform_specific` field is `pub(crate)` there, not merely private to `mc-render` — so
    /// `on_key_event` cannot be driven with a synthetic event from this test module. What *is*
    /// provable without a real window is the reconciliation logic below, and (from
    /// `mc-client`'s side) everything downstream of the event once it has been unpacked into
    /// plain fields.
    #[test]
    fn fullscreen_is_only_reconciled_when_the_request_actually_changes() {
        assert_eq!(
            fullscreen_reconciliation(None, None),
            None,
            "no request at all is a no-op"
        );
        assert_eq!(
            fullscreen_reconciliation(None, Some(true)),
            Some(true),
            "the first request must always be applied"
        );
        assert_eq!(
            fullscreen_reconciliation(Some(true), Some(true)),
            None,
            "already applied — must not call set_fullscreen again every single frame"
        );
        assert_eq!(
            fullscreen_reconciliation(Some(true), Some(false)),
            Some(false),
            "a genuine change must still go through"
        );
        assert_eq!(
            fullscreen_reconciliation(Some(true), None),
            None,
            "the app withdrawing its opinion must not force windowed mode unasked"
        );
    }

    /// Borderless Fullscreen: the default request (borderless) decides exactly as
    /// [`fullscreen_reconciliation`] always did; turning the mod off asks for exclusive, and a
    /// change of kind re-applies only while the window is fullscreen.
    #[test]
    fn fullscreen_kind_is_borderless_by_default_and_reapplied_only_when_it_changes() {
        use FullscreenKind::{Borderless, Exclusive, Windowed};
        assert!(
            !Bare.wants_exclusive_fullscreen(),
            "apps default to borderless"
        );
        for applied in [None, Some(false), Some(true)] {
            for wants in [None, Some(false), Some(true)] {
                let expected = fullscreen_reconciliation(applied, wants).map(|want| {
                    if want {
                        Borderless
                    } else {
                        Windowed
                    }
                });
                assert_eq!(
                    fullscreen_change(applied, false, wants, false),
                    expected,
                    "{applied:?} {wants:?}"
                );
            }
        }
        assert_eq!(
            fullscreen_change(Some(false), false, Some(true), true),
            Some(Exclusive)
        );
        assert_eq!(
            fullscreen_change(Some(true), false, Some(true), true),
            Some(Exclusive),
            "borderless -> exclusive while fullscreen"
        );
        assert_eq!(
            fullscreen_change(Some(true), true, Some(true), false),
            Some(Borderless),
            "and back"
        );
        assert_eq!(fullscreen_change(Some(true), true, Some(true), true), None);
        assert_eq!(
            fullscreen_change(Some(false), false, Some(false), true),
            None,
            "windowed: a kind change waits for the next F11"
        );
        assert_eq!(
            fullscreen_change(Some(true), true, Some(false), true),
            Some(Windowed)
        );
        assert_eq!(fullscreen_change(Some(true), false, None, true), None);
    }

    /// Bug report: "on real fullscreen you should be able to alt+tab". java (LWJGL 2.9.4,
    /// `WindowsDisplay.appActivate`): losing focus in fullscreen minimises the window and resets
    /// the display mode; regaining it restores both. Here a focus loss suspends real fullscreen
    /// (borderless, minimised), the frames that follow keep it suspended whatever the app asks,
    /// and the first frame after the focus comes back switches to real fullscreen again.
    #[test]
    fn real_fullscreen_steps_aside_while_the_window_has_no_focus() {
        use FullscreenKind::{Borderless, Exclusive};
        // In real fullscreen; the app keeps asking for it throughout.
        let applied = Some(true);
        // Focus lost: the suspension applies the borderless kind at once.
        let suspend = fullscreen_change(applied, true, Some(true), false);
        assert_eq!(suspend, Some(Borderless), "the desktop's mode, not topmost");
        // Unfocused frames: nothing switches back behind the user's back.
        for _ in 0..3 {
            let exclusive = exclusive_wanted(true, true);
            assert_eq!(
                fullscreen_change(applied, false, Some(true), exclusive),
                None
            );
        }
        // Focus back: the next frame asks for real fullscreen again, and then stays.
        let exclusive = exclusive_wanted(true, false);
        assert_eq!(
            fullscreen_change(applied, false, Some(true), exclusive),
            Some(Exclusive)
        );
        assert_eq!(
            fullscreen_change(applied, true, Some(true), exclusive),
            None,
            "and stays there"
        );
        // Borderless and windowed never suspend: nothing to want.
        assert!(!exclusive_wanted(false, false));
        assert!(!exclusive_wanted(false, true));
    }

    /// Only a change into or out of real fullscreen switches the display mode, so only those
    /// wait for this desktop to have the input ([`apply_fullscreen`]).
    #[test]
    fn only_entering_or_leaving_real_fullscreen_switches_the_display_mode() {
        use FullscreenKind::{Borderless, Exclusive, Windowed};
        assert!(
            switches_display_mode(false, Exclusive),
            "into real fullscreen"
        );
        assert!(
            switches_display_mode(true, Borderless),
            "out, to borderless"
        );
        assert!(switches_display_mode(true, Windowed), "out, to a window");
        assert!(!switches_display_mode(false, Borderless));
        assert!(!switches_display_mode(false, Windowed));
        assert!(
            !switches_display_mode(true, Exclusive),
            "already in real fullscreen"
        );
    }

    /// The Graphics API's Auto goes by a start in borderless fullscreen without vsync: only
    /// there does the API decide whether frames go straight to the screen.
    #[test]
    fn auto_goes_by_a_start_in_borderless_fullscreen_without_vsync() {
        use PresentPreference::{Auto, Fifo, FifoRelaxed, Immediate, Mailbox};
        let request = |vsync, preference| PresentRequest {
            vsync,
            preference,
            frame_latency: 2,
        };
        let no_vsync = request(false, Auto);
        assert!(starts_borderless_without_vsync(Some(true), false, no_vsync));
        assert!(
            !starts_borderless_without_vsync(Some(true), true, no_vsync),
            "real fullscreen (Borderless Fullscreen off)"
        );
        assert!(
            !starts_borderless_without_vsync(Some(false), false, no_vsync),
            "a window"
        );
        assert!(
            !starts_borderless_without_vsync(None, false, no_vsync),
            "an app that does not say"
        );
        assert!(
            !starts_borderless_without_vsync(Some(true), false, request(true, Auto)),
            "vsync on"
        );
        assert!(
            starts_borderless_without_vsync(Some(true), false, request(true, Immediate)),
            "Immediate overrides enableVsync"
        );
        for preference in [Fifo, FifoRelaxed, Mailbox] {
            assert!(
                !starts_borderless_without_vsync(Some(true), false, request(false, preference)),
                "{preference:?} waits for the refresh"
            );
        }
    }

    /// After a refused change into real fullscreen ([`settle_refused_fullscreen`] has made the
    /// window borderless), the next frames ask for it again only when the refusal came from a
    /// missing input (it went away after the check), and then wait for the input. Refused with
    /// the input here, it is not asked again every frame.
    #[test]
    fn a_refused_real_fullscreen_is_asked_again_only_when_the_input_was_missing() {
        let next_frame = |has_input| {
            fullscreen_change(
                Some(true),
                exclusive_settled_after_refusal(true, has_input),
                Some(true),
                true,
            )
        };
        assert_eq!(next_frame(false), Some(FullscreenKind::Exclusive));
        assert_eq!(next_frame(true), None);
        // A refused exit asks for no real fullscreen either way.
        assert!(!exclusive_settled_after_refusal(false, true));
        assert!(!exclusive_settled_after_refusal(false, false));
    }

    /// Windows refuses a display-mode change to a desktop without the input, and winit panics on
    /// the refusal: a client started on a desktop nobody sees, with Borderless Fullscreen off,
    /// crashed at its first frame. [`apply_fullscreen`] waits for the input instead, so
    /// `on_input_desktop` must say no on such a desktop.
    #[cfg(windows)]
    #[test]
    fn a_desktop_nobody_sees_does_not_have_the_input() {
        use std::ffi::c_void;
        #[link(name = "user32")]
        extern "system" {
            fn CreateDesktopW(
                name: *const u16,
                device: *const u16,
                mode: *const c_void,
                flags: u32,
                access: u32,
                attributes: *const c_void,
            ) -> *mut c_void;
            fn SetThreadDesktop(desktop: *mut c_void) -> i32;
            fn CloseDesktop(desktop: *mut c_void) -> i32;
        }
        const GENERIC_ALL: u32 = 0x1000_0000;
        let name: Vec<u16> = format!("mc-render-test-{}", std::process::id())
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: a NUL-terminated name; null device, mode and attributes are the defaults.
        let desktop = unsafe {
            CreateDesktopW(
                name.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                GENERIC_ALL,
                std::ptr::null(),
            )
        };
        if desktop.is_null() {
            eprintln!(
                "SKIP: no desktop could be made here: {}",
                std::io::Error::last_os_error()
            );
            return;
        }
        let handle = desktop as usize;
        let has_input = std::thread::spawn(move || {
            // SAFETY: a new thread has no windows or hooks, so it may change its desktop.
            let moved = unsafe { SetThreadDesktop(handle as *mut c_void) } != 0;
            assert!(
                moved,
                "SetThreadDesktop: {}",
                std::io::Error::last_os_error()
            );
            os_cursor::on_input_desktop()
        })
        .join()
        .expect("the thread on the new desktop");
        // SAFETY: the only thread that used the desktop has ended.
        unsafe { CloseDesktop(desktop) };
        assert!(!has_input, "a desktop nobody sees has no input");
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> ClipRect {
        ClipRect {
            left,
            top,
            right,
            bottom,
        }
    }

    /// User reports: in borderless fullscreen with Raw Mouse Input off, a fast flick can leave
    /// the pointer on the next monitor, where the next click takes the focus away; and in real
    /// fullscreen the pointer must not leave the window, even in menus. java (LWJGL 2.9.4,
    /// `WindowsDisplay.updateClipping`) clips to the client area while
    /// `(fullscreen || grabbed) && focused`.
    #[test]
    fn the_clip_plan_follows_the_grab_and_real_fullscreen_only_while_focused() {
        use CursorMode::{Free, Grabbed};
        // Not focused: never the game's clip, whatever else.
        for applied in [None, Some(Free), Some(Grabbed)] {
            for os_pointer in [false, true] {
                for exclusive in [false, true] {
                    assert_eq!(
                        clip_plan(false, applied, os_pointer, exclusive),
                        ClipPlan::NotOurs
                    );
                }
            }
        }
        // Raw Mouse Input off in game: the client area, in every window mode.
        for exclusive in [false, true] {
            assert_eq!(
                clip_plan(true, Some(Grabbed), true, exclusive),
                ClipPlan::Client
            );
        }
        // Raw Mouse Input on in game: one pixel.
        for exclusive in [false, true] {
            assert_eq!(
                clip_plan(true, Some(Grabbed), false, exclusive),
                ClipPlan::Pixel
            );
        }
        // A free pointer: the client area in real fullscreen, else none of the game's.
        assert_eq!(clip_plan(true, Some(Free), false, true), ClipPlan::Client);
        assert_eq!(clip_plan(true, None, false, true), ClipPlan::Client);
        assert_eq!(clip_plan(true, Some(Free), false, false), ClipPlan::Free);
        assert_eq!(clip_plan(true, None, false, false), ClipPlan::Free);
    }

    /// The guard's decision against what the clip really is. The second monitor is to the right
    /// of a 2560x1440 one; the desktop (no clip) spans both.
    #[test]
    fn a_lost_stale_or_misplaced_clip_is_put_back_and_a_kept_one_is_left_alone() {
        let client = rect(0, 0, 2560, 1440);
        let desktop = rect(0, 0, 4480, 1440);
        let centre = rect(1280, 720, 1281, 721);
        // The OS-pointer look's clip, dropped by something else: put back.
        assert_eq!(
            clip_fix(ClipPlan::Client, desktop, client, Some(client)),
            ClipFix::Set(client)
        );
        assert_eq!(
            clip_fix(ClipPlan::Client, client, client, Some(client)),
            ClipFix::Keep
        );
        // A window that moved or resized (a fullscreen switch) needs its new client area.
        let windowed = rect(320, 180, 1174, 660);
        assert_eq!(
            clip_fix(ClipPlan::Client, windowed, client, Some(windowed)),
            ClipFix::Set(client)
        );
        // Raw input: any one-pixel clip inside the window is the grab's own.
        assert_eq!(
            clip_fix(ClipPlan::Pixel, rect(5, 7, 6, 8), client, None),
            ClipFix::Keep
        );
        // Gone, a one-pixel clip re-taken on the other monitor, or a bigger one: the centre.
        for found in [desktop, rect(3000, 700, 3001, 701), rect(0, 0, 100, 100)] {
            assert_eq!(
                clip_fix(ClipPlan::Pixel, found, client, Some(centre)),
                ClipFix::Set(centre),
                "{found:?}"
            );
        }
        // Free again: the game's own clip is given back, anyone else's is not touched.
        assert_eq!(
            clip_fix(ClipPlan::Free, client, client, Some(client)),
            ClipFix::Release
        );
        assert_eq!(
            clip_fix(ClipPlan::Free, desktop, client, Some(client)),
            ClipFix::Keep
        );
        assert_eq!(
            clip_fix(ClipPlan::Free, rect(10, 10, 20, 20), client, None),
            ClipFix::Keep
        );
        assert_eq!(
            clip_fix(ClipPlan::NotOurs, desktop, client, Some(client)),
            ClipFix::Keep
        );
        // The centre pixel is winit's own for a hidden grab.
        assert_eq!(
            rect(100, 50, 301, 151).centre_pixel(),
            rect(200, 100, 201, 101)
        );
    }

    #[test]
    fn the_clip_is_read_back_every_few_milliseconds_and_at_once_when_the_plan_changes() {
        let start = Instant::now();
        assert!(clip_check_due(None, start, false));
        assert!(!clip_check_due(Some(start), start, false));
        assert!(clip_check_due(Some(start), start, true));
        assert!(!clip_check_due(
            Some(start),
            start + CLIP_CHECK_INTERVAL - Duration::from_micros(1),
            false
        ));
        assert!(clip_check_due(
            Some(start),
            start + CLIP_CHECK_INTERVAL,
            false
        ));
    }

    #[test]
    fn exclusive_fullscreen_keeps_the_monitor_size_and_its_refresh_rate() {
        let size = PhysicalSize::new(1920, 1080);
        let modes = [
            (PhysicalSize::new(1280, 720), 32, 360_000),
            (size, 32, 60_000),
            (size, 32, 360_000),
            (size, 16, 360_000),
            (size, 32, 240_000),
        ];
        assert_eq!(
            pick_video_mode(&modes, size, Some(240_000)),
            Some(4),
            "the current refresh rate wins"
        );
        assert_eq!(
            pick_video_mode(&modes, size, Some(360_000)),
            Some(2),
            "then the deepest colour"
        );
        assert_eq!(
            pick_video_mode(&modes, size, None),
            Some(2),
            "unknown current rate: the highest refresh, then depth"
        );
        assert_eq!(pick_video_mode(&modes, size, Some(144_000)), Some(2));
        assert_eq!(
            pick_video_mode(&modes, PhysicalSize::new(800, 600), None),
            None,
            "no mode at the monitor's size: the caller falls back to borderless"
        );
    }

    /// Source-order contracts for C1-10 and PRESENT-7 inside `Runner::draw`, in the style of the
    /// other draw-ordering tests here (a real `Runner` needs a window and a GPU):
    /// * the present request is applied after the app's frame and before acquisition, because
    ///   `Surface::configure` panics while a surface texture is alive;
    /// * a failed acquisition flushes the staged writes and still runs the dynamic frame cap.
    #[test]
    fn present_options_apply_before_acquire_and_failed_acquire_still_paces() {
        let source = include_str!("shell.rs");
        let draw = source
            .split_once("fn draw(&mut self)")
            .expect("Runner::draw")
            .1
            .split_once("fn apply_cursor")
            .expect("end of Runner::draw region")
            .0;
        let frame = draw.find("self.app.frame").expect("render-frame call");
        let wants = draw
            .find("self.app.wants_present()")
            .expect("present request polled per frame");
        let acquire = draw.find("state.gpu.acquire()").expect("acquire call");
        assert!(
            frame < wants && wants < acquire,
            "{frame} {wants} {acquire}"
        );

        let skipped = draw
            .split_once("Err(RenderError::FrameUnavailable) =>")
            .expect("failed-acquire arm")
            .1
            .split_once("Err(e) =>")
            .expect("end of failed-acquire arm")
            .0;
        let flush = skipped
            .find("flush_staged_writes()")
            .expect("staged writes are flushed");
        let cap = skipped
            .find("self.app.effective_frame_cap(&self.settings, self.focused)")
            .expect("a skipped frame is still paced by the dynamic cap");
        assert!(flush < cap);
        assert!(skipped.contains("self.limiter"));
    }

    /// C1-10: the in-game VSync toggle reaches the swap chain, and an unchanged request does not
    /// reconfigure (each configure drains the GPU).
    #[test]
    fn present_request_is_only_reconciled_when_it_actually_changes() {
        let startup = PresentRequest::from_settings(&GameSettings::default());
        assert_eq!(
            startup,
            PresentRequest {
                vsync: false,
                preference: PresentPreference::Auto,
                frame_latency: crate::context::DEFAULT_FRAME_LATENCY,
            },
            "a new player's settings: VSync off, auto mode, the latency the window always had"
        );
        assert_eq!(present_reconciliation(Some(startup), None), None);
        assert_eq!(
            present_reconciliation(Some(startup), Some(startup)),
            None,
            "an unchanged request is a comparison, not a reconfigure"
        );
        let vsync_on = PresentRequest {
            vsync: true,
            ..startup
        };
        assert_eq!(
            present_reconciliation(Some(startup), Some(vsync_on)),
            Some(vsync_on),
            "the in-game VSync button must reach the swap chain without a restart"
        );
        let low_latency = PresentRequest {
            frame_latency: 1,
            ..vsync_on
        };
        assert_eq!(
            present_reconciliation(Some(vsync_on), Some(low_latency)),
            Some(low_latency)
        );
        assert_eq!(present_reconciliation(None, Some(startup)), Some(startup));
    }

    /// `MouseHelper.ungrabMouseCursor` uses integer division of the physical Display width and
    /// height before it calls `Mouse.setGrabbed(false)`.  The odd and maximal controls prevent a
    /// tempting logical-pixel or rounding-up replacement from silently changing that target.
    /// LWJGL's `y` counts from the bottom (`WindowsDisplay.setCursorPosition` warps to
    /// `rect.bottom - 1 - y`), so an even height lands one row above `height / 2`.
    #[test]
    fn ungrabbing_recentes_the_cursor_at_the_java_physical_pixel_centre() {
        assert_eq!(
            cursor_centre(PhysicalSize::new(854, 480)),
            PhysicalPosition::new(427, 239),
            "LWJGL's (427, 240) from the bottom is row 480 - 1 - 240 from the top"
        );
        assert_eq!(
            cursor_centre(PhysicalSize::new(855, 481)),
            PhysicalPosition::new(427, 240),
            "Java integer division floors an odd physical window size"
        );
        assert_eq!(
            cursor_centre(PhysicalSize::new(u32::MAX, u32::MAX)),
            PhysicalPosition::new(i32::MAX, i32::MAX),
            "the conversion remains representable for every winit physical size"
        );
    }

    /// `FrameCtx` grew a field. It is constructed in exactly one place (`Runner::draw`), so this
    /// pins that the *shell* is the only owner of that invariant and that the field really is
    /// the live list rather than a copy.
    #[test]
    fn frame_ctx_carries_the_live_phase_list() {
        let mut phases = PhaseList::new();
        phases.insert(crate::PhaseOrder::UI, Box::new(CountingPhase));
        assert_eq!(phases.len(), 1);
        // Handing it out mutably is the whole point: a caller can clear and rebuild.
        let borrowed: &mut PhaseList = &mut phases;
        borrowed.clear();
        assert!(phases.is_empty());
    }

    /// T3.1. The exact decision `Runner::draw` makes, pinned.
    ///
    /// **Control** — the first assertion is the one that fails under the old behaviour: it
    /// returned `None` whenever `enable_vsync` was set, whatever `maxFps` said. If this change
    /// did nothing, `frame_cap` would still answer `None` there and this test would fail on its
    /// first line.
    #[test]
    fn max_fps_is_honoured_with_vsync_on() {
        let capped = GameSettings {
            enable_vsync: true,
            limit_framerate: 120,
            ..GameSettings::default()
        };
        assert_eq!(
            frame_cap(&capped),
            Some(120),
            "vanilla runs Display.sync and vsync together; maxFps:120 must not be silently ignored"
        );

        // ...and the same setting with vsync off, which always worked, must be unchanged.
        assert_eq!(
            frame_cap(&GameSettings {
                enable_vsync: false,
                ..capped.clone()
            }),
            Some(120),
        );

        // maxFps:260 is vanilla's "unlimited" sentinel and stays unlimited with vsync either way.
        for vsync in [true, false] {
            assert_eq!(
                frame_cap(&GameSettings {
                    enable_vsync: vsync,
                    limit_framerate: crate::settings::FRAMERATE_UNLIMITED,
                    ..GameSettings::default()
                }),
                None,
                "maxFps:260 is unlimited (vsync = {vsync})"
            );
        }
    }

    /// The other half of T3.1: that the cap `frame_cap` returns actually paces the loop when
    /// vsync is on. `frame_cap` alone only proves the decision; this proves the limiter acts on it.
    ///
    /// Only a lower bound is asserted, for the same reason
    /// `frame_limiter_paces_to_the_requested_rate` does: an overloaded machine may be slower, but
    /// the limiter must never run *faster* than the cap. Under the old behaviour this loop
    /// returned essentially instantly, which is roughly two orders of magnitude below the bound.
    #[test]
    fn the_limiter_actually_paces_the_loop_with_vsync_on() {
        let settings = GameSettings {
            enable_vsync: true,
            limit_framerate: 120,
            ..GameSettings::default()
        };
        let mut limiter = FrameLimiter::new();
        const FRAMES: u32 = 24;
        let start = Instant::now();
        for _ in 0..FRAMES {
            limiter.wait(frame_cap(&settings));
        }
        let elapsed = start.elapsed().as_secs_f64();
        let expected = f64::from(FRAMES) / 120.0;
        assert!(
            elapsed >= expected * 0.9,
            "{FRAMES} frames capped at 120 fps with vsync on took {elapsed:.4}s, \
             expected ~{expected:.4}s — the limiter is being skipped"
        );
    }

    struct CountingPhase;
    impl crate::RenderPhase for CountingPhase {
        fn record(
            &mut self,
            _: &Gpu,
            _: &mut wgpu::CommandEncoder,
            _: &wgpu::TextureView,
            _: &Camera,
        ) {
        }
        fn name(&self) -> &'static str {
            "counting"
        }
    }

    // ---- The Windows key traps the pointer -------------

    /// The shell's cursor bookkeeping (`Live::applied_cursor`, `applied_os_pointer`,
    /// `regrab_centre`) driven through the real [`cursor_plan`] and [`focus_loss_releases`],
    /// exactly as `apply_cursor` and the `Focused` arm update it, minus the window calls.
    #[derive(Debug, Default)]
    struct PointerModel {
        applied: Option<CursorMode>,
        os_pointer: bool,
        regrab_centre: bool,
        /// Every plan that changed something, plus `"release"` for a focus-loss release.
        log: Vec<String>,
    }

    impl PointerModel {
        /// `WindowEvent::Focused(false)`: `InputState::on_focus`, then the release.
        fn focus_lost(&mut self, input: &mut InputState) {
            input.on_focus(false);
            if focus_loss_releases(self.applied, self.os_pointer) {
                self.applied = Some(CursorMode::Free);
                self.os_pointer = false;
                self.regrab_centre = true;
                self.log.push("release".into());
            }
        }

        /// One frame: the client asks for its mode (`reconcile_cursor_grab`), then `apply_cursor`.
        fn frame(&mut self, input: &mut InputState, wants: CursorMode) -> CursorPlan {
            input.request_cursor(wants);
            let requested = input.cursor_mode().expect("requested");
            let recentre = input.take_cursor_recentre();
            let plan = cursor_plan(
                requested,
                input.focused(),
                self.applied,
                recentre,
                self.regrab_centre,
            );
            match plan {
                CursorPlan::Keep => {}
                CursorPlan::Grab { .. } => {
                    self.regrab_centre = false;
                    self.applied = Some(CursorMode::Grabbed);
                }
                CursorPlan::Free { .. } => self.applied = Some(CursorMode::Free),
            }
            if plan != CursorPlan::Keep {
                self.log.push(format!("{plan:?}"));
            }
            plan
        }
    }

    /// LWJGL's `shouldGrab()`: the OS pointer follows the request only while focused.
    #[test]
    fn the_os_pointer_follows_the_request_only_while_focused() {
        use CursorMode::{Free, Grabbed};
        let centre = cfg!(windows);
        // Focused: the request, with no centring unless a focus loss released the grab.
        assert_eq!(
            cursor_plan(Grabbed, true, None, false, false),
            CursorPlan::Grab {
                centre_first: false
            }
        );
        assert_eq!(
            cursor_plan(Grabbed, true, Some(Free), false, true),
            CursorPlan::Grab {
                centre_first: centre
            }
        );
        assert_eq!(
            cursor_plan(Grabbed, true, Some(Grabbed), false, false),
            CursorPlan::Keep
        );
        assert_eq!(
            cursor_plan(Free, true, Some(Grabbed), true, false),
            CursorPlan::Free { recentre: true }
        );
        assert_eq!(
            cursor_plan(Free, true, Some(Free), false, true),
            CursorPlan::Keep
        );
        // Unfocused: free, whatever the game asks for, and never re-centred.
        for requested in [Grabbed, Free] {
            assert_eq!(
                cursor_plan(requested, false, Some(Free), true, true),
                CursorPlan::Keep,
                "{requested:?}"
            );
            assert_eq!(
                cursor_plan(requested, false, Some(Grabbed), true, false),
                CursorPlan::Free { recentre: false },
                "{requested:?}"
            );
        }
        // Only a grab (the game's, or Raw Mouse Input off's confinement) is given back.
        assert!(focus_loss_releases(Some(Grabbed), false));
        assert!(focus_loss_releases(Some(Free), true));
        assert!(!focus_loss_releases(Some(Free), false));
        assert!(!focus_loss_releases(None, false));
    }

    /// The bug report, step by step: in game, the Windows key (focus lost), the 500 ms pause
    /// menu, back to the game. The pointer is free from the focus loss on although the client
    /// keeps asking for the grab, stays free over the pause menu, and is grabbed again (centred
    /// first) only when the game is back in play. With `pauseOnLostFocus:false` refocusing grabs
    /// at once. The negative control replays the same frames through the old rule ("apply the
    /// request", no focus-loss release): the grab is kept for every unfocused frame and only the
    /// pause menu releases it, which winit cannot do for an inactive window (see
    /// `winit_keeps_an_inactive_windows_clip_and_the_focus_loss_release_frees_it`).
    #[test]
    fn the_windows_key_frees_the_pointer_and_only_the_game_grabs_it_again() {
        use CursorMode::{Free, Grabbed};
        let centre = cfg!(windows);
        let mut input = InputState::new();
        input.set_window_size(1920, 1080);
        input.on_focus(true);
        let mut model = PointerModel::default();
        // Title screen, then in game.
        model.frame(&mut input, Free);
        model.frame(&mut input, Grabbed);
        assert_eq!(model.applied, Some(Grabbed));
        model.log.clear();

        // The Windows key: the Start menu takes focus. The client still asks for the grab every
        // frame (`reconcile_cursor_grab`); the pointer stays the desktop's.
        model.focus_lost(&mut input);
        for _ in 0..30 {
            assert_eq!(model.frame(&mut input, Grabbed), CursorPlan::Keep);
        }
        assert_eq!(model.applied, Some(Free));
        // 500 ms later the pause menu opens: nothing to do, and no warp while unfocused.
        assert_eq!(model.frame(&mut input, Free), CursorPlan::Keep);
        assert_eq!(model.log, ["release"]);

        // Back to the game: the pause menu keeps the pointer free...
        input.on_focus(true);
        assert_eq!(model.frame(&mut input, Free), CursorPlan::Keep);
        // ...until Back to Game grabs it, centred first.
        assert_eq!(
            model.frame(&mut input, Grabbed),
            CursorPlan::Grab {
                centre_first: centre
            }
        );
        // An ordinary screen close later grabs where the pointer is, as before.
        model.frame(&mut input, Free);
        assert_eq!(
            model.frame(&mut input, Grabbed),
            CursorPlan::Grab {
                centre_first: false
            }
        );

        // `pauseOnLostFocus:false`: no menu, so refocusing grabs straight away.
        model.focus_lost(&mut input);
        assert_eq!(model.frame(&mut input, Grabbed), CursorPlan::Keep);
        input.on_focus(true);
        assert_eq!(
            model.frame(&mut input, Grabbed),
            CursorPlan::Grab {
                centre_first: centre
            }
        );

        // A focus loss on the title screen gives nothing back: there is no grab.
        model.frame(&mut input, Free);
        model.log.clear();
        model.focus_lost(&mut input);
        assert!(model.log.is_empty(), "{:?}", model.log);
        input.on_focus(true);

        // Raw Mouse Input off holds a confinement even with the game's grab released.
        model.os_pointer = true;
        model.focus_lost(&mut input);
        assert_eq!(model.log, ["release"]);
        assert!(!model.os_pointer);

        // Negative control: the old rule on the same report.
        let mut input = InputState::new();
        input.on_focus(true);
        let mut applied = None;
        let mut old_frame = |input: &mut InputState, wants: CursorMode| {
            input.request_cursor(wants);
            let mode = input.cursor_mode().expect("requested");
            let recentre = input.take_cursor_recentre();
            let changed = applied != Some(mode) || recentre;
            applied = Some(mode);
            changed.then_some(mode)
        };
        old_frame(&mut input, Grabbed);
        input.on_focus(false);
        let unfocused: Vec<_> = (0..30).map(|_| old_frame(&mut input, Grabbed)).collect();
        assert!(
            unfocused.iter().all(Option::is_none),
            "the old rule never releases while the game asks for the grab"
        );
        assert_eq!(
            old_frame(&mut input, Free),
            Some(Free),
            "only the pause menu released it, through winit, while the window was inactive"
        );
    }

    /// The root cause on this PC, through a real window: winit 0.30 cannot release the pointer of
    /// an inactive window on Windows (`refresh_os_cursor` changes the clip only for the active
    /// window), so a one-pixel clip like `Locked`'s survives `set_cursor_grab(None)`. The focus
    /// loss release frees it.
    ///
    /// Ignored by default: it opens a hidden window and clips the desktop pointer to one pixel
    /// for a few milliseconds (a guard always releases it). Run it on its own, with nobody at
    /// the mouse:
    /// `cargo test -p mc-render --lib winit_keeps_an_inactive -- --ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore = "opens a real window and briefly clips the desktop pointer"]
    fn winit_keeps_an_inactive_windows_clip_and_the_focus_loss_release_frees_it() {
        use winit::platform::pump_events::EventLoopExtPumpEvents;
        use winit::platform::windows::EventLoopBuilderExtWindows;

        /// Opens one hidden, inactive window: never the active one, like the game behind the
        /// Start menu.
        struct Opener(Option<Window>);
        impl ApplicationHandler for Opener {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                if self.0.is_none() {
                    let attrs = Window::default_attributes()
                        .with_visible(false)
                        .with_active(false)
                        .with_inner_size(PhysicalSize::new(320_u32, 240_u32));
                    self.0 = Some(event_loop.create_window(attrs).expect("a window"));
                }
            }
            fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
        }
        /// Whatever happens, the pointer is free again afterwards.
        struct Unclip;
        impl Drop for Unclip {
            fn drop(&mut self) {
                os_cursor::release_clip();
            }
        }

        let free = os_cursor::clip().expect("GetClipCursor");
        if free.right - free.left < 640 || free.bottom - free.top < 480 {
            eprintln!("skip: another application holds a cursor clip ({free:?})");
            return;
        }
        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        let mut event_loop = builder.build().expect("an event loop");
        let mut opener = Opener(None);
        for _ in 0..10 {
            let _ = event_loop.pump_app_events(Some(std::time::Duration::ZERO), &mut opener);
            if opener.0.is_some() {
                break;
            }
        }
        let window = opener.0.as_ref().expect("resumed opened the window");
        let _unclip = Unclip;
        let origin = window.inner_position().expect("the client origin");
        let pin = os_cursor::Rect {
            left: origin.x + 160,
            top: origin.y + 120,
            right: origin.x + 161,
            bottom: origin.y + 121,
        };

        // What the grab left behind while the window was active: a one-pixel clip.
        assert!(os_cursor::set_clip(pin), "ClipCursor");
        assert_eq!(os_cursor::clip(), Some(pin));
        // Negative control: the old release (winit only) from an inactive window keeps it.
        let _ = window.set_cursor_grab(CursorGrabMode::None);
        window.set_cursor_visible(true);
        assert_eq!(
            os_cursor::clip(),
            Some(pin),
            "winit released the clip of an inactive window after all"
        );
        // A focus loss with no grab of ours leaves someone else's clip alone.
        let (mut applied, mut os_pointer) = (Some(CursorMode::Free), false);
        assert!(!release_grab_on_focus_loss(
            window,
            &mut applied,
            &mut os_pointer
        ));
        assert_eq!(os_cursor::clip(), Some(pin));
        // The fix: the focus-loss release with the game's grab applied frees the pointer.
        let mut applied = Some(CursorMode::Grabbed);
        assert!(release_grab_on_focus_loss(
            window,
            &mut applied,
            &mut os_pointer
        ));
        assert_eq!(applied, Some(CursorMode::Free));
        assert_eq!(
            os_cursor::clip(),
            Some(free),
            "the pointer is the desktop's again"
        );
    }

    /// A `PresentThread` whose thread answers every command with `answer` and
    /// counts the commands in `sent`: the protocol's bookkeeping without a GPU or a window.
    fn fake_present_thread(
        answer: fn(&PresentCmd) -> Acquired,
        sent: Arc<std::sync::atomic::AtomicUsize>,
    ) -> PresentThread {
        let (cmd, commands) = std::sync::mpsc::channel::<PresentCmd>();
        let (answers, ready) = std::sync::mpsc::sync_channel::<Answer>(2);
        let join = std::thread::spawn(move || {
            while let Ok(command) = commands.recv() {
                if matches!(command, PresentCmd::Exit) {
                    break;
                }
                sent.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let reply = Answer {
                    next: answer(&command),
                    presented: None,
                    busy: Duration::ZERO,
                    blocked: Duration::ZERO,
                    answered: Instant::now(),
                    queue_error: None,
                    skipped: false,
                };
                if answers.send(reply).is_err() {
                    break;
                }
            }
        });
        PresentThread {
            cmd,
            ready,
            early_answer: None,
            alarm: None,
            outstanding: false,
            in_flight: 0,
            holds_image: false,
            lost_image: false,
            image_ok: false,
            skipped: 0,
            queue: false,
            last_answered: None,
            dead: false,
            join: Some(join),
            handed_at: None,
            busy_mean: None,
            lead_mean: None,
            pace_correction: 0.0,
            pacing: false,
            gpu_bound: None,
            refresh_wait: false,
        }
    }

    /// With long frames, the time to read input comes shortly before the image is expected; an
    /// image that comes earlier ends the wait and is still the next frame's.
    #[test]
    fn input_is_read_shortly_before_the_image_is_expected() {
        let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut thread = fake_present_thread(|_| Acquired::Unavailable, sent);
        let Some(alarm) = crate::alarm::Alarm::new() else {
            return;
        };
        thread.alarm = Some(alarm.clone());
        thread.pacing = true;
        thread.outstanding = true;
        thread.busy_mean = Some(0.030);
        thread.lead_mean = Some(0.002);
        let (answers, ready) = std::sync::mpsc::sync_channel::<Answer>(2);
        thread.ready = ready;

        // A GPU that keeps up: the wait stays where it was.
        let started = Instant::now();
        thread.handed_at = Some(started);
        thread.pace();
        assert!(started.elapsed() < Duration::from_millis(10));

        // A slow GPU: the usual lead and the margin before the image.
        thread.gpu_bound = Some(GpuBoundGate {
            on: true,
            ..GpuBoundGate::default()
        });
        let started = Instant::now();
        thread.handed_at = Some(started);
        thread.pace();
        assert!(started.elapsed() >= Duration::from_micros(27_500));
        assert!(thread.early_answer.is_none());

        // The answer comes early.
        thread.busy_mean = Some(0.090);
        let started = Instant::now();
        thread.handed_at = Some(started);
        let answering = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            let reply = Answer {
                next: Acquired::Unavailable,
                presented: None,
                busy: Duration::from_millis(7),
                blocked: Duration::ZERO,
                answered: Instant::now(),
                queue_error: None,
                skipped: false,
            };
            answers.send(reply).expect("the main thread listens");
            alarm.ring();
            answers
        });
        thread.pace();
        assert!(started.elapsed() < Duration::from_millis(80));
        let _answers = answering.join().expect("the answering thread");
        let answer = thread.answer_within(Duration::ZERO).expect("not lost");
        assert_eq!(answer.busy, Duration::from_millis(7));
        thread.outstanding = false;
    }

    /// The GPU-bound gate switches only after a full run of frames past its line, holds between
    /// the two lines, and a run broken by one frame starts over.
    #[test]
    fn gpu_bound_gate_switches_after_a_full_run_past_each_line() {
        let ms = |value: f64| Duration::from_secs_f64(value * 1e-3);
        let mut gate = GpuBoundGate::default();
        // A GPU that keeps up, then a load between the lines: off.
        for blocked in [0.05, 0.8] {
            for _ in 0..1000 {
                assert_eq!(gate.observe(ms(blocked)), None);
            }
        }
        assert!(!gate.on);
        // GPU-bound: on, after at least a run of FRAMES frames.
        let frames = (1..=1000u32)
            .find(|_| gate.observe(ms(2.0)).is_some())
            .expect("switches on");
        assert!(gate.on);
        assert!(frames >= GpuBoundGate::FRAMES, "{frames}");
        // Between the lines, and one fast frame in a slow run: stays on.
        for (blocked, frames) in [(0.8, 1000), (2.0, 1000), (0.0, 1), (2.0, 1000)] {
            for _ in 0..frames {
                assert_eq!(gate.observe(ms(blocked)), None);
            }
        }
        assert!(gate.on);
        // Off only after a full run below LEAVE: a run broken by one slow frame starts over.
        let mut broken = false;
        let mut frames = 0u32;
        let switched = loop {
            frames += 1;
            assert!(frames < 2000, "never switched off");
            let blocked = if !broken && gate.run == GpuBoundGate::FRAMES - 1 {
                broken = true;
                ms(20.0)
            } else {
                Duration::ZERO
            };
            if let Some(on) = gate.observe(blocked) {
                break on;
            }
        };
        assert!(broken && !switched && !gate.on);
        assert!(frames > 2 * GpuBoundGate::FRAMES, "{frames}");
        assert_eq!(gate.switches, 2);
    }

    /// Frames take the image path only with the gate on, never while the swap chain waits for the
    /// refresh (whose waits are not counted, and which starts the gate over).
    #[test]
    fn gpu_bound_frames_need_the_gate_and_no_refresh_wait() {
        let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut thread = fake_present_thread(|_| Acquired::Unavailable, sent);
        let slow = Duration::from_millis(3);
        // The switch off: no gate.
        for _ in 0..200 {
            thread.observe_blocked(slow);
        }
        assert!(!thread.gpu_bound_frame(false));
        thread.gpu_bound = Some(GpuBoundGate::default());
        assert!(!thread.gpu_bound_frame(true));
        for _ in 0..200 {
            thread.observe_blocked(slow);
        }
        assert!(
            !thread.gpu_bound_frame(false),
            "refresh waits are not counted"
        );
        for _ in 0..200 {
            thread.observe_blocked(slow);
        }
        assert!(thread.gpu_bound_frame(false));
        assert!(!thread.gpu_bound_frame(true));
        assert!(!thread.gpu_bound_frame(false), "the gate started over");
        assert_eq!(thread.gpu_bound.as_ref().map(|gate| gate.switches), Some(2));
    }

    #[test]
    fn only_vsync_modes_wait_for_the_refresh() {
        use wgpu::PresentMode as M;
        for (mode, waits) in [
            (M::Fifo, true),
            (M::FifoRelaxed, true),
            (M::AutoVsync, true),
            (M::Immediate, false),
            (M::Mailbox, false),
            (M::AutoNoVsync, false),
        ] {
            assert_eq!(present_mode_waits_for_refresh(mode), waits, "{mode:?}");
        }
    }

    /// A configure point takes the present thread's image back only
    /// when a configure follows or an image is already lost, and every image `quiesce` drops
    /// stays marked lost until a configure gives it back. (An image answer to a present needs a
    /// window: `reconfigure_points_keep_every_swap_chain_image` covers that one.)
    #[test]
    fn the_present_thread_gives_its_image_back_only_for_a_configure() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let sent = Arc::new(AtomicUsize::new(0));
        let mut thread = fake_present_thread(|_| Acquired::Unavailable, Arc::clone(&sent));
        // After a hand-off the thread keeps the next image.
        thread.holds_image = true;
        assert!(take_back_image(Some(&mut thread), false));
        assert_eq!(
            sent.load(Ordering::SeqCst),
            0,
            "no configure: the thread keeps its image"
        );
        assert!(thread.holds_image && !thread.lost_image);

        assert!(take_back_image(Some(&mut thread), true));
        assert_eq!(
            sent.load(Ordering::SeqCst),
            1,
            "released before the configure"
        );
        assert!(!thread.holds_image, "nothing kept");
        assert!(
            thread.lost_image,
            "the released image is lost until a configure"
        );

        // An image already lost: the next configure point takes back even for no change of its
        // own (and then configures; see `settle_lost_image`).
        thread.holds_image = true;
        assert!(take_back_image(Some(&mut thread), false));
        assert_eq!(sent.load(Ordering::SeqCst), 2);

        let Ok(mut gpu) = Gpu::headless(32, 32, crate::GpuOptions::default()) else {
            eprintln!("no GPU adapter; skipped");
            return;
        };
        // No swap chain to configure (headless here, minimised in a window): still owed.
        settle_lost_image(&mut gpu, Some(&mut thread), false);
        assert!(thread.lost_image, "not configured: still lost");
        settle_lost_image(&mut gpu, Some(&mut thread), true);
        assert!(!thread.lost_image, "a configure gives every image back");

        // Nothing kept or outstanding, or an answer without an image: nothing is dropped.
        assert!(thread.quiesce());
        assert!(thread.cmd.send(PresentCmd::Acquire).is_ok());
        thread.outstanding = true;
        assert!(thread.quiesce());
        assert!(!thread.lost_image);
        assert_eq!(sent.load(Ordering::SeqCst), 3);
        // Serial presenting: nothing to take back.
        assert!(take_back_image(None, true));
    }

    /// In a real window, with the pipelined present thread (#14
    /// step 1a): same-size resizes, 0×0 and back, and present requests that resolve to the
    /// configured mode and latency keep every frame presenting, and a real resize still
    /// configures. The negative control is the order these took before (take the image back,
    /// then a resize that configures nothing): after a few such drops no frame is presented at
    /// all, and one configure (`settle_lost_image`) gives every image back.
    ///
    /// Ignored by default: it opens a small window (not activated) and presents to it for a few
    /// seconds; `MC_GPU_ADAPTER` picks the GPU. Run it on its own:
    /// `cargo test -p mc-render --lib reconfigure_points_keep -- --ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore = "opens a real window and presents to it"]
    fn reconfigure_points_keep_every_swap_chain_image() {
        use winit::platform::pump_events::EventLoopExtPumpEvents;
        use winit::platform::windows::EventLoopBuilderExtWindows;

        struct Opener(Option<Arc<Window>>);
        impl ApplicationHandler for Opener {
            fn resumed(&mut self, event_loop: &ActiveEventLoop) {
                if self.0.is_none() {
                    let attrs = Window::default_attributes()
                        .with_active(false)
                        .with_inner_size(PhysicalSize::new(320_u32, 240_u32));
                    let window = event_loop.create_window(attrs).expect("a window");
                    self.0 = Some(Arc::new(window));
                }
            }
            fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
        }

        /// `frames` iterations of the image path (`take_frame`, a clear, `present`), pumping
        /// the window's messages before each as the event loop does: the frames presented.
        fn run(
            pump: &mut dyn FnMut(),
            gpu: &mut Gpu,
            thread: &mut PresentThread,
            latency: &mut InputToPresent,
            frames: u32,
        ) -> u32 {
            let mut presented = 0;
            for _ in 0..frames {
                pump();
                let started = Instant::now();
                if let Ok(frame) = thread.take_frame(gpu, latency, Duration::ZERO) {
                    let mut enc = gpu.device.create_command_encoder(&Default::default());
                    drop(gpu.begin_clear_color_pass(&mut enc, frame.view(), wgpu::Color::BLUE));
                    let _ = gpu.submit_frame(enc.finish());
                    thread.present(frame, None, started, gpu);
                    presented += 1;
                }
            }
            presented
        }

        /// `quiesce`, retried while the thread is still in a (timing-out) acquire.
        fn quiesce(pump: &mut dyn FnMut(), thread: &mut PresentThread) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !thread.quiesce() {
                assert!(
                    Instant::now() < deadline,
                    "the present thread never answered"
                );
                pump();
            }
        }

        let mut builder = EventLoop::builder();
        builder.with_any_thread(true);
        let mut event_loop = builder.build().expect("an event loop");
        let mut opener = Opener(None);
        for _ in 0..10 {
            let _ = event_loop.pump_app_events(Some(Duration::ZERO), &mut opener);
            if opener.0.is_some() {
                break;
            }
        }
        let window = opener.0.clone().expect("resumed opened the window");
        let mut pump = || {
            let _ = event_loop.pump_app_events(Some(Duration::ZERO), &mut opener);
        };
        let options = crate::GpuOptions {
            vsync: false,
            sample_count: 1,
            low_power: false,
        };
        // An explicit mode, so a VSync change resolves to the same one.
        let mut gpu =
            Gpu::for_window_with(Arc::clone(&window), options, PresentPreference::Immediate)
                .expect("a GPU for the window");
        let surface = gpu.shared_surface().expect("a window surface");
        let mut thread = PresentThread::spawn(
            surface,
            gpu.device.clone(),
            gpu.queue.ungated().clone(),
            gpu.frame_pipe(),
            Arc::clone(&window),
        )
        .expect("the present thread");
        let mut latency = InputToPresent::new();
        let (width, height) = (gpu.config.width, gpu.config.height);
        let mode = gpu.present_mode();
        eprintln!(
            "{:?} at {width}x{height}, {mode:?}",
            gpu.adapter_info().name
        );

        let presented = run(&mut pump, &mut gpu, &mut thread, &mut latency, 40);
        assert!(presented >= 30, "the window presents: {presented} of 40");
        for i in 0..4 {
            let same = resize_swap_chain(&mut gpu, Some(&mut thread), width, height);
            assert_eq!(same, Some(false), "a repeated size rebuilds nothing");
            let presented = run(&mut pump, &mut gpu, &mut thread, &mut latency, 20);
            assert!(
                presented >= 18,
                "after same-size resize {i}: {presented} of 20"
            );
        }
        assert_eq!(
            resize_swap_chain(&mut gpu, Some(&mut thread), 0, 0),
            Some(false)
        );
        let _ = run(&mut pump, &mut gpu, &mut thread, &mut latency, 5);
        let back = resize_swap_chain(&mut gpu, Some(&mut thread), width, height);
        assert_eq!(back, Some(false));
        let presented = run(&mut pump, &mut gpu, &mut thread, &mut latency, 20);
        assert!(presented >= 18, "after 0x0 and back: {presented} of 20");
        let explicit = |vsync, frame_latency| PresentRequest {
            vsync,
            preference: PresentPreference::Immediate,
            frame_latency,
        };
        let requests = [explicit(false, 0), explicit(true, 0), explicit(true, 2)];
        for (i, want) in requests.into_iter().enumerate() {
            let applied = apply_present_request(&mut gpu, Some(&mut thread), want);
            assert_eq!(
                applied,
                Some(mode),
                "request {i} resolves to the configured mode"
            );
            let presented = run(&mut pump, &mut gpu, &mut thread, &mut latency, 20);
            assert!(
                presented >= 18,
                "after present request {i}: {presented} of 20"
            );
        }
        assert!(!thread.lost_image, "no image was dropped");

        // A real resize still configures, after taking the image back (else wgpu panics).
        let _ = window.request_inner_size(PhysicalSize::new(width + 40, height + 20));
        for _ in 0..100 {
            pump();
            if window.inner_size() != PhysicalSize::new(width, height) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let size = window.inner_size();
        assert_ne!(
            (size.width, size.height),
            (width, height),
            "the window resized"
        );
        let resized = resize_swap_chain(&mut gpu, Some(&mut thread), size.width, size.height);
        assert_eq!(resized, Some(true));
        assert!(
            !thread.lost_image,
            "the configure gave the dropped image back"
        );
        let presented = run(&mut pump, &mut gpu, &mut thread, &mut latency, 20);
        assert!(presented >= 18, "after a real resize: {presented} of 20");

        // The negative control: the orders before (take the image back, then the same size or a
        // request for the same mode, which configure nothing), taken in turn. Each drop loses an
        // image; once too few are left, none presents (2 on the RTX). An AMD iGPU's driver gives
        // such images back by itself, so there the control has nothing to show.
        let mut drops = 0;
        let mut stalled = false;
        while drops < 8 {
            if run(&mut pump, &mut gpu, &mut thread, &mut latency, 5) == 0 {
                stalled = true;
                break;
            }
            quiesce(&mut pump, &mut thread);
            if drops % 2 == 0 {
                assert!(!gpu.resize(size.width, size.height));
            } else {
                assert_eq!(explicit(drops % 4 == 1, 2).apply(&mut gpu), mode);
            }
            drops += 1;
        }
        if stalled {
            let after = run(&mut pump, &mut gpu, &mut thread, &mut latency, 4);
            eprintln!("the control: no frame after {drops} dropped images ({after} of 4 after)");
            assert_eq!(after, 0);
        } else {
            eprintln!("the control: this GPU still presents after {drops} dropped images");
        }
        assert!(drops >= 1 && thread.lost_image);
        // One configure gives them all back.
        quiesce(&mut pump, &mut thread);
        settle_lost_image(&mut gpu, Some(&mut thread), false);
        assert!(!thread.lost_image);
        let presented = run(&mut pump, &mut gpu, &mut thread, &mut latency, 20);
        assert!(presented >= 18, "after the rebuild: {presented} of 20");
        drop(thread);
        drop(gpu);
    }

    // ---- Wayland: the pointer lock, its position hint, and no exclusive fullscreen ----------

    /// The window system comes from the window's own handle, so one Linux build tells Wayland
    /// from X11 (winit picks Wayland whenever the desktop offers it).
    #[test]
    fn the_window_system_is_read_from_the_window_handle() {
        use std::num::{NonZeroIsize, NonZeroU32};
        use std::ptr::NonNull;
        use winit::raw_window_handle::{
            AppKitWindowHandle, RawWindowHandle, WaylandWindowHandle, WebWindowHandle,
            Win32WindowHandle, XcbWindowHandle, XlibWindowHandle,
        };
        let some = NonNull::<std::ffi::c_void>::dangling();
        let one = NonZeroIsize::new(1).expect("non-zero");
        for (handle, system) in [
            (
                RawWindowHandle::Win32(Win32WindowHandle::new(one)),
                WindowSystem::Windows,
            ),
            (
                RawWindowHandle::Wayland(WaylandWindowHandle::new(some)),
                WindowSystem::Wayland,
            ),
            (
                RawWindowHandle::Xlib(XlibWindowHandle::new(1)),
                WindowSystem::X11,
            ),
            (
                RawWindowHandle::Xcb(XcbWindowHandle::new(NonZeroU32::MIN)),
                WindowSystem::X11,
            ),
            (
                RawWindowHandle::AppKit(AppKitWindowHandle::new(some)),
                WindowSystem::MacOs,
            ),
            (
                RawWindowHandle::Web(WebWindowHandle::new(1)),
                WindowSystem::Other,
            ),
        ] {
            assert_eq!(WindowSystem::from_raw(&handle), system, "{handle:?}");
        }
    }

    /// What each window system lets the game do. Wayland lets no program move the pointer and
    /// has no video-mode switch; everywhere else stays exactly as before.
    #[test]
    fn wayland_moves_no_pointer_and_switches_no_video_mode() {
        use CursorGrabMode::Confined;
        use WindowSystem::{MacOs, Other, Wayland, Windows, X11};
        for (system, moves, exclusive, fallback) in [
            (Windows, true, true, Some(Confined)),
            (X11, true, true, Some(Confined)),
            (MacOs, true, true, Some(Confined)),
            (Other, true, true, Some(Confined)),
            (Wayland, false, false, None),
        ] {
            assert_eq!(
                system.moves_pointer(),
                moves,
                "{system:?} moves the pointer"
            );
            assert_eq!(
                system.has_exclusive_fullscreen(),
                exclusive,
                "{system:?} switches video modes"
            );
            assert_eq!(grab_fallback(system), fallback, "{system:?} grab fallback");
        }
        // F11 with Borderless Fullscreen off: real fullscreen where it exists, borderless on
        // Wayland (winit would ignore `Fullscreen::Exclusive` there and leave a window).
        for (system, kind) in [
            (Windows, FullscreenKind::Exclusive),
            (X11, FullscreenKind::Exclusive),
            (Wayland, FullscreenKind::Borderless),
        ] {
            let exclusive = exclusive_wanted(true, false) && system.has_exclusive_fullscreen();
            assert_eq!(
                fullscreen_change(Some(false), false, Some(true), exclusive),
                Some(kind),
                "{system:?}"
            );
        }
    }

    /// winit 0.30.13's Wayland pointer as the shell meets it, and KWin behind it (the tester's
    /// compositor, as its `pointerconstraints_v1.cpp`, `surface.cpp` and `pointer_input.cpp`
    /// have it):
    /// * `set_cursor_grab` replaces the pointer's constraint (`Locked`, `Confined`, `None`). A
    ///   lock asked for while the pointer is outside the window is taken when it enters
    ///   (winit's `pointer_entered`, a new lock object: `WindowEvent::CursorEntered`).
    /// * `set_cursor_position` is refused unless the pointer is locked (`state.rs`: "cursor
    ///   position can be set only for locked cursor"); locked, it only sets the pending
    ///   position hint.
    /// * The hint is the window's state: a presented frame commits it, and it stays committed
    ///   from one lock to the next.
    /// * Destroying a lock ends it at once and puts the pointer at the committed hint, if there
    ///   is one; else the pointer stays where the lock held it. Dropping a confinement leaves
    ///   the pointer where it is.
    /// * Mouse motion always reports relative motion (`DeviceEvent::MouseMotion`); it moves a
    ///   locked pointer not at all, a confined one up to the window's edge, a free one anywhere.
    #[derive(Debug)]
    struct WaylandDouble {
        size: PhysicalSize<u32>,
        grab: CursorGrabMode,
        /// winit's `current_grab_mode` is `Locked`: asked for, and the pointer is inside.
        locked_now: bool,
        inside: bool,
        pointer: (f64, f64),
        pending_hint: Option<(f64, f64)>,
        hint: Option<(f64, f64)>,
        /// Warps refused: each one a "re-centre unavailable" line of the tester's log.
        refused: u32,
        confined_ever: bool,
    }

    impl WaylandDouble {
        fn new(width: u32, height: u32, pointer: (f64, f64)) -> WaylandDouble {
            WaylandDouble {
                size: PhysicalSize::new(width, height),
                grab: CursorGrabMode::None,
                locked_now: false,
                inside: true,
                pointer,
                pending_hint: None,
                hint: None,
                refused: 0,
                confined_ever: false,
            }
        }

        fn set_cursor_grab(&mut self, mode: CursorGrabMode) -> Result<(), ()> {
            if self.locked_now && mode != CursorGrabMode::Locked {
                if let Some(hint) = self.hint {
                    self.pointer = hint;
                }
            }
            self.grab = mode;
            self.locked_now = mode == CursorGrabMode::Locked && self.inside;
            self.confined_ever |= mode == CursorGrabMode::Confined;
            Ok(())
        }

        fn set_cursor_position(&mut self, to: PhysicalPosition<i32>) -> Result<(), ()> {
            if !self.locked_now {
                self.refused += 1;
                return Err(());
            }
            self.pending_hint = Some((f64::from(to.x), f64::from(to.y)));
            Ok(())
        }

        /// The pointer enters the window: winit takes a lock it was asked for, anew.
        fn enter(&mut self) {
            self.inside = true;
            if self.grab == CursorGrabMode::Locked {
                self.locked_now = true;
            }
        }

        fn present(&mut self) {
            if let Some(hint) = self.pending_hint.take() {
                self.hint = Some(hint);
            }
        }

        /// The player moves the mouse: relative motion, and the pointer's new position if it
        /// moved.
        fn mouse(&mut self, input: &mut InputState, dx: f64, dy: f64) {
            input.on_raw_motion(dx, dy);
            let (x, y) = (self.pointer.0 + dx, self.pointer.1 + dy);
            let to = match self.grab {
                CursorGrabMode::Locked if self.locked_now => return,
                CursorGrabMode::Confined => (
                    x.clamp(0.0, f64::from(self.size.width - 1)),
                    y.clamp(0.0, f64::from(self.size.height - 1)),
                ),
                _ => (x, y),
            };
            if to != self.pointer {
                self.pointer = to;
                input.on_cursor_moved(to.0, to.1);
            }
        }
    }

    /// The shell's cursor state, as `Live` keeps it, driven through the real decisions
    /// ([`cursor_plan`], [`grab_fallback`], [`WindowSystem::moves_pointer`], [`LockHint`]) in
    /// the order `apply_cursor` and `apply_pointer_look` take them, against the double.
    #[derive(Debug)]
    struct ShellCursor {
        system: WindowSystem,
        applied: Option<CursorMode>,
        os_pointer: bool,
        lock_hint: LockHint,
    }

    impl ShellCursor {
        fn new(system: WindowSystem, input: &mut InputState) -> ShellCursor {
            // `Runner::start`.
            input.set_os_pointer_look_available(system.moves_pointer());
            ShellCursor {
                system,
                applied: None,
                os_pointer: false,
                lock_hint: LockHint::default(),
            }
        }

        /// One frame on a focused window, in `draw`'s order: the OS-pointer look's poll
        /// (`poll_pointer_look`), the client's frame (it asks for the look source, reads the
        /// look delta and asks for its cursor mode), `apply_cursor` (ending with its lock-hint
        /// refresh), `apply_pointer_look`, then the frame is presented. Returns the frame's look
        /// delta.
        fn frame(
            &mut self,
            window: &mut WaylandDouble,
            input: &mut InputState,
            wants: CursorMode,
            raw_input: bool,
        ) -> (i32, i32) {
            if self.os_pointer {
                poll_pointer(window, input);
            }
            input.set_os_pointer_look(!raw_input);
            let look = input.take_mouse_delta();
            input.request_cursor(wants);
            self.apply_cursor(window, input);
            self.apply_pointer_look(window, input);
            window.present();
            look
        }

        fn apply_cursor(&mut self, window: &mut WaylandDouble, input: &mut InputState) {
            let centre = cursor_centre(window.size);
            let recentre = input.take_cursor_recentre();
            let requested = input.cursor_mode().expect("requested");
            match cursor_plan(requested, true, self.applied, recentre, false) {
                CursorPlan::Keep => {}
                CursorPlan::Grab { .. } => {
                    let grabbed =
                        window
                            .set_cursor_grab(CursorGrabMode::Locked)
                            .or_else(|refused| match grab_fallback(self.system) {
                                Some(mode) => window.set_cursor_grab(mode),
                                None => Err(refused),
                            });
                    if grabbed.is_ok() {
                        self.lock_hint.renew(self.system);
                    }
                    self.applied = Some(CursorMode::Grabbed);
                }
                CursorPlan::Free { recentre } => {
                    if recentre && self.system.moves_pointer() {
                        let _ = window.set_cursor_position(centre);
                    }
                    let _ = window.set_cursor_grab(CursorGrabMode::None);
                    self.applied = Some(CursorMode::Free);
                }
            }
            if self.lock_hint.take_due(self.applied) {
                let _ = window.set_cursor_position(centre);
            }
        }

        fn apply_pointer_look(&mut self, window: &mut WaylandDouble, input: &mut InputState) {
            if !input.os_pointer_look() && !self.os_pointer {
                return;
            }
            let want = input.os_pointer_look() && self.applied == Some(CursorMode::Grabbed);
            if want != self.os_pointer {
                self.os_pointer = want;
                if want {
                    let _ = window.set_cursor_grab(CursorGrabMode::Confined);
                    recentre_pointer(window, input);
                } else if self.applied == Some(CursorMode::Grabbed) {
                    self.applied = None;
                    self.apply_cursor(window, input);
                }
            }
        }
    }

    /// The double as the OS-pointer look's poll and warp meet it: no `GetCursorPos`, and a warp
    /// is winit's `set_cursor_position`.
    impl PointerWindow for WaylandDouble {
        fn look_centre(&self) -> PhysicalPosition<i32> {
            look_centre(ClipRect {
                left: 0,
                top: 0,
                right: self.size.width as i32,
                bottom: self.size.height as i32,
            })
        }

        fn pointer(&self) -> Option<(f64, f64)> {
            None
        }

        fn warp(&mut self, to: PhysicalPosition<i32>) -> bool {
            self.set_cursor_position(to).is_ok()
        }
    }

    /// What a player saw in the tester's steps, played on the Wayland double with the shell's
    /// rules for `system`.
    #[derive(Debug, PartialEq)]
    struct ReportRun {
        /// Look counts the game read while the mouse moved right in game.
        look: i32,
        /// Where the pointer was as the inventory opened, both times.
        opened_at: [(f64, f64); 2],
        refused: u32,
        confined_ever: bool,
    }

    /// The tester's steps: the pointer over the title screen, into the world, a turn to the
    /// right with the mouse, the inventory (E), the pointer moved to a slot in it, the inventory
    /// closed and opened again.
    fn play_the_report(system: WindowSystem, raw_input: bool) -> ReportRun {
        use CursorMode::{Free, Grabbed};
        let mut input = InputState::new();
        input.set_window_size(1280, 720);
        input.on_focus(true);
        let mut window = WaylandDouble::new(1280, 720, (900.0, 500.0));
        input.on_cursor_moved(900.0, 500.0);
        let mut shell = ShellCursor::new(system, &mut input);
        shell.frame(&mut window, &mut input, Free, raw_input);
        shell.frame(&mut window, &mut input, Grabbed, raw_input);
        let mut look = 0;
        for _ in 0..28 {
            window.mouse(&mut input, 40.0, 0.0);
            look += shell.frame(&mut window, &mut input, Grabbed, raw_input).0;
        }
        shell.frame(&mut window, &mut input, Free, raw_input);
        let first = window.pointer;
        window.mouse(&mut input, 100.0 - first.0, 100.0 - first.1);
        shell.frame(&mut window, &mut input, Free, raw_input);
        for _ in 0..3 {
            shell.frame(&mut window, &mut input, Grabbed, raw_input);
        }
        shell.frame(&mut window, &mut input, Free, raw_input);
        ReportRun {
            look,
            opened_at: [first, window.pointer],
            refused: window.refused,
            confined_ever: window.confined_ever,
        }
    }

    /// The tester's report from KDE Plasma on Wayland ("turning off raw mouse input ... my mouse
    /// gets stuck in like an invisible force field", "it keeps the mouse in the last spot of your
    /// inventory instead of recentering"), through the real decisions on the Wayland double.
    ///
    /// On Wayland the look always reads relative motion from a locked pointer, so the whole turn
    /// reaches the game whatever Raw Mouse Input says; no warp is ever tried (each refused one was
    /// a "re-centre unavailable" line in the tester's log); and the inventory opens with the
    /// pointer at the centre, because the lock's position hint was committed with a frame while
    /// the lock was held.
    ///
    /// The negative control plays the same steps with the rules the shell used to apply on
    /// Wayland (those of a system that moves the pointer, X11's) and gets the report back: with
    /// Raw Mouse Input off the turn stops at the window's edge and every screen opens where the
    /// pointer was; with it on, the first screen does.
    #[test]
    fn wayland_turns_with_the_whole_mouse_and_opens_screens_at_the_centre() {
        let centre = (640.0, 359.0);
        assert_eq!(
            cursor_centre(PhysicalSize::new(1280, 720)),
            PhysicalPosition::new(640, 359)
        );
        for raw_input in [false, true] {
            let run = play_the_report(WindowSystem::Wayland, raw_input);
            assert_eq!(
                run,
                ReportRun {
                    look: 28 * 40,
                    opened_at: [centre, centre],
                    refused: 0,
                    confined_ever: false,
                },
                "raw input {raw_input}"
            );
        }

        // Negative control: the old rules on Wayland.
        let off = play_the_report(WindowSystem::X11, false);
        assert!(
            off.look <= 1279 - 900,
            "the force field: the confined pointer stopped at the window's edge ({off:?})"
        );
        assert!(off.confined_ever);
        assert!(off.refused > 0, "every warp refused ({off:?})");
        assert_eq!(
            off.opened_at,
            [(1279.0, 500.0), (100.0, 100.0)],
            "the inventory opened at the edge, then at the last spot"
        );
        let on = play_the_report(WindowSystem::X11, true);
        assert_eq!(on.look, 28 * 40, "raw input on turned fully before too");
        assert_eq!(
            on.opened_at,
            [(900.0, 500.0), centre],
            "a hint set as the lock ends is committed only after the unlock: the first screen \
             opened at the last spot, the next one on that late hint"
        );
    }

    /// The hint follows the lock: a lock winit takes anew (the pointer entering the window, as
    /// after Alt-Tab back with the pointer elsewhere) and a new centre (a resize, a scale change)
    /// send it again; a grab that is not held sends nothing; and nowhere but Wayland is it used.
    #[test]
    fn the_lock_hint_is_sent_again_for_a_new_lock_or_a_new_centre() {
        use CursorMode::{Free, Grabbed};
        let mut hint = LockHint::default();
        assert!(
            !hint.take_due(Some(Grabbed)),
            "nothing is due before a lock"
        );
        hint.renew(WindowSystem::Wayland);
        assert!(!hint.take_due(Some(Free)), "not while the game has let go");
        assert!(hint.take_due(Some(Grabbed)));
        assert!(!hint.take_due(Some(Grabbed)), "once");
        for system in [
            WindowSystem::Windows,
            WindowSystem::X11,
            WindowSystem::MacOs,
            WindowSystem::Other,
        ] {
            let mut hint = LockHint::default();
            hint.renew(system);
            assert!(!hint.take_due(Some(Grabbed)), "{system:?} warps instead");
        }

        // Back from another window with the pointer outside ours: the lock waits for the
        // pointer, so the first hint is refused (quietly); winit's new lock as the pointer enters
        // (`CursorEntered`) gets it, and the screen opens at the centre.
        let mut input = InputState::new();
        input.set_window_size(1280, 720);
        input.on_focus(true);
        let mut window = WaylandDouble::new(1280, 720, (40.0, 40.0));
        window.inside = false;
        let mut shell = ShellCursor::new(WindowSystem::Wayland, &mut input);
        shell.frame(&mut window, &mut input, Grabbed, true);
        assert_eq!(window.refused, 1, "no lock to hint yet");
        window.enter();
        shell.lock_hint.renew(shell.system); // the `CursorEntered` arm
        shell.frame(&mut window, &mut input, Grabbed, true);
        shell.frame(&mut window, &mut input, Free, true);
        assert_eq!(window.pointer, (640.0, 359.0));
        assert_eq!(window.refused, 1);
    }

    /// The wiring the model above stands for: `start` tells the input state whether the
    /// OS-pointer look can work; the grab falls back only where the system allows; the release
    /// warp is skipped where no program moves the pointer; a new lock, a resize, a scale change
    /// and the pointer entering renew the hint, and `apply_cursor` ends by sending a due one;
    /// real fullscreen goes through the system's check.
    #[test]
    fn the_shell_wires_the_wayland_rules() {
        let source = include_str!("shell.rs");
        let body = |from: &str, to: &str| {
            source
                .split_once(from)
                .unwrap_or_else(|| panic!("{from}"))
                .1
                .split_once(to)
                .unwrap_or_else(|| panic!("{to}"))
                .0
                .to_owned()
        };
        let start = body("fn start(&mut self", "fn apply_pending_resize");
        assert!(start.contains(".set_os_pointer_look_available(window_system.moves_pointer())"));
        let apply = body("fn apply_cursor(", "\n}");
        assert!(apply.contains("match grab_fallback(state.window_system)"));
        assert!(apply.contains("Ok(()) => state.lock_hint.renew(state.window_system)"));
        assert!(apply.contains("if state.window_system.moves_pointer() {"));
        assert!(apply.trim_end().ends_with("refresh_lock_hint(state);"));
        let events = body("fn window_event(", "fn device_event(");
        for arm in [
            "WindowEvent::Resized(size) =>",
            "WindowEvent::ScaleFactorChanged { .. } =>",
            "WindowEvent::CursorEntered { .. } =>",
        ] {
            let rest = events.split_once(arm).unwrap_or_else(|| panic!("{arm}")).1;
            let end = rest.find("\n\n").unwrap_or(rest.len());
            assert!(
                rest[..end].contains("lock_hint.renew("),
                "{arm} renews the hint"
            );
        }
        let draw = body("fn draw(&mut self)", "fn apply_cursor");
        assert!(draw.contains("exclusive_available(state, exclusive)"));
    }

    /// A lost device: the app gets the shell's report before its `device_lost`, and every window
    /// event is looked at for the report's recent changes before anything handles it.
    #[test]
    fn a_device_loss_report_reaches_the_app_first() {
        let source = include_str!("shell.rs");
        let body = |from: &str, to: &str| {
            source
                .split_once(from)
                .unwrap_or_else(|| panic!("{from}"))
                .1
                .split_once(to)
                .unwrap_or_else(|| panic!("{to}"))
                .0
                .to_owned()
        };
        let lost = body("if state.gpu.is_device_lost() {", "self.failure = Some(");
        let report = lost
            .find("self.app.device_lost_report(&report);")
            .expect("the report hook");
        let hook = lost
            .find("self.app.device_lost(&reason)")
            .expect("the hook");
        assert!(report < hook);
        assert!(lost.contains("report = %report.summary()"), "and the log");
        let events = body("fn window_event(", "fn device_event(");
        let note = events
            .find("self.window_changes.note(change);")
            .expect("changes noted");
        assert!(note < events.find("match event {").expect("the match"));
    }

    #[test]
    fn the_submit_path_names_the_thread_that_submits() {
        assert_eq!(submit_path(None, false), "main thread");
        assert_eq!(submit_path(None, true), "main thread");
        assert_eq!(submit_path(Some(true), true), "present thread, paced");
        assert_eq!(submit_path(Some(false), true), "present thread");
        assert_eq!(
            submit_path(Some(true), false),
            "main thread, presented on the present thread"
        );
    }

    /// The OS-pointer look's centre is LWJGL 2's (`WindowsDisplay.centerCursor`): the middle of
    /// the client rectangle on screen by Java's truncating division, in client pixels. Left of
    /// or above the main monitor the division rounds towards zero, so an odd size puts it one
    /// pixel right of (or below) where it is on the main monitor.
    #[test]
    fn the_look_centre_is_lwjgls_centre_cursor() {
        let rect = |left: i32, top: i32, width: i32, height: i32| ClipRect {
            left,
            top,
            right: left + width,
            bottom: top + height,
        };
        for (client, centre) in [
            (rect(0, 0, 1920, 1080), (960, 540)),
            (rect(0, 0, 1280, 720), (640, 360)),
            (rect(100, 50, 1281, 721), (640, 360)),
            (rect(-1920, 0, 1920, 1080), (960, 540)),
            (rect(-1921, -1081, 1281, 1081), (641, 541)),
        ] {
            assert_eq!(
                look_centre(client),
                PhysicalPosition::new(centre.0, centre.1),
                "{client:?}"
            );
        }
        // The release point is a row higher for an even height; only the look warps here.
        assert_eq!(
            cursor_centre(PhysicalSize::new(1280, 720)),
            PhysicalPosition::new(640, 359)
        );
    }

    /// A pointer as the OS-pointer look (Raw Mouse Input off) meets it, one hardware report at
    /// a time. The pointer moves by the report's pixels, confined to the client area, and each
    /// move posts a move event with the new position (`WM_MOUSEMOVE`), which `coalesce`
    /// (Windows' rule) merges into a move event still queued. The event pump hands the queue to
    /// the window, where winit 0.30.13 on Windows drops a move to the position it reported last
    /// (`dedupe`). A warp (`SetCursorPos`) moves the pointer and posts a move of its own.
    /// `readable` is Windows' `GetCursorPos`. With `raw` (Raw Mouse Input on) the grab holds the
    /// pointer still and the counts come as raw input (`WM_INPUT`), every one.
    #[derive(Debug)]
    struct DesktopPointer {
        size: (i32, i32),
        pointer: (i32, i32),
        queue: Vec<(i32, i32)>,
        raw_queue: Vec<(i32, i32)>,
        coalesce: bool,
        dedupe: bool,
        readable: bool,
        raw: bool,
        last_reported: Option<(i32, i32)>,
        warps: u32,
        /// A report would have taken the pointer past the client area's edge.
        clipped: bool,
        /// How many of the next warps leave the pointer where it is, still reporting success.
        ignored_warps: u32,
        /// Whether a warp posts a move event: Windows 10 and later do not always.
        warp_moves: bool,
    }

    impl DesktopPointer {
        /// A 1920x1080 client area with the pointer at its centre, on Windows (winit's repeat
        /// filter and `GetCursorPos`) or on a system where the look has the move events alone.
        fn new(windows: bool, coalesce: bool) -> DesktopPointer {
            DesktopPointer {
                size: (1920, 1080),
                pointer: (960, 540),
                queue: Vec::new(),
                raw_queue: Vec::new(),
                coalesce,
                dedupe: windows,
                readable: windows,
                raw: false,
                last_reported: None,
                warps: 0,
                clipped: false,
                ignored_warps: 0,
                warp_moves: true,
            }
        }

        /// One hardware report.
        fn mouse(&mut self, (dx, dy): (i32, i32)) {
            if self.raw {
                self.raw_queue.push((dx, dy));
                return;
            }
            let free = (self.pointer.0 + dx, self.pointer.1 + dy);
            let to = (
                free.0.clamp(0, self.size.0 - 1),
                free.1.clamp(0, self.size.1 - 1),
            );
            self.clipped |= to != free;
            self.move_to(to);
        }

        fn move_to(&mut self, to: (i32, i32)) {
            if to == self.pointer {
                return;
            }
            self.pointer = to;
            match self.queue.last_mut() {
                Some(queued) if self.coalesce => *queued = to,
                _ => self.queue.push(to),
            }
        }

        /// The event pump: every queued event the window gets, in order.
        fn pump(&mut self, input: &mut InputState) {
            for (dx, dy) in std::mem::take(&mut self.raw_queue) {
                input.on_raw_motion(f64::from(dx), f64::from(dy));
            }
            for at in std::mem::take(&mut self.queue) {
                if self.dedupe && self.last_reported == Some(at) {
                    continue;
                }
                self.last_reported = Some(at);
                input.on_cursor_moved(f64::from(at.0), f64::from(at.1));
            }
        }
    }

    impl PointerWindow for DesktopPointer {
        fn look_centre(&self) -> PhysicalPosition<i32> {
            look_centre(ClipRect {
                left: 0,
                top: 0,
                right: self.size.0,
                bottom: self.size.1,
            })
        }

        fn pointer(&self) -> Option<(f64, f64)> {
            self.readable
                .then_some((f64::from(self.pointer.0), f64::from(self.pointer.1)))
        }

        fn warp(&mut self, to: PhysicalPosition<i32>) -> bool {
            self.warps += 1;
            if self.ignored_warps > 0 {
                self.ignored_warps -= 1;
            } else if self.warp_moves {
                self.move_to((to.x, to.y));
            } else {
                self.pointer = (to.x, to.y);
            }
            true
        }
    }

    /// Two seconds of hand movement from a 1000 Hz mouse: a turn to the right of three to six
    /// counts a report, and up and down by up to three, never far enough in a 15 FPS frame to
    /// reach the edge of a 1920x1080 window from its centre.
    fn hand_reports() -> Vec<(i32, i32)> {
        (0..2000)
            .map(|ms: i32| {
                let t = f64::from(ms);
                (
                    (4.5 + 1.5 * (t / 97.0).sin()).round() as i32,
                    (3.0 * (t / 53.0).cos()).round() as i32,
                )
            })
            .collect()
    }

    fn counts(reports: &[(i32, i32)]) -> (i32, i32) {
        reports
            .iter()
            .fold((0, 0), |sum, &(x, y)| (sum.0 + x, sum.1 + y))
    }

    /// Where the OS-pointer look's warp comes in [`play_frames`].
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Warp {
        /// The shell's: in the poll right after the event pump ([`poll_pointer`]).
        AtPoll,
        /// The order before: once the client's frame read motion, after the ticks and that
        /// frame.
        AfterLookRead,
    }

    /// One frame of [`play_frames`]: the look's read, and the counts the hand made between the
    /// previous frame's event pump and this one's.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct LookFrame {
        read: (i32, i32),
        made: (i32, i32),
    }

    /// Plays `reports` (report `i` at `i + 0.5` ms) against frames of `1000 / fps` ms that
    /// start `phase` ms in, in `draw`'s order: the event pump, then the shell's poll
    /// (`poll_pointer_look`); the ticks and the client's frame take `busy` of the frame, and
    /// the client's look reads its delta at their end (in the order before, the warp follows
    /// the read); the rest of the frame renders, presents and waits for the limiter. Three
    /// frames run past the last report.
    fn play_frames(
        reports: &[(i32, i32)],
        (fps, busy, phase): (f64, f64, f64),
        warp: Warp,
        window: &mut DesktopPointer,
    ) -> Vec<LookFrame> {
        let mut input = InputState::new();
        input.set_window_size(window.size.0 as u32, window.size.1 as u32);
        input.on_focus(true);
        input.request_cursor(CursorMode::Grabbed);
        input.set_os_pointer_look(!window.raw);
        if !window.raw {
            // `apply_pointer_look` taking the mode.
            recentre_pointer(window, &mut input);
        }
        let frame = 1000.0 / fps;
        let mut made = 0;
        let mut move_until = |until: f64, window: &mut DesktopPointer| {
            while made < reports.len() && made as f64 + 0.5 <= until {
                window.mouse(reports[made]);
                made += 1;
            }
            made
        };
        let mut pumped = 0;
        let mut frames = Vec::new();
        let mut start = phase;
        while start < reports.len() as f64 + 3.0 * frame {
            let now = move_until(start, window);
            window.pump(&mut input);
            if warp == Warp::AtPoll {
                poll_pointer(window, &mut input);
            }
            move_until(start + busy * frame, window);
            let read = input.take_mouse_delta();
            if warp == Warp::AfterLookRead && read != (0, 0) {
                recentre_pointer(window, &mut input);
            }
            frames.push(LookFrame {
                read,
                made: counts(&reports[pumped..now]),
            });
            pumped = now;
            start += frame;
        }
        frames
    }

    /// "Sensitivity feels tied to FPS at low frames", Raw Mouse Input off: every frame's look
    /// reads exactly the counts the hand made since the frame before, at 15, 30, 60, 144 and
    /// 260 FPS, however the reports fall across frame boundaries and however much of each frame
    /// the ticks and the client's frame take; on Windows (winit's repeat filter,
    /// `GetCursorPos`) and where the look has the move events alone, merged or not.
    ///
    /// The control plays the same frames in the order before, the warp after the frame's look
    /// read: it loses the counts made while the frame was worked on before the read, so the
    /// more of a frame the CPU takes, as at low frame rates, the more of the turn is lost.
    #[test]
    fn the_os_pointer_look_reads_every_count_at_every_frame_rate() {
        let reports = hand_reports();
        let moved = counts(&reports);
        let travel = reports
            .iter()
            .fold((0, 0), |sum, &(x, y)| (sum.0 + x.abs(), sum.1 + y.abs()));
        assert!(moved.0 > 8_000 && travel.1 > 3_000, "{moved:?} {travel:?}");
        let mut wrong = Vec::new();
        let mut control = Vec::new();
        for windows in [true, false] {
            for coalesce in [true, false] {
                for fps in [15.0, 30.0, 60.0, 144.0, 260.0] {
                    for busy in [0.1, 0.5, 0.9] {
                        for phase in [0.0, 0.3, 0.8] {
                            let case = format!(
                                "windows {windows}, coalesce {coalesce}, {fps} FPS, busy {busy}, \
                                 phase {phase}"
                            );
                            let timing = (fps, busy, phase);
                            let mut window = DesktopPointer::new(windows, coalesce);
                            let frames = play_frames(&reports, timing, Warp::AtPoll, &mut window);
                            let made = frames
                                .iter()
                                .fold((0, 0), |sum, f| (sum.0 + f.made.0, sum.1 + f.made.1));
                            if made != moved {
                                wrong.push(format!("{case}: the hand made {made:?} of {moved:?}"));
                            }
                            if let Some((at, f)) =
                                frames.iter().enumerate().find(|(_, f)| f.read != f.made)
                            {
                                wrong.push(format!(
                                    "{case}: frame {at} read {:?}, the hand made {:?}",
                                    f.read, f.made
                                ));
                            }
                            if window.clipped {
                                wrong.push(format!("{case}: the pointer reached the edge"));
                            }
                            let mut window = DesktopPointer::new(windows, coalesce);
                            let frames =
                                play_frames(&reports, timing, Warp::AfterLookRead, &mut window);
                            let read: i32 = frames.iter().map(|f| f.read.0).sum();
                            control.push((case, busy, f64::from(read) / f64::from(moved.0)));
                        }
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        for (case, busy, share) in control {
            assert!(
                share < 1.0 - busy / 2.0,
                "{case}: the order before read {share:.3} of the turn"
            );
        }
    }

    /// winit 0.30.13 on Windows drops a `WM_MOUSEMOVE` to the position it reported last. After
    /// a warp to the centre, a frame that moves the pointer as far as the frame before ends
    /// where that one did, so its move is dropped and its counts wait for a later frame: a
    /// steady turn of 4 counts a frame read 4, 0, 8, 4, 0, 8. The poll's `GetCursorPos`
    /// reading gives every frame its own counts.
    #[test]
    fn a_steady_turn_reads_steadily_through_winits_repeat_filter() {
        let reports = vec![(1, 0); 400];
        let timing = (250.0, 0.5, 0.0);
        let mut window = DesktopPointer::new(true, true);
        let frames = play_frames(&reports, timing, Warp::AtPoll, &mut window);
        let reads: Vec<i32> = frames.iter().map(|f| f.read.0).collect();
        assert!(frames.iter().all(|f| f.read == f.made), "{reads:?}");
        assert!(
            frames[1..=100].iter().all(|f| f.read == (4, 0)),
            "{reads:?}"
        );

        // The control: the same frames without the reading.
        let mut window = DesktopPointer::new(true, true);
        window.readable = false;
        let frames = play_frames(&reports, timing, Warp::AtPoll, &mut window);
        let reads: Vec<i32> = frames.iter().map(|f| f.read.0).collect();
        assert_eq!(reads[..7], [0, 4, 0, 8, 4, 0, 8], "{reads:?}");
        assert_eq!(reads.iter().sum::<i32>(), 400, "late, not lost");
    }

    /// Raw Mouse Input on: the counts come as raw input, and the poll neither reads the pointer
    /// nor moves it, so every frame reads the counts the hand made, at every frame rate, and
    /// nothing is ever warped.
    #[test]
    fn raw_input_reads_every_count_at_every_frame_rate_and_never_warps() {
        let reports = hand_reports();
        for fps in [15.0, 30.0, 60.0, 144.0, 260.0] {
            for busy in [0.1, 0.5, 0.9] {
                let mut window = DesktopPointer::new(true, true);
                window.raw = true;
                let frames = play_frames(&reports, (fps, busy, 0.3), Warp::AtPoll, &mut window);
                let made = frames
                    .iter()
                    .fold((0, 0), |sum, f| (sum.0 + f.made.0, sum.1 + f.made.1));
                assert_eq!(made, counts(&reports), "{fps} FPS busy {busy}");
                assert!(
                    frames.iter().all(|f| f.read == f.made),
                    "{fps} FPS busy {busy}"
                );
                assert_eq!(window.warps, 0, "{fps} FPS busy {busy}");
                assert_eq!(window.pointer, (960, 540));
            }
        }
    }

    /// The wiring the frames above stand for: `draw` polls the OS-pointer look right after the
    /// event pump, before the ticks and the client's frame read the look; `apply_pointer_look`
    /// warps only as it takes the mode; the poll skips a window that is not in front, as
    /// LWJGL 2's `centerCursor` does, and reads Windows' `GetCursorPos` through the window.
    #[test]
    fn the_shell_polls_the_pointer_before_the_frame_reads_the_look() {
        let source = include_str!("shell.rs");
        let body = |from: &str, to: &str| {
            source
                .split_once(from)
                .unwrap_or_else(|| panic!("{from}"))
                .1
                .split_once(to)
                .unwrap_or_else(|| panic!("{to}"))
                .0
                .to_owned()
        };
        let draw = body("fn draw(&mut self)", "fn apply_cursor");
        let at = |needle: &str| draw.find(needle).unwrap_or_else(|| panic!("{needle}"));
        let poll = at("poll_pointer_look(state, &mut self.input);");
        assert!(at("self.apply_pending_resize();") < poll);
        assert!(poll < at("self.app.before_ticks(&mut self.camera);"));
        assert!(poll < at("self.app.tick(&mut TickCtx {"));
        assert!(poll < at("self.app.frame(&mut FrameCtx {"));
        let apply = body("fn apply_pointer_look(", "\n}\n");
        assert_eq!(
            apply.matches("recentre_pointer(").count(),
            1,
            "a warp only as the mode is taken"
        );
        let poll = body("fn poll_pointer_look(", "\n}\n");
        assert!(poll.contains("!window_is_foreground(&state.window)"));
        assert!(poll.contains("poll_pointer(&mut state.window, input);"));
        let window = body("impl PointerWindow for Arc<Window> {", "\n}\n");
        assert!(window.contains("os_cursor::pointer_in_client(window_hwnd(self)?)"));
    }

    /// A release warp that Windows ignores while reporting success is read back at once and made
    /// again (one pixel aside and back, as SDL's `WIN_SetCursorPos` does), so the screen opens
    /// with the pointer at the release point. A warp that worked costs one read and no other
    /// warp. The control: where the window system does not say where the pointer is, nothing can
    /// tell, and the pointer stays where the grab left it.
    #[test]
    fn a_release_warp_that_windows_ignores_is_made_again_at_once() {
        let centre = cursor_centre(PhysicalSize::new(1920, 1080));
        let at_centre = (centre.x, centre.y);
        // The look's last frame left the pointer right of and above its centre.
        let in_game = |readable: bool, ignored_warps: u32| {
            let mut window = DesktopPointer::new(true, true);
            window.mouse((37, -12));
            window.readable = readable;
            window.ignored_warps = ignored_warps;
            window
        };

        let mut window = in_game(true, 0);
        window.warp(centre);
        confirm_warp(&mut window, centre);
        assert_eq!(window.pointer, at_centre);
        assert_eq!(window.warps, 1, "a warp that worked is not made again");

        let mut window = in_game(true, 1);
        window.warp(centre);
        assert_eq!(window.pointer, (997, 528), "ignored");
        confirm_warp(&mut window, centre);
        assert_eq!(window.pointer, at_centre);
        assert_eq!(window.warps, 3);

        let mut window = in_game(false, 1);
        window.warp(centre);
        confirm_warp(&mut window, centre);
        assert_eq!(window.pointer, (997, 528));
        assert_eq!(window.warps, 1);
    }

    /// The frame after a re-centred release takes the screen's cursor from where the pointer is.
    /// The hand turned while the frame that opened the screen was worked on, and when Windows
    /// posts no move for the warp, that turn's move event is the last the window gets: the
    /// screen's cursor waited where the pointer no longer was until the hand moved again. A
    /// warp that posts its move, the hand moving on after the warp, and a pointer outside the
    /// window are left as the events have them.
    #[test]
    fn the_frame_after_a_release_takes_the_cursor_from_the_pointer() {
        let size = PhysicalSize::new(1920, 1080);
        let centre = cursor_centre(size);
        let opened = |warp_moves: bool| {
            let mut window = DesktopPointer::new(true, true);
            window.warp_moves = warp_moves;
            let mut input = InputState::new();
            input.set_window_size(size.width, size.height);
            input.on_focus(true);
            input.set_os_pointer_look(true);
            input.request_cursor(CursorMode::Grabbed);
            recentre_pointer(&mut window, &mut input);
            // In game: a turn, the event pump and the poll's warp back to the look centre.
            window.mouse((5, 2));
            window.pump(&mut input);
            poll_pointer(&mut window, &mut input);
            // The hand turns on while the frame is worked on, and the frame opens a screen.
            window.mouse((150, 40));
            input.request_cursor(CursorMode::Free);
            assert!(input.take_cursor_recentre());
            window.warp(centre);
            confirm_warp(&mut window, centre);
            // The next frame's event pump.
            window.pump(&mut input);
            (window, input)
        };

        let (window, mut input) = opened(false);
        assert_eq!(window.pointer, (centre.x, centre.y));
        assert_eq!(input.cursor(), (1110.0, 580.0), "the turn's move came last");
        settle_release(&window, &mut input, size);
        assert_eq!(input.cursor(), (960.0, 539.0));

        let (window, mut input) = opened(true);
        assert_eq!(input.cursor(), (960.0, 539.0), "the warp's move came last");
        settle_release(&window, &mut input, size);
        assert_eq!(input.cursor(), (960.0, 539.0));

        let (mut window, mut input) = opened(false);
        window.mouse((-30, 10));
        window.pump(&mut input);
        settle_release(&window, &mut input, size);
        assert_eq!(input.cursor(), (930.0, 549.0));

        let (mut window, mut input) = opened(false);
        window.pointer = (-40, 300);
        settle_release(&window, &mut input, size);
        assert_eq!(input.cursor(), (1110.0, 580.0));
    }

    /// The wiring of the two checks above: the release warp is read back right after it is made,
    /// the Windows release arms the next frame's settle (and only it), and `draw` settles right
    /// after the pump's poll, before the ticks, once, while focused and free.
    #[test]
    fn the_shell_checks_its_release_warp_and_settles_the_next_frame() {
        let source = include_str!("shell.rs");
        let body = |from: &str, to: &str| {
            source
                .split_once(from)
                .unwrap_or_else(|| panic!("{from}"))
                .1
                .split_once(to)
                .unwrap_or_else(|| panic!("{to}"))
                .0
                .to_owned()
        };
        let warp = body("fn warp_to_release_point(", "\n}\n");
        let made = warp
            .find("window.set_cursor_position(centre)")
            .expect("the warp");
        let read = warp
            .find("confirm_warp(&mut Arc::clone(window), centre);")
            .expect("the read back");
        assert!(made < read);
        let free = body(
            "CursorPlan::Free { recentre } =>",
            "state.applied_cursor = Some(CursorMode::Free)",
        );
        let (others, windows) = free
            .split_once("#[cfg(windows)]")
            .expect("the Windows warp");
        assert!(windows.contains("state.release_settle = true;"));
        assert!(!others.contains("release_settle"));
        let draw = body("fn draw(&mut self)", "fn apply_cursor");
        let at = |needle: &str| draw.find(needle).unwrap_or_else(|| panic!("{needle}"));
        let poll = at("poll_pointer_look(state, &mut self.input);");
        let settle = at("settle_release_pointer(state, &mut self.input, self.focused);");
        assert!(poll < settle && settle < at("self.app.before_ticks(&mut self.camera);"));
        let settle = body("fn settle_release_pointer(", "\n}\n");
        assert!(settle.contains("std::mem::take(&mut state.release_settle)"));
        assert!(settle.contains("|| !focused"));
        assert!(settle.contains("state.applied_cursor != Some(CursorMode::Free)"));
    }
}
