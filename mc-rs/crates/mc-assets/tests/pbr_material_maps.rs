//! The Ray Traced pack's material maps: `<texture>_n.png` and `<texture>_s.png` from the resource
//! packs, stitched into two atlases laid out like the block atlas ([`mc_assets::pbr`]).
//!
//! * The layout lines up with the real block atlas: each vanilla sprite's rectangle is where the
//!   block atlas holds that sprite's pixels.
//! * Resource packs are other people's files: odd, damaged and hostile maps build without a
//!   panic, a map that cannot be used leaves its sprite the defaults, and the maps decoding at
//!   once share one memory budget, however large they claim to be.
//!
//! This binary counts the bytes live in the whole process (a counting global allocator; the
//! library is unchanged), because the build decodes on worker threads, and it refuses any single
//! allocation over 1 GiB, so a regression fails here instead of committing gigabytes. The tests
//! take one lock: the peaks are process-wide, and one test installs a bake.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use mc_assets::pbr::{self, AtlasLayout, MaterialSources, SpriteRect, FLAT, NO_MAP};
use mc_assets::{
    FolderResourcePack, ObjectStorePack, ResourceLocation, ResourceManager, ResourcePack,
    ZipResourcePack,
};

// ---------------------------------------------------------------------------------------------
// Measuring: a process-wide counting allocator with a refusal above 1 GiB.

struct Counting;

const REFUSED_ALLOCATION: usize = 1 << 30;

static LIVE: AtomicI64 = AtomicI64::new(0);
static PEAK: AtomicI64 = AtomicI64::new(0);

fn grew(bytes: usize) {
    let now = LIVE.fetch_add(bytes as i64, Ordering::Relaxed) + bytes as i64;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

fn shrank(bytes: usize) {
    LIVE.fetch_sub(bytes as i64, Ordering::Relaxed);
}

// SAFETY: forwards every call to the system allocator unchanged, except that a request over
// `REFUSED_ALLOCATION` gets a null pointer, which every caller must already handle (the standard
// library turns it into an allocation-failure abort).
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() > REFUSED_ALLOCATION {
            return std::ptr::null_mut();
        }
        grew(layout.size());
        // SAFETY: the caller's contract is passed through.
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if layout.size() > REFUSED_ALLOCATION {
            return std::ptr::null_mut();
        }
        grew(layout.size());
        // SAFETY: as above.
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > REFUSED_ALLOCATION {
            return std::ptr::null_mut();
        }
        grew(new_size);
        shrank(layout.size());
        // SAFETY: as above.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        shrank(layout.size());
        // SAFETY: as above.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MIB: i64 = 1 << 20;

/// The most bytes live in the process at once while `run` ran, above what was live before it.
fn peak_during<T>(run: impl FnOnce() -> T) -> (T, i64) {
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let out = run();
    (out, PEAK.load(Ordering::Relaxed) - before)
}

static SERIAL: Mutex<()> = Mutex::new(());

/// The stop flag of work that nobody stops.
static GO: AtomicBool = AtomicBool::new(false);

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------------------------
// An in-memory pack, and a small atlas layout of 16 x 16 sprites.

#[derive(Default)]
struct MemPack {
    files: BTreeMap<String, Vec<u8>>,
}

impl MemPack {
    fn with(mut self, path: &str, bytes: impl Into<Vec<u8>>) -> Self {
        self.files.insert(path.to_owned(), bytes.into());
        self
    }

    fn into_manager(self) -> ResourceManager {
        let mut manager = ResourceManager::new();
        manager.push_pack(Box::new(self));
        manager
    }
}

impl ResourcePack for MemPack {
    fn open(&self, l: &ResourceLocation) -> Option<Box<dyn Read>> {
        let bytes = self
            .files
            .get(&l.path)
            .filter(|_| l.namespace == "minecraft")?;
        Some(Box::new(Cursor::new(bytes.clone())))
    }

    fn contains(&self, l: &ResourceLocation) -> bool {
        l.namespace == "minecraft" && self.files.contains_key(&l.path)
    }

    fn lists(&self, l: &ResourceLocation) -> Option<bool> {
        Some(self.contains(l))
    }

    fn name(&self) -> &str {
        "in-memory test pack"
    }
}

const SIDE: u32 = 16;
const PER_ROW: u32 = 8;

fn block(name: &str) -> ResourceLocation {
    ResourceLocation::minecraft(format!("textures/blocks/{name}"))
}

/// One 16 x 16 sprite per name, eight to a row, two extra mip levels.
fn layout(names: &[&str]) -> AtlasLayout {
    let rows = (names.len() as u32).div_ceil(PER_ROW);
    AtlasLayout {
        width: SIDE * PER_ROW,
        height: (SIDE * rows).next_power_of_two(),
        mip_levels: 2,
        sprites: names
            .iter()
            .zip(0u32..)
            .map(|(name, i)| SpriteRect {
                location: block(name),
                x: (i % PER_ROW) * SIDE,
                y: (i / PER_ROW) * SIDE,
                width: SIDE,
                height: SIDE,
            })
            .collect(),
    }
}

fn texel(level: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [level[i], level[i + 1], level[i + 2], level[i + 3]]
}

// ---------------------------------------------------------------------------------------------
// PNGs: through the image crate, and by hand for what it does not write.

fn encode(image: &image::DynamicImage) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("encode a test PNG");
    out.into_inner()
}

fn uniform(width: u32, height: u32, pixel: [u8; 4]) -> image::DynamicImage {
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        width,
        height,
        image::Rgba(pixel),
    ))
}

/// The texel the image crate makes of `image`'s top-left pixel.
fn as_rgba8(image: &image::DynamicImage) -> [u8; 4] {
    image.to_rgba8().get_pixel(0, 0).0
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 0 {
                crc >> 1
            } else {
                (crc >> 1) ^ 0xEDB8_8320
            };
        }
    }
    !crc
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// A zlib stream of stored (uncompressed) deflate blocks.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = if data.is_empty() {
        vec![&[]]
    } else {
        data.chunks(65_535).collect()
    };
    for (i, block) in blocks.iter().enumerate() {
        out.push(u8::from(i + 1 == blocks.len()));
        let len = block.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

/// A PNG written by hand: `(width, height, bit depth, colour type)`, extra chunks before the
/// image data, and the raw scanlines (each with its filter byte), stored uncompressed.
fn handmade_png(
    ihdr: (u32, u32, u8, u8),
    chunks: &[(&[u8; 4], Vec<u8>)],
    scanlines: &[u8],
) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend_from_slice(&ihdr.0.to_be_bytes());
    header.extend_from_slice(&ihdr.1.to_be_bytes());
    header.extend_from_slice(&[ihdr.2, ihdr.3, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &header);
    for (kind, data) in chunks {
        chunk(&mut out, kind, data);
    }
    chunk(&mut out, b"IDAT", &zlib_stored(scanlines));
    chunk(&mut out, b"IEND", &[]);
    out
}

/// An 8-bit palette PNG whose every pixel is palette entry `index`; the palette holds one
/// colour, `rgb`, with `alpha` from a transparency chunk.
fn palette_png(side: u32, rgb: [u8; 3], alpha: Option<u8>, index: u8) -> Vec<u8> {
    let mut chunks = vec![(b"PLTE", rgb.to_vec())];
    if let Some(alpha) = alpha {
        chunks.push((b"tRNS", vec![alpha]));
    }
    let mut row = vec![0u8];
    row.resize(side as usize + 1, index);
    handmade_png((side, side, 8, 3), &chunks, &row.repeat(side as usize))
}

// ---------------------------------------------------------------------------------------------

/// What the normal and the occlusion of a sprite must be after the build (the first three bytes of
/// this texel; the atlas does not keep the map's height, the fourth).
#[derive(Debug, Clone, Copy)]
enum Expect {
    /// The defaults: the map was not usable.
    Defaults,
    /// Exactly this texel everywhere in the sprite.
    Exact([u8; 4]),
    /// Within one step of this texel everywhere (a resize of a uniform map).
    Near([u8; 4]),
    /// Anything, without a panic.
    Any,
}

#[test]
fn odd_and_damaged_maps_build_without_panics_and_keep_the_defaults() {
    let _serial = serial();
    let rgba16 = image::DynamicImage::ImageRgba16(image::ImageBuffer::from_pixel(
        16,
        16,
        image::Rgba([0x8000u16, 0x4000, 0xFFFF, 0x0101]),
    ));
    let grey16 = image::DynamicImage::ImageLuma16(image::ImageBuffer::from_pixel(
        16,
        16,
        image::Luma([0x7F7Fu16]),
    ));
    let grey =
        image::DynamicImage::ImageLuma8(image::GrayImage::from_pixel(16, 16, image::Luma([77])));
    let grey_alpha = image::DynamicImage::ImageLumaA8(image::GrayAlphaImage::from_pixel(
        16,
        16,
        image::LumaA([77, 200]),
    ));
    let rgb = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        16,
        16,
        image::Rgb([10, 20, 30]),
    ));
    let valid = encode(&uniform(16, 16, [50, 60, 70, 80]));
    let mut bad_crc = valid.clone();
    let idat = bad_crc
        .windows(4)
        .position(|w| w == b"IDAT")
        .expect("an IDAT chunk");
    let length = u32::from_be_bytes(bad_crc[idat - 4..idat].try_into().unwrap()) as usize;
    bad_crc[idat + 4 + length] ^= 0xFF;
    let mut trailing = valid.clone();
    trailing.extend_from_slice(&[0xAB; 4096]);
    // Animation strips: three 16 x 16 frames, and three 17 x 17 ones for a 16 x 16 sprite.
    let strip = image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(16, 48, |_, y| {
        image::Rgba(if y < 16 {
            [11, 12, 13, 14]
        } else {
            [99, 98, 97, 96]
        })
    }));
    let strip_17 = image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(17, 51, |_, y| {
        image::Rgba(if y < 17 {
            [21, 22, 23, 24]
        } else {
            [200, 201, 202, 203]
        })
    }));

    let cases: Vec<(&str, Vec<u8>, Expect)> = vec![
        ("empty", Vec::new(), Expect::Defaults),
        ("text", b"not a png at all".to_vec(), Expect::Defaults),
        (
            "truncated",
            valid[..valid.len() / 2].to_vec(),
            Expect::Defaults,
        ),
        ("bad_crc", bad_crc, Expect::Any),
        ("trailing_bytes", trailing, Expect::Exact([50, 60, 70, 80])),
        ("rgba16", encode(&rgba16), Expect::Exact(as_rgba8(&rgba16))),
        ("grey16", encode(&grey16), Expect::Exact(as_rgba8(&grey16))),
        ("grey", encode(&grey), Expect::Exact([77, 77, 77, 255])),
        (
            "grey_alpha",
            encode(&grey_alpha),
            Expect::Exact([77, 77, 77, 200]),
        ),
        ("rgb", encode(&rgb), Expect::Exact([10, 20, 30, 255])),
        (
            "palette",
            palette_png(16, [40, 50, 60], Some(70), 0),
            Expect::Exact([40, 50, 60, 70]),
        ),
        (
            "palette_opaque",
            palette_png(16, [40, 50, 60], None, 0),
            Expect::Exact([40, 50, 60, 255]),
        ),
        (
            "palette_out_of_range",
            palette_png(16, [40, 50, 60], None, 9),
            Expect::Any,
        ),
        (
            "one_pixel",
            encode(&uniform(1, 1, [9, 8, 7, 6])),
            Expect::Near([9, 8, 7, 6]),
        ),
        (
            "odd_15",
            encode(&uniform(15, 15, [1, 2, 3, 4])),
            Expect::Near([1, 2, 3, 4]),
        ),
        (
            "wide",
            encode(&uniform(32, 16, [5, 6, 7, 8])),
            Expect::Near([5, 6, 7, 8]),
        ),
        (
            "taller_not_a_strip",
            encode(&uniform(16, 17, [31, 32, 33, 34])),
            Expect::Near([31, 32, 33, 34]),
        ),
        ("strip", encode(&strip), Expect::Exact([11, 12, 13, 14])),
        (
            "strip_17",
            encode(&strip_17),
            Expect::Near([21, 22, 23, 24]),
        ),
        (
            "zero_width",
            handmade_png((0, 16, 8, 6), &[], &[]),
            Expect::Defaults,
        ),
        (
            "zero_height",
            handmade_png((16, 0, 8, 6), &[], &[]),
            Expect::Defaults,
        ),
        // 3.6 GB as RGBA: refused by the decoder's allocation cap before anything is allocated.
        (
            "declared_huge",
            handmade_png((30_000, 30_000, 8, 6), &[], &[]),
            Expect::Defaults,
        ),
        (
            "bad_depth",
            handmade_png((16, 16, 7, 6), &[], &[0; 16 * 65]),
            Expect::Defaults,
        ),
        // A map with a sidecar too large to read: the resource fails, so the map is skipped.
        ("broken_sidecar", valid.clone(), Expect::Defaults),
    ];
    let mut pack = MemPack::default()
        .with(
            "textures/blocks/broken_sidecar_n.png.mcmeta",
            vec![b' '; mc_assets::MAX_MCMETA_BYTES as usize + 1],
        )
        // A specular map alone: its normals stay flat.
        .with("textures/blocks/rgb_s.png", valid.clone());
    for (name, bytes, _) in &cases {
        pack = pack.with(&format!("textures/blocks/{name}_n.png"), bytes.clone());
    }
    let rm = pack.into_manager();
    let names: Vec<&str> = cases.iter().map(|case| case.0).collect();
    let layout = layout(&names);
    let sources = MaterialSources::collect(&rm, &layout, &GO).expect("the pack has maps");
    // Every `_n.png` the pack has counts, usable or not; the broken sidecar's is never read.
    assert_eq!(sources.counts(), (cases.len() - 1, 1));
    let (built, peak) = peak_during(|| sources.build(&GO).expect("nothing stops it"));
    assert!(peak < 64 * MIB, "the build took {} MiB", peak / MIB);
    assert_eq!((built.width, built.height), (layout.width, layout.height));
    assert_eq!(built.surface.len(), 3);
    assert_eq!(built.reflectance.len(), 3);
    for (level, (surface, codes)) in built.surface.iter().zip(&built.reflectance).enumerate() {
        let texels = ((layout.width >> level) * (layout.height >> level)) as usize;
        assert_eq!(
            (surface.len(), codes.len()),
            (texels * 4, texels),
            "level {level}"
        );
    }
    for ((name, _, expect), rect) in cases.iter().zip(&layout.sprites) {
        for (dx, dy) in [(0, 0), (7, 9), (15, 15)] {
            let (x, y) = (rect.x + dx, rect.y + dy);
            let [normal_x, normal_y, occlusion, smoothness] =
                texel(&built.surface[0], layout.width, x, y);
            let got = [normal_x, normal_y, occlusion];
            match *expect {
                Expect::Defaults => assert_eq!(got, FLAT[..3], "{name}"),
                Expect::Exact(want) => assert_eq!(got, want[..3], "{name}"),
                Expect::Near(want) => assert!(
                    got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 1),
                    "{name}: {got:?}, expected about {want:?}"
                ),
                Expect::Any => {}
            }
            let code = built.reflectance[0][(y * layout.width + x) as usize];
            if *name == "rgb" {
                assert_eq!(
                    (smoothness, code),
                    (50, 60),
                    "the specular map lands on its sprite"
                );
            } else {
                assert_eq!((smoothness, code), (0, NO_MAP), "{name}: no specular map");
            }
        }
    }
}

/// Each sprite's rectangle in the installed bake's layout is exactly where the block atlas holds
/// that sprite's pixels (level 0), so one UV reads the colour and the material at the same texel.
#[test]
fn the_layout_lines_up_with_the_block_atlas_texel_for_texel() {
    let _serial = serial();
    let jar = common::vanilla_jar("pbr_material_maps (jars/versions/1.8.9/1.8.9.jar)");
    let mut rm = ResourceManager::new();
    rm.push_pack(Box::new(
        ZipResourcePack::open(&jar).expect("open 1.8.9.jar"),
    ));
    let (assets, report) = mc_assets::bake_all(&rm, 2048).expect("bake the vanilla assets");
    assert!(report.is_clean());
    let (width, height) = (assets.atlas.w, assets.atlas.h);
    let mip_levels = assets.atlas.mipmaps.len() as u32;
    let pixels = assets.atlas.texture.clone();
    mc_assets::install(assets);
    let layout = mc_assets::model::installed_atlas_layout().expect("a bake is installed");
    assert_eq!(
        (layout.width, layout.height, layout.mip_levels),
        (width, height, mip_levels)
    );
    let mut checked = 0;
    for rect in &layout.sprites {
        // The synthetic missing texture has no file; an animation's atlas region holds a frame
        // that its first playback frame need not be.
        let Ok(sprite) = mc_assets::sprite::load_sprite(&rm, &rect.location) else {
            continue;
        };
        if sprite.frames.len() != 1 {
            continue;
        }
        assert_eq!(
            (rect.width, rect.height),
            (sprite.width, sprite.height),
            "{}",
            rect.location
        );
        let frame = &sprite.frames[0].rgba;
        for y in 0..rect.height {
            let row = (((rect.y + y) * width + rect.x) * 4) as usize;
            let src = (y * rect.width * 4) as usize;
            let len = (rect.width * 4) as usize;
            assert_eq!(
                pixels[row..row + len],
                frame[src..src + len],
                "{} row {y}",
                rect.location
            );
        }
        checked += 1;
    }
    eprintln!(
        "{checked} of {} sprites checked texel for texel",
        layout.sprites.len()
    );
    assert!(checked > 300, "only {checked} sprites checked");
}

/// A map is resized to its sprite, so a huge map only costs memory, and a PNG of a few hundred
/// kilobytes can declare an image of gigabytes (four times its decoded size again as RGBA when
/// it is greyscale). The build reads each map's size from its header: one too large for the
/// decode budget is skipped before anything is allocated, and its sprite keeps the defaults.
#[test]
fn a_map_too_large_to_decode_is_skipped_from_its_header() {
    let _serial = serial();
    // 16384 x 8192 greyscale: 128 MiB decoded and 512 MiB more as RGBA, under 1 MiB as a PNG.
    let huge = encode(&image::DynamicImage::ImageLuma8(image::GrayImage::new(
        16_384, 8_192,
    )));
    let near = encode(&uniform(64, 64, [1, 2, 3, 4]));
    let rm = MemPack::default()
        .with("textures/blocks/huge_n.png", huge.clone())
        .with("textures/blocks/near_n.png", near)
        .into_manager();
    let layout = layout(&["huge", "near"]);
    let sources = MaterialSources::collect(&rm, &layout, &GO).expect("the pack has maps");
    let (built, peak) = peak_during(|| sources.build(&GO).expect("nothing stops it"));
    eprintln!(
        "a {} KiB map for a 16 x 16 sprite: the build peaked at {} MiB",
        huge.len() / 1024,
        peak / MIB
    );
    let at = |rect: &SpriteRect| texel(&built.surface[0], layout.width, rect.x + 5, rect.y + 5);
    assert_eq!(at(&layout.sprites[0]), FLAT, "the huge map is skipped");
    assert_eq!(
        at(&layout.sprites[1]),
        [1, 2, 3, 0],
        "a 64 x 64 map still decodes"
    );
    assert!(
        peak < 32 * MIB,
        "the build of two 16 x 16 sprites peaked at {} MiB",
        peak / MIB
    );
}

/// The maps decoding at once share one budget (512 MiB), however many cores decode them: here
/// 24 greyscale 4096 x 4096 maps that take about 80 MiB each while they decode.
#[test]
fn maps_decoding_at_once_share_one_budget() {
    let _serial = serial();
    let big = encode(&image::DynamicImage::ImageLuma8(
        image::GrayImage::from_pixel(4_096, 4_096, image::Luma([90])),
    ));
    let names: Vec<String> = (0..24).map(|i| format!("big_{i}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut pack = MemPack::default();
    for name in &names {
        pack = pack.with(&format!("textures/blocks/{name}_n.png"), big.clone());
    }
    let rm = pack.into_manager();
    let layout = layout(&names);
    let sources = MaterialSources::collect(&rm, &layout, &GO).expect("the pack has maps");
    let (built, peak) = peak_during(|| sources.build(&GO).expect("nothing stops it"));
    eprintln!(
        "{} maps of 4096 x 4096 on {} cores: the build peaked at {} MiB",
        names.len(),
        std::thread::available_parallelism().map_or(1, |n| n.get()),
        peak / MIB
    );
    for (name, rect) in names.iter().zip(&layout.sprites) {
        let got = texel(&built.surface[0], layout.width, rect.x + 8, rect.y + 8);
        assert!(
            got.iter()
                .zip([90, 90, 90, 0])
                .all(|(g, w)| g.abs_diff(w) <= 1),
            "{name}: {got:?}"
        );
    }
    assert!(peak < 560 * MIB, "the build peaked at {} MiB", peak / MIB);
}

/// The whole work on another thread, from what the pack stack says about itself: the packs are
/// opened again there, the top one's map wins, a pack that is gone costs its own maps only, and
/// no pack stays open afterwards.
#[test]
fn another_thread_reads_the_packs_from_their_sources() {
    let _serial = serial();
    let dir = tempfile::tempdir().expect("a folder");
    let map = |pixel| encode(&uniform(16, 16, pixel));
    let zip = |name: &str, files: &[(&str, Vec<u8>)]| {
        use std::io::Write;
        let path = dir.path().join(name);
        let mut out = zip::ZipWriter::new(std::fs::File::create(&path).expect("a file"));
        for (file, bytes) in files {
            let name = format!("assets/minecraft/textures/blocks/{file}");
            out.start_file(name, zip::write::SimpleFileOptions::default())
                .expect("an entry");
            out.write_all(bytes).expect("an entry");
        }
        out.finish().expect("an archive");
        path
    };
    let below = zip(
        "below.zip",
        &[
            ("stone_n.png", map([90, 91, 92, 93])),
            ("dirt_s.png", map([200, 40, 1, 2])),
        ],
    );
    let above = dir.path().join("above");
    let blocks = above.join("assets/minecraft/textures/blocks");
    std::fs::create_dir_all(&blocks).expect("a folder");
    std::fs::write(blocks.join("stone_n.png"), map([10, 20, 30, 40])).expect("a map");
    let gone = zip("gone.zip", &[("dirt_n.png", map([7, 7, 7, 7]))]);
    let objects = dir.path().join("objects");
    std::fs::create_dir_all(objects.join("indexes")).expect("a folder");
    std::fs::write(objects.join("indexes/1.8.json"), r#"{"objects":{}}"#).expect("an index");

    let mut rm = ResourceManager::new();
    rm.push_pack(Box::new(
        ObjectStorePack::open(&objects, "1.8").expect("a store"),
    ));
    rm.push_pack(Box::new(ZipResourcePack::open(&below).expect("a pack")));
    rm.push_pack(Box::new(FolderResourcePack::open(&above).expect("a pack")));
    rm.push_pack(Box::new(ZipResourcePack::open(&gone).expect("a pack")));
    let packs = rm.sources();
    // The launcher's object store has no block textures and cannot be opened again.
    assert_eq!(packs.len(), 3);
    drop(rm);
    std::fs::remove_file(&gone).expect("nothing holds it open");

    let layout = layout(&["stone", "dirt", "sand"]);
    let width = layout.width;
    let sprites = layout.sprites.clone();
    let built = std::thread::spawn(move || pbr::load(&packs, &layout, &GO))
        .join()
        .expect("no panic")
        .expect("two packs have maps");
    assert_eq!(built.maps, (1, 1));
    let at = |rect: &SpriteRect| {
        let code = built.reflectance[0][((rect.y + 3) * width + rect.x + 3) as usize];
        let surface = texel(&built.surface[0], width, rect.x + 3, rect.y + 3);
        (surface, code)
    };
    assert_eq!(at(&sprites[0]), ([10, 20, 30, 0], NO_MAP), "the top pack's");
    assert_eq!(at(&sprites[1]), ([128, 128, 255, 200], 40), "the zip's");
    assert_eq!(at(&sprites[2]), (FLAT, NO_MAP), "nobody's");
    std::fs::remove_file(&below).expect("nothing holds it open");
}
