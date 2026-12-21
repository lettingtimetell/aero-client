//! HitFix: in 1.7.10 mode, what the server sends is applied every frame, the way 1.8.9 applies
//! it.
//!
//! Keep the `id` stable (it is the settings-file key); the `category` line must name the mod's
//! home in `crate::menu_layout`, which decides where the menu lists it (a test keeps the two in
//! step).
//!
//! **ON by default**, an exception to "a mod starts off". Vanilla 1.7.10 queues the packets it
//! receives and applies them once per tick, in `PlayerControllerMP.updateController`, so a hit,
//! a health change or a block can wait up to a tick (50 ms) before it shows. ON applies the queue
//! at the start of every frame as well (at most 1001 packets each time, like the tick's drain)
//! while a world is loaded. 1.8.9 already applies packets every frame, so this switch changes
//! nothing in 1.8.9 mode. Sending is not part of it: 1.7.10 mode always sends at once (Nagle's
//! algorithm off), as 1.8.9 does, with the switch on or off.
//!
//! A server can switch it off for the connection with a plugin message on `HitFixDisable`, and
//! back on with `HitFixEnable`; a new connection starts with the player's switch again. A message
//! on `HitFixcheck` is answered on `HitFixYes` with the same bytes, with the switch on or off.
//! OFF is vanilla 1.7.10's timing: packets once per tick. The client side is `mc-client`'s
//! `net/hitfix.rs`, `net/task_v5.rs` and `app/net_v5.rs`.

use crate::category::Category;
use crate::descriptor::ModDescriptor;

/// The catalog entry's description.
const DESCRIPTION: &str = "On: in 1.7.10 mode, what the server sends shows the frame it \
                           arrives, not up to a tick later, as in 1.8.9: hits, health and \
                           blocks show sooner. A server can turn it off. Off: once a tick, as \
                           in vanilla 1.7.10. 1.8.9 mode always works the On way.";

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "hitfix",
    name: "HitFix",
    category: Category::Pvp,
    description: DESCRIPTION,
    default_enabled: true,
    options: &[],
    hud_elements: &[],
};
