// The Expo Hall: blocks and cloth from a scene file, a mirror for the floor, hazy air, a film
// finish. See expo.rs for the passes and tools/title-scenes/expo for what the file holds.

struct Frame {
    view_proj: mat4x4<f32>,
    cam_pos: vec4<f32>,
    cam_fwd: vec4<f32>,
    cam_right: vec4<f32>,
    cam_up: vec4<f32>,
    screen: vec4<f32>,
    out_size: vec4<f32>,
    // x = 1 in the mirror image, -1 in the hall; y = the grain's frame; z = the run's seed;
    // w = samples per pixel
    misc: vec4<f32>,
    logo: vec4<f32>,
    params: array<vec4<f32>, 128>,
};

@group(0) @binding(0) var<uniform> F: Frame;
@group(0) @binding(1) var blocks: texture_2d_array<f32>;
@group(0) @binding(2) var tiles: sampler;
@group(0) @binding(3) var smooth_clamp: sampler;
@group(0) @binding(4) var lightmap: texture_2d<f32>;
@group(0) @binding(5) var noise: texture_2d<f32>;
@group(0) @binding(6) var sail_points: texture_2d_array<f32>;
@group(0) @binding(7) var sail_maps: texture_2d_array<f32>;
@group(1) @binding(0) var tex_a: texture_2d<f32>;
@group(1) @binding(1) var tex_b: texture_2d<f32>;
@group(1) @binding(2) var tex_depth: texture_depth_multisampled_2d;
@group(1) @binding(3) var tex_c: texture_2d<f32>;

const PI: f32 = 3.14159265;
const TAU: f32 = 6.2831853;

// Materials (`BLOCK`.. in blocks.py).
const M_BLOCK: u32 = 0u;
const M_EMIT: u32 = 1u;
const M_SCREEN: u32 = 2u;
const M_FLOOR: u32 = 3u;
const M_WINDOW: u32 = 4u;
const M_LINE: u32 = 5u;
const M_GLASS: u32 = 6u;

// Where the numbers sit in `params` (sails.py).
const P_LIGHT0: i32 = 6;
const P_LIGHT1: i32 = 7;
const P_SAIL_SCALE: i32 = 16;
const P_COUNTS: i32 = 20;
const P_CENTRES: i32 = 21;
const P_CENTRE: i32 = 24;
const P_PLACE: i32 = 40;

const HAZE: f32 = 0.0145;
const HAZE_COLOUR: vec3<f32> = vec3<f32>(0.0052, 0.0085, 0.0260);
const NIGHT: vec3<f32> = vec3<f32>(0.10, 0.24, 0.80);
const EXPOSURE: f32 = 1.55;

fn time() -> f32 {
    return F.cam_pos.w;
}

fn in_mirror() -> bool {
    return F.misc.x > 0.0;
}

fn hash21(p: vec2<f32>) -> f32 {
    var q = fract(vec3<f32>(p.xyx) * 0.1031);
    q += dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}

fn hash22(p: vec2<f32>) -> vec2<f32> {
    var q = fract(vec3<f32>(p.xyx) * vec3<f32>(0.1031, 0.1030, 0.0973));
    q += dot(q, q.yzx + 33.33);
    return fract((q.xx + q.yz) * q.zy);
}

/// A slow wave between 0 and 1.
fn drift(period: f32, shift: f32) -> f32 {
    return 0.5 + 0.5 * sin(TAU * fract(time() / period + shift));
}

/// The colour of a group of lamps now: 0 the hero sail's floods, 1 its red ones, 2 and 3 the
/// other sails'. They drift between two filters each.
fn tint(group: i32) -> vec3<f32> {
    switch group {
        case 0: {
            return mix(vec3<f32>(0.018, 0.235, 1.0), vec3<f32>(0.085, 0.12, 1.0), drift(47.0, 0.62));
        }
        case 1: {
            return mix(vec3<f32>(1.0, 0.040, 0.045), vec3<f32>(1.0, 0.025, 0.24), drift(61.0, 0.0));
        }
        case 2: {
            return mix(vec3<f32>(0.03, 0.27, 1.0), vec3<f32>(0.12, 0.10, 1.0), drift(73.0, 0.35));
        }
        default: {
            return mix(vec3<f32>(1.0, 0.05, 0.12), vec3<f32>(0.95, 0.04, 0.45), drift(83.0, 0.6));
        }
    }
}

// ---- light on the blocks ----------------------------------------------------------------------

/// The traced light at a lightmap place, coloured by the lamps' filters.
fn baked(lm: vec2<f32>) -> vec3<f32> {
    let half_y = vec2<f32>(lm.x, lm.y * 0.5);
    let a = textureSampleLevel(lightmap, smooth_clamp, half_y, 0.0);
    let b = textureSampleLevel(lightmap, smooth_clamp, half_y + vec2<f32>(0.0, 0.5), 0.0);
    let s = a * a * F.params[P_LIGHT0];
    let l = b * b * F.params[P_LIGHT1];
    return s.x * tint(0) + s.y * tint(1) + s.z * tint(2) + s.w * tint(3) + l.xyz * vec3<f32>(1.0, 0.94, 0.86)
        + l.w * NIGHT;
}

/// Light from the sails' middles alone, for thin things without a lightmap.
fn from_centres(p: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    var e = vec3<f32>(0.0);
    let count = i32(F.params[P_CENTRES].x);
    for (var i = 0; i < count; i++) {
        let c = F.params[P_CENTRE + 2 * i];
        let v = c.xyz - p;
        let d2 = dot(v, v) + 6.0;
        let wrap = 0.45 + 0.55 * dot(n, v) / sqrt(d2);
        e += tint(i32(F.params[P_CENTRE + 1 + 2 * i].x)) * (c.w * 16.0 * max(wrap, 0.0) / d2);
    }
    return e;
}

/// A block texture with crisp texels whose edges are smoothed over one pixel.
fn tile(uv: vec2<f32>, layer: u32) -> vec4<f32> {
    let px = uv * 16.0;
    let dx = dpdx(px);
    let dy = dpdy(px);
    let w = max(abs(dx) + abs(dy), vec2<f32>(1e-5));
    let seam = floor(px + 0.5);
    let p = seam + clamp((px - seam) / w, vec2<f32>(-0.5), vec2<f32>(0.5));
    return textureSampleGrad(blocks, tiles, p / 16.0, layer, dx / 16.0, dy / 16.0);
}

/// A bad contact: off for a moment, a few flashes, then steady again for a good while.
fn blink(world: vec3<f32>) -> f32 {
    let since = fract(time() / 43.0 + hash21(floor(world.xz * 0.5)));
    let beat = floor(since * 43.0 * 15.0);
    return select(1.0, 0.10 + 0.9 * step(0.55, hash21(vec2<f32>(beat, 7.0))), beat < 17.0);
}

/// Where a bat's flight has taken it, 0 to 1 along its way.
fn flight(s: f32) -> vec3<f32> {
    let a = vec3<f32>(-13.0, 13.5, -46.0);
    let b = vec3<f32>(-9.0, 6.0, -27.0);
    let c = vec3<f32>(6.0, 7.5, -10.0);
    let d = vec3<f32>(17.0, 18.0, -9.0);
    let r = 1.0 - s;
    let wander = vec3<f32>(sin(s * 31.0), sin(s * 47.0 + 1.0), 0.0) * 0.35 * s * r * 4.0;
    return a * (r * r * r) + b * (3.0 * r * r * s) + c * (3.0 * r * s * s) + d * (s * s * s) + wander;
}

fn turn_y(p: vec3<f32>, angle: f32) -> vec3<f32> {
    let c = cos(angle);
    let s = sin(angle);
    return vec3<f32>(p.x * c + p.z * s, p.y, p.z * c - p.x * s);
}

/// A point of the bat (`part`: 3 its head, 4 the body, 5 to 8 the wings) as it is folded now;
/// `moves` is 0 for a direction.
fn fold(p: vec3<f32>, part: i32, moves: f32) -> vec3<f32> {
    var q = p;
    if part == 3 {
        return q;
    }
    let beat = cos(TAU * fract(time() / 0.27)) * 0.80;
    let side = select(-1.0, 1.0, part == 5 || part == 7);
    if part >= 7 {
        let hinge = vec3<f32>(side * 0.75, -0.0625, 0.09375) * moves;
        q = hinge + turn_y(q - hinge, side * beat * 0.5);
    }
    if part >= 5 {
        q = turn_y(q, side * beat);
    }
    // it hangs back from its head
    let lean = 0.80;
    return vec3<f32>(q.x, q.y * cos(lean) + q.z * sin(lean), q.z * cos(lean) - q.y * sin(lean));
}

// ---- meshes ----------------------------------------------------------------------------------

struct BlockIn {
    @location(0) pos: vec4<i32>,
    @location(1) uv: vec2<i32>,
    @location(2) lm: vec2<f32>,
    @location(3) mat: vec4<u32>,
    @location(4) normal: vec4<f32>,
};

struct BlockOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) lm: vec2<f32>,
    @location(3) normal: vec3<f32>,
    @location(4) @interpolate(flat) mat: vec4<u32>,
    @location(5) @interpolate(flat) extra: vec2<f32>,
};

@vertex
fn vs_block(v: BlockIn) -> BlockOut {
    var o: BlockOut;
    var p = vec3<f32>(v.pos.xyz) / 256.0;
    var uv = vec2<f32>(v.uv) / 1024.0;
    var n = v.normal.xyz;
    o.extra = vec2<f32>(1.0, v.normal.w);
    if v.mat.y == M_LINE {
        // A bar: `normal` runs along it; widened to face the eye, and never thinner than a pixel
        // (it fades instead).
        let eye = F.cam_pos.xyz;
        let to_eye = eye - p;
        let along = normalize(n);
        let side = normalize(cross(along, to_eye));
        let depth = max(dot(-to_eye, F.cam_fwd.xyz), 0.1);
        let pixel = 2.0 * length(F.cam_up.xyz) * depth * F.screen.w;
        let radius = f32(v.mat.w) * 0.001;
        let wide = max(radius, pixel * 0.75);
        o.extra.x = radius / wide;
        p += side * (wide * sign(uv.x));
        uv.x = sign(uv.x);
        n = side;
    } else if v.pos.w >= 3 {
        // Now and then a bat crosses the hall.
        let s = (fract(time() / 97.0) * 97.0 - 21.0) / 8.0;
        if s <= 0.0 || s >= 1.0 {
            p = vec3<f32>(0.0, -9.0, 0.0);
        } else {
            let at = flight(s);
            let ahead = normalize((flight(s + 0.01) - at) * vec3<f32>(1.0, 0.6, 1.0));
            let right = normalize(cross(ahead, vec3<f32>(0.0, 1.0, 0.0)));
            let up = cross(right, ahead);
            let q = fold(p, v.pos.w, 1.0) * 0.55;
            p = at + right * q.x + up * q.y - ahead * q.z;
            let m = fold(n, v.pos.w, 0.0);
            n = right * m.x + up * m.y - ahead * m.z;
        }
    } else if v.pos.w == 2 {
        // The exhibit in the glass case turns.
        let middle = F.params[23].xyz;
        let angle = TAU * fract(time() / 17.0);
        let c = cos(angle);
        let s = sin(angle);
        let q = p - middle;
        p = middle + vec3<f32>(q.x * c + q.z * s, q.y + 0.05 * sin(TAU * fract(time() / 5.3)), q.z * c - q.x * s);
        n = vec3<f32>(n.x * c + n.z * s, n.y, n.z * c - n.x * s);
    }
    o.world = p;
    o.clip = F.view_proj * vec4<f32>(p, 1.0);
    o.uv = uv;
    o.lm = v.lm;
    o.normal = n;
    o.mat = v.mat;
    return o;
}

/// Colours are averaged (over a pixel's samples, over the mirror's blur) in a range that a very
/// bright lamp does not dominate: its edges stay smooth and do not sparkle as they move.
fn pack(c: vec3<f32>) -> vec3<f32> {
    return c / (1.0 + max(c.r, max(c.g, c.b)));
}

fn unpack(c: vec3<f32>) -> vec3<f32> {
    return c / max(1.0 - max(c.r, max(c.g, c.b)), 0.01);
}

/// A colour of the hall as its ten-bit target keeps it.
fn stored(s: vec3<f32>) -> vec3<f32> {
    return unpack(s * s);
}

/// What the eye gets through the hazy air from `world`, as the pass's target keeps it.
fn finish(colour: vec3<f32>, world: vec3<f32>) -> vec4<f32> {
    let through = exp(-length(world - F.cam_pos.xyz) * HAZE);
    let c = pack(colour * through + HAZE_COLOUR * 2.0 * (1.0 - through));
    return vec4<f32>(select(sqrt(c), c, in_mirror()), 1.0);
}

/// The night behind the glass: deep blue, paler towards the horizon of the end window.
fn night_sky(world: vec3<f32>) -> vec3<f32> {
    let up = clamp((world.y - 7.0) / 13.0, 0.0, 1.0);
    if world.z > -90.0 {
        // clouds going by above the roof, lit from below
        let at = world.xz * vec2<f32>(0.011, 0.008) + vec2<f32>(fract(time() / 1900.0), 0.0);
        let cloud = textureSampleLevel(noise, tiles, at, 0.0).r;
        return mix(vec3<f32>(0.0035, 0.010, 0.046), vec3<f32>(0.016, 0.046, 0.150), smoothstep(0.36, 0.66, cloud));
    }
    let moon = world.xy - vec2<f32>(-4.0, 12.5);
    let glow = exp(-dot(moon, moon) / 60.0);
    return mix(vec3<f32>(0.10, 0.34, 0.95), vec3<f32>(0.03, 0.09, 0.42), up) + vec3<f32>(0.20, 0.48, 0.90) * glow;
}

/// Tiny pictures on the block computers: 22 x 18 pixels, each program a small Minecraft thing.
fn screen_picture(uv: vec2<f32>, program: u32, phase: f32) -> vec3<f32> {
    let grid = vec2<f32>(22.0, 18.0);
    let q = floor(uv * grid);
    let t = floor((time() + phase * 0.37) * 6.0) / 6.0;
    var c = vec3<f32>(0.0);
    switch program {
        case 0u: {
            // Hills going by under a square sun.
            let x = q.x + floor(t * 3.0);
            let h = 5.0 + floor(3.0 * sin(x * 0.31) + 2.0 * sin(x * 0.13 + 1.0));
            let y = 17.0 - q.y;
            c = mix(vec3<f32>(0.10, 0.34, 0.95), vec3<f32>(0.32, 0.62, 1.0), q.y / 18.0);
            if all(abs(q - vec2<f32>(16.0, 4.0)) < vec2<f32>(2.0)) {
                c = vec3<f32>(1.0, 0.95, 0.55);
            }
            if y < h {
                c = vec3<f32>(0.30, 0.16, 0.07);
            }
            if y == h - 1.0 || y == h {
                c = vec3<f32>(0.16, 0.62, 0.10);
            }
        }
        case 1u: {
            // A creeper's face drifting about.
            let at = floor(vec2<f32>(7.0 + 6.0 * sin(t * 0.7), 5.0 + 4.0 * sin(t * 0.53 + 1.0)));
            c = vec3<f32>(0.01, 0.05, 0.03);
            let f = q - at;
            if all(f >= vec2<f32>(0.0)) && all(f < vec2<f32>(8.0)) {
                c = vec3<f32>(0.12, 0.72, 0.12) * (0.75 + 0.25 * hash21(f));
                let eye = (f.y == 2.0 || f.y == 3.0) && (f.x == 1.0 || f.x == 2.0 || f.x == 5.0 || f.x == 6.0);
                let nose = (f.y == 4.0 && (f.x == 3.0 || f.x == 4.0));
                let mouth = (f.y == 5.0 || f.y == 6.0) && f.x >= 2.0 && f.x <= 5.0;
                let chin = f.y == 7.0 && (f.x == 2.0 || f.x == 5.0);
                if eye || nose || mouth || chin {
                    c = vec3<f32>(0.0, 0.02, 0.0);
                }
            }
        }
        case 2u: {
            // Stars flying past.
            c = vec3<f32>(0.01, 0.01, 0.05);
            for (var i = 0; i < 9; i++) {
                let seed = hash22(vec2<f32>(f32(i), 3.0));
                let z = fract(seed.x + t * 0.22);
                let a = seed.y * TAU + f32(i);
                let p = floor(vec2<f32>(11.0, 9.0) + vec2<f32>(cos(a), sin(a)) * (z * z * 14.0 + 0.5));
                if all(p == q) {
                    c = vec3<f32>(0.75, 0.88, 1.0) * (0.25 + z);
                }
            }
        }
        case 3u: {
            // A chest's slots, one lighting up after another.
            let cell = floor(q / 3.0);
            let inner = q - cell * 3.0;
            c = vec3<f32>(0.30, 0.31, 0.36);
            if all(inner < vec2<f32>(2.0)) {
                let k = hash21(cell + floor(t * 0.4));
                c = vec3<f32>(0.10, 0.11, 0.15);
                if k > 0.72 {
                    c = 0.25 + 0.75 * cos(vec3<f32>(0.0, 2.1, 4.2) + k * 40.0);
                }
            }
        }
        default: {
            // Water, seen from above.
            let w = sin(q.x * 0.9 + t * 1.3) + sin(q.y * 1.1 - t * 1.7) + sin((q.x + q.y) * 0.6 + t);
            c = mix(vec3<f32>(0.02, 0.12, 0.55), vec3<f32>(0.20, 0.70, 0.95), smoothstep(-0.6, 2.4, w));
        }
    }
    // the tube is dim at its border
    let edge = smoothstep(0.0, 0.05, min(min(uv.x, 1.0 - uv.x), min(uv.y, 1.0 - uv.y)));
    return (c + vec3<f32>(0.012, 0.018, 0.030)) * edge;
}

/// The colour of one point of a mesh, before the haze.
fn shade(v: BlockOut, texel: vec4<f32>) -> vec3<f32> {
    let m = v.mat.y;
    let a = f32(v.mat.z);
    if m == M_EMIT {
        var c = texel.rgb;
        if v.mat.w == 3u {
            c *= vec3<f32>(0.10, 0.42, 1.0);
        }
        if v.mat.w == 4u {
            c *= blink(v.world);
        }
        return c * texel.rgb * (a * 0.030) + c * 0.25;
    }
    if m == M_SCREEN {
        return screen_picture(v.uv, v.mat.z, f32(v.mat.w)) * 1.15;
    }
    if m == M_WINDOW {
        let sky = night_sky(v.world);
        return sky * (1.0 - 0.6 * texel.a) + texel.rgb * texel.a * vec3<f32>(0.010, 0.022, 0.06);
    }
    if m == M_LINE {
        let view = normalize(F.cam_pos.xyz - v.world);
        let s = clamp(v.uv.x, -1.0, 1.0);
        let n = normalize(v.normal) * s + view * sqrt(max(1.0 - s * s, 0.0));
        let e = from_centres(v.world, n);
        // painted steel: a soft glint of the sails along it
        if v.mat.z == 2u {
            // red rope, twisted
            let twist = 0.7 + 0.3 * sin(dot(v.world, vec3<f32>(60.0, 90.0, 60.0)) + s * 2.0);
            return (e * vec3<f32>(0.40, 0.03, 0.04) + vec3<f32>(0.020, 0.0016, 0.0024)) * twist;
        }
        if v.mat.z == 3u {
            let twist = 0.75 + 0.25 * sin(dot(v.world, vec3<f32>(70.0, 90.0, 60.0)) + s * 2.0);
            return e * vec3<f32>(0.42, 0.40, 0.40) * twist;
        }
        return e * (0.10 + 0.25 * pow(max(n.y, 0.0), 6.0)) + vec3<f32>(0.0012, 0.0018, 0.004);
    }
    if v.extra.y > 0.012 {
        // the bat: the sails' light alone
        return texel.rgb * (from_centres(v.world, normalize(v.normal)) * 1.6 + vec3<f32>(0.10, 0.13, 0.30)) / PI;
    }
    if v.extra.y > 0.0 {
        // moving things: the case's lit floor below, the sails above
        let n = normalize(v.normal);
        let e = from_centres(v.world, n) * 2.0 + vec3<f32>(0.75, 1.0, 1.1) * (3.0 - 1.2 * n.y + 1.6 * n.z);
        return texel.rgb * e / PI;
    }
    if m == M_GLASS {
        let view = normalize(F.cam_pos.xyz - v.world);
        let graze = pow(1.0 - abs(dot(view, normalize(v.normal))), 3.0);
        return texel.rgb * baked(v.lm) / PI + tint(0) * graze * 0.10;
    }
    var albedo = texel.rgb;
    if m == M_BLOCK && v.mat.w == 1u {
        albedo *= vec3<f32>(0.30, 0.62, 0.16);
    } else if m == M_BLOCK && v.mat.w == 2u {
        albedo *= vec3<f32>(0.42, 0.62, 0.95);  // painted steel
    } else if m == M_BLOCK && v.mat.w == 5u {
        albedo *= vec3<f32>(0.10, 0.13, 0.20);
    }
    return albedo * baked(v.lm) / PI;
}

@fragment
fn fs_block(v: BlockOut) -> @location(0) vec4<f32> {
    let texel = tile(v.uv, v.mat.x);
    if v.mat.y == M_FLOOR {
        return finish(floor_colour(v, texel), v.world);
    }
    return finish(shade(v, texel), v.world);
}

/// Polished tiles: every block lies a hair out of true, so the mirror image breaks at its edges.
fn floor_colour(v: BlockOut, tile_texel: vec4<f32>) -> vec3<f32> {
    var texel = tile_texel;
    // the light booth's floor: every second block is quartz, their edges averaged over the pixel
    let wide_px = max(abs(dpdx(v.world.xz)) + abs(dpdy(v.world.xz)), vec2<f32>(1e-4));
    let quartz = tile(v.uv, u32(F.params[22].x));
    if v.mat.z == 3u {
        let p = v.world.xz * 0.5;
        let w = wide_px * 0.5;
        let i = 2.0 * (abs(fract((p - 0.5 * w) - 0.5) - 0.5) - abs(fract((p + 0.5 * w) - 0.5) - 0.5)) / w;
        texel = mix(vec4<f32>(texel.rgb * 0.9 + vec3<f32>(0.016, 0.018, 0.026), 1.0), vec4<f32>(quartz.rgb * vec3<f32>(0.70, 0.71, 0.74), 1.0),
            0.5 - 0.5 * i.x * i.y);
    }
    let e = baked(v.lm);
    let to_eye = F.cam_pos.xyz - v.world;
    let dist = length(to_eye);
    let cos_v = to_eye.y / dist;
    let block = floor(v.world.xz);
    let tilt = (hash22(block * 1.7) - 0.5) * 0.010;
    let wave = (textureSampleLevel(noise, tiles, v.world.xz * 0.043, 0.0).rg - 0.5) * 0.020;
    let grime = textureSampleLevel(noise, tiles, v.world.xz * vec2<f32>(0.021, 0.017), 0.0).r;
    let bend = tilt + wave;
    let screen_uv = v.clip.xy * F.screen.zw + bend * vec2<f32>(0.5, 1.4);
    // the joints between blocks and their grain take the gloss off
    let joint = min(fract(v.world.xz), 1.0 - fract(v.world.xz));
    let line = 1.0 - smoothstep(0.0, 0.035 + dist * 0.0016, min(joint.x, joint.y));
    let luma = dot(texel.rgb, vec3<f32>(0.3, 0.6, 0.1));
    let rough = 0.9 + 1.3 * smoothstep(0.35, 0.75, grime) + clamp(luma * 3.0, 0.0, 1.0);
    let mirror = unpack(textureSampleLevel(tex_a, smooth_clamp, screen_uv, rough).rgb);
    let wide = unpack(textureSampleLevel(tex_a, smooth_clamp, screen_uv, rough + 2.2).rgb);
    let fresnel = 0.055 + 0.945 * pow(1.0 - clamp(cos_v, 0.0, 1.0), 5.0);
    let gloss = fresnel * (1.0 - 0.55 * line) * (1.25 - 0.5 * grime);
    return texel.rgb * e / PI * 1.3 + (mirror * 0.72 + wide * 0.28) * gloss;
}

struct Covered {
    @location(0) colour: vec4<f32>,
    @builtin(sample_mask) mask: u32,
};

/// Which of a pixel's samples a surface of this opacity covers.
fn coverage(alpha: f32, pixel: vec2<f32>) -> u32 {
    let samples = F.misc.w;
    if samples < 2.0 {
        return select(0u, 1u, alpha > 0.45);
    }
    let count = u32(clamp(floor(alpha * samples + 0.5), 0.0, samples));
    let turn = u32(pixel.x + pixel.y * 2.0) & 3u;
    let bits = (1u << count) - 1u;
    return ((bits << turn) | (bits >> (4u - turn))) & 15u;
}

@fragment
fn fs_cutout(v: BlockOut) -> Covered {
    var texel = tile(v.uv, v.mat.x);
    var alpha = v.extra.x;
    if v.mat.y != M_LINE {
        // keep the holes of far lattices open but do not lose their bars
        alpha = clamp((texel.a - 0.5) / max(fwidth(texel.a), 0.25) + 0.5, 0.0, 1.0);
        texel = vec4<f32>(texel.rgb, 1.0);
    }
    var o: Covered;
    o.colour = finish(shade(v, texel), v.world);
    o.mask = coverage(alpha, floor(v.clip.xy));
    return o;
}

@fragment
fn fs_blend(v: BlockOut) -> @location(0) vec4<f32> {
    let texel = tile(v.uv, v.mat.x);
    let lit = finish(shade(v, texel), v.world);
    return vec4<f32>(lit.rgb * texel.a, texel.a);
}

// ---- the sails -------------------------------------------------------------------------------

struct SailOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) normal: vec3<f32>,
    @location(3) along: vec3<f32>,
    @location(4) @interpolate(flat) which: vec4<f32>,
};

fn sail_point(at: vec2<i32>, shape: i32) -> vec3<f32> {
    let size = vec2<i32>(textureDimensions(sail_points));
    return textureLoad(sail_points, clamp(at, vec2<i32>(0), size - 1), shape, 0).xyz;
}

/// The slow breath of the cloth in the hall's air, along its normal: largest between the ribs. In y
/// and z, how it changes along and across the sail.
fn billow(uv: vec2<f32>, phase: f32) -> vec3<f32> {
    let t = time();
    let panels = F.params[P_COUNTS].y;
    let r = PI * fract(uv.x * panels);
    let a = TAU * (fract(t / 9.7) - uv.x * 1.6 + phase * 0.37);
    let b = TAU * (fract(t / 6.1) + uv.x * 2.7 + uv.y * 0.8 + phase * 0.61);
    let free = sin(r) * sin(r);
    let wave = 0.030 * sin(a) + 0.018 * sin(b);
    let roll = 0.018 * TAU * cos(b);
    return vec3<f32>(free * wave,
        sin(2.0 * r) * PI * panels * wave + free * (roll * 2.7 - 0.030 * TAU * 1.6 * cos(a)),
        free * roll * 0.8);
}

@vertex
fn vs_sail(@builtin(vertex_index) index: u32, @builtin(instance_index) instance: u32) -> SailOut {
    let row = P_PLACE + 4 * i32(instance);
    let which = F.params[row + 3];
    let shape = i32(which.x);
    let size = vec2<i32>(textureDimensions(sail_points));
    let at = vec2<i32>(i32(index) % size.x, i32(index) / size.x);
    let uv = vec2<f32>(at) / vec2<f32>(size - 1);
    let p = sail_point(at, shape);
    let ds = sail_point(at + vec2<i32>(1, 0), shape) - sail_point(at - vec2<i32>(1, 0), shape);
    let dt = sail_point(at + vec2<i32>(0, 1), shape) - sail_point(at - vec2<i32>(0, 1), shape);
    let n = normalize(cross(ds, dt));
    let moved = p + n * billow(uv, which.y).x;
    let r0 = F.params[row];
    let r1 = F.params[row + 1];
    let r2 = F.params[row + 2];
    var o: SailOut;
    o.world = vec3<f32>(dot(r0.xyz, moved) + r0.w, dot(r1.xyz, moved) + r1.w, dot(r2.xyz, moved) + r2.w);
    o.normal = vec3<f32>(dot(r0.xyz, n), dot(r1.xyz, n), dot(r2.xyz, n));
    o.along = vec3<f32>(dot(r0.xyz, ds), dot(r1.xyz, ds), dot(r2.xyz, ds));
    o.uv = uv;
    o.which = which;
    o.clip = F.view_proj * vec4<f32>(o.world, 1.0);
    return o;
}

@fragment
fn fs_sail(v: SailOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let shape = i32(v.which.x);
    let map_uv = vec2<f32>(v.uv.x, 1.0 - v.uv.y);
    let raw = textureSample(sail_maps, smooth_clamp, map_uv, shape * 2);
    let relief = textureSample(sail_maps, smooth_clamp, map_uv, shape * 2 + 1);
    let light = raw * raw * F.params[P_SAIL_SCALE + shape];
    let view = normalize(F.cam_pos.xyz - v.world);
    let n0 = normalize(v.normal);
    let along = normalize(v.along - n0 * dot(v.along, n0));
    let across = cross(n0, along);
    let lean = (relief.xy * 255.0 - 127.5) / 200.0;
    // moving air changes how the cloth leans: its own slope, from the billow's
    let sway = billow(v.uv, v.which.y).yz;
    let n = normalize(n0 + along * (lean.x - sway.x * 0.019) + across * (lean.y - sway.y * 0.032));
    let group = i32(v.which.z);
    var blue = light.x * tint(group);
    let red = light.y * tint(group + 1);
    let pale = light.z * mix(tint(group), vec3<f32>(0.24, 0.64, 1.0), 0.7);
    var c = blue + red + pale + light.w * vec3<f32>(0.16, 0.34, 0.95);
    // the floods come from below: the moving folds turn towards and away from them
    c *= clamp(1.0 + 1.3 * dot(n - n0, vec3<f32>(0.0, -0.75, 0.66)), 0.55, 1.6);
    // cloth: seams at the ribs, hems, the weave
    let panels = F.params[P_COUNTS].y;
    let wide = length(dpdx(v.uv)) + length(dpdy(v.uv));
    let rib = abs(fract(v.uv.x * panels + 0.5) - 0.5) / panels;
    let seam = 1.0 - smoothstep(0.0016, 0.0024 + wide * 0.7, rib);
    let hem_t = min(v.uv.y, 1.0 - v.uv.y);
    var hem = 1.0 - smoothstep(0.013, 0.015 + wide, hem_t);
    hem = max(hem, 1.0 - smoothstep(0.0035, 0.0045 + wide, min(v.uv.x, 1.0 - v.uv.x)));
    let stitch = (1.0 - smoothstep(0.0, 0.002 + wide, abs(hem_t - 0.016)))
        + (1.0 - smoothstep(0.0, 0.0008 + wide * 0.7, abs(rib - 0.0030)));
    c *= (1.0 - 0.30 * seam) * (1.0 - 0.34 * hem) * (1.0 - 0.10 * min(stitch, 1.0));
    let eyelet = length(vec2<f32>((rib - 0.0042) * 26.0, (fract(v.uv.y * 17.0 + 0.5) - 0.5) / 17.0 * 7.5));
    c *= 1.0 - 0.26 * (1.0 - smoothstep(0.010, 0.018 + wide * 9.0, eyelet)) * (1.0 - smoothstep(0.0015, 0.004, wide));
    let thread = textureSample(noise, tiles, v.uv * vec2<f32>(26.0, 9.0) * 1.3).b;
    let cloudy = textureSampleLevel(noise, tiles, v.uv * vec2<f32>(1.3, 0.5), 0.0).r;
    c *= 0.90 + 0.10 * thread + 0.10 * cloudy;
    // sheen where the eye grazes the fibres
    let graze = pow(1.0 - abs(dot(n, view)), 3.0);
    c += (blue + pale + red) * graze * 0.7;
    if !front == (F.misc.x < 0.0) {
        c *= 0.75;
    }
    return finish(c, v.world);
}

// ---- full-screen passes ----------------------------------------------------------------------

struct FullOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_fullscreen(@builtin(vertex_index) i: u32) -> FullOut {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: FullOut;
    o.clip = vec4<f32>(p * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    o.uv = p;
    return o;
}

/// One step of the mirror's blur: a little wider up and down than across, as a floor that has been
/// walked on smears its lights.
@fragment
fn fs_mirror_down(v: FullOut) -> @location(0) vec4<f32> {
    let px = 1.0 / vec2<f32>(textureDimensions(tex_a));
    var c = textureSampleLevel(tex_a, smooth_clamp, v.uv, 0.0).rgb * 0.24;
    c += textureSampleLevel(tex_a, smooth_clamp, v.uv + px * vec2<f32>(0.9, 1.4), 0.0).rgb * 0.14;
    c += textureSampleLevel(tex_a, smooth_clamp, v.uv + px * vec2<f32>(-0.9, 1.4), 0.0).rgb * 0.14;
    c += textureSampleLevel(tex_a, smooth_clamp, v.uv + px * vec2<f32>(0.9, -1.4), 0.0).rgb * 0.14;
    c += textureSampleLevel(tex_a, smooth_clamp, v.uv + px * vec2<f32>(-0.9, -1.4), 0.0).rgb * 0.14;
    c += textureSampleLevel(tex_a, smooth_clamp, v.uv + px * vec2<f32>(0.0, 3.0), 0.0).rgb * 0.10;
    c += textureSampleLevel(tex_a, smooth_clamp, v.uv - px * vec2<f32>(0.0, 3.0), 0.0).rgb * 0.10;
    return vec4<f32>(c, 1.0);
}

fn view_ray(uv: vec2<f32>) -> vec3<f32> {
    let q = uv * 2.0 - 1.0;
    return normalize(F.cam_fwd.xyz + F.cam_right.xyz * q.x - F.cam_up.xyz * q.y);
}

/// The light the hazy air sends to the eye: soft halos round the sails' middles.
@fragment
fn fs_volume(v: FullOut) -> @location(0) vec4<f32> {
    let ro = F.cam_pos.xyz;
    let rd = view_ray(v.uv);
    let place = vec2<i32>(v.uv * vec2<f32>(textureDimensions(tex_depth)));
    let depth = F.cam_fwd.w / max(textureLoad(tex_depth, place, 0), 1e-4);
    let dist = min(depth / max(dot(rd, F.cam_fwd.xyz), 0.1), 95.0);
    var c = vec3<f32>(0.0);
    let count = i32(F.params[P_CENTRES].x);
    for (var i = 0; i < count; i++) {
        let centre = F.params[P_CENTRE + 2 * i];
        let to = centre.xyz - ro;
        let b = dot(to, rd);
        let h = sqrt(max(dot(to, to) - b * b, 0.0) + 4.0);
        let glow = (atan((dist - b) / h) + atan(b / h)) / h;
        c += tint(i32(F.params[P_CENTRE + 1 + 2 * i].x)) * (centre.w * glow * 0.034) * exp(-HAZE * max(b, 0.0));
    }
    // the end window's
    {
        let to = vec3<f32>(-1.0, 12.0, -88.0) - ro;
        let b = dot(to, rd);
        let h = sqrt(max(dot(to, to) - b * b, 0.0) + 30.0);
        let glow = (atan((dist - b) / h) + atan(b / h)) / h;
        c += vec3<f32>(0.10, 0.34, 1.0) * glow * 0.30;
    }
    return vec4<f32>(c, 1.0);
}

/// Light in the air at a place of the frame, its slices smoothed.
fn air(volume: texture_2d<f32>, uv: vec2<f32>) -> vec3<f32> {
    let px = 0.5 / vec2<f32>(textureDimensions(volume));
    return (textureSampleLevel(volume, smooth_clamp, uv + px, 0.0).rgb
        + textureSampleLevel(volume, smooth_clamp, uv - px, 0.0).rgb) * 0.5;
}

struct DustOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) at: vec2<f32>,
    @location(1) @interpolate(flat) strength: f32,
};

/// Dust adrift between the viewer and the sails.
@vertex
fn vs_dust(@builtin(vertex_index) corner: u32, @builtin(instance_index) speck: u32) -> DustOut {
    let h = hash22(vec2<f32>(f32(speck), 3.0));
    let k = hash22(vec2<f32>(f32(speck), 57.0));
    // each speck crosses the room on its own slow way and fades at the walls of it
    let way = fract(vec3<f32>(h.x + time() / (190.0 + 170.0 * k.x), h.y - time() / (260.0 + 300.0 * k.y),
        h.x * 7.0 + k.y + time() / (310.0 + 200.0 * h.y)));
    let ends = min(way, 1.0 - way);
    let fade = smoothstep(0.0, 0.06, min(ends.x, min(ends.y, ends.z)));
    let sway = 0.16 * sin(TAU * (vec3<f32>(fract(time() / 13.0), fract(time() / 17.0), fract(time() / 11.0)) + h.xyx));
    let p = mix(vec3<f32>(-12.0, 0.2, -19.0), vec3<f32>(13.0, 11.5, 1.8), way) + sway;
    let clip = F.view_proj * vec4<f32>(p, 1.0);
    // in pixels: true to its size, but never smaller than one (it dims instead); near ones blur
    let scale = 0.5 * F.screen.y / length(F.cam_up.xyz) / max(clip.w, 0.2);
    let radius = (0.007 + 0.007 * k.x) * scale + 0.55 / max(clip.w, 0.2);
    let drawn = max(radius, 1.15);
    let twinkle = 0.55 + 0.45 * sin(TAU * fract(time() / (4.0 + 5.0 * k.x) + k.y));
    let at = vec2<f32>(f32(corner & 1u), f32((0x34u >> corner) & 1u)) * 2.0 - 1.0;
    var o: DustOut;
    o.clip = clip + vec4<f32>(at * drawn * 2.0 * F.screen.zw * clip.w, 0.0, 0.0);
    o.at = at;
    o.strength = fade * twinkle * min(radius * radius / (drawn * drawn), 1.0) * smoothstep(0.7, 1.6, clip.w);
    return o;
}

@fragment
fn fs_dust(v: DustOut) -> @location(0) vec4<f32> {
    let hidden = textureLoad(tex_depth, vec2<i32>(v.clip.xy), 0) > v.clip.z;
    let glow = textureSampleLevel(tex_b, smooth_clamp, v.clip.xy * F.screen.zw, 0.0).rgb;
    let disc = 1.0 - smoothstep(0.25, 1.0, length(v.at));
    let c = sqrt(pack(glow * 3.4 + vec3<f32>(0.003, 0.004, 0.008))) * disc * v.strength;
    return vec4<f32>(select(c, vec3<f32>(0.0), hidden), 0.0);
}

fn box4(uv: vec2<f32>, spread: f32) -> vec3<f32> {
    let px = spread / vec2<f32>(textureDimensions(tex_a));
    return (textureSampleLevel(tex_a, smooth_clamp, uv + px * vec2<f32>(1.0, 1.0), 0.0).rgb
        + textureSampleLevel(tex_a, smooth_clamp, uv + px * vec2<f32>(-1.0, 1.0), 0.0).rgb
        + textureSampleLevel(tex_a, smooth_clamp, uv + px * vec2<f32>(1.0, -1.0), 0.0).rgb
        + textureSampleLevel(tex_a, smooth_clamp, uv + px * vec2<f32>(-1.0, -1.0), 0.0).rgb) * 0.25;
}

/// Everything glows a little, bright things more; very bright small lamps are held down, so that
/// they do not flicker as they cross pixels.
@fragment
fn fs_bloom_first(v: FullOut) -> @location(0) vec4<f32> {
    var c = stored(box4(v.uv, 0.75)) + textureSampleLevel(tex_b, smooth_clamp, v.uv, 0.0).rgb;
    let peak = max(c.r, max(c.g, c.b));
    c *= (0.10 + smoothstep(0.10, 0.9, peak)) / (1.0 + peak * 0.12);
    return vec4<f32>(c, 1.0);
}

@fragment
fn fs_bloom_down(v: FullOut) -> @location(0) vec4<f32> {
    let c = textureSampleLevel(tex_a, smooth_clamp, v.uv, 0.0).rgb * 0.5 + box4(v.uv, 1.25) * 0.5;
    return vec4<f32>(c, 1.0);
}

@fragment
fn fs_bloom_up(v: FullOut) -> @location(0) vec4<f32> {
    let px = 1.0 / vec2<f32>(textureDimensions(tex_a));
    var c = textureSampleLevel(tex_a, smooth_clamp, v.uv, 0.0).rgb * 0.25;
    c += box4(v.uv, 1.0) * 0.5;
    c += (textureSampleLevel(tex_a, smooth_clamp, v.uv + vec2<f32>(px.x * 1.4, 0.0), 0.0).rgb
        + textureSampleLevel(tex_a, smooth_clamp, v.uv - vec2<f32>(px.x * 1.4, 0.0), 0.0).rgb
        + textureSampleLevel(tex_a, smooth_clamp, v.uv + vec2<f32>(0.0, px.y * 1.4), 0.0).rgb
        + textureSampleLevel(tex_a, smooth_clamp, v.uv - vec2<f32>(0.0, px.y * 1.4), 0.0).rgb) * 0.0625;
    return vec4<f32>(c * 0.92, 1.0);
}

/// A cubic filter a little softer than the pixels, from four bilinear taps: as through a lens, and
/// calm at the edges of small bright things.
fn soften(uv: vec2<f32>) -> vec3<f32> {
    let size = vec2<f32>(textureDimensions(tex_a));
    let at = uv * size - 0.5;
    let f = fract(at);
    let g = 1.0 - f;
    let b = 0.42;
    let w0 = b / 6.0 * g * g * g;
    let w1 = ((12.0 - 9.0 * b) * f * f * f + (12.0 * b - 18.0) * f * f + 6.0 - 2.0 * b) / 6.0;
    let w3 = b / 6.0 * f * f * f;
    let s0 = w0 + w1;
    let s1 = 1.0 - s0;
    let lo = (floor(at) - 0.5 + w1 / s0) / size;
    let hi = (floor(at) + 1.5 + w3 / s1) / size;
    return (textureSampleLevel(tex_a, smooth_clamp, lo, 0.0).rgb * s0.x
        + textureSampleLevel(tex_a, smooth_clamp, vec2<f32>(hi.x, lo.y), 0.0).rgb * s1.x) * s0.y
        + (textureSampleLevel(tex_a, smooth_clamp, vec2<f32>(lo.x, hi.y), 0.0).rgb * s0.x
        + textureSampleLevel(tex_a, smooth_clamp, hi, 0.0).rgb * s1.x) * s1.y;
}

fn encode(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(max(c, vec3<f32>(1e-6)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

/// Slide film: a soft toe, a long shoulder; strong colours pale towards white as they overexpose.
fn film(x: vec3<f32>) -> vec3<f32> {
    let peak = max(x.r, max(x.g, x.b));
    let over = max(peak - 0.8, 0.0);
    let c = x + vec3<f32>(0.07, 0.12, 0.08) * over;
    return (c * (2.35 * c + 0.06)) / (c * (2.30 * c + 0.62) + 0.13);
}

/// The look of the picture, at the hall's own size: colour bleed, glow, vignette, the film's curve.
@fragment
fn fs_grade(v: FullOut) -> @location(0) vec4<f32> {
    // colour lags a little behind the outlines, as on tape
    let px = F.screen.zw;
    var c = stored(textureSampleLevel(tex_a, smooth_clamp, v.uv, 0.0).rgb);
    let left = stored(textureSampleLevel(tex_a, smooth_clamp, v.uv - vec2<f32>(px.x * 1.8, 0.0), 0.0).rgb);
    let right = stored(textureSampleLevel(tex_a, smooth_clamp, v.uv + vec2<f32>(px.x * 1.0, 0.0), 0.0).rgb);
    let y = vec3<f32>(0.25, 0.60, 0.15);
    let chroma = (left + right) * 0.5;
    c = max(mix(c, chroma + (dot(c, y) - dot(chroma, y)), 0.45), vec3<f32>(0.0));
    c += air(tex_c, v.uv);
    c += textureSampleLevel(tex_b, smooth_clamp, v.uv, 0.0).rgb * vec3<f32>(0.088, 0.060, 0.062);
    // the lens darkens its corners
    let q = v.uv * 2.0 - 1.0;
    c *= 1.0 - 0.30 * smoothstep(0.35, 1.9, dot(q * vec2<f32>(0.9, 1.0), q));
    var d = encode(film(c * EXPOSURE));
    // shadows keep some blue
    d = d * 0.975 + vec3<f32>(0.018, 0.020, 0.034) * (1.0 - d);
    return vec4<f32>(d + (hash21(v.clip.xy) - 0.5) / 1023.0, 1.0);
}

/// The graded picture at the frame's size, with the film's grain.
@fragment
fn fs_composite(v: FullOut) -> @location(0) vec4<f32> {
    var d = soften(v.uv);
    // grain: clumps of dye, a little coloured, strongest in the middle tones
    let seed = hash22(vec2<f32>(F.misc.y, F.misc.y * 0.37 + 1.0));
    let g_uv = v.clip.xy / 256.0;
    let g1 = textureSampleLevel(noise, tiles, g_uv * 0.62 + seed, 0.0).a - 0.5;
    let g2 = textureSampleLevel(noise, tiles, g_uv * 0.41 + seed.yx, 0.0).a - 0.5;
    let luma = dot(d, vec3<f32>(0.25, 0.60, 0.15));
    let amount = 0.052 * (0.35 + 1.3 * sqrt(clamp(luma, 0.0, 1.0)) * (1.0 - 0.75 * luma));
    d += vec3<f32>(g1 + 0.35 * g2, g1, g1 - 0.35 * g2) * amount;
    d += (hash21(v.clip.xy + seed * 91.0) - 0.5) / 255.0;
    return vec4<f32>(clamp(d, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
