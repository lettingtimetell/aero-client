//! Render hooks for the mods: the Crosshair mod's custom crosshair,
//! the Shiny Pots mod's square potion glint, and the score colors Tab List and Nametags share
//! for "Color scores by health" ([`health_color_code`]).
//!
//! This crate draws; it does not read mod settings. The client pushes plain values in whenever
//! the settings change: the crosshair into
//! [`Hud::custom_crosshair`](crate::screens::hud::Hud::custom_crosshair) (and a custom image
//! into [`Hud::custom_crosshair_image`](crate::screens::hud::Hud::custom_crosshair_image)) and
//! the glint area through [`set_shiny_pots`]. Both default to "off", which is vanilla's exact
//! draw.
//!
//! The crosshair's [`CrosshairStyle`]s: the Cross is the arms-and-dot crosshair; the Star is
//! [`STAR_PATTERN`]; an image is a [`CrosshairImage`] the player picked.

use std::cell::Cell;
use std::sync::LazyLock;

use crate::screen_stack::ScreenCtx;
use crate::screens::container::render::{ENCHANTED_ITEM_GLINT_TEXTURE, GLINT_COLOR_ARGB};
use crate::widget::draw::{unpack_argb, UiBlend, UiCull, UiDepth};
use crate::widget::{DrawList, UiTexture};
use crate::UiError;

/// Which shape the Crosshair mod draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CrosshairStyle {
    /// Four arms and an optional dot, sized by [`CustomCrosshair`]'s `length`, `gap`,
    /// `thickness` and `dot`: the default.
    #[default]
    Cross,
    /// [`STAR_PATTERN`], each pattern pixel `scale` GUI pixels wide, in the mod's color.
    Star,
    /// The player's PNG ([`CrosshairImage`]), each image pixel `scale` GUI pixels wide, in the
    /// image's own colors and alpha. Without a usable image it draws the Cross.
    Image,
}

/// The Star style, row by row, `#` drawn: an 11 x 11 four-pointed star with tapered arms and
/// hollow spots (the centre, its four diagonal neighbours, and the fourth pixel of each arm).
///
/// The centre pixel (row 5, column 5) covers the screen's centre pixel, where the vanilla
/// sprite's centre texel lands.
pub const STAR_PATTERN: [&str; 11] = [
    ".....#.....",
    ".....#.....",
    "....#.#....",
    "....###....",
    "..##.#.##..",
    "##.##.##.##",
    "..##.#.##..",
    "....###....",
    "....#.#....",
    ".....#.....",
    ".....#.....",
];

/// [`STAR_PATTERN`]'s side in pattern pixels.
const STAR_SIDE: i32 = 11;

/// [`STAR_PATTERN`] as horizontal runs `[first column, end column (exclusive), row]`, row by
/// row and left to right.
static STAR_RUNS: LazyLock<Vec<[i32; 3]>> = LazyLock::new(|| {
    let mut runs = Vec::new();
    for (row, line) in STAR_PATTERN.iter().enumerate() {
        let cells = line.as_bytes();
        let mut x = 0;
        while x < cells.len() {
            if cells[x] != b'#' {
                x += 1;
                continue;
            }
            let start = x;
            while x < cells.len() && cells[x] == b'#' {
                x += 1;
            }
            runs.push([start as i32, x as i32, row as i32]);
        }
    }
    runs
});

/// The largest custom crosshair image, in pixels per side. Each pixel is at least one GUI
/// pixel, so a bigger image would cover a large part of the screen; refusing it also bounds the
/// rectangles drawn per frame.
pub const CROSSHAIR_IMAGE_MAX_SIDE: u32 = 64;

/// The left (or top) edge of something `size` GUI pixels wide centred on the pixel whose left
/// (or top) edge is `center`. An even size puts its extra pixel right (or down), like an even
/// cross thickness, so a 16-wide image lands exactly where vanilla blits its 16 x 16 crosshair
/// sprite (`GuiIngame`: `w / 2 - 7`).
fn centered_start(center: i32, size: i32) -> i32 {
    center - (size - 1) / 2
}

/// One run of same-colored visible pixels in a row of a [`CrosshairImage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ImageRun {
    x0: u16,
    x1: u16,
    y: u16,
    argb: u32,
}

/// A custom crosshair image, decoded once when the player picks it: its size
/// and its visible pixels, kept as runs of one color per row. Fully transparent pixels draw
/// nothing; the others are drawn alpha blended in their own color.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrosshairImage {
    width: u32,
    height: u32,
    runs: Vec<ImageRun>,
}

impl CrosshairImage {
    /// Decode a PNG file's bytes.
    ///
    /// # Errors
    /// [`UiError::CrosshairImage`] when the bytes are not a readable PNG, a side is over
    /// [`CROSSHAIR_IMAGE_MAX_SIDE`] (refused from the header, before decoding), or no pixel is
    /// visible.
    pub fn from_png(bytes: &[u8]) -> Result<Self, UiError> {
        let image = mc_assets::texture_size::decode_png_within(bytes, CROSSHAIR_IMAGE_MAX_SIDE)
            .map_err(|error| UiError::CrosshairImage(error.to_string()))?
            .into_rgba8();
        Self::from_rgba(image.width(), image.height(), image.as_raw())
    }

    /// From tightly packed straight-alpha RGBA8 pixels, row by row.
    ///
    /// # Errors
    /// [`UiError::CrosshairImage`] for a size of zero or over [`CROSSHAIR_IMAGE_MAX_SIDE`], a
    /// buffer of the wrong length, or no visible pixel.
    pub fn from_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<Self, UiError> {
        let max = CROSSHAIR_IMAGE_MAX_SIDE;
        if width == 0 || height == 0 || width > max || height > max {
            return Err(UiError::CrosshairImage(format!(
                "{width}x{height} pixels; at most {max}x{max}"
            )));
        }
        let (w, h) = (width as usize, height as usize);
        if rgba.len() != w * h * 4 {
            return Err(UiError::CrosshairImage(format!(
                "{} bytes for {width}x{height} pixels",
                rgba.len()
            )));
        }
        let pixel = |x: usize, y: usize| {
            let p = &rgba[(y * w + x) * 4..][..4];
            u32::from_be_bytes([p[3], p[0], p[1], p[2]])
        };
        let mut runs = Vec::new();
        for y in 0..h {
            let mut x = 0;
            while x < w {
                let argb = pixel(x, y);
                if argb >> 24 == 0 {
                    x += 1;
                    continue;
                }
                let start = x;
                while x < w && pixel(x, y) == argb {
                    x += 1;
                }
                // Sides are at most 64, so every coordinate fits.
                runs.push(ImageRun {
                    x0: start as u16,
                    x1: x as u16,
                    y: y as u16,
                    argb,
                });
            }
        }
        if runs.is_empty() {
            return Err(UiError::CrosshairImage(
                "every pixel is transparent".to_owned(),
            ));
        }
        Ok(Self {
            width,
            height,
            runs,
        })
    }

    /// Width in image pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in image pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The rectangles to fill `[left, top, right, bottom]` (GUI pixels) and their `0xAARRGGBB`
    /// colors, for the image centred on the GUI pixel whose top-left corner is `(cx, cy)`, each
    /// image pixel `scale` GUI pixels wide (at least 1). An odd side puts the image's middle
    /// pixel on that pixel, an even one its extra pixel right and down, so a 16 x 16 image
    /// covers vanilla's crosshair sprite exactly. No two rectangles overlap.
    pub fn rects(
        &self,
        cx: i32,
        cy: i32,
        scale: i32,
    ) -> impl Iterator<Item = ([i32; 4], u32)> + '_ {
        let s = scale.max(1);
        let left = centered_start(cx, self.width as i32 * s);
        let top = centered_start(cy, self.height as i32 * s);
        self.runs.iter().map(move |run| {
            let (x0, x1, y) = (i32::from(run.x0), i32::from(run.x1), i32::from(run.y));
            (
                [left + x0 * s, top + y * s, left + x1 * s, top + (y + 1) * s],
                run.argb,
            )
        })
    }
}

/// The Crosshair mod's look. Sizes are GUI pixels, so it follows the GUI scale exactly like the
/// vanilla sprite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CustomCrosshair {
    /// Length of each of the four arms; `0` draws no arms.
    pub length: i32,
    /// Space between the centre band and each arm.
    pub gap: i32,
    /// Width of the arms and side of the dot (at least 1).
    pub thickness: i32,
    /// Draw a `thickness`-sided square on the centre.
    pub dot: bool,
    /// `None`: white rectangles in the inverting blend, vanilla's look. `Some(argb)`: that
    /// colour, alpha blended. The Cross and the Star use it; an image keeps its own colors.
    pub color: Option<u32>,
    /// Draw it while the camera is in third person.
    pub show_in_f5: bool,
    /// The shape. [`CrosshairStyle::Cross`] is the one the fields above size.
    pub style: CrosshairStyle,
    /// GUI pixels per pixel of the Star or the image (at least 1).
    pub scale: i32,
}

impl CustomCrosshair {
    /// The rectangles to fill, `[left, top, right, bottom]` in GUI pixels, around the GUI pixel
    /// whose top-left corner is `(cx, cy)`; only the first `count` entries are used.
    ///
    /// Every part shares one band `thickness` pixels wide centred on that pixel; an even
    /// thickness puts its extra pixel right and down. Arms start `gap` pixels past the band and
    /// run `length` pixels outward, so with gap 0 they touch the band but the centre stays empty
    /// unless the dot is on. No two rectangles overlap, so the inverting blend never flips a
    /// pixel twice.
    #[must_use]
    pub fn rects(&self, cx: i32, cy: i32) -> ([[i32; 4]; 5], usize) {
        let thickness = self.thickness.max(1);
        let gap = self.gap.max(0);
        let length = self.length.max(0);
        let (lo_x, lo_y) = (cx - (thickness - 1) / 2, cy - (thickness - 1) / 2);
        let (hi_x, hi_y) = (lo_x + thickness, lo_y + thickness);
        let mut out = [[0; 4]; 5];
        let mut count = 0;
        if length > 0 {
            for rect in [
                [lo_x - gap - length, lo_y, lo_x - gap, hi_y],
                [hi_x + gap, lo_y, hi_x + gap + length, hi_y],
                [lo_x, lo_y - gap - length, hi_x, lo_y - gap],
                [lo_x, hi_y + gap, hi_x, hi_y + gap + length],
            ] {
                out[count] = rect;
                count += 1;
            }
        }
        if self.dot {
            out[count] = [lo_x, lo_y, hi_x, hi_y];
            count += 1;
        }
        (out, count)
    }

    /// The Star's rectangles `[left, top, right, bottom]` in GUI pixels around the GUI pixel
    /// whose top-left corner is `(cx, cy)`: one per run of drawn pixels in a row of
    /// [`STAR_PATTERN`], each pattern pixel `scale` GUI pixels wide. The pattern's centre pixel
    /// covers `(cx, cy)` (an even scale puts its extra pixel right and down, like an even cross
    /// thickness). No two rectangles overlap, so the inverting blend flips each pixel once.
    pub fn star_rects(&self, cx: i32, cy: i32) -> impl Iterator<Item = [i32; 4]> {
        let s = self.scale.max(1);
        let left = centered_start(cx, STAR_SIDE * s);
        let top = centered_start(cy, STAR_SIDE * s);
        STAR_RUNS
            .iter()
            .map(move |&[x0, x1, y]| [left + x0 * s, top + y * s, left + x1 * s, top + (y + 1) * s])
    }

    /// Draw it on the screen's centre pixel, where the vanilla sprite's centre texel lands
    /// (`GuiIngame` blits the 16x16 cell at `(w/2 - 7, h/2 - 7)`). `image` is the picked
    /// custom image; the Image style without one draws the Cross.
    pub fn draw(&self, d: &mut DrawList, ctx: &ScreenCtx, image: Option<&CrosshairImage>) {
        let (cx, cy) = (ctx.width / 2, ctx.height / 2);
        match (self.style, image) {
            (CrosshairStyle::Image, Some(image)) => {
                for ([left, top, right, bottom], argb) in image.rects(cx, cy, self.scale) {
                    d.rect(left, top, right, bottom, argb);
                }
            }
            (CrosshairStyle::Star, _) => {
                for rect in self.star_rects(cx, cy) {
                    self.fill(d, rect);
                }
            }
            (CrosshairStyle::Cross | CrosshairStyle::Image, _) => {
                let (rects, count) = self.rects(cx, cy);
                for &rect in &rects[..count] {
                    self.fill(d, rect);
                }
            }
        }
    }

    /// One rectangle in the mod's color: white in the inverting blend, or the custom color.
    fn fill(&self, d: &mut DrawList, [left, top, right, bottom]: [i32; 4]) {
        match self.color {
            None => d.rect_invert(left, top, right, bottom),
            Some(argb) => d.rect(left, top, right, bottom, argb),
        }
    }
}

/// Which square the Shiny Pots mod fills with glint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShinyPotsArea {
    /// The 16x16 item icon.
    ItemBox,
    /// 1.7's 20x20 square, two pixels past the icon on every side.
    WholeSlot,
}

thread_local! {
    /// The Shiny Pots setting, per thread so parallel tests cannot see each other's value. The
    /// client sets it on the thread that builds the UI.
    static SHINY_POTS: Cell<Option<ShinyPotsArea>> = const { Cell::new(None) };
}

/// Turn the Shiny Pots mod's square glint on (`Some`) or off (`None`, vanilla) for GUI item
/// draws on this thread.
pub fn set_shiny_pots(area: Option<ShinyPotsArea>) {
    SHINY_POTS.with(|cell| cell.set(area));
}

/// The current Shiny Pots setting on this thread.
#[must_use]
pub fn shiny_pots() -> Option<ShinyPotsArea> {
    SHINY_POTS.with(Cell::get)
}

/// The two layers of 1.7's square glint: `(period in ms, skew)`. Layer `j` scrolls with period
/// `3000 + 1873 j` and leans by `4` (`j = 0`) or `-1` (`j = 1`) texels per pixel down.
const SQUARE_GLINT_LAYERS: [(u64, f32); 2] = [(3_000, 4.0), (4_873, -1.0)];

/// One square-glint texture coordinate: `(s + dx + skew * dy) / 256, dy / 256`, where `s` is
/// the layer's scroll (`0..256`) and `(dx, dy)` the GUI-pixel offset into the square.
#[must_use]
pub fn square_glint_uv(time_ms: u64, layer: usize, dx: f32, dy: f32) -> [f32; 2] {
    let (period, skew) = SQUARE_GLINT_LAYERS[layer];
    let scroll = (time_ms % period) as f32 / period as f32 * 256.0;
    [(scroll + dx + skew * dy) / 256.0, dy / 256.0]
}

/// Draw the Shiny Pots glint over a GUI item at `(x, y)`: two scrolling layers of the
/// enchantment glint across the whole square, in the foil's colour and `SRC_COLOR, ONE` blend.
///
/// The model foil is drawn with `GL_EQUAL` against the item's own depth, which is what clips it
/// to the bottle. This square has nothing to match outside the bottle, so it goes through the
/// no-depth-test foil pipeline instead.
pub fn draw_square_glint(draw: &mut DrawList, x: i32, y: i32, area: ShinyPotsArea, time_ms: u64) {
    static TEXTURE: std::sync::LazyLock<UiTexture> =
        std::sync::LazyLock::new(|| UiTexture::gui(ENCHANTED_ITEM_GLINT_TEXTURE));
    let (left, top, size) = match area {
        ShinyPotsArea::ItemBox => (x, y, 16),
        ShinyPotsArea::WholeSlot => (x - 2, y - 2, 20),
    };
    let (l, t, n) = (left as f32, top as f32, size as f32);
    let (r, b) = (l + n, t + n);
    let color = [unpack_argb(GLINT_COLOR_ARGB); 3];
    draw.with_render_state(UiDepth::Overlay, UiCull::Back, |draw| {
        for layer in 0..SQUARE_GLINT_LAYERS.len() {
            let uv = |dx: f32, dy: f32| square_glint_uv(time_ms, layer, dx, dy);
            // The same corner order (and so winding) as `DrawList::quad_rect`.
            draw.triangle_with_blend(
                &TEXTURE,
                UiBlend::Glint,
                [[l, t], [l, b], [r, t]],
                [uv(0.0, 0.0), uv(0.0, n), uv(n, 0.0)],
                color,
            );
            draw.triangle_with_blend(
                &TEXTURE,
                UiBlend::Glint,
                [[l, b], [r, b], [r, t]],
                [uv(0.0, n), uv(n, n), uv(n, 0.0)],
                color,
            );
        }
    });
}

/// The formatting code a score is drawn after for its share of `max_health`: dark green above
/// it (absorption), then green above three quarters, yellow above half, gold above a quarter and
/// red at a quarter or less. A score exactly on a boundary takes the lower color. A
/// `max_health` that is not a positive, finite number (zero, negative, NaN or infinite) counts
/// as 20, a player's default.
///
/// | Share of the max health | Code | Color |
/// |---|---|---|
/// | above 1 | `§2` | dark green |
/// | above ¾, up to 1 | `§a` | green |
/// | above ½, up to ¾ | `§e` | yellow |
/// | above ¼, up to ½ | `§6` | gold |
/// | ¼ or less | `§c` | red |
///
/// Dark red is left out on purpose: it is hard to read on the list's dark rows and on a label's
/// backdrop.
///
/// Used by the `tab_list` mod's "Color scores by health" for the list's scores
/// ([`crate::screens::tab_list::TabListStyle::health_colors`]) and by the `nametags` mod's for
/// the line under player names.
#[must_use]
pub fn health_color_code(score: i32, max_health: f32) -> &'static str {
    let max = if max_health.is_finite() && max_health > 0.0 {
        f64::from(max_health)
    } else {
        20.0
    };
    // Four times the score against whole multiples of the max: exact at every boundary.
    let quarters = f64::from(score) * 4.0;
    if quarters > max * 4.0 {
        "\u{a7}2"
    } else if quarters > max * 3.0 {
        "\u{a7}a"
    } else if quarters > max * 2.0 {
        "\u{a7}e"
    } else if quarters > max {
        "\u{a7}6"
    } else {
        "\u{a7}c"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widget::ScaledResolution;

    fn crosshair() -> CustomCrosshair {
        CustomCrosshair {
            length: 4,
            gap: 2,
            thickness: 1,
            dot: false,
            color: None,
            show_in_f5: true,
            style: CrosshairStyle::Cross,
            scale: 1,
        }
    }

    /// Every quad `d` holds, as `[left, top, right, bottom]` in GUI pixels, in draw order.
    fn quads(d: &DrawList) -> Vec<[i32; 4]> {
        d.vertices()
            .chunks(6)
            .map(|quad| {
                let xs = quad.iter().map(|v| v.pos[0]);
                let ys = quad.iter().map(|v| v.pos[1]);
                let (l, r) = (
                    xs.clone().fold(f32::MAX, f32::min),
                    xs.fold(f32::MIN, f32::max),
                );
                let (t, b) = (
                    ys.clone().fold(f32::MAX, f32::min),
                    ys.fold(f32::MIN, f32::max),
                );
                [l as i32, t as i32, r as i32, b as i32]
            })
            .collect()
    }

    /// The GUI pixels `quads` cover; a pixel covered twice fails (the inverting blend would
    /// flip it back).
    fn covered(quads: &[[i32; 4]]) -> std::collections::BTreeSet<(i32, i32)> {
        let mut pixels = std::collections::BTreeSet::new();
        for &[l, t, r, b] in quads {
            for y in t..b {
                for x in l..r {
                    assert!(pixels.insert((x, y)), "({x}, {y}) is drawn twice");
                }
            }
        }
        pixels
    }

    /// The star, as offsets from its centre pixel, independent of
    /// [`STAR_PATTERN`]: the arms' pixels at 1, 2, 4 and 5 from the centre (3 and the centre
    /// itself are hollow), a pixel each side of every arm at 2 and 3, none on the diagonals.
    const STAR_OFFSETS: [(i32, i32); 32] = [
        (0, -5),
        (0, -4),
        (-1, -3),
        (1, -3),
        (-1, -2),
        (0, -2),
        (1, -2),
        (-3, -1),
        (-2, -1),
        (0, -1),
        (2, -1),
        (3, -1),
        (-5, 0),
        (-4, 0),
        (-2, 0),
        (-1, 0),
        (1, 0),
        (2, 0),
        (4, 0),
        (5, 0),
        (-3, 1),
        (-2, 1),
        (0, 1),
        (2, 1),
        (3, 1),
        (-1, 2),
        (0, 2),
        (1, 2),
        (-1, 3),
        (1, 3),
        (0, 4),
        (0, 5),
    ];

    /// The Star style draws exactly its star, centred on the screen's
    /// centre pixel, `scale` GUI pixels per star pixel, in the mod's color.
    #[test]
    fn the_star_draws_exactly_the_users_pattern_at_every_scale() {
        // The pattern is a four-pointed star: a quarter turn maps it onto itself.
        let set: std::collections::BTreeSet<_> = STAR_OFFSETS.iter().copied().collect();
        assert_eq!(set.len(), 32);
        assert!(set.iter().all(|&(x, y)| set.contains(&(-y, x))));

        let ctx = ScreenCtx::new(ScaledResolution::new(101, 61, 1, false), 0.0);
        let (cx, cy) = (50, 30);
        for scale in 1..=4 {
            let star = CustomCrosshair {
                style: CrosshairStyle::Star,
                scale,
                // The Cross's sizes do not reach the Star.
                length: 9,
                gap: 7,
                thickness: 3,
                dot: true,
                ..crosshair()
            };
            let mut d = DrawList::new();
            star.draw(&mut d, &ctx, None);
            assert!(d.batches().iter().all(|b| b.blend == UiBlend::Invert));
            assert!(d.vertices().iter().all(|v| v.color == [1.0; 4]));
            let start = cx - (scale - 1) / 2;
            let top = cy - (scale - 1) / 2;
            let mut expected = std::collections::BTreeSet::new();
            for &(dx, dy) in &STAR_OFFSETS {
                for y in 0..scale {
                    for x in 0..scale {
                        expected.insert((start + dx * scale + x, top + dy * scale + y));
                    }
                }
            }
            assert_eq!(covered(&quads(&d)), expected, "scale {scale}");
            assert_eq!(quads(&d).len(), 20, "one rectangle per run, scale {scale}");
        }

        // Custom color: the same pixels in that color, alpha blended.
        let star = CustomCrosshair {
            style: CrosshairStyle::Star,
            color: Some(0xC0FF_FF00),
            ..crosshair()
        };
        let mut d = DrawList::new();
        star.draw(&mut d, &ctx, None);
        assert!(d.batches().iter().all(|b| b.blend == UiBlend::Alpha));
        assert!(d
            .vertices()
            .iter()
            .all(|v| v.color == unpack_argb(0xC0FF_FF00)));
        let pixels = covered(&quads(&d));
        assert_eq!(pixels.len(), 32);
        assert!(STAR_OFFSETS
            .iter()
            .all(|&(dx, dy)| pixels.contains(&(cx + dx, cy + dy))));
    }

    /// A PNG encoded in memory, `pixels` row by row as `0xAARRGGBB`.
    fn png(width: u32, height: u32, pixels: &[u32]) -> Vec<u8> {
        let rgba: Vec<u8> = pixels
            .iter()
            .flat_map(|&argb| {
                let [a, r, g, b] = argb.to_be_bytes();
                [r, g, b, a]
            })
            .collect();
        let image = image::RgbaImage::from_raw(width, height, rgba).expect("pixels fit");
        let mut out = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("encode");
        out.into_inner()
    }

    /// A custom image draws its own pixels, in their own colors and alpha,
    /// centred like the vanilla sprite and `scale` GUI pixels per image pixel. Transparent
    /// pixels draw nothing; a row's same-colored neighbours share one rectangle.
    #[test]
    fn a_png_draws_its_pixels_where_expected() {
        const RED: u32 = 0xFFFF_0000;
        const GREEN_HALF: u32 = 0x8000_FF00;
        const BLUE: u32 = 0xFF00_00FF;
        let bytes = png(3, 2, &[RED, RED, 0x00FF_FFFF, 0, GREEN_HALF, BLUE]);
        let image = CrosshairImage::from_png(&bytes).expect("a good PNG");
        assert_eq!((image.width(), image.height()), (3, 2));
        let ctx = ScreenCtx::new(ScaledResolution::new(101, 61, 1, false), 0.0);
        let style = CustomCrosshair {
            style: CrosshairStyle::Image,
            // The color applies to the Cross and the Star only.
            color: Some(0xFF12_3456),
            ..crosshair()
        };
        let drawn = |scale: i32| {
            let mut d = DrawList::new();
            CustomCrosshair { scale, ..style }.draw(&mut d, &ctx, Some(&image));
            assert!(d.batches().iter().all(|b| b.blend == UiBlend::Alpha));
            let colors: Vec<[f32; 4]> = d.vertices().chunks(6).map(|q| q[0].color).collect();
            quads(&d).into_iter().zip(colors).collect::<Vec<_>>()
        };
        // 3 x 2 around (50, 30): the middle column on x 50, the extra row down.
        assert_eq!(
            drawn(1),
            [
                ([49, 30, 51, 31], unpack_argb(RED)),
                ([50, 31, 51, 32], unpack_argb(GREEN_HALF)),
                ([51, 31, 52, 32], unpack_argb(BLUE)),
            ]
        );
        assert_eq!(
            drawn(2),
            [
                ([48, 29, 52, 31], unpack_argb(RED)),
                ([50, 31, 52, 33], unpack_argb(GREEN_HALF)),
                ([52, 31, 54, 33], unpack_argb(BLUE)),
            ]
        );
        // A 16 x 16 image covers vanilla's sprite exactly: `GuiIngame` blits it at w/2 - 7.
        let full = png(16, 16, &[0xFFFF_FFFF; 256]);
        let full = CrosshairImage::from_png(&full).expect("16 x 16");
        let rects: Vec<_> = full.rects(cx_of(&ctx), cy_of(&ctx), 1).collect();
        assert_eq!(rects.first().map(|r| r.0), Some([43, 23, 59, 24]));
        assert_eq!(rects.last().map(|r| r.0), Some([43, 38, 59, 39]));
    }

    fn cx_of(ctx: &ScreenCtx) -> i32 {
        ctx.width / 2
    }

    fn cy_of(ctx: &ScreenCtx) -> i32 {
        ctx.height / 2
    }

    /// A file that is not a PNG, is too large or shows nothing is refused with an
    /// error (never a panic), and the Image style with no usable image draws the Cross.
    #[test]
    fn a_bad_image_is_refused_and_the_image_style_falls_back_to_the_cross() {
        for (bytes, what) in [
            (b"not a png at all".to_vec(), "garbage"),
            (Vec::new(), "an empty file"),
            (png(65, 1, &[0xFFFF_FFFF; 65]), "65 pixels wide"),
            (png(2, 2, &[0x00FF_FFFF; 4]), "every pixel transparent"),
            (png(1, 1, &[0xFF00_0000])[..20].to_vec(), "a cut-off file"),
        ] {
            match CrosshairImage::from_png(&bytes) {
                Err(UiError::CrosshairImage(_)) => {}
                other => panic!("{what}: {other:?}"),
            }
        }
        assert!(
            CrosshairImage::from_rgba(2, 2, &[255; 15]).is_err(),
            "short buffer"
        );
        assert!(CrosshairImage::from_png(&png(64, 1, &[0xFFFF_FFFF; 64])).is_ok());

        let ctx = ScreenCtx::new(ScaledResolution::new(101, 61, 1, false), 0.0);
        let mut cross = DrawList::new();
        crosshair().draw(&mut cross, &ctx, None);
        let mut fallback = DrawList::new();
        CustomCrosshair {
            style: CrosshairStyle::Image,
            ..crosshair()
        }
        .draw(&mut fallback, &ctx, None);
        assert_eq!(quads(&fallback), quads(&cross));
        assert_eq!(fallback.batches(), cross.batches());

        // The control: a usable image draws itself, not the Cross.
        let image = CrosshairImage::from_png(&png(1, 1, &[0xFF00_FF00])).expect("1 x 1");
        let mut d = DrawList::new();
        CustomCrosshair {
            style: CrosshairStyle::Image,
            ..crosshair()
        }
        .draw(&mut d, &ctx, Some(&image));
        assert_eq!(quads(&d), [[50, 30, 51, 31]]);
    }

    #[test]
    fn a_one_pixel_cross_is_four_arms_around_an_empty_centre() {
        let (rects, count) = crosshair().rects(100, 50);
        assert_eq!(count, 4);
        assert_eq!(
            &rects[..count],
            &[
                [94, 50, 98, 51],
                [103, 50, 107, 51],
                [100, 44, 101, 48],
                [100, 53, 101, 57],
            ]
        );
    }

    #[test]
    fn an_even_thickness_puts_its_extra_pixel_right_and_down() {
        let style = CustomCrosshair {
            thickness: 2,
            gap: 0,
            dot: true,
            ..crosshair()
        };
        let (rects, count) = style.rects(10, 10);
        assert_eq!(count, 5);
        assert_eq!(rects[4], [10, 10, 12, 12], "the dot is the band square");
        assert_eq!(
            rects[0],
            [6, 10, 10, 12],
            "gap 0: the left arm touches the band"
        );
        let odd = CustomCrosshair {
            thickness: 3,
            dot: true,
            length: 0,
            ..crosshair()
        };
        let (rects, count) = odd.rects(10, 10);
        assert_eq!((count, rects[0]), (1, [9, 9, 12, 12]), "odd: centred");
    }

    #[test]
    fn no_rectangles_overlap() {
        for thickness in 1..=4 {
            for gap in 0..=3 {
                let style = CustomCrosshair {
                    thickness,
                    gap,
                    dot: true,
                    ..crosshair()
                };
                let (rects, count) = style.rects(0, 0);
                for (i, a) in rects[..count].iter().enumerate() {
                    for b in &rects[i + 1..count] {
                        let disjoint = a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1];
                        assert!(disjoint, "{a:?} overlaps {b:?} (t={thickness}, gap={gap})");
                    }
                }
            }
        }
    }

    #[test]
    fn inverted_mode_draws_white_invert_quads_and_custom_mode_its_colour() {
        let ctx = ScreenCtx::new(ScaledResolution::new(640, 480, 1, false), 0.0);
        let mut d = DrawList::new();
        crosshair().draw(&mut d, &ctx, None);
        assert_eq!(d.vertices().len(), 4 * 6);
        assert!(d.batches().iter().all(|b| b.blend == UiBlend::Invert));
        assert!(d.vertices().iter().all(|v| v.color == [1.0; 4]));

        let mut d = DrawList::new();
        let custom = CustomCrosshair {
            color: Some(0x80FF_0000),
            ..crosshair()
        };
        custom.draw(&mut d, &ctx, None);
        assert!(d.batches().iter().all(|b| b.blend == UiBlend::Alpha));
        assert!(d
            .vertices()
            .iter()
            .all(|v| v.color == unpack_argb(0x80FF_0000)));
    }

    #[test]
    fn the_shiny_pots_setting_is_per_thread_and_off_by_default() {
        assert_eq!(shiny_pots(), None);
        set_shiny_pots(Some(ShinyPotsArea::WholeSlot));
        assert_eq!(shiny_pots(), Some(ShinyPotsArea::WholeSlot));
        std::thread::spawn(|| assert_eq!(shiny_pots(), None))
            .join()
            .unwrap();
        set_shiny_pots(None);
        assert_eq!(shiny_pots(), None);
    }

    #[test]
    fn the_square_glint_covers_the_chosen_square_in_two_overlay_foil_layers() {
        for (area, (l, t, r, b)) in [
            (ShinyPotsArea::ItemBox, (40.0, 60.0, 56.0, 76.0)),
            (ShinyPotsArea::WholeSlot, (38.0, 58.0, 58.0, 78.0)),
        ] {
            let mut d = DrawList::new();
            draw_square_glint(&mut d, 40, 60, area, 1_234);
            let vertices = d.vertices();
            assert_eq!(vertices.len(), 12, "two layers of two triangles");
            for v in vertices {
                assert!(v.pos[0] == l || v.pos[0] == r, "{:?}", v.pos);
                assert!(v.pos[1] == t || v.pos[1] == b, "{:?}", v.pos);
                assert_eq!(v.color, unpack_argb(GLINT_COLOR_ARGB));
            }
            for batch in d.batches() {
                assert_eq!(batch.blend, UiBlend::Glint);
                assert_eq!(batch.depth, UiDepth::Overlay, "not the GL_EQUAL model foil");
                assert_eq!(batch.texture, UiTexture::gui(ENCHANTED_ITEM_GLINT_TEXTURE));
            }
            // The state window is restored for whatever the caller draws next.
            d.rect(0, 0, 1, 1, 0xFFFF_FFFF);
            assert_eq!(d.batches().last().unwrap().depth, UiDepth::Overlay);
        }
    }

    #[test]
    fn square_glint_uvs_follow_the_1_7_layers() {
        // Layer 0 at t = 1500 ms is half way through its 3000 ms period: scroll 128.
        assert_eq!(square_glint_uv(1_500, 0, 0.0, 0.0), [0.5, 0.0]);
        assert_eq!(
            square_glint_uv(1_500, 0, 16.0, 16.0),
            [(128.0 + 16.0 + 64.0) / 256.0, 0.0625]
        );
        // Layer 1 leans the other way and wraps on its own 4873 ms period.
        assert_eq!(
            square_glint_uv(4_873, 1, 0.0, 16.0),
            [-16.0 / 256.0, 0.0625]
        );
    }

    /// The five bands against 20, a player's default max health: a score exactly on a boundary
    /// takes the lower color.
    #[test]
    fn health_colors_band_a_score_by_its_share_of_max_health() {
        for (score, code) in [
            (21, "\u{a7}2"),
            (40, "\u{a7}2"),
            (20, "\u{a7}a"),
            (16, "\u{a7}a"),
            (15, "\u{a7}e"),
            (11, "\u{a7}e"),
            (10, "\u{a7}6"),
            (6, "\u{a7}6"),
            (5, "\u{a7}c"),
            (0, "\u{a7}c"),
            (-3, "\u{a7}c"),
        ] {
            assert_eq!(health_color_code(score, 20.0), code, "{score} of 20");
        }
        // The boundaries follow the max: 30 of 40 is exactly three quarters, 7.5 half of 15.
        assert_eq!(health_color_code(30, 40.0), "\u{a7}e");
        assert_eq!(health_color_code(31, 40.0), "\u{a7}a");
        assert_eq!(health_color_code(7, 15.0), "\u{a7}6");
        assert_eq!(health_color_code(8, 15.0), "\u{a7}e");
        // No usable max health: 20.
        for max_health in [0.0, -4.0, f32::NAN, f32::INFINITY] {
            assert_eq!(health_color_code(10, max_health), "\u{a7}6", "{max_health}");
            assert_eq!(health_color_code(20, max_health), "\u{a7}a", "{max_health}");
        }
        assert_eq!(health_color_code(i32::MAX, 20.0), "\u{a7}2");
        assert_eq!(health_color_code(i32::MIN, 20.0), "\u{a7}c");
    }
}
