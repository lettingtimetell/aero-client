//! The draw list rebuilt for a fractional scale: what is drawn how, all on the CPU.

use std::ops::Range;

use crate::font::FontTexture;
use crate::widget::draw::{
    DrawBatch, DrawList, UiBlend, UiCull, UiDepth, UiTexture, UiVertex, SOLID_UV_THRESHOLD,
};

/// What the builder needs to know about a batch's texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextureFacts {
    /// Width and height in texels.
    pub size: (u32, u32),
    /// Its metadata asks for linear filtering (`blur`): the sampler does it, as at any scale.
    pub smooth: bool,
}

/// One quad as the GPU gets it, in 13 words: the edges in screen pixels (left, top, right,
/// bottom), the texture coordinates there, the corners' colours (RGBA8: top-left, bottom-left,
/// top-right, bottom-right; a glyph's colour and its shadow's) and the flags.
pub(super) type Quad = [u32; QUAD_WORDS];
const QUAD_WORDS: usize = 13;
pub(super) const QUAD_BYTES: usize = QUAD_WORDS * 4;
const FLAGS: usize = 12;

/// [`Quad`]'s flags, mirrored by the shader.
mod flag {
    /// `<< edge`: the pixel under that edge counts as covered in full (the quad is extended under
    /// the one drawn after it).
    pub const EXTEND: u32 = 1;
    /// `<< edge`: the pixel under that edge is completed to the alpha of a full one (the quad
    /// drawn before it covers the rest).
    pub const COMPLETE: u32 = 1 << 4;
    /// No texture: every texel is white.
    pub const SOLID: u32 = 1 << 8;
    /// Sample with the texture's own (linear) sampler.
    pub const SMOOTH: u32 = 1 << 9;
    /// The edges go to whole pixels (blends that cannot take a partial coverage).
    pub const HARD: u32 = 1 << 10;
    /// Vanilla's alpha test (`alphaFunc(GL_GREATER, 0.1F)`), texel by texel.
    pub const TESTED: u32 = 1 << 11;
    /// The corners' colours differ.
    pub const GRADIENT: u32 = 1 << 12;
    /// Bits 16 to 23: a bold glyph's second copy, this many texels to the right.
    pub const BOLD_SHIFT: u32 = 16;
    /// Bits 24 to 31: a glyph's shadow, this many texels to the right and down.
    pub const SHADOW_SHIFT: u32 = 24;
}

/// The edges, as [`flag::EXTEND`] and [`flag::COMPLETE`] count them.
const LEFT: u32 = 0;
const TOP: u32 = 1;
const RIGHT: u32 = 2;
const BOTTOM: u32 = 3;

/// How many earlier quads are searched for a shared edge. Enough for a row of map tiles with the
/// row above it, a tooltip's nine pieces and a list row's plates.
const WINDOW: usize = 16;

/// How many glyphs of the pass before are looked at for the one a glyph is the foreground of.
const SHADOW_LOOK_AHEAD: usize = 4;

/// A shadow is this many font pixels away at most: one GUI pixel, which is two of a unicode page's
/// half-size ones.
const MOST_SHADOW_STEPS: u8 = 2;

/// A quad drawn a moment ago, for the shared-edge search.
#[derive(Debug, Clone, Copy, Default)]
struct Recent {
    rect: [f32; 4],
    index: usize,
    batch: usize,
    alpha: f32,
    solid: bool,
}

/// A glyph of the line of text being drawn, or of the one before it.
#[derive(Debug, Clone, Copy)]
struct Glyph {
    /// Its quad.
    quad: usize,
    batch: usize,
    /// Its cell in the sheet, in font pixels: where it starts across and down, and its size.
    cell: [u8; 4],
    /// The cell's top-left corner on the screen.
    corner: [f32; 2],
    /// Screen pixels per font pixel (one 128th or 256th of the sheet), across and down.
    unit: [f32; 2],
    color: u32,
    /// The colour of the shadow drawn before it, and how many font pixels right and down of it
    /// that lies (0: there is none).
    shadow: u32,
    steps: u8,
    /// Its bold copy was drawn too.
    bold: bool,
}

/// Where a triangle looks its texels up; only an item's and a foil's do.
#[derive(Debug, Clone, Copy, Default)]
struct Lookup {
    /// The texture rectangle of the model's triangle.
    rect: [f32; 4],
    /// A foil's: that of the model's other layer in the same place (a potion's glass and its
    /// liquid), or the same again.
    other: [f32; 4],
    /// A foil's: the model's texture coordinates at the corners.
    base: [[f32; 2]; 3],
}

/// How a run of the built list is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RunKind {
    /// Instances of [`Quad`].
    Quads,
    /// Triangles, with the batch's ordinary pipeline.
    Triangles,
    /// Triangles of an item model, with the averaging texel lookup.
    Items,
    /// Triangles of the enchantment foil over an item model of the batch `base`.
    Foil {
        /// The model's batch.
        base: usize,
    },
}

/// A contiguous run of one kind within one batch of the source list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Run {
    pub batch: usize,
    pub kind: RunKind,
    /// Instances, or vertices of the triangle buffers.
    pub range: Range<u32>,
    /// The source list's vertices it came from.
    pub source: Range<usize>,
}

/// A draw list rebuilt for a fractional scale. The allocations are reused from frame to frame.
#[derive(Debug, Default)]
pub(super) struct FractionalList {
    pub quads: Vec<Quad>,
    pub vertices: Vec<UiVertex>,
    pub depths: Vec<f32>,
    /// The texture rectangle of each vertex's triangle (item and foil runs read it).
    pub rects: Vec<[f32; 4]>,
    /// The texture rectangle of the model's other layer under each vertex of a foil.
    pub others: Vec<[f32; 4]>,
    /// The texture coordinate of the model under each vertex of a foil.
    pub base_uvs: Vec<[f32; 2]>,
    pub runs: Vec<Run>,
    recent: [Recent; WINDOW],
    /// The edges of `recent`, left, top, right and bottom, as the search reads them.
    recent_edges: [[f32; WINDOW]; 4],
    recent_next: usize,
    /// The glyphs of the line of text drawn last and of the one before it, and the next of the
    /// latter that a glyph of the former can be the foreground of.
    line: Vec<Glyph>,
    line_before: Vec<Glyph>,
    next_under: usize,
    /// Every item triangle so far: its first vertex and its batch; and the one after the last that
    /// a foil triangle was found to lie on.
    items: Vec<(usize, usize)>,
    next_item: usize,
    /// The last colour packed.
    color: ([f32; 4], u32),
}

/// The font pixels a font sheet's width divides into: what glyph coordinates are whole multiples
/// of. `None` for anything that is not a font sheet.
fn font_units(texture: &UiTexture) -> Option<f32> {
    match texture {
        UiTexture::Font(FontTexture::Ascii | FontTexture::StandardGalactic) => Some(128.0),
        UiTexture::Font(FontTexture::UnicodePage(_) | FontTexture::DefaultUnicodePage(_)) => {
            Some(256.0)
        }
        UiTexture::Solid | UiTexture::Resource(_) => None,
    }
}

/// Whether six vertices are the two triangles of one axis-aligned quad, as `DrawList` emits them:
/// top-left, bottom-left, top-right, bottom-left, bottom-right, top-right.
fn is_axis_aligned_quad(v: &[UiVertex]) -> bool {
    let (a, b, c, d) = (&v[0], &v[1], &v[2], &v[4]);
    let same = |x: &UiVertex, y: &UiVertex| {
        bits(x.pos) == bits(y.pos) && bits(x.uv) == bits(y.uv) && bits(x.color) == bits(y.color)
    };
    a.pos[0] == b.pos[0]
        && c.pos[0] == d.pos[0]
        && a.pos[1] == c.pos[1]
        && b.pos[1] == d.pos[1]
        && a.uv[0] == b.uv[0]
        && c.uv[0] == d.uv[0]
        && a.uv[1] == c.uv[1]
        && b.uv[1] == d.uv[1]
        && same(&v[3], b)
        && same(&v[5], c)
}

/// Compared bit by bit, several numbers are one comparison.
fn bits<const N: usize>(values: [f32; N]) -> [u32; N] {
    values.map(f32::to_bits)
}

/// RGBA8, as the shader's `unpack4x8unorm` reads it.
fn pack(color: [f32; 4]) -> u32 {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    byte(color[0]) | (byte(color[1]) << 8) | (byte(color[2]) << 16) | (byte(color[3]) << 24)
}

/// `v` rounded to the nearest whole number, a half to the even one, without the library call
/// rounding takes on a baseline x86-64 processor (the builder rounds several times per quad):
/// adding 1.5 * 2^23 leaves no bit for a fraction. Good for anything below 2^22.
fn nearest(v: f32) -> f32 {
    const WHOLE: f32 = 12_582_912.0;
    (v + WHOLE) - WHOLE
}

/// `v` rounded to the nearest whole number, a half up.
fn round(v: f32) -> f32 {
    let up = nearest(v + 0.5);
    if up > v + 0.5 {
        up - 1.0
    } else {
        up
    }
}

/// `scale` applied to a GUI coordinate, in screen pixels (through `f64`, so a product that is a
/// whole number of pixels is exactly one).
fn to_pixels(gui: f32, scale: f64) -> f32 {
    (f64::from(gui) * scale) as f32
}

/// Whether a coordinate lies on a whole pixel (no pixel is partly covered by an edge there).
fn on_pixel(v: f32) -> bool {
    (v - nearest(v)).abs() < 1.0e-3
}

/// The whole number of pixels each of `texels` texels spans in `pixels`, if it is one.
fn whole_texels(pixels: f32, texels: f32) -> Option<f32> {
    let whole = nearest(pixels / texels);
    (whole >= 1.0 && (pixels - whole * texels).abs() < 0.05).then_some(whole)
}

/// Where a textured quad shows every texel as the same whole number of pixels anyway (a HUD
/// element at 0.75 on a 4/3 scale, pictures drawn in the screen's own pixels), put its corner on a
/// whole pixel: the texels are then crisp instead of evenly soft. It moves by half a pixel at most.
fn snap_whole_texels(rect: &mut [f32; 4], uv: &[f32; 4], size: [f32; 2]) {
    let texels = [
        (uv[2] - uv[0]).abs() * size[0],
        (uv[3] - uv[1]).abs() * size[1],
    ];
    if let Some(across) = whole_texels(rect[2] - rect[0], texels[0]) {
        if let Some(down) = whole_texels(rect[3] - rect[1], texels[1]) {
            let (x, y) = (round(rect[0]), round(rect[1]));
            *rect = [x, y, x + across * texels[0], y + down * texels[1]];
        }
    }
}

/// What is the same for every quad of one overlay batch.
#[derive(Debug, Clone, Copy)]
struct Surface {
    batch: usize,
    /// The texture's size in texels.
    size: [f32; 2],
    /// The whole batch is untextured.
    solid: bool,
    smooth: bool,
    /// The font pixels of a font sheet's width (a power of two); 0 for any other texture. And
    /// what to multiply by to divide by it.
    units: f32,
    per_unit: f32,
    /// Texels per font pixel, and what to multiply by to divide by it; 0 if it is not whole.
    texels: u32,
    per_texel: f32,
    /// A mirrored quad is culled.
    culls: bool,
    /// The edges of every quad, of every untextured quad, go to whole pixels.
    hard: bool,
    hard_solid: bool,
    /// [`flag::TESTED`], or nothing.
    flags: u32,
    scale: f64,
}

impl Surface {
    fn of(batch: &DrawBatch, index: usize, texture: TextureFacts, scale: f64) -> Self {
        let units = font_units(&batch.texture).unwrap_or(0.0);
        let mut texels = 0;
        if units > 0.0 {
            let each = texture.size.0 / units as u32;
            // A sheet that is not a whole number of texels per font pixel keeps its glyphs apart.
            if each <= 64 && each * units as u32 == texture.size.0 {
                texels = each;
            }
        }
        Self {
            batch: index,
            size: [texture.size.0 as f32, texture.size.1 as f32],
            solid: batch.texture == UiTexture::Solid,
            smooth: texture.smooth,
            units,
            per_unit: if units > 0.0 { 1.0 / units } else { 0.0 },
            texels,
            per_texel: if texels > 0 { 1.0 / texels as f32 } else { 0.0 },
            culls: batch.cull == UiCull::Back,
            hard: matches!(batch.blend, UiBlend::Xor | UiBlend::XorComplement),
            // Two inverted parts of one pixel do not add up to one inverted pixel. (Below one
            // pixel per GUI pixel a thin bar would have no whole pixel: it keeps its share.)
            hard_solid: batch.blend == UiBlend::Invert && scale >= 1.0,
            flags: if batch.alpha_test { flag::TESTED } else { 0 },
            scale,
        }
    }
}

/// [`Quad`]'s words.
fn words(rect: [f32; 4], uv: [f32; 4], colors: [u32; 4], flags: u32) -> Quad {
    [
        rect[0].to_bits(),
        rect[1].to_bits(),
        rect[2].to_bits(),
        rect[3].to_bits(),
        uv[0].to_bits(),
        uv[1].to_bits(),
        uv[2].to_bits(),
        uv[3].to_bits(),
        colors[0],
        colors[1],
        colors[2],
        colors[3],
        flags,
    ]
}

impl Glyph {
    /// Its quad: the cell, grown to the right by the bold copy and to the right and down by the
    /// shadow.
    fn words(&self, surface: &Surface) -> Quad {
        let [left, top, across, down] = self.cell;
        let (bold, steps) = (u32::from(self.bold), u32::from(self.steps));
        let across = (u32::from(across) + bold + steps) as f32;
        let down = (u32::from(down) + steps) as f32;
        let (left, top) = (f32::from(left), f32::from(top));
        let rect = [
            self.corner[0],
            self.corner[1],
            self.corner[0] + across * self.unit[0],
            self.corner[1] + down * self.unit[1],
        ];
        let uv = [left, top, left + across, top + down].map(|v| v * surface.per_unit);
        let flags = surface.flags
            | (bold * surface.texels) << flag::BOLD_SHIFT
            | (steps * surface.texels) << flag::SHADOW_SHIFT;
        words(rect, uv, [self.color, self.shadow, 0, 0], flags)
    }

    /// Whether `self` is the bold copy of `first`: the same glyph in the same colour, one font
    /// pixel to the right.
    fn is_bold_copy_of(&self, first: &Glyph) -> bool {
        first.cell == self.cell
            && first.color == self.color
            && !first.bold
            && first.batch == self.batch
            && first.corner[1] == self.corner[1]
            && (self.corner[0] - first.corner[0] - self.unit[0]).abs() <= 0.02 * self.unit[0]
    }

    /// How many font pixels right and down of `self` the same glyph was drawn with the same
    /// opacity as `under`, its shadow; 0 if it was not.
    fn shadow_steps(&self, under: &Glyph) -> u8 {
        if under.cell != self.cell
            || under.color >> 24 != self.color >> 24
            || under.batch != self.batch
            || under.steps != 0
        {
            return 0;
        }
        let right = under.corner[0] - self.corner[0];
        let down = under.corner[1] - self.corner[1];
        (1..=MOST_SHADOW_STEPS)
            .find(|&steps| {
                let off = |axis: usize, distance: f32| {
                    (distance - f32::from(steps) * self.unit[axis]).abs() <= 0.02 * self.unit[axis]
                };
                off(0, right) && off(1, down)
            })
            .unwrap_or(0)
    }
}

impl FractionalList {
    /// Rebuild from `list` at `scale` screen pixels per GUI pixel. No run crosses source vertex
    /// `split`. `facts` describes a batch's texture.
    pub fn build(
        &mut self,
        list: &DrawList,
        scale: f64,
        split: Option<usize>,
        facts: impl Fn(&UiTexture) -> TextureFacts,
    ) {
        self.quads.clear();
        self.vertices.clear();
        self.depths.clear();
        self.rects.clear();
        self.others.clear();
        self.base_uvs.clear();
        self.runs.clear();
        self.items.clear();
        self.next_item = 0;
        // Equal to no edge.
        self.recent_edges = [[f32::NAN; WINDOW]; 4];
        self.recent_next = 0;
        self.forget_text();
        let vertices = list.vertices();
        for (index, batch) in list.batches().iter().enumerate() {
            let range = batch.range.start..batch.range.end.min(vertices.len());
            if batch.depth != UiDepth::Overlay || batch.blend == UiBlend::Glint {
                for at in range.step_by(3) {
                    self.model_triangle(list, batch, index, at, split);
                }
                continue;
            }
            let surface = Surface::of(batch, index, facts(&batch.texture), scale);
            self.overlay(list, &surface, range, split);
        }
    }

    /// The source vertices `range` of an overlay batch.
    fn overlay(
        &mut self,
        list: &DrawList,
        surface: &Surface,
        range: Range<usize>,
        split: Option<usize>,
    ) {
        let vertices = list.vertices();
        let mut at = range.start;
        while at + 3 <= range.end {
            if split == Some(at) {
                self.forget_text();
            }
            let end = match split {
                Some(split) if at < split && split < range.end => split,
                _ => range.end,
            };
            let (first, source) = (self.quads.len() as u32, at);
            while at + 6 <= end && is_axis_aligned_quad(&vertices[at..at + 6]) {
                self.quad(&vertices[at..at + 6], surface);
                at += 6;
            }
            if at > source {
                let instances = first..self.quads.len() as u32;
                self.extend_run(surface.batch, RunKind::Quads, instances, source..at, split);
            }
            if at + 3 <= end {
                let kind = RunKind::Triangles;
                self.triangle(list, surface.batch, kind, at, Lookup::default(), split);
                at += 3;
            }
        }
    }

    fn forget_text(&mut self) {
        self.line.clear();
        self.line_before.clear();
        self.next_under = 0;
    }

    /// Account new instances or vertices to the last run, or start one.
    fn extend_run(
        &mut self,
        batch: usize,
        kind: RunKind,
        range: Range<u32>,
        source: Range<usize>,
        split: Option<usize>,
    ) {
        match self.runs.last_mut() {
            Some(run)
                if run.batch == batch
                    && run.kind == kind
                    && split != Some(source.start)
                    && run.range.end == range.start =>
            {
                run.range.end = range.end;
                run.source.end = source.end;
            }
            _ => self.runs.push(Run {
                batch,
                kind,
                range,
                source,
            }),
        }
    }

    /// Copy the triangle at source vertex `at`.
    fn triangle(
        &mut self,
        list: &DrawList,
        batch: usize,
        kind: RunKind,
        at: usize,
        lookup: Lookup,
        split: Option<usize>,
    ) {
        let Some(v) = list.vertices().get(at..at + 3) else {
            return;
        };
        let first = self.vertices.len() as u32;
        self.vertices.extend_from_slice(v);
        self.depths.extend_from_slice(&list.depths()[at..at + 3]);
        self.rects.extend_from_slice(&[lookup.rect; 3]);
        self.others.extend_from_slice(&[lookup.other; 3]);
        self.base_uvs.extend_from_slice(&lookup.base);
        self.extend_run(batch, kind, first..first + 3, at..at + 3, split);
    }

    /// The triangle at source vertex `at` of an item, preview or foil batch.
    fn model_triangle(
        &mut self,
        list: &DrawList,
        batch: &DrawBatch,
        batch_index: usize,
        at: usize,
        split: Option<usize>,
    ) {
        let Some(v) = list.vertices().get(at..at + 3) else {
            return;
        };
        let (kind, lookup) = match (batch.blend, batch.depth) {
            (UiBlend::Alpha, UiDepth::Item) => {
                let mut rect = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
                for vertex in v {
                    rect[0] = rect[0].min(vertex.uv[0]);
                    rect[1] = rect[1].min(vertex.uv[1]);
                    rect[2] = rect[2].max(vertex.uv[0]);
                    rect[3] = rect[3].max(vertex.uv[1]);
                }
                self.items.push((self.vertices.len(), batch_index));
                let lookup = Lookup {
                    rect,
                    ..Lookup::default()
                };
                (RunKind::Items, lookup)
            }
            (UiBlend::Glint, UiDepth::Equal) => self
                .model_under(v, &list.depths()[at..])
                .unwrap_or((RunKind::Triangles, Lookup::default())),
            _ => (RunKind::Triangles, Lookup::default()),
        };
        self.triangle(list, batch_index, kind, at, lookup, split);
    }

    /// What a foil triangle replays: the item triangle with the same corners at the same depths.
    /// A foil replays the model's triangles in order, so the next one is almost always it.
    fn model_under(&mut self, v: &[UiVertex], depths: &[f32]) -> Option<(RunKind, Lookup)> {
        let lies_on = |item: usize| {
            let (first, _) = self.items[item];
            (0..3).all(|i| {
                self.vertices[first + i].pos == v[i].pos && self.depths[first + i] == depths[i]
            })
        };
        let count = self.items.len();
        let at = (0..count)
            .map(|step| (self.next_item + step) % count)
            .find(|&item| lies_on(item))?;
        let (first, base) = self.items[at];
        // A model of two layers has both in one place, drawn one after the other (with the rims of
        // the first between them): it is searched for as long as the triangles are within this
        // one's bounds, which are the whole icon's.
        let bounds = |axis: usize| {
            let at = v[..3].iter().map(|vertex| vertex.pos[axis]);
            at.fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(p), hi.max(p)))
        };
        let (across, down) = (bounds(0), bounds(1));
        let within = |p: f32, (lo, hi): (f32, f32)| p >= lo - 0.01 && p <= hi + 0.01;
        let beside = |item: &usize| {
            let (first, batch) = self.items[*item];
            let triangle = &self.vertices[first..first + 3];
            batch == base
                && triangle
                    .iter()
                    .all(|vertex| within(vertex.pos[0], across) && within(vertex.pos[1], down))
        };
        let other = (at + 1..count)
            .take_while(beside)
            .chain((0..at).rev().take_while(beside))
            .find(|&item| lies_on(item))
            .map_or(first, |item| self.items[item].0);
        let lookup = Lookup {
            rect: self.rects[first],
            other: self.rects[other],
            base: [0, 1, 2].map(|i| self.vertices[first + i].uv),
        };
        self.next_item = (at + 1) % count;
        Some((RunKind::Foil { base }, lookup))
    }

    /// [`pack`], remembering the last colour: a string's glyphs all have one.
    fn packed(&mut self, color: [f32; 4]) -> u32 {
        if bits(self.color.0) != bits(color) {
            self.color = (color, pack(color));
        }
        self.color.1
    }

    /// One axis-aligned overlay quad.
    fn quad(&mut self, v: &[UiVertex], surface: &Surface) {
        let (a, d) = (&v[0], &v[4]);
        let solid = surface.solid || a.uv[0] < SOLID_UV_THRESHOLD;
        let color = bits(a.color);
        let flat = bits(v[1].color) == color && bits(v[2].color) == color && bits(d.color) == color;
        if surface.units > 0.0 && !solid && flat && self.glyph(a, d, surface) {
            return;
        }
        let mut corners = [a.color, v[1].color, v[2].color, d.color];
        let (mut x, mut y) = ([a.pos[0], d.pos[0]], [a.pos[1], d.pos[1]]);
        let mut uv = [a.uv[0], a.uv[1], d.uv[0], d.uv[1]];
        // A mirrored quad shows its back: culled where the batch culls, drawn unmirrored where not.
        if (x[1] < x[0]) != (y[1] < y[0]) && surface.culls {
            return;
        }
        if x[1] < x[0] {
            x.swap(0, 1);
            uv.swap(0, 2);
            corners.swap(0, 2);
            corners.swap(1, 3);
        }
        if y[1] < y[0] {
            y.swap(0, 1);
            uv.swap(1, 3);
            corners.swap(0, 1);
            corners.swap(2, 3);
        }
        // Nothing to draw (or not a number).
        if !(x[0] < x[1] && y[0] < y[1]) {
            return;
        }
        let mut rect = [x[0], y[0], x[1], y[1]].map(|gui| to_pixels(gui, surface.scale));
        let mut flags = surface.flags;
        if solid {
            flags |= flag::SOLID;
        } else if surface.smooth {
            flags |= flag::SMOOTH;
        } else {
            snap_whole_texels(&mut rect, &uv, surface.size);
        }
        let hard = surface.hard || (surface.hard_solid && solid);
        if hard {
            flags |= flag::HARD;
        }
        let color = if flat {
            [self.packed(a.color); 4]
        } else {
            flags |= flag::GRADIENT;
            corners.map(pack)
        };
        let index = self.quads.len();
        self.quads.push(words(rect, uv, color, flags));
        if !hard && (solid || surface.units == 0.0) {
            let alpha = corners.iter().fold(1.0f32, |least, c| least.min(c[3]));
            self.share_edges(Recent {
                rect,
                index,
                batch: surface.batch,
                alpha,
                solid,
            });
        }
    }

    /// One glyph, from its quad's top-left and bottom-right corner: a quad of its own, or part of
    /// the one it is the bold copy or the foreground of. `false` if the quad does not show a whole
    /// cell of the sheet (a glyph cut by its caller, or mirrored).
    ///
    /// Vanilla trims a hundredth of a font pixel off a glyph's right and bottom, in position and
    /// texture (and this client insets the texture's left and top by as much), so that nearest
    /// sampling never touches the next cell; here the texel lookup cannot, and the exact cell is
    /// wanted.
    fn glyph(&mut self, a: &UiVertex, d: &UiVertex, surface: &Surface) -> bool {
        let edges = [a.uv[0], a.uv[1], d.uv[0], d.uv[1]].map(|v| v * surface.units);
        let cell = edges.map(nearest);
        let off = |i: usize| (edges[i] - cell[i]).abs() > 0.05;
        let size = [cell[2] - cell[0], cell[3] - cell[1]];
        if off(0)
            || off(1)
            || off(2)
            || off(3)
            || !(0.0..256.0).contains(&cell[0])
            || !(0.0..256.0).contains(&cell[1])
            || !(1.0..256.0).contains(&size[0])
            || !(1.0..256.0).contains(&size[1])
            || d.pos[0] <= a.pos[0]
            || d.pos[1] <= a.pos[1]
        {
            return false;
        }
        // The position spans what the texture does from the cell's first texel to the trimmed last.
        let scale = surface.scale as f32;
        let mut unit = [
            (d.pos[0] - a.pos[0]) * scale / (edges[2] - cell[0]),
            (d.pos[1] - a.pos[1]) * scale / (edges[3] - cell[1]),
        ];
        let mut corner = a.pos.map(|gui| to_pixels(gui, surface.scale));
        if surface.texels > 0 {
            // Screen pixels per texel: a whole number, of at least one, makes crisp text.
            let texels = surface.texels as f32;
            let each = unit.map(|unit| unit * surface.per_texel);
            let near = each.map(nearest);
            if near[0] >= 1.0
                && near[1] >= 1.0
                && (each[0] - near[0]).abs() * size[0] * texels < 0.05
                && (each[1] - near[1]).abs() * size[1] * texels < 0.05
            {
                corner = corner.map(round);
                unit = near.map(|near| near * texels);
            }
        }
        let mut glyph = Glyph {
            quad: self.quads.len(),
            batch: surface.batch,
            cell: [cell[0], cell[1], size[0], size[1]].map(|v| v as u8),
            corner,
            unit,
            color: self.packed(a.color),
            shadow: 0,
            steps: 0,
            bold: false,
        };
        if surface.texels > 0 {
            if let Some(last) = self.line.last_mut() {
                if glyph.is_bold_copy_of(last) && last.quad + 1 == glyph.quad {
                    last.bold = true;
                    self.quads[last.quad] = last.words(surface);
                    return true;
                }
                // A line is drawn on one height: the shadow's, then the text's.
                if last.corner[1] != glyph.corner[1] {
                    std::mem::swap(&mut self.line, &mut self.line_before);
                    self.line.clear();
                    self.next_under = 0;
                }
            }
            for skip in 0..SHADOW_LOOK_AHEAD {
                let Some(under) = self.line_before.get(self.next_under + skip) else {
                    break;
                };
                glyph.steps = glyph.shadow_steps(under);
                if glyph.steps > 0 {
                    glyph.shadow = under.color;
                    self.quads[under.quad] = [0; QUAD_WORDS];
                    self.next_under += skip + 1;
                    break;
                }
            }
            self.line.push(glyph);
        }
        self.quads.push(glyph.words(surface));
        true
    }

    /// Look for edges the new quad shares with the last few, and flag whichever of the two has to
    /// give (see the module's documentation).
    fn share_edges(&mut self, new: Recent) {
        let [lefts, tops, rights, bottoms] = &self.recent_edges;
        let mut touching = (0..WINDOW).fold(0u32, |touching, i| {
            let touches = (new.rect[0] == rights[i])
                | (new.rect[2] == lefts[i])
                | (new.rect[1] == bottoms[i])
                | (new.rect[3] == tops[i]);
            touching | u32::from(touches) << i
        });
        while touching != 0 {
            let old = self.recent[touching.trailing_zeros() as usize];
            touching &= touching - 1;
            // The edge of the new quad, and the one of the old it lies on.
            let (edge, other) = if new.rect[0] == old.rect[2] {
                (LEFT, RIGHT)
            } else if new.rect[2] == old.rect[0] {
                (RIGHT, LEFT)
            } else if new.rect[1] == old.rect[3] {
                (TOP, BOTTOM)
            } else if new.rect[3] == old.rect[1] {
                (BOTTOM, TOP)
            } else {
                continue;
            };
            // The axis along the shared edge: do the two lie beside each other at all?
            let along = if edge % 2 == 0 { 1 } else { 0 };
            let (n, o) = (
                (new.rect[along], new.rect[along + 2]),
                (old.rect[along], old.rect[along + 2]),
            );
            if n.1 <= o.0 || o.1 <= n.0 || on_pixel(new.rect[edge as usize]) {
                continue;
            }
            // One surface: plates of one alpha, or parts of one texture.
            let alike = new.solid == old.solid
                && (new.solid || new.batch == old.batch)
                && (new.alpha - old.alpha).abs() < 0.01;
            let opaque =
                new.alpha > 0.995 && old.alpha > 0.995 && (new.solid || old.solid || alike);
            if opaque && n.0 <= o.0 && n.1 >= o.1 {
                self.quads[old.index][FLAGS] |= flag::EXTEND << other;
            } else if alike || opaque {
                self.quads[new.index][FLAGS] |= flag::COMPLETE << edge;
            }
        }
        self.recent[self.recent_next] = new;
        for (edges, edge) in self.recent_edges.iter_mut().zip(new.rect) {
            edges[self.recent_next] = edge;
        }
        self.recent_next = (self.recent_next + 1) % WINDOW;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font::{GlyphQuad, SolidRect, TextSink};
    use crate::widget::test_support::uniform_font;
    use crate::widget::{Rect, Transform};

    const SHEET: TextureFacts = TextureFacts {
        size: (256, 256),
        smooth: false,
    };

    fn facts(texture: &UiTexture) -> TextureFacts {
        match texture {
            UiTexture::Solid => TextureFacts {
                size: (1, 1),
                smooth: false,
            },
            UiTexture::Font(_) => TextureFacts {
                size: (128, 128),
                smooth: false,
            },
            UiTexture::Resource(_) => SHEET,
        }
    }

    fn built(list: &DrawList, scale: f64) -> FractionalList {
        let mut out = FractionalList::default();
        out.build(list, scale, None, facts);
        out
    }

    fn rect_of(quad: &Quad) -> [f32; 4] {
        [0, 1, 2, 3].map(|i| f32::from_bits(quad[i]))
    }

    fn uv_of(quad: &Quad) -> [f32; 4] {
        [4, 5, 6, 7].map(|i| f32::from_bits(quad[i]))
    }

    /// Plates and sprites become one instance each, in screen pixels, in drawing order.
    #[test]
    fn a_quad_is_one_instance_in_screen_pixels() {
        let icons = UiTexture::icons();
        let mut d = DrawList::new();
        d.rect(3, 6, 9, 12, 0x8012_3456);
        d.blit(icons, 10, 20, 52, 0, 9, 9);
        let out = built(&d, 8.0 / 3.0);
        assert_eq!(out.quads.len(), 2);
        assert!(out.vertices.is_empty());
        assert_eq!(rect_of(&out.quads[0]), [8.0, 16.0, 24.0, 32.0]);
        assert_eq!(out.quads[0][8], 0x8056_3412, "RGBA8, red lowest");
        assert_eq!(out.quads[0][FLAGS] & flag::SOLID, flag::SOLID);
        let (third, sprite) = (1.0f32 / 3.0, rect_of(&out.quads[1]));
        for (got, want) in sprite.iter().zip([
            26.0 + 2.0 * third,
            53.0 + third,
            50.0 + 2.0 * third,
            77.0 + third,
        ]) {
            assert!((got - want).abs() < 1e-4, "{sprite:?}");
        }
        assert_eq!(
            uv_of(&out.quads[1]),
            [52.0 / 256.0, 0.0, 61.0 / 256.0, 9.0 / 256.0]
        );
        assert_eq!(out.quads[1][FLAGS], 0);
        assert_eq!(out.runs.len(), 2);
        assert!(out.runs.iter().all(|run| run.kind == RunKind::Quads));
        assert_eq!(
            (out.runs[0].range.clone(), out.runs[1].range.clone()),
            (0..1, 1..2)
        );
        assert_eq!(
            (out.runs[0].source.clone(), out.runs[1].source.clone()),
            (0..6, 6..12)
        );
    }

    /// With plates merged into the neighbouring batch, as in the live frame, the plates are still
    /// known by their texture coordinate.
    #[test]
    fn a_merged_plate_is_still_a_plate() {
        let mut d = DrawList::new();
        d.enable_solid_merging();
        d.rect(0, 0, 9, 9, 0xFF00_0000);
        d.blit(UiTexture::icons(), 10, 20, 52, 0, 9, 9);
        d.rect(0, 10, 9, 19, 0xFF00_0000);
        assert_eq!(d.batches().len(), 1);
        let out = built(&d, 4.0 / 3.0);
        let solid: Vec<bool> = out
            .quads
            .iter()
            .map(|q| q[FLAGS] & flag::SOLID != 0)
            .collect();
        assert_eq!(solid, [true, false, true]);
        assert_eq!(out.runs.len(), 1);
    }

    #[test]
    fn a_mirrored_quad_is_culled_like_its_triangles_and_drawn_where_they_are_not() {
        let icons = UiTexture::icons();
        let mirrored = |d: &mut DrawList| {
            d.quad_rect(icons, (20.0, 0.0, 10.0, 9.0), (0.5, 0.0, 0.25, 0.125), !0);
        };
        let mut d = DrawList::new();
        mirrored(&mut d);
        assert!(built(&d, 1.5).quads.is_empty(), "its back is culled");
        let mut d = DrawList::new();
        d.with_render_state(UiDepth::Overlay, UiCull::None, mirrored);
        let out = built(&d, 1.5);
        assert_eq!(rect_of(&out.quads[0]), [15.0, 0.0, 30.0, 13.5]);
        assert_eq!(uv_of(&out.quads[0]), [0.25, 0.0, 0.5, 0.125]);
        // Turned about (mirrored both ways) it shows its front.
        let mut d = DrawList::new();
        d.quad_rect(icons, (20.0, 9.0, 10.0, 0.0), (0.5, 0.125, 0.25, 0.0), !0);
        assert_eq!(built(&d, 1.5).quads.len(), 1);
        // An empty quad, and one that is not a number, draw nothing.
        let mut d = DrawList::new();
        d.rect(5, 5, 5, 9, !0);
        d.quad_rect(icons, (f32::NAN, 0.0, 1.0, 1.0), (0.0, 0.0, 1.0, 1.0), !0);
        assert!(built(&d, 1.5).quads.is_empty());
    }

    /// A vertical gradient keeps its corners' colours; a flat colour is not one.
    #[test]
    fn gradients_keep_their_corners() {
        let mut d = DrawList::new();
        d.gradient_rect(0, 0, 9, 9, 0xFF11_2233, 0x8044_5566);
        let out = built(&d, 4.0 / 3.0);
        assert_eq!(
            out.quads[0][8..12],
            [0xFF33_2211, 0x8066_5544, 0xFF33_2211, 0x8066_5544]
        );
        assert_eq!(out.quads[0][FLAGS] & flag::GRADIENT, flag::GRADIENT);
    }

    /// Rotated text, sheared text and bare triangles go through as triangles, in order.
    #[test]
    fn what_is_not_an_axis_aligned_quad_stays_triangles() {
        let mut d = DrawList::new();
        d.rect(0, 0, 4, 4, !0);
        d.triangle(
            &UiTexture::Solid,
            [[0.0, 0.0], [0.0, 5.0], [5.0, 0.0]],
            [[0.0; 2]; 3],
            [[1.0; 4]; 3],
        );
        d.with_transform(Transform::rotate_degrees(-20.0), |d| {
            d.rect(0, 0, 4, 4, !0);
        });
        d.rect(0, 0, 4, 4, !0);
        let out = built(&d, 4.0 / 3.0);
        assert_eq!(out.quads.len(), 2);
        assert_eq!(out.vertices.len(), 9);
        assert_eq!(out.vertices[..9], d.vertices()[6..15]);
        let kinds: Vec<RunKind> = out.runs.iter().map(|run| run.kind).collect();
        assert_eq!(kinds, [RunKind::Quads, RunKind::Triangles, RunKind::Quads]);
        assert_eq!(out.runs[1].range, 0..9);
        assert_eq!(out.runs[1].source, 6..15);
    }

    /// A glyph's quad is its exact cell: the hundredths trimmed off its right and bottom (and off
    /// the texture's left and top) are put back.
    #[test]
    fn a_glyph_is_its_whole_cell() {
        let mut font = uniform_font();
        let mut d = DrawList::new();
        font.draw_string(&mut d, "A", 10.0, 20.0, 0x00FF_FFFF, false);
        let out = built(&d, 4.0 / 3.0);
        let cell = (f32::from(b'A' % 16), f32::from(b'A' / 16));
        let close =
            |got: [f32; 4], want: [f32; 4]| got.iter().zip(want).all(|(g, w)| (g - w).abs() < 2e-3);
        // 4 font pixels wide, 8 high.
        assert!(close(
            rect_of(&out.quads[0]),
            [40.0 / 3.0, 80.0 / 3.0, 56.0 / 3.0, 112.0 / 3.0]
        ));
        let uv = [
            cell.0 * 8.0 / 128.0,
            cell.1 * 8.0 / 128.0,
            (cell.0 * 8.0 + 4.0) / 128.0,
            (cell.1 * 8.0 + 8.0) / 128.0,
        ];
        assert_eq!(uv_of(&out.quads[0]), uv);
        assert_eq!(out.quads[0][FLAGS], 0);
    }

    /// A bold glyph's two copies are one instance, a font pixel wider.
    #[test]
    fn a_bold_glyph_is_one_instance() {
        let mut font = uniform_font();
        let mut d = DrawList::new();
        font.draw_string(&mut d, "\u{a7}lAB", 0.0, 0.0, 0x00FF_FFFF, false);
        assert_eq!(d.vertices().len(), 4 * 6, "two glyphs, drawn twice each");
        let out = built(&d, 4.0 / 3.0);
        assert_eq!(out.quads.len(), 2);
        for quad in &out.quads {
            let (rect, uv) = (rect_of(quad), uv_of(quad));
            assert!(
                (rect[2] - rect[0] - 5.0 * 4.0 / 3.0).abs() < 2e-3,
                "{rect:?}"
            );
            assert!(((uv[2] - uv[0]) * 128.0 - 5.0).abs() < 1e-4);
            assert_eq!(quad[FLAGS] >> flag::BOLD_SHIFT, 1);
        }
        // Plain text stays a quad a glyph, also where a letter repeats.
        let mut d = DrawList::new();
        font.draw_string(&mut d, "AA", 0.0, 0.0, 0x00FF_FFFF, false);
        assert_eq!(built(&d, 4.0 / 3.0).quads.len(), 2);
    }

    /// Text and its shadow are one instance a glyph, at the text's place, with both colours; the
    /// shadow's own quad draws nothing any more.
    #[test]
    fn a_glyph_and_its_shadow_are_one_instance() {
        let mut font = uniform_font();
        let mut d = DrawList::new();
        // (Vanilla's second pass starts in the style the first one ended in: plain, here.)
        let text = "\u{a7}lYo\u{a7}r Hi";
        font.draw_string_with_shadow(&mut d, text, 10.0, 20.0, 0x80FF_FFFF_u32 as i32);
        let out = built(&d, 4.0 / 3.0);
        let drawn: Vec<&Quad> = out
            .quads
            .iter()
            .filter(|quad| rect_of(quad) != [0.0; 4])
            .collect();
        assert_eq!(drawn.len(), 4, "Y, o, H, i");
        for (i, quad) in drawn.iter().enumerate() {
            let (rect, uv) = (rect_of(quad), uv_of(quad));
            let bold: u8 = if i < 2 { 1 } else { 0 };
            let wide = 5.0 + f32::from(bold);
            assert!(
                (rect[2] - rect[0] - wide * 4.0 / 3.0).abs() < 4e-3,
                "{rect:?}"
            );
            assert!(
                (rect[3] - rect[1] - 9.0 * 4.0 / 3.0).abs() < 4e-3,
                "{rect:?}"
            );
            assert!(((uv[3] - uv[1]) * 128.0 - 9.0).abs() < 1e-4);
            assert_eq!(quad[8], 0x80FF_FFFF);
            assert_eq!(quad[9], 0x803F_3F3F, "vanilla's quarter-bright shadow");
            let flags = quad[FLAGS];
            assert_eq!((flags >> flag::BOLD_SHIFT) & 255, u32::from(bold));
            assert_eq!(flags >> flag::SHADOW_SHIFT, 1);
        }
        // The first letter's cell starts where the text does.
        let first = rect_of(drawn[0]);
        assert!((first[0] - 40.0 / 3.0).abs() < 2e-3 && (first[1] - 80.0 / 3.0).abs() < 2e-3);
        // Two lines of the same text one line apart are no shadow of each other, nor is text that
        // stands a pixel to the side, or above.
        for (dx, dy) in [(0.0, 9.0), (1.0, 0.0), (0.0, 1.0), (-1.0, -1.0), (3.0, 3.0)] {
            let mut d = DrawList::new();
            font.draw_string(&mut d, "Hi", 10.0 + dx, 20.0 + dy, 0x0033_3333, false);
            font.draw_string(&mut d, "Hi", 10.0, 20.0, 0x00FF_FFFF, false);
            let out = built(&d, 4.0 / 3.0);
            assert_eq!(
                out.quads.iter().filter(|q| q[FLAGS] != 0).count(),
                0,
                "({dx}, {dy})"
            );
            assert_eq!(out.quads.len(), 4);
        }
    }

    /// Underline and strikethrough bars between the two passes do not keep a glyph from its
    /// shadow.
    #[test]
    fn bars_between_the_passes_do_not_matter() {
        let mut font = uniform_font();
        let mut d = DrawList::new();
        d.enable_solid_merging();
        font.draw_string_with_shadow(&mut d, "\u{a7}nA\u{a7}mB", 10.0, 20.0, 0x00FF_FFFF);
        let out = built(&d, 4.0 / 3.0);
        let shadowed = out
            .quads
            .iter()
            .filter(|q| q[FLAGS] >> flag::SHADOW_SHIFT != 0)
            .count();
        assert_eq!(shadowed, 2);
    }

    /// The flags of the two quads of `list`, at 4/3.
    fn edge_flags(d: &DrawList) -> (u32, u32) {
        let out = built(d, 4.0 / 3.0);
        assert_eq!(out.quads.len(), 2);
        let edges = |q: &Quad| q[FLAGS] & 0xFF;
        (edges(&out.quads[0]), edges(&out.quads[1]))
    }

    /// Translucent plates side by side: the later completes the shared pixel. Opaque ones: the
    /// earlier goes under the later. Only where the edge is between two pixels, and only where
    /// they touch.
    #[test]
    fn a_shared_edge_is_settled_between_the_two_quads() {
        let two = |a: (i32, i32, i32, i32), b: (i32, i32, i32, i32), color: u32| {
            let mut d = DrawList::new();
            d.rect(a.0, a.1, a.2, a.3, color);
            d.rect(b.0, b.1, b.2, b.3, color);
            edge_flags(&d)
        };
        let (faint, full) = (0x8000_0000, 0xFF12_3456);
        // Side by side, in each order; above each other, in each order. 10 is 13.33 pixels.
        let left = (0, 0, 10, 9);
        let right = (10, 0, 20, 9);
        assert_eq!(two(left, right, faint), (0, flag::COMPLETE << LEFT));
        assert_eq!(two(right, left, faint), (0, flag::COMPLETE << RIGHT));
        assert_eq!(two(left, right, full), (flag::EXTEND << RIGHT, 0));
        assert_eq!(two(right, left, full), (flag::EXTEND << LEFT, 0));
        let above = (0, 0, 9, 10);
        let below = (0, 10, 9, 20);
        assert_eq!(two(above, below, faint), (0, flag::COMPLETE << TOP));
        assert_eq!(two(below, above, full), (flag::EXTEND << TOP, 0));
        // On a whole pixel (12 is 16 pixels) there is nothing to settle.
        assert_eq!(two((0, 0, 12, 9), (12, 0, 20, 9), faint), (0, 0));
        // Corners that touch, or a gap: nothing shared.
        assert_eq!(two((0, 0, 10, 9), (10, 9, 20, 18), faint), (0, 0));
        assert_eq!(two((0, 0, 10, 9), (11, 0, 20, 9), faint), (0, 0));
        // An opaque later quad that covers only part of the earlier one's edge completes instead.
        assert_eq!(
            two((0, 0, 10, 20), (10, 3, 20, 9), full),
            (0, flag::COMPLETE << LEFT)
        );
        // Plates of different alpha are different surfaces.
        let mut d = DrawList::new();
        d.rect(0, 0, 10, 9, 0x4000_0000);
        d.rect(10, 0, 20, 9, 0xC000_0000);
        assert_eq!(edge_flags(&d), (0, 0));
    }

    /// The parts of a button, a tooltip and a nine-slice all find each other.
    #[test]
    fn composed_art_is_watertight() {
        let mut d = DrawList::new();
        d.blit_button(UiTexture::widgets(), Rect::new(1, 1, 151, 20), 1);
        let out = built(&d, 8.0 / 3.0);
        // 1 + 75 = 76 is 202.67 pixels.
        assert_eq!(out.quads[0][FLAGS] & 0xFF, flag::EXTEND << RIGHT);
        let mut d = DrawList::new();
        d.nine_slice(
            UiTexture::widgets(),
            Rect::new(1, 1, 50, 40),
            Rect::new(0, 0, 16, 16),
            crate::widget::Border::uniform(4),
            256.0,
            256.0,
        );
        let out = built(&d, 4.0 / 3.0);
        assert_eq!(out.quads.len(), 9);
        // Row by row: every piece but the last of its row and column gives at its right and
        // bottom (5 is 6.67, 47 is 62.67 and 37 is 49.33 pixels).
        for (i, quad) in out.quads.iter().enumerate() {
            let (row, column) = (i / 3, i % 3);
            let mut want = 0;
            if column < 2 {
                want |= flag::EXTEND << RIGHT;
            }
            if row < 2 {
                want |= flag::EXTEND << BOTTOM;
            }
            assert_eq!(quad[FLAGS] & 0xFF, want, "piece {row}, {column}");
        }
    }

    /// The text selection and the crosshair's inverted bars cannot take part of a pixel.
    #[test]
    fn blends_without_coverage_get_hard_edges() {
        let mut d = DrawList::new();
        d.rect_xor_blue(1, 1, 8, 8);
        d.rect_invert(1, 1, 8, 8);
        d.blit_invert(UiTexture::icons(), 1, 1, 0, 0, 16, 16);
        d.rect(1, 1, 8, 8, !0);
        let out = built(&d, 4.0 / 3.0);
        let hard: Vec<bool> = out
            .quads
            .iter()
            .map(|q| q[FLAGS] & flag::HARD != 0)
            .collect();
        assert_eq!(hard, [true, true, true, false, false]);
        // Below one pixel per GUI pixel a bar is thinner than a pixel and keeps its share of it.
        let out = built(&d, 2.0 / 3.0);
        assert_eq!(out.quads[2][FLAGS] & flag::HARD, 0);
        assert_eq!(out.quads[3][FLAGS] & flag::TESTED, flag::TESTED);
    }

    /// Art whose texels are whole pixels anyway is put on whole pixels; art whose are not stays.
    #[test]
    fn whole_pixel_texels_are_put_on_whole_pixels() {
        let mut d = DrawList::new();
        d.with_transform(Transform::translate(10.25, 20.0).then_scale(0.75), |d| {
            d.blit(UiTexture::icons(), 0, 0, 0, 0, 9, 9);
        });
        // 0.75 of a GUI pixel at 4/3 is one pixel; 10.25 GUI pixels are 13.67.
        let out = built(&d, 4.0 / 3.0);
        assert_eq!(rect_of(&out.quads[0]), [14.0, 27.0, 23.0, 36.0]);
        let out = built(&d, 5.0 / 3.0);
        let rect = rect_of(&out.quads[0]);
        assert!((rect[0] - 10.25 * 5.0 / 3.0).abs() < 1e-4, "{rect:?}");
    }

    /// A list drawn in two parts is built in two parts: no run and no glyph pair crosses the
    /// split.
    #[test]
    fn nothing_crosses_the_split() {
        let mut font = uniform_font();
        let mut d = DrawList::new();
        for i in 0..4 {
            d.rect(10 * i, 0, 10 * i + 9, 9, !0);
        }
        let mut out = FractionalList::default();
        out.build(&d, 4.0 / 3.0, Some(12), facts);
        let runs: Vec<_> = out.runs.iter().map(|r| r.source.clone()).collect();
        assert_eq!(runs, [0..12, 12..24]);
        out.build(&d, 4.0 / 3.0, None, facts);
        assert_eq!(out.runs.len(), 1);

        let mut d = DrawList::new();
        font.draw_string(&mut d, "A", 1.0, 1.0, 0x0033_3333, false);
        let at = d.vertices().len();
        font.draw_string(&mut d, "A", 0.0, 0.0, 0x00FF_FFFF, false);
        out.build(&d, 4.0 / 3.0, Some(at), facts);
        assert!(out.quads.iter().all(|quad| quad[FLAGS] == 0));
        out.build(&d, 4.0 / 3.0, None, facts);
        assert_eq!(out.quads[1][FLAGS] >> flag::SHADOW_SHIFT, 1);
    }

    /// Item faces carry their texture rectangle; the foil over them carries theirs and finds the
    /// face it lies on, whichever item was drawn last.
    #[test]
    fn the_foil_knows_the_model_under_it() {
        let atlas = UiTexture::gui("atlas");
        let glint = UiTexture::gui("glint");
        let mut d = DrawList::new();
        let face = |d: &mut DrawList, texture: &UiTexture, blend, x: f32, uv: [[f32; 2]; 4]| {
            let p = [[x, 0.0], [x, 16.0], [x + 16.0, 16.0], [x + 16.0, 0.0]];
            for i in [[0, 1, 2], [0, 2, 3]] {
                d.triangle_with_blend_depth(
                    texture,
                    blend,
                    [0.4; 3],
                    i.map(|k| p[k]),
                    i.map(|k| uv[k]),
                    [[1.0; 4]; 3],
                );
            }
        };
        let sword = [[0.25, 0.5], [0.25, 0.75], [0.5, 0.75], [0.5, 0.5]];
        let bow = [[0.5, 0.5], [0.5, 0.75], [0.75, 0.75], [0.75, 0.5]];
        let scrolled = [[0.1, 0.9], [0.3, 1.4], [0.8, 1.2], [0.6, 0.7]];
        d.with_render_state(UiDepth::Item, UiCull::Back, |d| {
            face(d, &atlas, UiBlend::Alpha, 0.0, sword);
            face(d, &atlas, UiBlend::Alpha, 20.0, bow);
        });
        d.with_render_state(UiDepth::Equal, UiCull::Back, |d| {
            // The bow's foil, then the sword's, then one over nothing.
            face(d, &glint, UiBlend::Glint, 20.0, scrolled);
            face(d, &glint, UiBlend::Glint, 0.0, scrolled);
            face(d, &glint, UiBlend::Glint, 40.0, scrolled);
        });
        let out = built(&d, 4.0 / 3.0);
        let kinds: Vec<_> = out
            .runs
            .iter()
            .map(|run| (run.kind, run.range.clone()))
            .collect();
        assert_eq!(
            kinds,
            [
                (RunKind::Items, 0..12),
                (RunKind::Foil { base: 0 }, 12..24),
                (RunKind::Triangles, 24..30),
            ]
        );
        assert_eq!(out.vertices[..], *d.vertices());
        let (of_sword, of_bow) = ([0.25, 0.5, 0.5, 0.75], [0.5, 0.5, 0.75, 0.75]);
        for (i, want) in [
            of_sword, of_sword, of_bow, of_bow, of_bow, of_bow, of_sword, of_sword,
        ]
        .into_iter()
        .enumerate()
        {
            for v in 0..3 {
                assert_eq!(out.rects[3 * i + v], want, "triangle {i}");
            }
        }
        // The foil's own coordinates are kept, the model's come along.
        assert_eq!(out.base_uvs[12..15], [0, 1, 2].map(|i| bow[i]));
        assert_eq!(out.base_uvs[18..21], [0, 1, 2].map(|i| sword[i]));
        assert_eq!(out.vertices[12].uv, scrolled[0]);
        // Neither has a second layer.
        assert_eq!(out.others[12..], out.rects[12..]);

        // A potion does: liquid and glass in the same place, with the liquid's rims (seen edge-on)
        // between them. The foil over either knows both.
        let mut d = DrawList::new();
        d.with_render_state(UiDepth::Item, UiCull::Back, |d| {
            face(d, &atlas, UiBlend::Alpha, 0.0, sword);
            for i in 0..40 {
                let x = i as f32 * 0.25;
                d.triangle_with_blend_depth(
                    &atlas,
                    UiBlend::Alpha,
                    [0.4; 3],
                    [[x, 1.0], [x, 2.0], [x, 2.0]],
                    [sword[0]; 3],
                    [[1.0; 4]; 3],
                );
            }
            face(d, &atlas, UiBlend::Alpha, 0.0, bow);
            face(d, &atlas, UiBlend::Alpha, 20.0, sword);
        });
        d.with_render_state(UiDepth::Equal, UiCull::Back, |d| {
            face(d, &glint, UiBlend::Glint, 0.0, scrolled);
        });
        let out = built(&d, 4.0 / 3.0);
        assert_eq!(out.runs[1].kind, RunKind::Foil { base: 0 });
        let foil = out.rects.len() - 6;
        for i in foil..foil + 6 {
            assert_eq!((out.rects[i], out.others[i]), (of_sword, of_bow));
        }
    }

    /// The same list built twice is the same, and a smaller one leaves nothing of it behind.
    #[test]
    fn building_again_starts_afresh() {
        let mut font = uniform_font();
        let mut big = DrawList::new();
        font.draw_string_with_shadow(&mut big, "\u{a7}lHello", 3.0, 4.0, 0x00FF_FFFF);
        big.rect(0, 0, 10, 9, 0x8000_0000);
        big.rect(10, 0, 20, 9, 0x8000_0000);
        let mut small = DrawList::new();
        small.rect(20, 0, 30, 9, 0x8000_0000);
        let mut out = FractionalList::default();
        out.build(&big, 4.0 / 3.0, None, facts);
        let first = out.quads.clone();
        out.build(&small, 4.0 / 3.0, None, facts);
        assert_eq!(out.quads.len(), 1);
        assert_eq!(
            out.quads[0][FLAGS] & 0xFF,
            0,
            "no edge with last frame's plate"
        );
        out.build(&big, 4.0 / 3.0, None, facts);
        assert_eq!(out.quads, first);
        assert!(!is_axis_aligned_quad(&big.vertices()[3..9]));
    }

    /// What the text sink hands over is what the builder recognises.
    #[test]
    fn sheared_glyphs_are_left_to_the_triangles() {
        let mut d = DrawList::new();
        let slanted = GlyphQuad {
            texture: FontTexture::Ascii,
            pos: [[11.0, 0.0], [9.0, 8.0], [16.0, 0.0], [14.0, 8.0]],
            uv: [
                [0.0, 0.0],
                [0.0, 0.0625],
                [0.0390625, 0.0],
                [0.0390625, 0.0625],
            ],
            color: !0,
        };
        d.glyph(slanted);
        d.bar(SolidRect {
            x0: 0.0,
            y0: 8.0,
            x1: 5.0,
            y1: 9.0,
            color: !0,
        });
        let out = built(&d, 4.0 / 3.0);
        assert_eq!(out.vertices.len(), 6);
        assert_eq!(out.quads.len(), 1);
    }
}
