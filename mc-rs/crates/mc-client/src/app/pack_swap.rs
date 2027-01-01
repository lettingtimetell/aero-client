//! Changing the resource packs while the game goes on.
//!
//! java: `Minecraft.refreshResources`, which the game waits for. Here the new packs are made
//! ready beside the game, and one frame puts everything in place
//! ([`Client::adopt_resource_packs`]), so no picture mixes old and new:
//!
//! 1. A thread reads and bakes the packs ([`PackOrder::prepare`](super::assets::PackOrder)),
//!    fills the block atlas's textures and decodes the pictures the next steps ask for.
//! 2. The game's thread builds a second render stack from them, a few milliseconds a frame
//!    ([`NewStack`]).
//! 3. In a world, the terrain workers mesh what is on screen with the new models into that
//!    stack ([`NewWorld`]).
//!
//! A change asked for while one is on its way takes its place, and so does one whose stack no
//! longer fits (another window size, GUI scale or graphics device). A reload that fails leaves the
//! game as it was.
//!
//! `MC_PACK_SWAP=0` reloads inside one frame, as the capture and export modes always do: their
//! pictures must not depend on how fast a thread was.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mc_math::ChunkSectionPos;
use mc_render::atlas_transfer::{
    AtlasFiller, AtlasShareScope, FilledTexture, PausedAtlasShare, ReadyAtlas,
};
use mc_render::terrain::{MeshQueue, TerrainRenderer};
use mc_render::{Camera, Gpu, PhaseList};
use mc_ui::screen_stack::ScreenCtx;
use mc_ui::widget::{DrawList, UiTexture};

use super::assets::{clear_active_server_resource_pack, PreparedPacks};
use super::driver::{Client, StackLook, StackParts, BLOCK_ATLAS_TEXTURE};
use crate::error::ClientError;

/// A change that is done sooner than this never shows the bar.
const BAR_AFTER: Duration = Duration::from_millis(150);
/// How much of a frame goes into building the new stack. A single step can take longer.
const BUILD_SLICE: Duration = Duration::from_millis(3);

/// [`BUILD_SLICE`], or a third of a frame while they are long: a menu draws only 30 a second.
fn build_slice(frames_per_second: u32) -> Duration {
    BUILD_SLICE.max(Duration::from_secs(1) / (3 * frames_per_second.max(34)))
}

/// How much of a frame goes into uploading the new sections, besides the first one.
const UPLOAD_SLICE: Duration = Duration::from_millis(1);
/// How many of the sections on screen are handed to the new queue each frame.
const SECTIONS_A_FRAME: usize = 384;
/// The new packs are not kept back longer than this for sections that are not meshed yet.
const WORLD_PATIENCE: Duration = Duration::from_secs(10);
/// Nor for more than this on the graphics card, which holds the old sections as well.
const WORLD_BYTES: u64 = 384 << 20;

/// The resource-pack change on its way, if any.
#[derive(Default)]
pub(crate) struct PackSwap {
    change: Option<Change>,
}

struct Change {
    asked: Instant,
    /// Another change was asked for since: this one's result is dropped.
    outdated: Arc<AtomicBool>,
    /// How far the thread is.
    percent: Arc<AtomicI32>,
    fits: Fits,
    stage: Stage,
}

enum Stage {
    Reading {
        thread: JoinHandle<Result<ReadPacks, ClientError>>,
        /// Held by the thread while it talks to the graphics driver.
        at_the_card: Arc<Mutex<()>>,
    },
    Building(Box<NewStack>),
}

/// What the thread hands over.
struct ReadPacks {
    packs: PreparedPacks,
    atlas: Option<ReadyAtlas>,
    gui_atlas: Option<FilledTexture>,
    entity_atlas: Option<FilledTexture>,
}

/// What a render stack is built for. It is of no use once any of it has changed.
#[derive(Clone, PartialEq)]
struct Fits {
    device: wgpu::Device,
    format: wgpu::TextureFormat,
    samples: u32,
    size: (u32, u32),
    anaglyph: bool,
    gui_scale: i32,
    monitor_height: u32,
    unicode: bool,
    language: String,
}

impl Drop for PackSwap {
    /// Tell the thread that nobody waits for it, and let it finish what it does with the
    /// graphics driver, which the end of the process must not cut off.
    fn drop(&mut self) {
        if let Some(change) = &self.change {
            change.outdated.store(true, Ordering::Relaxed);
            if let Stage::Reading { at_the_card, .. } = &change.stage {
                drop(at_the_card.lock().unwrap_or_else(PoisonError::into_inner));
            }
        }
    }
}

/// A render stack of the new packs, built a step at a time.
struct NewStack {
    packs: PreparedPacks,
    parts: StackParts,
    /// Between two steps; the atlas it was filled from lives in `packs`.
    share: Option<PausedAtlasShare>,
    entity_atlas: Option<FilledTexture>,
    /// The textures the old stack has, which the first frame with the new one will ask for.
    gui_textures: std::vec::IntoIter<UiTexture>,
    entity_textures: std::vec::IntoIter<String>,
    /// When the last part was there.
    built: Option<Instant>,
    world: Option<NewWorld>,
}

impl NewStack {
    fn new(read: ReadPacks, wanted: Wanted, anaglyph: bool) -> NewStack {
        // From here on textures are loaded for the new packs.
        mc_assets::forget_large_textures();
        let share = match read.atlas {
            Some(atlas) => AtlasShareScope::begin_ready(atlas),
            None => AtlasShareScope::begin(read.packs.stack_source().atlas, anaglyph),
        };
        NewStack {
            packs: read.packs,
            parts: StackParts::new(read.gui_atlas),
            share: share.pause(),
            entity_atlas: read.entity_atlas,
            gui_textures: wanted.gui.into_iter(),
            entity_textures: wanted.entities.into_iter(),
            built: None,
            world: None,
        }
    }

    /// Build for about as long as `slice`.
    fn build(&mut self, gpu: &Gpu, look: StackLook<'_>, slice: Duration) {
        if self.built.is_some() {
            return;
        }
        let share = self.share.take().map(PausedAtlasShare::resume);
        // A phase that looks up a sprite must find the new packs' one.
        let models = self.packs.mesh_look();
        let started = Instant::now();
        loop {
            let step = Instant::now();
            let mut next = || {
                let source = self.packs.stack_source();
                self.parts.build_next(gpu, source, look) || self.load_next(gpu)
            };
            let more = match models {
                Some(models) => models.with(next),
                None => next(),
            };
            let took = step.elapsed();
            if took > BUILD_SLICE {
                tracing::debug!(
                    ms = took.as_secs_f64() * 1000.0,
                    step = self.parts.step(),
                    left = self.gui_textures.len() + self.entity_textures.len(),
                    "a long step of the new render stack"
                );
            }
            if !more {
                self.built = Some(Instant::now());
                break;
            }
            if started.elapsed() >= slice {
                break;
            }
        }
        self.share = share.and_then(AtlasShareScope::pause);
    }

    /// Load the next texture the old stack has; `false` when there is none left.
    fn load_next(&mut self, gpu: &Gpu) -> bool {
        let resources = self.packs.stack_source().resources;
        if let (Some(filled), Some(entities)) = (self.entity_atlas.take(), &mut self.parts.entities)
        {
            entities.adopt_texture(gpu, BLOCK_ATLAS_TEXTURE, filled.texture, filled.rgba);
            return true;
        }
        if let (Some(key), Some(ui)) = (self.gui_textures.next(), &mut self.parts.ui) {
            let _ = ui.renderer.ensure_texture(gpu, resources, &key);
            return true;
        }
        if let (Some(path), Some(entities)) =
            (self.entity_textures.next(), &mut self.parts.entities)
        {
            let _ = entities.load_texture(gpu, resources, &path);
            return true;
        }
        false
    }

    /// Whether nothing speaks against showing it now. `in_a_world`: its sections come first.
    fn is_ready(&self, in_a_world: bool) -> bool {
        let Some(built) = self.built else {
            return false;
        };
        let done = match &self.world {
            Some(world) => world.waiting.is_empty() || world.is_full,
            None => !in_a_world,
        };
        done || built.elapsed() > WORLD_PATIENCE
    }

    /// The world is gone, and with it the sections meshed so far.
    fn forget_world(&mut self) {
        if let (Some(world), Some(terrain)) = (self.world.take(), &self.parts.terrain) {
            let mut terrain = terrain.borrow_mut();
            terrain.cancel_all_pending_uploads();
            for pos in world.uploaded {
                terrain.remove(pos);
            }
        }
    }
}

/// The sections on screen, meshed again for a [`NewStack`] with models that are not published yet.
pub(crate) struct NewWorld {
    queue: MeshQueue,
    /// The sections on screen that the queue has not been told of yet, the nearest last.
    later: Vec<ChunkSectionPos>,
    uploaded: HashSet<ChunkSectionPos>,
    /// What was on screen or on its way when the meshing began, and is not uploaded yet.
    waiting: HashSet<ChunkSectionPos>,
    total: usize,
    is_full: bool,
}

/// The textures of the current render stack that come from the packs.
#[derive(Clone, Default)]
struct Wanted {
    gui: Vec<UiTexture>,
    entities: Vec<String>,
}

impl Wanted {
    /// Decode the files of these textures for the game's thread.
    fn decode(&self, resources: &mc_assets::ResourceManager, go_on: &dyn Fn() -> bool) {
        let gui = self.gui.iter().filter_map(|key| match key {
            UiTexture::Resource(location) => resources.load(location).ok(),
            UiTexture::Font(sheet) => mc_ui::font::font_texture_resource(resources, *sheet)
                .ok()
                .map(|resource| resource.data),
            UiTexture::Solid => None,
        });
        let entities = self.entities.iter().filter_map(|path| {
            let location = mc_assets::ResourceLocation::parse(path).ok()?;
            resources.load(&location).ok()
        });
        for file in gui.chain(entities) {
            if !go_on() || !mc_assets::decode_texture_ahead(&file) {
                break;
            }
        }
    }
}

/// Whether packs change beside the game at all.
fn beside_the_game() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("MC_PACK_SWAP").is_none_or(|value| value != "0"))
}

impl Client {
    /// Whether a change of the resource packs is on its way.
    #[must_use]
    pub fn is_changing_packs(&self) -> bool {
        self.pack_swap.change.is_some()
    }

    /// Whether the change has come to meshing the sections on screen.
    #[must_use]
    pub fn is_meshing_for_new_packs(&self) -> bool {
        matches!(
            &self.pack_swap.change,
            Some(Change { stage: Stage::Building(stack), .. }) if stack.world.is_some()
        )
    }

    /// java: `Minecraft.scheduleResourcesRefresh`: the next frame starts to reload the packs
    /// that are selected.
    pub fn schedule_pack_reload(&mut self) {
        self.pending_pack_reload = true;
    }

    /// Once per frame, at its start: begin the reload that was asked for, and put packs that are
    /// ready in place.
    pub fn change_packs(&mut self, gpu: &Gpu, phases: &mut PhaseList) {
        if std::mem::take(&mut self.pending_pack_reload) {
            self.start_pack_swap(gpu, phases);
        }
        self.drive_pack_swap(gpu, phases);
    }

    fn start_pack_swap(&mut self, gpu: &Gpu, phases: &mut PhaseList) {
        if !beside_the_game() || self.replay_deterministic_mesh {
            self.reload_packs_now(gpu, phases);
            return;
        }
        if let Some(change) = &self.pack_swap.change {
            // It starts again in `drive_pack_swap` once its thread has stopped.
            change.outdated.store(true, Ordering::Relaxed);
            return;
        }
        self.memory_limit_reloading(true);
        let order =
            self.assets
                .order_packs(&self.config, &self.settings, gpu.atlas_max_dimension());
        let fits = self.stack_fits(gpu);
        let wanted = self.textures_on_the_card();
        let outdated = Arc::new(AtomicBool::new(false));
        let percent = Arc::new(AtomicI32::new(0));
        let at_the_card = Arc::new(Mutex::new(()));
        let filler = AtlasFiller::of(gpu).filter(|_| self.render.is_some());
        let anaglyph = self.settings.anaglyph;
        let (stop, shown, card) = (outdated.clone(), percent.clone(), at_the_card.clone());
        let read = move || {
            let go_on = || !stop.load(Ordering::Relaxed);
            let packs = order.prepare(&go_on, &mut |stage, percent| {
                tracing::debug!(stage, percent, "reloading resource packs");
                shown.store(percent, Ordering::Relaxed);
            })?;
            let started = Instant::now();
            let source = packs.stack_source();
            wanted.decode(source.resources, &go_on);
            let decode_ms = started.elapsed().as_secs_f64() * 1000.0;
            let started = Instant::now();
            let _card = card.lock().unwrap_or_else(PoisonError::into_inner);
            let atlas = filler
                .as_ref()
                .and_then(|filler| filler.fill(source.atlas, anaglyph, &go_on));
            let gui_atlas = atlas.as_ref().map(ReadyAtlas::base);
            let entity_atlas = atlas
                .as_ref()
                .filter(|_| wanted.entities.iter().any(|key| key == BLOCK_ATLAS_TEXTURE))
                .map(ReadyAtlas::base);
            tracing::debug!(
                decode_ms,
                atlas_ms = started.elapsed().as_secs_f64() * 1000.0,
                "the new packs' textures"
            );
            Ok(ReadPacks {
                packs,
                atlas,
                gui_atlas,
                entity_atlas,
            })
        };
        let thread = std::thread::Builder::new()
            .name("resource-packs".to_owned())
            .spawn(move || {
                mc_render::priority::below_the_game();
                mc_core::panic_scope::contain_for_join(read)
            });
        match thread {
            Ok(thread) => {
                self.pack_swap.change = Some(Change {
                    asked: Instant::now(),
                    outdated,
                    percent,
                    fits,
                    stage: Stage::Reading {
                        thread,
                        at_the_card,
                    },
                });
            }
            Err(error) => {
                tracing::warn!(%error, "no thread for the resource packs; reloading at once");
                self.reload_packs_now(gpu, phases);
            }
        }
    }

    /// The next step of the change on its way (an `Option` test otherwise).
    fn drive_pack_swap(&mut self, gpu: &Gpu, phases: &mut PhaseList) {
        let Some(mut change) = self.pack_swap.change.take() else {
            return;
        };
        if change.fits != self.stack_fits(gpu) {
            change.outdated.store(true, Ordering::Relaxed);
        }
        // A capture or an export that began in the meantime counts frames.
        let now = self.replay_deterministic_mesh;
        let outdated = change.outdated.load(Ordering::Relaxed);
        change.stage = match change.stage {
            Stage::Reading { thread, .. } if now || thread.is_finished() => {
                let read = thread.join().unwrap_or_else(|_| {
                    Err(ClientError::Io(std::io::Error::other(
                        "the resource packs' thread panicked",
                    )))
                });
                match read {
                    _ if outdated => return self.change_packs_again(gpu, phases),
                    Ok(read) => {
                        tracing::debug!(
                            ms = change.asked.elapsed().as_secs_f64() * 1000.0,
                            "resource packs read"
                        );
                        let wanted = self.textures_on_the_card();
                        Stage::Building(Box::new(NewStack::new(
                            read,
                            wanted,
                            self.settings.anaglyph,
                        )))
                    }
                    // Only the server's pack is left out, for the rest of the visit.
                    Err(ClientError::ServerPackMemory)
                        if clear_active_server_resource_pack(&self.config) =>
                    {
                        return self.change_packs_again(gpu, phases);
                    }
                    Err(error) => {
                        tracing::error!(%error, "resource pack reload failed");
                        self.memory_limit_reloading(false);
                        return;
                    }
                }
            }
            Stage::Building(_) if outdated => {
                drop(change);
                return self.change_packs_again(gpu, phases);
            }
            stage => stage,
        };
        if let Stage::Building(stack) = &mut change.stage {
            if self.render.is_some() && !now {
                let (width, height) = (gpu.config.width, gpu.config.height);
                let slice = build_slice(self.frames_per_second());
                stack.build(gpu, self.stack_look(width, height), slice);
                if !stack.is_ready(self.session.is_some()) {
                    self.pack_swap.change = Some(change);
                    return;
                }
            }
            self.show_new_stack(gpu, phases, change);
        } else {
            self.pack_swap.change = Some(change);
        }
    }

    /// Put a new stack in place of the current one.
    fn show_new_stack(&mut self, gpu: &Gpu, phases: &mut PhaseList, change: Change) {
        let Stage::Building(stack) = change.stage else {
            return;
        };
        let ready_ms = change.asked.elapsed().as_secs_f64() * 1000.0;
        mc_core::frame_parts::expect_a_long_frame();
        let NewStack {
            packs,
            parts,
            built,
            world,
            ..
        } = *stack;
        let sections = world.as_ref().map(|world| world.uploaded.len());
        let new = built.map(|_| (parts, world));
        match self.adopt_resource_packs(gpu, phases, packs, new) {
            Ok(outcome) => {
                tracing::info!(ready_ms, ?sections, ?outcome, "resource packs reloaded");
            }
            Err(error) => tracing::error!(%error, "resource pack reload failed"),
        }
        self.mesh_queue.record_offers(false);
        mc_assets::forget_textures_ahead();
        self.memory_limit_reloading(false);
    }

    /// Start over with what is selected now.
    fn change_packs_again(&mut self, gpu: &Gpu, phases: &mut PhaseList) {
        self.mesh_queue.record_offers(false);
        mc_assets::forget_textures_ahead();
        self.start_pack_swap(gpu, phases);
    }

    /// Reload inside this frame.
    fn reload_packs_now(&mut self, gpu: &Gpu, phases: &mut PhaseList) {
        let mut progress = |stage: &str, percent: i32| {
            tracing::debug!(stage, percent, "reloading resource packs");
        };
        self.memory_limit_reloading(true);
        match self.reload_resource_packs(Some(gpu), Some(phases), &mut progress) {
            Ok(outcome) => tracing::info!(?outcome, "resource packs reloaded"),
            Err(error) => tracing::error!(%error, "resource pack reload failed"),
        }
        self.memory_limit_reloading(false);
    }

    fn stack_fits(&self, gpu: &Gpu) -> Fits {
        Fits {
            device: gpu.device.clone(),
            format: gpu.config.format,
            samples: gpu.sample_count(),
            size: (gpu.config.width, gpu.config.height),
            anaglyph: self.settings.anaglyph,
            gui_scale: self.settings.gui_scale,
            monitor_height: self.gui_monitor,
            unicode: self.settings.force_unicode_font,
            language: self.settings.language.clone(),
        }
    }

    fn textures_on_the_card(&self) -> Wanted {
        let Some(render) = &self.render else {
            return Wanted::default();
        };
        Wanted {
            gui: render
                .ui
                .with(|ui| ui.renderer.resident_textures().cloned().collect()),
            entities: render.entities.with(|entities| {
                let keys = entities.resident_textures();
                keys.map(str::to_owned).collect()
            }),
        }
    }

    /// Once per frame in a world, after its own terrain: mesh the sections on screen for the new
    /// stack, once its phases are there (an `Option` test otherwise).
    pub(crate) fn mesh_for_new_packs(&mut self, gpu: &Gpu, camera: &Camera) {
        let fps = self.frames_per_second();
        let Some(Change {
            stage: Stage::Building(stack),
            ..
        }) = &mut self.pack_swap.change
        else {
            return;
        };
        let (Some(_), Some(session), Some(render)) = (stack.built, &self.session, &self.render)
        else {
            return;
        };
        let NewStack {
            packs,
            parts,
            world: new,
            ..
        } = &mut **stack;
        let Some(terrain) = &parts.terrain else {
            return;
        };
        let world = &session.state().world;
        let new = new.get_or_insert_with(|| {
            self.mesh_queue.record_offers(true);
            // Uploads look for light blocks while a ray-traced pack runs.
            let core = self.tw_shaders.core().clone();
            terrain.borrow_mut().set_shader_core(Some(core));
            let mut waiting = self.uploaded_sections.clone();
            waiting.extend(self.mesh_queue.owed());
            waiting.extend(render.terrain.borrow().pending_upload_positions());
            waiting.retain(|pos| world.is_chunk_loaded(pos.chunk_pos()));
            let mut queue = MeshQueue::new();
            queue.set_look(packs.mesh_look());
            queue.set_settings(self.mesh_queue.settings());
            queue.set_allow_block_alternatives(self.mesh_queue.allow_block_alternatives());
            let mut later: Vec<_> = waiting.iter().copied().collect();
            later.sort_unstable_by_key(|pos| {
                let middle = pos.origin().to_vec3() + mc_math::DVec3::splat(8.0);
                std::cmp::Reverse(middle.distance_squared(camera.pos) as u64)
            });
            NewWorld {
                queue,
                later,
                uploaded: HashSet::with_capacity(waiting.len()),
                total: waiting.len(),
                waiting,
                is_full: false,
            }
        });
        // Another mesher setting: the game's own queue has been offered every section again.
        let (old, wanted) = (new.queue.settings(), self.mesh_queue.settings());
        let alternatives = self.mesh_queue.allow_block_alternatives();
        new.queue.set_layer_shade(wanted.layer_shade);
        if new.queue.settings() != wanted || new.queue.allow_block_alternatives() != alternatives {
            tracing::debug!(
                ?old,
                ?wanted,
                "meshing for the new packs with other settings"
            );
            let again = new.queue.in_flight_positions();
            new.queue.set_settings(wanted);
            new.queue.set_allow_block_alternatives(alternatives);
            new.queue.enqueue_all(world, again);
        }
        let nearest = new.later.len().saturating_sub(SECTIONS_A_FRAME);
        new.queue
            .enqueue_all(world, new.later.drain(nearest..).rev());
        new.queue.enqueue_all(world, self.mesh_queue.take_offers());

        let mut terrain = terrain.borrow_mut();
        if mc_render::terrain::phase::blank_sections_directly() {
            for section in new.queue.take_blank_sections() {
                new.waiting.remove(&section.pos);
                if !world.is_chunk_loaded(section.pos.chunk_pos()) {
                    if terrain.remove_if_revision(section.pos, section.revision) {
                        new.uploaded.remove(&section.pos);
                    }
                } else if terrain.install_blank(section) {
                    new.uploaded.insert(section.pos);
                }
            }
        }
        let mut done = new.queue.dispatch_for_frame_with_elapsed(
            world,
            camera.pos,
            fps,
            self.settings.limit_framerate,
            0,
        );
        done.retain(|mesh| {
            let loaded = world.is_chunk_loaded(mesh.pos().chunk_pos());
            if !loaded {
                new.waiting.remove(&mesh.pos());
                if terrain.remove_if_revision(mesh.pos(), mesh.revision()) {
                    new.uploaded.remove(&mesh.pos());
                }
            }
            loaded
        });
        let until = Instant::now() + UPLOAD_SLICE;
        let upload =
            terrain.upload_all_with_deadline_retaining_revisioned(gpu, done, camera.pos, until);
        for pos in upload.uploaded_positions() {
            new.uploaded.insert(*pos);
            new.waiting.remove(pos);
        }
        new.is_full = terrain.gpu_memory().bytes >= WORLD_BYTES;
    }

    /// The world is replaced or left: nothing meshed for the new stack is of use any more.
    pub(crate) fn forget_world_of_new_packs(&mut self) {
        if let Some(Change {
            stage: Stage::Building(stack),
            ..
        }) = &mut self.pack_swap.change
        {
            stack.forget_world();
            self.mesh_queue.record_offers(false);
        }
    }

    /// The new stack is in place: its sections and its queue take over from the old ones.
    pub(crate) fn adopt_new_world(&mut self, new: NewWorld, terrain: &mut TerrainRenderer) {
        let NewWorld {
            mut queue,
            later,
            mut uploaded,
            ..
        } = new;
        // The models it meshed with are the published ones now.
        queue.set_look(None);
        queue.set_slow_mesh_deadline(self.mesh_queue.slow_mesh_deadline());
        queue.set_diagnostics_enabled(self.mesh_queue.diagnostic_stats().is_some());
        let mut offers = self.mesh_queue.take_offers();
        offers.extend(later);
        self.mesh_queue.cancel_all();
        if let Some(session) = &self.session {
            let world = &session.state().world;
            queue.enqueue_all(world, offers);
            uploaded.retain(|&pos| {
                let loaded = world.is_chunk_loaded(pos.chunk_pos());
                if !loaded {
                    terrain.remove(pos);
                }
                loaded
            });
        }
        self.mesh_queue = queue;
        self.uploaded_sections = uploaded;
    }

    /// The line and the bar that say new packs are on their way, over every screen and in the
    /// world: vanilla's progress bar, small, in the corner at the bottom right.
    pub(crate) fn draw_pack_swap(&mut self, list: &mut DrawList, ctx: &ScreenCtx) {
        let Some(change) = &self.pack_swap.change else {
            return;
        };
        let in_world_without_hud = self.hide_gui && self.ui.shows_world();
        if in_world_without_hud || change.asked.elapsed() < BAR_AFTER {
            return;
        }
        const TEXT: &str = "Loading resource packs...";
        const WIDTH: i32 = 100;
        let done = change.share_done() * WIDTH / 100;
        let (right, bottom) = (ctx.width - 4, ctx.height - 4);
        let left = right - WIDTH;
        // java: `LoadingScreenRenderer.setLoadingProgress`' two colours and its 2-pixel height.
        list.rect(left, bottom - 2, right, bottom, 0xFF80_8080);
        list.rect(left, bottom - 2, left + done, bottom, 0xFF80_FF80);
        let x = right - self.font.string_width(TEXT);
        self.font
            .draw_string_with_shadow(list, TEXT, x as f32, (bottom - 13) as f32, -1);
    }
}

impl Change {
    /// How far the change is, in percent: the thread's part, the phases, the sections.
    fn share_done(&self) -> i32 {
        match &self.stage {
            Stage::Reading { .. } => self.percent.load(Ordering::Relaxed).clamp(0, 100) / 2,
            Stage::Building(stack) => match &stack.world {
                None => 50 + (stack.parts.step() as i32).min(26) * 20 / 26,
                Some(world) => {
                    let left = world.waiting.len() * 30 / world.total.max(1);
                    100 - left.min(30) as i32
                }
            },
        }
    }
}
