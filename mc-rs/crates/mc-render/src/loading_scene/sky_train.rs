//! The view from a train seat over a bright glass city between clouds.
//!
//! A summer morning on an elevated railway: the cabin (quartz, light blue wool, on Minecraft's
//! sixteenth grid) with one wide window, and outside an endless bay with islands, glass towers,
//! domes, other railway lines and mountains, all built of blocks with vanilla's textures. What is
//! realistic is the clouds the train passes over and through, the window's pane (it mirrors the
//! cabin twice, as double glazing does, and carries dust and, after a cloud, drops), the sky in
//! the glass of the towers, and the light in the cabin.
//!
//! # How it is drawn
//!
//! * The content is data (`sky_train/`): block models, a text that names the blocks and says what
//!   may stand where, cloud sprites and the cabin's baked light. The scripts that make them are in
//!   `mc-rs/tools/title-scenes/`. The clouds are our own shapes, lit offline with a path tracer;
//!   here they are soft sprites whose light, haze and edges are worked out per pixel.
//! * Once, when the scene is made: the textures from the jar, the models' meshes with the sun's
//!   shadows and the open sky baked into their corners, the uploads and the pipelines.
//! * Per frame: the cabin mirrored in the pane (half size), the cabin and the land (4x MSAA, HDR,
//!   at 0.75 of the frame and at most 1440x810), glass and clouds from far to near, a bloom chain, and
//!   the finish at the frame's size: the pane, tone, a soft glow and fine grain.
//! * Graphics built into the processor draw at most 896x504, do the finish at that size and scale
//!   the result up.
//! * The landscape is worked out from the travelled distance ([`world`]): endless, never stored.

mod cabin;
mod data;
mod gpu;
mod mesh;
mod pictures;
mod ride;
mod world;

use std::borrow::Cow;

use glam::{Mat4, Quat, Vec3};

use super::build::Card;
use super::{JarTextures, Scene, SceneFrame, SceneInit, NOT_STOPPED};
use crate::Gpu;

pub use data::Files;
use data::{CloudRect, Description};

/// The vanilla textures the scene reads from the jar (relative to `assets/minecraft/`).
pub const JAR_TEXTURES: &[&str] = &[
    "textures/blocks/quartz_block_side.png",
    "textures/blocks/quartz_block_top.png",
    "textures/blocks/quartz_block_bottom.png",
    "textures/blocks/quartz_block_lines.png",
    "textures/blocks/quartz_block_lines_top.png",
    "textures/blocks/quartz_block_chiseled.png",
    "textures/blocks/snow.png",
    "textures/blocks/glass.png",
    "textures/blocks/glass_light_blue.png",
    "textures/blocks/glass_cyan.png",
    "textures/blocks/glass_white.png",
    "textures/blocks/glass_blue.png",
    "textures/blocks/glass_gray.png",
    "textures/blocks/grass_top.png",
    "textures/blocks/grass_side.png",
    "textures/blocks/dirt.png",
    "textures/blocks/stone.png",
    "textures/blocks/stone_andesite.png",
    "textures/blocks/stone_diorite_smooth.png",
    "textures/blocks/cobblestone.png",
    "textures/blocks/cobblestone_mossy.png",
    "textures/blocks/sand.png",
    "textures/blocks/gravel.png",
    "textures/blocks/leaves_oak.png",
    "textures/blocks/leaves_birch.png",
    "textures/blocks/leaves_jungle.png",
    "textures/blocks/log_oak.png",
    "textures/blocks/log_oak_top.png",
    "textures/blocks/log_birch.png",
    "textures/blocks/log_birch_top.png",
    "textures/blocks/log_jungle.png",
    "textures/blocks/log_jungle_top.png",
    "textures/blocks/sea_lantern.png",
    "textures/blocks/prismarine_bricks.png",
    "textures/blocks/water_still.png",
    "textures/blocks/iron_block.png",
    "textures/blocks/iron_bars.png",
    "textures/blocks/rail_normal.png",
    "textures/blocks/tallgrass.png",
    "textures/blocks/fern.png",
    "textures/blocks/flower_dandelion.png",
    "textures/blocks/flower_rose.png",
    "textures/blocks/flower_blue_orchid.png",
    "textures/blocks/flower_houstonia.png",
    "textures/blocks/flower_oxeye_daisy.png",
    "textures/blocks/flower_allium.png",
    "textures/blocks/flower_pot.png",
    "textures/blocks/sapling_oak.png",
    "textures/blocks/vine.png",
    "textures/blocks/planks_birch.png",
    "textures/blocks/planks_oak.png",
    "textures/blocks/wool_colored_white.png",
    "textures/blocks/wool_colored_light_blue.png",
    "textures/blocks/wool_colored_cyan.png",
    "textures/blocks/wool_colored_blue.png",
    "textures/blocks/wool_colored_lime.png",
    "textures/blocks/wool_colored_silver.png",
    "textures/blocks/wool_colored_gray.png",
    "textures/blocks/wool_colored_black.png",
    "textures/blocks/wool_colored_red.png",
    "textures/blocks/wool_colored_orange.png",
    "textures/blocks/wool_colored_yellow.png",
    "textures/blocks/wool_colored_pink.png",
    "textures/blocks/wool_colored_magenta.png",
    "textures/blocks/hardened_clay_stained_white.png",
    "textures/blocks/hardened_clay_stained_light_blue.png",
    "textures/blocks/hardened_clay_stained_cyan.png",
    pictures::MOB_TEXTURES[0],
    pictures::MOB_TEXTURES[1],
    pictures::MOB_TEXTURES[2],
    pictures::MOB_TEXTURES[3],
];

/// The scene's own size, as a part of the frame's width and height.
const SCENE_SCALE: f64 = 0.75;
/// The most pixels the scene draws; the finish scales them up.
const MAX_SCENE_PIXELS: f64 = 1440.0 * 810.0;
/// The same for graphics built into the processor (and for software).
const MAX_SCENE_PIXELS_BUILT_IN: f64 = 896.0 * 504.0;
/// The travelled distance the shader gets wraps here (blocks): every pattern that moves with it
/// repeats a whole number of times in it.
const TRAVEL_WRAP: f64 = 4096.0;
/// The free numbers a look can use (`set look0 ...` to `set look7 ...`).
const LOOKS: usize = 8;
/// The moving parts of the cabin (bone 0 stands still).
const BONES: usize = 8;

/// One frame's numbers. Must match `struct Frame` in `sky_train.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct FrameUniform {
    view_proj: [[f32; 4]; 4],
    /// Where we sit; w = seconds.
    eye: [f32; 4],
    forward: [f32; 4],
    /// Scaled to the picture's edge.
    right: [f32; 4],
    up: [f32; 4],
    /// The scene's size and one over it.
    screen: [f32; 4],
    /// Towards the sun over the land; w = how much of it reaches the train.
    sun: [f32; 4],
    /// Towards the sun as it falls into the cabin; w unused.
    cabin_sun: [f32; 4],
    /// Travelled distance (wrapped), how deep in a cloud, how wet the pane is; w unused.
    travel: [f32; 4],
    /// Four phases `0..1` that run at their own speeds.
    phases: [f32; 4],
    /// The window: left, bottom, right, top.
    window: [f32; 4],
    /// Corner radius, step of the corners, bottom of the land, the grain's frame.
    window2: [f32; 4],
    looks: [[f32; 4]; LOOKS],
    /// Per bone: a turn (quaternion) and the point it turns about.
    bones: [[[f32; 4]; 2]; BONES],
    /// The picture of baked light's size; unused.
    misc: [f32; 4],
}

impl FrameUniform {
    /// How deep the train is in a cloud.
    fn inside(&self) -> f32 {
        self.travel[1]
    }
}

/// What the scene's files and the jar's textures become before they go to the graphics card.
struct Prepared {
    shader: Cow<'static, str>,
    scene: Description,
    rects: Vec<CloudRect>,
    meshes: Vec<mesh::Mesh>,
    cabin: cabin::CabinMesh,
    blocks: Vec<Vec<Vec<u8>>>,
    noise: Vec<Vec<u8>>,
    waves: Vec<Vec<u8>>,
    clouds: Vec<Vec<u8>>,
    cloud_size: (u32, u32),
    light: Vec<u8>,
    light_height: u32,
    mobs: Vec<u8>,
}

impl Prepared {
    fn new(files: Files, jar: &JarTextures) -> Prepared {
        use rayon::prelude::*;
        let models = data::read_models(&files.models);
        let (names, rects) = data::read_cloud_rects(&files.cloud_rects);
        let scene = Description::parse(&files.scene, &models, &names);
        for problem in &scene.problems {
            tracing::warn!(
                problem,
                "sky train: a line of the scene's text is not understood"
            );
        }
        let sun = Vec3::from_array(scene.value("sun", [0.7, 0.6, 0.3]));
        let meshes = models
            .par_iter()
            .map(|m| mesh::mesh(m, &scene.blocks, sun))
            .collect();
        let [grid] = scene.value("light_grid", [2.0]);
        let cabin = cabin::mesh(&scene, grid);
        let square = (pictures::NOISE, pictures::NOISE);
        let levels = pictures::NOISE.ilog2() + 1;
        let (clouds, cw, ch) = data::decode(&files.clouds).unwrap_or((vec![0; 4], 1, 1));
        // Baked light that does not belong to this cabin (or none) becomes an even light.
        let light = data::decode(&files.cabin)
            .filter(|(_, w, h)| *w == cabin::LIGHT_WIDTH && *h >= cabin.light_height)
            .unwrap_or_else(|| {
                let texels = cabin::LIGHT_WIDTH * cabin.light_height.max(1);
                let even = [150, 90, 255, 255].repeat(texels as usize);
                (even, cabin::LIGHT_WIDTH, cabin.light_height.max(1))
            });
        Prepared {
            shader: files.shader,
            rects,
            meshes,
            cabin,
            blocks: pictures::blocks(&scene.layers, jar),
            noise: pictures::mips(pictures::noise(), square, levels, pictures::Average::Plain),
            waves: pictures::mips(pictures::waves(), square, levels, pictures::Average::Plain),
            clouds: pictures::mips(clouds, (cw, ch), 7, pictures::Average::Premultiplied),
            cloud_size: (cw, ch),
            light: light.0,
            light_height: light.2,
            mobs: pictures::mobs(jar),
            scene,
        }
    }
}

/// The scene ([`super::SceneKind::SkyTrain`]). Drop it to free everything.
pub struct SkyTrainScene {
    ride: ride::Ride,
    light_height: f32,
    resources: gpu::Resources,
    /// Whether this is graphics built into the processor (or software): less is drawn then.
    thrifty: bool,
    /// How far the ride is ahead of the clock (seconds).
    ahead: f64,
    /// Seconds since the first frame.
    clock: f64,
    seed: u32,
}

impl std::fmt::Debug for SkyTrainScene {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkyTrainScene")
            .field("ahead", &self.ahead)
            .field("clock", &self.clock)
            .finish_non_exhaustive()
    }
}

impl SkyTrainScene {
    /// Build the scene here and now; it begins with a good view.
    #[must_use]
    pub fn new(gpu: &Gpu, init: &SceneInit<'_>) -> SkyTrainScene {
        SkyTrainScene::with_files(gpu, Files::built_in(), init, true)
    }

    /// The scene from these files, here and now. With `opening` it begins with a good view;
    /// without it shows the ride at the clock's time.
    #[must_use]
    pub fn with_files(
        gpu: &Gpu,
        files: Files,
        init: &SceneInit<'_>,
        opening: bool,
    ) -> SkyTrainScene {
        SkyTrainScene::build(&Card::of(gpu), files, init, opening).expect(NOT_STOPPED)
    }

    /// The scene, unless `card` is told to stop.
    pub(super) fn build(
        card: &Card,
        files: Files,
        init: &SceneInit<'_>,
        opening: bool,
    ) -> Option<SkyTrainScene> {
        let prepared = Prepared::new(files, init.textures);
        let thrifty = card.device_type != wgpu::DeviceType::DiscreteGpu;
        let resources = gpu::Resources::new(card, &prepared, thrifty)?;
        let mut ride = ride::Ride::new(
            prepared.scene,
            prepared.rects,
            prepared.meshes,
            prepared.cloud_size,
        );
        Some(SkyTrainScene {
            ahead: if opening {
                ride.opening(init.seed)
            } else {
                0.0
            },
            ride,
            light_height: prepared.light_height as f32,
            resources,
            thrifty,
            clock: 0.0,
            seed: init.seed,
        })
    }

    /// Whether it holds memory that depends on the window's size.
    #[must_use]
    pub fn holds_targets(&self) -> bool {
        self.resources.holds_targets()
    }

    /// Record one frame at the scene's clock into `target` (`size` pixels).
    pub fn draw(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        size: (u32, u32),
    ) {
        let size = (size.0.max(1), size.1.max(1));
        let inner = internal_size(size, self.thrifty);
        let time = self.clock + self.ahead;
        let (frame, view) = self.frame(time, size, inner);
        self.ride.look_out(time, self.seed, view);
        self.resources
            .record(gpu, enc, target, inner, &frame, &self.ride.contents);
    }
}

/// The scene's own size for a `width` x `height` frame.
fn internal_size((width, height): (u32, u32), thrifty: bool) -> (u32, u32) {
    let most = if thrifty {
        MAX_SCENE_PIXELS_BUILT_IN
    } else {
        MAX_SCENE_PIXELS
    };
    let pixels = f64::from(width) * f64::from(height);
    let s = SCENE_SCALE.min((most / pixels.max(1.0)).sqrt());
    (
        ((f64::from(width) * s).round() as u32).max(1),
        ((f64::from(height) * s).round() as u32).max(1),
    )
}

/// A slow, never repeating sway, about `-1..=1`.
fn sway(time: f64, speed: f64, phase: f64) -> f32 {
    let a = (time * speed + phase).sin();
    let b = (time * speed * 0.618 + phase * 2.1).sin();
    let c = (time * speed * 1.732 + phase * 0.7).sin();
    (0.55 * a + 0.3 * b + 0.15 * c) as f32
}

impl SkyTrainScene {
    fn frame(&self, time: f64, out: (u32, u32), size: (u32, u32)) -> (FrameUniform, world::View) {
        let scene = &self.ride.scene;
        let travel = self.ride.travel(time);
        let [ex, ey, ez] = scene.value("eye", [0.0, 1.45, 2.2]);
        let [yaw, pitch, fov] = scene.value("view", [24.0, -6.0, 50.0]);
        let [bob, roll] = scene.value("sway", [0.012, 0.2]);
        let eye = Vec3::new(
            ex + bob * sway(time, 0.31, 0.4),
            ey + bob * 0.8 * sway(time, 0.43, 2.0),
            ez + bob * sway(time, 0.23, 4.0),
        );
        let turn = Quat::from_rotation_y((yaw + 0.8 * sway(time, 0.071, 1.0)).to_radians())
            * Quat::from_rotation_x((pitch + 0.35 * sway(time, 0.093, 3.0)).to_radians())
            * Quat::from_rotation_z((roll * sway(time, 0.37, 5.0)).to_radians());
        let forward = turn * -Vec3::Z;
        // Narrow frames keep the width of the view, wide ones show more of the cabin.
        let aspect = out.0 as f32 / out.1.max(1) as f32;
        let wide = aspect / (16.0 / 9.0);
        let slope = (fov.to_radians() * 0.5).tan();
        let tan_y = if wide < 1.0 {
            (slope / wide).min(1.3)
        } else {
            slope / wide.powf(0.35)
        };
        let tan_x = (tan_y * aspect).min(6.0);
        let right = turn * Vec3::X;
        let up = turn * Vec3::Y;
        // Reversed depth without a far end.
        let near = 0.05;
        let projection = Mat4::from_cols_array(&[
            1.0 / tan_x,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0 / tan_y,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            -1.0,
            0.0,
            0.0,
            near,
            0.0,
        ]);
        let view_matrix = Mat4::from_quat(turn.inverse()) * Mat4::from_translation(-eye);
        let half = tan_x.atan();
        let limit = |a: f32| a.clamp(-1.29, 1.29).tan();
        let window @ [left, ..] = scene.value("window", [-1.6, 0.7, 0.7, 2.0]);
        let left = left - 0.1;
        let view = world::View {
            left: limit(-yaw.to_radians() - half - 0.04),
            right: limit(-yaw.to_radians() + half + 0.04),
            land: [left, (left - eye.x) / eye.z],
        };

        let at = |s: f64| self.ride.inside(s, self.seed);
        let inside = at(travel);
        // The pane stays wet for a while after a cloud.
        let wet = (0..16)
            .map(|k| at(travel + f64::from(k) * 9.0) * (1.0 - k as f32 / 16.0).powi(2))
            .fold(0.0, f32::max);
        let sun = Vec3::from_array(scene.value("sun", [0.7, 0.6, 0.3])).normalize();
        // The line bends now and then: the sun's patches wander over the seats.
        let bend = scene.value("bends", [9.0])[0].to_radians() * sway(time, 0.047, 0.8);
        let cabin_sun = Quat::from_rotation_y(bend)
            * Vec3::from_array(scene.value("cabin_sun", [0.6, 0.5, -0.6])).normalize();
        let phase = |rate: f64| (time * rate).fract() as f32;
        let mut looks = [[0.0; 4]; LOOKS];
        const NAMES: [&str; LOOKS] = [
            "look0", "look1", "look2", "look3", "look4", "look5", "look6", "look7",
        ];
        for (look, name) in looks.iter_mut().zip(NAMES) {
            *look = scene.value(name, [0.0; 4]);
        }
        let xyz = |v: Vec3, w: f32| [v.x, v.y, v.z, w];
        let [radius, corner_step] = scene.value("window_corner", [0.3, 0.0625]);
        let [water] = scene.value("water", [-26.0]);
        let frame = FrameUniform {
            view_proj: (projection * view_matrix).to_cols_array_2d(),
            eye: xyz(eye, (time % 86_400.0) as f32),
            forward: xyz(forward, 0.0),
            right: xyz(right * tan_x, 0.0),
            up: xyz(up * tan_y, 0.0),
            screen: extent(size),
            sun: xyz(sun, 1.0 - 0.85 * inside),
            cabin_sun: xyz(cabin_sun, 0.0),
            travel: [travel.rem_euclid(TRAVEL_WRAP) as f32, inside, wet, 0.0],
            phases: [phase(0.011), phase(0.017), phase(0.0043), phase(0.25)],
            window,
            window2: [
                radius,
                corner_step,
                water,
                (time * 24.0).floor().rem_euclid(1024.0) as f32,
            ],
            looks,
            bones: self.bones(time),
            misc: [cabin::LIGHT_WIDTH as f32, self.light_height, 0.0, 0.0],
        };
        (frame, view)
    }

    /// The moving parts: 1 = the cat's head, 2 = its tail, 3 to 5 = the handles on the rail.
    fn bones(&self, time: f64) -> [[[f32; 4]; 2]; BONES] {
        // Now and then the cat looks round; most of the time it watches the land go by.
        let look = |t: f64| {
            let turn = world::unit((t / 7.0).floor() as i64, 0xca7);
            if turn < 0.55 {
                0.0
            } else {
                (turn - 0.775) * 3.2
            }
        };
        let ease = ((time / 7.0).fract() as f32 * 7.0 / 0.9).min(1.0);
        let ease = ease * ease * (3.0 - 2.0 * ease);
        let head = look(time - 7.0) + (look(time) - look(time - 7.0)) * ease;
        // The handles swing together, a moment apart.
        let handle = |late: f64| {
            let t = time - late;
            Quat::from_rotation_z(0.060 * sway(t, 1.35, 0.0))
                * Quat::from_rotation_x(0.035 * sway(t, 1.05, 2.0))
        };
        let turns = [
            Quat::IDENTITY,
            Quat::from_rotation_y(head) * Quat::from_rotation_x(0.05 * sway(time, 0.6, 0.0)),
            Quat::from_rotation_z(0.20 * sway(time, 1.1, 1.0)),
            handle(0.0),
            handle(0.12),
            handle(0.24),
            Quat::IDENTITY,
            Quat::IDENTITY,
        ];
        const NAMES: [&str; BONES] = [
            "bone0", "bone1", "bone2", "bone3", "bone4", "bone5", "bone6", "bone7",
        ];
        std::array::from_fn(|i| {
            let [x, y, z] = self.ride.scene.value(NAMES[i], [0.0; 3]);
            [turns[i].to_array(), [x / 16.0, y / 16.0, z / 16.0, 0.0]]
        })
    }
}

fn extent((w, h): (u32, u32)) -> [f32; 4] {
    let (w, h) = (w as f32, h as f32);
    [w, h, 1.0 / w.max(1.0), 1.0 / h.max(1.0)]
}

impl Scene for SkyTrainScene {
    fn name(&self) -> &'static str {
        "sky_train"
    }

    fn render(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        frame: &SceneFrame,
    ) {
        // Adding up the steps keeps the movement smooth for hours; the frame's own clock is a
        // short float.
        self.clock += f64::from(frame.dt_s);
        let given = f64::from(frame.time_s);
        if (self.clock - given).abs() > 0.5 {
            self.clock = given;
        }
        let size = (frame.width, frame.height);
        self.draw(gpu, enc, target, size);
    }

    fn release_gpu_memory(&mut self) {
        self.resources.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_files_are_understood() {
        let files = Files::built_in();
        let models = data::read_models(&files.models);
        assert!(models.len() > 20, "{} models", models.len());
        let (names, rects) = data::read_cloud_rects(&files.cloud_rects);
        assert!(!rects.is_empty());
        let scene = Description::parse(&files.scene, &models, &names);
        assert!(scene.problems.is_empty(), "{:#?}", scene.problems);
        for model in &models {
            let most = model.cells.iter().copied().max().unwrap_or(0);
            assert!(
                usize::from(most) < scene.blocks.len(),
                "{} uses a block that the text does not name",
                model.name
            );
        }
        for layer in &scene.layers {
            let path = format!("textures/blocks/{}.png", layer.name);
            assert!(
                JAR_TEXTURES.contains(&path.as_str()),
                "{path} is not read from the jar"
            );
        }
        let [grid] = scene.value("light_grid", [2.0]);
        let cabin = cabin::mesh(&scene, grid);
        let (_, w, h) = data::decode(&files.cabin).expect("the cabin's light");
        assert_eq!(
            (w, h),
            (cabin::LIGHT_WIDTH, cabin.light_height),
            "the cabin changed: run sky_train_cabin_light.py again"
        );
    }

    #[test]
    fn the_shipped_files_stay_small() {
        let files = Files::built_in();
        let bytes = files.models.len() + files.clouds.len() + files.cabin.len();
        assert!(bytes < 2 * 1024 * 1024, "{bytes} bytes");
    }

    #[test]
    fn everything_in_view_finds_room() {
        let files = Files::built_in();
        let models = data::read_models(&files.models);
        let (names, rects) = data::read_cloud_rects(&files.cloud_rects);
        let scene = Description::parse(&files.scene, &models, &names);
        let sun = Vec3::from_array(scene.value("sun", [0.7, 0.6, 0.3]));
        let meshes: Vec<_> = models
            .iter()
            .map(|m| mesh::mesh(m, &scene.blocks, sun))
            .collect();
        let mut contents = world::Contents::new(meshes.len());
        let mut most = [0; 2];
        // The widest view there is, all sorts of places, and far into a long session.
        for i in 0..600_u32 {
            let time = f64::from(i) * 7.3 + if i % 5 == 0 { 90_000.0 } else { 0.0 };
            for (k, land) in [[0.0, f32::MIN], [-1.7, -0.79]].into_iter().enumerate() {
                let view = world::View {
                    left: -3.5,
                    right: 0.7,
                    land,
                };
                let at = (time * -4.0, time, i * 7919);
                contents.fill(&scene, &meshes, (&rects, [2048.0; 2]), at, view, 0.8);
                most[k] = most[k].max(contents.places.len());
                assert!(contents.puffs.len() < world::MAX_CLOUDS, "clouds at {time}");
            }
        }
        let corners: usize = meshes.iter().map(|m| m.vertices.len()).sum();
        let bytes = corners * size_of::<mesh::WorldVertex>();
        eprintln!("at most {most:?} models, {bytes} bytes of corners");
        // With the pictures and what depends on the window's size it stays under 150 MB.
        assert!(bytes < 40 << 20, "{bytes} bytes of corners");
        assert!(most[0] < world::MAX_MODELS, "{most:?} models");
        assert!(most[1] * 4 < most[0] * 3, "{most:?} models");
    }

    /// A pier or a mast inside a deck would share planes with it, and two faces in one plane
    /// flicker.
    #[test]
    fn nothing_of_a_railway_stands_inside_its_deck() {
        let files = Files::built_in();
        let models = data::read_models(&files.models);
        let scene = Description::parse(&files.scene, &models, &[]);
        // Plants stand free inside their cell.
        let full =
            |block: u8| block != 0 && scene.blocks[usize::from(block)].kind != data::Kind::Cross;
        assert!(!scene.lines.is_empty());
        for line in &scene.lines {
            let (first, length) = (line.deck.0, line.deck.1 as i32);
            for (part, step) in [line.pier, line.mast] {
                assert_eq!(step as i32 % length, 0, "on the joints of the deck");
                if step <= 0.0 {
                    continue;
                }
                let part = &models[part];
                for deck in &models[first..first + line.decks] {
                    for (i, _) in part.cells.iter().enumerate().filter(|(_, b)| full(**b)) {
                        let (sx, sz) = (part.size[0], part.size[2]);
                        let cell = [i % sx, i / (sx * sz), i / sx % sz];
                        let at = |k: usize| {
                            cell[k] as i32 - i32::from(part.origin[k]) + i32::from(deck.origin[k])
                        };
                        let there = deck.at(at(0).rem_euclid(length), at(1), at(2));
                        assert!(!full(there), "{} in {} at {cell:?}", part.name, deck.name);
                    }
                }
            }
        }
    }

    /// Islands and towers reach into each other. Their tops lie on whole blocks, so two of them at
    /// one height would have faces in one plane, which flicker.
    #[test]
    fn what_reaches_into_each_other_stands_at_different_heights() {
        let files = Files::built_in();
        let models = data::read_models(&files.models);
        let (names, rects) = data::read_cloud_rects(&files.cloud_rects);
        let scene = Description::parse(&files.scene, &models, &names);
        let meshes: Vec<_> = models
            .iter()
            .map(|m| mesh::mesh(m, &scene.blocks, Vec3::Y))
            .collect();
        let land: Vec<bool> = (0..models.len())
            .map(|m| {
                let mut picks = scene.bands.iter().flat_map(|band| &band.picks);
                picks.any(|pick| pick.0 == m)
            })
            .collect();
        let mut contents = world::Contents::new(meshes.len());
        let view = world::View {
            left: -1.7,
            right: 0.7,
            land: [0.0, f32::MIN],
        };
        let mut met = 0;
        for i in 0..300_u32 {
            let time = f64::from(i) * 23.0;
            let at = (time * -4.0, time, i % 3);
            contents.fill(&scene, &meshes, (&rects, [2048.0; 2]), at, view, 0.0);
            let mut standing = Vec::new();
            for &(model, start, count) in &contents.groups {
                if land[model] {
                    let places = &contents.places[start as usize..(start + count) as usize];
                    standing.extend(places.iter().map(|p| {
                        let foot = Vec3::new(p.offset[0], p.offset[1], p.offset[2]);
                        let (low, high) = meshes[model].bounds;
                        (foot + low, foot + high, foot.y)
                    }));
                }
            }
            for (n, a) in standing.iter().enumerate() {
                for b in &standing[n + 1..] {
                    if a.0.cmplt(b.1).all() && b.0.cmplt(a.1).all() {
                        met += 1;
                        let apart = (a.2 - b.2).rem_euclid(1.0);
                        assert!(
                            (0.004..0.996).contains(&apart),
                            "{time}: {apart} apart, {a:?} and {b:?}"
                        );
                    }
                }
            }
        }
        assert!(met > 100, "only {met} reach into each other");
    }

    #[test]
    fn the_scene_keeps_to_its_size() {
        for thrifty in [false, true] {
            assert_eq!(internal_size((1, 1), thrifty), (1, 1));
            assert_eq!(internal_size((854, 480), thrifty), (641, 360));
            let (w, h) = internal_size((7680, 4320), thrifty);
            assert!(
                w * h <= if thrifty { 455_000 } else { 1_170_000 },
                "{w}x{h}"
            );
        }
    }

    #[test]
    fn broken_files_do_not_stop_the_scene() {
        assert!(data::read_models(b"not a picture").is_empty());
        assert!(data::decode(&[1, 2, 3]).is_none());
        let scene = Description::parse("box 1 2\nnonsense\nset look0 1 2 3 4", &[], &[]);
        assert_eq!(scene.problems.len(), 2);
        assert_eq!(scene.value("look0", [0.0; 4]), [1.0, 2.0, 3.0, 4.0]);
    }
}
