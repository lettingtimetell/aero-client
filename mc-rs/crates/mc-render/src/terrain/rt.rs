//! The ray-traced packs' scene: one bottom-level acceleration structure per resident section
//! layer, a top-level structure over all of them, and the light blocks around the eye.
//!
//! A child module of `terrain::phase` (declared there with `#[path]`, like `pack`), so it reads
//! that file's private section records and layer slices.
//!
//! # How it is kept
//!
//! * **Geometry.** Each section layer's vertices are copied on the GPU out of the terrain's own
//!   buffers into one storage buffer of this scene (`copy_buffer_to_buffer`, recorded in the
//!   frame encoder), and its structure is built from that copy: the terrain buffers are never
//!   bound or flagged for ray tracing, and the shaders fetch hit vertices from the same copy the
//!   structure was built from. A layer is copied and rebuilt exactly when its slice's serial
//!   changes (re-mesh, replace, page growth keeps it), and its range goes back when it leaves.
//! * **Budget.** New structures are built nearest first, at most [`BUILD_TRIANGLES`] triangles a
//!   frame; the top-level structure is rebuilt only in frames where its instance set changed.
//! * **Lights.** Uploads scan their meshes for light blocks (the mesher tags them with
//!   `material::EMISSIVE` while a ray-traced pack runs); the lights near the eye are sorted into
//!   a grid, which the shaders sample ([`lights`]).
//!
//! # Off costs nothing
//!
//! With no ray-traced pack running nothing here is allocated, and uploads skip the light scan
//! after one `Option` test and one `RefCell` borrow.

use mc_data::RenderLayer;
use mc_math::{ChunkSectionPos, DVec3};

use super::super::mesher::ChunkMesh;
use super::{layer_index, FreeRanges, TerrainRenderer, LAYER_COUNT, VERTEX_SIZE};
use crate::shaderpack::ShaderCore;
use crate::Gpu;

#[path = "rt_covers.rs"]
pub(crate) mod covers;
#[path = "rt_lights.rs"]
mod lights;

pub use lights::{light_profile, GpuLight, CELL, GRID, MAX_LIGHTS, MAX_PER_CELL};
use lights::{scan_lights, LightGrid, LightSections};

/// Instance mask of the solid layer.
pub const MASK_SOLID: u8 = 0x01;
/// Instance mask of the two alpha-tested layers (their hits are alpha tested in the shaders).
pub const MASK_CUTOUT: u8 = 0x02;
/// Instance mask of the translucent layer (water, stained glass, ice).
pub const MASK_TRANSLUCENT: u8 = 0x04;

/// The most triangles built into new structures in one frame (a chunk-loading frame stays
/// bounded; the scene fills in over a few frames, nearest first).
pub const BUILD_TRIANGLES: u64 = 600_000;
/// The most structures built in one frame.
pub const BUILD_ENTRIES: usize = 1536;
/// How far the eye may move from the scene origin before the origin follows it, in blocks.
const ORIGIN_FOLLOW: f64 = 256.0;
/// The vertex copy's first size.
const FIRST_VERTEX_BYTES: u64 = 32 << 20;

/// One instance's record for the shaders (`raytrace.wgsl`'s `instances`), indexed by the
/// instance's custom data.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct InstanceInfo {
    /// First vertex of the layer in the vertex copy.
    first_vertex: u32,
    /// Quads in the layer.
    quads: u32,
    /// Terrain layer index (0 solid, 1 cutout mipped, 2 cutout, 3 translucent).
    layer: u32,
    _pad: u32,
}

/// One section layer in the scene.
struct Entry {
    /// The slice serial it was copied from.
    serial: u64,
    /// Section origin (block coordinates).
    origin: [i32; 3],
    layer: usize,
    /// Byte range in the vertex copy.
    offset: u64,
    len: u64,
    quads: u32,
    size: wgpu::BlasTriangleGeometrySizeDescriptor,
    blas: wgpu::Blas,
    built: bool,
}

/// The GPU half, built the first frame a ray-traced pack runs.
struct Scene {
    vertices: wgpu::Buffer,
    ranges: FreeRanges,
    indices: wgpu::Buffer,
    index_quads: u32,
    entries: mc_core::FastMap<(ChunkSectionPos, usize), Entry>,
    /// Entries waiting for their build, nearest first after a sort.
    pending: Vec<(ChunkSectionPos, usize)>,
    pending_sorted: bool,
    tlas: wgpu::Tlas,
    tlas_capacity: u32,
    tlas_used: u32,
    tlas_built: bool,
    tlas_dirty: bool,
    instances: wgpu::Buffer,
    instances_capacity: u32,
    /// Block coordinates the scene's positions are relative to (a multiple of 16).
    origin: [i32; 3],
    /// The layer generations the entries were last synced with.
    synced: Option<[u64; LAYER_COUNT]>,
    grid: LightGrid,
    /// Bumped whenever a buffer or the structure the shaders bind is replaced.
    generation: u64,
    /// Bumped whenever the top-level structure is built anew.
    builds: u64,
    /// The stretch of frames the last one belonged to ([`ShaderCore::cut`]).
    cut: u32,
    /// The top-level structure lists its instances by position (see [`ShaderCore::set_video`]).
    ordered: bool,
}

/// The ray-traced scene a [`TerrainRenderer`] carries.
#[derive(Default)]
pub(super) struct RtState {
    scene: Option<Scene>,
    /// Light blocks per resident section, from the meshes uploaded while a ray-traced pack ran.
    lights: LightSections,
    /// Names the state of `lights`.
    lights_generation: u64,
    generation_base: u64,
    /// Bumped whenever the world goes ([`TerrainRenderer::remove_world_sections`]).
    world: u32,
}

/// What the ray-traced passes bind, borrowed from the terrain renderer for one frame.
pub struct RtResources<'a> {
    /// Changes whenever any buffer or structure below is a new object (rebuild bind groups).
    pub generation: u64,
    /// The top-level structure (built at least once).
    pub tlas: &'a wgpu::Tlas,
    /// The vertex copy (`array<u32>`, 7 words a vertex).
    pub vertices: &'a wgpu::Buffer,
    /// [`InstanceInfo`] per instance.
    pub instances: &'a wgpu::Buffer,
    /// [`GpuLight`]s.
    pub lights: &'a wgpu::Buffer,
    /// Per grid cell: `offset << 8 | count` into `cell_lights`.
    pub cells: &'a wgpu::Buffer,
    /// Light indices, per cell.
    pub cell_lights: &'a wgpu::Buffer,
    /// The block atlas.
    pub atlas: &'a wgpu::Texture,
    /// The atlas mip levels.
    pub atlas_mips: u32,
    /// The scene origin (positions are relative to it).
    pub origin: DVec3,
    /// The light grid's minimum corner relative to the origin.
    pub grid_min: [f32; 3],
    /// Lights in `lights`.
    pub light_count: u32,
    /// Instances in the structure.
    pub instance_count: u32,
    /// Changes with the world: what was lit under another number is not there any more.
    pub world: u32,
    /// Changes whenever the blocks or the lights that the rays find changed.
    pub revision: u64,
}

/// The quad index pattern (`0,1,2, 0,2,3` per quad) for `quads` quads, as `u32`.
fn quad_index_bytes(quads: u32) -> Vec<u8> {
    bytemuck::cast_slice(&super::quad_indices(quads)).to_vec()
}

fn new_vertices(gpu: &Gpu, size: u64) -> wgpu::Buffer {
    gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("rt vertex copy"),
        size,
        usage: wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::BLAS_INPUT
            | wgpu::BufferUsages::COPY_DST
            | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    })
}

fn new_storage(gpu: &Gpu, label: &str, size: u64) -> wgpu::Buffer {
    gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: size.max(16),
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn new_tlas(gpu: &Gpu, capacity: u32) -> wgpu::Tlas {
    gpu.device.create_tlas(&wgpu::CreateTlasDescriptor {
        label: Some("rt scene"),
        max_instances: capacity,
        flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
        update_mode: wgpu::AccelerationStructureUpdateMode::Build,
    })
}

fn new_indices(gpu: &Gpu, quads: u32) -> wgpu::Buffer {
    use wgpu::util::DeviceExt;
    gpu.device
        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rt quad indices"),
            contents: &quad_index_bytes(quads),
            usage: wgpu::BufferUsages::BLAS_INPUT | wgpu::BufferUsages::INDEX,
        })
}

impl Scene {
    fn new(gpu: &Gpu, generation: u64) -> Scene {
        Scene {
            vertices: new_vertices(gpu, FIRST_VERTEX_BYTES),
            ranges: FreeRanges::with_mode(FIRST_VERTEX_BYTES, true),
            indices: new_indices(gpu, 4096),
            index_quads: 4096,
            entries: mc_core::FastMap::default(),
            pending: Vec::new(),
            pending_sorted: true,
            tlas: new_tlas(gpu, 1024),
            tlas_capacity: 1024,
            tlas_used: 0,
            tlas_built: false,
            tlas_dirty: true,
            instances: new_storage(gpu, "rt instances", 1024 * 16),
            instances_capacity: 1024,
            origin: [0; 3],
            synced: None,
            grid: LightGrid::new(gpu),
            generation,
            builds: 0,
            cut: 0,
            ordered: false,
        }
    }

    /// Room for `len` more bytes of vertices: grows the copy (one GPU copy, recorded before the
    /// frame's other copies) when the free list has none. `None` past the device's limits.
    fn allocate(&mut self, gpu: &Gpu, enc: &mut wgpu::CommandEncoder, len: u64) -> Option<u64> {
        if let Some(offset) = self.ranges.allocate(len) {
            return Some(offset);
        }
        let limits = gpu.device.limits();
        let limit = limits
            .max_buffer_size
            .min(limits.max_storage_buffer_binding_size);
        let current = self.ranges.capacity;
        let target = current
            .saturating_mul(2)
            .max(current.saturating_add(len))
            .min(limit);
        // Whole vertices only (the structure reads the copy by vertex index).
        let target = target / (VERTEX_SIZE as u64 * 4) * (VERTEX_SIZE as u64 * 4);
        if target <= current {
            return None;
        }
        let scope = gpu.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let grown = new_vertices(gpu, target);
        if pollster::block_on(scope.pop()).is_some() {
            return None;
        }
        enc.copy_buffer_to_buffer(&self.vertices, 0, &grown, 0, current);
        self.vertices = grown;
        self.ranges.grow(target);
        self.generation += 1;
        self.ranges.allocate(len)
    }

    /// Build every structure again, nearest first. Which of two touching triangles a ray meets is
    /// up to them, and they come out a little different with what else is built in the same frame:
    /// so far, whatever the world brought in then. A video starts with ones that are always the
    /// same.
    fn build_again(&mut self) {
        self.pending.clear();
        for (key, entry) in &mut self.entries {
            entry.built = false;
            self.pending.push(*key);
        }
        self.pending_sorted = false;
        self.tlas_dirty = true;
    }

    fn remove(&mut self, key: (ChunkSectionPos, usize)) {
        if let Some(entry) = self.entries.remove(&key) {
            self.ranges.release(entry.offset, entry.len);
            if entry.built {
                self.tlas_dirty = true;
            }
        }
    }
}

impl TerrainRenderer {
    /// Whether uploads scan for light blocks: a ray-traced pack is switched on.
    fn rt_wanted(&self) -> bool {
        self.pack
            .core
            .as_ref()
            .is_some_and(|core| core.ray_tracing().is_some())
    }

    /// Record the light blocks of a mesh about to become resident (ray-traced packs only).
    pub(super) fn rt_scan_lights(&mut self, mesh: &ChunkMesh) {
        if !self.rt_wanted() {
            return;
        }
        let found = scan_lights(mesh);
        if found.is_empty() {
            self.rt_forget_lights(mesh.pos);
            return;
        }
        let old = self.rt.lights.get(&mesh.pos);
        if old.is_none_or(|old| **old != *found) {
            self.rt.lights.insert(mesh.pos, found.into());
            self.rt.lights_generation = self.rt.lights_generation.wrapping_add(1);
        }
    }

    /// A section is no longer resident: its lights go out with it.
    pub(super) fn rt_forget_lights(&mut self, pos: ChunkSectionPos) {
        if !self.rt.lights.is_empty() && self.rt.lights.remove(&pos).is_some() {
            self.rt.lights_generation = self.rt.lights_generation.wrapping_add(1);
        }
    }

    /// No section is resident any more.
    pub(super) fn rt_forget_all_lights(&mut self) {
        if !self.rt.lights.is_empty() {
            self.rt.lights.clear();
            self.rt.lights_generation = self.rt.lights_generation.wrapping_add(1);
        }
    }

    /// The world goes, with all its sections ([`RtResources::world`]).
    pub(super) fn rt_world_goes(&mut self) {
        self.rt.world = self.rt.world.wrapping_add(1);
    }

    /// Whether the scene holds GPU resources, or light lists no switched-on pack wants.
    #[must_use]
    pub fn rt_allocated(&self) -> bool {
        self.rt.scene.is_some() || (!self.rt.lights.is_empty() && !self.rt_wanted())
    }

    /// Drop the scene, and the light lists once no ray-traced pack is switched on. While one is
    /// (but does not render: no world, MSAA) the lists stay, since they are only gathered when a
    /// section is meshed.
    pub fn rt_release(&mut self) {
        if let Some(scene) = self.rt.scene.take() {
            self.rt.generation_base = scene.generation + 1;
        }
        if !self.rt_wanted() {
            self.rt_forget_all_lights();
        }
    }

    /// Whether the rays find everything that is resident: no section waits for its structure.
    /// (Nothing does without a scene: no ray-traced pack runs, or it has not begun.)
    #[must_use]
    pub fn rt_complete(&self) -> bool {
        let scene = self.rt.scene.as_ref();
        scene.is_none_or(|scene| scene.tlas_built && scene.pending.is_empty())
    }

    /// `(structures, built, instances, lights)` (tests and the debug screen).
    #[must_use]
    pub fn rt_stats(&self) -> (usize, usize, u32, u32) {
        self.rt.scene.as_ref().map_or((0, 0, 0, 0), |scene| {
            (
                scene.entries.len(),
                scene.entries.values().filter(|e| e.built).count(),
                scene.tlas_used,
                scene.grid.count(),
            )
        })
    }

    /// Bring the ray-traced scene up to date for this frame: copy and build the structures of
    /// new or changed section layers (within the frame's budget), rebuild the top-level
    /// structure when its instances changed, and the light grid when the eye moved a cell or the
    /// lights changed. Called by `shaderpack::raytrace`'s scene phase before the terrain draws.
    /// With no ray-traced pack running it frees everything.
    pub fn record_rt_scene(
        &mut self,
        gpu: &Gpu,
        enc: &mut wgpu::CommandEncoder,
        core: &ShaderCore,
    ) {
        let settings = match core.coming_ray_tracing() {
            Some(settings) if gpu.supports_ray_tracing() => settings,
            _ => {
                if self.rt_allocated() {
                    self.rt_release();
                }
                return;
            }
        };
        let eye = core.frame().eye;
        let base = self.rt.generation_base;
        let scene = self.rt.scene.get_or_insert_with(|| Scene::new(gpu, base));

        // After a cut nothing of the frames before counts: the origin goes to the eye and the
        // light lists are built for it, within the frame.
        let cut = std::mem::replace(&mut scene.cut, core.cut()) != scene.cut;
        let exact = core.video().is_some();
        scene.tlas_dirty |= exact && !scene.ordered;
        if exact && cut {
            scene.build_again();
        }
        scene.grid.set_at_once(exact || cut, cut);

        // The origin follows the eye in big steps (positions stay exact in f32).
        let snap = |v: f64| ((v / 16.0).floor() as i32) * 16;
        let wanted = [snap(eye.x), snap(eye.y), snap(eye.z)];
        let eye_axes = [eye.x, eye.y, eye.z];
        let far = (0..3).any(|i| (f64::from(scene.origin[i]) - eye_axes[i]).abs() > ORIGIN_FOLLOW);
        if (far || cut || !scene.tlas_built) && scene.origin != wanted {
            scene.origin = wanted;
            scene.tlas_dirty = true;
        }

        // Entries follow the resident slices whenever a layer's geometry changed.
        if scene.synced != Some(self.layer_generations) {
            scene.synced = Some(self.layer_generations);
            let mut seen: mc_core::FastSet<(ChunkSectionPos, usize)> = mc_core::FastSet::default();
            seen.reserve(scene.entries.len());
            for (pos, chunk) in &self.chunks {
                for (li, slot) in chunk.layers.iter().enumerate() {
                    let Some(slice) = slot else {
                        continue;
                    };
                    if slice.stride != VERTEX_SIZE as u64 || slice.quads == 0 {
                        continue;
                    }
                    let key = (*pos, li);
                    if scene
                        .entries
                        .get(&key)
                        .is_some_and(|entry| entry.serial == slice.serial)
                    {
                        seen.insert(key);
                        continue;
                    }
                    scene.remove(key);
                    let Some(offset) = scene.allocate(gpu, enc, slice.len) else {
                        continue;
                    };
                    enc.copy_buffer_to_buffer(
                        &slice.buffer,
                        slice.offset,
                        &scene.vertices,
                        offset,
                        slice.len,
                    );
                    if slice.quads > scene.index_quads {
                        scene.index_quads = slice.quads.next_power_of_two();
                        scene.indices = new_indices(gpu, scene.index_quads);
                    }
                    let flags = if li == layer_index(RenderLayer::CutoutMipped)
                        || li == layer_index(RenderLayer::Cutout)
                    {
                        // Alpha tested in the shaders' candidate loop.
                        wgpu::AccelerationStructureGeometryFlags::empty()
                    } else {
                        wgpu::AccelerationStructureGeometryFlags::OPAQUE
                    };
                    let size = wgpu::BlasTriangleGeometrySizeDescriptor {
                        vertex_format: wgpu::VertexFormat::Float32x3,
                        vertex_count: slice.quads * 4,
                        index_format: Some(wgpu::IndexFormat::Uint32),
                        index_count: Some(slice.quads * 6),
                        flags,
                    };
                    let blas = gpu.device.create_blas(
                        &wgpu::CreateBlasDescriptor {
                            label: None,
                            flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
                            update_mode: wgpu::AccelerationStructureUpdateMode::Build,
                        },
                        wgpu::BlasGeometrySizeDescriptors::Triangles {
                            descriptors: vec![size.clone()],
                        },
                    );
                    let o = pos.origin();
                    scene.entries.insert(
                        key,
                        Entry {
                            serial: slice.serial,
                            origin: [o.x, o.y, o.z],
                            layer: li,
                            offset,
                            len: slice.len,
                            quads: slice.quads,
                            size,
                            blas,
                            built: false,
                        },
                    );
                    scene.pending.push(key);
                    scene.pending_sorted = false;
                    seen.insert(key);
                }
            }
            let gone: Vec<(ChunkSectionPos, usize)> = scene
                .entries
                .keys()
                .filter(|key| !seen.contains(key))
                .copied()
                .collect();
            for key in gone {
                scene.remove(key);
            }
        }

        // This frame's builds: nearest first, within the budget.
        scene
            .pending
            .retain(|key| scene.entries.get(key).is_some_and(|e| !e.built));
        if !scene.pending_sorted {
            let dist = |key: &(ChunkSectionPos, usize)| {
                let o = key.0.origin();
                let d = DVec3::new(
                    f64::from(o.x) + 8.0 - eye.x,
                    f64::from(o.y) + 8.0 - eye.y,
                    f64::from(o.z) + 8.0 - eye.z,
                );
                // Farthest first in the vector: builds pop from the end.
                (std::cmp::Reverse((d.length_squared() * 16.0) as u64), *key)
            };
            scene.pending.sort_unstable_by_key(dist);
            scene.pending_sorted = true;
        }
        let mut building: Vec<(ChunkSectionPos, usize)> = Vec::new();
        let mut triangles = 0u64;
        while let Some(&key) = scene.pending.last() {
            let Some(entry) = scene.entries.get_mut(&key).filter(|e| !e.built) else {
                // Gone, or a second listing of one already taken.
                scene.pending.pop();
                continue;
            };
            let quads = u64::from(entry.quads);
            if !building.is_empty()
                && (triangles + quads * 2 > BUILD_TRIANGLES || building.len() >= BUILD_ENTRIES)
            {
                break;
            }
            // Built in this frame's call below, before the top-level structure that lists it.
            entry.built = true;
            scene.pending.pop();
            triangles += quads * 2;
            building.push(key);
        }

        if !building.is_empty() || scene.tlas_dirty || !scene.tlas_built {
            // The instance list: every built entry, the ones built now included.
            let count = scene.entries.values().filter(|e| e.built).count() as u32;
            if count > scene.tlas_capacity {
                scene.tlas_capacity = count.next_power_of_two().max(1024);
                scene.tlas = new_tlas(gpu, scene.tlas_capacity);
                scene.tlas_used = 0;
                scene.generation += 1;
            }
            if count > scene.instances_capacity {
                scene.instances_capacity = count.next_power_of_two().max(1024);
                scene.instances = new_storage(
                    gpu,
                    "rt instances",
                    u64::from(scene.instances_capacity) * 16,
                );
                scene.generation += 1;
            }
            let mut infos: Vec<InstanceInfo> = Vec::with_capacity(count as usize);
            let origin = scene.origin;
            let mut index = 0usize;
            let mut listed: Vec<_> = scene.entries.iter().filter(|(_, e)| e.built).collect();
            if exact {
                // Two surfaces in one place: which one a ray meets is up to their order.
                listed.sort_unstable_by_key(|(key, _)| **key);
            }
            scene.ordered = exact;
            for (_, entry) in listed {
                let t = [
                    (entry.origin[0] - origin[0]) as f32,
                    (entry.origin[1] - origin[1]) as f32,
                    (entry.origin[2] - origin[2]) as f32,
                ];
                let transform = [
                    1.0, 0.0, 0.0, t[0], //
                    0.0, 1.0, 0.0, t[1], //
                    0.0, 0.0, 1.0, t[2],
                ];
                let mask = match entry.layer {
                    0 => MASK_SOLID,
                    3 => MASK_TRANSLUCENT,
                    _ => MASK_CUTOUT,
                };
                scene.tlas[index] = Some(wgpu::TlasInstance::new(
                    &entry.blas,
                    transform,
                    index as u32,
                    mask,
                ));
                infos.push(InstanceInfo {
                    first_vertex: (entry.offset / VERTEX_SIZE as u64) as u32,
                    quads: entry.quads,
                    layer: entry.layer as u32,
                    _pad: 0,
                });
                index += 1;
            }
            for slot in index..scene.tlas_used as usize {
                scene.tlas[slot] = None;
            }
            scene.tlas_used = index as u32;
            if !infos.is_empty() {
                gpu.queue
                    .write_buffer(&scene.instances, 0, bytemuck::cast_slice(&infos));
            }
            let entries = &scene.entries;
            let vertices = &scene.vertices;
            let indices = &scene.indices;
            let builds: Vec<wgpu::BlasBuildEntry<'_>> = building
                .iter()
                .filter_map(|key| entries.get(key))
                .map(|entry| wgpu::BlasBuildEntry {
                    blas: &entry.blas,
                    geometry: wgpu::BlasGeometries::TriangleGeometries(vec![
                        wgpu::BlasTriangleGeometry {
                            size: &entry.size,
                            vertex_buffer: vertices,
                            first_vertex: (entry.offset / VERTEX_SIZE as u64) as u32,
                            vertex_stride: VERTEX_SIZE as u64,
                            index_buffer: Some(indices),
                            first_index: Some(0),
                            transform_buffer: None,
                            transform_buffer_offset: None,
                        },
                    ]),
                })
                .collect();
            enc.build_acceleration_structures(builds.iter(), std::iter::once(&scene.tlas));
            drop(builds);
            scene.tlas_built = true;
            scene.tlas_dirty = false;
            scene.builds += 1;
        }

        // The light grid.
        let lights = &self.rt.lights;
        if scene.grid.update(
            gpu,
            lights,
            self.rt.lights_generation,
            eye,
            settings.light_range,
        ) {
            scene.generation += 1;
        }
    }

    /// What the ray-traced passes bind this frame, once the top-level structure was built.
    #[must_use]
    pub fn rt_resources(&self) -> Option<RtResources<'_>> {
        let scene = self.rt.scene.as_ref()?;
        if !scene.tlas_built {
            return None;
        }
        let origin = DVec3::new(
            f64::from(scene.origin[0]),
            f64::from(scene.origin[1]),
            f64::from(scene.origin[2]),
        );
        let grid_min = scene.grid.min();
        Some(RtResources {
            generation: scene.generation,
            tlas: &scene.tlas,
            vertices: &scene.vertices,
            instances: &scene.instances,
            lights: scene.grid.lights(),
            cells: scene.grid.cells(),
            cell_lights: scene.grid.cell_lights(),
            atlas: &self.atlas_texture,
            atlas_mips: self.atlas_mip_level_count,
            origin,
            grid_min: [0, 1, 2].map(|axis| (grid_min[axis] - scene.origin[axis]) as f32),
            light_count: scene.grid.count(),
            instance_count: scene.tlas_used,
            world: self.rt.world,
            revision: scene.builds + scene.grid.changes(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gpu_records_have_the_shader_layout() {
        assert_eq!(std::mem::size_of::<InstanceInfo>(), 16);
        assert_eq!(std::mem::size_of::<GpuLight>(), 32);
        assert_eq!(VERTEX_SIZE % 4, 0, "the shaders read vertices as u32 words");
    }
}
