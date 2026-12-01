//! The local player's own skin in a 1.7.10 session: the one request (against a server on
//! loopback; nothing here reaches Mojang), its answer, when it is made, and who wears it. The
//! tests with a whole client skip without the vanilla jar.

use std::io::{Read as _, Write as _};
use std::sync::Mutex;

use base64::Engine as _;
use mc_protocol::play::s2c as s2c47;
use mc_protocol::v5::{s2c as s2c5, S2CPlay5};
use mc_render::entity::SkinModel;
use mc_version::GameVersion;

use super::*;
use crate::app::appearance::{
    cape_texture_key_for_url, player_cape_url, player_model, player_model_for_tracked,
    player_skin_for_ui, skin_texture_key_for_url, AppearanceState,
};
use crate::app::config::AccessToken;
use crate::net::{NetHandle, ReplaySource};
use crate::session::JoinSettings;
use crate::sync::{ClientEvent, ClientState, PlayerList};

const SKIN_URL: &str = "http://textures.minecraft.net/texture/ownprofileskin";
const CAPE_URL: &str = "http://textures.minecraft.net/texture/ownprofilecape";
const TOKEN: &str = "fake-access-token-0123456789";
const NAME: &str = "OwnProfile";
/// The account, a random (version 4) UUID, and the one an offline-mode server knows it by.
const ACCOUNT: Uuid = Uuid::from_u128(0x1234_5678_9abc_4def_8123_4567_89ab_cdef);
const SERVER_UUID: Uuid = Uuid::from_u128(0x0aaa_bbbb_cccc_3ddd_8eee_ffff_0000_1112);

fn encode(payload: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(payload)
}

/// A `textures` property's value: a slim skin and a cape.
fn property() -> String {
    encode(&format!(
        r#"{{"timestamp":1,"profileId":"{}","profileName":"{NAME}","textures":{{
            "SKIN":{{"url":"{SKIN_URL}","metadata":{{"model":"slim"}}}},
            "CAPE":{{"url":"{CAPE_URL}"}}}}}}"#,
        ACCOUNT.simple()
    ))
}

/// The session service's answer, with `properties` as its property list.
fn profile(properties: &str) -> String {
    format!(
        r#"{{"id":"{}","name":"{NAME}","properties":{properties},"profileActions":[]}}"#,
        ACCOUNT.simple()
    )
}

/// The answer for a profile whose `textures` value is `value`.
fn profile_with(value: &str) -> String {
    profile(&format!(r#"[{{"name":"textures","value":"{value}"}}]"#))
}

fn response(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut bytes = format!("HTTP/1.1 {status}\r\n{headers}Connection: close\r\n\r\n").into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

fn ok(body: &str) -> Vec<u8> {
    let length = format!("Content-Length: {}\r\n", body.len());
    response("200 OK", &length, body.as_bytes())
}

/// A server on loopback that gives every request the same answer, or none (`None`).
struct Mock {
    service: Service,
    heads: Arc<Mutex<Vec<String>>>,
}

impl Mock {
    fn new(answer: Option<Vec<u8>>) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1");
        let port = listener.local_addr().expect("local address").port();
        let heads = Arc::new(Mutex::new(Vec::new()));
        let asked = Arc::clone(&heads);
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for mut stream in listener.incoming().flatten() {
                let mut head = Vec::new();
                let mut buffer = [0u8; 1024];
                while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => head.extend_from_slice(&buffer[..read]),
                    }
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                asked.lock().expect("heads").push(head);
                match &answer {
                    Some(answer) => drop(stream.write_all(answer)),
                    None => held.push(stream),
                }
            }
        });
        let service = Service {
            url: format!("http://127.0.0.1:{port}/session/minecraft/profile/"),
            https_only: false,
            timeout: Duration::from_secs(5),
        };
        Self { service, heads }
    }

    fn heads(&self) -> Vec<String> {
        self.heads.lock().expect("heads").clone()
    }

    fn asked(&self) -> usize {
        self.heads().len()
    }

    /// What a read of the account's profile from this server ends with.
    fn read(&self) -> Answer {
        runtime().block_on(self.service.read(None, ACCOUNT))
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
}

/// Wait (at most 10 s) until `done`.
fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn own_textures() -> OwnTextures {
    let textures = OwnTextures::default();
    textures.end(Answer::property(&property()).expect("a usable property"));
    textures
}

fn skin_image(model: SkinModel) -> mc_render::entity::SkinTexture {
    mc_render::entity::SkinTexture {
        rgba: vec![255u8; 64 * 64 * 4].into(),
        layout: mc_render::entity::skin::SkinLayout::Modern64x64,
        model,
    }
}

// ---- the request --------------------------------------------------------------------------

/// The address is authlib's, to the letter, and only https reaches it.
#[test]
fn the_profile_is_read_from_mojangs_session_service_over_https_only() {
    let mojang = Service::mojang();
    assert_eq!(
        mojang.address(ACCOUNT),
        "https://sessionserver.mojang.com/session/minecraft/profile/\
         123456789abc4def8123456789abcdef?unsigned=true"
    );
    assert!(mojang.https_only);
    assert!(mojang.timeout <= Duration::from_secs(10));

    // The same limit on a loopback server: plain http is refused before anything is sent.
    let mock = Mock::new(Some(ok(&profile_with(&property()))));
    let https_only = Service {
        https_only: true,
        ..mock.service.clone()
    };
    let answer = runtime().block_on(https_only.read(None, ACCOUNT));
    assert!(matches!(answer, Answer::Failed(_)), "{answer:?}");
    assert_eq!(mock.asked(), 0);
}

#[test]
fn the_request_is_one_get_with_the_accounts_id_and_nothing_else_about_the_player() {
    let mock = Mock::new(Some(ok(&profile_with(&property()))));
    let Answer::Textures(value, decoded) = mock.read() else {
        panic!("a usable answer");
    };
    assert_eq!(value, property());
    assert_eq!(decoded.skin_url.as_deref(), Some(SKIN_URL));
    assert_eq!(decoded.cape_url.as_deref(), Some(CAPE_URL));
    assert_eq!(decoded.model, SkinModel::Slim);

    let heads = mock.heads();
    assert_eq!(heads.len(), 1);
    let head = heads[0].to_ascii_lowercase();
    assert!(
        head.starts_with(&format!(
            "get /session/minecraft/profile/{}?unsigned=true http/1.1\r\n",
            ACCOUNT.simple()
        )),
        "{head}"
    );
    let mut names: Vec<&str> = head
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(':').map(|(name, _)| name))
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["accept", "host", "user-agent"]);
}

#[test]
fn a_redirect_is_not_followed_and_an_error_status_is_a_failed_read() {
    let elsewhere = Mock::new(Some(ok(&profile_with(&property()))));
    let location = format!(
        "Location: {}\r\nContent-Length: 0\r\n",
        elsewhere.service.address(ACCOUNT)
    );
    for status in [
        "301 Moved Permanently",
        "302 Found",
        "307 Temporary Redirect",
    ] {
        let answer = Mock::new(Some(response(status, &location, b""))).read();
        assert!(matches!(answer, Answer::Failed(_)), "{status}: {answer:?}");
    }
    assert_eq!(elsewhere.asked(), 0, "never sent on to another address");

    let body = profile_with(&property());
    let length = format!("Content-Length: {}\r\n", body.len());
    for status in [
        "429 Too Many Requests",
        "403 Forbidden",
        "500 Oops",
        "404 No",
    ] {
        let answer = Mock::new(Some(response(status, &length, body.as_bytes()))).read();
        assert!(matches!(answer, Answer::Failed(_)), "{status}: {answer:?}");
    }
    // 204: the service knows no such profile.
    let answer = Mock::new(Some(response("204 No Content", "", b""))).read();
    assert_eq!(answer, Answer::NoTextures);
}

#[test]
fn an_answer_over_the_limit_is_refused_whatever_length_it_declares() {
    // A usable profile, if it were read: the textures come first, then the padding.
    let padded = |padding: usize| {
        format!(
            r#"{{"properties":[{{"name":"textures","value":"{}"}}],"padding":"{}"}}"#,
            property(),
            "x".repeat(padding)
        )
    };
    let small = padded(1024);
    assert!(matches!(
        Mock::new(Some(ok(&small))).read(),
        Answer::Textures(..)
    ));

    let big = padded(MAX_ANSWER_BYTES);
    let chunked = {
        let mut body = Vec::new();
        for chunk in big.as_bytes().chunks(4096) {
            body.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            body.extend_from_slice(chunk);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(b"0\r\n\r\n");
        response("200 OK", "Transfer-Encoding: chunked\r\n", &body)
    };
    let undeclared = response("200 OK", "", big.as_bytes());
    let huge = response("200 OK", "Content-Length: 1099511627776\r\n", b"{");
    for (case, answer) in [
        ("declared", ok(&big)),
        ("chunked", chunked),
        ("undeclared", undeclared),
        ("a terabyte declared", huge),
    ] {
        let answer = Mock::new(Some(answer)).read();
        assert_eq!(
            answer,
            Answer::Failed(format!("an answer over {MAX_ANSWER_BYTES} bytes")),
            "{case}"
        );
    }
}

#[test]
fn a_server_that_never_answers_ends_as_a_failed_read() {
    let mock = Mock::new(None);
    let impatient = Service {
        timeout: Duration::from_millis(200),
        ..mock.service.clone()
    };
    let started = Instant::now();
    let answer = runtime().block_on(impatient.read(None, ACCOUNT));
    assert!(matches!(answer, Answer::Failed(_)), "{answer:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// A failed read logs one line. It names neither the account nor the address (which holds the
/// account's UUID), whatever the failure was.
#[test]
fn a_failed_reads_log_line_never_names_the_account() {
    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("buffer").extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind 127.0.0.1");
        let port = listener.local_addr().expect("local address").port();
        Service {
            url: format!("http://127.0.0.1:{port}/session/minecraft/profile/"),
            https_only: false,
            timeout: Duration::from_secs(5),
        }
    };
    let status = Mock::new(Some(response("500 Oops", "Content-Length: 0\r\n", b"")));
    let broken = Mock::new(Some(response("200 OK", "Content-Length: 99\r\n", b"{")));
    let off_domain = encode(r#"{"textures":{"SKIN":{"url":"http://evil.example/texture/a"}}}"#);
    let unusable = Mock::new(Some(ok(&profile_with(&off_domain))));
    let services = [
        closed,
        status.service.clone(),
        broken.service.clone(),
        unusable.service.clone(),
    ];
    for service in services {
        let answer = runtime().block_on(service.read(None, ACCOUNT));
        let buffer = Buffer::default();
        let writer = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, || OwnTextures::default().end(answer));
        let log = String::from_utf8(buffer.0.lock().expect("buffer").clone()).expect("text");
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(
            log.contains("WARN") && log.contains("default skin"),
            "{log}"
        );
        for secret in [
            ACCOUNT.simple().to_string(),
            ACCOUNT.hyphenated().to_string(),
            NAME.to_owned(),
            TOKEN.to_owned(),
            "127.0.0.1".to_owned(),
            "session/minecraft".to_owned(),
        ] {
            assert!(!log.contains(&secret), "{secret} in {log}");
        }
    }
}

// ---- the answer ---------------------------------------------------------------------------

/// `Iterables.getFirst(profile.getProperties().get("textures"), null)`: the first one counts,
/// with or without a signature.
#[test]
fn an_answer_yields_its_first_textures_property() {
    let other =
        encode(r#"{"textures":{"SKIN":{"url":"http://textures.minecraft.net/texture/second"}}}"#);
    let value = property();
    let answer = Answer::parse(
        profile(&format!(
            r#"[{{"name":"other","value":"{other}"}},
                {{"name":"textures","value":"{value}","signature":"not checked"}},
                {{"name":"textures","value":"{other}"}}]"#
        ))
        .as_bytes(),
    );
    assert_eq!(answer, Answer::property(&value).expect("usable"));

    // An account that never set a skin: the property is there and names nothing.
    let bare = Answer::parse(profile_with(&encode(r#"{"textures":{}}"#)).as_bytes());
    let Answer::Textures(_, decoded) = bare else {
        panic!("{bare:?}");
    };
    assert_eq!(*decoded, ProfileTextures::default());
}

#[test]
fn an_answer_without_textures_is_an_answer() {
    for body in [
        "",
        " \r\n",
        "null",
        &profile("[]"),
        &profile(r#"[{"name":"other","value":"x"}]"#),
        &profile(r#"[{"name":"Textures","value":"x"}]"#),
    ] {
        assert_eq!(Answer::parse(body.as_bytes()), Answer::NoTextures, "{body}");
    }
}

/// Nothing a hostile answer holds becomes a texture: bodies that are not the profile object,
/// values of the wrong type, and textures from anywhere but Mojang's texture server.
#[test]
fn a_hostile_answer_leaves_the_default_skin() {
    let url = |url: &str| {
        profile_with(&encode(&format!(
            r#"{{"textures":{{"SKIN":{{"url":"{url}"}}}}}}"#
        )))
    };
    let cape = |cape: &str| {
        profile_with(&encode(&format!(
            r#"{{"textures":{{"SKIN":{{"url":"{SKIN_URL}"}},"CAPE":{{"url":"{cape}"}}}}}}"#
        )))
    };
    let deep = "[".repeat(20_000);
    let mut bodies = vec![
        "<html>maintenance</html>".to_owned(),
        "{".to_owned(),
        "[]".to_owned(),
        "7".to_owned(),
        "\"textures\"".to_owned(),
        "{}".to_owned(),
        deep.clone(),
        profile(&deep),
        profile("null"),
        profile("{}"),
        profile("7"),
        profile(r#"[{"name":"textures"}]"#),
        profile(r#"[{"name":"textures","value":null}]"#),
        profile(r#"[{"name":"textures","value":7}]"#),
        profile(r#"[{"name":"textures","value":["x"]}]"#),
        profile(r#"[{"name":"textures","value":{"x":1}}]"#),
        profile_with(""),
        profile_with("not base64!"),
        profile_with(&encode("not json")),
        profile_with(&encode("[]")),
        profile_with(&encode("{}")),
        profile_with(&encode(&deep)),
        r#"{"error":"TooManyRequestsException","errorMessage":"x"}"#.to_owned(),
    ];
    for off in [
        "http://evil.example/texture/a",
        "https://textures.minecraft.net.evil.example/texture/a",
        "http://user@textures.minecraft.net/texture/a",
        "http://textures.minecraft.net:81/texture/a",
        "http://sessionserver.mojang.com/session/minecraft/profile/a",
        "http://127.0.0.1/texture/a",
        "file:///c:/texture/a",
        "//textures.minecraft.net/texture/a",
        "http://textures.minecraft.net/texture/../a",
        "",
    ] {
        bodies.push(url(off));
        bodies.push(cape(off));
    }
    for body in &bodies {
        let answer = Answer::parse(body.as_bytes());
        let shown = &body[..body.len().min(200)];
        assert!(matches!(answer, Answer::Failed(_)), "{shown}: {answer:?}");
        let textures = OwnTextures::default();
        textures.end(answer);
        assert!(textures.profile().is_none(), "{shown}");
    }
    // Bytes that are not text at all.
    assert!(matches!(Answer::parse(&[0xFF, 0xFE, 0]), Answer::Failed(_)));
    // Control: the same shapes with a Mojang texture are used.
    assert!(matches!(
        Answer::parse(url(SKIN_URL).as_bytes()),
        Answer::Textures(..)
    ));
    assert!(matches!(
        Answer::parse(cape(CAPE_URL).as_bytes()),
        Answer::Textures(..)
    ));
}

// ---- when it is read ----------------------------------------------------------------------

/// authlib keeps an answer for six hours per profile. A read that failed is tried again at the
/// next connection, or at a later join of the same one, never in a loop; one that is still going
/// is not doubled.
#[test]
fn an_account_is_read_once_in_six_hours_and_a_failed_read_again_at_a_later_join() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("test runtime");
    let start = Instant::now();
    let hours = |hours: u64| start + Duration::from_secs(hours * 3600);
    let seconds = |seconds: u64| start + Duration::from_secs(seconds);
    let other = Uuid::from_u128(0x1111_2222_3333_4444_8555_6666_7777_8888);
    let on = |mock: &Mock| OwnProfiles {
        service: Some(mock.service.clone()),
        reads: HashMap::new(),
    };
    // A join, the connection's first or a later one.
    let join = |own: &mut OwnProfiles, account: Uuid, first: bool, at: Instant| {
        own.join(account, first, None, runtime.handle(), at)
            .expect("a service")
    };
    let same = |a: &OwnTextures, b: &OwnTextures| Arc::ptr_eq(&a.0, &b.0);

    let mock = Mock::new(Some(ok(&profile_with(&property()))));
    let mut own = on(&mock);
    let first = join(&mut own, ACCOUNT, true, start);
    wait("the answer", || first.profile().is_some());
    for at in [start, seconds(1), hours(5)] {
        for new_connection in [true, false] {
            let again = join(&mut own, ACCOUNT, new_connection, at);
            assert!(same(&again, &first), "the kept answer");
        }
    }
    assert_eq!(mock.asked(), 1);
    // Another account is another read; going back to the first is not.
    let second = join(&mut own, other, true, hours(1));
    wait("the other account's answer", || second.profile().is_some());
    assert!(same(&join(&mut own, ACCOUNT, true, hours(1)), &first));
    assert_eq!(mock.asked(), 2);
    assert!(mock.heads()[1].contains(&other.simple().to_string()));
    // Six hours later it is read again.
    let fresh = join(&mut own, ACCOUNT, false, hours(6));
    assert!(!same(&fresh, &first));
    wait("the answer six hours later", || fresh.profile().is_some());
    assert_eq!(mock.asked(), 3);

    // A profile without textures is an answer too: kept, not asked for again.
    let mock = Mock::new(Some(ok(&profile("[]"))));
    let mut own = on(&mock);
    let none = join(&mut own, ACCOUNT, true, start);
    wait("the answer", || none.0.get().is_some());
    assert!(same(&join(&mut own, ACCOUNT, true, hours(5)), &none));
    assert_eq!(mock.asked(), 1);

    // A read that failed: the connection's joins right after it ask for nothing, a later one
    // reads again, and so does the next connection's first join, at once.
    let mock = Mock::new(Some(response("500 Oops", "Content-Length: 0\r\n", b"")));
    let mut own = on(&mock);
    let failed = join(&mut own, ACCOUNT, true, start);
    wait("the failure", || failed.failed());
    for _ in 0..100 {
        let again = join(&mut own, ACCOUNT, false, seconds(29));
        assert!(same(&again, &failed), "no new read");
        assert!(again.profile().is_none(), "the default skin stays");
    }
    assert_eq!(mock.asked(), 1, "a hundred joins, one request");
    let retried = join(&mut own, ACCOUNT, false, seconds(30));
    assert!(!same(&retried, &failed));
    wait("the second failure", || retried.failed());
    assert_eq!(mock.asked(), 2);
    // The service is back: the next connection's read is kept.
    own.service = Some(Mock::new(Some(ok(&profile_with(&property())))).service);
    let recovered = join(&mut own, ACCOUNT, true, seconds(31));
    assert!(!same(&recovered, &retried));
    wait("the answer", || recovered.profile().is_some());
    assert!(same(&join(&mut own, ACCOUNT, true, hours(5)), &recovered));

    // Still being read: every join waits for that one.
    let mock = Mock::new(None);
    let mut own = on(&mock);
    let reading = join(&mut own, ACCOUNT, true, start);
    for at in [seconds(1), seconds(31), hours(1)] {
        for new_connection in [true, false] {
            let again = join(&mut own, ACCOUNT, new_connection, at);
            assert!(same(&again, &reading));
        }
    }
    wait("the request", || mock.asked() == 1);
    assert!(reading.profile().is_none());
    runtime.shutdown_background();
}

/// This crate's own tests never ask Mojang: without a server of its own a client reads nothing.
#[test]
fn tests_have_no_session_service() {
    let mut own = OwnProfiles::default();
    let runtime = runtime();
    let textures = own.join(ACCOUNT, true, None, runtime.handle(), Instant::now());
    assert!(textures.is_none());
    assert!(own.reads.is_empty());
}

fn session(version: GameVersion) -> Session {
    let (handle, _to_game, _to_net) = NetHandle::new_pair();
    Session::with_version(handle, JoinSettings::default(), version)
}

fn account(uuid: Uuid) -> mc_auth::Session {
    mc_auth::Session::new(uuid, NAME, TOKEN)
}

fn launcher() -> ClientConfig {
    ClientConfig {
        login: LoginMode::Launcher {
            username: NAME.to_owned(),
            uuid: ACCOUNT,
            access_token: AccessToken::new(TOKEN),
        },
        ..ClientConfig::default()
    }
}

/// A capture of a 1.7.10 connection: one chat line.
fn capture() -> ReplaySource {
    use mc_parity::capture::{CaptureMeta, Direction, Recorder};
    let mut recorder = Recorder::new(CaptureMeta {
        protocol: 5,
        address: "test".into(),
        started_at_unix_millis: 0,
    });
    let chat = S2CPlay5::Chat(s2c5::Chat {
        component: r#"{"text":"hi"}"#.to_owned(),
    });
    let mut frame = mc_protocol::PacketBuffer::new();
    frame.write_varint(chat.id());
    chat.write(&mut frame);
    recorder.record_at(
        Direction::Clientbound,
        mc_protocol::State::Play,
        0,
        frame.as_slice(),
    );
    ReplaySource::from_capture(&recorder.finish(), "x".into(), 1000).expect("source")
}

#[test]
fn only_a_signed_in_1_7_10_connection_reads_a_profile() {
    let v17 = session(GameVersion::V1_7_10);
    let auth = account(ACCOUNT);
    let read = |session: &Session, config: &ClientConfig, auth: Option<&mc_auth::Session>| {
        account_to_read(session, config, auth, true)
    };
    assert_eq!(read(&v17, &launcher(), Some(&auth)), Some(ACCOUNT));
    let microsoft = ClientConfig {
        login: LoginMode::Microsoft,
        ..ClientConfig::default()
    };
    assert_eq!(read(&v17, &microsoft, Some(&auth)), Some(ACCOUNT));
    // The account signed in, never the UUID the server knows the player by.
    let mut named = session(GameVersion::V1_7_10);
    named.state_mut().local.uuid = SERVER_UUID;
    assert_eq!(read(&named, &launcher(), Some(&auth)), Some(ACCOUNT));

    // 1.8.9: the tab list carries the profile.
    let v18 = session(GameVersion::V1_8_9);
    assert_eq!(read(&v18, &launcher(), Some(&auth)), None);
    // Nobody signed in, the developer's offline login, an offline account, no account at all.
    assert_eq!(read(&v17, &microsoft, None), None);
    let offline = ClientConfig {
        login: LoginMode::Offline("Dev".to_owned()),
        ..ClientConfig::default()
    };
    assert_eq!(read(&v17, &offline, Some(&auth)), None);
    assert_eq!(SERVER_UUID.get_version_num(), 3);
    let offline_account = account(SERVER_UUID);
    assert_eq!(read(&v17, &launcher(), Some(&offline_account)), None);
    let nil = account(Uuid::nil());
    assert_eq!(read(&v17, &launcher(), Some(&nil)), None);
    // A watched Aero replay, a capture, a `--replay` run.
    let driven = Session::with_version(
        NetHandle::driven(),
        JoinSettings::default(),
        GameVersion::V1_7_10,
    );
    assert_eq!(read(&driven, &launcher(), Some(&auth)), None);
    let captured = Session::with_version(
        NetHandle::replay(capture()),
        JoinSettings::default(),
        GameVersion::V1_7_10,
    );
    assert_eq!(read(&captured, &launcher(), Some(&auth)), None);
    let replay_run = ClientConfig {
        replay: Some("x.mccap".into()),
        ..launcher()
    };
    assert_eq!(read(&v17, &replay_run, Some(&auth)), None);
    // Skin downloads off (`MC_NO_SKIN_DOWNLOADS=1`, benchmarks).
    assert_eq!(account_to_read(&v17, &launcher(), Some(&auth), false), None);
}

// ---- who wears it -------------------------------------------------------------------------

/// The local player is looked up by the UUID the server knows it by and wears the account's own
/// skin, arms and cape. Another player, with or without a profile of its own, does not.
#[test]
fn the_local_player_wears_it_and_no_other_player_does() {
    let mut appearance = AppearanceState::new();
    let key = skin_texture_key_for_url(SKIN_URL).expect("a key");
    // Both UUIDs have the classic default model, so a slim answer can only be the profile's.
    let local = Uuid::from_u128(0x10);
    let other = Uuid::from_u128(0x20);
    for uuid in [local, other] {
        assert_eq!(
            SkinModel::default_for_uuid(uuid.as_u128()),
            SkinModel::Classic
        );
    }
    let mut players = PlayerList::new();
    players.set_own_textures(local, own_textures());

    // Before its image is there: the default, and one request for the account's own image.
    assert_eq!(
        player_skin_for_ui(&mut appearance, &players, local),
        (SkinModel::Classic, None)
    );
    assert!(appearance.skins.is_inflight(&key));
    assert_eq!(appearance.skins.stats().0, 1);
    appearance.skins.insert(&key, skin_image(SkinModel::Slim));
    let (model, skin) = player_skin_for_ui(&mut appearance, &players, local);
    assert_eq!(model, SkinModel::Slim);
    assert_eq!(skin.expect("the own skin").0, key);
    assert_eq!(player_model(&players, local), SkinModel::Slim);
    assert_eq!(player_cape_url(&players, local).as_deref(), Some(CAPE_URL));

    // Anyone else keeps the default.
    assert_eq!(
        player_skin_for_ui(&mut appearance, &players, other),
        (SkinModel::Classic, None)
    );
    assert_eq!(player_model(&players, other), SkinModel::Classic);
    assert_eq!(player_cape_url(&players, other), None);

    // It is not a tab-list row, and nothing is worn while it is being read or when that failed.
    assert!(players.is_empty() && players.get(&local).is_none());
    for textures in [OwnTextures::default(), {
        let failed = OwnTextures::default();
        failed.end(Answer::Failed("no".to_owned()));
        failed
    }] {
        players.set_own_textures(local, textures);
        assert_eq!(
            player_skin_for_ui(&mut appearance, &players, local),
            (SkinModel::Classic, None)
        );
        assert_eq!(player_cape_url(&players, local), None);
    }

    // Without one (every 1.8.9 session) the list answers as it always did.
    let none = PlayerList::new();
    assert_eq!(player_model(&none, local), SkinModel::Classic);
    assert_eq!(player_cape_url(&none, local), None);
}

/// A remote player keeps the profile its spawn packet had, even one spawned under the local
/// player's UUID without textures.
#[test]
fn a_remote_player_never_wears_the_local_players_textures() {
    let local = Uuid::from_u128(0x10);
    let mut state = ClientState::new();
    state.local.uuid = local;
    state.players.set_own_textures(local, own_textures());
    let mut events = Vec::new();
    for (entity_id, uuid) in [(5, Uuid::from_u128(0x20)), (6, local)] {
        crate::sync::dispatch_v5::apply_v5(
            &mut state,
            S2CPlay5::SpawnPlayer(s2c5::SpawnPlayer {
                entity_id,
                uuid,
                name: "Other".to_owned(),
                properties: Vec::new(),
                x: 0,
                y: 64 * 32,
                z: 0,
                yaw: mc_protocol::Angle(0),
                pitch: mc_protocol::Angle(0),
                current_item: 0,
                metadata: Vec::new(),
            }),
            &mut events,
        )
        .expect("spawns");
        let tracked = state.entities.get(entity_id).expect("tracked");
        assert!(tracked.player_profile().is_some(), "the packet's profile");
        assert_eq!(
            player_model_for_tracked(&state.players, tracked),
            SkinModel::Classic
        );
    }
}

/// The client's whole path: a join in a signed-in 1.7.10 session asks for the account's own
/// profile once, waits for nothing, and the local player (under the UUID the server gave it)
/// then wears it; joining again, on this connection or the next, asks no more. A 1.8.9 join,
/// an offline login, a watched replay and a client with skin downloads off ask for nothing.
#[test]
fn joining_a_1_7_10_world_reads_the_accounts_own_profile_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = ClientConfig {
        game_dir: dir.path().to_path_buf(),
        login: LoginMode::Offline("Dev".to_owned()),
        ..ClientConfig::default()
    }
    .with_discovered_assets();
    if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
        eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
        return;
    }
    let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
    client.set_skin_downloads(true);
    client.auth = Some(account(ACCOUNT));
    let join = |client: &mut Client, session: Session| {
        client.session = Some(session);
        let session = client.session.as_mut().expect("a session");
        session.state_mut().local.uuid = SERVER_UUID;
        client.react(&ClientEvent::JoinedGame(Box::new(s2c47::JoinGame {
            entity_id: 1,
            hardcore_mode: false,
            game_mode: 0,
            dimension: 0,
            difficulty: 1,
            max_players: 20,
            level_type: "default".to_owned(),
            reduced_debug_info: false,
        })));
    };
    let worn = |client: &Client| {
        let state = client.session.as_ref().expect("a session").state();
        state
            .players
            .own_profile(state.local.uuid)
            .map(|(_, profile)| profile.skin_url.clone())
    };
    let service = |client: &mut Client, mock: &Mock| {
        client.appearance.own_profiles = OwnProfiles {
            service: Some(mock.service.clone()),
            reads: HashMap::new(),
        };
    };
    let v17 = || session(GameVersion::V1_7_10);
    let online = launcher().login;

    // Nothing to ask for: the default skin, and not one request.
    let mock = Mock::new(Some(ok(&profile_with(&property()))));
    service(&mut client, &mock);
    join(&mut client, v17()); // the developer's offline login
    assert!(worn(&client).is_none());
    client.config.login = online.clone();
    join(&mut client, session(GameVersion::V1_8_9));
    assert!(worn(&client).is_none());
    let driven = Session::with_version(
        NetHandle::driven(),
        JoinSettings::default(),
        GameVersion::V1_7_10,
    );
    join(&mut client, driven);
    assert!(worn(&client).is_none());
    client.set_skin_downloads(false);
    join(&mut client, v17());
    client.set_skin_downloads(true);
    client.config.replay = Some("x.mccap".into());
    join(&mut client, v17());
    client.config.replay = None;
    let auth = client.auth.take();
    join(&mut client, v17());
    client.auth = auth;
    assert!(client.appearance.own_profiles.reads.is_empty());
    assert!(worn(&client).is_none());

    // A service that never answers: the join is over all the same.
    let silent = Mock::new(None);
    service(&mut client, &silent);
    join(&mut client, v17());
    assert!(worn(&client).is_none());
    wait("the request", || silent.asked() == 1);

    // A read that fails: another join of that connection asks for nothing more.
    let failed = |client: &Client| {
        client.appearance.own_profiles.reads[&ACCOUNT]
            .textures
            .failed()
    };
    let broken = Mock::new(Some(response("500 Oops", "Content-Length: 0\r\n", b"")));
    service(&mut client, &broken);
    join(&mut client, v17());
    wait("the failure", || failed(&client));
    let same = client.session.take().expect("a session");
    join(&mut client, same);
    assert!(failed(&client) && worn(&client).is_none());
    assert_eq!(broken.asked(), 1);

    // The next connection asks again. The answer: the local player wears it, under the UUID the
    // server gave it.
    client.appearance.own_profiles.service = Some(mock.service.clone());
    join(&mut client, v17());
    wait("the answer", || worn(&client).is_some());
    assert_eq!(worn(&client), Some(Some(SKIN_URL.to_owned())));
    let (players, uuid) = {
        let state = client.session.as_ref().expect("a session").state();
        (state.players.clone(), state.local.uuid)
    };
    assert_eq!(uuid, SERVER_UUID);
    let _ = player_skin_for_ui(&mut client.appearance, &players, uuid);
    let key = skin_texture_key_for_url(SKIN_URL).expect("a key");
    assert!(client.appearance.skins.is_inflight(&key) || client.appearance.skins.contains(&key));
    assert!(cape_texture_key_for_url(CAPE_URL).is_some());
    assert_eq!(player_cape_url(&players, uuid).as_deref(), Some(CAPE_URL));

    // A proxy's second JoinGame on this connection, and a whole new connection.
    let same = client.session.take().expect("a session");
    join(&mut client, same);
    assert!(worn(&client).is_some());
    join(&mut client, v17());
    assert!(worn(&client).is_some(), "at once: it was read before");

    let heads = mock.heads();
    assert_eq!(heads.len(), 1, "one request for all of it");
    let asked = format!(
        "GET /session/minecraft/profile/{}?unsigned=true HTTP/1.1\r\n",
        ACCOUNT.simple()
    );
    assert!(heads[0].starts_with(&asked), "{}", heads[0]);
    for private in [TOKEN, NAME] {
        assert!(!heads[0].contains(private), "{}", heads[0]);
    }
    for uuid in [
        SERVER_UUID.simple().to_string(),
        SERVER_UUID.hyphenated().to_string(),
    ] {
        assert!(!heads[0].contains(&uuid), "{}", heads[0]);
    }
}

// ---- replays ------------------------------------------------------------------------------

/// The tag survives the file's JSON whole, and a file from another hand is held to the same
/// rules as an answer.
#[test]
fn a_replays_textures_are_checked_like_an_answers() {
    let mut meta = ReplayMeta {
        protocol: 5,
        ..ReplayMeta::default()
    };
    assert!(OwnTextures::recorded(&meta).is_none(), "an older file");
    OwnTextures::record(&mut meta, &property());
    let read = ReplayMeta::from_json(&meta.to_json()).expect("reads");
    let textures = OwnTextures::recorded(&read).expect("the recorded textures");
    let (value, profile) = textures.profile().expect("known at once");
    assert_eq!(value, property());
    assert_eq!(profile.skin_url.as_deref(), Some(SKIN_URL));
    assert_eq!(profile.cape_url.as_deref(), Some(CAPE_URL));

    let off_domain = encode(r#"{"textures":{"SKIN":{"url":"http://evil.example/texture/a"}}}"#);
    for value in ["", "not base64!", &encode("[]"), &off_domain] {
        meta.tags.insert(REPLAY_TAG.to_owned(), value.to_owned());
        assert!(OwnTextures::recorded(&meta).is_none(), "{value}");
    }

    // A value longer than a reader keeps is not stored at all.
    let mut long = ReplayMeta::default();
    let longest = "a".repeat(mc_replay::MAX_META_TEXT_CHARS);
    OwnTextures::record(&mut long, &format!("{longest}a"));
    assert!(long.tags.is_empty());
    OwnTextures::record(&mut long, &longest);
    assert_eq!(long.tags.get(REPLAY_TAG), Some(&longest));
}
