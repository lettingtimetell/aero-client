//! Slim Arm Fix (`mc_mods::mods::slim_arm_fix`), the client half: hands the switch to the
//! player models of this (the render) thread.
//!
//! The fix itself is in `mc_render::entity::models::biped`: a slim player model posed while the
//! switch is on hangs its arms and sleeves from the classic shoulder height, and its held item
//! sits in the middle of the hand. That covers every place a player model is posed on this
//! thread: other players and the local one in third person and F5, the inventory's player, the
//! first-person arm and the arms that hold a map.

use mc_mods::mods::slim_arm_fix::DESCRIPTOR;
use mc_render::entity::models::biped;

use super::super::Client;

/// The settings generation last pushed to the render thread (`0` = never; the store starts
/// at 1).
#[derive(Debug, Default)]
pub(crate) struct SlimArmFixState {
    seen: u64,
}

impl Client {
    /// `driver.rs` `Client::frame`, next to the 1.7 Animations camera hook, before anything of
    /// the frame is drawn: pushes the switch when the settings changed.
    pub(crate) fn slim_arm_fix_frame(&mut self) {
        let generation = self.mods.settings.generation();
        if self.slim_arm_fix.seen == generation {
            return;
        }
        self.slim_arm_fix.seen = generation;
        biped::set_slim_arm_fix(self.mods.settings.enabled(DESCRIPTOR.id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};

    /// A client on the real assets. `None` = skip without the vanilla jar (`MC_JARS_DIR`).
    fn client() -> Option<(Client, tempfile::TempDir)> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("SKIP: no vanilla jar in this checkout");
            return None;
        }
        let client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        Some((client, dir))
    }

    /// On by default; the switch reaches the thread's player models on the next frame, and only
    /// when the settings change.
    #[test]
    fn the_frame_hook_hands_the_switch_to_the_player_models() {
        let Some((mut client, _dir)) = client() else {
            return;
        };
        biped::set_slim_arm_fix(false);
        client.slim_arm_fix_frame();
        assert!(biped::slim_arm_fix(), "on by default");

        client.mods.settings.set_enabled(DESCRIPTOR.id, false);
        client.slim_arm_fix_frame();
        assert!(!biped::slim_arm_fix());

        // No settings change, no push: something else setting it is left alone.
        biped::set_slim_arm_fix(true);
        client.slim_arm_fix_frame();
        assert!(biped::slim_arm_fix());
        biped::set_slim_arm_fix(false);
    }
}
