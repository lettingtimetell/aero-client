//! The client's 1.7.10 screen, HUD and camera hooks on the real client (real assets, offline
//! session on channels the test holds), each through the client's own entry point and next to a
//! 1.8.9 session as the negative control. Every test skips (prints "skip:") without the vanilla
//! jar, like the driver's own tests, and the camera tests also without a GPU adapter.

use mc_math::BlockPos;
use mc_protocol::connection::LoginOutcome;
use mc_protocol::play::{s2c as s2c47, C2SPlay, S2CPlay};
use mc_protocol::v5::{s2c as s2c5, S2CPlay5};
use mc_render::Camera;
use mc_ui::font::component::{ChatComponent, ChatStyle, ClickAction, ClickEvent};
use mc_ui::screens::chat::{ChatLayout, ChatScreen};
use mc_ui::screens::container::v5::open_window_v47;
use mc_ui::screens::container::ContainerKind;
use mc_ui::screens::sign::EditSignScreen;
use mc_ui::widget::ScaledResolution;
use tokio::sync::mpsc::{Sender, UnboundedReceiver};

use super::*;
use crate::app::config::{ClientConfig, LoginMode};
use crate::error::ClientError;
use crate::net::{NetHandle, ToGame, ToNet};
use crate::session::JoinSettings;
use crate::sync::event::ScoreboardEvent;
use crate::sync::{ClientEvent, WindowEvent};

type Harness = (
    Client,
    tempfile::TempDir,
    Sender<ToGame>,
    UnboundedReceiver<ToNet>,
);

/// A client with an offline `version` session that has joined a world (`Dev`, entity 27).
fn joined(version: GameVersion) -> Option<Harness> {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = ClientConfig {
        game_dir: dir.path().to_path_buf(),
        login: LoginMode::Offline("Dev".to_owned()),
        ..ClientConfig::default()
    }
    .with_discovered_assets();
    if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
        eprintln!("skip: no vanilla jar in this checkout");
        return None;
    }
    let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
    let (handle, to_game, to_net) = NetHandle::new_pair();
    client.session = Some(Session::with_version(
        handle,
        JoinSettings::default(),
        version,
    ));
    to_game
        .try_send(ToGame::Connected(LoginOutcome {
            uuid: uuid::Uuid::from_u128(7),
            username: "Dev".to_owned(),
            compression_threshold: None,
            encrypted: false,
        }))
        .expect("room");
    let join = match version {
        GameVersion::V1_7_10 => ToGame::PacketV5(Box::new(S2CPlay5::JoinGame(s2c5::JoinGame {
            entity_id: 27,
            hardcore_mode: false,
            game_mode: 0,
            dimension: 0,
            difficulty: 2,
            max_players: 60,
            level_type: "flat".to_owned(),
        }))),
        GameVersion::V1_8_9 => ToGame::Packet(S2CPlay::JoinGame(s2c47::JoinGame {
            entity_id: 27,
            hardcore_mode: false,
            game_mode: 0,
            dimension: 0,
            difficulty: 2,
            max_players: 60,
            level_type: "flat".to_owned(),
            reduced_debug_info: false,
        })),
    };
    to_game.try_send(join).expect("room");
    client.poll_in_place();
    client.drain_v5_before_world(&mut Camera::default());
    assert!(
        client
            .session
            .as_ref()
            .is_some_and(|session| session.phase().is_live()),
        "joined"
    );
    Some((client, dir, to_game, to_net))
}

/// Every serverbound packet queued so far.
fn sent(to_net: &mut UnboundedReceiver<ToNet>) -> Vec<C2SPlay> {
    let mut packets = Vec::new();
    while let Ok(message) = to_net.try_recv() {
        if let ToNet::Send(packet) = message {
            packets.push(packet);
        }
    }
    packets
}

fn ctx() -> ScreenCtx {
    ScreenCtx::new(ScaledResolution::new(854, 480, 1, false), 0.0)
}

/// Open the chat over one line, `<a> ` then a `/spawn` RUN_COMMAND name, pointer on the name.
fn chat_over_command(client: &mut Client) {
    let name = ChatComponent::text("Steve").with_style(ChatStyle {
        click_event: Some(
            ClickEvent {
                action: ClickAction::RunCommand,
                value: "/spawn".to_owned(),
            }
            .into(),
        ),
        ..ChatStyle::default()
    });
    let layout = ChatLayout::from_settings(&client.settings);
    client.chat.add_message(
        ChatComponent::text("<a> ").with_extra(name),
        0,
        0,
        &layout,
        &client.font,
        &client.assets.language,
        true,
    );
    client.ui = Ui::Chat(Box::new(ChatScreen::new("", 0, &client.font)));
    let x = 3 + client.font.string_width("<a> ") + 2;
    client.cursor = (x, ctx().height - 30);
}

/// A press on a chat command, through the client's `mouse_clicked` (both chat hooks): 1.7.10
/// runs it only with Chat Links on and records it in the sent history; 1.8.9 runs it either
/// way and records nothing.
#[test]
fn a_chat_command_click_follows_the_sessions_rules() {
    for (version, chat_links, runs, recorded) in [
        (GameVersion::V1_7_10, true, true, true),
        (GameVersion::V1_7_10, false, false, false),
        (GameVersion::V1_8_9, true, true, false),
        (GameVersion::V1_8_9, false, true, false),
    ] {
        let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
            return;
        };
        sent(&mut to_net);
        client.settings.chat_links = chat_links;
        chat_over_command(&mut client);
        client.mouse_clicked(0, ctx());
        let commands: Vec<String> = sent(&mut to_net)
            .into_iter()
            .filter_map(|packet| match packet {
                C2SPlay::ChatMessage(message) => Some(message.message),
                _ => None,
            })
            .collect();
        let case = format!("{version}, chat links {chat_links}");
        let expected: &[&str] = if runs { &["/spawn"] } else { &[] };
        assert_eq!(commands, expected, "{case}");
        let history: &[&str] = if recorded { &["/spawn"] } else { &[] };
        assert_eq!(client.chat.sent_messages(), history, "{case}");
    }
}

#[test]
fn a_1_7_10_window_opens_1_7_10_containers_and_the_inventory_follows_the_session() {
    for (version, kind) in [
        (GameVersion::V1_7_10, ContainerKind::EnchantingV5),
        (GameVersion::V1_8_9, ContainerKind::Enchanting),
    ] {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        assert_eq!(client.player_container.game_version(), version);
        let lowered = open_window_v47(&s2c5::OpenWindow {
            window_id: 3,
            inventory_type: 4,
            title: String::new(),
            slot_count: 9,
            use_provided_title: false,
            entity_id: 0,
        })
        .expect("an enchanting table");
        client.react_to_window(&WindowEvent::Open(lowered));
        let Ui::Container(screen) = &client.ui else {
            panic!("a container screen ({version})");
        };
        assert_eq!(screen.container.kind, kind, "{version}");
    }
}

/// java17 `EntityPlayerSP.displayGUIEditSign` opens `GuiCommandBlock` on a command block that a
/// 1.7.10 server names in an S36 (`client/entity/EntityPlayerSP.java:340-343`): the editor opens
/// on the block's logic, as a 1.7.10 right click opens it. (The dispatch's tests show which S36
/// becomes this event, and that 1.8.9's handler opens the sign editor instead.)
#[test]
fn an_s36_naming_a_command_block_opens_the_command_block_editor() {
    use mc_nbt::{Nbt, NbtCompound};
    use mc_ui::screens::sign::CommandBlockTarget;

    let Some((mut client, _dir, _to_game, _to_net)) = joined(GameVersion::V1_7_10) else {
        return;
    };
    let position = BlockPos::new(3, 65, 4);
    let mut world = mc_render::terrain::fixture::blank_world(1);
    mc_render::terrain::fixture::place(&mut world, position, "minecraft:command_block");
    client.session.as_mut().expect("session").state_mut().world = world;
    let mut nbt = NbtCompound::new();
    nbt.insert("id", Nbt::String("Control".to_owned()));
    nbt.insert("x", Nbt::Int(position.x));
    nbt.insert("y", Nbt::Int(position.y));
    nbt.insert("z", Nbt::Int(position.z));
    nbt.insert("Command", Nbt::String("say hi".to_owned()));
    client.react_to_tile_entity_update(position, 2, Some(&nbt));

    client.react(&ClientEvent::OpenCommandBlockEditor(position));
    let Ui::CommandBlock(editor) = &mut client.ui else {
        panic!("the command block editor is open");
    };
    assert_eq!(editor.target(), CommandBlockTarget::Block { position });
    // The command field is filled when the frame lays the screen out (`initGui`).
    editor.init(&ctx(), &client.assets.language, &client.font);
    assert_eq!(editor.command(), "say hi");
}

/// java17's max-health attribute has no 1024 cap (`entity/SharedMonsterAttributes.java:19`): a
/// 1.7.10 session's health bar and a wither's armour threshold take the server's 2048, where
/// 1.8.9 caps both at 1024 (the control).
#[test]
fn a_1_7_10_max_health_reaches_the_hud_and_the_wither_uncapped() {
    use mc_protocol::play::s2c::{AttributePropertySnapshot, EntityProperties};

    for (version, limit) in [
        (GameVersion::V1_7_10, 2048.0),
        (GameVersion::V1_8_9, 1024.0),
    ] {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        let max_health = |entity_id| {
            ClientEvent::EntityProperties(Box::new(EntityProperties {
                entity_id,
                properties: vec![AttributePropertySnapshot {
                    key: "generic.maxHealth".to_owned(),
                    base_value: 2048.0,
                    modifiers: Vec::new(),
                }],
            }))
        };
        client.react(&max_health(27));
        assert_eq!(client.player_hud.max_health, limit, "{version}");
        client.react(&max_health(50));
        assert_eq!(client.wither_max_health.get(&50), Some(&limit), "{version}");
    }
}

/// The clamp asks the session's version, as every 1.7.10 hook does ([`Client::plays_1_7_10`]),
/// never the title screen's selection: with no session and 1.7.10 selected, a wither's max
/// health past 1024 is still capped at 1.8.9's 1024.
#[test]
fn the_max_health_clamp_ignores_the_selected_version_without_a_session() {
    use mc_protocol::play::s2c::{AttributePropertySnapshot, EntityProperties};

    let dir = tempfile::tempdir().expect("tempdir");
    let config = ClientConfig {
        game_dir: dir.path().to_path_buf(),
        login: LoginMode::Offline("Dev".to_owned()),
        game_version: Some(GameVersion::V1_7_10),
        ..ClientConfig::default()
    }
    .with_discovered_assets();
    if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
        eprintln!("skip: no vanilla jar in this checkout");
        return;
    }
    let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
    assert!(client.session.is_none());
    assert_eq!(client.selected_game_version(), GameVersion::V1_7_10);
    client.react(&ClientEvent::EntityProperties(Box::new(EntityProperties {
        entity_id: 50,
        properties: vec![AttributePropertySnapshot {
            key: "generic.maxHealth".to_owned(),
            base_value: 2048.0,
            modifiers: Vec::new(),
        }],
    })));
    assert_eq!(client.wither_max_health.get(&50), Some(&1024.0));
}

#[test]
fn the_1_7_10_resource_pack_prompt_enables_the_server_on_either_answer_and_never_answers() {
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
            return;
        };
        sent(&mut to_net);
        client.react(&ClientEvent::ResourcePack {
            url: "http://127.0.0.1:9/pack.zip".to_owned(),
            hash: String::new(),
        });
        assert!(
            matches!(client.ui, Ui::ConfirmServerResourcePack(_, _, _)),
            "{version} prompts"
        );
        client.finish_server_resource_pack_choice(false);
        assert!(client.pending_server_resource_pack_hash.is_none());
        let statuses = sent(&mut to_net)
            .into_iter()
            .filter(|packet| matches!(packet, C2SPlay::ResourcePackStatus(_)))
            .count();
        if version.is_1_7_10() {
            assert_eq!(client.current_server_resource_mode, ResourceMode::Enabled);
            assert_eq!(statuses, 0);
        } else {
            assert_eq!(client.current_server_resource_mode, ResourceMode::Disabled);
            assert_eq!(statuses, 1, "1.8.9 declines with a C19");
        }
    }
}

#[test]
fn only_a_zip_file_name_is_fetched_in_1_7_10() {
    let Some((mut client, _dir, _to_game, mut to_net)) = joined(GameVersion::V1_7_10) else {
        return;
    };
    client.current_server_resource_mode = ResourceMode::Enabled;
    for url in [
        "http://127.0.0.1:9/pack.txt",
        "http://127.0.0.1:9/zip?pack.zip",
    ] {
        client.react(&ClientEvent::ResourcePack {
            url: url.to_owned(),
            hash: String::new(),
        });
        assert!(client.pending_server_resource_pack_hash.is_none(), "{url}");
    }
    client.react(&ClientEvent::ResourcePack {
        url: "http://127.0.0.1:9/a/pack.zip?token=1".to_owned(),
        hash: String::new(),
    });
    assert_eq!(
        client.pending_server_resource_pack_hash.as_deref(),
        Some("packzip"),
        "the download of the file named after the URL"
    );
    client.cancel_server_resource_pack_download();
    assert!(sent(&mut to_net)
        .iter()
        .all(|packet| !matches!(packet, C2SPlay::ResourcePackStatus(_))));
}

/// java17 forgets the server's current pack without a reload when a new one is requested
/// (`func_148529_f`): the old pack stays drawn until the download ends. The listener then makes
/// the downloaded file the server pack and refreshes (`ResourcePackRepository.java:188-196`),
/// also when the file is not a pack: its `FileResourcePack` has no domains
/// (`FileResourcePack.getResourceDomains`, `:66-77`) and draws nothing, and the refresh
/// (`Minecraft.refreshResources`, `:569-606`) takes the old pack away.
#[test]
fn a_new_1_7_10_pack_replaces_the_old_one_with_one_reload() {
    use crate::app::assets::ServerPackDownload;

    const PACK: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
    // Per downloaded file: the server pack drawn when the download has ended, and the reload.
    let mut ends = Vec::new();
    for downloaded in [PACK, b"not a pack".as_slice()] {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(GameVersion::V1_7_10) else {
            return;
        };
        client.current_server_resource_mode = ResourceMode::Enabled;
        let folder = assets::server_resource_pack_dir(&client.config);
        std::fs::create_dir_all(&folder).expect("the pack folder");
        std::fs::write(folder.join("oldzip"), PACK).expect("the server's current pack");
        assets::activate_server_resource_pack_v5(&client.config, "oldzip").expect("a pack");
        let active = |client: &Client| assets::active_server_resource_pack_path(&client.config);
        client.pending_pack_reload = false;
        client.react(&ClientEvent::ResourcePack {
            url: "http://127.0.0.1:9/pack.zip".to_owned(),
            hash: String::new(),
        });
        assert_eq!(active(&client), None, "the old pack is forgotten");
        assert!(
            !client.pending_pack_reload,
            "and stays drawn: no reload yet"
        );

        // The download ends with the file in place.
        std::fs::write(folder.join("packzip"), downloaded).expect("the downloaded file");
        client.finish_server_resource_pack_download("packzip", ServerPackDownload::Downloaded);
        let drawn = match active(&client) {
            Some(path) if path == folder.join("packzip") => "the new pack",
            Some(_) => "another pack",
            None => "no server pack",
        };
        ends.push((drawn, client.pending_pack_reload));
    }
    assert_eq!(
        ends,
        [("the new pack", true), ("no server pack", true)],
        "a pack, then a file that is not a pack"
    );
}

/// What each version installs when a pack's request downloads nothing, over a pack an earlier
/// visit left in the cache. A failed future (here: a refused connection) installs nothing in
/// either version, and 1.8.9 answers FAILED_DOWNLOAD. After an error status with a body java18's
/// future still succeeds (`HttpUtil.java:259-282` logs the body) and its repository installs the
/// file the cache holds (`ResourcePackRepository.java:230-241`), SUCCESSFULLY_LOADED; java17's
/// `HttpUtil` calls its listener only after a download, so 1.7.10 installs nothing. 1.7.10 never
/// answers.
#[test]
fn only_1_8_9_installs_the_cached_pack_after_an_error_status() {
    use crate::app::assets::ServerPackDownload;
    use mc_protocol::play::c2s::ResourcePackStatusResult as Status;

    const PACK: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        for refused in [true, false] {
            let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
                return;
            };
            client.current_server_resource_mode = ResourceMode::Enabled;
            // The pack's file: `legacy` for 1.8.9's empty hash, named after the URL in 1.7.10.
            let key = if version.is_1_7_10() { "packzip" } else { "" };
            let file = if version.is_1_7_10() {
                assets::server_resource_pack_dir(&client.config).join(key)
            } else {
                assets::server_resource_pack_cache_path(&client.config, key)
            };
            std::fs::create_dir_all(file.parent().expect("a folder")).expect("the pack folder");
            std::fs::write(&file, PACK).expect("a pack from an earlier visit");
            sent(&mut to_net);
            client.react(&ClientEvent::ResourcePack {
                url: "http://127.0.0.1:9/pack.zip".to_owned(),
                hash: String::new(),
            });
            let case = format!("{version}, refused {refused}");
            assert_eq!(
                client.pending_server_resource_pack_hash.as_deref(),
                Some(key),
                "{case}"
            );
            client.pending_pack_reload = false;
            let outcome = if refused {
                ServerPackDownload::Failed(ClientError::Io(std::io::Error::other("refused")))
            } else {
                ServerPackDownload::NotDownloaded
            };
            client.finish_server_resource_pack_download(key, outcome);
            let statuses: Vec<Status> = sent(&mut to_net)
                .into_iter()
                .filter_map(|packet| match packet {
                    C2SPlay::ResourcePackStatus(status) => Some(status.result),
                    _ => None,
                })
                .collect();
            let active = assets::active_server_resource_pack_path(&client.config);
            let installed = !refused && !version.is_1_7_10();
            assert_eq!(active.is_some(), installed, "{case}");
            assert_eq!(client.pending_pack_reload, installed, "{case}");
            let expected: &[Status] = match (version.is_1_7_10(), refused) {
                (true, _) => &[],
                (false, true) => &[Status::Accepted, Status::FailedDownload],
                (false, false) => &[Status::Accepted, Status::SuccessfullyLoaded],
            };
            assert_eq!(statuses, expected, "{case}");
        }
    }
}

/// The held list key draws 1.7.10's grid from the name-keyed list (the hook in
/// `draw_tab_list`), and the Ping HUD finds the player there by name (the hook in the mods'
/// HUD data); a 1.8.9 session reads neither.
#[test]
fn the_1_7_10_player_list_is_a_grid_by_name_and_the_ping_hud_finds_the_player_by_name() {
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        {
            let state = client.session.as_mut().unwrap().state_mut();
            state.players_v5.handle_player_list_item("Zed", true, 90);
            state.players_v5.handle_player_list_item("Dev", true, 42);
            state.players_v5.handle_player_list_item("Amy", true, 700);
        }
        client.tab_list_held = true;
        client.draw_tab_list(&mut DrawList::new(), &ctx(), 0);
        let names: Vec<&str> = client
            .tab_list
            .cells_v5()
            .iter()
            .map(|cell| cell.name.as_str())
            .collect();
        let expected: &[&str] = if version.is_1_7_10() {
            // Arrival order, unsorted.
            &["Zed", "Dev", "Amy"]
        } else {
            &[]
        };
        assert_eq!(names, expected, "{version}");

        client.mods.settings.set_enabled("ping", true);
        client.draw_mod_hud(&mut DrawList::new(), &ctx());
        let ping = version.is_1_7_10().then_some(42);
        assert_eq!(client.mods.hud_data.ping_ms, ping, "{version}");
    }
}

/// The Tab List mod's "Color scores by health" in the 1.7.10 grid (the hook in
/// `draw_tab_list_v5`): off (the mod or the option), a score is java17's yellow at any max
/// health; on, it takes the color for its share of your own max health, which `draw_tab_list`
/// hands to the list.
#[test]
fn the_1_7_10_lists_scores_take_your_max_healths_colors_only_while_on() {
    let Some((mut client, _dir, _to_game, _to_net)) = joined(GameVersion::V1_7_10) else {
        return;
    };
    {
        let state = client.session.as_mut().unwrap().state_mut();
        state.players_v5.handle_player_list_item("Amy", true, 40);
        let board = &mut state.scoreboard;
        board.apply(&ScoreboardEvent::Objective(s2c47::ScoreboardObjective {
            objective_name: "hp".to_owned(),
            mode: s2c47::ScoreboardObjectiveMode::Create {
                display_name: "Health".to_owned(),
                render_type: s2c47::ScoreboardRenderType::Integer,
            },
        }));
        board.apply(&ScoreboardEvent::Display(s2c47::DisplayScoreboard {
            position: 0,
            objective_name: "hp".to_owned(),
        }));
        board.apply(&ScoreboardEvent::Score(s2c47::UpdateScore {
            player_name: "Amy".to_owned(),
            objective_name: "hp".to_owned(),
            action: s2c47::UpdateScoreAction::Change { value: 19 },
        }));
    }
    // One frame with the list held: Amy's cell's score.
    let score = |client: &mut Client, your_max_health: f32| {
        let state = client.session.as_mut().unwrap().state_mut();
        state.local.max_health = your_max_health;
        client.x3_frame();
        client.tab_list_held = true;
        client.draw_tab_list(&mut DrawList::new(), &ctx(), 0);
        let cells = client.tab_list.cells_v5();
        let amy = cells.iter().find(|cell| cell.name == "Amy");
        amy.expect("Amy's cell").score.clone()
    };
    let yellow = Some("\u{a7}e19".to_owned());
    assert_eq!(score(&mut client, 20.0), yellow, "the mod off");
    client.mods.settings.set_enabled("tab_list", true);
    assert_eq!(score(&mut client, 20.0), yellow, "the option off");
    assert_eq!(score(&mut client, 40.0), yellow, "off at any max health");

    let option = mc_mods::mods::tab_list::HEALTH_COLORS;
    client.mods.settings.set_bool("tab_list", option, true);
    // 19 of 20: green, above three quarters.
    assert_eq!(score(&mut client, 20.0), Some("\u{a7}a19".to_owned()));
    // 19 of your 40: gold, above a quarter.
    assert_eq!(score(&mut client, 40.0), Some("\u{a7}619".to_owned()));

    client.mods.settings.set_bool("tab_list", option, false);
    assert_eq!(score(&mut client, 40.0), yellow, "switched back off");
}

/// The sidebar the HUD draws (the hook in `sidebar_snapshot`): 1.7.10 shows a `#` name and
/// nothing at all above 15 scores; 1.8.9 hides `#` names and shows the top 15.
#[test]
fn the_1_7_10_sidebar_shows_hash_names_and_nothing_above_fifteen_scores() {
    let score = |player: &str, value: i32| {
        ScoreboardEvent::Score(s2c47::UpdateScore {
            player_name: player.to_owned(),
            objective_name: "kills".to_owned(),
            action: s2c47::UpdateScoreAction::Change { value },
        })
    };
    let rows = |client: &Client| {
        client.sidebar_snapshot().map(|sidebar| {
            sidebar
                .visible_rows()
                .iter()
                .map(|(name, _)| name.clone())
                .collect::<Vec<_>>()
        })
    };
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        let v17 = version.is_1_7_10();
        let board = &mut client.session.as_mut().unwrap().state_mut().scoreboard;
        board.apply(&ScoreboardEvent::Objective(s2c47::ScoreboardObjective {
            objective_name: "kills".to_owned(),
            mode: s2c47::ScoreboardObjectiveMode::Create {
                display_name: "Kills".to_owned(),
                render_type: s2c47::ScoreboardRenderType::Integer,
            },
        }));
        board.apply(&ScoreboardEvent::Display(s2c47::DisplayScoreboard {
            position: 1,
            objective_name: "kills".to_owned(),
        }));
        board.apply(&score("#tie", 50));
        board.apply(&score("Amy", 3));
        let expected: &[&str] = if v17 { &["Amy", "#tie"] } else { &["Amy"] };
        assert_eq!(
            rows(&client),
            Some(expected.iter().map(|s| (*s).to_owned()).collect())
        );

        let board = &mut client.session.as_mut().unwrap().state_mut().scoreboard;
        for points in 0..14 {
            board.apply(&score(&format!("p{points}"), points));
        }
        let sixteen = rows(&client);
        if v17 {
            assert_eq!(sixteen, None, "16 scores: no sidebar");
        } else {
            assert_eq!(sixteen.map(|rows| rows.len()), Some(15), "the top 15");
        }
    }
}

/// Tied sidebar rows: java17's `Score.scoreComparator` (`scoreboard/Score.java:8-19`) compares
/// the points alone, and `Scoreboard.getSortedScores` (`scoreboard/Scoreboard.java:79-97`) sorts
/// the player map's values with the stable `Collections.sort`, so tied rows keep that
/// `HashMap`'s order; java18's comparator (`scoreboard/Score.java:9-15`) breaks the tie by name.
/// Each case's rows (bottom first) are `getSortedScores` of the real classes of that version for
/// the same scores, set in the same order on a new board.
#[test]
fn tied_1_7_10_sidebar_rows_keep_the_player_maps_order() {
    type Case = (&'static [(&'static str, i32)], [&'static str; 2]);
    // (the scores in the order they are set, then java17's and java18's rows)
    let cases: [Case; 6] = [
        (
            &[
                ("Alice", 0),
                ("Bob", 0),
                ("Carol", 0),
                ("Dave", 0),
                ("Eve", 0),
            ],
            ["Bob Eve Alice Carol Dave", "Eve Dave Carol Bob Alice"],
        ),
        (
            &[
                ("Steve", 0),
                ("Alex", 0),
                ("Notch", 0),
                ("jeb_", 0),
                ("Dinnerbone", 0),
            ],
            [
                "Alex Steve Dinnerbone Notch jeb_",
                "Steve Notch jeb_ Dinnerbone Alex",
            ],
        ),
        (
            &[("Red_1", 0), ("Blue_2", 0), ("Green_3", 0), ("Gold_4", 0)],
            ["Red_1 Gold_4 Blue_2 Green_3", "Red_1 Green_3 Gold_4 Blue_2"],
        ),
        (
            &[
                ("Alice", 3),
                ("Bob", 1),
                ("Carol", 3),
                ("Dave", 1),
                ("Eve", 2),
                ("Frank", 3),
                ("Grace", 1),
            ],
            [
                "Bob Grace Dave Eve Alice Carol Frank",
                "Grace Dave Bob Eve Frank Carol Alice",
            ],
        ),
        (
            &[
                ("zed", 5),
                ("Zed", 5),
                ("alpha", 5),
                ("ALPHA", 5),
                ("Beta", 2),
                ("beta", 2),
            ],
            [
                "beta Beta alpha zed Zed ALPHA",
                "beta Beta zed Zed alpha ALPHA",
            ],
        ),
        // Fourteen: the player map doubles its table at the thirteenth.
        (
            &[
                ("Alpha", 0),
                ("Bravo", 0),
                ("Charlie", 0),
                ("Delta", 0),
                ("Echo", 0),
                ("Foxtrot", 0),
                ("Golf", 0),
                ("Hotel", 0),
                ("India", 0),
                ("Juliet", 0),
                ("Kilo", 0),
                ("Lima", 0),
                ("Mike", 0),
                ("November", 0),
            ],
            [
                "Kilo Golf Echo India Mike Delta Lima Charlie Alpha Bravo Foxtrot Juliet Hotel \
                 November",
                "November Mike Lima Kilo Juliet India Hotel Golf Foxtrot Echo Delta Charlie Bravo \
                 Alpha",
            ],
        ),
    ];
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        for (scores, [rows_1_7_10, rows_1_8_9]) in cases {
            let board = &mut client.session.as_mut().unwrap().state_mut().scoreboard;
            board.clear();
            board.apply(&ScoreboardEvent::Objective(s2c47::ScoreboardObjective {
                objective_name: "kills".to_owned(),
                mode: s2c47::ScoreboardObjectiveMode::Create {
                    display_name: "Kills".to_owned(),
                    render_type: s2c47::ScoreboardRenderType::Integer,
                },
            }));
            board.apply(&ScoreboardEvent::Display(s2c47::DisplayScoreboard {
                position: 1,
                objective_name: "kills".to_owned(),
            }));
            for &(player, value) in scores {
                board.apply(&ScoreboardEvent::Score(s2c47::UpdateScore {
                    player_name: player.to_owned(),
                    objective_name: "kills".to_owned(),
                    action: s2c47::UpdateScoreAction::Change { value },
                }));
            }
            let sidebar = client.sidebar_snapshot().expect("a sidebar");
            let rows: Vec<&str> = sidebar
                .visible_rows()
                .iter()
                .map(|(name, _)| name.as_str())
                .collect();
            let expected = if version.is_1_7_10() {
                rows_1_7_10
            } else {
                rows_1_8_9
            };
            assert_eq!(rows.join(" "), expected, "{version}");
        }
    }
}

/// A finished (here: failed) pack download answers nothing in a 1.7.10 session, which has no
/// status packet (`finish_resource_pack_download_v5`); 1.8.9 sends C19.
#[test]
fn a_finished_1_7_10_pack_download_sends_no_status() {
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
            return;
        };
        sent(&mut to_net);
        client.pending_server_resource_pack_hash = Some(String::new());
        let refused = ClientError::Io(std::io::Error::other("connection refused"));
        let outcome = crate::app::assets::ServerPackDownload::Failed(refused);
        client.finish_server_resource_pack_download("", outcome);
        assert!(client.pending_server_resource_pack_hash.is_none());
        let statuses = sent(&mut to_net)
            .into_iter()
            .filter(|packet| matches!(packet, C2SPlay::ResourcePackStatus(_)))
            .count();
        let expected = usize::from(!version.is_1_7_10());
        assert_eq!(statuses, expected, "{version}");
    }
}

#[test]
fn a_1_7_10_sign_editor_stops_at_fifteen_characters() {
    for (version, length) in [(GameVersion::V1_7_10, 15), (GameVersion::V1_8_9, 20)] {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        let editor = EditSignScreen::new(BlockPos::new(0, 64, 0), Default::default());
        client.show_screen(Some(Ui::EditSign(Box::new(editor))));
        let Ui::EditSign(editor) = &mut client.ui else {
            panic!("the sign editor");
        };
        for _ in 0..20 {
            editor.key_typed(Some('i'), 0, &client.font);
        }
        // 20 narrow `i`s fit 1.8.9's 90 pixels.
        assert_eq!(editor.line(0).unwrap().len(), length, "{version}");
    }
}

/// The shell around one joined client: the real `ShellApp::tick` and `ShellApp::frame` (whose
/// look and smooth camera steps are the ones under test) on a headless GPU, with the mouse fed
/// in as raw counts and the Zoom mod's key as a key.
struct Shell<'a> {
    gpu: &'a mc_render::Gpu,
    phases: mc_render::PhaseList,
    camera: Camera,
    input: mc_render::InputState,
    settings: mc_render::GameSettings,
    stats: mc_render::FrameStats,
    ticks: u64,
}

impl<'a> Shell<'a> {
    fn new(gpu: &'a mc_render::Gpu, client: &mut Client) -> Self {
        let mut phases = mc_render::PhaseList::new();
        client.install(gpu, &mut phases, 64, 64);
        client.ui = Ui::InGame;
        client.mods.settings.set_enabled("zoom", true);
        // `frame` moves the mouse with device counts (`on_raw_motion`), which mouse look reads
        // with Raw Mouse Input on; off, its default since 1.1.3, it follows the OS pointer.
        client.mods.settings.set_enabled("raw_input", true);
        let mut input = mc_render::InputState::new();
        input.request_cursor(mc_render::CursorMode::Grabbed);
        Self {
            gpu,
            phases,
            camera: Camera::default(),
            input,
            settings: mc_render::GameSettings::default(),
            stats: mc_render::FrameStats::new(),
            ticks: 0,
        }
    }

    /// The yaw mouse look turns: the local player's, or the camera's before there is one.
    fn yaw(&self, client: &Client) -> f32 {
        client
            .session
            .as_ref()
            .and_then(Session::predictor)
            .map_or(self.camera.yaw, |predictor| predictor.state.yaw)
    }

    /// One frame with `counts` of sideways mouse motion: how far it turned the player.
    fn frame(&mut self, client: &mut Client, counts: f64, partial_ticks: f32) -> f32 {
        assert!(matches!(client.ui, Ui::InGame), "in game, the mouse looks");
        let before = self.yaw(client);
        self.input.on_raw_motion(counts, 0.0);
        mc_render::ShellApp::frame(
            client,
            &mut mc_render::FrameCtx {
                gpu: self.gpu,
                phases: &mut self.phases,
                camera: &mut self.camera,
                input: &mut self.input,
                settings: &self.settings,
                partial_ticks,
                stats: &self.stats,
            },
        );
        self.yaw(client) - before
    }

    fn tick(&mut self, client: &mut Client) {
        self.ticks += 1;
        mc_render::ShellApp::tick(
            client,
            &mut mc_render::TickCtx {
                input: &mut self.input,
                settings: &mut self.settings,
                camera: &mut self.camera,
                tick: self.ticks,
            },
        );
    }

    /// Hold (or release) the Zoom mod's key; it takes effect at the end of the next frame.
    fn zoom_key(&mut self, held: bool) {
        self.input
            .on_key(winit::keyboard::KeyCode::KeyC, held, false);
    }
}

/// The smooth camera's whole state (filters, their output, the frame accumulators).
fn smoothing(client: &Client) -> String {
    format!("{:?}", client.smooth_camera)
}

/// A headless GPU, or `None` (and "skip:") without an adapter.
fn headless_gpu() -> Option<mc_render::Gpu> {
    match mc_render::Gpu::headless(64, 64, mc_render::GpuOptions::default()) {
        Ok(gpu) => Some(gpu),
        Err(error) => {
            eprintln!("skip: no GPU adapter: {error}");
            None
        }
    }
}

/// Smooth camera on, mouse flicks over frames and ticks, one more flick the tick has not yet
/// filtered: the state the tests below then switch off.
fn flick_with_smoothing(shell: &mut Shell<'_>, client: &mut Client) {
    for _ in 0..3 {
        shell.frame(client, 40.0, 0.5);
        shell.tick(client);
    }
    shell.frame(client, 40.0, 0.5);
}

/// The vanilla smooth camera setting, through the client's own tick and frame (both hooks):
/// 1.7.10 leaves the filters and the unfiltered frame deltas exactly as they were while the
/// setting is off, so the camera turns on its own when it is turned on again (java17); 1.8.9
/// clears them and starts from rest.
#[test]
fn the_1_7_10_smooth_camera_setting_keeps_its_state_while_off() {
    let Some(gpu) = headless_gpu() else {
        return;
    };
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
            return;
        };
        let v17 = version.is_1_7_10();
        let mut shell = Shell::new(&gpu, &mut client);
        assert_ne!(shell.frame(&mut client, 40.0, 0.5), 0.0, "the mouse looks");
        client.settings.smooth_camera = true;
        flick_with_smoothing(&mut shell, &mut client);
        let on = smoothing(&client);

        client.settings.smooth_camera = false;
        // Off, the delta passes through in both versions.
        assert_ne!(shell.frame(&mut client, 8.0, 0.5), 0.0, "{version}");
        assert_eq!(shell.frame(&mut client, 0.0, 0.5), 0.0, "{version}");
        // The frame step: 1.7.10 keeps the unfiltered deltas.
        assert_eq!(smoothing(&client) == on, v17, "{version}: after off frames");
        for _ in 0..3 {
            shell.tick(&mut client);
        }
        // The tick step: 1.7.10 keeps the filters.
        assert_eq!(smoothing(&client) == on, v17, "{version}: after off ticks");

        // On again, with the mouse still: the kept state turns 1.7.10's camera on its own.
        client.settings.smooth_camera = true;
        let first = shell.frame(&mut client, 0.0, 0.75);
        shell.tick(&mut client);
        let second = shell.frame(&mut client, 0.0, 0.5);
        assert_eq!(first != 0.0, v17, "{version}: {first}");
        assert_eq!(second != 0.0, v17, "{version}: {second}");
    }
}

/// Everywhere the local player of a 1.7.10 session is drawn it wears its account's own skin and
/// cape: F5, the inventory and the hand. Without them it has the default skin and no cape.
#[test]
fn a_1_7_10_player_is_drawn_with_its_own_skin_and_cape() {
    use base64::Engine as _;

    use crate::app::appearance::{cape_texture_key_for_url, skin_texture_key_for_url};
    use crate::app::own_profile_v5::OwnTextures;
    use mc_render::entity::{CapeTexture, SkinModel, SkinTexture};

    let Some(mut gpu) = headless_gpu() else {
        return;
    };
    let skin_url = "http://textures.minecraft.net/texture/drawnownskin";
    let cape_url = "http://textures.minecraft.net/texture/drawnowncape";
    let skin_key = skin_texture_key_for_url(skin_url).expect("a key");
    let cape_key = cape_texture_key_for_url(cape_url).expect("a key");
    let mut file = mc_replay::ReplayMeta::default();
    OwnTextures::record(
        &mut file,
        &base64::engine::general_purpose::STANDARD.encode(format!(
            r#"{{"textures":{{"SKIN":{{"url":"{skin_url}"}},"CAPE":{{"url":"{cape_url}"}}}}}}"#
        )),
    );
    let textures = OwnTextures::recorded(&file).expect("usable");
    for own in [true, false] {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(GameVersion::V1_7_10) else {
            return;
        };
        // Nothing is fetched: both images are there already.
        client.set_skin_downloads(false);
        client.appearance.skins.insert(
            &skin_key,
            SkinTexture {
                rgba: [255, 0, 255, 255].repeat(64 * 64).into(),
                layout: mc_render::entity::skin::SkinLayout::Modern64x64,
                model: SkinModel::Classic,
            },
        );
        client.appearance.capes.insert(
            &cape_key,
            CapeTexture {
                rgba: vec![100u8; 64 * 32 * 4],
                width: 64,
                height: 32,
            },
        );
        if own {
            let state = client.session.as_mut().expect("a session").state_mut();
            let local = state.local.uuid;
            state.players.set_own_textures(local, textures.clone());
        }
        let mut shell = Shell::new(&gpu, &mut client);

        // F5: the body's and the cape's textures reach the entity phase.
        client.third_person_view = 1;
        shell.tick(&mut client);
        shell.frame(&mut client, 0.0, 0.5);
        let entities = &client.render.as_ref().expect("installed").entities;
        let drawn =
            entities.with(|phase| (phase.has_texture(&skin_key), phase.has_texture(&cape_key)));
        assert_eq!(drawn, (own, own), "F5");

        // The inventory: its preview's skin and cape.
        client.third_person_view = 0;
        client.ui = Ui::Container(Box::new(client.new_player_inventory_screen()));
        client.tab_skin_uploads.clear();
        client.refresh_inventory_preview_skin();
        let preview = Client::ui_skin_texture_key(&skin_key);
        assert_eq!(client.tab_skin_uploads.contains_key(&preview), own, "skin");
        let (snapshot, _) = client.refresh_inventory_preview_live(&gpu, 0.5);
        assert_eq!(
            snapshot.cape_texture,
            own.then(|| Client::ui_cape_texture_key(&cape_key)),
            "cape"
        );

        // The hand, once it has come up: the empty arm in the magenta only this skin has.
        client.ui = Ui::InGame;
        for _ in 0..20 {
            shell.tick(&mut client);
        }
        shell.frame(&mut client, 0.0, 0.5);
        let Shell {
            mut phases, camera, ..
        } = shell;
        let frame = gpu.acquire().expect("an offscreen frame");
        phases.render(&gpu, frame.view(), &camera, 0.5);
        frame.present(&gpu.queue);
        let pixels = gpu.read_pixels().expect("the frame's pixels");
        let magenta = pixels
            .chunks_exact(4)
            .filter(|pixel| pixel[0] > 40 && pixel[1] < 10 && pixel[2] > 40)
            .count();
        assert_eq!(magenta > 0, own, "hand: {magenta} pixels");
    }
}

/// One script for both versions: every frame's turn and the smooth camera's state after every
/// step.
fn zoom_script(
    gpu: &mc_render::Gpu,
    version: GameVersion,
    script: impl Fn(&mut Shell<'_>, &mut Client, &mut dyn FnMut(&Client, f32)),
) -> Option<Vec<(f32, String)>> {
    let (mut client, _dir, _to_game, _to_net) = joined(version)?;
    let mut shell = Shell::new(gpu, &mut client);
    let mut trace = Vec::new();
    script(
        &mut shell,
        &mut client,
        &mut |client: &Client, turn: f32| {
            trace.push((turn, smoothing(client)));
        },
    );
    Some(trace)
}

/// The Zoom mod's "smooth camera while zoomed" is not vanilla and behaves exactly as in a 1.8.9
/// session: zoom, flick, release, zoom again (it must not turn on its own: those turns would
/// reach the server), and a zoom right after the vanilla setting was switched off.
#[test]
fn the_zoom_mods_smoothing_is_the_same_in_both_versions() {
    let Some(gpu) = headless_gpu() else {
        return;
    };
    // Zoom, flick, release, zoom again with the mouse still.
    let rezoom = |shell: &mut Shell<'_>, client: &mut Client, log: &mut dyn FnMut(&Client, f32)| {
        shell.zoom_key(true);
        let turn = shell.frame(client, 0.0, 0.5);
        log(client, turn);
        for _ in 0..3 {
            let turn = shell.frame(client, 40.0, 0.5);
            log(client, turn);
            shell.tick(client);
            log(client, 0.0);
        }
        let turn = shell.frame(client, 40.0, 0.5);
        log(client, turn);
        shell.zoom_key(false);
        for _ in 0..3 {
            let turn = shell.frame(client, 0.0, 0.5);
            log(client, turn);
            shell.tick(client);
            log(client, 0.0);
        }
        shell.zoom_key(true);
        for _ in 0..4 {
            let turn = shell.frame(client, 0.0, 0.5);
            log(client, turn);
            shell.tick(client);
            log(client, 0.0);
        }
    };
    // The vanilla setting on, a flick, the setting off, then a zoom with the mouse still.
    let after_setting =
        |shell: &mut Shell<'_>, client: &mut Client, log: &mut dyn FnMut(&Client, f32)| {
            client.settings.smooth_camera = true;
            flick_with_smoothing(shell, client);
            client.settings.smooth_camera = false;
            let turn = shell.frame(client, 0.0, 0.5);
            log(client, turn);
            shell.tick(client);
            shell.zoom_key(true);
            for _ in 0..4 {
                let turn = shell.frame(client, 0.0, 0.5);
                log(client, turn);
                shell.tick(client);
                log(client, 0.0);
            }
        };

    let Some(v17) = zoom_script(&gpu, GameVersion::V1_7_10, rezoom) else {
        return;
    };
    let v18 = zoom_script(&gpu, GameVersion::V1_8_9, rezoom).expect("the same assets");
    assert_eq!(v17, v18, "zoom, flick, release, zoom again");
    // The second zoom, the last eight steps, starts from rest: no turn without the mouse.
    assert!(v17[v17.len() - 8..].iter().all(|(turn, _)| *turn == 0.0));
    assert!(
        v17.iter().any(|(turn, _)| *turn != 0.0),
        "the flicks turned"
    );

    let v17 = zoom_script(&gpu, GameVersion::V1_7_10, after_setting).expect("assets");
    let v18 = zoom_script(&gpu, GameVersion::V1_8_9, after_setting).expect("assets");
    // The same turns all the way (none: the mouse is still); the same state from the zoom's
    // first tick on (the third step: before it, 1.7.10 still holds what the setting left).
    let turns = |trace: &[(f32, String)]| trace.iter().map(|(turn, _)| *turn).collect::<Vec<_>>();
    assert_eq!(turns(&v17), turns(&v18), "a zoom after the setting");
    assert!(turns(&v17).iter().all(|turn| *turn == 0.0));
    assert_ne!(
        v17[1], v18[1],
        "the setting's state, kept in 1.7.10 until the zoom"
    );
    assert_eq!(v17[2..], v18[2..], "from the zoom's first tick");
}

fn item(item_id: i16, count: i32) -> mc_protocol::item::ItemStack {
    mc_protocol::item::ItemStack {
        item_id,
        count,
        damage: 0,
        nbt: None,
    }
}

/// A window's contents, a slot (window -1 slot -1 is the cursor) or a window opening, as each
/// version's server sends it.
enum Window {
    Items(u8, Vec<Option<mc_protocol::item::ItemStack>>),
    Slot(i8, i16, Option<mc_protocol::item::ItemStack>),
    /// A villager's trade window (1.7.10 type 6, empty provided title, as `EntityVillager`'s
    /// unnamed `getCustomNameTag()` gives it).
    Villager(u8),
    /// A chest of `rows` rows.
    Chest(u8, u8),
    /// A crafting table.
    Workbench(u8),
}

/// Deliver `packets` in order through the session's own inbound path and apply them.
fn deliver(
    client: &mut Client,
    to_game: &Sender<ToGame>,
    version: GameVersion,
    packets: Vec<Window>,
) {
    for packet in packets {
        let message = match (version, packet) {
            (GameVersion::V1_8_9, Window::Items(window_id, items)) => {
                ToGame::Packet(S2CPlay::WindowItems(s2c47::WindowItems {
                    window_id,
                    items,
                }))
            }
            (GameVersion::V1_7_10, Window::Items(window_id, items)) => {
                ToGame::PacketV5(Box::new(S2CPlay5::WindowItems(s2c5::WindowItems {
                    window_id,
                    items,
                })))
            }
            (GameVersion::V1_8_9, Window::Slot(window_id, slot, item)) => {
                ToGame::Packet(S2CPlay::SetSlot(s2c47::SetSlot {
                    window_id,
                    slot,
                    item,
                }))
            }
            (GameVersion::V1_7_10, Window::Slot(window_id, slot, item)) => {
                ToGame::PacketV5(Box::new(S2CPlay5::SetSlot(s2c5::SetSlot {
                    window_id,
                    slot,
                    item,
                })))
            }
            (GameVersion::V1_8_9, Window::Villager(window_id)) => {
                ToGame::Packet(S2CPlay::OpenWindow(s2c47::OpenWindow {
                    window_id,
                    inventory_type: "minecraft:villager".to_owned(),
                    window_title: r#"{"translate":"entity.Villager.name"}"#.to_owned(),
                    slot_count: 3,
                    entity_id: None,
                }))
            }
            (GameVersion::V1_7_10, Window::Villager(window_id)) => {
                ToGame::PacketV5(Box::new(S2CPlay5::OpenWindow(s2c5::OpenWindow {
                    window_id,
                    inventory_type: 6,
                    title: String::new(),
                    slot_count: 3,
                    use_provided_title: true,
                    entity_id: 0,
                })))
            }
            (GameVersion::V1_8_9, Window::Chest(window_id, rows)) => {
                ToGame::Packet(S2CPlay::OpenWindow(s2c47::OpenWindow {
                    window_id,
                    inventory_type: "minecraft:chest".to_owned(),
                    window_title: r#"{"translate":"container.chest"}"#.to_owned(),
                    slot_count: rows * 9,
                    entity_id: None,
                }))
            }
            (GameVersion::V1_7_10, Window::Chest(window_id, rows)) => {
                ToGame::PacketV5(Box::new(S2CPlay5::OpenWindow(s2c5::OpenWindow {
                    window_id,
                    inventory_type: 0,
                    title: "container.chest".to_owned(),
                    slot_count: rows * 9,
                    use_provided_title: false,
                    entity_id: 0,
                })))
            }
            (GameVersion::V1_8_9, Window::Workbench(window_id)) => {
                ToGame::Packet(S2CPlay::OpenWindow(s2c47::OpenWindow {
                    window_id,
                    inventory_type: "minecraft:crafting_table".to_owned(),
                    window_title: r#"{"translate":"container.crafting"}"#.to_owned(),
                    slot_count: 0,
                    entity_id: None,
                }))
            }
            // java17 `EntityPlayerMP.displayGUIWorkbench:602`.
            (GameVersion::V1_7_10, Window::Workbench(window_id)) => {
                ToGame::PacketV5(Box::new(S2CPlay5::OpenWindow(s2c5::OpenWindow {
                    window_id,
                    inventory_type: 1,
                    title: "Crafting".to_owned(),
                    slot_count: 9,
                    use_provided_title: true,
                    entity_id: 0,
                })))
            }
        };
        to_game.try_send(message).expect("room");
    }
    client.poll_in_place();
    client.drain_v5_in_world(&mut Camera::default());
}

/// Vanilla servers fill a villager's window before they open it: `onCraftGuiOpened` sends the
/// window's S30 and the cursor's S2F before the S2D (java17 `EntityPlayerMP.displayGUIMerchant:
/// 699`, `:701`; java18 `displayVillagerTradeGui:808`, `:811`), and the client drops that S30
/// (`NetHandlerPlayClient.handleWindowItems`, java17 `:1047-1059`, java18 `:1198-1211`). The trade
/// window shows the player's items anyway, because a container's player slots are the
/// `InventoryPlayer` window 0 shows, so the first click on the emeralds carries them. The early
/// S30 holds other stacks than window 0 does (gold where the hotbar has the emeralds, wool in an
/// input), so a client that applied it would show them.
#[test]
fn a_villager_window_opened_after_its_contents_shows_the_players_items() {
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, to_game, _to_net)) = joined(version) else {
            return;
        };
        // Five emeralds in the first hotbar slot: window 0's slot 36, the trade window's 30.
        let mut inventory = vec![None; 45];
        inventory[36] = Some(item(388, 5));
        let mut trade_window = vec![None; 39];
        trade_window[0] = Some(item(35, 16));
        trade_window[30] = Some(item(266, 3));
        deliver(
            &mut client,
            &to_game,
            version,
            vec![
                Window::Items(0, inventory),
                Window::Items(4, trade_window),
                Window::Slot(-1, -1, None),
                Window::Villager(4),
            ],
        );
        let Ui::Container(screen) = &mut client.ui else {
            panic!("{version}: a trade window");
        };
        assert_eq!(screen.container.window_id, 4, "{version}");
        assert_eq!(
            screen.container.slot_stack(30),
            Some(&item(388, 5)),
            "{version}: the hotbar shows in the trade window"
        );
        assert_eq!(
            screen.container.slot_stack(0),
            None,
            "{version}: the early S30 was dropped"
        );
        let click = screen.container.click(30, 0, 0, false);
        assert_eq!(
            click.clicked_item,
            Some(item(388, 5)),
            "{version}: the pickup's C0E carries the emeralds"
        );
    }
}

/// The carried stack is `InventoryPlayer.itemStack` too, which a window -1 S2F sets whatever is
/// open (java18 `NetHandlerPlayClient.handleSetSlot:1138-1140`), so a window opens carrying what
/// window 0 carries. A vanilla server's early cursor S2F is empty there (java18
/// `EntityPlayerMP.updateCraftingInventory:873-877`; every close empties its cursor), and a
/// stack the player put down in an earlier window does not come back; a server that sends a
/// stack before the window has it shown on the new window.
#[test]
fn a_new_window_carries_the_cursor_window_zero_holds() {
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, to_game, _to_net)) = joined(version) else {
            return;
        };
        let cursor = |client: &Client| match &client.ui {
            Ui::Container(screen) => screen.container.cursor().cloned(),
            _ => panic!("{version}: a window"),
        };
        // A stack put on the cursor in a chest, put down there, and the chest closed.
        deliver(
            &mut client,
            &to_game,
            version,
            vec![
                Window::Chest(3, 3),
                Window::Items(3, vec![None; 63]),
                Window::Slot(-1, -1, Some(item(264, 2))),
            ],
        );
        if let Ui::Container(screen) = &mut client.ui {
            let _ = screen.container.click(0, 0, 0, false);
        }
        client.show_screen(None);
        // The next window opens with nothing on the cursor.
        deliver(&mut client, &to_game, version, vec![Window::Chest(6, 3)]);
        assert_eq!(cursor(&client), None, "{version}: the stack put down");
        client.show_screen(None);
        // A vanilla server's villager window: its early cursor S2F is empty.
        deliver(
            &mut client,
            &to_game,
            version,
            vec![
                Window::Items(4, vec![None; 39]),
                Window::Slot(-1, -1, None),
                Window::Villager(4),
            ],
        );
        assert_eq!(cursor(&client), None, "{version}: a vanilla server");
        client.show_screen(None);
        // A server that puts a stack on the cursor before the window.
        deliver(
            &mut client,
            &to_game,
            version,
            vec![
                Window::Items(5, vec![None; 39]),
                Window::Slot(-1, -1, Some(item(264, 2))),
                Window::Villager(5),
            ],
        );
        assert_eq!(
            cursor(&client),
            Some(item(264, 2)),
            "{version}: the server's cursor"
        );
    }
}

/// A window that opens first and is filled after (every other window: the S2D, then
/// `onCraftGuiOpened`'s S30) shows the player's items from the start, and its own S30 and S2F
/// still replace what it shows.
#[test]
fn a_windows_own_contents_still_replace_the_players_items_it_shows() {
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, to_game, _to_net)) = joined(version) else {
            return;
        };
        let mut inventory = vec![None; 45];
        inventory[36] = Some(item(388, 5));
        deliver(
            &mut client,
            &to_game,
            version,
            vec![Window::Items(0, inventory), Window::Chest(5, 3)],
        );
        // A three-row chest: 27 chest slots, then the player's 27 and the hotbar from 54.
        let shows = |client: &Client, slot: usize| match &client.ui {
            Ui::Container(screen) => screen.container.slot_stack(slot).cloned(),
            _ => panic!("{version}: a chest window"),
        };
        assert_eq!(shows(&client, 54), Some(item(388, 5)), "{version}: opened");
        let mut chest = vec![None; 63];
        chest[54] = Some(item(264, 2));
        deliver(
            &mut client,
            &to_game,
            version,
            vec![Window::Items(5, chest)],
        );
        assert_eq!(shows(&client, 54), Some(item(264, 2)), "{version}: its S30");
        deliver(
            &mut client,
            &to_game,
            version,
            vec![Window::Slot(5, 54, Some(item(266, 3)))],
        );
        assert_eq!(shows(&client, 54), Some(item(266, 3)), "{version}: its S2F");
    }
}

/// The carried stack is the player's one `InventoryPlayer.itemStack`, window 0's too, and every
/// close leaves it empty (java18 `EntityPlayerSP.closeScreenAndDropStack:336-341`, java17
/// `EntityClientPlayerMP.closeScreenNoPacket:208-212`). A cursor stack a server set in a chest,
/// which the player then put down, does not come back on the next inventory screen; nor does one
/// still carried when a server's next window replaces the chest (`Container.onContainerClosed`,
/// java18 `:516-525`, java17 `:495-504`).
#[test]
fn a_closed_windows_cursor_does_not_come_back_on_the_inventory_screen() {
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, to_game, _to_net)) = joined(version) else {
            return;
        };
        // Escape: the cursor S2F's diamonds put into the chest first.
        deliver(
            &mut client,
            &to_game,
            version,
            vec![
                Window::Chest(5, 3),
                Window::Items(5, vec![None; 63]),
                Window::Slot(-1, -1, Some(item(264, 2))),
            ],
        );
        let Ui::Container(screen) = &mut client.ui else {
            panic!("{version}: a chest");
        };
        assert_eq!(screen.container.cursor(), Some(&item(264, 2)), "{version}");
        let _ = screen.container.click(0, 0, 0, false);
        assert_eq!(screen.container.cursor(), None, "{version}: put down");
        client.show_screen(None);
        assert_eq!(
            client.player_container.cursor(),
            None,
            "{version}: window 0"
        );
        client.open_inventory();
        let Ui::Container(screen) = &client.ui else {
            panic!("{version}: the inventory");
        };
        assert_eq!(screen.container.cursor(), None, "{version}: after Escape");
        client.show_screen(None);

        // A server's next window over a chest whose cursor still holds the diamonds.
        deliver(
            &mut client,
            &to_game,
            version,
            vec![
                Window::Chest(6, 3),
                Window::Items(6, vec![None; 63]),
                Window::Slot(-1, -1, Some(item(264, 2))),
                Window::Chest(7, 3),
            ],
        );
        assert_eq!(
            client.player_container.cursor(),
            None,
            "{version}: replaced"
        );
        client.show_screen(None);
        client.open_inventory();
        let Ui::Container(screen) = &client.ui else {
            panic!("{version}: the inventory");
        };
        assert_eq!(
            screen.container.cursor(),
            None,
            "{version}: after a replacement"
        );
    }
}

/// An S34 for `map_id`, applied to the world as dispatch applies it, then to the client.
fn map_packet(client: &mut Client, map_id: i32, scale: i8) {
    let packet = s2c47::Maps {
        map_id,
        scale,
        icons: Vec::new(),
        update: None,
    };
    client
        .session
        .as_mut()
        .expect("session")
        .state_mut()
        .world
        .apply_map_packet(&packet)
        .expect("valid map snapshot");
    client.react(&ClientEvent::Maps(Box::new(packet)));
}

/// What the open window's result slot (slot 0) shows.
fn result_slot(client: &Client) -> Option<mc_protocol::item::ItemStack> {
    match &client.ui {
        Ui::Container(screen) => screen.container.slot_stack(0).cloned(),
        _ => panic!("a crafting window"),
    }
}

/// A result a server wrote into a crafting table (a plugin recipe for the grid's dirt) stays
/// through map packets for a map the player carries: vanilla's `handleMaps` touches no
/// container, and only a grid write replaces the result (java18
/// `NetHandlerPlayClient.handleMaps:1433-1439`, `InventoryCrafting:100-137`).
#[test]
fn a_servers_crafting_result_outlasts_map_packets() {
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, to_game, _to_net)) = joined(version) else {
            return;
        };
        map_packet(&mut client, 5, 2);
        // Dirt in the grid, a filled map in the hotbar (slot 37 of 46).
        let mut table = vec![None; 46];
        table[1] = Some(item(3, 1));
        let mut map = item(358, 1);
        map.damage = 5;
        table[37] = Some(map);
        deliver(
            &mut client,
            &to_game,
            version,
            vec![
                Window::Workbench(2),
                Window::Items(2, table),
                Window::Slot(2, 0, Some(item(264, 1))),
            ],
        );
        assert_eq!(
            result_slot(&client),
            Some(item(264, 1)),
            "{version}: the server's result shows"
        );
        map_packet(&mut client, 5, 3);
        assert_eq!(
            result_slot(&client),
            Some(item(264, 1)),
            "{version}: after a map packet"
        );
    }
}

/// A map whose data the world already holds makes its extension at the grid write that brings
/// it, as vanilla's recipe reads the world's `MapData` there (`RecipesMapExtending.matches`,
/// java18 `:46-47`), with no further packet.
#[test]
fn a_known_map_extends_at_the_grid_write_that_brings_it() {
    for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
        let Some((mut client, _dir, to_game, _to_net)) = joined(version) else {
            return;
        };
        map_packet(&mut client, 17, 1);
        // Paper around map 17.
        let mut table = vec![None; 46];
        for (slot, stack) in table.iter_mut().enumerate().take(10).skip(1) {
            *stack = Some(item(339, 1));
            if slot == 5 {
                let mut map = item(358, 1);
                map.damage = 17;
                *stack = Some(map);
            }
        }
        deliver(
            &mut client,
            &to_game,
            version,
            vec![Window::Workbench(2), Window::Items(2, table)],
        );
        assert_eq!(
            result_slot(&client).map(|stack| (stack.item_id, stack.damage)),
            Some((358, 17)),
            "{version}: the extended map"
        );
    }
}

/// java17 `RenderLiving.canRenderName` (`client/renderer/entity/RenderLiving.java:20-23`): a mob
/// whose CustomNameVisible byte (1.7.10's index 11) is set is labelled unpointed too
/// (`EntityLiving.getAlwaysRenderNameTagForRender`, `entity/EntityLiving.java:967-970`), with its
/// custom name or, without one, its translated entity name (`getCommandSenderName`, `:932-935`);
/// F1, invisibility and a rider still hide it. 1.8.9's rule (the control) labels a named mob
/// only under the crosshair. The mobs come through the 1.7.10 spawn packet. Needs no jar.
#[test]
fn a_1_7_10_mob_with_a_visible_name_is_labelled_unpointed() {
    use mc_protocol::v5::{MetadataEntry5, MetadataValue5};

    let mut state = crate::sync::state::ClientState::new();
    let mut events = Vec::new();
    let join = S2CPlay5::JoinGame(s2c5::JoinGame {
        entity_id: 7,
        hardcore_mode: false,
        game_mode: 0,
        dimension: 0,
        difficulty: 1,
        max_players: 20,
        level_type: "flat".to_owned(),
    });
    crate::sync::dispatch_v5::apply_v5(&mut state, join, &mut events).expect("join");
    // (id, EntityList id, flags, custom name, CustomNameVisible): zombies (54), a horse (100).
    for (id, kind, flags, name, visible) in [
        (61, 54, 0, "Jeb", 1),
        (62, 54, 0, "Jeb", 0),
        (63, 54, 0, "", 1),
        (64, 54, 0x20, "Jeb", 1),
        (65, 100, 0, "Hologram", 1),
    ] {
        let mob = S2CPlay5::SpawnMob(s2c5::SpawnMob {
            entity_id: id,
            entity_type: kind,
            x: 0,
            y: 64 * 32,
            z: 0,
            yaw: mc_protocol::Angle(0),
            pitch: mc_protocol::Angle(0),
            head_yaw: mc_protocol::Angle(0),
            velocity_x: 0,
            velocity_y: 0,
            velocity_z: 0,
            metadata: vec![
                MetadataEntry5 {
                    index: 0,
                    value: MetadataValue5::Byte(flags),
                },
                MetadataEntry5 {
                    index: 10,
                    value: MetadataValue5::String(name.to_owned()),
                },
                MetadataEntry5 {
                    index: 11,
                    value: MetadataValue5::Byte(visible),
                },
            ],
        });
        crate::sync::dispatch_v5::apply_v5(&mut state, mob, &mut events).expect("a mob");
    }
    let mut language = mc_assets::Language::new("en_US");
    language.insert("entity.Zombie.name", "Zombie");
    let label = |id: i32, pointed: bool, gui: bool, ridden: bool, always: bool| {
        let tracked = state.entities.get(id).expect("tracked");
        let world = &state.world;
        let pointed = pointed.then_some(id);
        (
            living_nameplate_label_v5(id, tracked, world, pointed, gui, ridden, &language, always),
            super::super::living_nameplate_label(
                id, tracked, world, pointed, gui, false, ridden, &language, always,
            ),
        )
    };
    // The label text ends in `getFormattedText`'s reset; "" is no label.
    let text = |name: &str| (!name.is_empty()).then(|| format!("{name}\u{a7}r"));
    // (id, pointed, GUI shown, ridden, "always show mob names", [1.7.10's, 1.8.9's label])
    let cases = [
        (61, false, true, false, false, ["Jeb", ""]),
        (61, true, true, false, false, ["Jeb", "Jeb"]),
        (62, false, true, false, false, ["", ""]),
        (62, true, true, false, false, ["Jeb", "Jeb"]),
        (62, false, true, false, true, ["Jeb", "Jeb"]),
        (63, false, true, false, false, ["Zombie", ""]),
        (63, true, true, false, false, ["Zombie", ""]),
        (64, false, true, false, false, ["", ""]),
        (61, false, false, false, false, ["", ""]),
        (61, false, true, true, false, ["", ""]),
        (65, false, true, false, false, ["Hologram", ""]),
    ];
    for (id, pointed, gui, ridden, always, [v5, v47]) in cases {
        let at = format!("mob {id}, pointed {pointed}, GUI {gui}, ridden {ridden}, {always}");
        assert_eq!(
            label(id, pointed, gui, ridden, always),
            (text(v5), text(v47)),
            "{at}"
        );
    }
}

/// java17 draws a child's label at `height + 0.5` like an adult's; java18 lowers it by half the
/// height.
#[test]
fn a_childs_label_is_not_lowered_in_1_7_10() {
    use mc_version::GameVersion;
    for child in [false, true] {
        assert!(!label_lowered(child, GameVersion::V1_7_10), "{child}");
        assert_eq!(label_lowered(child, GameVersion::V1_8_9), child);
    }
}
