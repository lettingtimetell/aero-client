//! The client half of Item Renderer's "Custom item textures".
//!
//! The rules are the resource packs' `cit` folders (`mc_assets::cit`). Their textures live in the
//! item atlas and their models are baked with everything else, so the switch works like
//! connected textures (`m8_ctm.rs`):
//!
//! * **Off at startup:** `GameAssets::custom_items` is false when the first bake runs, so the
//!   bake, the atlas and the bake cache are exactly vanilla. Cost: one `u64` compare per frame.
//! * **Turned on:** if the installed bake has no custom item textures, a full resource reload
//!   is queued, which stitches them. A one-off hitch.
//! * **Turned off:** the lookups stop using them at once
//!   (`mc_assets::model::show_custom_items`); the textures stay in the atlas, never sampled,
//!   until the next reload or restart.

use super::super::Client;
use crate::app::assets::GameAssets;

/// What the client last applied.
#[derive(Debug, Default)]
pub(crate) struct CitState {
    /// The settings generation last read. 0 = never (the store's generation starts at 1).
    seen: u64,
}

/// Whether the settings ask for custom item textures: Item Renderer on, and its option on.
fn wanted(settings: &mc_mods::ModSettings) -> bool {
    use mc_mods::mods::item_renderer::{CUSTOM_TEXTURES, DESCRIPTOR};
    settings.enabled(DESCRIPTOR.id) && settings.bool(DESCRIPTOR.id, CUSTOM_TEXTURES)
}

/// The first bake must already know whether to stitch the custom textures.
pub(crate) fn seed_assets(mut assets: GameAssets, settings: &mc_mods::ModSettings) -> GameAssets {
    assets.custom_items = wanted(settings);
    mc_assets::model::show_custom_items(assets.custom_items);
    assets
}

impl Client {
    /// Apply a changed switch. One `u64` compare per frame while no mod setting changes.
    pub(crate) fn drive_custom_item_textures(&mut self) {
        let generation = self.mods.settings.generation();
        if self.cit.seen == generation {
            return;
        }
        self.cit.seen = generation;
        let enabled = wanted(&self.mods.settings);
        mc_assets::model::show_custom_items(enabled);
        if self.assets.custom_items == enabled {
            return;
        }
        // Every later bake (a pack change, the mipmap slider, a restart) follows the switch.
        self.assets.custom_items = enabled;
        if enabled && mc_assets::model::cit_table().is_none() {
            // The deferred reload runs at the start of the next frame.
            tracing::info!("custom item textures on: reloading resources to stitch them");
            self.pending_pack_reload = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wanted_needs_the_mod_and_the_option() {
        use mc_mods::mods::item_renderer::{CUSTOM_TEXTURES, DESCRIPTOR};
        let mut settings = mc_mods::ModSettings::default();
        assert!(wanted(&settings), "the mod and the option start on");
        settings.set_enabled(DESCRIPTOR.id, false);
        assert!(!wanted(&settings), "mod off: vanilla stays vanilla");
        settings.set_enabled(DESCRIPTOR.id, true);
        settings.set_bool(DESCRIPTOR.id, CUSTOM_TEXTURES, false);
        assert!(!wanted(&settings));
    }
}
