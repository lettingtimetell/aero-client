//! Where the player's ears and the voices are, and the world around them.
//!
//! The ears are the camera's: in third person a voice comes from where it is on the screen. A
//! speaker is where their entity stands; for one who is too far away to have an entity here, the
//! server names the place.

use mc_core::panic_scope::contain;
use mc_math::BlockPos;
use mc_render::Camera;
use mc_voice::acoustics::{
    Blocks, Listener, Place, Room, Scene, SpeakerScene, Surroundings, Walls,
};

use super::super::super::{tracked_eye_position, Client};
use super::{hud, VoiceState};

/// The camera's ears.
fn ears(camera: &Camera) -> Listener {
    Listener {
        position: [camera.pos.x, camera.pos.y, camera.pos.z],
        yaw: camera.yaw,
        pitch: camera.pitch,
    }
}

/// What the world does to the voices from `places` now. A bug in there costs the echo and the walls,
/// never the game, and is not met again every tick: then it is all as in an open field, and only
/// where the voices come from is still true.
fn look_around(
    surroundings: &mut Option<Surroundings>,
    blocks: &impl Blocks,
    ears: Listener,
    places: &[Place],
) -> Scene {
    if let Some(known) = surroundings {
        if let Ok(scene) = contain(|| known.step(blocks, ears, places)) {
            return scene;
        }
        *surroundings = None;
    }
    let in_the_open = |place: &Place| SpeakerScene {
        id: place.id,
        position: place.position,
        walls: Walls::NONE,
        room: Room::OPEN,
    };
    Scene {
        listener: ears,
        room: Room::OPEN,
        speakers: places.iter().map(in_the_open).collect(),
    }
}

impl Client {
    /// The ears are where the camera is, and whoever talks as loud as they are now.
    pub(super) fn voice_turn_the_ears(&mut self, camera: &Camera) {
        let needed = self.voice.is_connected() || self.voice.game_sounds.are_changed();
        if !(self.voice.is_on() && needed) {
            return;
        }
        mc_core::profile_scope!("client.voice_frame");
        let voice = &mut self.voice;
        voice.ears = ears(camera);
        voice.chat.set_listener(voice.ears);
        hud::follow(&mut voice.heard, &voice.chat, &voice.kept, false);
    }

    /// Once per world tick while somebody is heard whose place matters, or while the game's own
    /// sounds echo: the heads of everybody who talks, and a small step of the work on the room
    /// around the ears and the walls between.
    pub(super) fn voice_set_scene(&mut self) {
        let Some(session) = &self.session else {
            return;
        };
        let (world, entities) = (session.world(), &session.state().entities);
        let VoiceState {
            chat,
            surroundings,
            room,
            places,
            ears,
            ..
        } = &mut *self.voice;
        places.clear();
        for talking in chat.talking().iter().filter(|talking| talking.range > 0) {
            let head = chat
                .player(talking.id)
                .and_then(|player| entities.get(player.entity))
                // Only a player: the server's number could name something else by now.
                .filter(|tracked| tracked.player_username().is_some())
                .and_then(|tracked| tracked_eye_position(world, tracked))
                .map(|head| [head.x, head.y, head.z])
                .or_else(|| Some(talking.position?.map(f64::from)));
            if let Some(position) = head {
                // One place per speaker, also for somebody heard near and in a group.
                if places.iter().all(|place| place.id != talking.id) {
                    places.push(Place {
                        id: talking.id,
                        position,
                    });
                }
            }
        }
        mc_core::profile_scope!("client.voice_surroundings");
        let blocks = |x: i32, y: i32, z: i32| world.block_at(BlockPos::new(x, y, z)).id;
        let scene = look_around(surroundings, &blocks, *ears, places);
        *room = scene.room;
        chat.set_scene(scene);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// The voice still comes from where the speaker is, and the broken part is asked no more.
    #[test]
    fn a_bug_in_the_rooms_sound_costs_only_the_rooms_sound() {
        let looks = Cell::new(0);
        let broken = |_x: i32, _y: i32, _z: i32| -> u16 {
            looks.set(looks.get() + 1);
            panic!("a bug");
        };
        let ears = Listener {
            position: [0.5, 65.6, 0.5],
            ..Listener::default()
        };
        let places = [Place {
            id: 7,
            position: [4.5, 65.6, 0.5],
        }];
        let mut surroundings = Some(Surroundings::new());
        for _ in 0..3 {
            let scene = look_around(&mut surroundings, &broken, ears, &places);
            assert_eq!((scene.listener, scene.room), (ears, Room::OPEN));
            let speaker = &scene.speakers[0];
            assert_eq!((speaker.id, speaker.position), (7, places[0].position));
            assert_eq!(speaker.walls, Walls::NONE);
        }
        assert_eq!(looks.get(), 1);
        // A stone cellar and nothing broken: a room.
        let cellar = |x: i32, y: i32, z: i32| {
            let inside = |at: i32, from: i32, to: i32| (from..to).contains(&at);
            let air = inside(x, -3, 7) && inside(y, 64, 68) && inside(z, -3, 4);
            u16::from(!air) << 4
        };
        let mut surroundings = Some(Surroundings::new());
        let mut room = Room::OPEN;
        for _ in 0..20 {
            room = look_around(&mut surroundings, &cellar, ears, &places).room;
        }
        assert!(room.strength > 0.9, "{room:?}");
    }
}
