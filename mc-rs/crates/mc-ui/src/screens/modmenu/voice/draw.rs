//! What the Voice screen's pages are drawn with: window 1, the rows, buttons, switches, sliders
//! and fields. They look like the menu's own and record their hit regions the same way.

use super::super::layout::{draw_title, Area};
use super::super::paint::{black, css, white, Fill, Painter, Rect, Rgba};
use super::super::sidebar::NavBadge;
use super::super::state::{NavRow, Pane, Target, View};
use super::super::text::{TextStyle, Weight};
use super::super::widgets::{
    draw_badge, draw_focus_ring, draw_slider_track, draw_switch, draw_wrapped, fit_ellipsis,
    ms_since, shadowed, still_armed,
};
use super::super::{MenuEnv, ModMenuScreen};
use super::{VoiceField, VoicePage, VoicePlace, VoiceSlider, VoiceTarget, VoiceView, MOST_VOLUME};

/// The height of a row with two lines, and the gap under it (the mod rows' own).
pub(super) const ROW_H: f32 = 44.0;
const ROW_GAP: f32 = 3.0;
const ROW_RADIUS: f32 = 13.0;
/// A line with a label and a switch, a field or a small button.
const LINE_H: f32 = 32.0;
pub(super) const BUTTON_H: f32 = 26.0;
/// A slider's label and its track under it.
const SLIDER_H: f32 = 46.0;

/// Somebody talks, or an answer is good news.
pub(super) const GOOD: Rgba = css(140, 230, 160, 0.95);
/// Something doesn't work.
pub(super) const BAD: Rgba = css(255, 140, 120, 0.95);
/// What a player should know first.
pub(super) const NOTE: Rgba = css(255, 222, 168, 0.86);

/// A window's body while a page draws it.
pub(super) struct Body<'a, 'p, 'e> {
    pub(super) painter: &'a mut Painter<'p>,
    pub(super) env: &'a mut MenuEnv<'e>,
    pub(super) area: Area,
}

impl Body<'_, '_, '_> {
    /// Text with its top left corner at `(x, y)`; returns its width.
    pub(super) fn text(
        &mut self,
        text: &str,
        (x, y): (f32, f32),
        style: TextStyle,
        color: Rgba,
    ) -> f32 {
        shadowed(
            self.painter,
            self.env,
            text,
            x,
            y,
            style,
            color,
            self.area.s,
        )
    }

    /// Text shortened to `room`; returns its width.
    pub(super) fn fitted(
        &mut self,
        text: &str,
        at: (f32, f32),
        room: f32,
        style: TextStyle,
        color: Rgba,
    ) -> f32 {
        let text = fit_ellipsis(self.env, text, room.max(1.0), style);
        self.text(&text, at, style, color)
    }

    fn width(&mut self, text: &str, style: TextStyle) -> f32 {
        self.env.text.measure(text, style, self.env.mc_font)
    }

    /// Wrapped text over the body's width, `size` design pixels tall. Returns the y below it.
    pub(super) fn paragraph(&mut self, text: &str, y: f32, size: f32, color: Rgba) -> f32 {
        let Area { x, w, s, .. } = self.area;
        let inset = 4.0 * s;
        draw_wrapped(
            self.painter,
            self.env,
            text,
            x + inset,
            y,
            w - 2.0 * inset,
            TextStyle::new(size * s),
            color,
            s,
        )
    }

    /// A section's title, as the lists have them. Returns the y below it.
    pub(super) fn section(&mut self, title: &str, y: f32) -> f32 {
        let Area { x, s, .. } = self.area;
        let style = TextStyle::new(10.0 * s).weight(Weight::Bold).caps(0.16);
        self.text(title, (x + 4.0 * s, y + 5.0 * s), style, white(0.72));
        y + 24.0 * s
    }
}

/// How a button or a switch stands.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Can {
    /// It can be clicked.
    Yes,
    /// It can't, and this is why.
    No(&'static str),
}

impl ModMenuScreen {
    fn hovers(&self, hit: Option<Rect>) -> bool {
        self.drag.is_none() && hit.is_some_and(|r| r.contains(self.cursor.0, self.cursor.1))
    }

    /// The next row that a window records is the keyboard's.
    fn is_focused(&self, pane: Pane) -> bool {
        let p = pane.index();
        self.keyboard && self.pane == pane && self.cursors[p] == Some(self.nav[p].len())
    }

    /// Record a row for the arrow keys.
    fn record(&mut self, area: &Area, rect: Rect, enter: VoiceTarget, space: Option<VoiceTarget>) {
        self.nav[area.pane.index()].push(NavRow {
            enter: enter.into(),
            space: space.map(Target::from),
            span: area.span(rect.y, rect.bottom()),
        });
    }

    /// Window 1: how the voice chat stands, the pages, the mute switches, the way back.
    pub(in super::super) fn draw_voice_sidebar(
        &mut self,
        painter: &mut Painter<'_>,
        env: &mut MenuEnv<'_>,
        rect: Rect,
        s: f32,
    ) {
        let view = std::mem::take(&mut self.voice.view);
        draw_title(painter, env, rect, "Voice Chat", &view.status, 0.0, s);
        let area = self.begin_body(painter, rect, Pane::Sidebar, s);
        let active = self.view.unwrap_or(View::Voice(VoicePage::People));
        let mut y = area.y;
        for page in VoicePage::ALL {
            let here = |place: VoicePlace| place != VoicePlace::Away;
            let badge = match page {
                VoicePage::People if view.connected => NavBadge {
                    count: Some(view.people.iter().filter(|p| here(p.place)).count()),
                    warn: false,
                },
                VoicePage::Groups if view.connected => NavBadge {
                    count: Some(view.groups.iter().filter(|group| group.member).count()),
                    warn: !view.invitations.is_empty(),
                },
                _ => NavBadge::default(),
            };
            let entry = View::Voice(page);
            y = self.draw_entry(painter, env, entry, page.title(), badge, &area, y, active);
        }
        y = super::super::sidebar::draw_divider(painter, &area, y);
        let mut body = Body { painter, env, area };
        let silent = view.muted || view.deafened;
        let both = "Also mutes your microphone.";
        for (label, note, on, target) in [
            ("Mute microphone", "", silent, VoiceTarget::Mute),
            (
                "Mute everyone",
                both,
                view.deafened,
                VoiceTarget::MuteEveryone,
            ),
        ] {
            y = self.voice_switch(&mut body, y, label, note, on, Can::Yes, target);
        }
        let Body { painter, env, .. } = body;
        y = super::super::sidebar::draw_divider(painter, &area, y);
        let back = Target::Voice(VoiceTarget::Back);
        let label = "\u{2039}  Mods and settings";
        y = self.draw_entry_for(
            painter,
            env,
            back,
            label,
            NavBadge::default(),
            &area,
            y,
            false,
        );
        let reveal = self.nav_reveal(Pane::Sidebar);
        self.end_body(painter, Pane::Sidebar, area, y, reveal);
        self.voice.view = view;
    }

    /// Window 2 for `page`.
    pub(in super::super) fn draw_voice_list(
        &mut self,
        painter: &mut Painter<'_>,
        env: &mut MenuEnv<'_>,
        rect: Rect,
        s: f32,
        page: VoicePage,
    ) {
        let view = std::mem::take(&mut self.voice.view);
        let subtitle = match page {
            VoicePage::People => people_subtitle(&view),
            VoicePage::Groups => "Talk to each other from anywhere".to_owned(),
            VoicePage::Sound => "How loud voices are".to_owned(),
            VoicePage::Microphone => "What the others hear".to_owned(),
        };
        draw_title(painter, env, rect, page.title(), &subtitle, 0.0, s);
        let area = self.begin_body(painter, rect, Pane::List, s);
        let mut body = Body { painter, env, area };
        let y = match page {
            VoicePage::People => self.voice_people(&mut body, &view),
            VoicePage::Groups => self.voice_groups(&mut body, &view),
            VoicePage::Sound => self.voice_volumes(&mut body),
            VoicePage::Microphone => self.voice_microphone(&mut body, &view),
        };
        let reveal = self.nav_reveal(Pane::List);
        self.end_body(body.painter, Pane::List, area, y, reveal);
        self.voice.view = view;
    }

    /// Window 3 for `page`.
    pub(in super::super) fn draw_voice_details(
        &mut self,
        painter: &mut Painter<'_>,
        env: &mut MenuEnv<'_>,
        rect: Rect,
        s: f32,
        page: VoicePage,
    ) {
        let view = std::mem::take(&mut self.voice.view);
        let (title, subtitle) = match page {
            VoicePage::People => self.voice_person_title(&view),
            VoicePage::Groups => self.voice_group_title(&view),
            VoicePage::Sound => (
                "Rooms and devices".to_owned(),
                "How voices sound".to_owned(),
            ),
            VoicePage::Microphone => ("Talking".to_owned(), "When you are heard".to_owned()),
        };
        draw_title(painter, env, rect, &title, &subtitle, 0.0, s);
        let area = self.begin_body(painter, rect, Pane::Details, s);
        let mut body = Body { painter, env, area };
        let y = match page {
            VoicePage::People => self.voice_person(&mut body, &view),
            VoicePage::Groups => self.voice_group(&mut body, &view),
            VoicePage::Sound => self.voice_rooms(&mut body, &view),
            VoicePage::Microphone => self.voice_talking(&mut body),
        };
        let reveal = self.nav_reveal(Pane::Details);
        self.end_body(body.painter, Pane::Details, area, y, reveal);
        self.voice.view = view;
    }

    /// The frame of a row in a list, and its hit region. Returns the row's rectangle.
    pub(super) fn voice_row(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        y: f32,
        picked: bool,
        target: VoiceTarget,
        space: Option<VoiceTarget>,
    ) -> Rect {
        let area = body.area;
        let s = area.s;
        let row = Rect::new(area.x, y, area.w, ROW_H * s);
        let hit = area.hit(body.painter, row);
        let radius = ROW_RADIUS * s;
        let painter = &mut *body.painter;
        if picked {
            painter.round_rect_shadow(row, radius, [10.0 * s; 4], white(0.06));
            let fill = Fill::css_angle(row, 90.0, white(0.26), black(0.12));
            painter.round_rect(row, radius, fill);
            painter.round_rect_stroke(row, radius, 1.0, 0.5, white(0.54));
            painter.round_rect(
                Rect::new(row.x + 1.5 * s, row.y + 11.0 * s, 3.0 * s, row.h - 22.0 * s),
                1.5 * s,
                Fill::Solid(white(0.9)),
            );
        } else if self.hovers(hit) {
            painter.round_rect(row, radius, Fill::Solid(white(0.09)));
            painter.round_rect_stroke(row, radius, 1.0, 0.5, white(0.13));
        }
        if self.is_focused(area.pane) {
            draw_focus_ring(painter, row, radius, s);
        }
        if let Some(hit) = hit {
            self.hits.push((hit, target.into()));
        }
        self.record(&area, row, target, space);
        row
    }

    /// A row's name and the line under it, within `room`.
    pub(super) fn voice_two_lines(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        row: Rect,
        room: f32,
        (name, name_color): (&str, Rgba),
        (line, line_color): (&str, Rgba),
    ) {
        let s = body.area.s;
        let x = row.x + 24.0 * s;
        let style = TextStyle::new(13.0 * s).weight(Weight::Semibold);
        body.fitted(name, (x, row.y + 6.0 * s), room, style, name_color);
        let style = TextStyle::new(11.0 * s);
        body.fitted(line, (x, row.y + 25.0 * s), room, style, line_color);
    }

    /// The y below a row.
    pub(super) fn voice_below(row: Rect, s: f32) -> f32 {
        row.bottom() + ROW_GAP * s
    }

    /// A small slider for a volume in a row, 100 percent marked in its middle.
    pub(super) fn voice_small_slider(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        track: Rect,
        percent: u32,
        slider: VoiceSlider,
    ) {
        let s = body.area.s;
        self.volume_track(body, track, percent);
        let grab = Rect::new(
            track.x - 8.0 * s,
            track.y - 14.0 * s,
            track.w + 16.0 * s,
            track.h + 28.0 * s,
        );
        self.push_slider(body, track, grab, slider);
        if self.hovers(body.area.hit(body.painter, grab)) {
            self.set_tooltip(&format!("{percent}%"), self.cursor);
        }
    }

    fn volume_track(&self, body: &mut Body<'_, '_, '_>, track: Rect, percent: u32) {
        let s = body.area.s;
        let middle = (track.x + track.w * 0.5).round();
        body.painter.rect(
            Rect::new(middle, track.y - 3.0 * s, 1.0, track.h + 6.0 * s),
            white(0.34),
        );
        let t = percent.min(MOST_VOLUME) as f32 / MOST_VOLUME as f32;
        draw_slider_track(body.painter, track, t, Fill::Solid(white(0.78)), s);
    }

    fn push_slider(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        track: Rect,
        grab: Rect,
        slider: VoiceSlider,
    ) {
        if let Some(hit) = body.area.hit(body.painter, grab) {
            let (ox, oy) = body.painter.offset;
            let target = VoiceTarget::Slider(slider, track.offset(ox, oy));
            self.hits.push((hit, target.into()));
        }
    }

    /// A volume over the window's width: its label, its percentage, its slider.
    pub(super) fn voice_volume(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        y: f32,
        label: &str,
        percent: u32,
        slider: VoiceSlider,
    ) -> f32 {
        let area = body.area;
        let s = area.s;
        let row = Rect::new(area.x, y, area.w, SLIDER_H * s);
        let hover = self.hovers(area.hit(body.painter, row));
        if self.is_focused(area.pane) {
            draw_focus_ring(body.painter, row, 8.0 * s, s);
        }
        self.line_label(body, y, label, true);
        let text = format!("{percent}%");
        draw_badge(
            body.painter,
            body.env,
            &text,
            row.right() - 4.0 * s,
            y,
            LINE_H * s,
            s,
            hover,
            false,
        );
        let track = Rect::new(area.x + 6.0 * s, y + 34.0 * s, area.w - 12.0 * s, 4.0 * s);
        self.volume_track(body, track, percent);
        let grab = Rect::new(
            track.x - 6.0 * s,
            track.y - 10.0 * s,
            track.w + 12.0 * s,
            track.h + 20.0 * s,
        );
        self.push_slider(body, track, grab, slider);
        self.record(&area, row, VoiceTarget::Slider(slider, track), None);
        row.bottom() + 4.0 * s
    }

    fn line_label(&self, body: &mut Body<'_, '_, '_>, y: f32, label: &str, bright: bool) {
        let s = body.area.s;
        let style = TextStyle::new(12.5 * s);
        let (_, h) = body.env.text.metrics(style);
        let at = (body.area.x + 4.0 * s, y + (LINE_H * s - h) * 0.5);
        body.text(label, at, style, white(if bright { 0.86 } else { 0.45 }));
    }

    /// A switch with its label, and `note` under it. A switch that can't be used says why when
    /// the pointer is on it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn voice_switch(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        y: f32,
        label: &str,
        note: &str,
        on: bool,
        can: Can,
        target: VoiceTarget,
    ) -> f32 {
        let area = body.area;
        let s = area.s;
        let line = Rect::new(area.x, y, area.w, LINE_H * s);
        let hit = area.hit(body.painter, line);
        let hover = self.hovers(hit);
        let usable = can == Can::Yes;
        if usable && self.is_focused(area.pane) {
            draw_focus_ring(body.painter, line, 8.0 * s, s);
        }
        self.line_label(body, y, label, usable);
        let switch = Rect::new(
            line.right() - 36.0 * s,
            y + (LINE_H - 18.0) * 0.5 * s,
            32.0 * s,
            18.0 * s,
        );
        let alpha = body.painter.alpha;
        if !usable {
            body.painter.alpha *= 0.45;
        }
        let knob = if on { 1.0 } else { 0.0 };
        draw_switch(body.painter, switch, knob, hover && usable);
        body.painter.alpha = alpha;
        match can {
            Can::Yes => {
                if let Some(hit) = hit {
                    self.hits.push((hit, target.into()));
                }
                self.record(&area, line, target, Some(target));
            }
            Can::No(why) if hover => self.set_tooltip(why, self.cursor),
            Can::No(_) => {}
        }
        let bottom = line.bottom();
        if note.is_empty() {
            bottom
        } else {
            body.paragraph(note, bottom - 2.0 * s, 11.0, white(0.55)) + 6.0 * s
        }
    }

    /// Whether `target` waits for its second click.
    pub(super) fn voice_armed(&self, target: VoiceTarget, body: &Body<'_, '_, '_>) -> bool {
        self.voice
            .armed
            .is_some_and(|(armed, at)| armed == target && still_armed(at, body.env.now))
    }

    /// A button with its left edge at `x`. Returns its right edge.
    pub(super) fn voice_button(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        at: (f32, f32),
        label: &str,
        can: Can,
        target: VoiceTarget,
    ) -> f32 {
        let area = body.area;
        let s = area.s;
        let armed = self.voice_armed(target, body);
        let label = if armed { "Click to confirm" } else { label };
        let usable = can == Can::Yes;
        let h = BUTTON_H * s;
        let focused = usable && self.is_focused(area.pane);
        let r = self.draw_button(
            body.painter,
            body.env,
            label,
            at,
            h,
            usable,
            armed,
            None,
            &area,
        );
        if focused {
            draw_focus_ring(body.painter, r, 8.0 * s, s);
        }
        let hit = area.hit(body.painter, r);
        match can {
            Can::Yes => {
                if let Some(hit) = hit {
                    self.hits.push((hit, target.into()));
                }
                self.record(&area, r, target, None);
            }
            Can::No(why) if self.hovers(hit) => self.set_tooltip(why, self.cursor),
            Can::No(_) => {}
        }
        r.right()
    }

    /// How wide [`ModMenuScreen::voice_button`] draws `label`.
    pub(super) fn voice_button_width(body: &mut Body<'_, '_, '_>, label: &str) -> f32 {
        let s = body.area.s;
        body.width(label, TextStyle::new(11.5 * s).weight(Weight::Semibold)) + 22.0 * s
    }

    /// A small round button with a picture.
    pub(super) fn voice_icon_button(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        center: (f32, f32),
        lit: bool,
        tip: &str,
        target: VoiceTarget,
    ) -> Rect {
        let area = body.area;
        let s = area.s;
        let r = Rect::new(center.0 - 12.0 * s, center.1 - 12.0 * s, 24.0 * s, 24.0 * s);
        let hit = area.hit(body.painter, r);
        let hover = self.hovers(hit);
        let fill = match (lit, hover) {
            (true, true) => 0.34,
            (true, false) => 0.26,
            (false, true) => 0.18,
            (false, false) => 0.07,
        };
        let painter = &mut *body.painter;
        painter.round_rect(r, 8.0 * s, Fill::Solid(white(fill)));
        let border = white(if lit { 0.62 } else { 0.26 });
        painter.round_rect_stroke(r, 8.0 * s, 1.0, 0.5, border);
        if let Some(hit) = hit {
            self.hits.push((hit, target.into()));
        }
        if hover {
            self.set_tooltip(tip, self.cursor);
        }
        r
    }

    /// A text field over the window's width. A password shows as dots.
    pub(super) fn voice_text_field(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        y: f32,
        placeholder: &str,
        field: VoiceField,
    ) -> f32 {
        let area = body.area;
        let s = area.s;
        let r = Rect::new(area.x, y, area.w, LINE_H * s);
        let text = self
            .voice_field(field)
            .map_or_else(String::new, |value| shown(field, value));
        let since = self
            .voice
            .focus
            .and_then(|(focused, since)| (focused == field).then_some(since));
        let hit = area.hit(body.painter, r);
        let hover = self.hovers(hit);
        let (fill, border) = match (since.is_some(), hover) {
            (true, _) => (0.30, 0.70),
            (false, true) => (0.30, 0.40),
            (false, false) => (0.22, 0.24),
        };
        let radius = 10.0 * s;
        body.painter.round_rect(r, radius, Fill::Solid(black(fill)));
        body.painter
            .round_rect_stroke(r, radius, 1.0, 0.5, white(border));
        if self.is_focused(area.pane) {
            draw_focus_ring(body.painter, r, radius, s);
        }
        if let Some(hit) = hit {
            self.hits.push((hit, VoiceTarget::Field(field).into()));
        }
        let clears = field == VoiceField::Filter && !text.is_empty();
        let style = TextStyle::new(12.0 * s);
        let (_, h) = body.env.text.metrics(style);
        let room = r.w - (if clears { 44.0 } else { 20.0 }) * s;
        let (x, top) = (r.x + 10.0 * s, r.y + (r.h - h) * 0.5);
        let saved = body.painter.clip();
        let clip = Rect::new(x - s, r.y, room + 2.0 * s, r.h);
        let within = saved.map_or(clip, |saved| saved.intersect(&clip));
        body.painter.set_clip(Some(within));
        if text.is_empty() && since.is_none() {
            body.text(placeholder, (x, top), style, white(0.42));
        } else {
            // A long text shows its end, where the caret is.
            let start = x - (body.width(&text, style) - room).max(0.0);
            let end = start + body.text(&text, (start, top), style, white(0.95));
            let blinks = since.is_some_and(|since| {
                (ms_since(since, body.env.now) as u64 / 500).is_multiple_of(2)
            });
            if blinks {
                let caret = Rect::new(end + 1.0, top + s, s.max(1.0), h - 2.0 * s);
                body.painter.rect(caret, white(0.9));
            }
        }
        body.painter.set_clip(saved);
        self.record(&area, r, VoiceTarget::Field(field), None);
        if clears {
            let clear = Rect::new(r.right() - 28.0 * s, r.y, 24.0 * s, r.h);
            let hit = area.hit(body.painter, clear);
            let color = white(if self.hovers(hit) { 0.95 } else { 0.6 });
            let ((x, y), d) = (clear.center(), 3.5 * s);
            body.painter
                .line(x - d, y - d, x + d, y + d, 1.4 * s, color);
            body.painter
                .line(x - d, y + d, x + d, y - d, 1.4 * s, color);
            if let Some(hit) = hit {
                self.hits.push((hit, VoiceTarget::ClearFilter.into()));
            }
        }
        r.bottom() + 8.0 * s
    }

    /// Whether the search field lets `name` through.
    pub(super) fn voice_finds(&self, name: &str) -> bool {
        let wanted = self.voice.filter.trim().to_lowercase();
        wanted.is_empty() || name.to_lowercase().contains(&wanted)
    }

    /// One of several things to pick, with a dot at the picked one.
    pub(super) fn voice_choice(
        &mut self,
        body: &mut Body<'_, '_, '_>,
        y: f32,
        (label, note): (&str, &str),
        picked: bool,
        target: VoiceTarget,
    ) -> f32 {
        let area = body.area;
        let s = area.s;
        let line = Rect::new(area.x, y, area.w, 30.0 * s);
        let hit = area.hit(body.painter, line);
        if self.hovers(hit) {
            let radius = 9.0 * s;
            body.painter
                .round_rect(line, radius, Fill::Solid(white(0.09)));
        }
        if self.is_focused(area.pane) {
            draw_focus_ring(body.painter, line, 8.0 * s, s);
        }
        let (cx, cy) = (line.x + 13.0 * s, line.y + line.h * 0.5);
        let ring = Rect::new(cx - 6.0 * s, cy - 6.0 * s, 12.0 * s, 12.0 * s);
        let border = white(if picked { 0.9 } else { 0.45 });
        body.painter
            .round_rect_stroke(ring, 6.0 * s, 1.2 * s, 0.5, border);
        if picked {
            body.painter.circle(cx, cy, 3.2 * s, white(0.95));
        }
        let style = TextStyle::new(12.5 * s);
        let (_, h) = body.env.text.metrics(style);
        let small = TextStyle::new(11.0 * s);
        let note_w = if note.is_empty() {
            0.0
        } else {
            body.width(note, small) + 10.0 * s
        };
        let x = line.x + 27.0 * s;
        let room = line.right() - 8.0 * s - note_w - x;
        let color = white(if picked { 0.98 } else { 0.84 });
        body.fitted(label, (x, cy - h * 0.5), room, style, color);
        if !note.is_empty() {
            let (_, h) = body.env.text.metrics(small);
            let at = (line.right() - 8.0 * s - note_w + 10.0 * s, cy - h * 0.5);
            body.text(note, at, small, NOTE);
        }
        if let Some(hit) = hit {
            self.hits.push((hit, target.into()));
        }
        self.record(&area, line, target, None);
        line.bottom() + 2.0 * s
    }
}

/// What a field shows of its text: a password as dots.
pub(super) fn shown(field: VoiceField, value: &str) -> String {
    match field {
        VoiceField::Filter | VoiceField::Name => value.to_owned(),
        VoiceField::Password | VoiceField::Join => "\u{2022}".repeat(value.chars().count()),
    }
}

fn people_subtitle(view: &VoiceView) -> String {
    let here = view.people.iter().filter(|p| p.place != VoicePlace::Away);
    match (view.connected, here.count()) {
        (false, _) => "How loud each one is".to_owned(),
        (true, 0) => "Nobody else is here".to_owned(),
        (true, 1) => "1 other in the voice chat".to_owned(),
        (true, count) => format!("{count} others in the voice chat"),
    }
}

/// A loudspeaker, `level` 0 to 1 in its two waves, or crossed out.
pub(super) fn draw_speaker(
    painter: &mut Painter<'_>,
    (x, y): (f32, f32),
    s: f32,
    color: Rgba,
    level: Option<f32>,
) {
    let x = x - 2.0 * s;
    painter.rect(Rect::new(x - 5.0 * s, y - 2.0 * s, 3.0 * s, 4.0 * s), color);
    // The cone, a column at a time.
    let columns = 4;
    for column in 0..columns {
        let at = column as f32 * s;
        let half = 2.0 * s + at;
        let bar = Rect::new(x - 2.0 * s + at, y - half, s + 0.3, 2.0 * half);
        painter.rect(bar, color);
    }
    let edge = x + 2.5 * s;
    let Some(level) = level else {
        let d = 2.6 * s;
        let x = edge + 4.0 * s;
        painter.line(x - d, y - d, x + d, y + d, 1.3 * s, color);
        painter.line(x - d, y + d, x + d, y - d, 1.3 * s, color);
        return;
    };
    for (wave, from) in [(0_u8, 0.0), (1, 0.45)] {
        if level < from {
            continue;
        }
        let radius = (3.0 + 2.8 * f32::from(wave)) * s;
        let mut last = None;
        for step in -3_i8..=3 {
            let angle = f32::from(step) * 0.27;
            let point = (edge + angle.cos() * radius, y + angle.sin() * radius);
            if let Some((px, py)) = last {
                painter.line(px, py, point.0, point.1, 1.2 * s, color);
            }
            last = Some(point);
        }
    }
}

/// A microphone.
pub(super) fn draw_microphone(painter: &mut Painter<'_>, (x, y): (f32, f32), s: f32, color: Rgba) {
    let capsule = Rect::new(x - 2.4 * s, y - 6.5 * s, 4.8 * s, 8.0 * s);
    painter.round_rect(capsule, 2.4 * s, Fill::Solid(color));
    let mut last = None;
    for step in 0_u8..=8 {
        let angle = f32::from(step) * std::f32::consts::PI / 8.0;
        let point = (
            x + angle.cos() * 4.6 * s,
            y - 0.8 * s + angle.sin() * 4.6 * s,
        );
        if let Some((px, py)) = last {
            painter.line(px, py, point.0, point.1, 1.2 * s, color);
        }
        last = Some(point);
    }
    painter.line(x, y + 3.8 * s, x, y + 6.0 * s, 1.2 * s, color);
    painter.line(
        x - 2.6 * s,
        y + 6.2 * s,
        x + 2.6 * s,
        y + 6.2 * s,
        1.2 * s,
        color,
    );
}
