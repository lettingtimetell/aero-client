//! The block atlas's animated sprites on the graphics card, byte for byte.
//!
//! Every tick steps the animated sprites of the atlas in main memory, and the next frame copies
//! the rectangles that changed into each owner's texture. Here the real client joins the loopback
//! double and every texel of every owner, at every mip level, is compared with the atlas in main
//! memory: after many ticks, with frames that were prepared and never drawn in between, while
//! nothing animates, with anaglyph switched on and off, and after changing to a resource pack with
//! large animated textures and back.
//!
//! One test function on purpose: the installed models are global, and every pack change installs
//! new ones.

mod common;

use std::time::Duration;

use common::{accept_and_join, config, gpu, pump, pump_no_tick, pump_until};
use mc_assets::{sprite::anaglyph_rgba, AtlasAnimationUpload};
use mc_client::app::{driver::atlas_texture_key, Client};
use mc_physics::state::MoveInput;
use mc_render::{Camera, Gpu, PhaseList};
use tokio::net::TcpListener;

/// The entity phase's name for its copy of the block atlas.
const ENTITY_ATLAS: &str = "mc-render/entity/block-atlas";

/// Reads a level of a texture as a shader sees it: the owners' textures cannot be copied from.
struct Texels(wgpu::ComputePipeline);

impl Texels {
    fn new(gpu: &Gpu) -> Self {
        let module = gpu
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("texels"),
                source: wgpu::ShaderSource::Wgsl(
                    "@group(0) @binding(0) var source: texture_2d<f32>;
                    @group(0) @binding(1) var<storage, read_write> texels: array<u32>;
                    @compute @workgroup_size(8, 8)
                    fn main(@builtin(global_invocation_id) id: vec3<u32>) {
                        let size = textureDimensions(source);
                        if (all(id.xy < size)) {
                            texels[id.y * size.x + id.x] =
                                pack4x8unorm(textureLoad(source, id.xy, 0));
                        }
                    }"
                    .into(),
                ),
            });
        Self(
            gpu.device
                .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some("texels"),
                    layout: None,
                    module: &module,
                    entry_point: Some("main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    cache: None,
                }),
        )
    }

    fn read(&self, gpu: &Gpu, texture: &wgpu::Texture, level: u32) -> Vec<u8> {
        let (width, height) = (texture.width() >> level, texture.height() >> level);
        let size = u64::from(width * height * 4);
        let buffer = |usage| {
            gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("texels"),
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let texels = buffer(wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
        let mapped = buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
        let view = texture.create_view(&wgpu::TextureViewDescriptor {
            base_mip_level: level,
            mip_level_count: Some(1),
            ..wgpu::TextureViewDescriptor::default()
        });
        let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("texels"),
            layout: &self.0.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: texels.as_entire_binding(),
                },
            ],
        });
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.0);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(width.div_ceil(8), height.div_ceil(8), 1);
        }
        encoder.copy_buffer_to_buffer(&texels, 0, &mapped, 0, size);
        gpu.queue.submit([encoder.finish()]);
        mapped.map_async(wgpu::MapMode::Read, .., |result| result.expect("mapped"));
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("poll");
        let view = mapped.get_mapped_range(..).expect("view");
        view.to_vec()
    }
}

struct Scene {
    client: Client,
    gpu: Gpu,
    phases: PhaseList,
    camera: Camera,
    texels: Texels,
}

/// Takes a texture that holds a copy of the atlas, and whether its owner draws in red and cyan.
type Sink<'a> = dyn FnMut(&wgpu::Texture, bool) + 'a;

impl Scene {
    /// Every owner's texture, as it hands them to an animation record that changes nothing.
    fn owners(&self) -> Vec<(&'static str, wgpu::Texture)> {
        let render = self.client.render().expect("installed render stack");
        let atlas = &self.client.assets.atlas;
        let probe = AtlasAnimationUpload {
            mip_level: 0,
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            rgba: atlas.texture[..4].to_vec().into(),
        };
        let mut owners = Vec::new();
        let mut owner = |name, ask: &dyn Fn(&mut Sink) -> bool| {
            let mut found = None;
            let taken = ask(&mut |texture, _| found = Some(texture.clone()));
            assert!(taken, "{name} has no copy of the atlas");
            owners.push((name, found.expect(name)));
        };
        owner("terrain", &|sink| {
            let terrain = render.terrain.borrow();
            terrain.upload_atlas_animation_with_sink(&probe, sink)
        });
        owner("particles", &|sink| {
            let particles = &render.particles;
            particles.with(|phase| phase.upload_atlas_animation_with_sink(&probe, sink))
        });
        owner("block overlay", &|sink| {
            let overlay = &render.block_overlay;
            overlay.with(|phase| phase.upload_atlas_animation_with_sink(&probe, sink))
        });
        owner("first person", &|sink| {
            let hand = &render.first_person;
            hand.with(|phase| phase.upload_atlas_animation_with_sink(&probe, sink))
        });
        owner("screen overlay", &|sink| {
            let overlay = &render.overlay;
            overlay.with(|phase| phase.upload_block_atlas_animation_with_sink(&probe, sink))
        });
        owner("entities", &|sink| {
            render.entities.with(|phase| {
                phase.upload_atlas_animation_with_sink(ENTITY_ATLAS, &probe, &mut *sink)
            })
        });
        owner("interface", &|sink| {
            render.ui.with(|phase| {
                let renderer = &mut phase.renderer;
                renderer.upload_atlas_animation_with_sink(&atlas_texture_key(), &probe, &mut *sink)
            })
        });
        owners
    }

    /// The entity phase takes its copy with the first thing that needs one; none does here.
    fn give_entities_the_atlas(&self) {
        let atlas = &self.client.assets.atlas;
        let render = self.client.render().expect("installed render stack");
        render.entities.with(|phase| {
            phase.upload_texture(&self.gpu, ENTITY_ATLAS, &atlas.texture, atlas.w, atlas.h);
        });
    }

    fn check(&self, what: &str) {
        let atlas = &self.client.assets.atlas;
        let anaglyph = self.client.settings.anaglyph;
        for (owner, texture) in self.owners() {
            assert_eq!((texture.width(), texture.height()), (atlas.w, atlas.h));
            let levels = std::iter::once(&atlas.texture).chain(&atlas.mipmaps);
            for (level, raw) in (0..texture.mip_level_count()).zip(levels) {
                assert!(
                    self.texels.read(&self.gpu, &texture, level) == anaglyph_rgba(raw, anaglyph),
                    "{what}: {owner}, level {level}"
                );
            }
        }
    }

    fn pump(&mut self) {
        pump(
            &mut self.client,
            &mut self.gpu,
            &mut self.phases,
            &mut self.camera,
            &MoveInput::default(),
        );
    }

    /// `ticks` ticks, checked now and then. Some frames are prepared and never drawn: their
    /// uploads are sent on their own, or wait for the next frame.
    fn animate(&mut self, ticks: u32, what: &str) {
        let before = self.client.assets.atlas.texture.clone();
        for tick in 0..ticks {
            if matches!(tick % 7, 2 | 3 | 5) {
                self.client.poll();
                self.client.tick(&MoveInput::default());
                self.client.frame(&self.gpu, &mut self.camera, 0.0);
                if tick % 7 == 5 {
                    self.gpu.flush_staged_writes();
                }
                continue;
            }
            self.pump();
            if tick % 6 == 0 {
                self.check(&format!("{what}, tick {tick}"));
            }
        }
        self.pump();
        self.check(&format!("{what}, at the end"));
        assert!(
            self.client.assets.atlas.texture != before,
            "{what}: nothing moved, so nothing was checked"
        );
    }

    fn use_packs(&mut self, packs: &[&str]) {
        self.client.settings.resource_packs = packs.iter().map(|&pack| pack.to_owned()).collect();
        let outcome = self
            .client
            .reload_resource_packs(Some(&self.gpu), Some(&mut self.phases), &mut |_, _| {})
            .expect("the packs load");
        assert!(!outcome.reverted);
        self.pump();
        self.give_entities_the_atlas();
        self.check("right after the packs changed");
    }
}

/// A pack of large animated textures: one blended between its frames, one stepped.
fn write_pack(folder: &std::path::Path) {
    let blocks = folder.join("assets/minecraft/textures/blocks");
    std::fs::create_dir_all(&blocks).expect("pack folder");
    std::fs::write(
        folder.join("pack.mcmeta"),
        r#"{"pack":{"pack_format":1,"description":"Large animated textures"}}"#,
    )
    .expect("pack.mcmeta");
    for (name, side, frames, animation) in [
        (
            "water_still",
            64_u32,
            5_u32,
            r#""frametime":3,"interpolate":true"#,
        ),
        ("lava_still", 128, 4, r#""frametime":1"#),
    ] {
        let pixels: Vec<u8> = (0..side * side * frames)
            .flat_map(|at| {
                let (frame, value) = (at / (side * side), at.wrapping_mul(2_654_435_761) >> 11);
                [value as u8, (value >> 8) as u8, (frame * 50) as u8, 255]
            })
            .collect();
        let path = blocks.join(format!("{name}.png"));
        image::save_buffer(&path, &pixels, side, side * frames, image::ColorType::Rgba8)
            .expect("texture");
        std::fs::write(
            blocks.join(format!("{name}.png.mcmeta")),
            format!("{{\"animation\":{{{animation}}}}}"),
        )
        .expect("animation");
    }
}

#[test]
fn every_copy_of_the_atlas_follows_its_animated_sprites() {
    let mut gpu = gpu(160, 120).expect("this test needs the real GPU");
    let dir = tempfile::tempdir().expect("tempdir");
    write_pack(&dir.path().join("resourcepacks/Animated"));
    let config = config(dir.path(), "Dev").expect("this test needs the real 1.8.9 assets");
    let mut phases = PhaseList::new();
    let mut camera = mc_client::app::driver::menu_camera();
    let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
    client.install(&gpu, &mut phases, 160, 120);

    let listener = client
        .runtime()
        .handle()
        .block_on(TcpListener::bind("127.0.0.1:0"))
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    client.runtime().handle().spawn(async move {
        let mut peer = accept_and_join(listener, 42).await;
        peer.record_until_closed().await;
        peer
    });
    client.handle_action(mc_ui::screens::Action::Connect(Box::new(
        mc_ui::screens::multiplayer::ServerEntry::new("Loopback", format!("127.0.0.1:{port}")),
    )));
    pump_until(
        &mut client,
        &mut gpu,
        &mut phases,
        &mut camera,
        &MoveInput::default(),
        Duration::from_secs(30),
        "the world",
        |client| client.ui.name() == "in_game",
    );
    let texels = Texels::new(&gpu);
    let mut scene = Scene {
        client,
        gpu,
        phases,
        camera,
        texels,
    };
    scene.give_entities_the_atlas();
    scene.animate(60, "the game's own textures");

    // Frames without a tick: nothing animates, and nothing changes.
    let still = scene.client.assets.atlas.texture.clone();
    for _ in 0..5 {
        pump_no_tick(
            &mut scene.client,
            &mut scene.gpu,
            &mut scene.phases,
            &mut scene.camera,
        );
    }
    assert!(scene.client.assets.atlas.texture == still);
    scene.check("without a tick");

    for anaglyph in [true, false] {
        scene.client.settings.anaglyph = anaglyph;
        scene.animate(
            20,
            if anaglyph {
                "anaglyph"
            } else {
                "anaglyph off again"
            },
        );
    }

    let vanilla_size = scene.client.assets.atlas.w;
    scene.use_packs(&["Animated"]);
    assert!(
        scene.client.assets.atlas.w >= vanilla_size,
        "the larger textures are in the atlas"
    );
    scene.animate(40, "large animated textures");
    scene.use_packs(&[]);
    scene.animate(20, "the game's own textures again");
}
