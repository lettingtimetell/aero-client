//! The worst frames in big fights.
//!
//! The container sheets PvP games open within seconds (the player's own
//! inventory, whose sheet also holds the potion icons of the HUD and of the potion-status mod;
//! chests, which servers also use for their menus and shops; the crafting and enchanting tables;
//! the anvil; the hopper and the dispenser, which some server menus use) are loaded at install,
//! like the unicode pages and entity sheets the driver already prewarms, instead of in the frame
//! that first draws them. Each first draw read the PNG from the packs, decoded it and uploaded
//! 256 KB on the main thread: 1.1 ms in the frame the server's chest menu opened in a recorded
//! game, and 27-103 ms whenever the disk was busy. Same keys, same pixels: only earlier.
//!
//! [`prewarm_gui_scales`] does the same for the pipelines that draw the GUI at a scale that is not
//! a whole number of pixels: they are built with the render stack on a monitor that has such
//! scales, and when the window moves to one.
//!
//! `MC_W19_O2_GUI_PREWARM=0` (read once) leaves every sheet to load at its first draw and the
//! pipelines to the first frame that needs them, as before.

use std::sync::OnceLock;

use mc_render::Gpu;
use mc_ui::widget::{UiPhase, UiRenderer, UiTexture};

/// The sheets [`prewarm_gui_textures`] loads, as the paths `UiTexture::gui` keys them by.
pub(crate) const PREWARMED_GUI_TEXTURES: [&str; 7] = [
    "textures/gui/container/inventory.png",
    "textures/gui/container/generic_54.png",
    "textures/gui/container/crafting_table.png",
    "textures/gui/container/enchanting_table.png",
    "textures/gui/container/anvil.png",
    "textures/gui/container/hopper.png",
    "textures/gui/container/dispenser.png",
];

fn gui_prewarm_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("MC_W19_O2_GUI_PREWARM").map_or(true, |v| v != "0"))
}

/// [`PREWARMED_GUI_TEXTURES`], or none of them with the prewarm switched off.
pub(crate) fn prewarmed_gui_textures() -> &'static [&'static str] {
    if gui_prewarm_enabled() {
        &PREWARMED_GUI_TEXTURES
    } else {
        &[]
    }
}

/// Load [`PREWARMED_GUI_TEXTURES`] into the GUI renderer. A sheet the packs lack is remembered as
/// missing, exactly as at its first draw; a resource-pack reload clears the renderer's textures
/// and the driver calls this again right after.
pub(crate) fn prewarm_gui_textures(
    renderer: &mut UiRenderer,
    gpu: &Gpu,
    resources: &mc_assets::ResourceManager,
) {
    for path in prewarmed_gui_textures() {
        let _ = renderer.ensure_texture(gpu, resources, &UiTexture::gui(path));
    }
}

/// Build the pipelines of the GUI's fractional scales, if a monitor `monitor_height` pixels high
/// has such scales (its height is not a multiple of 1080). The frame that first draws at one
/// would build all eleven on the main thread: with Independent GUI Scale, the first inventory
/// opened in a game. A new render stack needs them again; every other monitor has none.
pub(crate) fn prewarm_gui_scales(ui: &mut UiPhase, gpu: &Gpu, monitor_height: u32) {
    if gui_prewarm_enabled() {
        ui.prewarm_fractional_scales(gpu, monitor_height);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_ui::screens::container::ContainerArt;

    /// The prewarm only helps if its keys are exactly the keys the screens and the HUD ask for:
    /// every prewarmed sheet is one a container screen or the potion icons draw from, and each of
    /// those screens' sheets is prewarmed.
    #[test]
    fn the_prewarmed_sheets_are_the_keys_the_screens_and_the_hud_ask_for() {
        let screens = [
            ContainerArt::Player.texture(),
            ContainerArt::Chest { rows: 3 }.texture(),
            ContainerArt::Chest { rows: 6 }.texture(),
            ContainerArt::Crafting.texture(),
            ContainerArt::Enchanting(Default::default()).texture(),
            ContainerArt::Anvil(Default::default()).texture(),
            ContainerArt::Hopper.texture(),
            ContainerArt::Dispenser.texture(),
            UiTexture::gui(mc_ui::screens::hud::INVENTORY_TEXTURE),
        ];
        let prewarmed: Vec<UiTexture> = PREWARMED_GUI_TEXTURES
            .iter()
            .map(|path| UiTexture::gui(path))
            .collect();
        for key in &screens {
            assert!(prewarmed.contains(key), "{key:?} is not prewarmed");
        }
        for key in &prewarmed {
            assert!(
                screens.contains(key),
                "{key:?} is prewarmed but no screen draws it"
            );
        }
        // The comparison is sensitive: a sheet no listed screen uses is not among them.
        assert!(!screens.contains(&UiTexture::gui("textures/gui/container/furnace.png")));
    }

    /// The pipelines of the GUI's fractional scales are built with the render stack on a monitor
    /// that has such scales, with every stack after it, and as soon as the window is on such a
    /// monitor: never in the frame that first draws at one. A monitor whose height is a multiple
    /// of 1080 (or none to ask) never has them built.
    #[test]
    fn the_fractional_gui_pipelines_are_built_with_the_stack_and_with_the_monitor() {
        use crate::app::config::{ClientConfig, LoginMode};
        use crate::app::Client;
        use mc_render::{
            Camera, FrameCtx, FrameStats, GpuOptions, InputState, PhaseList, ShellApp,
        };

        const SIZE: (u32, u32) = (1280, 960);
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
        let options = GpuOptions {
            vsync: false,
            sample_count: 1,
            low_power: false,
        };
        let Ok(gpu) = Gpu::headless(SIZE.0, SIZE.1, options) else {
            eprintln!("skip: no wgpu adapter available on this machine");
            return;
        };
        let mut client = Client::new(config, &mut |_, _| {}).unwrap();
        let mut phases = PhaseList::new();
        let built = |client: &Client| {
            let render = client.render.as_ref().expect("installed");
            render.ui.with(|ui| ui.has_fractional_pipelines())
        };
        // The shell's next frame, up to what it would draw.
        let frame = |client: &mut Client, phases: &mut PhaseList| {
            <Client as ShellApp>::frame(
                client,
                &mut FrameCtx {
                    gpu: &gpu,
                    phases,
                    camera: &mut Camera::default(),
                    input: &mut InputState::default(),
                    settings: &mc_render::GameSettings::default(),
                    partial_ticks: 0.0,
                    stats: &FrameStats::new(),
                },
            );
        };

        // Large, which is a whole number of pixels on a 1440-line monitor too.
        client.settings.gui_scale = 3;
        client.install(&gpu, &mut phases, SIZE.0, SIZE.1);
        assert!(!built(&client), "no monitor yet");
        for monitor in [
            None,
            Some((1920, 1080)),
            Some((2560, 1080)),
            Some((1080, 1920)),
            Some((3840, 2160)),
            Some((7680, 4320)),
        ] {
            client.monitor_size_changed(monitor);
            frame(&mut client, &mut phases);
            assert!(!built(&client), "{monitor:?}");
            client.reinstall(&gpu, &mut phases, SIZE.0, SIZE.1);
            assert!(!built(&client), "{monitor:?}, reinstalled");
        }

        // The window moves to such a monitor.
        client.monitor_size_changed(Some((2560, 1440)));
        assert!(!client.resolution(SIZE.0, SIZE.1).is_fractional());
        frame(&mut client, &mut phases);
        assert!(built(&client), "the monitor changed");
        // A resource reload builds the render stack again, on the monitor the window is on.
        client.reinstall(&gpu, &mut phases, SIZE.0, SIZE.1);
        assert!(built(&client), "reinstalled");
        // The monitor is known before the first stack: the loading screen's frames come first.
        client.render = None;
        client.install(&gpu, &mut PhaseList::new(), SIZE.0, SIZE.1);
        assert!(built(&client), "installed");

        // Back on a whole one: a stack built there has none.
        client.monitor_size_changed(Some((1920, 1080)));
        frame(&mut client, &mut phases);
        client.reinstall(&gpu, &mut phases, SIZE.0, SIZE.1);
        assert!(!built(&client), "back on 1080 lines");
    }
}
