//! Entity Distance (`mc_mods::mods::entity_distance`, off by default): how far away players, and
//! mobs and items, are drawn.

use mc_mods::mods::entity_distance::{distance, ENTITIES, PLAYERS};
use mc_mods::ModSettings;
use mc_render::settings::GameSettings;

use super::super::Client;
use crate::app::entrender::EntityRenderCaps;

/// The nearer of the options file's line and the menu's distance counts. A line that is not
/// positive is no limit.
fn caps(own: &GameSettings, mods: &ModSettings) -> EntityRenderCaps {
    let nearest = |line: i32, menu: Option<i32>| {
        let line = (line > 0).then_some(line);
        line.into_iter().chain(menu).min()
    };
    EntityRenderCaps::new(
        nearest(own.player_render_distance, distance(mods, PLAYERS)),
        nearest(own.entity_render_distance, distance(mods, ENTITIES)),
    )
}

impl Client {
    /// How far entities are drawn.
    pub(crate) fn drawn_entity_caps(&self) -> EntityRenderCaps {
        caps(&self.settings, &self.mods.settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_mods::mods::entity_distance::ID;

    /// Nothing is limited out of the box; the menu's distances count while the switch is on, and
    /// the nearer of them and the options file's lines wins.
    #[test]
    fn the_nearest_distance_counts() {
        let mut mods = ModSettings::new();
        let mut own = GameSettings::default();
        assert_eq!(caps(&own, &mods), EntityRenderCaps::default());

        mods.set_enabled(ID, true);
        mods.set_f32(ID, PLAYERS, 64.0);
        mods.set_f32(ID, ENTITIES, 96.0);
        assert_eq!(caps(&own, &mods), EntityRenderCaps::new(Some(64), Some(96)));

        own.player_render_distance = 48;
        own.entity_render_distance = 128;
        assert_eq!(caps(&own, &mods), EntityRenderCaps::new(Some(48), Some(96)));

        mods.set_enabled(ID, false);
        assert_eq!(
            caps(&own, &mods),
            EntityRenderCaps::new(Some(48), Some(128)),
            "off: only the options file's lines"
        );
    }
}
