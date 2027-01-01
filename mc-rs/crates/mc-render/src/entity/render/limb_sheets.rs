//! Skins and armour sheets next to each other in one texture.
//!
//! Boxes ([`super::limbs`]) with different textures would be a draw each, and a player in armour
//! wears five or more. A skin is 64 x 64 and most armour 64 x 32: such textures are copied to the
//! layers of one array texture here, and boxes with them that follow each other are one draw,
//! still in the order they were pushed in.
//!
//! A sheet half as high as a layer fills it twice. Its coordinates are halved, which is exact, and
//! below its last row comes its first one again, as when the texture itself repeats.

use mc_assets::TextureMetadata;

use super::{entity_upload_rgba, TextureEntry, ENTITY_TEXTURE_FORMAT};
use crate::context::Gpu;
use crate::entity::limb::SheetPlace;

/// The bind group of the shared texture: behind those every entity pipeline has.
pub(super) const GROUP: u32 = 3;
const SIDE: u32 = 64;
const FIRST_LAYERS: u32 = 64;
const MOST_LAYERS: u32 = 256;
/// A layer nobody was drawn with for this many frames may go.
const IDLE_FRAMES: u32 = 600;

/// What the shared texture has of a texture. Part of its entry, and gone with it when the texture
/// is replaced: a layer is written once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sheet {
    /// Another size, or a filter of its own.
    Alone,
    /// Nothing yet.
    Fits,
    Copied {
        round: u32,
        layer: u16,
    },
}

impl Sheet {
    pub(super) fn of(width: u32, height: u32, options: &TextureMetadata) -> Self {
        let fits = width == SIDE && (height == SIDE || height * 2 == SIDE);
        if fits && *options == TextureMetadata::default() {
            Self::Fits
        } else {
            Self::Alone
        }
    }
}

pub(super) struct LimbSheets {
    pub(super) layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    texture: wgpu::Texture,
    pub(super) bind_group: wgpu::BindGroup,
    layers: u32,
    /// The frame each layer in use was drawn in last.
    drawn: Vec<u32>,
    /// Which texture this is: places in an earlier one count no more.
    round: u32,
    frame: u32,
    /// A texture found no layer.
    full: bool,
}

impl LimbSheets {
    /// What the boxes read the texture through.
    pub(super) fn layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mc-render entity limb sheets"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        })
    }

    pub(super) fn new(gpu: &Gpu, sampler: &wgpu::Sampler) -> Self {
        let layout = Self::layout(&gpu.device);
        let (texture, bind_group) = make(gpu, &layout, sampler, FIRST_LAYERS);
        Self {
            layout,
            sampler: sampler.clone(),
            texture,
            bind_group,
            layers: FIRST_LAYERS,
            drawn: Vec::new(),
            round: 0,
            frame: 0,
            full: false,
        }
    }

    pub(super) fn begin(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    /// Makes a larger texture if the last frame found this one full; at the largest, a new one if
    /// a quarter of its layers is idle. Only while no box of the frame has a place in this one.
    pub(super) fn make_room(&mut self, gpu: &Gpu) {
        if !std::mem::take(&mut self.full) {
            return;
        }
        let most = MOST_LAYERS.min(gpu.device.limits().max_texture_array_layers);
        if self.layers < most {
            self.layers = (self.layers * 2).min(most);
        } else {
            let idle = |last: &&u32| self.frame.wrapping_sub(**last) > IDLE_FRAMES;
            if self.drawn.iter().filter(idle).count() < self.layers as usize / 4 {
                return;
            }
        }
        (self.texture, self.bind_group) = make(gpu, &self.layout, &self.sampler, self.layers);
        self.drawn.clear();
        self.round = self.round.wrapping_add(1);
    }

    /// Where `entry` is in the shared texture, copied there if it was not. `None` if it does not
    /// fit in: boxes with it are drawn with the texture itself.
    pub(super) fn place(
        &mut self,
        gpu: &Gpu,
        entry: &TextureEntry,
        anaglyph: bool,
    ) -> Option<SheetPlace> {
        let layer = match entry.sheet.get() {
            Sheet::Alone => return None,
            Sheet::Copied { round, layer } if round == self.round => layer,
            Sheet::Fits | Sheet::Copied { .. } => {
                if self.drawn.len() >= self.layers as usize {
                    self.full = true;
                    return None;
                }
                let layer = u16::try_from(self.drawn.len()).ok()?;
                self.copy(gpu, entry, anaglyph, layer);
                self.drawn.push(self.frame);
                entry.sheet.set(Sheet::Copied {
                    round: self.round,
                    layer,
                });
                layer
            }
        };
        self.drawn[usize::from(layer)] = self.frame;
        Some(SheetPlace {
            layer,
            half: entry.height < SIDE,
        })
    }

    fn copy(&self, gpu: &Gpu, entry: &TextureEntry, anaglyph: bool, layer: u16) {
        let rgba = entity_upload_rgba(&entry.source_rgba.borrow()[0], anaglyph);
        for top in (0..SIDE).step_by(entry.height as usize) {
            gpu.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: top,
                        z: u32::from(layer),
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                &rgba,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(SIDE * 4),
                    rows_per_image: Some(entry.height),
                },
                wgpu::Extent3d {
                    width: SIDE,
                    height: entry.height,
                    depth_or_array_layers: 1,
                },
            );
        }
    }
}

fn make(
    gpu: &Gpu,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    layers: u32,
) -> (wgpu::Texture, wgpu::BindGroup) {
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("mc-render entity limb sheets"),
        size: wgpu::Extent3d {
            width: SIDE,
            height: SIDE,
            depth_or_array_layers: layers,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: ENTITY_TEXTURE_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    });
    let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("mc-render entity limb sheets"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    (texture, bind_group)
}

/// Whether an armour sheet has nothing on the upper two rows of its legs' sides, which is where
/// boots reach over the lower edge of a chestplate.
pub(super) fn boots_leave_the_waist_free(entry: &TextureEntry) -> bool {
    let scale = entry.width / 64;
    if scale == 0 || !entry.width.is_multiple_of(64) || entry.height < 22 * scale {
        return false;
    }
    let levels = entry.source_rgba.borrow();
    let rgba = &levels[0];
    (20 * scale..22 * scale).all(|y| {
        let row = (y * entry.width) as usize * 4;
        // The alpha test of the entity shader: a tenth and less is not drawn.
        rgba[row..row + (16 * scale) as usize * 4]
            .iter()
            .skip(3)
            .step_by(4)
            .all(|&alpha| alpha <= 25)
    })
}
