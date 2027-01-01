//! Particles: switch off or scale every kind of particle: hits, potions, rain, smoke and more.
//!
//! Keep the `id` stable (it is the settings-file key); the
//! `category` line must name the mod's home in `crate::menu_layout`, which decides where the
//! menu lists it (a test keeps the two in step).
//!
//! # Menu layout
//!
//! Twenty-one groups with an amount and a size each would be forty-two sliders, too many rows
//! for one menu window. The menu therefore shows a group picker (`group`) and one `amount` and
//! one `size` slider that edit the picked group, and under the settings the client lists every
//! group with its amount and an on/off button (`app/mods/m6_particles.rs`). Every group's values
//! persist in the hidden `table` option, as `crit=200/100,sharp=200/100,...` (amount and size in
//! whole percent). The client keeps the sliders and the table in step: picking a group loads
//! its row into the sliders, and moving a slider writes the row back.
//!
//! # The switch
//!
//! The list (every group's amount and size, from the picker or the "All particles" rows) and
//! "Use particle physics" apply whether the mod is on or off, so Video Settings' "Particle
//! Settings..." works without it. The switch turns on the PvP extras only: crits and sharpness
//! above 100% (extra emitters on hits you land), "Always show crits", "Always show sharpness"
//! and "Hide your potion swirls" (`crate::menu_rules` dims those three while it is off).
//!
//! The list used to wait for the switch as well. A file saved then with the mod off can hold
//! values that never showed (potion swirls at 675%, say), so loading it puts the list and
//! particle physics back to their defaults once (`ModSettings`' particles carry-over, with
//! [`list_is_default`]), and nothing appears that did not show before. A file saved with the
//! mod on keeps its values: they showed. Every save writes the hidden [`LIST_ALWAYS`] option,
//! which marks a file saved since, so a change made later with the mod off is kept.
//!
//! # Settings files
//!
//! The first seven groups are the original ones, with their keys and values. A table at its
//! defaults is still written as [`DEFAULT_TABLE_TEXT`], those seven entries only, so a player who
//! never changed it keeps the text every build has written. Any other table is written in full.
//! The mob poofs were part of the explosions group before they got their own: a table without a
//! `poof` entry gives them the explosions' values ([`parse_table`]).

use std::borrow::Cow;
use std::fmt::Write as _;

use crate::category::Category;
use crate::descriptor::{snap_slider, ModDescriptor, OptionDescriptor, OptionKind, OptionValue};

/// How many particle groups the table holds.
pub const GROUP_COUNT: usize = 21;

/// How many groups the table held before every particle type had one. Their keys, order and
/// default text never change.
pub const ORIGINAL_GROUP_COUNT: usize = 7;

/// Each group's key in the `table` text, in `group` choice order. The client checks them
/// against `mc_render::particle::tuning::ParticleGroup::key`.
pub const GROUP_KEYS: [&str; GROUP_COUNT] = [
    "crit",
    "sharp",
    "swirl",
    "splash",
    "lava",
    "block",
    "explosion",
    "rain",
    "water",
    "smoke",
    "flame",
    "portal",
    "redstone",
    "firework",
    "dust",
    "poof",
    "item",
    "snow",
    "heart",
    "magic",
    "specks",
];

/// The `group` choice labels, in [`GROUP_KEYS`] order.
pub const GROUP_LABELS: [&str; GROUP_COUNT] = [
    "Crits",
    "Sharpness",
    "Potion swirls",
    "Potion splash",
    "Lava",
    "Block breaking",
    "Explosions",
    "Rain",
    "Water",
    "Smoke",
    "Flames",
    "Portal",
    "Redstone",
    "Fireworks",
    "Block dust",
    "Mob poofs",
    "Items and slime",
    "Snow",
    "Hearts and notes",
    "Enchanting and magic",
    "Specks and spores",
];

/// The hidden option whose presence marks a file saved since the list applies with the mod off
/// (see "The switch" above). Its value is never read.
pub const LIST_ALWAYS: &str = "list_always";

/// "Use particle physics".
pub const PHYSICS: &str = "particle_physics";

/// The options that hold the list: the picker, its two sliders and the per-group table.
pub const LIST_OPTIONS: [&str; 4] = ["group", "amount", "size", "table"];

/// Index of the explosions group.
const EXPLOSION: usize = 6;
/// Index of the mob poofs group, which was part of the explosions group before it had its own.
const POOF: usize = 15;

/// Smallest `amount`, in percent (hides the group).
pub const AMOUNT_MIN: f32 = 0.0;
/// Largest `amount`, in percent (10x).
pub const AMOUNT_MAX: f32 = 1000.0;
/// `amount` slider step, in percent.
pub const AMOUNT_STEP: f32 = 25.0;
/// Smallest `size`, in percent.
pub const SIZE_MIN: f32 = 25.0;
/// Largest `size`, in percent.
pub const SIZE_MAX: f32 = 300.0;
/// `size` slider step, in percent.
pub const SIZE_STEP: f32 = 5.0;

/// One group's values in whole percent; `100/100` is vanilla.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupPercent {
    /// Particles per spawn attempt (`0` hides the group). For crits and sharpness, above
    /// `100` it is emitters per hit you land, with the mod on (a PvP extra).
    pub amount: u16,
    /// Render size.
    pub size: u16,
}

impl GroupPercent {
    /// Vanilla: every particle once, at its own size.
    pub const VANILLA: GroupPercent = GroupPercent {
        amount: 100,
        size: 100,
    };

    /// Slider values (percent) clamped and snapped the way the two sliders store them.
    #[must_use]
    pub fn from_sliders(amount: f32, size: f32) -> GroupPercent {
        GroupPercent {
            amount: whole_percent(snap_slider(amount, AMOUNT_MIN, AMOUNT_MAX, AMOUNT_STEP)),
            size: whole_percent(snap_slider(size, SIZE_MIN, SIZE_MAX, SIZE_STEP)),
        }
    }
}

/// A snapped slider value as whole percent (a non-finite value reads as vanilla's 100).
fn whole_percent(value: f32) -> u16 {
    if value.is_finite() {
        value.round().clamp(0.0, f32::from(u16::MAX)) as u16
    } else {
        100
    }
}

/// The hit-particle groups' default: two emitters per hit you land.
const HIT_DEFAULT: GroupPercent = GroupPercent {
    amount: 200,
    size: 100,
};

/// Every group's default: crits and sharpness at 200%, everything else vanilla.
pub const DEFAULT_TABLE: [GroupPercent; GROUP_COUNT] = {
    let mut table = [GroupPercent::VANILLA; GROUP_COUNT];
    table[0] = HIT_DEFAULT;
    table[1] = HIT_DEFAULT;
    table
};

/// [`DEFAULT_TABLE`] as the `table` option's text: the original seven groups only, exactly as
/// every build has written it (the groups added later read as their defaults when absent).
pub const DEFAULT_TABLE_TEXT: &str = "crit=200/100,sharp=200/100,swirl=100/100,splash=100/100,\
                                      lava=100/100,block=100/100,explosion=100/100";

/// Read the `table` text. Entries are `key=amount/size`, separated by commas. A group whose
/// entry is missing or malformed keeps its default, and values are clamped and snapped to the
/// sliders' ranges, so a hand-edited file cannot break anything. Without a usable `poof` entry
/// the mob poofs take the explosions' values, as they did when they were part of that group.
#[must_use]
pub fn parse_table(text: &str) -> [GroupPercent; GROUP_COUNT] {
    let mut table = DEFAULT_TABLE;
    let mut poof_read = false;
    for entry in text.split(',') {
        let Some((key, values)) = entry.split_once('=') else {
            continue;
        };
        let Some(index) = GROUP_KEYS.iter().position(|k| *k == key.trim()) else {
            continue;
        };
        let Some((amount, size)) = values.split_once('/') else {
            continue;
        };
        let (Ok(amount), Ok(size)) = (amount.trim().parse::<f32>(), size.trim().parse::<f32>())
        else {
            continue;
        };
        if amount.is_finite() && size.is_finite() {
            table[index] = GroupPercent::from_sliders(amount, size);
            poof_read |= index == POOF;
        }
    }
    if !poof_read {
        table[POOF] = table[EXPLOSION];
    }
    table
}

/// Write `table` as the `table` option's text into `out` (cleared first): the inverse of
/// [`parse_table`]. The defaults are written as [`DEFAULT_TABLE_TEXT`]; any other table in
/// full, the original seven groups first.
pub fn write_table(table: &[GroupPercent; GROUP_COUNT], out: &mut String) {
    out.clear();
    if *table == DEFAULT_TABLE {
        out.push_str(DEFAULT_TABLE_TEXT);
        return;
    }
    for (i, (key, group)) in GROUP_KEYS.iter().zip(table).enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{key}={}/{}", group.amount, group.size);
    }
}

/// Whether the list at these saved values shows exactly its defaults: the `table` text reads as
/// [`DEFAULT_TABLE`], and the picker's two sliders hold the picked group's default row. Sliders
/// that differ from their row count as a change: the client writes them into the row when it
/// first reads the settings.
#[must_use]
pub fn list_is_default(table: &str, group: usize, amount: f32, size: f32) -> bool {
    let picked = DEFAULT_TABLE[group.min(GROUP_COUNT - 1)];
    parse_table(table) == DEFAULT_TABLE && GroupPercent::from_sliders(amount, size) == picked
}

static OPTIONS: [OptionDescriptor; 9] = [
    OptionDescriptor {
        id: "group",
        label: "Particle",
        kind: OptionKind::Choice {
            choices: &GROUP_LABELS,
        },
        default: OptionValue::Choice(0),
        description: "Picks the particles that Amount and Size edit.",
    },
    OptionDescriptor {
        id: "amount",
        label: "Amount",
        kind: OptionKind::Slider {
            min: AMOUNT_MIN,
            max: AMOUNT_MAX,
            step: AMOUNT_STEP,
            unit: "%",
            decimals: 0,
        },
        // Group 0 (crits) is shown first, and its default is 200%.
        default: OptionValue::Float(200.0),
        description:
            "How many of the picked particles appear: 100% is vanilla, 0% hides them. Crits \
                      and sharpness above 100% are extra emitters on hits you land, with the mod \
                      on. Particles: Minimal still applies. A firework rocket never shows more \
                      than 100%.",
    },
    OptionDescriptor {
        id: "size",
        label: "Size",
        kind: OptionKind::Slider {
            min: SIZE_MIN,
            max: SIZE_MAX,
            step: SIZE_STEP,
            unit: "%",
            decimals: 0,
        },
        default: OptionValue::Float(100.0),
        description: "How big the picked particles draw. 100% is vanilla.",
    },
    OptionDescriptor {
        id: "always_crit",
        label: "Always show crits",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(false),
        description: "Crit stars on every hit you land, not only on critical hits.",
    },
    OptionDescriptor {
        id: "always_sharp",
        label: "Always show sharpness",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "Sharpness sparkles on every hit you land, with any weapon.",
    },
    OptionDescriptor {
        id: "hide_own_swirls",
        label: "Hide your potion swirls",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "In first person only. F5 and other players' swirls are unchanged.",
    },
    // The user's "particle physics toggle". "Particle physics"
    // means particles colliding with blocks; off skips the particles' collision checks, so they
    // pass through blocks ("no-clip"). The default here is on, which is vanilla 1.8.9.
    OptionDescriptor {
        id: PHYSICS,
        label: "Use particle physics",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "Particles bump into blocks and settle on the ground, as in vanilla. Off \
                      skips their block collision checks: particles pass through floors and \
                      walls, and big bursts such as explosions cost less CPU.",
    },
    OptionDescriptor {
        id: "table",
        label: "Group values",
        // 160 while there were seven groups; every group at its widest is 320 characters.
        kind: OptionKind::HiddenText { max_len: 512 },
        default: OptionValue::Text(Cow::Borrowed(DEFAULT_TABLE_TEXT)),
        description: "",
    },
    OptionDescriptor {
        id: LIST_ALWAYS,
        label: "List applies with the mod off",
        kind: OptionKind::HiddenText { max_len: 8 },
        default: OptionValue::Text(Cow::Borrowed("yes")),
        description: "",
    },
];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "particles",
    name: "Particles",
    category: Category::Visuals,
    description: "Switch off or scale every kind of particle: hits, potions, rain, smoke, \
                  explosions and more.",
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &[],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::ModSettings;

    #[test]
    fn the_default_table_text_is_the_default_table_and_round_trips() {
        assert_eq!(parse_table(DEFAULT_TABLE_TEXT), DEFAULT_TABLE);
        let mut text = String::from("stale");
        write_table(&DEFAULT_TABLE, &mut text);
        assert_eq!(text, DEFAULT_TABLE_TEXT);
        // Group 0's row is what the sliders show on a fresh install.
        assert_eq!(
            GroupPercent::from_sliders(200.0, 100.0),
            DEFAULT_TABLE[0],
            "the slider defaults must match the crits row"
        );
        let mut extreme = DEFAULT_TABLE;
        extreme[6] = GroupPercent {
            amount: 1000,
            size: 300,
        };
        extreme[2] = GroupPercent {
            amount: 0,
            size: 25,
        };
        extreme[GROUP_COUNT - 1] = GroupPercent {
            amount: 0,
            size: 100,
        };
        write_table(&extreme, &mut text);
        assert_eq!(parse_table(&text), extreme);
        let max_len = match DESCRIPTOR.option("table").map(|o| o.kind) {
            Some(OptionKind::HiddenText { max_len }) => max_len,
            other => panic!("table option kind {other:?}"),
        };
        let mut widest = String::new();
        write_table(
            &[GroupPercent {
                amount: 1000,
                size: 300,
            }; GROUP_COUNT],
            &mut widest,
        );
        assert!(widest.len() <= max_len, "{} > {max_len}", widest.len());
    }

    /// A table written by a build with the original seven groups means what it meant: those
    /// seven read exactly as before, the newer groups read as vanilla, and the mob poofs (part
    /// of the explosions then) take the explosions' values.
    #[test]
    fn a_table_from_before_the_new_groups_loads_unchanged() {
        let old = "crit=300/100,sharp=0/100,swirl=0/100,splash=100/150,lava=0/100,\
                   block=50/100,explosion=25/200";
        let table = parse_table(old);
        let p = |amount, size| GroupPercent { amount, size };
        let expected_old = [
            p(300, 100),
            p(0, 100),
            p(0, 100),
            p(100, 150),
            p(0, 100),
            p(50, 100),
            p(25, 200),
        ];
        assert_eq!(table[..ORIGINAL_GROUP_COUNT], expected_old);
        for (i, group) in table.iter().enumerate().skip(ORIGINAL_GROUP_COUNT) {
            let expected = if i == POOF {
                p(25, 200)
            } else {
                GroupPercent::VANILLA
            };
            assert_eq!(*group, expected, "{}", GROUP_KEYS[i]);
        }
        assert_eq!(GROUP_KEYS[POOF], "poof");
        assert_eq!(GROUP_KEYS[EXPLOSION], "explosion");

        // Written again it keeps the seven entries in front, word for word, and from then on
        // names the poofs itself: a later explosions change leaves them alone.
        let mut text = String::new();
        write_table(&table, &mut text);
        assert!(text.starts_with(old), "{text}");
        assert!(text.contains(",poof=25/200,"), "{text}");
        let mut later = parse_table(&text);
        assert_eq!(later, table);
        later[EXPLOSION] = GroupPercent::VANILLA;
        write_table(&later, &mut text);
        assert_eq!(parse_table(&text)[POOF], p(25, 200));

        // A build that knows only the seven ignores the other keys, and cuts the text at 160
        // characters: the seven at their widest end well before that.
        let mut widest = String::new();
        write_table(&[p(1000, 300); GROUP_COUNT], &mut widest);
        let seven = widest
            .split(',')
            .take(ORIGINAL_GROUP_COUNT)
            .collect::<Vec<_>>()
            .join(",");
        assert!(seven.len() < 160, "{}", seven.len());
        assert!(widest.starts_with(&seven));
    }

    /// The defaults are still written as the seven-entry text every build has written, so a
    /// player who never changed the table keeps exactly that text; the new groups at their
    /// defaults change nothing in it.
    #[test]
    fn the_default_text_is_unchanged_and_new_groups_start_vanilla() {
        assert_eq!(
            DEFAULT_TABLE_TEXT,
            "crit=200/100,sharp=200/100,swirl=100/100,splash=100/100,lava=100/100,\
             block=100/100,explosion=100/100"
        );
        for (i, group) in DEFAULT_TABLE.iter().enumerate().skip(2) {
            assert_eq!(*group, GroupPercent::VANILLA, "{}", GROUP_KEYS[i]);
        }
        // One new group changed: the whole table is written, then read back as it was.
        let mut table = DEFAULT_TABLE;
        table[7] = GroupPercent {
            amount: 0,
            size: 100,
        };
        let mut text = String::new();
        write_table(&table, &mut text);
        assert!(text.starts_with(DEFAULT_TABLE_TEXT), "{text}");
        assert!(text.contains(",rain=0/100,"), "{text}");
        assert_eq!(parse_table(&text), table);
        // Back to the defaults: the seven-entry text again.
        write_table(&DEFAULT_TABLE, &mut text);
        assert_eq!(text, DEFAULT_TABLE_TEXT);
    }

    #[test]
    fn a_malformed_or_partial_table_keeps_defaults_and_clamps() {
        let table = parse_table("lava=300/150, explosion = 13/999 ,bogus=1/1,crit=,sharp=x/y,,");
        assert_eq!(
            table[4],
            GroupPercent {
                amount: 300,
                size: 150
            }
        );
        // Snapped to the 25% / 5% steps and clamped to the slider ranges.
        assert_eq!(
            table[6],
            GroupPercent {
                amount: 25,
                size: 300
            }
        );
        assert_eq!(table[0], DEFAULT_TABLE[0]);
        assert_eq!(table[1], DEFAULT_TABLE[1]);
        assert_eq!(table[2], DEFAULT_TABLE[2]);
        assert_eq!(parse_table(""), DEFAULT_TABLE);
        assert_eq!(parse_table("swirl=NaN/100"), DEFAULT_TABLE);
        assert_eq!(
            GroupPercent::from_sliders(-50.0, 1.0),
            GroupPercent {
                amount: 0,
                size: 25
            }
        );
        assert_eq!(
            GroupPercent::from_sliders(f32::NAN, f32::INFINITY).amount,
            100
        );
    }

    /// "Use particle physics" is a toggle that starts on, which is vanilla's collision.
    #[test]
    fn particle_physics_is_a_toggle_that_defaults_to_vanilla_collisions() {
        let option = DESCRIPTOR
            .option("particle_physics")
            .expect("the particle physics option");
        assert_eq!(option.kind, OptionKind::Toggle);
        assert_eq!(option.default, OptionValue::Bool(true));
        assert_eq!(option.label, "Use particle physics");
        // Shown after the hit toggles and before the hidden table.
        assert_eq!(
            DESCRIPTOR.option_index("particle_physics"),
            Some(DESCRIPTOR.option_index("hide_own_swirls").unwrap() + 1)
        );
    }

    #[test]
    fn the_group_choice_lists_every_table_group_in_key_order() {
        match DESCRIPTOR.option("group").map(|o| o.kind) {
            Some(OptionKind::Choice { choices }) => assert_eq!(choices, &GROUP_LABELS),
            other => panic!("group option kind {other:?}"),
        }
        assert_eq!(GROUP_KEYS.len(), GROUP_LABELS.len());
        // Labels are what the menu matches a search against: no two alike.
        for (i, label) in GROUP_LABELS.iter().enumerate() {
            assert_eq!(
                GROUP_LABELS.iter().position(|l| l == label),
                Some(i),
                "{label}"
            );
        }
    }

    /// A settings file as a build saved it while the list waited for the switch: a Particles
    /// entry without [`LIST_ALWAYS`].
    fn file_before_list_always(enabled: bool, options: &serde_json::Value) -> String {
        serde_json::json!({
            "format": 1,
            "mods": { "particles": { "enabled": enabled, "options": options } }
        })
        .to_string()
    }

    /// A list set while the mod was on and kept when it went off: potion swirls at 675% / 215%
    /// (the picker on them), particle physics off, "Hide your potion swirls" off.
    fn swirls_at_675() -> serde_json::Value {
        serde_json::json!({
            "group": "Potion swirls",
            "amount": 675.0,
            "size": 215.0,
            "always_crit": false,
            "always_sharp": true,
            "hide_own_swirls": false,
            "particle_physics": false,
            "table": "crit=200/100,sharp=200/100,swirl=675/215,splash=100/100,lava=100/100,\
                      block=100/100,explosion=100/100"
        })
    }

    /// Saved with the mod off while the list waited for the switch: the list and particle
    /// physics go back to their defaults once, as those values never showed; the PvP extras'
    /// settings stay (they still wait for the switch). Saved again, the file carries the marker:
    /// the next load changes nothing, and a change made with the mod off from then on is kept.
    #[test]
    fn a_file_saved_with_the_mod_off_gets_its_list_back_to_the_defaults_once() {
        let id = DESCRIPTOR.id;
        let old = file_before_list_always(false, &swirls_at_675());
        let (settings, report) = ModSettings::from_json_str(&old);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(report.migrated.len(), 1, "{:?}", report.migrated);
        assert!(
            report.migrated[0].starts_with("particles: "),
            "{:?}",
            report.migrated
        );
        assert!(!settings.enabled(id));
        assert_eq!(settings.text(id, "table"), DEFAULT_TABLE_TEXT);
        assert_eq!(settings.choice(id, "group"), 0);
        assert_eq!(settings.f32(id, "amount"), 200.0);
        assert_eq!(settings.f32(id, "size"), 100.0);
        assert!(settings.bool(id, PHYSICS));
        assert!(!settings.bool(id, "hide_own_swirls"), "a PvP extra: kept");
        assert!(settings.bool(id, "always_sharp"));

        // Saved: the marker goes with it, and the next load leaves everything alone.
        let saved = settings.to_json_string();
        assert!(saved.contains(&format!("\"{LIST_ALWAYS}\"")), "{saved}");
        let (again, report) = ModSettings::from_json_str(&saved);
        assert!(
            report.migrated.is_empty() && report.warnings.is_empty(),
            "{report:?}"
        );
        assert_eq!(again.to_json_string(), saved);

        // A change made with the mod off from now on is kept through a save and a load.
        let mut changed = again;
        changed.set_text(id, "table", "swirl=675/215,rain=0/100");
        changed.set_bool(id, PHYSICS, false);
        let (back, report) = ModSettings::from_json_str(&changed.to_json_string());
        assert!(report.migrated.is_empty(), "{:?}", report.migrated);
        assert!(!back.enabled(id));
        assert_eq!(back.text(id, "table"), "swirl=675/215,rain=0/100");
        assert!(!back.bool(id, PHYSICS));
    }

    /// Saved with the mod on, the list showed: everything is kept, and from the next save on a
    /// change made with the mod off is kept too.
    #[test]
    fn a_file_saved_with_the_mod_on_keeps_its_list() {
        let id = DESCRIPTOR.id;
        let old = file_before_list_always(true, &swirls_at_675());
        let (settings, report) = ModSettings::from_json_str(&old);
        assert!(
            report.migrated.is_empty() && report.warnings.is_empty(),
            "{report:?}"
        );
        assert!(settings.enabled(id));
        let swirl = GroupPercent {
            amount: 675,
            size: 215,
        };
        assert_eq!(parse_table(settings.text(id, "table"))[2], swirl);
        assert_eq!(settings.choice(id, "group"), 2);
        assert_eq!(settings.f32(id, "amount"), 675.0);
        assert_eq!(settings.f32(id, "size"), 215.0);
        assert!(!settings.bool(id, PHYSICS));

        let mut off = settings;
        off.set_enabled(id, false);
        let (back, report) = ModSettings::from_json_str(&off.to_json_string());
        assert!(report.migrated.is_empty(), "{:?}", report.migrated);
        assert_eq!(parse_table(back.text(id, "table"))[2], swirl);
        assert!(!back.bool(id, PHYSICS));
    }

    /// Only a list that would now show something new is put back. A file saved off at the
    /// defaults, with only the PvP extras changed (they still wait for the switch), or without a
    /// Particles entry loads as it is. Sliders that differ from their row count as a change:
    /// the client would write them into the row.
    #[test]
    fn only_a_list_that_would_show_is_put_back() {
        let id = DESCRIPTOR.id;
        let defaults = serde_json::json!({
            "group": "Crits",
            "amount": 200.0,
            "size": 100.0,
            "table": DEFAULT_TABLE_TEXT,
            "particle_physics": true
        });
        let extras = serde_json::json!({
            "always_crit": true,
            "always_sharp": false,
            "hide_own_swirls": false
        });
        for options in [defaults, extras.clone(), serde_json::json!({})] {
            let old = file_before_list_always(false, &options);
            let (settings, report) = ModSettings::from_json_str(&old);
            assert!(
                report.migrated.is_empty(),
                "{options}: {:?}",
                report.migrated
            );
            assert_eq!(settings.text(id, "table"), DEFAULT_TABLE_TEXT, "{options}");
            if options == extras {
                assert!(settings.bool(id, "always_crit"));
                assert!(!settings.bool(id, "always_sharp"));
                assert!(!settings.bool(id, "hide_own_swirls"));
            }
        }
        let (_, report) = ModSettings::from_json_str(r#"{"format": 1, "mods": {}}"#);
        assert!(report.migrated.is_empty(), "{:?}", report.migrated);

        // The picker on Lava with its sliders at 300%: the table text is at its defaults, but
        // the client would write the sliders into Lava's row.
        let stale = serde_json::json!({
            "group": "Lava",
            "amount": 300.0,
            "size": 100.0,
            "table": DEFAULT_TABLE_TEXT
        });
        let old = file_before_list_always(false, &stale);
        let (settings, report) = ModSettings::from_json_str(&old);
        assert_eq!(report.migrated.len(), 1, "{:?}", report.migrated);
        assert_eq!(settings.choice(id, "group"), 0);
        assert_eq!(settings.f32(id, "amount"), 200.0);

        assert!(list_is_default(DEFAULT_TABLE_TEXT, 0, 200.0, 100.0));
        assert!(
            list_is_default(DEFAULT_TABLE_TEXT, 4, 100.0, 100.0),
            "Lava's row"
        );
        assert!(!list_is_default(DEFAULT_TABLE_TEXT, 4, 300.0, 100.0));
        assert!(!list_is_default(DEFAULT_TABLE_TEXT, 4, 100.0, 150.0));
        assert!(!list_is_default("rain=0/100", 4, 100.0, 100.0));
    }
}
