//! Quick Respawn: the death screen's Respawn button works the moment the screen appears.
//!
//! New in 1.2.0. Keep the `id` stable (it is the settings-file key); the `category` line must
//! name the mod's home in `crate::menu_layout`, which decides where the menu lists it (a test
//! keeps the two in step).
//!
//! **ON by default**, an exception to "a mod starts off". Vanilla 1.8.9's `GuiGameOver`
//! disables both of its buttons for its first 20 ticks (`enableButtonsTimer`), so a click meant
//! for the fight cannot press one, and the player waits a second before Respawn answers. ON
//! enables Respawn at once. The buttons that leave the server keep the wait: "Title screen"
//! enables after the same second and still opens vanilla's confirmation (`GuiYesNo`, whose
//! buttons wait another second), and a hardcore world's single "Leave server" button, which
//! disconnects without asking, waits as in vanilla. So a stray click can only respawn the
//! player sooner; it never takes them off the server.
//!
//! The respawn request is vanilla's `C16PacketClientStatus(PERFORM_RESPAWN)`, sent sooner: the
//! server accepts it whenever the player is dead (`NetHandlerPlayServer.processClientStatus`).
//! The death screen that comes back while the server answers keeps vanilla's wait, so the
//! request goes out at most once a second after the first, as in vanilla. 1.7.10's
//! `GuiGameOver` has the same wait, and 1.7.10 mode the same fix. OFF is vanilla. The client
//! side is `mc-client`'s `app/mods/quick_respawn.rs` and `mc_ui`'s
//! `GameOverScreen::with_respawn_at_once`. A saved settings file keeps its switch; one without
//! this entry takes ON (`tests/default_on_since_1_2_0.rs`).

use crate::category::Category;
use crate::descriptor::ModDescriptor;

/// The catalog entry's description.
const DESCRIPTION: &str = "On: the Respawn button on the death screen works the moment you \
                           die. Off: like vanilla, the death screen ignores clicks for its \
                           first second. The buttons that leave the server keep that wait \
                           either way, and Title screen still asks first.";

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "quick_respawn",
    name: "Quick Respawn",
    category: Category::Interface,
    description: DESCRIPTION,
    default_enabled: true,
    options: &[],
    hud_elements: &[],
};
