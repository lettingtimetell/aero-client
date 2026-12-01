//! The crafting oracle: the result a container predicts for a crafting grid, against what the
//! real `CraftingManager.findMatchingRecipe` of each game version returns for it.
//!
//! The fixtures come from `tests/javaref/CraftingRef.java`, run against the deobfuscated 1.7.10
//! and 1.8.9 client classes by `tests/javaref/generate-crafting.ps1`: every recipe of both
//! versions laid into 2x2 and 3x3 grids in several places, mirrored and with other damages for
//! the recipes that take any, a mutation of each of those grids (an item changed, removed, added
//! or tagged), the special recipes with their tags (dyed leather, fireworks, written books, maps,
//! repairs), and random grids. A container of the version must show exactly Java's result in its
//! result slot: item, count, damage and tag. Where a manager throws (which would crash the
//! client), a container of its version shows no result.

use std::path::PathBuf;

use mc_nbt::Nbt;
use mc_ui::screens::container::{layouts, Container, ItemStack};
use mc_version::GameVersion;

/// What the Java manager returned for a grid.
#[derive(Debug, Clone, PartialEq)]
enum Expected {
    Result(Option<ItemStack>),
    Throws(String),
}

#[derive(Debug, Clone)]
struct Case {
    line: usize,
    side: u8,
    slots: Vec<Option<ItemStack>>,
    expected: Expected,
}

struct Fixture {
    /// Map ids the Java world held data for, with their scales.
    maps: Vec<(i32, i8)>,
    cases: Vec<Case>,
}

fn decode_hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex"))
        .collect()
}

fn parse_stack(text: &str) -> Option<ItemStack> {
    if text == "-" {
        return None;
    }
    let mut parts = text.split(',');
    let item_id = parts.next().unwrap().parse().unwrap();
    let count = parts.next().unwrap().parse().unwrap();
    let damage = parts.next().unwrap().parse().unwrap();
    let nbt = parts.next().map(|hex| {
        let (_, tag) = mc_nbt::from_slice(&decode_hex(hex)).expect("an NBT tag");
        match tag {
            Nbt::Compound(compound) => compound,
            other => panic!("a compound tag, got {other:?}"),
        }
    });
    Some(ItemStack {
        item_id,
        count,
        damage,
        nbt,
    })
}

fn read_fixture(name: &str) -> Fixture {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/crafting")
        .join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut lines = text.lines().enumerate();
    let (_, header) = lines.next().expect("a MAPS line");
    let maps = header
        .strip_prefix("MAPS")
        .expect("a MAPS line")
        .split_whitespace()
        .map(|pair| {
            let (id, scale) = pair.split_once(':').unwrap();
            (id.parse().unwrap(), scale.parse().unwrap())
        })
        .collect();
    let cases = lines
        .map(|(index, line)| {
            let (grid, result) = line.split_once(" => ").expect("grid => result");
            let mut fields = grid.split(' ');
            let side: u8 = fields.next().unwrap().parse().unwrap();
            let height: u8 = fields.next().unwrap().parse().unwrap();
            assert_eq!(side, height, "square grids only");
            let slots: Vec<_> = fields.map(parse_stack).collect();
            assert_eq!(slots.len(), usize::from(side * side), "line {}", index + 1);
            let expected = match result.strip_prefix("THROWS ") {
                Some(exception) => Expected::Throws(exception.to_owned()),
                None => Expected::Result(parse_stack(result)),
            };
            Case {
                line: index + 1,
                side,
                slots,
                expected,
            }
        })
        .collect();
    Fixture { maps, cases }
}

/// The result slot of a container of `version` holding `case`'s grid: the player's own 2x2
/// grid or a crafting table's 3x3 one, filled slot by slot as the server's packets would.
fn predict(version: GameVersion, maps: &[(i32, i8)], case: &Case) -> Option<ItemStack> {
    let container: Container = match case.side {
        2 => layouts::player_container(0),
        _ => layouts::crafting_table_container(1),
    };
    let mut container = container.with_game_version(version);
    for &(id, scale) in maps {
        container.set_map_scale(id, Some(scale));
    }
    for (index, stack) in case.slots.iter().enumerate() {
        container.set_slot_contents(1 + index, stack.clone());
    }
    container.slot_stack(0).cloned()
}

/// What a container of `version` must show for `case`: Java's result, or nothing where Java
/// throws.
fn wanted(case: &Case) -> Option<ItemStack> {
    match &case.expected {
        Expected::Result(stack) => stack.clone(),
        Expected::Throws(_) => None,
    }
}

/// The cases whose prediction differs from Java's, with the prediction.
fn mismatches(version: GameVersion, fixture: &Fixture) -> Vec<(&Case, Option<ItemStack>)> {
    fixture
        .cases
        .iter()
        .filter_map(|case| {
            let got = predict(version, &fixture.maps, case);
            (got != wanted(case)).then_some((case, got))
        })
        .collect()
}

fn report(mismatches: &[(&Case, Option<ItemStack>)]) -> String {
    let shown: Vec<_> = mismatches
        .iter()
        .take(20)
        .map(|(case, got)| {
            format!(
                "line {}: grid {:?}\n    java {:?}\n    rust {:?}",
                case.line, case.slots, case.expected, got
            )
        })
        .collect();
    format!(
        "{} mismatches, first:\n{}",
        mismatches.len(),
        shown.join("\n")
    )
}

#[test]
fn every_1_7_10_grid_crafts_what_the_1_7_10_crafting_manager_returns() {
    let fixture = read_fixture("crafting_1_7_10.txt");
    assert!(fixture.cases.len() > 5000, "the whole fixture");
    let wrong = mismatches(GameVersion::V1_7_10, &fixture);
    assert!(wrong.is_empty(), "{}", report(&wrong));
}

#[test]
fn every_1_8_9_grid_crafts_what_the_1_8_9_crafting_manager_returns() {
    let fixture = read_fixture("crafting_1_8_9.txt");
    assert!(fixture.cases.len() > 5000, "the whole fixture");
    let wrong = mismatches(GameVersion::V1_8_9, &fixture);
    assert!(wrong.is_empty(), "{}", report(&wrong));
}

/// The 1.8.9 grids that once told this client's prediction from java18's are still in the
/// fixture: a fade of a damaged charge (java18 `RecipeFireworks.matches:190-191` copies the
/// charge), damaged paper around a map (`RecipesMapExtending:14` wants paper of damage 0), and a
/// written book without a tag (`RecipeBookCloning.getCraftingResult:85-88` throws).
#[test]
fn the_1_8_9_fixture_holds_the_special_recipe_edges() {
    let fixture = read_fixture("crafting_1_8_9.txt");
    let item = |stack: &Option<ItemStack>| stack.as_ref().map(|stack| stack.item_id);
    // Only a fade copies a charge; a new star has damage 0.
    let damaged_fade = fixture.cases.iter().any(|case| match &case.expected {
        Expected::Result(Some(want)) => want.item_id == 402 && want.damage != 0,
        _ => false,
    });
    let damaged_paper = fixture.cases.iter().any(|case| {
        let around_a_map = case.side == 3
            && case
                .slots
                .iter()
                .enumerate()
                .all(|(slot, stack)| item(stack) == Some(if slot == 4 { 358 } else { 339 }));
        let damaged = case
            .slots
            .iter()
            .flatten()
            .any(|stack| stack.item_id == 339 && stack.damage != 0);
        around_a_map && damaged && case.expected == Expected::Result(None)
    });
    let untagged_book = fixture.cases.iter().any(|case| {
        case.expected == Expected::Throws("NullPointerException".to_owned())
            && case
                .slots
                .iter()
                .flatten()
                .any(|stack| stack.item_id == 387 && stack.nbt.is_none())
    });
    assert!(damaged_fade, "a fade of a damaged charge");
    assert!(damaged_paper, "damaged paper around a map");
    assert!(untagged_book, "a written book without a tag");
}

/// The negative control: 1.8.9's rules miss the 1.7.10 results on hundreds of grids, the door
/// among them, so the 1.7.10 test above tells the two apart.
#[test]
fn the_1_8_9_rules_miss_the_1_7_10_results() {
    let fixture = read_fixture("crafting_1_7_10.txt");
    let wrong = mismatches(GameVersion::V1_8_9, &fixture);
    assert!(wrong.len() > 300, "only {} grids differ", wrong.len());
    let planks = Some(ItemStack {
        item_id: 5,
        count: 1,
        damage: 0,
        nbt: None,
    });
    let door_grid = Case {
        line: 0,
        side: 3,
        slots: (0..9)
            .map(|slot| (slot % 3 != 2).then(|| planks.clone()).flatten())
            .collect(),
        expected: Expected::Result(None),
    };
    let door =
        |version| predict(version, &[], &door_grid).map(|stack| (stack.item_id, stack.count));
    assert_eq!(door(GameVersion::V1_7_10), Some((324, 1)));
    assert_eq!(door(GameVersion::V1_8_9), Some((324, 3)));
}

/// The fixtures exercise what they claim: special recipes with tags, results with tags, grids
/// where the 1.7.10 manager throws, and both grid sizes.
#[test]
fn the_fixtures_cover_tags_throws_and_both_grid_sizes() {
    for (name, throws) in [("crafting_1_7_10.txt", 10), ("crafting_1_8_9.txt", 1)] {
        let fixture = read_fixture(name);
        let tagged_results = fixture
            .cases
            .iter()
            .filter(|case| {
                matches!(&case.expected, Expected::Result(Some(stack)) if stack.nbt.is_some())
            })
            .count();
        let thrown = fixture
            .cases
            .iter()
            .filter(|case| matches!(case.expected, Expected::Throws(_)))
            .count();
        let small = fixture.cases.iter().filter(|case| case.side == 2).count();
        assert!(
            tagged_results > 300,
            "{name}: {tagged_results} tagged results"
        );
        assert!(thrown >= throws, "{name}: {thrown} throws");
        assert!(small > 500, "{name}: {small} 2x2 grids");
    }
}

/// `ContainerWorkbench.onCraftMatrixChanged` always writes the manager's result, nothing
/// included (java17 and java18 `:54-57`), so a result a server wrote into the slot goes at the
/// next grid change that matches nothing, in both versions.
#[test]
fn a_grid_change_clears_a_result_the_server_wrote() {
    let dirt = |count| {
        Some(ItemStack {
            item_id: 3,
            count,
            damage: 0,
            nbt: None,
        })
    };
    let diamond = ItemStack {
        item_id: 264,
        count: 1,
        damage: 0,
        nbt: None,
    };
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let mut table = layouts::crafting_table_container(1).with_game_version(version);
        table.set_slot_contents(1, dirt(1));
        table.set_slot_contents(0, Some(diamond.clone()));
        assert_eq!(table.slot_stack(0), Some(&diamond), "{version:?}: written");
        table.set_slot_contents(5, dirt(2));
        assert_eq!(
            table.slot_stack(0),
            None,
            "{version:?}: after a grid change"
        );
    }
}

/// One step of a crafting result script: a slot write (`put N S`, `fill S` for every inventory
/// and hotbar slot), `creative` (the player in creative mode from then on, as the screen tells
/// the container before each click) or a click (`click N`, `right N`, `shift N`, `swap N K`,
/// `drag N`, `double N`), as `CraftingResultRef` makes it.
fn run_result_step(window: &mut Container, action: &str, creative: &mut bool) {
    let words: Vec<&str> = action.split(' ').collect();
    let slot = || -> i32 { words[1].parse().expect("a slot") };
    let creative_now = *creative;
    match words[0] {
        "put" => window.set_slot_contents(slot() as usize, parse_stack(words[2])),
        "fill" => {
            let end = window.slots().len();
            for index in end - 36..end {
                window.set_slot_contents(index, parse_stack(words[1]));
            }
        }
        "creative" => {
            *creative = true;
            window.set_creative_mode(true);
        }
        "click" => {
            window.slot_click(slot(), 0, 0, creative_now);
        }
        "right" => {
            window.slot_click(slot(), 1, 0, creative_now);
        }
        "shift" => {
            window.slot_click(slot(), 0, 1, creative_now);
        }
        "swap" => {
            let key = words[2].parse().expect("a key");
            window.slot_click(slot(), key, 2, creative_now);
        }
        // A left drag over one slot: start, the slot, end.
        "drag" => {
            window.slot_click(-999, 0, 5, creative_now);
            window.slot_click(slot(), 1, 5, creative_now);
            window.slot_click(-999, 2, 5, creative_now);
        }
        "double" => {
            window.slot_click(slot(), 0, 6, creative_now);
        }
        other => panic!("no action {other}"),
    }
}

/// The occupied inventory and hotbar slots as `CraftingResultRef` lists them: `N:id,count,damage`
/// separated by spaces, or `-`.
fn inventory_column(window: &Container) -> String {
    let end = window.slots().len();
    let held: Vec<String> = (end - 36..end)
        .filter_map(|slot| {
            window
                .slot_stack(slot)
                .map(|s| format!("{slot}:{},{},{}", s.item_id, s.count, s.damage))
        })
        .collect();
    if held.is_empty() {
        "-".to_owned()
    } else {
        held.join(" ")
    }
}

/// The real `ContainerWorkbench` and `ContainerPlayer` of each version, driven through slot
/// writes and clicks by `tests/javaref/CraftingResultRef.java` (`generate-crafting.ps1`). A grid
/// write (a server's slot packet, or a click that puts a stack into a grid slot or takes from
/// one) writes the manager's result, nothing included. A click that leaves the grid alone, or
/// changes a grid stack in place, leaves a result a server wrote. Taking a result the grid does
/// not make hands the grid back in 1.8.9 (a larger stack to the inventory, zero-sized in the
/// grid) and takes one item of each stack in 1.7.10. A double click takes a zero-sized stack of
/// the cursor's item whole, and a negative stack shift-clicks nowhere. One line per step:
/// `container, script, action, result, cursor, grid, inventory`.
#[test]
fn every_crafting_result_script_runs_as_vanilla_runs_it() {
    // Every version's differences, reported together.
    let mut wrong = Vec::new();
    for (version, name) in [
        (GameVersion::V1_7_10, "crafting_results_1_7_10.txt"),
        (GameVersion::V1_8_9, "crafting_results_1_8_9.txt"),
    ] {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/crafting")
            .join(name);
        let text =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let mut window: Option<Container> = None;
        let mut script = String::new();
        let mut verbs = std::collections::BTreeSet::new();
        let (mut kept_by_click, mut cleared_by_click) = (0, 0);
        let mut before: Option<ItemStack> = None;
        let mut creative = false;
        for (index, line) in text.lines().enumerate() {
            let fields: Vec<&str> = line.split('\t').collect();
            assert_eq!(fields.len(), 7, "{name} line {}", index + 1);
            if fields[1] != script {
                script = fields[1].to_owned();
                let container = match fields[0] {
                    "workbench" => layouts::crafting_table_container(1),
                    "player" => layouts::player_container(0),
                    other => panic!("no container {other}"),
                };
                window = Some(container.with_game_version(version));
                before = None;
                creative = false;
            }
            let window = window.as_mut().expect("a window");
            run_result_step(window, fields[2], &mut creative);
            let grid_end = if fields[0] == "workbench" { 10 } else { 5 };
            let got = (
                window.slot_stack(0).cloned(),
                window.cursor().cloned(),
                (1..grid_end)
                    .map(|slot| window.slot_stack(slot).cloned())
                    .collect::<Vec<_>>(),
                inventory_column(window),
            );
            let want = (
                parse_stack(fields[3]),
                parse_stack(fields[4]),
                fields[5].split(' ').map(parse_stack).collect::<Vec<_>>(),
                fields[6].to_owned(),
            );
            if got != want {
                wrong.push(format!(
                    "{name} line {} ({} {}: {}): rust {got:?}, java {want:?}",
                    index + 1,
                    fields[0],
                    script,
                    fields[2],
                ));
            }
            let verb = fields[2].split(' ').next().expect("an action");
            verbs.insert(verb.to_owned());
            // A diamond in the result slot is always a server's: no recipe makes one here.
            let server_result =
                |stack: &Option<ItemStack>| stack.as_ref().is_some_and(|s| s.item_id == 264);
            if !matches!(verb, "put" | "fill" | "creative") && server_result(&before) {
                kept_by_click += usize::from(server_result(&want.0));
                cleared_by_click += usize::from(!server_result(&want.0));
            }
            before = want.0;
        }
        assert_eq!(
            verbs.into_iter().collect::<Vec<_>>(),
            ["click", "creative", "double", "drag", "fill", "put", "right", "shift", "swap"],
            "{name}: every action"
        );
        assert!(
            kept_by_click >= 16,
            "{name}: clicks that keep a server's result"
        );
        assert!(cleared_by_click >= 16, "{name}: clicks that write the grid");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
