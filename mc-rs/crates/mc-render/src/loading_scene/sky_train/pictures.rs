//! The pixels of the scene's textures: vanilla's blocks from the player's jar, noise and waves
//! made here, and their smaller sizes.

use super::data::Layer;
use crate::loading_scene::JarTextures;

/// The size of the tileable noise and wave pictures.
pub const NOISE: u32 = 256;
/// The size of the mobs' picture: four vanilla mob textures, two by two.
pub const MOBS: (u32, u32) = (128, 64);
/// The mob textures (relative to `assets/minecraft/`).
pub const MOB_TEXTURES: [&str; 4] = [
    "textures/entity/cat/red.png",
    "textures/entity/chicken.png",
    "textures/entity/sheep/sheep.png",
    "textures/entity/sheep/sheep_fur.png",
];

fn to_linear(c: u8) -> f32 {
    let c = f32::from(c) / 255.0;
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn to_srgb(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let c = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (c * 255.0).round() as u8
}

/// How a picture's colours average.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Average {
    /// The numbers as they are.
    Plain,
    /// In linear light, transparent texels do not count.
    Colour,
    /// In linear light; the colours are multiplied with the coverage already.
    Premultiplied,
}

/// `level0` and its halves, `levels` in all.
#[must_use]
pub fn mips(level0: Vec<u8>, size: (u32, u32), levels: u32, how: Average) -> Vec<Vec<u8>> {
    let mut chain = vec![level0];
    let (mut w, mut h) = (size.0 as usize, size.1 as usize);
    for _ in 1..levels {
        let prev = chain.last().map_or(&[][..], Vec::as_slice);
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let mut next = Vec::with_capacity(nw * nh * 4);
        for y in 0..nh {
            for x in 0..nw {
                let mut sum = [0.0_f32; 4];
                let mut weight = 0.0;
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let at = ((2 * y + dy).min(h - 1) * w + (2 * x + dx).min(w - 1)) * 4;
                    let a = f32::from(prev[at + 3]) / 255.0;
                    let k = if how == Average::Colour {
                        a + 1e-3
                    } else {
                        1.0
                    };
                    weight += k;
                    for c in 0..3 {
                        sum[c] += k * if how == Average::Plain {
                            f32::from(prev[at + c]) / 255.0
                        } else {
                            to_linear(prev[at + c])
                        };
                    }
                    sum[3] += a * 0.25;
                }
                for c in sum.iter().take(3) {
                    let c = c / weight;
                    next.push(if how == Average::Plain {
                        (c * 255.0).round() as u8
                    } else {
                        to_srgb(c)
                    });
                }
                next.push((sum[3] * 255.0).round() as u8);
            }
        }
        chain.push(next);
        (w, h) = (nw, nh);
    }
    chain
}

fn hash(x: i32, y: i32, salt: u32) -> u32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343)
        ^ (y as u32).wrapping_mul(0xd816_3841)
        ^ salt.wrapping_mul(0xcb1a_b31f);
    h ^= h >> 16;
    h = h.wrapping_mul(0x7feb_352d);
    h ^= h >> 15;
    h = h.wrapping_mul(0x846c_a68b);
    h ^ (h >> 16)
}

fn unit(h: u32) -> f32 {
    (h >> 8) as f32 / 16_777_216.0
}

/// The 16x16 pixels of a block texture. A longer picture is an animation: its first frame counts.
fn block_pixels(layer: &Layer, jar: &JarTextures) -> Vec<u8> {
    let path = format!("textures/blocks/{}.png", layer.name);
    let image = jar.get(&path).filter(|i| i.width >= 1 && i.height >= 1);
    let mut out = Vec::with_capacity(16 * 16 * 4);
    for y in 0..16_u32 {
        for x in 0..16_u32 {
            let mut texel = match image {
                Some(i) => i.texel(x * (i.width / 16).max(1), y * (i.width / 16).max(1)),
                None => {
                    // A quiet stand-in with a hint of texture.
                    let salt = layer.name.bytes().map(u32::from).sum::<u32>();
                    let v = 190 + (hash(x as i32, y as i32, salt) >> 27) as u8;
                    [v, v, v, 255]
                }
            };
            for (c, tint) in texel.iter_mut().zip(layer.tint) {
                *c = (u32::from(*c) * u32::from(tint) / 255) as u8;
            }
            out.extend(texel);
        }
    }
    if layer.filled {
        // The holes between the leaves show darker leaves.
        let (mut sum, mut n) = ([0_u32; 3], 0_u32);
        for t in out.chunks(4).filter(|t| t[3] > 127) {
            for (s, c) in sum.iter_mut().zip(t) {
                *s += u32::from(*c);
            }
            n += 1;
        }
        for t in out.chunks_mut(4).filter(|t| t[3] <= 127) {
            for (c, s) in t.iter_mut().zip(sum) {
                *c = (s * 5 / (n.max(1) * 10)) as u8;
            }
            t[3] = 255;
        }
    }
    out
}

/// Every block layer with its five sizes.
#[must_use]
pub fn blocks(layers: &[Layer], jar: &JarTextures) -> Vec<Vec<Vec<u8>>> {
    layers
        .iter()
        .map(|l| mips(block_pixels(l, jar), (16, 16), 5, Average::Colour))
        .collect()
}

/// The mobs' picture.
#[must_use]
pub fn mobs(jar: &JarTextures) -> Vec<u8> {
    let mut out = vec![0; (MOBS.0 * MOBS.1 * 4) as usize];
    for (slot, path) in MOB_TEXTURES.iter().enumerate() {
        let image = jar.get(path);
        for y in 0..32_u32 {
            for x in 0..64_u32 {
                let texel = image.map_or([200, 190, 175, 255], |i| {
                    if x < i.width && y < i.height {
                        i.texel(x, y)
                    } else {
                        [0; 4]
                    }
                });
                let (px, py) = (x + 64 * (slot as u32 % 2), y + 32 * (slot as u32 / 2));
                let at = ((py * MOBS.0 + px) * 4) as usize;
                out[at..at + 4].copy_from_slice(&texel);
            }
        }
    }
    out
}

fn gradient(x: f32, y: f32, period: i32, salt: u32) -> f32 {
    let (ix, iy) = (x.floor() as i32, y.floor() as i32);
    let (fx, fy) = (x - x.floor(), y - y.floor());
    let dot = |gx: i32, gy: i32, dx: f32, dy: f32| {
        let a =
            unit(hash(gx.rem_euclid(period), gy.rem_euclid(period), salt)) * std::f32::consts::TAU;
        a.cos() * dx + a.sin() * dy
    };
    let fade = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let (u, v) = (fade(fx), fade(fy));
    let a = dot(ix, iy, fx, fy);
    let b = dot(ix + 1, iy, fx - 1.0, fy);
    let c = dot(ix, iy + 1, fx, fy - 1.0);
    let d = dot(ix + 1, iy + 1, fx - 1.0, fy - 1.0);
    let top = a + (b - a) * u;
    let bottom = c + (d - c) * u;
    top + (bottom - top) * v
}

fn cells(x: f32, y: f32, period: i32, salt: u32) -> f32 {
    let (ix, iy) = (x.floor() as i32, y.floor() as i32);
    let mut best = 9.0_f32;
    for oy in -1..=1 {
        for ox in -1..=1 {
            let (cx, cy) = (ix + ox, iy + oy);
            let h = hash(cx.rem_euclid(period), cy.rem_euclid(period), salt);
            let px = cx as f32 + (h & 0xFFFF) as f32 / 65_536.0;
            let py = cy as f32 + (h >> 16) as f32 / 65_536.0;
            best = best.min((px - x).powi(2) + (py - y).powi(2));
        }
    }
    1.0 - best.sqrt().min(1.0)
}

/// Tileable noise: soft in red, billowing in green, fine in blue, white in alpha.
#[must_use]
pub fn noise() -> Vec<u8> {
    let n = NOISE as f32;
    let mut out = Vec::with_capacity((NOISE * NOISE * 4) as usize);
    for y in 0..NOISE {
        for x in 0..NOISE {
            let (u, v) = (x as f32 / n, y as f32 / n);
            let sum =
                |first: i32, octaves: i32, salt: u32, f: &dyn Fn(f32, f32, i32, u32) -> f32| {
                    let (mut total, mut amp, mut weight) = (0.0, 1.0, 0.0);
                    for o in 0..octaves {
                        let p = first << o;
                        total += amp * f(u * p as f32, v * p as f32, p, salt + o as u32);
                        weight += amp;
                        amp *= 0.5;
                    }
                    total / weight
                };
            let soft = sum(4, 5, 11, &gradient) * 0.95 + 0.5;
            let billow = sum(6, 4, 31, &cells);
            let fine = sum(32, 3, 51, &gradient) * 0.95 + 0.5;
            let white = unit(hash(x as i32, y as i32, 71));
            for c in [soft, billow, fine, white] {
                out.push((c.clamp(0.0, 1.0) * 255.0).round() as u8);
            }
        }
    }
    out
}

/// Tileable water: the slope of a choppy sea in red and green (0.5 = level), its height in blue.
#[must_use]
pub fn waves() -> Vec<u8> {
    use std::f32::consts::TAU;
    // Whole waves per tile, so that it repeats without a seam.
    let mut waves = Vec::new();
    for i in 0..40 {
        let r = |salt: u32| unit(hash(i, 5, salt));
        let length = 2.0 + 26.0 * (i as f32 / 40.0).powf(1.4);
        let angle = 0.5 + (r(1) - 0.5) * 2.6;
        let k = (
            (length * angle.cos()).round(),
            (length * angle.sin()).round(),
        );
        waves.push((k, r(2) * TAU, 1.0 / (1.5 + length)));
    }
    let n = NOISE as f32;
    let mut field = Vec::with_capacity((NOISE * NOISE) as usize);
    for y in 0..NOISE {
        for x in 0..NOISE {
            let (u, v) = (x as f32 / n, y as f32 / n);
            let (mut sx, mut sy, mut h) = (0.0, 0.0, 0.0);
            for &((kx, ky), phase, amp) in &waves {
                // Pointed crests: a sine sharpened a little.
                let a = TAU * (kx * u + ky * v) + phase;
                let crest = (a.sin() * 0.5 + 0.5).powf(1.6);
                let slope = 1.6 * (a.sin() * 0.5 + 0.5).powf(0.6) * a.cos() * 0.5;
                h += amp * crest;
                sx += amp * slope * kx;
                sy += amp * slope * ky;
            }
            field.push((sx, sy, h));
        }
    }
    let mut out = Vec::with_capacity(field.len() * 4);
    for (sx, sy, h) in field {
        for c in [0.5 + sx * 0.09, 0.5 + sy * 0.09, h * 0.12] {
            out.push((c.clamp(0.0, 1.0) * 255.0).round() as u8);
        }
        out.push(255);
    }
    out
}
