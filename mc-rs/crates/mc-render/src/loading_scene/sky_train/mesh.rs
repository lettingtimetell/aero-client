//! Block models to triangles: hidden faces dropped, equal faces merged, and the light of a fixed
//! sun and of the open sky baked into the corners.

use glam::Vec3;

use super::data::{Block, Kind, Model};

/// A corner of the landscape's mesh. Must match `WorldIn` in `sky_train.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct WorldVertex {
    /// Sixteenths of a cell from the model's origin; then texture layer + 256 * [`Face`].
    pub pos: [i16; 4],
    /// Sun light, sky light, the block's [`Kind`] (times 20), a random number per block.
    pub light: [u8; 4],
    /// The rounded shape's normal (for mirrored sky), unused.
    pub normal: [i8; 4],
}

/// The sides of a cell, in the order of the shader's table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Face {
    Left = 0,
    Right = 1,
    Down = 2,
    Up = 3,
    Front = 5,
    /// The ground of a rail: like `Up`, with the texture turned.
    Rail = 6,
    /// The crossed sheets of plants.
    CrossA = 7,
    CrossB = 8,
}

/// The faces that can be seen: nothing looks at the landscape's far sides.
const FACES: [(Face, [i32; 3]); 5] = [
    (Face::Left, [-1, 0, 0]),
    (Face::Right, [1, 0, 0]),
    (Face::Down, [0, -1, 0]),
    (Face::Up, [0, 1, 0]),
    (Face::Front, [0, 0, 1]),
];

/// One meshed model.
#[derive(Debug, Clone, Default)]
pub struct Mesh {
    /// Corners, four to a face.
    pub vertices: Vec<WorldVertex>,
    /// How many faces there are.
    pub faces: u32,
    /// How many of them are opaque (they come first).
    pub opaque_faces: u32,
    /// Blocks per cell.
    pub scale: f32,
    /// The box around it in blocks, relative to its origin.
    pub bounds: (Vec3, Vec3),
}

fn hash(x: i32, y: i32, z: i32) -> u8 {
    let h = (x as u32).wrapping_mul(0x8da6_b343)
        ^ (y as u32).wrapping_mul(0xd816_3841)
        ^ (z as u32).wrapping_mul(0xcb1a_b31f);
    let h = (h ^ (h >> 15)).wrapping_mul(0x2c1b_3c6d);
    ((h ^ (h >> 12)) >> 9) as u8
}

struct Mesher<'a> {
    model: &'a Model,
    blocks: &'a [Block],
    sun: Vec3,
    /// Sun and sky light of the open cells next to a face (`0..=1` each), computed on demand.
    light: Vec<Option<(f32, f32)>>,
    dims: [i32; 3],
}

/// Directions over the open sky, denser towards the zenith.
const SKY_RAYS: [[f32; 3]; 9] = [
    [0.0, 1.0, 0.0],
    [0.62, 0.78, 0.0],
    [-0.62, 0.78, 0.0],
    [0.0, 0.78, 0.62],
    [0.0, 0.78, -0.62],
    [0.67, 0.32, 0.67],
    [-0.67, 0.32, 0.67],
    [0.9, 0.25, -0.35],
    [-0.9, 0.25, -0.35],
];

impl Mesher<'_> {
    fn kind(&self, c: [i32; 3]) -> Option<Kind> {
        match self.model.at(c[0], c[1], c[2]) {
            0 => None,
            id => self.blocks.get(usize::from(id)).map(|b| b.kind),
        }
    }

    /// Whether the cell hides the face of a neighbour.
    fn covers(&self, c: [i32; 3]) -> bool {
        matches!(
            self.kind(c),
            Some(Kind::Solid | Kind::Leaves | Kind::Mirror | Kind::Lamp)
        )
    }

    /// How much light gets from the cell towards `dir` within `reach` cells.
    fn open(&self, from: Vec3, dir: Vec3, reach: f32) -> f32 {
        let mut cell = from.floor().as_ivec3();
        let step = dir.signum().as_ivec3();
        let inv = dir.map(|d| if d.abs() < 1e-6 { 1e9 } else { 1.0 / d.abs() });
        let next = |p: f32, d: f32| {
            if d > 0.0 {
                1.0 - (p - p.floor())
            } else {
                p - p.floor()
            }
        };
        let mut t = Vec3::new(
            next(from.x, dir.x),
            next(from.y, dir.y),
            next(from.z, dir.z),
        ) * inv;
        let mut through = 1.0_f32;
        loop {
            let at = t.min_element();
            if at > reach {
                return through;
            }
            if t.x <= t.y && t.x <= t.z {
                cell.x += step.x;
                t.x += inv.x;
            } else if t.y <= t.z {
                cell.y += step.y;
                t.y += inv.y;
            } else {
                cell.z += step.z;
                t.z += inv.z;
            }
            let outside = cell.y >= self.dims[1]
                || (cell.x < 0 && step.x < 0)
                || (cell.x >= self.dims[0] && step.x > 0)
                || (cell.z < 0 && step.z < 0)
                || (cell.z >= self.dims[2] && step.z > 0);
            if outside {
                return through;
            }
            match self.kind(cell.to_array()) {
                Some(Kind::Solid | Kind::Mirror | Kind::Lamp) => return 0.0,
                Some(Kind::Leaves) => through *= 0.35,
                Some(Kind::Glass) => through *= 0.88,
                Some(Kind::Fall | Kind::Pool) => through *= 0.7,
                _ => {}
            }
            if through < 0.03 {
                return 0.0;
            }
        }
    }

    /// The light in an open cell. The box is one cell wider than the model on every side.
    fn cell_light(&mut self, c: [i32; 3]) -> (f32, f32) {
        let wide = self.dims.map(|d| d + 2);
        let at = (((c[1] + 1) * wide[2] + c[2] + 1) * wide[0] + c[0] + 1) as usize;
        if let Some(light) = self.light[at] {
            return light;
        }
        let centre = Vec3::new(c[0] as f32 + 0.5, c[1] as f32 + 0.5, c[2] as f32 + 0.5);
        // A little spread softens the shadow's edge.
        let mut sun = 0.0;
        for (dx, dz) in [(0.0, 0.0), (0.05, -0.03), (-0.04, 0.05)] {
            let dir = (self.sun + Vec3::new(dx, 0.0, dz)).normalize();
            sun += self.open(centre + dir * 0.02, dir, 90.0) / 3.0;
        }
        let mut sky = 0.0;
        for ray in SKY_RAYS {
            sky += self.open(centre, Vec3::from_array(ray).normalize(), 14.0);
        }
        let light = (sun, sky / SKY_RAYS.len() as f32);
        self.light[at] = Some(light);
        light
    }

    /// Light at the corner of a face: the mean of the four cells that meet there, as Minecraft's
    /// smooth lighting takes it.
    fn corner_light(&mut self, open: [i32; 3], a: [i32; 3], b: [i32; 3]) -> [u8; 2] {
        let add = |p: [i32; 3], q: [i32; 3]| [p[0] + q[0], p[1] + q[1], p[2] + q[2]];
        let (mut sun, mut sky, mut lit) = (0.0, 0.0, 0.0);
        let around = [open, add(open, a), add(open, b), add(add(open, a), b)];
        let blocked = self.covers(around[1]) && self.covers(around[2]);
        for (i, cell) in around.into_iter().enumerate() {
            if self.covers(cell) || (i == 3 && blocked) {
                continue;
            }
            let (s, k) = self.cell_light(cell);
            sun += s;
            sky += k;
            lit += 1.0;
        }
        let q = |v: f32| ((v.clamp(0.0, 1.0) * 31.0).round() / 31.0 * 255.0) as u8;
        [q(sun / f32::max(lit, 1.0)), q(sky / 4.0)]
    }

    /// The normal of the rounded shape a block of glass belongs to: away from the blocks around.
    fn shape_normal(&self, c: [i32; 3]) -> Vec3 {
        const R: i32 = 3;
        let mut sum = Vec3::ZERO;
        for dy in -R..=R {
            for dz in -R..=R {
                for dx in -R..=R {
                    let d = dx * dx + dy * dy + dz * dz;
                    if d <= R * R + 1 && self.covers([c[0] + dx, c[1] + dy, c[2] + dz]) {
                        sum -= Vec3::new(dx as f32, dy as f32, dz as f32);
                    }
                }
            }
        }
        sum.normalize_or_zero()
    }
}

/// A face before merging: what must be equal for two to become one.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Tile {
    layer: u8,
    kind: Kind,
    light: [u8; 2],
}

/// Mesh `model` with the light of a sun in the direction `sun`.
#[must_use]
#[allow(clippy::too_many_lines)] // One walk over the faces.
pub fn mesh(model: &Model, blocks: &[Block], sun: Vec3) -> Mesh {
    let dims = model.size.map(|s| s as i32);
    let wide: usize = dims.iter().map(|d| (d + 2) as usize).product();
    let mut m = Mesher {
        model,
        blocks,
        sun: sun.normalize(),
        light: vec![None; wide],
        dims,
    };
    let origin = model.origin.map(i32::from);
    let mut opaque: Vec<WorldVertex> = Vec::new();
    let mut clear: Vec<WorldVertex> = Vec::new();
    let corner = |p: [i32; 3]| {
        [
            ((p[0] - origin[0]) * 16) as i16,
            ((p[1] - origin[1]) * 16) as i16,
            ((p[2] - origin[2]) * 16) as i16,
        ]
    };
    for (face, normal) in FACES {
        // The two directions in the face's plane: faces merge along `u` first, then along `v`.
        let (axis, u, v) = match face {
            Face::Left | Face::Right => (0, 2, 1),
            Face::Down | Face::Up => (1, 0, 2),
            _ => (2, 0, 1),
        };
        let unit = |k: usize| {
            let mut e = [0; 3];
            e[k] = 1;
            e
        };
        let (eu, ev) = (unit(u), unit(v));
        let neg = |e: [i32; 3]| e.map(|c| -c);
        // Corners run anticlockwise as seen from outside.
        let turned = matches!(face, Face::Right | Face::Up);
        let (nu, nv) = (dims[u] as usize, dims[v] as usize);
        for slice in 0..dims[axis] {
            let mut tiles: Vec<Option<Tile>> = vec![None; nu * nv];
            for j in 0..nv {
                for i in 0..nu {
                    let mut c = [0; 3];
                    c[axis] = slice;
                    c[u] = i as i32;
                    c[v] = j as i32;
                    let Some(kind) = m.kind(c) else { continue };
                    if matches!(kind, Kind::Cross | Kind::Rail) {
                        continue;
                    }
                    let open = [c[0] + normal[0], c[1] + normal[1], c[2] + normal[2]];
                    if m.covers(open) || (!m.covers(c) && m.kind(open) == Some(kind)) {
                        continue;
                    }
                    if kind == Kind::Pool && face != Face::Up {
                        continue;
                    }
                    if kind == Kind::Fall && matches!(face, Face::Up | Face::Down) {
                        continue;
                    }
                    let block = &m.blocks[usize::from(m.model.at(c[0], c[1], c[2]))];
                    let layer = block.layers[match face {
                        Face::Up => 0,
                        Face::Down => 2,
                        _ => 1,
                    }];
                    // Corners in the order 00, 10, 11, 01 of (u, v).
                    let light = [
                        m.corner_light(open, neg(eu), neg(ev)),
                        m.corner_light(open, eu, neg(ev)),
                        m.corner_light(open, eu, ev),
                        m.corner_light(open, neg(eu), ev),
                    ];
                    let even = light.iter().all(|l| *l == light[0]);
                    if even && kind != Kind::Mirror {
                        tiles[j * nu + i] = Some(Tile {
                            layer,
                            kind,
                            light: light[0],
                        });
                        continue;
                    }
                    let round = if kind == Kind::Mirror {
                        m.shape_normal(c)
                    } else {
                        Vec3::ZERO
                    };
                    let mut quad = [WorldVertex {
                        pos: [0, 0, 0, i16::from(layer) + 256 * face as i16],
                        light: [0, 0, kind as u8 * 20, hash(c[0], c[1], c[2])],
                        normal: [
                            (round.x * 127.0) as i8,
                            (round.y * 127.0) as i8,
                            (round.z * 127.0) as i8,
                            0,
                        ],
                    }; 4];
                    for (k, (du, dv)) in [(0, 0), (1, 0), (1, 1), (0, 1)].into_iter().enumerate() {
                        let mut p = c;
                        p[u] += du;
                        p[v] += dv;
                        p[axis] += i32::from(normal[axis] > 0);
                        quad[k].pos[..3].copy_from_slice(&corner(p));
                        quad[k].light[..2].copy_from_slice(&light[k]);
                    }
                    // Split along the diagonal that keeps the shadow in its corner.
                    let sum = |l: [u8; 2]| u32::from(l[0]) + 2 * u32::from(l[1]);
                    if sum(light[0]) + sum(light[2]) < sum(light[1]) + sum(light[3]) {
                        quad.rotate_left(1);
                    }
                    if turned {
                        quad.reverse();
                    }
                    if kind == Kind::Glass {
                        clear.extend(quad);
                    } else {
                        opaque.extend(quad);
                    }
                }
            }
            // Merge what is left into rectangles.
            for j in 0..nv {
                let mut i = 0;
                while i < nu {
                    let Some(tile) = tiles[j * nu + i] else {
                        i += 1;
                        continue;
                    };
                    let mut w = 1;
                    while i + w < nu && tiles[j * nu + i + w] == Some(tile) {
                        w += 1;
                    }
                    let mut h = 1;
                    while j + h < nv && (i..i + w).all(|k| tiles[(j + h) * nu + k] == Some(tile)) {
                        h += 1;
                    }
                    for row in tiles.chunks_mut(nu).skip(j).take(h) {
                        row[i..i + w].fill(None);
                    }
                    let mut c = [0; 3];
                    c[axis] = slice + i32::from(normal[axis] > 0);
                    c[u] = i as i32;
                    c[v] = j as i32;
                    let mut quad = [(0, 0), (w, 0), (w, h), (0, h)].map(|(du, dv)| {
                        let mut p = c;
                        p[u] += du as i32;
                        p[v] += dv as i32;
                        let p = corner(p);
                        WorldVertex {
                            pos: [p[0], p[1], p[2], i16::from(tile.layer) + 256 * face as i16],
                            light: [
                                tile.light[0],
                                tile.light[1],
                                tile.kind as u8 * 20,
                                hash(c[0], c[1], c[2]),
                            ],
                            normal: [0; 4],
                        }
                    });
                    if turned {
                        quad.reverse();
                    }
                    if tile.kind == Kind::Glass {
                        clear.extend(quad);
                    } else {
                        opaque.extend(quad);
                    }
                    i += w;
                }
            }
        }
    }
    sheets(&mut m, &corner, &mut opaque);
    let opaque_faces = (opaque.len() / 4) as u32;
    opaque.extend(clear);
    let lower = Vec3::new(-origin[0] as f32, -origin[1] as f32, -origin[2] as f32);
    let size = Vec3::new(dims[0] as f32, dims[1] as f32, dims[2] as f32);
    let scale = if model.scale < 0 {
        -1.0 / f32::from(model.scale)
    } else {
        f32::from(model.scale.max(1))
    };
    Mesh {
        faces: (opaque.len() / 4) as u32,
        vertices: opaque,
        opaque_faces,
        scale,
        bounds: (lower * scale, (lower + size) * scale),
    }
}

/// Plants (two crossed sheets) and rails (a sheet on the ground).
fn sheets(m: &mut Mesher<'_>, corner: &impl Fn([i32; 3]) -> [i16; 3], out: &mut Vec<WorldVertex>) {
    let [sx, sy, sz] = m.dims;
    for y in 0..sy {
        for z in 0..sz {
            for x in 0..sx {
                let c = [x, y, z];
                let Some(kind @ (Kind::Cross | Kind::Rail)) = m.kind(c) else {
                    continue;
                };
                let layer = m.blocks[usize::from(m.model.at(x, y, z))].layers[0];
                let (sun, sky) = m.cell_light(c);
                let light = [
                    (sun * 255.0) as u8,
                    (sky * 255.0) as u8,
                    kind as u8 * 20,
                    hash(x, y, z),
                ];
                let mut sheet = |face: Face, corners: [[i32; 3]; 4], lift: i16| {
                    out.extend(corners.map(|p| {
                        let p = corner(p);
                        WorldVertex {
                            pos: [
                                p[0],
                                p[1] + lift,
                                p[2],
                                i16::from(layer) + 256 * face as i16,
                            ],
                            light,
                            normal: [0; 4],
                        }
                    }));
                };
                if kind == Kind::Rail {
                    sheet(
                        Face::Rail,
                        [[x, y, z], [x, y, z + 1], [x + 1, y, z + 1], [x + 1, y, z]],
                        1,
                    );
                } else {
                    for (face, z0, z1) in [(Face::CrossA, z, z + 1), (Face::CrossB, z + 1, z)] {
                        let mut corners = [
                            [x, y, z0],
                            [x + 1, y, z1],
                            [x + 1, y + 1, z1],
                            [x, y + 1, z0],
                        ];
                        sheet(face, corners, 0);
                        // And its other side.
                        corners.reverse();
                        sheet(face, corners, 0);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(kind: Kind) -> Block {
        Block {
            kind,
            layers: [0, 1, 2],
        }
    }

    fn model(size: [usize; 3], cells: Vec<u8>) -> Model {
        Model {
            name: "test".to_owned(),
            scale: 1,
            size,
            origin: [0; 3],
            cells,
        }
    }

    #[test]
    fn a_single_block_has_its_five_seen_faces() {
        let blocks = [block(Kind::Solid), block(Kind::Solid)];
        let mesh = mesh(&model([1, 1, 1], vec![1]), &blocks, Vec3::Y);
        assert_eq!(mesh.vertices.len(), 5 * 4);
        assert_eq!(mesh.opaque_faces, 5);
        // The top is in the sun, the lower side is not.
        let of = |face: Face| {
            let at = |v: &&WorldVertex| v.pos[3] / 256 == face as i16;
            mesh.vertices.iter().find(at).expect("a face").light[0]
        };
        assert!(of(Face::Up) > 200, "{}", of(Face::Up));
    }

    #[test]
    fn equal_faces_merge_and_inner_faces_go() {
        let blocks = [block(Kind::Solid), block(Kind::Solid)];
        let merged = mesh(&model([4, 1, 1], vec![1; 4]), &blocks, Vec3::Y);
        // Without merging there would be 4 * 3 + 2 = 14 faces.
        assert!(merged.opaque_faces < 14, "{}", merged.opaque_faces);
        let area: i32 = merged
            .vertices
            .chunks(4)
            .filter(|q| q[0].pos[3] / 256 == Face::Up as i16)
            .map(|q| {
                let xs = q.iter().map(|v| i32::from(v.pos[0]));
                xs.clone().max().unwrap_or(0) - xs.min().unwrap_or(0)
            })
            .sum();
        assert_eq!(area, 4 * 16, "the tops still cover the whole row");
    }

    #[test]
    fn glass_comes_after_what_is_opaque() {
        let blocks = [block(Kind::Solid), block(Kind::Solid), block(Kind::Glass)];
        let mesh = mesh(&model([2, 1, 1], vec![2, 1]), &blocks, Vec3::Y);
        let split = mesh.opaque_faces as usize * 4;
        let is_glass = |v: &WorldVertex| v.light[2] == Kind::Glass as u8 * 20;
        assert!(mesh.vertices[..split].iter().all(|v| !is_glass(v)));
        assert!(mesh.vertices[split..].iter().all(is_glass));
        assert!(split < mesh.vertices.len());
    }
}
