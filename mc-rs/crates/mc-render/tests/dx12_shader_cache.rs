//! DirectX 12's compiled shaders kept on disk between starts
//! ([`mc_render::context::set_dx12_shader_cache_dir`], the vendored wgpu-hal's patch): a device
//! loads what an earlier device compiled and draws the same; a damaged, cut short, old or foreign
//! entry is compiled again and replaced; the folder is kept small; with no folder nothing is kept.
//!
//! On WARP, the software DirectX 12 device every Windows has, so no real GPU is touched. Skips
//! (and says so) where WARP cannot be opened.
#![cfg(windows)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use mc_render::context::set_dx12_shader_cache_dir;

const SIZE: u32 = 4;
const SHADER: &str = "
@vertex
fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((index << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(index & 2u) * 2.0 - 1.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

@fragment
fn fs() -> @location(0) vec4<f32> {
    return vec4<f32>(0.2, 0.4, 0.6, 1.0);
}
";

/// A new WARP device (its own in-memory shader cache), or `None` where WARP cannot be opened.
fn warp() -> Option<(wgpu::Device, wgpu::Queue)> {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::DX12;
    // The flags of a release build. A debug build's (`InstanceFlags::DEBUG`) make FXC write debug
    // information, which differs in every compile; without it a compile gives the same bytes
    // every time, which is how a replaced entry is told from a kept one.
    descriptor.flags = wgpu::InstanceFlags::empty();
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::None,
        compatible_surface: None,
        force_fallback_adapter: true,
        apply_limit_buckets: false,
    }))
    .ok()?;
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
}

/// Make the pipeline on a new device, draw a triangle over the whole target, and read back the
/// middle pixel.
fn draw() -> [u8; 4] {
    let (device, queue) = warp().expect("WARP opened before");
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("shader cache test"),
        source: wgpu::ShaderSource::Wgsl(SHADER.into()),
    });
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("shader cache test"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(format.into())],
        }),
        multiview_mask: None,
        cache: None,
    });
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    // Rows of 256 bytes, as a texture copy needs.
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 256 * u64::from(SIZE),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipeline);
        pass.draw(0..3, 0..1);
    }
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: None,
            },
        },
        wgpu::Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([encoder.finish()]);
    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, |result| result.expect("map"));
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let bytes = slice.get_mapped_range().expect("mapped");
    let at = (SIZE / 2 * 256 + SIZE / 2 * 4) as usize;
    [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]
}

/// The entries in `dir`: name, bytes and modification time.
fn entries(dir: &Path) -> BTreeMap<String, (Vec<u8>, SystemTime)> {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "bin"))
                .map(|entry| {
                    let path = entry.path();
                    let modified = entry
                        .metadata()
                        .and_then(|meta| meta.modified())
                        .expect("mtime");
                    (
                        entry.file_name().to_string_lossy().into_owned(),
                        (fs::read(&path).expect("read"), modified),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A file of `len` bytes, last changed `age` ago.
fn aged_file(path: &Path, len: u64, age: Duration) {
    let file = fs::File::create(path).expect("create");
    file.set_len(len).expect("size");
    file.set_modified(SystemTime::now() - age).expect("mtime");
}

fn expected_pixel(pixel: [u8; 4]) {
    let expected = [51, 102, 153, 255];
    assert!(
        pixel.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1),
        "drawn {pixel:?}, expected {expected:?}"
    );
}

/// A way to damage a kept entry, and its name.
type Damage = (&'static str, fn(&mut Vec<u8>));

#[test]
fn compiled_shaders_are_kept_loaded_and_replaced_when_damaged() {
    if warp().is_none() {
        eprintln!("skip: WARP (DirectX 12) could not be opened here");
        return;
    }
    let root = tempfile::tempdir().expect("tempdir");
    let dir: PathBuf = root.path().join("dx12-shaders");
    fs::create_dir_all(&dir).expect("dir");
    // What an older client left: three big entries, a temporary file of a start that stopped
    // while writing, and one being written now. Past the size cap, the oldest entries go until a
    // quarter of it is free; the stale temporary file goes, the fresh one stays.
    const MIB: u64 = 1 << 20;
    aged_file(
        &dir.join("old-1.bin"),
        30 * MIB,
        Duration::from_secs(3 * 86_400),
    );
    aged_file(
        &dir.join("old-2.bin"),
        30 * MIB,
        Duration::from_secs(2 * 86_400),
    );
    aged_file(
        &dir.join("old-3.bin"),
        30 * MIB,
        Duration::from_secs(86_400),
    );
    aged_file(&dir.join("left.1-0.tmp"), 10, Duration::from_secs(2 * 3600));
    aged_file(&dir.join("fresh.2-0.tmp"), 10, Duration::ZERO);
    set_dx12_shader_cache_dir(Some(dir.clone()));

    // The first device compiles and keeps every shader it compiled.
    expected_pixel(draw());
    assert!(!dir.join("old-1.bin").exists() && !dir.join("old-2.bin").exists());
    assert!(dir.join("old-3.bin").exists(), "under the cap again");
    assert!(
        !dir.join("left.1-0.tmp").exists(),
        "a stale temporary file goes"
    );
    assert!(dir.join("fresh.2-0.tmp").exists(), "a fresh one stays");
    fs::remove_file(dir.join("old-3.bin")).expect("remove");
    fs::remove_file(dir.join("fresh.2-0.tmp")).expect("remove");
    let kept = entries(&dir);
    assert!(
        kept.len() >= 2,
        "at least the vertex and fragment shaders: {:?}",
        kept.keys()
    );
    for (name, (bytes, _)) in &kept {
        assert!(bytes.starts_with(b"AERODXSC"), "{name}");
        assert!(bytes[40..].starts_with(b"DXBC"), "{name}: DXBC bytecode");
    }

    // A new device loads them: nothing is written again, and it draws the same.
    expected_pixel(draw());
    assert_eq!(entries(&dir), kept, "loaded, not compiled again");

    // Damaged entries are compiled again and replaced: a changed bytecode byte, a file cut
    // short, another format version, a file written for another key.
    let damages: [Damage; 4] = [
        ("bytecode", |bytes| {
            let last = bytes.len() - 1;
            bytes[last] ^= 0x5a;
        }),
        ("cut short", |bytes| bytes.truncate(30)),
        ("version", |bytes| bytes[8] = bytes[8].wrapping_add(1)),
        ("key", |bytes| bytes[12] ^= 0x01),
    ];
    for (what, damage) in damages {
        for (name, (bytes, _)) in &kept {
            let mut damaged = bytes.clone();
            damage(&mut damaged);
            fs::write(dir.join(name), damaged).expect("damage");
        }
        expected_pixel(draw());
        let replaced = entries(&dir);
        assert_eq!(
            replaced.keys().collect::<Vec<_>>(),
            kept.keys().collect::<Vec<_>>(),
            "{what}"
        );
        for (name, (bytes, _)) in &kept {
            assert_eq!(&replaced[name].0, bytes, "{what}: {name} compiled again");
        }
    }

    // No folder: nothing is kept.
    set_dx12_shader_cache_dir(None);
    fs::remove_dir_all(&dir).expect("remove");
    expected_pixel(draw());
    assert!(!dir.exists(), "nothing kept without a folder");
}
