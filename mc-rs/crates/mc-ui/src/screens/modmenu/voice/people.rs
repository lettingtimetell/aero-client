//! The People page: everybody with a volume and a mute button; window 3 shows the picked one.

use super::super::paint::{css, white, Fill, Painter, Rect};
use super::super::ModMenuScreen;
use super::draw::{draw_speaker, Body, Can, BAD, BUTTON_H, GOOD, NOTE};
use super::{
    VoiceField, VoiceGroup, VoicePerson, VoicePlace, VoiceSilence, VoiceSlider, VoiceTarget,
    VoiceView,
};

/// The sections of the list.
const PLACES: [(VoicePlace, &str); 4] = [
    (VoicePlace::Near, "Near you"),
    (VoicePlace::Group, "In your groups"),
    (VoicePlace::Here, "Elsewhere"),
    (VoicePlace::Away, "Not here"),
];

/// The width of a volume slider in a row.
const SLIDER_W: f32 = 78.0;

impl VoiceView {
    /// The player's groups that `player` is in.
    fn shared_groups(&self, player: u16) -> impl Iterator<Item = &VoiceGroup> {
        self.groups
            .iter()
            .filter(move |group| group.members.iter().any(|member| member.0 == player))
    }
}

/// What the line under somebody's name says.
fn line(person: &VoicePerson, view: &VoiceView) -> String {
    let why = match person.silence {
        _ if person.muted => "Muted by you",
        VoiceSilence::Server => "Muted by the server",
        VoiceSilence::Everyone => "Has muted everyone",
        VoiceSilence::Microphone => "Microphone muted",
        VoiceSilence::None if person.level.is_some() => "Talking",
        VoiceSilence::None => "",
    };
    if !why.is_empty() {
        return why.to_owned();
    }
    let groups: Vec<&str> = person
        .id
        .into_iter()
        .flat_map(|id| view.shared_groups(id))
        .map(|group| group.name.as_str())
        .collect();
    if groups.is_empty() {
        format!("Volume {}%", person.percent)
    } else {
        format!("In {}", groups.join(", "))
    }
}

/// The dot before a name: lit while they talk, larger when they are louder.
fn draw_talking(painter: &mut Painter<'_>, (x, y): (f32, f32), s: f32, level: Option<f32>) {
    if let Some(level) = level {
        let glow = (3.4 + 4.6 * level.clamp(0.0, 1.0)) * s;
        painter.circle(x, y, glow, css(140, 230, 160, 0.28));
        painter.circle(x, y, 3.2 * s, GOOD);
    } else {
        painter.circle(x, y, 2.6 * s, white(0.22));
    }
}

impl ModMenuScreen {
    /// What stands above a list while something keeps the voice chat from working. Returns the
    /// y below it.
    pub(super) fn voice_note(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        y: f32,
        view: &VoiceView,
    ) -> f32 {
        let s = body.area.s;
        if !view.on {
            let text = "Voice Chat is off. With it you talk to other players on servers that have \
                        a voice chat.";
            let y = body.paragraph(text, y, 12.0, white(0.72)) + 8.0 * s;
            let at = (body.area.x + 4.0 * s, y);
            self.voice_button(body, at, "Turn on", Can::Yes, VoiceTarget::TurnOn);
            return y + (BUTTON_H + 14.0) * s;
        }
        if view.connected {
            if view.silenced.is_empty() {
                return y;
            }
            return body.paragraph(&view.silenced, y, 12.0, NOTE) + 10.0 * s;
        }
        let y = body.paragraph(&view.status, y, 12.0, white(0.80)) + 4.0 * s;
        let text = if view.help.is_empty() {
            "On a server with voice chat you see here who is near you and who is in your groups."
        } else {
            &view.help
        };
        body.paragraph(text, y, 11.0, white(0.55)) + 12.0 * s
    }

    /// Window 2.
    pub(super) fn voice_people(&mut self, body: &mut Body<'_, '_, '_>, view: &VoiceView) -> f32 {
        let s = body.area.s;
        let top = body.area.y;
        let mut y = self.voice_note(body, top, view);
        if !view.people.is_empty() {
            y = self.voice_text_field(body, y, "Find somebody", VoiceField::Filter);
        }
        let mut found = 0;
        for (place, title) in PLACES {
            let listed: Vec<&VoicePerson> = view
                .people
                .iter()
                .filter(|person| person.place == place && self.voice_finds(&person.name))
                .collect();
            if listed.is_empty() {
                continue;
            }
            found += listed.len();
            y = body.section(title, y);
            for person in listed {
                y = self.voice_person_row(body, y, view, person);
            }
            y += 7.0 * s;
        }
        if found == 0 && !view.people.is_empty() {
            y = body.paragraph("Nobody has that name.", y, 12.0, white(0.6));
        } else if view.connected && view.people.iter().all(|p| p.place == VoicePlace::Away) {
            let text = "Nobody else is in the voice chat near you or in your groups.";
            y = body.paragraph(text, y, 12.0, white(0.6));
        }
        y
    }

    fn voice_person_row(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        y: f32,
        view: &VoiceView,
        person: &VoicePerson,
    ) -> f32 {
        let s = body.area.s;
        let account = person.account;
        let picked = self.voice.person == Some(account);
        let mute = VoiceTarget::PersonMute(account);
        let row = self.voice_row(body, y, picked, VoiceTarget::Person(account), Some(mute));
        let (_, middle) = row.center();
        let quiet = person.muted || person.percent == 0;
        let level = person.level.filter(|_| !quiet);
        draw_talking(body.painter, (row.x + 13.0 * s, middle), s, level);
        let button = row.right() - 19.0 * s;
        let track = Rect::new(
            button - (22.0 + SLIDER_W) * s,
            middle - 2.0 * s,
            SLIDER_W * s,
            4.0 * s,
        );
        let room = track.x - 14.0 * s - (row.x + 24.0 * s);
        let name = white(if quiet { 0.55 } else { 0.97 });
        let under = if level.is_some() { GOOD } else { white(0.55) };
        let text = line(person, view);
        self.voice_two_lines(body, row, room, (&person.name, name), (&text, under));
        let alpha = body.painter.alpha;
        if person.muted {
            body.painter.alpha *= 0.4;
        }
        self.voice_small_slider(body, track, person.percent, VoiceSlider::Person(account));
        body.painter.alpha = alpha;
        let tip = if person.muted {
            "Hear them again"
        } else {
            "Mute them"
        };
        let r = self.voice_icon_button(body, (button, middle), person.muted, tip, mute);
        let waves = (!quiet).then(|| level.unwrap_or(0.3));
        draw_speaker(body.painter, r.center(), s, white(0.92), waves);
        Self::voice_below(row, s)
    }

    fn voice_picked_person<'v>(&self, view: &'v VoiceView) -> Option<&'v VoicePerson> {
        let account = self.voice.person?;
        view.people.iter().find(|person| person.account == account)
    }

    /// Window 3's title bar.
    pub(super) fn voice_person_title(&self, view: &VoiceView) -> (String, String) {
        let Some(person) = self.voice_picked_person(view) else {
            return ("Nobody picked".to_owned(), "Volume and groups".to_owned());
        };
        let place = match person.place {
            VoicePlace::Near => "Near you",
            VoicePlace::Group => "In your group",
            VoicePlace::Here => "In the voice chat",
            VoicePlace::Away => "Not in the voice chat now",
        };
        (person.name.clone(), place.to_owned())
    }

    /// Window 3: the picked person.
    pub(super) fn voice_person(&mut self, body: &mut Body<'_, '_, '_>, view: &VoiceView) -> f32 {
        let s = body.area.s;
        let mut y = body.area.y;
        let Some(person) = self.voice_picked_person(view) else {
            let text = "Pick somebody to change how loud they are for you, to mute them or to \
                        invite them to a group. Only you hear the difference. It is kept for \
                        every server.";
            return body.paragraph(text, y, 12.0, white(0.6));
        };
        let account = person.account;
        let color = if person.level.is_some() && !person.muted {
            GOOD
        } else {
            white(0.72)
        };
        y = body.paragraph(&line(person, view), y, 12.0, color) + 6.0 * s;
        let slider = VoiceSlider::Person(account);
        y = self.voice_volume(body, y, "Volume for you", person.percent, slider);
        let note = "You don't hear them. They are not told.";
        let mute = VoiceTarget::PersonMute(account);
        y = self.voice_switch(body, y, "Mute", note, person.muted, Can::Yes, mute);
        let away = person.place == VoicePlace::Away;
        if person.muted || person.percent != 100 {
            let label = if away { "Forget them" } else { "Back to 100%" };
            let at = (body.area.x + 4.0 * s, y + 2.0 * s);
            self.voice_button(body, at, label, Can::Yes, VoiceTarget::PersonReset(account));
            y += (BUTTON_H + 12.0) * s;
        }
        match person.id {
            Some(player) if view.may.groups => self.voice_person_groups(body, y, view, player),
            _ => y,
        }
    }

    /// The player's groups, seen from somebody: invite them, remove them, make them the owner.
    fn voice_person_groups(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        y: f32,
        view: &VoiceView,
        player: u16,
    ) -> f32 {
        let s = body.area.s;
        let mut y = body.section("Your groups", y + 4.0 * s);
        let mut any = false;
        for group in view.groups.iter().filter(|group| group.member) {
            let inside = group.members.iter().any(|member| member.0 == player);
            // Only the server puts people into its own groups.
            if group.by_server && !inside {
                continue;
            }
            any = true;
            let mut x = body.area.x + 4.0 * s;
            if inside {
                y = body.paragraph(&format!("In {}", group.name), y, 12.0, white(0.86)) + 2.0 * s;
                if !group.own {
                    y += 4.0 * s;
                    continue;
                }
                let take_out = VoiceTarget::TakeOut(group.id, player);
                x = self.voice_button(body, (x, y), "Remove", Can::Yes, take_out) + 7.0 * s;
                let hand_over = VoiceTarget::HandOver(group.id, player);
                self.voice_button(body, (x, y), "Make owner", Can::Yes, hand_over);
            } else {
                let label = format!("Invite to {}", group.name);
                let invite = VoiceTarget::Invite(group.id, player);
                self.voice_button(body, (x, y), &label, Can::Yes, invite);
            }
            y += (BUTTON_H + 8.0) * s;
        }
        if !any {
            let text = "You are in no group of your own. Make one on the Groups page to talk to \
                        them from anywhere.";
            y = body.paragraph(text, y, 11.0, white(0.55));
        }
        self.voice_answer(body, y + 4.0 * s, view)
    }

    /// What came of the last request.
    pub(super) fn voice_answer(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        y: f32,
        view: &VoiceView,
    ) -> f32 {
        if view.answer.is_empty() {
            return y;
        }
        let color = if view.answer_good { GOOD } else { BAD };
        body.paragraph(&view.answer, y, 12.0, color) + 8.0 * body.area.s
    }
}

/// A card behind something that is no row.
pub(super) fn draw_card(painter: &mut Painter<'_>, rect: Rect, s: f32) {
    painter.round_rect(rect, 13.0 * s, Fill::Solid(white(0.07)));
    painter.round_rect_stroke(rect, 13.0 * s, 1.0, 0.5, white(0.24));
}
