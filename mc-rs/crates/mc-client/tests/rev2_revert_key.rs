//! A reload that reverts to the default packs while a server's resource
//! pack is active must publish the default packs' bake, not the bake earlier published for the
//! stack with the server's pack.
//!
//! java: `Minecraft.refreshResources` reloads with `defaultResourcePacks` alone when the stitch
//! fails; the server's pack (`resourcePackInstance`) stays set for the next refresh but is not in
//! that list. The reload keys its bake for the on-disk cache and for reusing a published model
//! set; that key stamped the active server pack, so the reverted bake was saved under, and
//! answered with, the set of a stack it is not: the published sprites (the server pack's) and
//! the atlas uploaded from the reverted bake (the default packs') no longer matched.

mod stored_zip;

use std::path::Path;

use mc_client::app::assets::{activate_server_resource_pack, server_resource_pack_dir, GameAssets};
use mc_client::app::config::ClientConfig;
use mc_render::settings::GameSettings;
use stored_zip::stored_zip;

/// A server pack's cache key: 40 lowercase hex digits (its file name in the cache folder).
const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
const ATLAS: u32 = 1024;

fn png(side: u32) -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(side, side, image::Rgba([90, 90, 90, 255]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut bytes, image::ImageFormat::Png)
        .expect("encode");
    bytes.into_inner()
}

const MCMETA: &[u8] = br#"{"pack":{"pack_format":1,"description":"x"}}"#;

/// A folder pack whose dirt is twice the side the atlas may have: its stitch fails. (Not stone:
/// the server's pack sits above every user pack, so its stone would hide this one.)
fn huge_pack(packs: &Path) {
    let blocks = packs.join("Huge/assets/minecraft/textures/blocks");
    std::fs::create_dir_all(&blocks).expect("mkdir");
    std::fs::write(packs.join("Huge/pack.mcmeta"), MCMETA).expect("mcmeta");
    std::fs::write(blocks.join("dirt.png"), png(ATLAS * 2)).expect("dirt");
}

fn stone_width() -> u32 {
    mc_assets::sprite(&mc_assets::ResourceLocation::minecraft(
        "textures/blocks/stone",
    ))
    .width
}

#[test]
fn a_revert_with_a_server_pack_active_publishes_the_default_packs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = ClientConfig {
        game_dir: dir.path().join("game"),
        resource_pack_dir: dir.path().join("packs"),
        ..ClientConfig::default()
    }
    .with_discovered_assets();
    if !config.version_jar.as_ref().is_some_and(|jar| jar.is_file()) {
        eprintln!("skip: no vanilla jar in this checkout");
        return;
    }
    // The server's pack: stone at 32x32 (vanilla's is 16x16).
    let server_dir = server_resource_pack_dir(&config);
    std::fs::create_dir_all(&server_dir).expect("server pack folder");
    let zip = stored_zip(&[
        ("pack.mcmeta", MCMETA.to_vec()),
        ("assets/minecraft/textures/blocks/stone.png", png(32)),
    ]);
    std::fs::write(server_dir.join(HASH), zip).expect("server pack");
    activate_server_resource_pack(&config, HASH).expect("activate");
    huge_pack(&config.resource_pack_dir);

    let mut settings = GameSettings::default();
    let mut assets = GameAssets::load(&config, &settings, &mut |_, _| {}).expect("load");
    // The control: the stack with the server's pack, at this atlas size, is published.
    let control = assets
        .reload_packs_with_atlas_dimension(&config, &mut settings, ATLAS, &mut |_, _| {})
        .expect("the server pack fits");
    assert!(!control.reverted);
    assert_eq!(stone_width(), 32, "the server pack's stone is in");

    settings.resource_packs.push("Huge".to_owned());
    let outcome = assets
        .reload_packs_with_atlas_dimension(&config, &mut settings, ATLAS, &mut |_, _| {})
        .expect("a pack that cannot be stitched is recovered from");
    assert!(outcome.reverted);
    assert!(settings.resource_packs.is_empty());
    assert_eq!(
        stone_width(),
        16,
        "after the revert the default packs are loaded and uploaded: the published sprites \
         must be theirs, not the set published for the stack with the server's pack"
    );
}
