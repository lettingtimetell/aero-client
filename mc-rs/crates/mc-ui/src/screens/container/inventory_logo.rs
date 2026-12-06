//! The Aero Client logo in the bottom-right corner of a container screen: the title screen's
//! "Aero Client" wordmark (not the cube), small and faint.
//!
//! The client rasterises the wordmark with the title screen's [`TitleFont`], in the "Logo style"
//! the title screen uses, at the size the open screen's GUI pixels need; it uploads the bitmap
//! under [`texture_key`] and hands the container screen an [`InventoryLogo`] (plain numbers)
//! before it draws. The screen draws it with [`draw`] right after vanilla's world-dimming
//! gradient (`GuiScreen.drawDefaultBackground`), so the container's panel, the held stack, the
//! tooltips and the potion list all paint over it. Its letters sit [`MARGIN`] GUI pixels in from
//! the corner, and it is left out while they would come within [`CLEARANCE`] GUI pixels of the
//! container (a beacon in a small window). Two quads a frame (three for Classic's shadow, one
//! more for Underline's accent).
//!
//! The Aero Title Screen mod's "Logo in inventories" option ([`OPTION`]) switches it off.
//!
//! [`TitleFont`]: crate::screens::aero_title::font::TitleFont

use crate::screen_stack::ScreenCtx;
use crate::screens::aero_title::font::{LinePlacement, TitleLook};
use crate::screens::modmenu::paint::{Painter, Rect};
use crate::widget::{DrawList, Transform, UiTexture};

/// The Aero Title Screen mod's id and its "Logo in inventories" option's id
/// (`mc_mods::mods::aero_title`).
pub const MOD: &str = "aero_title";
/// See [`MOD`].
pub const OPTION: &str = "inventory_logo";

/// The logo's em size in GUI pixels: its capitals stand about seven GUI pixels tall, as the
/// Minecraft font's do, and the words are about fifty GUI pixels wide.
pub const EM_GUI: f32 = 10.0;
/// The gap between the logo's letters and the screen's right and bottom edges, in GUI pixels.
pub const MARGIN: f32 = 4.0;
/// How close the letters may come to the container, in GUI pixels, before the logo is left out.
pub const CLEARANCE: f32 = 6.0;
/// How strongly the logo shows: a watermark, not a label.
pub const OPACITY: f32 = 0.5;

/// The UI texture key the client uploads the logo bitmap under: not the title screen's own,
/// which is another size and is drawn by another phase.
#[must_use]
pub fn texture_key() -> UiTexture {
    UiTexture::Resource(mc_assets::ResourceLocation::new(
        "mcrs",
        "aero_title/inventory_logo",
    ))
}

/// What a container screen needs to draw the logo: the rasterised line, the physical pixels per
/// GUI pixel it was made for, and the logo style's lighting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InventoryLogo {
    /// Physical pixels per GUI pixel the bitmap was rasterised for
    /// ([`ScaledResolution::pixel_scale`](crate::widget::ScaledResolution::pixel_scale) of the
    /// screen it is drawn on).
    pub pixel_scale: f32,
    /// The bitmap's images and ink box, in physical pixels.
    pub line: LinePlacement,
    /// The logo style's colours (the title screen's).
    pub look: TitleLook,
    /// Whether the style draws its accent line under the first letters.
    pub underline: bool,
}

/// Where the logo goes on one screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// The pen origin on the baseline, in physical pixels.
    pub pen: (f32, f32),
    /// The letters' ink box in GUI pixels: what has to stay clear of the container.
    pub ink: Rect,
}

impl InventoryLogo {
    /// Where the logo sits on a screen of `ctx`'s size: its letters [`MARGIN`] GUI pixels in
    /// from the right and bottom edges ([`LinePlacement::draw`] then puts the bitmap on whole
    /// physical pixels, within one of this).
    #[must_use]
    pub fn place(&self, ctx: &ScreenCtx) -> Placement {
        let s = self.scale();
        let (width, height) = ctx.resolution.display_size();
        let [ink_left, ink_top, ink_right, ink_bottom] = self.line.ink;
        let margin = MARGIN * s;
        let pen = (
            width as f32 - margin - ink_right,
            height as f32 - margin - ink_bottom,
        );
        Placement {
            pen,
            ink: Rect::new(
                (pen.0 + ink_left) / s,
                (pen.1 + ink_top) / s,
                (ink_right - ink_left) / s,
                (ink_bottom - ink_top) / s,
            ),
        }
    }

    fn scale(&self) -> f32 {
        self.pixel_scale.max(0.01)
    }
}

/// Whether the logo at `placement` stays on screen and keeps [`CLEARANCE`] GUI pixels from every
/// rectangle in `clear` (`[x, y, width, height]` in GUI pixels: the container's panel, its tabs).
#[must_use]
pub fn fits(placement: &Placement, clear: &[[i32; 4]]) -> bool {
    let ink = placement.ink;
    if ink.x < 0.0 || ink.y < 0.0 {
        return false;
    }
    clear.iter().all(|&[x, y, w, h]| {
        let (x0, y0) = (x as f32 - CLEARANCE, y as f32 - CLEARANCE);
        let (x1, y1) = ((x + w) as f32 + CLEARANCE, (y + h) as f32 + CLEARANCE);
        ink.right() <= x0 || ink.x >= x1 || ink.bottom() <= y0 || ink.y >= y1
    })
}

/// Draw `logo` in the bottom-right corner of the screen, unless it would come near one of
/// `clear` ([`fits`]). Returns whether it was drawn.
pub fn draw(d: &mut DrawList, ctx: &ScreenCtx, logo: &InventoryLogo, clear: &[[i32; 4]]) -> bool {
    let placement = logo.place(ctx);
    if !fits(&placement, clear) {
        return false;
    }
    let (x, baseline) = placement.pen;
    // The bitmap is drawn texel to physical pixel: one GUI pixel is `pixel_scale` of them.
    d.push_transform(Transform::scale(1.0 / logo.scale()));
    {
        let mut painter = Painter::new(d);
        painter.alpha = OPACITY;
        logo.line
            .draw(&mut painter, &texture_key(), x, baseline, logo.look);
        if logo.underline {
            logo.line.draw_underline(&mut painter, x, baseline);
        }
    }
    d.pop_transform();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen_stack::Screen;
    use crate::screens::aero_title::font::{LogoStyle, TitleFont};
    use crate::screens::aero_title::TITLE;
    use crate::screens::container::{ContainerScreen, CreativeScreen};
    use crate::widget::test_support::uniform_font;
    use crate::widget::ScaledResolution;

    fn window(width: u32, height: u32, gui_scale: i32) -> ScreenCtx {
        ScreenCtx::new(ScaledResolution::new(width, height, gui_scale, false), 0.0)
    }

    fn logo_for(ctx: &ScreenCtx, style: LogoStyle) -> InventoryLogo {
        let s = ctx.resolution.pixel_scale() as f32;
        let mut font = TitleFont::for_style(style);
        assert!(font.prepare(TITLE, EM_GUI * s));
        InventoryLogo {
            pixel_scale: s,
            line: font.placement().expect("prepared"),
            look: font.look(),
            underline: style.underline(),
        }
    }

    fn logo_quads(list: &DrawList) -> usize {
        list.batches()
            .iter()
            .filter(|batch| batch.texture == texture_key())
            .map(|batch| batch.range.len() / 6)
            .sum()
    }

    fn first_logo_batch(list: &DrawList) -> Option<usize> {
        list.batches()
            .iter()
            .position(|batch| batch.texture == texture_key())
    }

    /// At every GUI scale on a 1080p window the letters end four GUI pixels in from the right and
    /// bottom edges, on whole physical pixels, at half strength.
    #[test]
    fn the_logo_sits_in_the_bottom_right_corner_on_whole_pixels() {
        for gui_scale in [1, 2, 3, 0] {
            let ctx = window(1920, 1080, gui_scale);
            let logo = logo_for(&ctx, LogoStyle::default());
            let s = logo.pixel_scale;
            let ink = logo.place(&ctx).ink;
            let right_gap = ctx.resolution.scaled_width_f64() as f32 - ink.right();
            let bottom_gap = ctx.resolution.scaled_height_f64() as f32 - ink.bottom();
            assert!(
                (right_gap - MARGIN).abs() < 1e-3,
                "{gui_scale}: {right_gap}"
            );
            assert!(
                (bottom_gap - MARGIN).abs() < 1e-3,
                "{gui_scale}: {bottom_gap}"
            );
            // Small: about eight GUI pixels tall and fifty wide, whatever the scale.
            assert!(ink.h > 6.0 && ink.h < 11.0, "{gui_scale}: {ink:?}");
            assert!(ink.w > 40.0 && ink.w < 65.0, "{gui_scale}: {ink:?}");
            let mut list = DrawList::new();
            assert!(draw(&mut list, &ctx, &logo, &[]));
            assert_eq!(logo_quads(&list), 2, "the glow and the letters");
            assert_eq!(list.transform_depth(), 0, "the transform is popped");
            for v in list.vertices() {
                for axis in v.pos {
                    let physical = axis * s;
                    assert!((physical - physical.round()).abs() < 1e-2, "{v:?}");
                }
                assert!(v.color[3] <= OPACITY + 1e-6, "faint: {v:?}");
            }
        }
    }

    /// Classic keeps its drop shadow and Underline its accent line, as on the title screen.
    #[test]
    fn every_logo_style_draws_as_on_the_title_screen() {
        let ctx = window(1920, 1080, 2);
        for style in LogoStyle::ALL {
            let mut list = DrawList::new();
            assert!(draw(&mut list, &ctx, &logo_for(&ctx, style), &[]));
            let expected = if style == LogoStyle::Classic { 3 } else { 2 };
            assert_eq!(logo_quads(&list), expected, "{style:?}");
            let accent = list.vertices().len() > expected * 6;
            assert_eq!(accent, style.underline(), "{style:?}");
        }
    }

    /// The logo is left out while its letters would come within [`CLEARANCE`] of the container:
    /// a beacon in the smallest window, not an inventory there.
    #[test]
    fn the_logo_stays_clear_of_the_container() {
        let ctx = window(320, 240, 1);
        let logo = logo_for(&ctx, LogoStyle::default());
        let centred = |w: i32, h: i32| [(320 - w) / 2, (240 - h) / 2, w, h];
        let beacon = centred(230, 219);
        let mut list = DrawList::new();
        assert!(!draw(&mut list, &ctx, &logo, &[beacon]));
        assert!(list.vertices().is_empty(), "nothing drawn");
        assert!(draw(&mut list, &ctx, &logo, &[centred(176, 166)]));
        // A panel edge just inside the clearance hides it; just outside, it shows.
        let placement = logo.place(&ctx);
        let edge = placement.ink.x - CLEARANCE;
        let near = [0, 0, edge.ceil() as i32 + 1, 240];
        let far = [0, 0, edge.floor() as i32, 240];
        assert!(!fits(&placement, &[near]));
        assert!(fits(&placement, &[far]));
        assert!(!fits(&placement, &[far, beacon]), "every rectangle counts");
    }

    /// A container screen draws the logo it is handed right after the dimming gradient (under
    /// the panel) and none without one; a beacon in a small window leaves it out.
    #[test]
    fn container_screens_draw_the_logo_under_their_panel() {
        let ctx = window(1920, 1080, 3);
        let mut chest = ContainerScreen::chest(1, 6, "Large Chest");
        chest.init(&ctx);
        let mut list = DrawList::new();
        chest.draw(&mut list, &mut uniform_font(), &ctx, (0, 0));
        assert_eq!(logo_quads(&list), 0, "none handed, none drawn");
        chest.inventory_logo = Some(logo_for(&ctx, LogoStyle::default()));
        let mut list = DrawList::new();
        chest.draw(&mut list, &mut uniform_font(), &ctx, (0, 0));
        assert_eq!(logo_quads(&list), 2);
        let first = first_logo_batch(&list).expect("the logo");
        assert!(first <= 1, "right after the gradient: batch {first}");
        assert!(list.batches().len() > first + 2, "the panel comes after it");

        let small = window(320, 240, 1);
        let mut beacon = ContainerScreen::beacon(1, "Beacon");
        beacon.init(&small);
        beacon.inventory_logo = Some(logo_for(&small, LogoStyle::default()));
        let mut list = DrawList::new();
        beacon.draw(&mut list, &mut uniform_font(), &small, (0, 0));
        assert_eq!(logo_quads(&list), 0, "too close to the beacon's panel");
    }

    /// The creative inventory draws it the same way.
    #[test]
    fn the_creative_screen_draws_the_logo_under_its_panel() {
        let ctx = window(1920, 1080, 3);
        let mut creative = CreativeScreen::new();
        creative.init(&ctx);
        let mut list = DrawList::new();
        creative.draw(&mut list, &mut uniform_font(), &ctx, (0, 0));
        assert_eq!(logo_quads(&list), 0, "none handed, none drawn");
        creative.inventory_logo = Some(logo_for(&ctx, LogoStyle::default()));
        let mut list = DrawList::new();
        creative.draw(&mut list, &mut uniform_font(), &ctx, (0, 0));
        assert_eq!(logo_quads(&list), 2);
        let first = first_logo_batch(&list).expect("the logo");
        assert!(first <= 1, "right after the gradient: batch {first}");
    }
}
