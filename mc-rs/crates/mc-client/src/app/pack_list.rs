//! The Resource Packs screen's rows, read off the game thread and kept between visits.
//!
//! java: `GuiScreenResourcePacks.initGui` runs `ResourcePackRepository.updateRepositoryEntriesAll`
//! on the game thread each time the screen opens. It lists the pack folder, keeps every entry it
//! read before (entries are equal by name, folder-or-zip and modification time) and, for each new
//! one, opens the pack, parses `pack.mcmeta` and decodes `pack.png` (`Entry.updateResourcePack`).
//! This client used to read every pack on every visit (each zip three times, each icon twice),
//! on the game thread: with 150 packs the screen took one frame of 1.3 s to open.
//!
//! Here the two pack folders are listed on the game thread, rows are kept by path, kind, size
//! and modification time (a folder pack by its `pack.mcmeta` and `pack.png`, the files its row is
//! read from, whose edits leave the folder's own time alone), and every new or changed pack is
//! read on worker threads, each opened once. The screen opens on the frame every
//! row is known; icons are decoded on the workers and uploaded a few per frame, the default
//! pack's icon standing in until a pack's own arrives (the image vanilla shows for a pack that
//! has none). A row is exactly what [`assets::load_user_resource_pack_ui`] reads.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::SystemTime;

use mc_ui::screens::options::packs::PackEntry;
use mc_ui::widget::draw::UiTexture;

use crate::app::assets::{self, PackIconImage};
use crate::app::config::ClientConfig;

/// Icons wider or taller than this are kept, and uploaded, box-filtered down by a whole factor to
/// fit it. A row draws its icon 32 GUI pixels square, a few hundred screen pixels at most, while
/// a 2048-pixel `pack.png` is 16 MiB on the GPU and a long upload for one frame.
pub(crate) const MAX_ICON_SIDE: u32 = 256;

/// Icons uploaded in one frame at most; the rest follow in the next frames.
pub(crate) const ICON_UPLOADS_PER_FRAME: usize = 16;

/// Decoded icons kept in memory, so a resource reload (which empties the GUI's textures) does not
/// make the next visit read them again. Past this, an uploaded icon's pixels are let go and read
/// again when the GUI no longer holds it.
const RETAINED_ICON_BYTES: usize = 48 * 1024 * 1024;

/// The GUI texture key of a pack's `pack.png`.
pub(crate) fn resource_pack_icon_key(name: &str) -> UiTexture {
    UiTexture::Resource(mc_assets::ResourceLocation::minecraft(format!(
        "resourcepacks/{name}/icon"
    )))
}

/// The GUI texture key of the built-in pack's image.
pub(crate) fn default_resource_pack_icon_key() -> UiTexture {
    UiTexture::Resource(mc_assets::ResourceLocation::minecraft(
        "resourcepacks/default/icon",
    ))
}

/// A file's size and modification time.
type FileStamp = (u64, Option<SystemTime>);

/// What a listed entry looked like: a file's size and time, or a folder's `pack.mcmeta` and
/// `pack.png` (the only files its row is read from).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stamp {
    File(Option<FileStamp>),
    Folder([Option<FileStamp>; 2]),
}

/// One entry of the pack folders, as listed.
#[derive(Debug, Clone)]
struct Listed {
    name: String,
    path: PathBuf,
    stamp: Stamp,
}

/// A pack's row as the screen shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    description: String,
    pack_format: Option<i64>,
}

#[derive(Debug, Clone)]
enum Icon {
    /// No usable `pack.png`: the row shows the default pack's icon, vanilla's substitution.
    Missing,
    /// Being read or decoded.
    Pending,
    /// Decoded, and box-filtered when large.
    Ready(Arc<PackIconImage>),
    /// Uploaded, then let go to bound memory: read again when the GUI no longer holds it.
    Dropped,
}

#[derive(Debug)]
struct Known {
    name: String,
    stamp: Stamp,
    /// `None`: vanilla's repository omits it (not a pack, unreadable, or malformed metadata).
    row: Option<Row>,
    icon: Icon,
}

/// The built-in row: its description and image, and the two files they come from.
#[derive(Debug, Clone)]
struct DefaultRow {
    stamp: [Option<FileStamp>; 2],
    description: String,
    icon: Arc<PackIconImage>,
}

/// What the workers send back.
enum Done {
    /// Every row a scan read (a `None` row is a pack vanilla omits), and the built-in row when
    /// the scan read it. `bool`: whether an icon follows.
    Rows {
        scan: u64,
        rows: Vec<(PathBuf, Stamp, Option<Row>, bool)>,
        default: Option<DefaultRow>,
    },
    /// One pack's icon, or `None` when it would not decode.
    Icon {
        path: PathBuf,
        stamp: Stamp,
        icon: Option<PackIconImage>,
    },
}

/// The pack folders' rows and icons, kept between visits to the Resource Packs screen.
pub(crate) struct PackList {
    known: HashMap<PathBuf, Known>,
    /// The last listing's packs, in folder-precedence order (paths only).
    listed: Vec<PathBuf>,
    by_name: HashMap<String, PathBuf>,
    default: Option<DefaultRow>,
    /// The scan a screen is waiting for, while its rows are being read, and when it started.
    scanning: Option<u64>,
    scan_started: Option<std::time::Instant>,
    scans: u64,
    worker: Option<std::thread::JoinHandle<()>>,
    retained: usize,
    /// Packs whose icon changed after the GUI got it: their GUI texture is out of date.
    stale: HashSet<String>,
    sender: mpsc::Sender<Done>,
    receiver: mpsc::Receiver<Done>,
    /// How many packs the workers opened, for tests of what is read again.
    reads: Arc<AtomicUsize>,
}

impl std::fmt::Debug for PackList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackList")
            .field("known", &self.known.len())
            .field("scanning", &self.scanning)
            .field("retained", &self.retained)
            .finish_non_exhaustive()
    }
}

impl Default for PackList {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            known: HashMap::new(),
            listed: Vec::new(),
            by_name: HashMap::new(),
            default: None,
            scanning: None,
            scan_started: None,
            scans: 0,
            worker: None,
            retained: 0,
            stale: HashSet::new(),
            sender,
            receiver,
            reads: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl PackList {
    /// List the pack folders and start reading every pack that is new or changed since it was
    /// read, and every icon the GUI no longer holds (`resident` answers for a pack name).
    ///
    /// Returns whether every row is known now, so the screen can open at once; otherwise
    /// [`PackList::rows_ready`] turns true on the [`PackList::poll`] that brings the rows in.
    /// The listing itself is the only file work on the calling thread.
    pub(crate) fn refresh(
        &mut self,
        config: &ClientConfig,
        resident: impl Fn(&str) -> bool,
    ) -> bool {
        self.poll();
        if self.scanning.is_some() {
            return false;
        }
        let listed = list(config);
        let present: HashSet<&Path> = listed.iter().map(|entry| entry.path.as_path()).collect();
        let mut released = 0;
        self.known.retain(|path, known| {
            let keep = present.contains(path.as_path());
            if !keep {
                released += retained_bytes(&known.icon);
            }
            keep
        });
        self.retained -= released;

        let mut rows = Vec::new();
        let mut icons = Vec::new();
        for entry in &listed {
            match self.known.get_mut(&entry.path) {
                Some(known) if known.stamp == entry.stamp && known.name == entry.name => {
                    if known.row.is_some()
                        && matches!(known.icon, Icon::Dropped)
                        && !resident(&entry.name)
                    {
                        known.icon = Icon::Pending;
                        icons.push((entry.path.clone(), entry.stamp.clone()));
                    }
                }
                _ => rows.push(entry.clone()),
            }
        }
        self.by_name = listed
            .iter()
            .map(|entry| (entry.name.clone(), entry.path.clone()))
            .collect();
        self.listed = listed.iter().map(|entry| entry.path.clone()).collect();
        // Rows not read yet keep their name for when they arrive.
        for entry in &rows {
            let replaced = self.known.insert(
                entry.path.clone(),
                Known {
                    name: entry.name.clone(),
                    stamp: entry.stamp.clone(),
                    row: None,
                    icon: Icon::Pending,
                },
            );
            if let Some(replaced) = replaced {
                self.retained -= retained_bytes(&replaced.icon);
            }
        }
        let default_stamp = default_stamp(config);
        let default_needed = self
            .default
            .as_ref()
            .is_none_or(|default| default.stamp != default_stamp);
        let ready = rows.is_empty() && !default_needed;
        if ready && icons.is_empty() {
            return true;
        }
        self.scans += 1;
        let scan = self.scans;
        if !ready {
            self.scanning = Some(scan);
            self.scan_started = Some(std::time::Instant::now());
        }
        let job = Job {
            scan,
            rows,
            icons,
            default: default_needed.then(|| (config.clone(), default_stamp)),
            sender: self.sender.clone(),
            reads: Arc::clone(&self.reads),
        };
        let spawned = std::thread::Builder::new()
            .name("pack-list".to_owned())
            .spawn(move || job.run());
        match spawned {
            Ok(handle) => self.worker = Some(handle),
            Err(error) => {
                tracing::warn!(%error, "no thread for the pack list; the screen waits for nothing");
                self.scanning = None;
            }
        }
        ready
    }

    /// Take in what the workers finished. Cheap when there is nothing.
    pub(crate) fn poll(&mut self) {
        while let Ok(done) = self.receiver.try_recv() {
            self.absorb(done);
        }
        // A worker cannot end without reporting its rows (every pack is read inside
        // `panic_scope::contain`), but a screen must never wait forever on one that did.
        if self.scanning.is_some() && self.worker.as_ref().is_some_and(|w| w.is_finished()) {
            while let Ok(done) = self.receiver.try_recv() {
                self.absorb(done);
            }
            if self.scanning.take().is_some() {
                tracing::warn!("the pack list's reader ended without its rows");
            }
        }
    }

    /// Wait for the rows a screen needs (a caller that cannot open the screen later).
    pub(crate) fn wait(&mut self) {
        while self.scanning.is_some() {
            match self
                .receiver
                .recv_timeout(std::time::Duration::from_millis(50))
            {
                Ok(done) => self.absorb(done),
                Err(_) => self.poll(),
            }
        }
    }

    /// Whether every listed pack's row (and the built-in row) is known.
    pub(crate) fn rows_ready(&self) -> bool {
        self.scanning.is_none() && self.default.is_some()
    }

    fn absorb(&mut self, done: Done) {
        match done {
            Done::Rows {
                scan,
                rows,
                default,
            } => {
                if let Some(started) = self.scan_started.take() {
                    tracing::info!(
                        read = rows.len(),
                        kept = self.listed.len().saturating_sub(rows.len()),
                        ms = started.elapsed().as_secs_f64() * 1000.0,
                        "resource pack rows read"
                    );
                }
                for (path, stamp, row, has_icon) in rows {
                    let Some(known) = self.known.get_mut(&path) else {
                        continue;
                    };
                    if known.stamp != stamp {
                        continue;
                    }
                    self.retained -= retained_bytes(&known.icon);
                    known.icon = if row.is_some() && has_icon {
                        Icon::Pending
                    } else {
                        Icon::Missing
                    };
                    // A changed pack's old icon may still be on the GPU under its name.
                    self.stale.insert(known.name.clone());
                    known.row = row;
                }
                if let Some(default) = default {
                    self.default = Some(default);
                }
                if self.scanning == Some(scan) {
                    self.scanning = None;
                }
            }
            Done::Icon { path, stamp, icon } => {
                let Some(known) = self.known.get_mut(&path) else {
                    return;
                };
                if known.stamp != stamp || !matches!(known.icon, Icon::Pending) {
                    return;
                }
                known.icon = match icon {
                    Some(icon) => {
                        let icon = Arc::new(icon);
                        self.retained += icon.rgba.len();
                        Icon::Ready(icon)
                    }
                    None => Icon::Missing,
                };
                self.stale.insert(known.name.clone());
            }
        }
    }

    /// The screen's rows, sorted by name. A row's icon is set only when the GUI already holds
    /// it (`resident`) and it is current; the others arrive through [`PackList::icon_uploads`].
    pub(crate) fn entries(&self, resident: impl Fn(&str) -> bool) -> Vec<PackEntry> {
        let mut out: Vec<PackEntry> = self
            .listed
            .iter()
            .filter_map(|path| self.known.get(path))
            .filter_map(|known| {
                let row = known.row.as_ref()?;
                let entry = PackEntry::new(&known.name, row.description.clone(), false);
                let entry = match row.pack_format {
                    Some(format) => entry.with_pack_format(format),
                    None => entry,
                };
                let shown = matches!(known.icon, Icon::Ready(_) | Icon::Dropped)
                    && !self.stale.contains(&known.name)
                    && resident(&known.name);
                Some(if shown {
                    entry.with_icon(resource_pack_icon_key(&known.name))
                } else {
                    entry
                })
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// The built-in row's description, or vanilla's fallback text before it was read.
    pub(crate) fn default_description(&self) -> String {
        self.default.as_ref().map_or_else(
            || "\u{a7}cMissing pack.mcmeta :(".to_owned(),
            |default| default.description.clone(),
        )
    }

    /// The built-in row's image, once read.
    pub(crate) fn default_icon(&self) -> Option<Arc<PackIconImage>> {
        self.default
            .as_ref()
            .map(|default| Arc::clone(&default.icon))
    }

    /// Packs whose GUI icon is out of date: drop each from the GUI before uploading again.
    pub(crate) fn take_stale(&mut self) -> Vec<String> {
        self.stale.drain().collect()
    }

    /// The decoded icons of `names` (in that order), for the GUI to upload the ones it lacks.
    pub(crate) fn icon_uploads<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
    ) -> Vec<(String, Arc<PackIconImage>)> {
        names
            .into_iter()
            .filter_map(|name| {
                let known = self.known.get(self.by_name.get(name)?)?;
                match &known.icon {
                    Icon::Ready(icon) => Some((name.to_owned(), Arc::clone(icon))),
                    _ => None,
                }
            })
            .collect()
    }

    /// The GUI now holds `name`'s icon: past the memory budget its pixels are let go.
    pub(crate) fn uploaded(&mut self, name: &str) {
        if self.retained <= RETAINED_ICON_BYTES {
            return;
        }
        let Some(known) = self
            .by_name
            .get(name)
            .and_then(|path| self.known.get_mut(path))
        else {
            return;
        };
        if let Icon::Ready(icon) = &known.icon {
            self.retained -= icon.rgba.len();
            known.icon = Icon::Dropped;
        }
    }

    /// How many packs the workers have opened so far.
    #[cfg(test)]
    pub(crate) fn reads(&self) -> usize {
        self.reads.load(Ordering::Acquire)
    }
}

fn retained_bytes(icon: &Icon) -> usize {
    match icon {
        Icon::Ready(icon) => icon.rgba.len(),
        _ => 0,
    }
}

/// The pack folders' entries, the client's folder first: the same precedence as
/// [`assets::user_resource_pack_candidates`] (on Windows a name differing only in case counts as
/// the same), each with its stamp.
fn list(config: &ClientConfig) -> Vec<Listed> {
    let mut entries = BTreeMap::new();
    for root in assets::user_pack_roots(config) {
        let Ok(directory) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in directory.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let key = if cfg!(windows) {
                name.to_lowercase()
            } else {
                name.clone()
            };
            if entries.contains_key(&key) {
                continue;
            }
            let path = entry.path();
            let stamp = stamp(&path);
            entries.insert(key, Listed { name, path, stamp });
        }
    }
    entries.into_values().collect()
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    std::fs::metadata(path)
        .ok()
        .map(|metadata| (metadata.len(), metadata.modified().ok()))
}

/// The entry's own record, not the copy the folder listing carries: on NTFS a listing can still
/// report a folder's or file's previous time for a while after it changed.
fn stamp(path: &Path) -> Stamp {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => Stamp::Folder([
            file_stamp(&path.join("pack.mcmeta")),
            file_stamp(&path.join("pack.png")),
        ]),
        Ok(metadata) => Stamp::File(Some((metadata.len(), metadata.modified().ok()))),
        Err(_) => Stamp::File(None),
    }
}

/// What the built-in row is read from: the version jar (its image) and the asset index (its
/// `pack.mcmeta`).
fn default_stamp(config: &ClientConfig) -> [Option<FileStamp>; 2] {
    [
        config.version_jar.as_deref().and_then(file_stamp),
        file_stamp(
            &config
                .assets_dir
                .join("indexes")
                .join(format!("{}.json", config.asset_index)),
        ),
    ]
}

/// One pack as a worker read it: its row (`None`: vanilla omits it) and its icon's bytes.
type ReadRow = (PathBuf, Stamp, Option<Row>, Option<Vec<u8>>);

/// One scan's work, run on its own thread.
struct Job {
    scan: u64,
    rows: Vec<Listed>,
    icons: Vec<(PathBuf, Stamp)>,
    default: Option<(ClientConfig, [Option<FileStamp>; 2])>,
    sender: mpsc::Sender<Done>,
    reads: Arc<AtomicUsize>,
}

impl Job {
    fn run(self) {
        let Job {
            scan,
            rows,
            icons,
            default,
            sender,
            reads,
        } = self;
        let workers = worker_count(rows.len().max(icons.len()));
        // 1. The rows, each pack opened once; the icon bytes that read wait for step 3.
        let read: Vec<ReadRow> = parallel(workers, rows, |entry| {
            reads.fetch_add(1, Ordering::AcqRel);
            let outcome =
                mc_core::panic_scope::contain(|| assets::read_user_resource_pack_row(&entry.path));
            match outcome {
                Ok(Ok(row)) => (
                    entry.path,
                    entry.stamp,
                    Some(Row {
                        description: row.description,
                        pack_format: row.pack_format,
                    }),
                    row.icon.ok(),
                ),
                Ok(Err(error)) => {
                    tracing::debug!(pack = %entry.path.display(), %error, "resource pack unreadable");
                    (entry.path, entry.stamp, None, None)
                }
                Err(_) => {
                    tracing::warn!(pack = %entry.path.display(), "reading a resource pack panicked");
                    (entry.path, entry.stamp, None, None)
                }
            }
        });
        // Always a row when one was asked for, so a waiting screen never waits on it forever: on
        // failure, vanilla's fallback text and image.
        let default = default.map(|(config, stamp)| {
            let (description, icon) = mc_core::panic_scope::contain(|| {
                let ui = assets::load_default_resource_pack_ui(&config);
                (ui.description, ui.icon)
            })
            .unwrap_or_else(|_| ("\u{a7}cMissing pack.mcmeta :(".to_owned(), None));
            DefaultRow {
                stamp,
                description,
                icon: Arc::new(fit_icon(icon.unwrap_or_else(assets::missing_pack_icon))),
            }
        });
        let mut decode = Vec::new();
        let mut reported = Vec::with_capacity(read.len());
        for (path, stamp, row, bytes) in read {
            let has_icon = row.is_some() && bytes.is_some();
            if has_icon {
                decode.push((path.clone(), stamp.clone(), bytes));
            }
            reported.push((path, stamp, row, has_icon));
        }
        if sender
            .send(Done::Rows {
                scan,
                rows: reported,
                default,
            })
            .is_err()
        {
            return;
        }
        // 2. The icons the GUI lost, read again.
        decode.extend(icons.into_iter().map(|(path, stamp)| (path, stamp, None)));
        // 3. Every icon decoded, each sent as soon as it is ready.
        parallel(workers, decode, |(path, stamp, bytes)| {
            let icon = mc_core::panic_scope::contain(|| {
                let bytes = match bytes {
                    Some(bytes) => bytes,
                    None => assets::read_user_resource_pack_row(&path).ok()?.icon.ok()?,
                };
                assets::decode_pack_icon(&bytes).ok().map(fit_icon)
            })
            .ok()
            .flatten();
            let _ = sender.send(Done::Icon { path, stamp, icon });
        });
    }
}

/// Worker threads for `jobs` items: a few, leaving most of the machine to the game.
fn worker_count(jobs: usize) -> usize {
    let cores = std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get);
    cores.saturating_sub(2).clamp(1, 4).min(jobs.max(1))
}

/// `f` over `items` on `workers` threads, results in the items' order.
fn parallel<T: Send, R: Send>(workers: usize, items: Vec<T>, f: impl Fn(T) -> R + Sync) -> Vec<R> {
    if workers <= 1 || items.len() <= 1 {
        return items.into_iter().map(f).collect();
    }
    let slots: Vec<Mutex<Option<T>>> = items
        .into_iter()
        .map(|item| Mutex::new(Some(item)))
        .collect();
    let results: Vec<Mutex<Option<R>>> = slots.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::AcqRel);
                let Some(slot) = slots.get(index) else {
                    break;
                };
                let item = slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(item) = item {
                    let result = f(item);
                    *results[index]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(result);
                }
            });
        }
    });
    results
        .into_iter()
        .filter_map(|slot| {
            slot.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        })
        .collect()
}

/// `image` box-filtered down by a whole factor so neither side is over [`MAX_ICON_SIDE`]; an
/// icon that fits is returned as it is. Colour is averaged by coverage (alpha-weighted), so
/// transparent pixels do not darken the edges.
fn fit_icon(image: PackIconImage) -> PackIconImage {
    let longest = image.width.max(image.height);
    if longest <= MAX_ICON_SIDE {
        return image;
    }
    let factor = longest.div_ceil(MAX_ICON_SIDE);
    let (width, height) = (image.width.div_ceil(factor), image.height.div_ceil(factor));
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    for out_y in 0..height {
        for out_x in 0..width {
            let (mut sums, mut alpha, mut count) = ([0u64; 3], 0u64, 0u64);
            for y in out_y * factor..((out_y + 1) * factor).min(image.height) {
                for x in out_x * factor..((out_x + 1) * factor).min(image.width) {
                    let at = ((y * image.width + x) * 4) as usize;
                    let a = u64::from(image.rgba[at + 3]);
                    for (sum, &channel) in sums.iter_mut().zip(&image.rgba[at..at + 3]) {
                        *sum += u64::from(channel) * a;
                    }
                    alpha += a;
                    count += 1;
                }
            }
            let at = ((out_y * width + out_x) * 4) as usize;
            // A block with no coverage at all stays transparent black.
            for (channel, sum) in rgba[at..at + 3].iter_mut().zip(sums) {
                *channel = (sum + alpha / 2).checked_div(alpha).unwrap_or(0) as u8;
            }
            rgba[at + 3] = ((alpha + count / 2) / count) as u8;
        }
    }
    PackIconImage {
        rgba,
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        let mut image = image::RgbaImage::new(width, height);
        for (x, y, out) in image.enumerate_pixels_mut() {
            *out = image::Rgba(pixel(x, y));
        }
        let mut bytes = Vec::new();
        image
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .expect("encode png");
        bytes
    }

    fn mcmeta(description: &str, format: i64) -> String {
        format!(r#"{{"pack":{{"pack_format":{format},"description":"{description}"}}}}"#)
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    /// A zip pack at `path` with stored (uncompressed) entries.
    fn zip_pack(path: &Path, entries: &[(&str, &[u8])]) {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in entries {
            let offset = u32::try_from(out.len()).expect("small");
            let size = u32::try_from(data.len()).expect("small");
            let mut fields = Vec::new();
            fields.extend_from_slice(&20u16.to_le_bytes()); // version needed
            fields.extend_from_slice(&0u16.to_le_bytes()); // flags
            fields.extend_from_slice(&0u16.to_le_bytes()); // stored
            fields.extend_from_slice(&0u16.to_le_bytes()); // time
            fields.extend_from_slice(&0x21u16.to_le_bytes()); // date: 1980-01-01
            fields.extend_from_slice(&crc32(data).to_le_bytes());
            fields.extend_from_slice(&size.to_le_bytes());
            fields.extend_from_slice(&size.to_le_bytes());
            fields.extend_from_slice(&u16::try_from(name.len()).expect("short").to_le_bytes());
            fields.extend_from_slice(&0u16.to_le_bytes()); // extra
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&fields);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);
            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes()); // version made by
            central.extend_from_slice(&fields);
            central.extend_from_slice(&0u16.to_le_bytes()); // comment
            central.extend_from_slice(&0u16.to_le_bytes()); // disk
            central.extend_from_slice(&0u16.to_le_bytes()); // internal attributes
            central.extend_from_slice(&0u32.to_le_bytes()); // external attributes
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let central_offset = u32::try_from(out.len()).expect("small");
        let central_size = u32::try_from(central.len()).expect("small");
        let count = u16::try_from(entries.len()).expect("few");
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&central_size.to_le_bytes());
        out.extend_from_slice(&central_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        std::fs::write(path, out).expect("zip file");
    }

    fn folder_pack(path: &Path, metadata: &str, icon: Option<&[u8]>) {
        std::fs::create_dir_all(path).expect("pack folder");
        std::fs::write(path.join("pack.mcmeta"), metadata).expect("metadata");
        if let Some(icon) = icon {
            std::fs::write(path.join("pack.png"), icon).expect("icon");
        }
    }

    /// A config whose two pack folders are `primary` and `fallback` (never the machine's own).
    fn config(dir: &Path) -> ClientConfig {
        let config = ClientConfig {
            game_dir: dir.to_path_buf(),
            resource_pack_dir: dir.join("resourcepacks"),
            resource_pack_fallback_dir: Some(dir.join("fallback")),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        std::fs::create_dir_all(&config.resource_pack_dir).expect("pack folder");
        std::fs::create_dir_all(dir.join("fallback")).expect("fallback folder");
        config
    }

    /// Every kind of entry vanilla's repository lists or omits.
    fn every_kind(config: &ClientConfig) {
        let packs = &config.resource_pack_dir;
        let icon = png(8, 8, |x, y| [x as u8 * 30, y as u8 * 30, 7, 255]);
        let big = png(600, 300, |x, _| [(x % 256) as u8, 0, 0, 255]);
        zip_pack(
            &packs.join("Zipped.zip"),
            &[
                ("pack.mcmeta", mcmeta("a zip", 1).as_bytes()),
                ("pack.png", &icon),
            ],
        );
        zip_pack(
            &packs.join("Old.zip"),
            &[("pack.mcmeta", mcmeta("an old one", 3).as_bytes())],
        );
        zip_pack(&packs.join("Broken.zip"), &[("pack.mcmeta", b"{ nope")]);
        zip_pack(
            &packs.join("BadIcon.zip"),
            &[
                ("pack.mcmeta", mcmeta("bad icon", 1).as_bytes()),
                ("pack.png", b"not a png"),
            ],
        );
        folder_pack(&packs.join("Folder"), &mcmeta("a folder", 1), Some(&big));
        folder_pack(&packs.join("NoSection"), r#"{"other":1}"#, None);
        std::fs::write(packs.join("notes.txt"), "not a pack").expect("stray file");
        let fallback = config
            .resource_pack_fallback_dir
            .as_ref()
            .expect("fallback");
        folder_pack(&fallback.join("Elsewhere"), &mcmeta("fallback", 1), None);
        // The client folder's entry wins over a fallback one of the same name.
        folder_pack(&fallback.join("Folder"), &mcmeta("shadowed", 1), None);
    }

    fn ready_list(config: &ClientConfig) -> PackList {
        let mut list = PackList::default();
        if !list.refresh(config, |_| false) {
            list.wait();
        }
        list
    }

    /// Each row is what the old synchronous reader made of the same pack, and the packs it
    /// omitted are omitted.
    #[test]
    fn rows_are_what_the_synchronous_reader_reads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = config(dir.path());
        every_kind(&config);
        let list = ready_list(&config);
        let mut expected: Vec<PackEntry> = assets::user_resource_pack_candidates(&config)
            .into_iter()
            .filter_map(|(name, path)| {
                let data = assets::load_user_resource_pack_ui(&path).ok()?;
                let entry = PackEntry::new(&name, data.description, false);
                Some(match data.pack_format {
                    Some(format) => entry.with_pack_format(format),
                    None => entry,
                })
            })
            .collect();
        expected.sort_by(|a, b| a.name.cmp(&b.name));
        let rows = list.entries(|_| false);
        assert_eq!(rows, expected);
        assert_eq!(
            rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
            [
                "BadIcon.zip",
                "Elsewhere",
                "Folder",
                "NoSection",
                "Old.zip",
                "Zipped.zip"
            ]
        );
        assert_eq!(
            rows[2].description, "a folder\u{a7}r",
            "the client folder wins (vanilla's formatted text ends in a reset)"
        );
    }

    /// A `pack.mcmeta` saved by a Windows editor (a UTF-8 byte order mark, CRLF line ends, raw
    /// section signs), in a folder whose name has formatting codes and in a zip: vanilla's
    /// lenient Gson reads both, so both are listed with their description.
    #[test]
    fn packs_whose_metadata_starts_with_a_byte_order_mark_are_listed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = config(dir.path());
        let metadata = "\u{feff}{\r\n  \"pack\": {\r\n    \"pack_format\": 1,\r\n    \"description\": \"\u{a7}7Bom \u{a7}fpack\"\r\n  }\r\n}\r\n";
        let folder = "\u{a7}9\u{a7}lBom \u{a7}b\u{a7}l1k";
        let zip = "\u{a7}5Bom zip.zip";
        let packs = &config.resource_pack_dir;
        folder_pack(&packs.join(folder), metadata, None);
        zip_pack(&packs.join(zip), &[("pack.mcmeta", metadata.as_bytes())]);
        let list = ready_list(&config);
        let rows = list.entries(|_| false);
        for name in [folder, zip] {
            let row = rows
                .iter()
                .find(|row| row.name == name)
                .unwrap_or_else(|| panic!("{name:?} is listed: {rows:?}"));
            assert_eq!(row.description, "\u{a7}7Bom \u{a7}fpack\u{a7}r");
            assert_eq!(row.pack_format, Some(1));
            assert!(row.compatible);
        }
    }

    /// A second visit with nothing changed reads nothing and is ready at once; a changed zip, an
    /// edited folder pack's metadata, a new pack and a removed one are all noticed, and only the
    /// changed ones are read again.
    #[test]
    fn only_new_or_changed_packs_are_read_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = config(dir.path());
        every_kind(&config);
        let mut list = ready_list(&config);
        let first = list.reads();
        assert_eq!(
            first, 8,
            "every entry of both folders, the shadowed one excepted"
        );
        assert!(
            list.refresh(&config, |_| false),
            "nothing changed: ready at once"
        );
        assert_eq!(list.reads(), first, "and nothing was read again");

        let packs = &config.resource_pack_dir;
        zip_pack(
            &packs.join("Zipped.zip"),
            &[("pack.mcmeta", mcmeta("a zip, changed", 1).as_bytes())],
        );
        // Same length, new content: the file's time moves even when its size does not.
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(
            packs.join("Folder").join("pack.mcmeta"),
            mcmeta("a fol-er", 1),
        )
        .expect("edit metadata");
        folder_pack(&packs.join("New"), &mcmeta("new", 1), None);
        std::fs::remove_file(packs.join("Old.zip")).expect("remove a pack");
        assert!(
            !list.refresh(&config, |_| false),
            "changed packs are read first"
        );
        list.wait();
        assert_eq!(
            list.reads(),
            first + 3,
            "the changed zip, the edited folder and the new one"
        );
        let rows = list.entries(|_| false);
        let description = |name: &str| {
            rows.iter()
                .find(|row| row.name == name)
                .map(|row| row.description.clone())
        };
        assert_eq!(
            description("Zipped.zip").as_deref(),
            Some("a zip, changed\u{a7}r")
        );
        assert_eq!(description("Folder").as_deref(), Some("a fol-er\u{a7}r"));
        assert_eq!(description("New").as_deref(), Some("new\u{a7}r"));
        assert_eq!(description("Old.zip"), None);
    }

    /// Icons arrive decoded after the rows; a large one is box-filtered to fit; one that does not
    /// decode, or is absent, leaves the row on the default icon. A row is given its icon only
    /// once the GUI holds it.
    #[test]
    fn icons_follow_the_rows_and_large_ones_are_reduced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = config(dir.path());
        every_kind(&config);
        let mut list = ready_list(&config);
        let names = [
            "Zipped.zip",
            "Folder",
            "BadIcon.zip",
            "NoSection",
            "Old.zip",
        ];
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let uploads = loop {
            list.poll();
            let uploads = list.icon_uploads(names);
            let settled = list
                .listed
                .iter()
                .filter_map(|path| list.known.get(path))
                .all(|known| !matches!(known.icon, Icon::Pending));
            if settled || std::time::Instant::now() > deadline {
                break uploads;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let got: Vec<(&str, u32, u32)> = uploads
            .iter()
            .map(|(name, icon)| (name.as_str(), icon.width, icon.height))
            .collect();
        assert_eq!(got, [("Zipped.zip", 8, 8), ("Folder", 200, 100)]);
        assert!(list.default_icon().is_some());
        assert!(list.entries(|_| false).iter().all(|row| row.icon.is_none()));
        // What the GUI's frame does with icons that arrived: drop any old copy, then upload.
        assert!(list.take_stale().contains(&"Folder".to_owned()));
        let with_icons = list.entries(|name| name == "Folder");
        assert_eq!(
            with_icons
                .iter()
                .filter(|row| row.icon.is_some())
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            ["Folder"]
        );
    }

    /// The box filter averages by coverage: a 2:1 reduction of a red/transparent checkerboard
    /// is red at half alpha, not dark red; an image that fits comes back untouched.
    #[test]
    fn the_icon_box_filter_weights_colour_by_alpha() {
        let side = MAX_ICON_SIDE * 2;
        let checker = PackIconImage {
            rgba: (0..side * side)
                .flat_map(|i| {
                    if (i % side + i / side).is_multiple_of(2) {
                        [255, 0, 0, 255]
                    } else {
                        [0, 0, 0, 0]
                    }
                })
                .collect(),
            width: side,
            height: side,
        };
        let fitted = fit_icon(checker);
        assert_eq!(
            (fitted.width, fitted.height),
            (MAX_ICON_SIDE, MAX_ICON_SIDE)
        );
        assert!(fitted.rgba.chunks_exact(4).all(|px| px == [255, 0, 0, 128]));
        let small = PackIconImage {
            rgba: vec![1, 2, 3, 4],
            width: 1,
            height: 1,
        };
        assert_eq!(fit_icon(small.clone()), small);
    }

    /// The listing finds exactly the entries the synchronous candidate scan finds.
    #[test]
    fn the_listing_matches_the_candidate_scan() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = config(dir.path());
        every_kind(&config);
        let listed: Vec<(String, PathBuf)> = list(&config)
            .into_iter()
            .map(|entry| (entry.name, entry.path))
            .collect();
        assert_eq!(listed, assets::user_resource_pack_candidates(&config));
    }
}
