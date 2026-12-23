//! The ray-traced scene's light list: the light blocks around the eye, and which of them each cell
//! of a grid around the eye may sample.
//!
//! A child module of the ray-traced scene (`rt.rs`, declared there with `#[path]`).
//!
//! # Where it is built
//!
//! Sorting lights into the grid takes time for every light, and a server can place any number of
//! them. So only a short list (up to [`LIGHTS_AT_ONCE`] light blocks around the eye, some tens of
//! microseconds) is built by the frame that needs it: a torch lights the scene in the frame its
//! section arrives. A longer list is built by a worker thread from a snapshot, one list at a time;
//! sections share their light blocks with it, so a snapshot copies pointers. Until the new list is
//! there the old one stays in use as a whole (lights, cells and the grid corner they are relative
//! to), and no frame ever waits for the worker.
//!
//! # Limits
//!
//! At most [`MAX_LIGHTS`] lights are listed, the nearest to the eye, and at most [`MAX_PER_CELL`]
//! a cell, the strongest there. Which of several equally strong lights a cell lists depends only on
//! where they are, not on the eye, so moving about does not change the light at a place.

use std::cmp::Ordering;
use std::sync::mpsc::{self, TryRecvError};
use std::sync::Arc;

use mc_math::{ChunkSectionPos, DVec3};

use super::super::super::mesher::ChunkMesh;
use super::super::pack::material;
use super::new_storage;
use crate::Gpu;

/// The light grid's cell edge, in blocks.
pub const CELL: i32 = 8;
/// The light grid's size in cells (x, y, z): 256 x 128 x 256 blocks around the eye.
pub const GRID: [i32; 3] = [32, 16, 32];
/// The most lights one grid cell lists (the strongest at the cell).
pub const MAX_PER_CELL: usize = 24;
/// The most lights in the scene (the nearest to the eye).
pub const MAX_LIGHTS: usize = 16_384;
/// The most light blocks around the eye that are still sorted into the grid by the frame itself.
const LIGHTS_AT_ONCE: usize = 512;
/// Cells in the grid.
const CELLS: usize = (GRID[0] * GRID[1] * GRID[2]) as usize;
// `weakest` takes the scores eight at a time.
const _: () = assert!(MAX_PER_CELL.is_multiple_of(8));

/// One light for the shaders (`raytrace.wgsl`'s `Light`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GpuLight {
    /// Position relative to the light grid's minimum corner.
    pub pos: [f32; 3],
    /// Reach in blocks (the pack's range setting included).
    pub range: f32,
    /// Linear colour times brightness.
    pub color: [f32; 3],
    /// The emitter's radius (soft shadows).
    pub radius: f32,
}

/// A light block found in a section's mesh: section-local block and light kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LightSrc {
    local: [u8; 3],
    kind: u8,
}

/// A section's light blocks, shared with the worker.
pub(super) type SectionLights = Arc<[LightSrc]>;

/// Every section with light blocks.
pub(super) type LightSections = mc_core::FastMap<ChunkSectionPos, SectionLights>;

/// A light kind's colour (linear, unit-ish luminance), brightness, reach in blocks, the light's
/// height inside its block and the emitter's radius.
#[must_use]
pub fn light_profile(kind: u8) -> ([f32; 3], f32, f32, f32, f32) {
    use material::light_kind as k;
    match kind {
        k::TORCH => ([1.0, 0.56, 0.24], 1.0, 14.0, 0.62, 0.12),
        k::REDSTONE => ([1.0, 0.13, 0.06], 0.55, 7.0, 0.6, 0.1),
        k::GLOWSTONE => ([1.0, 0.78, 0.46], 1.3, 15.0, 0.5, 0.5),
        k::LAVA => ([1.0, 0.34, 0.07], 1.25, 15.0, 0.9, 0.6),
        k::FIRE => ([1.0, 0.46, 0.13], 1.2, 15.0, 0.4, 0.45),
        k::PUMPKIN => ([1.0, 0.58, 0.2], 1.05, 15.0, 0.5, 0.45),
        k::LAMP => ([1.0, 0.74, 0.46], 1.3, 15.0, 0.5, 0.5),
        k::SEA_LANTERN => ([0.55, 0.86, 1.0], 1.3, 15.0, 0.5, 0.5),
        k::BEACON => ([0.62, 0.9, 1.0], 1.6, 15.0, 0.5, 0.4),
        k::PORTAL => ([0.62, 0.2, 1.0], 0.95, 11.0, 0.5, 0.5),
        k::FURNACE => ([1.0, 0.5, 0.18], 0.7, 13.0, 0.45, 0.4),
        _ => ([1.0, 1.0, 1.0], 0.0, 1.0, 0.5, 0.5),
    }
}

/// The light blocks of one mesh, one per block (lava thinned to one in four, a 2 x 2 grid).
pub(super) fn scan_lights(mesh: &ChunkMesh) -> Vec<LightSrc> {
    let mut seen = [0u64; 64];
    let mut found = Vec::new();
    for (_, buf) in mesh.layers() {
        for q in 0..buf.quad_count() {
            let quad = buf.quad(q);
            if quad[0].light[2] & material::CODE != material::EMISSIVE {
                continue;
            }
            let kind = quad[0].light[3];
            if kind == 0 || kind > material::light_kind::MAX {
                continue;
            }
            let p = |i: usize| glam::Vec3::from(quad[i].pos);
            let centre = (p(0) + p(1) + p(2) + p(3)) * 0.25;
            // Visible faces wind counter-clockwise seen from outside: the normal points out, so
            // a step against it lands inside the block whose face this is.
            let normal = (p(1) - p(0)).cross(p(2) - p(0)).normalize_or_zero();
            let inside = centre - normal * 0.05;
            let cell = |v: f32| (v.floor() as i32).clamp(0, 15) as u8;
            let (x, y, z) = (cell(inside.x), cell(inside.y), cell(inside.z));
            if kind == material::light_kind::LAVA && (x % 2 != 0 || z % 2 != 0) {
                continue;
            }
            let index = usize::from(x) | usize::from(y) << 4 | usize::from(z) << 8;
            if seen[index / 64] & (1 << (index % 64)) != 0 {
                continue;
            }
            seen[index / 64] |= 1 << (index % 64);
            found.push(LightSrc {
                local: [x, y, z],
                kind,
            });
        }
    }
    found
}

/// What a grid was built for: it stands until one of these changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GridKey {
    /// The grid's minimum corner, in blocks.
    min: [i32; 3],
    /// Which state of the sections' light blocks.
    lights: u64,
    /// The range setting's bits.
    range: u32,
}

impl GridKey {
    fn around(eye: DVec3, lights: u64, range_scale: f32) -> GridKey {
        // Far outside any world the corner stays a block coordinate.
        let corner = |eye: f64, cells: i32| -> i32 {
            let cell = (eye / f64::from(CELL)).floor().clamp(-1e8, 1e8) as i32;
            (cell - cells / 2) * CELL
        };
        GridKey {
            min: [
                corner(eye.x, GRID[0]),
                corner(eye.y, GRID[1]),
                corner(eye.z, GRID[2]),
            ],
            lights,
            range: range_scale.to_bits(),
        }
    }
}

/// Everything a grid is built from.
struct GridJob {
    key: GridKey,
    eye: DVec3,
    range_scale: f32,
    /// The sections whose lights can reach the grid.
    sections: Vec<(ChunkSectionPos, SectionLights)>,
    /// Light blocks in them.
    count: usize,
}

impl GridJob {
    fn gather(all: &LightSections, key: GridKey, eye: DVec3, range_scale: f32) -> GridJob {
        let reach = f64::from(16.0 * range_scale);
        let near = |axis: usize, v: i32| {
            let (lo, hi) = (key.min[axis], key.min[axis] + GRID[axis] * CELL);
            f64::from(v + 16) + reach > f64::from(lo) && f64::from(v) - reach < f64::from(hi)
        };
        let mut sections = Vec::new();
        let mut count = 0;
        for (pos, list) in all {
            let o = pos.origin();
            if near(0, o.x) && near(1, o.y) && near(2, o.z) {
                count += list.len();
                sections.push((*pos, Arc::clone(list)));
            }
        }
        GridJob {
            key,
            eye,
            range_scale,
            sections,
            count,
        }
    }
}

/// A finished grid, as the shaders read it.
#[derive(Debug, Default)]
struct GridLists {
    key: Option<GridKey>,
    lights: Vec<GpuLight>,
    /// Per cell (x, then y, then z): `offset << 8 | count` into `indices`.
    cells: Vec<u32>,
    indices: Vec<u32>,
}

/// Sorts lights into grids; keeps its room from one grid to the next.
struct Builder {
    /// Lights listed so far, per cell.
    counts: Vec<u8>,
    /// Per cell: the weakest listed score once the cell is full, 0 before.
    floors: Vec<f32>,
    /// [`MAX_PER_CELL`] scores a cell, and the lights they belong to.
    scores: Vec<f32>,
    listed: Vec<u32>,
    /// Squared distances to the eye of the lights that compete for a place in the scene.
    distances: Vec<f32>,
}

/// The squared distance from a point to a box, and to the box's farthest corner.
fn box_distances(p: DVec3, min: [f64; 3], size: f64) -> (f64, f64) {
    let (mut near, mut far) = (0.0, 0.0);
    for (v, lo) in [p.x, p.y, p.z].into_iter().zip(min) {
        let hi = lo + size;
        near += (lo - v).max(v - hi).max(0.0).powi(2);
        far += (v - lo).abs().max((hi - v).abs()).powi(2);
    }
    (near, far)
}

/// A light block's position in the world.
fn light_position(section: ChunkSectionPos, light: LightSrc, height: f32) -> DVec3 {
    let o = section.origin();
    DVec3::new(
        f64::from(o.x) + f64::from(light.local[0]) + 0.5,
        f64::from(o.y) + f64::from(light.local[1]) + f64::from(height),
        f64::from(o.z) + f64::from(light.local[2]) + 0.5,
    )
}

/// The smallest of a full cell's scores.
fn weakest(scores: &[f32]) -> f32 {
    // Eight at a time: the compiler turns this into vector minimums.
    let mut lowest = [f32::INFINITY; 8];
    for eight in scores.chunks_exact(8) {
        for (low, &score) in lowest.iter_mut().zip(eight) {
            *low = if score < *low { score } else { *low };
        }
    }
    lowest.into_iter().fold(f32::INFINITY, f32::min)
}

impl Builder {
    fn new() -> Builder {
        Builder {
            counts: vec![0; CELLS],
            floors: vec![0.0; CELLS],
            scores: vec![0.0; CELLS * MAX_PER_CELL],
            listed: vec![0; CELLS * MAX_PER_CELL],
            distances: Vec::new(),
        }
    }

    /// The lights of `job` that are in the scene, in an order that does not depend on the eye.
    fn collect(&mut self, job: &mut GridJob, lights: &mut Vec<GpuLight>) {
        lights.clear();
        job.sections.sort_unstable_by_key(|(pos, _)| *pos);
        let distance = |pos: ChunkSectionPos, light: LightSrc| {
            let at = light_position(pos, light, light_profile(light.kind).3);
            ((at.x - job.eye.x).powi(2) + (at.y - job.eye.y).powi(2) + (at.z - job.eye.z).powi(2))
                as f32
        };
        // With too many lights, the nearest stay: those closer than `limit`, and as many of the
        // ones exactly there (`ties`) as still fit.
        let too_many = job.count > MAX_LIGHTS;
        let mut limit = f32::INFINITY;
        let mut ties = 0;
        if too_many {
            // Sections that are wholly closer than `cut` hold enough lights between them, so no
            // light beyond it stays: the sections past it need no look.
            let mut boxes: Vec<(f64, usize)> = Vec::with_capacity(job.sections.len());
            let bounds = |pos: ChunkSectionPos| {
                let o = pos.origin();
                box_distances(
                    job.eye,
                    [f64::from(o.x), f64::from(o.y), f64::from(o.z)],
                    16.0,
                )
            };
            for (pos, list) in &job.sections {
                boxes.push((bounds(*pos).1, list.len()));
            }
            boxes.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            let mut inside = 0;
            let mut cut = f64::INFINITY;
            for (far, count) in boxes {
                inside += count;
                if inside > MAX_LIGHTS {
                    cut = far;
                    break;
                }
            }
            job.sections.retain(|(pos, _)| bounds(*pos).0 <= cut);
            self.distances.clear();
            for (pos, list) in &job.sections {
                self.distances
                    .extend(list.iter().map(|&light| distance(*pos, light)));
            }
            let (closer, last, _) = self
                .distances
                .select_nth_unstable_by(MAX_LIGHTS - 1, f32::total_cmp);
            limit = *last;
            ties = 1 + closer
                .iter()
                .filter(|d| d.total_cmp(&limit).is_eq())
                .count();
        }
        for (pos, list) in &job.sections {
            for &light in list.iter() {
                let (color, intensity, range, height, radius) = light_profile(light.kind);
                if too_many {
                    match distance(*pos, light).total_cmp(&limit) {
                        Ordering::Greater => continue,
                        Ordering::Equal if ties == 0 => continue,
                        Ordering::Equal => ties -= 1,
                        Ordering::Less => {}
                    }
                }
                // Lava is thinned to one light per 2 x 2 blocks: each stands for four.
                let weight = if light.kind == material::light_kind::LAVA {
                    2.0
                } else {
                    1.0
                };
                let at = light_position(*pos, light, height);
                lights.push(GpuLight {
                    pos: [
                        (at.x - f64::from(job.key.min[0])) as f32,
                        (at.y - f64::from(job.key.min[1])) as f32,
                        (at.z - f64::from(job.key.min[2])) as f32,
                    ],
                    range: range * job.range_scale,
                    color: color.map(|c| c * intensity * weight),
                    radius,
                });
            }
        }
    }

    /// Build `job`'s grid into `out`.
    fn build(&mut self, mut job: GridJob, out: &mut GridLists) {
        self.collect(&mut job, &mut out.lights);
        out.key = Some(job.key);
        self.counts.fill(0);
        self.floors.fill(0.0);
        for (index, light) in out.lights.iter().enumerate() {
            self.place(index as u32, light);
        }
        out.cells.clear();
        out.indices.clear();
        for (cell, &count) in self.counts.iter().enumerate() {
            out.cells
                .push((out.indices.len() as u32) << 8 | u32::from(count));
            let first = cell * MAX_PER_CELL;
            out.indices
                .extend_from_slice(&self.listed[first..first + usize::from(count)]);
        }
    }

    /// List a light in every cell its reach touches where it is among the strongest.
    fn place(&mut self, index: u32, light: &GpuLight) {
        let edge = CELL as f32;
        // Per axis: the cells in reach, and how far each one's slab is from the light, squared.
        let mut cells = [(0usize, 0usize); 3];
        let mut apart = [[0.0f32; 32]; 3];
        for axis in 0..3 {
            let v = light.pos[axis];
            let first = (((v - light.range) / edge).floor() as i32).max(0);
            let last = (((v + light.range) / edge).floor() as i32).min(GRID[axis] - 1);
            if first > last {
                return;
            }
            cells[axis] = (first as usize, last as usize);
            for c in first..=last {
                let lo = c as f32 * edge;
                let hi = lo + edge;
                let d = if v < lo {
                    lo - v
                } else if v > hi {
                    v - hi
                } else {
                    0.0
                };
                apart[axis][c as usize] = d * d;
            }
        }
        let strength = light.color[0].max(light.color[1]).max(light.color[2]);
        let reach = light.range * light.range;
        let [(x0, x1), (y0, y1), (z0, z1)] = cells;
        for z in z0..=z1 {
            for y in y0..=y1 {
                if apart[1][y] + apart[2][z] > reach {
                    continue;
                }
                let row = GRID[0] as usize * (y + GRID[1] as usize * z);
                for x in x0..=x1 {
                    let d2 = apart[0][x] + apart[1][y] + apart[2][z];
                    let score = strength / (1.0 + d2);
                    if d2 <= reach && score > self.floors[row + x] {
                        self.list(row + x, score, index);
                    }
                }
            }
        }
    }

    /// Add a light to a cell, in place of its weakest when the cell is full.
    fn list(&mut self, cell: usize, score: f32, index: u32) {
        let first = cell * MAX_PER_CELL;
        let count = usize::from(self.counts[cell]);
        let scores = &mut self.scores[first..first + MAX_PER_CELL];
        let slot = if count < MAX_PER_CELL {
            self.counts[cell] += 1;
            count
        } else {
            let floor = self.floors[cell];
            scores.iter().position(|&s| s == floor).unwrap_or(0)
        };
        scores[slot] = score;
        self.listed[first + slot] = index;
        if count + 1 >= MAX_PER_CELL {
            self.floors[cell] = weakest(scores);
        }
    }
}

/// The thread that builds long lists. It ends when this is dropped.
struct Worker {
    /// The next grid to build, and old lists to build it in.
    jobs: mpsc::Sender<(GridJob, GridLists)>,
    done: mpsc::Receiver<GridLists>,
}

impl Worker {
    fn start() -> std::io::Result<Worker> {
        let (jobs, next) = mpsc::channel::<(GridJob, GridLists)>();
        let (finished, done) = mpsc::channel();
        std::thread::Builder::new()
            .name("rt lights".to_owned())
            .spawn(move || {
                let mut builder = Builder::new();
                while let Ok((job, mut lists)) = next.recv() {
                    builder.build(job, &mut lists);
                    if finished.send(lists).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Worker { jobs, done })
    }
}

/// The lists in use, and the ones on their way. Holds nothing of the GPU.
struct LightLists {
    /// The lists in use.
    current: GridLists,
    /// Builds the short lists on the frame's thread.
    builder: Builder,
    worker: Option<Worker>,
    /// What the worker builds now.
    building: Option<GridKey>,
    /// A newer list is in use than the one the worker builds: it is dropped when it comes.
    outdated: bool,
    /// The last list that was too long to build at once (no need to count it again).
    long: Option<GridKey>,
    /// Lists the worker is not using, to build the next in.
    spare: GridLists,
    /// Leave nothing to the worker: every frame has its own lights, whatever that costs it.
    at_once: bool,
}

impl LightLists {
    fn new() -> LightLists {
        LightLists {
            current: GridLists::default(),
            builder: Builder::new(),
            worker: None,
            building: None,
            outdated: false,
            long: None,
            spare: GridLists::default(),
            at_once: false,
        }
    }

    /// Keep the lists up to date with the light blocks around `eye` (`generation` names their
    /// state). True in the frames that change [`Self::current`].
    fn update(
        &mut self,
        sections: &LightSections,
        generation: u64,
        eye: DVec3,
        range_scale: f32,
    ) -> bool {
        let key = GridKey::around(eye, generation, range_scale);
        let building = self.building == Some(key) && !self.at_once;
        if building {
            // Back to what the worker is at: its list is the newest after all.
            self.outdated = false;
        }
        let mut changed = self.take_finished();
        let wanted = self.current.key != Some(key) && !building;
        let waiting = self.building.is_some() && self.long == Some(key) && !self.at_once;
        if wanted && !waiting {
            let job = GridJob::gather(sections, key, eye, range_scale);
            if self.at_once || job.count <= LIGHTS_AT_ONCE {
                self.builder.build(job, &mut self.current);
                self.outdated = self.building.is_some();
                changed = true;
            } else {
                self.long = Some(key);
                if self.building.is_none() {
                    changed |= self.hand_over(job);
                }
            }
        }
        changed
    }

    /// The worker's finished lists, if there are any. True when they are in use now.
    fn take_finished(&mut self) -> bool {
        let Some(worker) = &self.worker else {
            return false;
        };
        let lists = match worker.done.try_recv() {
            Ok(lists) => lists,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                // The thread is gone: the next long list starts another.
                self.worker = None;
                self.building = None;
                return false;
            }
        };
        self.building = None;
        if std::mem::take(&mut self.outdated) {
            self.spare = lists;
            return false;
        }
        self.spare = std::mem::replace(&mut self.current, lists);
        true
    }

    /// Give the worker a list to build. Without a worker (the system has no thread left) the list
    /// is built here and now: true then.
    fn hand_over(&mut self, job: GridJob) -> bool {
        if self.worker.is_none() {
            match Worker::start() {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => {
                    tracing::warn!(%error, "ray tracing: no thread for the light list");
                    self.builder.build(job, &mut self.current);
                    return true;
                }
            }
        }
        let key = job.key;
        let worker = self.worker.as_ref().expect("started above");
        if worker
            .jobs
            .send((job, std::mem::take(&mut self.spare)))
            .is_ok()
        {
            self.building = Some(key);
            self.outdated = false;
        }
        false
    }
}

/// The light grid the shaders sample.
pub(super) struct LightGrid {
    lists: LightLists,
    lights: wgpu::Buffer,
    lights_capacity: u32,
    cells: wgpu::Buffer,
    cell_lights: wgpu::Buffer,
    cell_lights_capacity: u32,
    /// How often other lists came into use.
    changes: u64,
}

impl LightGrid {
    pub(super) fn new(gpu: &Gpu) -> LightGrid {
        LightGrid {
            lists: LightLists::new(),
            lights: new_storage(gpu, "rt lights", 256 * 32),
            lights_capacity: 256,
            cells: new_storage(gpu, "rt light cells", CELLS as u64 * 4),
            cell_lights: new_storage(gpu, "rt cell lights", 4096 * 4),
            cell_lights_capacity: 4096,
            changes: 0,
        }
    }

    /// Bring the grid up to date for this frame. True when a buffer is a new object.
    pub(super) fn update(
        &mut self,
        gpu: &Gpu,
        sections: &LightSections,
        generation: u64,
        eye: DVec3,
        range_scale: f32,
    ) -> bool {
        if !self.lists.update(sections, generation, eye, range_scale) {
            return false;
        }
        self.changes += 1;
        let lists = &self.lists.current;
        let (lights, indices) = (lists.lights.len() as u32, lists.indices.len() as u32);
        let mut replaced = false;
        if lights > self.lights_capacity {
            self.lights_capacity = lights.next_power_of_two();
            self.lights = new_storage(gpu, "rt lights", u64::from(self.lights_capacity) * 32);
            replaced = true;
        }
        if indices > self.cell_lights_capacity {
            self.cell_lights_capacity = indices.next_power_of_two();
            let size = u64::from(self.cell_lights_capacity) * 4;
            self.cell_lights = new_storage(gpu, "rt cell lights", size);
            replaced = true;
        }
        // With the frame's other uploads: the frames before this one keep the grid they had.
        gpu.write_buffer_staged(&self.lights, 0, bytemuck::cast_slice(&lists.lights));
        gpu.write_buffer_staged(&self.cell_lights, 0, bytemuck::cast_slice(&lists.indices));
        gpu.write_buffer_staged(&self.cells, 0, bytemuck::cast_slice(&lists.cells));
        replaced
    }

    /// Whether [`Self::update`] builds every list within the frame, long ones too. `anew`: the
    /// next one in any case (which lights a crowded grid keeps depends on where the eye was when
    /// it was built).
    pub(super) fn set_at_once(&mut self, at_once: bool, anew: bool) {
        self.lists.at_once = at_once;
        if anew {
            self.lists.current.key = None;
        }
    }

    /// The grid's minimum corner, in blocks.
    pub(super) fn min(&self) -> [i32; 3] {
        self.lists.current.key.map_or([0; 3], |key| key.min)
    }

    /// Counts the lists that came into use: another number, other lights.
    pub(super) fn changes(&self) -> u64 {
        self.changes
    }

    /// Lights in the grid.
    pub(super) fn count(&self) -> u32 {
        self.lists.current.lights.len() as u32
    }

    pub(super) fn lights(&self) -> &wgpu::Buffer {
        &self.lights
    }

    pub(super) fn cells(&self) -> &wgpu::Buffer {
        &self.cells
    }

    pub(super) fn cell_lights(&self) -> &wgpu::Buffer {
        &self.cell_lights
    }
}

#[cfg(test)]
#[path = "rt_lights_tests.rs"]
mod tests;
