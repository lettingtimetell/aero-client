//! The client half of Pot Counter (`mc_mods::mods::pot_counter`): how many healing potions the
//! player carries.
//!
//! Window 0's main inventory and hotbar (slots 9..=44) plus the stack on the cursor of an open
//! inventory or chest. Armor, crafting and a chest's own slots do not count. A potion heals when
//! its effects, as its tooltip decodes them, include Instant Health: the effects of its damage
//! value, or the custom effect list a server wrote on it, which replaces them. "Count" decides
//! whether the ones you drink count too.
//!
//! The total is worked out again only after the inventory changed (`refresh_hotbar` marks it)
//! or the settings did, and only while the mod is on. Cost while it is off: one `u64` compare
//! per HUD frame (none while every HUD mod is off) and one `bool` store per inventory change.
//!
//! 1.7.10 mode fills the same window-0 slots from its own packets, and its potions decode the
//! same damage bits, so both versions count alike.

use mc_mods::mods::pot_counter::{self, COUNT, COUNT_SPLASH, ID, INSTANT_HEALTH, POTION_ITEM};
use mc_protocol::ItemStack;
use mc_ui::screens::container::tooltip;

use super::super::{Client, Ui};

/// Window 0's main inventory and hotbar.
const INVENTORY_SLOTS: std::ops::RangeInclusive<usize> = 9..=44;

/// Pot Counter's settings and its last count.
#[derive(Debug, Default)]
pub(crate) struct PotState {
    /// The settings generation last read.
    seen: u64,
    on: bool,
    splash_only: bool,
    /// The inventory changed since the last count.
    pub(crate) dirty: bool,
    count: u32,
}

/// Whether `stack` is a potion of Healing: Instant Health is among its effects as its tooltip
/// decodes them. Without a custom effect list those are the damage value's, read from the
/// memoized table without allocating.
fn heals(stack: &ItemStack) -> bool {
    if stack.item_id != POTION_ITEM {
        return false;
    }
    let custom = stack
        .nbt
        .as_ref()
        .is_some_and(|nbt| nbt.get_list("CustomPotionEffects").is_some());
    if custom {
        tooltip::potion_effects(stack)
            .is_some_and(|effects| effects.iter().any(|effect| effect.id == INSTANT_HEALTH))
    } else {
        mc_data::potion_effects_from_damage_cached(i32::from(stack.damage))
            .iter()
            .any(|effect| effect.id == INSTANT_HEALTH)
    }
}

/// The healing potions across `stacks`, only the splash ones when `splash_only`.
fn count_healing<'a>(
    stacks: impl Iterator<Item = Option<&'a ItemStack>>,
    splash_only: bool,
) -> u32 {
    let mut total = 0_u32;
    for stack in stacks.flatten() {
        if heals(stack) && (!splash_only || pot_counter::is_splash(stack.damage)) {
            total = total.saturating_add(u32::try_from(stack.count).unwrap_or(0));
        }
    }
    total
}

impl Client {
    /// `fill_hud_data`'s Pot Counter step: follow the settings, count again after an inventory
    /// change, and publish the total. One `u64` compare and a `bool` while nothing changed.
    pub(crate) fn pot_counter_fill(&mut self) {
        let generation = self.mods.settings.generation();
        if self.pots.seen != generation {
            self.pots.seen = generation;
            let on = self.mods.settings.enabled(ID);
            let splash_only = self.mods.settings.choice(ID, COUNT) == COUNT_SPLASH;
            if on != self.pots.on || splash_only != self.pots.splash_only {
                self.pots.dirty = true;
            }
            self.pots.on = on;
            self.pots.splash_only = splash_only;
        }
        if !self.pots.on {
            return;
        }
        if self.pots.dirty {
            self.pots.dirty = false;
            let cursor = match &self.ui {
                Ui::Container(screen) => screen.container.cursor(),
                _ => None,
            };
            let slots = INVENTORY_SLOTS.map(|i| self.player_container.slot_stack(i));
            self.pots.count =
                count_healing(slots.chain(std::iter::once(cursor)), self.pots.splash_only);
        }
        self.mods.hud_data.pot_count = self.pots.count;
    }
}

#[cfg(test)]
mod tests {
    use mc_mods::mods::pot_counter::COUNT_ALL;
    use mc_nbt::{Nbt, NbtCompound};
    use mc_protocol::connection::LoginOutcome;
    use mc_protocol::play::{s2c as s2c47, S2CPlay};
    use mc_protocol::v5::{s2c as s2c5, S2CPlay5};
    use mc_render::Camera;
    use mc_version::GameVersion;
    use tokio::sync::mpsc::{Sender, UnboundedReceiver};

    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};
    use crate::net::{NetHandle, ToGame, ToNet};
    use crate::session::{JoinSettings, Session};

    // Damage values as vanilla's creative tabs and brewing make them.
    const SPLASH_HEALING_II: i16 = 16_421;
    const SPLASH_HEALING_I: i16 = 16_389;
    const HEALING_II: i16 = 8_229;
    const HEALING_I: i16 = 8_197;
    const SPLASH_HARMING_II: i16 = 16_428;
    const SPLASH_REGENERATION: i16 = 16_385;
    const SPLASH_POISON: i16 = 16_388;
    const SPLASH_WATER_BREATHING: i16 = 16_397;
    const SPLASH_WATER: i16 = 16_384;
    const AWKWARD: i16 = 16;
    /// Splash Healing II with two bits no potion reads set as well.
    const ODD_SPLASH_HEALING: i16 = SPLASH_HEALING_II | 0x2000 | 0x40;

    fn potion(damage: i16) -> ItemStack {
        ItemStack {
            item_id: POTION_ITEM,
            count: 1,
            damage,
            nbt: None,
        }
    }

    /// A potion with its own effect list, `(id, amplifier)` each.
    fn custom(damage: i16, effects: &[(i8, i8)]) -> ItemStack {
        let list = effects
            .iter()
            .map(|&(id, amplifier)| {
                let mut effect = NbtCompound::new();
                effect.insert("Id", Nbt::Byte(id));
                effect.insert("Amplifier", Nbt::Byte(amplifier));
                effect.insert("Duration", Nbt::Int(1));
                Nbt::Compound(effect)
            })
            .collect();
        let mut root = NbtCompound::new();
        root.insert("CustomPotionEffects", Nbt::list(list));
        ItemStack {
            nbt: Some(root),
            ..potion(damage)
        }
    }

    fn count(stacks: &[Option<ItemStack>], splash_only: bool) -> u32 {
        count_healing(stacks.iter().map(Option::as_ref), splash_only)
    }

    #[test]
    fn healing_is_read_from_the_effects_not_a_list_of_damage_values() {
        for damage in [
            SPLASH_HEALING_II,
            SPLASH_HEALING_I,
            HEALING_II,
            HEALING_I,
            ODD_SPLASH_HEALING,
        ] {
            assert!(heals(&potion(damage)), "{damage}");
        }
        for damage in [
            SPLASH_HARMING_II,
            SPLASH_REGENERATION,
            SPLASH_POISON,
            SPLASH_WATER_BREATHING,
            SPLASH_WATER,
            0,
            AWKWARD,
        ] {
            assert!(!heals(&potion(damage)), "{damage}");
        }
        // Another item with a healing damage value is not a potion.
        let bottle = ItemStack {
            item_id: POTION_ITEM + 1,
            ..potion(SPLASH_HEALING_II)
        };
        assert!(!heals(&bottle));
    }

    #[test]
    fn a_custom_effect_list_replaces_the_damage_values_effects() {
        let instant_health = i8::try_from(INSTANT_HEALTH).unwrap();
        assert!(heals(&custom(SPLASH_WATER, &[(instant_health, 0)])));
        assert!(heals(&custom(0, &[(1, 0), (instant_health, 1)])));
        // Speed only, or nothing at all, on a healing damage value: no healing.
        assert!(!heals(&custom(SPLASH_HEALING_II, &[(1, 0)])));
        assert!(!heals(&custom(SPLASH_HEALING_II, &[])));
        // Splash or not still comes from the damage value.
        let stacks = [
            Some(custom(SPLASH_WATER, &[(instant_health, 0)])),
            Some(custom(0, &[(instant_health, 0)])),
        ];
        assert_eq!(count(&stacks, true), 1);
        assert_eq!(count(&stacks, false), 2);
    }

    #[test]
    fn every_damage_value_agrees_with_the_tooltip() {
        let tooltip_heals = |stack: &ItemStack| {
            tooltip::potion_effects(stack)
                .is_some_and(|effects| effects.iter().any(|effect| effect.id == INSTANT_HEALTH))
        };
        for damage in i16::MIN..=i16::MAX {
            let stack = potion(damage);
            assert_eq!(heals(&stack), tooltip_heals(&stack), "{damage}");
        }
    }

    #[test]
    fn splash_counts_by_default_and_drinkable_only_when_asked() {
        let stacks = [
            Some(potion(SPLASH_HEALING_II)),
            Some(potion(SPLASH_HEALING_I)),
            Some(ItemStack {
                count: 2,
                ..potion(SPLASH_HEALING_II)
            }),
            Some(potion(HEALING_II)),
            Some(potion(HEALING_I)),
            Some(potion(SPLASH_HARMING_II)),
            Some(potion(SPLASH_REGENERATION)),
            Some(potion(SPLASH_WATER)),
            Some(potion(0)),
            // A broken count adds nothing.
            Some(ItemStack {
                count: -3,
                ..potion(SPLASH_HEALING_II)
            }),
            None,
        ];
        assert_eq!(count(&stacks, true), 4);
        assert_eq!(count(&stacks, false), 6);
        assert_eq!(count(&[], true), 0);
        assert_eq!(count(&[None, None], false), 0);
    }

    #[test]
    fn the_ids_are_the_registrys_in_both_versions() {
        let id = mc_data::ItemId(u16::try_from(POTION_ITEM).unwrap());
        assert_eq!(
            mc_data::try_item_props(id).unwrap().name,
            "minecraft:potion"
        );
        let v17 = mc_data::v5::try_item_props_v5(id).unwrap();
        assert_eq!(v17.name, "minecraft:potion");
        let heal = mc_data::potion(INSTANT_HEALTH).unwrap();
        assert_eq!(heal.name, "potion.heal");
        assert!(heal.instant);
        let heal = mc_data::v5::potion_v5(INSTANT_HEALTH).unwrap();
        assert_eq!(heal.name, "potion.heal");
    }

    // ---- with a real client --------------------------------------------------------------

    fn offline_client() -> Option<(Client, tempfile::TempDir)> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
            return None;
        }
        let client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        Some((client, dir))
    }

    #[test]
    fn the_inventory_counts_after_a_change_and_armor_and_crafting_do_not() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        client.mods.settings.set_enabled(ID, true);
        let pot = Some(potion(SPLASH_HEALING_II));
        client.player_container.set_slot_contents(9, pot.clone());
        client.player_container.set_slot_contents(36, pot.clone());
        client
            .player_container
            .set_slot_contents(44, Some(potion(HEALING_II)));
        // The crafting result (0), the crafting grid (1..=4) and armor (5..=8).
        for slot in [0, 1, 4, 5, 8] {
            client.player_container.set_slot_contents(slot, pot.clone());
        }
        client.refresh_hotbar();
        client.fill_hud_data();
        assert_eq!(client.mods.hud_data.pot_count, 2);
        // Not counted again until the inventory changes.
        client.player_container.set_slot_contents(10, pot.clone());
        client.fill_hud_data();
        assert_eq!(client.mods.hud_data.pot_count, 2);
        client.refresh_hotbar();
        client.fill_hud_data();
        assert_eq!(client.mods.hud_data.pot_count, 3);
        // "Splash and drinkable" counts again at once.
        client.mods.settings.set_choice(ID, COUNT, COUNT_ALL);
        client.fill_hud_data();
        assert_eq!(client.mods.hud_data.pot_count, 4);
        // Turned off and on again: the change made meanwhile is counted.
        client.mods.settings.set_enabled(ID, false);
        client.player_container.set_slot_contents(11, pot.clone());
        client.fill_hud_data();
        client.mods.settings.set_enabled(ID, true);
        client.fill_hud_data();
        assert_eq!(client.mods.hud_data.pot_count, 5);
    }

    type Harness = (
        Client,
        tempfile::TempDir,
        Sender<ToGame>,
        UnboundedReceiver<ToNet>,
    );

    /// A client with an offline `version` session that has joined a world. Keep the receiver:
    /// it is where the session's packets go.
    fn joined(version: GameVersion) -> Option<Harness> {
        let (mut client, dir) = offline_client()?;
        let (handle, to_game, to_net) = NetHandle::new_pair();
        client.session = Some(Session::with_version(
            handle,
            JoinSettings::default(),
            version,
        ));
        to_game
            .try_send(ToGame::Connected(LoginOutcome {
                uuid: uuid::Uuid::from_u128(7),
                username: "Dev".to_owned(),
                compression_threshold: None,
                encrypted: false,
            }))
            .expect("room");
        let join = match version {
            GameVersion::V1_7_10 => {
                ToGame::PacketV5(Box::new(S2CPlay5::JoinGame(s2c5::JoinGame {
                    entity_id: 27,
                    hardcore_mode: false,
                    game_mode: 0,
                    dimension: 0,
                    difficulty: 2,
                    max_players: 60,
                    level_type: "flat".to_owned(),
                })))
            }
            GameVersion::V1_8_9 => ToGame::Packet(S2CPlay::JoinGame(s2c47::JoinGame {
                entity_id: 27,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 2,
                max_players: 60,
                level_type: "flat".to_owned(),
                reduced_debug_info: false,
            })),
        };
        to_game.try_send(join).expect("room");
        client.poll_in_place();
        client.drain_v5_before_world(&mut Camera::default());
        assert!(
            client
                .session
                .as_ref()
                .is_some_and(|session| session.phase().is_live()),
            "{version}: joined"
        );
        Some((client, dir, to_game, to_net))
    }

    /// What the server sends: a window's contents, a slot (window -1 slot -1 is the cursor) or
    /// a chest of three rows opening.
    enum Packet {
        Items(u8, Vec<Option<ItemStack>>),
        Slot(i8, i16, Option<ItemStack>),
        Chest(u8),
    }

    /// Deliver `packets` in order through the session's own inbound path and apply them.
    fn deliver(
        client: &mut Client,
        to_game: &Sender<ToGame>,
        version: GameVersion,
        packets: Vec<Packet>,
    ) {
        for packet in packets {
            let v17 = version == GameVersion::V1_7_10;
            let message = match packet {
                Packet::Items(window_id, items) if v17 => {
                    ToGame::PacketV5(Box::new(S2CPlay5::WindowItems(s2c5::WindowItems {
                        window_id,
                        items,
                    })))
                }
                Packet::Items(window_id, items) => {
                    ToGame::Packet(S2CPlay::WindowItems(s2c47::WindowItems {
                        window_id,
                        items,
                    }))
                }
                Packet::Slot(window_id, slot, item) if v17 => {
                    ToGame::PacketV5(Box::new(S2CPlay5::SetSlot(s2c5::SetSlot {
                        window_id,
                        slot,
                        item,
                    })))
                }
                Packet::Slot(window_id, slot, item) => {
                    ToGame::Packet(S2CPlay::SetSlot(s2c47::SetSlot {
                        window_id,
                        slot,
                        item,
                    }))
                }
                Packet::Chest(window_id) if v17 => {
                    ToGame::PacketV5(Box::new(S2CPlay5::OpenWindow(s2c5::OpenWindow {
                        window_id,
                        inventory_type: 0,
                        title: "container.chest".to_owned(),
                        slot_count: 27,
                        use_provided_title: false,
                        entity_id: 0,
                    })))
                }
                Packet::Chest(window_id) => {
                    ToGame::Packet(S2CPlay::OpenWindow(s2c47::OpenWindow {
                        window_id,
                        inventory_type: "minecraft:chest".to_owned(),
                        window_title: r#"{"translate":"container.chest"}"#.to_owned(),
                        slot_count: 27,
                        entity_id: None,
                    }))
                }
            };
            to_game.try_send(message).expect("room");
        }
        client.poll_in_place();
        client.drain_v5_in_world(&mut Camera::default());
    }

    #[test]
    fn both_versions_count_window_zero_and_the_cursor_but_not_a_chests_own_slots() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            let Some((mut client, _dir, to_game, _to_net)) = joined(version) else {
                return;
            };
            client.mods.settings.set_enabled(ID, true);
            let pot = || Some(potion(SPLASH_HEALING_II));
            let mut window_zero = vec![None; 45];
            window_zero[2] = pot();
            window_zero[5] = pot();
            window_zero[9] = pot();
            window_zero[20] = Some(potion(SPLASH_HEALING_I));
            window_zero[40] = pot();
            window_zero[41] = Some(potion(SPLASH_HARMING_II));
            window_zero[42] = Some(potion(HEALING_II));
            deliver(
                &mut client,
                &to_game,
                version,
                vec![Packet::Items(0, window_zero.clone())],
            );
            client.fill_hud_data();
            assert_eq!(client.mods.hud_data.pot_count, 3, "{version}: window 0");
            // A chest full of them: its own slots are not the player's.
            let mut chest = vec![pot(); 27];
            chest.extend(window_zero[9..].iter().cloned());
            deliver(
                &mut client,
                &to_game,
                version,
                vec![Packet::Chest(3), Packet::Items(3, chest)],
            );
            assert!(matches!(client.ui, Ui::Container(_)), "{version}: a chest");
            client.fill_hud_data();
            assert_eq!(client.mods.hud_data.pot_count, 3, "{version}: the chest");
            // One taken onto the cursor is still carried.
            deliver(
                &mut client,
                &to_game,
                version,
                vec![Packet::Slot(3, 0, None), Packet::Slot(-1, -1, pot())],
            );
            client.fill_hud_data();
            assert_eq!(client.mods.hud_data.pot_count, 4, "{version}: the cursor");
            // Another moved into the inventory's first free slot (window 0's slot 10 is the
            // chest's 28), seen at the next tick's convergence of window 0.
            deliver(
                &mut client,
                &to_game,
                version,
                vec![Packet::Slot(3, 1, None), Packet::Slot(3, 28, pot())],
            );
            client.drain_container_clicks();
            client.fill_hud_data();
            assert_eq!(client.mods.hud_data.pot_count, 5, "{version}: a refill");
            // Closing the chest drops what the cursor holds.
            client.show_screen(None);
            client.fill_hud_data();
            assert_eq!(client.mods.hud_data.pot_count, 4, "{version}: closed");
        }
    }
}
