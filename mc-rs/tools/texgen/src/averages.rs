//! The average colours of the game's own block textures, computed from the player's 1.8.9 game
//! file. One colour per texture is all that is taken from it, and none of it is kept here.

use std::collections::HashMap;
use std::io::{Read, Seek};

/// Where 1.8.9 keeps its block textures.
const BLOCKS: &str = "assets/minecraft/textures/blocks/";
/// The most bytes read for one texture (the game's own are a few kilobytes).
const MAX_FILE: u64 = 1 << 24;

/// The average colour (0..1, display-encoded) of every block texture in the game file `jar`, by
/// name (`stone`).
pub fn read(jar: impl Read + Seek) -> Result<HashMap<String, [f32; 3]>, String> {
    let mut jar = zip::ZipArchive::new(jar).map_err(|e| format!("it is not a game file ({e})"))?;
    let mut out = HashMap::new();
    for i in 0..jar.len() {
        let file = jar
            .by_index(i)
            .map_err(|e| format!("it does not read ({e})"))?;
        let Some(name) = file
            .name()
            .strip_prefix(BLOCKS)
            .and_then(|name| name.strip_suffix(".png"))
            .map(str::to_owned)
        else {
            continue;
        };
        let mut png = Vec::new();
        file.take(MAX_FILE)
            .read_to_end(&mut png)
            .map_err(|e| format!("{name} does not read ({e})"))?;
        let image = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .map_err(|e| format!("{name} does not decode ({e})"))?;
        if let Some(colour) = average(&image.into_rgba8()) {
            out.insert(name, colour);
        }
    }
    Ok(out)
}

/// The mean colour of the texels that are not fully clear, over the first frame of an animation.
/// `None` when there is none. Kept to a tenth of a step of 255: finer differences do not show.
fn average(image: &image::RgbaImage) -> Option<[f32; 3]> {
    let (w, h) = image.dimensions();
    let frame = if w > 0 && h > w && h % w == 0 { w } else { h };
    let mut sum = [0u64; 3];
    let mut seen = 0u64;
    for (_, y, texel) in image.enumerate_pixels() {
        if y >= frame || texel[3] == 0 {
            continue;
        }
        seen += 1;
        for (sum, channel) in sum.iter_mut().zip(texel.0) {
            *sum += u64::from(channel);
        }
    }
    (seen > 0).then(|| {
        sum.map(|sum| {
            let mean = sum as f64 / seen as f64;
            ((mean * 10.0).round() / 10.0) as f32 / 255.0
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    fn png(image: &image::RgbaImage) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image
            .write_to(&mut out, image::ImageFormat::Png)
            .expect("encode a test PNG");
        out.into_inner()
    }

    fn near(got: [f32; 3], want: [f32; 3]) -> bool {
        got.iter()
            .zip(want)
            .all(|(g, w)| (g * 255.0 - w).abs() < 1e-3)
    }

    #[test]
    fn clear_texels_and_later_frames_do_not_count() {
        // Two 2 x 2 frames; the first holds a clear texel, the second another colour.
        let strip = image::RgbaImage::from_fn(2, 4, |x, y| {
            image::Rgba(match (x, y) {
                (0, 0) => [200, 200, 200, 0],
                (_, 0..=1) => [30, 60, 90, 255],
                _ => [255, 0, 0, 255],
            })
        });
        assert!(near(
            average(&strip).expect("has texels"),
            [30.0, 60.0, 90.0]
        ));
        // A half-clear texel counts like a solid one.
        let glass = image::RgbaImage::from_fn(2, 1, |x, _| {
            image::Rgba([10 + 10 * x as u8, 0, 0, if x == 0 { 1 } else { 255 }])
        });
        assert!(near(average(&glass).expect("has texels"), [15.0, 0.0, 0.0]));
        let clear = image::RgbaImage::from_pixel(4, 4, image::Rgba([9, 9, 9, 0]));
        assert_eq!(average(&clear), None);
    }

    #[test]
    fn only_block_textures_are_read_from_the_game_file() {
        let solid = |c: [u8; 4]| png(&image::RgbaImage::from_pixel(16, 16, image::Rgba(c)));
        let mut jar = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        for (name, bytes) in [
            (
                "assets/minecraft/textures/blocks/stone.png",
                solid([100, 110, 120, 255]),
            ),
            (
                "assets/minecraft/textures/items/stone.png",
                solid([1, 2, 3, 255]),
            ),
            (
                "assets/minecraft/textures/blocks/stone.png.mcmeta",
                b"{}".to_vec(),
            ),
        ] {
            jar.start_file(name, options).expect("start a test entry");
            jar.write_all(&bytes).expect("write a test entry");
        }
        let jar = jar.finish().expect("finish the test jar");
        let averages = read(jar).expect("the test jar reads");
        assert_eq!(averages.len(), 1);
        assert!(near(averages["stone"], [100.0, 110.0, 120.0]));
        assert!(read(Cursor::new(b"not a zip".to_vec())).is_err());
    }
}
