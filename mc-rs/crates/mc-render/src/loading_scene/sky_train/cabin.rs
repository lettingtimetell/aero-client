//! The cabin of the train: boxes on Minecraft's sixteenth grid, with a place for each of their
//! faces in the picture of baked light, and the mobs and plants that ride along.

use glam::{EulerRot, Quat, Vec2, Vec3};

use super::data::{CabinBox, Description};

/// The width of the picture of baked light. `sky_train_cabin_light.py` lays it out the same way.
pub const LIGHT_WIDTH: u32 = 512;
/// The texels at the picture's upper left corner that hold the light of the mobs and plants.
const FREE_LIGHT: u32 = 4;
/// `info[1]` of the mobs' faces: their colours come from the mob textures.
const MOB_FINISH: u8 = 5;

/// A corner of the cabin. Must match `CabinIn` in `sky_train.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct CabinVertex {
    /// Blocks; the window's pane is at z = 0, the cabin at z > 0.
    pub pos: [f32; 3],
    /// Place in the block's texture (1 = one block), or in the picture of the mobs.
    pub uv: [f32; 2],
    /// Place in the picture of baked light, in texels.
    pub light: [f32; 2],
    /// Texture layer, finish, moving part, unused.
    pub info: [u8; 4],
    /// The face's direction.
    pub normal: [i8; 4],
}

/// The cabin's faces, four corners each.
#[derive(Debug, Clone, Default)]
pub struct CabinMesh {
    /// The corners.
    pub vertices: Vec<CabinVertex>,
    /// The height the picture of baked light must have at least.
    pub light_height: u32,
}

/// The faces' two directions in their plane, by face (-x, +x, -y, +y, -z, +z).
const PLANES: [(usize, usize, usize); 6] = [
    (0, 2, 1),
    (0, 2, 1),
    (1, 0, 2),
    (1, 0, 2),
    (2, 0, 1),
    (2, 0, 1),
];

fn snorm(n: Vec3) -> [i8; 4] {
    [
        (n.x * 127.0) as i8,
        (n.y * 127.0) as i8,
        (n.z * 127.0) as i8,
        0,
    ]
}

/// Texels a face of `length` sixteenths gets, one at each end.
fn texels(length: f32, grid: f32) -> u32 {
    ((length / grid - 1e-4).ceil() as u32 + 1).clamp(2, 128)
}

/// Mesh the cabin. The light texels lie `grid` sixteenths apart.
#[must_use]
pub fn mesh(scene: &Description, grid: f32) -> CabinMesh {
    let mut out = CabinMesh::default();
    let (mut x, mut y, mut row) = (FREE_LIGHT, 0, FREE_LIGHT);
    for b in scene.boxes.iter().filter(|b| !b.shade_only) {
        for face in (0..6).filter(|f| b.hidden & (1 << f) == 0) {
            let (_, u, v) = PLANES[face];
            let (w, h) = (
                texels(b.max[u] - b.min[u], grid),
                texels(b.max[v] - b.min[v], grid),
            );
            if x + w > LIGHT_WIDTH {
                (x, y, row) = (0, y + row, 0);
            }
            box_face(&mut out.vertices, b, face, [x, y, w, h].map(|t| t as f32));
            x += w;
            row = row.max(h);
        }
    }
    out.light_height = y + row;
    for m in &scene.mobs {
        mob_box(&mut out.vertices, m);
    }
    for s in &scene.sheets {
        let (from, to) = (Vec3::from_array(s.from), Vec3::from_array(s.to));
        let n = (to - from).cross(Vec3::Y).normalize_or_zero();
        let quad = [
            (Vec3::new(from.x, from.y, from.z), [0.0, 1.0]),
            (Vec3::new(to.x, from.y, to.z), [1.0, 1.0]),
            (Vec3::new(to.x, to.y, to.z), [1.0, 0.0]),
            (Vec3::new(from.x, to.y, from.z), [0.0, 0.0]),
        ];
        out.vertices.extend(quad.map(|(p, uv)| CabinVertex {
            pos: (p / 16.0).to_array(),
            uv,
            light: [1.5, 1.5],
            info: [s.layer, 4, 0, 0],
            normal: snorm(n),
        }));
    }
    out
}

fn box_face(out: &mut Vec<CabinVertex>, b: &CabinBox, face: usize, place: [f32; 4]) {
    let (axis, u, v) = PLANES[face];
    let front = face % 2 == 1;
    let layer = b.layers[match face {
        2 => 2,
        3 => 0,
        _ => 1,
    }];
    let mut n = Vec3::ZERO;
    n[axis] = if front { 1.0 } else { -1.0 };
    for (du, dv) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
        let mut p = Vec3::ZERO;
        p[axis] = if front { b.max[axis] } else { b.min[axis] };
        p[u] = b.min[u] + (b.max[u] - b.min[u]) * du;
        p[v] = b.min[v] + (b.max[v] - b.min[v]) * dv;
        let p = p / 16.0;
        let uv = match axis {
            0 => [p.z, -p.y],
            1 => [p.x, p.z],
            _ => [p.x, -p.y],
        };
        out.push(CabinVertex {
            pos: p.to_array(),
            uv,
            light: [
                place[0] + 0.5 + (place[2] - 1.0) * du,
                place[1] + 0.5 + (place[3] - 1.0) * dv,
            ],
            info: [layer, b.finish, b.bone, face as u8],
            normal: snorm(n),
        });
    }
}

/// A mob's box with vanilla's unwrapping: the sides in a row under the top and the bottom. The mob
/// looks towards -z.
fn mob_box(out: &mut Vec<CabinVertex>, m: &super::data::MobBox) {
    let size = Vec3::from_array(m.size);
    let (w, h, d) = (size.x, size.y, size.z);
    let low = Vec3::from_array(m.offset);
    let turn = Quat::from_euler(
        EulerRot::ZYX,
        m.turn[2].to_radians(),
        m.turn[1].to_radians(),
        m.turn[0].to_radians(),
    );
    let [sx, sy, sz, yaw, scale] = m.stand;
    let look = Quat::from_rotation_y(yaw.to_radians());
    let place = |p: Vec3| {
        let p = turn * (low + p) + Vec3::from_array(m.pivot);
        (look * p * scale + Vec3::new(sx, sy, sz)) / 16.0
    };
    let [u, v] = m.uv;
    // Lower left corner as seen from outside, the way right, the way up, texture rectangle.
    let faces = [
        (
            Vec3::new(w, 0.0, 0.0),
            -Vec3::X * w,
            Vec3::Y * h,
            [u + d, v + d, w, h],
        ),
        (
            Vec3::new(0.0, 0.0, d),
            Vec3::X * w,
            Vec3::Y * h,
            [u + d + w + d, v + d, w, h],
        ),
        (
            Vec3::ZERO,
            Vec3::Z * d,
            Vec3::Y * h,
            [u + d + w, v + d, d, h],
        ),
        (
            Vec3::new(w, 0.0, d),
            -Vec3::Z * d,
            Vec3::Y * h,
            [u, v + d, d, h],
        ),
        (
            Vec3::new(w, h, 0.0),
            -Vec3::X * w,
            Vec3::Z * d,
            [u + d, v, w, d],
        ),
        (
            Vec3::new(w, 0.0, d),
            -Vec3::X * w,
            -Vec3::Z * d,
            [u + d + w, v, w, d],
        ),
    ];
    // The mobs' picture holds four 64x32 textures, two by two.
    let slot = Vec2::new(f32::from(m.slot % 2) * 64.0, f32::from(m.slot / 2) * 32.0);
    for (corner, right, up, rect) in faces {
        let n = look * turn * right.cross(up).normalize_or_zero();
        for (a, b) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
            let uv = slot + Vec2::new(rect[0] + rect[2] * a, rect[1] + rect[3] * (1.0 - b));
            out.push(CabinVertex {
                pos: place(corner + right * a + up * b).to_array(),
                uv: (uv / Vec2::new(128.0, 64.0)).to_array(),
                light: [1.5, 1.5],
                info: [0, MOB_FINISH, m.bone, 0],
                normal: snorm(n),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faces_do_not_share_light_texels() {
        let text = "box 0 0 0 16 16 16 a\nbox 0 0 0 200 3 40 a hide=d\nshade 0 0 0 1 1 1\n";
        let scene = Description::parse(text, &[], &[]);
        assert!(scene.problems.is_empty(), "{:?}", scene.problems);
        let mesh = mesh(&scene, 2.0);
        assert_eq!(mesh.vertices.len(), (6 + 5) * 4);
        let mut used = std::collections::HashSet::new();
        for quad in mesh.vertices.chunks(4) {
            let (a, c) = (quad[0].light, quad[2].light);
            for y in a[1] as u32..=c[1] as u32 {
                for x in a[0] as u32..=c[0] as u32 {
                    assert!(x < LIGHT_WIDTH && y < mesh.light_height);
                    assert!(x >= FREE_LIGHT || y >= FREE_LIGHT);
                    assert!(used.insert((x, y)), "{x} {y} is used twice");
                }
            }
        }
    }
}
