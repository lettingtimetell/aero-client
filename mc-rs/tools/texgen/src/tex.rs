//! A material as per-texel fields, and its three PNGs: colour, `_n` (normal, occlusion, height)
//! and `_s` (smoothness, reflectance, emission), in LabPBR's channel layout. Its normals are
//! DirectX style: green 0 faces the top of the texture, 255 the bottom.

use std::path::Path;

use rayon::prelude::*;

/// One texel of a material.
#[derive(Clone, Copy)]
pub struct Px {
    /// Colour, display-encoded 0..1.
    pub c: [f32; 3],
    /// Height 0..1 (relief scaled by the material's depth).
    pub h: f32,
    /// Perceptual smoothness 0..1.
    pub s: f32,
    /// Reflectance (F0); 1 = metal.
    pub f0: f32,
    /// Coverage (cutout textures).
    pub a: f32,
    /// Emission 0..1.
    pub e: f32,
}

impl Px {
    pub fn new(c: [f32; 3], h: f32, s: f32, f0: f32) -> Px {
        Px {
            c,
            h,
            s,
            f0,
            a: 1.0,
            e: 0.0,
        }
    }
}

pub struct Mat {
    pub n: usize,
    pub px: Vec<Px>,
    /// Relief of height 0..1, in blocks.
    pub depth: f32,
    /// How much of the cavity occlusion goes into the colour texture (the ray tracer also gets
    /// it from the normal map).
    pub bake: f32,
    /// Keep the alpha channel (cutout or translucent textures).
    pub alpha: bool,
}

/// Evaluates `f` at every texel centre (u, v in [0, 1), v down).
pub fn build(n: usize, depth: f32, bake: f32, f: impl Fn(f32, f32) -> Px + Sync) -> Mat {
    let inv = 1.0 / n as f32;
    let px: Vec<Px> = (0..n * n)
        .into_par_iter()
        .map(|i| {
            let x = (i % n) as f32;
            let y = (i / n) as f32;
            f((x + 0.5) * inv, (y + 0.5) * inv)
        })
        .collect();
    let alpha = px.iter().any(|p| p.a < 0.999);
    Mat {
        n,
        px,
        depth,
        bake,
        alpha,
    }
}

/// Box blur with wrap-around, `radius` texels, two passes each way (close to a Gaussian).
fn blur(n: usize, src: &[f32], radius: usize) -> Vec<f32> {
    let r = radius.max(1) as isize;
    let w = (2 * r + 1) as f32;
    let mut a = src.to_vec();
    let mut b = vec![0.0f32; n * n];
    for _ in 0..2 {
        // Rows.
        b.par_chunks_mut(n).enumerate().for_each(|(y, row)| {
            let line = &a[y * n..(y + 1) * n];
            let mut sum: f32 = (-r..=r)
                .map(|k| line[k.rem_euclid(n as isize) as usize])
                .sum();
            for x in 0..n {
                row[x] = sum / w;
                let add = line[(x as isize + r + 1).rem_euclid(n as isize) as usize];
                let sub = line[(x as isize - r).rem_euclid(n as isize) as usize];
                sum += add - sub;
            }
        });
        // Columns.
        let cols: Vec<Vec<f32>> = (0..n)
            .into_par_iter()
            .map(|x| {
                let mut out = vec![0.0; n];
                let at = |y: isize| b[y.rem_euclid(n as isize) as usize * n + x];
                let mut sum: f32 = (-r..=r).map(at).sum();
                for (y, o) in out.iter_mut().enumerate() {
                    *o = sum / w;
                    sum += at(y as isize + r + 1) - at(y as isize - r);
                }
                out
            })
            .collect();
        for (x, col) in cols.iter().enumerate() {
            for (y, v) in col.iter().enumerate() {
                a[y * n + x] = *v;
            }
        }
    }
    a
}

#[inline]
fn to_lin(c: f32) -> f32 {
    c.max(0.0).powf(2.2)
}

#[inline]
fn to_srgb(c: f32) -> f32 {
    c.max(0.0).powf(1.0 / 2.2)
}

/// How the colour is matched to vanilla's average.
#[derive(Clone, Copy)]
pub enum Calibrate {
    None,
    /// Per channel (keeps the block's vanilla hue).
    Color([f32; 3], f32),
    /// Brightness only (tinted greyscale textures keep their own tones).
    Luma([f32; 3], f32),
    /// A fixed per-channel factor in linear light (another texture's, from [`ratio`]), so blocks
    /// sharing a base (stone and its ores) match exactly.
    Ratio([f32; 3]),
}

/// The linear-light factor `calibrate` applies to `m`.
pub fn ratio(m: &Mat, calibrate: Calibrate) -> [f32; 3] {
    let shaded = shade(m);
    ratio_of(m, &shaded.color, calibrate)
}

struct Shaded {
    heights: Vec<f32>,
    normals: Vec<[f32; 3]>,
    ao: Vec<f32>,
    color: Vec<[f32; 3]>,
}

fn ratio_of(m: &Mat, color: &[[f32; 3]], calibrate: Calibrate) -> [f32; 3] {
    let n = m.n;
    let covered: Vec<usize> = (0..n * n).filter(|&i| m.px[i].a > 0.5).collect();
    if covered.is_empty() {
        return [1.0; 3];
    }
    let mut mean = [0.0f32; 3];
    for &i in &covered {
        for c in 0..3 {
            mean[c] += to_lin(color[i][c]);
        }
    }
    for v in &mut mean {
        *v /= covered.len() as f32;
    }
    match calibrate {
        Calibrate::None => [1.0; 3],
        Calibrate::Ratio(r) => r,
        Calibrate::Color(target, strength) => {
            let mut r = [1.0; 3];
            for c in 0..3 {
                let want = to_lin(target[c]);
                r[c] = 1.0 + ((want / mean[c].max(1e-4)).clamp(0.3, 3.0) - 1.0) * strength;
            }
            r
        }
        Calibrate::Luma(target, strength) => {
            let luma = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
            let want = luma([to_lin(target[0]), to_lin(target[1]), to_lin(target[2])]);
            let r = 1.0 + ((want / luma(mean).max(1e-4)).clamp(0.3, 3.0) - 1.0) * strength;
            [r; 3]
        }
    }
}

/// Writes `<dir>/<name>.png`, `<name>_n.png` and `<name>_s.png`.
pub fn write(dir: &Path, name: &str, m: &Mat, calibrate: Calibrate) -> std::io::Result<()> {
    let Shaded {
        heights,
        normals,
        ao,
        mut color,
    } = shade(m);
    let ratio = ratio_of(m, &color, calibrate);
    for c in &mut color {
        for k in 0..3 {
            c[k] = to_srgb(to_lin(c[k]) * ratio[k]).clamp(0.0, 1.0);
        }
    }
    encode(dir, name, m, &heights, &normals, &ao, &color)
}

/// Normals, cavity occlusion and the shaded colour of `m`.
fn shade(m: &Mat) -> Shaded {
    let n = m.n;
    let heights: Vec<f32> = m.px.iter().map(|p| p.h.clamp(0.0, 1.0)).collect();
    // Slopes in blocks per block: a texel is 1/n of a block.
    let k = 0.5 * n as f32 * m.depth;
    let at = |x: isize, y: isize| {
        heights[y.rem_euclid(n as isize) as usize * n + x.rem_euclid(n as isize) as usize]
    };
    let normals: Vec<[f32; 3]> = (0..n * n)
        .into_par_iter()
        .map(|i| {
            let x = (i % n) as isize;
            let y = (i / n) as isize;
            let sx = (at(x + 1, y) - at(x - 1, y)) * k;
            let sy = (at(x, y + 1) - at(x, y - 1)) * k;
            // x toward +u, y toward the top of the texture ([`normal_texel`] turns y over).
            let (nx, ny, nz) = (-sx, sy, 1.0f32);
            let l = (nx * nx + ny * ny + nz * nz).sqrt();
            [nx / l, ny / l, nz / l]
        })
        .collect();
    // Cavities: how far below its surroundings a texel sits, near and wider.
    let near = blur(n, &heights, n / 128);
    let wide = blur(n, &heights, n / 32);
    let ao: Vec<f32> = (0..n * n)
        .map(|i| {
            let d1 = (near[i] - heights[i]).max(0.0) * m.depth;
            let d2 = (wide[i] - heights[i]).max(0.0) * m.depth;
            (1.0 - d1 * 30.0 - d2 * 12.0).clamp(0.35, 1.0)
        })
        .collect();

    // The colour texture: the albedo with some cavity shading and a soft top-left light baked
    // in (vanilla rendering has no other relief).
    let light = {
        let (x, y, z) = (-0.35f32, 0.45f32, 0.82f32);
        let l = (x * x + y * y + z * z).sqrt();
        [x / l, y / l, z / l]
    };
    let color: Vec<[f32; 3]> =
        m.px.iter()
            .zip(&normals)
            .zip(&ao)
            .map(|((p, nn), a)| {
                let lambert = nn[0] * light[0] + nn[1] * light[1] + nn[2] * light[2];
                let shade = (1.0 + (a - 1.0) * m.bake) * (0.88 + 0.12 * lambert / light[2]);
                [p.c[0] * shade, p.c[1] * shade, p.c[2] * shade]
            })
            .collect();
    Shaded {
        heights,
        normals,
        ao,
        color,
    }
}

fn byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// A texel of the `_n` map: the normal (y toward the top of the texture, stored the other way
/// round as LabPBR does), the occlusion and the height.
fn normal_texel(normal: [f32; 3], ao: f32, height: f32) -> [u8; 4] {
    [
        byte(0.5 + 0.5 * normal[0]),
        byte(0.5 - 0.5 * normal[1]),
        byte(ao),
        byte(height),
    ]
}

/// Saves the three PNGs.
fn encode(
    dir: &Path,
    name: &str,
    m: &Mat,
    heights: &[f32],
    normals: &[[f32; 3]],
    ao: &[f32],
    color: &[[f32; 3]],
) -> std::io::Result<()> {
    let n = m.n;
    let mut col_bytes = Vec::with_capacity(n * n * if m.alpha { 4 } else { 3 });
    let mut nrm_bytes = Vec::with_capacity(n * n * 4);
    let mut spc_bytes = Vec::with_capacity(n * n * 4);
    for i in 0..n * n {
        let p = &m.px[i];
        col_bytes.extend_from_slice(&[byte(color[i][0]), byte(color[i][1]), byte(color[i][2])]);
        if m.alpha {
            col_bytes.push(byte(p.a));
        }
        nrm_bytes.extend_from_slice(&normal_texel(normals[i], ao[i], heights[i]));
        let f0 = if p.f0 >= 0.9 {
            255
        } else {
            (p.f0 * 255.0).round().clamp(1.0, 229.0) as u8
        };
        let emission = if p.e > 0.004 {
            (p.e.clamp(0.0, 1.0) * 254.0) as u8
        } else {
            255
        };
        spc_bytes.extend_from_slice(&[byte(p.s), f0, 0, emission]);
    }
    let (w, h) = (n as u32, n as u32);
    let color_type = if m.alpha {
        image::ExtendedColorType::Rgba8
    } else {
        image::ExtendedColorType::Rgb8
    };
    let save = |path: &Path, bytes: &[u8], ty: image::ExtendedColorType| {
        image::save_buffer_with_format(path, bytes, w, h, ty, image::ImageFormat::Png)
            .map_err(std::io::Error::other)
    };
    save(&dir.join(format!("{name}.png")), &col_bytes, color_type)?;
    save(
        &dir.join(format!("{name}_n.png")),
        &nrm_bytes,
        image::ExtendedColorType::Rgba8,
    )?;
    save(
        &dir.join(format!("{name}_s.png")),
        &spc_bytes,
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A round bump in the middle: its upper side faces the top of the texture, which LabPBR
    /// stores as green below 128, and its left side faces left (red below 128).
    #[test]
    fn the_upper_side_of_a_bump_has_green_below_the_middle() {
        let n = 32;
        let bump = build(n, 0.2, 0.0, |u, v| {
            let r = ((u - 0.5).powi(2) + (v - 0.5).powi(2)).sqrt();
            Px::new([0.5; 3], (1.0 - 2.5 * r).max(0.0), 0.5, 0.04)
        });
        let shaded = shade(&bump);
        let texel = |x: usize, y: usize| {
            let i = y * n + x;
            normal_texel(shaded.normals[i], shaded.ao[i], shaded.heights[i])
        };
        let (middle, quarter) = (n / 2, n / 4);
        assert!(texel(middle, quarter)[1] < 100, "the upper side");
        assert!(texel(middle, n - quarter)[1] > 156, "the lower side");
        assert!(texel(quarter, middle)[0] < 100, "the left side");
        assert!(texel(n - quarter, middle)[0] > 156, "the right side");
        // Flat ground around it.
        assert_eq!(texel(0, 0)[..2], [128, 128]);
    }
}
