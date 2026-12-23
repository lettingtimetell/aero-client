//! The game's side of the memory limit: orders as the watch gives them, on a client that is in a
//! world.

use mc_render::memory_limit::{MemoryLimit, GIB, MIB};
use mc_ui::screens::pause::PauseScreen;
use mc_ui::screens::Action;
use mc_version::GameVersion;

use super::*;
use crate::app::config::{ClientConfig, LoginMode};
use crate::app::state::Transition;
use crate::net::{NetHandle, ToGame, ToNet};
use crate::session::{JoinSettings, Session};

/// A client on the real assets with a watch that has no thread. `None`: no vanilla jar here.
fn client() -> Option<(Client, tempfile::TempDir)> {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = ClientConfig {
        game_dir: dir.path().to_path_buf(),
        login: LoginMode::Offline("Dev".to_owned()),
        ..ClientConfig::default()
    }
    .with_discovered_assets();
    if !config.version_jar.as_ref().is_some_and(|jar| jar.is_file()) {
        eprintln!("SKIP: no vanilla jar in this checkout");
        return None;
    }
    let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
    client.memory_limit.watch = Some(Watch::idle(0));
    Some((client, dir))
}

/// The two ends the test holds of a session that is playing.
struct Server {
    _to_game: tokio::sync::mpsc::Sender<ToGame>,
    to_net: tokio::sync::mpsc::UnboundedReceiver<ToNet>,
}

impl Server {
    /// What the client has sent, in order.
    fn heard(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.to_net.try_recv().ok())
            .map(|message| format!("{message:?}"))
            .collect()
    }
}

/// Put `client` into a world of `version`.
fn join(client: &mut Client, version: GameVersion) -> Server {
    let (handle, to_game, to_net) = NetHandle::new_pair();
    client.session = Some(Session::with_version(
        handle,
        JoinSettings::default(),
        version,
    ));
    let connect = Transition::Connect {
        host: "localhost".to_owned(),
        port: 25_565,
    };
    client.machine.apply(connect).expect("menu -> connecting");
    client
        .machine
        .apply(Transition::Joined)
        .expect("connecting -> playing");
    client.ui = Ui::InGame;
    let mut server = Server {
        _to_game: to_game,
        to_net,
    };
    server.heard();
    server
}

fn order(act: Act) -> Order {
    Order {
        act,
        used: 12 * GIB + 100 * MIB,
        limit: 12 * GIB,
        graphics: (GIB, 7 * GIB),
    }
}

/// The watch wants `act`, and a frame begins.
fn frame_with(client: &mut Client, act: Act) {
    let watch = client.memory_limit.watch.as_ref().expect("a watch");
    watch.give(order(act));
    client.memory_limit_frame();
}

fn message(client: &Client) -> String {
    let Ui::Disconnected(screen) = &client.ui else {
        panic!("the disconnect screen must be up, not {}", client.ui.name());
    };
    screen.message.unformatted_text(&client.assets.language)
}

/// Nothing is limited in a client that is not the game itself, and the option is not there.
#[test]
fn only_the_game_itself_is_watched() {
    let Some((mut client, dir)) = client() else {
        return;
    };
    *client.memory_limit = MemoryLimitState::default();
    client.memory_limit_frame();
    assert!(client.memory_limit_status().is_none());
    assert!(!client.memory_limit.armed);
    client.memory_limit_before_start();
    assert!(client.memory_limit.armed);
    assert!(!dir.path().join(note::FILE).exists());
}

/// What the limit adds to a frame in a world:
/// `cargo test -p mc-client --lib what_a_frame_pays -- --ignored --nocapture`.
#[test]
#[ignore = "prints figures"]
fn what_a_frame_pays() {
    const FRAMES: u32 = 500;
    let Some((mut client, _dir)) = client() else {
        return;
    };
    let _server = join(&mut client, GameVersion::V1_8_9);
    // The best of many short rounds: other programs only ever make one slower.
    let best = (0..2000)
        .map(|_| {
            let start = Instant::now();
            for _ in 0..FRAMES {
                client.memory_limit_frame();
            }
            start.elapsed() / FRAMES
        })
        .min();
    println!("a frame pays {best:?} at best");
}

/// A server hears exactly what it hears when the player disconnects from the pause menu, in both
/// versions, and the world is gone the same way.
#[test]
fn a_leave_sends_what_the_pause_menus_disconnect_sends() {
    for version in [GameVersion::V1_8_9, GameVersion::V1_7_10] {
        let Some((mut by_hand, _first)) = client() else {
            return;
        };
        let mut server = join(&mut by_hand, version);
        by_hand.ui = Ui::Pause(Box::new(PauseScreen::new()));
        by_hand.handle_action(Action::Disconnect);
        let expected = server.heard();
        assert!(!expected.is_empty(), "{version:?}: a disconnect says so");

        let (mut client, _dir) = client().expect("the assets are there");
        let mut server = join(&mut client, version);
        frame_with(&mut client, Act::Leave(Reason::Limit));
        assert_eq!(server.heard(), expected, "{version:?}");
        assert!(client.session.is_none());
        assert_eq!(client.machine.state(), by_hand.machine.state());
        assert!(client.running(), "the game goes on");

        // Its button leads where the pause menu's Disconnect leads.
        client.handle_action(Action::Back);
        assert_eq!(client.ui.name(), by_hand.ui.name());
        assert_eq!(server.heard(), Vec::<String>::new());
    }
}

/// The screen says why at once, and some seconds later whether it helped.
#[test]
fn the_disconnect_screen_says_why_and_what_it_freed() {
    let Some((mut client, _dir)) = client() else {
        return;
    };
    let _server = join(&mut client, GameVersion::V1_8_9);
    frame_with(&mut client, Act::Leave(Reason::Limit));
    let first = message(&client);
    assert!(
        first.starts_with("Aero was using 12.1 GB of memory and the limit is 12 GB."),
        "{first}"
    );
    assert!(first.contains("Freeing the memory..."), "{first}");
    // What is freed now goes back to the system, not only what was freed by the leave.
    assert_eq!(client.memory_limit.collect_at, None);
    client.memory_limit_frame();
    assert!(client.memory_limit.collect_at.is_some());
    frame_with(&mut client, Act::Settled { helped: true });
    let settled = message(&client);
    assert!(
        settled.contains("The memory is free again, so you can keep playing."),
        "{settled}"
    );
    assert!(settled.contains("Video Settings"), "{settled}");

    // A leak that is not the world's.
    client.handle_action(Action::Back);
    let _server = join(&mut client, GameVersion::V1_8_9);
    frame_with(&mut client, Act::Leave(Reason::PcFull));
    frame_with(&mut client, Act::Settled { helped: false });
    let settled = message(&client);
    assert!(settled.contains("Please restart the game."), "{settled}");
    assert!(!settled.contains("Video Settings"), "{settled}");
}

/// A player who has gone on by the time it is clear what the leave freed: another screen's message
/// stays, and only bad news interrupts.
#[test]
fn a_player_who_went_on_hears_only_bad_news() {
    let Some((mut client, _dir)) = client() else {
        return;
    };
    for helped in [true, false] {
        let _server = join(&mut client, GameVersion::V1_8_9);
        frame_with(&mut client, Act::Leave(Reason::Limit));
        client.handle_action(Action::Back);
        let _server = join(&mut client, GameVersion::V1_8_9);
        client.achievement_toast.clear();
        frame_with(&mut client, Act::Settled { helped });
        assert!(matches!(client.ui, Ui::InGame));
        assert_eq!(client.achievement_toast.is_active(), !helped);
        client.disconnect_to_server_list();
    }
    // The player left a moment before the order came: nothing to leave, nothing to say.
    client.show_main_menu();
    frame_with(&mut client, Act::Leave(Reason::Limit));
    frame_with(&mut client, Act::Settled { helped: true });
    assert!(matches!(client.ui, Ui::MainMenu(_)));
}

/// Step 1 is a notice and nothing else: the world stays, and no packet is sent.
#[test]
fn a_warning_only_shows_a_notice() {
    let Some((mut client, _dir)) = client() else {
        return;
    };
    let mut server = join(&mut client, GameVersion::V1_8_9);
    for warning in [
        Warning::High,
        Warning::Growing,
        Warning::PcShort,
        Warning::Graphics,
    ] {
        client.achievement_toast.clear();
        frame_with(&mut client, Act::Warn(warning));
        assert!(client.achievement_toast.is_active(), "{warning:?}");
    }
    assert!(client.session.is_some() && matches!(client.ui, Ui::InGame));
    assert_eq!(server.heard(), Vec::<String>::new());
}

/// Every notice fits the panel: 160 pixels, the text from the thirtieth on.
#[test]
fn the_notices_fit_their_panel() {
    let Some((client, _dir)) = client() else {
        return;
    };
    let large = Order {
        used: 28 * GIB + 900 * MIB,
        limit: 128 * GIB,
        ..order(Act::Raise(
            rules::Cap {
                commit: 0,
                reserve: 0,
            },
            Reason::Limit,
        ))
    };
    let mut lines = vec![
        "Memory is still full".to_owned(),
        "Restart the game soon".to_owned(),
    ];
    for warning in [
        Warning::High,
        Warning::Growing,
        Warning::PcShort,
        Warning::Graphics,
    ] {
        for shaders in [false, true] {
            let (title, detail) = notice(warning, &large, shaders);
            lines.extend([title.to_owned(), detail]);
        }
    }
    for line in lines {
        let width = client.font.string_width(&line);
        assert!(width <= 126, "{line:?} is {width} pixels wide");
    }
}

/// Closing leaves the world like a disconnect, ends the game loop and has words for the player:
/// in a message now, or, when nobody has read one, on the next start's title screen.
#[test]
fn closing_ends_the_game_in_good_order_and_says_why() {
    for (shows_messages, read) in [(true, true), (true, false), (false, false)] {
        let Some((mut client, dir)) = client() else {
            return;
        };
        let (kept, _) = Note::open(dir.path());
        client.memory_limit.note = Arc::new(kept);
        let mut server = join(&mut client, GameVersion::V1_8_9);
        let closing = Entry {
            closed: true,
            reason: Reason::Limit,
            used: 15 * GIB,
            limit: 12 * GIB,
        };
        client.memory_limit.note.write(closing);
        frame_with(&mut client, Act::Close(Reason::Limit));
        assert!(!client.running());
        assert!(client.session.is_none());
        assert!(!server.heard().is_empty());

        let words = client.memory_limit_ended(shows_messages);
        assert_eq!(words.is_some(), shows_messages);
        assert!(words.is_none_or(|words| words.contains("closed itself")));
        assert!(dir.path().join(note::FILE).exists());
        if read {
            Client::memory_limit_told(dir.path());
            assert!(!dir.path().join(note::FILE).exists());
        }
        client.memory_limit_before_start();
        assert_eq!(client.memory_limit.card().is_some(), !read);
        client.memory_limit.dismiss_card();
        assert!(client.memory_limit.card().is_none());
    }
}

/// A game that ends in any other way leaves nothing for the next start.
#[test]
fn a_normal_end_takes_the_note_away() {
    let Some((mut client, dir)) = client() else {
        return;
    };
    let (kept, _) = Note::open(dir.path());
    client.memory_limit.note = Arc::new(kept);
    client.memory_limit.note.write(Entry {
        closed: false,
        reason: Reason::Limit,
        used: 3,
        limit: 2,
    });
    assert_eq!(client.memory_limit_ended(true), None);
    assert!(!dir.path().join(note::FILE).exists());
}

/// The watch hears about the option, the world, the focus and a load at the next frame.
#[test]
fn the_watch_hears_what_the_game_is_doing() {
    let Some((mut client, _dir)) = client() else {
        return;
    };
    let state = |client: &Client| client.memory_limit.watch.as_ref().expect("a watch").state();
    let game = |in_world, loading, focused| Game {
        in_world,
        loading,
        focused,
    };
    client.memory_limit_frame();
    assert_eq!(
        state(&client),
        watch::pack(MemoryLimit::Auto, game(false, false, true))
    );
    client.settings.memory_limit = MemoryLimit::Gigabytes(6);
    client.memory_limit_focus_changed(false);
    let _server = join(&mut client, GameVersion::V1_7_10);
    client.memory_limit_frame();
    assert_eq!(
        state(&client),
        watch::pack(MemoryLimit::Gigabytes(6), game(true, false, false))
    );
    client.memory_limit_reloading(true);
    assert_eq!(
        state(&client),
        watch::pack(MemoryLimit::Gigabytes(6), game(true, true, false))
    );
    client.memory_limit_reloading(false);
    assert_eq!(
        state(&client),
        watch::pack(MemoryLimit::Gigabytes(6), game(true, false, false))
    );
}

/// A frame in a world in which the memory limit has nothing to do.
#[test]
#[ignore = "microbenchmark: run with --include-ignored --nocapture"]
fn what_a_frame_costs() {
    const FRAMES: u32 = 1_000_000;
    let Some((mut client, _dir)) = client() else {
        return;
    };
    let _server = join(&mut client, GameVersion::V1_8_9);
    let start = Instant::now();
    for _ in 0..FRAMES {
        std::hint::black_box(&mut client).memory_limit_frame();
    }
    let took = start.elapsed();
    println!("{} ns a frame", took.as_nanos() / u128::from(FRAMES));
}
