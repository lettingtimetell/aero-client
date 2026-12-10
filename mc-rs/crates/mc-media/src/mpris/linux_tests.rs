//! The Linux backend against a fake bus with fake players: choosing, reading, commands, signals,
//! failures and covers, then the whole hub on top. No test reaches a real bus, except the
//! `live_*` ones at the end, which are ignored and run by hand.

use std::io;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use super::backend::{read_cover_file, Connector, MprisBackend};
use super::tests::{dict, properties};
use super::web_cover::{MakeFetch, WebCovers};
use super::{PATH, PLAYER, PREFIX};
use crate::dbus::connection::Connection;
use crate::dbus::testbus::TestBus;
use crate::dbus::wire::{Message, Value, NO_AUTO_START};
use crate::dbus::{BUS_INTERFACE, BUS_NAME, BUS_PATH, PROPERTIES};
use crate::worker::tests::eventually;
use crate::worker::{Backend, Msg, Poll, Reading, Waker};
use crate::{MediaCommand, MediaHub, SourceFilter};

fn string(text: &str) -> Value {
    Value::Str(text.to_owned())
}

#[derive(Debug, Clone)]
struct FakePlayer {
    name: String,
    owner: String,
    properties: Value,
    hung: bool,
}

fn player(short_name: &str, owner: &str, status: &str, title: &str) -> FakePlayer {
    FakePlayer {
        name: format!("{PREFIX}{short_name}"),
        owner: owner.to_owned(),
        properties: properties(status, title, None),
        hung: false,
    }
}

/// Replaces (or adds) one property in an `a{sv}` dictionary.
fn set_property(properties: &mut Value, name: &str, value: Value) {
    let Value::Array(_, entries) = properties else {
        panic!("not a dictionary");
    };
    let entry = Value::DictEntry(
        Box::new(string(name)),
        Box::new(Value::Variant(Box::new(value))),
    );
    match entries
        .iter_mut()
        .find(|entry| matches!(entry, Value::DictEntry(key, _) if key.as_str() == Some(name)))
    {
        Some(existing) => *existing = entry,
        None => entries.push(entry),
    }
}

/// The fake bus's players and what they were asked.
#[derive(Debug, Default)]
struct World {
    players: Vec<FakePlayer>,
    /// Every call to a player, as `"<owner> <member>"` (`Set` with its level).
    calls: Vec<String>,
    rules: Vec<String>,
    /// Refuse match rules with `arg0namespace`, like a very old bus.
    refuse_namespace_rules: bool,
}

/// The fake bus: the bus's own methods, then each player's.
fn handle(world: &Mutex<World>, call: &Message) -> Vec<Message> {
    let mut world = world.lock().unwrap();
    let member = call.member.clone().unwrap_or_default();
    let reply = |body: Vec<Value>| vec![Message::method_return(call, body)];
    let error = |name: &str| vec![Message::error(call, name, "from the fake bus")];
    if call.destination.as_deref() == Some(BUS_NAME) {
        return match member.as_str() {
            "AddMatch" => {
                let rule = call
                    .body
                    .first()
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if world.refuse_namespace_rules && rule.contains("arg0namespace") {
                    return error("org.freedesktop.DBus.Error.MatchRuleInvalid");
                }
                world.rules.push(rule.to_owned());
                reply(Vec::new())
            }
            "ListNames" => {
                let mut names = vec![
                    BUS_NAME.to_owned(),
                    ":1.1".to_owned(),
                    "org.example.NotAPlayer".to_owned(),
                ];
                for player in &world.players {
                    names.push(player.owner.clone());
                    names.push(player.name.clone());
                }
                reply(vec![Value::Array(
                    "s".to_owned(),
                    names.into_iter().map(Value::Str).collect(),
                )])
            }
            "GetNameOwner" => {
                let name = call
                    .body
                    .first()
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match world.players.iter().find(|player| player.name == name) {
                    Some(player) => reply(vec![string(&player.owner)]),
                    None => error("org.freedesktop.DBus.Error.NameHasNoOwner"),
                }
            }
            _ => error("org.freedesktop.DBus.Error.UnknownMethod"),
        };
    }
    let destination = call.destination.clone().unwrap_or_default();
    let Some(index) = world
        .players
        .iter()
        .position(|player| player.owner == destination)
    else {
        return error("org.freedesktop.DBus.Error.ServiceUnknown");
    };
    let record = match member.as_str() {
        "Set" => format!(
            "{destination} Set {:?}",
            call.body.get(2).and_then(Value::as_f64)
        ),
        _ => format!("{destination} {member}"),
    };
    world.calls.push(record);
    let player = &mut world.players[index];
    if player.hung {
        return Vec::new();
    }
    let mut replies = match (call.interface.as_deref(), member.as_str()) {
        (Some(PROPERTIES), "GetAll") => reply(vec![player.properties.clone()]),
        (Some(PROPERTIES), "Get") => {
            let name = call.body.get(1).and_then(Value::as_str).unwrap_or_default();
            match player.properties.dict_get(name) {
                Some(value) => reply(vec![value.clone()]),
                None => error("org.freedesktop.DBus.Error.InvalidArgs"),
            }
        }
        (Some(PROPERTIES), "Set") => {
            if let Some(level) = call.body.get(2).and_then(Value::as_f64) {
                // This player keeps two decimals, to show the read-back.
                let kept = (level.clamp(0.0, 1.0) * 100.0).round() / 100.0;
                set_property(&mut player.properties, "Volume", Value::Double(kept));
            }
            reply(Vec::new())
        }
        (Some(PLAYER), "PlayPause" | "Play" | "Pause" | "Next" | "Previous") => reply(Vec::new()),
        _ => error("org.freedesktop.DBus.Error.UnknownMethod"),
    };
    for reply in &mut replies {
        reply.sender = Some(destination.clone());
    }
    replies
}

fn name_owner_changed(name: &str, old_owner: &str, new_owner: &str) -> Message {
    let mut signal = Message::signal(
        BUS_PATH,
        BUS_INTERFACE,
        "NameOwnerChanged",
        vec![string(name), string(old_owner), string(new_owner)],
    );
    signal.sender = Some(BUS_NAME.to_owned());
    signal
}

fn properties_changed(owner: &str, changed: Value) -> Message {
    let mut signal = Message::signal(
        PATH,
        PROPERTIES,
        "PropertiesChanged",
        vec![
            string(PLAYER),
            changed,
            Value::Array("s".to_owned(), Vec::new()),
        ],
    );
    signal.sender = Some(owner.to_owned());
    signal
}

/// A connector to a new fake bus over `world` for each connection, keeping the buses.
fn connector(
    world: &Arc<Mutex<World>>,
    buses: &Arc<Mutex<Vec<TestBus>>>,
    connects: &Arc<AtomicUsize>,
    unavailable: &Arc<AtomicBool>,
) -> Connector {
    let (world, buses) = (Arc::clone(world), Arc::clone(buses));
    let (connects, unavailable) = (Arc::clone(connects), Arc::clone(unavailable));
    Box::new(move |on_event| {
        connects.fetch_add(1, Ordering::SeqCst);
        if unavailable.load(Ordering::SeqCst) {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no bus here"));
        }
        let (client, server) = UnixStream::pair()?;
        let world = Arc::clone(&world);
        buses
            .lock()
            .unwrap()
            .push(TestBus::serve(server, move |call| handle(&world, call)));
        Connection::start(client, Some(1000), on_event)
    })
}

struct Harness {
    world: Arc<Mutex<World>>,
    buses: Arc<Mutex<Vec<TestBus>>>,
    connects: Arc<AtomicUsize>,
    unavailable: Arc<AtomicBool>,
    waker: Waker,
    wakes: mpsc::Receiver<Msg>,
    backend: MprisBackend,
}

fn harness(players: Vec<FakePlayer>) -> Harness {
    harness_with(players, |_| None)
}

/// A harness whose backend shows web covers from `covers`, given the backend's waker.
fn harness_with(
    players: Vec<FakePlayer>,
    covers: impl FnOnce(Waker) -> Option<WebCovers>,
) -> Harness {
    let world = Arc::new(Mutex::new(World {
        players,
        ..World::default()
    }));
    let buses = Arc::default();
    let connects = Arc::default();
    let unavailable = Arc::default();
    let (waker, wakes) = Waker::detached();
    let mut backend = MprisBackend::with_connector(
        waker.clone(),
        connector(&world, &buses, &connects, &unavailable),
        Duration::from_millis(300),
    );
    if let Some(covers) = covers(waker.clone()) {
        backend = backend.with_web_covers(covers);
    }
    Harness {
        world,
        buses,
        connects,
        unavailable,
        waker,
        wakes,
        backend,
    }
}

impl Harness {
    fn poll(&mut self, filter: SourceFilter) -> Poll {
        self.backend.poll(filter)
    }

    fn reading(&mut self, filter: SourceFilter) -> Reading {
        match self.poll(filter) {
            Poll::Player(reading) => reading,
            other => panic!("expected a player, got {other:?}"),
        }
    }

    /// Sends `signal` from the current bus and waits until the backend's handler has woken.
    fn signal(&mut self, signal: Message) {
        while self.wakes.try_recv().is_ok() {}
        self.waker.rearm();
        self.buses
            .lock()
            .unwrap()
            .last()
            .expect("connected")
            .emit(signal);
        assert!(
            self.wakes.recv_timeout(Duration::from_secs(10)).is_ok(),
            "the signal woke the worker"
        );
    }

    fn take_calls(&self) -> Vec<String> {
        std::mem::take(&mut self.world.lock().unwrap().calls)
    }

    fn edit(&self, owner: &str, edit: impl FnOnce(&mut FakePlayer)) {
        let mut world = self.world.lock().unwrap();
        let player = world
            .players
            .iter_mut()
            .find(|player| player.owner == owner)
            .expect("a player");
        edit(player);
    }

    fn set(&self, owner: &str, name: &str, value: Value) {
        self.edit(owner, |player| {
            set_property(&mut player.properties, name, value)
        });
    }
}

#[test]
fn a_playing_spotify_is_followed_and_read() {
    let mut h = harness(vec![player("spotify", ":1.10", "Playing", "Song")]);
    let reading = h.reading(SourceFilter::Spotify);
    assert_eq!(reading.source_app, "org.mpris.MediaPlayer2.spotify");
    assert_eq!(reading.title, "Song");
    assert_eq!(reading.artist, "Artist A, Artist B");
    assert_eq!(reading.album, "Album");
    assert_eq!(reading.playing, Some(true));
    assert_eq!(reading.position_ms, Some(30_500));
    assert_eq!(reading.duration_ms, Some(200_000));
    assert!(reading.can_play_pause && reading.can_next && reading.can_previous);
    assert!(reading.media_changed, "the first reading of a player");
    assert!(!h.reading(SourceFilter::Spotify).media_changed);
    assert_eq!(h.backend.volume(), Some(0.6));
    assert_eq!(h.connects.load(Ordering::SeqCst), 1, "one connection");

    let rules = h.world.lock().unwrap().rules.clone();
    assert_eq!(rules.len(), 3, "{rules:?}");
    assert!(rules[0].contains("member='NameOwnerChanged'"));
    assert!(rules[0].contains("arg0namespace='org.mpris.MediaPlayer2'"));
    assert!(rules[1].contains("member='PropertiesChanged'"));
    assert!(rules[2].contains("member='Seeked'"));
    // Calls to players never start a program.
    let bus = h.buses.lock().unwrap();
    let to_players: Vec<Message> = bus
        .last()
        .unwrap()
        .received()
        .into_iter()
        .filter(|message| message.destination.as_deref() == Some(":1.10"))
        .collect();
    assert!(!to_players.is_empty());
    assert!(to_players
        .iter()
        .all(|message| message.flags & NO_AUTO_START != 0));
}

#[test]
fn the_spotify_filter_ignores_other_players_and_any_prefers_what_plays() {
    let mut h = harness(vec![
        player("spotify", ":1.10", "Paused", "Paused song"),
        player("firefox.instance_1_2", ":1.11", "Playing", "A video"),
    ]);
    assert_eq!(h.reading(SourceFilter::Spotify).title, "Paused song");
    let any = h.reading(SourceFilter::Any);
    assert_eq!(
        any.title, "A video",
        "a new filter chooses again: playing first"
    );
    assert!(any.media_changed);
    // Spotify starts playing too: among players that play, Spotify.
    h.set(":1.10", "PlaybackStatus", string("Playing"));
    h.signal(properties_changed(
        ":1.10",
        dict(&[("PlaybackStatus", string("Playing"))]),
    ));
    assert_eq!(h.reading(SourceFilter::Any).title, "Paused song");
    // No Spotify at all: the Spotify filter finds nothing.
    let mut h = harness(vec![player("video", ":1.12", "Playing", "Clip")]);
    assert_eq!(h.poll(SourceFilter::Spotify), Poll::NoPlayer);
    assert_eq!(h.reading(SourceFilter::Any).title, "Clip");
}

#[test]
fn players_coming_and_going_are_noticed_and_the_one_followed_stays_among_equals() {
    let mut h = harness(Vec::new());
    assert_eq!(h.poll(SourceFilter::Any), Poll::NoPlayer);
    // One appears, paused.
    h.world
        .lock()
        .unwrap()
        .players
        .push(player("bbb", ":1.20", "Paused", "B"));
    h.signal(name_owner_changed(
        "org.mpris.MediaPlayer2.bbb",
        "",
        ":1.20",
    ));
    assert_eq!(h.reading(SourceFilter::Any).title, "B");
    // Another appears, also paused, with a name that sorts first: the one followed stays.
    h.world
        .lock()
        .unwrap()
        .players
        .push(player("aaa", ":1.21", "Paused", "A"));
    h.signal(name_owner_changed(
        "org.mpris.MediaPlayer2.aaa",
        "",
        ":1.21",
    ));
    let reading = h.reading(SourceFilter::Any);
    assert_eq!(reading.title, "B");
    assert!(!reading.media_changed, "still the same player");
    // It starts playing: it is chosen.
    h.set(":1.21", "PlaybackStatus", string("Playing"));
    h.signal(properties_changed(
        ":1.21",
        dict(&[("PlaybackStatus", string("Playing"))]),
    ));
    assert_eq!(h.reading(SourceFilter::Any).title, "A");
    // It goes away: back to the other.
    h.world
        .lock()
        .unwrap()
        .players
        .retain(|p| p.owner != ":1.21");
    h.signal(name_owner_changed(
        "org.mpris.MediaPlayer2.aaa",
        ":1.21",
        "",
    ));
    assert_eq!(h.reading(SourceFilter::Any).title, "B");
    // The last one goes: nothing.
    h.world.lock().unwrap().players.clear();
    h.signal(name_owner_changed(
        "org.mpris.MediaPlayer2.bbb",
        ":1.20",
        "",
    ));
    assert_eq!(h.poll(SourceFilter::Any), Poll::NoPlayer);
}

#[test]
fn a_player_that_stops_empty_gives_way_without_a_signal() {
    let mut h = harness(vec![
        player("spotify", ":1.10", "Playing", "Song"),
        player("video", ":1.12", "Paused", "Clip"),
    ]);
    assert_eq!(h.reading(SourceFilter::Any).title, "Song");
    h.edit(":1.10", |p| {
        p.properties = dict(&[
            ("PlaybackStatus", string("Stopped")),
            ("Metadata", dict(&[])),
        ]);
    });
    assert_eq!(h.reading(SourceFilter::Any).title, "Clip");
    h.edit(":1.12", |p| {
        p.properties = dict(&[("PlaybackStatus", string("Stopped"))]);
    });
    assert_eq!(h.poll(SourceFilter::Any), Poll::NoPlayer);
}

#[test]
fn one_player_under_two_names_counts_once() {
    let mut twin = player("video.instance77", ":1.30", "Playing", "Clip");
    twin.properties = properties("Playing", "Clip", None);
    let mut h = harness(vec![player("video", ":1.30", "Playing", "Clip"), twin]);
    let reading = h.reading(SourceFilter::Any);
    assert_eq!(reading.source_app, "org.mpris.MediaPlayer2.video");
    let get_alls = h
        .take_calls()
        .into_iter()
        .filter(|call| call.ends_with("GetAll"))
        .count();
    assert_eq!(get_alls, 1, "read once");
}

#[test]
fn commands_go_to_the_followed_player_and_the_volume_is_read_back() {
    let mut h = harness(vec![player("spotify", ":1.10", "Playing", "Song")]);
    h.reading(SourceFilter::Spotify);
    h.take_calls();
    assert!(h.backend.command(MediaCommand::PlayPause));
    assert!(h.backend.command(MediaCommand::Next));
    assert!(h.backend.command(MediaCommand::Previous));
    assert!(h.backend.command(MediaCommand::SetVolume(0.333)));
    assert_eq!(
        h.take_calls(),
        [
            ":1.10 PlayPause",
            ":1.10 Next",
            ":1.10 Previous",
            ":1.10 Set Some(0.3330000042915344)",
            ":1.10 Get",
        ]
    );
    assert_eq!(h.backend.volume(), Some(0.33), "what the player kept");

    // Paused, and it can only play: `Play`.
    h.set(":1.10", "PlaybackStatus", string("Paused"));
    h.set(":1.10", "CanPause", Value::Bool(false));
    h.reading(SourceFilter::Spotify);
    h.take_calls();
    assert!(h.backend.command(MediaCommand::PlayPause));
    assert_eq!(h.take_calls(), [":1.10 Play"]);

    // A player that does not answer: the command fails after the timeout.
    h.edit(":1.10", |p| p.hung = true);
    let started = Instant::now();
    assert!(!h.backend.command(MediaCommand::Next));
    assert!(started.elapsed() >= Duration::from_millis(300));
}

#[test]
fn without_a_player_commands_do_nothing() {
    let mut h = harness(Vec::new());
    assert_eq!(h.poll(SourceFilter::Spotify), Poll::NoPlayer);
    assert!(!h.backend.command(MediaCommand::Next));
    assert_eq!(h.backend.volume(), None);
    assert_eq!(h.backend.cover(), None);
    assert!(h.take_calls().is_empty());
}

#[test]
fn metadata_announcements_from_the_followed_player_mark_the_media_changed() {
    let mut h = harness(vec![
        player("spotify", ":1.10", "Playing", "Song"),
        player("video", ":1.12", "Paused", "Clip"),
    ]);
    h.reading(SourceFilter::Spotify);
    assert!(!h.reading(SourceFilter::Spotify).media_changed);
    h.signal(properties_changed(
        ":1.10",
        dict(&[("Metadata", dict(&[]))]),
    ));
    assert!(h.reading(SourceFilter::Spotify).media_changed);
    assert!(!h.reading(SourceFilter::Spotify).media_changed);
    // Another player's announcement is not this one's.
    h.signal(properties_changed(
        ":1.12",
        dict(&[("Metadata", dict(&[]))]),
    ));
    assert!(!h.reading(SourceFilter::Spotify).media_changed);
    // A new cover address without any signal is a change too.
    h.edit(":1.10", |p| {
        p.properties = properties("Playing", "Song", Some("file:///tmp/other.png"));
    });
    assert!(h.reading(SourceFilter::Spotify).media_changed);
    // A seek wakes the worker (the position does not come with PropertiesChanged).
    let mut seeked = Message::signal(PATH, PLAYER, "Seeked", vec![Value::I64(90_000_000)]);
    seeked.sender = Some(":1.10".to_owned());
    h.signal(seeked);
}

#[test]
fn a_hung_player_fails_the_poll_and_is_then_left_out() {
    let mut h = harness(vec![player("spotify", ":1.10", "Playing", "Song")]);
    h.reading(SourceFilter::Spotify);
    h.edit(":1.10", |p| p.hung = true);
    let started = Instant::now();
    assert_eq!(h.poll(SourceFilter::Spotify), Poll::Failed);
    assert!(started.elapsed() < Duration::from_secs(5));
    // Chosen afresh: it still does not answer, so there is no player.
    assert_eq!(h.poll(SourceFilter::Spotify), Poll::NoPlayer);
    // It answers again.
    h.edit(":1.10", |p| p.hung = false);
    assert_eq!(h.reading(SourceFilter::Spotify).title, "Song");
}

#[test]
fn a_bus_that_closes_is_reconnected_and_a_missing_bus_is_retried_later() {
    let mut h = harness(vec![player("spotify", ":1.10", "Playing", "Song")]);
    h.reading(SourceFilter::Spotify);
    while h.wakes.try_recv().is_ok() {}
    h.waker.rearm();
    h.buses.lock().unwrap().last().unwrap().close();
    assert!(
        h.wakes.recv_timeout(Duration::from_secs(10)).is_ok(),
        "the closed connection woke the worker"
    );
    // The next poll connects again at once and finds the player.
    assert_eq!(h.reading(SourceFilter::Spotify).title, "Song");
    assert_eq!(h.connects.load(Ordering::SeqCst), 2);

    let mut h = harness(Vec::new());
    h.unavailable.store(true, Ordering::SeqCst);
    assert_eq!(h.poll(SourceFilter::Spotify), Poll::NoPlayer);
    h.unavailable.store(false, Ordering::SeqCst);
    assert_eq!(h.poll(SourceFilter::Spotify), Poll::NoPlayer);
    assert_eq!(
        h.connects.load(Ordering::SeqCst),
        1,
        "not tried again before the retry delay"
    );
}

#[test]
fn a_bus_without_arg0namespace_gets_the_broad_name_rule() {
    let mut h = harness(Vec::new());
    h.world.lock().unwrap().refuse_namespace_rules = true;
    assert_eq!(h.poll(SourceFilter::Any), Poll::NoPlayer);
    let rules = h.world.lock().unwrap().rules.clone();
    assert_eq!(rules.len(), 3, "{rules:?}");
    assert!(rules
        .iter()
        .any(|rule| rule.contains("NameOwnerChanged") && !rule.contains("arg0namespace")));
}

fn png_bytes(side: u32, shade: u8) -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(side, side, image::Rgba([shade, 0, 0, 255]));
    let mut bytes = Vec::new();
    image
        .write_to(&mut io::Cursor::new(&mut bytes), image::ImageFormat::Png)
        .expect("encode a PNG");
    bytes
}

/// A `file://` URL for `path`, with its spaces escaped as players write them.
fn file_url(path: &std::path::Path) -> String {
    format!("file://{}", path.display().to_string().replace(' ', "%20"))
}

#[test]
fn covers_come_from_local_regular_files_only() {
    let dir = tempfile::tempdir().expect("temp dir");
    let cover = dir.path().join("cover art.png");
    let bytes = png_bytes(300, 200);
    std::fs::write(&cover, &bytes).unwrap();

    let mut h = harness(vec![player("spotify", ":1.10", "Playing", "Song")]);
    h.edit(":1.10", |p| {
        p.properties = properties("Playing", "Song", Some(&file_url(&cover)));
    });
    h.reading(SourceFilter::Spotify);
    assert_eq!(h.backend.cover(), Some(bytes));

    // Without web covers, a web address gives no cover.
    h.edit(":1.10", |p| {
        p.properties = properties("Playing", "Song", Some("https://i.scdn.co/image/ab67"));
    });
    h.reading(SourceFilter::Spotify);
    assert_eq!(h.backend.cover(), None);

    // Not regular files, or too large: no cover, and no wait.
    let fifo = dir.path().join("pipe");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status();
    if made.is_ok_and(|status| status.success()) {
        let started = Instant::now();
        assert_eq!(read_cover_file(fifo.as_os_str().as_encoded_bytes()), None);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a pipe never blocks"
        );
    } else {
        eprintln!("skip: no mkfifo here");
    }
    assert_eq!(
        read_cover_file(dir.path().as_os_str().as_encoded_bytes()),
        None,
        "a folder"
    );
    let empty = dir.path().join("empty.png");
    std::fs::write(&empty, b"").unwrap();
    assert_eq!(read_cover_file(empty.as_os_str().as_encoded_bytes()), None);
    let huge = dir.path().join("huge.png");
    let file = std::fs::File::create(&huge).unwrap();
    file.set_len(crate::art::MAX_ENCODED_BYTES as u64 + 1)
        .unwrap();
    assert_eq!(read_cover_file(huge.as_os_str().as_encoded_bytes()), None);
    assert_eq!(read_cover_file(b"/nonexistent/mc-media/cover.png"), None);
}

/// A fetch that records the addresses asked for and answers each with `bytes`.
fn fetch_answering(bytes: Vec<u8>) -> (MakeFetch, Arc<Mutex<Vec<String>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&asked);
    let make: MakeFetch = Box::new(move || {
        Box::new(move |url: &str| {
            log.lock().unwrap().push(url.to_owned());
            Ok(bytes.clone())
        })
    });
    (make, asked)
}

#[test]
fn a_web_cover_is_downloaded_and_the_finished_download_reads_as_a_change() {
    let url = "https://covers.example.com/image/1";
    let mut music = player("music", ":1.10", "Playing", "Song");
    music.properties = properties("Playing", "Song", Some(url));
    let bytes = png_bytes(64, 40);
    let (make, asked) = fetch_answering(bytes.clone());
    let enabled = Arc::new(AtomicBool::new(true));
    let switch = Arc::clone(&enabled);
    let mut h = harness_with(vec![music], move |waker| {
        Some(WebCovers::new(switch, waker, make))
    });
    assert!(h.reading(SourceFilter::Any).media_changed, "a new player");
    while h.wakes.try_recv().is_ok() {}
    h.waker.rearm();
    assert_eq!(h.backend.cover(), None, "the download only starts");
    assert_eq!(
        h.wakes.recv_timeout(Duration::from_secs(10)),
        Ok(Msg::Wake),
        "the finished download woke the worker"
    );
    let reading = h.reading(SourceFilter::Any);
    assert!(reading.media_changed, "so the worker reads the cover again");
    assert_eq!(h.backend.cover(), Some(bytes.clone()));
    assert!(!h.reading(SourceFilter::Any).media_changed);
    assert_eq!(h.backend.cover(), Some(bytes), "from memory");
    assert_eq!(*asked.lock().unwrap(), [url], "downloaded once");

    // Switched off: the cover reads anew, and is gone.
    enabled.store(false, Ordering::Release);
    assert!(h.reading(SourceFilter::Any).media_changed);
    assert_eq!(h.backend.cover(), None);

    // A plain-HTTP address is never downloaded.
    enabled.store(true, Ordering::Release);
    h.edit(":1.10", |p| {
        p.properties = properties("Playing", "Song", Some("http://covers.example.com/image/2"));
    });
    assert!(h.reading(SourceFilter::Any).media_changed);
    assert_eq!(h.backend.cover(), None);
    assert_eq!(asked.lock().unwrap().len(), 1);
}

/// The hub's own worker over the backend over the fake bus: what the widget reads.
#[test]
fn the_hub_shows_an_mpris_player_with_its_local_cover_and_sends_commands() {
    let dir = tempfile::tempdir().expect("temp dir");
    let cover = dir.path().join("cover.png");
    std::fs::write(&cover, png_bytes(300, 90)).unwrap();
    let mut spotify = player("spotify", ":1.10", "Playing", "Song");
    spotify.properties = properties("Playing", "Song", Some(&file_url(&cover)));
    let world = Arc::new(Mutex::new(World {
        players: vec![spotify],
        ..World::default()
    }));
    let buses: Arc<Mutex<Vec<TestBus>>> = Arc::default();
    let connect = connector(&world, &buses, &Arc::default(), &Arc::default());
    let hub = MediaHub::with_backend(SourceFilter::Spotify, move |waker| {
        Some(MprisBackend::with_connector(
            waker,
            connect,
            Duration::from_millis(500),
        ))
    });
    assert!(eventually(|| hub
        .state()
        .now_playing
        .is_some_and(|now| now.art.is_some())));
    let now = hub.state().now_playing.unwrap();
    assert_eq!(now.title, "Song");
    assert_eq!(now.artist, "Artist A, Artist B");
    assert!(now.playing);
    assert_eq!(now.duration_ms, Some(200_000));
    assert_eq!(now.volume, Some(0.6));
    let art = now.art.as_ref().unwrap();
    assert_eq!((art.width, art.height), (128, 128), "shrunk from 300x300");
    assert_eq!(&art.rgba[..4], &[90, 0, 0, 255]);

    // A track change, announced: the hub follows it.
    {
        let mut world = world.lock().unwrap();
        world.players[0].properties = properties("Paused", "Next song", None);
    }
    buses
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .emit(properties_changed(
            ":1.10",
            dict(&[("Metadata", dict(&[]))]),
        ));
    assert!(eventually(|| hub.state().now_playing.is_some_and(
        |now| now.title == "Next song" && !now.playing && now.art.is_none()
    )));

    hub.send(MediaCommand::Next);
    assert!(eventually(|| world
        .lock()
        .unwrap()
        .calls
        .iter()
        .any(|call| call == ":1.10 Next")));

    // The player quits: the widget empties.
    world.lock().unwrap().players.clear();
    buses
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .emit(name_owner_changed(
            "org.mpris.MediaPlayer2.spotify",
            ":1.10",
            "",
        ));
    assert!(eventually(|| hub.state().now_playing.is_none()));
}

/// The whole hub with a player whose cover is a web address: the widget gets the picture.
#[test]
fn the_hub_shows_a_web_cover_once_downloaded() {
    let mut music = player("music", ":1.10", "Playing", "Song");
    music.properties = properties("Playing", "Song", Some("https://covers.example.com/a"));
    let world = Arc::new(Mutex::new(World {
        players: vec![music],
        ..World::default()
    }));
    let buses: Arc<Mutex<Vec<TestBus>>> = Arc::default();
    let connect = connector(&world, &buses, &Arc::default(), &Arc::default());
    let (make, asked) = fetch_answering(png_bytes(200, 70));
    let hub = MediaHub::with_backend(SourceFilter::Any, move |waker| {
        let covers = WebCovers::new(Arc::new(AtomicBool::new(true)), waker.clone(), make);
        Some(
            MprisBackend::with_connector(waker, connect, Duration::from_millis(500))
                .with_web_covers(covers),
        )
    });
    assert!(eventually(|| hub
        .state()
        .now_playing
        .is_some_and(|now| now.art.is_some())));
    let now = hub.state().now_playing.unwrap();
    let art = now.art.as_ref().unwrap();
    assert_eq!((art.width, art.height), (128, 128));
    assert_eq!(&art.rgba[..4], &[70, 0, 0, 255]);
    assert_eq!(asked.lock().unwrap().len(), 1);
}

// ---- live: this session's bus, run by hand ------------------------------------------------------

/// The first two tracks of the fake player (`tools/fake_mpris_player.py`).
const FAKE_FIRST: &str = "Fake Song One";
const FAKE_SECOND: &str = "Fake Song Two";

/// The bus name of the fake player the live tests may command (`MC_MPRIS_FAKE_PLAYER`).
fn fake_player() -> Option<String> {
    let name = std::env::var("MC_MPRIS_FAKE_PLAYER").ok()?;
    name.starts_with(PREFIX).then_some(name)
}

fn live_poll(backend: &mut MprisBackend, filter: SourceFilter) -> Reading {
    match backend.poll(filter) {
        Poll::Player(reading) => reading,
        other => panic!("expected the fake player, got {other:?}"),
    }
}

/// **Read-only**, against this session's bus (`DBUS_SESSION_BUS_ADDRESS`): polls with both
/// filters and prints what it finds, with timings. It never sends a command. Run with
/// `cargo test -p mc-media --lib live_read_only -- --ignored --nocapture`.
#[test]
#[ignore = "reads this session's real D-Bus (read-only)"]
fn live_read_only() {
    let (waker, _wakes) = Waker::detached();
    let mut backend = MprisBackend::new(waker, Arc::default()).expect("backend");
    for filter in [SourceFilter::Spotify, SourceFilter::Any] {
        let started = Instant::now();
        let poll = backend.poll(filter);
        println!("{filter:?}: first poll {:?}", started.elapsed());
        println!("{poll:#?}");
        let Poll::Player(_) = poll else {
            continue;
        };
        let started = Instant::now();
        let cover = backend.cover();
        println!(
            "cover read: {:?}, {:?} bytes",
            started.elapsed(),
            cover.as_ref().map(Vec::len)
        );
        if let Some(bytes) = &cover {
            let started = Instant::now();
            let art = crate::art::decode_cover(bytes);
            println!(
                "decode + shrink: {:?} -> {:?}",
                started.elapsed(),
                art.map(|art| (art.width, art.height))
            );
        }
        println!("volume: {:?}", backend.volume());
        let rounds = 20;
        let started = Instant::now();
        for _ in 0..rounds {
            let _ = backend.poll(filter);
        }
        println!(
            "steady poll, mean of {rounds}: {:?}",
            started.elapsed() / rounds
        );
    }
}

/// **The fake player only:** the backend against `tools/fake_mpris_player.py` on a private bus,
/// commands included. It skips unless `MC_MPRIS_FAKE_PLAYER` names the fake player, and it sends
/// commands only after checking that the player it follows is that one.
#[test]
#[ignore = "drives the fake MPRIS player on a private bus"]
fn live_fake_player_end_to_end() {
    let Some(fake) = fake_player() else {
        eprintln!("SKIP: set MC_MPRIS_FAKE_PLAYER to the fake player's bus name");
        return;
    };
    let (waker, _wakes) = Waker::detached();
    let mut backend = MprisBackend::new(waker, Arc::default()).expect("backend");
    let reading = live_poll(&mut backend, SourceFilter::Spotify);
    assert_eq!(
        reading.source_app, fake,
        "only the fake player is commanded"
    );
    assert_eq!(reading.title, FAKE_FIRST);
    assert_eq!(reading.artist, "Test Artist, Guest");
    assert_eq!(reading.album, "Fake Album");
    assert_eq!(reading.duration_ms, Some(183_000));
    assert!(reading
        .position_ms
        .is_some_and(|position| position >= 42_000));
    assert!(reading.media_changed);
    let cover = backend.cover().expect("the local cover file");
    let art = crate::art::decode_cover(&cover).expect("a PNG");
    assert_eq!((art.width, art.height), (128, 128));
    assert_eq!(&art.rgba[..4], &[0x1E, 0x90, 0xFF, 0xFF]);
    assert_eq!(backend.volume(), Some(0.5));

    if reading.playing != Some(true) {
        assert!(backend.command(MediaCommand::PlayPause));
    }
    assert!(backend.command(MediaCommand::Next));
    let reading = live_poll(&mut backend, SourceFilter::Spotify);
    assert_eq!(reading.title, FAKE_SECOND);
    assert_eq!(reading.playing, Some(true));
    assert!(reading.media_changed, "a new track");
    assert_eq!(backend.cover(), None, "a web address is not fetched");
    assert!(backend.command(MediaCommand::PlayPause));
    assert_eq!(
        live_poll(&mut backend, SourceFilter::Spotify).playing,
        Some(false)
    );
    assert!(backend.command(MediaCommand::SetVolume(0.25)));
    assert_eq!(backend.volume(), Some(0.25));
    assert!(backend.command(MediaCommand::Previous));
    let reading = live_poll(&mut backend, SourceFilter::Spotify);
    assert_eq!(reading.title, FAKE_FIRST);
    assert_eq!(reading.position_ms, Some(0), "paused at the start");
    assert!(backend.command(MediaCommand::PlayPause));
    assert_eq!(
        live_poll(&mut backend, SourceFilter::Spotify).playing,
        Some(true)
    );
    assert!(backend.command(MediaCommand::SetVolume(0.5)));
}

/// **The fake player only:** the hub's own worker while another program (`dbus-send`, as a
/// desktop's media keys would) changes the track. The change comes with `PropertiesChanged`,
/// which wakes the worker: the widget's data follows within the 50 ms settle, where the 1 s poll
/// alone would take about 800 ms here (each change is sent 200 ms after the last refresh).
#[test]
#[ignore = "drives the fake MPRIS player on a private bus"]
fn live_hub_follows_changes_made_elsewhere() {
    let Some(fake) = fake_player() else {
        eprintln!("SKIP: set MC_MPRIS_FAKE_PLAYER to the fake player's bus name");
        return;
    };
    let hub = MediaHub::start(SourceFilter::Spotify);
    assert!(
        eventually(|| hub.state().now_playing.is_some()),
        "the hub found the fake player"
    );
    assert_eq!(hub.state().now_playing.unwrap().source_app, fake);
    let mut delays = Vec::new();
    for _ in 0..8 {
        let before = hub
            .state()
            .now_playing
            .map(|now| now.title.clone())
            .unwrap_or_default();
        std::thread::sleep(Duration::from_millis(200));
        let started = Instant::now();
        let sent = std::process::Command::new("dbus-send")
            .args([
                "--session",
                "--type=method_call",
                &format!("--dest={fake}"),
                PATH,
                "org.mpris.MediaPlayer2.Player.Next",
            ])
            .status()
            .expect("dbus-send runs");
        assert!(sent.success());
        assert!(eventually(|| hub
            .state()
            .now_playing
            .is_some_and(|now| now.title != before)));
        delays.push(started.elapsed());
    }
    println!("track change to the widget's data: {delays:?}");
    let prompt = delays
        .iter()
        .filter(|delay| **delay < Duration::from_millis(500))
        .count();
    assert!(prompt >= 7, "the signal, not the poll: {delays:?}");
}
