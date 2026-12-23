//! Cuts the ray-traced passes into submissions that a slow graphics card gets through in time.
//!
//! # Why
//!
//! A graphics card that leaves other programs waiting for too long is reset by the operating
//! system, and the game's device is lost with everything on it. Windows waits two seconds
//! (`TdrDelay`), Linux as long or longer. On many cards the wait is for the submission that runs:
//! they cannot turn to anything else in the middle of one. So no submission may take that long, in
//! whatever a server builds, and a wall of see-through texels in front of every pixel can keep the
//! rays of one pass busy for many seconds on a slow card.
//!
//! # How
//!
//! * The rays of one pixel look at [`Traced::candidates`] triangles at most in one pass: a fixed
//!   number, the same on every card, far above what real scenes need.
//! * How long a card takes over one triangle at worst is measured when the passes are built
//!   ([`crate::ray_probe`]).
//! * From both follows how many pixels fit into [`PART_TIME`]. A pass with more is dispatched in
//!   parts, and wherever the next part would not fit any more, the frame goes on in a new
//!   submission ([`crate::Gpu::split_frame`]).
//!
//! Every pixel gets exactly the rays it would get in one piece, so the picture does not depend on
//! any of this. On fast cards a whole frame fits into one part, and nothing is cut.
//!
//! # Tracing in more passes
//!
//! Everything that traces rays goes through [`Pace::record`]: wrap the pipeline in a [`Traced`],
//! dispatch it with [`Pace::record`], and start at `part.origin` in the shader. Several samples in
//! one frame are recorded the same way, one after the other, each with a [`TracedPass::draw`] of
//! its own: the work since the last cut is added up. [`Pace::begin_frame`] is called once for every
//! encoder that is recorded.

use std::time::{Duration, Instant};

use crate::{ray_probe, Gpu};

/// How long the traced work of one submission may take at worst, at the speed that was measured. An
/// eighth of the time Windows waits: later the card may run at a lower clock, on battery, or for
/// other programs as well.
const PART_TIME: Duration = Duration::from_millis(250);

/// About how many parts one pass is cut into at most. Only the slowest cards at the largest sizes
/// would want more, and each submission takes time of its own; their parts take longer than
/// [`PART_TIME`] at worst then.
const MOST_PARTS: u32 = 256;

/// What the traced passes take over a triangle at worst, against what the probe takes.
const HARDER_THAN_THE_PROBE: f64 = 1.5;

/// A frame that took this long (for every sample it traced) halves the parts: the card is slower
/// than it was when it was measured, or shared.
const SLOW_FRAME: Duration = Duration::from_secs(1);
/// After this long without one, the parts grow back, one doubling at a time.
const CALM: Duration = Duration::from_secs(10);
/// The parts get this much smaller at most.
const MOST_SHRINK: u32 = 64;

/// The WGSL workgroup size of the traced passes, along both sides.
const WORKGROUP: u32 = 8;

/// Environment variable with nanoseconds a triangle to go by instead of measuring: what a slower
/// graphics card gets, for testing (30 is a slow one). Anything but a number above 0 changes
/// nothing.
const SPEED_ENV: &str = "MC_RT_TRIANGLE_NS";

/// A compute pipeline that traces rays.
#[derive(Debug)]
pub(super) struct Traced {
    pipeline: wgpu::ComputePipeline,
    /// How many see-through triangles the rays of one pixel look at, all together (the shader's
    /// `CANDIDATES`).
    candidates: u32,
}

impl Traced {
    /// Builds `entry_point` of `module` with `constants` and the limit of `candidates`. Its layout
    /// has [`Traced::IMMEDIATE_SIZE`] bytes of immediates.
    pub(super) fn new(
        device: &wgpu::Device,
        module: &wgpu::ShaderModule,
        layout: &wgpu::PipelineLayout,
        entry_point: &str,
        candidates: u32,
        constants: &[(&str, f64)],
    ) -> Traced {
        let mut constants = constants.to_vec();
        constants.push(("CANDIDATES", f64::from(candidates)));
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(entry_point),
            layout: Some(layout),
            module,
            entry_point: Some(entry_point),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: &constants,
                ..Default::default()
            },
            cache: None,
        });
        Traced {
            pipeline,
            candidates,
        }
    }

    /// The shader's `Part`: where the part starts, in pixels, and [`TracedPass::draw`]. (WGSL
    /// rounds the struct's size up to the alignment of the first.)
    pub(super) const IMMEDIATE_SIZE: u32 = std::mem::size_of::<[u32; 4]>() as u32;
}

/// One traced pass of a frame.
#[derive(Debug, Clone, Copy)]
pub(super) struct TracedPass<'a> {
    pub label: &'a str,
    pub traced: &'a Traced,
    /// Bind groups 0 and 1.
    pub groups: [&'a wgpu::BindGroup; 2],
    /// Pixels, one shader invocation each.
    pub size: (u32, u32),
    /// Which random numbers the pass draws: another number for every frame, and for every sample of
    /// one.
    pub draw: u32,
}

/// A piece of a pass, in workgroups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Part {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl Part {
    fn workgroups(self) -> u32 {
        self.width * self.height
    }
}

/// Cuts `size` workgroups into parts of `most` workgroups at most: equal tiles (smaller at the
/// right and at the bottom), of the shape that makes the fewest of them. In order, top to bottom.
fn cut(size: (u32, u32), most: u32) -> impl Iterator<Item = Part> {
    let (width, height) = size;
    let most = most.max(1);
    // The tile with so many tiles side by side, unless it is too wide already.
    let tile = |across: u32| {
        let columns = width.div_ceil(across);
        let rows = (most / columns).min(height);
        let parts = || width.div_ceil(columns) * height.div_ceil(rows);
        (rows > 0).then(|| (parts(), columns, rows))
    };
    let (_, columns, rows) = (1..=width)
        .filter_map(tile)
        .min_by_key(|&(parts, ..)| parts)
        .unwrap_or((0, 1, 1));
    (0..height).step_by(rows as usize).flat_map(move |y| {
        (0..width).step_by(columns as usize).map(move |x| Part {
            x,
            y,
            width: columns.min(width - x),
            height: rows.min(height - y),
        })
    })
}

/// How the traced passes of the frames are cut (see the module's text).
#[derive(Debug)]
pub(super) struct Pace {
    /// Nanoseconds a triangle at worst.
    speed: f64,
    /// The parts are this much smaller than `speed` allows.
    shrink: u32,
    /// The frame before: when it was recorded, how many samples it traced, and its stretch
    /// ([`Pace::begin_frame`]).
    last: Option<(Instant, u32, (u32, u32))>,
    /// Time since the last slow frame.
    calm: Duration,
    /// Traced work in the submission that is being recorded, in nanoseconds at worst.
    open: f64,
}

impl Pace {
    /// Measures the card. Waits for it, for some ten milliseconds.
    ///
    /// # Errors
    /// The card could not do that little: it must not get a frame's worth.
    pub(super) fn measured(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<Pace, String> {
        let given = std::env::var(SPEED_ENV)
            .ok()
            .and_then(|value| value.trim().parse::<f64>().ok())
            .filter(|ns| ns.is_finite() && *ns > 0.0);
        if let Some(ns) = given {
            tracing::warn!(
                nanoseconds_a_triangle = ns,
                "{SPEED_ENV}: ray tracing goes by it"
            );
            return Ok(Pace::new(ns));
        }
        let started = Instant::now();
        let ns = HARDER_THAN_THE_PROBE
            * ray_probe::nanoseconds_a_triangle(device, queue, Duration::from_secs(1))?;
        let pace = Pace::new(ns);
        tracing::info!(
            nanoseconds_a_triangle = ns,
            triangles_a_submission = (pace.budget() / ns) as u64,
            took_ms = started.elapsed().as_secs_f64() * 1000.0,
            "ray tracing: long passes are cut by the graphics card's speed"
        );
        Ok(pace)
    }

    /// For a card that takes `speed` nanoseconds over a triangle at worst.
    pub(super) fn new(speed: f64) -> Pace {
        Pace {
            speed,
            shrink: 1,
            last: None,
            calm: Duration::ZERO,
            open: 0.0,
        }
    }

    /// For a card that gets through `workgroups` workgroups of a pass that looks at `candidates`
    /// triangles a pixel in one submission, and no more.
    #[cfg(test)]
    pub(super) fn for_workgroups(workgroups: u32, candidates: u32) -> Pace {
        let mut pace = Pace::new(1.0);
        pace.speed = pace.budget() / (pace.work(candidates, 1) * (f64::from(workgroups) + 0.5));
        pace
    }

    /// How long the traced work of one submission may take, in nanoseconds.
    fn budget(&self) -> f64 {
        PART_TIME.as_secs_f64() * 1e9 / f64::from(self.shrink)
    }

    /// Workgroups of `traced` that fit into one submission.
    fn most(&self, candidates: u32, workgroups: u32) -> u32 {
        let fit = self.budget() / self.work(candidates, 1);
        // (A float to integer cast stops at the ends of the integer's range.)
        (fit as u32).max(workgroups.div_ceil(MOST_PARTS)).max(1)
    }

    /// What `workgroups` workgroups take at worst, in nanoseconds.
    fn work(&self, candidates: u32, workgroups: u32) -> f64 {
        f64::from(WORKGROUP * WORKGROUP)
            * f64::from(workgroups)
            * f64::from(candidates)
            * self.speed
    }

    /// Adds `work` nanoseconds to the submission being recorded. True: they do not fit any more,
    /// end it first.
    fn adds(&mut self, work: f64) -> bool {
        let ends = self.open > 0.0 && self.open + work > self.budget();
        if ends {
            self.open = 0.0;
        }
        self.open += work;
        ends
    }

    /// A new encoder is being recorded, at `now`, for a frame that traces its passes `samples`
    /// times. The time since the last one tells how long frames take, whatever the reason, if both
    /// are of the same `stretch` (which world, and after which cut). Between two of them something
    /// was loaded, and that is not the card's time.
    pub(super) fn begin_frame(&mut self, now: Instant, samples: u32, stretch: (u32, u32)) {
        self.open = 0.0;
        let last = self.last.replace((now, samples, stretch));
        let Some((last, samples, _)) = last.filter(|&(.., last)| last == stretch) else {
            return;
        };
        let took = now.saturating_duration_since(last) / samples.max(1);
        if took >= SLOW_FRAME {
            self.shrink = (self.shrink * 2).min(MOST_SHRINK);
            self.calm = Duration::ZERO;
        } else if self.shrink > 1 {
            self.calm += took;
            if self.calm >= CALM {
                self.shrink /= 2;
                self.calm = Duration::ZERO;
            }
        }
    }

    /// No frames are traced for now: the time until the next one says nothing.
    pub(super) fn stop(&mut self) {
        self.last = None;
    }

    /// Records `pass`: whole, or on a slow card in parts, each in a submission that ends in time.
    ///
    /// `enc` is the frame's encoder, the one its phases get: the parts before the last leave it for
    /// [`Gpu::split_frame`], and [`Gpu::submit_frame`] and its siblings hand them over in order.
    pub(super) fn record(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        pass: &TracedPass<'_>,
    ) {
        let candidates = pass.traced.candidates;
        let size = (
            pass.size.0.div_ceil(WORKGROUP),
            pass.size.1.div_ceil(WORKGROUP),
        );
        for part in cut(size, self.most(candidates, size.0 * size.1)) {
            if self.adds(self.work(candidates, part.workgroups())) {
                gpu.split_frame(enc);
            }
            let mut compute = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(pass.label),
                timestamp_writes: None,
            });
            compute.set_pipeline(&pass.traced.pipeline);
            compute.set_bind_group(0, pass.groups[0], &[]);
            compute.set_bind_group(1, pass.groups[1], &[]);
            let told = [part.x * WORKGROUP, part.y * WORKGROUP, pass.draw, 0];
            compute.set_immediates(0, bytemuck::cast_slice(&told));
            compute.dispatch_workgroups(part.width, part.height, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The slowest and the fastest card at hand, in nanoseconds a triangle.
    const SLOW: f64 = 34.0;
    const FAST: f64 = 0.04;

    #[test]
    fn the_parts_cover_every_workgroup_once_and_in_order() {
        for size in [(1, 1), (160, 90), (80, 45), (240, 135), (7, 3), (480, 270)] {
            for most in [1, 2, 3, 6, 7, 8, 79, 80, 81, 160, 1000, 14_400, u32::MAX] {
                let mut seen = vec![0u32; (size.0 * size.1) as usize];
                let mut last = None;
                for part in cut(size, most) {
                    assert!(part.workgroups() >= 1 && part.workgroups() <= most.max(1));
                    assert!(last.is_none_or(|last| last < (part.y, part.x)));
                    last = Some((part.y, part.x));
                    for y in part.y..part.y + part.height {
                        for x in part.x..part.x + part.width {
                            seen[(y * size.0 + x) as usize] += 1;
                        }
                    }
                }
                assert!(seen.iter().all(|&n| n == 1), "{size:?} by {most}");
            }
        }
        assert_eq!(cut((0, 0), 10).count(), 0);
    }

    /// The submissions one frame of `passes` (pixels, limit) takes, and the longest at worst (ms).
    fn frame(pace: &mut Pace, passes: &[((u32, u32), u32)]) -> (u32, f64) {
        let (mut submissions, mut longest) = (1, 0.0f64);
        pace.open = 0.0;
        for &(size, candidates) in passes {
            let size = (size.0.div_ceil(8), size.1.div_ceil(8));
            for part in cut(size, pace.most(candidates, size.0 * size.1)) {
                submissions += u32::from(pace.adds(pace.work(candidates, part.workgroups())));
                longest = longest.max(pace.open / 1e6);
            }
        }
        (submissions, longest)
    }

    #[test]
    fn no_submission_outlasts_the_limit_and_fast_cards_get_one() {
        let limit = PART_TIME.as_secs_f64() * 1000.0;
        // The G-buffer pass and the trace pass of a frame, at 1440p on the fast card.
        let passes = [((2560, 1440), 128), ((2560, 1440), 512)];
        let (submissions, longest) = frame(&mut Pace::new(FAST), &passes);
        assert_eq!(submissions, 1);
        assert!(longest <= limit, "{longest}");
        // The slow card at half resolution, at 720p.
        let passes = [((1280, 720), 128), ((640, 360), 512)];
        let (submissions, longest) = frame(&mut Pace::new(SLOW), &passes);
        assert!((32..=48).contains(&submissions), "{submissions}");
        assert!(longest <= limit, "{longest}");
        // Several samples in one frame add up.
        let samples = passes.repeat(8);
        let (more, longest) = frame(&mut Pace::new(SLOW), &samples);
        assert!(
            more >= submissions * 7 && longest <= limit,
            "{more} {longest}"
        );
        let samples = [((2560, 1440), 128), ((2560, 1440), 512)].repeat(16);
        let (more, longest) = frame(&mut Pace::new(FAST), &samples);
        assert!(more > 1 && longest <= limit, "{more} {longest}");
        // Never many more parts than are any use, however slow the card.
        let (most, _) = frame(&mut Pace::new(1000.0), &[((3840, 2160), 512)]);
        assert!(most <= MOST_PARTS * 5 / 4, "{most}");
    }

    #[test]
    fn slow_frames_shrink_the_parts_and_calm_ones_grow_them_back_never_past_the_first_size() {
        let mut pace = Pace::new(SLOW);
        let whole = pace.most(512, 1);
        let mut now = Instant::now();
        let mut record = |pace: &mut Pace, samples: u32, n: u32, each: Duration| {
            for _ in 0..n {
                now += each;
                pace.begin_frame(now, samples, (0, 0));
            }
        };
        // A video's frames take their time.
        record(&mut pace, 16, 10, Duration::from_secs(5));
        assert_eq!(pace.shrink, 1);
        let mut frames = |pace: &mut Pace, n: u32, each: Duration| record(pace, 1, n, each);
        frames(&mut pace, 1000, Duration::from_millis(20));
        assert_eq!(pace.shrink, 1);
        frames(&mut pace, 2, Duration::from_millis(1500));
        assert_eq!(pace.shrink, 4);
        assert!(pace.most(512, 1) <= whole / 4 + 1);
        frames(&mut pace, 400, Duration::from_millis(20));
        assert_eq!(pace.shrink, 4, "eight calm seconds are not enough");
        frames(&mut pace, 100, Duration::from_millis(20));
        assert_eq!(pace.shrink, 2);
        frames(&mut pace, 2000, Duration::from_millis(20));
        assert_eq!(pace.shrink, 1, "never past the first size");
        frames(&mut pace, 100, Duration::from_secs(60));
        assert_eq!(pace.shrink, MOST_SHRINK);
    }

    /// Loading a world, a jump in a replay and the time with ray tracing switched off do not make
    /// the card a slow one. Frames that take as long do, right after such a gap too.
    #[test]
    fn a_gap_between_two_stretches_of_frames_is_not_a_slow_frame() {
        let mut pace = Pace::new(SLOW);
        let mut now = Instant::now();
        let mut shrink_after = |pace: &mut Pace, seconds: f64, stretch: (u32, u32)| {
            now += Duration::from_secs_f64(seconds);
            pace.begin_frame(now, 1, stretch);
            pace.shrink
        };
        assert_eq!(shrink_after(&mut pace, 0.0, (3, 1)), 1);
        assert_eq!(shrink_after(&mut pace, 5.0, (3, 2)), 1, "another world");
        assert_eq!(shrink_after(&mut pace, 5.0, (4, 2)), 1, "a cut");
        pace.stop();
        assert_eq!(
            shrink_after(&mut pace, 5.0, (4, 2)),
            1,
            "switched off and on"
        );
        assert_eq!(shrink_after(&mut pace, 1.5, (4, 2)), 2, "a slow frame");
        assert_eq!(shrink_after(&mut pace, 5.0, (5, 2)), 2, "a cut");
        assert_eq!(shrink_after(&mut pace, 1.5, (5, 2)), 4, "a slow frame");
    }
}
