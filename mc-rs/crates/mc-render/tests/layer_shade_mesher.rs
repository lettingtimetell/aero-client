//! The Build Height mod's darkened layer, through the real mesher and the checked-in bake.
//!
//! With a layer set, exactly the shop blocks on that layer change colour, by exactly the shade's
//! factor; everything else in the mesh (positions, texture coordinates, light, alpha, quad order
//! and count, the other blocks) is the same as with the shade off. `ctm_off_parity.rs` pins the
//! shade-off output to the mesher's golden bytes.
//!
//! Like `ctm_off_parity.rs`, this installs the checked-in bake cache in its own test binary and
//! skips, loudly, when the cache is missing or from another format version.

use mc_data::BlockState;
use mc_math::{BlockPos, ChunkSectionPos};
use mc_render::terrain::layer_shade::darken;
use mc_render::terrain::mesher::mesh_section_with_alternatives;
use mc_render::terrain::{fixture, Buffer, ChunkMesh, LayerShade, MeshSettings};
use mc_world::World;
use std::sync::OnceLock;

fn install_cached_bake() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../mc-client/cache/baked-assets.bin");
        let Ok(bytes) = std::fs::read(&path) else {
            eprintln!("SKIP: {} not found", path.display());
            return false;
        };
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let u64_at = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        if bytes.len() < 16 || &bytes[..8] != b"MCRSBAKE" {
            eprintln!("SKIP: {} is not a bake cache", path.display());
            return false;
        }
        if u32_at(8) != mc_assets::cache::FORMAT_VERSION {
            eprintln!("SKIP: {} is from another format version", path.display());
            return false;
        }
        let payload_at = 16 + u32_at(12) as usize;
        let payload_len = u64_at(payload_at) as usize;
        let payload = &bytes[payload_at + 16..payload_at + 16 + payload_len];
        let snapshot = mc_assets::cache::BakedSnapshot::decode(payload).expect("decode");
        mc_assets::model::install(snapshot.into_assets());
        true
    })
}

fn state(name: &str, meta: u8) -> BlockState {
    BlockState::new(mc_data::block_by_name(name).unwrap(), meta)
}

/// Section row 5 holds Y 80..=95. Every block stands alone (one block apart) so no face is
/// culled by a neighbour, and each sits in its own X column so its quads can be told apart.
const ROW: i32 = 5;
/// The Z of every fixture block.
const Z: i32 = 7;

/// `(x, y, state, darkened when the top layer is 95 and the bottom layer 80)`.
fn layout() -> Vec<(i32, i32, BlockState, bool)> {
    vec![
        (0, 95, state("wool", 14), true),
        (2, 95, state("stained_hardened_clay", 11), true),
        (4, 95, state("stained_glass", 4), true),
        (6, 95, state("ladder", 2), true),
        (8, 95, state("end_stone", 0), true),
        (10, 95, state("planks", 0), true),
        (12, 95, state("obsidian", 0), true),
        (14, 95, state("sponge", 0), true),
        // Same layer, not a block players place.
        (0, 93, state("stone", 0), false),
        (2, 93, state("glass", 0), false),
        // A shop block one layer below the top and one above the bottom.
        (4, 93, state("wool", 0), false),
        (6, 82, state("wool", 0), false),
        // The bottom layer.
        (8, 80, state("wool", 3), true),
        (10, 80, state("stone", 0), false),
    ]
}

fn world() -> World {
    let mut w = fixture::blank_world(1);
    for (x, y, state, _) in layout() {
        w.set_block(BlockPos::new(x, y, Z), state);
    }
    w
}

fn mesh(w: &World, shade: LayerShade) -> ChunkMesh {
    let settings = MeshSettings {
        layer_shade: shade,
        ..MeshSettings::default()
    };
    mesh_section_with_alternatives(w, ChunkSectionPos::new(0, ROW, 0), settings, true)
}

/// The fixture block a quad belongs to: the one whose cell holds the quad's centre. Vertex
/// positions are local to the section; no two fixture blocks touch, so the answer is unique.
fn owner(quad: &[mc_render::terrain::TerrainVertex]) -> (i32, i32) {
    let centre = |axis: usize| quad.iter().map(|v| v.pos[axis]).sum::<f32>() / 4.0;
    let (cx, cy, cz) = (centre(0), centre(1) + (ROW * 16) as f32, centre(2));
    let inside = |low: i32, at: f32| (low as f32 - 1e-4..=low as f32 + 1.0 + 1e-4).contains(&at);
    let owners: Vec<(i32, i32)> = layout()
        .into_iter()
        .filter(|&(x, y, _, _)| inside(x, cx) && inside(y, cy) && inside(Z, cz))
        .map(|(x, y, _, _)| (x, y))
        .collect();
    assert_eq!(
        owners.len(),
        1,
        "quad centred at ({cx}, {cy}, {cz}): {owners:?}"
    );
    owners[0]
}

fn layers(mesh: &ChunkMesh) -> Vec<Buffer> {
    mesh.layers().map(|(_, buffer)| buffer.clone()).collect()
}

#[test]
fn only_shop_blocks_on_the_marked_layers_are_darkened() {
    if !install_cached_bake() {
        return;
    }
    let w = world();
    let off = mesh(&w, LayerShade::OFF);
    assert_eq!(off, mesh(&w, LayerShade::new(Some(95), Some(80), 255)));
    assert_eq!(off, mesh(&w, LayerShade::new(None, None, 100)));
    let keep = 128;
    let on = mesh(&w, LayerShade::new(Some(95), Some(80), keep));
    assert_eq!(on.visibility, off.visibility);
    assert_eq!(on.quad_count(), off.quad_count());

    let expected: Vec<((i32, i32), bool)> = layout()
        .into_iter()
        .map(|(x, y, _, dark)| ((x, y), dark))
        .collect();
    let mut darkened_quads = 0;
    let mut seen = std::collections::BTreeSet::new();
    for (off_layer, on_layer) in layers(&off).iter().zip(layers(&on).iter()) {
        assert_eq!(off_layer.quad_count(), on_layer.quad_count());
        for i in 0..off_layer.quad_count() {
            let (before, after) = (off_layer.quad(i), on_layer.quad(i));
            let block = owner(before);
            let dark = expected
                .iter()
                .find(|(at, _)| *at == block)
                .expect("owner is a fixture block")
                .1;
            seen.insert(block);
            let mut want = before.to_vec();
            if dark {
                darken(&mut want, keep);
                darkened_quads += 1;
            }
            for (got, want) in after.iter().zip(&want) {
                assert_eq!(got.pos, want.pos);
                assert_eq!(got.uv, want.uv);
                assert_eq!(got.light, want.light);
                assert_eq!(got.color, want.color, "block {block:?}, darkened: {dark}");
            }
            if dark {
                assert_ne!(
                    after[0].color[..3],
                    before[0].color[..3],
                    "block {block:?} must look different"
                );
            }
        }
    }
    assert_eq!(
        seen.len(),
        expected.len(),
        "every fixture block drew: {seen:?}"
    );
    assert!(darkened_quads >= 8 * 2, "{darkened_quads} quads darkened");
}

#[test]
fn a_section_without_a_marked_layer_is_unchanged() {
    if !install_cached_bake() {
        return;
    }
    let w = world();
    // Top layer 111 is in row 6 and bottom layer 60 in row 3: row 5 meshes exactly as with the
    // shade off, which is why only the marked rows are meshed again when the limit changes.
    let shade = LayerShade::new(Some(111), Some(60), 0);
    assert!(!shade.section_rows().contains(&ROW));
    assert_eq!(mesh(&w, shade), mesh(&w, LayerShade::OFF));
}
