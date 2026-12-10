//! Raw Mouse Input: Reads mouse movement straight from the device, without OS acceleration.
//!
//! Keep the `id` stable (it is the settings-file key); the
//! `category` line must name the mod's home in `crate::menu_layout`, which decides where the
//! menu lists it (a test keeps the two in step).
//!
//! **OFF by default**: OFF is vanilla LWJGL 2's
//! path, OS pointer positions re-centred right after the event pump whenever the pointer moved
//! (`mc_render`'s `poll_pointer_look`), so Windows' pointer speed and "Enhance pointer
//! precision" apply as in vanilla 1.8.9 and 1.7.10. ON reads the device counts instead
//! (`WM_INPUT` through winit's `DeviceEvent::MouseMotion`) and ignores both, which no vanilla
//! setting does: the description says so.
//!
//! Earlier builds started ON. Every save writes every mod's switch, so a saved settings file
//! keeps the one it holds; only a first start, or a file without this entry, takes OFF
//! (`tests/raw_input_default.rs`). The switch reaches the shell through
//! `mc_render::InputState::set_os_pointer_look` (`m3_controls.rs`). On Wayland, which lets no
//! program move the pointer, OFF cannot work and the look stays on the device counts whatever
//! the switch says (`mc_render::WindowSystem::moves_pointer`); the mod menu says so there.

use crate::category::Category;
use crate::descriptor::ModDescriptor;

/// The catalog entry's description.
#[cfg(windows)]
const DESCRIPTION: &str = "On: mouse look reads the device directly, so Windows' pointer speed \
                           and \"Enhance pointer precision\" do not change it. Off: it follows \
                           the Windows pointer, speed and acceleration included, like vanilla \
                           1.8.9 and 1.7.10.";

/// Elsewhere the pointer is the desktop's, and Wayland has no OFF at all.
#[cfg(not(windows))]
const DESCRIPTION: &str = "On: mouse look reads the mouse directly, with no pointer speed or \
                           acceleration. Off: it follows the desktop's pointer, speed and \
                           acceleration included, like vanilla 1.8.9 and 1.7.10. On Wayland look \
                           always reads the mouse directly.";

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "raw_input",
    name: "Raw Mouse Input",
    category: Category::Controls,
    description: DESCRIPTION,
    default_enabled: false,
    options: &[],
    hud_elements: &[],
};
