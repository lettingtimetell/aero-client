//! The Graphics API option on Video Settings (Windows): Auto, Vulkan or DirectX 12.
//!
//! The setting is `GameSettings::graphics_api` (`graphicsApi` in `options.txt`). The GPU context
//! is built once, at startup, so a change applies when the game starts again: the screen says so
//! and offers to restart ([`super::OptionListScreen`]). What the option shows besides the
//! setting comes from the running session ([`GraphicsApiStatus`]): the API and GPU in use, what
//! Auto picks for that GPU, and the GPU vendor's recommendation
//! (`mc_render::context::API_RECOMMENDATIONS`).
//!
//! On NVIDIA, Auto's pick depends on how the game starts (borderless fullscreen without VSync:
//! DirectX 12; otherwise Vulkan). The option follows the screen mode as it is now, which is how the
//! next start begins: Fullscreen and VSync change on this screen (F11 too), Borderless Fullscreen
//! in the mod menu, where switching it offers a restart when that changes the API
//! ([`GraphicsApiStatus::borderless_switch_offer`], [`borderless_offer`]).

use mc_render::context::{backend_label, ApiRecommendation, AutoByStart, BackendOverride};
use mc_render::settings::GameSettings;
use mc_render::shell::{starts_borderless_without_vsync, PresentRequest};

/// The running session's side of the Graphics API option, from the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsApiStatus {
    /// The API this session runs on.
    pub active: wgpu::Backend,
    /// The GPU's name, as the driver gives it.
    pub adapter: String,
    /// What Auto runs on with this GPU, by how a start begins: the vendor's recommendation (or
    /// Vulkan), or the API it keeps to after a failure; at every start the API a start with Auto
    /// really ran on, when that was not the one the table names (no driver for it here).
    pub auto_by_start: AutoByStart,
    /// The GPU vendor's entry in `API_RECOMMENDATIONS`, if it has one.
    pub recommended: Option<ApiRecommendation>,
    /// `MC_GPU_BACKEND`, when it is set: it decides instead of the option.
    pub env: Option<BackendOverride>,
    /// The API asked for at startup when it could not start on this PC.
    pub fell_back_from: Option<BackendOverride>,
    /// The session started in borderless fullscreen without vsync, which the recommendation
    /// and Auto go by (`ApiRecommendation::for_start`).
    pub borderless_without_vsync: bool,
    /// Borderless Fullscreen is off (fullscreen switches the monitor's video mode), as it was when
    /// the screen opened: it changes in the mod menu only.
    pub exclusive_fullscreen: bool,
    /// The game is in borderless fullscreen without vsync now, so the next start begins that
    /// way: Auto's choice, the recommendation and the note on composed frames go by it.
    /// [`Self::refresh_screen_mode`] keeps it current.
    pub now_borderless_without_vsync: bool,
}

impl GraphicsApiStatus {
    /// Follow the screen mode as `settings` (Fullscreen, VSync) and
    /// [`Self::exclusive_fullscreen`] have it now.
    pub fn refresh_screen_mode(&mut self, settings: &GameSettings) {
        self.now_borderless_without_vsync =
            starts_in_borderless_without_vsync(settings, !self.exclusive_fullscreen);
    }

    /// The API recommended for this GPU and the screen mode it is in now, if its vendor has a
    /// recommendation.
    #[must_use]
    pub fn recommended_api(&self) -> Option<BackendOverride> {
        self.recommended
            .map(|entry| entry.for_start(self.now_borderless_without_vsync))
    }

    /// Whether this session's frames go through the desktop compositor because of its API:
    /// borderless fullscreen without vsync on Vulkan, with a GPU whose vendor gets DirectX 12
    /// only for such a start (NVIDIA: its driver's default "Vulkan/OpenGL present method" copies
    /// Vulkan frames to the desktop there).
    #[must_use]
    pub fn vulkan_borderless_is_composed(&self) -> bool {
        self.now_borderless_without_vsync
            && self.active == wgpu::Backend::Vulkan
            && self.recommended.is_some_and(|entry| {
                entry.api == BackendOverride::Vulkan
                    && entry.borderless_api == BackendOverride::Dx12
            })
    }

    /// The API `setting` runs on with this GPU from the next start: Auto's choice for the screen
    /// mode the game is in now, or the API it names.
    #[must_use]
    pub fn runs_on(&self, setting: BackendOverride) -> BackendOverride {
        match setting {
            BackendOverride::Auto => self
                .auto_by_start
                .for_start(self.now_borderless_without_vsync),
            explicit => explicit,
        }
    }

    /// Whether `setting` takes a restart to apply: it runs on another API than this session's.
    /// Never while `MC_GPU_BACKEND` decides.
    #[must_use]
    pub fn restart_needed(&self, setting: BackendOverride) -> bool {
        self.env.is_none() && self.runs_on(setting).backend() != Some(self.active)
    }

    /// The restart to offer after the Borderless Fullscreen switch was set to `borderless`, with
    /// `settings` (the Graphics API option, Fullscreen and VSync) as they are now: the API Auto
    /// runs on from the next start, when the switch decided it and this session runs on another.
    ///
    /// That is NVIDIA on Windows with the option on Auto, in fullscreen without VSync: borderless
    /// is quicker on DirectX 12 there, and real fullscreen does not need it. Never for an explicit
    /// API, while `MC_GPU_BACKEND` decides, on a GPU whose API does not follow the screen mode
    /// (or after a failure that keeps Auto on one API), in a window or with VSync on (the switch
    /// changes nothing there), or when the next start runs on this session's API anyway.
    #[must_use]
    pub fn borderless_switch_offer(
        &self,
        settings: &GameSettings,
        borderless: bool,
    ) -> Option<BackendOverride> {
        if self.env.is_some() || settings.graphics_api != BackendOverride::Auto {
            return None;
        }
        let auto = |borderless| {
            self.auto_by_start
                .for_start(starts_in_borderless_without_vsync(settings, borderless))
        };
        let next = auto(borderless);
        (next != auto(!borderless) && next.backend() != Some(self.active)).then_some(next)
    }
}

/// Whether a start with `settings` (Fullscreen, VSync) and Borderless Fullscreen on
/// (`borderless`) or off begins in borderless fullscreen without vsync: the shell's own rule.
fn starts_in_borderless_without_vsync(settings: &GameSettings, borderless: bool) -> bool {
    starts_borderless_without_vsync(
        Some(settings.fullscreen),
        !borderless,
        PresentRequest::from_settings(settings),
    )
}

/// What a restart now would leave, for the restart offer's wording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartLeaves {
    /// Nothing: no world or replay is open.
    Nothing,
    /// The server the player is on.
    Server,
    /// The replay being watched.
    Replay,
}

/// The restart offer's texts: a yes/no question with a line under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartOffer {
    /// The question.
    pub title: String,
    /// The line under it: why, what happens without a restart, and what a restart leaves.
    pub detail: String,
    /// The button that restarts.
    pub restart: &'static str,
    /// The button that keeps playing.
    pub not_now: &'static str,
}

/// The restart offer after the Borderless Fullscreen switch made Auto run on `api` from the next
/// start ([`GraphicsApiStatus::borderless_switch_offer`]).
#[must_use]
pub fn borderless_offer(api: BackendOverride, leaves: RestartLeaves) -> RestartOffer {
    let why = if api == BackendOverride::Dx12 {
        "Borderless fullscreen is quicker on DirectX 12 with your graphics card."
    } else {
        "Real fullscreen doesn't need DirectX 12 with your graphics card."
    };
    let leaving = match leaves {
        RestartLeaves::Nothing => "",
        RestartLeaves::Server => " Restarting leaves the server.",
        RestartLeaves::Replay => " Restarting closes the replay.",
    };
    RestartOffer {
        title: format!("Restart now to use {}?", api.label()),
        detail: format!("{why} If not, Aero Client switches at the next start.{leaving}"),
        restart: if leaves == RestartLeaves::Nothing {
            "Restart now"
        } else {
            "Leave and restart"
        },
        not_now: "Not now",
    }
}

/// The line under Video Settings' title while `setting` takes a restart to apply
/// ([`GraphicsApiStatus::restart_needed`]): which API the next start runs on, and for Auto why.
#[must_use]
pub fn restart_notice(setting: BackendOverride, status: &GraphicsApiStatus) -> String {
    let api = status.runs_on(setting).label();
    match setting {
        BackendOverride::Auto
            if status.auto_by_start.follows_screen_mode()
                && status.now_borderless_without_vsync =>
        {
            format!("Borderless fullscreen is quicker on {api}: restart to switch")
        }
        BackendOverride::Auto => {
            format!("Auto uses {api} from the next start: restart to switch now")
        }
        _ => format!("Restart to apply the Graphics API ({api})"),
    }
}

/// The option's label: "Graphics API: Auto (DirectX 12)", "Graphics API: Vulkan", "Graphics API:
/// DirectX 12 (Recommended)".
#[must_use]
pub fn label(setting: BackendOverride, status: &GraphicsApiStatus) -> String {
    let value = match setting {
        BackendOverride::Auto => format!("Auto ({})", status.runs_on(setting).label()),
        explicit if status.recommended_api() == Some(explicit) => {
            format!("{} (Recommended)", explicit.label())
        }
        explicit => explicit.label().to_owned(),
    };
    format!("Graphics API: {value}")
}

/// The option's tooltip, one line each.
#[must_use]
pub fn tooltip(setting: BackendOverride, status: &GraphicsApiStatus) -> Vec<String> {
    let mut lines = vec![
        "How the game talks to your graphics card.".to_owned(),
        format!(
            "In use: {} on {}",
            backend_label(status.active),
            status.adapter
        ),
    ];
    if let Some(entry) = status.recommended {
        lines.push(format!(
            "{}, recommended for your {}",
            entry.for_start(status.now_borderless_without_vsync).label(),
            entry.gpu_name
        ));
    }
    if status.vulkan_borderless_is_composed() {
        lines.extend(
            [
                "Borderless fullscreen without VSync: Vulkan frames",
                "go through the desktop compositor (later on screen)",
                "unless NVIDIA's Vulkan/OpenGL present method is",
                "\"Prefer layered on DXGI Swapchain\".",
            ]
            .map(str::to_owned),
        );
    }
    if let Some(failed) = status.fell_back_from {
        lines.push(format!("{} couldn't start on this PC.", failed.label()));
    }
    match status.env {
        Some(env) => lines.push(format!(
            "MC_GPU_BACKEND={} is set: it decides, not this option.",
            env.as_str()
        )),
        None if status.restart_needed(setting) => {
            lines.push("Restart to apply.".to_owned());
        }
        None => lines.push("A change applies when the game restarts.".to_owned()),
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_render::context::{recommended_api, AMD_VENDOR_ID, NVIDIA_VENDOR_ID};

    fn status(active: wgpu::Backend, vendor: u32) -> GraphicsApiStatus {
        GraphicsApiStatus {
            active,
            adapter: "Test GPU".to_owned(),
            auto_by_start: AutoByStart::for_vendor(vendor, true),
            recommended: recommended_api(vendor, true),
            env: None,
            fell_back_from: None,
            borderless_without_vsync: false,
            exclusive_fullscreen: false,
            now_borderless_without_vsync: false,
        }
    }

    /// A session that started in borderless fullscreen without vsync, on `active`, and is still
    /// in it.
    fn borderless(active: wgpu::Backend, vendor: u32) -> GraphicsApiStatus {
        GraphicsApiStatus {
            borderless_without_vsync: true,
            now_borderless_without_vsync: true,
            ..status(active, vendor)
        }
    }

    /// `options.txt` with Fullscreen, VSync and the Graphics API option.
    fn settings(fullscreen: bool, vsync: bool, graphics_api: BackendOverride) -> GameSettings {
        GameSettings {
            fullscreen,
            enable_vsync: vsync,
            graphics_api,
            ..GameSettings::default()
        }
    }

    /// The screen modes a session can be in, as (Fullscreen, Borderless Fullscreen).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Window,
        RealFullscreen,
        Borderless,
    }

    impl Mode {
        fn fullscreen(self) -> bool {
            self != Mode::Window
        }

        /// The Borderless Fullscreen switch (a window keeps either; here it is on, the default).
        fn borderless(self) -> bool {
            self != Mode::RealFullscreen
        }
    }

    /// The restart offer after the Borderless Fullscreen switch moved, as a table over the GPU's
    /// vendor, the Graphics API option, the switch's old and new state (in fullscreen and in a
    /// window) and VSync. The session started in the old state with that option, so it runs on
    /// what that start gave. Only NVIDIA with Auto, in fullscreen without VSync, is offered a
    /// restart: DirectX 12 for borderless, Vulkan back for real fullscreen.
    #[test]
    fn the_borderless_switch_offers_a_restart_only_where_it_changes_autos_api() {
        const INTEL: u32 = 0x8086;
        let switches = [
            (Mode::RealFullscreen, Mode::Borderless),
            (Mode::Borderless, Mode::RealFullscreen),
            // In a window the switch flips with nothing to see.
            (Mode::Window, Mode::Window),
        ];
        let mut offers = Vec::new();
        for vendor in [NVIDIA_VENDOR_ID, AMD_VENDOR_ID, INTEL] {
            for setting in BackendOverride::ALL {
                for vsync in [false, true] {
                    for (old, new) in switches {
                        for new_switch in [true, false] {
                            if new != Mode::Window && new.borderless() != new_switch {
                                continue;
                            }
                            let options = settings(new.fullscreen(), vsync, setting);
                            let started = settings(old.fullscreen(), vsync, setting);
                            let auto = AutoByStart::for_vendor(vendor, true);
                            let old_switch = if old == Mode::Window {
                                !new_switch
                            } else {
                                old.borderless()
                            };
                            let start = starts_in_borderless_without_vsync(&started, old_switch);
                            let session = match setting {
                                BackendOverride::Auto => auto.for_start(start),
                                explicit => explicit,
                            };
                            let mut status = GraphicsApiStatus {
                                borderless_without_vsync: start,
                                exclusive_fullscreen: !new_switch,
                                ..status(session.backend().expect("an API"), vendor)
                            };
                            status.refresh_screen_mode(&options);
                            let offer = status.borderless_switch_offer(&options, new_switch);
                            let row = format!(
                                "{vendor:#x} {setting:?} vsync={vsync} {old:?}->{new:?} \
                                 switch={new_switch}"
                            );
                            let expected = (vendor == NVIDIA_VENDOR_ID
                                && setting == BackendOverride::Auto
                                && !vsync
                                && new != Mode::Window)
                                .then_some(if new_switch {
                                    BackendOverride::Dx12
                                } else {
                                    BackendOverride::Vulkan
                                });
                            assert_eq!(offer, expected, "{row}");
                            if offer.is_some() {
                                offers.push(row);
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(offers.len(), 2, "{offers:?}");
    }

    /// The offer goes by the API this session really runs on and by what decides the API, not by
    /// the switch alone.
    #[test]
    fn the_borderless_switch_offer_goes_by_the_session_and_what_decides() {
        let fullscreen = settings(true, false, BackendOverride::Auto);
        // Started in a window (Vulkan), then F11: borderless fullscreen on Vulkan. Turning the
        // switch off keeps Vulkan for the next start (no offer); on again, DirectX 12 is offered.
        let window_start = GraphicsApiStatus {
            exclusive_fullscreen: true,
            ..status(wgpu::Backend::Vulkan, NVIDIA_VENDOR_ID)
        };
        assert_eq!(
            window_start.borderless_switch_offer(&fullscreen, false),
            None
        );
        assert_eq!(
            window_start.borderless_switch_offer(&fullscreen, true),
            Some(BackendOverride::Dx12)
        );
        // Started in borderless fullscreen (DirectX 12), then F11 to a window: the next start is
        // Vulkan either way, so the switch decides nothing.
        let window = settings(false, false, BackendOverride::Auto);
        let dx12 = borderless(wgpu::Backend::Dx12, NVIDIA_VENDOR_ID);
        for borderless in [true, false] {
            assert_eq!(dx12.borderless_switch_offer(&window, borderless), None);
        }
        // MC_GPU_BACKEND decides.
        let forced = GraphicsApiStatus {
            env: Some(BackendOverride::Auto),
            ..window_start.clone()
        };
        assert_eq!(forced.borderless_switch_offer(&fullscreen, true), None);
        // A failure keeps Auto on Vulkan; off Windows there is no recommendation.
        let pinned = GraphicsApiStatus {
            auto_by_start: AutoByStart::always(BackendOverride::Vulkan),
            ..window_start.clone()
        };
        assert_eq!(pinned.borderless_switch_offer(&fullscreen, true), None);
        let elsewhere = GraphicsApiStatus {
            auto_by_start: AutoByStart::for_vendor(NVIDIA_VENDOR_ID, false),
            recommended: recommended_api(NVIDIA_VENDOR_ID, false),
            ..window_start
        };
        assert_eq!(elsewhere.borderless_switch_offer(&fullscreen, true), None);
    }

    /// The offer says which API and why, what happens without a restart, and what a restart
    /// leaves.
    #[test]
    fn the_restart_offer_says_why_and_what_a_restart_leaves() {
        let dx12 = borderless_offer(BackendOverride::Dx12, RestartLeaves::Nothing);
        assert_eq!(dx12.title, "Restart now to use DirectX 12?");
        assert_eq!(
            dx12.detail,
            "Borderless fullscreen is quicker on DirectX 12 with your graphics card. If not, \
             Aero Client switches at the next start."
        );
        assert_eq!((dx12.restart, dx12.not_now), ("Restart now", "Not now"));
        let vulkan = borderless_offer(BackendOverride::Vulkan, RestartLeaves::Server);
        assert_eq!(vulkan.title, "Restart now to use Vulkan?");
        assert_eq!(
            vulkan.detail,
            "Real fullscreen doesn't need DirectX 12 with your graphics card. If not, Aero \
             Client switches at the next start. Restarting leaves the server."
        );
        assert_eq!(
            (vulkan.restart, vulkan.not_now),
            ("Leave and restart", "Not now")
        );
        let replay = borderless_offer(BackendOverride::Dx12, RestartLeaves::Replay);
        assert!(
            replay.detail.ends_with(" Restarting closes the replay."),
            "{}",
            replay.detail
        );
        assert_eq!(replay.restart, "Leave and restart");
    }

    /// Video Settings follows the screen mode the game is in now: on NVIDIA with Auto, Fullscreen
    /// (F11) or VSync moves Auto's choice for the next start, and the notice says why.
    #[test]
    fn auto_follows_the_screen_mode_the_game_is_in_now() {
        // Started in a window on Vulkan; now in borderless fullscreen without VSync.
        let mut session = status(wgpu::Backend::Vulkan, NVIDIA_VENDOR_ID);
        assert!(!session.restart_needed(BackendOverride::Auto));
        session.refresh_screen_mode(&settings(true, false, BackendOverride::Auto));
        assert!(session.now_borderless_without_vsync);
        assert_eq!(
            label(BackendOverride::Auto, &session),
            "Graphics API: Auto (DirectX 12)"
        );
        assert!(session.restart_needed(BackendOverride::Auto));
        assert_eq!(
            restart_notice(BackendOverride::Auto, &session),
            "Borderless fullscreen is quicker on DirectX 12: restart to switch"
        );
        assert!(
            session.vulkan_borderless_is_composed(),
            "frames are composed now"
        );
        // With VSync on, Auto stays on Vulkan.
        session.refresh_screen_mode(&settings(true, true, BackendOverride::Auto));
        assert!(!session.restart_needed(BackendOverride::Auto));
        // Real fullscreen (Borderless Fullscreen off) too.
        session.exclusive_fullscreen = true;
        session.refresh_screen_mode(&settings(true, false, BackendOverride::Auto));
        assert!(!session.restart_needed(BackendOverride::Auto));

        // Started in borderless fullscreen on DirectX 12; now with VSync on.
        let mut dx12 = borderless(wgpu::Backend::Dx12, NVIDIA_VENDOR_ID);
        assert!(!dx12.restart_needed(BackendOverride::Auto));
        dx12.refresh_screen_mode(&settings(true, true, BackendOverride::Auto));
        assert_eq!(
            label(BackendOverride::Auto, &dx12),
            "Graphics API: Auto (Vulkan)"
        );
        assert_eq!(
            restart_notice(BackendOverride::Auto, &dx12),
            "Auto uses Vulkan from the next start: restart to switch now"
        );
        // An explicit choice keeps its own notice, whatever the screen mode.
        assert!(dx12.restart_needed(BackendOverride::Vulkan));
        assert_eq!(
            restart_notice(BackendOverride::Vulkan, &dx12),
            "Restart to apply the Graphics API (Vulkan)"
        );
        assert!(!dx12.restart_needed(BackendOverride::Dx12));

        // AMD: DirectX 12 whatever the screen mode.
        let mut amd = status(wgpu::Backend::Dx12, AMD_VENDOR_ID);
        for (fullscreen, vsync) in [(true, false), (true, true), (false, false)] {
            amd.refresh_screen_mode(&settings(fullscreen, vsync, BackendOverride::Auto));
            assert!(!amd.restart_needed(BackendOverride::Auto));
        }
    }

    /// On an NVIDIA GPU, DirectX 12 is the recommendation (and Auto's choice) for a start in
    /// borderless fullscreen without vsync, and a session on Vulkan there is told why.
    #[test]
    fn nvidia_in_borderless_fullscreen_without_vsync_is_recommended_directx_12() {
        let nvidia = borderless(wgpu::Backend::Dx12, NVIDIA_VENDOR_ID);
        assert_eq!(
            label(BackendOverride::Auto, &nvidia),
            "Graphics API: Auto (DirectX 12)"
        );
        assert_eq!(
            label(BackendOverride::Dx12, &nvidia),
            "Graphics API: DirectX 12 (Recommended)"
        );
        assert_eq!(
            label(BackendOverride::Vulkan, &nvidia),
            "Graphics API: Vulkan"
        );
        let lines = tooltip(BackendOverride::Auto, &nvidia);
        assert_eq!(lines[2], "DirectX 12, recommended for your NVIDIA GeForce");
        assert!(!nvidia.vulkan_borderless_is_composed());
        assert!(!lines.iter().any(|line| line.contains("compositor")));

        // The player chose Vulkan: its frames are composed there, unless NVIDIA's setting.
        let vulkan = borderless(wgpu::Backend::Vulkan, NVIDIA_VENDOR_ID);
        assert!(vulkan.vulkan_borderless_is_composed());
        let lines = tooltip(BackendOverride::Vulkan, &vulkan);
        assert!(lines.iter().any(|line| line.contains("desktop compositor")));
        assert!(lines
            .iter()
            .any(|line| line.contains("Prefer layered on DXGI Swapchain")));
        assert!(
            lines.iter().all(|line| line.chars().count() <= 56),
            "tooltip lines are not wrapped: {lines:?}"
        );

        // AMD, a window, real fullscreen or vsync: no such note.
        assert!(!borderless(wgpu::Backend::Vulkan, AMD_VENDOR_ID).vulkan_borderless_is_composed());
        assert!(!status(wgpu::Backend::Vulkan, NVIDIA_VENDOR_ID).vulkan_borderless_is_composed());
        assert_eq!(
            label(
                BackendOverride::Vulkan,
                &status(wgpu::Backend::Vulkan, NVIDIA_VENDOR_ID)
            ),
            "Graphics API: Vulkan (Recommended)"
        );
    }

    #[test]
    fn auto_shows_its_choice_and_the_recommended_api_is_marked() {
        let amd = status(wgpu::Backend::Dx12, AMD_VENDOR_ID);
        assert_eq!(
            label(BackendOverride::Auto, &amd),
            "Graphics API: Auto (DirectX 12)"
        );
        assert_eq!(
            label(BackendOverride::Dx12, &amd),
            "Graphics API: DirectX 12 (Recommended)"
        );
        assert_eq!(label(BackendOverride::Vulkan, &amd), "Graphics API: Vulkan");

        let nvidia = status(wgpu::Backend::Vulkan, NVIDIA_VENDOR_ID);
        assert_eq!(
            label(BackendOverride::Auto, &nvidia),
            "Graphics API: Auto (Vulkan)"
        );
        assert_eq!(
            label(BackendOverride::Vulkan, &nvidia),
            "Graphics API: Vulkan (Recommended)"
        );
        assert_eq!(
            label(BackendOverride::Dx12, &nvidia),
            "Graphics API: DirectX 12"
        );

        let intel = status(wgpu::Backend::Vulkan, 0x8086);
        for api in BackendOverride::ALL {
            assert!(!label(api, &intel).contains("Recommended"), "{api:?}");
        }
        assert_eq!(
            label(BackendOverride::Auto, &intel),
            "Graphics API: Auto (Vulkan)"
        );
    }

    /// A restart is offered exactly when the choice runs on another API than the session.
    #[test]
    fn a_restart_is_needed_only_for_another_api() {
        let amd = status(wgpu::Backend::Dx12, AMD_VENDOR_ID);
        assert!(
            !amd.restart_needed(BackendOverride::Auto),
            "Auto is DX12 here"
        );
        assert!(!amd.restart_needed(BackendOverride::Dx12));
        assert!(amd.restart_needed(BackendOverride::Vulkan));

        let nvidia = status(wgpu::Backend::Vulkan, NVIDIA_VENDOR_ID);
        assert!(!nvidia.restart_needed(BackendOverride::Auto));
        assert!(nvidia.restart_needed(BackendOverride::Dx12));

        let forced = GraphicsApiStatus {
            env: Some(BackendOverride::Dx12),
            ..status(wgpu::Backend::Dx12, NVIDIA_VENDOR_ID)
        };
        assert!(
            !forced.restart_needed(BackendOverride::Vulkan),
            "MC_GPU_BACKEND decides"
        );
    }

    #[test]
    fn the_tooltip_names_the_api_the_gpu_and_the_recommendation() {
        let amd = status(wgpu::Backend::Dx12, AMD_VENDOR_ID);
        let lines = tooltip(BackendOverride::Auto, &amd);
        assert_eq!(lines[1], "In use: DirectX 12 on Test GPU");
        assert_eq!(lines[2], "DirectX 12, recommended for your AMD Radeon");
        assert_eq!(
            lines.last().map(String::as_str),
            Some("A change applies when the game restarts.")
        );
        assert_eq!(
            tooltip(BackendOverride::Vulkan, &amd)
                .last()
                .map(String::as_str),
            Some("Restart to apply.")
        );

        let fell_back = GraphicsApiStatus {
            fell_back_from: Some(BackendOverride::Dx12),
            ..status(wgpu::Backend::Vulkan, 0x8086)
        };
        let lines = tooltip(BackendOverride::Auto, &fell_back);
        assert!(lines
            .iter()
            .any(|line| line == "DirectX 12 couldn't start on this PC."));
        assert!(
            !lines.iter().any(|line| line.contains("recommended")),
            "no recommendation for this vendor"
        );
    }
}
