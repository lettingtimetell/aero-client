//! Bed Wars Resources (`bedwars_resources`): the iron ingots, gold ingots, diamonds and emeralds
//! you carry (`HudData::bedwars_resources`), each as its item icon with the total beside it.
//!
//! * "Show": only in a Bed Wars game (`HudData::in_bedwars`), or always.
//! * "Hide empty" leaves out the resources you have none of; with all four at 0 nothing is
//!   drawn. Edit HUD shows sample totals while there is nothing to show.
//! * A column (icons on the left; on the right when anchored on the right side, text inside) or
//!   a row. The number column is as wide as three digits, so nothing moves as totals change.
//! * "Resource colors" draws each number in its resource's color; the text color's alpha still
//!   applies. Text is rebuilt only when a total changes.

use std::fmt::Write as _;

use mc_mods::mods::bedwars_resources::{
    HIDE_EMPTY, ID, LAYOUT, RESOURCE_COLORS, RESOURCE_ITEMS, SHOW, SHOW_ALWAYS,
};
use mc_mods::{HudAnchor, ModSettings};

use crate::font::FontRenderer;
use crate::modhud::{HudCtx, HudElement, HudTextStyle};
use crate::screens::container::render::draw_item_icon_tinted;
use crate::screens::container::stack_ext::ItemStack;
use crate::widget::{DrawList, UiTexture};

/// Icon size.
const ICON: f32 = 16.0;
/// Icon size plus one pixel between rows.
const ROW_PITCH: f32 = 17.0;
/// Gap between an icon and its number.
const TEXT_GAP: f32 = 2.0;
/// Gap between entries in a row.
const ENTRY_GAP: f32 = 4.0;
/// Padding around everything while the background box is on.
const PAD: f32 = 3.0;
/// Totals Edit HUD shows while there is nothing to show.
const SAMPLES: [u32; 4] = [48, 12, 4, 2];
/// `0xRRGGBB` of each resource's number with "Resource colors" on: vanilla's white, gold
/// (`§6`), aqua (`§b`) and green (`§a`), the colors Bed Wars names them in.
const RESOURCE_RGB: [u32; 4] = [0xFF_FFFF, 0xFF_AA00, 0x55_FFFF, 0x55_FF55];

/// One resource's cached text and this frame's placement.
#[derive(Debug, Default)]
struct Row {
    /// The total `text` was built from; `None` forces a rebuild.
    total: Option<u32>,
    text: String,
    text_width: f32,
    /// Drawn this frame.
    present: bool,
    /// Icon position.
    x: f32,
    y: f32,
    /// Text position.
    text_x: f32,
}

/// The `bedwars_resources` element.
#[derive(Debug)]
pub struct BedWarsResourcesElement {
    style: HudTextStyle,
    always: bool,
    hide_empty: bool,
    horizontal: bool,
    resource_colors: bool,
    /// Anchored on the right: icons on the right, numbers to their left.
    mirrored: bool,
    /// The stitched item atlas key the hotbar uses too.
    atlas: UiTexture,
    /// One icon stack per resource.
    icons: [ItemStack; 4],
    rows: [Row; 4],
    /// Width of the number column: three digits, or more for a bigger total.
    column: f32,
    font_generation: u64,
    size: (f32, f32),
}

impl Default for BedWarsResourcesElement {
    fn default() -> Self {
        BedWarsResourcesElement {
            style: HudTextStyle::default(),
            always: false,
            hide_empty: true,
            horizontal: false,
            resource_colors: true,
            mirrored: false,
            atlas: crate::screens::container::default_atlas_texture(),
            icons: RESOURCE_ITEMS.map(|item_id| ItemStack {
                item_id,
                count: 1,
                damage: 0,
                nbt: None,
            }),
            rows: Default::default(),
            column: 0.0,
            font_generation: u64::MAX,
            size: (0.0, 0.0),
        }
    }
}

impl BedWarsResourcesElement {
    /// `0xAARRGGBB` of resource `i`'s number.
    fn text_color(&self, i: usize) -> u32 {
        if self.resource_colors {
            (self.style.color & 0xFF00_0000) | RESOURCE_RGB[i]
        } else {
            self.style.color
        }
    }
}

impl HudElement for BedWarsResourcesElement {
    fn id(&self) -> (&'static str, &'static str) {
        (ID, ID)
    }

    fn sync(&mut self, settings: &ModSettings) {
        self.style = HudTextStyle::read(settings, ID);
        self.always = settings.choice(ID, SHOW) == SHOW_ALWAYS;
        self.hide_empty = settings.bool(ID, HIDE_EMPTY);
        self.horizontal = settings.choice(ID, LAYOUT) == 1;
        self.resource_colors = settings.bool(ID, RESOURCE_COLORS);
        self.mirrored = matches!(
            settings.placement(ID, ID).anchor,
            HudAnchor::TopRight | HudAnchor::CenterRight | HudAnchor::BottomRight
        );
        for row in &mut self.rows {
            row.total = None;
        }
        self.font_generation = u64::MAX;
    }

    fn layout(&mut self, ctx: &HudCtx<'_>, font: &FontRenderer) -> Option<(f32, f32)> {
        let live = self.always || ctx.data.in_bedwars;
        let mut totals = if live {
            ctx.data.bedwars_resources
        } else {
            [0; 4]
        };
        let shown = |totals: &[u32; 4], hide_empty: bool| {
            totals.iter().filter(|&&n| n > 0 || !hide_empty).count()
        };
        if !live || shown(&totals, self.hide_empty) == 0 {
            if !ctx.editing {
                return None;
            }
            totals = SAMPLES;
        }
        if font.layout_generation() != self.font_generation {
            self.font_generation = font.layout_generation();
            for row in &mut self.rows {
                row.total = None;
            }
        }
        let mut widest = font.string_width("000").max(0) as f32;
        let mut count = 0;
        for (row, &total) in self.rows.iter_mut().zip(&totals) {
            row.present = total > 0 || !self.hide_empty;
            if !row.present {
                continue;
            }
            if row.total != Some(total) {
                row.total = Some(total);
                row.text.clear();
                let _ = write!(row.text, "{total}");
                row.text_width = font.string_width(&row.text).max(0) as f32;
            }
            widest = widest.max(row.text_width);
            count += 1;
        }
        self.column = widest;
        let pad = if self.style.background.is_some() {
            PAD
        } else {
            0.0
        };
        let (width, height) = if self.horizontal {
            let mut x = pad;
            for row in self.rows.iter_mut().filter(|row| row.present) {
                if x > pad {
                    x += ENTRY_GAP;
                }
                row.x = x;
                row.y = pad;
                row.text_x = x + ICON + TEXT_GAP;
                x += ICON + TEXT_GAP + widest;
            }
            (x + pad, ICON + 2.0 * pad)
        } else {
            let width = ICON + TEXT_GAP + widest + 2.0 * pad;
            let mirrored = self.mirrored;
            for (n, row) in self.rows.iter_mut().filter(|row| row.present).enumerate() {
                row.y = pad + n as f32 * ROW_PITCH;
                if mirrored {
                    row.x = width - pad - ICON;
                    row.text_x = row.x - TEXT_GAP - row.text_width;
                } else {
                    row.x = pad;
                    row.text_x = pad + ICON + TEXT_GAP;
                }
            }
            (width, count as f32 * ROW_PITCH - 1.0 + 2.0 * pad)
        };
        self.size = (width, height);
        Some(self.size)
    }

    fn draw(&mut self, _ctx: &HudCtx<'_>, font: &mut FontRenderer, d: &mut DrawList) {
        mc_core::profile_scope!("hud.mod.bedwars_resources");
        if let Some(argb) = self.style.background {
            d.quad_rect(
                &UiTexture::Solid,
                (0.0, 0.0, self.size.0, self.size.1),
                (0.0, 0.0, 1.0, 1.0),
                argb,
            );
        }
        for (i, row) in self.rows.iter().enumerate() {
            if !row.present {
                continue;
            }
            draw_item_icon_tinted(
                d,
                &self.atlas,
                row.x as i32,
                row.y as i32,
                &self.icons[i],
                0xFFFF_FFFF,
            );
            font.draw_string(
                d,
                &row.text,
                row.text_x,
                row.y + 4.0,
                self.text_color(i) as i32,
                self.style.shadow,
            );
        }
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
            screen: (960.0, 540.0),
            pixel_scale: 2.0,
            editing,
        }
    }

    fn in_game(totals: [u32; 4]) -> HudData {
        HudData {
            bedwars_resources: totals,
            in_bedwars: true,
            ..HudData::default()
        }
    }

    fn texts(element: &BedWarsResourcesElement) -> Vec<&str> {
        element
            .rows
            .iter()
            .filter(|row| row.present)
            .map(|row| row.text.as_str())
            .collect()
    }

    #[test]
    fn only_in_bed_wars_by_default_and_empty_resources_are_hidden() {
        let settings = ModSettings::new();
        let font = uniform_font();
        let mut element = BedWarsResourcesElement::default();
        element.sync(&settings);
        let mut data = in_game([23, 0, 2, 0]);
        let (w, h) = element
            .layout(&ctx(&data, &settings, false), &font)
            .unwrap();
        assert_eq!(texts(&element), ["23", "2"]);
        let column = font.string_width("000") as f32;
        assert_eq!(w, ICON + TEXT_GAP + column + 2.0 * PAD, "box padding");
        assert_eq!(h, 2.0 * ROW_PITCH - 1.0 + 2.0 * PAD);
        // Out of a Bed Wars game: nothing, even with resources.
        data.in_bedwars = false;
        assert!(element
            .layout(&ctx(&data, &settings, false), &font)
            .is_none());
        // Nothing carried: nothing drawn.
        let empty = in_game([0; 4]);
        assert!(element
            .layout(&ctx(&empty, &settings, false), &font)
            .is_none());
    }

    #[test]
    fn always_shows_everywhere_and_hide_empty_off_shows_zeros() {
        let mut settings = ModSettings::new();
        settings.set_choice(ID, SHOW, SHOW_ALWAYS);
        settings.set_bool(ID, HIDE_EMPTY, false);
        let font = uniform_font();
        let mut element = BedWarsResourcesElement::default();
        element.sync(&settings);
        let data = HudData {
            bedwars_resources: [5, 0, 0, 1],
            ..HudData::default()
        };
        element
            .layout(&ctx(&data, &settings, false), &font)
            .unwrap();
        assert_eq!(texts(&element), ["5", "0", "0", "1"]);
        let zeros = HudData::default();
        element
            .layout(&ctx(&zeros, &settings, false), &font)
            .unwrap();
        assert_eq!(texts(&element), ["0", "0", "0", "0"]);
    }

    #[test]
    fn edit_hud_shows_samples_when_there_is_nothing_to_show() {
        let settings = ModSettings::new();
        let font = uniform_font();
        let mut element = BedWarsResourcesElement::default();
        element.sync(&settings);
        let outside = HudData::default();
        element
            .layout(&ctx(&outside, &settings, true), &font)
            .unwrap();
        assert_eq!(texts(&element), ["48", "12", "4", "2"]);
        // Real totals win when there are some.
        let data = in_game([7, 0, 0, 0]);
        element.layout(&ctx(&data, &settings, true), &font).unwrap();
        assert_eq!(texts(&element), ["7"]);
    }

    #[test]
    fn text_is_rebuilt_only_when_a_total_changes_and_wide_totals_widen_the_column() {
        let settings = ModSettings::new();
        let font = uniform_font();
        let mut element = BedWarsResourcesElement::default();
        element.sync(&settings);
        let mut data = in_game([64, 0, 0, 0]);
        let first = element
            .layout(&ctx(&data, &settings, false), &font)
            .unwrap();
        let ptr = element.rows[0].text.as_ptr();
        element.layout(&ctx(&data, &settings, false), &font);
        assert_eq!(element.rows[0].text.as_ptr(), ptr, "no rebuild");
        data.bedwars_resources[0] = 128;
        let second = element
            .layout(&ctx(&data, &settings, false), &font)
            .unwrap();
        assert_eq!(first, second, "three digits fit the column");
        data.bedwars_resources[0] = 2304;
        let third = element
            .layout(&ctx(&data, &settings, false), &font)
            .unwrap();
        assert!(third.0 > second.0);
    }

    #[test]
    fn layouts_and_colors() {
        let mut settings = ModSettings::new();
        settings.set_choice(ID, LAYOUT, 1);
        settings.set_bool(ID, "background", false);
        let font = uniform_font();
        let mut element = BedWarsResourcesElement::default();
        element.sync(&settings);
        let data = in_game([1, 2, 3, 4]);
        let (w, h) = element
            .layout(&ctx(&data, &settings, false), &font)
            .unwrap();
        let column = font.string_width("000") as f32;
        assert_eq!(h, ICON);
        assert_eq!(w, 4.0 * (ICON + TEXT_GAP + column) + 3.0 * ENTRY_GAP);
        assert!(element.rows.windows(2).all(|pair| pair[0].x < pair[1].x));
        assert_eq!(element.text_color(1), 0xFFFF_AA00, "gold");
        settings.set_bool(ID, RESOURCE_COLORS, false);
        settings.set_color(ID, "text_color", 0x80AB_CDEF);
        element.sync(&settings);
        assert_eq!(element.text_color(1), 0x80AB_CDEF);

        // A column anchored on the right puts icons at the edge and numbers inside.
        settings.set_choice(ID, LAYOUT, 0);
        settings.set_placement(
            ID,
            ID,
            mc_mods::HudPlacement::new(HudAnchor::CenterRight, -2.0, 0.0),
        );
        element.sync(&settings);
        let (w, _) = element
            .layout(&ctx(&data, &settings, false), &font)
            .unwrap();
        assert_eq!(element.rows[0].x, w - ICON);
        assert!(element.rows[0].text_x < element.rows[0].x);
    }
}
