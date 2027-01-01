//! What a whole resource pack may cost. The limits for one file are tested in `sl_pack_limits.rs`
//! and `hostile_pack_decoders.rs`.
//!
//! This binary counts the bytes live on each thread (a counting global allocator; the library is
//! unchanged) and refuses any single allocation over 600 MiB, so a regression fails here instead
//! of filling the machine running the suite.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::{Cursor, Read};

use mc_assets::atlas::build_atlas_with_mipmap_levels;
use mc_assets::model::blockmodel::ResolvedModel;
use mc_assets::stitcher::stitch;
use mc_assets::{ResourceLocation, ResourceManager, ResourcePack};

struct Counting;

const REFUSED_ALLOCATION: usize = 600 << 20;

thread_local! {
    static LIVE: Cell<i64> = const { Cell::new(0) };
    static PEAK: Cell<i64> = const { Cell::new(0) };
}

fn grew(bytes: usize) {
    let _ = LIVE.try_with(|live| {
        live.set(live.get() + bytes as i64);
        let _ = PEAK.try_with(|peak| peak.set(peak.get().max(live.get())));
    });
}

fn shrank(bytes: usize) {
    let _ = LIVE.try_with(|live| live.set(live.get() - bytes as i64));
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

/// The most bytes live on this thread at once while `run` ran, above what was live before it.
fn peak_during<T>(run: impl FnOnce() -> T) -> (T, i64) {
    let before = LIVE.with(Cell::get);
    PEAK.with(|peak| peak.set(before));
    let out = run();
    (out, PEAK.with(Cell::get) - before)
}

/// A pack held in memory: `path -> bytes` in the `minecraft` namespace.
#[derive(Default)]
struct MemPack {
    files: BTreeMap<String, Vec<u8>>,
}

impl MemPack {
    fn with(mut self, path: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        self.files.insert(path.into(), bytes.into());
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
        self.files
            .get(&l.path)
            .map(|bytes| Box::new(Cursor::new(bytes.clone())) as Box<dyn Read>)
    }

    fn contains(&self, l: &ResourceLocation) -> bool {
        l.namespace == "minecraft" && self.files.contains_key(&l.path)
    }

    fn name(&self) -> &str {
        "in-memory test pack"
    }

    fn namespaces(&self) -> Vec<String> {
        vec!["minecraft".to_owned()]
    }
}

/// A `width` x `height` PNG of one colour.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(width, height, image::Rgba([90, 120, 60, 255]))
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("encode a test PNG");
    out.into_inner()
}

fn block(name: impl std::fmt::Display) -> ResourceLocation {
    ResourceLocation::minecraft(format!("textures/blocks/{name}"))
}

/// Sprites whose area is larger than the largest atlas can never be stitched. They are refused
/// while they are read, not after every one of them was decoded and kept.
#[test]
fn sprites_that_cannot_fit_the_largest_atlas_are_not_all_decoded_first() {
    const SIDE: u32 = 1024;
    let texture = png(SIDE, SIDE);
    let mut pack = MemPack::default();
    let mut locations = Vec::new();
    for index in 0..40 {
        pack = pack.with(
            format!("textures/blocks/big_{index}.png"),
            texture.as_slice(),
        );
        locations.push(block(format_args!("big_{index}")));
    }
    let resources = pack.into_manager();
    let (result, peak) =
        peak_during(|| build_atlas_with_mipmap_levels(&resources, &locations, SIDE, 4));
    eprintln!(
        "40 textures of {} bytes: peak {} MiB",
        texture.len(),
        peak / MIB
    );
    let error = result.expect_err("40 sprites as large as the atlas do not fit it");
    assert!(error.to_string().contains("atlas"), "{error}");
    assert!(peak < 24 * MIB, "refusing them peaked at {peak} bytes");
}

/// Static sprites are kept once, not once as the sprite's frame and once more for the atlas.
#[test]
fn a_static_sprite_is_decoded_into_one_copy() {
    const SIDE: u32 = 2048;
    let pack = MemPack::default().with("textures/blocks/one.png", png(SIDE, SIDE));
    let resources = pack.into_manager();
    let one = i64::from(SIDE) * i64::from(SIDE) * 4;
    let ((atlas, sprites), peak) = peak_during(|| {
        build_atlas_with_mipmap_levels(&resources, &[block("one")], SIDE, 0).expect("it fits")
    });
    eprintln!("one sprite of {} MiB: peak {} MiB", one / MIB, peak / MIB);
    assert_eq!((atlas.w, atlas.h), (SIDE, SIDE));
    assert_eq!(atlas.texture.len() as i64, one);
    assert_eq!(sprites[&block("one")].frames[0].rgba, atlas.texture);
    // The sprite's frame, the atlas, and for a moment the base level of the sprite's mip chain.
    assert!(peak < 3 * one + 4 * MIB, "peaked at {peak} bytes");
}

/// Any number of sprites is packed on a stack of 1 MiB, which is what the Windows main thread has.
#[test]
fn thousands_of_tiny_sprites_beside_a_large_one_do_not_overflow_the_stack() {
    let mut sizes = vec![(8200, 8200)];
    sizes.extend(std::iter::repeat_n((1, 1), 9000));
    let result = std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(move || stitch(&sizes, 16_384, 16_384, true))
        .expect("spawn")
        .join()
        .expect("the packer returns")
        .expect("they fit");
    assert_eq!(result.placements.len(), 9001);
    let mut seen: Vec<_> = result.placements.iter().map(|p| (p.x, p.y)).collect();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), 9001, "every sprite has a place of its own");
}

/// A model file far past any real one is refused before it is parsed.
#[test]
fn an_oversized_model_file_is_refused_before_it_is_parsed() {
    let mut json = String::from(r#"{"textures":{"all":"blocks/stone"},"elements":[0"#);
    while json.len() < 6 << 20 {
        json.push_str(",0");
    }
    json.push_str("]}");
    let bytes = json.len();
    let resources = MemPack::default()
        .with("models/block/huge.json", json)
        .into_manager();
    let (result, peak) = peak_during(|| {
        ResolvedModel::resolve(&resources, &ResourceLocation::minecraft("block/huge"))
    });
    eprintln!("a {} MiB model: peak {} MiB", bytes >> 20, peak / MIB);
    assert!(result.is_err());
    assert!(peak < 24 * MIB, "refusing it peaked at {peak} bytes");
}

/// A blockstate whose weights select none of its models draws its base model.
#[test]
fn weights_that_select_no_model_draw_the_base_model() {
    let box_model = |up: u32| {
        format!(
            r##"{{"textures":{{"t":"blocks/stone"}},"elements":[{{"from":[0,0,0],"to":[16,{up},16],"faces":{{"up":{{"texture":"#t"}}}}}}]}}"##
        )
    };
    let stone = mc_data::block_by_name("stone")
        .expect("stone")
        .default_state();
    for (first, second) in [(0, 0), (-3, -2), (i32::MIN, i32::MIN)] {
        let resources = MemPack::default()
            .with(
                "blockstates/stone.json",
                format!(
                    r#"{{"variants":{{"normal":[{{"model":"a","weight":{first}}},{{"model":"b","weight":{second}}}]}}}}"#
                ),
            )
            .with("models/block/a.json", box_model(16))
            .with("models/block/b.json", box_model(8))
            .into_manager();
        let (baked, _) = mc_assets::model::bake_all_unpublished(&resources, 256, 0).expect("bake");
        let baked: &'static mc_assets::BakedAssets = Box::leak(Box::new(baked));
        mc_assets::model::with_thread_registry(baked, || {
            let base = mc_assets::model::model_for(stone);
            assert_eq!(base.general_quads.len(), 1);
            for x in 0..200 {
                let at = [x * 7, 64, -x];
                let drawn = mc_assets::model::model_for_at(stone, at);
                assert_eq!(drawn.general_quads, base.general_quads);
                let actual = mc_data::block::ActualBlockState::from_stored(stone);
                let drawn = mc_assets::model::model_for_actual_at(&actual, at);
                assert_eq!(drawn.general_quads, base.general_quads);
            }
        });
    }
}

/// The totals the shipped assets reach, for comparison with the limits.
#[test]
fn how_much_the_vanilla_bake_holds() {
    let jar = common::vanilla_jar("hostile_pack_totals (jars/versions/1.8.9/1.8.9.jar)");
    let mut resources = ResourceManager::new();
    resources.push_pack(Box::new(
        mc_assets::ZipResourcePack::open(&jar).expect("open the version jar"),
    ));
    let ((baked, _), peak) = peak_during(|| mc_assets::bake_all(&resources, 2048).expect("bake"));
    let (atlas, sprites, models, weighted, items) = baked.to_parts();
    let quads = |model: &mc_assets::BakedModel| {
        model.general_quads.len() + model.face_quads.iter().map(Vec::len).sum::<usize>()
    };
    eprintln!(
        "vanilla: peak {} MiB, atlas {}x{}, {} sprites, {} frame bytes, {} quads by state, {} weighted, {} items",
        peak / MIB,
        atlas.w,
        atlas.h,
        sprites.len(),
        sprites
            .iter()
            .flat_map(|sprite| &sprite.frames)
            .map(|frame| frame.rgba.len())
            .sum::<usize>(),
        models.iter().map(quads).sum::<usize>(),
        weighted
            .iter()
            .flat_map(|(_, candidates)| candidates)
            .map(|(_, model)| quads(model))
            .sum::<usize>(),
        items.iter().map(|(_, model)| quads(model)).sum::<usize>(),
    );
}
