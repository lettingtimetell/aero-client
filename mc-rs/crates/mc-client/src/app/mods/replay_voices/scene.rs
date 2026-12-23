//! Where the heads of a replay's speakers are, and what stands between them and the ears.
//!
//! None of it is kept in the replay: the bodies and the world are the ones it shows, so a voice
//! comes from where its speaker is on the screen, for the free camera too. The recorded player's
//! own voice comes from their head. A speaker who was too far away to have a body speaks from where
//! the server said.

use mc_math::BlockPos;
use mc_replay::voice::Reason;
use mc_replay::ReplayTime;
use mc_voice::acoustics::{Listener, Place, Scene, Surroundings};

use super::super::super::{tracked_eye_position, Client};
use super::super::tw_replay_play::ReplayCameraPose;
use super::{ReplaySpeaker, TalksNow};

/// How much replay time lies between two looks at the rooms and the walls: a game tick, as for
/// live voices.
const STEP: i64 = 50_000;
/// After a longer break than this the last looks count for nothing.
const LONG_AGO: i64 = 1_000_000;
/// How many looks a new place gets at once: what the first ones find is rough.
const LOOKS_AT_ONCE: usize = 8;
/// Whoever speaks so long before or after now has a place: it is known before the first word, and
/// the echo of the last one still comes from it.
const BEFORE: i64 = 300_000;
const AHEAD: i64 = 600_000;

/// Whose ears hear the voices of a replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Ears {
    /// The camera's, wherever it is.
    #[default]
    Camera,
    /// Those of the player who recorded.
    Recorder,
}

/// Follows the heads, a small step of the work at a time.
#[derive(Debug, Default)]
pub(crate) struct Scenes {
    surroundings: Surroundings,
    /// The replay time of the last look.
    looked: Option<i64>,
    /// Who speaks around now, and where their heads are.
    talks: Vec<TalksNow>,
    places: Vec<Place>,
    /// Who had a place at the last look.
    placed: Vec<u16>,
    scene: Scene,
}

impl Scenes {
    /// The scene as of the last [`Client::replay_voice_scene`].
    pub(crate) fn scene(&self) -> &Scene {
        &self.scene
    }

    /// Everything is new: another replay.
    pub(crate) fn clear(&mut self) {
        *self = Scenes::default();
    }

    /// How many looks are due at `time` with the heads that are in `places`.
    fn looks_due(&mut self, time: i64) -> usize {
        let since = self.looked.map(|last| time - last);
        if since.is_none_or(|since| !(0..=LONG_AGO).contains(&since)) {
            self.surroundings.clear();
            return LOOKS_AT_ONCE;
        }
        let same = self.placed.len() == self.places.len()
            && std::iter::zip(&self.placed, &self.places).all(|(id, place)| *id == place.id);
        usize::from(!same || since.is_some_and(|since| since >= STEP))
    }
}

fn listener_of(pose: &ReplayCameraPose) -> Listener {
    Listener {
        position: pose.pos.to_array(),
        yaw: pose.yaw,
        pitch: pose.pitch,
    }
}

impl Client {
    /// Look at the world as the watched replay shows it now: the ears in every call, the heads and
    /// the walls when a step is due. False if there is nothing to look at yet; the scene in
    /// `scenes` is the one from before then.
    pub(crate) fn replay_voice_scene(&self, scenes: &mut Scenes, ears: Ears) -> bool {
        let (Some((voices, records)), Some(session)) = (self.replay_voices(), &self.session) else {
            return false;
        };
        let now = self.replay_time();
        let pose = match ears {
            Ears::Camera => self.replay_last_camera(),
            Ears::Recorder => self
                .replay_camera_at(now)
                .or_else(|| self.replay_last_camera()),
        };
        let Some(listener) = pose.as_ref().map(listener_of) else {
            return false;
        };
        scenes.scene.listener = listener;
        let time = now as i64;
        voices.who_talks(records, time - BEFORE, time + AHEAD, &mut scenes.talks);
        scenes.places.clear();
        for talk in &scenes.talks {
            let placed = match talk.reason {
                Reason::Nearby => true,
                Reason::Group => false,
                Reason::Announcement => talk.position.is_some(),
            };
            let speaker = &voices.speakers()[usize::from(talk.speaker)];
            let head = placed
                .then(|| self.replay_head(speaker, now))
                .flatten()
                .or_else(|| Some(talk.position?.map(f64::from)));
            if let (true, Some(position)) = (placed, head) {
                scenes.places.push(Place {
                    id: talk.speaker,
                    position,
                });
            }
        }
        if scenes.places.is_empty() {
            // The next one who speaks gets a fresh look.
            scenes.scene.speakers.clear();
            scenes.placed.clear();
            return true;
        }
        let world = session.world();
        let blocks = |x: i32, y: i32, z: i32| world.block_at(BlockPos::new(x, y, z)).id;
        for _ in 0..scenes.looks_due(time) {
            scenes.scene = scenes.surroundings.step(&blocks, listener, &scenes.places);
            scenes.looked = Some(time);
        }
        scenes.placed.clear();
        scenes
            .placed
            .extend(scenes.places.iter().map(|place| place.id));
        // The heads move between the looks too.
        for (speaker, place) in std::iter::zip(&mut scenes.scene.speakers, &scenes.places) {
            if speaker.id == place.id {
                speaker.position = place.position;
            }
        }
        true
    }

    /// The head of `speaker` as it is drawn now, if they have a body in the world.
    fn replay_head(&self, speaker: &ReplaySpeaker, now: ReplayTime) -> Option<[f64; 3]> {
        if speaker.is_own() {
            return Some(self.replay_camera_at(now)?.pos.to_array());
        }
        let session = self.session.as_ref()?;
        let entities = &session.state().entities;
        let named = speaker
            .entity_at(now)
            .and_then(|entity| entities.get(entity))
            // Only a player: the number could be something else's by now.
            .filter(|tracked| tracked.player_username().is_some())
            .or_else(|| {
                // They got another body, and the voice chat said so a moment later.
                let same = |name: Option<&str>| name == Some(speaker.name.as_str());
                let mut all = entities.players().map(|(_, tracked)| tracked);
                all.find(|tracked| same(tracked.player_username()))
            })?;
        let world = session.world();
        // As high above the drawn feet as above those of the last tick.
        let height = tracked_eye_position(world, named)? - named.position(world);
        let feet = named.render_position(world, self.replay_partial()?);
        Some((feet + height).to_array())
    }
}
