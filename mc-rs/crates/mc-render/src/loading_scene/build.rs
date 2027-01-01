//! Building a scene on a thread of its own.
//!
//! A scene's textures and pipelines take a few hundred milliseconds, on slow graphics some
//! seconds. [`SceneBuild`] makes all of it beside the game: the scene, the [`LoadingCurtain`]
//! around it and every pipeline its first frame needs. The game asks [`SceneBuild::is_finished`]
//! once a frame, shows something else until then, and picks the finished curtain up with
//! [`SceneBuild::take`], which costs next to nothing.
//!
//! A panic on the thread stays there: [`SceneBuild::take`] then returns nothing. Dropping a build
//! tells the thread to stop and waits for it, because it may be inside the graphics driver, which
//! the end of the process must not cut off. [`SceneBuild::stop`] comes without the wait: tell it
//! first and drop it once it has finished.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::{curtain, GlassLook, JarPrefetch, LoadingCurtain, SceneInit, SceneKind};
use crate::Gpu;

/// The part of [`Gpu`] a scene is made with. Unlike `Gpu` it can go to another thread.
///
/// Its queue does not wait for the frames before it as [`Gpu::queue`] does
/// ([`crate::frame_pipe`]), so it is only for filling textures and buffers that no recorded frame
/// uses yet. What is written that way is on the graphics card before the next submission, whoever
/// makes that, and the first frame that draws the scene is recorded later still.
pub(super) struct Card {
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    /// What sort of graphics it is.
    pub(super) device_type: wgpu::DeviceType,
    stop: Arc<AtomicBool>,
}

impl Card {
    /// The card `gpu` draws with. Nothing stops a scene that is made with it.
    pub(super) fn of(gpu: &Gpu) -> Card {
        Card {
            device: gpu.device.clone(),
            queue: gpu.queue.ungated().clone(),
            device_type: gpu.adapter_info().device_type,
            stop: Arc::default(),
        }
    }

    /// `None` once nobody wants the scene any more. A scene asks before each slow step of its
    /// making and gives up with it.
    pub(super) fn go_on(&self) -> Option<()> {
        (!self.stop.load(Ordering::Relaxed)).then_some(())
    }
}

/// What the thread hands over.
struct Built {
    curtain: curtain::Curtain,
    took: Duration,
}

/// A scene on its way: see the module's text.
pub struct SceneBuild {
    kind: SceneKind,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Option<Built>>>,
}

impl std::fmt::Debug for SceneBuild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SceneBuild")
            .field("kind", &self.kind)
            .field("finished", &self.is_finished())
            .finish_non_exhaustive()
    }
}

impl SceneBuild {
    /// Start making `kind` for the frames `gpu` draws. Returns at once: the thread also waits for
    /// `textures`. `look` is only for the glass.
    #[must_use]
    pub fn start(
        gpu: &Gpu,
        kind: SceneKind,
        textures: JarPrefetch,
        seed: u32,
        look: GlassLook,
    ) -> SceneBuild {
        let card = Card::of(gpu);
        let frame = (gpu.config.format, gpu.sample_count());
        SceneBuild::spawn(kind, &card.stop.clone(), move || {
            let started = Instant::now();
            let textures = textures.take();
            card.go_on()?;
            let init = SceneInit {
                textures: &textures,
                seed,
            };
            let scene = kind.build(&card, &init, look)?;
            card.go_on()?;
            let mut curtain = curtain::Curtain::new(&card.device, scene);
            curtain.frame.seed = seed;
            curtain.ensure_composite(&card.device, frame);
            Some(Built {
                curtain,
                took: started.elapsed(),
            })
        })
    }

    fn spawn(
        kind: SceneKind,
        stop: &Arc<AtomicBool>,
        work: impl FnOnce() -> Option<Built> + Send + 'static,
    ) -> SceneBuild {
        let thread = std::thread::Builder::new()
            .name("title-scene".to_owned())
            .spawn(move || mc_core::panic_scope::contain_for_join(work))
            .map_err(|error| tracing::warn!(%error, "could not start a title scene's thread"))
            .ok();
        SceneBuild {
            kind,
            stop: Arc::clone(stop),
            thread,
        }
    }

    /// Which scene it makes.
    #[must_use]
    pub fn kind(&self) -> SceneKind {
        self.kind
    }

    /// Whether [`SceneBuild::take`] would not wait.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Tell the thread that nobody wants the scene any more. It stops at its next step.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// The finished scene and how long the thread worked on it, waiting for the thread if it is
    /// not done. `None` when it was stopped or failed. Main thread only.
    #[must_use]
    pub fn take(mut self) -> Option<(LoadingCurtain, Duration)> {
        let built = self.thread.take()?.join().ok().flatten();
        if built.is_none() && !self.stop.load(Ordering::Relaxed) {
            tracing::warn!(scene = self.kind.name(), "a title scene could not be made");
        }
        built.map(|built| {
            let shared = Rc::new(RefCell::new(built.curtain));
            (LoadingCurtain { shared }, built.took)
        })
    }
}

impl Drop for SceneBuild {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.stop();
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A build whose thread does `work`, with the flag that stops it.
    fn build(work: impl FnOnce(&AtomicBool) + Send + 'static) -> SceneBuild {
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&stop);
        SceneBuild::spawn(SceneKind::Glass, &stop, move || {
            work(&seen);
            None
        })
    }

    #[test]
    fn a_panic_leaves_no_scene_and_stays_on_the_thread() {
        let build = build(|_| {
            assert!(mc_core::panic_scope::is_contained());
            panic!("the scene's own panic");
        });
        assert!(build.take().is_none());
    }

    #[test]
    fn a_dropped_build_stops_its_thread_and_waits_for_it() {
        let ended = Arc::new(AtomicBool::new(false));
        let end = Arc::clone(&ended);
        let build = build(move |stop| {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            end.store(true, Ordering::Relaxed);
        });
        assert!(!build.is_finished());
        drop(build);
        assert!(ended.load(Ordering::Relaxed));
    }

    #[test]
    fn a_stopped_build_finishes_by_itself() {
        let build = build(|stop| {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        build.stop();
        let asked = Instant::now();
        while !build.is_finished() {
            assert!(asked.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(build.take().is_none());
    }
}
