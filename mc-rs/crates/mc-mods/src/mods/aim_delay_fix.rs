//! Aim Delay Fix: clicks and the block outline aim where the crosshair points.
//!
//! Added in 1.1.3. Keep the `id` stable (it is the settings-file key); the `category` line
//! must name the mod's home in `crate::menu_layout`, which decides where the menu lists it (a
//! test keeps the two in step).
//!
//! **ON by default**, an exception to "a mod starts off". Vanilla 1.8.9
//! aims every click (`EntityRenderer.getMouseOver(1.0F)` at the top of `Minecraft.runTick`) and
//! the block outline (`getMouseOver(partialTicks)`) with `EntityLivingBase.getLook`, whose yaw is
//! `rotationYawHead`. The player's tick copies that from `rotationYaw` once per tick
//! (`EntityPlayer.updateEntityActionState`), so after a fast turn both trail the crosshair by up
//! to one tick (50 ms). ON aims the local player with `Entity.getLook` instead: `rotationYaw`,
//! the yaw the camera shows. OFF is vanilla 1.8.9.
//!
//! Only the yaw changes. The pitch and the eye are the current ones either way, the head yaw
//! itself (the player model) is untouched, and a spectated entity aims as before. Packets go
//! out when and in the order vanilla sends them; only what a click hits can differ. A click goes
//! out before its tick's movement packet, so the server learns the new look just after the
//! click. 1.7.10 mode is not affected: its `getLook` reads `rotationYaw`, so its clicks and its
//! outline always aim with the camera's yaw. The client side is
//! `Client::m3_local_aim_yaw` (`mc-client`'s `m3_controls.rs`), read by the tick pick
//! (`Session::tick_pick_ray`) and the outline (`update_render_hit_result`). A saved settings
//! file keeps its switch; one without this entry, as every earlier build wrote, takes ON
//! (`tests/aim_delay_fix_default.rs`).

use crate::category::Category;
use crate::descriptor::ModDescriptor;

/// The catalog entry's description.
const DESCRIPTION: &str = "On: clicks and the block outline go exactly where your crosshair \
                           points. Off: like vanilla 1.8.9, they follow where you looked on the \
                           last game tick, which trails a fast turn by one tick (50 ms). 1.7.10 \
                           mode is not affected: its clicks always go where the crosshair \
                           points.";

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "aim_delay_fix",
    name: "Aim Delay Fix",
    category: Category::Controls,
    description: DESCRIPTION,
    default_enabled: true,
    options: &[],
    hud_elements: &[],
};
