//! On Vulkan every command encoder is a memory pool of its own, and wgpu-core keeps each encoder it
//! ever made for later. The vendored wgpu-hal lets only the ones used last keep the memory of their
//! recordings (the fourth patch in its AERO-PATCH.md). Otherwise a moment with many submissions in
//! flight, such as the start of a ray traced export, costs their memory for the rest of the
//! session.
//!
//! Runs on the adapter `MC_GPU_ADAPTER` names, otherwise the default one; skips (and says so) where
//! the game does not use Vulkan.
#![cfg(any(windows, target_os = "linux"))]

use mc_render::{Gpu, GpuOptions};
use wgpu::util::DeviceExt as _;

/// The most idle encoders that keep their memory (wgpu-hal's `IDLE_POOLS_KEPT`).
const KEPT: usize = 16;
/// Encoders in flight at once in the test.
const MANY: u64 = 40;

/// The context the game would get, or `None` after saying why it is of no use here.
fn on_vulkan() -> Option<Gpu> {
    match Gpu::headless(4, 4, GpuOptions::default()) {
        Ok(gpu) if gpu.adapter_info().backend == wgpu::Backend::Vulkan => Some(gpu),
        Ok(gpu) => {
            let info = gpu.adapter_info();
            eprintln!("SKIP: not Vulkan ({} on {:?})", info.name, info.backend);
            None
        }
        Err(error) => {
            eprintln!("SKIP: no GPU adapter ({error})");
            None
        }
    }
}

/// Forty encoders in flight at once, round after round: afterwards no more than sixteen of them
/// hold memory, and those that gave it back record again like the others.
#[test]
fn only_the_encoders_used_last_keep_their_memory() {
    let Some(gpu) = on_vulkan() else {
        return;
    };
    for round in 0..4u8 {
        let bytes: Vec<u8> = (0..MANY as u8 * 4)
            .map(|index| index.wrapping_mul(7).wrapping_add(round))
            .collect();
        let source = gpu
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("idle encoders source"),
                contents: &bytes,
                usage: wgpu::BufferUsages::COPY_SRC,
            });
        let target = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("idle encoders target"),
            size: MANY * 4,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let recorded: Vec<wgpu::CommandBuffer> = (0..MANY)
            .map(|index| {
                let mut encoder = gpu
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                encoder.copy_buffer_to_buffer(&source, index * 4, &target, index * 4, 4);
                encoder.finish()
            })
            .collect();
        gpu.queue.submit(recorded);
        target.map_async(wgpu::MapMode::Read, .., |result| {
            result.expect("readback map");
        });
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("readback poll");
        let mapped = target.get_mapped_range(..).expect("readback view");
        assert_eq!(&mapped[..], &bytes[..], "round {round}");
        drop(mapped);
        target.unmap();

        // SAFETY: the device is only asked for a number.
        let idle = unsafe { gpu.device.as_hal::<wgpu::hal::api::Vulkan>() }
            .expect("a Vulkan device")
            .idle_encoders_with_memory();
        assert!((1..=KEPT).contains(&idle), "round {round}: {idle}");
    }
}
