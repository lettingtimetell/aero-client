//! Completed meshes waiting for their render-thread upload.
//!
//! A child module of `terrain::phase` (declared there with `#[path]`, like `pack`).

use std::collections::VecDeque;
use std::time::Instant;

use mc_math::ChunkSectionPos;

use super::super::jobs::{MeshRevision, MeshTaskResult};
use super::super::mesher::ChunkMesh;
use super::UploadTaskDeadline;

/// Completed CPU meshes waiting for their render-thread upload.
///
/// Java keeps these as `ListenableFutureTask`s in `ChunkRenderDispatcher.queueChunkUploads`.
/// A deadline only postpones running a task; it does not turn a completed task back into a
/// `RenderChunk` rebuild. Keeping the whole [`ChunkMesh`] here is the renderer-side equivalent.
///
/// The queue also owns the small amount of cancellation that matters at this seam. A newer
/// result for the same section supersedes an older retained result, just as
/// `RenderChunk.makeCompileTaskChunk` finishes the old compile task before installing a new one.
///
/// A cancelled task leaves a gap where it stood, so cancelling one costs the same however many
/// are waiting (arriving in another dimension re-meshes hundreds of sections while thousands
/// wait). Gaps go when they reach the front, or all together once they outnumber the tasks.
#[derive(Debug, Default)]
pub(super) struct ReadyMeshQueue {
    /// The tasks in dispatcher order, `None` where one was cancelled. Neither end is a gap.
    tasks: VecDeque<Option<ChunkMesh>>,
    /// The number of the first entry of `tasks`; the entries behind it count on from there.
    first: u64,
    /// Every section with a task.
    waiting: mc_core::FastMap<ChunkSectionPos, Waiting>,
}

/// Where a section's task stands in [`ReadyMeshQueue::tasks`].
#[derive(Debug, Clone, Copy)]
struct Waiting {
    /// Lifecycle revision of the retained task. Kept beside the frozen `ChunkMesh` payload.
    revision: MeshRevision,
    number: u64,
}

/// Gaps the queue may hold beyond as many as it has tasks, before it closes them.
const SPARE_GAPS: usize = 64;

#[derive(Debug)]
pub(super) struct ReadyMeshTask {
    pub(super) mesh: ChunkMesh,
    pub(super) revision: MeshRevision,
}

impl ReadyMeshQueue {
    /// Number of completed mesh tasks retained for a later render-thread upload.
    #[must_use]
    pub(super) fn len(&self) -> usize {
        self.waiting.len()
    }

    #[must_use]
    pub(super) fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    /// Whether a task for `pos` waits.
    #[must_use]
    pub(super) fn contains(&self, pos: ChunkSectionPos) -> bool {
        self.waiting.contains_key(&pos)
    }

    /// Append a completed mesh, cancelling any older task for that section first. One of an older
    /// revision than the section's present task is dropped.
    pub(super) fn push_latest_revisioned(&mut self, result: MeshTaskResult) {
        let pos = result.pos();
        if let Some(current) = self.waiting.get(&pos) {
            if result.revision() < current.revision {
                return;
            }
        }
        self.cancel(pos);
        let revision = result.revision();
        self.push_back(result.into_mesh(), revision);
    }

    /// Append a completed mesh, cancelling any older task for that section first.
    #[cfg(test)]
    pub(super) fn push_latest(&mut self, mesh: ChunkMesh) {
        self.cancel(mesh.pos);
        self.push_back(mesh, 0);
    }

    fn push_back(&mut self, mesh: ChunkMesh, revision: MeshRevision) {
        let number = self.first.wrapping_add(self.tasks.len() as u64);
        self.waiting.insert(mesh.pos, Waiting { revision, number });
        self.tasks.push_back(Some(mesh));
    }

    /// Cancel a completed task for `pos`, returning whether one was present.
    pub(super) fn cancel(&mut self, pos: ChunkSectionPos) -> bool {
        let Some(task) = self.waiting.remove(&pos) else {
            return false;
        };
        let index = task.number.wrapping_sub(self.first) as usize;
        self.tasks[index] = None;
        self.trim();
        let gaps = self.tasks.len() - self.waiting.len();
        if gaps > self.waiting.len() + SPARE_GAPS {
            self.tasks.retain(Option::is_some);
            for (index, mesh) in self.tasks.iter().flatten().enumerate() {
                if let Some(task) = self.waiting.get_mut(&mesh.pos) {
                    task.number = self.first.wrapping_add(index as u64);
                }
            }
        }
        true
    }

    /// Drop the gaps at both ends.
    fn trim(&mut self) {
        while let Some(None) = self.tasks.front() {
            self.tasks.pop_front();
            self.first = self.first.wrapping_add(1);
        }
        while let Some(None) = self.tasks.back() {
            self.tasks.pop_back();
        }
    }

    /// Poll the next task if Java's post-task deadline gate permits it.
    ///
    /// The caller marks the task complete with [`UploadTaskDeadline::complete_task`] only after
    /// the actual upload has run. If the gate rejects the task, it stays at the front so the
    /// completed mesh remains the first task on the next frame.
    #[cfg(test)]
    pub(super) fn pop_if_permitted(&mut self, deadline: &UploadTaskDeadline) -> Option<ChunkMesh> {
        let task = self.pop_task_if_permitted(deadline)?;
        Some(task.mesh)
    }

    pub(super) fn pop_task_if_permitted(
        &mut self,
        deadline: &UploadTaskDeadline,
    ) -> Option<ReadyMeshTask> {
        if self.is_empty() || !deadline.permits_next(Instant::now()) {
            return None;
        }
        // The first entry is a task: `trim` ran after the last cancel.
        let mesh = self.tasks.pop_front()??;
        self.first = self.first.wrapping_add(1);
        let revision = self.waiting.remove(&mesh.pos).map_or(0, |t| t.revision);
        self.trim();
        Some(ReadyMeshTask { mesh, revision })
    }

    /// Put a polled task back: it is the first again.
    pub(super) fn put_back(&mut self, task: ReadyMeshTask) {
        self.first = self.first.wrapping_sub(1);
        self.waiting.insert(
            task.mesh.pos,
            Waiting {
                revision: task.revision,
                number: self.first,
            },
        );
        self.tasks.push_front(Some(task.mesh));
    }

    /// Section origins still waiting for upload, in dispatcher queue order.
    pub(super) fn positions(&self) -> Vec<ChunkSectionPos> {
        self.tasks.iter().flatten().map(|task| task.pos).collect()
    }

    #[cfg(test)]
    pub(super) fn front(&self) -> Option<&ChunkMesh> {
        self.tasks.front()?.as_ref()
    }

    /// Every waiting section's number names its own task, neither end is a gap, and the gaps stay
    /// bounded.
    #[cfg(test)]
    pub(super) fn check(&self) {
        assert_eq!(self.tasks.iter().flatten().count(), self.waiting.len());
        for (pos, task) in &self.waiting {
            let index = task.number.wrapping_sub(self.first) as usize;
            assert_eq!(self.tasks[index].as_ref().map(|m| m.pos), Some(*pos));
        }
        assert!(!matches!(self.tasks.front(), Some(None)));
        assert!(!matches!(self.tasks.back(), Some(None)));
        assert!(self.tasks.len() <= 2 * self.waiting.len() + SPARE_GAPS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terrain::vertex::TerrainVertex;

    /// The same queue without gaps: a cancel closes up the whole queue at once.
    #[derive(Default)]
    struct Plain {
        tasks: VecDeque<ChunkMesh>,
        revisions: mc_core::FastMap<ChunkSectionPos, MeshRevision>,
    }

    impl Plain {
        fn push_latest_revisioned(&mut self, result: MeshTaskResult) {
            let pos = result.pos();
            if let Some(&current) = self.revisions.get(&pos) {
                if result.revision() < current {
                    return;
                }
            }
            self.cancel(pos);
            self.revisions.insert(pos, result.revision());
            self.tasks.push_back(result.into_mesh());
        }

        fn cancel(&mut self, pos: ChunkSectionPos) -> bool {
            if !self.revisions.contains_key(&pos) {
                return false;
            }
            let mut cancelled = false;
            self.tasks.retain(|task| {
                let keep = task.pos != pos;
                cancelled |= !keep;
                keep
            });
            self.revisions.remove(&pos);
            cancelled
        }

        fn pop_task_if_permitted(
            &mut self,
            deadline: &UploadTaskDeadline,
        ) -> Option<ReadyMeshTask> {
            let mesh = self.tasks.pop_front()?;
            let revision = self.revisions.remove(&mesh.pos).unwrap_or(0);
            if deadline.permits_next(Instant::now()) {
                Some(ReadyMeshTask { mesh, revision })
            } else {
                self.put_back(ReadyMeshTask { mesh, revision });
                None
            }
        }

        fn put_back(&mut self, task: ReadyMeshTask) {
            self.revisions.insert(task.mesh.pos, task.revision);
            self.tasks.push_front(task.mesh);
        }

        fn positions(&self) -> Vec<ChunkSectionPos> {
            self.tasks.iter().map(|task| task.pos).collect()
        }
    }

    fn mesh(pos: ChunkSectionPos, marker: u32) -> ChunkMesh {
        let mut mesh = ChunkMesh::empty(pos);
        let at = [marker as f32, 0.0, 0.0];
        mesh.solid
            .push_quad([TerrainVertex::new(at, [0.0; 2], [255; 4], [0; 4]); 4]);
        mesh
    }

    /// A small generator (xorshift), so that a failure repeats.
    struct Random(u64);

    impl Random {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    /// Random pushes (new sections, re-meshed ones, older revisions), cancels, polls that the
    /// deadline permits or not, tasks put back and whole clears: the queue gives back the same
    /// meshes in the same order as one that closes up at every cancel.
    #[test]
    fn gaps_never_change_what_comes_out_or_when() {
        for (seed, sections, steps) in [(1u64, 6u64, 4_000u32), (2, 40, 8_000), (3, 400, 12_000)] {
            let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            let (mut queue, mut plain) = (ReadyMeshQueue::default(), Plain::default());
            // Counting down past zero must not matter.
            queue.first = seed - 1;
            let mut expired = UploadTaskDeadline::zero_finish_time();
            expired.complete_task();
            let open = UploadTaskDeadline::zero_finish_time();
            let (mut popped, mut cancelled, mut most) = (0, 0, 0);
            for step in 0..steps {
                let pos = ChunkSectionPos::new(random.below(sections) as i32, 0, 0);
                match random.below(100) {
                    0..=54 => {
                        // Now and then a result older than the one that waits.
                        let revision = u64::from(step).saturating_sub(random.below(3) * 40);
                        let result = || MeshTaskResult::with_revision(mesh(pos, step), revision);
                        queue.push_latest_revisioned(result());
                        plain.push_latest_revisioned(result());
                    }
                    55..=79 => {
                        let was = plain.cancel(pos);
                        assert_eq!(queue.cancel(pos), was, "step {step}");
                        cancelled += u32::from(was);
                    }
                    80..=84 => {
                        assert!(queue.pop_task_if_permitted(&expired).is_none());
                        assert!(plain.pop_task_if_permitted(&expired).is_none());
                    }
                    85..=98 => {
                        let (a, b) = (
                            queue.pop_task_if_permitted(&open),
                            plain.pop_task_if_permitted(&open),
                        );
                        assert_eq!(a.is_some(), b.is_some(), "step {step}");
                        if let (Some(a), Some(b)) = (a, b) {
                            assert_eq!(a.mesh, b.mesh, "step {step}");
                            assert_eq!(a.revision, b.revision, "step {step}");
                            if random.below(3) == 0 {
                                queue.put_back(a);
                                plain.put_back(b);
                            }
                            popped += 1;
                        }
                    }
                    _ => {
                        if random.below(20) == 0 {
                            queue = ReadyMeshQueue::default();
                            plain = Plain::default();
                        }
                    }
                }
                queue.check();
                assert_eq!(queue.positions(), plain.positions(), "step {step}");
                assert_eq!(queue.len(), plain.tasks.len());
                assert_eq!(queue.is_empty(), plain.tasks.is_empty());
                most = most.max(queue.len());
            }
            assert!(popped > 300 && cancelled > 300, "{popped} {cancelled}");
            assert!(most as u64 > sections / 3, "the queue got long: {most}");
        }
    }

    /// Every section of a long queue re-meshed, in an order that leaves the gaps in its middle:
    /// what comes out is the last round in its own order, and the queue does not keep the places
    /// of the rounds before.
    #[test]
    fn remeshing_a_long_queue_keeps_it_as_long_as_its_tasks() {
        let round =
            |stride: i32| (0..3_000).map(move |i| ChunkSectionPos::new(i * stride % 3_000, 0, 0));
        let mut queue = ReadyMeshQueue::default();
        for (marker, stride) in [(1, 1), (2, 7), (3, 1_501)] {
            for pos in round(stride) {
                queue.push_latest(mesh(pos, marker));
            }
            queue.check();
            assert_eq!(queue.len(), 3_000);
            assert!(queue.positions().into_iter().eq(round(stride)));
        }
        let open = UploadTaskDeadline::zero_finish_time();
        for pos in round(1_501) {
            let task = queue.pop_if_permitted(&open).expect("a task a section");
            assert_eq!(task, mesh(pos, 3));
        }
        assert!(queue.is_empty() && queue.tasks.is_empty());
    }
}
