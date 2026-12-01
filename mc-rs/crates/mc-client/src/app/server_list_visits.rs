//! The ways into the server list, and which of them ping its rows again (test only).
//!
//! Vanilla builds a multiplayer screen's server list once per screen: `GuiMultiplayer.initGui`
//! loads `servers.dat` into a new `ServerList` only the first time that screen is shown (its
//! `initialized` flag), and each row is pinged once, when it is first drawn
//! (`ServerListEntryNormal.drawEntry` marks the row's `ServerData` as pinged). So a new screen
//! pings every row again, while a screen shown again keeps what its rows learned. java17 and
//! java18 agree on all of this, except where the pause menu's Disconnect leads (below).
//!
//! - A new screen: the title screen's Multiplayer button (java18 `GuiMainMenu.actionPerformed`),
//!   the pause menu's Disconnect (`GuiIngameMenu.actionPerformed`; java17's goes to the title
//!   screen instead, and its Multiplayer button then makes the new list) and the list's own
//!   Refresh (`GuiMultiplayer.refreshServerList`). This client's pause menu also has a
//!   Multiplayer button, which opens a new list as well.
//! - The same screen again: Add, Edit, Delete and Direct Connect returning to it
//!   (`GuiMultiplayer.confirmClicked` shows `this`), and a join that was cancelled, failed or
//!   ended in play: `GuiConnecting` keeps the list as its parent and hands it on to
//!   `GuiDisconnected` (`NetHandlerPlayClient.onDisconnect` for a play connection).
//!
//! A child of `driver`, like the oracles, for `Client`'s private seams. No test opens a socket:
//! each frame's ping requests are taken from the list the way `drive_pings` takes them, and
//! answered here.

use mc_ui::screen_stack::ScreenCtx;
use mc_ui::screens::multiplayer::server_data::PingState;
use mc_ui::screens::multiplayer::{MultiplayerScreen, ServerEntry, ServerList, StatusResponse};
use mc_ui::screens::Action;
use mc_version::GameVersion;

use super::{Client, Ui};
use crate::app::config::{ClientConfig, LoginMode};
use crate::app::state::Transition;
use crate::net::{ToGame, ToNet};
use crate::sync::ClientEvent;
use crate::DisconnectReason;

/// The window size every test lays the list out at.
const SIZE: (u32, u32) = (854, 480);

/// What the two rows of [`two_servers`] know once [`answer_both`] ran.
const ANSWERED: [PingState; 2] = [PingState::Ok, PingState::Failed];

/// A real offline client over a temporary game folder, playing `version` when one is given
/// (skips without the vanilla jar).
fn offline_client(version: Option<GameVersion>) -> Option<(Client, tempfile::TempDir)> {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = ClientConfig {
        game_dir: dir.path().to_path_buf(),
        login: LoginMode::Offline("Dev".to_owned()),
        game_version: version,
        ..ClientConfig::default()
    }
    .with_discovered_assets();
    if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
        eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
        return None;
    }
    let client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
    Some((client, dir))
}

/// Two saved servers on local ports nothing listens on, in `servers.dat` as well.
fn two_servers(client: &mut Client) {
    client.servers.add(ServerEntry::new("First", "127.0.0.1:1"));
    client
        .servers
        .add(ServerEntry::new("Second", "127.0.0.1:2"));
    client
        .write_server_list(&client.servers)
        .expect("servers.dat in the temporary folder");
}

/// Put `client` in a world over a socketless session, as the pause menu needs.
fn join_fake_world(
    client: &mut Client,
) -> (
    tokio::sync::mpsc::Sender<ToGame>,
    tokio::sync::mpsc::UnboundedReceiver<ToNet>,
) {
    let (handle, to_game, to_net) = crate::net::channel::NetHandle::new_pair();
    client
        .machine
        .apply(Transition::Connect {
            host: "127.0.0.1".to_owned(),
            port: 25_565,
        })
        .expect("menu -> connecting");
    client
        .machine
        .apply(Transition::Joined)
        .expect("connecting -> in world");
    client.session = Some(crate::Session::new(
        handle,
        crate::session::JoinSettings::default(),
    ));
    client.ui = Ui::InGame;
    (to_game, to_net)
}

/// The open server list.
fn list(client: &mut Client) -> &mut MultiplayerScreen {
    match &mut client.ui {
        Ui::Multiplayer(screen) => screen,
        other => panic!("the server list is not up: {}", other.name()),
    }
}

/// Each row's ping state, in list order.
fn states(client: &mut Client) -> Vec<PingState> {
    list(client)
        .servers
        .entries()
        .iter()
        .map(|entry| entry.state)
        .collect()
}

/// The rows the list's next frame pings: the frame lays the list out, which queues the rows it
/// can draw, and `drive_pings` takes the queue.
fn next_pings(client: &mut Client) -> Vec<usize> {
    let ctx = ScreenCtx::new(client.resolution(SIZE.0, SIZE.1), 0.0);
    let Ui::Multiplayer(screen) = &mut client.ui else {
        panic!("the server list is not up");
    };
    screen.init(&ctx, &client.assets.language);
    let queue = screen.take_ping_queue();
    queue.into_iter().map(|(index, _)| index).collect()
}

/// The first row's server answers for `version`; the second row's cannot be reached.
fn answer_both(client: &mut Client, version: GameVersion) {
    let json = format!(
        r#"{{"version":{{"name":"{}","protocol":{}}},"description":"A server"}}"#,
        version.name(),
        version.protocol()
    );
    let status = StatusResponse::parse(&json).expect("a status");
    let Ui::Multiplayer(screen) = &mut client.ui else {
        panic!("the server list is not up");
    };
    screen.apply_ping(0, &status, 30, &client.assets.language);
    screen.fail_ping(1, false);
}

/// The title screen's Multiplayer button shows a new list (java18 `GuiMainMenu.actionPerformed`,
/// `new GuiMultiplayer(this)`): every row is pinged once more, and until its server answers a row
/// shows nothing of the last visit.
#[test]
fn the_title_screens_button_shows_a_new_list_that_pings_every_row_again() {
    let Some((mut client, _dir)) = offline_client(None) else {
        return;
    };
    two_servers(&mut client);
    client.handle_action(Action::OpenMultiplayer);
    assert_eq!(
        next_pings(&mut client),
        [0, 1],
        "the first frame pings both"
    );
    answer_both(&mut client, GameVersion::V1_8_9);
    assert_eq!(states(&mut client), ANSWERED);
    assert!(next_pings(&mut client).is_empty(), "a row is pinged once");

    // Cancel goes back to the title screen, whose button makes a new list.
    client.handle_action(Action::Back);
    assert!(matches!(client.ui, Ui::MainMenu(_)), "{}", client.ui.name());
    client.handle_action(Action::OpenMultiplayer);
    assert_eq!(states(&mut client), [PingState::Unqueried; 2]);
    for entry in list(&mut client).servers.entries() {
        assert!(entry.motd.is_empty(), "{}: {:?}", entry.name, entry.motd);
        assert_eq!((entry.ping_ms, entry.protocol), (0, 47), "{}", entry.name);
        assert_eq!(entry.game_version, "1.8.9", "{}", entry.name);
    }
    assert_eq!(next_pings(&mut client), [0, 1], "every row is pinged again");
}

/// The pause menu's ways to the server list make a new list too: its Disconnect (java18
/// `GuiIngameMenu.actionPerformed`, `new GuiMultiplayer(new GuiMainMenu())`) and this client's own
/// Multiplayer button, which opens the list over the game.
#[test]
fn the_pause_menus_ways_to_the_list_show_a_new_list() {
    let Some((mut client, _dir)) = offline_client(None) else {
        return;
    };
    two_servers(&mut client);
    client.handle_action(Action::OpenMultiplayer);
    assert_eq!(next_pings(&mut client), [0, 1]);
    answer_both(&mut client, GameVersion::V1_8_9);
    client.handle_action(Action::Back);

    // In a world, the pause menu's server list is a new list.
    let (_to_game, _to_net) = join_fake_world(&mut client);
    client.show_screen(Some(Ui::Pause(Box::default())));
    client.handle_action(Action::OpenMultiplayer);
    assert_eq!(states(&mut client), [PingState::Unqueried; 2]);
    assert_eq!(next_pings(&mut client), [0, 1]);
    answer_both(&mut client, GameVersion::V1_8_9);
    client.handle_action(Action::Back);
    assert!(matches!(client.ui, Ui::Pause(_)), "{}", client.ui.name());

    // The pause menu's Disconnect leaves the world for a new list.
    client.handle_action(Action::Disconnect);
    assert!(client.session.is_none(), "the world is left");
    assert_eq!(states(&mut client), [PingState::Unqueried; 2]);
    assert_eq!(next_pings(&mut client), [0, 1]);
}

/// Add, Edit, Delete and Direct Connect come back to the list that opened them (java18
/// `GuiMultiplayer.confirmClicked`, `displayGuiScreen(this)`): its rows keep what they learned and
/// are not pinged again. An added row is new, so it is pinged; an edited row keeps its answer,
/// since `ServerData.copyFrom` copies no ping state. Refresh, by contrast, makes a new list.
#[test]
fn the_lists_own_screens_come_back_to_the_same_list() {
    let Some((mut client, _dir)) = offline_client(None) else {
        return;
    };
    two_servers(&mut client);
    client.handle_action(Action::OpenMultiplayer);
    assert_eq!(next_pings(&mut client), [0, 1]);
    answer_both(&mut client, GameVersion::V1_8_9);

    // Add Server and Direct Connect, both cancelled.
    for open in [Action::OpenAddServer, Action::OpenDirectConnect] {
        client.handle_action(open);
        assert!(!matches!(client.ui, Ui::Multiplayer(_)));
        client.handle_action(Action::Back);
        assert_eq!(states(&mut client), ANSWERED);
        assert!(next_pings(&mut client).is_empty());
    }

    // Edit Server, done with a new name: the row keeps its answer.
    let original = list(&mut client).servers.entries()[0].clone();
    client.handle_action(Action::OpenEditServer(Box::new(original.clone())));
    let mut edited = original;
    edited.name = "Renamed".to_owned();
    client.handle_action(Action::AcceptServer(Box::new(edited)));
    assert_eq!(list(&mut client).servers.entries()[0].name, "Renamed");
    assert_eq!(states(&mut client), ANSWERED);
    assert!(next_pings(&mut client).is_empty());

    // Add Server, done: only the new row is pinged.
    client.handle_action(Action::OpenAddServer);
    let third = ServerEntry::new("Third", "127.0.0.1:3");
    client.handle_action(Action::AcceptServer(Box::new(third)));
    let added = [PingState::Ok, PingState::Failed, PingState::Unqueried];
    assert_eq!(states(&mut client), added);
    assert_eq!(next_pings(&mut client), [2]);
    list(&mut client).fail_ping(2, false);

    // Delete's question, answered Cancel.
    list(&mut client).select(0);
    client.handle_action(Action::ConfirmDeleteServer("Renamed".to_owned()));
    assert!(matches!(client.ui, Ui::ConfirmDeleteServer(..)));
    client.close_delete_dialog();
    let kept = [PingState::Ok, PingState::Failed, PingState::Failed];
    assert_eq!(states(&mut client), kept);
    assert!(next_pings(&mut client).is_empty());

    // Refresh (F5) makes a new list: every row is pinged again.
    list(&mut client).key_typed(63, false);
    assert!(list(&mut client)
        .servers
        .entries()
        .iter()
        .all(|entry| entry.motd.is_empty()));
    assert_eq!(next_pings(&mut client), [0, 1, 2]);
}

/// A join comes back to the list it started from when it is cancelled, fails, or ends in play
/// (java18 `GuiConnecting` keeps the list as its parent screen, and the login and play handlers'
/// `onDisconnect` give it to `GuiDisconnected`): the rows keep their answers.
#[test]
fn a_join_that_comes_back_returns_to_the_same_list() {
    let Some((mut client, _dir)) = offline_client(None) else {
        return;
    };
    two_servers(&mut client);
    client.handle_action(Action::OpenMultiplayer);
    assert_eq!(next_pings(&mut client), [0, 1]);
    answer_both(&mut client, GameVersion::V1_8_9);
    let join = || Action::Connect(Box::new(ServerEntry::new("First", "127.0.0.1:1")));
    let lost = || DisconnectReason::ConnectionLost {
        detail: "closed".to_owned(),
    };

    // Cancelled on the connecting screen.
    client.handle_action(join());
    assert!(
        matches!(client.ui, Ui::Connecting(_)),
        "{}",
        client.ui.name()
    );
    client.handle_action(Action::CancelConnect);
    assert_eq!(states(&mut client), ANSWERED);
    assert!(next_pings(&mut client).is_empty());

    // Failed: the disconnected screen's button returns to the list.
    client.handle_action(join());
    client
        .machine
        .apply(Transition::Ended(lost()))
        .expect("resolving -> disconnected");
    client.show_disconnected("connect.failed", &lost());
    client.handle_action(Action::Back);
    assert_eq!(states(&mut client), ANSWERED);
    assert!(next_pings(&mut client).is_empty());

    // Joined (the loading screen replaced the connecting screen), then ended in play.
    client.handle_action(join());
    client.ui = Ui::Loading;
    client
        .machine
        .apply(Transition::Ended(lost()))
        .expect("live -> disconnected");
    client.react(&ClientEvent::Disconnected(lost().with_play_origin()));
    assert!(
        matches!(client.ui, Ui::Disconnected(_)),
        "{}",
        client.ui.name()
    );
    client.handle_action(Action::Back);
    assert_eq!(states(&mut client), ANSWERED);
    assert!(next_pings(&mut client).is_empty());
    client.active_connect_resolution = None;
}

/// A 1.7.10 list follows the same rule (java17 `GuiMultiplayer.initGui` keeps its list the same
/// way), and a new 1.7.10 list starts each row from 1.7.10's defaults.
#[test]
fn a_1_7_10_list_follows_the_same_rule() {
    let Some((mut client, _dir)) = offline_client(Some(GameVersion::V1_7_10)) else {
        return;
    };
    two_servers(&mut client);
    client.handle_action(Action::OpenMultiplayer);
    assert_eq!(next_pings(&mut client), [0, 1]);
    answer_both(&mut client, GameVersion::V1_7_10);
    assert_eq!(states(&mut client), ANSWERED);
    let first = &list(&mut client).servers.entries()[0];
    assert!(
        !first.version_mismatch(),
        "a 1.7.10 server on a 1.7.10 list"
    );

    // The same list again keeps the answers.
    client.handle_action(Action::OpenAddServer);
    client.handle_action(Action::Back);
    assert_eq!(states(&mut client), ANSWERED);
    assert!(next_pings(&mut client).is_empty());

    // A new list pings again, from 1.7.10's defaults.
    client.handle_action(Action::Back);
    client.handle_action(Action::OpenMultiplayer);
    for entry in list(&mut client).servers.entries() {
        assert_eq!(entry.state, PingState::Unqueried, "{}", entry.name);
        assert_eq!(entry.client_version, GameVersion::V1_7_10, "{}", entry.name);
        assert_eq!(entry.protocol, 5, "{}", entry.name);
        assert_eq!(entry.game_version, "1.7.10", "{}", entry.name);
    }
    assert_eq!(next_pings(&mut client), [0, 1]);
}

/// A return to the list already shown finds the row it had selected and its scroll offset
/// (java18 shows the same `GuiMultiplayer` again, and `initGui` only lays its selector out
/// again). An added server leaves nothing selected (`confirmClicked` calls
/// `setSelectedSlotIndex(-1)`), and a new list starts with neither.
#[test]
fn the_same_list_keeps_its_selection_and_scroll_and_a_new_one_does_not() {
    let Some((mut client, _dir)) = offline_client(None) else {
        return;
    };
    for n in 0..30 {
        let address = format!("127.0.0.1:{}", 20_000 + n);
        client
            .servers
            .add(ServerEntry::new(format!("Server {n}"), address));
    }
    client.handle_action(Action::OpenMultiplayer);
    next_pings(&mut client);
    let screen = list(&mut client);
    screen.mouse_wheel(SIZE.0 as i32 / 4, 100, -1.0);
    screen.mouse_wheel(SIZE.0 as i32 / 4, 100, -1.0);
    screen.select(7);
    let view = screen.view();
    let shown_view = |client: &mut Client| {
        next_pings(client);
        list(client).view()
    };
    let new_view = MultiplayerScreen::new(ServerList::new()).view();
    assert_ne!(view, new_view, "the fixture scrolled and selected");

    // Add Server and Direct Connect, both cancelled.
    for open in [Action::OpenAddServer, Action::OpenDirectConnect] {
        client.handle_action(open);
        client.handle_action(Action::Back);
        assert_eq!(shown_view(&mut client), view);
    }
    // Edit Server, done.
    let original = list(&mut client).servers.entries()[7].clone();
    client.handle_action(Action::OpenEditServer(Box::new(original.clone())));
    client.handle_action(Action::AcceptServer(Box::new(original)));
    assert_eq!(shown_view(&mut client), view);
    // A join, cancelled on the connecting screen.
    let join = ServerEntry::new("Server 7", "127.0.0.1:20007");
    client.handle_action(Action::Connect(Box::new(join)));
    client.handle_action(Action::CancelConnect);
    assert_eq!(shown_view(&mut client), view);
    // Add Server, done.
    client.handle_action(Action::OpenAddServer);
    let added = ServerEntry::new("New", "127.0.0.1:3");
    client.handle_action(Action::AcceptServer(Box::new(added)));
    assert_eq!(shown_view(&mut client), view.without_selection());

    // Back on the title screen, its button makes a new list.
    client.handle_action(Action::Back);
    client.handle_action(Action::OpenMultiplayer);
    assert_eq!(shown_view(&mut client), new_view);
}
