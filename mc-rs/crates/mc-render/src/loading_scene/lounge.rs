//! A dark blue bar at two in the morning: a mirror-black counter with stacks of glowing glass
//! plates runs into the depth of a room built of blocks.
//!
//! `lounge/layout.txt` lists what stands in the room ([`layout`] reads it), `lounge.wgsl` says what
//! it looks like, and `lounge/light.png` holds the light of its four lamp groups on every surface,
//! traced ahead of time (the render test's `bake_light` makes it from the layout).
//!
//! A frame: the water's caustics as a refracted grid seen from above; the glass and the room upside
//! down for the counter to mirror; the glass, whose plates the fragment shader traces one by one,
//! and the room; the accumulation of shifted frames; depth of field, bloom and the film finish.
//! Graphics built into the processor get a smaller picture and a shader with fewer steps
//! (`shader_text`).

pub mod layout;

use std::borrow::Cow;

use glam::{Mat4, Vec2, Vec3, Vec4};

use self::layout::{
    Layout, LightJob, PlateData, Shot, StackData, Vertex, COUNTER_Y, MAX_PLATES, MAX_STACKS, PARAMS,
};
use super::build::Card;
use super::{JarTextures, Scene, SceneFrame, SceneInit, NOT_STOPPED, SCENE_FORMAT};
use crate::Gpu;

const HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// The caustics' tile, the surroundings' cube faces, the detail texture and the counter's own glow.
const CAUSTIC: u32 = 256;
const CAUSTIC_MIPS: u32 = 4;
const CUBE: u32 = 128;
const CUBE_MIPS: u32 = 6;
const DETAIL: u32 = 512;
const SHEEN: (u32, u32) = (128, 1024);
const MIRROR_MIPS: u32 = 4;
const BLOOM_LEVELS: usize = 6;
/// Quads per side of the grid whose refracted cells draw the caustics.
const CAUSTIC_GRID: u32 = 72;
/// Views: the camera, its mirror image, the six faces of the cube.
const VIEWS: usize = 8;
/// The camera's shift within a pixel repeats after this many frames.
const JITTERS: u32 = 16;
/// The light map stores the square root of the light over this.
const LIGHT_RANGE: f32 = 16.0;
/// The most instances of the shader's own small things (dust, notes).
const MOTES: u32 = 96;

/// The vanilla textures the scene reads from the jar (relative to `assets/minecraft/`).
pub const JAR_TEXTURES: &[&str] = &[
    "textures/blocks/obsidian.png",
    "textures/blocks/lapis_block.png",
    "textures/blocks/glass_light_blue.png",
    "textures/blocks/sea_lantern.png",
    "textures/blocks/prismarine_dark.png",
    "textures/blocks/prismarine_rough.png",
    "textures/blocks/prismarine_bricks.png",
    "textures/blocks/hardened_clay_stained_black.png",
    "textures/blocks/planks_big_oak.png",
    "textures/blocks/log_big_oak.png",
    "textures/blocks/bookshelf.png",
    "textures/blocks/jukebox_side.png",
    "textures/blocks/jukebox_top.png",
    "textures/blocks/glowstone.png",
    "textures/blocks/wool_colored_blue.png",
    "textures/blocks/iron_block.png",
    "textures/blocks/brewing_stand.png",
    "textures/blocks/brewing_stand_base.png",
    "textures/blocks/itemframe_background.png",
    "textures/blocks/planks_birch.png",
    "textures/blocks/gravel.png",
    "textures/items/potion_bottle_drinkable.png",
    "textures/items/potion_overlay.png",
    "textures/items/potion_bottle_empty.png",
    "textures/items/record_cat.png",
    "textures/items/record_far.png",
    "textures/items/record_mall.png",
    "textures/items/record_wait.png",
    "textures/entity/enderman/enderman.png",
    "textures/entity/enderman/enderman_eyes.png",
    "textures/entity/squid.png",
    "textures/particle/particles.png",
];

/// What a [`LoungeScene`] is built from: the compiled-in files, or edited copies of them.
#[derive(Debug, Clone, Copy)]
pub struct LoungeSources<'a> {
    /// `lounge.wgsl`.
    pub wgsl: &'a str,
    /// `lounge/layout.txt`.
    pub layout: &'a str,
    /// `lounge/light.png`; one that does not fit the layout is left out.
    pub light: &'a [u8],
    /// Draw as graphics built into the processor would (`true`) or as a graphics card; `None`
    /// goes by what the adapter is.
    pub thrift: Option<bool>,
}

impl LoungeSources<'static> {
    /// The files the client is built with.
    #[must_use]
    pub fn shipped() -> LoungeSources<'static> {
        LoungeSources {
            wgsl: include_str!("lounge.wgsl"),
            layout: include_str!("lounge/layout.txt"),
            light: include_bytes!("lounge/light.png"),
            thrift: None,
        }
    }
}

/// The shader for a graphics card, or the lighter one: `wgsl` with its `THRIFT` switched on.
pub(crate) fn shader_text(wgsl: &str, thrifty: bool) -> Cow<'_, str> {
    if thrifty {
        let on = "const THRIFT: bool = true;";
        wgsl.replacen("const THRIFT: bool = false;", on, 1).into()
    } else {
        wgsl.into()
    }
}

/// The jar textures `layout` names, with the overlays.
///
/// # Errors
/// A layout that does not parse.
pub fn texture_paths(layout: &str) -> Result<Vec<String>, String> {
    let mut paths = Vec::new();
    for texture in Layout::parse(layout)?.textures {
        for path in [Some(texture.path), texture.over.map(|o| o.0)]
            .into_iter()
            .flatten()
        {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    Ok(paths)
}

/// What the light map of `layout` is computed from.
///
/// # Errors
/// A layout that does not parse.
pub fn light_job(layout: &str, textures: &JarTextures) -> Result<LightJob, String> {
    let layout = Layout::parse(layout)?;
    let pictures = Pictures::new(&layout, textures);
    Ok(layout.build(&pictures.shapes).1)
}

/// The light map's numbers for a measured light, four groups per texel.
#[must_use]
pub fn encode_light(light: &[[f32; 4]]) -> Vec<u16> {
    light
        .iter()
        .flatten()
        .map(|v| ((v.max(0.0) / LIGHT_RANGE).sqrt().min(1.0) * 65_535.0).round() as u16)
        .collect()
}

#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ViewUniform {
    vp: [[f32; 4]; 4],
    prev: [[f32; 4]; 4],
    eye: [f32; 4],
    fwd: [f32; 4],
    right: [f32; 4],
    up: [f32; 4],
    size: [f32; 4],
    full: [f32; 4],
    out: [f32; 4],
    jitter: [f32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Globals {
    params: [[f32; 4]; PARAMS],
    counts: [f32; 4],
    probe: [f32; 4],
    stacks: [StackData; MAX_STACKS],
    plates: [PlateData; MAX_PLATES],
}

/// The scene's textures in main memory.
struct Pictures {
    /// 16 x 16 RGBA by layer, as the jar has them (a sprite's outline).
    shapes: Vec<Vec<u8>>,
    /// The same as the shader reads them: no transparent pixels around sprites.
    blocks: Vec<Vec<u8>>,
    /// 64 x 64 RGBA by layer.
    entities: Vec<Vec<u8>>,
}

impl Pictures {
    fn new(layout: &Layout, jar: &JarTextures) -> Pictures {
        let sprites = layout.sprite_layers();
        let mut out = Pictures {
            shapes: Vec::new(),
            blocks: Vec::new(),
            entities: Vec::new(),
        };
        for (index, texture) in layout.textures.iter().enumerate() {
            let n = if texture.entity { 64 } else { 16 };
            let is_sprite = !texture.entity && sprites.contains(&texture.layer);
            let read = |path: &str| -> Option<Vec<u8>> {
                let image = jar.get(path)?;
                let [x, y, w, h] = texture.crop.unwrap_or(if texture.entity {
                    [0, 0, 64, 64]
                } else {
                    [0, texture.frame * image.width, image.width, image.width]
                });
                let mut px = Vec::with_capacity((n * n * 4) as usize);
                for j in 0..n {
                    for i in 0..n {
                        let (sx, sy) = (x + i * w / n, y + j * h / n);
                        let inside = sx < image.width && sy < image.height;
                        px.extend(if inside { image.texel(sx, sy) } else { [0; 4] });
                    }
                }
                Some(px)
            };
            let base = read(&texture.path);
            let over = texture
                .over
                .as_ref()
                .and_then(|(path, tint)| Some((read(path)?, *tint)));
            let mut px = base.unwrap_or_else(|| stand_in(n, texture.rgb, is_sprite, index as u32));
            let mut shape = px.clone();
            if let Some((liquid, tint)) = over {
                for (s, l) in shape.chunks_mut(4).zip(liquid.chunks(4)) {
                    s[3] = s[3].max(l[3]);
                }
                pour(&mut px, &liquid, tint);
            }
            if is_sprite {
                fill_around(&mut px, &shape);
            }
            if texture.entity {
                out.entities.push(px);
            } else {
                out.shapes.push(shape);
                out.blocks.push(px);
            }
        }
        for (list, n) in [(&mut out.blocks, 16), (&mut out.entities, 64)] {
            if list.is_empty() {
                list.push(vec![128; n * n * 4]);
            }
        }
        out
    }
}

/// A plain picture for a texture the jar lacks: its colour with a little grain, or a small bottle.
fn stand_in(n: u32, rgb: [f32; 3], sprite: bool, salt: u32) -> Vec<u8> {
    let mut px = Vec::with_capacity((n * n * 4) as usize);
    for y in 0..n {
        for x in 0..n {
            let mut h = (x + y * n + salt * 4096).wrapping_mul(0x9e37_79b9);
            h = (h ^ (h >> 15)).wrapping_mul(0x846c_a68b);
            let k = 0.86 + 0.2 * ((h >> 16) & 0xFF) as f32 / 255.0;
            for c in rgb {
                px.push((c * k).clamp(0.0, 255.0) as u8);
            }
            let neck = (6..10).contains(&x) && (2..7).contains(&y);
            let body = (4..12).contains(&x) && (7..15).contains(&y);
            px.push(if !sprite || neck || body { 255 } else { 0 });
        }
    }
    px
}

/// Lay the tinted `liquid` under `px`. Where it shows, the alpha says how much.
fn pour(px: &mut [u8], liquid: &[u8], tint: [f32; 3]) {
    for (p, l) in px.chunks_mut(4).zip(liquid.chunks(4)) {
        let (a, la) = (f32::from(p[3]) / 255.0, f32::from(l[3]) / 255.0);
        let shows = la * (1.0 - a);
        let alpha = a + shows;
        if alpha <= 0.0 {
            continue;
        }
        for k in 0..3 {
            let under = f32::from(l[k]) * tint[k];
            p[k] = ((f32::from(p[k]) * a + under * shows) / alpha).round() as u8;
        }
        p[3] = 255 - (shows / alpha * 127.0) as u8;
    }
}

/// Spread the solid pixels' colours over the transparent ones, so that filtering a sprite never
/// mixes in what lies outside its outline.
fn fill_around(px: &mut [u8], shape: &[u8]) {
    let mut known: Vec<bool> = shape.chunks(4).map(|p| p[3] > 25).collect();
    for _ in 0..16 {
        let before = known.clone();
        let from = px.to_vec();
        for y in 0..16_i32 {
            for x in 0..16_i32 {
                let i = (y * 16 + x) as usize;
                if before[i] {
                    continue;
                }
                let next = [(1, 0), (-1, 0), (0, 1), (0, -1)]
                    .iter()
                    .map(|(dx, dy)| (x + dx, y + dy))
                    .filter(|(a, b)| (0..16).contains(a) && (0..16).contains(b))
                    .map(|(a, b)| (b * 16 + a) as usize)
                    .find(|&j| before[j]);
                if let Some(j) = next {
                    px[i * 4..i * 4 + 4].copy_from_slice(&from[j * 4..j * 4 + 4]);
                    known[i] = true;
                }
            }
        }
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

/// The next smaller level of a square sRGB picture.
fn halve(px: &[u8], size: usize) -> Vec<u8> {
    let half = (size / 2).max(1);
    let mut out = Vec::with_capacity(half * half * 4);
    for y in 0..half {
        for x in 0..half {
            for k in 0..4 {
                let at = |a: usize, b: usize| {
                    let v = px[(b.min(size - 1) * size + a.min(size - 1)) * 4 + k];
                    f32::from(v) / 255.0
                };
                let four = [
                    at(2 * x, 2 * y),
                    at(2 * x + 1, 2 * y),
                    at(2 * x, 2 * y + 1),
                    at(2 * x + 1, 2 * y + 1),
                ];
                out.push(if k < 3 {
                    to_srgb(four.iter().map(|&c| layout::linear(c)).sum::<f32>() * 0.25)
                } else {
                    (four.iter().sum::<f32>() * 0.25 * 255.0).round() as u8
                });
            }
        }
    }
    out
}

/// A non-negative number as a half float.
fn half_float(v: f32) -> u16 {
    let v = v.clamp(0.0, 65_000.0);
    if v < 6.2e-5 {
        return (v / 5.960_464_5e-8) as u16;
    }
    let bits = v.to_bits();
    let exponent = ((bits >> 23) + 15 - 127) << 10;
    (exponent | ((bits >> 13) & 0x3FF)) as u16
}

/// The light map as half floats, or a flat dim light when `png` does not fit the layout.
fn decode_light(png: &[u8], size: (u32, u32)) -> (Vec<u16>, bool) {
    let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .ok()
        .map(image::DynamicImage::into_rgba16)
        .filter(|i| i.dimensions() == size);
    match image {
        Some(image) => (
            image
                .as_raw()
                .iter()
                .map(|v| {
                    let v = f32::from(*v) / 65_535.0;
                    half_float(v * v * LIGHT_RANGE)
                })
                .collect(),
            true,
        ),
        None => (vec![half_float(0.1); (size.0 * size.1 * 4) as usize], false),
    }
}

/// Where a view looks: the eye and the scaled axes of its picture.
#[derive(Debug, Clone, Copy)]
struct Eye {
    pos: Vec3,
    fwd: Vec3,
    /// Scaled by the tangent of half the field of view, like `up`.
    right: Vec3,
    up: Vec3,
}

const NEAR: f32 = 0.05;

impl Eye {
    /// World to clip, reversed depth without a far plane, shifted by `jitter` clip units.
    fn matrix(&self, jitter: Vec2) -> Mat4 {
        let row = |axis: Vec3| {
            let axis = axis / axis.length_squared();
            axis.extend(-axis.dot(self.pos))
        };
        let w = self.fwd.extend(-self.fwd.dot(self.pos));
        let x = row(self.right) + w * jitter.x;
        let y = row(self.up) + w * jitter.y;
        Mat4::from_cols(x, y, Vec4::new(0.0, 0.0, 0.0, NEAR), w).transpose()
    }

    /// The same view in the counter's mirror.
    fn mirrored(&self) -> Eye {
        let flip = Vec3::new(1.0, -1.0, 1.0);
        Eye {
            pos: Vec3::new(self.pos.x, 2.0 * COUNTER_Y - self.pos.y, self.pos.z),
            fwd: self.fwd * flip,
            right: self.right * flip,
            up: self.up * flip,
        }
    }

    /// One face of the cube around `pos`, in the order and orientation cube textures have.
    fn cube_face(pos: Vec3, face: usize) -> Eye {
        let (fwd, right, up) = match face {
            0 => (Vec3::X, Vec3::NEG_Z, Vec3::Y),
            1 => (Vec3::NEG_X, Vec3::Z, Vec3::Y),
            2 => (Vec3::Y, Vec3::X, Vec3::NEG_Z),
            3 => (Vec3::NEG_Y, Vec3::X, Vec3::Z),
            4 => (Vec3::Z, Vec3::X, Vec3::Y),
            _ => (Vec3::NEG_Z, Vec3::NEG_X, Vec3::Y),
        };
        Eye {
            pos,
            fwd,
            right,
            up,
        }
    }
}

/// The camera at `t` seconds: it wanders around its place on paths that never quite repeat.
fn camera(shot: &Shot, t: f32, aspect: f32) -> Eye {
    let wave = |a: f32, b: f32, phase: f32| {
        0.62 * (t * std::f32::consts::TAU / a + phase).sin()
            + 0.38 * (t * std::f32::consts::TAU / b + phase * 2.3).sin()
    };
    let pos = shot.eye
        + shot.drift
            * Vec3::new(
                wave(83.0, 47.0, 0.4),
                wave(61.0, 37.0, 1.9),
                wave(113.0, 67.0, 3.1),
            );
    let yaw = (shot.angles.x + shot.sway.x * wave(97.0, 53.0, 5.0)).to_radians();
    let pitch = (shot.angles.y + shot.sway.y * wave(71.0, 43.0, 2.6)).to_radians();
    let fwd = Vec3::new(
        yaw.sin() * pitch.cos(),
        pitch.sin(),
        -yaw.cos() * pitch.cos(),
    );
    // The field of view is meant for a wide window; a narrow one keeps most of the width.
    let mut tan_y = (shot.angles.z.to_radians() * 0.5).tan();
    let mut tan_x = tan_y * aspect;
    let least = tan_y * 1.6;
    if tan_x < least {
        let wider = (least / tan_x).min(1.25);
        tan_x *= wider;
        tan_y *= wider;
    }
    let right = fwd.cross(Vec3::Y).normalize();
    Eye {
        pos,
        fwd,
        right: right * tan_x,
        up: right.cross(fwd) * tan_y,
    }
}

/// The `i`th number of the Halton sequence of `base`.
fn halton(mut i: u32, base: u32) -> f32 {
    let mut f = 1.0;
    let mut r = 0.0;
    while i > 0 {
        f /= base as f32;
        r += f * (i % base) as f32;
        i /= base;
    }
    r
}

fn scaled(size: (u32, u32), k: f32) -> (u32, u32) {
    let s = |v: u32| ((v as f32 * k).round() as u32).max(1);
    (s(size.0), s(size.1))
}

/// The accumulated picture's size for a window: its own, up to `cap` pixels.
fn full_size(out: (u32, u32), cap: f32) -> (u32, u32) {
    let pixels = out.0 as f32 * out.1 as f32;
    scaled(out, (cap / pixels.max(1.0)).sqrt().min(1.0))
}

fn rect(size: (u32, u32)) -> [f32; 4] {
    let (w, h) = (size.0 as f32, size.1 as f32);
    [w, h, 1.0 / w, 1.0 / h]
}

/// A texture's label, size, layers and mip levels.
type Shape<'a> = (&'a str, (u32, u32), u32, u32);

fn texture(
    device: &wgpu::Device,
    (label, size, layers, mips): Shape<'_>,
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: size.0.max(1),
            height: size.1.max(1),
            depth_or_array_layers: layers,
        },
        mip_level_count: mips,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

fn upload(
    card: &Card,
    texture: &wgpu::Texture,
    (mip, layer): (u32, u32),
    size: (u32, u32),
    bytes_per_texel: u32,
    data: &[u8],
) {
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
            bytes_per_row: Some(size.0 * bytes_per_texel),
            rows_per_image: Some(size.1),
        },
        wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
    );
}

const DRAWN: wgpu::TextureUsages =
    wgpu::TextureUsages::RENDER_ATTACHMENT.union(wgpu::TextureUsages::TEXTURE_BINDING);
const LOADED: wgpu::TextureUsages =
    wgpu::TextureUsages::COPY_DST.union(wgpu::TextureUsages::TEXTURE_BINDING);

/// One mip level of one layer.
fn level(texture: &wgpu::Texture, mip: u32, layer: u32) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2),
        base_mip_level: mip,
        mip_level_count: Some(1),
        base_array_layer: layer,
        array_layer_count: Some(1),
        ..wgpu::TextureViewDescriptor::default()
    })
}

fn whole(texture: &wgpu::Texture, dimension: wgpu::TextureViewDimension) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(dimension),
        ..wgpu::TextureViewDescriptor::default()
    })
}

fn depth_picture(device: &wgpu::Device, label: &str, size: (u32, u32)) -> wgpu::TextureView {
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
    level(&texture(device, (label, size, 1, 1), DEPTH, usage), 0, 0)
}

/// Every level of an array of sRGB pictures.
fn picture_array(card: &Card, label: &str, layers: &[Vec<u8>], size: u32) -> wgpu::TextureView {
    let mips = size.ilog2() + 1;
    let out = texture(
        &card.device,
        (label, (size, size), layers.len() as u32, mips),
        wgpu::TextureFormat::Rgba8UnormSrgb,
        LOADED,
    );
    for (layer, pixels) in (0..).zip(layers) {
        let mut px = pixels.clone();
        for mip in 0..mips {
            let s = size >> mip;
            if mip > 0 {
                px = halve(&px, (s * 2) as usize);
            }
            upload(card, &out, (mip, layer), (s, s), 4, &px);
        }
    }
    whole(&out, wgpu::TextureViewDimension::D2Array)
}

const ADD: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Zero,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
};

/// How one of the shader's pipelines draws.
struct Draws<'a> {
    label: &'a str,
    vs: &'a str,
    fs: &'a str,
    format: wgpu::TextureFormat,
    samples: u32,
    blend: Option<wgpu::BlendState>,
    /// Whether it tests depth, and whether it writes it.
    depth: Option<bool>,
    /// The front faces' winding: views that mirror the world turn it round.
    front: Option<wgpu::FrontFace>,
    mesh: bool,
}

impl Default for Draws<'_> {
    fn default() -> Self {
        Draws {
            label: "lounge",
            vs: "vs_screen",
            fs: "fs_shrink",
            format: HDR,
            samples: 1,
            blend: None,
            depth: None,
            front: None,
            mesh: false,
        }
    }
}

const VERTEX_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: std::mem::size_of::<Vertex>() as u64,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &wgpu::vertex_attr_array![
        0 => Float32x3, 1 => Float32x2, 2 => Float32x2, 3 => Uint32, 4 => Unorm8x4, 5 => Float32
    ],
};

/// What every pipeline shares.
struct Shader {
    module: wgpu::ShaderModule,
    layout: wgpu::PipelineLayout,
}

impl Shader {
    fn pipeline(&self, device: &wgpu::Device, draws: &Draws<'_>) -> wgpu::RenderPipeline {
        let mesh = [Some(VERTEX_LAYOUT)];
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(draws.label),
            layout: Some(&self.layout),
            vertex: wgpu::VertexState {
                module: &self.module,
                entry_point: Some(draws.vs),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: if draws.mesh { &mesh } else { &[] },
            },
            primitive: wgpu::PrimitiveState {
                front_face: draws.front.unwrap_or(wgpu::FrontFace::Ccw),
                cull_mode: draws.front.map(|_| wgpu::Face::Back),
                ..wgpu::PrimitiveState::default()
            },
            depth_stencil: draws.depth.map(|write| wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(write),
                depth_compare: Some(wgpu::CompareFunction::Greater),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: draws.samples,
                ..wgpu::MultisampleState::default()
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.module,
                entry_point: Some(draws.fs),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: draws.format,
                    blend: draws.blend,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        })
    }
}

struct Pipelines {
    room: wgpu::RenderPipeline,
    room_mirrored: wgpu::RenderPipeline,
    glass: wgpu::RenderPipeline,
    glass_mirrored: wgpu::RenderPipeline,
    motes: wgpu::RenderPipeline,
    caustic: wgpu::RenderPipeline,
    shrink: wgpu::RenderPipeline,
    accumulate: wgpu::RenderPipeline,
    half: wgpu::RenderPipeline,
    focus: wgpu::RenderPipeline,
    bloom_down: wgpu::RenderPipeline,
    bloom_up: wgpu::RenderPipeline,
    streak: wgpu::RenderPipeline,
}

impl Pipelines {
    /// Every pipeline, unless `card` is told to stop.
    fn new(card: &Card, shader: &Shader) -> Option<Pipelines> {
        let build = |draws: Draws<'_>| {
            card.go_on()?;
            Some(shader.pipeline(&card.device, &draws))
        };
        let mesh = |label, front| {
            build(Draws {
                label,
                vs: "vs_room",
                fs: "fs_room",
                depth: Some(true),
                front: Some(front),
                mesh: true,
                ..Draws::default()
            })
        };
        let glass = |label, front| {
            build(Draws {
                label,
                vs: "vs_glass",
                fs: "fs_glass",
                depth: Some(true),
                front: Some(front),
                ..Draws::default()
            })
        };
        let screen = |label, fs, blend| {
            build(Draws {
                label,
                fs,
                blend,
                ..Draws::default()
            })
        };
        Some(Pipelines {
            room: mesh("lounge room", wgpu::FrontFace::Ccw)?,
            room_mirrored: mesh("lounge room mirrored", wgpu::FrontFace::Cw)?,
            glass: glass("lounge glass", wgpu::FrontFace::Ccw)?,
            glass_mirrored: glass("lounge glass mirrored", wgpu::FrontFace::Cw)?,
            motes: build(Draws {
                label: "lounge motes",
                vs: "vs_mote",
                fs: "fs_mote",
                blend: Some(ADD),
                depth: Some(false),
                ..Draws::default()
            })?,
            caustic: build(Draws {
                label: "lounge caustics",
                vs: "vs_caustic",
                fs: "fs_caustic",
                blend: Some(ADD),
                ..Draws::default()
            })?,
            shrink: screen("lounge shrink", "fs_shrink", None)?,
            accumulate: screen("lounge accumulate", "fs_accumulate", None)?,
            half: screen("lounge half", "fs_half", None)?,
            focus: screen("lounge focus", "fs_focus", None)?,
            bloom_down: screen("lounge bloom down", "fs_bloom_down", None)?,
            bloom_up: screen("lounge bloom up", "fs_bloom_up", Some(ADD))?,
            streak: screen("lounge streak", "fs_streak", None)?,
        })
    }
}

/// Everything that depends on the window's size.
struct Targets {
    out: (u32, u32),
    scene: (u32, u32),
    full: (u32, u32),
    colour: wgpu::TextureView,
    depth: wgpu::TextureView,
    mirror: Vec<wgpu::TextureView>,
    mirror_depth: wgpu::TextureView,
    history: [wgpu::TextureView; 2],
    half: wgpu::TextureView,
    focus: wgpu::TextureView,
    bloom: Vec<wgpu::TextureView>,
    streak: [wgpu::TextureView; 2],
    g_mirror_down: Vec<wgpu::BindGroup>,
    g_room: wgpu::BindGroup,
    /// By which of the two histories is written this frame.
    g_accumulate: [wgpu::BindGroup; 2],
    g_half: [wgpu::BindGroup; 2],
    g_composite: [wgpu::BindGroup; 2],
    g_focus: wgpu::BindGroup,
    g_bloom_down: Vec<wgpu::BindGroup>,
    g_bloom_up: Vec<wgpu::BindGroup>,
    g_streak: [wgpu::BindGroup; 2],
}

/// The scene ([`super::SceneKind::Lounge`]).
pub struct LoungeScene {
    layout: Layout,
    shader: Shader,
    pipes: Pipelines,
    composite: Option<((wgpu::TextureFormat, u32), wgpu::RenderPipeline)>,
    inputs: wgpu::BindGroupLayout,
    views: Vec<(wgpu::Buffer, wgpu::BindGroup)>,
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    /// All indices, and those the mirror needs.
    counts: (u32, u32),
    dummy: wgpu::TextureView,
    dummy_cube: wgpu::TextureView,
    cube: wgpu::TextureView,
    caustic_all: wgpu::TextureView,
    caustic: Vec<wgpu::TextureView>,
    g_caustic: Vec<wgpu::BindGroup>,
    g_none: wgpu::BindGroup,
    g_mirror_room: wgpu::BindGroup,
    /// The pictures drawn once, before the first frame.
    first: Option<First>,
    targets: Option<Targets>,
    frames: u32,
    previous: Option<Mat4>,
    /// Whether the clock stood still for the last frame.
    stood: bool,
    /// Whether this frame is drawn on its own: with nothing of the frames before it and no shift,
    /// so that it depends on the clock alone.
    alone: bool,
    time: f32,
    light_fits: bool,
    /// Draw smaller pictures with fewer steps: the graphics are built into the processor.
    thrifty: bool,
}

/// What is drawn once.
struct First {
    group: wgpu::BindGroup,
    /// The surface detail's pipeline and the sheen's.
    pipes: [wgpu::RenderPipeline; 2],
    detail: Vec<wgpu::TextureView>,
    sheen: wgpu::TextureView,
    cube: wgpu::Texture,
}

impl std::fmt::Debug for LoungeScene {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoungeScene")
            .field("time", &self.time)
            .field("frames", &self.frames)
            .field("indices", &self.counts)
            .field("light_fits", &self.light_fits)
            .field("targets", &self.targets.as_ref().map(|t| (t.scene, t.full)))
            .finish_non_exhaustive()
    }
}

const CLEAR: wgpu::LoadOp<wgpu::Color> = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);

fn screen_pass(
    enc: &mut wgpu::CommandEncoder,
    label: &str,
    (target, load): (&wgpu::TextureView, wgpu::LoadOp<wgpu::Color>),
    pipeline: &wgpu::RenderPipeline,
    groups: [&wgpu::BindGroup; 2],
    instances: (u32, u32),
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
    pass.draw(0..instances.0, 0..instances.1);
}

/// One triangle over the whole target.
const SCREEN: (u32, u32) = (3, 1);

impl LoungeScene {
    /// Build the scene's GPU side.
    #[must_use]
    pub fn new(gpu: &Gpu, init: &SceneInit<'_>) -> LoungeScene {
        LoungeScene::with_sources(gpu, init.textures, &LoungeSources::shipped())
    }

    /// The scene from other files. A layout that does not parse leaves an empty room.
    #[must_use]
    pub fn with_sources(gpu: &Gpu, jar: &JarTextures, sources: &LoungeSources<'_>) -> LoungeScene {
        LoungeScene::build(&Card::of(gpu), jar, sources).expect(NOT_STOPPED)
    }

    /// The scene, unless `card` is told to stop.
    #[allow(clippy::too_many_lines)] // One constructor: textures, layouts, pipelines.
    pub(super) fn build(
        card: &Card,
        jar: &JarTextures,
        sources: &LoungeSources<'_>,
    ) -> Option<LoungeScene> {
        let device = &card.device;
        let thrifty = sources
            .thrift
            .unwrap_or_else(|| card.device_type != wgpu::DeviceType::DiscreteGpu);
        let layout = Layout::parse(sources.layout).unwrap_or_else(|error| {
            tracing::warn!(%error, "title screen: the lounge's layout does not read");
            Layout::default()
        });
        let pictures = Pictures::new(&layout, jar);
        let (mesh, job) = layout.build(&pictures.shapes);
        let (stacks, plates) = layout.glass();
        let blocks = picture_array(card, "lounge blocks", &pictures.blocks, 16);
        let entities = picture_array(card, "lounge mobs", &pictures.entities, 64);
        let (light, light_fits) = decode_light(sources.light, job.size);
        if !light_fits {
            tracing::warn!("title screen: the lounge's light map does not fit its layout");
        }
        let light_map = texture(device, ("lounge light", job.size, 1, 1), HDR, LOADED);
        let bytes = bytemuck::cast_slice(&light);
        upload(card, &light_map, (0, 0), job.size, 8, bytes);
        let light_map = level(&light_map, 0, 0);

        let drawn =
            |label, size, layers, mips| texture(device, (label, size, layers, mips), HDR, DRAWN);
        let detail = drawn("lounge detail", (DETAIL, DETAIL), 1, DETAIL.ilog2());
        let sheen = level(&drawn("lounge sheen", SHEEN, 1, 1), 0, 0);
        let cube = drawn("lounge cube", (CUBE, CUBE), 6, CUBE_MIPS);
        let caustic = drawn("lounge caustics", (CAUSTIC, CAUSTIC), 1, CAUSTIC_MIPS);
        let dummy = texture(device, ("lounge dummy", (1, 1), 6, 1), HDR, LOADED);
        let dummy_cube = whole(&dummy, wgpu::TextureViewDimension::Cube);
        let dummy = level(&dummy, 0, 0);

        let sampler = |label, address, aniso| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some(label),
                address_mode_u: address,
                address_mode_v: address,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                anisotropy_clamp: aniso,
                ..wgpu::SamplerDescriptor::default()
            })
        };
        let pixels = sampler("lounge pixels", wgpu::AddressMode::Repeat, 8);
        let tiled = sampler("lounge tiled", wgpu::AddressMode::Repeat, 1);
        let clamped = sampler("lounge clamped", wgpu::AddressMode::ClampToEdge, 1);

        let entry = |binding, visibility, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty,
            count: None,
        };
        let frag = wgpu::ShaderStages::FRAGMENT;
        let both = wgpu::ShaderStages::VERTEX_FRAGMENT;
        let uniform = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let image = |view_dimension| wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension,
            multisampled: false,
        };
        let filter = wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering);
        let flat = wgpu::TextureViewDimension::D2;
        let many = wgpu::TextureViewDimension::D2Array;
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lounge frame"),
            entries: &[
                entry(0, both, uniform),
                entry(1, both, uniform),
                entry(2, frag, image(many)),
                entry(3, frag, image(many)),
                entry(4, frag, image(flat)),
                entry(5, frag, image(flat)),
                entry(6, frag, image(flat)),
                entry(7, frag, filter),
                entry(8, frag, filter),
                entry(9, frag, filter),
            ],
        });
        let inputs = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lounge inputs"),
            entries: &[
                entry(0, frag, image(flat)),
                entry(1, frag, image(flat)),
                entry(2, frag, image(flat)),
                entry(3, frag, image(flat)),
                entry(4, frag, image(wgpu::TextureViewDimension::Cube)),
            ],
        });
        let shader = Shader {
            layout: device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("lounge"),
                bind_group_layouts: &[Some(&frame_layout), Some(&inputs)],
                immediate_size: 0,
            }),
            module: device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("lounge"),
                source: wgpu::ShaderSource::Wgsl(shader_text(sources.wgsl, thrifty)),
            }),
        };

        let buffer = |label, data: &[u8], size: usize, usage| {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size.max(4) as u64,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            if !data.is_empty() {
                card.queue.write_buffer(&buffer, 0, data);
            }
            buffer
        };
        let mut globals = Globals {
            params: layout.params,
            counts: [
                stacks.len() as f32,
                plates.len() as f32,
                layout.layer("lantern") as f32,
                layout.layer("particles") as f32,
            ],
            probe: layout.probe.extend(0.0).to_array(),
            stacks: [bytemuck::Zeroable::zeroed(); MAX_STACKS],
            plates: [bytemuck::Zeroable::zeroed(); MAX_PLATES],
        };
        globals.stacks[..stacks.len()].copy_from_slice(&stacks);
        globals.plates[..plates.len()].copy_from_slice(&plates);
        let bytes = bytemuck::bytes_of(&globals);
        let global_buffer = buffer(
            "lounge globals",
            bytes,
            bytes.len(),
            wgpu::BufferUsages::UNIFORM,
        );
        let frame_group =
            |uniform: &wgpu::Buffer, detail: &wgpu::TextureView, sheen: &wgpu::TextureView| {
                let view = wgpu::BindingResource::TextureView;
                let resources = [
                    uniform.as_entire_binding(),
                    global_buffer.as_entire_binding(),
                    view(&blocks),
                    view(&entities),
                    view(&light_map),
                    view(detail),
                    view(sheen),
                    wgpu::BindingResource::Sampler(&pixels),
                    wgpu::BindingResource::Sampler(&tiled),
                    wgpu::BindingResource::Sampler(&clamped),
                ];
                let entries: Vec<wgpu::BindGroupEntry<'_>> = (0..)
                    .zip(resources)
                    .map(|(binding, resource)| wgpu::BindGroupEntry { binding, resource })
                    .collect();
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("lounge frame"),
                    layout: &frame_layout,
                    entries: &entries,
                })
            };
        let detail_all = whole(&detail, flat);
        let views: Vec<(wgpu::Buffer, wgpu::BindGroup)> = (0..VIEWS)
            .map(|_| {
                let size = std::mem::size_of::<ViewUniform>();
                let uniform = buffer("lounge view", &[], size, wgpu::BufferUsages::UNIFORM);
                let group = frame_group(&uniform, &detail_all, &sheen);
                (uniform, group)
            })
            .collect();
        let first_group = frame_group(&views[0].0, &dummy, &dummy);
        for face in 0..6 {
            let eye = Eye::cube_face(layout.probe, face);
            let size = (CUBE, CUBE);
            let mut u = view_uniform(&eye, 2.0, 0.0, [size; 3]);
            u.vp = eye.matrix(Vec2::ZERO).to_cols_array_2d();
            let bytes = bytemuck::bytes_of(&u);
            card.queue.write_buffer(&views[2 + face].0, 0, bytes);
        }

        let bytes: &[u8] = bytemuck::cast_slice(&mesh.vertices);
        let vertices = buffer(
            "lounge vertices",
            bytes,
            bytes.len(),
            wgpu::BufferUsages::VERTEX,
        );
        let bytes: &[u8] = bytemuck::cast_slice(&mesh.indices);
        let indices = buffer(
            "lounge indices",
            bytes,
            bytes.len(),
            wgpu::BufferUsages::INDEX,
        );
        let counts = (mesh.indices.len() as u32, mesh.above);

        let pipes = Pipelines::new(card, &shader)?;
        let first_pipes = ["fs_detail", "fs_sheen"].map(|fs| {
            let draws = Draws {
                label: "lounge first",
                fs,
                ..Draws::default()
            };
            shader.pipeline(device, &draws)
        });
        let caustic_all = whole(&caustic, flat);
        let caustic: Vec<_> = (0..CAUSTIC_MIPS).map(|m| level(&caustic, m, 0)).collect();
        let cube_view = whole(&cube, wgpu::TextureViewDimension::Cube);
        let d = &dummy;
        let g_caustic = (0..caustic.len() - 1)
            .map(|m| input_group(device, &inputs, [&caustic[m], d, d, d], &dummy_cube))
            .collect();
        let g_none = input_group(device, &inputs, [d; 4], &dummy_cube);
        let g_mirror_room = input_group(device, &inputs, [d, d, d, &caustic_all], &cube_view);
        let mut scene = LoungeScene {
            layout,
            pipes,
            composite: None,
            views,
            vertices,
            indices,
            counts,
            first: Some(First {
                group: first_group,
                pipes: first_pipes,
                detail: (0..DETAIL.ilog2()).map(|m| level(&detail, m, 0)).collect(),
                sheen,
                cube,
            }),
            dummy_cube,
            cube: cube_view,
            caustic_all,
            caustic,
            g_caustic,
            g_none,
            g_mirror_room,
            dummy,
            shader,
            inputs,
            targets: None,
            frames: 0,
            previous: None,
            stood: false,
            alone: false,
            time: 0.0,
            light_fits,
            thrifty,
        };
        scene.ensure_composite(device, (SCENE_FORMAT, 1));
        Some(scene)
    }

    /// Whether the light map belongs to the layout.
    #[must_use]
    pub fn light_fits(&self) -> bool {
        self.light_fits
    }

    /// The sizes of the traced and the accumulated picture, while there are any.
    #[must_use]
    pub fn picture_sizes(&self) -> Option<[(u32, u32); 2]> {
        self.targets.as_ref().map(|t| [t.scene, t.full])
    }

    fn ensure_targets(&mut self, gpu: &Gpu, out: (u32, u32)) {
        if self.targets.as_ref().is_some_and(|t| t.out == out) {
            return;
        }
        self.targets = None;
        self.previous = None;
        let engine = if self.thrifty {
            self.layout.thrift
        } else {
            self.layout.engine
        };
        let full = full_size(out, engine.cap);
        let scene = scaled(full, engine.scale);
        let mirror_size = scaled(scene, engine.mirror);
        let picture =
            |label, size| level(&texture(&gpu.device, (label, size, 1, 1), HDR, DRAWN), 0, 0);
        let mirror_mips = MIRROR_MIPS.min(mirror_size.0.max(mirror_size.1).ilog2() + 1);
        let shape = ("lounge mirror", mirror_size, 1, mirror_mips);
        let mirror = texture(&gpu.device, shape, HDR, DRAWN);
        let mirror_all = whole(&mirror, wgpu::TextureViewDimension::D2);
        let mirror: Vec<_> = (0..mirror_mips).map(|m| level(&mirror, m, 0)).collect();
        let history = [0, 1].map(|_| picture("lounge history", full));
        let half_size = scaled(full, 0.5);
        let half = picture("lounge half", half_size);
        let focus = picture("lounge focus", half_size);
        let mut bloom = Vec::with_capacity(BLOOM_LEVELS);
        let mut size = half_size;
        let mut streak_size = half_size;
        for i in 0..BLOOM_LEVELS {
            size = scaled(size, 0.5);
            if i == 1 {
                streak_size = size;
            }
            bloom.push(picture("lounge bloom", size));
        }
        let streak = [0, 1].map(|_| picture("lounge streak", streak_size));
        let colour = picture("lounge picture", scene);
        let d = &self.dummy;
        let group = |t| input_group(&gpu.device, &self.inputs, t, &self.dummy_cube);
        self.targets = Some(Targets {
            out,
            scene,
            full,
            depth: depth_picture(&gpu.device, "lounge depth", scene),
            mirror_depth: depth_picture(&gpu.device, "lounge mirror depth", mirror_size),
            g_mirror_down: (0..mirror.len() - 1)
                .map(|m| group([&mirror[m], d, d, d]))
                .collect(),
            g_room: input_group(
                &gpu.device,
                &self.inputs,
                [&mirror_all, d, d, &self.caustic_all],
                &self.cube,
            ),
            g_accumulate: [1, 0].map(|old: usize| group([&colour, &history[old], d, d])),
            g_half: [0, 1].map(|new: usize| group([&history[new], d, d, d])),
            g_composite: [0, 1]
                .map(|new: usize| group([&history[new], &focus, &bloom[0], &streak[1]])),
            g_focus: group([&half, d, d, d]),
            g_bloom_down: (0..BLOOM_LEVELS)
                .map(|i| group([if i == 0 { &half } else { &bloom[i - 1] }, d, d, d]))
                .collect(),
            g_bloom_up: (0..BLOOM_LEVELS - 1)
                .map(|i| group([&bloom[i + 1], d, d, d]))
                .collect(),
            g_streak: [&bloom[1], &streak[0]].map(|from| group([from, d, d, d])),
            colour,
            mirror,
            history,
            half,
            focus,
            bloom,
            streak,
        });
    }

    fn ensure_composite(&mut self, device: &wgpu::Device, key: (wgpu::TextureFormat, u32)) {
        if self.composite.as_ref().is_some_and(|c| c.0 == key) {
            return;
        }
        let draws = Draws {
            label: "lounge composite",
            fs: "fs_composite",
            format: key.0,
            samples: key.1,
            ..Draws::default()
        };
        self.composite = Some((key, self.shader.pipeline(device, &draws)));
    }

    /// The mesh, and the glass and the dust where there is any, seen by view `index`.
    fn draw_world(
        &self,
        enc: &mut wgpu::CommandEncoder,
        label: &str,
        (colour, depth): (&wgpu::TextureView, &wgpu::TextureView),
        index: usize,
        inputs: &wgpu::BindGroup,
    ) {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: colour,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: CLEAR,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            ..wgpu::RenderPassDescriptor::default()
        });
        let pipes = &self.pipes;
        let (room, glass) = if index > 0 {
            (&pipes.room_mirrored, &pipes.glass_mirrored)
        } else {
            (&pipes.room, &pipes.glass)
        };
        pass.set_bind_group(0, &self.views[index].1, &[]);
        pass.set_bind_group(1, inputs, &[]);
        // The cube is the glass's surroundings, without the glass.
        let glassy = index < 2;
        if glassy {
            // It hides much of the room behind it, so it goes first.
            pass.set_pipeline(glass);
            pass.draw(0..36, 0..self.layout.stacks.len() as u32);
        }
        if self.counts.0 > 0 {
            pass.set_pipeline(room);
            pass.set_vertex_buffer(0, self.vertices.slice(..));
            pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
            let count = if index == 1 {
                self.counts.1
            } else {
                self.counts.0
            };
            pass.draw_indexed(0..count, 0, 0..1);
        }
        if glassy {
            pass.set_pipeline(&pipes.motes);
            pass.draw(0..6, 0..MOTES);
        }
    }

    /// The pictures that never change: surface detail, the glow the stacks leave on the counter,
    /// and the room as the glass sees it.
    fn draw_first(&mut self, gpu: &Gpu, enc: &mut wgpu::CommandEncoder) {
        let Some(first) = self.first.take() else {
            return;
        };
        let groups = [&first.group, &self.g_none];
        for (pipeline, to) in first.pipes.iter().zip([&first.detail[0], &first.sheen]) {
            screen_pass(enc, "lounge first", (to, CLEAR), pipeline, groups, SCREEN);
        }
        let shrink = |enc: &mut wgpu::CommandEncoder,
                      from: &wgpu::TextureView,
                      to: &wgpu::TextureView| {
            let d = &self.dummy;
            let input = input_group(&gpu.device, &self.inputs, [from, d, d, d], &self.dummy_cube);
            let groups = [&first.group, &input];
            let to = (to, CLEAR);
            screen_pass(enc, "lounge shrink", to, &self.pipes.shrink, groups, SCREEN);
        };
        for pair in first.detail.windows(2) {
            shrink(enc, &pair[0], &pair[1]);
        }
        let depth = depth_picture(&gpu.device, "lounge cube depth", (CUBE, CUBE));
        for face in 0..6 {
            let mut from = level(&first.cube, 0, face as u32);
            let to = (&from, &depth);
            self.draw_world(enc, "lounge cube", to, 2 + face, &self.g_none);
            for mip in 1..CUBE_MIPS {
                let to = level(&first.cube, mip, face as u32);
                shrink(enc, &from, &to);
                from = to;
            }
        }
    }

    /// The camera's and the mirror's uniforms for this frame; the matrix the next one looks back
    /// through.
    fn write_views(&self, gpu: &Gpu, t: &Targets, encodes: bool) -> Mat4 {
        let out = t.out;
        let eye = camera(&self.layout.shot, self.time, out.0 as f32 / out.1 as f32);
        let step = self.frames % JITTERS + 1;
        let (jitter, number, previous) = if self.alone {
            (Vec2::ZERO, (self.time * 60.0) as u32, None)
        } else {
            let jitter = Vec2::new(halton(step, 2) - 0.5, halton(step, 3) - 0.5);
            (jitter, self.frames, self.previous)
        };
        let texel = Vec2::new(1.0 / t.scene.0 as f32, 1.0 / t.scene.1 as f32);
        let shift = Vec2::new(jitter.x, -jitter.y) * texel * 2.0;
        let still = eye.matrix(Vec2::ZERO);
        let mut u = view_uniform(&eye, 0.0, self.time, [t.scene, t.full, out]);
        u.vp = eye.matrix(shift).to_cols_array_2d();
        u.prev = previous.unwrap_or(still).to_cols_array_2d();
        u.right[3] = (number % 4096) as f32;
        u.jitter = [
            jitter.x * texel.x,
            jitter.y * texel.y,
            if previous.is_some() { 1.0 } else { 0.0 },
            if encodes { 1.0 } else { 0.0 },
        ];
        let bytes = bytemuck::bytes_of(&u);
        gpu.queue.write_buffer(&self.views[0].0, 0, bytes);
        let below = eye.mirrored();
        u.vp = below.matrix(shift).to_cols_array_2d();
        u.eye = below.pos.extend(self.time).to_array();
        u.fwd = below.fwd.extend(1.0).to_array();
        u.right = below.right.extend(u.right[3]).to_array();
        u.up = below.up.extend(0.0).to_array();
        let bytes = bytemuck::bytes_of(&u);
        gpu.queue.write_buffer(&self.views[1].0, 0, bytes);
        still
    }

    /// Record the frame at `time` seconds into `view`: `out` pixels of `format` at `samples`
    /// samples. Writes every pixel.
    pub fn record_into(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        out: (u32, u32),
        (format, samples): (wgpu::TextureFormat, u32),
        time: f32,
    ) {
        self.time = time.max(0.0);
        self.ensure_targets(gpu, (out.0.max(1), out.1.max(1)));
        self.ensure_composite(&gpu.device, (format, samples));
        self.draw_first(gpu, enc);
        let (Some(t), Some((_, composite))) = (&self.targets, &self.composite) else {
            return;
        };
        let still = self.write_views(gpu, t, !format.is_srgb());
        let (main, p) = (&self.views[0].1, &self.pipes);
        let screen = |enc: &mut wgpu::CommandEncoder, label, to, pipeline, input| {
            screen_pass(enc, label, (to, CLEAR), pipeline, [main, input], SCREEN);
        };

        let to = (&self.caustic[0], CLEAR);
        let cells = (6, CAUSTIC_GRID * CAUSTIC_GRID);
        let groups = [main, &self.g_none];
        screen_pass(enc, "lounge caustics", to, &p.caustic, groups, cells);
        for (to, input) in self.caustic[1..].iter().zip(&self.g_caustic) {
            screen(enc, "lounge caustics", to, &p.shrink, input);
        }
        let to = (&t.mirror[0], &t.mirror_depth);
        self.draw_world(enc, "lounge mirror", to, 1, &self.g_mirror_room);
        for (to, input) in t.mirror[1..].iter().zip(&t.g_mirror_down) {
            screen(enc, "lounge mirror", to, &p.shrink, input);
        }
        let to = (&t.colour, &t.depth);
        self.draw_world(enc, "lounge room", to, 0, &t.g_room);

        let new = (self.frames % 2) as usize;
        let (to, input) = (&t.history[new], &t.g_accumulate[new]);
        screen(enc, "lounge accumulate", to, &p.accumulate, input);
        screen(enc, "lounge half", &t.half, &p.half, &t.g_half[new]);
        screen(enc, "lounge focus", &t.focus, &p.focus, &t.g_focus);
        for (to, input) in t.bloom.iter().zip(&t.g_bloom_down) {
            screen(enc, "lounge bloom", to, &p.bloom_down, input);
        }
        for (to, input) in t.streak.iter().zip(&t.g_streak) {
            screen(enc, "lounge streak", to, &p.streak, input);
        }
        for (to, input) in t.bloom.iter().zip(&t.g_bloom_up).rev() {
            let to = (to, wgpu::LoadOp::Load);
            screen_pass(enc, "lounge bloom", to, &p.bloom_up, [main, input], SCREEN);
        }
        screen(
            enc,
            "lounge composite",
            view,
            composite,
            &t.g_composite[new],
        );
        self.previous = Some(still);
        self.frames = self.frames.wrapping_add(1);
    }
}

/// A view's uniform but for its matrices. `sizes`: the scene's picture, the accumulated one, the
/// window.
fn view_uniform(eye: &Eye, kind: f32, time: f32, sizes: [(u32, u32); 3]) -> ViewUniform {
    ViewUniform {
        vp: [[0.0; 4]; 4],
        prev: [[0.0; 4]; 4],
        eye: eye.pos.extend(time).to_array(),
        fwd: eye.fwd.extend(kind).to_array(),
        right: eye.right.extend(0.0).to_array(),
        up: eye.up.extend(0.0).to_array(),
        size: rect(sizes[0]),
        full: rect(sizes[1]),
        out: rect(sizes[2]),
        jitter: [0.0; 4],
    }
}

fn input_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    pictures: [&wgpu::TextureView; 4],
    cube: &wgpu::TextureView,
) -> wgpu::BindGroup {
    let [a, b, c, d] = pictures;
    let entry = |binding, view| wgpu::BindGroupEntry {
        binding,
        resource: wgpu::BindingResource::TextureView(view),
    };
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("lounge inputs"),
        layout,
        entries: &[
            entry(0, a),
            entry(1, b),
            entry(2, c),
            entry(3, d),
            entry(4, cube),
        ],
    })
}

impl Scene for LoungeScene {
    fn name(&self) -> &'static str {
        "lounge"
    }

    fn render(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        frame: &SceneFrame,
    ) {
        // A clock that stands still asks for the picture of one moment, the same every time. The
        // title screen's clock does so for one frame when it comes back: that one goes on from the
        // picture before it.
        let stands = frame.dt_s == 0.0;
        self.alone = stands && (self.stood || self.previous.is_none());
        self.stood = stands;
        self.record_into(
            gpu,
            enc,
            target,
            (frame.width, frame.height),
            (SCENE_FORMAT, 1),
            frame.time_s,
        );
    }

    /// Everything of the window's size; the room, its light and the pipelines stay.
    fn release_gpu_memory(&mut self) {
        self.targets = None;
        self.previous = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shipped() -> Layout {
        Layout::parse(LoungeSources::shipped().layout).expect("the layout reads")
    }

    #[test]
    fn the_jar_list_is_what_the_layout_names() {
        let mut named = texture_paths(LoungeSources::shipped().layout).expect("the layout reads");
        let mut listed: Vec<String> = JAR_TEXTURES.iter().map(|p| (*p).to_owned()).collect();
        named.sort();
        listed.sort();
        assert_eq!(named, listed);
    }

    #[test]
    fn the_lighter_shader_differs_in_its_switch_only() {
        let wgsl = LoungeSources::shipped().wgsl;
        let lighter = shader_text(wgsl, true);
        assert_eq!(shader_text(wgsl, false), wgsl);
        let changed: Vec<_> = wgsl
            .lines()
            .zip(lighter.lines())
            .filter(|(a, b)| a != b)
            .collect();
        assert_eq!(changed.len(), 1, "{changed:?}");
    }

    #[test]
    fn the_light_map_belongs_to_the_layout() {
        let sources = LoungeSources::shipped();
        let job = light_job(sources.layout, &JarTextures::empty()).expect("the layout reads");
        assert!(decode_light(sources.light, job.size).1, "{:?}", job.size);
        assert!(!decode_light(&[], job.size).1);
        let texels = (job.size.0 * job.size.1) as usize;
        let mut seen = vec![false; texels];
        let border = job.border.iter().map(|b| b.0);
        for index in job.texels.iter().map(|t| t.index).chain(border) {
            assert!(!seen[index as usize], "texel {index} belongs to two charts");
            seen[index as usize] = true;
        }
    }

    #[test]
    fn half_floats_and_light_survive_the_round_trip() {
        for v in [0.0, 1.0e-6, 0.001, 0.1, 1.0, 3.5, 15.9] {
            let h = half_float(v);
            let (e, m) = (i32::from(h >> 10), f32::from(h & 0x3FF));
            let back = if e == 0 {
                m * 5.960_464_5e-8
            } else {
                (1.0 + m / 1024.0) * 2.0_f32.powi(e - 15)
            };
            assert!((back - v).abs() <= v * 0.001 + 1.0e-7, "{v}: {back}");
        }
        assert_eq!(
            encode_light(&[[0.0, 16.0, 4.0, 99.0]]),
            [0, 65_535, 32_768, 65_535]
        );
    }

    #[test]
    fn the_camera_never_leaves_its_place_and_never_jumps() {
        let shot = shipped().shot;
        let mut last = camera(&shot, 0.0, 1.78);
        for i in 1..200_000 {
            let t = i as f32 * 0.1;
            let eye = camera(&shot, t, 1.78);
            let reach = shot.drift.abs() + 1.0e-4;
            assert!((eye.pos - shot.eye).abs().cmple(reach).all(), "at {t}");
            assert!((eye.pos - last.pos).length() < 0.02, "at {t}");
            assert!((eye.fwd - last.fwd).length() < 0.002, "at {t}");
            last = eye;
        }
    }

    #[test]
    fn a_mirrored_view_sees_the_mirrored_point_in_the_same_place() {
        let eye = camera(&shipped().shot, 12.0, 1.78);
        let p = Vec3::new(1.2, 2.7, -4.0);
        let q = Vec3::new(p.x, 2.0 * COUNTER_Y - p.y, p.z);
        let a = eye.matrix(Vec2::ZERO) * q.extend(1.0);
        let b = eye.mirrored().matrix(Vec2::ZERO) * p.extend(1.0);
        assert!((a - b).length() < 1.0e-4, "{a} {b}");
        assert!(a.w > 0.0 && (a.z - NEAR).abs() < 1.0e-6);
    }

    #[test]
    fn sizes_are_capped_and_never_zero() {
        let cap = 1920.0 * 1080.0;
        assert_eq!(full_size((1920, 1080), cap), (1920, 1080));
        assert_eq!(full_size((3840, 2160), cap), (1920, 1080));
        assert_eq!(full_size((854, 480), cap), (854, 480));
        assert_eq!(scaled(full_size((1, 1), cap), 0.4), (1, 1));
    }
}
