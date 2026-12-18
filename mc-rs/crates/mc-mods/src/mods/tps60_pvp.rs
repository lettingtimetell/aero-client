//! 60 TPS PvP Mode: on a server that supports it, fights run at 60 ticks per second.
//!
//! Keep the `id` stable (it is the settings-file key); the `category` line must name the mod's
//! home in `crate::menu_layout`, which decides where the menu lists it (a test keeps the two in
//! step).
//!
//! **ON by default**, an exception to "a mod starts off": it changes nothing until a server
//! offers the mode. A server that supports it announces the `AERO|TPS` channel when the player
//! joins; only then does the client answer, saying whether this switch is on. The server may
//! then put the player in a group whose members' clients run their input, clicks, movement and
//! each other's movement at 60 sub-ticks per second instead of 20, while the rest of the world
//! stays at 20. On any other server nothing is sent and nothing changes. OFF tells such a server
//! that the player stays at 20 ticks per second. The client side is `mc-client`'s `tps` module
//! and `app/tps60.rs`; F3 shows the mode's state while connected.

use crate::category::Category;
use crate::descriptor::ModDescriptor;

/// The catalog entry's description.
const DESCRIPTION: &str = "On: on a server that offers it, your fights run at 60 ticks per \
                           second instead of 20, so clicks, movement and the players you fight \
                           update three times as often. It changes nothing on other servers. \
                           Off: you always play at the normal 20 ticks per second.";

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "tps60_pvp",
    name: "60 TPS PvP Mode",
    category: Category::Pvp,
    description: DESCRIPTION,
    default_enabled: true,
    options: &[],
    hud_elements: &[],
};
