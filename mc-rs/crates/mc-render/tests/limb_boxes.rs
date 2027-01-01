//! Players and armour drawn as boxes (`mc_render::entity::limb`) against the same models sent to
//! the graphics card corner by corner, on a real GPU: a crowd in many poses, with both arm widths,
//! hidden skin layers, dyed and enchanted armour, the hurt colour and see-through bodies, and with
//! ordinary geometry before, between and behind them.
//!
//! Every byte must be equal. Skips (loudly) without a wgpu adapter.

use std::cell::RefCell;
use std::rc::Rc;

use glam::{Mat4, Vec3};
use mc_render::entity::item::append_armor_glint;
use mc_render::entity::layers::{ArmorSlot, LayerBlend};
use mc_render::entity::manager::{ArmorPoses, ModelKind, RenderManager};
use mc_render::entity::{tint, AnimParams, EntityAnimState, EntityPhase, EntityVertex};
use mc_render::sky::lightmap::LightmapParams;
use mc_render::{Camera, Gpu, GpuOptions, PhaseList, PhaseOrder, RenderError, RenderPhase};

const W: u32 = 960;
const H: u32 = 540;

fn gpu(sample_count: u32) -> Option<Gpu> {
    let options = GpuOptions {
        vsync: false,
        sample_count,
        low_power: false,
    };
    match Gpu::headless(W, H, options) {
        Ok(gpu) => Some(gpu),
        Err(RenderError::NoAdapter) => {
            eprintln!("SKIP: no wgpu adapter available on this machine");
            None
        }
        Err(error) => panic!("headless context creation failed: {error}"),
    }
}

/// The client's `Shared`: the list owns one handle, the test keeps the other.
struct Handle(Rc<RefCell<EntityPhase>>);

impl RenderPhase for Handle {
    fn record(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        cam: &Camera,
    ) {
        self.0.borrow_mut().record(gpu, enc, view, cam);
    }

    fn name(&self) -> &'static str {
        "test"
    }

    fn enabled(&self) -> bool {
        true
    }
}

fn draw(gpu: &mut Gpu, phase: &Rc<RefCell<EntityPhase>>, camera: &Camera) -> Vec<u8> {
    let mut phases = PhaseList::new();
    phases.clear_color = wgpu::Color {
        r: 0.4,
        g: 0.5,
        b: 0.6,
        a: 1.0,
    };
    phases.insert(PhaseOrder::ENTITIES, Box::new(Handle(phase.clone())));
    let frame = gpu.acquire().expect("acquire offscreen frame");
    phases.render(gpu, frame.view(), camera, 0.0);
    frame.present(&gpu.queue);
    gpu.read_pixels().expect("readback")
}

/// Every texel its own shade and every ninth empty, so that a wrong corner shows inside a face.
fn texture(seed: u32, width: u32, height: u32) -> Vec<u8> {
    (0..width * height)
        .flat_map(|i| {
            let n = (i ^ seed).wrapping_mul(0x9E37_79B9).rotate_left(11) ^ (i * 0x0101);
            let [r, g, b, _] = n.to_le_bytes();
            [
                r | 0x20,
                g | 0x20,
                b | 0x20,
                if n.is_multiple_of(9) { 0 } else { 255 },
            ]
        })
        .collect()
}

struct Person {
    kind: ModelKind,
    base: Mat4,
    params: AnimParams,
    parts: i8,
    light: u32,
    body: LayerBlend,
    color: [f32; 4],
    armour: LayerBlend,
    leather: bool,
    enchanted: bool,
}

const SKINS: [&str; 3] = ["test/skin0", "test/skin1", "test/skin2"];
const SHEET: &str = "test/armour";
const BOOTS: &str = "test/boots";
const OVERLAY: &str = "test/armour_overlay";
const GLINT: &str = "test/glint";
const WHITE: [f32; 4] = EntityVertex::WHITE;

fn crowd(frame: u32) -> Vec<Person> {
    (0..42u32)
        .map(|i| {
            let f = (i + frame * 42) as f32;
            let mut params = AnimParams::still();
            params.limb_swing = f * 1.37;
            params.limb_swing_amount = (f * 0.13).fract();
            params.age_in_ticks = 12_000.0 + f * 7.31;
            params.net_head_yaw = f * 13.7 % 90.0 - 45.0;
            params.head_pitch = f * 3.1 % 180.0 - 90.0;
            params.entity = EntityAnimState {
                sneaking: i % 5 == 1,
                child: i % 11 == 3,
                riding: i % 7 == 2,
                aimed_bow: i % 13 == 4,
                held_item_right: [0, 1, 3][i as usize % 3],
                swing_progress: if i % 4 == 0 { (f * 0.29).fract() } else { 0.0 },
                ..Default::default()
            };
            // Rows of seven, near ones larger than the picture is high.
            let at = Vec3::new(
                (i % 7) as f32 * 1.1 - 3.3 + (f * 0.37).fract(),
                -1.62,
                1.4 + (i / 7) as f32 * 1.9 + (f * 0.61).fract(),
            );
            let (body, color) = match i % 9 {
                2 | 5 => (LayerBlend::LivingHurt, WHITE),
                3 => (LayerBlend::Ghost, [1.0, 1.0, 1.0, 0.15]),
                4 => (LayerBlend::LivingHurtGhost, [1.0, 1.0, 1.0, 0.15]),
                _ => (LayerBlend::Opaque, WHITE),
            };
            Person {
                kind: if i % 2 == 0 {
                    ModelKind::Player
                } else {
                    ModelKind::PlayerSlim
                },
                base: Mat4::from_translation(at)
                    * Mat4::from_rotation_y(f * 0.77)
                    * Mat4::from_scale(Vec3::new(-0.9375, -0.9375, 0.9375))
                    * Mat4::from_translation(Vec3::new(0.0, -1.507_812_5, 0.0)),
                params,
                parts: (i * 37) as i8,
                light: ((i % 16) << 20) | ((i * 5 % 16) << 4),
                body,
                color,
                armour: if i % 9 == 5 {
                    LayerBlend::LivingHurt
                } else {
                    LayerBlend::Opaque
                },
                leather: i % 3 == 1,
                enchanted: i % 4 != 3,
            }
        })
        .collect()
}

/// How a crowd is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Vertices,
    /// Boxes, every piece's foil right behind it.
    Boxes,
    /// Boxes, the foil of a suit behind its last piece where the client lets it wait.
    FoilWaits,
}

fn push(
    gpu: &Gpu,
    phase: &mut EntityPhase,
    models: &mut RenderManager,
    crowd: &[Person],
    way: Way,
) {
    let boxes = way != Way::Vertices;
    let mut verts = Vec::new();
    for (i, person) in crowd.iter().enumerate() {
        let Person {
            kind,
            base,
            ref params,
            light,
            body,
            color,
            armour,
            ..
        } = *person;
        models.set_player_model_visibility(kind, false, person.parts);
        let skin = SKINS[i / 5 % 3];
        if boxes {
            let pushed = phase.push_limbs(gpu, skin, body, light, color, |out| {
                assert!(models.emit_player_limbs(kind, base, params, out));
            });
            assert!(pushed.len() >= 6);
        } else {
            verts.clear();
            models.emit_with(kind, base, params, &mut verts);
            tint(&mut verts, color);
            phase.push_blended_lit(skin, body, light, &verts);
        }
        let mut poses = ArmorPoses::default();
        let mut waiting = Vec::new();
        let foil = |phase: &mut EntityPhase, waiting: &mut Vec<_>| {
            for piece in waiting.drain(..) {
                let age = params.age_in_ticks;
                phase.push_limb_foil(GLINT, LayerBlend::Glint, light, piece, age);
            }
        };
        for (at, slot) in ArmorSlot::DRAW_ORDER.into_iter().enumerate() {
            if (i + at) % 6 == 5 {
                continue;
            }
            let dye = if person.leather {
                [0.35, 0.6, 0.1 * at as f32, 1.0]
            } else {
                WHITE
            };
            let sheet = match slot {
                ArmorSlot::Boots if i % 7 != 6 => BOOTS,
                _ => SHEET,
            };
            if boxes {
                if way == Way::Boxes || phase.foil_goes_first(slot, params.net_head_yaw, [sheet]) {
                    foil(phase, &mut waiting);
                }
                let pushed = phase.push_limbs(gpu, sheet, armour, light, dye, |out| {
                    assert!(models.emit_armor_limbs(kind, slot, params, base, &mut poses, out));
                });
                if person.leather {
                    let again = pushed.clone();
                    phase.push_limbs_again(gpu, OVERLAY, armour, light, WHITE, again);
                }
                if person.enchanted {
                    waiting.push(pushed);
                }
            } else {
                verts.clear();
                models.emit_armor_slot_for_entity(kind, slot, params, base, &mut poses, &mut verts);
                let worn = verts.len();
                if person.leather {
                    let mut dyed = verts.clone();
                    tint(&mut dyed, dye);
                    phase.push_blended_lit(sheet, armour, light, &dyed);
                    phase.push_blended_lit(OVERLAY, armour, light, &verts);
                } else {
                    phase.push_blended_lit(sheet, armour, light, &verts);
                }
                if person.enchanted {
                    append_armor_glint(&mut verts, worn, params.age_in_ticks);
                    phase.push_blended_lit(GLINT, LayerBlend::Glint, light, &verts[worn..]);
                }
            }
        }
        foil(phase, &mut waiting);
        // Somebody drawn from vertices in between, some of them with the skin just used.
        if i % 4 == 1 {
            verts.clear();
            let base = Mat4::from_translation(Vec3::new(0.4, 0.3, 0.5)) * base;
            models.emit_with(ModelKind::Zombie, base, params, &mut verts);
            phase.push_blended_lit(skin, LayerBlend::Opaque, light, &verts);
        }
    }
}

fn phase(gpu: &Gpu) -> EntityPhase {
    let mut phase = EntityPhase::new(gpu);
    for (seed, skin) in SKINS.into_iter().enumerate() {
        phase.upload_texture(gpu, skin, &texture(seed as u32 + 1, 64, 64), 64, 64);
    }
    phase.upload_texture(gpu, SHEET, &texture(77, 64, 32), 64, 32);
    phase.upload_texture(gpu, OVERLAY, &texture(78, 64, 32), 64, 32);
    phase.upload_texture(gpu, GLINT, &texture(79, 64, 64), 64, 64);
    // As vanilla's: nothing on the upper half of the legs.
    let mut boots = texture(80, 64, 32);
    for y in 20..26 {
        for x in 0..16 {
            boots[(y * 64 + x) * 4 + 3] = 0;
        }
    }
    phase.upload_texture(gpu, BOOTS, &boots, 64, 32);
    phase.set_lightmap_params(
        gpu,
        LightmapParams {
            sun_brightness: 0.7,
            ..LightmapParams::default()
        },
    );
    assert!(!phase.takes_limb_boxes());
    phase.prepare_limb_boxes(gpu);
    assert!(phase.takes_limb_boxes());
    phase
}

/// Pixels that are not the same.
fn different(a: &[u8], b: &[u8]) -> usize {
    assert_eq!(a.len(), b.len());
    let pixels = a.chunks_exact(4).zip(b.chunks_exact(4));
    pixels.filter(|(a, b)| a != b).count()
}

#[test]
fn boxes_draw_what_the_vertices_draw() {
    for samples in [1, 4] {
        let Some(mut gpu) = gpu(samples) else {
            return;
        };
        eprintln!("{:?}, {samples} samples", gpu.adapter_info());
        let phase = Rc::new(RefCell::new(phase(&gpu)));
        let mut models = RenderManager::new();
        let mut camera = Camera::default();
        camera.set_viewport(W, H);
        let (mut wrong, mut waited, mut draws) = (Vec::new(), 0, [0; 3]);
        for shot in 0..12u32 {
            camera.yaw = shot as f32 * 5.3 - 27.0;
            camera.pitch = shot as f32 * 1.7 - 6.0;
            camera.update();
            let crowd = crowd(shot);
            let mut pictures = Vec::new();
            let mut places = Vec::new();
            for (way, draws) in [Way::Vertices, Way::Boxes, Way::FoilWaits]
                .into_iter()
                .zip(&mut draws)
            {
                {
                    let mut phase = phase.borrow_mut();
                    phase.begin();
                    push(&gpu, &mut phase, &mut models, &crowd, way);
                    phase.finish(&gpu);
                    let places_now: Vec<[u32; 3]> = phase
                        .vertex_positions()
                        .map(|at| at.map(f32::to_bits))
                        .collect();
                    assert_eq!(places_now.len(), phase.vertex_count());
                    places.push(places_now);
                    *draws += phase.batch_count();
                }
                pictures.push(draw(&mut gpu, &phase, &camera));
            }
            assert!(
                places[0] == places[1],
                "the boxes are the vertices, in order"
            );
            assert_eq!(places[0].len(), places[2].len());
            let background = &pictures[0][..4];
            let covered = pictures[0]
                .chunks_exact(4)
                .filter(|pixel| *pixel != background)
                .count();
            assert!(covered > 20_000, "{covered}: the crowd is in the picture");
            let pixels = different(&pictures[0], &pictures[1]);
            if pixels != 0 {
                wrong.push((shot, pixels));
            }
            waited += different(&pictures[0], &pictures[2]);
        }
        eprintln!("draws: {draws:?}; pixels that waiting foil changes: {waited}");
        assert!(wrong.is_empty(), "(picture, pixels): {wrong:?}");
        assert!(draws[1] < draws[0] && draws[2] < draws[1]);
        // Single pixels where the planes of two pieces cross.
        assert!(waited < 60, "{waited} pixels");
    }
}

/// The texture the skins share grows, and takes skins again that were not drawn for long; a skin
/// without a place in it is drawn all the same.
#[test]
fn more_skins_than_places_draw_the_same() {
    let Some(mut gpu) = gpu(1) else {
        return;
    };
    let mut entities = phase(&gpu);
    let skins: Vec<String> = (0..300).map(|i| format!("test/many{i}")).collect();
    for (seed, skin) in skins.iter().enumerate() {
        entities.upload_texture(&gpu, skin, &texture(900 + seed as u32, 64, 64), 64, 64);
    }
    let phase = Rc::new(RefCell::new(entities));
    let mut models = RenderManager::new();
    let mut camera = Camera::default();
    camera.set_viewport(W, H);
    camera.update();
    let crowd: Vec<Person> = (0..8).flat_map(crowd).collect();
    let mut draws = Vec::new();
    // 300 skins in sight, then the first 40 again and again, then the last ones.
    let shown = [0..300, 0..300, 0..300, 0..300]
        .into_iter()
        .chain(std::iter::repeat_n(0..40, 610))
        .chain([260..300, 260..300, 260..300]);
    for (frame, shown) in shown.enumerate() {
        let looks = !(4..=612).contains(&frame);
        let mut pictures = Vec::new();
        for boxes in [false, true] {
            if !boxes && !looks {
                continue;
            }
            let mut verts = Vec::new();
            {
                let mut phase = phase.borrow_mut();
                phase.begin();
                for i in shown.clone() {
                    let person = &crowd[i];
                    let (kind, base, light) = (person.kind, person.base, person.light);
                    if boxes {
                        phase.push_limbs(
                            &gpu,
                            &skins[i],
                            LayerBlend::Opaque,
                            light,
                            WHITE,
                            |out| {
                                models.emit_player_limbs(kind, base, &person.params, out);
                            },
                        );
                    } else {
                        verts.clear();
                        models.emit_with(kind, base, &person.params, &mut verts);
                        phase.push_blended_lit(&skins[i], LayerBlend::Opaque, light, &verts);
                    }
                }
                phase.finish(&gpu);
                if boxes && looks {
                    draws.push(phase.batch_count());
                }
            }
            if looks {
                pictures.push(draw(&mut gpu, &phase, &camera));
            }
        }
        if looks {
            assert_eq!(different(&pictures[0], &pictures[1]), 0, "frame {frame}");
        }
    }
    // 64 places, then 128, then 256: the first skins share a draw and the rest have their own.
    // When most have not been drawn for long, the last ones get places too.
    assert_eq!(draws, [237, 173, 45, 45, 1, 40, 1, 1]);
}
