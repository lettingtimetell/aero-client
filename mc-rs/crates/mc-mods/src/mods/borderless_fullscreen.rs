//! Borderless Fullscreen: Makes fullscreen a borderless window, for instant alt-tab.
//!
//! Keep the `id` stable (it is the settings-file key); the
//! `category` line must name the mod's home in `crate::menu_layout`, which decides where the
//! menu lists it (a test keeps the two in step).
//!
//! **ON by default**: ON is
//! mc-rs's F11 as it always was, `Fullscreen::Borderless`. Measured from Windows' presentation
//! events on NVIDIA, vsync off: DirectX 12 there is "Hardware: Independent Flip" (0.8 ms input
//! to photon, as fast as real fullscreen), while Vulkan goes through the desktop compositor
//! (7.4 ms at 360 Hz) unless the driver's per-program "Vulkan/OpenGL present method" is
//! "Prefer layered on DXGI Swapchain"; the Graphics API's Auto picks DirectX 12 for such a start
//! (`mc_render::context::API_RECOMMENDATIONS`). OFF makes F11 an exclusive video-mode switch, as
//! LWJGL 2 did; that is opt-in only. The window side is `mc_render::shell::apply_fullscreen`,
//! reached through `ShellApp::wants_exclusive_fullscreen`. Wayland has no exclusive fullscreen
//! (`mc_render::WindowSystem::has_exclusive_fullscreen`): F11 is borderless there either way, and
//! the mod menu says so.

use crate::category::Category;
use crate::descriptor::ModDescriptor;

/// The catalog entry's description.
#[cfg(windows)]
const DESCRIPTION: &str = "On: F11 fullscreen is a borderless window, with instant alt-tab. On \
                           DirectX 12 (Auto's choice when the game starts in it without VSync) \
                           it is as quick as real fullscreen; on Vulkan an NVIDIA card by \
                           default sends it through the desktop compositor, a refresh or two \
                           later. Off: F11 switches the monitor's video mode (exclusive).";

/// Elsewhere Wayland has no video-mode switch.
#[cfg(not(windows))]
const DESCRIPTION: &str = "On: F11 fullscreen is a borderless window, with instant alt-tab. \
                           Off: F11 switches the monitor's video mode (exclusive), except on \
                           Wayland, where fullscreen is always borderless.";

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "borderless_fullscreen",
    name: "Borderless Fullscreen",
    category: Category::Controls,
    description: DESCRIPTION,
    default_enabled: true,
    options: &[],
    hud_elements: &[],
};
