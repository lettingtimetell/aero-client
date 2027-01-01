//! PNGs that become a texture of their own (GUI sheets, entity, sky, font and particle
//! textures), refused at decode when a side is larger than the graphics device can hold.
//!
//! A texture larger than the device's `max_texture_dimension_2d` cannot be created: the device
//! reports a validation error, which ends the process unless a caller installed an error scope.
//! Vanilla 1.8.9's `glTexImage2D` only records a GL error there and leaves the texture blank.
//! A resource pack (the player's own, or one a server offered) is a few hundred bytes away from
//! such a texture (a 40000x1 PNG decodes to 160 KB), and it stays selected across restarts, so
//! the client would fail on every start. Here the PNG's header is refused before any pixel is
//! allocated, with the error type [`image::load_from_memory_with_format`] returns, and every
//! caller already treats a PNG that does not decode as a missing texture.
//!
//! The textures of one pack stack are also counted together ([`MAX_LARGE_TEXTURES_BYTES`]).
//!
//! Atlas sprites do not come through here: an animation strip is taller than the frames the
//! atlas holds, and the stitcher refuses a frame that does not fit.

use std::hash::BuildHasher as _;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};

use mc_core::{FastHasher, FastMap, FastSet};

/// No graphics device has reported its limit yet.
const UNLIMITED: u32 = u32::MAX;

/// The smallest `max_texture_dimension_2d` of the devices created in this process.
static MAX_TEXTURE_SIDE: AtomicU32 = AtomicU32::new(UNLIMITED);

/// A texture larger than this decoded (1024x1024) counts towards [`MAX_LARGE_TEXTURES_BYTES`].
const LARGE_TEXTURE_BYTES: u64 = 4 << 20;

/// What the large textures of one pack stack may take together, decoded. A pack with every GUI
/// sheet sixteen times vanilla's size (4096x4096) stays under it with all of them loaded.
const MAX_LARGE_TEXTURES_BYTES: u64 = 3 << 30;

/// The large textures decoded for the current pack stack, each counted once however often it is
/// decoded again (a rebuilt renderer, the same sheet in the world and on a screen).
static LARGE_TEXTURES: Mutex<Option<LargeTextures>> = Mutex::new(None);

#[derive(Default)]
struct LargeTextures {
    /// Hashes and lengths of the files.
    seen: FastSet<(u64, usize)>,
    /// The hasher, whose seed must stay the same for `seen`.
    hasher: FastHasher,
    bytes: u64,
}

impl LargeTextures {
    /// Whether the picture `file`, `size` bytes decoded, still fits under `most`; it then counts.
    fn admit(&mut self, file: &[u8], size: u64, most: u64) -> bool {
        let key = (self.hasher.hash_one(file), file.len());
        if self.seen.contains(&key) {
            return true;
        }
        if size > most.saturating_sub(self.bytes) {
            return false;
        }
        self.bytes += size;
        self.seen.insert(key);
        true
    }
}

/// What [`decode_texture_ahead`] keeps at most, decoded. More is decoded when it is asked for.
const MAX_AHEAD_BYTES: u64 = 256 << 20;

/// Pictures decoded before anybody asked for them, by their files' hashes and lengths.
static AHEAD: Mutex<Option<Ahead>> = Mutex::new(None);

/// Whether [`AHEAD`] holds anything: nothing is hashed or locked otherwise.
static ANY_AHEAD: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Ahead {
    images: FastMap<(u64, usize), image::DynamicImage>,
    hasher: FastHasher,
    bytes: u64,
}

fn lock_ahead() -> std::sync::MutexGuard<'static, Option<Ahead>> {
    AHEAD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Decode a PNG that the game's thread will soon ask [`decode_texture_png`] for, on this thread:
/// it then gets the pixels at once. `false` once enough is kept.
pub fn decode_texture_ahead(bytes: &[u8]) -> bool {
    let Ok(image) = decode_png_within(bytes, texture_side_limit()) else {
        return true;
    };
    let size = image.as_bytes().len() as u64;
    let mut ahead = lock_ahead();
    let ahead = ahead.get_or_insert_default();
    if ahead.bytes + size > MAX_AHEAD_BYTES {
        return false;
    }
    let key = (ahead.hasher.hash_one(bytes), bytes.len());
    if ahead.images.insert(key, image).is_none() {
        ahead.bytes += size;
    }
    ANY_AHEAD.store(true, Ordering::Release);
    true
}

/// Drop what [`decode_texture_ahead`] kept and nobody asked for.
pub fn forget_textures_ahead() {
    ANY_AHEAD.store(false, Ordering::Release);
    let unused = lock_ahead().take();
    drop(unused);
}

fn take_ahead(bytes: &[u8]) -> Option<image::DynamicImage> {
    if !ANY_AHEAD.load(Ordering::Acquire) {
        return None;
    }
    let mut ahead = lock_ahead();
    let ahead = ahead.as_mut()?;
    let key = (ahead.hasher.hash_one(bytes), bytes.len());
    let image = ahead.images.remove(&key)?;
    ahead.bytes -= image.as_bytes().len() as u64;
    Some(image)
}

/// Another pack stack: its large textures are counted from zero.
pub fn forget_large_textures() {
    *LARGE_TEXTURES
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
}

/// Record a graphics device's largest 2D texture side (`max_texture_dimension_2d`). With several
/// devices (an export that renders on another adapter) the smallest wins, so a texture decoded
/// once fits on each of them.
pub fn limit_texture_side(max_side: u32) {
    MAX_TEXTURE_SIDE.fetch_min(max_side.max(1), Ordering::Relaxed);
}

/// The largest side [`decode_texture_png`] accepts: the smallest limit given to
/// [`limit_texture_side`], or `u32::MAX` (no limit) before any device exists.
#[must_use]
pub fn texture_side_limit() -> u32 {
    MAX_TEXTURE_SIDE.load(Ordering::Relaxed)
}

/// Decode a PNG that becomes a texture of its own, refusing one with a side over
/// [`texture_side_limit`] from its header, or one that is too much together with the others of
/// this pack stack ([`MAX_LARGE_TEXTURES_BYTES`]).
///
/// # Errors
///
/// As [`image::load_from_memory_with_format`], plus [`image::ImageError::Limits`] for a texture
/// over either limit. The image crate's own allocation cap (512 MiB) applies as before.
pub fn decode_texture_png(bytes: &[u8]) -> image::ImageResult<image::DynamicImage> {
    let (width, height) =
        image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png)
            .into_dimensions()?;
    let side = texture_side_limit();
    let size = u64::from(width) * u64::from(height) * 4;
    if size > LARGE_TEXTURE_BYTES && width.max(height) <= side {
        let admitted = LARGE_TEXTURES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_default()
            .admit(bytes, size, MAX_LARGE_TEXTURES_BYTES);
        if !admitted {
            tracing::warn!(
                width,
                height,
                "the resource packs' large textures are too much together"
            );
            return Err(image::ImageError::Limits(
                image::error::LimitError::from_kind(
                    image::error::LimitErrorKind::InsufficientMemory,
                ),
            ));
        }
    }
    if let Some(image) = take_ahead(bytes) {
        return Ok(image);
    }
    decode_png_within(bytes, side)
}

/// [`decode_texture_png`] with an explicit side limit (`u32::MAX`: none).
///
/// # Errors
///
/// As [`decode_texture_png`].
pub fn decode_png_within(bytes: &[u8], max_side: u32) -> image::ImageResult<image::DynamicImage> {
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
    // `Limits::default()` is what `load_from_memory_with_format` decodes with (its 512 MiB
    // allocation cap); only the two sides are added.
    let mut limits = image::Limits::default();
    if max_side != UNLIMITED {
        limits.max_image_width = Some(max_side);
        limits.max_image_height = Some(max_side);
    }
    reader.limits(limits);
    reader.decode()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba([1, 2, 3, 4]));
        let mut out = Cursor::new(Vec::new());
        image
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("encode test PNG");
        out.into_inner()
    }

    #[test]
    fn a_side_over_the_limit_is_refused_and_one_at_it_decodes() {
        let at_limit = decode_png_within(&png(64, 3), 64).expect("64 wide fits a 64 limit");
        assert_eq!((at_limit.width(), at_limit.height()), (64, 3));
        for (width, height) in [(65, 3), (3, 65)] {
            let error = decode_png_within(&png(width, height), 64).expect_err("over the limit");
            assert!(
                matches!(error, image::ImageError::Limits(_)),
                "{width}x{height}: {error}"
            );
        }
    }

    /// A picture decoded ahead is handed out once, and is the one that decoding gives.
    #[test]
    fn a_picture_decoded_ahead_is_handed_out_once() {
        let file = png(31, 7);
        assert!(take_ahead(&file).is_none());
        assert!(decode_texture_ahead(&file));
        assert!(decode_texture_ahead(b"no picture"));
        let ahead = take_ahead(&file).expect("kept");
        let decoded = decode_png_within(&file, UNLIMITED).expect("decode");
        assert_eq!(ahead, decoded);
        assert!(take_ahead(&file).is_none());
        assert_eq!(decode_texture_png(&file).expect("decode"), decoded);

        assert!(decode_texture_ahead(&file));
        forget_textures_ahead();
        assert!(take_ahead(&file).is_none());
    }

    /// Only so many different large textures per pack stack; the same one again is free.
    #[test]
    fn large_textures_are_counted_together() {
        let mut large = LargeTextures::default();
        let files: Vec<Vec<u8>> = (0..6u8).map(|n| vec![n; 100]).collect();
        for _ in 0..3 {
            for file in &files[..4] {
                assert!(large.admit(file, 512 << 20, 2 << 30));
            }
        }
        assert!(!large.admit(&files[4], 1, 2 << 30), "nothing is left");
        assert!(large.admit(&files[0], 512 << 20, 2 << 30));
        // One too large for the rest does not use it up for a smaller one.
        let mut large = LargeTextures::default();
        assert!(!large.admit(&files[0], (2 << 30) + 1, 2 << 30));
        assert!(large.admit(&files[1], 2 << 30, 2 << 30));
    }

    #[test]
    fn without_a_limit_it_decodes_exactly_like_the_plain_decoder() {
        let bytes = png(300, 7);
        let ours = decode_png_within(&bytes, UNLIMITED).expect("decode");
        let plain =
            image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).expect("decode");
        assert_eq!(ours.to_rgba8().into_raw(), plain.to_rgba8().into_raw());
        assert!(decode_png_within(b"not a png", UNLIMITED).is_err());
    }
}
