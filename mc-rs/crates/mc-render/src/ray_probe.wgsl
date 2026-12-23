enable wgpu_ray_query;
// Rays in all directions through a hall of crossed see-through quads, none of which ever stops one:
// what a scene can cost a graphics card at worst (see `ray_probe.rs`, which times it).

@group(0) @binding(0) var hall: acceleration_structure;
// The corners of the triangles of one 8 x 8 x 8 block of the hall, three floats each.
@group(0) @binding(1) var<storage, read> corners: array<f32>;
// How many triangles the rays looked at.
@group(0) @binding(2) var<storage, read_write> looked_at: atomic<u32>;

// Rays of one invocation, and the hall's side in blocks. `ray_probe.rs` has both too.
const RAYS: u32 = 4u;
const HALL: f32 = 32.0;

fn pcg(v: u32) -> u32 {
    let state = v * 747796405u + 2891336453u;
    let word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

fn rnd(seed: ptr<function, u32>) -> f32 {
    *seed = pcg(*seed);
    return f32(*seed >> 8u) / 16777216.0;
}

@compute @workgroup_size(8, 8)
fn cs_probe(@builtin(global_invocation_id) id: vec3<u32>) {
    var seed = pcg(id.x + id.y * 65536u);
    var n = 0u;
    var kept = 0.0;
    for (var i = 0u; i < RAYS; i++) {
        let o = vec3<f32>(rnd(&seed), rnd(&seed), rnd(&seed)) * HALL;
        let y = rnd(&seed) * 2.0 - 1.0;
        let turn = rnd(&seed) * 6.2831853;
        let flat = sqrt(max(1.0 - y * y, 0.0));
        let d = vec3<f32>(flat * cos(turn), y, flat * sin(turn));
        var rq: ray_query;
        rayQueryInitialize(&rq, hall, RayDesc(RAY_FLAG_NONE, 0xffu, 0.0, 4.0 * HALL, o, d));
        while (rayQueryProceed(&rq)) {
            n++;
            // What the passes do for each: fetch the triangle's corners, find the spot on it, look
            // at the texture there.
            let c = rayQueryGetCandidateIntersection(&rq);
            let at = c.primitive_index * 9u;
            let b = c.barycentrics;
            let spot = corners[at] * (1.0 - b.x - b.y) + corners[at + 3u] * b.x + corners[at + 6u] * b.y;
            let texel = u32(spot * 1024.0) * 7u + c.instance_custom_data * 131u;
            kept += corners[texel % arrayLength(&corners)];
            if (kept < 0.0) {
                rayQueryConfirmIntersection(&rq);
            }
        }
    }
    atomicAdd(&looked_at, n);
}
