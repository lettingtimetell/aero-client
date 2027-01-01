//! Leaves out the block faces that point away from the eye.
//!
//! About half the faces of a section away from the eye show it their back. The GPU throws them
//! away, but only after working out their four corners, and on built-in graphics that work is a
//! good part of a frame over open land.
//!
//! A section layer here gets a list of indices of its own that names only the quads facing one of
//! the directions the eye can see (seen from outside, a section shows at most three). The draw
//! then reads that list instead of the index buffer all sections share. Everything else stays:
//!
//! * the vertices, so shadow maps, the ray-traced scene and the shader packs still find every
//!   face where it was;
//! * the order of the quads that are drawn, so of two faces in the same place the same one still
//!   ends up on top, and the picture is the same to the byte;
//! * the number of draws, which is what sorting the vertices by direction would have multiplied.
//!
//! The directions change only when the eye crosses the plane of a section's side. Lists are then
//! rewritten nearest first, [`QUADS_PER_FRAME`] at most in one frame; until its turn a section
//! draws with the list it has, if that still covers what the eye sees, or with all its faces.
//!
//! The translucent layer keeps all its faces: its quads change places whenever it is sorted.

use std::cell::RefCell;
use std::rc::Rc;

use glam::{DMat3, DVec3, Mat4, Vec3};

use super::{ChunkOffset, FreeRanges, MAX_U16_QUADS};
use crate::terrain::vertex::Buffer;
use crate::Gpu;

/// Overrides [`FaceSkip::wanted`] for measurements: `1` leaves faces out, anything else doesn't.
const FACE_SKIP_ENV: &str = "MC_RS_FACE_SKIP";

/// The bit of a quad that is always drawn: not flat against an axis, or outside its section. The
/// six bits below it are the directions, `1 << (axis * 2)` toward plus and the next toward minus.
const ALWAYS: u8 = 1 << 6;
/// Every direction, and the quads that have none.
const ALL: u8 = ALWAYS | 0x3f;

/// Index bytes of one quad: two triangles of `u16`.
const QUAD_BYTES: u64 = 6 * std::mem::size_of::<u16>() as u64;

/// How many quads' lists one frame writes at most, about 50 microseconds of work.
const QUADS_PER_FRAME: usize = 16 * 1024;

/// What an index buffer begins with: the indices of a layer drawn whole, as in the buffer all
/// sections share. Sections with and without a list then draw from one buffer.
const WHOLE_BYTES: u64 = MAX_U16_QUADS as u64 * QUAD_BYTES;

/// The first index buffer's room for lists, 350,000 quads. A full one is replaced by one twice
/// its size, up to [`LARGEST_POOL_BYTES`].
const FIRST_POOL_BYTES: u64 = 4 * 1024 * 1024;
const LARGEST_POOL_BYTES: u64 = 64 * 1024 * 1024;

/// How far on the wrong side of a face the eye has to be before the face counts as facing away.
///
/// Seen from almost exactly the side, a face is thinner on the screen than the grid the GPU rounds
/// corners to (1/256 of a pixel), and rounding can turn it round. A face at distance `r` whose
/// plane the eye is `d` behind is about `d * f / r^2` pixels thin, with `f` the picture's height
/// over twice the tangent of half the field of view, so the margin grows with the square of the
/// distance. The factor covers pictures down to `f = 100`.
const MARGIN: f32 = 1.0 / 32.0;
const MARGIN_PER_SQUARE_BLOCK: f32 = 4.0e-5;
/// The margins in use, each the next larger one. With a margin of its own for every distance some
/// section would change its directions on every step of the eye, and with it the draw plans.
const MARGINS: [f32; 6] = [0.0625, 0.25, 1.0, 4.0, 16.0, 32.0];
/// From a section's middle to its corner, rounded up.
const HALF_DIAGONAL: f32 = 14.0;

/// The direction a quad faces, from its corners: a bit, or [`ALWAYS`].
fn direction_of(quad: &[super::TerrainVertex]) -> u8 {
    let [a, b, c, d] = [quad[0].pos, quad[1].pos, quad[2].pos, quad[3].pos];
    for axis in 0..3 {
        let plane = a[axis];
        let flat = b[axis] == plane && c[axis] == plane && d[axis] == plane;
        if !flat || !(0.0..=16.0).contains(&plane) {
            continue;
        }
        let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
        // Twice the area of a triangle at `a`, positive when it faces toward plus.
        let area = |p: [f32; 3], q: [f32; 3]| {
            (p[u] - a[u]) * (q[v] - a[v]) - (p[v] - a[v]) * (q[u] - a[u])
        };
        const SMALLEST: f32 = 1.0e-4;
        let (first, second) = (area(b, c), area(c, d));
        return if first > SMALLEST && second > SMALLEST {
            1 << (axis * 2)
        } else if first < -SMALLEST && second < -SMALLEST {
            2 << (axis * 2)
        } else {
            ALWAYS
        };
    }
    ALWAYS
}

/// The directions of which a section can show faces to the eye. `offset` is the section's corner
/// relative to the camera's position, `eye` the eye relative to the same.
#[allow(clippy::neg_cmp_op_on_partial_ord)] // For what isn't a number, see below.
fn directions_in_view(offset: Vec3, eye: Vec3) -> u8 {
    let local = eye - offset;
    let reach = (local - Vec3::splat(8.0)).length() + HALF_DIAGONAL;
    let needed = MARGIN + MARGIN_PER_SQUARE_BLOCK * reach * reach;
    let margin = MARGINS.into_iter().find(|margin| *margin >= needed);
    // Farther than any render distance, or no number: every direction.
    let margin = margin.unwrap_or(f32::INFINITY);
    let mut directions = ALWAYS;
    for axis in 0..3 {
        // Written so that anything that isn't a number keeps the direction.
        if !(local[axis] < -margin) {
            directions |= 1 << (axis * 2);
        }
        if !(local[axis] > 16.0 + margin) {
            directions |= 2 << (axis * 2);
        }
    }
    directions
}

/// Where the picture is seen from, relative to the camera's position: the one point the matrix
/// maps to no place on the screen. View bobbing and the hurt tilt move it off the camera's
/// position. `None` when the picture has no such point (a flat projection).
fn eye_of(view_proj: &Mat4) -> Option<Vec3> {
    let [x, y, w] = [0, 1, 3].map(|row| view_proj.row(row).as_dvec4());
    let rows = DMat3::from_cols(x.truncate(), y.truncate(), w.truncate()).transpose();
    let size = rows.determinant();
    if !size.is_finite() || size.abs() < 1.0e-9 {
        return None;
    }
    let eye = rows.inverse() * -DVec3::new(x.w, y.w, w.w);
    eye.is_finite().then(|| eye.as_vec3())
}

/// One index buffer and what of its room for lists is free.
pub(super) struct Pool {
    buffer: wgpu::Buffer,
    /// Counted from [`WHOLE_BYTES`] on.
    ranges: RefCell<FreeRanges>,
}

impl Pool {
    fn new(gpu: &Gpu, bytes: u64) -> Option<Rc<Self>> {
        let buffer = crate::gpu_health::try_create_buffer(
            &gpu.device,
            &wgpu::BufferDescriptor {
                label: Some("terrain facing indices"),
                size: WHOLE_BYTES + bytes,
                usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            },
        );
        match buffer {
            Ok(buffer) => {
                let whole = super::quad_indices_u16(MAX_U16_QUADS);
                gpu.write_buffer_staged(&buffer, 0, bytemuck::cast_slice(&whole));
                Some(Rc::new(Self {
                    buffer,
                    ranges: RefCell::new(FreeRanges::with_mode(bytes, true)),
                }))
            }
            Err(error) => {
                tracing::debug!(%error, bytes, "terrain: no room for the facing indices");
                None
            }
        }
    }

    fn is_unused(&self) -> bool {
        self.ranges.borrow().is_unused()
    }

    /// Where `len` bytes of lists are free from now on.
    fn allocate(&self, len: u64) -> Option<u64> {
        let offset = self.ranges.borrow_mut().allocate(len)?;
        Some(WHOLE_BYTES + offset)
    }

    fn release(&self, offset: u64, len: u64) {
        self.ranges.borrow_mut().release(offset - WHOLE_BYTES, len);
    }

    pub(super) fn buffer(&self) -> &wgpu::Buffer {
        &self.buffer
    }
}

/// A layer's own indices: room for all its quads, holding those that face `directions`.
struct List {
    pool: Rc<Pool>,
    offset: u64,
    len: u64,
    directions: u8,
    quads: u32,
}

impl List {
    fn draw(&self) -> Faces {
        Faces::Some {
            pool: Rc::clone(&self.pool),
            first_index: (self.offset / std::mem::size_of::<u16>() as u64) as u32,
            quads: self.quads,
        }
    }
}

impl Drop for List {
    fn drop(&mut self) {
        self.pool.release(self.offset, self.len);
    }
}

/// What one section layer knows about its faces.
pub(super) struct Facings {
    /// Each quad's direction, in the order of the vertices.
    of_quads: Box<[u8]>,
    /// All of them together.
    any: u8,
    list: Option<List>,
}

/// What to draw of a section layer.
pub(super) enum Faces {
    /// Every quad.
    All,
    /// Nothing faces the eye.
    None,
    /// The quads a list names.
    Some {
        pool: Rc<Pool>,
        first_index: u32,
        quads: u32,
    },
}

/// The renderer's part: what the eye sees of each section, and the indices.
pub(super) struct FaceSkip {
    on: bool,
    pool: Option<Rc<Pool>>,
    /// The next pool's size; a pool that couldn't be made leaves it at 0, and no more is asked for.
    next_pool_bytes: u64,
    /// By instance slot, as the frame's section offsets.
    directions: Vec<u8>,
    /// Moves whenever `directions` do, and while lists wait for their turn.
    version: u64,
    /// Quads this frame may still write.
    budget: usize,
    waiting: bool,
    scratch: Vec<u16>,
}

impl FaceSkip {
    pub(super) fn new(on: bool) -> Self {
        Self {
            on,
            pool: None,
            next_pool_bytes: FIRST_POOL_BYTES,
            directions: Vec::new(),
            version: 0,
            budget: 0,
            waiting: false,
            scratch: Vec::new(),
        }
    }

    /// Whether this graphics card gains by it: built-in graphics, and drawing without a graphics
    /// card. A card of its own works out the corners faster than the draws can be sent.
    pub(super) fn wanted(adapter: &wgpu::AdapterInfo) -> bool {
        match std::env::var_os(FACE_SKIP_ENV) {
            Some(value) => value == "1",
            None => matches!(
                adapter.device_type,
                wgpu::DeviceType::IntegratedGpu | wgpu::DeviceType::Cpu
            ),
        }
    }

    /// Takes effect for sections uploaded afterwards.
    pub(super) fn set_on(&mut self, on: bool) {
        self.on = on;
        self.version = self.version.wrapping_add(1);
    }

    /// Part of a draw plan's key.
    pub(super) fn version(&self) -> u64 {
        self.version
    }

    /// The directions of an uploaded layer's quads, or `None` for a layer that is always drawn
    /// whole.
    pub(super) fn facings(&self, quads: &Buffer) -> Option<Box<Facings>> {
        if !self.on || quads.is_empty() || quads.quad_count() > MAX_U16_QUADS as usize {
            return None;
        }
        let of_quads: Box<[u8]> = quads.vertices().chunks_exact(4).map(direction_of).collect();
        let any = of_quads.iter().fold(0, |any, direction| any | direction);
        (any != ALWAYS).then(|| {
            Box::new(Facings {
                of_quads,
                any,
                list: None,
            })
        })
    }

    /// Once per frame, before the draw plans: what the eye sees of each section in `offsets`.
    /// `whole` draws every face, for shader packs that move corners about.
    pub(super) fn begin_frame(&mut self, offsets: &[ChunkOffset], view_proj: &Mat4, whole: bool) {
        if !self.on {
            return;
        }
        // A world that needed a large buffer is gone: the next one starts small again.
        if self.pool.as_ref().is_some_and(|pool| {
            pool.buffer.size() > WHOLE_BYTES + FIRST_POOL_BYTES && pool.is_unused()
        }) {
            self.pool = None;
            self.next_pool_bytes = FIRST_POOL_BYTES;
        }
        let eye = if whole { None } else { eye_of(view_proj) };
        let mut changed = self.directions.len() != offsets.len();
        self.directions.resize(offsets.len(), ALL);
        for (known, offset) in self.directions.iter_mut().zip(offsets) {
            let [x, y, z, _] = offset.offset;
            let now = eye.map_or(ALL, |eye| directions_in_view(Vec3::new(x, y, z), eye));
            changed |= now != *known;
            *known = now;
        }
        if changed || self.waiting {
            self.version = self.version.wrapping_add(1);
        }
        self.waiting = false;
        self.budget = QUADS_PER_FRAME;
    }

    /// The buffer to draw a layer of `quads` quads whole from, from its first index on. `None` for
    /// the one all sections share.
    pub(super) fn whole(&self, quads: u32) -> Option<Rc<Pool>> {
        self.pool.clone().filter(|_| quads <= MAX_U16_QUADS)
    }

    /// What to draw of a layer of the section in instance slot `slot`, writing its list when that
    /// is due and this frame still has room for it.
    pub(super) fn faces(&mut self, gpu: &Gpu, facings: &mut Facings, slot: u32) -> Faces {
        let seen = self.directions.get(slot as usize).copied().unwrap_or(ALL);
        let wanted = seen & facings.any;
        if wanted == facings.any {
            return Faces::All;
        }
        if wanted == 0 {
            return Faces::None;
        }
        let current = |list: &List| {
            list.directions == wanted
                && self
                    .pool
                    .as_ref()
                    .is_some_and(|pool| Rc::ptr_eq(pool, &list.pool))
        };
        if !facings.list.as_ref().is_some_and(current) {
            self.write(gpu, facings, wanted);
        }
        match &facings.list {
            Some(list) if wanted & !list.directions == 0 => list.draw(),
            _ => Faces::All,
        }
    }

    /// Write the list of a layer's quads that face `wanted`.
    fn write(&mut self, gpu: &Gpu, facings: &mut Facings, wanted: u8) {
        if self.budget == 0 {
            self.waiting = true;
            return;
        }
        let len = facings.of_quads.len() as u64 * QUAD_BYTES;
        let here = |list: &List, pool: &Option<Rc<Pool>>| {
            pool.as_ref()
                .is_some_and(|pool| Rc::ptr_eq(pool, &list.pool))
        };
        if !facings
            .list
            .as_ref()
            .is_some_and(|list| here(list, &self.pool))
        {
            let Some((pool, offset)) = self.allocate(gpu, len) else {
                return;
            };
            facings.list = Some(List {
                pool,
                offset,
                len,
                directions: 0,
                quads: 0,
            });
        }
        let Some(list) = &mut facings.list else {
            return;
        };
        self.budget = self.budget.saturating_sub(facings.of_quads.len());
        self.scratch.clear();
        self.scratch.reserve(facings.of_quads.len() * 6);
        for (quad, direction) in facings.of_quads.iter().enumerate() {
            if direction & wanted != 0 {
                // Fits: a layer above `MAX_U16_QUADS` has no list.
                let first = (quad * 4) as u16;
                self.scratch.extend_from_slice(&[
                    first,
                    first + 1,
                    first + 2,
                    first,
                    first + 2,
                    first + 3,
                ]);
            }
        }
        list.directions = wanted;
        list.quads = (self.scratch.len() / 6) as u32;
        gpu.write_buffer_staged(
            &list.pool.buffer,
            list.offset,
            bytemuck::cast_slice(&self.scratch),
        );
    }

    fn allocate(&mut self, gpu: &Gpu, len: u64) -> Option<(Rc<Pool>, u64)> {
        if let Some(pool) = &self.pool {
            if let Some(offset) = pool.allocate(len) {
                return Some((Rc::clone(pool), offset));
            }
        }
        // Lists in the full pool stay good until their sections get one in the new pool.
        if self.next_pool_bytes == 0 || gpu.is_device_lost() {
            return None;
        }
        let bytes = self.next_pool_bytes.max(len);
        self.next_pool_bytes = if bytes < LARGEST_POOL_BYTES {
            (bytes * 2).min(LARGEST_POOL_BYTES)
        } else {
            0
        };
        let Some(pool) = Pool::new(gpu, bytes) else {
            self.next_pool_bytes = 0;
            return None;
        };
        let offset = pool.allocate(len);
        // Lists in an older pool move over from now on.
        self.waiting |= self.pool.replace(Rc::clone(&pool)).is_some();
        offset.map(|offset| (pool, offset))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terrain::vertex::TerrainVertex;

    fn quad(corners: [[f32; 3]; 4]) -> [TerrainVertex; 4] {
        corners.map(|pos| TerrainVertex::new(pos, [0.0; 2], [255; 4], [0; 4]))
    }

    /// The quad's normal by its winding, the way the GPU decides what is a front.
    fn normal(quad: &[TerrainVertex]) -> Vec3 {
        let [a, b, c] = [0, 1, 2].map(|i| Vec3::from(quad[i].pos));
        (b - a).cross(c - a)
    }

    fn splitmix(state: &mut u64) -> u64 {
        *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn unit(state: &mut u64) -> f32 {
        (splitmix(state) >> 40) as f32 / (1u32 << 24) as f32
    }

    /// A rectangle flat against `axis`, wound toward plus or minus.
    fn rectangle(
        axis: usize,
        plane: f32,
        low: [f32; 2],
        size: [f32; 2],
        plus: bool,
    ) -> [TerrainVertex; 4] {
        let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
        let corner = |du: f32, dv: f32| {
            let mut pos = [plane; 3];
            pos[u] = low[0] + du * size[0];
            pos[v] = low[1] + dv * size[1];
            pos
        };
        let mut corners = [
            corner(0.0, 0.0),
            corner(1.0, 0.0),
            corner(1.0, 1.0),
            corner(0.0, 1.0),
        ];
        if !plus {
            corners.reverse();
        }
        quad(corners)
    }

    #[test]
    fn a_quads_direction_is_the_one_its_winding_faces() {
        for axis in 0..3 {
            for plus in [true, false] {
                let q = rectangle(axis, 3.0, [2.0, 5.0], [1.0, 0.5], plus);
                let n = normal(&q);
                assert_eq!(n[axis] > 0.0, plus);
                let want = if plus { 1 } else { 2 } << (axis * 2);
                assert_eq!(direction_of(&q), want, "axis {axis}, plus {plus}");
                // From any corner on.
                for turn in 0..4 {
                    let mut turned = q;
                    turned.rotate_left(turn);
                    assert_eq!(direction_of(&turned), want);
                }
            }
        }
    }

    #[test]
    fn quads_without_a_plain_direction_are_always_drawn() {
        // A plant's diagonal, a sloped water top, a plane outside the section, and no area.
        let diagonal = quad([
            [0.1, 0.0, 0.1],
            [0.9, 0.0, 0.9],
            [0.9, 1.0, 0.9],
            [0.1, 1.0, 0.1],
        ]);
        let slope = quad([
            [0.0, 0.9, 0.0],
            [0.0, 0.9, 1.0],
            [1.0, 0.7, 1.0],
            [1.0, 0.7, 0.0],
        ]);
        let outside = rectangle(1, 16.25, [0.0, 0.0], [1.0, 1.0], true);
        let flat = rectangle(0, 4.0, [0.0, 0.0], [1.0, 0.0], true);
        // A bow tie: its two triangles face opposite ways.
        let bow = quad([
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [1.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
        ]);
        let nan = quad([[f32::NAN; 3]; 4]);
        for q in [diagonal, slope, outside, flat, bow, nan] {
            assert_eq!(direction_of(&q), ALWAYS, "{q:?}");
        }
    }

    /// Every direction left out belongs to faces that turn their back to the eye, by more than
    /// what the GPU's rounding can turn round.
    #[test]
    fn only_backs_are_left_out() {
        let mut state = 7;
        let mut left_out = 0;
        for _ in 0..200_000 {
            let far = [4.0, 40.0, 400.0][(splitmix(&mut state) % 3) as usize];
            let offset = Vec3::from([(); 3].map(|()| (unit(&mut state) - 0.5) * 2.0 * far));
            let eye = Vec3::from([(); 3].map(|()| (unit(&mut state) - 0.5) * 0.3));
            let axis = (splitmix(&mut state) % 3) as usize;
            let plus = splitmix(&mut state) & 1 == 0;
            let q = rectangle(
                axis,
                unit(&mut state) * 16.0,
                [unit(&mut state) * 15.0, unit(&mut state) * 15.0],
                [1.0, 1.0],
                plus,
            );
            let seen = directions_in_view(offset, eye);
            if seen & direction_of(&q) != 0 {
                continue;
            }
            left_out += 1;
            let n = normal(&q);
            for corner in &q {
                let away = eye - (Vec3::from(corner.pos) + offset);
                let behind = -away.dot(n) / n.length();
                let thin = behind * 100.0 / away.length_squared();
                assert!(
                    behind > 0.03 && thin > 1.0 / 256.0,
                    "{offset:?} {q:?} {behind} {thin}"
                );
            }
        }
        assert!(left_out > 50_000, "{left_out}");
    }

    #[test]
    fn a_far_section_shows_three_directions_and_the_eyes_own_all_six() {
        let eye = Vec3::ZERO;
        assert_eq!(directions_in_view(Vec3::splat(-8.0), eye), ALL);
        let far = directions_in_view(Vec3::new(40.0, -60.0, -70.0), eye);
        // Section toward +x, below, toward -z: shows its -x, +y and +z sides.
        assert_eq!(far, ALWAYS | 0b10 | 0b01 << 2 | 0b01 << 4);
        assert_eq!(directions_in_view(Vec3::splat(f32::NAN), eye), ALL);
        assert_eq!(directions_in_view(Vec3::splat(9000.0), eye), ALL);
    }

    /// Walking a straight line through a wide land changes the directions of some section on a few
    /// steps only: every change makes new draw plans.
    #[test]
    fn a_walk_changes_directions_rarely() {
        let at = |x: f32| -> Vec<u8> {
            let sections = (-12..=12).flat_map(|x| (-12..=12).map(move |z| (x, z)));
            sections
                .map(|(sx, sz)| {
                    let corner = Vec3::new(sx as f32, 3.0, sz as f32) * 16.0;
                    directions_in_view(corner - Vec3::new(x, 70.0, 5.0), Vec3::ZERO)
                })
                .collect()
        };
        let walk: Vec<_> = (0..1600).map(|step| at(step as f32 * 0.02)).collect();
        let changes = walk.windows(2).filter(|w| w[0] != w[1]).count();
        assert!((4..=40).contains(&changes), "{changes} in 1600 steps");
    }

    #[test]
    fn the_eye_is_found_behind_bobbing_and_none_in_a_flat_picture() {
        let mut camera = crate::Camera {
            yaw: 130.0,
            pitch: -35.0,
            fov: 91.0,
            far: 300.0,
            ..crate::Camera::default()
        };
        camera.update();
        assert!(eye_of(&camera.view_proj()).unwrap().length() < 1.0e-6);
        // The eye moved by `by` means the world moved the other way before it was turned.
        let by = Vec3::new(0.3, -0.05, 0.1);
        camera.view *= Mat4::from_translation(-by);
        let found = eye_of(&camera.view_proj()).unwrap();
        assert!((found - by).length() < 1.0e-5, "{found:?}");
        let flat = glam::camera::rh::proj::directx::orthographic(-1.0, 1.0, -1.0, 1.0, 0.0, 10.0);
        assert_eq!(eye_of(&flat), None);
        assert_eq!(eye_of(&Mat4::ZERO), None);
    }
}
