//! The Voice screen (`mc_ui::screens::modmenu::voice`), the client half: what it shows, and what
//! the player asks for there.
//!
//! The screen is part of the mod menu and knows only plain data. While the menu is up,
//! [`Client::voice_menu_frame`] takes what the player asked for since the last frame and fills in
//! what the next one shows. The microphone test runs only as long as its page is up.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use mc_mods::mods::aero_voice as options;
use mc_mods::ModEvent;
use mc_ui::screens::modmenu::key_name;
use mc_ui::screens::modmenu::voice::{
    VoiceAction, VoiceGroup, VoiceInput, VoiceInvitation, VoiceMay, VoicePage, VoicePerson,
    VoicePlace, VoiceSilence, VoiceTest, VoiceView,
};
use mc_voice::{
    Group, GroupChange, GroupOptions, MicrophoneTest, Player, RequestError, RequestId, ResultCode,
    State, VoiceChat,
};
use uuid::Uuid;

use super::super::super::{tracked_eye_position, Client, Ui};
use super::talk::TalkWith;
use super::{words, VoiceState};

/// How long the screen says what came of a request.
const ANSWER: Duration = Duration::from_secs(8);
/// Somebody listed as near stays it until they are this many blocks out of range: the list must
/// not jump under the pointer.
const STAYS_NEAR: f64 = 4.0;

/// What the Voice screen needs between frames.
#[derive(Debug, Default)]
pub(super) struct Screen {
    /// What it shows.
    pub(super) view: VoiceView,
    /// The page at the last look.
    page: Option<VoicePage>,
    /// A list of devices was open in the mod's settings.
    pub(super) devices: bool,
    /// Everybody whose volume the player changed since the page opened. They stay on it when
    /// they are back at 100%, which a slider passes on its way.
    changed: Vec<(Uuid, String)>,
    /// The groups' volumes in percent, for this session.
    volumes: HashMap<u16, u32>,
    /// What the player asked the server for and what to say when it is done, until the answer.
    asked: Vec<(RequestId, &'static str)>,
    /// What came of the last one, and when.
    answered: Option<Instant>,
}

impl Screen {
    /// A new session: numbers of groups and requests start over.
    pub(super) fn new_session(&mut self) {
        self.volumes.clear();
        self.asked.clear();
    }

    /// The server answered a request.
    pub(super) fn result(&mut self, request: RequestId, code: ResultCode, text: &str) {
        let Some(at) = self.asked.iter().position(|(asked, _)| *asked == request) else {
            return;
        };
        let (_, done) = self.asked.swap_remove(at);
        let good = code == ResultCode::Done;
        let words = match (text.is_empty(), good) {
            (false, _) => text,
            (true, true) => done,
            (true, false) => words::did_not_work(code),
        };
        self.say(words, good);
    }

    fn say(&mut self, words: &str, good: bool) {
        self.view.answer.clear();
        self.view.answer.push_str(words);
        self.view.answer_good = good;
        self.view.answers = self.view.answers.wrapping_add(1);
        self.answered = Some(Instant::now());
    }

    /// Something was asked for: `done` is said when it is done.
    fn asked(&mut self, request: Result<RequestId, RequestError>, done: &'static str) {
        match request {
            Ok(request) => {
                self.view.answer.clear();
                self.asked.push((request, done));
            }
            Err(error) => self.say(words::can_not(error), false),
        }
    }

    fn forget_old_answer(&mut self) {
        if self.answered.is_some_and(|at| at.elapsed() >= ANSWER) {
            self.answered = None;
            self.view.answer.clear();
        }
    }
}

/// Names in the order people look for them.
fn by_name(a: &str, b: &str) -> std::cmp::Ordering {
    let lower = |name: &str| name.to_lowercase();
    lower(a).cmp(&lower(b)).then_with(|| a.cmp(b))
}

fn silence(state: State) -> VoiceSilence {
    if state.has(State::SERVER_MUTED) {
        VoiceSilence::Server
    } else if state.has(State::DEAFENED) {
        VoiceSilence::Everyone
    } else if state.has(State::MUTED) {
        VoiceSilence::Microphone
    } else {
        VoiceSilence::None
    }
}

/// How loud `id` talks now, if they do: near and in a group they may be heard twice.
fn level(chat: &VoiceChat, id: u16) -> Option<f32> {
    let heard = chat.talking().iter().filter(|talking| talking.id == id);
    heard.map(|talking| talking.level).reduce(f32::max)
}

impl VoiceState {
    /// The People page: everybody in the voice chat, and whoever has a volume of their own.
    /// `distance` is how far away an entity is, `None` for one that is not here.
    fn fill_people(&mut self, distance: impl Fn(i32) -> Option<f64>) {
        let VoiceState {
            chat, kept, screen, ..
        } = self;
        let before = std::mem::take(&mut screen.view.people);
        let was_near = |account: u128| {
            let is_it = |person: &&VoicePerson| person.account == account;
            before.iter().find(is_it).map(|person| person.place) == Some(VoicePlace::Near)
        };
        let rules = chat.rules();
        let people = &mut screen.view.people;
        for player in chat.players() {
            let account = player.uuid.as_u128();
            let reach = f64::from(rules.range) + if was_near(account) { STAYS_NEAR } else { 0.0 };
            let near = rules.nearby() && distance(player.entity).is_some_and(|far| far <= reach);
            let place = if near {
                VoicePlace::Near
            } else if shares_a_group(chat, player) {
                VoicePlace::Group
            } else {
                VoicePlace::Here
            };
            kept.note_name(player.uuid, &player.name);
            let (percent, muted) = kept.person(player.uuid);
            people.push(VoicePerson {
                account,
                id: Some(player.id),
                name: player.name.clone(),
                place,
                percent: u32::from(percent),
                muted,
                silence: silence(player.state),
                level: level(chat, player.id),
            });
        }
        let known = kept
            .people()
            .iter()
            .map(|known| (known.account, &known.name));
        let changed = screen
            .changed
            .iter()
            .map(|(account, name)| (*account, name));
        for (account, name) in known.chain(changed) {
            let (percent, muted) = kept.person(account);
            let account = account.as_u128();
            if people.iter().any(|person| person.account == account) {
                continue;
            }
            people.push(VoicePerson {
                account,
                id: None,
                name: if name.is_empty() {
                    words::NAMELESS.to_owned()
                } else {
                    name.clone()
                },
                place: VoicePlace::Away,
                percent: u32::from(percent),
                muted,
                silence: VoiceSilence::None,
                level: None,
            });
        }
        people.sort_by(|a, b| {
            let place = a.place.cmp(&b.place);
            place.then_with(|| by_name(&a.name, &b.name))
        });
    }

    /// The Groups page.
    fn fill_groups(&mut self) {
        let VoiceState {
            chat,
            group: choice,
            screen,
            ..
        } = self;
        let own_id = chat.own_id();
        let of = |group: &Group| VoiceGroup {
            id: group.id,
            name: group.name.clone(),
            member: group.is_member(),
            by_server: group.by_server(),
            open: group.is_open(),
            password: group.has_password(),
            closed_circle: group.is_closed_circle(),
            may_talk: group.may_talk(),
            may_leave: group.may_leave(),
            own: group.owner != 0 && group.owner == own_id,
            count: usize::from(group.count),
            members: group
                .members
                .iter()
                .filter(|id| **id != own_id)
                .filter_map(|id| {
                    let player = chat.player(*id)?;
                    Some((*id, player.name.clone(), *id == group.owner))
                })
                .collect(),
            percent: screen.volumes.get(&group.id).copied().unwrap_or(100),
            talk: choice.chosen() == Some(group.id),
        };
        let mut groups: Vec<VoiceGroup> = chat.groups().map(of).collect();
        for group in &mut groups {
            group.members.sort_by(|a, b| by_name(&a.1, &b.1));
        }
        groups.sort_by(|a, b| by_name(&a.name, &b.name).then_with(|| a.id.cmp(&b.id)));
        screen.view.groups = groups;
    }

    /// What every view of the menu may show: the question, and that an invitation waits.
    fn fill_basics(&mut self) {
        let ask = self.must_ask();
        let view = &mut self.screen.view;
        view.ask = ask;
        view.on = self.setup.voice.enabled;
        view.heard_while = if view.ask {
            let key = self.setup.keys[0].to_lwjgl();
            heard_while(self.setup.talk_with, key)
        } else {
            String::new()
        };
        view.invitations.clear();
        let invitations = self.chat.invitations().iter();
        view.invitations
            .extend(invitations.map(|invitation| VoiceInvitation {
                group: invitation.group,
                name: invitation.group_name.clone(),
                inviter: invitation.inviter_name.clone(),
            }));
    }

    /// How everything stands, for the screen's first window and its pages.
    fn fill_state(&mut self, on_a_server: bool) {
        let connected = self.is_connected();
        let no_way = self.no_way();
        let chat = &self.chat;
        let rules = chat.rules();
        let view = &mut self.screen.view;
        view.connected = connected;
        view.status.clear();
        view.status.push_str(if !on_a_server && view.on {
            words::NO_SERVER
        } else if no_way {
            words::NO_WAY
        } else {
            words::status(chat.status())
        });
        view.help.clear();
        view.help.push_str(words::help(chat.status()));
        view.muted = chat.is_muted();
        view.deafened = chat.is_deafened();
        view.silenced.clear();
        if connected && !rules.may_speak() {
            view.silenced.push_str(words::may_not_speak(rules));
        }
        view.may = VoiceMay {
            nearby: rules.nearby(),
            groups: rules.groups(),
            create: rules.may_create_groups(),
            closed_circles: rules.may_create_closed_circles(),
        };
        let reading = chat.microphone();
        view.microphone = VoiceInput {
            open: reading.device.is_open(),
            level: mc_voice::meter(reading.level_db),
            sending: reading.sending,
            trouble: words::microphone_trouble(&reading.device)
                .unwrap_or_default()
                .to_owned(),
            test: view.microphone.test,
        };
        let names = chat.device_names();
        view.inputs.clone_from(&names.inputs);
        view.outputs.clone_from(&names.outputs);
        view.output_trouble.clear();
        view.output_trouble
            .push_str(words::output_trouble(chat.output()).unwrap_or_default());
    }

    /// Start or stop the microphone test.
    fn test_microphone(&mut self, test: VoiceTest) {
        self.screen.view.microphone.test = test;
        self.chat.set_microphone_test(match test {
            VoiceTest::Off => MicrophoneTest::Off,
            VoiceTest::Level => MicrophoneTest::Level,
            VoiceTest::Hear => MicrophoneTest::Hear,
        });
    }
}

/// `player` is in one of the player's groups.
fn shares_a_group(chat: &VoiceChat, player: &Player) -> bool {
    chat.groups()
        .any(|group| group.is_member() && group.members.contains(&player.id))
}

/// When the player is heard, for the question before their first word.
fn heard_while(talk_with: TalkWith, key: i32) -> String {
    let key = match key {
        0 => "the key you choose for it".to_owned(),
        key => key_name(key),
    };
    match talk_with {
        TalkWith::Voice => "You are heard whenever you speak.".to_owned(),
        TalkWith::Key => format!("You are heard only while you hold {key}."),
        TalkWith::Toggle => {
            format!("You are heard after you press {key}, until you press it again.")
        }
        TalkWith::Nothing => String::new(),
    }
}

impl Client {
    /// Do what the player asked for on the Voice screen, and fill in what it shows next.
    pub(super) fn voice_fill_the_screen(&mut self) {
        let menu = match &mut self.ui {
            Ui::ModMenu(menu) => Some(menu),
            _ => self.mods.closing_menu.as_mut(),
        };
        let Some(menu) = menu else {
            return;
        };
        let actions = menu.take_voice_actions();
        let wanted = menu.wants_voice();
        let page = menu.voice_page();
        let devices = menu.wants_devices();
        for action in actions {
            self.voice_do(action);
        }
        self.voice_sync();
        let on_a_server = self.voice_may_talk_to_the_server();
        let voice = &mut self.voice;
        voice.fill_basics();
        voice.screen.forget_old_answer();
        if std::mem::replace(&mut voice.screen.page, page) != page {
            voice.screen.changed.clear();
            if matches!(page, Some(VoicePage::Sound | VoicePage::Microphone)) {
                // Something may have been plugged in since the last look.
                voice.chat.refresh_devices();
            }
        }
        if devices && !std::mem::replace(&mut voice.screen.devices, devices) {
            voice.chat.refresh_devices();
        }
        voice.screen.devices = devices;
        if !wanted {
            return;
        }
        voice.fill_state(on_a_server);
        let ears = voice.ears.position;
        let session = self.session.as_ref();
        voice.fill_people(|entity| {
            let session = session?;
            let tracked = session.state().entities.get(entity)?;
            tracked.player_username()?;
            let head = tracked_eye_position(session.world(), tracked)?;
            let (x, y, z) = (head.x - ears[0], head.y - ears[1], head.z - ears[2]);
            Some((x * x + y * y + z * z).sqrt())
        });
        voice.fill_groups();
    }

    /// Once a tick: whether the menu needs the voice chat to go on although the mod is off, for
    /// its devices and the microphone test. The test ends with its page.
    pub(super) fn voice_screen_tick(&mut self) -> bool {
        let (page, devices) = match &self.ui {
            Ui::ModMenu(menu) => (menu.voice_page(), menu.wants_devices()),
            _ => (None, false),
        };
        let testing = self.voice.screen.view.microphone.test != VoiceTest::Off;
        if testing && page != Some(VoicePage::Microphone) {
            self.voice.test_microphone(VoiceTest::Off);
            return true;
        }
        devices || matches!(page, Some(VoicePage::Sound | VoicePage::Microphone))
    }

    /// The button in the mod's settings that opens the screen.
    pub(super) fn voice_menu_button(&mut self) {
        let pressed = self.mods.events_for(options::ID).any(|event| {
            matches!(event, ModEvent::Button { option_id, .. } if *option_id == options::OPEN_SCREEN)
        });
        if let (true, Ui::ModMenu(menu)) = (pressed, &mut self.ui) {
            menu.open_voice(VoicePage::People);
        }
    }

    /// The screen's key: in the game it opens the screen, on the screen it closes it.
    pub(super) fn voice_toggle_screen(&mut self) {
        if matches!(&self.ui, Ui::ModMenu(menu) if menu.voice_page().is_some()) {
            self.close_mod_menu(Instant::now());
        } else {
            self.voice_open_screen();
        }
    }

    /// Open the screen from the game. When the question has to be answered, it lies over it.
    pub(super) fn voice_open_screen(&mut self) {
        if self.mod_menu_can_open() {
            self.open_mod_menu(Instant::now());
            if let Ui::ModMenu(menu) = &mut self.ui {
                menu.open_voice(VoicePage::People);
            }
        }
    }

    /// Do what the player asked for on the Voice screen.
    pub(super) fn voice_do(&mut self, action: VoiceAction) {
        let VoiceState { chat, screen, .. } = &mut *self.voice;
        match action {
            VoiceAction::Agree => self.voice.kept.set_agreed(true),
            VoiceAction::Refuse => self.voice_talk_with(options::MUTED),
            VoiceAction::TurnOn => {
                self.mods.settings.set_enabled(options::ID, true);
            }
            VoiceAction::Mute(muted) => self.voice_set_muted(muted),
            VoiceAction::MuteEveryone(deafened) => self.voice_set_deafened(deafened),
            VoiceAction::Person {
                account,
                percent,
                muted,
            } => self.voice_set_person(account, percent, muted),
            VoiceAction::GroupVolume(group, percent) => {
                screen.volumes.insert(group, percent);
                chat.set_group_volume(group, percent as f32 / 100.0);
            }
            VoiceAction::TalkTo(group) => self.voice.group.choose(group),
            VoiceAction::Make {
                name,
                open,
                password,
                closed_circle,
            } => {
                let options = GroupOptions {
                    open,
                    password: !password.0.is_empty(),
                    closed_circle,
                };
                screen.asked(chat.create_group(&name, options, &password.0), "");
            }
            VoiceAction::Change {
                group,
                name,
                open,
                password,
                with_password,
                closed_circle,
            } => {
                let options = GroupOptions {
                    open,
                    password: with_password,
                    closed_circle,
                };
                let renamed = chat.group(group).is_none_or(|known| known.name != name);
                let change = GroupChange {
                    name: renamed.then_some(name),
                    options: Some((options, password.0)),
                    owner: None,
                };
                screen.asked(chat.edit_group(group, change), words::CHANGED);
            }
            VoiceAction::Join(group, password) => {
                screen.asked(chat.join_group(group, &password.0), "");
            }
            VoiceAction::Leave(group) => screen.asked(chat.leave_group(group), ""),
            VoiceAction::Invite(group, player) => {
                screen.asked(chat.invite(group, player), words::INVITED);
            }
            VoiceAction::TakeOut(group, player) => screen.asked(chat.kick(group, player), ""),
            VoiceAction::HandOver(group, player) => {
                let change = GroupChange {
                    owner: Some(player),
                    ..GroupChange::default()
                };
                screen.asked(chat.edit_group(group, change), "");
            }
            VoiceAction::Answer(group, accept) => screen.asked(chat.answer(group, accept), ""),
            VoiceAction::Test(test) => self.voice.test_microphone(test),
            VoiceAction::LookForDevices => chat.refresh_devices(),
        }
        // A request goes out at once.
        self.voice_exchange();
    }

    /// How loud somebody is from now on, on every server, and whether they are heard at all.
    fn voice_set_person(&mut self, account: u128, percent: u32, muted: bool) {
        let VoiceState {
            chat, kept, screen, ..
        } = &mut *self.voice;
        let person = screen.view.people.iter().find(|p| p.account == account);
        let name = person.map_or("", |person| person.name.as_str());
        let account = Uuid::from_u128(account);
        let percent = u16::try_from(percent).unwrap_or(u16::MAX);
        if let Some(person) = kept.set_person(account, name, percent, muted) {
            chat.set_person(account, person);
            if !screen.changed.iter().any(|(known, _)| *known == account) {
                screen.changed.push((account, name.to_owned()));
            }
        }
    }

    /// The voice chat, for whoever keeps the voices (a recording). `None` while it is off.
    pub(crate) fn voice_chat(&mut self) -> Option<&mut VoiceChat> {
        self.voice.is_on().then_some(&mut self.voice.chat)
    }
}
