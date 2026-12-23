//! How long this graphics card takes over one see-through triangle in the way of a ray.
//!
//! A ray through leaves, cobwebs or glass stops at every triangle in its way, and the shader looks
//! at the texel there to decide whether it goes on. A scene can put any number of them in the way
//! of every pixel. So the Ray Traced pack limits how many a pixel looks at, and cuts its passes
//! into submissions that end in time even where every pixel reaches that limit
//! (`shaderpack::pace`). How long that takes differs between graphics cards by a factor of a
//! thousand, so it is measured: [`nanoseconds_a_triangle`] times rays through a small hall of
//! crossed quads that never stop one.
//!
//! The same few milliseconds are the start check of a device with ray tracing ([`check`]). A driver
//! can list ray queries, hand out a device with them, and then hang or trace nothing. Tried out
//! before the game uses the device, that costs ray tracing and not the game.

// `RenderError` is large on purpose (see `context.rs`).
#![allow(clippy::result_large_err)]

use std::time::{Duration, Instant};

use wgpu::util::DeviceExt;

use crate::RenderError;

/// Shader source, which [`crate::shader_check`] compiles too.
pub(crate) const WGSL: &str = include_str!("ray_probe.wgsl");

/// Cells along a side of the block of crossed quads that the hall repeats.
const CELLS: u32 = 8;
/// Those blocks along a side of the hall.
const BLOCKS: u32 = 4;
/// Rays of one shader invocation (the shader's `RAYS`).
const RAYS: u32 = 4;
/// Triangles in the way of one of the shader's rays, on average: worked out from the hall and the
/// shader's random numbers, which are the same on every card.
const TRIANGLES_A_RAY: f64 = 32.3;

/// The timed steps, in workgroups along a side: each has four times the work of the one before. The
/// first is a millisecond or two of work on the slowest cards that ray trace.
const STEPS: [u32; 7] = [2, 4, 8, 16, 32, 64, 128];
/// A step this long says how fast the card is. A shorter one says as much about the way there and
/// back, and about how long other programs' work keeps it waiting: several milliseconds each time
/// on a busy card.
const LONG_ENOUGH: Duration = Duration::from_millis(10);
/// No longer step follows one this long, whatever the card.
const TOO_LONG: Duration = Duration::from_millis(100);

/// How long the start check waits for one step before it gives the card up.
const START_PATIENCE: Duration = Duration::from_secs(1);
/// Nanoseconds a triangle past which a card is too slow to ray trace with: a frame would take
/// seconds. The slowest that ray trace in hardware are some thirty times faster.
const TOO_SLOW: f64 = 1000.0;

/// Tries out the ray tracing of a device that was just made with it: it has to trace a few rays,
/// find what is in their way, and be done in time. Takes some tens of milliseconds.
///
/// # Errors
/// [`RenderError::RayTracing`] when it could not; the device is gone then.
pub(crate) fn check(
    device: wgpu::Device,
    queue: wgpu::Queue,
) -> Result<(wgpu::Device, wgpu::Queue), RenderError> {
    let started = Instant::now();
    let trouble = match nanoseconds_a_triangle(&device, &queue, START_PATIENCE) {
        Ok(ns) if ns <= TOO_SLOW => {
            tracing::info!(
                nanoseconds_a_triangle = ns,
                took_ms = started.elapsed().as_secs_f64() * 1000.0,
                "ray tracing: tried out, it works"
            );
            return Ok((device, queue));
        }
        Ok(ns) => format!("it takes {ns:.0} ns over a triangle, too long to ray trace with"),
        Err(error) => error,
    };
    // Letting go of a device that is lost, or still busy, can panic once more.
    let _ = mc_core::panic_scope::contain(move || drop((queue, device)));
    Err(RenderError::RayTracing(trouble))
}

/// Nanoseconds the whole graphics card takes over one see-through triangle in the way of a ray, as
/// low as it was seen to take (other work slows it down). Waits for the card: some tens of
/// milliseconds, and at most `patience` for each of a few steps.
///
/// # Errors
/// What went wrong, in words. The device may be lost.
pub(crate) fn nanoseconds_a_triangle(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    patience: Duration,
) -> Result<f64, String> {
    // Waiting for a device that is lost panics. That is an answer here, not the end of the game.
    mc_core::panic_scope::contain(|| {
        let probe = caught(device, || Probe::new(device, queue, patience))??;
        caught(device, || probe.measure(device, queue, patience))?
    })
    .unwrap_or_else(|panic| {
        let text = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied());
        Err(text
            .unwrap_or("the graphics driver failed")
            .replace('\n', " "))
    })
}

/// Runs `work` inside error scopes: what the device rejects comes back as `Err` instead of reaching
/// its error handler, which ends the process.
pub(crate) fn caught<T>(device: &wgpu::Device, work: impl FnOnce() -> T) -> Result<T, String> {
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let done = work();
    // Every one is popped, innermost first.
    let errors = [
        pollster::block_on(validation.pop()),
        pollster::block_on(memory.pop()),
        pollster::block_on(internal.pop()),
    ];
    match errors.into_iter().flatten().next() {
        Some(error) => Err(error.to_string().replace('\n', " ")),
        None => Ok(done),
    }
}

/// Where number `index` of the cells of a cube is, `side` of them along each side.
fn place_in_cube(index: u32, side: u32) -> [f32; 3] {
    [index % side, index / side % side, index / side / side].map(|c| c as f32)
}

/// The triangles of one block of the hall, corner by corner: two crossed quads in every cell, each
/// drawn from both sides, as cobwebs and tall grass are.
fn block_corners() -> Vec<[f32; 3]> {
    let mut corners = Vec::with_capacity((CELLS.pow(3) * 24) as usize);
    for cell in 0..CELLS.pow(3) {
        let [x, y, z] = place_in_cube(cell, CELLS);
        for (from, to) in [(0.1, 0.9), (0.9, 0.1)] {
            let quad = [
                [x + from, y, z + 0.1],
                [x + to, y, z + 0.9],
                [x + to, y + 1.0, z + 0.9],
                [x + from, y + 1.0, z + 0.1],
            ];
            corners.extend([0, 1, 2, 2, 3, 0, 0, 3, 2, 2, 1, 0].map(|i: usize| quad[i]));
        }
    }
    corners
}

/// Rays that a dispatch of `side` x `side` workgroups sends.
fn rays(side: u32) -> f64 {
    f64::from(side * 8) * f64::from(side * 8) * f64::from(RAYS)
}

/// Nanoseconds a ray, from longer and longer [`STEPS`] until one says enough about the card; `time`
/// does one of so many workgroups along a side and says how long it took.
///
/// Nothing makes a step faster than its work, so each gives a number that is not too low, and the
/// lowest is nearest the truth.
fn nanoseconds_a_ray(mut time: impl FnMut(u32) -> Result<Duration, String>) -> Result<f64, String> {
    let mut lowest = f64::INFINITY;
    let mut last: Option<Duration> = None;
    let mut grew = 0;
    for side in STEPS {
        // Twice, and the faster one counts: other programs draw too.
        let took = time(side)?.min(time(side)?);
        let a_ray = took.as_secs_f64() * 1e9 / rays(side);
        lowest = lowest.min(a_ray);
        // Four times the work of the step before. A time that did not grow with it, or grew much
        // more, went by waiting for other programs' work. That it grew right twice in a row is no
        // accident.
        let grows = last.is_some_and(|last| took >= last * 5 / 2) && a_ray <= lowest * 1.25;
        grew = if grows { grew + 1 } else { 0 };
        if took >= TOO_LONG || (took >= LONG_ENOUGH && grew >= 2) {
            break;
        }
        last = Some(took);
    }
    Ok(lowest)
}

/// Waits until the card is done with `submission`.
fn wait(
    device: &wgpu::Device,
    submission: wgpu::SubmissionIndex,
    patience: Duration,
) -> Result<(), String> {
    device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(patience),
        })
        .map(|_| ())
        .map_err(|error| match error {
            wgpu::PollError::Timeout => {
                format!("it was not done with a small test after {patience:?}")
            }
            other => other.to_string(),
        })
}

/// The hall and the pass that sends rays through it.
struct Probe {
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
    looked_at: wgpu::Buffer,
}

impl Probe {
    /// Builds the hall and waits for it.
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, patience: Duration) -> Result<Self, String> {
        let corners = block_corners();
        let vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ray probe triangles"),
            contents: bytemuck::cast_slice(&corners),
            usage: wgpu::BufferUsages::BLAS_INPUT | wgpu::BufferUsages::STORAGE,
        });
        // As the terrain's own see-through layers are built (`terrain::rt`).
        let size = wgpu::BlasTriangleGeometrySizeDescriptor {
            vertex_format: wgpu::VertexFormat::Float32x3,
            vertex_count: corners.len() as u32,
            index_format: None,
            index_count: None,
            flags: wgpu::AccelerationStructureGeometryFlags::empty(),
        };
        let blas = device.create_blas(
            &wgpu::CreateBlasDescriptor {
                label: Some("ray probe block"),
                flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
                update_mode: wgpu::AccelerationStructureUpdateMode::Build,
            },
            wgpu::BlasGeometrySizeDescriptors::Triangles {
                descriptors: vec![size.clone()],
            },
        );
        let mut hall = device.create_tlas(&wgpu::CreateTlasDescriptor {
            label: Some("ray probe hall"),
            max_instances: BLOCKS.pow(3),
            flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
            update_mode: wgpu::AccelerationStructureUpdateMode::Build,
        });
        for block in 0..BLOCKS.pow(3) {
            let [x, y, z] = place_in_cube(block, BLOCKS).map(|b| b * CELLS as f32);
            #[rustfmt::skip]
            let place = [
                1.0, 0.0, 0.0, x,
                0.0, 1.0, 0.0, y,
                0.0, 0.0, 1.0, z,
            ];
            hall[block as usize] = Some(wgpu::TlasInstance::new(&blas, place, block, 0xff));
        }
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("ray probe build"),
        });
        enc.build_acceleration_structures(
            std::iter::once(&wgpu::BlasBuildEntry {
                blas: &blas,
                geometry: wgpu::BlasGeometries::TriangleGeometries(vec![
                    wgpu::BlasTriangleGeometry {
                        size: &size,
                        vertex_buffer: &vertices,
                        first_vertex: 0,
                        vertex_stride: std::mem::size_of::<[f32; 3]>() as u64,
                        index_buffer: None,
                        first_index: None,
                        transform_buffer: None,
                        transform_buffer_offset: None,
                    },
                ]),
            }),
            std::iter::once(&hall),
        );
        wait(device, queue.submit(Some(enc.finish())), patience)?;

        let looked_at = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ray probe count"),
            size: 4,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ray probe"),
            source: wgpu::ShaderSource::Wgsl(WGSL.into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("ray probe"),
            layout: None,
            module: &module,
            entry_point: Some("cs_probe"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ray probe"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: hall.as_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: vertices.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: looked_at.as_entire_binding(),
                },
            ],
        });
        Ok(Self {
            pipeline,
            group,
            looked_at,
        })
    }

    /// Nanoseconds a triangle.
    fn measure(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        patience: Duration,
    ) -> Result<f64, String> {
        let mut sent = 0.0;
        let ns = nanoseconds_a_ray(|side| {
            sent += rays(side);
            self.time(device, queue, side, patience)
        })?;
        let a_ray = f64::from(self.count(device, queue, patience)?) / sent;
        if !(TRIANGLES_A_RAY / 2.0..=TRIANGLES_A_RAY * 2.0).contains(&a_ray) {
            return Err(format!(
                "its rays met {a_ray:.1} triangles each, where {TRIANGLES_A_RAY} are in their way"
            ));
        }
        Ok(ns / a_ray)
    }

    /// One dispatch of `side` x `side` workgroups, from handing it over to hearing that it is done.
    fn time(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        side: u32,
        patience: Duration,
    ) -> Result<Duration, String> {
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("ray probe step"),
        });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("ray probe step"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.group, &[]);
            pass.dispatch_workgroups(side, side, 1);
        }
        let commands = enc.finish();
        let started = Instant::now();
        wait(device, queue.submit(Some(commands)), patience)?;
        Ok(started.elapsed())
    }

    /// Triangles that every ray so far has met, all together.
    fn count(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        patience: Duration,
    ) -> Result<u32, String> {
        let copy = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ray probe count (copy)"),
            size: 4,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("ray probe count"),
        });
        enc.copy_buffer_to_buffer(&self.looked_at, 0, &copy, 0, 4);
        let submission = queue.submit(Some(enc.finish()));
        let (tell, told) = std::sync::mpsc::channel();
        copy.map_async(wgpu::MapMode::Read, .., move |mapped| {
            let _ = tell.send(mapped);
        });
        wait(device, submission, patience)?;
        told.try_recv()
            .map_err(|_| "the driver did not hand the result over".to_owned())?
            .map_err(|error| error.to_string())?;
        let bytes = copy
            .get_mapped_range(..)
            .map_err(|error| error.to_string())?;
        Ok(bytemuck::pod_read_unaligned(&bytes[..4]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Gpu, GpuOptions};

    #[test]
    fn the_hall_is_the_one_the_shader_sends_its_rays_through() {
        assert!(WGSL.contains(&format!("const RAYS: u32 = {RAYS}u;")));
        assert!(WGSL.contains(&format!(
            "const HALL: f32 = {:.1};",
            (CELLS * BLOCKS) as f32
        )));
        let corners = block_corners();
        // Two quads a cell, from both sides, two triangles each.
        assert_eq!(corners.len(), (CELLS.pow(3) * 2 * 2 * 2 * 3) as usize);
        for corner in corners {
            assert!(corner.iter().all(|c| (0.0..=CELLS as f32).contains(c)));
        }
        // Every triangle's count fits the shader's u32 counter, all steps together.
        let all: f64 = STEPS.iter().map(|&side| 2.0 * rays(side)).sum();
        assert!(all * TRIANGLES_A_RAY * 2.0 < f64::from(u32::MAX), "{all}");
    }

    /// What the steps say of a card that takes `a_ray` nanoseconds over a ray, each step waiting
    /// for `wait` first; and the longest step it was given.
    fn timed(a_ray: f64, wait: impl Fn(u32) -> Duration) -> (f64, Duration) {
        let (mut tries, mut longest) = (0, Duration::ZERO);
        let ns = nanoseconds_a_ray(|side| {
            tries += 1;
            let work = Duration::from_secs_f64(rays(side) * a_ray * 1e-9);
            longest = longest.max(work);
            Ok(work + wait(tries))
        });
        (ns.expect("a time"), longest)
    }

    /// From the fastest cards to the slowest: the time a ray comes out right, and no step is long.
    #[test]
    fn the_steps_fit_the_card() {
        let there_and_back = |_| Duration::from_micros(80);
        for a_ray in [1.0, 3.0, 20.0, 150.0, 1_000.0, 3_000.0] {
            let (ns, longest) = timed(a_ray, there_and_back);
            assert!(ns >= a_ray && ns < a_ray * 1.1, "{a_ray}: {ns}");
            assert!(longest < Duration::from_millis(200), "{a_ray}: {longest:?}");
        }
    }

    /// Other programs' work in front of every step, or of some, does not make a fast card slow.
    #[test]
    fn a_busy_card_is_not_taken_for_a_slow_one() {
        let ms = |ms: u64| Duration::from_millis(ms);
        let (ns, _) = timed(3.0, |_| ms(5));
        assert!(ns < 3.0 * 2.0, "always 5 ms late: {ns}");
        // Both tries of one step, or of two in a row, whichever they are.
        for steps in 1..=2 {
            for first in 0..7 {
                let late = |tries| (first..first + steps).contains(&((tries - 1) / 2));
                let (ns, _) = timed(3.0, |tries| ms(if late(tries) { 12 } else { 0 }));
                assert!(ns < 3.0 * 2.0, "{steps} late from step {first} on: {ns}");
            }
        }
        // Every try, by 3 to 12 ms as chance has it.
        for seed in 0..2000_u32 {
            let late = |tries: u32| {
                ms(3 + u64::from((seed * 64 + tries).wrapping_mul(0x9e37_79b9) >> 16) % 10)
            };
            let (ns, _) = timed(3.0, late);
            assert!(ns < 3.0 * 2.5, "seed {seed}: {ns}");
        }
    }

    /// The check passes on a card that ray traces, and says how fast it is in a believable number.
    #[test]
    fn a_card_that_ray_traces_passes() {
        let Ok(gpu) = Gpu::headless_ray_tracing(16, 16, GpuOptions::default()) else {
            eprintln!("no GPU adapter; skipped");
            return;
        };
        if !gpu.supports_ray_tracing() {
            eprintln!("no ray tracing here; skipped");
            return;
        }
        for _ in 0..3 {
            let started = Instant::now();
            let ns = nanoseconds_a_triangle(&gpu.device, &gpu.queue, Duration::from_secs(5))
                .expect("a card that ray traces");
            eprintln!(
                "{}: {ns:.4} ns a triangle, measured in {:?}",
                gpu.adapter().get_info().name,
                started.elapsed()
            );
            assert!(ns > 1e-4 && ns < TOO_SLOW, "{ns}");
        }
    }

    /// A device that is gone gives an error to the caller: no panic gets out, and none is taken for
    /// the end of the game.
    #[test]
    fn a_device_that_is_gone_is_an_error() {
        let Ok(gpu) = Gpu::headless_ray_tracing(16, 16, GpuOptions::default()) else {
            eprintln!("no GPU adapter; skipped");
            return;
        };
        if !gpu.supports_ray_tracing() {
            eprintln!("no ray tracing here; skipped");
            return;
        }
        let (device, queue) = Gpu::request_device(gpu.adapter(), true).expect("a second device");
        device.destroy();
        let refused = check(device, queue);
        assert!(
            matches!(refused, Err(RenderError::RayTracing(_))),
            "{refused:?}"
        );
        // One that never comes back in time, too.
        let (device, queue) = Gpu::request_device(gpu.adapter(), true).expect("a third device");
        let late = nanoseconds_a_triangle(&device, &queue, Duration::ZERO);
        assert!(late.is_err(), "{late:?}");
    }
}
