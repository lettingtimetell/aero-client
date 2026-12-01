// The GUI at a scale that is not a whole number of screen pixels per GUI pixel: see `mod.rs`.
// The flags mirror `list.rs`.

const EXTEND: u32 = 1u;
const COMPLETE: u32 = 16u;
const SOLID: u32 = 256u;
const SMOOTH: u32 = 512u;
const HARD: u32 = 1024u;
const TESTED: u32 = 2048u;
const GRADIENT: u32 = 4096u;

// A texel edge closer than this (in texels) to a pixel's edge is on it.
const TOLERANCE: f32 = 0.002;
// Over this many texels across a pixel the middle one is shown, as nearest sampling does.
const MOST_TEXELS: f32 = 4.0;

// What a texel gives to its pixel: blended by its alpha, all or nothing by the alpha test, or its
// colour whatever its alpha (the inverting blend without the test).
const BY_ALPHA: u32 = 0u;
const BY_TEST: u32 = 1u;
const BY_COLOR: u32 = 2u;

@group(1) @binding(0) var ui_tex: texture_2d<f32>;
@group(1) @binding(1) var ui_samp: sampler;

fn load(tex: texture_2d<f32>, at: vec2<i32>) -> vec4<f32> {
    let n = vec2<i32>(textureDimensions(tex));
    return textureLoad(tex, ((at % n) + n) % n, 0);
}

// Premultiplied, under the vertex alpha `alpha`.
fn contribution(texel: vec4<f32>, alpha: f32, rule: u32) -> vec4<f32> {
    var a = texel.a * alpha;
    if (rule == BY_TEST) {
        a = select(0.0, 1.0, a > 0.1);
    } else if (rule == BY_COLOR) {
        a = 1.0;
    }
    return vec4<f32>(texel.rgb * a, a);
}

// How a quad's texels are painted. A glyph that was drawn twice for bold has its second copy `bold`
// texels to the right, over the first; one that was drawn with a shadow has it `shift` texels right
// and down, under both.
struct Paint {
    color: vec4<f32>,
    shadow: vec4<f32>,
    bold: i32,
    shift: i32,
    rule: u32,
};

// A texel of the glyph's own cell (`cell`: its first and last texel); nothing outside it.
fn cell_texel(tex: texture_2d<f32>, at: vec2<i32>, cell: vec4<i32>) -> vec4<f32> {
    if (any(at < cell.xy) || any(at > cell.zw)) {
        return vec4<f32>(0.0);
    }
    return load(tex, at);
}

// The glyph's ink there: one copy, or a bold glyph's two.
fn ink(tex: texture_2d<f32>, at: vec2<i32>, cell: vec4<i32>, bold: i32, alpha: f32, rule: u32)
    -> vec4<f32> {
    let first = contribution(cell_texel(tex, at, cell), alpha, rule);
    if (bold == 0) {
        return first;
    }
    let second_at = at - vec2<i32>(bold, 0);
    let second = contribution(cell_texel(tex, second_at, cell), alpha, rule);
    return second + first * (1.0 - second.a);
}

// What the texel `at` shows, premultiplied. `inside` is the first and last texel of the quad.
fn painted(tex: texture_2d<f32>, at: vec2<i32>, inside: vec4<i32>, paint: Paint) -> vec4<f32> {
    if (paint.bold == 0 && paint.shift == 0) {
        let plain = contribution(load(tex, at), paint.color.a, paint.rule);
        return vec4<f32>(plain.rgb * paint.color.rgb, plain.a);
    }
    let cell = vec4<i32>(inside.xy, inside.zw - vec2<i32>(paint.bold + paint.shift, paint.shift));
    let top = ink(tex, at, cell, paint.bold, paint.color.a, paint.rule);
    var out = vec4<f32>(top.rgb * paint.color.rgb, top.a);
    if (paint.shift > 0) {
        let at_shadow = at - vec2<i32>(paint.shift);
        let under = ink(tex, at_shadow, cell, paint.bold, paint.shadow.a, paint.rule);
        out += vec4<f32>(under.rgb * paint.shadow.rgb, under.a) * (1.0 - top.a);
    }
    return out;
}

// The average of the texels between `lo` and `hi`, none of them outside `inside`.
fn average(
    tex: texture_2d<f32>,
    lo: vec2<f32>,
    hi: vec2<f32>,
    inside: vec4<i32>,
    paint: Paint,
) -> vec4<f32> {
    let least = vec2<f32>(inside.xy);
    let most = vec2<f32>(inside.zw);
    var first = clamp(floor(lo + TOLERANCE), least, most);
    var last = clamp(ceil(hi - TOLERANCE) - 1.0, first, most);
    let middle = clamp(floor((lo + hi) * 0.5), least, most);
    let many = last - first >= vec2<f32>(MOST_TEXELS);
    first = select(first, middle, many);
    last = select(last, middle, many);
    if (all(first == last)) {
        return painted(tex, vec2<i32>(first), inside, paint);
    }
    var sum = vec4<f32>(0.0);
    var total = 0.0;
    for (var y = first.y; y <= last.y; y += 1.0) {
        let high = max(min(y + 1.0, hi.y) - max(y, lo.y), 1e-4);
        for (var x = first.x; x <= last.x; x += 1.0) {
            let weight = high * max(min(x + 1.0, hi.x) - max(x, lo.x), 1e-4);
            sum += painted(tex, vec2<i32>(vec2<f32>(x, y)), inside, paint) * weight;
            total += weight;
        }
    }
    return sum / total;
}

// The first and last texel between `lo` and `hi`.
fn texels_between(lo: vec2<f32>, hi: vec2<f32>) -> vec4<i32> {
    return vec4<i32>(
        vec2<i32>(floor(lo + TOLERANCE)),
        vec2<i32>(ceil(hi - TOLERANCE)) - 1,
    );
}

// ---- the overlay's axis-aligned quads -------------------------------------------------------

struct View { size: vec4<f32> };
@group(0) @binding(0) var<uniform> view: View;

struct QuadFrag {
    @builtin(position) clip: vec4<f32>,
    // The edges in pixels, and the texture coordinates there.
    @location(0) @interpolate(flat) rect: vec4<f32>,
    @location(1) @interpolate(flat) uv: vec4<f32>,
    // The corners' colours; a glyph's colour and its shadow's.
    @location(2) @interpolate(flat) colors: vec4<u32>,
    @location(3) @interpolate(flat) flags: u32,
};

// One corner of the quad, grown to the whole pixels it touches.
@vertex
fn vs_quad(
    @builtin(vertex_index) index: u32,
    @location(0) edges: vec4<f32>,
    @location(1) uv: vec4<f32>,
    @location(2) colors: vec4<u32>,
    @location(3) flags: u32,
) -> QuadFrag {
    var rect = edges;
    if ((flags & HARD) != 0u) {
        rect = floor(rect + 0.5);
    }
    let corner = vec2<f32>(f32(index >> 1u), f32(index & 1u));
    let at = mix(floor(rect.xy), ceil(rect.zw), corner);
    var out: QuadFrag;
    out.clip = vec4<f32>(at.x * view.size.z - 1.0, 1.0 - at.y * view.size.w, 0.0, 1.0);
    out.rect = rect;
    out.uv = uv;
    out.colors = colors;
    out.flags = flags;
    return out;
}

// The part of the fragment's pixel the quad covers, and the vertex colour in its middle.
struct Part {
    lo: vec2<f32>,
    hi: vec2<f32>,
    color: vec4<f32>,
};

fn part_of(in: QuadFrag) -> Part {
    var part: Part;
    part.lo = max(in.clip.xy - 0.5, in.rect.xy);
    part.hi = max(min(in.clip.xy + 0.5, in.rect.zw), part.lo);
    part.color = unpack4x8unorm(in.colors.x);
    if ((in.flags & GRADIENT) != 0u) {
        let middle = (part.lo + part.hi) * 0.5;
        let t = clamp(
            (middle - in.rect.xy) / max(in.rect.zw - in.rect.xy, vec2<f32>(1e-6)),
            vec2<f32>(0.0),
            vec2<f32>(1.0),
        );
        let left = mix(part.color, unpack4x8unorm(in.colors.y), t.y);
        let right = mix(unpack4x8unorm(in.colors.z), unpack4x8unorm(in.colors.w), t.y);
        part.color = mix(left, right, t.x);
    }
    return part;
}

// What the quad shows in that part, averaged and premultiplied.
fn quad_color(in: QuadFrag, part: Part, rule: u32) -> vec4<f32> {
    if ((in.flags & SOLID) != 0u) {
        let plain = contribution(vec4<f32>(1.0), part.color.a, rule);
        return vec4<f32>(plain.rgb * part.color.rgb, plain.a);
    }
    let per_pixel = (in.uv.zw - in.uv.xy) / (in.rect.zw - in.rect.xy);
    let a = in.uv.xy + (part.lo - in.rect.xy) * per_pixel;
    let b = in.uv.xy + (part.hi - in.rect.xy) * per_pixel;
    if ((in.flags & SMOOTH) != 0u) {
        let texel = textureSampleLevel(ui_tex, ui_samp, (a + b) * 0.5, 0.0);
        let plain = contribution(texel, part.color.a, rule);
        return vec4<f32>(plain.rgb * part.color.rgb, plain.a);
    }
    let size = vec2<f32>(textureDimensions(ui_tex));
    let inside = texels_between(
        min(in.uv.xy, in.uv.zw) * size,
        max(in.uv.xy, in.uv.zw) * size,
    );
    let paint = Paint(
        part.color,
        unpack4x8unorm(in.colors.y),
        i32((in.flags >> 16u) & 255u),
        i32(in.flags >> 24u),
        rule,
    );
    return average(ui_tex, min(a, b) * size, max(a, b) * size, inside, paint);
}

// How much of the pixel the quad covers, its shared edges settled for a colour of opacity `a`.
fn coverage(in: QuadFrag, a: f32) -> f32 {
    // What the left, top, right and bottom edge cut off.
    var cut = max(
        vec4<f32>(in.rect.xy - (in.clip.xy - 0.5), (in.clip.xy + 0.5) - in.rect.zw),
        vec4<f32>(0.0),
    );
    let edges = vec4<u32>(0u, 1u, 2u, 3u);
    let flags = vec4<u32>(in.flags);
    let extended = (flags & (vec4<u32>(EXTEND) << edges)) != vec4<u32>(0u);
    let completed = (flags & (vec4<u32>(COMPLETE) << edges)) != vec4<u32>(0u);
    let opacity = min(a, 0.9999);
    cut = select(cut, cut * (1.0 - opacity) / (1.0 - cut * opacity), completed);
    cut = select(cut, vec4<f32>(0.0), extended);
    let share = max(vec2<f32>(1.0) - cut.xy - cut.zw, vec2<f32>(0.0));
    return share.x * share.y;
}

// GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA.
@fragment
fn fs_alpha(in: QuadFrag) -> @location(0) vec4<f32> {
    let sum = quad_color(in, part_of(in), BY_ALPHA);
    return vec4<f32>(sum.rgb / max(sum.a, 1e-6), sum.a * coverage(in, sum.a));
}

// Vanilla's blend-off text: a texel lands opaque or not at all, its share of the pixel blends.
@fragment
fn fs_unblended(in: QuadFrag) -> @location(0) vec4<f32> {
    let sum = quad_color(in, part_of(in), BY_TEST);
    let alpha = sum.a * coverage(in, sum.a);
    if (alpha <= 0.0) {
        discard;
    }
    return vec4<f32>(sum.rgb / max(sum.a, 1e-6), alpha);
}

// The crosshair's inverting blend: the source colour is how far each channel is inverted.
@fragment
fn fs_invert(in: QuadFrag) -> @location(0) vec4<f32> {
    let rule = select(BY_COLOR, BY_TEST, (in.flags & TESTED) != 0u);
    let sum = quad_color(in, part_of(in), rule);
    let share = coverage(in, sum.a);
    if (sum.a * share <= 0.0) {
        discard;
    }
    return vec4<f32>(sum.rgb * share, 1.0);
}

// Fixed colours through a masked blend (the text selection).
@fragment
fn fs_flat(in: QuadFrag) -> @location(0) vec4<f32> {
    return part_of(in).color;
}

// ---- item models and their foil -------------------------------------------------------------

struct Ui { proj: mat4x4<f32> };
@group(0) @binding(0) var<uniform> ui: Ui;

// The model under the foil, whose own texture is bound where every batch's is.
@group(2) @binding(0) var base_tex: texture_2d<f32>;
@group(2) @binding(1) var base_samp: sampler;

struct ItemFrag {
    // The foil (and a foil drawn by the ordinary pipeline) replays the model at equal depth.
    @builtin(position) @invariant clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    // The texture rectangle of the model's triangle and of its other layer, and the model's
    // texture coordinates.
    @location(2) @interpolate(flat) rect: vec4<f32>,
    @location(3) @interpolate(flat) other: vec4<f32>,
    @location(4) base_uv: vec2<f32>,
};

@vertex
fn vs_item(
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) depth: f32,
    @location(4) rect: vec4<f32>,
    @location(5) other: vec4<f32>,
    @location(6) base_uv: vec2<f32>,
) -> ItemFrag {
    var out: ItemFrag;
    out.clip = ui.proj * vec4<f32>(pos, depth, 1.0);
    out.uv = uv;
    out.color = color;
    out.rect = rect;
    out.other = other;
    out.base_uv = base_uv;
    return out;
}

// The texel(s) of a model's face in a pixel, premultiplied. Where the texels lie along the pixels
// (a flat icon seen from the front, a map) it is their average; anywhere else (a block's tilted
// faces) the nearest, which the caller sampled, and whose derivatives `dx` and `dy` it took, before
// any branch.
fn face_texel(
    tex: texture_2d<f32>,
    nearest: vec4<f32>,
    uv: vec2<f32>,
    rect: vec4<f32>,
    dx: vec2<f32>,
    dy: vec2<f32>,
    rule: u32,
) -> vec4<f32> {
    let along = max(abs(dx.x), abs(dy.y));
    let across = max(abs(dx.y), abs(dy.x));
    if (min(along, across) > 0.004 * max(along, across)) {
        return contribution(nearest, 1.0, rule);
    }
    let size = vec2<f32>(textureDimensions(tex));
    let p = uv * size;
    // Model faces are inset by a thousandth of their texture; the whole texels are meant.
    let face = rect * vec4<f32>(size, size);
    let inset = max((face.zw - face.xy) * 0.004, vec2<f32>(TOLERANCE));
    let least = select(face.xy, round(face.xy), abs(face.xy - round(face.xy)) <= inset);
    let most = select(face.zw, round(face.zw), abs(face.zw - round(face.zw)) <= inset);
    let grown = (most - least) / max(face.zw - face.xy, vec2<f32>(1e-6));
    let middle = least + (p - face.xy) * grown;
    let half_ = (abs(dx) + abs(dy)) * grown * 0.5;
    let paint = Paint(vec4<f32>(1.0), vec4<f32>(0.0), 0, 0, rule);
    return average(
        tex,
        max(middle - half_, least),
        min(middle + half_, most),
        texels_between(least, most),
        paint,
    );
}

fn item_color(in: ItemFrag) -> vec4<f32> {
    let nearest = textureSample(ui_tex, ui_samp, in.uv);
    let p = in.uv * vec2<f32>(textureDimensions(ui_tex));
    let dx = dpdx(p);
    let dy = dpdy(p);
    if (in.uv.x < -32768.0) {
        return in.color;
    }
    let sum = face_texel(ui_tex, nearest, in.uv, in.rect, dx, dy, BY_ALPHA);
    return vec4<f32>(sum.rgb / max(sum.a, 1e-6), sum.a) * in.color;
}

@fragment
fn fs_item(in: ItemFrag) -> @location(0) vec4<f32> {
    return item_color(in);
}

@fragment
fn fs_item_tested(in: ItemFrag) -> @location(0) vec4<f32> {
    let color = item_color(in);
    if (color.a <= 0.1) {
        discard;
    }
    return color;
}

// The enchantment foil over a model: as much of it as there is model in the pixel. The blend
// squares the source colour, so its square root is applied.
@fragment
fn fs_foil(in: ItemFrag) -> @location(0) vec4<f32> {
    let foil = textureSample(ui_tex, ui_samp, in.uv) * in.color;
    let nearest = textureSample(base_tex, base_samp, in.base_uv);
    let p = in.base_uv * vec2<f32>(textureDimensions(base_tex));
    let dx = dpdx(p);
    let dy = dpdy(p);
    if (foil.a <= 0.1) {
        discard;
    }
    var share = face_texel(base_tex, nearest, in.base_uv, in.rect, dx, dy, BY_TEST).a;
    if (any(in.other != in.rect)) {
        // A model of two layers is there where either is.
        let grown = (in.other.zw - in.other.xy) / max(in.rect.zw - in.rect.xy, vec2<f32>(1e-6));
        let uv = in.other.xy + (in.base_uv - in.rect.xy) * grown;
        let at = vec2<i32>(floor(uv * vec2<f32>(textureDimensions(base_tex))));
        let layer = load(base_tex, at);
        let covered =
            face_texel(base_tex, layer, uv, in.other, dx * grown, dy * grown, BY_TEST).a;
        share = max(share, covered);
    }
    return vec4<f32>(foil.rgb * sqrt(share), foil.a);
}
