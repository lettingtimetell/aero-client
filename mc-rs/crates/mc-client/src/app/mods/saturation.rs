//! Saturation (`mc_mods::mods::saturation`), the client half: hands the switch and its "Show the
//! number" option to the HUD.
//!
//! The drawing is `mc_ui::screens::hud` (`Hud::saturation_overlay`): the hunger bar's yellow
//! outline and the number, from the food level and saturation the server last sent
//! (`PlayerHud`, both versions' `S06PacketUpdateHealth`). Nothing is sent and nothing else about
//! the game changes.

use mc_mods::mods::saturation::{DESCRIPTOR, SHOW_NUMBER};
use mc_mods::ModSettings;
use mc_ui::screens::hud::SaturationOverlay;

use super::super::Client;

/// What the HUD draws for these settings: nothing unless the mod is on, and the number only
/// with it.
pub(crate) fn overlay(settings: &ModSettings) -> SaturationOverlay {
    let enabled = settings.enabled(DESCRIPTOR.id);
    SaturationOverlay {
        enabled,
        show_number: enabled && settings.bool(DESCRIPTOR.id, SHOW_NUMBER),
    }
}

impl Client {
    /// `driver.rs` `Client::frame`, after the HUD mods' frame hook and before the UI is built:
    /// the switches reach the HUD every frame, so a `Hud` put back by a replay's checkpoint
    /// restore cannot keep an old value. They come from the framework's snapshot, which reads
    /// the store again only when its generation moved.
    pub(crate) fn saturation_frame(&mut self) {
        self.mods.refresh_snapshot();
        self.hud.saturation_overlay = self.mods.snapshot.saturation;
    }
}

#[cfg(test)]
mod tests {
    use mc_ui::screen_stack::ScreenCtx;
    use mc_ui::widget::DrawList;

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

    /// Off by default; the number only with the mod on.
    #[test]
    fn the_overlay_follows_the_switch_and_the_number_needs_it() {
        let mut settings = ModSettings::new();
        assert!(!DESCRIPTOR.default_enabled);
        assert_eq!(overlay(&settings), SaturationOverlay::default());
        settings.set_bool(DESCRIPTOR.id, SHOW_NUMBER, true);
        assert_eq!(
            overlay(&settings),
            SaturationOverlay::default(),
            "the number needs the mod"
        );
        settings.set_enabled(DESCRIPTOR.id, true);
        assert_eq!(
            overlay(&settings),
            SaturationOverlay {
                enabled: true,
                show_number: true,
            }
        );
        settings.set_bool(DESCRIPTOR.id, SHOW_NUMBER, false);
        assert_eq!(
            overlay(&settings),
            SaturationOverlay {
                enabled: true,
                show_number: false,
            }
        );
    }

    /// The frame hook hands the switches to the HUD, and again on every frame: a `Hud` copied
    /// back over the live one is corrected on the next frame.
    #[test]
    fn the_frame_hook_hands_the_switches_to_the_hud() {
        let Some((mut client, _dir)) = client() else {
            return;
        };
        client.saturation_frame();
        assert_eq!(
            client.hud.saturation_overlay,
            SaturationOverlay::default(),
            "off by default"
        );

        client.mods.settings.set_enabled(DESCRIPTOR.id, true);
        client
            .mods
            .settings
            .set_bool(DESCRIPTOR.id, SHOW_NUMBER, true);
        client.saturation_frame();
        let on = SaturationOverlay {
            enabled: true,
            show_number: true,
        };
        assert_eq!(client.hud.saturation_overlay, on);

        client.hud.saturation_overlay = SaturationOverlay::default();
        client.saturation_frame();
        assert_eq!(client.hud.saturation_overlay, on, "put back the next frame");

        client.mods.settings.set_enabled(DESCRIPTOR.id, false);
        client.saturation_frame();
        assert_eq!(client.hud.saturation_overlay, SaturationOverlay::default());
    }

    /// From the mod menu's switches to the HUD the client draws: on, the bar changes while there
    /// is saturation and is vanilla's without it; the number adds to it; off is vanilla again.
    #[test]
    fn the_client_draws_the_yellow_only_with_the_mod_on() {
        let Some((mut client, _dir)) = client() else {
            return;
        };
        let ctx = ScreenCtx::new(client.screen_resolution(854, 480), 0.0);
        client.player_hud.survival = true;
        client.player_hud.food = 20;
        let draw = |client: &mut Client, saturation: f32| {
            client.player_hud.saturation = saturation;
            // `Client::frame`: the mod hooks, then `build_ui` draws the vanilla HUD.
            client.saturation_frame();
            let mut list = DrawList::new();
            client
                .hud
                .draw(&mut list, &mut client.font, None, &ctx, &client.player_hud);
            list
        };
        let off = draw(&mut client, 5.0);
        let off_empty = draw(&mut client, 0.0);

        client.mods.settings.set_enabled(DESCRIPTOR.id, true);
        let on = draw(&mut client, 5.0);
        assert!(on != off, "on: the outline is drawn");
        assert!(
            draw(&mut client, 0.0) == off_empty,
            "no saturation: vanilla's bar"
        );

        client
            .mods
            .settings
            .set_bool(DESCRIPTOR.id, SHOW_NUMBER, true);
        assert!(draw(&mut client, 5.0) != on, "the number is drawn");

        client.mods.settings.set_enabled(DESCRIPTOR.id, false);
        assert!(draw(&mut client, 5.0) == off, "off: vanilla's bar");
    }
}
