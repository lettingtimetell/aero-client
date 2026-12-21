//! HitFix (`mc_mods::mods::hitfix`), the client half: the player's switch, which the frame's
//! drain reads, and the F3 line.
//!
//! The frame's drain is `Client::drain_v5_in_frame` (`app/net_v5.rs`); the server's switch and
//! its messages are `net/hitfix.rs` and `net/task_v5.rs`. A 1.8.9 session is never touched.

use mc_mods::mods::hitfix::DESCRIPTOR;

use super::super::Client;

/// The switch as last read, and the settings generation it was read at (`0` = never; the
/// store starts at 1).
#[derive(Debug, Default)]
pub(crate) struct HitFixState {
    seen: u64,
    on: bool,
}

impl Client {
    /// The player's switch, read again only after the settings changed.
    pub(crate) fn hitfix_setting(&mut self) -> bool {
        let generation = self.mods.settings.generation();
        if self.hitfix.seen != generation {
            self.hitfix.seen = generation;
            self.hitfix.on = self.mods.settings.enabled(DESCRIPTOR.id);
        }
        self.hitfix.on
    }

    /// The F3 line: `None` without a live 1.7.10 connection.
    pub(crate) fn hitfix_debug_line(&self) -> Option<String> {
        let session = self.session.as_ref()?;
        if !session.pulls_v5_in_tick() {
            return None;
        }
        let state = if !self.mods.settings.enabled(DESCRIPTOR.id) {
            "off"
        } else if session.hitfix().off_by_server() {
            "off (server)"
        } else {
            "on"
        };
        Some(format!("HitFix: {state}"))
    }
}

#[cfg(test)]
mod tests {
    use mc_version::GameVersion;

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

    /// The switch follows the settings; the F3 line shows it, and the server's switch, for a live
    /// 1.7.10 connection only.
    #[test]
    fn the_switch_follows_the_settings_and_f3_shows_it_for_1_7_10() {
        let Some((mut client, _dir)) = client() else {
            return;
        };
        // No session: no line.
        assert_eq!(client.hitfix_debug_line(), None);
        assert!(client.hitfix_setting(), "on by default");

        let (handle, _to_game, _to_net) = NetHandle::new_pair();
        client.session = Some(Session::with_version(
            handle,
            JoinSettings::default(),
            GameVersion::V1_7_10,
        ));
        assert_eq!(client.hitfix_debug_line().as_deref(), Some("HitFix: on"));
        client.mods.settings.set_enabled(DESCRIPTOR.id, false);
        assert!(!client.hitfix_setting());
        assert_eq!(client.hitfix_debug_line().as_deref(), Some("HitFix: off"));
        client.mods.settings.set_enabled(DESCRIPTOR.id, true);
        assert!(client.hitfix_setting());
        assert_eq!(client.hitfix_debug_line().as_deref(), Some("HitFix: on"));
        client
            .session()
            .expect("session")
            .hitfix()
            .set_off_by_server(true);
        assert_eq!(
            client.hitfix_debug_line().as_deref(),
            Some("HitFix: off (server)")
        );
        // The player's off wins over the server's.
        client.mods.settings.set_enabled(DESCRIPTOR.id, false);
        assert_eq!(client.hitfix_debug_line().as_deref(), Some("HitFix: off"));

        // A 1.8.9 session: F3 has no line.
        let (handle, _to_game, _to_net) = NetHandle::new_pair();
        client.session = Some(Session::with_version(
            handle,
            JoinSettings::default(),
            GameVersion::V1_8_9,
        ));
        assert_eq!(client.hitfix_debug_line(), None);

        // A replay of a 1.7.10 session: no connection, no line.
        client.session = Some(Session::with_version(
            NetHandle::driven(),
            JoinSettings::default(),
            GameVersion::V1_7_10,
        ));
        assert_eq!(client.hitfix_debug_line(), None);
    }
}
