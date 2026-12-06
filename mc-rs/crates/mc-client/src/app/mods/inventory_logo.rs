//! The Aero Client logo in container screens: the title screen's "Aero Client" wordmark, small
//! and faint in the bottom-right corner while an inventory, a chest or another container is open
//! (`mc_ui::screens::container::inventory_logo` places and draws it). Here it is rasterised in
//! the title screen's "Logo style" at the open screen's GUI scale, uploaded into the GUI's
//! renderer, and handed to the screen before it draws. The Aero Title Screen mod's "Logo in
//! inventories" option (on by default) switches it off.
//!
//! Cost while a container screen is open: a settings-generation compare and a cached-line test
//! per frame; the line is rasterised again only when the GUI scale or the logo style changes.
//! Other screens: one enum test.

use mc_assets::TextureMetadata;
use mc_mods::ModSettings;
use mc_render::Gpu;
use mc_ui::screen_stack::ScreenCtx;
use mc_ui::screens::aero_title::font::{LogoStyle, TitleFont};
use mc_ui::screens::aero_title::TITLE;
use mc_ui::screens::container::inventory_logo::{self, InventoryLogo};
use mc_ui::widget::{UiRenderer, UiTexture};

use super::super::{Client, Ui};

/// The option and the logo style, read again only when the settings change.
#[derive(Debug, Default, Clone, Copy)]
struct Snapshot {
    seen: u64,
    on: bool,
    style: LogoStyle,
}

/// The rasterised logo (CPU), kept across container screens, and whether the GUI's renderer
/// holds it.
#[derive(Debug, Default)]
pub(crate) struct InventoryLogoState {
    snapshot: Snapshot,
    font: Option<TitleFont>,
    key: Option<UiTexture>,
    uploaded: bool,
}

impl InventoryLogoState {
    fn read(&mut self, settings: &ModSettings) -> Snapshot {
        if self.snapshot.seen != settings.generation() {
            self.snapshot = Snapshot {
                seen: settings.generation(),
                on: settings.enabled(inventory_logo::MOD)
                    && settings.bool(inventory_logo::MOD, inventory_logo::OPTION),
                style: LogoStyle::from_settings(settings),
            };
        }
        self.snapshot
    }

    /// The logo for a container screen of `ctx`'s size, or `None` while the option is off (or
    /// the font did not parse).
    pub(crate) fn logo_for(
        &mut self,
        settings: &ModSettings,
        ctx: &ScreenCtx,
    ) -> Option<InventoryLogo> {
        let snapshot = self.read(settings);
        if !snapshot.on {
            return None;
        }
        let font = self
            .font
            .get_or_insert_with(|| TitleFont::for_style(snapshot.style));
        font.set_style(snapshot.style);
        let pixel_scale = ctx.resolution.pixel_scale() as f32;
        if !font.prepare(TITLE, inventory_logo::EM_GUI * pixel_scale) {
            return None;
        }
        Some(InventoryLogo {
            pixel_scale,
            line: font.placement()?,
            look: font.look(),
            underline: snapshot.style.underline(),
        })
    }

    /// Before the GUI list is submitted: upload the bitmap when it changed or the renderer lost
    /// it (a resource reload builds a new one), and let it go once the option is off.
    pub(crate) fn upload(&mut self, gpu: &Gpu, renderer: &mut UiRenderer) {
        if !self.snapshot.on {
            if std::mem::take(&mut self.uploaded) {
                if let Some(key) = &self.key {
                    renderer.invalidate(key);
                }
            }
            self.font = None;
            return;
        }
        let Some(font) = self.font.as_mut() else {
            return;
        };
        let key = self.key.get_or_insert_with(inventory_logo::texture_key);
        if self.uploaded && !renderer.has_texture(key) {
            font.mark_dirty();
        }
        if let Some((rgba, width, height)) = font.take_upload() {
            let linear = TextureMetadata {
                blur: true,
                clamp: true,
                ..TextureMetadata::default()
            };
            renderer.upload_with_options(gpu, key.clone(), rgba, width, height, &linear);
            self.uploaded = true;
        }
    }
}

impl Client {
    /// Before the open screen draws: a container screen gets the logo (or none, with the option
    /// off). `ctx` is the screen's own (an inventory scale of its own included).
    pub(crate) fn inventory_logo_frame(&mut self, ctx: &ScreenCtx) {
        let slot = match &mut self.ui {
            Ui::Container(screen) => &mut screen.inventory_logo,
            Ui::Creative(screen) => &mut screen.inventory_logo,
            _ => return,
        };
        *slot = self.aero.inventory_logo.logo_for(&self.mods.settings, ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};
    use mc_mods::OptionValue;
    use mc_ui::screens::container::{ContainerScreen, CreativeScreen};
    use mc_ui::widget::ScaledResolution;

    fn window(width: u32, height: u32, gui_scale: i32) -> ScreenCtx {
        ScreenCtx::new(ScaledResolution::new(width, height, gui_scale, false), 0.0)
    }

    /// On by default, at the screen's scale, in the logo style; off, none; the line is made
    /// again only for a new scale or style.
    #[test]
    fn the_logo_follows_the_option_the_scale_and_the_style() {
        let mut settings = ModSettings::new();
        let mut state = InventoryLogoState::default();
        let at3 = state
            .logo_for(&settings, &window(1920, 1080, 3))
            .expect("on by default");
        assert_eq!(at3.pixel_scale, 3.0);
        assert_eq!(at3.line.em, inventory_logo::EM_GUI * 3.0);
        assert!(!at3.underline);
        assert_eq!(at3.look, LogoStyle::Italic.look());
        assert!(state.font.as_mut().unwrap().take_upload().is_some());
        let again = state.logo_for(&settings, &window(1920, 1080, 3));
        assert_eq!(again, Some(at3));
        assert!(
            state.font.as_mut().unwrap().take_upload().is_none(),
            "the same line"
        );
        let at2 = state
            .logo_for(&settings, &window(1920, 1080, 2))
            .expect("on");
        assert_eq!(at2.line.em, inventory_logo::EM_GUI * 2.0);
        assert!(state.font.as_mut().unwrap().take_upload().is_some());

        assert!(settings.set_value(inventory_logo::MOD, "logo_style", OptionValue::Choice(3)));
        let underline = state
            .logo_for(&settings, &window(1920, 1080, 2))
            .expect("on");
        assert!(underline.underline, "the Underline style");

        assert!(settings.set_value(
            inventory_logo::MOD,
            inventory_logo::OPTION,
            OptionValue::Bool(false)
        ));
        assert_eq!(state.logo_for(&settings, &window(1920, 1080, 2)), None);
    }

    /// A real offline client over a temporary game dir (skips without the vanilla jar).
    fn offline_client() -> Option<(Client, tempfile::TempDir)> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout");
            return None;
        }
        let client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        Some((client, dir))
    }

    /// The open container or creative screen gets the logo each frame, and none once the option
    /// is off.
    #[test]
    fn container_and_creative_screens_get_the_logo() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let ctx = window(1920, 1080, 3);
        client.ui = Ui::Container(Box::new(ContainerScreen::chest(1, 3, "Chest")));
        client.inventory_logo_frame(&ctx);
        let Ui::Container(screen) = &client.ui else {
            unreachable!("set above");
        };
        let logo = screen.inventory_logo.expect("on by default");
        assert_eq!(logo.pixel_scale, 3.0);

        client.ui = Ui::Creative(Box::new(CreativeScreen::new()));
        client.inventory_logo_frame(&ctx);
        assert!(matches!(&client.ui, Ui::Creative(screen) if screen.inventory_logo == Some(logo)));

        assert!(client.mods.settings.set_value(
            inventory_logo::MOD,
            inventory_logo::OPTION,
            OptionValue::Bool(false)
        ));
        client.inventory_logo_frame(&ctx);
        assert!(matches!(&client.ui, Ui::Creative(screen) if screen.inventory_logo.is_none()));
    }
}
