//! 3D Resolution (`mc_mods::mods::render_scale`), the client half: tells the phase list how large
//! to draw the world (`mc_render::pipeline::world_scale`) and which text stays sharp above it.
//!
//! While a shader pack runs the world is drawn at the window's size: the packs' passes read and
//! write pictures of that size.

use mc_mods::mods::render_scale::{DESCRIPTOR, SCALES};
use mc_mods::ModSettings;
use mc_render::pipeline::world_scale::world_size;
use mc_render::sky::FogMode;
use mc_render::{Gpu, PhaseList, RenderPhase};

use super::super::Client;

/// Name tags are seen from 64 blocks at most.
const LABEL_RANGE: f32 = 64.0;

/// What the client keeps for the mod.
#[derive(Debug)]
pub(crate) struct RenderScaleState {
    /// The settings' percent, as of `seen`.
    wanted: u32,
    seen: Option<u64>,
    /// The percent the last frame drew the world at.
    drawn: u32,
    /// The last frame's name tags were drawn sharp, apart from the world.
    sharp_labels: bool,
}

impl Default for RenderScaleState {
    fn default() -> Self {
        Self {
            wanted: 100,
            seen: None,
            drawn: 100,
            sharp_labels: false,
        }
    }
}

impl RenderScaleState {
    /// The size the world is drawn at in a window of `width` by `height`.
    pub(crate) fn world_size(&self, width: u32, height: u32) -> (u32, u32) {
        if self.drawn == 100 {
            return (width, height);
        }
        world_size(self.drawn, width, height)
    }

    /// Whether name tags are drawn after the world and its anti-aliasing.
    pub(crate) fn sharp_labels(&self) -> bool {
        self.sharp_labels
    }
}

/// The percent these settings ask for.
fn wanted(settings: &ModSettings) -> u32 {
    if !settings.enabled(DESCRIPTOR.id) {
        return 100;
    }
    let index = settings.choice(DESCRIPTOR.id, "scale");
    SCALES.get(index).copied().unwrap_or(100)
}

/// Whether this fog leaves everything a name tag can be seen on untouched. A tag drawn sharp is
/// drawn over the fog, so with thicker fog the tags stay in the world's picture.
fn labels_are_clear_of(fog: FogMode) -> bool {
    matches!(fog, FogMode::Linear { start, .. } if start >= LABEL_RANGE)
}

impl Client {
    /// The end of a frame's driving, where the phase list is at hand: one `u64` compare and two
    /// small ones while the mod is off.
    pub(crate) fn render_scale_frame(&mut self, gpu: &Gpu, phases: &mut PhaseList) {
        let generation = self.mods.settings.generation();
        if self.render_scale.seen != Some(generation) {
            self.render_scale.seen = Some(generation);
            self.render_scale.wanted = wanted(&self.mods.settings);
        }
        let mut percent = self.render_scale.wanted;
        if percent < 100 && self.tw_shaders.core().any_running() {
            percent = 100;
        }
        if percent == 100 && phases.world_scale() == 100 && self.render_scale.drawn == 100 {
            return;
        }
        phases.set_world_scale(percent);
        let smaller = phases.draws_world_smaller(gpu);
        self.render_scale.drawn = if smaller { percent } else { 100 };
        let Some(render) = self.render.as_ref() else {
            return;
        };
        let sharp = smaller
            && render
                .fog
                .with(|fog| !fog.enabled() || labels_are_clear_of(fog.state().mode));
        self.render_scale.sharp_labels = sharp;
        render.nameplates.with(|phase| phase.set_sharp(sharp));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};
    use mc_render::shaderpack::{PackFrame, PackId};

    #[test]
    fn the_percent_follows_the_switch_and_the_choice() {
        let mut settings = ModSettings::new();
        assert_eq!(wanted(&settings), 100, "off by default");
        settings.set_choice(DESCRIPTOR.id, "scale", 2);
        assert_eq!(wanted(&settings), 100, "the choice needs the switch");
        settings.set_enabled(DESCRIPTOR.id, true);
        for (index, percent) in SCALES.into_iter().enumerate() {
            settings.set_choice(DESCRIPTOR.id, "scale", index);
            assert_eq!(wanted(&settings), percent);
        }
        settings.set_enabled("image_quality", false);
        assert_eq!(wanted(&settings), 100, "off with its group");
    }

    #[test]
    fn name_tags_leave_the_worlds_picture_only_where_no_fog_reaches_them() {
        let far = FogMode::Linear {
            start: 144.0,
            end: 192.0,
        };
        let near = FogMode::Linear {
            start: 48.0,
            end: 64.0,
        };
        assert!(labels_are_clear_of(far));
        assert!(!labels_are_clear_of(near), "a short render distance");
        assert!(!labels_are_clear_of(FogMode::Exp { density: 0.1 }), "water");
        assert!(labels_are_clear_of(FogMode::CLEAR), "fog switched off");
    }

    /// The real client: the switch reaches the phase list and the name tags within a frame, thick
    /// fog puts the tags back into the world's picture, and a shader pack or switching off
    /// draws the world at the window's size again.
    #[test]
    fn the_frame_hook_sets_the_worlds_size_and_the_sharp_name_tags() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("SKIP: no vanilla jar in this checkout");
            return;
        }
        let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        let gpu = match Gpu::headless(200, 100, mc_render::GpuOptions::default()) {
            Ok(gpu) => gpu,
            Err(mc_render::RenderError::NoAdapter) => {
                eprintln!("SKIP: no wgpu adapter");
                return;
            }
            Err(error) => panic!("headless context: {error}"),
        };
        let mut phases = PhaseList::new();
        client.install(&gpu, &mut phases, 200, 100);
        let seen = |client: &Client, phases: &PhaseList| {
            let state = &client.render_scale;
            (
                phases.world_scale(),
                state.world_size(200, 100),
                state.sharp_labels(),
            )
        };
        let fog = |client: &Client, chunks: u32| {
            let render = client.render.as_ref().expect("installed");
            render
                .fog
                .with(|fog| fog.inputs.render_distance_chunks = chunks);
        };
        fog(&client, 12);
        client.render_scale_frame(&gpu, &mut phases);
        assert_eq!(seen(&client, &phases), (100, (200, 100), false));

        client.mods.settings.set_enabled(DESCRIPTOR.id, true);
        client.mods.settings.set_choice(DESCRIPTOR.id, "scale", 2);
        client.render_scale_frame(&gpu, &mut phases);
        assert_eq!(seen(&client, &phases), (50, (100, 50), true));
        fog(&client, 4);
        client.render_scale_frame(&gpu, &mut phases);
        assert_eq!(seen(&client, &phases), (50, (100, 50), false));

        let core = client.tw_shaders.core().clone();
        core.set_active(Some(PackId::Dreamy));
        let in_world = PackFrame {
            in_world: true,
            ..PackFrame::default()
        };
        core.set_frame(&gpu, in_world);
        assert!(core.any_running());
        client.render_scale_frame(&gpu, &mut phases);
        assert_eq!(seen(&client, &phases), (100, (200, 100), false));
        core.set_frame(&gpu, PackFrame::default());
        client.render_scale_frame(&gpu, &mut phases);
        assert_eq!(seen(&client, &phases), (50, (100, 50), false));

        client.mods.settings.set_enabled(DESCRIPTOR.id, false);
        client.render_scale_frame(&gpu, &mut phases);
        assert_eq!(seen(&client, &phases), (100, (200, 100), false));
    }

    #[test]
    fn the_worlds_size_is_the_windows_until_a_frame_was_drawn_smaller() {
        let mut state = RenderScaleState::default();
        assert_eq!(state.world_size(1920, 1080), (1920, 1080));
        state.drawn = 50;
        assert_eq!(state.world_size(1920, 1080), (960, 540));
    }
}
