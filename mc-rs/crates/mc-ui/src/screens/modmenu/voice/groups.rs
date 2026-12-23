//! The Groups page: invitations, the player's groups and the open ones; window 3 shows the
//! picked group, or the form for a new one.

use super::super::paint::{white, Rect};
use super::super::ModMenuScreen;
use super::draw::{draw_microphone, Body, Can, BAD, BUTTON_H, GOOD};
use super::people::draw_card;
use super::{
    Form, VoiceField, VoiceGroup, VoiceInvitation, VoicePlace, VoiceSlider, VoiceTarget, VoiceView,
};

/// The width of a group's volume slider in its row.
const SLIDER_W: f32 = 78.0;
/// From so many groups on the list has a search field.
const MANY: usize = 8;

const CLOSED_CIRCLE: &str =
    "Its members don't hear people near them who are not in the group, and \
                             those people don't hear them.";

/// Beside the name of whoever owns a group.
const OWNER: &str = "(owner)";

fn people(count: usize) -> String {
    if count == 1 {
        "1 person".to_owned()
    } else {
        format!("{count} people")
    }
}

/// What the line under a group's name says.
fn line(group: &VoiceGroup) -> String {
    let mut line = people(group.count);
    for (is, what) in [
        (group.own, "you own it"),
        (group.by_server, "by the server"),
        (group.closed_circle, "closed circle"),
        (group.password && !group.member, "password"),
        (group.member && !group.may_talk, "you only listen"),
    ] {
        if is {
            line.push_str(", ");
            line.push_str(what);
        }
    }
    line
}

impl ModMenuScreen {
    /// Window 2.
    pub(super) fn voice_groups(&mut self, body: &mut Body<'_, '_, '_>, view: &VoiceView) -> f32 {
        let s = body.area.s;
        let top = body.area.y;
        let mut y = self.voice_note(body, top, view);
        if !view.connected {
            return y;
        }
        // What the server answered belongs beside what the player did: mostly in window 3.
        if self.voice.form.is_none() && self.voice_picked_group(view).is_none() {
            y = self.voice_answer(body, y, view);
        }
        if !view.invitations.is_empty() {
            y = body.section("Invitations", y);
            for invitation in &view.invitations {
                y = self.voice_invitation(body, y, invitation);
            }
            y += 6.0 * s;
        }
        if view.groups.len() > MANY {
            y = self.voice_text_field(body, y, "Find a group", VoiceField::Filter);
        }
        for (member, title) in [(true, "Your groups"), (false, "Open groups")] {
            let listed: Vec<&VoiceGroup> = view
                .groups
                .iter()
                .filter(|group| group.member == member && self.voice_finds(&group.name))
                .collect();
            if listed.is_empty() {
                continue;
            }
            y = body.section(title, y);
            for group in listed {
                y = self.voice_group_row(body, y, group);
            }
            y += 7.0 * s;
        }
        if !view.may.groups {
            if view.groups.is_empty() {
                y = body.paragraph("This server has no groups.", y, 12.0, white(0.6));
            }
            return y;
        }
        if view.groups.is_empty() {
            let text = "The people in a group hear each other from anywhere, also in another \
                        world.";
            y = body.paragraph(text, y, 12.0, white(0.6)) + 8.0 * s;
        }
        let can = if view.may.create {
            Can::Yes
        } else {
            Can::No("This server doesn't let you make groups.")
        };
        let at = (body.area.x + 4.0 * s, y + 4.0 * s);
        self.voice_button(body, at, "New group", can, VoiceTarget::Form(None));
        y + (BUTTON_H + 8.0) * s
    }

    fn voice_invitation(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        y: f32,
        invitation: &VoiceInvitation,
    ) -> f32 {
        let area = body.area;
        let s = area.s;
        let card = Rect::new(area.x, y, area.w, 44.0 * s);
        draw_card(body.painter, card, s);
        let no = Self::voice_button_width(body, "Decline");
        let join = Self::voice_button_width(body, "Join");
        let top = card.y + (card.h - BUTTON_H * s) * 0.5;
        let x = card.right() - no - join - 15.0 * s;
        let text = format!("{} invites you", invitation.inviter);
        let left = Rect::new(card.x - 10.0 * s, card.y, card.w, card.h);
        let room = x - 8.0 * s - (left.x + 24.0 * s);
        let (name, under) = (white(0.97), white(0.6));
        self.voice_two_lines(body, left, room, (&invitation.name, name), (&text, under));
        let accept = VoiceTarget::Accept(invitation.group);
        let next = self.voice_button(body, (x, top), "Join", Can::Yes, accept) + 6.0 * s;
        let decline = VoiceTarget::Decline(invitation.group);
        self.voice_button(body, (next, top), "Decline", Can::Yes, decline);
        Self::voice_below(card, s)
    }

    fn voice_group_row(&mut self, body: &mut Body<'_, '_, '_>, y: f32, group: &VoiceGroup) -> f32 {
        let s = body.area.s;
        let id = group.id;
        let picked = self.voice.form.is_none() && self.voice.group == Some(id);
        let talk = (group.member && group.may_talk).then_some(VoiceTarget::TalkTo(id));
        let row = self.voice_row(body, y, picked, VoiceTarget::Group(id), talk);
        let (_, middle) = row.center();
        let left = Rect::new(row.x - 10.0 * s, row.y, row.w, row.h);
        let from = left.x + 24.0 * s;
        let words = line(group);
        let (name, under) = (white(0.97), white(0.55));
        if !group.member {
            let w = Self::voice_button_width(body, "Join");
            let x = row.right() - w - 9.0 * s;
            let texts = ((group.name.as_str(), name), (words.as_str(), under));
            self.voice_two_lines(body, left, x - 8.0 * s - from, texts.0, texts.1);
            let at = (x, middle - BUTTON_H * 0.5 * s);
            self.voice_button(body, at, "Join", Can::Yes, VoiceTarget::Join(id));
            return Self::voice_below(row, s);
        }
        let button = row.right() - 19.0 * s;
        let track = Rect::new(
            button - (22.0 + SLIDER_W) * s,
            middle - 2.0 * s,
            SLIDER_W * s,
            4.0 * s,
        );
        let room = track.x - 14.0 * s - from;
        self.voice_two_lines(body, left, room, (&group.name, name), (&words, under));
        self.voice_small_slider(body, track, group.percent, VoiceSlider::Group(id));
        if group.may_talk {
            let tip = if group.talk {
                "You talk to this group"
            } else {
                "Talk to this group"
            };
            let target = VoiceTarget::TalkTo(id);
            let r = self.voice_icon_button(body, (button, middle), group.talk, tip, target);
            let color = if group.talk { GOOD } else { white(0.75) };
            draw_microphone(body.painter, r.center(), s, color);
        }
        Self::voice_below(row, s)
    }

    fn voice_picked_group<'v>(&self, view: &'v VoiceView) -> Option<&'v VoiceGroup> {
        let id = self.voice.group?;
        view.groups.iter().find(|group| group.id == id)
    }

    /// Window 3's title bar.
    pub(super) fn voice_group_title(&self, view: &VoiceView) -> (String, String) {
        if let Some(form) = &self.voice.form {
            let title = if form.group.is_some() {
                "Change the group"
            } else {
                "New group"
            };
            return (title.to_owned(), "Who may join, who hears it".to_owned());
        }
        match self.voice_picked_group(view) {
            Some(group) => (group.name.clone(), line(group)),
            None => ("Nothing picked".to_owned(), "A group's details".to_owned()),
        }
    }

    /// Window 3: the form, or the picked group.
    pub(super) fn voice_group(&mut self, body: &mut Body<'_, '_, '_>, view: &VoiceView) -> f32 {
        let y = body.area.y;
        if !view.connected {
            return y;
        }
        if let Some(form) = self.voice.form.clone() {
            return self.voice_form(body, y, view, &form);
        }
        let Some(group) = self.voice_picked_group(view) else {
            let text = "Pick a group to see who is in it, or make a new one. Its members hear \
                        each other from anywhere, also in another world.";
            return body.paragraph(text, y, 12.0, white(0.6));
        };
        if group.member {
            self.voice_own_group(body, y, view, group)
        } else {
            self.voice_open_group(body, y, view, group)
        }
    }

    /// An open group that the player is not in.
    fn voice_open_group(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        y: f32,
        view: &VoiceView,
        group: &VoiceGroup,
    ) -> f32 {
        let s = body.area.s;
        let mut y = y;
        if group.closed_circle {
            let text = format!("A closed circle. {CLOSED_CIRCLE}");
            y = body.paragraph(&text, y, 11.0, white(0.6)) + 8.0 * s;
        }
        if group.password {
            y = body.section("Password", y);
            y = self.voice_text_field(body, y, "Type the password", VoiceField::Join);
        }
        let can = if group.password && self.voice.join.0.is_empty() {
            Can::No("This group has a password.")
        } else {
            Can::Yes
        };
        let at = (body.area.x + 4.0 * s, y + 2.0 * s);
        self.voice_button(body, at, "Join", can, VoiceTarget::Join(group.id));
        self.voice_answer(body, y + (BUTTON_H + 12.0) * s, view)
    }

    /// A group that the player is in.
    fn voice_own_group(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        y: f32,
        view: &VoiceView,
        group: &VoiceGroup,
    ) -> f32 {
        let s = body.area.s;
        let id = group.id;
        let can = if group.may_talk {
            Can::Yes
        } else {
            Can::No("You only listen in this group.")
        };
        let talk = VoiceTarget::TalkTo(id);
        let note = "The group that hears you when you talk to a group.";
        let mut y = self.voice_switch(body, y, "Talk to this group", note, group.talk, can, talk);
        let slider = VoiceSlider::Group(id);
        y = self.voice_volume(body, y, "Volume for you", group.percent, slider);
        if group.closed_circle {
            let text = format!("A closed circle. {CLOSED_CIRCLE}");
            y = body.paragraph(&text, y + 2.0 * s, 11.0, white(0.6)) + 6.0 * s;
        }
        y = body.section("Who is in it", y + 2.0 * s);
        let you = if group.own { OWNER } else { "" };
        y = self.voice_member(body, y, ("You", you), &[]);
        for (player, name, owns) in &group.members {
            let what = if *owns { OWNER } else { "" };
            let actions: &[(&str, VoiceTarget)] = &[
                ("Remove", VoiceTarget::TakeOut(id, *player)),
                ("Make owner", VoiceTarget::HandOver(id, *player)),
            ];
            let actions = if group.own { actions } else { &[] };
            y = self.voice_member(body, y, (name.as_str(), what), actions);
        }
        if !group.by_server {
            let outside: Vec<(u16, &str)> = view
                .people
                .iter()
                .filter(|person| person.place != VoicePlace::Away)
                .filter_map(|person| Some((person.id?, person.name.as_str())))
                .filter(|(player, _)| !group.members.iter().any(|member| member.0 == *player))
                .collect();
            if !outside.is_empty() {
                y = body.section("Invite", y + 2.0 * s);
            }
            for (player, name) in outside {
                let invite = [("Invite", VoiceTarget::Invite(id, player))];
                y = self.voice_member(body, y, (name, ""), &invite);
            }
        }
        y = self.voice_answer(body, y + 6.0 * s, view);
        let mut x = body.area.x + 4.0 * s;
        if group.own {
            let change = VoiceTarget::Form(Some(id));
            x = self.voice_button(body, (x, y), "Change", Can::Yes, change) + 7.0 * s;
        }
        let can = if group.may_leave {
            Can::Yes
        } else {
            Can::No("The server keeps you in this group.")
        };
        self.voice_button(body, (x, y), "Leave", can, VoiceTarget::Leave(id));
        y + (BUTTON_H + 8.0) * s
    }

    /// A line with somebody's name and what can be done about them.
    fn voice_member(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        y: f32,
        (name, what): (&str, &str),
        actions: &[(&str, VoiceTarget)],
    ) -> f32 {
        use super::super::text::TextStyle;
        let area = body.area;
        let s = area.s;
        let style = TextStyle::new(12.5 * s);
        let (_, h) = body.env.text.metrics(style);
        let line_h = 30.0 * s;
        let mut widths = 0.0;
        for (label, target) in actions {
            let label = if self.voice_armed(*target, body) {
                "Click to confirm"
            } else {
                label
            };
            widths += Self::voice_button_width(body, label) + 6.0 * s;
        }
        let left = area.x + 4.0 * s;
        let mut x = (area.right() - widths).max(left);
        let at = (left, y + (line_h - h) * 0.5);
        let w = body.fitted(name, at, x - 8.0 * s - left, style, white(0.86));
        if !what.is_empty() {
            let small = TextStyle::new(11.0 * s);
            let (_, small_h) = body.env.text.metrics(small);
            let from = left + w + 5.0 * s;
            let at = (from, y + (line_h - small_h) * 0.5);
            body.fitted(what, at, x - 6.0 * s - from, small, white(0.5));
        }
        for (label, target) in actions {
            let top = y + (line_h - BUTTON_H * s) * 0.5;
            x = self.voice_button(body, (x, top), label, Can::Yes, *target) + 6.0 * s;
        }
        y + line_h + 2.0 * s
    }

    fn voice_form(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        y: f32,
        view: &VoiceView,
        form: &Form,
    ) -> f32 {
        let s = body.area.s;
        let mut y = body.section("Name", y);
        y = self.voice_text_field(body, y, "Name of the group", VoiceField::Name);
        let note = "Everybody sees it in the list and can join. Otherwise people need an \
                    invitation.";
        let open = VoiceTarget::FormOpen;
        y = self.voice_switch(body, y, "Open", note, form.open, Can::Yes, open);
        if form.open {
            let note = "Don't take one that you use anywhere else.";
            let on = form.with_password;
            let password = VoiceTarget::FormPassword;
            y = self.voice_switch(body, y, "Password", note, on, Can::Yes, password);
            if form.asks_for_password() {
                let group = form
                    .group
                    .and_then(|id| view.groups.iter().find(|g| g.id == id));
                let empty = if group.is_some_and(|group| group.password) {
                    "Empty: as it was"
                } else {
                    "Type a password"
                };
                y = self.voice_text_field(body, y, empty, VoiceField::Password);
            }
        }
        let can = if view.may.closed_circles || form.closed_circle {
            Can::Yes
        } else {
            Can::No("This server has no closed circles.")
        };
        let closed = VoiceTarget::FormClosed;
        let on = form.closed_circle;
        y = self.voice_switch(body, y, "Closed circle", CLOSED_CIRCLE, on, can, closed);
        let can = form.missing(view).map_or(Can::Yes, Can::No);
        let label = if form.group.is_some() {
            "Save"
        } else {
            "Make the group"
        };
        y += 6.0 * s;
        let mut x = body.area.x + 4.0 * s;
        x = self.voice_button(body, (x, y), label, can, VoiceTarget::FormDone) + 7.0 * s;
        self.voice_button(body, (x, y), "Cancel", Can::Yes, VoiceTarget::FormCancel);
        y += (BUTTON_H + 10.0) * s;
        if !view.answer.is_empty() && !view.answer_good {
            y = body.paragraph(&view.answer, y, 12.0, BAD);
        }
        y
    }
}
