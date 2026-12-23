//! The materials. Every texture is synthesised from periodic noise (nothing is traced from
//! another texture); each tiles seamlessly across blocks.

use std::f32::consts::{PI, TAU};

use crate::noise::*;
use crate::tex::{build, Mat, Px};

/// A dielectric's reflectance (about 4%).
const DI: f32 = 0.04;

// ---------------------------------------------------------------- shared pieces

/// Rock: height 0..1 and a tone about -1..1.
fn rock(u: f32, v: f32, s: u32, base: i32) -> (f32, f32) {
    let wu = u + 0.05 * fbm(u, v, 3, 3, 0.5, s ^ 1);
    let wv = v + 0.05 * fbm(u, v, 3, 3, 0.5, s ^ 2);
    let big = fbm(wu, wv, base, 6, 0.55, s ^ 3);
    let fine = fbm(u, v, base * 24, 3, 0.5, s ^ 4);
    (
        (0.5 + 0.6 * big + 0.08 * fine).clamp(0.0, 1.0),
        big * 1.6 + 0.4 * fine,
    )
}

/// Thin cracks along cell edges, on about `amount` of them. 0..1.
fn cracks(u: f32, v: f32, s: u32, cells: i32, width: f32, amount: f32) -> f32 {
    let wu = u + 0.04 * fbm(u, v, 4, 3, 0.5, s ^ 5);
    let wv = v + 0.04 * fbm(u, v, 4, 3, 0.5, s ^ 6);
    let c = worley(wu, wv, cells, s, 1.0);
    let line = 1.0 - smoothstep(0.0, width, c.f2 - c.f1);
    let gate = 0.5 + 0.5 * fbm(u, v, 3, 2, 0.5, s ^ 7);
    line * smoothstep(1.0 - amount - 0.08, 1.0 - amount + 0.08, gate)
}

/// A random number per small grid cell (flecks, grains).
fn fleck(u: f32, v: f32, s: u32, grid: f32) -> f32 {
    rnd((u * grid) as i32, (v * grid) as i32, s)
}

/// Visits the feature points of the cells around (u, v): `f(x, y, id)` with the texel relative
/// to the point, in cell units. One random point per cell.
fn scatter(u: f32, v: f32, cells: i32, s: u32, reach: i32, mut f: impl FnMut(f32, f32, u32)) {
    let x = u * cells as f32;
    let y = v * cells as f32;
    let xi = x.floor() as i32;
    let yi = y.floor() as i32;
    for oy in -reach..=reach {
        for ox in -reach..=reach {
            let gx = xi + ox;
            let gy = yi + oy;
            let wx = gx.rem_euclid(cells);
            let wy = gy.rem_euclid(cells);
            let px = gx as f32 + rnd(wx, wy, s);
            let py = gy as f32 + rnd(wx, wy, s ^ 0x9e37_79b9);
            f(x - px, y - py, hash(wx, wy, s ^ 0x51ed_270b));
        }
    }
}

/// A texel of a brick bond: which brick, where in it, and how far from its edge (uv units).
struct Brick {
    id: u32,
    lx: f32,
    ly: f32,
    edge: f32,
}

fn bond(u: f32, v: f32, rows: i32, cols: i32, shift: f32) -> Brick {
    let fy = v * rows as f32;
    let row = fy.floor() as i32;
    let ly = fy - row as f32;
    let sh = if row.rem_euclid(2) == 1 { shift } else { 0.0 };
    let fx = wrap(u + sh / cols as f32) * cols as f32;
    let col = fx.floor() as i32;
    let lx = fx - col as f32;
    let ex = lx.min(1.0 - lx) / cols as f32;
    let ey = ly.min(1.0 - ly) / rows as f32;
    Brick {
        id: hash(col, row, 0x00b1_0c4e),
        lx,
        ly,
        edge: ex.min(ey),
    }
}

/// Weighted pick from a palette by `t` in [0, 1).
fn pick(palette: &[([f32; 3], f32)], t: f32) -> [f32; 3] {
    let total: f32 = palette.iter().map(|p| p.1).sum();
    let mut acc = 0.0;
    for (c, w) in palette {
        acc += w / total;
        if t < acc {
            return *c;
        }
    }
    palette[palette.len() - 1].0
}

/// Moss over low places and patches: (amount 0..1, colour, extra height).
fn moss(u: f32, v: f32, low: f32, s: u32) -> (f32, [f32; 3], f32) {
    let patch = fbm(u, v, 4, 4, 0.6, s ^ 0x55);
    let m = smoothstep(0.5, 0.72, low * 0.75 + patch * 0.6 + 0.12);
    let tuft = fbm(u, v, 96, 2, 0.5, s ^ 0x56);
    let col = ramp(
        &[
            (-0.6, rgb(52, 70, 30)),
            (0.0, rgb(78, 104, 44)),
            (0.6, rgb(112, 138, 60)),
        ],
        tuft + 0.4 * patch,
    );
    (m, col, m * (0.12 + 0.08 * tuft))
}

// ---------------------------------------------------------------- stone

fn stone_px(u: f32, v: f32, s: u32) -> Px {
    let (h0, tone) = rock(u, v, s, 4);
    let cr = cracks(u, v, s ^ 0x100, 5, 0.03, 0.35);
    let base = ramp(
        &[
            (-1.0, rgb(84, 84, 88)),
            (0.0, rgb(124, 124, 126)),
            (1.0, rgb(164, 163, 160)),
        ],
        tone,
    );
    let f = fleck(u, v, s ^ 9, 600.0);
    let k = if f > 0.985 {
        0.72
    } else if f < 0.012 {
        1.18
    } else {
        1.0
    };
    Px::new(
        scale3(base, k * (1.0 - 0.5 * cr)),
        h0 - 0.45 * cr,
        0.2 + 0.12 * (h0 - 0.5),
        DI,
    )
}

pub fn stone(n: usize) -> Mat {
    build(n, 0.035, 0.7, |u, v| stone_px(u, v, 11))
}

/// Granite, diorite, andesite: crystal grains; `polished` = the smooth variant with a bevel.
pub fn grainy(
    n: usize,
    palette: &'static [([f32; 3], f32)],
    cells: i32,
    s: u32,
    polished: bool,
) -> Mat {
    build(n, if polished { 0.012 } else { 0.03 }, 0.6, move |u, v| {
        let wu = u + 0.012 * fbm(u, v, 8, 2, 0.5, s ^ 1);
        let wv = v + 0.012 * fbm(u, v, 8, 2, 0.5, s ^ 2);
        let big = worley(wu, wv, cells, s, 1.0);
        let small = worley(wu, wv, cells * 3, s ^ 3, 1.0);
        let micro = worley(u, v, cells * 9, s ^ 4, 1.0);
        let (h0, tone) = rock(u, v, s, 3);
        // A few large crystals in a mass of small grains.
        let g = if rid(big.id, 7) < 0.28 { big } else { small };
        let mut col = pick(palette, rid(g.id, 1));
        col = scale3(col, 0.9 + 0.16 * rid(micro.id, 2) + 0.06 * tone);
        if polished {
            let bevel = smoothstep(0.0, 0.022, edge_dist(u, v));
            let groove = 1.0 - smoothstep(0.0, 0.004, edge_dist(u, v));
            Px::new(
                scale3(col, 1.0 - 0.35 * groove),
                0.35 + 0.55 * bevel + 0.02 * h0,
                0.74 - 0.3 * groove,
                0.045,
            )
        } else {
            let facet = 0.15 * rid(g.id, 5) + 0.25 * smoothstep(0.0, 0.12, g.f2 - g.f1);
            Px::new(col, 0.55 * h0 + facet, 0.24 + 0.15 * rid(g.id, 6), DI)
        }
    })
}

pub const GRANITE: &[([f32; 3], f32)] = &[
    (rgb(164, 112, 92), 0.42),
    (rgb(194, 142, 120), 0.2),
    (rgb(118, 84, 72), 0.16),
    (rgb(42, 38, 38), 0.12),
    (rgb(226, 214, 206), 0.1),
];
pub const DIORITE: &[([f32; 3], f32)] = &[
    (rgb(224, 224, 220), 0.5),
    (rgb(186, 186, 184), 0.26),
    (rgb(70, 70, 72), 0.16),
    (rgb(34, 34, 36), 0.08),
];
pub const ANDESITE: &[([f32; 3], f32)] = &[
    (rgb(138, 138, 138), 0.4),
    (rgb(118, 118, 120), 0.3),
    (rgb(160, 160, 157), 0.2),
    (rgb(88, 88, 90), 0.1),
];

/// Cobblestone (optionally mossy).
pub fn cobble(n: usize, mossy: bool) -> Mat {
    build(n, 0.06, 0.8, move |u, v| {
        let s = 23;
        let wu = u + 0.03 * fbm(u, v, 4, 3, 0.5, s ^ 1);
        let wv = v + 0.03 * fbm(u, v, 4, 3, 0.5, s ^ 2);
        let w = soft_cells(wu, wv, 6, 6, s, 0.85, 0.06);
        let e = w.edge;
        let dome = smoothstep(0.0, 0.3, e);
        let (rh, tone) = rock(u, v, s ^ (w.id % 61), 6);
        let gap = 1.0 - smoothstep(0.012, 0.045, e);
        let tint = rid(w.id, 2) - 0.5;
        let warm = rid(w.id, 3);
        let stone_col = ramp(
            &[
                (-1.0, rgb(74, 74, 76)),
                (0.0, rgb(118, 116, 113)),
                (1.0, rgb(166, 163, 156)),
            ],
            (tint * 1.3 + tone * 0.45).clamp(-1.0, 1.0),
        );
        let stone_col = mix3(
            stone_col,
            [stone_col[0] * 1.06, stone_col[1], stone_col[2] * 0.92],
            warm,
        );
        let mortar = mix3(
            rgb(62, 58, 52),
            rgb(92, 86, 78),
            0.5 + 0.5 * fbm(u, v, 32, 2, 0.5, s ^ 4),
        );
        let mut col = scale3(mix3(stone_col, mortar, gap), 0.72 + 0.28 * dome);
        let mut h = (dome.powf(0.55) * (0.72 + 0.28 * rid(w.id, 1)) * 0.82 + rh * 0.18 * dome)
            * (1.0 - 0.6 * gap);
        let mut smooth = 0.18 + 0.16 * dome;
        if mossy {
            let (m, mcol, mh) = moss(u, v, 1.0 - h, s ^ 9);
            col = mix3(col, mcol, m);
            h += mh;
            smooth = mix(smooth, 0.08, m);
        }
        Px::new(col, h, smooth, DI)
    })
}

/// Stone bricks: `kind` 0 plain, 1 mossy, 2 cracked, 3 chiseled.
pub fn stone_bricks(n: usize, kind: u32) -> Mat {
    build(n, 0.05, 0.75, move |u, v| {
        let s = 31;
        let (rh, tone) = rock(u, v, s, 6);
        if kind == 3 {
            // Chiseled: a raised frame, a sunken field, a carved ring and boss in the middle.
            let e = edge_dist(u, v);
            let frame = smoothstep(0.004, 0.02, e) * (1.0 - smoothstep(0.1, 0.115, e));
            let field = smoothstep(0.125, 0.14, e);
            let r = ((u - 0.5).powi(2) + (v - 0.5).powi(2)).sqrt();
            let ring = smoothstep(0.2, 0.215, r) * (1.0 - smoothstep(0.27, 0.285, r));
            let boss = 1.0 - smoothstep(0.1, 0.13, r);
            let h =
                0.15 + 0.55 * frame + 0.3 * field + 0.25 * ring * field + 0.35 * boss + 0.06 * rh;
            let col = ramp(
                &[
                    (-1.0, rgb(96, 96, 96)),
                    (0.0, rgb(126, 125, 124)),
                    (1.0, rgb(160, 159, 156)),
                ],
                tone * 0.6 + (h - 0.5) * 0.6,
            );
            return Px::new(scale3(col, 0.75 + 0.3 * h.min(1.0)), h, 0.3, DI);
        }
        let b = bond(u, v, 2, 2, 0.5);
        let jag = 0.003 * fbm(u, v, 48, 2, 0.5, s ^ 2);
        let e = b.edge + jag;
        let mortar = 1.0 - smoothstep(0.005, 0.009, e);
        let chamfer = smoothstep(0.009, 0.03, e);
        let tint = rid(b.id, 1) - 0.5;
        let mut col = ramp(
            &[
                (-1.0, rgb(92, 92, 92)),
                (0.0, rgb(124, 123, 122)),
                (1.0, rgb(160, 158, 155)),
            ],
            (tint * 0.9 + tone * 0.5).clamp(-1.0, 1.0),
        );
        col = mix3(col, rgb(70, 68, 66), mortar);
        let tilt =
            (b.lx - 0.5) * (rid(b.id, 2) - 0.5) * 0.08 + (b.ly - 0.5) * (rid(b.id, 3) - 0.5) * 0.08;
        // Tooled stone: fine grain, flecks and the odd pit.
        let grain = fbm(u, v, 64, 3, 0.5, s ^ 4);
        let pit = worley(u, v, 70, s ^ 5, 1.0);
        let p = if rid(pit.id, 1) < 0.07 {
            1.0 - smoothstep(0.05, 0.22, pit.f1)
        } else {
            0.0
        };
        let f = fleck(u, v, s ^ 6, 500.0);
        let speck = if f > 0.99 {
            0.8
        } else if f < 0.01 {
            1.12
        } else {
            1.0
        };
        let mut h = (0.6 + 0.3 * chamfer + 0.1 * rh + 0.03 * grain - 0.12 * p + tilt)
            * (1.0 - 0.7 * mortar);
        let mut smooth = 0.26 + 0.08 * rh;
        col = scale3(
            col,
            (0.8 + 0.2 * chamfer) * (1.0 + 0.06 * grain - 0.2 * p) * speck,
        );
        if kind == 2 {
            let cr = cracks(u, v, s ^ 0x77, 4, 0.04, 0.55);
            // Chipped corners and edges.
            let chip = smoothstep(0.55, 0.7, fbm(u, v, 12, 3, 0.5, s ^ 8))
                * (1.0 - smoothstep(0.02, 0.06, e));
            h -= 0.4 * cr + 0.3 * chip;
            col = scale3(col, 1.0 - 0.55 * cr - 0.25 * chip);
        }
        if kind == 1 {
            let (m, mcol, mh) = moss(
                u,
                v,
                mortar * 0.9 + (1.0 - chamfer) * 0.4 + (1.0 - h) * 0.3,
                s ^ 9,
            );
            col = mix3(col, mcol, m);
            h += mh;
            smooth = mix(smooth, 0.08, m);
        }
        Px::new(col, h, smooth, DI)
    })
}

/// Smooth stone slab: top (bevelled square) or side (two halves).
pub fn slab(n: usize, side: bool) -> Mat {
    build(n, 0.02, 0.6, move |u, v| {
        let (rh, tone) = rock(u, v, 41, 5);
        let e = if side {
            let lv = wrap(v * 2.0);
            (lv.min(1.0 - lv) * 0.5).min(u.min(1.0 - u))
        } else {
            edge_dist(u, v)
        };
        let groove = 1.0 - smoothstep(0.002, 0.007, e);
        let bevel = smoothstep(0.006, 0.03, e);
        let col = ramp(
            &[
                (-1.0, rgb(150, 150, 150)),
                (0.0, rgb(168, 168, 168)),
                (1.0, rgb(186, 186, 184)),
            ],
            tone * 0.5,
        );
        Px::new(
            scale3(col, (0.82 + 0.18 * bevel) * (1.0 - 0.4 * groove)),
            0.3 + 0.6 * bevel + 0.04 * rh,
            0.42,
            DI,
        )
    })
}

// ---------------------------------------------------------------- ores and minerals

#[derive(Clone, Copy)]
pub struct Ore {
    pub col: [[f32; 3]; 3],
    pub smooth: f32,
    pub f0: f32,
    pub density: f32,
    pub size: f32,
    pub cells: i32,
    pub raised: f32,
    pub glow: f32,
}

fn ore_px(u: f32, v: f32, base: Px, ore: &Ore, s: u32) -> Px {
    let wu = u + 0.03 * fbm(u, v, 6, 3, 0.5, s ^ 1);
    let wv = v + 0.03 * fbm(u, v, 6, 3, 0.5, s ^ 2);
    let c = worley(wu, wv, ore.cells, s, 0.8);
    if rid(c.id, 1) > ore.density {
        return base;
    }
    // A vein: an irregular patch holding a cluster of nuggets, bigger toward its middle.
    let r = ore.size * (0.7 + 0.6 * rid(c.id, 2));
    let ang = c.dy.atan2(c.dx);
    let lump = 1.0
        + 0.12 * (ang * 2.0 + rid(c.id, 3) * TAU).sin()
        + 0.06 * (ang * 5.0 + rid(c.id, 8) * TAU).sin()
        + 0.4 * fbm(u, v, 20, 3, 0.55, s ^ 4);
    let d = c.f1 / (r * lump.max(0.4));
    if d >= 1.25 {
        return base;
    }
    // Mineral staining in the rock around and between the nuggets.
    let stain = (1.0 - smoothstep(0.5, 1.25, d))
        * 0.18
        * (0.5 + fbm(u, v, 16, 3, 0.5, s ^ 3)).clamp(0.0, 1.0);
    let stained = Px {
        c: mix3(base.c, scale3(ore.col[0], 0.85), stain),
        ..base
    };
    if d >= 1.0 {
        return stained;
    }
    let sub = worley(wu, wv, ore.cells * 5, s ^ 7, 1.0);
    let grow = 1.0 - d;
    let rad = 0.16 + 0.34 * grow + 0.1 * rid(sub.id, 3);
    let nd = sub.f1 / rad * (1.0 + 0.25 * fbm(u, v, 60, 2, 0.5, s ^ 5));
    if nd >= 1.0 {
        return stained;
    }
    let facets = worley(u, v, ore.cells * 16, s ^ 9, 1.0);
    let facet = rid(facets.id, 4);
    let grain = fleck(u, v, s ^ 6, 700.0);
    let t = (0.1 + 0.45 * facet + 0.3 * (1.0 - nd) + 0.15 * grain).clamp(0.0, 1.0);
    let col = ramp(
        &[(0.0, ore.col[0]), (0.5, ore.col[1]), (1.0, ore.col[2])],
        t,
    );
    let rim = smoothstep(0.65, 1.0, nd);
    Px {
        c: mix3(col, scale3(stained.c, 0.5), rim * 0.7),
        h: (base.h * 0.5 + ore.raised * (1.0 - nd * nd) + 0.12 * facet + 0.2).min(1.0),
        s: mix(ore.smooth, base.s, rim),
        f0: if rim < 0.5 { ore.f0 } else { base.f0 },
        a: 1.0,
        e: ore.glow * (1.0 - rim) * (0.5 + 0.5 * facet),
    }
}

pub fn ore(n: usize, ore: Ore, s: u32, nether: bool) -> Mat {
    build(n, 0.04, 0.7, move |u, v| {
        let base = if nether {
            netherrack_px(u, v)
        } else {
            stone_px(u, v, 11)
        };
        ore_px(u, v, base, &ore, s)
    })
}

/// A metal block: brushed (iron) or polished (gold) plate with a bevelled border.
pub fn metal_block(n: usize, col: [f32; 3], brushed: bool, rivets: bool) -> Mat {
    build(n, 0.03, 0.4, move |u, v| {
        let s = 51;
        let e = edge_dist(u, v);
        let bevel = smoothstep(0.004, 0.04, e);
        let groove = 1.0 - smoothstep(0.0, 0.004, e);
        let brush = if brushed {
            fbm2(u, v, 2, 192, 3, 0.6, s)
        } else {
            0.4 * fbm(u, v, 16, 3, 0.5, s)
        };
        let scratch = smoothstep(0.965, 0.99, ridged(u, v, 5, 5, 3, s ^ 3))
            * smoothstep(0.1, 0.4, fbm(u, v, 3, 2, 0.5, s ^ 4));
        let dent = worley(u, v, 9, s ^ 5, 1.0);
        let dented = if rid(dent.id, 1) < 0.25 {
            (1.0 - smoothstep(0.0, 0.3, dent.f1)) * 0.06
        } else {
            0.0
        };
        let mut h = 0.35 + 0.55 * bevel + 0.01 * brush - dented;
        if rivets {
            for (cx, cy) in [(0.1, 0.1), (0.9, 0.1), (0.1, 0.9), (0.9, 0.9)] {
                let d = ((u - cx).powi(2) + (v - cy).powi(2)).sqrt();
                h += (1.0 - smoothstep(0.0, 0.024, d)).sqrt() * 0.12;
            }
        }
        let tone = 0.06 * fbm(u, v, 3, 3, 0.5, s ^ 6);
        let shade = (0.82 + 0.18 * bevel) * (1.0 + 0.05 * brush + tone) * (1.0 - 0.45 * groove);
        Px::new(
            scale3(col, shade),
            h,
            (if brushed { 0.66 } else { 0.84 }) + 0.06 * brush - 0.35 * scratch - 0.3 * groove,
            1.0,
        )
    })
}

/// Faceted gem tiles (diamond, emerald).
pub fn gem_block(n: usize, dark: [f32; 3], mid: [f32; 3], light: [f32; 3], f0: f32) -> Mat {
    build(n, 0.04, 0.45, move |u, v| {
        let s = 61;
        let e = edge_dist(u, v);
        let bevel = smoothstep(0.004, 0.05, e);
        let c = worley(u, v, 4, s, 0.9);
        let (a, b) = (rid(c.id, 1) - 0.5, rid(c.id, 2) - 0.5);
        // Flat facets: a plane per cell.
        let plane = 0.6 + (a * c.dx + b * c.dy) * 0.5;
        let edge = 1.0 - smoothstep(0.0, 0.03, c.f2 - c.f1);
        let t = (0.35 + 0.5 * rid(c.id, 3) + 0.25 * (a + b)).clamp(0.0, 1.0);
        let col = ramp(&[(0.0, dark), (0.5, mid), (1.0, light)], t);
        let col = mix3(col, light, edge * 0.5);
        Px::new(
            scale3(col, 0.8 + 0.2 * bevel),
            (0.3 + 0.4 * bevel + 0.3 * plane * bevel).min(1.0),
            0.92 - 0.2 * (1.0 - bevel),
            f0,
        )
    })
}

pub fn lapis_block(n: usize) -> Mat {
    build(n, 0.02, 0.5, |u, v| {
        let s = 71;
        let (h0, tone) = rock(u, v, s, 3);
        let mut col = ramp(
            &[
                (-1.0, rgb(22, 40, 110)),
                (0.0, rgb(36, 64, 160)),
                (1.0, rgb(64, 100, 200)),
            ],
            tone,
        );
        let vein = smoothstep(0.9, 0.97, ridged(u, v, 3, 3, 4, s ^ 2));
        col = mix3(col, rgb(205, 210, 220), vein * 0.8);
        let f = fleck(u, v, s ^ 3, 380.0);
        let pyrite = f > 0.985;
        if pyrite {
            col = rgb(214, 180, 90);
        }
        let bevel = smoothstep(0.004, 0.03, edge_dist(u, v));
        Px::new(
            scale3(col, 0.85 + 0.15 * bevel),
            0.3 + 0.5 * bevel + 0.08 * h0,
            if pyrite { 0.7 } else { 0.55 },
            if pyrite { 1.0 } else { DI },
        )
    })
}

/// Crystalline (redstone block) or chunky (coal block) mineral blocks.
pub fn crystal_block(n: usize, dark: [f32; 3], light: [f32; 3], cells: i32, smooth: f32) -> Mat {
    build(n, 0.04, 0.6, move |u, v| {
        let s = 81;
        let c = worley(u, v, cells, s, 1.0);
        let fine = worley(u, v, cells * 4, s ^ 1, 1.0);
        let dome = smoothstep(0.0, 0.3, c.f2 - c.f1);
        let t = (0.3 * rid(c.id, 1) + 0.5 * rid(fine.id, 2) + 0.2 * dome).clamp(0.0, 1.0);
        let bevel = smoothstep(0.004, 0.03, edge_dist(u, v));
        Px::new(
            scale3(mix3(dark, light, t), 0.8 + 0.2 * bevel),
            (0.2 + 0.5 * dome + 0.2 * rid(fine.id, 3)) * (0.5 + 0.5 * bevel),
            smooth * (0.7 + 0.3 * rid(fine.id, 4)),
            DI,
        )
    })
}

pub fn obsidian(n: usize) -> Mat {
    build(n, 0.03, 0.5, |u, v| {
        let s = 91;
        let c = worley(u, v, 5, s, 1.0);
        // Conchoidal ripples around each fracture centre.
        let ripple = (c.f1 * 26.0 + rid(c.id, 1) * TAU).sin() * 0.5 + 0.5;
        let plane = (rid(c.id, 2) - 0.5) * c.dx + (rid(c.id, 3) - 0.5) * c.dy;
        let edge = 1.0 - smoothstep(0.0, 0.025, c.f2 - c.f1);
        let tone = fbm(u, v, 4, 4, 0.5, s ^ 4);
        let col = ramp(
            &[
                (-1.0, rgb(10, 8, 16)),
                (0.0, rgb(20, 15, 32)),
                (1.0, rgb(52, 36, 76)),
            ],
            tone + 0.6 * (rid(c.id, 4) - 0.5),
        );
        Px::new(
            mix3(col, rgb(70, 56, 96), edge * 0.4),
            0.5 + 0.25 * plane + 0.04 * ripple - 0.2 * edge,
            0.9 - 0.3 * edge,
            0.05,
        )
    })
}

pub fn bedrock(n: usize) -> Mat {
    build(n, 0.08, 0.9, |u, v| {
        let s = 101;
        let (h0, tone) = rock(u, v, s, 3);
        let c = worley(u, v, 7, s ^ 1, 1.0);
        let pit = if rid(c.id, 1) < 0.35 {
            1.0 - smoothstep(
                0.05,
                0.15 + 0.35 * rid(c.id, 2),
                c.f1 * (1.0 + 0.5 * fbm(u, v, 24, 2, 0.5, s ^ 2)),
            )
        } else {
            0.0
        };
        let h = h0 * 0.7 + 0.3 - 0.6 * pit;
        let col = ramp(
            &[
                (0.0, rgb(28, 28, 28)),
                (0.45, rgb(72, 72, 72)),
                (1.0, rgb(132, 132, 130)),
            ],
            (0.5 + tone * 0.35 + (h - 0.5) * 0.6).clamp(0.0, 1.0),
        );
        Px::new(col, h, 0.15, DI)
    })
}

fn netherrack_px(u: f32, v: f32) -> Px {
    let s = 111;
    let (h0, tone) = rock(u, v, s, 4);
    let c = worley(u, v, 26, s ^ 1, 1.0);
    let pit = if rid(c.id, 1) < 0.35 {
        1.0 - smoothstep(0.05, 0.35, c.f1)
    } else {
        0.0
    };
    let col = ramp(
        &[
            (-1.0, rgb(78, 28, 30)),
            (0.0, rgb(112, 46, 44)),
            (1.0, rgb(150, 70, 62)),
        ],
        tone - pit * 0.8,
    );
    Px::new(col, h0 * 0.8 + 0.2 - 0.5 * pit, 0.12, DI)
}

pub fn netherrack(n: usize) -> Mat {
    build(n, 0.05, 0.8, netherrack_px)
}

pub fn end_stone(n: usize) -> Mat {
    build(n, 0.04, 0.8, |u, v| {
        let s = 121;
        let (h0, tone) = rock(u, v, s, 4);
        let c = worley(u, v, 20, s ^ 1, 1.0);
        let pit = if rid(c.id, 1) < 0.4 {
            1.0 - smoothstep(0.05, 0.4, c.f1)
        } else {
            0.0
        };
        let col = ramp(
            &[
                (-1.0, rgb(196, 198, 140)),
                (0.0, rgb(222, 224, 166)),
                (1.0, rgb(238, 240, 196)),
            ],
            tone - pit * 0.7,
        );
        Px::new(col, h0 * 0.8 + 0.2 - 0.45 * pit, 0.18, DI)
    })
}

pub fn glowstone(n: usize) -> Mat {
    build(n, 0.04, 0.4, |u, v| {
        let s = 131;
        let c = worley(u, v, 7, s, 1.0);
        let fine = worley(u, v, 28, s ^ 1, 1.0);
        let core = 1.0 - smoothstep(0.0, 0.55, c.f1);
        let edge = 1.0 - smoothstep(0.0, 0.05, c.f2 - c.f1);
        let t = (core * 0.7 + 0.3 * rid(fine.id, 2) - edge * 0.5).clamp(0.0, 1.0);
        let col = ramp(
            &[
                (0.0, rgb(120, 76, 30)),
                (0.4, rgb(206, 150, 64)),
                (0.75, rgb(250, 214, 130)),
                (1.0, rgb(255, 246, 210)),
            ],
            t,
        );
        let mut p = Px::new(col, 0.3 + 0.5 * core + 0.2 * rid(fine.id, 3), 0.55, DI);
        p.e = t;
        p
    })
}

pub fn soul_sand(n: usize) -> Mat {
    build(n, 0.05, 0.8, |u, v| {
        let s = 141;
        let lump = worley(u, v, 18, s, 1.0);
        let dome = smoothstep(0.0, 0.4, lump.f2 - lump.f1);
        let grain = fleck(u, v, s ^ 1, 420.0);
        let tone = fbm(u, v, 6, 4, 0.5, s ^ 2);
        let col = ramp(
            &[
                (-1.0, rgb(52, 38, 30)),
                (0.0, rgb(84, 64, 51)),
                (1.0, rgb(116, 92, 74)),
            ],
            tone + 0.4 * (dome - 0.5) + 0.3 * (grain - 0.5),
        );
        Px::new(col, 0.3 + 0.5 * dome + 0.1 * grain, 0.08, DI)
    })
}

// ---------------------------------------------------------------- earth

fn dirt_px(u: f32, v: f32, s: u32, pebbles: f32) -> Px {
    let soil = fbm(u, v, 6, 6, 0.6, s);
    // Crumbs of soil, gathered into bigger clods.
    let crumb = soft_cells(u, v, 64, 64, s ^ 1, 1.0, 0.08);
    let cr = smoothstep(0.0, 0.3, crumb.edge);
    let clod = soft_cells(u, v, 12, 12, s ^ 4, 1.0, 0.1);
    let cl = smoothstep(0.0, 0.35, clod.edge);
    let mut col = ramp(
        &[
            (-1.0, rgb(66, 46, 30)),
            (0.0, rgb(112, 80, 54)),
            (1.0, rgb(146, 108, 76)),
        ],
        soil * 1.2
            + 0.2 * (rid(crumb.id, 1) - 0.5)
            + 0.2 * (cl - 0.5)
            + 0.05 * (cr - 0.5)
            + 0.12 * fbm(u, v, 128, 2, 0.5, s ^ 5),
    );
    let mut h = 0.3 + 0.2 * soil + 0.05 * cr + 0.25 * cl + 0.04 * fbm(u, v, 128, 2, 0.5, s ^ 5);
    let mut smooth = 0.1;
    let mut pebble = 0.0f32;
    let mut pcol = [0.0; 3];
    scatter(u, v, 22, s ^ 2, 1, |x, y, id| {
        if rid(id, 1) > pebbles {
            return;
        }
        let r = 0.12 + 0.2 * rid(id, 2);
        let a = y.atan2(x);
        let wobble = 1.0
            + 0.1 * (a * 2.0 + rid(id, 6) * TAU).sin()
            + 0.05 * (a * 5.0 + rid(id, 7) * TAU).sin();
        let d = (x * x * (0.7 + 0.6 * rid(id, 3)) + y * y).sqrt() / (r * wobble);
        if d < 1.0 && 1.0 - d > pebble {
            pebble = 1.0 - d;
            pcol = pick(
                &[
                    (rgb(120, 116, 108), 0.4),
                    (rgb(90, 84, 76), 0.3),
                    (rgb(150, 140, 124), 0.3),
                ],
                rid(id, 4),
            );
        }
    });
    if pebble > 0.0 {
        // Half buried: dusted with soil, flat-topped.
        let k = smoothstep(0.0, 0.2, pebble);
        let stone = mix3(scale3(pcol, 0.75 + 0.25 * pebble), col, 0.3);
        col = mix3(col, stone, k);
        h = mix(h, 0.5 + 0.3 * pebble.sqrt(), k);
        smooth = mix(smooth, 0.22, k);
    }
    let speck = fleck(u, v, s ^ 3, 520.0);
    if speck > 0.99 {
        col = scale3(col, 0.7);
    }
    Px::new(col, h, smooth, DI)
}

pub fn dirt(n: usize, coarse: bool) -> Mat {
    build(n, 0.04, 0.8, move |u, v| {
        dirt_px(u, v, 151, if coarse { 0.6 } else { 0.15 })
    })
}

/// Grass blades from above, greyscale (vanilla tints it by biome).
fn grass_top_px(u: f32, v: f32, s: u32) -> Px {
    let clumps = fbm(u, v, 5, 3, 0.5, s ^ 9);
    let mut best = -1.0f32;
    let mut val = 0.28 + 0.06 * fbm(u, v, 64, 2, 0.5, s ^ 8);
    let mut warm = 0.0;
    let mut h = 0.1;
    for layer in 0..4u32 {
        let cells = 36 + layer as i32 * 12;
        // Blades reach up to 1.7 cells from their point: look two cells out.
        scatter(u, v, cells, s.wrapping_add(layer * 977), 2, |x, y, id| {
            let ang = rid(id, 1) * TAU;
            let (sa, ca) = ang.sin_cos();
            let len = 0.9 + 0.8 * rid(id, 2);
            let along = (x * ca + y * sa) / len;
            let across = -x * sa + y * ca;
            if along.abs() >= 1.0 {
                return;
            }
            let width = 0.09 * (1.0 - along * along).max(0.0).sqrt() * (0.7 + 0.6 * rid(id, 3));
            if across.abs() >= width {
                return;
            }
            let z = layer as f32 + rid(id, 4);
            if z > best {
                best = z;
                let midrib = 1.0 - (across.abs() / width);
                val = 0.42 + 0.3 * rid(id, 5) + 0.1 * layer as f32 / 3.0 + 0.08 * midrib;
                warm = if rid(id, 6) < 0.03 { 1.0 } else { 0.0 };
                h = 0.3 + 0.17 * layer as f32 + 0.1 * midrib;
            }
        });
    }
    let v_ = (val * (1.0 + 0.25 * clumps)).clamp(0.0, 1.0);
    let c = mix3([v_, v_, v_], [v_ * 1.05, v_ * 1.0, v_ * 0.72], warm);
    Px::new(c, h.min(1.0), 0.2, DI)
}

pub fn grass_top(n: usize) -> Mat {
    build(n, 0.03, 0.7, |u, v| grass_top_px(u, v, 161))
}

/// How far the grass hangs down a block's side at `u` (0..1 of the height), and where its
/// blades end.
fn fringe(u: f32, v: f32, s: u32) -> f32 {
    let base = 0.1 + 0.05 * fbm(u, 0.0, 6, 3, 0.5, s);
    let col = (u * 96.0) as i32;
    let blade = rnd(col, 0, s ^ 1);
    let lx = u * 96.0 - col as f32;
    let len = base + 0.1 * blade * blade;
    let taper = 1.0 - ((lx - 0.5).abs() * 2.0).powf(2.0);
    // 1 inside the grass, 0 below (soft over a texel or two).
    let reach = base.max(len * taper);
    1.0 - smoothstep(reach - 0.004, reach, v)
}

/// `kind` 0 grass side (green fringe), 1 its greyscale overlay (alpha), 2 snowy side,
/// 3 mycelium side, 4 podzol side.
pub fn earth_side(n: usize, kind: u32) -> Mat {
    build(n, 0.04, 0.8, move |u, v| {
        let s = 171;
        let g = fringe(u, v, s);
        let blade = fbm2(u, v, 96, 4, 2, 0.5, s ^ 3);
        if kind == 1 {
            let val = (0.55 + 0.15 * blade).clamp(0.0, 1.0);
            let mut p = Px::new([val, val, val], 0.6 + 0.1 * blade, 0.2, DI);
            p.a = if g > 0.5 { 1.0 } else { 0.0 };
            return p;
        }
        let mut p = dirt_px(u, v, 151, 0.15);
        let top = match kind {
            0 => ramp(&[(-1.0, rgb(70, 110, 40)), (1.0, rgb(126, 176, 72))], blade),
            2 => scale3(rgb(244, 250, 252), 0.92 + 0.08 * blade),
            3 => ramp(&[(-1.0, rgb(98, 82, 98)), (1.0, rgb(140, 120, 138))], blade),
            _ => ramp(&[(-1.0, rgb(78, 52, 24)), (1.0, rgb(118, 84, 42))], blade),
        };
        let g = if kind == 2 {
            1.0 - smoothstep(
                0.1 + 0.04 * fbm(u, 0.0, 8, 2, 0.5, s),
                0.13 + 0.04 * fbm(u, 0.0, 8, 2, 0.5, s),
                v,
            )
        } else {
            g
        };
        p.c = mix3(p.c, top, g);
        p.h = mix(p.h, 0.75 + 0.1 * blade, g);
        p.s = mix(p.s, if kind == 2 { 0.35 } else { 0.15 }, g);
        p
    })
}

/// Mycelium (purple fuzz) or podzol (needle litter) from above.
pub fn litter_top(n: usize, mycelium: bool) -> Mat {
    build(n, 0.03, 0.7, move |u, v| {
        let s = 181;
        let fuzz = fbm(u, v, 48, 4, 0.6, s);
        if mycelium {
            let col = ramp(
                &[
                    (-1.0, rgb(90, 76, 92)),
                    (0.0, rgb(116, 98, 116)),
                    (1.0, rgb(150, 132, 146)),
                ],
                fuzz * 1.4,
            );
            let spore = fleck(u, v, s ^ 1, 300.0) > 0.985;
            return Px::new(
                if spore { rgb(200, 190, 200) } else { col },
                0.5 + 0.2 * fuzz,
                0.1,
                DI,
            );
        }
        let mut best = 0.0f32;
        let mut col = ramp(&[(-1.0, rgb(60, 40, 20)), (1.0, rgb(100, 72, 36))], fuzz);
        let mut h = 0.3 + 0.1 * fuzz;
        scatter(u, v, 40, s ^ 2, 1, |x, y, id| {
            let (sa, ca) = (rid(id, 1) * TAU).sin_cos();
            let along = (x * ca + y * sa) / 0.9;
            let across = (-x * sa + y * ca).abs();
            if along.abs() < 1.0 && across < 0.035 && rid(id, 2) + 0.5 > best {
                best = rid(id, 2) + 0.5;
                col = ramp(
                    &[(0.0, rgb(92, 60, 26)), (1.0, rgb(150, 104, 52))],
                    rid(id, 3),
                );
                h = 0.6;
            }
        });
        Px::new(col, h, 0.12, DI)
    })
}

pub fn sand(n: usize, red: bool) -> Mat {
    build(n, 0.015, 0.6, move |u, v| {
        let s = 191;
        let grain = fleck(u, v, s, 460.0);
        let ripple = (TAU * (v * 5.0 + 0.35 * fbm(u, v, 3, 3, 0.5, s ^ 1))).sin();
        let tone = fbm(u, v, 5, 4, 0.5, s ^ 2);
        let (a, b, c) = if red {
            (rgb(160, 84, 30), rgb(190, 104, 40), rgb(214, 128, 60))
        } else {
            (rgb(196, 184, 138), rgb(220, 208, 160), rgb(236, 228, 188))
        };
        let mut col = ramp(&[(-1.0, a), (0.0, b), (1.0, c)], tone + 0.6 * (grain - 0.5));
        if grain > 0.992 {
            col = scale3(col, 0.6);
        }
        Px::new(
            col,
            0.5 + 0.15 * ripple + 0.15 * grain,
            0.12 + 0.2 * (grain > 0.97) as u8 as f32,
            DI,
        )
    })
}

pub fn gravel(n: usize) -> Mat {
    build(n, 0.06, 0.85, |u, v| {
        let s: u32 = 201;
        let mut best = 0.0f32;
        let mut col = rgb(50, 46, 42);
        let mut h = 0.1;
        let mut smooth = 0.1;
        for layer in 0..2u32 {
            scatter(
                u,
                v,
                13 + layer as i32 * 5,
                s.wrapping_add(layer * 31),
                1,
                |x, y, id| {
                    let r = 0.45 + 0.35 * rid(id, 1);
                    let (sa, ca) = (rid(id, 2) * PI).sin_cos();
                    let a = (x * ca + y * sa) / (r * (0.8 + 0.4 * rid(id, 3)));
                    let b = (-x * sa + y * ca) / r;
                    let d = (a * a + b * b).sqrt();
                    if d >= 1.0 {
                        return;
                    }
                    let top = (1.0 - d * d).sqrt() * (0.7 + 0.3 * rid(id, 4)) + layer as f32 * 0.1;
                    if top > best {
                        best = top;
                        let pc = pick(
                            &[
                                (rgb(130, 126, 122), 0.35),
                                (rgb(100, 96, 92), 0.25),
                                (rgb(150, 132, 110), 0.15),
                                (rgb(70, 68, 66), 0.15),
                                (rgb(176, 170, 162), 0.1),
                            ],
                            rid(id, 5),
                        );
                        col = scale3(pc, 0.7 + 0.3 * (1.0 - d));
                        h = top;
                        smooth = 0.2 + 0.3 * rid(id, 6);
                    }
                },
            );
        }
        Px::new(col, h, smooth, DI)
    })
}

pub fn clay(n: usize) -> Mat {
    build(n, 0.015, 0.6, |u, v| {
        let s = 211;
        let tone = fbm(u, v, 4, 5, 0.55, s);
        let pore = worley(u, v, 60, s ^ 1, 1.0);
        let p = if rid(pore.id, 1) < 0.2 {
            1.0 - smoothstep(0.0, 0.2, pore.f1)
        } else {
            0.0
        };
        let col = ramp(
            &[
                (-1.0, rgb(140, 146, 158)),
                (0.0, rgb(160, 166, 178)),
                (1.0, rgb(180, 186, 196)),
            ],
            tone,
        );
        Px::new(
            scale3(col, 1.0 - 0.25 * p),
            0.5 + 0.2 * tone - 0.3 * p,
            0.38,
            DI,
        )
    })
}

/// Terracotta, tinted toward `target` (vanilla's average for that colour).
pub fn terracotta(n: usize, target: [f32; 3], s: u32) -> Mat {
    build(n, 0.015, 0.6, move |u, v| {
        let tone = fbm(u, v, 4, 5, 0.55, s);
        let band = fbm2(u, v, 1, 10, 3, 0.5, s ^ 1);
        let pore = worley(u, v, 70, s ^ 2, 1.0);
        let p = if rid(pore.id, 1) < 0.15 {
            1.0 - smoothstep(0.0, 0.2, pore.f1)
        } else {
            0.0
        };
        let grain = fleck(u, v, s ^ 3, 400.0) - 0.5;
        let k = 1.0 + 0.16 * tone + 0.08 * band - 0.2 * p + 0.05 * grain;
        Px::new(scale3(target, k), 0.5 + 0.15 * tone - 0.3 * p, 0.25, DI)
    })
}

/// Knitted wool, tinted toward `target`.
pub fn wool(n: usize, target: [f32; 3], s: u32) -> Mat {
    build(n, 0.02, 0.7, move |u, v| {
        let rows = 16.0;
        let cols = 16.0;
        let fy = v * rows;
        let fx = u * cols;
        let ly = fy - fy.floor();
        let lx = fx - fx.floor();
        // A stitch: two slanted loops making a V.
        let loop_h = |cx: f32, ang: f32| {
            let (sa, ca) = ang.sin_cos();
            let x = lx - cx;
            let y = ly - 0.5;
            let a = (x * ca + y * sa) / 0.2;
            let b = (-x * sa + y * ca) / 0.52;
            (1.0 - (a * a + b * b)).max(0.0).sqrt()
        };
        let h = loop_h(0.28, -0.42).max(loop_h(0.72, 0.42));
        let fuzz = fbm(u, v, 128, 3, 0.6, s);
        let fibre = fbm2(u, v, 40, 160, 2, 0.5, s ^ 1);
        let k = 0.62 + 0.42 * h + 0.08 * fuzz + 0.05 * fibre;
        Px::new(scale3(target, k), 0.25 + 0.6 * h + 0.1 * fuzz, 0.06, DI)
    })
}

// ---------------------------------------------------------------- sandstone, quartz

/// `face` 0 side (strata), 1 top, 2 bottom, 3 carved, 4 smooth.
pub fn sandstone(n: usize, face: u32, red: bool) -> Mat {
    build(n, 0.03, 0.75, move |u, v| {
        let s = if red { 223 } else { 221 };
        let (a, b, c) = if red {
            (rgb(150, 74, 28), rgb(184, 98, 40), rgb(208, 124, 62))
        } else {
            (rgb(196, 180, 128), rgb(218, 204, 156), rgb(234, 224, 184))
        };
        let grain = fleck(u, v, s, 400.0);
        let (h0, tone) = rock(u, v, s ^ 5, 4);
        match face {
            0 | 3 | 4 => {
                let strata = fbm2(u, v, 2, 12, 3, 0.5, s ^ 1);
                let layer = wrap(v * 6.0 + 0.6 * fbm2(u, v, 2, 3, 3, 0.5, s ^ 2));
                let ledge = smoothstep(0.85, 0.95, layer);
                let mut col = ramp(
                    &[(-1.0, a), (0.0, b), (1.0, c)],
                    strata * 1.2 + 0.3 * tone + 0.4 * (grain - 0.5),
                );
                let mut h = 0.5 + 0.2 * strata + 0.1 * h0 - 0.15 * ledge;
                if face == 3 || face == 4 {
                    // Carved band / smooth face with a bevelled frame.
                    let e = edge_dist(u, v);
                    let frame = smoothstep(0.005, 0.03, e);
                    col = ramp(
                        &[(-1.0, a), (0.0, b), (1.0, c)],
                        0.3 * tone + 0.2 * (grain - 0.5),
                    );
                    h = 0.3 + 0.5 * frame + 0.05 * h0;
                    if face == 3 {
                        let band = v > 0.18 && v < 0.82;
                        let r = ((u - 0.5).powi(2) + (v - 0.5).powi(2)).sqrt();
                        let motif = smoothstep(0.17, 0.19, r) * (1.0 - smoothstep(0.23, 0.25, r))
                            + (1.0 - smoothstep(0.06, 0.08, r));
                        if band {
                            h -= 0.2 - 0.2 * motif;
                            col = scale3(col, 0.88 + 0.12 * motif);
                        }
                        let rule = (1.0 - smoothstep(0.0, 0.01, (v - 0.18).abs()))
                            + (1.0 - smoothstep(0.0, 0.01, (v - 0.82).abs()));
                        h -= 0.25 * rule;
                        col = scale3(col, 1.0 - 0.3 * rule);
                    }
                    col = scale3(col, 0.85 + 0.15 * frame);
                } else {
                    col = scale3(col, 1.0 - 0.25 * ledge);
                }
                Px::new(col, h, 0.18, DI)
            }
            1 => {
                let col = ramp(
                    &[(-1.0, a), (0.0, b), (1.0, c)],
                    0.5 * tone + 0.5 * (grain - 0.5),
                );
                Px::new(col, 0.5 + 0.1 * h0 + 0.1 * grain, 0.16, DI)
            }
            _ => {
                let pit = worley(u, v, 24, s ^ 3, 1.0);
                let p = if rid(pit.id, 1) < 0.3 {
                    1.0 - smoothstep(0.0, 0.3, pit.f1)
                } else {
                    0.0
                };
                let col = ramp(
                    &[(-1.0, a), (0.0, b), (1.0, c)],
                    tone - 0.6 * p + 0.3 * (grain - 0.5),
                );
                Px::new(scale3(col, 0.95), 0.6 * h0 + 0.3 - 0.4 * p, 0.14, DI)
            }
        }
    })
}

/// Quartz: `face` 0 side/top/bottom (marble with a faint frame), 1 chiseled side,
/// 2 chiseled top, 3 pillar side (flutes), 4 pillar top.
pub fn quartz(n: usize, face: u32) -> Mat {
    build(n, 0.02, 0.5, move |u, v| {
        let s = 231;
        let tone = fbm(u, v, 3, 5, 0.55, s);
        let vein = smoothstep(0.88, 0.97, ridged(u + 0.1 * tone, v, 2, 2, 5, s ^ 1));
        let mut col = mix3(rgb(236, 232, 226), rgb(212, 208, 204), 0.5 + 0.5 * tone);
        col = mix3(col, rgb(184, 180, 178), vein * 0.45);
        let e = edge_dist(u, v);
        let frame = smoothstep(0.004, 0.02, e);
        let mut h = 0.4 + 0.5 * frame;
        match face {
            1 => {
                let inner = smoothstep(0.09, 0.1, e);
                let ring = {
                    let d = (u - 0.5).abs().max((v - 0.5).abs());
                    smoothstep(0.2, 0.21, d) * (1.0 - smoothstep(0.26, 0.27, d))
                };
                h = 0.3 + 0.4 * frame + 0.2 * inner - 0.15 * (inner * (1.0 - ring)) + 0.15 * ring;
            }
            2 => {
                let r = ((u - 0.5).powi(2) + (v - 0.5).powi(2)).sqrt();
                let rings = (r * 40.0 * PI).cos() * 0.5 + 0.5;
                h = 0.3 + 0.4 * frame + 0.15 * rings * smoothstep(0.42, 0.38, r);
            }
            3 => {
                let flute = (u * 8.0 * TAU).cos() * 0.5 + 0.5;
                h = 0.35 + 0.45 * flute.powf(0.4);
                col = scale3(col, 0.85 + 0.15 * flute.powf(0.4));
            }
            4 => {
                let r = ((u - 0.5).powi(2) + (v - 0.5).powi(2)).sqrt();
                let ring = smoothstep(0.38, 0.39, r) * (1.0 - smoothstep(0.42, 0.43, r));
                h = 0.4 + 0.4 * frame - 0.2 * ring;
            }
            _ => {}
        }
        Px::new(
            scale3(col, 0.86 + 0.14 * frame),
            h,
            0.74 - 0.2 * vein,
            0.045,
        )
    })
}

pub fn snow(n: usize) -> Mat {
    build(n, 0.02, 0.4, |u, v| {
        let s = 241;
        let tone = fbm(u, v, 5, 5, 0.55, s);
        let sparkle = fleck(u, v, s ^ 1, 500.0) > 0.993;
        let col = mix3(rgb(232, 240, 246), rgb(250, 252, 255), 0.5 + 0.5 * tone);
        Px::new(
            col,
            0.5 + 0.25 * tone,
            if sparkle { 0.95 } else { 0.32 },
            0.02,
        )
    })
}

/// Ice (translucent) or packed ice (opaque, more cracks).
pub fn ice(n: usize, packed: bool) -> Mat {
    build(n, 0.02, 0.3, move |u, v| {
        let s = 251;
        let cr = cracks(u, v, s, 4, 0.02, if packed { 0.8 } else { 0.5 });
        let fine = cracks(u, v, s ^ 9, 11, 0.015, 0.4);
        let tone = fbm(u, v, 3, 4, 0.5, s ^ 1);
        let mut col = if packed {
            mix3(rgb(150, 182, 236), rgb(186, 210, 248), 0.5 + 0.5 * tone)
        } else {
            mix3(rgb(116, 166, 250), rgb(156, 196, 255), 0.5 + 0.5 * tone)
        };
        col = mix3(col, rgb(236, 244, 255), (cr + fine * 0.6).min(1.0) * 0.7);
        let mut p = Px::new(col, 0.6 - 0.2 * cr - 0.1 * fine, 0.94 - 0.4 * cr, 0.02);
        if !packed {
            p.a = 0.62;
        }
        p
    })
}

// ---------------------------------------------------------------- wood

#[derive(Clone, Copy)]
pub struct Wood {
    pub dark: [f32; 3],
    pub mid: [f32; 3],
    pub light: [f32; 3],
    pub bark_dark: [f32; 3],
    pub bark_light: [f32; 3],
    pub birch: bool,
}

/// The dark latewood of a growth ring, by phase in the year (0..1): darkening through the summer,
/// then a quick change to next spring's light earlywood.
fn latewood(t: f32) -> f32 {
    smoothstep(0.45, 0.9, t) * (1.0 - smoothstep(0.93, 1.0, t))
}

pub fn planks(n: usize, w: Wood, s: u32) -> Mat {
    build(n, 0.03, 0.7, move |u, v| {
        let boards = 4.0;
        let fy = v * boards;
        let row = fy.floor() as i32;
        let lv = fy - row as f32;
        let seam = rnd(row, 1, s);
        let du = wrap(u - seam);
        let tone = rnd(row, 2, s) - 0.5;
        // Growth rings seen edge-on: stripes along the board, wandering.
        let wander = fbm2(du, lv, 2, 1, 4, 0.5, s.wrapping_add(row as u32 * 17));
        let rings = wrap((lv * 2.2 + 0.5 * wander) * 8.0);
        let late = latewood(rings);
        let fibres = fbm2(u, v, 3, 160, 3, 0.55, s ^ 3);
        let pores = fbm2(u, v, 8, 420, 2, 0.5, s ^ 4);
        let mut col = ramp(
            &[(0.0, w.light), (0.5, w.mid), (1.0, w.dark)],
            (0.38 + 0.3 * late + 0.3 * fibres + 0.12 * pores + tone * 0.5).clamp(0.0, 1.0),
        );
        let edge = lv.min(1.0 - lv) / boards;
        let gap = 1.0 - smoothstep(0.002, 0.005, edge);
        let seam_d = du.min(1.0 - du);
        let seam_gap = 1.0 - smoothstep(0.0015, 0.004, seam_d);
        let end_grain = 1.0 - smoothstep(0.0, 0.02, seam_d);
        let mut nail = 0.0f32;
        for side in [0.012f32, -0.012] {
            for nv in [0.3f32, 0.7] {
                let d = ((wrap(u - seam - side + 0.5) - 0.5).powi(2)
                    + ((lv - nv) / boards).powi(2))
                .sqrt();
                nail = nail.max(1.0 - smoothstep(0.0025, 0.0045, d));
            }
        }
        col = scale3(
            col,
            (1.0 - 0.6 * gap)
                * (1.0 - 0.6 * seam_gap)
                * (1.0 - 0.12 * end_grain)
                * (1.0 - 0.6 * nail),
        );
        let bulge = (lv * PI).sin().powf(0.3);
        Px::new(
            col,
            (0.55 + 0.25 * bulge + 0.05 * fibres + 0.02 * pores - 0.02 * late)
                * (1.0 - 0.8 * gap.max(seam_gap))
                - 0.2 * nail,
            0.32 + 0.08 * fibres - 0.2 * gap,
            DI,
        )
    })
}

pub fn bark(n: usize, w: Wood, s: u32) -> Mat {
    build(n, 0.07, 0.85, move |u, v| {
        let wu = u + 0.025 * fbm(u, v, 2, 3, 0.5, s ^ 1);
        if w.birch {
            let tone = fbm(u, v, 4, 4, 0.5, s ^ 2);
            // Thin horizontal lenticels and the odd dark patch.
            let mark = smoothstep(0.68, 0.72, 0.5 + 0.5 * fbm2(u, v, 4, 40, 3, 0.5, s ^ 3));
            let patch = smoothstep(0.74, 0.8, 0.5 + 0.5 * fbm(u, v, 3, 4, 0.55, s ^ 4));
            let peel = smoothstep(0.6, 0.66, 0.5 + 0.5 * fbm2(u, v, 6, 30, 2, 0.5, s ^ 5));
            let mut col = mix3(w.bark_light, scale3(w.bark_light, 0.88), 0.5 + 0.5 * tone);
            col = mix3(col, w.bark_dark, mark.max(patch));
            col = mix3(col, rgb(200, 170, 140), peel * 0.4);
            return Px::new(
                col,
                0.5 - 0.25 * mark - 0.3 * patch + 0.1 * peel + 0.05 * tone,
                0.25,
                DI,
            );
        }
        // Plates of bark, long and narrow, split by deep furrows; fibres and fine cracks on them.
        let c = soft_cells(wu, v, 12, 3, s, 1.0, 0.04);
        let plate = smoothstep(0.0, 0.3, c.edge);
        let fib = fbm2(u, v, 64, 4, 3, 0.55, s ^ 7);
        let rough = fbm(u, v, 20, 3, 0.5, s ^ 6);
        let split = smoothstep(0.86, 0.98, ridged(wu, v, 14, 3, 2, s ^ 8)) * plate;
        let h =
            (0.1 + 0.55 * plate.powf(0.5) + 0.16 * fib + 0.08 * rough + 0.1 * (rid(c.id, 1) - 0.5)
                - 0.06 * split)
                .clamp(0.0, 1.0);
        let col = mix3(
            w.bark_dark,
            w.bark_light,
            (h * 0.9 + 0.15 * rough + 0.1 * (rid(c.id, 2) - 0.5)).clamp(0.0, 1.0),
        );
        Px::new(col, h, 0.14, DI)
    })
}

pub fn log_top(n: usize, w: Wood, s: u32) -> Mat {
    build(n, 0.03, 0.7, move |u, v| {
        let dx = u - 0.5;
        let dy = v - 0.5;
        let r = (dx * dx + dy * dy).sqrt();
        let sq = dx.abs().max(dy.abs());
        let warp = 0.02 * fbm(u, v, 4, 3, 0.5, s);
        let rr = r + warp;
        // Rings of uneven width: growth varies year to year.
        let rings = wrap(rr * 32.0 + 2.5 * fbm2(rr, 0.37, 6, 1, 3, 0.5, s ^ 8));
        let late = latewood(rings);
        let saw = fbm2(u, v, 2, 120, 2, 0.5, s ^ 1);
        let ang = dy.atan2(dx);
        // A few drying checks running out from the middle, of random length.
        let fa = wrap(ang / TAU) * 9.0;
        let sec = fa.floor() as i32;
        let crack = if rnd(sec, 0, s ^ 9) < 0.35 {
            let reach = 0.12 + 0.25 * rnd(sec, 2, s);
            let wob = 0.03 * fbm(u, v, 10, 2, 0.5, s ^ 2);
            let off = (fa - sec as f32 - 0.5 - 0.3 * (rnd(sec, 1, s) - 0.5) + wob) / 9.0 * TAU * r;
            let width = 0.0006 + 0.005 * (1.0 - r / reach).max(0.0);
            (1.0 - smoothstep(0.0, width, off.abs()))
                * smoothstep(0.02, 0.05, r)
                * (1.0 - smoothstep(reach - 0.03, reach, r))
        } else {
            0.0
        };
        let bark_at = 0.44 + 0.012 * fbm(u, v, 16, 2, 0.5, s ^ 3);
        let bark = smoothstep(bark_at, bark_at + 0.01, sq);
        let pith = 1.0 - smoothstep(0.0, 0.02, r);
        let mut col = ramp(
            &[(0.0, w.light), (0.5, w.mid), (1.0, w.dark)],
            (0.25 + 0.55 * late + 0.1 * saw).clamp(0.0, 1.0),
        );
        col = scale3(col, 1.0 - 0.6 * crack - 0.4 * pith);
        let bark_col = mix3(
            w.bark_dark,
            w.bark_light,
            0.5 + 0.5 * fbm(u, v, 24, 3, 0.5, s ^ 4),
        );
        col = mix3(col, bark_col, bark);
        Px::new(
            col,
            0.5 + 0.03 * saw - 0.04 * late - 0.3 * crack
                + bark * (0.15 + 0.1 * fbm(u, v, 30, 2, 0.5, s ^ 5)),
            mix(0.28, 0.12, bark),
            DI,
        )
    })
}

/// Leaves, greyscale with holes (vanilla tints them). `shape` 0 broad, 1 small round (birch),
/// 2 needle sprigs (spruce), 3 large (jungle).
pub fn leaves(n: usize, shape: u32, s: u32) -> Mat {
    build(n, 0.04, 0.8, move |u, v| {
        let mut best = -1.0f32;
        let mut val = 0.0;
        let mut h = 0.0;
        let layers = if shape == 2 { 4 } else { 3 };
        for layer in 0..layers {
            let cells = match shape {
                1 => 8 + layer as i32 * 3,
                2 => 6 + layer as i32 * 2,
                3 => 5 + layer as i32 * 2,
                _ => 6 + layer as i32 * 2,
            };
            scatter(u, v, cells, s.wrapping_add(layer * 1013), 1, |x, y, id| {
                let (sa, ca) = (rid(id, 1) * TAU).sin_cos();
                let (len, wid) = match shape {
                    1 => (0.55, 0.75),
                    2 => (0.9, 0.42),
                    3 => (0.8, 0.45),
                    _ => (0.7, 0.42),
                };
                let len = len * (0.8 + 0.4 * rid(id, 2));
                let along = (x * ca + y * sa) / len;
                let across = -x * sa + y * ca;
                if along.abs() >= 1.0 || rid(id, 7) < 0.3 {
                    return;
                }
                let half = wid
                    * len
                    * (1.0 - along * along).max(0.0).sqrt()
                    * if shape == 2 {
                        1.0
                    } else {
                        1.0 - 0.3 * along.max(0.0)
                    };
                if across.abs() >= half {
                    return;
                }
                if shape == 2 {
                    // A sprig: a twig with needles slanting forward off both sides.
                    let t = across.abs() / 0.866;
                    let a0 = along * len - t * 0.5;
                    let k = (wrap(a0 / 0.1 + 0.5) - 0.5).abs() * 0.1;
                    if across.abs() > 0.025 && k > 0.02 {
                        return;
                    }
                }
                let z = layer as f32 + rid(id, 3);
                if z > best {
                    best = z;
                    let vein = if shape == 2 {
                        1.0 - smoothstep(0.015, 0.025, across.abs())
                    } else {
                        1.0 - smoothstep(0.0, 0.08, across.abs() / half.max(1e-4))
                    };
                    let side = across.signum() * 0.06;
                    // Lighter toward the tip, a little mottled, darker at the rim.
                    let rim = smoothstep(0.75, 1.0, across.abs() / half.max(1e-4));
                    let mottle = 0.05 * fbm(u, v, 96, 2, 0.5, id);
                    val = 0.3 + 0.12 * layer as f32 / layers as f32 + 0.22 * rid(id, 4) + side
                        - 0.08 * vein
                        + 0.05 * along
                        + mottle
                        - 0.06 * rim;
                    h = 0.3
                        + 0.6 * layer as f32 / layers as f32
                        + 0.1 * (1.0 - (across.abs() / half).powi(2));
                }
            });
        }
        let mut p = Px::new([val.clamp(0.0, 1.0); 3], h, 0.35, DI);
        if best < 0.0 {
            // A mid tone under the holes, so mipmaps don't grow dark rims.
            p.a = 0.0;
            p.c = [0.4; 3];
        }
        p
    })
}

// ---------------------------------------------------------------- built things

pub fn bricks(n: usize, nether: bool) -> Mat {
    build(n, 0.05, 0.8, move |u, v| {
        let s = if nether { 263 } else { 261 };
        let (rows, cols) = if nether { (6, 3) } else { (8, 4) };
        let b = bond(u, v, rows, cols, 0.5);
        let e = b.edge + 0.002 * fbm(u, v, 48, 2, 0.5, s ^ 1);
        let mortar = 1.0 - smoothstep(0.004, 0.0075, e);
        let bevel = smoothstep(0.0075, 0.016, e);
        let t = rid(b.id, 1);
        let burnt = rid(b.id, 2) < 0.15;
        let surf = fbm(u, v, 40, 4, 0.55, s ^ 3);
        let pit = worley(u, v, 90, s ^ 4, 1.0);
        let p = if rid(pit.id, 1) < 0.3 {
            1.0 - smoothstep(0.0, 0.25, pit.f1)
        } else {
            0.0
        };
        let mut col = if nether {
            ramp(
                &[
                    (0.0, rgb(40, 18, 22)),
                    (0.5, rgb(58, 28, 34)),
                    (1.0, rgb(80, 40, 46)),
                ],
                (t + 0.4 * surf).clamp(0.0, 1.0),
            )
        } else {
            ramp(
                &[
                    (0.0, rgb(118, 50, 36)),
                    (0.5, rgb(150, 68, 50)),
                    (1.0, rgb(180, 94, 68)),
                ],
                (t + 0.35 * surf).clamp(0.0, 1.0),
            )
        };
        if burnt {
            col = scale3(col, 0.72);
        }
        col = scale3(col, (0.82 + 0.18 * bevel) * (1.0 - 0.3 * p));
        let mcol = if nether {
            rgb(26, 12, 16)
        } else {
            scale3(rgb(168, 160, 148), 0.9 + 0.1 * fbm(u, v, 64, 2, 0.5, s ^ 5))
        };
        col = mix3(col, mcol, mortar);
        let h = (0.62 + 0.25 * bevel + 0.06 * surf - 0.2 * p) * (1.0 - 0.75 * mortar);
        Px::new(col, h, mix(0.18, 0.05, mortar), DI)
    })
}

pub fn bookshelf(n: usize, oak: Wood) -> Mat {
    // Book spines along each shelf, fixed up front.
    let mut books: Vec<(f32, f32, [f32; 3], f32, u32)> = Vec::new();
    let mut seed = 271u32;
    for row in 0..2 {
        let mut x = 0.0f32;
        while x < 1.0 {
            seed = seed.wrapping_add(1);
            let w = 0.04 + 0.05 * rnd(seed as i32, row, 3);
            let w = if x + w > 0.97 { 1.0 - x } else { w };
            let col = pick(
                &[
                    (rgb(120, 30, 26), 0.22),
                    (rgb(40, 70, 40), 0.18),
                    (rgb(36, 48, 90), 0.16),
                    (rgb(110, 76, 44), 0.2),
                    (rgb(190, 170, 130), 0.1),
                    (rgb(30, 26, 24), 0.08),
                    (rgb(130, 100, 30), 0.06),
                ],
                rnd(seed as i32, row, 4),
            );
            let tall = 0.72 + 0.28 * rnd(seed as i32, row, 5);
            books.push((x + row as f32 * 10.0, w, col, tall, seed));
            x += w;
        }
    }
    let shelf = planks_px_fn(oak);
    build(n, 0.05, 0.8, move |u, v| {
        let board = !(0.09..=0.91).contains(&v) || (v > 0.455 && v < 0.545);
        if board {
            return shelf(u, v);
        }
        let (row, top, bottom) = if v < 0.5 {
            (0, 0.09, 0.455)
        } else {
            (1, 0.545, 0.91)
        };
        let ly = (v - top) / (bottom - top);
        let book = books
            .iter()
            .find(|b| {
                b.0 >= row as f32 * 10.0
                    && b.0 - row as f32 * 10.0 <= u
                    && u < b.0 - row as f32 * 10.0 + b.1
            })
            .copied()
            .unwrap_or((0.0, 1.0, rgb(40, 30, 20), 1.0, 0));
        let lx = (u - (book.0 - row as f32 * 10.0)) / book.1;
        let shadow = rgb(24, 16, 10);
        if 1.0 - ly > book.3 {
            return Px::new(shadow, 0.05, 0.05, DI);
        }
        let round = (lx * PI).sin().powf(0.45);
        let band = |at: f32| 1.0 - smoothstep(0.008, 0.016, (ly - at).abs());
        let bands = band(1.0 - book.3 + 0.08).max(band(0.9));
        let wear = fbm(u, v, 60, 3, 0.5, book.4);
        let mut col = scale3(book.2, (0.55 + 0.45 * round) * (1.0 + 0.1 * wear));
        col = mix3(col, rgb(196, 160, 80), bands * 0.8);
        Px::new(
            col,
            0.3 + 0.5 * round + 0.05 * bands,
            0.3 + 0.3 * bands,
            if bands > 0.5 { 1.0 } else { DI },
        )
    })
}

/// The plank texel function (bookshelf boards).
fn planks_px_fn(w: Wood) -> impl Fn(f32, f32) -> Px + Sync {
    move |u: f32, v: f32| {
        let fibres = fbm2(u, v, 3, 160, 3, 0.55, 281);
        let rings = wrap((v * 9.0 + 0.9 * fbm2(u, v, 2, 4, 4, 0.5, 282)) * 5.0);
        let late = latewood(rings);
        let col = ramp(
            &[(0.0, w.light), (0.5, w.mid), (1.0, w.dark)],
            (0.35 + 0.45 * late + 0.25 * fibres).clamp(0.0, 1.0),
        );
        Px::new(col, 0.6 + 0.06 * fibres, 0.3, DI)
    }
}

/// Hay bale side (strands, two binding ropes) or top (cut ends).
pub fn hay(n: usize, top: bool) -> Mat {
    build(n, 0.04, 0.8, move |u, v| {
        let s = 291;
        if top {
            let ends = worley(u, v, 70, s, 1.0);
            let dot = 1.0 - smoothstep(0.1, 0.4, ends.f1);
            let t = 0.4 + 0.4 * rid(ends.id, 1) + 0.2 * dot;
            let col = ramp(
                &[
                    (0.0, rgb(130, 96, 24)),
                    (0.5, rgb(190, 152, 50)),
                    (1.0, rgb(226, 196, 96)),
                ],
                t,
            );
            return Px::new(scale3(col, 0.7 + 0.3 * dot), 0.3 + 0.5 * dot, 0.18, DI);
        }
        let strands = fbm2(u, v, 64, 3, 3, 0.55, s);
        let crest = ridged(u, v, 48, 2, 3, s ^ 1);
        let t = (0.5 + 0.6 * strands + 0.2 * crest).clamp(0.0, 1.0);
        let mut col = ramp(
            &[
                (0.0, rgb(130, 96, 24)),
                (0.5, rgb(190, 152, 50)),
                (1.0, rgb(226, 196, 96)),
            ],
            t,
        );
        let rope = |at: f32| 1.0 - smoothstep(0.02, 0.03, (v - at).abs());
        let r = rope(0.2).max(rope(0.8));
        let twist = (TAU * (u * 40.0 + v * 12.0)).sin() * 0.5 + 0.5;
        col = mix3(col, scale3(rgb(118, 62, 30), 0.8 + 0.3 * twist), r);
        Px::new(
            col,
            0.3 + 0.3 * crest + 0.1 * strands + r * (0.35 + 0.1 * twist),
            0.2,
            DI,
        )
    })
}

/// Pumpkin or melon rind: `top` = seen from above.
pub fn gourd(n: usize, melon: bool, top: bool) -> Mat {
    build(n, 0.05, 0.7, move |u, v| {
        let s = if melon { 303 } else { 301 };
        let tone = fbm(u, v, 6, 4, 0.5, s);
        let speck = fleck(u, v, s ^ 1, 300.0) > 0.98;
        let (rib, coord) = if top {
            let dx = u - 0.5;
            let dy = v - 0.5;
            let ang = dy.atan2(dx);
            let r = (dx * dx + dy * dy).sqrt();
            ((ang * 6.0).cos() * 0.5 + 0.5, r)
        } else {
            ((u * 5.0 * TAU).cos() * 0.5 + 0.5, v)
        };
        let bulge = rib.powf(0.35);
        let mut col = if melon {
            let stripe = smoothstep(
                0.4,
                0.6,
                ((u + 0.03 * fbm(u, v, 3, 3, 0.5, s ^ 2)) * 10.0 * TAU).sin() * 0.5 + 0.5,
            );
            mix3(
                ramp(&[(-1.0, rgb(84, 140, 34)), (1.0, rgb(120, 172, 52))], tone),
                rgb(46, 92, 22),
                stripe,
            )
        } else {
            ramp(
                &[
                    (-1.0, rgb(176, 92, 14)),
                    (0.0, rgb(206, 122, 26)),
                    (1.0, rgb(230, 150, 48)),
                ],
                tone,
            )
        };
        col = scale3(col, 0.7 + 0.3 * bulge);
        if speck {
            col = scale3(col, 1.15);
        }
        let mut h = 0.3 + 0.6 * bulge + 0.04 * tone;
        if top && coord < 0.07 {
            // The stem.
            let k = 1.0 - smoothstep(0.05, 0.07, coord);
            col = mix3(
                col,
                if melon {
                    rgb(110, 120, 40)
                } else {
                    rgb(96, 84, 40)
                },
                k,
            );
            h += 0.3 * k;
        }
        Px::new(col, h, 0.5, DI)
    })
}

/// Cactus: `face` 0 side (with vanilla's transparent edge columns), 1 top, 2 bottom.
pub fn cactus(n: usize, face: u32) -> Mat {
    build(n, 0.05, 0.7, move |u, v| {
        let s = 311;
        let tone = fbm(u, v, 6, 4, 0.5, s);
        let base = ramp(
            &[
                (-1.0, rgb(30, 92, 28)),
                (0.0, rgb(46, 118, 40)),
                (1.0, rgb(72, 150, 58)),
            ],
            tone,
        );
        match face {
            0 => {
                let inset = 1.0 / 16.0;
                if u < inset || u > 1.0 - inset {
                    let mut p = Px::new(base, 0.0, 0.3, DI);
                    p.a = 0.0;
                    return p;
                }
                let lu = (u - inset) / (1.0 - 2.0 * inset);
                let rib = (lu * 4.0 * TAU).cos() * 0.5 + 0.5;
                let mut col = scale3(base, 0.65 + 0.35 * rib.powf(0.5));
                let mut h = 0.3 + 0.6 * rib.powf(0.5);
                let ay = wrap(v * 6.0 + if (lu * 4.0) as i32 % 2 == 0 { 0.0 } else { 0.5 });
                let ax = wrap(lu * 4.0);
                let d = ((ax - 0.0).min(1.0 - ax).powi(2) * 4.0 + (ay - 0.5).powi(2)).sqrt();
                let areole = 1.0 - smoothstep(0.04, 0.07, d);
                col = mix3(col, rgb(226, 222, 196), areole);
                h += 0.15 * areole;
                Px::new(col, h, 0.42, DI)
            }
            1 => {
                let dx = u - 0.5;
                let dy = v - 0.5;
                let ang = dy.atan2(dx);
                let rib = (ang * 8.0).cos() * 0.5 + 0.5;
                let r = (dx * dx + dy * dy).sqrt();
                let col = scale3(base, 0.7 + 0.3 * rib + 0.1 * (1.0 - r));
                Px::new(col, 0.4 + 0.3 * rib, 0.4, DI)
            }
            _ => Px::new(scale3(base, 0.8), 0.5 + 0.05 * tone, 0.3, DI),
        }
    })
}

pub fn sponge(n: usize) -> Mat {
    build(n, 0.06, 0.85, |u, v| {
        let s = 321;
        let big = worley(u, v, 10, s, 1.0);
        let small = worley(u, v, 34, s ^ 1, 1.0);
        let hole = |c: Cell, k: u32| {
            if rid(c.id, k) < 0.45 {
                1.0 - smoothstep(0.1, 0.4, c.f1)
            } else {
                0.0
            }
        };
        let p = hole(big, 1).max(hole(small, 2) * 0.8);
        let tone = fbm(u, v, 8, 3, 0.5, s ^ 2);
        let col = ramp(&[(-1.0, rgb(170, 160, 50)), (1.0, rgb(214, 206, 86))], tone);
        Px::new(
            scale3(col, 1.0 - 0.55 * p),
            0.7 - 0.6 * p + 0.05 * tone,
            0.06,
            DI,
        )
    })
}

/// Brightness across a glass edge, `t` from the outer corner (0) to where the clear sheet starts
/// (1): a dark line at the corner, a bright highlight on the bevel, then a softer silver.
fn edge_shade(t: f32) -> f32 {
    let rise = smoothstep(0.0, 0.3, t);
    let fall = smoothstep(0.35, 1.0, t);
    mix(mix(0.45, 1.0, rise), 0.78, fall)
}

/// The rim colour of plain glass: silvery, a little blue-green.
fn glass_rim(t: f32) -> [f32; 3] {
    scale3(rgb(232, 243, 244), edge_shade(t))
}

/// The rim colour of stained glass: its tint, shaded the same way.
fn stained_rim(tint: [f32; 3], t: f32) -> [f32; 3] {
    scale3(tint, 0.35 + 0.8 * edge_shade(t))
}

/// How wide the rim is, as a fraction of the block.
const RIM: f32 = 0.016;

/// Glass: a clear sheet in a slim bevelled rim. Plain glass (`tint` None) is a cutout block, where
/// a texel is drawn or not, so its middle is fully clear; stained glass is translucent, a light
/// tint of its colour. The ray-traced packs reflect off the whole sheet either way.
pub fn glass(n: usize, tint: Option<[f32; 3]>) -> Mat {
    build(n, 0.01, 0.2, move |u, v| {
        let e = edge_dist(u, v);
        let rim = 1.0 - smoothstep(RIM - 0.002, RIM + 0.002, e);
        let t = (e / RIM).min(1.0);
        // A faint shimmer in the sheet: old glass is never perfectly flat.
        let wave = fbm(u, v, 3, 3, 0.5, 331);
        let rim_h = 0.3 + 0.6 * smoothstep(0.0, 0.8, t);
        match tint {
            None => {
                let mut p = Px::new(glass_rim(t), rim_h, 0.95, 0.04);
                if rim < 0.5 {
                    p = Px::new(rgb(232, 242, 246), 0.5 + 0.02 * wave, 0.97, 0.04);
                    p.a = 0.0;
                }
                p
            }
            Some(t_col) => {
                let rim_col = stained_rim(t_col, t);
                let sheet = scale3(t_col, 1.0 + 0.04 * wave);
                let mut p = Px::new(
                    mix3(sheet, rim_col, rim),
                    mix(0.5 + 0.02 * wave, rim_h, rim),
                    0.96,
                    0.04,
                );
                p.a = mix(0.3, 0.78, rim);
                p
            }
        }
    })
}

/// A glass pane's edge (`glass_pane_top*`): the model shows the two-sixteenths strip down the
/// middle, the rest is clear.
pub fn pane_top(n: usize, tint: Option<[f32; 3]>) -> Mat {
    build(n, 0.01, 0.2, move |u, _v| {
        let half = 1.0 / 16.0;
        let d = (u - 0.5).abs();
        // Both sides of the strip are corners of the pane; its middle is the glass's thickness,
        // seen edge-on: a touch greener, as real glass is.
        let t = ((half - d) / half).clamp(0.0, 1.0);
        let col = match tint {
            None => mix3(glass_rim(t), scale3(rgb(214, 236, 228), edge_shade(t)), t),
            Some(c) => stained_rim(c, t),
        };
        let mut p = Px::new(col, 0.3 + 0.6 * smoothstep(0.0, 0.8, t), 0.95, 0.04);
        p.a = if d >= half {
            0.0
        } else if tint.is_some() {
            0.85
        } else {
            1.0
        };
        p
    })
}
