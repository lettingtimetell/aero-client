//! The voices of a replay in the client that shows it: whose head is where, what stands between it
//! and the ears, and what the screen says about who talks. Nothing is drawn; the camera is put
//! where a frame would have it. Test-only; needs the vanilla jar (`MC_JARS_DIR`).

use mc_math::DVec3;
use mc_physics::state::{MoveInput, PhysicsState};
use mc_protocol::chunk::{extracted_data_size, ChunkData};
use mc_protocol::play::{s2c, S2CPlay};
use mc_protocol::v5::{self, S2CPlay5};
use mc_protocol::{Angle, PacketBuffer};
use mc_render::Camera;
use mc_replay::voice::{Group, Person, Reason, Roster, Speaker, VoiceFrame};
use mc_replay::{Record, ReplayMeta, ReplayTime, StreamId};
use mc_version::GameVersion;
use mc_voice::acoustics::{Scene, SpeakerScene};
use uuid::Uuid;

use super::super::super::Client;
use super::super::tw_replay_play::codec::{
    FrameRecord, KeyRecord, PlayerStateRecord, TickRecord, KIND_FRAME, KIND_TICK,
};
use super::super::tw_replay_play::ReplayCameraMode;
use super::super::x9_aa::LOCAL_PLAYER_KEY;
use super::scene::{Ears, Scenes};
use super::tests::{frame, person, record, roster_records, tone_packets, KIM, ROBIN};
use crate::app::config::{ClientConfig, LoginMode};

const TICK_US: ReplayTime = 50_000;
const SECOND: ReplayTime = 1_000_000;
const SECONDS: u64 = 10;
/// Somebody without a body, who talks in a group.
const SAM: Speaker = Speaker::Number(9);
const GROUP: u16 = 3;
/// The speakers' numbers in the replay: in this order they begin.
const ROBINS: u16 = 0;
const KIMS: u16 = 1;
const ALEX: u16 = 2;
/// The bodies' numbers; Kim gets another one.
const ROBINS_BODY: i32 = 11;
const KIMS_BODIES: [i32; 2] = [12, 22];
/// Where the bodies stand. There is a wall between Kim and the others.
const ALEX_AT: DVec3 = DVec3::new(8.5, 65.0, 3.5);
const ROBIN_AT: [DVec3; 2] = [DVec3::new(8.5, 65.0, 8.5), DVec3::new(2.5, 65.0, 10.5)];
const KIM_AT: [DVec3; 2] = [DVec3::new(14.5, 65.0, 8.5), DVec3::new(14.5, 65.0, 2.5)];
/// Where the server said Robin is; it counts only while he has no body.
const ROBIN_SAID: [f32; 3] = [60.0, 66.0, 40.0];
const EYES: DVec3 = DVec3::new(0.0, 1.62, 0.0);

/// What the server of the recording sends.
#[derive(Clone, Copy)]
enum Sent {
    Join,
    /// A stone floor at y 64, and in the columns at x 0 a wall on it, from north to south.
    Column(i32, i32),
    Stand,
    /// A player gets a body: its number, whose it is, their name in the player list, their feet.
    Body(i32, Speaker, &'static str, DVec3),
    Walks(i32, DVec3),
    Gone(i32),
}

/// The block ids of a column at y 64 to 79, in the order the server sends them.
fn blocks(chunk_x: i32) -> impl Iterator<Item = u8> {
    let at = move |y: i32, x: i32| y == 0 || chunk_x == 0 && (11..=12).contains(&x);
    let floor = move |y| (0..256).map(move |n| u8::from(at(y, n % 16)));
    (0..16).flat_map(floor)
}

/// A place as packets have it.
fn wire(at: DVec3) -> [i32; 3] {
    [at.x, at.y, at.z].map(|value| (value * 32.0).floor() as i32)
}

fn account(speaker: Speaker) -> Uuid {
    match speaker {
        Speaker::Account(account) => Uuid::from_u128(account),
        _ => unreachable!("only accounts have bodies here"),
    }
}

impl Sent {
    fn to_1_8_9(self) -> Vec<S2CPlay> {
        let angle = Angle(0);
        vec![match self {
            Sent::Join => S2CPlay::JoinGame(s2c::JoinGame {
                entity_id: 7,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 1,
                max_players: 20,
                level_type: "default".into(),
                reduced_debug_info: false,
            }),
            Sent::Column(chunk_x, chunk_z) => {
                let mut data = Vec::with_capacity(extracted_data_size(1, true, true));
                for id in blocks(chunk_x) {
                    data.extend_from_slice(&(u16::from(id) << 4).to_le_bytes());
                }
                // Dark, and plains.
                data.resize(data.len() + 2 * 2048, 0);
                data.resize(data.len() + 256, 1);
                S2CPlay::ChunkData(ChunkData {
                    chunk_x,
                    chunk_z,
                    ground_up_continuous: true,
                    primary_bit_mask: 1 << 4,
                    data,
                })
            }
            Sent::Stand => S2CPlay::PlayerPositionLook(s2c::PlayerPositionLook {
                x: ALEX_AT.x,
                y: ALEX_AT.y,
                z: ALEX_AT.z,
                yaw: 0.0,
                pitch: 0.0,
                flags: 0,
            }),
            Sent::Body(entity_id, whose, name, at) => {
                let entry = s2c::AddPlayerEntry {
                    uuid: account(whose),
                    username: name.to_owned(),
                    properties: Vec::new(),
                    game_mode: s2c::GameMode::Survival,
                    ping: 0,
                    display_name: None,
                };
                let [x, y, z] = wire(at);
                return vec![
                    S2CPlay::PlayerListItem(s2c::PlayerListItem::AddPlayer(vec![entry])),
                    S2CPlay::SpawnPlayer(s2c::SpawnPlayer {
                        entity_id,
                        player_uuid: account(whose),
                        x,
                        y,
                        z,
                        yaw: angle,
                        pitch: angle,
                        current_item: 0,
                        metadata: Vec::new(),
                    }),
                ];
            }
            Sent::Walks(entity_id, at) => {
                let [x, y, z] = wire(at);
                S2CPlay::EntityTeleport(s2c::EntityTeleport {
                    entity_id,
                    x,
                    y,
                    z,
                    yaw: angle,
                    pitch: angle,
                    on_ground: true,
                })
            }
            Sent::Gone(body) => S2CPlay::DestroyEntities(s2c::DestroyEntities {
                entity_ids: vec![body],
            }),
        }]
    }

    fn to_1_7_10(self) -> Vec<S2CPlay5> {
        let angle = Angle(0);
        vec![match self {
            Sent::Join => S2CPlay5::JoinGame(v5::s2c::JoinGame {
                entity_id: 7,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 1,
                max_players: 20,
                level_type: "default".into(),
            }),
            Sent::Column(chunk_x, chunk_z) => {
                let mut data: Vec<u8> = blocks(chunk_x).collect();
                // The metadata and both lights, then the biomes.
                data.resize(data.len() + 3 * 2048, 0);
                data.resize(data.len() + 256, 1);
                S2CPlay5::ChunkData(v5::chunk::ChunkData::from_raw(
                    chunk_x,
                    chunk_z,
                    true,
                    1 << 4,
                    0,
                    &data,
                ))
            }
            Sent::Stand => S2CPlay5::PlayerPosLook(v5::s2c::PlayerPosLook {
                x: ALEX_AT.x,
                y: ALEX_AT.y + EYES.y,
                z: ALEX_AT.z,
                yaw: 0.0,
                pitch: 0.0,
                on_ground: false,
            }),
            Sent::Body(entity_id, whose, name, at) => {
                let [x, y, z] = wire(at);
                let name = name.to_owned();
                return vec![
                    S2CPlay5::PlayerListItem(v5::s2c::PlayerListItem {
                        name: name.clone(),
                        online: true,
                        ping: 0,
                    }),
                    S2CPlay5::SpawnPlayer(v5::s2c::SpawnPlayer {
                        entity_id,
                        uuid: account(whose),
                        name,
                        properties: Vec::new(),
                        x,
                        y,
                        z,
                        yaw: angle,
                        pitch: angle,
                        current_item: 0,
                        metadata: Vec::new(),
                    }),
                ];
            }
            Sent::Walks(entity_id, at) => {
                let [x, y, z] = wire(at);
                S2CPlay5::EntityTeleport(v5::s2c::EntityTeleport {
                    entity_id,
                    x,
                    y,
                    z,
                    yaw: angle,
                    pitch: angle,
                })
            }
            Sent::Gone(body) => S2CPlay5::DestroyEntities(v5::s2c::DestroyEntities {
                entity_ids: vec![body],
            }),
        }]
    }

    /// As the recorder writes it on a connection of `version`: the id, then the body.
    fn records(self, time: ReplayTime, version: GameVersion) -> Vec<Record> {
        let packed = |write: &dyn Fn(&mut PacketBuffer)| {
            let mut buf = PacketBuffer::new();
            write(&mut buf);
            Record {
                time,
                stream: StreamId::Packet,
                payload: buf.as_slice().to_vec(),
            }
        };
        if version.is_1_7_10() {
            let sent = self.to_1_7_10();
            sent.iter()
                .map(|packet| {
                    packed(&|buf| {
                        buf.write_varint(packet.id());
                        packet.write(buf);
                    })
                })
                .collect()
        } else {
            let sent = self.to_1_8_9();
            sent.iter()
                .map(|packet| {
                    packed(&|buf| {
                        buf.write_varint(packet.id());
                        packet.write(buf);
                    })
                })
                .collect()
        }
    }
}

/// Everybody talks: Robin, who walks away at 3 s and loses his body at 6 s, and Kim behind the
/// wall, who gets another body at 7 s, all the time; Alex, who records, from 1 s to 2 s; Sam in a
/// group from 4 s to 5 s.
fn recording(version: GameVersion) -> Vec<Record> {
    let mut out = Vec::new();
    let mut send = |time, sent: Sent| out.extend(sent.records(time, version));
    send(0, Sent::Join);
    for x in -1..=1 {
        for z in -1..=1 {
            send(0, Sent::Column(x, z));
        }
    }
    send(0, Sent::Stand);
    send(0, Sent::Body(ROBINS_BODY, ROBIN, "Robin", ROBIN_AT[0]));
    send(0, Sent::Body(KIMS_BODIES[0], KIM, "Kim", KIM_AT[0]));
    send(3 * SECOND, Sent::Walks(ROBINS_BODY, ROBIN_AT[1]));
    send(6 * SECOND, Sent::Gone(ROBINS_BODY));
    send(7 * SECOND, Sent::Gone(KIMS_BODIES[0]));
    send(
        7 * SECOND,
        Sent::Body(KIMS_BODIES[1], KIM, "Kim", KIM_AT[1]),
    );
    let alex = PlayerStateRecord::capture(&PhysicsState::new_player(ALEX_AT));
    for tick in 0..SECONDS * 20 {
        let time = tick * TICK_US;
        out.push(Record {
            time,
            stream: StreamId::Client(KIND_TICK),
            payload: TickRecord {
                client_tick: tick,
                input_allowed: true,
                keys: KeyRecord::default(),
                input: MoveInput::default(),
                third_person_view: 0,
                held_slot: 0,
                player: Some(alex),
            }
            .encode(),
        });
        for third in 0..3 {
            out.push(Record {
                time: time + third * TICK_US / 3,
                stream: StreamId::Client(KIND_FRAME),
                payload: FrameRecord {
                    client_tick: tick,
                    partial: third as f32 / 3.0,
                    yaw: 30.0,
                    pitch: 10.0,
                    zoom: 1.0,
                    flags: 0,
                    glint_step_ms: 16,
                    vignette: None,
                    sub: None,
                }
                .encode(),
            });
        }
    }

    let mut there = Roster::default();
    there.people.insert(Speaker::Own, person("Alex", 7));
    // The player list has another name for Robin on 1.8.9.
    there.people.insert(ROBIN, person("Rob", ROBINS_BODY));
    there.people.insert(KIM, person("Kim", KIMS_BODIES[0]));
    let sam = Person {
        entity: None,
        ..person("Sam", 0)
    };
    there.people.insert(SAM, sam);
    let group = Group {
        name: "Blue".to_owned(),
        ..Group::default()
    };
    there.groups.insert(GROUP, group);
    out.extend(roster_records(0, &there));
    let tone = tone_packets(400.0, 0.3, 0.2);
    for n in 0..450u16 {
        let time = SECOND / 2 + u64::from(n) * 20_000;
        let packet = &tone[usize::from(n) % tone.len()];
        let robin = VoiceFrame {
            position: Some(ROBIN_SAID),
            packet,
            ..frame(ROBIN, n)
        };
        out.push(record(time, &robin));
        out.push(record(
            time,
            &VoiceFrame {
                packet,
                ..frame(KIM, n)
            },
        ));
        if (SECOND..2 * SECOND).contains(&time) {
            let own = frame(Speaker::Own, n);
            out.push(record(time, &VoiceFrame { packet, ..own }));
        }
        if (4 * SECOND..5 * SECOND).contains(&time) {
            let sam = VoiceFrame {
                reason: Reason::Group,
                group: GROUP,
                range: 0,
                packet,
                ..frame(SAM, n)
            };
            out.push(record(time, &sam));
        }
    }
    out.sort_by_key(|record| record.time);
    out
}

/// The client that shows the recording.
struct Watching {
    client: Client,
    camera: Camera,
    scenes: Scenes,
    _dir: tempfile::TempDir,
}

impl Watching {
    /// `None` without the vanilla jar.
    fn new(version: GameVersion) -> Option<Watching> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
            return None;
        }
        let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        client.set_skin_downloads(false);
        let meta = ReplayMeta {
            protocol: version.protocol(),
            duration: SECONDS * SECOND,
            player_name: "Alex".to_owned(),
            ..ReplayMeta::default()
        };
        client
            .replay_open_records(meta, recording(version))
            .expect("the replay opens");
        client.replay_set_camera_mode(ReplayCameraMode::Free);
        // As the viewer does when it opens.
        client.nw_re_channels();
        Some(Watching {
            client,
            camera: Camera::default(),
            scenes: Scenes::default(),
            _dir: dir,
        })
    }

    /// The part of a frame at `seconds` that is about voices; the free camera is at `eye`.
    fn show(&mut self, seconds: f64, eye: DVec3) {
        let partial = self
            .client
            .replay_render_at((seconds * 1e6).round() as ReplayTime);
        self.client.replay_set_free_camera(eye, -90.0, 5.0);
        self.client.tw_rb_frame_begin(partial);
        self.client.tw_rb_camera(&mut self.camera);
        self.client.nw_re_voice_frame();
        self.client.tw_rb_frame_end();
        self.client.voice_fill_hud();
    }

    /// Where the voices come from at `seconds`, for the free camera at `eye`.
    fn scene(&mut self, seconds: f64, eye: DVec3, ears: Ears) -> Scene {
        self.show(seconds, eye);
        assert!(self.client.replay_voice_scene(&mut self.scenes, ears));
        self.scenes.scene().clone()
    }

    /// What the list on the screen says, and whether there is a speaker beside a body's name.
    fn shown(&self) -> Vec<(&str, &str)> {
        let talking = self.client.mods.hud_data.voice.talking.iter();
        talking
            .map(|talker| (talker.name.as_str(), talker.how.as_str()))
            .collect()
    }

    fn has_mark(&self, body: i32) -> bool {
        let mark = self.client.voice.speaker_beside(body);
        mark.is_some_and(|(level, _)| {
            assert!(level > 0.1, "a tone is not silent: {level}");
            true
        })
    }
}

fn speaker(scene: &Scene, id: u16) -> Option<SpeakerScene> {
    scene
        .speakers
        .iter()
        .find(|speaker| speaker.id == id)
        .copied()
}

/// Whether a voice comes from the head of somebody whose feet are at `feet`.
fn comes_from(voice: Option<SpeakerScene>, feet: DVec3) -> bool {
    let voice = voice.expect("they talk");
    let away = DVec3::from_array(voice.position) - (feet + EYES);
    // Packets have places in steps of 1/32 of a block, and 1.7.10 lifts them by half a step.
    away.abs().max_element() < 0.05
}

/// A voice comes from the body that the replay shows, wherever the camera is, and what stands
/// between the two muffles it.
#[test]
fn a_voice_comes_from_the_body_the_replay_shows() {
    for version in [GameVersion::V1_8_9, GameVersion::V1_7_10] {
        let Some(mut replay) = Watching::new(version) else {
            return;
        };
        // On the side of Robin and Alex, and on Kim's.
        let here = DVec3::new(8.5, 66.6, 14.5);
        let there = DVec3::new(14.5, 66.6, 14.5);

        let scene = replay.scene(1.5, here, Ears::Camera);
        assert_eq!(scene.listener.position, here.to_array());
        assert_eq!((scene.listener.yaw, scene.listener.pitch), (-90.0, 5.0));
        let [robin, kim, alex] = [ROBINS, KIMS, ALEX].map(|id| speaker(&scene, id));
        assert!(comes_from(robin, ROBIN_AT[0]), "{version:?} {robin:?}");
        assert!(comes_from(kim, KIM_AT[0]), "{version:?} {kim:?}");
        assert!(comes_from(alex, ALEX_AT), "{version:?} {alex:?}");
        let gain = |voice: Option<SpeakerScene>| voice.expect("they talk").walls.gain;
        assert!(gain(robin)[2] > 0.99 && gain(kim)[2] < 0.3, "{scene:?}");

        let scene = replay.scene(1.6, there, Ears::Camera);
        // The camera flew over the wall: what it hears of the walls glides there.
        let scene = (0..60).fold(scene, |_, n| {
            replay.scene(1.6 + f64::from(n) * 0.05, there, Ears::Camera)
        });
        let [robin, kim] = [ROBINS, KIMS].map(|id| speaker(&scene, id));
        assert!(gain(robin)[2] < 0.3 && gain(kim)[2] > 0.9, "{scene:?}");

        // The recorded player's ears are where the recorded player is.
        let scene = replay.scene(1.5, there, Ears::Recorder);
        assert_eq!(scene.listener.position, (ALEX_AT + EYES).to_array());
        assert_eq!((scene.listener.yaw, scene.listener.pitch), (30.0, 10.0));
        let kim = speaker(&scene, KIMS);
        assert!(comes_from(kim, KIM_AT[0]) && gain(kim)[2] < 0.3);

        // Robin walked. Nobody has a place in a group, and nobody in silence.
        let scene = replay.scene(4.5, here, Ears::Camera);
        assert!(comes_from(speaker(&scene, ROBINS), ROBIN_AT[1]));
        assert_eq!(scene.speakers.len(), 2, "{scene:?}");
        // Back in time he stands where he stood.
        let scene = replay.scene(2.5, here, Ears::Camera);
        assert!(comes_from(speaker(&scene, ROBINS), ROBIN_AT[0]));
        // Without a body he speaks from where the server said.
        let scene = replay.scene(6.5, here, Ears::Camera);
        let robin = speaker(&scene, ROBINS).expect("talks");
        assert_eq!(robin.position, ROBIN_SAID.map(f64::from));
        // Kim's other body, which the voice chat never named.
        let scene = replay.scene(7.5, here, Ears::Camera);
        assert!(comes_from(speaker(&scene, KIMS), KIM_AT[1]));
        // Nobody says anything at the end.
        let scene = replay.scene(9.97, here, Ears::Camera);
        assert_eq!(scene.speakers, []);
    }
}

/// The list on the screen, the speakers beside the names and the Sound menu say who is talking at
/// the replay's time, also after a jump and while it stands still.
#[test]
fn the_screen_shows_who_talks_in_the_replay() {
    for version in [GameVersion::V1_8_9, GameVersion::V1_7_10] {
        let Some(mut replay) = Watching::new(version) else {
            return;
        };
        let eye = DVec3::new(8.5, 67.0, 14.5);
        // A 1.7.10 server's player list has no accounts: the voice chat's name counts.
        let robin = if version.is_1_7_10() { "Rob" } else { "Robin" };

        replay.show(0.2, eye);
        assert_eq!(replay.shown(), []);
        assert!(!replay.has_mark(ROBINS_BODY) && !replay.has_mark(KIMS_BODIES[0]));
        replay.show(4.5, eye);
        let everybody = [(robin, ""), ("Kim", ""), ("Sam", "Blue")];
        assert_eq!(replay.shown(), everybody);
        assert!(replay.has_mark(ROBINS_BODY) && replay.has_mark(KIMS_BODIES[0]));
        assert!(!replay.has_mark(LOCAL_PLAYER_KEY) && !replay.has_mark(99));
        // Alex talks at 1.5 s, and is seen by the free camera.
        replay.show(1.5, eye);
        assert_eq!(replay.shown(), [(robin, ""), ("Kim", ""), ("Alex", "")]);
        assert!(replay.has_mark(LOCAL_PLAYER_KEY));

        let menu = replay.client.replay_voice_chat();
        let people: Vec<(&str, bool)> = menu
            .people
            .iter()
            .map(|person| (person.name.as_str(), person.talking.is_some()))
            .collect();
        assert_eq!(
            people,
            [("Alex", true), (robin, true), ("Kim", true), ("Sam", false)]
        );
        assert!(menu.shows_talking && !menu.from_player);

        // Whoever is muted, or not the only one, is not shown.
        replay.client.replay_set_person(KIMS, true, 1.0);
        replay.show(4.5, eye);
        assert_eq!(replay.shown(), [(robin, ""), ("Sam", "Blue")]);
        assert!(!replay.has_mark(KIMS_BODIES[0]));
        replay.client.replay_set_only(Some(KIMS));
        replay.show(4.5, eye);
        assert_eq!(replay.shown(), [("Kim", "")]);
        replay.client.replay_set_only(None);

        // Switched off, nothing shows it; the menu still does.
        replay.client.replay_set_shows_talking(false);
        replay.show(4.5, eye);
        assert_eq!(replay.shown(), []);
        assert!(!replay.has_mark(ROBINS_BODY));
        let menu = replay.client.replay_voice_chat();
        assert!(!menu.shows_talking && menu.people[1].talking.is_some());
        replay.client.replay_set_shows_talking(true);
        replay.show(4.5, eye);
        assert_eq!(replay.shown().len(), 2);

        // Nothing stays when the replay is closed.
        replay.client.replay_close();
        replay.client.nw_re_voice_frame();
        replay.client.voice_fill_hud();
        assert_eq!(replay.shown(), []);
        assert!(replay.client.replay_voice_chat().people.is_empty());
    }
}

/// A bug in what plays the voices takes the voices away and nothing else: the replay goes on, and
/// the next one has its voices.
#[test]
fn a_bug_in_the_voices_ends_no_replay() {
    let Some(mut replay) = Watching::new(GameVersion::V1_8_9) else {
        return;
    };
    let eye = DVec3::new(8.5, 67.0, 14.5);
    replay.show(4.5, eye);
    assert_eq!(replay.shown().len(), 3);
    replay
        .client
        .replay_sound_guarded(|_| panic!("a bug, for a test"));
    for seconds in [4.6, 1.5, 8.0] {
        replay.show(seconds, eye);
        assert_eq!(replay.shown(), []);
        assert!(!replay.has_mark(ROBINS_BODY));
        assert!(replay.client.replay_voice_chat().people.is_empty());
        // The world is there as before.
        let camera = replay.client.replay_camera_at(replay.client.replay_time());
        assert_eq!(camera.expect("a camera").pos, ALEX_AT + EYES);
    }
    replay.client.replay_close();
    replay.client.nw_re_voice_frame();
    let meta = ReplayMeta {
        duration: SECONDS * SECOND,
        ..ReplayMeta::default()
    };
    replay
        .client
        .replay_open_records(meta, recording(GameVersion::V1_8_9))
        .expect("the next one opens");
    replay.client.nw_re_channels();
    replay.show(4.5, eye);
    assert_eq!(replay.shown().len(), 3);
}
