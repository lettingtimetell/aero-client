//! Entity Distance: how far away players, and mobs and items, are drawn.
//!
//! A part of Image Quality in the menu. The client glue is
//! `mc-client/src/app/mods/entity_distance.rs`. Off draws everything as far as the game does.

use std::fmt::Write as _;

use crate::category::Category;
use crate::descriptor::{ModDescriptor, OptionDescriptor, OptionKind, OptionValue, SliderLabel};
use crate::ModSettings;

/// The mod's id.
pub const ID: &str = "entity_distance";
/// How far away other players are drawn, in blocks ([`NO_LIMIT`]: as far as the game draws them).
pub const PLAYERS: &str = "players";
/// The same for every other entity but projectiles and TNT.
pub const ENTITIES: &str = "entities";

/// The top stop of both distances: no limit.
pub const NO_LIMIT: f32 = 144.0;

/// One of the two distances in blocks, `None` for no limit or with the mod off.
#[must_use]
pub fn distance(settings: &ModSettings, option: &str) -> Option<i32> {
    if !settings.enabled(ID) {
        return None;
    }
    let blocks = settings.f32(ID, option);
    (blocks > 0.0 && blocks < NO_LIMIT).then(|| blocks.round() as i32)
}

/// A distance's badge: `No limit` at the top stop, otherwise the blocks.
fn distance_label(value: f32, out: &mut String) {
    if value >= NO_LIMIT {
        out.push_str("No limit");
    } else {
        let _ = write!(out, "{value:.0} blocks");
    }
}

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: ID,
    name: "Entity Distance",
    category: Category::Graphics,
    description: "Leaves out players, mobs and items that are far away, for more FPS in crowded \
                  lobbies and big farms. Arrows and everything else that can hit you is always \
                  drawn.",
    default_enabled: false,
    options: &[
        OptionDescriptor {
            id: PLAYERS,
            label: "Show players up to",
            kind: OptionKind::SliderLabeled {
                min: 32.0,
                max: NO_LIMIT,
                step: 16.0,
                label: SliderLabel(distance_label),
            },
            // Someone who switches this on in a match still sees everyone.
            default: OptionValue::Float(NO_LIMIT),
            description: "Players farther away than this are not drawn. Helps in crowded lobbies.",
        },
        OptionDescriptor {
            id: ENTITIES,
            label: "Show mobs and items up to",
            kind: OptionKind::SliderLabeled {
                min: 16.0,
                max: NO_LIMIT,
                step: 16.0,
                label: SliderLabel(distance_label),
            },
            default: OptionValue::Float(48.0),
            description: "Mobs, dropped items, armor stands, item frames and boats farther away \
                          than this are not drawn.",
        },
    ],
    hud_elements: &[],
};

#[cfg(test)]
mod tests {
    use super::*;

    /// Off out of the box. Switched on, it leaves out far mobs and items, and no players.
    #[test]
    fn it_starts_off_and_keeps_every_player() {
        let mut settings = ModSettings::new();
        assert!(!settings.enabled(ID));
        assert_eq!(distance(&settings, PLAYERS), None);
        assert_eq!(distance(&settings, ENTITIES), None);
        settings.set_enabled(ID, true);
        assert!(settings.enabled("image_quality"), "its page is on too");
        assert_eq!(distance(&settings, PLAYERS), None);
        assert_eq!(distance(&settings, ENTITIES), Some(48));
    }

    /// The switch and both distances survive the settings file, and count only while it is on.
    #[test]
    fn the_file_keeps_the_choice() {
        let mut settings = ModSettings::new();
        settings.set_enabled(ID, true);
        settings.set_f32(ID, PLAYERS, 64.0);
        settings.set_f32(ID, ENTITIES, 16.0);
        let (mut loaded, _) = ModSettings::from_json_str(&settings.to_json_string());
        assert_eq!(distance(&loaded, PLAYERS), Some(64));
        assert_eq!(distance(&loaded, ENTITIES), Some(16));
        loaded.set_enabled(ID, false);
        assert_eq!(distance(&loaded, PLAYERS), None);
        assert_eq!(distance(&loaded, ENTITIES), None);
    }

    #[test]
    fn the_top_stop_reads_no_limit() {
        for option in DESCRIPTOR.options {
            let badge = |value| option.kind.format_value(&OptionValue::Float(value));
            assert_eq!(badge(NO_LIMIT), "No limit");
            assert_eq!(badge(64.0), "64 blocks");
        }
    }
}
