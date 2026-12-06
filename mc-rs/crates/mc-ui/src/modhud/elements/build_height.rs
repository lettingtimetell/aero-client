//! Build Height's readout (`build_height`): `12 blocks to limit`, the blocks you can still stack
//! up before the build limit (`HudData::build_height_left`, see `mc_mods::mods::build_height`).
//!
//! * Drawn only while a limit applies (a Bed Wars game on a known map, or the custom height) and
//!   the "Blocks left" setting is on. Edit HUD shows a sample while no limit applies.
//! * On a map whose height the network's wiki gives differently the number carries a `?`
//!   (`12? blocks to limit`).
//! * The text is rebuilt only when the number or the style changes; with a box, the box is as
//!   wide as a three-digit readout, so it does not twitch as the number changes.

use std::fmt::Write as _;

use mc_mods::ModSettings;

use crate::font::FontRenderer;
use crate::modhud::elements::fps::{draw_readout, readout_size};
use crate::modhud::{HudCtx, HudElement, HudTextStyle};
use crate::widget::DrawList;

/// The mod's id (also its element's).
const ID: &str = "build_height";
/// The number Edit HUD shows while no limit applies.
const SAMPLE: i32 = 12;

/// The `build_height` element.
#[derive(Debug)]
pub struct BuildHeightElement {
    style: HudTextStyle,
    show: bool,
    /// What `text` was built from; `None` forces a rebuild.
    shown: Option<(i32, bool)>,
    /// The font layout generation `min_width` was measured with.
    font_generation: u64,
    /// The box width of the widest usual readout.
    min_width: f32,
    text: String,
    scratch: String,
    size: (f32, f32),
}

impl Default for BuildHeightElement {
    fn default() -> Self {
        BuildHeightElement {
            style: HudTextStyle::default(),
            show: true,
            shown: None,
            font_generation: u64::MAX,
            min_width: 0.0,
            text: String::new(),
            scratch: String::new(),
            size: (0.0, 0.0),
        }
    }
}

/// `12 blocks to limit`, `1 block to limit`; `?` after the number when `unsure`.
fn write_text(out: &mut String, left: i32, unsure: bool) {
    let mark = if unsure { "?" } else { "" };
    let noun = if left == 1 { "block" } else { "blocks" };
    let _ = write!(out, "{left}{mark} {noun} to limit");
}

impl HudElement for BuildHeightElement {
    fn id(&self) -> (&'static str, &'static str) {
        (ID, ID)
    }

    fn sync(&mut self, settings: &ModSettings) {
        self.style = HudTextStyle::read(settings, ID);
        self.show = settings.bool(ID, "show_count");
        self.shown = None;
        self.font_generation = u64::MAX;
    }

    fn layout(&mut self, ctx: &HudCtx<'_>, font: &FontRenderer) -> Option<(f32, f32)> {
        if !self.show {
            return None;
        }
        let value = match ctx.data.build_height_left {
            Some(left) => (left, ctx.data.build_height_unsure),
            None if ctx.editing => (SAMPLE, false),
            None => return None,
        };
        if font.layout_generation() != self.font_generation {
            self.font_generation = font.layout_generation();
            self.scratch.clear();
            write_text(&mut self.scratch, 888, true);
            self.style.decorate(&self.scratch, &mut self.text);
            self.min_width = self.style.size(font, &self.text).0;
            self.shown = None;
        }
        if self.shown != Some(value) {
            self.shown = Some(value);
            self.scratch.clear();
            write_text(&mut self.scratch, value.0, value.1);
            self.style.decorate(&self.scratch, &mut self.text);
            self.size = readout_size(&self.style, font, &self.text, self.min_width);
        }
        Some(self.size)
    }

    fn draw(&mut self, _ctx: &HudCtx<'_>, font: &mut FontRenderer, d: &mut DrawList) {
        mc_core::profile_scope!("hud.mod.build_height");
        draw_readout(&self.style, d, font, &self.text, self.size.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modhud::HudData;
    use crate::widget::test_support::uniform_font;

    fn ctx<'a>(data: &'a HudData, settings: &'a ModSettings, editing: bool) -> HudCtx<'a> {
        HudCtx {
            data,
            settings,
            screen: (640.0, 360.0),
            pixel_scale: 2.0,
            editing,
        }
    }

    #[test]
    fn the_readout_shows_the_blocks_left_and_marks_disputed_maps() {
        let settings = ModSettings::new();
        let font = uniform_font();
        let mut element = BuildHeightElement::default();
        element.sync(&settings);
        let mut data = HudData {
            build_height_left: Some(12),
            ..HudData::default()
        };
        let first = element
            .layout(&ctx(&data, &settings, false), &font)
            .unwrap();
        assert_eq!(element.text, "12 blocks to limit");
        let ptr = element.text.as_ptr();
        element.layout(&ctx(&data, &settings, false), &font);
        assert_eq!(element.text.as_ptr(), ptr, "same number: no rebuild");
        data.build_height_left = Some(1);
        let second = element
            .layout(&ctx(&data, &settings, false), &font)
            .unwrap();
        assert_eq!(element.text, "1 block to limit");
        assert_eq!(first, second, "the box keeps its width");
        data.build_height_left = Some(0);
        element.layout(&ctx(&data, &settings, false), &font);
        assert_eq!(element.text, "0 blocks to limit");
        data.build_height_left = Some(7);
        data.build_height_unsure = true;
        element.layout(&ctx(&data, &settings, false), &font);
        assert_eq!(element.text, "7? blocks to limit");
    }

    #[test]
    fn nothing_without_a_limit_or_with_the_readout_off_and_a_sample_in_edit_hud() {
        let mut settings = ModSettings::new();
        let font = uniform_font();
        let mut element = BuildHeightElement::default();
        element.sync(&settings);
        let data = HudData::default();
        assert!(element
            .layout(&ctx(&data, &settings, false), &font)
            .is_none());
        assert!(element
            .layout(&ctx(&data, &settings, true), &font)
            .is_some());
        assert_eq!(element.text, "12 blocks to limit");
        settings.set_bool(ID, "show_count", false);
        element.sync(&settings);
        let with_limit = HudData {
            build_height_left: Some(3),
            ..HudData::default()
        };
        assert!(element
            .layout(&ctx(&with_limit, &settings, false), &font)
            .is_none());
        assert!(element
            .layout(&ctx(&with_limit, &settings, true), &font)
            .is_none());
    }

    #[test]
    fn style_options_reach_the_text() {
        let mut settings = ModSettings::new();
        settings.set_bool(ID, "brackets", true);
        settings.set_bool(ID, "background", false);
        let font = uniform_font();
        let mut element = BuildHeightElement::default();
        element.sync(&settings);
        let data = HudData {
            build_height_left: Some(30),
            ..HudData::default()
        };
        let (w, h) = element
            .layout(&ctx(&data, &settings, false), &font)
            .unwrap();
        assert_eq!(element.text, "[30 blocks to limit]");
        assert_eq!(h, font.font_height() as f32, "no box: text height only");
        assert_eq!(w, font.string_width("[30 blocks to limit]") as f32);
    }
}
