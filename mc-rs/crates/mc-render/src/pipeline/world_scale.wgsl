// Stretches a world drawn smaller over the window. See `world_scale.rs`.

@group(0) @binding(0) var world: texture_2d<f32>;
@group(0) @binding(1) var between: sampler;
@group(0) @binding(2) var world_depth: texture_depth_2d;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) index: u32) -> VsOut {
    var corners = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 3.0,  1.0),
    );
    let corner = corners[index];
    var out: VsOut;
    out.pos = vec4<f32>(corner, 0.0, 1.0);
    out.uv = vec2<f32>(corner.x * 0.5 + 0.5, 0.5 - corner.y * 0.5);
    return out;
}

// A blend between the nearest four pixels, sharpened: the step from one pixel to the next takes up
// less of the way between their middles, down to a little more than one pixel of the window. Flat
// colour stays the same, and no bright or dark line appears along an edge. One sample is all that
// is worth its time on built-in graphics; a curve through five looks the same but takes as long as
// what a scale of 75 % saves.
@fragment
fn fs_color(in: VsOut) -> @location(0) vec4<f32> {
    let size = vec2<f32>(textureDimensions(world));
    let at = in.uv * size;
    let texel = floor(at - 0.5) + 0.5;
    // Window pixels to one of the world's: from 1 up.
    let stretch = 1.0 / fwidth(at);
    let steepness = mix(vec2<f32>(1.0), stretch, 0.6);
    let f = clamp((at - texel - 0.5) * steepness + 0.5, vec2<f32>(0.0), vec2<f32>(1.0));
    return textureSampleLevel(world, between, (texel + f) / size, 0.0);
}

// Depth is linear across the screen on a flat surface, so blending the nearest four pixels gives
// exactly the surface's own depth there. Where the four are not on one surface, a blend would lie
// between the two: the nearest pixel is taken as it is.
@fragment
fn fs_depth(in: VsOut) -> @builtin(frag_depth) f32 {
    let size = vec2<f32>(textureDimensions(world_depth));
    let last = vec2<i32>(size) - vec2<i32>(1);
    let at = in.uv * size - 0.5;
    // Two pixels beside each other also at the picture's border, where the blend goes on beyond.
    let p = clamp(vec2<i32>(floor(at)), vec2<i32>(0), max(last - vec2<i32>(1), vec2<i32>(0)));
    let q = min(p + vec2<i32>(1), last);
    let f = at - vec2<f32>(p);
    let a = textureLoad(world_depth, p, 0);
    let b = textureLoad(world_depth, vec2<i32>(q.x, p.y), 0);
    let c = textureLoad(world_depth, vec2<i32>(p.x, q.y), 0);
    let d = textureLoad(world_depth, q, 0);
    if abs(a + d - b - c) <= 4e-7 {
        return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
    }
    return select(select(a, b, f.x >= 0.5), select(c, d, f.x >= 0.5), f.y >= 0.5);
}
