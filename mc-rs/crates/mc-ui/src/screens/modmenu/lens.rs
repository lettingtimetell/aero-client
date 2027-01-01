//! The mod menu's glass: one material for every pane and control, lit from above, with real
//! depth. A [`GlassElement`] is a shape (a rounded rectangle, a disc or a slice of a ring) with a
//! rounded edge; the shader works out the surface from the shape's distance field and gives it a
//! fine rim of light, a soft sheen, a glow at its foot and a shadow. The light turns with the
//! pointer and gathers a little around it, so the glass answers every move.
//!
//! * [`GlassKind::Panel`] is frosted glass over the game: it shows the frame behind it in soft
//!   shapes and colours (bent at the rounded edge) without the pixels it is made of, and darkens it
//!   only as far as white text needs.
//! * The other kinds lie on a panel. They tint and light what is under them instead of sampling
//!   the frame, so a stack of them stays consistent.
//!
//! Elements are pushed through [`Painter::glass`](super::paint::Painter::glass) in painter's order
//! between the shapes and the text; [`ModMenuPhase`](super::glass::ModMenuPhase) draws the
//! content's vertices and the elements in turn, so a button can lie on a panel and a label on the
//! button.

use super::glass::GlassFrame;
use super::paint::{Rect, Rgba};

/// What an element is made of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlassKind {
    /// A clear pane over the game.
    Panel = 0,
    /// A raised button, chip, knob base or list row: a drop of (tinted) glass.
    Raised = 1,
    /// A groove or a field pressed into the glass.
    Well = 2,
    /// A bright bead that slides in a groove (a switch's or slider's knob).
    Bead = 3,
}

/// A slice of a ring around the element's centre, instead of its rounded rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slice {
    /// The inner radius.
    pub r_in: f32,
    /// The outer radius.
    pub r_out: f32,
    /// The direction of the middle, in radians (0 right, growing clockwise on screen).
    pub mid: f32,
    /// The angle from the middle to either side, below a quarter turn.
    pub half: f32,
}

/// One piece of glass, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassElement {
    /// The shape's bounds.
    pub rect: Rect,
    /// The corner radius.
    pub radius: f32,
    /// A slice of a ring instead of the rounded rectangle.
    pub slice: Option<Slice>,
    /// What it is made of.
    pub kind: GlassKind,
    /// The colour in the glass; alpha is how strongly it colours.
    pub tint: Rgba,
    /// How far the bevel reaches in from the edge.
    pub bevel: f32,
    /// How far the shadow reaches (0: none).
    pub shadow: f32,
    /// Extra light, 0 to 1 (hovered, focused).
    pub lit: f32,
    /// The opacity.
    pub alpha: f32,
    /// Nothing is drawn outside this (a scrolled body's edges).
    pub clip: Option<Rect>,
    /// How many of the draw list's vertices lie under it. [`Painter::glass`] sets it.
    ///
    /// [`Painter::glass`]: super::paint::Painter::glass
    pub at: usize,
}

impl GlassElement {
    /// A `kind` element filling `rect`, clear, with a 6 px bevel and no shadow.
    #[must_use]
    pub fn new(kind: GlassKind, rect: Rect, radius: f32) -> GlassElement {
        GlassElement {
            rect,
            radius,
            slice: None,
            kind,
            tint: [1.0, 1.0, 1.0, 0.0],
            bevel: 6.0,
            shadow: 0.0,
            lit: 0.0,
            alpha: 1.0,
            clip: None,
            at: 0,
        }
    }

    /// A disc around `(cx, cy)`.
    #[must_use]
    pub fn disc(kind: GlassKind, cx: f32, cy: f32, r: f32) -> GlassElement {
        GlassElement::new(kind, Rect::new(cx - r, cy - r, r * 2.0, r * 2.0), r)
    }

    /// The same with this tint.
    #[must_use]
    pub fn tint(mut self, tint: Rgba) -> GlassElement {
        self.tint = tint;
        self
    }

    /// The same with this bevel.
    #[must_use]
    pub fn bevel(mut self, bevel: f32) -> GlassElement {
        self.bevel = bevel;
        self
    }

    /// The same with this shadow.
    #[must_use]
    pub fn shadow(mut self, shadow: f32) -> GlassElement {
        self.shadow = shadow;
        self
    }

    /// The same with this much extra light.
    #[must_use]
    pub fn lit(mut self, lit: f32) -> GlassElement {
        self.lit = lit;
        self
    }

    /// The instance's bytes ([`INSTANCE_FLOATS`] floats).
    pub(super) fn write(&self, out: &mut Vec<u8>) {
        let all = Rect::new(-1.0e6, -1.0e6, 2.0e6, 2.0e6);
        let clip = self.clip.unwrap_or(all);
        let slice = self.slice.map_or([0.0; 4], |slice| {
            [slice.r_in, slice.r_out, slice.mid, slice.half]
        });
        let kind = f32::from(self.kind as u8);
        let floats: [f32; INSTANCE_FLOATS] = [
            self.rect.x,
            self.rect.y,
            self.rect.w,
            self.rect.h,
            clip.x,
            clip.y,
            clip.right(),
            clip.bottom(),
            self.tint[0],
            self.tint[1],
            self.tint[2],
            self.tint[3],
            slice[0],
            slice[1],
            slice[2],
            slice[3],
            self.radius,
            self.bevel.max(0.5),
            self.shadow.max(0.0),
            self.alpha.clamp(0.0, 1.0),
            kind,
            self.lit.clamp(0.0, 1.0),
            0.0,
            0.0,
        ];
        for v in floats {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
}

/// Floats per instance: six `vec4`s.
pub(super) const INSTANCE_FLOATS: usize = 24;
/// Bytes per instance.
pub(super) const INSTANCE_BYTES: usize = INSTANCE_FLOATS * 4;
/// The per-frame uniform's size.
pub(super) const VIEW_BYTES: usize = 48;

/// The instance attributes, for the pipeline.
pub(super) const ATTRIBUTES: [wgpu::VertexAttribute; 6] = wgpu::vertex_attr_array![
    0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4
];

/// How far a pane blurs the frame behind it, as a level of the blur chain, at `scale` physical
/// pixels per design pixel. Between two levels both are mixed.
pub(super) fn pane_lod(scale: f32, levels: u32) -> f32 {
    (2.10 + scale.max(0.01).log2()).clamp(1.0, levels.saturating_sub(1).max(1) as f32)
}

/// The per-frame uniform for a frame of this size, with a blur chain of `levels`: the size, the
/// scale, the time, the refraction strength, the dim, where the light gathers and the panes' blur
/// ([`pane_lod`]).
pub(super) fn view_bytes(
    glass: &GlassFrame,
    (width, height): (u32, u32),
    levels: u32,
) -> [u8; VIEW_BYTES] {
    let floats = [
        width as f32,
        height as f32,
        glass.px_per_dip.max(0.01),
        glass.time,
        glass.strength,
        glass.dim,
        glass.light[0],
        glass.light[1],
        pane_lod(glass.px_per_dip, levels),
        0.0,
        0.0,
        0.0,
    ];
    let mut out = [0; VIEW_BYTES];
    for (chunk, v) in out.chunks_exact_mut(4).zip(floats) {
        chunk.copy_from_slice(&v.to_le_bytes());
    }
    out
}

/// The glass shader. Output is premultiplied, so a shadow (dark, covering) and gathered light
/// (bright, not covering) come out of the same draw.
pub(super) const LENS_WGSL: &str = r#"
struct View {
    size: vec2<f32>,
    scale: f32,      // physical pixels per design pixel
    time: f32,
    strength: f32,   // refraction, ramped by the open animation
    dim: f32,        // darkening of the frame outside the panes
    light: vec2<f32>, // where the light gathers (the pointer), physical pixels
    lod: f32,        // how far a pane blurs, as a level of the chain
};

@group(0) @binding(0) var<uniform> view: View;
// The frame behind the menu, blurred: each level half as large as the one before and softer. The
// first here is half the frame's size and called level 1; level 0 is the frame itself, `sharp`.
@group(0) @binding(1) var scene: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;
// The frame as blurred as a pane's flat top shows it (`fs_frost`).
@group(0) @binding(3) var frost: texture_2d<f32>;
// The frame itself.
@group(0) @binding(4) var sharp: texture_2d<f32>;

struct Shape {
    @location(0) rect: vec4<f32>,
    @location(1) clip: vec4<f32>,
    @location(2) tint: vec4<f32>,
    @location(3) slice: vec4<f32>,   // r_in, r_out, mid, half (half 0: a rounded rectangle)
    @location(4) form: vec4<f32>,    // radius, bevel, shadow, alpha
    @location(5) look: vec4<f32>,    // kind, lit
};

struct Varyings {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) rect: vec4<f32>,
    @location(1) @interpolate(flat) clip: vec4<f32>,
    @location(2) @interpolate(flat) tint: vec4<f32>,
    @location(3) @interpolate(flat) slice: vec4<f32>,
    @location(4) @interpolate(flat) form: vec4<f32>,
    @location(5) @interpolate(flat) look: vec4<f32>,
};

// How far a slice of a ring reaches from the ring's centre in the direction of `quarter` turns.
fn slice_reach(slice: vec4<f32>, quarter: f32) -> f32 {
    let turns = quarter * 0.25 - slice.z / 6.2831853;
    let away = max(abs(turns - round(turns)) * 6.2831853 - slice.w, 0.0);
    let along = cos(away);
    return along * select(slice.x, slice.y, along >= 0.0);
}

@vertex
fn vs(@builtin(vertex_index) index: u32, shape: Shape) -> Varyings {
    // Two triangles over the shape grown by its shadow (which falls downwards), cut to the clip.
    var corner = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 1.0),
    );
    let grow = shape.form.z * 1.5 + 3.0 * view.scale + 1.0;
    var from_corner = shape.rect.xy;
    var to_corner = shape.rect.xy + shape.rect.zw;
    if (shape.slice.w > 0.0) {
        // Only around the slice, not the whole ring.
        let middle = shape.rect.xy + shape.rect.zw * 0.5;
        from_corner = middle - vec2<f32>(slice_reach(shape.slice, 2.0), slice_reach(shape.slice, 3.0));
        to_corner = middle + vec2<f32>(slice_reach(shape.slice, 0.0), slice_reach(shape.slice, 1.0));
    }
    let lo = max(from_corner - grow, shape.clip.xy);
    let hi = max(min(to_corner + grow, shape.clip.zw), lo);
    let p = mix(lo, hi, corner[index]);
    var out: Varyings;
    out.position = vec4<f32>(p.x / view.size.x * 2.0 - 1.0, 1.0 - p.y / view.size.y * 2.0, 0.0, 1.0);
    out.rect = shape.rect;
    out.clip = shape.clip;
    out.tint = shape.tint;
    out.slice = shape.slice;
    out.form = shape.form;
    out.look = shape.look;
    return out;
}

// The signed distance to a rounded rectangle, or to a slice of a ring with rounded corners.
fn distance_to(p: vec2<f32>, rect: vec4<f32>, slice: vec4<f32>, radius: f32) -> f32 {
    let half_size = rect.zw * 0.5;
    let c = p - (rect.xy + half_size);
    if (slice.w > 0.0) {
        // Turn the slice's middle to +x, fold it, and round the corner where ring meets side.
        let s = sin(slice.z);
        let k = cos(slice.z);
        let q = vec2<f32>(c.x * k + c.y * s, abs(c.y * k - c.x * s));
        let ring = abs(length(q) - (slice.x + slice.y) * 0.5) - (slice.y - slice.x) * 0.5;
        let side = q.y * cos(slice.w) - q.x * sin(slice.w);
        let e = vec2<f32>(ring, side) + radius;
        return min(max(e.x, e.y), 0.0) + length(max(e, vec2<f32>(0.0))) - radius;
    }
    let r = min(radius, min(half_size.x, half_size.y));
    let q = abs(c) - half_size + r;
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2<f32>(0.0))) - r;
}

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// One level of `t` around `p`, through a cubic B-spline (four bilinear taps): smooth where plain
// bilinear sampling would show the level's texels as squares.
fn smooth_texels(t: texture_2d<f32>, p: vec2<f32>, level: f32) -> vec4<f32> {
    let size = vec2<f32>(textureDimensions(t, i32(level)));
    let at = clamp(p / view.size, vec2<f32>(0.0), vec2<f32>(1.0)) * size - 0.5;
    let f = fract(at);
    let base = floor(at) + 0.5;
    let f2 = f * f;
    let f3 = f2 * f;
    let w0 = (1.0 - f) * (1.0 - f) * (1.0 - f) / 6.0;
    let w1 = (4.0 - 6.0 * f2 + 3.0 * f3) / 6.0;
    let w3 = f3 / 6.0;
    let w2 = 1.0 - w0 - w1 - w3;
    let lo = w0 + w1;
    let hi = w2 + w3;
    let a = (base - 1.0 + w1 / lo) / size;
    let b = (base + 1.0 + w3 / hi) / size;
    return (textureSampleLevel(t, smp, a, level) * lo.x
            + textureSampleLevel(t, smp, vec2<f32>(b.x, a.y), level) * hi.x) * lo.y
        + (textureSampleLevel(t, smp, vec2<f32>(a.x, b.y), level) * lo.x
            + textureSampleLevel(t, smp, b, level) * hi.x) * hi.y;
}

// One level of the blurred scene around `p`, from level 1.
fn smooth_level(p: vec2<f32>, level: f32) -> vec3<f32> {
    return smooth_texels(scene, p, level - 1.0).rgb;
}

fn last_level() -> f32 {
    return f32(textureNumLevels(scene));
}

// The scene around `p`, blurred to `lod`, any level between two of the chain.
fn frosted(p: vec2<f32>, lod: f32) -> vec3<f32> {
    let last = last_level();
    let l = clamp(lod, 0.0, last);
    let low = floor(l);
    if (low < 1.0) {
        // Right at the rim. In a small window that is mostly the frame itself, which shows its
        // pixels then; in others at most half of it, bent as strongly as anywhere: no need.
        var own = vec3<f32>(0.0);
        if (view.lod < 2.0) {
            own = smooth_texels(sharp, p, 0.0).rgb;
        } else {
            own = textureSampleLevel(sharp, smp, p / view.size, 0.0).rgb;
        }
        return mix(own, smooth_level(p, 1.0), l);
    }
    return mix(smooth_level(p, low), smooth_level(p, min(low + 1.0, last)), l - low);
}

// The blur of every pane's flat top, worked out once for each texel of the level it is nearest to
// instead of for each pixel; and in alpha how bright the scene is in the wide around it.
@fragment
fn fs_frost(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let last = last_level();
    let low = floor(view.lod);
    let next = min(low + 1.0, last);
    let uv = at.xy / vec2<f32>(textureDimensions(scene, i32(low) - 1));
    let p = uv * view.size;
    let near = textureLoad(scene, vec2<i32>(at.xy), i32(low) - 1).rgb;
    // A pane reads this through a B-spline, which softens it a little more: the coarser level goes in
    // that much less soft.
    let far = (smooth_level(p, next) + textureSampleLevel(scene, smp, uv, next - 1.0).rgb) * 0.5;
    return vec4<f32>(mix(near, far, view.lod - low), luma(smooth_level(p, last)));
}

// `rgb` at opacity `a` over the premultiplied `under`.
fn over(under: vec4<f32>, rgb: vec3<f32>, a: f32) -> vec4<f32> {
    let k = clamp(a, 0.0, 1.0);
    return vec4<f32>(rgb * k + under.rgb * (1.0 - k), k + under.a * (1.0 - k));
}

// What a pane lets through: blue glass, so the game behind it turns bluer and hardly less clear. A
// sky that is blue already gets less of it.
const GLASS: vec3<f32> = vec3<f32>(0.86, 0.99, 1.13);
const GLASS_ON_BLUE: vec3<f32> = vec3<f32>(1.00, 1.00, 0.97);
// The light in the glass, and the colour of its shadows.
const COOL: vec3<f32> = vec3<f32>(0.64, 0.90, 1.0);
const DEEP: vec3<f32> = vec3<f32>(0.01, 0.03, 0.08);

// How strong the light the pointer carries is, on the panes and on the rims near it.
const CARRIED: f32 = 0.65;

// The light that turns with the pointer: -0.55 to 0.55 radians from straight above.
fn light_turn() -> f32 {
    return (clamp(view.light.x / view.size.x, 0.0, 1.0) - 0.5) * 1.1;
}

// A round shape is a drop: a soft gloss lies over its upper half, as on a button of old. `v` is how
// far down the shape a point is, 0 to 1.
fn gloss_on(from_middle: vec2<f32>, h: f32, v: f32) -> f32 {
    let q = (from_middle - vec2<f32>(light_turn() * h * 0.10, -h * 0.30)) / vec2<f32>(h * 0.43, h * 0.27);
    return (1.0 - smoothstep(0.55, 1.0, length(q))) * (1.0 - 0.55 * smoothstep(0.10, 0.60, v));
}

// A pane's colour where the blurred scene `blurred` shows through it, `wide` the scene's brightness
// in the wide around. `clear` is 1 at the very rim, 0 on the flat top.
fn pane_tone(blurred: vec3<f32>, wide: f32, clear: f32, tint: vec4<f32>) -> vec3<f32> {
    // Bright scenes darken, so white text reads over sky and snow; dark ones do not. Light and
    // dark then keep their distance, or the glass looks milky.
    let shade = mix(1.00, 0.46, smoothstep(0.18, 0.84, wide));
    let light = luma(blurred);
    var c = mix(vec3<f32>(light), blurred, 1.04) + (light - wide) * 0.12;
    c = max(c, vec3<f32>(0.0)) * mix(shade, 1.0, clear * 0.30);
    let blue = smoothstep(0.02, 0.22, c.b - c.r);
    return mix(c * mix(GLASS, GLASS_ON_BLUE, blue), tint.rgb, tint.a);
}

// The light that lies on a pane `h` high, `y` down from its top; `pool` is the pointer's.
fn pane_light(p: vec2<f32>, y: f32, h: f32, gloss: f32, pool: f32) -> vec3<f32> {
    let s = view.scale;
    // A sheen that dies away from the top, and a cool glow over the foot.
    var c = vec3<f32>(0.12, 0.14, 0.16) * exp(-y / min(44.0 * s, h * 0.34));
    c = c + COOL * 0.12 * exp(-max(h - y, 0.0) / min(40.0 * s, h * 0.32));
    c = c + vec3<f32>(0.055, 0.065, 0.075) * gloss;
    // One broad, soft streak of light over the whole screen, so the panes read as one sheet.
    let along = (p.x * 0.72 + p.y) / (view.size.y * 0.5) - light_turn() * 0.35;
    let streak = smoothstep(0.35, 0.85, along) * (1.0 - smoothstep(0.90, 1.35, along))
        + 0.6 * smoothstep(1.55, 1.95, along) * (1.0 - smoothstep(2.0, 2.4, along));
    c = c + vec3<f32>(0.028) * streak * exp(-y / (340.0 * s));
    return c + vec3<f32>(0.030, 0.042, 0.055) * pool;
}

// Half a step of noise keeps the wide, dark gradients from banding.
fn grain(p: vec2<f32>) -> f32 {
    return (fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715)))) - 0.5) / 255.0;
}

@fragment
fn fs(in: Varyings) -> @location(0) vec4<f32> {
    let p = in.position.xy;
    let s = view.scale;
    let radius = in.form.x;
    let bevel = in.form.y;
    let reach = in.form.z;
    let kind = i32(in.look.x + 0.5);
    let lit = in.look.y;

    let d = distance_to(p, in.rect, in.slice, radius);
    let cover = clamp(0.5 - d, 0.0, 1.0);
    let inside = max(-d, 0.0);
    let fine = max(s, 1.0);
    // Beyond this far in, nothing of the edge is left: neither its slope nor its rim of light.
    let flat_from = max(bevel, 4.5 * fine);

    let y = p.y - in.rect.y;
    let h = in.rect.w;
    let from_middle = p - (in.rect.xy + in.rect.zw * 0.5);
    let round = in.slice.w <= 0.0 && in.rect.z == in.rect.w && radius >= h * 0.49;
    let away = p - view.light;
    let near = dot(away, away) / (s * s);
    let pool = CARRIED * exp(-near / 52000.0);

    if (kind == 0 && inside >= flat_from) {
        // The flat top of a pane, most of what the menu covers.
        let blurred = smooth_texels(frost, p, 0.0);
        var gloss = 0.0;
        if (round) {
            gloss = gloss_on(from_middle, h, clamp(y / h, 0.0, 1.0));
        }
        let c = pane_tone(blurred.rgb, blurred.a, 0.0, in.tint) + pane_light(p, y, h, gloss, pool);
        return vec4<f32>(c + grain(p), 1.0) * in.form.w;
    }

    // ---- under and around it: the shadow ---------------------------------------------------
    var out = vec4<f32>(0.0);
    if (reach > 0.0) {
        let fall = distance_to(p - vec2<f32>(0.0, reach * 0.30), in.rect, in.slice, radius);
        let fade = clamp(1.0 - (fall + reach * 0.30) / (reach * 1.30), 0.0, 1.0);
        var tone = DEEP;
        var depth = 0.40;
        if (kind != 0) {
            // A coloured drop throws a coloured shadow.
            tone = mix(tone, in.tint.rgb * 0.55, in.tint.a * 0.80);
            depth = mix(0.22, 0.46, in.tint.a);
        }
        out = over(out, tone, fade * fade * fade * depth * (1.0 - cover));
    }
    if (cover <= 0.0) {
        return out * in.form.w;
    }

    // ---- its edge --------------------------------------------------------------------------
    // The way out of the shape, from the distance field.
    var g = vec2<f32>(0.0);
    if (inside < max(flat_from, bevel * 1.5)) {
        let e = 0.75;
        let grad = vec2<f32>(
            distance_to(p + vec2<f32>(e, 0.0), in.rect, in.slice, radius)
                - distance_to(p - vec2<f32>(e, 0.0), in.rect, in.slice, radius),
            distance_to(p + vec2<f32>(0.0, e), in.rect, in.slice, radius)
                - distance_to(p - vec2<f32>(0.0, e), in.rect, in.slice, radius),
        );
        g = grad / max(length(grad), 0.001);
    }
    // The rounded edge: 1 at the rim, 0 on the flat top.
    let edge = clamp(1.0 - inside / bevel, 0.0, 1.0);
    let slope = edge * edge;

    // The light comes from above and turns a little towards the pointer; the pointer also carries
    // a soft pool of it.
    let turn = light_turn();
    let light = vec2<f32>(sin(turn), -cos(turn));
    let facing = dot(g, light);
    let up = max(facing, 0.0);
    let down = max(-facing, 0.0);
    let close = CARRIED * exp(-near / 9000.0);

    // The rim: a fine line just inside the edge, clear of its anti-aliasing. It shines where it
    // faces the light, answers on the far side as light does that went through the glass, and
    // nearly fades out between the two.
    let line = exp(-pow((inside - 0.85 * fine) / (0.72 * fine), 2.0));
    let shine = pow(up, 1.7) + 0.62 * pow(down, 2.4);

    // ---- the glass itself ------------------------------------------------------------------
    var body = vec4<f32>(0.0);
    // Down the shape, 0 to 1, and across it, -1 to 1; a slice runs from the rim to the hub.
    var v = clamp(y / max(h, 1.0), 0.0, 1.0);
    var across = clamp((p.x - in.rect.x) / max(in.rect.z, 1.0), 0.0, 1.0) * 2.0 - 1.0;
    if (in.slice.w > 0.0) {
        v = clamp((in.slice.y - length(from_middle)) / max(in.slice.y - in.slice.x, 1.0), 0.0, 1.0);
        let side = -sin(in.slice.z) * from_middle.x + cos(in.slice.z) * from_middle.y;
        across = clamp(side / max(length(from_middle) * sin(in.slice.w), 1.0), -1.0, 1.0);
    }
    var gloss = 0.0;
    if (round) {
        gloss = gloss_on(from_middle, h, v);
    }
    if (kind == 0) {
        // Frosted glass: the frame in soft shapes, bent at the rounded edge as a lens bends it and
        // clearer there, its colours a little apart as a prism's are.
        let bend = -g * slope * edge * bevel * 2.1 * view.strength;
        let lod = view.lod - 1.6 * slope;
        let split = g * edge * (1.2 + 3.4 * edge) * s * view.strength;
        let at = p + bend;
        var c = vec3<f32>(frosted(at + split, lod).r, frosted(at, lod).g, frosted(at - split, lod).b);
        let wide = luma(smooth_level(p, last_level()));
        c = pane_tone(c, wide, slope, in.tint) + pane_light(p, y, h, gloss, pool);
        // The rim is a prism's: its red lies a little further out than its blue.
        let apart = (vec3<f32>(inside) - vec3<f32>(0.55, 0.85, 1.15) * fine) / (0.72 * fine);
        let prism = exp(-apart * apart);
        // Light in the thick of the edge, then the rim itself.
        c = c + mix(COOL, vec3<f32>(1.0), up) * slope * (0.05 + 0.15 * shine);
        c = c + prism * (0.10 + 0.52 * shine + 0.30 * close);
        body = vec4<f32>(c, 1.0);
    } else if (kind == 1) {
        // A drop of coloured glass on the pane: even in colour, a touch lighter at the top, with a
        // glow welling up from its foot.
        let foot = smoothstep(0.30, 1.0, v) * (1.0 - 0.55 * across * across);
        var c = in.tint.rgb * (0.94 + 0.10 * lit);
        c = mix(c, vec3<f32>(1.0), 0.16 * (1.0 - smoothstep(0.0, 0.75, v)));
        c = mix(c, mix(in.tint.rgb, COOL, 0.70), 0.50 * foot);
        body = over(body, c, in.tint.a);
        body = over(body, vec3<f32>(1.0), 0.035 + 0.075 * lit + 0.05 * close + 0.09 * gloss);
        body = over(body, vec3<f32>(1.0), slope * (0.10 * up + 0.05 * down));
        body = over(body, vec3<f32>(1.0), line * (0.09 + 0.42 * shine + 0.10 * lit + 0.16 * close));
    } else if (kind == 2) {
        // Pressed in: a soft shadow under its top edge; the foot catches the light.
        body = over(body, DEEP, 0.26 - 0.04 * lit);
        body = over(body, mix(in.tint.rgb, mix(in.tint.rgb, COOL, 0.45), smoothstep(0.35, 1.0, v)), in.tint.a);
        let lip = clamp(1.0 - inside / (bevel * 1.5), 0.0, 1.0);
        body = over(body, DEEP, lip * lip * (0.06 + 0.30 * max(-g.y, 0.0)));
        body = over(body, vec3<f32>(1.0), line * (0.05 + 0.20 * down * down + 0.10 * lit + 0.12 * close));
    } else {
        // A bead: smooth white, hardly shaded.
        body = over(body, mix(vec3<f32>(1.0), vec3<f32>(0.86, 0.92, 0.98), smoothstep(0.15, 1.0, v)), 0.98);
        body = over(body, in.tint.rgb, in.tint.a * smoothstep(0.55, 1.0, v) * 0.16);
        body = over(body, vec3<f32>(1.0), line * 0.6 * up);
    }
    body = vec4<f32>(body.rgb + grain(p) * body.a, body.a);
    out = out * (1.0 - cover * body.a) + body * cover;
    return out * in.form.w;
}

// The frame outside the panes, darkened a little: exactly as sharp as the game drew it.
@vertex
fn vs_dim(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    var corners = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0, 1.0),
        vec2<f32>(3.0, 1.0),
    );
    return vec4<f32>(corners[index], 0.0, 1.0);
}

@fragment
fn fs_dim(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(textureLoad(sharp, vec2<i32>(p.xy), 0).rgb * (1.0 - view.dim), 1.0);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pane_blurs_by_design_pixels_within_the_chain() {
        assert!((pane_lod(1.0, 6) - 2.1).abs() < 1e-6);
        assert!((pane_lod(2.0, 6) - 3.1).abs() < 1e-6, "twice the pixels");
        assert_eq!(pane_lod(0.1, 6), 1.0, "the frame itself is no level of it");
        assert_eq!(pane_lod(3.0, 3), 2.0, "a tiny window");
    }

    #[test]
    fn an_instance_is_six_vectors_in_the_shaders_order() {
        let mut element = GlassElement::new(GlassKind::Well, Rect::new(1.0, 2.0, 30.0, 40.0), 5.0)
            .tint([0.1, 0.2, 0.3, 0.4])
            .bevel(7.0)
            .shadow(8.0)
            .lit(0.5);
        element.alpha = 0.25;
        element.clip = Some(Rect::new(10.0, 20.0, 5.0, 6.0));
        element.slice = Some(Slice {
            r_in: 11.0,
            r_out: 12.0,
            mid: 13.0,
            half: 1.4,
        });
        let mut bytes = Vec::new();
        element.write(&mut bytes);
        assert_eq!(bytes.len(), INSTANCE_BYTES);
        let floats: Vec<f32> = bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        assert_eq!(floats[..4], [1.0, 2.0, 30.0, 40.0]);
        assert_eq!(
            floats[4..8],
            [10.0, 20.0, 15.0, 26.0],
            "left, top, right, bottom"
        );
        assert_eq!(floats[8..12], [0.1, 0.2, 0.3, 0.4]);
        assert_eq!(floats[12..16], [11.0, 12.0, 13.0, 1.4]);
        assert_eq!(floats[16..20], [5.0, 7.0, 8.0, 0.25]);
        assert_eq!(floats[20..22], [2.0, 0.5]);
    }
}
