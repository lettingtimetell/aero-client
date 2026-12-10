//! The client half of the `particles` mod.
//!
//! The mod acts in three places, all configured from here when the settings generation moves:
//!
//! * the per-group amount and size table on the particle system
//!   ([`mc_render::particle::ParticleSystem::set_tuning`]), which every spawn path consults
//!   (`mc_render::particle::tuning`), and "Use particle physics" on the same system;
//! * the extra crit and sharpness emitters of hits you land, on the session
//!   (`Session::hit_particles`, asked once per attack in `attack_entity_with_knockback`);
//! * "Hide your potion swirls", applied in `Client::tick` where the local player's swirl
//!   colour is computed ([`Client::m6_own_swirl_colour`]).
//!
//! The first applies whether the mod is on or off (the list works from Video Settings without
//! it); the switch turns on the other two, the PvP extras: crits and sharpness above 100% on
//! hits you land, "Always show crits", "Always show sharpness" and "Hide your potion swirls".
//! See "The switch" in `mc_mods::mods::particles`.
//!
//! It also keeps the menu's group picker and its two sliders in step with the hidden per-group
//! `table` option (see `mc_mods::mods::particles`), and lists every group under the mod's
//! settings ("All particles"): its amount as a badge that steps through [`PRESETS`], and a
//! button that switches it off and back on.
//!
//! A tick or frame costs one `u64` compare here. With the list at its defaults the particle
//! system keeps no table (one `Option` test per spawn attempt, vanilla's own branch), and with
//! the mod off an attack costs one `bool` test.

use std::fmt::Write as _;

use mc_mods::mods::particles::{self as catalog, GroupPercent, GROUP_COUNT};
use mc_mods::{ModEvent, RowButton, RowIcon};
use mc_render::particle::tuning::{GroupTuning, HitConfig, ParticleGroup};

use super::super::Client;

/// The settings-file id of the mod.
const MOD_ID: &str = "particles";

// The menu's table and the particle system's groups are the same ones, in the same order.
const _: () = assert!(GROUP_COUNT == ParticleGroup::COUNT);

/// The amounts (percent) the "All particles" badge steps through: a left click goes to the next
/// one up, a right click to the next one down. The Amount slider still sets any 25% step.
const PRESETS: [u16; 10] = [0, 25, 50, 75, 100, 150, 200, 300, 500, 1000];

/// The heading over the list.
const LIST_TITLE: &str = "All particles";

/// The one button of a list row: switch the group off, or back on.
const ACTION_TOGGLE: u8 = 0;

/// What the client last read from the settings and pushed into the particle system.
#[derive(Debug)]
pub(crate) struct M6State {
    /// The settings generation last read. 0 = never (the store's generation starts at 1).
    seen: u64,
    /// The mod's on/off switch.
    enabled: bool,
    /// "Hide your potion swirls".
    hide_own_swirls: bool,
    /// What every session's hit emitters are set to ([`HitConfig::VANILLA`] while off).
    hits: HitConfig,
    /// The group whose row the two sliders show. `None` before the first read.
    shown_group: Option<usize>,
    /// Every group's values in whole percent (the parsed `table` option).
    table: [GroupPercent; GROUP_COUNT],
    /// Reused buffer for writing the `table` option.
    text: String,
    /// Per group, the amount the list's on/off button switches back to: what the group had when
    /// it was switched off there (this run only), else its default.
    restore: [u16; GROUP_COUNT],
}

impl Default for M6State {
    fn default() -> Self {
        M6State {
            seen: 0,
            enabled: false,
            hide_own_swirls: false,
            hits: HitConfig::VANILLA,
            shown_group: None,
            table: catalog::DEFAULT_TABLE,
            text: String::new(),
            restore: catalog::DEFAULT_TABLE.map(|group| group.amount),
        }
    }
}

/// The amount after `amount` in [`PRESETS`] going up (`forward`) or down; the ends stay put.
fn step_amount(amount: u16, forward: bool) -> u16 {
    if forward {
        PRESETS
            .iter()
            .copied()
            .find(|&p| p > amount)
            .unwrap_or(amount)
    } else {
        PRESETS
            .iter()
            .rev()
            .copied()
            .find(|&p| p < amount)
            .unwrap_or(amount)
    }
}

/// A list row's badge: the amount, `Off` at zero, and the size when it is not 100%. Crits and
/// sharpness above 100% are a PvP extra: with `extras_off` (the mod off) the badge says what
/// shows now and what the switch adds, as `100% (200% with the mod on)`.
fn write_badge(out: &mut String, group: GroupPercent, extras_off: bool) {
    if group.amount == 0 {
        out.push_str("Off");
    } else if extras_off && group.amount > 100 {
        let _ = write!(out, "100% ({}% with the mod on)", group.amount);
    } else {
        let _ = write!(out, "{}%", group.amount);
    }
    if group.size != 100 {
        let _ = write!(out, ", size {}%", group.size);
    }
}

/// A whole-percent menu value as a multiplier (`100` is `1.0`).
fn multiplier(percent: u16) -> f32 {
    f32::from(percent) / 100.0
}

/// The particle system's per-group table for these menu values.
fn tuning_groups(table: &[GroupPercent; GROUP_COUNT]) -> [GroupTuning; ParticleGroup::COUNT] {
    std::array::from_fn(|i| GroupTuning {
        amount: multiplier(table[i].amount),
        size: multiplier(table[i].size),
    })
}

impl Client {
    /// The particles mod's frame hook: this frame's clicks on the "All
    /// particles" list (an empty-`Vec` test without any), then [`Client::m6_sync`]. The tick
    /// hook only syncs, so a click is never acted on twice.
    pub(crate) fn m6_frame(&mut self) {
        if !self.mods.events.is_empty() {
            self.m6_row_events();
        }
        self.m6_sync();
    }

    /// The particles mod's hook and (through [`Client::m6_frame`])
    ///
    /// Off: one `u64` compare. On: that compare plus one small compare, because a reconnect
    /// builds a new session whose hit emitters start at vanilla.
    pub(crate) fn m6_sync(&mut self) {
        if self.m6.seen != self.mods.settings.generation() {
            self.m6_refresh();
        }
        if !self.m6.enabled {
            return;
        }
        if let Some(session) = self.session.as_mut() {
            if session.hit_particles.config() != self.m6.hits {
                session.hit_particles.set_config(self.m6.hits);
            }
        }
    }

    /// The particle system was replaced by a copy (a replay seek restored a checkpoint, which
    /// holds the particles mod's table as it was then): read the settings again at the next
    /// sync, so the copy gets the current table.
    pub(crate) fn m6_invalidate(&mut self) {
        self.m6.seen = 0;
    }

    /// The local player's potion-swirl colour for this tick, or `0` (no
    /// swirl attempt at all) while "Hide your potion swirls" applies: the mod on, the option on,
    /// and the camera in first person. F5 and other players' swirls are untouched.
    pub(crate) fn m6_own_swirl_colour(&self, colour: i32) -> i32 {
        if self.m6.enabled && self.m6.hide_own_swirls && self.third_person_view == 0 {
            0
        } else {
            colour
        }
    }

    /// Read the settings after any change and push them into the particle system and the
    /// session.
    fn m6_refresh(&mut self) {
        self.m6_bind_picker();
        let settings = &self.mods.settings;
        let enabled = settings.enabled(MOD_ID);
        self.m6.enabled = enabled;
        self.m6.hide_own_swirls = settings.bool(MOD_ID, "hide_own_swirls");
        let table = &self.m6.table;
        self.m6.hits = if enabled {
            HitConfig {
                crit: multiplier(table[ParticleGroup::Crit.index()].amount),
                sharp: multiplier(table[ParticleGroup::Sharp.index()].amount),
                always_crit: settings.bool(MOD_ID, "always_crit"),
                always_sharp: settings.bool(MOD_ID, "always_sharp"),
            }
        } else {
            HitConfig::VANILLA
        };
        // The list applies with the mod on or off. `set_tuning` keeps no table while the values
        // change nothing at the funnel (the defaults: crits and sharpness above 100% only add
        // emitters per hit you land, through `hits` above), so every spawn path stays on
        // vanilla's own branch.
        self.particles
            .set_tuning(Some(tuning_groups(&self.m6.table)));
        // "Use particle physics" applies with the mod on or off too.
        // On (the default) is vanilla's collisions.
        self.particles
            .set_physics(settings.bool(MOD_ID, catalog::PHYSICS));
        if let Some(session) = self.session.as_mut() {
            session.hit_particles.set_config(self.m6.hits);
        }
        // The picker binding may have written options; the next call is a plain compare again.
        self.m6.seen = self.mods.settings.generation();
    }

    /// Keep the menu's group picker, its two sliders and the per-group `table` in step. Runs on
    /// every settings change, with the mod on or off, so the menu always shows the picked
    /// group's values:
    ///
    /// * another group was picked: load its row into the sliders;
    /// * otherwise, when the sliders differ from the picked group's row (a slider moved, or on
    ///   the first read the sliders were saved after the table), write them into the row.
    ///
    /// Compared in whole percent, so float noise never rewrites anything.
    fn m6_bind_picker(&mut self) {
        let settings = &mut self.mods.settings;
        let group = settings.choice(MOD_ID, "group").min(GROUP_COUNT - 1);
        self.m6.table = catalog::parse_table(settings.text(MOD_ID, "table"));
        let picked_another = self.m6.shown_group.is_some_and(|shown| shown != group);
        self.m6.shown_group = Some(group);
        if picked_another {
            let row = self.m6.table[group];
            settings.set_f32(MOD_ID, "amount", f32::from(row.amount));
            settings.set_f32(MOD_ID, "size", f32::from(row.size));
            return;
        }
        let sliders = GroupPercent::from_sliders(
            settings.f32(MOD_ID, "amount"),
            settings.f32(MOD_ID, "size"),
        );
        if sliders != self.m6.table[group] {
            self.m6.table[group] = sliders;
            catalog::write_table(&self.m6.table, &mut self.m6.text);
            settings.set_text(MOD_ID, "table", &self.m6.text);
        }
    }

    /// Video Settings' "Particle Settings..." button: the mod menu over Video Settings (closing
    /// it goes back there), at the Particles mod in its home list.
    pub(crate) fn open_particle_settings(&mut self, now: std::time::Instant) {
        use mc_ui::screens::modmenu::{MenuPlace, View};
        let Some(index) = self.mods.settings.index_of(MOD_ID) else {
            return;
        };
        let view = mc_mods::menu_layout::CATEGORIES
            .iter()
            .position(|category| category.lists(MOD_ID))
            .and_then(|i| u8::try_from(i).ok())
            .map_or(View::AllMods, View::Category);
        self.mods.menu_place = Some(MenuPlace {
            view,
            selected: Some(index),
        });
        self.open_mod_menu_over(now);
    }

    /// The Particles mod's dynamic rows (`fill_menu_rows_at`): the "All particles" list, one
    /// row per group in menu order (the row key is the group's index), each with its amount as
    /// a stepping badge and an on/off button. A hidden group's row is greyed out. The list
    /// applies with the mod on or off; only the crits' and sharpness' amounts above 100% wait
    /// for the switch, and their badges say so while it is off.
    pub(crate) fn fill_particle_rows(&mut self, index: usize) {
        let settings = &self.mods.settings;
        let table = catalog::parse_table(settings.text(MOD_ID, "table"));
        let extras_off = !settings.enabled(MOD_ID);
        let Some(rows) = self.mods.rows.get_mut(index) else {
            return;
        };
        rows.begin();
        rows.set_title(LIST_TITLE);
        let hit_groups = [ParticleGroup::Crit.index(), ParticleGroup::Sharp.index()];
        for (i, (label, group)) in catalog::GROUP_LABELS.iter().zip(table).enumerate() {
            let row = rows.push(i as u64);
            row.label.push_str(label);
            write_badge(&mut row.badge, group, extras_off && hit_groups.contains(&i));
            row.cycle = true;
            let icon = if group.amount == 0 {
                RowIcon::EyeOff
            } else {
                RowIcon::Eye
            };
            row.buttons = [Some(RowButton::Icon(icon)), None];
            row.muted = group.amount == 0;
        }
    }

    /// This frame's clicks on the "All particles" list: a badge steps the group's amount through
    /// [`PRESETS`], the button switches the group off or back on. The table is written at once;
    /// when the group is the one the sliders show, the Amount slider moves with it (else the
    /// picker binding would write the old slider value back).
    fn m6_row_events(&mut self) {
        let mut changed = false;
        let mut table = catalog::parse_table(self.mods.settings.text(MOD_ID, "table"));
        for event in self.mods.events_for(MOD_ID) {
            let (row, amount) = match *event {
                ModEvent::RowCycle { row, forward, .. } => {
                    let Some(group) = table.get(row as usize) else {
                        continue;
                    };
                    (row as usize, step_amount(group.amount, forward))
                }
                ModEvent::RowAction {
                    row,
                    action: ACTION_TOGGLE,
                    ..
                } => {
                    let Some(group) = table.get(row as usize) else {
                        continue;
                    };
                    let row = row as usize;
                    if group.amount == 0 {
                        (row, self.m6.restore[row].max(PRESETS[1]))
                    } else {
                        self.m6.restore[row] = group.amount;
                        (row, 0)
                    }
                }
                _ => continue,
            };
            table[row].amount = amount;
            changed = true;
        }
        if !changed {
            return;
        }
        catalog::write_table(&table, &mut self.m6.text);
        let settings = &mut self.mods.settings;
        settings.set_text(MOD_ID, "table", &self.m6.text);
        let picked = settings.choice(MOD_ID, "group").min(GROUP_COUNT - 1);
        let amount = f32::from(table[picked].amount);
        if settings.f32(MOD_ID, "amount") != amount {
            settings.set_f32(MOD_ID, "amount", amount);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};
    use crate::session::{JoinSettings, Session};

    /// A headless client over the real assets, its game dir a temp dir (so the mod settings
    /// file can never land in the user's `mc-rs`). `None` without the vanilla jar.
    fn headless_client() -> Option<(Client, tempfile::TempDir)> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout");
            return None;
        }
        let client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        Some((client, dir))
    }

    /// A session with no socket behind it; the channel ends must stay alive with it.
    fn new_session() -> (Session, impl Sized) {
        let (handle, to_game, to_net) = crate::net::channel::NetHandle::new_pair();
        (
            Session::new(handle, JoinSettings::default()),
            (to_game, to_net),
        )
    }

    /// A session that has received `JoinGame` (so it has a local player to tick).
    fn joined_session() -> (Session, impl Sized) {
        let (handle, to_game, to_net) = crate::net::channel::NetHandle::new_pair();
        let mut session = Session::new(handle, JoinSettings::default());
        let join = mc_protocol::play::s2c::JoinGame {
            entity_id: 3,
            hardcore_mode: false,
            game_mode: 0,
            dimension: 0,
            difficulty: 2,
            max_players: 20,
            level_type: "default".into(),
            reduced_debug_info: false,
        };
        to_game
            .try_send(crate::net::ToGame::Packet(
                mc_protocol::play::S2CPlay::JoinGame(join),
            ))
            .expect("join channel");
        assert!(session
            .poll_all()
            .iter()
            .any(|event| matches!(event, crate::sync::ClientEvent::JoinedGame(_))));
        (session, (to_game, to_net))
    }

    /// Whether the local player's potion swirl spawns within `ticks` real client ticks.
    fn own_swirl_within(client: &mut Client, ticks: usize) -> bool {
        client.particles.clear();
        for _ in 0..ticks {
            client.tick(&mc_physics::state::MoveInput::default());
            let spell = |p: &mc_render::particle::Particle| {
                matches!(p.kind, mc_render::particle::ParticleKind::Spell { .. })
            };
            if client.particles.particles().iter().any(spell) {
                return true;
            }
        }
        false
    }

    /// Through the live `Client::tick` (its `<<MOD-M6:tick>>` sync and the own-swirls hook): the
    /// local player's swirl is hidden in first person while the mod and the option are on, and
    /// kept in F5, with the option off and with the mod off.
    #[test]
    fn own_potion_swirls_hide_in_first_person_through_the_live_tick() {
        let Some((mut client, _dir)) = headless_client() else {
            return;
        };
        let (session, _channels) = joined_session();
        client.session = Some(session);
        client.ui = crate::app::driver::Ui::InGame;
        client.particles = mc_render::particle::ParticleSystem::with_seed(0);
        // Speed, with particles: a visible swirl attempt every tick (a coin flip each).
        let speed = crate::app::driver::TrackedEffect::from_packet(0, 2_000, true);
        client.active_effects.insert(1, speed);

        assert!(
            own_swirl_within(&mut client, 64),
            "mod off: vanilla's own swirl"
        );
        client.mods.settings.set_enabled(MOD_ID, true);
        assert!(!own_swirl_within(&mut client, 64), "hidden in first person");
        client.third_person_view = 1;
        assert!(own_swirl_within(&mut client, 64), "kept in F5");
        client.third_person_view = 0;
        client
            .mods
            .settings
            .set_bool(MOD_ID, "hide_own_swirls", false);
        assert!(
            own_swirl_within(&mut client, 64),
            "the option off keeps them"
        );
        client
            .mods
            .settings
            .set_bool(MOD_ID, "hide_own_swirls", true);
        assert!(!own_swirl_within(&mut client, 64));
        client.mods.settings.set_enabled(MOD_ID, false);
        assert!(own_swirl_within(&mut client, 64), "mod off again");
    }

    fn hits(client: &Client) -> HitConfig {
        client
            .session
            .as_ref()
            .expect("a session")
            .hit_particles
            .config()
    }

    #[test]
    fn settings_reach_the_particle_system_the_session_and_the_menu_picker() {
        let Some((mut client, _dir)) = headless_client() else {
            return;
        };
        let (session, _first) = new_session();
        client.session = Some(session);
        let colour = 0x0012_3456;

        // Off (the default): no table, vanilla hits, own swirls kept.
        client.m6_sync();
        assert!(client.particles.tuning().is_none());
        assert_eq!(hits(&client), HitConfig::VANILLA);
        assert_eq!(client.m6_own_swirl_colour(colour), colour);

        // On at the defaults: still no funnel table (crits and sharpness above 100% are
        // emitters per hit), 2x hits with always-sharpness, own swirls hidden in first person.
        client.mods.settings.set_enabled(MOD_ID, true);
        client.m6_sync();
        assert!(client.particles.tuning().is_none());
        let defaults = HitConfig {
            crit: 2.0,
            sharp: 2.0,
            always_crit: false,
            always_sharp: true,
        };
        assert_eq!(hits(&client), defaults);
        assert_eq!(client.m6_own_swirl_colour(colour), 0);
        client.third_person_view = 1;
        assert_eq!(client.m6_own_swirl_colour(colour), colour, "F5 keeps them");
        client.third_person_view = 0;

        // A reconnect builds a fresh session with vanilla hits; the next sync configures it.
        let (session, _second) = new_session();
        client.session = Some(session);
        assert_eq!(hits(&client), HitConfig::VANILLA);
        client.m6_sync();
        assert_eq!(hits(&client), defaults);

        // Pick "Lava": the sliders load its row.
        let settings = |client: &Client| {
            let s = &client.mods.settings;
            (s.f32(MOD_ID, "amount"), s.f32(MOD_ID, "size"))
        };
        client
            .mods
            .settings
            .set_choice(MOD_ID, "group", ParticleGroup::Lava.index());
        client.m6_sync();
        assert_eq!(settings(&client), (100.0, 100.0));
        // Move both sliders: the row and the particle system's table follow.
        client.mods.settings.set_f32(MOD_ID, "amount", 300.0);
        client.mods.settings.set_f32(MOD_ID, "size", 150.0);
        client.m6_sync();
        let table = client.mods.settings.text(MOD_ID, "table").to_owned();
        assert!(table.contains("lava=300/150"), "{table}");
        let lava = client
            .particles
            .tuning()
            .expect("a table")
            .group(ParticleGroup::Lava);
        assert_eq!(
            lava,
            GroupTuning {
                amount: 3.0,
                size: 1.5
            }
        );
        // Back to "Crits": its row returns, and Lava keeps its values.
        client
            .mods
            .settings
            .set_choice(MOD_ID, "group", ParticleGroup::Crit.index());
        client.m6_sync();
        assert_eq!(settings(&client), (200.0, 100.0));
        assert!(client
            .mods
            .settings
            .text(MOD_ID, "table")
            .contains("lava=300/150"));
        // Crits at 400% become four emitters per hit.
        client.mods.settings.set_f32(MOD_ID, "amount", 400.0);
        client.m6_sync();
        assert_eq!(hits(&client).crit, 4.0);
        // Settled: a sync writes nothing more.
        let generation = client.mods.settings.generation();
        client.m6_sync();
        client.m6_sync();
        assert_eq!(client.mods.settings.generation(), generation);

        // Off again: the PvP extras stop (vanilla hits, own swirls kept) and the list keeps
        // applying, with every value kept.
        client.mods.settings.set_enabled(MOD_ID, false);
        client.m6_sync();
        let lava = client
            .particles
            .tuning()
            .expect("the list applies with the mod off")
            .group(ParticleGroup::Lava);
        assert_eq!(
            lava,
            GroupTuning {
                amount: 3.0,
                size: 1.5
            }
        );
        assert_eq!(hits(&client), HitConfig::VANILLA);
        assert!(!client
            .session
            .as_ref()
            .expect("a session")
            .hit_particles
            .is_active());
        assert_eq!(client.m6_own_swirl_colour(colour), colour);
        assert!(client
            .mods
            .settings
            .text(MOD_ID, "table")
            .contains("lava=300/150"));
        assert!(client
            .mods
            .settings
            .text(MOD_ID, "table")
            .contains("crit=400/100"));
    }

    /// "Use particle physics" reaches the particle system with the mod on or off; the
    /// default (on) keeps vanilla's collisions.
    #[test]
    fn particle_physics_applies_with_the_mod_on_or_off() {
        let Some((mut client, _dir)) = headless_client() else {
            return;
        };
        client.m6_sync();
        assert!(client.particles.physics(), "the default is vanilla");
        client
            .mods
            .settings
            .set_bool(MOD_ID, catalog::PHYSICS, false);
        client.m6_sync();
        assert!(!client.particles.physics(), "switched off, the mod off");
        client.mods.settings.set_enabled(MOD_ID, true);
        client.m6_sync();
        assert!(!client.particles.physics(), "the mod on changes nothing");
        client.mods.settings.set_enabled(MOD_ID, false);
        client.m6_sync();
        assert!(!client.particles.physics(), "nor the mod off again");
        client
            .mods
            .settings
            .set_bool(MOD_ID, catalog::PHYSICS, true);
        client.m6_sync();
        assert!(client.particles.physics());
    }

    /// Picks a group the tests' tables leave alone, so the picker's sliders (which mirror the
    /// picked group) never write over a table a test sets as text. Synced first: on the first
    /// read the sliders count as newer than the table.
    fn pick_lava(client: &mut Client) {
        client.m6_sync();
        client
            .mods
            .settings
            .set_choice(MOD_ID, "group", ParticleGroup::Lava.index());
        client.m6_sync();
        assert_eq!(
            client.mods.settings.text(MOD_ID, "table"),
            catalog::DEFAULT_TABLE_TEXT
        );
    }

    /// Every case of the switch and the list: the list (amounts and sizes) applies whether the
    /// mod is on or off, and the switch adds only the PvP extras: crits and sharpness above
    /// 100% on hits you land, "Always show sharpness" and "Hide your potion swirls".
    #[test]
    fn the_list_applies_with_the_mod_on_or_off_and_the_switch_adds_the_pvp_extras() {
        let Some((mut client, _dir)) = headless_client() else {
            return;
        };
        let (session, _channels) = new_session();
        client.session = Some(session);
        pick_lava(&mut client);
        let colour = 0x0012_3456;
        let changed = "crit=400/100,sharp=200/100,swirl=675/215,splash=100/100,lava=100/100,\
                       block=100/100,explosion=100/100,rain=0/100";
        let pvp = HitConfig {
            crit: 2.0,
            sharp: 2.0,
            always_crit: false,
            always_sharp: true,
        };
        for (on, list_changed) in [(false, false), (false, true), (true, false), (true, true)] {
            let case = format!("mod on: {on}, list changed: {list_changed}");
            client.mods.settings.set_enabled(MOD_ID, on);
            let table = if list_changed {
                changed
            } else {
                catalog::DEFAULT_TABLE_TEXT
            };
            client.mods.settings.set_text(MOD_ID, "table", table);
            client.m6_sync();
            assert_eq!(client.mods.settings.text(MOD_ID, "table"), table, "{case}");

            // The list, either way.
            match client.particles.tuning() {
                None => assert!(!list_changed, "{case}: the changed list must apply"),
                Some(tuning) => {
                    assert!(list_changed, "{case}: no table at the defaults");
                    assert!(tuning.hides(ParticleGroup::Rain), "{case}");
                    assert_eq!(
                        tuning.group(ParticleGroup::Swirl),
                        GroupTuning {
                            amount: 6.75,
                            size: 2.15
                        },
                        "{case}"
                    );
                    assert_eq!(
                        tuning.group(ParticleGroup::Crit).amount,
                        1.0,
                        "{case}: crits above 100% are emitters per hit, not more at the funnel"
                    );
                }
            }
            // The PvP extras, only with the switch on.
            let expected_hits = match (on, list_changed) {
                (false, _) => HitConfig::VANILLA,
                (true, false) => pvp,
                (true, true) => HitConfig { crit: 4.0, ..pvp },
            };
            assert_eq!(hits(&client), expected_hits, "{case}");
            let own_swirl = if on { 0 } else { colour };
            assert_eq!(
                client.m6_own_swirl_colour(colour),
                own_swirl,
                "{case}: Hide your potion swirls"
            );
            assert!(client.particles.physics(), "{case}");
        }
        // Every group at 100%, crits and sharpness too, with the mod off: no table either.
        client.mods.settings.set_enabled(MOD_ID, false);
        client
            .mods
            .settings
            .set_text(MOD_ID, "table", "crit=100/100,sharp=100/100");
        client.m6_sync();
        assert!(client.particles.tuning().is_none());
        assert_eq!(hits(&client), HitConfig::VANILLA);
    }

    /// One burst of every particle type through the server packet path (an exact one and a
    /// scattered one each), then eight ticks: what a particle system made, what is left, and its
    /// next RNG draw.
    fn every_type_burst(
        sys: &mut mc_render::particle::ParticleSystem,
    ) -> (
        Vec<mc_render::particle::Particle>,
        Vec<mc_render::particle::Particle>,
        i64,
    ) {
        use mc_math::{DVec3, Vec3};
        use mc_render::particle::packet::apply;
        use mc_render::particle::{IconLookup, ParticleIcon, S2APacketParticles};
        const ICON: ParticleIcon = ParticleIcon {
            min_u: 0.0,
            max_u: 0.5,
            min_v: 0.0,
            max_v: 0.5,
        };
        struct Icons;
        impl IconLookup for Icons {
            fn block_icon(&self, _state: mc_data::BlockState) -> Option<ParticleIcon> {
                Some(ICON)
            }
            fn item_icon(&self, _item: i32, _damage: i32) -> Option<ParticleIcon> {
                Some(ICON)
            }
        }
        let world = mc_world::World::new();
        // The camera a few blocks away, well inside vanilla's 16-block spawn range.
        let at = DVec3::new(1.5, 64.0, -2.5);
        let camera = DVec3::new(-1.0, 65.0, 0.5);
        for particle_id in 0..42 {
            for count in [0, 12] {
                let packet = S2APacketParticles {
                    particle_id,
                    long_distance: false,
                    pos: at,
                    offset: Vec3::new(0.5, 0.5, 0.5),
                    speed: 0.1,
                    count,
                    args: vec![1, 0],
                };
                apply(sys, &world, camera, &packet, &Icons);
            }
        }
        let spawned = sys.particles().to_vec();
        for _ in 0..8 {
            sys.tick(&world);
        }
        (spawned, sys.particles().to_vec(), sys.rng_mut().next_i64())
    }

    /// With the mod off and the list at its defaults (or every group at 100%), the particle
    /// system the client sets up keeps no table, so every spawn path runs vanilla's own branch:
    /// it makes exactly what an untouched one does, RNG draws included. A changed list does
    /// change it (the control).
    #[test]
    fn with_the_mod_off_and_the_list_at_its_defaults_spawning_is_untouched() {
        let Some((mut client, _dir)) = headless_client() else {
            return;
        };
        pick_lava(&mut client);
        let seed = 0x5EED;
        let mut reference = mc_render::particle::ParticleSystem::with_seed(seed);
        let expected = every_type_burst(&mut reference);
        assert!(expected.0.len() > 100, "the burst must spawn plenty");
        assert!(!expected.1.is_empty(), "and leave some after the ticks");
        let configure = |client: &mut Client, table: &str| {
            client.mods.settings.set_text(MOD_ID, "table", table);
            client.particles = mc_render::particle::ParticleSystem::with_seed(seed);
            client.m6_invalidate();
            client.m6_sync();
        };
        for table in [catalog::DEFAULT_TABLE_TEXT, "crit=100/100,sharp=100/100"] {
            configure(&mut client, table);
            assert!(!client.mods.settings.enabled(MOD_ID));
            assert!(client.particles.tuning().is_none(), "{table}");
            assert!(client.particles.physics(), "{table}");
            assert_eq!(every_type_burst(&mut client.particles), expected, "{table}");
        }
        configure(&mut client, "rain=0/100,smoke=50/100");
        assert!(client.particles.tuning().is_some());
        assert_ne!(every_type_burst(&mut client.particles).0, expected.0);
    }

    #[test]
    fn the_menu_table_and_the_particle_groups_share_keys_and_order() {
        for (i, group) in ParticleGroup::ALL.iter().enumerate() {
            assert_eq!(catalog::GROUP_KEYS[i], group.key(), "group {i}");
        }
    }

    /// Push one menu event and run the frame hook, as a click in the open menu does.
    fn click(client: &mut Client, event: ModEvent) {
        client.mods.events.push(event);
        client.m6_frame();
        client.mods.events.clear();
    }

    fn table_text(client: &Client) -> String {
        client.mods.settings.text(MOD_ID, "table").to_owned()
    }

    /// The "All particles" list: one row per group with its amount; the on/off button and the
    /// stepping badge write the table, the particle system follows, and the Amount slider of
    /// the picked group moves with its row.
    #[test]
    fn the_all_particles_list_switches_and_steps_every_group() {
        let Some((mut client, _dir)) = headless_client() else {
            return;
        };
        client.mods.settings.set_enabled(MOD_ID, true);
        client.m6_frame();
        let index = client.mods.settings.index_of(MOD_ID).expect("the mod");
        client.fill_menu_rows_at(index);
        let rows = &client.mods.rows[index];
        assert_eq!(rows.title(), Some(LIST_TITLE));
        let labels: Vec<&str> = rows.rows().iter().map(|row| row.label.as_str()).collect();
        assert_eq!(labels, catalog::GROUP_LABELS);
        assert_eq!(rows.rows()[0].badge, "200%");
        let rain = ParticleGroup::Rain.index();
        assert_eq!(rows.rows()[rain].badge, "100%");
        assert!(!rows.rows()[rain].muted);

        // Off: the table names it, the particle system hides it, the row is greyed out.
        let toggle = |row: usize| ModEvent::RowAction {
            mod_id: MOD_ID,
            row: row as u64,
            action: ACTION_TOGGLE,
        };
        click(&mut client, toggle(rain));
        assert!(
            table_text(&client).contains(",rain=0/100,"),
            "{}",
            table_text(&client)
        );
        assert!(client
            .particles
            .tuning()
            .is_some_and(|tuning| tuning.hides(ParticleGroup::Rain)));
        client.fill_menu_rows_at(index);
        let row = &client.mods.rows[index].rows()[rain];
        assert!(row.muted);
        assert_eq!(row.badge, "Off");
        // On again, at what it had: the defaults, so no funnel table and the default text.
        click(&mut client, toggle(rain));
        assert!(client.particles.tuning().is_none());
        assert_eq!(table_text(&client), catalog::DEFAULT_TABLE_TEXT);

        // The badge steps through the presets: up from 100% is 150%, then down to 75%.
        let lava = ParticleGroup::Lava.index();
        let step = |forward| ModEvent::RowCycle {
            mod_id: MOD_ID,
            row: lava as u64,
            forward,
        };
        click(&mut client, step(true));
        assert!(table_text(&client).contains("lava=150/100"));
        click(&mut client, step(false));
        click(&mut client, step(false));
        assert!(table_text(&client).contains("lava=75/100"));
        // The ends stay put.
        assert_eq!(step_amount(1000, true), 1000);
        assert_eq!(step_amount(0, false), 0);
        assert_eq!(step_amount(125, true), 150);
        assert_eq!(step_amount(125, false), 100);

        // Crits are the picked group: their Amount slider follows the list, and the picker
        // binding keeps the row.
        click(&mut client, toggle(ParticleGroup::Crit.index()));
        assert_eq!(client.mods.settings.f32(MOD_ID, "amount"), 0.0);
        client.m6_sync();
        assert!(table_text(&client).starts_with("crit=0/100,"));
        click(&mut client, toggle(ParticleGroup::Crit.index()));
        assert_eq!(client.mods.settings.f32(MOD_ID, "amount"), 200.0);
        assert!(table_text(&client).starts_with("crit=200/100,"));
        // A row key past the groups is ignored.
        let before = client.mods.settings.generation();
        click(&mut client, toggle(GROUP_COUNT));
        assert_eq!(client.mods.settings.generation(), before);
    }

    /// The list works with the mod off: its clicks reach the particle system all the same. The
    /// crits' and sharpness' badges say what waits for the switch (their amounts above 100%,
    /// which are emitters per hit you land).
    #[test]
    fn the_list_works_with_the_mod_off_and_says_what_waits_for_the_switch() {
        let Some((mut client, _dir)) = headless_client() else {
            return;
        };
        client.m6_frame();
        assert!(!client.mods.settings.enabled(MOD_ID), "off by default");
        let index = client.mods.settings.index_of(MOD_ID).expect("the mod");
        let badges = |client: &mut Client| -> Vec<String> {
            client.fill_menu_rows_at(index);
            let rows = client.mods.rows[index].rows();
            rows.iter().map(|row| row.badge.clone()).collect()
        };
        let (crit, sharp) = (ParticleGroup::Crit.index(), ParticleGroup::Sharp.index());
        let rain = ParticleGroup::Rain.index();
        let off = badges(&mut client);
        assert_eq!(off[crit], "100% (200% with the mod on)");
        assert_eq!(off[sharp], "100% (200% with the mod on)");
        assert_eq!(off[rain], "100%");

        // Rain switched off from the list, the mod still off: hidden.
        click(
            &mut client,
            ModEvent::RowAction {
                mod_id: MOD_ID,
                row: rain as u64,
                action: ACTION_TOGGLE,
            },
        );
        assert!(client
            .particles
            .tuning()
            .is_some_and(|tuning| tuning.hides(ParticleGroup::Rain)));
        assert_eq!(badges(&mut client)[rain], "Off");

        // Crits stepped down: the badge shows what applies.
        let step_down = ModEvent::RowCycle {
            mod_id: MOD_ID,
            row: crit as u64,
            forward: false,
        };
        click(&mut client, step_down);
        assert_eq!(badges(&mut client)[crit], "100% (150% with the mod on)");
        click(&mut client, step_down);
        assert_eq!(badges(&mut client)[crit], "100%");
        click(&mut client, step_down);
        assert_eq!(badges(&mut client)[crit], "75%");
        let tuning = client.particles.tuning().expect("a table");
        assert_eq!(tuning.group(ParticleGroup::Crit).amount, 0.75);
        assert_eq!(client.m6.hits, HitConfig::VANILLA, "the PvP extras wait");

        // With the mod on the badges show the amounts as they are.
        client.mods.settings.set_enabled(MOD_ID, true);
        client.m6_sync();
        let on = badges(&mut client);
        assert_eq!(on[sharp], "200%");
        assert_eq!(on[crit], "75%");
        assert_eq!(on[rain], "Off");
    }

    /// A replay seek installs a copy of the particle system from its checkpoint, with the table
    /// of that time; after `m6_invalidate` the next sync puts the current one back.
    #[test]
    fn a_replaced_particle_system_gets_the_current_table_back() {
        let Some((mut client, _dir)) = headless_client() else {
            return;
        };
        client.mods.settings.set_enabled(MOD_ID, true);
        client.m6_sync();
        let rain = ParticleGroup::Rain.index();
        click(
            &mut client,
            ModEvent::RowAction {
                mod_id: MOD_ID,
                row: rain as u64,
                action: ACTION_TOGGLE,
            },
        );
        let hides_rain = |client: &Client| {
            client
                .particles
                .tuning()
                .is_some_and(|tuning| tuning.hides(ParticleGroup::Rain))
        };
        assert!(hides_rain(&client));
        // A copy taken before rain was switched off.
        client.particles = mc_render::particle::ParticleSystem::with_seed(3);
        client.m6_sync();
        assert!(!hides_rain(&client), "nothing changed in the settings");
        client.m6_invalidate();
        client.m6_sync();
        assert!(hides_rain(&client));
    }

    /// Video Settings' "Particle Settings..." opens the mod menu at the Particles mod, over
    /// Video Settings; closing the menu goes back there.
    #[test]
    fn particle_settings_open_the_menu_at_particles_over_video_settings() {
        use crate::app::driver::Ui;
        use mc_ui::screens::options::{OptionListScreen, OptionsPage};
        let Some((mut client, _dir)) = headless_client() else {
            return;
        };
        let video = OptionListScreen::video(false).with_particle_settings();
        client.ui = Ui::OptionList(OptionsPage::Video, Box::new(video));
        let t0 = std::time::Instant::now();
        client.open_particle_settings(t0);
        let Ui::ModMenu(menu) = &client.ui else {
            panic!("the mod menu: {}", client.ui.name());
        };
        assert_eq!(menu.place().selected, client.mods.settings.index_of(MOD_ID));
        client.close_mod_menu(t0 + std::time::Duration::from_secs(1));
        assert!(
            matches!(client.ui, Ui::OptionList(OptionsPage::Video, _)),
            "back to Video Settings: {}",
            client.ui.name()
        );
    }

    #[test]
    fn menu_percentages_become_multipliers() {
        let mut table = catalog::DEFAULT_TABLE;
        table[ParticleGroup::Lava.index()] = GroupPercent {
            amount: 325,
            size: 50,
        };
        let groups = tuning_groups(&table);
        assert_eq!(
            groups[ParticleGroup::Lava.index()],
            GroupTuning {
                amount: 3.25,
                size: 0.5
            }
        );
        assert_eq!(groups[ParticleGroup::Crit.index()].amount, 2.0);
        assert_eq!(groups[ParticleGroup::Block.index()], GroupTuning::VANILLA);
    }
}
