//! Independent container and bottom-HUD sizing. Input and rendering share one resolution.
use std::cell::Cell;

use mc_mods::ModSettings;
use mc_ui::widget::ScaledResolution;

use super::super::{Client, Ui};

/// Cached choice indices; a settings-generation check keeps catalog scans out of each draw.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct GuiScaleSnapshot {
    seen: u64,
    enabled: bool,
    inventory: usize,
    hotbar: usize,
}

impl GuiScaleSnapshot {
    fn read(cache: &Cell<Self>, settings: &ModSettings) -> Self {
        let mut value = cache.get();
        if value.seen != settings.generation() {
            value = Self {
                seen: settings.generation(),
                enabled: settings.enabled("independent_gui"),
                inventory: settings.choice("independent_gui", "inventory_scale"),
                hotbar: settings.choice("independent_gui", "hotbar_scale"),
            };
            cache.set(value);
        }
        value
    }

    fn scale(self, choice: usize, global: i32) -> i32 {
        if !self.enabled {
            return global;
        }
        mc_mods::mods::independent_gui::gui_scale(choice).unwrap_or(global)
    }
}

impl Client {
    /// Layout and pointer space for the currently open screen. The global HUD stays separate.
    pub(crate) fn screen_resolution(&self, width: u32, height: u32) -> ScaledResolution {
        let snapshot = GuiScaleSnapshot::read(&self.gui_scaling, &self.mods.settings);
        let scale = if matches!(self.ui, Ui::Container(_) | Ui::Creative(_)) {
            snapshot.scale(snapshot.inventory, self.settings.gui_scale)
        } else {
            self.settings.gui_scale
        };
        ScaledResolution::on_monitor(
            width,
            height,
            scale,
            self.assets.language.is_unicode() || self.settings.force_unicode_font,
            self.gui_monitor_height(width, height),
        )
    }

    /// Resolution for the hotbar and its attached stats, captions and spectator bar.
    pub(crate) fn hotbar_resolution(&self, width: u32, height: u32) -> ScaledResolution {
        let snapshot = GuiScaleSnapshot::read(&self.gui_scaling, &self.mods.settings);
        ScaledResolution::on_monitor(
            width,
            height,
            snapshot.scale(snapshot.hotbar, self.settings.gui_scale),
            self.assets.language.is_unicode() || self.settings.force_unicode_font,
            self.gui_monitor_height(width, height),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_mods::OptionValue;

    #[test]
    fn independent_choices_follow_defaults_toggle_and_settings_changes() {
        let mut settings = ModSettings::new();
        let cache = Cell::default();
        settings.set_value("independent_gui", "inventory_scale", OptionValue::Choice(4));
        settings.set_value("independent_gui", "hotbar_scale", OptionValue::Choice(1));
        let off = GuiScaleSnapshot::read(&cache, &settings);
        assert_eq!(off.scale(off.inventory, 3), 3);
        assert_eq!(off.scale(off.hotbar, 3), 3);
        settings.set_enabled("independent_gui", true);
        let on = GuiScaleSnapshot::read(&cache, &settings);
        assert_eq!(on.scale(on.inventory, 3), 0);
        assert_eq!(on.scale(on.hotbar, 3), 1);
        assert_eq!(on.scale(0, 2), 2);
        settings.set_enabled("independent_gui", false);
        let disabled = GuiScaleSnapshot::read(&cache, &settings);
        assert_eq!(disabled.scale(disabled.hotbar, 2), 2);
    }
    /// An offline client with the vanilla assets, or `None` (and a note) without them.
    fn client() -> Option<(Client, tempfile::TempDir)> {
        use crate::app::config::{ClientConfig, LoginMode};

        let dir = tempfile::tempdir().unwrap();
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("ScaleTest".into()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout");
            return None;
        }
        Some((Client::new(config, &mut |_, _| {}).unwrap(), dir))
    }

    /// Every GUI surface follows the monitor the shell reports: none yet is a 1080-line one, a
    /// window moved to a monitor of another height is rescaled, the same monitor changes nothing.
    #[test]
    fn every_surface_follows_the_monitor_the_window_is_on() {
        use mc_render::ShellApp;

        let Some((mut client, _dir)) = client() else {
            return;
        };
        client.mods.settings.set_enabled("independent_gui", true);
        client
            .mods
            .settings
            .set_choice("independent_gui", "inventory_scale", 3);
        client
            .mods
            .settings
            .set_choice("independent_gui", "hotbar_scale", 1);
        client.ui = Ui::Container(Box::new(
            mc_ui::screens::container::ContainerScreen::player(0),
        ));
        let surfaces = |client: &Client, w: u32, h: u32| {
            [
                client.resolution(w, h),
                client.screen_resolution(w, h),
                client.hotbar_resolution(w, h),
            ]
        };
        let on = |gui_scale: i32, w: u32, h: u32, monitor: u32| {
            [gui_scale, 3, 1].map(|s| ScaledResolution::on_monitor(w, h, s, false, monitor))
        };
        let windows = [(2560, 1440), (1920, 1080), (1280, 720), (2560, 1377)];
        for gui_scale in [0, 1, 2, 3] {
            client.settings.gui_scale = gui_scale;
            client.monitor_size_changed(None);
            for (w, h) in windows {
                assert_eq!(surfaces(&client, w, h), on(gui_scale, w, h, 1080));
                assert_eq!(
                    client.resolution(w, h),
                    ScaledResolution::new(w, h, gui_scale, false),
                    "no monitor: the sizes of a 1080-line one"
                );
            }
            for (monitor, height) in [
                ((2560, 1440), 1440),
                ((2560, 1440), 1440),
                ((3840, 2160), 2160),
                ((1440, 2560), 1440),
                ((1920, 1080), 1080),
            ] {
                client.monitor_size_changed(Some(monitor));
                for (w, h) in windows {
                    assert_eq!(
                        surfaces(&client, w, h),
                        on(gui_scale, w, h, height),
                        "{w}x{h} on {monitor:?} at {gui_scale}"
                    );
                }
            }
        }
        // Full screen on a 1440p monitor is a 1080p one's layout.
        client.settings.gui_scale = 2;
        client.monitor_size_changed(Some((2560, 1440)));
        let full = client.resolution(2560, 1440);
        assert_eq!((full.scaled_width(), full.scaled_height()), (960, 540));
        // The mod menu and the HUD editor measure in the same pixels.
        client.mods.menu_live = true;
        client.mod_menu_pointer((100.0, 50.0), full);
        assert_eq!(
            client.mods.menu_gui,
            ((960.0, 540.0), (8.0_f64 / 3.0) as f32)
        );
    }

    /// A video export rendered at its own size follows that size: 720p to 4K show the same GUI. An
    /// export at the window's own size shows the window's.
    #[test]
    fn an_exports_gui_follows_its_own_height() {
        use mc_mods::mods::replay::ids::EXPORT_RESOLUTION;
        use mc_render::ShellApp;

        let Some((mut client, _dir)) = client() else {
            return;
        };
        client.settings.gui_scale = 2;
        client.monitor_size_changed(Some((2560, 1440)));
        // 720p, 1080p, 1440p, 4K.
        for (choice, size) in [
            (1, (1280, 720)),
            (2, (1920, 1080)),
            (3, (2560, 1440)),
            (4, (3840, 2160)),
        ] {
            client.tw_export_window_for_test((1600, 901));
            client
                .mods
                .settings
                .set_choice("replay", EXPORT_RESOLUTION, choice);
            client.tw_export_start_for_test();
            assert_eq!(client.tw_export_offscreen_size(), Some(size));
            let r = client.resolution(size.0, size.1);
            assert_eq!((r.scaled_width(), r.scaled_height()), (960, 540));
            assert_eq!(r.pixel_scale(), f64::from(size.1) / 540.0);
            // Any other frame (the window's, while the switch is pending) keeps the monitor's.
            assert_eq!(client.gui_monitor_height(1600, 901), 1440);
        }
        // "Window size" (choice 0): the GUI the window shows.
        client
            .mods
            .settings
            .set_choice("replay", EXPORT_RESOLUTION, 0);
        client.tw_export_start_for_test();
        assert_eq!(client.tw_export_offscreen_size(), Some((1600, 900)));
        assert_eq!(client.gui_monitor_height(1600, 900), 1440);
        // A window that happens to be as large as the export does not change that: 1080p on a
        // 1440-line monitor is a 1080p video, not the window.
        client.tw_export_window_for_test((1920, 1080));
        client
            .mods
            .settings
            .set_choice("replay", EXPORT_RESOLUTION, 2);
        client.tw_export_start_for_test();
        let r = client.resolution(1920, 1080);
        assert_eq!((r.scaled_width(), r.scaled_height()), (960, 540));
        assert_eq!(r.pixel_scale(), 2.0);
        // The export's GUI stays what it was when it started, whatever monitor the window is dragged
        // to meanwhile.
        client.monitor_size_changed(Some((3840, 2160)));
        assert_eq!(client.resolution(1920, 1080), r);
        client
            .mods
            .settings
            .set_choice("replay", EXPORT_RESOLUTION, 0);
        client.tw_export_start_for_test();
        assert_eq!(client.gui_monitor_height(1920, 1080), 2160);
        client.monitor_size_changed(Some((2560, 1440)));
        assert_eq!(client.gui_monitor_height(1920, 1080), 2160);
    }

    #[test]
    fn independent_container_input_click_drag_and_resize_use_the_draw_resolution() {
        use crate::app::config::{ClientConfig, LoginMode};
        use mc_protocol::item::ItemStack;
        use mc_ui::screen_stack::{Screen, ScreenCtx};
        use mc_ui::screens::container::ContainerScreen;
        use winit::event::MouseButton;

        let dir = tempfile::tempdir().unwrap();
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("ScaleTest".into()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        }
        let mut client = Client::new(config, &mut |_, _| {}).unwrap();
        client.settings.gui_scale = 3;
        client.mods.settings.set_enabled("independent_gui", true);
        client
            .mods
            .settings
            .set_choice("independent_gui", "inventory_scale", 4);
        client
            .mods
            .settings
            .set_choice("independent_gui", "hotbar_scale", 1);
        let mut screen = ContainerScreen::chest(1, 3, "Scale test");
        screen.container.set_slot_contents(
            0,
            Some(ItemStack {
                item_id: 1,
                count: 8,
                damage: 0,
                nbt: None,
            }),
        );
        client.ui = Ui::Container(Box::new(screen));
        let (width, height) = (1921, 1081);
        let resolution = client.screen_resolution(width, height);
        assert_eq!(resolution.scale_factor(), 4);
        assert_eq!(client.resolution(width, height).scale_factor(), 3);
        assert_eq!(client.hotbar_resolution(width, height).scale_factor(), 1);
        let ctx = ScreenCtx::new(resolution, 0.0);
        let mut layout = ContainerScreen::chest(1, 3, "Scale test");
        layout.init(&ctx);
        let physical_slot = |id: usize| {
            let slot = layout.container.slots()[id];
            let gx = layout.gui_left() + slot.x + 8;
            let gy = layout.gui_top() + slot.y + 8;
            (
                (gx as f64 + 0.5) * width as f64 / ctx.width as f64,
                (gy as f64 + 0.5) * height as f64 / ctx.height as f64,
            )
        };
        let mut input = mc_render::InputState::new();
        // A closing mod menu can still be alive after a container has opened underneath it.
        client.mods.menu_live = true;
        let (x, y) = physical_slot(0);
        input.on_cursor_moved(x, y);
        input.on_mouse_button(MouseButton::Left, true);
        client.handle_screen_input(&mut input, width, height);
        let global = client.resolution(width, height);
        assert_eq!(
            client.mods.menu_gui,
            (
                (global.scaled_width() as f32, global.scaled_height() as f32),
                global.scale_factor() as f32,
            ),
            "closing mod-menu geometry remains in global HUD space"
        );
        let Ui::Container(screen) = &client.ui else {
            panic!("container closed");
        };
        assert_eq!(
            screen.container.cursor().map(|s| s.count),
            Some(8),
            "first click before any draw hits the visible slot"
        );
        assert_eq!(
            screen.slot_at_position(client.cursor.0, client.cursor.1),
            Some(0)
        );
        input.on_mouse_button(MouseButton::Left, false);
        client.handle_screen_input(&mut input, width, height);
        let (x, y) = physical_slot(1);
        input.on_cursor_moved(x, y);
        input.on_mouse_button(MouseButton::Left, true);
        client.handle_screen_input(&mut input, width, height);
        // java: the press only arms the drag. `GuiScreen.handleMouseInput` reaches
        // `mouseClickMove` from LWJGL move events alone (`:631-635`), so slot 1 joins the drag
        // only through movement over it after the press, as a real drag's first pixels are. One
        // physical pixel stays inside slot 1 at this scale.
        input.on_cursor_moved(x + 1.0, y);
        client.handle_screen_input(&mut input, width, height);
        let (x, y) = physical_slot(2);
        input.on_cursor_moved(x, y);
        client.handle_screen_input(&mut input, width, height);
        input.on_mouse_button(MouseButton::Left, false);
        client.handle_screen_input(&mut input, width, height);
        let Ui::Container(screen) = &client.ui else {
            panic!("container closed");
        };
        assert_eq!(screen.container.slot_stack(1).map(|s| s.count), Some(4));
        assert_eq!(screen.container.slot_stack(2).map(|s| s.count), Some(4));
        assert!(screen.container.cursor().is_none());

        // A still click stays one ordinary click at the independent scale: pick slot 2 up, then
        // a still shift-click with that stack on empty slot 0 is `mouseReleased`'s mode 1, which
        // transfers nothing (a drag would have placed the stack there).
        let (x, y) = physical_slot(2);
        input.on_cursor_moved(x, y);
        client.handle_screen_input(&mut input, width, height);
        input.on_mouse_button(MouseButton::Left, true);
        client.handle_screen_input(&mut input, width, height);
        input.on_mouse_button(MouseButton::Left, false);
        client.handle_screen_input(&mut input, width, height);
        let (x, y) = physical_slot(0);
        input.on_cursor_moved(x, y);
        client.handle_screen_input(&mut input, width, height);
        client
            .keyboard
            .push(winit::keyboard::KeyCode::ShiftLeft, true, false, None);
        input.on_mouse_button(MouseButton::Left, true);
        client.handle_screen_input(&mut input, width, height);
        client.handle_screen_input(&mut input, width, height);
        input.on_mouse_button(MouseButton::Left, false);
        client.handle_screen_input(&mut input, width, height);
        client
            .keyboard
            .push(winit::keyboard::KeyCode::ShiftLeft, false, false, None);
        let Ui::Container(screen) = &client.ui else {
            panic!("container closed");
        };
        assert_eq!(screen.container.slot_stack(0), None);
        assert_eq!(screen.container.cursor().map(|s| s.count), Some(4));

        client.handle_screen_input(&mut input, 800, 600);
        let resized = client.screen_resolution(800, 600);
        assert_eq!(resized.scale_factor(), 2);
        let Ui::Container(screen) = &client.ui else {
            panic!("container closed");
        };
        assert_eq!(screen.gui_left(), (resized.scaled_width() - 176) / 2);
        client.ui = Ui::InGame;
        assert_eq!(
            client.screen_resolution(width, height),
            client.resolution(width, height),
            "closing a container restores the normal screen space"
        );
        assert_eq!(client.hotbar_resolution(width, height).scale_factor(), 1);
        client.mods.settings.set_enabled("independent_gui", false);
        assert_eq!(
            client.screen_resolution(width, height),
            client.resolution(width, height)
        );
        assert_eq!(
            client.hotbar_resolution(width, height),
            client.resolution(width, height)
        );
    }
}
