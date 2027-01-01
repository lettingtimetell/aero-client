//! DirectX 12 buffer-texture copies on a device that reports no
//! `UnrestrictedBufferTextureCopyPitchSupported`, as Windows 10's D3D12 runtime does (forced here
//! through the vendored wgpu-hal's `TEST_ONLY_RESTRICTED_COPY_PITCH`; see its AERO-PATCH.md).
//! There a copy from a buffer offset that is not a multiple of 512 goes through an intermediate
//! buffer of its own. The vendored wgpu-hal gives each one back to the allocator once the GPU is
//! done with it, so any number of such copies leaves the allocator where it started, and the
//! texels still arrive. The block atlas's animation batches start every record at a multiple of
//! 512 bytes, so their copies need no intermediate buffer, and they land the same texels as plain
//! queue writes.
//!
//! Its own test binary, so the switch and the forced DirectX 12 reach no other test. Runs on the
//! DirectX 12 adapter `MC_GPU_ADAPTER` names, otherwise the default one; skips (and says so)
//! where DirectX 12 cannot be opened.
#![cfg(windows)]

use std::sync::atomic::Ordering;
use std::sync::Once;

use mc_assets::AtlasAnimationUpload;
use mc_render::atlas_transfer::{AtlasStaging, AtlasTransferBatch};
use mc_render::{Gpu, GpuOptions};
use wgpu::util::DeviceExt as _;

/// The name the allocator's report gives an intermediate buffer: wgpu-hal makes them unlabeled.
const INTERMEDIATE: &str = "Unlabeled buffer";

/// A headless context on DirectX 12 with Windows 10's copy rules, or `None` after saying why not.
fn restricted_dx12() -> Option<Gpu> {
    static SWITCHES: Once = Once::new();
    SWITCHES.call_once(|| {
        // Read when an adapter is opened, so set before this process opens its first one.
        wgpu::hal::dx12::TEST_ONLY_RESTRICTED_COPY_PITCH.store(true, Ordering::SeqCst);
        std::env::set_var(mc_render::context::GPU_BACKEND_ENV, "dx12");
    });
    match Gpu::headless(4, 4, GpuOptions::default()) {
        Ok(gpu) if gpu.adapter_info().backend == wgpu::Backend::Dx12 => {
            println!("DirectX 12 adapter: {}", gpu.adapter_info().name);
            Some(gpu)
        }
        Ok(gpu) => {
            let info = gpu.adapter_info();
            eprintln!(
                "SKIP: no DirectX 12 adapter ({} on {:?})",
                info.name, info.backend
            );
            None
        }
        Err(error) => {
            eprintln!("SKIP: no GPU adapter ({error})");
            None
        }
    }
}

/// The allocator's live bytes and its live allocations named as intermediate buffers are.
fn allocator(gpu: &Gpu) -> (u64, usize) {
    let report = gpu
        .device
        .generate_allocator_report()
        .expect("a DirectX 12 device reports its allocator");
    let intermediate = report
        .allocations
        .iter()
        .filter(|allocation| allocation.name == INTERMEDIATE)
        .count();
    (report.total_allocated_bytes, intermediate)
}

fn extent(width: u32, height: u32) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}

fn texture(gpu: &Gpu, width: u32, height: u32, mips: u32) -> wgpu::Texture {
    gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("restricted copy target"),
        size: extent(width, height),
        mip_level_count: mips,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

/// One mip level's texels, tightly packed (`width` x `height` at that level).
fn read(gpu: &Gpu, texture: &wgpu::Texture, mip: u32) -> Vec<u8> {
    let width = (texture.width() >> mip).max(1);
    let height = (texture.height() >> mip).max(1);
    let row_bytes = width * 4;
    let stride = row_bytes.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("restricted copy readback"),
        size: u64::from(stride) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: mip,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: Some(height),
            },
        },
        extent(width, height),
    );
    gpu.queue.submit([encoder.finish()]);
    let (sender, receiver) = std::sync::mpsc::channel();
    buffer.map_async(wgpu::MapMode::Read, .., move |result| {
        sender.send(result).expect("readback receiver");
    });
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("readback poll");
    receiver
        .recv()
        .expect("readback callback")
        .expect("readback map");
    let mapped = buffer.get_mapped_range(..).expect("readback view");
    let mut pixels = Vec::with_capacity((row_bytes * height) as usize);
    for row in 0..height as usize {
        let start = row * stride as usize;
        pixels.extend_from_slice(&mapped[start..start + row_bytes as usize]);
    }
    drop(mapped);
    buffer.unmap();
    pixels
}

/// Copies at buffer offset 256 (a multiple of 4 and of 256, not of 512): encoding them makes one
/// intermediate buffer each, and every one is given back once the GPU is done, round after round;
/// the texels arrive all the same.
#[test]
fn unaligned_copies_give_their_intermediate_buffers_back() {
    const OFFSET: u64 = 256;
    // Bytes per row: D3D12's row pitch alignment, so the region itself needs no restaging.
    const PITCH: u32 = 256;
    const TILE: u32 = 16;
    const SIDE: u32 = 64;
    const ROUNDS: u32 = 8;
    const COPIES: u32 = 64;
    let Some(gpu) = restricted_dx12() else {
        return;
    };
    let target = texture(&gpu, SIDE, SIDE, 1);
    let bytes: Vec<u8> = (0..OFFSET + u64::from(PITCH * TILE))
        .map(|index| (index.wrapping_mul(37).wrapping_add(11) % 251) as u8)
        .collect();
    let source = gpu
        .device
        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("restricted copy source"),
            contents: &bytes,
            usage: wgpu::BufferUsages::COPY_SRC,
        });
    let encode = || {
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        for copy in 0..COPIES {
            let tile = copy % ((SIDE / TILE) * (SIDE / TILE));
            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo {
                    buffer: &source,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: OFFSET,
                        bytes_per_row: Some(PITCH),
                        rows_per_image: None,
                    },
                },
                wgpu::TexelCopyTextureInfo {
                    texture: &target,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: tile % (SIDE / TILE) * TILE,
                        y: tile / (SIDE / TILE) * TILE,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                extent(TILE, TILE),
            );
        }
        // wgpu turns the recorded copies into D3D12 commands here, not at each call, so this is
        // where the intermediate buffers are made.
        encoder.finish()
    };
    let run = |commands: wgpu::CommandBuffer| {
        gpu.queue.submit([commands]);
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("GPU poll");
    };
    // A first round makes whatever the device makes only once.
    run(encode());
    let (start_bytes, start_buffers) = allocator(&gpu);
    let copy_bytes = u64::from(PITCH * (TILE - 1) + TILE * 4);
    for round in 0..ROUNDS {
        let (live_bytes, live_buffers) = allocator(&gpu);
        let commands = encode();
        // Encoded but not submitted: each copy's intermediate buffer is live, so the forced copy
        // rules are in effect.
        let (encoded_bytes, encoded_buffers) = allocator(&gpu);
        assert_eq!(
            encoded_buffers,
            live_buffers + COPIES as usize,
            "round {round}: one intermediate buffer per unaligned copy"
        );
        assert!(
            encoded_bytes >= live_bytes + u64::from(COPIES) * copy_bytes,
            "round {round}: {encoded_bytes} live bytes after encoding, {live_bytes} before"
        );
        run(commands);
    }
    let (end_bytes, end_buffers) = allocator(&gpu);
    println!(
        "{} unaligned copies: {start_bytes} live bytes in the allocator before, {end_bytes} \
         after ({} more); {} intermediate buffers still allocated",
        ROUNDS * COPIES,
        end_bytes.saturating_sub(start_bytes),
        end_buffers.saturating_sub(start_buffers),
    );
    assert_eq!(
        (end_bytes, end_buffers),
        (start_bytes, start_buffers),
        "the intermediate buffers of finished copies must be given back to the allocator"
    );
    let pixels = read(&gpu, &target, 0);
    for y in 0..SIDE {
        for x in 0..SIDE {
            let at = (OFFSET + u64::from(y % TILE * PITCH + x % TILE * 4)) as usize;
            let texel = ((y * SIDE + x) * 4) as usize;
            assert_eq!(
                pixels[texel..texel + 4],
                bytes[at..at + 4],
                "texel ({x}, {y})"
            );
        }
    }
}

const ATLAS_WIDTH: u32 = 64;
const ATLAS_HEIGHT: u32 = 32;
const ATLAS_MIPS: u32 = 4;

fn record(mip: u32, x: u32, y: u32, width: u32, height: u32, seed: u8) -> AtlasAnimationUpload {
    AtlasAnimationUpload {
        mip_level: mip,
        x,
        y,
        width,
        height,
        rgba: (0..width * height * 4)
            .map(|index| seed.wrapping_add((index as u8).wrapping_mul(59)))
            .collect::<Vec<u8>>()
            .into(),
    }
}

fn write(gpu: &Gpu, texture: &wgpu::Texture, upload: &AtlasAnimationUpload) {
    gpu.queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: upload.mip_level,
            origin: wgpu::Origin3d {
                x: upload.x,
                y: upload.y,
                z: 0,
            },
            aspect: wgpu::TextureAspect::All,
        },
        &upload.rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(upload.width * 4),
            rows_per_image: None,
        },
        extent(upload.width, upload.height),
    );
}

/// `upload` written into `levels` on the CPU.
fn apply(levels: &mut [Vec<u8>], upload: &AtlasAnimationUpload) {
    let pitch = (ATLAS_WIDTH >> upload.mip_level) as usize * 4;
    let row_bytes = upload.width as usize * 4;
    let level = &mut levels[upload.mip_level as usize];
    for (row, bytes) in upload.rgba.chunks_exact(row_bytes).enumerate() {
        let start = (upload.y as usize + row) * pitch + upload.x as usize * 4;
        level[start..start + row_bytes].copy_from_slice(bytes);
    }
}

/// Animation batches through the persistent staging belt, flush after flush: no copy makes an
/// intermediate buffer, and every texel at every mip level is what plain queue writes leave.
#[test]
fn atlas_batches_need_no_intermediate_buffer_and_land_the_same_texels() {
    let Some(gpu) = restricted_dx12() else {
        return;
    };
    let batched = texture(&gpu, ATLAS_WIDTH, ATLAS_HEIGHT, ATLAS_MIPS);
    let written = texture(&gpu, ATLAS_WIDTH, ATLAS_HEIGHT, ATLAS_MIPS);
    let mut expected = Vec::new();
    for mip in 0..ATLAS_MIPS {
        let initial = record(
            mip,
            0,
            0,
            ATLAS_WIDTH >> mip,
            ATLAS_HEIGHT >> mip,
            (mip as u8).wrapping_mul(23),
        );
        write(&gpu, &batched, &initial);
        write(&gpu, &written, &initial);
        expected.push(initial.rgba.to_vec());
    }
    gpu.queue.submit([]);
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("GPU poll");
    let mut staging = AtlasStaging::new(&gpu);
    for flush in 0..4_u8 {
        let seed = flush.wrapping_mul(41);
        // A 16x16 sprite's levels, then one-row, odd-sized and full-width records; none of a
        // flush's records overlap.
        let records = vec![
            record(0, 16, 0, 16, 16, seed),
            record(1, 8, 0, 8, 8, seed ^ 0x11),
            record(2, 4, 0, 4, 4, seed ^ 0x22),
            record(3, 2, 0, 2, 2, seed ^ 0x33),
            record(0, 3, 3, 7, 1, seed ^ 0x44),
            record(0, 33, 5, 13, 9, seed ^ 0x55),
            record(0, 0, 20, 64, 2, seed ^ 0x66),
            record(1, 20, 2, 3, 5, seed ^ 0x77),
            record(3, 5, 1, 1, 1, seed ^ 0x88),
        ];
        let (_, live_buffers) = allocator(&gpu);
        let mut batch = AtlasTransferBatch::new_with_staging(&gpu, &mut staging, &records, false)
            .expect("a valid animation batch");
        for (index, upload) in records.iter().enumerate() {
            batch.copy_to(index, &batched, false);
            write(&gpu, &written, upload);
            apply(&mut expected, upload);
        }
        let stats = batch.finish(&gpu);
        assert_eq!(stats.copy_commands, records.len() as u64);
        // Just submitted: an intermediate buffer would still be live until the GPU is done.
        assert_eq!(
            allocator(&gpu).1,
            live_buffers,
            "flush {flush}: an atlas copy went through an intermediate buffer"
        );
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("GPU poll");
    }
    for mip in 0..ATLAS_MIPS {
        let plain = read(&gpu, &written, mip);
        assert_eq!(plain, expected[mip as usize], "plain writes, mip {mip}");
        assert_eq!(read(&gpu, &batched, mip), plain, "atlas batches, mip {mip}");
    }
}
