//! Tile entities that stand still: closed chests, signs and heads.
//!
//! Such a model looks the same in every frame except for where the camera is, so its shape stays on
//! the graphics card and a frame only sends where each one stands and how bright it is
//! ([`super::tilepass::TilePhase::push_still`]).
//!
//! # The same bits
//!
//! The picture is the one [`super::tilepass::TileModels`] draws, to the last bit of every corner.
//! That model walk turns each corner by a matrix and adds the matrix's translation last, and the
//! translation itself is the block's place plus one step per matrix in the chain, each rounded in
//! turn. So a shape keeps its corners turned and not moved, a [`StillPose`] keeps the steps, and
//! [`StillPose::origins`] adds them up in the same order: the vertex shader's one addition then
//! rounds as the walk's last one did. Adding the steps to each other first would save a few
//! additions and move corners by the last bit, which is enough to change pixels along an edge.

use std::ops::Range;
use std::sync::OnceLock;

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3, Vec4};

use super::models::ModelKind;
use super::tile::{
    chest_lid_angle, skull_rotation_degrees, wall_facing_degrees, SkullMount, SkullVariant,
    SIGN_SCALE, SIGN_TEXT_SCALE,
};
use super::tilepass::TileModels;
use super::{AnimParams, EntityModel, EntityVertex};

/// One corner of a kept shape: turned and scaled, not moved.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub(super) struct StillVertex {
    pos: [f32; 3],
    uv: [f32; 2],
    normal: [f32; 3],
    /// Which of the instance's origins this corner's box hangs on.
    part: u32,
}

/// One tile entity that stands still.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub(super) struct StillInstance {
    /// The camera-relative place of each part.
    pub origins: [[f32; 3]; PARTS],
    /// World lightmap brightness, `0..1` ([`super::tilepass::TileVertex::light`]).
    pub light: f32,
}

/// The most parts a model here has: a chest's lid, knob and base.
const PARTS: usize = 3;

pub(super) const STILL_VERTEX_LAYOUTS: [wgpu::VertexBufferLayout<'static>; 2] = [
    wgpu::VertexBufferLayout {
        array_stride: core::mem::size_of::<StillVertex>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x2, 2 => Float32x3, 3 => Uint32],
    },
    wgpu::VertexBufferLayout {
        array_stride: core::mem::size_of::<StillInstance>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &wgpu::vertex_attr_array![4 => Float32x3, 5 => Float32x3, 6 => Float32x3, 7 => Float32],
    },
];

/// One way a still tile entity can stand: a shape, and the steps from its block to its parts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StillPose(u8);

/// A pose's part of the table.
#[derive(Clone, Copy, Debug)]
struct Pose {
    shape: u8,
    /// Added to the block's place first.
    lift: Vec3,
    /// Added after it, one by one.
    steps: [Vec3; 3],
    /// Added last, one for each part.
    parts: [Vec3; PARTS],
    text: Option<StillText>,
}

/// Where the text of a sign goes: what [`super::tile::sign_text_matrix`] does to it, without the
/// sign's place.
#[derive(Clone, Copy, Debug)]
pub struct StillText {
    /// The matrix the text is laid out under, not moved. Every corner of the text wants
    /// [`StillPose::text_origin`] added.
    pub turn: Mat4,
    /// The board's own turn, for the light on the text.
    pub board: Mat4,
    step: Vec3,
}

const CHESTS: u8 = 0;
const LARGE_CHESTS: u8 = CHESTS + 4;
const STANDING_SIGNS: u8 = LARGE_CHESTS + 4 * 3;
const WALL_SIGNS: u8 = STANDING_SIGNS + 16;
const SKELETON_HEADS: u8 = WALL_SIGNS + 4;
/// How many ways one head model can stand: sixteen turns on the floor, the same sixteen for
/// `NORTH` (whose renderer branch leaves the turn alone), and the three other walls.
const HEADS: u8 = 16 * 2 + 3;
const HUMANOID_HEADS: u8 = SKELETON_HEADS + HEADS;
const POSES: u8 = HUMANOID_HEADS + HEADS;

/// The metadata behind each of the four directions [`wall_facing_degrees`] tells apart.
const FACINGS: [i32; 4] = [3, 2, 4, 5];

/// The index of `metadata` in [`FACINGS`].
fn facing(metadata: u8) -> u8 {
    match metadata {
        2 => 1,
        4 => 2,
        5 => 3,
        _ => 0,
    }
}

/// The extra step to a large chest's middle ([`super::tile::chest_matrix`]'s `double_offset`).
const DOUBLE_OFFSETS: [Vec3; 3] = [
    Vec3::ZERO,
    Vec3::new(1.0, 0.0, 0.0),
    Vec3::new(0.0, 0.0, -1.0),
];

impl StillPose {
    /// A closed chest of any kind ([`TileModels::emit_chest`], [`TileModels::emit_ender_chest`]).
    /// `double_offset` is a large chest's, `None` for a single one. `None` for an offset no chest
    /// has.
    #[must_use]
    pub fn chest(metadata: u8, double_offset: Option<Vec3>) -> Option<Self> {
        let facing = facing(metadata);
        let Some(offset) = double_offset else {
            return Some(Self(CHESTS + facing));
        };
        let offset = DOUBLE_OFFSETS.iter().position(|&known| known == offset)?;
        Some(Self(LARGE_CHESTS + facing * 3 + offset as u8))
    }

    /// A sign's board ([`TileModels::emit_sign`]).
    #[must_use]
    pub fn sign(standing: bool, metadata: u8) -> Option<Self> {
        if standing {
            (metadata < 16).then(|| Self(STANDING_SIGNS + metadata))
        } else {
            Some(Self(WALL_SIGNS + facing(metadata)))
        }
    }

    /// A head ([`TileModels::emit_skull`]). `None` for a turn past the sixteen a player can place.
    #[must_use]
    pub fn skull(metadata: u8, skull_type: u8, rotation: u8) -> Option<Self> {
        let first = match SkullVariant::from_id(skull_type).model() {
            ModelKind::HumanoidHead => HUMANOID_HEADS,
            _ => SKELETON_HEADS,
        };
        let stand = match SkullMount::from_meta(metadata) {
            SkullMount::Floor if rotation < 16 => rotation,
            SkullMount::North if rotation < 16 => 16 + rotation,
            SkullMount::South => 32,
            SkullMount::West => 33,
            SkullMount::East => 34,
            _ => return None,
        };
        Some(Self(first + stand))
    }

    /// The shape, for grouping: neighbours in a draw list with the same shape and texture are one
    /// draw.
    #[must_use]
    pub fn shape(self) -> u8 {
        self.data().shape
    }

    /// Where the text goes on a sign, `None` for everything else.
    #[must_use]
    pub fn text(self) -> Option<&'static StillText> {
        self.data().text.as_ref()
    }

    /// What [`StillText::turn`] leaves out, for the sign at `rel`.
    #[must_use]
    pub fn text_origin(self, rel: Vec3) -> Vec3 {
        let pose = self.data();
        let step = pose.text.as_ref().map_or(Vec3::ZERO, |text| text.step);
        pose.base(rel) + step
    }

    /// Where each part is, for the tile entity at `rel`: the translation the model walk's matrices
    /// end up with, added up in their order.
    pub(super) fn origins(self, rel: Vec3) -> [[f32; 3]; PARTS] {
        let pose = self.data();
        let base = pose.base(rel);
        pose.parts.map(|step| (base + step).into())
    }

    /// The pose's vertices in the shared buffer.
    pub(super) fn vertices(self) -> Range<u32> {
        table().shapes[usize::from(self.shape())].clone()
    }

    fn data(self) -> &'static Pose {
        &table().poses[usize::from(self.0)]
    }
}

impl Pose {
    fn base(&self, rel: Vec3) -> Vec3 {
        self.steps
            .iter()
            .fold(rel + self.lift, |at, &step| at + step)
    }
}

/// Every shape and every pose.
struct StillTable {
    vertices: Vec<StillVertex>,
    /// Each shape's part of `vertices`.
    shapes: Vec<Range<u32>>,
    poses: Vec<Pose>,
}

/// All shapes' vertices, for the one buffer they are kept in.
pub(super) fn vertices() -> &'static [StillVertex] {
    &table().vertices
}

fn table() -> &'static StillTable {
    static TABLE: OnceLock<StillTable> = OnceLock::new();
    TABLE.get_or_init(StillTable::new)
}

/// Multiplies `turn` by each matrix in turn, keeping the translations apart: the result has none,
/// and `steps` gets what each multiplication would have added to it.
fn turn_by(mut turn: Mat4, matrices: &[Mat4], steps: &mut Vec<Vec3>) -> Mat4 {
    for matrix in matrices {
        turn *= *matrix;
        let step = turn.w_axis.truncate();
        if step != Vec3::ZERO {
            steps.push(step);
        }
        turn.w_axis = Vec4::W;
    }
    turn
}

impl StillTable {
    fn new() -> Self {
        let mut table = Self {
            vertices: Vec::new(),
            shapes: Vec::new(),
            poses: Vec::new(),
        };
        let mut models = TileModels::new(false);
        let closed = chest_lid_angle(0.0, 0.0, 0.0, &[]);

        // Each chain below is the renderer's own ([`super::tile::chest_matrix`],
        // [`super::tile::sign_matrix`], [`super::tile::skull_transform`]) after its first
        // translation, which is `rel` plus the lift.
        let chest_lift = Vec3::new(0.0, 1.0, 1.0);
        let chest_turn = |metadata: i32, offset: Vec3, steps: &mut Vec<Vec3>| {
            let matrices = [
                Mat4::from_scale(Vec3::new(1.0, -1.0, -1.0)),
                Mat4::from_translation(Vec3::new(0.5, 0.5, 0.5)),
                Mat4::from_translation(offset),
                Mat4::from_rotation_y(wall_facing_degrees(metadata).to_radians()),
                Mat4::from_translation(Vec3::new(-0.5, -0.5, -0.5)),
            ];
            turn_by(Mat4::IDENTITY, &matrices, steps)
        };
        let still = AnimParams::still();

        let lid = models.chest.chest_lid;
        models.chest.model.get_mut(lid).rotate_angle[0] = closed;
        models.chest.pose_only(&still);
        for metadata in FACINGS {
            let mut steps = Vec::new();
            let turn = chest_turn(metadata, Vec3::ZERO, &mut steps);
            let (shape, parts) = table.add_shape(&models.chest, &still, turn);
            table.add_pose(shape, chest_lift, &steps, parts, None);
        }

        let lid = models.large_chest.chest_lid;
        models.large_chest.model.get_mut(lid).rotate_angle[0] = closed;
        models.large_chest.pose_only(&still);
        for metadata in FACINGS {
            let turn = chest_turn(metadata, Vec3::ZERO, &mut Vec::new());
            let (shape, parts) = table.add_shape(&models.large_chest, &still, turn);
            for offset in DOUBLE_OFFSETS {
                let mut steps = Vec::new();
                chest_turn(metadata, offset, &mut steps);
                table.add_pose(shape, chest_lift, &steps, parts, None);
            }
        }

        let signs = (0..16)
            .map(|metadata| (true, metadata))
            .chain(FACINGS.map(|metadata| (false, metadata)));
        for (standing, metadata) in signs {
            let mut steps = Vec::new();
            let board = if standing {
                let yaw = (metadata * 360) as f32 / 16.0;
                turn_by(
                    Mat4::IDENTITY,
                    &[Mat4::from_rotation_y((-yaw).to_radians())],
                    &mut steps,
                )
            } else {
                let yaw = wall_facing_degrees(metadata);
                turn_by(
                    Mat4::IDENTITY,
                    &[
                        Mat4::from_rotation_y((-yaw).to_radians()),
                        Mat4::from_translation(Vec3::new(0.0, -0.3125, -0.4375)),
                    ],
                    &mut steps,
                )
            };
            let stick = models.sign.sign_stick;
            models.sign.model.get_mut(stick).show_model = standing;
            models.sign.pose_only(&still);
            let model = turn_by(
                board,
                &[Mat4::from_scale(Vec3::new(
                    SIGN_SCALE,
                    -SIGN_SCALE,
                    -SIGN_SCALE,
                ))],
                &mut Vec::new(),
            );
            let (shape, parts) = table.add_shape(&models.sign, &still, model);
            // java: `translate(0, 0.5F * f, 0.07F * f)`, `scale(f3, -f3, f3)`.
            let mut text_steps = Vec::new();
            let turn = turn_by(
                board,
                &[
                    Mat4::from_translation(Vec3::new(0.0, 0.5 * SIGN_SCALE, 0.07 * SIGN_SCALE)),
                    Mat4::from_scale(Vec3::new(
                        SIGN_TEXT_SCALE,
                        -SIGN_TEXT_SCALE,
                        SIGN_TEXT_SCALE,
                    )),
                ],
                &mut text_steps,
            );
            let text = StillText {
                turn,
                board,
                step: text_steps[0],
            };
            let lift = Vec3::new(0.5, 0.75 * SIGN_SCALE, 0.5);
            table.add_pose(shape, lift, &steps, parts, Some(text));
        }

        let head = Mat4::from_scale(Vec3::new(-1.0, -1.0, 1.0));
        for humanoid in [false, true] {
            let mut turned: Vec<(u8, [Vec3; PARTS])> = Vec::new();
            for rotation in 0..16 {
                let params = AnimParams {
                    net_head_yaw: skull_rotation_degrees(rotation),
                    ..AnimParams::still()
                };
                turned.push(if humanoid {
                    models.humanoid_head.pose_only(&params);
                    table.add_shape(&models.humanoid_head, &params, head)
                } else {
                    models.skeleton_head.pose_only(&params);
                    table.add_shape(&models.skeleton_head, &params, head)
                });
            }
            // The renderer's own offsets; a wall's turn is one of the sixteen (180, 270 and 90
            // degrees), whatever the head's own is.
            let stands = (0..16)
                .map(|rotation| (rotation, Vec3::new(0.5, 0.0, 0.5)))
                .chain((0..16).map(|rotation| (rotation, Vec3::new(0.5, 0.25, 0.74))))
                .chain([
                    (8, Vec3::new(0.5, 0.25, 0.26)),
                    (12, Vec3::new(0.74, 0.25, 0.5)),
                    (4, Vec3::new(0.26, 0.25, 0.5)),
                ]);
            for (rotation, lift) in stands {
                let (shape, parts) = turned[rotation];
                table.add_pose(shape, lift, &[], parts, None);
            }
        }
        assert_eq!(table.poses.len(), usize::from(POSES));
        table
    }

    /// Adds `model`, already posed, under `turn`: its shape and the step to each of its parts.
    fn add_shape(
        &mut self,
        model: &impl EntityModel,
        params: &AnimParams,
        turn: Mat4,
    ) -> (u8, [Vec3; PARTS]) {
        let start = self.vertices.len() as u32;
        let mut parts = [Vec3::ZERO; PARTS];
        let mut boxes: Vec<EntityVertex> = Vec::new();
        for (part, &id) in model.model().roots().iter().enumerate() {
            boxes.clear();
            parts[part] = model
                .model()
                .emit_part_unmoved(id, params.scale, turn, &mut boxes);
            self.vertices.extend(boxes.iter().map(|vertex| StillVertex {
                pos: vertex.pos,
                uv: vertex.uv,
                normal: vertex.normal,
                part: part as u32,
            }));
        }
        self.shapes.push(start..self.vertices.len() as u32);
        ((self.shapes.len() - 1) as u8, parts)
    }

    fn add_pose(
        &mut self,
        shape: u8,
        lift: Vec3,
        steps: &[Vec3],
        parts: [Vec3; PARTS],
        text: Option<StillText>,
    ) {
        let mut all = [Vec3::ZERO; 3];
        all[..steps.len()].copy_from_slice(steps);
        self.poses.push(Pose {
            shape,
            lift,
            steps: all,
            parts,
            text,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::tile::{sign_matrix, sign_text_matrix};
    use super::*;

    /// Places near and far, with the fractions a moving camera has.
    fn places() -> impl Iterator<Item = Vec3> {
        let mut random = 0x2545_F491_4F6C_DD1D_u64;
        let mut next = move |span: f32| {
            random ^= random >> 12;
            random ^= random << 25;
            random ^= random >> 27;
            (random >> 40) as f32 / (1_u64 << 24) as f32 * span - span * 0.5
        };
        (0..200).map(move |i| {
            let span = [0.01, 2.0, 30.0, 128.0][i % 4];
            Vec3::new(next(span), next(span), next(span))
        })
    }

    /// The corners the vertex shader makes for `pose` at `rel`.
    fn drawn(pose: StillPose, rel: Vec3) -> Vec<EntityVertex> {
        let origins = pose.origins(rel);
        let range = pose.vertices();
        vertices()[range.start as usize..range.end as usize]
            .iter()
            .map(|vertex| {
                let origin = origins[vertex.part as usize];
                EntityVertex {
                    pos: core::array::from_fn(|i| vertex.pos[i] + origin[i]),
                    uv: vertex.uv,
                    normal: vertex.normal,
                    color: EntityVertex::WHITE,
                }
            })
            .collect()
    }

    /// Bit for bit, but for the sign of a zero.
    fn assert_same(pose: StillPose, rel: Vec3, walked: &[EntityVertex], what: &str) {
        let drawn = drawn(pose, rel);
        assert_eq!(drawn.len(), walked.len(), "{what}");
        for (index, (drawn, walked)) in drawn.iter().zip(walked).enumerate() {
            assert_eq!(drawn, walked, "{what}: corner {index} at {rel}");
        }
    }

    /// Every closed chest, at every place, is the model walk's.
    #[test]
    fn closed_chests_are_the_model_walks_to_the_bit() {
        let mut models = TileModels::new(false);
        let mut verts = Vec::new();
        for rel in places() {
            for metadata in 0..=6 {
                verts.clear();
                models.emit_ender_chest(rel, metadata, 0.0, 0.0, 0.3, &mut verts);
                let pose = StillPose::chest(metadata, None).expect("a single chest");
                assert_same(pose, rel, &verts, "single");
                for offset in DOUBLE_OFFSETS {
                    verts.clear();
                    models.emit_chest(
                        rel,
                        metadata,
                        false,
                        true,
                        offset,
                        0.0,
                        0.0,
                        &[],
                        0.7,
                        &mut verts,
                    );
                    let pose = StillPose::chest(metadata, Some(offset)).expect("a large chest");
                    assert_same(pose, rel, &verts, "large");
                }
            }
        }
        assert_eq!(StillPose::chest(2, Some(Vec3::ONE)), None);
    }

    /// Every sign's board, and the matrix of its text.
    #[test]
    fn signs_and_their_text_are_the_model_walks_to_the_bit() {
        let mut models = TileModels::new(false);
        let mut verts = Vec::new();
        for rel in places() {
            for standing in [true, false] {
                for metadata in 0..16 {
                    verts.clear();
                    let (_, board) = models.emit_sign(rel, standing, metadata, &mut verts);
                    let pose = StillPose::sign(standing, metadata).expect("a sign");
                    assert_same(pose, rel, &verts, "sign");
                    assert_eq!(board, sign_matrix(rel, standing, i32::from(metadata)));
                    let matrix = sign_text_matrix(board);
                    let text = pose.text().expect("a sign has text");
                    let at = pose.text_origin(rel);
                    for corner in [
                        Vec3::new(-45.0, -20.0, 0.0),
                        Vec3::new(3.5, 7.99, 0.0),
                        Vec3::new(44.0, 19.0, 0.0),
                    ] {
                        assert_eq!(
                            text.turn.transform_point3(corner) + at,
                            matrix.transform_point3(corner),
                            "text at {rel}"
                        );
                    }
                    assert_eq!(
                        text.board.transform_vector3(Vec3::NEG_Z),
                        board.transform_vector3(Vec3::NEG_Z)
                    );
                }
            }
        }
        assert_eq!(StillPose::sign(true, 16), None);
    }

    /// Every head on the floor and on every wall.
    #[test]
    fn heads_are_the_model_walks_to_the_bit() {
        let mut models = TileModels::new(false);
        let mut verts = Vec::new();
        for rel in places().take(40) {
            for skull_type in 0..6 {
                for metadata in 0..8 {
                    for rotation in 0..16 {
                        verts.clear();
                        models.emit_skull(rel, metadata, skull_type, rotation, &mut verts);
                        let pose =
                            StillPose::skull(metadata, skull_type, rotation).expect("a head");
                        assert_same(pose, rel, &verts, "head");
                    }
                }
            }
        }
        assert_eq!(
            StillPose::skull(1, 0, 16),
            None,
            "a turn no player can place"
        );
        assert_eq!(
            StillPose::skull(3, 0, 200),
            StillPose::skull(3, 0, 0),
            "a wall's turn is the wall's"
        );
    }
}
