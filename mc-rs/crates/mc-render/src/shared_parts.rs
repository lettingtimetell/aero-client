//! Pipelines and shaders that several renderers of one kind draw with: made for the first of
//! them, and handed to the others.
//!
//! The GUI's renderer and the glass phase are made several times in one start (the loading screen,
//! the GUI, the title screen, the mod menu), and again by every resource reload. Their pipelines
//! are the same each time, hold nothing of the renderer they were made for, and cost the driver
//! several milliseconds each. The bind groups of every renderer fit them: `wgpu` keeps one bind
//! group layout for all that were made from the same entries.
//!
//! A [`PipelineMaker`] also works on a thread: what it makes there is waiting for the renderers.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use crate::Gpu;

/// What tells one shared pipeline from another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PipelineKey {
    /// The pipeline's label.
    pub label: &'static str,
    /// Tells the pipelines under one label apart.
    pub variant: usize,
    /// The format of what it draws into.
    pub format: wgpu::TextureFormat,
    /// The samples per pixel of what it draws into.
    pub samples: u32,
    /// Whether its passes have the depth buffer.
    pub depth: bool,
}

/// What a [`Gpu`] holds of them.
#[derive(Debug, Default)]
pub(crate) struct SharedParts {
    pipelines: Mutex<HashMap<PipelineKey, Arc<OnceLock<wgpu::RenderPipeline>>>>,
    shaders: Mutex<HashMap<&'static str, wgpu::ShaderModule>>,
}

fn lock<T>(map: &Mutex<T>) -> MutexGuard<'_, T> {
    map.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SharedParts {
    /// The frame has `samples` samples per pixel from now on: pipelines for another number (one
    /// aside, which textures of their own have) draw nothing any more.
    pub(crate) fn frame_samples_changed(&self, samples: u32) {
        lock(&self.pipelines).retain(|key, _| key.samples == 1 || key.samples == samples);
    }
}

/// Makes the pipelines renderers share, for the frames of one [`Gpu`] as they are now.
#[derive(Debug, Clone)]
pub struct PipelineMaker {
    /// The graphics card.
    pub device: wgpu::Device,
    /// The format of the frame.
    pub format: wgpu::TextureFormat,
    /// The samples per pixel of the frame.
    pub samples: u32,
    parts: Arc<SharedParts>,
}

impl PipelineMaker {
    /// The pipeline `key` names, from `make` if nobody asked for it before. While another thread
    /// makes it, this waits for that one.
    pub fn pipeline(
        &self,
        key: PipelineKey,
        make: impl FnOnce() -> wgpu::RenderPipeline,
    ) -> wgpu::RenderPipeline {
        let pipeline = Arc::clone(lock(&self.parts.pipelines).entry(key).or_default());
        pipeline.get_or_init(make).clone()
    }

    /// The shader `label` names, from the WGSL `source` if nobody asked for it before. No two
    /// sources share a label.
    pub fn shader(&self, label: &'static str, source: &str) -> wgpu::ShaderModule {
        lock(&self.parts.shaders)
            .entry(label)
            .or_insert_with(|| {
                self.device
                    .create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some(label),
                        source: wgpu::ShaderSource::Wgsl(source.into()),
                    })
            })
            .clone()
    }
}

impl Gpu {
    /// Who makes the pipelines that renderers share.
    #[must_use]
    pub fn pipeline_maker(&self) -> PipelineMaker {
        PipelineMaker {
            device: self.device.clone(),
            format: self.config.format,
            samples: self.sample_count(),
            parts: Arc::clone(&self.shared),
        }
    }

    /// How many pipelines renderers share (tests).
    #[must_use]
    pub fn shared_pipelines(&self) -> usize {
        lock(&self.shared.pipelines)
            .values()
            .filter(|pipeline| pipeline.get().is_some())
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::PipelineKey;
    use crate::{Gpu, GpuOptions, RenderError};

    const WGSL: &str = "
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }
";

    /// Ask for the pipeline `key` names. Returns whether it had to be made.
    fn ask(gpu: &Gpu, key: PipelineKey) -> bool {
        let mut made = false;
        let maker = gpu.pipeline_maker();
        maker.pipeline(key, || {
            made = true;
            let shader = maker.shader("shared parts test", WGSL);
            gpu.device
                .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(key.label),
                    layout: None,
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some("vs"),
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        buffers: &[],
                    },
                    primitive: wgpu::PrimitiveState::default(),
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState {
                        count: key.samples,
                        ..wgpu::MultisampleState::default()
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some("fs"),
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        targets: &[Some(key.format.into())],
                    }),
                    multiview_mask: None,
                    cache: None,
                })
        });
        made
    }

    #[test]
    fn a_pipeline_is_made_once_and_goes_with_its_sample_count() {
        let gpu = match Gpu::headless(16, 16, GpuOptions::default()) {
            Ok(gpu) => gpu,
            Err(RenderError::NoAdapter) => return eprintln!("skip: no wgpu adapter"),
            Err(error) => panic!("headless GPU: {error}"),
        };
        let key = PipelineKey {
            label: "one",
            variant: 0,
            format: wgpu::TextureFormat::Rgba8Unorm,
            samples: 1,
            depth: false,
        };
        let others = [
            PipelineKey {
                label: "two",
                ..key
            },
            PipelineKey {
                format: wgpu::TextureFormat::Rgba16Float,
                ..key
            },
            PipelineKey { samples: 4, ..key },
            PipelineKey { depth: true, ..key },
            PipelineKey { variant: 1, ..key },
        ];
        assert!(ask(&gpu, key) && !ask(&gpu, key));
        for other in others {
            assert!(ask(&gpu, other), "{other:?} is another one");
            assert!(!ask(&gpu, other));
        }
        assert_eq!(gpu.shared_pipelines(), 6);

        // Another number of samples per pixel in the frame: the pipelines for the last one go.
        gpu.shared.frame_samples_changed(4);
        assert_eq!(gpu.shared_pipelines(), 6);
        gpu.shared.frame_samples_changed(1);
        assert_eq!(gpu.shared_pipelines(), 5);
        assert!(!ask(&gpu, key) && ask(&gpu, others[2]));
    }
}
