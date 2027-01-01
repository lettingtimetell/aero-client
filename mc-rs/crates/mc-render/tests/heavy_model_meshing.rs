//! One chunk section's mesh has a limit, whatever models a resource pack has.

use std::collections::HashMap;
use std::io::{Cursor, Read};

use mc_assets::{ResourceLocation, ResourceManager, ResourcePack};
use mc_data::BlockState;
use mc_math::{BlockPos, ChunkSectionPos};
use mc_render::terrain::mesher::mesh_section_with_alternatives;
use mc_render::terrain::{fixture, MeshSettings};

struct Files(HashMap<&'static str, String>);

impl ResourcePack for Files {
    fn open(&self, l: &ResourceLocation) -> Option<Box<dyn Read>> {
        let text = self.0.get(l.path.as_str())?.clone();
        Some(Box::new(Cursor::new(text.into_bytes())))
    }

    fn contains(&self, l: &ResourceLocation) -> bool {
        self.0.contains_key(l.path.as_str())
    }
}

/// Bakes a pack whose stone is `boxes` boxes of six quads that nothing culls.
fn stone_of(boxes: usize) -> &'static mc_assets::BakedAssets {
    let faces = ["up", "down", "north", "south", "east", "west"]
        .map(|face| format!(r##""{face}":{{"texture":"#t"}}"##))
        .join(",");
    let one = format!(r#"{{"from":[4,4,4],"to":[8,8,8],"faces":{{{faces}}}}}"#);
    let mut resources = ResourceManager::new();
    resources.push_pack(Box::new(Files(HashMap::from([
        (
            "blockstates/stone.json",
            r#"{"variants":{"normal":{"model":"heavy"}}}"#.to_owned(),
        ),
        (
            "models/block/heavy.json",
            format!(
                r#"{{"textures":{{"t":"blocks/stone"}},"elements":[{}]}}"#,
                vec![one; boxes].join(",")
            ),
        ),
    ]))));
    let (baked, _) = mc_assets::model::bake_all_unpublished(&resources, 256, 0).expect("bake");
    Box::leak(Box::new(baked))
}

/// The vertices of a section with `blocks` stones of `boxes` boxes each.
fn vertices(boxes: usize, blocks: i32) -> usize {
    let stone = mc_data::block_by_name("stone").expect("stone");
    let mut world = fixture::blank_world(1);
    for index in 0..blocks {
        world.set_block(
            BlockPos::new(index % 16, 80 + index / 256, index / 16 % 16),
            BlockState::new(stone, 0),
        );
    }
    let settings = MeshSettings {
        ambient_occlusion: false,
        ..MeshSettings::default()
    };
    mc_assets::model::with_thread_registry(stone_of(boxes), || {
        let mesh =
            mesh_section_with_alternatives(&world, ChunkSectionPos::new(0, 5, 0), settings, true);
        [
            &mesh.solid,
            &mesh.cutout_mipped,
            &mesh.cutout,
            &mesh.translucent,
        ]
        .iter()
        .map(|buffer| buffer.vertices().len())
        .sum()
    })
}

#[test]
fn a_section_of_heavy_models_stops_growing() {
    const PER_BOX: usize = 24;
    // A detailed 3D model at all 4096 positions is drawn whole.
    assert_eq!(vertices(30, 4096), 30 * PER_BOX * 4096);
    // A model far past what a section has room for.
    let heavy = vertices(2000, 150);
    assert!(heavy >= 80 * 2000 * PER_BOX, "{heavy}");
    assert!(heavy <= (4 << 20) + 2000 * PER_BOX, "{heavy} vertices");
}
