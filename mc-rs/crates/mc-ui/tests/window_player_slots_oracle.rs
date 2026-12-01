//! The player-slot oracle: which slots of each window are the player's own inventory, against the
//! real containers of each game version.
//!
//! Vanilla's containers do not copy the player's items: every container's player slots are the
//! `InventoryPlayer` object window 0 (`ContainerPlayer`) shows, so a window shows them the moment
//! it opens. This client gives each window its own slots and copies window 0's in when a window
//! opens (`Container::sync_player_section_into`). The fixtures come from
//! `tests/javaref/PlayerSlotsRef.java` (`generate-player-slots.ps1`): for every container of the
//! version, its slot count and each `InventoryPlayer` slot with the inventory index it shows.

use std::path::PathBuf;

use mc_protocol::play::s2c;
use mc_ui::screens::container::{container_for_open_window, layouts, v5, Container, ItemStack};
use mc_version::GameVersion;

/// One fixture line: a container, its slot count and its `(slot, inventory index)` pairs.
struct Window {
    name: String,
    slots: usize,
    player: Vec<(usize, usize)>,
}

fn read_windows(name: &str) -> Vec<Window> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/windows")
        .join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.lines()
        .map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            assert_eq!(fields.len(), 3, "{line}");
            let player = fields[2]
                .split(',')
                .map(|pair| {
                    let (slot, index) = pair.split_once(':').expect("slot:index");
                    (slot.parse().unwrap(), index.parse().unwrap())
                })
                .collect();
            Window {
                name: fields[0].to_owned(),
                slots: fields[1].parse().unwrap(),
                player,
            }
        })
        .collect()
}

/// The window `name` as a session of `version` opens it (window 0 for `player`).
fn container(version: GameVersion, name: &str) -> Container {
    if name == "player" {
        return layouts::player_container(0).with_game_version(version);
    }
    let (kind, slot_count, entity_id) = match name {
        "furnace" => ("minecraft:furnace", 3, None),
        "workbench" => ("minecraft:crafting_table", 0, None),
        "enchanting" => ("minecraft:enchanting_table", 0, None),
        "anvil" => ("minecraft:anvil", 0, None),
        "brewing" => ("minecraft:brewing_stand", 4, None),
        "beacon" => ("minecraft:beacon", 1, None),
        "hopper" => ("minecraft:hopper", 5, None),
        "dispenser" => ("minecraft:dispenser", 9, None),
        "horse_2" => ("EntityHorse", 2, Some(42)),
        "horse_17" => ("EntityHorse", 17, Some(42)),
        "merchant" => ("minecraft:villager", 3, None),
        chest => {
            let rows: u8 = chest
                .strip_prefix("chest_")
                .and_then(|rows| rows.parse().ok())
                .unwrap_or_else(|| panic!("no window {chest}"));
            ("minecraft:chest", rows * 9, None)
        }
    };
    let packet = s2c::OpenWindow {
        window_id: 4,
        inventory_type: kind.to_owned(),
        window_title: r#"{"text":""}"#.to_owned(),
        slot_count,
        entity_id,
    };
    match version {
        GameVersion::V1_7_10 => v5::container_for_open_window_v5(&packet),
        GameVersion::V1_8_9 => container_for_open_window(&packet),
    }
    .unwrap_or_else(|| panic!("{version}: a {name} window"))
}

/// The inventory index slot `position` of a player section shows: 27 main slots (9-35), then the
/// 9 hotbar slots (0-8).
fn section_index(position: usize) -> usize {
    if position < 27 {
        9 + position
    } else {
        position - 27
    }
}

fn check(version: GameVersion, name: &str) {
    let windows = read_windows(name);
    // Window 0, six chest sizes, eight blocks, two horses and the villager.
    assert_eq!(windows.len(), 18, "{name}: window 0 and every window type");
    let window_zero = windows
        .iter()
        .find(|window| window.name == "player")
        .expect("window 0");
    // Window 0 with a different stack in each of the 36 inventory slots.
    let mut player = container(version, "player");
    let slot_of_index = |index: usize| {
        window_zero
            .player
            .iter()
            .find_map(|&(slot, shown)| (shown == index).then_some(slot))
            .expect("window 0 shows every inventory slot")
    };
    for index in 0..36 {
        let stack = ItemStack {
            item_id: 264,
            count: index as i32 + 1,
            damage: 0,
            nbt: None,
        };
        player.set_slot_contents(slot_of_index(index), Some(stack));
    }
    for window in &windows {
        let mut opened = container(version, &window.name);
        assert_eq!(
            opened.slots().len(),
            window.slots,
            "{version} {}: slot count",
            window.name
        );
        // The armour slots (inventory 36-39) belong to window 0 alone.
        let main_and_hotbar: Vec<(usize, usize)> = window
            .player
            .iter()
            .copied()
            .filter(|&(_, index)| index < 36)
            .collect();
        let section: Vec<(usize, usize)> = opened
            .player_section()
            .enumerate()
            .map(|(position, slot)| (slot, section_index(position)))
            .collect();
        assert_eq!(
            section, main_and_hotbar,
            "{version} {}: the player section",
            window.name
        );
        player.sync_player_section_into(&mut opened);
        for &(slot, index) in &main_and_hotbar {
            assert_eq!(
                opened.slot_stack(slot),
                player.slot_stack(slot_of_index(index)),
                "{version} {}: slot {slot} shows inventory slot {index}",
                window.name
            );
        }
    }
}

#[test]
fn every_1_8_9_window_shows_window_zeros_inventory_where_vanilla_does() {
    check(GameVersion::V1_8_9, "player_slots_1_8_9.txt");
}

#[test]
fn every_1_7_10_window_shows_window_zeros_inventory_where_vanilla_does() {
    check(GameVersion::V1_7_10, "player_slots_1_7_10.txt");
}
