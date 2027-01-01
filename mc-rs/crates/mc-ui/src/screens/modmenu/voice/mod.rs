//! The Voice screen: [`View::Voice`], a view of the mod menu with pages of its own.
//!
//! * **People**: everybody in the voice chat near the player or in their groups, and whoever got a
//!   volume before; how loud each one is, and a mute button.
//! * **Groups**: invitations, the player's groups and the open ones; making, joining, leaving,
//!   inviting.
//! * **Sound**: the volumes, rooms and walls, and where voices play.
//! * **Microphone**: which one, its level with the threshold on it, a test, when it opens.
//!
//! Window 1 shows how the voice chat stands, the pages and the two mute switches; window 2 a
//! page's list, window 3 the picked person or group, or the page's settings. The settings are the
//! Voice Chat mod's own, the same rows as in its settings.
//!
//! Like the rest of the menu this knows nothing of the network: the client hands in a
//! [`VoiceView`] every frame (`MenuGame::voice`) and takes the player's wishes as
//! [`VoiceAction`]s ([`ModMenuScreen::take_voice_actions`]).
//!
//! The same data asks the question that comes before everything else ([`VoiceView::ask`]): others
//! can hear the player and may record it. It lies over the whole menu until it is answered.

use std::time::Instant;

use mc_mods::mods::aero_voice as options;
use mc_mods::{ModSettings, OptionValue};

use super::input::{
    KEY_BACK, KEY_DOWN, KEY_ESCAPE, KEY_LEFT, KEY_RETURN, KEY_RIGHT, KEY_SPACE, KEY_TAB, KEY_UP,
};
use super::paint::Rect;
use super::state::{Pane, Target, View};
use super::widgets::still_armed;
use super::{KeyOutcome, MenuInput, ModMenuScreen};

mod ask;
mod draw;
mod groups;
mod people;
mod sound;
#[cfg(test)]
mod tests;

/// The loudest volume of a person or a group, in percent.
pub const MOST_VOLUME: u32 = 200;
/// A step of the arrow keys on such a volume.
const VOLUME_STEP: u32 = 5;
/// The longest name of a group, in characters.
const MOST_NAME: usize = 32;
/// The longest password, in bytes.
const MOST_PASSWORD: usize = 64;
/// The longest text in the search field.
const MOST_FILTER: usize = 40;

/// The Voice screen's pages, in window 1's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VoicePage {
    /// Who is in the voice chat.
    People,
    /// The groups.
    Groups,
    /// What the player hears.
    Sound,
    /// What the others hear.
    Microphone,
}

impl VoicePage {
    /// Every page.
    pub const ALL: [VoicePage; 4] = [
        VoicePage::People,
        VoicePage::Groups,
        VoicePage::Sound,
        VoicePage::Microphone,
    ];

    /// Its name in window 1.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            VoicePage::People => "People",
            VoicePage::Groups => "Groups",
            VoicePage::Sound => "Sound",
            VoicePage::Microphone => "Microphone",
        }
    }
}

/// What the Voice screen shows. The client fills it every frame that the menu needs it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VoiceView {
    /// The player chose a way to talk, and has not yet agreed to be heard: the question is asked.
    pub ask: bool,
    /// When the player is heard, as a sentence for the question.
    pub heard_while: String,
    /// The mod is on.
    pub on: bool,
    /// The player takes part in the voice chat of the server they are on.
    pub connected: bool,
    /// How the voice chat stands, in words.
    pub status: String,
    /// What more there is to say about it, or empty.
    pub help: String,
    /// The player muted the microphone.
    pub muted: bool,
    /// The player muted everyone.
    pub deafened: bool,
    /// Why the player may not speak here. Empty: they may.
    pub silenced: String,
    /// What the server allows.
    pub may: VoiceMay,
    /// Everybody the People page lists, in its order within each [`VoicePlace`].
    pub people: Vec<VoicePerson>,
    /// The player's groups and the open ones, in the order of their names.
    pub groups: Vec<VoiceGroup>,
    /// Who wants the player in a group.
    pub invitations: Vec<VoiceInvitation>,
    /// The microphone, for its page.
    pub microphone: VoiceInput,
    /// The microphones of this computer.
    pub inputs: Vec<String>,
    /// The outputs of this computer.
    pub outputs: Vec<String>,
    /// Why voices can't be heard. Empty: they can, or nothing is known yet.
    pub output_trouble: String,
    /// What came of the last thing the player asked the server for. Empty: nothing to say.
    pub answer: String,
    /// The answer is good news.
    pub answer_good: bool,
    /// Counts the answers, so that a form knows its own.
    pub answers: u32,
}

/// What the server's rules allow the player.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VoiceMay {
    /// People hear each other when they are near.
    pub nearby: bool,
    /// There are groups.
    pub groups: bool,
    /// Make groups.
    pub create: bool,
    /// Make groups that are a closed circle.
    pub closed_circles: bool,
}

/// Where somebody is, seen from the player; the sections of the People page in their order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum VoicePlace {
    /// Close enough to hear each other.
    Near,
    /// In one of the player's groups.
    Group,
    /// In the voice chat, neither near nor in a group with the player.
    Here,
    /// Not in the voice chat; the player set a volume for them once.
    #[default]
    Away,
}

/// Why nobody hears somebody.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VoiceSilence {
    /// They can speak.
    #[default]
    None,
    /// They muted their microphone.
    Microphone,
    /// They muted everyone, their microphone with it.
    Everyone,
    /// The server muted them.
    Server,
}

/// Somebody on the People page.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VoicePerson {
    /// Their account.
    pub account: u128,
    /// Their number in this voice chat, `None` while they are away.
    pub id: Option<u16>,
    /// Their name.
    pub name: String,
    /// Where they are.
    pub place: VoicePlace,
    /// How loud the player wants them, in percent.
    pub percent: u32,
    /// The player muted them.
    pub muted: bool,
    /// Why they are silent, if there is a reason.
    pub silence: VoiceSilence,
    /// How loud they talk now, 0 to 1; `None` while they are silent.
    pub level: Option<f32>,
}

/// A group on the Groups page.
#[allow(clippy::struct_excessive_bools)] // independent facts about a group
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VoiceGroup {
    /// Its number.
    pub id: u16,
    /// Its name.
    pub name: String,
    /// The player is a member.
    pub member: bool,
    /// The server made it.
    pub by_server: bool,
    /// Everybody may join.
    pub open: bool,
    /// Joining needs a password.
    pub password: bool,
    /// Its members and people near them who are not in it don't hear each other.
    pub closed_circle: bool,
    /// The player may talk in it.
    pub may_talk: bool,
    /// The player may leave it.
    pub may_leave: bool,
    /// The player owns it.
    pub own: bool,
    /// How many people are in it.
    pub count: usize,
    /// Its other members, if the player is one: their number and name, and whether they own it.
    pub members: Vec<(u16, String, bool)>,
    /// How loud the player wants it, in percent.
    pub percent: u32,
    /// It is the group the player talks to.
    pub talk: bool,
}

/// An invitation to a group.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoiceInvitation {
    /// The group.
    pub group: u16,
    /// Its name.
    pub name: String,
    /// Who invites.
    pub inviter: String,
}

/// The microphone, as its page shows it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VoiceInput {
    /// It is open.
    pub open: bool,
    /// How loud it is, 0 to 1.
    pub level: f32,
    /// Somebody hears the player now.
    pub sending: bool,
    /// What is wrong with it. Empty: nothing.
    pub trouble: String,
    /// The test that runs.
    pub test: VoiceTest,
}

/// The microphone test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VoiceTest {
    /// None.
    #[default]
    Off,
    /// The microphone is open and shows its level.
    Level,
    /// The player hears themselves.
    Hear,
}

/// A password somebody typed. It never shows, in no log either.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Password(pub String);

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(..)")
    }
}

/// What the player asked for on the Voice screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceAction {
    /// The question's answer: use the voice chat.
    Agree,
    /// The question's answer: leave it off.
    Refuse,
    /// Switch the mod on.
    TurnOn,
    /// Mute the microphone, or switch it on.
    Mute(bool),
    /// Mute everyone, or hear them again.
    MuteEveryone(bool),
    /// How loud somebody is, and whether the player hears them at all.
    Person {
        /// Their account.
        account: u128,
        /// Their volume in percent.
        percent: u32,
        /// Not at all.
        muted: bool,
    },
    /// How loud a group is, in percent.
    GroupVolume(u16, u32),
    /// Talk to this group.
    TalkTo(u16),
    /// Make a group.
    Make {
        /// Its name.
        name: String,
        /// Everybody may join.
        open: bool,
        /// Its password, empty for none.
        password: Password,
        /// Make it a closed circle.
        closed_circle: bool,
    },
    /// Change a group of the player's.
    Change {
        /// The group.
        group: u16,
        /// Its name.
        name: String,
        /// Everybody may join.
        open: bool,
        /// A new password; empty: as it is.
        password: Password,
        /// Whether it has a password at all.
        with_password: bool,
        /// Make it a closed circle.
        closed_circle: bool,
    },
    /// Join an open group with this password.
    Join(u16, Password),
    /// Leave a group.
    Leave(u16),
    /// Invite somebody (their number) to a group.
    Invite(u16, u16),
    /// Take somebody out of a group.
    TakeOut(u16, u16),
    /// Let somebody run a group.
    HandOver(u16, u16),
    /// Accept an invitation, or decline it.
    Answer(u16, bool),
    /// Start or stop the microphone test.
    Test(VoiceTest),
    /// Look for microphones and outputs again.
    LookForDevices,
}

/// A text field of the Voice screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VoiceField {
    /// The search above a list.
    Filter,
    /// A group's name.
    Name,
    /// A group's password.
    Password,
    /// The password to join with.
    Join,
}

/// A slider that belongs to no setting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum VoiceSlider {
    Person(u128),
    Group(u16),
    /// The threshold on the microphone's meter.
    Threshold,
}

/// What a click on the Voice screen can hit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum VoiceTarget {
    /// Out of the Voice screen, to the mods.
    Back,
    /// The question's answers, and the rest of the screen under it.
    Agree,
    Refuse,
    Nothing,
    TurnOn,
    Mute,
    MuteEveryone,
    Field(VoiceField),
    ClearFilter,
    /// Somebody's row, their mute button, their volume.
    Person(u128),
    PersonMute(u128),
    /// Back to 100 percent and not muted.
    PersonReset(u128),
    Slider(VoiceSlider, Rect),
    /// A group's row, and what can be done with it.
    Group(u16),
    TalkTo(u16),
    Join(u16),
    Leave(u16),
    Invite(u16, u16),
    TakeOut(u16, u16),
    HandOver(u16, u16),
    Accept(u16),
    Decline(u16),
    /// The form for a new group, or for a change of this one; its switches and its button.
    Form(Option<u16>),
    FormOpen,
    FormPassword,
    FormClosed,
    FormDone,
    FormCancel,
    /// The device at this place of its list; 0 is the usual one.
    Input(usize),
    Output(usize),
    LookForDevices,
    Test(VoiceTest),
}

/// The form in window 3 for a new group, or for a change of one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Form {
    /// The group to change; `None` makes one.
    group: Option<u16>,
    name: String,
    open: bool,
    with_password: bool,
    password: Password,
    closed_circle: bool,
    /// The server was asked, when this many answers had come ([`VoiceView::answers`]). The form
    /// stays until it answers: nothing has to be typed again when it says no.
    sent: Option<u32>,
}

impl Form {
    /// Why the form can't be sent yet, `None` when it can.
    fn missing(&self, view: &VoiceView) -> Option<&'static str> {
        // A group that has a password keeps it when none is typed.
        let has_one = self.group.is_some_and(|id| {
            let mut groups = view.groups.iter();
            groups.any(|group| group.id == id && group.password)
        });
        if self.sent.is_some() {
            Some("Waiting for the server.")
        } else if self.name.trim().is_empty() {
            Some("The group needs a name.")
        } else if self.asks_for_password() && self.password.0.is_empty() && !has_one {
            Some("The password is missing.")
        } else {
            None
        }
    }

    /// Only an open group has a password: others need an invitation anyway.
    fn asks_for_password(&self) -> bool {
        self.open && self.with_password
    }
}

/// The Voice screen's state between frames.
#[derive(Debug, Default)]
pub(super) struct VoiceState {
    /// The last [`VoiceView`], for the input that comes before the next frame.
    view: VoiceView,
    /// The question lies over the menu.
    asking: bool,
    /// The keyboard's choice in the question: `Some(true)` agrees.
    answer: Option<bool>,
    /// The view the player came from.
    from: Option<View>,
    /// The person and the group in window 3.
    person: Option<u128>,
    group: Option<u16>,
    form: Option<Form>,
    filter: String,
    /// The password for the group in window 3.
    join: Password,
    /// The player asked for a group that the list doesn't have yet: a new one, or one that they
    /// are invited to. Window 3 shows it as soon as they are in it.
    awaits_group: bool,
    /// The field that takes the typing, since when (the caret blinks).
    focus: Option<(VoiceField, Instant)>,
    /// A button that waits for its second click.
    armed: Option<(VoiceTarget, Instant)>,
    actions: Vec<VoiceAction>,
}

/// The catalog index of the Voice Chat mod, whose settings the pages show.
fn mod_index(settings: &ModSettings) -> Option<usize> {
    settings
        .catalog()
        .iter()
        .position(|descriptor| descriptor.id == options::ID)
}

impl ModMenuScreen {
    /// Open the Voice screen.
    pub fn open_voice(&mut self, page: VoicePage) {
        if self.view == Some(View::Voice(page)) {
            return;
        }
        if !self.shows_voice() {
            self.voice.from = self.view;
        }
        self.clear_search();
        self.set_view(View::Voice(page));
        // What belongs to the settings of a mod, or to another page.
        self.color_editor = None;
        self.device_list = None;
        self.last_slider = None;
        self.voice.focus = None;
        self.voice.filter.clear();
        let details = Pane::Details.index();
        self.scroll[details] = 0.0;
        self.scroll_target[details] = 0.0;
        self.cursors[details] = None;
    }

    /// The Voice screen is up.
    #[must_use]
    pub fn shows_voice(&self) -> bool {
        matches!(self.view, Some(View::Voice(_)))
    }

    /// The page of the Voice screen that is up.
    #[must_use]
    pub fn voice_page(&self) -> Option<VoicePage> {
        match self.view {
            Some(View::Voice(page)) if self.closing_since.is_none() => Some(page),
            _ => None,
        }
    }

    /// The client should fill in a [`VoiceView`] for this frame: the Voice screen is up, its
    /// question is, or a list of devices.
    #[must_use]
    pub fn wants_voice(&self) -> bool {
        self.shows_voice() || self.voice.asking || self.wants_devices()
    }

    /// Show mod `m` with the list of its device setting `o` open.
    pub fn open_device_list(&mut self, m: usize, o: usize) {
        self.select(m);
        self.device_list = Some((m, o));
    }

    /// A list of devices is open in window 3.
    #[must_use]
    pub fn wants_devices(&self) -> bool {
        self.closing_since.is_none()
            && !self.shows_voice()
            && self
                .device_list
                .is_some_and(|(m, _)| self.selected == Some(self.order.host_of(m)))
    }

    /// The Voice screen takes key presses for the keys to talk: nobody types or picks a key.
    #[must_use]
    pub fn voice_keys_count(&self) -> bool {
        self.shows_voice()
            && !self.voice.asking
            && self.closing_since.is_none()
            && self.voice.focus.is_none()
            && self.capture.is_none()
            && self.text_focus.is_none()
    }

    /// What the player asked for since the last call.
    pub fn take_voice_actions(&mut self) -> Vec<VoiceAction> {
        std::mem::take(&mut self.voice.actions)
    }

    /// The view to come back to when the menu opens again: never the Voice screen itself.
    pub(super) fn view_without_voice(&self) -> Option<View> {
        match self.view {
            Some(View::Voice(_)) => self.voice.from,
            view => view,
        }
    }

    pub(super) fn voice_typing(&self) -> bool {
        self.voice.focus.is_some()
    }

    pub(super) fn voice_blur(&mut self) {
        self.voice.focus = None;
    }

    /// What `field` holds, with the most it may.
    fn voice_field(&mut self, field: VoiceField) -> Option<&mut String> {
        let voice = &mut self.voice;
        match field {
            VoiceField::Filter => Some(&mut voice.filter),
            VoiceField::Name => voice.form.as_mut().map(|form| &mut form.name),
            VoiceField::Password => voice.form.as_mut().map(|form| &mut form.password.0),
            VoiceField::Join => Some(&mut voice.join.0),
        }
    }

    /// Type or paste into the field that has the focus. Returns whether one has.
    pub(super) fn voice_type(&mut self, text: &str) -> bool {
        let Some((field, _)) = self.voice.focus else {
            return false;
        };
        let Some(value) = self.voice_field(field) else {
            return false;
        };
        for c in text.chars().filter(|c| !c.is_control()) {
            let room = match field {
                VoiceField::Filter => value.chars().count() < MOST_FILTER,
                VoiceField::Name => value.chars().count() < MOST_NAME,
                VoiceField::Password | VoiceField::Join => {
                    value.len() + c.len_utf8() <= MOST_PASSWORD
                }
            };
            if !room {
                break;
            }
            if c == ' ' && value.is_empty() {
                continue;
            }
            value.push(c);
        }
        true
    }

    /// A key on the Voice screen, or on its question. `None`: the menu's usual keys go on.
    pub(super) fn voice_key(
        &mut self,
        lwjgl: i32,
        typed: Option<char>,
        input: &mut MenuInput<'_>,
    ) -> Option<KeyOutcome> {
        if self.voice.asking {
            return Some(self.voice_answer_key(lwjgl, input));
        }
        if !self.shows_voice() {
            return None;
        }
        if let Some((field, _)) = self.voice.focus {
            match lwjgl {
                KEY_ESCAPE | KEY_TAB => self.voice.focus = None,
                KEY_RETURN => {
                    self.voice.focus = None;
                    self.voice_enter(field, input);
                }
                KEY_BACK => {
                    if let Some(value) = self.voice_field(field) {
                        value.pop();
                    }
                }
                _ => {
                    if let Some(c) = typed {
                        self.voice_type(c.encode_utf8(&mut [0; 4]));
                    }
                }
            }
            return Some(KeyOutcome::Handled);
        }
        if lwjgl == KEY_ESCAPE && self.voice.form.take().is_some() {
            return Some(KeyOutcome::Handled);
        }
        // The arrow keys move the volume under the pointer, as they do with a setting.
        if let (KEY_LEFT | KEY_RIGHT, false, Some(slider)) =
            (lwjgl, self.keyboard, self.voice_slider_under_pointer())
        {
            let steps = if input.shift { 10 } else { 1 };
            self.voice_step(slider, if lwjgl == KEY_LEFT { -steps } else { steps });
            return Some(KeyOutcome::Handled);
        }
        // Letters are for the voice chat's keys here (the client takes them, the one that closes
        // the screen too), not for the mods' search.
        let usual = matches!(
            lwjgl,
            KEY_ESCAPE
                | KEY_TAB
                | KEY_RETURN
                | KEY_SPACE
                | KEY_UP
                | KEY_DOWN
                | KEY_LEFT
                | KEY_RIGHT
        ) || lwjgl == input.settings.menu_key();
        (!usual).then_some(KeyOutcome::Handled)
    }

    fn voice_slider_under_pointer(&self) -> Option<VoiceTarget> {
        self.hits
            .iter()
            .rev()
            .find_map(|(rect, target)| match target {
                Target::Voice(slider @ VoiceTarget::Slider(..))
                    if rect.contains(self.cursor.0, self.cursor.1) =>
                {
                    Some(*slider)
                }
                _ => None,
            })
    }

    /// Enter in a field does what its button does.
    fn voice_enter(&mut self, field: VoiceField, input: &mut MenuInput<'_>) {
        match field {
            VoiceField::Filter => {}
            VoiceField::Name | VoiceField::Password => {
                self.activate_voice(VoiceTarget::FormDone, 0, input);
            }
            VoiceField::Join => {
                if let Some(group) = self.voice.group {
                    self.activate_voice(VoiceTarget::Join(group), 0, input);
                }
            }
        }
    }

    /// Escape and "Stay muted" keep the microphone closed. Enter answers only once Tab or an
    /// arrow key picked an answer: the Enter that chose how to talk must not answer too.
    fn voice_answer_key(&mut self, lwjgl: i32, input: &mut MenuInput<'_>) -> KeyOutcome {
        match lwjgl {
            KEY_ESCAPE => self.activate_voice(VoiceTarget::Refuse, 0, input),
            KEY_LEFT => self.voice.answer = Some(false),
            KEY_RIGHT => self.voice.answer = Some(true),
            KEY_TAB => self.voice.answer = Some(self.voice.answer == Some(false)),
            KEY_RETURN | KEY_SPACE => match self.voice.answer {
                Some(true) => self.activate_voice(VoiceTarget::Agree, 0, input),
                Some(false) => self.activate_voice(VoiceTarget::Refuse, 0, input),
                None => {}
            },
            _ => {}
        }
        KeyOutcome::Handled
    }

    /// A slider at the physical-pixel `x`.
    pub(super) fn voice_drag(
        &mut self,
        slider: VoiceSlider,
        track: Rect,
        x: f32,
        settings: &mut ModSettings,
    ) {
        let t = ((x - track.x) / track.w.max(1.0)).clamp(0.0, 1.0);
        match slider {
            VoiceSlider::Person(account) => {
                self.voice_set_person(account, Some(volume_at(t)), None);
            }
            VoiceSlider::Group(group) => self.voice_set_group(group, volume_at(t)),
            VoiceSlider::Threshold => {
                // The meter shows -60 to 0 dB.
                let id = options::ID;
                settings.set_value(id, options::THRESHOLD, OptionValue::Float(t * 60.0 - 60.0));
            }
        }
    }

    /// Change how the player hears somebody. The change shows at once.
    fn voice_set_person(&mut self, account: u128, percent: Option<u32>, muted: Option<bool>) {
        let voice = &mut self.voice;
        let Some(person) = voice.view.people.iter_mut().find(|p| p.account == account) else {
            return;
        };
        let (percent, muted) = (
            percent.unwrap_or(person.percent),
            muted.unwrap_or(person.muted),
        );
        if (percent, muted) == (person.percent, person.muted) {
            return;
        }
        (person.percent, person.muted) = (percent, muted);
        let action = VoiceAction::Person {
            account,
            percent,
            muted,
        };
        // A drag asks for a new volume every frame: the last one counts.
        if let Some(VoiceAction::Person { account: last, .. }) = voice.actions.last() {
            if *last == account {
                voice.actions.pop();
            }
        }
        voice.actions.push(action);
    }

    fn voice_set_group(&mut self, id: u16, percent: u32) {
        let voice = &mut self.voice;
        let Some(group) = voice.view.groups.iter_mut().find(|group| group.id == id) else {
            return;
        };
        if group.percent != percent {
            group.percent = percent;
            if matches!(voice.actions.last(), Some(VoiceAction::GroupVolume(last, _)) if *last == id)
            {
                voice.actions.pop();
            }
            voice.actions.push(VoiceAction::GroupVolume(id, percent));
        }
    }

    /// The left and right arrow keys on a row of the Voice screen. Returns whether it took them.
    pub(super) fn voice_step(&mut self, target: VoiceTarget, steps: i32) -> bool {
        let moved = |percent: u32| {
            let step = steps.unsigned_abs().saturating_mul(VOLUME_STEP);
            if steps < 0 {
                percent.saturating_sub(step)
            } else {
                percent.saturating_add(step).min(MOST_VOLUME)
            }
        };
        match target {
            VoiceTarget::Person(account) | VoiceTarget::Slider(VoiceSlider::Person(account), _) => {
                let now = self
                    .voice
                    .view
                    .people
                    .iter()
                    .find(|p| p.account == account)
                    .map(|person| person.percent);
                if let Some(percent) = now {
                    self.voice_set_person(account, Some(moved(percent)), None);
                }
                true
            }
            VoiceTarget::Group(id) | VoiceTarget::Slider(VoiceSlider::Group(id), _) => {
                let group = self.voice.view.groups.iter().find(|group| group.id == id);
                if let Some(percent) = group.filter(|group| group.member).map(|g| g.percent) {
                    self.voice_set_group(id, moved(percent));
                }
                true
            }
            _ => false,
        }
    }

    /// Whether `target` was clicked a moment ago and this click confirms it.
    fn voice_confirmed(&mut self, target: VoiceTarget, now: Instant) -> bool {
        let confirmed = self
            .voice
            .armed
            .is_some_and(|(armed, at)| armed == target && still_armed(at, now));
        self.voice.armed = (!confirmed).then_some((target, now));
        confirmed
    }

    /// What a click on `target` does.
    #[allow(clippy::too_many_lines)] // one match over every target
    pub(super) fn activate_voice(
        &mut self,
        target: VoiceTarget,
        button: u8,
        input: &mut MenuInput<'_>,
    ) {
        if button == 1 {
            // A right click puts a volume back, as it does with a setting.
            match target {
                VoiceTarget::Person(account)
                | VoiceTarget::Slider(VoiceSlider::Person(account), _) => {
                    self.voice_set_person(account, Some(100), None);
                }
                VoiceTarget::Group(group) | VoiceTarget::Slider(VoiceSlider::Group(group), _) => {
                    self.voice_set_group(group, 100);
                }
                VoiceTarget::Field(VoiceField::Filter) => self.voice.filter.clear(),
                _ => {}
            }
            return;
        }
        if button != 0 {
            return;
        }
        let settings = &mut *input.settings;
        let id = options::ID;
        let mut act = None;
        match target {
            VoiceTarget::Back => {
                let back = self.voice.from.unwrap_or(View::AllMods);
                self.open_view(back, settings);
                self.pane = Pane::Sidebar;
            }
            VoiceTarget::Agree => {
                self.voice.asking = false;
                act = Some(VoiceAction::Agree);
            }
            VoiceTarget::Refuse => {
                self.voice.asking = false;
                act = Some(VoiceAction::Refuse);
            }
            VoiceTarget::Nothing | VoiceTarget::Slider(..) => {}
            VoiceTarget::TurnOn => act = Some(VoiceAction::TurnOn),
            VoiceTarget::Mute => {
                let view = &self.voice.view;
                act = Some(VoiceAction::Mute(!(view.muted || view.deafened)));
            }
            VoiceTarget::MuteEveryone => {
                act = Some(VoiceAction::MuteEveryone(!self.voice.view.deafened));
            }
            VoiceTarget::Field(field) => self.voice.focus = Some((field, input.now)),
            VoiceTarget::ClearFilter => self.voice.filter.clear(),
            VoiceTarget::Person(account) => {
                self.voice.person = Some(account);
                self.voice_top_of_details();
            }
            VoiceTarget::PersonMute(account) => {
                let muted = self
                    .voice
                    .view
                    .people
                    .iter()
                    .find(|p| p.account == account)
                    .is_some_and(|person| person.muted);
                self.voice_set_person(account, None, Some(!muted));
            }
            VoiceTarget::PersonReset(account) => {
                self.voice_set_person(account, Some(100), Some(false));
            }
            VoiceTarget::Group(group) => self.voice_pick_group(group),
            VoiceTarget::TalkTo(group) => act = Some(VoiceAction::TalkTo(group)),
            VoiceTarget::Join(group) => act = self.voice_join(group, input.now),
            VoiceTarget::Leave(group) => {
                if self.voice_confirmed(target, input.now) {
                    act = Some(VoiceAction::Leave(group));
                }
            }
            VoiceTarget::Invite(group, player) => act = Some(VoiceAction::Invite(group, player)),
            VoiceTarget::TakeOut(group, player) => {
                if self.voice_confirmed(target, input.now) {
                    act = Some(VoiceAction::TakeOut(group, player));
                }
            }
            VoiceTarget::HandOver(group, player) => {
                if self.voice_confirmed(target, input.now) {
                    act = Some(VoiceAction::HandOver(group, player));
                }
            }
            VoiceTarget::Accept(group) => {
                self.voice.awaits_group = true;
                act = Some(VoiceAction::Answer(group, true));
            }
            VoiceTarget::Decline(group) => act = Some(VoiceAction::Answer(group, false)),
            VoiceTarget::Form(group) => self.voice_open_form(group, input.now),
            VoiceTarget::FormOpen => {
                if let Some(form) = self.voice.form.as_mut() {
                    form.open = !form.open;
                }
            }
            VoiceTarget::FormPassword => {
                if let Some(form) = self.voice.form.as_mut() {
                    form.with_password = !form.with_password;
                }
            }
            VoiceTarget::FormClosed => {
                if let Some(form) = self.voice.form.as_mut() {
                    form.closed_circle = !form.closed_circle;
                }
            }
            VoiceTarget::FormDone => act = self.voice_form_done(),
            VoiceTarget::FormCancel => self.voice.form = None,
            VoiceTarget::Input(at) => {
                let device = device_at(&self.voice.view.inputs, at);
                settings.set_value(id, options::INPUT_DEVICE, OptionValue::Text(device.into()));
                self.device_list = None;
            }
            VoiceTarget::Output(at) => {
                let device = device_at(&self.voice.view.outputs, at);
                settings.set_value(id, options::OUTPUT_DEVICE, OptionValue::Text(device.into()));
                self.device_list = None;
            }
            VoiceTarget::LookForDevices => act = Some(VoiceAction::LookForDevices),
            VoiceTarget::Test(test) => act = Some(VoiceAction::Test(test)),
        }
        self.voice.actions.extend(act);
    }

    /// Show `group` in window 3.
    fn voice_pick_group(&mut self, group: u16) {
        self.voice.form = None;
        self.voice.awaits_group = false;
        if self.voice.group != Some(group) {
            self.voice.join = Password::default();
        }
        self.voice.group = Some(group);
        self.voice_top_of_details();
    }

    fn voice_top_of_details(&mut self) {
        self.scroll_target[Pane::Details.index()] = 0.0;
    }

    /// Join `id` at once, or ask for its password first. Window 3 shows the group either way.
    fn voice_join(&mut self, id: u16, now: Instant) -> Option<VoiceAction> {
        let group = self.voice.view.groups.iter().find(|group| group.id == id)?;
        let asks = group.password && (self.voice.group != Some(id) || self.voice.join.0.is_empty());
        self.voice_pick_group(id);
        if asks {
            self.voice.focus = Some((VoiceField::Join, now));
            return None;
        }
        let password = std::mem::take(&mut self.voice.join);
        Some(VoiceAction::Join(id, password))
    }

    fn voice_open_form(&mut self, id: Option<u16>, now: Instant) {
        let group = id.and_then(|id| self.voice.view.groups.iter().find(|group| group.id == id));
        if id.is_some() && group.is_none() {
            return;
        }
        self.voice.form = Some(match group {
            Some(group) => Form {
                group: Some(group.id),
                name: group.name.clone(),
                open: group.open,
                with_password: group.password,
                password: Password::default(),
                closed_circle: group.closed_circle,
                sent: None,
            },
            None => Form::default(),
        });
        self.voice.focus = Some((VoiceField::Name, now));
        self.voice_top_of_details();
    }

    /// The form's button: ask the server for the group, or for the change.
    fn voice_form_done(&mut self) -> Option<VoiceAction> {
        let voice = &mut self.voice;
        let form = voice.form.as_mut()?;
        if form.missing(&voice.view).is_some() {
            return None;
        }
        form.sent = Some(voice.view.answers);
        voice.focus = None;
        let name = form.name.trim().to_owned();
        let with_password = form.asks_for_password();
        let password = if with_password {
            form.password.clone()
        } else {
            Password::default()
        };
        Some(match form.group {
            Some(group) => VoiceAction::Change {
                group,
                name,
                open: form.open,
                password,
                with_password,
                closed_circle: form.closed_circle,
            },
            None => {
                voice.awaits_group = true;
                VoiceAction::Make {
                    name,
                    open: form.open,
                    password,
                    closed_circle: form.closed_circle,
                }
            }
        })
    }

    /// Take over this frame's data, before anything is drawn.
    pub(super) fn voice_frame(&mut self, view: Option<&VoiceView>) {
        let voice = &mut self.voice;
        let before = &voice.view;
        let entered = view.and_then(|view| {
            let was_in = |id: u16| before.groups.iter().any(|g| g.id == id && g.member);
            let mut groups = view.groups.iter();
            groups.find(|group| group.member && !was_in(group.id))
        });
        let refused = view.is_none_or(|view| view.answers != before.answers && !view.answer_good);
        if let Some(group) = entered.filter(|_| voice.awaits_group) {
            voice.group = Some(group.id);
            voice.join = Password::default();
            voice.awaits_group = false;
        } else if refused {
            voice.awaits_group = false;
        }
        match view {
            Some(view) => voice.view.clone_from(view),
            None => voice.view = VoiceView::default(),
        }
        if voice.asking != voice.view.ask {
            voice.asking = voice.view.ask;
            voice.answer = None;
        }
        // The server answered the form: it is done, or the player can change it.
        let view = &voice.view;
        if let Some(form) = voice.form.as_mut() {
            if form.sent.is_some_and(|before| before != view.answers) {
                form.sent = None;
                if view.answer_good {
                    voice.form = None;
                }
            }
        }
        // A group that is gone takes its form with it.
        let known = |id: u16| view.groups.iter().any(|group| group.id == id);
        if voice.group.is_some_and(|id| !known(id)) {
            voice.group = None;
            voice.join = Password::default();
        }
        if let Some(Some(id)) = voice.form.as_ref().map(|form| form.group) {
            if !known(id) {
                voice.form = None;
                voice.focus = None;
            }
        }
    }
}

/// The volume at `t` of a slider, in whole steps of 5 percent, with a hold at 100.
fn volume_at(t: f32) -> u32 {
    let steps = (t * MOST_VOLUME as f32 / VOLUME_STEP as f32).round() as u32;
    (steps * VOLUME_STEP).min(MOST_VOLUME)
}

/// The device at `at` of a list whose first entry is the usual one.
fn device_at(names: &[String], at: usize) -> String {
    at.checked_sub(1)
        .and_then(|at| names.get(at))
        .cloned()
        .unwrap_or_default()
}

impl From<VoiceTarget> for Target {
    fn from(target: VoiceTarget) -> Target {
        Target::Voice(target)
    }
}
