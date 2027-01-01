//! The title screen's three scenes.
//!
//! Requested: "loading screens were supposed to be main menu screens, it just increases loading
//! time like this. please make it into 3 randomly selected main menus". The earlier two
//! animated loading screens, Glass and Shore (`mc_render::loading_scene`), joined the greenhouse
//! (`mc_render::menu_scene`) as title-screen scenes, and the loading screen became fast again
//! (`tw_loading.rs`: the logo and a progress bar, no scene, no minimum time).
//!
//! Like every file under `app/mods/`, this module is declared inside `app::driver`, so it can
//! read `Client`'s private fields.
//!
//! # What happens
//!
//! * The Aero Title Screen mod's **"Menu scene"** option ([`OPT_MENU_SCENE`]): Random (the
//!   default), Greenhouse, Glass or Shore.
//! * **Random is decided once per launch**, at boot ([`Client::nw_menu_boot`], from
//!   `Client::new_deferred`, the game binary's start, before the window exists), with the
//!   launch's seed. The chosen scene starts preparing right there on a background thread: the
//!   greenhouse's bake (`menu_scene::prewarm`, which used to start on the first frame), or the
//!   scene's few vanilla textures from the jar (`JarPrefetch`). Nothing else is prepared, so a
//!   Glass or Shore launch never bakes the greenhouse.
//! * As soon as the loading screen can draw, the rest of the scene (its textures on the graphics
//!   card, its pipelines) is made on a thread too ([`Client::nw_menu_start_build`], `SceneBuild`).
//!   The game never waits for it: the loading screen stays up a little longer when it has to
//!   (`tw_loading.rs`), and a title screen that is up before its scene shows a plain dark backdrop
//!   first and fades the scene in.
//! * A client built by `Client::new` (tests, tools, benches) has no launch to pick for: Random is
//!   the Greenhouse there, so every harness sees the same title screen as before. Its scenes are
//!   made on the same thread, but it waits for them, so that its next frame shows them.
//! * The title screen (`aero_title.rs`) draws the scene in its background slot (under the UI):
//!   the greenhouse exactly as before (its background, its VHS finish and the crisp layer), or
//!   Glass or Shore through `mc_render::loading_scene::LoadingCurtain` at opacity 1 with a
//!   [`BackdropStyle`] (a mirror and a left scrim that keep the logo and buttons readable) and no
//!   finish.
//! * Glass and Shore run on their own clock while the title screen (or the replay browser or the
//!   mod menu over it) is up: real time, in steps of at most `MAX_STEP_S`, so a stall slows the
//!   animation for a frame instead of making it jump; paused while the title screen is away.
//! * Changing the option while the title screen is up switches the scene as soon as the new one
//!   is made (the old one stays up until then). Like the greenhouse, a scene is parked while the
//!   title screen is away and gives its screen-sized GPU memory back after a minute away.
//!
//! # Cost
//! Any screen but the title screen: nothing of this runs (the title screen's own
//! `bool`/enum/`Option` tests). On the title screen: the scene's GPU time (measured in the
//! lane's report) plus one full-screen composite; on the CPU, a clock step and one small uniform
//! write per frame. The option is re-read only when the settings change.

use std::path::{Path, PathBuf};
use std::time::Instant;

use mc_render::loading_scene::{
    BackdropStyle, GlassLook, JarPrefetch, LoadingCurtain, SceneBuild, SceneFrame, SceneKind,
    MAX_STEP_S,
};
use mc_render::{Gpu, RenderPhase};

use super::super::{Client, Ui};

/// The Aero Title Screen mod (it owns the option).
pub(crate) const MOD_ID: &str = "aero_title";
/// "Menu scene": Random, Greenhouse, Glass, Shore.
pub(crate) const OPT_MENU_SCENE: &str = "menu_scene";

/// The "Menu scene" option's choices, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MenuChoice {
    /// One of the scenes, picked each launch.
    Random,
    /// Always the greenhouse.
    Greenhouse,
    /// Always the glass.
    Glass,
    /// Always the shore.
    Shore,
    /// Always the Expo Hall.
    Expo,
    /// Always the Rain Garden.
    Rain,
    /// Always the Blue Lounge.
    Lounge,
    /// Always the Sky Train.
    SkyTrain,
}

impl MenuChoice {
    /// The choice stored as index `index` (out of range: the default, Random).
    pub(crate) fn from_index(index: usize) -> MenuChoice {
        match index {
            1 => MenuChoice::Greenhouse,
            2 => MenuChoice::Glass,
            3 => MenuChoice::Shore,
            4 => MenuChoice::Expo,
            5 => MenuChoice::Rain,
            6 => MenuChoice::Lounge,
            7 => MenuChoice::SkyTrain,
            _ => MenuChoice::Random,
        }
    }

    /// The scene this choice shows, Random being `pick` (this launch's).
    pub(crate) fn resolve(self, pick: MenuKind) -> MenuKind {
        match self {
            MenuChoice::Random => pick,
            MenuChoice::Greenhouse => MenuKind::Greenhouse,
            MenuChoice::Glass => MenuKind::Glass,
            MenuChoice::Shore => MenuKind::Shore,
            MenuChoice::Expo => MenuKind::Expo,
            MenuChoice::Rain => MenuKind::Rain,
            MenuChoice::Lounge => MenuKind::Lounge,
            MenuChoice::SkyTrain => MenuKind::SkyTrain,
        }
    }
}

/// One of the title screen's scenes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum MenuKind {
    /// The block greenhouse.
    Greenhouse,
    /// A Minecraft plant swaying behind wired, frosted glass.
    Glass,
    /// Neon-crested waves on a Minecraft shore at night.
    Shore,
    /// A trade show hall at night: curved, lit fabric sails over block booths.
    Expo,
    /// A stairway garden of blocks in the evening rain.
    Rain,
    /// A dark blue bar whose counter carries stacks of glowing glass.
    Lounge,
    /// The view from a train seat over a bright glass city between clouds.
    SkyTrain,
}

impl MenuKind {
    /// Every scene, in the option's order.
    pub(crate) const ALL: [MenuKind; 7] = [
        MenuKind::Greenhouse,
        MenuKind::Glass,
        MenuKind::Shore,
        MenuKind::Expo,
        MenuKind::Rain,
        MenuKind::Lounge,
        MenuKind::SkyTrain,
    ];

    /// Pick one at random from `seed` (Random's choice for a launch).
    pub(crate) fn random(seed: u32) -> MenuKind {
        // A multiplicative hash, so neighbouring seeds (clock readings) do not alternate.
        let mixed = seed.wrapping_mul(0x9E37_79B9).rotate_right(15);
        MenuKind::ALL[(mixed % MenuKind::ALL.len() as u32) as usize]
    }

    /// The `mc_render::loading_scene` scene behind it (`None` for the greenhouse).
    pub(crate) fn scene(self) -> Option<SceneKind> {
        match self {
            MenuKind::Greenhouse => None,
            MenuKind::Glass => Some(SceneKind::Glass),
            MenuKind::Shore => Some(SceneKind::Shore),
            MenuKind::Expo => Some(SceneKind::Expo),
            MenuKind::Rain => Some(SceneKind::Rain),
            MenuKind::Lounge => Some(SceneKind::Lounge),
            MenuKind::SkyTrain => Some(SceneKind::SkyTrain),
        }
    }

    /// A short stable name for logs and tests.
    pub(crate) fn name(self) -> &'static str {
        match self {
            MenuKind::Greenhouse => "greenhouse",
            MenuKind::Glass => "glass",
            MenuKind::Shore => "shore",
            MenuKind::Expo => "expo",
            MenuKind::Rain => "rain",
            MenuKind::Lounge => "lounge",
            MenuKind::SkyTrain => "sky_train",
        }
    }

    /// How the scene sits under the title screen's logo and buttons (the greenhouse has its own
    /// scrim in its shader).
    ///
    /// * Glass: mirrored, so the pane's thick condensation (bright, near white, on the scene's
    ///   left) is on the right and the dark leaves are behind the logo and the buttons; and a
    ///   light scrim on top.
    /// * Shore: a night scene, dark already; a lighter scrim keeps the neon crests that run
    ///   under the buttons from competing with their labels.
    /// * Lounge: a dark room whose left side is calm; only the thinnest scrim.
    pub(crate) fn style(self) -> BackdropStyle {
        match self {
            MenuKind::Greenhouse => BackdropStyle::default(),
            MenuKind::Glass => BackdropStyle {
                mirror: true,
                scrim: GLASS_SCRIM,
            },
            MenuKind::Shore => BackdropStyle {
                mirror: false,
                scrim: SHORE_SCRIM,
            },
            MenuKind::Expo => BackdropStyle {
                mirror: false,
                scrim: DEFAULT_SCRIM,
            },
            MenuKind::Rain => BackdropStyle {
                mirror: false,
                scrim: DEFAULT_SCRIM,
            },
            MenuKind::Lounge => BackdropStyle {
                mirror: false,
                scrim: LOUNGE_SCRIM,
            },
            MenuKind::SkyTrain => BackdropStyle {
                mirror: false,
                scrim: DEFAULT_SCRIM,
            },
        }
    }
}

/// The glass scene's look on the title screen: the earlier tuned look, with the shiny spot
/// (the ceiling light's reflection, and the fan turning in it) moved from the top centre to the
/// right of the logo. In the scene's own coordinates: the title screen mirrors it
/// ([`MenuKind::style`]), so 0.36 lands at 0.64 of the window's width.
pub(crate) fn menu_glass_look() -> GlassLook {
    GlassLook {
        spot: [0.36, 0.15],
        ..GlassLook::default()
    }
}

/// The glass scene's scrim strength (the greenhouse's is 0.12, in linear light; this one is in
/// display space).
const GLASS_SCRIM: f32 = 0.16;
/// The shore's.
const SHORE_SCRIM: f32 = 0.10;
/// The lounge's: its left side is the dark side of the room already.
const LOUNGE_SCRIM: f32 = 0.04;
/// The other scenes', until one needs its own.
const DEFAULT_SCRIM: f32 = 0.10;
/// The UI's pop-in waits this long on the session's first title screen with Glass or Shore,
/// so it rises while the loading screen's fade uncovers the scene rather than hidden under it.
/// (The greenhouse keeps its own, longer intro delay.)
pub(crate) const SCENE_UI_DELAY_MS: u64 = 250;

/// The seed for this launch: the clock's nanoseconds and the process id, mixed.
pub(crate) fn launch_seed() -> u32 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mixed = (nanos as u64) ^ ((nanos >> 64) as u64) ^ u64::from(std::process::id());
    (mixed ^ (mixed >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9) as u32
}

/// The launch's menu decision and the work started for it (`AeroTitleState::menu`).
#[derive(Debug, Default)]
pub(crate) struct MenuState {
    /// What Random shows this launch: decided at boot, or (a client without a launch) the
    /// greenhouse when first asked.
    pick: Option<MenuKind>,
    /// The launch's seed (the scenes vary their layout and waves with it).
    seed: u32,
    /// A Glass or Shore scene's textures being read from the jar, for its first build.
    prefetch: Option<(SceneKind, JarPrefetch)>,
    /// The scene being made on its thread, or made and not picked up yet.
    build: Option<(MenuKind, SceneBuild)>,
    /// Scenes nobody wants any more, until their threads have stopped.
    given_up: Vec<SceneBuild>,
    /// Whether the game goes on while a scene is made (a launch of the game binary). Every other
    /// client waits for it.
    beside: bool,
    /// A test's slow graphics: a scene counts as still being made as long as this is set.
    #[cfg(test)]
    pub(crate) slow: bool,
    /// The settings generation [`MenuState::choice`] was read at; `0` = never.
    seen: u64,
    choice: Option<MenuChoice>,
}

impl MenuState {
    /// Decide this launch's Random pick (boot). Later calls keep the first decision.
    pub(crate) fn decide(&mut self, seed: u32) -> MenuKind {
        if self.pick.is_none() {
            self.pick = Some(MenuKind::random(seed));
            self.seed = seed;
        }
        self.pick.unwrap_or(MenuKind::Greenhouse)
    }

    /// This launch's Random pick: the greenhouse when no launch decided one.
    pub(crate) fn pick(&mut self) -> MenuKind {
        *self.pick.get_or_insert(MenuKind::Greenhouse)
    }

    /// The launch's seed.
    #[cfg(test)]
    pub(crate) fn seed(&self) -> u32 {
        self.seed
    }

    /// The scene the option asks for now (re-read only when the settings changed).
    pub(crate) fn kind(&mut self, settings: &mc_mods::ModSettings) -> MenuKind {
        let generation = settings.generation();
        let choice = match self.choice {
            Some(choice) if self.seen == generation => choice,
            _ => {
                let choice = MenuChoice::from_index(settings.choice(MOD_ID, OPT_MENU_SCENE));
                self.seen = generation;
                self.choice = Some(choice);
                choice
            }
        };
        let pick = self.pick();
        choice.resolve(pick)
    }

    /// The scene whose textures are being read for its first build (tests).
    #[cfg(test)]
    pub(crate) fn prefetching(&self) -> Option<SceneKind> {
        self.prefetch.as_ref().map(|(kind, _)| *kind)
    }

    /// Start reading `scene`'s textures from the jar on a background thread (once).
    pub(crate) fn prefetch(&mut self, scene: SceneKind, jar: PathBuf) {
        if self
            .prefetch
            .as_ref()
            .is_some_and(|(kind, _)| *kind == scene)
        {
            return;
        }
        self.prefetch = Some((scene, JarPrefetch::start(Some(jar), scene.jar_textures())));
    }

    /// Start making `kind`'s scene on a thread, unless that is on its way already; any other one
    /// on its way is given up. The greenhouse has a bake of its own (`menu_scene::prewarm`).
    pub(crate) fn start_build(&mut self, gpu: &Gpu, kind: MenuKind, jar: Option<&Path>) {
        if self.build.as_ref().is_some_and(|(made, _)| *made == kind) {
            return;
        }
        self.give_up_build();
        let Some(scene) = kind.scene() else {
            return;
        };
        let textures = match self.prefetch.take() {
            Some((read, prefetch)) if read == scene => prefetch,
            _ => JarPrefetch::start(jar.map(Path::to_path_buf), scene.jar_textures()),
        };
        let build = SceneBuild::start(gpu, scene, textures, self.seed, menu_glass_look());
        self.build = Some((kind, build));
    }

    /// Whether `kind`'s scene is still being made.
    pub(crate) fn is_building(&self, kind: MenuKind) -> bool {
        #[cfg(test)]
        if self.slow && self.expects(kind) {
            return true;
        }
        self.beside
            && self
                .build
                .as_ref()
                .is_some_and(|(made, build)| *made == kind && !build.is_finished())
    }

    /// Whether `kind`'s scene is still being made, or made and not picked up yet.
    pub(crate) fn expects(&self, kind: MenuKind) -> bool {
        self.build.as_ref().is_some_and(|(made, _)| *made == kind)
    }

    /// `kind`'s scene once it is made. `None` while it is not, and when it could not be made.
    pub(crate) fn built(&mut self, kind: MenuKind) -> Option<SceneBackdrop> {
        if self.is_building(kind) {
            return None;
        }
        let (_, build) = self.build.take_if(|(made, _)| *made == kind)?;
        SceneBackdrop::from_build(kind, build, self.seed)
    }

    /// Nobody wants the scene on its way any more: its thread stops at its next step. The game
    /// does not wait for that here ([`MenuState::tidy`]), only when it ends.
    pub(crate) fn give_up_build(&mut self) {
        if let Some((_, build)) = self.build.take() {
            build.stop();
            self.given_up.push(build);
        }
    }

    /// Give up every scene on its way but `kind`'s.
    pub(crate) fn keep_only(&mut self, kind: MenuKind) {
        if self.build.as_ref().is_some_and(|(made, _)| *made != kind) {
            self.give_up_build();
        }
    }

    /// Drop the given up scenes whose threads have stopped. A length test without any.
    pub(crate) fn tidy(&mut self) {
        self.given_up.retain(|build| !build.is_finished());
    }
}

/// Glass or Shore as the title screen's background: the scene drawn into its own target and laid
/// over the frame by [`LoadingCurtain`]'s composite, at opacity 1, in the title screen's
/// background slot. Dropping it frees all of its GPU memory.
pub(crate) struct SceneBackdrop {
    kind: MenuKind,
    curtain: LoadingCurtain,
    seed: u32,
    /// The scene's clock, seconds: real time while shown, in steps of at most `MAX_STEP_S`.
    clock: f32,
    /// The last frame drawn; `None` after a pause (the next step is 0).
    last: Option<Instant>,
}

impl std::fmt::Debug for SceneBackdrop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SceneBackdrop")
            .field("kind", &self.kind)
            .field("clock", &self.clock)
            .field("frames", &self.curtain.frames_drawn())
            .finish_non_exhaustive()
    }
}

impl SceneBackdrop {
    /// `kind`'s scene as its thread left it, waiting for the thread if it is not done (the
    /// screen-sized targets come with the first frame). `None` when it could not be made.
    fn from_build(kind: MenuKind, build: SceneBuild, seed: u32) -> Option<SceneBackdrop> {
        let started = Instant::now();
        let (curtain, beside) = build.take()?;
        let backdrop = SceneBackdrop::around(kind, curtain, seed, kind.style());
        tracing::info!(
            scene = kind.name(),
            ms = started.elapsed().as_secs_f64() * 1000.0,
            beside_ms = beside.as_secs_f64() * 1000.0,
            "title screen scene built"
        );
        Some(backdrop)
    }

    fn around(
        kind: MenuKind,
        mut curtain: LoadingCurtain,
        seed: u32,
        style: BackdropStyle,
    ) -> SceneBackdrop {
        curtain.set_style(style);
        SceneBackdrop {
            kind,
            curtain,
            seed,
            clock: 0.0,
            last: None,
        }
    }

    /// `kind`'s scene with another glass look and style, made here and now (the test renders
    /// try variants with it).
    #[cfg(test)]
    pub(crate) fn with_look(
        gpu: &Gpu,
        kind: MenuKind,
        textures: &mc_render::loading_scene::JarTextures,
        seed: u32,
        glass: GlassLook,
        style: BackdropStyle,
    ) -> Option<SceneBackdrop> {
        let init = mc_render::loading_scene::SceneInit { textures, seed };
        let scene = match kind.scene()? {
            SceneKind::Glass => mc_render::loading_scene::glass_scene(gpu, &init, glass, None),
            scene => scene.create(gpu, &init),
        };
        let curtain = LoadingCurtain::with_scene(gpu, scene, seed);
        Some(SceneBackdrop::around(kind, curtain, seed, style))
    }

    pub(crate) fn kind(&self) -> MenuKind {
        self.kind
    }

    /// A phase handle for the title screen's background slot.
    pub(crate) fn phase(&self) -> Box<dyn RenderPhase> {
        self.curtain.phase()
    }

    /// Step the clock to `now` and hand the scene this frame's inputs (a `width` x `height`
    /// window, physical pixels).
    pub(crate) fn advance(&mut self, now: Instant, width: u32, height: u32) {
        let step = self
            .last
            .map_or(0.0, |last| {
                now.saturating_duration_since(last).as_secs_f32()
            })
            .min(MAX_STEP_S);
        self.last = Some(now);
        self.clock += step;
        self.curtain.update(
            SceneFrame {
                time_s: self.clock,
                dt_s: step,
                width: width.max(1),
                height: height.max(1),
                progress: 1.0,
                loaded: true,
                opacity: 1.0,
                logo: [0.0; 4],
                seed: self.seed,
            },
            1.0,
        );
    }

    /// The title screen went away: the clock stops (the next frame steps 0, wherever it is).
    pub(crate) fn pause(&mut self) {
        self.last = None;
    }

    /// The scene's clock, seconds (tests).
    #[cfg(test)]
    pub(crate) fn clock(&self) -> f32 {
        self.clock
    }

    /// Set the scene's clock (review renders and tests).
    #[cfg(test)]
    pub(crate) fn set_clock(&mut self, seconds: f32) {
        self.clock = seconds;
        self.last = None;
    }

    /// Free the screen-sized GPU memory, keeping the scene (rebuilt on its next frame).
    pub(crate) fn release_gpu_memory(&mut self) {
        self.curtain.release_gpu_memory();
    }

    /// Whether the screen-sized GPU memory is freed (and nothing drawn since; tests).
    #[cfg(test)]
    pub(crate) fn gpu_memory_released(&self) -> bool {
        self.curtain.gpu_memory_released()
    }
}

impl Client {
    /// Decide this launch's menu scene (Random's pick) and start preparing
    /// it on a background thread, before the window exists. From `Client::new_deferred` only (the
    /// game binary): tests and tools build clients with `Client::new` and get the greenhouse.
    pub(crate) fn nw_menu_boot(&mut self) {
        if self.config.replay.is_some() || self.diagnostic_progress.is_some() {
            return;
        }
        let kind = self.aero.menu.decide(launch_seed());
        self.aero.menu.beside = true;
        tracing::info!(
            random = kind.name(),
            shown = self.aero.menu.kind(&self.mods.settings).name(),
            "title screen scene picked for this launch"
        );
        self.aero_title_prewarm();
    }

    /// The graphics are up and the loading screen can draw: start making
    /// this launch's scene beside the game. Not for a launch that goes straight to a server.
    pub(crate) fn nw_menu_start_build(&mut self, gpu: &Gpu) {
        if !self.aero.menu.beside
            || !self.aero.prewarmed
            || self.config.server.is_some()
            || !self.aero.enabled(&self.mods.settings)
        {
            return;
        }
        let kind = self.aero.menu.kind(&self.mods.settings);
        let jar = self.config.version_jar.as_deref();
        self.aero.menu.start_build(gpu, kind, jar);
    }

    /// Whether the title screen's scene is still being made.
    pub(crate) fn nw_menu_is_building(&mut self) -> bool {
        let kind = self.aero.menu.kind(&self.mods.settings);
        self.aero.menu.is_building(kind)
    }

    /// Whether the title screen is up and its scene is not: the loading screen then stays a
    /// little longer (`tw_loading.rs`).
    pub(crate) fn nw_menu_title_waits(&mut self) -> bool {
        matches!(self.ui, Ui::MainMenu(_)) && self.nw_menu_is_building()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_follow_the_option_order() {
        let labels = match mc_mods::mods::aero_title::MENU_SCENE.kind {
            mc_mods::OptionKind::Choice { choices } => choices,
            _ => panic!("Menu scene is a choice"),
        };
        assert_eq!(
            labels,
            [
                "Random",
                "Greenhouse",
                "Glass",
                "Shore",
                "Expo Hall",
                "Rain Garden",
                "Blue Lounge",
                "Sky Train",
            ]
        );
        assert_eq!(mc_mods::mods::aero_title::MENU_SCENE.id, OPT_MENU_SCENE);
        let pick = MenuKind::Shore;
        assert_eq!(MenuChoice::from_index(0).resolve(pick), MenuKind::Shore);
        assert_eq!(
            MenuChoice::from_index(1).resolve(pick),
            MenuKind::Greenhouse
        );
        assert_eq!(MenuChoice::from_index(2).resolve(pick), MenuKind::Glass);
        // Every scene is one choice, in the same order.
        for (index, kind) in MenuKind::ALL.into_iter().enumerate() {
            assert_eq!(MenuChoice::from_index(index + 1).resolve(pick), kind);
        }
        assert_eq!(labels.len(), MenuKind::ALL.len() + 1);
        assert_eq!(MenuChoice::from_index(99), MenuChoice::Random);
        assert_eq!(MenuKind::Greenhouse.scene(), None);
        assert_eq!(MenuKind::Glass.scene(), Some(SceneKind::Glass));
        assert_eq!(MenuKind::Shore.scene(), Some(SceneKind::Shore));
    }

    /// Random shows each scene about equally often, and a launch's pick is stable for its seed.
    #[test]
    fn random_picks_each_scene_about_equally_often() {
        let mut counts = [0_u32; MenuKind::ALL.len()];
        for i in 0..3000_u32 {
            // Seeds the way launches make them: spread out, not consecutive.
            let seed = i.wrapping_mul(0x2545_F491).rotate_left(7) ^ 0x5bd1_e995;
            let kind = MenuKind::random(seed);
            assert_eq!(kind, MenuKind::random(seed));
            counts[MenuKind::ALL.iter().position(|k| *k == kind).unwrap_or(0)] += 1;
        }
        let share = 3000 / MenuKind::ALL.len() as u32;
        let fair = share * 85 / 100..=share * 115 / 100;
        for (kind, count) in MenuKind::ALL.iter().zip(counts) {
            assert!(fair.contains(&count), "{kind:?}: {count} of 3000");
        }
        // Consecutive seeds too.
        let mut seen = std::collections::HashSet::new();
        for seed in 0..64 {
            seen.insert(MenuKind::random(seed));
        }
        assert_eq!(seen.len(), MenuKind::ALL.len());
    }

    /// The launch decides Random once; a client without a launch shows the greenhouse; the
    /// option is followed (re-read when the settings change) and Random keeps the launch's pick.
    #[test]
    fn the_launch_decides_random_once_and_the_option_overrides_it() {
        let mut settings = mc_mods::ModSettings::new();
        let mut none = MenuState::default();
        assert_eq!(none.kind(&settings), MenuKind::Greenhouse, "no launch");

        let seed = (0..64)
            .find(|seed| MenuKind::random(*seed) == MenuKind::Shore)
            .expect("a seed for the shore");
        let mut launch = MenuState::default();
        assert_eq!(launch.decide(seed), MenuKind::Shore);
        let other = (0..64)
            .find(|s| MenuKind::random(*s) != MenuKind::Shore)
            .expect("another seed");
        assert_eq!(launch.decide(other), MenuKind::Shore, "decided once");
        assert_eq!(launch.seed(), seed);
        assert_eq!(launch.kind(&settings), MenuKind::Shore);
        settings.set_choice(MOD_ID, OPT_MENU_SCENE, 2);
        assert_eq!(launch.kind(&settings), MenuKind::Glass);
        settings.set_choice(MOD_ID, OPT_MENU_SCENE, 1);
        assert_eq!(launch.kind(&settings), MenuKind::Greenhouse);
        settings.set_choice(MOD_ID, OPT_MENU_SCENE, 0);
        assert_eq!(
            launch.kind(&settings),
            MenuKind::Shore,
            "back to the launch's pick"
        );
    }

    /// The game binary's start (`Client::new_deferred`): the boot decides the launch's scene and
    /// prepares only it, before the window exists: Glass and Shore have their textures read on a
    /// thread; the greenhouse gets no texture read (its bake is started instead). Random
    /// prepares whatever it picked. Needs the vanilla jar (skips without it; `MC_JARS_DIR`).
    #[test]
    fn the_boot_prepares_only_the_scene_this_launch_shows() {
        use crate::app::config::{ClientConfig, LoginMode};
        let deferred = |options: &str, enabled: bool| {
            let dir = tempfile::tempdir().expect("tempdir");
            let settings = format!(
                r#"{{"format":1,"mods":{{"aero_title":{{"enabled":{enabled},"options":{options}}}}}}}"#
            );
            std::fs::write(dir.path().join("mc-rs-mods.json"), settings).expect("settings");
            let config = ClientConfig {
                game_dir: dir.path().to_path_buf(),
                login: LoginMode::Offline("Dev".to_owned()),
                ..ClientConfig::default()
            }
            .with_discovered_assets();
            if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
                eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
                return None;
            }
            let client = Client::new_deferred(config).expect("a deferred client");
            Some((client, dir))
        };
        for (options, kind) in [
            (r#"{"menu_scene":"Glass"}"#, MenuKind::Glass),
            (r#"{"menu_scene":"Shore"}"#, MenuKind::Shore),
            (r#"{"menu_scene":"Greenhouse"}"#, MenuKind::Greenhouse),
        ] {
            let Some((mut client, _dir)) = deferred(options, true) else {
                return;
            };
            assert!(
                client.aero.menu.pick.is_some(),
                "the launch decided Random's pick"
            );
            assert_eq!(client.aero.menu.kind(&client.mods.settings), kind);
            assert_eq!(client.aero.menu.prefetching(), kind.scene(), "{options}");
            assert!(
                client.aero.prewarmed,
                "prepared at boot, not on the first frame"
            );
        }
        let Some((mut client, _dir)) = deferred(r#"{"menu_scene":"Random"}"#, true) else {
            return;
        };
        let kind = client.aero.menu.kind(&client.mods.settings);
        assert_eq!(
            client.aero.menu.pick,
            Some(kind),
            "Random shows the launch's pick"
        );
        assert_eq!(client.aero.menu.prefetching(), kind.scene());
        // A settings file that says the mod is off (saved by an older build): the title screen
        // is always on, so its scene is prepared all the same.
        let Some((client, _dir)) = deferred(r#"{"menu_scene":"Glass"}"#, false) else {
            return;
        };
        assert_eq!(
            client.aero.menu.prefetching(),
            MenuKind::Glass.scene(),
            "always on: the scene is prepared"
        );
        assert!(client.aero.prewarmed);
    }

    /// A scene nobody wants any more never holds the game up: it is set aside at once and
    /// dropped when its thread has stopped. Asking for the same scene again changes nothing.
    #[test]
    fn a_scene_on_its_way_is_made_once_and_given_up_without_a_wait() {
        let options = mc_render::GpuOptions {
            vsync: false,
            sample_count: 1,
            low_power: false,
        };
        let Ok(gpu) = Gpu::headless(64, 64, options) else {
            eprintln!("skip: no GPU");
            return;
        };
        let mut menu = MenuState {
            beside: true,
            slow: true,
            ..MenuState::default()
        };
        menu.start_build(&gpu, MenuKind::Glass, None);
        menu.start_build(&gpu, MenuKind::Glass, None);
        assert!(menu.given_up.is_empty(), "the same scene goes on");
        assert!(menu.expects(MenuKind::Glass) && menu.is_building(MenuKind::Glass));
        assert!(menu.built(MenuKind::Glass).is_none(), "not there yet");
        assert!(menu.expects(MenuKind::Glass), "and still on its way");
        assert!(menu.built(MenuKind::Shore).is_none(), "never a wrong scene");

        // Another choice, and back to a scene that needs no thread.
        menu.start_build(&gpu, MenuKind::Shore, None);
        assert!(!menu.expects(MenuKind::Glass) && menu.expects(MenuKind::Shore));
        assert_eq!(menu.given_up.len(), 1);
        menu.keep_only(MenuKind::Shore);
        assert!(menu.expects(MenuKind::Shore));
        menu.keep_only(MenuKind::Greenhouse);
        assert!(!menu.expects(MenuKind::Shore));
        assert_eq!(menu.given_up.len(), 2);
        let asked = Instant::now();
        while !menu.given_up.is_empty() {
            menu.tidy();
            assert!(asked.elapsed().as_secs() < 60, "the threads stop");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }

        // Without a launch beside it the game waits: the scene is there when it is asked for.
        let mut menu = MenuState::default();
        menu.start_build(&gpu, MenuKind::Glass, None);
        assert!(!menu.is_building(MenuKind::Glass));
        let scene = menu.built(MenuKind::Glass).expect("the glass");
        assert_eq!(scene.kind(), MenuKind::Glass);
        assert!(!menu.expects(MenuKind::Glass), "picked up once");
    }

    #[test]
    fn the_glass_is_mirrored_and_both_scenes_have_a_light_scrim() {
        assert_eq!(MenuKind::Greenhouse.style(), BackdropStyle::default());
        assert!(MenuKind::Glass.style().mirror);
        assert!(!MenuKind::Shore.style().mirror);
        for kind in [MenuKind::Glass, MenuKind::Shore] {
            let scrim = kind.style().scrim;
            assert!(scrim > 0.0 && scrim <= 0.25, "{kind:?}: {scrim}");
        }
    }
}
