//! XP Orb Fix (`mc_mods::mods::xp_orb_fix`), the client half: hands the switch to the entity
//! tracker that moves XP orbs between the server's position updates.
//!
//! Vanilla's `EntityXPOrb.onUpdate` pulls an orb toward `closestPlayer.posY +
//! getEyeHeight()`, so orbs fly into the player's face; 1.7.10's does the same. With the fix
//! the tracker pulls them toward the middle of the body instead
//! (`EntityTracker::set_xp_orbs_aim_at_body`). Only the orbs' path on this screen changes: the
//! server moves its own orbs and decides when one is picked up, and nothing is sent.

use mc_mods::mods::xp_orb_fix::DESCRIPTOR;

use super::super::Client;

/// The switch as last read, and the settings generation it was read at (`0` = never; the
/// store starts at 1).
#[derive(Debug, Default)]
pub(crate) struct XpOrbFixState {
    seen: u64,
    on: bool,
}

impl Client {
    /// Per world tick, before the entities move: the tracker of this tick's session (a new
    /// connection brings a new one) gets the switch.
    pub(crate) fn xp_orb_fix_tick(&mut self) {
        let generation = self.mods.settings.generation();
        if self.xp_orb_fix.seen != generation {
            self.xp_orb_fix.seen = generation;
            self.xp_orb_fix.on = self.mods.settings.enabled(DESCRIPTOR.id);
        }
        let on = self.xp_orb_fix.on;
        if let Some(session) = self.session.as_mut() {
            session.state_mut().entities.set_xp_orbs_aim_at_body(on);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};
    use crate::net::NetHandle;
    use crate::session::{JoinSettings, Session};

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

    #[test]
    fn the_tick_hook_hands_the_switch_to_each_sessions_tracker() {
        let Some((mut client, _dir)) = client() else {
            return;
        };
        // No session: nothing to do.
        client.xp_orb_fix_tick();

        let (handle, _to_game, _to_net) = NetHandle::new_pair();
        client.session = Some(Session::new(handle, JoinSettings::default()));
        let aims_at_body = |client: &Client| {
            client
                .session()
                .expect("session")
                .state()
                .entities
                .xp_orbs_aim_at_body()
        };
        assert!(!aims_at_body(&client), "a new tracker starts vanilla");
        client.xp_orb_fix_tick();
        assert!(aims_at_body(&client), "on by default");

        client.mods.settings.set_enabled(DESCRIPTOR.id, false);
        client.xp_orb_fix_tick();
        assert!(!aims_at_body(&client));

        // A new connection's tracker gets the switch on the next tick.
        client.mods.settings.set_enabled(DESCRIPTOR.id, true);
        let (handle, _to_game, _to_net) = NetHandle::new_pair();
        client.session = Some(Session::new(handle, JoinSettings::default()));
        client.xp_orb_fix_tick();
        assert!(aims_at_body(&client));
    }
}
