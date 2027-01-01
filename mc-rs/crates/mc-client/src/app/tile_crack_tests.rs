//! The breaking cracks of chests, ender chests, signs and skulls, pixel for pixel (test only).
//!
//! java: `RenderGlobal.renderEntities:708-739` draws these four blocks' cracks itself, because
//! `drawBlockDamageTexture` skips them: after every tile entity has been drawn it calls
//! `preRenderDamagedBlocks` and runs the block's `TileEntitySpecialRenderer` once more per entry of
//! `damagedBlocks`, with the destroy stage, which binds `destroy_stage_N` under a texture matrix
//! and draws the same model again. The state it draws under: `tryBlendFuncSeparate(774, 768, 1, 0)`
//! (a multiply by twice the crack), `doPolygonOffset(-3, -3)`, `alphaFunc(516, 0.1)`, depth test
//! `LEQUAL` with depth writes, the standard item lighting and the tile entity's lightmap.
//!
//! These tests drive the live client (blocks in a world, `S25` packets, the installed phases, an
//! offscreen frame) and compare every pixel with [`Reference`], a small software model of that
//! fixed-function pipeline fed by [`tesr`], which transcribes the four renderers' matrix calls and
//! model boxes from the Java. A pixel the reference itself is unsure about (a texel or face edge
//! within a twelfth of a pixel) is left out of the comparison.
//!
//! A chest's lid and base overlap by a sixteenth of a block, so their sides share four planes
//! there. Both cracks land on that strip (`LEQUAL` passes an equal depth); a real GPU's last bits
//! may let one fail, which is z-fighting, in vanilla too. Here both must land, everywhere.
//!
//! A child of `driver`, so it can reach `Client`'s private per-frame steps. Needs the vanilla jar
//! and a GPU adapter; skips without either. `MC_TILE_CRACK_PNG_DIR` writes the frames as PNGs.

use std::collections::BTreeMap;

use super::*;
use crate::net::channel::NetHandle;
use crate::net::ToGame;
use mc_data::{BlockId, BlockState};
use mc_protocol::play::{s2c, S2CPlay};

#[path = "tile_still_tests.rs"]
mod tile_still_tests;

/// The frames' width and height.
const SIZE: usize = 256;
/// `clear_color`, as the bytes the target holds.
const CLEAR: [u8; 3] = [64, 128, 191];
/// The largest channel difference that still counts as equal: one unit for the target's rounding,
/// one for the interpolated lighting's.
const TOLERANCE: u8 = 2;

const CHEST: u16 = 54;
const STANDING_SIGN: u16 = 63;
const WALL_SIGN: u16 = 68;
const ENDER_CHEST: u16 = 130;
const SKULL: u16 = 144;
const TRAPPED_CHEST: u16 = 146;

// ---- the fixed-function model --------------------------------------------------------------

/// A column-major matrix, `m[column][row]`.
type Mat = [[f64; 4]; 4];

const IDENTITY: Mat = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

fn mul(a: &Mat, b: &Mat) -> Mat {
    let mut out = [[0.0; 4]; 4];
    for (column, out) in out.iter_mut().enumerate() {
        for (row, out) in out.iter_mut().enumerate() {
            *out = (0..4).map(|k| a[k][row] * b[column][k]).sum();
        }
    }
    out
}

fn apply(m: &Mat, v: [f64; 4]) -> [f64; 4] {
    std::array::from_fn(|row| (0..4).map(|k| m[k][row] * v[k]).sum())
}

/// The modelview stack's top, with `GlStateManager`'s calls.
#[derive(Clone, Copy)]
struct Stack(Mat);

impl Stack {
    fn translate(&mut self, x: f64, y: f64, z: f64) {
        let mut m = IDENTITY;
        m[3] = [x, y, z, 1.0];
        self.0 = mul(&self.0, &m);
    }

    fn scale(&mut self, x: f64, y: f64, z: f64) {
        let mut m = IDENTITY;
        (m[0][0], m[1][1], m[2][2]) = (x, y, z);
        self.0 = mul(&self.0, &m);
    }

    /// `rotate(degrees, axis)` about the X (0), Y (1) or Z (2) axis.
    fn rotate(&mut self, degrees: f64, axis: usize) {
        let (sin, cos) = degrees.to_radians().sin_cos();
        let (a, b) = [(1, 2), (2, 0), (0, 1)][axis];
        let mut m = IDENTITY;
        m[a][a] = cos;
        m[b][b] = cos;
        m[a][b] = sin;
        m[b][a] = -sin;
        self.0 = mul(&self.0, &m);
    }
}

/// `PositionTextureVertex`, in blocks.
#[derive(Clone, Copy)]
struct Corner {
    pos: [f64; 3],
    uv: [f64; 2],
}

/// `ModelBox`'s six `TexturedQuad`s, at `renderEntities`' scale of 1/16.
fn model_box(
    texture: [i32; 2],
    offset: [i32; 2],
    origin: [f64; 3],
    size: [i32; 3],
    grow: f64,
) -> [[Corner; 4]; 6] {
    let [w, h, d] = size;
    let [x1, y1, z1] = origin.map(|v| v - grow);
    let [x2, y2, z2]: [f64; 3] = std::array::from_fn(|i| origin[i] + f64::from(size[i]) + grow);
    let corners = [
        [x1, y1, z1],
        [x2, y1, z1],
        [x2, y2, z1],
        [x1, y2, z1],
        [x1, y1, z2],
        [x2, y1, z2],
        [x2, y2, z2],
        [x1, y2, z2],
    ];
    let [tx, ty] = offset;
    // java: `TexturedQuad`'s constructor, vertex 0 to 3.
    let quad = |index: [usize; 4], u1: i32, v1: i32, u2: i32, v2: i32| -> [Corner; 4] {
        let uv = [[u2, v1], [u1, v1], [u1, v2], [u2, v2]];
        std::array::from_fn(|i| Corner {
            pos: corners[index[i]].map(|v| v * 0.0625),
            uv: [
                f64::from(uv[i][0]) / f64::from(texture[0]),
                f64::from(uv[i][1]) / f64::from(texture[1]),
            ],
        })
    };
    [
        quad([5, 1, 2, 6], tx + d + w, ty + d, tx + d + w + d, ty + d + h),
        quad([0, 4, 7, 3], tx, ty + d, tx + d, ty + d + h),
        quad([5, 4, 0, 1], tx + d, ty, tx + d + w, ty + d),
        quad([2, 3, 7, 6], tx + d + w, ty + d, tx + d + w + w, ty),
        quad([1, 0, 3, 2], tx + d, ty + d, tx + d + w, ty + d + h),
        quad(
            [4, 5, 6, 7],
            tx + d + w + d,
            ty + d,
            tx + d + w + d + w,
            ty + d + h,
        ),
    ]
}

/// One `renderTileEntityAt` call: what it binds and the boxes it draws.
struct Tesr {
    texture: String,
    /// The texture matrix's scale, with `translate(0.0625, 0.0625, 0.0625)` after it.
    texture_scale: Option<[f64; 2]>,
    cull: bool,
    /// Each box's modelview (without the camera's rotation) and quads.
    boxes: Vec<(Mat, [[Corner; 4]; 6])>,
}

/// The blocks of one scene and what their tile entities hold.
struct Scene {
    blocks: BTreeMap<(i32, i32, i32), (u16, u8)>,
    lid: f32,
    skull: (u8, u8),
}

impl Scene {
    fn block(&self, p: (i32, i32, i32)) -> Option<(u16, u8)> {
        self.blocks.get(&p).copied()
    }

    /// `TileEntityChest.isChestAt`: the same chest block at that offset.
    fn chest_at(&self, p: (i32, i32, i32), dx: i32, dz: i32) -> bool {
        let here = self.block(p).map(|(id, _)| id);
        here.is_some_and(|id| id == CHEST || id == TRAPPED_CHEST)
            && self.block((p.0 + dx, p.1, p.2 + dz)).map(|(id, _)| id) == here
    }

    /// `renderEntities:715-729`: a chest's crack is drawn by its `-X` half, else its `-Z` half.
    fn crack_anchor(&self, p: (i32, i32, i32)) -> (i32, i32, i32) {
        if self.chest_at(p, -1, 0) {
            (p.0 - 1, p.1, p.2)
        } else if self.chest_at(p, 0, -1) {
            (p.0, p.1, p.2 - 1)
        } else {
            p
        }
    }
}

/// The tile entity renderers, call for call. java: `TileEntityChestRenderer`,
/// `TileEntityEnderChestRenderer`, `TileEntitySignRenderer`, `TileEntitySkullRenderer`.
fn tesr(scene: &Scene, p: (i32, i32, i32), eye: DVec3, stage: Option<u8>) -> Option<Tesr> {
    let (id, meta) = scene.block(p)?;
    let (x, y, z) = (
        f64::from(p.0) - eye.x,
        f64::from(p.1) - eye.y,
        f64::from(p.2) - eye.z,
    );
    let crack = |texture: String, scale: [f64; 2]| match stage {
        Some(stage) => (
            format!("textures/blocks/destroy_stage_{stage}.png"),
            Some(scale),
        ),
        None => (texture, None),
    };
    let mut gl = Stack(IDENTITY);
    let mut boxes = Vec::new();
    match id {
        CHEST | TRAPPED_CHEST | ENDER_CHEST => {
            let ender = id == ENDER_CHEST;
            if !ender && (scene.chest_at(p, -1, 0) || scene.chest_at(p, 0, -1)) {
                return None;
            }
            let (x_pos, z_pos) = (scene.chest_at(p, 1, 0), scene.chest_at(p, 0, 1));
            let double = x_pos || z_pos;
            let name = match (id, double) {
                (ENDER_CHEST, _) => "ender",
                (TRAPPED_CHEST, false) => "trapped",
                (TRAPPED_CHEST, true) => "trapped_double",
                (_, false) => "normal",
                (_, true) => "normal_double",
            };
            let (texture, texture_scale) = crack(
                format!("textures/entity/chest/{name}.png"),
                if double { [8.0, 4.0] } else { [4.0, 4.0] },
            );
            gl.translate(x, y + 1.0, z + 1.0);
            gl.scale(1.0, -1.0, -1.0);
            gl.translate(0.5, 0.5, 0.5);
            if meta == 2 && x_pos {
                gl.translate(1.0, 0.0, 0.0);
            }
            if meta == 5 && z_pos {
                gl.translate(0.0, 0.0, -1.0);
            }
            gl.rotate([0.0, 0.0, 180.0, 0.0, 90.0, -90.0][usize::from(meta)], 1);
            gl.translate(-0.5, -0.5, -0.5);
            let f = 1.0 - f64::from(scene.lid);
            let f = 1.0 - f * f * f;
            let lid_degrees = -(f * 90.0);
            let sheet = if double { [128, 64] } else { [64, 64] };
            let width = if double { 30 } else { 14 };
            let part = |at: [f64; 3], degrees: f64| {
                let mut part = gl;
                part.translate(at[0] / 16.0, at[1] / 16.0, at[2] / 16.0);
                part.rotate(degrees, 0);
                part.0
            };
            // `ModelChest.renderAll`: lid, knob, below.
            boxes.push((
                part([1.0, 7.0, 15.0], lid_degrees),
                model_box(sheet, [0, 0], [0.0, -5.0, -14.0], [width, 5, 14], 0.0),
            ));
            let knob = if double { 16.0 } else { 8.0 };
            boxes.push((
                part([knob, 7.0, 15.0], lid_degrees),
                model_box(sheet, [0, 0], [-1.0, -2.0, -15.0], [2, 4, 1], 0.0),
            ));
            boxes.push((
                part([1.0, 6.0, 1.0], 0.0),
                model_box(sheet, [0, 19], [0.0, 0.0, 0.0], [width, 10, 14], 0.0),
            ));
            Some(Tesr {
                texture,
                texture_scale,
                cull: true,
                boxes,
            })
        }
        STANDING_SIGN | WALL_SIGN => {
            let f = f64::from(0.666_666_7_f32);
            gl.translate(x + 0.5, y + 0.75 * f, z + 0.5);
            if id == STANDING_SIGN {
                gl.rotate(-f64::from(i32::from(meta) * 360) / 16.0, 1);
            } else {
                gl.rotate(-[0.0, 0.0, 180.0, 0.0, 90.0, -90.0][usize::from(meta)], 1);
                gl.translate(0.0, -0.3125, -0.4375);
            }
            let (texture, texture_scale) = crack("textures/entity/sign.png".to_owned(), [4.0, 2.0]);
            gl.scale(f, -f, -f);
            boxes.push((
                gl.0,
                model_box([64, 32], [0, 0], [-12.0, -14.0, -1.0], [24, 12, 2], 0.0),
            ));
            if id == STANDING_SIGN {
                boxes.push((
                    gl.0,
                    model_box([64, 32], [0, 14], [-1.0, -2.0, -1.0], [2, 14, 2], 0.0),
                ));
            }
            Some(Tesr {
                texture,
                texture_scale,
                cull: true,
                boxes,
            })
        }
        SKULL => {
            let (kind, rotation) = scene.skull;
            let mut yaw = f64::from(i32::from(rotation) * 360) / 16.0;
            match meta & 7 {
                1 => gl.translate(x + 0.5, y, z + 0.5),
                2 => gl.translate(x + 0.5, y + 0.25, z + 0.74),
                3 => {
                    gl.translate(x + 0.5, y + 0.25, z + 0.26);
                    yaw = 180.0;
                }
                4 => {
                    gl.translate(x + 0.74, y + 0.25, z + 0.5);
                    yaw = 270.0;
                }
                _ => {
                    gl.translate(x + 0.26, y + 0.25, z + 0.5);
                    yaw = 90.0;
                }
            }
            gl.scale(-1.0, -1.0, 1.0);
            gl.rotate(yaw, 1);
            let base = match kind {
                1 => "textures/entity/skeleton/wither_skeleton.png",
                2 => "textures/entity/zombie/zombie.png",
                3 => "textures/entity/steve.png",
                4 => "textures/entity/creeper/creeper.png",
                _ => "textures/entity/skeleton/skeleton.png",
            };
            let (texture, texture_scale) = crack(base.to_owned(), [4.0, 2.0]);
            // `modelbase` starts as the skeleton head, and only the branch that binds a skin
            // replaces it: the crack of every skull is drawn on the 64x32 head without a hat.
            let humanoid = stage.is_none() && matches!(kind, 2 | 3);
            let sheet = if humanoid { [64, 64] } else { [64, 32] };
            boxes.push((
                gl.0,
                model_box(sheet, [0, 0], [-4.0, -8.0, -4.0], [8, 8, 8], 0.0),
            ));
            if humanoid {
                boxes.push((
                    gl.0,
                    model_box(sheet, [32, 0], [-4.0, -8.0, -4.0], [8, 8, 8], 0.25),
                ));
            }
            Some(Tesr {
                texture,
                texture_scale,
                cull: false,
                boxes,
            })
        }
        _ => None,
    }
}

/// A standalone texture: `GL_NEAREST`, `GL_REPEAT`, no mipmaps (`SimpleTexture` without a sidecar).
struct Texture {
    width: i64,
    height: i64,
    rgba: Vec<u8>,
}

impl Texture {
    /// The texel at `(u, v)`, as `(index, colour)`.
    fn texel(&self, u: f64, v: f64) -> (i64, [f64; 4]) {
        let x = ((u * self.width as f64).floor() as i64).rem_euclid(self.width);
        let y = ((v * self.height as f64).floor() as i64).rem_euclid(self.height);
        let index = y * self.width + x;
        let i = index as usize * 4;
        let color = std::array::from_fn(|c| f64::from(self.rgba[i + c]) / 255.0);
        (index, color)
    }
}

/// One crack in a pixel: which texel of which face, and its lit colour.
#[derive(Clone, Copy, PartialEq)]
struct Layer {
    face: usize,
    texel: i64,
    color: [f64; 3],
}

/// `RenderHelper.enableStandardItemLighting` on a face with this world-space normal.
fn standard_item_lighting(normal: [f64; 3]) -> f64 {
    let dot = |light: [f64; 3]| {
        let length = light.iter().map(|v| v * v).sum::<f64>().sqrt();
        (0..3).map(|i| normal[i] * light[i] / length).sum::<f64>()
    };
    let diffuse = dot([0.2, 1.0, -0.7]).max(0.0) + dot([-0.2, 1.0, 0.7]).max(0.0);
    (0.4 + 0.6 * diffuse).min(1.0)
}

/// One software-rendered target, sampled `shift` pixels off the pixel centres.
struct Target {
    shift: [f64; 2],
    color: Vec<[u8; 3]>,
    depth: Vec<f64>,
    /// Which box face wrote the pixel last.
    owner: Vec<usize>,
    /// Two opaque faces of one plane: either may show on a real GPU.
    tie: Vec<bool>,
    /// A crack's depth test was within a hair of going the other way (where the polygon offset
    /// just lets a steep face's crack through, or just does not).
    close: Vec<bool>,
    /// The cracks multiplied into the pixel, in draw order.
    layers: Vec<Vec<Layer>>,
    /// Each face's plane, `(normal, distance)`.
    planes: Vec<[f64; 4]>,
}

/// One face about to be drawn.
struct Face<'a> {
    /// Its box and side, `box * 6 + side`.
    id: usize,
    clip: [[f64; 4]; 4],
    corners: &'a [Corner; 4],
    plane: [f64; 4],
    /// The standard item lighting on it.
    shade: f64,
}

/// What one tile entity renderer's draw runs under.
struct DrawState<'a> {
    texture: &'a Texture,
    texture_scale: Option<[f64; 2]>,
    cull: bool,
    /// `preRenderDamagedBlocks`: the multiply blend and the polygon offset.
    damage: bool,
    /// The lightmap texel (grey).
    light: f64,
}

impl Target {
    fn new(shift: [f64; 2]) -> Target {
        Target {
            shift,
            color: vec![CLEAR; SIZE * SIZE],
            depth: vec![1.0; SIZE * SIZE],
            owner: vec![usize::MAX; SIZE * SIZE],
            tie: vec![false; SIZE * SIZE],
            close: vec![false; SIZE * SIZE],
            layers: vec![Vec::new(); SIZE * SIZE],
            planes: vec![[0.0; 4]; 18],
        }
    }

    fn draw(&mut self, face: &Face<'_>, state: &DrawState<'_>) {
        let (clip, corners) = (face.clip, face.corners);
        self.planes[face.id] = face.plane;
        let size = SIZE as f64;
        assert!(
            clip.iter().all(|c| c[3] > 0.0),
            "a face crosses the eye plane"
        );
        let window = clip.map(|c| {
            [
                (c[0] / c[3] * 0.5 + 0.5) * size,
                (c[1] / c[3] * 0.5 + 0.5) * size,
                c[2] / c[3] * 0.5 + 0.5,
            ]
        });
        let cross = |a: [f64; 3], b: [f64; 3], p: [f64; 2]| {
            (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
        };
        // `frontFace(GL_CCW)` and `cullFace(GL_BACK)`, the GL defaults.
        let area = cross(window[0], window[1], [window[2][0], window[2][1]]);
        if area == 0.0 || (state.cull && area < 0.0) {
            return;
        }
        let (d1, d2) = (
            [window[1][0] - window[0][0], window[1][1] - window[0][1]],
            [window[2][0] - window[0][0], window[2][1] - window[0][1]],
        );
        let det = d1[0] * d2[1] - d2[0] * d1[1];
        // Every attribute over w (and the window depth) is affine on the screen.
        let plane = |f: [f64; 3]| {
            let (a, b) = (f[1] - f[0], f[2] - f[0]);
            (
                f[0],
                (a * d2[1] - b * d1[1]) / det,
                (b * d1[0] - a * d2[0]) / det,
            )
        };
        let at = |(f0, dx, dy): (f64, f64, f64), p: [f64; 2]| {
            f0 + dx * (p[0] - window[0][0]) + dy * (p[1] - window[0][1])
        };
        let depth = plane([window[0][2], window[1][2], window[2][2]]);
        let inverse_w = plane(std::array::from_fn(|i| 1.0 / clip[i][3]));
        let u_w = plane(std::array::from_fn(|i| corners[i].uv[0] / clip[i][3]));
        let v_w = plane(std::array::from_fn(|i| corners[i].uv[1] / clip[i][3]));
        // `glPolygonOffset(factor, units)`: factor times the steepest window-depth slope, plus
        // units times the depth buffer's resolution (24 bits).
        let offset = if state.damage {
            -3.0 * depth.1.abs().max(depth.2.abs()) - 3.0 / f64::from(1 << 24)
        } else {
            0.0
        };
        let bound = |axis: usize| {
            let values = window.map(|w| w[axis]);
            let low = values.iter().copied().fold(f64::INFINITY, f64::min).floor() - 1.0;
            let high = values
                .iter()
                .copied()
                .fold(f64::NEG_INFINITY, f64::max)
                .ceil()
                + 1.0;
            (
                low.clamp(0.0, size) as usize,
                high.clamp(0.0, size) as usize,
            )
        };
        let ((x0, x1), (y0, y1)) = (bound(0), bound(1));
        for wy in y0..y1 {
            for wx in x0..x1 {
                let p = [
                    wx as f64 + 0.5 + self.shift[0],
                    wy as f64 + 0.5 + self.shift[1],
                ];
                let inside =
                    (0..4).all(|i| cross(window[i], window[(i + 1) % 4], p) * area.signum() >= 0.0);
                if !inside {
                    continue;
                }
                let pixel = (SIZE - 1 - wy) * SIZE + wx;
                let w = 1.0 / at(inverse_w, p);
                let (mut u, mut v) = (at(u_w, p) * w, at(v_w, p) * w);
                if let Some([su, sv]) = state.texture_scale {
                    (u, v) = (su * (u + 0.0625), sv * (v + 0.0625));
                }
                let (index, texel) = state.texture.texel(u, v);
                // `alphaFunc(GL_GREATER, 0.1)`.
                if texel[3] <= 0.1 {
                    continue;
                }
                let z = at(depth, p) + offset;
                let owner = self.owner[pixel];
                let coplanar = owner != usize::MAX
                    && (0..4).all(|i| (self.planes[owner][i] - face.plane[i]).abs() < 1.0e-9);
                if coplanar {
                    // Which of two opaque faces of one plane shows is the rasteriser's business.
                    self.tie[pixel] |= owner != face.id && !state.damage;
                } else if owner != usize::MAX {
                    let margin = 6.0e-7 + 0.15 * offset.abs();
                    if (z - self.depth[pixel]).abs() < margin {
                        let unsure = if state.damage {
                            &mut self.close
                        } else {
                            &mut self.tie
                        };
                        unsure[pixel] = true;
                    }
                    // `depthFunc(GL_LEQUAL)`.
                    if z > self.depth[pixel] {
                        continue;
                    }
                }
                self.depth[pixel] = z;
                self.owner[pixel] = face.id;
                if state.damage {
                    self.layers[pixel].push(Layer {
                        face: face.id,
                        texel: index,
                        color: std::array::from_fn(|c| texel[c] * face.shade * state.light),
                    });
                }
                #[allow(clippy::needless_range_loop)]
                for c in 0..3 {
                    let source = texel[c] * face.shade * state.light;
                    let value = if state.damage {
                        // `blendFunc(GL_DST_COLOR, GL_SRC_COLOR)`.
                        let destination = f64::from(self.color[pixel][c]) / 255.0;
                        source * destination + destination * source
                    } else {
                        source
                    };
                    self.color[pixel][c] = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
        }
    }
}

/// The software frame: five targets a twelfth of a pixel apart, which agree wherever the answer
/// does not hang on the rasteriser's last bits.
struct Reference {
    targets: [Target; 5],
    view_projection: Mat,
    eye: DVec3,
}

impl Reference {
    fn new(camera: &Camera) -> Reference {
        // java: `orientCamera`'s rotations under `setupCameraTransform`'s `gluPerspective`.
        let mut view = Stack(IDENTITY);
        view.rotate(f64::from(camera.pitch), 0);
        view.rotate(f64::from(camera.yaw) + 180.0, 1);
        let f = 1.0 / (f64::from(camera.effective_fov()).to_radians() / 2.0).tan();
        let (near, far) = (f64::from(camera.near), f64::from(camera.far));
        let mut projection = [[0.0; 4]; 4];
        projection[0][0] = f / f64::from(camera.aspect);
        projection[1][1] = f;
        projection[2][2] = (far + near) / (near - far);
        projection[2][3] = -1.0;
        projection[3][2] = 2.0 * far * near / (near - far);
        const E: f64 = 1.0 / 12.0;
        Reference {
            targets: [[0.0, 0.0], [E, 0.0], [-E, 0.0], [0.0, E], [0.0, -E]].map(Target::new),
            view_projection: mul(&projection, &view.0),
            eye: camera.pos,
        }
    }

    /// `renderTileEntity`, with or without a destroy stage.
    fn render(
        &mut self,
        textures: &mut Textures,
        scene: &Scene,
        p: (i32, i32, i32),
        stage: Option<u8>,
        light: f64,
    ) {
        let Some(call) = tesr(scene, p, self.eye, stage) else {
            return;
        };
        let texture = textures.load(&call.texture);
        for (index, (modelview, quads)) in call.boxes.iter().enumerate() {
            let matrix = mul(&self.view_projection, modelview);
            for (face, corners) in quads.iter().enumerate() {
                let clip = corners.map(|c| apply(&matrix, [c.pos[0], c.pos[1], c.pos[2], 1.0]));
                // `TexturedQuad.draw`: `(v2 - v1) x (v0 - v1)`, turned by the modelview and
                // rescaled to unit length (`GL_RESCALE_NORMAL`).
                let [a, b, c] = [corners[0].pos, corners[1].pos, corners[2].pos]
                    .map(|v| apply(modelview, [v[0], v[1], v[2], 1.0]));
                let (s, t): ([f64; 3], [f64; 3]) = (
                    std::array::from_fn(|i| c[i] - b[i]),
                    std::array::from_fn(|i| a[i] - b[i]),
                );
                let n = [
                    s[1] * t[2] - s[2] * t[1],
                    s[2] * t[0] - s[0] * t[2],
                    s[0] * t[1] - s[1] * t[0],
                ];
                let length = n.iter().map(|v| v * v).sum::<f64>().sqrt();
                let n = n.map(|v| v / length);
                let distance = (0..3).map(|i| n[i] * a[i]).sum();
                for target in &mut self.targets {
                    target.draw(
                        &Face {
                            id: index * 6 + face,
                            clip,
                            corners,
                            plane: [n[0], n[1], n[2], distance],
                            shade: standard_item_lighting(n),
                        },
                        &DrawState {
                            texture: &texture,
                            texture_scale: call.texture_scale,
                            cull: call.cull && stage.is_some(),
                            damage: stage.is_some(),
                            light,
                        },
                    );
                }
            }
        }
    }

    /// One entry of the damaged-block loop: the crack of block `p` at `stage`.
    fn crack(
        &mut self,
        textures: &mut Textures,
        scene: &Scene,
        p: (i32, i32, i32),
        stage: u8,
        light: f64,
    ) {
        self.render(textures, scene, scene.crack_anchor(p), Some(stage), light);
    }

    /// The pixel's colour, or `None` where the reference is not sure.
    fn pixel(&self, index: usize) -> Option<[u8; 3]> {
        let want = self.targets[0].color[index];
        self.targets
            .iter()
            .all(|t| !t.tie[index] && (0..3).all(|c| t.color[index][c].abs_diff(want[c]) <= 1))
            .then_some(want)
    }

    /// The pixel's cracks, or `None` where the reference is not sure. (An opaque tie does not
    /// matter here: the client's own uncracked frame says which face shows.)
    fn cracks(&self, index: usize) -> Option<&[Layer]> {
        let want = &self.targets[0].layers[index];
        self.targets
            .iter()
            .all(|t| !t.close[index] && t.layers[index] == *want)
            .then_some(want.as_slice())
    }
}

/// `blendFunc(GL_DST_COLOR, GL_SRC_COLOR)` into an eight-bit target, once per crack.
fn multiplied(mut pixel: [u8; 3], cracks: &[Layer]) -> [u8; 3] {
    for source in cracks.iter().map(|crack| crack.color) {
        for c in 0..3 {
            let destination = f64::from(pixel[c]) / 255.0;
            let value = source[c] * destination + destination * source[c];
            pixel[c] = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    pixel
}

/// The jar's textures, decoded once.
struct Textures {
    resources: mc_assets::ResourceManager,
    loaded: HashMap<String, std::rc::Rc<Texture>>,
}

impl Textures {
    fn new(client: &Client) -> Textures {
        let jar = client.config.version_jar.as_ref().expect("the rig has one");
        let pack = mc_assets::ZipResourcePack::open(jar).expect("the vanilla jar opens");
        let mut resources = mc_assets::ResourceManager::new();
        resources.push_pack(Box::new(pack));
        Textures {
            resources,
            loaded: HashMap::new(),
        }
    }

    fn load(&mut self, path: &str) -> std::rc::Rc<Texture> {
        if let Some(texture) = self.loaded.get(path) {
            return std::rc::Rc::clone(texture);
        }
        let location = mc_assets::ResourceLocation::parse(path).expect("a texture path");
        let bytes = self.resources.load(&location).expect("the jar has it");
        let image = image::load_from_memory(&bytes).expect("a PNG").into_rgba8();
        let texture = std::rc::Rc::new(Texture {
            width: i64::from(image.width()),
            height: i64::from(image.height()),
            rgba: image.into_raw(),
        });
        self.loaded
            .insert(path.to_owned(), std::rc::Rc::clone(&texture));
        texture
    }
}

/// A wrong pixel: `(x, y, got, want, not mined)`.
type Sample = (usize, usize, [u8; 3], [u8; 3], [u8; 3]);

/// A frame against the reference.
#[derive(Debug, Default)]
struct Comparison {
    /// Pixels the reference is sure about and something drew on.
    compared: usize,
    /// Of those, pixels with a crack.
    cracked: usize,
    wrong: usize,
    worst: u8,
    /// The first few wrong pixels: `(x, y, got, want, not mined)`.
    samples: Vec<Sample>,
}

impl Comparison {
    fn check(&mut self, index: usize, got: [u8; 3], want: [u8; 3], base: [u8; 3]) {
        self.compared += 1;
        let difference = (0..3).map(|c| got[c].abs_diff(want[c])).max().unwrap_or(0);
        self.worst = self.worst.max(difference);
        if difference > TOLERANCE {
            self.wrong += 1;
            if self.samples.len() < 3 {
                self.samples
                    .push((index % SIZE, index / SIZE, got, want, base));
            }
        }
    }
}

fn pixel_of(frame: &[u8], index: usize) -> [u8; 3] {
    [frame[index * 4], frame[index * 4 + 1], frame[index * 4 + 2]]
}

/// A frame with nothing being mined, against the reference's own colours.
fn compare(frame: &[u8], reference: &Reference) -> Comparison {
    let mut out = Comparison::default();
    for index in 0..SIZE * SIZE {
        let got = pixel_of(frame, index);
        match reference.pixel(index) {
            Some(want) if want != CLEAR || got != CLEAR => out.check(index, got, want, want),
            _ => {}
        }
    }
    out
}

/// A frame with cracks: the client's own frame without them (`base`), times the reference's.
fn compare_cracked(frame: &[u8], base: &[u8], reference: &Reference) -> Comparison {
    let mut out = Comparison::default();
    for index in 0..SIZE * SIZE {
        let Some(cracks) = reference.cracks(index) else {
            continue;
        };
        let (got, base) = (pixel_of(frame, index), pixel_of(base, index));
        if cracks.is_empty() && got == base && base == CLEAR {
            continue;
        }
        out.cracked += usize::from(!cracks.is_empty());
        out.check(index, got, multiplied(base, cracks), base);
    }
    out
}

// ---- the live client -----------------------------------------------------------------------

/// A client in a world of the test's making, drawing only what the tile entities and the block
/// overlay draw.
struct Rig {
    client: Client,
    gpu: Gpu,
    phases: PhaseList,
    to_game: tokio::sync::mpsc::Sender<ToGame>,
    _to_net: tokio::sync::mpsc::UnboundedReceiver<crate::net::ToNet>,
    _dir: tempfile::TempDir,
}

impl Rig {
    fn new() -> Option<Rig> {
        Rig::start(|_| {})
    }

    /// A client that starts in a game folder `prepare` has put files in.
    fn start(prepare: impl FnOnce(&std::path::Path)) -> Option<Rig> {
        let dir = tempfile::tempdir().expect("tempdir");
        prepare(dir.path());
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            resource_pack_dir: dir.path().join("resourcepacks"),
            login: crate::app::config::LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout");
            return None;
        }
        let gpu = match Gpu::headless(
            SIZE as u32,
            SIZE as u32,
            mc_render::GpuOptions {
                vsync: false,
                sample_count: 1,
                low_power: false,
            },
        ) {
            Ok(gpu) => gpu,
            Err(mc_render::RenderError::NoAdapter) => {
                eprintln!("skip: no wgpu adapter available on this machine");
                return None;
            }
            Err(error) => panic!("headless GPU: {error}"),
        };
        let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        // The reference has the ordinary chests; from 24 to 26 December the client has others.
        client.tile_models.christmas = false;
        let (handle, to_game, to_net) = NetHandle::new_pair();
        client.session = Some(Session::new(
            handle,
            crate::session::JoinSettings::default(),
        ));
        let mut phases = PhaseList::new();
        client.install(&gpu, &mut phases, SIZE as u32, SIZE as u32);
        Rig::only_tiles(&mut phases);
        // Exactly these bytes: a half is between two of them, and GPUs round it either way.
        let [r, g, b] = CLEAR.map(|channel| f64::from(channel) / 255.0);
        phases.clear_color = wgpu::Color { r, g, b, a: 1.0 };
        Some(Rig {
            client,
            gpu,
            phases,
            to_game,
            _to_net: to_net,
            _dir: dir,
        })
    }

    /// Leave in the list only what draws the tile entities and the block overlay.
    fn only_tiles(phases: &mut PhaseList) {
        let others: Vec<&'static str> = phases
            .names()
            .filter(|name| {
                ![
                    "tile entities",
                    "tile entity cracks",
                    "nameplate",
                    "terrain/block-overlay",
                ]
                .contains(name)
            })
            .collect();
        for name in others {
            phases.remove_named(name);
        }
    }

    /// Replace the world by this scene's blocks.
    fn set(&mut self, scene: &Scene) {
        let mut world = mc_render::terrain::fixture::blank_world(1);
        for (&(x, y, z), &(id, meta)) in &scene.blocks {
            let pos = BlockPos::new(x, y, z);
            world.set_block(pos, BlockState::new(BlockId(id), meta));
            let entity = world.tile_entity_or_create(pos).expect("a tile entity");
            match &mut entity.data {
                mc_world::TileData::Chest(chest) => {
                    chest.lid_angle = scene.lid;
                    chest.prev_lid_angle = scene.lid;
                }
                mc_world::TileData::Skull(skull) => {
                    (skull.skull_type, skull.rotation) = scene.skull;
                }
                _ => {}
            }
        }
        let session = self.client.session.as_mut().expect("session");
        session.state_mut().world = world;
        self.client.tile_index.clear();
        self.client.damaged_blocks.clear();
    }

    fn world(&mut self) -> &mut mc_world::World {
        &mut self
            .client
            .session
            .as_mut()
            .expect("session")
            .state_mut()
            .world
    }

    /// The server's `S25`: this breaker's progress on that block.
    fn breaking(&mut self, breaker_id: i32, p: (i32, i32, i32), progress: u8) {
        self.to_game
            .try_send(ToGame::Packet(S2CPlay::BlockBreakAnimation(
                s2c::BlockBreakAnimation {
                    breaker_id,
                    position: BlockPos::new(p.0, p.1, p.2),
                    progress,
                },
            )))
            .expect("packet channel");
        self.client.poll();
    }

    /// The client's own per-frame steps for tile entities and cracks, then one frame.
    fn frame(&mut self, camera: &Camera) -> Vec<u8> {
        let session = self.client.session.as_ref().expect("session");
        self.client
            .tile_index
            .refresh(session.world(), Some(BlockPos::new(0, 64, 0)));
        let render = self.client.render.as_ref().expect("installed");
        render.nameplates.with(|phase| phase.begin());
        self.client.drive_block_overlay(camera, 1.0);
        self.client.upload_tile_entities(&self.gpu, camera, 1.0);
        let frame = self.gpu.acquire().expect("an offscreen frame");
        self.phases.render(&self.gpu, frame.view(), camera, 1.0);
        frame.present(&self.gpu.queue);
        self.gpu.read_pixels().expect("the frame's pixels")
    }

    fn reference(&self, textures: &mut Textures, camera: &Camera, scene: &Scene) -> Reference {
        let mut reference = Reference::new(camera);
        for &p in scene.blocks.keys() {
            reference.render(textures, scene, p, None, 1.0);
        }
        reference
    }
}

fn camera(eye: [f64; 3], yaw: f32, pitch: f32, fov: f32) -> Camera {
    let mut camera = Camera {
        pos: DVec3::new(eye[0], eye[1], eye[2]),
        yaw,
        pitch,
        fov,
        ..Camera::default()
    };
    camera.set_viewport(SIZE as u32, SIZE as u32);
    camera.set_view_distance_chunks(8);
    camera.update();
    camera
}

/// The scene's camera pointed at `target`, at `fov` degrees.
fn looking_at(eye: [f64; 3], target: [f64; 3], fov: f32) -> Camera {
    let d: [f64; 3] = std::array::from_fn(|i| target[i] - eye[i]);
    let yaw = (-d[0]).atan2(d[2]).to_degrees();
    let pitch = -(d[1].atan2((d[0] * d[0] + d[2] * d[2]).sqrt())).to_degrees();
    camera(eye, yaw as f32, pitch as f32, fov)
}

fn save(name: &str, rgb: impl Fn(usize) -> [u8; 3]) {
    let Some(dir) = std::env::var_os("MC_TILE_CRACK_PNG_DIR") else {
        return;
    };
    let mut image = image::RgbImage::new(SIZE as u32, SIZE as u32);
    for (index, pixel) in image.pixels_mut().enumerate() {
        pixel.0 = rgb(index);
    }
    let _ = std::fs::create_dir_all(&dir);
    image
        .save(std::path::Path::new(&dir).join(format!("{name}.png")))
        .expect("the PNG");
}

fn save_frame(name: &str, frame: &[u8]) {
    save(name, |i| pixel_of(frame, i));
}

struct Case {
    name: &'static str,
    scene: Scene,
    camera: Camera,
}

fn scene(blocks: &[((i32, i32, i32), u16, u8)]) -> Scene {
    Scene {
        blocks: blocks
            .iter()
            .map(|&(p, id, meta)| (p, (id, meta)))
            .collect(),
        lid: 0.0,
        skull: (0, 0),
    }
}

/// Every block the four renderers draw, in every orientation they tell apart.
fn cases() -> Vec<Case> {
    const FOV: f32 = 36.0;
    let o = (0, 64, 0);
    let (east, south) = ((1, 64, 0), (0, 64, 1));
    let mut out = Vec::new();
    let mut add = |name, scene, eye: [f64; 3], yaw, pitch| {
        out.push(Case {
            name,
            scene,
            camera: camera(eye, yaw, pitch, FOV),
        });
    };
    let chest = |meta| scene(&[(o, CHEST, meta)]);
    add("chest_south", chest(3), [1.75, 66.25, 2.5], 148.0, 37.5);
    add("chest_north", chest(2), [-0.75, 65.5, -1.75], -29.0, 24.0);
    add("chest_west", chest(4), [-1.75, 65.75, -0.5], -66.0, 29.0);
    add("chest_east", chest(5), [2.5, 65.25, 1.5], 116.0, 20.0);
    let trapped = scene(&[(o, TRAPPED_CHEST, 3)]);
    add("trapped_south", trapped, [1.75, 66.25, 2.5], 148.0, 37.5);
    let pair = |other, id, meta| scene(&[(o, id, meta), (other, id, meta)]);
    let along_x = pair(east, CHEST, 3);
    add("double_x_south", along_x, [2.5, 66.5, 3.0], 149.0, 35.0);
    let along_x = pair(east, CHEST, 2);
    add("double_x_north", along_x, [0.25, 66.0, -2.25], -15.0, 29.0);
    let along_z = pair(south, CHEST, 4);
    add("double_z_west", along_z, [-2.0, 66.0, 0.25], -72.0, 30.0);
    let along_z = pair(south, CHEST, 5);
    add("double_z_east", along_z, [3.0, 66.25, 2.0], 112.0, 33.0);
    let trapped = pair(east, TRAPPED_CHEST, 3);
    add("trapped_double", trapped, [2.5, 66.5, 3.0], 149.0, 35.0);
    let ender = scene(&[(o, ENDER_CHEST, 4)]);
    add("ender_west", ender, [-1.75, 65.75, -0.5], -66.0, 29.0);
    let lid = |lid| Scene { lid, ..chest(3) };
    add("lid_half_open", lid(0.5), [1.75, 66.75, 2.5], 148.0, 40.0);
    add("lid_open", lid(1.0), [1.25, 66.75, 2.25], 157.0, 46.0);
    let sign = |id, meta| scene(&[(o, id, meta)]);
    let standing = |meta| sign(STANDING_SIGN, meta);
    add(
        "sign_standing_0",
        standing(0),
        [1.0, 65.25, 2.0],
        162.0,
        22.0,
    );
    add(
        "sign_standing_5",
        standing(5),
        [-0.75, 65.25, 2.0],
        -140.0,
        22.0,
    );
    let wall = |meta| sign(WALL_SIGN, meta);
    add("sign_wall_2", wall(2), [0.25, 65.0, -1.0], -10.0, 16.0);
    add("sign_wall_3", wall(3), [0.75, 65.0, 2.0], 173.0, 16.0);
    add("sign_wall_4", wall(4), [-1.0, 65.0, 0.75], -99.0, 16.0);
    add("sign_wall_5", wall(5), [2.0, 65.0, 0.25], 80.0, 16.0);
    let skull = |meta, kind, rotation| Scene {
        skull: (kind, rotation),
        ..scene(&[(o, SKULL, meta)])
    };
    for (kind, name) in [
        "skull_floor_0",
        "skull_floor_1",
        "skull_floor_2",
        "skull_floor_3",
        "skull_floor_4",
    ]
    .into_iter()
    .enumerate()
    {
        let floor = skull(1, kind as u8, 3);
        add(name, floor, [1.5, 65.25, 1.75], 141.0, 33.0);
    }
    for (meta, name) in [
        (2, "skull_wall_2"),
        (3, "skull_wall_3"),
        (4, "skull_wall_4"),
        (5, "skull_wall_5"),
    ] {
        let on_wall = skull(meta, if meta == 3 { 3 } else { 0 }, 0);
        let (z, yaw) = if meta == 2 {
            (-1.0, 27.0)
        } else {
            (1.75, 149.0)
        };
        add(name, on_wall, [1.25, 65.5, z], yaw, 34.0);
    }
    add("chest_far", chest(3), [6.5, 67.0, 14.5], 157.0, 9.5);
    add("chest_grazing", chest(3), [1.6, 65.0, 2.25], 152.0, 4.0);
    add("chest_edge_on", chest(3), [0.97, 64.97, 2.25], 166.0, 4.0);
    out
}

// ---- tests -----------------------------------------------------------------------------------

/// Chests (single, double, trapped, with the lid shut, half open and open), ender chests,
/// standing and wall signs and every skull, at the first, a middle and the last stage.
#[test]
fn every_tile_entity_crack_is_vanillas_to_the_pixel() {
    let Some(mut rig) = Rig::new() else { return };
    let mut textures = Textures::new(&rig.client);
    let mut failures = Vec::new();
    let mut cracked = 0;
    for case in cases() {
        rig.set(&case.scene);
        let base = rig.frame(&case.camera);
        let uncracked = rig.reference(&mut textures, &case.camera, &case.scene);
        save_frame(&format!("{}-base", case.name), &base);
        save(&format!("ref-{}-base", case.name), |i| {
            uncracked.targets[0].color[i]
        });
        let plain = compare(&base, &uncracked);
        eprintln!("{:16} not mined: {plain:?}", case.name);
        assert!(
            plain.compared > 400,
            "{}: the tile entity fills enough of the frame to judge, got {plain:?}",
            case.name
        );
        if plain.wrong > 0 {
            failures.push(format!("{} not mined: {plain:?}", case.name));
        }
        for stage in [0, 4, 9] {
            let target = *case.scene.blocks.keys().next().expect("a block");
            rig.breaking(7, target, stage);
            let frame = rig.frame(&case.camera);
            let mut reference = rig.reference(&mut textures, &case.camera, &case.scene);
            reference.crack(&mut textures, &case.scene, target, stage, 1.0);
            save_frame(&format!("{}-{stage}", case.name), &frame);
            save(&format!("ref-{}-{stage}", case.name), |i| {
                reference.targets[0].color[i]
            });
            let result = compare_cracked(&frame, &base, &reference);
            cracked += result.cracked;
            eprintln!("{:16} stage {stage}: {result:?}", case.name);
            if result.wrong > 0 {
                failures.push(format!("{} stage {stage}: {result:?}", case.name));
            }
        }
    }
    assert!(cracked > 20_000, "the cracks cover pixels: {cracked}");
    assert!(
        failures.is_empty(),
        "{} frames differ from vanilla's:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// No z-fighting: from a step away to the edge of the tile entity range, face on, oblique and
/// grazing, every crack pixel is on its face and the strip the lid and the base share has both.
/// The field of view closes in with the distance, so the frame stays full of faces.
#[test]
fn a_crack_lies_on_its_faces_at_every_distance_and_angle() {
    let Some(mut rig) = Rig::new() else { return };
    let mut textures = Textures::new(&rig.client);
    let (o, east) = ((0, 64, 0), (1, 64, 0));
    let mut failures = Vec::new();
    let mut total = Comparison::default();
    let mut frames = 0;
    for (name, scene, centre) in [
        ("chest", scene(&[(o, CHEST, 3)]), [0.5, 64.44, 0.5]),
        (
            "double",
            scene(&[(o, CHEST, 2), (east, CHEST, 2)]),
            [1.0, 64.44, 0.5],
        ),
        ("ender", scene(&[(o, ENDER_CHEST, 4)]), [0.5, 64.44, 0.5]),
        (
            "skull",
            Scene {
                skull: (3, 5),
                ..scene(&[(o, SKULL, 1)])
            },
            [0.5, 64.25, 0.5],
        ),
    ] {
        rig.set(&scene);
        for distance in [1.6_f64, 3.0, 7.0, 17.0, 40.0, 61.0] {
            for turn in 0..9 {
                // 0, 40, 80... degrees round it; level, a little above, well above.
                let around = f64::from(turn) * 40.0_f64.to_radians();
                let above = [0.0_f64, 12.0, 50.0][turn as usize % 3].to_radians();
                let eye = [
                    centre[0] + distance * around.sin() * above.cos(),
                    centre[1] + distance * above.sin(),
                    centre[2] + distance * around.cos() * above.cos(),
                ];
                let fov = (2.4 / distance).atan().to_degrees() as f32;
                let camera = looking_at(eye, centre, fov);
                rig.client.damaged_blocks.clear();
                let base = rig.frame(&camera);
                rig.breaking(7, o, 9);
                let frame = rig.frame(&camera);
                let mut reference = rig.reference(&mut textures, &camera, &scene);
                reference.crack(&mut textures, &scene, o, 9, 1.0);
                let result = compare_cracked(&frame, &base, &reference);
                frames += 1;
                total.compared += result.compared;
                total.cracked += result.cracked;
                total.wrong += result.wrong;
                total.worst = total.worst.max(result.worst);
                if result.cracked < 1_000 || result.wrong > 0 {
                    save_frame(&format!("sweep-{name}-{distance}-{turn}"), &frame);
                    failures.push(format!("{name} from {distance}, turn {turn}: {result:?}"));
                }
            }
        }
    }
    eprintln!("{frames} frames: {total:?}");
    assert!(
        failures.is_empty(),
        "{} of {frames} frames:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// java: `RenderGlobal.renderEntities:715-729`: mining either half of a double chest cracks the one
/// model its `-X`/`-Z` half draws, along both axes; and a chest beside a trapped chest stays single.
#[test]
fn either_half_of_a_double_chest_cracks_the_whole_of_it() {
    let Some(mut rig) = Rig::new() else { return };
    let mut textures = Textures::new(&rig.client);
    let (o, east, south) = ((0, 64, 0), (1, 64, 0), (0, 64, 1));
    for (name, other, meta, eye) in [
        ("x, south", east, 3, [2.5, 66.5, 3.0]),
        ("x, north", east, 2, [0.25, 66.0, -2.25]),
        ("z, west", south, 4, [-2.0, 66.0, 0.25]),
        ("z, east", south, 5, [3.0, 66.25, 2.0]),
    ] {
        for id in [CHEST, TRAPPED_CHEST] {
            let scene = scene(&[(o, id, meta), (other, id, meta)]);
            let camera = looking_at(eye, [0.75, 64.4, 0.75], 40.0);
            rig.set(&scene);
            let base = rig.frame(&camera);
            let mut frames = Vec::new();
            for mined in [o, other] {
                rig.client.damaged_blocks.clear();
                rig.breaking(7, mined, 6);
                let frame = rig.frame(&camera);
                let mut reference = rig.reference(&mut textures, &camera, &scene);
                reference.crack(&mut textures, &scene, mined, 6, 1.0);
                let result = compare_cracked(&frame, &base, &reference);
                assert!(
                    result.wrong == 0 && result.cracked > 3_000,
                    "{name}, {id}, mining {mined:?}: {result:?}"
                );
                frames.push(frame);
            }
            assert!(frames[0] == frames[1], "{name}: the same crack either way");
        }
    }

    let scene = scene(&[(o, CHEST, 3), (east, TRAPPED_CHEST, 3)]);
    let camera = looking_at([2.5, 66.5, 3.0], [1.0, 64.4, 0.5], 40.0);
    rig.set(&scene);
    let base = rig.frame(&camera);
    rig.breaking(7, east, 9);
    let frame = rig.frame(&camera);
    let mut reference = rig.reference(&mut textures, &camera, &scene);
    reference.crack(&mut textures, &scene, east, 9, 1.0);
    let result = compare_cracked(&frame, &base, &reference);
    assert!(result.wrong == 0 && result.cracked > 3_000, "{result:?}");
}

/// Two players on one chest: two cracks, one over the other, in the order of vanilla's map, also
/// at one and the same stage; on the two halves of a double chest too. Then one stops (`S25`
/// progress 10), then the other, and the chest is whole again.
#[test]
fn two_breakers_on_one_chest_draw_two_cracks() {
    let Some(mut rig) = Rig::new() else { return };
    let mut textures = Textures::new(&rig.client);
    let (o, east) = ((0, 64, 0), (1, 64, 0));
    let scene = scene(&[(o, CHEST, 3), (east, CHEST, 3)]);
    let camera = looking_at([2.5, 66.5, 3.0], [1.0, 64.4, 0.5], 40.0);
    rig.set(&scene);
    let base = rig.frame(&camera);
    // Breaker 33 is in bucket 1 of vanilla's table and breaker 5 in bucket 5.
    for (first, second) in [
        ((33, o, 9), (5, east, 4)),
        ((33, o, 4), (5, o, 9)),
        ((33, east, 7), (5, o, 7)),
    ] {
        // Reported in the other order: the map's order decides, not the packets'.
        for (breaker, mined, stage) in [second, first] {
            rig.breaking(breaker, mined, stage);
        }
        let frame = rig.frame(&camera);
        let mut reference = rig.reference(&mut textures, &camera, &scene);
        for (_, mined, stage) in [first, second] {
            reference.crack(&mut textures, &scene, mined, stage, 1.0);
        }
        let result = compare_cracked(&frame, &base, &reference);
        assert!(
            result.wrong == 0 && result.cracked > 3_000,
            "{first:?} and {second:?}: {result:?}"
        );
        // The first one stops.
        rig.breaking(33, first.1, 10);
        let frame = rig.frame(&camera);
        let mut reference = rig.reference(&mut textures, &camera, &scene);
        reference.crack(&mut textures, &scene, second.1, second.2, 1.0);
        let result = compare_cracked(&frame, &base, &reference);
        assert!(result.wrong == 0, "only {second:?}: {result:?}");
        // And the other: nothing is left of the crack.
        rig.breaking(5, second.1, 255);
        assert!(rig.frame(&camera) == base, "no crack stays behind");
    }
}

/// java: `TileEntitySignRenderer` writes the text in the first pass only, and the crack pass comes
/// after every tile entity: the crack multiplies into the letters too, black and coloured.
#[test]
fn a_mined_signs_crack_lies_over_its_text() {
    let Some(mut rig) = Rig::new() else { return };
    let mut textures = Textures::new(&rig.client);
    let o = (0, 64, 0);
    for (id, meta, eye, target) in [
        (STANDING_SIGN, 0, [0.75, 64.9, 1.6], [0.5, 64.75, 0.5]),
        (WALL_SIGN, 3, [0.25, 64.6, 1.1], [0.5, 64.5, 0.0]),
    ] {
        let scene = scene(&[(o, id, meta)]);
        let camera = looking_at(eye, target, 50.0);
        rig.set(&scene);
        let bare = rig.frame(&camera);
        let lines = [
            "\u{a7}c\u{a7}lMMMMMMMM",
            "WWWWWWWW",
            "\u{a7}aIIIIIIII",
            "mining",
        ];
        let pos = BlockPos::new(o.0, o.1, o.2);
        assert!(rig.world().apply_sign_text(pos, lines.map(str::to_owned)));
        let base = rig.frame(&camera);
        let text: Vec<usize> = (0..SIZE * SIZE)
            .filter(|&i| pixel_of(&bare, i) != pixel_of(&base, i))
            .collect();
        assert!(text.len() > 1_000, "the text shows: {}", text.len());
        rig.breaking(7, o, 9);
        let frame = rig.frame(&camera);
        let mut reference = rig.reference(&mut textures, &camera, &scene);
        reference.crack(&mut textures, &scene, o, 9, 1.0);
        save_frame(&format!("sign-text-{id}-base"), &base);
        save_frame(&format!("sign-text-{id}-9"), &frame);
        let result = compare_cracked(&frame, &base, &reference);
        assert!(
            result.wrong == 0 && result.cracked > 5_000,
            "{id}: {result:?}"
        );
        let on_text = text
            .iter()
            .filter(|&&i| reference.cracks(i).is_some_and(|c| !c.is_empty()))
            .filter(|&&i| pixel_of(&frame, i) != pixel_of(&base, i))
            .count();
        assert!(on_text > 300, "{id}: {on_text} text pixels are cracked");
    }
}

/// The crack is lit as its tile entity: by the two lights of each face and by the block's light.
#[test]
fn a_crack_in_the_dark_is_as_dark_as_its_chest() {
    let Some(mut rig) = Rig::new() else { return };
    let mut textures = Textures::new(&rig.client);
    let o = (0, 64, 0);
    let scene = scene(&[(o, CHEST, 3)]);
    let camera = looking_at([1.75, 66.25, 2.5], [0.5, 64.44, 0.5], 36.0);
    for level in [12_u8, 7, 2] {
        rig.set(&scene);
        let world = rig.world();
        world.set_has_sky_light(false);
        world.set_light_for(mc_world::SkyBlock::Block, BlockPos::new(0, 64, 0), level);
        let light = f64::from(mc_render::entity::tilepass::light_brightness(level));
        assert!(light < 0.6, "level {level}: {light}");
        let base = rig.frame(&camera);
        let mut plain = Reference::new(&camera);
        plain.render(&mut textures, &scene, o, None, light);
        let dim = compare(&base, &plain);
        assert!(dim.wrong == 0 && dim.compared > 10_000, "{level}: {dim:?}");
        rig.breaking(7, o, 8);
        let frame = rig.frame(&camera);
        let mut reference = Reference::new(&camera);
        reference.render(&mut textures, &scene, o, None, light);
        reference.crack(&mut textures, &scene, o, 8, light);
        let result = compare_cracked(&frame, &base, &reference);
        assert!(
            result.wrong == 0 && result.cracked > 5_000,
            "{level}: {result:?}"
        );
    }
}

/// The Block Overlay mod's fill and wide outline lie on a mined chest as on a whole one: the cracks
/// leave no holes in them. Vanilla's one-pixel line comes after the cracks too, and where a face is
/// tilted they hide it: their polygon offset takes their depth past it, and they write that.
#[test]
fn the_block_overlay_mods_box_covers_a_mined_chest() {
    let Some(mut rig) = Rig::new() else { return };
    let o = (0, 64, 0);
    let pos = BlockPos::new(o.0, o.1, o.2);
    let scene = scene(&[(o, CHEST, 3)]);
    rig.set(&scene);
    let session = rig.client.session.as_mut().expect("session");
    session.state_mut().local.abilities.allow_edit = true;
    // An opaque fill and outline: what shows through them is a hole.
    let settings = &mut rig.client.mods.settings;
    assert!(settings.set_color("block_overlay", "fill_color", 0xFFFF_00FF));
    assert!(settings.set_color("block_overlay", "outline_color", 0xFFFF_FF00));
    let mut frame = |camera: &Camera, pointed_at: bool, mined: bool, styled: bool| {
        rig.client.damaged_blocks.clear();
        if mined {
            rig.breaking(7, o, 9);
        }
        rig.client.render_hit = if pointed_at {
            HitResult::Block(interact::BlockHit {
                pos,
                face: mc_math::Facing::Up,
                hit_vec: DVec3::new(0.5, 64.875, 0.5),
            })
        } else {
            HitResult::Miss
        };
        rig.client
            .mods
            .settings
            .set_enabled("block_overlay", styled);
        let pixels = rig.frame(camera);
        let render = rig.client.render.as_ref().expect("installed");
        render.block_overlay.with(|phase| {
            assert_eq!(phase.selection.is_some(), pointed_at);
            assert_eq!(phase.selection_style.is_some(), styled);
        });
        pixels
    };
    let differing = |a: &[u8], b: &[u8]| -> Vec<usize> {
        (0..SIZE * SIZE)
            .filter(|&i| pixel_of(a, i) != pixel_of(b, i))
            .collect()
    };
    for (name, eye) in [
        ("near", [1.75, 66.25, 2.5]),
        ("from the side", [2.5, 65.0, 2.5]),
        ("from above", [0.5, 67.5, 1.75]),
    ] {
        let camera = looking_at(eye, [0.5, 64.44, 0.5], 36.0);
        let plain = frame(&camera, false, false, false);
        let cracked = frame(&camera, false, true, false);
        assert!(differing(&plain, &cracked).len() > 5_000, "{name}: cracks");

        let whole = frame(&camera, true, false, true);
        let covered = differing(&plain, &whole);
        assert!(covered.len() > 10_000, "{name}: {}", covered.len());
        let mined = frame(&camera, true, true, true);
        save_frame(&format!("overlay-{name}-whole"), &whole);
        save_frame(&format!("overlay-{name}-mined"), &mined);
        let holes = covered
            .iter()
            .filter(|&&i| pixel_of(&whole, i) != pixel_of(&mined, i))
            .count();
        assert_eq!(holes, 0, "{name}: holes in {} pixels", covered.len());
        // Nobody points at the chest: there is no box to lie on it, and its cracks are vanilla's.
        assert!(frame(&camera, false, true, true) == cracked, "{name}");

        let line = differing(&plain, &frame(&camera, true, false, false));
        let both = frame(&camera, true, true, false);
        let hidden = line
            .iter()
            .filter(|&&i| pixel_of(&both, i) == pixel_of(&cracked, i))
            .filter(|&&i| pixel_of(&cracked, i) != pixel_of(&plain, i))
            .count();
        eprintln!(
            "{name}: {} covered, line {}, {hidden} hidden",
            covered.len(),
            line.len()
        );
        assert!(
            hidden > 10,
            "{name}: the cracks hide {hidden} pixels of the line"
        );
    }
}

/// java: `TileEntityRendererDispatcher.renderTileEntity`'s 64-block gate covers the crack as it
/// covers the chest; the damaged-block loop itself has no distance of its own, unlike
/// `drawBlockDamageTexture`, which forgets an ordinary block past 32 blocks.
#[test]
fn a_chests_crack_shows_as_far_as_the_chest() {
    let Some(mut rig) = Rig::new() else { return };
    let mut textures = Textures::new(&rig.client);
    let o = (0, 64, 0);
    let scene = scene(&[(o, CHEST, 3)]);
    for (distance, shows) in [(31.0, true), (63.0, true), (64.5, false)] {
        let camera = looking_at(
            [0.5, 64.5, 0.5 + distance],
            [0.5, 64.44, 0.5],
            (2.0_f64 / distance).atan().to_degrees() as f32,
        );
        rig.set(&scene);
        let base = rig.frame(&camera);
        rig.breaking(7, o, 9);
        let frame = rig.frame(&camera);
        assert_eq!(rig.client.damaged_blocks.len(), 1, "{distance}: remembered");
        if shows {
            let mut reference = rig.reference(&mut textures, &camera, &scene);
            reference.crack(&mut textures, &scene, o, 9, 1.0);
            let result = compare_cracked(&frame, &base, &reference);
            assert!(
                result.wrong == 0 && result.cracked > 5_000,
                "{distance}: {result:?}"
            );
        } else {
            assert!(frame == base && pixel_of(&base, SIZE * SIZE / 2 + SIZE / 2) == CLEAR);
        }
    }
}

/// java: the damaged-block loop has no section test, the tile entity loop has (`renderInfos`): a
/// chest in a section the culling walk did not reach is not drawn, mined or not, and neither is
/// its text; only the crack is.
#[test]
fn a_chest_the_walk_did_not_reach_draws_its_crack_alone() {
    let Some(mut rig) = Rig::new() else { return };
    let mut textures = Textures::new(&rig.client);
    let o = (0, 64, 0);
    let camera = looking_at([1.75, 66.25, 2.5], [0.5, 64.44, 0.5], 36.0);
    let elsewhere = looking_at([0.5, 72.0, 4000.0], [0.5, 72.0, 4100.0], 70.0);
    for (id, meta) in [(CHEST, 3), (STANDING_SIGN, 0), (SKULL, 1)] {
        let scene = scene(&[(o, id, meta)]);
        rig.set(&scene);
        if id == STANDING_SIGN {
            let lines = ["one", "two", "three", "four"].map(str::to_owned);
            assert!(rig.world().apply_sign_text(BlockPos::new(0, 64, 0), lines));
        }
        let render = rig.client.render.as_ref().expect("installed");
        render.terrain.borrow_mut().prepare_culling_walk(&elsewhere);
        let base = rig.frame(&camera);
        assert!(
            (0..SIZE * SIZE).all(|i| pixel_of(&base, i) == CLEAR),
            "{id}: nothing of it is drawn"
        );
        rig.breaking(7, o, 9);
        let frame = rig.frame(&camera);
        let mut reference = Reference::new(&camera);
        reference.crack(&mut textures, &scene, o, 9, 1.0);
        let result = compare_cracked(&frame, &base, &reference);
        assert!(
            result.wrong == 0 && result.cracked > 2_000,
            "{id}: {result:?}"
        );
    }
}

/// java: `BlockRendererDispatcher.renderBlockDamage` draws render type 3 only, and
/// `drawBlockDamageTexture` leaves chests, ender chests, signs and skulls to their renderers. So a
/// bed, a piston, an anvil, an enchanting table, a beacon, a brewing stand, a flower pot... crack
/// by their own model; a banner, a moving piston and liquids (-1, -1, 1) do not crack at all.
#[test]
fn only_blocks_with_a_model_get_the_ordinary_crack() {
    let Some(mut rig) = Rig::new() else { return };
    let camera = looking_at([2.0, 66.0, 2.0], [0.5, 64.5, 0.5], 60.0);
    let pos = BlockPos::new(0, 64, 0);
    let mut wrong = Vec::new();
    let mut cracked = 0;
    for id in 1..=197_u16 {
        let info = mc_data::block_info(BlockId(id));
        if !info.registered {
            continue;
        }
        let state = BlockState::new(BlockId(id), info.default_meta);
        rig.client.damaged_blocks.clear();
        let world = rig.world();
        *world = mc_render::terrain::fixture::blank_world(1);
        world.set_block(pos, state);
        rig.breaking(7, (0, 64, 0), 5);
        rig.client.drive_block_overlay(&camera, 1.0);
        let render = rig.client.render.as_ref().expect("installed");
        let vertices: usize = render.block_overlay.with(|phase| {
            phase
                .breaking
                .iter()
                .map(|(progress, actual)| {
                    mc_render::terrain::overlay::crack_vertices(*progress, actual, &camera).len()
                })
                .sum()
        });
        let own_renderer = matches!(
            id,
            CHEST | TRAPPED_CHEST | ENDER_CHEST | STANDING_SIGN | WALL_SIGN | SKULL
        );
        let want = state.props().render_type == mc_data::RenderType::Model && !own_renderer;
        cracked += usize::from(want);
        if (vertices > 0) != want {
            wrong.push(format!(
                "{id} {} ({:?}): {vertices} crack vertices",
                info.name,
                state.props().render_type
            ));
        }
    }
    assert!(cracked > 150, "{cracked} blocks crack");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
