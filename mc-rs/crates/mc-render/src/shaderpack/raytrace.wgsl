// Ray-traced packs (Ray Traced, Path Traced): G-buffer, lighting, denoising and the composites.
//
// Appended to `common.wgsl` and `materials.wgsl` behind `enable wgpu_ray_query;` (see
// `raytrace.rs`). Positions are
// relative to the scene origin (`RtParams.eye` is the eye there); "camera-relative" means
// relative to the eye. Every colour this file computes is linear light until the composites
// encode it for the 8-bit frame.
//
// Passes, in order (all compute but the two composites):
//   cs_gbuffer   full resolution: one primary ray per pixel, checked against the raster depth,
//                and the distance to the water the pixel sees (the water pass's exact outline).
//   cs_rooms     by day: the daylight that windows, doors and gaps let in under a roof.
//   cs_trace     lighting resolution: sun or moon, block lights, sky and occlusion (or path-traced
//                bounces), reflections on wet and glossy surfaces, and water reflections.
//   cs_temporal  reprojects and accumulates the lighting.
//   cs_accumulate  only in frames that trace more than one sample (a video's): adds each of the
//                others to what `cs_temporal` made of the first.
//   cs_atrous    three edge-aware passes over the diffuse lighting.
//   fs_composite albedo x lighting + reflections + glow, over the terrain pixels.
//   fs_water     after the translucent terrain, over a copy of the frame: the whole water (what
//                lies below, bent by the waves and dimmed by depth, the light in the water,
//                caustics, reflections, the sun's or moon's glitter, fog), and reflections over
//                glass and ice.

struct RtParams {
    // The ray through the pixel position (x, y), relative to the eye the raster used and as long as
    // it takes to get 1 deep into the view: ray0 + x * ray_x + y * ray_y (this frame's jitter
    // included). `ray_x.w`, `ray_y.w`: how deep a depth-buffer value is (`view_depth`).
    ray0: vec4<f32>,
    ray_x: vec4<f32>,
    ray_y: vec4<f32>,
    // Previous frame's (unjittered) eye-relative position -> clip.
    prev_vp: mat4x4<f32>,
    // xyz: the raster's eye relative to the scene origin. w: unused.
    eye: vec4<f32>,
    // xyz: eye - previous eye. w: 1 when the history is valid.
    eye_delta: vec4<f32>,
    // xyz: light grid minimum corner (scene-relative). w: light count.
    grid: vec4<f32>,
    // Full width, height; lighting width, height.
    size: vec4<f32>,
    // Block lights: strength, range scale, saturation, unused.
    light: vec4<f32>,
    // Vanilla light fill, emissive glow, sky light, moonlight.
    light2: vec4<f32>,
    // Sun shadows on, softness, ambient occlusion on, occlusion radius.
    sun: vec4<f32>,
    // Glossy reflections on, water reflections on, wetness, puddles.
    refl: vec4<f32>,
    // Night brightness, exposure multiplier, denoise on, mode (0 ray traced, 1 path traced).
    misc: vec4<f32>,
    // Bounces, bounce strength, resolution divisor, atlas mip count.
    pt: vec4<f32>,
    // Atlas width, height, radians per pixel, block lights on.
    atlas: vec4<f32>,
    // xyz: scene origin wrapped into [0, 1024) (world-anchored noise). w: 0 without material maps;
    // with the resource pack's bound (and the material G-buffer written and read), 1 + how many of
    // the block atlas's first mip levels they leave out.
    origin: vec4<f32>,
    // Water: clarity (1 = default; higher sees deeper), wave strength (1 = default), 1 =
    // caustics, unused.
    water: vec4<f32>,
    // Rain that wets the ground 0..1, thunder 0..1, lightning flash 0..1, 1 = snow everywhere.
    weather: vec4<f32>,
    // xyz: where the lightning stands (scene-relative, its foot). w: 1 = there is one.
    bolt: vec4<f32>,
    // Sunlight strength (1 = default), rain falling into water and puddles 0..1, how much sun the
    // clouds hold back 0..1, `cs_rooms`: 0 = off, else it traces one pixel of every n x n.
    day: vec4<f32>,
    // The clouds: what to add to a scene column (x, z) to find its place on their picture
    // (blocks), their underside's height in the scene, texels per block (0 = no clouds).
    clouds: vec4<f32>,
    // rgb: their underside (display), a: how much of the sky it hides.
    cloud_color: vec4<f32>,
    // How light gathers (`gather`). x: how many samples a pixel may average at least (more than the
    // usual while the picture stands still), y: the usual number of frames times this, z: 1 = the
    // camera stands still, w: samples in this frame.
    history: vec4<f32>,
};

// Diffuse paths per pixel, fixed per trace pipeline (one each, built as the presets ask). Any loop
// around `shade_diffuse`, even a constant one of one turn, made the whole pass a fifth slower, so
// `cs_trace` writes the paths out behind tests of this constant that the driver drops.
override PATHS: u32 = 1u;
// The other two settings that say which of its code the trace pass runs are fixed the same way: what
// lights a surface besides the sun and the lamps (bounces, or else the sky's light and occlusion),
// and how many lamps a point asks at a time. As values they left the code of every case in the
// pass, with a ray query in each, and it was slower for all of them.
override PATH_TRACED: bool = false;
override LIGHT_SAMPLES: u32 = 1u;

struct Light {
    // Relative to the light grid's corner in `lights`, to the scene origin once `light_at` read it.
    pos: vec3<f32>,
    range: f32,
    color: vec3<f32>,
    radius: f32,
};

struct AtrousStep {
    // x: step in texels.
    step: vec4<f32>,
};

// Group 0: the scene (every pass).
@group(0) @binding(0) var tlas: acceleration_structure;
@group(0) @binding(1) var<storage, read> verts: array<u32>;
@group(0) @binding(2) var<storage, read> instances: array<vec4<u32>>;
@group(0) @binding(3) var<storage, read> lights: array<Light>;
@group(0) @binding(4) var<storage, read> cells: array<u32>;
@group(0) @binding(5) var<storage, read> cell_lights: array<u32>;
@group(0) @binding(6) var atlas: texture_2d<f32>;
@group(0) @binding(7) var atlas_samp: sampler;
@group(0) @binding(8) var<uniform> pack: PackFrame;
@group(0) @binding(9) var<uniform> rt: RtParams;
// The resource pack's material maps, laid out like `atlas` (read only with `has_pbr`): a normal
// map's red and green, its occlusion and the smoothness; and the reflectance code, which must not
// be blended.
@group(0) @binding(10) var surface_atlas: texture_2d<f32>;
@group(0) @binding(11) var code_atlas: texture_2d<f32>;
// What falls from a rainy sky, a byte per 4 x 4 columns over 1024 x 1024 blocks, wrapped: 0
// nothing (a dry biome), else 1 + the height from which it is snow (`climate.rs`). From
// `CLOUDS_AT` on, the clouds' picture: a bit per texel, 256 rows of 256, set where a cloud is.
@group(0) @binding(12) var<storage, read> climate: array<u32>;
const CLOUDS_AT: u32 = 16384u;

// Group 1, per pass (distinct binding numbers per pass).
@group(1) @binding(0) var g_depth: texture_depth_2d;
// The G-buffer. Surface: how deep in the view (0: sky, below 0: not in the scene), the normal
// (octahedral). Matter: the light bytes, the albedo.
@group(1) @binding(1) var g_surf: texture_storage_2d<rg32uint, write>;
@group(1) @binding(4) var g_matter: texture_storage_2d<rg32uint, write>;
// Detail normal (octahedral); smoothness, reflectance code and occlusion bytes.
@group(1) @binding(2) var g_mat: texture_storage_2d<rg32uint, write>;
// The distance to the water the pixel sees with the eye in the air (0: none).
@group(1) @binding(3) var g_water: texture_storage_2d<r32float, write>;

@group(1) @binding(10) var t_surf: texture_2d<u32>;
@group(1) @binding(18) var t_matter: texture_2d<u32>;
@group(1) @binding(11) var t_diffuse: texture_storage_2d<rgba16float, write>;
@group(1) @binding(12) var t_specular: texture_storage_2d<rgba16float, write>;
@group(1) @binding(13) var t_water: texture_storage_2d<rgba16float, write>;
@group(1) @binding(14) var t_water_t: texture_storage_2d<rgba16float, write>;
@group(1) @binding(15) var t_mat: texture_2d<u32>;
// What `cs_rooms` found, only where `room_share` is above 0.
@group(1) @binding(16) var t_rooms: texture_2d<f32>;
@group(1) @binding(17) var r_rooms: texture_storage_2d<rgba16float, write>;

@group(1) @binding(20) var h_surf: texture_2d<u32>;
@group(1) @binding(21) var h_surf_prev: texture_2d<u32>;
@group(1) @binding(22) var h_diffuse: texture_2d<f32>;
@group(1) @binding(23) var h_specular: texture_2d<f32>;
@group(1) @binding(24) var h_diffuse_prev: texture_2d<f32>;
@group(1) @binding(25) var h_specular_prev: texture_2d<f32>;
@group(1) @binding(26) var h_diffuse_out: texture_storage_2d<rgba16float, write>;
@group(1) @binding(27) var h_specular_out: texture_storage_2d<rgba16float, write>;

@group(1) @binding(30) var a_surf: texture_2d<u32>;
@group(1) @binding(31) var a_src: texture_2d<f32>;
@group(1) @binding(32) var a_dst: texture_storage_2d<rgba16float, write>;
@group(1) @binding(33) var<uniform> a_step: AtrousStep;

@group(1) @binding(40) var c_surf: texture_2d<u32>;
@group(1) @binding(45) var c_matter: texture_2d<u32>;
@group(1) @binding(41) var c_diffuse: texture_2d<f32>;
@group(1) @binding(42) var c_specular: texture_2d<f32>;
@group(1) @binding(43) var c_scene: texture_2d<f32>;
@group(1) @binding(44) var c_mat: texture_2d<u32>;

@group(1) @binding(50) var w_water: texture_2d<f32>;
@group(1) @binding(51) var w_water_t: texture_2d<f32>;
@group(1) @binding(52) var w_depth: texture_depth_2d;
// The frame after the translucent terrain (which leaves the water out while this pass draws it).
@group(1) @binding(53) var w_scene: texture_2d<f32>;
// `g_water`: the water's distance at every full-resolution pixel (0: none).
@group(1) @binding(54) var w_dist: texture_2d<f32>;

const MASK_SOLID: u32 = 1u;
const MASK_CUTOUT: u32 = 2u;
const MASK_TRANSLUCENT: u32 = 4u;
const MASK_OPAQUE: u32 = 3u;

const MAT_PLANT: u32 = 1u;
const MAT_LEAVES: u32 = 2u;
const MAT_WATER: u32 = 3u;
const MAT_EMISSIVE: u32 = 4u;
const MAT_GLOSSY: u32 = 5u;

const K_TORCH: u32 = 1u;
const K_REDSTONE: u32 = 2u;
const K_GLOWSTONE: u32 = 3u;
const K_LAVA: u32 = 4u;
const K_FIRE: u32 = 5u;
const K_PUMPKIN: u32 = 6u;
const K_LAMP: u32 = 7u;
const K_SEA_LANTERN: u32 = 8u;
const K_BEACON: u32 = 9u;
const K_PORTAL: u32 = 10u;
const K_FURNACE: u32 = 11u;

// The top bits of the G-buffer's light word: the eye sees the surface through water; something
// stands between the surface and the lightning bolt.
const UNDER_WATER: u32 = 0x80000000u;
const BOLT_HIDDEN: u32 = 0x40000000u;

const G_METAL: u32 = 1u;
const G_POLISHED: u32 = 2u;
const G_ICE: u32 = 3u;
const G_GLASS: u32 = 4u;

const GRID_X: u32 = 32u;
const GRID_Y: u32 = 16u;
const GRID_Z: u32 = 32u;
const CELL: f32 = 8.0;

const TAU: f32 = 6.28318531;

// ---------------------------------------------------------------- random numbers

fn pcg(v: u32) -> u32 {
    let state = v * 747796405u + 2891336453u;
    let word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

fn rnd(seed: ptr<function, u32>) -> f32 {
    *seed = pcg(*seed);
    return f32(*seed >> 8u) / 16777216.0;
}

// ---------------------------------------------------------------- encodings

fn oct_wrap(v: vec2<f32>) -> vec2<f32> {
    return (vec2<f32>(1.0) - abs(v.yx)) * select(vec2<f32>(-1.0), vec2<f32>(1.0), v >= vec2<f32>(0.0));
}

fn oct_encode(n: vec3<f32>) -> u32 {
    var p = n.xy / (abs(n.x) + abs(n.y) + abs(n.z));
    if (n.z < 0.0) {
        p = oct_wrap(p);
    }
    return pack2x16snorm(p);
}

fn oct_decode(e: u32) -> vec3<f32> {
    let f = unpack2x16snorm(e);
    var n = vec3<f32>(f.x, f.y, 1.0 - abs(f.x) - abs(f.y));
    let t = max(-n.z, 0.0);
    n.x = n.x + select(t, -t, n.x >= 0.0);
    n.y = n.y + select(t, -t, n.y >= 0.0);
    return normalize(n);
}

fn sky01(light: u32) -> f32 {
    return f32(light & 255u) / 240.0;
}

fn block01(light: u32) -> f32 {
    return f32((light >> 8u) & 255u) / 240.0;
}

fn material_of(light: u32) -> u32 {
    return (light >> 16u) & 7u;
}

// The quads of a block that lie on each other are marked by the mesher: how many quads further on
// the next one is, 0 for the last.
fn next_on_top(light: u32) -> u32 {
    return (light >> 19u) & 31u;
}

fn is_foliage(light: u32) -> bool {
    let m = material_of(light);
    return m == MAT_PLANT || m == MAT_LEAVES;
}

fn kind_of(light: u32) -> u32 {
    return (light >> 24u) & 63u;
}

// Glass and glass panes, plain or stained (the mesher's gloss kind).
fn is_glass(light: u32) -> bool {
    return material_of(light) == MAT_GLOSSY && kind_of(light) == G_GLASS;
}

// ---------------------------------------------------------------- camera

// The ray through a full-resolution pixel position (pixel centres at +0.5), 1 deep into the view:
// times a pixel's depth in the view, its camera-relative position.
fn pixel_ray(px: vec2<f32>) -> vec3<f32> {
    return rt.ray0.xyz + px.x * rt.ray_x.xyz + px.y * rt.ray_y.xyz;
}

// How deep in the view a depth-buffer value lies, in blocks.
fn view_depth(depth: f32) -> f32 {
    return 1.0 / (depth * rt.ray_x.w + rt.ray_y.w);
}

// Camera-relative direction through a full-resolution pixel position.
fn pixel_dir(px: vec2<f32>) -> vec3<f32> {
    return normalize(pixel_ray(px));
}

// Camera-relative position of a pixel at a depth-buffer value.
fn pixel_pos(px: vec2<f32>, depth: f32) -> vec3<f32> {
    return pixel_ray(px) * view_depth(depth);
}

// Where a pixel position (pixel centres at +0.5) lies among the lighting's texels: on texel p for
// the pixel that p was traced for, the first of its block of `rt.pt.z` x `rt.pt.z`.
fn lighting_at(px: vec2<f32>) -> vec2<f32> {
    return (px - vec2<f32>(0.5)) / rt.pt.z;
}

// ---------------------------------------------------------------- sampling

fn basis(n: vec3<f32>) -> mat3x3<f32> {
    let s = select(-1.0, 1.0, n.z >= 0.0);
    let a = -1.0 / (s + n.z);
    let b = n.x * n.y * a;
    let t = vec3<f32>(1.0 + s * n.x * n.x * a, s * b, -s * n.x);
    let bt = vec3<f32>(b, s + n.y * n.y * a, -n.y);
    return mat3x3<f32>(t, bt, n);
}

fn cosine_dir(n: vec3<f32>, seed: ptr<function, u32>) -> vec3<f32> {
    let u = rnd(seed);
    let v = rnd(seed);
    return cosine_at(n, u, v);
}

// The direction for two numbers in [0, 1): spread evenly there, they spread like diffuse light.
fn cosine_at(n: vec3<f32>, u: f32, v: f32) -> vec3<f32> {
    let r = sqrt(u);
    let phi = TAU * v;
    let local = vec3<f32>(r * cos(phi), r * sin(phi), sqrt(max(1.0 - u, 0.0)));
    return normalize(basis(n) * local);
}

fn cone_dir(axis: vec3<f32>, angle: f32, seed: ptr<function, u32>) -> vec3<f32> {
    let u = rnd(seed);
    let v = rnd(seed);
    let cos_t = 1.0 - u * (1.0 - cos(angle));
    let sin_t = sqrt(max(1.0 - cos_t * cos_t, 0.0));
    let phi = TAU * v;
    let local = vec3<f32>(cos(phi) * sin_t, sin(phi) * sin_t, cos_t);
    return normalize(basis(axis) * local);
}

fn in_sphere(seed: ptr<function, u32>) -> vec3<f32> {
    let z = rnd(seed) * 2.0 - 1.0;
    let phi = TAU * rnd(seed);
    let r = sqrt(max(1.0 - z * z, 0.0));
    return vec3<f32>(r * cos(phi), r * sin(phi), z) * pow(rnd(seed), 0.3333);
}

// ---------------------------------------------------------------- noise (world-anchored)

// A random value per lattice cell, for a lattice of `n` cells that repeats with the world
// coordinates (every 1024 blocks). Integer arithmetic only: `sin` of a large number differs between
// graphics cards, and with it where the puddles lie. The scene reaches less than one repeat past
// either end, so a comparison is enough to wrap.
fn lattice(cell: vec2<i32>, n: i32) -> f32 {
    let none = vec2<i32>(0);
    let size = vec2<i32>(n);
    let c = vec2<u32>(cell + select(none, size, cell < none) - select(none, size, cell >= size));
    return f32(pcg(c.x + c.y * 1024u) >> 8u) / 16777216.0;
}

// Value noise over the wrapped world columns `p`, `n` cells per 1024 blocks.
fn vnoise(p: vec2<f32>, n: i32) -> f32 {
    let q = p * (f32(n) / 1024.0);
    let i = floor(q);
    let f = q - i;
    let u = f * f * (3.0 - 2.0 * f);
    let c = vec2<i32>(i);
    let a = lattice(c, n);
    let b = lattice(c + vec2<i32>(1, 0), n);
    let d = lattice(c + vec2<i32>(0, 1), n);
    let e = lattice(c + vec2<i32>(1, 1), n);
    return mix(mix(a, b, u.x), mix(d, e, u.x), u.y);
}

fn world_wrapped(pos: vec3<f32>) -> vec3<f32> {
    return pos + rt.origin.xyz;
}

// What falls on a cell of 4 x 4 columns at height `y`: x rain, y snow, both 0 in a dry biome.
fn climate_cell(c: vec2<i32>, y: f32) -> vec2<f32> {
    let x = u32(c.x) & 255u;
    let z = u32(c.y) & 255u;
    let b = (climate[z * 64u + (x >> 2u)] >> ((x & 3u) * 8u)) & 255u;
    if (b == 0u) {
        return vec2<f32>(0.0);
    }
    let snow = clamp((y + 1.0 - f32(b)) * 0.25 + 0.5, 0.0, 1.0);
    return vec2<f32>(1.0 - snow, snow);
}

// What falls from a rainy sky at `pos` (x rain, y snow), blended from cell to cell: a biome's
// border is a soft one.
fn climate_at(pos: vec3<f32>) -> vec2<f32> {
    if (rt.weather.w > 0.5) {
        return vec2<f32>(0.0, 1.0);
    }
    let w = world_wrapped(pos);
    let p = w.xz * 0.25 - vec2<f32>(0.5);
    let i = floor(p);
    let f = p - i;
    let c = vec2<i32>(i);
    let a = climate_cell(c, w.y);
    let b = climate_cell(c + vec2<i32>(1, 0), w.y);
    let d = climate_cell(c + vec2<i32>(0, 1), w.y);
    let e = climate_cell(c + vec2<i32>(1, 1), w.y);
    return mix(mix(a, b, f.x), mix(d, e, f.x), f.y);
}

// How wet dry weather leaves the open ground (the wet streets setting): the sun dries it as it
// climbs, so in the middle of the day nothing of it is left to trace.
fn damp() -> f32 {
    return rt.refl.z * (1.0 - smoothstep(0.1, 0.5, pack.sun_disc.y) * day());
}

// How much a ground of this colour soaks water up instead of holding it in puddles: grass and
// sand, told by their colour.
fn soaks(albedo_display: vec3<f32>) -> f32 {
    let c = albedo_display;
    return smoothstep(0.05, 0.12, c.g - c.b) * (1.0 - smoothstep(0.05, 0.09, c.r - c.g));
}

// x: damp film 0..1 (surfaces open to the sky), y: puddle 0..1 (open, up-facing ground).
fn wetness(pos: vec3<f32>, n: vec3<f32>, light: u32, albedo_display: vec3<f32>) -> vec2<f32> {
    let rain = rt.weather.x;
    var w = max(damp(), rain);
    if (w <= 0.0) {
        return vec2<f32>(0.0);
    }
    let open = smoothstep(0.8, 0.97, sky01(light));
    if (open <= 0.0) {
        return vec2<f32>(0.0);
    }
    // Only where rain falls: a desert stays dry and snowy ground stays snowy.
    w *= climate_at(pos).x;
    let up = smoothstep(0.6, 0.95, n.y);
    let film = w * open;
    if (is_foliage(light)) {
        // Leaves and plants hold no puddles and only a faint sheen.
        return vec2<f32>(film * 0.15, 0.0);
    }
    let wp = world_wrapped(pos).xz;
    let noise = vnoise(wp, 174) * 0.65 + vnoise(wp + vec2<f32>(28.0, 5.0), 625) * 0.35;
    // More of them while it rains.
    let edge = 1.0 - rt.refl.w * (0.7 + 0.2 * rain);
    let dry = 1.0 - 0.85 * soaks(albedo_display) * max(day(), rain);
    let puddle = smoothstep(edge, edge + 0.08, noise) * up * film * dry;
    return vec2<f32>(film * (0.35 + 0.65 * up), puddle);
}

// Rings where drops land on still water, as the slope of its surface (d height / dx, d height /
// dz): two layers of cells, in each cell one ring after another, each at a new spot. `t` seconds.
fn rain_rings(p: vec2<f32>, t: f32) -> vec2<f32> {
    var slope = vec2<f32>(0.0);
    for (var layer = 0u; layer < 2u; layer++) {
        let q = p * select(1.5, 2.5, layer == 1u) + vec2<f32>(f32(layer) * 0.37);
        let cell = floor(q);
        let id = vec2<u32>(vec2<i32>(cell) + vec2<i32>(8192));
        var h = pcg(id.x * 9176u + id.y + layer * 77777u);
        let beat = t * (0.9 + 0.6 * f32(h & 255u) / 255.0) + f32((h >> 8u) & 1023u) / 1024.0;
        let turn = floor(beat);
        let age = beat - turn;
        h = pcg(h ^ u32(turn));
        let spot = vec2<f32>(0.3) + 0.4 * vec2<f32>(f32(h & 1023u), f32((h >> 10u) & 1023u)) / 1023.0;
        let d = q - cell - spot;
        let r = length(d);
        // One crest and the trough behind it, spreading and dying.
        let x = (r - age * 0.42) / 0.075;
        let life = (1.0 - age) * (1.0 - age) * smoothstep(0.0, 0.08, age);
        slope += d / max(r, 0.02) * (x * exp(-x * x)) * life;
    }
    return slope;
}

// ---------------------------------------------------------------- scene access

fn v_pos(i: u32) -> vec3<f32> {
    let o = i * 7u;
    return vec3<f32>(bitcast<f32>(verts[o]), bitcast<f32>(verts[o + 1u]), bitcast<f32>(verts[o + 2u]));
}

fn v_uv(i: u32) -> vec2<f32> {
    let o = i * 7u;
    return vec2<f32>(bitcast<f32>(verts[o + 3u]), bitcast<f32>(verts[o + 4u]));
}

fn v_color(i: u32) -> vec4<f32> {
    return unpack4x8unorm(verts[i * 7u + 5u]);
}

fn v_light(i: u32) -> u32 {
    return verts[i * 7u + 6u];
}

fn tri(inst: u32, prim: u32) -> vec3<u32> {
    let base = instances[inst].x + (prim / 2u) * 4u;
    if ((prim & 1u) == 0u) {
        return vec3<u32>(base, base + 1u, base + 2u);
    }
    return vec3<u32>(base, base + 2u, base + 3u);
}

fn alpha_of(inst: u32, prim: u32, bary: vec2<f32>) -> f32 {
    let idx = tri(inst, prim);
    let w = vec3<f32>(1.0 - bary.x - bary.y, bary.x, bary.y);
    let uv = v_uv(idx.x) * w.x + v_uv(idx.y) * w.y + v_uv(idx.z) * w.z;
    return textureSampleLevel(atlas, atlas_samp, uv, 0.0).a;
}

fn alpha_passes(inst: u32, prim: u32, bary: vec2<f32>) -> bool {
    return alpha_of(inst, prim, bary) >= 0.5;
}

struct Hit {
    hit: bool,
    t: f32,
    inst: u32,
    prim: u32,
    bary: vec2<f32>,
};

// The module is built without the checks wgpu would add to every loop and ray query (see
// `trusted_module` in `raytrace.rs`): every ray query here starts with `sound`, and every
// candidate loop ends by itself (`spent`).

// How many see-through triangles the rays of one pixel look at in one pass, all of them together.
// Each pass sets its own number (`raytrace.rs` says how they were chosen). At the limit a ray ends
// with what it has found so far, so only a scene built to be endless (hundreds of clear texels in a
// row in front of a pixel) looks different: what lies behind them is missed.
override CANDIDATES: u32 = 512u;
var<private> candidates: u32 = 0u;

// Counts one candidate of a ray query. True past the limit: end the query.
fn spent() -> bool {
    candidates++;
    return candidates > CANDIDATES;
}

// Whether a ray may start: its origin and direction are finite, its length finite and above 0.
// Tested on the bits, since a compiler may take floats for never being NaN.
fn sound(o: vec3<f32>, d: vec3<f32>, tmax: f32) -> bool {
    let sum = bitcast<vec3<u32>>(abs(o) + abs(d));
    return all(sum < vec3<u32>(0x7f800000u)) && bitcast<u32>(tmax) - 1u < 0x7f7fffffu;
}

fn trace(o: vec3<f32>, d: vec3<f32>, tmax: f32, mask: u32) -> Hit {
    var h: Hit;
    if (!sound(o, d, tmax)) {
        return h;
    }
    var rq: ray_query;
    rayQueryInitialize(&rq, tlas, RayDesc(RAY_FLAG_NONE, mask, 0.0, tmax, o, d));
    while (rayQueryProceed(&rq)) {
        if (spent()) {
            rayQueryTerminate(&rq);
            continue;
        }
        let c = rayQueryGetCandidateIntersection(&rq);
        if (c.kind == RAY_QUERY_INTERSECTION_TRIANGLE) {
            if (alpha_passes(c.instance_custom_data, c.primitive_index, c.barycentrics)) {
                rayQueryConfirmIntersection(&rq);
            }
        }
    }
    let r = rayQueryGetCommittedIntersection(&rq);
    h.hit = r.kind != RAY_QUERY_INTERSECTION_NONE;
    h.t = r.t;
    h.inst = r.instance_custom_data;
    h.prim = r.primitive_index;
    h.bary = r.barycentrics;
    return h;
}

// What the water pass reflects on: the translucent layer where its texels pass the alpha cut
// (water, ice), and any glass, plain or stained, clear texels included: a clear pane is still a
// sheet of glass. Glass and panes are cutout blocks, so their instances are searched too; other
// cutout triangles (leaves, plants) are passed through, and the ray ends at the opaque surface.
fn trace_clear(o: vec3<f32>, d: vec3<f32>, tmax: f32) -> Hit {
    var h: Hit;
    if (!sound(o, d, tmax)) {
        return h;
    }
    var rq: ray_query;
    rayQueryInitialize(&rq, tlas, RayDesc(RAY_FLAG_NONE, MASK_TRANSLUCENT | MASK_CUTOUT, 0.0, tmax, o, d));
    while (rayQueryProceed(&rq)) {
        if (spent()) {
            rayQueryTerminate(&rq);
            continue;
        }
        let c = rayQueryGetCandidateIntersection(&rq);
        if (c.kind == RAY_QUERY_INTERSECTION_TRIANGLE) {
            let inst = c.instance_custom_data;
            let glass = is_glass(v_light(tri(inst, c.primitive_index).x));
            let translucent = instances[inst].z == 3u;
            if (glass || (translucent && alpha_passes(inst, c.primitive_index, c.barycentrics))) {
                rayQueryConfirmIntersection(&rq);
            }
        }
    }
    let r = rayQueryGetCommittedIntersection(&rq);
    h.hit = r.kind != RAY_QUERY_INTERSECTION_NONE;
    h.t = r.t;
    h.inst = r.instance_custom_data;
    h.prim = r.primitive_index;
    h.bary = r.barycentrics;
    return h;
}

// The surface the raster drew through a pixel: the triangle nearest the raster's distance
// `expect`, within `tol` of it. Cutout triangles there count even where `alpha_passes` would skip
// them: the raster's own alpha cut, mip level and filtering decided they are there (leaves,
// plants and glass panes otherwise turn into holes that show the unlit raster). One whose texel
// passes vanilla's cut still wins over one that does not. Only triangles that face the eye: a pane,
// a plant or a cobweb has another quad in the same place that faces away, with the light of the
// other side, and the raster leaves it out.
fn trace_raster(o: vec3<f32>, d: vec3<f32>, expect: f32, tol: f32) -> Hit {
    var best: Hit;
    if (!sound(o, d, expect + tol)) {
        return best;
    }
    var rq: ray_query;
    let tmin = max(expect - tol, 0.0);
    let flags = RAY_FLAG_CULL_BACK_FACING;
    rayQueryInitialize(&rq, tlas, RayDesc(flags, MASK_OPAQUE, tmin, expect + tol, o, d));
    var best_score = 3.4e38;
    while (rayQueryProceed(&rq)) {
        if (spent()) {
            rayQueryTerminate(&rq);
            continue;
        }
        let c = rayQueryGetCandidateIntersection(&rq);
        if (c.kind == RAY_QUERY_INTERSECTION_TRIANGLE) {
            // Never confirmed: every candidate in the band gets a look.
            var score = abs(c.t - expect);
            if (alpha_of(c.instance_custom_data, c.primitive_index, c.barycentrics) <= 0.1) {
                score += 2.0 * tol + 1.0;
            }
            if (score < best_score) {
                best_score = score;
                best = Hit(true, c.t, c.instance_custom_data, c.primitive_index, c.barycentrics);
            }
        }
    }
    // An opaque (solid layer) triangle commits by itself.
    let r = rayQueryGetCommittedIntersection(&rq);
    if (r.kind != RAY_QUERY_INTERSECTION_NONE && abs(r.t - expect) <= best_score) {
        return Hit(true, r.t, r.instance_custom_data, r.primitive_index, r.barycentrics);
    }
    return best;
}

fn occluded(o: vec3<f32>, d: vec3<f32>, tmax: f32) -> bool {
    if (!sound(o, d, tmax)) {
        return false;
    }
    var rq: ray_query;
    rayQueryInitialize(&rq, tlas, RayDesc(RAY_FLAG_TERMINATE_ON_FIRST_HIT, MASK_OPAQUE, 0.0, tmax, o, d));
    while (rayQueryProceed(&rq)) {
        if (spent()) {
            rayQueryTerminate(&rq);
            continue;
        }
        let c = rayQueryGetCandidateIntersection(&rq);
        if (c.kind == RAY_QUERY_INTERSECTION_TRIANGLE) {
            if (alpha_passes(c.instance_custom_data, c.primitive_index, c.barycentrics)) {
                rayQueryConfirmIntersection(&rq);
            }
        }
    }
    let r = rayQueryGetCommittedIntersection(&rq);
    return r.kind != RAY_QUERY_INTERSECTION_NONE;
}

struct Surface {
    pos: vec3<f32>,
    n: vec3<f32>,
    // The vertices of its triangle.
    idx: vec3<u32>,
    // Texture x vertex colour, display-encoded.
    albedo: vec3<f32>,
    // The vertex colour alone.
    tint: vec3<f32>,
    // Vertex light bytes: sky, block (interpolated), material, kind.
    light: u32,
    // Where the atlas was read, and at which mip level.
    uv: vec2<f32>,
    lod: f32,
};

// How bright a block's texture is on average where a hit landed (display-encoded): the atlas's
// last mip level, tinted like the surface.
fn average_shade(s: Surface) -> f32 {
    let last = max(i32(rt.pt.w) - 1, 0);
    let size = vec2<f32>(textureDimensions(atlas, last));
    let mean = textureLoad(atlas, vec2<i32>(s.uv * size), last).rgb;
    return pk_to_display(vec3<f32>(pk_luma(pk_to_linear(mean * s.tint)))).r;
}

// A point of a triangle on the atlas.
struct Texel {
    // The triangle's vertices and the point's share of each.
    idx: vec3<u32>,
    w: vec3<f32>,
    // Where to read the atlas, and at which mip level.
    uv: vec2<f32>,
    lod: f32,
};

// `area`: twice the triangle's, in blocks. `foot`: how many blocks wide the ray is there.
fn texel_at(idx: vec3<u32>, w: vec3<f32>, area: f32, foot: f32) -> Texel {
    let uv0 = v_uv(idx.x);
    let uv1 = v_uv(idx.y);
    let uv2 = v_uv(idx.z);
    let duv1 = (uv1 - uv0) * rt.atlas.xy;
    let duv2 = (uv2 - uv0) * rt.atlas.xy;
    let area_uv = abs(duv1.x * duv2.y - duv1.y * duv2.x);
    let texels = sqrt(area_uv / max(area, 1e-7));
    let lod = clamp(log2(max(texels * foot, 1.0)), 0.0, max(rt.pt.w - 1.0, 0.0));
    return Texel(idx, w, uv0 * w.x + uv1 * w.y + uv2 * w.z, lod);
}

// What shows at the point `p` (its place in the section) of a quad that others lie on: the raster
// draws them one after the other, each over the ones before it where its texel passes the alpha cut
// (`solid`: everywhere). A ray meets them all at the same distance and ends at any one of them.
fn topmost(hit: Texel, p: vec3<f32>, foot: f32, solid: bool) -> Texel {
    var top = hit;
    var quad = hit.idx.x;
    // The marks only lead on, to the last of a block's quads there.
    for (var i = 0u; i < 32u; i++) {
        let next = next_on_top(v_light(quad));
        if (next == 0u) {
            break;
        }
        quad += next * 4u;
        let corner = v_pos(quad);
        let u = v_pos(quad + 1u) - corner;
        let v = v_pos(quad + 3u) - corner;
        // How far along the quad's two sides the point is.
        let at = vec2<f32>(dot(p - corner, u) / dot(u, u), dot(p - corner, v) / dot(v, v));
        let on = clamp(at, vec2<f32>(0.0), vec2<f32>(1.0));
        if (any(abs(at - on) > vec2<f32>(0.001))) {
            continue;
        }
        // Its two triangles meet along the diagonal from the corner.
        let first = on.x >= on.y;
        let idx = quad + select(vec3<u32>(0u, 2u, 3u), vec3<u32>(0u, 1u, 2u), first);
        let share = select(vec2<f32>(on.x, on.y - on.x), vec2<f32>(on.x - on.y, on.y), first);
        let w = vec3<f32>(1.0 - max(on.x, on.y), share);
        let there = texel_at(idx, w, length(cross(u, v)), foot);
        if (solid || textureSampleLevel(atlas, atlas_samp, there.uv, there.lod).a > 0.1) {
            top = there;
        }
    }
    return top;
}

// The surface a hit lands on. `spread`: the ray's footprint growth in blocks per block of
// distance (picks the atlas mip).
fn surface(h: Hit, o: vec3<f32>, d: vec3<f32>, spread: f32) -> Surface {
    let hit = tri(h.inst, h.prim);
    let b = vec3<f32>(1.0 - h.bary.x - h.bary.y, h.bary.x, h.bary.y);
    let p0 = v_pos(hit.x);
    let p1 = v_pos(hit.y);
    let p2 = v_pos(hit.z);
    let c = cross(p1 - p0, p2 - p0);
    var n = normalize(c);
    if (dot(n, d) > 0.0) {
        n = -n;
    }
    let foot = spread * h.t / max(abs(dot(n, d)), 0.3);
    var at = texel_at(hit, b, length(c), foot);
    if (next_on_top(v_light(hit.x)) != 0u) {
        let p = p0 * b.x + p1 * b.y + p2 * b.z;
        at = topmost(at, p, foot, instances[h.inst].z == 0u);
    }
    let idx = at.idx;
    let w = at.w;
    let tex = textureSampleLevel(atlas, atlas_samp, at.uv, at.lod);
    let col = v_color(idx.x) * w.x + v_color(idx.y) * w.y + v_color(idx.z) * w.z;
    let l0 = v_light(idx.x);
    let l1 = v_light(idx.y);
    let l2 = v_light(idx.z);
    let sky = f32(l0 & 255u) * w.x + f32(l1 & 255u) * w.y + f32(l2 & 255u) * w.z;
    let blk = f32((l0 >> 8u) & 255u) * w.x + f32((l1 >> 8u) & 255u) * w.y + f32((l2 >> 8u) & 255u) * w.z;
    var s: Surface;
    s.pos = o + d * h.t;
    s.n = n;
    s.idx = idx;
    s.albedo = tex.rgb * col.rgb;
    s.tint = col.rgb;
    // Leaves and plants fill the vertex's top byte; its two top bits are the G-buffer's own.
    s.light = (u32(sky + 0.5) & 255u) | ((u32(blk + 0.5) & 255u) << 8u) | (l0 & 0x3f070000u);
    s.uv = at.uv;
    s.lod = at.lod;
    return s;
}

// ---------------------------------------------------------------- materials (resource pack maps)

fn has_pbr() -> bool {
    return rt.origin.w > 0.5;
}

// The pack's normal and specular maps where a hit landed, for the material G-buffer: the detail
// normal (octahedral) and the smoothness, reflectance code and occlusion bytes.
fn material_texel(s: Surface) -> vec2<u32> {
    let lod = max(s.lod - (rt.origin.w - 1.0), 0.0);
    let map = textureSampleLevel(surface_atlas, atlas_samp, s.uv, lod);
    // From one level: between two codes lies another code.
    let code = textureSampleLevel(code_atlas, atlas_samp, s.uv, round(lod)).r;
    let p0 = v_pos(s.idx.x);
    let e1 = v_pos(s.idx.y) - p0;
    let e2 = v_pos(s.idx.z) - p0;
    let uv0 = v_uv(s.idx.x);
    let d1 = v_uv(s.idx.y) - uv0;
    let d2 = v_uv(s.idx.z) - uv0;
    let det = d1.x * d2.y - d1.y * d2.x;
    var nd = s.n;
    if (abs(det) > 1e-14) {
        let r = 1.0 / det;
        // Along +u and toward the top of the texture (-v), flattened onto the surface.
        let tu = (e1 * d2.y - e2 * d1.y) * r;
        let tv = (e2 * d1.x - e1 * d2.x) * r;
        let t = tu - s.n * dot(s.n, tu);
        let up = -tv - s.n * dot(s.n, -tv);
        if (dot(t, t) > 1e-12 && dot(up, up) > 1e-12) {
            let m = map_normal(map.rg);
            // Toward the block's own normal far away: no shimmer where a texel is under a pixel.
            let k = 1.0 - smoothstep(2.5, 5.0, s.lod);
            let bent = normalize(t) * m.x + normalize(up) * m.y + s.n * m.z;
            nd = normalize(mix(s.n, bent, k));
        }
    }
    return vec2<u32>(oct_encode(nd), pack4x8unorm(vec4<f32>(map.a, code, map.b, 0.0)));
}

struct Material {
    // The detail normal (the block's own without maps).
    nd: vec3<f32>,
    smoothness: f32,
    // The specular map's reflectance code: F0 x 255, or a metal (from `FIRST_METAL` on).
    code: u32,
    ao: f32,
    // The texture has a specular map (else the vanilla material guesses stand).
    has: bool,
};

fn no_material(n: vec3<f32>) -> Material {
    return Material(n, 0.0, NO_SPECULAR, 1.0, false);
}

fn read_material(m: vec2<u32>) -> Material {
    let b = unpack4x8unorm(m.y);
    let code = (m.y >> 8u) & 255u;
    return Material(oct_decode(m.x), b.x, code, b.z, code != NO_SPECULAR);
}

fn is_metal(m: Material) -> bool {
    return m.has && m.code >= FIRST_METAL;
}

// ---------------------------------------------------------------- light

fn night() -> f32 {
    return 1.0 - pack.sun_color.w;
}

// 0 by night, in the Nether and in the End .. 1 by day.
fn day() -> f32 {
    return pack.sun_color.w;
}

fn nether() -> f32 {
    return select(0.0, 1.0, pack.misc.y < -0.5);
}

// How bright the night is around the lights: the night brightness setting (0.6 = default) as a
// multiplier on the moon and the night sky, 1 at the default.
fn night_scale() -> f32 {
    return 0.35 + rt.misc.x * 1.08;
}

// Sky light reaching a fully open surface (linear, before the vanilla sky-light falloff). Well
// under the sun's and the moon's direct light, so sunlit and moonlit ground stands out from the
// shade. By day less of it with the sun low, so what the sun still reaches glows; under rain clouds
// it is most of the light there is, and half of that in a thunderstorm.
fn sky_level() -> f32 {
    let rain = pack.sky_color.w;
    let clear = mix(1.0, 0.58, pack.ambient_color.w);
    let clouds = mix(clear, 0.7 * (1.0 - 0.48 * pack.time.z), rain);
    return mix(0.02 * night_scale() * (1.0 - 0.45 * rain), 0.52 * clouds, day()) * rt.light2.z;
}

// How much of the open sky's light a surface gets, from vanilla's sky light there: it falls off
// slower by day, when enough comes in through doors and windows to see a room by.
fn sky_share(light: u32) -> f32 {
    let sky = sky01(light);
    let day = select(day(), 0.0, (light & UNDER_WATER) != 0u);
    return mix(sky * sky, sky * sqrt(sky), day);
}

// The sky light's colour. By day: blue under a clear sky (it is what the shade is lit by), a cool
// lilac with the sun low, nearly grey under rain clouds. By night the pack's own.
fn sky_tint() -> vec3<f32> {
    let clear = mix(vec3<f32>(0.84, 0.97, 1.2), vec3<f32>(0.96, 0.95, 1.18), pack.ambient_color.w);
    let c = mix(clear, vec3<f32>(0.88, 0.98, 1.24), pack.sky_color.w);
    return mix(pack.ambient_color.rgb, c, day());
}

// What daylight adds to the sky light on a surface facing `n` in the open: the sunlit ground
// throws warm light up at walls and ceilings, and the sky around the sun is brighter than the
// rest. Both keep the shade from being one flat tone.
fn day_fill(n: vec3<f32>) -> vec3<f32> {
    let d = day();
    if (d <= 0.0) {
        return vec3<f32>(0.0);
    }
    let l = pack.sun_disc.xyz;
    let up = max(l.y, 0.0);
    let sun = pack.sun_color.rgb * 1.35 * pack.sun_screen.w * rt.day.x;
    let ground = sun * up * vec3<f32>(0.36, 0.32, 0.25) * (0.5 - 0.5 * n.y);
    let toward = max(dot(n, normalize(vec3<f32>(l.x, 0.2, l.z))), 0.0);
    let low = pack.ambient_color.w * (1.0 - pack.sky_color.w);
    let glow = mix(sun * 0.09, vec3<f32>(0.42, 0.24, 0.12) * d, low) * toward;
    return (ground + glow) * d * rt.light2.z;
}

// What never goes fully black: a cool night floor (a warm haze in the Nether).
fn floor_light() -> vec3<f32> {
    let tint = mix(vec3<f32>(0.42, 0.52, 1.0), pk_to_linear(pack.fog_color.rgb) * 1.5 + vec3<f32>(0.04), nether());
    let dark = max(night(), nether());
    return tint * rt.misc.x * (0.004 + 0.02 * dark);
}

// The sun's or moon's colour at full exposure to it. What sun gets through rain clouds comes from
// all over them: only a hint of it still casts a shadow.
fn direct_color() -> vec3<f32> {
    var c = pack.sun_color.rgb * vec3<f32>(1.38, 1.35, 1.24) * (rt.day.x * (1.0 - 0.5 * pack.sky_color.w));
    if (pack.sun_screen.w < 0.5) {
        // The moon: a cold light, far dimmer than the sun but several times the night's sky
        // light, so moonlit ground and walls show with clear blue shadows while the block lights
        // still carry the night; scaled by the moonlight and night brightness settings.
        c = pack.sun_color.rgb * vec3<f32>(0.72, 0.9, 1.32) * 0.5 * rt.light2.w * night_scale();
    }
    return c;
}

fn saturate_light(c: vec3<f32>) -> vec3<f32> {
    let l = pk_luma(c);
    return max(vec3<f32>(l) + (c - vec3<f32>(l)) * rt.light.z, vec3<f32>(0.0));
}

// How much of the block lights shows at a surface: by day the open sky outshines them, less so
// with the sun low or under rain clouds.
fn lamp_share(light: u32) -> f32 {
    let d = day();
    if (d <= 0.0) {
        return 1.0;
    }
    let dim = max(0.65 * pack.ambient_color.w, pack.sky_color.w * (0.45 + 0.3 * pack.time.z));
    return 1.0 - d * (1.0 - dim) * smoothstep(0.45, 0.95, sky01(light));
}

// Vanilla's block light as a warm fill: stands for the bounces of block light (and for lights
// past the grid or cell caps).
fn block_fill(b: f32) -> vec3<f32> {
    return vec3<f32>(1.0, 0.72, 0.46) * pow(b, 2.4) * 0.85 * rt.light.x;
}

// A light of the list, with its position relative to the scene origin.
fn light_at(i: u32) -> Light {
    let l = lights[i];
    return Light(rt.grid.xyz + l.pos, l.range, l.color, l.radius);
}

// One light's unshadowed irradiance at a surface.
fn light_eval(l: Light, pos: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let to = l.pos - pos;
    let d2 = dot(to, to);
    let d = sqrt(d2);
    if (d >= l.range || d < 1e-4) {
        return vec3<f32>(0.0);
    }
    let ndl = max(dot(n, to / d), 0.0);
    let x = d / l.range;
    let x2 = x * x;
    let window = clamp(1.0 - x2 * x2, 0.0, 1.0);
    // Close to inverse square: bright, coloured pools that fall off fast.
    let atten = 2.6 / (0.35 + d2) * window * window;
    return saturate_light(l.color) * ndl * atten;
}

// The light grid cell holding `pos`: offset << 8 | count, 0 outside the grid or with the block
// lights off.
fn light_cell(pos: vec3<f32>) -> u32 {
    if (rt.atlas.w < 0.5 || rt.light.x <= 0.0 || rt.grid.w < 0.5) {
        return 0u;
    }
    let cf = floor((pos - rt.grid.xyz) / CELL);
    if (any(cf < vec3<f32>(0.0)) || cf.x >= f32(GRID_X) || cf.y >= f32(GRID_Y) || cf.z >= f32(GRID_Z)) {
        return 0u;
    }
    return cells[u32(cf.x) + GRID_X * (u32(cf.y) + GRID_Y * u32(cf.z))];
}

// Block lights at an open surface without shadow rays or noise: the sum over the cell's lights
// (the first 16).
fn block_lights_open(pos: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let packed = light_cell(pos);
    let offset = packed >> 8u;
    let count = min(packed & 255u, 16u);
    var total = vec3<f32>(0.0);
    for (var k = 0u; k < count; k++) {
        total += light_eval(light_at(cell_lights[offset + k]), pos, n);
    }
    return total;
}

// Block lights at a surface: resampled importance sampling over the grid cell's lights, one
// shadow ray per sample.
fn block_lights(pos: vec3<f32>, n: vec3<f32>, seed: ptr<function, u32>) -> vec3<f32> {
    let packed = light_cell(pos);
    let offset = packed >> 8u;
    let count = packed & 255u;
    if (count == 0u) {
        return vec3<f32>(0.0);
    }
    let m = min(count, 8u);
    var total = vec3<f32>(0.0);
    for (var s = 0u; s < LIGHT_SAMPLES; s++) {
        var w_sum = 0.0;
        var chosen = 0u;
        var chosen_p = 0.0;
        for (var k = 0u; k < m; k++) {
            var j = k;
            if (count > 8u) {
                j = min(u32(rnd(seed) * f32(count)), count - 1u);
            }
            let li = cell_lights[offset + j];
            let p_hat = pk_luma(light_eval(light_at(li), pos, n));
            w_sum += p_hat;
            if (p_hat > 0.0 && rnd(seed) * w_sum < p_hat) {
                chosen = li;
                chosen_p = p_hat;
            }
        }
        if (w_sum <= 0.0 || chosen_p <= 0.0) {
            continue;
        }
        let l = light_at(chosen);
        let f = light_eval(l, pos, n);
        let weight = w_sum / chosen_p * f32(count) / f32(m);
        let aim = l.pos + in_sphere(seed) * l.radius;
        let to = aim - pos;
        let dist = length(to);
        let o = pos + n * 0.02;
        // Stop short of the light's own block.
        if (!occluded(o, to / dist, dist - (l.radius * 1.75 + 0.05))) {
            total += f * weight;
        }
    }
    return total / f32(LIGHT_SAMPLES);
}

// Whether a cloud fills cell `c` of their picture.
fn cloud_cell(c: vec2<i32>) -> f32 {
    let x = u32(c.x) & 255u;
    let word = climate[CLOUDS_AT + (u32(c.y) & 255u) * 8u + (x >> 5u)];
    return f32((word >> (x & 31u)) & 1u);
}

// How much of the sun gets past the clouds to `pos`, by day: their shadows have soft edges, fade
// with the sun low (they reach too far then) and are gone under a rainy sky.
fn cloud_shade(pos: vec3<f32>) -> f32 {
    let l = pack.light_dir.xyz;
    let k = rt.day.z * day() * pack.sun_screen.w * (1.0 - pack.sky_color.w) * smoothstep(0.1, 0.3, l.y);
    let up = rt.clouds.z - pos.y;
    if (k <= 0.0 || rt.clouds.w <= 0.0 || up <= 0.0) {
        return 1.0;
    }
    let q = (pos.xz + l.xz * (up / l.y) + rt.clouds.xy) * rt.clouds.w - vec2<f32>(0.5);
    let i = floor(q);
    let f = smoothstep(vec2<f32>(0.2), vec2<f32>(0.8), q - i);
    let c = vec2<i32>(i);
    let near = mix(cloud_cell(c), cloud_cell(c + vec2<i32>(1, 0)), f.x);
    let far = mix(cloud_cell(c + vec2<i32>(0, 1)), cloud_cell(c + vec2<i32>(1, 1)), f.x);
    return 1.0 - k * mix(near, far, f.y);
}

// Sun or moon light at a surface, with a shadow ray when `shadow` (else the sky light stands in).
fn sun_light(pos: vec3<f32>, n: vec3<f32>, light: u32, shadow: bool, seed: ptr<function, u32>) -> vec3<f32> {
    let l = pack.light_dir.xyz;
    if (pack.light_dir.w <= 0.0) {
        return vec3<f32>(0.0);
    }
    var ndl = dot(n, l);
    // The side of the surface the shadow ray leaves from.
    var side = n;
    if (is_foliage(light)) {
        // Thin leaves: the sun or moon shines through from behind, a little dimmer.
        if (ndl < 0.0) {
            ndl = -ndl * 0.55;
            side = -n;
        }
        if (material_of(light) == MAT_PLANT) {
            // Crossed quads have no real facing: soften toward flat light.
            ndl = mix(ndl, 0.6, 0.5);
        }
    }
    if (ndl <= 0.0) {
        return vec3<f32>(0.0);
    }
    var vis = smoothstep(0.8, 0.97, sky01(light));
    if (shadow) {
        let dir = cone_dir(l, 0.002 + 0.05 * rt.sun.y, seed);
        vis = select(1.0, 0.0, occluded(pos + side * 0.02, dir, 512.0));
    }
    return direct_color() * ndl * vis * cloud_shade(pos);
}

// Sky radiance seen along a direction (reflections and misses).
fn sky_radiance(dir: vec3<f32>) -> vec3<f32> {
    let sky = pk_to_linear(pack.sky_color.rgb);
    let fog = pk_to_linear(pack.fog_color.rgb);
    var c = mix(fog, sky, smoothstep(-0.05, 0.45, dir.y));
    let sun = pack.sun_disc.xyz;
    let day = pack.sun_color.w;
    let ds = dot(dir, sun);
    if (pack.sunrise.a > 0.0) {
        // The glow of sunrise and sunset, low in the sky around the sun.
        let glow = pow(max(ds, 0.0), 3.0) * exp(-max(dir.y, 0.0) * 3.5) * pack.sunrise.a;
        c = mix(c, pk_to_linear(pack.sunrise.rgb) * 1.15, glow * (1.0 - pack.sky_color.w));
    }
    if (dir.y < 0.0) {
        c = c * 0.35;
    }
    c += vec3<f32>(1.0, 0.88, 0.7) * smoothstep(0.9990, 0.9997, ds) * 16.0 * day * (1.0 - pack.sky_color.w);
    let dm = dot(dir, -sun);
    c += vec3<f32>(0.75, 0.85, 1.0) * smoothstep(0.9986, 0.9995, dm) * 2.5 * rt.light2.w * night();
    // A soft glow around both, so their reflections read on rippled water.
    c += vec3<f32>(1.0, 0.86, 0.66) * pow(max(ds, 0.0), 300.0) * 1.2 * day * (1.0 - pack.sky_color.w);
    c += vec3<f32>(0.66, 0.8, 1.0) * pow(max(dm, 0.0), 300.0) * 0.3 * rt.light2.w * night();
    return c * (1.0 - nether() * 0.5);
}

// The sky a reflection at `o` sees along `d`: by day with the clouds in it.
fn sky_reflected(o: vec3<f32>, d: vec3<f32>) -> vec3<f32> {
    let c = sky_radiance(d);
    let up = rt.clouds.z - o.y;
    if (day() <= 0.0 || rt.clouds.w <= 0.0 || up <= 0.0 || d.y < 0.02) {
        return c;
    }
    let p = o.xz + d.xz * (up / d.y);
    // As far as they are drawn.
    let near = 1.0 - smoothstep(180.0, 360.0, length(p - rt.eye.xz));
    if (near <= 0.0) {
        return c;
    }
    let a = cloud_cell(vec2<i32>(floor((p + rt.clouds.xy) * rt.clouds.w)));
    return mix(c, pk_to_linear(rt.cloud_color.rgb), a * rt.cloud_color.a * near * day());
}

// Sky light arriving along a direction from the open sky (path tracing).
fn sky_ambient(dir: vec3<f32>) -> vec3<f32> {
    let ground = select(0.3, 1.0, dir.y >= 0.0);
    return sky_tint() * sky_level() * ground;
}

// How bright a lightning flash is right now, 0 without one.
fn flash() -> f32 {
    return rt.weather.z * (1.0 - 0.85 * day() * (1.0 - pack.sky_color.w));
}

// From `pos` to the part of the bolt that lights it. The bolt is a line from the ground up: that is
// the point of it nearest in height, a little above the surface.
fn to_bolt(pos: vec3<f32>) -> vec3<f32> {
    let y = clamp(pos.y + 16.0, rt.bolt.y + 4.0, rt.bolt.y + 90.0);
    return vec3<f32>(rt.bolt.x, y, rt.bolt.z) - pos;
}

// Whether something keeps the bolt's light from a surface (one ray, and only where `flash_light`
// has any of that light to give).
fn bolt_hidden(pos: vec3<f32>, n: vec3<f32>, light: u32) -> bool {
    if (flash() <= 0.0 || rt.bolt.w <= 0.5 || sky01(light) <= 0.5) {
        return false;
    }
    let to = to_bolt(pos);
    let dist = max(length(to), 1.0);
    if (dot(n, to / dist) <= 0.0 && !is_foliage(light)) {
        return false;
    }
    return occluded(pos + n * 0.02, to / dist, dist);
}

// The light of a lightning flash on a surface: the whole sky lights up, cold and even (about as
// bright as vanilla draws the open ground then), and the bolt itself lights what faces it. In
// clear daylight, where bolts also mark a kill on some servers, little of it shows. Kept out of the
// denoised lighting, so it comes and goes with the flash.
fn flash_light(pos: vec3<f32>, n: vec3<f32>, light: u32) -> vec3<f32> {
    let f = flash();
    if (f <= 0.0) {
        return vec3<f32>(0.0);
    }
    let sky = sky01(light);
    var e = vec3<f32>(0.8, 0.88, 1.12) * 0.62 * (0.72 + 0.28 * n.y) * sky * sky;
    if (rt.bolt.w > 0.5 && sky > 0.0) {
        let to = to_bolt(pos);
        let dist = max(length(to), 1.0);
        var ndl = dot(n, to / dist);
        if (is_foliage(light)) {
            ndl = mix(abs(ndl), 0.6, 0.4);
        }
        if (ndl > 0.0) {
            let near = 2.6 / (1.0 + dist * dist / 900.0);
            let vis = smoothstep(0.5, 0.95, sky) * select(1.0, 0.0, (light & BOLT_HIDDEN) != 0u);
            e += vec3<f32>(0.74, 0.84, 1.18) * ndl * near * vis;
        }
    }
    return e * f;
}

fn emission(albedo_lin: vec3<f32>, albedo_display: vec3<f32>, kind: u32) -> vec3<f32> {
    let m = max(albedo_display.r, max(albedo_display.g, albedo_display.b));
    var mask = smoothstep(0.42, 0.75, m);
    if (kind == K_GLOWSTONE || kind == K_LAVA || kind == K_LAMP || kind == K_SEA_LANTERN || kind == K_PORTAL) {
        mask = 1.0;
    } else if (kind == K_FURNACE || kind == K_PUMPKIN) {
        mask = smoothstep(0.6, 0.85, m);
    }
    return albedo_lin * mask * rt.light2.y * 2.5;
}

// A surface lit cheaply (reflections and path-traced bounces): vanilla's light bytes stand in for
// what is not traced.
fn shade_hit(s: Surface, shadow: bool, seed: ptr<function, u32>) -> vec3<f32> {
    let alb = pk_to_linear(s.albedo);
    var e = floor_light() + (sky_tint() * sky_level() + day_fill(s.n)) * sky_share(s.light);
    let lamps = lamp_share(s.light);
    e += block_fill(block01(s.light)) * 1.6 * lamps;
    e += sun_light(s.pos, s.n, s.light, shadow, seed);
    var c = alb * e;
    if (material_of(s.light) == MAT_EMISSIVE) {
        c += emission(alb, s.albedo, kind_of(s.light)) * mix(0.6, 1.0, lamps);
    }
    return c;
}

// Radiance along a reflected ray. `spread`: how much its footprint grows, in blocks per block.
fn trace_radiance(o: vec3<f32>, d: vec3<f32>, spread: f32, seed: ptr<function, u32>) -> vec3<f32> {
    let h = trace(o, d, 384.0, MASK_OPAQUE);
    if (!h.hit) {
        return sky_reflected(o, d);
    }
    let s = surface(h, o, d, spread);
    return shade_hit(s, false, seed) + pk_to_linear(s.albedo) * flash_light(s.pos, s.n, s.light);
}

// ---------------------------------------------------------------- passes

struct Shading {
    diffuse: vec3<f32>,
    specular: vec4<f32>,
};

// How much of its daylight a surface gets through windows, doors and gaps: by day, under a roof that
// some sky light still gets under (none in the open, in the dark and under water).
fn room_share(light: u32) -> f32 {
    if (rt.day.w < 0.5 || (light & UNDER_WATER) != 0u) {
        return 0.0;
    }
    let sky = sky01(light);
    let share = smoothstep(0.05, 0.3, sky) * clamp(1.1 - 1.25 * sky * sky, 0.0, 1.0);
    // Next to a wall in the open there is too little to show: no rays for it.
    return select(day() * share, 0.0, share < 0.02);
}

// The light the ray `d` from a room brings in: the sky's through a window, or what a sunlit surface
// it meets throws back.
fn window_light(o: vec3<f32>, n: vec3<f32>, d: vec3<f32>, seed: ptr<function, u32>) -> vec3<f32> {
    let h = trace(o, d, 32.0, MASK_OPAQUE);
    var c = sky_tint() * sky_level() * select(0.6, 1.0, d.y >= 0.0);
    if (h.hit) {
        let s = surface(h, o, d, 0.01);
        let open = smoothstep(0.8, 0.97, sky01(s.light));
        if (open <= 0.0) {
            return vec3<f32>(0.0);
        }
        c = pk_to_linear(s.albedo) * (sun_light(s.pos, s.n, s.light, false, seed) + c * open) * 0.6;
    }
    // Few rays find a way out of a room, and eyes used to it see that light as brighter than it is.
    // Under trees, bridges and floating islands many do, and there it counts for less: up to four
    // more rays tell, only where this one found daylight and only until another does. The light a
    // surface gets this way rises fast with the first gaps and levels off at half the open sky's.
    var shut = true;
    for (var i = 0u; i < 4u && shut; i++) {
        let more = trace(o, cosine_dir(n, seed), 32.0, MASK_SOLID);
        shut = more.hit && sky01(v_light(tri(more.inst, more.prim).x)) <= 0.87;
    }
    return c * select(0.45, 7.5, shut);
}

fn shade_diffuse(pos: vec3<f32>, n: vec3<f32>, light: u32, seed: ptr<function, u32>) -> vec3<f32> {
    var e = sun_light(pos, n, light, rt.sun.x > 0.5, seed);
    let lamps = lamp_share(light);
    if (lamps > 0.004) {
        e += block_lights(pos, n, seed) * lamps;
    }
    let fill = block_fill(block01(light)) * rt.light2.x * lamps;
    if (!PATH_TRACED) {
        // Ray traced: sky light and fill, darkened by ray-traced occlusion.
        var ao = 1.0;
        if (rt.sun.z > 0.5) {
            let dir = cosine_dir(n, seed);
            let h = trace(pos + n * 0.02, dir, rt.sun.w, MASK_OPAQUE);
            if (h.hit) {
                ao = mix(0.1, 1.0, sqrt(clamp(h.t / rt.sun.w, 0.0, 1.0)));
            }
            if (is_foliage(light)) {
                // A canopy is mostly air: its neighbours shade a leaf only softly.
                ao = mix(1.0, ao, 0.45);
            }
        }
        let open = (sky_tint() * sky_level() * (0.75 + 0.25 * n.y) + day_fill(n)) * sky_share(light);
        e += (open + fill + floor_light()) * ao;
    } else {
        // Path traced: bounces.
        var indirect = vec3<f32>(0.0);
        var throughput = vec3<f32>(1.0);
        var o = pos + n * 0.02;
        var nn = n;
        let bounces = u32(rt.pt.x);
        for (var b = 0u; b < bounces; b++) {
            let dir = cosine_dir(nn, seed);
            let h = trace(o, dir, 256.0, MASK_OPAQUE);
            if (!h.hit) {
                indirect += throughput * sky_ambient(dir);
                break;
            }
            let s = surface(h, o, dir, 0.01);
            indirect += throughput * shade_hit(s, b == 0u, seed);
            throughput *= pk_to_linear(s.albedo);
            if (max(throughput.r, max(throughput.g, throughput.b)) < 0.02) {
                break;
            }
            o = s.pos + s.n * 0.02;
            nn = s.n;
        }
        e += indirect * rt.pt.y + fill * 0.5 + floor_light();
    }
    return e;
}

// A surface's reflection roughness from its wetness and, if `glossy`, its material.
fn spec_roughness(wet: vec2<f32>, light: u32, glossy: bool) -> f32 {
    let amount = max(wet.x * 0.55, wet.y);
    // Falling drops keep a puddle from lying still.
    let still = 0.015 + 0.01 * rt.day.y;
    let rough = mix(0.28, still, clamp(wet.y / max(amount, 1e-4), 0.0, 1.0));
    if (glossy) {
        let kind = kind_of(light);
        if (kind == G_METAL) {
            return 0.14;
        } else if (kind == G_ICE) {
            return 0.02;
        }
        return min(rough, 0.07);
    }
    return rough;
}

struct Spec {
    rough: f32,
    f0: vec3<f32>,
    // How much traced reflection there is (0 = none traced).
    amount: f32,
};

// How a surface reflects: its wetness, and the resource pack's specular map or, where it has none,
// the vanilla material guesses.
fn spec_of(wet: vec2<f32>, light: u32, albedo_display: vec3<f32>, m: Material) -> Spec {
    let glossy = rt.refl.x > 0.5 && material_of(light) == MAT_GLOSSY && !m.has;
    var amount = max(wet.x * 0.55, wet.y);
    var rough = spec_roughness(wet, light, glossy);
    var f0 = vec3<f32>(0.02);
    if (glossy) {
        let kind = kind_of(light);
        if (kind == G_METAL) {
            f0 = pk_to_linear(albedo_display);
        } else if (kind != G_ICE) {
            f0 = vec3<f32>(0.045);
        }
        amount = 1.0;
    }
    if (m.has) {
        let own = (1.0 - m.smoothness) * (1.0 - m.smoothness);
        // A wet film smooths whatever is under it.
        rough = select(own, min(own, rough), amount > 0.001);
        f0 = vec3<f32>(f32(m.code) / 255.0);
        if (is_metal(m)) {
            f0 = metal_f0(m.code, pk_to_linear(albedo_display));
        } else if (max(wet.x, wet.y) > 0.001) {
            // The film reflects like water, whatever is under it.
            f0 = max(f0, vec3<f32>(0.02));
        }
        // Traced reflections on the shiny ones; the rough rest gets only the highlights.
        amount = max(amount, 1.0 - smoothstep(0.3, 0.4, own));
    }
    return Spec(rough, f0, amount);
}

fn shade_specular(pos: vec3<f32>, n: vec3<f32>, d: vec3<f32>, light: u32, albedo_display: vec3<f32>, m: Material, seed: ptr<function, u32>) -> vec4<f32> {
    let wet = wetness(pos, n, light, albedo_display);
    let sp = spec_of(wet, light, albedo_display, m);
    if (sp.amount <= 0.001) {
        return vec4<f32>(0.0);
    }
    // The detail normal tilts the reflection; the block's own keeps it out of the surface.
    var nd = m.nd;
    if (rt.day.y > 0.0 && wet.y > 0.02) {
        // Drops ring in the puddles.
        let near = 1.0 - smoothstep(10.0, 28.0, length(pos - rt.eye.xyz));
        let s = rain_rings(world_wrapped(pos).xz, pack.time.x) * (0.4 * rt.day.y * wet.y * near);
        nd = normalize(nd + vec3<f32>(-s.x, 0.0, -s.y));
    }
    let ndv = max(dot(nd, -d), 0.001);
    let fres = sp.f0 + (vec3<f32>(1.0) - sp.f0) * pow(1.0 - ndv, 5.0);
    var r = reflect(d, nd);
    r = normalize(r + in_sphere(seed) * sp.rough);
    if (dot(r, n) < 0.0) {
        r = reflect(r, n);
    }
    // Where drops keep the puddles moving, nothing averages the grain of a sharp texture in them
    // away: it is read as wide as the ray scatters.
    let rad = trace_radiance(pos + n * 0.02, r, 0.004 + sp.rough * rt.day.y, seed);
    return vec4<f32>(rad * fres * sp.amount, sp.rough);
}

// GGX highlight of a light from `l` on a surface (normal `n`, toward the eye `v`), times n.l, in
// the units the diffuse uses (albedo x irradiance, Lambert's pi folded in).
fn ggx(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, rough: f32, f0: vec3<f32>) -> vec3<f32> {
    let ndl = dot(n, l);
    if (ndl <= 0.0) {
        return vec3<f32>(0.0);
    }
    let h = normalize(v + l);
    let ndv = max(dot(n, v), 0.001);
    let ndh = max(dot(n, h), 0.0);
    let vdh = max(dot(v, h), 0.0);
    // No pinpoint fireflies from the analytic lights.
    let a = max(rough * rough, 0.006);
    let a2 = a * a;
    let dd = ndh * ndh * (a2 - 1.0) + 1.0;
    let dist = a2 / (dd * dd);
    let k = (rough + 1.0) * (rough + 1.0) / 8.0;
    let vis = 1.0 / ((ndl * (1.0 - k) + k) * (ndv * (1.0 - k) + k));
    let f = f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - vdh, 5.0);
    return min(f * dist * vis * 0.25 * ndl, vec3<f32>(64.0));
}

struct BlockDetail {
    // The cell's lights at the block's own normal, at the detail normal, and their highlights.
    flat: vec3<f32>,
    bent: vec3<f32>,
    spec: vec3<f32>,
};

// The block lights of `pos`'s cell (the first 16), unshadowed, for the detail on top of the
// denoised lighting.
fn block_detail(pos: vec3<f32>, n: vec3<f32>, nd: vec3<f32>, v: vec3<f32>, sp: Spec) -> BlockDetail {
    var r = BlockDetail(vec3<f32>(0.0), vec3<f32>(0.0), vec3<f32>(0.0));
    let packed = light_cell(pos);
    let offset = packed >> 8u;
    let count = min(packed & 255u, 16u);
    for (var k = 0u; k < count; k++) {
        let l = light_at(cell_lights[offset + k]);
        let to = l.pos - pos;
        let d2 = dot(to, to);
        let d = sqrt(d2);
        if (d >= l.range || d < 1e-4) {
            continue;
        }
        let dir = to / d;
        let x = d / l.range;
        let x2 = x * x;
        let window = clamp(1.0 - x2 * x2, 0.0, 1.0);
        let c = saturate_light(l.color) * (2.6 / (0.35 + d2) * window * window);
        r.flat += c * max(dot(n, dir), 0.0);
        r.bent += c * max(dot(nd, dir), 0.0);
        r.spec += c * ggx(nd, v, dir, sp.rough, sp.f0);
    }
    return r;
}

struct Detail {
    // The lighting with the detail normal and occlusion in.
    e: vec3<f32>,
    // The highlights of the sun or moon and the block lights.
    spec: vec3<f32>,
};

// The resource pack's detail on the denoised lighting `e` (computed with the block's own normal,
// so the denoiser could blur it): the sun or moon share (its visibility estimated from `e`) and
// the block lights' share re-lit with the detail normal, the sky's tilted, all times the map's
// occlusion; plus the GGX highlights of the same lights.
fn detail_light(e: vec3<f32>, pos: vec3<f32>, n: vec3<f32>, m: Material, v: vec3<f32>, sp: Spec, light: u32) -> Detail {
    let nd = m.nd;
    var sun_part = vec3<f32>(0.0);
    var sun_ratio = 1.0;
    var spec = vec3<f32>(0.0);
    let l = pack.light_dir.xyz;
    let ndl = dot(n, l);
    if (pack.light_dir.w > 0.0 && ndl > 0.0) {
        let direct = direct_color() * ndl;
        let open = (sky_tint() * sky_level() * (0.75 + 0.25 * n.y) + day_fill(n)) * sky_share(light)
            + block_fill(block01(light)) * rt.light2.x * lamp_share(light) + floor_light();
        let vis = clamp((pk_luma(e) - pk_luma(open)) / max(pk_luma(direct), 1e-5), 0.0, 1.0);
        sun_part = direct * vis;
        sun_ratio = clamp(max(dot(nd, l), 0.0) / ndl, 0.0, 2.5);
        spec += direct_color() * ggx(nd, v, l, sp.rough, sp.f0) * vis;
    }
    var rest = max(e - sun_part, vec3<f32>(0.0));
    let b = block_detail(pos + n * 0.02, n, nd, v, sp);
    let block = min(b.flat, rest);
    let block_ratio = clamp(b.bent / max(b.flat, vec3<f32>(1e-4)), vec3<f32>(0.0), vec3<f32>(2.5));
    rest -= block;
    let sky_ratio = (0.75 + 0.25 * nd.y) / (0.75 + 0.25 * n.y);
    let lit = sun_part * sun_ratio + block * block_ratio + rest * sky_ratio;
    // The block lights' highlights only as far as their light arrived (none through a wall).
    let arrived = clamp(pk_luma(block) / max(pk_luma(b.flat), 1e-5), 0.0, 1.0);
    return Detail(lit * m.ao, spec + b.spec * arrived);
}

// ---------------------------------------------------------------- water

// The water surface's slope (d height / dx, d height / dz) at a world-anchored position: six
// travelling waves, long swells to short ripples, each a whole number of cycles per 1024 blocks
// so the eye wrap is seamless.
fn wave_slope(p: vec2<f32>, t: f32) -> vec2<f32> {
    let k = TAU / 1024.0;
    // (cycles in x, cycles in z, speed, height in blocks)
    var waves = array<vec4<f32>, 6>(
        vec4<f32>(96.0, 40.0, 1.1, 0.030),
        vec4<f32>(-52.0, 130.0, 1.5, 0.024),
        vec4<f32>(210.0, 150.0, 2.3, 0.012),
        vec4<f32>(-300.0, -260.0, 3.1, 0.008),
        vec4<f32>(470.0, -190.0, 3.9, 0.0045),
        vec4<f32>(-150.0, 560.0, 4.7, 0.0035),
    );
    var slope = vec2<f32>(0.0);
    for (var i = 0u; i < 6u; i++) {
        let w = waves[i];
        let phase = (p.x * w.x + p.y * w.y) * k + t * w.z;
        slope += w.w * cos(phase) * vec2<f32>(w.x, w.y) * k;
    }
    return slope;
}

// The rippled normal of an up-facing water surface at `pos`, `dist` blocks from the eye: calmer
// far away, where a ripple is smaller than a pixel and would only shimmer.
fn water_normal(pos: vec3<f32>, dist: f32) -> vec3<f32> {
    let calm = mix(1.0, 0.35, smoothstep(24.0, 110.0, dist));
    var s = wave_slope(world_wrapped(pos).xz, pack.time.x) * (3.0 * rt.water.y * calm);
    if (rt.day.y > 0.0 && dist < 40.0) {
        // Rain falling on it.
        let rain = rt.day.y * climate_at(pos).x * (1.0 - smoothstep(14.0, 40.0, dist));
        s += rain_rings(world_wrapped(pos).xz, pack.time.x) * (0.8 * rain);
    }
    return normalize(vec3<f32>(-s.x, 1.0, -s.y));
}

// What a block of water takes out of the light passing through it, per channel: red goes first,
// so shallow water is clear with a cyan tint and deep water turns blue.
fn water_absorption() -> vec3<f32> {
    return vec3<f32>(0.46, 0.12, 0.075) / max(rt.water.x, 0.05);
}

// The caustic web's average brightness (`caustic` over a large area).
const CAUSTIC_MEAN: f32 = 0.12;

// Caustics on the bottom: a web of thin, wandering threads of light where three crossing ripples
// cancel out, in two layers drifting apart (0 = none, [`CAUSTIC_MEAN`] on average, about a tenth
// of the bottom lit). `footprint`: blocks per lighting texel there; where a thread gets thinner
// than that, it fades to the average instead of flickering.
fn caustic(p: vec2<f32>, t: f32, footprint: f32) -> f32 {
    var total = 0.0;
    var s = 1.0;
    for (var layer = 0; layer < 2; layer++) {
        let warp = vec2<f32>(sin(p.y * 0.71 * s + t * 0.37), cos(p.x * 0.63 * s - t * 0.29)) * 0.55;
        let q = p * (2.4 * s) + warp;
        let a = sin(dot(q, vec2<f32>(0.97, 0.26)) + t * 0.9);
        let b = sin(dot(q, vec2<f32>(-0.71, 0.70)) - t * 0.75);
        let c = sin(dot(q, vec2<f32>(-0.26, -0.97)) + t * 1.1);
        let line = 1.0 - abs(a + b + c) * 0.3333;
        total += pow(line, 28.0);
        s = 1.6;
    }
    return mix(total, CAUSTIC_MEAN, smoothstep(0.025, 0.1, footprint));
}

// Vanilla's fog over a point `dist` blocks away along the pixel direction `d`: 0 clear .. 1 fully
// fogged (the screen-space fog fogs the terrain before the water draws; this fogs the water).
fn fog_amount(dist: f32, d: vec3<f32>) -> f32 {
    var x = dist;
    if (pack.fog_params.w < 0.5) {
        // Planar: the distance along the view axis.
        x = dist * max(dot(d, pixel_dir(rt.size.xy * 0.5)), 0.0);
    }
    if (pack.fog_color.w > 0.5) {
        return 1.0 - clamp(exp(-pack.fog_params.z * x), 0.0, 1.0);
    }
    let start = pack.fog_params.x;
    let end = pack.fog_params.y;
    if (end <= start) {
        return 0.0;
    }
    return 1.0 - clamp((end - x) / (end - start), 0.0, 1.0);
}

// Water's own surface, as a ray-traced pack draws it: reflections and the sun's or moon's
// glitter (`refl`, premultiplied by the Fresnel term in `rgb`, the term in `a`) and the light
// that comes back out of the water toward the eye (`under`: what the water scatters, plus the
// caustics on the bottom; the fresnel-weighted transmission of the bottom itself is the water
// pass's, at full resolution).
struct WaterShade {
    refl: vec4<f32>,
    under: vec3<f32>,
};

// `s`: the surface hit `wt` blocks along `d`; `t_floor`: the G-buffer's distance behind it (0 =
// sky, below 0 = unknown); `g`: the G-buffer texel there.
fn water_shade(s: Surface, d: vec3<f32>, wt: f32, t_floor: f32, g: vec4<u32>, seed: ptr<function, u32>) -> WaterShade {
    var n = s.n;
    if (s.n.y > 0.5) {
        n = water_normal(s.pos, wt);
    }
    let v = -d;
    let fres = 0.02 + 0.98 * pow(1.0 - max(dot(n, v), 0.0), 5.0);
    var r = reflect(d, n);
    if (dot(r, s.n) < 0.0) {
        r = reflect(r, s.n);
    }
    let sky = sky01(s.light);
    var rad: vec3<f32>;
    if (rt.refl.y > 0.5) {
        rad = trace_radiance(s.pos + s.n * 0.03, r, 0.004, seed);
    } else {
        // No traced reflections: the sky, dimmed where the surface does not see it.
        rad = sky_reflected(s.pos, r) * mix(0.06, 1.0, sky * sky);
    }
    // The sun's or moon's glitter: a GGX highlight on the ripples, where the light reaches; none
    // under rain clouds, which hide them.
    var glint = vec3<f32>(0.0);
    let l = pack.light_dir.xyz;
    let sun = direct_color() * cloud_shade(s.pos);
    if (pack.light_dir.w > 0.0 && dot(s.n, l) > 0.0) {
        let gl = ggx(n, v, l, 0.1, vec3<f32>(0.02)) * (1.0 - pack.sky_color.w);
        if (pk_luma(gl) > 0.002 && !occluded(s.pos + s.n * 0.03, l, 384.0)) {
            glint = sun * gl;
        }
    }
    // The light in the water: the sky's, the sun's or moon's (down through the surface) and the
    // block lights' at the surface, scattered back by the water's own (biome) colour, pulled from
    // vanilla's saturated blue toward a clean teal.
    let lin = pk_to_linear(s.albedo);
    let teal = vec3<f32>(pk_luma(lin)) * vec3<f32>(0.3, 0.92, 1.3);
    let body = mix(lin, teal, 0.6);
    let open = smoothstep(0.8, 0.97, sky);
    var e = floor_light() + sky_tint() * sky_level() * sky * sky;
    e += sun * max(l.y, 0.0) * open * pack.light_dir.w;
    e += (block_lights_open(s.pos + s.n * 0.02, s.n) + block_fill(block01(s.light)) * 0.5) * lamp_share(s.light);
    e += flash_light(s.pos, s.n, s.light);
    var thick = 48.0;
    if (t_floor > 0.0) {
        thick = max(t_floor - wt, 0.0);
    }
    let tr = exp(-water_absorption() * thick);
    var under = body * e * 0.5 * (vec3<f32>(1.0) - tr);
    // Caustics: the sun's or moon's light focused by the waves onto the bottom, seen through the
    // water.
    if (rt.water.z > 0.5 && t_floor > 0.0 && pack.light_dir.w > 0.0 && s.n.y > 0.5) {
        let bottom = rt.eye.xyz + d * t_floor;
        let nb = oct_decode(g.y);
        let ndl = dot(nb, l);
        if (ndl > 0.0) {
            let depth = max(s.pos.y - bottom.y, 0.0);
            // Sharp in shallow water, softer and fainter deeper down.
            let fade = smoothstep(0.05, 0.6, depth) * exp(-depth * 0.18);
            let footprint = t_floor * rt.atlas.z * rt.pt.z / max(abs(dot(nb, d)), 0.2);
            let pattern = caustic(world_wrapped(bottom).xz + l.xz * depth, pack.time.x * rt.water.y, footprint);
            if (fade * pattern > 0.004 && !occluded(bottom + nb * 0.02, l, 384.0)) {
                let alb = pk_to_linear(unpack4x8unorm(g.w).rgb);
                let down = exp(-water_absorption() * depth / max(l.y, 0.2));
                under += alb * sun * ndl * pattern * fade * 3.0 * down * tr;
            }
        }
    }
    // The air in front of it, as on the ground around it.
    let air = haze(d, wt, sky);
    under = mix(under, air.rgb, air.a);
    return WaterShade(vec4<f32>((rad * fres + glint) * (1.0 - air.a), fres), under);
}

// The nearest water along a ray: the translucent layer's water triangles only (stained glass and
// ice are passed through). That layer is built opaque, so the query is told to report its
// triangles as candidates; otherwise the nearest of them would be committed unseen.
fn trace_water(o: vec3<f32>, d: vec3<f32>, tmax: f32) -> Hit {
    if (!sound(o, d, tmax)) {
        return Hit(false, 0.0, 0u, 0u, vec2<f32>(0.0));
    }
    var rq: ray_query;
    rayQueryInitialize(&rq, tlas, RayDesc(RAY_FLAG_FORCE_NO_OPAQUE, MASK_TRANSLUCENT, 0.0, tmax, o, d));
    while (rayQueryProceed(&rq)) {
        if (spent()) {
            rayQueryTerminate(&rq);
            continue;
        }
        let c = rayQueryGetCandidateIntersection(&rq);
        if (c.kind == RAY_QUERY_INTERSECTION_TRIANGLE) {
            let inst = c.instance_custom_data;
            if (material_of(v_light(tri(inst, c.primitive_index).x)) == MAT_WATER) {
                rayQueryConfirmIntersection(&rq);
            }
        }
    }
    let r = rayQueryGetCommittedIntersection(&rq);
    return Hit(r.kind != RAY_QUERY_INTERSECTION_NONE, r.t, r.instance_custom_data, r.primitive_index, r.barycentrics);
}

// How far along `d` the eye sees water before `tmax` (0: none, or the eye is not in the air: the
// vanilla water is drawn then).
fn water_dist(d: vec3<f32>, tmax: f32) -> f32 {
    if (pack.misc.x >= 0.5) {
        return 0.0;
    }
    let h = trace_water(rt.eye.xyz, d, tmax);
    return select(0.0, h.t, h.hit);
}

// What a dispatch of a pass that traces rays is told (`pace.rs`): where it starts, in pixels (on a
// slow graphics card a pass is dispatched in parts), and which random numbers it draws.
struct Part {
    origin: vec2<u32>,
    draw: u32,
};
var<immediate> part: Part;

@compute @workgroup_size(8, 8)
fn cs_gbuffer(@builtin(global_invocation_id) at: vec3<u32>) {
    let id = part.origin + at.xy;
    let size = vec2<u32>(rt.size.xy);
    if (id.x >= size.x || id.y >= size.y) {
        return;
    }
    let q = vec2<i32>(id.xy);
    let depth = textureLoad(g_depth, q, 0);
    let px = vec2<f32>(id.xy) + vec2<f32>(0.5);
    if (depth >= 1.0) {
        // Sky.
        textureStore(g_water, q, vec4<f32>(water_dist(pixel_dir(px), 4096.0), 0.0, 0.0, 0.0));
        textureStore(g_surf, q, vec4<u32>(0u));
        return;
    }
    let raster = pixel_pos(px, depth);
    let expect = length(raster);
    let d = raster / max(expect, 1e-6);
    // The depth buffer's own error grows with the square of the distance.
    let tol = 0.04 + expect * (0.003 + expect * 3e-6);
    let water = water_dist(d, expect + tol);
    textureStore(g_water, q, vec4<f32>(water, 0.0, 0.0, 0.0));
    let h = trace_raster(rt.eye.xyz, d, expect, tol);
    if (!h.hit) {
        // Something the scene does not hold (or not yet): keep the raster pixel.
        textureStore(g_surf, q, vec4<u32>(bitcast<u32>(f32(-1.0)), 0u, 0u, 0u));
        return;
    }
    let s = surface(h, rt.eye.xyz, d, rt.atlas.z);
    let n = oct_encode(s.n);
    var light = s.light | select(0u, UNDER_WATER, water > 0.0 || pack.misc.x >= 0.5);
    let ray = pixel_ray(px);
    let z = h.t / length(ray);
    // The bolt's shadow, for the composite: at the place and with the normal it rebuilds.
    if (bolt_hidden(rt.eye.xyz + ray * z, oct_decode(n), light)) {
        light |= BOLT_HIDDEN;
    }
    var mean = 1.0;
    if (day() > 0.0) {
        mean = average_shade(s);
    }
    textureStore(g_surf, q, vec4<u32>(bitcast<u32>(z), n, 0u, 0u));
    textureStore(g_matter, q, vec4<u32>(light, pack4x8unorm(vec4<f32>(s.albedo, mean)), 0u, 0u));
    if (has_pbr()) {
        textureStore(g_mat, q, vec4<u32>(material_texel(s), 0u, 0u));
    }
}

// Daylight in rooms, for one pixel of every `rt.day.w` x `rt.day.w`, another one each frame. A pass
// of its own: inside `cs_trace` its rays made that pass slower for every pixel (0.7 to 1.3 ms at
// 1080p), at night and outdoors too.
@compute @workgroup_size(8, 8)
fn cs_rooms(@builtin(global_invocation_id) at: vec3<u32>) {
    let id = part.origin + at.xy;
    let lsize = vec2<i32>(rt.size.zw);
    let to = vec2<i32>(id);
    let step = i32(rt.day.w);
    if (any(to * step >= lsize)) {
        return;
    }
    let turn = vec2<i32>(i32((part.draw ^ (part.draw >> 1u)) & 1u), i32(part.draw & 1u));
    let p = min(to * step + turn * (step - 1), lsize - vec2<i32>(1));
    let q = min(p * i32(rt.pt.z), vec2<i32>(rt.size.xy) - vec2<i32>(1));
    let g = textureLoad(t_surf, q, 0);
    let z = bitcast<f32>(g.x);
    var found = vec3<f32>(0.0);
    if (z > 0.0 && room_share(textureLoad(t_matter, q, 0).x) > 0.0) {
        let n = oct_decode(g.y);
        let pos = rt.eye.xyz + pixel_ray(vec2<f32>(q) + vec2<f32>(0.5)) * z;
        // From frame to frame the rays step evenly over all directions (by the plastic number's
        // powers), from a start of their own: a window is met at regular times instead of by luck,
        // and the light it gives settles twice as steady.
        let start = pcg(id.x * 1973u + id.y * 9277u + 7919u);
        var seed = pcg(start + part.draw * 26699u);
        let u = f32((start + part.draw * 3242174889u) >> 8u) / 16777216.0;
        let v = f32((pcg(start) + part.draw * 2447445414u) >> 8u) / 16777216.0;
        found = window_light(pos + n * 0.02, n, cosine_at(n, u, v), &seed);
        // With path tracing it is bounced light, like the rest of it.
        found *= select(1.0, rt.pt.y, rt.misc.w > 0.5);
    }
    textureStore(r_rooms, to, vec4<f32>(found, 1.0));
}

@compute @workgroup_size(8, 8)
fn cs_trace(@builtin(global_invocation_id) at: vec3<u32>) {
    let id = part.origin + at.xy;
    let lsize = vec2<u32>(rt.size.zw);
    if (id.x >= lsize.x || id.y >= lsize.y) {
        return;
    }
    let p = vec2<i32>(id.xy);
    let q = min(p * i32(rt.pt.z), vec2<i32>(rt.size.xy) - vec2<i32>(1));
    var seed = pcg(u32(q.x) * 1973u + u32(q.y) * 9277u + part.draw * 26699u);
    let g = vec4<u32>(textureLoad(t_surf, q, 0).xy, textureLoad(t_matter, q, 0).xy);
    let ray = pixel_ray(vec2<f32>(q) + vec2<f32>(0.5));
    let d = normalize(ray);
    // How far away the surface is: -1 where the scene does not hold it, 0 on the sky.
    let t = bitcast<f32>(g.x) * length(ray);
    var diffuse = vec3<f32>(0.0);
    var specular = vec4<f32>(0.0);
    if (t > 0.0) {
        let n = oct_decode(g.y);
        let pos = rt.eye.xyz + d * t;
        // Several paths per pixel on the higher presets: less grain, quicker to settle. Written
        // out, not looped: each test is a constant the driver drops (a loop, even of one, costs).
        // The diffuse lighting uses the block's own normal (the denoiser blurs it); the
        // composite puts the pack's detail normal on afterwards.
        diffuse = shade_diffuse(pos, n, g.z, &seed);
        if (PATHS >= 2u) {
            diffuse += shade_diffuse(pos, n, g.z, &seed);
        }
        if (PATHS >= 3u) {
            diffuse += shade_diffuse(pos, n, g.z, &seed);
        }
        if (PATHS >= 4u) {
            diffuse += shade_diffuse(pos, n, g.z, &seed);
        }
        diffuse /= f32(PATHS);
        let room = room_share(g.z);
        if (room > 0.0) {
            diffuse += textureLoad(t_rooms, p / i32(rt.day.w), 0).rgb * room;
        }
        var m = no_material(n);
        if (has_pbr()) {
            m = read_material(textureLoad(t_mat, q, 0).xy);
        }
        specular = shade_specular(pos, n, d, g.z, unpack4x8unorm(g.w).rgb, m, &seed);
    }
    textureStore(t_diffuse, p, vec4<f32>(diffuse, 1.0));
    textureStore(t_specular, p, specular);

    // Water (drawn whole by the water pass), glass and ice (their reflections), with the eye out
    // of the water. `t` is below 0 where the scene did not hold the pixel and 0 on the sky.
    var water = vec4<f32>(0.0);
    var water_t = vec4<f32>(0.0);
    if (pack.misc.x < 0.5) {
        // Up to just before the surface: a pane's own frame would be found or not by chance.
        let tmax = select(4096.0, t * 0.9999 - 0.001, t > 0.0);
        var h = trace_clear(rt.eye.xyz, d, tmax);
        var o = rt.eye.xyz;
        var base = 0.0;
        if (h.hit && is_glass(v_light(tri(h.inst, h.prim).x))) {
            // Water behind glass (a glass floor over a pool) is still drawn as water.
            let past = h.t + 0.01;
            let hw = trace_water(rt.eye.xyz + d * past, d, tmax - past);
            if (hw.hit) {
                h = hw;
                o = rt.eye.xyz + d * past;
                base = past;
            }
        }
        if (h.hit) {
            let s = surface(h, o, d, rt.atlas.z);
            let wt = base + h.t;
            if (material_of(s.light) == MAT_WATER) {
                let shade = water_shade(s, d, wt, t, g, &seed);
                water = shade.refl;
                water_t = vec4<f32>(-wt, shade.under);
            } else if (rt.refl.y > 0.5) {
                // Glass 8% (a pane has two faces, a glass block a front and a back); ice 4%.
                let ndv = max(dot(s.n, -d), 0.001);
                let f0 = select(0.04, 0.08, is_glass(s.light));
                let fres = f0 + (1.0 - f0) * pow(1.0 - ndv, 5.0);
                let r = reflect(d, s.n);
                let rad = trace_radiance(s.pos + s.n * 0.03, r, 0.004, &seed);
                water = vec4<f32>(rad * fres, fres);
                water_t = vec4<f32>(wt, 0.0, 0.0, 0.0);
            }
        }
    }
    textureStore(t_water, p, water);
    textureStore(t_water_t, p, water_t);
}

fn clamp_luma(c: vec3<f32>, limit: f32) -> vec3<f32> {
    let l = pk_luma(c);
    return select(c, c * (limit / l), l > limit);
}

// The average of `len` samples: `old`, of all but one, and `raw`. The history holds half floats, and
// a step of a long average is smaller than their last bit: it goes up or down at random (`r`), by how
// near either is, so that the average still arrives.
fn average(old: vec3<f32>, raw: vec3<f32>, len: f32, r: u32) -> vec3<f32> {
    let v = mix(old, raw, 1.0 / len);
    let below = (vec3<u32>(r) >> vec3<u32>(0u, 9u, 18u)) & vec3<u32>(8191u);
    let rounded = bitcast<vec3<f32>>((bitcast<vec3<u32>>(v) + below) & vec3<u32>(0xffffe000u));
    return select(v, rounded, len > 48.0);
}

// One sample of a pixel's light, without the brightest flashes.
struct LightSample {
    diffuse: vec3<f32>,
    specular: vec3<f32>,
    rough: f32,
};

fn light_sample(p: vec2<i32>) -> LightSample {
    let diffuse = clamp_luma(textureLoad(h_diffuse, p, 0).rgb, 48.0);
    // Rough reflections (metal, damp stone) are noisy and blurry: a tighter firefly clamp and a
    // longer history. Sharp ones (puddles, polished blocks) keep a short history: reprojecting by
    // the surface smears a mirror image.
    let spec = textureLoad(h_specular, p, 0);
    let rough = clamp(spec.a * 5.0, 0.0, 1.0);
    return LightSample(diffuse, clamp_luma(spec.rgb, mix(24.0, 3.0, rough)), rough);
}

// What a pixel's light averages to so far, and over how many samples (`a`).
struct Gathered {
    diffuse: vec4<f32>,
    specular: vec4<f32>,
};

// `old` with one more sample in it: the average of the last few frames, or of all there are of a
// picture that stands still.
fn gather(old: Gathered, now: LightSample, p: vec2<i32>) -> Gathered {
    let frames = vec2<f32>(select(24.0, 48.0, rt.misc.w > 0.5), mix(4.0, 16.0, now.rough));
    let usual = max(frames * rt.history.y, vec2<f32>(1.0)) * rt.history.w;
    let len = min(vec2<f32>(old.diffuse.a, old.specular.a) + 1.0, max(usual, vec2<f32>(rt.history.x)));
    let r = pcg(u32(p.x) * 1973u + u32(p.y) * 9277u + part.draw * 26699u);
    return Gathered(
        vec4<f32>(average(old.diffuse.rgb, now.diffuse, len.x, r), len.x),
        vec4<f32>(average(old.specular.rgb, now.specular, len.y, pcg(r)), len.y),
    );
}

// Whether the history's G-buffer has the surface with the normal `n` (`normal` packed) at `q`,
// `depth` deep in its view, or up to `slack` off that.
fn was_there(q: vec2<i32>, normal: u32, n: vec3<f32>, depth: f32, slack: f32) -> bool {
    let g = textureLoad(h_surf_prev, q, 0);
    let z = bitcast<f32>(g.x);
    return z > 0.0 && abs(z - depth) <= slack && (g.y == normal || dot(n, oct_decode(g.y)) >= 0.9);
}

// How far the eye may move in a frame, as a share of the distance to a surface, for the reflections there
// to go on: more than anybody runs, less than from the player's eyes to a camera behind them.
const REFLECTION_JUMP: f32 = 0.2;

// The nearest values that 16 bit floats hold. Textures of these may cut off what does not fit
// instead of rounding it, and the light of a still picture goes through them in every frame: it
// would end up about a hundredth too dark.
fn nearest_half(v: vec4<f32>) -> vec4<f32> {
    return bitcast<vec4<f32>>((bitcast<vec4<u32>>(v) + vec4<u32>(0x1000u)) & vec4<u32>(0xffffe000u));
}

@compute @workgroup_size(8, 8)
fn cs_temporal(@builtin(global_invocation_id) id: vec3<u32>) {
    let lsize = vec2<i32>(rt.size.zw);
    if (i32(id.x) >= lsize.x || i32(id.y) >= lsize.y) {
        return;
    }
    let p = vec2<i32>(id.xy);
    let scale = i32(rt.pt.z);
    let size = vec2<i32>(rt.size.xy);
    let q = min(p * scale, size - vec2<i32>(1));
    let now = light_sample(p);
    var out = Gathered(vec4<f32>(now.diffuse, 1.0), vec4<f32>(now.specular, 1.0));
    let g = textureLoad(h_surf, q, 0);
    let z = bitcast<f32>(g.x);
    if (z > 0.0 && rt.eye_delta.w > 0.5 && rt.misc.z > 0.5) {
        let n = oct_decode(g.y);
        let pc = pixel_ray(vec2<f32>(q) + vec2<f32>(0.5)) * z;
        let pp = pc + rt.eye_delta.xyz;
        // `clip.w`: how deep in the previous view.
        let clip = rt.prev_vp * vec4<f32>(pp, 1.0);
        if (clip.w > 1e-4) {
            let ndc = clip.xy / clip.w;
            let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
            if (all(uv >= vec2<f32>(0.0)) && all(uv <= vec2<f32>(1.0))) {
                // 4% of the distance and a tenth of a block, measured in view depth.
                let slack = clip.w * (0.04 + 0.1 / length(pp));
                var f = lighting_at(uv * rt.size.xy);
                // The camera stands still: this pixel's own light, unless the anti-aliasing's
                // jitter has put another surface here. Halfway between pixels the light would
                // blur a little more in every frame.
                if (rt.history.z > 0.5 && was_there(q, g.y, n, clip.w, slack)) {
                    f = vec2<f32>(p);
                }
                let b = vec2<i32>(floor(f));
                let fr = fract(f);
                var acc_d = vec4<f32>(0.0);
                var acc_s = vec4<f32>(0.0);
                var ws = 0.0;
                for (var j = 0; j < 4; j++) {
                    let o = vec2<i32>(j & 1, j >> 1u);
                    let tp = b + o;
                    if (any(tp < vec2<i32>(0)) || any(tp >= lsize)) {
                        continue;
                    }
                    let at = min(tp * scale, size - vec2<i32>(1));
                    if (!was_there(at, g.y, n, clip.w, slack)) {
                        continue;
                    }
                    let fo = vec2<f32>(o);
                    let bw = mix(1.0 - fr.x, fr.x, fo.x) * mix(1.0 - fr.y, fr.y, fo.y);
                    acc_d += textureLoad(h_diffuse_prev, tp, 0) * bw;
                    acc_s += textureLoad(h_specular_prev, tp, 0) * bw;
                    ws += bw;
                }
                if (ws > 0.05) {
                    var old = Gathered(acc_d / ws, acc_s / ws);
                    // A reflection moves with the eye: where the camera jumped, it starts over.
                    if (length(rt.eye_delta.xyz) > REFLECTION_JUMP * length(pc)) {
                        old.specular.a = 0.0;
                    }
                    out = gather(old, now, p);
                }
            }
        }
    }
    textureStore(h_diffuse_out, p, nearest_half(out.diffuse));
    textureStore(h_specular_out, p, nearest_half(out.specular));
}

// Another sample of the frame that `cs_temporal` began: every pixel goes on with its own light, which
// the previous textures hold now.
@compute @workgroup_size(8, 8)
fn cs_accumulate(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id.xy >= vec2<u32>(rt.size.zw))) {
        return;
    }
    let p = vec2<i32>(id.xy);
    let old = Gathered(textureLoad(h_diffuse_prev, p, 0), textureLoad(h_specular_prev, p, 0));
    let now = gather(old, light_sample(p), p);
    textureStore(h_diffuse_out, p, nearest_half(now.diffuse));
    textureStore(h_specular_out, p, nearest_half(now.specular));
}

// What the taps around a pixel are held against.
struct BlurCentre {
    normal: u32,
    n: vec3<f32>,
    // How far the pixel's ray gets along the normal per block of view depth, and what that changes
    // by from one tap to the next, across and down.
    along: vec3<f32>,
    // How far along the normal the pixel's surface lies, and how fast the weight falls off it.
    plane: f32,
    falloff: f32,
};

struct BlurSum {
    rgb: vec3<f32>,
    w: f32,
};

// One tap of the blur, `o` taps from the pixel `p`, weighted by how alike its surface is: the same
// facing, and close to the plane through the pixel's surface.
fn blur_tap(sum: ptr<function, BlurSum>, c: BlurCentre, p: vec2<i32>, o: vec2<i32>, kernel: f32) {
    let tp = p + o * i32(a_step.step.x);
    if (any(vec2<u32>(tp) >= vec2<u32>(rt.size.zw))) {
        return;
    }
    let g = textureLoad(a_surf, tp * i32(rt.pt.z), 0);
    let z = bitcast<f32>(g.x);
    if (z <= 0.0) {
        return;
    }
    var w = kernel;
    if (g.y != c.normal) {
        // The cosine to the 32nd power.
        let c1 = max(dot(c.n, oct_decode(g.y)), 0.0);
        let c2 = c1 * c1;
        let c4 = c2 * c2;
        let c8 = c4 * c4;
        let c16 = c8 * c8;
        w *= c16 * c16;
    }
    let plane = (c.along.x + c.along.y * f32(o.x) + c.along.z * f32(o.y)) * z;
    w *= exp2(-abs(plane - c.plane) * c.falloff);
    (*sum).rgb += textureLoad(a_src, tp, 0).rgb * w;
    (*sum).w += w;
}

// Five taps of a row, the middle row without its middle.
fn blur_row(sum: ptr<function, BlurSum>, c: BlurCentre, p: vec2<i32>, y: i32, kernel: f32) {
    blur_tap(sum, c, p, vec2<i32>(-2, y), kernel * 0.1667);
    blur_tap(sum, c, p, vec2<i32>(-1, y), kernel * 0.6667);
    if (y != 0) {
        blur_tap(sum, c, p, vec2<i32>(0, y), kernel);
    }
    blur_tap(sum, c, p, vec2<i32>(1, y), kernel * 0.6667);
    blur_tap(sum, c, p, vec2<i32>(2, y), kernel * 0.1667);
}

@compute @workgroup_size(8, 8)
fn cs_atrous(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id.xy >= vec2<u32>(rt.size.zw))) {
        return;
    }
    let p = vec2<i32>(id.xy);
    let c = textureLoad(a_src, p, 0);
    // The lighting's first texel is the frame's first, so every texel's pixel is in the frame.
    let scale = i32(rt.pt.z);
    let g = textureLoad(a_surf, p * scale, 0);
    let z = bitcast<f32>(g.x);
    if (z <= 0.0 || rt.misc.z < 0.5) {
        textureStore(a_dst, p, c);
        return;
    }
    let n = oct_decode(g.y);
    let ray = pixel_ray(vec2<f32>(p * scale) + vec2<f32>(0.5));
    let apart = a_step.step.x * rt.pt.z;
    let along = vec3<f32>(dot(ray, n), dot(rt.ray_x.xyz, n) * apart, dot(rt.ray_y.xyz, n) * apart);
    // exp(-x) = exp2(-x * 1.442695).
    let falloff = 1.442695 / (0.04 + 0.004 * z * length(ray) * a_step.step.x);
    let centre = BlurCentre(g.y, n, along, along.x * z, falloff);
    var sum = BlurSum(vec3<f32>(0.0), 0.0);
    // The longer the history, the less the blur.
    var k = clamp(4.0 / max(c.a, 1.0), 0.12, 1.0);
    if (k <= 0.25) {
        // A pixel that has seen 16 frames needs little of it, and the eight texels around it do as
        // well as 24: with this weight the three passes leave no more noise, and they reach less far,
        // so the lighting stays closer to what it should be.
        k *= 0.8 + 0.7 * k;
        blur_tap(&sum, centre, p, vec2<i32>(-1, -1), 1.0);
        blur_tap(&sum, centre, p, vec2<i32>(0, -1), 1.0);
        blur_tap(&sum, centre, p, vec2<i32>(1, -1), 1.0);
        blur_tap(&sum, centre, p, vec2<i32>(-1, 0), 1.0);
        blur_tap(&sum, centre, p, vec2<i32>(1, 0), 1.0);
        blur_tap(&sum, centre, p, vec2<i32>(-1, 1), 1.0);
        blur_tap(&sum, centre, p, vec2<i32>(0, 1), 1.0);
        blur_tap(&sum, centre, p, vec2<i32>(1, 1), 1.0);
    } else {
        blur_row(&sum, centre, p, -2, 0.1667);
        blur_row(&sum, centre, p, -1, 0.6667);
        blur_row(&sum, centre, p, 0, 1.0);
        blur_row(&sum, centre, p, 1, 0.6667);
        blur_row(&sum, centre, p, 2, 0.1667);
    }
    textureStore(a_dst, p, vec4<f32>((c.rgb + sum.rgb * k) / (1.0 + sum.w * k), c.a));
}

// ---------------------------------------------------------------- composites

struct VsOut {
    @builtin(position) pos: vec4<f32>,
};

@vertex
fn vs_full(@builtin(vertex_index) index: u32) -> VsOut {
    var corners = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0, 1.0),
        vec2<f32>(3.0, 1.0),
    );
    var out: VsOut;
    out.pos = vec4<f32>(corners[index], 0.0, 1.0);
    return out;
}

fn exposure() -> f32 {
    return rt.misc.y * mix(1.0, 1.45, night() * (1.0 - nether()));
}

// Identity below the knee, then a smooth roll-off toward 1: lights and glow stay coloured. By day
// it starts earlier, stops short of white (the final contrast adds the rest) and keeps half of the
// hue, so sunlit snow, sand and white walls still show their texture and colour.
fn shoulder(x: vec3<f32>) -> vec3<f32> {
    let knee = mix(0.72, 0.4, day());
    let w = mix(1.0, 0.93, day()) - knee;
    let over = max(x - vec3<f32>(knee), vec3<f32>(0.0));
    let rolled = select(x, vec3<f32>(knee) + w * (vec3<f32>(1.0) - exp(-over / w)), x > vec3<f32>(knee));
    let top = max(x.r, max(x.g, x.b));
    if (day() <= 0.0 || top <= knee) {
        return rolled;
    }
    let scaled = x * ((knee + w * (1.0 - exp(-(top - knee) / w))) / top);
    return mix(rolled, scaled, 0.5 * day());
}

// The roll-off of a lit surface. By day it goes by how bright the block's texture is on average
// (`mean`, display-encoded) instead of texel by texel, so full sunlight does not flatten the texture.
fn shoulder_of(x: vec3<f32>, albedo: vec3<f32>, mean: f32) -> vec3<f32> {
    let k = mix(1.0, clamp(pk_to_linear(vec3<f32>(mean)).r / max(pk_luma(albedo), 1e-3), 0.5, 2.0), day());
    return shoulder(x * k) / k;
}

// Air between the eye and a point `dist` blocks along `d`, by day: far things lose a little
// contrast to the sky behind them, warm toward a low sun, thicker in rain. rgb: the air's colour,
// a: how much of it. `sky`: the point's own sky light (caves and rooms have none).
fn haze(d: vec3<f32>, dist: f32, sky: f32) -> vec4<f32> {
    let k = day() * sky * sky * (1.0 - nether());
    if (k <= 0.0) {
        return vec4<f32>(0.0);
    }
    let rain = pack.sky_color.w;
    let density = mix(0.0005, 0.003, rain);
    let a = (1.0 - exp(-max(dist - mix(24.0, 12.0, rain), 0.0) * density)) * k;
    let flat_d = normalize(vec3<f32>(d.x, max(d.y, 0.02), d.z));
    var c = mix(pk_to_linear(pack.fog_color.rgb), pk_to_linear(pack.sky_color.rgb), 0.25);
    let toward = pow(max(dot(flat_d, pack.sun_disc.xyz), 0.0), 6.0) * (1.0 - rain);
    c = mix(c, vec3<f32>(1.0, 0.66, 0.36), toward * 0.6 * pack.ambient_color.w);
    return vec4<f32>(c, min(a * (1.0 + toward), 0.6));
}

// Leaves and plants glow when the sun stands behind them: how much brighter the lighting `e` gets
// looking along `d` (the sunlit part of it only).
fn leaf_glow(e: vec3<f32>, d: vec3<f32>, light: u32) -> f32 {
    let k = day() * pack.light_dir.w * pack.sun_screen.w;
    if (k <= 0.0 || !is_foliage(light)) {
        return 1.0;
    }
    let toward = pow(max(dot(d, pack.light_dir.xyz), 0.0), 3.0);
    let sunlit = clamp(pk_luma(e) / max(pk_luma(direct_color()) * 0.6, 1e-3) - 0.35, 0.0, 1.0);
    return 1.0 + 1.1 * toward * sunlit * k;
}

struct Lighting {
    diffuse: vec3<f32>,
    specular: vec3<f32>,
};

// How alike the surface at a full-resolution pixel `q` is to one with the normal `n` (`normal`
// packed), `t` blocks away: 1 alike, 0 for the sky and for what the scene does not hold.
fn likeness(q: vec2<i32>, normal: u32, n: vec3<f32>, t: f32) -> f32 {
    let g = textureLoad(c_surf, q, 0);
    let z = bitcast<f32>(g.x);
    if (z <= 0.0) {
        return 0.0;
    }
    var w = exp(-abs(z * length(pixel_ray(vec2<f32>(q) + vec2<f32>(0.5))) - t) / (0.02 * t + 0.05));
    if (g.y != normal) {
        w *= pow(max(dot(n, oct_decode(g.y)), 0.0), 16.0);
    }
    return w;
}

// The lighting at a full-resolution pixel: the texel itself at full resolution, else the four
// nearest lighting texels weighted by how alike their surfaces are.
fn upsample(q: vec2<i32>, normal: u32, n: vec3<f32>, t: f32) -> Lighting {
    let scale = i32(rt.pt.z);
    if (scale <= 1) {
        return Lighting(textureLoad(c_diffuse, q, 0).rgb, textureLoad(c_specular, q, 0).rgb);
    }
    let lsize = vec2<i32>(rt.size.zw);
    let size = vec2<i32>(rt.size.xy);
    let f = lighting_at(vec2<f32>(q) + vec2<f32>(0.5));
    let b = vec2<i32>(floor(f));
    let fr = fract(f);
    var lit = Lighting(vec3<f32>(0.0), vec3<f32>(0.0));
    var ws = 0.0;
    for (var j = 0; j < 4; j++) {
        let o = vec2<i32>(j & 1, j >> 1u);
        let tp = clamp(b + o, vec2<i32>(0), lsize - vec2<i32>(1));
        let fo = vec2<f32>(o);
        let bw = mix(1.0 - fr.x, fr.x, fo.x) * mix(1.0 - fr.y, fr.y, fo.y);
        let w = bw * (1e-3 + likeness(min(tp * scale, size - vec2<i32>(1)), normal, n, t));
        lit.diffuse += textureLoad(c_diffuse, tp, 0).rgb * w;
        lit.specular += textureLoad(c_specular, tp, 0).rgb * w;
        ws += w;
    }
    ws = max(ws, 1e-6);
    return Lighting(lit.diffuse / ws, lit.specular / ws);
}

// Rough reflections at a full-resolution pixel: 3x3 lighting texels two apart, weighted by how
// alike their surfaces are (one sample a pixel stays grainy on metal and damp stone).
fn spec_filtered(q: vec2<i32>, normal: u32, n: vec3<f32>, t: f32) -> vec3<f32> {
    let scale = i32(rt.pt.z);
    let lsize = vec2<i32>(rt.size.zw);
    let size = vec2<i32>(rt.size.xy);
    let p = min(q / scale, lsize - vec2<i32>(1));
    var sum = vec3<f32>(0.0);
    var ws = 0.0;
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            let tp = clamp(p + vec2<i32>(dx, dy) * 2, vec2<i32>(0), lsize - vec2<i32>(1));
            let alike = likeness(min(tp * scale, size - vec2<i32>(1)), normal, n, t);
            if (alike <= 0.0) {
                continue;
            }
            let w = alike * select(0.6, 1.0, dx == 0 && dy == 0);
            sum += textureLoad(c_specular, tp, 0).rgb * w;
            ws += w;
        }
    }
    return sum / max(ws, 1e-6);
}

@fragment
fn fs_composite(in: VsOut) -> @location(0) vec4<f32> {
    let q = vec2<i32>(in.pos.xy);
    let scene = textureLoad(c_scene, q, 0);
    let surf = textureLoad(c_surf, q, 0).xy;
    if (bitcast<f32>(surf.x) <= 0.0) {
        return scene;
    }
    let g = vec4<u32>(surf, textureLoad(c_matter, q, 0).xy);
    let ray = pixel_ray(vec2<f32>(q) + vec2<f32>(0.5));
    let t = bitcast<f32>(g.x) * length(ray);
    let n = oct_decode(g.y);
    let light = g.z;
    let texel = unpack4x8unorm(g.w);
    let albedo_display = texel.rgb;
    let base = pk_to_linear(albedo_display);
    let d = normalize(ray);
    let pos = rt.eye.xyz + d * t;
    let wet = wetness(pos, n, light, albedo_display);
    var albedo = base * mix(1.0, 0.62 + 0.14 * day(), wet.x) * mix(1.0, 0.8, wet.y);
    let lit = upsample(q, g.y, n, t);
    var e = lit.diffuse;
    e = e * leaf_glow(e, d, light) + flash_light(pos, n, light);
    var m = no_material(n);
    if (has_pbr()) {
        m = read_material(textureLoad(c_mat, q, 0).xy);
    }
    let sp = spec_of(wet, light, albedo_display, m);
    var s = lit.specular;
    if (rt.misc.z > 0.5 && sp.amount > 0.001 && sp.rough > 0.1) {
        s = spec_filtered(q, g.y, n, t);
    }
    if (has_pbr()) {
        let detail = detail_light(e, pos, n, m, -d, sp, light);
        e = detail.e;
        if (m.has) {
            s += detail.spec;
        }
        if (is_metal(m)) {
            // A metal's colour is in its reflections. A rough one's are not traced: they are about
            // the light that falls on it, in its colour.
            albedo *= mix(1.0, 0.15, sp.amount);
        }
    }
    var c = albedo * e + s;
    if (material_of(light) == MAT_EMISSIVE) {
        c += emission(base, albedo_display, kind_of(light)) * mix(0.6, 1.0, lamp_share(light));
    }
    c = shoulder_of(c * exposure(), base, texel.a);
    let air = haze(d, t, sky01(light));
    c = mix(c, air.rgb, air.a);
    return vec4<f32>(pk_to_display(c), scene.a);
}

struct WaterTexels {
    w: vec4<f32>,
    extra: vec4<f32>,
    // Whether any lighting texel nearby was on such a surface.
    found: bool,
};

// The water pass's traced values at a full-resolution pixel, from the lighting texels on the same
// kind of surface (`dist` < 0 water, > 0 glass and ice) about as far away: at half resolution the
// four nearest, weighted bilinearly, so reflections and the light in the water come out smooth
// instead of in 2x2 blocks. A pixel with none of those (a sliver of water between the lighting
// texels) takes the closest match in the 4x4 around it.
fn water_texels(q: vec2<i32>, dist: f32) -> WaterTexels {
    let scale = i32(rt.pt.z);
    let lsize = vec2<i32>(rt.size.zw);
    let tol = 0.06 * abs(dist) + 0.3;
    let f = lighting_at(vec2<f32>(q) + vec2<f32>(0.5));
    let b = vec2<i32>(floor(f));
    if (scale <= 1) {
        let e = textureLoad(w_water_t, q, 0);
        if (e.x * dist > 0.0 && abs(abs(e.x) - abs(dist)) <= tol) {
            return WaterTexels(textureLoad(w_water, q, 0), e, true);
        }
    } else {
        let fr = fract(f);
        var sum_w = vec4<f32>(0.0);
        var sum_e = vec4<f32>(0.0);
        var ws = 0.0;
        for (var j = 0; j < 4; j++) {
            let o = vec2<i32>(j & 1, j >> 1u);
            let tp = clamp(b + o, vec2<i32>(0), lsize - vec2<i32>(1));
            let e = textureLoad(w_water_t, tp, 0);
            if (e.x * dist <= 0.0 || abs(abs(e.x) - abs(dist)) > tol) {
                continue;
            }
            let fo = vec2<f32>(o);
            let bw = mix(1.0 - fr.x, fr.x, fo.x) * mix(1.0 - fr.y, fr.y, fo.y) + 1e-4;
            sum_w += textureLoad(w_water, tp, 0) * bw;
            sum_e += e * bw;
            ws += bw;
        }
        if (ws > 0.0) {
            return WaterTexels(sum_w / ws, sum_e / ws, true);
        }
    }
    var best = -1.0;
    var bw = vec4<f32>(0.0);
    var be = vec4<f32>(0.0);
    for (var j = 0; j < 16; j++) {
        let tp = clamp(b + vec2<i32>(j & 3, j >> 2u) - vec2<i32>(1), vec2<i32>(0), lsize - vec2<i32>(1));
        let e = textureLoad(w_water_t, tp, 0);
        let off = abs(abs(e.x) - abs(dist));
        if (e.x * dist > 0.0 && (best < 0.0 || off < best)) {
            best = off;
            be = e;
            bw = textureLoad(w_water, tp, 0);
        }
    }
    return WaterTexels(bw, be, best >= 0.0);
}

// Over a copy of the frame (the translucent terrain left the water out): the whole water, and the
// reflections on glass and ice. Pixels with neither are discarded.
@fragment
fn fs_water(in: VsOut) -> @location(0) vec4<f32> {
    let q = vec2<i32>(in.pos.xy);
    let px = vec2<f32>(q) + vec2<f32>(0.5);
    // What the depth buffer holds: the bottom, or an entity in front of or in the water.
    let depth = textureLoad(w_depth, q, 0);
    var behind = 4096.0;
    if (depth < 1.0) {
        behind = length(pixel_pos(px, depth));
    }
    let scene = textureLoad(w_scene, q, 0);
    let ex = exposure();
    // The water this pixel sees, exactly (the lighting may run at half resolution).
    let wt = textureLoad(w_dist, q, 0).x;
    if (wt <= 0.0) {
        // Glass and ice: their reflection over what is behind them.
        let lsize = vec2<i32>(rt.size.zw);
        let near = textureLoad(w_water_t, min(q / i32(rt.pt.z), lsize - vec2<i32>(1)), 0).x;
        if (near <= 0.0 || behind < near * 0.995 - 0.15) {
            discard;
        }
        let tx = water_texels(q, near);
        let fres = clamp(tx.w.a, 0.0, 1.0);
        let c = pk_to_linear(scene.rgb) * (1.0 - fres) + shoulder(tx.w.rgb * ex);
        return vec4<f32>(min(pk_to_display(c), vec3<f32>(1.0)), scene.a);
    }
    // Entities and particles drawn in front of the water keep their pixels.
    if (behind < wt * 0.995 - 0.15) {
        discard;
    }
    let d = pixel_dir(px);
    let surf = rt.eye.xyz + d * wt;
    let n = water_normal(surf, wt);
    let tx = water_texels(q, -wt);
    var w = tx.w;
    var under = tx.extra.yzw;
    if (!tx.found) {
        // No lighting texel nearby saw this water: the sky's reflection alone.
        let fr = 0.02 + 0.98 * pow(1.0 - max(dot(n, -d), 0.0), 5.0);
        w = vec4<f32>(sky_reflected(surf, reflect(d, n)) * fr, fr);
        under = vec3<f32>(0.0);
    }
    let fres = clamp(w.a, 0.0, 1.0);
    // What lies below, bent by the ripples: the angle the ripple turns the ray by, carried to the
    // bottom (a few blocks at most) and onto the screen as a pixel offset. Only a pixel that shows
    // water too gives what lies below (never the shore or a block in front).
    let thick0 = max(behind - wt, 0.0);
    let reach = min(thick0, 3.0) / (wt + min(thick0, 3.0));
    let bend = (n - vec3<f32>(0.0, 1.0, 0.0)) * 0.75 * reach;
    let step_x = pixel_dir(px + vec2<f32>(1.0, 0.0)) - d;
    let step_y = pixel_dir(px + vec2<f32>(0.0, 1.0)) - d;
    let off = clamp(
        vec2<f32>(dot(bend, step_x) / max(dot(step_x, step_x), 1e-12), dot(bend, step_y) / max(dot(step_y, step_y), 1e-12)),
        vec2<f32>(-48.0),
        vec2<f32>(48.0),
    );
    var below_q = q;
    var thick = thick0;
    let cand = vec2<i32>(px + off);
    if (any(cand != q) && all(cand >= vec2<i32>(0)) && all(cand < vec2<i32>(rt.size.xy))) {
        let cw = textureLoad(w_dist, cand, 0).x;
        if (cw > 0.0) {
            let cd = textureLoad(w_depth, cand, 0);
            var cb = 4096.0;
            if (cd < 1.0) {
                cb = length(pixel_pos(vec2<f32>(cand) + vec2<f32>(0.5), cd));
            }
            if (cb > cw + 0.05) {
                below_q = cand;
                thick = cb - cw;
            }
        }
    }
    let below = pk_to_linear(textureLoad(w_scene, below_q, 0).rgb);
    let tr = exp(-water_absorption() * min(thick, 4096.0));
    let c = below * tr * (1.0 - fres) + shoulder((w.rgb + under * (1.0 - fres)) * ex);
    let out = mix(min(pk_to_display(c), vec3<f32>(1.0)), pack.fog_color.rgb, fog_amount(wt, d));
    return vec4<f32>(out, scene.a);
}