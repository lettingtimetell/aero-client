//! The lounge as data: `layout.txt` lists its boxes, sprites, mob parts and glass stacks, and this
//! module turns that list into a mesh, an atlas of light map charts and the stacks' plates.
//!
//! One line is one thing; `#` starts a comment. Lengths are blocks; a term that ends in `p` counts
//! pixels (a sixteenth of a block), so `2+4p` is two blocks and four pixels. `1~0.2` is one block
//! give or take 0.2, the same every time. Inside a `rep`, `{a|b|c}` takes the next choice with each
//! repetition.
//!
//! ```text
//! tex NAME PATH R G B [frame=N] [crop=X,Y,W,H] [over=PATH,R,G,B] [ent]
//! set INDEX A B C D                               shader numbers, `P[INDEX]`
//! cam X Y Z YAW PITCH FOV                         degrees; yaw 0 looks along -z, positive is right
//! drift X Y Z YAW PITCH                           how far the camera wanders
//! engine SCALE CAP_W CAP_H MIRROR                 render scale, largest picture, mirror's scale
//! thrift SCALE CAP_W CAP_H MIRROR                 the same for graphics built into the processor
//! probe X Y Z                                     where the surroundings the glass shows are seen
//! box X0 Y0 Z0 X1 Y1 Z1 TEX[/SIDE[/BOTTOM]] [options]
//! sprite X Y Z SIZE YAW TEX [options]             an item standing on (X, Y, Z)
//! part BONE TEX U V W H D X Y Z [options]         a mob's box in pixels, unwrapped as vanilla's
//! stack X Z W D PLATES YAW LIT                    a glass stack on the counter, W x D pixels
//! rep COUNT DX DY DZ ... end
//! ```
//!
//! Options: `emit=GROUP,STRENGTH[,FACES]` (a light for the light map), `glow=G` (how bright it looks),
//! `tint=R,G,B`, `lm=N` (light map texels per block), `mat=N` (the shader's material), `uv=U,V`
//! (texture offset in pixels from the box's corner instead of the block grid), `hide=xXyYzZ` (faces
//! left out), `ghost` (casts no shadow in the light map), `at=X,Y,Z` (where its light is measured),
//! `bone=N` (moved by the shader).

use glam::{Vec2, Vec3};

/// One pixel of a block.
const PX: f32 = 1.0 / 16.0;
/// The light map's width in texels.
const ATLAS_W: u32 = 1024;
/// Light map texels per block unless a box says otherwise.
const LIGHT_RES: f32 = 4.0;
/// How many shader numbers `set` can fill.
pub const PARAMS: usize = 48;
/// The top of the counter: everything the counter mirrors is above it.
pub const COUNTER_Y: f32 = 1.0;
/// The most stacks and plates the shader's tables hold.
pub const MAX_STACKS: usize = 64;
/// See [`MAX_STACKS`].
pub const MAX_PLATES: usize = 448;

/// A vanilla texture the scene uses.
#[derive(Debug, Clone, PartialEq)]
pub struct Texture {
    /// The name the layout calls it by.
    pub name: String,
    /// Its path in the jar.
    pub path: String,
    /// Stand-in colour, and the colour the light map bakes with (sRGB bytes).
    pub rgb: [f32; 3],
    /// Which frame of an animated strip.
    pub frame: u32,
    /// A part of the image: x, y, width, height.
    pub crop: Option<[u32; 4]>,
    /// An overlay under the image, tinted (a potion's liquid).
    pub over: Option<(String, [f32; 3])>,
    /// A 64 pixel wide entity sheet, not a 16 pixel block texture.
    pub entity: bool,
    /// Its layer in its texture array.
    pub layer: u32,
}

#[derive(Debug, Clone, PartialEq)]
struct Options {
    emit: Option<(u32, f32, u32)>,
    glow: f32,
    tint: [f32; 3],
    res: f32,
    mat: u32,
    uv: Option<[f32; 2]>,
    hide: u32,
    ghost: bool,
    at: Option<Vec3>,
    bone: u32,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            emit: None,
            glow: 0.0,
            tint: [1.0; 3],
            res: LIGHT_RES,
            mat: 0,
            uv: None,
            hide: 0,
            ghost: false,
            at: None,
            bone: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct Block {
    min: Vec3,
    max: Vec3,
    /// Top, sides, bottom.
    tex: [usize; 3],
    opt: Options,
}

#[derive(Debug, Clone)]
struct Sprite {
    base: Vec3,
    size: f32,
    yaw: f32,
    tex: usize,
    opt: Options,
}

#[derive(Debug, Clone)]
struct Part {
    tex: usize,
    uv: [f32; 2],
    size: Vec3,
    min: Vec3,
    opt: Options,
}

/// A stack of glass plates on the counter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stack {
    /// Its middle on the counter, x and z.
    pub at: Vec2,
    /// Its footprint in blocks.
    pub size: Vec2,
    /// How many plates.
    pub plates: u32,
    /// Degrees about the vertical.
    pub yaw: f32,
    /// How bright the light under it is.
    pub lit: f32,
}

/// Where the camera stands and how it wanders.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shot {
    /// Position, blocks.
    pub eye: Vec3,
    /// Yaw, pitch and vertical field of view, degrees.
    pub angles: Vec3,
    /// How far the eye wanders from [`Shot::eye`].
    pub drift: Vec3,
    /// How far yaw and pitch wander, degrees.
    pub sway: Vec2,
}

/// Sizes of the scene's own pictures.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Engine {
    /// The ray traced and rasterised picture relative to the accumulated one.
    pub scale: f32,
    /// The accumulated picture is never larger than this many pixels.
    pub cap: f32,
    /// The mirror picture relative to the scene's.
    pub mirror: f32,
}

/// The parsed layout.
#[derive(Debug, Clone)]
pub struct Layout {
    /// The textures, in the order of the file.
    pub textures: Vec<Texture>,
    /// The shader's numbers.
    pub params: [[f32; 4]; PARAMS],
    /// The camera.
    pub shot: Shot,
    /// The scene's own sizes.
    pub engine: Engine,
    /// Its sizes on graphics built into the processor.
    pub thrift: Engine,
    /// Where the glass's surroundings are seen from.
    pub probe: Vec3,
    /// The glass stacks.
    pub stacks: Vec<Stack>,
    blocks: Vec<Block>,
    sprites: Vec<Sprite>,
    parts: Vec<Part>,
}

/// One corner of the mesh.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    /// Blocks.
    pub pos: [f32; 3],
    /// Texture coordinates (repeat).
    pub uv: [f32; 2],
    /// Light map coordinates in texels.
    pub light: [f32; 2],
    /// Texture layer (bits 0-7), normal (8-10), material (12-17), bone (18-23).
    pub data: u32,
    /// Tint, sRGB bytes.
    pub tint: [u8; 4],
    /// How bright it looks by itself.
    pub glow: f32,
}

/// What the scene draws: the mesh and the stacks' plates.
#[derive(Debug, Clone, Default)]
pub struct Mesh {
    /// Corners, four to a face.
    pub vertices: Vec<Vertex>,
    /// Two triangles per face; the faces of boxes that reach above the counter come first.
    pub indices: Vec<u32>,
    /// How many of [`Mesh::indices`] the mirror needs.
    pub above: u32,
    /// The light map's size in texels.
    pub atlas: (u32, u32),
}

/// One light map texel to measure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Texel {
    /// Where, on the surface.
    pub pos: Vec3,
    /// The surface's normal; zero measures from all around.
    pub normal: Vec3,
    /// Its place in the light map: `y * width + x`.
    pub index: u32,
    /// The surface it belongs to: light never spreads from one to another.
    pub chart: u32,
}

/// A box as the light map's ray tracer sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Occluder {
    /// Corners.
    pub min: Vec3,
    /// See [`Occluder::min`].
    pub max: Vec3,
    /// Linear reflectance.
    pub albedo: Vec3,
    /// Light group 0-3, strength, and the faces that shine (bit per normal index).
    pub emit: Option<(u32, f32, u32)>,
}

/// Everything the light map is computed from.
#[derive(Debug, Clone, Default)]
pub struct LightJob {
    /// The light map's size.
    pub size: (u32, u32),
    /// The texels in use.
    pub texels: Vec<Texel>,
    /// Texels only filled in from their neighbours: place and surface.
    pub border: Vec<(u32, u32)>,
    /// The boxes.
    pub occluders: Vec<Occluder>,
    /// The four light groups' colours.
    pub colours: [Vec3; 4],
}

/// One stack for the shader.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct StackData {
    /// Middle x, base y, middle z, light.
    pub at: [f32; 4],
    /// Half width, height, half depth, first plate.
    pub half: [f32; 4],
    /// Cosine and sine of the yaw, plate count, a random number.
    pub turn: [f32; 4],
    /// The nearest other stacks (-1 = none).
    pub near: [f32; 4],
}

/// One plate for the shader, in its stack's own frame.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct PlateData {
    /// Middle x and z, a broken corner (which one, and as the fraction how much of it; 0 = whole),
    /// the sine of its own small turn.
    pub at: [f32; 4],
    /// Half width, half depth, bottom, top.
    pub size: [f32; 4],
}

/// The normals the index in [`Vertex::data`] stands for.
pub const NORMALS: [Vec3; 6] = [
    Vec3::NEG_X,
    Vec3::X,
    Vec3::NEG_Y,
    Vec3::Y,
    Vec3::NEG_Z,
    Vec3::Z,
];

fn hash(x: u32, salt: u32) -> f32 {
    let mut h = x.wrapping_mul(0x9e37_79b9) ^ salt.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 16;
    h = h.wrapping_mul(0x7feb_352d);
    h ^= h >> 15;
    h = h.wrapping_mul(0x846c_a68b);
    h ^= h >> 16;
    (h >> 8) as f32 / 16_777_216.0
}

/// sRGB (0..=1) to linear.
pub fn linear(c: f32) -> f32 {
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Reads numbers; every one with a `~` gets its own random part.
struct Numbers {
    line: u32,
    count: u32,
}

impl Numbers {
    fn get(&mut self, text: &str) -> Result<f32, String> {
        let (base, spread) = match text.split_once('~') {
            Some((base, spread)) => (base, terms(spread)?),
            None => (text, 0.0),
        };
        self.count += 1;
        Ok(terms(base)? + (hash(self.line * 64 + self.count, 77) * 2.0 - 1.0) * spread)
    }
}

/// A sum of terms such as `2+4p` or `-3p`.
fn terms(text: &str) -> Result<f32, String> {
    let mut sum = 0.0;
    let mut start = 0;
    let bytes = text.as_bytes();
    for i in 1..=bytes.len() {
        let ends = i == bytes.len() || bytes[i] == b'+' || bytes[i] == b'-';
        if !ends {
            continue;
        }
        let term = &text[start..i];
        let (digits, unit) = match term.strip_suffix('p') {
            Some(digits) => (digits, PX),
            None => (term, 1.0),
        };
        let value: f32 = digits
            .parse()
            .map_err(|_| format!("`{text}` is not a length"))?;
        sum += value * unit;
        start = i;
    }
    if bytes.is_empty() {
        return Err("a number is missing".into());
    }
    Ok(sum)
}

fn face_mask(text: &str) -> u32 {
    "xXyYzZ"
        .chars()
        .enumerate()
        .filter(|(_, c)| text.contains(*c))
        .fold(0, |mask, (i, _)| mask | 1 << i)
}

impl Default for Layout {
    /// An empty room.
    fn default() -> Layout {
        Layout {
            textures: Vec::new(),
            params: [[0.0; 4]; PARAMS],
            shot: Shot {
                eye: Vec3::new(0.0, 2.0, 0.0),
                angles: Vec3::new(0.0, 0.0, 50.0),
                drift: Vec3::ZERO,
                sway: Vec2::ZERO,
            },
            engine: Engine {
                scale: 0.75,
                cap: 1920.0 * 1080.0,
                mirror: 0.6,
            },
            thrift: Engine {
                scale: 0.6,
                cap: 1280.0 * 720.0,
                mirror: 0.5,
            },
            probe: Vec3::new(1.0, 1.5, 0.0),
            stacks: Vec::new(),
            blocks: Vec::new(),
            sprites: Vec::new(),
            parts: Vec::new(),
        }
    }
}

impl Layout {
    /// Read a layout.
    ///
    /// # Errors
    /// What is wrong, with the line's number.
    pub fn parse(text: &str) -> Result<Layout, String> {
        let lines: Vec<(usize, &str)> = text
            .lines()
            .enumerate()
            .map(|(i, line)| (i + 1, line.split('#').next().unwrap_or("").trim()))
            .filter(|(_, line)| !line.is_empty())
            .collect();
        let mut layout = Layout::default();
        let mut salt = 0;
        layout.run(&lines, Vec3::ZERO, 0, &mut salt)?;
        if layout.stacks.len() > MAX_STACKS {
            return Err(format!("{} stacks", layout.stacks.len()));
        }
        Ok(layout)
    }

    fn run(
        &mut self,
        lines: &[(usize, &str)],
        offset: Vec3,
        index: usize,
        salt: &mut u32,
    ) -> Result<(), String> {
        let mut i = 0;
        while i < lines.len() {
            let (number, line) = lines[i];
            let at = |error: String| format!("line {number}: {error}");
            if let Some(rest) = line.strip_prefix("rep ") {
                let mut depth = 1;
                let mut end = i + 1;
                while end < lines.len() {
                    if lines[end].1.starts_with("rep ") {
                        depth += 1;
                    } else if lines[end].1 == "end" {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    end += 1;
                }
                if depth != 0 {
                    return Err(at("`rep` without `end`".into()));
                }
                let words: Vec<&str> = rest.split_whitespace().collect();
                if words.len() != 4 {
                    return Err(at("rep COUNT DX DY DZ".into()));
                }
                let count: usize = words[0].parse().map_err(|_| at("a count".into()))?;
                let step = Vec3::new(
                    terms(words[1]).map_err(at)?,
                    terms(words[2]).map_err(at)?,
                    terms(words[3]).map_err(at)?,
                );
                for k in 0..count {
                    self.run(&lines[i + 1..end], offset + step * k as f32, k, salt)?;
                }
                i = end + 1;
                continue;
            }
            *salt += 1;
            let line = choose(line, index);
            self.line(&line, offset, *salt).map_err(at)?;
            i += 1;
        }
        Ok(())
    }

    /// The texture layers that sprites use.
    #[must_use]
    pub fn sprite_layers(&self) -> Vec<u32> {
        self.sprites
            .iter()
            .map(|s| self.textures[s.tex].layer)
            .collect()
    }

    /// The layer of the texture called `name` in its array, 0 if there is none.
    #[must_use]
    pub fn layer(&self, name: &str) -> u32 {
        self.texture(name).map_or(0, |i| self.textures[i].layer)
    }

    fn texture(&self, name: &str) -> Result<usize, String> {
        self.textures
            .iter()
            .position(|t| t.name == name)
            .ok_or_else(|| format!("no texture `{name}`"))
    }

    fn options(&self, words: &[&str], offset: Vec3, n: &mut Numbers) -> Result<Options, String> {
        let mut opt = Options::default();
        for word in words {
            let (key, value) = word.split_once('=').unwrap_or((word, ""));
            let list: Vec<&str> = value.split(',').collect();
            let mut value_at = |i: usize| n.get(list.get(i).copied().unwrap_or(""));
            match key {
                "emit" => {
                    let faces = list.get(2).map_or(63, |f| face_mask(f));
                    opt.emit = Some((value_at(0)? as u32, value_at(1)?, faces));
                }
                "glow" => opt.glow = value_at(0)?,
                "tint" => opt.tint = [value_at(0)?, value_at(1)?, value_at(2)?],
                "lm" => opt.res = value_at(0)?,
                "mat" => opt.mat = value_at(0)? as u32,
                "uv" => opt.uv = Some([value_at(0)?, value_at(1)?]),
                "hide" => opt.hide = face_mask(value),
                "ghost" => opt.ghost = true,
                "at" => {
                    opt.at = Some(Vec3::new(value_at(0)?, value_at(1)?, value_at(2)?) + offset);
                }
                "bone" => opt.bone = value_at(0)? as u32,
                _ => return Err(format!("no option `{word}`")),
            }
        }
        Ok(opt)
    }

    #[allow(clippy::too_many_lines)] // One arm per word of the format.
    fn line(&mut self, line: &str, offset: Vec3, salt: u32) -> Result<(), String> {
        let words: Vec<&str> = line.split_whitespace().collect();
        let mut n = Numbers {
            line: salt,
            count: 0,
        };
        let need = |count: usize| {
            if words.len() > count {
                Ok(())
            } else {
                Err(format!("`{}` needs {count} values", words[0]))
            }
        };
        match words[0] {
            "tex" => {
                need(5)?;
                let mut texture = Texture {
                    name: words[1].to_owned(),
                    path: words[2].to_owned(),
                    rgb: [n.get(words[3])?, n.get(words[4])?, n.get(words[5])?],
                    frame: 0,
                    crop: None,
                    over: None,
                    entity: false,
                    layer: 0,
                };
                for word in &words[6..] {
                    let (key, value) = word.split_once('=').unwrap_or((word, ""));
                    let list: Vec<&str> = value.split(',').collect();
                    match key {
                        "frame" => texture.frame = terms(value)? as u32,
                        "crop" if list.len() == 4 => {
                            let mut crop = [0; 4];
                            for (c, word) in crop.iter_mut().zip(&list) {
                                *c = terms(word)? as u32;
                            }
                            texture.crop = Some(crop);
                        }
                        "over" if list.len() == 4 => {
                            texture.over = Some((
                                list[0].to_owned(),
                                [terms(list[1])?, terms(list[2])?, terms(list[3])?],
                            ));
                        }
                        "ent" => texture.entity = true,
                        _ => return Err(format!("no option `{word}`")),
                    }
                }
                texture.layer = self
                    .textures
                    .iter()
                    .filter(|t| t.entity == texture.entity)
                    .count() as u32;
                self.textures.push(texture);
            }
            "set" => {
                need(5)?;
                let index: usize = words[1].parse().map_err(|_| "an index".to_owned())?;
                let slot = self.params.get_mut(index).ok_or("the index is too high")?;
                for (value, word) in slot.iter_mut().zip(&words[2..6]) {
                    *value = n.get(word)?;
                }
            }
            "cam" => {
                need(6)?;
                self.shot.eye = Vec3::new(n.get(words[1])?, n.get(words[2])?, n.get(words[3])?);
                self.shot.angles = Vec3::new(n.get(words[4])?, n.get(words[5])?, n.get(words[6])?);
            }
            "drift" => {
                need(5)?;
                self.shot.drift = Vec3::new(n.get(words[1])?, n.get(words[2])?, n.get(words[3])?);
                self.shot.sway = Vec2::new(n.get(words[4])?, n.get(words[5])?);
            }
            "engine" | "thrift" => {
                need(4)?;
                let engine = Engine {
                    scale: n.get(words[1])?,
                    cap: n.get(words[2])? * n.get(words[3])?,
                    mirror: n.get(words[4])?,
                };
                if words[0] == "engine" {
                    self.engine = engine;
                } else {
                    self.thrift = engine;
                }
            }
            "probe" => {
                need(3)?;
                self.probe = Vec3::new(n.get(words[1])?, n.get(words[2])?, n.get(words[3])?);
            }
            "box" => {
                need(7)?;
                let a = Vec3::new(n.get(words[1])?, n.get(words[2])?, n.get(words[3])?) + offset;
                let b = Vec3::new(n.get(words[4])?, n.get(words[5])?, n.get(words[6])?) + offset;
                let names: Vec<&str> = words[7].split('/').collect();
                let top = self.texture(names[0])?;
                let side = names.get(1).map_or(Ok(top), |t| self.texture(t))?;
                let bottom = names.get(2).map_or(Ok(top), |t| self.texture(t))?;
                let opt = self.options(&words[8..], offset, &mut n)?;
                self.blocks.push(Block {
                    min: a.min(b),
                    max: a.max(b),
                    tex: [top, side, bottom],
                    opt,
                });
            }
            "sprite" => {
                need(6)?;
                let base = Vec3::new(n.get(words[1])?, n.get(words[2])?, n.get(words[3])?) + offset;
                let (size, yaw) = (n.get(words[4])?, n.get(words[5])?);
                let tex = self.texture(words[6])?;
                let opt = self.options(&words[7..], offset, &mut n)?;
                self.sprites.push(Sprite {
                    base,
                    size,
                    yaw,
                    tex,
                    opt,
                });
            }
            "part" => {
                need(10)?;
                let bone = n.get(words[1])? as u32;
                let tex = self.texture(words[2])?;
                let uv = [n.get(words[3])?, n.get(words[4])?];
                let size = Vec3::new(n.get(words[5])?, n.get(words[6])?, n.get(words[7])?);
                let min = Vec3::new(n.get(words[8])?, n.get(words[9])?, n.get(words[10])?);
                let mut opt = self.options(&words[11..], offset, &mut n)?;
                opt.bone = bone;
                self.parts.push(Part {
                    tex,
                    uv,
                    size,
                    min,
                    opt,
                });
            }
            "stack" => {
                need(7)?;
                self.stacks.push(Stack {
                    at: Vec2::new(n.get(words[1])? + offset.x, n.get(words[2])? + offset.z),
                    size: Vec2::new(n.get(words[3])?, n.get(words[4])?) * PX,
                    plates: n.get(words[5])?.round().clamp(1.0, 16.0) as u32,
                    yaw: n.get(words[6])?,
                    lit: n.get(words[7])?,
                });
            }
            other => return Err(format!("no word `{other}`")),
        }
        Ok(())
    }

    /// A plate's thickness in blocks (`set 17`, the first number, in pixels).
    fn thickness(&self) -> f32 {
        self.params[17][0].max(0.1) * PX
    }

    /// The stacks and their plates as the shader reads them. Each plate lies a little askew.
    #[must_use]
    pub fn glass(&self) -> (Vec<StackData>, Vec<PlateData>) {
        let thickness = self.thickness();
        let mut stacks = Vec::with_capacity(self.stacks.len());
        let mut plates: Vec<PlateData> = Vec::new();
        for (i, stack) in self.stacks.iter().enumerate() {
            let first = plates.len();
            let count = (stack.plates as usize).min(MAX_PLATES - first);
            let mut y = 0.0;
            let mut half = Vec2::ZERO;
            let mut shift = Vec2::ZERO;
            for k in 0..count {
                let r = |salt: u32| hash((i * 32 + k) as u32, 100 + salt) * 2.0 - 1.0;
                shift = shift * 0.6 + Vec2::new(r(0), r(1)) * 0.35 * PX;
                let h = Vec2::new(
                    stack.size.x * 0.5 - (0.5 + 0.5 * r(2)) * 0.35 * PX,
                    stack.size.y * 0.5 - (0.5 + 0.5 * r(3)) * 0.35 * PX,
                );
                // Most lie almost square, a few are turned; some are cut thinner, and a few have lost
                // a corner.
                let turned = if r(8) > 0.55 { r(9) * 0.17 } else { 0.0 };
                let turn = r(5) * 0.02 + turned;
                let cut = match r(6) {
                    x if x < -0.25 => 0.5,
                    x if x < 0.1 => 0.75,
                    _ => 1.0,
                };
                let thick = thickness * cut;
                let broken = if k > 0 && r(10) > 0.45 {
                    (r(11) * 4.0 + 4.0).floor().clamp(0.0, 7.0) + 0.05 + 0.45 * (r(12) + 1.0)
                } else {
                    0.0
                };
                plates.push(PlateData {
                    at: [shift.x, shift.y, broken, turn.sin()],
                    size: [h.x, h.y, y, y + thick],
                });
                let reach = Vec2::new(
                    h.x * turn.cos() + h.y * turn.sin().abs(),
                    h.y * turn.cos() + h.x * turn.sin().abs(),
                );
                half = half.max(reach + shift.abs());
                y += thick + 0.0014 + 0.0016 * r(7).abs();
            }
            let mut near: Vec<(f32, usize)> = self
                .stacks
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(j, other)| (other.at.distance(stack.at), j))
                .collect();
            near.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut near_ids = [-1.0; 4];
            for (slot, (distance, j)) in near_ids.iter_mut().zip(near) {
                if distance < 2.5 {
                    *slot = j as f32;
                }
            }
            let yaw = stack.yaw.to_radians();
            stacks.push(StackData {
                at: [stack.at.x, COUNTER_Y, stack.at.y, stack.lit],
                half: [half.x + 0.002, y, half.y + 0.002, first as f32],
                turn: [yaw.cos(), yaw.sin(), count as f32, hash(i as u32, 55)],
                near: near_ids,
            });
        }
        (stacks, plates)
    }

    /// The mesh, and what its light map is computed from. `images` are the block textures' pixels
    /// (16 x 16 RGBA, by [`Texture::layer`]): a sprite's shape comes from its picture.
    #[must_use]
    pub fn build(&self, images: &[Vec<u8>]) -> (Mesh, LightJob) {
        let mut b = Builder::default();
        // The camera hardly moves, so what is near it comes first and hides the rest from the
        // shader: the small things, then the boxes by distance. Boxes that end at or below the
        // counter's top are never mirrored: they come last.
        for sprite in &self.sprites {
            self.sprite(&mut b, sprite, images);
        }
        for part in &self.parts {
            self.part(&mut b, part);
        }
        let mut order: Vec<&Block> = self.blocks.iter().collect();
        let away = |block: &Block| ((block.min + block.max) * 0.5).distance(self.shot.eye);
        order.sort_by(|a, b| {
            let below = |block: &Block| block.max.y <= COUNTER_Y;
            below(a).cmp(&below(b)).then(away(a).total_cmp(&away(b)))
        });
        let split = order.iter().position(|block| block.max.y <= COUNTER_Y);
        let split = split.unwrap_or(order.len());
        for block in &order[..split] {
            self.block(&mut b, block);
        }
        let above = b.vertices.len() / 4 * 6;
        for block in &order[split..] {
            self.block(&mut b, block);
        }
        for block in &self.blocks {
            if block.opt.ghost || block.opt.bone != 0 {
                continue;
            }
            let rgb = self.textures[block.tex[1]].rgb;
            b.job.occluders.push(Occluder {
                min: block.min,
                max: block.max,
                albedo: Vec3::new(
                    linear(rgb[0] / 255.0) * block.opt.tint[0],
                    linear(rgb[1] / 255.0) * block.opt.tint[1],
                    linear(rgb[2] / 255.0) * block.opt.tint[2],
                ),
                emit: block.opt.emit,
            });
        }
        // The stacks light the room as plain glowing boxes.
        for (stack, data) in self.stacks.iter().zip(self.glass().0) {
            let yaw = stack.yaw.to_radians();
            let half = Vec2::new(
                stack.size.x * yaw.cos().abs() + stack.size.y * yaw.sin().abs(),
                stack.size.y * yaw.cos().abs() + stack.size.x * yaw.sin().abs(),
            ) * 0.45;
            let height = data.half[1];
            b.job.occluders.push(Occluder {
                min: Vec3::new(stack.at.x - half.x, COUNTER_Y, stack.at.y - half.y),
                max: Vec3::new(stack.at.x + half.x, COUNTER_Y + height, stack.at.y + half.y),
                albedo: Vec3::splat(0.3),
                emit: Some((2, stack.lit, 63)),
            });
        }
        let height = (b.shelf_y + b.shelf_h).max(1).next_multiple_of(4);
        b.job.size = (ATLAS_W, height);
        for (colour, p) in b.job.colours.iter_mut().zip(&self.params) {
            *colour = Vec3::new(p[0], p[1], p[2]);
        }
        let indices = (0..b.vertices.len() as u32 / 4)
            .flat_map(|q| [0, 1, 2, 0, 2, 3].map(|k| q * 4 + k))
            .collect();
        (
            Mesh {
                vertices: b.vertices,
                indices,
                above: above as u32,
                atlas: (ATLAS_W, height),
            },
            b.job,
        )
    }

    fn block(&self, b: &mut Builder, block: &Block) {
        let size = block.max - block.min;
        for (face, &normal) in NORMALS.iter().enumerate() {
            if block.opt.hide & (1 << face) != 0 {
                continue;
            }
            // The face's own axes: `u` to the right and `v` down, seen from outside.
            let (origin, u, v) = match face {
                0 => (
                    Vec3::new(block.min.x, block.max.y, block.min.z),
                    Vec3::Z * size.z,
                    Vec3::NEG_Y * size.y,
                ),
                1 => (
                    Vec3::new(block.max.x, block.max.y, block.max.z),
                    Vec3::NEG_Z * size.z,
                    Vec3::NEG_Y * size.y,
                ),
                2 => (
                    Vec3::new(block.min.x, block.min.y, block.max.z),
                    Vec3::X * size.x,
                    Vec3::NEG_Z * size.z,
                ),
                3 => (
                    Vec3::new(block.min.x, block.max.y, block.min.z),
                    Vec3::X * size.x,
                    Vec3::Z * size.z,
                ),
                4 => (
                    Vec3::new(block.max.x, block.max.y, block.min.z),
                    Vec3::NEG_X * size.x,
                    Vec3::NEG_Y * size.y,
                ),
                _ => (
                    Vec3::new(block.min.x, block.max.y, block.max.z),
                    Vec3::X * size.x,
                    Vec3::NEG_Y * size.y,
                ),
            };
            let tex = match face {
                3 => block.tex[0],
                2 => block.tex[2],
                _ => block.tex[1],
            };
            let uv = |p: Vec3| -> [f32; 2] {
                if let Some(offset) = block.opt.uv {
                    let local = p - origin;
                    return [
                        offset[0] * PX + local.dot(u.normalize_or_zero()),
                        offset[1] * PX + local.dot(v.normalize_or_zero()),
                    ];
                }
                match face {
                    0 => [p.z, -p.y],
                    1 => [-p.z, -p.y],
                    2 => [p.x, -p.z],
                    3 => [p.x, p.z],
                    4 => [-p.x, -p.y],
                    _ => [p.x, -p.y],
                }
            };
            let chart = match block.opt.at {
                Some(at) => b.probe(at),
                None if block.opt.glow > 0.0 && block.opt.mat == 1 => b.dark(),
                None => b.chart(origin, u, v, normal, block.opt.res),
            };
            let corners = [origin, origin + v, origin + v + u, origin + u];
            let places = [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]];
            let data = self.data(tex, face as u32, &block.opt);
            for (corner, place) in corners.iter().zip(places) {
                b.vertices.push(Vertex {
                    pos: corner.to_array(),
                    uv: uv(*corner),
                    light: chart.at(place),
                    data,
                    tint: tint(&block.opt),
                    glow: block.opt.glow,
                });
            }
        }
    }

    fn data(&self, tex: usize, normal: u32, opt: &Options) -> u32 {
        (self.textures[tex].layer & 0xFF)
            | normal << 8
            | (opt.mat & 63) << 12
            | (opt.bone & 63) << 18
    }

    /// An item as vanilla builds it: its picture one pixel thick.
    fn sprite(&self, b: &mut Builder, sprite: &Sprite, images: &[Vec<u8>]) {
        let layer = self.textures[sprite.tex].layer as usize;
        let Some(image) = images.get(layer) else {
            return;
        };
        let solid = |x: i32, y: i32| {
            (0..16).contains(&x)
                && (0..16).contains(&y)
                && image
                    .get((y * 16 + x) as usize * 4 + 3)
                    .is_some_and(|a| *a > 25)
        };
        // Items stand on their lowest pixel.
        let Some(floor) = (0..16).rev().find(|y| (0..16).any(|x| solid(x, *y))) else {
            return;
        };
        let px = sprite.size * PX;
        let yaw = sprite.yaw.to_radians();
        let right = Vec3::new(yaw.cos(), 0.0, yaw.sin());
        let out = Vec3::new(-yaw.sin(), 0.0, yaw.cos());
        let place = |x: f32, y: f32, z: f32| {
            sprite.base
                + right * ((x - 8.0) * px)
                + Vec3::Y * ((floor as f32 + 1.0 - y) * px)
                + out * (z * px)
        };
        let light = b.probe(
            sprite
                .opt
                .at
                .unwrap_or(sprite.base + Vec3::Y * sprite.size * 0.4),
        );
        let facing = |d: Vec3| {
            (0..6)
                .max_by(|&i, &j| NORMALS[i].dot(d).total_cmp(&NORMALS[j].dot(d)))
                .unwrap_or(0) as u32
        };
        let mut quad = |corners: [Vec3; 4], uv: [[f32; 2]; 4], normal: Vec3| {
            let data = self.data(sprite.tex, facing(normal), &sprite.opt);
            for (corner, uv) in corners.iter().zip(uv) {
                b.vertices.push(Vertex {
                    pos: corner.to_array(),
                    uv: [uv[0] * PX, uv[1] * PX],
                    light: light.at([0.5, 0.5]),
                    data,
                    tint: tint(&sprite.opt),
                    glow: sprite.opt.glow,
                });
            }
        };
        for y in 0..16 {
            let mut x = 0;
            while x < 16 {
                if !solid(x, y) {
                    x += 1;
                    continue;
                }
                let start = x;
                while solid(x, y) {
                    x += 1;
                }
                let (x0, x1, y0, y1) = (start as f32, x as f32, y as f32, y as f32 + 1.0);
                let uv = [[x0, y0], [x0, y1], [x1, y1], [x1, y0]];
                quad(uv.map(|[x, y]| place(x, y, 0.5)), uv, out);
                let back = [uv[3], uv[2], uv[1], uv[0]];
                quad(back.map(|[x, y]| place(x, y, -0.5)), back, -out);
                // The run's two ends, coloured by the pixel they close off.
                let side = |x: f32, px: f32, dir: f32| {
                    let (a, c) = if dir < 0.0 { (-0.5, 0.5) } else { (0.5, -0.5) };
                    (
                        [
                            place(x, y0, a),
                            place(x, y1, a),
                            place(x, y1, c),
                            place(x, y0, c),
                        ],
                        [[px, y0 + 0.5]; 4],
                    )
                };
                let (corners, uv) = side(x0, x0 + 0.5, -1.0);
                quad(corners, uv, -right);
                let (corners, uv) = side(x1, x1 - 0.5, 1.0);
                quad(corners, uv, right);
            }
            // The rims above and below, a run at a time.
            for (dy, normal) in [(-1, Vec3::Y), (1, Vec3::NEG_Y)] {
                let mut x = 0;
                while x < 16 {
                    if !(solid(x, y) && !solid(x, y + dy)) {
                        x += 1;
                        continue;
                    }
                    let start = x;
                    while solid(x, y) && !solid(x, y + dy) {
                        x += 1;
                    }
                    let (x0, x1) = (start as f32, x as f32);
                    let edge = if dy < 0 { y as f32 } else { y as f32 + 1.0 };
                    let (a, c) = if dy < 0 { (-0.5, 0.5) } else { (0.5, -0.5) };
                    let v = y as f32 + 0.5;
                    quad(
                        [
                            place(x0, edge, a),
                            place(x0, edge, c),
                            place(x1, edge, c),
                            place(x1, edge, a),
                        ],
                        [[x0, v], [x0, v], [x1, v], [x1, v]],
                        normal,
                    );
                }
            }
        }
    }

    /// A mob's box with vanilla's unwrapping, in its bone's own space.
    fn part(&self, b: &mut Builder, part: &Part) {
        let light = b.probe(part.opt.at.unwrap_or(Vec3::ZERO));
        let (min, max) = (part.min * PX, (part.min + part.size) * PX);
        let (w, h, d) = (part.size.x, part.size.y, part.size.z);
        let [u, v] = part.uv;
        for face in 0..6 {
            if part.opt.hide & (1 << face) != 0 {
                continue;
            }
            let (corners, rect) = match face {
                0 => (
                    [[0, 1, 0], [0, 0, 0], [0, 0, 1], [0, 1, 1]],
                    [u + d + w, v + d, d, h],
                ),
                1 => (
                    [[1, 1, 1], [1, 0, 1], [1, 0, 0], [1, 1, 0]],
                    [u, v + d, d, h],
                ),
                2 => (
                    [[0, 0, 1], [0, 0, 0], [1, 0, 0], [1, 0, 1]],
                    [u + d + w, v, w, d],
                ),
                3 => (
                    [[0, 1, 0], [0, 1, 1], [1, 1, 1], [1, 1, 0]],
                    [u + d, v, w, d],
                ),
                4 => (
                    [[1, 1, 0], [1, 0, 0], [0, 0, 0], [0, 1, 0]],
                    [u + d + w + d, v + d, w, h],
                ),
                _ => (
                    [[0, 1, 1], [0, 0, 1], [1, 0, 1], [1, 1, 1]],
                    [u + d, v + d, w, h],
                ),
            };
            let data = self.data(part.tex, face as u32, &part.opt);
            let places = [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]];
            for (corner, place) in corners.iter().zip(places) {
                let pick = |k: usize| if corner[k] == 0 { min[k] } else { max[k] };
                b.vertices.push(Vertex {
                    pos: [pick(0), pick(1), pick(2)],
                    uv: [
                        (rect[0] + rect[2] * place[0]) / 64.0,
                        (rect[1] + rect[3] * place[1]) / 64.0,
                    ],
                    light: light.at([0.5, 0.5]),
                    data,
                    tint: tint(&part.opt),
                    glow: part.opt.glow,
                });
            }
        }
    }
}

fn tint(opt: &Options) -> [u8; 4] {
    let c = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [c(opt.tint[0]), c(opt.tint[1]), c(opt.tint[2]), 255]
}

/// The next choice of every `{a|b|c}`.
fn choose(line: &str, index: usize) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some((before, after)) = rest.split_once('{') {
        out.push_str(before);
        let (choices, tail) = after.split_once('}').unwrap_or((after, ""));
        let choices: Vec<&str> = choices.split('|').collect();
        out.push_str(choices[index % choices.len()]);
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// A face's rectangle in the light map.
#[derive(Debug, Clone, Copy)]
struct Chart {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    /// The face's height runs along the light map's width.
    turned: bool,
}

impl Chart {
    fn at(&self, place: [f32; 2]) -> [f32; 2] {
        let [s, t] = if self.turned {
            [place[1], place[0]]
        } else {
            place
        };
        [self.x + self.w * s, self.y + self.h * t]
    }
}

#[derive(Debug, Default)]
struct Builder {
    vertices: Vec<Vertex>,
    job: LightJob,
    shelf_x: u32,
    shelf_y: u32,
    shelf_h: u32,
    charts: u32,
    dark: Option<Chart>,
}

impl Builder {
    /// Room for `w` x `h` texels and a border around them; the corner inside the border.
    fn place(&mut self, w: u32, h: u32) -> (u32, u32) {
        let (w, h) = (w + 2, h + 2);
        if self.shelf_x + w > ATLAS_W {
            self.shelf_x = 0;
            self.shelf_y += self.shelf_h;
            self.shelf_h = 0;
        }
        self.charts += 1;
        let at = (self.shelf_x + 1, self.shelf_y + 1);
        self.shelf_x += w;
        self.shelf_h = self.shelf_h.max(h);
        at
    }

    /// A chart over the face `origin + u * s + v * t`. Its border lies just past the face's edges,
    /// so faces that continue one another have the same light there.
    fn chart(&mut self, origin: Vec3, u: Vec3, v: Vec3, normal: Vec3, res: f32) -> Chart {
        let texels = |length: f32| ((length * res).round() as u32).clamp(1, ATLAS_W - 2);
        let (w, h) = (texels(u.length()), texels(v.length()));
        // A long side lies along the light map's width.
        let turned = h > w;
        let (cw, ch) = if turned { (h, w) } else { (w, h) };
        let (x, y) = self.place(cw, ch);
        for j in 0..ch + 2 {
            for i in 0..cw + 2 {
                let index = (y + j - 1) * ATLAS_W + x + i - 1;
                let a = (i as f32 - 0.5) / cw as f32;
                let c = (j as f32 - 0.5) / ch as f32;
                let (s, t) = if turned { (c, a) } else { (a, c) };
                self.job.texels.push(Texel {
                    pos: origin + u * s + v * t,
                    normal,
                    index,
                    chart: self.charts,
                });
            }
        }
        Chart {
            x: x as f32,
            y: y as f32,
            w: cw as f32,
            h: ch as f32,
            turned,
        }
    }

    /// One texel measured from all around `at`, for a whole object.
    fn probe(&mut self, at: Vec3) -> Chart {
        let (x, y) = self.place(1, 1);
        self.job.texels.push(Texel {
            pos: at,
            normal: Vec3::ZERO,
            index: y * ATLAS_W + x,
            chart: self.charts,
        });
        for j in 0..3 {
            for i in 0..3 {
                if (i, j) != (1, 1) {
                    let index = (y + j - 1) * ATLAS_W + x + i - 1;
                    self.job.border.push((index, self.charts));
                }
            }
        }
        Chart {
            x: x as f32,
            y: y as f32,
            w: 1.0,
            h: 1.0,
            turned: false,
        }
    }

    /// The shared chart of things that only shine.
    fn dark(&mut self) -> Chart {
        if let Some(chart) = self.dark {
            return chart;
        }
        let (x, y) = self.place(1, 1);
        let chart = Chart {
            x: x as f32,
            y: y as f32,
            w: 1.0,
            h: 1.0,
            turned: false,
        };
        self.dark = Some(chart);
        chart
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two visible faces in one plane take turns winning the depth test, and flicker.
    #[test]
    fn no_two_faces_share_a_plane() {
        let layout = Layout::parse(include_str!("layout.txt")).expect("the layout reads");
        let mut shared = Vec::new();
        for (i, a) in layout.blocks.iter().enumerate() {
            for b in &layout.blocks[..i] {
                for face in 0..6 {
                    if (a.opt.hide | b.opt.hide) & (1 << face) != 0 {
                        continue;
                    }
                    let axis = face / 2;
                    let plane = |block: &Block| {
                        if face % 2 == 0 {
                            block.min[axis]
                        } else {
                            block.max[axis]
                        }
                    };
                    let mut room = (a.max.min(b.max) - a.min.max(b.min)).to_array();
                    room[axis] = 1.0;
                    if (plane(a) - plane(b)).abs() < 0.002 && room.iter().all(|r| *r > 0.002) {
                        let name = |block: &Block| layout.textures[block.tex[1]].name.clone();
                        shared.push(format!(
                            "{} {} {:?} and {} {:?}",
                            ["x", "X", "y", "Y", "z", "Z"][face],
                            name(a),
                            (a.min.to_array(), a.max.to_array()),
                            name(b),
                            (b.min.to_array(), b.max.to_array()),
                        ));
                    }
                }
            }
        }
        assert!(shared.is_empty(), "{}", shared.join("\n"));
    }
}
