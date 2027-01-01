//! The ride: where the train is, what stands in view, and a good moment to begin with.

use super::data::{CloudRect, Description};
use super::mesh::Mesh;
use super::world::{inside_cloud, Contents, View};

/// Everything the train passes, without the graphics card.
pub struct Ride {
    /// The scene's text.
    pub scene: Description,
    /// What the last [`Ride::look_out`] found.
    pub contents: Contents,
    rects: Vec<CloudRect>,
    meshes: Vec<Mesh>,
    cloud_size: [f32; 2],
}

impl Ride {
    /// Of the meshes only the boxes around them are kept, not their corners.
    #[must_use]
    pub fn new(
        scene: Description,
        rects: Vec<CloudRect>,
        meshes: Vec<Mesh>,
        cloud_size: (u32, u32),
    ) -> Ride {
        Ride {
            scene,
            contents: Contents::new(meshes.len()),
            rects,
            meshes: meshes
                .into_iter()
                .map(|m| Mesh {
                    vertices: Vec::new(),
                    ..m
                })
                .collect(),
            cloud_size: [cloud_size.0 as f32, cloud_size.1 as f32],
        }
    }

    /// Where the train is at `time` (blocks along the line; it runs towards -x).
    #[must_use]
    pub fn travel(&self, time: f64) -> f64 {
        let [speed, start] = self.scene.value("train", [4.0, 0.0]);
        f64::from(start) - time * f64::from(speed)
    }

    /// How deep in a cloud the train is at the travelled distance `travel` (0..1).
    #[must_use]
    pub fn inside(&self, travel: f64, seed: u32) -> f32 {
        let [gap, length, depth] = self.scene.value("through", [420.0, 40.0, 1.0]);
        inside_cloud(travel, gap, length, seed) * depth
    }

    /// Fill [`Ride::contents`] with what is in `view` at `time`.
    pub fn look_out(&mut self, time: f64, seed: u32, view: View) {
        let travel = self.travel(time);
        let inside = self.inside(travel, seed);
        self.contents.fill(
            &self.scene,
            &self.meshes,
            (&self.rects, self.cloud_size),
            (travel, time, seed),
            view,
            inside,
        );
    }

    /// A moment to begin with: the first seconds show a good view, and the train comes from no
    /// cloud and reaches none for a while.
    pub fn opening(&mut self, seed: u32) -> f64 {
        let mut best = (f32::MIN, 0.0);
        for step in 0..150 {
            let start = 30.0 + f64::from(step) * 4.0;
            let clear = (-10..=20).all(|k| {
                let travel = self.travel(start + f64::from(k) * 2.0);
                self.inside(travel, seed) == 0.0
            });
            if clear {
                let worth = [2.0, 8.0, 16.0].map(|later| self.worth(start + later, seed));
                let worth = worth.iter().sum();
                if worth > best.0 {
                    best = (worth, start);
                }
            }
        }
        best.1
    }

    /// How much there is to see in our window at `time`.
    fn worth(&mut self, time: f64, seed: u32) -> f32 {
        let [ex, ey, ez] = self.scene.value("eye", [0.0, 1.45, 2.2]);
        let [left, _, right, _] = self.scene.value("window", [-1.6, 0.7, 0.7, 2.0]);
        let (left, right) = ((left - ex) / ez, (right - ex) / ez);
        let view = View {
            left,
            right,
            land: [0.0, f32::MIN],
        };
        self.look_out(time, seed, view);
        // How much of the window's width lies between two slopes.
        let across = |a: f32, b: f32| (b.min(right) - a.max(left)).max(0.0) / (right - left);
        let mut worth = 0.0;
        for &(model, first, count) in &self.contents.groups {
            let mesh = &self.meshes[model];
            let (low, high) = mesh.bounds;
            // Of each kind only the best one counts: many sorts of buildings make a good view.
            let mut best = 0.0_f32;
            for place in &self.contents.places[first as usize..(first + count) as usize] {
                let [x, y, z, _] = place.offset;
                let away = ez - z;
                let rise = (y + high.y - ey) / away;
                let (a, b) = ((x + low.x - ex) / away, (x + high.x - ex) / away);
                let seen = across(a, b);
                if rise <= 0.0 {
                    continue;
                }
                if away < 90.0 {
                    // Trees beside the line hide the city.
                    worth -= 0.8 * seen;
                } else {
                    let whole = seen * (right - left) / (b - a).max(0.001);
                    let glass = mesh.faces > mesh.opaque_faces;
                    best = best.max(whole * (rise.min(0.3) + if glass { 0.1 } else { 0.0 }));
                }
            }
            worth += best;
        }
        let clouds = self.contents.puffs.iter().filter(|p| {
            let away = ez - p.offset[2];
            let (middle, half) = (p.offset[0] - ex, p.offset[3] * 0.5);
            (100.0..700.0).contains(&away)
                && across((middle - half) / away, (middle + half) / away) > 0.05
        });
        worth + 0.05 * clouds.count().min(8) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::super::data::{self, Files};
    use super::super::mesh;
    use super::*;
    use glam::Vec3;

    #[test]
    fn it_begins_with_a_view_and_never_in_a_cloud() {
        let files = Files::built_in();
        let models = data::read_models(&files.models);
        let (names, rects) = data::read_cloud_rects(&files.cloud_rects);
        let scene = Description::parse(&files.scene, &models, &names);
        let sun = Vec3::from_array(scene.value("sun", [0.7, 0.6, 0.3]));
        let meshes = models
            .iter()
            .map(|m| mesh::mesh(m, &scene.blocks, sun))
            .collect();
        let mut ride = Ride::new(scene, rects, meshes, (1280, 864));
        for seed in (0..24_u32).map(|i| i.wrapping_mul(0x9e37_79b9)) {
            let start = ride.opening(seed);
            for k in -15..=35 {
                let travel = ride.travel(start + f64::from(k));
                assert_eq!(ride.inside(travel, seed), 0.0, "seed {seed}: {k} s");
            }
            let first = ride.worth(start + 2.0, seed);
            assert!(first > 0.6, "seed {seed} at {start}: {first}");
        }
    }
}
