//! What the world does to a voice: the echo of the room around somebody, and what the walls
//! between two heads let through.
//!
//! The game knows the blocks, this module knows what they do to sound. [`Surroundings`] does the
//! whole work in small steps, one a game tick:
//!
//! ```
//! use mc_voice::acoustics::{Listener, Place, Surroundings};
//!
//! let mut surroundings = Surroundings::new();
//! // The world: 16 * block id + data value at a position, 0 for air and where nothing is loaded.
//! // This one is a stone floor.
//! let blocks = |_x: i32, y: i32, _z: i32| if y < 64 { 1 << 4 } else { 0 };
//! let listener = Listener {
//!     position: [0.5, 65.6, 0.5],
//!     yaw: 0.0,
//!     pitch: 0.0,
//! };
//! let speakers = [Place {
//!     id: 7,
//!     position: [4.5, 65.6, 0.5],
//! }];
//! let scene = surroundings.step(&blocks, listener, &speakers);
//! assert_eq!(scene.speakers[0].id, 7);
//! ```
//!
//! The result, a [`Scene`], goes to [`crate::VoiceChat::set_scene`]. It is only needed while
//! [`crate::VoiceChat::needs_scene`] says so: nothing when nobody nearby speaks.
//!
//! [`Echo`] and [`Muffle`] do to any other sound what the crate does to voices, for a game that
//! wants its own sounds in the same rooms.

mod grid;
mod material;
mod probe;
mod walls;

use std::collections::BTreeMap;

use grid::World;
use probe::Probe;
use walls::Way;

pub use crate::filter::Muffle;
pub use crate::reverb::Echo;

/// The frequencies at which the three bands of every material, room and wall are meant, in Hz:
/// the middles of the octave pairs 125/250, 500/1000 and 2000/4000 that published absorption
/// tables use.
pub const BAND_HZ: [f32; 3] = [176.8, 707.1, 2828.4];

/// The blocks of the world.
pub trait Blocks {
    /// `16 * block id + data value` of the block at these coordinates (what the 1.8 chunk format
    /// stores); 0, air, where nothing is loaded.
    fn state(&self, x: i32, y: i32, z: i32) -> u16;
}

impl<F: Fn(i32, i32, i32) -> u16> Blocks for F {
    fn state(&self, x: i32, y: i32, z: i32) -> u16 {
        self(x, y, z)
    }
}

/// The player's ears.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Listener {
    /// Between the ears, in blocks (the camera, or the player's eyes).
    pub position: [f64; 3],
    /// Where the head looks, in degrees, as the game counts: 0 south (+z), 90 west (-x).
    pub yaw: f32,
    /// Up and down, in degrees: -90 straight up, 90 straight down.
    pub pitch: f32,
}

/// Where a voice comes from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    /// The speaker's voice id ([`crate::Talking::id`]).
    pub id: u16,
    /// The speaker's head, in blocks.
    pub position: [f64; 3],
}

/// The room around a point, as its echo needs it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Room {
    /// Seconds until an echo is 60 dB quieter, for low, middle and high sound ([`BAND_HZ`]).
    pub decay: [f32; 3],
    /// How far sound goes on average between two walls, in blocks.
    pub size: f32,
    /// How far the nearest walls are, in blocks: when the first echo comes back.
    pub nearest: f32,
    /// How strong the echo is: 0 under the open sky, 1 with walls all around.
    pub strength: f32,
}

impl Room {
    /// Under the open sky: no echo.
    pub const OPEN: Room = Room {
        decay: [0.2, 0.2, 0.2],
        size: 8.0,
        nearest: 8.0,
        strength: 0.0,
    };
}

impl Default for Room {
    fn default() -> Self {
        Room::OPEN
    }
}

/// What gets through between a speaker and the listener, for low, middle and high sound
/// ([`BAND_HZ`]): 1 = everything, never 0.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Walls {
    /// The gain of each band.
    pub gain: [f32; 3],
}

impl Walls {
    /// Nothing in the way.
    pub const NONE: Walls = Walls { gain: [1.0; 3] };
}

impl Default for Walls {
    fn default() -> Self {
        Walls::NONE
    }
}

/// One speaker in the world.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpeakerScene {
    /// The speaker's voice id.
    pub id: u16,
    /// The speaker's head, in blocks.
    pub position: [f64; 3],
    /// What is between the two heads.
    pub walls: Walls,
    /// The room around the speaker.
    pub room: Room,
}

/// Where everybody is and what the world does to their voices.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Scene {
    /// The player's ears.
    pub listener: Listener,
    /// The room around the listener.
    pub room: Room,
    /// The speakers whose place is known.
    pub speakers: Vec<SpeakerScene>,
}

/// Rays that feel out the room around the listener and around each speaker, and how many of them
/// are cast again at each step.
const RAYS: (usize, usize) = (48, 12);
const SPEAKER_RAYS: (usize, usize) = (24, 6);
/// Speakers that are looked at in one step, and those of them that may be new. In a crowd they
/// take turns.
const AT_ONCE: usize = 6;
const NEW_AT_ONCE: usize = 3;
/// A speaker who was not named for so many steps is forgotten, and this many are remembered.
const FORGET: u32 = 100;
const MOST_SPEAKERS: usize = 64;

/// What is remembered about a speaker.
#[derive(Debug, Clone)]
struct Around {
    probe: Probe,
    way: Way,
    /// The step in which they were named last.
    named: u32,
}

/// Works out what the world does to the voices, a small step at a time.
///
/// It remembers the last steps, so its answers are averages that glide, and forgets them by
/// itself when somebody jumps (a teleport, another world). The same calls always give the same
/// answers.
///
/// However many speakers there are, a step looks at some 13,000 blocks at most, which takes far
/// less than a millisecond.
#[derive(Debug, Clone, Default)]
pub struct Surroundings {
    listener: Option<Probe>,
    speakers: BTreeMap<u16, Around>,
    /// Counts the steps, and whose turn it is in a crowd.
    steps: u32,
    turn: usize,
}

impl Surroundings {
    /// Nothing known yet.
    #[must_use]
    pub fn new() -> Surroundings {
        Surroundings::default()
    }

    /// One step, once a game tick while [`crate::VoiceChat::needs_scene`]: looks at some blocks
    /// around the listener and the speakers, and gives what is known by now.
    ///
    /// Without speakers it still feels out the room around the listener.
    pub fn step(&mut self, blocks: &impl Blocks, listener: Listener, speakers: &[Place]) -> Scene {
        let world = World::new(blocks);
        self.steps = self.steps.wrapping_add(1);
        let is_somewhere = |at: &[f64; 3]| at.iter().all(|value| value.is_finite());

        let here = is_somewhere(&listener.position);
        let probe = self.listener.get_or_insert_with(|| Probe::new(RAYS.0));
        if here {
            probe.step(&world, listener.position, RAYS.1);
        }
        let room = probe.room();

        let now = self.steps;
        self.speakers
            .retain(|_, around| now.wrapping_sub(around.named) <= FORGET);
        for place in speakers {
            if let Some(around) = self.speakers.get_mut(&place.id) {
                around.named = now;
            }
        }
        if here {
            for place in self.turns(speakers) {
                if !is_somewhere(&place.position) {
                    continue;
                }
                let around = self.speakers.entry(place.id).or_insert_with(|| Around {
                    probe: Probe::new(SPEAKER_RAYS.0),
                    way: Way::default(),
                    named: now,
                });
                around.probe.step(&world, place.position, SPEAKER_RAYS.1);
                around.way.step(&world, place.position, listener.position);
            }
        }
        Scene {
            listener,
            room,
            speakers: speakers
                .iter()
                .map(|place| {
                    let known = self.speakers.get(&place.id);
                    SpeakerScene {
                        id: place.id,
                        position: place.position,
                        walls: known.map_or(Walls::NONE, |around| Walls {
                            gain: around.way.gain(),
                        }),
                        // Until their turn comes, they are where the listener is.
                        room: known.map_or(room, |around| around.probe.room()),
                    }
                })
                .collect(),
        }
    }

    /// Who is looked at in this step: new speakers first, then everybody in turns.
    fn turns(&mut self, speakers: &[Place]) -> Vec<Place> {
        let is_new = |place: &&Place| !self.speakers.contains_key(&place.id);
        let free = MOST_SPEAKERS.saturating_sub(self.speakers.len());
        let mut now: Vec<Place> = speakers
            .iter()
            .filter(is_new)
            .take(NEW_AT_ONCE.min(free))
            .copied()
            .collect();
        let known: Vec<Place> = speakers
            .iter()
            .filter(|place| !is_new(place))
            .copied()
            .collect();
        let count = (AT_ONCE - now.len()).min(known.len());
        now.extend((0..count).map(|next| known[(self.turn + next) % known.len()]));
        self.turn = (self.turn + count) % known.len().max(1);
        now
    }

    /// Forgets everything (another world).
    pub fn clear(&mut self) {
        *self = Surroundings::default();
    }
}

/// What is between one sound and the listener, for a sound of the game that is no voice: the same
/// walls as [`SpeakerScene::walls`].
///
/// It remembers the way around them, so every sound needs one of its own, for as long as it is
/// heard.
#[derive(Debug, Clone, Default)]
pub struct Between {
    way: Way,
}

impl Between {
    /// Nothing known yet.
    #[must_use]
    pub fn new() -> Between {
        Between::default()
    }

    /// One step, once a game tick, from the sound to the listener's ears, as
    /// [`Surroundings::step`] takes it for a speaker: the first one goes straight to its goal,
    /// the others glide.
    pub fn step(&mut self, blocks: &impl Blocks, from: [f64; 3], to: [f64; 3]) -> Walls {
        self.way.step(&World::new(blocks), from, to);
        Walls {
            gain: self.way.gain(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::grid::dice;
    use super::probe::tests::room_of;
    use super::*;
    use std::cell::Cell;

    fn at(position: [f64; 3]) -> Listener {
        Listener {
            position,
            ..Listener::default()
        }
    }

    #[test]
    fn everybody_has_their_own_room() {
        // A stone cellar; the speaker is in it, the listener in the field before its wall.
        let blocks = room_of(1 << 4, [7, 4, 7]);
        let inside = [3.5, 65.6, 3.5];
        let outside = [12.5, 65.6, 3.5];
        let mut surroundings = Surroundings::new();
        let mut scene = Scene::default();
        for _ in 0..20 {
            let speakers = [Place {
                id: 4,
                position: inside,
            }];
            scene = surroundings.step(&blocks, at(outside), &speakers);
        }
        let speaker = scene.speakers[0];
        assert_eq!((speaker.id, speaker.position), (4, inside));
        assert!(speaker.room.strength > 0.9, "{speaker:?}");
        assert!(speaker.room.decay[1] > 1.5, "{speaker:?}");
        assert!(scene.room.strength < 0.2, "{scene:?}");
        assert!(speaker.walls.gain[1] < 0.5, "{speaker:?}");
        // Together inside there is no wall, and one room.
        for _ in 0..20 {
            let speakers = [Place {
                id: 4,
                position: inside,
            }];
            scene = surroundings.step(&blocks, at([1.5, 65.6, 5.5]), &speakers);
        }
        assert!(scene.speakers[0].walls.gain[2] > 0.99, "{scene:?}");
        assert!(scene.room.strength > 0.9, "{scene:?}");
    }

    #[test]
    fn a_sound_meets_the_same_walls_as_a_voice() {
        let blocks = room_of(1 << 4, [7, 4, 7]);
        let from = [3.5, 65.6, 3.5];
        let mut between = Between::new();
        let mut surroundings = Surroundings::new();
        for step in 0..40 {
            // Out of the cellar, to somebody who walks along its wall.
            let to = [12.5, 65.6, 3.5 + f64::from(step) * 0.2];
            let speakers = [Place {
                id: 1,
                position: from,
            }];
            let scene = surroundings.step(&blocks, at(to), &speakers);
            let walls = between.step(&blocks, from, to);
            assert_eq!(walls, scene.speakers[0].walls);
            assert!(walls.gain[1] < 0.5, "{walls:?}");
        }
        assert_eq!(
            Between::new().step(&blocks, from, [1.5, 65.6, 5.5]),
            Walls::NONE
        );
    }

    #[test]
    fn a_crowd_takes_turns() {
        let looked = Cell::new(0u32);
        let blocks = room_of(1 << 4, [20, 5, 20]);
        let counted = |x: i32, y: i32, z: i32| {
            looked.set(looked.get() + 1);
            blocks(x, y, z)
        };
        // Behind the walls, so that everything has to be searched.
        let speakers: Vec<Place> = (0..40u16)
            .map(|id| Place {
                id,
                position: [26.5, 65.6, f64::from(id) * 0.5],
            })
            .collect();
        let mut surroundings = Surroundings::new();
        let mut most = 0;
        for step in 0..60 {
            looked.set(0);
            let scene = surroundings.step(&counted, at([10.5, 65.6, 10.5]), &speakers);
            assert_eq!(scene.speakers.len(), 40);
            most = most.max(looked.get());
            if step == 20 {
                assert_eq!(surroundings.speakers.len(), 40, "everybody had their turn");
            }
        }
        assert!(most < 25_000, "{most}");
        // Whoever is not named any more is forgotten.
        for _ in 0..=FORGET {
            surroundings.step(&counted, at([10.5, 65.6, 10.5]), &speakers[..2]);
        }
        assert_eq!(surroundings.speakers.len(), 2);
        let many: Vec<Place> = (100..2000u16)
            .map(|id| Place {
                id,
                position: [10.5, 65.6, 10.5],
            })
            .collect();
        for _ in 0..50 {
            surroundings.step(&counted, at([10.5, 65.6, 10.5]), &many);
        }
        assert_eq!(surroundings.speakers.len(), MOST_SPEAKERS);
    }

    #[test]
    fn any_world_gives_a_sane_scene() {
        let mut number = 0;
        let mut random = |most: f64| {
            number += 1;
            dice(number)[0] * most
        };
        for world in 0..40u32 {
            // All ids and data values, also those that the game does not have, thinly strewn or
            // close together.
            let share = random(1.0);
            let looked = Cell::new(0u32);
            let blocks = |x: i32, y: i32, z: i32| {
                looked.set(looked.get() + 1);
                let place = [x, y, z].into_iter().fold(world, |mixed, part| {
                    (mixed ^ part as u32)
                        .wrapping_mul(0x9E37_79B1)
                        .rotate_left(13)
                });
                let [one, other] = dice(place);
                if one < share {
                    (other * 65_536.0) as u16
                } else {
                    0
                }
            };
            let mut surroundings = Surroundings::new();
            let mut heads = [[0.0; 3]; 4];
            for step in 0..40 {
                for part in heads.iter_mut().flatten() {
                    // They walk, and now and then they are somewhere else at once.
                    *part = if step % 16 == 0 {
                        random(40.0) - 20.0
                    } else {
                        *part + random(0.6) - 0.3
                    };
                }
                let speakers = [1u16, 2, 3].map(|id| Place {
                    id,
                    position: heads[usize::from(id)],
                });
                looked.set(0);
                let scene = surroundings.step(&blocks, at(heads[0]), &speakers);
                assert!(looked.get() < 25_000, "{} blocks", looked.get());
                let mut rooms = vec![scene.room];
                for speaker in &scene.speakers {
                    let gains = speaker.walls.gain;
                    assert!(gains.iter().all(|gain| (1e-3..=1.0).contains(gain)));
                    rooms.push(speaker.room);
                }
                for room in rooms {
                    assert!(
                        room.decay.iter().all(|decay| (0.07..6.1).contains(decay))
                            && (0.4..64.0).contains(&room.size)
                            && (0.0..20.0).contains(&room.nearest)
                            && (0.0..=1.0).contains(&room.strength),
                        "{room:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn places_that_are_no_numbers_do_no_harm() {
        let blocks = room_of(1 << 4, [7, 4, 7]);
        let mut surroundings = Surroundings::new();
        for strange in [f64::NAN, f64::INFINITY, -1e300, 1e18] {
            for position in [[strange; 3], [3.5, strange, 3.5]] {
                for listener in [[strange; 3], [3.5, 65.6, 3.5]] {
                    let speakers = [Place { id: 1, position }];
                    let scene = surroundings.step(&blocks, at(listener), &speakers);
                    let speaker = scene.speakers[0];
                    assert!(speaker
                        .walls
                        .gain
                        .iter()
                        .all(|gain| (0.0..=1.0).contains(gain)));
                    for room in [scene.room, speaker.room] {
                        assert!(room.decay.iter().all(|decay| (0.01..=10.0).contains(decay)));
                        assert!((0.0..=1.0).contains(&room.strength));
                    }
                }
            }
        }
        // And everything is as it should be afterwards.
        let mut fresh = Surroundings::new();
        let speakers = [Place {
            id: 1,
            position: [1.5, 65.6, 1.5],
        }];
        let listener = at([3.5, 65.6, 3.5]);
        let mut scenes = [Scene::default(), Scene::default()];
        for _ in 0..80 {
            scenes = [
                surroundings.step(&blocks, listener, &speakers),
                fresh.step(&blocks, listener, &speakers),
            ];
        }
        let [used, fresh] = scenes;
        assert!((used.room.decay[1] / fresh.room.decay[1] - 1.0).abs() < 0.02);
        assert_eq!(used.speakers[0].walls.gain, [1.0; 3]);
    }
}
