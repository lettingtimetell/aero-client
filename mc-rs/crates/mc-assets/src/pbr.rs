//! Material maps for the Ray Traced shader pack: a block texture's `<name>_n.png` (normal map)
//! and `<name>_s.png` (specular map), stitched into two atlases laid out like the colour atlas,
//! so one UV reads all three.
//!
//! # The files (LabPBR 1.3)
//!
//! * `_n`: R, G = the surface normal's x and y in tangent space, 128 = 0, the DirectX way: red
//!   goes from 0 (left) to 255 (right), green from 0 (up, toward the top of the texture) to 255
//!   (down); z is rebuilt. B = ambient occlusion (255 = open). A = height, not used.
//! * `_s`: R = perceptual smoothness. G = reflectance: up to 229 the reflectance itself (F0 x
//!   255), from 230 on a metal (230 to 237 name one, 255 is any other). B = porosity and A =
//!   emission, not used.
//!
//! An animation strip gives its first frame: the format does not say how maps animate.
//!
//! # The atlases ([`MaterialAtlases`])
//!
//! `surface` holds what may be blended (the normal, the occlusion, the smoothness), `reflectance`
//! the reflectance code, which may not: its mip levels take the metal that covers a texel, if one
//! covers half of it, or the mean of the rest ([`Reflectance`]), and the shader reads it from one
//! level at a time.
//!
//! They are as large as the colour atlas, up to [`MAX_SIDE`]: for a larger one they leave out its
//! first mip levels. The same UV still reads the same place.
//!
//! # When
//!
//! Only while the Ray Traced pack runs, on a thread of its own ([`load`]), once per pack load. The
//! maps' files are bounded by [`MAX_FILE_BYTES`], and what decodes at once by [`DECODE_BUDGET`]:
//! a resource pack is someone else's work, a server's too. A stop flag ends the work between two
//! maps.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};

use crate::{PackSource, ResourceLocation, ResourceManager};

/// The longer side of the material atlases, at most.
///
/// Every graphics card that ray traces allows textures of 16384 texels a side, and a pack of very
/// large textures makes the block atlas that big (16384 x 8192 for one with 1024 texel blocks).
/// Two maps of that size took another 1.3 GiB of video memory. Half that side leaves such a pack
/// a quarter of its maps' texels, in 213 MiB; a card that allows 32768 gets no more. A block atlas
/// of up to 8192 x 8192 keeps every texel.
pub const MAX_SIDE: u32 = 8192;

/// The most bytes of map files read for one build, over all sprites and packs: 1 GiB. A pack of
/// 1024 texel blocks has about 150 MiB of them, but a small one can hold many files that inflate
/// to 64 MiB each.
pub const MAX_FILE_BYTES: u64 = 1 << 30;

/// The memory the maps being decoded may hold at once, over all of [`MaterialSources::build`]'s
/// threads: 512 MiB, the image crate's own cap for one image. A map's share is read from its PNG
/// header before anything is decoded ([`decode_cost`]); a map waits until its share fits, and one
/// whose share alone is larger is skipped (it would be resized to its sprite anyway). A PNG of a
/// few hundred kilobytes can declare an image of gigabytes, and the build decodes on several
/// cores.
const DECODE_BUDGET: u64 = 512 << 20;

/// [`MaterialAtlases::surface`] where there is no map: straight out, open, no smoothness.
pub const FLAT: [u8; 4] = [128, 128, 255, 0];
/// [`MaterialAtlases::reflectance`] all over a sprite without a specular map: a code the format
/// gives no metal.
pub const NO_MAP: u8 = 254;
/// Reflectance codes from here on are metals.
const FIRST_METAL: u8 = 230;
/// The last code that names a metal.
const LAST_NAMED_METAL: u8 = 237;
/// A metal without a name: its reflectance is its colour.
const ANY_METAL: u8 = 255;

/// One atlas sprite's rectangle, at level 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpriteRect {
    /// The colour texture (`textures/blocks/stone`, no `.png`).
    pub location: ResourceLocation,
    /// Left edge in texels.
    pub x: u32,
    /// Top edge in texels.
    pub y: u32,
    /// Width in texels (one animation frame).
    pub width: u32,
    /// Height in texels (one animation frame).
    pub height: u32,
}

/// A colour atlas's layout: its size, extra mip levels and sprites.
#[derive(Debug, Clone)]
pub struct AtlasLayout {
    /// Width in texels.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
    /// Mip levels after level 0.
    pub mip_levels: u32,
    /// Every sprite.
    pub sprites: Vec<SpriteRect>,
}

/// Why there are no material maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoMaps {
    /// No pack has one.
    None,
    /// The packs' maps are larger than [`MAX_FILE_BYTES`] in all.
    TooLarge,
    /// The stop flag was set.
    Stopped,
}

/// One sprite's material map files, as read from the packs.
#[derive(Debug, Clone)]
struct SpriteSources {
    rect: SpriteRect,
    normal: Option<Vec<u8>>,
    specular: Option<Vec<u8>>,
}

/// The material maps the pack stack holds for one atlas layout, read but not decoded.
#[derive(Debug, Clone)]
pub struct MaterialSources {
    width: u32,
    height: u32,
    mip_levels: u32,
    /// The sprites with a map.
    sprites: Vec<SpriteSources>,
}

/// The stitched maps, every level (level 0 first), tightly packed.
#[derive(Debug, Clone)]
pub struct MaterialAtlases {
    /// The size of the colour atlas these line up with.
    pub atlas: (u32, u32),
    /// How many of its first mip levels these leave out ([`MAX_SIDE`]).
    pub skipped_levels: u32,
    /// Width in texels.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
    /// Four bytes a texel: the normal's x and y, the occlusion and the smoothness.
    pub surface: Vec<Vec<u8>>,
    /// One byte a texel: the reflectance code, [`NO_MAP`] all over a sprite without a specular map.
    pub reflectance: Vec<Vec<u8>>,
    /// How many sprites had a normal map and how many a specular map.
    pub maps: (usize, usize),
}

/// Reads and builds the material maps of the packs at `packs` (bottom first,
/// [`ResourceManager::sources`]), which it opens again and closes before it decodes: the whole
/// work, for a thread that is not the game's.
///
/// # Errors
///
/// [`NoMaps`]: there are none, too many bytes of them, or `stop` was set.
pub fn load(
    packs: &[PackSource],
    layout: &AtlasLayout,
    stop: &AtomicBool,
) -> Result<MaterialAtlases, NoMaps> {
    let sources = {
        let mut rm = ResourceManager::new();
        for source in packs {
            match source.open() {
                Ok(pack) => rm.push_pack(pack),
                Err(error) => {
                    tracing::warn!(%error, "a resource pack did not open again for its material maps");
                }
            }
        }
        MaterialSources::collect(&rm, layout, stop)?
    };
    sources.build(stop)
}

impl MaterialSources {
    /// Reads every sprite's `_n.png` and `_s.png` from `rm`.
    ///
    /// # Errors
    ///
    /// [`NoMaps`]: `rm` has none, they are larger than [`MAX_FILE_BYTES`] in all, or `stop` was
    /// set.
    pub fn collect(
        rm: &ResourceManager,
        layout: &AtlasLayout,
        stop: &AtomicBool,
    ) -> Result<MaterialSources, NoMaps> {
        Self::collect_within(rm, layout, stop, MAX_FILE_BYTES)
    }

    /// [`Self::collect`] with another limit.
    fn collect_within(
        rm: &ResourceManager,
        layout: &AtlasLayout,
        stop: &AtomicBool,
        limit: u64,
    ) -> Result<MaterialSources, NoMaps> {
        let mut total = 0u64;
        let mut read = |location: &ResourceLocation, suffix: &str| {
            if stop.load(Ordering::Relaxed) {
                return Err(NoMaps::Stopped);
            }
            let file = location.with_suffix(suffix);
            if !rm.contains(&file) {
                return Ok(None);
            }
            let Ok(resource) = rm.resource(&file) else {
                return Ok(None);
            };
            total += resource.data.len() as u64;
            if total > limit {
                return Err(NoMaps::TooLarge);
            }
            Ok(Some(resource.data))
        };
        let mut sprites = Vec::new();
        for rect in &layout.sprites {
            let normal = read(&rect.location, "_n.png")?;
            let specular = read(&rect.location, "_s.png")?;
            if normal.is_some() || specular.is_some() {
                sprites.push(SpriteSources {
                    rect: rect.clone(),
                    normal,
                    specular,
                });
            }
        }
        if sprites.is_empty() {
            return Err(NoMaps::None);
        }
        Ok(MaterialSources {
            width: layout.width,
            height: layout.height,
            mip_levels: layout.mip_levels,
            sprites,
        })
    }

    /// How many sprites have a normal map and how many a specular map.
    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        (
            self.sprites.iter().filter(|s| s.normal.is_some()).count(),
            self.sprites.iter().filter(|s| s.specular.is_some()).count(),
        )
    }

    /// Decodes and stitches the maps on half of the processor's threads, holding at most
    /// [`DECODE_BUDGET`] of decoded maps at once. Slow for a large pack (up to seconds): run it
    /// off the frame thread.
    ///
    /// # Errors
    ///
    /// [`NoMaps::Stopped`]: `stop` was set before the last map was in.
    pub fn build(self, stop: &AtomicBool) -> Result<MaterialAtlases, NoMaps> {
        self.build_within(stop, MAX_SIDE)
    }

    /// [`Self::build`] with another [`MAX_SIDE`].
    fn build_within(self, stop: &AtomicBool, max_side: u32) -> Result<MaterialAtlases, NoMaps> {
        let atlas = (self.width, self.height);
        let skipped = skipped_levels(atlas, max_side);
        let levels = (self.mip_levels + 1).saturating_sub(skipped).max(1);
        let maps = self.counts();
        let size = |level: u32| {
            let level = skipped + level;
            ((atlas.0 >> level).max(1), (atlas.1 >> level).max(1))
        };
        let texels = |level: u32| size(level).0 as usize * size(level).1 as usize;
        let stitched = Mutex::new(MaterialAtlases {
            atlas,
            skipped_levels: skipped,
            width: size(0).0,
            height: size(0).1,
            surface: (0..levels).map(|l| FLAT.repeat(texels(l))).collect(),
            reflectance: (0..levels).map(|l| vec![NO_MAP; texels(l)]).collect(),
            maps,
        });
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get() / 2)
            .clamp(1, self.sprites.len().clamp(1, 8));
        let work = Mutex::new(self.sprites.into_iter());
        let budget = Budget::default();
        let next = || {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            work.lock().unwrap_or_else(PoisonError::into_inner).next()
        };
        std::thread::scope(|scope| {
            for _ in 0..threads {
                // A panic here fails the build, in whoever called it.
                scope.spawn(|| {
                    mc_core::panic_scope::contain_for_join(|| {
                        while let Some(sprite) = next() {
                            let rect = &sprite.rect;
                            let Some(mut maps) = SpriteMaps::decode(&sprite, &budget) else {
                                continue;
                            };
                            for level in 0..skipped + levels {
                                if level > 0 {
                                    maps = maps.half();
                                }
                                if let Some(l) = level.checked_sub(skipped) {
                                    let codes = maps.codes();
                                    let at = (rect.x >> level, rect.y >> level);
                                    let mut stitched =
                                        stitched.lock().unwrap_or_else(PoisonError::into_inner);
                                    let surface = &mut stitched.surface[l as usize];
                                    blit::<4>(surface, size(l), &maps.surface, maps.size, at);
                                    let reflectance = &mut stitched.reflectance[l as usize];
                                    blit::<1>(reflectance, size(l), &codes, maps.size, at);
                                }
                            }
                        }
                    });
                });
            }
        });
        if stop.load(Ordering::Relaxed) {
            return Err(NoMaps::Stopped);
        }
        Ok(stitched
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner))
    }
}

/// How many first mip levels of a colour atlas of this size the maps leave out, so that their
/// longer side is at most `max_side`.
fn skipped_levels((width, height): (u32, u32), max_side: u32) -> u32 {
    let mut skipped = 0;
    while width.max(height) >> skipped > max_side {
        skipped += 1;
    }
    skipped
}

/// One sprite's maps at one mip level.
struct SpriteMaps {
    size: (u32, u32),
    /// As [`MaterialAtlases::surface`].
    surface: Vec<u8>,
    /// `None`: the sprite has no specular map.
    reflectance: Option<Vec<Reflectance>>,
}

impl SpriteMaps {
    /// The sprite's maps at its own size. `None` when none of its files gives a map.
    fn decode(sprite: &SpriteSources, budget: &Budget) -> Option<SpriteMaps> {
        let rect = &sprite.rect;
        let map = |bytes: &Option<Vec<u8>>, codes: bool| {
            let bytes = bytes.as_ref()?;
            let pixels = match decode_cost(bytes, rect.width, rect.height) {
                Some(cost) if cost > DECODE_BUDGET => {
                    tracing::warn!(
                        location = %rect.location,
                        mib = cost >> 20,
                        "a material map is too large to decode; the sprite goes without it"
                    );
                    return None;
                }
                Some(cost) => {
                    let _share = budget.take(cost);
                    decode_to(bytes, rect.width, rect.height, codes)
                }
                None => None,
            };
            if pixels.is_none() {
                tracing::warn!(
                    location = %rect.location,
                    "a material map did not decode; the sprite goes without it"
                );
            }
            pixels
        };
        let (normal, specular) = (map(&sprite.normal, false), map(&sprite.specular, true));
        if normal.is_none() && specular.is_none() {
            return None;
        }
        let texels = rect.width as usize * rect.height as usize;
        let mut surface = normal.unwrap_or_else(|| FLAT.repeat(texels));
        for (i, texel) in surface.chunks_exact_mut(4).enumerate() {
            // The normal map's height goes, the smoothness takes its place.
            texel[3] = specular.as_ref().map_or(0, |s| s[i * 4]);
        }
        Some(SpriteMaps {
            size: (rect.width, rect.height),
            surface,
            reflectance: specular.map(|s| {
                s.chunks_exact(4)
                    .map(|texel| Reflectance::of(texel[1]))
                    .collect()
            }),
        })
    }

    /// The next mip level: every texel from the four it covers, within the sprite (no bleed).
    fn half(&self) -> SpriteMaps {
        let (w, h) = self.size;
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let texels = nw as usize * nh as usize;
        let mut surface = Vec::with_capacity(texels * 4);
        let mut reflectance = self
            .reflectance
            .as_ref()
            .map(|_| Vec::with_capacity(texels));
        for y in 0..nh {
            for x in 0..nw {
                let at = |dx: u32, dy: u32| {
                    let (x, y) = ((x * 2 + dx).min(w - 1), (y * 2 + dy).min(h - 1));
                    y as usize * w as usize + x as usize
                };
                let four = [at(0, 0), at(1, 0), at(0, 1), at(1, 1)];
                for c in 0..4 {
                    let sum: u32 = four
                        .iter()
                        .map(|i| u32::from(self.surface[i * 4 + c]))
                        .sum();
                    surface.push(((sum + 2) / 4) as u8);
                }
                if let (Some(out), Some(from)) = (&mut reflectance, &self.reflectance) {
                    out.push(Reflectance::over(four.map(|i| from[i])));
                }
            }
        }
        SpriteMaps {
            size: (nw, nh),
            surface,
            reflectance,
        }
    }

    /// As [`MaterialAtlases::reflectance`].
    fn codes(&self) -> Vec<u8> {
        match &self.reflectance {
            Some(texels) => texels.iter().map(|r| r.code()).collect(),
            None => vec![NO_MAP; self.surface.len() / 4],
        }
    }
}

/// What a texel reflects, kept through the mip levels. The mean of a metal's code and stone's
/// reflectance is neither (it would be the reflectance of a mirror-like glass), so a texel that
/// covers both keeps them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Reflectance {
    /// How much of the texel is metal, of 255.
    metal: u8,
    /// The metal that covers most of it.
    which: u8,
    /// The mean reflectance of what is no metal.
    other: u8,
}

impl Reflectance {
    /// From a specular map's green channel. A metal the format gives no name counts as any other
    /// metal.
    fn of(code: u8) -> Reflectance {
        let (metal, which, other) = match code {
            FIRST_METAL..=LAST_NAMED_METAL => (255, code, 0),
            _ if code > LAST_NAMED_METAL => (255, ANY_METAL, 0),
            _ => (0, ANY_METAL, code),
        };
        Reflectance {
            metal,
            which,
            other,
        }
    }

    /// The texel that covers `four`.
    fn over(four: [Reflectance; 4]) -> Reflectance {
        let metal: u32 = four.iter().map(|r| u32::from(r.metal)).sum();
        let rest = 4 * 255 - metal;
        let other: u32 = four
            .iter()
            .map(|r| u32::from(r.other) * (255 - u32::from(r.metal)))
            .sum();
        // The first of the largest, so that a tie always goes the same way.
        let most = four
            .iter()
            .rev()
            .max_by_key(|r| r.metal)
            .map_or(ANY_METAL, |r| r.which);
        Reflectance {
            metal: ((metal + 2) / 4) as u8,
            which: most,
            other: (other + rest / 2).checked_div(rest).unwrap_or(0) as u8,
        }
    }

    /// The atlas's byte: the metal where it covers half the texel or more.
    fn code(self) -> u8 {
        if self.metal >= 128 {
            self.which
        } else {
            self.other
        }
    }
}

/// The decode memory [`MaterialSources::build`]'s threads hold, in bytes.
#[derive(Default)]
struct Budget {
    held: Mutex<u64>,
    freed: Condvar,
}

impl Budget {
    /// Waits until `bytes` more fit in [`DECODE_BUDGET`] (one share larger than the whole
    /// budget must not be asked for), then holds them until the share drops.
    fn take(&self, bytes: u64) -> Share<'_> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        while *held + bytes > DECODE_BUDGET {
            held = self
                .freed
                .wait(held)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *held += bytes;
        Share {
            budget: self,
            bytes,
        }
    }
}

/// Bytes held in a [`Budget`], given back when dropped (also by a panic).
struct Share<'a> {
    budget: &'a Budget,
    bytes: u64,
}

impl Drop for Share<'_> {
    fn drop(&mut self) {
        let mut held = self
            .budget
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *held -= self.bytes;
        self.budget.freed.notify_all();
    }
}

/// The most memory [`decode_to`] holds for a map at once, from its PNG header alone: the decoded
/// pixels, their RGBA copy (none when they are RGBA already), the first frame of a strip, and a
/// resize's pass at 16 bytes a texel and its results. `None` when the header does not read.
fn decode_cost(bytes: &[u8], width: u32, height: u32) -> Option<u64> {
    use image::ImageDecoder;
    let decoder =
        image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Png)
            .into_decoder()
            .ok()?;
    let colour = decoder.color_type();
    let (w, h) = decoder.dimensions();
    let (w, h, width, height) = (
        u64::from(w),
        u64::from(h),
        u64::from(width),
        u64::from(height),
    );
    let pixels = w.saturating_mul(h);
    let mut cost = pixels.saturating_mul(u64::from(colour.bytes_per_pixel()));
    if colour != image::ColorType::Rgba8 {
        cost = cost.saturating_add(pixels.saturating_mul(4));
    }
    let mut frame_height = h;
    if w > 0 && h > w && h % w == 0 {
        cost = cost.saturating_add(w.saturating_mul(w).saturating_mul(4));
        frame_height = w;
    }
    if (w, frame_height) != (width, height) {
        cost = cost
            .saturating_add(w.saturating_mul(height).saturating_mul(16))
            .saturating_add(width * height * 8);
    }
    Some(cost)
}

/// A map at the sprite's size: the PNG itself, its first frame (an animation strip), or a resize.
/// `codes`: its green channel holds codes ([`resized`]).
fn decode_to(bytes: &[u8], width: u32, height: u32, codes: bool) -> Option<Vec<u8>> {
    // Not a texture of its own: `decode_cost` is held against the maps' own budget.
    let mut image =
        crate::texture_size::decode_png_within(bytes, crate::texture_size::texture_side_limit())
            .ok()?
            .into_rgba8();
    let (w, h) = image.dimensions();
    // A strip of square frames, like the colour texture's animation: the first frame.
    if (w, h) != (width, height) && w > 0 && h > w && h % w == 0 {
        image = image::imageops::crop_imm(&image, 0, 0, w, w).to_image();
    }
    if image.dimensions() == (width, height) {
        return Some(image.into_raw());
    }
    Some(resized(&image, width, height, codes))
}

/// `image` at another size, blended; with `codes`, all but its green channel: what lies between
/// the codes of a metal and of a stone is another material, so each takes the nearest texel's.
fn resized(image: &image::RgbaImage, width: u32, height: u32, codes: bool) -> Vec<u8> {
    use image::imageops::{resize, FilterType};
    let mut out = resize(image, width, height, FilterType::Triangle).into_raw();
    if codes {
        let nearest = resize(image, width, height, FilterType::Nearest).into_raw();
        for (out, nearest) in out.chunks_exact_mut(4).zip(nearest.chunks_exact(4)) {
            out[1] = nearest[1];
        }
    }
    out
}

/// Copies `src` (`sw` x `sh` texels of `B` bytes) into `dst` (`dw` x `dh`) at (`x`, `y`), clipped.
fn blit<const B: usize>(
    dst: &mut [u8],
    (dw, dh): (u32, u32),
    src: &[u8],
    (sw, sh): (u32, u32),
    (x, y): (u32, u32),
) {
    if x >= dw || y >= dh {
        return;
    }
    let cols = sw.min(dw - x) as usize * B;
    for row in 0..sh.min(dh - y) as usize {
        let s = row * sw as usize * B;
        let d = ((y as usize + row) * dw as usize + x as usize) * B;
        dst[d..d + cols].copy_from_slice(&src[s..s + cols]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nobody stops the work.
    static GO: AtomicBool = AtomicBool::new(false);

    fn encode(image: &image::RgbaImage) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("encode test PNG");
        out.into_inner()
    }

    fn png(width: u32, height: u32, pixel: [u8; 4]) -> Vec<u8> {
        encode(&image::RgbaImage::from_pixel(
            width,
            height,
            image::Rgba(pixel),
        ))
    }

    fn sources(sprites: Vec<SpriteSources>) -> MaterialSources {
        MaterialSources {
            width: 8,
            height: 4,
            mip_levels: 1,
            sprites,
        }
    }

    fn rect(name: &str, x: u32) -> SpriteRect {
        SpriteRect {
            location: ResourceLocation::minecraft(format!("textures/blocks/{name}")),
            x,
            y: 0,
            width: 4,
            height: 4,
        }
    }

    fn texel(level: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [level[i], level[i + 1], level[i + 2], level[i + 3]]
    }

    #[test]
    fn maps_land_on_their_sprite_and_the_rest_keeps_the_defaults() {
        let built = sources(vec![
            SpriteSources {
                rect: rect("a", 0),
                normal: Some(png(4, 4, [10, 20, 30, 40])),
                specular: None,
            },
            SpriteSources {
                rect: rect("b", 4),
                normal: None,
                // A larger map is resized to the sprite.
                specular: Some(png(16, 16, [200, 50, 0, 255])),
            },
        ])
        .build(&GO)
        .expect("nothing stops it");
        assert_eq!(built.maps, (1, 1));
        assert_eq!((built.atlas, built.skipped_levels), ((8, 4), 0));
        assert_eq!((built.width, built.height), (8, 4));
        assert_eq!((built.surface.len(), built.reflectance.len()), (2, 2));
        // The normal, its occlusion, and no smoothness: the map's height is not kept.
        assert_eq!(texel(&built.surface[0], 8, 1, 1), [10, 20, 30, 0]);
        assert_eq!(built.reflectance[0][8 + 1], NO_MAP);
        assert_eq!(texel(&built.surface[0], 8, 6, 3), [128, 128, 255, 200]);
        assert_eq!(built.reflectance[0][3 * 8 + 6], 50);
        // Level 1 holds each sprite's own average.
        assert_eq!(built.surface[1].len(), 4 * 2 * 4);
        assert_eq!(built.reflectance[1].len(), 4 * 2);
        assert_eq!(texel(&built.surface[1], 4, 0, 0), [10, 20, 30, 0]);
        assert_eq!(texel(&built.surface[1], 4, 3, 1), [128, 128, 255, 200]);
        assert_eq!(built.reflectance[1], [NO_MAP, NO_MAP, 50, 50].repeat(2));
    }

    #[test]
    fn an_animation_strip_gives_its_first_frame() {
        let mut strip = image::RgbaImage::from_pixel(4, 8, image::Rgba([1, 1, 1, 1]));
        for y in 4..8 {
            for x in 0..4 {
                strip.put_pixel(x, y, image::Rgba([9, 9, 9, 9]));
            }
        }
        let pixels = decode_to(&encode(&strip), 4, 4, false).expect("decodes");
        assert!(pixels.chunks(4).all(|p| p == [1, 1, 1, 1]));
    }

    /// Between a metal's code and stone's lies another material, so a specular map of another size
    /// than its texture gives only codes it has; its smoothness is blended.
    #[test]
    fn a_resized_specular_map_keeps_its_codes() {
        let (gold, stone) = ([240, 231, 0, 255], [40, 10, 0, 255]);
        let checks = image::RgbaImage::from_fn(8, 8, |x, y| {
            image::Rgba(if (x / 3 + y / 3) % 2 == 0 {
                gold
            } else {
                stone
            })
        });
        for size in [2, 4, 5, 16] {
            let pixels = decode_to(&encode(&checks), size, size, true).expect("decodes");
            assert_eq!(pixels.len(), (size * size * 4) as usize);
            assert!(
                pixels
                    .chunks(4)
                    .all(|p| [gold[1], stone[1]].contains(&p[1])),
                "{size}: {pixels:?}"
            );
            assert!(
                pixels.chunks(4).any(|p| (41..240).contains(&p[0])),
                "{size}"
            );
        }
    }

    /// A specular map whose 4 x 4 texels have these reflectance codes, through two mip levels.
    fn codes_through_the_levels(codes: [u8; 16]) -> [Vec<u8>; 3] {
        let map = image::RgbaImage::from_fn(4, 4, |x, y| {
            image::Rgba([0, codes[(y * 4 + x) as usize], 0, 255])
        });
        let built = MaterialSources {
            width: 4,
            height: 4,
            mip_levels: 2,
            sprites: vec![SpriteSources {
                rect: rect("a", 0),
                normal: None,
                specular: Some(encode(&map)),
            }],
        }
        .build(&GO)
        .expect("nothing stops it");
        built.reflectance.try_into().expect("three levels")
    }

    /// The mean of a metal's code and stone's reflectance is the reflectance of neither: the mip
    /// levels keep the metal where it covers half a texel, and stone's own value where it does not.
    #[test]
    fn a_metals_code_is_never_averaged_with_a_reflectance() {
        let (iron, gold, stone) = (230, 231, 10);
        #[rustfmt::skip]
        let levels = codes_through_the_levels([
            iron,  iron,  stone, stone,
            iron,  stone, stone, iron,
            gold,  gold,  stone, 30,
            stone, stone, 10,    30,
        ]);
        assert_eq!(levels[0][0], iron);
        // Three of four, one of four, half, none.
        assert_eq!(levels[1], [iron, stone, gold, 20]);
        // 6 of 16 texels are metal, so it is none; the mean of the others.
        let others = (8.0 * 10.0 + 2.0 * 30.0) / 10.0;
        assert!(
            (f64::from(levels[2][0]) - others).abs() <= 1.0,
            "{levels:?}"
        );
    }

    #[test]
    fn codes_the_format_gives_no_metal_count_as_any_metal() {
        let mut codes = [0; 16];
        codes[..6].copy_from_slice(&[229, 230, 237, 238, 254, 255]);
        let levels = codes_through_the_levels(codes);
        assert_eq!(levels[0][..7], [229, 230, 237, 255, 255, 255, 0]);
    }

    /// Smoothness 0 and reflectance 0 is a rough surface that reflects nothing, not a missing map.
    #[test]
    fn a_black_specular_map_is_still_a_map() {
        let levels = codes_through_the_levels([0; 16]);
        assert!(levels.iter().flatten().all(|code| *code == 0));
    }

    #[test]
    fn only_very_large_atlases_leave_levels_out() {
        for (size, skipped) in [
            ((512, 512), 0),
            ((8192, 8192), 0),
            ((16384, 8192), 1),
            ((8192, 16384), 1),
            ((16384, 16384), 1),
            ((32768, 16384), 2),
        ] {
            assert_eq!(skipped_levels(size, MAX_SIDE), skipped, "{size:?}");
        }
    }

    /// Leaving levels out changes nothing in the levels that stay, and there is always one.
    #[test]
    fn a_smaller_atlas_holds_the_lower_levels_of_the_full_one() {
        let maps = |mip_levels| {
            let noise = image::RgbaImage::from_fn(4, 4, |x, y| {
                image::Rgba([x, y, x * y, x + 7 * y].map(|v| (v * 23) as u8))
            });
            MaterialSources {
                width: 8,
                height: 4,
                mip_levels,
                sprites: vec![SpriteSources {
                    rect: rect("b", 4),
                    normal: Some(encode(&noise)),
                    specular: Some(encode(&noise)),
                }],
            }
        };
        let full = maps(2).build_within(&GO, 8).expect("nothing stops it");
        let small = maps(2).build_within(&GO, 4).expect("nothing stops it");
        assert_eq!((full.skipped_levels, small.skipped_levels), (0, 1));
        assert_eq!((small.atlas, small.width, small.height), ((8, 4), 4, 2));
        assert_eq!(small.surface, full.surface[1..]);
        assert_eq!(small.reflectance, full.reflectance[1..]);
        // Without mipmaps the colour atlas has one level; the maps still start one down.
        let single = maps(0).build_within(&GO, 4).expect("nothing stops it");
        assert_eq!(single.surface, small.surface[..1]);
    }

    /// A pack whose every map is a file of `size` zero bytes.
    struct Padded {
        size: u64,
    }

    impl crate::ResourcePack for Padded {
        fn open(&self, _: &ResourceLocation) -> Option<Box<dyn std::io::Read>> {
            Some(Box::new(std::io::Read::take(std::io::repeat(0), self.size)))
        }

        fn contains(&self, l: &ResourceLocation) -> bool {
            l.path.ends_with("_n.png") || l.path.ends_with("_s.png")
        }
    }

    #[test]
    fn too_many_bytes_of_maps_or_a_stop_mean_no_maps() {
        let layout = AtlasLayout {
            width: 8,
            height: 4,
            mip_levels: 0,
            sprites: vec![rect("a", 0), rect("b", 4)],
        };
        let mut rm = ResourceManager::new();
        assert_eq!(
            MaterialSources::collect(&rm, &layout, &GO).map(|s| s.counts()),
            Err(NoMaps::None)
        );
        rm.push_pack(Box::new(Padded { size: 1000 }));
        let within =
            |limit| MaterialSources::collect_within(&rm, &layout, &GO, limit).map(|s| s.counts());
        assert_eq!(within(4000), Ok((2, 2)));
        assert_eq!(within(3999), Err(NoMaps::TooLarge));

        let stop = AtomicBool::new(true);
        assert_eq!(
            MaterialSources::collect(&rm, &layout, &stop).map(|s| s.counts()),
            Err(NoMaps::Stopped)
        );
        let read = MaterialSources::collect(&rm, &layout, &GO).expect("two sprites have maps");
        assert_eq!(read.build(&stop).map(|b| b.maps), Err(NoMaps::Stopped));
    }
}
