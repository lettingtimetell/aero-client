// Realistic rain and snow for the Classic, Dreamy and Ray Traced shader packs.
//
// Prepended at build time: `post/view_geometry_common.wgsl` (the camera uniform at @group(0), the
// full-screen `vs`, `vg_linear_depth`, `vg_view_position`) and `shaderpack/common.wgsl`
// (`PackFrame` and the colour helpers).
//
// Five entry points share one bind group:
//   * `fs_surface` (full screen, before entities): wet darkening, gloss and puddles, and snow
//     cover, on terrain open to the sky;
//   * `fs_haze` (full screen, after the fog): the rain haze and the lightning flash;
//   * `vs_rain`/`fs_rain`: motion-blurred streaks, one instance per drop;
//   * `vs_snow`/`fs_snow`: soft flakes;
//   * `vs_splash`/`fs_splash`: splashes on the ground and rings on water.
// No vertex buffers. A particle's home is a hash of its instance index inside a box that repeats
// through the world (32 blocks, a divisor of the 1024-block wrap of `PackFrame.eye`), so drops stay
// put in the world as the eye moves and never run out; the box is wrapped around the eye, and a
// particle fades out toward the box's faces, far from the eye.
//
// The column map (`wx_map`) says, for each column around the eye, where precipitation stops
// (roofs, trees, water), whether it rains or snows there and how lit the air above it is. Nothing
// is drawn below its column's top, so it never rains indoors.
//
// Every pass writes premultiplied colour, blended with (One, OneMinusSrcAlpha) on colour only:
// `rgb` is added, `a` darkens what is there.

struct WeatherParams {
    // x: rain 0..1, y: snow 0..1, z: thunder 0..1, w: lightning flash 0..1.
    amount: vec4<f32>,
    // x: wetness 0..1, y: snow cover 0..1, z: puddles 0..1, w: haze strength 0..1.
    surface: vec4<f32>,
    // xz: wind (blocks per second), y: rain speed (blocks per second), w: snow speed.
    wind: vec4<f32>,
    // How far each of the four rain speed classes has fallen (blocks, modulo the box).
    rain_fall: vec4<f32>,
    // How far each of the four snow speed classes has fallen (blocks, modulo the box).
    snow_fall: vec4<f32>,
    // xy: the rain's wind drift (x, z; blocks modulo the box), zw: the snow's.
    drift: vec4<f32>,
    // The snow's flutter phase per speed band (radians).
    flutter: vec4<f32>,
    // x: splash clock (cycles, modulo 1024), y: seconds modulo 1024, z: 1 = no rings on water
    // (the pack's water has its own) and only faint ones on the ground, w: 1 = snow everywhere
    // (the Weather Changer's Snow).
    clock: vec4<f32>,
    // rgb: rain tint, a: rain opacity.
    rain_color: vec4<f32>,
    // rgb: snow tint, a: snow opacity.
    snow_color: vec4<f32>,
    // rgb: haze tint, a: haze reach (blocks to about 63% of the haze).
    haze: vec4<f32>,
    // x: streak width (pixels), y: streak length (blocks), z: flake radius (blocks),
    // w: flake softness 0..1.
    shape: vec4<f32>,
    // x: glow 0..1, y: wet darkening 0..1, z: gloss 0..1, w: splash size (blocks).
    look: vec4<f32>,
    // x: rain drops, y: snow flakes, z: splashes, w: unused.
    counts: vec4<u32>,
    // 64 slot tags, four per vec4: bits 0-5 chunk x, 6-11 chunk z (both modulo 64), bit 12 set.
    slots: array<vec4<u32>, 16>,
};

@group(1) @binding(0) var<uniform> pack: PackFrame;
@group(1) @binding(1) var<uniform> wx: WeatherParams;
@group(1) @binding(2) var<storage, read> wx_map: array<u32>;
@group(1) @binding(3) var wx_depth: texture_depth_2d;

// The box particles repeat in, in blocks.
const WX_BOX: f32 = 32.0;

const WX_HEIGHT_MASK: u32 = 511u;
const WX_KNOWN: u32 = 512u;
const WX_PRECIP: u32 = 1024u;
const WX_COLD: u32 = 2048u;
const WX_WATER_TOP: u32 = 1048576u;
const WX_DRY_TOP: u32 = 2097152u;

fn wx_hash(seed: u32) -> u32 {
    // PCG-style integer hash.
    var h = seed * 747796405u + 2891336453u;
    h = ((h >> ((h >> 28u) + 4u)) ^ h) * 277803737u;
    return (h >> 22u) ^ h;
}

fn wx_hash3(seed: u32) -> vec3<f32> {
    let a = wx_hash(seed);
    let b = wx_hash(a ^ 0x68E31DA4u);
    let c = wx_hash(b ^ 0xB5297A4Du);
    return vec3<f32>(vec3<u32>(a, b, c) >> vec3<u32>(8u)) / 16777216.0;
}

// The eye, absolute in y (`PackFrame.eye.w`) and wrapped in x and z.
fn wx_eye() -> vec3<f32> {
    return vec3<f32>(pack.eye.x, pack.eye.w, pack.eye.z);
}

// The column word at integer (x, z). Any coordinate congruent modulo 1024 gives the same word;
// 0 (not known) outside the map or in a chunk not loaded yet.
fn wx_column(x: i32, z: i32) -> u32 {
    let cx = x >> 4u;
    let cz = z >> 4u;
    let slot = u32(((cz & 7) << 3u) | (cx & 7));
    let want = u32(cx & 63) | (u32(cz & 63) << 6u) | 4096u;
    if (wx.slots[slot >> 2u][slot & 3u] != want) {
        return 0u;
    }
    return wx_map[(slot << 8u) | u32(((z & 15) << 4u) | (x & 15))];
}

// The column under a camera-relative position.
fn wx_column_at(rel: vec3<f32>) -> u32 {
    let p = wx_eye() + rel;
    return wx_column(i32(floor(p.x)), i32(floor(p.z)));
}

// Where precipitation stops in a column: the top of its highest blocking block.
fn wx_top(word: u32) -> f32 {
    return f32(word & WX_HEIGHT_MASK);
}

// What falls in a column: 0 nothing (or not known), 1 rain, 2 snow.
fn wx_kind(word: u32) -> u32 {
    if ((word & WX_KNOWN) == 0u) {
        return 0u;
    }
    if (wx.clock.w > 0.5) {
        return 2u;
    }
    if ((word & WX_PRECIP) == 0u) {
        return 0u;
    }
    return select(1u, 2u, (word & WX_COLD) != 0u);
}

// Vanilla's light table (`WorldProvider.generateLightBrightnessTable`, no ambient light).
fn wx_level(level: u32) -> f32 {
    let f = 1.0 - f32(level) / 15.0;
    return (1.0 - f) / (f * 3.0 + 1.0);
}

fn wx_sky_level(word: u32) -> f32 {
    return wx_level((word >> 12u) & 15u);
}

fn wx_block_level(word: u32) -> f32 {
    return wx_level((word >> 16u) & 15u);
}

// How the air above a column is lit (display): the daylight the sky gives it, and block light,
// warm. `day` follows vanilla's sun brightness (dimmer in rain, a fifth at night).
fn wx_air_light(word: u32) -> vec3<f32> {
    let sky = wx_sky_level(word) * pack.misc.z;
    let night = vec3<f32>(0.62, 0.7, 0.95);
    let sky_rgb = vec3<f32>(sky) * mix(night, vec3<f32>(1.0), pack.sun_color.w);
    let block_rgb = vec3<f32>(wx_block_level(word)) * vec3<f32>(1.0, 0.8, 0.56);
    return max(sky_rgb, block_rgb);
}

// The lightning flash on a column's air (only where the sky is open).
fn wx_flash(word: u32) -> vec3<f32> {
    return vec3<f32>(0.72, 0.76, 0.92) * (pack.time.w * wx_sky_level(word));
}

// A camera-relative position in the repeating box, in [-box/2, box/2) on every axis.
fn wx_wrap(p: vec3<f32>) -> vec3<f32> {
    return (fract((p - wx_eye()) / WX_BOX + 0.5) - 0.5) * WX_BOX;
}

// Fades a particle out toward the box's faces (far) and right at the eye (near).
fn wx_box_fade(rel: vec3<f32>) -> f32 {
    let edge = max(max(abs(rel.x), abs(rel.z)), abs(rel.y));
    let far = 1.0 - smoothstep(0.62 * WX_BOX * 0.5, WX_BOX * 0.5, edge);
    let near = smoothstep(0.45, 1.8, length(rel));
    return far * near;
}

// Vanilla's fog over a particle at `dist` blocks: 0 clear .. 1 fully fogged.
fn wx_fog(dist: f32) -> f32 {
    if (pack.fog_color.w > 0.5) {
        return 1.0 - clamp(exp(-pack.fog_params.z * dist), 0.0, 1.0);
    }
    let start = pack.fog_params.x;
    let end = pack.fog_params.y;
    if (end <= start) {
        return 1.0;
    }
    return 1.0 - clamp((end - dist) / (end - start), 0.0, 1.0);
}

// View space to camera-relative world space: the camera's view is a pure rotation.
fn wx_to_world(v: vec3<f32>) -> vec3<f32> {
    let r = transpose(mat3x3<f32>(camera.view[0].xyz, camera.view[1].xyz, camera.view[2].xyz));
    return r * v;
}

// Behind the scene at this pixel: the fragment is hidden.
fn wx_scene_depth(clip: vec4<f32>) -> f32 {
    return textureLoad(wx_depth, vec2<i32>(clip.xy), 0);
}

// The two triangles of a particle's quad.
fn wx_corner(vi: u32) -> vec2<f32> {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(1.0, -1.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(-1.0, 1.0),
    );
    return corners[vi];
}

// ---- rain ----------------------------------------------------------------------------------

struct StreakOut {
    @builtin(position) clip: vec4<f32>,
    // x: across the streak (-1..1), y: along it (0 the drop .. 1 the end of its trail).
    @location(0) uv: vec2<f32>,
    // rgb: display colour, a: opacity.
    @location(1) color: vec4<f32>,
};

fn wx_no_streak() -> StreakOut {
    var out: StreakOut;
    out.clip = vec4<f32>(0.0, 0.0, -2.0, 1.0);
    out.uv = vec2<f32>(0.0);
    out.color = vec4<f32>(0.0);
    return out;
}

@vertex
fn vs_rain(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> StreakOut {
    let h = wx_hash3(ii * 3u + 1u);
    let s = wx_hash3(ii * 3u + 2u);
    let band = ii & 3u;
    let speed = wx.wind.y * (0.82 + 0.12 * f32(band));
    let home = h * WX_BOX + vec3<f32>(wx.drift.x, -wx.rain_fall[band], wx.drift.y);
    let rel = wx_wrap(home);
    let word = wx_column_at(rel);
    if (wx_kind(word) != 1u || pack.eye.w + rel.y < wx_top(word)) {
        return wx_no_streak();
    }
    let fade = wx_box_fade(rel);
    if (fade <= 0.0) {
        return wx_no_streak();
    }
    // The streak is the drop's path over a moment: from where it is back along its velocity.
    let vel = vec3<f32>(wx.wind.x, -speed, wx.wind.z);
    let len = wx.shape.y * (0.7 + 0.6 * s.x) * speed / max(wx.wind.y, 0.001);
    let tail = rel - normalize(vel) * len;
    let ca = camera.view_proj * vec4<f32>(rel, 1.0);
    let cb = camera.view_proj * vec4<f32>(tail, 1.0);
    if (ca.w < 0.1 || cb.w < 0.1) {
        return wx_no_streak();
    }
    let half_screen = camera.screen.xy * 0.5;
    let pa = ca.xy / ca.w * half_screen;
    let pb = cb.xy / cb.w * half_screen;
    let seg = pb - pa;
    let seg_len = length(seg);
    var dir = vec2<f32>(0.0, 1.0);
    if (seg_len > 1e-3) {
        dir = seg / seg_len;
    }
    let side = vec2<f32>(-dir.y, dir.x);
    // A drop is a few hundredths of a block thick: a near one is a few pixels wide, a far one
    // the style's hairline.
    let px_per_block = camera.proj[1][1] * half_screen.y / ca.w;
    let width = max(wx.shape.x, 0.018 * px_per_block) * (0.8 + 0.4 * s.y);
    let half_w = width * 0.5 + 0.5;
    let corner = wx_corner(vi);
    let along = corner.y * 0.5 + 0.5;
    let base = mix(ca, cb, along);
    let offset = side * (corner.x * half_w) + dir * (corner.y * half_w);
    var out: StreakOut;
    out.clip = base + vec4<f32>(offset / half_screen * base.w, 0.0, 0.0);
    out.uv = vec2<f32>(corner.x, along);

    // Lit like the air it falls through: the sky's colour and light, a torch nearby, and a
    // glint toward the sun or moon (light scattered forward through the drop).
    let dist = length(rel);
    let air = wx_air_light(word);
    let sky_tint = mix(pack.fog_color.rgb, pack.sky_color.rgb, 0.35);
    var color = max(sky_tint * (0.55 + 0.75 * wx_sky_level(word)), air) * wx.rain_color.rgb;
    let toward = dot(normalize(rel), pack.light_dir.xyz);
    color += vec3<f32>(pow(max(toward, 0.0), 10.0) * 0.55 * pack.light_dir.w);
    color += wx_flash(word);
    color = mix(color, pack.fog_color.rgb, wx_fog(dist));
    // Wider near drops are spread over more pixels: keep their light, not their opacity.
    let thin = clamp(wx.shape.x * 1.6 / width, 0.35, 1.0);
    out.color = vec4<f32>(color, wx.rain_color.a * fade * thin * (0.55 + 0.45 * s.z));
    return out;
}

@fragment
fn fs_rain(in: StreakOut) -> @location(0) vec4<f32> {
    let scene = wx_scene_depth(in.clip);
    if (in.clip.z >= scene) {
        discard;
    }
    // Softened where a streak meets what is behind it, instead of a hard cut.
    let soft = clamp((vg_linear_depth(scene) - vg_linear_depth(in.clip.z)) * 2.5, 0.0, 1.0);
    let across = exp(-in.uv.x * in.uv.x * 3.0);
    // Brightest at the drop, fading along its trail.
    let along = (1.0 - smoothstep(0.35, 1.0, in.uv.y)) * smoothstep(-0.05, 0.12, in.uv.y);
    let a = in.color.a * soft * across * along;
    if (a <= 0.002) {
        discard;
    }
    return vec4<f32>(in.color.rgb * a, a);
}

// ---- snow ----------------------------------------------------------------------------------

struct FlakeOut {
    @builtin(position) clip: vec4<f32>,
    // The corner in units of the flake's radius (the quad also holds the glow).
    @location(0) corner: vec2<f32>,
    // rgb: display colour, a: opacity.
    @location(1) color: vec4<f32>,
};

fn wx_no_flake() -> FlakeOut {
    var out: FlakeOut;
    out.clip = vec4<f32>(0.0, 0.0, -2.0, 1.0);
    out.corner = vec2<f32>(0.0);
    out.color = vec4<f32>(0.0);
    return out;
}

@vertex
fn vs_snow(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> FlakeOut {
    let h = wx_hash3(ii * 3u + 7u);
    let s = wx_hash3(ii * 3u + 8u);
    let band = ii & 3u;
    // Each flake flutters on its own little loop as it falls.
    let phase = wx.flutter[band] + s.x * 6.2831853;
    let sway = vec3<f32>(sin(phase), 0.0, cos(phase * 0.73 + s.y * 6.2831853)) * (0.18 + 0.3 * s.z);
    let home = h * WX_BOX + vec3<f32>(wx.drift.z, -wx.snow_fall[band], wx.drift.w) + sway;
    let rel = wx_wrap(home);
    let word = wx_column_at(rel);
    if (wx_kind(word) != 2u || pack.eye.w + rel.y < wx_top(word)) {
        return wx_no_flake();
    }
    let fade = wx_box_fade(rel);
    let center = camera.view_proj * vec4<f32>(rel, 1.0);
    if (fade <= 0.0 || center.w <= 0.1) {
        return wx_no_flake();
    }
    let px_per_block = camera.proj[1][1] * camera.screen.y * 0.5 / center.w;
    let radius = wx.shape.z * (0.5 + 1.0 * s.y * s.y);
    let r_true = radius * px_per_block;
    // A flake smaller than a pixel is drawn a pixel wide but fainter, so it never shimmers. The
    // ray traced pack's stay small right before the eye too.
    let largest = select(1e6, 0.0085 * camera.screen.y, wx.clock.z > 0.5);
    let r_px = clamp(r_true, 0.85, max(largest, 0.85));
    let coverage = min(r_true / 0.85, 1.0);
    let reach = 1.0 + 1.5 * wx.look.x;
    let corner = wx_corner(vi);
    var out: FlakeOut;
    out.clip = center + vec4<f32>(corner * (r_px * reach) * 2.0 / camera.screen.xy * center.w, 0.0, 0.0);
    out.corner = corner * reach;

    let dist = length(rel);
    var color = (wx_air_light(word) * 0.92 + vec3<f32>(0.06)) * wx.snow_color.rgb;
    // Moonlight and daylight scatter off the flakes from every side.
    color = max(color, mix(pack.fog_color.rgb, vec3<f32>(1.0), 0.45) * wx_sky_level(word));
    color += wx_flash(word);
    color = mix(color, pack.fog_color.rgb, wx_fog(dist));
    out.color = vec4<f32>(color, wx.snow_color.a * fade * coverage * coverage * (0.6 + 0.4 * s.z));
    return out;
}

@fragment
fn fs_snow(in: FlakeOut) -> @location(0) vec4<f32> {
    let scene = wx_scene_depth(in.clip);
    if (in.clip.z >= scene) {
        discard;
    }
    let soft = clamp((vg_linear_depth(scene) - vg_linear_depth(in.clip.z)) * 4.0, 0.0, 1.0);
    let r = length(in.corner);
    let edge = max(wx.shape.w, 0.05);
    let core = 1.0 - smoothstep(1.0 - edge, 1.0, r);
    // Dreamy's soft glow: a faint halo around each flake.
    let halo = wx.look.x * 0.32 * exp(-r * r * 1.1);
    let a = in.color.a * soft * max(core, halo);
    if (a <= 0.002) {
        discard;
    }
    return vec4<f32>(in.color.rgb * a, a);
}

// ---- splashes ------------------------------------------------------------------------------

struct SplashOut {
    @builtin(position) clip: vec4<f32>,
    // x, y: the corner in units of the splash's radius; z: age 0..1; w: 1 on water.
    @location(0) shape: vec4<f32>,
    // rgb: display colour, a: opacity.
    @location(1) color: vec4<f32>,
};

fn wx_no_splash() -> SplashOut {
    var out: SplashOut;
    out.clip = vec4<f32>(0.0, 0.0, -2.0, 1.0);
    out.shape = vec4<f32>(0.0);
    out.color = vec4<f32>(0.0);
    return out;
}

@vertex
fn vs_splash(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> SplashOut {
    // Each splash lives for one cycle of the splash clock, at a new spot every cycle.
    let u = wx.clock.x + wx_hash3(ii * 5u + 3u).x;
    let cycle = floor(u);
    let age = u - cycle;
    let h = wx_hash3(ii * 7919u + u32(cycle) * 104729u);
    let xz = (fract((h.xz * WX_BOX - pack.eye.xz) / WX_BOX + 0.5) - 0.5) * WX_BOX;
    let word = wx_column_at(vec3<f32>(xz.x, 0.0, xz.y));
    if (wx_kind(word) != 1u || (word & WX_DRY_TOP) != 0u) {
        return wx_no_splash();
    }
    let water = (word & WX_WATER_TOP) != 0u;
    if (water && wx.clock.z > 0.5) {
        return wx_no_splash();
    }
    // A water surface sits a ninth of a block below its column's top.
    let y = wx_top(word) - select(0.0, 0.111, water) + 0.02;
    let rel = vec3<f32>(xz.x, y - pack.eye.w, xz.y);
    let fade = 1.0 - smoothstep(9.0, 14.0, length(rel));
    if (fade <= 0.0) {
        return wx_no_splash();
    }
    let size = wx.look.w * select(1.0, 1.9, water) * (0.6 + 0.8 * h.y);
    let radius = size * (0.2 + 0.8 * sqrt(age));
    let corner = wx_corner(vi);
    var out: SplashOut;
    out.clip = camera.view_proj * vec4<f32>(rel + vec3<f32>(corner.x, 0.0, corner.y) * radius, 1.0);
    out.shape = vec4<f32>(corner, age, select(0.0, 1.0, water));
    let sky_tint = mix(pack.fog_color.rgb, pack.sky_color.rgb, 0.35);
    var color = max(sky_tint * (0.6 + 0.8 * wx_sky_level(word)), wx_air_light(word));
    color = color * wx.rain_color.rgb + wx_flash(word);
    out.color = vec4<f32>(color, wx.rain_color.a * 1.6 * fade);
    return out;
}

@fragment
fn fs_splash(in: SplashOut) -> @location(0) vec4<f32> {
    let scene = wx_scene_depth(in.clip);
    // Lying on the surface: hidden only by something clearly in front of it.
    if (vg_linear_depth(in.clip.z) > vg_linear_depth(scene) + 0.08) {
        discard;
    }
    let r = length(in.shape.xy);
    let age = in.shape.z;
    let ring_width = mix(0.16, 0.1, in.shape.w);
    let off = (r - 0.82) / ring_width;
    let ring = exp(-off * off) * (1.0 - 0.8 * wx.clock.z);
    // On the ground the drop bursts first (a bright dot), then spreads; on water it only rings.
    let burst = (1.0 - in.shape.w) * max(1.0 - age * 3.0, 0.0) * exp(-r * r * 9.0);
    let life = (1.0 - age) * (1.0 - age);
    let a = in.color.a * life * max(ring, burst);
    if (a <= 0.002) {
        discard;
    }
    return vec4<f32>(in.color.rgb * a, a);
}

// ---- haze and lightning --------------------------------------------------------------------

@fragment
fn fs_haze(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let d = textureLoad(wx_depth, vec2<i32>(pos.xy), 0);
    var h: f32;
    var flash_gain: f32;
    if (d >= 1.0) {
        h = wx.surface.w * 0.5;
        flash_gain = 0.9;
    } else {
        let dist = vg_linear_depth(d);
        let rel = wx_to_world(vg_view_position(pos.xy, dist));
        let range = length(rel);
        h = wx.surface.w * (1.0 - exp(-range / max(wx.haze.a, 1.0)));
        // Open to the sky: the air just in front of the surface, toward the eye.
        let air = rel * (1.0 - 0.4 / max(range, 0.4));
        let word = wx_column_at(air);
        let open = (word & WX_KNOWN) != 0u && pack.eye.w + air.y >= wx_top(word) - 0.05;
        flash_gain = select(0.08, 0.45, open);
    }
    let haze_color = pack.fog_color.rgb * wx.haze.rgb * (1.0 - 0.3 * wx.amount.z);
    let flash = vec3<f32>(0.62, 0.66, 0.85) * (pack.time.w * flash_gain);
    if (h <= 0.001 && pack.time.w <= 0.0) {
        discard;
    }
    return vec4<f32>(haze_color * h + flash, h);
}

// ---- wet ground, puddles and snow cover ----------------------------------------------------

// Value noise on a 4-block lattice that tiles every 1024 blocks (`p` is wrapped world x, z).
fn wx_noise(p: vec2<f32>) -> f32 {
    let q = p / 4.0;
    let i = floor(q);
    let f = q - i;
    let u = f * f * (3.0 - 2.0 * f);
    let cell = vec2<u32>(vec2<i32>(i) & vec2<i32>(255));
    let a = f32(wx_hash(cell.x + cell.y * 256u) >> 8u) / 16777216.0;
    let b = f32(wx_hash(((cell.x + 1u) & 255u) + cell.y * 256u) >> 8u) / 16777216.0;
    let c = f32(wx_hash(cell.x + ((cell.y + 1u) & 255u) * 256u) >> 8u) / 16777216.0;
    let e = f32(wx_hash(((cell.x + 1u) & 255u) + ((cell.y + 1u) & 255u) * 256u) >> 8u) / 16777216.0;
    return mix(mix(a, b, u.x), mix(c, e, u.x), u.y);
}

// Raindrop rings in a puddle: one ring per half-block cell, each on its own beat.
fn wx_ripples(p: vec2<f32>) -> f32 {
    let q = p * 2.0;
    let cell = floor(q);
    let id = vec2<u32>(vec2<i32>(cell) & vec2<i32>(2047));
    let rnd = wx_hash3(id.x * 2048u + id.y);
    let t = fract(wx.clock.y * (0.9 + 0.5 * rnd.z) + rnd.x);
    let center = vec2<f32>(0.25, 0.25) + rnd.xy * 0.5;
    let r = length(q - cell - center);
    return (1.0 - smoothstep(0.0, 0.05, abs(r - t * 0.42))) * (1.0 - t);
}

// A depth pixel's camera-relative world position.
fn wx_pixel_world(coord: vec2<i32>) -> vec3<f32> {
    let d = textureLoad(wx_depth, coord, 0);
    return wx_to_world(vg_view_position(vec2<f32>(coord) + 0.5, vg_linear_depth(d)));
}

@fragment
fn fs_surface(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(pos.xy);
    let d = textureLoad(wx_depth, coord, 0);
    if (d >= 1.0) {
        discard;
    }
    let dist = vg_linear_depth(d);
    if (dist > 60.0) {
        discard;
    }
    let rel = wx_to_world(vg_view_position(pos.xy, dist));
    // The surface's normal from its neighbours, taking the nearer of each pair so edges hold.
    let size = vec2<i32>(textureDimensions(wx_depth));
    let pr = wx_pixel_world(min(coord + vec2<i32>(1, 0), size - 1));
    let pl = wx_pixel_world(max(coord - vec2<i32>(1, 0), vec2<i32>(0)));
    let pd = wx_pixel_world(min(coord + vec2<i32>(0, 1), size - 1));
    let pu = wx_pixel_world(max(coord - vec2<i32>(0, 1), vec2<i32>(0)));
    var dx = pr - rel;
    if (length(rel - pl) < length(dx)) {
        dx = rel - pl;
    }
    var dy = pd - rel;
    if (length(rel - pu) < length(dy)) {
        dy = rel - pu;
    }
    var n = normalize(cross(dy, dx));
    if (dot(n, rel) > 0.0) {
        n = -n;
    }
    // Open to the sky: the air just in front of the surface is above its column's top.
    let air = rel + n * 0.3;
    let word = wx_column_at(air);
    if ((word & WX_DRY_TOP) != 0u || pack.eye.w + air.y < wx_top(word) - 0.05) {
        discard;
    }
    let kind = wx_kind(word);
    let up = smoothstep(0.55, 0.92, n.y);
    let fade = 1.0 - smoothstep(42.0, 60.0, dist);
    let p = pack.eye.xz + rel.xz;
    if (kind == 2u) {
        // Snow settles on top faces, in patches while it is thin.
        let cover = wx.surface.y;
        let patches = wx_noise(p * 1.7) * 0.65 + wx_noise(p * 5.3) * 0.35;
        // Never quite opaque: a trace of the block below keeps its edges and shading readable.
        let c = up * fade * smoothstep(1.0 - cover * 1.15, 1.08 - cover, patches)
            * min(cover * 3.0, 1.0) * 0.9;
        if (c <= 0.002) {
            discard;
        }
        let sky = wx_sky_level(word) * pack.misc.z;
        let ndotl = max(dot(n, pack.light_dir.xyz), 0.0);
        let sun = pack.sun_color.rgb * ndotl * 0.45;
        let ambient = pack.ambient_color.rgb * 0.7;
        let lit = pk_to_display((ambient + sun) * sky * 0.8)
            + vec3<f32>(wx_block_level(word)) * vec3<f32>(0.9, 0.72, 0.52);
        // A fine grain, so the cover reads as snow and not as paint.
        let grain = 0.93 + 0.07 * wx_noise(p * 23.0);
        let snow = min(lit, vec3<f32>(1.0)) * wx.snow_color.rgb * grain + wx_flash(word) * 0.5;
        return vec4<f32>(snow * c, c);
    }
    if (kind != 1u) {
        discard;
    }
    let wet = wx.surface.x * fade * (0.4 + 0.6 * up);
    if (wet <= 0.002) {
        discard;
    }
    // Puddles gather on flat ground where the noise dips.
    let flat = smoothstep(0.93, 0.99, n.y);
    let puddle = wx.surface.z * flat * wet * smoothstep(0.58, 0.7, wx_noise(p * 0.9 + vec2<f32>(17.0, 5.0)));
    let darken = wx.look.y * wet * (1.0 - 0.35 * puddle) + 0.12 * puddle;
    // Gloss: the sky and the light mirrored in the wet surface, strongest at a glancing angle.
    let v = normalize(-rel);
    let r = reflect(-v, n);
    let fresnel = 0.04 + 0.96 * pow(1.0 - max(dot(n, v), 0.0), 5.0);
    let sky_mirror = mix(pack.fog_color.rgb, pack.sky_color.rgb, smoothstep(0.0, 0.6, r.y));
    let light = wx_sky_level(word) * pack.misc.z + 0.15 * wx_block_level(word);
    let glint = pow(max(dot(r, pack.light_dir.xyz), 0.0), 90.0) * pack.light_dir.w * 1.5;
    // Wet ground shines at a glancing angle; a puddle is a small mirror from any angle.
    let gloss = wx.look.z * (wet * 0.55 * fresnel + puddle * (0.45 + 0.55 * fresnel));
    var add = sky_mirror * gloss * light + vec3<f32>(glint * (wet * 0.4 + puddle));
    add += vec3<f32>(wx_ripples(p)) * puddle * 0.6 * light;
    add += wx_flash(word) * gloss;
    return vec4<f32>(add, clamp(darken, 0.0, 0.9));
}
