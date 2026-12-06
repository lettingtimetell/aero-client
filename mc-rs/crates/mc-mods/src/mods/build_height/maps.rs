//! The build limits of the network's Bed Wars maps, keyed by the map name its Mod API reports.
//!
//! Each entry is `(name, min_build, max_build)`; an unknown `min_build` is `None`. Cauldron and
//! Gingerbread are left out: no limit is known for them.
//!
//! The limits were checked against the map pages of the network's wiki (`Category:Bed Wars Maps`,
//! read 2026-12-05): 171 of the 183 maps agree. Nine pages give one less (eight summer maps
//! edited together, and Lotice), as if they listed the highest block rather than the first
//! refused layer; the table keeps its value for those. Two maps disagree outright and are marked
//! [`MapLimits::disputed`]: Tigris (here 102, wiki 107) and Pavilion (here 98, wiki 95).
//! Hanging Gardens has no wiki page.
//!
//! See [`super`] for what `min_build` and `max_build` mean.

/// One map's limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MapLimits {
    /// The map's name exactly as the Mod API reports it.
    pub name: &'static str,
    /// The last layer refused at the bottom, if known.
    pub min_build: Option<i32>,
    /// The first layer refused at the top.
    pub max_build: i32,
    /// The network's wiki gives another top limit for this map.
    pub disputed: bool,
}

const fn map(name: &'static str, min_build: Option<i32>, max_build: i32) -> MapLimits {
    MapLimits {
        name,
        min_build,
        max_build,
        disputed: false,
    }
}

const fn disputed(name: &'static str, min_build: Option<i32>, max_build: i32) -> MapLimits {
    MapLimits {
        name,
        min_build,
        max_build,
        disputed: true,
    }
}

/// Every map, sorted by name (byte order).
pub static MAPS: &[MapLimits] = &[
    map("Acropolis", Some(62), 101),
    map("Aetius", Some(68), 95),
    map("Airshow", Some(50), 101),
    map("Alaric", Some(68), 98),
    map("Amazon", Some(53), 94),
    map("Ambush", Some(67), 102),
    map("Antenna", Some(63), 89),
    map("Apollo", Some(58), 99),
    map("Aqil", Some(67), 91),
    map("Aquarium", Some(65), 111),
    map("Arcade", Some(62), 91),
    map("Archway", Some(58), 87),
    map("Arid", Some(54), 84),
    map("Artemis", Some(67), 97),
    map("Ashfire", Some(66), 121),
    map("Ashore", Some(59), 95),
    map("Atlas Prime", Some(72), 96),
    map("Babylon", Some(55), 108),
    map("Beeeee", Some(75), 102),
    map("Bio-Hazard", Some(62), 96),
    map("Blitzen", Some(60), 111),
    map("Blizzard Bay", None, 93),
    map("Bloom", None, 100),
    map("Blossom", Some(73), 97),
    map("Boardwalk", Some(67), 93),
    map("Boletum", Some(60), 86),
    map("Build Site", Some(63), 97),
    map("Bunnywars", Some(61), 100),
    map("Burrow", Some(52), 101),
    map("Carapace", Some(60), 95),
    map("Cascade", Some(59), 88),
    map("Casita", Some(61), 94),
    map("Catalyst", Some(64), 102),
    map("Chained", Some(55), 91),
    map("Chalk Cliffs", Some(70), 108),
    map("Cliffside", Some(72), 101),
    map("Coastal", Some(57), 90),
    map("Comet", Some(75), 116),
    map("Crimson", Some(63), 106),
    map("Crogorm", Some(79), 124),
    map("Crypt", Some(45), 96),
    map("Daolong", Some(66), 91),
    map("Darkened", Some(59), 82),
    map("Deadwood", Some(54), 84),
    map("Deposit", Some(56), 82),
    map("Dockyard", Some(62), 98),
    map("Dragon Light", Some(55), 96),
    map("Dragonstar", Some(65), 101),
    map("Dreamgrove", Some(80), 116),
    map("Duye", Some(67), 95),
    map("Easter Basket", Some(71), 94),
    map("Easter Garden", Some(71), 99),
    map("Eastwood", Some(50), 101),
    map("Echo Ruins", Some(68), 99),
    map("Egg Factory", Some(64), 93),
    map("Egg Hunt", Some(52), 101),
    map("Egg Run", Some(63), 99),
    map("Enchanted", Some(64), 101),
    map("Extinction", Some(64), 96),
    map("Fang Outpost", Some(67), 100),
    map("Fireplace", Some(53), 96),
    map("Fort Doon", Some(42), 140),
    map("Foxtrots", Some(70), 95),
    map("Frogiton", Some(61), 91),
    map("Frosted", Some(65), 91),
    map("Fruitbrawl", Some(63), 101),
    map("Gateway", Some(88), 129),
    map("Gelato", Some(58), 81),
    map("Ghoulish", Some(64), 87),
    map("Glacier", Some(70), 106),
    map("Graveship", Some(84), 124),
    map("Grotto", Some(64), 101),
    map("Hanging Gardens", Some(55), 108),
    map("Harvest", Some(60), 84),
    map("Harvesting", Some(67), 96),
    map("Hell Temple", Some(69), 115),
    map("Highland Peaks", Some(62), 89),
    map("Hollow", Some(60), 89),
    map("Holmgang", Some(61), 98),
    map("Horizon", Some(65), 101),
    map("Impere", Some(67), 105),
    map("Infinite", Some(67), 89),
    map("Invasion", Some(75), 116),
    map("Ironclad", Some(55), 88),
    map("Jurassic", Some(64), 95),
    map("Katsu", Some(67), 97),
    map("Keep", Some(34), 62),
    map("Kubo", Some(60), 92),
    map("Lasagne", Some(62), 91),
    map("Lectus", Some(55), 91),
    map("Lighthouse", Some(60), 111),
    map("Lightstone", Some(53), 96),
    map("Loft", Some(55), 83),
    map("Lost Temple", Some(68), 92),
    map("Lotice", None, 91),
    map("Lotus", Some(62), 90),
    map("Lucky Rush", Some(58), 85),
    map("Lunarhouse", Some(60), 111),
    map("Manor Royale", Some(66), 94),
    map("Meadow", Some(55), 81),
    map("Meso", Some(64), 96),
    map("Mirage", Some(44), 87),
    map("Montipora", Some(64), 99),
    map("Mortuus", Some(55), 91),
    map("Mystery", Some(62), 93),
    map("Nebuc", Some(73), 106),
    map("Nostalgia", Some(69), 97),
    map("Nutcracker", Some(58), 99),
    map("Obelisk", Some(60), 115),
    map("Ominosity", Some(79), 124),
    map("Orbit", Some(57), 97),
    map("Orchestra", Some(67), 107),
    map("Orchid", Some(65), 87),
    map("Orientwood", Some(50), 101),
    map("Paladin", Some(63), 99),
    map("Pantheon", Some(61), 98),
    map("Paradox", Some(59), 85),
    disputed("Pavilion", Some(68), 98),
    map("Pernicious", Some(55), 91),
    map("Pharaoh", Some(65), 96),
    map("Planet 98", Some(47), 106),
    map("Playground", Some(53), 101),
    map("Polygon", Some(67), 94),
    map("Pool Party", Some(66), 87),
    map("Pumpkin Bay", Some(55), 86),
    map("Raze", Some(61), 89),
    map("Relic", Some(61), 91),
    map("Rigged", Some(76), 95),
    map("Rise", Some(69), 97),
    map("Rooftop", Some(62), 92),
    map("Rooted", Some(67), 96),
    map("Sanctum", Some(60), 92),
    map("Sandcastle", Some(58), 103),
    map("Santa's Rush", Some(65), 93),
    map("Scareshow", Some(50), 101),
    map("Scorched Sands", Some(55), 93),
    map("Screamway", Some(55), 91),
    map("Seraph", None, 95),
    map("Serenity", Some(65), 94),
    map("Shark Attack", Some(67), 95),
    map("Shipment", Some(68), 102),
    map("Shipwreck", Some(19), 59),
    map("Siege", Some(80), 109),
    map("Silver Birch", Some(74), 115),
    map("Sky Festival", Some(64), 95),
    map("Sky Rise", Some(55), 91),
    map("Slumber", Some(66), 94),
    map("Snails", Some(65), 91),
    map("Snowkeep", Some(54), 96),
    map("Snowy Square", Some(69), 96),
    map("Solace", Some(64), 101),
    map("Speedway", Some(55), 91),
    map("Springtide", Some(58), 87),
    map("Station", Some(64), 114),
    map("Steampumpkin", Some(64), 100),
    map("Steampunk", Some(64), 100),
    map("Stilted", Some(57), 81),
    map("Stonekeep", Some(54), 96),
    map("Sunflower", Some(67), 96),
    map("Swashbuckle", Some(55), 86),
    map("Sweet Wonderland", Some(67), 95),
    map("Symphonic", Some(67), 107),
    map("Temple", None, 107),
    map("Tengshe", Some(65), 101),
    map("Terminal", Some(58), 88),
    map("Terraced", None, 90),
    disputed("Tigris", Some(68), 102),
    map("Tinselbury", None, 101),
    map("Toro", Some(65), 93),
    map("Treenan", Some(60), 96),
    map("Trick or Yeet", Some(65), 95),
    map("Tuzi", Some(61), 92),
    map("Unchained", Some(55), 91),
    map("Unturned", Some(54), 93),
    map("Urban Plaza", Some(56), 84),
    map("Usagi", Some(64), 97),
    map("Vigilante", Some(63), 88),
    map("Waterfall", Some(58), 101),
    map("Whiskers", Some(66), 88),
    map("Yandi", None, 81),
    map("Yue", Some(73), 102),
    map("Zarzul", Some(88), 115),
    map("Zen Plaza", Some(57), 84),
];

/// The map called `name`: the exact name first, then the same letters and digits ignoring case,
/// spaces and punctuation (so a curly apostrophe still finds "Santa's Rush").
#[must_use]
pub fn find(name: &str) -> Option<&'static MapLimits> {
    if let Ok(index) = MAPS.binary_search_by(|map| map.name.cmp(name)) {
        return Some(&MAPS[index]);
    }
    let wanted = loose(name);
    if wanted.is_empty() {
        return None;
    }
    MAPS.iter().find(|map| loose(map.name) == wanted)
}

/// `name`'s letters and digits, lower case.
fn loose(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn the_table_is_sorted_unique_and_sane() {
        assert_eq!(MAPS.len(), 183);
        for pair in MAPS.windows(2) {
            assert!(
                pair[0].name < pair[1].name,
                "{} before {}",
                pair[0].name,
                pair[1].name
            );
        }
        let mut loose_names = HashSet::new();
        for map in MAPS {
            assert!(
                loose_names.insert(loose(map.name)),
                "{} looks like another map",
                map.name
            );
            assert_eq!(map.name, map.name.trim());
            assert!(
                (1..=256).contains(&map.max_build),
                "{}: {}",
                map.name,
                map.max_build
            );
            if let Some(min) = map.min_build {
                assert!(
                    min < map.max_build - 1,
                    "{}: no layer to build on",
                    map.name
                );
                assert!(min > 0, "{}", map.name);
            }
        }
        let disputed: Vec<&str> = MAPS.iter().filter(|m| m.disputed).map(|m| m.name).collect();
        assert_eq!(disputed, ["Pavilion", "Tigris"]);
    }

    #[test]
    fn names_match_exactly_then_loosely() {
        // The two maps with the recorded refusals.
        assert_eq!(find("Crypt").map(|m| m.max_build), Some(96));
        assert_eq!(find("Unturned").map(|m| m.max_build), Some(93));
        let santa = find("Santa's Rush").expect("an apostrophe");
        assert_eq!(santa.name, "Santa's Rush");
        assert_eq!(
            find("Santa\u{2019}s Rush"),
            Some(santa),
            "a curly apostrophe"
        );
        assert_eq!(find("santas rush"), Some(santa));
        assert_eq!(find("Bio-Hazard").map(|m| m.name), Some("Bio-Hazard"));
        assert_eq!(find("Hanging Gardens").map(|m| m.max_build), Some(108));
        assert_eq!(
            find("Aquarium").map(|m| (m.min_build, m.max_build)),
            Some((Some(65), 111))
        );
        // Not in the table: unknown, or no limit known.
        assert!(find("Cauldron").is_none());
        assert!(find("Gingerbread").is_none());
        assert!(find("Lions Temple").is_none());
        assert!(find("").is_none());
        assert!(find("'").is_none());
        // A name that only contains a known one is not that map.
        assert!(find("Crypt 2").is_none());
        assert!(find("Cryp").is_none());
    }

    #[test]
    fn unknown_lower_limits_are_none() {
        assert_eq!(find("Blizzard Bay").map(|m| m.min_build), Some(None));
        assert_eq!(
            find("Lotice").map(|m| (m.min_build, m.max_build)),
            Some((None, 91))
        );
    }
}
