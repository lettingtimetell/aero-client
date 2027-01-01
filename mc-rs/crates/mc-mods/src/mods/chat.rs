//! Chat: stack repeated messages, timestamps, background, shadow, raise, right-click copy.
//!
//! Keep the `id` stable (it is the settings-file key); the
//! `category` line must name the mod's home in `crate::menu_layout`, which decides where the
//! menu lists it (a test keeps the two in step).
//!
//! Vanilla's own chat sliders (scale, width,
//! height, text opacity, visibility) stay in vanilla's Chat Settings and are not duplicated.
//! "Stack repeated messages" defaults to **on**. Every other
//! default is vanilla's look, so enabling the mod changes only stacking (and right-click,
//! which vanilla's chat ignores).
//!
//! * The chat input always takes 256 characters, by design without an option. The old
//!   "256 Character Chat" toggle (`long_chat`) is gone; a settings file that
//!   still has it loads unchanged (the key is kept as an unknown option, without a warning).
//! * [`KEEP_CHAT`] and [`HISTORY_LENGTH`] apply **whether or not the Chat module is on**: chat
//!   and the sent-message history survive leaving a server, server switches and the title screen
//!   for the whole client run, and the scrollback holds 1000 lines. Vanilla is Keep off with 100
//!   lines. The client half is `mc-client/src/app/mods/x2_chat.rs`.
//!
//! [`SYMBOL_SHADOWS`] ("symbols in the chat dont render with a
//! background shadow like text"). Vanilla 1.8.9 draws the shadow of a symbol (a glyph
//! `ascii.png` does not have: hearts, stars, check marks, arrows) exactly under the symbol, so
//! none shows. On, it sits one pixel down and right like a letter's, in every text with a
//! shadow. It applies **whether or not the Chat module is on**; default on by design, off is
//! vanilla. The client half is `mc-client/src/app/mods/w18_fa.rs`.
//!
//! [`UNICODE_SYMBOLS`] ("Unicode font for symbols"): symbols are drawn the way the unicode
//! font draws them. Vanilla 1.8.9 already takes every character outside `ascii.png`'s 256
//! (hearts, arrows, `˄ ˅ ˂ ˃ ▲ ▼`) from the unicode pages, but with the default font's
//! offsets: its shadow a whole pixel off (hidden under it in vanilla, a whole pixel down and
//! right with Symbol shadows) and a bold copy a whole pixel right, where the unicode font uses
//! half a pixel, one texel of its 16-pixel cells. On, a symbol takes the unicode font's half
//! pixel (its shadow only where Symbol shadows shows it), and a character inside the 256
//! whose cell the resource pack left empty (vanilla draws nothing there, one pixel wide)
//! comes from the unicode font with its width. A resource pack can also ship its own
//! `unicode_page_XX.png`; where that page leaves a cell empty that the game's own page draws
//! (vanilla draws nothing there), the character comes from the game's page with the game's
//! width, while a cell the pack draws keeps the pack's drawing. Like Symbol shadows it is a
//! property of the font, so it applies to all text and **whether or not the Chat module is
//! on**; off (the default) is vanilla. The client half is
//! `mc-client/src/app/mods/w28_symbols.rs`.
//!
//! [`HIDE_KEY`] ("Hide/show key"): a press in game (no screen open) hides the chat lines drawn over
//! the game, and the next press shows them again. Messages still arrive and are kept while the
//! chat is hidden, and opening the chat (T or /) shows them as usual. Only the drawing changes:
//! vanilla's "Chat: Shown/Hidden" setting is never touched and nothing is sent to the server. The
//! hidden state is not saved: the chat starts shown at every launch, and taking the key away shows
//! it again. Not set by default, and it works **whether or not the Chat module is on**. The client
//! half is `mc-client/src/app/mods/toggle_chat.rs`, the drawing `mc-ui`'s `ChatLog::set_hidden`.

use crate::category::Category;
use crate::descriptor::{ModDescriptor, OptionDescriptor, OptionKind, OptionValue};

/// "Keep chat between servers": the option id.
pub const KEEP_CHAT: &str = "keep_chat";
/// "History length", in display lines: the option id.
pub const HISTORY_LENGTH: &str = "history_length";
/// The smallest history length: vanilla's 100 (`GuiNewChat`'s cap).
pub const HISTORY_MIN: f32 = 100.0;
/// The largest history length.
pub const HISTORY_MAX: f32 = 5000.0;
/// "Symbol shadows": the option id.
pub const SYMBOL_SHADOWS: &str = "symbol_shadows";
/// "Unicode font for symbols": the option id.
pub const UNICODE_SYMBOLS: &str = "unicode_symbols";
/// "Hide/show key": the option id.
pub const HIDE_KEY: &str = "hide_key";

static OPTIONS: [OptionDescriptor; 11] = [
    OptionDescriptor {
        id: "stack",
        label: "Stack repeated messages",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "A message identical to the one before it becomes one line with (x2).",
    },
    OptionDescriptor {
        id: "timestamps",
        label: "Timestamps",
        kind: OptionKind::Choice {
            choices: &["Off", "12-hour", "24-hour"],
        },
        default: OptionValue::Choice(0),
        description: "Applies to new messages.",
    },
    OptionDescriptor {
        id: "background_opacity",
        label: "Background opacity",
        kind: OptionKind::Slider {
            min: 0.0,
            max: 100.0,
            step: 5.0,
            unit: "%",
            decimals: 0,
        },
        default: OptionValue::Float(100.0),
        description: "100% is vanilla's backdrop.",
    },
    OptionDescriptor {
        id: "text_shadow",
        label: "Text shadow",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "",
    },
    OptionDescriptor {
        id: "raise",
        label: "Raise above health bar",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(false),
        description: "Moves chat up 12 pixels.",
    },
    OptionDescriptor {
        id: "copy",
        label: "Right-click to copy",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "With chat open, right-click a line to copy its text.",
    },
    OptionDescriptor {
        id: KEEP_CHAT,
        label: "Keep chat between servers",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "Keeps chat and the messages you sent when you leave a server or go to the \
                      title screen, until you quit the game. Works even with Chat off. Off: the \
                      title screen clears chat, as in vanilla.",
    },
    OptionDescriptor {
        id: HISTORY_LENGTH,
        label: "History length",
        kind: OptionKind::Slider {
            min: HISTORY_MIN,
            max: HISTORY_MAX,
            step: 100.0,
            unit: " lines",
            decimals: 0,
        },
        default: OptionValue::Float(1000.0),
        description: "How many chat lines you can scroll back through. Works even with Chat \
                      off. 100 is vanilla.",
    },
    OptionDescriptor {
        id: SYMBOL_SHADOWS,
        label: "Symbol shadows",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "Hearts, stars, check marks and other symbols get the same drop shadow as \
                      letters, in chat and everywhere else text has one. Works even with Chat \
                      off. Off is vanilla: a symbol's shadow is hidden under it.",
    },
    OptionDescriptor {
        id: UNICODE_SYMBOLS,
        label: "Unicode font for symbols",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(false),
        description: "Draws symbols the way the unicode font does, in all text: their shadow \
                      (with Symbol shadows on) and bold copy sit half a pixel off instead of a \
                      whole one, and a character your resource pack leaves blank comes from \
                      the unicode font, the game's own where the pack's is blank too. Works \
                      even with Chat off. Off is vanilla.",
    },
    OptionDescriptor {
        id: HIDE_KEY,
        label: "Hide/show key",
        kind: OptionKind::Keybind,
        default: OptionValue::Key(0),
        description: "Press it in game to hide the chat, and again to show it. Messages still \
                      arrive while it is hidden. Works even with Chat off. Not set by default.",
    },
];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "chat",
    name: "Chat",
    category: Category::Chat,
    description: "Stack repeats, timestamps, background, raise and copy. Chat history is kept \
                  between servers either way (see History).",
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &[],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu_rules::{applies_while_off, groups_for, settings_layout};

    /// "Symbol shadows" is on by default, works with the Chat mod
    /// off (the settings window must not say it waits for the mod), and has its own heading.
    #[test]
    fn symbol_shadows_is_on_by_default_and_applies_with_chat_off() {
        let option = DESCRIPTOR.option(SYMBOL_SHADOWS).expect("the option");
        assert_eq!(option.default, OptionValue::Bool(true));
        assert!(matches!(option.kind, OptionKind::Toggle));
        assert!(
            !DESCRIPTOR.default_enabled,
            "Chat itself stays off by default"
        );
        assert!(applies_while_off(DESCRIPTOR.id, SYMBOL_SHADOWS));
        let group = groups_for(DESCRIPTOR.id)
            .find(|group| group.options.contains(&SYMBOL_SHADOWS))
            .expect("a heading");
        assert_eq!(group.title, "All text");
        let index = DESCRIPTOR.option_index(SYMBOL_SHADOWS).expect("index");
        assert!(settings_layout(&DESCRIPTOR).options().any(|i| i == index));
    }

    /// "Hide/show key" is a key that is not set by default and works with the Chat mod off.
    #[test]
    fn the_hide_key_is_not_set_by_default_and_works_with_chat_off() {
        let option = DESCRIPTOR.option(HIDE_KEY).expect("the option");
        assert!(matches!(option.kind, OptionKind::Keybind));
        assert_eq!(option.default, OptionValue::Key(0));
        assert!(applies_while_off(DESCRIPTOR.id, HIDE_KEY));
    }

    /// "Unicode font for symbols" is off by default
    /// (vanilla), works with the Chat mod off, and sits under "All text" with Symbol shadows.
    #[test]
    fn unicode_symbols_is_off_by_default_and_applies_to_all_text_with_chat_off() {
        let option = DESCRIPTOR.option(UNICODE_SYMBOLS).expect("the option");
        assert_eq!(option.default, OptionValue::Bool(false));
        assert!(matches!(option.kind, OptionKind::Toggle));
        assert_eq!(option.label, "Unicode font for symbols");
        assert!(applies_while_off(DESCRIPTOR.id, UNICODE_SYMBOLS));
        let group = groups_for(DESCRIPTOR.id)
            .find(|group| group.options.contains(&UNICODE_SYMBOLS))
            .expect("a heading");
        assert_eq!(group.title, "All text");
        assert_eq!(group.options, [SYMBOL_SHADOWS, UNICODE_SYMBOLS]);
        let index = DESCRIPTOR.option_index(UNICODE_SYMBOLS).expect("index");
        assert!(settings_layout(&DESCRIPTOR).options().any(|i| i == index));
    }
}
