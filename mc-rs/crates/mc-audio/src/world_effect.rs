//! What the world does to the sounds that have a place in it: the echo of the room around the
//! player's ears, which all of them go through together, and whatever is in the way of a single
//! one. The interface, music and everything else without a place stay outside.
//!
//! Without effects nothing of this is in the way: every sound plays on the main track, as ever.

use kira::backend::Backend;
use kira::effect::Effect;
use kira::info::Info;
use kira::sound::{Sound, SoundData};
use kira::track::{TrackBuilder, TrackHandle};
use kira::{AudioManager, Frame, PlaySoundError};
use mc_core::panic_scope::contain;
use mc_math::DVec3;

/// Changes sound while it is mixed.
///
/// [`Self::process`] runs on the audio output's own thread: it may neither wait nor allocate. If
/// it panics, the sound goes on without the effect, and so does the game.
pub trait SoundEffect: Send {
    /// Before the first sound, and again when the output changes its sample rate.
    fn start(&mut self, rate: u32);

    /// The next samples, left and right, to change in place.
    fn process(&mut self, sound: &mut [[f32; 2]]);
}

/// Makes the effect for all sounds of the world together: one for every output the engine opens.
/// It gets silence too, so that whatever still sounds can die away.
pub type MakeRoom = Box<dyn Fn() -> Box<dyn SoundEffect>>;

/// Makes the effect for one sound that starts at this place; `None` when nothing is in its way.
/// Here [`SoundEffect::start`] runs on the output's thread as well.
pub type MakeWay = Box<dyn Fn(DVec3) -> Option<Box<dyn SoundEffect>>>;

/// What the world does to its sounds. Nothing, the default, is vanilla.
#[derive(Default)]
pub struct WorldEffects {
    /// For all of them together.
    pub room: Option<MakeRoom>,
    /// For each of them.
    pub way: Option<MakeWay>,
}

/// The effects that are wanted, and the room's place in the mix of the output that is open.
#[derive(Default)]
pub(crate) struct WorldSounds {
    effects: WorldEffects,
    room: Option<TrackHandle>,
}

impl WorldSounds {
    /// From now on these effects are wanted.
    pub(crate) fn set<B: Backend>(
        &mut self,
        effects: WorldEffects,
        output: Option<&mut AudioManager<B>>,
    ) {
        self.effects = effects;
        self.open(output);
    }

    /// Another output is open now, or none: it gets a room of its own. What plays in the old one
    /// plays to its end there.
    pub(crate) fn open<B: Backend>(&mut self, output: Option<&mut AudioManager<B>>) {
        self.room = None;
        let (Some(make), Some(output)) = (&self.effects.room, output) else {
            return;
        };
        let track = TrackBuilder::new()
            .persist_until_sounds_finish(true)
            .with_built_effect(Box::new(Through(Some(make()))));
        match output.add_sub_track(track) {
            Ok(track) => self.room = Some(track),
            Err(error) => {
                tracing::warn!(?error, "the world's sounds stay without their room");
            }
        }
    }

    /// Starts a sound on `output`. One with a place goes its way through the world.
    pub(crate) fn play<B: Backend, D: SoundData>(
        &mut self,
        output: &mut AudioManager<B>,
        sound: D,
        place: Option<DVec3>,
    ) -> Result<D::Handle, PlaySoundError<D::Error>> {
        let Some(place) = place else {
            return output.play(sound);
        };
        let way = self.effects.way.as_ref().and_then(|make| make(place));
        match (way, &mut self.room) {
            (Some(way), Some(room)) => room.play(OnItsWay { sound, way }),
            (Some(way), None) => output.play(OnItsWay { sound, way }),
            (None, Some(room)) => room.play(sound),
            (None, None) => output.play(sound),
        }
    }
}

/// How many samples an effect gets at a time.
const BLOCK: usize = 128;

/// A [`SoundEffect`] as the mixer knows effects; `None` once it has panicked.
struct Through(Option<Box<dyn SoundEffect>>);

impl Through {
    fn contained(&mut self, work: impl FnOnce(&mut dyn SoundEffect)) {
        let Some(effect) = &mut self.0 else {
            return;
        };
        if contain(|| work(effect.as_mut())).is_err() {
            self.0 = None;
        }
    }

    fn start(&mut self, rate: u32) {
        self.contained(|effect| effect.start(rate));
    }

    fn change(&mut self, sound: &mut [Frame]) {
        for frames in sound.chunks_mut(BLOCK) {
            let mut block = [[0.0; 2]; BLOCK];
            let block = &mut block[..frames.len()];
            for (sample, frame) in block.iter_mut().zip(&*frames) {
                *sample = [frame.left, frame.right];
            }
            self.contained(|effect| effect.process(block));
            if self.0.is_none() {
                return;
            }
            for (frame, sample) in frames.iter_mut().zip(&*block) {
                *frame = Frame::new(sample[0], sample[1]);
            }
        }
    }
}

impl Effect for Through {
    fn init(&mut self, sample_rate: u32, _internal_buffer_size: usize) {
        self.start(sample_rate);
    }

    fn on_change_sample_rate(&mut self, sample_rate: u32) {
        self.start(sample_rate);
    }

    fn process(&mut self, input: &mut [Frame], _dt: f64, _info: &Info) {
        self.change(input);
    }
}

/// A sound, and what the way to the listener does to it.
struct OnItsWay<D> {
    sound: D,
    way: Box<dyn SoundEffect>,
}

impl<D: SoundData> SoundData for OnItsWay<D> {
    type Error = D::Error;
    type Handle = D::Handle;

    fn into_sound(self) -> Result<(Box<dyn Sound>, D::Handle), D::Error> {
        let (sound, handle) = self.sound.into_sound()?;
        let sound = Underway {
            sound,
            way: Through(Some(self.way)),
            rate: 0,
        };
        Ok((Box::new(sound), handle))
    }
}

/// The mixer's side of [`OnItsWay`].
struct Underway {
    sound: Box<dyn Sound>,
    way: Through,
    /// The sample rate the way knows; 0 before the first sample.
    rate: u32,
}

impl Sound for Underway {
    fn on_start_processing(&mut self) {
        self.sound.on_start_processing();
    }

    fn process(&mut self, out: &mut [Frame], dt: f64, info: &Info) {
        self.sound.process(out, dt, info);
        let rate = (1.0 / dt).round() as u32;
        if rate != self.rate {
            self.rate = rate;
            self.way.start(rate);
        }
        self.way.change(out);
    }

    fn finished(&self) -> bool {
        self.sound.finished()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Notes the sample rates it is told, halves what it gets, and panics when it is asked to.
    #[derive(Default)]
    struct Half {
        rates: Arc<Mutex<Vec<u32>>>,
        panics: bool,
    }

    impl SoundEffect for Half {
        fn start(&mut self, rate: u32) {
            self.rates.lock().unwrap().push(rate);
        }

        fn process(&mut self, sound: &mut [[f32; 2]]) {
            assert!(sound.len() <= BLOCK);
            for sample in sound.iter_mut().flatten() {
                *sample /= 2.0;
            }
            assert!(!self.panics, "a bug in the effect");
        }
    }

    /// Counts up on the left and down on the right, for `left` samples.
    struct Ramp {
        at: usize,
        left: usize,
    }

    impl Sound for Ramp {
        fn process(&mut self, out: &mut [Frame], _dt: f64, _info: &Info) {
            for frame in out {
                *frame = ramp(self.at);
                self.at += 1;
            }
        }

        fn finished(&self) -> bool {
            self.at >= self.left
        }
    }

    impl SoundData for Ramp {
        type Error = ();
        type Handle = &'static str;

        fn into_sound(self) -> Result<(Box<dyn Sound>, &'static str), ()> {
            Ok((Box::new(self), "its handle"))
        }
    }

    fn ramp(at: usize) -> Frame {
        Frame::new(at as f32, -(at as f32))
    }

    #[test]
    fn an_effect_gets_every_sample_once_in_small_blocks() {
        let effect = Half::default();
        let rates = Arc::clone(&effect.rates);
        let mut through = Through(Some(Box::new(effect)));
        through.init(48_000, 128);
        through.on_change_sample_rate(44_100);
        assert_eq!(*rates.lock().unwrap(), [48_000, 44_100]);
        for frames in [0, 1, 127, 128, 129, 1000] {
            let mut sound: Vec<Frame> = (0..frames).map(ramp).collect();
            through.change(&mut sound);
            for (at, frame) in sound.iter().enumerate() {
                assert_eq!(*frame, ramp(at) * 0.5);
            }
        }
    }

    /// The block in which it panics, and everything after it, stay as they were.
    #[test]
    fn an_effect_that_panics_is_out_of_the_way() {
        let mut through = Through(Some(Box::new(Half {
            panics: true,
            ..Half::default()
        })));
        for _ in 0..2 {
            let mut sound: Vec<Frame> = (0..300).map(ramp).collect();
            through.change(&mut sound);
            assert!(sound.iter().enumerate().all(|(at, f)| *f == ramp(at)));
            assert!(through.0.is_none());
        }
        through.start(44_100);
    }

    /// The sound itself, its end and its handle are the same; only what comes out goes through
    /// the way, which learns the sample rate first.
    #[test]
    fn a_sound_on_its_way_is_the_same_sound() {
        let way = Half::default();
        let rates = Arc::clone(&way.rates);
        let sound = OnItsWay {
            sound: Ramp { at: 0, left: 300 },
            way: Box::new(way),
        };
        let (mut sound, handle) = sound.into_sound().expect("a sound");
        assert_eq!(handle, "its handle");
        let info = kira::info::MockInfoBuilder::new().build();
        let mut out = [Frame::ZERO; 200];
        for round in 0..2 {
            assert!(!sound.finished());
            sound.on_start_processing();
            sound.process(&mut out, 1.0 / 44_100.0, &info);
            for (at, frame) in out.iter().enumerate() {
                assert_eq!(*frame, ramp(round * out.len() + at) * 0.5);
            }
        }
        assert!(sound.finished());
        assert_eq!(*rates.lock().unwrap(), [44_100], "once");
        sound.process(&mut out, 1.0 / 48_000.0, &info);
        assert_eq!(*rates.lock().unwrap(), [44_100, 48_000]);
    }
}
