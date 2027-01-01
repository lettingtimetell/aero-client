//! A trade show hall at night: curved, lit fabric sails over block booths.
//!
//! The hall, its booths and everything on them are Minecraft blocks and models with vanilla's own
//! textures ([`JAR_TEXTURES`]). The sails above them are cloth: translucent fabric under tension,
//! lit from below and behind, breathing slowly in the hall's air. Everything mirrors in the
//! polished floor, and a soft film finish lies over the picture.
//!
//! # How it is drawn
//!
//! The scene is a file, `expo/expo.bin`, that `tools/title-scenes/expo` builds: the blocks as
//! merged quads, the light on them (path traced; every group of coloured lamps has its own lightmap
//! channel, so the colours can drift), the cloth simulation's result with the light on it, the
//! camera's path and the numbers the shader reads. [`ExpoScene`] only plays it:
//!
//! 1. the hall mirrored in the floor, at half size, with a blurred mip chain (the floor's gloss),
//! 2. the hall itself with 4x MSAA, hazy with distance, in a compressed range ([`STORED`]),
//! 3. the light in the hazy air at a quarter of the size, and the dust adrift in it,
//! 4. a six-level bloom, the grade (halation, tone map) and, at the frame's own size, the upscale
//!    with the film's grain.
//!
//! Things move on their own slow periods: the sails billow and their lamps change colour, a sword
//! turns in its glass case, the block computers play, clouds pass above the roof. Now and then a
//! bat crosses the hall and a lamp with a bad contact blinks.
//!
//! # Cost
//!
//! It draws at 0.75x the frame's size and at most 1440x810, a little smaller on graphics built into
//! the processor ([`internal_size`]); the composite upscales with a soft cubic filter. Per frame
//! the CPU writes one uniform buffer per camera and allocates nothing.

use glam::{Mat4, Vec3};

use super::build::Card;
use super::{JarTextures, Scene, SceneFrame, SceneInit, NOT_STOPPED, SCENE_FORMAT};
use crate::Gpu;

pub(super) const SHADER: &str = include_str!("expo.wgsl");
pub(super) const DATA: &[u8] = include_bytes!("expo/expo.bin");
const HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// The hall's own target and the graded picture: ten bits a colour. The hall is stored as the
/// square root of `c / (1 + c)`, which keeps the dark end fine, the bright end in range and the
/// edges of very bright lamps smooth.
const STORED: wgpu::TextureFormat = wgpu::TextureFormat::Rgb10a2Unorm;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const SAMPLES: u32 = 4;
const BLOOM_LEVELS: usize = 6;
const MIRROR_LEVELS: u32 = 5;
/// The scene's resolution, as a fraction of the frame's width and height (see [`internal_size`]),
/// and the same on graphics built into the processor.
const SCENE_SCALE: f64 = 0.75;
const SCENE_SCALE_BUILT_IN: f64 = 0.6;
/// The largest frame that gets that fraction; a larger one's scene stays at this one's pixels.
const FULL_FRAME: f64 = 1920.0 * 1080.0;
/// The noise texture's size (tileable).
const NOISE: u32 = 256;
/// Texels along the side of a block texture's layer, and its mip levels.
const LAYER: u32 = 16;
const LAYER_MIPS: u32 = 5;
const NEAR: f32 = 0.1;
/// Specks of dust in the air.
const DUST: u32 = 260;
/// Bytes per vertex of the scene file's mesh.
const VERTEX: usize = 24;
/// How many vectors of scene numbers the shader gets (`params` in `expo.wgsl`).
const PARAMS: usize = 128;

/// The vanilla textures the scene reads from the jar (relative to `assets/minecraft/`), in the
/// order the scene file's layer table counts them.
pub const JAR_TEXTURES: &[&str] = &[
    "textures/blocks/bookshelf.png",
    "textures/blocks/coal_block.png",
    "textures/blocks/glass.png",
    "textures/blocks/glass_light_blue.png",
    "textures/blocks/glowstone.png",
    "textures/blocks/gold_block.png",
    "textures/blocks/hardened_clay_stained_black.png",
    "textures/blocks/hardened_clay_stained_cyan.png",
    "textures/blocks/hardened_clay_stained_gray.png",
    "textures/blocks/hardened_clay_stained_red.png",
    "textures/blocks/hardened_clay_stained_silver.png",
    "textures/blocks/iron_bars.png",
    "textures/blocks/iron_block.png",
    "textures/blocks/leaves_oak.png",
    "textures/blocks/planks_big_oak.png",
    "textures/blocks/planks_oak.png",
    "textures/blocks/planks_spruce.png",
    "textures/blocks/quartz_block_lines.png",
    "textures/blocks/quartz_block_side.png",
    "textures/blocks/quartz_block_top.png",
    "textures/blocks/redstone_lamp_off.png",
    "textures/blocks/redstone_lamp_on.png",
    "textures/blocks/sandstone_top.png",
    "textures/blocks/sea_lantern.png",
    "textures/blocks/stone_andesite_smooth.png",
    "textures/blocks/stone_slab_top.png",
    "textures/blocks/stonebrick.png",
    "textures/blocks/wool_colored_black.png",
    "textures/blocks/wool_colored_blue.png",
    "textures/blocks/wool_colored_gray.png",
    "textures/blocks/wool_colored_purple.png",
    "textures/blocks/wool_colored_red.png",
    "textures/entity/creeper/creeper.png",
    "textures/entity/bat.png",
    "textures/items/diamond_sword.png",
];

// ---- the scene file --------------------------------------------------------------------------

/// One draw of the scene file: the pipeline it needs, the quads (or the sails) it draws and the
/// passes it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Draw {
    kind: u32,
    first: u32,
    count: u32,
    /// Bit 0: the hall, bit 1: its mirror image.
    passes: u32,
}

/// A 16x16 layer of the block texture array: a rectangle of one of [`JAR_TEXTURES`], and the plain
/// colour that stands in for it when the jar lacks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LayerSpec {
    path: usize,
    rect: [u32; 4],
    stand_in: [u8; 3],
}

/// The scene file, unpacked.
struct SceneData {
    params: [[f32; 4]; PARAMS],
    layers: Vec<LayerSpec>,
    draws: Vec<Draw>,
    /// [`VERTEX`] bytes each, four to a quad.
    vertices: Vec<u8>,
    lightmap: image::RgbaImage,
    /// The sails' points, one image per shape: x, y, z and the tension of every grid point.
    sail_grid: (u32, u32),
    sail_points: Vec<Vec<[f32; 4]>>,
    /// What lies on the cloth, two images per shape: its light, then its normals and thickness.
    sail_maps: Vec<image::RgbaImage>,
}

/// The file's parts by tag; a part that is missing is empty.
fn part<'a>(data: &'a [u8], tag: &[u8; 4], nth: usize) -> &'a [u8] {
    let mut rest = data.get(4..).unwrap_or_default();
    let mut seen = 0;
    while let Some((head, body)) = rest.split_at_checked(8) {
        let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let Some((bytes, next)) = body.split_at_checked(len) else {
            break;
        };
        if &head[..4] == tag {
            if seen == nth {
                return bytes;
            }
            seen += 1;
        }
        rest = next;
    }
    &[]
}

fn u16s(bytes: &[u8]) -> impl Iterator<Item = u16> + '_ {
    bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
}

/// A picture part (all of them are RGBA8 PNGs); a black texel when it cannot be read.
fn picture(bytes: &[u8]) -> image::RgbaImage {
    image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .map_or_else(|_| image::RgbaImage::new(1, 1), |i| i.to_rgba8())
}

impl SceneData {
    fn read(data: &[u8]) -> SceneData {
        let mut params = [[0.0; 4]; PARAMS];
        for (slot, bytes) in params
            .as_flattened_mut()
            .iter_mut()
            .zip(part(data, b"PARM", 0).chunks_exact(4))
        {
            *slot = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        }
        let layers = part(data, b"LAYR", 0)
            .chunks_exact(16)
            .map(|c| {
                let v: Vec<u32> = u16s(c).map(u32::from).collect();
                LayerSpec {
                    path: v[0] as usize,
                    rect: [v[1], v[2], v[3], v[4]],
                    stand_in: [v[5] as u8, v[6] as u8, v[7] as u8],
                }
            })
            .collect();
        let draws = part(data, b"DRAW", 0)
            .chunks_exact(16)
            .map(|c| {
                let v = |i: usize| u32::from_le_bytes([c[i], c[i + 1], c[i + 2], c[i + 3]]);
                Draw {
                    kind: v(0),
                    first: v(4),
                    count: v(8),
                    passes: v(12),
                }
            })
            .collect();
        // The mesh: byte plane after byte plane (all first bytes, all second bytes...), each byte
        // the difference to the same corner of the previous quad.
        let packed = picture(part(data, b"MESH", 0)).into_raw();
        let count = packed.len() / VERTEX / 4 * 4;
        let mut vertices = vec![0_u8; count * VERTEX];
        let planes = if count == 0 { 0 } else { VERTEX };
        for (k, plane) in packed.chunks_exact(count.max(1)).take(planes).enumerate() {
            let mut last = [0_u8; 4];
            for (i, &delta) in plane.iter().enumerate() {
                let value = &mut last[i % 4];
                *value = value.wrapping_add(delta);
                vertices[i * VERTEX + k] = *value;
            }
        }
        // The sails' points: the high bytes' picture above the low bytes'.
        let mut sail_grid = (1, 1);
        let mut sail_points = Vec::new();
        let mut sail_maps = Vec::new();
        for shape in 0.. {
            let bytes = part(data, b"SPOS", shape);
            if bytes.is_empty() {
                break;
            }
            let img = picture(bytes);
            sail_grid = (img.width(), (img.height() / 2).max(1));
            let points = (0..sail_grid.0 * sail_grid.1)
                .map(|i| {
                    let (x, y) = (i % sail_grid.0, i / sail_grid.0);
                    let hi = img.get_pixel(x, y).0;
                    let lo = img.get_pixel(x, (y + sail_grid.1).min(img.height() - 1)).0;
                    std::array::from_fn(|k| f32::from(i16::from_be_bytes([hi[k], lo[k]])) / 512.0)
                })
                .collect();
            sail_points.push(points);
            sail_maps.push(picture(part(data, b"SMAP", shape * 2)));
            sail_maps.push(picture(part(data, b"SMAP", shape * 2 + 1)));
        }
        SceneData {
            params,
            layers,
            draws,
            vertices,
            lightmap: picture(part(data, b"LMAP", 0)),
            sail_grid,
            sail_points,
            sail_maps,
        }
    }

    /// The camera at `t` seconds: its eye, what it looks at and its vertical field of view for a
    /// frame of `aspect`. Slow sines whose periods share no common multiple, so it never repeats
    /// or jumps.
    fn camera(&self, t: f64, aspect: f32) -> (Vec3, Vec3, f32) {
        let p = &self.params;
        let sway = |amp: [f32; 4], period: [f32; 4], shift: f64| {
            Vec3::from_array(std::array::from_fn(|k| {
                let period = f64::from(period[k].max(1.0));
                let turn = (t / period + shift + k as f64 * 0.31).fract();
                amp[k] * (turn * std::f64::consts::TAU).sin() as f32
            }))
        };
        let eye = Vec3::new(p[0][0], p[0][1], p[0][2]) + sway(p[2], p[3], 0.0);
        let target = Vec3::new(p[1][0], p[1][1], p[1][2]) + sway(p[4], p[5], 0.4);
        // On a narrow frame the view opens up, so that the same width of hall stays in it.
        let narrow = (p[1][3] / aspect).clamp(1.0, 1.5);
        let fov = 2.0 * ((p[0][3].to_radians() * 0.5).tan() * narrow).atan();
        (eye, target, fov)
    }
}

// ---- pixels ----------------------------------------------------------------------------------

/// A 32-bit integer hash (deterministic, platform independent).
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

fn srgb_to_linear(c: u8) -> f32 {
    let c = f32::from(c) / 255.0;
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let c = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (c * 255.0).round() as u8
}

/// 2x2 box-filtered mips of an RGBA8 image, level 0 first. With `colour`, RGB is averaged in
/// linear light and weighted by alpha, so that the clear texels of a plant or a lattice do not
/// bleed into it.
fn mip_chain(level0: Vec<u8>, size: (u32, u32), levels: u32, colour: bool) -> Vec<Vec<u8>> {
    let mut chain = vec![level0];
    let (mut w, mut h) = (size.0 as usize, size.1 as usize);
    for level in 1..levels as usize {
        let prev = &chain[level - 1];
        let (hw, hh) = ((w / 2).max(1), (h / 2).max(1));
        let mut next = vec![0_u8; hw * hh * 4];
        for y in 0..hh {
            for x in 0..hw {
                let four = [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(dx, dy)| {
                    let i = ((2 * y + dy).min(h - 1) * w + (2 * x + dx).min(w - 1)) * 4;
                    [prev[i], prev[i + 1], prev[i + 2], prev[i + 3]]
                });
                let alpha: f32 = four.iter().map(|c| f32::from(c[3])).sum();
                for k in 0..4 {
                    next[(y * hw + x) * 4 + k] = if colour && k < 3 {
                        let sum: f32 = four
                            .iter()
                            .map(|c| srgb_to_linear(c[k]) * (f32::from(c[3]) + 0.01))
                            .sum();
                        linear_to_srgb(sum / (alpha + 0.04))
                    } else {
                        ((four.iter().map(|c| u32::from(c[k])).sum::<u32>() + 2) / 4) as u8
                    };
                }
            }
        }
        chain.push(next);
        (w, h) = (hw, hh);
    }
    chain
}

/// One layer of the block texture array: the rectangle at its top left (stretched edges fill the
/// rest), or grains of its stand-in colour.
fn layer_pixels(spec: &LayerSpec, jar: &JarTextures) -> Vec<u8> {
    let image = JAR_TEXTURES.get(spec.path).and_then(|p| jar.get(p));
    let [x0, y0, w, h] = spec.rect;
    let n = LAYER;
    let mut out = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let (x, y) = (x.min(w.max(1) - 1), y.min(h.max(1) - 1));
            match image {
                Some(i) if x0 + w <= i.width && y0 + h <= i.height => {
                    out.extend_from_slice(&i.texel(x0 + x, y0 + y));
                }
                _ => {
                    let k = 0.86 + 0.2 * unit(hash(x as i32, y as i32, spec.path as u32));
                    out.extend(
                        spec.stand_in
                            .map(|c| (f32::from(c) * k).clamp(0.0, 255.0) as u8),
                    );
                    out.push(255);
                }
            }
        }
    }
    out
}

/// The tileable noise texture ([`NOISE`] square, RGBA8): R and G are smooth fractal noise with
/// 8 and 32 cells per tile, B is a cloth weave's thread noise (streaks), A is white noise.
fn noise_pixels() -> Vec<u8> {
    let n = NOISE as i32;
    let value = |x: f32, y: f32, px: i32, py: i32, salt: u32| -> f32 {
        let (ix, iy) = (x.floor() as i32, y.floor() as i32);
        let (fx, fy) = (x - x.floor(), y - y.floor());
        let fade = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
        let at = |a: i32, b: i32| unit(hash(a.rem_euclid(px), b.rem_euclid(py), salt));
        let top = at(ix, iy) + (at(ix + 1, iy) - at(ix, iy)) * fade(fx);
        let low = at(ix, iy + 1) + (at(ix + 1, iy + 1) - at(ix, iy + 1)) * fade(fx);
        top + (low - top) * fade(fy)
    };
    let fbm = |u: f32, v: f32, cells: i32, salt: u32| -> f32 {
        let mut sum = 0.0;
        for (octave, weight) in [0.5, 0.27, 0.15, 0.08].into_iter().enumerate() {
            let c = cells << octave;
            sum += weight * value(u * c as f32, v * c as f32, c, c, salt + octave as u32);
        }
        sum
    };
    let mut out = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let (u, v) = (x as f32 / n as f32, y as f32 / n as f32);
            let streaks = value(u * 128.0, v * 8.0, 128, 8, 41) * 0.5
                + value(u * 8.0, v * 128.0, 8, 128, 43) * 0.5;
            let white = unit(hash(x, y, 106));
            for c in [fbm(u, v, 8, 11), fbm(u, v, 32, 23), streaks, white] {
                out.push((c.clamp(0.0, 1.0) * 255.0).round() as u8);
            }
        }
    }
    out
}

// ---- GPU helpers -----------------------------------------------------------------------------

/// The scene's size for a `width` x `height` frame: `scale` of it, or less when the frame is
/// larger than [`FULL_FRAME`]. The composite upscales it and adds the grain at the frame's own
/// size.
fn internal_size(width: u32, height: u32, scale: f64) -> (u32, u32) {
    let pixels = f64::from(width) * f64::from(height);
    let s = scale * (FULL_FRAME / pixels.max(1.0)).sqrt().min(1.0);
    (
        ((f64::from(width) * s).round() as u32).max(1),
        ((f64::from(height) * s).round() as u32).max(1),
    )
}

/// What a texture is made of, apart from its size.
#[derive(Clone, Copy)]
struct Kind {
    format: wgpu::TextureFormat,
    mips: u32,
    layers: u32,
    samples: u32,
    usage: wgpu::TextureUsages,
}

impl Kind {
    const fn sampled(format: wgpu::TextureFormat, mips: u32, layers: u32) -> Kind {
        Kind {
            format,
            mips,
            layers,
            samples: 1,
            usage: wgpu::TextureUsages::TEXTURE_BINDING.union(wgpu::TextureUsages::COPY_DST),
        }
    }

    const fn target(format: wgpu::TextureFormat, samples: u32) -> Kind {
        Kind {
            format,
            mips: 1,
            layers: 1,
            samples,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        }
    }

    const fn read(self) -> Kind {
        Kind {
            usage: self.usage.union(wgpu::TextureUsages::TEXTURE_BINDING),
            ..self
        }
    }
}

fn texture(device: &wgpu::Device, label: &str, size: (u32, u32), kind: Kind) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size.0.max(1),
            height: size.1.max(1),
            depth_or_array_layers: kind.layers,
        },
        mip_level_count: kind.mips,
        sample_count: kind.samples,
        dimension: wgpu::TextureDimension::D2,
        format: kind.format,
        usage: kind.usage,
        view_formats: &[],
    })
}

fn view(t: &wgpu::Texture) -> wgpu::TextureView {
    t.create_view(&wgpu::TextureViewDescriptor::default())
}

fn array_view(t: &wgpu::Texture) -> wgpu::TextureView {
    t.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..wgpu::TextureViewDescriptor::default()
    })
}

/// Upload one mip of one layer.
fn upload(
    card: &Card,
    texture: &wgpu::Texture,
    (mip, layer): (u32, u32),
    size: (u32, u32),
    data: &[u8],
) {
    let bpp = texture.format().block_copy_size(None).unwrap_or(4);
    card.queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: mip,
            origin: wgpu::Origin3d {
                x: 0,
                y: 0,
                z: layer,
            },
            aspect: wgpu::TextureAspect::All,
        },
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size.0 * bpp),
            rows_per_image: Some(size.1),
        },
        wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
    );
}

/// Must match `struct Frame` in `expo.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct FrameUniform {
    view_proj: [[f32; 4]; 4],
    /// xyz = the eye, w = the time.
    cam_pos: [f32; 4],
    /// The view ray of the frame's middle (w = the near plane), and what to add to it at its right
    /// and its top edge.
    cam_fwd: [f32; 4],
    cam_right: [f32; 4],
    cam_up: [f32; 4],
    /// The scene's size and one over it.
    screen: [f32; 4],
    /// The frame's size and one over it.
    out_size: [f32; 4],
    /// x = 1 for the mirror image, -1 for the hall; y = the grain's frame; z = the run's seed,
    /// `0..1`; w = samples per pixel.
    misc: [f32; 4],
    logo: [f32; 4],
    params: [[f32; 4]; PARAMS],
}

struct Targets {
    size: (u32, u32),
    colour: wgpu::TextureView,
    depth: wgpu::TextureView,
    scene: wgpu::TextureView,
    mirror_depth: wgpu::TextureView,
    mirror: Vec<wgpu::TextureView>,
    volume: wgpu::TextureView,
    graded: wgpu::TextureView,
    bloom: Vec<wgpu::TextureView>,
    /// What each pass reads: the mirror's levels, the hall, the volume, the dust, the bloom's way
    /// down and up, the grade, the composite.
    g_none: wgpu::BindGroup,
    g_mirror_down: Vec<wgpu::BindGroup>,
    g_hall: wgpu::BindGroup,
    g_volume: wgpu::BindGroup,
    g_dust: wgpu::BindGroup,
    g_down: Vec<wgpu::BindGroup>,
    g_up: Vec<wgpu::BindGroup>,
    g_grade: wgpu::BindGroup,
    g_composite: wgpu::BindGroup,
}

/// The pipelines that draw the scene file's meshes, by [`Draw::kind`]: solid blocks, cut-out ones
/// (bars, plants), blended ones (glass, light), sails.
struct MeshPipes([wgpu::RenderPipeline; 4]);

/// The scene ([`super::SceneKind::Expo`]). Main thread only. Drop it to free everything.
pub struct ExpoScene {
    data: SceneData,
    input_layout: wgpu::BindGroupLayout,
    hall_group: wgpu::BindGroup,
    mirror_group: wgpu::BindGroup,
    uniforms: [wgpu::Buffer; 2],
    vertices: wgpu::Buffer,
    quads: wgpu::Buffer,
    sail_indices: (wgpu::Buffer, u32),
    /// Stand-ins where a pass reads no colour or no depth.
    dummy: [wgpu::TextureView; 2],
    hall: MeshPipes,
    mirror: MeshPipes,
    mirror_down: wgpu::RenderPipeline,
    volume: wgpu::RenderPipeline,
    dust: wgpu::RenderPipeline,
    bloom_first: wgpu::RenderPipeline,
    bloom_down: wgpu::RenderPipeline,
    bloom_up: wgpu::RenderPipeline,
    grade: wgpu::RenderPipeline,
    composite: wgpu::RenderPipeline,
    /// See [`internal_size`].
    scale: f64,
    targets: Option<Targets>,
}

impl std::fmt::Debug for ExpoScene {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExpoScene")
            .field("quads", &(self.data.vertices.len() / VERTEX / 4))
            .field("targets", &self.targets.as_ref().map(|t| t.size))
            .finish_non_exhaustive()
    }
}

/// How a pipeline differs from the next.
struct PipeSpec<'a> {
    label: &'a str,
    vs: &'a str,
    fs: &'a str,
    format: wgpu::TextureFormat,
    samples: u32,
    blend: Option<wgpu::BlendState>,
    /// `None`: a full-screen pass. Otherwise the mesh's faces, whether depth is written and
    /// whether it reads the vertex buffer.
    mesh: Option<(Option<wgpu::Face>, wgpu::FrontFace, bool, bool)>,
}

const VERTEX_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: VERTEX as u64,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &wgpu::vertex_attr_array![
        0 => Sint16x4, 1 => Sint16x2, 2 => Unorm16x2, 3 => Uint8x4, 4 => Snorm8x4
    ],
};

fn pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    spec: &PipeSpec<'_>,
) -> wgpu::RenderPipeline {
    let buffers = [Some(VERTEX_LAYOUT)];
    let reads_vertices = spec.mesh.is_some_and(|m| m.3);
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(spec.label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(spec.vs),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: if reads_vertices { &buffers } else { &[] },
        },
        primitive: wgpu::PrimitiveState {
            front_face: spec.mesh.map_or(wgpu::FrontFace::Ccw, |m| m.1),
            cull_mode: spec.mesh.and_then(|m| m.0),
            ..wgpu::PrimitiveState::default()
        },
        depth_stencil: spec.mesh.map(|m| wgpu::DepthStencilState {
            format: DEPTH,
            depth_write_enabled: Some(m.2),
            depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: spec.samples,
            ..wgpu::MultisampleState::default()
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(spec.fs),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: spec.format,
                blend: spec.blend,
                // The blended meshes leave the distance in alpha alone.
                write_mask: if spec.blend.is_some() && spec.mesh.is_some() {
                    wgpu::ColorWrites::COLOR
                } else {
                    wgpu::ColorWrites::ALL
                },
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn blend(src: wgpu::BlendFactor, dst: wgpu::BlendFactor) -> wgpu::BlendState {
    let component = wgpu::BlendComponent {
        src_factor: src,
        dst_factor: dst,
        operation: wgpu::BlendOperation::Add,
    };
    wgpu::BlendState {
        color: component,
        alpha: component,
    }
}

fn mesh_pipes(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    label: &str,
    (format, samples): (wgpu::TextureFormat, u32),
    front: wgpu::FrontFace,
) -> MeshPipes {
    let build = |vs, fs, blend, mesh| {
        pipeline(
            device,
            module,
            layout,
            &PipeSpec {
                label,
                vs,
                fs,
                format,
                samples,
                blend,
                mesh: Some(mesh),
            },
        )
    };
    let premultiplied = blend(wgpu::BlendFactor::One, wgpu::BlendFactor::OneMinusSrcAlpha);
    MeshPipes([
        build(
            "vs_block",
            "fs_block",
            None,
            (Some(wgpu::Face::Back), front, true, true),
        ),
        build("vs_block", "fs_cutout", None, (None, front, true, true)),
        build(
            "vs_block",
            "fs_blend",
            Some(premultiplied),
            (None, front, false, true),
        ),
        build("vs_sail", "fs_sail", None, (None, front, true, false)),
    ])
}

/// Record one full-screen pass (or, with `instances`, that many small quads).
fn fullscreen(
    enc: &mut wgpu::CommandEncoder,
    label: &str,
    target: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
    pipeline: &wgpu::RenderPipeline,
    groups: [&wgpu::BindGroup; 2],
    instances: Option<u32>,
) {
    let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
        })],
        ..wgpu::RenderPassDescriptor::default()
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, groups[0], &[]);
    pass.set_bind_group(1, groups[1], &[]);
    match instances {
        Some(count) => pass.draw(0..6, 0..count),
        None => pass.draw(0..3, 0..1),
    }
}

impl ExpoScene {
    /// Build the scene's GPU side.
    #[must_use]
    pub fn new(gpu: &Gpu, init: &SceneInit<'_>) -> ExpoScene {
        ExpoScene::with_parts(gpu, init, SHADER, DATA)
    }

    /// The scene from another shader and scene file than the ones compiled in (the render
    /// harness).
    #[must_use]
    pub fn with_parts(gpu: &Gpu, init: &SceneInit<'_>, wgsl: &str, file: &[u8]) -> ExpoScene {
        ExpoScene::build(&Card::of(gpu), init, wgsl, file).expect(NOT_STOPPED)
    }

    /// The scene, unless `card` is told to stop.
    #[allow(clippy::too_many_lines)] // One constructor: textures, layouts, pipelines.
    pub(super) fn build(
        card: &Card,
        init: &SceneInit<'_>,
        wgsl: &str,
        file: &[u8],
    ) -> Option<ExpoScene> {
        let device = &card.device;
        let data = SceneData::read(file);

        // ---- textures
        let blocks = texture(
            device,
            "expo blocks",
            (LAYER, LAYER),
            Kind::sampled(
                wgpu::TextureFormat::Rgba8UnormSrgb,
                LAYER_MIPS,
                data.layers.len().max(1) as u32,
            ),
        );
        for (layer, spec) in data.layers.iter().enumerate() {
            let pixels = layer_pixels(spec, init.textures);
            let chain = mip_chain(pixels, (LAYER, LAYER), LAYER_MIPS, true);
            for (mip, pixels) in chain.iter().enumerate() {
                let s = LAYER >> mip;
                upload(card, &blocks, (mip as u32, layer as u32), (s, s), pixels);
            }
        }
        let plain = |label: &str, img: &image::RgbaImage| {
            let size = img.dimensions();
            let kind = Kind::sampled(wgpu::TextureFormat::Rgba8Unorm, 1, 1);
            let t = texture(device, label, size, kind);
            upload(card, &t, (0, 0), size, img.as_raw());
            t
        };
        let lightmap = plain("expo lightmap", &data.lightmap);
        let noise_mips = NOISE.ilog2() + 1;
        let noise = texture(
            device,
            "expo noise",
            (NOISE, NOISE),
            Kind::sampled(wgpu::TextureFormat::Rgba8Unorm, noise_mips, 1),
        );
        let chain = mip_chain(noise_pixels(), (NOISE, NOISE), noise_mips, false);
        for (mip, pixels) in chain.iter().enumerate() {
            let s = NOISE >> mip;
            upload(card, &noise, (mip as u32, 0), (s, s), pixels);
        }
        let points = texture(
            device,
            "expo sail points",
            data.sail_grid,
            Kind::sampled(
                wgpu::TextureFormat::Rgba32Float,
                1,
                data.sail_points.len().max(1) as u32,
            ),
        );
        for (shape, p) in data.sail_points.iter().enumerate() {
            let bytes = bytemuck::cast_slice(p);
            upload(card, &points, (0, shape as u32), data.sail_grid, bytes);
        }
        let map_size = data
            .sail_maps
            .first()
            .map_or((1, 1), image::RgbaImage::dimensions);
        let map_mips = map_size.0.min(map_size.1).ilog2() + 1;
        let maps = texture(
            device,
            "expo sail maps",
            map_size,
            Kind::sampled(
                wgpu::TextureFormat::Rgba8Unorm,
                map_mips,
                data.sail_maps.len().max(2) as u32,
            ),
        );
        for (layer, img) in data.sail_maps.iter().enumerate() {
            if img.dimensions() != map_size {
                continue;
            }
            let chain = mip_chain(img.as_raw().clone(), map_size, map_mips, false);
            for (mip, pixels) in chain.iter().enumerate() {
                let size = ((map_size.0 >> mip).max(1), (map_size.1 >> mip).max(1));
                upload(card, &maps, (mip as u32, layer as u32), size, pixels);
            }
        }
        let dummy = [
            Kind::sampled(HDR, 1, 1),
            Kind::target(DEPTH, SAMPLES).read(),
        ]
        .map(|kind| view(&texture(device, "expo dummy", (1, 1), kind)));

        card.go_on()?;

        // ---- buffers
        let buffer = |label: &str, bytes: &[u8], usage: wgpu::BufferUsages| {
            let b = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: bytes.len().max(16).next_multiple_of(4) as u64,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            card.queue.write_buffer(&b, 0, bytes);
            b
        };
        let vertices = buffer("expo vertices", &data.vertices, wgpu::BufferUsages::VERTEX);
        let quad_count = (data.vertices.len() / VERTEX / 4) as u32;
        let quad_indices: Vec<u32> = (0..quad_count)
            .flat_map(|q| [0, 1, 2, 0, 2, 3].map(|c| q * 4 + c))
            .collect();
        let quads = buffer(
            "expo quads",
            bytemuck::cast_slice(&quad_indices),
            wgpu::BufferUsages::INDEX,
        );
        let (gw, gh) = data.sail_grid;
        let sail_quads: Vec<u32> = (0..gh.saturating_sub(1))
            .flat_map(|y| (0..gw.saturating_sub(1)).map(move |x| y * gw + x))
            .flat_map(|i| [i, i + 1, i + gw + 1, i, i + gw + 1, i + gw])
            .collect();
        let sail_indices = (
            buffer(
                "expo sail quads",
                bytemuck::cast_slice(&sail_quads),
                wgpu::BufferUsages::INDEX,
            ),
            sail_quads.len() as u32,
        );
        let uniforms = ["expo frame", "expo mirror frame"].map(|label| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: std::mem::size_of::<FrameUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });

        // ---- bind groups
        let sampler = |label: &str, address: wgpu::AddressMode, mip, anisotropy_clamp| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some(label),
                address_mode_u: address,
                address_mode_v: address,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: mip,
                anisotropy_clamp,
                ..wgpu::SamplerDescriptor::default()
            })
        };
        let (repeat, clamp) = (wgpu::AddressMode::Repeat, wgpu::AddressMode::ClampToEdge);
        let linear = wgpu::MipmapFilterMode::Linear;
        let tile_sampler = sampler("expo tiles", repeat, linear, 4);
        let clamp_sampler = sampler("expo clamp", clamp, linear, 1);
        let both = wgpu::ShaderStages::VERTEX_FRAGMENT;
        let tex = |binding: u32, filterable: bool, view_dimension| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: both,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable },
                view_dimension,
                multisampled: false,
            },
            count: None,
        };
        let samp = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: both,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let d2 = wgpu::TextureViewDimension::D2;
        let d2_array = wgpu::TextureViewDimension::D2Array;
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("expo group0"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: both,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                tex(1, true, d2_array),
                samp(2),
                samp(3),
                tex(4, true, d2),
                tex(5, true, d2),
                tex(6, false, d2_array),
                tex(7, true, d2_array),
            ],
        });
        let input_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("expo group1"),
            entries: &[
                tex(0, true, d2),
                tex(1, true, d2),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: both,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: d2,
                        multisampled: true,
                    },
                    count: None,
                },
                tex(3, true, d2),
            ],
        });
        let views = [
            (1, array_view(&blocks)),
            (4, view(&lightmap)),
            (5, view(&noise)),
            (6, array_view(&points)),
            (7, array_view(&maps)),
        ];
        let frame_group = |uniform: &wgpu::Buffer| {
            let mut entries = vec![
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&tile_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&clamp_sampler),
                },
            ];
            entries.extend(views.iter().map(|(binding, v)| wgpu::BindGroupEntry {
                binding: *binding,
                resource: wgpu::BindingResource::TextureView(v),
            }));
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("expo group0"),
                layout: &frame_layout,
                entries: &entries,
            })
        };
        let hall_group = frame_group(&uniforms[0]);
        let mirror_group = frame_group(&uniforms[1]);

        // ---- pipelines
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("expo layout"),
            bind_group_layouts: &[Some(&frame_layout), Some(&input_layout)],
            immediate_size: 0,
        });
        card.go_on()?;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("expo"),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });
        let full = |label: &str, fs: &str, format, blend| {
            pipeline(
                device,
                &module,
                &layout,
                &PipeSpec {
                    label,
                    vs: if fs == "fs_dust" {
                        "vs_dust"
                    } else {
                        "vs_fullscreen"
                    },
                    fs,
                    format,
                    samples: 1,
                    blend,
                    mesh: None,
                },
            )
        };
        let additive = blend(wgpu::BlendFactor::One, wgpu::BlendFactor::One);
        let hall = mesh_pipes(
            device,
            &module,
            &layout,
            "expo hall",
            (STORED, SAMPLES),
            wgpu::FrontFace::Ccw,
        );
        card.go_on()?;
        let mirror = mesh_pipes(
            device,
            &module,
            &layout,
            "expo mirror",
            (HDR, 1),
            wgpu::FrontFace::Cw,
        );
        card.go_on()?;
        Some(ExpoScene {
            hall,
            mirror,
            mirror_down: full("expo mirror blur", "fs_mirror_down", HDR, None),
            volume: full("expo volume", "fs_volume", HDR, None),
            dust: full("expo dust", "fs_dust", STORED, Some(additive)),
            bloom_first: full("expo bloom first", "fs_bloom_first", HDR, None),
            bloom_down: full("expo bloom down", "fs_bloom_down", HDR, None),
            bloom_up: full("expo bloom up", "fs_bloom_up", HDR, Some(additive)),
            grade: full("expo grade", "fs_grade", STORED, None),
            composite: full("expo composite", "fs_composite", SCENE_FORMAT, None),
            data,
            input_layout,
            hall_group,
            mirror_group,
            uniforms,
            vertices,
            quads,
            sail_indices,
            dummy,
            scale: match card.device_type {
                wgpu::DeviceType::IntegratedGpu => SCENE_SCALE_BUILT_IN,
                _ => SCENE_SCALE,
            },
            targets: None,
        })
    }

    fn ensure_targets(&mut self, gpu: &Gpu, size: (u32, u32)) {
        if self.targets.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        self.targets = None;
        let part = |n: u32| ((size.0 / n).max(1), (size.1 / n).max(1));
        let hdr = Kind::target(HDR, 1).read();
        let target = |label: &str, size, kind| view(&texture(&gpu.device, label, size, kind));
        let colour = target("expo colour", size, Kind::target(STORED, SAMPLES));
        let depth = target("expo depth", size, Kind::target(DEPTH, SAMPLES).read());
        let scene = target("expo hall", size, Kind::target(STORED, 1).read());
        let stored = Kind::target(STORED, 1).read();
        let graded = target("expo graded", size, stored);
        let volume = target("expo volume", part(4), hdr);
        let mirror_size = part(2);
        let mirror_depth = target("expo mirror depth", mirror_size, Kind::target(DEPTH, 1));
        let levels = MIRROR_LEVELS.min(mirror_size.0.min(mirror_size.1).ilog2() + 1);
        let mirror_tex = texture(
            &gpu.device,
            "expo mirror",
            mirror_size,
            Kind {
                mips: levels,
                ..hdr
            },
        );
        let mirror: Vec<wgpu::TextureView> = (0..levels)
            .map(|mip| {
                mirror_tex.create_view(&wgpu::TextureViewDescriptor {
                    base_mip_level: mip,
                    mip_level_count: Some(1),
                    ..wgpu::TextureViewDescriptor::default()
                })
            })
            .collect();
        let bloom: Vec<wgpu::TextureView> = (1..=BLOOM_LEVELS)
            .map(|i| target("expo bloom", part(1 << i), hdr))
            .collect();
        let [none, no_depth] = &self.dummy;
        let group_of = |a: &wgpu::TextureView,
                        b: &wgpu::TextureView,
                        depth: &wgpu::TextureView,
                        c: &wgpu::TextureView| {
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("expo group1"),
                layout: &self.input_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(a),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(b),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(depth),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(c),
                    },
                ],
            })
        };
        let group = |a, b| group_of(a, b, no_depth, none);
        self.targets = Some(Targets {
            size,
            g_none: group(none, none),
            g_mirror_down: mirror.windows(2).map(|w| group(&w[0], none)).collect(),
            g_hall: group(&view(&mirror_tex), none),
            g_volume: group_of(none, none, &depth, none),
            g_dust: group_of(none, &volume, &depth, none),
            g_down: std::iter::once(group(&scene, &volume))
                .chain(bloom.windows(2).map(|w| group(&w[0], none)))
                .collect(),
            g_up: bloom.windows(2).map(|w| group(&w[1], none)).collect(),
            g_grade: group_of(&scene, &bloom[0], no_depth, &volume),
            g_composite: group(&graded, none),
            colour,
            depth,
            scene,
            mirror_depth,
            mirror,
            volume,
            graded,
            bloom,
        });
    }

    fn write_uniforms(&self, gpu: &Gpu, size: (u32, u32), frame: &SceneFrame) {
        let aspect = size.0 as f32 / size.1.max(1) as f32;
        let t = f64::from(frame.time_s.max(0.0));
        let (eye, target, fov_y) = self.data.camera(t, aspect);
        let fwd = (target - eye).normalize_or(Vec3::NEG_Z);
        let tan_y = (fov_y * 0.5).tan();
        let right = fwd.cross(Vec3::Y).normalize_or(Vec3::X);
        let up = right.cross(fwd);
        let proj =
            glam::camera::rh::proj::directx::perspective_infinite_reverse(fov_y, aspect, NEAR);
        let world_to_view = glam::camera::rh::view::look_at_mat4(eye, target, Vec3::Y);
        let inverse = |(w, h): (u32, u32)| {
            let (w, h) = (w.max(1) as f32, h.max(1) as f32);
            [w, h, 1.0 / w, 1.0 / h]
        };
        let grain_frame = (t * 24.0).floor() % 4096.0;
        let mirror_size = ((size.0 / 2).max(1), (size.1 / 2).max(1));
        // The mirror image is the hall turned over at the floor, seen from the same eye; what
        // depends on the view there needs the eye turned over with it.
        let flip = Mat4::from_scale(Vec3::new(1.0, -1.0, 1.0));
        for (buffer, mirrored) in self.uniforms.iter().zip([false, true]) {
            let world = if mirrored { flip } else { Mat4::IDENTITY };
            let y = if mirrored { -1.0 } else { 1.0 };
            let turned = |v: Vec3, w: f32| [v.x, v.y * y, v.z, w];
            let u = FrameUniform {
                view_proj: (proj * world_to_view * world).to_cols_array_2d(),
                cam_pos: turned(eye, t as f32),
                cam_fwd: turned(fwd, NEAR),
                cam_right: turned(right * (tan_y * aspect), 0.0),
                cam_up: turned(up * tan_y, 0.0),
                screen: inverse(if mirrored { mirror_size } else { size }),
                out_size: inverse((frame.width, frame.height)),
                misc: [
                    -y,
                    grain_frame as f32,
                    unit(hash(frame.seed as i32, 0, 9)),
                    if mirrored { 1.0 } else { SAMPLES as f32 },
                ],
                logo: frame.logo,
                params: self.data.params,
            };
            gpu.queue.write_buffer(buffer, 0, bytemuck::bytes_of(&u));
        }
    }

    /// Draw the scene file's meshes that belong to the pass `bit`.
    fn draw_meshes(&self, pass: &mut wgpu::RenderPass<'_>, pipes: &MeshPipes, bit: u32) {
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        for draw in &self.data.draws {
            let Some(pipe) = pipes.0.get(draw.kind as usize) else {
                continue;
            };
            if draw.passes & bit == 0 || draw.count == 0 {
                continue;
            }
            pass.set_pipeline(pipe);
            let range = draw.first..draw.first + draw.count;
            if draw.kind == 3 {
                let (indices, count) = &self.sail_indices;
                pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..*count, 0, range);
            } else {
                pass.set_index_buffer(self.quads.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(range.start * 6..range.end * 6, 0, 0..1);
            }
        }
    }
}

/// Begin a pass that draws meshes: `resolve` is where a multisampled `colour` ends up (its depth is
/// kept: the air reads it).
fn mesh_pass<'e>(
    enc: &'e mut wgpu::CommandEncoder,
    label: &str,
    colour: &wgpu::TextureView,
    resolve: Option<&wgpu::TextureView>,
    depth: &wgpu::TextureView,
) -> wgpu::RenderPass<'e> {
    enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: colour,
            depth_slice: None,
            resolve_target: resolve,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                }),
                store: if resolve.is_some() {
                    wgpu::StoreOp::Discard
                } else {
                    wgpu::StoreOp::Store
                },
            },
        })],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: depth,
            depth_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Clear(0.0),
                store: if resolve.is_some() {
                    wgpu::StoreOp::Store
                } else {
                    wgpu::StoreOp::Discard
                },
            }),
            stencil_ops: None,
        }),
        ..wgpu::RenderPassDescriptor::default()
    })
}

impl Scene for ExpoScene {
    fn name(&self) -> &'static str {
        "expo"
    }

    fn render(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        frame: &SceneFrame,
    ) {
        let size = internal_size(frame.width.max(1), frame.height.max(1), self.scale);
        self.ensure_targets(gpu, size);
        self.write_uniforms(gpu, size, frame);
        let Some(t) = self.targets.as_ref() else {
            return;
        };
        let (hall, clear) = (
            &self.hall_group,
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
        );
        {
            let mut pass = mesh_pass(enc, "expo mirror", &t.mirror[0], None, &t.mirror_depth);
            pass.set_bind_group(0, &self.mirror_group, &[]);
            pass.set_bind_group(1, &t.g_none, &[]);
            self.draw_meshes(&mut pass, &self.mirror, 2);
        }
        for (to, from) in t.mirror[1..].iter().zip(&t.g_mirror_down) {
            let label = "expo mirror blur";
            fullscreen(enc, label, to, clear, &self.mirror_down, [hall, from], None);
        }
        {
            let mut pass = mesh_pass(enc, "expo hall", &t.colour, Some(&t.scene), &t.depth);
            pass.set_bind_group(0, hall, &[]);
            pass.set_bind_group(1, &t.g_hall, &[]);
            self.draw_meshes(&mut pass, &self.hall, 1);
        }
        let mut full = |label, to, load, pipe, from| {
            let dust = (label == "expo dust").then_some(DUST);
            fullscreen(enc, label, to, load, pipe, [hall, from], dust);
        };
        let keep = wgpu::LoadOp::Load;
        full("expo volume", &t.volume, clear, &self.volume, &t.g_volume);
        full("expo dust", &t.scene, keep, &self.dust, &t.g_dust);
        for (i, (to, from)) in t.bloom.iter().zip(&t.g_down).enumerate() {
            let pipe = if i == 0 {
                &self.bloom_first
            } else {
                &self.bloom_down
            };
            full("expo bloom", to, clear, pipe, from);
        }
        for (to, from) in t.bloom.iter().zip(&t.g_up).rev() {
            full("expo bloom", to, keep, &self.bloom_up, from);
        }
        full("expo grade", &t.graded, clear, &self.grade, &t.g_grade);
        full(
            "expo composite",
            target,
            clear,
            &self.composite,
            &t.g_composite,
        );
    }

    /// Every target of the frame's size: made again on the next frame.
    fn release_gpu_memory(&mut self) {
        self.targets = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_draws_at_three_quarters_and_never_above_its_cap() {
        assert_eq!(internal_size(1920, 1080, SCENE_SCALE), (1440, 810));
        assert_eq!(internal_size(1280, 720, SCENE_SCALE), (960, 540));
        assert_eq!(internal_size(1920, 1080, SCENE_SCALE_BUILT_IN), (1152, 648));
        for (w, h) in [(3840, 2160), (2560, 1440), (3440, 1440)] {
            let (iw, ih) = internal_size(w, h, SCENE_SCALE);
            let pixels = f64::from(iw) * f64::from(ih);
            assert!(pixels <= 1440.0 * 810.0 * 1.01, "{w}x{h}");
        }
        assert_eq!(internal_size(1, 1, SCENE_SCALE), (1, 1));
    }

    #[test]
    fn the_scene_file_is_whole() {
        let data = SceneData::read(DATA);
        let quads = data.vertices.len() / VERTEX / 4;
        assert!(quads > 1000 && quads * 4 < 1 << 16, "{quads} quads");
        assert_eq!(data.vertices.len(), quads * 4 * VERTEX);
        for draw in &data.draws {
            let end = (draw.first + draw.count) as usize;
            let there = if draw.kind == 3 {
                data.params[20][0] as usize
            } else {
                quads
            };
            assert!(draw.count > 0 && end <= there, "{draw:?}");
        }
        // Every layer is a rectangle of a listed texture, and every listed texture is shown.
        let mut shown = vec![false; JAR_TEXTURES.len()];
        for layer in &data.layers {
            shown[layer.path] = true;
            assert!(
                layer.rect[2] <= LAYER && layer.rect[3] <= LAYER,
                "{layer:?}"
            );
        }
        for (path, shown) in JAR_TEXTURES.iter().zip(shown) {
            assert!(shown, "{path} is read but not shown");
        }
        let last = data.vertices.chunks_exact(VERTEX).map(|v| v[16]).max();
        assert!(last.is_some_and(|l| usize::from(l) < data.layers.len()));
        assert_eq!(data.sail_points.len() * 2, data.sail_maps.len());
        for points in &data.sail_points {
            assert_eq!(points.len(), (data.sail_grid.0 * data.sail_grid.1) as usize);
        }
        assert!(data.lightmap.width() > 512 && data.sail_maps.iter().all(|m| m.width() > 128));
        let numbers = data.params.as_flattened();
        assert!(numbers.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn the_camera_never_jumps() {
        let data = SceneData::read(DATA);
        for aspect in [4.0 / 3.0, 16.0 / 9.0, 64.0 / 27.0] {
            for hour in [0.0, 1.0, 9.0] {
                let mut last = data.camera(hour * 3600.0, aspect);
                for frame in 1..36_000 {
                    let now = data.camera(hour * 3600.0 + f64::from(frame) / 60.0, aspect);
                    let step = (now.0 - last.0).length().max((now.1 - last.1).length());
                    assert!(
                        step < 0.004,
                        "{step} blocks in a frame, {frame} after {hour} h"
                    );
                    assert!((now.2 - last.2).abs() < 1e-6);
                    last = now;
                }
            }
        }
    }

    #[test]
    fn a_broken_file_is_an_empty_hall() {
        for data in [
            &b""[..],
            b"EXPO",
            b"EXPOMESH\xff\xff\xff\xffabc",
            &DATA[..DATA.len() / 3],
        ] {
            let read = SceneData::read(data);
            assert_eq!(read.vertices.len() % (4 * VERTEX), 0);
        }
    }

    #[test]
    fn the_noise_uses_its_range() {
        let px = noise_pixels();
        assert_eq!(px.len(), (NOISE * NOISE * 4) as usize);
        for k in 0..4 {
            let (lo, hi) = px
                .chunks(4)
                .fold((255_u8, 0_u8), |(lo, hi), c| (lo.min(c[k]), hi.max(c[k])));
            assert!(lo < 90 && hi > 165, "channel {k}: {lo}..{hi}");
        }
    }
}
