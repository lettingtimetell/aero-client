//! The Voice screen without a GPU: what can be clicked, what the player's clicks and keys ask
//! for, and what the screen shows of the settings.

use std::time::{Duration, Instant};

use super::super::details::nav_option;
use super::super::state::{Target, View};
use super::super::*;
use super::draw::shown;
use super::*;
use crate::widget::test_support::uniform_font;
use crate::widget::DrawList;

const SCREEN: (f32, f32) = (1920.0, 1080.0);
const GUI_SCALE: f32 = 3.0;
/// The LWJGL code of V.
const KEY_V: i32 = 47;
/// When the windows have opened.
const OPEN: u64 = 1000;

fn person(account: u128, name: &str, place: VoicePlace) -> VoicePerson {
    VoicePerson {
        account,
        id: (place != VoicePlace::Away).then(|| u16::try_from(account).unwrap()),
        name: name.to_owned(),
        place,
        percent: 100,
        ..VoicePerson::default()
    }
}

/// A server with everything on it: somebody at every [`VoicePlace`], a group the player runs (5),
/// one of the server's (6), and an open one with a password that they are not in (7).
fn view() -> VoiceView {
    let everything = VoiceMay {
        nearby: true,
        groups: true,
        create: true,
        closed_circles: true,
    };
    VoiceView {
        on: true,
        connected: true,
        status: "Connected".to_owned(),
        may: everything,
        people: vec![
            person(1, "Robin", VoicePlace::Near),
            person(2, "Kim", VoicePlace::Group),
            person(3, "Sasha", VoicePlace::Here),
            VoicePerson {
                percent: 40,
                ..person(9, "Alex", VoicePlace::Away)
            },
        ],
        groups: vec![
            VoiceGroup {
                id: 5,
                name: "Builders".to_owned(),
                member: true,
                may_talk: true,
                may_leave: true,
                own: true,
                count: 2,
                members: vec![(2, "Kim".to_owned(), false)],
                percent: 100,
                talk: true,
                ..VoiceGroup::default()
            },
            VoiceGroup {
                id: 6,
                name: "Red team".to_owned(),
                member: true,
                by_server: true,
                may_talk: true,
                count: 1,
                percent: 100,
                ..VoiceGroup::default()
            },
            VoiceGroup {
                id: 7,
                name: "Open house".to_owned(),
                open: true,
                password: true,
                count: 3,
                percent: 100,
                ..VoiceGroup::default()
            },
        ],
        inputs: vec!["Desk microphone".to_owned(), "Headset".to_owned()],
        outputs: vec!["Speakers".to_owned(), "Headset".to_owned()],
        ..VoiceView::default()
    }
}

struct Harness {
    settings: ModSettings,
    hud: ModHud,
    rows: Vec<DynamicRows>,
    text: MenuText,
    mc: FontRenderer,
    events: Vec<ModEvent>,
    screen: ModMenuScreen,
    t0: Instant,
    view: VoiceView,
}

impl Harness {
    /// The menu where it opens, with the Voice Chat mod on.
    fn new() -> Harness {
        let mut settings = ModSettings::new();
        settings.set_enabled(options::ID, true);
        let t0 = Instant::now();
        Harness {
            rows: vec![DynamicRows::default(); settings.catalog().len()],
            screen: ModMenuScreen::new(settings.catalog(), t0),
            settings,
            hud: ModHud::new(),
            text: MenuText::minecraft_only(),
            mc: uniform_font(),
            events: Vec::new(),
            t0,
            view: view(),
        }
    }

    /// The Voice screen on `page`, as it stands after its opening animation.
    fn on(page: VoicePage) -> Harness {
        let mut h = Harness::new();
        h.screen.open_voice(page);
        h.build(OPEN);
        h
    }

    fn build(&mut self, ms: u64) -> DrawList {
        let mut list = DrawList::new();
        let mut env = MenuEnv {
            text: &mut self.text,
            mc_font: &mut self.mc,
            settings: &self.settings,
            rows: &self.rows,
            hud: &self.hud,
            screen: SCREEN,
            gui_scale: GUI_SCALE,
            now: self.t0 + Duration::from_millis(ms),
            time_s: 0.0,
            game: MenuGame {
                voice: Some(&self.view),
                ..MenuGame::default()
            },
        };
        self.screen.build(&mut env, &mut list);
        list
    }

    fn with_input<R>(
        &mut self,
        ms: u64,
        f: impl FnOnce(&mut ModMenuScreen, &mut MenuInput<'_>) -> R,
    ) -> R {
        let mut screen = std::mem::replace(&mut self.screen, ModMenuScreen::new(&[], self.t0));
        let mut input = MenuInput {
            settings: &mut self.settings,
            hud: &mut self.hud,
            events: &mut self.events,
            gui_screen: (SCREEN.0 / GUI_SCALE, SCREEN.1 / GUI_SCALE),
            gui_scale: GUI_SCALE,
            now: self.t0 + Duration::from_millis(ms),
            alt: false,
            shift: false,
        };
        let result = f(&mut screen, &mut input);
        self.screen = screen;
        result
    }

    fn click_at(&mut self, (x, y): (f32, f32), button: u8, ms: u64) {
        self.with_input(ms, |screen, input| {
            screen.mouse_pressed(x, y, button, input);
            screen.mouse_released(x, y, button, input);
        });
    }

    fn hit(&self, pick: impl Fn(&VoiceTarget) -> bool) -> Option<Rect> {
        self.screen
            .hits
            .iter()
            .rev()
            .find_map(|(rect, target)| match target {
                Target::Voice(target) if pick(target) => Some(*rect),
                _ => None,
            })
    }

    fn shows(&self, wanted: VoiceTarget) -> bool {
        self.hit(|target| *target == wanted).is_some()
    }

    fn click(&mut self, wanted: VoiceTarget, ms: u64) {
        let rect = self
            .hit(|target| *target == wanted)
            .unwrap_or_else(|| panic!("{wanted:?} is not on the screen"));
        self.click_at(rect.center(), 0, ms);
        self.build(ms + 1);
    }

    fn key(&mut self, lwjgl: i32, typed: Option<char>, ms: u64) -> KeyOutcome {
        let outcome = self.with_input(ms, |screen, input| screen.key(lwjgl, typed, input));
        self.build(ms);
        outcome
    }

    fn type_text(&mut self, text: &str, ms: u64) {
        for c in text.chars() {
            assert_eq!(self.key(30, Some(c), ms), KeyOutcome::Handled, "{c:?}");
        }
    }

    fn actions(&mut self) -> Vec<VoiceAction> {
        self.screen.take_voice_actions()
    }

    /// Where a slider's knob is grabbed, and its track.
    fn slider(&self, wanted: VoiceSlider) -> (Rect, Rect) {
        self.screen
            .hits
            .iter()
            .rev()
            .find_map(|(rect, target)| match target {
                Target::Voice(VoiceTarget::Slider(slider, track)) if *slider == wanted => {
                    Some((*rect, *track))
                }
                _ => None,
            })
            .expect("the slider is on the screen")
    }

    /// Drag a slider to `t`, a part of its way.
    fn drag(&mut self, slider: VoiceSlider, t: f32, ms: u64) {
        let (grab, track) = self.slider(slider);
        let y = grab.center().1;
        self.with_input(ms, |screen, input| {
            screen.mouse_pressed(track.x + track.w * 0.5, y, 0, input);
            for step in 1..=4_u8 {
                let at = 0.5 + (t - 0.5) * f32::from(step) / 4.0;
                screen.pointer_moved(track.x + track.w * at, y, input);
            }
            screen.mouse_released(track.x + track.w * t, y, 0, input);
        });
    }

    /// Click the entry of `page` in window 1.
    fn open(&mut self, page: VoicePage, ms: u64) {
        let entry = Target::Nav(View::Voice(page));
        let rect = self.screen.hits.iter().find(|(_, target)| *target == entry);
        let center = rect.expect("an entry for the page").0.center();
        self.click_at(center, 0, ms);
        self.build(ms + 1);
    }

    fn text(&self, option: &str) -> String {
        self.settings.text(options::ID, option).to_owned()
    }
}

fn person_action(account: u128, percent: u32, muted: bool) -> VoiceAction {
    VoiceAction::Person {
        account,
        percent,
        muted,
    }
}

// ---- the way there and back ------------------------------------------------------------------

#[test]
fn window_1_has_the_entry_only_while_the_voice_chat_is_on() {
    let mut h = Harness::new();
    let entry = Target::Nav(View::Voice(VoicePage::People));
    h.view.on = false;
    h.build(OPEN);
    assert!(h.screen.hits.iter().all(|(_, target)| *target != entry));
    h.view.on = true;
    h.build(OPEN + 1);
    h.open(VoicePage::People, OPEN + 2);
    assert_eq!(h.screen.voice_page(), Some(VoicePage::People));
    for page in [VoicePage::Groups, VoicePage::Sound, VoicePage::Microphone] {
        h.open(page, OPEN + 4);
        assert_eq!(h.screen.voice_page(), Some(page));
    }
}

#[test]
fn the_menu_comes_back_to_the_mods() {
    let mut h = Harness::new();
    h.build(OPEN);
    let before = h.screen.view();
    h.screen.open_voice(VoicePage::Groups);
    h.screen.open_voice(VoicePage::Sound);
    // The next menu does not open on the Voice screen: that has a key of its own.
    let place = h.screen.place();
    let again = ModMenuScreen::reopen(h.settings.catalog(), h.t0, place);
    assert_eq!(again.view(), before);
    h.build(OPEN + 1);
    h.click(VoiceTarget::Back, OPEN + 2);
    assert_eq!(h.screen.voice_page(), None);
    assert_eq!(h.screen.view(), before);
}

/// Letters are the voice chat's keys here. In the rest of the menu they start a search.
#[test]
fn letters_start_no_search_and_the_keys_to_talk_count() {
    let mut h = Harness::on(VoicePage::People);
    assert!(h.screen.voice_keys_count());
    assert_eq!(h.key(KEY_V, Some('v'), OPEN + 1), KeyOutcome::Handled);
    assert!(!h.screen.searching());
    assert_eq!(h.screen.voice_page(), Some(VoicePage::People));
    // In a field they are text, and a key to talk is only a letter.
    h.click(VoiceTarget::Field(VoiceField::Filter), OPEN + 2);
    assert!(!h.screen.voice_keys_count());
    h.type_text("ki", OPEN + 3);
    assert!(h.shows(VoiceTarget::Person(2)), "Kim");
    assert!(!h.shows(VoiceTarget::Person(1)), "not Robin");
    // Escape leaves the field first, then the menu.
    assert_eq!(h.key(KEY_ESCAPE, None, OPEN + 4), KeyOutcome::Handled);
    assert!(h.screen.voice_keys_count());
    assert_eq!(h.key(KEY_ESCAPE, None, OPEN + 5), KeyOutcome::Close);

    let mut h = Harness::new();
    h.build(OPEN);
    h.key(KEY_V, Some('v'), OPEN + 1);
    assert!(h.screen.searching());
    assert!(!h.screen.voice_keys_count(), "not in the rest of the menu");
}

// ---- the question ----------------------------------------------------------------------------

#[test]
fn the_question_lies_over_everything_until_it_is_answered() {
    let mut h = Harness::new();
    h.view = VoiceView {
        ask: true,
        heard_while: "You are heard only while you hold V.".to_owned(),
        ..VoiceView::default()
    };
    h.build(OPEN);
    let ours = |target: &Target| {
        matches!(
            target,
            Target::Voice(VoiceTarget::Agree | VoiceTarget::Refuse | VoiceTarget::Nothing)
        )
    };
    assert!(h.screen.hits.iter().all(|(_, target)| ours(target)));
    assert!(h.screen.wants_voice(), "the client goes on filling it in");
    assert!(!h.screen.voice_keys_count());
    // Clicks beside it, letters, and the Enter that switched the mod on do nothing.
    h.click_at((100.0, 100.0), 0, OPEN + 1);
    h.key(KEY_RETURN, None, OPEN + 2);
    h.key(KEY_V, Some('v'), OPEN + 3);
    assert_eq!(h.actions(), Vec::new());
    assert!(!h.screen.searching());
    h.click(VoiceTarget::Agree, OPEN + 4);
    assert_eq!(h.actions(), [VoiceAction::Agree]);
}

#[test]
fn the_question_by_keyboard() {
    let asked = || {
        let mut h = Harness::new();
        h.view.ask = true;
        h.view.on = false;
        h.build(OPEN);
        h
    };
    let mut h = asked();
    assert_eq!(h.key(KEY_ESCAPE, None, OPEN), KeyOutcome::Handled);
    assert_eq!(h.actions(), [VoiceAction::Refuse]);
    for (keys, answer) in [
        (&[KEY_TAB][..], VoiceAction::Refuse),
        (&[KEY_TAB, KEY_TAB], VoiceAction::Agree),
        (&[KEY_RIGHT], VoiceAction::Agree),
        (&[KEY_RIGHT, KEY_LEFT], VoiceAction::Refuse),
    ] {
        let mut h = asked();
        for key in keys {
            h.key(*key, None, OPEN);
        }
        assert_eq!(h.actions(), Vec::new());
        h.key(KEY_RETURN, None, OPEN);
        assert_eq!(h.actions(), [answer], "{keys:?}");
    }
}

// ---- people ----------------------------------------------------------------------------------

#[test]
fn a_persons_volume_is_dragged_and_the_last_one_counts() {
    let mut h = Harness::on(VoicePage::People);
    h.drag(VoiceSlider::Person(1), 0.75, OPEN + 1);
    assert_eq!(h.actions(), [person_action(1, 150, false)]);
    h.drag(VoiceSlider::Person(9), 0.0, OPEN + 2);
    assert_eq!(h.actions(), [person_action(9, 0, false)]);
    // A right click puts it back.
    let (grab, _) = h.slider(VoiceSlider::Person(9));
    h.click_at(grab.center(), 1, OPEN + 3);
    assert_eq!(h.actions(), [person_action(9, 100, false)]);
    // At 100% there is nothing to put back.
    let (grab, _) = h.slider(VoiceSlider::Person(3));
    h.click_at(grab.center(), 1, OPEN + 4);
    assert_eq!(h.actions(), Vec::new());
}

#[test]
fn somebody_is_muted_with_their_volume_kept() {
    let mut h = Harness::on(VoicePage::People);
    h.click(VoiceTarget::PersonMute(9), OPEN + 1);
    assert_eq!(h.actions(), [person_action(9, 40, true)]);
    h.view.people[3].muted = true;
    h.build(OPEN + 2);
    h.click(VoiceTarget::PersonMute(9), OPEN + 3);
    assert_eq!(h.actions(), [person_action(9, 40, false)]);
}

#[test]
fn window_3_shows_the_picked_person_and_what_can_be_done() {
    let mut h = Harness::on(VoicePage::People);
    assert!(!h.shows(VoiceTarget::PersonReset(9)));
    h.click(VoiceTarget::Person(9), OPEN + 1);
    // Somebody who is away: only what is set for them. "Forget them" is the way back to 100%.
    assert!(!h.shows(VoiceTarget::Invite(5, 9)));
    h.click(VoiceTarget::PersonReset(9), OPEN + 2);
    assert_eq!(h.actions(), [person_action(9, 100, false)]);
    // Somebody here: into the player's own groups, not into the server's.
    h.click(VoiceTarget::Person(1), OPEN + 3);
    assert!(!h.shows(VoiceTarget::Invite(6, 1)));
    h.click(VoiceTarget::Invite(5, 1), OPEN + 4);
    assert_eq!(h.actions(), [VoiceAction::Invite(5, 1)]);
    // Somebody who is in it already: out, or its owner, each with a second click.
    h.click(VoiceTarget::Person(2), OPEN + 5);
    assert!(!h.shows(VoiceTarget::Invite(5, 2)));
    h.click(VoiceTarget::TakeOut(5, 2), OPEN + 6);
    assert_eq!(h.actions(), Vec::new());
    h.click(VoiceTarget::TakeOut(5, 2), OPEN + 8);
    assert_eq!(h.actions(), [VoiceAction::TakeOut(5, 2)]);
    // Without groups on the server there is nothing about them.
    h.view.may.groups = false;
    h.build(OPEN + 9);
    assert!(!h.shows(VoiceTarget::TakeOut(5, 2)));
}

#[test]
fn the_arrow_keys_move_the_volume_under_the_pointer() {
    let mut h = Harness::on(VoicePage::People);
    let (grab, _) = h.slider(VoiceSlider::Person(1));
    let (x, y) = grab.center();
    h.with_input(OPEN + 1, |screen, input| screen.pointer_moved(x, y, input));
    h.key(KEY_RIGHT, None, OPEN + 2);
    assert_eq!(h.actions(), [person_action(1, 105, false)]);
    h.view.people[0].percent = 3;
    h.build(OPEN + 3);
    h.key(KEY_LEFT, None, OPEN + 4);
    assert_eq!(h.actions(), [person_action(1, 0, false)]);
}

// ---- groups ----------------------------------------------------------------------------------

#[test]
fn a_group_offers_what_its_server_allows() {
    let mut h = Harness::on(VoicePage::Groups);
    // The server's group: talked to, not left and not changed.
    h.click(VoiceTarget::Group(6), OPEN + 1);
    assert!(!h.shows(VoiceTarget::Leave(6)));
    assert!(!h.shows(VoiceTarget::Form(Some(6))));
    h.click(VoiceTarget::TalkTo(6), OPEN + 2);
    assert_eq!(h.actions(), [VoiceAction::TalkTo(6)]);
    // The player's own.
    h.click(VoiceTarget::Group(5), OPEN + 3);
    assert!(h.shows(VoiceTarget::Form(Some(5))));
    assert!(h.shows(VoiceTarget::HandOver(5, 2)));
    assert!(h.shows(VoiceTarget::Invite(5, 1)));
    assert!(!h.shows(VoiceTarget::Invite(5, 9)), "not here");
    // Somebody else owns it now.
    h.view.groups[0].own = false;
    h.build(OPEN + 5);
    assert!(!h.shows(VoiceTarget::Form(Some(5))));
    assert!(!h.shows(VoiceTarget::HandOver(5, 2)));
    assert!(h.shows(VoiceTarget::Leave(5)));
    // A server where nobody makes groups.
    assert!(h.shows(VoiceTarget::Form(None)));
    h.view.may.create = false;
    h.build(OPEN + 6);
    assert!(!h.shows(VoiceTarget::Form(None)));
}

#[test]
fn a_group_is_left_with_a_second_click() {
    let mut h = Harness::on(VoicePage::Groups);
    h.click(VoiceTarget::Group(5), OPEN + 1);
    h.click(VoiceTarget::Leave(5), OPEN + 2);
    assert_eq!(h.actions(), Vec::new());
    // Too late: it asks again.
    h.build(OPEN + 60_000);
    h.click(VoiceTarget::Leave(5), OPEN + 60_001);
    assert_eq!(h.actions(), Vec::new());
    h.click(VoiceTarget::Leave(5), OPEN + 60_100);
    assert_eq!(h.actions(), [VoiceAction::Leave(5)]);
}

#[test]
fn a_new_group_needs_a_name_and_the_password_it_asks_for() {
    let mut h = Harness::on(VoicePage::Groups);
    h.click(VoiceTarget::Form(None), OPEN + 1);
    assert!(!h.shows(VoiceTarget::FormDone), "it has no name");
    h.key(KEY_RETURN, None, OPEN + 2);
    assert_eq!(h.actions(), Vec::new());
    h.click(VoiceTarget::Field(VoiceField::Name), OPEN + 3);
    h.type_text("  Night shift ", OPEN + 4);
    // Only an open group can have a password.
    assert!(!h.shows(VoiceTarget::FormPassword));
    h.click(VoiceTarget::FormOpen, OPEN + 5);
    h.click(VoiceTarget::FormPassword, OPEN + 6);
    assert!(!h.shows(VoiceTarget::FormDone), "the password is missing");
    h.click(VoiceTarget::Field(VoiceField::Password), OPEN + 7);
    h.type_text("moon", OPEN + 8);
    h.click(VoiceTarget::FormClosed, OPEN + 9);
    h.click(VoiceTarget::FormDone, OPEN + 10);
    let made = VoiceAction::Make {
        name: "Night shift".to_owned(),
        open: true,
        password: Password("moon".to_owned()),
        closed_circle: true,
    };
    assert_eq!(h.actions(), [made]);
}

/// Nothing has to be typed again when the server says no.
#[test]
fn the_form_stays_until_the_server_has_answered() {
    let mut h = Harness::on(VoicePage::Groups);
    let made = |name: &str| VoiceAction::Make {
        name: name.to_owned(),
        open: false,
        password: Password::default(),
        closed_circle: false,
    };
    h.click(VoiceTarget::Form(None), OPEN + 1);
    h.type_text("Builders", OPEN + 2);
    h.key(KEY_RETURN, None, OPEN + 3);
    assert_eq!(h.actions(), [made("Builders")]);
    // While the server thinks about it, a second click asks for nothing.
    assert!(!h.shows(VoiceTarget::FormDone));
    h.view.answer = "There is a group with this name".to_owned();
    h.view.answers += 1;
    h.build(OPEN + 5);
    assert!(h.shows(VoiceTarget::FormDone), "changed and tried again");
    h.click(VoiceTarget::Field(VoiceField::Name), OPEN + 6);
    h.type_text(" 2", OPEN + 7);
    h.click(VoiceTarget::FormDone, OPEN + 8);
    assert_eq!(h.actions(), [made("Builders 2")]);
    h.view.answer.clear();
    h.view.answer_good = true;
    h.view.answers += 1;
    h.build(OPEN + 10);
    assert!(!h.shows(VoiceTarget::FormCancel), "done");
}

#[test]
fn a_changed_group_keeps_its_password_when_none_is_typed() {
    let mut h = Harness::on(VoicePage::Groups);
    h.view.groups[0].open = true;
    h.view.groups[0].password = true;
    h.build(OPEN + 1);
    h.click(VoiceTarget::Group(5), OPEN + 2);
    h.click(VoiceTarget::Form(Some(5)), OPEN + 3);
    h.click(VoiceTarget::FormDone, OPEN + 4);
    let change = |with_password| VoiceAction::Change {
        group: 5,
        name: "Builders".to_owned(),
        open: true,
        password: Password::default(),
        with_password,
        closed_circle: false,
    };
    assert_eq!(h.actions(), [change(true)]);
    h.view.answers += 1;
    h.build(OPEN + 5);
    h.click(VoiceTarget::FormPassword, OPEN + 6);
    h.click(VoiceTarget::FormDone, OPEN + 7);
    assert_eq!(h.actions(), [change(false)]);
}

#[test]
fn a_closed_circle_needs_a_server_that_has_them() {
    let mut h = Harness::on(VoicePage::Groups);
    h.view.may.closed_circles = false;
    h.build(OPEN + 1);
    h.click(VoiceTarget::Form(None), OPEN + 2);
    assert!(!h.shows(VoiceTarget::FormClosed));
    assert!(h.shows(VoiceTarget::FormOpen));
}

#[test]
fn a_group_with_a_password_asks_for_it_first() {
    let mut h = Harness::on(VoicePage::Groups);
    h.click(VoiceTarget::Join(7), OPEN + 1);
    assert_eq!(h.actions(), Vec::new());
    assert!(!h.screen.voice_keys_count(), "the password is typed now");
    h.type_text("moon", OPEN + 2);
    h.key(KEY_RETURN, None, OPEN + 3);
    let join = VoiceAction::Join(7, Password("moon".to_owned()));
    assert_eq!(h.actions(), [join]);
    // Nothing is left of it.
    assert_eq!(h.screen.voice.join, Password::default());
    // Without one, a click is enough.
    h.view.groups[2].password = false;
    h.build(OPEN + 5);
    h.click(VoiceTarget::Join(7), OPEN + 6);
    assert_eq!(h.actions(), [VoiceAction::Join(7, Password::default())]);
}

#[test]
fn a_password_never_shows() {
    let secret = Password("moon".to_owned());
    for action in [
        VoiceAction::Join(7, secret.clone()),
        VoiceAction::Make {
            name: "Builders".to_owned(),
            open: true,
            password: secret,
            closed_circle: false,
        },
    ] {
        assert!(!format!("{action:?}").contains("moon"));
    }
    for field in [VoiceField::Password, VoiceField::Join] {
        assert_eq!(shown(field, "moon"), "\u{2022}\u{2022}\u{2022}\u{2022}");
    }
    assert_eq!(shown(VoiceField::Name, "moon"), "moon");
}

#[test]
fn an_invitation_is_accepted_or_declined() {
    let mut h = Harness::on(VoicePage::Groups);
    let invitation = |group, name: &str| VoiceInvitation {
        group,
        name: name.to_owned(),
        inviter: "Sasha".to_owned(),
    };
    h.view.invitations = vec![invitation(11, "Miners"), invitation(12, "Divers")];
    h.build(OPEN + 1);
    h.click(VoiceTarget::Accept(12), OPEN + 2);
    h.click(VoiceTarget::Decline(11), OPEN + 3);
    let answers = [
        VoiceAction::Answer(12, true),
        VoiceAction::Answer(11, false),
    ];
    assert_eq!(h.actions(), answers);
}

/// Who joins a group, makes one or accepts an invitation wants to see it next: window 3 shows it
/// without another click.
#[test]
fn window_3_shows_the_group_that_the_player_got_into() {
    let mut h = Harness::on(VoicePage::Groups);
    let mine = |id, name: &str| VoiceGroup {
        id,
        name: name.to_owned(),
        member: true,
        may_talk: true,
        may_leave: true,
        count: 1,
        percent: 100,
        ..VoiceGroup::default()
    };
    h.view.groups[2].password = false;
    h.build(OPEN + 1);
    h.click(VoiceTarget::Join(7), OPEN + 2);
    assert_eq!(h.screen.voice.group, Some(7));
    // A new one stands on the list when the server has answered.
    h.click(VoiceTarget::Form(None), OPEN + 4);
    h.type_text("Miners", OPEN + 5);
    h.key(KEY_RETURN, None, OPEN + 6);
    h.view.groups.push(mine(8, "Miners"));
    h.view.answer_good = true;
    h.view.answers += 1;
    h.build(OPEN + 7);
    assert_eq!(h.screen.voice.group, Some(8));
    assert!(h.shows(VoiceTarget::Leave(8)));
    // The group of an invitation comes a little after the click.
    h.view.invitations = vec![VoiceInvitation {
        group: 9,
        name: "Divers".to_owned(),
        inviter: "Sasha".to_owned(),
    }];
    h.build(OPEN + 8);
    h.click(VoiceTarget::Accept(9), OPEN + 9);
    h.view.invitations.clear();
    h.build(OPEN + 11);
    assert_eq!(h.screen.voice.group, Some(8), "it is not there yet");
    h.view.groups.push(mine(9, "Divers"));
    h.build(OPEN + 12);
    assert_eq!(h.screen.voice.group, Some(9));
    // A group that nobody asked for doesn't take the place of what the player reads.
    h.view.groups.push(mine(10, "Blue team"));
    h.build(OPEN + 13);
    assert_eq!(h.screen.voice.group, Some(9));
    // Nor does one that comes after the server said no.
    h.click(VoiceTarget::Form(None), OPEN + 14);
    h.type_text("Divers", OPEN + 15);
    h.key(KEY_RETURN, None, OPEN + 16);
    h.view.answer_good = false;
    h.view.answers += 1;
    h.build(OPEN + 17);
    h.view.groups.push(mine(11, "Green team"));
    h.build(OPEN + 18);
    assert_eq!(h.screen.voice.group, Some(9));
}

/// A group that goes away while the player looks at it takes window 3's content with it.
#[test]
fn a_group_that_is_gone_is_no_longer_picked() {
    let mut h = Harness::on(VoicePage::Groups);
    h.click(VoiceTarget::Group(5), OPEN + 1);
    h.click(VoiceTarget::Form(Some(5)), OPEN + 2);
    h.view.groups.remove(0);
    h.build(OPEN + 4);
    assert!(!h.shows(VoiceTarget::FormDone));
    assert!(!h.shows(VoiceTarget::Leave(5)));
    assert_eq!(h.screen.voice.group, None);
}

// ---- how it stands ---------------------------------------------------------------------------

#[test]
fn without_a_voice_chat_only_the_people_with_a_volume_are_left() {
    let mut h = Harness::on(VoicePage::People);
    h.view = VoiceView {
        on: true,
        status: "This server has no voice chat".to_owned(),
        people: vec![person(9, "Alex", VoicePlace::Away)],
        ..VoiceView::default()
    };
    h.build(OPEN + 1);
    assert!(h.shows(VoiceTarget::Person(9)));
    h.screen.open_voice(VoicePage::Groups);
    h.build(OPEN + 2);
    assert!(!h.shows(VoiceTarget::Form(None)));
    // Switched off, the screen offers to switch it on.
    h.view.on = false;
    h.build(OPEN + 3);
    h.click(VoiceTarget::TurnOn, OPEN + 4);
    assert_eq!(h.actions(), [VoiceAction::TurnOn]);
}

/// Who mutes everyone is muted too: the first switch shows it, and switches both off again.
#[test]
fn the_mute_switches_ask_for_the_opposite_of_what_is_true() {
    let mut h = Harness::on(VoicePage::People);
    h.click(VoiceTarget::Mute, OPEN + 1);
    h.click(VoiceTarget::MuteEveryone, OPEN + 2);
    let both = [VoiceAction::Mute(true), VoiceAction::MuteEveryone(true)];
    assert_eq!(h.actions(), both);
    h.view.deafened = true;
    h.build(OPEN + 3);
    h.click(VoiceTarget::Mute, OPEN + 4);
    h.click(VoiceTarget::MuteEveryone, OPEN + 5);
    let both = [VoiceAction::Mute(false), VoiceAction::MuteEveryone(false)];
    assert_eq!(h.actions(), both);
}

// ---- sound and microphone --------------------------------------------------------------------

#[test]
fn devices_are_picked_from_the_list_and_kept_in_the_mods_settings() {
    let mut h = Harness::on(VoicePage::Microphone);
    h.click(VoiceTarget::Input(2), OPEN + 1);
    assert_eq!(h.text(options::INPUT_DEVICE), "Headset");
    h.click(VoiceTarget::Input(0), OPEN + 2);
    assert_eq!(h.text(options::INPUT_DEVICE), "");
    h.click(VoiceTarget::LookForDevices, OPEN + 3);
    assert_eq!(h.actions(), [VoiceAction::LookForDevices]);
    h.screen.open_voice(VoicePage::Sound);
    h.build(OPEN + 6);
    h.click(VoiceTarget::Output(1), OPEN + 7);
    assert_eq!(h.text(options::OUTPUT_DEVICE), "Speakers");
    // The chosen one is unplugged: it stays chosen, for when it comes back.
    h.view.outputs.remove(0);
    h.build(OPEN + 9);
    assert!(h.shows(VoiceTarget::Output(1)));
    assert!(!h.shows(VoiceTarget::Output(2)));
    assert_eq!(h.text(options::OUTPUT_DEVICE), "Speakers");
}

/// The mod's own settings have the devices too, each with its list under it.
#[test]
fn a_device_is_picked_in_the_mods_settings() {
    let mut h = Harness::new();
    let m = mod_index(&h.settings).expect("the mod");
    let o = h.settings.catalog()[m]
        .option_index(options::INPUT_DEVICE)
        .expect("a setting");
    h.screen.select(m);
    h.build(OPEN);
    let row = |h: &Harness| {
        let mut hits = h.screen.hits.iter();
        hits.any(|(_, target)| *target == Target::Device(m, o))
    };
    assert!(row(&h), "the microphone is one of the settings");
    assert!(!h.shows(VoiceTarget::Input(0)) && !h.screen.wants_devices());
    let press = |h: &mut Harness, ms| {
        h.with_input(ms, |screen, input| {
            screen.activate(Target::Device(m, o), 0, input);
        });
        h.build(ms + 1);
    };
    press(&mut h, OPEN + 1);
    assert!(h.screen.wants_devices() && h.screen.wants_voice());
    assert!(h.shows(VoiceTarget::Input(0)), "the usual one is first");
    h.click(VoiceTarget::Input(2), OPEN + 3);
    assert_eq!(h.text(options::INPUT_DEVICE), "Headset");
    h.build(OPEN + 5);
    assert!(!h.shows(VoiceTarget::Input(0)), "picked: the list closes");
    // Escape closes the list, not the menu, and so does another mod.
    press(&mut h, OPEN + 6);
    assert_eq!(h.key(KEY_ESCAPE, None, OPEN + 8), KeyOutcome::Handled);
    assert!(!h.screen.wants_devices());
    press(&mut h, OPEN + 9);
    h.screen.select(m + 1);
    assert!(!h.screen.wants_devices());
}

#[test]
fn the_microphone_test_is_started_and_stopped() {
    let mut h = Harness::on(VoicePage::Microphone);
    h.click(VoiceTarget::Test(VoiceTest::Level), OPEN + 1);
    assert_eq!(h.actions(), [VoiceAction::Test(VoiceTest::Level)]);
    h.view.microphone.test = VoiceTest::Level;
    h.build(OPEN + 2);
    h.click(VoiceTarget::Test(VoiceTest::Hear), OPEN + 3);
    assert_eq!(h.actions(), [VoiceAction::Test(VoiceTest::Hear)]);
    h.view.microphone.test = VoiceTest::Hear;
    h.build(OPEN + 4);
    h.click(VoiceTarget::Test(VoiceTest::Off), OPEN + 5);
    assert_eq!(h.actions(), [VoiceAction::Test(VoiceTest::Off)]);
}

/// With voice activation the threshold is a line on the meter. Push to talk has none.
#[test]
fn the_threshold_is_moved_on_the_meter() {
    let mut h = Harness::on(VoicePage::Microphone);
    let is_line =
        |target: &VoiceTarget| matches!(target, VoiceTarget::Slider(VoiceSlider::Threshold, _));
    assert!(h.hit(is_line).is_none());
    let activation = OptionValue::Choice(options::VOICE_ACTIVATION);
    h.settings
        .set_value(options::ID, options::ACTIVATION, activation);
    h.build(OPEN + 1);
    h.drag(VoiceSlider::Threshold, 0.25, OPEN + 2);
    let threshold = h.settings.f32(options::ID, options::THRESHOLD);
    assert!((threshold + 45.0).abs() < 0.51, "{threshold} dB");
}

/// The two pages show every setting of the mod that is about them: nobody has to look for it in
/// two places.
#[test]
fn the_pages_have_the_mods_settings() {
    let mut h = Harness::new();
    let m = mod_index(&h.settings).expect("the mod");
    let descriptor = h.settings.catalog()[m];
    // With voice activation, so that its own settings show too.
    let activation = OptionValue::Choice(options::VOICE_ACTIVATION);
    h.settings
        .set_value(options::ID, options::ACTIVATION, activation);
    let mut seen: Vec<&str> = Vec::new();
    for page in [VoicePage::Sound, VoicePage::Microphone] {
        h.screen.open_voice(page);
        h.build(OPEN);
        let rows = h.screen.nav.iter().flatten();
        let settings = rows.filter_map(|row| nav_option(row.enter));
        seen.extend(settings.map(|(_, option)| descriptor.options[option].id));
    }
    let elsewhere = [
        options::OPEN_SCREEN,
        // Drawn as lists of the devices there are.
        options::INPUT_DEVICE,
        options::OUTPUT_DEVICE,
        // About the HUD and the chat.
        options::NAME_ICON,
        options::SHOW_SILENT,
        options::NOTICES,
    ];
    for option in descriptor.options {
        let looks = option.id.starts_with("text_") || option.id.starts_with("background");
        if !looks && !elsewhere.contains(&option.id) {
            assert!(seen.contains(&option.id), "{} is on no page", option.id);
        }
    }
}
