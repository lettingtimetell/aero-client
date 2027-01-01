// The view from a train seat over a bright glass city between clouds. See sky_train.rs.
//
// Space: blocks, y up, the window's pane at z = 0, the cabin at z > 0, the land at z < 0. The train
// stands still at x = 0 and the land moves: F.travel.x is how far the train has come.

struct Bone {
    turn: vec4<f32>,
    about: vec4<f32>,
};

struct Frame {
    view_proj: mat4x4<f32>,
    eye: vec4<f32>,
    forward: vec4<f32>,
    right: vec4<f32>,
    up: vec4<f32>,
    screen: vec4<f32>,
    sun: vec4<f32>,
    cabin_sun: vec4<f32>,
    // Travelled distance (wraps at 4096), how deep in a cloud, how wet the pane is; w unused.
    travel: vec4<f32>,
    phases: vec4<f32>,
    window: vec4<f32>,
    window2: vec4<f32>,
    // look0: exposure, saturation, bloom, grain
    // look1: sun light, sky light, haze distance, low mist
    // look2: cabin sun, cabin sky, cabin bounce, reflection in the pane
    // look3: cloud sun, cloud sky, cloud edge, water glitter
    looks: array<vec4<f32>, 8>,
    bones: array<Bone, 8>,
    misc: vec4<f32>,
};

@group(0) @binding(0) var<uniform> F: Frame;
@group(0) @binding(1) var blocks: texture_2d_array<f32>;
@group(0) @binding(2) var s_repeat: sampler;
@group(0) @binding(3) var s_clamp: sampler;
@group(0) @binding(4) var noise_tex: texture_2d<f32>;
@group(0) @binding(5) var waves_tex: texture_2d<f32>;
@group(0) @binding(6) var clouds_tex: texture_2d<f32>;
@group(0) @binding(7) var sky_map: texture_2d<f32>;
@group(0) @binding(8) var light_tex: texture_2d<f32>;
@group(0) @binding(9) var mobs_tex: texture_2d<f32>;

@group(1) @binding(0) var depth_ms: texture_depth_multisampled_2d;
@group(1) @binding(0) var in0: texture_2d<f32>;
@group(1) @binding(1) var in1: texture_2d<f32>;
@group(1) @binding(2) var in2: texture_2d<f32>;

const PI: f32 = 3.14159265;
const NEAR: f32 = 0.05;
const SUN_COLOUR: vec3<f32> = vec3<f32>(1.0, 0.925, 0.80);
const SKY_COLOUR: vec3<f32> = vec3<f32>(0.56, 0.77, 1.0);

fn hash21(p: vec2<f32>) -> f32 {
    var q = fract(p * vec2<f32>(0.1031, 0.1030));
    q += dot(q, q.yx + 33.33);
    return fract((q.x + q.y) * q.x);
}

fn hash22(p: vec2<f32>) -> vec2<f32> {
    var q = fract(vec3<f32>(p.xyx) * vec3<f32>(0.1031, 0.1030, 0.0973));
    q += dot(q, q.yzx + 33.33);
    return fract((q.xx + q.yz) * q.zy);
}

fn turned(q: vec4<f32>, v: vec3<f32>) -> vec3<f32> {
    let t = 2.0 * cross(q.xyz, v);
    return v + q.w * t + cross(q.xyz, t);
}

// ---- the sky and the air

fn sky_colour(dir: vec3<f32>) -> vec3<f32> {
    let h = max(dir.y, 0.0);
    let low = vec3<f32>(0.44, 0.95, 1.42);
    let middle = vec3<f32>(0.05, 0.33, 1.12);
    let high = vec3<f32>(0.010, 0.10, 0.66);
    var c = mix(low, middle, 1.0 - exp(-h * 6.0));
    c = mix(c, high, smoothstep(0.12, 0.85, h));
    // The side of the sun is brighter and warmer.
    let s = max(dot(dir, F.sun.xyz), 0.0);
    c += vec3<f32>(1.0, 0.90, 0.72) * (0.10 * pow(s, 4.0) + 0.30 * pow(s, 24.0));
    return c * 1.05;
}

// Aerial perspective: what is far takes the colour of the low sky.
fn haze(colour: vec3<f32>, rel: vec3<f32>) -> vec3<f32> {
    let v = rel - F.eye.xyz;
    let d = length(v);
    let dir = v / max(d, 0.001);
    let air = 1.0 - exp(-pow(d / F.looks[1].z, 1.25));
    let above = rel.y - F.window2.z;
    // A bright mist lies on the water between the towers.
    let mist = F.looks[1].w * (1.0 - exp(-max(d - 40.0, 0.0) / 170.0)) * exp(-max(above, 0.0) / 9.0);
    let amount = clamp(1.0 - (1.0 - air) * (1.0 - mist), 0.0, 1.0);
    let far = sky_colour(normalize(vec3<f32>(dir.x, max(dir.y, 0.0) * 0.4 + 0.015, dir.z)));
    return mix(colour, far, amount);
}

// Shadows of clouds that drift over the land.
fn cloud_shade(rel: vec3<f32>) -> f32 {
    let x = rel.x + F.travel.x;
    let uv = vec2<f32>(x * 10.0 / 4096.0 + rel.y * 0.0012, rel.z * 0.0024) + vec2<f32>(F.phases.z, 0.0);
    let n = textureSampleLevel(noise_tex, s_repeat, uv, 1.0).r;
    return 1.0 - 0.55 * smoothstep(0.50, 0.62, n);
}

fn map_uv(dir: vec3<f32>) -> vec2<f32> {
    return vec2<f32>(atan2(dir.x, dir.z) / (2.0 * PI) + 0.5, acos(clamp(dir.y, -1.0, 1.0)) / PI);
}

fn mirrored_sky(dir: vec3<f32>) -> vec3<f32> {
    return textureSampleLevel(sky_map, s_clamp, map_uv(dir), 0.0).rgb;
}

// ---- full screen

struct Full {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_fullscreen(@builtin(vertex_index) i: u32) -> Full {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var out: Full;
    out.clip = vec4<f32>(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
    out.uv = p;
    return out;
}

fn ray_of(uv: vec2<f32>) -> vec3<f32> {
    return F.forward.xyz + F.right.xyz * (uv.x * 2.0 - 1.0) + F.up.xyz * (1.0 - uv.y * 2.0);
}

// Thin high clouds, combed by the wind.
fn cirrus(dir: vec3<f32>) -> f32 {
    let p = dir.xz / (dir.y + 0.22);
    let a = textureSampleLevel(noise_tex, s_repeat, vec2<f32>(p.x * 0.055 + p.y * 0.02 + F.phases.z, p.y * 0.16), 0.0).r;
    let b = textureSampleLevel(noise_tex, s_repeat, vec2<f32>(p.x * 0.21 - F.phases.z, p.y * 0.9 + p.x * 0.12), 1.0).r;
    return smoothstep(0.48, 0.86, a * 0.72 + b * 0.42) * smoothstep(0.03, 0.22, dir.y);
}

@fragment
fn fs_sky(in: Full) -> @location(0) vec4<f32> {
    let dir = normalize(ray_of(in.uv));
    var c = sky_colour(dir);
    c = mix(c, vec3<f32>(1.25, 1.42, 1.62), cirrus(dir) * 0.40);
    return vec4<f32>(c, 0.0);
}

// The sky all around with soft heaps of clouds, as glass and water mirror it.
@fragment
fn fs_sky_map(in: Full) -> @location(0) vec4<f32> {
    let a = (in.uv.x - 0.5) * 2.0 * PI;
    let e = in.uv.y * PI;
    let dir = vec3<f32>(sin(a) * sin(e), cos(e), cos(a) * sin(e));
    if (dir.y < 0.0) {
        // Below: the bay, bright towards the horizon.
        let deep = mix(vec3<f32>(0.55, 0.82, 0.92), vec3<f32>(0.02, 0.36, 0.45), 1.0 - exp(dir.y * 5.0));
        return vec4<f32>(deep, 1.0);
    }
    var c = sky_colour(dir);
    let uv = vec2<f32>(in.uv.x * 3.0, in.uv.y * 2.6);
    let heap = textureSampleLevel(noise_tex, s_repeat, uv, 0.0).g;
    let size = textureSampleLevel(noise_tex, s_repeat, vec2<f32>(in.uv.x * 2.0 + 0.3, 0.37), 2.0).r;
    let top = 0.10 + 0.55 * smoothstep(0.35, 0.72, size);
    let body = smoothstep(0.0, 0.09, top * (0.55 + 0.75 * heap) - dir.y);
    let above = textureSampleLevel(noise_tex, s_repeat, uv - vec2<f32>(0.02, 0.035), 0.0).g;
    let lit = clamp(0.72 + (heap - above) * 2.2, 0.35, 1.25);
    let white = mix(vec3<f32>(0.62, 0.72, 0.86), vec3<f32>(1.55, 1.5, 1.42), lit);
    c = mix(c, white, body * 0.94);
    return vec4<f32>(c, 1.0);
}

// ---- the land

struct WorldIn {
    @location(0) pos: vec4<i32>,
    @location(1) light: vec4<f32>,
    @location(2) shape: vec4<f32>,
    @location(3) offset: vec4<f32>,
    @location(4) turn: vec4<f32>,
};

struct WorldOut {
    @builtin(position) clip: vec4<f32>,
    // Blocks of the model, for the texture.
    @location(0) local: vec3<f32>,
    // Taken inside the face: beside a face seen edge-on the light would run far below zero.
    @location(1) @interpolate(perspective, centroid) rel: vec3<f32>,
    @location(2) @interpolate(perspective, centroid) light: vec2<f32>,
    @location(3) @interpolate(perspective, centroid) shape: vec3<f32>,
    // Texture layer, face, kind, random number per block (0..255).
    @location(4) @interpolate(flat) code: vec4<u32>,
    @location(5) @interpolate(flat) normal: vec3<f32>,
};

const KIND_LEAVES: u32 = 1u;
const KIND_MIRROR: u32 = 2u;
const KIND_GLASS: u32 = 3u;
const KIND_LAMP: u32 = 4u;
const KIND_FALL: u32 = 5u;
const KIND_POOL: u32 = 6u;
const KIND_CROSS: u32 = 7u;
const KIND_RAIL: u32 = 8u;

fn face_normal(face: u32) -> vec3<f32> {
    switch face {
        case 0u: { return vec3<f32>(-1.0, 0.0, 0.0); }
        case 1u: { return vec3<f32>(1.0, 0.0, 0.0); }
        case 2u: { return vec3<f32>(0.0, -1.0, 0.0); }
        case 3u, 6u, 7u, 8u: { return vec3<f32>(0.0, 1.0, 0.0); }
        default: { return vec3<f32>(0.0, 0.0, 1.0); }
    }
}

fn place(v: vec3<f32>, turn: vec4<f32>) -> vec3<f32> {
    if (turn.y == 0.0) {
        return v;
    }
    let c = cos(turn.x);
    let s = sin(turn.x);
    if (turn.y < 1.5) {
        return vec3<f32>(v.x * c + v.z * s, v.y, -v.x * s + v.z * c);
    }
    return vec3<f32>(v.x * c - v.y * s, v.x * s + v.y * c, v.z);
}

@vertex
fn vs_world(in: WorldIn) -> WorldOut {
    var out: WorldOut;
    let code = u32(in.pos.w);
    let local = vec3<f32>(in.pos.xyz) / 16.0;
    let rel = place(local * in.offset.w, in.turn) + in.offset.xyz;
    out.local = local;
    out.rel = rel;
    out.clip = F.view_proj * vec4<f32>(rel, 1.0);
    out.light = in.light.xy;
    out.shape = in.shape.xyz;
    out.code = vec4<u32>(code & 255u, code >> 8u, u32(round(in.light.z * 12.75)), u32(round(in.light.w * 255.0)));
    out.normal = place(face_normal(code >> 8u), in.turn);
    return out;
}

// A block texture with crisp texels whose edges are smoothed over one pixel.
fn block_texture(uv: vec2<f32>, layer: u32) -> vec4<f32> {
    let t = uv * 16.0;
    let w = max(fwidth(t), vec2<f32>(1e-5));
    let seam = floor(t + 0.5);
    let sharp = seam + clamp((t - seam) / w, vec2<f32>(-0.5), vec2<f32>(0.5));
    return textureSampleGrad(blocks, s_repeat, sharp / 16.0, layer, dpdx(uv), dpdy(uv));
}

fn face_uv(p: vec3<f32>, face: u32) -> vec2<f32> {
    switch face {
        case 0u: { return vec2<f32>(p.z, -p.y); }
        case 1u: { return vec2<f32>(-p.z, -p.y); }
        case 2u, 3u: { return p.xz; }
        case 6u: { return p.zx; }
        default: { return vec2<f32>(p.x, -p.y); }
    }
}

// Falling water: long white threads that run down over a clear blue.
fn falling(p: vec3<f32>, across: f32) -> vec3<f32> {
    let run = F.eye.w * 0.55;
    let a = textureSample(noise_tex, s_repeat, vec2<f32>(across * 0.16, p.y * 0.018 + run * 0.35)).b;
    let b = textureSample(noise_tex, s_repeat, vec2<f32>(across * 0.37 + 0.3, p.y * 0.035 + run * 0.62)).r;
    let threads = smoothstep(0.40, 0.72, a * 0.55 + b * 0.55);
    return mix(vec3<f32>(0.22, 0.52, 0.66), vec3<f32>(0.95, 0.98, 1.0), 0.35 + 0.65 * threads);
}

fn daylight(albedo: vec3<f32>, n: vec3<f32>, sun: f32, sky: f32) -> vec3<f32> {
    let facing = max(dot(n, F.sun.xyz), 0.0);
    let direct = SUN_COLOUR * F.looks[1].x * facing * sun * F.sun.w;
    // Bright all round: the clouds below send light up again.
    let around = mix(vec3<f32>(0.62, 0.80, 0.86) * 0.78, SKY_COLOUR, 0.5 + 0.5 * n.y);
    let ambient = around * F.looks[1].y * (0.16 + 0.84 * sky * sky) * mix(0.72, 1.0, sky);
    return albedo * (direct + ambient);
}

@fragment
fn fs_world(in: WorldOut) -> @location(0) vec4<f32> {
    let layer = in.code.x;
    let face = in.code.y;
    let kind = in.code.z;
    let uv = face_uv(in.local, face);
    let tex = block_texture(uv, layer);
    let n = in.normal;
    let v = normalize(in.rel - F.eye.xyz);
    let sun = in.light.x * cloud_shade(in.rel);
    var c: vec3<f32>;
    if (kind == KIND_MIRROR) {
        // The panes follow the building's round shape, each hung a hair out of true.
        let cell = floor(in.local - n * 0.5 + vec3<f32>(0.001));
        let tilt = (hash22(cell.xy * 1.7 + cell.zz * 5.3) - 0.5) * 0.014;
        let round_n = normalize(mix(n, in.shape, 0.82) + vec3<f32>(tilt.x, tilt.y, 0.0));
        let r = reflect(v, round_n);
        let facing = clamp(-dot(v, round_n), 0.0, 1.0);
        let mirror = 0.30 + 0.60 * pow(1.0 - facing, 4.0);
                let inside = mix(vec3<f32>(0.008, 0.15, 0.36), vec3<f32>(0.02, 0.40, 0.68), clamp(0.5 + 0.5 * round_n.y + 0.25 * in.light.y, 0.0, 1.0));
        c = daylight(tex.rgb * 0.16 + inside * 0.80, normalize(mix(n, round_n, 0.7)), sun, in.light.y);
        c = mix(c, mirrored_sky(r) * (0.45 + 0.55 * in.light.y), mirror);
        c += SUN_COLOUR * F.sun.w * in.light.x * (5.0 * pow(max(dot(r, F.sun.xyz), 0.0), 160.0) + 1.0 * pow(max(dot(r, F.sun.xyz), 0.0), 14.0));
        // The blocks' own frames stay visible.
        let edge = abs(fract(uv) - 0.5);
        let line = smoothstep(0.42, 0.47, max(edge.x, edge.y)) * clamp(1.4 - fwidth(uv.x) * 6.0, 0.0, 1.0);
        c = mix(c, daylight(vec3<f32>(0.60, 0.82, 0.93), n, sun, in.light.y), line * 0.42);
    } else if (kind == KIND_LAMP) {
        c = tex.rgb * 2.2;
    } else if (kind == KIND_FALL) {
        c = daylight(falling(in.local, select(in.local.x, in.local.z, face < 2u)), normalize(n + vec3<f32>(0.0, 0.6, 0.4)), max(sun, 0.4), 0.9) * 1.1;
    } else if (kind == KIND_POOL) {
        let r = reflect(v, vec3<f32>(0.0, 1.0, 0.0));
        let ripple = textureSample(waves_tex, s_repeat, in.local.xz * 0.11 + F.phases.yx * 3.0).rg - 0.5;
        c = mix(vec3<f32>(0.03, 0.42, 0.52), mirrored_sky(normalize(r + vec3<f32>(ripple.x, 0.0, ripple.y) * 0.5)), 0.35);
    } else if (kind == KIND_CROSS || kind == KIND_RAIL) {
        if (tex.a < 0.5) {
            discard;
        }
        c = daylight(tex.rgb, normalize(vec3<f32>(0.25, 0.9, 0.35)), sun, in.light.y);
    } else if (kind == KIND_LEAVES) {
        // Leaves let some light through.
        let soft = normalize(n + vec3<f32>(0.25, 0.35, 0.1));
        c = daylight(tex.rgb * (0.86 + 0.28 * f32(in.code.w) / 255.0), soft, sun, in.light.y);
        c += tex.rgb * tex.rgb * SUN_COLOUR * F.looks[1].x * 0.16 * sun * F.sun.w;
    } else {
        c = daylight(tex.rgb, n, sun, in.light.y);
        // White stone is polished: the sky lies on it, the sun leaves a soft spot.
        let white = smoothstep(0.55, 0.80, min(tex.r, min(tex.g, tex.b)));
        let round_n = normalize(mix(n, in.shape, 0.6));
        let r = reflect(v, round_n);
        let away = 1.0 - clamp(-dot(v, round_n), 0.0, 1.0);
        c += white * in.light.y * (mirrored_sky(r) * (0.04 + 0.34 * pow(away, 4.0))
            + SUN_COLOUR * F.sun.w * in.light.x * 0.55 * pow(max(dot(r, F.sun.xyz), 0.0), 20.0));
    }
    return vec4<f32>(haze(c, in.rel), 0.0);
}

@fragment
fn fs_glass(in: WorldOut) -> @location(0) vec4<f32> {
    let n = in.normal;
    let v = normalize(in.rel - F.eye.xyz);
    let uv = face_uv(in.local, in.code.y);
    let tex = block_texture(uv, in.code.x);
    let round_n = normalize(mix(n, in.shape, 0.9));
    let r = reflect(v, round_n);
    let facing = clamp(-dot(v, round_n), 0.0, 1.0);
    // The steps' flat tops stay out of the way.
    let mirror = (0.09 + 0.78 * pow(1.0 - facing, 2.6)) * mix(1.0, 0.35, abs(n.y));
    let sun = in.light.x * cloud_shade(in.rel);
    // The blocks' own frames would only be noise from here: large panes, four blocks each way.
    let grid = abs(fract(uv * 0.25) - 0.5);
    let wide = fwidth(uv.y) * 0.25;
    let lines = smoothstep(0.5 - 0.018 - wide, 0.5 - 0.018 + wide, max(grid.x, grid.y)) * 0.42 * step(0.5, 1.0 - abs(n.y));
    let frame = daylight(vec3<f32>(0.86, 0.94, 0.97), normalize(n + vec3<f32>(0.0, 0.3, 0.0)), sun, 1.0);
    var c = mirrored_sky(r) * mirror + vec3<f32>(0.10, 0.38, 0.46) * 0.07;
    var a = mirror + 0.07;
    c = mix(c, frame, lines);
    a = mix(a, 1.0, lines);
    let spot = max(dot(r, F.sun.xyz), 0.0);
    c += SUN_COLOUR * F.sun.w * in.light.x * (18.0 * pow(spot, 300.0) + 0.55 * pow(spot, 16.0));
    return vec4<f32>(haze(c / max(a, 0.01), in.rel) * a, a);
}

// ---- the bay

struct WaterOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) rel: vec3<f32>,
};

@vertex
fn vs_water(@builtin(vertex_index) i: u32) -> WaterOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0)
    );
    let c = corners[i];
    var out: WaterOut;
    out.rel = vec3<f32>(mix(-6000.0, 2500.0, c.x), F.window2.z, mix(-4000.0, -4.0, c.y));
    out.clip = F.view_proj * vec4<f32>(out.rel, 1.0);
    return out;
}

@fragment
fn fs_water(in: WaterOut) -> @location(0) vec4<f32> {
    let to = in.rel - F.eye.xyz;
    let d = length(to);
    let v = to / d;
    let x = in.rel.x + F.travel.x;
    let z = in.rel.z;
    let w1 = textureSample(waves_tex, s_repeat, vec2<f32>(x * 86.0 / 4096.0, z * 0.021) + vec2<f32>(F.phases.x, F.phases.y)).rgb;
    let w2 = textureSample(waves_tex, s_repeat, vec2<f32>(x * 213.0 / 4096.0 + z * 0.02, z * 0.055) - vec2<f32>(F.phases.y, -F.phases.x) * 2.0).rgb;
    let slope = ((w1.rg - 0.5) * 0.55 + (w2.rg - 0.5) * 0.30) * (1.0 / (1.0 + d / 260.0));
    let n = normalize(vec3<f32>(-slope.x, 1.0, -slope.y));
    let facing = clamp(-dot(v, n), 0.0, 1.0);
    // Seen at a low angle the waves turn their near sides to us, so the water never becomes a mirror.
    let fresnel = 0.03 + 0.55 * pow(1.0 - facing, 5.0);
    var r = reflect(v, n);
    r.y = abs(r.y) + 0.10;
    r = normalize(r);
    // Shoals show as light turquoise fields, the deep channels as blue green.
    let bed = textureSample(noise_tex, s_repeat, vec2<f32>(x * 18.0 / 4096.0, z * 0.0052)).r;
    let shoal = smoothstep(0.36, 0.66, bed);
    var body = mix(vec3<f32>(0.003, 0.25, 0.38), vec3<f32>(0.02, 0.66, 0.64), shoal);
    body *= 0.86 + 0.5 * (w1.b * 0.6 + w2.b * 0.6);
    let shade = cloud_shade(in.rel);
    body *= mix(0.55, 1.0, shade) * mix(0.75, 1.0, F.sun.w);
    var c = mix(body, mirrored_sky(r), clamp(fresnel * 1.15, 0.0, 1.0));
    // Glitter on the side of the sun.
    let h = normalize(normalize(vec3<f32>(F.sun.x * 0.45, 0.36, -0.90)) - v);
    let spark = pow(max(dot(n, h), 0.0), 700.0) * 16.0 + pow(max(dot(n, h), 0.0), 70.0) * 0.45;
    c += SUN_COLOUR * spark * F.looks[3].w * shade * F.sun.w;
    return vec4<f32>(haze(c, in.rel), 0.0);
}

// ---- clouds

struct CloudIn {
    @location(0) offset: vec4<f32>,
    @location(1) shape: vec4<f32>,
    @location(2) rect: vec4<f32>,
};

struct CloudOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    // Across and up the cloud in blocks, relative to its foot.
    @location(1) at: vec2<f32>,
    @location(2) rel: vec3<f32>,
    @location(3) @interpolate(flat) rect: vec4<f32>,
    // Opacity, random number, softness, blocks high.
    @location(4) @interpolate(flat) shape: vec4<f32>,
};

@vertex
fn vs_cloud(@builtin(vertex_index) i: u32, in: CloudIn) -> CloudOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0)
    );
    let c = corners[i];
    let to = normalize(in.offset.xz - F.eye.xz);
    let right = vec3<f32>(-to.y, 0.0, to.x);
    let across = (c.x - 0.5) * in.offset.w;
    let rel = in.offset.xyz + right * across + vec3<f32>(0.0, c.y * in.shape.x, 0.0);
    var out: CloudOut;
    out.clip = F.view_proj * vec4<f32>(rel, 1.0);
    out.uv = in.rect.xy + vec2<f32>(c.x, 1.0 - c.y) * in.rect.zw;
    out.at = vec2<f32>(across, c.y * in.shape.x);
    out.rel = rel;
    out.rect = in.rect;
    out.shape = vec4<f32>(in.shape.y, in.shape.z, in.shape.w, in.shape.x);
    return out;
}

fn scene_distance(pixel: vec2<f32>) -> f32 {
    let d = textureLoad(depth_ms, vec2<i32>(pixel), 0);
    return NEAR / max(d, 1e-7);
}

@fragment
fn fs_cloud(in: CloudOut) -> @location(0) vec4<f32> {
    // The billows roll very slowly, and finer curls than the picture has break its edges.
    let scale = 1.0 / max(in.shape.w, 1.0);
    let p = in.at * scale;
    let slow = textureSample(noise_tex, s_repeat, p * 0.55 + vec2<f32>(in.shape.y, F.phases.z * 2.0)).rg - 0.5;
    let fine = textureSample(noise_tex, s_repeat, p * 1.9 + vec2<f32>(F.phases.z, in.shape.y * 3.0)).gb - vec2<f32>(0.45, 0.5);
    let bend = (slow * 0.035 + fine.yx * 0.012) * vec2<f32>(in.rect.w, in.rect.w) * vec2<f32>(0.675, 1.0);
    let low = in.rect.xy + vec2<f32>(0.001);
    let high = in.rect.xy + in.rect.zw - vec2<f32>(0.001);
    let tex = textureSample(clouds_tex, s_clamp, clamp(in.uv + bend, low, high));
    let edge = 1.0 - abs(2.0 * tex.a - 1.0);
    let worn = clamp(tex.a + (fine.x * 1.1 + fine.y * 0.7) * edge * F.looks[3].z, 0.0, 1.0);
    // From the place itself: graphics APIs do not agree about what the position's w holds.
    let near = dot(in.rel - F.eye.xyz, F.forward.xyz);
    let behind = scene_distance(in.clip.xy) - near;
    let soft = smoothstep(0.0, 1.0, behind / in.shape.z);
    let close = smoothstep(3.0, 16.0, near);
    let a = worn * in.shape.x * soft * close;
    if (a < 0.002) {
        discard;
    }
    // Light per unit of coverage, so that thin edges stay bright.
    let sun = tex.r / max(tex.a, 0.04);
    let sky = tex.g / max(tex.a, 0.04);
    let shine = pow(clamp(sun, 0.0, 1.0), 0.85);
    var c = SUN_COLOUR * shine * F.looks[3].x * mix(0.80, 1.0, F.sun.w) + mix(SKY_COLOUR, vec3<f32>(0.80, 0.90, 1.0), 0.30) * (0.12 + 0.88 * sky) * F.looks[3].y;
    // Silver lining: thin parts between us and the sun glow.
    let v = normalize(in.rel - F.eye.xyz);
    let towards = pow(max(dot(v, F.sun.xyz), 0.0), 3.0);
    c += SUN_COLOUR * edge * (0.12 + 0.9 * towards) * shine;
    return vec4<f32>(haze(c, in.rel) * a, a);
}

// Inside a cloud: sheets of vapour that stand in the land and pass at their own speeds.
@fragment
fn fs_mist(in: Full) -> @location(0) vec4<f32> {
    let dir = normalize(ray_of(in.uv));
    let inside = F.travel.y;
    // How far the land is along this ray (the cabin has no mist).
    let depth = scene_distance(in.clip.xy);
    let reach = depth / max(dot(dir, F.forward.xyz), 0.05);
    if (reach < 5.0 || dir.z > -0.02) {
        return vec4<f32>(0.0);
    }
    var through = 1.0;
    var light = 0.0;
    var away = array<f32, 5>(5.0, 11.0, 22.0, 42.0, 80.0);
    for (var k = 0; k < 5; k++) {
        let z = away[k];
        let t = (z + F.eye.z) / -dir.z;
        if (t > reach) {
            break;
        }
        let p = F.eye.xyz + dir * t;
        let size = 5.0 + z * 0.9;
        // Whole repeats in the wrapped distance keep the sheets in one piece.
        let turns = round(4096.0 / (size * 9.0));
        let uv = vec2<f32>((p.x + F.travel.x) * turns / 4096.0, p.y / (size * 5.5) + f32(k) * 0.37 + F.phases.x);
        let a = textureSampleLevel(noise_tex, s_repeat, uv, 0.0).r;
        let b = textureSampleLevel(noise_tex, s_repeat, uv * vec2<f32>(4.0, 3.1), 0.0).g;
        let body = smoothstep(0.62 - 0.22 * inside, 0.98 - 0.18 * inside, a * 0.75 + b * 0.38);
        // Near the train only wisps: the verge stays in sight, what is behind it goes.
        let thick = (0.25 + 0.55 * inside) * mix(0.35, 1.0, clamp(z / 40.0, 0.0, 1.0));
        let veil = clamp(body * thick, 0.0, 0.85) * smoothstep(0.0, 0.25, inside);
        let lit = 0.66 + 0.66 * smoothstep(0.38, 0.66, a * 0.7 + b * 0.3) + 0.20 * dir.y;
        light += through * veil * lit;
        through *= 1.0 - veil;
    }
    // A cloud ends somewhere: the sky behind it fades slowly, not at its first wisp.
    let fog = 1.0 - exp(-min(reach, 230.0) * 0.013 * inside * inside);
    light += through * fog * 0.80;
    through *= 1.0 - fog;
    // Brighter towards the sun, bluer where the sky comes through from above.
    let glow = pow(max(dot(dir, F.sun.xyz), 0.0), 3.0);
    let c = mix(vec3<f32>(0.94, 1.24, 1.56), vec3<f32>(1.62, 1.54, 1.40), clamp(0.30 + 0.9 * glow - 0.5 * dir.y, 0.0, 1.0));
    // Dimmer than the clouds outside, so that the window never glares in the dark cabin.
    return vec4<f32>(c * light * vec3<f32>(0.74, 0.82, 0.92), 1.0 - through);
}

// ---- the cabin

struct CabinIn {
    @location(0) pos: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) light: vec2<f32>,
    @location(3) info: vec4<u32>,
    @location(4) normal: vec4<f32>,
};

struct CabinOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) @interpolate(perspective, centroid) pos: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) @interpolate(perspective, centroid) light: vec2<f32>,
    @location(3) @interpolate(flat) info: vec4<u32>,
    @location(4) @interpolate(flat) normal: vec3<f32>,
};

fn cabin_corner(in: CabinIn) -> CabinOut {
    let bone = F.bones[min(in.info.z, 7u)];
    var out: CabinOut;
    out.pos = turned(bone.turn, in.pos - bone.about.xyz) + bone.about.xyz;
    out.normal = turned(bone.turn, in.normal.xyz);
    out.uv = in.uv;
    out.light = in.light / F.misc.xy;
    out.info = in.info;
    return out;
}

@vertex
fn vs_cabin(in: CabinIn) -> CabinOut {
    var out = cabin_corner(in);
    out.clip = F.view_proj * vec4<f32>(out.pos, 1.0);
    return out;
}

@vertex
fn vs_cabin_mirrored(in: CabinIn) -> CabinOut {
    var out = cabin_corner(in);
    out.clip = F.view_proj * vec4<f32>(out.pos.xy, -out.pos.z, 1.0);
    return out;
}

// How far a point of the pane is inside the nearest window (blocks; negative = in the wall).
fn in_window(p: vec2<f32>) -> f32 {
    let middle = 0.5 * (F.window.xy + F.window.zw);
    let half = 0.5 * (F.window.zw - F.window.xy);
    // The other windows repeat at the pillars' distance.
    let step = half.x * 2.0 + 1.0;
    var q = p - middle;
    q.x -= round(q.x / step) * step;
    let r = F.window2.x;
    let e = abs(q) - half + r;
    return r - length(max(e, vec2<f32>(0.0))) - min(max(e.x, e.y), 0.0);
}

// What the land lets through to the point `x` of the pane: masts and trees go by.
fn passing(p: vec2<f32>) -> f32 {
    let x = p.x + F.travel.x + p.y * 0.35;
    let mast = abs(fract(x / 32.0) - 0.5) * 32.0;
    let post = smoothstep(0.15, 0.85, mast);
    let grove = smoothstep(0.52, 0.64, textureSampleLevel(noise_tex, s_repeat, vec2<f32>(x * 16.0 / 4096.0, 0.71), 0.0).r);
    let leaves = textureSampleLevel(noise_tex, s_repeat, vec2<f32>(x * 512.0 / 4096.0, p.y * 0.16), 0.0).r;
    let dapple = smoothstep(0.40, 0.60, leaves);
    return post * mix(1.0, 0.25 + 0.75 * dapple, grove);
}

fn cabin_light(pos: vec3<f32>, n: vec3<f32>, baked: vec4<f32>, wrap: f32) -> vec3<f32> {
    let inside = F.travel.y;
    // Corners and contacts fall off faster than the bake says: the shade gets depth.
    let sky = pow(baked.r * baked.r * 2.0, 1.25);
    let bounce = baked.g * baked.g * 2.0;
    let l = F.cabin_sun.xyz;
    let away = pos.z / -l.z;
    let at = pos.xy + l.xy * away;
    let blur = 0.006 + 0.016 * away;
    let window = smoothstep(-blur, blur, in_window(at)) * step(0.0, pos.z);
    let facing = max((dot(n, l) + wrap) / (1.0 + wrap), 0.0);
    let sun = window * passing(at) * baked.b * facing * F.sun.w;
    let around = mix(vec3<f32>(0.42, 0.67, 1.0), vec3<f32>(0.80, 0.92, 1.0), inside) * mix(1.0, 1.30, inside);
    return around * (0.03 + sky) * F.looks[2].y
        + SUN_COLOUR * (sun * F.looks[2].x + bounce * F.looks[2].z * mix(0.12, 1.0, F.sun.w) * (0.75 + 0.25 * passing(vec2<f32>(0.0, 1.4))));
}

fn cabin_colour(in: CabinOut, eye: vec3<f32>) -> vec4<f32> {
    let finish = in.info.y;
    var n = in.normal;
    var tex: vec4<f32>;
    if (finish == 5u) {
        // Mob textures: the same crisp texels, by hand.
        let size = vec2<f32>(128.0, 64.0);
        let t = in.uv * size;
        let w = max(fwidth(t), vec2<f32>(1e-5));
        let seam = floor(t + 0.5);
        tex = textureSampleLevel(mobs_tex, s_clamp, (seam + clamp((t - seam) / w, vec2<f32>(-0.5), vec2<f32>(0.5))) / size, 0.0);
        if (tex.a < 0.3) {
            discard;
        }
        tex.a = 1.0;
    } else {
        tex = block_texture(in.uv, in.info.x);
        if (finish == 3u) {
            // Cloth: a softer weave than the block's.
            tex = mix(tex, textureSampleLevel(blocks, s_repeat, in.uv, in.info.x, 4.0), 0.45);
        }
        if (finish != 4u) {
            tex.a = 1.0;
        }
    }
    let baked = textureSampleLevel(light_tex, s_clamp, in.light, 0.0);
    if (finish == 1u) {
        return vec4<f32>(tex.rgb * vec3<f32>(1.25, 1.27, 1.22), 1.0);
    }
    if (finish == 4u) {
        n = normalize(n + vec3<f32>(0.0, 1.0, 0.0));
    }
    var c = tex.rgb * cabin_light(in.pos, n, baked, select(0.0, 0.25, finish >= 3u));
    let v = normalize(in.pos - eye);
    let facing = clamp(abs(dot(v, n)), 0.0, 1.0);
    if (finish == 2u || finish == 0u) {
        // Clean plastic: the bright windows lie on it as a soft shine.
        let r = reflect(v, n);
        if (r.z < -0.02) {
            let t = in.pos.z / -r.z;
            let at = in.pos.xy + r.xy * t;
            let blur = (select(0.30, 0.07, finish == 2u)) * (0.15 + t);
            let window = smoothstep(-blur, blur, in_window(at));
            let polish = select(0.035, 0.10, finish == 2u) + select(0.25, 0.75, finish == 2u) * pow(1.0 - facing, 5.0);
            c += mirrored_sky(normalize(vec3<f32>(r.x, r.y + 0.04, r.z))) * window * polish;
        }
    }
    return vec4<f32>(c, tex.a);
}

@fragment
fn fs_cabin(in: CabinOut) -> @location(0) vec4<f32> {
    let c = cabin_colour(in, F.eye.xyz);
    let sharp = clamp((c.a - 0.5) / max(fwidth(c.a), 0.001) + 0.5, 0.0, 1.0);
    return vec4<f32>(c.rgb, select(1.0, sharp, in.info.y == 4u));
}

@fragment
fn fs_cabin_mirrored(in: CabinOut) -> @location(0) vec4<f32> {
    let c = cabin_colour(in, vec3<f32>(F.eye.xy, -F.eye.z));
    if (c.a < 0.5) {
        discard;
    }
    return vec4<f32>(c.rgb, 1.0);
}

// ---- glow and finish

fn four(tex: texture_2d<f32>, uv: vec2<f32>, texel: vec2<f32>) -> vec3<f32> {
    return 0.25 * (textureSampleLevel(tex, s_clamp, uv + texel * vec2<f32>(-1.0, -1.0), 0.0).rgb
        + textureSampleLevel(tex, s_clamp, uv + texel * vec2<f32>(1.0, -1.0), 0.0).rgb
        + textureSampleLevel(tex, s_clamp, uv + texel * vec2<f32>(-1.0, 1.0), 0.0).rgb
        + textureSampleLevel(tex, s_clamp, uv + texel * vec2<f32>(1.0, 1.0), 0.0).rgb);
}

@fragment
fn fs_bloom_first(in: Full) -> @location(0) vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(in0));
    let c = clamp(four(in0, in.uv, texel), vec3<f32>(0.0), vec3<f32>(24.0));
    // Everything glows a little, what is bright glows more.
    let l = dot(c, vec3<f32>(0.25, 0.6, 0.15));
    return vec4<f32>(c * (0.35 + 0.65 * smoothstep(0.7, 2.2, l)), 1.0);
}

@fragment
fn fs_bloom_down(in: Full) -> @location(0) vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(in0));
    return vec4<f32>(four(in0, in.uv, texel), 1.0);
}

@fragment
fn fs_bloom_up(in: Full) -> @location(0) vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(in0));
    let c = 0.5 * four(in0, in.uv, texel) + 0.5 * four(in0, in.uv, texel * vec2<f32>(0.5, 0.5));
    return vec4<f32>(c * 0.92, 1.0);
}

// Catmull-Rom from nine bilinear taps: the scene is drawn smaller than the frame.
fn picture(uv: vec2<f32>) -> vec4<f32> {
    let size = F.screen.xy;
    let p = uv * size;
    let mid = floor(p - 0.5) + 0.5;
    let f = p - mid;
    let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    let w12 = w1 + w2;
    let t0 = (mid - 1.0) * F.screen.zw;
    let t3 = (mid + 2.0) * F.screen.zw;
    let t12 = (mid + w2 / w12) * F.screen.zw;
    var c = textureSampleLevel(in0, s_clamp, vec2<f32>(t12.x, t0.y), 0.0) * w12.x * w0.y;
    c += textureSampleLevel(in0, s_clamp, vec2<f32>(t0.x, t12.y), 0.0) * w0.x * w12.y;
    c += textureSampleLevel(in0, s_clamp, vec2<f32>(t12.x, t12.y), 0.0) * w12.x * w12.y;
    c += textureSampleLevel(in0, s_clamp, vec2<f32>(t3.x, t12.y), 0.0) * w3.x * w12.y;
    c += textureSampleLevel(in0, s_clamp, vec2<f32>(t12.x, t3.y), 0.0) * w12.x * w3.y;
    let whole = w12.x * w0.y + w0.x * w12.y + w12.x * w12.y + w3.x * w12.y + w12.x * w3.y;
    return max(c / whole, vec4<f32>(0.0));
}

struct Drop {
    // Where the drop bends the view to (in blocks on the pane) and how much of it covers the point.
    bend: vec2<f32>,
    cover: f32,
    shine: f32,
};

// Drops on the pane: they sit in a loose grid, creep back with the wind and dry one by one.
fn drops(p: vec2<f32>, size: f32, amount: f32, salt: f32) -> Drop {
    var out: Drop;
    let q = p / size + vec2<f32>(salt * 7.3, salt * 3.1);
    let id = floor(q);
    let h = hash22(id + salt);
    let live = smoothstep(h.x, h.x + 0.12, amount * 0.20);
    let r = (0.16 + 0.22 * h.y) * (0.6 + 0.4 * live);
    if (live < 0.04) {
        return out;
    }
    let middle = vec2<f32>(0.5) + (hash22(id * 1.7 + 4.0 + salt) - 0.5) * (1.0 - 2.0 * r) * 0.8;
    var d = fract(q) - middle;
    // Flat on top, heavier below, pulled a little by the wind.
    d.y *= select(0.86, 1.12, d.y > 0.0);
    d.x -= d.y * 0.18;
    let l = length(d) / r;
    out.cover = (1.0 - smoothstep(0.80, 1.0, l)) * smoothstep(0.04, 0.35, live);
    out.bend = -d / r * size * (1.5 + 2.0 * l * l);
    let spot = length(d / r - vec2<f32>(0.34, 0.40));
    out.shine = (1.0 - smoothstep(0.08, 0.30, spot)) + 0.35 * smoothstep(0.55, 0.95, l) * smoothstep(0.2, -0.8, d.y / r);
    return out;
}

// One speck of dust per small field, most of them empty.
fn specks(p: vec2<f32>) -> f32 {
    let q = p / 0.055;
    let id = floor(q);
    let h = hash22(id + 11.0);
    let k = hash22(id * 1.3 + 47.0);
    let d = length(fract(q) - 0.2 - 0.6 * h) * 0.055;
    let r = 0.0009 + 0.0022 * k.x * k.x;
    return step(k.y, 0.09) * (1.0 - smoothstep(r * 0.6, r * 1.5, d));
}

fn soft_band(x: f32, middle: f32, half: f32, soft: f32) -> f32 {
    return 1.0 - smoothstep(half - soft, half + soft, abs(x - middle));
}

fn tone(c: vec3<f32>) -> vec3<f32> {
    let x = max(c, vec3<f32>(0.0)) * F.looks[0].x;
    // A soft shoulder that keeps the whites of the clouds apart.
    let y = x * (1.0 + x * 0.075) / (1.0 + x * 0.74);
    let l = dot(y, vec3<f32>(0.2126, 0.7152, 0.0722));
    return max(mix(vec3<f32>(l), y, F.looks[0].y), vec3<f32>(0.0));
}

fn to_display(c: vec3<f32>) -> vec3<f32> {
    let x = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(1.055 * pow(x, vec3<f32>(1.0 / 2.4)) - 0.055, x * 12.92, x <= vec3<f32>(0.0031308));
}

// The picture with the pane, the glow and the tone: display values.
fn finished(drawn: vec4<f32>, uv: vec2<f32>) -> vec3<f32> {
    var scene = drawn;
    let ray = ray_of(uv);
    var glass = 0.0;
    var at = vec2<f32>(0.0);
    if (ray.z < -0.001) {
        at = F.eye.xy + ray.xy * (F.eye.z / -ray.z);
        glass = smoothstep(-0.03, 0.0, in_window(at)) * (1.0 - scene.a);
    }
    if (glass > 0.001) {
        let v = normalize(ray);
        let wet = F.travel.z;
        if (wet > 0.01) {
            // Each drop shows the land small and upside down.
            let a = drops(at, 0.085, wet, 1.0);
            let b = drops(at, 0.040, wet * 0.8, 2.0);
            var d = a;
            if (b.cover > a.cover) {
                d = b;
            }
            if (d.cover > 0.0) {
                let q = at + d.bend * 5.0;
                let to = vec3<f32>(q, 0.0) - F.eye.xyz;
                let w = dot(to, F.forward.xyz);
                let s = vec2<f32>(dot(to, F.right.xyz) / dot(F.right.xyz, F.right.xyz), -dot(to, F.up.xyz) / dot(F.up.xyz, F.up.xyz)) / w;
                // The glow's picture is soft enough to be seen this small.
                let seen = textureSampleLevel(in1, s_clamp, clamp(s * 0.5 + 0.5, vec2<f32>(0.01), vec2<f32>(0.99)), 0.0).rgb * 0.34;
                let light = seen + vec3<f32>(1.0, 0.98, 0.94) * d.shine * 0.50;
                scene = vec4<f32>(mix(scene.rgb, light, d.cover * glass), scene.a);
            }
        }
        // The cabin, mirrored by both sides of the double glazing.
        let facing = abs(v.z);
        let mirror = (0.04 + 0.96 * pow(1.0 - facing, 5.0)) * F.looks[2].w;
        let first = textureSampleLevel(in2, s_clamp, uv, 0.0).rgb;
        let second = textureSampleLevel(in2, s_clamp, uv + vec2<f32>(0.0055, -0.0025), 0.0).rgb;
        let seen = first + second * 0.75;
        // Dust that only the light shows, a faint wipe mark or two, and single specks.
        let grain = textureSampleLevel(noise_tex, s_repeat, at * 0.9, 0.0).b;
        let smear = textureSampleLevel(noise_tex, s_repeat, vec2<f32>(at.x * 0.21 + at.y * 0.16, at.y * 0.9 - at.x * 0.55), 0.0).r;
        let dust = smoothstep(0.66, 0.86, grain) * 0.05 + smoothstep(0.52, 0.8, smear) * 0.030;
        let speck = specks(at);
        let towards = pow(max(dot(v, normalize(vec3<f32>(F.sun.xy, -abs(F.sun.z) - 0.25))), 0.0), 3.0);
        // Light lies on the pane in slanting streaks; what passes outside dims it.
        let slant = at.x * 0.80 - at.y * 0.42;
        let streak = 0.60 * soft_band(slant, -1.10, 0.20, 0.05) + 0.34 * soft_band(slant, -0.72, 0.055, 0.02)
            + 0.42 * soft_band(slant, 0.10, 0.13, 0.04);
        let sheen = streak * (0.45 + 0.55 * passing(at)) * (0.75 + 0.5 * smear) * F.sun.w;
        // A faint ring of colours round the sun, which stands just outside the view.
        let ring = (acos(clamp(dot(v, normalize(vec3<f32>(0.74, 0.62, -0.72))), -1.0, 1.0)) - 0.50) / 0.085;
        let hues = clamp(vec3<f32>(1.0) - abs(vec3<f32>(ring) - vec3<f32>(0.22, 0.5, 0.78)) * 3.0, vec3<f32>(0.0), vec3<f32>(1.0));
        // The thick edge of the pane shows green where it meets the seal.
        let rest = in_window(at);
        let edge = 1.0 - smoothstep(0.034, 0.050, rest);
        let bevel = smoothstep(0.022, 0.034, rest) * (1.0 - smoothstep(0.036, 0.050, rest));
        let tint = mix(vec3<f32>(0.985, 1.0, 0.995), vec3<f32>(0.50, 0.83, 0.74), edge * 0.75);
        scene = vec4<f32>(scene.rgb * mix(1.0, 1.0 - 0.25 * speck, glass) * mix(vec3<f32>(1.0), tint, glass)
            + glass * (seen * mirror + SUN_COLOUR * F.sun.w * (dust * (0.3 + 1.6 * towards) + 0.05 * towards + speck * 0.12)
                + hues * 0.075 * F.sun.w + vec3<f32>(0.92, 0.98, 1.0) * (sheen * 0.11 + bevel * 0.26)), scene.a);
        // The pane further along is misted over: quiet light behind the menu.
        let side = smoothstep(F.window.x - 0.30, F.window.x - 0.60, at.x) * glass;
        if (side > 0.0) {
            let soft = four(in1, uv, vec2<f32>(0.007, 0.012)) * 0.30;
            scene = vec4<f32>(mix(scene.rgb, soft, side * F.looks[4].x), scene.a);
        }
    }
    let glow = textureSampleLevel(in1, s_clamp, uv, 0.0).rgb * 0.30;
    let off = (uv - 0.5) * vec2<f32>(1.0, 0.92);
    let rim = smoothstep(0.30, 0.78, length(off));
    // The picture's edges melt a little into the glow.
    var c = mix(scene.rgb, glow, clamp(F.looks[0].z + 0.10 * rim, 0.0, 1.0));
    c *= 1.0 - 0.16 * rim;
    return to_display(tone(c));
}

// Fine grain that also hides the steps between the shades.
fn with_grain(shade: vec3<f32>, at: vec2<f32>) -> vec4<f32> {
    var c = shade;
    let pixel = vec2<i32>(at);
    let shift = vec2<i32>(i32(F.window2.w) * 37, i32(F.window2.w) * 91);
    let white = textureLoad(noise_tex, (pixel + shift) & vec2<i32>(255), 0).a;
    let other = textureLoad(noise_tex, (pixel + shift.yx + vec2<i32>(101, 57)) & vec2<i32>(255), 0).a;
    let l = dot(c, vec3<f32>(0.3, 0.6, 0.1));
    c += (white + other - 1.0) * (F.looks[0].w * (1.0 - 0.55 * l) + 0.003);
    return vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

@fragment
fn fs_finish(in: Full) -> @location(0) vec4<f32> {
    return with_grain(finished(picture(in.uv), in.uv), in.clip.xy);
}

// The same in two steps for slower graphics: finished at the scene's own size, then scaled up.
@fragment
fn fs_finish_small(in: Full) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(in.clip.xy);
    let drawn = max(textureLoad(in0, pixel, 0), vec4<f32>(0.0));
    let step = textureLoad(noise_tex, pixel & vec2<i32>(255), 0).a - 0.5;
    return vec4<f32>(finished(drawn, in.uv) + step / 255.0, 1.0);
}

@fragment
fn fs_enlarge(in: Full) -> @location(0) vec4<f32> {
    return with_grain(picture(in.uv).rgb, in.clip.xy);
}
