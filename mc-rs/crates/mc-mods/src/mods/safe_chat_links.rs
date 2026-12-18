//! Safe Chat Links: pointing at a chat link or command shows exactly what a click will do.
//!
//! New in 1.2.0. Keep the `id` stable (it is the settings-file key); the `category` line must
//! name the mod's home in `crate::menu_layout`, which decides where the menu lists it (a test
//! keeps the two in step).
//!
//! **ON by default**, an exception to "a mod starts off". In vanilla a chat component's click
//! event is invisible: the hover text, if the server sent one, is all the player sees, so a
//! "click here" can open any web page, run any command as the player or put any text in the
//! chat box. ON adds what the click does under the server's hover text, in grey: `Opens
//! https://...` for a web link, `Runs /...` for a command, `Says in chat: ...` for a message
//! sent as the player, `Puts in your chat box: ...` for a suggestion. Without hover text the
//! line shows alone. A long target wraps, and only what a click really does is shown: nothing for a
//! link Chat Links (or its web-address check) would not open, and a command as the server would
//! receive it. 1.7.10 mode follows its own click rules (every click needs Chat Links there).
//! The client's own links (the screenshot line, `[COPY]`) and books stay as they were.
//!
//! Display only, nothing is sent. OFF is vanilla. The client side is `mc-client`'s
//! `app/mods/safe_chat_links.rs`. A saved settings file keeps its switch; one without this entry
//! takes ON (`tests/default_on_since_1_2_0.rs`).

use crate::category::Category;
use crate::descriptor::ModDescriptor;

/// The catalog entry's description.
const DESCRIPTION: &str = "On: when you point at a link or command in chat, its tooltip also \
                           says exactly what a click does: the web address it opens, the \
                           command it runs, the message it sends or the text it puts in your \
                           chat box. Off: like vanilla, only the server's own hover text shows.";

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "safe_chat_links",
    name: "Safe Chat Links",
    category: Category::Interface,
    description: DESCRIPTION,
    default_enabled: true,
    options: &[],
    hud_elements: &[],
};
