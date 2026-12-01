//! The Chat mod's "Unicode font for symbols".
//!
//! A symbol is drawn the way the unicode font draws it: a character the resource pack's
//! `ascii.png` leaves blank comes from the unicode font, a character the pack's own unicode page
//! leaves blank comes from the default pack's page, and a symbol's shadow (with Symbol shadows
//! on) and bold copy sit half a pixel off instead of a whole one. It is a property of the font,
//! so like "Symbol shadows" (`super::w18_fa`) it applies to all text and works with the Chat mod
//! on or off; off (the default) is vanilla. The font half is
//! [`mc_ui::font::FontRenderer::set_unicode_symbols`].
//!
//! Hook: In `build_ui`, once per frame, beside Symbol shadows: a `u64`
//! compare and a `bool` compare, and while the option is on one more `u64` compare. A language
//! or Force Unicode Font change can replace the font renderer (`relayout`), so the option is
//! compared with the live renderer every frame rather than pushed once. The pack stack's
//! [`mc_ui::font::UnicodeFallback`] is scanned the first frame the option is on, and again after
//! a resource reload or a new renderer, never while it is off.

use mc_mods::mods::chat::UNICODE_SYMBOLS;
use mc_mods::ModSettings;

use super::super::Client;
use super::x2_chat::CHAT;

/// The option, as last read (`Client::w28_symbols`).
#[derive(Debug, Default)]
pub(crate) struct SymbolsState {
    /// The settings generation `wanted` was read at (0 = never; the store starts at 1).
    seen: u64,
    /// "Unicode font for symbols".
    wanted: bool,
}

impl SymbolsState {
    /// The option's value, re-read only when the settings changed.
    fn wanted(&mut self, settings: &ModSettings) -> bool {
        if self.seen != settings.generation() {
            self.seen = settings.generation();
            self.wanted = settings.bool(CHAT, UNICODE_SYMBOLS);
        }
        self.wanted
    }
}

impl Client {
    /// Keep the font's "Unicode font for symbols" in step with
    /// the Chat mod's option, and, while it is on, give the font the pack stack's
    /// [`mc_ui::font::UnicodeFallback`] (scanned once per resource generation).
    pub(crate) fn w28_unicode_symbols(&mut self) {
        let wanted = self.w28_symbols.wanted(&self.mods.settings);
        if self.font.unicode_symbols() != wanted {
            self.font.set_unicode_symbols(wanted);
        }
        if wanted {
            let generation = self.assets.resources.generation();
            if self.font.unicode_fallback_generation() != Some(generation) {
                let fallback = mc_ui::font::UnicodeFallback::load(&self.assets.resources);
                self.font.set_unicode_fallback(generation, fallback);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};

    /// A client on the real assets. `None` = skip without the vanilla jar (`MC_JARS_DIR`).
    fn client() -> Option<(Client, tempfile::TempDir)> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("SKIP: no vanilla jar in this checkout");
            return None;
        }
        let client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        Some((client, dir))
    }

    /// The option reaches the client's font, also with the Chat mod off, and a replaced font
    /// renderer gets it again.
    #[test]
    fn the_option_reaches_the_font_with_chat_off_and_after_a_relayout() {
        let Some((mut client, _dir)) = client() else {
            return;
        };
        assert!(!client.mods.settings.enabled(CHAT));
        client.w28_unicode_symbols();
        assert!(!client.font.unicode_symbols(), "off by default: vanilla");
        client.mods.settings.set_bool(CHAT, UNICODE_SYMBOLS, true);
        client.w28_unicode_symbols();
        assert!(client.font.unicode_symbols());
        client.font = mc_ui::font::FontRenderer::load(&client.assets.resources, false, false)
            .expect("rebuilt font");
        assert!(!client.font.unicode_symbols());
        client.w28_unicode_symbols();
        assert!(
            client.font.unicode_symbols(),
            "re-applied to the new renderer"
        );
        client.mods.settings.set_bool(CHAT, UNICODE_SYMBOLS, false);
        client.w28_unicode_symbols();
        assert!(!client.font.unicode_symbols());
    }

    /// The pack stack's unicode fallback is scanned only while the option is on, once per
    /// resource generation, and again for a reloaded pack stack or a new font renderer.
    #[test]
    fn the_unicode_fallback_is_scanned_once_per_pack_stack_while_the_option_is_on() {
        let Some((mut client, _dir)) = client() else {
            return;
        };
        let generation = client.assets.resources.generation();
        client.w28_unicode_symbols();
        assert_eq!(
            client.font.unicode_fallback_generation(),
            None,
            "never scanned while the option is off"
        );
        client.mods.settings.set_bool(CHAT, UNICODE_SYMBOLS, true);
        client.w28_unicode_symbols();
        assert_eq!(client.font.unicode_fallback_generation(), Some(generation));
        // A new pack stack (the font's `ascii.png` is read again) and a new renderer.
        client
            .font
            .reload_ascii(&client.assets.resources)
            .expect("reload");
        assert_eq!(client.font.unicode_fallback_generation(), None);
        client.w28_unicode_symbols();
        assert_eq!(client.font.unicode_fallback_generation(), Some(generation));
        client.font = mc_ui::font::FontRenderer::load(&client.assets.resources, false, false)
            .expect("rebuilt font");
        client.w28_unicode_symbols();
        assert_eq!(client.font.unicode_fallback_generation(), Some(generation));
        // The vanilla jar alone overrides nothing: no glyph moves to the default page.
        let mut mesh = mc_ui::font::TextMesh::new();
        client
            .font
            .draw_string(&mut mesh, "\u{25b2}\u{2c4}", 0.0, 0.0, -1, false);
        assert!(mesh
            .glyphs
            .iter()
            .all(|glyph| matches!(glyph.texture, mc_ui::font::FontTexture::UnicodePage(_))));
    }

    /// The hook is in `build_ui`, once, right after Symbol shadows'.
    #[test]
    fn the_hook_is_wired_once_beside_symbol_shadows() {
        let driver = include_str!("../driver.rs");
        assert_eq!(driver.matches("self.w28_unicode_symbols();").count(), 1);
        let shadows = driver
            .find("self.w18_fa_symbol_shadows();")
            .expect("FA hook");
        let symbols = driver.find("self.w28_unicode_symbols();").expect("hook");
        assert!(
            symbols > shadows && symbols - shadows < 200,
            "beside Symbol shadows"
        );
    }
}
