//! The endless landscape: what stands where along the railway, worked out from the travelled
//! distance alone. Nothing is stored, so it never repeats and never grows.

use super::data::{Band, CloudBand, Description, Line};
use super::mesh::Mesh;

/// The most models and the most clouds drawn at once.
pub const MAX_MODELS: usize = 640;
/// See [`MAX_MODELS`].
pub const MAX_CLOUDS: usize = 128;

/// A model in the picture. Must match `Place` in `sky_train.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Place {
    /// Where its origin is, relative to the train (blocks); then its size.
    pub offset: [f32; 4],
    /// The angle it is turned by, about which axis (0 = none, 1 = up, 2 = towards the train), a
    /// random number, unused.
    pub turn: [f32; 4],
}

/// A cloud in the picture. Must match `Puff` in `sky_train.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Puff {
    /// The middle of its foot, relative to the train; then its width in blocks.
    pub offset: [f32; 4],
    /// Its height in blocks, its opacity, a random number, how soft it meets the land (blocks).
    pub shape: [f32; 4],
    /// Its place in the cloud picture: left, top, width, height (0..1).
    pub rect: [f32; 4],
}

/// The part of the land that can be in view, as slopes: x between `left * z` and `right * z` at
/// the distance z.
#[derive(Debug, Clone, Copy)]
pub struct View {
    /// The slope of the view's left edge (negative).
    pub left: f32,
    /// The slope of its right edge.
    pub right: f32,
    /// The rows of places end at the left edge of our own window (x at the pane, slope): the
    /// misted window further along shows only the railway, the bay and the sky.
    pub land: [f32; 2],
}

fn hash(i: i64, salt: u32) -> u32 {
    let mut h = (i as u32) ^ ((i >> 32) as u32).wrapping_mul(0x9e37_79b9);
    h = h.wrapping_add(salt.wrapping_mul(0x85eb_ca6b));
    h ^= h >> 16;
    h = h.wrapping_mul(0x7feb_352d);
    h ^= h >> 15;
    h = h.wrapping_mul(0x846c_a68b);
    h ^ (h >> 16)
}

/// A random number `0..1` for place `i`.
pub fn unit(i: i64, salt: u32) -> f32 {
    (hash(i, salt) >> 8) as f32 / 16_777_216.0
}

/// How much lower a place stands than the next one (blocks): neighbours reach into each other, and
/// at one height their tops would lie in one plane and flicker.
const HAIR: f32 = 0.005;

/// The slopes start at the pane, the eye sits behind it: what is near needs this much more room
/// on either side (blocks).
const ROOM: f32 = 6.0;

fn mix(range: [f32; 2], t: f32) -> f32 {
    range[0] + (range[1] - range[0]) * t
}

/// Which of `n` weighted picks place `i` gets: never the same as its neighbour's.
fn pick(i: i64, salt: u32, weights: &[(usize, f32)]) -> usize {
    let total: f32 = weights.iter().map(|w| w.1).sum();
    let raw = |i: i64| {
        let mut at = unit(i, salt) * total;
        for (k, (_, w)) in weights.iter().enumerate() {
            at -= w;
            if at < 0.0 {
                return k;
            }
        }
        weights.len() - 1
    };
    let k = raw(i);
    if weights.len() > 1 && k == raw(i - 1) {
        (k + 1) % weights.len()
    } else {
        k
    }
}

/// The places between `from` and `to` (relative to the train at `s`) in a row with `step`.
fn cells(s: f64, from: f32, to: f32, step: f32) -> std::ops::RangeInclusive<i64> {
    let step = f64::from(step.max(0.5));
    let first = ((s + f64::from(from)) / step).floor() as i64;
    let last = ((s + f64::from(to)) / step).floor() as i64;
    first..=last.min(first + 400)
}

/// How far from the first railway another line is at the world's `x`, and its slope there.
fn swing(line: &Line, x: f64) -> (f32, f32) {
    // Two slow waves that do not fit together: the line never swings the same way twice.
    let k = std::f64::consts::TAU / f64::from(line.period.max(1.0));
    let (a, b) = (x * k, x * k * 0.618_034 + 1.3);
    let wave = 0.5 - 0.35 * a.cos() - 0.15 * b.cos();
    let slope = k * (0.35 * a.sin() + 0.15 * 0.618_034 * b.sin());
    (
        line.z - line.swing * wave as f32,
        -line.swing * slope as f32,
    )
}

/// How deep the train is in a cloud (`0..=1`) at the travelled distance `s`: every
/// `gap` blocks or so it goes through one of about `length` blocks.
#[must_use]
pub fn inside_cloud(s: f64, gap: f32, length: f32, seed: u32) -> f32 {
    let gap = f64::from(gap.max(1.0));
    let home = (s / gap).floor() as i64;
    let mut most = 0.0_f32;
    for i in home - 1..=home + 1 {
        let middle = (i as f64 + 0.5 + 0.4 * (f64::from(unit(i, seed ^ 77)) - 0.5)) * gap;
        let half = 0.5 * length * (0.7 + 0.6 * unit(i, seed ^ 78));
        let d = ((s - middle).abs() as f32 / half.max(0.1)).min(1.0);
        let t = 1.0 - d;
        most = most.max(t * t * (3.0 - 2.0 * t));
    }
    most
}

/// The picture's contents, refilled every frame without allocating.
#[derive(Debug, Default)]
pub struct Contents {
    /// The models, grouped by model.
    pub places: Vec<Place>,
    /// Which model each group is, and its part of `places`.
    pub groups: Vec<(usize, u32, u32)>,
    /// The clouds, farthest first.
    pub puffs: Vec<Puff>,
    /// The places with glass to see through, farthest first: z, model, index in `places`.
    pub glass: Vec<(f32, usize, u32)>,
    found: Vec<(usize, Place)>,
}

impl Contents {
    /// Room for everything, so that a frame never allocates.
    #[must_use]
    pub fn new(models: usize) -> Contents {
        Contents {
            places: Vec::with_capacity(MAX_MODELS),
            groups: Vec::with_capacity(models),
            puffs: Vec::with_capacity(MAX_CLOUDS),
            glass: Vec::with_capacity(MAX_MODELS),
            found: Vec::with_capacity(MAX_MODELS),
        }
    }

    fn add(&mut self, model: usize, place: Place) {
        if self.found.len() < MAX_MODELS {
            self.found.push((model, place));
        }
    }

    /// Fill in what is in `view` with the train at `s` blocks along the line, `time` seconds in.
    pub fn fill(
        &mut self,
        scene: &Description,
        meshes: &[Mesh],
        (rects, sheet): (&[super::data::CloudRect], [f32; 2]),
        (s, time, seed): (f64, f64, u32),
        view: View,
        inside: f32,
    ) {
        self.found.clear();
        self.puffs.clear();
        for (row, band) in scene.bands.iter().enumerate() {
            self.band(
                scene,
                band,
                meshes,
                (s, time),
                (row, seed ^ (row as u32 * 101 + 7)),
                view,
            );
        }
        for (row, line) in scene.lines.iter().enumerate() {
            self.line(
                line,
                meshes.len(),
                (s, time),
                seed ^ (row as u32 * 211 + 3),
                view,
            );
        }
        for (row, band) in scene.clouds.iter().enumerate() {
            if !band.inside || inside > 0.0 {
                let salt = seed ^ (row as u32 * 307 + 11);
                self.clouds(band, rects, sheet, (s, time), salt, view, inside);
            }
        }
        // Group the models: a counting sort by hand, few models and few places.
        self.places.clear();
        self.groups.clear();
        self.glass.clear();
        for (model, mesh) in meshes.iter().enumerate() {
            let start = self.places.len() as u32;
            let of = self.found.iter().filter(|(m, _)| *m == model);
            self.places.extend(of.map(|(_, place)| *place));
            let count = self.places.len() as u32 - start;
            if count > 0 {
                self.groups.push((model, start, count));
                if mesh.faces > mesh.opaque_faces {
                    let places = self.places[start as usize..].iter().zip(start..);
                    self.glass
                        .extend(places.map(|(p, i)| (p.offset[2], model, i)));
                }
            }
        }
        self.glass.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        self.puffs
            .sort_unstable_by(|a, b| a.offset[2].total_cmp(&b.offset[2]));
    }

    fn band(
        &mut self,
        scene: &Description,
        band: &Band,
        meshes: &[Mesh],
        (s, time): (f64, f64),
        (row, salt): (usize, u32),
        view: View,
    ) {
        let far = band.z[1].max(band.z[0]);
        let margin = band.step + 60.0;
        let s = s - time * f64::from(band.drift);
        for i in cells(
            s,
            view.left * far - margin,
            view.right * far + margin,
            band.step,
        ) {
            if unit(i, salt) >= band.chance || band.picks.is_empty() {
                continue;
            }
            let mut picked = pick(i, salt ^ 0x51, &band.picks);
            if band.beat > 0.0 {
                let beats = (time + f64::from(unit(i, salt ^ 0x56)) * 60.0) * f64::from(band.beat);
                picked = beats as usize % band.picks.len();
            }
            let model = band.picks[picked].0;
            let shift = 0.5 + band.jitter * (unit(i, salt ^ 0x52) - 0.5);
            let x = ((i as f64 + f64::from(shift)) * f64::from(band.step) - s) as f32;
            let z = mix(band.z, unit(i, salt ^ 0x53));
            let hairs = row * 3 + i.rem_euclid(3) as usize;
            let y = (mix(band.y, unit(i, salt ^ 0x54)) * 2.0).round() * 0.5 - HAIR * hairs as f32;
            let (low, high) = meshes[model].bounds;
            let (near, deep) = ((z - high.z).max(1.0), z - low.z);
            let edge = view.land[0] + (view.land[1] * near).min(view.land[1] * deep);
            let left = (view.left * near).min(view.left * deep) - ROOM;
            let right = (view.right * near).max(view.right * deep);
            if x + high.x < left.max(edge) || x + low.x > right + ROOM {
                continue;
            }
            let random = unit(i, salt ^ 0x55);
            let scale = meshes[model].scale;
            self.add(
                model,
                Place {
                    offset: [x, y, -z, scale],
                    turn: [0.0, 0.0, random, 0.0],
                },
            );
            for &(_, part, at, speed) in scene.attached.iter().filter(|a| a.0 == model) {
                let angle = (time * f64::from(speed) + f64::from(random) * 9.0)
                    .rem_euclid(std::f64::consts::TAU) as f32;
                let turn = if speed == 0.0 { [0.0; 2] } else { [angle, 2.0] };
                self.add(
                    part,
                    Place {
                        offset: [x + at[0], y + at[1], at[2] - z, meshes[part].scale],
                        turn: [turn[0], turn[1], random, 0.0],
                    },
                );
            }
        }
    }

    fn line(&mut self, line: &Line, meshes: usize, (s, time): (f64, f64), salt: u32, view: View) {
        let far = -(line.z - line.swing) + 4.0;
        let (from, to) = (view.left * far - 16.0, view.right * far + 16.0);
        let seen = |x: f32, z: f32, reach: f32| {
            let reach = reach + ROOM;
            x + reach > view.left * -z && x - reach < view.right * -z
        };
        let place = |x: f32, y: f32, z: f32, angle: f32| Place {
            offset: [x, y, z, 1.0],
            turn: [angle, 1.0, 0.5, 0.0],
        };
        for (kind, (model, step)) in [line.deck, line.pier, line.mast].into_iter().enumerate() {
            if step <= 0.0 {
                continue;
            }
            for i in cells(s, from, to, step) {
                let at = i as f64 * f64::from(step);
                let (z, _) = swing(line, at);
                let x = (at - s) as f32;
                if seen(x, z, if kind == 0 { step } else { 8.0 }) {
                    let piece = if kind == 0 {
                        hash(i, salt ^ 0x62) as usize % line.decks
                    } else {
                        0
                    };
                    let last = meshes.saturating_sub(1);
                    self.add((model + piece).min(last), place(x, line.y, z.round(), 0.0));
                }
            }
        }
        if line.gap <= 0.0 {
            return;
        }
        let gone = time * f64::from(line.speed);
        let (cars, length) = line.cars;
        let count = line.middle + 2;
        let whole = length * count as f32;
        for i in cells(s - gone, from - whole, to + whole, line.gap) {
            if unit(i, salt) > 0.8 {
                continue;
            }
            let shift = f64::from(0.6 * unit(i, salt ^ 0x61) * line.gap);
            let head = i as f64 * f64::from(line.gap) + shift + gone;
            for car in 0..count {
                let model = match car {
                    0 => cars[0],
                    c if c == count - 1 => cars[2],
                    _ => cars[1],
                };
                let at = head - f64::from(car as f32 * length);
                let (z, slope) = swing(line, at + f64::from(length) * 0.5);
                let x = (at - s) as f32;
                if seen(x, z, length + 2.0) {
                    self.add(model, place(x, line.y + 0.15, z, -slope.atan()));
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn clouds(
        &mut self,
        band: &CloudBand,
        rects: &[super::data::CloudRect],
        sheet: [f32; 2],
        (s, time): (f64, f64),
        salt: u32,
        view: View,
        inside: f32,
    ) {
        let far = band.z[1].max(band.z[0]);
        let margin = band.step + band.size[1] * 1.5;
        // The wind moves the whole row, places and all.
        let s = s - time * f64::from(band.wind);
        for i in cells(
            s,
            view.left * far - margin,
            view.right * far + margin,
            band.step,
        ) {
            if unit(i, salt) >= band.chance || self.puffs.len() >= MAX_CLOUDS {
                continue;
            }
            let k = band.picks[(hash(i, salt ^ 0x71) as usize) % band.picks.len()];
            let Some(rect) = rects.get(k) else { continue };
            let shift = 0.5 + band.jitter * (unit(i, salt ^ 0x72) - 0.5);
            let x = ((i as f64 + f64::from(shift)) * f64::from(band.step) - s) as f32;
            let z = mix(band.z, unit(i, salt ^ 0x73));
            let size = mix(band.size, unit(i, salt ^ 0x74));
            let (w, h) = (rect.units[0] * size, rect.units[1] * size);
            if x + w * 0.5 < view.left * z || x - w * 0.5 > view.right * z {
                continue;
            }
            let opacity = band.opacity * if band.inside { inside } else { 1.0 };
            self.puffs.push(Puff {
                offset: [x, mix(band.y, unit(i, salt ^ 0x75)), -z, w],
                shape: [h, opacity, unit(i, salt ^ 0x76), (size * 0.10).max(1.0)],
                rect: [
                    rect.px[0] / sheet[0],
                    rect.px[1] / sheet[1],
                    rect.px[2] / sheet[0],
                    rect.px[3] / sheet[1],
                ],
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbours_never_look_the_same() {
        let weights = [(0, 1.0), (1, 1.0), (2, 3.0)];
        let mut seen = [0; 3];
        for i in -500..500 {
            let k = pick(i, 9, &weights);
            seen[k] += 1;
            assert_eq!(k, pick(i, 9, &weights));
        }
        assert!(seen.iter().all(|n| *n > 100), "{seen:?}");
    }

    #[test]
    fn the_train_goes_through_clouds_now_and_then() {
        let depths: Vec<f32> = (0..40_000)
            .map(|i| inside_cloud(f64::from(i) * 0.5 - 9000.0, 400.0, 90.0, 5))
            .collect();
        let deep = depths.iter().filter(|d| **d > 0.9).count() as f32 / depths.len() as f32;
        let clear = depths.iter().filter(|d| **d == 0.0).count() as f32 / depths.len() as f32;
        assert!((0.02..0.25).contains(&deep), "{deep}");
        assert!(clear > 0.6, "{clear}");
        // It never jumps.
        assert!(depths.windows(2).all(|w| (w[0] - w[1]).abs() < 0.05));
    }

    #[test]
    fn cells_cover_the_view_far_from_the_start() {
        let s = -123_456_789.25;
        let range = cells(s, -50.0, 80.0, 16.0);
        assert!(*range.start() as f64 * 16.0 <= s - 50.0);
        assert!((*range.end() + 1) as f64 * 16.0 >= s + 80.0);
    }
}
