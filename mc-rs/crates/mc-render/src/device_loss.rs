//! What the shell knew when the GPU device was lost, for the log and the crash report.
//!
//! wgpu says only that the device is lost: Vulkan's `VK_ERROR_DEVICE_LOST` arrives as "Device is
//! lost", with no faulting command or address (wgpu offers no device-fault query). The GPU runs
//! behind the CPU, so the pass the CPU recorded last does not say which work faulted either. So
//! the shell writes down what it can see itself: how long the game ran and how many frames it
//! drew; which thread met the loss (wgpu reports it on the thread whose submit, present, acquire
//! or wait met it) and how much later the frame loop noticed; the swap chain (present mode,
//! format, size, frame latency, pipelined submit); the window (window system, display scale,
//! fullscreen, focus); and what changed in the window or the swap chain shortly before.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

/// How far back [`WindowChanges::recent`] looks.
pub const RECENT: Duration = Duration::from_secs(60);

/// A change to the window or the swap chain that a loss report lists when it was recent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowChange {
    /// The window's size changed (a resize, a fullscreen switch, a monitor change).
    Resized,
    /// The display scale changed, or the window moved to a screen with another one.
    ScaleChanged,
    /// The window moved.
    Moved,
    /// The window got the focus.
    FocusGained,
    /// The window lost the focus.
    FocusLost,
    /// The window was hidden (minimised or covered, where the system says so).
    Hidden,
    /// The window was shown again.
    Shown,
    /// The swap chain was out of date or lost and was configured again.
    SwapChainRebuilt,
}

impl WindowChange {
    const ALL: [WindowChange; 8] = [
        WindowChange::Resized,
        WindowChange::ScaleChanged,
        WindowChange::Moved,
        WindowChange::FocusGained,
        WindowChange::FocusLost,
        WindowChange::Hidden,
        WindowChange::Shown,
        WindowChange::SwapChainRebuilt,
    ];

    /// The change a window event is, if it is one of these.
    #[must_use]
    pub fn of(event: &winit::event::WindowEvent) -> Option<WindowChange> {
        use winit::event::WindowEvent;
        Some(match event {
            WindowEvent::Resized(_) => WindowChange::Resized,
            WindowEvent::ScaleFactorChanged { .. } => WindowChange::ScaleChanged,
            WindowEvent::Moved(_) => WindowChange::Moved,
            WindowEvent::Focused(true) => WindowChange::FocusGained,
            WindowEvent::Focused(false) => WindowChange::FocusLost,
            WindowEvent::Occluded(true) => WindowChange::Hidden,
            WindowEvent::Occluded(false) => WindowChange::Shown,
            _ => return None,
        })
    }

    /// The words for the report.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            WindowChange::Resized => "window resized",
            WindowChange::ScaleChanged => "display scale changed",
            WindowChange::Moved => "window moved",
            WindowChange::FocusGained => "focus gained",
            WindowChange::FocusLost => "focus lost",
            WindowChange::Hidden => "window hidden",
            WindowChange::Shown => "window shown",
            WindowChange::SwapChainRebuilt => "swap chain rebuilt",
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// The latest time of each kind of [`WindowChange`], and how often each happened.
#[derive(Debug, Clone, Default)]
pub struct WindowChanges {
    last: [Option<Instant>; WindowChange::ALL.len()],
    count: [u32; WindowChange::ALL.len()],
}

impl WindowChanges {
    /// Records `change` now.
    pub fn note(&mut self, change: WindowChange) {
        self.note_at(change, Instant::now());
    }

    /// Records `change` at `at`.
    pub fn note_at(&mut self, change: WindowChange, at: Instant) {
        self.last[change.index()] = Some(at);
        self.count[change.index()] = self.count[change.index()].saturating_add(1);
    }

    /// Records that `change` happened `times` times, last at `at` (counted elsewhere).
    pub fn set(&mut self, change: WindowChange, at: Instant, times: u32) {
        self.last[change.index()] = Some(at);
        self.count[change.index()] = times;
    }

    /// The changes within [`RECENT`] before `now`, the latest first, with how long before `now`
    /// each last happened and how often it happened in the whole run.
    #[must_use]
    pub fn recent(&self, now: Instant) -> Vec<RecentChange> {
        let mut recent: Vec<RecentChange> = WindowChange::ALL
            .iter()
            .filter_map(|&change| {
                let at = self.last[change.index()]?;
                let ago = now.saturating_duration_since(at);
                (ago <= RECENT).then_some(RecentChange {
                    change,
                    ago,
                    times: self.count[change.index()],
                })
            })
            .collect();
        recent.sort_by_key(|change| change.ago);
        recent
    }
}

/// One line of [`WindowChanges::recent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecentChange {
    /// What changed.
    pub change: WindowChange,
    /// How long before the loss it last happened.
    pub ago: Duration,
    /// How often it happened in the whole run.
    pub times: u32,
}

/// What the shell knew when the GPU device was lost.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeviceLossReport {
    /// The driver's words, as wgpu passed them on.
    pub reason: String,
    /// The thread that met the loss, if the device-lost callback ran (`None`: noticed another way).
    pub thread: Option<String>,
    /// How long after the callback the frame loop noticed.
    pub noticed_after: Option<Duration>,
    /// How long the game had been running.
    pub uptime: Duration,
    /// Frames drawn.
    pub frames: u64,
    /// The window system ("Wayland", "X11", "Windows").
    pub window_system: String,
    /// The graphics API and the adapter's driver, as the adapter reported them.
    pub backend: String,
    /// The swap chain's present mode.
    pub present_mode: String,
    /// The swap chain's frame latency.
    pub frame_latency: u32,
    /// The swap chain's size and format ("2560x1440 Bgra8Unorm").
    pub swap_chain: String,
    /// Where frames were submitted and presented ("present thread, paced", "main thread").
    pub submit: String,
    /// The window's display scale.
    pub scale_factor: f64,
    /// "windowed", "borderless fullscreen" or "exclusive fullscreen".
    pub fullscreen: String,
    /// Whether the window had the focus.
    pub focused: bool,
    /// The window and swap-chain changes of the last minute, the latest first.
    pub recent_changes: Vec<RecentChange>,
    /// What the GPU memory allocator held, where the backend reports it.
    pub gpu_memory: Option<String>,
}

impl DeviceLossReport {
    /// The report as labelled lines, for a crash report's category.
    #[must_use]
    pub fn lines(&self) -> Vec<(&'static str, String)> {
        let mut lines = vec![("Reason", self.reason.clone())];
        lines.push((
            "Reported on thread",
            self.thread
                .clone()
                .unwrap_or_else(|| "(no device-lost callback)".to_owned()),
        ));
        if let Some(after) = self.noticed_after {
            lines.push(("Noticed after", seconds(after)));
        }
        lines.push(("Running for", seconds(self.uptime)));
        lines.push(("Frames drawn", self.frames.to_string()));
        lines.push(("Window system", self.window_system.clone()));
        lines.push(("Graphics API", self.backend.clone()));
        lines.push(("Present mode", self.present_mode.clone()));
        lines.push(("Frame latency", self.frame_latency.to_string()));
        lines.push(("Swap chain", self.swap_chain.clone()));
        lines.push(("Submit", self.submit.clone()));
        lines.push(("Display scale", format!("{}", self.scale_factor)));
        lines.push(("Fullscreen", self.fullscreen.clone()));
        lines.push(("Focused", self.focused.to_string()));
        let changes = if self.recent_changes.is_empty() {
            "none in the last minute".to_owned()
        } else {
            let mut text = String::new();
            for (index, recent) in self.recent_changes.iter().enumerate() {
                if index > 0 {
                    text.push_str(", ");
                }
                let _ = write!(
                    text,
                    "{} {} ago ({}x in the run)",
                    recent.change.label(),
                    seconds(recent.ago),
                    recent.times
                );
            }
            text
        };
        lines.push(("Window changes", changes));
        if let Some(memory) = &self.gpu_memory {
            lines.push(("GPU memory", memory.clone()));
        }
        lines
    }

    /// The report on one line, for the log.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut text = String::new();
        for (index, (label, value)) in self.lines().into_iter().enumerate() {
            if index > 0 {
                text.push_str("; ");
            }
            let _ = write!(text, "{label}: {value}");
        }
        text
    }
}

/// A duration in seconds with three decimals.
fn seconds(duration: Duration) -> String {
    format!("{:.3} s", duration.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_events_are_the_changes_they_mean() {
        use winit::dpi::{PhysicalPosition, PhysicalSize};
        use winit::event::WindowEvent;
        assert_eq!(
            WindowChange::of(&WindowEvent::Resized(PhysicalSize::new(1, 1))),
            Some(WindowChange::Resized)
        );
        assert_eq!(
            WindowChange::of(&WindowEvent::Moved(PhysicalPosition::new(0, 0))),
            Some(WindowChange::Moved)
        );
        assert_eq!(
            WindowChange::of(&WindowEvent::Focused(false)),
            Some(WindowChange::FocusLost)
        );
        assert_eq!(
            WindowChange::of(&WindowEvent::Focused(true)),
            Some(WindowChange::FocusGained)
        );
        assert_eq!(
            WindowChange::of(&WindowEvent::Occluded(true)),
            Some(WindowChange::Hidden)
        );
        assert_eq!(
            WindowChange::of(&WindowEvent::Occluded(false)),
            Some(WindowChange::Shown)
        );
        assert_eq!(WindowChange::of(&WindowEvent::CloseRequested), None);
        for (index, change) in WindowChange::ALL.into_iter().enumerate() {
            assert_eq!(change.index(), index, "{change:?}");
        }
    }

    #[test]
    fn only_the_last_minutes_changes_are_listed_latest_first() {
        let start = Instant::now();
        let now = start + Duration::from_secs(100);
        let mut changes = WindowChanges::default();
        changes.note_at(WindowChange::Resized, start);
        changes.note_at(WindowChange::FocusLost, start + Duration::from_secs(10));
        changes.note_at(WindowChange::Resized, start + Duration::from_secs(97));
        changes.note_at(
            WindowChange::SwapChainRebuilt,
            start + Duration::from_millis(99_500),
        );
        assert_eq!(
            changes.recent(now),
            vec![
                RecentChange {
                    change: WindowChange::SwapChainRebuilt,
                    ago: Duration::from_millis(500),
                    times: 1,
                },
                RecentChange {
                    change: WindowChange::Resized,
                    ago: Duration::from_secs(3),
                    times: 2,
                },
            ],
            "the focus loss was 90 s before"
        );
        assert!(WindowChanges::default().recent(now).is_empty());
    }

    #[test]
    fn the_report_reads_as_labelled_lines() {
        let report = DeviceLossReport {
            reason: "Device is lost".to_owned(),
            thread: Some("mc-render present".to_owned()),
            noticed_after: Some(Duration::from_millis(4)),
            uptime: Duration::from_secs(400),
            frames: 96_000,
            window_system: "Wayland".to_owned(),
            backend: "Vulkan".to_owned(),
            present_mode: "Immediate".to_owned(),
            frame_latency: 2,
            swap_chain: "2560x1440 Bgra8Unorm".to_owned(),
            submit: "present thread, paced".to_owned(),
            scale_factor: 1.25,
            fullscreen: "borderless fullscreen".to_owned(),
            focused: true,
            recent_changes: vec![RecentChange {
                change: WindowChange::Resized,
                ago: Duration::from_millis(1500),
                times: 3,
            }],
            gpu_memory: Some("512.0 MiB in 40 allocations".to_owned()),
        };
        let lines = report.lines();
        let line = |label: &str| {
            lines
                .iter()
                .find(|(name, _)| *name == label)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(line("Reason"), Some("Device is lost"));
        assert_eq!(line("Reported on thread"), Some("mc-render present"));
        assert_eq!(line("Noticed after"), Some("0.004 s"));
        assert_eq!(line("Running for"), Some("400.000 s"));
        assert_eq!(line("Frames drawn"), Some("96000"));
        assert_eq!(line("Display scale"), Some("1.25"));
        assert_eq!(
            line("Window changes"),
            Some("window resized 1.500 s ago (3x in the run)")
        );
        assert_eq!(line("GPU memory"), Some("512.0 MiB in 40 allocations"));
        let summary = report.summary();
        assert!(summary.starts_with("Reason: Device is lost; Reported on thread: mc-render"));
        assert!(summary.contains("; Present mode: Immediate; Frame latency: 2; "));

        let quiet = DeviceLossReport::default();
        let lines = quiet.lines();
        assert!(lines
            .iter()
            .any(|line| *line == ("Window changes", "none in the last minute".to_owned())));
        assert!(lines
            .iter()
            .any(|line| *line == ("Reported on thread", "(no device-lost callback)".to_owned())));
        assert!(!lines.iter().any(|(label, _)| *label == "GPU memory"));
    }
}
