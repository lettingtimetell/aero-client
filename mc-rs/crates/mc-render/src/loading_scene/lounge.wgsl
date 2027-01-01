// The lounge. `lounge/layout.rs` builds the room's mesh and the stacks' plates, `lounge.rs` runs the
// passes; the numbers `P[n]` come from `lounge/layout.txt`, which says what each one is.
//
// Lengths are blocks. Colours are linear until `fs_composite`. Every picture of the scene keeps the
// view depth (the distance along the camera's axis) in its alpha.

const PI: f32 = 3.14159265;
const TAU: f32 = 6.28318531;
/// The counter's polished top.
const TOP: f32 = 1.0;
const PX: f32 = 0.0625;

struct View {
    vp: mat4x4<f32>,
    // The last frame's, without its shift within the pixel.
    prev: mat4x4<f32>,
    // w = seconds.
    eye: vec4<f32>,
    // w = 0 the camera, 1 its mirror image, 2 a face of the surroundings.
    fwd: vec4<f32>,
    // Scaled by the tangent of half the field of view; w = frame number.
    right: vec4<f32>,
    up: vec4<f32>,
    // Width, height, and one over them: the scene's picture, the accumulated one, the window.
    size: vec4<f32>,
    full: vec4<f32>,
    out: vec4<f32>,
    // xy = this frame's shift in picture coordinates, z = whether there is a last frame, w = whether
    // the composite encodes sRGB itself.
    jitter: vec4<f32>,
};

struct Stack {
    // Middle x, base y, middle z, light.
    at: vec4<f32>,
    // Half width, height, half depth, first plate.
    size: vec4<f32>,
    // Cosine and sine of its turn, plates, a random number.
    turn: vec4<f32>,
    near: vec4<f32>,
};

struct Plate {
    // Middle x and z, a broken corner (its sign pattern and size, 0 = whole), sine of its own turn.
    at: vec4<f32>,
    // Half width, half depth, bottom, top.
    size: vec4<f32>,
};

struct Globals {
    p: array<vec4<f32>, 48>,
    // Stacks, plates, the sea lantern's layer among the blocks, the particles' among the mobs.
    counts: vec4<f32>,
    probe: vec4<f32>,
    stacks: array<Stack, 64>,
    plates: array<Plate, 448>,
};

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var<uniform> g: Globals;
@group(0) @binding(2) var blocks: texture_2d_array<f32>;
@group(0) @binding(3) var mobs: texture_2d_array<f32>;
@group(0) @binding(4) var light_map: texture_2d<f32>;
@group(0) @binding(5) var detail: texture_2d<f32>;
@group(0) @binding(6) var sheen: texture_2d<f32>;
@group(0) @binding(7) var pixels: sampler;
@group(0) @binding(8) var tiled: sampler;
@group(0) @binding(9) var clamped: sampler;

@group(1) @binding(0) var t0: texture_2d<f32>;
@group(1) @binding(1) var t1: texture_2d<f32>;
@group(1) @binding(2) var t2: texture_2d<f32>;
@group(1) @binding(3) var t3: texture_2d<f32>;
@group(1) @binding(4) var around: texture_cube<f32>;

// Fewer steps, for graphics built into the processor. The client sets it before it compiles this,
// so that what the lighter path leaves out is not even built.
const THRIFT: bool = false;

// ---- small helpers

fn hash1(n: u32) -> f32 {
    var h = n * 0x9e3779b9u;
    h = (h ^ (h >> 16u)) * 0x7feb352du;
    h = (h ^ (h >> 15u)) * 0x846ca68bu;
    h = h ^ (h >> 16u);
    return f32(h >> 8u) / 16777216.0;
}

fn hash2(p: vec2<i32>, salt: u32) -> f32 {
    return hash1(bitcast<u32>(p.x) * 0x8da6b343u ^ bitcast<u32>(p.y) * 0xd8163841u ^ salt * 0xcb1ab31fu);
}

fn wrap(a: i32, n: i32) -> i32 {
    return ((a % n) + n) % n;
}

// Value noise that repeats every `n` cells.
fn tile_noise(p: vec2<f32>, n: vec2<i32>, salt: u32) -> f32 {
    let i = vec2<i32>(floor(p));
    let f = fract(p);
    let s = f * f * (3.0 - 2.0 * f);
    let x0 = wrap(i.x, n.x);
    let x1 = wrap(i.x + 1, n.x);
    let y0 = wrap(i.y, n.y);
    let y1 = wrap(i.y + 1, n.y);
    let a = mix(hash2(vec2<i32>(x0, y0), salt), hash2(vec2<i32>(x1, y0), salt), s.x);
    let b = mix(hash2(vec2<i32>(x0, y1), salt), hash2(vec2<i32>(x1, y1), salt), s.x);
    return mix(a, b, s.y);
}

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn turn(v: vec3<f32>, c: f32, s: f32) -> vec3<f32> {
    return vec3<f32>(c * v.x + s * v.z, v.y, -s * v.x + c * v.z);
}

// ---- the lights

// How bright each of the four light groups is right now.
fn pulse() -> vec4<f32> {
    let t = view.eye.w;
    // The niches: a slow swell, as if the lanterns breathed.
    let niches = 1.0 + 0.05 * sin(t * 0.37) + 0.03 * sin(t * 0.83 + 1.0);
    let tank = 1.0 + 0.08 * sin(t * 0.61 + 2.0) + 0.05 * sin(t * 1.13);
    let glass = 1.0 + 0.03 * sin(t * 0.29 + 4.0);
    // The lamps dip now and then for a blink.
    let slot = floor(t / 7.0);
    let into = fract(t / 7.0) * 7.0;
    let blinks = step(0.80, hash1(u32(slot) + 91u));
    let dip = blinks * (smoothstep(0.0, 0.05, into) - smoothstep(0.10, 0.18, into)
        + 0.6 * (smoothstep(0.26, 0.30, into) - smoothstep(0.34, 0.5, into)));
    let lamps = 1.0 - 0.45 * dip;
    return vec4<f32>(niches, tank, glass, lamps);
}

fn group_light(l: vec4<f32>) -> vec3<f32> {
    let k = l * pulse() * vec4<f32>(g.p[0].w, g.p[1].w, g.p[2].w, g.p[3].w);
    return g.p[0].rgb * k.x + g.p[1].rgb * k.y + g.p[2].rgb * k.z + g.p[3].rgb * k.w;
}

// How much of the light reaches a place in the room: only the bar is lit, and towards the booths it
// falls off into the dark.
fn dusk(p: vec3<f32>) -> f32 {
    let k = smoothstep(g.p[19].x, g.p[19].y, p.x);
    return mix(g.p[19].z, 1.0, k * k);
}

fn haze(c: vec3<f32>, distance: f32) -> vec3<f32> {
    let k = 1.0 - exp(-distance * g.p[7].x);
    return mix(c, g.p[7].yzw, k);
}

// The surroundings from `p` towards `d`: the room was seen from one point, so the direction is
// taken to where the ray meets the room's walls.
fn surroundings(p: vec3<f32>, d: vec3<f32>, blur: f32) -> vec3<f32> {
    let far = select(g.p[8].xyz, g.p[9].xyz, d > vec3<f32>(0.0));
    let safe = select(d, vec3<f32>(1.0e-5), abs(d) < vec3<f32>(1.0e-5));
    let t3 = (far - p) / safe;
    let t = max(min(t3.x, min(t3.y, t3.z)), 0.0);
    let q = p + d * t - g.probe.xyz;
    return textureSampleLevel(around, clamped, q, blur).rgb;
}

fn fresnel(cosine: f32, f0: f32) -> f32 {
    let k = 1.0 - clamp(cosine, 0.0, 1.0);
    let k2 = k * k;
    return f0 + (1.0 - f0) * k2 * k2 * k;
}

// ---- the glass

// How bright the light inside a stack is at `y` above the counter.
fn inner_glow(y: f32, lit: f32) -> f32 {
    return lit * (g.p[17].y * exp(-y * g.p[17].w) + g.p[17].z);
}

fn glow_tint(y: f32) -> vec3<f32> {
    // White where the light comes in, greener the more glass it has come through.
    let k = exp(-y * 4.5);
    return mix(vec3<f32>(0.28, 0.92, 0.58), vec3<f32>(0.90, 1.0, 0.92), k);
}

// A stack seen from afar or in another stack: its lit edges and the dark seams between them.
fn far_stack(i: i32, p: vec3<f32>, d: vec3<f32>, reach: f32) -> vec4<f32> {
    let s = g.stacks[i];
    let o = turn(p - s.at.xyz, s.turn.x, s.turn.y);
    let r = turn(d, s.turn.x, s.turn.y);
    let safe = select(r, vec3<f32>(1.0e-5), abs(r) < vec3<f32>(1.0e-5));
    let half = vec3<f32>(s.size.x - 0.012, s.size.y * 0.5, s.size.z - 0.012);
    let m = (vec3<f32>(0.0, half.y, 0.0) - o) / safe;
    let k = abs(half / safe);
    let near = max(m.x - k.x, max(m.y - k.y, m.z - k.z));
    let far = min(m.x + k.x, min(m.y + k.y, m.z + k.z));
    if (near < 0.001 || near > far || near > reach) {
        return vec4<f32>(0.0);
    }
    let y = o.y + r.y * near;
    let plate = fract(y / (s.size.y / s.turn.z));
    let seam = smoothstep(0.0, 0.10, plate) * smoothstep(1.0, 0.92, plate);
    // Above the glow the edges carry a little of the blue room.
    let c = glow_tint(y) * inner_glow(y, s.at.w) * 0.95 + g.p[1].rgb * vec3<f32>(0.5, 0.20, 0.10) * (1.0 - exp(-y * 9.0));
    return vec4<f32>(c * (0.45 + 0.55 * seam), 1.0);
}

// What a ray that has left the glass sees: another stack, the counter, or the room.
fn outside(i: i32, p: vec3<f32>, d: vec3<f32>, blur: f32) -> vec3<f32> {
    var reach = 1.0e4;
    var on_counter = false;
    if (d.y < -1.0e-4 && p.y > TOP) {
        reach = (p.y - TOP) / -d.y;
        let q = p + d * reach;
        on_counter = q.x > g.p[13].x && q.x < g.p[13].y;
    }
    let others = select(4, 1, THRIFT);
    for (var k = 0; k < others; k++) {
        let j = i32(g.stacks[i].near[k]);
        if (j < 0) {
            break;
        }
        let s = far_stack(j, p, d, reach);
        if (s.w > 0.0) {
            return s.rgb;
        }
    }
    if (on_counter) {
        let q = p + d * reach;
        let up = vec3<f32>(d.x, -d.y, d.z);
        let f = fresnel(-d.y, g.p[12].x);
        return surroundings(q, up, blur + 1.0) * f + sheen_at(q.xz).rgb * 0.5;
    }
    return surroundings(p, d, blur);
}

struct PlateHit {
    t: f32,
    n: vec3<f32>,
    // The point in the plate's own frame.
    q: vec3<f32>,
};

// Where a ray meets plate `k`: from outside its near side, from inside its far side.
fn meet_plate(k: i32, o: vec3<f32>, d: vec3<f32>, inside: bool) -> PlateHit {
    let pl = g.plates[k];
    let s = pl.at.w;
    let c = sqrt(1.0 - s * s);
    let mid = vec3<f32>(pl.at.x, (pl.size.z + pl.size.w) * 0.5, pl.at.y);
    let half = vec3<f32>(pl.size.x, (pl.size.w - pl.size.z) * 0.5, pl.size.y);
    let lo = turn(o - mid, c, s);
    let ld = turn(d, c, s);
    let safe = select(ld, vec3<f32>(1.0e-6), abs(ld) < vec3<f32>(1.0e-6));
    let m = -lo / safe;
    let w = abs(half / safe);
    let a = m - w;
    let b = m + w;
    var near = max(a.x, max(a.y, a.z));
    var far = min(b.x, min(b.y, b.z));
    // A broken corner: one more plane, over the plate's own corner.
    var cut = vec3<f32>(0.0);
    if (pl.at.z != 0.0) {
        let which = u32(abs(pl.at.z));
        let out = vec3<f32>(select(-0.66, 0.66, (which & 1u) != 0u), select(-0.36, 0.36, (which & 2u) != 0u),
            select(-0.66, 0.66, (which & 4u) != 0u));
        let reach = dot(abs(out), half) - 0.012 - fract(abs(pl.at.z)) * 0.05;
        let rate = dot(out, ld);
        let t = (reach - dot(out, lo)) / select(rate, 1.0e-6, abs(rate) < 1.0e-6);
        if (rate < 0.0 && t > near) {
            near = t;
            cut = out;
        } else if (rate > 0.0 && t < far) {
            far = t;
            cut = out;
        }
    }
    var hit: PlateHit;
    hit.t = -1.0;
    var n = vec3<f32>(0.0);
    if (inside) {
        hit.t = max(far, 0.0);
        if (cut.x != 0.0 && dot(cut, ld) > 0.0) {
            n = normalize(cut);
        } else if (b.x <= b.y && b.x <= b.z) {
            n = vec3<f32>(sign(ld.x), 0.0, 0.0);
        } else if (b.y <= b.z) {
            n = vec3<f32>(0.0, sign(ld.y), 0.0);
        } else {
            n = vec3<f32>(0.0, 0.0, sign(ld.z));
        }
    } else if (near < far && near > 0.0) {
        hit.t = near;
        if (cut.x != 0.0 && dot(cut, ld) < 0.0) {
            n = normalize(cut);
        } else if (a.x >= a.y && a.x >= a.z) {
            n = vec3<f32>(-sign(ld.x), 0.0, 0.0);
        } else if (a.y >= a.z) {
            n = vec3<f32>(0.0, -sign(ld.y), 0.0);
        } else {
            n = vec3<f32>(0.0, 0.0, -sign(ld.z));
        }
    }
    hit.q = lo + ld * hit.t;
    hit.n = turn(n, c, -s);
    return hit;
}

// A bead of condensation that runs down the near sides of the first stack, waits at the seams and
// leaves a wet track that dries: `at` = along the side and up from the counter.
fn bead(edge: vec4<f32>, at: vec2<f32>, deep: f32, p: vec3<f32>, d: vec3<f32>) -> vec4<f32> {
    let every = 41.0;
    let run = floor(view.eye.w / every);
    let age = view.eye.w - run * every;
    let tall = g.stacks[0].size.y;
    let x = (hash1(u32(run) + 811u) - 0.5) * 0.36;
    // Down in steps: slow, a quick slide, slow again.
    let way = age * 0.030;
    let stride = 0.055;
    let y = tall * 0.93 - (floor(way / stride) + smoothstep(0.55, 1.0, fract(way / stride))) * stride;
    let sway = 0.004 * sin(at.y * 60.0 + f32(u32(run) % 7u));
    let off = vec2<f32>(at.x - x - sway, at.y - y);
    let r = 0.0075;
    let l = length(off * vec2<f32>(1.0, select(1.0, 0.7, off.y > 0.0))) / r;
    var look = edge;
    let track = smoothstep(r * 0.55, r * 0.25, abs(off.x)) * step(0.0, off.y) * step(at.y, tall * 0.93)
        * exp(-off.y * 6.0) * step(y, tall * 0.92) * smoothstep(0.0, 1.0, tall - at.y + 0.9);
    look = vec4<f32>(look.rgb * (1.0 + 0.35 * track), look.w * (1.0 - 0.25 * track));
    if (l < 1.0 && y > 0.0) {
        // A small lens: dark above, bright below, a spark of the niches' light.
        let dome = sqrt(1.0 - l * l);
        let lens = mix(1.7, 0.35, smoothstep(-0.7, 0.8, off.y / r));
        let spark = smoothstep(0.35, 0.10, length(off / r - vec2<f32>(0.35, 0.45)));
        let c = look.rgb * lens + glow_tint(at.y) * deep * 0.3 * (1.0 - dome) + surroundings(p, vec3<f32>(-d.x, 0.5, d.z), 1.0) * 0.2
            + g.p[0].rgb * spark * 0.9 + spark * 0.25;
        look = mix(look, vec4<f32>(c, 0.95), smoothstep(1.0, 0.85, l));
    }
    return look;
}

// The ground edge of a plate met at `p` (`q` in the plate's own frame) by a ray towards `d`: the
// light it sends to the eye, and how much of the ray it stops (w).
fn edge_look(k: i32, q: vec3<f32>, p: vec3<f32>, d: vec3<f32>, lit: f32) -> vec4<f32> {
    let pl = g.plates[k];
    let half = vec3<f32>(pl.size.x, (pl.size.w - pl.size.z) * 0.5, pl.size.y);
    let y = q.y + pl.size.z + half.y;
    let on_x = half.x - abs(q.x) < half.z - abs(q.z);
    let along = select(q.x, q.z, on_x);
    let end = select(half.x, half.z, on_x) - abs(along);
    let v = q.y / half.y;
    // Fine grinding marks run along the edge, clouds of polish lie over them.
    let marks = textureSampleLevel(detail, tiled, vec2<f32>(along * 1.1 + f32(k) * 0.37, q.y * 9.0 + f32(k) * 0.71), 0.0).r;
    let clouds = textureSampleLevel(detail, tiled, vec2<f32>(along * 0.7 + f32(k) * 0.13, y * 0.9 + f32(k) * 0.29), 0.0).g;
    // The small bevels along the rims and the corners catch the light, and are chipped here and there.
    let nick = textureSampleLevel(detail, tiled, vec2<f32>(along * 0.63 + f32(k) * 0.57, 0.37 + sign(v) * 0.2), 0.0);
    let chip = smoothstep(0.62, 0.80, nick.g) * nick.r;
    let rim = half.y - abs(q.y);
    let width = 0.0022 + 0.0045 * chip;
    let bevel = max(smoothstep(width, width * 0.5, rim), 0.8 * smoothstep(0.0035, 0.0015, end));
    // Light from the panel climbs through the stack; it enters each plate from below.
    let climb = 0.5 - 0.5 * v;
    let deep = inner_glow(y - half.y * 0.6 * v, lit) * (0.62 + 0.75 * climb * climb);
    // The room, blurred by the grinding, green from its way through the glass.
    let ahead = vec3<f32>(d.x, d.y * 0.25 + 0.05, d.z);
    let room = surroundings(p, ahead, 3.0) * vec3<f32>(0.34, 0.82, 0.66) * (0.85 + 0.40 * v);
    let shade = (0.72 + 0.40 * marks) * (0.82 + 0.40 * clouds);
    let c = (glow_tint(y) * deep + room * g.p[11].w) * shade;
    let lip = glow_tint(y) * deep * 1.4 + surroundings(p, vec3<f32>(d.x, abs(d.y) + 0.6, d.z), 2.0) * 0.55;
    let frost = clamp(g.p[11].y * (0.90 + 0.2 * clouds), 0.0, 0.97);
    var look = vec4<f32>(mix(c, lip, bevel * 0.8), mix(frost, 0.96, bevel));
    if (k < i32(g.stacks[0].turn.z) && on_x == (q.x > 0.0) ) {
        look = bead(look, vec2<f32>(along, y), deep, p, d);
    }
    return look;
}

// The small bubbles frozen into plate `k`, as bright rims, along a ray inside it.
fn bubbles(k: i32, o: vec3<f32>, d: vec3<f32>, reach: f32) -> f32 {
    let pl = g.plates[k];
    var sum = 0.0;
    for (var i = 0u; i < 3u; i++) {
        let id = u32(k) * 3u + i;
        let r = 0.0022 + 0.0045 * hash1(id * 5u + 700u) * hash1(id * 5u + 701u);
        let at = vec3<f32>(
            pl.at.x + pl.size.x * 1.7 * (hash1(id * 5u + 702u) - 0.5),
            mix(pl.size.z, pl.size.w, 0.25 + 0.5 * hash1(id * 5u + 703u)),
            pl.at.y + pl.size.y * 1.7 * (hash1(id * 5u + 704u) - 0.5),
        );
        let t = clamp(dot(at - o, d), 0.0, reach);
        let away = length(o + d * t - at) / r;
        sum += smoothstep(1.0, 0.85, away) * (0.25 + 2.2 * smoothstep(0.45, 0.9, away));
    }
    return sum;
}

// The light a face inside the stack sends back: seen from above, every plate mirrors the room a
// little, and many of them together mirror it well.
fn trapped(mirrored: vec3<f32>, y: f32, lit: f32) -> vec3<f32> {
    if (mirrored.x < 0.0) {
        return glow_tint(y) * inner_glow(y, lit) * 0.7;
    }
    return mirrored * vec3<f32>(0.75, 0.97, 0.88) + glow_tint(y) * inner_glow(y, lit) * 0.15;
}

// A ray through stack `i`; w = 0 when it misses every plate.
fn trace_glass(i: i32, eye: vec3<f32>, dir: vec3<f32>, start: f32, events: i32) -> vec4<f32> {
    let s = g.stacks[i];
    let first = i32(s.size.w);
    let count = i32(s.turn.z);
    let c = s.turn.x;
    let sn = s.turn.y;
    var o = turn(eye + dir * start - s.at.xyz, c, sn);
    var d = turn(dir, c, sn);
    var carry = vec3<f32>(1.0);
    var sum = vec3<f32>(0.0);
    var inside = -1;
    // The plate the ray came out of last.
    var last = -1;
    var met = false;
    var left = false;
    // What the faces mirror: the room, when the ray came in through the top, else the light inside.
    var mirrored = vec3<f32>(-1.0);
    for (var e = 0; e < events; e++) {
        if (inside < 0) {
            var best: PlateHit;
            best.t = 1.0e4;
            var which = -1;
            // The plates lie over one another, so a ray meets them in their order: the first one
            // hit is the nearest, and those behind it need no look.
            let down = d.y < 0.0;
            let stride = select(1, -1, down);
            var from_plate = last + stride;
            if (last < 0) {
                from_plate = select(first, first + count - 1, down);
            }
            for (var n = 0; n < count; n++) {
                let k = from_plate + n * stride;
                if (k < first || k >= first + count) {
                    break;
                }
                let span = g.plates[k].size.zw;
                if ((down && span.x > o.y) || (!down && span.y < o.y)) {
                    continue;
                }
                let h = meet_plate(k, o, d, false);
                if (h.t > 0.0) {
                    best = h;
                    which = k;
                    break;
                }
            }
            // The light under the stack.
            if (d.y < 0.0) {
                let t = o.y / -d.y;
                if (t < best.t) {
                    let q = o + d * t;
                    if (abs(q.x) < s.size.x && abs(q.z) < s.size.z) {
                        met = met || e > 0;
                        let uv = q.xz / PX / 16.0 + 0.5;
                        let tile = textureSampleLevel(blocks, pixels, uv, i32(g.counts.z), 0.0).rgb;
                        let rim = smoothstep(0.0, 0.03, min(s.size.x - abs(q.x), s.size.z - abs(q.z)));
                        sum += carry * tile * s.at.w * g.p[11].x * (0.35 + 0.65 * rim);
                        carry = vec3<f32>(0.0);
                        break;
                    }
                }
            }
            if (which < 0) {
                left = true;
                break;
            }
            let cosine = -dot(best.n, d);
            let f = fresnel(cosine, 0.043);
            o = o + d * best.t;
            if (!met) {
                // The reflection on the outside: only the first one is worth its price.
                var r = reflect(d, best.n);
                let world = turn(o, c, -sn) + s.at.xyz;
                if (best.n.y > 0.5) {
                    // Float glass is never quite flat.
                    let sway = textureSampleLevel(detail, tiled, best.q.xz * 0.45 + f32(which) * 0.17, 3.0).g - 0.5;
                    // Aimed a little low, at the lit shelves instead of the dark beam above them.
                    r = normalize(vec3<f32>(r.x, r.y * 0.45, r.z) + vec3<f32>(sway, 0.0, -sway) * 0.08);
                }
                let shine = outside(i, world + turn(best.n, c, -sn) * 0.002, turn(r, c, -sn), 1.0);
                sum += shine * f;
                if (best.n.y > 0.5) {
                    mirrored = shine;
                }
            } else {
                sum += carry * f * trapped(mirrored, o.y, s.at.w);
            }
            met = true;
            carry *= 1.0 - f;
            if (abs(best.n.y) < 0.5) {
                let look = edge_look(which, best.q, turn(o, c, -sn) + s.at.xyz, turn(d, c, -sn), s.at.w);
                sum += carry * look.rgb * look.w;
                carry *= 1.0 - look.w;
            } else {
                // Dust and the last of the polish on the faces.
                let speck = textureSampleLevel(detail, tiled, best.q.xz * 1.7 + f32(which) * 0.31, 0.0);
                let film = 0.010 + 0.05 * smoothstep(0.55, 0.9, speck.b) + 0.5 * smoothstep(0.990, 0.999, speck.a);
                sum += carry * glow_tint(o.y) * inner_glow(o.y, s.at.w) * film;
                if (which == first + count - 1 && s.turn.w > 0.70 && i > 0 && best.n.y > 0.5) {
                    // Some stacks end in a satin plate that holds the light.
                    let satin = 0.55 + 0.25 * speck.g;
                    sum += carry * glow_tint(o.y * 0.6) * s.at.w * g.p[17].y * satin * 0.75;
                    carry *= 1.0 - satin;
                }
            }
            d = refract(d, best.n, 1.0 / 1.52);
            inside = which;
        } else {
            let h = meet_plate(inside, o, d, true);
            carry *= exp(-vec3<f32>(2.3, 0.35, 1.15) * g.p[11].z * h.t);
            if (events > 8) {
                sum += carry * bubbles(inside, o, d, h.t) * glow_tint(o.y) * (inner_glow(o.y, s.at.w) + 0.02);
            }
            // The glass itself carries a little light.
            sum += carry * glow_tint(o.y) * inner_glow(o.y, s.at.w) * h.t * 0.20;
            o = o + d * h.t;
            if (abs(h.n.y) < 0.5) {
                let look = edge_look(inside, h.q, turn(o, c, -sn) + s.at.xyz, turn(d, c, -sn), s.at.w);
                sum += carry * look.rgb * look.w;
                carry *= 1.0 - look.w;
            }
            let out = refract(d, -h.n, 1.52);
            if (dot(out, out) < 0.5) {
                d = reflect(d, h.n);
            } else {
                let f = fresnel(dot(h.n, out), 0.043);
                sum += carry * f * trapped(mirrored, o.y, s.at.w);
                carry *= 1.0 - f;
                d = out;
                last = inside;
                inside = -1;
            }
            o += d * 1.0e-5;
        }
        if (max(carry.x, max(carry.y, carry.z)) < 0.02) {
            carry = vec3<f32>(0.0);
            break;
        }
    }
    if (!met) {
        return vec4<f32>(0.0);
    }
    if (left) {
        let world = turn(o, c, -sn) + s.at.xyz;
        sum += carry * outside(i, world, turn(d, c, -sn), 0.0);
    } else if (carry.y > 0.0) {
        // Out of steps in the stack: on its way down the rest still finds the panel, if that lies
        // straight ahead.
        let t = o.y / max(-d.y, 1.0e-3);
        let q = o + d * t;
        let over = step(d.y, -0.05) * smoothstep(0.0, -0.03, max(abs(q.x) - s.size.x, abs(q.z) - s.size.z));
        let panel = exp(-vec3<f32>(2.3, 0.35, 1.15) * g.p[11].z * t) * s.at.w * g.p[11].x * 0.4;
        sum += carry * mix(glow_tint(o.y) * inner_glow(o.y, s.at.w) * 0.5, panel, over);
    }
    return vec4<f32>(sum, 1.0);
}

struct GlassOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) @interpolate(flat) stack: u32,
};

@vertex
fn vs_glass(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> GlassOut {
    // A unit box, two triangles a face, counter-clockwise from outside.
    let face = v / 6u;
    var corner = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, 1.0), vec2<f32>(-1.0, 1.0),
    )[v % 6u];
    let side = select(-1.0, 1.0, face % 2u == 1u);
    corner.x *= side;
    var p: vec3<f32>;
    if (face < 2u) {
        p = vec3<f32>(side, corner.y, -corner.x);
    } else if (face < 4u) {
        p = vec3<f32>(corner.x, side, -corner.y);
    } else {
        p = vec3<f32>(corner.x, corner.y, side);
    }
    let s = g.stacks[i];
    let local = vec3<f32>(p.x * s.size.x, (p.y * 0.5 + 0.5) * s.size.y, p.z * s.size.z);
    var out: GlassOut;
    out.world = turn(local, s.turn.x, -s.turn.y) + s.at.xyz;
    out.pos = view.vp * vec4<f32>(out.world, 1.0);
    out.stack = i;
    return out;
}

@fragment
fn fs_glass(in: GlassOut) -> @location(0) vec4<f32> {
    let way = in.world - view.eye.xyz;
    let distance = length(way);
    let dir = way / distance;
    let mirrored = view.fwd.w > 0.5;
    var events = select(select(8, 14, distance < 5.0), select(5, 8, distance < 5.0), mirrored);
    if (THRIFT) {
        events = select(select(4, 8, distance < 3.2), 3, mirrored);
        if (distance > select(5.0, 3.0, mirrored)) {
            // Too small for the difference to show.
            let far = far_stack(i32(in.stack), view.eye.xyz, dir, 1.0e4);
            if (far.w < 0.5) {
                discard;
            }
            return vec4<f32>(haze(far.rgb, distance), dot(way, view.fwd.xyz));
        }
    }
    let c = trace_glass(i32(in.stack), view.eye.xyz, dir, distance - 0.0005, events);
    if (c.w < 0.5) {
        discard;
    }
    return vec4<f32>(haze(c.rgb, distance), dot(way, view.fwd.xyz));
}

// ---- the room

struct RoomIn {
    @location(0) pos: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) light: vec2<f32>,
    @location(3) data: u32,
    @location(4) tint: vec4<f32>,
    @location(5) glow: f32,
};

struct RoomOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) light: vec2<f32>,
    @location(3) normal: vec3<f32>,
    @location(4) tint: vec3<f32>,
    @location(5) glow: f32,
    @location(6) @interpolate(flat) data: u32,
};

fn normal_of(i: u32) -> vec3<f32> {
    let s = select(-1.0, 1.0, (i & 1u) == 1u);
    if (i < 2u) {
        return vec3<f32>(s, 0.0, 0.0);
    }
    if (i < 4u) {
        return vec3<f32>(0.0, s, 0.0);
    }
    return vec3<f32>(0.0, 0.0, s);
}

fn tilt(v: vec3<f32>, a: f32) -> vec3<f32> {
    let c = cos(a);
    let s = sin(a);
    return vec3<f32>(v.x, c * v.y - s * v.z, s * v.y + c * v.z);
}

struct Pose {
    p: vec3<f32>,
    n: vec3<f32>,
};

// The barman, who looks up now and then, and the squids.
fn pose(bone: u32, mat: u32, p: vec3<f32>, n: vec3<f32>) -> Pose {
    let t = view.eye.w;
    var out: Pose;
    if (bone <= 2u) {
        let stand = g.p[15].xyz;
        let body = -0.16;
        if (bone == 1u) {
            out.p = stand + turn(p, cos(body), sin(body));
            out.n = turn(n, cos(body), sin(body));
            return out;
        }
        let head = stand + vec3<f32>(0.0, 38.0 * PX, 0.0);
        // The real eye: the mirror image must see him look at the same place.
        let eye = vec3<f32>(view.eye.x, max(view.eye.y, 2.0 * TOP - view.eye.y), view.eye.z);
        let to = eye - head;
        let slot = floor(t / 19.0);
        let into = fract(t / 19.0) * 19.0;
        let looks = step(0.35, hash1(u32(slot) + 17u));
        let k = looks * smoothstep(3.0, 4.6, into) * (1.0 - smoothstep(12.0, 14.0, into));
        let yaw = mix(-0.16 + 0.10 * sin(t * 0.11), atan2(to.x, to.z), k);
        let down = mix(0.42 + 0.03 * sin(t * 0.7), -atan2(to.y, length(to.xz)), k);
        out.p = head + turn(tilt(p, down), cos(yaw), sin(yaw));
        out.n = turn(tilt(n, down), cos(yaw), sin(yaw));
        return out;
    }
    let id = f32(bone - 3u);
    let phase = id * 2.1;
    let beat = t * (0.9 + 0.13 * id) + phase;
    var q = p;
    if (mat == 12u) {
        // The arms open and close around their root.
        let root = -8.0 * PX;
        let reach = max(root - p.y, 0.0);
        let open = 0.35 + 0.30 * sin(beat);
        let away = normalize(vec2<f32>(p.x, p.z) + vec2<f32>(1.0e-4));
        q = vec3<f32>(p.x + away.x * reach * open, root - reach * (1.0 - 0.25 * open), p.z + away.y * reach * open);
    }
    let lean = 0.9 * sin(t * 0.07 + phase * 1.7);
    q = vec3<f32>(cos(lean) * q.x - sin(lean) * q.y, sin(lean) * q.x + cos(lean) * q.y, q.z);
    let nn = vec3<f32>(cos(lean) * n.x - sin(lean) * n.y, sin(lean) * n.x + cos(lean) * n.y, n.z);
    let yaw = t * 0.05 + phase;
    let size = 0.62;
    let path = vec3<f32>(
        -1.0 + 2.9 * sin(t * (0.041 + 0.007 * id) + phase * 2.0),
        2.1 + 0.55 * sin(t * 0.083 + phase * 1.3) + 0.06 * sin(beat),
        -23.2 + 0.6 * cos(t * 0.053 + phase),
    );
    out.p = path + turn(q * size, cos(yaw), sin(yaw));
    out.n = turn(nn, cos(yaw), sin(yaw));
    return out;
}

@vertex
fn vs_room(in: RoomIn) -> RoomOut {
    let mat = (in.data >> 12u) & 63u;
    let bone = (in.data >> 18u) & 63u;
    var p = in.pos;
    var n = normal_of((in.data >> 8u) & 7u);
    if (bone > 0u) {
        let moved = pose(bone, mat, p, n);
        p = moved.p;
        n = moved.n;
    }
    var out: RoomOut;
    out.world = p;
    out.pos = view.vp * vec4<f32>(p, 1.0);
    out.uv = in.uv;
    out.light = in.light;
    out.normal = n;
    out.tint = in.tint.rgb;
    out.glow = in.glow;
    out.data = in.data;
    return out;
}

// A block texture: hard pixels up close without crawling edges, mip levels further away.
fn block_texel(uv: vec2<f32>, layer: u32) -> vec4<f32> {
    let dx = dpdx(uv) * 0.7;
    let dy = dpdy(uv) * 0.7;
    let p = uv * 16.0;
    let w = clamp(fwidth(p), vec2<f32>(1.0e-4), vec2<f32>(1.0));
    let seam = floor(p + 0.5);
    let q = seam + clamp((p - seam) / w, vec2<f32>(-0.5), vec2<f32>(0.5));
    return textureSampleGrad(blocks, pixels, q / 16.0, layer, dx, dy);
}

fn sheen_at(p: vec2<f32>) -> vec4<f32> {
    let r = g.p[13];
    let uv = vec2<f32>((p.x - r.x) / (r.y - r.x), (p.y - r.z) / (r.w - r.z));
    return textureSampleLevel(sheen, clamped, uv, 0.0);
}

// The water's light on a surface `reach` blocks below or above the water, through tile `uv`.
fn ripples(uv: vec2<f32>, lod: f32) -> f32 {
    return textureSampleLevel(t3, tiled, uv, lod).r;
}

// A drop of water on the counter: the slope of its dome, its height, and how much of the pixel it
// covers.
fn drop_at(p: vec2<f32>) -> vec4<f32> {
    let cells = 9.0;
    let cell = floor(p * cells);
    let id = vec2<i32>(cell);
    let kind = hash2(id, 71u);
    if (kind > 0.20) {
        return vec4<f32>(0.0);
    }
    let r = mix(0.05, 0.17, kind * 5.0 * hash2(id, 72u));
    let at = cell + 0.25 + 0.5 * vec2<f32>(hash2(id, 73u), hash2(id, 74u));
    let d = (p * cells - at) / r;
    let l = dot(d, d);
    if (l > 1.0) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(d, sqrt(1.0 - l) + 0.35, smoothstep(1.0, 0.75, l));
}

fn ring_at(p: vec2<f32>) -> f32 {
    var rings = array<vec4<f32>, 3>(
        vec4<f32>(0.80, -0.72, 0.105, 0.9), vec4<f32>(1.52, -1.72, 0.095, 0.6), vec4<f32>(0.34, -1.88, 0.11, 0.7),
    );
    var sum = 0.0;
    for (var i = 0; i < 3; i++) {
        let d = p - rings[i].xy;
        let l = length(d);
        if (l < 0.2) {
            let a = atan2(d.y, d.x) / TAU + 0.5;
            let wet = 0.12 + 0.88 * smoothstep(0.40, 0.75, tile_noise(vec2<f32>(a * 9.0, f32(i)), vec2<i32>(9, 8), 53u));
            let wide = 0.004 + 0.003 * wet;
            sum += rings[i].w * wet * smoothstep(wide, wide * 0.3, abs(l - rings[i].z));
        }
    }
    return sum;
}

// The polished counter: what it mirrors, the obsidian under the polish, and what lies on it.
fn counter(p: vec3<f32>, footprint: vec2<f32>, stone: vec3<f32>, frag: vec2<f32>, light: vec3<f32>, way: vec3<f32>, distance: f32) -> vec3<f32> {
    let glow = sheen_at(p.xz).rgb;
    let depth = dot(way, view.fwd.xyz);
    let cosine = -way.y / distance;
    // The tops of the blocks never lie quite level, and polish is never quite flat.
    let cell = vec2<i32>(floor(p.xz));
    let lie = vec2<f32>(hash2(cell, 5u), hash2(cell, 6u)) - 0.5;
    let wave = textureSampleLevel(detail, tiled, p.xz * 0.23, 2.0).g - textureSampleLevel(detail, tiled, p.xz * 0.23 + 0.31, 2.0).g;
    let uv = frag * view.size.zw;
    let first = textureSampleLevel(t0, clamped, uv, 0.0).a;
    let beyond = max(first - depth, 0.0);
    let spread = beyond / max(first, 0.1);
    let bend = (lie * 0.010 + vec2<f32>(wave) * vec2<f32>(0.006, 0.010)) * spread;
    let smudge = textureSampleLevel(detail, tiled, p.xz * 0.9, 0.0);
    let smear = smoothstep(0.45, 0.85, smudge.b) * g.p[12].w;
    let blur = (0.0022 + 0.006 * smear) * g.p[12].y * spread * view.size.y;
    // The lighter path has a smaller mirror picture, which needs more smoothing far away.
    let lod = log2(1.0 + blur) + select(0.0, 0.3 + spread, THRIFT);
    // Four taps on a turning cross smooth the mip levels' squares.
    let a = fract(52.9829189 * fract(dot(frag + view.right.w * 5.588238, vec2<f32>(0.06711056, 0.00583715)))) * TAU;
    let step = vec2<f32>(cos(a), sin(a)) * blur * 0.7 * view.size.zw;
    // Bright taps count less: a small lamp must not flash as the cross turns over it.
    var seen = compress(textureSampleLevel(t0, clamped, uv + bend + step, lod).rgb);
    seen += compress(textureSampleLevel(t0, clamped, uv + bend - step, lod).rgb);
    seen += compress(textureSampleLevel(t0, clamped, uv + bend + vec2<f32>(-step.y, step.x), lod).rgb);
    seen += compress(textureSampleLevel(t0, clamped, uv + bend + vec2<f32>(step.y, -step.x), lod).rgb);
    seen = expand(seen * 0.25);
    let f = fresnel(cosine, g.p[12].x) * (1.0 - 0.25 * smear);
    var c = seen * f;
    // Drops: each a small dome that shows the room upside down, and a spark on its far side.
    let drop = drop_at(p.xz);
    if (drop.w > 0.0) {
        let look = way / distance;
        let dome = normalize(vec3<f32>(drop.x, drop.z, drop.y));
        let r = reflect(look, dome);
        let up = vec3<f32>(r.x, abs(r.y), r.z);
        let body = textureSampleLevel(t0, clamped, uv + bend - drop.xy * vec2<f32>(0.010, 0.016), 1.0).rgb;
        let shine = surroundings(p, up, 0.5) * fresnel(-dot(look, dome), 0.05);
        let lens = glow * smoothstep(0.2, 1.0, dot(dome.xz, -normalize(look.xz)) + 0.4) * 0.8;
        c = mix(c, body * f * 1.3 + shine * 1.5 + lens, drop.w);
    }
    // The rings wet glasses left behind.
    let ring = ring_at(p.xz);
    c += (light * 0.12 + glow * 0.10 + seen * 0.03) * ring;
    c += stone * (light + glow * 1.4) * g.p[12].z;
    // Skin grease and dust hold a little of the light that passes over them.
    c += (light * 0.5 + glow) * (smear * 0.010 + smoothstep(0.990, 0.999, smudge.a) * 0.10);
    // The joints between the blocks.
    let joint = abs(fract(p.xz + 0.5) - 0.5);
    let width = max(footprint, vec2<f32>(0.0012));
    let line = max(1.0 - joint.x / width.x, 1.0 - joint.y / width.y) * clamp(0.0025 / max(width.y, width.x), 0.0, 1.0);
    c *= 1.0 - 0.45 * clamp(line, 0.0, 1.0);
    return c;
}

@fragment
fn fs_room(in: RoomOut) -> @location(0) vec4<f32> {
    let layer = in.data & 255u;
    let side = (in.data >> 8u) & 7u;
    let mat = (in.data >> 12u) & 63u;
    let way = in.world - view.eye.xyz;
    let distance = length(way);
    let depth = dot(way, view.fwd.xyz);
    let map_size = vec2<f32>(textureDimensions(light_map));
    let lamps = textureSampleLevel(light_map, clamped, in.light / map_size, 0.0);
    let light = group_light(lamps);
    let texel = block_texel(in.uv, layer);
    let along = dpdx(in.uv);
    let across = dpdy(in.uv);
    let footprint = fwidth(in.world.xz);
    let n = normalize(in.normal);
    let beat = pulse();
    var c = texel.rgb * in.tint * light;
    switch mat {
        case 1u, 13u, 14u: {
            // Lamps: the light group's colour through the texture.
            var tone = vec3<f32>(0.0);
            if (mat == 1u) {
                tone = mix(g.p[0].rgb, vec3<f32>(0.55, 0.8, 1.0), 0.25) * beat.x;
            } else if (mat == 13u) {
                tone = mix(g.p[3].rgb, vec3<f32>(1.0, 0.85, 0.6), 0.4) * 2.0 * beat.w;
            } else {
                tone = g.p[1].rgb * beat.y;
            }
            c = texel.rgb * tone * in.glow * 3.0;
        }
        case 2u: {
            if (side == 3u) {
                c = counter(in.world, footprint, texel.rgb, in.pos.xy, light, way, distance);
            } else {
                c = c * 1.2;
            }
        }
        case 4u: {
            // Bottles: light comes through the liquid from behind and from above.
            let liquid = clamp((1.0 - texel.a) * 2.0, 0.0, 1.0);
            let rgb = texel.rgb * in.tint;
            let lit = max(luma(light) * 1.6, 0.05);
            // Each pixel of the bottle is turned a little, as if the bottle were round.
            let look = way / distance;
            let cell = floor(fract(in.uv) * 16.0 + 0.001) + 0.5;
            let side_on = vec3<f32>(-look.z, 0.0, look.x);
            let round = normalize(n + side_on * (cell.x - 8.0) * 0.11 + vec3<f32>(0.0, (8.0 - cell.y) * 0.05, 0.0));
            let r = reflect(look, round);
            let f = 0.05 + 0.6 * pow(1.0 - clamp(-dot(look, round), 0.0, 1.0), 4.0);
            let through = surroundings(in.world, refract(look, round, 0.75), 2.0);
            let rim = abs(cell.x - 8.0) / 6.0;
            let glass = rgb * light * (0.12 + 0.30 * rim * rim) + through * rgb * 0.55;
            let filled = rgb * light * 2.4 + rgb * rgb * lit * 3.4 + rgb * through * 0.4;
            c = mix(glass, filled, liquid) + surroundings(in.world, r, 1.5) * f;
        }
        case 5u: {
            // The ceiling, and the water's light sliding over it.
            let lod = clamp(log2(distance * 0.16), 0.0, 3.0);
            // Two layers whose shares wander, so that the tile never shows.
            let a = ripples(in.world.xz / g.p[10].y, lod);
            let b = ripples(in.world.zx / (g.p[10].y * 1.37) + 0.37, lod);
            let clouds = textureSampleLevel(detail, tiled, in.world.xz * 0.031 + view.eye.w * vec2<f32>(0.0011, 0.0007), 1.0).g;
            let water = mix(a, b, smoothstep(0.35, 0.65, clouds)) * (0.35 + 0.9 * clouds);
            let place = smoothstep(-7.0, 0.5, in.world.x) * (0.55 + 0.45 * smoothstep(-2.0, -14.0, in.world.z));
            let paint = mix(texel.rgb * in.tint, vec3<f32>(luma(texel.rgb)), 0.45);
            c += paint * vec3<f32>(0.22, 0.62, 1.0) * water * place * g.p[10].x * beat.y;
        }
        case 6u, 11u, 12u: {
            // In the tank: water between the pane and the thing, and rays from above.
            let front = g.p[16].z;
            let deep = max(front - in.world.z, 0.0);
            let rays = ripples(vec2<f32>(in.world.x * 0.22 + in.world.y * 0.05, in.world.z * 0.22), 1.0);
            var rgb = texel.rgb;
            if (mat != 6u) {
                rgb = textureSampleGrad(mobs, clamped, in.uv, layer, along, across).rgb;
            }
            let top = 0.35 + 0.65 * smoothstep(0.6, 3.6, in.world.y);
            let lit = g.p[1].rgb * 2.2 * top * (0.5 + 0.7 * rays) + vec3<f32>(0.1, 0.3, 0.4) * top;
            c = rgb * lit * in.glow * beat.y;
            let water = vec3<f32>(0.010, 0.10, 0.30) * (0.4 + 1.2 * top) * beat.y;
            c = mix(water, c, exp(-deep * vec3<f32>(0.55, 0.28, 0.20)));
            // Its lights are at the bar's end, and the water swallows them on the way.
            c *= g.p[20].z * smoothstep(g.p[20].x, g.p[20].y, in.world.x);
        }
        case 7u: {
            // The barman: black, with the niches' light on his edge.
            let mob = textureSampleGrad(mobs, clamped, in.uv, layer, along, across);
            let look = -way / distance;
            let rim = pow(1.0 - abs(dot(n, look)), 3.0);
            let from_niche = clamp(dot(n, normalize(vec3<f32>(0.8, 0.35, -0.3))) * 0.6 + 0.4, 0.0, 1.0);
            c = mob.rgb * light * (1.5 + 3.0 * from_niche) + (light * 0.3 + g.p[0].rgb * 0.10 * beat.x) * rim * (1.0 - 0.85 * abs(n.y))
                * (0.30 + 0.70 * smoothstep(1.7, 2.7, in.world.y));
        }
        case 8u: {
            let mob = textureSampleGrad(mobs, clamped, in.uv, layer, along, across);
            // He blinks, seldom.
            let slot = floor(view.eye.w / 11.0);
            let into = view.eye.w - slot * 11.0 - 2.0 - 7.0 * hash1(u32(slot) + 301u);
            let shut = smoothstep(0.0, 0.05, into) - smoothstep(0.12, 0.20, into);
            c = mob.rgb * mob.a * in.glow * (1.0 - 0.97 * shut);
            if (max(mob.r, max(mob.g, mob.b)) * mob.a < 0.02) {
                discard;
            }
        }
        case 9u: {
            // A waxed floor.
            let look = way / distance;
            let r = reflect(look, n);
            let f = fresnel(-dot(look, n), 0.03);
            c += surroundings(in.world, r, 2.0) * f * 0.35;
        }
        case 10u: {
            c = texel.rgb * light * 0.9 + g.p[0].rgb * 0.10 * beat.x;
        }
        default: {}
    }
    if (mat != 2u) {
        c *= dusk(in.world);
    }
    return vec4<f32>(haze(c, distance), depth);
}

// ---- the small things in the air

struct MoteOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) colour: vec4<f32>,
};

@vertex
fn vs_mote(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> MoteOut {
    let corner = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, 1.0), vec2<f32>(-1.0, 1.0),
    )[v];
    let t = view.eye.w;
    let r = vec4<f32>(hash1(i * 4u + 1u), hash1(i * 4u + 2u), hash1(i * 4u + 3u), hash1(i * 4u + 4u));
    var p = vec3<f32>(0.0);
    var size = 0.0;
    var colour = vec4<f32>(0.0);
    if (i < 88u) {
        // Dust in the light over the counter.
        p = vec3<f32>(
            -0.4 + 3.2 * r.x + 0.25 * sin(t * (0.05 + 0.05 * r.y) + r.z * TAU),
            1.1 + 1.6 * fract(r.y + t * 0.004 * (0.5 + r.w)),
            0.2 - 8.0 * r.z + 0.25 * sin(t * (0.04 + 0.05 * r.w) + r.x * TAU),
        );
        size = 0.0022 + 0.0026 * r.w;
        let blink = 0.5 + 0.5 * sin(t * (0.3 + 0.5 * r.x) + r.y * TAU);
        colour = vec4<f32>(vec3<f32>(0.35, 0.55, 0.75) * blink * 0.35, 0.0);
    } else {
        // Notes from the jukebox: one every few seconds, each with its own colour.
        let every = 3.4;
        let n = f32(i - 88u);
        let clock = t / every + n;
        let age = fract(clock / 8.0) * 8.0 * every;
        let id = u32(floor(clock / 8.0)) * 8u + (i - 88u);
        let live = step(age, 2.4) * step(0.35, hash1(id + 501u));
        let hue = hash1(id + 77u);
        let tone = vec3<f32>(
            0.55 + 0.45 * sin(TAU * hue),
            0.55 + 0.45 * sin(TAU * (hue + 0.333)),
            0.55 + 0.45 * sin(TAU * (hue + 0.667)),
        );
        p = g.p[14].xyz + vec3<f32>(-0.15 - 0.10 * age, 0.30 * age, 0.4 * (hash1(id + 9u) - 0.5) + 0.05 * sin(age * 3.0));
        size = 0.10 * live;
        colour = vec4<f32>(tone * 0.9 * smoothstep(2.4, 1.6, age) * smoothstep(0.0, 0.2, age), 1.0);
    }
    var out: MoteOut;
    let right = normalize(view.right.xyz);
    let up = normalize(view.up.xyz);
    out.pos = view.vp * vec4<f32>(p + (right * corner.x + up * corner.y) * size, 1.0);
    out.uv = corner;
    out.colour = colour;
    return out;
}

@fragment
fn fs_mote(in: MoteOut) -> @location(0) vec4<f32> {
    if (in.colour.w > 0.5) {
        // The note is the first tile of its part of vanilla's sheet, 8 pixels of 64.
        let cell = vec2<i32>(floor(vec2<f32>(in.uv.x * 0.5 + 0.5, 0.5 - in.uv.y * 0.5) * 7.999));
        let a = textureLoad(mobs, cell, i32(g.counts.w), 0);
        return vec4<f32>(in.colour.rgb * a.rgb * a.a, 0.0);
    }
    let r = dot(in.uv, in.uv);
    return vec4<f32>(in.colour.rgb * max(1.0 - r, 0.0), 0.0);
}

// ---- the water's caustics

struct CausticOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) light: f32,
};

// Where light through the water's surface at `p` (one tile = 1) lands, and how concentrated it is.
fn refracted(p: vec2<f32>, t: f32) -> vec3<f32> {
    var waves = array<vec4<f32>, 7>(
        vec4<f32>(1.0, 2.0, 0.0, 1.0), vec4<f32>(-2.0, 1.0, 1.7, 0.9), vec4<f32>(3.0, -1.0, 4.1, 0.55),
        vec4<f32>(-1.0, -3.0, 2.9, 0.6), vec4<f32>(2.0, 4.0, 5.3, 0.34), vec4<f32>(-4.0, 3.0, 0.8, 0.30),
        vec4<f32>(5.0, 1.0, 3.6, 0.24),
    );
    var shift = vec2<f32>(0.0);
    var xx = 0.0;
    var yy = 0.0;
    var xy = 0.0;
    for (var i = 0; i < 7; i++) {
        let w = waves[i];
        let k = w.xy;
        let l = length(k);
        let phase = TAU * dot(k, p) + w.z + t * (0.55 + 0.45 * sqrt(l)) * g.p[10].z * 2.0;
        let a = 0.0125 * w.w / l;
        shift += k * a * cos(phase);
        let b = -a * TAU * sin(phase);
        xx += k.x * k.x * b;
        yy += k.y * k.y * b;
        xy += k.x * k.y * b;
    }
    let det = (1.0 + xx) * (1.0 + yy) - xy * xy;
    return vec3<f32>(p + shift, 1.0 / max(abs(det), 0.10));
}

@vertex
fn vs_caustic(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> CausticOut {
    let corner = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    )[v];
    let n = 72u;
    let cell = vec2<f32>(f32(i % n), f32(i / n)) + corner;
    let p = cell / f32(n) * 1.3 - 0.15;
    let q = refracted(p, view.eye.w);
    var out: CausticOut;
    out.pos = vec4<f32>(q.x * 2.0 - 1.0, 1.0 - q.y * 2.0, 0.0, 1.0);
    out.light = q.z;
    return out;
}

@fragment
fn fs_caustic(in: CausticOut) -> @location(0) vec4<f32> {
    // A dark floor and bright lines.
    return vec4<f32>(vec3<f32>(max(in.light - 0.45, 0.0) * 0.42), 0.0);
}

// ---- pictures drawn once

struct ScreenOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_screen(@builtin(vertex_index) i: u32) -> ScreenOut {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var out: ScreenOut;
    out.uv = uv;
    out.pos = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    return out;
}

// Surface detail that repeats: r = fine grinding marks along x, g = soft clouds, b = smears and
// finger marks, a = specks.
@fragment
fn fs_detail(in: ScreenOut) -> @location(0) vec4<f32> {
    let uv = in.uv;
    var marks = 0.0;
    marks += tile_noise(uv * vec2<f32>(6.0, 128.0), vec2<i32>(6, 128), 1u) * 0.5;
    marks += tile_noise(uv * vec2<f32>(16.0, 256.0), vec2<i32>(16, 256), 2u) * 0.5;
    var clouds = 0.0;
    var amp = 0.5;
    var cells = 4;
    for (var i = 0; i < 6; i++) {
        clouds += tile_noise(uv * f32(cells), vec2<i32>(cells), 10u + u32(i)) * amp;
        amp *= 0.5;
        cells *= 2;
    }
    clouds = smoothstep(0.2, 0.8, clouds);
    // Smears: clouds stretched along a wandering direction; finger marks: ovals of fine ridges.
    let bend = vec2<f32>(clouds, tile_noise(uv * 8.0, vec2<i32>(8), 31u)) * 0.06;
    var smear = tile_noise((uv + bend) * vec2<f32>(5.0, 22.0), vec2<i32>(5, 22), 33u);
    smear = smoothstep(0.62, 0.95, smear) * tile_noise((uv + bend) * vec2<f32>(20.0, 90.0), vec2<i32>(20, 90), 34u);
    var prints = 0.0;
    for (var i = 0u; i < 7u; i++) {
        let at = vec2<f32>(hash1(i * 3u + 200u), hash1(i * 3u + 201u));
        let a = hash1(i * 3u + 202u) * PI;
        var d = fract(uv - at + 0.5) - 0.5;
        d = vec2<f32>(cos(a) * d.x + sin(a) * d.y, -sin(a) * d.x + cos(a) * d.y);
        let r = length(d / vec2<f32>(0.010, 0.014));
        let warp = tile_noise(uv * 60.0, vec2<i32>(60), 40u + i) * 2.2;
        let ridges = 0.5 + 0.5 * sin(length(d * vec2<f32>(1.0, 0.8) + vec2<f32>(0.0, 0.004)) * 3600.0 + warp);
        prints = max(prints, smoothstep(1.0, 0.7, r) * ridges);
    }
    let speck = hash2(vec2<i32>(in.pos.xy), 77u);
    return vec4<f32>(marks, clouds, max(smear, prints), speck);
}

// The light the stacks leave on the counter around them.
@fragment
fn fs_sheen(in: ScreenOut) -> @location(0) vec4<f32> {
    let r = g.p[13];
    let p = vec2<f32>(mix(r.x, r.y, in.uv.x), mix(r.z, r.w, in.uv.y));
    var sum = 0.0;
    for (var i = 0; i < i32(g.counts.x); i++) {
        let s = g.stacks[i];
        let o = turn(vec3<f32>(p.x - s.at.x, 0.0, p.y - s.at.z), s.turn.x, s.turn.y).xz;
        let away = length(max(abs(o) - s.size.xz, vec2<f32>(0.0)));
        // Light leaves between the plates in fans.
        let a = atan2(o.y, o.x);
        let fan = 0.6 + 0.8 * tile_noise(vec2<f32>((a / TAU + 0.5) * 48.0, f32(i) + 0.5), vec2<i32>(48, 64), 91u);
        sum += s.at.w * (0.55 * exp(-away * 26.0) + 0.16 * fan / (1.0 + away * away * 90.0));
    }
    return vec4<f32>(g.p[2].rgb * sum * g.p[2].w, 1.0);
}

// Half the size, softly.
@fragment
fn fs_shrink(in: ScreenOut) -> @location(0) vec4<f32> {
    let px = 1.0 / vec2<f32>(textureDimensions(t0));
    var c = textureSampleLevel(t0, clamped, in.uv + px * vec2<f32>(-0.75, -0.25), 0.0);
    c += textureSampleLevel(t0, clamped, in.uv + px * vec2<f32>(0.25, -0.75), 0.0);
    c += textureSampleLevel(t0, clamped, in.uv + px * vec2<f32>(0.75, 0.25), 0.0);
    c += textureSampleLevel(t0, clamped, in.uv + px * vec2<f32>(-0.25, 0.75), 0.0);
    return c * 0.25;
}

// ---- accumulation: every frame looks through another part of the pixel

fn compress(c: vec3<f32>) -> vec3<f32> {
    return c / (1.0 + luma(c));
}

fn expand(c: vec3<f32>) -> vec3<f32> {
    return c / max(1.0 - luma(c), 0.001);
}

// The last picture at `uv` with a sharp filter (Catmull-Rom in five taps).
fn history_at(uv: vec2<f32>) -> vec4<f32> {
    let size = view.full.xy;
    let p = uv * size;
    let c = floor(p - 0.5) + 0.5;
    let f = p - c;
    let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    let w12 = w1 + w2;
    let a = (c - 1.0) * view.full.zw;
    let b = (c + w2 / w12) * view.full.zw;
    let d = (c + 2.0) * view.full.zw;
    var sum = textureSampleLevel(t1, clamped, b, 0.0) * w12.x * w12.y;
    var w = w12.x * w12.y;
    sum += textureSampleLevel(t1, clamped, vec2<f32>(b.x, a.y), 0.0) * w12.x * w0.y;
    w += w12.x * w0.y;
    sum += textureSampleLevel(t1, clamped, vec2<f32>(a.x, b.y), 0.0) * w0.x * w12.y;
    w += w0.x * w12.y;
    sum += textureSampleLevel(t1, clamped, vec2<f32>(d.x, b.y), 0.0) * w3.x * w12.y;
    w += w3.x * w12.y;
    sum += textureSampleLevel(t1, clamped, vec2<f32>(b.x, d.y), 0.0) * w12.x * w3.y;
    w += w12.x * w3.y;
    return max(sum / w, vec4<f32>(0.0));
}

@fragment
fn fs_accumulate(in: ScreenOut) -> @location(0) vec4<f32> {
    let size = view.size.xy;
    // Where this point lies in the shifted picture.
    let p = (in.uv + view.jitter.xy) * size;
    let base = vec2<i32>(floor(p));
    let limit = vec2<i32>(size) - 1;
    var sum = vec4<f32>(0.0);
    var weight = 0.0;
    var m1 = vec3<f32>(0.0);
    var m2 = vec3<f32>(0.0);
    var near = 1.0e9;
    var count = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            if (THRIFT && x * y != 0) {
                continue;
            }
            count += 1.0;
            let at = base + vec2<i32>(x, y);
            let s = textureLoad(t0, clamp(at, vec2<i32>(0), limit), 0);
            let c = compress(max(s.rgb, vec3<f32>(0.0)));
            let d = vec2<f32>(at) + 0.5 - p;
            let w = exp(-dot(d, d) * 2.2);
            sum += vec4<f32>(c, s.a) * w;
            weight += w;
            m1 += c;
            m2 += c * c;
            near = min(near, s.a);
        }
    }
    let now = sum.rgb / weight;
    let depth = near;
    if (view.jitter.z < 0.5) {
        return vec4<f32>(expand(now), depth);
    }
    let ndc = vec2<f32>(in.uv.x * 2.0 - 1.0, 1.0 - in.uv.y * 2.0);
    let world = view.eye.xyz + (view.fwd.xyz + view.right.xyz * ndc.x + view.up.xyz * ndc.y) * depth;
    let clip = view.prev * vec4<f32>(world, 1.0);
    let old_uv = vec2<f32>(clip.x / clip.w * 0.5 + 0.5, 0.5 - clip.y / clip.w * 0.5);
    if (any(old_uv < vec2<f32>(0.0)) || any(old_uv > vec2<f32>(1.0))) {
        return vec4<f32>(expand(now), depth);
    }
    let old = history_at(old_uv);
    let mean = m1 / count;
    // The lighter path sees fewer neighbours, so what they show may vary more.
    let spread = sqrt(max(m2 / count - mean * mean, vec3<f32>(0.0))) * select(1.35, 2.2, THRIFT) + 0.002;
    let kept = clamp(compress(old.rgb), mean - spread, mean + spread);
    // A sample close to this pixel's middle says more than one from its corner.
    let q = fract(p) - 0.5;
    let share = mix(0.05, 0.12, exp(-dot(q, q) * 4.0));
    return vec4<f32>(expand(mix(kept, now, share)), depth);
}

// ---- focus

// How far out of focus a depth is: -1 near the lens .. 1 far away.
fn blur_of(depth: f32) -> f32 {
    let at = dot(g.p[6].xyz - view.eye.xyz, view.fwd.xyz);
    let k = (1.0 - at / max(depth, 0.05)) * g.p[6].w;
    return clamp(k, -1.0, 1.0);
}

@fragment
fn fs_half(in: ScreenOut) -> @location(0) vec4<f32> {
    let px = view.full.zw * 0.5;
    var c = vec3<f32>(0.0);
    var w = 0.0;
    var depth = 1.0e9;
    for (var i = 0; i < 4; i++) {
        let o = vec2<f32>(f32(i & 1) * 2.0 - 1.0, f32(i >> 1u) * 2.0 - 1.0);
        let s = textureSampleLevel(t0, clamped, in.uv + o * px, 0.0);
        let k = 1.0 / (1.0 + luma(s.rgb));
        c += s.rgb * k;
        w += k;
        depth = min(depth, s.a);
    }
    return vec4<f32>(c / w, blur_of(depth));
}

@fragment
fn fs_focus(in: ScreenOut) -> @location(0) vec4<f32> {
    let size = vec2<f32>(textureDimensions(t0));
    let most = size.y * 0.016;
    let mid = textureSampleLevel(t0, clamped, in.uv, 0.0);
    let own = abs(mid.a) * most;
    var sum = mid.rgb;
    var weight = 1.0;
    var front = 0.0;
    let taps = select(26, 14, THRIFT);
    for (var i = 0; i < taps; i++) {
        let r = sqrt((f32(i) + 0.6) / f32(taps)) * most;
        let a = f32(i) * 2.39996323;
        let s = textureSampleLevel(t0, clamped, in.uv + vec2<f32>(cos(a), sin(a)) * r / size, 0.0);
        var reach = abs(s.a) * most;
        // What lies behind this point must not spill over it further than it is blurred itself.
        if (s.a > mid.a) {
            reach = min(reach, own);
        }
        let w = smoothstep(r - 1.0, r + 1.0, reach + 0.5);
        sum += s.rgb * w;
        weight += w;
        if (s.a < -0.05) {
            front += w;
        }
    }
    let spill = clamp(front / f32(taps) * 2.0, 0.0, 1.0);
    let amount = max(smoothstep(0.6, 2.0, own), spill);
    return vec4<f32>(sum / weight, amount);
}

// ---- bloom

@fragment
fn fs_bloom_down(in: ScreenOut) -> @location(0) vec4<f32> {
    let px = 1.0 / vec2<f32>(textureDimensions(t0));
    var c = textureSampleLevel(t0, clamped, in.uv, 0.0).rgb * 0.25;
    c += textureSampleLevel(t0, clamped, in.uv + px * vec2<f32>(-1.0, -1.0), 0.0).rgb * 0.125;
    c += textureSampleLevel(t0, clamped, in.uv + px * vec2<f32>(1.0, -1.0), 0.0).rgb * 0.125;
    c += textureSampleLevel(t0, clamped, in.uv + px * vec2<f32>(-1.0, 1.0), 0.0).rgb * 0.125;
    c += textureSampleLevel(t0, clamped, in.uv + px * vec2<f32>(1.0, 1.0), 0.0).rgb * 0.125;
    c += textureSampleLevel(t0, clamped, in.uv + px * vec2<f32>(-2.0, 0.0), 0.0).rgb * 0.0625;
    c += textureSampleLevel(t0, clamped, in.uv + px * vec2<f32>(2.0, 0.0), 0.0).rgb * 0.0625;
    c += textureSampleLevel(t0, clamped, in.uv + px * vec2<f32>(0.0, -2.0), 0.0).rgb * 0.0625;
    c += textureSampleLevel(t0, clamped, in.uv + px * vec2<f32>(0.0, 2.0), 0.0).rgb * 0.0625;
    return vec4<f32>(c, 1.0);
}

@fragment
fn fs_bloom_up(in: ScreenOut) -> @location(0) vec4<f32> {
    let px = 1.0 / vec2<f32>(textureDimensions(t0));
    var c = textureSampleLevel(t0, clamped, in.uv, 0.0).rgb * 0.25;
    for (var i = 0; i < 4; i++) {
        let o = vec2<f32>(f32(i & 1) * 2.0 - 1.0, f32(i >> 1u) * 2.0 - 1.0);
        c += textureSampleLevel(t0, clamped, in.uv + px * o * 0.75, 0.0).rgb * 0.1875;
    }
    return vec4<f32>(c, 1.0);
}

// The brightest lights drawn out sideways, as a wide-screen lens does.
@fragment
fn fs_streak(in: ScreenOut) -> @location(0) vec4<f32> {
    let px = 1.0 / vec2<f32>(textureDimensions(t0));
    var c = vec3<f32>(0.0);
    var w = 0.0;
    for (var i = -7; i <= 7; i++) {
        let k = exp(-abs(f32(i)) * 0.28);
        var s = textureSampleLevel(t0, clamped, in.uv + vec2<f32>(f32(i) * 2.0 * px.x, 0.0), 0.0).rgb;
        s = s * smoothstep(0.25, 1.4, luma(s));
        c += s * k;
        w += k;
    }
    return vec4<f32>(c / w, 1.0);
}

// ---- the film

fn picture_at(uv: vec2<f32>) -> vec3<f32> {
    let size = view.full.xy;
    let p = uv * size;
    let c = floor(p - 0.5) + 0.5;
    let f = p - c;
    if (THRIFT) {
        // One tap, drawn towards the nearer texel: crisper than plain filtering, at no cost.
        let near = mix(f, f * f * (3.0 - 2.0 * f), 0.6);
        return textureSampleLevel(t0, clamped, (c + near) * view.full.zw, 0.0).rgb;
    }
    let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    let w12 = w1 + w2;
    let a = (c - 1.0) * view.full.zw;
    let b = (c + w2 / w12) * view.full.zw;
    let d = (c + 2.0) * view.full.zw;
    var sum = textureSampleLevel(t0, clamped, b, 0.0).rgb * w12.x * w12.y;
    var w = w12.x * w12.y;
    sum += textureSampleLevel(t0, clamped, vec2<f32>(b.x, a.y), 0.0).rgb * w12.x * w0.y;
    w += w12.x * w0.y;
    sum += textureSampleLevel(t0, clamped, vec2<f32>(a.x, b.y), 0.0).rgb * w0.x * w12.y;
    w += w0.x * w12.y;
    sum += textureSampleLevel(t0, clamped, vec2<f32>(d.x, b.y), 0.0).rgb * w3.x * w12.y;
    w += w3.x * w12.y;
    sum += textureSampleLevel(t0, clamped, vec2<f32>(b.x, d.y), 0.0).rgb * w12.x * w3.y;
    w += w12.x * w3.y;
    return max(sum / w, vec3<f32>(0.0));
}

// A film's response: a soft toe, a long shoulder, and colours that pale as they burn out.
fn film(c: vec3<f32>) -> vec3<f32> {
    let bleed = mat3x3<f32>(
        vec3<f32>(0.94, 0.03, 0.03), vec3<f32>(0.03, 0.94, 0.03), vec3<f32>(0.045, 0.055, 0.90),
    );
    let x = bleed * c;
    let a = x * (2.51 * x + 0.03);
    let b = x * (2.43 * x + 0.59) + 0.14;
    return clamp(a / b, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn encode(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3<f32>(1.0e-6)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

@fragment
fn fs_composite(in: ScreenOut) -> @location(0) vec4<f32> {
    let uv = in.uv;
    var blurred = textureSampleLevel(t1, clamped, uv, 0.0);
    if (!THRIFT) {
        let step = 0.9 / vec2<f32>(textureDimensions(t1));
        blurred += textureSampleLevel(t1, clamped, uv + vec2<f32>(-step.x, -step.y), 0.0);
        blurred += textureSampleLevel(t1, clamped, uv + vec2<f32>(step.x, -step.y), 0.0);
        blurred += textureSampleLevel(t1, clamped, uv + vec2<f32>(-step.x, step.y), 0.0);
        blurred += textureSampleLevel(t1, clamped, uv + step, 0.0);
        blurred *= 0.2;
    }
    var c = mix(picture_at(uv), blurred.rgb, blurred.a);
    let soft = textureSampleLevel(t2, clamped, uv, 0.0).rgb / 6.0;
    let streak = textureSampleLevel(t3, clamped, uv, 0.0).rgb;
    c = mix(c, soft, g.p[5].x);
    // Light that goes through the film and comes back from its base, red first.
    c += soft * vec3<f32>(1.0, 0.30, 0.10) * g.p[5].y;
    c += streak * vec3<f32>(0.55, 0.85, 1.0) * g.p[5].z;
    c *= g.p[4].x;
    // The left half lies in the dark. The light itself falls off here, before the film sees it, so
    // the haze and the dust go with it and nothing is laid over the picture.
    let lit = smoothstep(g.p[18].x, g.p[18].y, uv.x);
    c *= pow(lit, g.p[18].z);
    let q = (uv - 0.5) * vec2<f32>(1.0, 0.85);
    c *= 1.0 - 0.55 * smoothstep(0.25, 0.85, length(q));
    c = film(c);
    let grey = luma(c);
    c = max(mix(vec3<f32>(grey), c, g.p[4].z), vec3<f32>(0.0));
    var s = encode(c);
    s = mix(vec3<f32>(g.p[4].w), vec3<f32>(1.0), s);
    // Fine grain, strongest in the middle tones, and the dither that hides the steps.
    let frame = u32(view.eye.w * 24.0) % 4096u;
    let at = vec2<i32>(in.pos.xy);
    let shift = vec2<i32>(i32(hash1(frame * 2u + 1u) * 512.0), i32(hash1(frame * 2u + 2u) * 512.0));
    let fine = textureLoad(detail, (at + shift) & vec2<i32>(511), 0).a;
    var coarse = fine;
    if (!THRIFT) {
        coarse = textureLoad(detail, (at / 2 + shift.yx) & vec2<i32>(511), 0).a;
    }
    let level = luma(s);
    s += ((fine - 0.5) * 1.1 + (coarse - 0.5) * 0.6) * g.p[5].w * (0.35 + 0.65 * sqrt(max(level, 0.0))) * (1.0 - 0.6 * level);
    s += (fract(fine * 37.0 + coarse * 11.0) - 0.5) / 255.0;
    s = clamp(s, vec3<f32>(0.0), vec3<f32>(1.0));
    if (view.jitter.w < 0.5) {
        s = pow((s + 0.055) / 1.055, vec3<f32>(2.4));
    }
    return vec4<f32>(s, 1.0);
}
