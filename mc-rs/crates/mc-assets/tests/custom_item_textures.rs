//! Custom item textures, baked against the real 1.8.9 assets and a small generated pack.
//!
//! Needs the vanilla jar (see `tests/common/mod.rs`); panics naming the path when it is absent.

mod common;

use std::path::Path;

use mc_assets::cit::CitStack;
use mc_assets::model::{
    bake_all_with_extras, cit_table, item_model_for_stack, BakeExtras, CitTable,
};
use mc_assets::{
    install, item_model_for_damage, item_model_for_variant, sprite, BakedModel, FolderResourcePack,
    ResourceLocation, ResourceManager, ZipResourcePack,
};
use mc_data::{item_by_name, ItemId};

fn write_png(path: &Path, color: [u8; 4]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    image::RgbaImage::from_fn(16, 16, |x, y| {
        // A filled square with a transparent border, like an item icon.
        if (2..14).contains(&x) && (2..14).contains(&y) {
            image::Rgba(color)
        } else {
            image::Rgba([0, 0, 0, 0])
        }
    })
    .save(path)
    .unwrap();
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A pack with three rules: an egg renamed "Red" becomes one red texture, any splash potion
/// gets a custom overlay, and a bow's first pulling frame is swapped.
fn test_pack(dir: &Path) {
    write(
        &dir.join("pack.mcmeta"),
        r#"{"pack":{"pack_format":1,"description":"cit test"}}"#,
    );
    let cit = dir.join("assets/minecraft/mcpatcher/cit");
    write(
        &cit.join("egg/red_egg.properties"),
        "type=item\nitems=egg\nnbt.display.Name=Red\n",
    );
    write_png(&cit.join("egg/red_egg.png"), [255, 0, 0, 255]);
    write(
        &cit.join("pots/splash.properties"),
        "matchItems=373\ndamage=16384-32767\ntexture.potion_overlay=overlay\n",
    );
    write_png(&cit.join("pots/overlay.png"), [0, 255, 0, 255]);
    write(
        &cit.join("bow/bow.properties"),
        "items=bow\ntexture.bow_pulling_0=pull0\n",
    );
    write_png(&cit.join("bow/pull0.png"), [0, 0, 255, 255]);
    // Armor: a named diamond set swaps its outer sheet only; any leather chestplate swaps its
    // dyed sheet and keeps the vanilla overlay.
    write(
        &cit.join("Fusion Armor/fusion.properties"),
        "type=armor\nitems=diamond_helmet diamond_chestplate diamond_leggings diamond_boots\n\
         texture.diamond_layer_1=fusion_layer_1\nnbt.display.Name=ipattern:*fusion*\n",
    );
    write_png(
        &cit.join("Fusion Armor/fusion_layer_1.png"),
        [255, 0, 255, 255],
    );
    write(
        &cit.join("leather/all.properties"),
        "type=armor\nitems=leather_chestplate\ntexture.leather_layer_1=plain\n",
    );
    write_png(&cit.join("leather/plain.png"), [9, 9, 9, 255]);
}

fn item(name: &str) -> ItemId {
    item_by_name(name).unwrap_or_else(|| panic!("{name} is an item"))
}

fn rule_index(table: &CitTable, file: &str) -> u32 {
    let index = table
        .rules()
        .rules()
        .iter()
        .position(|rule| rule.file.ends_with(file))
        .unwrap_or_else(|| panic!("{file} parsed"));
    index as u32
}

fn nbt_named(name: &str) -> mc_nbt::NbtCompound {
    let mut display = mc_nbt::NbtCompound::new();
    display.insert("Name", mc_nbt::Nbt::String(name.to_owned()));
    let mut root = mc_nbt::NbtCompound::new();
    root.insert("display", mc_nbt::Nbt::Compound(display));
    root
}

fn uv_of(location: &str) -> mc_assets::sprite::UvRect {
    sprite(&ResourceLocation::minecraft(location.to_owned())).uv
}

fn same(a: &BakedModel, b: &BakedModel) -> bool {
    std::ptr::eq(a, b)
}

#[test]
fn rules_bake_replacement_models_and_the_lookup_picks_them() {
    let jar = common::vanilla_jar("custom_item_textures (jars/versions/1.8.9/1.8.9.jar)");
    let pack = tempfile::tempdir().unwrap();
    test_pack(pack.path());
    let mut rm = ResourceManager::new();
    rm.push_pack(Box::new(
        ZipResourcePack::open(&jar).expect("open 1.8.9.jar"),
    ));
    rm.push_pack(Box::new(
        FolderResourcePack::open(pack.path()).expect("open the pack"),
    ));

    let (baked, report) = bake_all_with_extras(
        &rm,
        8192,
        4,
        BakeExtras {
            connected_textures: false,
            custom_items: true,
        },
    )
    .expect("bake");
    assert!(report.is_clean(), "the pack breaks nothing");
    let table = baked.cit().expect("asked for custom items");
    // egg: 1 model; splash potions: every potion registration; bow: pulling_0 only.
    let egg_rule = rule_index(table, "egg/red_egg.properties");
    let bow_rule = rule_index(table, "bow/bow.properties");
    assert!(table.model_count() >= 3, "{}", table.model_count());

    // Armor: named sheets, the catch-all `texture`, and the name test.
    let chest = item("minecraft:diamond_chestplate");
    let named = nbt_named("§6FUSION Chestplate");
    let fusion = CitStack {
        item: chest,
        damage: 0,
        count: 1,
        nbt: Some(&named),
    };
    let outer = "textures/models/armor/diamond_layer_1.png";
    assert_eq!(
        table.armor_texture(&fusion, outer),
        Some("minecraft:mcpatcher/cit/Fusion Armor/fusion_layer_1.png")
    );
    assert_eq!(
        table.armor_texture(&fusion, "textures/models/armor/diamond_layer_2.png"),
        None,
        "a sheet the rule does not name stays vanilla"
    );
    let unnamed = CitStack {
        nbt: None,
        ..fusion
    };
    assert_eq!(table.armor_texture(&unnamed, outer), None, "the name test");
    let leather = CitStack {
        item: item("minecraft:leather_chestplate"),
        ..unnamed
    };
    assert_eq!(
        table.armor_texture(&leather, "textures/models/armor/leather_layer_1.png"),
        Some("minecraft:mcpatcher/cit/leather/plain.png"),
        "the dyed sheet"
    );
    assert_eq!(
        table.armor_texture(
            &leather,
            "textures/models/armor/leather_layer_1_overlay.png"
        ),
        None,
        "the overlay it does not name stays vanilla"
    );
    let key = table.armor_texture(&fusion, outer).unwrap();
    assert!(
        rm.load_png_rgba(&ResourceLocation::parse(key).unwrap())
            .is_ok(),
        "the key loads as an entity texture"
    );
    install(baked);
    let table = cit_table().expect("installed");

    // The egg: one untinted layer of the red texture.
    let egg = item("minecraft:egg");
    let red = CitStack {
        item: egg,
        damage: 0,
        count: 1,
        nbt: Some(&nbt_named("Red")),
    };
    let model = item_model_for_stack(&red, None);
    assert!(same(
        model,
        table
            .model(egg_rule, egg.0 as u32 * 65536)
            .expect("egg model")
    ));
    assert_eq!(
        model.particle_uv,
        Some(uv_of("mcpatcher/cit/egg/red_egg")),
        "the icon is the custom texture"
    );
    assert!(model
        .general_quads
        .iter()
        .all(|quad| quad.tint_index.is_none()));
    // Another name, or none: vanilla.
    for nbt in [Some(nbt_named("Blue")), None] {
        let plain = CitStack {
            item: egg,
            damage: 0,
            count: 1,
            nbt: nbt.as_ref(),
        };
        assert!(same(
            item_model_for_stack(&plain, None),
            item_model_for_damage(egg, 0)
        ));
    }

    // A splash potion: the overlay layer is swapped and still tinted; the bottle is vanilla.
    let potion = item("minecraft:potion");
    let splash = CitStack {
        item: potion,
        damage: 16421,
        count: 1,
        nbt: None,
    };
    let model = item_model_for_stack(&splash, None);
    assert!(!same(model, item_model_for_damage(potion, 16421)));
    assert_eq!(model.particle_uv, Some(uv_of("mcpatcher/cit/pots/overlay")));
    assert!(model
        .general_quads
        .iter()
        .any(|quad| quad.tint_index == Some(0)));
    let drinkable = CitStack {
        damage: 8197,
        ..splash
    };
    assert!(same(
        item_model_for_stack(&drinkable, None),
        item_model_for_damage(potion, 8197)
    ));

    // The bow: only the first pulling frame changes.
    let bow = item("minecraft:bow");
    let stack = CitStack {
        item: bow,
        damage: 0,
        count: 1,
        nbt: None,
    };
    assert!(same(
        item_model_for_stack(&stack, None),
        item_model_for_damage(bow, 0)
    ));
    let pulling = item_model_for_stack(&stack, Some(1));
    assert!(!same(pulling, item_model_for_variant(bow, 1)));
    assert_eq!(pulling.particle_uv, Some(uv_of("mcpatcher/cit/bow/pull0")));
    assert!(table.model(bow_rule, bow.0 as u32 * 65536 + 1).is_some());
    for variant in [2, 3] {
        assert!(same(
            item_model_for_stack(&stack, Some(variant)),
            item_model_for_variant(bow, variant)
        ));
    }
}

/// `MC_CIT_PACKS=<dir>;<dir>` (highest priority first): bake the real packs over the jar and
/// check every item rule from a properties file made at least one model. Run with `--ignored`.
#[test]
#[ignore = "needs real packs: MC_CIT_PACKS=<dir>[;<dir>...]"]
fn real_packs_bake_a_model_for_every_item_rule() {
    let dirs = std::env::var("MC_CIT_PACKS").expect("MC_CIT_PACKS=<dir>[;<dir>...]");
    let jar = common::vanilla_jar("custom_item_textures (jars/versions/1.8.9/1.8.9.jar)");
    let mut rm = ResourceManager::new();
    rm.push_pack(Box::new(
        ZipResourcePack::open(&jar).expect("open 1.8.9.jar"),
    ));
    for dir in dirs.split(';').rev() {
        rm.push_pack(Box::new(
            FolderResourcePack::open(Path::new(dir)).expect("open the pack"),
        ));
    }
    let (baked, report) = bake_all_with_extras(
        &rm,
        8192,
        4,
        BakeExtras {
            connected_textures: false,
            custom_items: true,
        },
    )
    .expect("bake");
    assert!(report.is_clean());
    let table = baked.cit().expect("asked for custom items");
    eprintln!("{} models", table.model_count());
    for (index, rule) in table.rules().rules().iter().enumerate() {
        if rule.kind != mc_assets::cit::CitKind::Item || rule.potion_shortcut {
            continue;
        }
        let made = rule.items.iter().any(|item| {
            (0..=u16::MAX).any(|metadata| {
                table
                    .model(
                        index as u32,
                        (u32::from(item.0) << 16) | u32::from(metadata),
                    )
                    .is_some()
            })
        });
        eprintln!("{}: {}", rule.file, if made { "baked" } else { "NOTHING" });
        assert!(made, "{} baked no model", rule.file);
    }
    // Every armor rule's textures load as entity textures.
    for rule in table.rules().rules() {
        if rule.kind != mc_assets::cit::CitKind::Armor {
            continue;
        }
        for location in rule
            .texture
            .iter()
            .chain(rule.textures.iter().map(|(_, location)| location))
        {
            let key = format!("{}:{}.png", location.namespace, location.path);
            let loads = rm
                .load_png_rgba(&ResourceLocation::parse(&key).unwrap())
                .is_ok();
            eprintln!(
                "{} -> {key}: {}",
                rule.file,
                if loads { "loads" } else { "MISSING" }
            );
            assert!(loads, "{key} does not load");
        }
    }
}
