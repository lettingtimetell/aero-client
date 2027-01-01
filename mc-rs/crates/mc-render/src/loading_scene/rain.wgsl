// The rain garden (see rain.rs for the passes and the world file).
//
// Units are blocks; y is up; the viewer looks towards -z. Colours are linear light until the
// composite. Depth is reversed: NEAR / view depth.

const PI: f32 = 3.14159265;
const TAU: f32 = 6.28318531;

struct Frame {
    view_proj: mat4x4<f32>,
    mirror_view_proj: mat4x4<f32>,
    eye: vec4<f32>,      // w: seconds
    right: vec4<f32>,    // w: tangent of half the horizontal field of view
    up: vec4<f32>,       // w: the same, vertical
    fwd: vec4<f32>,      // w: the mirror plane's height
    size: vec4<f32>,     // the scene's size in pixels and its inverse
    out: vec4<f32>,      // the frame's size, the grain's frame number, NEAR
    extra: vec4<f32>,    // how many lamps, seed, the lightning, what the loose lamp lacks
    params: array<vec4<f32>, 16>,
    lamps: array<vec4<f32>, 48>,    // per lamp: position and power; facing and kind
};

@group(0) @binding(0) var<uniform> F: Frame;
@group(0) @binding(1) var blocks: texture_2d_array<f32>;
@group(0) @binding(2) var light_map: texture_2d<f32>;
@group(0) @binding(3) var noise: texture_2d<f32>;
@group(0) @binding(4) var cover: texture_2d<f32>;
@group(0) @binding(5) var samp: sampler;
@group(0) @binding(6) var samp_wrap: sampler;

@group(1) @binding(0) var src_a: texture_2d<f32>;
@group(1) @binding(1) var src_b: texture_2d<f32>;
@group(1) @binding(2) var depth_ms: texture_depth_multisampled_2d;

const CUT: u32 = 1u;
const WET: u32 = 2u;
const TWO_SIDED: u32 = 4u;
const LEAF: u32 = 8u;
const LAMP: u32 = 16u;
const WATER: u32 = 32u;
const FLOOR: u32 = 64u;
const MOB: u32 = 256u;
const GRASS: u32 = 512u;

// ------------------------------------------------------------------------------ the look

const SKY_LIGHT: vec3<f32> = vec3<f32>(0.40, 0.53, 0.82) * 0.56;
const LAMP_LIGHT: vec3<f32> = vec3<f32>(1.0, 0.44, 0.15) * 1.25;
const DOOR_LIGHT: vec3<f32> = vec3<f32>(1.0, 0.53, 0.21) * 0.72;
const HORIZON: vec3<f32> = vec3<f32>(0.29, 0.35, 0.57);
const ZENITH: vec3<f32> = vec3<f32>(0.15, 0.20, 0.38);
const EXPOSURE: f32 = 1.25;
// How many blocks of the ground one tile of the rings covers.
const RING_TILE: f32 = 2.6;

fn time() -> f32 {
    return F.eye.w;
}

// ------------------------------------------------------------------------------ small tools

fn pcg(v: u32) -> u32 {
    let s = v * 747796405u + 2891336453u;
    let w = ((s >> ((s >> 28u) + 4u)) ^ s) * 277803737u;
    return (w >> 22u) ^ w;
}

fn hash4(a: u32, b: u32) -> vec4<f32> {
    let x = pcg(a ^ pcg(b + 0x9e3779b9u));
    let y = pcg(x);
    let z = pcg(y);
    let w = pcg(z);
    return vec4<f32>(vec4<u32>(x, y, z, w) >> vec4<u32>(8u)) * (1.0 / 16777216.0);
}

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn sq(x: f32) -> f32 {
    return x * x;
}

// A tiling texture at `uv`, which moves by `dx` and `dy` per pixel. (Cheaper than a sample by gradient.)
fn tiled(t: texture_2d<f32>, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    let step_ = max(length(dx), length(dy)) * f32(textureDimensions(t).x);
    return textureSampleLevel(t, samp_wrap, uv, log2(max(step_, 1.0)));
}

// ------------------------------------------------------------------------------ slow events

// A far lightning's glow.
fn lightning() -> f32 {
    return F.extra.z;
}

// The light of the one lamp with a loose contact.
fn blink() -> f32 {
    return 1.0 - F.extra.w;
}

// ------------------------------------------------------------------------------ sky and mist

fn sky(dir: vec3<f32>) -> vec3<f32> {
    let h = max(dir.y, 0.0);
    var c = mix(HORIZON, ZENITH, smoothstep(0.0, 0.75, h));
    let p = dir.xz / (h + 0.22);
    let t = time();
    let n1 = textureSampleLevel(noise, samp_wrap, p * 0.035 + vec2<f32>(t * 0.0009, t * 0.0004), 1.0).r;
    let n2 = textureSampleLevel(noise, samp_wrap, p * 0.09 + vec2<f32>(t * 0.0017, 0.3), 1.0).g;
    c = c * (0.62 + 0.55 * n1 + 0.22 * n2);
    // The lightning sits behind the trees, left of the stair's axis.
    let l = lightning();
    let side = exp(-sq((dir.x + 0.28) * 2.2)) * exp(-h * 1.6);
    return c + vec3<f32>(0.62, 0.62, 1.0) * l * (0.35 + 1.1 * side) * (0.6 + 0.7 * n1);
}

// How much of the far mist lies between the eye and a point `dist` away.
fn mist_amount(dist: f32, y: f32) -> f32 {
    let d = dist / (46.0 + 14.0 * clamp(y / 14.0, 0.0, 1.0));
    return 1.0 - exp(-pow(max(d, 0.0), 2.0));
}

fn mist_colour(dir: vec3<f32>) -> vec3<f32> {
    let l = lightning();
    return mix(HORIZON, ZENITH, 0.25 + 0.3 * clamp(dir.y, 0.0, 1.0)) * (0.62 + l * 0.55);
}

// ------------------------------------------------------------------------------ rain cover

// The height the rain stops at above (x, z).
fn cover_height(xz: vec2<f32>) -> f32 {
    let p = F.params[4];
    return textureSampleLevel(cover, samp, (xz - p.xy) / p.zw, 0.0).r * 31.875 - 8.0;
}

// 1 where rain reaches the point, 0 under a roof, with a soft edge.
fn rained(p: vec3<f32>) -> f32 {
    return 1.0 - smoothstep(0.1, 0.6, cover_height(p.xz) - p.y);
}

// ------------------------------------------------------------------------------ full screen stages

struct FullOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

fn full(i: u32) -> FullOut {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var out: FullOut;
    out.pos = vec4<f32>(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
    out.uv = p;
    return out;
}

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> FullOut {
    return full(i);
}

// The sky, at infinity.
@vertex
fn vs_sky(@builtin(vertex_index) i: u32) -> FullOut {
    return full(i);
}

fn view_dir(uv: vec2<f32>) -> vec3<f32> {
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    return normalize(F.fwd.xyz + F.right.xyz * (ndc.x * F.right.w) + F.up.xyz * (ndc.y * F.up.w));
}

@fragment
fn fs_sky(in: FullOut) -> @location(0) vec4<f32> {
    return vec4<f32>(sky(view_dir(in.uv)), 1.0);
}

// Its alpha is a distance, as everywhere in the mirror image.
@fragment
fn fs_mirror_sky(in: FullOut) -> @location(0) vec4<f32> {
    let d = view_dir(in.uv);
    return vec4<f32>(sky(vec3<f32>(d.x, -d.y, d.z)), 90.0);
}

@fragment
fn fs_box(in: FullOut) -> @location(0) vec4<f32> {
    let px = 0.5 / vec2<f32>(textureDimensions(src_a));
    var c = textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(-1.0, -1.0), 0.0);
    c = c + textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(1.0, -1.0), 0.0);
    c = c + textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(-1.0, 1.0), 0.0);
    c = c + textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(1.0, 1.0), 0.0);
    return c * 0.25;
}

// ------------------------------------------------------------------------------ the rings

struct RingOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) at: vec2<f32>,                          // from the ring's centre, in blocks
    @location(1) @interpolate(flat) ring: vec3<f32>,     // radius, width, strength
};

// Four copies of every ring, so that one that crosses the tile's edge comes in at the other side.
@vertex
fn vs_ripple(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> RingOut {
    let id = ii >> 2u;
    let life = 0.85 + 0.35 * hash4(id, 3u).x;
    let age = time() / life + hash4(id, 4u).x * 7.0;
    let k = floor(age);
    let a = age - k;
    let h = hash4(id, u32(k) + 11u);
    var c = h.xy;
    if (ii & 1u) != 0u {
        c.x = c.x + select(1.0, -1.0, c.x > 0.5);
    }
    if (ii & 2u) != 0u {
        c.y = c.y + select(1.0, -1.0, c.y > 0.5);
    }
    let big = 0.45 + 0.55 * h.z * h.z;
    let radius = a * life * 0.26 * (0.7 + 0.3 * big);
    let width = 0.012 + 0.010 * a;
    let reach = radius + width * 2.6;
    let corner = vec2<f32>(f32(vi >> 1u), f32(vi & 1u)) * 2.0 - 1.0;
    var out: RingOut;
    out.at = corner * reach;
    out.ring = vec3<f32>(radius, width, big * sq(1.0 - a) * smoothstep(0.0, 0.06, a));
    let p = (c + corner * reach / RING_TILE) * 2.0 - 1.0;
    let near = all(abs(c - 0.5) < vec2<f32>(0.5 + reach / RING_TILE));
    out.pos = select(vec4<f32>(3.0, 3.0, 0.0, 1.0), vec4<f32>(p.x, -p.y, 0.0, 1.0), near);
    return out;
}

// The slope of the water around the drop: a short packet of waves on the ring.
@fragment
fn fs_ripple(in: RingOut) -> @location(0) vec4<f32> {
    let d = length(in.at);
    let x = (d - in.ring.x) / in.ring.y;
    let s = sin(x * 2.4) * exp(-x * x * 0.6) * in.ring.z;
    let dir = in.at / max(d, 1e-4);
    return vec4<f32>(dir * s, 0.0, 0.0);
}

// The slope of rain-struck water at a point, from two layers of the rings.
fn rings(xz: vec2<f32>, dx: vec2<f32>, dz: vec2<f32>) -> vec2<f32> {
    let k = 1.0 / RING_TILE;
    let a = tiled(src_b, xz * k, dx * k, dz * k).xy;
    let m = mat2x2<f32>(0.8, 0.6, -0.6, 0.8);
    let q = m * xz * 0.77 * k + vec2<f32>(0.37, 0.11);
    let b = tiled(src_b, q, m * dx * k * 0.77, m * dz * k * 0.77).xy;
    return a + (transpose(m) * b) * 0.8;
}

// ------------------------------------------------------------------------------ the world's quads

struct QuadIn {
    @location(0) p: vec4<i32>,       // corner in 1/256 blocks; bone
    @location(1) u: vec4<i32>,       // edge along the texture's u; sway at the two ends of v
    @location(2) v: vec4<i32>,       // edge along v; flags
    @location(3) uv: vec4<u32>,      // texels
    @location(4) tex: vec4<u32>,     // layer, tint, light tile size
    @location(5) tile: vec2<u32>,    // light tile origin
    @location(6) near: vec4<u32>,    // the nearest lamps, 255 = none
    @location(7) spare: vec4<u32>,
};

struct QuadOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) uv: vec2<f32>,
    // Read inside the quad even where its edge only touches the pixel: next to its own light lies another's.
    @location(2) @interpolate(perspective, centroid) light: vec2<f32>,
    @location(3) @interpolate(flat) normal: vec4<f32>,   // w: a random number of the quad's own
    @location(4) @interpolate(flat) info: vec4<u32>,     // layer, tint, flags, near lamps
};

fn wind(p: vec3<f32>) -> vec3<f32> {
    let t = time();
    let gust = 0.55 + 0.45 * sin(t * 0.31 + p.x * 0.11) * sin(t * 0.17 + p.z * 0.09 + 1.3);
    let a = sin(t * 1.35 + p.x * 0.9 + p.z * 0.6 + p.y * 0.4);
    let b = sin(t * 2.1 + p.z * 1.1 - p.x * 0.5);
    return vec3<f32>(a * 0.8 + b * 0.3, -0.18 * abs(a), b * 0.6 + a * 0.2) * gust;
}

// A drop strikes a blade now and then: it dips and swings back.
fn nod(id: vec4<i32>) -> vec3<f32> {
    let key = u32(id.y + 32768) * 65536u + u32((id.x >> 5u) + (id.z >> 5u) * 37 + 32768);
    let h = hash4(key, 61u);
    let s = time() / (1.6 + 2.6 * h.x) + h.y;
    let k = floor(s);
    let g = hash4(key, u32(k) + 62u);
    let x = (s - k) * (1.6 + 2.6 * h.x);
    let a = sin(x * 17.0) * exp(-x * 4.2);
    return vec3<f32>((g.x - 0.5) * a, -0.45 * max(a, 0.0), (g.y - 0.5) * a);
}

fn turn(p: vec3<f32>, axis: vec3<f32>, a: f32) -> vec3<f32> {
    let c = cos(a);
    return p * c + cross(axis, p) * sin(a) + axis * dot(axis, p) * (1.0 - c);
}

// Eased steps between random targets that change every `period` seconds.
fn wander(period: f32, salt: u32, ease: f32) -> f32 {
    let s = time() / period;
    let k = floor(s);
    let a = hash4(u32(k), salt).x;
    let b = hash4(u32(k) + 1u, salt).x;
    return mix(a, b, smoothstep(0.0, ease, s - k)) * 2.0 - 1.0;
}

fn bone_motion(bone: i32, p: vec3<f32>) -> vec3<f32> {
    if bone == 1 {
        // The wolf's head: it looks around slowly and sometimes tilts, as a curious wolf does.
        let pivot = F.params[8].xyz;
        let yaw = F.params[8].w;
        let ahead = vec3<f32>(sin(yaw), 0.0, -cos(yaw));
        var q = p - pivot;
        q = turn(q, vec3<f32>(0.0, 1.0, 0.0), wander(6.5, 401u, 0.12) * 0.42);
        let tilt = max(wander(9.0, 402u, 0.07) - 0.45, 0.0) * 0.7;
        q = turn(q, ahead, tilt);
        return q + pivot;
    }
    if bone == 2 {
        // Its tail sweeps the ground in short bursts.
        let pivot = F.params[10].xyz;
        let go = smoothstep(0.15, 0.6, wander(5.0, 403u, 0.2));
        let a = sin(time() * 7.0) * 0.30 * go + sin(time() * 0.9) * 0.06;
        return turn(p - pivot, vec3<f32>(0.0, 1.0, 0.0), a) + pivot;
    }
    if bone == 3 {
        // A lily pad on the pool.
        let t = time();
        let ph = floor(p.x) * 1.7 + floor(p.z) * 2.3;
        return p + vec3<f32>(sin(t * 0.4 + ph) * 0.03, sin(t * 1.1 + ph) * 0.012, cos(t * 0.33 + ph) * 0.03);
    }
    return p;
}

fn quad(q: QuadIn, vi: u32, mirror: bool) -> QuadOut {
    let c = vec2<f32>(f32(vi >> 1u), f32(vi & 1u));
    let u = vec3<f32>(q.u.xyz) / 256.0;
    let v = vec3<f32>(q.v.xyz) / 256.0;
    var p = vec3<f32>(q.p.xyz) / 256.0 + u * c.x + v * c.y;
    let flags = u32(q.v.w & 0xffff);
    let n = normalize(cross(v, u));
    var eye = F.eye.xyz;
    if mirror {
        eye.y = 2.0 * F.fwd.w - eye.y;
    }
    var out: QuadOut;
    if q.p.w != 0 {
        p = bone_motion(q.p.w, p);
    }
    let sway = u32(q.u.w & 0xffff);
    if sway != 0u {
        let amount = mix(f32(sway & 255u), f32(sway >> 8u), c.y) / 255.0 * 0.11;
        p = p + wind(p) * amount;
        p = p + nod(q.p) * (amount * 1.3);
    }
    out.world = p;
    if mirror {
        out.pos = F.mirror_view_proj * vec4<f32>(p, 1.0);
    } else {
        out.pos = F.view_proj * vec4<f32>(p, 1.0);
    }
    if (flags & (TWO_SIDED | MOB)) == 0u && dot(eye - p, n) <= 0.0 {
        out.pos = vec4<f32>(3.0, 3.0, 0.0, 1.0);
    }
    let texels = select(16.0, 64.0, (flags & MOB) != 0u);
    out.uv = mix(vec2<f32>(q.uv.xy), vec2<f32>(q.uv.zw), c) / texels;
    let size = vec2<f32>(q.tex.zw);
    out.light = (vec2<f32>(q.tile) + 0.5 + c * (size - 1.0)) / vec2<f32>(textureDimensions(light_map));
    out.normal = vec4<f32>(n, hash4(u32(q.p.x + 32768) * 65536u + u32(q.p.z + 32768), u32(q.p.y + 32768)).x);
    out.info = vec4<u32>(q.tex.x, q.tex.y, flags,
        q.near.x | (q.near.y << 8u) | (q.near.z << 16u) | (q.near.w << 24u));
    return out;
}

@vertex
fn vs_quad(q: QuadIn, @builtin(vertex_index) vi: u32) -> QuadOut {
    return quad(q, vi, false);
}

@vertex
fn vs_mirror(q: QuadIn, @builtin(vertex_index) vi: u32) -> QuadOut {
    return quad(q, vi, true);
}

fn tint(i: u32) -> vec3<f32> {
    switch i {
        case 1u: { return vec3<f32>(0.107, 0.319, 0.060); }
        case 2u: { return vec3<f32>(0.133, 0.296, 0.073); }
        case 3u: { return vec3<f32>(0.078, 0.214, 0.060); }
        case 4u: { return vec3<f32>(0.147, 0.554, 0.078); }
        case 5u: { return vec3<f32>(0.119, 0.342, 0.073); }
        case 6u: { return vec3<f32>(0.040, 0.214, 0.064); }
        case 7u: { return vec3<f32>(0.448, 0.014, 0.010); }
        case 8u: { return vec3<f32>(0.87, 0.83, 0.92); }
        default: { return vec3<f32>(1.0); }
    }
}

// A block texture's colour with crisp, anti-aliased texel edges.
fn texel(uv: vec2<f32>, layer: u32, zoom: f32) -> vec4<f32> {
    let dx = dpdx(uv);
    let dy = dpdy(uv);
    let t = uv * zoom;
    let fw = max(abs(dx) + abs(dy), vec2<f32>(1e-6)) * zoom;
    let seam = floor(t + 0.5);
    // A block's texels are four of the layer's wide, an entity's one.
    let half_ = zoom / 128.0;
    let q = (seam + clamp((t - seam) * 2.0 * half_ / fw, vec2<f32>(-half_), vec2<f32>(half_))) / zoom;
    // Far away the smaller levels do the filtering.
    let far = clamp(max(fw.x, fw.y) * 2.0 - 0.6, 0.0, 1.0);
    let level = log2(max(max(length(dx), length(dy)) * 64.0, 1.0));
    return textureSampleLevel(blocks, samp_wrap, mix(q, uv, far), layer, level);
}

struct Light {
    sky: f32,
    lamps: f32,
    door: f32,
};

fn baked(uv: vec2<f32>) -> Light {
    let l = textureSampleLevel(light_map, samp, uv, 0.0);
    let s = l * l * F.params[5];
    var out: Light;
    out.sky = s.r;
    // Close to a lamp the film would burn out.
    let lit = s.g + s.a * blink();
    out.lamps = lit / (1.0 + lit * 0.11);
    out.door = s.b;
    return out;
}

fn irradiance(l: Light) -> vec3<f32> {
    return SKY_LIGHT * (l.sky * (1.0 + 1.6 * lightning())) + LAMP_LIGHT * l.lamps + DOOR_LIGHT * l.door;
}

// The same for grass and leaves, whose green would turn to lime in the lamps' orange.
fn on_green(l: Light) -> vec3<f32> {
    var warm = l;
    warm.lamps = 0.0;
    return irradiance(warm) + LAMP_LIGHT * vec3<f32>(1.15, 0.72, 1.3) * l.lamps * 0.9;
}

// The lamps' highlights on something wet: the four nearest lamps, dimmed where the light map says
// their light does not arrive.
fn lamp_glints(p: vec3<f32>, n: vec3<f32>, v: vec3<f32>, near: u32, gloss: f32, arrives: f32) -> vec3<f32> {
    var sum = 0.0;
    for (var i = 0u; i < 4u; i = i + 1u) {
        let k = (near >> (i * 8u)) & 255u;
        if k == 255u {
            break;
        }
        let a = F.lamps[k * 2u];
        let b = F.lamps[k * 2u + 1u];
        let to = a.xyz - p;
        let d2 = dot(to, to);
        let l = to / sqrt(d2);
        let h = normalize(l + v);
        let front = select(clamp(dot(-l, b.xyz) * 1.5 + 0.35, 0.0, 1.0), 1.0, dot(b.xyz, b.xyz) < 0.5);
        let s = pow(max(dot(n, h), 0.0), gloss) * (gloss + 8.0) * 0.04;
        sum = sum + s * a.w * front / (d2 + 0.25) * max(dot(n, l), 0.0);
    }
    return LAMP_LIGHT * (sum * smoothstep(0.0, 0.12, arrives));
}

// What the mirror image shows along the reflected ray that leaves `p` with normal `n`. The image was
// made for the lawn's plane; for other heights the ray's end point is looked up in it, which is close
// enough for wet stone.
fn mirrored(p: vec3<f32>, n: vec3<f32>, v: vec3<f32>, reach: f32, lod: f32) -> vec4<f32> {
    var r = reflect(-v, n);
    r.y = max(r.y, 0.03);
    let c = F.mirror_view_proj * vec4<f32>(p + r * reach, 1.0);
    let uv = c.xy / max(c.w, 0.05) * vec2<f32>(0.5, -0.5) + 0.5;
    return textureSampleLevel(src_a, samp, uv, lod);
}

// How far the reflected ray travels before it meets something.
fn reach_of(p: vec3<f32>, v: vec3<f32>) -> f32 {
    let m = mirrored(p, vec3<f32>(0.0, 1.0, 0.0), v, 3.0, 2.0);
    let far = clamp(m.a - distance(p, F.eye.xyz), 0.25, 30.0);
    let m2 = mirrored(p, vec3<f32>(0.0, 1.0, 0.0), v, far, 2.0);
    return clamp(m2.a - distance(p, F.eye.xyz), 0.25, 30.0);
}

fn fresnel(c: f32) -> f32 {
    return 0.05 + 0.95 * pow(1.0 - clamp(c, 0.0, 1.0), 3.2);
}

// The mirror image in water struck by rain. The waves too small to see draw every light out towards
// the viewer, the more the further away.
fn ringed(p: vec3<f32>, n: vec3<f32>, away: vec3<f32>, v: vec3<f32>, reach: f32, dist: f32, r: vec2<f32>) -> vec3<f32> {
    let lod = clamp(log2(dist * 0.22), 0.3, 2.2) + 2.4 * min(length(r), 0.7);
    let k = 0.012 + 0.0042 * dist;
    var c = mirrored(p, n, v, reach, lod).rgb * 0.4;
    c = c + mirrored(p, normalize(n + away * k), v, reach, lod).rgb * 0.3;
    c = c + mirrored(p, normalize(n - away * k), v, reach, lod).rgb * 0.3;
    return c;
}

// ---- wet ground: stone and lawn darkened by water, with puddles in the hollows

// How deep in one of the lawn's puddles a point is: 1 at the middle, 0 at the rim.
fn hollow(xz: vec2<f32>) -> f32 {
    var h = -9.0;
    for (var i = 12; i < 16; i = i + 1) {
        let p = F.params[i];
        h = max(h, 1.0 - length((xz - p.xy) / p.zw));
    }
    return h;
}

fn puddles(xz: vec2<f32>, dx: vec2<f32>, dz: vec2<f32>) -> f32 {
    let a = tiled(noise, xz * 0.043 + vec2<f32>(0.13, 0.42), dx * 0.043, dz * 0.043).r;
    let b = tiled(noise, xz * 0.17, dx * 0.17, dz * 0.17).g;
    return a * 0.72 + b * 0.28;
}

fn paving(p: vec3<f32>, albedo: vec3<f32>, v: vec3<f32>, l: Light, near: u32, flags: u32,
    dx: vec2<f32>, dz: vec2<f32>) -> vec3<f32> {
    let wet = rained(p);
    let dist = distance(p, F.eye.xyz);
    let floor_ = (flags & FLOOR) != 0u;
    let grass = (flags & GRASS) != 0u;
    let grain = luma(albedo);
    // Water gathers along the roof's dripping edge.
    let roof = F.params[6];
    let edge = exp(-sq((p.z - F.params[7].x) * 1.7)) * select(0.0, 1.0, floor_ && p.x > roof.x && p.x < roof.y);
    var level = puddles(p.xz, dx, dz) + 0.10 * edge + 0.05 * (wet - 0.6) - 0.05 * (1.0 - grain * 2.0);
    level = level + clamp(hollow(p.xz), -0.12, 0.5) * 0.45;
    var turf = 1.0;
    if grass {
        // Every texel is a tuft of its own height: lighter on top, and the wet pulls whole patches darker.
        turf = 0.62 + 2.9 * grain + 0.55 * (puddles(p.xz * 1.7 + 0.31, dx * 1.7, dz * 1.7) - 0.5);
        // The blades' tips stand out of the water, texel by texel.
        level = level - 0.045 + 0.06 * (0.13 - grain) / 0.13;
    }
    if !floor_ {
        level = level - 0.06;
    }
    // Only the lawn, the path and the treads are level enough to hold it.
    let on_stair = p.x > F.params[11].x && p.x < F.params[11].y;
    let holds = select(select(0.0, 0.7, on_stair), 1.0, floor_ && p.y < 0.5);
    let pool = smoothstep(0.475, 0.535, level) * holds;
    let damp = max(0.6, wet);
    let fine = tiled(noise, p.xz * 0.61, dx * 0.61, dz * 0.61).rg - 0.5;
    // From afar the rings melt into a rough surface; drawn as they are they would only crawl.
    // The wind carries drops under the edge of the roof too: no puddle lies still.
    let struck = max(wet, 0.8 * smoothstep(-0.1, 0.3, hollow(p.xz)));
    let r = rings(p.xz, dx * 1.6, dz * 1.6) * (1.7 * struck / (1.0 + sq(dist * 0.10)));
    let n_wet = normalize(vec3<f32>(fine.x * 0.09 + r.x * 0.02, 1.0, fine.y * 0.09 + r.y * 0.02));
    let n_pool = normalize(vec3<f32>(r.x * 0.12 + fine.x * 0.006, 1.0, r.y * 0.12 + fine.y * 0.006));
    let e = select(irradiance(l), on_green(l), grass);
    let c = max(v.y, 0.02);
    let f = fresnel(c);

    let away = vec3<f32>(v.x, 0.0, v.z) / max(length(v.xz), 0.05);
    let reach = reach_of(p, v);
    var out = vec3<f32>(0.0);
    if pool < 0.999 {
        // Wet stone: a rough mirror, drawn out towards the viewer.
        var rough = mirrored(p, normalize(n_wet - away * 0.09), v, reach, 3.0).rgb * 0.5
            + mirrored(p, normalize(n_wet + away * 0.09), v, reach, 3.0).rgb * 0.5;
        // The mirror image was made at the lawn's height; the tops of walls would find themselves in it.
        if !on_stair {
            let sky_ = HORIZON * (0.13 + 0.55 * level * f + lightning());
            rough = mix(rough, sky_, smoothstep(0.2, 0.5, p.y));
        }
        let stone = albedo * turf * mix(1.0, select(0.50, 0.92, grass), damp) * e;
        let sheen = select((f * 0.95 + 0.03) * (0.55 + 1.2 * grain), f * 0.16 * (0.3 + 5.0 * grain), grass);
        out = stone * (1.0 - f * 0.7 * select(1.0, 0.3, grass)) + rough * sheen * damp;
        out = out + lamp_glints(p, n_wet, v, near, 34.0, l.lamps) * select(0.10, 0.03, grass) * damp;
    }
    if pool > 0.001 {
        // Puddles: a clear mirror over dark ground.
        let clear = ringed(p, n_pool, away, v, reach, dist, r);
        let under = albedo * select(0.30, 0.40, grass) * e;
        // A ring's near side looks up at the sky, its far side down into the dark.
        let facet = 1.0 + clamp(dot(r, away.xz) * 1.6, -0.5, 1.1);
        let water = under * (1.0 - f) + clear * (f * 1.05 + 0.02) * facet;
        out = mix(out, water, pool);
    }
    return out;
}

// The pool in the garden: dark, deep, struck by rain.
fn pond(p: vec3<f32>, v: vec3<f32>, l: Light, dx: vec2<f32>, dz: vec2<f32>) -> vec3<f32> {
    let t = time();
    let a = tiled(noise, p.xz * 0.11 + vec2<f32>(t * 0.008, t * 0.005), dx * 0.11, dz * 0.11).rg - 0.5;
    let dist = distance(p, F.eye.xyz);
    let r = rings(p.xz, dx * 2.0, dz * 2.0) * (mix(0.65, 1.0, rained(p)) / (1.0 + sq(dist * 0.055)));
    let n = normalize(vec3<f32>(a.x * 0.07 + r.x * 0.12, 1.0, a.y * 0.07 + r.y * 0.12));
    let f = fresnel(max(dot(n, v), 0.02));
    let reach = reach_of(p, v);
    let away = vec3<f32>(v.x, 0.0, v.z) / max(length(v.xz), 0.05);
    // The rings' near sides look up at the sky, their far sides down into the dark.
    let m = ringed(p, n, away, v, reach, dist, r) * (0.80 + clamp(dot(r, away.xz) * 2.2, -0.6, 1.2));
    let deep = vec3<f32>(0.010, 0.020, 0.022) * (0.4 + irradiance(l));
    return deep + m * f * vec3<f32>(0.62, 0.74, 0.74);
}

// Drops that rest on a leaf or a blade, `at` in texels.
fn droplets(at: vec2<f32>, seed: f32, dist: f32) -> f32 {
    let g = at * 1.25;
    let c = floor(g);
    let h = hash4(u32(c.x + 64.0) + u32(c.y + 64.0) * 256u, u32(seed * 65535.0));
    let q = g - c - (0.3 + 0.4 * h.yz);
    let r = 0.10 + 0.17 * h.w;
    let d = length(q) / r;
    return step(0.76, h.x) * (1.0 - smoothstep(0.55, 1.0, d)) * (0.55 + 0.9 * clamp(-(q.x + q.y) / r, 0.0, 1.0))
        * smoothstep(11.0, 6.0, dist);
}

struct Surface {
    colour: vec3<f32>,
    alpha: f32,
};

fn surface(in: QuadOut, mirror: bool) -> Surface {
    let flags = in.info.z;
    let mob = (flags & MOB) != 0u;
    var tex = texel(in.uv, in.info.x, select(16.0, 64.0, mob));
    // Sharpened coverage for leaves, with a little more of it on the small levels.
    let lod = max(log2(max(length(dpdx(in.uv)), length(dpdy(in.uv))) * 64.0), 0.0);
    let a = tex.a * (1.0 + 0.14 * lod);
    let alpha = clamp((a - 0.5) / max(fwidth(a), 0.02) + 0.5, 0.0, 1.0);
    let dx = dpdx(in.world.xz);
    let dz = dpdy(in.world.xz);
    // Nothing of a leaf's holes shows, nor of what the mirror hides.
    if (alpha < 0.02 && (flags & CUT) != 0u) || (mirror && under_mirror(in.world)) {
        return Surface(vec3<f32>(0.0), 0.0);
    }
    let to_eye = F.eye.xyz * select(vec3<f32>(1.0), vec3<f32>(1.0, -1.0, 1.0), mirror) - in.world;
    let dist = length(to_eye);
    let v = to_eye / dist;
    let l = baked(in.light);
    let n = in.normal.xyz;
    var albedo = tex.rgb * tint(in.info.y);
    var c: vec3<f32>;
    if (flags & LAMP) != 0u {
        let on = select(1.0, blink(), (in.info.w & 255u) != 255u && F.lamps[(in.info.w & 255u) * 2u + 1u].w == 1.0);
        c = (tex.rgb * 1.25 + 0.16) * vec3<f32>(1.0, 0.62, 0.29) * 5.2 * on;
    } else if (flags & WATER) != 0u && !mirror {
        c = pond(in.world, v, l, dx, dz);
    } else if (flags & WET) != 0u && n.y > 0.9 && !mirror {
        c = paving(in.world, albedo, v, l, in.info.w, flags, dx, dz);
    } else {
        let e = irradiance(l);
        if (flags & LEAF) != 0u {
            // Wet leaves: single texels catch the sky.
            var shine = 0.0;
            if dist < 20.0 {
                let g = hash4(u32(in.uv.x * 16.0) + u32(in.uv.y * 16.0) * 16u, u32(in.normal.w * 65535.0)).x;
                shine = smoothstep(0.80, 0.98, g) * smoothstep(20.0, 6.0, dist);
            }
            albedo = albedo * mix(0.30, 1.0, tex.a);
            // Petals are lighter than any leaf: they get less.
            let share = select(1.35, 0.85, in.info.y == 0u);
            c = albedo * (on_green(l) * share + SKY_LIGHT * 0.05) + SKY_LIGHT * l.sky * shine * 0.16 + LAMP_LIGHT * l.lamps * shine * 0.10;
            if dist < 11.0 {
                let drop = droplets(in.uv * 16.0, in.normal.w, dist) * tex.a;
                c = c + (SKY_LIGHT * (l.sky * 0.8) + LAMP_LIGHT * l.lamps * 0.8) * drop;
            }
        } else {
            // Water runs down the walls in streaks: darker, glossier.
            let along = dot(in.world, vec3<f32>(1.0, 0.0, 1.0));
            let streak = textureSampleLevel(noise, samp_wrap, vec2<f32>(along * 0.21, in.world.y * 0.013), 1.0).r;
            let film = textureSampleLevel(noise, samp_wrap,
                vec2<f32>(along * 0.55, in.world.y * 0.07 + time() * 0.03), 0.0).rg - 0.5;
            let out_side = smoothstep(0.05, 0.35, l.sky) * select(1.0, 0.0, mob);
            let run = smoothstep(0.40, 0.62, streak) * out_side;
            c = albedo * e * (1.0 - 0.34 * run);
            if !mirror && !mob {
                let nn = normalize(n + (vec3<f32>(film.x, 0.0, film.x) * (1.0 - abs(n)) + vec3<f32>(0.0, film.y, 0.0)) * 0.5);
                c = c + lamp_glints(in.world, nn, v, in.info.w, 22.0, l.lamps) * (0.05 + 0.12 * run);
                c = c + mist_colour(n) * (pow(1.0 - max(dot(n, v), 0.0), 4.0) * 0.16 * run);
            }
        }
    }
    let far = mist_amount(dist, in.world.y);
    c = mix(c, mist_colour(-v), select(far, far * 0.35, (flags & LAMP) != 0u));
    var out: Surface;
    out.colour = min(c, vec3<f32>(24.0));
    out.alpha = alpha;
    return out;
}

@fragment
fn fs_solid(in: QuadOut) -> @location(0) vec4<f32> {
    return vec4<f32>(surface(in, false).colour, 1.0);
}

@fragment
fn fs_cut(in: QuadOut) -> @location(0) vec4<f32> {
    let s = surface(in, false);
    if s.alpha < 0.02 {
        discard;
    }
    return vec4<f32>(s.colour, s.alpha);
}

// What lies under the mirror and would stand between it and the mirrored eye: the lawn's own ground,
// and everything below the pool.
fn under_mirror(p: vec3<f32>) -> bool {
    let lawn = p.x > -3.05 && (p.z > -2.0 || p.x > -1.05);
    return p.y < select(F.params[9].x, F.fwd.w, lawn) - 0.01;
}

@fragment
fn fs_mirror(in: QuadOut) -> @location(0) vec4<f32> {
    let s = surface(in, true);
    if under_mirror(in.world) {
        discard;
    }
    let eye = F.eye.xyz * vec3<f32>(1.0, -1.0, 1.0) + vec3<f32>(0.0, 2.0 * F.fwd.w, 0.0);
    return vec4<f32>(s.colour, distance(in.world, eye));
}

@fragment
fn fs_mirror_cut(in: QuadOut) -> @location(0) vec4<f32> {
    let s = surface(in, true);
    if under_mirror(in.world) || s.alpha < 0.5 {
        discard;
    }
    let eye = F.eye.xyz * vec3<f32>(1.0, -1.0, 1.0) + vec3<f32>(0.0, 2.0 * F.fwd.w, 0.0);
    return vec4<f32>(s.colour, distance(in.world, eye));
}

// ------------------------------------------------------------------------------ mist and glow

fn view_depth(px: vec2<i32>) -> f32 {
    let size = vec2<i32>(textureDimensions(depth_ms));
    let d = textureLoad(depth_ms, clamp(px, vec2<i32>(0), size - 1), 0);
    return min(F.out.w / max(d, 1e-5), 400.0);
}

// The light a lamp scatters in the damp air along a ray: the integral of 1 / (r^2 + soft)^2, a halo
// that stays close to the lamp, and a little of the wider 1 / (r^2 + soft).
fn glow(o: vec3<f32>, d: vec3<f32>, reach: f32, lamp: vec3<f32>, soft: f32) -> f32 {
    let q = o - lamp;
    let b = dot(q, d);
    let h2 = max(dot(q, q) - b * b, 0.0) + soft;
    let h = sqrt(h2);
    let e = reach + b;
    let turn_ = atan(e / h) - atan(b / h);
    let tight = (e / (e * e + h2) - b / (b * b + h2) + turn_ / h) / (2.0 * h2);
    return tight * 0.10 + turn_ / h * 0.05;
}

@fragment
fn fs_haze(in: FullOut) -> @location(0) vec4<f32> {
    let px = vec2<i32>(in.uv * F.size.xy);
    let z = view_depth(px);
    let d = view_dir(in.uv);
    let reach = min(z / max(dot(d, F.fwd.xyz), 0.1), 90.0);
    let o = F.eye.xyz;
    var warm = 0.0;
    let count = u32(F.extra.x);
    for (var i = 0u; i < count; i = i + 1u) {
        let a = F.lamps[i * 2u];
        let b = F.lamps[i * 2u + 1u];
        var power = a.w * select(1.0, blink(), b.w == 1.0);
        var soft = 0.06;
        if b.w == 2.0 {
            power = power * 0.55;
            soft = 1.2;
        }
        warm = warm + glow(o, d, reach, a.xyz + b.xyz * 0.15, soft) * power;
    }
    // Mist drifting through the garden and between the trees, thickest near the ground.
    let t = time();
    var through = 1.0;
    var veil = 0.0;
    let jitter = fract(52.9829189 * fract(dot(floor(in.pos.xy), vec2<f32>(0.06711056, 0.00583715))));
    var last = 5.0;
    for (var i = 0; i < 9; i = i + 1) {
        let s = 5.0 * pow(11.0, (f32(i) + jitter) / 9.0);
        if s > reach {
            break;
        }
        let p = o + d * s;
        let n1 = textureSampleLevel(noise, samp_wrap, p.xz * 0.021 + vec2<f32>(t * 0.0042, t * 0.0011), 1.0).r;
        let n2 = textureSampleLevel(noise, samp_wrap, p.xz * 0.047 + vec2<f32>(-t * 0.0061, p.y * 0.05), 1.0).g;
        let n = smoothstep(0.42, 0.78, n1 * 0.62 + n2 * 0.38);
        let low = exp(-max(p.y + 0.6, 0.0) * 0.32) + 0.65 * exp(-sq((p.y - 9.0) * 0.28)) * step(p.z, -16.0);
        let open = smoothstep(0.3, -0.5, cover_height(p.xz) - 3.9) * 0.6 + 0.4;
        let density = n * low * 0.022 * open;
        let part = 1.0 - exp(-density * (s - last));
        veil = veil + through * part;
        through = through * (1.0 - part);
        last = s;
    }
    let c = LAMP_LIGHT * warm * 0.030 + mist_colour(d) * veil * 0.95;
    return vec4<f32>(c, through);
}

// The scene with the mist in front of it. The mist was made at a quarter of the size: take, of the
// four texels around, the ones at the pixel's own depth.
@fragment
fn fs_merge(in: FullOut) -> @location(0) vec4<f32> {
    let scene = textureSampleLevel(src_a, samp, in.uv, 0.0).rgb;
    let size = vec2<f32>(textureDimensions(src_b));
    let z = view_depth(vec2<i32>(in.pos.xy));
    let p = in.uv * size - 0.5;
    let base = floor(p);
    let f = p - base;
    var sum = vec4<f32>(0.0);
    var weight = 0.0;
    for (var i = 0; i < 4; i = i + 1) {
        let o = vec2<f32>(f32(i & 1), f32(i >> 1));
        let cell = clamp(base + o, vec2<f32>(0.0), size - 1.0);
        let zc = view_depth(vec2<i32>((cell + 0.5) / size * F.size.xy));
        let w = abs(1.0 - o.x - f.x) * abs(1.0 - o.y - f.y);
        let k = (w + 0.001) / (1.0 + sq((zc - z) / (0.06 * z + 0.05)));
        sum = sum + textureLoad(src_b, vec2<i32>(cell), 0) * k;
        weight = weight + k;
    }
    let haze = sum / max(weight, 1e-6);
    return vec4<f32>(scene * haze.a + haze.rgb, 1.0);
}

// ------------------------------------------------------------------------------ things in the air

// The light falling on a drop at `p`: the sky's and the lamps'.
fn air_light(p: vec3<f32>) -> vec3<f32> {
    var warm = 0.0;
    let count = u32(F.extra.x);
    for (var i = 0u; i < count; i = i + 1u) {
        let a = F.lamps[i * 2u];
        let b = F.lamps[i * 2u + 1u];
        let to = p - a.xyz;
        let d2 = dot(to, to);
        let front = select(smoothstep(-0.05, 0.35, dot(to, b.xyz) / sqrt(d2 + 1e-4)), 1.0, dot(b.xyz, b.xyz) < 0.5);
        warm = warm + a.w * select(1.0, blink(), b.w == 1.0) * front / (d2 * 1.6 + 0.10);
    }
    return HORIZON * (0.62 + lightning()) + LAMP_LIGHT * min(warm, 9.0) * 0.55;
}

struct StreakOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) at: vec2<f32>,                         // across -1..1, along 0..1
    @location(1) depth: f32,
    @location(2) @interpolate(flat) light: vec4<f32>,   // colour, opacity
};

const GONE: vec4<f32> = vec4<f32>(3.0, 3.0, 0.0, 1.0);

// A line from `a` (head) to `b` (tail), at least a pixel wide: thinner ones fade instead.
fn line(a: vec3<f32>, b: vec3<f32>, thick: f32, vi: u32) -> StreakOut {
    var out: StreakOut;
    let ca = F.view_proj * vec4<f32>(a, 1.0);
    let cb = F.view_proj * vec4<f32>(b, 1.0);
    if ca.w < 0.3 || cb.w < 0.3 {
        out.pos = GONE;
        return out;
    }
    let pa = ca.xy / ca.w * F.size.xy * 0.5;
    let pb = cb.xy / cb.w * F.size.xy * 0.5;
    let along = pb - pa;
    let len = max(length(along), 1e-3);
    let dir = along / len;
    let side = vec2<f32>(-dir.y, dir.x);
    let real = thick / ca.w * F.size.y * 0.5 / F.up.w;
    let wide = max(real, 1.0);
    let x = f32(vi >> 1u) * 2.0 - 1.0;
    let y = f32(vi & 1u);
    let p = mix(pa - dir * wide * 0.5, pb + dir * wide * 0.5, y) + side * x * wide;
    out.pos = vec4<f32>(p / (F.size.xy * 0.5), 0.0, 1.0);
    out.at = vec2<f32>(x, y);
    out.depth = mix(ca.w, cb.w, y);
    out.light = vec4<f32>(0.0, 0.0, 0.0, real / wide);
    return out;
}

@vertex
fn vs_rain(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> StreakOut {
    let t = time();
    let h = hash4(ii, 1u);
    // Depths spread evenly over the picture's scales: a few streaks close by, a fine veil far off.
    let d = 2.2 * pow(14.5, pow(h.x, 0.62));
    let eye = F.params[0].xyz;
    let fwd = normalize(vec3<f32>(F.params[1].xy, 0.0) - eye);
    let right = normalize(cross(fwd, vec3<f32>(0.0, 1.0, 0.0)));
    let tall = F.up.w * d * 2.9 + 1.2;
    let speed = 5.8 * (0.82 + 0.36 * h.w);
    let run = h.z + t * speed / tall;
    let k = floor(run);
    let h2 = hash4(ii, u32(k) + 100u);
    // Fewest before the stair and the picture's left side, where a title stands.
    if fract(h2.w * 16.0) > mix(0.62, 1.0, smoothstep(0.55, 0.92, h2.x)) {
        var gone: StreakOut;
        gone.pos = GONE;
        return gone;
    }
    let y = eye.y + fwd.y * d + tall * (0.5 - (run - k));
    let gust = 0.10 + 0.05 * sin(t * 0.23) + 0.04 * sin(t * 0.61 + d);
    var a = eye + vec3<f32>(fwd.x, 0.0, fwd.z) * d + right * ((h2.x * 2.0 - 1.0) * F.right.w * d * 1.2);
    a.x = a.x + (y - eye.y) * gust;
    a.y = y;
    let top = cover_height(a.xz);
    let fall = vec3<f32>(gust, 1.0, 0.0) * (speed * (0.023 + 0.010 * h2.y));
    var b = a + fall;
    if b.y < top {
        var gone: StreakOut;
        gone.pos = GONE;
        return gone;
    }
    a = a + fall * clamp((top - a.y) / fall.y, 0.0, 1.0);
    var out = line(a, b, 0.0014 + 0.0014 * h2.z, vi);
    let near = smoothstep(2.2, 4.0, d);
    out.light = vec4<f32>(air_light(a), out.light.a * near * (0.30 + 0.26 * h2.w));
    return out;
}

// How much of the pixel shows something at `depth`: the share of the scene's samples behind it.
fn shown(pos: vec2<f32>, depth: f32) -> f32 {
    let px = vec2<i32>(pos);
    let limit = F.out.w / max(depth - 0.02, 0.05);
    var sum = 0.0;
    for (var i = 0; i < 4; i = i + 1) {
        sum = sum + select(0.0, 0.25, textureLoad(depth_ms, px, i) < limit);
    }
    return sum;
}

@fragment
fn fs_rain(in: StreakOut) -> @location(0) vec4<f32> {
    let across = 1.0 - in.at.x * in.at.x;
    let along = smoothstep(0.0, 0.10, in.at.y) * (1.0 - smoothstep(0.35, 1.0, in.at.y));
    let a = across * along * in.light.a * shown(in.pos.xy, in.depth);
    return vec4<f32>(in.light.rgb * a, a * 0.35);
}

// ---- splashes where the drops land

struct SplashOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) at: vec2<f32>,                         // blocks from the point of impact
    @location(1) @interpolate(flat) info: vec4<f32>,    // age 0..1, scale, a random number, depth
    @location(2) @interpolate(flat) light: vec4<f32>,
};

fn splash(at: vec3<f32>, age: f32, scale: f32, seed: f32, vi: u32) -> SplashOut {
    var out: SplashOut;
    let c = F.view_proj * vec4<f32>(at, 1.0);
    if c.w < 0.5 {
        out.pos = GONE;
        return out;
    }
    // Never smaller than a few pixels: far splashes fade instead.
    let px = F.size.y * 0.5 / F.up.w / c.w;
    let half_ = max(0.17 * scale, 1.6 / px);
    let q = vec2<f32>(f32(vi >> 1u) * 2.0 - 1.0, f32(vi & 1u) * 2.2 - 0.45) * half_;
    out.pos = vec4<f32>(c.xy / c.w + q * vec2<f32>(1.0 / F.right.w, 1.0 / F.up.w) / c.w, 0.0, 1.0);
    out.at = q;
    out.info = vec4<f32>(age, scale, seed, c.w);
    // On the lawn most of a drop is lost between the blades.
    let water = select(1.0, 0.35 + 0.65 * smoothstep(-0.3, 0.1, hollow(at.xz)), at.y < 0.1 && at.y > -0.1);
    out.light = vec4<f32>(air_light(at + vec3<f32>(0.0, 0.05, 0.0)), water * sq(min(0.17 * scale * px / 2.4, 1.0)));
    return out;
}

@vertex
fn vs_splash(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> SplashOut {
    let h = hash4(ii, 21u);
    let life = 0.24 + 0.16 * h.x;
    let run = time() / life + h.y * 9.0;
    let k = floor(run);
    let g = hash4(ii, u32(k) + 300u);
    let d = 3.0 * pow(8.5, g.x);
    let eye = F.params[0].xyz;
    let fwd = normalize(vec3<f32>(F.params[1].x - eye.x, 0.0, -eye.z));
    let right = vec3<f32>(-fwd.z, 0.0, fwd.x);
    var p = eye + fwd * d + right * ((g.y * 2.0 - 1.0) * F.right.w * d * 1.1);
    let size = vec2<f32>(textureDimensions(cover));
    let m = F.params[4];
    let cell = clamp((p.xz - m.xy) / m.zw * size, vec2<f32>(0.0), size - 1.0);
    p.y = textureLoad(cover, vec2<i32>(cell), 0).r * 31.875 - 8.0;
    if p.y > eye.y + 1.0 && hollow(p.xz) > 0.05 {
        p.y = 0.0;
    }
    if p.y > eye.y + 1.0 {
        var gone: SplashOut;
        gone.pos = GONE;
        return gone;
    }
    return splash(p, run - k, 0.40 + 0.75 * g.z * g.z, g.w, vi);
}

@fragment
fn fs_splash(in: SplashOut) -> @location(0) vec4<f32> {
    let age = in.info.x;
    let s = in.info.y;
    let pixel = in.info.w * F.up.w * 2.0 * F.size.w;
    var a = 0.0;
    // The crown: a burst of thin jets, and a few drops thrown off it.
    let front = s * (0.018 + 0.115 * age) + pixel;
    let up = max(in.at.y, 0.0);
    let rr = length(in.at);
    let th = atan2(in.at.x, up + 0.004);
    let jets = 0.62 + 0.38 * cos(th * (9.0 + floor(in.info.z * 5.0)) + in.info.z * 40.0);
    a = a + (1.0 - smoothstep(front * 0.55, front * 1.1, rr)) * smoothstep(0.0, front * 0.6, rr) * jets
        * (0.35 + 0.65 * cos(th)) * sq(1.0 - age) * 0.85 * step(-0.002, in.at.y);
    for (var i = 0; i < 3; i = i + 1) {
        let h = hash4(u32(in.info.z * 65535.0), u32(i) + 40u);
        let out_ = (h.x * 2.0 - 1.0) * s * 0.15 * age;
        let y = s * (0.35 * h.z + 0.62) * (age * 0.50 - age * age * 0.42);
        let r = max(0.0075 * s, pixel * 1.05);
        let q = length((in.at - vec2<f32>(out_, y)) * vec2<f32>(1.0, 0.75)) / r;
        a = a + exp(-q * q * 1.6) * min(0.0095 * s / r, 1.0) * 0.6;
    }
    // The spray around it, and the flat flash of the impact.
    let w = 0.012 + 0.050 * s * sqrt(age);
    let q = in.at / vec2<f32>(w, w * 0.75);
    a = a + exp(-dot(q, q)) * 0.22 * (1.0 - age) * step(0.0, in.at.y + 0.01);
    let e = length(in.at * vec2<f32>(1.0, 3.2)) / (0.014 + 0.075 * s * age);
    a = a + (smoothstep(0.45, 0.95, e) * (1.0 - smoothstep(0.95, 1.4, e))) * (1.0 - age) * 0.30;
    a = min(a, 1.0) * (1.0 - age * age) * in.light.a * 0.55 * shown(in.pos.xy, in.info.w - 0.12);
    return vec4<f32>(in.light.rgb * a, a * 0.4);
}

// ---- heavy drops from the roof's low edge, and the splash each makes

// As many as the world file says.
const DRIPS: f32 = 80.0;

@vertex
fn vs_drip(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> StreakOut {
    var out: StreakOut;
    let h = hash4(ii, 51u);
    let edge = F.params[6];
    let span = F.params[7];
    let period = 0.9 + 1.9 * h.x;
    let run = time() / period + h.y * 5.0;
    let k = floor(run);
    let g = hash4(ii, u32(k) + 700u);
    let s = (run - k) * period;
    let x = mix(edge.x, edge.y, (f32(ii) + 0.5 + (g.x - 0.5) * 0.6) / DRIPS);
    let y0 = edge.z - 0.16;
    let y = y0 - 0.5 * 11.0 * s * s;
    if y < 0.0 || f32(ii) >= DRIPS {
        out.pos = GONE;
        return out;
    }
    let len = clamp(11.0 * s * 0.021, 0.018, 0.17);
    let p = vec3<f32>(x, y, span.x - 0.10);
    out = line(p, p + vec3<f32>(0.0, len, 0.0), 0.0105, vi);
    out.light = vec4<f32>(air_light(p) * 1.2, out.light.a * 0.70);
    return out;
}

@fragment
fn fs_drip(in: StreakOut) -> @location(0) vec4<f32> {
    let across = 1.0 - in.at.x * in.at.x;
    let along = smoothstep(0.0, 0.25, in.at.y) * (1.0 - smoothstep(0.25, 1.0, in.at.y));
    let a = across * along * in.light.a * shown(in.pos.xy, in.depth);
    return vec4<f32>(in.light.rgb * a, a * 0.5);
}

// ------------------------------------------------------------------------------ the glass roof

@vertex
fn vs_glass(q: QuadIn, @builtin(vertex_index) vi: u32) -> QuadOut {
    return quad(q, vi, false);
}

// Drops resting on the glass and the runs of water between them, as a height field's slope (xy) and
// how much of the glass a drop covers (z). `p` is in blocks: along the edge, down the slope.
fn beads(p: vec2<f32>, cell: f32, salt: u32, share: f32) -> vec3<f32> {
    let g = p / cell;
    let c = floor(g);
    let id = u32(i32(c.x) + 4096) * 8192u + u32(i32(c.y) + 4096);
    let k = floor(time() / 7.0 + hash4(id, salt).w);
    let h = hash4(id, salt + u32(k) * 7u + 1u);
    if h.x > share {
        return vec3<f32>(0.0);
    }
    let grow = fract(time() / 7.0 + hash4(id, salt).w);
    let r = (0.13 + 0.17 * h.y) * smoothstep(0.0, 0.25, grow) * (1.0 - smoothstep(0.93, 1.0, grow));
    let q = g - c - (0.32 + 0.36 * h.zw);
    let d = length(q) / max(r, 1e-3);
    if d >= 1.0 {
        return vec3<f32>(0.0);
    }
    return vec3<f32>(q / max(r, 1e-3) * d, 1.0 - smoothstep(0.85, 1.0, d));
}

fn rivulets(p: vec2<f32>) -> vec3<f32> {
    let lane = 0.27;
    var sum = vec3<f32>(0.0);
    let c = floor(p.x / lane);
    let h = hash4(u32(i32(c) + 4096), 77u);
    let wob = (textureSampleLevel(noise, samp_wrap, vec2<f32>(c * 0.137, p.y * 0.21), 0.0).r - 0.5) * 0.16;
    let x = p.x - (c + 0.5) * lane - wob;
    // Beads of water that run down, each with a thin tail behind it.
    let speed = 0.42 + 0.56 * h.x;
    let gap = 2.5 + 2.2 * h.y;
    let s = p.y - time() * speed - h.z * 9.0;
    let k = floor(s / gap);
    let e = s - (k + 0.5) * gap;       // ahead of the bead: positive
    let r = 0.024 + 0.016 * hash4(u32(i32(k) + 4096), u32(i32(c) + 4096)).x;
    let q = vec2<f32>(x, e * 0.62) / r;
    let d = length(q);
    if d < 1.0 {
        sum = vec3<f32>(q * d, 1.0 - smoothstep(0.8, 1.0, d));
    }
    let tail = smoothstep(-gap * 0.5, 0.0, e) * step(e, 0.0);
    let w = r * (0.28 + 0.5 * tail);
    let u = x / w;
    if abs(u) < 1.0 && sum.z == 0.0 {
        sum = vec3<f32>(u * 0.8, 0.0, 0.0) + vec3<f32>(0.0, 0.0, (1.0 - abs(u)) * (0.25 + 0.6 * tail));
    }
    return sum;
}

// The water on the glass at a point.
fn water_on_glass(p: vec2<f32>) -> vec3<f32> {
    let a = beads(p, 0.19, 5u, 0.44);
    let b = beads(p + vec2<f32>(0.03, 0.05), 0.085, 6u, 0.40);
    var s = rivulets(p);
    if a.z > s.z {
        s = a;
    }
    if b.z * 0.9 > s.z {
        s = b;
    }
    return s;
}

@fragment
fn fs_glass(in: QuadOut) -> @location(0) vec4<f32> {
    let tex = texel(in.uv, in.info.x, 16.0);
    let dist = distance(in.world, F.eye.xyz);
    let zc = dot(in.world - F.eye.xyz, F.fwd.xyz);
    let share = shown(in.pos.xy, zc);
    let v = (F.eye.xyz - in.world) / dist;
    let edge = F.params[6];
    let slope = normalize(vec2<f32>(1.0, edge.w));
    // Blocks along the roof's edge, and down its slope.
    let p = vec2<f32>(in.world.x, (F.params[7].y - in.world.z) / slope.x);
    let px = dpdx(p);
    let py = dpdy(p);
    let s0 = water_on_glass(p + px * 0.30 + py * 0.10);
    let s1 = water_on_glass(p - px * 0.24 + py * 0.32);
    let s2 = water_on_glass(p - px * 0.08 - py * 0.36);
    var s = (s0 + s1 + s2) / 3.0;
    // Far panes: the drops are smaller than a pixel.
    let clear = smoothstep(19.0, 9.0, dist);
    s = s * clear;
    let film = textureSampleLevel(noise, samp_wrap, vec2<f32>(p.x * 0.35, p.y * 0.10 - time() * 0.045), 0.0).rg - 0.5;
    let uv = in.pos.xy * F.size.zw;
    let k = 0.30 / max(dist, 1.0);
    // The glass's own axes on the screen.
    let ax = vec2<f32>(F.right.x, -F.up.x);
    let dn = vec3<f32>(0.0, -slope.y, -slope.x);
    let ay = vec2<f32>(dot(F.right.xyz, dn), -dot(F.up.xyz, dn));
    let shift = (ax * (s.x + film.x * 0.25) + ay * (s.y + film.y * 0.25)) * k;
    let through = textureSampleLevel(src_a, samp, uv - shift * vec2<f32>(F.size.y * F.size.z, 1.0), mix(1.3, 0.0, s.z)).rgb;
    let up_light = SKY_LIGHT * (0.55 + lightning());
    var c = through * mix(0.86, 1.02, s.z);
    // A film of water scatters the sky; the drops' far sides catch it, their near sides go dark.
    c = c + up_light * (0.075 + 0.05 * film.x);
    c = c * (1.0 - s.z * 0.62 * smoothstep(0.30, 0.95, length(s.xy)));
    c = c + up_light * s.z * smoothstep(0.25, 0.80, dot(s.xy, vec2<f32>(0.25, 0.95))) * 0.95;
    // Vanilla's glass texture: its frame and its two bright diagonals.
    c = mix(c, mix(tex.rgb, vec3<f32>(luma(tex.rgb)), 0.5) * up_light * 0.95 + through * 0.35, tex.a * 0.24);
    let far = mist_amount(dist, in.world.y);
    c = mix(c, mist_colour(-v), far);
    return vec4<f32>(c * share, share);
}

// ------------------------------------------------------------------------------ bloom

@fragment
fn fs_bloom_down(in: FullOut) -> @location(0) vec4<f32> {
    let px = 1.0 / vec2<f32>(textureDimensions(src_a));
    var c = textureSampleLevel(src_a, samp, in.uv, 0.0).rgb * 4.0;
    c = c + textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(-1.0, -1.0), 0.0).rgb;
    c = c + textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(1.0, -1.0), 0.0).rgb;
    c = c + textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(-1.0, 1.0), 0.0).rgb;
    c = c + textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(1.0, 1.0), 0.0).rgb;
    return vec4<f32>(min(c * 0.125, vec3<f32>(12.0)), 1.0);
}

@fragment
fn fs_bloom_up(in: FullOut) -> @location(0) vec4<f32> {
    let px = 1.0 / vec2<f32>(textureDimensions(src_a));
    var c = textureSampleLevel(src_a, samp, in.uv, 0.0).rgb * 4.0;
    c = c + textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(-1.0, 0.0), 0.0).rgb * 2.0;
    c = c + textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(1.0, 0.0), 0.0).rgb * 2.0;
    c = c + textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(0.0, -1.0), 0.0).rgb * 2.0;
    c = c + textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(0.0, 1.0), 0.0).rgb * 2.0;
    c = c + textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(-1.0, -1.0), 0.0).rgb;
    c = c + textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(1.0, -1.0), 0.0).rgb;
    c = c + textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(-1.0, 1.0), 0.0).rgb;
    c = c + textureSampleLevel(src_a, samp, in.uv + px * vec2<f32>(1.0, 1.0), 0.0).rgb;
    return vec4<f32>(c / 16.0, 1.0);
}

// ------------------------------------------------------------------------------ composite

// Upscales with a Catmull-Rom filter: of its nine bilinear taps the four corners weigh next to nothing
// and are left out.
fn upscaled(uv: vec2<f32>) -> vec3<f32> {
    let size = vec2<f32>(textureDimensions(src_a));
    let px = uv * size - 0.5;
    let base = floor(px);
    let t = px - base;
    let t2 = t * t;
    let t3 = t2 * t;
    let w0 = 0.5 * (2.0 * t2 - t3 - t);
    let w1 = 0.5 * (3.0 * t3 - 5.0 * t2 + 2.0);
    let w2 = 0.5 * (4.0 * t2 - 3.0 * t3 + t);
    let w3 = 0.5 * (t3 - t2);
    let m = w1 + w2;
    let lo = (base - 0.5) / size;
    let mid = (base + 0.5 + w2 / m) / size;
    let hi = (base + 2.5) / size;
    var c = textureSampleLevel(src_a, samp, mid, 0.0).rgb * (m.x * m.y);
    c = c + textureSampleLevel(src_a, samp, vec2<f32>(mid.x, lo.y), 0.0).rgb * (m.x * w0.y);
    c = c + textureSampleLevel(src_a, samp, vec2<f32>(lo.x, mid.y), 0.0).rgb * (w0.x * m.y);
    c = c + textureSampleLevel(src_a, samp, vec2<f32>(hi.x, mid.y), 0.0).rgb * (w3.x * m.y);
    c = c + textureSampleLevel(src_a, samp, vec2<f32>(mid.x, hi.y), 0.0).rgb * (m.x * w3.y);
    let sum = m.x * m.y + m.x * (w0.y + w3.y) + m.y * (w0.x + w3.x);
    return max(c / sum, vec3<f32>(0.0));
}

fn film_curve(x: vec3<f32>) -> vec3<f32> {
    let a = x * (x * 2.51 + 0.03);
    let b = x * (x * 2.43 + 0.59) + 0.14;
    return clamp(a / b, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn encode(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3<f32>(1e-6)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

@fragment
fn fs_composite(in: FullOut) -> @location(0) vec4<f32> {
    let uv = in.uv;
    let q = uv - 0.5;
    let r2 = dot(q, q);
    var c = upscaled(uv);
    // Towards the corners the colours part a little and the picture softens, as through an old lens.
    let soft = smoothstep(0.10, 0.42, r2);
    if soft > 0.0 {
        let apart = q * r2 * 0.0036;
        let red = textureSampleLevel(src_a, samp, uv + apart, 0.0).r;
        let blue = textureSampleLevel(src_a, samp, uv - apart, 0.0).b;
        c = mix(c, vec3<f32>(red, c.g, blue), soft);
    }
    let bloom = textureSampleLevel(src_b, samp, uv, 0.0).rgb;
    c = mix(c, bloom * 0.25, 0.13) + bloom * 0.045;
    var m = film_curve(c * EXPOSURE);
    // Grade: blue in the shadows, a little warmth in the lights, never quite black.
    let y = luma(m);
    m = mix(m, m * vec3<f32>(1.05, 1.0, 0.94), smoothstep(0.35, 0.9, y));
    m = m + vec3<f32>(0.006, 0.008, 0.018) * (1.0 - y);
    m = m * (1.0 - r2 * 0.62);
    var o = encode(m);
    // Fine grain, new 24 times a second, and the dither that keeps the mist free of steps.
    let g = in.pos.xy / 256.0;
    let seed = F.out.z;
    let o1 = vec2<f32>(fract(seed * 0.6180339), fract(seed * 0.4142135));
    let n1 = textureSampleLevel(noise, samp_wrap, g * 0.83 + o1, 0.0).ba - 0.5;
    let n2 = textureSampleLevel(noise, samp_wrap, g.yx + o1.yx, 0.0).ba - 0.5;
    let level = luma(o);
    let grain = vec3<f32>(n1.x + n2.x * 0.4, n1.x + n1.y * 0.15, n1.x + n2.y * 0.5);
    o = o + grain * 0.042 * (0.45 + 1.8 * level * (1.0 - level));
    return vec4<f32>(clamp(o, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
