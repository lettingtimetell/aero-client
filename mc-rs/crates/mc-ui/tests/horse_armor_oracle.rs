//! The horse window oracle: which items a horse window's saddle and armour slots take, and where
//! a shift-click from the player's inventory sends each item, against the real
//! `ContainerHorseInventory` of each game version.
//!
//! The fixtures come from `tests/javaref/HorseArmorRef.java`, run by
//! `tests/javaref/generate-horse-armor.ps1` against the deobfuscated 1.7.10 and 1.8.9 client
//! classes: every item the version registers, at damage 0, in four windows (a horse, which wears
//! armour, and a donkey, which does not, each with and without a chest). Both versions take
//! exactly the three horse armours in the armour slot, and only from a horse (java17
//! `ContainerHorseInventory.<init>:32-34`, java18 `:27-37`, with `EntityHorse.isArmorItem`).

use std::path::PathBuf;

use mc_protocol::play::s2c;
use mc_ui::screens::container::{container_for_open_window, v5, Container, ItemStack};
use mc_version::GameVersion;

/// One fixture line: the item, the mount, and what Java's window did with the item.
struct Row {
    line: usize,
    id: i16,
    /// The mount's type: 0 a horse (wears armour), 1 a donkey.
    horse_type: u8,
    chested: bool,
    saddle: bool,
    armour: bool,
    /// The non-empty slots after the shift-click, `index:id:count`, `-` for none.
    slots: String,
}

fn flag(text: &str) -> bool {
    match text {
        "1" => true,
        "0" => false,
        other => panic!("a flag, got {other}"),
    }
}

fn read_rows(name: &str) -> Vec<Row> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/horse")
        .join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.lines()
        .enumerate()
        .map(|(index, line)| {
            let fields: Vec<&str> = line.split(' ').collect();
            assert_eq!(fields.len(), 6, "line {}", index + 1);
            Row {
                line: index + 1,
                id: fields[0].parse().unwrap(),
                horse_type: fields[1].parse().unwrap(),
                chested: flag(fields[2]),
                saddle: flag(fields[3]),
                armour: flag(fields[4]),
                slots: fields[5].to_owned(),
            }
        })
        .collect()
}

/// A horse window of `version` for `row`'s mount, as a session of that version opens one: the
/// packet's slot count gives the chest, the tracked entity's type the armour rule.
fn horse_window(version: GameVersion, row: &Row) -> Container {
    let packet = s2c::OpenWindow {
        window_id: 3,
        inventory_type: "EntityHorse".to_owned(),
        window_title: r#"{"text":"Horse"}"#.to_owned(),
        slot_count: if row.chested { 17 } else { 2 },
        entity_id: Some(42),
    };
    let mut window = match version {
        GameVersion::V1_7_10 => v5::container_for_open_window_v5(&packet),
        GameVersion::V1_8_9 => container_for_open_window(&packet),
    }
    .expect("a horse window");
    window.set_horse_can_wear_armor(row.horse_type == 0);
    window
}

/// Every non-empty slot as `index:id:count`, `-` when none (the Java file's format).
fn slots(container: &Container) -> String {
    let list: Vec<String> = (0..container.slots().len())
        .filter_map(|index| {
            let stack = container.slot_stack(index)?;
            Some(format!("{index}:{}:{}", stack.item_id, stack.count))
        })
        .collect();
    if list.is_empty() {
        "-".to_owned()
    } else {
        list.join(",")
    }
}

/// The rows where a window of `version` differs from the fixture's Java window.
fn differences(version: GameVersion, rows: &[Row]) -> Vec<String> {
    let mut wrong = Vec::new();
    for row in rows {
        let stack = ItemStack {
            item_id: row.id,
            count: 1,
            damage: 0,
            nbt: None,
        };
        let mut window = horse_window(version, row);
        let saddle = window.slots()[0].is_item_valid(&stack);
        let armour = window.slots()[1].is_item_valid(&stack);
        // The item alone in the first player slot, shift-clicked.
        let first_player_slot = if row.chested { 17 } else { 2 };
        window.set_slot_contents(first_player_slot, Some(stack));
        window.slot_click(first_player_slot as i32, 0, 1, false);
        let got = (saddle, armour, slots(&window));
        let want = (row.saddle, row.armour, row.slots.clone());
        if got != want {
            wrong.push(format!(
                "line {}: item {} type {} chested {}: rust {got:?}, java {want:?}",
                row.line, row.id, row.horse_type, row.chested
            ));
        }
    }
    wrong
}

fn assert_no_differences(version: GameVersion, name: &str) {
    let rows = read_rows(name);
    assert!(rows.len() > 1200, "{name}: every item in four windows");
    let wrong = differences(version, &rows);
    assert!(
        wrong.is_empty(),
        "{} differences:\n{}",
        wrong.len(),
        wrong[..wrong.len().min(20)].join("\n")
    );
}

#[test]
fn a_1_8_9_horse_window_takes_what_the_1_8_9_window_takes() {
    assert_no_differences(GameVersion::V1_8_9, "horse_1_8_9.txt");
}

#[test]
fn a_1_7_10_horse_window_takes_what_the_1_7_10_window_takes() {
    assert_no_differences(GameVersion::V1_7_10, "horse_1_7_10.txt");
}

/// The fixtures say what the tests rely on: in both versions the armour slot takes exactly the
/// three horse armours, only from a horse, and player armour (an iron chestplate) goes into the
/// chest of a chested mount rather than the armour slot.
#[test]
fn the_fixtures_accept_exactly_the_three_horse_armours() {
    for name in ["horse_1_7_10.txt", "horse_1_8_9.txt"] {
        let rows = read_rows(name);
        let mut accepted: Vec<i16> = rows
            .iter()
            .filter(|row| row.armour)
            .map(|row| row.id)
            .collect();
        accepted.dedup();
        assert_eq!(accepted, [417, 418, 419], "{name}");
        assert!(
            rows.iter()
                .filter(|row| row.armour)
                .all(|row| row.horse_type == 0),
            "{name}: a horse only"
        );
        let chestplate = rows
            .iter()
            .find(|row| row.id == 307 && row.horse_type == 1 && row.chested)
            .expect("an iron chestplate in a donkey's window");
        assert_eq!(chestplate.slots, "2:307:1", "{name}: into the chest");
    }
}
