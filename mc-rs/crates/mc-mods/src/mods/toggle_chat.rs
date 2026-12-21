//! Toggle Chat: press a key to hide or show the chat.
//!
//! Keep the `id`s stable (they are the settings-file keys); the `category` line must name the
//! mod's home in `crate::menu_layout`, which decides where the menu lists it (a test keeps the
//! two in step).
//!
//! A press of the key in game (no screen open) hides the chat lines drawn over the game, and the
//! next press shows them again. Messages still arrive and are kept while the chat is hidden, and
//! opening the chat (T or /) shows them as usual. Only the drawing changes: vanilla's "Chat:
//! Shown/Hidden" setting is never touched and nothing is sent to the server. The hidden state is
//! not saved: the chat starts shown at every launch, and turning the mod off shows it again. The
//! key is not set by default.
//!
//! The client side is `mc-client`'s `app/mods/toggle_chat.rs`; the drawing is `mc-ui`'s
//! `ChatLog::set_hidden`.

use crate::category::Category;
use crate::descriptor::{ModDescriptor, OptionDescriptor, OptionKind, OptionValue};

/// The key option's id.
pub const KEY: &str = "key";

static OPTIONS: [OptionDescriptor; 1] = [OptionDescriptor {
    id: KEY,
    label: "Hide/show key",
    kind: OptionKind::Keybind,
    default: OptionValue::Key(0),
    description: "Hides the chat, or shows it again. Works in game, once per press. Not set by \
                  default.",
}];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "toggle_chat",
    name: "Toggle Chat",
    category: Category::Interface,
    description: "Press a key to hide or show the chat.",
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &[],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_key_not_set_by_default_and_the_mod_off() {
        assert_eq!(DESCRIPTOR.id, "toggle_chat");
        assert!(!DESCRIPTOR.default_enabled);
        assert!(DESCRIPTOR.hud_elements.is_empty());
        assert_eq!(OPTIONS.len(), 1);
        assert_eq!(OPTIONS[0].id, KEY);
        assert!(matches!(OPTIONS[0].kind, OptionKind::Keybind));
        assert_eq!(
            OPTIONS[0].default,
            OptionValue::Key(0),
            "unbound by default"
        );
    }
}
