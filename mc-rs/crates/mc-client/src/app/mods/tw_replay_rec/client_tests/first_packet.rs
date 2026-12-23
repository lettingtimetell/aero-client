//! The recorder on a real connection, to a server on this machine that answers the login with the
//! start of a world at once: the network task has decoded all of it before the client's next
//! frame. The recording and the clip buffer have it from the first packet on all the same.
//!
//! Needs the vanilla jar (`MC_JARS_DIR`); no GPU.

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use mc_protocol::login::{Disconnect, LoginSuccess};
use mc_protocol::play::s2c;
use mc_protocol::v5::s2c as s2c5;
use mc_protocol::{Packet, PacketBuffer};
use mc_render::Camera;
use mc_replay::Library;
use mc_version::GameVersion;

use super::super::super::super::Client;
use super::super::ids;
use super::{client, packets};

const VERSIONS: [GameVersion; 2] = [GameVersion::V1_8_9, GameVersion::V1_7_10];

/// How long anything here may take on a busy machine.
const WAIT: Duration = Duration::from_secs(30);

/// What a packet is on the wire inside its frame: its id, then its body.
fn payload<P: Packet>(packet: &P) -> Vec<u8> {
    let mut buf = PacketBuffer::new();
    buf.write_varint(P::ID);
    packet.write(&mut buf);
    buf.as_slice().to_vec()
}

/// The first packet of a world, told apart by the player's entity id.
fn join(version: GameVersion, entity_id: i32) -> Vec<u8> {
    let level_type = "default".to_owned();
    match version {
        GameVersion::V1_8_9 => payload(&s2c::JoinGame {
            entity_id,
            hardcore_mode: false,
            game_mode: 0,
            dimension: 0,
            difficulty: 1,
            max_players: 20,
            level_type,
            reduced_debug_info: false,
        }),
        GameVersion::V1_7_10 => payload(&s2c5::JoinGame {
            entity_id,
            hardcore_mode: false,
            game_mode: 0,
            dimension: 0,
            difficulty: 1,
            max_players: 20,
            level_type,
        }),
    }
}

/// A server for one connection. It answers the login at once and in one piece, then keeps the
/// connection until the client leaves.
struct Server {
    port: u16,
    decoded: Receiver<()>,
}

impl Server {
    /// Let the client in and send `worlds`.
    fn with_worlds(version: GameVersion, worlds: &[Vec<u8>]) -> Server {
        let success = LoginSuccess {
            uuid: uuid::Uuid::from_u128(9),
            username: "Recorded".to_owned(),
        };
        let mut answer = vec![payload(&success)];
        answer.extend_from_slice(worlds);
        // The network task answers a keep-alive by itself, in order: its answer says that it has
        // decoded everything before it, without a frame of the client.
        answer.push(match version {
            GameVersion::V1_8_9 => payload(&s2c::KeepAlive { id: 1 }),
            GameVersion::V1_7_10 => payload(&s2c5::KeepAlive { id: 1 }),
        });
        Server::start(answer)
    }

    fn start(answer: Vec<Vec<u8>>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port on this machine");
        let port = listener.local_addr().expect("its address").port();
        let (tell, decoded) = channel();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("the client connects");
            for what in ["handshake", "login start"] {
                assert!(skip_frame(&mut socket), "no {what}");
            }
            let mut bytes = Vec::new();
            for payload in &answer {
                let mut length = PacketBuffer::new();
                length.write_varint(payload.len() as i32);
                bytes.extend_from_slice(length.as_slice());
                bytes.extend_from_slice(payload);
            }
            socket.write_all(&bytes).expect("the answer");
            if skip_frame(&mut socket) {
                let _ = tell.send(());
            }
            while skip_frame(&mut socket) {}
        });
        Server { port, decoded }
    }

    /// Wait until the client's network task has decoded everything this server sent.
    fn wait_until_decoded(&self) {
        self.decoded
            .recv_timeout(WAIT)
            .expect("the network task answered the keep-alive");
    }
}

/// Read past one frame; `false` once the other side is gone.
fn skip_frame(socket: &mut TcpStream) -> bool {
    let mut length = 0;
    for shift in (0..21).step_by(7) {
        let mut byte = [0; 1];
        if socket.read_exact(&mut byte).is_err() {
            return false;
        }
        length |= usize::from(byte[0] & 0x7f) << shift;
        if byte[0] & 0x80 == 0 {
            break;
        }
    }
    socket.read_exact(&mut vec![0; length]).is_ok()
}

/// A client playing `version` that records every game and has the clip key bound.
fn recording_client(version: GameVersion) -> Option<(Client, tempfile::TempDir)> {
    let (mut client, dir) = client()?;
    client.set_skin_downloads(false);
    client.select_game_version(version);
    client.mods.settings.set_enabled("replay", true);
    client.mods.settings.set_key("replay", ids::KEY_CLIP, 88); // F12
    Some((client, dir))
}

/// What a frame does with the network: the recorder's part, the packets, and the part of a tick
/// that applies a 1.7.10 connection's.
fn frame(client: &mut Client) {
    client.rec_begin_frame();
    client.poll_in_place();
    client.drain_v5_before_world(&mut Camera::default());
}

/// Leave the server, and every finished recording's packets.
fn leave_and_read(client: &mut Client, dir: &tempfile::TempDir) -> Vec<Vec<Vec<u8>>> {
    client.disconnect();
    client.rec_shutdown();
    let mut recordings: Vec<Vec<Vec<u8>>> = Library::new(dir.path())
        .list_dir(false)
        .iter()
        .map(|file| {
            let (_, records) = packets(&file.path);
            records.into_iter().map(|(_, raw)| raw).collect()
        })
        .collect();
    recordings.sort();
    recordings
}

/// The first frame after the connection was opened finds a whole world waiting, and a second one
/// on the same connection (a proxy moved the player to another server): the recording holds both,
/// byte for byte from the first JoinGame on, and a clip could show them.
#[test]
fn a_game_is_recorded_from_its_first_packet_however_fast_the_server_is() {
    for version in VERSIONS {
        let Some((mut client, dir)) = recording_client(version) else {
            return;
        };
        let worlds = [join(version, 7), join(version, 8)];
        let server = Server::with_worlds(version, &worlds);
        client.connect("127.0.0.1", server.port);
        server.wait_until_decoded();
        frame(&mut client);
        assert!(client.rec.recording(), "{version:?}: the game is recorded");
        let conn = client.rec.conn.as_deref().expect("followed");
        assert_eq!(conn.player_name, "Recorded");
        let buffer = conn.buffer.as_ref().expect("the clip key's buffer runs");
        assert!(buffer.base.is_some(), "{version:?}: a clip has the world");
        assert_eq!(leave_and_read(&mut client, &dir), [worlds.to_vec()]);
    }
}

/// Left and joined again before the client draws a frame: two games, two recordings.
#[test]
fn joining_again_at_once_starts_a_recording_of_its_own() {
    for version in VERSIONS {
        let Some((mut client, dir)) = recording_client(version) else {
            return;
        };
        let worlds = [join(version, 7), join(version, 8)];
        let servers = worlds
            .each_ref()
            .map(|world| Server::with_worlds(version, std::slice::from_ref(world)));
        client.connect("127.0.0.1", servers[0].port);
        servers[0].wait_until_decoded();
        frame(&mut client);
        assert!(client.rec.recording(), "{version:?}: the first game");
        client.disconnect();
        client.connect("127.0.0.1", servers[1].port);
        assert!(!client.rec.recording(), "{version:?}: it ended there");
        servers[1].wait_until_decoded();
        frame(&mut client);
        assert!(client.rec.recording(), "{version:?}: the second game");
        assert_eq!(
            leave_and_read(&mut client, &dir),
            worlds.map(|world| vec![world])
        );
    }
}

/// A login that is refused is no game: no recording is started, and no file is there afterwards.
#[test]
fn a_refused_login_leaves_no_recording() {
    for version in VERSIONS {
        let Some((mut client, dir)) = recording_client(version) else {
            return;
        };
        let server = Server::start(vec![payload(&Disconnect {
            reason: r#"{"text":"The server is full"}"#.to_owned(),
        })]);
        client.connect("127.0.0.1", server.port);
        assert!(client.rec.conn.is_some(), "{version:?}: followed at once");
        // The frame that reads the answer lets go of the session.
        let deadline = Instant::now() + WAIT;
        while client.session.is_some() {
            assert!(Instant::now() < deadline, "{version:?}: no answer");
            std::thread::sleep(Duration::from_millis(5));
            frame(&mut client);
            assert!(!client.rec.recording());
        }
        let ended = format!("{:?}", client.machine.state());
        assert!(ended.contains("The server is full"), "{version:?}: {ended}");
        frame(&mut client);
        assert!(client.rec.conn.is_none(), "{version:?}: still followed");
        assert!(client.rec.jobs.is_empty(), "{version:?}: a file is written");
        client.rec_shutdown();
        let library = Library::new(dir.path());
        assert!(library.list_dir(false).is_empty() && library.list_dir(true).is_empty());
    }
}

/// A connection's packets bring their bytes only for a recorder that can use them: with the mod
/// off, or with nothing that ever records, they arrive as they always did.
#[test]
fn only_a_recorder_that_can_record_taps_a_connection() {
    let Some((mut client, _dir)) = client() else {
        return;
    };
    let version = GameVersion::V1_8_9;
    for (enabled, every_game, clip_key, tapped) in [
        (true, true, 0, true),
        (true, false, 88, true),
        (true, false, 0, false),
        (false, true, 88, false),
    ] {
        let settings = &mut client.mods.settings;
        settings.set_enabled("replay", enabled);
        settings.set_bool("replay", ids::AUTO_START, every_game);
        settings.set_key("replay", ids::KEY_CLIP, clip_key);
        let server = Server::with_worlds(version, &[join(version, 7)]);
        client.connect("127.0.0.1", server.port);
        let session = client.session.as_ref().expect("a session");
        assert_eq!(session.raw_tap(), tapped, "before any frame");
        assert_eq!(client.rec.conn.is_some(), tapped);
        client.disconnect();
    }
    client.rec_shutdown();
}
