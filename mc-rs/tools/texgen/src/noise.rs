//! Periodic noise: every function here repeats exactly over u, v in [0, 1), so textures tile.

use std::sync::LazyLock;

#[inline]
pub fn hash(x: i32, y: i32, s: u32) -> u32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343)
        ^ (y as u32).wrapping_mul(0xd816_3841)
        ^ s.wrapping_mul(0xcb1a_b31f);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297a_2d39);
    h ^= h >> 15;
    h
}

/// Uniform in [0, 1).
#[inline]
pub fn rnd(x: i32, y: i32, s: u32) -> f32 {
    (hash(x, y, s) >> 8) as f32 / 16_777_216.0
}

/// A uniform number from an id.
#[inline]
pub fn rid(id: u32, k: u32) -> f32 {
    rnd(id as i32, k as i32, 0x5bd1_e995)
}

static GRADS: LazyLock<[[f32; 2]; 64]> = LazyLock::new(|| {
    let mut g = [[0.0; 2]; 64];
    for (i, v) in g.iter_mut().enumerate() {
        let a = i as f32 / 64.0 * std::f32::consts::TAU;
        *v = [a.cos(), a.sin()];
    }
    g
});

#[inline]
fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// Gradient noise with periods `px`, `py` (lattice cells); u, v in lattice units. About [-1, 1].
pub fn perlin(u: f32, v: f32, px: i32, py: i32, s: u32) -> f32 {
    let g = &*GRADS;
    let x0 = u.floor();
    let y0 = v.floor();
    let fx = u - x0;
    let fy = v - y0;
    let xi = x0 as i32;
    let yi = y0 as i32;
    let dot = |ix: i32, iy: i32, dx: f32, dy: f32| {
        let k = g[(hash(ix.rem_euclid(px), iy.rem_euclid(py), s) & 63) as usize];
        k[0] * dx + k[1] * dy
    };
    let n00 = dot(xi, yi, fx, fy);
    let n10 = dot(xi + 1, yi, fx - 1.0, fy);
    let n01 = dot(xi, yi + 1, fx, fy - 1.0);
    let n11 = dot(xi + 1, yi + 1, fx - 1.0, fy - 1.0);
    let sx = fade(fx);
    let sy = fade(fy);
    let a = n00 + (n10 - n00) * sx;
    let b = n01 + (n11 - n01) * sx;
    (a + (b - a) * sy) * 1.414
}

/// Fractal noise over u, v in [0, 1): `bx` x `by` cells at the first octave, doubling.
pub fn fbm2(u: f32, v: f32, bx: i32, by: i32, octaves: u32, gain: f32, s: u32) -> f32 {
    let mut sum = 0.0;
    let mut amp = 1.0;
    let mut norm = 0.0;
    let (mut fx, mut fy) = (bx, by);
    for i in 0..octaves {
        sum += amp
            * perlin(
                u * fx as f32,
                v * fy as f32,
                fx,
                fy,
                s.wrapping_add(i * 1013),
            );
        norm += amp;
        amp *= gain;
        fx *= 2;
        fy *= 2;
    }
    sum / norm
}

/// Isotropic [`fbm2`].
pub fn fbm(u: f32, v: f32, base: i32, octaves: u32, gain: f32, s: u32) -> f32 {
    fbm2(u, v, base, base, octaves, gain, s)
}

/// Ridged fractal noise in [0, 1]: sharp crests (1) along the zero lines of the noise.
pub fn ridged(u: f32, v: f32, bx: i32, by: i32, octaves: u32, s: u32) -> f32 {
    let mut sum = 0.0;
    let mut amp = 1.0;
    let mut norm = 0.0;
    let (mut fx, mut fy) = (bx, by);
    for i in 0..octaves {
        let n = 1.0
            - perlin(
                u * fx as f32,
                v * fy as f32,
                fx,
                fy,
                s.wrapping_add(i * 7919),
            )
            .abs();
        sum += amp * n * n;
        norm += amp;
        amp *= 0.5;
        fx *= 2;
        fy *= 2;
    }
    sum / norm
}

/// The nearest and second-nearest feature points of a jittered grid.
#[derive(Clone, Copy, Debug)]
pub struct Cell {
    /// Distances in cell units.
    pub f1: f32,
    pub f2: f32,
    /// The nearest point's id (stable across tiles).
    pub id: u32,
    /// From the pixel to the nearest point, in cell units.
    pub dx: f32,
    pub dy: f32,
}

/// Periodic Worley noise with `cx` x `cy` cells over the tile.
pub fn worley2(u: f32, v: f32, cx: i32, cy: i32, s: u32, jitter: f32) -> Cell {
    let x = u * cx as f32;
    let y = v * cy as f32;
    let xi = x.floor() as i32;
    let yi = y.floor() as i32;
    let mut f1 = f32::MAX;
    let mut f2 = f32::MAX;
    let mut id = 0;
    let (mut dx, mut dy) = (0.0, 0.0);
    for oy in -1..=1 {
        for ox in -1..=1 {
            let gx = xi + ox;
            let gy = yi + oy;
            let wx = gx.rem_euclid(cx);
            let wy = gy.rem_euclid(cy);
            let px = gx as f32 + 0.5 + (rnd(wx, wy, s) - 0.5) * jitter;
            let py = gy as f32 + 0.5 + (rnd(wx, wy, s ^ 0x9e37_79b9) - 0.5) * jitter;
            let ddx = px - x;
            let ddy = py - y;
            let d = ddx * ddx + ddy * ddy;
            if d < f1 {
                f2 = f1;
                f1 = d;
                id = hash(wx, wy, s ^ 0x51ed_270b);
                dx = ddx;
                dy = ddy;
            } else if d < f2 {
                f2 = d;
            }
        }
    }
    Cell {
        f1: f1.sqrt(),
        f2: f2.sqrt(),
        id,
        dx,
        dy,
    }
}

pub fn worley(u: f32, v: f32, cells: i32, s: u32, jitter: f32) -> Cell {
    worley2(u, v, cells, cells, s, jitter)
}

/// A cell of a jittered grid with a rounded distance to its edge: a soft minimum of the exact
/// distances to the bisectors with each neighbour, so stones come out pillowy rather than
/// pyramid-faceted.
#[derive(Clone, Copy, Debug)]
pub struct Soft {
    pub id: u32,
    /// Distance to the cell's edge, in cell units (about 0 on the edge, up to ~0.5).
    pub edge: f32,
}

/// [`Soft`] cells, `cx` x `cy` over the tile; `k` sets the rounding (cell units).
pub fn soft_cells(u: f32, v: f32, cx: i32, cy: i32, s: u32, jitter: f32, k: f32) -> Soft {
    let x = u * cx as f32;
    let y = v * cy as f32;
    let xi = x.floor() as i32;
    let yi = y.floor() as i32;
    let mut pts = [(0.0f32, 0.0f32, 0.0f32, 0u32); 25];
    let mut best = 0;
    for oy in -2..=2 {
        for ox in -2..=2 {
            let gx = xi + ox;
            let gy = yi + oy;
            let wx = gx.rem_euclid(cx);
            let wy = gy.rem_euclid(cy);
            let px = gx as f32 + 0.5 + (rnd(wx, wy, s) - 0.5) * jitter;
            let py = gy as f32 + 0.5 + (rnd(wx, wy, s ^ 0x9e37_79b9) - 0.5) * jitter;
            let i = ((oy + 2) * 5 + ox + 2) as usize;
            let d2 = (px - x) * (px - x) + (py - y) * (py - y);
            pts[i] = (px, py, d2, hash(wx, wy, s ^ 0x51ed_270b));
            if d2 < pts[best].2 || i == 0 {
                best = i;
            }
        }
    }
    let (bx, by, bd2, id) = pts[best];
    // Soft minimum over the neighbours' bisectors.
    let mut sum = 0.0f32;
    for (i, &(px, py, d2, _)) in pts.iter().enumerate() {
        if i == best {
            continue;
        }
        let gap = ((px - bx) * (px - bx) + (py - by) * (py - by))
            .sqrt()
            .max(1e-4);
        let e = (d2 - bd2) / (2.0 * gap);
        sum += (-e / k).exp();
    }
    Soft {
        id,
        edge: (-k * sum.max(1e-30).ln()).max(0.0),
    }
}

/// Wraps into [0, 1).
#[inline]
pub fn wrap(x: f32) -> f32 {
    x - x.floor()
}

#[inline]
pub fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
pub fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
pub fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [mix(a[0], b[0], t), mix(a[1], b[1], t), mix(a[2], b[2], t)]
}

#[inline]
pub fn scale3(a: [f32; 3], k: f32) -> [f32; 3] {
    [a[0] * k, a[1] * k, a[2] * k]
}

/// 0..255 colour to 0..1.
pub const fn rgb(r: u8, g: u8, b: u8) -> [f32; 3] {
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0]
}

/// A colour ramp through `stops` (position, colour), positions ascending.
pub fn ramp(stops: &[(f32, [f32; 3])], x: f32) -> [f32; 3] {
    if x <= stops[0].0 {
        return stops[0].1;
    }
    for w in stops.windows(2) {
        if x <= w[1].0 {
            let t = (x - w[0].0) / (w[1].0 - w[0].0).max(1e-6);
            return mix3(w[0].1, w[1].1, t);
        }
    }
    stops[stops.len() - 1].1
}

/// Distance from (u, v) to the nearest edge of the tile, wrapping (0 on an edge, 0.5 in the middle).
#[inline]
pub fn edge_dist(u: f32, v: f32) -> f32 {
    let du = u.min(1.0 - u);
    let dv = v.min(1.0 - v);
    du.min(dv)
}
