//! Voice Chat (`aero_voice`) on the HUD: the player's own microphone, and who is talking.
//!
//! * Both elements draw plain data ([`VoiceHud`], `HudData::voice`), not a voice chat's state, so
//!   a replay with voices can fill it as well. Without voice chat there is no data and nothing is
//!   drawn.
//! * The microphone is faint while the player is silent (or not there at all, by the mod's
//!   setting), green with its level and to whom the player talks while they are heard, and struck
//!   through in red while it is muted or can't work, with the reason beside it.
//! * The list has a speaker per person, whose waves follow how loud they are and whose color says
//!   how they are heard ([`VoiceKind::color`]): the same speaker as beside their name in the
//!   world. A list that hangs from the bottom of the screen grows upwards.
//! * The pictures are drawn pixel by pixel like the font. Texts are measured only when they change.

use std::fmt::Write as _;

use mc_mods::mods::aero_voice::{ID, MICROPHONE_ELEMENT, SHOW_SILENT, TALKING_ELEMENT};
use mc_mods::{HudAnchor, ModSettings};

use crate::font::FontRenderer;
use crate::modhud::{HudCtx, HudElement, HudTextStyle};
use crate::widget::{DrawList, UiTexture};

/// What Voice Chat shows (`HudData::voice`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VoiceHud {
    /// The player's own microphone; `None` where there is no voice chat.
    pub microphone: Option<VoiceMicrophone>,
    /// Who is heard now, the one who began first at the front.
    pub talking: Vec<VoiceTalker>,
}

/// The player's own microphone.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VoiceMicrophone {
    /// How it is.
    pub state: VoiceMicrophoneState,
    /// To whom the player talks, or what is wrong; may be empty.
    pub text: String,
    /// How loud the player is while they are heard, 0 to 1.
    pub level: f32,
}

/// The states of the player's own microphone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceMicrophoneState {
    /// Ready, and the player says nothing.
    #[default]
    Silent,
    /// The player only listens: it is closed.
    Listening,
    /// The player switched it on: whatever they say is heard.
    On,
    /// The player is heard.
    Talking,
    /// The player muted it.
    Muted,
    /// The player muted everyone, and the microphone with them.
    EveryoneMuted,
    /// It does not work now: muted by the server, no device, no connection.
    Trouble,
}

impl VoiceMicrophoneState {
    /// Nothing the player has to know: shown faintly, or not at all.
    fn is_quiet(self) -> bool {
        matches!(
            self,
            VoiceMicrophoneState::Silent | VoiceMicrophoneState::Listening
        )
    }
}

/// Somebody who is heard.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VoiceTalker {
    /// Their name.
    pub name: String,
    /// What stands after the name: the group, or that they whisper. May be empty.
    pub how: String,
    /// Why they are heard.
    pub kind: VoiceKind,
    /// How loud they are, 0 to 1.
    pub level: f32,
}

/// Why somebody is heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VoiceKind {
    /// They are near.
    #[default]
    Nearby,
    /// They are in one of the player's groups.
    Group,
    /// They speak to everybody.
    Announcement,
}

impl VoiceKind {
    /// The speaker's color, `0xAARRGGBB`: vanilla's green, aqua and gold.
    #[must_use]
    pub fn color(self) -> u32 {
        match self {
            VoiceKind::Nearby => 0xFF55_FF55,
            VoiceKind::Group => 0xFF55_FFFF,
            VoiceKind::Announcement => 0xFFFF_AA00,
        }
    }
}

// ---- the pictures --------------------------------------------------------------------------------

/// Rows of up to 16 pixels, the last column in the lowest bit.
const fn picture<const ROWS: usize>(art: [&str; ROWS]) -> [u16; ROWS] {
    let mut rows = [0; ROWS];
    let mut y = 0;
    while y < ROWS {
        let line = art[y].as_bytes();
        let mut x = 0;
        while x < line.len() {
            rows[y] = rows[y] << 1 | (line[x] == b'#') as u16;
            x += 1;
        }
        y += 1;
    }
    rows
}

/// The pictures' height.
const PICTURE_H: u8 = 9;
/// The microphone's width.
const MICROPHONE_W: u8 = 7;
const MICROPHONE: [u16; 9] = picture([
    "..###..", //
    "..###..", //
    "..###..", //
    "#.###.#", //
    "#.###.#", //
    "#.....#", //
    ".#####.", //
    "...#...", //
    ".#####.", //
]);
/// The stroke through a microphone that is muted or does not work.
const STROKE: [u16; 9] = picture([
    "......#", //
    ".....#.", //
    ".....#.", //
    "....#..", //
    "...#...", //
    "..#....", //
    ".#.....", //
    ".#.....", //
    "#......", //
]);
/// The speaker's width, waves included.
pub const SPEAKER_W: u8 = 8;
/// The speaker's height.
pub const SPEAKER_H: u8 = PICTURE_H;
const SPEAKER: [u16; 9] = picture([
    "........", //
    "...#....", //
    "..##....", //
    "####....", //
    "####....", //
    "####....", //
    "..##....", //
    "...#....", //
    "........", //
]);
const FIRST_WAVE: [u16; 9] = picture([
    "........", //
    "........", //
    "........", //
    ".....#..", //
    ".....#..", //
    ".....#..", //
    "........", //
    "........", //
    "........", //
]);
const SECOND_WAVE: [u16; 9] = picture([
    "........", //
    "......#.", //
    ".......#", //
    ".......#", //
    ".......#", //
    ".......#", //
    ".......#", //
    "......#.", //
    "........", //
]);
/// From these levels on the waves are drawn.
const WAVES_FROM: [f32; 2] = [0.2, 0.55];

/// The runs of pixels of a picture `width` wide: `(x, y, length)`.
fn runs(rows: &[u16; 9], width: u8) -> impl Iterator<Item = (u8, u8, u8)> + Clone + '_ {
    rows.iter().zip(0_u8..).flat_map(move |(&row, y)| {
        let lit = move |x: u8| x < width && row >> (width - 1 - x) & 1 != 0;
        (0..width)
            .filter(move |&x| lit(x) && (x == 0 || !lit(x - 1)))
            .map(move |x| {
                let length = (x..width).take_while(|&at| lit(at)).count();
                (x, y, length as u8)
            })
    })
}

/// The runs of pixels of a speaker with the waves of `level`: `(x, y, length)`, in a picture of
/// [`SPEAKER_W`] by [`SPEAKER_H`].
pub fn speaker_runs(level: f32) -> impl Iterator<Item = (u8, u8, u8)> + Clone {
    let waves = [&FIRST_WAVE, &SECOND_WAVE]
        .into_iter()
        .zip(WAVES_FROM)
        .filter(move |(_, from)| level >= *from)
        .map(|(wave, _)| wave);
    std::iter::once(&SPEAKER)
        .chain(waves)
        .flat_map(|rows| runs(rows, SPEAKER_W))
}

/// Draw runs of pixels with the picture's corner at `(x, y)`, with the font's drop shadow.
fn draw_runs(
    d: &mut DrawList,
    pixels: impl Iterator<Item = (u8, u8, u8)> + Clone,
    (x, y): (f32, f32),
    argb: u32,
    shadow: bool,
) {
    let mut draw = |offset: f32, argb: u32| {
        for (left, top, length) in pixels.clone() {
            let (left, top) = (x + f32::from(left) + offset, y + f32::from(top) + offset);
            fill(d, (left, top, f32::from(length), 1.0), argb);
        }
    };
    if shadow {
        // The font's own rule for a shadow's color.
        draw(1.0, (argb & 0x00FC_FCFC) >> 2 | argb & 0xFF00_0000);
    }
    draw(0.0, argb);
}

/// One rectangle: its corner and its size.
fn fill(d: &mut DrawList, (x, y, width, height): (f32, f32, f32, f32), argb: u32) {
    let corners = (x, y, x + width, y + height);
    d.quad_rect(&UiTexture::Solid, corners, (0.0, 0.0, 1.0, 1.0), argb);
}

/// `argb` with its alpha times `part`.
fn faded(argb: u32, part: f32) -> u32 {
    let alpha = ((argb >> 24) as f32 * part).round() as u32;
    argb & 0x00FF_FFFF | alpha.min(255) << 24
}

/// Whether an element anchored here stands on the right half of the screen, so that its pictures
/// go to the right and its texts to the left of them.
fn on_the_right(anchor: HudAnchor) -> bool {
    matches!(
        anchor,
        HudAnchor::TopRight | HudAnchor::CenterRight | HudAnchor::BottomRight
    )
}

/// A text as it is drawn, and its width.
#[derive(Debug, Default)]
struct Label {
    /// What was asked for.
    whole: String,
    /// What fits.
    text: String,
    width: f32,
}

impl Label {
    /// Take over `text`, at most `most` pixels wide; nothing to do while it stays the same.
    fn set(&mut self, font: &FontRenderer, text: &str, most: f32, again: bool) {
        if !again && self.whole == text {
            return;
        }
        self.whole.clear();
        self.whole.push_str(text);
        self.text.clear();
        if font.string_width(text) as f32 <= most {
            self.text.push_str(text);
        } else {
            let dots = font.string_width("...") as f32;
            let kept = font.trim_to_width(text, (most - dots) as i32);
            self.text.push_str(kept.trim_end());
            self.text.push_str("...");
        }
        self.width = font.string_width(&self.text).max(0) as f32;
    }
}

/// Padding around everything while the background box is on.
const PAD: f32 = 2.0;
/// Between a picture and what stands beside it.
const GAP: f32 = 3.0;
/// The red of the stroke: vanilla's.
const RED: u32 = 0xFFFF_5555;

// ---- the microphone ------------------------------------------------------------------------------

/// The level's bar beside the microphone.
const BAR_W: f32 = 2.0;
/// How much of a silent microphone is left.
const FAINT: f32 = 0.45;
/// The widest text, in GUI pixels.
const MOST_TEXT: f32 = 190.0;
/// What Edit HUD shows without a voice chat.
const SAMPLE_TEXT: &str = "Nearby";

/// The `microphone` element.
#[derive(Debug, Default)]
pub struct VoiceMicrophoneElement {
    style: HudTextStyle,
    show_silent: bool,
    mirrored: bool,
    state: VoiceMicrophoneState,
    level: f32,
    label: Label,
    font_generation: Option<u64>,
    size: (f32, f32),
}

impl HudElement for VoiceMicrophoneElement {
    fn id(&self) -> (&'static str, &'static str) {
        (ID, MICROPHONE_ELEMENT)
    }

    fn sync(&mut self, settings: &ModSettings) {
        self.style = HudTextStyle::read(settings, ID);
        self.show_silent = settings.bool(ID, SHOW_SILENT);
        self.mirrored = on_the_right(settings.placement(ID, MICROPHONE_ELEMENT).anchor);
    }

    fn layout(&mut self, ctx: &HudCtx<'_>, font: &FontRenderer) -> Option<(f32, f32)> {
        let text = match &ctx.data.voice.microphone {
            Some(microphone) if ctx.editing || self.show_silent || !microphone.state.is_quiet() => {
                self.state = microphone.state;
                self.level = microphone.level;
                microphone.text.as_str()
            }
            None if ctx.editing => {
                self.state = VoiceMicrophoneState::Talking;
                self.level = 0.6;
                SAMPLE_TEXT
            }
            _ => return None,
        };
        let generation = Some(font.layout_generation());
        let again = generation != self.font_generation;
        self.font_generation = generation;
        self.label.set(font, text, MOST_TEXT, again);
        let mut width = f32::from(MICROPHONE_W);
        if self.state == VoiceMicrophoneState::Talking {
            width += GAP - 1.0 + BAR_W;
        }
        if !self.label.text.is_empty() {
            width += GAP + self.label.width;
        }
        let pad = self.pad();
        self.size = (width + 2.0 * pad, f32::from(PICTURE_H) + 2.0 * pad);
        Some(self.size)
    }

    fn draw(&mut self, _ctx: &HudCtx<'_>, font: &mut FontRenderer, d: &mut DrawList) {
        mc_core::profile_scope!("hud.mod.voice_microphone");
        let silent = self.state.is_quiet();
        let pad = self.pad();
        if let Some(argb) = self.style.background.filter(|_| !silent) {
            fill(d, (0.0, 0.0, self.size.0, self.size.1), argb);
        }
        // Each part takes its width from the picture's side.
        let mut used = pad;
        let whole = self.size.0;
        let mirrored = self.mirrored;
        let mut place = |width: f32, gap: f32| {
            let near = used + gap;
            used = near + width;
            if mirrored {
                whole - used
            } else {
                near
            }
        };
        let (color, stroke) = match self.state {
            VoiceMicrophoneState::Silent => (faded(self.style.color, FAINT), None),
            VoiceMicrophoneState::Listening => {
                (faded(self.style.color, FAINT), Some(faded(RED, FAINT)))
            }
            VoiceMicrophoneState::Talking => (VoiceKind::Nearby.color(), None),
            VoiceMicrophoneState::On => (self.style.color, None),
            _ => (self.style.color, Some(RED)),
        };
        let at = (place(f32::from(MICROPHONE_W), 0.0), pad);
        let shadow = self.style.shadow && !silent;
        draw_runs(d, runs(&MICROPHONE, MICROPHONE_W), at, color, shadow);
        if let Some(red) = stroke {
            draw_runs(d, runs(&STROKE, MICROPHONE_W), at, red, shadow);
        }
        if self.state == VoiceMicrophoneState::Talking {
            let x = place(BAR_W, GAP - 1.0);
            let height = f32::from(PICTURE_H);
            let full = (self.level.clamp(0.0, 1.0) * height).round().max(1.0);
            let empty = height - full;
            fill(d, (x, pad, BAR_W, empty), faded(color, 0.25));
            fill(d, (x, pad + empty, BAR_W, full), color);
        }
        if !self.label.text.is_empty() {
            let x = place(self.label.width, GAP);
            let color = if silent {
                faded(self.style.color, FAINT)
            } else {
                self.style.color
            };
            font.draw_string(
                d,
                &self.label.text,
                x,
                pad + 1.0,
                color as i32,
                self.style.shadow,
            );
        }
    }
}

impl VoiceMicrophoneElement {
    fn pad(&self) -> f32 {
        if self.style.background.is_some() {
            PAD
        } else {
            0.0
        }
    }
}

// ---- who talks -----------------------------------------------------------------------------------

/// The most rows; whoever else talks is counted in a last one.
const MOST_ROWS: usize = 8;
/// A row's height.
const ROW_H: f32 = 10.0;
/// The widest name and the widest text after it.
const MOST_NAME: f32 = 110.0;
const MOST_HOW: f32 = 100.0;
/// Between the name and what stands after it.
const HOW_GAP: f32 = 4.0;
/// How much is left of what stands after the name.
const HOW_FADED: f32 = 0.65;

/// One row of the list.
#[derive(Debug, Default)]
struct Row {
    name: Label,
    how: Label,
    kind: VoiceKind,
    level: f32,
}

impl Row {
    fn width(&self) -> f32 {
        let how = if self.how.text.is_empty() {
            0.0
        } else {
            HOW_GAP + self.how.width
        };
        f32::from(SPEAKER_W) + GAP + self.name.width + how
    }
}

/// The `talking` element.
#[derive(Debug, Default)]
pub struct VoiceTalkingElement {
    style: HudTextStyle,
    mirrored: bool,
    /// Hanging from the bottom: whoever began last is at the top, so nobody else moves.
    upwards: bool,
    /// One per person, in the data's order; the first `shown` are in use.
    rows: Vec<Row>,
    shown: usize,
    /// How many more talk, and the text that says so.
    more: usize,
    more_text: String,
    more_width: f32,
    /// Edit HUD's example.
    sample: Vec<VoiceTalker>,
    font_generation: Option<u64>,
    size: (f32, f32),
}

/// Two people, for Edit HUD.
fn sample() -> Vec<VoiceTalker> {
    let talker = |name: &str, how: &str, kind, level| VoiceTalker {
        name: name.to_owned(),
        how: how.to_owned(),
        kind,
        level,
    };
    vec![
        talker("Alex", "", VoiceKind::Nearby, 0.7),
        talker("Steve", "Builders", VoiceKind::Group, 0.4),
    ]
}

impl HudElement for VoiceTalkingElement {
    fn id(&self) -> (&'static str, &'static str) {
        (ID, TALKING_ELEMENT)
    }

    fn sync(&mut self, settings: &ModSettings) {
        self.style = HudTextStyle::read(settings, ID);
        let anchor = settings.placement(ID, TALKING_ELEMENT).anchor;
        self.mirrored = on_the_right(anchor);
        self.upwards = matches!(
            anchor,
            HudAnchor::BottomLeft | HudAnchor::BottomCenter | HudAnchor::BottomRight
        );
    }

    fn layout(&mut self, ctx: &HudCtx<'_>, font: &FontRenderer) -> Option<(f32, f32)> {
        let mut talking = &ctx.data.voice.talking[..];
        if talking.is_empty() {
            if !ctx.editing {
                return None;
            }
            if self.sample.is_empty() {
                self.sample = sample();
            }
            talking = &self.sample;
        }
        let generation = Some(font.layout_generation());
        let again = generation != self.font_generation;
        self.font_generation = generation;
        // One row too many is shown as it is: "and 1 more" would need the same room.
        self.shown = if talking.len() > MOST_ROWS + 1 {
            MOST_ROWS
        } else {
            talking.len()
        };
        if self.rows.len() < self.shown {
            self.rows.resize_with(self.shown, Row::default);
        }
        let mut width: f32 = 0.0;
        for (row, talker) in self.rows.iter_mut().zip(&talking[..self.shown]) {
            row.name.set(font, &talker.name, MOST_NAME, again);
            row.how.set(font, &talker.how, MOST_HOW, again);
            row.kind = talker.kind;
            row.level = talker.level;
            width = width.max(row.width());
        }
        let more = talking.len() - self.shown;
        if more != self.more || again {
            self.more = more;
            self.more_text.clear();
            if more > 0 {
                let _ = write!(self.more_text, "and {more} more");
            }
            self.more_width = font.string_width(&self.more_text).max(0) as f32;
        }
        let mut lines = self.shown;
        if more > 0 {
            lines += 1;
            width = width.max(f32::from(SPEAKER_W) + GAP + self.more_width);
        }
        let pad = self.pad();
        // A row is one pixel higher than what is in it.
        let height = lines as f32 * ROW_H - 1.0;
        self.size = (width + 2.0 * pad, height + 2.0 * pad);
        Some(self.size)
    }

    fn draw(&mut self, _ctx: &HudCtx<'_>, font: &mut FontRenderer, d: &mut DrawList) {
        mc_core::profile_scope!("hud.mod.voice_talking");
        let pad = self.pad();
        if let Some(argb) = self.style.background {
            fill(d, (0.0, 0.0, self.size.0, self.size.1), argb);
        }
        let lines = self.shown + usize::from(self.more > 0);
        let line_y = |line: usize| {
            let line = if self.upwards { lines - 1 - line } else { line };
            pad + line as f32 * ROW_H
        };
        let side = |used: f32, width: f32| {
            if self.mirrored {
                self.size.0 - pad - used - width
            } else {
                pad + used
            }
        };
        let (color, shadow) = (self.style.color, self.style.shadow);
        let dim = faded(color, HOW_FADED) as i32;
        let speaker = f32::from(SPEAKER_W);
        for (line, row) in self.rows[..self.shown].iter().enumerate() {
            let y = line_y(line);
            let at = (side(0.0, speaker), y);
            draw_runs(d, speaker_runs(row.level), at, row.kind.color(), shadow);
            let mut used = speaker + GAP;
            let x = side(used, row.name.width);
            font.draw_string(d, &row.name.text, x, y + 1.0, color as i32, shadow);
            if !row.how.text.is_empty() {
                used += row.name.width + HOW_GAP;
                let x = side(used, row.how.width);
                font.draw_string(d, &row.how.text, x, y + 1.0, dim, shadow);
            }
        }
        if self.more > 0 {
            let x = side(speaker + GAP, self.more_width);
            let y = line_y(self.shown) + 1.0;
            font.draw_string(d, &self.more_text, x, y, dim, shadow);
        }
    }
}

impl VoiceTalkingElement {
    fn pad(&self) -> f32 {
        if self.style.background.is_some() {
            PAD
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use mc_mods::HudPlacement;

    use super::*;
    use crate::modhud::HudData;
    use crate::widget::test_support::uniform_font;

    fn ctx<'a>(data: &'a HudData, settings: &'a ModSettings, editing: bool) -> HudCtx<'a> {
        HudCtx {
            data,
            settings,
            screen: (960.0, 540.0),
            pixel_scale: 2.0,
            editing,
        }
    }

    fn with_microphone(state: VoiceMicrophoneState, text: &str) -> HudData {
        let mut data = HudData::default();
        data.voice.microphone = Some(VoiceMicrophone {
            state,
            text: text.to_owned(),
            level: 0.5,
        });
        data
    }

    fn talker(name: &str, how: &str) -> VoiceTalker {
        VoiceTalker {
            name: name.to_owned(),
            how: how.to_owned(),
            ..VoiceTalker::default()
        }
    }

    fn with_talkers(talkers: Vec<VoiceTalker>) -> HudData {
        let mut data = HudData::default();
        data.voice.talking = talkers;
        data
    }

    /// Every corner of what is drawn in one color.
    fn drawn(d: &DrawList, argb: u32) -> impl Iterator<Item = [f32; 2]> + '_ {
        let part = |shift: u32| (argb >> shift & 0xFF) as f32 / 255.0;
        let color = [part(16), part(8), part(0), part(24)];
        let of_color = d.vertices().iter().filter(move |v| v.color == color);
        of_color.map(|vertex| vertex.pos)
    }

    /// The top left corner of everything drawn in one color, `None` when nothing is.
    fn corner(d: &DrawList, argb: u32) -> Option<[f32; 2]> {
        drawn(d, argb).reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1])])
    }

    #[test]
    fn the_pictures_are_as_wide_as_they_say() {
        let widest = |rows: &[u16; 9]| rows.iter().map(|row| 16 - row.leading_zeros()).max();
        assert_eq!(widest(&MICROPHONE), Some(u32::from(MICROPHONE_W)));
        assert_eq!(widest(&STROKE), Some(u32::from(MICROPHONE_W)));
        assert_eq!(widest(&SPEAKER), Some(u32::from(SPEAKER_W)));
        // The runs are the picture's pixels, each once.
        for rows in [&MICROPHONE, &STROKE] {
            let pixels: u32 = rows.iter().map(|row| row.count_ones()).sum();
            let covered: u32 = runs(rows, MICROPHONE_W).map(|run| u32::from(run.2)).sum();
            assert_eq!(pixels, covered);
        }
    }

    #[test]
    fn a_louder_speaker_has_more_waves() {
        let count = |level: f32| speaker_runs(level).count();
        assert_eq!(count(0.0), count(0.19));
        assert!(count(0.0) < count(0.3));
        assert!(count(0.3) < count(0.9));
        for (x, y, length) in speaker_runs(1.0) {
            assert!(x + length <= SPEAKER_W && y < SPEAKER_H);
        }
    }

    #[test]
    fn without_voice_chat_nothing_is_there() {
        let settings = ModSettings::new();
        let font = uniform_font();
        let data = HudData::default();
        let (mut microphone, mut talking) = (
            VoiceMicrophoneElement::default(),
            VoiceTalkingElement::default(),
        );
        microphone.sync(&settings);
        talking.sync(&settings);
        let playing = ctx(&data, &settings, false);
        assert_eq!(microphone.layout(&playing, &font), None);
        assert_eq!(talking.layout(&playing, &font), None);
        // Edit HUD has something to move.
        let editing = ctx(&data, &settings, true);
        assert!(microphone.layout(&editing, &font).is_some());
        assert_eq!(microphone.label.text, SAMPLE_TEXT);
        assert!(talking.layout(&editing, &font).is_some());
        assert_eq!(talking.shown, 2);
    }

    /// The box is one height in every state, low enough for the list's default place above it.
    #[test]
    fn the_microphone_keeps_its_height() {
        use VoiceMicrophoneState as S;
        let settings = ModSettings::new();
        let font = uniform_font();
        let mut element = VoiceMicrophoneElement::default();
        element.sync(&settings);
        for state in [
            S::Silent,
            S::Talking,
            S::Muted,
            S::EveryoneMuted,
            S::Trouble,
        ] {
            let data = with_microphone(state, "Nearby");
            let (_, height) = element
                .layout(&ctx(&data, &settings, false), &font)
                .expect("shown");
            assert!((height - 13.0).abs() < f32::EPSILON, "{state:?}");
        }
        let bottom = |element: &str| settings.placement(ID, element).y;
        let room = bottom(MICROPHONE_ELEMENT) - bottom(TALKING_ELEMENT);
        assert!(room >= 13.0 + 2.0, "the list starts above it: {room}");
    }

    #[test]
    fn a_silent_microphone_is_faint_or_hidden() {
        let mut settings = ModSettings::new();
        let font = uniform_font();
        let mut element = VoiceMicrophoneElement::default();
        element.sync(&settings);
        let silent = with_microphone(VoiceMicrophoneState::Silent, "");
        let (width, _) = element
            .layout(&ctx(&silent, &settings, false), &font)
            .expect("shown by default");
        assert!((width - (f32::from(MICROPHONE_W) + 2.0 * PAD)).abs() < f32::EPSILON);
        let mut d = DrawList::default();
        element.draw(&ctx(&silent, &settings, false), &mut uniform_font(), &mut d);
        assert_eq!(corner(&d, 0x6F00_0000), None, "no box");
        assert_eq!(corner(&d, faded(0xFFFF_FFFF, FAINT)), Some([PAD, PAD]));

        // Who only listens: just as faint, with a faint stroke.
        let listening = with_microphone(VoiceMicrophoneState::Listening, "");
        element.layout(&ctx(&listening, &settings, false), &font);
        let mut d = DrawList::default();
        element.draw(
            &ctx(&listening, &settings, false),
            &mut uniform_font(),
            &mut d,
        );
        assert_eq!(corner(&d, 0x6F00_0000), None, "no box");
        assert!(corner(&d, faded(RED, FAINT)).is_some());

        settings.set_bool(ID, SHOW_SILENT, false);
        element.sync(&settings);
        for quiet in [&silent, &listening] {
            assert_eq!(element.layout(&ctx(quiet, &settings, false), &font), None);
            assert!(element
                .layout(&ctx(quiet, &settings, true), &font)
                .is_some());
        }
        let on = with_microphone(VoiceMicrophoneState::On, "Microphone on");
        assert!(element.layout(&ctx(&on, &settings, false), &font).is_some());
        let talking = with_microphone(VoiceMicrophoneState::Talking, "Nearby");
        assert!(element
            .layout(&ctx(&talking, &settings, false), &font)
            .is_some());
    }

    /// Only what is muted or broken is struck through; only a voice that is heard has a level.
    #[test]
    fn the_stroke_and_the_level_follow_the_state() {
        use VoiceMicrophoneState as S;
        let settings = ModSettings::new();
        let mut font = uniform_font();
        let mut element = VoiceMicrophoneElement::default();
        element.sync(&settings);
        for (state, struck, level) in [
            (S::Silent, false, false),
            (S::Listening, false, false),
            (S::On, false, false),
            (S::Talking, false, true),
            (S::Muted, true, false),
            (S::EveryoneMuted, true, false),
            (S::Trouble, true, false),
        ] {
            let data = with_microphone(state, "");
            let ctx = ctx(&data, &settings, false);
            element.layout(&ctx, &font).expect("shown");
            let mut d = DrawList::default();
            element.draw(&ctx, &mut font, &mut d);
            assert_eq!(corner(&d, RED).is_some(), struck, "{state:?}");
            let bar = faded(VoiceKind::Nearby.color(), 0.25);
            assert_eq!(corner(&d, bar).is_some(), level, "{state:?}");
        }
    }

    #[test]
    fn on_the_right_the_picture_is_at_the_edge() {
        let mut settings = ModSettings::new();
        let mut font = uniform_font();
        let mut element = VoiceMicrophoneElement::default();
        let data = with_microphone(VoiceMicrophoneState::Muted, "Muted");
        let stroke_left = |element: &mut VoiceMicrophoneElement,
                           settings: &ModSettings,
                           font: &mut FontRenderer| {
            element.sync(settings);
            let ctx = ctx(&data, settings, false);
            element.layout(&ctx, font).expect("shown");
            let mut d = DrawList::default();
            element.draw(&ctx, font, &mut d);
            corner(&d, RED).expect("struck through")[0]
        };
        let right = stroke_left(&mut element, &settings, &mut font);
        let edge = element.size.0 - PAD - f32::from(MICROPHONE_W);
        assert!((right - edge).abs() < 0.01, "bottom right by default");
        settings.set_placement(
            ID,
            MICROPHONE_ELEMENT,
            HudPlacement::new(HudAnchor::TopLeft, 2.0, 2.0),
        );
        let left = stroke_left(&mut element, &settings, &mut font);
        assert!((left - PAD).abs() < 0.01);
    }

    #[test]
    fn a_long_notice_ends_in_dots() {
        let settings = ModSettings::new();
        let font = uniform_font();
        let mut element = VoiceMicrophoneElement::default();
        element.sync(&settings);
        let notice = "You are muted until tomorrow because of a very long story";
        let data = with_microphone(VoiceMicrophoneState::Trouble, notice);
        let (width, _) = element
            .layout(&ctx(&data, &settings, false), &font)
            .expect("shown");
        assert!(element.label.text.ends_with("..."));
        assert!(width <= MOST_TEXT + GAP + f32::from(MICROPHONE_W) + 2.0 * PAD);
        // Measured once.
        let text = element.label.text.as_ptr();
        element.layout(&ctx(&data, &settings, false), &font);
        assert_eq!(element.label.text.as_ptr(), text);
    }

    /// Whoever begins to talk is added at the far end, so that the others stay where they are.
    #[test]
    fn the_list_grows_away_from_its_corner() {
        let settings = ModSettings::new();
        let mut font = uniform_font();
        let mut element = VoiceTalkingElement::default();
        element.sync(&settings);
        assert!(element.upwards, "bottom right by default");
        let one = with_talkers(vec![talker("Alex", "")]);
        let (_, low) = element
            .layout(&ctx(&one, &settings, false), &font)
            .expect("shown");
        assert!((low - (ROW_H - 1.0 + 2.0 * PAD)).abs() < f32::EPSILON);
        let mut group = talker("Steve", "Builders");
        group.kind = VoiceKind::Group;
        let two = with_talkers(vec![talker("Alex", ""), group]);
        let ctx = ctx(&two, &settings, false);
        let (_, high) = element.layout(&ctx, &font).expect("shown");
        assert!((high - low - ROW_H).abs() < f32::EPSILON);
        let mut d = DrawList::default();
        element.draw(&ctx, &mut font, &mut d);
        let top_of = |kind: VoiceKind| corner(&d, kind.color()).expect("drawn")[1];
        assert!(top_of(VoiceKind::Group) < top_of(VoiceKind::Nearby));
    }

    /// The same speaker as beside a name in the world, whichever side of the screen it is on.
    #[test]
    fn the_speaker_is_never_mirrored() {
        let mut settings = ModSettings::new();
        let mut font = uniform_font();
        let data = with_talkers(vec![talker("Alex", "")]);
        let mut speaker = |settings: &ModSettings, at_the_edge: fn(f32) -> f32| {
            let mut element = VoiceTalkingElement::default();
            element.sync(settings);
            let ctx = ctx(&data, settings, false);
            let (width, _) = element.layout(&ctx, &font).expect("shown");
            let mut d = DrawList::default();
            element.draw(&ctx, &mut font, &mut d);
            let green = VoiceKind::Nearby.color();
            let [left, top] = corner(&d, green).expect("drawn");
            assert!((left - at_the_edge(width)).abs() < f32::EPSILON);
            let pixels = drawn(&d, green).map(|[x, y]| [x - left, y - top]);
            pixels.collect::<Vec<_>>()
        };
        let right = speaker(&settings, |width| width - PAD - f32::from(SPEAKER_W));
        let corner = HudPlacement::new(HudAnchor::TopLeft, 2.0, 2.0);
        settings.set_placement(ID, TALKING_ELEMENT, corner);
        assert_eq!(right, speaker(&settings, |_| PAD));
    }

    #[test]
    fn many_people_are_counted_and_not_all_listed() {
        let settings = ModSettings::new();
        let font = uniform_font();
        let mut element = VoiceTalkingElement::default();
        element.sync(&settings);
        let people = |count: usize| {
            with_talkers(
                (0..count)
                    .map(|n| talker(&format!("Player{n}"), ""))
                    .collect(),
            )
        };
        let nine = people(MOST_ROWS + 1);
        element
            .layout(&ctx(&nine, &settings, false), &font)
            .expect("shown");
        assert_eq!((element.shown, element.more), (MOST_ROWS + 1, 0));
        let forty = people(40);
        let (_, height) = element
            .layout(&ctx(&forty, &settings, false), &font)
            .expect("shown");
        assert_eq!((element.shown, element.more), (MOST_ROWS, 32));
        assert_eq!(element.more_text, "and 32 more");
        assert!((height - ((MOST_ROWS + 1) as f32 * ROW_H - 1.0 + 2.0 * PAD)).abs() < 0.01);
    }

    #[test]
    fn a_color_fades_by_its_alpha() {
        assert_eq!(faded(0xFF12_3456, 0.5), 0x8012_3456);
        assert_eq!(faded(0x0012_3456, 0.5), 0x0012_3456);
        assert_eq!(faded(0xFFFF_FFFF, 1.0), 0xFFFF_FFFF);
    }
}
