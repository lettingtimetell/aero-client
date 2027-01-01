// Traces the lounge's light map: how much light of each of the four lamp groups falls on every
// texel, after up to five bounces. `lounge_render.rs`'s `bake_light` runs it and writes the map.
//
// The light is measured as the average brightness a surface sees (irradiance over pi), one number
// per group: the scene's shader colours the groups and may dim each on its own.

struct Job {
    origin: vec4<f32>,
    dims: vec4<u32>,
    // x = first texel, y = texels, z = seed, w = rays per texel.
    batch: vec4<u32>,
};

struct Texel {
    // w = 1 when it measures from all around.
    pos: vec4<f32>,
    normal: vec4<f32>,
};

struct Block {
    lo: vec4<f32>,
    // w = the share of all lamps' power that one square block of its shining faces has.
    hi: vec4<f32>,
    // What it gives back of each group's light.
    bounce: vec4<f32>,
    emit: vec4<f32>,
    // x = the faces that shine.
    faces: vec4<u32>,
};

struct Lamp {
    // x = block, y = face.
    what: vec4<u32>,
    // x = the running sum of the lamps' shares.
    share: vec4<f32>,
};

@group(0) @binding(0) var<uniform> job: Job;
@group(0) @binding(1) var<storage, read> texels: array<Texel>;
@group(0) @binding(2) var<storage, read> blocks: array<Block>;
@group(0) @binding(3) var<storage, read> cells: array<vec2<u32>>;
@group(0) @binding(4) var<storage, read> items: array<u32>;
@group(0) @binding(5) var<storage, read> lamps: array<Lamp>;
@group(0) @binding(6) var<storage, read_write> light: array<vec4<f32>>;

var<private> state: u32;

fn random() -> f32 {
    state = state * 747796405u + 2891336453u;
    let w = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return f32(((w >> 22u) ^ w) >> 8u) / 16777216.0;
}

struct Hit {
    t: f32,
    block: u32,
    face: u32,
    n: vec3<f32>,
};

fn trace(o: vec3<f32>, d: vec3<f32>, limit: f32) -> Hit {
    var hit: Hit;
    hit.t = limit;
    hit.block = 0xffffffffu;
    let inv = 1.0 / select(d, vec3<f32>(1.0e-8), abs(d) < vec3<f32>(1.0e-8));
    var cell = vec3<i32>(floor(o - job.origin.xyz));
    let dims = vec3<i32>(job.dims.xyz);
    let step = vec3<i32>(sign(inv));
    let ahead = select(vec3<f32>(0.0), vec3<f32>(1.0), inv > vec3<f32>(0.0));
    var next = (vec3<f32>(cell) + ahead + job.origin.xyz - o) * inv;
    let delta = abs(inv);
    for (var i = 0; i < 80; i++) {
        if (any(cell < vec3<i32>(0)) || any(cell >= dims)) {
            break;
        }
        let list = cells[u32(cell.x + dims.x * (cell.y + dims.y * cell.z))];
        for (var k = list.x; k < list.x + list.y; k++) {
            let b = items[k];
            let a = (blocks[b].lo.xyz - o) * inv;
            let c = (blocks[b].hi.xyz - o) * inv;
            let lo = min(a, c);
            let hi = max(a, c);
            let near = max(lo.x, max(lo.y, lo.z));
            let far = min(hi.x, min(hi.y, hi.z));
            if (near > 0.0 && near <= far && near < hit.t) {
                hit.t = near;
                hit.block = b;
                if (near == lo.x) {
                    hit.face = select(0u, 1u, d.x < 0.0);
                } else if (near == lo.y) {
                    hit.face = select(2u, 3u, d.y < 0.0);
                } else {
                    hit.face = select(4u, 5u, d.z < 0.0);
                }
            }
        }
        let exit = min(next.x, min(next.y, next.z));
        if (hit.t <= exit) {
            break;
        }
        if (exit == next.x) {
            next.x += delta.x;
            cell.x += step.x;
        } else if (exit == next.y) {
            next.y += delta.y;
            cell.y += step.y;
        } else {
            next.z += delta.z;
            cell.z += step.z;
        }
    }
    hit.n = normal_of(hit.face);
    return hit;
}

fn normal_of(face: u32) -> vec3<f32> {
    let s = select(-1.0, 1.0, (face & 1u) == 1u);
    if (face < 2u) {
        return vec3<f32>(s, 0.0, 0.0);
    }
    if (face < 4u) {
        return vec3<f32>(0.0, s, 0.0);
    }
    return vec3<f32>(0.0, 0.0, s);
}

fn cosine_ray(n: vec3<f32>) -> vec3<f32> {
    let z = random() * 2.0 - 1.0;
    let a = random() * 6.28318531;
    let r = sqrt(max(1.0 - z * z, 0.0));
    let v = n + vec3<f32>(r * cos(a), r * sin(a), z) * 0.9999;
    return normalize(v);
}

// Light straight from one lamp picked by its power, as the share a cosine-weighted ray would find.
fn from_lamp(o: vec3<f32>, n: vec3<f32>, around: bool) -> vec4<f32> {
    let count = arrayLength(&lamps);
    let pick = random();
    var lo = 0u;
    var hi = count - 1u;
    while (lo < hi) {
        let mid = (lo + hi) / 2u;
        if (lamps[mid].share.x < pick) {
            lo = mid + 1u;
        } else {
            hi = mid;
        }
    }
    let lamp = lamps[lo].what;
    let b = blocks[lamp.x];
    var q = b.lo.xyz + (b.hi.xyz - b.lo.xyz) * vec3<f32>(random(), random(), random());
    let axis = lamp.y / 2u;
    let end = select(b.lo.xyz, b.hi.xyz, (lamp.y & 1u) == 1u);
    if (axis == 0u) {
        q.x = end.x;
    } else if (axis == 1u) {
        q.y = end.y;
    } else {
        q.z = end.z;
    }
    let way = q - o;
    let d2 = dot(way, way);
    let d = way / sqrt(d2);
    var here = 0.25;
    if (!around) {
        here = max(dot(n, d), 0.0) / 3.14159265 ;
    } else {
        here = 0.25 / 3.14159265;
    }
    let there = max(-dot(normal_of(lamp.y), d), 0.0);
    if (here <= 0.0 || there <= 0.0) {
        return vec4<f32>(0.0);
    }
    let hit = trace(o, d, sqrt(d2) + 0.001);
    if (hit.block != lamp.x || hit.face != lamp.y) {
        return vec4<f32>(0.0);
    }
    // Both ways of finding a lamp share the work by how likely each is to find this point.
    let by_lamp = b.hi.w * d2 / there;
    return b.emit * here / (by_lamp + here);
}

fn from_here(o: vec3<f32>, d: vec3<f32>, hit: Hit, density: f32) -> vec4<f32> {
    let b = blocks[hit.block];
    if ((b.faces.x & (1u << hit.face)) == 0u) {
        return vec4<f32>(0.0);
    }
    let there = max(-dot(hit.n, d), 1.0e-4);
    let by_lamp = b.hi.w * hit.t * hit.t / there;
    return b.emit * density / (by_lamp + density);
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= job.batch.y) {
        return;
    }
    let index = job.batch.x + id.x;
    state = (index * 1973u + job.batch.z * 9277u) ^ 0x5bd1e995u;
    random();
    let texel = texels[index];
    let around = texel.pos.w > 0.5;
    var sum = vec4<f32>(0.0);
    for (var ray = 0u; ray < job.batch.w; ray++) {
        var o = texel.pos.xyz + texel.normal.xyz * 0.002;
        var n = texel.normal.xyz;
        var carry = vec4<f32>(1.0);
        var free = around;
        for (var bounce = 0; bounce < 6; bounce++) {
            sum += min(carry * from_lamp(o, n, free), vec4<f32>(40.0));
            var d: vec3<f32>;
            var density: f32;
            if (free) {
                let z = random() * 2.0 - 1.0;
                let a = random() * 6.28318531;
                let r = sqrt(max(1.0 - z * z, 0.0));
                d = vec3<f32>(r * cos(a), r * sin(a), z);
                density = 0.25 / 3.14159265;
            } else {
                d = cosine_ray(n);
                density = max(dot(n, d), 1.0e-4) / 3.14159265;
            }
            free = false;
            let hit = trace(o, d, 1.0e4);
            if (hit.block == 0xffffffffu) {
                break;
            }
            sum += carry * from_here(o, d, hit, density);
            carry *= blocks[hit.block].bounce;
            if (max(max(carry.x, carry.y), max(carry.z, carry.w)) < 0.0005) {
                break;
            }
            o = o + d * hit.t + hit.n * 0.0005;
            n = hit.n;
        }
    }
    light[index] += sum;
}
