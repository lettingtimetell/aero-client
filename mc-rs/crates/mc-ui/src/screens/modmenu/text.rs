//! The menu's text: Segoe UI from `C:\Windows\Fonts`, rasterised with `ab_glyph` into a glyph
//! atlas at the exact pixel size each style needs, or the Minecraft font when the TTFs are
//! missing. Other systems use a sans-serif face of their own (`system_font`), drawn at
//! a size that keeps Segoe UI's widths.
//!
//! Glyphs are rasterised on first use and cached by `(weight, size, glyph)`; the atlas is
//! re-uploaded only when it gained glyphs ([`MenuText::take_upload`]). The font files are read
//! once per process ([`prewarm`] starts that on a background thread at client start-up, so the
//! first menu open does not pay for it).

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::sync::{Arc, LazyLock, OnceLock};

use ab_glyph::{Font, FontArc, GlyphId, PxScale, ScaleFont};

use super::paint::{Painter, Rect, Rgba};
use crate::font::{FontRenderer, GlyphQuad, SolidRect, TextSink};
use crate::widget::UiTexture;

/// Atlas side length (RGBA8).
pub const ATLAS_SIZE: u32 = 1024;

/// Text below this size (physical pixels) is placed to a quarter of a pixel.
const FINE_BELOW: f32 = 26.0;

static ATLAS_KEY: LazyLock<UiTexture> = LazyLock::new(|| {
    UiTexture::Resource(mc_assets::ResourceLocation::new(
        "mcrs",
        "modmenu/segoe_atlas",
    ))
});

/// The UI texture key the atlas is uploaded under.
#[must_use]
pub fn atlas_key() -> UiTexture {
    ATLAS_KEY.clone()
}

/// Font weight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Weight {
    /// `segoeui.ttf` (400).
    Regular,
    /// `seguisb.ttf` (600).
    Semibold,
    /// `segoeuib.ttf` (700).
    Bold,
}

impl Weight {
    fn index(self) -> usize {
        match self {
            Weight::Regular => 0,
            Weight::Semibold => 1,
            Weight::Bold => 2,
        }
    }
}

/// How one run of text looks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextStyle {
    /// CSS `font-size` in physical pixels (the em size).
    pub size: f32,
    /// Weight.
    pub weight: Weight,
    /// CSS `letter-spacing` in em.
    pub tracking: f32,
    /// CSS `text-transform: uppercase` (ASCII).
    pub upper: bool,
}

impl TextStyle {
    /// Regular text at `size` px.
    #[must_use]
    pub const fn new(size: f32) -> TextStyle {
        TextStyle {
            size,
            weight: Weight::Regular,
            tracking: 0.0,
            upper: false,
        }
    }

    /// The same style at another weight.
    #[must_use]
    pub const fn weight(self, weight: Weight) -> TextStyle {
        TextStyle { weight, ..self }
    }

    /// Small caps label style: uppercase with letter spacing.
    #[must_use]
    pub const fn caps(self, tracking: f32) -> TextStyle {
        TextStyle {
            tracking,
            upper: true,
            ..self
        }
    }
}

/// The menu's TrueType faces: Segoe UI on Windows, the system's sans-serif face elsewhere
/// (`system_font`).
pub struct UiFaces {
    /// Regular, semibold and bold, in [`Weight`] order.
    pub fonts: [FontArc; 3],
    /// Every size is drawn this many times as large: exactly 1 for Segoe UI, below 1 for a face
    /// wider than it, so that text keeps the widths the menus were laid out with.
    pub size_factor: f32,
}

impl std::fmt::Debug for UiFaces {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiFaces")
            .field("size_factor", &self.size_factor)
            .finish_non_exhaustive()
    }
}

type Faces = Option<Arc<UiFaces>>;

static FACES: OnceLock<Faces> = OnceLock::new();

#[cfg(windows)]
fn fonts_dir() -> std::path::PathBuf {
    let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
    std::path::PathBuf::from(windir).join("Fonts")
}

#[cfg(not(windows))]
fn load_faces() -> Faces {
    let (fonts, size_factor) = super::system_font::load_system_faces()?;
    Some(Arc::new(UiFaces { fonts, size_factor }))
}

#[cfg(windows)]
fn load_faces() -> Faces {
    let dir = fonts_dir();
    let read = |name: &str| {
        let path = dir.join(name);
        // Mapped from the OS's file cache (shared, no private copy) when
        // possible; read into memory as before otherwise. The same bytes either way.
        if let Some(font) = mc_render::w21_mb::map_file_for_process(&path)
            .and_then(|bytes| FontArc::try_from_slice(bytes).ok())
        {
            return Some(font);
        }
        std::fs::read(path)
            .ok()
            .and_then(|bytes| FontArc::try_from_vec(bytes).ok())
    };
    let regular = read("segoeui.ttf")?;
    let semibold = read("seguisb.ttf").unwrap_or_else(|| regular.clone());
    let bold = read("segoeuib.ttf").unwrap_or_else(|| semibold.clone());
    Some(Arc::new(UiFaces {
        fonts: [regular, semibold, bold],
        size_factor: 1.0,
    }))
}

fn faces() -> Faces {
    FACES.get_or_init(load_faces).clone()
}

/// The menu's TrueType faces, read once per process (`None`: the menus use the Minecraft font).
/// For other CPU-drawn text that should look like the menus' (the video export's panel).
#[must_use]
pub fn ui_faces() -> Option<Arc<UiFaces>> {
    faces()
}

/// Read the menu's font files on a background thread so the first menu open is instant.
pub fn prewarm() {
    if FACES.get().is_none() {
        let _ = std::thread::Builder::new()
            .name("mc-rs modmenu fonts".into())
            .spawn(|| {
                let _ = faces();
            });
    }
}

/// A quick hash for the small keys below, looked up thousands of times a frame. The keys are the
/// menu's own, so nobody can pick ones that collide.
#[derive(Debug, Default, Clone, Copy)]
struct Quick(u64);

impl Hasher for Quick {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for part in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..part.len()].copy_from_slice(part);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    fn write_u64(&mut self, word: u64) {
        let mixed = (self.0.rotate_left(23) ^ word).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = mixed ^ (mixed >> 32);
    }
}

type QuickMap<K, V> = HashMap<K, V, BuildHasherDefault<Quick>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GlyphKey {
    weight: u8,
    /// Size in quarter pixels.
    size: u16,
    id: u16,
    /// How far right of a whole pixel it starts, in quarter pixels.
    shift: u8,
}

impl Hash for GlyphKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let [size, id] = [self.size, self.id].map(u64::from);
        let [weight, shift] = [self.weight, self.shift].map(u64::from);
        state.write_u64(size | id << 16 | weight << 32 | shift << 40);
    }
}

/// A text laid out on one line.
#[derive(Debug)]
struct Line {
    text: Box<str>,
    style: TextStyle,
    /// Its glyphs and how far along the line each starts.
    glyphs: Vec<(GlyphId, f32)>,
    /// The advance width.
    width: f32,
    /// How far the baseline lies under the line's top ([`MenuText::metrics`]).
    ascent: f32,
}

/// Lines kept laid out. The menu shows some hundred texts, mostly the same frame after frame.
const KEPT_LINES: usize = 2048;

#[derive(Debug, Clone, Copy)]
struct GlyphSlot {
    /// UV rectangle (u0, v0, u1, v1).
    uv: [f32; 4],
    /// Offset of the bitmap's top-left from (pen x, baseline).
    offset: [f32; 2],
    /// Bitmap size in pixels (0 for blank glyphs such as space).
    size: [f32; 2],
}

/// Segoe UI or Minecraft-font text for the menu.
pub struct MenuText {
    faces: Faces,
    /// How far under a line's top its baseline lies, in ems, by weight ([`baseline_in_ems`]).
    baselines: [f32; 3],
    pixels: Vec<u8>,
    glyphs: QuickMap<GlyphKey, GlyphSlot>,
    /// The lines measured or drawn lately, by the hash of their text and style.
    lines: RefCell<QuickMap<u64, Arc<Line>>>,
    /// The letters of the line being drawn (kept for its memory).
    letters: Vec<([f32; 4], [f32; 4], Rgba)>,
    shelf_x: u32,
    shelf_y: u32,
    shelf_h: u32,
    dirty: bool,
}

impl std::fmt::Debug for MenuText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MenuText")
            .field("segoe", &self.faces.is_some())
            .field("glyphs", &self.glyphs.len())
            .finish_non_exhaustive()
    }
}

impl Default for MenuText {
    fn default() -> Self {
        Self::load()
    }
}

impl MenuText {
    /// Segoe UI if the system has it (elsewhere its own sans-serif face), else the Minecraft
    /// font.
    #[must_use]
    pub fn load() -> MenuText {
        MenuText::with_faces(faces())
    }

    /// Always the Minecraft font (tests, and machines without a usable face).
    #[must_use]
    pub fn minecraft_only() -> MenuText {
        MenuText::with_faces(None)
    }

    fn with_faces(faces: Faces) -> MenuText {
        let baselines = faces.as_ref().map_or([0.0; 3], |faces| {
            [0, 1, 2].map(|i| baseline_in_ems(&faces.fonts[i]))
        });
        MenuText {
            faces,
            baselines,
            pixels: Vec::new(),
            glyphs: QuickMap::default(),
            lines: RefCell::default(),
            letters: Vec::new(),
            shelf_x: 0,
            shelf_y: 0,
            shelf_h: 0,
            dirty: false,
        }
    }

    /// Whether a TrueType face is in use: Segoe UI, or the system's own sans-serif face where
    /// there is no Segoe UI. `false`: the Minecraft font.
    #[must_use]
    pub fn is_segoe(&self) -> bool {
        self.faces.is_some()
    }

    /// Whether this renderer has a glyph for every character of `text`: always with the
    /// Minecraft font; with Segoe UI, unless the text needs a script it lacks (CJK, for
    /// example), where the caller can fall back to the Minecraft font's unicode pages.
    /// (W9: song titles.)
    #[must_use]
    pub fn covers(&self, text: &str) -> bool {
        let Some(faces) = &self.faces else {
            return true;
        };
        let face = &faces.fonts[Weight::Regular.index()];
        text.chars()
            .all(|c| c.is_whitespace() || c.is_control() || face.glyph_id(c).0 != 0)
    }

    /// Make the next [`MenuText::take_upload`] hand out the whole atlas again (the renderer
    /// that held it was rebuilt). Nothing happens before the first glyph exists.
    pub fn mark_dirty(&mut self) {
        if !self.pixels.is_empty() {
            self.dirty = true;
        }
    }

    /// The atlas pixels if glyphs were added since the last call (upload them).
    pub fn take_upload(&mut self) -> Option<&[u8]> {
        if std::mem::take(&mut self.dirty) {
            Some(&self.pixels)
        } else {
            None
        }
    }

    fn scale_for(font: &FontArc, size: f32) -> PxScale {
        // ab_glyph's PxScale is the ascent-to-descent height; CSS sizes are the em.
        let em = font.units_per_em().unwrap_or(1000.0);
        PxScale::from(size * font.height_unscaled() / em)
    }

    /// How far the baseline lies under the line's top, and the full line height, in pixels. The
    /// words stand in the middle of the line, so a line centred in a button looks centred.
    #[must_use]
    pub fn metrics(&self, style: TextStyle) -> (f32, f32) {
        match &self.faces {
            Some(faces) => {
                let font = &faces.fonts[style.weight.index()];
                let size = style.size * faces.size_factor;
                let scaled = font.as_scaled(Self::scale_for(font, size));
                (
                    self.baselines[style.weight.index()] * size,
                    scaled.ascent() - scaled.descent(),
                )
            }
            None => {
                let k = style.size / 8.0;
                (7.0 * k, 9.0 * k)
            }
        }
    }

    /// The advance width of `text` in pixels.
    #[must_use]
    pub fn measure(&self, text: &str, style: TextStyle, mc: &FontRenderer) -> f32 {
        let Some(faces) = &self.faces else {
            let k = style.size / 8.0;
            let tracking = style.tracking * style.size * text.chars().count() as f32;
            return if style.upper {
                let width: i32 = text
                    .chars()
                    .map(|c| mc.char_width(c.to_ascii_uppercase()))
                    .sum();
                width as f32 * k + tracking
            } else {
                mc.string_width(text) as f32 * k + tracking
            };
        };
        self.line(faces, text, style).width
    }

    /// `text` laid out on one line.
    fn line(&self, faces: &UiFaces, text: &str, style: TextStyle) -> Arc<Line> {
        let mut hash = Quick::default();
        hash.write(text.as_bytes());
        let [size, tracking] = [style.size, style.tracking].map(|v| u64::from(v.to_bits()));
        hash.write_u64(size | tracking << 32);
        hash.write_u64(style.weight.index() as u64 | u64::from(style.upper) << 8);
        let key = hash.finish();
        let mut lines = self.lines.borrow_mut();
        if let Some(line) = lines.get(&key) {
            if line.style == style && *line.text == *text {
                return Arc::clone(line);
            }
        }
        let font = &faces.fonts[style.weight.index()];
        let scaled = font.as_scaled(Self::scale_for(font, style.size * faces.size_factor));
        let mut glyphs = Vec::with_capacity(text.len());
        let mut width = 0.0;
        let mut previous: Option<GlyphId> = None;
        for c in text.chars() {
            let c = if style.upper {
                c.to_ascii_uppercase()
            } else {
                c
            };
            let id = scaled.glyph_id(c);
            if let Some(p) = previous {
                width += scaled.kern(p, id);
            }
            glyphs.push((id, width));
            width += scaled.h_advance(id) + style.tracking * style.size;
            previous = Some(id);
        }
        let line = Arc::new(Line {
            text: text.into(),
            style,
            glyphs,
            width,
            ascent: self.baselines[style.weight.index()] * style.size * faces.size_factor,
        });
        if lines.len() >= KEPT_LINES {
            lines.clear();
        }
        lines.insert(key, Arc::clone(&line));
        line
    }

    /// The longest prefix of `text` (in bytes) that fits in `max_width`, cut at a word boundary
    /// when possible. Used for wrapping.
    #[must_use]
    pub fn fit_words(
        &self,
        text: &str,
        max_width: f32,
        style: TextStyle,
        mc: &FontRenderer,
    ) -> usize {
        if self.measure(text, style, mc) <= max_width {
            return text.len();
        }
        let mut best = 0;
        for (index, c) in text.char_indices() {
            if c == ' ' {
                if self.measure(&text[..index], style, mc) <= max_width {
                    best = index;
                } else {
                    break;
                }
            }
        }
        if best == 0 {
            // One long word: cut it by characters.
            let mut end = 0;
            for (index, c) in text.char_indices() {
                let next = index + c.len_utf8();
                if self.measure(&text[..next], style, mc) > max_width {
                    break;
                }
                end = next;
            }
            return end.max(text.chars().next().map_or(0, char::len_utf8));
        }
        best
    }

    fn glyph(
        &mut self,
        font: &FontArc,
        weight: Weight,
        size: f32,
        id: GlyphId,
        shift: u8,
    ) -> Option<GlyphSlot> {
        let key = GlyphKey {
            weight: weight.index() as u8,
            size: (size * 4.0).round().clamp(1.0, 65_535.0) as u16,
            id: id.0,
            shift,
        };
        if let Some(slot) = self.glyphs.get(&key) {
            return Some(*slot);
        }
        let scale = Self::scale_for(font, size);
        let start = ab_glyph::point(f32::from(shift) * 0.25, 0.0);
        let glyph = id.with_scale_and_position(scale, start);
        let Some(outlined) = font.outline_glyph(glyph) else {
            let slot = GlyphSlot {
                uv: [0.0; 4],
                offset: [0.0; 2],
                size: [0.0; 2],
            };
            self.glyphs.insert(key, slot);
            return Some(slot);
        };
        let bounds = outlined.px_bounds();
        let (w, h) = (
            (bounds.max.x - bounds.min.x).ceil().max(0.0) as u32,
            (bounds.max.y - bounds.min.y).ceil().max(0.0) as u32,
        );
        if w == 0 || h == 0 || w + 2 > ATLAS_SIZE || h + 2 > ATLAS_SIZE {
            return None;
        }
        if self.pixels.is_empty() {
            self.pixels = vec![0; (ATLAS_SIZE * ATLAS_SIZE * 4) as usize];
        }
        if self.shelf_x + w + 1 > ATLAS_SIZE {
            self.shelf_x = 0;
            self.shelf_y += self.shelf_h + 1;
            self.shelf_h = 0;
        }
        if self.shelf_y + h + 1 > ATLAS_SIZE {
            // Full: start over. Rare (it needs many sizes); glyphs re-rasterise on demand.
            self.glyphs.clear();
            self.pixels.fill(0);
            self.shelf_x = 0;
            self.shelf_y = 0;
            self.shelf_h = 0;
        }
        let (ox, oy) = (self.shelf_x + 1, self.shelf_y + 1);
        let pixels = &mut self.pixels;
        outlined.draw(|x, y, coverage| {
            let (px, py) = (ox + x, oy + y);
            if px < ATLAS_SIZE && py < ATLAS_SIZE {
                let i = ((py * ATLAS_SIZE + px) * 4) as usize;
                // A slight contrast lift: thin strokes stay legible over busy glass.
                let a = coverage.clamp(0.0, 1.0).powf(0.85);
                pixels[i] = 255;
                pixels[i + 1] = 255;
                pixels[i + 2] = 255;
                pixels[i + 3] = (a * 255.0).round() as u8;
            }
        });
        self.shelf_x += w + 1;
        self.shelf_h = self.shelf_h.max(h + 1);
        self.dirty = true;
        let atlas = ATLAS_SIZE as f32;
        let slot = GlyphSlot {
            uv: [
                ox as f32 / atlas,
                oy as f32 / atlas,
                (ox + w) as f32 / atlas,
                (oy + h) as f32 / atlas,
            ],
            offset: [bounds.min.x, bounds.min.y],
            size: [w as f32, h as f32],
        };
        self.glyphs.insert(key, slot);
        Some(slot)
    }

    /// Draw `text` with its line box's top-left at `(x, top)`. Returns the advance width.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        painter: &mut Painter<'_>,
        mc: &mut FontRenderer,
        text: &str,
        x: f32,
        top: f32,
        style: TextStyle,
        color: Rgba,
    ) -> f32 {
        self.draw_layers(painter, mc, text, style, &[(x, top, color)])
    }

    /// Draw `text` once per layer (`x`, `top` and colour of each), the first one lowest: a text on
    /// its shadows. The line is laid out once for all of them. Returns the advance width.
    pub fn draw_layers(
        &mut self,
        painter: &mut Painter<'_>,
        mc: &mut FontRenderer,
        text: &str,
        style: TextStyle,
        layers: &[(f32, f32, Rgba)],
    ) -> f32 {
        let Some(faces) = self.faces.clone() else {
            let mut width = 0.0;
            for &(x, top, color) in layers {
                width = draw_minecraft(painter, mc, text, x, top, style, color);
            }
            return width;
        };
        let font = &faces.fonts[style.weight.index()];
        let texture = &*ATLAS_KEY;
        let size = style.size * faces.size_factor;
        // Small letters start on quarter pixels: on whole ones their gaps come out uneven. In large
        // ones that does not show, and their shapes would fill the atlas.
        let fine = style.size < FINE_BELOW;
        let line = self.line(&faces, text, style);
        let mut letters = std::mem::take(&mut self.letters);
        for &(x, top, color) in layers {
            if color[3] * painter.alpha <= 0.0 {
                continue;
            }
            letters.clear();
            let baseline = (top + line.ascent).round();
            for &(id, along) in &line.glyphs {
                let pen = x + along;
                let (start, shift) = if fine {
                    let quarters = (pen * 4.0).round();
                    let whole = (quarters * 0.25).floor();
                    (whole, (quarters - whole * 4.0) as u8)
                } else {
                    (pen.round(), 0)
                };
                let Some(slot) = self.glyph(font, style.weight, size, id, shift) else {
                    continue;
                };
                if slot.size[0] > 0.0 {
                    let gx = start + slot.offset[0];
                    let gy = baseline + slot.offset[1];
                    let corners = [gx, gy, gx + slot.size[0], gy + slot.size[1]];
                    letters.push((corners, slot.uv, color));
                }
            }
            painter.letters(texture, &mut letters);
        }
        self.letters = letters;
        line.width
    }
}

/// How far under the top of its line a text's baseline lies, in ems, with the words in the middle
/// of the line. By the font's own ascent they stand lower than that: a font keeps more room above
/// its letters (for accents) than below them.
fn baseline_in_ems(font: &FontArc) -> f32 {
    /// Large, so that the whole pixels of a letter's bounds don't matter.
    const SIZE: f32 = 1000.0;
    let scaled = font.as_scaled(MenuText::scale_for(font, SIZE));
    ((scaled.ascent() - scaled.descent()) * 0.5 + word_middle(font, SIZE)) / SIZE
}

/// How far above its baseline a word looks centred at text size `size`: a third of the way from
/// the middle of its capitals to the middle of its small letters.
fn word_middle(font: &FontArc, size: f32) -> f32 {
    let scale = MenuText::scale_for(font, size);
    let height = |letter: char, usual: f32| {
        font.outline_glyph(font.glyph_id(letter).with_scale(scale))
            .map_or(size * usual, |glyph| -glyph.px_bounds().min.y)
    };
    height('H', 0.7) / 3.0 + height('x', 0.5) / 6.0
}

/// Minecraft-font fallback: the vanilla glyphs scaled so the cell matches the style's size.
fn draw_minecraft(
    painter: &mut Painter<'_>,
    mc: &mut FontRenderer,
    text: &str,
    x: f32,
    top: f32,
    style: TextStyle,
    color: Rgba,
) -> f32 {
    let k = style.size / 8.0;
    let packed = ((color[3].clamp(0.0, 1.0) * 255.0) as u32) << 24
        | ((color[0].clamp(0.0, 1.0) * 255.0) as u32) << 16
        | ((color[1].clamp(0.0, 1.0) * 255.0) as u32) << 8
        | (color[2].clamp(0.0, 1.0) * 255.0) as u32;
    // Vanilla treats an alpha below 4 as opaque; keep fully faded text invisible instead.
    if (packed >> 24) < 4 {
        return mc.string_width(text) as f32 * k;
    }
    let mut sink = ScaledSink {
        painter,
        x,
        y: top,
        k,
    };
    let advance = if style.upper {
        let upper: String = text.chars().map(|c| c.to_ascii_uppercase()).collect();
        mc.draw_string(&mut sink, &upper, 0.0, 0.0, packed as i32, false)
    } else {
        mc.draw_string(&mut sink, text, 0.0, 0.0, packed as i32, false)
    };
    advance as f32 * k
}

struct ScaledSink<'p, 'a> {
    painter: &'p mut Painter<'a>,
    x: f32,
    y: f32,
    k: f32,
}

impl TextSink for ScaledSink<'_, '_> {
    fn glyph(&mut self, quad: GlyphQuad) {
        let p = |i: usize| {
            [
                self.x + quad.pos[i][0] * self.k,
                self.y + quad.pos[i][1] * self.k,
            ]
        };
        let (a, d) = (p(0), p(3));
        let color = crate::widget::unpack_argb(quad.color);
        self.painter.textured(
            &UiTexture::Font(quad.texture),
            Rect::new(a[0], a[1], d[0] - a[0], d[1] - a[1]),
            [quad.uv[0][0], quad.uv[0][1], quad.uv[3][0], quad.uv[3][1]],
            color,
        );
    }

    fn bar(&mut self, rect: SolidRect) {
        self.painter.rect(
            Rect::new(
                self.x + rect.x0 * self.k,
                self.y + rect.y0 * self.k,
                (rect.x1 - rect.x0) * self.k,
                (rect.y1 - rect.y0) * self.k,
            ),
            crate::widget::unpack_argb(rect.color),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widget::test_support::uniform_font;
    use crate::widget::DrawList;

    #[test]
    fn the_minecraft_fallback_measures_and_draws_scaled_glyphs() {
        let mut text = MenuText::minecraft_only();
        let mut mc = uniform_font();
        let style = TextStyle::new(16.0);
        // Uniform font: 5 px per glyph at 8 px, so 10 px per glyph at 16 px.
        assert_eq!(text.measure("abc", style, &mc), 30.0);
        let mut list = DrawList::new();
        let mut painter = Painter::new(&mut list);
        let advance = text.draw(&mut painter, &mut mc, "ab", 100.0, 50.0, style, [1.0; 4]);
        assert_eq!(advance, 20.0);
        assert!(!list.is_empty());
        assert!(list
            .vertices()
            .iter()
            .all(|v| v.pos[0] >= 100.0 && v.pos[1] >= 50.0));
    }

    #[test]
    fn wrapping_breaks_at_spaces() {
        let text = MenuText::minecraft_only();
        let mc = uniform_font();
        let style = TextStyle::new(8.0);
        // 5 px per glyph: "aaa bbb ccc" is 55 px; 40 px fits "aaa bbb" (35 px).
        let cut = text.fit_words("aaa bbb ccc", 40.0, style, &mc);
        assert_eq!(&"aaa bbb ccc"[..cut], "aaa bbb");
        assert_eq!(text.fit_words("short", 100.0, style, &mc), 5);
    }

    #[test]
    fn segoe_glyphs_land_in_the_atlas_when_the_font_exists() {
        let mut text = MenuText::load();
        if !text.is_segoe() {
            eprintln!("SKIP: Segoe UI is not installed");
            return;
        }
        let mut mc = uniform_font();
        let mut list = DrawList::new();
        let mut painter = Painter::new(&mut list);
        let style = TextStyle::new(14.0);
        let width = text.draw(&mut painter, &mut mc, "Glass", 0.0, 0.0, style, [1.0; 4]);
        assert!(width > 20.0 && width < 60.0, "{width}");
        assert!(text.take_upload().is_some(), "new glyphs need an upload");
        assert!(text.take_upload().is_none(), "and only once");
        // Cached: drawing again adds nothing.
        let mut list = DrawList::new();
        let mut painter = Painter::new(&mut list);
        text.draw(&mut painter, &mut mc, "Glass", 0.0, 0.0, style, [1.0; 4]);
        assert!(text.take_upload().is_none());
        assert!((text.measure("Glass", style, &mc) - width).abs() < 0.01);
        let (ascent, line) = text.metrics(style);
        assert!(ascent > 10.0 && line > ascent);
    }

    #[test]
    fn a_centred_line_has_its_words_in_the_middle() {
        let mut text = MenuText::load();
        let Some(faces) = text.faces.clone() else {
            eprintln!("SKIP: no TrueType face is installed");
            return;
        };
        let mut mc = uniform_font();
        for weight in [Weight::Regular, Weight::Semibold, Weight::Bold] {
            let font = &faces.fonts[weight.index()];
            for size in [10.5, 11.0, 11.5, 12.0, 12.5, 13.0, 18.0, 25.0] {
                let style = TextStyle::new(size).weight(weight);
                let middle = word_middle(font, size * faces.size_factor * 100.0) / 100.0;
                for step in 0..10 {
                    // A button 30 pixels high, at every tenth of a pixel.
                    let y = 40.0 + step as f32 * 0.1;
                    let (_, line) = text.metrics(style);
                    let top = y + (30.0 - line) * 0.5;
                    let mut list = DrawList::new();
                    let mut painter = Painter::new(&mut list);
                    text.draw(&mut painter, &mut mc, "H", 0.0, top, style, [1.0; 4]);
                    let feet = list
                        .vertices()
                        .iter()
                        .map(|v| v.pos[1])
                        .fold(f32::MIN, f32::max);
                    let off = feet - middle - (y + 15.0);
                    // Letters stand on whole pixels, so half a pixel is as close as they come.
                    assert!(off.abs() <= 0.52, "{weight:?} {size} at {y}: {off}");
                }
            }
        }
    }

    #[test]
    fn a_kept_line_belongs_to_its_text_and_style() {
        let mut text = MenuText::load();
        if !text.is_segoe() {
            eprintln!("SKIP: Segoe UI is not installed");
            return;
        }
        let mc = uniform_font();
        let style = TextStyle::new(14.0);
        let styles = [
            style,
            TextStyle::new(15.0),
            style.weight(Weight::Bold),
            style.caps(0.0),
            style.caps(0.1),
        ];
        let widths = |text: &MenuText| styles.map(|style| text.measure("Glass pane", style, &mc));
        let first = widths(&text);
        for (i, a) in first.iter().enumerate() {
            assert!(first[..i].iter().all(|b| a != b), "{first:?}");
        }
        assert_eq!(widths(&text), first, "the kept ones");
        assert_ne!(text.measure("Glass panel", style, &mc), first[0]);
        // Many other lines later it is laid out anew, to the same width.
        for i in 0..KEPT_LINES {
            assert!(text.measure(&format!("{i}"), style, &mc) > 0.0);
        }
        assert!(text.lines.get_mut().len() <= KEPT_LINES);
        assert_eq!(widths(&text), first);
    }

    #[test]
    fn small_text_is_spaced_to_a_quarter_pixel_and_stays_sharp() {
        let mut text = MenuText::load();
        if !text.is_segoe() {
            eprintln!("SKIP: Segoe UI is not installed");
            return;
        }
        let mut mc = uniform_font();
        let mut shifts = |text: &mut MenuText, size: f32| {
            let mut list = DrawList::new();
            let mut painter = Painter::new(&mut list);
            text.glyphs.clear();
            let style = TextStyle::new(size);
            text.draw(
                &mut painter,
                &mut mc,
                "nnnnnnnn",
                10.3,
                0.0,
                style,
                [1.0; 4],
            );
            // The shift is in the glyph's picture: the quads lie on whole pixels, so nothing blurs.
            assert!(list.vertices().iter().all(|v| v.pos[0].fract() == 0.0));
            let mut shifts: Vec<u8> = text.glyphs.keys().map(|key| key.shift).collect();
            shifts.sort_unstable();
            shifts
        };
        let small = shifts(&mut text, 13.0);
        assert!(small.len() > 1 && small.iter().all(|&s| s < 4), "{small:?}");
        assert_eq!(shifts(&mut text, 40.0), [0], "large text has one shape");
    }
}
