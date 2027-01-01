//! The Sky Train scene's content files and how they are read: the block models and the cloud
//! sprites (PNG), the baked light of the cabin (PNG) and the text that describes the rest.
//!
//! `mc-rs/tools/title-scenes/sky_train_*.py` make the pictures. All of them are our own work; the
//! block textures are not here, they come from the player's own jar.

use std::borrow::Cow;

/// The files of the scene. [`Files::built_in`] is what ships; a render harness may read edited
/// ones from a folder ([`Files::from_dir`]).
#[derive(Debug, Clone)]
pub struct Files {
    /// The shader (`sky_train.wgsl`).
    pub shader: Cow<'static, str>,
    /// Blocks, cabin boxes, lines and bands (`sky_train/scene.txt`).
    pub scene: Cow<'static, str>,
    /// The places of the sprites in the cloud picture (`sky_train/clouds.txt`).
    pub cloud_rects: Cow<'static, str>,
    /// The block models as a byte stream in a grey PNG (`sky_train/models.png`).
    pub models: Cow<'static, [u8]>,
    /// The cloud sprites: sun light, sky light and coverage in red, green and alpha.
    pub clouds: Cow<'static, [u8]>,
    /// The cabin's baked light (`sky_train/cabin.png`).
    pub cabin: Cow<'static, [u8]>,
}

impl Files {
    /// The files compiled into the client.
    #[must_use]
    pub fn built_in() -> Files {
        Files {
            shader: Cow::Borrowed(include_str!("../sky_train.wgsl")),
            scene: Cow::Borrowed(include_str!("scene.txt")),
            cloud_rects: Cow::Borrowed(include_str!("clouds.txt")),
            models: Cow::Borrowed(include_bytes!("models.png")),
            clouds: Cow::Borrowed(include_bytes!("clouds.png")),
            cabin: Cow::Borrowed(include_bytes!("cabin.png")),
        }
    }

    /// The built-in files, each replaced by the one of the same name in `dir` if it is there.
    #[must_use]
    pub fn from_dir(dir: &std::path::Path) -> Files {
        let built_in = Files::built_in();
        let text = |name: &str, fallback| {
            std::fs::read_to_string(dir.join(name)).map_or(fallback, Cow::Owned)
        };
        let bytes =
            |name: &str, fallback| std::fs::read(dir.join(name)).map_or(fallback, Cow::Owned);
        Files {
            shader: text("sky_train.wgsl", built_in.shader),
            scene: text("scene.txt", built_in.scene),
            cloud_rects: text("clouds.txt", built_in.cloud_rects),
            models: bytes("models.png", built_in.models),
            clouds: bytes("clouds.png", built_in.clouds),
            cabin: bytes("cabin.png", built_in.cabin),
        }
    }
}

/// How a block is meshed and shaded. The numbers are the shader's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A plain cube.
    Solid = 0,
    /// A cube of leaves: its holes are filled with the shade behind them.
    Leaves = 1,
    /// An opaque glass wall that mirrors the sky.
    Mirror = 2,
    /// See-through glass.
    Glass = 3,
    /// A lamp.
    Lamp = 4,
    /// Falling water.
    Fall = 5,
    /// Still water on a deck or a hill.
    Pool = 6,
    /// Two crossed sheets: grass and flowers.
    Cross = 7,
    /// A rail on the ground.
    Rail = 8,
}

/// One block type of the models.
#[derive(Debug, Clone)]
pub struct Block {
    /// How it is drawn.
    pub kind: Kind,
    /// Texture layers: top, sides, bottom.
    pub layers: [u8; 3],
}

/// One texture layer: a vanilla texture and the colour it is multiplied with.
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    /// The texture's name in `textures/blocks/`.
    pub name: String,
    /// The colour that multiplies it (sRGB).
    pub tint: [u8; 3],
    /// Fill its holes (leaves).
    pub filled: bool,
}

/// A box of the cabin, in sixteenths of a block.
#[derive(Debug, Clone)]
pub struct CabinBox {
    /// The lower corner.
    pub min: [f32; 3],
    /// The upper corner.
    pub max: [f32; 3],
    /// Texture layers: top, sides, bottom.
    pub layers: [u8; 3],
    /// Faces left out: a bit for each of -x, +x, -y, +y, -z, +z.
    pub hidden: u8,
    /// 0 = plain, 1 = lamp, 2 = polished, 3 = soft (cloth), 4 = cut out.
    pub finish: u8,
    /// Which moving part it hangs on (0 = fixed).
    pub bone: u8,
    /// Only shades the baked light, is not drawn.
    pub shade_only: bool,
}

/// A box of a mob in the cabin, with the mob texture's own layout.
#[derive(Debug, Clone)]
pub struct MobBox {
    /// Which mob texture (0..4).
    pub slot: u8,
    /// Where the box starts in the texture.
    pub uv: [f32; 2],
    /// Its size in texels.
    pub size: [f32; 3],
    /// Its lower corner before the turn, relative to the pivot (sixteenths).
    pub offset: [f32; 3],
    /// The pivot (sixteenths of a block, in the cabin).
    pub pivot: [f32; 3],
    /// Turns about x, y, z in degrees.
    pub turn: [f32; 3],
    /// Which moving part it hangs on (0 = fixed).
    pub bone: u8,
    /// Where the whole mob stands (sixteenths), which way it looks (degrees) and its size.
    pub stand: [f32; 5],
}

/// An upright sheet in the cabin (a plant in its pot), in sixteenths of a block.
#[derive(Debug, Clone)]
pub struct Sheet {
    /// One lower corner.
    pub from: [f32; 3],
    /// The opposite upper corner.
    pub to: [f32; 3],
    /// The texture layer.
    pub layer: u8,
}

/// A row of places along the railway where models may stand.
#[derive(Debug, Clone)]
pub struct Band {
    /// Nearest and farthest distance from the train.
    pub z: [f32; 2],
    /// Distance between the places.
    pub step: f32,
    /// How far a place may move, as a part of the step.
    pub jitter: f32,
    /// How many places are taken, `0..=1`.
    pub chance: f32,
    /// Height of the foot: lowest and highest.
    pub y: [f32; 2],
    /// How fast the row moves along the railway by itself (blocks a second): boats, birds.
    pub drift: f32,
    /// How often a second a place changes to the next of the row's models (wings that beat).
    pub beat: f32,
    /// Models and their weights.
    pub picks: Vec<(usize, f32)>,
}

/// A row of clouds.
#[derive(Debug, Clone)]
pub struct CloudBand {
    /// Nearest and farthest distance from the train.
    pub z: [f32; 2],
    /// Distance between the places.
    pub step: f32,
    /// How far a place may move, as a part of the step.
    pub jitter: f32,
    /// How many places are taken, `0..=1`.
    pub chance: f32,
    /// Height of the sprite's foot: lowest and highest.
    pub y: [f32; 2],
    /// Blocks per cloud unit: smallest and largest.
    pub size: [f32; 2],
    /// Opacity.
    pub opacity: f32,
    /// How fast the wind moves the row (blocks a second).
    pub wind: f32,
    /// Drawn only while the train is inside a cloud.
    pub inside: bool,
    /// The sprites it uses.
    pub picks: Vec<usize>,
}

/// Another railway line: a white deck on pillars, with trains.
#[derive(Debug, Clone)]
pub struct Line {
    /// The deck's height.
    pub y: f32,
    /// Its nearest distance.
    pub z: f32,
    /// How far it swings away.
    pub swing: f32,
    /// The length of one swing.
    pub period: f32,
    /// The model of a deck piece and its length.
    pub deck: (usize, f32),
    /// How many models in a row, from that one on, take turns as the deck.
    pub decks: usize,
    /// The pillar and the distance between pillars.
    pub pier: (usize, f32),
    /// The mast and the distance between masts (0 = none).
    pub mast: (usize, f32),
    /// Distance between trains (0 = none).
    pub gap: f32,
    /// The trains' speed.
    pub speed: f32,
    /// Front, middle and back car, and the distance between cars.
    pub cars: ([usize; 3], f32),
    /// How many middle cars.
    pub middle: u32,
}

/// A sprite in the cloud picture.
#[derive(Debug, Clone, Copy)]
pub struct CloudRect {
    /// Left, top, width, height in pixels.
    pub px: [f32; 4],
    /// Width and height in cloud units.
    pub units: [f32; 2],
}

/// A block model.
#[derive(Debug, Clone)]
pub struct Model {
    /// Its name (the text refers to it).
    pub name: String,
    /// Blocks per cell; below zero: cells per block.
    pub scale: i8,
    /// Cells along x, y, z.
    pub size: [usize; 3],
    /// The cell on the spot where the model is placed.
    pub origin: [i16; 3],
    /// Block ids: x fastest, then z, then y.
    pub cells: Vec<u8>,
}

impl Model {
    /// The block at a cell (air outside).
    #[must_use]
    pub fn at(&self, x: i32, y: i32, z: i32) -> u8 {
        let [sx, sy, sz] = self.size;
        if x < 0 || y < 0 || z < 0 || x as usize >= sx || y as usize >= sy || z as usize >= sz {
            return 0;
        }
        self.cells[(y as usize * sz + z as usize) * sx + x as usize]
    }
}

/// Everything the text describes.
#[derive(Debug, Clone, Default)]
pub struct Description {
    /// The blocks by id (0 = air).
    pub blocks: Vec<Block>,
    /// The texture layers.
    pub layers: Vec<Layer>,
    /// The cabin.
    pub boxes: Vec<CabinBox>,
    /// The mobs in the cabin.
    pub mobs: Vec<MobBox>,
    /// Upright sheets in the cabin.
    pub sheets: Vec<Sheet>,
    /// The landscape.
    pub bands: Vec<Band>,
    /// The clouds.
    pub clouds: Vec<CloudBand>,
    /// The other railway lines.
    pub lines: Vec<Line>,
    /// Parts that turn on a model: the model, the part, where it sits, turns per second in
    /// radians.
    pub attached: Vec<(usize, usize, [f32; 3], f32)>,
    /// Named numbers.
    pub values: Vec<(String, Vec<f32>)>,
    /// Where the mob of the following `mob` lines stands.
    stand: [f32; 5],
    /// What could not be understood (empty in the shipped files; a test checks it).
    pub problems: Vec<String>,
}

impl Description {
    /// A named list of numbers, or `default`.
    #[must_use]
    pub fn value<const N: usize>(&self, name: &str, default: [f32; N]) -> [f32; N] {
        let Some((_, list)) = self.values.iter().find(|(key, _)| key == name) else {
            return default;
        };
        let mut out = default;
        for (slot, v) in out.iter_mut().zip(list) {
            *slot = *v;
        }
        out
    }

    fn layer(&mut self, spec: &str, filled: bool) -> u8 {
        let (name, tint) = spec.split_once('*').unwrap_or((spec, "ffffff"));
        let tint = u32::from_str_radix(tint, 16).unwrap_or(0x00ff_ffff);
        let layer = Layer {
            name: name.to_owned(),
            tint: [(tint >> 16) as u8, (tint >> 8) as u8, tint as u8],
            filled,
        };
        let at = self.layers.iter().position(|l| *l == layer);
        at.unwrap_or_else(|| {
            self.layers.push(layer);
            self.layers.len() - 1
        }) as u8
    }

    fn layers3(&mut self, spec: &str, filled: bool) -> [u8; 3] {
        let parts: Vec<&str> = spec.split('/').collect();
        let top = self.layer(parts[0], filled);
        let side = parts.get(1).map_or(top, |s| self.layer(s, filled));
        let bottom = parts.get(2).map_or(top, |s| self.layer(s, filled));
        [top, side, bottom]
    }

    /// Read the text. `models` and `sprites` are the names it may refer to.
    #[must_use]
    pub fn parse(text: &str, models: &[Model], sprites: &[String]) -> Description {
        let mut out = Description {
            blocks: vec![Block {
                kind: Kind::Solid,
                layers: [0; 3],
            }],
            ..Description::default()
        };
        for (number, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let words: Vec<&str> = line.split_whitespace().collect();
            if out.read_line(&words, models, sprites).is_none() {
                out.problems.push(format!("line {}: {line}", number + 1));
            }
        }
        out
    }

    fn read_line(&mut self, words: &[&str], models: &[Model], sprites: &[String]) -> Option<()> {
        let num = |i: usize| words.get(i)?.parse::<f32>().ok();
        let nums = |from: usize| -> Option<[f32; 3]> {
            Some([num(from)?, num(from + 1)?, num(from + 2)?])
        };
        let option = |key: &str| {
            words
                .iter()
                .find_map(|w| w.split_once('=').filter(|(k, _)| *k == key))
                .map(|(_, v)| v)
        };
        let number = |key: &str| option(key).and_then(|v| v.parse::<f32>().ok());
        let range = |key: &str| -> Option<[f32; 2]> {
            let (a, b) = option(key)?.split_once("..")?;
            Some([a.parse().ok()?, b.parse().ok()?])
        };
        let model = |name: &str| models.iter().position(|m| m.name == name);
        let spaced = |key: &str| -> Option<(usize, f32)> {
            let (name, step) = option(key)?.split_once(':')?;
            Some((model(name)?, step.parse().ok()?))
        };
        match *words.first()? {
            "block" => {
                let kind = match *words.get(2)? {
                    "solid" => Kind::Solid,
                    "leaves" => Kind::Leaves,
                    "mirror" => Kind::Mirror,
                    "glass" => Kind::Glass,
                    "lamp" => Kind::Lamp,
                    "fall" => Kind::Fall,
                    "pool" => Kind::Pool,
                    "cross" => Kind::Cross,
                    "rail" => Kind::Rail,
                    _ => return None,
                };
                let layers = self.layers3(words.get(3)?, kind == Kind::Leaves);
                self.blocks.push(Block { kind, layers });
            }
            "box" => {
                let (min, max) = (nums(1)?, nums(4)?);
                let layers = self.layers3(words.get(7)?, false);
                let mut hidden = 0;
                for c in option("hide").unwrap_or("").chars() {
                    hidden |= 1 << "wedunsWEDUNS".find(c)?.rem_euclid(6);
                }
                let finish = match option("finish").unwrap_or("plain") {
                    "plain" => 0,
                    "lamp" => 1,
                    "polished" => 2,
                    "cloth" => 3,
                    "cut" => 4,
                    _ => return None,
                };
                self.boxes.push(CabinBox {
                    min,
                    max,
                    layers,
                    hidden,
                    finish,
                    bone: number("bone").unwrap_or(0.0) as u8,
                    shade_only: false,
                });
            }
            "shade" => self.boxes.push(CabinBox {
                min: nums(1)?,
                max: nums(4)?,
                layers: [0; 3],
                hidden: 0x3f,
                finish: 0,
                bone: 0,
                shade_only: true,
            }),
            "mob" => self.mobs.push(MobBox {
                slot: num(1)? as u8,
                uv: [num(2)?, num(3)?],
                size: nums(4)?,
                offset: nums(7)?,
                pivot: nums(10)?,
                turn: nums(13)?,
                bone: number("bone").unwrap_or(0.0) as u8,
                stand: self.stand,
            }),
            "stand" => self.stand = [num(1)?, num(2)?, num(3)?, num(4)?, num(5)?],
            "sheet" => {
                let layer = self.layer(words.get(7)?, false);
                self.sheets.push(Sheet {
                    from: nums(1)?,
                    to: nums(4)?,
                    layer,
                });
            }
            "band" => {
                let mut picks = Vec::new();
                for word in words.iter().skip(1).filter(|w| w.contains(':')) {
                    let (name, weight) = word.split_once(':')?;
                    picks.push((model(name)?, weight.parse().ok()?));
                }
                self.bands.push(Band {
                    z: range("z")?,
                    step: number("step")?,
                    jitter: number("jitter")?,
                    chance: number("chance")?,
                    y: range("y")?,
                    drift: number("drift").unwrap_or(0.0),
                    beat: number("beat").unwrap_or(0.0),
                    picks,
                });
            }
            "clouds" => {
                let picks = option("sprites")?
                    .split(',')
                    .map(|name| sprites.iter().position(|s| s == name))
                    .collect::<Option<Vec<usize>>>()?;
                self.clouds.push(CloudBand {
                    z: range("z")?,
                    step: number("step")?,
                    jitter: number("jitter")?,
                    chance: number("chance")?,
                    y: range("y")?,
                    size: range("size")?,
                    opacity: number("opacity")?,
                    wind: number("wind").unwrap_or(0.0),
                    inside: number("inside").unwrap_or(0.0) > 0.5,
                    picks,
                });
            }
            "line" => {
                let names: Vec<usize> = option("cars")?
                    .split(',')
                    .map(model)
                    .collect::<Option<Vec<usize>>>()?;
                self.lines.push(Line {
                    y: number("y")?,
                    z: number("z")?,
                    swing: number("swing")?,
                    period: number("period")?,
                    deck: spaced("deck")?,
                    decks: number("decks").map_or(1, |n| n as usize).max(1),
                    pier: spaced("pier")?,
                    mast: spaced("mast").unwrap_or((0, 0.0)),
                    gap: number("gap")?,
                    speed: number("speed")?,
                    cars: (<[usize; 3]>::try_from(names).ok()?, number("car")?),
                    middle: number("middle")? as u32,
                });
            }
            "attach" => {
                let (whole, part) = (model(words.get(1)?)?, model(words.get(2)?)?);
                self.attached.push((whole, part, nums(3)?, num(6)?));
            }
            "set" => {
                let list = words[2..]
                    .iter()
                    .map(|w| w.parse::<f32>().ok())
                    .collect::<Option<Vec<f32>>>()?;
                self.values.push(((*words.get(1)?).to_owned(), list));
            }
            _ => return None,
        }
        Some(())
    }
}

/// A PNG's pixels as RGBA8 with its size, or `None` if it cannot be read.
#[must_use]
pub fn decode(png: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let image = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?;
    let image = image.to_rgba8();
    let (w, h) = image.dimensions();
    Some((image.into_raw(), w, h))
}

/// The block models in `png` (the format is described in `sky_train_models.py`). Stops at the
/// first thing that does not fit.
#[must_use]
pub fn read_models(png: &[u8]) -> Vec<Model> {
    let Ok(image) = image::load_from_memory_with_format(png, image::ImageFormat::Png) else {
        return Vec::new();
    };
    let bytes = image.to_luma8().into_raw();
    let mut models = Vec::new();
    let mut rest = bytes.strip_prefix(b"SKYM").unwrap_or(&[]);
    while let Some((model, tail)) = read_model(rest) {
        models.push(model);
        rest = tail;
    }
    models
}

fn read_model(bytes: &[u8]) -> Option<(Model, &[u8])> {
    let (&length, rest) = bytes.split_first()?;
    if length == 0 {
        return None;
    }
    let (name, rest) = rest.split_at_checked(usize::from(length))?;
    let (head, rest) = rest.split_at_checked(10)?;
    let size = [head[1], head[2], head[3]].map(usize::from);
    let origin = [4, 6, 8].map(|i| i16::from_le_bytes([head[i], head[i + 1]]));
    let (cells, rest) = rest.split_at_checked(size.iter().product())?;
    let model = Model {
        name: String::from_utf8_lossy(name).into_owned(),
        scale: head[0] as i8,
        size,
        origin,
        cells: cells.to_vec(),
    };
    Some((model, rest))
}

/// The cloud sprites' names and places: lines of `name x y width height units_x units_y`.
#[must_use]
pub fn read_cloud_rects(text: &str) -> (Vec<String>, Vec<CloudRect>) {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let name = words.next()?;
            let v: Vec<f32> = words.map_while(|w| w.parse().ok()).collect();
            let &[x, y, w, h, ux, uy] = v.as_slice() else {
                return None;
            };
            let rect = CloudRect {
                px: [x, y, w, h],
                units: [ux, uy],
            };
            Some((name.to_owned(), rect))
        })
        .unzip()
}
