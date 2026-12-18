//! Quick Respawn (`mc_mods::mods::quick_respawn`), the client half: which death screens get a
//! Respawn button that works at once (`GameOverScreen::with_respawn_at_once`).
//!
//! Vanilla's death screen ignores clicks for its first second, so the click that killed you
//! cannot also press a button. Only Respawn skips that wait here: Title screen (which asks
//! first anyway) and hardcore's Leave server keep it, so a stray click still never takes the
//! player off the server.
//!
//! A Respawn click sends `C16PacketClientStatus(PERFORM_RESPAWN)` and asks for no screen; while
//! the server has not answered the player is still dead, so a fresh death screen comes back
//! (`GuiGameOver` again, as in vanilla). That one keeps vanilla's wait, so the Respawn packet
//! still goes out at most once a second after the first: only the first click of each death is
//! quicker. A vanilla server takes the packet whenever the player is dead
//! (`NetHandlerPlayServer.processClientStatus` asks only `getHealth() <= 0`), in 1.7.10 too.

use mc_mods::mods::quick_respawn::DESCRIPTOR;

use super::super::Client;

#[derive(Debug, Default)]
pub(crate) struct QuickRespawnState {
    /// A Respawn click already sent the packet in this death: the death screens shown until
    /// the player is alive again keep vanilla's wait.
    sent: bool,
}

impl Client {
    /// Whether a death screen opened now gets a Respawn button that works at once.
    pub(crate) fn quick_respawn_at_once(&self) -> bool {
        !self.quick_respawn.sent && self.mods.settings.enabled(DESCRIPTOR.id)
    }

    /// `Action::Respawn`, after the packet is sent.
    pub(crate) fn quick_respawn_sent(&mut self) {
        self.quick_respawn.sent = true;
    }

    /// Per world tick: once the player is alive again (or gone), the next death is a new one.
    pub(crate) fn quick_respawn_tick(&mut self) {
        if self.quick_respawn.sent && !self.player_is_dead() {
            self.quick_respawn.sent = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use mc_protocol::play::c2s::ClientStatusAction;
    use mc_protocol::play::{s2c, C2SPlay, S2CPlay};
    use mc_ui::screen_stack::ScreenCtx;
    use mc_ui::screens::Action;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};
    use crate::app::driver::Ui;
    use crate::net::{NetHandle, ToGame, ToNet};
    use crate::session::{JoinSettings, Session};

    /// A client on the real assets, in a world with no socket behind it. `None` = skip without
    /// the vanilla jar (`MC_JARS_DIR`).
    fn client_in_game() -> Option<(Client, tempfile::TempDir, UnboundedReceiver<ToNet>)> {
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
        let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        let (handle, to_game, to_net) = NetHandle::new_pair();
        let mut session = Session::new(handle, JoinSettings::default());
        to_game
            .try_send(ToGame::Packet(S2CPlay::JoinGame(s2c::JoinGame {
                entity_id: 1,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 2,
                max_players: 20,
                level_type: "default".into(),
                reduced_debug_info: false,
            })))
            .expect("channel");
        session.poll(16);
        client.session = Some(session);
        client.ui = Ui::InGame;
        Some((client, dir, to_net))
    }

    /// How many `C16PacketClientStatus(PERFORM_RESPAWN)` went out since the last call.
    fn respawn_packets(to_net: &mut UnboundedReceiver<ToNet>) -> usize {
        let mut count = 0;
        while let Ok(message) = to_net.try_recv() {
            if let ToNet::Send(C2SPlay::ClientStatus(status)) = message {
                count += usize::from(status.action == ClientStatusAction::PerformRespawn);
            }
        }
        count
    }

    /// Clicks the death screen's Respawn button where it is drawn.
    fn click_respawn(client: &mut Client) -> Action {
        let ctx = ScreenCtx::new(client.resolution(854, 480), 0.0);
        let language = client.assets.language.clone();
        let Ui::GameOver(screen) = &mut client.ui else {
            panic!("no death screen up");
        };
        screen.init(&ctx, &language);
        let (x, y) = (ctx.width / 2, ctx.height / 4 + 72 + 10);
        screen.mouse_clicked(x, y, 0)
    }

    fn set_health(client: &mut Client, health: f32) {
        client
            .session_mut()
            .expect("session")
            .state_mut()
            .local
            .health = health;
    }

    #[test]
    fn respawn_works_at_once_for_the_first_click_of_each_death() {
        let Some((mut client, _dir, mut to_net)) = client_in_game() else {
            return;
        };
        let _ = respawn_packets(&mut to_net);
        set_health(&mut client, 0.0);
        assert!(client.player_is_dead());

        // On by default: the death screen raised by the tick takes the first click at once.
        assert!(client.quick_respawn_at_once());
        client.show_screen(None);
        let action = click_respawn(&mut client);
        assert_eq!(action, Action::Respawn);
        {
            let Ui::GameOver(screen) = &client.ui else {
                panic!("death screen");
            };
            assert!(screen.respawn_enabled());
            assert!(!screen.buttons_enabled(), "Title screen still waits");
        }
        client.handle_action(action);
        assert_eq!(respawn_packets(&mut to_net), 1);

        // Still dead until the server answers: the death screen that comes back waits a second
        // as vanilla's does, so a second click does nothing.
        assert!(!client.quick_respawn_at_once());
        assert_eq!(click_respawn(&mut client), Action::None);
        assert_eq!(respawn_packets(&mut to_net), 0);

        // Alive again: the next death is quick again.
        set_health(&mut client, 20.0);
        client.quick_respawn_tick();
        assert!(client.quick_respawn_at_once());

        // Off: vanilla, the first second's clicks are ignored.
        client.mods.settings.set_enabled(DESCRIPTOR.id, false);
        set_health(&mut client, 0.0);
        assert!(!client.quick_respawn_at_once());
        client.show_screen(None);
        assert_eq!(click_respawn(&mut client), Action::None);
        assert_eq!(respawn_packets(&mut to_net), 0);
    }
}
