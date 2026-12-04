use mc_nbt::{Nbt, NbtCompound};

use super::*;

fn item(name: &str) -> ItemId {
    mc_data::item_by_name(name).expect("a 1.8.9 item")
}

fn stack(name: &str, damage: i16, count: i32) -> CitStack<'static> {
    CitStack {
        item: item(name),
        damage,
        count,
        nbt: None,
    }
}

fn file_of(rules: &CitRules, index: Option<u32>) -> Option<&str> {
    index.map(|index| rules.rule(index).file.as_str())
}

fn enchanted(entries: &[(i16, i16)]) -> NbtCompound {
    let list = entries
        .iter()
        .map(|(id, lvl)| {
            let mut entry = NbtCompound::new();
            entry.insert("id", Nbt::Short(*id));
            entry.insert("lvl", Nbt::Short(*lvl));
            Nbt::Compound(entry)
        })
        .collect();
    let mut root = NbtCompound::new();
    root.insert("ench", Nbt::list(list));
    root
}

#[test]
fn ranges_lists_open_ends_and_negatives() {
    assert_eq!(
        parse_ranges("1 3 5-9 12-", 20),
        Some(vec![(1, 1), (3, 3), (5, 9), (12, 20)])
    );
    assert_eq!(parse_ranges("(-9)-(-5)", 20), Some(vec![(-9, -5)]));
    assert_eq!(parse_ranges("9-5", 20), Some(vec![(5, 9)]));
    assert_eq!(parse_ranges("", 20), None);
    assert_eq!(parse_ranges("x", 20), None);
}

#[test]
fn legacy_keys_and_stack_sizes_pick_the_texture_by_count() {
    // An older pack's spelling: `matchItems` and `tile`, texture beside the rule file.
    let rules = CitRules::from_texts(&[
        (
            "mcpatcher/cit/pearl/pearl_2.properties",
            "matchItems=ender_pearl\nstackSize=2\ntile=pearl_2\n",
        ),
        (
            "mcpatcher/cit/pearl/pearl_3+.properties",
            "matchItems=ender_pearl\nstackSize=3-64\ntile=pearl_3+\n",
        ),
    ]);
    assert_eq!(rules.rules().len(), 2);
    let pick = |count| file_of(&rules, rules.item_rule(&stack("ender_pearl", 0, count)));
    assert_eq!(pick(1), None);
    assert_eq!(pick(2), Some("mcpatcher/cit/pearl/pearl_2.properties"));
    assert_eq!(pick(16), Some("mcpatcher/cit/pearl/pearl_3+.properties"));
    let rule = rules.rule(rules.item_rule(&stack("ender_pearl", 0, 2)).unwrap());
    assert_eq!(
        rule.texture.as_ref().map(|t| t.path.as_str()),
        Some("mcpatcher/cit/pearl/pearl_2")
    );
    // Another item never consults them.
    assert!(!rules.has_rules_for(CitKind::Item, item("snowball")));
    assert_eq!(rules.item_rule(&stack("snowball", 0, 2)), None);
}

#[test]
fn a_repeated_key_keeps_its_last_value_and_masks_apply() {
    // `damage` twice: the last wins (16417 = splash Regeneration II), read through the mask.
    let rules = CitRules::from_texts(&[(
        "mcpatcher/cit/my potions/regen.properties",
        "type=item\nitems=potion\ndamage=1-\ntexture.potion_bottle_splash=bottle\n\
         texture.potion_overlay=overlay\ndamage=16417\ndamageMask=16447\nweight=10\n",
    )]);
    let rule_for = |damage| rules.item_rule(&stack("potion", damage, 1));
    assert!(rule_for(16417).is_some(), "splash Regeneration II");
    assert!(
        rule_for(16417 | 8192).is_some(),
        "an inert bit outside the mask"
    );
    assert!(rule_for(16385).is_none(), "splash Regeneration I");
    assert!(rule_for(8225).is_none(), "drinkable Regeneration II");
    let rule = rules.rule(rule_for(16417).unwrap());
    assert_eq!(
        rule.texture_for("potion_bottle_splash")
            .map(|t| t.path.as_str()),
        Some("mcpatcher/cit/my potions/bottle")
    );
    assert_eq!(
        rule.texture_for("potion_overlay").map(|t| t.path.as_str()),
        Some("mcpatcher/cit/my potions/overlay")
    );
    assert_eq!(rule.weight, 10);
}

#[test]
fn weight_then_pack_then_file_order_pick_one_rule() {
    let rules = CitRules::from_texts(&[
        (
            "optifine/cit/b.properties",
            "items=diamond_sword\ntexture=b\n",
        ),
        (
            "optifine/cit/a.properties",
            "items=diamond_sword\ntexture=a\n",
        ),
        (
            "optifine/cit/heavy.properties",
            "items=diamond_sword\ntexture=h\nweight=5\nstackSize=2\n",
        ),
    ]);
    let pick = |count| file_of(&rules, rules.item_rule(&stack("diamond_sword", 0, count)));
    assert_eq!(pick(1), Some("optifine/cit/a.properties"));
    assert_eq!(pick(2), Some("optifine/cit/heavy.properties"));
}

#[test]
fn items_and_enchantments_may_be_id_ranges() {
    let items_of = |list: &str| {
        let text = format!("items={list}\ntexture=t\n");
        parse_one(
            "optifine/cit/a.properties",
            &text,
            &mut CompileBudget::default(),
        )
        .map(|rule| rule.map(|rule| rule.items))
    };
    let (stick, bowl) = (item("stick"), item("bowl"));
    assert_eq!(items_of("280-281"), Ok(Some(vec![stick, bowl])));
    assert_eq!(items_of("281-280"), Ok(Some(vec![stick, bowl])));
    assert_eq!(items_of("280-281 stick"), Ok(Some(vec![stick, bowl])));
    // Overlapping, touching and repeated ranges: each item once.
    assert_eq!(
        items_of(&"282-283 280-281 281-282 ".repeat(1_000)),
        Ok(Some(vec![
            stick,
            bowl,
            item("mushroom_stew"),
            item("golden_sword")
        ]))
    );
    assert_eq!(
        merge_ranges(vec![(5, 9), (1, 2), (3, 3), (11, 12), (8, 10)]),
        [(1, 3), (5, 12)]
    );
    for (id, inside) in [
        (0, false),
        (1, true),
        (3, true),
        (4, false),
        (12, true),
        (13, false),
    ] {
        assert_eq!(in_merged_ranges(&[(1, 3), (5, 12)], id), inside, "{id}");
    }
    // `id:damage` is not an item id: it names nothing, and the damage is not a test.
    assert!(items_of("373:16").is_err());
    assert_eq!(items_of("373:16 potion"), Ok(Some(vec![item("potion")])));

    let rules = CitRules::from_texts(&[(
        "optifine/cit/e.properties",
        "items=diamond_sword\nenchantmentIDs=16-18 minecraft:knockback\ntexture=x\n",
    )]);
    assert_eq!(rules.rules().len(), 1);
    let on_sword = |id| {
        let tag = enchanted(&[(id, 1)]);
        let stack = CitStack {
            item: item("diamond_sword"),
            damage: 0,
            count: 1,
            nbt: Some(&tag),
        };
        rules.item_rule(&stack).is_some()
    };
    assert!(on_sword(16) && on_sword(17) && on_sword(18) && on_sword(19));
    assert!(!on_sword(20) && !on_sword(32));
}

#[test]
fn enchantment_levels_alone_count_all_levels_together() {
    // The format's examples: "Match any enchantment, with 8-10 total levels across all
    // enchantments", and "Match Flame or Fire Aspect, level 3 or higher".
    let rules = CitRules::from_texts(&[
        (
            "optifine/cit/total.properties",
            "items=diamond_sword\nenchantmentLevels=8-10\ntexture=x\n",
        ),
        (
            "optifine/cit/fiery.properties",
            "items=bow diamond_axe\nenchantmentIDs=flame minecraft:fire_aspect\n\
             enchantmentLevels=3-\ntexture=x\n",
        ),
    ]);
    assert_eq!(rules.rules().len(), 2);
    let matched = |name: &str, entries: &[(i16, i16)]| {
        let tag = enchanted(entries);
        let stack = CitStack {
            item: item(name),
            damage: 0,
            count: 1,
            nbt: Some(&tag),
        };
        rules.item_rule(&stack).is_some()
    };
    let (sharpness, unbreaking, fire_aspect, flame) = (16, 34, 20, 50);
    assert!(!matched("diamond_sword", &[(sharpness, 5)]));
    assert!(matched("diamond_sword", &[(sharpness, 5), (unbreaking, 3)]));
    assert!(matched(
        "diamond_sword",
        &[(sharpness, 5), (unbreaking, 3), (fire_aspect, 2)]
    ));
    assert!(!matched(
        "diamond_sword",
        &[
            (sharpness, 5),
            (unbreaking, 3),
            (fire_aspect, 2),
            (flame, 1)
        ]
    ));
    assert!(!matched("diamond_sword", &[]), "no enchantments: no match");
    // With enchantment ids, the level is that enchantment's own.
    assert!(matched("bow", &[(flame, 3)]));
    assert!(matched("diamond_axe", &[(fire_aspect, 4), (unbreaking, 1)]));
    assert!(!matched("diamond_axe", &[(fire_aspect, 1), (sharpness, 5)]));
}

#[test]
fn equal_weights_go_by_file_name_whichever_pack_the_file_is_in() {
    // (path, pack, weight); pack 0 is the highest priority.
    let files = [
        ("optifine/cit/z.properties", 0, 0),
        ("optifine/cit/a.properties", 1, 0),
        ("optifine/cit/a.properties", 2, 0),
        ("optifine/cit/a b/y.properties", 0, 0),
        ("optifine/cit/a/x.properties", 1, 0),
    ];
    let rule = |path: &str, pack: usize, weight: i32| {
        let source = Source {
            path,
            root: RULE_DIRS[1],
            pack,
        };
        let text = format!("items=diamond_sword\ntexture=t\nweight={weight}\n");
        let properties = crate::custom_sky::parse_properties(&text);
        parse_rule(
            &source,
            &properties,
            &|_| true,
            &mut CompileBudget::default(),
        )
        .unwrap()
        .unwrap()
    };
    let mut rules = CitRules {
        rules: files
            .iter()
            .map(|(path, pack, weight)| rule(path, *pack, *weight))
            .collect(),
        ..CitRules::default()
    };
    rules.build_index();
    let order: Vec<(&str, usize)> = rules.item_index[usize::from(item("diamond_sword").0)]
        .iter()
        .map(|&index| (rules.rule(index).file.as_str(), rules.rule(index).pack))
        .collect();
    assert_eq!(
        order,
        [
            // The same file in two packs: the higher-priority pack's first.
            ("optifine/cit/a.properties", 1),
            ("optifine/cit/a.properties", 2),
            ("optifine/cit/z.properties", 0),
            // The folder before the name: `optifine/cit/a` before `optifine/cit/a b`.
            ("optifine/cit/a/x.properties", 1),
            ("optifine/cit/a b/y.properties", 0),
        ]
    );
    // Weight still comes first.
    rules.rules.push(rule("optifine/cit/zz.properties", 3, 1));
    rules.build_index();
    assert_eq!(
        file_of(&rules, rules.item_rule(&stack("diamond_sword", 0, 1))),
        Some("optifine/cit/zz.properties")
    );
}

#[test]
fn damage_percent_enchantments_and_names() {
    let mut named = NbtCompound::new();
    let mut display = NbtCompound::new();
    display.insert("Name", Nbt::String("§6Excalibur".into()));
    named.insert("display", Nbt::Compound(display));

    let rules = CitRules::from_texts(&[
        (
            "optifine/cit/worn.properties",
            "items=iron_sword\ndamage=50-100%\ntexture=worn\n",
        ),
        (
            "optifine/cit/sharp.properties",
            "items=iron_sword\nenchantments=sharpness\nenchantmentLevels=5-\ntexture=sharp\n",
        ),
        (
            "optifine/cit/excalibur.properties",
            "items=iron_sword\nnbt.display.Name=ipattern:*excal*\n",
        ),
    ]);
    let max = i16::try_from(mc_data::item_props(item("iron_sword")).max_damage).unwrap();
    let pick = |damage, nbt: Option<&NbtCompound>| {
        file_of(
            &rules,
            rules.item_rule(&CitStack {
                item: item("iron_sword"),
                damage,
                count: 1,
                nbt,
            }),
        )
        .map(str::to_owned)
    };
    assert_eq!(pick(0, None), None);
    assert_eq!(
        pick(max / 2 + 1, None).as_deref(),
        Some("optifine/cit/worn.properties")
    );
    let sharp5 = enchanted(&[(16, 5)]);
    let sharp4 = enchanted(&[(16, 4)]);
    assert_eq!(
        pick(0, Some(&sharp5)).as_deref(),
        Some("optifine/cit/sharp.properties")
    );
    assert_eq!(pick(0, Some(&sharp4)), None);
    assert_eq!(
        pick(0, Some(&named)).as_deref(),
        Some("optifine/cit/excalibur.properties")
    );
    // The unnamed texture is the file's own name.
    let excalibur = rules
        .rules()
        .iter()
        .find(|rule| rule.file.ends_with("excalibur.properties"))
        .unwrap();
    assert_eq!(
        excalibur.texture.as_ref().map(|t| t.path.as_str()),
        Some("optifine/cit/excalibur")
    );
}

#[test]
fn rules_for_items_1_8_9_lacks_or_the_off_hand_never_apply() {
    let rules = CitRules::from_texts(&[
        (
            "optifine/cit/wings.properties",
            "type=elytra\nitems=elytra\ntexture=w\n",
        ),
        (
            "optifine/cit/shield.properties",
            "items=shield\ntexture=s\n",
        ),
        (
            "optifine/cit/off.properties",
            "items=stick\nhand=off\ntexture=o\n",
        ),
    ]);
    assert_eq!(rules.rules().len(), 1, "only the off-hand rule parses");
    assert_eq!(rules.item_rule(&stack("stick", 0, 1)), None);
}

#[test]
fn enchantment_glint_rules_and_pack_settings_are_skipped() {
    let rules = CitRules::from_texts(&[
        (
            "optifine/cit/cit.properties",
            "method=layered\nuseGlint=false\n",
        ),
        (
            "optifine/cit/sharp.properties",
            "type=enchantment\nenchantmentIDs=sharpness\ntexture=sharp\n",
        ),
        ("optifine/cit/stick.properties", "items=stick\ntexture=s\n"),
    ]);
    assert_eq!(rules.rules().len(), 1, "only the item rule loads");
    assert!(rules.item_rule(&stack("stick", 0, 1)).is_some());
}

#[test]
fn potion_shortcut_names_follow_1_8_9_potions() {
    assert_eq!(potion_shortcut_name(0), "water");
    assert_eq!(potion_shortcut_name(8193), "regeneration");
    assert_eq!(potion_shortcut_name(16385), "regeneration");
    assert_eq!(potion_shortcut_name(8194), "movespeed");
    assert_eq!(potion_shortcut_name(8195), "fireresistance");
    assert_eq!(potion_shortcut_name(8229), "heal");
    assert_eq!(potion_shortcut_name(16), "awkward");
    assert_eq!(potion_shortcut_name(32), "thick");
    assert_eq!(potion_shortcut_name(8192), "mundane");

    let listing: Vec<(String, &'static str)> = [
        "optifine/cit/potion/normal/regeneration.png",
        "optifine/cit/potion/splash/regeneration.png",
        "optifine/cit/potion/normal/water.png",
        "optifine/cit/potion/normal/empty.png",
        "optifine/cit/potion/normal/other.png",
    ]
    .iter()
    .map(|p| ((*p).to_owned(), "optifine/cit/"))
    .collect();
    let mut rules = CitRules {
        rules: potion_shortcuts(0, &listing),
        ..CitRules::default()
    };
    rules.build_index();
    let pick = |name: &str, damage| file_of(&rules, rules.item_rule(&stack(name, damage, 1)));
    assert_eq!(
        pick("potion", 8193),
        Some("optifine/cit/potion/normal/regeneration.png")
    );
    assert_eq!(
        pick("potion", 8257),
        Some("optifine/cit/potion/normal/regeneration.png")
    );
    assert_eq!(
        pick("potion", 16417),
        Some("optifine/cit/potion/splash/regeneration.png")
    );
    assert_eq!(
        pick("potion", 0),
        Some("optifine/cit/potion/normal/water.png")
    );
    // `normal/other.png`: the potions with no effect, not the effect potions without a file.
    for no_effect in [16, 32, 64, 8192, 8208] {
        assert_eq!(
            pick("potion", no_effect),
            Some("optifine/cit/potion/normal/other.png"),
            "{no_effect}"
        );
    }
    assert_eq!(pick("potion", 8194), None, "movespeed has no file");
    assert_eq!(pick("potion", 8226), None, "nor does movespeed II");
    assert_eq!(pick("potion", 16386), None, "no splash/other.png");
    assert_eq!(
        pick("potion", 16400),
        None,
        "nor for no-effect splash potions"
    );
    assert_eq!(
        pick("glass_bottle", 0),
        Some("optifine/cit/potion/normal/empty.png")
    );

    // A no-effect name's own file wins over `normal/other.png`; `splash/other.png` covers the
    // splash potions without a file.
    let listing: Vec<(String, &'static str)> = [
        "optifine/cit/potion/normal/awkward.png",
        "optifine/cit/potion/normal/other.png",
        "optifine/cit/potion/splash/other.png",
    ]
    .iter()
    .map(|p| ((*p).to_owned(), "optifine/cit/"))
    .collect();
    let mut rules = CitRules {
        rules: potion_shortcuts(0, &listing),
        ..CitRules::default()
    };
    rules.build_index();
    let pick = |damage| file_of(&rules, rules.item_rule(&stack("potion", damage, 1)));
    assert_eq!(pick(16), Some("optifine/cit/potion/normal/awkward.png"));
    assert_eq!(pick(32), Some("optifine/cit/potion/normal/other.png"));
    assert_eq!(pick(8194), None);
    assert_eq!(pick(0), None, "water has its own file name");
    assert_eq!(pick(16386), Some("optifine/cit/potion/splash/other.png"));
    assert_eq!(pick(16400), Some("optifine/cit/potion/splash/other.png"));

    // A rule file of the same weight wins over a shortcut.
    let mut with_file = CitRules::from_texts(&[(
        "optifine/cit/regen.properties",
        "items=potion\ndamage=8193\ntexture=r\n",
    )]);
    with_file.rules.extend(potion_shortcuts(0, &listing));
    with_file.build_index();
    assert_eq!(
        file_of(&with_file, with_file.item_rule(&stack("potion", 8193, 1))),
        Some("optifine/cit/regen.properties")
    );
}

#[test]
fn texture_paths_resolve_like_the_format_says() {
    let present = [
        "optifine/cit/swords/blade.png",
        "optifine/cit/shared.png",
        "optifine/glow.png",
        "textures/items/custom_sword.png",
        "models/item/fancy.json",
        "optifine/cit/swords/local.json",
        "gems:textures/items/ruby.png",
    ];
    let exists = |location: &ResourceLocation| {
        let path = location.path.as_str();
        if location.namespace == "minecraft" {
            present.contains(&path)
        } else {
            present.contains(&format!("{}:{path}", location.namespace).as_str())
        }
    };
    let dir = "optifine/cit/swords/";
    let root = "optifine/cit/";
    let texture = |value| resolve(value, dir, root, ".png", &exists).map(|l| l.path);
    let model = |value| resolve(value, dir, root, ".json", &exists).map(|l| l.path);
    // Another namespace is looked up too, rather than drawing the missing texture.
    assert_eq!(
        resolve("gems:textures/items/ruby", dir, root, ".png", &exists),
        Some(ResourceLocation::new("gems", "textures/items/ruby"))
    );
    assert_eq!(texture("gems:textures/items/opal"), None);
    assert_eq!(
        texture("blade").as_deref(),
        Some("optifine/cit/swords/blade")
    );
    assert_eq!(
        texture("blade.png").as_deref(),
        Some("optifine/cit/swords/blade")
    );
    assert_eq!(
        texture("./blade").as_deref(),
        Some("optifine/cit/swords/blade")
    );
    assert_eq!(texture("shared").as_deref(), Some("optifine/cit/shared"));
    assert_eq!(texture("~/glow").as_deref(), Some("optifine/glow"));
    assert_eq!(
        texture("textures/items/custom_sword").as_deref(),
        Some("textures/items/custom_sword")
    );
    assert_eq!(
        texture("minecraft:optifine/glow").as_deref(),
        Some("optifine/glow")
    );
    assert_eq!(texture("../escape"), None);
    assert_eq!(texture("missing"), None);
    assert_eq!(model("item/fancy").as_deref(), Some("models/item/fancy"));
    assert_eq!(
        model("./local").as_deref(),
        Some("optifine/cit/swords/local")
    );
}

fn parse_one(
    path: &str,
    text: &str,
    budget: &mut CompileBudget,
) -> Result<Option<CitRule>, String> {
    let properties = crate::custom_sky::parse_properties(text);
    let source = Source {
        path,
        root: RULE_DIRS[1],
        pack: 0,
    };
    parse_rule(&source, &properties, &|_| true, budget)
}

#[test]
fn a_regex_may_use_at_most_64_kib() {
    // Compiling a `.` takes about 420 bytes.
    assert!(NbtRule::parse("display.Name", "regex:.{150}").is_ok());
    let error = NbtRule::parse("display.Name", "regex:.{160}").unwrap_err();
    assert!(error.contains("not supported"), "{error}");
    // Java's `\w` is ASCII, so many of them fit (a Unicode one took 18 KiB).
    assert!(NbtRule::parse("display.Name", r"regex:\w{50}").is_ok());
    assert!(NbtRule::parse("display.Name", r"regex:[^\W\d]{50}").is_ok());
}

#[test]
fn a_rule_with_more_nbt_tests_than_the_cap_compiles_none() {
    let rule_with = |tests: usize| {
        let mut text = String::from("items=diamond_sword\ntexture=t\n");
        for i in 0..tests {
            text.push_str(&format!("nbt.k{i}=regex:Sword {i}\n"));
        }
        text
    };
    let mut budget = CompileBudget::default();
    let full = budget.left();
    let too_many = parse_one(
        "optifine/cit/a.properties",
        &rule_with(MAX_NBT_TESTS + 1),
        &mut budget,
    );
    assert!(too_many.is_err());
    assert_eq!(budget.left(), full, "nothing was compiled");
    let at_cap = parse_one(
        "optifine/cit/a.properties",
        &rule_with(MAX_NBT_TESTS),
        &mut budget,
    );
    assert_eq!(at_cap.unwrap().unwrap().nbt.len(), MAX_NBT_TESTS);
    assert!(budget.left() < full);
}

#[test]
fn a_rule_rejected_for_its_texture_compiles_no_regex() {
    let properties = crate::custom_sky::parse_properties(
        "items=diamond_sword\ntexture=missing\nnbt.display.Name=regex:.*Sword.*\n",
    );
    let source = Source {
        path: "optifine/cit/a.properties",
        root: RULE_DIRS[1],
        pack: 0,
    };
    let mut budget = CompileBudget::default();
    let full = budget.left();
    let result = parse_rule(&source, &properties, &|_| false, &mut budget);
    assert!(result.is_err());
    assert_eq!(budget.left(), full);
}

#[test]
fn every_regex_compile_of_a_load_is_charged_even_when_its_file_is_rejected() {
    // Each file's one regex is too big, so each file is rejected after a compile that did a
    // regex's worth of work. Ten of those spend this budget; the rest are refused uncompiled.
    let mut budget = CompileBudget::new(10 * regex::REGEX_SIZE_LIMIT);
    for i in 0..100 {
        let text = format!("items=diamond_sword\ntexture=t\nnbt.k=regex:.{{300}}x{i}\n");
        assert!(parse_one("optifine/cit/a.properties", &text, &mut budget).is_err());
    }
    assert_eq!(budget.refused(), 90);
}

#[test]
fn regexes_are_charged_their_heap_until_the_budget_is_spent() {
    let mut budget = CompileBudget::new(1 << 20);
    let mut compiled = 0;
    while NbtRule::compile(
        "display.Name",
        &format!("regex:.*Sword {compiled}.*"),
        &mut budget,
    )
    .is_ok()
    {
        compiled += 1;
        assert!(compiled < 10_000, "the budget never ran out");
    }
    assert_eq!(budget.refused(), 1);
    // A small regex is charged a few KiB: a MiB holds a few hundred of them.
    assert!((100..1000).contains(&compiled), "{compiled}");
}

fn named(name: &str) -> NbtCompound {
    let mut display = NbtCompound::new();
    display.insert("Name", Nbt::String(name.to_owned()));
    let mut root = NbtCompound::new();
    root.insert("display", Nbt::Compound(display));
    root
}

fn memo_rules() -> CitRules {
    CitRules::from_texts(&[
        (
            "optifine/cit/a.properties",
            "items=diamond_sword\nnbt.display.Name=ipattern:*sword*\ntexture=a\n",
        ),
        (
            "optifine/cit/b.properties",
            "items=diamond_sword\nstackSize=2-\ntexture=b\n",
        ),
        (
            "optifine/cit/c.properties",
            "items=diamond_sword\ndamage=5\nweight=1\ntexture=c\n",
        ),
    ])
}

/// What [`CitRules::item_rule`] answers without its memo.
fn searched(rules: &CitRules, stack: &CitStack<'_>) -> Option<u32> {
    rules.search(rules.candidates(CitKind::Item, stack.item), stack)
}

#[test]
fn the_memo_answers_what_a_full_search_does() {
    let rules = memo_rules();
    let sword = item("diamond_sword");
    let tags = [
        named("Sword"),
        named("Axe"),
        named("§6SWORD of x"),
        NbtCompound::new(),
    ];
    // The second round is answered from the memo.
    for _ in 0..2 {
        for tag in tags.iter().map(Some).chain([None]) {
            for (damage, count) in [(0, 1), (0, 2), (5, 1), (5, 3)] {
                let stack = CitStack {
                    item: sword,
                    damage,
                    count,
                    nbt: tag,
                };
                assert_eq!(rules.item_rule(&stack), searched(&rules, &stack));
            }
        }
    }
    let answers = rules.memo.answers.lock().unwrap().len();
    assert_eq!(answers, 20, "one answer per distinct stack");
    // The same name in a new tag is the same stack; another name is not.
    let (again, other) = (named("Sword"), named("Bow"));
    assert_eq!(
        file_of(&rules, rules.item_rule(&sword_with(&again))),
        Some("optifine/cit/a.properties")
    );
    assert_eq!(rules.item_rule(&sword_with(&other)), None);
}

#[test]
fn the_memo_stays_bounded() {
    let rules = memo_rules();
    for i in 0..2 * MEMO_CAPACITY + 7 {
        let tag = named(&format!("sword {i}"));
        let stack = CitStack {
            item: item("diamond_sword"),
            damage: 0,
            count: 1,
            nbt: Some(&tag),
        };
        assert!(rules.item_rule(&stack).is_some());
        assert!(rules.memo.answers.lock().unwrap().len() <= MEMO_CAPACITY);
    }
}

#[test]
fn tag_digests_tell_tags_apart_without_recursing() {
    let memo = Memo::default();
    assert_eq!(memo.digest(&named("a")), memo.digest(&named("a")));
    assert_ne!(memo.digest(&named("a")), memo.digest(&named("b")));
    let lore = |lines: &[&str]| {
        let mut root = NbtCompound::new();
        let lines = lines.iter().map(|line| Nbt::String((*line).to_owned()));
        root.insert("Lore", Nbt::list(lines.collect()));
        root
    };
    assert_ne!(memo.digest(&lore(&["ab"])), memo.digest(&lore(&["a", "b"])));
    assert_ne!(memo.digest(&lore(&["a"])), memo.digest(&named("a")));
    // A tag nested 600 deep, on a thread with a small stack.
    let digested = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let mut tag = NbtCompound::new();
            for _ in 0..600 {
                let mut outer = NbtCompound::new();
                outer.insert("a", Nbt::Compound(tag));
                tag = outer;
            }
            let digest = Memo::default().digest(&tag);
            // Dropping it would recurse.
            std::mem::forget(tag);
            digest
        })
        .expect("spawn")
        .join();
    assert!(digested.is_ok());
}

#[test]
fn lookups_from_many_threads_agree_with_a_full_search() {
    let rules = memo_rules();
    std::thread::scope(|scope| {
        for thread in 0..4 {
            let rules = &rules;
            scope.spawn(move || {
                for i in 0..500 {
                    let tag = named(&format!("Sword {}", (i + thread) % 40));
                    let stack = CitStack {
                        item: item("diamond_sword"),
                        damage: (i % 7) as i16,
                        count: 1 + (i % 3),
                        nbt: Some(&tag),
                    };
                    assert_eq!(rules.item_rule(&stack), searched(rules, &stack));
                }
            });
        }
    });
}

fn sword_with(tag: &NbtCompound) -> CitStack<'_> {
    CitStack {
        item: item("diamond_sword"),
        damage: 0,
        count: 1,
        nbt: Some(tag),
    }
}

/// Two rules for every diamond sword: the better one tests the name with `test`, the other has
/// no tests.
fn rules_testing_the_name_with(test: &str) -> CitRules {
    let costly = format!("items=diamond_sword\nweight=1\nnbt.display.Name={test}\ntexture=a\n");
    CitRules::from_texts(&[
        ("optifine/cit/a.properties", &costly),
        (
            "optifine/cit/b.properties",
            "items=diamond_sword\ntexture=b\n",
        ),
    ])
}

// A regex too big for a DFA: the NFA engine is charged the text's length times the regex's
// size, about 11,000 units per byte. A 500-character name fits in a lookup; 4,000 do not.
const TOO_BIG_FOR_A_DFA: &str = "regex:.*[a-z]{800}9";

#[test]
fn a_lookup_that_runs_out_of_work_ends_without_a_rule() {
    let rules = rules_testing_the_name_with(TOO_BIG_FOR_A_DFA);
    // The costly test runs and fails; the next rule matches.
    let short = named(&"a".repeat(500));
    assert_eq!(
        file_of(&rules, searched(&rules, &sword_with(&short))),
        Some("optifine/cit/b.properties")
    );
    assert!(!rules.over_logged.load(Ordering::Relaxed));
    // The costly test does not fit: the lookup ends there, without the rule that would match.
    let long = named(&"a".repeat(4_000));
    let candidates = rules.candidates(CitKind::Item, item("diamond_sword"));
    let mut work = Work::lookup();
    assert_eq!(
        rules.search_within(candidates, &sword_with(&long), &mut work),
        None
    );
    assert!(work.over());
    // That answer is remembered like any other, and running out is logged once per load.
    assert_eq!(rules.item_rule(&sword_with(&long)), None);
    assert!(rules.over_logged.load(Ordering::Relaxed));
    let key = rules.memo.key(CitKind::Item, &sword_with(&long));
    assert_eq!(rules.memo.get(&key), Some(None));
}

#[test]
fn a_negated_test_that_runs_out_of_work_does_not_pass() {
    let rules = rules_testing_the_name_with(&format!("!{TOO_BIG_FOR_A_DFA}"));
    let short = named("Sword");
    assert_eq!(
        file_of(&rules, searched(&rules, &sword_with(&short))),
        Some("optifine/cit/a.properties")
    );
    let long = named(&"a".repeat(4_000));
    assert_eq!(searched(&rules, &sword_with(&long)), None);
}

/// A heavy pack like those made for servers' custom items: 300 regex rules on one item, against
/// a 200-character name and ten 300-character lore lines with colour codes. No rule matches, so
/// the lookup tests every one. Most of what it uses is the DFAs reading the lore lines, about 800
/// units per line for each rule; `iregex:` lowercases each line once for the whole lookup (about
/// 1,600 units).
#[test]
fn a_heavy_real_pack_uses_a_small_part_of_a_lookup() {
    let mut files = Vec::new();
    for i in 0..100 {
        files.push((
            format!("optifine/cit/name/n{i}.properties"),
            format!("items=diamond_sword\nnbt.display.Name=regex:.*Hyperion Mk{i}.*\ntexture=n\n"),
        ));
        files.push((
            format!("optifine/cit/coloured/c{i}.properties"),
            format!(
                "items=diamond_sword\ntexture=c\nnbt.display.Name=iregex:\
                 (?:\u{a7}[0-9a-fk-or])*aspect of the (?:end|void) {i}(?: .*)?\n"
            ),
        ));
        files.push((
            format!("optifine/cit/lore/l{i}.properties"),
            format!(
                "items=diamond_sword\ntexture=l\nnbt.display.Lore.*=iregex:\
                 .*(?:strength|crit damage): [+]{i}0[0-9] .*\n"
            ),
        ));
    }
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let rules = CitRules::from_texts(&files);
    assert_eq!(rules.rules().len(), 300);

    let cycled =
        |text: &str, chars: usize| -> String { text.chars().cycle().take(chars).collect() };
    let name = cycled(
        "\u{a7}d\u{a7}lHeroic Hyperion \u{a7}6\u{272a}\u{272a}\u{272a} \u{a7}c\u{278a} ",
        200,
    );
    let line = cycled(
        "\u{a7}7Strength: \u{a7}c+250 \u{a7}8(Gemstones +5) \u{a7}7Crit Damage: \u{a7}c+120% \
         \u{a7}9(+20%) \u{a7}8[\u{a7}5\u{2741}\u{a7}8] \u{a7}7Ability: Wither Impact ",
        300,
    );
    let mut display = NbtCompound::new();
    display.insert("Name", Nbt::String(name));
    display.insert("Lore", Nbt::list(vec![Nbt::String(line); 10]));
    let mut tag = NbtCompound::new();
    tag.insert("display", Nbt::Compound(display));

    let stack = sword_with(&tag);
    let mut work = Work::lookup();
    let candidates = rules.candidates(CitKind::Item, stack.item);
    assert_eq!(rules.search_within(candidates, &stack, &mut work), None);
    let used = work::LOOKUP - work.left();
    eprintln!("a heavy pack's lookup: {used} units of {}", work::LOOKUP);
    assert!(used < work::LOOKUP / 8, "{used} units of {}", work::LOOKUP);
}

/// A folder pack in a temporary directory holding `files` under `assets/minecraft/`.
fn folder_pack(files: &[(&str, &[u8])]) -> (tempfile::TempDir, ResourceManager) {
    let dir = tempfile::tempdir().expect("temporary directory");
    let write = |path: &std::path::Path, bytes: &[u8]| {
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("create folders");
        std::fs::write(path, bytes).expect("write");
    };
    write(
        &dir.path().join("pack.mcmeta"),
        br#"{"pack":{"pack_format":1,"description":"test"}}"#,
    );
    for (path, bytes) in files {
        write(&dir.path().join("assets/minecraft").join(path), bytes);
    }
    let mut rm = ResourceManager::new();
    rm.push_pack(Box::new(
        crate::FolderResourcePack::open(dir.path()).expect("open the pack"),
    ));
    (dir, rm)
}

#[test]
fn rule_files_are_utf_8_or_else_latin_1() {
    assert_eq!(decode_rule_file("name=§6Sword".as_bytes()), "name=§6Sword");
    assert_eq!(decode_rule_file(b"name=\xa76Sword"), "name=§6Sword");
    assert_eq!(decode_rule_file(b"caf\xe9"), "café");

    // A raw `§` saved in Latin-1, as Java reads it.
    let (_dir, rm) = folder_pack(&[
        (
            "optifine/cit/excalibur.properties",
            b"items=diamond_sword\nnbt.display.Name=\xa76Excalibur\n",
        ),
        ("optifine/cit/excalibur.png", b"not read when loading rules"),
    ]);
    let rules = CitRules::load(&rm);
    let tag = named("§6Excalibur");
    let sword = CitStack {
        item: item("diamond_sword"),
        damage: 0,
        count: 1,
        nbt: Some(&tag),
    };
    assert_eq!(
        file_of(&rules, rules.item_rule(&sword)),
        Some("optifine/cit/excalibur.properties")
    );
}

#[test]
fn rule_files_over_64_kib_are_skipped() {
    // A rule padded with a comment to the cap, and to one byte past it.
    let padded = |bytes: u64| {
        let mut text = String::from("items=diamond_sword\ntexture=t\n#");
        let pad = usize::try_from(bytes).expect("small") - text.len();
        text.push_str(&"x".repeat(pad));
        text
    };
    let (at_cap, over) = (padded(MAX_RULE_FILE), padded(MAX_RULE_FILE + 1));
    let (_dir, rm) = folder_pack(&[
        ("optifine/cit/a.properties", at_cap.as_bytes()),
        ("optifine/cit/b.properties", over.as_bytes()),
        ("optifine/cit/t.png", b"not read when loading rules"),
    ]);
    let rules = CitRules::load(&rm);
    let files: Vec<&str> = rules
        .rules()
        .iter()
        .map(|rule| rule.file.as_str())
        .collect();
    assert_eq!(files, ["optifine/cit/a.properties"]);
}

#[test]
fn rules_are_kept_until_their_memory_budget_is_spent() {
    // Three small rules, a big one, a small one, and a potion shortcut, in load order.
    let rule = |values: usize| {
        format!(
            "items=diamond_sword\ndamage={}\ntexture=t\n",
            "1 ".repeat(values)
        )
    };
    let texts = [rule(10), rule(10), rule(10), rule(5_000), rule(10)];
    let mut files: Vec<(String, &[u8])> = texts
        .iter()
        .enumerate()
        .map(|(i, text)| (format!("optifine/cit/r{i}.properties"), text.as_bytes()))
        .collect();
    files.push(("optifine/cit/t.png".into(), b"png"));
    files.push(("optifine/cit/potion/normal/regeneration.png".into(), b"png"));
    let files: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(path, bytes)| (path.as_str(), *bytes))
        .collect();
    let (_dir, rm) = folder_pack(&files);
    let loaded = |rules: &CitRules| -> Vec<String> {
        rules.rules().iter().map(|rule| rule.file.clone()).collect()
    };
    let all = CitRules::load(&rm);
    assert_eq!(
        loaded(&all),
        [
            "optifine/cit/r0.properties",
            "optifine/cit/r1.properties",
            "optifine/cit/r2.properties",
            "optifine/cit/r3.properties",
            "optifine/cit/r4.properties",
            "optifine/cit/potion/normal/regeneration.png",
        ]
    );
    let held: Vec<usize> = all.rules().iter().map(CitRule::held).collect();
    // The big rule keeps the most, and its values are counted.
    assert!(held[3] > held[0] + 5_000 * std::mem::size_of::<(i64, i64)>());

    // Room for every rule but the big one: it does not fit, and the rules after it are skipped
    // too, though they would.
    let room = held.iter().sum::<usize>() - held[3];
    assert_eq!(
        loaded(&CitRules::load_within(&rm, room)),
        [
            "optifine/cit/r0.properties",
            "optifine/cit/r1.properties",
            "optifine/cit/r2.properties",
        ]
    );
    let total = held.iter().sum::<usize>();
    assert_eq!(CitRules::load_within(&rm, total).rules().len(), 6);
    assert_eq!(CitRules::load_within(&rm, total - 1).rules().len(), 5);
}

#[test]
fn a_rule_without_texture_uses_the_png_named_like_it_beside_it() {
    let source = Source {
        path: "optifine/cit/items/leather_helmet.properties",
        root: RULE_DIRS[1],
        pack: 0,
    };
    let properties = crate::custom_sky::parse_properties("items=leather_helmet\n");
    let parse = |present: &[&str]| {
        parse_rule(
            &source,
            &properties,
            &|location| present.contains(&location.path.as_str()),
            &mut CompileBudget::default(),
        )
    };
    let rule = parse(&["optifine/cit/items/leather_helmet.png"])
        .unwrap()
        .unwrap();
    assert_eq!(
        rule.texture.map(|texture| texture.path).as_deref(),
        Some("optifine/cit/items/leather_helmet")
    );
    // Never a texture of that name elsewhere, such as the vanilla icon.
    for elsewhere in [
        "textures/items/leather_helmet.png",
        "optifine/cit/leather_helmet.png",
        "optifine/leather_helmet.png",
    ] {
        assert!(parse(&[elsewhere]).is_err(), "{elsewhere}");
    }
}

/// A real pack folder (or several, `;`-separated, highest priority first): every rule file
/// must parse, and each must name a texture or model that exists.
/// Run with `--ignored` and `MC_CIT_PACKS=<dir>[;<dir>...]`.
#[test]
#[ignore = "needs real packs: MC_CIT_PACKS=<dir>[;<dir>...]"]
fn real_packs_load_without_skipped_rules() {
    let dirs = std::env::var("MC_CIT_PACKS").expect("MC_CIT_PACKS=<dir>[;<dir>...]");
    let mut rm = ResourceManager::new();
    for dir in dirs.split(';').rev() {
        rm.push_pack(Box::new(
            crate::FolderResourcePack::open(std::path::Path::new(dir)).expect("open the pack"),
        ));
    }
    let rules = CitRules::load(&rm);
    let files: usize = rm
        .list_files_by_pack("minecraft", "mcpatcher/cit/")
        .into_iter()
        .chain(rm.list_files_by_pack("minecraft", "optifine/cit/"))
        .flatten()
        .filter(|path| path.ends_with(".properties") && !path.ends_with("/cit.properties"))
        .count();
    for rule in rules.rules() {
        eprintln!(
            "{}: {:?} items {:?} weight {} texture {:?} textures {:?}",
            rule.file,
            rule.kind,
            rule.items,
            rule.weight,
            rule.texture.as_ref().map(|t| &t.path),
            rule.textures
        );
    }
    let from_files = rules
        .rules()
        .iter()
        .filter(|rule| !rule.potion_shortcut)
        .count();
    assert_eq!(from_files, files, "every rule file parsed");
}
