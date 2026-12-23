//! The Sound menu: a mute and a volume for each channel of the replay and, below them, for each
//! person who speaks in its voice chat, with "Only" to hear one of them alone.
//!
//! The people come from the client ([`ReplayViewerOverlay::set_voices`]), every frame while the
//! menu is open: it shows who is talking. What is clicked goes back as [`ViewerEvent`]s.

use super::super::icons::{self, Icon};
use super::super::style::{self, fade, styles, Fonts, Tip, ACCENT, ACCENT_TEXT};
use super::{ReplayViewerOverlay, Target, ViewerEvent};
use crate::screens::modmenu::glass::{GlassFrame, GlassRect};
use crate::screens::modmenu::paint::{white, Fill, Painter, Rect};

/// The channels: label, and the tip of one the replay lacks.
const CHANNELS: [(&str, &str); super::SOUND_CHANNELS] = [
    ("Game sound", ""),
    ("Microphone", "This replay has no microphone track"),
    ("Desktop audio", "This replay has no desktop audio"),
    ("Voice chat", "Nobody speaks in this replay's voice chat"),
];

/// Design pixels: the menu's width without and with people, its rows, and the lines between its
/// parts.
const WIDTH: f32 = 330.0;
const WIDTH_PEOPLE: f32 = 400.0;
const ROW: f32 = 40.0;
const PERSON_ROW: f32 = 34.0;
const LINE: f32 = 11.0;
const PAD: f32 = 6.0;
/// The most people at once; the wheel shows the others.
const MOST_ROWS: usize = 8;

/// Somebody who speaks in the replay.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplayPerson {
    /// The number the events call them by.
    pub id: u16,
    /// Their name in the replay.
    pub name: String,
    /// They are not heard now.
    pub muted: bool,
    /// Their volume, 1 = 100%.
    pub volume: f32,
    /// Only they are heard.
    pub only: bool,
    /// Not heard because the microphone's channel has the same voice.
    pub in_microphone: bool,
    /// How loud they talk now, 0 to 1; `None` while they are silent.
    pub talking: Option<f32>,
}

/// The replay's voice chat.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplayVoiceChat {
    /// Everybody who speaks, in the menu's order.
    pub people: Vec<ReplayPerson>,
    /// Voices nearby are heard where the recorded player was, not from the camera.
    pub from_player: bool,
    /// The replay shows who is talking.
    pub shows_talking: bool,
}

impl ReplayVoiceChat {
    /// How many of the people are heard.
    pub(super) fn heard(&self) -> usize {
        let heard = |person: &&ReplayPerson| !person.muted && person.volume > 0.0;
        self.people.iter().filter(heard).count()
    }
}

/// What can be clicked among the people, each by their place in the list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Voice {
    Mute(usize),
    Only(usize),
    Down(usize),
    Up(usize),
    /// Heard where the recorded player was, or from the camera.
    FromPlayer(bool),
    ShowTalking,
}

/// 5% steps from 0% to 200%, as the Replay mod's sliders.
pub(super) fn steps(volume: f32) -> f32 {
    ((volume * 20.0).round() / 20.0).clamp(0.0, 2.0)
}

impl ReplayViewerOverlay {
    /// Who speaks in the replay, and how they are heard now.
    pub fn set_voices(&mut self, voices: ReplayVoiceChat) {
        self.voices = voices;
    }

    /// Whether the Sound menu is open: then it wants [`Self::set_voices`] every frame.
    #[must_use]
    pub fn shows_sound_menu(&self) -> bool {
        self.sound_menu
    }

    /// Something among the people was clicked. The list here follows at once, the client's comes
    /// with the next frame.
    pub(super) fn voice_clicked(&mut self, voice: Voice) {
        let (Voice::Mute(place) | Voice::Only(place) | Voice::Down(place) | Voice::Up(place)) =
            voice
        else {
            match voice {
                Voice::FromPlayer(from_player) => {
                    self.voices.from_player = from_player;
                    self.events.push(ViewerEvent::VoicesFromPlayer(from_player));
                }
                _ => {
                    self.voices.shows_talking = !self.voices.shows_talking;
                    let shows = self.voices.shows_talking;
                    self.events.push(ViewerEvent::ShowTalking(shows));
                }
            }
            return;
        };
        let Some(person) = self.voices.people.get_mut(place) else {
            return;
        };
        match voice {
            Voice::Only(_) => {
                let only = (!person.only).then_some(person.id);
                for person in &mut self.voices.people {
                    person.only = only == Some(person.id);
                }
                self.events.push(ViewerEvent::OnlyPerson(only));
                return;
            }
            Voice::Mute(_) => person.muted = !person.muted,
            Voice::Down(_) => person.volume = steps(person.volume - 0.05),
            _ => person.volume = steps(person.volume + 0.05),
        }
        self.events.push(ViewerEvent::Person {
            id: person.id,
            muted: person.muted,
            volume: person.volume,
        });
    }

    /// The wheel over the open menu: the people above or below.
    pub(super) fn scroll_people(&mut self, delta: f32) {
        let last = self.voices.people.len().saturating_sub(self.people_shown);
        self.people_from = if delta > 0.0 {
            self.people_from.saturating_sub(1)
        } else {
            (self.people_from + 1).min(last)
        };
    }

    /// The menu, above its button.
    pub(super) fn draw_sound_menu(
        &mut self,
        painter: &mut Painter<'_>,
        fonts: &mut Fonts<'_>,
        glass: &mut GlassFrame,
        (bar, button): (Rect, Rect),
        s: f32,
        alpha: f32,
    ) {
        let people = self.voices.people.len();
        // Above the controls, below the top edge.
        let room = (bar.y - 22.0 * s) / s;
        let channels = ROW * CHANNELS.len() as f32 + 2.0 * PAD;
        let settings = LINE + ROW + PERSON_ROW;
        let (w, h) = if people == 0 {
            self.people_shown = 0;
            (WIDTH, channels)
        } else {
            let fits = (room - channels - LINE - settings) / PERSON_ROW;
            self.people_shown = people.min((fits.max(1.0) as usize).min(MOST_ROWS));
            let list = LINE + PERSON_ROW * self.people_shown as f32;
            (WIDTH_PEOPLE, channels + list + settings)
        };
        self.people_from = self.people_from.min(people - self.people_shown);
        let (w, h) = (w * s, h * s);
        let menu = Rect::new((button.right() - w).max(bar.x), bar.y - h - 10.0 * s, w, h);
        glass.rects.push(GlassRect {
            rect: [menu.x, menu.y, menu.w, menu.h],
            radius: 14.0 * s,
            alpha,
        });
        style::panel(painter, menu, 14.0 * s, 0.0, s);
        self.hits.push(menu, Target::SoundMenu, None);
        let mut y = menu.y + PAD * s;
        for channel in 0..CHANNELS.len() {
            self.draw_channel(painter, fonts, menu, y + ROW * 0.5 * s, channel, s);
            y += ROW * s;
        }
        if people == 0 {
            return;
        }
        y = line(painter, menu, y, s);
        let top = y;
        for place in self.people_from..self.people_from + self.people_shown {
            self.draw_person(painter, fonts, menu, y + PERSON_ROW * 0.5 * s, place, s);
            y += PERSON_ROW * s;
        }
        if self.people_shown < people {
            // How far down the list is.
            let track = Rect::new(menu.right() - 7.0 * s, top, 3.0 * s, y - top);
            let part = |rows: usize| track.h * rows as f32 / people as f32;
            let thumb = Rect::new(
                track.x,
                track.y + part(self.people_from),
                track.w,
                part(self.people_shown),
            );
            painter.round_rect(track, 1.5 * s, Fill::Solid(white(0.08)));
            painter.round_rect(thumb, 1.5 * s, Fill::Solid(white(0.45)));
        }
        y = line(painter, menu, y, s);
        self.draw_voice_settings(painter, fonts, menu, y, s);
    }

    /// One channel: its switch, its name and its volume.
    fn draw_channel(
        &mut self,
        painter: &mut Painter<'_>,
        fonts: &mut Fonts<'_>,
        menu: Rect,
        cy: f32,
        channel: usize,
        s: f32,
    ) {
        let (label, missing) = CHANNELS[channel];
        let present = self.has_channel(channel);
        let (muted, volume) = self.sound[channel];
        // The switch: on = heard.
        let sw = Rect::new(menu.x + 16.0 * s, cy - 10.0 * s, 38.0 * s, 20.0 * s);
        let row = Rect::new(menu.x + 8.0 * s, cy - 16.0 * s, 190.0 * s, 32.0 * s);
        let hover = present && row.contains(self.cursor.0, self.cursor.1);
        let on = if present && !muted { 1.0 } else { 0.0 };
        style::switch(painter, sw, on, hover, !present);
        fonts.shadowed_mid(
            painter,
            label,
            sw.right() + 10.0 * s,
            cy,
            styles::body(s),
            white(if present { 0.92 } else { 0.4 }),
            s,
        );
        let tip = if present {
            Tip::new(if muted { "Unmute" } else { "Mute" }, None)
        } else {
            Tip::new(missing, None)
        };
        self.hits.push(row, Target::SoundMute(channel), Some(tip));
        let (minus, plus) =
            self.draw_volume(painter, fonts, (menu, cy), volume, (present, muted), s);
        if present {
            self.hits.push(minus, Target::SoundDown(channel), None);
            self.hits.push(plus, Target::SoundUp(channel), None);
        }
    }

    /// `- 100% +` at the right edge of a row; where the two buttons are.
    fn draw_volume(
        &self,
        painter: &mut Painter<'_>,
        fonts: &mut Fonts<'_>,
        (menu, cy): (Rect, f32),
        volume: f32,
        (present, muted): (bool, bool),
        s: f32,
    ) -> (Rect, Rect) {
        let side = 26.0 * s;
        let plus = Rect::new(menu.right() - 14.0 * s - side, cy - side * 0.5, side, side);
        let minus = Rect::new(plus.x - 58.0 * s - side, plus.y, side, side);
        for (rect, text) in [(minus, "-"), (plus, "+")] {
            let hover = present && rect.contains(self.cursor.0, self.cursor.1);
            let fill = if hover { 0.18 } else { 0.08 };
            painter.round_rect(rect, 8.0 * s, Fill::Solid(white(fill)));
            let tw = fonts.width(text, styles::button(s));
            fonts.shadowed_mid(
                painter,
                text,
                rect.x + (rect.w - tw) * 0.5,
                cy,
                styles::button(s),
                white(if present { 0.95 } else { 0.4 }),
                s,
            );
        }
        let percent = format!("{}%", (volume * 100.0).round() as i32);
        let tw = fonts.width(&percent, styles::button(s));
        fonts.shadowed_mid(
            painter,
            &percent,
            minus.right() + (plus.x - minus.right() - tw) * 0.5,
            cy,
            styles::button(s),
            white(if present && !muted { 0.95 } else { 0.45 }),
            s,
        );
        (minus, plus)
    }

    /// One person: a switch, their name, a speaker while they talk, "Only" and their volume.
    fn draw_person(
        &mut self,
        painter: &mut Painter<'_>,
        fonts: &mut Fonts<'_>,
        menu: Rect,
        cy: f32,
        place: usize,
        s: f32,
    ) {
        let person = self.voices.people[place].clone();
        // The whole channel can be off: then nobody is heard, whatever is set here.
        let heard = !person.muted && !self.sound[super::SOUND_CHANNELS - 1].0;
        let sw = Rect::new(menu.x + 16.0 * s, cy - 9.0 * s, 34.0 * s, 18.0 * s);
        let look = (true, person.muted);
        let (minus, plus) = self.draw_volume(painter, fonts, (menu, cy), person.volume, look, s);

        let only = Rect::new(minus.x - 56.0 * s, cy - 12.0 * s, 46.0 * s, 24.0 * s);
        let hover = only.contains(self.cursor.0, self.cursor.1);
        let fill = if person.only {
            fade(ACCENT, 0.8)
        } else {
            white(if hover { 0.18 } else { 0.08 })
        };
        painter.round_rect(only, 8.0 * s, Fill::Solid(fill));
        let small = styles::small(s);
        let tw = fonts.width("Only", small);
        fonts.shadowed_mid(
            painter,
            "Only",
            only.x + (only.w - tw) * 0.5,
            cy,
            small,
            white(if person.only { 1.0 } else { 0.85 }),
            s,
        );

        let row = Rect::new(
            menu.x + 8.0 * s,
            cy - 15.0 * s,
            only.x - 6.0 * s - (menu.x + 8.0 * s),
            30.0 * s,
        );
        let hover = row.contains(self.cursor.0, self.cursor.1);
        style::switch(
            painter,
            sw,
            f32::from(u8::from(!person.muted)),
            hover,
            false,
        );
        let x = sw.right() + 10.0 * s;
        let mark = 18.0 * s;
        let name = fonts.ellipsize(&person.name, styles::body(s), row.right() - x - mark);
        let lit = if heard { 0.92 } else { 0.5 };
        let w = fonts.shadowed_mid(painter, &name, x, cy, styles::body(s), white(lit), s);
        if let Some(level) = person.talking {
            let strength = if heard { 0.45 + 0.55 * level } else { 0.35 };
            icons::draw(
                painter,
                Icon::Speaker,
                (x + w + 4.0 * s + mark * 0.5, cy),
                15.0 * s,
                1.6 * s,
                fade(ACCENT_TEXT, strength),
            );
        }
        let tip = if person.in_microphone {
            "The microphone channel has this voice already"
        } else if person.muted {
            "Unmute"
        } else {
            "Mute"
        };
        let only_tip = if person.only {
            "Hear everybody again"
        } else {
            "Hear only this person"
        };
        for (rect, voice, tip) in [
            (row, Voice::Mute(place), Some(tip)),
            (only, Voice::Only(place), Some(only_tip)),
            (minus, Voice::Down(place), None),
            (plus, Voice::Up(place), None),
        ] {
            let tip = tip.map(|tip| Tip::new(tip, None));
            self.hits.push(rect, Target::Voice(voice), tip);
        }
    }

    /// Whose ears hear the voices, and whether the replay shows who talks.
    fn draw_voice_settings(
        &mut self,
        painter: &mut Painter<'_>,
        fonts: &mut Fonts<'_>,
        menu: Rect,
        y: f32,
        s: f32,
    ) {
        let cy = y + ROW * 0.5 * s;
        let label = styles::body(s);
        fonts.shadowed_mid(
            painter,
            "Voices heard from",
            menu.x + 16.0 * s,
            cy,
            label,
            white(0.92),
            s,
        );
        let w = 188.0 * s;
        let choice = Rect::new(menu.right() - 14.0 * s - w, cy - 15.0 * s, w, 30.0 * s);
        let hover = style::segment_at(choice, 2, s, self.cursor);
        let labels = [(None, "Camera"), (None, "Player")];
        let selected = usize::from(self.voices.from_player);
        let parts = style::segmented(painter, fonts, choice, &labels, selected, hover, &[], s);
        let tips = [
            "Voices nearby come from where people are in the picture",
            "Voices nearby sound as the player who recorded heard them",
        ];
        for ((part, tip), from_player) in parts.into_iter().zip(tips).zip([false, true]) {
            let target = Target::Voice(Voice::FromPlayer(from_player));
            self.hits.push(part, target, Some(Tip::new(tip, None)));
        }

        let cy = y + (ROW + PERSON_ROW * 0.5) * s;
        let sw = Rect::new(menu.x + 16.0 * s, cy - 9.0 * s, 34.0 * s, 18.0 * s);
        let row = Rect::new(menu.x + 8.0 * s, cy - 15.0 * s, menu.w - 16.0 * s, 30.0 * s);
        let hover = row.contains(self.cursor.0, self.cursor.1);
        let on = f32::from(u8::from(self.voices.shows_talking));
        style::switch(painter, sw, on, hover, false);
        fonts.shadowed_mid(
            painter,
            "Show who is talking",
            sw.right() + 10.0 * s,
            cy,
            label,
            white(0.92),
            s,
        );
        let tip = Tip::new("A speaker beside the names, and the list of voices", None);
        self.hits
            .push(row, Target::Voice(Voice::ShowTalking), Some(tip));
    }
}

/// A thin line between two parts of the menu; where the next part begins.
fn line(painter: &mut Painter<'_>, menu: Rect, y: f32, s: f32) -> f32 {
    let at = Rect::new(
        menu.x + 14.0 * s,
        (y + LINE * 0.5 * s).round(),
        menu.w - 28.0 * s,
        1.0,
    );
    painter.rect(at, white(0.14));
    y + LINE * s
}
