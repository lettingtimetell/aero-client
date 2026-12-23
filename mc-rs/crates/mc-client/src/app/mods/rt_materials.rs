//! The ray traced pack's material maps: while that pack runs, the resource packs' normal and
//! specular maps (`mc_assets::pbr`) are read and stitched on a thread of their own, then uploaded
//! a few megabytes a frame ([`MaterialUpload`]). Once per bake (a pack load).
//!
//! The thread stops when nobody waits for its work any more: the pack goes off, the resource packs
//! reload, the game ends. Too many bytes of maps, a panic over a broken one, or a graphics driver
//! without memory for them mean that the pack runs as with resource packs that have no maps, and
//! the log says why.

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use std::task::Poll;
use std::time::Instant;

use mc_assets::pbr::{self, AtlasLayout, NoMaps};
use mc_assets::PackSource;
use mc_render::shaderpack::{MaterialUpload, ShaderCore};
use mc_render::Gpu;

/// The maps on their way from the resource packs to the core.
#[derive(Default)]
pub(super) struct MaterialMaps {
    /// The bake (`mc_assets::model::installed_generation`) whose maps `work` is about. `None`: no
    /// maps are wanted (the pack is off), or they were not looked for yet.
    bake: Option<u64>,
    work: Work,
}

/// What is under way.
#[derive(Default)]
enum Work {
    /// Nothing: the core has the maps, or there are none.
    #[default]
    Done,
    /// Reading and stitching.
    Building(Worker),
    /// Copying to the GPU.
    Uploading(Box<Upload>),
}

impl MaterialMaps {
    /// Whether no maps are wanted and none are held.
    pub(super) fn is_idle(&self) -> bool {
        self.bake.is_none()
    }

    /// Whether no maps are on their way: the core has them, or there are none.
    pub(super) fn is_done(&self) -> bool {
        matches!(self.work, Work::Done)
    }

    /// One frame's part of the work. `wanted`: the bake whose maps the running pack can use, `None`
    /// while it has no use for any. `sources`: the packs to look in and the block atlas's layout,
    /// asked for once per bake. With nothing under way this is one compare.
    pub(super) fn update(
        &mut self,
        gpu: &Gpu,
        core: &ShaderCore,
        wanted: Option<u64>,
        sources: impl FnOnce() -> Option<(Vec<PackSource>, AtlasLayout)>,
    ) {
        if self.bake != wanted {
            // The old maps do not line up with a new block atlas; work on them ends here.
            core.set_materials(None);
            self.bake = wanted;
            self.work = wanted
                .and_then(|_| sources())
                .and_then(|(packs, layout)| {
                    Worker::start(move |stop| pbr::load(&packs, &layout, stop))
                })
                .map_or(Work::Done, Work::Building);
            return;
        }
        let next = match &mut self.work {
            Work::Done => return,
            Work::Building(worker) => match worker.poll() {
                Poll::Pending => return,
                Poll::Ready(maps) => maps
                    .and_then(|maps| Upload::start(gpu, maps, worker.started))
                    .map_or(Work::Done, |upload| Work::Uploading(Box::new(upload))),
            },
            Work::Uploading(upload) => {
                if !upload.step(gpu, core) {
                    return;
                }
                Work::Done
            }
        };
        self.work = next;
    }
}

/// The thread that reads and stitches. Dropping this stops it.
struct Worker {
    /// `None`: the work panicked.
    answer: Receiver<Option<Result<pbr::MaterialAtlases, NoMaps>>>,
    stop: Arc<AtomicBool>,
    started: Instant,
}

impl Worker {
    /// Starts `work`, which must end soon after its flag is set. `None`: no thread to be had.
    fn start(
        work: impl FnOnce(&AtomicBool) -> Result<pbr::MaterialAtlases, NoMaps> + Send + 'static,
    ) -> Option<Worker> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let (send, answer) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("rt-materials".to_owned())
            .spawn(move || {
                // A panic here costs the maps, not the game.
                let done = mc_core::panic_scope::contain(|| work(&flag));
                // Nobody waits any more after a stop.
                let _ = send.send(done.ok());
            });
        match thread {
            Ok(_) => Some(Worker {
                answer,
                stop,
                started: Instant::now(),
            }),
            Err(error) => {
                tracing::warn!(%error, "ray tracing: no material maps, for want of a thread");
                None
            }
        }
    }

    /// The maps once the thread is done; `None` when there are none (the log says why).
    fn poll(&self) -> Poll<Option<pbr::MaterialAtlases>> {
        let answer = match self.answer.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return Poll::Pending,
            Err(TryRecvError::Disconnected) => None,
        };
        Poll::Ready(match answer {
            Some(Ok(maps)) => Some(maps),
            Some(Err(NoMaps::None | NoMaps::Stopped)) => {
                tracing::debug!("ray tracing: no material maps in the resource packs");
                None
            }
            Some(Err(NoMaps::TooLarge)) => {
                tracing::warn!(
                    "ray tracing: no material maps: the resource packs hold more than {} MiB of them",
                    pbr::MAX_FILE_BYTES >> 20
                );
                None
            }
            None => {
                tracing::warn!("ray tracing: no material maps: reading them failed");
                None
            }
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The maps' upload, and what the log says about it at the end.
struct Upload {
    upload: MaterialUpload,
    /// From the start of the reading to the stitched maps, seconds.
    built_in: f32,
    frames: u32,
}

impl Upload {
    /// `None`: the graphics driver takes no textures of that size.
    fn start(gpu: &Gpu, maps: pbr::MaterialAtlases, started: Instant) -> Option<Upload> {
        let built_in = started.elapsed().as_secs_f32();
        match MaterialUpload::start(gpu, maps) {
            Ok(upload) => Some(Upload {
                upload,
                built_in,
                frames: 0,
            }),
            Err(error) => {
                refused(&error);
                None
            }
        }
    }

    /// The next part. True at the end: the core has the maps, or there are none.
    fn step(&mut self, gpu: &Gpu, core: &ShaderCore) -> bool {
        self.frames += 1;
        match self.upload.step(gpu) {
            Ok(None) => false,
            Ok(Some(atlases)) => {
                let (normal_maps, specular_maps) = self.upload.maps();
                tracing::info!(
                    normal_maps,
                    specular_maps,
                    size = ?self.upload.size(),
                    atlas = ?atlases.atlas_size(),
                    built_in = self.built_in,
                    upload_frames = self.frames,
                    "ray tracing: the resource packs' material maps are on"
                );
                core.set_materials(Some(Rc::new(atlases)));
                true
            }
            Err(error) => {
                refused(&error);
                true
            }
        }
    }
}

/// The graphics driver did not take the maps.
fn refused(error: &str) {
    tracing::warn!(%error, "ray tracing: no material maps: the graphics driver refused them");
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_assets::pbr::SpriteRect;
    use mc_assets::ResourceLocation;
    use std::time::Duration;

    /// Longer than any of this takes.
    const LONG: Duration = Duration::from_secs(30);

    #[test]
    fn work_nobody_waits_for_stops() {
        let (told, heard) = std::sync::mpsc::channel();
        let worker = Worker::start(move |stop| {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            told.send(()).expect("the test still listens");
            Err(NoMaps::Stopped)
        })
        .expect("a thread");
        assert!(worker.poll().is_pending());
        assert!(heard.recv_timeout(Duration::from_millis(50)).is_err());
        drop(worker);
        heard.recv_timeout(LONG).expect("the flag reached it");
    }

    /// The crash report leaves a contained panic alone, so the game goes on, without maps.
    #[test]
    fn a_panic_over_a_map_costs_the_maps_and_not_the_game() {
        let (told, heard) = std::sync::mpsc::channel();
        let worker = Worker::start(move |_| {
            told.send(mc_core::panic_scope::is_contained())
                .expect("the test still listens");
            panic!("a map nobody can read (this test's own panic)")
        })
        .expect("a thread");
        assert_eq!(heard.recv_timeout(LONG), Ok(true));
        let started = Instant::now();
        let maps = loop {
            assert!(started.elapsed() < LONG);
            match worker.poll() {
                Poll::Ready(maps) => break maps,
                Poll::Pending => std::thread::sleep(Duration::from_millis(1)),
            }
        };
        assert!(maps.is_none());
    }

    /// A pack folder with maps for one texture, through the thread and the upload to the core; then
    /// a pack reload and the pack going off.
    #[test]
    fn maps_come_with_the_bake_and_go_with_it() {
        let Ok(gpu) = Gpu::headless(8, 8, mc_render::GpuOptions::default()) else {
            eprintln!("SKIP: no usable graphics adapter");
            return;
        };
        let pack = tempfile::tempdir().expect("a folder");
        let blocks = pack.path().join("assets/minecraft/textures/blocks");
        std::fs::create_dir_all(&blocks).expect("a folder");
        for suffix in ["n", "s"] {
            image::RgbaImage::from_pixel(16, 16, image::Rgba([128, 128, 255, 255]))
                .save(blocks.join(format!("stone_{suffix}.png")))
                .expect("a map");
        }
        let packs = mc_assets::FolderResourcePack::open(pack.path())
            .map(|pack| mc_assets::ResourcePack::source(&pack))
            .expect("a pack");
        let layout = AtlasLayout {
            width: 32,
            height: 16,
            mip_levels: 4,
            sprites: vec![SpriteRect {
                location: ResourceLocation::minecraft("textures/blocks/stone"),
                x: 16,
                y: 0,
                width: 16,
                height: 16,
            }],
        };
        let with_maps = || Some((packs.iter().cloned().collect::<Vec<_>>(), layout.clone()));

        let core = ShaderCore::default();
        let mut maps = MaterialMaps::default();
        let mut asked = 0;
        let mut settle = |maps: &mut MaterialMaps, bake: u64, packs: &dyn Fn() -> _| {
            let started = Instant::now();
            loop {
                assert!(started.elapsed() < LONG);
                maps.update(&gpu, &core, Some(bake), || {
                    asked += 1;
                    packs()
                });
                if matches!(maps.work, Work::Done) {
                    return asked;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        assert!(maps.is_idle());
        assert_eq!(
            settle(&mut maps, 1, &with_maps),
            1,
            "looked for once a bake"
        );
        let first = core.materials().expect("the pack's maps");
        assert_eq!((first.atlas_size(), first.skipped_levels()), ((32, 16), 0));

        // The next bake has no maps, and the old ones do not line up with it.
        maps.update(&gpu, &core, Some(2), || None);
        assert!(core.materials().is_none());
        // One with maps again; the same maps, but other textures.
        settle(&mut maps, 3, &with_maps);
        assert_ne!(core.materials().expect("the pack's maps").id(), first.id());

        // The shader pack goes off in the middle of the next one.
        maps.update(&gpu, &core, Some(4), with_maps);
        assert!(core.materials().is_none() && matches!(maps.work, Work::Building(_)));
        maps.update(&gpu, &core, None, with_maps);
        assert!(maps.is_idle() && matches!(maps.work, Work::Done));
        assert!(core.materials().is_none());
    }
}
