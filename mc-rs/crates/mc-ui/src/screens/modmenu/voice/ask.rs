//! The question that comes before the player's first word: others can hear them and may record
//! it. It comes with the first way to talk that they choose, and lies over the whole menu until
//! they answer it. Who only listens is never asked.

use super::super::paint::{black, css, white, Fill, Painter, Rect};
use super::super::text::{TextStyle, Weight};
use super::super::widgets::{draw_focus_ring, draw_wrapped, shadowed};
use super::super::{MenuEnv, ModMenuScreen};
use super::VoiceTarget;

const TITLE: &str = "Talk in voice chat?";
const RECORDED: &str =
    "On servers with voice chat, other players can hear you and can record what \
                        you say, for example in their replays. By talking in voice chat you \
                        agree to that.";
const CLOSED: &str = "If you stay muted, you still hear the others. You can set \"Talk with\" \
                      back to Muted at any time.";

/// How tall `text` is when it is wrapped to `w` (what [`draw_wrapped`] draws).
fn height(env: &mut MenuEnv<'_>, text: &str, w: f32, style: TextStyle, s: f32) -> f32 {
    let (_, line) = env.text.metrics(style);
    let mut rest = text.trim();
    let mut lines = 0_u16;
    while !rest.is_empty() {
        let cut = env.text.fit_words(rest, w, style, env.mc_font);
        let cut = (1..=rest.len())
            .rev()
            .find(|&at| at <= cut.max(1) && rest.is_char_boundary(at))
            .unwrap_or(rest.len());
        rest = rest[cut..].trim_start();
        lines += 1;
    }
    f32::from(lines) * (line + 2.0 * s)
}

impl ModMenuScreen {
    /// Draw the question over everything else and take every click for it.
    pub(in super::super) fn draw_voice_question(
        &mut self,
        painter: &mut Painter<'_>,
        env: &mut MenuEnv<'_>,
        s: f32,
    ) {
        if !self.voice.asking || !self.interactive() {
            return;
        }
        let screen = Rect::new(0.0, 0.0, env.screen.0, env.screen.1);
        self.hits.clear();
        self.hits.push((screen, VoiceTarget::Nothing.into()));
        self.tooltip_at = None;
        painter.set_clip(None);
        painter.rect(screen, black(0.5));

        let w = 440.0 * s;
        let pad = 24.0 * s;
        let style = TextStyle::new(13.0 * s);
        let how = self.voice.view.heard_while.clone();
        let texts = [RECORDED, how.as_str(), CLOSED];
        let gap = 9.0 * s;
        let mut h = pad + 30.0 * s;
        for text in texts.iter().filter(|text| !text.is_empty()) {
            h += height(env, text, w - 2.0 * pad, style, s) + gap;
        }
        let button_h = 32.0 * s;
        h += 8.0 * s + button_h + pad;
        let card = Rect::new((screen.w - w) * 0.5, (screen.h - h) * 0.5, w, h);
        let radius = 20.0 * s;
        painter.round_rect_shadow(card, radius, [30.0 * s; 4], black(0.42));
        painter.round_rect(card, radius, Fill::Solid(css(26, 40, 62, 0.97)));
        let sheen = Fill::css_angle(card, 135.0, white(0.10), white(0.0));
        painter.round_rect(card, radius, sheen);
        painter.round_rect_stroke(card, radius, 1.0, 0.5, white(0.46));

        let x = card.x + pad;
        let mut y = card.y + pad - 4.0 * s;
        let title = TextStyle::new(17.0 * s).weight(Weight::Semibold);
        shadowed(painter, env, TITLE, x, y, title, white(1.0), s);
        y += 34.0 * s;
        for text in texts.iter().filter(|text| !text.is_empty()) {
            let color = white(0.86);
            y = draw_wrapped(painter, env, text, x, y, w - 2.0 * pad, style, color, s) + gap;
        }
        y += 8.0 * s;
        let button_w = (w - 2.0 * pad - 10.0 * s) * 0.5;
        for (at, label, answer, target) in [
            (0.0, "Stay muted", false, VoiceTarget::Refuse),
            (1.0, "Let me talk", true, VoiceTarget::Agree),
        ] {
            let r = Rect::new(x + at * (button_w + 10.0 * s), y, button_w, button_h);
            let hover = r.contains(self.cursor.0, self.cursor.1);
            let fill = match (answer, hover) {
                (true, true) => css(120, 190, 255, 0.62),
                (true, false) => css(120, 190, 255, 0.42),
                (false, true) => white(0.20),
                (false, false) => white(0.10),
            };
            painter.round_rect(r, 10.0 * s, Fill::Solid(fill));
            painter.round_rect_stroke(r, 10.0 * s, 1.0, 0.5, white(0.42));
            if self.voice.answer == Some(answer) {
                draw_focus_ring(painter, r, 10.0 * s, s);
            }
            let style = TextStyle::new(13.0 * s).weight(Weight::Semibold);
            let tw = env.text.measure(label, style, env.mc_font);
            let (_, th) = env.text.metrics(style);
            let at = (r.x + (r.w - tw) * 0.5, r.y + (r.h - th) * 0.5);
            shadowed(painter, env, label, at.0, at.1, style, white(0.98), s);
            self.hits.push((r, target.into()));
        }
    }
}
