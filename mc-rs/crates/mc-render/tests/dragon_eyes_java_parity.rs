//! `LayerEnderDragonEyes` replays the dragon's model at `depthFunc(514)` (`GL_EQUAL`).
//!
//! java: the layer calls `enableBlend()`, `disableAlpha()`, `blendFunc(1, 1)` and
//! `depthFunc(514)` (`LayerEnderDragonEyes:22-26`), replays the main model, and restores
//! `depthFunc(515)`; the depth mask stays on. The body's alpha test cuts the wing membranes out of
//! their quads, and the layer has no alpha test, so at the ordinary `GL_LEQUAL` its replay of the
//! same quads wrote every cut-out texel back into the depth buffer, in black, so it could not be
//! seen. Whatever was drawn later behind a wing gap was hidden there, and every pass that finds
//! the sky where the depth buffer is still clear (the shader packs' skies among them) found solid
//! wings.
//!
//! The fixture is one quad whose body texture is cut out on one half, the eye replay over the same
//! vertices, and a backdrop pushed after both, behind the quad. Under the layer's state the
//! backdrop shows through the cut-out half exactly as it does with no eye layer at all, that
//! half's depth stays clear, and the glow lands on the half the body kept. The ordinary additive
//! state, run as a control, fails both of those checks on every cut-out pixel, so the fixture
//! tells the two states apart.

use mc_render::entity::{EntityPhase, EntityVertex, LayerBlend, LayerKind};
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, PhaseOrder, RenderError};

/// Width and height. A multiple of 64, so a depth row is a whole number of 256-byte copy rows.
const SIZE: u32 = 128;
/// The clear colour, which nothing in the fixture draws.
const CLEAR: [u8; 3] = [0x20, 0x18, 0x30];
/// The body: an opaque grey texel, then a cut-out one (alpha 0, under the 0.1 alpha test).
const BODY: [u8; 8] = [80, 80, 80, 255, 0, 0, 0, 0];
/// The same quad with nothing cut out, to find the quad's whole silhouette.
const SOLID: [u8; 8] = [80, 80, 80, 255, 80, 80, 80, 255];
/// The glow: blue over the kept texel, transparent black over the cut-out one, as the eye texture
/// is black and transparent over the wing membranes.
const EYES: [u8; 8] = [0, 0, 160, 255, 0, 0, 0, 0];
/// The backdrop's vertex colour.
const BACKDROP: [f32; 4] = [0.1, 0.8, 0.2, 1.0];

fn headless() -> Option<Gpu> {
    match Gpu::headless(
        SIZE,
        SIZE,
        GpuOptions {
            vsync: false,
            sample_count: 1,
            low_power: false,
        },
    ) {
        Ok(gpu) => Some(gpu),
        Err(RenderError::NoAdapter) => {
            eprintln!("SKIP: no wgpu adapter on this machine");
            None
        }
        Err(error) => panic!("headless context creation failed: {error}"),
    }
}

/// A quad `half` blocks either side of the view axis and `z` blocks ahead of the camera, facing
/// it, with `u` running from 0 to 1 across it: the left texel of a 2x1 texture on one half, the
/// right texel on the other.
fn quad(z: f32, half: f32, color: [f32; 4]) -> Vec<EntityVertex> {
    let corners = [
        (-half, -half),
        (half, -half),
        (half, half),
        (-half, -half),
        (half, half),
        (-half, half),
    ];
    corners
        .into_iter()
        .map(|(x, y)| EntityVertex {
            pos: [x, y, z],
            uv: [
                if x < 0.0 { 0.0 } else { 1.0 },
                if y < 0.0 { 1.0 } else { 0.0 },
            ],
            // Facing the camera, which looks down +Z by default.
            normal: [0.0, 0.0, -1.0],
            color,
        })
        .collect()
}

/// One frame's colour and depth.
struct Shot {
    rgba: Vec<u8>,
    depth: Vec<f32>,
}

impl Shot {
    fn rgb(&self, i: usize) -> [u8; 3] {
        [self.rgba[i * 4], self.rgba[i * 4 + 1], self.rgba[i * 4 + 2]]
    }

    fn drawn(&self, i: usize) -> bool {
        self.rgb(i) != CLEAR
    }
}

/// The frame's depth buffer, one `f32` per pixel.
fn read_depth(gpu: &Gpu) -> Vec<f32> {
    let row = SIZE * 4;
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("dragon eyes depth readback"),
        size: u64::from(row * SIZE),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: gpu.depth_texture(),
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::DepthOnly,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(SIZE),
            },
        },
        wgpu::Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
    );
    gpu.submit_frame(encoder.finish());
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, |r| r.expect("map"));
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let bytes = buffer
        .slice(..)
        .get_mapped_range()
        .expect("mapped")
        .to_vec();
    bytes
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

/// Draw the body with `body`'s texels, then the eye replay under `eyes` if any, then the
/// backdrop if asked, through the real entity phase.
fn render(gpu: &mut Gpu, body: &[u8; 8], eyes: Option<LayerBlend>, backdrop: bool) -> Shot {
    let mut phase = EntityPhase::new(gpu);
    phase.upload_texture(gpu, "body", body, 2, 1);
    phase.upload_texture(gpu, "eyes", &EYES, 2, 1);
    phase.begin();
    let model = quad(6.0, 2.0, EntityVertex::WHITE);
    phase.push("body", &model);
    if let Some(blend) = eyes {
        // `getMainModel().render(...)` again: exactly the body's vertices.
        phase.push_blended("eyes", blend, &model);
    }
    if backdrop {
        phase.push_blended(
            EntityPhase::SOLID_TEXTURE,
            LayerBlend::Opaque,
            &quad(12.0, 8.0, BACKDROP),
        );
    }
    phase.finish(gpu);

    let mut phases = PhaseList::new();
    phases.clear_color = wgpu::Color {
        r: f64::from(CLEAR[0]) / 255.0,
        g: f64::from(CLEAR[1]) / 255.0,
        b: f64::from(CLEAR[2]) / 255.0,
        a: 1.0,
    };
    phases.insert(PhaseOrder::ENTITIES, Box::new(phase));
    let mut camera = Camera::default();
    camera.set_viewport(SIZE, SIZE);
    camera.update();
    let frame = gpu.acquire().expect("acquire offscreen frame");
    phases.render(gpu, frame.view(), &camera, 0.0);
    frame.present(&gpu.queue);
    let rgba = gpu.read_pixels().expect("colour readback");
    let depth = read_depth(gpu);
    Shot { rgba, depth }
}

/// What the eye replay under `blend` did to the cut-out half: how many of its pixels hide the
/// backdrop drawn after it, and how many hold depth.
fn cut_out_damage(gpu: &mut Gpu, blend: LayerBlend, hole: &[usize]) -> (usize, usize) {
    let reference = render(gpu, &BODY, None, true);
    let shot = render(gpu, &BODY, Some(blend), true);
    let depth = render(gpu, &BODY, Some(blend), false);
    let hidden = hole
        .iter()
        .filter(|&&i| shot.rgb(i) != reference.rgb(i))
        .count();
    let filled = hole.iter().filter(|&&i| depth.depth[i] != 1.0).count();
    (hidden, filled)
}

#[test]
fn the_dragon_eye_replay_stays_on_the_texels_the_body_kept() {
    let Some(mut gpu) = headless() else { return };
    eprintln!("DRAGON_EYES_GPU: {}", gpu.adapter_info().name);

    let silhouette = render(&mut gpu, &SOLID, None, false);
    let body = render(&mut gpu, &BODY, None, false);
    let pixels = (SIZE * SIZE) as usize;
    let kept: Vec<usize> = (0..pixels).filter(|&i| body.drawn(i)).collect();
    let hole: Vec<usize> = (0..pixels)
        .filter(|&i| silhouette.drawn(i) && !body.drawn(i))
        .collect();
    assert!(
        kept.len() > 500 && hole.len() > 500,
        "the quad must be half kept and half cut out: {} kept, {} cut out",
        kept.len(),
        hole.len()
    );
    assert!(
        hole.iter().all(|&i| body.depth[i] == 1.0),
        "the body's alpha test leaves the cut-out half's depth clear"
    );

    for invisible in [false, true] {
        let blend = LayerKind::DragonEyes.blend_for(invisible);
        let (hidden, filled) = cut_out_damage(&mut gpu, blend, &hole);
        assert_eq!(
            (hidden, filled),
            (0, 0),
            "invisible {invisible}, {blend:?}: of {} cut-out pixels the eye replay hid the \
             backdrop on {hidden} and left depth on {filled}",
            hole.len()
        );

        // The glow lands on the kept half, and only adds its own blue; the depth there is the
        // body's to the bit.
        let reference = render(&mut gpu, &BODY, None, true);
        let shot = render(&mut gpu, &BODY, Some(blend), true);
        let depth = render(&mut gpu, &BODY, Some(blend), false);
        for &i in &kept {
            let (was, now) = (reference.rgb(i), shot.rgb(i));
            assert!(
                now[0] == was[0] && now[1] == was[1] && now[2] > was[2],
                "invisible {invisible}: pixel {i} under the glow went {was:?} -> {now:?}"
            );
            assert_eq!(
                depth.depth[i], body.depth[i],
                "invisible {invisible}: pixel {i}"
            );
        }
        // Nothing outside the quad changes.
        for i in (0..pixels).filter(|&i| !silhouette.drawn(i)) {
            assert_eq!(shot.rgb(i), reference.rgb(i), "pixel {i} outside the quad");
        }
    }

    // Control: the ordinary additive state, which every other glowing layer uses, fills the whole
    // cut-out half with depth and hides the backdrop behind it.
    let (hidden, filled) = cut_out_damage(&mut gpu, LayerBlend::Additive, &hole);
    assert_eq!(
        (hidden, filled),
        (hole.len(), hole.len()),
        "the GL_LEQUAL control must show the defect on every cut-out pixel"
    );
}
