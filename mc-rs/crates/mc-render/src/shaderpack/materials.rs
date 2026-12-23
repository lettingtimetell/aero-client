//! The Ray Traced pack's material atlases on the GPU: a resource pack's normal and specular maps,
//! laid out like the block atlas (`mc_assets::pbr` builds them). While the pack runs and the pack
//! stack has any, the glue uploads them a part a frame ([`MaterialUpload`]) and hands them to the
//! core ([`super::ShaderCore::set_materials`]). Without them the pack binds a 1x1 stand-in and
//! reads neither.

use std::sync::atomic::{AtomicU64, Ordering};

use mc_assets::pbr;

use super::raytrace::caught;
use crate::Gpu;

/// What the maps say, for the pack's shader ([`super::raytrace::shader_source`]).
pub const WGSL: &str = include_str!("materials.wgsl");

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// The most bytes [`MaterialUpload::step`] writes. The atlases of a very large pack take 213 to 427
/// MiB, which would stop the game for up to a tenth of a second if one frame wrote them all.
const BYTES_PER_STEP: usize = 4 << 20;

/// The material atlases on the GPU.
pub struct MaterialAtlases {
    /// The normal's x and y, the occlusion and the smoothness: may be filtered.
    pub(crate) surface: wgpu::TextureView,
    /// The reflectance code: must not be.
    pub(crate) reflectance: wgpu::TextureView,
    atlas: (u32, u32),
    skipped_levels: u32,
    id: u64,
}

impl std::fmt::Debug for MaterialAtlases {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MaterialAtlases")
            .field("atlas", &self.atlas)
            .field("skipped_levels", &self.skipped_levels)
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl MaterialAtlases {
    /// The size of the block atlas they line up with. With another one they are not used.
    #[must_use]
    pub fn atlas_size(&self) -> (u32, u32) {
        self.atlas
    }

    /// How many of the block atlas's first mip levels they leave out.
    #[must_use]
    pub fn skipped_levels(&self) -> u32 {
        self.skipped_levels
    }

    /// Unique per upload (bind groups over them are rebuilt when it changes).
    #[must_use]
    pub fn id(&self) -> u64 {
        self.id
    }
}

/// Material atlases on their way to the GPU, a part a frame.
pub struct MaterialUpload {
    built: pbr::MaterialAtlases,
    surface: wgpu::Texture,
    reflectance: wgpu::Texture,
    /// The level to write next, counted over both atlases (first all of `surface`), and its row.
    next: (usize, u32),
}

impl std::fmt::Debug for MaterialUpload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MaterialUpload")
            .field("atlas", &self.built.atlas)
            .field("next", &self.next)
            .finish_non_exhaustive()
    }
}

impl MaterialUpload {
    /// Makes the textures; [`Self::step`] fills them.
    ///
    /// # Errors
    ///
    /// What the graphics driver has against them: most likely, no memory is left.
    pub fn start(gpu: &Gpu, built: pbr::MaterialAtlases) -> Result<MaterialUpload, String> {
        let make = |label, levels: usize, format| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: built.width,
                    height: built.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: levels as u32,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let (surface, reflectance) = caught(gpu, || {
            (
                make(
                    "shaderpack/raytrace surface atlas",
                    built.surface.len(),
                    wgpu::TextureFormat::Rgba8Unorm,
                ),
                make(
                    "shaderpack/raytrace reflectance atlas",
                    built.reflectance.len(),
                    wgpu::TextureFormat::R8Unorm,
                ),
            )
        })?;
        Ok(MaterialUpload {
            built,
            surface,
            reflectance,
            next: (0, 0),
        })
    }

    /// How many sprites have a normal map and how many a specular map.
    #[must_use]
    pub fn maps(&self) -> (usize, usize) {
        self.built.maps
    }

    /// The atlases' own size.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.built.width, self.built.height)
    }

    /// Writes the next part (about [`BYTES_PER_STEP`]) and gives the atlases after the last one.
    ///
    /// # Errors
    ///
    /// What the graphics driver has against it.
    pub fn step(&mut self, gpu: &Gpu) -> Result<Option<MaterialAtlases>, String> {
        self.step_within(gpu, BYTES_PER_STEP)
    }

    /// [`Self::step`] with another limit (at least one row is written).
    fn step_within(
        &mut self,
        gpu: &Gpu,
        mut bytes: usize,
    ) -> Result<Option<MaterialAtlases>, String> {
        let done = caught(gpu, || loop {
            let Some(written) = self.write_rows(gpu, bytes) else {
                return true;
            };
            bytes = bytes.saturating_sub(written);
            if bytes == 0 {
                return false;
            }
        })?;
        Ok(done.then(|| {
            let view = |t: &wgpu::Texture| t.create_view(&wgpu::TextureViewDescriptor::default());
            MaterialAtlases {
                surface: view(&self.surface),
                reflectance: view(&self.reflectance),
                atlas: self.built.atlas,
                skipped_levels: self.built.skipped_levels,
                id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            }
        }))
    }

    /// Writes rows of one level, about `bytes` of them, and gives how many bytes they were; `None`
    /// when there is nothing left.
    fn write_rows(&mut self, gpu: &Gpu, bytes: usize) -> Option<usize> {
        let (part, row) = self.next;
        let first = self.built.surface.len();
        let (texture, level, texel, data) = if let Some(data) = self.built.surface.get(part) {
            (&self.surface, part, 4, data)
        } else {
            let level = part - first;
            (
                &self.reflectance,
                level,
                1,
                self.built.reflectance.get(level)?,
            )
        };
        let width = (self.built.width >> level).max(1);
        let height = (self.built.height >> level).max(1);
        let stride = width as usize * texel;
        let rows = (bytes / stride).clamp(1, (height - row) as usize);
        let start = row as usize * stride;
        let mut destination = texture.as_image_copy();
        destination.mip_level = level as u32;
        destination.origin.y = row;
        gpu.queue.write_texture(
            destination,
            &data[start..start + rows * stride],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride as u32),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width,
                height: rows as u32,
                depth_or_array_layers: 1,
            },
        );
        let row = row + rows as u32;
        self.next = if row == height {
            (part + 1, 0)
        } else {
            (part, row)
        };
        Some(rows * stride)
    }
}

impl Drop for MaterialUpload {
    /// Gives the atlases' memory back on a thread of its own: hundreds of megabytes take the
    /// system milliseconds, which would be a longer frame.
    fn drop(&mut self) {
        let levels = (
            std::mem::take(&mut self.built.surface),
            std::mem::take(&mut self.built.reflectance),
        );
        let thread = std::thread::Builder::new().name("rt-materials-free".to_owned());
        // Without a thread they were freed here.
        let _ = thread.spawn(move || drop(levels));
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A device, or `None` (the test is skipped) where there is no graphics adapter.
    pub(in crate::shaderpack) fn device() -> Option<Gpu> {
        let gpu = Gpu::headless(8, 8, crate::GpuOptions::default()).ok();
        if gpu.is_none() {
            eprintln!("SKIP: no usable graphics adapter");
        }
        gpu
    }

    /// Runs the compute shader `source` (entry point `cs`, `out` at binding 0, `textures` from
    /// binding 1 on) once for every `size` and gives the `words` words of `out`.
    pub(in crate::shaderpack) fn run(
        gpu: &Gpu,
        source: &str,
        textures: &[&wgpu::TextureView],
        size: (u32, u32),
        words: usize,
    ) -> Vec<u32> {
        let module = gpu
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("material maps test"),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
        let pipeline = gpu
            .device
            .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("material maps test"),
                layout: None,
                module: &module,
                entry_point: Some("cs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            });
        let bytes = words as u64 * 4;
        let buffer = |usage| {
            gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("material maps test"),
                size: bytes,
                usage,
                mapped_at_creation: false,
            })
        };
        let out = buffer(wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
        let staging = buffer(wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ);
        let mut entries = vec![wgpu::BindGroupEntry {
            binding: 0,
            resource: out.as_entire_binding(),
        }];
        entries.extend(
            textures
                .iter()
                .zip(1..)
                .map(|(view, binding)| wgpu::BindGroupEntry {
                    binding,
                    resource: wgpu::BindingResource::TextureView(view),
                }),
        );
        let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("material maps test"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &entries,
        });
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(size.0, size.1, 1);
        }
        encoder.copy_buffer_to_buffer(&out, 0, &staging, 0, bytes);
        gpu.queue.submit([encoder.finish()]);
        staging.map_async(wgpu::MapMode::Read, .., |result| result.expect("mapped"));
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("the device answers");
        let mapped = staging.get_mapped_range(..).expect("mapped");
        bytemuck::cast_slice(&mapped).to_vec()
    }

    /// Where a normal map's texel points, as the format says: 128 is straight out of the surface,
    /// red goes from 0 (left) to 255 (right) and green from 0 (up, toward the top of the texture)
    /// to 255 (down).
    #[test]
    fn a_normal_maps_green_goes_from_up_to_down() {
        let Some(gpu) = device() else { return };
        let texels: [[u32; 2]; 7] = [
            [128, 128],
            [255, 128],
            [0, 128],
            [128, 0],
            [128, 255],
            [218, 38],
            [255, 255],
        ];
        let body: String = texels
            .iter()
            .enumerate()
            .map(|(i, [r, g])| {
                format!(
                    "{{ let n = map_normal(vec2<f32>({r}.0, {g}.0) / 255.0); \
                     out[{i}] = vec4<f32>(n, 0.0); }}\n"
                )
            })
            .collect();
        let source = format!(
            "{WGSL}\n@group(0) @binding(0) var<storage, read_write> out: array<vec4<f32>>;\n\
             @compute @workgroup_size(1) fn cs() {{\n{body}}}\n"
        );
        let words = run(&gpu, &source, &[], (1, 1), texels.len() * 4);
        let normals: Vec<glam::Vec3> = words
            .chunks_exact(4)
            .map(|n| {
                glam::Vec3::new(
                    f32::from_bits(n[0]),
                    f32::from_bits(n[1]),
                    f32::from_bits(n[2]),
                )
            })
            .collect();
        // Right, up (toward the texture's top), out of the surface.
        let half = 0.5f32.sqrt();
        for (texel, normal, expected) in [
            (0, normals[0], glam::Vec3::Z),
            (1, normals[1], glam::Vec3::X),
            (2, normals[2], glam::Vec3::NEG_X),
            (3, normals[3], glam::Vec3::Y),
            (4, normals[4], glam::Vec3::NEG_Y),
            (5, normals[5], glam::Vec3::new(half, half, 0.0)),
        ] {
            // 128 is half a step off the middle, and near the edge a little x or y is much z.
            let off = (normal - expected).truncate().length();
            assert!(off < 0.01, "{:?}: {normal}, not {expected}", texels[texel]);
            assert!((normal.z - expected.z).abs() < 0.1, "{normal}");
        }
        // Longer than a normal: no square root of a negative number.
        assert_eq!(normals[6], glam::Vec3::new(1.0, -1.0, 0.0));
    }

    /// The reflectance the format's refractive index and absorption give for iron and silver, times
    /// the texture's color; any other metal reflects its color alone.
    #[test]
    fn a_named_metal_has_its_own_reflectance() {
        let Some(gpu) = device() else { return };
        let codes = [230, 237, 229, 238, 255];
        let body: String = codes
            .iter()
            .enumerate()
            .map(|(i, code)| {
                format!(
                    "out[{i}] = vec4<f32>(metal_f0({code}u, vec3<f32>(1.0, 0.5, 0.25)), 0.0);\n"
                )
            })
            .collect();
        let source = format!(
            "{WGSL}\n@group(0) @binding(0) var<storage, read_write> out: array<vec4<f32>>;\n\
             @compute @workgroup_size(1) fn cs() {{\n{body}}}\n"
        );
        let words = run(&gpu, &source, &[], (1, 1), codes.len() * 4);
        let f0 = |n: f32, k: f32| ((n - 1.0).powi(2) + k * k) / ((n + 1.0).powi(2) + k * k);
        let iron = [f0(2.9114, 3.0893), f0(2.9497, 2.9318), f0(2.5845, 2.7670)];
        let silver = [
            f0(0.159_43, 3.9291),
            f0(0.145_12, 3.19),
            f0(0.135_47, 2.3808),
        ];
        for (i, own) in [iron, silver, [1.0; 3], [1.0; 3], [1.0; 3]]
            .iter()
            .enumerate()
        {
            for (c, tint) in [1.0, 0.5, 0.25].iter().enumerate() {
                let got = f32::from_bits(words[i * 4 + c]);
                assert!((got - own[c] * tint).abs() < 1e-3, "{}: {got}", codes[i]);
            }
        }
    }

    /// However few bytes a step writes, every texel of every level arrives where it belongs, and
    /// only the last step gives the atlases.
    #[test]
    fn an_upload_in_parts_holds_every_texel() {
        let Some(gpu) = device() else { return };
        let (width, height, levels) = (64u32, 32u32, 4usize);
        let noise = |n: usize, seed: usize| -> Vec<u8> {
            (0..n)
                .map(|i| (((i + seed) * 2_654_435_761) >> 13) as u8)
                .collect()
        };
        let texels = |level: usize| (width as usize >> level) * (height as usize >> level);
        let built = pbr::MaterialAtlases {
            atlas: (128, 64),
            skipped_levels: 1,
            width,
            height,
            surface: (0..levels).map(|l| noise(texels(l) * 4, l * 77)).collect(),
            reflectance: (0..levels).map(|l| noise(texels(l), 5 + l * 99)).collect(),
            maps: (1, 1),
        };
        // Less than a row, a few rows, whole levels, everything.
        for bytes in [10, 1000, 9000, 1 << 20] {
            let mut upload = MaterialUpload::start(&gpu, built.clone()).expect("a small texture");
            let mut steps = 1;
            let atlases = loop {
                match upload.step_within(&gpu, bytes).expect("a small write") {
                    Some(atlases) => break atlases,
                    None => steps += 1,
                }
            };
            let all = (0..levels).map(texels).sum::<usize>() * 5;
            assert!(
                steps >= all / bytes.max(256) / 2,
                "{steps} steps of {bytes}"
            );
            assert_eq!(
                (atlases.atlas_size(), atlases.skipped_levels()),
                ((128, 64), 1)
            );
            for level in 0..levels {
                let source = format!(
                    "@group(0) @binding(0) var<storage, read_write> out: array<vec2<u32>>;\n\
                     @group(0) @binding(1) var surface: texture_2d<f32>;\n\
                     @group(0) @binding(2) var reflectance: texture_2d<f32>;\n\
                     @compute @workgroup_size(1)\n\
                     fn cs(@builtin(global_invocation_id) id: vec3<u32>) {{\n\
                       let s = textureLoad(surface, id.xy, {level});\n\
                       let r = textureLoad(reflectance, id.xy, {level}).r;\n\
                       out[id.y * {row}u + id.x] = vec2<u32>(pack4x8unorm(s), u32(r * 255.0 + 0.5));\n\
                     }}\n",
                    row = width >> level,
                );
                let views = [&atlases.surface, &atlases.reflectance];
                let size = (width >> level, height >> level);
                let words = run(&gpu, &source, &views, size, texels(level) * 2);
                let surface: Vec<u8> = words
                    .chunks_exact(2)
                    .flat_map(|texel| texel[0].to_le_bytes())
                    .collect();
                let reflectance: Vec<u8> = words.chunks_exact(2).map(|t| t[1] as u8).collect();
                assert!(
                    surface == built.surface[level],
                    "level {level}, {bytes} a step"
                );
                assert!(
                    reflectance == built.reflectance[level],
                    "level {level}, {bytes} a step"
                );
            }
        }
    }
}
