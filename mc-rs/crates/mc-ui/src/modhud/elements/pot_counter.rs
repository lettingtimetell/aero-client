//! Pot Counter (`pot_counter`): the healing potions you carry (`HudData::pot_count`), as a
//! splash potion of Healing with the total beside it.
//!
//! * "Hide at zero" draws nothing while the total is 0; with it off a "0" shows. Edit HUD shows
//!   a sample total while the real one is 0.
//! * The icon sits on the left, or on the right when the counter is anchored on the right side,
//!   with the number inside. The number column is two digits wide, so the box keeps its size as
//!   the total changes.
//! * The icon is drawn like the inventory draws the potion: the bottle with its liquid in
//!   Instant Health's color. The text is rebuilt only when the total changes.

use std::fmt::Write as _;

use mc_mods::mods::pot_counter::{HIDE_EMPTY, ICON_DAMAGE, ID, POTION_ITEM};
use mc_mods::{HudAnchor, ModSettings};

use crate::font::FontRenderer;
use crate::modhud::{HudCtx, HudElement, HudTextStyle};
use crate::screens::container::render::draw_item_icon_tinted;
use crate::screens::container::stack_ext::ItemStack;
use crate::widget::{DrawList, UiTexture};

/// Icon size.
const ICON: f32 = 16.0;
/// Gap between the icon and the number.
const TEXT_GAP: f32 = 2.0;
/// Padding around everything while the background box is on.
const PAD: f32 = 3.0;
/// The total Edit HUD shows while the real one is 0.
const SAMPLE: u32 = 32;

/// The `pot_counter` element.
#[derive(Debug)]
pub struct PotCounterElement {
    style: HudTextStyle,
    hide_empty: bool,
    /// Anchored on the right: the icon on the right, the number to its left.
    mirrored: bool,
    /// The stitched item atlas key the hotbar uses too.
    atlas: UiTexture,
    /// A splash potion of Healing II.
    icon: ItemStack,
    /// The total `text` was built from; `None` forces a rebuild.
    shown: Option<u32>,
    text: String,
    text_width: f32,
    /// Two digits' width, the narrowest the number column gets.
    column_min: f32,
    font_generation: u64,
    /// This frame's icon and text positions.
    icon_x: f32,
    icon_y: f32,
    text_x: f32,
    size: (f32, f32),
}

impl Default for PotCounterElement {
    fn default() -> Self {
        PotCounterElement {
            style: HudTextStyle::default(),
            hide_empty: false,
            mirrored: false,
            atlas: crate::screens::container::default_atlas_texture(),
            icon: ItemStack {
                item_id: POTION_ITEM,
                count: 1,
                damage: ICON_DAMAGE,
                nbt: None,
            },
            shown: None,
            text: String::new(),
            text_width: 0.0,
            column_min: 0.0,
            font_generation: u64::MAX,
            icon_x: 0.0,
            icon_y: 0.0,
            text_x: 0.0,
            size: (0.0, 0.0),
        }
    }
}

impl HudElement for PotCounterElement {
    fn id(&self) -> (&'static str, &'static str) {
        (ID, ID)
    }

    fn sync(&mut self, settings: &ModSettings) {
        self.style = HudTextStyle::read(settings, ID);
        self.hide_empty = settings.bool(ID, HIDE_EMPTY);
        self.mirrored = matches!(
            settings.placement(ID, ID).anchor,
            HudAnchor::TopRight | HudAnchor::CenterRight | HudAnchor::BottomRight
        );
        self.shown = None;
        self.font_generation = u64::MAX;
    }

    fn layout(&mut self, ctx: &HudCtx<'_>, font: &FontRenderer) -> Option<(f32, f32)> {
        let mut total = ctx.data.pot_count;
        if total == 0 {
            if ctx.editing {
                total = SAMPLE;
            } else if self.hide_empty {
                return None;
            }
        }
        if font.layout_generation() != self.font_generation {
            self.font_generation = font.layout_generation();
            self.column_min = font.string_width("00").max(0) as f32;
            self.shown = None;
        }
        if self.shown != Some(total) {
            self.shown = Some(total);
            self.text.clear();
            let _ = write!(self.text, "{total}");
            self.text_width = font.string_width(&self.text).max(0) as f32;
        }
        let column = self.column_min.max(self.text_width);
        let pad = if self.style.background.is_some() {
            PAD
        } else {
            0.0
        };
        let width = ICON + TEXT_GAP + column + 2.0 * pad;
        self.icon_y = pad;
        if self.mirrored {
            self.icon_x = width - pad - ICON;
            self.text_x = self.icon_x - TEXT_GAP - self.text_width;
        } else {
            self.icon_x = pad;
            self.text_x = pad + ICON + TEXT_GAP;
        }
        self.size = (width, ICON + 2.0 * pad);
        Some(self.size)
    }

    fn draw(&mut self, _ctx: &HudCtx<'_>, font: &mut FontRenderer, d: &mut DrawList) {
        mc_core::profile_scope!("hud.mod.pot_counter");
        if let Some(argb) = self.style.background {
            d.quad_rect(
                &UiTexture::Solid,
                (0.0, 0.0, self.size.0, self.size.1),
                (0.0, 0.0, 1.0, 1.0),
                argb,
            );
        }
        draw_item_icon_tinted(
            d,
            &self.atlas,
            self.icon_x as i32,
            self.icon_y as i32,
            &self.icon,
            0xFFFF_FFFF,
        );
        font.draw_string(
            d,
            &self.text,
            self.text_x,
            self.icon_y + 4.0,
            self.style.color as i32,
            self.style.shadow,
        );
    }
}

#[cfg(test)]
mod tests {
    use mc_mods::{HudPlacement, HudRect};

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

    fn carrying(pot_count: u32) -> HudData {
        HudData {
            pot_count,
            ..HudData::default()
        }
    }

    #[test]
    fn the_total_sits_beside_the_icon_in_a_two_digit_box() {
        let settings = ModSettings::new();
        let font = uniform_font();
        let mut element = PotCounterElement::default();
        element.sync(&settings);
        let (w, h) = element
            .layout(&ctx(&carrying(23), &settings, false), &font)
            .unwrap();
        assert_eq!(element.text, "23");
        let column = font.string_width("00") as f32;
        assert_eq!(w, ICON + TEXT_GAP + column + 2.0 * PAD, "box padding");
        assert_eq!(h, ICON + 2.0 * PAD);
        assert_eq!((element.icon_x, element.icon_y), (PAD, PAD));
        assert_eq!(element.text_x, PAD + ICON + TEXT_GAP);
        // One digit keeps the box as wide.
        let one = element
            .layout(&ctx(&carrying(7), &settings, false), &font)
            .unwrap();
        assert_eq!(element.text, "7");
        assert_eq!(one, (w, h));
    }

    #[test]
    fn zero_shows_unless_hidden_and_edit_hud_shows_a_sample() {
        let mut settings = ModSettings::new();
        let font = uniform_font();
        let mut element = PotCounterElement::default();
        element.sync(&settings);
        let none = carrying(0);
        element
            .layout(&ctx(&none, &settings, false), &font)
            .unwrap();
        assert_eq!(element.text, "0", "hide at zero is off by default");
        settings.set_bool(ID, HIDE_EMPTY, true);
        element.sync(&settings);
        assert!(element
            .layout(&ctx(&none, &settings, false), &font)
            .is_none());
        // Edit HUD: a sample while there are none, the real total otherwise.
        element.layout(&ctx(&none, &settings, true), &font).unwrap();
        assert_eq!(element.text, SAMPLE.to_string());
        element
            .layout(&ctx(&carrying(5), &settings, true), &font)
            .unwrap();
        assert_eq!(element.text, "5");
        element
            .layout(&ctx(&carrying(5), &settings, false), &font)
            .unwrap();
        assert_eq!(element.text, "5");
    }

    #[test]
    fn text_is_rebuilt_only_when_the_total_changes_and_three_digits_widen_the_box() {
        let settings = ModSettings::new();
        let font = uniform_font();
        let mut element = PotCounterElement::default();
        element.sync(&settings);
        let first = element
            .layout(&ctx(&carrying(33), &settings, false), &font)
            .unwrap();
        let ptr = element.text.as_ptr();
        element.layout(&ctx(&carrying(33), &settings, false), &font);
        assert_eq!(element.text.as_ptr(), ptr, "no rebuild");
        let second = element
            .layout(&ctx(&carrying(32), &settings, false), &font)
            .unwrap();
        assert_eq!(element.text, "32");
        assert_eq!(first, second);
        let third = element
            .layout(&ctx(&carrying(128), &settings, false), &font)
            .unwrap();
        assert!(third.0 > second.0);
        assert_eq!(third.1, second.1);
    }

    #[test]
    fn no_box_no_padding_and_a_right_anchor_puts_the_icon_at_the_edge() {
        let mut settings = ModSettings::new();
        settings.set_bool(ID, "background", false);
        let font = uniform_font();
        let mut element = PotCounterElement::default();
        element.sync(&settings);
        let data = carrying(4);
        let (w, h) = element
            .layout(&ctx(&data, &settings, false), &font)
            .unwrap();
        let column = font.string_width("00") as f32;
        assert_eq!((w, h), (ICON + TEXT_GAP + column, ICON));
        assert_eq!((element.icon_x, element.icon_y), (0.0, 0.0));

        settings.set_placement(
            ID,
            ID,
            HudPlacement::new(HudAnchor::BottomRight, -2.0, -2.0),
        );
        element.sync(&settings);
        let (w, _) = element
            .layout(&ctx(&data, &settings, false), &font)
            .unwrap();
        assert_eq!(element.icon_x, w - ICON);
        assert_eq!(
            element.text_x + element.text_width,
            element.icon_x - TEXT_GAP,
            "the number ends beside the icon"
        );
    }

    #[test]
    fn the_text_color_and_shadow_follow_the_settings() {
        let mut settings = ModSettings::new();
        let mut element = PotCounterElement::default();
        element.sync(&settings);
        assert_eq!(element.style.color, 0xFFFF_FFFF);
        assert!(element.style.shadow);
        settings.set_color(ID, "text_color", 0x80AB_CDEF);
        settings.set_bool(ID, "text_shadow", false);
        element.sync(&settings);
        assert_eq!(element.style.color, 0x80AB_CDEF);
        assert!(!element.style.shadow);
    }

    #[test]
    fn the_icon_is_a_splash_potion_of_healing_in_its_inventory_colors() {
        use crate::screens::container::render::item_quad_color_rgb;
        use crate::screens::container::tooltip::potion_effects;

        let icon = PotCounterElement::default().icon;
        let effects = potion_effects(&icon).expect("a potion");
        assert_eq!(effects.len(), 1);
        let effect = effects[0];
        assert_eq!(effect.id, mc_mods::mods::pot_counter::INSTANT_HEALTH);
        assert_eq!(effect.amplifier, 1, "Healing II");
        assert!(effect.splash);
        assert!(mc_mods::mods::pot_counter::is_splash(icon.damage));
        // The liquid layer takes Instant Health's color, the bottle layer stays white.
        let heal = mc_data::potion(mc_mods::mods::pot_counter::INSTANT_HEALTH)
            .unwrap()
            .liquid_color;
        let liquid = item_quad_color_rgb(&icon, Some(0));
        for shift in [16, 8, 0] {
            let (a, b) = ((liquid >> shift) & 0xFF, (heal >> shift) & 0xFF);
            assert!(a.abs_diff(b) <= 1, "{liquid:06X} against {heal:06X}");
        }
        assert_eq!(item_quad_color_rgb(&icon, Some(1)), 0xFF_FFFF);
    }

    /// `a` and `b` share some area.
    fn overlap(a: &HudRect, b: &HudRect) -> bool {
        a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
    }

    #[test]
    fn the_default_spot_is_clear_of_the_other_elements_the_chat_and_the_hotbar() {
        // Every HUD mod on and each element where it starts, laid out as Edit HUD lays it out.
        let mut settings = ModSettings::new();
        for descriptor in mc_mods::catalog::all() {
            if !descriptor.hud_elements.is_empty() {
                settings.set_enabled(descriptor.id, true);
            }
        }
        let font = uniform_font();
        let data = HudData::default();
        // The GUI sizes of common windows at the automatic GUI scale, and larger ones.
        for screen in [
            (426.0, 240.0),
            (455.0, 256.0),
            (480.0, 270.0),
            (640.0, 360.0),
            (960.0, 540.0),
        ] {
            let ctx = HudCtx {
                data: &data,
                settings: &settings,
                screen,
                pixel_scale: 2.0,
                editing: true,
            };
            let mut ours = None;
            let mut others = Vec::new();
            for mut element in crate::modhud::elements::registry() {
                element.sync(&settings);
                let (mod_id, element_id) = element.id();
                let placement = settings.placement(mod_id, element_id);
                let size = element.layout(&ctx, &font).unwrap_or_else(|| {
                    let name = mc_mods::catalog::find(mod_id)
                        .and_then(|d| d.hud_elements.iter().find(|e| e.id == element_id))
                        .map_or(element_id, |e| e.name);
                    crate::modhud::placeholder_size(&font, name)
                });
                let mut rect = element.resolve(&placement, size, screen);
                rect.x = rect.x.round();
                rect.y = rect.y.round();
                if mod_id == ID {
                    ours = Some(rect);
                } else {
                    others.push((mod_id, rect));
                }
            }
            let ours = ours.expect("the pot counter is registered");
            for (mod_id, rect) in &others {
                assert!(
                    !overlap(&ours, rect),
                    "{screen:?}: {ours:?} overlaps {mod_id} at {rect:?}"
                );
            }
            // The chat's newest line ends 28 above the bottom edge; the hotbar is 182 wide and
            // centered.
            assert!(
                ours.y >= screen.1 - 28.0,
                "{screen:?}: {ours:?} reaches into the chat"
            );
            assert!(
                ours.right() <= screen.0 / 2.0 - 91.0,
                "{screen:?}: {ours:?} over the hotbar"
            );
        }
    }
}
