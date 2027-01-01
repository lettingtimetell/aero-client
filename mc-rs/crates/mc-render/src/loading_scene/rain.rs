//! A stairway garden of blocks in the evening rain.
//!
//! Lawns and wild banks of grass, ferns and flowers, a few stones for a path, a stair with small
//! lamps in its side walls and a lit doorway at its top, a slanted glass roof over a bench, a dark
//! pool, trees in the mist behind. All of it is made of vanilla blocks and plants (their textures
//! come from the player's own 1.8.9 jar, [`JAR_TEXTURES`]); the rain and the wet are the realistic
//! part: streaks in depth lit by the lamps, rings and splashes, puddles that mirror the scene, drops
//! on the blades, drops and rivulets on the glass, mist.
//!
//! # The world file
//!
//! `mc-rs/tools/title-scenes/rain.py` builds the scene and bakes its light once, into
//! `rain/world.png` (quads, lamps, camera, rain cover; see [`World`]) and `rain/light.png` (the light
//! map: sky, lamps, doorway, the one lamp that blinks). Neither holds any texel of the game.
//!
//! # How it is drawn
//!
//! 1. the rings of the drops, into a tiling slope texture;
//! 2. the scene mirrored in the lawn's level, at half size, for the puddles and the wet stone;
//! 3. the scene, 4x multisampled;
//! 4. the lamps' glow and the drifting mist, at quarter size;
//! 5. a blur chain of the scene, seen through the wet glass;
//! 6. scene and mist together, then the glass roof, the rain, the splashes and the drips;
//! 7. bloom, and the composite: upscale, tone map, grade, grain.
//!
//! Everything moves as a function of the clock: there is no simulation state.

use std::borrow::Cow;

use glam::camera::rh::proj::directx::perspective_infinite_reverse;
use glam::camera::rh::view::look_to_mat4;
use glam::{Mat4, Vec3};
use wgpu::util::DeviceExt;

use super::build::Card;
use super::{JarTextures, Scene, SceneFrame, SceneInit, NOT_STOPPED, SCENE_FORMAT};
use crate::Gpu;

/// The vanilla textures the scene reads from the jar (relative to `assets/minecraft/`). The world
/// file names them without the folder and the ending.
pub const JAR_TEXTURES: &[&str] = &[
    "textures/blocks/anvil_base.png",
    "textures/blocks/bookshelf.png",
    "textures/blocks/grass_top.png",
    "textures/blocks/grass_side_overlay.png",
    "textures/blocks/double_plant_grass_bottom.png",
    "textures/blocks/double_plant_grass_top.png",
    "textures/blocks/double_plant_syringa_bottom.png",
    "textures/blocks/double_plant_syringa_top.png",
    "textures/blocks/flower_oxeye_daisy.png",
    "textures/blocks/flower_blue_orchid.png",
    "textures/blocks/flower_allium.png",
    "textures/blocks/redstone_lamp_on.png",
    "textures/blocks/stone.png",
    "textures/blocks/planks_big_oak.png",
    "textures/blocks/planks_oak.png",
    "textures/blocks/glass.png",
    "textures/entity/wolf/wolf_tame.png",
    "textures/entity/wolf/wolf_collar.png",
    "textures/blocks/fern.png",
    "textures/blocks/double_plant_fern_bottom.png",
    "textures/blocks/double_plant_fern_top.png",
    "textures/blocks/tallgrass.png",
    "textures/blocks/waterlily.png",
    "textures/blocks/vine.png",
    "textures/blocks/stone_andesite_smooth.png",
    "textures/blocks/sandstone_top.png",
    "textures/blocks/stone_slab_top.png",
    "textures/blocks/stone_slab_side.png",
    "textures/blocks/sandstone_smooth.png",
    "textures/blocks/dirt.png",
    "textures/blocks/cobblestone_mossy.png",
    "textures/blocks/gravel.png",
    "textures/blocks/stonebrick.png",
    "textures/blocks/planks_spruce.png",
    "textures/blocks/log_big_oak.png",
    "textures/blocks/leaves_jungle.png",
    "textures/blocks/leaves_oak.png",
    "textures/blocks/log_jungle.png",
    "textures/blocks/log_jungle_top.png",
    "textures/blocks/log_big_oak_top.png",
    "textures/blocks/leaves_big_oak.png",
];

const SHADER: &str = include_str!("rain.wgsl");
const WORLD: &[u8] = include_bytes!("rain/world.png");
const LIGHT: &[u8] = include_bytes!("rain/light.png");

const HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const SLOPES: wgpu::TextureFormat = wgpu::TextureFormat::Rg16Float;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const SAMPLES: u32 = 4;
/// The most pixels the scene is drawn with. Larger frames are upscaled by the composite.
const MOST: f64 = 1440.0 * 810.0;
/// The same for the graphics part of a processor, which has a tenth of a graphics card's speed or
/// less.
const MOST_BUILT_IN: f64 = 960.0 * 540.0;
const BLOOM_LEVELS: usize = 5;
const BLUR_LEVELS: u32 = 3;
const MIRROR_LEVELS: u32 = 5;
const RIPPLE_SIZE: u32 = 512;
const RIPPLE_LEVELS: u32 = 5;
/// Block textures are held four times enlarged, so that linear filtering keeps the texels square.
const TEXEL_ZOOM: u32 = 4;
const LAYER_SIZE: u32 = 64;
const LAYER_MIPS: u32 = 7;
const NOISE: u32 = 256;
const MAX_LAMPS: usize = 24;
const QUAD_BYTES: usize = 44;
const NEAR: f32 = 0.1;

/// The scene's shipped files, or edited copies of them (render harnesses).
#[derive(Debug, Clone)]
pub struct RainAssets {
    /// The shader.
    pub wgsl: Cow<'static, str>,
    /// `world.png`.
    pub world: Cow<'static, [u8]>,
    /// `light.png`.
    pub light: Cow<'static, [u8]>,
    /// The most pixels to draw the scene with, instead of what suits the graphics card.
    pub most: Option<f64>,
}

impl Default for RainAssets {
    fn default() -> Self {
        RainAssets {
            wgsl: Cow::Borrowed(SHADER),
            world: Cow::Borrowed(WORLD),
            light: Cow::Borrowed(LIGHT),
            most: None,
        }
    }
}

/// The world file, unpacked. Little endian, in this order:
///
/// * `RGS2`, then ten `u32`: solid, cut-out and glass quads, lamps, textures, the cover map's
///   width and depth, the light map's width and height, 0;
/// * four `u32`: how many rings, rain streaks, splashes and drips are drawn;
/// * 16 `vec4<f32>` of parameters: 0 eye and view height, 1 the point looked at and the mirror's
///   height, 2 and 3 their slow drift, the rest is the shader's (`F.params`);
/// * per lamp eight `f32`: position, power, facing, kind;
/// * per texture a length byte and its name;
/// * the cover map: the height at which rain stops, per quarter block, `(y + 8) * 8` as a byte;
/// * the quads, [`QUAD_BYTES`] each, stored as byte planes (all first bytes, all second bytes, ...).
#[derive(Debug, Default)]
pub struct World {
    /// Solid, cut-out and glass quads, in drawing order.
    pub quads: [u32; 3],
    /// Rings, rain streaks, splashes, drips.
    pub effects: [u32; 4],
    /// The scene's parameters.
    pub params: [[f32; 4]; 16],
    /// The lamps.
    pub lamps: Vec<[f32; 8]>,
    /// The vanilla textures by layer, without folder and ending (`blocks/stone`).
    pub textures: Vec<String>,
    /// The cover map: width, depth, heights.
    pub cover: (u32, u32, Vec<u8>),
    /// The light map's size.
    pub light: (u32, u32),
    /// The quads' bytes, one record after the other.
    pub records: Vec<u8>,
}

/// Reads the bytes of an unpacked world file in order.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if n > self.0.len() {
            return None;
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Some(head)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn f32s<const N: usize>(&mut self) -> Option<[f32; N]> {
        let mut out = [0.0; N];
        for v in &mut out {
            *v = f32::from_bits(self.u32()?);
        }
        Some(out)
    }
}

impl World {
    /// Unpack `world.png`; `None` when it is damaged.
    #[must_use]
    pub fn read(png: &[u8]) -> Option<World> {
        let image = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?;
        let bytes = image.into_rgba8().into_raw();
        let mut r = Reader(&bytes);
        if r.take(4)? != b"RGS2" {
            return None;
        }
        let mut head = [0_u32; 14];
        for v in &mut head {
            *v = r.u32()?;
        }
        let [solid, cut, glass, lamps, textures, cw, cd, lw, lh, _, rings, rain, splashes, drips] =
            head;
        let mut params = [[0.0; 4]; 16];
        for p in &mut params {
            *p = r.f32s()?;
        }
        let lamps = (0..lamps).map(|_| r.f32s()).collect::<Option<_>>()?;
        let textures = (0..textures)
            .map(|_| {
                let n = r.take(1)?[0] as usize;
                String::from_utf8(r.take(n)?.to_vec()).ok()
            })
            .collect::<Option<_>>()?;
        let cover = r.take((cw as usize).checked_mul(cd as usize)?)?.to_vec();
        let count = solid.checked_add(cut)?.checked_add(glass)? as usize;
        let planes = r.take(count.checked_mul(QUAD_BYTES)?)?;
        let mut records = vec![0_u8; planes.len()];
        for (k, plane) in planes.chunks_exact(count.max(1)).enumerate() {
            for (i, byte) in plane.iter().enumerate() {
                records[i * QUAD_BYTES + k] = *byte;
            }
        }
        Some(World {
            quads: [solid, cut, glass],
            effects: [rings, rain, splashes, drips],
            params,
            lamps,
            textures,
            cover: (cw, cd, cover),
            light: (lw, lh),
            records,
        })
    }
}

/// What every pass reads (`Frame` in `rain.wgsl`).
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct FrameUniform {
    view_proj: [[f32; 4]; 4],
    mirror_view_proj: [[f32; 4]; 4],
    eye: [f32; 4],
    right: [f32; 4],
    up: [f32; 4],
    fwd: [f32; 4],
    size: [f32; 4],
    out: [f32; 4],
    extra: [f32; 4],
    params: [[f32; 4]; 16],
    lamps: [[f32; 4]; MAX_LAMPS * 2],
}

/// The screen-sized targets and the bind groups that read them.
struct Targets {
    size: (u32, u32),
    msaa: wgpu::TextureView,
    depth: wgpu::TextureView,
    scene: wgpu::TextureView,
    mirror_depth: wgpu::TextureView,
    /// The mirrored scene's mip levels, each as a target.
    mirror: Vec<wgpu::TextureView>,
    haze: wgpu::TextureView,
    blur: Vec<wgpu::TextureView>,
    hdr: wgpu::TextureView,
    bloom: Vec<wgpu::TextureView>,
    g_mirror_down: Vec<wgpu::BindGroup>,
    g_scene: wgpu::BindGroup,
    g_haze: wgpu::BindGroup,
    g_blur_down: Vec<wgpu::BindGroup>,
    g_merge: wgpu::BindGroup,
    g_glass: wgpu::BindGroup,
    g_bloom_down: Vec<wgpu::BindGroup>,
    g_bloom_up: Vec<wgpu::BindGroup>,
    g_composite: wgpu::BindGroup,
}

struct Pipelines {
    ripple: wgpu::RenderPipeline,
    ripple_down: wgpu::RenderPipeline,
    mirror: wgpu::RenderPipeline,
    mirror_cut: wgpu::RenderPipeline,
    mirror_sky: wgpu::RenderPipeline,
    solid: wgpu::RenderPipeline,
    cut: wgpu::RenderPipeline,
    sky: wgpu::RenderPipeline,
    haze: wgpu::RenderPipeline,
    down: wgpu::RenderPipeline,
    merge: wgpu::RenderPipeline,
    glass: wgpu::RenderPipeline,
    rain: wgpu::RenderPipeline,
    splash: wgpu::RenderPipeline,
    drip: wgpu::RenderPipeline,
    bloom_down: wgpu::RenderPipeline,
    bloom_up: wgpu::RenderPipeline,
    composite: wgpu::RenderPipeline,
}

/// The scene ([`super::SceneKind::Rain`]).
pub struct RainScene {
    world: World,
    pipes: Pipelines,
    inputs: wgpu::BindGroupLayout,
    frame_group: wgpu::BindGroup,
    g_none: wgpu::BindGroup,
    uniform: wgpu::Buffer,
    quads: wgpu::Buffer,
    dummy: wgpu::TextureView,
    dummy_depth: wgpu::TextureView,
    /// The rings' slope texture: the whole chain, and each level as a target.
    ripple: wgpu::TextureView,
    ripple_mips: Vec<wgpu::TextureView>,
    g_ripple_down: Vec<wgpu::BindGroup>,
    targets: Option<Targets>,
    vanilla: usize,
    /// The most pixels the scene is drawn with here.
    most: f64,
}

impl std::fmt::Debug for RainScene {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RainScene")
            .field("quads", &self.world.quads)
            .field("textures", &self.world.textures.len())
            .field("vanilla", &self.vanilla)
            .field("targets", &self.targets.as_ref().map(|t| t.size))
            .finish_non_exhaustive()
    }
}

// ------------------------------------------------------------------------------------ textures

fn hash(x: u32, y: u32, salt: u32) -> f32 {
    let mut h =
        x.wrapping_mul(0x8da6_b343) ^ y.wrapping_mul(0xd816_3841) ^ salt.wrapping_mul(0xcb1a_b31f);
    h ^= h >> 16;
    h = h.wrapping_mul(0x7feb_352d);
    h ^= h >> 15;
    h = h.wrapping_mul(0x846c_a68b);
    h ^= h >> 16;
    (h >> 8) as f32 / 16_777_216.0
}

/// Gradient noise that repeats every `period` cells, about 0..1.
fn periodic_noise(x: f32, y: f32, period: u32, salt: u32) -> f32 {
    let (ix, iy) = (x.floor(), y.floor());
    let (fx, fy) = (x - ix, y - iy);
    let dot = |ox: u32, oy: u32| {
        let (cx, cy) = ((ix as u32 + ox) % period, (iy as u32 + oy) % period);
        let a = hash(cx, cy, salt) * std::f32::consts::TAU;
        a.cos() * (fx - ox as f32) + a.sin() * (fy - oy as f32)
    };
    let fade = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let (u, v) = (fade(fx), fade(fy));
    let top = dot(0, 0) + (dot(1, 0) - dot(0, 0)) * u;
    let bottom = dot(0, 1) + (dot(1, 1) - dot(0, 1)) * u;
    (top + (bottom - top) * v) * 0.72 + 0.5
}

/// The tiling noise: R and G two soft fractals, B and A white noise.
fn noise_pixels() -> Vec<u8> {
    let n = NOISE;
    let mut out = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let (u, v) = (x as f32 / n as f32, y as f32 / n as f32);
            let fractal = |base: u32, salt: u32| {
                let mut sum = 0.0;
                let mut weight = 0.5;
                for octave in 0..4 {
                    let cells = base << octave;
                    let c = cells as f32;
                    sum += (periodic_noise(u * c, v * c, cells, salt + octave) - 0.5) * weight;
                    weight *= 0.5;
                }
                (sum * 1.7 + 0.5).clamp(0.0, 1.0)
            };
            for c in [
                fractal(4, 11),
                fractal(8, 31),
                hash(x, y, 71),
                hash(x, y, 72),
            ] {
                out.push((c * 255.0).round() as u8);
            }
        }
    }
    out
}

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

/// The mip chain of a square RGBA image. With `srgb` the colours are averaged as light and weighted
/// by their alpha, so that the empty parts of a leaf do not darken it.
fn mip_chain(level0: Vec<u8>, size: u32, levels: u32, srgb: bool) -> Vec<Vec<u8>> {
    let mut chain = vec![level0];
    let mut s = size as usize;
    for _ in 1..levels {
        let prev = chain.last().expect("level 0");
        let half = (s / 2).max(1);
        let mut next = vec![0_u8; half * half * 4];
        for y in 0..half {
            for x in 0..half {
                let at = |dx: usize, dy: usize| {
                    let i = ((2 * y + dy).min(s - 1) * s + (2 * x + dx).min(s - 1)) * 4;
                    [prev[i], prev[i + 1], prev[i + 2], prev[i + 3]]
                };
                let four = [at(0, 0), at(1, 0), at(0, 1), at(1, 1)];
                let average =
                    |k: usize| ((four.iter().map(|t| u32::from(t[k])).sum::<u32>() + 2) / 4) as u8;
                let out = &mut next[(y * half + x) * 4..][..4];
                for (k, c) in out.iter_mut().enumerate() {
                    *c = if srgb && k < 3 {
                        let weight = |t: &[u8; 4]| f32::from(t[3]) + 0.01;
                        let sum: f32 = four.iter().map(|t| to_linear(t[k]) * weight(t)).sum();
                        to_srgb(sum / four.iter().map(weight).sum::<f32>())
                    } else {
                        average(k)
                    };
                }
            }
        }
        chain.push(next);
        s = half;
    }
    chain
}

/// One layer of the block texture array, and whether it is the jar's own texture: its first frame,
/// enlarged to fill the layer (an entity texture is as wide as a layer and keeps its place).
/// Without it a plain colour close to the vanilla texture's, cut out where the shape matters.
fn layer_pixels(jar: &JarTextures, name: &str) -> (Vec<u8>, bool) {
    let n = LAYER_SIZE;
    let mut out = Vec::with_capacity((n * n * 4) as usize);
    let image = jar.get(&format!("textures/{name}.png")).filter(|i| {
        i.width > 0 && i.height > 0 && i.rgba.len() == (i.width * i.height * 4) as usize
    });
    if let Some(image) = image {
        let zoom = if name.starts_with("entity/") {
            1.0
        } else {
            image.width as f32 / n as f32
        };
        for y in 0..n {
            for x in 0..n {
                let (sx, sy) = ((x as f32 * zoom) as u32, (y as f32 * zoom) as u32);
                let inside = sx < image.width && sy < image.height;
                out.extend(if inside { image.texel(sx, sy) } else { [0; 4] });
            }
        }
        return (out, true);
    }
    let has = |part: &str| name.contains(part);
    let (rgb, holes) = if has("lamp") {
        ([222_u8, 160, 90], 0.0)
    } else if has("lily") {
        ([128, 128, 128], 0.0)
    } else if has("leaves") || has("fern") || has("vine") {
        ([128, 128, 128], 0.35)
    } else if has("tallgrass") || has("plant") || has("overlay") {
        ([140, 140, 140], 0.5)
    } else if has("grass_top") {
        ([147, 147, 147], 0.0)
    } else if has("flower") {
        ([150, 160, 170], 0.8)
    } else if has("glass") {
        ([220, 238, 240], 0.9)
    } else if has("collar") {
        ([0, 0, 0], 1.0)
    } else if has("wolf") {
        ([206, 198, 194], 0.0)
    } else if has("sandstone") {
        ([216, 207, 156], 0.0)
    } else if has("planks") || has("log") || has("dirt") {
        ([72, 52, 32], 0.0)
    } else if has("anvil") {
        ([62, 60, 62], 0.0)
    } else {
        ([130, 130, 132], 0.0)
    };
    for y in 0..n {
        for x in 0..n {
            let (tx, ty) = (x / TEXEL_ZOOM, y / TEXEL_ZOOM);
            let shade = 0.86 + 0.24 * hash(tx, ty, 5);
            out.extend(rgb.map(|c| (f32::from(c) * shade).min(255.0) as u8));
            out.push(if hash(tx, ty, 9) < holes { 0 } else { 255 });
        }
    }
    (out, false)
}

/// A texture to fill once: per layer its mip levels.
struct Upload<'a> {
    label: &'a str,
    size: (u32, u32),
    format: wgpu::TextureFormat,
    bytes_per_texel: u32,
    layers: Vec<Vec<Vec<u8>>>,
}

fn upload(card: &Card, up: &Upload<'_>) -> wgpu::TextureView {
    let layers = up.layers.len().max(1) as u32;
    let mips = up.layers.first().map_or(1, Vec::len).max(1) as u32;
    let texture = card.device.create_texture(&wgpu::TextureDescriptor {
        label: Some(up.label),
        size: wgpu::Extent3d {
            width: up.size.0,
            height: up.size.1,
            depth_or_array_layers: layers,
        },
        mip_level_count: mips,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: up.format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (layer, chain) in up.layers.iter().enumerate() {
        for (mip, data) in chain.iter().enumerate() {
            let (w, h) = ((up.size.0 >> mip).max(1), (up.size.1 >> mip).max(1));
            card.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &texture,
                    mip_level: mip as u32,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: 0,
                        z: layer as u32,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w * up.bytes_per_texel),
                    rows_per_image: Some(h),
                },
                wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
        }
    }
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

/// A render target that is read afterwards: the view of all its levels, and one view per level.
fn target(
    device: &wgpu::Device,
    label: &str,
    size: (u32, u32),
    format: wgpu::TextureFormat,
    mips: u32,
) -> (wgpu::TextureView, Vec<wgpu::TextureView>) {
    let size = (size.0.max(1), size.1.max(1));
    let mips = mips.min(size.0.max(size.1).ilog2() + 1);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: mips,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let levels = (0..mips)
        .map(|mip| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level: mip,
                mip_level_count: Some(1),
                ..wgpu::TextureViewDescriptor::default()
            })
        })
        .collect();
    let all = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (all, levels)
}

/// An attachment of one level: colour that is only resolved, or depth.
fn attachment(
    device: &wgpu::Device,
    label: &str,
    size: (u32, u32),
    format: wgpu::TextureFormat,
    samples: u32,
) -> wgpu::TextureView {
    let mut usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
    if format == DEPTH {
        usage |= wgpu::TextureUsages::TEXTURE_BINDING;
    }
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: size.0.max(1),
                height: size.1.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

fn smoothstep(from: f32, to: f32, x: f32) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The glow of a far lightning at `t` seconds: soft, about once a minute, never a hard flash.
fn lightning(t: f32) -> f32 {
    let slot = (t / 53.0).floor();
    let x = t - slot * 53.0 - 14.0 - hash(slot as u32, 1, 5) * 30.0;
    if !(0.0..5.0).contains(&x) {
        return 0.0;
    }
    let one = smoothstep(0.0, 0.16, x) * (-x * 2.6).exp();
    let two = smoothstep(0.42, 0.62, x) * (-(x - 0.42).max(0.0) * 1.9).exp();
    (one * 0.7 + two) * (0.45 + 0.55 * hash(slot as u32, 2, 5)) * smoothstep(5.0, 4.0, x)
}

/// The light of the one lamp with a loose contact at `t` seconds, 1 almost always: a short, mild
/// flicker about once a minute.
fn loose_lamp(t: f32) -> f32 {
    let slot = (t / 67.0).floor();
    let x = t - slot * 67.0 - 8.0 - hash(slot as u32, 1, 6) * 50.0;
    if !(0.0..1.5).contains(&x) {
        return 1.0;
    }
    let shake = periodic_noise(x * 11.0, 0.5, 64, slot as u32);
    let dim = ((shake - 0.36) * 3.5).clamp(0.45, 1.0);
    1.0 + (dim - 1.0) * smoothstep(0.0, 0.08, x) * smoothstep(1.5, 1.2, x)
}

/// The size the scene is drawn at for a frame of `width` x `height`.
fn internal_size(width: u32, height: u32, most: f64) -> (u32, u32) {
    let pixels = f64::from(width) * f64::from(height);
    let s = (most / pixels.max(1.0)).sqrt().min(1.0);
    (
        ((f64::from(width) * s).round() as u32).max(1),
        ((f64::from(height) * s).round() as u32).max(1),
    )
}

// ------------------------------------------------------------------------------------ pipelines

/// How one pipeline differs from the next.
struct Kind {
    vs: &'static str,
    fs: &'static str,
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
    /// Whether it reads the quads' vertex buffer.
    quads: bool,
    /// Samples, writes depth, turns alpha into coverage; `None` without a depth buffer.
    depth: Option<(u32, bool, bool)>,
}

const ADDITIVE: wgpu::BlendState = {
    let add = wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    };
    wgpu::BlendState {
        color: add,
        alpha: add,
    }
};

const QUAD_ATTRIBUTES: [wgpu::VertexAttribute; 8] = wgpu::vertex_attr_array![
    0 => Sint16x4,
    1 => Sint16x4,
    2 => Sint16x4,
    3 => Uint8x4,
    4 => Uint8x4,
    5 => Uint16x2,
    6 => Uint8x4,
    7 => Uint8x4,
];

fn pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    kind: &Kind,
) -> wgpu::RenderPipeline {
    let buffers = [Some(wgpu::VertexBufferLayout {
        array_stride: QUAD_BYTES as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &QUAD_ATTRIBUTES,
    })];
    let (samples, write, coverage) = kind.depth.unwrap_or((1, false, false));
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(kind.fs),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(kind.vs),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: if kind.quads { &buffers } else { &[] },
        },
        primitive: wgpu::PrimitiveState {
            topology: if matches!(kind.vs, "vs_full" | "vs_sky") {
                wgpu::PrimitiveTopology::TriangleList
            } else {
                wgpu::PrimitiveTopology::TriangleStrip
            },
            ..wgpu::PrimitiveState::default()
        },
        depth_stencil: kind.depth.map(|_| wgpu::DepthStencilState {
            format: DEPTH,
            depth_write_enabled: Some(write),
            // Reversed depth: 1 at the near plane, 0 at infinity.
            depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: samples,
            alpha_to_coverage_enabled: coverage,
            ..wgpu::MultisampleState::default()
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(kind.fs),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: kind.format,
                blend: kind.blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// Every pipeline, unless `card` is told to stop.
fn pipelines(
    card: &Card,
    module: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
) -> Option<Pipelines> {
    let made = |kind: &Kind| {
        card.go_on()?;
        Some(pipeline(&card.device, module, layout, kind))
    };
    // A full-screen pass.
    let full = |fs, format, blend| {
        let kind = Kind {
            vs: "vs_full",
            fs,
            format,
            blend,
            quads: false,
            depth: None,
        };
        made(&kind)
    };
    // The world's quads, or the sky behind them.
    let world = |vs, fs, samples, coverage| {
        let sky = vs == "vs_sky";
        let kind = Kind {
            vs,
            fs,
            format: HDR,
            blend: None,
            quads: !sky,
            depth: Some((samples, !sky, coverage)),
        };
        made(&kind)
    };
    // Something laid over the finished scene.
    let air = |vs, fs, quads| {
        let kind = Kind {
            vs,
            fs,
            format: HDR,
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            quads,
            depth: None,
        };
        made(&kind)
    };
    Some(Pipelines {
        ripple: made(&Kind {
            vs: "vs_ripple",
            fs: "fs_ripple",
            format: SLOPES,
            blend: Some(ADDITIVE),
            quads: false,
            depth: None,
        })?,
        ripple_down: full("fs_box", SLOPES, None)?,
        mirror: world("vs_mirror", "fs_mirror", 1, false)?,
        mirror_cut: world("vs_mirror", "fs_mirror_cut", 1, false)?,
        mirror_sky: world("vs_sky", "fs_mirror_sky", 1, false)?,
        solid: world("vs_quad", "fs_solid", SAMPLES, false)?,
        cut: world("vs_quad", "fs_cut", SAMPLES, true)?,
        sky: world("vs_sky", "fs_sky", SAMPLES, false)?,
        haze: full("fs_haze", HDR, None)?,
        down: full("fs_box", HDR, None)?,
        merge: full("fs_merge", HDR, None)?,
        glass: air("vs_glass", "fs_glass", true)?,
        rain: air("vs_rain", "fs_rain", false)?,
        splash: air("vs_splash", "fs_splash", false)?,
        drip: air("vs_drip", "fs_drip", false)?,
        bloom_down: full("fs_bloom_down", HDR, None)?,
        bloom_up: full("fs_bloom_up", HDR, Some(ADDITIVE))?,
        composite: full("fs_composite", SCENE_FORMAT, None)?,
    })
}

const CLEAR: wgpu::LoadOp<wgpu::Color> = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);

/// Begin a pass into `target`, resolving into `resolve` when given, with a cleared `depth`.
fn begin<'e>(
    enc: &'e mut wgpu::CommandEncoder,
    (label, target): (&str, &wgpu::TextureView),
    load: wgpu::LoadOp<wgpu::Color>,
    resolve: Option<&wgpu::TextureView>,
    depth: Option<(&wgpu::TextureView, wgpu::StoreOp)>,
) -> wgpu::RenderPass<'e> {
    enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: resolve,
            ops: wgpu::Operations {
                load,
                store: if resolve.is_some() {
                    wgpu::StoreOp::Discard
                } else {
                    wgpu::StoreOp::Store
                },
            },
        })],
        depth_stencil_attachment: depth.map(|(view, store)| {
            wgpu::RenderPassDepthStencilAttachment {
                view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store,
                }),
                stencil_ops: None,
            }
        }),
        ..wgpu::RenderPassDescriptor::default()
    })
}

fn input_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    [a, b, depth]: [&wgpu::TextureView; 3],
) -> wgpu::BindGroup {
    let entry = |binding, view| wgpu::BindGroupEntry {
        binding,
        resource: wgpu::BindingResource::TextureView(view),
    };
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("rain inputs"),
        layout,
        entries: &[entry(0, a), entry(1, b), entry(2, depth)],
    })
}

/// The bind group layouts: the frame's (uniform, textures, samplers) and a pass's inputs.
fn layouts(device: &wgpu::Device) -> (wgpu::BindGroupLayout, wgpu::BindGroupLayout) {
    let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty,
        count: None,
    };
    let texture = |view_dimension| wgpu::BindingType::Texture {
        sample_type: wgpu::TextureSampleType::Float { filterable: true },
        view_dimension,
        multisampled: false,
    };
    let d2 = texture(wgpu::TextureViewDimension::D2);
    let sampler = wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering);
    let frame = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("rain frame"),
        entries: &[
            entry(
                0,
                wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
            ),
            entry(1, texture(wgpu::TextureViewDimension::D2Array)),
            entry(2, d2),
            entry(3, d2),
            entry(4, d2),
            entry(5, sampler),
            entry(6, sampler),
        ],
    });
    let inputs = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("rain inputs"),
        entries: &[
            entry(0, d2),
            entry(1, d2),
            entry(
                2,
                wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: true,
                },
            ),
        ],
    });
    (frame, inputs)
}

/// The block textures as one array, and how many of them are the jar's own.
fn block_textures(card: &Card, jar: &JarTextures, names: &[String]) -> (wgpu::TextureView, usize) {
    let mut vanilla = 0;
    let mut layers: Vec<Vec<Vec<u8>>> = names
        .iter()
        .map(|name| {
            let (pixels, own) = layer_pixels(jar, name);
            vanilla += usize::from(own);
            mip_chain(pixels, LAYER_SIZE, LAYER_MIPS, true)
        })
        .collect();
    // The view is an array only from two layers on.
    while layers.len() < 2 {
        let grey = vec![128; (LAYER_SIZE * LAYER_SIZE * 4) as usize];
        layers.push(mip_chain(grey, LAYER_SIZE, LAYER_MIPS, true));
    }
    let view = upload(
        card,
        &Upload {
            label: "rain blocks",
            size: (LAYER_SIZE, LAYER_SIZE),
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            bytes_per_texel: 4,
            layers,
        },
    );
    (view, vanilla)
}

impl RainScene {
    /// Build the scene's GPU side.
    #[must_use]
    pub fn new(gpu: &Gpu, init: &SceneInit<'_>) -> RainScene {
        RainScene::with_assets(gpu, init, &RainAssets::default())
    }

    /// [`RainScene::new`] from edited copies of the scene's files.
    #[must_use]
    pub fn with_assets(gpu: &Gpu, init: &SceneInit<'_>, assets: &RainAssets) -> RainScene {
        RainScene::build(&Card::of(gpu), init, assets).expect(NOT_STOPPED)
    }

    /// The scene, unless `card` is told to stop.
    pub(super) fn build(
        card: &Card,
        init: &SceneInit<'_>,
        assets: &RainAssets,
    ) -> Option<RainScene> {
        let device = &card.device;
        let world = World::read(&assets.world).unwrap_or_else(|| {
            tracing::warn!("rain scene: its world file is damaged");
            World::default()
        });
        let (blocks, vanilla) = block_textures(card, init.textures, &world.textures);
        let single = |label, size, format, bytes_per_texel, mips| {
            upload(
                card,
                &Upload {
                    label,
                    size,
                    format,
                    bytes_per_texel,
                    layers: vec![mips],
                },
            )
        };
        let light = image::load_from_memory_with_format(&assets.light, image::ImageFormat::Png)
            .ok()
            .map(image::DynamicImage::into_rgba8)
            .filter(|i| i.dimensions() == world.light)
            .unwrap_or_else(|| image::RgbaImage::from_pixel(1, 1, image::Rgba([96, 32, 0, 0])));
        let rgba = wgpu::TextureFormat::Rgba8Unorm;
        let light = single(
            "rain light map",
            light.dimensions(),
            rgba,
            4,
            vec![light.into_raw()],
        );
        let noise_mips = mip_chain(noise_pixels(), NOISE, NOISE.ilog2() + 1, false);
        let noise = single("rain noise", (NOISE, NOISE), rgba, 4, noise_mips);
        let (cover_size, heights) = match &world.cover {
            (w, d, heights) if !heights.is_empty() => ((*w, *d), heights.clone()),
            _ => ((1, 1), vec![0]),
        };
        let r8 = wgpu::TextureFormat::R8Unorm;
        let cover = single("rain cover map", cover_size, r8, 1, vec![heights]);
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rain frame"),
            size: std::mem::size_of::<FrameUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let quads = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rain quads"),
            contents: if world.records.is_empty() {
                &[0; QUAD_BYTES]
            } else {
                &world.records
            },
            usage: wgpu::BufferUsages::VERTEX,
        });

        let (frame_layout, inputs) = layouts(device);
        let sampler = |address| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("rain sampler"),
                address_mode_u: address,
                address_mode_v: address,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                ..wgpu::SamplerDescriptor::default()
            })
        };
        let clamp = sampler(wgpu::AddressMode::ClampToEdge);
        let repeat = sampler(wgpu::AddressMode::Repeat);
        let resources = [
            uniform.as_entire_binding(),
            wgpu::BindingResource::TextureView(&blocks),
            wgpu::BindingResource::TextureView(&light),
            wgpu::BindingResource::TextureView(&noise),
            wgpu::BindingResource::TextureView(&cover),
            wgpu::BindingResource::Sampler(&clamp),
            wgpu::BindingResource::Sampler(&repeat),
        ];
        let entries: Vec<_> = (0..)
            .zip(resources)
            .map(|(binding, resource)| wgpu::BindGroupEntry { binding, resource })
            .collect();
        let frame_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rain frame"),
            layout: &frame_layout,
            entries: &entries,
        });
        card.go_on()?;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("rain scene"),
            source: wgpu::ShaderSource::Wgsl(assets.wgsl.as_ref().into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rain scene"),
            bind_group_layouts: &[Some(&frame_layout), Some(&inputs)],
            immediate_size: 0,
        });
        let pipes = pipelines(card, &module, &layout)?;
        let (dummy, _) = target(device, "rain nothing", (1, 1), HDR, 1);
        let dummy_depth = attachment(device, "rain nothing", (1, 1), DEPTH, SAMPLES);
        let rings = (RIPPLE_SIZE, RIPPLE_SIZE);
        let (ripple, ripple_mips) = target(device, "rain rings", rings, SLOPES, RIPPLE_LEVELS);
        let group = |a: &wgpu::TextureView| input_group(device, &inputs, [a, &dummy, &dummy_depth]);
        let g_none = group(&dummy);
        let g_ripple_down = ripple_mips[1..]
            .iter()
            .zip(&ripple_mips)
            .map(|(_, larger)| group(larger))
            .collect();
        Some(RainScene {
            world,
            pipes,
            inputs,
            frame_group,
            g_none,
            uniform,
            quads,
            dummy,
            dummy_depth,
            ripple,
            ripple_mips,
            g_ripple_down,
            targets: None,
            vanilla,
            most: assets.most.unwrap_or(match card.device_type {
                wgpu::DeviceType::IntegratedGpu => MOST_BUILT_IN,
                _ => MOST,
            }),
        })
    }

    /// How many of the scene's textures came from the jar.
    #[must_use]
    pub fn vanilla_count(&self) -> usize {
        self.vanilla
    }

    /// The scene's world.
    #[must_use]
    pub fn world(&self) -> &World {
        &self.world
    }

    fn ensure_targets(&mut self, gpu: &Gpu, size: (u32, u32)) {
        if self.targets.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        self.targets = None;
        let part = |n: u32| ((size.0 / n).max(1), (size.1 / n).max(1));
        let msaa = attachment(&gpu.device, "rain scene 4x", size, HDR, SAMPLES);
        let depth = attachment(&gpu.device, "rain depth 4x", size, DEPTH, SAMPLES);
        let (scene, _) = target(&gpu.device, "rain scene", size, HDR, 1);
        let mirror_depth = attachment(&gpu.device, "rain mirror depth", part(2), DEPTH, 1);
        let (mirror_all, mirror) = target(&gpu.device, "rain mirror", part(2), HDR, MIRROR_LEVELS);
        let (haze, _) = target(&gpu.device, "rain haze", part(4), HDR, 1);
        let (blur_all, blur) = target(&gpu.device, "rain blur", part(2), HDR, BLUR_LEVELS);
        let (hdr, _) = target(&gpu.device, "rain hdr", size, HDR, 1);
        let bloom: Vec<_> = (1..=BLOOM_LEVELS)
            .map(|level| target(&gpu.device, "rain bloom", part(1 << level), HDR, 1).0)
            .collect();
        let group = |a: &wgpu::TextureView, b: &wgpu::TextureView, d: &wgpu::TextureView| {
            input_group(&gpu.device, &self.inputs, [a, b, d])
        };
        let one = |a: &wgpu::TextureView| group(a, &self.dummy, &self.dummy_depth);
        // Each level is made from the one before it, the first from `first`.
        let chain = |first: &wgpu::TextureView, levels: &[wgpu::TextureView]| {
            let mut groups = Vec::with_capacity(levels.len());
            let mut larger = first;
            for level in levels {
                groups.push(one(larger));
                larger = level;
            }
            groups
        };
        self.targets = Some(Targets {
            size,
            g_mirror_down: chain(&mirror[0], &mirror[1..]),
            g_scene: group(&mirror_all, &self.ripple, &self.dummy_depth),
            g_haze: group(&self.dummy, &self.dummy, &depth),
            g_blur_down: chain(&scene, &blur),
            g_merge: group(&scene, &haze, &depth),
            g_glass: group(&blur_all, &self.ripple, &depth),
            g_bloom_down: chain(&hdr, &bloom),
            g_bloom_up: bloom[1..].iter().map(one).collect(),
            g_composite: group(&hdr, &bloom[0], &self.dummy_depth),
            msaa,
            depth,
            scene,
            mirror_depth,
            mirror,
            haze,
            blur,
            hdr,
            bloom,
        });
    }

    fn write_uniform(&self, gpu: &Gpu, size: (u32, u32), frame: &SceneFrame) {
        let p = &self.world.params;
        let t = frame.time_s;
        let wave = |amount: f32, period: f32, phase: f32| {
            amount * (t * std::f32::consts::TAU / period + phase).sin()
        };
        // Periods without a small common multiple: the drift never visibly repeats.
        let eye = Vec3::new(
            p[0][0] + wave(p[2][0], 67.0, 0.4),
            p[0][1] + wave(p[2][1], 43.0, 1.9),
            p[0][2] + wave(p[2][2], 97.0, 2.6),
        );
        let at = Vec3::new(
            p[1][0] + wave(p[3][0], 53.0, 3.1),
            p[1][1] + wave(p[3][1], 71.0, 0.9),
            0.0,
        );
        let aspect = size.0 as f32 / size.1 as f32;
        // A narrow window sees a little more above and below, a wide one a little less, so that the
        // stair stays in the picture and the lawn does not turn into a slit.
        let tan_y = p[0][3].max(0.02) * 0.5 * (16.0 / 9.0 / aspect).clamp(0.6, 1.6).powf(0.45);
        let fwd = (at - eye).try_normalize().unwrap_or(Vec3::NEG_Z);
        let right = fwd.cross(Vec3::Y).try_normalize().unwrap_or(Vec3::X);
        let up = right.cross(fwd);
        let proj = perspective_infinite_reverse(2.0 * tan_y.atan(), aspect, NEAR);
        let view_proj = proj * look_to_mat4(eye, fwd, Vec3::Y);
        let plane = p[1][2];
        let mirror = Mat4::from_translation(Vec3::Y * 2.0 * plane)
            * Mat4::from_scale(Vec3::new(1.0, -1.0, 1.0));
        let w4 = |v: Vec3, w: f32| [v.x, v.y, v.z, w];
        let (w, h) = (size.0 as f32, size.1 as f32);
        let mut u = FrameUniform {
            view_proj: view_proj.to_cols_array_2d(),
            mirror_view_proj: (view_proj * mirror).to_cols_array_2d(),
            eye: w4(eye, t),
            right: w4(right, tan_y * aspect),
            up: w4(up, tan_y),
            fwd: w4(fwd, plane),
            size: [w, h, 1.0 / w, 1.0 / h],
            out: [
                frame.width.max(1) as f32,
                frame.height.max(1) as f32,
                (t * 24.0).floor() % 4096.0,
                NEAR,
            ],
            extra: [
                self.world.lamps.len().min(MAX_LAMPS) as f32,
                (frame.seed % 1024) as f32,
                lightning(t),
                1.0 - loose_lamp(t),
            ],
            params: *p,
            lamps: [[0.0; 4]; MAX_LAMPS * 2],
        };
        for (slot, lamp) in u.lamps.chunks_exact_mut(2).zip(&self.world.lamps) {
            slot[0].copy_from_slice(&lamp[..4]);
            slot[1].copy_from_slice(&lamp[4..]);
        }
        gpu.queue
            .write_buffer(&self.uniform, 0, bytemuck::bytes_of(&u));
    }

    /// A full-screen pass from `inputs` into `target`.
    fn fullscreen(
        &self,
        enc: &mut wgpu::CommandEncoder,
        target: (&str, &wgpu::TextureView),
        load: wgpu::LoadOp<wgpu::Color>,
        pipeline: &wgpu::RenderPipeline,
        inputs: &wgpu::BindGroup,
    ) {
        let mut pass = begin(enc, target, load, None, None);
        pass.set_bind_group(0, &self.frame_group, &[]);
        pass.set_bind_group(1, inputs, &[]);
        pass.set_pipeline(pipeline);
        pass.draw(0..3, 0..1);
    }

    /// The solid quads, the cut-out ones, then the sky where nothing was drawn.
    fn draw_world(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        inputs: &wgpu::BindGroup,
        [solid, cut, sky]: [&wgpu::RenderPipeline; 3],
    ) {
        let [n_solid, n_cut, _] = self.world.quads;
        pass.set_bind_group(0, &self.frame_group, &[]);
        pass.set_bind_group(1, inputs, &[]);
        pass.set_vertex_buffer(0, self.quads.slice(..));
        pass.set_pipeline(solid);
        pass.draw(0..4, 0..n_solid);
        pass.set_pipeline(cut);
        pass.draw(0..4, n_solid..n_solid + n_cut);
        pass.set_pipeline(sky);
        pass.draw(0..3, 0..1);
    }

    /// The rings and their smaller levels.
    fn record_rings(&self, enc: &mut wgpu::CommandEncoder) {
        let label = "rain rings";
        {
            let mut pass = begin(enc, (label, &self.ripple_mips[0]), CLEAR, None, None);
            pass.set_bind_group(0, &self.frame_group, &[]);
            pass.set_bind_group(1, &self.g_none, &[]);
            pass.set_pipeline(&self.pipes.ripple);
            pass.draw(0..4, 0..self.world.effects[0]);
        }
        for (level, inputs) in self.ripple_mips[1..].iter().zip(&self.g_ripple_down) {
            let down = &self.pipes.ripple_down;
            self.fullscreen(enc, (label, level), CLEAR, down, inputs);
        }
    }

    /// The mirrored scene, the scene, the mist and the blur chain.
    fn record_world(&self, enc: &mut wgpu::CommandEncoder, t: &Targets) {
        let pipes = &self.pipes;
        let label = "rain mirror";
        {
            let depth = Some((&t.mirror_depth, wgpu::StoreOp::Discard));
            let mut pass = begin(enc, (label, &t.mirror[0]), CLEAR, None, depth);
            let three = [&pipes.mirror, &pipes.mirror_cut, &pipes.mirror_sky];
            self.draw_world(&mut pass, &self.g_none, three);
        }
        for (level, inputs) in t.mirror[1..].iter().zip(&t.g_mirror_down) {
            self.fullscreen(enc, (label, level), CLEAR, &pipes.down, inputs);
        }
        {
            let depth = Some((&t.depth, wgpu::StoreOp::Store));
            let mut pass = begin(enc, ("rain scene", &t.msaa), CLEAR, Some(&t.scene), depth);
            let three = [&pipes.solid, &pipes.cut, &pipes.sky];
            self.draw_world(&mut pass, &t.g_scene, three);
        }
        self.fullscreen(enc, ("rain haze", &t.haze), CLEAR, &pipes.haze, &t.g_haze);
        for (level, inputs) in t.blur.iter().zip(&t.g_blur_down) {
            self.fullscreen(enc, ("rain blur", level), CLEAR, &pipes.down, inputs);
        }
    }

    /// The scene and the mist together, and what is in the air in front of them.
    fn record_air(&self, enc: &mut wgpu::CommandEncoder, t: &Targets) {
        let pipes = &self.pipes;
        let [solid, cut, glass] = self.world.quads;
        let [_, rain, splashes, drips] = self.world.effects;
        let mut pass = begin(enc, ("rain air", &t.hdr), CLEAR, None, None);
        pass.set_bind_group(0, &self.frame_group, &[]);
        pass.set_bind_group(1, &t.g_merge, &[]);
        pass.set_pipeline(&pipes.merge);
        pass.draw(0..3, 0..1);
        pass.set_bind_group(1, &t.g_glass, &[]);
        pass.set_vertex_buffer(0, self.quads.slice(..));
        for (pipeline, instances) in [
            (&pipes.rain, 0..rain),
            (&pipes.splash, 0..splashes),
            (&pipes.glass, solid + cut..solid + cut + glass),
            (&pipes.drip, 0..drips),
        ] {
            pass.set_pipeline(pipeline);
            pass.draw(0..4, instances);
        }
    }

    fn record_bloom(&self, enc: &mut wgpu::CommandEncoder, t: &Targets) {
        let label = "rain bloom";
        for (level, inputs) in t.bloom.iter().zip(&t.g_bloom_down) {
            let down = &self.pipes.bloom_down;
            self.fullscreen(enc, (label, level), CLEAR, down, inputs);
        }
        for (level, inputs) in t.bloom.iter().zip(&t.g_bloom_up).rev() {
            let up = &self.pipes.bloom_up;
            self.fullscreen(enc, (label, level), wgpu::LoadOp::Load, up, inputs);
        }
    }
}

impl Scene for RainScene {
    fn name(&self) -> &'static str {
        "rain"
    }

    fn render(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        frame: &SceneFrame,
    ) {
        let size = internal_size(frame.width.max(1), frame.height.max(1), self.most);
        self.ensure_targets(gpu, size);
        self.write_uniform(gpu, size, frame);
        let Some(t) = self.targets.as_ref() else {
            return;
        };
        self.record_rings(enc);
        self.record_world(enc, t);
        self.record_air(enc, t);
        self.record_bloom(enc, t);
        let last = ("rain composite", target);
        self.fullscreen(enc, last, CLEAR, &self.pipes.composite, &t.g_composite);
    }

    /// Every screen-sized target: rebuilt on the next frame.
    fn release_gpu_memory(&mut self) {
        self.targets = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shipped() -> World {
        World::read(WORLD).expect("the shipped world file")
    }

    #[test]
    fn the_shipped_world_is_whole() {
        let world = shipped();
        let count = world.quads.iter().sum::<u32>() as usize;
        assert!(world.quads.iter().all(|&n| n > 0), "{:?}", world.quads);
        assert_eq!(world.records.len(), count * QUAD_BYTES);
        assert_eq!(
            world.cover.2.len(),
            (world.cover.0 * world.cover.1) as usize
        );
        assert!(!world.lamps.is_empty() && world.lamps.len() <= MAX_LAMPS);
        let light = image::load_from_memory_with_format(LIGHT, image::ImageFormat::Png)
            .expect("the shipped light map");
        assert_eq!((light.width(), light.height()), world.light);
        for record in world.records.chunks_exact(QUAD_BYTES) {
            let layer = usize::from(record[28]);
            assert!(layer < world.textures.len(), "texture {layer}");
            let u16_at = |i: usize| u32::from(u16::from_le_bytes([record[i], record[i + 1]]));
            assert!(u16_at(32) + u32::from(record[30]) <= world.light.0);
            assert!(u16_at(34) + u32::from(record[31]) <= world.light.1);
            assert!(record[36..40]
                .iter()
                .all(|&lamp| lamp == 255 || usize::from(lamp) < world.lamps.len()));
        }
    }

    #[test]
    fn the_title_screen_loads_exactly_the_textures_the_world_names() {
        let mut named: Vec<String> = shipped()
            .textures
            .iter()
            .map(|name| format!("textures/{name}.png"))
            .collect();
        named.sort();
        let mut loaded = JAR_TEXTURES.to_vec();
        loaded.sort_unstable();
        assert_eq!(named, loaded);
    }

    #[test]
    fn a_damaged_world_file_is_refused() {
        assert!(World::read(b"no picture").is_none());
        let picture = |bytes: Vec<u8>| {
            let mut png = std::io::Cursor::new(Vec::new());
            let width = (bytes.len() / 4) as u32;
            image::RgbaImage::from_raw(width, 1, bytes)
                .expect("four bytes a pixel")
                .write_to(&mut png, image::ImageFormat::Png)
                .expect("a PNG");
            png.into_inner()
        };
        assert!(World::read(&picture(vec![7; 64])).is_none());
        // The right start, then counts far beyond the file's end.
        let mut long = b"RGS2".to_vec();
        long.extend([255; 380]);
        assert!(World::read(&picture(long)).is_none());
    }

    #[test]
    fn missing_textures_get_a_stand_in_of_the_right_shape() {
        let none = JarTextures::empty();
        for name in &shipped().textures {
            let (pixels, vanilla) = layer_pixels(&none, name);
            assert!(!vanilla);
            assert_eq!(pixels.len(), (LAYER_SIZE * LAYER_SIZE * 4) as usize);
        }
        let holes = |name| {
            let (pixels, _) = layer_pixels(&none, name);
            pixels.chunks_exact(4).filter(|p| p[3] == 0).count()
        };
        assert_eq!(holes("blocks/grass_top"), 0);
        assert!(holes("blocks/tallgrass") > 0);
    }

    #[test]
    fn the_slow_events_are_rare_soft_and_bounded() {
        let (mut glow, mut flicker) = (0, 0);
        let step = 1.0 / 60.0;
        // Ten minutes at the start, and ten after twelve hours.
        for start in [0.0, 43_200.0] {
            let mut last = lightning(start);
            for i in 1..36_000 {
                let t = start + i as f32 * step;
                let (l, lamp) = (lightning(t), loose_lamp(t));
                assert!((0.0..=1.3).contains(&l), "lightning {l} at {t}");
                assert!((0.45..=1.0).contains(&lamp), "lamp {lamp} at {t}");
                assert!((l - last).abs() < 0.2, "the lightning jumps at {t}");
                last = l;
                glow += u32::from(l > 0.02);
                flicker += u32::from(lamp < 0.98);
            }
        }
        // Some of the time, and far less than a tenth of it.
        assert!((60..7_200).contains(&glow), "{glow} frames of lightning");
        assert!(
            (10..3_600).contains(&flicker),
            "{flicker} frames of flicker"
        );
    }

    #[test]
    fn a_large_frame_is_drawn_smaller_and_a_small_one_whole() {
        assert_eq!(internal_size(1920, 1080, MOST), (1440, 810));
        assert_eq!(internal_size(1920, 1080, MOST_BUILT_IN), (960, 540));
        for most in [MOST, MOST_BUILT_IN] {
            assert_eq!(internal_size(1, 1, most), (1, 1));
            assert_eq!(internal_size(854, 480, most), (854, 480));
            let (w, h) = internal_size(7680, 4320, most);
            assert!(f64::from(w) * f64::from(h) <= most * 1.01);
            // However flat the window is.
            assert_eq!(internal_size(100_000, 1, most).1, 1);
        }
    }
}
