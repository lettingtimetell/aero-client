//! The Voice screen through the real client: what it shows of a server's voice chat, and what
//! reaches the server from it.

use mc_protocol::Angle;
use mc_ui::screens::modmenu::voice::{
    Password, VoiceAction, VoicePage, VoicePerson, VoicePlace, VoiceSilence, VoiceTest, VoiceView,
};
use mc_ui::widget::DrawList;
use mc_voice::{GroupChange, Player, ResultCode};
use uuid::Uuid;

use super::*;

const SIZE: (u32, u32) = (1920, 1080);
/// The entity of the player with voice id 2.
const NEAR: i32 = 500;

fn player(id: u16, name: &str, state: u8) -> Player {
    Player {
        id,
        uuid: Uuid::from_u128(u128::from(id)),
        entity: if id == 2 { NEAR } else { i32::from(id) + 900 },
        name: name.to_owned(),
        state: State(state),
    }
}

impl Rig {
    /// Lay the menu out, as every frame does while it is up.
    fn menu(&mut self) {
        let mut list = DrawList::new();
        let glass = self
            .client
            .layout_mod_menu(SIZE, &mut list, Instant::now() + NEWS);
        assert!(glass.is_some(), "the menu is up");
    }

    /// Open the menu on `page` of the Voice screen.
    fn open(&mut self, page: VoicePage) {
        self.client.open_mod_menu(Instant::now());
        self.page(page);
    }

    fn page(&mut self, page: VoicePage) {
        let Ui::ModMenu(menu) = &mut self.client.ui else {
            panic!("the menu is up");
        };
        menu.open_voice(page);
        self.menu();
    }

    fn view(&self) -> &VoiceView {
        self.client.voice.menu_view()
    }

    fn person(&self, name: &str) -> &VoicePerson {
        let mut people = self.view().people.iter();
        people.find(|person| person.name == name).expect(name)
    }

    /// Do what the player asked for, and return what the server hears of it.
    fn asks(&mut self, action: VoiceAction) -> Vec<ClientMessage> {
        self.client.voice_do(action);
        let sent: Vec<ToNet> = std::iter::from_fn(|| self.to_net.try_recv().ok()).collect();
        said(&sent)
    }

    /// The server's answer to the last request.
    fn answers(&mut self, request: u16, code: ResultCode, text: &str) {
        self.server(&ServerMessage::Result {
            request,
            code,
            text: text.to_owned(),
        });
        self.tick();
        self.menu();
    }

    /// The player with voice id 2 stands `z` blocks in front of the player.
    fn spawn_near(&mut self, z: i32) {
        let uuid = Uuid::from_u128(2);
        let name = "Robin".to_owned();
        let (x, y, z) = (16, 64 * 32, z * 32 + 16);
        let (yaw, pitch) = (Angle(0), Angle(0));
        if self.is_old() {
            self.feed(ToGame::PacketV5(Box::new(S2CPlay5::SpawnPlayer(
                s2c5::SpawnPlayer {
                    entity_id: NEAR,
                    uuid,
                    name,
                    properties: Vec::new(),
                    x,
                    y,
                    z,
                    yaw,
                    pitch,
                    current_item: 0,
                    metadata: Vec::new(),
                },
            ))));
        } else {
            let entry = s2c47::AddPlayerEntry {
                uuid,
                username: name,
                properties: Vec::new(),
                game_mode: s2c47::GameMode::Survival,
                ping: 0,
                display_name: None,
            };
            let list = s2c47::PlayerListItem::AddPlayer(vec![entry]);
            self.feed(ToGame::Packet(S2CPlay::PlayerListItem(list)));
            self.feed(ToGame::Packet(S2CPlay::SpawnPlayer(s2c47::SpawnPlayer {
                entity_id: NEAR,
                player_uuid: uuid,
                x,
                y,
                z,
                yaw,
                pitch,
                current_item: 0,
                metadata: Vec::new(),
            })));
        }
        self.tick();
        // The ears are where the frame's camera is.
        self.camera.pos = mc_math::DVec3::new(0.5, 65.6, 0.5);
        self.client.voice_listener_frame(&self.camera);
    }
}

/// The question comes with the first way to talk that the player chooses, and answers count at
/// once. Who only listens is not asked.
#[test]
fn the_question_is_asked_before_the_first_word() {
    let Some(mut rig) = Rig::new(GameVersion::V1_8_9) else {
        return;
    };
    rig.plugin(REGISTER, ANNOUNCEMENT);
    rig.tick();
    rig.client.open_mod_menu(Instant::now());
    rig.menu();
    assert!(!rig.view().ask);
    rig.client.mods.settings.set_enabled(options::ID, true);
    rig.menu();
    assert!(!rig.view().ask && rig.view().on, "they only listen");
    rig.talk_with(options::PUSH_TO_TALK);
    rig.menu();
    assert!(rig.view().ask && rig.view().on);
    assert_eq!(
        rig.view().heard_while,
        "You are heard only while you hold V."
    );
    rig.set_key(options::KEY_TALK, 0);
    rig.menu();
    assert!(!rig.view().heard_while.contains("V"));
    rig.set_key(options::KEY_TALK, options::DEFAULT_KEY_TALK);
    rig.talk_with(options::TOGGLE_KEY);
    rig.menu();
    assert_eq!(
        rig.view().heard_while,
        "You are heard after you press V, until you press it again."
    );
    rig.talk_with(options::VOICE_ACTIVATION);
    rig.menu();
    assert_eq!(rig.view().heard_while, "You are heard whenever you speak.");
    assert!(rig.client.voice.only_listens(), "nobody hears them yet");

    // No: they stay muted, and still hear the others.
    rig.asks(VoiceAction::Refuse);
    assert_eq!(rig.talks_with(), options::MUTED);
    assert!(!rig.client.voice.kept.agreed());
    rig.menu();
    assert!(!rig.view().ask && rig.view().on);
    rig.asks(VoiceAction::Mute(false));
    rig.menu();
    assert!(rig.view().ask, "asked again");
    assert_eq!(rig.talks_with(), options::PUSH_TO_TALK);
    rig.asks(VoiceAction::Agree);
    rig.menu();
    assert!(rig.view().on && !rig.view().ask);
    assert!(!rig.client.voice.only_listens());
}

/// The list of devices in the mod's settings looks for them when it opens, also with the mod off.
#[test]
fn a_list_of_devices_in_the_settings_is_filled() {
    let Some(mut rig) = Rig::new(GameVersion::V1_8_9) else {
        return;
    };
    rig.client.open_mod_menu(Instant::now());
    let index = |rig: &Rig, option: &str| {
        let settings = &rig.client.mods.settings;
        let m = settings.index_of(options::ID).expect("in the catalog");
        (
            m,
            settings.catalog()[m]
                .option_index(option)
                .expect("a setting"),
        )
    };
    let (m, o) = index(&rig, options::INPUT_DEVICE);
    rig.menu();
    assert!(!rig.client.voice_screen_tick());
    let Ui::ModMenu(menu) = &mut rig.client.ui else {
        panic!("the menu is open");
    };
    menu.open_device_list(m, o);
    assert!(menu.wants_devices() && menu.wants_voice());
    assert!(rig.client.voice_screen_tick(), "the mod is off");
    rig.menu();
    assert!(rig.client.voice.screen.devices);
}

/// Everybody in the voice chat with where they are and why they are silent, then whoever has a
/// volume of their own.
#[test]
fn the_people_page_lists_who_is_there() {
    for version in BOTH {
        let Some(mut rig) = Rig::connected(version) else {
            return;
        };
        let alex = Uuid::from_u128(77);
        rig.client.voice.kept.set_person(alex, "Alex", 40, true);
        let kim = Uuid::from_u128(3);
        rig.client
            .voice
            .kept
            .set_person(kim, "Old name", 150, false);
        rig.server(&ServerMessage::Players(ListChange::Replace(vec![
            player(2, "Robin", State::MUTED),
            player(3, "Kim", State::MUTED | State::DEAFENED),
            player(4, "sasha", State::SERVER_MUTED | State::MUTED),
            player(5, "Noa", 0),
        ])));
        let mut with_kim = group(4, false, true);
        (with_kim.members, with_kim.count) = (vec![1, 3], 2);
        rig.server(&ServerMessage::Groups(ListChange::Replace(vec![with_kim])));
        rig.spawn_near(20);
        rig.open(VoicePage::People);
        let listed: Vec<(&str, VoicePlace, u32, bool)> = rig
            .view()
            .people
            .iter()
            .map(|p| (p.name.as_str(), p.place, p.percent, p.muted))
            .collect();
        assert_eq!(
            listed,
            [
                ("Robin", VoicePlace::Near, 100, false),
                ("Kim", VoicePlace::Group, 150, false),
                ("Noa", VoicePlace::Here, 100, false),
                ("sasha", VoicePlace::Here, 100, false),
                ("Alex", VoicePlace::Away, 40, true),
            ],
            "{version:?}"
        );
        assert_eq!(rig.person("Robin").silence, VoiceSilence::Microphone);
        assert_eq!(rig.person("Kim").silence, VoiceSilence::Everyone);
        assert_eq!(rig.person("sasha").silence, VoiceSilence::Server);
        assert_eq!(rig.person("Noa").silence, VoiceSilence::None);
        // The name was a new one, for the next time.
        let known = rig.client.voice.kept.people();
        assert!(known.iter().any(|p| p.account == kim && p.name == "Kim"));
        // The nearby voice switched off by the server: nobody is near in its sense.
        let mut rules = everything();
        rules.flags &= !Rules::NEARBY;
        rig.server(&ServerMessage::Rules(rules));
        rig.tick();
        rig.menu();
        assert_eq!(rig.person("Robin").place, VoicePlace::Here);
    }
}

/// A slider passes 100% on its way. Whoever is there for a moment must not leave the page.
#[test]
fn somebody_back_at_100_percent_stays_until_the_page_closes() {
    let Some(mut rig) = Rig::connected(GameVersion::V1_8_9) else {
        return;
    };
    let alex = Uuid::from_u128(77);
    rig.client.voice.kept.set_person(alex, "Alex", 40, false);
    rig.open(VoicePage::People);
    let person = |percent, muted| VoiceAction::Person {
        account: 77,
        percent,
        muted,
    };
    for percent in [90, 100, 130, 100] {
        assert_eq!(rig.asks(person(percent, false)), [], "stays here");
        rig.menu();
        assert_eq!(rig.person("Alex").percent, percent);
    }
    assert!(rig.client.voice.kept.people().is_empty());
    rig.page(VoicePage::Groups);
    rig.page(VoicePage::People);
    assert!(rig.view().people.is_empty(), "forgotten");
}

#[test]
fn the_groups_page_shows_what_the_player_may_do() {
    let Some(mut rig) = Rig::connected(GameVersion::V1_8_9) else {
        return;
    };
    let mut own = group(4, false, true);
    (own.owner, own.count, own.members) = (1, 3, vec![1, 5, 3]);
    let open = Group {
        id: 9,
        name: "Arena".to_owned(),
        flags: Group::OPEN | Group::PASSWORD | Group::CLOSED_CIRCLE,
        owner: 0,
        count: 7,
        members: Vec::new(),
    };
    let groups = vec![group(3, true, false), own, open];
    let players = vec![player(3, "Kim", 0), player(5, "Alex", 0)];
    rig.server(&ServerMessage::Players(ListChange::Replace(players)));
    rig.server(&ServerMessage::Groups(ListChange::Replace(groups)));
    rig.tick();
    rig.open(VoicePage::Groups);
    let names: Vec<&str> = rig.view().groups.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(names, ["Arena", "Group 3", "Group 4"]);
    let [arena, by_server, own] = &rig.view().groups[..] else {
        unreachable!();
    };
    assert!(arena.open && arena.password && arena.closed_circle && !arena.member);
    assert_eq!(arena.count, 7);
    assert!(by_server.by_server && by_server.member && !by_server.may_talk && !by_server.own);
    assert!(own.own && own.may_talk && own.may_leave && own.talk);
    let others = [(5, "Alex".to_owned(), false), (3, "Kim".to_owned(), false)];
    assert_eq!(own.members, others, "the others, by name");
    let may = rig.view().may;
    assert!(may.nearby && may.groups && may.create && may.closed_circles);

    // A group's volume is this session's. The server never hears of it.
    assert_eq!(rig.asks(VoiceAction::GroupVolume(4, 150)), []);
    rig.menu();
    assert_eq!(rig.view().groups[2].percent, 150);
    rig.asks(VoiceAction::TalkTo(3));
    rig.menu();
    assert!(
        rig.view().groups[2].talk,
        "nobody talks where they only listen"
    );
}

/// Every wish becomes one message, and the answer is said in the server's words or in ours.
#[test]
fn what_the_player_asks_for_reaches_the_server_and_is_answered() {
    let Some(mut rig) = Rig::connected(GameVersion::V1_8_9) else {
        return;
    };
    let mut own = group(4, false, true);
    own.owner = 1;
    rig.server(&ServerMessage::Groups(ListChange::Replace(vec![own])));
    rig.tick();
    rig.open(VoicePage::Groups);
    let secret = || Password("moon".to_owned());
    let make = rig.asks(VoiceAction::Make {
        name: "Builders".to_owned(),
        open: true,
        password: secret(),
        closed_circle: true,
    });
    let everything = GroupOptions {
        open: true,
        password: true,
        closed_circle: true,
    };
    let [ClientMessage::GroupCreate {
        request,
        name,
        options,
        password,
    }] = &make[..]
    else {
        panic!("one request for a group");
    };
    assert_eq!((name.as_str(), *options), ("Builders", everything));
    assert!(password == "moon");
    let before = rig.view().answers;
    rig.answers(*request, ResultCode::BadName, "Another group has this name");
    assert_eq!(rig.view().answer, "Another group has this name");
    assert!(!rig.view().answer_good);
    assert_eq!(rig.view().answers, before + 1);

    let join = rig.asks(VoiceAction::Join(9, secret()));
    let [ClientMessage::GroupJoin {
        request, group: 9, ..
    }] = &join[..]
    else {
        panic!("one request to join");
    };
    assert_eq!(rig.view().answer, "", "the old answer is gone");
    rig.answers(*request, ResultCode::WrongPassword, "");
    assert_eq!(rig.view().answer, "Wrong password");

    let invite = rig.asks(VoiceAction::Invite(4, 6));
    let [ClientMessage::GroupInvite {
        request,
        group: 4,
        player: 6,
    }] = &invite[..]
    else {
        panic!("one invitation");
    };
    rig.answers(*request, ResultCode::Done, "");
    assert_eq!(rig.view().answer, "Invitation sent");
    assert!(rig.view().answer_good);

    // A change sends the name only when it is another one.
    let change = |name: &str| VoiceAction::Change {
        group: 4,
        name: name.to_owned(),
        open: true,
        password: Password::default(),
        with_password: true,
        closed_circle: false,
    };
    let changed = |sent: Vec<ClientMessage>| -> Option<GroupChange> {
        match sent.into_iter().next()? {
            ClientMessage::GroupEdit { change, .. } => Some(change),
            _ => None,
        }
    };
    let kept_password = GroupOptions {
        closed_circle: false,
        ..everything
    };
    let same_name = changed(rig.asks(change("Group 4"))).expect("a change");
    assert_eq!(same_name.name, None);
    assert_eq!(same_name.options, Some((kept_password, String::new())));
    let renamed = changed(rig.asks(change("Miners"))).expect("a change");
    assert_eq!(renamed.name.as_deref(), Some("Miners"));
    let handed_over = changed(rig.asks(VoiceAction::HandOver(4, 6))).expect("a change");
    assert_eq!(
        handed_over,
        GroupChange {
            owner: Some(6),
            ..GroupChange::default()
        }
    );
    assert!(matches!(
        rig.asks(VoiceAction::TakeOut(4, 6))[..],
        [ClientMessage::GroupKick {
            group: 4,
            player: 6,
            ..
        }]
    ));
    assert!(matches!(
        rig.asks(VoiceAction::Leave(4))[..],
        [ClientMessage::GroupLeave { group: 4, .. }]
    ));
}

/// What can't even be asked for says why, and the server hears nothing.
#[test]
fn a_wish_the_rules_forbid_is_not_sent() {
    let Some(mut rig) = Rig::connected(GameVersion::V1_7_10) else {
        return;
    };
    let mut rules = everything();
    rules.flags &= !Rules::MAY_CREATE;
    rig.server(&ServerMessage::Rules(rules));
    rig.tick();
    rig.open(VoicePage::Groups);
    let before = rig.view().answers;
    let make = VoiceAction::Make {
        name: "Builders".to_owned(),
        open: false,
        password: Password::default(),
        closed_circle: false,
    };
    assert_eq!(rig.asks(make), []);
    rig.menu();
    assert_eq!(rig.view().answer, "You can't do that here");
    assert_eq!(
        (rig.view().answer_good, rig.view().answers),
        (false, before + 1)
    );
}

#[test]
fn an_invitation_shows_and_is_answered() {
    let Some(mut rig) = Rig::connected(GameVersion::V1_8_9) else {
        return;
    };
    rig.server(&ServerMessage::Invited {
        group: 12,
        group_name: "Miners".to_owned(),
        inviter: 6,
        inviter_name: "Sasha".to_owned(),
    });
    rig.tick();
    rig.open(VoicePage::Groups);
    let [invitation] = &rig.view().invitations[..] else {
        panic!("one invitation");
    };
    assert_eq!((invitation.group, invitation.name.as_str()), (12, "Miners"));
    assert_eq!(invitation.inviter, "Sasha");
    assert!(matches!(
        rig.asks(VoiceAction::Answer(12, true))[..],
        [ClientMessage::GroupAnswer {
            group: 12,
            accept: true,
            ..
        }]
    ));
    rig.menu();
    assert!(rig.view().invitations.is_empty(), "answered");
}

/// The key opens the screen in the game and closes it again. While the player types it is text.
#[test]
fn the_key_opens_the_screen_and_closes_it() {
    const K: i32 = 37;
    for version in BOTH {
        let Some(mut rig) = Rig::connected(version) else {
            return;
        };
        rig.set_key(options::KEY_SCREEN, K);
        rig.tick();
        rig.press(KeyCode::KeyK);
        rig.menu();
        let page = |rig: &Rig| match &rig.client.ui {
            Ui::ModMenu(menu) => menu.voice_page(),
            _ => None,
        };
        assert_eq!(page(&rig), Some(VoicePage::People), "{version:?}");
        // Push to talk goes on there.
        rig.key(KeyCode::KeyV, true);
        rig.tick();
        assert!(rig.client.voice.said.pressed, "{version:?}");
        rig.key(KeyCode::KeyV, false);
        rig.press(KeyCode::KeyK);
        assert!(matches!(rig.client.ui, Ui::InGame), "{version:?}");
        rig.client.open_chat("");
        rig.press(KeyCode::KeyK);
        assert!(!matches!(rig.client.ui, Ui::ModMenu(_)), "{version:?}");
    }
}

/// A shared setup can switch the mod on for somebody who never agreed to be heard. The key opens
/// the screen for them too: that is where the question is.
#[test]
fn the_key_leads_to_the_question() {
    const K: i32 = 37;
    let Some(mut rig) = Rig::new(GameVersion::V1_8_9) else {
        return;
    };
    let opened = |rig: &mut Rig| {
        rig.tick();
        rig.press(KeyCode::KeyK);
        let Ui::ModMenu(menu) = &rig.client.ui else {
            return false;
        };
        assert_eq!(menu.voice_page(), Some(VoicePage::People));
        rig.menu();
        true
    };
    rig.set_key(options::KEY_SCREEN, K);
    assert!(!opened(&mut rig), "the mod is off");
    rig.client.mods.settings.set_enabled(options::ID, true);
    rig.talk_with(options::PUSH_TO_TALK);
    assert!(opened(&mut rig));
    assert!(rig.view().ask);
    assert!(rig.client.voice.only_listens());
    // Nothing is said meanwhile, and the key is no answer.
    rig.key(KeyCode::KeyV, true);
    rig.press(KeyCode::KeyK);
    assert!(!rig.client.voice.said.pressed);
    assert!(rig.client.voice.must_ask() && rig.client.voice.only_listens());
    assert!(matches!(rig.client.ui, Ui::ModMenu(_)));
}

/// The test ends with its page: nothing keeps the microphone open that the player can't see.
#[test]
fn the_microphone_test_ends_with_its_page() {
    let Some(mut rig) = Rig::new(GameVersion::V1_8_9) else {
        return;
    };
    // Without the mod, too: the test is there to try a microphone.
    let testing = |rig: &Rig| rig.view().microphone.test;
    for leave in [0, 1, 2] {
        rig.open(VoicePage::Microphone);
        rig.asks(VoiceAction::Test(VoiceTest::Level));
        rig.tick();
        rig.menu();
        assert_eq!(testing(&rig), VoiceTest::Level);
        match leave {
            0 => rig.page(VoicePage::Sound),
            1 => rig.client.close_mod_menu(Instant::now()),
            _ => rig.client.voice_disconnect(),
        }
        if leave == 2 {
            // Leaving the server alone does not end it, leaving the screen does.
            rig.tick();
            assert_eq!(testing(&rig), VoiceTest::Level);
            rig.client.close_mod_menu(Instant::now());
        }
        rig.tick();
        assert_eq!(testing(&rig), VoiceTest::Off, "{leave}");
        rig.client.ui = Ui::InGame;
    }
}

/// On the title screen the page says so, and its devices are there.
#[test]
fn the_screen_says_how_the_voice_chat_stands() {
    let Some(mut rig) = Rig::new(GameVersion::V1_8_9) else {
        return;
    };
    rig.switch(true);
    rig.open(VoicePage::People);
    assert_eq!(rig.view().status, "This server has no voice chat");
    rig.plugin(REGISTER, ANNOUNCEMENT);
    rig.tick();
    rig.menu();
    assert_eq!(rig.view().status, "Connecting");
    rig.server(&welcome());
    rig.tick();
    rig.menu();
    assert!(rig.view().connected);
    let muted = Rules {
        flags: Rules::GROUPS,
        notice: "You are muted: spam".to_owned(),
        ..everything()
    };
    rig.server(&ServerMessage::Rules(muted));
    rig.tick();
    rig.menu();
    assert_eq!(rig.view().silenced, "You are muted: spam");
    rig.asks(VoiceAction::MuteEveryone(true));
    rig.menu();
    assert!(rig.view().deafened && !rig.view().muted);
    rig.asks(VoiceAction::Mute(false));
    rig.menu();
    assert!(!rig.view().deafened && !rig.view().muted);
    rig.client.session = None;
    rig.client.voice_disconnect();
    rig.menu();
    assert_eq!(rig.view().status, "You are not on a server");
    assert!(!rig.view().connected && rig.view().silenced.is_empty());
}
