//! Whole voice chats with their real threads and real datagrams on this computer, against a small
//! server that lets everybody hear everybody.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::acoustics::{Listener, Room, Scene, SpeakerScene, Walls};
use crate::chat::{MicrophoneTest, Talk, Transport, VoiceChat};
use crate::datagram::{Opener, Sealer};
use crate::devices::booth::Booth;
use crate::devices::{Backend, DeviceState};
use crate::kept::{KeepVoices, KeptFrame};
use crate::playback::{Playback, PlaybackFrame};
use crate::session::{Event, Message, Status};
use crate::settings::{Activation, Settings};
use crate::testing::{delay, level_db, Noise};
use crate::wire::{
    ClientMessage, ClientPayload, Group, Kind, ListChange, Player, Rules, ServerFrame,
    ServerMessage, ServerPayload, State, Target, Welcome, CHANNEL, PROTOCOL, REGISTER,
};

/// The ports for the servers of these tests.
const PORTS: std::ops::RangeInclusive<u16> = 25_891..=25_899;
const TICK: Duration = Duration::from_millis(50);
/// The one group, and everybody is in it.
const TEAM: u16 = 5;

/// What happens to datagrams between the clients and the server.
#[derive(Debug, Clone, Copy)]
struct Way {
    /// They get through at all.
    udp: bool,
    /// The game connection may carry audio.
    game: bool,
    /// How long each is on its way, and how much longer some of those to the clients are.
    takes: Duration,
    uneven: Duration,
    /// The share of those to the clients that get lost.
    lost: f32,
}

impl Default for Way {
    fn default() -> Self {
        Way {
            udp: true,
            game: true,
            takes: Duration::ZERO,
            uneven: Duration::ZERO,
            lost: 0.0,
        }
    }
}

/// A frame as the server got it.
#[derive(Debug, Clone)]
struct Got {
    sequence: u16,
    target: Target,
    last: bool,
    opus: Vec<u8>,
    udp: bool,
}

/// A client as the server knows it.
struct Member {
    session: u32,
    up: Opener,
    down: Sealer,
    address: Option<SocketAddr>,
    connected: bool,
    state: State,
    /// What the game connection brings with the next tick.
    messages: Vec<Message>,
    lump: Vec<Vec<u8>>,
    /// What came from the client.
    frames: Vec<Got>,
    control: Vec<ClientMessage>,
    /// The most messages with audio that came in one tick.
    audio_messages: usize,
}

enum Parcel {
    Up(usize, Vec<u8>),
    Down(usize, Vec<u8>),
}

struct Server {
    socket: UdpSocket,
    port: u16,
    way: Way,
    rules: Rules,
    members: Vec<Member>,
    /// Datagrams on their way, by the time they arrive.
    parcels: BTreeMap<(Instant, u64), Parcel>,
    count: u64,
    noise: Noise,
}

fn all_rules() -> Rules {
    Rules {
        flags: Rules::MAY_SPEAK
            | Rules::NEARBY
            | Rules::WHISPER
            | Rules::GROUPS
            | Rules::MAY_CREATE
            | Rules::MAY_CREATE_CLOSED,
        range: 32,
        whisper_range: 8,
        kbps: 40,
        frame_bytes: 400,
        ..Rules::default()
    }
}

impl Server {
    fn new(members: usize, way: Way) -> Server {
        let (socket, port) = PORTS
            .cycle()
            .take(9 * 200)
            .find_map(|port| {
                let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).ok();
                if socket.is_none() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                socket.map(|socket| (socket, port))
            })
            .expect("a free port");
        socket.set_nonblocking(true).expect("a socket");
        let member = || Member {
            session: 0,
            up: Opener::new(&[0; 16], 0),
            down: Sealer::new(&[0; 16], 0),
            address: None,
            connected: false,
            state: State::default(),
            messages: Vec::new(),
            lump: Vec::new(),
            frames: Vec::new(),
            control: Vec::new(),
            audio_messages: 0,
        };
        Server {
            socket,
            port,
            way,
            rules: all_rules(),
            members: std::iter::repeat_with(member).take(members).collect(),
            parcels: BTreeMap::new(),
            count: 0,
            noise: Noise::new(7),
        }
    }

    /// Reads and delivers datagrams.
    fn turn(&mut self, now: Instant) {
        let mut datagram = [0; 2048];
        for _ in 0..1000 {
            let Ok((length, from)) = self.socket.recv_from(&mut datagram) else {
                // Nothing there, or a client's closed socket.
                break;
            };
            let datagram = &datagram[..length];
            let session = datagram
                .get(2..6)
                .map(|bytes| u32::from_be_bytes(bytes.try_into().expect("four bytes")));
            let member = self
                .members
                .iter()
                .position(|member| member.connected && Some(member.session) == session);
            let Some(at) = member.filter(|_| self.way.udp) else {
                continue;
            };
            let mut payload = Vec::new();
            assert!(
                self.members[at].up.open(datagram, &mut payload),
                "every datagram of a client is good"
            );
            self.members[at].address = Some(from);
            self.send(now + self.way.takes, Parcel::Up(at, payload));
        }
        while let Some(entry) = self.parcels.first_entry() {
            if entry.key().0 > now {
                break;
            }
            match entry.remove() {
                Parcel::Up(at, payload) => self.on_payload(at, &payload, true, now),
                Parcel::Down(at, datagram) => {
                    if let Some(address) = self.members[at].address {
                        let _ = self.socket.send_to(&datagram, address);
                    }
                }
            }
        }
    }

    fn send(&mut self, at: Instant, parcel: Parcel) {
        self.count += 1;
        self.parcels.insert((at, self.count), parcel);
    }

    /// Sends a payload to a client the best way there is.
    fn give(&mut self, to: usize, payload: &[u8], udp: bool, now: Instant) {
        if !udp {
            self.members[to].lump.push(payload.to_vec());
            return;
        }
        let mut datagram = Vec::new();
        assert!(self.members[to].down.seal(payload, &mut datagram));
        if self.way.udp && self.noise.share() >= self.way.lost {
            let later = self.way.uneven.mul_f32(self.noise.share());
            self.send(now + self.way.takes + later, Parcel::Down(to, datagram));
        }
    }

    fn on_payload(&mut self, from: usize, payload: &[u8], udp: bool, now: Instant) {
        match ClientPayload::decode(payload).expect("a good payload") {
            ClientPayload::Ping(id) => {
                let mut answer = Vec::new();
                ServerPayload::Pong(id).encode(&mut answer);
                self.give(from, &answer, true, now);
            }
            ClientPayload::Frame {
                sequence,
                target,
                last,
                opus,
            } => {
                assert!(opus.len() <= usize::from(self.rules.frame_bytes));
                self.members[from].frames.push(Got {
                    sequence,
                    target,
                    last,
                    opus: opus.to_vec(),
                    udp,
                });
                let mut frame = Vec::new();
                ServerPayload::Frame(ServerFrame {
                    speaker: from as u16 + 1,
                    sequence,
                    kind: if target.nearby {
                        Kind::Nearby
                    } else {
                        Kind::Group
                    },
                    whisper: target.whisper,
                    last,
                    group: if target.nearby {
                        0
                    } else {
                        target.group.unwrap_or(0)
                    },
                    range: match target {
                        Target { nearby: false, .. } => 0,
                        Target { whisper: true, .. } => self.rules.whisper_range,
                        Target { .. } => self.rules.range,
                    },
                    position: None,
                    opus,
                })
                .encode(&mut frame);
                for to in 0..self.members.len() {
                    let member = &self.members[to];
                    if to != from && member.connected && !member.state.has(State::DEAFENED) {
                        let udp = member.state.has(State::UDP);
                        self.give(to, &frame, udp, now);
                    }
                }
            }
        }
    }

    fn say(&mut self, to: usize, message: &ServerMessage) {
        self.members[to].messages.push(Message {
            channel: CHANNEL,
            data: message.encode(),
        });
    }

    fn on_message(&mut self, from: usize, message: &Message, now: Instant) {
        if message.channel != CHANNEL {
            assert_eq!(message.channel, REGISTER);
            return;
        }
        let message = ClientMessage::decode(&message.data).expect("a good message");
        self.members[from].control.push(message.clone());
        match message {
            ClientMessage::Hello { state, .. } => {
                let session = 1000 * (from as u32 + 1) + self.count as u32 % 1000;
                let keys = [from as u8 + 1, from as u8 + 101].map(|byte| [byte; 16]);
                let member = &mut self.members[from];
                member.session = session;
                member.up = Opener::new(&keys[0], session);
                member.down = Sealer::new(&keys[1], session);
                member.address = None;
                member.connected = true;
                member.state = state;
                self.say(
                    from,
                    &ServerMessage::Welcome(Box::new(Welcome {
                        protocol: PROTOCOL,
                        session,
                        key_up: keys[0],
                        key_down: keys[1],
                        udp_port: self.port,
                        udp_host: String::new(),
                        transport: u8::from(self.way.game),
                        own_id: from as u16 + 1,
                        rules: self.rules.clone(),
                    })),
                );
                let everybody: Vec<Player> = (1..=self.members.len() as u16)
                    .filter(|id| usize::from(*id) != from + 1)
                    .map(|id| Player {
                        id,
                        uuid: Uuid::from_u128(u128::from(id)),
                        entity: i32::from(id),
                        name: format!("Player{id}"),
                        state: State::default(),
                    })
                    .collect();
                self.say(
                    from,
                    &ServerMessage::Players(ListChange::Replace(everybody)),
                );
                self.say(
                    from,
                    &ServerMessage::Groups(ListChange::Replace(vec![Group {
                        id: TEAM,
                        name: "Team".to_owned(),
                        flags: Group::BY_SERVER | Group::MEMBER | Group::MAY_TALK,
                        owner: 0,
                        count: 0,
                        members: Vec::new(),
                    }])),
                );
            }
            ClientMessage::State(state) => self.members[from].state = state,
            ClientMessage::Bye => self.members[from].connected = false,
            ClientMessage::Audio(payloads) => {
                assert!(self.way.game && payloads.len() <= 64);
                for payload in payloads {
                    self.on_payload(from, &payload, false, now);
                }
            }
            _ => {}
        }
    }
}

/// A server, its clients, and the time between them.
struct World {
    server: Server,
    clients: Vec<VoiceChat>,
    booths: Vec<Arc<Booth>>,
    events: Vec<Vec<Event>>,
    next_tick: Instant,
}

impl World {
    /// A client for every made-up voice (0: a silent one). The mod is on, with push to talk.
    fn new(voices: &[u32], way: Way) -> World {
        let booths: Vec<Arc<Booth>> = voices.iter().map(|voice| Booth::new(*voice)).collect();
        let clients = booths
            .iter()
            .map(|booth| {
                let backend: Arc<dyn Backend> = Arc::clone(booth) as Arc<dyn Backend>;
                let mut client = VoiceChat::with(backend);
                client.apply_settings(&Settings {
                    enabled: true,
                    ..Settings::default()
                });
                client
            })
            .collect();
        World {
            server: Server::new(voices.len(), way),
            clients,
            booths,
            events: vec![Vec::new(); voices.len()],
            next_tick: Instant::now(),
        }
    }

    /// Every client joins and is connected, over UDP if there is any.
    fn join(&mut self) {
        let transport = match self.server.way {
            Way { udp: true, .. } => Transport::Udp,
            Way { game: true, .. } => Transport::GameConnection,
            _ => Transport::None,
        };
        for at in 0..self.clients.len() {
            self.clients[at].on_join_game(Some(Ipv4Addr::LOCALHOST.into()), Instant::now());
            self.server.members[at].messages.push(Message {
                channel: REGISTER,
                data: b"aero:voice".to_vec(),
            });
        }
        self.until("everybody is connected", 4.0, |world| {
            world.clients.iter().all(|client| {
                *client.status() == Status::Connected && client.transport() == transport
            })
        });
        self.until("the devices are open", 4.0, |world| {
            world.clients.iter().all(|client| {
                let microphone = client.is_muted() || client.microphone().device.is_open();
                client.output().is_open() && microphone
            })
        });
    }

    fn turn(&mut self) {
        let now = Instant::now();
        self.server.turn(now);
        if now < self.next_tick {
            return;
        }
        self.next_tick = (self.next_tick + TICK).max(now);
        for (at, client) in self.clients.iter_mut().enumerate() {
            let member = &mut self.server.members[at];
            let lump = std::mem::take(&mut member.lump);
            for lump in lump.chunks(64) {
                let message = ServerMessage::Audio(lump.to_vec());
                assert!(client.on_plugin_message(CHANNEL, &message.encode(), now));
            }
            for message in std::mem::take(&mut member.messages) {
                client.on_plugin_message(message.channel, &message.data, now);
            }
            client.tick(now);
            if client.needs_scene() {
                let speakers = client
                    .talking()
                    .iter()
                    .filter(|talking| talking.range > 0)
                    .map(|talking| SpeakerScene {
                        id: talking.id,
                        position: [0.0, 0.0, 2.0],
                        walls: Walls::NONE,
                        room: Room::OPEN,
                    })
                    .collect();
                client.set_scene(Scene {
                    listener: Listener::default(),
                    room: Room::OPEN,
                    speakers,
                });
            }
            let messages = client.take_messages();
            let audio = messages
                .iter()
                .filter(|message| message.channel == CHANNEL && message.data[0] == 0x10)
                .count();
            member.audio_messages = member.audio_messages.max(audio);
            for message in &messages {
                self.server.on_message(at, message, now);
            }
            self.events[at].extend(client.take_events());
        }
    }

    fn run(&mut self, seconds: f32) {
        let end = Instant::now() + Duration::from_secs_f32(seconds);
        while Instant::now() < end {
            self.turn();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[track_caller]
    fn until(&mut self, what: &str, most: f32, done: impl Fn(&World) -> bool) {
        let end = Instant::now() + Duration::from_secs_f32(most);
        while !done(self) {
            if Instant::now() > end {
                let states: Vec<_> = self
                    .clients
                    .iter()
                    .map(|client| {
                        (
                            client.status().clone(),
                            client.transport(),
                            client.microphone().clone(),
                            client.output().clone(),
                        )
                    })
                    .collect();
                panic!("not within {most} s: {what}. {states:?}");
            }
            self.turn();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn talk(&mut self, at: usize, talk: Talk) {
        self.clients[at].set_talk(talk);
    }

    /// How much later `to` hears what `from` says, in ms, and how alike it is, over `seconds`
    /// from `start` on.
    fn delay(&self, from: usize, to: usize, start: Instant, seconds: f32) -> (f32, f32) {
        let said = self.booths[from].said().since(start);
        let heard = self.booths[to].heard().since(start);
        delay(&said, &heard, 0.0, seconds, 500.0)
    }

    /// `to` hears what `from` says as `good` wants it, over `seconds` from `start` on or in one
    /// of the stretches that `from` talks through here for it (see [`measure`]).
    #[track_caller]
    fn hears(
        &mut self,
        to: usize,
        from: usize,
        mut start: Instant,
        seconds: f32,
        good: impl Fn(f32, f32) -> bool,
    ) {
        measure(good, |again| {
            if again {
                self.talk(from, NEARBY);
                self.run(0.5);
                start = Instant::now();
                self.run(seconds + 0.5);
            }
            self.delay(from, to, start, seconds)
        });
    }
}

/// Measures a stretch of sound (how much later it comes, in ms, and how alike it still is) until
/// one is as `good` wants it, up to four times. The devices, the threads and the datagrams of
/// these tests run in real time: a busy computer leaves holes in a stretch, and that says nothing
/// about the voice chat. `stretch` is told whether it is another try.
#[track_caller]
fn measure(good: impl Fn(f32, f32) -> bool, mut stretch: impl FnMut(bool) -> (f32, f32)) {
    let mut found = Vec::new();
    for attempt in 0..4 {
        let (ms, likeness) = stretch(attempt > 0);
        if good(ms, likeness) {
            return;
        }
        found.push((ms, likeness));
    }
    panic!("how much later in ms, and how alike, in every stretch: {found:?}");
}

const NEARBY: Talk = Talk {
    pressed: true,
    open: false,
    whisper: false,
    nearby: true,
    group: None,
};

/// Every frame comes once and in order, and the last one says so.
#[track_caller]
fn assert_whole(frames: &[Got]) {
    for pair in frames.windows(2) {
        assert_eq!(pair[1].sequence, pair[0].sequence.wrapping_add(1));
    }
    assert!(frames.last().is_some_and(|frame| frame.last));
    assert_eq!(frames.iter().filter(|frame| frame.last).count(), 1);
}

#[test]
fn two_players_hear_each_other_over_udp() {
    let mut world = World::new(&[2, 0], Way::default());
    world.join();
    world.run(0.3);
    assert!(world.server.members[0].frames.is_empty(), "no key, no word");
    assert_eq!(world.events[0], [Event::Offered, Event::Connected]);
    assert!(world.server.members[0].state.has(State::UDP));

    let start = Instant::now();
    world.talk(0, NEARBY);
    world.run(3.0);
    let talking = world.clients[1].talking().to_vec();
    assert_eq!(talking.len(), 1);
    assert_eq!(
        (talking[0].id, talking[0].kind, talking[0].range),
        (1, Kind::Nearby, 32)
    );
    let microphone = world.clients[0].microphone();
    assert!(microphone.sending && microphone.target.nearby);
    assert!(
        world.clients[0].talking().is_empty(),
        "nobody hears themself"
    );

    world.talk(0, Talk::default());
    world.run(0.7);
    assert!(world.clients[1].talking().is_empty());
    assert!(!world.clients[0].microphone().sending);
    let frames = &world.server.members[0].frames;
    // 3 seconds and the tail.
    assert!((150..180).contains(&frames.len()), "{}", frames.len());
    assert!(frames.iter().all(|frame| frame.udp));
    assert_whole(frames);
    // Measured every five seconds, and smoothed.
    world.until("a short way there and back", 16.0, |world| {
        world.clients[0]
            .round_trip()
            .is_some_and(|way| way < Duration::from_millis(50))
    });
    let start = start + Duration::from_millis(500);
    world.hears(1, 0, start, 2.0, |ms, likeness| {
        ms < 120.0 && likeness > 0.6
    });
}

#[test]
fn a_rough_way_is_smoothed() {
    let way = Way {
        takes: Duration::from_millis(15),
        uneven: Duration::from_millis(30),
        lost: 0.03,
        ..Way::default()
    };
    let mut world = World::new(&[4, 0], way);
    world.join();
    world.talk(0, NEARBY);
    world.run(3.0);
    let start = Instant::now();
    world.run(2.5);
    world.hears(1, 0, start, 2.0, |ms, likeness| {
        (60.0..220.0).contains(&ms) && likeness > 0.5
    });
    assert_eq!(world.clients[1].transport(), Transport::Udp);
}

#[test]
fn it_begins_on_the_game_connection_and_moves_to_udp() {
    let way = Way {
        udp: false,
        ..Way::default()
    };
    let mut world = World::new(&[2, 0], way);
    world.join();
    let start = Instant::now() + Duration::from_millis(500);
    world.talk(0, NEARBY);
    world.run(2.0);
    assert_eq!(world.clients[1].talking().len(), 1);
    world.hears(1, 0, start, 0.9, |ms, likeness| {
        (40.0..250.0).contains(&ms) && likeness > 0.5
    });
    assert!(world.server.members[0]
        .frames
        .iter()
        .all(|frame| !frame.udp));
    let over_game = world.server.members[0].frames.len();
    assert!(over_game > 50);
    // UDP gets through after all: the clients are still looking for it.
    world.server.way.udp = true;
    world.until("UDP", 1.0, |world| {
        world
            .clients
            .iter()
            .all(|client| client.transport() == Transport::Udp)
    });
    world.run(1.0);
    world.talk(0, Talk::default());
    world.run(0.6);
    let frames = &world.server.members[0].frames;
    assert!(frames.iter().filter(|frame| frame.udp).count() > 50);
    let mut in_order = frames.clone();
    in_order.sort_by_key(|frame| frame.sequence);
    assert_whole(&in_order);
    assert_eq!(world.server.members[0].audio_messages, 1);
}

#[test]
fn a_whisper_and_a_group_reach_the_right_ears() {
    let mut world = World::new(&[2, 0], Way::default());
    world.join();
    world.talk(
        0,
        Talk {
            whisper: true,
            nearby: true,
            ..Talk::default()
        },
    );
    world.run(0.5);
    let whisper = Target {
        nearby: true,
        group: None,
        whisper: true,
    };
    assert_eq!(
        world.server.members[0].frames.last().map(|f| f.target),
        Some(whisper)
    );
    let talking = world.clients[1].talking()[0];
    assert!(talking.whisper && talking.range == 8);
    world.talk(
        0,
        Talk {
            pressed: true,
            group: Some(TEAM),
            ..Talk::default()
        },
    );
    world.run(0.7);
    let group = Target {
        nearby: false,
        group: Some(TEAM),
        whisper: false,
    };
    assert_eq!(
        world.server.members[0].frames.last().map(|f| f.target),
        Some(group)
    );
    let talking = world.clients[1].talking()[0];
    assert_eq!(
        (talking.kind, talking.group, talking.range),
        (Kind::Group, TEAM, 0)
    );
    // A group the player is not in.
    world.talk(
        0,
        Talk {
            pressed: true,
            group: Some(TEAM + 1),
            ..Talk::default()
        },
    );
    world.run(0.5);
    let frames = world.server.members[0].frames.len();
    world.run(0.3);
    assert_eq!(world.server.members[0].frames.len(), frames);
    assert!(!world.clients[0].microphone().sending);
}

#[test]
fn muted_and_deafened_players_stay_silent() {
    let mut world = World::new(&[2, 4], Way::default());
    world.join();
    world.talk(0, NEARBY);
    world.talk(1, NEARBY);
    world.run(0.5);
    assert!(world
        .clients
        .iter()
        .all(|client| client.talking().len() == 1));
    world.clients[0].set_muted(true);
    world.clients[1].set_deafened(true);
    world.run(0.3);
    let frames = |world: &World| [0, 1].map(|at| world.server.members[at].frames.len());
    let before = frames(&world);
    world.run(0.5);
    assert_eq!(frames(&world), before);
    let states = [0, 1].map(|at| world.server.members[at].state.0 & 3);
    assert_eq!(states, [State::MUTED, State::MUTED | State::DEAFENED]);
    assert_eq!(*world.clients[1].output(), DeviceState::Closed);
    assert!(world.clients[1].talking().is_empty());
    // Both come back.
    world.clients[0].set_muted(false);
    world.clients[1].set_deafened(false);
    world.until("they talk again", 3.0, |world| {
        world
            .clients
            .iter()
            .all(|client| client.talking().len() == 1)
    });
    let after = frames(&world);
    assert!(after[0] > before[0] && after[1] > before[1]);
}

/// Loudspeakers that are set to 192 kHz play voices as well as any others.
#[test]
fn a_fast_output_plays_voices() {
    let mut world = World::new(&[2, 0], Way::default());
    let rate = &world.booths[1].output_rate;
    rate.store(192_000, std::sync::atomic::Ordering::Relaxed);
    world.join();
    world.talk(0, NEARBY);
    world.run(0.5);
    let start = Instant::now();
    world.run(2.5);
    world.hears(1, 0, start, 2.0, |ms, likeness| {
        ms < 120.0 && likeness > 0.6
    });
}

/// Who only listens hears the others, is shown as muted, and their microphone never opens; the
/// same goes for a player who muted it before they joined.
#[test]
fn a_listener_hears_and_their_microphone_stays_closed() {
    let mut world = World::new(&[2, 4], Way::default());
    let listen = |activation| {
        let mut settings = Settings {
            enabled: true,
            ..Settings::default()
        };
        settings.microphone.activation = activation;
        settings
    };
    world.clients[0].apply_settings(&listen(Activation::Muted));
    world.join();
    world.talk(0, NEARBY);
    world.talk(1, NEARBY);
    for _ in 0..10 {
        world.run(0.1);
        let microphone = world.clients[0].microphone();
        assert_eq!(microphone.device, DeviceState::Closed);
        assert!(!microphone.sending);
    }
    assert!(world.clients[0].is_muted());
    assert_eq!(world.clients[0].talking().len(), 1);
    assert!(world.server.members[0].state.has(State::MUTED));
    assert!(world.server.members[0].frames.is_empty());
    // They want to talk after all.
    world.clients[0].apply_settings(&listen(Activation::PushToTalk));
    world.until("the listener talks", 3.0, |world| {
        world.clients[1].talking().len() == 1
    });
    assert!(!world.server.members[0].state.has(State::MUTED));
}

/// The switched on microphone goes on without a key.
#[test]
fn a_microphone_that_is_switched_on_talks() {
    let mut world = World::new(&[2, 0], Way::default());
    world.join();
    world.talk(
        0,
        Talk {
            open: true,
            pressed: false,
            ..NEARBY
        },
    );
    world.until("somebody is heard", 3.0, |world| {
        world.clients[1].talking().len() == 1
    });
    world.talk(0, Talk::default());
    world.until("nobody is heard", 3.0, |world| {
        world.clients[1].talking().is_empty()
    });
}

#[test]
fn the_voice_opens_the_microphone() {
    let mut world = World::new(&[2, 0], Way::default());
    let mut settings = Settings {
        enabled: true,
        ..Settings::default()
    };
    settings.microphone.activation = Activation::Voice;
    world.clients[0].apply_settings(&settings);
    world.clients[1].apply_settings(&settings);
    world.join();
    let who = Talk {
        nearby: true,
        ..Talk::default()
    };
    world.talk(0, who);
    world.talk(1, who);
    world.run(4.0);
    assert!(world.server.members[0].frames.len() > 50);
    assert!(world.server.members[1].frames.is_empty(), "silence");
}

#[test]
fn a_microphone_test_is_heard_by_nobody_else() {
    let booth = Booth::new(2);
    let mut client = VoiceChat::with(Arc::clone(&booth) as Arc<dyn Backend>);
    let run = |client: &mut VoiceChat, seconds: f32| {
        let end = Instant::now() + Duration::from_secs_f32(seconds);
        while Instant::now() < end {
            client.tick(Instant::now());
            assert!(client.take_messages().is_empty());
            assert!(client.talking().is_empty());
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    run(&mut client, 0.2);
    assert_eq!(booth.inputs.load(std::sync::atomic::Ordering::Relaxed), 0);
    // The level alone needs no output.
    client.set_microphone_test(MicrophoneTest::Level);
    run(&mut client, 1.5);
    assert!(client.microphone().device.is_open());
    assert_eq!(*client.output(), DeviceState::Closed);
    client.set_microphone_test(MicrophoneTest::Hear);
    run(&mut client, 1.0);
    let good = |ms: f32, likeness: f32| ms < 150.0 && likeness > 0.6;
    measure(good, |_| {
        let start = Instant::now();
        run(&mut client, 2.5);
        assert!(!client.microphone().sending);
        delay(
            &booth.said().since(start),
            &booth.heard().since(start),
            0.0,
            2.0,
            400.0,
        )
    });
    // The end: everything closes, and the thread is gone.
    client.set_microphone_test(MicrophoneTest::Off);
    run(&mut client, 1.8);
    assert!(!client.is_running());
    assert_eq!(client.microphone().device, DeviceState::Closed);
    assert_eq!(*client.status(), Status::Off);
}

#[test]
fn switching_off_ends_everything() {
    let mut world = World::new(&[2, 4], Way::default());
    world.join();
    world.talk(0, NEARBY);
    world.run(0.4);
    world.clients[0].apply_settings(&Settings::default());
    world.run(0.2);
    assert_eq!(
        world.server.members[0].control.last(),
        Some(&ClientMessage::Bye)
    );
    assert_eq!(*world.clients[0].status(), Status::Off);
    assert!(world.clients[0].offered());
    assert_eq!(world.clients[0].transport(), Transport::None);
    let frames = world.server.members[0].frames.len();
    world.until("the thread ends", 3.0, |world| {
        !world.clients[0].is_running()
    });
    assert_eq!(world.server.members[0].frames.len(), frames);
    // The other one leaves the server, and quits.
    world.clients[1].on_disconnect();
    assert_eq!(world.clients[1].players().count(), 0);
    let start = Instant::now();
    world.clients[1].shutdown();
    assert!(start.elapsed() < Duration::from_millis(400));
    assert!(!world.clients[1].is_running());
    // And back on.
    world.clients[0].apply_settings(&Settings {
        enabled: true,
        ..Settings::default()
    });
    world.until("connected again", 3.0, |world| {
        world.clients[0].transport() == Transport::Udp
    });
}

#[test]
fn a_broken_thread_ends_the_voice_chat_and_not_the_game() {
    let mut world = World::new(&[2, 4], Way::default());
    world.join();
    world.clients[0].break_thread();
    world.until("it is off", 2.0, |world| {
        *world.clients[0].status() == Status::Failed
    });
    world.run(0.2);
    assert_eq!(
        world.server.members[0].control.last(),
        Some(&ClientMessage::Bye)
    );
    assert!(!world.clients[0].is_running());
    // The next server gets a new thread.
    world.clients[0].on_join_game(Some(Ipv4Addr::LOCALHOST.into()), Instant::now());
    world.server.members[0].messages.push(Message {
        channel: REGISTER,
        data: b"aero:voice".to_vec(),
    });
    world.until("connected again", 3.0, |world| {
        world.clients[0].transport() == Transport::Udp
    });
}

#[test]
fn after_a_respawn_udp_shows_that_the_server_is_the_same() {
    let mut world = World::new(&[2, 0], Way::default());
    world.join();
    world.clients[0].on_respawn(Instant::now());
    world.clients[0].set_muted(true);
    world.until("the state arrives", 1.0, |world| {
        world.server.members[0].state.has(State::MUTED)
    });
    // Without UDP nothing goes out until the server says something.
    world.server.way.udp = false;
    world.clients[0].on_respawn(Instant::now());
    world.clients[0].set_muted(false);
    world.run(0.5);
    assert!(world.server.members[0].state.has(State::MUTED));
    let rules = ServerMessage::Rules(world.server.rules.clone());
    world.server.say(0, &rules);
    world.run(0.2);
    assert!(!world.server.members[0].state.has(State::MUTED));
}

#[test]
fn nonsense_from_the_server_changes_nothing() {
    let mut world = World::new(&[2, 0], Way::default());
    world.join();
    world.talk(0, NEARBY);
    let mut noise = Noise::new(11);
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end {
        for _ in 0..3 {
            let length = noise.between(0.0, 300.0) as usize;
            let mut payload: Vec<u8> = (0..length).map(|_| (noise.share() * 255.0) as u8).collect();
            if let Some(first) = payload.first_mut() {
                *first = 1 + (noise.share() * 2.0) as u8;
            }
            let udp = noise.share() < 0.5;
            world.server.give(1, &payload, udp, Instant::now());
        }
        world.turn();
        std::thread::sleep(Duration::from_millis(1));
    }
    let start = Instant::now();
    world.run(1.5);
    assert_eq!(*world.clients[1].status(), Status::Connected);
    assert!(world.clients[1]
        .talking()
        .iter()
        .any(|talking| talking.id == 1));
    world.hears(1, 0, start, 1.0, |_, likeness| likeness > 0.4);
}

/// What a replay of `frames` plays from `start` on, next to what was heard in `booth` then: how
/// much later that was, in ms, and how alike the two are.
fn played_again(frames: &[KeptFrame], booth: &Booth, start: Instant) -> (f32, f32) {
    let mut playback = Playback::new();
    for frame in frames {
        let at = frame.at.saturating_duration_since(start).as_secs_f64();
        assert!(playback.feed(
            at,
            &PlaybackFrame {
                voice: frame.speaker,
                sequence: frame.sequence,
                kind: Kind::Group,
                whisper: frame.whisper,
                last: frame.last,
                group: frame.group,
                range: frame.range,
                position: frame.position,
                opus: &frame.opus,
            },
        ));
    }
    let mut again = vec![[0.0f32; 2]; 4 * 48_000];
    playback.render(&mut again);
    let again: Vec<f32> = again.iter().map(|sample| sample[0]).collect();
    delay(&again, &booth.heard().since(start), 1.0, 1.5, 100.0)
}

#[test]
fn a_recorder_gets_everything_and_plays_it_again() {
    let mut world = World::new(&[2, 4], Way::default());
    world.join();
    let kept = world.clients[1].keep_voices(KeepVoices::Everybody);
    let mut start = Instant::now();
    world.talk(0, NEARBY);
    world.run(1.0);
    world.talk(
        1,
        Talk {
            pressed: true,
            group: Some(TEAM),
            ..Talk::default()
        },
    );
    world.run(2.0);
    world.talk(0, Talk::default());
    world.talk(1, Talk::default());
    world.run(0.6);
    let frames: Vec<KeptFrame> = std::iter::from_fn(|| kept.take()).collect();
    let (own, mut others): (Vec<_>, Vec<_>) = frames.into_iter().partition(|frame| frame.own);
    for (kept, said, name) in [
        (&own, &world.server.members[1].frames, ""),
        (&others, &world.server.members[0].frames, "Player1"),
    ] {
        assert_eq!(kept.len(), said.len());
        for (kept, said) in kept.iter().zip(said) {
            assert_eq!((kept.sequence, kept.last), (said.sequence, said.last));
            assert_eq!((&kept.opus, &*kept.name), (&said.opus, name));
        }
    }
    let first = &own[0];
    assert_eq!(
        (first.speaker, first.kind, first.group),
        (2, Kind::Group, TEAM)
    );
    assert_eq!(
        (&*first.group_name, first.range, first.account),
        ("Team", 0, None)
    );
    let first = &others[0];
    assert_eq!(
        (first.speaker, first.kind, first.range),
        (1, Kind::Nearby, 32)
    );
    assert_eq!(first.account, Some(Uuid::from_u128(1)));

    // A replay of it sounds as it did, at the same time.
    let good = |ms: f32, likeness: f32| ms < 40.0 && likeness > 0.9;
    measure(good, |again| {
        if again {
            start = Instant::now();
            world.talk(0, NEARBY);
            world.run(3.0);
            world.talk(0, Talk::default());
            world.run(0.6);
            others = std::iter::from_fn(|| kept.take()).collect();
            assert!(others.iter().all(|frame| !frame.own));
        }
        played_again(&others, &world.booths[1], start)
    });

    // Somebody else records from now on.
    assert!(!kept.is_over());
    let other = world.clients[1].keep_voices(KeepVoices::Own);
    world.run(0.2);
    assert!(kept.is_over() && !other.is_over());
    // The recorder is gone: nothing is kept any more.
    drop(other);
    world.run(0.2);
    assert!(!world.clients[1].is_keeping());
}

/// Prints how long a voice takes from one player's microphone to the other's ears:
/// `cargo test -p mc-voice figures_latency -- --ignored --nocapture`.
#[test]
#[ignore = "prints figures"]
fn figures_latency() {
    let ms = Duration::from_millis;
    println!("From microphone to ears, in ms: the median of 5 runs, the least and the most");
    for (name, way) in [
        ("UDP", Way::default()),
        (
            "UDP, 0 to 30 ms uneven",
            Way {
                uneven: ms(30),
                ..Way::default()
            },
        ),
        (
            "UDP, 0 to 30 ms uneven, 3 % lost",
            Way {
                uneven: ms(30),
                lost: 0.03,
                ..Way::default()
            },
        ),
        (
            "over the game, 20 ticks a second",
            Way {
                udp: false,
                ..Way::default()
            },
        ),
    ] {
        let mut runs: Vec<(f32, f32)> = (0..5)
            .map(|_| {
                let mut world = World::new(&[2, 0], way);
                world.join();
                world.talk(0, NEARBY);
                // Until it knows how uneven the way is.
                world.run(5.0);
                let start = Instant::now();
                world.run(3.5);
                world.delay(0, 1, start, 3.0)
            })
            .collect();
        runs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let likeness = runs.iter().fold(1.0f32, |least, run| least.min(run.1));
        println!(
            "  {name:34} {:5.1}  ({:.1} to {:.1}), alike to {likeness:.2} at least",
            runs[2].0, runs[0].0, runs[4].0
        );
    }
}

#[test]
fn whoever_only_records_themself_gets_only_that() {
    let mut world = World::new(&[2, 4], Way::default());
    world.join();
    let kept = world.clients[1].keep_voices(KeepVoices::Own);
    world.talk(0, NEARBY);
    world.talk(1, NEARBY);
    world.run(1.0);
    let frames: Vec<KeptFrame> = std::iter::from_fn(|| kept.take()).collect();
    assert!(frames.len() > 30 && frames.iter().all(|frame| frame.own));
    assert!(
        level_db(&world.booths[1].heard().sound) > -60.0,
        "the other is heard"
    );
}
