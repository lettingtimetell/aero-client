//! Asset loading and resource-pack reloading.
//!
//! java: the middle third of `Minecraft.startGame` (`:493`–`:562`) plus `refreshResources`
//! (`:788`). Vanilla interleaves "build the pack stack", "reload every listener" and "construct
//! the subsystem that consumes the result"; here the first two are [`GameAssets::load`] and
//! [`GameAssets::reload_packs`], and constructing subsystems is [`crate::app::driver`]'s job.
//!
//! # What reloads — read this before touching pack swapping
//!
//! Everything, now. [`GameAssets::reload_packs`] re-stacks the packs and re-derives *all* of it:
//! the language table, the font, the sound registry, **and** the baked block models, the stitched
//! block atlas, the item models and the biome colormaps. The last four used to be frozen at first
//! install because `mc_assets::install` and `mc_render::terrain::tint::install_colormaps` were
//! `OnceLock`s; they are now [`mc_assets::model::HotSwap`]s with an explicit
//! [`mc_assets::model::reinstall`] / [`mc_render::terrain::tint::reload_colormaps`] alongside the
//! unchanged first-wins `install`.
//!
//! The same reload can run beside the game: [`PackOrder::prepare`] reads and bakes a stack on a
//! thread without publishing anything, and [`GameAssets::adopt`] puts it in place at once.
//!
//! Two things still need the caller's help, and [`crate::app::driver::Client::reload_resource_packs`]
//! does them:
//!
//! * a re-stitched atlas is baked into `TerrainPhase`'s bind group at construction, so the render
//!   phases must be **rebuilt**, not updated — java: `refreshResources` ends with
//!   `RenderGlobal.loadRenderers()` for exactly this reason;
//! * already-uploaded GUI textures are cached by key in `mc_ui::widget::UiRenderer`, so they need
//!   `invalidate`/`clear_textures`.
//!
//! # Deferred loading
//!
//! [`GameAssets::load`] does the whole load in one call, which is what a test wants. The *game*
//! wants the window open first so the user sees a progress screen, so it uses
//! [`GameAssets::boot`] (packs, language, font — everything the loading screen itself needs) plus
//! an [`AssetLoader`] the frame loop steps through. Both paths run the same stages in the same
//! order and report the same progress; `load` is literally `boot` followed by `step` in a loop.

use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use mc_assets::cache::{BakeInputs, BakedSnapshot, CacheRead};
use mc_assets::model::HeldBake;
use mc_assets::{
    BakeReport, FolderResourcePack, Language, ObjectStorePack, ResourceManager, ResourcePack,
    ZipLimits, ZipResourcePack,
};
use mc_render::settings::GameSettings;
use mc_ui::font::glyphs::{FontData, STANDARD_GALACTIC_FONT};
use mc_version::GameVersion;

use super::driver::StackSource;
use crate::app::config::ClientConfig;
use crate::app::loading::{LoadingScreen, StageProgress};
use crate::app::pack_start_check::clear_selection;
use crate::error::ClientError;

/// The maximum atlas dimension handed to [`mc_assets::bake_all`].
///
/// java: `TextureMap` stitches into whatever `Minecraft.getGLMaximumTextureSize()` reports, which
/// on any modern GPU is at least 16384. 2048 is what S09's own tests use against the real jar and
/// is enough for vanilla's block sprites. It remains the fallback for synchronous or GPU-less
/// loads; once a [`mc_render::Gpu`] exists, its granted limit replaces this value.
pub const MAX_ATLAS_DIMENSION: u32 = 2048;

/// User pack roots in precedence order. The client folder wins over standard Minecraft.
pub(crate) fn user_pack_roots(config: &ClientConfig) -> impl Iterator<Item = &Path> {
    std::iter::once(config.resource_pack_dir.as_path()).chain(
        config
            .resource_pack_fallback_dir
            .as_deref()
            .filter(|fallback| *fallback != config.resource_pack_dir.as_path()),
    )
}

/// Resolve a saved pack name the same way for loading, compatibility checks and its icon.
///
/// `None` when the name cannot be an entry of a pack folder (see [`is_plain_pack_name`]): it
/// then names no pack, and nothing is looked up on disk for it.
pub(crate) fn user_resource_pack_path(config: &ClientConfig, name: &str) -> Option<PathBuf> {
    if !is_plain_pack_name(name) {
        return None;
    }
    Some(
        user_pack_roots(config)
            .map(|root| root.join(name))
            .find(|path| path.exists())
            .unwrap_or_else(|| config.resource_pack_dir.join(name)),
    )
}

/// Whether a saved pack name (from `options.txt`, which travels with a
/// shared game folder) can be the name of an entry directly inside a pack folder.
///
/// java: `ResourcePackRepository`'s constructor only matches saved names against the entries
/// `updateRepositoryEntriesAll` listed in the pack folder, so any other name selects nothing and
/// nothing is looked up for it. `Path::join` would instead follow `..` out of the folder and
/// replace the folder with an absolute name, and on Windows a `\\server\share\...` name makes
/// Windows sign in to that server to look; a device name (`CON`, `COM1.zip`) opens the device on
/// Windows 10. Such names stay in `options.txt` untouched, as vanilla keeps an unmatched name.
fn is_plain_pack_name(name: &str) -> bool {
    use std::path::Component;
    let mut parts = Path::new(name).components();
    let single = matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(_)), None)
    );
    // A separator anywhere (`pack/.` is one component to `components`), a NUL, and on Windows
    // the second separator, a drive or stream colon and the device names.
    single
        && !name.contains(['/', '\0'])
        && !(cfg!(windows)
            && (name.contains(['\\', ':']) || mc_assets::is_windows_device_name(name)))
}

/// Discover packs in both folders, retaining the primary entry for duplicate names.
///
/// The Resource Packs screen lists the folders itself, with each entry's size and time
/// (`app/pack_list.rs`); its tests check that listing against this one.
#[cfg(test)]
pub(crate) fn user_resource_pack_candidates(config: &ClientConfig) -> Vec<(String, PathBuf)> {
    let mut entries = std::collections::BTreeMap::new();
    for root in user_pack_roots(config) {
        let Ok(directory) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in directory.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            #[cfg(target_os = "windows")]
            let key = name.to_lowercase();
            #[cfg(not(target_os = "windows"))]
            let key = name.clone();
            entries.entry(key).or_insert_with(|| (name, entry.path()));
        }
    }
    entries.into_values().collect()
}

/// Maximum decoded width or height accepted for an untrusted resource-pack icon.
///
/// Vanilla delegates to `ImageIO`, but a server-supplied pack can make this input hostile. 4096
/// still permits an icon 128 times larger than its 32-pixel GUI destination while bounding the
/// decoder's strict dimension limits.
const MAX_PACK_ICON_DIMENSION: u32 = 4096;
const MAX_PACK_ICON_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PACK_ICON_ALLOC_BYTES: u64 = 64 * 1024 * 1024;

/// Vanilla's `ResourcePackRepository.dirServerResourcepacks` child directory.
pub const SERVER_RESOURCE_PACK_DIR: &str = "server-resource-packs";
/// `HttpUtil.downloadResourcePack`'s hard byte ceiling (50 MiB).
pub const SERVER_RESOURCE_PACK_MAX_BYTES: u64 = 50 * 1024 * 1024;
/// `deleteOldServerResourcesPacks` retains the ten newest files.
pub const SERVER_RESOURCE_PACK_CACHE_LIMIT: usize = 10;
/// What a 1.7.10 session, whose packs are files named after their URLs, lets the folder grow to:
/// twenty packs of the largest size. An older one is downloaded again when its server sends it.
const SERVER_RESOURCE_PACKS_V5_MAX_BYTES: u64 = 20 * SERVER_RESOURCE_PACK_MAX_BYTES;
const SERVER_RESOURCE_PACK_ACTIVE_MARKER: &str = ".active";
const SERVER_RESOURCE_PACK_PART_SUFFIX: &str = ".part";
/// How long a download waits without progress: for the connection and the response head after
/// the request starts, then for each piece of the body after the one before. A deliberate
/// difference: java's `HttpUtil` sets no time limit and `HttpURLConnection` has none by default,
/// so a stalled server keeps vanilla's download (and its "Downloading Resource Pack" screen)
/// waiting forever with no C19; here the download then fails (FAILED_DOWNLOAD). There is no limit
/// on the whole download, so a big pack on a slow link is read to its end, as in vanilla.
const SERVER_RESOURCE_PACK_IDLE_LIMIT: Duration = Duration::from_secs(30);
/// What vanilla's pack download says about itself: the defaults of
/// Java's `HttpURLConnection`, under the Java 8 runtime (8u51) the launcher runs 1.8.9 on. The
/// request goes to a host the server names, usually its own, so a client-specific value would
/// tell the server operator which client the player uses.
const SERVER_RESOURCE_PACK_USER_AGENT: &str = "Java/1.8.0_51";
/// java: `sun.net.www.protocol.http.HttpURLConnection.acceptString`.
const SERVER_RESOURCE_PACK_ACCEPT: &str = "text/html, image/gif, image/jpeg, *; q=.2, */*; q=.2";
/// `HttpURLConnection` makes a bounded number of requests while following redirects.
///
/// Java 8's loop runs while fewer than `http.maxRedirects` (20) redirects were followed, so it
/// makes at most twenty requests and throws when the twentieth answers with another redirect.
/// The bound also keeps a server from holding a resource-pack worker in a redirect loop forever.
const SERVER_RESOURCE_PACK_MAX_REQUESTS: usize = 20;
/// A `Location` header is metadata, not a resource-pack body. Bound it separately so a redirect
/// cannot use the response-header budget to make the next URL unreasonably large.
const SERVER_RESOURCE_PACK_MAX_REDIRECT_LOCATION_BYTES: usize = 8 * 1024;

/// Decoded `pack.png` pixels ready for `UiRenderer::upload`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackIconImage {
    /// Tightly packed RGBA8 pixels.
    pub rgba: Vec<u8>,
    /// Source image width. Resource-pack icons are scaled to 32 pixels by the UI.
    pub width: u32,
    /// Source image height. Resource-pack icons are scaled to 32 pixels by the UI.
    pub height: u32,
}

/// Metadata and optional icon used to construct one resource-pack selection row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourcePackUiData {
    /// Flattened `pack.mcmeta` description, including vanilla's red fallback on failure.
    pub description: String,
    /// Declared pack format, or `None` when metadata was absent or malformed.
    pub pack_format: Option<i64>,
    /// Decoded root `pack.png`. `None` means the UI must use the built-in default icon.
    pub icon: Option<PackIconImage>,
}

/// Everything loaded from disk that the rest of the client reads.
///
/// java: the cluster of fields `startGame` assigns — `mcResourceManager`, `mcLanguageManager`,
/// `fontRendererObj`'s data, `textureMapBlocks`, `mcSoundHandler`'s registry.
pub struct GameAssets {
    /// The stacked resource packs.
    pub resources: ResourceManager,
    /// The active language table. java: `LanguageManager`'s current `Locale`.
    pub language: Language,
    /// `ascii.png` + `glyph_sizes.bin`, for S15's `FontRenderer` and S12's nameplates.
    pub font: FontData,
    /// The stitched block atlas. java: `textureMapBlocks`.
    pub atlas: mc_assets::Atlas,
    /// What baking found. java: vanilla logs missing models and carries on; so does this.
    pub bake: BakeReport,
    /// `sounds.json`, resolved across the whole pack stack.
    pub sounds: mc_audio::SoundRegistry,
    /// Whether the block models and atlas in this struct are the ones actually installed
    /// globally. True after [`GameAssets::load`] and after every [`GameAssets::reload_packs`];
    /// false in between [`GameAssets::boot`] and the [`AssetLoader`] reaching its model stage.
    pub models_installed: bool,
    /// Whether every stage has run. `false` for a [`GameAssets::boot`] result that an
    /// [`AssetLoader`] is still stepping through — the atlas is a 1×1 placeholder until then, so
    /// nothing may build a `TerrainPhase` from it.
    pub ready: bool,
    /// Bake with the Connected Textures mod's tiles and table. Set
    /// from the mod settings before the first bake; `false` bakes exactly vanilla.
    pub connected_textures: bool,
    /// Bake with Item Renderer's custom item textures: the packs' `cit` textures stitched and
    /// their models baked. `false` bakes exactly vanilla.
    pub custom_items: bool,
}

/// The bake-cache key tag of a connected-textures bake: its atlas holds the CTM tiles, so it
/// answers a different question than the vanilla bake of the same pack stack.
const CTM_BAKE_KEY: &[u8] = b"connected-textures v1";

/// The bake-cache key tag of a custom-item-textures bake: its atlas holds the packs' custom item
/// textures. Its version goes up whenever the same packs would bake differently.
const CIT_BAKE_KEY: &[u8] = b"custom-item-textures v4";

impl std::fmt::Debug for GameAssets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GameAssets")
            .field("packs", &self.resources.pack_names())
            .field("language", &self.language.code())
            .field("atlas", &(self.atlas.w, self.atlas.h))
            .field("sounds", &self.sounds.len())
            .field("models_installed", &self.models_installed)
            .finish()
    }
}

/// java: the first `IResourceManagerReloadListener` pass — building the pack stack itself.
pub const STAGE_PACKS: &str = "Reloading resource packs";
/// java: `LanguageManager.onResourceManagerReload`.
pub const STAGE_LANGUAGE: &str = "Loading language";
/// java: `FontRenderer.onResourceManagerReload`.
pub const STAGE_FONTS: &str = "Loading fonts";
/// java: `ModelManager.onResourceManagerReload` — `ModelBakery` plus `TextureMap.loadSprites`.
pub const STAGE_MODELS: &str = "Baking block models";
/// java: `GrassColorReloadListener` and `FoliageColorReloadListener`.
pub const STAGE_COLORMAPS: &str = "Loading colormaps";
/// java: `SoundHandler.onResourceManagerReload`.
pub const STAGE_SOUNDS: &str = "Loading sounds";

/// The stages the loader walks, with weights measured against the real 1.8.9 assets: baking
/// 1251 block states and stitching the atlas dominates everything else combined.
fn stages() -> StageProgress {
    StageProgress::new(vec![
        (STAGE_PACKS, 2),
        (STAGE_LANGUAGE, 1),
        (STAGE_FONTS, 2),
        (STAGE_MODELS, 60),
        (STAGE_COLORMAPS, 1),
        (STAGE_SOUNDS, 4),
    ])
}

/// A 1×1 transparent atlas, standing in until the model stage runs.
///
/// Not an empty `Vec`: `TerrainRenderer::new` and `ParticlePhase::install_block_atlas` upload
/// `atlas.texture` as a `w × h` RGBA image, and a zero-sized wgpu texture is a validation error.
/// Nothing should reach it — [`GameAssets::ready`] says so — but a placeholder that survives being
/// uploaded turns a mistake into a blank texture instead of a device loss.
fn placeholder_atlas() -> mc_assets::Atlas {
    mc_assets::Atlas {
        texture: vec![0u8; 4],
        mipmaps: Vec::new(),
        w: 1,
        h: 1,
    }
}

/// The expensive half of an asset load, steppable one stage at a time.
///
/// java: the body of `SimpleReloadableResourceManager.reloadResources`' listener loop, which
/// vanilla runs to completion in one call. Splitting it is what lets the frame loop present the
/// progress screen between stages — see [`GameAssets::boot`].
#[derive(Debug)]
pub struct AssetLoader {
    stages: StageProgress,
    /// The texture limit used for both the bake and its cache identity. Deferred loading begins
    /// before a GPU exists, then the driver replaces the fallback with the granted device limit
    /// immediately before the model stage.
    atlas_max_dimension: u32,
    /// Where the last bake was stored and what question it answers, or `None` when the cache is
    /// off (`MC_RS_NO_BAKE_CACHE`) or the pack stack could not be stamped precisely enough to key
    /// one on. See [`bake_cache_inputs`].
    cache: Option<(PathBuf, BakeInputs)>,
    /// Write a new bake to the cache on a writer thread ([`finish_bake_saves`]) rather than in
    /// the frame that baked it: the windowed start and every reload. [`GameAssets::load`], whose
    /// callers read the cache file straight after, writes it before returning.
    save_in_background: bool,
    /// A reload: a stack this run baked before is published again instead of read or baked
    /// ([`reinstall_published`]). A start (nothing published yet) keeps to the cache and the
    /// bake.
    reuse_published: bool,
    /// A reload beside the game: the bake and the colormaps are kept here for
    /// [`GameAssets::adopt`] instead of being published. `None` publishes each as it is made.
    held: Option<HeldBack>,
}

/// What a reload beside the game has made and nobody reads yet.
#[derive(Debug, Clone, Copy, Default)]
struct HeldBack {
    bake: Option<HeldBake>,
    colormaps: Option<&'static mc_render::terrain::tint::Colormaps>,
}

#[cfg(test)]
thread_local! {
    /// Full bakes the asset loader started on this thread (tests run in parallel; each counts
    /// its own).
    static BAKES_ON_THIS_THREAD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Test builds only: the process-wide model registry's generation moves on every install, and
/// every test that builds a client loads assets. A test that needs the generation to hold still
/// (the atlas batch driver test) takes the write side; each install takes the read side. Added, after the no-assert suite caught that test reading "stale" while
/// a parallel test built a client.
#[cfg(test)]
pub(crate) fn installed_generation_lock() -> &'static std::sync::RwLock<()> {
    static LOCK: std::sync::OnceLock<std::sync::RwLock<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::RwLock::new(()))
}

/// First-wins on a cold process, replacing on a reload. [`mc_assets::install`] is kept for the
/// first call precisely so its documented semantics are unchanged.
///
/// `key` is the bake cache's identity of a clean bake (see
/// [`AssetLoader::bake_key`]): a reload whose inputs match a bake published before reuses that
/// bake instead of leaking another ~12 MB copy. `None` keeps the old one-copy-per-reload path.
fn install_or_reinstall(baked: mc_assets::BakedAssets, key: Option<String>) {
    #[cfg(test)]
    let _generation_guard = installed_generation_lock()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if mc_assets::model::installed_generation() == 0 {
        mc_assets::model::install_keyed(baked, key);
    } else {
        mc_assets::model::reinstall_keyed(baked, key);
    }
}

/// What the bakes with a server's pack in them may take together in one run; past it a server's new
/// pack is left out, but never the first one. Every bake stays in memory until the game closes
/// (`mc_assets::model::HotSwap`): about 12 MB with the default textures, more with sharper ones.
/// Bakes of the player's own packs are not counted.
const MAX_SERVER_PACK_BAKES_BYTES: u64 = 3 << 30;

/// What they take now.
static SERVER_PACK_BAKES_BYTES: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    /// Stands for [`MAX_SERVER_PACK_BAKES_BYTES`] on this thread when set.
    static BAKES_LIMIT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

fn bakes_limit() -> u64 {
    #[cfg(test)]
    if let Some(limit) = BAKES_LIMIT.get() {
        return limit;
    }
    MAX_SERVER_PACK_BAKES_BYTES
}

/// Before `baked` is published: count it when a server's pack is part of the stack, and refuse it
/// past [`MAX_SERVER_PACK_BAKES_BYTES`]. One published under `key` before takes nothing more.
fn count_server_pack_bake(
    config: &ClientConfig,
    key: Option<&str>,
    baked: &mc_assets::BakedAssets,
) -> Result<(), ClientError> {
    if active_server_resource_pack_path(config).is_none()
        || key.is_some_and(|key| mc_assets::model::published_bake(key).is_some())
    {
        return Ok(());
    }
    let new = baked.held_bytes();
    let kept = SERVER_PACK_BAKES_BYTES.load(Ordering::Relaxed);
    if kept > 0 && kept.saturating_add(new) > bakes_limit() {
        tracing::warn!(
            kept,
            new,
            "the server's resource pack needs too much memory"
        );
        return Err(ClientError::ServerPackMemory);
    }
    SERVER_PACK_BAKES_BYTES.fetch_add(new, Ordering::Relaxed);
    Ok(())
}

/// The bake an earlier install or reload of this run published under `key`, published again:
/// exactly what [`install_or_reinstall`] would publish after baking the same stack once more.
/// `None` on a cold process or for a stack this run has not baked.
fn reinstall_published(key: &str) -> Option<&'static mc_assets::BakedAssets> {
    #[cfg(test)]
    let _generation_guard = installed_generation_lock()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if mc_assets::model::installed_generation() == 0 {
        return None;
    }
    mc_assets::model::reinstall_published(key)
}

/// Pack contents already hashed this run, so a reload does not read every unchanged pack again
/// to key the bake cache (see [`mc_assets::cache::StampMemo`]).
fn stamp_memo() -> &'static mc_assets::cache::StampMemo {
    static MEMO: std::sync::OnceLock<mc_assets::cache::StampMemo> = std::sync::OnceLock::new();
    MEMO.get_or_init(mc_assets::cache::StampMemo::default)
}

/// One bake waiting for the cache writer.
struct BakeSave {
    path: PathBuf,
    inputs: BakeInputs,
    baked: &'static mc_assets::BakedAssets,
}

/// Bakes queued for the writer and not written yet, and the signal [`finish_bake_saves`] waits
/// on.
fn pending_bake_saves() -> &'static (std::sync::Mutex<usize>, std::sync::Condvar) {
    static PENDING: std::sync::OnceLock<(std::sync::Mutex<usize>, std::sync::Condvar)> =
        std::sync::OnceLock::new();
    PENDING.get_or_init(|| (std::sync::Mutex::new(0), std::sync::Condvar::new()))
}

/// Store a bake for the next start on the cache writer thread (one for the whole run, so two
/// saves of one path never overlap; the later one lands last). Encoding and writing a bake took
/// 10 to 290 ms of the frame that baked it (a 128x pack's cache is 160 MB). A failure is logged
/// and dropped, as before: a cache that cannot be written is a slower start, not a broken game.
fn save_bake_later(path: PathBuf, inputs: BakeInputs, baked: &'static mc_assets::BakedAssets) {
    static WRITER: std::sync::OnceLock<Option<std::sync::mpsc::Sender<BakeSave>>> =
        std::sync::OnceLock::new();
    let writer = WRITER.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::channel::<BakeSave>();
        std::thread::Builder::new()
            .name("bake-cache".to_owned())
            .spawn(move || {
                for job in receiver {
                    let started = std::time::Instant::now();
                    let written = mc_core::panic_scope::contain(|| {
                        // A stack published again may be what the file already holds.
                        if mc_assets::cache::holds_key(&job.path, &job.inputs) {
                            return Ok(false);
                        }
                        mc_assets::cache::save(
                            &job.path,
                            &job.inputs,
                            &BakedSnapshot::of(job.baked),
                        )
                        .map(|()| true)
                    });
                    match written {
                        Ok(Ok(false)) => {}
                        Ok(Ok(true)) => tracing::info!(
                            path = %job.path.display(),
                            ms = started.elapsed().as_secs_f64() * 1000.0,
                            "baked assets cached"
                        ),
                        Ok(Err(error)) => tracing::warn!(
                            path = %job.path.display(), %error, "could not cache the bake"
                        ),
                        Err(_) => tracing::warn!("writing the bake cache panicked"),
                    }
                    let (count, done) = pending_bake_saves();
                    let mut count = count
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *count = count.saturating_sub(1);
                    done.notify_all();
                }
            })
            .ok()
            .map(|_| sender)
    });
    let job = BakeSave {
        path,
        inputs,
        baked,
    };
    {
        let (count, _) = pending_bake_saves();
        *count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) += 1;
    }
    let unsent = match writer {
        Some(sender) => sender.send(job).err().map(|error| error.0),
        None => Some(job),
    };
    if let Some(job) = unsent {
        // No writer thread: write it here, as before.
        if let Err(error) =
            mc_assets::cache::save(&job.path, &job.inputs, &BakedSnapshot::of(job.baked))
        {
            tracing::warn!(path = %job.path.display(), %error, "could not cache the bake");
        }
        let (count, done) = pending_bake_saves();
        let mut count = count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *count = count.saturating_sub(1);
        done.notify_all();
    }
}

/// Wait at most `timeout` for queued bakes to reach the cache (shutdown, so the next start reads
/// the bake this run made). Returns whether none is left.
pub fn finish_bake_saves(timeout: Duration) -> bool {
    let (count, done) = pending_bake_saves();
    let count = count
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (count, _) = done
        .wait_timeout_while(count, timeout, |pending| *pending > 0)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *count == 0
}

impl AssetLoader {
    /// What this loader's bake is, exactly: the on-disk cache's key
    /// for this pack stack, atlas limit, mipmap levels and connected-textures choice. `None`
    /// when the cache is off or the stack could not be stamped precisely.
    fn bake_key(&self) -> Option<String> {
        self.cache
            .as_ref()
            .filter(|(_, inputs)| inputs.is_stampable())
            .map(|(_, inputs)| inputs.key())
    }
    /// Try the on-disk bake cache. `None` means "bake it", for any reason at all — a miss is
    /// never an error here, and every reason is logged with the cache's own name for it.
    fn load_cached_bake(&self, assets: &GameAssets) -> Option<mc_assets::BakedAssets> {
        let (path, inputs) = self.cache.as_ref()?;
        let started = std::time::Instant::now();
        match mc_assets::cache::load(path, inputs) {
            CacheRead::Hit(snapshot) => {
                let assets_out = snapshot.into_assets();
                tracing::info!(
                    path = %path.display(),
                    ms = started.elapsed().as_secs_f64() * 1000.0,
                    packs = ?assets.resources.pack_names(),
                    "baked assets restored from cache"
                );
                Some(assets_out)
            }
            CacheRead::Miss(reason) => {
                tracing::info!(
                    path = %path.display(),
                    %reason,
                    "baking block models from scratch"
                );
                None
            }
        }
    }

    /// Store a finished bake for the next start. Failures are logged and dropped: a cache that
    /// cannot be written is a slower start, not a broken game.
    fn save_bake(&self, baked: &mc_assets::BakedAssets) {
        let Some((path, inputs)) = self.cache.as_ref() else {
            return;
        };
        let started = std::time::Instant::now();
        let snapshot = BakedSnapshot::of(baked);
        match mc_assets::cache::save(path, inputs, &snapshot) {
            Ok(()) => tracing::info!(
                path = %path.display(),
                ms = started.elapsed().as_secs_f64() * 1000.0,
                "baked assets cached"
            ),
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "could not cache the bake");
            }
        }
    }
}

impl AssetLoader {
    /// The loader of what is left of a reload once the packs, the language and the fonts are
    /// read.
    fn after_fonts(cache: Option<(PathBuf, BakeInputs)>, atlas_max_dimension: u32) -> Self {
        let mut stages = stages();
        for _ in 0..3 {
            stages.finish_stage();
        }
        Self {
            stages,
            atlas_max_dimension,
            cache,
            save_in_background: true,
            reuse_published: true,
            held: None,
        }
    }

    /// Publish a new bake, or keep it back for a reload beside the game.
    fn publish(&mut self, baked: mc_assets::BakedAssets, key: Option<String>) {
        match &mut self.held {
            Some(held) => held.bake = Some(mc_assets::model::hold_keyed(baked, key)),
            None => install_or_reinstall(baked, key),
        }
    }

    /// The bake published under `key` earlier in this run, published again (or kept back).
    fn publish_again(&mut self, key: &str) -> Option<&'static mc_assets::BakedAssets> {
        let Some(held) = &mut self.held else {
            return reinstall_published(key);
        };
        held.bake = mc_assets::model::held_published(key);
        held.bake.map(|bake| bake.assets())
    }

    /// The stage [`AssetLoader::step`] will run next, for the loading screen's second line.
    #[must_use]
    pub fn message(&self) -> &'static str {
        self.stages.current().unwrap_or("Done")
    }

    /// Weighted progress, `0..=100`, for [`LoadingScreen::set_loading_progress`].
    #[must_use]
    pub fn percent(&self) -> i32 {
        self.stages.percent()
    }

    /// Whether every stage has run.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.stages.done()
    }

    /// Run exactly one stage. Cheap stages return in microseconds; the model bake is the one
    /// that stalls a frame, which is why it is announced before it runs.
    ///
    /// # Errors
    ///
    /// Model baking failed outright (the atlas could not be packed). A *partial* bake failure is
    /// recorded in [`GameAssets::bake`] and is not an error, exactly as vanilla substitutes
    /// `MissingModel` and carries on.
    pub fn step(
        &mut self,
        assets: &mut GameAssets,
        atlas_max_dimension: u32,
        config: &ClientConfig,
        settings: &GameSettings,
    ) -> Result<(), ClientError> {
        if settings.resource_packs.is_empty() && active_server_resource_pack_path(config).is_none()
        {
            return self.run_stage(assets, atlas_max_dimension, config, settings);
        }
        // java: `refreshResources`' `catch (RuntimeException)` covers whatever goes wrong with
        // somebody else's files, not only the failures the loader reports.
        mc_core::panic_scope::contain(|| {
            self.run_stage(assets, atlas_max_dimension, config, settings)
        })
        .unwrap_or_else(|_| {
            Err(ClientError::Io(std::io::Error::other(
                "a loading stage panicked on the resource packs",
            )))
        })
    }

    fn run_stage(
        &mut self,
        assets: &mut GameAssets,
        atlas_max_dimension: u32,
        config: &ClientConfig,
        settings: &GameSettings,
    ) -> Result<(), ClientError> {
        if self.atlas_max_dimension != atlas_max_dimension {
            self.atlas_max_dimension = atlas_max_dimension;
            self.cache = bake_cache_slot(config, settings, atlas_max_dimension);
        }
        match self.stages.current() {
            Some(STAGE_MODELS) => {
                // A connected-textures bake is keyed apart from the vanilla one.
                // This stage runs once per loader, so the tag is pushed once.
                if assets.connected_textures {
                    if let Some((_, inputs)) = self.cache.as_mut() {
                        inputs.push_opaque("connected_textures", CTM_BAKE_KEY);
                    }
                }
                if assets.custom_items {
                    if let Some((_, inputs)) = self.cache.as_mut() {
                        inputs.push_opaque("custom_items", CIT_BAKE_KEY);
                    }
                }
                // A reload to a stack this run baked or read before (switching back to a pack):
                // its bake is still published, and `reinstall_keyed` would only drop a new one
                // for it.
                let published = if self.reuse_published {
                    self.bake_key().and_then(|key| self.publish_again(&key))
                } else {
                    None
                };
                if let Some(published) = published {
                    tracing::info!(
                        packs = ?assets.resources.pack_names(),
                        "baked assets published again; this stack was baked earlier in this run"
                    );
                    // The cache holds the stack stored last, which may be another one: the next
                    // start with this selection must find it (the writer skips a file that
                    // already holds it).
                    if let Some((path, inputs)) = self.cache.as_ref() {
                        save_bake_later(path.clone(), inputs.clone(), published);
                    }
                    assets.atlas = published.atlas.clone();
                    assets.bake = BakeReport {
                        failures: Vec::new(),
                        model_failures: Vec::new(),
                        model_states_considered: model_states_considered(),
                    };
                    assets.models_installed = true;
                    self.stages.finish_stage();
                    if self.stages.done() {
                        assets.ready = true;
                    }
                    return Ok(());
                }
                if let Some(mut baked) = self.load_cached_bake(assets) {
                    if assets.connected_textures {
                        baked.attach_ctm(&assets.resources);
                    }
                    if assets.custom_items {
                        baked.attach_cit(&assets.resources);
                    }
                    count_server_pack_bake(config, self.bake_key().as_deref(), &baked)?;
                    assets.atlas = baked.atlas.clone();
                    assets.bake = BakeReport {
                        failures: Vec::new(),
                        model_failures: Vec::new(),
                        model_states_considered: model_states_considered(),
                    };
                    // Only clean bakes are ever cached, so a cache hit is keyable.
                    let key = self.bake_key();
                    self.publish(baked, key);
                    assets.models_installed = true;
                    self.stages.finish_stage();
                    if self.stages.done() {
                        assets.ready = true;
                    }
                    return Ok(());
                }

                let started = std::time::Instant::now();
                #[cfg(test)]
                BAKES_ON_THIS_THREAD.with(|bakes| bakes.set(bakes.get() + 1));
                let (baked, bake) = mc_assets::model::bake_all_with_extras(
                    &assets.resources,
                    self.atlas_max_dimension,
                    atlas_mipmap_levels(settings),
                    mc_assets::model::BakeExtras {
                        connected_textures: assets.connected_textures,
                        custom_items: assets.custom_items,
                    },
                )
                .map_err(assets_err)?;
                tracing::info!(
                    ms = started.elapsed().as_secs_f64() * 1000.0,
                    atlas = ?(baked.atlas.w, baked.atlas.h),
                    "block models baked"
                );
                let known = bake.is_clean().then(|| self.bake_key()).flatten();
                count_server_pack_bake(config, known.as_deref(), &baked)?;
                assets.atlas = baked.atlas.clone();
                if !bake.is_clean() {
                    // java: `ModelBakery` logs each failure and substitutes the missing model.
                    tracing::warn!(
                        state_failures = bake.failures.len(),
                        model_failures = bake.model_failures.len(),
                        considered = bake.model_states_considered,
                        "some block states or registered models did not bake"
                    );
                }
                // Only a *clean* bake is ever written. Persisting a bake that fell back to the
                // missing-model placeholder for some states would make a transient problem — a
                // pack half-copied, a file briefly locked — permanent, and the next start would
                // have no way to tell.
                // A bake that fell back to the missing model somewhere is never reused (the same
                // rule as the on-disk cache): a later reload with the same inputs bakes again.
                let key = if bake.is_clean() {
                    if !self.save_in_background {
                        self.save_bake(&baked);
                    }
                    self.bake_key()
                } else {
                    None
                };
                assets.bake = bake;
                self.publish(baked, key.clone());
                // The game goes on while a writer thread stores what is now published under the
                // key (the same bake, or an equal one published earlier).
                if self.save_in_background {
                    if let (Some(key), Some((path, inputs))) = (key, self.cache.as_ref()) {
                        if let Some(published) = mc_assets::model::published_bake(&key) {
                            save_bake_later(path.clone(), inputs.clone(), published);
                        }
                    }
                }
                assets.models_installed = true;
            }
            Some(STAGE_COLORMAPS) => {
                let failed = if let Some(held) = &mut self.held {
                    let (maps, failed) =
                        mc_render::terrain::tint::hold_colormaps(&assets.resources);
                    held.colormaps = maps;
                    failed
                } else {
                    mc_render::terrain::tint::reload_colormaps(&assets.resources).err()
                };
                if let Some(error) = failed {
                    // java: the grass and foliage reload listeners catch IOException
                    // independently. `reload_colormaps` likewise publishes a successful sibling;
                    // a failed map retains its previous buffer, or the zero-filled (black)
                    // initial buffer when no successful load has happened yet.
                    tracing::warn!(%error, "one or more colormaps unavailable; failed map retained");
                }
            }
            Some(STAGE_SOUNDS) => {
                assets.sounds =
                    mc_audio::SoundRegistry::load(&assets.resources).unwrap_or_else(|error| {
                        tracing::warn!(%error, "sounds.json unavailable; running silent");
                        mc_audio::SoundRegistry::empty()
                    });
            }
            // The three boot stages are already finished by `GameAssets::boot`; anything else is
            // a stage list that grew without this match growing with it.
            Some(other) => tracing::warn!(stage = other, "no work registered for loading stage"),
            None => return Ok(()),
        }
        self.stages.finish_stage();
        if self.stages.done() {
            assets.ready = true;
        }
        Ok(())
    }
}

/// Build the resource-pack stack, lowest first.
///
/// java: `refreshResources` (`:790`) — `defaultResourcePacks`, then every enabled repository
/// entry in `gameSettings.resourcePacks` order, then the server-supplied pack. Later entries
/// win, which is `SimpleReloadableResourceManager`'s documented behaviour and S04's too.
///
/// The two default packs are this port's equivalent of vanilla's single `DefaultResourcePack`:
/// the launcher's object store (sounds, language files, the assets the jar does not carry) and
/// the version jar (models, blockstates, block textures). Vanilla gets the second for free by
/// running *inside* it.
///
/// A pack that fails to open is logged and skipped rather than fatal — vanilla's
/// `ResourcePackRepository` does the same, and a corrupt pack in a user's folder must not stop
/// the game starting.
#[must_use]
pub fn build_pack_stack(
    config: &ClientConfig,
    settings: &GameSettings,
) -> Vec<Box<dyn ResourcePack>> {
    build_pack_stack_with_sources(config, settings).0
}

/// java: the list `refreshResources`'s `catch (RuntimeException)` reloads
/// with: the default packs only. The server's pack is left out of it as well (it stays active,
/// as `resourcePackInstance` does, so the next refresh tries it again).
fn default_pack_stack(config: &ClientConfig) -> Vec<Box<dyn ResourcePack>> {
    let server = active_server_resource_pack_path(config);
    let (packs, sources) = build_pack_stack_with_sources(config, &GameSettings::default());
    packs
        .into_iter()
        .zip(sources)
        .filter(|(_, source)| server.as_ref() != Some(source))
        .map(|(pack, _)| pack)
        .collect()
}

/// The identity headers vanilla sends with a server-pack HTTP request.
///
/// java: `Minecraft.getSessionInfo()` returns `X-Minecraft-Username`,
/// `X-Minecraft-UUID`, and `X-Minecraft-Version` in addition to the request URL.  The token is
/// intentionally not part of this record: resource-pack downloads do not send it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerResourcePackHeaders {
    /// The current account name, when one is available.
    pub username: Option<String>,
    /// The current dashless account UUID, when one is available.
    pub uuid: Option<String>,
    /// The version the session plays, named by `X-Minecraft-Version` (java18
    /// `Minecraft.getSessionInfo` sends "1.8.9", java17 `ResourcePackRepository.func_148528_a`
    /// "1.7.10").
    pub version: GameVersion,
}

/// Return the cache key used by vanilla's `downloadResourcePack`.
///
/// `String.matches("^[a-f0-9]{40}$")` is deliberately narrower than "a string that looks like a
/// digest": uppercase hex, Unicode digits, and a digest with an extra byte all go to the literal
/// `legacy` cache slot.  The returned value is owned so the caller can safely move it into a
/// network task.
#[must_use]
pub fn server_resource_pack_cache_key(hash: &str) -> String {
    if hash.encode_utf16().count() == 40
        && hash
            .as_bytes()
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
    {
        hash.to_owned()
    } else {
        "legacy".to_owned()
    }
}

/// `<game_dir>/server-resource-packs`, vanilla's dedicated server-pack cache directory.
#[must_use]
pub fn server_resource_pack_dir(config: &ClientConfig) -> PathBuf {
    config.game_dir.join(SERVER_RESOURCE_PACK_DIR)
}

/// The on-disk cache file for one S48 hash.  Vanilla deliberately has no `.zip` suffix.
#[must_use]
pub fn server_resource_pack_cache_path(config: &ClientConfig, hash: &str) -> PathBuf {
    server_resource_pack_dir(config).join(server_resource_pack_cache_key(hash))
}

/// The file in `server-resource-packs` a 1.7.10 client keeps the pack at `url` in, or `None`
/// when it fetches nothing from `url`: java17 `ResourcePackRepository.obtainResourcePack`
/// (`client/resources/ResourcePackRepository.java:159-174`) takes the URL's part after its last
/// `/`, cut at its first `?`; only a name ending in `.zip` is fetched, into the file named by it
/// without the characters `\W` matches (all but `[A-Za-z0-9_]`). Such a name always ends in
/// `zip`, so it is never a 1.8.9 cache key (a 40-character hash or `legacy`).
#[must_use]
pub fn server_resource_pack_file_name_v5(url: &str) -> Option<String> {
    let name = url.rsplit('/').next().unwrap_or(url);
    let name = name.split('?').next().unwrap_or(name);
    name.ends_with(".zip").then(|| {
        name.chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect()
    })
}

/// Whether `key` names a file [`server_resource_pack_file_name_v5`] makes.
fn is_server_resource_pack_file_name_v5(key: &str) -> bool {
    key.ends_with("zip") && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn server_resource_pack_active_marker(config: &ClientConfig) -> PathBuf {
    server_resource_pack_dir(config).join(SERVER_RESOURCE_PACK_ACTIVE_MARKER)
}

/// Resolve the child named by Java's `level://` resource-pack URL.
///
/// java: `NetHandlerPlayClient.handleResourcePack` strips the literal `level://` prefix and
/// constructs `new File(new File(mcDataDir, "saves"), child)`. The prefix is case-sensitive, and
/// the remainder is a file name/path rather than a URL path, so query characters and `#` are
/// intentionally preserved. Reject NUL and line breaks before the value can be written into the
/// active marker; they cannot name a useful pack on the supported filesystems and would make the
/// marker ambiguous.
#[must_use]
pub fn level_resource_pack_path(config: &ClientConfig, url: &str) -> Option<PathBuf> {
    let child = url.strip_prefix("level://")?;
    if child.is_empty() || child.chars().any(|ch| matches!(ch, '\0' | '\r' | '\n')) {
        return None;
    }
    // Only a plain relative path inside `saves`, which is what an
    // integrated server sends (`level://<world>/resources.zip`). Java's `new File(saves, child)`
    // follows `../`, and `Path::join` even replaces the base with an absolute child, so any
    // server could name any file on the PC and learn from the ACCEPTED / FAILED_DOWNLOAD answer
    // whether it exists (then have it opened as a pack). A rejected child answers exactly like a
    // missing file. A remote server never has a reason to send anything else.
    if !Path::new(child)
        .components()
        .all(|part| matches!(part, std::path::Component::Normal(_)))
    {
        return None;
    }
    Some(config.game_dir.join("saves").join(child))
}

fn write_server_resource_pack_active_marker(
    config: &ClientConfig,
    value: &str,
) -> Result<(), ClientError> {
    let marker = server_resource_pack_active_marker(config);
    std::fs::create_dir_all(
        marker
            .parent()
            .expect("server resource-pack marker has a parent"),
    )?;
    let temporary = marker.with_extension("tmp");
    std::fs::write(&temporary, value.as_bytes())?;
    // Windows does not replace an existing destination with rename, so remove the old marker
    // first. A stale/missing marker is harmless: `active_server_resource_pack_path` ignores it.
    let _ = std::fs::remove_file(&marker);
    std::fs::rename(&temporary, &marker)?;
    Ok(())
}

/// Mark a validated cache file as the pack that belongs above all user-selected packs.
///
/// The marker is intentionally separate from the cache file: cache files survive a restart, while
/// the active server instance must be cleared at disconnect and only becomes visible after an S48
/// download/cache hit has passed validation.
pub fn activate_server_resource_pack(
    config: &ClientConfig,
    hash: &str,
) -> Result<PathBuf, ClientError> {
    let key = server_resource_pack_cache_key(hash);
    let path = server_resource_pack_dir(config).join(&key);
    if !path.is_file() {
        return Err(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "server resource-pack cache file {} is missing",
                path.display()
            ),
        )));
    }
    write_server_resource_pack_active_marker(config, &key)?;
    Ok(path)
}

/// Make the file `name` a 1.7.10 session downloaded ([`download_server_resource_pack_v5`]) the
/// server pack, when it is a pack this client can draw (see
/// [`cached_server_resource_pack_is_usable`]); otherwise leave none active, which draws what
/// java17's `FileResourcePack` of a file that is not a pack draws: nothing.
pub fn activate_server_resource_pack_v5(
    config: &ClientConfig,
    name: &str,
) -> Result<PathBuf, ClientError> {
    let path = server_resource_pack_dir(config).join(name);
    if !is_server_resource_pack_file_name_v5(name) || !server_resource_pack_file_is_usable(&path) {
        return Err(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is not a readable server resource pack", path.display()),
        )));
    }
    write_server_resource_pack_active_marker(config, name)?;
    Ok(path)
}

/// Validate and activate a local `level://` resource pack.
///
/// java: `NetHandlerPlayClient.handleResourcePack` accepts an existing save-file, then
/// `ResourcePackRepository.setResourcePackInstance` makes that file the highest-precedence pack
/// without copying it into `server-resource-packs`. The active marker stores the original URL so
/// a reload can reopen the same save file, while startup/disconnect still clears the instance.
pub fn activate_level_resource_pack(
    config: &ClientConfig,
    url: &str,
) -> Result<PathBuf, ClientError> {
    let path = level_resource_pack_path(config, url).ok_or_else(|| {
        ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid level resource-pack URL",
        ))
    })?;
    if !path.is_file() {
        return Err(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("level resource-pack file {} is missing", path.display()),
        )));
    }
    // `setResourcePackInstance` itself is lazy in Java, but a malformed archive would otherwise
    // be reported as SUCCESSFULLY_LOADED here and silently disappear during the later stack
    // build. Opening once keeps the C19 terminal status honest while retaining Java's file
    // ownership (the save file is never copied or deleted).
    ZipResourcePack::open(&path).map_err(|error| {
        ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("level resource-pack is not a readable ZIP archive: {error}"),
        ))
    })?;
    write_server_resource_pack_active_marker(config, url)?;
    Ok(path)
}

/// Clear the currently-active server or local level pack. The cached bytes remain for a later
/// hash hit. Returns whether an active marker was removed so the caller can schedule Java's
/// deferred resource refresh when an existing instance is replaced or disconnected.
pub fn clear_active_server_resource_pack(config: &ClientConfig) -> bool {
    let marker = server_resource_pack_active_marker(config);
    match std::fs::remove_file(&marker) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            tracing::debug!(path = %marker.display(), %error, "could not clear active server resource pack");
            false
        }
    }
}

/// Resolve the active marker into a cache or local-level path for `build_pack_stack`.
pub(crate) fn active_server_resource_pack_path(config: &ClientConfig) -> Option<PathBuf> {
    let marker = server_resource_pack_active_marker(config);
    let key = std::fs::read_to_string(marker).ok()?;
    if let Some(child) = key.strip_prefix("level://") {
        let path = level_resource_pack_path(config, &format!("level://{child}"))?;
        return path.is_file().then_some(path);
    }
    let key = key.trim();
    // A 1.8.9 cache key, or the name of a 1.7.10 session's pack.
    let known =
        key == server_resource_pack_cache_key(key) || is_server_resource_pack_file_name_v5(key);
    if key.is_empty() || key.contains('/') || key.contains('\\') || !known {
        return None;
    }
    let path = server_resource_pack_dir(config).join(key);
    path.is_file().then_some(path)
}

/// Validate the cache entry for an S48 request.
///
/// java: `downloadResourcePack` looks at an existing file only when `hash.length() == 40`, and
/// uses it, as it is, only when its SHA-1 is the hash. Any other hash is a cache miss here: its
/// pack is requested every time, and the download keeps the `legacy` file only when its length is
/// the response's Content-Length ([`download_server_resource_pack`]). A SHA-1 mismatch (always
/// the case for a 40-character hash that is not lowercase hex) is deleted and treated as a cache
/// miss, as java does; so is a file over the 50 MiB download limit, which this client never writes
/// and does not read into memory. The caller can then perform the HTTP leg and report its
/// eventual terminal C19 result.
pub fn cached_server_resource_pack(
    config: &ClientConfig,
    hash: &str,
) -> Result<Option<PathBuf>, ClientError> {
    if hash.encode_utf16().count() != 40 {
        return Ok(None);
    }
    let path = server_resource_pack_cache_path(config, hash);
    if !path.is_file() {
        return Ok(None);
    }

    let remove_bad_cache = |reason: &str| {
        tracing::warn!(path = %path.display(), %reason, "discarding server resource-pack cache entry");
        let _ = std::fs::remove_file(&path);
    };
    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if metadata.len() > SERVER_RESOURCE_PACK_MAX_BYTES {
        remove_bad_cache("cache file exceeds the 50 MiB limit");
        return Ok(None);
    }

    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => {
            remove_bad_cache("cache file could not be read");
            tracing::debug!(%error, "server resource-pack cache read failed");
            return Ok(None);
        }
    };
    if sha1_hex(&bytes) != hash {
        remove_bad_cache("cache SHA-1 does not match the server hash");
        return Ok(None);
    }
    // java installs the file as it is, a pack or not (`setResourcePackInstance`); whether it can
    // be drawn is the installer's question ([`cached_server_resource_pack_is_usable`]).
    Ok(Some(path))
}

/// Keep the ten most recent server-pack cache files, matching `deleteOldServerResourcesPacks`.
pub fn prune_server_resource_pack_cache(config: &ClientConfig) {
    delete_old_server_resource_packs(config, SERVER_RESOURCE_PACK_CACHE_LIMIT, u64::MAX);
}

/// Delete all server-pack cache files but the `limit` most recent, and the oldest of those while
/// they are more than `max_bytes` together.
fn delete_old_server_resource_packs(config: &ClientConfig, limit: usize, max_bytes: u64) {
    let Ok(entries) = std::fs::read_dir(server_resource_pack_dir(config)) else {
        return;
    };
    let mut files = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let is_file = entry.file_type().ok()?.is_file();
            let name = path.file_name()?.to_string_lossy();
            (is_file
                && name != SERVER_RESOURCE_PACK_ACTIVE_MARKER
                && !name.ends_with(SERVER_RESOURCE_PACK_PART_SUFFIX))
            .then(|| {
                let metadata = entry.metadata().ok();
                let modified = metadata
                    .as_ref()
                    .and_then(|metadata| metadata.modified().ok())
                    .unwrap_or(std::time::UNIX_EPOCH);
                (
                    modified,
                    metadata.map_or(0, |metadata| metadata.len()),
                    path,
                )
            })
        })
        .collect::<Vec<_>>();
    files.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    let mut bytes = 0u64;
    let newest = files.iter().take(limit).take_while(|(_, len, _)| {
        bytes = bytes.saturating_add(*len);
        bytes <= max_bytes
    });
    let keep = newest.count();
    for (_, _, path) in files.into_iter().skip(keep) {
        tracing::info!(path = %path.display(), "deleting old server resource-pack cache entry");
        let _ = std::fs::remove_file(path);
    }
}

/// The cache file a server pack's download keeps the pack in. Either way a file already there
/// is kept, its body left unread, when its length is the response's Content-Length, whatever it
/// holds (java18 `HttpUtil.downloadResourcePack`, `:183-195`; java17 `:172-186`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PackFile<'a> {
    /// The S48 hash's file ([`server_resource_pack_cache_path`]), the folder pruned to its ten
    /// newest files first (java18 `ResourcePackRepository.java:217`). Only a hash that is not 40
    /// characters reaches the download with its file (`legacy`) still in place, since
    /// [`cached_server_resource_pack`] has used or deleted a 40-character hash's file.
    Hash(&'a str),
    /// A 1.7.10 session's file named after the URL ([`server_resource_pack_file_name_v5`]).
    /// java17 never prunes the folder; here it is kept to [`SERVER_RESOURCE_PACKS_V5_MAX_BYTES`].
    NamedV5(&'a str),
}

/// How a server pack's download ends, as java18's download future would: it decides the C19
/// answer and whether the pack's cache file is installed.
///
/// java18 answers an S48 with the future `ResourcePackRepository.downloadResourcePack` returns,
/// which for a download is `HttpUtil.downloadResourcePack`'s (`ResourcePackRepository.java:
/// 229-243`). Its task catches what the download throws and logs `getErrorStream()`
/// (`HttpUtil.java:259-282`), which is null unless the server answered 400 or more with a body;
/// logging null throws out of the task, and then the future fails.
#[derive(Debug)]
pub enum ServerPackDownload {
    /// The body was read to its end into the pack's cache file (a Content-Length body cut short
    /// by a normal close included: Java's stream just ends), or the file already had the
    /// response's length and was kept. The future succeeds.
    Downloaded,
    /// Java threw before reading any body, but the future still succeeds: a final status of 400
    /// or more whose body was logged, or a URL that does not open as http(s) (no connection,
    /// nothing to log). The cache file is as it was.
    NotDownloaded,
    /// The future fails: no response at all, a final status of 400 or more with
    /// `Content-Length: 0`, a Content-Length over the limit, or a body that broke off with an
    /// error (the client's own idle limit and redirect limit included). The error says why.
    Failed(ClientError),
}

/// Download a server resource pack into the vanilla-shaped cache, keeping a file already in its
/// cache slot when its length is the response's Content-Length, as java18 keeps it.
///
/// Redirects are followed as Java 8's `HttpURLConnection` follows them: 300-303 and 307 with a
/// `Location` in the same protocol, for at most twenty requests; absolute, network-path,
/// path-relative and query-only `Location` values are resolved against the current URL. Reqwest
/// supplies rustls TLS and SOCKS5H transport. The cache file ends as java18's would (a file of
/// another length deleted, then whatever body arrived written, even one that is not a pack); its
/// SHA-1 is not checked, as in java18. One deliberate difference: an idle limit
/// ([`SERVER_RESOURCE_PACK_IDLE_LIMIT`]), where Java waits forever on a stalled server.
pub async fn download_server_resource_pack(
    config: &ClientConfig,
    url: &str,
    hash: &str,
    headers: &ServerResourcePackHeaders,
) -> ServerPackDownload {
    download_server_resource_pack_with_proxy(config, url, hash, headers, None).await
}

/// [`download_server_resource_pack`] using an optional Java-compatible SOCKS5H proxy.
pub async fn download_server_resource_pack_with_proxy(
    config: &ClientConfig,
    url: &str,
    hash: &str,
    headers: &ServerResourcePackHeaders,
    proxy: Option<&mc_auth::SocksProxy>,
) -> ServerPackDownload {
    let file = PackFile::Hash(hash);
    let limit = SERVER_RESOURCE_PACK_IDLE_LIMIT;
    download_server_resource_pack_with_idle_limit(config, url, file, headers, proxy, limit).await
}

/// A 1.7.10 session's download of the pack at `url` into the file `name`
/// ([`server_resource_pack_file_name_v5`]), as java17 `HttpUtil.downloadResourcePack`
/// (`util/HttpUtil.java:124-276`) downloads it: the 1.8.9 request, redirects, limits and
/// outcomes of [`download_server_resource_pack_with_proxy`]. The folder is not kept to ten files
/// before the request, only to [`SERVER_RESOURCE_PACKS_V5_MAX_BYTES`].
pub async fn download_server_resource_pack_v5(
    config: &ClientConfig,
    url: &str,
    name: &str,
    headers: &ServerResourcePackHeaders,
    proxy: Option<&mc_auth::SocksProxy>,
) -> ServerPackDownload {
    let file = PackFile::NamedV5(name);
    let limit = SERVER_RESOURCE_PACK_IDLE_LIMIT;
    download_server_resource_pack_with_idle_limit(config, url, file, headers, proxy, limit).await
}

/// [`download_server_resource_pack_with_proxy`], giving up after `idle_limit` without progress.
async fn download_server_resource_pack_with_idle_limit(
    config: &ClientConfig,
    url: &str,
    file: PackFile<'_>,
    headers: &ServerResourcePackHeaders,
    proxy: Option<&mc_auth::SocksProxy>,
    idle_limit: Duration,
) -> ServerPackDownload {
    // java18: `deleteOldServerResourcesPacks` runs before the request, whatever the download then
    // does (`ResourcePackRepository.java:217`). java17 has no such step; here the oldest go once
    // the folder is too large.
    match file {
        PackFile::Hash(_) => prune_server_resource_pack_cache(config),
        PackFile::NamedV5(_) => {
            let room = SERVER_RESOURCE_PACKS_V5_MAX_BYTES - SERVER_RESOURCE_PACK_MAX_BYTES;
            delete_old_server_resource_packs(config, usize::MAX, room);
        }
    }
    // java: `new URL` throws, or the URL opens no `HttpURLConnection`: there is no connection, so
    // the error handler logs nothing and the future succeeds.
    let mut request = match parse_server_resource_pack_url(url) {
        Ok(request) => request,
        Err(error) => {
            tracing::warn!(%error, "server resource-pack URL does not open as http(s)");
            return ServerPackDownload::NotDownloaded;
        }
    };
    let client = match build_server_resource_pack_client(proxy, idle_limit) {
        Ok(client) => client,
        Err(error) => return ServerPackDownload::Failed(error),
    };
    let mut requests = 0usize;
    let response = loop {
        let response = match request_server_resource_pack(&client, &request, headers).await {
            Ok(response) => response,
            Err(error) => return ServerPackDownload::Failed(error),
        };
        requests += 1;
        // java: `HttpURLConnection.followRedirect` follows 300-303 and 307 that name a
        // `Location` (305 asks for a proxy instead); any other response is the response, whatever
        // its status, and so is a redirect to another protocol. Its body is never read.
        let location = match &response.location {
            Some(location) if matches!(response.status, 300..=303 | 307) => location,
            _ => break response,
        };
        let followed = location
            .to_str()
            .map_err(|_| {
                ClientError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "server resource-pack redirect has a non-UTF-8 Location header",
                ))
            })
            .and_then(|location| resolve_server_resource_pack_redirect(&request, location));
        match followed {
            Ok(Redirect::Follow(next)) => {
                // java: at most `http.maxRedirects` (20) requests; a redirect in the last one
                // throws before any body.
                if requests >= SERVER_RESOURCE_PACK_MAX_REQUESTS {
                    return ServerPackDownload::Failed(ClientError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!(
                            "server resource-pack URL still redirected after \
                             {SERVER_RESOURCE_PACK_MAX_REQUESTS} requests"
                        ),
                    )));
                }
                request = match parse_server_resource_pack_url(&next) {
                    Ok(next) => next,
                    Err(error) => return ServerPackDownload::Failed(error),
                };
            }
            Ok(Redirect::Stay) => break response,
            Err(error) => return ServerPackDownload::Failed(error),
        }
    };

    if response.status >= 400 {
        // java: `getInputStream` throws before the file is touched. The error handler logs the
        // error body, which `getErrorStream()` gives unless the response's Content-Length is 0;
        // logging null throws, and the future fails.
        if response.content_length == Some(0) {
            return ServerPackDownload::Failed(ClientError::Io(std::io::Error::other(format!(
                "server resource-pack URL returned HTTP {} with no body",
                response.status
            ))));
        }
        tracing::warn!(
            status = response.status,
            "server resource-pack URL returned an error"
        );
        return ServerPackDownload::NotDownloaded;
    }

    let cache_dir = server_resource_pack_dir(config);
    // The worker owns the only blocking filesystem calls in this path.  `mc-client` deliberately
    // keeps Tokio's `fs` feature off; the runtime has two network workers, and these short cache
    // operations happen only once per server-pack push.
    if let Err(error) = std::fs::create_dir_all(&cache_dir) {
        return ServerPackDownload::Failed(error.into());
    }
    let path = match file {
        PackFile::Hash(hash) => server_resource_pack_cache_path(config, hash),
        PackFile::NamedV5(name) => cache_dir.join(name),
    };
    // java: `getContentLength()` is an `int`, -1 above `Integer.MAX_VALUE` as without the header
    // (`HttpUtil.java:175-176`): such a length keeps no file and passes the size check before the
    // body, and only the running cap applies.
    let java_content_length = response
        .content_length
        .filter(|&length| length <= i32::MAX as u64);
    // java: a file of the response's length is kept and the body left unread; a file of another
    // length is deleted before the body is read (java18 `HttpUtil.java:183-199`, java17
    // `:172-190`).
    if let Ok(metadata) = std::fs::metadata(&path) {
        if java_content_length == Some(metadata.len()) {
            return ServerPackDownload::Downloaded;
        }
        let _ = std::fs::remove_file(&path);
    }
    // java: the file is created, then a Content-Length over the limit throws (`:205-215`).
    if java_content_length.is_some_and(|length| length > SERVER_RESOURCE_PACK_MAX_BYTES) {
        let _ = write_server_resource_pack_file(&path, &[]);
        return ServerPackDownload::Failed(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "server resource-pack response exceeds the {SERVER_RESOURCE_PACK_MAX_BYTES}-byte \
                 limit"
            ),
        )));
    }
    let fixed_length = response.content_length.is_some();
    let (body, end) = read_server_resource_pack_body(response.body).await;
    // java writes each buffer as it arrives, so whatever was read is the file, also on an error.
    if let Err(error) = write_server_resource_pack_file(&path, &body) {
        return ServerPackDownload::Failed(error);
    }
    match end {
        BodyEnd::Complete => ServerPackDownload::Downloaded,
        // java: a Content-Length stream ends early without an error; a chunked one throws
        // ("Premature EOF").
        BodyEnd::CutShort if fixed_length => ServerPackDownload::Downloaded,
        BodyEnd::CutShort => ServerPackDownload::Failed(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "server resource-pack body ended before its last chunk",
        ))),
        BodyEnd::Error(error) => ServerPackDownload::Failed(error),
    }
}

/// Replace the pack's cache file with `bytes`, through a temporary file so a crash leaves either
/// the old file or the new one.
fn write_server_resource_pack_file(path: &Path, bytes: &[u8]) -> Result<(), ClientError> {
    let temporary = path.with_extension(SERVER_RESOURCE_PACK_PART_SUFFIX.trim_start_matches('.'));
    let _ = std::fs::remove_file(&temporary);
    std::fs::write(&temporary, bytes)?;
    let _ = std::fs::remove_file(path);
    std::fs::rename(&temporary, path)?;
    Ok(())
}

/// Whether the cache slot for `hash` holds a pack this client can draw: a file within the size
/// cap that opens as a ZIP archive. java18 installs whatever file the slot holds, and one that is
/// not an archive draws nothing; this client installs only a readable one, to the same effect.
#[must_use]
pub fn cached_server_resource_pack_is_usable(config: &ClientConfig, hash: &str) -> bool {
    server_resource_pack_file_is_usable(&server_resource_pack_cache_path(config, hash))
}

/// Whether the file at `path` is within the size cap and opens as a ZIP archive.
fn server_resource_pack_file_is_usable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| {
        metadata.is_file() && metadata.len() <= SERVER_RESOURCE_PACK_MAX_BYTES
    }) && ZipResourcePack::open(path).is_ok()
}

fn build_server_resource_pack_client(
    proxy: Option<&mc_auth::SocksProxy>,
    idle_limit: Duration,
) -> Result<reqwest::Client, ClientError> {
    let mut builder = reqwest::Client::builder()
        .user_agent(SERVER_RESOURCE_PACK_USER_AGENT)
        .read_timeout(idle_limit)
        .redirect(reqwest::redirect::Policy::none());
    if let Some(proxy) = proxy {
        builder = builder
            .proxy(reqwest::Proxy::all(proxy.to_reqwest_url()).map_err(reqwest_client_error)?);
    }
    builder.build().map_err(reqwest_client_error)
}

fn reqwest_client_error(error: reqwest::Error) -> ClientError {
    ClientError::Io(std::io::Error::other(error.to_string()))
}

/// Issue one request through the already-configured rustls/SOCKS client and read its head; the
/// body is left to [`read_server_resource_pack_body`]. Redirects remain outside reqwest so each
/// hop passes through our Java-compatible URL parser and limit.
async fn request_server_resource_pack(
    client: &reqwest::Client,
    request: &ServerResourcePackUrl,
    headers: &ServerResourcePackHeaders,
) -> Result<HttpResponse, ClientError> {
    let mut call = client
        .get(render_server_resource_pack_url(request))
        .header(reqwest::header::HOST, &request.host_header)
        .header(reqwest::header::ACCEPT, SERVER_RESOURCE_PACK_ACCEPT)
        .header(reqwest::header::CONNECTION, "close")
        .header("X-Minecraft-Version", headers.version.name());
    if let Some(username) = &headers.username {
        call = call.header("X-Minecraft-Username", username);
    }
    if let Some(uuid) = &headers.uuid {
        call = call.header("X-Minecraft-UUID", uuid);
    }
    let response = call.send().await.map_err(reqwest_client_error)?;
    Ok(HttpResponse {
        status: response.status().as_u16(),
        location: response.headers().get(reqwest::header::LOCATION).cloned(),
        content_length: response.content_length(),
        body: response,
    })
}

/// How the reading of a response body ended.
enum BodyEnd {
    /// At its end.
    Complete,
    /// The connection closed before the end the response declared.
    CutShort,
    /// Anything else: a reset, the client's idle limit, a body over the limit.
    Error(ClientError),
}

/// Read a response's body: what arrived, and how it ended. Do not accumulate an untrusted body
/// without a hard cap: it is streamed in chunks so Content-Length lies cannot bypass the 50 MiB
/// cap, which java's loop checks the same way against its running total (`HttpUtil.java:228-236`).
async fn read_server_resource_pack_body(mut response: reqwest::Response) -> (Vec<u8>, BodyEnd) {
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if body.len() as u64 + chunk.len() as u64 > SERVER_RESOURCE_PACK_MAX_BYTES {
                    let error = ClientError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!(
                            "server resource-pack response exceeds the \
                             {SERVER_RESOURCE_PACK_MAX_BYTES}-byte limit"
                        ),
                    ));
                    return (body, BodyEnd::Error(error));
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => return (body, BodyEnd::Complete),
            Err(error) if is_cut_short(&error) => return (body, BodyEnd::CutShort),
            Err(error) => return (body, BodyEnd::Error(reqwest_client_error(error))),
        }
    }
}

/// Whether a body error is the connection closing before the body's declared end (an
/// `UnexpectedEof` anywhere in its causes), rather than a reset or a timeout.
fn is_cut_short(error: &reqwest::Error) -> bool {
    let mut cause = std::error::Error::source(error);
    while let Some(error) = cause {
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::UnexpectedEof)
        {
            return true;
        }
        cause = error.source();
    }
    false
}

#[derive(Debug)]
struct ServerResourcePackUrl {
    scheme: String,
    host_header: String,
    path: String,
}

fn parse_server_resource_pack_url(url: &str) -> Result<ServerResourcePackUrl, ClientError> {
    // java: `new URL` drops the characters at or below a space from both ends of the spec, so a
    // URL with whitespace around it opens (`server.properties` keeps a trailing space).
    let url = url.trim_matches(|ch: char| ch <= ' ');
    if url.is_empty() || url.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Err(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "server resource-pack URL contains whitespace or control characters",
        )));
    }
    let (scheme, rest) = url.split_once("://").ok_or_else(|| {
        ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "server resource-pack URL has no scheme",
        ))
    })?;
    let scheme = scheme.to_ascii_lowercase();
    let mut scheme_chars = scheme.chars();
    if !scheme_chars
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic())
        || !scheme_chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
    {
        return Err(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "server resource-pack URL has an invalid scheme",
        )));
    }
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            format!("server resource-pack URL scheme is unsupported: {scheme}"),
        )));
    }
    let path_start = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..path_start];
    let suffix = &rest[path_start..];
    let suffix = suffix.split_once('#').map_or(suffix, |(path, _)| path);
    // java: the user info before a single `@` is never sent: `HttpURLConnection` asks the host
    // after it and names only that host (and port) in `Host`. With a second `@`, or nothing after
    // the first, Java's URL has no host; such an authority stays refused.
    let authority = authority
        .split_once('@')
        .map_or(authority, |(_user_info, host)| host);
    if authority.is_empty() || authority.contains('@') {
        return Err(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "server resource-pack URL has an invalid authority",
        )));
    }

    let (host_header, host_for_connect, _port) = if authority.starts_with('[') {
        let close = authority.find(']').ok_or_else(|| {
            ClientError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "server resource-pack URL has an unterminated IPv6 host",
            ))
        })?;
        let host = &authority[1..close];
        if host.is_empty() || host.contains(['[', ']']) {
            return Err(ClientError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "server resource-pack URL has an invalid IPv6 host",
            )));
        }
        let authority_suffix = &authority[close + 1..];
        let port = if authority_suffix.is_empty() {
            if scheme == "https" {
                443
            } else {
                80
            }
        } else if let Some(port) = authority_suffix.strip_prefix(':') {
            port.parse::<u16>().map_err(|_| {
                ClientError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "server resource-pack URL has an invalid port",
                ))
            })?
        } else {
            return Err(ClientError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "server resource-pack URL has an invalid IPv6 authority",
            )));
        };
        (authority.to_owned(), host.to_owned(), port)
    } else {
        if authority.contains(['[', ']']) || authority.matches(':').count() > 1 {
            return Err(ClientError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "server resource-pack URL has an unbracketed IPv6 host",
            )));
        }
        let (host, port) = if let Some((host, port)) = authority.split_once(':') {
            if host.is_empty() {
                return Err(ClientError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "server resource-pack URL has an empty host",
                )));
            }
            let port = port.parse::<u16>().map_err(|_| {
                ClientError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "server resource-pack URL has an invalid port",
                ))
            })?;
            (host, port)
        } else {
            (authority, if scheme == "https" { 443 } else { 80 })
        };
        if host.is_empty() {
            return Err(ClientError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "server resource-pack URL has an empty host",
            )));
        }
        (authority.to_owned(), host.to_owned(), port)
    };
    if host_for_connect.contains(['/', '\\']) {
        return Err(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "server resource-pack URL has an invalid host",
        )));
    }
    let path = if suffix.is_empty() || suffix.starts_with('#') {
        "/".to_owned()
    } else if suffix.starts_with('?') {
        format!("/{suffix}")
    } else {
        suffix.to_owned()
    };
    Ok(ServerResourcePackUrl {
        scheme,
        host_header,
        path,
    })
}

fn render_server_resource_pack_url(request: &ServerResourcePackUrl) -> String {
    format!(
        "{}://{}{}",
        request.scheme, request.host_header, request.path
    )
}

/// Where a redirect's `Location` leads, as Java 8's `HttpURLConnection.followRedirect` decides.
#[derive(Debug, PartialEq, Eq)]
enum Redirect {
    /// Follow it to this URL.
    Follow(String),
    /// It names another protocol Java knows: not followed, the redirect is the response.
    Stay,
}

/// The URL protocols Java 8 opens by default; a `Location` in one of them that is not the current
/// one is not followed, and one in any other protocol fails (`new URL` throws).
const JAVA_URL_PROTOCOLS: [&str; 7] = ["http", "https", "ftp", "file", "jar", "mailto", "netdoc"];

/// Resolve one HTTP `Location` value against the URL that produced it.
///
/// Java delegates this to `URL`/`HttpURLConnection`, which accepts absolute URLs as well as
/// network-path, absolute-path, query-only, and ordinary path-relative references. This helper
/// keeps that useful subset deterministic without pulling a URL crate into `mc-client`; every
/// resulting absolute URL goes back through [`parse_server_resource_pack_url`] so redirects
/// cannot bypass the host, scheme, port, or control-character checks used for the first request.
fn resolve_server_resource_pack_redirect(
    base: &ServerResourcePackUrl,
    location: &str,
) -> Result<Redirect, ClientError> {
    if location.len() > SERVER_RESOURCE_PACK_MAX_REDIRECT_LOCATION_BYTES
        || location
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '\\')
    {
        return Err(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "server resource-pack redirect has an invalid Location header",
        )));
    }
    let location = location.split_once('#').map_or(location, |(path, _)| path);
    if location.is_empty() {
        return Ok(Redirect::Follow(render_server_resource_pack_url(base)));
    }

    // An explicit scheme makes the reference absolute. java: one in the current protocol is
    // followed, one in another protocol Java knows is not, and anything else (`javascript:`, a
    // malformed `http:/...`) throws.
    let first_path_delimiter = location.find(['/', '?']).unwrap_or(location.len());
    if let Some(colon) = location
        .find(':')
        .filter(|&colon| colon < first_path_delimiter)
    {
        let scheme = location[..colon].to_ascii_lowercase();
        if scheme == base.scheme && location[colon..].starts_with("://") {
            return canonical_server_resource_pack_url(location).map(Redirect::Follow);
        }
        if scheme != base.scheme && JAVA_URL_PROTOCOLS.contains(&scheme.as_str()) {
            return Ok(Redirect::Stay);
        }
        return Err(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "server resource-pack redirect uses an unsupported URL scheme",
        )));
    }

    let authority = format!("{}://{}", base.scheme, base.host_header);
    let base_path = base
        .path
        .split_once('?')
        .map_or(base.path.as_str(), |(path, _)| path);
    let candidate = if location.starts_with("//") {
        format!("{}:{}", base.scheme, location)
    } else if location.starts_with('/') {
        format!("{authority}{location}")
    } else if location.starts_with('?') {
        format!("{authority}{base_path}{location}")
    } else {
        let directory = base_path
            .rfind('/')
            .map_or("/", |slash| &base_path[..=slash]);
        format!("{authority}{directory}{location}")
    };
    canonical_server_resource_pack_url(&candidate).map(Redirect::Follow)
}

fn canonical_server_resource_pack_url(url: &str) -> Result<String, ClientError> {
    let request = parse_server_resource_pack_url(url)?;
    let path = normalize_server_resource_pack_path(&request.path);
    Ok(format!(
        "{}://{}{}",
        request.scheme, request.host_header, path
    ))
}

/// Normalize dot segments in a redirect path, while retaining the query string verbatim.
///
/// `HttpURLConnection` hands path resolution to Java's URL implementation. The resource-pack
/// request does not need full URI percent-decoding, and decoding here would make `%2F` change
/// authorities/paths, so segments are joined without interpreting escapes.
fn normalize_server_resource_pack_path(path_and_query: &str) -> String {
    let (raw_path, query) = path_and_query
        .split_once('?')
        .map_or((path_and_query, None), |(path, query)| (path, Some(query)));
    let raw_path = if raw_path.starts_with('/') {
        raw_path
    } else {
        "/"
    };
    let trailing_slash = raw_path.ends_with('/');
    let mut segments = Vec::new();
    for segment in raw_path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let mut normalized = String::from("/");
    normalized.push_str(&segments.join("/"));
    if trailing_slash && !normalized.ends_with('/') {
        normalized.push('/');
    }
    if let Some(query) = query {
        normalized.push('?');
        normalized.push_str(query);
    }
    normalized
}

struct HttpResponse {
    status: u16,
    /// The `Location` header as sent; it is decoded only for a redirect that is followed.
    location: Option<reqwest::header::HeaderValue>,
    /// The Content-Length header, when the response has one.
    content_length: Option<u64>,
    /// The response itself, its body not read yet.
    body: reqwest::Response,
}

#[cfg(test)]
fn decode_chunked_body(encoded: &[u8]) -> Result<Vec<u8>, ClientError> {
    let mut decoded = Vec::new();
    let mut cursor = 0usize;
    loop {
        let Some(line_end) = encoded[cursor..]
            .windows(2)
            .position(|window| window == b"\r\n")
        else {
            return Err(ClientError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "chunked server resource-pack response has no size line",
            )));
        };
        let line_end = cursor + line_end;
        let size_text = std::str::from_utf8(&encoded[cursor..line_end])
            .ok()
            .and_then(|line| line.split(';').next())
            .ok_or_else(|| {
                ClientError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "chunked server resource-pack size is not ASCII",
                ))
            })?;
        let size = usize::from_str_radix(size_text.trim(), 16).map_err(|_| {
            ClientError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "chunked server resource-pack size is invalid",
            ))
        })?;
        cursor = line_end + 2;
        if size == 0 {
            // RFC 7230 permits optional trailer fields between the zero-sized chunk and the
            // final empty line. Java's `HttpURLConnection` consumes them before exposing the
            // body; doing the same avoids treating a perfectly ordinary `ETag` trailer as a
            // corrupt resource pack.
            loop {
                let Some(trailer_end) = encoded[cursor..]
                    .windows(2)
                    .position(|window| window == b"\r\n")
                else {
                    return Err(ClientError::Io(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "chunked server resource-pack response has no terminator",
                    )));
                };
                if trailer_end == 0 {
                    return Ok(decoded);
                }
                cursor += trailer_end + 2;
            }
        }
        let end = cursor.checked_add(size).ok_or_else(|| {
            ClientError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "chunked server resource-pack size overflows",
            ))
        })?;
        let payload_end = end.checked_add(2).ok_or_else(|| {
            ClientError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "chunked server resource-pack body size overflows",
            ))
        })?;
        if payload_end > encoded.len() || &encoded[end..payload_end] != b"\r\n" {
            return Err(ClientError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "chunked server resource-pack body is truncated",
            )));
        }
        decoded.extend_from_slice(&encoded[cursor..end]);
        if decoded.len() as u64 > SERVER_RESOURCE_PACK_MAX_BYTES {
            return Err(ClientError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "chunked server resource-pack exceeds the 50 MiB limit",
            )));
        }
        cursor = payload_end;
    }
}

/// SHA-1 in the exact lowercase hexadecimal form Guava's `Hashing.sha1().toString()` uses.
pub(crate) fn sha1_hex(bytes: &[u8]) -> String {
    let mut message = bytes.to_vec();
    let bit_len = (message.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    let mut h = [
        0x6745_2301u32,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    for chunk in message.chunks_exact(64) {
        let mut words = [0u32; 80];
        for (index, word) in words[..16].iter_mut().enumerate() {
            let start = index * 4;
            *word = u32::from_be_bytes([
                chunk[start],
                chunk[start + 1],
                chunk[start + 2],
                chunk[start + 3],
            ]);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (index, &word) in words.iter().enumerate() {
            let (function, constant) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(function)
                .wrapping_add(e)
                .wrapping_add(constant)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}

/// [`build_pack_stack`], plus the on-disk path each pack that actually opened came from.
///
/// Added by S23 so the bake cache can be keyed on the packs that were **really stacked** rather
/// than on the ones that were asked for: a jar that failed to open is skipped above, and a cache
/// key that claimed it was present would be a key for a stack that never existed. The two vectors
/// are the same length and in the same order, which
/// `the_cache_key_names_exactly_the_packs_that_opened` asserts.
///
/// One deliberate substitution: the object store's source is its **index file**
/// (`assets/indexes/<id>.json`), not the `assets/` directory. The store is content-addressed —
/// every object file is named by its own SHA-1 — so an unchanged index means an unchanged set of
/// resolvable resources, while stamping the directory means stat'ing 14,108 files on this
/// checkout, which costs several times what the whole cache saves. The residual hole is an object
/// file deleted or truncated on disk with the index left alone; that makes a *fresh* bake worse
/// (a missing texture) and leaves the cached one correct, so it is not a hole in the harmful
/// direction.
#[must_use]
pub fn build_pack_stack_with_sources(
    config: &ClientConfig,
    settings: &GameSettings,
) -> (Vec<Box<dyn ResourcePack>>, Vec<PathBuf>) {
    let mut packs: Vec<Box<dyn ResourcePack>> = Vec::new();
    let mut sources: Vec<PathBuf> = Vec::new();

    if config.assets_dir.join("indexes").is_dir() {
        match ObjectStorePack::open(&config.assets_dir, &config.asset_index) {
            Ok(pack) => {
                packs.push(Box::new(pack));
                sources.push(
                    config
                        .assets_dir
                        .join("indexes")
                        .join(format!("{}.json", config.asset_index)),
                );
            }
            Err(error) => tracing::warn!(
                dir = %config.assets_dir.display(), %error, "asset index unavailable"
            ),
        }
    }
    if let Some(jar) = &config.version_jar {
        match ZipResourcePack::open(jar) {
            Ok(pack) => {
                packs.push(Box::new(pack));
                sources.push(jar.clone());
            }
            Err(error) => tracing::warn!(jar = %jar.display(), %error, "version jar unavailable"),
        }
    }

    for name in &settings.resource_packs {
        let Some(path) = user_resource_pack_path(config, name) else {
            tracing::warn!(
                "a saved resource pack name that is not a pack folder entry was skipped"
            );
            continue;
        };
        match open_selected_user_pack(
            &path,
            settings
                .incompatible_resource_packs
                .iter()
                .any(|saved| saved == name),
        ) {
            Ok(Some(pack)) => {
                packs.push(pack);
                sources.push(path);
            }
            Ok(None) => tracing::warn!(pack = %path.display(), "resource pack skipped"),
            Err(error) => tracing::warn!(pack = %path.display(), %error, "resource pack skipped"),
        }
    }

    // java: `refreshResources` appends `ResourcePackRepository.resourcePackInstance` after the
    // default packs and every user-selected repository entry.  The marker is written only after
    // a cache hit/download has passed hash + ZIP validation, so this final slot has the highest
    // precedence and never exposes a half-written `.part` file.
    if let Some(path) = active_server_resource_pack_path(config) {
        match ZipResourcePack::open(&path) {
            Ok(pack) => {
                packs.push(Box::new(pack));
                sources.push(path);
            }
            Err(error) => {
                tracing::warn!(pack = %path.display(), %error, "active server resource pack unavailable")
            }
        }
    }
    debug_assert_eq!(packs.len(), sources.len());
    (packs, sources)
}

/// Environment variable that turns the on-disk bake cache off entirely.
///
/// Set it to any **non-empty** value to force a full bake and skip writing one; an empty value
/// counts as unset, so `MC_RS_NO_BAKE_CACHE=` in a shell script does not silently disable the
/// cache. It exists so the two startup paths can be measured against each other on the real
/// binary — a cache whose saving is only ever *computed* is not measured — and so a user who
/// suspects the cache can rule it out in one step without deleting files.
pub const NO_BAKE_CACHE_ENV: &str = "MC_RS_NO_BAKE_CACHE";

/// Whether the bake cache is in use for this process.
#[must_use]
pub fn bake_cache_enabled() -> bool {
    std::env::var_os(NO_BAKE_CACHE_ENV).is_none_or(|v| v.is_empty())
}

/// The question this process's cached bake would be an answer to.
///
/// Returns `None` when the stack could not be stamped precisely enough to key a cache on — a pack
/// that cannot be stat'd, or a folder pack with more entries than the stamp budget. That is not
/// an error: it means "bake it, and do not write a cache", which is exactly what
/// [`mc_assets::cache::save`] enforces on its own side too.
#[must_use]
pub fn bake_cache_inputs(config: &ClientConfig, settings: &GameSettings) -> Option<BakeInputs> {
    bake_cache_inputs_for_atlas(config, settings, MAX_ATLAS_DIMENSION)
}

/// The cache question for a particular GPU texture limit.
///
/// The atlas dimensions change the bake's pixel layout, so this must be the same cap passed to
/// [`mc_assets::bake_all`]. GPU-less startup keeps [`MAX_ATLAS_DIMENSION`] as its documented
/// fallback; the deferred and live-reload paths use the actual granted device limit.
#[must_use]
pub fn bake_cache_inputs_for_atlas(
    config: &ClientConfig,
    settings: &GameSettings,
    atlas_max_dimension: u32,
) -> Option<BakeInputs> {
    let (_, sources) = build_pack_stack_with_sources(config, settings);
    bake_cache_inputs_for_sources(settings, &sources, atlas_max_dimension)
}

/// [`bake_cache_inputs_for_atlas`] for a stack already built from `sources` (stack order).
///
/// Each pack is stamped as [`BakeInputs::push_path`] stamps it, but a file this run already hashed
/// and that has not changed since is not read again ([`stamp_memo`]): a reload used to read every
/// byte of the version jar and of every selected pack (every file of a folder pack: 0.3 s warm,
/// seconds cold, for a 3,800-file pack) only to find them unchanged.
fn bake_cache_inputs_for_sources(
    settings: &GameSettings,
    sources: &[PathBuf],
    atlas_max_dimension: u32,
) -> Option<BakeInputs> {
    let mut inputs = BakeInputs::new(atlas_max_dimension);
    inputs.set_mipmap_levels(atlas_mipmap_levels(settings));
    for source in sources {
        inputs.push_path_remembered(source, stamp_memo());
    }
    inputs.is_stampable().then_some(inputs)
}

/// The block atlas's configured mip level count. java: `TextureMap.setMipmapLevels(
/// gameSettings.mipmapLevels)`; the options slider spans 0–4 and the atlas lowers it further to
/// what its smallest sprite supports. A hand-edited negative `options.txt` value bakes level 0.
/// §7.6 / ATLAS-4: this setting was previously read nowhere and the bake was hard-wired to 4.
#[must_use]
pub fn atlas_mipmap_levels(settings: &GameSettings) -> u32 {
    u32::try_from(settings.mipmap_levels).unwrap_or(0)
}

/// How many block states [`mc_assets::bake_all`] would consider, without running it.
///
/// A cache hit does not run the bake, so [`BakeReport::model_states_considered`] has to come from
/// somewhere. This is the definition `bake_all` itself uses — every legal state whose
/// `RenderType` is `Model` — and it cannot drift from the cached file, because
/// `mc_data::STATE_COUNT` is part of [`BakeInputs`]' key: a registry change invalidates every
/// cache before this number could disagree with one.
/// The cache slot an [`AssetLoader`] runs with: `None` when the cache is off or the stack cannot
/// be stamped.
fn bake_cache_slot(
    config: &ClientConfig,
    settings: &GameSettings,
    atlas_max_dimension: u32,
) -> Option<(PathBuf, BakeInputs)> {
    bake_cache_slot_with(config, || {
        bake_cache_inputs_for_atlas(config, settings, atlas_max_dimension)
    })
}

/// [`bake_cache_slot`] for a stack already built from `sources`, which it does not open again.
fn bake_cache_slot_for_sources(
    config: &ClientConfig,
    settings: &GameSettings,
    sources: &[PathBuf],
    atlas_max_dimension: u32,
) -> Option<(PathBuf, BakeInputs)> {
    bake_cache_slot_with(config, || {
        bake_cache_inputs_for_sources(settings, sources, atlas_max_dimension)
    })
}

fn bake_cache_slot_with(
    config: &ClientConfig,
    inputs: impl FnOnce() -> Option<BakeInputs>,
) -> Option<(PathBuf, BakeInputs)> {
    if !bake_cache_enabled() {
        tracing::info!("{NO_BAKE_CACHE_ENV} is set; baking block models every start");
        return None;
    }
    match inputs() {
        Some(inputs) => Some((config.bake_cache_path(), inputs)),
        None => {
            tracing::info!(
                "a resource pack could not be identified precisely enough to key a bake cache on"
            );
            None
        }
    }
}

#[must_use]
fn model_states_considered() -> usize {
    mc_data::legal_states()
        .filter(|s| s.props().render_type == mc_data::RenderType::Model)
        .count()
}

/// Read the built-in row's metadata and icon.
///
/// Java's `DefaultResourcePack` obtains `pack.mcmeta` from the launcher object index but obtains
/// `/pack.png` from the client jar. This port splits those sources into `ObjectStorePack` and
/// `ZipResourcePack`, so the selection screen needs this small join operation to reconstruct the
/// one logical default pack. Missing metadata and image use the exact fallbacks from
/// `ResourcePackListEntryDefault` and `TextureUtil.missingTexture`.
#[must_use]
pub fn load_default_resource_pack_ui(config: &ClientConfig) -> ResourcePackUiData {
    let description = ObjectStorePack::open(&config.assets_dir, &config.asset_index)
        .ok()
        .and_then(|pack| pack.metadata().cloned())
        .map(|metadata| metadata.description)
        .unwrap_or_else(|| "\u{a7}cMissing pack.mcmeta :(".to_owned());

    let icon = config
        .version_jar
        .as_deref()
        .and_then(|jar| read_zip_pack_icon(jar).ok())
        .and_then(|bytes| decode_pack_icon(&bytes).ok())
        .unwrap_or_else(missing_pack_icon);

    ResourcePackUiData {
        description,
        pack_format: Some(i64::from(mc_assets::PACK_FORMAT_1_8_9)),
        icon: Some(icon),
    }
}

/// Read one installed user pack's row metadata and root `pack.png`.
///
/// A missing, malformed, oversized, or undecodable icon is deliberately represented by `None`:
/// `ResourcePackRepository.Entry.updateResourcePack` catches that image failure and substitutes
/// `DefaultResourcePack.getPackImage`. [`mc_ui::screens::options::packs::ResourcePacksScreen`]
/// performs the same substitution from its `default_icon`.
///
/// # Errors
///
/// The pack path itself could not be opened as a folder or zip resource pack. Icon failures are
/// not returned because vanilla keeps the row and falls back to the default image.
pub fn load_user_resource_pack_ui(path: &Path) -> Result<ResourcePackUiData, ClientError> {
    let row = read_user_resource_pack_row(path)?;
    let icon = match row.icon.and_then(|bytes| decode_pack_icon(&bytes)) {
        Ok(icon) => Some(icon),
        Err(error) => {
            tracing::debug!(pack = %path.display(), %error, "resource-pack icon unavailable; using default");
            None
        }
    };
    Ok(ResourcePackUiData {
        description: row.description,
        pack_format: row.pack_format,
        icon,
    })
}

/// One installed pack's row before its icon is decoded: [`load_user_resource_pack_ui`] in two
/// halves, so the Resource Packs screen can list the rows first and decode icons after.
#[derive(Debug)]
pub(crate) struct UserPackRow {
    /// Flattened `pack.mcmeta` description, or vanilla's red text for metadata with no `pack`.
    pub(crate) description: String,
    /// Declared pack format, or `None` when the metadata had no `pack` section.
    pub(crate) pack_format: Option<i64>,
    /// The root `pack.png`'s bytes, not decoded yet, or why there are none.
    pub(crate) icon: Result<Vec<u8>, ClientError>,
}

/// Read one installed pack's row and the bytes of its icon, opening the pack once.
///
/// The same reads, limits and outcomes as opening the pack ([`open_user_pack`]), reading its
/// metadata ([`read_user_pack_metadata`]) and then its icon, one after the other, which opened a
/// zip pack (and parsed its whole directory) three times. The one zip open uses the icon's entry
/// limit, which only lowers the cap for `pack.png`: the entry-count limit, the name checks and
/// the `pack.mcmeta` cap are the default open's.
///
/// # Errors
///
/// What [`load_user_resource_pack_ui`] returns for a pack vanilla's repository omits: the path
/// is not a pack, cannot be opened, or its metadata is missing or malformed.
pub(crate) fn read_user_resource_pack_row(path: &Path) -> Result<UserPackRow, ClientError> {
    let (metadata_bytes, icon) = if path.is_dir() && path.join("pack.mcmeta").is_file() {
        FolderResourcePack::open(path).map_err(assets_err)?;
        let metadata = read_capped_file(&path.join("pack.mcmeta"), mc_assets::MAX_MCMETA_BYTES)?;
        let icon = read_capped_file(&path.join("pack.png"), MAX_PACK_ICON_FILE_BYTES);
        (metadata, icon)
    } else if is_user_resource_pack_candidate(path) {
        let limits = ZipLimits {
            max_entry_size: MAX_PACK_ICON_FILE_BYTES,
            ..ZipLimits::default()
        };
        let pack = ZipResourcePack::open_with_limits(path, limits).map_err(assets_err)?;
        let metadata = pack.read_raw("pack.mcmeta").map_err(assets_err)?;
        (metadata, pack.read_raw("pack.png").map_err(assets_err))
    } else {
        return Err(not_a_user_resource_pack(path));
    };
    let metadata = parse_user_pack_metadata(&metadata_bytes)?;
    let description = metadata
        .as_ref()
        .map(|metadata| metadata.description.clone())
        .unwrap_or_else(|| "\u{a7}cInvalid pack.mcmeta (or missing 'pack' section)".to_owned());
    Ok(UserPackRow {
        description,
        pack_format: metadata.map(|metadata| metadata.pack_format),
        icon,
    })
}

/// Remove selected packs that vanilla's repository refuses because their declared format is not 1.
///
/// A pack whose metadata cannot be read is deliberately **not** removed: Java drops it from
/// `repositoryEntriesAll`, so the constructor never finds a matching entry to remove from
/// `GameSettings.resourcePacks`.
///
/// Call this immediately after loading settings and before building a resource stack.  It is
/// separate from [`build_pack_stack`] because startup callers that only borrow settings cannot
/// faithfully persist Java's `Iterator.remove()` side effect.
pub fn evict_unconfirmed_incompatible_user_packs(
    config: &ClientConfig,
    settings: &mut GameSettings,
) {
    let confirmed = settings.incompatible_resource_packs.clone();
    settings.resource_packs.retain(|name| {
        // Not an entry name: vanilla finds no entry for it, so it keeps it (see below).
        let Some(path) = user_resource_pack_path(config, name) else {
            return true;
        };
        match read_user_pack_metadata(&path) {
            Ok(Some(metadata)) => {
                metadata.is_supported() || confirmed.iter().any(|saved| saved == name)
            }
            // Java's constructor only removes a name after finding a usable repository entry.
            // Missing, malformed, and no-`pack` metadata never produce one, so retain their
            // options.txt value even though the stack below refuses to load it.
            Ok(None) | Err(_) => true,
        }
    });
}

/// Open a selected pack only when it can be an entry in vanilla's repository and either uses
/// format 1 or was explicitly confirmed through `incompatibleResourcePacks`.
fn open_selected_user_pack(
    path: &Path,
    incompatible_was_confirmed: bool,
) -> Result<Option<Box<dyn ResourcePack>>, ClientError> {
    let Some(metadata) = read_user_pack_metadata(path)? else {
        return Ok(None);
    };
    if !metadata.is_supported() && !incompatible_was_confirmed {
        return Ok(None);
    }
    open_user_pack(path).map(Some)
}

/// Metadata as `ResourcePackRepository.Entry.updateResourcePack` sees it.
///
/// A syntactically valid root with no `pack` member returns `Ok(None)`: Java's
/// `IMetadataSerializer.parseMetadataSection` does the same and the UI displays its red
/// "Invalid pack.mcmeta" description.  Missing input, invalid JSON, a non-object root, a
/// non-object `pack`, or a malformed `pack` section instead makes `updateResourcePack` throw;
/// `updateRepositoryEntriesAll` then omits the entry entirely.
fn read_user_pack_metadata(path: &Path) -> Result<Option<mc_assets::PackMetadata>, ClientError> {
    if !is_user_resource_pack_candidate(path) {
        return Err(not_a_user_resource_pack(path));
    }
    let bytes = if path.is_dir() {
        // The zip branch's cap (1 MiB): the pack list and the start-up
        // eviction read every folder pack's metadata, and a hostile one used to be read whole.
        read_capped_file(&path.join("pack.mcmeta"), mc_assets::MAX_MCMETA_BYTES)?
    } else {
        let pack = ZipResourcePack::open(path).map_err(assets_err)?;
        pack.read_raw("pack.mcmeta").map_err(assets_err)?
    };
    parse_user_pack_metadata(&bytes)
}

/// [`read_user_pack_metadata`]'s verdict on `pack.mcmeta` bytes already read, which are read as
/// vanilla's lenient Gson reads them (a byte order mark, comments; see `mc_assets::pack_json`).
fn parse_user_pack_metadata(bytes: &[u8]) -> Result<Option<mc_assets::PackMetadata>, ClientError> {
    let root: serde_json::Value = mc_assets::pack_json::parse(bytes).map_err(|error| {
        ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid pack.mcmeta: {error}"),
        ))
    })?;
    let object = root.as_object().ok_or_else(|| {
        ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid pack.mcmeta: expected a JSON object",
        ))
    })?;
    if !object.contains_key("pack") {
        return Ok(None);
    }
    mc_assets::PackMetadata::parse(bytes)
        .map(Some)
        .map_err(assets_err)
}

fn read_zip_pack_icon(path: &Path) -> Result<Vec<u8>, ClientError> {
    let limits = ZipLimits {
        max_entry_size: MAX_PACK_ICON_FILE_BYTES,
        ..ZipLimits::default()
    };
    let pack = ZipResourcePack::open_with_limits(path, limits).map_err(assets_err)?;
    pack.read_raw("pack.png").map_err(assets_err)
}

fn read_capped_file(path: &Path, limit: u64) -> Result<Vec<u8>, ClientError> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "{} exceeds the {limit}-byte pack-icon limit",
                path.display()
            ),
        )));
    }
    Ok(bytes)
}

pub(crate) fn decode_pack_icon(bytes: &[u8]) -> Result<PackIconImage, ClientError> {
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_PACK_ICON_DIMENSION);
    limits.max_image_height = Some(MAX_PACK_ICON_DIMENSION);
    limits.max_alloc = Some(MAX_PACK_ICON_ALLOC_BYTES);
    reader.limits(limits);
    let image = reader.decode().map_err(|error| {
        ClientError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid pack.png: {error}"),
        ))
    })?;
    let rgba = image.into_rgba8();
    Ok(PackIconImage {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

pub(crate) fn missing_pack_icon() -> PackIconImage {
    const SIZE: u32 = 16;
    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            if (x < SIZE / 2) == (y < SIZE / 2) {
                // Java literal -524040 = ARGB FFF800F8.
                rgba.extend_from_slice(&[0xF8, 0x00, 0xF8, 0xFF]);
            } else {
                rgba.extend_from_slice(&[0x00, 0x00, 0x00, 0xFF]);
            }
        }
    }
    PackIconImage {
        rgba,
        width: SIZE,
        height: SIZE,
    }
}

/// Open a user resource pack, which vanilla allows to be either a `.zip` or a directory.
///
/// java: `ResourcePackRepository.updateRepositoryEntriesAll` filters on
/// `RESOURCE_PACK_FILTER`, which accepts a directory containing `pack.mcmeta` or a `.zip` file.
///
/// # Errors
///
/// The pack is unreadable, or does not pass vanilla's repository file filter.
pub fn open_user_pack(path: &Path) -> Result<Box<dyn ResourcePack>, ClientError> {
    if path.is_dir() && path.join("pack.mcmeta").is_file() {
        Ok(Box::new(
            FolderResourcePack::open(path).map_err(assets_err)?,
        ))
    } else if is_user_resource_pack_candidate(path) {
        Ok(Box::new(ZipResourcePack::open(path).map_err(assets_err)?))
    } else {
        Err(not_a_user_resource_pack(path))
    }
}

/// `ResourcePackRepository.resourcePackFilter` verbatim: a lower-case `.zip` file, or a
/// directory whose root `pack.mcmeta` is itself a file.  The driver uses this same boundary for
/// directory enumeration, so it cannot grow a second approximation of vanilla's filter.
#[must_use]
pub fn is_user_resource_pack_candidate(path: &Path) -> bool {
    (path.is_file()
        && path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().ends_with(".zip")))
        || (path.is_dir() && path.join("pack.mcmeta").is_file())
}

fn not_a_user_resource_pack(path: &Path) -> ClientError {
    ClientError::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!(
            "resource pack {} is not a vanilla resource-pack candidate",
            path.display()
        ),
    ))
}

/// `mc_assets::AssetError` has no `From` into [`ClientError`] — S14 froze that enum and this
/// section does not own it — so asset failures are carried as I/O errors with the original
/// message preserved.
fn assets_err(error: mc_assets::AssetError) -> ClientError {
    ClientError::Io(std::io::Error::other(error.to_string()))
}

impl GameAssets {
    /// Load everything, reporting progress as it goes.
    ///
    /// `progress` is called with `(message, percent)` before each stage and once at the end.
    /// It is the seam the loading screen plugs into and the reason this function needs no
    /// window: a test passes a closure that records, the game passes one that draws.
    ///
    /// java: `startGame`'s `refreshResources()` + the `TextureMap`/`ModelManager` block, whose
    /// progress vanilla reports through `IProgressUpdate`.
    ///
    /// # Errors
    ///
    /// The vanilla assets are missing or unreadable, or model baking fails outright. A *partial*
    /// bake failure is not an error: `BakeReport::failures` records it and the placeholder model
    /// is used, exactly as vanilla substitutes `MissingModel`.
    pub fn load(
        config: &ClientConfig,
        settings: &GameSettings,
        progress: &mut dyn FnMut(&str, i32),
    ) -> Result<GameAssets, ClientError> {
        mc_core::profile_scope!("assets.load");
        let (mut assets, mut loader) = GameAssets::boot(config, settings, progress)?;
        // Whoever loads synchronously reads the cache file next: it is written before returning.
        loader.save_in_background = false;
        while !loader.is_done() {
            progress(loader.message(), loader.percent());
            // This synchronous/test path has no GPU yet, so retain the conservative documented
            // fallback. The windowed path replaces it with `Gpu::atlas_max_dimension` before
            // `AssetLoader` reaches `STAGE_MODELS`.
            loader.step(&mut assets, MAX_ATLAS_DIMENSION, config, settings)?;
        }
        progress("Done", 100);
        Ok(assets)
    }

    /// The cheap part of the load: the pack stack, the language table and the font.
    ///
    /// This is everything the loading screen itself needs — a `FontRenderer` and a
    /// `ResourceManager` to pull `gui/options_background.png` from — and it is deliberately the
    /// part that costs milliseconds. The expensive stages come back as an [`AssetLoader`] the
    /// caller steps through while presenting frames.
    ///
    /// java: `Minecraft.startGame` creates the display (`:488`) *before* `refreshResources`
    /// (`:497`), so vanilla's window is open — blank — for the whole resource load too. Showing
    /// the progress bar during it rather than a blank window is this port's deliberate
    /// improvement, on the same footing as the weighted stages.
    ///
    /// The returned [`GameAssets`] has `ready == false`, `models_installed == false` and a 1×1
    /// placeholder [`GameAssets::atlas`]; nothing may build a terrain phase from it yet.
    ///
    /// # Errors
    ///
    /// No resource pack is readable at all, or the font data is missing or malformed.
    pub fn boot(
        config: &ClientConfig,
        settings: &GameSettings,
        progress: &mut dyn FnMut(&str, i32),
    ) -> Result<(GameAssets, AssetLoader), ClientError> {
        mc_core::profile_scope!("assets.boot");
        let mut stages = stages();

        // ---- packs ----
        progress(stages.current().unwrap_or("Reloading resource packs"), 0);
        let mut resources = ResourceManager::new();
        let packs = build_pack_stack(config, settings);
        if packs.is_empty() {
            return Err(ClientError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "no resource packs: neither {} nor a version jar is readable",
                    config.assets_dir.display()
                ),
            )));
        }
        for pack in packs {
            resources.push_pack(pack);
        }
        stages.finish_stage();

        // ---- language ----
        if let Some(name) = stages.current() {
            progress(name, stages.percent());
        }
        let language = load_language(&resources, settings);
        stages.finish_stage();

        // ---- font ----
        if let Some(name) = stages.current() {
            progress(name, stages.percent());
        }
        let font = load_font(&resources)?;
        stages.finish_stage();

        let assets = GameAssets {
            resources,
            language,
            font,
            atlas: placeholder_atlas(),
            bake: BakeReport {
                failures: Vec::new(),
                model_failures: Vec::new(),
                model_states_considered: 0,
            },
            sounds: mc_audio::SoundRegistry::empty(),
            models_installed: false,
            ready: false,
            connected_textures: false,
            custom_items: false,
        };
        Ok((
            assets,
            AssetLoader {
                stages,
                atlas_max_dimension: MAX_ATLAS_DIMENSION,
                cache: bake_cache_slot(config, settings, MAX_ATLAS_DIMENSION),
                save_in_background: true,
                reuse_published: false,
                held: None,
            },
        ))
    }

    /// [`GameAssets::boot`], and with the default packs when the selected ones break it: the
    /// selection is then cleared in `settings` and `true` returned, for the caller to save.
    ///
    /// java: `startGame` loads through `refreshResources`, whose recovery path this is.
    ///
    /// # Errors
    ///
    /// As [`GameAssets::boot`], for the default packs.
    pub fn boot_reverting(
        config: &ClientConfig,
        settings: &mut GameSettings,
        progress: &mut dyn FnMut(&str, i32),
    ) -> Result<(GameAssets, AssetLoader, bool), ClientError> {
        match Self::boot(config, settings, progress) {
            Err(error) if !settings.resource_packs.is_empty() => {
                tracing::warn!(%error, "resource pack broke the start; reverting to defaults");
                clear_selection(settings);
                Self::boot(config, settings, progress)
                    .map(|(assets, loader)| (assets, loader, true))
            }
            booted => booted.map(|(assets, loader)| (assets, loader, false)),
        }
    }

    /// java: `refreshResources`' `catch (RuntimeException)` arm: the selected packs are cleared
    /// (in `settings`; the caller saves them) and the default packs loaded. Returns the loader
    /// of the stages that are left.
    ///
    /// # Errors
    ///
    /// The default packs' fonts do not load.
    pub(crate) fn revert_to_default_packs(
        &mut self,
        config: &ClientConfig,
        settings: &mut GameSettings,
        atlas_max_dimension: u32,
    ) -> Result<AssetLoader, ClientError> {
        clear_selection(settings);
        self.resources.reload(default_pack_stack(config));
        self.language = load_language(&self.resources, settings);
        self.font = load_font(&self.resources)?;
        // A reverted stack is the default packs alone, but the slot
        // stamps the server's pack, which stays active (see `default_pack_stack`): the
        // reverted bake would be saved under that stack's key and answered with the model
        // set published for it, while the atlas uploaded is this bake's. Not cached then;
        // without a server pack the slot describes the defaults exactly.
        let cache = if active_server_resource_pack_path(config).is_some() {
            None
        } else {
            bake_cache_slot(config, settings, atlas_max_dimension)
        };
        Ok(AssetLoader::after_fonts(cache, atlas_max_dimension))
    }

    /// Swap the resource-pack stack and re-derive **everything**, without a restart.
    ///
    /// java: `Minecraft.refreshResources` (`:788`), including its recovery path — a stack that
    /// fails to produce a usable language or font is abandoned, the reference pack selection is
    /// cleared, and the defaults are reloaded.
    ///
    /// Re-derived here: the language table, the font data, the baked block models, the item
    /// models, the stitched block atlas, the biome colormaps and the sound registry. The *render
    /// phases* are not — they are the caller's, and they must be rebuilt because a re-stitched
    /// atlas is baked into `TerrainPhase`'s bind group. See
    /// [`crate::app::driver::Client::reload_resource_packs`].
    ///
    /// # Errors
    ///
    /// The *default* stack is unreadable, which means the game cannot continue at all. A failure
    /// caused by a user pack is recovered from instead, and reported through the returned
    /// [`ReloadOutcome`].
    pub fn reload_packs(
        &mut self,
        config: &ClientConfig,
        settings: &mut GameSettings,
        progress: &mut dyn FnMut(&str, i32),
    ) -> Result<ReloadOutcome, ClientError> {
        self.reload_packs_with_atlas_dimension(config, settings, MAX_ATLAS_DIMENSION, progress)
    }

    /// Reload packs using the texture limit granted to the live GPU.
    ///
    /// [`GameAssets::reload_packs`] remains the GPU-less fallback for tests and early startup;
    /// the windowed driver uses this entry point once it has a [`mc_render::Gpu`].
    pub fn reload_packs_with_atlas_dimension(
        &mut self,
        config: &ClientConfig,
        settings: &mut GameSettings,
        atlas_max_dimension: u32,
        progress: &mut dyn FnMut(&str, i32),
    ) -> Result<ReloadOutcome, ClientError> {
        mc_core::profile_scope!("assets.reload_packs");
        mc_core::frame_parts::expect_a_long_frame();
        self.reload_stack(
            config,
            settings,
            atlas_max_dimension,
            None,
            &|| true,
            progress,
        )
        .map(|(outcome, _)| outcome)
    }

    /// The stages of a reload. With `held` the new models and colormaps come back unpublished,
    /// and `go_on` can end it between two stages ([`ClientError::ReloadStopped`]).
    fn reload_stack(
        &mut self,
        config: &ClientConfig,
        settings: &mut GameSettings,
        atlas_max_dimension: u32,
        held: Option<HeldBack>,
        go_on: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(&str, i32),
    ) -> Result<(ReloadOutcome, Option<HeldBack>), ClientError> {
        let generation = self.resources.generation();
        let mut reverted = false;
        // What each stage cost, for the one log line a reload writes (a pack switch freezes the
        // game while this runs, so where the time goes is worth a line every time).
        let started = std::time::Instant::now();
        let mut stage_ms: Vec<(&'static str, f64)> = Vec::new();
        let mut lap = std::time::Instant::now();
        let mut record = |stage: &'static str, lap: &mut std::time::Instant| {
            stage_ms.push((stage, lap.elapsed().as_secs_f64() * 1000.0));
            *lap = std::time::Instant::now();
        };

        progress(STAGE_PACKS, 0);
        let (packs, sources) = build_pack_stack_with_sources(config, settings);
        self.resources.reload(packs);
        record(STAGE_PACKS, &mut lap);

        progress(STAGE_LANGUAGE, 2);
        let language = load_language(&self.resources, settings);
        record(STAGE_LANGUAGE, &mut lap);

        // The remaining stages are exactly the ones a cold load runs, driven by the same code so
        // a reload and a restart cannot diverge. `ready`/`models_installed` end up true either
        // way, because after this the globals really do describe the new stack.
        progress(STAGE_FONTS, 4);
        let mut loader = match load_font(&self.resources) {
            Ok(font) => {
                self.language = language;
                self.font = font;
                record(STAGE_FONTS, &mut lap);
                // Recomputed against the *new* selection, which is the whole point: a reload
                // that added a pack must not be answered from the cache the old stack wrote. The
                // stack loaded above is keyed without opening every pack a second time.
                let cache =
                    bake_cache_slot_for_sources(config, settings, &sources, atlas_max_dimension);
                AssetLoader::after_fonts(cache, atlas_max_dimension)
            }
            Err(error) => {
                // java: the `catch (RuntimeException)` arm — drop every user pack and retry.
                tracing::warn!(%error, "resource pack broke the font; reverting to defaults");
                reverted = true;
                let loader = self.revert_to_default_packs(config, settings, atlas_max_dimension)?;
                record(STAGE_FONTS, &mut lap);
                loader
            }
        };

        record("Identifying the packs for the bake cache", &mut lap);
        loader.held = held;
        while !loader.is_done() {
            if !go_on() {
                return Err(ClientError::ReloadStopped);
            }
            progress(loader.message(), loader.percent());
            let stage = loader.message();
            let stepped = loader.step(self, atlas_max_dimension, config, settings);
            record(stage, &mut lap);
            if let Err(error) = stepped {
                // Only the server's pack is left out, for the rest of the visit. Beside the
                // game that is the caller's to do: another pack may be the active one by now.
                if matches!(error, ClientError::ServerPackMemory) {
                    if held.is_some() {
                        return Err(error);
                    }
                    if clear_active_server_resource_pack(config) {
                        return self.reload_stack(
                            config,
                            settings,
                            atlas_max_dimension,
                            held,
                            go_on,
                            progress,
                        );
                    }
                }
                // java: the same `catch (RuntimeException)` covers the
                // stitch (`StitcherException`): a pack with a texture larger than the device's
                // atlas is dropped with every other user pack, instead of leaving the stack half
                // loaded and the selection saved, to fail again at every start.
                if reverted {
                    return Err(error);
                }
                tracing::warn!(%error, "resource pack broke the block atlas; reverting to defaults");
                reverted = true;
                loader = self.revert_to_default_packs(config, settings, atlas_max_dimension)?;
                loader.held = held;
            }
        }
        progress("Done", 100);
        tracing::info!(
            ms = started.elapsed().as_secs_f64() * 1000.0,
            stages = ?stage_ms,
            "resource pack stack reloaded"
        );

        debug_assert_ne!(self.resources.generation(), generation);
        let outcome = ReloadOutcome {
            reverted,
            generation: self.resources.generation(),
            packs: self.resources.pack_names().len(),
            model_generation: mc_assets::model::installed_generation(),
        };
        Ok((outcome, loader.held))
    }

    /// What a render stack is built from.
    pub(crate) fn stack_source(&self) -> StackSource<'_> {
        StackSource {
            atlas: &self.atlas,
            resources: &self.resources,
            font: &self.font,
            language: &self.language,
        }
    }

    /// What a reload beside the game starts from, for [`PackOrder::prepare`].
    pub(crate) fn order_packs(
        &self,
        config: &ClientConfig,
        settings: &GameSettings,
        atlas_max_dimension: u32,
    ) -> PackOrder {
        PackOrder {
            config: config.clone(),
            settings: settings.clone(),
            atlas_max_dimension,
            language: self.language.clone(),
            font: self.font.clone(),
            connected_textures: self.connected_textures,
            custom_items: self.custom_items,
        }
    }

    /// Put a stack prepared beside the game in place of the current one: everything
    /// [`GameAssets::reload_packs`] changes, at once.
    pub(crate) fn adopt(
        &mut self,
        prepared: PreparedPacks,
        settings: &GameSettings,
    ) -> ReloadOutcome {
        #[cfg(test)]
        let _generation_guard = installed_generation_lock()
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.resources.adopt(prepared.resources.into_packs());
        // The player may have chosen another language since the stack was read.
        self.language = if settings.language == prepared.language_asked {
            prepared.language
        } else {
            load_language(&self.resources, settings)
        };
        self.font = prepared.font;
        self.atlas = prepared.atlas;
        self.bake = prepared.bake;
        self.sounds = prepared.sounds;
        if let Some(bake) = prepared.held.bake {
            bake.publish();
        }
        if let Some(maps) = prepared.held.colormaps {
            mc_render::terrain::tint::show_colormaps(maps);
        }
        self.models_installed = true;
        self.ready = true;
        ReloadOutcome {
            reverted: prepared.reverted,
            generation: self.resources.generation(),
            packs: self.resources.pack_count(),
            model_generation: mc_assets::model::installed_generation(),
        }
    }
}

/// A reload to be done beside the game: everything it depends on, as it was when it was asked
/// for.
pub(crate) struct PackOrder {
    config: ClientConfig,
    settings: GameSettings,
    atlas_max_dimension: u32,
    /// Only stand-ins until the stack's own are read.
    language: Language,
    font: FontData,
    connected_textures: bool,
    custom_items: bool,
}

impl PackOrder {
    /// Read and bake the stack, on whatever thread this is called. The game goes on with the old
    /// one until [`GameAssets::adopt`]. `go_on` is asked between two stages.
    ///
    /// # Errors
    ///
    /// Those of [`GameAssets::reload_packs`], [`ClientError::ServerPackMemory`] (the caller
    /// leaves the server's pack out and starts again) and [`ClientError::ReloadStopped`].
    pub(crate) fn prepare(
        self,
        go_on: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(&str, i32),
    ) -> Result<PreparedPacks, ClientError> {
        let mut settings = self.settings;
        let mut assets = GameAssets {
            resources: ResourceManager::new(),
            language: self.language,
            font: self.font,
            atlas: placeholder_atlas(),
            bake: BakeReport {
                failures: Vec::new(),
                model_failures: Vec::new(),
                model_states_considered: 0,
            },
            sounds: mc_audio::SoundRegistry::empty(),
            models_installed: false,
            ready: false,
            connected_textures: self.connected_textures,
            custom_items: self.custom_items,
        };
        let (outcome, held) = assets.reload_stack(
            &self.config,
            &mut settings,
            self.atlas_max_dimension,
            Some(HeldBack::default()),
            go_on,
            progress,
        )?;
        let held = held.unwrap_or_default();
        Ok(PreparedPacks {
            animator: held.bake.map(|bake| bake.assets().atlas_animator()),
            resources: assets.resources,
            language: assets.language,
            language_asked: settings.language,
            font: assets.font,
            atlas: assets.atlas,
            bake: assets.bake,
            sounds: assets.sounds,
            held,
            reverted: outcome.reverted,
        })
    }
}

/// A pack stack that is read and baked, for [`GameAssets::adopt`].
pub(crate) struct PreparedPacks {
    resources: ResourceManager,
    language: Language,
    /// [`GameSettings::language`] as `language` was read with.
    language_asked: String,
    font: FontData,
    atlas: mc_assets::Atlas,
    bake: BakeReport,
    sounds: mc_audio::SoundRegistry,
    held: HeldBack,
    /// Plays the atlas's animations. Its smaller levels take a while to work out in a sharp pack.
    pub(crate) animator: Option<mc_assets::AtlasAnimator>,
    /// The selected packs broke something and these are the default ones
    /// ([`ReloadOutcome::reverted`]): the caller clears the selection.
    pub(crate) reverted: bool,
}

impl PreparedPacks {
    /// What a render stack is built from, before the packs are adopted.
    pub(crate) fn stack_source(&self) -> StackSource<'_> {
        StackSource {
            atlas: &self.atlas,
            resources: &self.resources,
            font: &self.font,
            language: &self.language,
        }
    }

    /// The models and colormaps, for meshing before they are published.
    pub(crate) fn mesh_look(&self) -> Option<mc_render::terrain::jobs::MeshLook> {
        Some(mc_render::terrain::jobs::MeshLook {
            bake: self.held.bake?,
            colormaps: self.held.colormaps,
        })
    }
}

/// What a pack reload did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReloadOutcome {
    /// The reference pack selection was abandoned because it broke the game.
    /// java: `refreshResources`'s `catch (RuntimeException)` arm.
    pub reverted: bool,
    /// [`ResourceManager::generation`] afterwards, which every reload listener saw.
    pub generation: u64,
    /// How many packs are now stacked.
    pub packs: usize,
    /// [`mc_assets::model::installed_generation`] afterwards. Advances on every reload, which is
    /// how a caller can assert the *block models* really were re-baked rather than just the
    /// language table.
    pub model_generation: u64,
}

/// Read the default font, and check the enchanting table's sheet: both font renderers are read from
/// this stack right after, and packs they can't be read from must be dropped here, where the
/// default packs can still take their place.
fn load_font(resources: &ResourceManager) -> Result<FontData, ClientError> {
    FontData::load_with_sheet(resources, STANDARD_GALACTIC_FONT)
        .and_then(|_| FontData::load(resources))
        .map_err(|error| ClientError::Io(std::io::Error::other(format!("font: {error}"))))
}

/// java: `LanguageManager.onResourceManagerReload` — `en_US` is always loaded first as the
/// fallback, then the raw selected language on top, so a partially-translated pack falls back
/// per key rather than per file. [`Language::load`] separately resolves the returned code to the
/// advertised `en_US` descriptor when the selected code is unknown, which keeps bidi/font
/// direction consistent with `LanguageManager.getCurrentLanguage()`.
fn load_language(resources: &ResourceManager, settings: &GameSettings) -> Language {
    let selected = if settings.language.is_empty() {
        mc_assets::DEFAULT_LANGUAGE
    } else {
        settings.language.as_str()
    };
    if selected == mc_assets::DEFAULT_LANGUAGE {
        Language::load(resources, &[mc_assets::DEFAULT_LANGUAGE])
    } else {
        Language::load(resources, &[mc_assets::DEFAULT_LANGUAGE, selected])
    }
}

/// Drive a [`LoadingScreen`] from a progress report, redrawing at vanilla's rate.
///
/// Returns `true` when the screen wants a frame. This is the glue between
/// [`GameAssets::load`]'s callback and [`crate::app::driver`]'s frame loop, kept here so the
/// loader itself never mentions a screen.
pub fn report_to_screen(
    screen: &mut LoadingScreen,
    message: &str,
    percent: i32,
    now_ms: u64,
) -> bool {
    if screen.message != message {
        screen.display_loading_string(message);
    }
    screen.set_loading_progress(percent, now_ms)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use mc_assets::ResourceLocation;

    #[test]
    fn fallback_resource_packs_are_discovered_loaded_and_checked_with_primary_precedence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let primary = dir.path().join("client/resourcepacks");
        let fallback = dir.path().join(".minecraft/resourcepacks");
        let make = |root: &Path, name: &str, format: u8| {
            let pack = root.join(name);
            std::fs::create_dir_all(&pack).expect("pack directory");
            std::fs::write(
                pack.join("pack.mcmeta"),
                format!(r#"{{"pack":{{"pack_format":{format},"description":"{name}"}}}}"#),
            )
            .expect("metadata");
            pack
        };
        let fallback_only = make(&fallback, "Fallback", 1);
        let shared_name = if cfg!(target_os = "windows") {
            "shared"
        } else {
            "Shared"
        };
        make(&fallback, shared_name, 2);
        let config = ClientConfig {
            resource_pack_dir: primary.clone(),
            resource_pack_fallback_dir: Some(fallback.clone()),
            ..ClientConfig::default()
        };
        // Even when the client pack folder does not exist, the alternative is usable.
        assert_eq!(user_resource_pack_candidates(&config).len(), 2);
        assert_eq!(
            user_resource_pack_path(&config, "Fallback"),
            Some(fallback_only.clone())
        );
        assert_eq!(
            load_user_resource_pack_ui(&fallback_only)
                .unwrap()
                .description,
            "Fallback\u{a7}r"
        );
        let primary_shared = make(&primary, "Shared", 1);
        let candidates = user_resource_pack_candidates(&config);
        assert_eq!(candidates.len(), 2, "duplicate names appear only once");
        assert_eq!(
            user_resource_pack_path(&config, "Shared"),
            Some(primary_shared.clone())
        );
        let mut settings = GameSettings {
            resource_packs: vec!["Fallback".into(), "Shared".into()],
            ..GameSettings::default()
        };
        evict_unconfirmed_incompatible_user_packs(&config, &mut settings);
        assert_eq!(
            settings.resource_packs.len(),
            2,
            "primary compatible pack wins"
        );
        let (packs, sources) = build_pack_stack_with_sources(&config, &settings);
        assert_eq!(packs.len(), 2);
        assert_eq!(sources, [fallback_only, primary_shared]);
        make(&fallback, "Fallback", 2);
        evict_unconfirmed_incompatible_user_packs(&config, &mut settings);
        assert_eq!(
            settings.resource_packs,
            ["Shared"],
            "fallback compatibility checked too"
        );
        let config = ClientConfig {
            resource_pack_fallback_dir: Some(primary),
            ..config
        };
        assert_eq!(
            user_resource_pack_candidates(&config).len(),
            1,
            "same folder is not duplicated"
        );
    }

    /// A saved name is only ever an entry of a pack folder: a name in
    /// `options.txt` that is a path (absolute, `..`, a network share) selects nothing, is never
    /// opened, and stays in the list, as vanilla keeps a name it found no entry for.
    #[test]
    fn a_saved_pack_name_never_leaves_the_pack_folders() {
        let dir = tempfile::tempdir().expect("tempdir");
        let packs = dir.path().join("game/resourcepacks");
        let make = |pack: &Path| {
            std::fs::create_dir_all(pack).expect("pack directory");
            std::fs::write(
                pack.join("pack.mcmeta"),
                r#"{"pack":{"pack_format":1,"description":"x"}}"#,
            )
            .expect("metadata");
        };
        let inside = packs.join("Inside");
        let outside = dir.path().join("elsewhere/Outside");
        make(&inside);
        make(&outside);
        let config = ClientConfig {
            resource_pack_dir: packs.clone(),
            resource_pack_fallback_dir: None,
            ..ClientConfig::default()
        };
        let absolute = outside.to_string_lossy().into_owned();
        let climbing = "../../elsewhere/Outside".to_owned();
        let mut settings = GameSettings {
            resource_packs: vec!["Inside".into(), absolute.clone(), climbing.clone()],
            ..GameSettings::default()
        };
        evict_unconfirmed_incompatible_user_packs(&config, &mut settings);
        assert_eq!(
            settings.resource_packs,
            ["Inside".to_owned(), absolute.clone(), climbing.clone()],
            "names that select nothing stay saved"
        );
        let (loaded, sources) = build_pack_stack_with_sources(&config, &settings);
        assert_eq!(loaded.len(), 1, "only the pack inside the folder loads");
        assert_eq!(sources, [inside]);
        assert_eq!(user_resource_pack_path(&config, &absolute), None);
        assert_eq!(user_resource_pack_path(&config, &climbing), None);

        let mut refused = vec!["", ".", "..", "../x.zip", "a/b.zip", "pack/.", "nul\0.zip"];
        if cfg!(windows) {
            refused.extend([
                r"\\attacker.invalid\share\pack.zip",
                r"\\?\C:\pack.zip",
                r"C:\pack.zip",
                "C:pack.zip",
                r"\pack.zip",
                r"a\b.zip",
                "pack.zip:stream",
                "CON",
                "com1.zip",
                "NUL.zip",
            ]);
        } else {
            refused.push("/etc/pack.zip");
        }
        for name in refused {
            assert!(!is_plain_pack_name(name), "{name:?} must name no pack");
        }
        for plain in [
            "Inside",
            "My Pack.zip",
            "pack.v2.zip",
            "\u{fc}mlaut 32x.zip",
            "CONSOLE.zip",
            "COM10.zip",
            "...x.zip",
        ] {
            assert!(is_plain_pack_name(plain), "{plain:?} is a plain entry name");
        }
    }

    fn config() -> Option<ClientConfig> {
        let config = ClientConfig::default().with_discovered_assets();
        config.version_jar.as_ref()?.is_file().then_some(config)
    }

    /// The stack must be object store first, jar on top — the order every other section's tests
    /// use, and the one that makes the jar's models win over the launcher's copies.
    #[test]
    fn the_default_pack_stack_is_object_store_then_jar() {
        let Some(config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        let settings = GameSettings::default();
        let packs = build_pack_stack(&config, &settings);
        assert_eq!(packs.len(), 2, "object store + version jar");
        assert!(
            packs[0].name().contains("index"),
            "the object store goes underneath, got {:?}",
            packs[0].name()
        );
        assert!(packs[1].name().contains("1.8.9"), "{:?}", packs[1].name());
    }

    /// The full load against the real 1.8.9 assets, with the progress callback recorded.
    #[test]
    fn loading_the_real_assets_reports_monotonic_progress() {
        let Some(config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        let settings = GameSettings::default();
        let mut reports: Vec<(String, i32)> = Vec::new();
        let assets = GameAssets::load(&config, &settings, &mut |message, percent| {
            reports.push((message.to_owned(), percent));
        })
        .expect("the real assets must load");

        assert!(reports.len() >= 7, "{reports:?}");
        assert_eq!(reports[0].1, 0);
        assert_eq!(reports.last().unwrap().1, 100);
        assert!(
            reports.windows(2).all(|w| w[0].1 <= w[1].1),
            "progress must never go backwards: {reports:?}"
        );
        assert!(
            reports.iter().any(|(m, _)| m == "Baking block models"),
            "{reports:?}"
        );

        // The results must be usable, not merely present.
        assert!(assets.atlas.w.is_power_of_two() && assets.atlas.h.is_power_of_two());
        assert_eq!(
            assets.atlas.texture.len(),
            (assets.atlas.w * assets.atlas.h * 4) as usize
        );
        assert_eq!(assets.font.char_widths().len(), 256);
        assert_eq!(assets.language.tr("menu.multiplayer"), "Multiplayer");
        assert!(assets.sounds.len() > 100, "{}", assets.sounds.len());
        assert!(assets.models_installed);
        assert!(
            assets.bake.model_states_considered > 1_000,
            "{}",
            assets.bake.model_states_considered
        );
        // Stone must have a real model, which is the cheapest proof `install` took effect.
        assert!(!mc_assets::model_for(mc_data::BlockState { id: 1 << 4 }).is_empty());
    }

    /// A missing assets directory *and* a missing jar is the one unrecoverable case.
    #[test]
    fn loading_with_no_packs_at_all_is_an_error() {
        let config = ClientConfig {
            assets_dir: PathBufFromStr("/definitely/not/here/assets"),
            version_jar: None,
            ..ClientConfig::default()
        };
        let settings = GameSettings::default();
        let error =
            GameAssets::load(&config, &settings, &mut |_, _| {}).expect_err("no packs must fail");
        assert!(error.to_string().contains("no resource packs"), "{error}");
    }

    #[allow(non_snake_case)]
    fn PathBufFromStr(s: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(s)
    }

    /// The reload path, proven by an override that only a user pack can supply: a folder pack
    /// carrying its own `en_US.lang` must change what `tr` answers, live, and removing it must
    /// change it back.
    #[test]
    fn a_user_pack_hot_reloads_the_language_table() {
        let Some(config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let pack = dir.path().join("Loud");
        let lang_dir = pack.join("assets").join("minecraft").join("lang");
        std::fs::create_dir_all(&lang_dir).expect("mkdir");
        std::fs::write(
            pack.join("pack.mcmeta"),
            br#"{"pack":{"pack_format":1,"description":"test"}}"#,
        )
        .expect("write mcmeta");
        std::fs::write(
            lang_dir.join("en_US.lang"),
            "menu.multiplayer=MULTIPLAYER!!!\n",
        )
        .expect("write lang");

        let mut config = config;
        config.resource_pack_dir = dir.path().to_path_buf();
        let mut settings = GameSettings::default();

        let mut assets =
            GameAssets::load(&config, &settings, &mut |_, _| {}).expect("initial load");
        assert_eq!(assets.language.tr("menu.multiplayer"), "Multiplayer");
        let before = assets.resources.generation();
        let base_packs = assets.resources.pack_names().len();

        settings.resource_packs.push("Loud".to_owned());
        let outcome = assets
            .reload_packs(&config, &mut settings, &mut |_, _| {})
            .expect("reload");
        assert!(!outcome.reverted);
        assert_ne!(outcome.generation, before, "the generation must advance");
        assert_eq!(outcome.packs, base_packs + 1);
        assert_eq!(
            assets.language.tr("menu.multiplayer"),
            "MULTIPLAYER!!!",
            "the pack must be live without a restart"
        );
        // This assertion is the inverse of what it was before this run: the reload re-bakes and
        // re-installs, so the flag comes back true and the models really are the live ones.
        assert!(
            assets.models_installed && assets.ready,
            "a reload must leave the globally-installed models describing the new stack"
        );
        assert!(
            outcome.model_generation >= 2,
            "and the model registry generation must have advanced: {}",
            outcome.model_generation
        );
        // Keys the pack does not override still come from underneath.
        assert_eq!(assets.language.tr("menu.options"), "Options...");

        settings.resource_packs.clear();
        assets
            .reload_packs(&config, &mut settings, &mut |_, _| {})
            .expect("reload back");
        assert_eq!(assets.language.tr("menu.multiplayer"), "Multiplayer");
    }

    /// A reload to a new stack bakes once and the bake reaches the cache from the writer thread,
    /// byte for byte what the frame used to write; switching back to a stack this run already
    /// baked publishes that bake again instead of baking it once more (the same atlas either
    /// way: an equal key was always answered with the bake published for it).
    #[test]
    fn switching_back_reuses_the_bake_and_new_bakes_are_cached_off_the_frame() {
        let Some(mut config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        config.game_dir = dir.path().to_path_buf();
        config.resource_pack_dir = dir.path().join("resourcepacks");
        config.resource_pack_fallback_dir = None;
        let pack = config.resource_pack_dir.join("Blue Stone");
        let blocks = pack.join("assets/minecraft/textures/blocks");
        std::fs::create_dir_all(&blocks).expect("mkdir");
        std::fs::write(
            pack.join("pack.mcmeta"),
            br#"{"pack":{"pack_format":1,"description":"blue"}}"#,
        )
        .expect("write mcmeta");
        let mut stone = Vec::new();
        image::RgbaImage::from_pixel(16, 16, image::Rgba([20, 40, 230, 255]))
            .write_to(&mut Cursor::new(&mut stone), image::ImageFormat::Png)
            .expect("encode");
        std::fs::write(blocks.join("stone.png"), stone).expect("write texture");

        let mut settings = GameSettings::default();
        let mut assets =
            GameAssets::load(&config, &settings, &mut |_, _| {}).expect("initial load");
        let vanilla_atlas = assets.atlas.texture.clone();
        let bakes = || BAKES_ON_THIS_THREAD.with(std::cell::Cell::get);

        settings.resource_packs.push("Blue Stone".to_owned());
        let before = bakes();
        assets
            .reload_packs(&config, &mut settings, &mut |_, _| {})
            .expect("reload to the pack");
        assert_eq!(bakes(), before + 1, "a new stack is baked");
        assert_ne!(
            assets.atlas.texture, vanilla_atlas,
            "the pack's stone is in the atlas"
        );
        let blue_atlas = assets.atlas.texture.clone();
        assert!(
            finish_bake_saves(Duration::from_secs(60)),
            "the writer finished"
        );
        let blue_inputs = bake_cache_inputs(&config, &settings).expect("stampable");
        let published = mc_assets::model::published_bake(&blue_inputs.key()).expect("published");
        let CacheRead::Hit(on_disk) =
            mc_assets::cache::load(&config.bake_cache_path(), &blue_inputs)
        else {
            panic!("the writer thread stored the new bake");
        };
        assert!(
            on_disk.encode() == BakedSnapshot::of(published).encode(),
            "the cache holds exactly the published bake"
        );

        settings.resource_packs.clear();
        let back = assets
            .reload_packs(&config, &mut settings, &mut |_, _| {})
            .expect("reload back");
        assert_eq!(bakes(), before + 1, "switching back bakes nothing");
        assert_eq!(assets.atlas.texture, vanilla_atlas);
        assert!(
            back.model_generation >= 3,
            "the models were published again"
        );

        settings.resource_packs.push("Blue Stone".to_owned());
        assets
            .reload_packs(&config, &mut settings, &mut |_, _| {})
            .expect("reload to the pack again");
        assert_eq!(
            bakes(),
            before + 1,
            "and neither does switching to it again"
        );
        assert_eq!(assets.atlas.texture, blue_atlas);
    }

    /// A stack prepared beside the game is the one `reload_packs` makes, nothing of it shows
    /// before it is adopted, and one that is not wanted any more stops between two stages.
    #[test]
    fn packs_prepared_beside_the_game_are_what_a_reload_makes() {
        let Some(mut config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        config.game_dir = dir.path().to_path_buf();
        config.resource_pack_dir = dir.path().join("resourcepacks");
        config.resource_pack_fallback_dir = None;
        let pack = config.resource_pack_dir.join("Green Stone");
        let blocks = pack.join("assets/minecraft/textures/blocks");
        let lang = pack.join("assets/minecraft/lang");
        std::fs::create_dir_all(&blocks).expect("mkdir");
        std::fs::create_dir_all(&lang).expect("mkdir");
        std::fs::write(
            pack.join("pack.mcmeta"),
            br#"{"pack":{"pack_format":1,"description":"green"}}"#,
        )
        .expect("write mcmeta");
        let mut stone = Vec::new();
        image::RgbaImage::from_pixel(16, 16, image::Rgba([20, 230, 40, 255]))
            .write_to(&mut Cursor::new(&mut stone), image::ImageFormat::Png)
            .expect("encode");
        std::fs::write(blocks.join("stone.png"), stone).expect("write texture");
        std::fs::write(lang.join("en_US.lang"), "menu.quit=Green quit\n").expect("write lang");
        std::fs::write(lang.join("de_DE.lang"), "menu.quit=Grün\n").expect("write lang");

        let mut settings = GameSettings::default();
        let mut assets =
            GameAssets::load(&config, &settings, &mut |_, _| {}).expect("initial load");
        let vanilla_atlas = assets.atlas.texture.clone();
        let vanilla_quit = assets.language.tr("menu.quit").to_owned();
        let generation = assets.resources.generation();

        settings.resource_packs.push("Green Stone".to_owned());
        let order = assets.order_packs(&config, &settings, MAX_ATLAS_DIMENSION);
        let mut stages = 0;
        let prepared = std::thread::spawn(move || {
            order
                .prepare(&|| true, &mut |_, _| stages += 1)
                .map(|prepared| (prepared, stages))
        })
        .join()
        .expect("thread");
        let (prepared, stages) = prepared.expect("prepare");
        assert!(stages > 3);
        assert!(!prepared.reverted);
        assert_eq!(assets.atlas.texture, vanilla_atlas);
        assert_eq!(assets.resources.generation(), generation);
        assert_eq!(assets.language.tr("menu.quit"), vanilla_quit);

        // Another language chosen in the meantime is read from the new stack.
        settings.language = "de_DE".to_owned();
        let outcome = assets.adopt(prepared, &settings);
        assert!(!outcome.reverted);
        assert_ne!(assets.resources.generation(), generation);
        assert_eq!(outcome.packs, assets.resources.pack_names().len());
        assert_eq!(assets.language.tr("menu.quit"), "Grün");
        let (texture, mipmaps) = (assets.atlas.texture.clone(), assets.atlas.mipmaps.clone());
        assert_ne!(texture, vanilla_atlas, "the pack's stone is in the atlas");
        let names = assets.resources.pack_names().join(", ");
        let sounds = assets.sounds.len();

        assets
            .reload_packs(&config, &mut settings, &mut |_, _| {})
            .expect("reload");
        assert_eq!(assets.atlas.texture, texture);
        assert_eq!(assets.atlas.mipmaps, mipmaps);
        assert_eq!(assets.resources.pack_names().join(", "), names);
        assert_eq!(assets.sounds.len(), sounds);
        assert_eq!(assets.language.tr("menu.quit"), "Grün");

        // A broken font drops the packs, which the caller is told.
        let fonts = pack.join("assets/minecraft/textures/font");
        std::fs::create_dir_all(&fonts).expect("mkdir");
        std::fs::write(fonts.join("ascii.png"), b"no picture").expect("write font");
        let reverted = assets
            .order_packs(&config, &settings, MAX_ATLAS_DIMENSION)
            .prepare(&|| true, &mut |_, _| {})
            .expect("the default packs");
        assert!(reverted.reverted);
        assert_eq!(reverted.atlas.texture, vanilla_atlas);

        // Nobody waits for this one any more after its second stage.
        let asked = std::cell::Cell::new(0);
        let stopped = assets
            .order_packs(&config, &settings, MAX_ATLAS_DIMENSION)
            .prepare(
                &|| {
                    asked.set(asked.get() + 1);
                    asked.get() < 3
                },
                &mut |_, _| {},
            );
        assert!(matches!(stopped, Err(ClientError::ReloadStopped)));
        assert_eq!(asked.get(), 3);
    }

    #[test]
    fn an_activated_server_pack_reaches_the_gpu_less_reload_stack() {
        const EMPTY_ZIP: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        let Some(mut config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        config.game_dir = dir.path().to_path_buf();
        config.resource_pack_dir = dir.path().join("resourcepacks");
        let mut settings = GameSettings::default();
        let mut assets =
            GameAssets::load(&config, &settings, &mut |_, _| {}).expect("initial load");
        let base_packs = assets.resources.pack_names().len();
        let hash = sha1_hex(EMPTY_ZIP);
        let cache_path = server_resource_pack_cache_path(&config, &hash);
        std::fs::create_dir_all(cache_path.parent().expect("cache parent")).expect("cache dir");
        std::fs::write(&cache_path, EMPTY_ZIP).expect("server pack");
        activate_server_resource_pack(&config, &hash).expect("activate server pack");

        let before = assets.resources.generation();
        let outcome = assets
            .reload_packs(&config, &mut settings, &mut |_, _| {})
            .expect("server pack reload");
        assert!(!outcome.reverted);
        assert_ne!(outcome.generation, before);
        assert_eq!(outcome.packs, base_packs + 1);
        assert_eq!(assets.resources.pack_names().len(), base_packs + 1);
        assert!(
            assets
                .resources
                .pack_names()
                .last()
                .is_some_and(|name| name.contains(&hash)),
            "the activated cache pack must be the highest-precedence stack entry: {:?}",
            assets.resources.pack_names()
        );
        assert!(assets.models_installed && assets.ready);
    }

    /// What a server's packs may take in one run has a limit: past it the server's new pack is left
    /// out, and only that one.
    #[test]
    fn a_server_pack_past_the_bakes_limit_is_left_out_alone() {
        const EMPTY_ZIP: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        let Some(mut config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        config.game_dir = dir.path().to_path_buf();
        config.resource_pack_dir = dir.path().join("resourcepacks");
        // A picture of its own, so that no other test has published this stack.
        write_pack(
            &config.resource_pack_dir.join("Mine"),
            &[("textures/blocks/stone.png", &grey_png(32))],
        );
        let mut settings = GameSettings {
            resource_packs: vec!["Mine".to_owned()],
            ..GameSettings::default()
        };
        let mut assets =
            GameAssets::load(&config, &settings, &mut |_, _| {}).expect("initial load");
        let own_packs = assets.resources.pack_names().len();
        let activate = |config: &ClientConfig, zip: &[u8]| {
            let hash = sha1_hex(zip);
            let cache_path = server_resource_pack_cache_path(config, &hash);
            std::fs::create_dir_all(cache_path.parent().expect("cache parent")).expect("cache dir");
            // Once: a file written again counts as a changed one.
            if !cache_path.is_file() {
                std::fs::write(&cache_path, zip).expect("server pack");
            }
            activate_server_resource_pack(config, &hash).expect("activate server pack");
        };
        let mut reload = |config: &ClientConfig, settings: &mut GameSettings| {
            assets
                .reload_packs(config, settings, &mut |_, _| {})
                .expect("the packs load")
        };

        // The first server's pack is applied, and counted.
        activate(&config, EMPTY_ZIP);
        assert_eq!(reload(&config, &mut settings).packs, own_packs + 1);
        assert!(SERVER_PACK_BAKES_BYTES.load(Ordering::Relaxed) > 1 << 20);

        // The same empty archive with a comment: a pack of its own.
        let mut other = EMPTY_ZIP.to_vec();
        other[20] = 1;
        other.push(b'x');
        activate(&config, &other);
        BAKES_LIMIT.set(Some(0));
        let outcome = reload(&config, &mut settings);
        assert_eq!(outcome.packs, own_packs, "the server's pack is left out");
        assert!(!outcome.reverted);
        assert_eq!(
            settings.resource_packs,
            ["Mine"],
            "the player's selection is kept"
        );
        assert!(active_server_resource_pack_path(&config).is_none());

        // One applied before needs nothing more.
        activate(&config, EMPTY_ZIP);
        let outcome = reload(&config, &mut settings);
        BAKES_LIMIT.set(None);
        assert_eq!(outcome.packs, own_packs + 1);
        assert!(assets.models_installed && assets.ready);
    }

    /// A folder pack with `files` under `assets/minecraft`.
    pub(crate) fn write_pack(pack: &Path, files: &[(&str, &[u8])]) {
        std::fs::create_dir_all(pack).expect("mkdir");
        std::fs::write(
            pack.join("pack.mcmeta"),
            br#"{"pack":{"pack_format":1,"description":"x"}}"#,
        )
        .expect("mcmeta");
        for (name, bytes) in files {
            let file = pack.join("assets/minecraft").join(name);
            std::fs::create_dir_all(file.parent().expect("a folder")).expect("mkdir");
            std::fs::write(file, bytes).expect("write");
        }
    }

    /// A square grey PNG.
    pub(crate) fn grey_png(side: u32) -> Vec<u8> {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(side, side, image::Rgba([90, 90, 90, 255]))
            .write_to(&mut png, image::ImageFormat::Png)
            .expect("encode");
        png.into_inner()
    }

    /// java: `refreshResources`'s `catch (RuntimeException)` arm — a pack that breaks the font
    /// must not brick the client; the selection is dropped and the defaults come back.
    #[test]
    fn a_pack_that_breaks_the_font_is_reverted() {
        let Some(config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let pack = dir.path().join("Broken");
        let font_dir = pack.join("assets").join("minecraft").join("font");
        std::fs::create_dir_all(&font_dir).expect("mkdir");
        std::fs::write(
            pack.join("pack.mcmeta"),
            br#"{"pack":{"pack_format":1,"description":"x"}}"#,
        )
        .expect("mcmeta");
        // `glyph_sizes.bin` must be exactly 65536 bytes; a short one is a UiError::GlyphSizes.
        std::fs::write(font_dir.join("glyph_sizes.bin"), [0u8; 16]).expect("write");

        let mut config = config;
        config.resource_pack_dir = dir.path().to_path_buf();
        let mut settings = GameSettings::default();
        let mut assets =
            GameAssets::load(&config, &settings, &mut |_, _| {}).expect("initial load");

        settings.resource_packs.push("Broken".to_owned());
        let outcome = assets
            .reload_packs(&config, &mut settings, &mut |_, _| {})
            .expect("a broken pack must be recovered from, not propagated");
        assert!(outcome.reverted);
        assert!(
            settings.resource_packs.is_empty(),
            "the selection must be cleared, as vanilla clears it"
        );
        assert_eq!(
            assets.font.char_widths().len(),
            256,
            "the font must work again"
        );
    }

    /// The enchanting table's sheet is checked with the default font's, at a reload and at the
    /// start.
    #[test]
    fn a_pack_that_breaks_the_enchanting_tables_font_is_reverted() {
        let Some(mut config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        write_pack(
            &dir.path().join("Broken"),
            &[("textures/font/ascii_sga.png", b"not a picture")],
        );
        config.resource_pack_dir = dir.path().to_path_buf();
        let selected = GameSettings {
            resource_packs: vec!["Broken".to_owned()],
            ..GameSettings::default()
        };

        let mut settings = selected.clone();
        let (mut assets, loader, reverted) =
            GameAssets::boot_reverting(&config, &mut settings, &mut |_, _| {})
                .expect("the start goes on with the default packs");
        assert!(reverted && settings.resource_packs.is_empty());
        assert!(!loader.is_done());

        let mut settings = selected;
        let outcome = assets
            .reload_packs(&config, &mut settings, &mut |_, _| {})
            .expect("the reload goes on with the default packs");
        assert!(outcome.reverted && settings.resource_packs.is_empty());

        // The control: without selected packs nothing is reverted.
        let (_, _, reverted) =
            GameAssets::boot_reverting(&config, &mut GameSettings::default(), &mut |_, _| {})
                .expect("the default packs");
        assert!(!reverted);
    }

    /// java: the same recovery arm covers the stitch. A pack whose block
    /// texture is larger than the device's atlas (`StitcherException`) used to fail the reload
    /// half way and stay selected (and saved), so every later start failed in the same stitch.
    #[test]
    fn a_pack_whose_texture_cannot_be_stitched_is_reverted() {
        let Some(config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        const ATLAS: u32 = 1024;
        let dir = tempfile::tempdir().expect("tempdir");
        // Square (not an animation strip), and twice the side the atlas may have.
        write_pack(
            &dir.path().join("Huge"),
            &[("textures/blocks/stone.png", &grey_png(ATLAS * 2))],
        );

        let mut config = config;
        config.resource_pack_dir = dir.path().to_path_buf();
        let mut settings = GameSettings::default();
        let mut assets =
            GameAssets::load(&config, &settings, &mut |_, _| {}).expect("initial load");
        // The control: the default stack stitches within this atlas.
        let control = assets
            .reload_packs_with_atlas_dimension(&config, &mut settings, ATLAS, &mut |_, _| {})
            .expect("the defaults fit");
        assert!(!control.reverted);

        settings.resource_packs.push("Huge".to_owned());
        let outcome = assets
            .reload_packs_with_atlas_dimension(&config, &mut settings, ATLAS, &mut |_, _| {})
            .expect("a pack that cannot be stitched must be recovered from, not propagated");
        assert!(outcome.reverted);
        assert!(
            settings.resource_packs.is_empty(),
            "the selection must be cleared, as vanilla clears it"
        );
        assert_eq!(
            outcome.packs, control.packs,
            "the defaults are the stack again"
        );
        assert!(assets.models_installed && assets.ready);
        assert_eq!(assets.font.char_widths().len(), 256);
    }

    // ---- S23: the on-disk bake cache -------------------------------------------------------

    /// The key must name the packs that **opened**, not the ones that were asked for. A jar that
    /// failed to open is skipped from the stack, and a key that claimed it was there would be a
    /// key for a stack that never existed.
    #[test]
    fn the_cache_key_names_exactly_the_packs_that_opened() {
        let Some(config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        let settings = GameSettings::default();
        let (packs, sources) = build_pack_stack_with_sources(&config, &settings);
        assert_eq!(packs.len(), sources.len());
        assert_eq!(packs.len(), 2, "object store + version jar");
        assert!(sources[0].ends_with("1.8.json"), "{:?}", sources[0]);
        assert!(sources[1].ends_with("1.8.9.jar"), "{:?}", sources[1]);

        let key = bake_cache_inputs(&config, &settings)
            .expect("the real stack must be stampable")
            .key();
        assert!(key.contains("1.8.9.jar"), "{key}");
        assert!(key.contains("1.8.json"), "{key}");
        assert!(
            key.contains(&format!("states={}", mc_data::STATE_COUNT)),
            "{key}"
        );

        // A selected pack that does not exist is skipped from the stack, so it must not appear
        // in the key either — the key describes what was loaded.
        let with_missing = GameSettings {
            resource_packs: vec!["NotThere.zip".to_owned()],
            ..GameSettings::default()
        };
        let (packs, sources) = build_pack_stack_with_sources(&config, &with_missing);
        assert_eq!(packs.len(), 2);
        assert_eq!(sources.len(), 2);
        assert_eq!(
            bake_cache_inputs(&config, &with_missing).map(|i| i.key()),
            Some(key.clone()),
            "a pack that could not be opened must not change the key"
        );
    }

    /// The end-to-end claim: a second start against the same packs must produce **exactly** the
    /// same block models, item models and atlas as a first one, and must do it from the cache.
    ///
    /// This is the correctness bar for the whole task. Both halves are needed: without the
    /// equality a cache hit proves nothing, and without asserting the *hit* the equality would be
    /// satisfied by a cache that never loaded and re-baked instead.
    #[test]
    fn a_second_start_restores_the_same_bake_from_disk() {
        let Some(config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            ..config
        };
        let settings = GameSettings::default();
        let inputs = bake_cache_inputs(&config, &settings).expect("stampable");
        let path = config.bake_cache_path();
        assert!(!path.exists(), "the scratch game dir starts empty");

        // Cold: a full bake that writes the cache.
        let cold_started = std::time::Instant::now();
        let cold = GameAssets::load(&config, &settings, &mut |_, _| {}).expect("cold load");
        let cold_ms = cold_started.elapsed().as_secs_f64() * 1000.0;
        assert!(path.is_file(), "a clean bake must have written the cache");
        assert!(cold.bake.is_clean());
        assert_eq!(
            cold.bake.model_states_considered,
            model_states_considered(),
            "the recomputed considered-count must match the real bake's"
        );

        // Warm: the same packs, so the cache must be used.
        assert!(
            matches!(mc_assets::cache::load(&path, &inputs), CacheRead::Hit(_)),
            "the file just written must be a hit for the same stack"
        );
        let warm_started = std::time::Instant::now();
        let warm = GameAssets::load(&config, &settings, &mut |_, _| {}).expect("warm load");
        let warm_ms = warm_started.elapsed().as_secs_f64() * 1000.0;

        // The results must be identical, not merely both present.
        assert_eq!(warm.atlas.w, cold.atlas.w);
        assert_eq!(warm.atlas.h, cold.atlas.h);
        assert_eq!(
            warm.atlas.texture, cold.atlas.texture,
            "the stitched atlas must be byte-identical across a cache round trip"
        );
        assert_eq!(
            warm.bake.model_states_considered,
            cold.bake.model_states_considered
        );
        assert!(warm.models_installed && warm.ready);
        assert!(
            !mc_assets::model_for(mc_data::BlockState { id: 1 << 4 }).is_empty(),
            "stone must have geometry"
        );
        println!("bake cache: cold load {cold_ms:.1} ms, warm load {warm_ms:.1} ms");
    }

    /// Adding a resource pack must invalidate the cache. The control is the unchanged reload
    /// afterwards, which must hit — without it, a cache that never hits would pass.
    #[test]
    fn changing_the_pack_stack_invalidates_the_cached_bake() {
        let Some(config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let packs_dir = dir.path().join("resourcepacks");
        let pack = packs_dir.join("Loud");
        let lang_dir = pack.join("assets").join("minecraft").join("lang");
        std::fs::create_dir_all(&lang_dir).expect("mkdir");
        std::fs::write(
            pack.join("pack.mcmeta"),
            br#"{"pack":{"pack_format":1,"description":"test"}}"#,
        )
        .expect("mcmeta");
        std::fs::write(lang_dir.join("en_US.lang"), "menu.multiplayer=LOUD\n").expect("lang");

        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            resource_pack_dir: packs_dir,
            ..config
        };
        let base = GameSettings::default();
        let mut with_pack = GameSettings::default();
        with_pack.resource_packs.push("Loud".to_owned());

        // Write a cache for the base stack.
        GameAssets::load(&config, &base, &mut |_, _| {}).expect("cold load");
        let path = config.bake_cache_path();
        assert!(path.is_file());

        let base_inputs = bake_cache_inputs(&config, &base).expect("stampable");
        let pack_inputs = bake_cache_inputs(&config, &with_pack).expect("stampable");
        assert_ne!(
            base_inputs.key(),
            pack_inputs.key(),
            "a pack changes the key"
        );
        assert!(
            matches!(
                mc_assets::cache::load(&path, &pack_inputs),
                CacheRead::Miss(mc_assets::cache::CacheMiss::Inputs { .. })
            ),
            "the base stack's cache must not answer for a stack with a pack on top"
        );
        // Control: the base stack still hits, so the miss above is the key check working.
        assert!(matches!(
            mc_assets::cache::load(&path, &base_inputs),
            CacheRead::Hit(_)
        ));
    }

    /// `MC_RS_NO_BAKE_CACHE` must genuinely turn the whole thing off — no read, no write.
    ///
    /// Env vars are process-global, so this is deliberately a *pure* check of the slot rather
    /// than a load: setting the variable around a `GameAssets::load` would race every other test
    /// in this binary.
    #[test]
    fn the_cache_can_be_turned_off() {
        // The default in this process (nothing sets it) is on.
        assert!(
            bake_cache_enabled(),
            "no test may leave {NO_BAKE_CACHE_ENV} set"
        );
        let Some(config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        assert!(bake_cache_slot(&config, &GameSettings::default(), MAX_ATLAS_DIMENSION).is_some());

        // An unstampable stack also produces no slot, which is the other way the cache switches
        // itself off.
        let broken = ClientConfig {
            version_jar: Some(PathBuf::from("/definitely/not/a/jar/anywhere.jar")),
            assets_dir: PathBuf::from("/definitely/not/here"),
            ..ClientConfig::default()
        };
        assert!(
            bake_cache_inputs(&broken, &GameSettings::default())
                .expect("an empty stack is trivially stampable")
                .key()
                .matches('|')
                .count()
                == 2,
            "a stack with nothing in it must key as a stack with nothing in it"
        );
    }

    #[test]
    fn the_gpu_atlas_cap_is_part_of_the_bake_cache_question() {
        let broken = ClientConfig {
            version_jar: Some(PathBuf::from("/definitely/not/a/jar/anywhere.jar")),
            assets_dir: PathBuf::from("/definitely/not/here"),
            ..ClientConfig::default()
        };
        let settings = GameSettings::default();
        let small = bake_cache_inputs_for_atlas(&broken, &settings, 1_024)
            .expect("an empty stack is stampable");
        let large = bake_cache_inputs_for_atlas(&broken, &settings, 16_384)
            .expect("an empty stack is stampable");
        assert_ne!(small.key(), large.key());
        assert!(small.key().contains("atlas<=1024"));
        assert!(large.key().contains("atlas<=16384"));
    }

    /// A selected pack that is not on disk is skipped with a warning, not a crash.
    #[test]
    fn a_missing_pack_is_skipped() {
        let Some(config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        let settings = GameSettings {
            resource_packs: vec!["NotThere.zip".to_owned()],
            ..GameSettings::default()
        };
        let packs = build_pack_stack(&config, &settings);
        assert_eq!(packs.len(), 2, "only the two defaults survive");
    }

    #[test]
    fn open_user_pack_rejects_a_path_that_is_neither_zip_nor_directory() {
        match open_user_pack(Path::new("/no/such/pack")) {
            Ok(_) => panic!("a missing path must not open"),
            Err(error) => assert!(error.to_string().contains("candidate"), "{error}"),
        }
    }

    /// Java's `resourcePackFilter` is intentionally much narrower than "anything that can be
    /// opened as a pack": folders require a real root `pack.mcmeta`, while only lower-case
    /// `.zip` file names pass the file branch.  The controls below fail under both former Rust
    /// shortcuts (every folder and case-insensitive extensions).
    #[test]
    fn user_pack_candidate_filter_matches_vanillas_folder_and_zip_branches() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bare_folder = dir.path().join("bare");
        std::fs::create_dir(&bare_folder).expect("bare folder");
        assert!(open_user_pack(&bare_folder).is_err());

        let metadata_directory = dir.path().join("metadata-directory");
        std::fs::create_dir(&metadata_directory).expect("folder");
        std::fs::create_dir(metadata_directory.join("pack.mcmeta")).expect("metadata dir");
        assert!(open_user_pack(&metadata_directory).is_err());

        let valid_folder = dir.path().join("valid-folder");
        std::fs::create_dir(&valid_folder).expect("folder");
        std::fs::write(
            valid_folder.join("pack.mcmeta"),
            br#"{"pack":{"pack_format":1,"description":"ok"}}"#,
        )
        .expect("metadata");
        assert!(open_user_pack(&valid_folder).is_ok());

        let uppercase_zip = dir.path().join("looks-like-a-pack.ZIP");
        std::fs::write(&uppercase_zip, []).expect("uppercase zip placeholder");
        assert!(open_user_pack(&uppercase_zip).is_err());

        // A file named `.zip` is still a *candidate* to Java's FileFilter. The deliberately
        // minimal archive is then rejected while opening, which is the later
        // `updateResourcePack` phase rather than the filename filter.
        let empty_zip = dir.path().join("empty.zip");
        std::fs::write(&empty_zip, b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0")
            .expect("empty zip");
        assert!(is_user_resource_pack_candidate(&empty_zip));
        assert!(load_user_resource_pack_ui(&empty_zip).is_err());
    }

    #[test]
    fn malformed_or_missing_user_metadata_is_omitted_but_no_pack_section_keeps_the_red_row() {
        let dir = tempfile::tempdir().expect("tempdir");
        let malformed = dir.path().join("malformed");
        std::fs::create_dir(&malformed).expect("folder");
        std::fs::write(malformed.join("pack.mcmeta"), b"not json").expect("metadata");
        assert!(
            load_user_resource_pack_ui(&malformed).is_err(),
            "updateRepositoryEntriesAll catches this parser failure and omits the entry"
        );

        let no_section = dir.path().join("no-section");
        std::fs::create_dir(&no_section).expect("folder");
        std::fs::write(no_section.join("pack.mcmeta"), br#"{"other":1}"#).expect("metadata");
        let data = load_user_resource_pack_ui(&no_section).expect("valid root without pack");
        assert_eq!(data.pack_format, None);
        assert_eq!(
            data.description,
            "\u{a7}cInvalid pack.mcmeta (or missing 'pack' section)"
        );
    }

    /// A selected folder pack whose name has formatting codes and whose `pack.mcmeta` was saved
    /// by a Windows editor (a UTF-8 byte order mark, CRLF line ends, raw section signs). Vanilla's
    /// lenient Gson reads it, so the pack keeps its row and joins the stack.
    #[test]
    fn a_pack_whose_metadata_starts_with_a_byte_order_mark_lists_and_loads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let name = "\u{a7}9\u{a7}lBom \u{a7}b\u{a7}l1k";
        let pack = dir.path().join(name);
        std::fs::create_dir(&pack).expect("folder");
        std::fs::write(
            pack.join("pack.mcmeta"),
            b"\xEF\xBB\xBF{\r\n  \"pack\": {\r\n    \"pack_format\": 1,\r\n    \"description\": \"\xC2\xA77Bom \xC2\xA7fpack\"\r\n  }\r\n}\r\n",
        )
        .expect("metadata");
        let data = load_user_resource_pack_ui(&pack).expect("vanilla lists it");
        assert_eq!(data.pack_format, Some(1));
        assert_eq!(data.description, "\u{a7}7Bom \u{a7}fpack\u{a7}r");

        let config = ClientConfig {
            resource_pack_dir: dir.path().to_path_buf(),
            assets_dir: dir.path().join("no-default-assets"),
            version_jar: None,
            ..ClientConfig::default()
        };
        let mut settings = GameSettings {
            resource_packs: vec![name.to_owned()],
            ..GameSettings::default()
        };
        evict_unconfirmed_incompatible_user_packs(&config, &mut settings);
        assert_eq!(settings.resource_packs, [name]);
        let packs = build_pack_stack(&config, &settings);
        let names: Vec<_> = packs.iter().map(|pack| pack.name()).collect();
        assert_eq!(names, [name], "vanilla loads the pack it lists");
    }

    /// A folder pack's `pack.mcmeta` is read up to the same 1 MiB cap as
    /// a zip pack's (the pack list reads every pack in the folder, the start-up eviction every
    /// selected one). One past the cap is omitted like unreadable metadata; one at the cap with
    /// the same content still lists.
    #[test]
    fn a_folder_packs_metadata_is_read_up_to_the_mcmeta_cap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cap = usize::try_from(mc_assets::MAX_MCMETA_BYTES).expect("cap fits");
        let metadata = |len: usize| {
            let head = r#"{"pack":{"pack_format":1,"description":"big"},"pad":""#;
            let mut text = head.to_owned();
            text.push_str(&"a".repeat(len - head.len() - 2));
            text.push_str(r#""}"#);
            assert_eq!(text.len(), len);
            text
        };
        let at_cap = dir.path().join("at-cap");
        std::fs::create_dir(&at_cap).expect("folder");
        std::fs::write(at_cap.join("pack.mcmeta"), metadata(cap)).expect("metadata");
        let data = load_user_resource_pack_ui(&at_cap).expect("metadata at the cap lists");
        assert_eq!(data.pack_format, Some(1));

        let past_cap = dir.path().join("past-cap");
        std::fs::create_dir(&past_cap).expect("folder");
        std::fs::write(past_cap.join("pack.mcmeta"), metadata(cap + 1)).expect("metadata");
        assert!(
            load_user_resource_pack_ui(&past_cap).is_err(),
            "metadata past the cap is not read whole"
        );
    }

    #[test]
    fn selection_evicts_only_unconfirmed_incompatible_entries_and_never_stacks_them() {
        let dir = tempfile::tempdir().expect("tempdir");
        for (name, format) in [("Compatible", 1), ("Legacy", 2), ("Confirmed", 3)] {
            let pack = dir.path().join(name);
            std::fs::create_dir(&pack).expect("folder");
            std::fs::write(
                pack.join("pack.mcmeta"),
                format!(r#"{{"pack":{{"pack_format":{format},"description":"{name}"}}}}"#),
            )
            .expect("metadata");
        }
        let malformed = dir.path().join("Malformed");
        std::fs::create_dir(&malformed).expect("folder");
        std::fs::write(malformed.join("pack.mcmeta"), b"{").expect("bad metadata");

        let config = ClientConfig {
            resource_pack_dir: dir.path().to_path_buf(),
            assets_dir: dir.path().join("no-default-assets"),
            version_jar: None,
            ..ClientConfig::default()
        };
        let mut settings = GameSettings {
            resource_packs: vec![
                "Compatible".to_owned(),
                "Legacy".to_owned(),
                "Confirmed".to_owned(),
                "Malformed".to_owned(),
                "Missing.zip".to_owned(),
            ],
            incompatible_resource_packs: vec!["Confirmed".to_owned()],
            ..GameSettings::default()
        };

        evict_unconfirmed_incompatible_user_packs(&config, &mut settings);
        assert_eq!(
            settings.resource_packs,
            ["Compatible", "Confirmed", "Malformed", "Missing.zip"],
            "only a usable, unconfirmed non-format-1 entry reaches Java's iterator.remove()"
        );

        let packs = build_pack_stack(&config, &settings);
        let names: Vec<_> = packs.iter().map(|pack| pack.name()).collect();
        assert_eq!(names, ["Compatible", "Confirmed"]);
        assert!(
            !names.contains(&"Legacy"),
            "negative control: an unconfirmed incompatible pack must not be stacked"
        );
    }

    #[test]
    fn folder_pack_ui_data_decodes_rgba_and_falls_back_for_bad_or_oversized_pngs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pack = dir.path().join("Colourful");
        std::fs::create_dir(&pack).expect("pack dir");
        std::fs::write(
            pack.join("pack.mcmeta"),
            br#"{"pack":{"pack_format":1,"description":"Colourful pack"}}"#,
        )
        .expect("metadata");

        let image =
            image::RgbaImage::from_fn(3, 2, |x, y| image::Rgba([x as u8, y as u8, 0xA5, 0xFF]));
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut png, image::ImageFormat::Png)
            .expect("encode png");
        std::fs::write(pack.join("pack.png"), png.into_inner()).expect("pack icon");

        let loaded = load_user_resource_pack_ui(&pack).expect("load row");
        assert_eq!(loaded.description, "Colourful pack§r");
        assert_eq!(loaded.pack_format, Some(1));
        let icon = loaded.icon.expect("valid icon");
        assert_eq!((icon.width, icon.height), (3, 2));
        assert_eq!(&icon.rgba[5 * 4..5 * 4 + 4], &[2, 1, 0xA5, 0xFF]);

        std::fs::write(pack.join("pack.png"), b"this is not a png").expect("bad icon");
        assert!(
            load_user_resource_pack_ui(&pack)
                .expect("bad icon still keeps row")
                .icon
                .is_none(),
            "an undecodable icon must select the UI's default-image fallback"
        );

        let too_wide = image::RgbaImage::new(MAX_PACK_ICON_DIMENSION + 1, 1);
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(too_wide)
            .write_to(&mut png, image::ImageFormat::Png)
            .expect("encode oversized-dimension png");
        std::fs::write(pack.join("pack.png"), png.into_inner()).expect("wide icon");
        assert!(
            load_user_resource_pack_ui(&pack)
                .expect("wide icon still keeps row")
                .icon
                .is_none(),
            "the strict 4096-pixel decoder limit must reject width 4097"
        );

        std::fs::remove_file(pack.join("pack.png")).expect("remove icon");
        assert!(load_user_resource_pack_ui(&pack)
            .expect("missing icon still keeps row")
            .icon
            .is_none());

        std::fs::write(pack.join("pack.mcmeta"), b"not json").expect("bad metadata");
        assert!(
            load_user_resource_pack_ui(&pack).is_err(),
            "a parser exception drops the entry before it can reach the UI"
        );
    }

    #[test]
    fn folder_icon_reads_accept_the_byte_cap_and_reject_the_first_byte_past_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("pack.png");
        std::fs::write(&path, [0xA5; 16]).expect("at cap");
        assert_eq!(read_capped_file(&path, 16).expect("exact cap").len(), 16);

        std::fs::write(&path, [0xA5; 17]).expect("past cap");
        let error = read_capped_file(&path, 16).expect_err("one byte over must fail");
        assert!(error.to_string().contains("16-byte pack-icon limit"));
    }

    #[test]
    fn server_pack_cache_key_keeps_only_lowercase_sha1_and_sha1_control_bites() {
        assert_eq!(
            server_resource_pack_cache_key("a".repeat(40).as_str()),
            "a".repeat(40)
        );
        assert_eq!(server_resource_pack_cache_key(&"A".repeat(40)), "legacy");
        assert_eq!(server_resource_pack_cache_key(&"a".repeat(41)), "legacy");
        assert_eq!(
            server_resource_pack_cache_key("１２３４５６７８９０"),
            "legacy"
        );
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    /// java17 `ResourcePackRepository.obtainResourcePack` (`:159-174`): the part after the last
    /// `/`, cut at the first `?`, must end in `.zip`; the file is that name without `\W`
    /// (`[^A-Za-z0-9_]`). Such names are never a 1.8.9 key, and an active marker may hold one.
    #[test]
    fn a_1_7_10_pack_file_is_named_after_its_url() {
        for (url, name) in [
            ("http://host/pack.zip", Some("packzip")),
            (
                "http://host/a/My Pack-1.2_\u{fc}.zip?token=1",
                Some("MyPack12_zip"),
            ),
            // The last `/` of the whole URL, the query's too.
            ("http://host/pack.zip?from=a/b.zip", Some("bzip")),
            ("pack.zip", Some("packzip")),
            ("http://host/zip?pack.zip", None),
            ("http://host/pack.ZIP", None),
            ("http://host/pack.zip ", None),
            ("http://host/", None),
        ] {
            assert_eq!(
                server_resource_pack_file_name_v5(url).as_deref(),
                name,
                "{url}"
            );
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            ..ClientConfig::default()
        };
        let pack = server_resource_pack_dir(&config).join("packzip");
        std::fs::create_dir_all(pack.parent().expect("a folder")).expect("the pack folder");
        // An empty ZIP archive.
        let empty_zip = [b"PK\x05\x06".as_slice(), &[0; 18]].concat();
        std::fs::write(&pack, empty_zip).expect("a pack");
        assert_eq!(
            activate_server_resource_pack_v5(&config, "packzip").expect("a pack"),
            pack
        );
        assert_eq!(
            active_server_resource_pack_path(&config),
            Some(pack.clone())
        );
        std::fs::write(&pack, b"not a pack").expect("not a pack");
        assert!(activate_server_resource_pack_v5(&config, "packzip").is_err());
        assert!(activate_server_resource_pack_v5(&config, "legacy").is_err());
    }

    #[test]
    fn server_pack_cache_hit_requires_a_matching_hash_and_readable_archive() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            ..ClientConfig::default()
        };
        let bytes = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        let digest = sha1_hex(bytes);
        let path = server_resource_pack_cache_path(&config, &digest);
        std::fs::create_dir_all(path.parent().expect("cache parent")).expect("cache dir");
        std::fs::write(&path, bytes).expect("cache pack");
        assert_eq!(
            cached_server_resource_pack(&config, &digest)
                .expect("cache read")
                .as_deref(),
            Some(path.as_path())
        );
        activate_server_resource_pack(&config, &digest).expect("activate cache hit");
        assert_eq!(
            active_server_resource_pack_path(&config).as_deref(),
            Some(path.as_path())
        );

        // Java's `hash.length() == 40` still hashes an uppercase/malformed request's `legacy`
        // file, and deletes it when the lowercase digest cannot match.  This is the negative
        // control that prevents a malformed hash from silently reusing a different pack.
        let legacy = server_resource_pack_cache_path(&config, &"A".repeat(40));
        std::fs::write(&legacy, bytes).expect("legacy cache pack");
        assert!(cached_server_resource_pack(&config, &"A".repeat(40))
            .expect("malformed hash cache read")
            .is_none());
        assert!(
            !legacy.exists(),
            "a wrong strict-hash legacy cache is deleted"
        );
    }

    /// java18 `ResourcePackRepository.downloadResourcePack` looks at the cache only for a hash of
    /// 40 characters, so any other hash's pack is requested every time; `HttpUtil` then keeps the
    /// `legacy` file, without reading the body, when its length is the response's Content-Length,
    /// and downloads the pack again when it is not.
    #[test]
    fn a_hash_that_is_not_40_characters_is_requested_and_keeps_only_a_same_length_file() {
        // Empty archives whose comments make two of them the same length and one longer.
        let pack = |comment: &[u8]| {
            let mut zip = b"PK\x05\x06".to_vec();
            zip.extend_from_slice(&[0; 16]);
            zip.extend_from_slice(&(comment.len() as u16).to_le_bytes());
            zip.extend_from_slice(comment);
            zip
        };
        let cached = pack(b"cached");
        let same_length = pack(b"served");
        let longer = pack(b"served again");
        assert_eq!(cached.len(), same_length.len());

        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            ..ClientConfig::default()
        };
        let legacy = server_resource_pack_cache_path(&config, "");
        std::fs::create_dir_all(legacy.parent().expect("cache parent")).expect("cache dir");
        std::fs::write(&legacy, &cached).expect("legacy cache pack");
        assert!(
            cached_server_resource_pack(&config, "")
                .expect("cache check")
                .is_none(),
            "no cache hit without a request"
        );
        assert_eq!(std::fs::read(&legacy).expect("legacy"), cached);

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test runtime");
        for (served, kept) in [(&same_length, true), (&longer, false)] {
            let (outcome, request) = runtime.block_on(async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("listener");
                let address = listener.local_addr().expect("listener address");
                let server = tokio::spawn(answer_one_pack_request(listener, served.clone()));
                let url = format!("http://{address}/pack.zip");
                let headers = ServerResourcePackHeaders::default();
                let outcome = download_server_resource_pack(&config, &url, "", &headers).await;
                (outcome, server.await.expect("server task"))
            });
            assert!(
                request.starts_with("GET /pack.zip HTTP/1.1\r\n"),
                "{request}"
            );
            downloaded(outcome);
            let expected = if kept { &cached } else { served };
            assert_eq!(
                &std::fs::read(&legacy).expect("legacy"),
                expected,
                "kept: {kept}"
            );
        }
    }

    /// The download must have completed.
    fn downloaded(outcome: ServerPackDownload) {
        assert!(
            matches!(outcome, ServerPackDownload::Downloaded),
            "{outcome:?}"
        );
    }

    /// The download must have failed; its error.
    fn failed(outcome: ServerPackDownload) -> ClientError {
        match outcome {
            ServerPackDownload::Failed(error) => error,
            other => panic!("not a failure: {other:?}"),
        }
    }

    /// Answer one request on `listener` with `200 OK` and `body`, its length as the
    /// Content-Length, and return the request's head. The client may close before reading the
    /// body.
    async fn answer_one_pack_request(listener: tokio::net::TcpListener, body: Vec<u8>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (mut stream, _) = listener.accept().await.expect("request");
        let mut request = Vec::new();
        let mut chunk = [0; 512];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut chunk).await.expect("request bytes");
            assert!(read > 0, "request must have headers");
            request.extend_from_slice(&chunk[..read]);
        }
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.expect("headers");
        let _ = stream.write_all(&body).await;
        String::from_utf8_lossy(&request).into_owned()
    }

    /// java18 installs whatever it downloaded: the callback in
    /// `ResourcePackRepository.downloadResourcePack` (`:230-241`) checks no hash, which is
    /// compared only with a file already in the cache. So a 40-character hash that is not the
    /// pack's SHA-1, or one in uppercase (whose `legacy` file can never match), still gets its
    /// pack.
    #[test]
    fn a_downloaded_pack_is_installed_whatever_its_sha1() {
        const BODY: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            ..ClientConfig::default()
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test runtime");
        let another = "0123456789abcdef0123456789abcdef01234567".to_owned();
        let uppercase = sha1_hex(BODY).to_ascii_uppercase();
        for hash in [another, uppercase] {
            let outcome = runtime.block_on(async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("listener");
                let address = listener.local_addr().expect("listener address");
                let server = tokio::spawn(answer_one_pack_request(listener, BODY.to_vec()));
                let url = format!("http://{address}/pack.zip");
                let headers = ServerResourcePackHeaders::default();
                let outcome = download_server_resource_pack(&config, &url, &hash, &headers).await;
                server.await.expect("server task");
                outcome
            });
            downloaded(outcome);
            let path = server_resource_pack_cache_path(&config, &hash);
            assert_eq!(std::fs::read(&path).expect("pack"), BODY, "{hash}");
        }
    }

    #[test]
    fn level_server_pack_resolves_under_saves_and_activates_without_copying() {
        // java: `handleResourcePack`'s `new File(new File(mcDataDir, "saves"), s2)` branch.
        const EMPTY_ZIP: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            ..ClientConfig::default()
        };
        let url = "level://world/resources.zip";
        let path = level_resource_pack_path(&config, url).expect("level URL");
        std::fs::create_dir_all(path.parent().expect("save parent")).expect("save directory");
        std::fs::write(&path, EMPTY_ZIP).expect("local pack");

        assert_eq!(
            activate_level_resource_pack(&config, url).expect("activate local pack"),
            path
        );
        assert_eq!(
            active_server_resource_pack_path(&config).as_deref(),
            Some(path.as_path())
        );
        assert!(
            !server_resource_pack_cache_path(&config, "legacy").exists(),
            "level:// must use the save file directly, not the remote cache"
        );
        assert!(clear_active_server_resource_pack(&config));
        assert!(active_server_resource_pack_path(&config).is_none());

        // The URL branch is Java's literal prefix test; malformed marker-safe children are not
        // allowed to turn into a different active file.
        assert!(level_resource_pack_path(&config, "LEVEL://world/resources.zip").is_none());
        assert!(level_resource_pack_path(&config, "level://world/line\nfeed.zip").is_none());
    }

    /// A 1.7.10 session's packs are kept by size: the newest that fit, however many.
    #[test]
    fn old_server_packs_are_deleted_until_the_folder_is_small_enough() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            ..ClientConfig::default()
        };
        let cache = server_resource_pack_dir(&config);
        std::fs::create_dir_all(&cache).expect("cache dir");
        let start = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        for index in 0..12u32 {
            let file = std::fs::File::create(cache.join(format!("pack{index}zip"))).expect("file");
            file.set_len(100).expect("100 bytes");
            file.set_modified(start + Duration::from_secs(u64::from(index)))
                .expect("time");
        }
        let left = || -> Vec<bool> {
            (0..12)
                .map(|index| cache.join(format!("pack{index}zip")).is_file())
                .collect()
        };
        delete_old_server_resource_packs(&config, usize::MAX, 1200);
        assert_eq!(left(), [true; 12], "they fit");
        delete_old_server_resource_packs(&config, usize::MAX, 350);
        let newest_three = (0..12).map(|index| index >= 9).collect::<Vec<_>>();
        assert_eq!(left(), newest_three);
    }

    #[test]
    fn server_pack_cache_prune_keeps_ten_entries_and_never_deletes_the_active_marker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            ..ClientConfig::default()
        };
        let cache = server_resource_pack_dir(&config);
        std::fs::create_dir_all(&cache).expect("cache dir");
        for index in 0..12 {
            std::fs::write(cache.join(format!("pack-{index}")), [index as u8])
                .expect("cache entry");
        }
        std::fs::write(cache.join(SERVER_RESOURCE_PACK_ACTIVE_MARKER), b"legacy")
            .expect("active marker");
        prune_server_resource_pack_cache(&config);
        let files = std::fs::read_dir(&cache)
            .expect("cache dir read")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .collect::<Vec<_>>();
        assert!(
            files.len() <= SERVER_RESOURCE_PACK_CACHE_LIMIT + 1,
            "ten cache files plus the marker are retained: {files:?}"
        );
        assert!(cache.join(SERVER_RESOURCE_PACK_ACTIVE_MARKER).is_file());
    }

    #[test]
    fn server_pack_download_validates_zip_hash_and_identity_headers() {
        const BODY: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test runtime");
        runtime.block_on(async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("listener");
            let address = listener.local_addr().expect("listener address");
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.expect("request");
                let mut request = Vec::new();
                let mut request_chunk = [0; 512];
                loop {
                    let read = stream
                        .read(&mut request_chunk)
                        .await
                        .expect("request bytes");
                    assert!(read > 0, "request must have headers");
                    request.extend_from_slice(&request_chunk[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&request);
                assert!(request.starts_with("GET /pack.zip?from=test HTTP/1.1\r\n"));
                // HTTP field names are case-insensitive; hyper lowercases them on the wire even
                // though the request builder receives the Java-shaped spellings.
                let request_lower = request.to_ascii_lowercase();
                assert!(request_lower.contains("host: 127.0.0.1:"));
                assert!(request_lower.contains("x-minecraft-username: oomf\r\n"));
                assert!(request_lower.contains("x-minecraft-uuid: 0123456789abcdef\r\n"));
                // Java's own `HttpURLConnection` defaults, and nothing
                // that names this client to the pack's host.
                assert!(
                    request_lower.contains("user-agent: java/1.8.0_51\r\n"),
                    "{request}"
                );
                assert!(
                    request_lower.contains(
                        "accept: text/html, image/gif, image/jpeg, *; q=.2, */*; q=.2\r\n"
                    ),
                    "{request}"
                );
                assert!(!request_lower.contains("mc-rs"), "{request}");

                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    BODY.len()
                );
                stream
                    .write_all(response.as_bytes())
                    .await
                    .expect("response headers");
                stream.write_all(BODY).await.expect("response body");
            });

            let dir = tempfile::tempdir().expect("tempdir");
            let config = ClientConfig {
                game_dir: dir.path().to_path_buf(),
                ..ClientConfig::default()
            };
            let hash = "b04f3ee8f5e43fa3b162981b50bb72fe1acabb33";
            let headers = ServerResourcePackHeaders {
                username: Some("oomf".to_owned()),
                uuid: Some("0123456789abcdef".to_owned()),
                version: GameVersion::V1_8_9,
            };
            let outcome = download_server_resource_pack(
                &config,
                &format!("http://{address}/pack.zip?from=test"),
                hash,
                &headers,
            )
            .await;
            server.await.expect("server task");
            downloaded(outcome);
            let path = server_resource_pack_cache_path(&config, hash);
            assert_eq!(std::fs::read(path).expect("cached body").as_slice(), BODY);
        });
    }

    /// `X-Minecraft-Version` names the version the session plays: "1.8.9" (java18
    /// `Minecraft.getSessionInfo`) or "1.7.10" (java17 `ResourcePackRepository.func_148528_a`).
    #[test]
    fn server_pack_download_names_the_sessions_version() {
        const BODY: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        const HASH: &str = "b04f3ee8f5e43fa3b162981b50bb72fe1acabb33";
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test runtime");
        for version in GameVersion::ALL {
            let request = runtime.block_on(async {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};

                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("listener");
                let address = listener.local_addr().expect("listener address");
                let server = tokio::spawn(async move {
                    let (mut stream, _) = listener.accept().await.expect("request");
                    let mut request = Vec::new();
                    let mut chunk = [0; 512];
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        let read = stream.read(&mut chunk).await.expect("request bytes");
                        assert!(read > 0, "request must have headers");
                        request.extend_from_slice(&chunk[..read]);
                    }
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        BODY.len()
                    );
                    stream
                        .write_all(response.as_bytes())
                        .await
                        .expect("headers");
                    stream.write_all(BODY).await.expect("body");
                    String::from_utf8_lossy(&request).to_ascii_lowercase()
                });
                let dir = tempfile::tempdir().expect("tempdir");
                let config = ClientConfig {
                    game_dir: dir.path().to_path_buf(),
                    ..ClientConfig::default()
                };
                let headers = ServerResourcePackHeaders {
                    version,
                    ..ServerResourcePackHeaders::default()
                };
                let url = format!("http://{address}/pack.zip");
                downloaded(download_server_resource_pack(&config, &url, HASH, &headers).await);
                server.await.expect("server task")
            });
            let expected = format!("x-minecraft-version: {version}\r\n");
            assert!(request.contains(&expected), "{request}");
            assert_eq!(request.matches("x-minecraft-version").count(), 1);
        }
    }

    #[test]
    fn server_pack_download_follows_relative_redirects_and_keeps_request_identity() {
        const BODY: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test runtime");
        runtime.block_on(async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("listener");
            let address = listener.local_addr().expect("listener address");
            let server = tokio::spawn(async move {
                for (index, expected_path) in [
                    (0, "/packs/start.zip?old=1"),
                    (1, "/packs/final.zip?new=2"),
                ] {
                    let (mut stream, _) = listener.accept().await.expect("request");
                    let mut request = Vec::new();
                    let mut request_chunk = [0; 512];
                    loop {
                        let read = stream
                            .read(&mut request_chunk)
                            .await
                            .expect("request bytes");
                        assert!(read > 0, "request must have headers");
                        request.extend_from_slice(&request_chunk[..read]);
                        if request.windows(4).any(|window| window == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let request = String::from_utf8_lossy(&request);
                    assert!(
                        request.starts_with(&format!("GET {expected_path} HTTP/1.1\r\n")),
                        "unexpected request: {request}"
                    );
                    let request_lower = request.to_ascii_lowercase();
                    assert!(request_lower.contains("x-minecraft-username: oomf\r\n"));
                    assert!(request_lower.contains("x-minecraft-uuid: 0123456789abcdef\r\n"));

                    if index == 0 {
                        // The base URL is `/packs/start.zip`; this resolves to `/packs/final.zip`.
                        stream
                            .write_all(
                                b"HTTP/1.1 302 Found\r\nLocation: final.zip?new=2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await
                            .expect("redirect response");
                    } else {
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            BODY.len()
                        );
                        stream
                            .write_all(response.as_bytes())
                            .await
                            .expect("response headers");
                        stream.write_all(BODY).await.expect("response body");
                    }
                }
            });

            let dir = tempfile::tempdir().expect("tempdir");
            let config = ClientConfig {
                game_dir: dir.path().to_path_buf(),
                ..ClientConfig::default()
            };
            let hash = sha1_hex(BODY);
            let headers = ServerResourcePackHeaders {
                username: Some("oomf".to_owned()),
                uuid: Some("0123456789abcdef".to_owned()),
                version: GameVersion::V1_8_9,
            };
            let outcome = download_server_resource_pack(
                &config,
                &format!("http://{address}/packs/start.zip?old=1"),
                &hash,
                &headers,
            )
            .await;
            server.await.expect("server task");
            downloaded(outcome);
            let path = server_resource_pack_cache_path(&config, &hash);
            assert_eq!(std::fs::read(path).expect("cached body").as_slice(), BODY);
        });
    }

    #[test]
    fn server_pack_http_parser_rejects_bad_hosts_and_decodes_chunked_bodies() {
        let ipv6 = parse_server_resource_pack_url("http://[::1]:25565/pack.zip")
            .expect("bracketed IPv6 URL");
        assert_eq!(ipv6.host_header, "[::1]:25565");
        assert_eq!(ipv6.path, "/pack.zip");
        assert!(parse_server_resource_pack_url("http://::1/pack.zip").is_err());
        assert!(parse_server_resource_pack_url("http://host:not-a-port/pack.zip").is_err());
        assert!(parse_server_resource_pack_url("http://host/pack zip").is_err());
        assert_eq!(
            decode_chunked_body(b"4\r\nPK\x05\x06\r\n0\r\n\r\n").expect("chunked body"),
            b"PK\x05\x06"
        );
        assert_eq!(
            decode_chunked_body(b"4\r\nPK\x05\x06\r\n0\r\nETag: test\r\n\r\n")
                .expect("chunked body with trailers"),
            b"PK\x05\x06"
        );
        assert!(decode_chunked_body(b"4\r\nPK\x05").is_err());
    }

    /// java: `new URL` drops the characters at or below a space from both ends of the spec, and
    /// the user info before a single `@` names no host; anything else stays as strict as before.
    #[test]
    fn a_pack_url_is_read_without_the_whitespace_around_it_or_its_user_info() {
        for (url, host_header, path) in [
            (
                " \thttp://host.invalid/pack.zip\r\n",
                "host.invalid",
                "/pack.zip",
            ),
            (
                "http://host.invalid/pack.zip\0",
                "host.invalid",
                "/pack.zip",
            ),
            (
                "http://someone:secret@host.invalid:8080/pack.zip?v=1",
                "host.invalid:8080",
                "/pack.zip?v=1",
            ),
            ("http://@host.invalid/pack.zip", "host.invalid", "/pack.zip"),
            (
                "http://someone@[::1]:8080/pack.zip",
                "[::1]:8080",
                "/pack.zip",
            ),
        ] {
            let parsed = parse_server_resource_pack_url(url).expect("an http URL");
            assert_eq!(
                (parsed.host_header.as_str(), parsed.path.as_str()),
                (host_header, path),
                "{url:?}"
            );
        }
        // java: two `@`, or nothing after the `@`, leave the URL an empty host; a no-break
        // space is above `' '` and stays, so the spec names no protocol.
        for url in [
            "http://a@b@host.invalid/pack.zip",
            "http://someone@/pack.zip",
            "\u{a0}http://host.invalid/pack.zip",
            "http://host.invalid/pack zip",
        ] {
            assert!(parse_server_resource_pack_url(url).is_err(), "{url:?}");
        }
    }

    /// java: `HttpURLConnection` asks the host after the user info for the URL's path, names only
    /// that host and port in `Host` and sends no `Authorization`; whitespace around the URL is
    /// not part of it. Vanilla 1.8.9's own `HttpUtil` sent this same request line and `Host`.
    #[test]
    fn a_pack_url_with_user_info_or_whitespace_around_it_is_requested_without_them() {
        const BODY: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test runtime");
        let forms: [fn(&str) -> String; 2] = [
            |address| format!("http://someone:secret@{address}/pack.zip"),
            |address| format!(" \thttp://{address}/pack.zip \r\n"),
        ];
        for form in forms {
            let dir = tempfile::tempdir().expect("tempdir");
            let config = ClientConfig {
                game_dir: dir.path().to_path_buf(),
                ..ClientConfig::default()
            };
            let (request, address) = runtime.block_on(async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("listener");
                let address = listener.local_addr().expect("listener address");
                let server = tokio::spawn(answer_one_pack_request(listener, BODY.to_vec()));
                let url = form(&address.to_string());
                let headers = ServerResourcePackHeaders::default();
                // Before the server is awaited: a download that made no request leaves it waiting.
                downloaded(download_server_resource_pack(&config, &url, "", &headers).await);
                (server.await.expect("server task"), address)
            });
            assert!(
                request.starts_with("GET /pack.zip HTTP/1.1\r\n"),
                "{request}"
            );
            let request = request.to_ascii_lowercase();
            assert!(
                request.contains(&format!("host: {address}\r\n")),
                "{request}"
            );
            assert!(!request.contains("authorization"), "{request}");
            assert!(!request.contains("someone"), "{request}");
            let path = server_resource_pack_cache_path(&config, "");
            assert_eq!(std::fs::read(path).expect("pack"), BODY);
        }
    }

    /// java: `HttpUtil` sets no time limit and Java's `HttpURLConnection` has none by default (its
    /// connect and read timeouts are 0, "infinite"), so a pack that keeps arriving is read to its
    /// end however long that takes. This client gives up only when nothing arrives for its idle
    /// limit (a stalled server, where vanilla waits forever).
    #[test]
    fn a_slow_pack_is_read_to_its_end_and_only_a_stalled_one_gives_up() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const BODY: &[u8] = b"0123456789abcdefghijklmn";
        let limit = Duration::from_secs(2);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test runtime");
        for stalls in [false, true] {
            let dir = tempfile::tempdir().expect("tempdir");
            let config = ClientConfig {
                game_dir: dir.path().to_path_buf(),
                ..ClientConfig::default()
            };
            let (outcome, took) = runtime.block_on(async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("listener");
                let address = listener.local_addr().expect("listener address");
                // Two bytes every 250 ms, three seconds in all; or two bytes, then nothing.
                tokio::spawn(async move {
                    let (mut stream, _) = listener.accept().await.expect("request");
                    let mut request = Vec::new();
                    let mut chunk = [0; 512];
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        let read = stream.read(&mut chunk).await.expect("request bytes");
                        assert!(read > 0, "request must have headers");
                        request.extend_from_slice(&chunk[..read]);
                    }
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        BODY.len()
                    );
                    stream.write_all(head.as_bytes()).await.expect("headers");
                    for (index, piece) in BODY.chunks(2).enumerate() {
                        if stalls && index == 1 {
                            std::future::pending::<()>().await;
                        }
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        stream.write_all(piece).await.expect("a piece");
                        stream.flush().await.expect("a piece sent");
                    }
                });
                let url = format!("http://{address}/pack.zip");
                let headers = ServerResourcePackHeaders::default();
                let started = std::time::Instant::now();
                let download = download_server_resource_pack_with_idle_limit(
                    &config,
                    &url,
                    PackFile::Hash(""),
                    &headers,
                    None,
                    limit,
                );
                let outcome = tokio::time::timeout(limit * 5, download)
                    .await
                    .expect("the idle limit ends a stalled download");
                (outcome, started.elapsed())
            });
            if stalls {
                failed(outcome);
                assert!(took >= limit, "{took:?}");
            } else {
                downloaded(outcome);
                assert!(
                    took > limit,
                    "the pack took longer than the limit: {took:?}"
                );
                let path = server_resource_pack_cache_path(&config, "");
                assert_eq!(std::fs::read(path).expect("pack"), BODY);
            }
        }
    }

    #[test]
    fn server_pack_socks_proxy_receives_remote_dns_connect_request() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test runtime");
        runtime.block_on(async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("SOCKS listener");
            let proxy_address = listener.local_addr().expect("SOCKS address");
            let proxy = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.expect("proxy connection");
                let mut greeting = [0u8; 2];
                stream.read_exact(&mut greeting).await.expect("greeting");
                assert_eq!(greeting[0], 5);
                let mut methods = vec![0u8; usize::from(greeting[1])];
                stream.read_exact(&mut methods).await.expect("methods");
                assert!(methods.contains(&0), "proxy must offer no-auth SOCKS");
                stream.write_all(&[5, 0]).await.expect("method reply");

                let mut request = [0u8; 4];
                stream
                    .read_exact(&mut request)
                    .await
                    .expect("connect header");
                assert_eq!(&request[..3], &[5, 1, 0]);
                assert_eq!(request[3], 3, "socks5h must send the hostname to the proxy");
                let mut length = [0u8; 1];
                stream
                    .read_exact(&mut length)
                    .await
                    .expect("hostname length");
                let mut hostname = vec![0u8; usize::from(length[0])];
                stream.read_exact(&mut hostname).await.expect("hostname");
                assert_eq!(hostname, b"target.invalid");
                let mut port = [0u8; 2];
                stream
                    .read_exact(&mut port)
                    .await
                    .expect("destination port");
                assert_eq!(u16::from_be_bytes(port), 80);
                stream
                    .write_all(&[5, 1, 0, 1, 0, 0, 0, 0, 0, 0])
                    .await
                    .expect("failure reply");
            });

            let dir = tempfile::tempdir().expect("game dir");
            let config = ClientConfig {
                game_dir: dir.path().to_path_buf(),
                ..ClientConfig::default()
            };
            let socks = mc_auth::SocksProxy::new(
                proxy_address.ip().to_string(),
                proxy_address.port(),
                None,
                None,
            )
            .expect("proxy");
            let error = download_server_resource_pack_with_proxy(
                &config,
                "http://target.invalid/pack.zip",
                "legacy",
                &ServerResourcePackHeaders::default(),
                Some(&socks),
            )
            .await;
            // The test proxy deliberately rejects the destination: no response.
            let error = failed(error);
            proxy.await.expect("proxy task");
            assert!(error.to_string().contains("I/O") || error.to_string().contains("connection"));
            assert!(!server_resource_pack_dir(&config).exists());
        });
    }

    #[test]
    fn server_pack_redirect_resolution_validates_https_and_reference_forms() {
        let base = parse_server_resource_pack_url("http://example.invalid:8080/dir/pack.zip?old=1")
            .expect("base URL");
        for (location, expected) in [
            ("http://cdn.invalid/new.zip", "http://cdn.invalid/new.zip"),
            ("HTTP://cdn.invalid/new.zip", "http://cdn.invalid/new.zip"),
            ("//cdn.invalid/new.zip", "http://cdn.invalid/new.zip"),
            ("/root.zip#ignored", "http://example.invalid:8080/root.zip"),
            ("?new=2", "http://example.invalid:8080/dir/pack.zip?new=2"),
            ("../other.zip", "http://example.invalid:8080/other.zip"),
            ("", "http://example.invalid:8080/dir/pack.zip?old=1"),
        ] {
            assert_eq!(
                resolve_server_resource_pack_redirect(&base, location).expect("redirect"),
                Redirect::Follow(expected.to_owned()),
                "Location {location:?}"
            );
        }
        // java: `HttpURLConnection.followRedirect` follows no change of protocol; the redirect
        // is then the response itself.
        for location in [
            "https://cdn.invalid/new.zip",
            "ftp://cdn.invalid/new.zip",
            "file:///pack.zip",
            "mailto:someone@example.invalid",
        ] {
            assert_eq!(
                resolve_server_resource_pack_redirect(&base, location).expect("redirect"),
                Redirect::Stay,
                "Location {location:?}"
            );
        }
        // java: an unknown protocol or a malformed URL throws.
        for location in [
            "javascript:alert(1)",
            "http://bad host/pack.zip",
            "http:/no-host.zip",
        ] {
            assert!(
                resolve_server_resource_pack_redirect(&base, location).is_err(),
                "Location {location:?}"
            );
        }

        let https = parse_server_resource_pack_url("HTTPS://example.invalid/pack.zip")
            .expect("valid HTTPS URL shape");
        assert_eq!(https.scheme, "https");
    }

    #[test]
    fn server_pack_https_uses_tls_instead_of_plaintext_and_does_not_cache_on_failure() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test runtime");
        runtime.block_on(async {
            let dir = tempfile::tempdir().expect("tempdir");
            let config = ClientConfig {
                game_dir: dir.path().to_path_buf(),
                ..ClientConfig::default()
            };
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("TLS listener");
            let address = listener.local_addr().expect("TLS listener address");
            let server = tokio::spawn(async move {
                use tokio::io::AsyncReadExt;
                let (mut stream, _) = listener.accept().await.expect("TLS connection");
                let mut first = [0u8; 3];
                stream.read_exact(&mut first).await.expect("TLS record");
                assert_eq!(first[0], 0x16, "HTTPS must begin a TLS handshake");
                assert_eq!(first[1], 0x03, "HTTPS must use a TLS record version");
            });
            let error = download_server_resource_pack(
                &config,
                &format!("https://{address}/pack.zip"),
                "legacy",
                &ServerResourcePackHeaders::default(),
            )
            .await;
            // The plain loopback listener is not a TLS server: no response.
            let error = failed(error);
            server.await.expect("TLS probe");
            assert!(!error.to_string().is_empty());
            assert!(
                !server_resource_pack_dir(&config).exists(),
                "unsupported HTTPS must not create a cache directory"
            );
        });
    }

    #[test]
    fn default_pack_ui_joins_object_metadata_with_the_exact_missing_texture_fallback() {
        let dir = tempfile::tempdir().expect("tempdir");
        let assets = dir.path().join("assets");
        let indexes = assets.join("indexes");
        let hash = "aa00000000000000000000000000000000000000";
        let object = assets.join("objects").join("aa").join(hash);
        std::fs::create_dir_all(&indexes).expect("indexes");
        std::fs::create_dir_all(object.parent().expect("object parent")).expect("objects");
        let metadata = br#"{"pack":{"pack_format":1,"description":"Built in"}}"#;
        std::fs::write(&object, metadata).expect("metadata object");
        std::fs::write(
            indexes.join("test.json"),
            format!(
                r#"{{"objects":{{"pack.mcmeta":{{"hash":"{hash}","size":{}}}}}}}"#,
                metadata.len()
            ),
        )
        .expect("index");
        let config = ClientConfig {
            assets_dir: assets,
            asset_index: "test".to_owned(),
            version_jar: None,
            ..ClientConfig::default()
        };

        let loaded = load_default_resource_pack_ui(&config);
        assert_eq!(loaded.description, "Built in\u{a7}r");
        assert_eq!(loaded.pack_format, Some(1));
        let icon = loaded.icon.expect("default always has an image");
        assert_eq!((icon.width, icon.height), (16, 16));
        assert_eq!(&icon.rgba[..4], &[0xF8, 0x00, 0xF8, 0xFF]);
        assert_eq!(&icon.rgba[8 * 4..8 * 4 + 4], &[0x00, 0x00, 0x00, 0xFF]);
        assert_eq!(
            &icon.rgba[(8 * 16 * 4)..(8 * 16 * 4 + 4)],
            &[0x00, 0x00, 0x00, 0xFF]
        );

        let missing_metadata = load_default_resource_pack_ui(&ClientConfig {
            assets_dir: config.assets_dir.clone(),
            asset_index: "missing".to_owned(),
            version_jar: None,
            ..ClientConfig::default()
        });
        assert_eq!(
            missing_metadata.description,
            "\u{a7}cMissing pack.mcmeta :("
        );
    }

    #[test]
    fn the_real_default_pack_png_is_decoded_from_the_version_jar_root() {
        let Some(config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        let loaded = load_default_resource_pack_ui(&config);
        let icon = loaded.icon.as_ref().expect("default icon");
        assert!(!loaded.description.is_empty());
        assert!(icon.width > 0 && icon.height > 0);
        assert_eq!(
            icon.rgba.len(),
            (icon.width * icon.height * 4) as usize,
            "the root pack.png must decode to a complete RGBA image"
        );
        assert_ne!(
            icon,
            &missing_pack_icon(),
            "the discovered 1.8.9 jar carries a real root pack.png"
        );

        let jar = config.version_jar.as_deref().expect("discovered jar");
        let same_root_icon = decode_pack_icon(&read_zip_pack_icon(jar).expect("zip root pack.png"))
            .expect("zip root pack.png must decode");
        assert_eq!(
            &same_root_icon, icon,
            "user zip packs and the default jar must share the bounded root-entry decoder"
        );
    }

    /// The screen glue: a new message forces a redraw, a repeated one respects the throttle.
    #[test]
    fn progress_reports_drive_the_loading_screen() {
        let mut screen = LoadingScreen::new();
        assert!(report_to_screen(&mut screen, "Loading language", 10, 1_000));
        assert_eq!(screen.message, "Loading language");
        assert_eq!(screen.progress, 10);
        assert!(!report_to_screen(
            &mut screen,
            "Loading language",
            12,
            1_010
        ));
        assert!(
            report_to_screen(&mut screen, "Baking block models", 20, 1_020),
            "a stage change must redraw immediately"
        );
    }

    /// The language stack must be `en_US` underneath the selected language, so an untranslated
    /// key falls back per key rather than showing the raw key.
    #[test]
    fn a_non_english_language_keeps_english_underneath() {
        let Some(config) = config() else {
            eprintln!("skip: no vanilla jar in this checkout");
            return;
        };
        let settings = GameSettings {
            language: "de_DE".to_owned(),
            ..GameSettings::default()
        };
        let mut resources = ResourceManager::new();
        for pack in build_pack_stack(&config, &settings) {
            resources.push_pack(pack);
        }
        let de = load_language(&resources, &settings);
        assert_eq!(de.code(), "de_DE");
        assert_ne!(
            de.tr("menu.multiplayer"),
            "menu.multiplayer",
            "a real translation must be present"
        );
        assert!(
            resources.contains(&ResourceLocation::minecraft("lang/de_DE.lang")),
            "the German lang file must exist in the stack this test is about"
        );
    }

    #[test]
    fn an_unknown_language_uses_the_advertised_english_descriptor() {
        let temp = tempfile::tempdir().expect("tempdir");
        let lang_dir = temp.path().join("assets/minecraft/lang");
        std::fs::create_dir_all(&lang_dir).expect("language directory");
        std::fs::write(
            temp.path().join("pack.mcmeta"),
            br#"{"pack":{"pack_format":1,"description":"test"},"language":{"en_US":{"region":"United States","name":"English","bidirectional":true}}}"#,
        )
        .expect("metadata");
        std::fs::write(lang_dir.join("en_US.lang"), "probe=English\n").expect("english lang");
        std::fs::write(lang_dir.join("unknown.lang"), "probe=Unknown\n").expect("unknown lang");

        let mut resources = ResourceManager::new();
        resources.push_pack(Box::new(
            FolderResourcePack::open(temp.path()).expect("open described pack"),
        ));
        let settings = GameSettings {
            language: "unknown".to_owned(),
            ..GameSettings::default()
        };

        let language = load_language(&resources, &settings);
        assert_eq!(language.code(), mc_assets::DEFAULT_LANGUAGE);
        // Java still loads the raw selected file; only the current descriptor falls back.
        assert_eq!(language.tr("probe"), "Unknown");
        let descriptor = resources
            .language_descriptors()
            .into_iter()
            .find(|language| language.code == mc_assets::DEFAULT_LANGUAGE)
            .expect("advertised en_US descriptor");
        assert!(descriptor.bidirectional);
    }
}
