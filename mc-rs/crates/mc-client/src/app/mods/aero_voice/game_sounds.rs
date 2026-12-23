//! The game's own sounds in the world the voices are in: steps, doors, animals, whatever has a
//! place. Music and the interface have none and stay as they are.
//!
//! The room around the ears echoes ([`mc_mods::mods::aero_voice::ECHO_ALL`]) and walls muffle
//! ([`mc_mods::mods::aero_voice::MUFFLING_ALL`]), exactly as they do for voices, as effects in the
//! game's own mixer ([`mc_audio::WorldEffects`]). While both are switched off there are no
//! effects, and every sound goes the way it always went.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use mc_audio::{MakeRoom, MakeWay, SoundEffect, WorldEffects};
use mc_core::panic_scope::contain;
use mc_math::{BlockPos, ChunkSectionPos, DVec3};
use mc_voice::acoustics::{Between, Echo, Muffle, Room, Walls};
use mc_world::World;

use super::Client;

/// A sound that starts closer to the ears than this, in blocks, has nothing in between: the
/// player's own steps.
const BESIDE: f64 = 1.5;
/// The most sounds a tick whose way is looked at when they start. The rest, in the middle of an
/// explosion, sound as ever.
const STARTS: usize = 8;
/// The most sounds that are followed at once, and how many of them get a look each tick, in
/// turns.
const FOLLOWED: usize = 48;
const IN_TURN: usize = 6;

/// The room for the thread that mixes.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Around {
    room: Room,
    /// How strong the player wants the echo; 1 is as the place would really sound.
    strength: f32,
}

/// The mixer's side of the room: its echo, on top of what it hears.
struct Echoing {
    around: Arc<Mutex<Around>>,
    now: Around,
    echo: Option<Echo>,
}

impl SoundEffect for Echoing {
    fn start(&mut self, rate: u32) {
        let mut echo = Echo::new(rate);
        echo.set_room(&self.now.room);
        self.echo = Some(echo);
    }

    fn process(&mut self, sound: &mut [[f32; 2]]) {
        let Some(echo) = &mut self.echo else {
            return;
        };
        // The game's thread has it for a moment only; then the room stays what it was for these
        // few samples.
        if let Ok(around) = self.around.try_lock() {
            if self.now != *around {
                self.now = *around;
                echo.set_room(&self.now.room);
            }
        }
        let mut dry = [0.0; 128];
        for sound in sound.chunks_mut(dry.len()) {
            for (dry, [left, right]) in dry.iter_mut().zip(&*sound) {
                *dry = 0.5 * (left + right) * self.now.strength;
            }
            echo.process(&dry[..sound.len()], sound);
        }
    }
}

/// What gets through to the ears of one sound: the game says it, the mixer reads it.
#[derive(Debug)]
struct Heard([AtomicU32; 3]);

impl Heard {
    fn new(walls: Walls) -> Heard {
        Heard(walls.gain.map(|gain| AtomicU32::new(gain.to_bits())))
    }

    fn set(&self, walls: Walls) {
        for (band, gain) in self.0.iter().zip(walls.gain) {
            band.store(gain.to_bits(), Ordering::Relaxed);
        }
    }

    fn walls(&self) -> Walls {
        let band = |band: usize| f32::from_bits(self.0[band].load(Ordering::Relaxed));
        Walls {
            gain: [band(0), band(1), band(2)],
        }
    }
}

/// The mixer's side of one sound behind something.
struct Muffled {
    heard: Arc<Heard>,
    muffle: Option<Muffle>,
}

impl SoundEffect for Muffled {
    fn start(&mut self, rate: u32) {
        let mut muffle = Muffle::new(rate);
        muffle.reset(self.heard.walls());
        self.muffle = Some(muffle);
    }

    fn process(&mut self, sound: &mut [[f32; 2]]) {
        if let Some(muffle) = &mut self.muffle {
            muffle.process(sound, self.heard.walls());
        }
    }
}

/// A sound that plays, and what is between it and the ears.
struct Followed {
    at: DVec3,
    between: Between,
    heard: Arc<Heard>,
}

/// The ways from the game's sounds to the ears.
#[derive(Default)]
struct Ways {
    /// The blocks around the ears, as of the last tick; `None` without a world.
    near: Option<World>,
    ears: [f64; 3],
    /// Whoever is first gets the next look.
    sounds: Vec<Followed>,
    /// The sounds that have started since the last tick.
    started: usize,
    /// A bug showed: no more looks until the walls are switched on again.
    broke: bool,
}

impl Ways {
    /// A sound starts at this place: what it goes through on its way to the ears.
    fn start(&mut self, at: DVec3) -> Option<Box<dyn SoundEffect>> {
        mc_core::profile_scope!("client.voice_game_sound");
        let away = at - DVec3::from_array(self.ears);
        if self.broke || self.started == STARTS || away.length() < BESIDE {
            return None;
        }
        let near = self.near.as_ref()?;
        self.started += 1;
        let mut between = Between::default();
        let Some(walls) = look(&mut between, near, at, self.ears) else {
            self.broke = true;
            return None;
        };
        let heard = Arc::new(Heard::new(walls));
        if self.sounds.len() < FOLLOWED {
            self.sounds.push(Followed {
                at,
                between,
                heard: Arc::clone(&heard),
            });
        }
        Some(Box::new(Muffled {
            heard,
            muffle: None,
        }))
    }

    /// Once a tick: the world around the ears as it is now, and a look at some of the sounds that
    /// still play.
    fn tick(&mut self, near: Option<World>, ears: [f64; 3]) {
        (self.near, self.ears, self.started) = (near, ears, 0);
        // The mixer has let go of those that are over.
        self.sounds
            .retain(|sound| Arc::strong_count(&sound.heard) > 1);
        let Some(near) = self.near.as_ref().filter(|_| !self.broke) else {
            return;
        };
        let turn = self.sounds.len().min(IN_TURN);
        for sound in &mut self.sounds[..turn] {
            let Some(walls) = look(&mut sound.between, near, sound.at, ears) else {
                self.broke = true;
                break;
            };
            sound.heard.set(walls);
        }
        self.sounds.rotate_left(turn);
    }
}

/// What is in the way of a sound now; `None` after a bug, which costs the walls, never the game.
fn look(between: &mut Between, near: &World, from: DVec3, ears: [f64; 3]) -> Option<Walls> {
    let [x, y, z] = from.to_array().map(|at| at.floor() as i32);
    let own = BlockPos::new(x, y, z);
    // A block that makes a sound is not in its own way.
    let blocks = |x: i32, y: i32, z: i32| {
        let at = BlockPos::new(x, y, z);
        if at == own {
            0
        } else {
            near.block_at(at).id
        }
    };
    contain(|| between.step(&blocks, from.to_array(), ears)).ok()
}

/// The game's side of it all.
#[derive(Default)]
pub(super) struct GameSounds {
    around: Arc<Mutex<Around>>,
    ways: Rc<RefCell<Ways>>,
    /// What the game's mixer does now: the echo, the walls.
    on: (bool, bool),
}

impl GameSounds {
    /// The game's sounds need to know where the ears are.
    pub(super) fn are_changed(&self) -> bool {
        self.on.0 || self.on.1
    }

    /// The game's sounds need the room around the ears.
    pub(super) fn echo(&self) -> bool {
        self.on.0
    }

    /// What the game's mixer gets.
    fn effects(&self) -> WorldEffects {
        let (echo, walls) = self.on;
        let room = || -> MakeRoom {
            let around = Arc::clone(&self.around);
            Box::new(move || {
                Box::new(Echoing {
                    around: Arc::clone(&around),
                    now: Around::default(),
                    echo: None,
                })
            })
        };
        let way = || -> MakeWay {
            let ways = Rc::clone(&self.ways);
            Box::new(move |at| ways.borrow_mut().start(at))
        };
        WorldEffects {
            room: echo.then(room),
            way: walls.then(way),
        }
    }

    fn tell(&self, around: Around) {
        *self.around.lock().unwrap_or_else(PoisonError::into_inner) = around;
    }
}

impl Client {
    /// Once a tick, and when the settings change: what the world does to the game's own sounds.
    pub(super) fn voice_tell_the_game(&mut self) {
        let voice = &mut self.voice;
        let is_on = voice.is_on();
        let echo = voice.setup.game_echo.filter(|_| is_on);
        let walls = voice.setup.game_walls && is_on;
        let game = &mut voice.game_sounds;
        if let Some(strength) = echo {
            game.tell(Around {
                room: voice.room,
                strength,
            });
        }
        if walls {
            let near = self.session.as_ref().map(|session| {
                let [x, y, z] = voice.ears.position.map(|at| (at.floor() as i32) >> 4);
                let section = ChunkSectionPos::new(x, y, z);
                session.world().render_snapshot_for_sections(&[section])
            });
            game.ways.borrow_mut().tick(near, voice.ears.position);
        }
        if game.on != (echo.is_some(), walls) {
            game.on = (echo.is_some(), walls);
            if !walls {
                *game.ways.borrow_mut() = Ways::default();
            }
            self.audio.set_world_effects(game.effects());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_render::terrain::fixture;

    const CAVE: Room = Room {
        decay: [2.4, 1.9, 1.1],
        size: 6.0,
        nearest: 2.0,
        strength: 1.0,
    };

    fn energy(sound: &[[f32; 2]]) -> f32 {
        sound.iter().flatten().map(|sample| sample * sample).sum()
    }

    /// A click on the left, and what comes out of the mixer's side in one second.
    fn click(effect: &mut dyn SoundEffect) -> Vec<[f32; 2]> {
        effect.start(48_000);
        let mut sound = vec![[0.0; 2]; 48_000];
        sound[100] = [0.8, 0.0];
        for part in sound.chunks_mut(441) {
            effect.process(part);
        }
        sound
    }

    fn in_a(room: Room, strength: f32) -> Vec<[f32; 2]> {
        let game = GameSounds {
            on: (true, false),
            ..GameSounds::default()
        };
        game.tell(Around { room, strength });
        let effects = game.effects();
        assert!(effects.way.is_none());
        let make = effects.room.expect("the echo is on");
        click(make().as_mut())
    }

    #[test]
    fn a_cave_answers_and_the_sound_itself_stays_what_it_was() {
        let sound = in_a(CAVE, 1.0);
        assert_eq!(sound[100], [0.8, 0.0], "the sound itself");
        let echo = energy(&sound[101..]);
        assert!(echo > 1e-3, "{echo}");
        // Half as strong is a quarter of the energy.
        let half = energy(&in_a(CAVE, 0.5)[101..]);
        assert!((echo / half - 4.0).abs() < 0.1, "{echo} {half}");
        // Both ears hear the room, and it dies away.
        for ear in 0..2 {
            assert!(sound[2000..].iter().any(|at| at[ear].abs() > 1e-4));
        }
        assert!(energy(&sound[36_000..]) < echo / 50.0);
    }

    #[test]
    fn under_the_open_sky_nothing_is_added() {
        for (at, sample) in in_a(Room::OPEN, 1.0).iter().enumerate() {
            let dry = if at == 100 { [0.8, 0.0] } else { [0.0; 2] };
            assert_eq!(*sample, dry, "{at}");
        }
    }

    /// The game's thread holds the room, or has died holding it: the mixer never waits for it.
    #[test]
    fn the_mixer_never_waits_for_the_game() {
        let game = GameSounds {
            on: (true, false),
            ..GameSounds::default()
        };
        let mut effect = game.effects().room.expect("the echo is on")();
        effect.start(48_000);
        let held = game.around.lock().expect("nobody else has it");
        effect.process(&mut [[0.5; 2]; 256]);
        drop(held);
    }

    /// Ears in the middle of the world, and a stone wall across it at z = 4.
    fn behind_a_wall() -> Ways {
        let mut world = fixture::blank_world(2);
        let stone = fixture::state_of("minecraft:stone");
        let (from, to) = (BlockPos::new(-20, 60, 4), BlockPos::new(20, 80, 4));
        fixture::fill(&mut world, from, to, stone);
        let mut ways = Ways::default();
        ways.tick(Some(world), [0.5, 65.6, 0.5]);
        ways
    }

    fn at(x: f64, z: f64) -> DVec3 {
        DVec3::new(x, 64.5, z)
    }

    #[test]
    fn a_wall_muffles_what_is_behind_it_from_the_first_sample() {
        let mut ways = behind_a_wall();
        let mut open = ways.start(at(3.5, 0.5)).expect("a way");
        let mut behind = ways.start(at(0.5, 8.5)).expect("a way");
        let (open, behind) = (click(open.as_mut()), click(behind.as_mut()));
        assert!((energy(&open) - 0.64).abs() < 0.01, "{}", energy(&open));
        assert!(energy(&behind) < 0.2 * energy(&open), "{}", energy(&behind));
        assert!(energy(&behind) > 0.0, "never silent");
        // High sound suffers most.
        let [low, _, high] = ways.sounds[1].heard.walls().gain;
        assert!(low > 1.5 * high, "{low} {high}");
    }

    /// Steps of the player's own are beside the ears, and a block that makes a sound (a chest, a
    /// block that breaks) is not in its own way.
    #[test]
    fn what_has_nothing_in_its_way_stays_clear() {
        let mut ways = behind_a_wall();
        let feet = DVec3::new(0.5, 64.6, 0.5);
        assert!(ways.start(feet).is_none());
        assert!(ways.sounds.is_empty());
        ways.start(at(0.5, 4.5)).expect("the wall's own block");
        let gain = ways.sounds[0].heard.walls().gain;
        assert!(gain.iter().all(|gain| *gain > 0.9), "{gain:?}");
        // No world, no walls.
        ways.tick(None, [0.0; 3]);
        assert!(ways.start(at(0.5, 8.5)).is_none());
    }

    /// The wall goes while something plays behind it, and it is heard. What is over is forgotten.
    #[test]
    fn a_long_sound_follows_the_world() {
        let mut ways = behind_a_wall();
        let song = ways.start(at(0.5, 8.5)).expect("a way");
        let gain = |ways: &Ways| ways.sounds[0].heard.walls().gain[1];
        let before = gain(&ways);
        assert!(before < 0.6, "{before}");
        let ears = ways.ears;
        for _ in 0..40 {
            ways.tick(Some(fixture::blank_world(2)), ears);
        }
        assert!(gain(&ways) > 0.95, "{}", gain(&ways));
        drop(song);
        ways.tick(Some(fixture::blank_world(2)), ears);
        assert!(ways.sounds.is_empty());
    }

    /// A tick's work has a limit however much happens in it.
    #[test]
    fn an_explosion_of_sounds_costs_a_few_looks() {
        let mut ways = behind_a_wall();
        let ears = ways.ears;
        let mut kept = Vec::new();
        for _ in 0..20 {
            let started = (0..100).filter_map(|_| ways.start(at(0.5, 8.5)));
            let started: Vec<_> = started.collect();
            assert_eq!(started.len(), STARTS);
            kept.extend(started);
            let near = ways.near.take();
            ways.tick(near, ears);
            assert!(ways.sounds.len() <= FOLLOWED);
        }
        assert_eq!(ways.sounds.len(), FOLLOWED);
    }

    #[test]
    fn switched_off_the_game_has_no_effects() {
        let effects = GameSounds::default().effects();
        assert!(effects.room.is_none() && effects.way.is_none());
    }
}
