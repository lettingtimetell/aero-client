//! Shared drawing pieces (the Aero switch, value badge, slider track, pills, icons, text with its
//! soft shadow) and small helpers (time, sliders, colour conversions).

use std::time::Instant;

use mc_mods::{ModSettings, OptionKind, OptionValue, RowIcon};

use super::paint::{self, black, css, white, Fill, Painter, Rect, Rgba};
use super::text::{TextStyle, Weight};
use super::MenuEnv;

pub(super) const PILL_H: f32 = 38.0;

/// How long an armed "Reset to defaults" or profile delete waits for its second click.
pub(super) const ARM_MS: u128 = 3000;

pub(super) fn ms_since(since: Instant, now: Instant) -> f32 {
    now.saturating_duration_since(since).as_secs_f32() * 1000.0
}

/// An armed button (clicked once at `at`) still takes its confirming second click at `now`.
pub(super) fn still_armed(at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(at).as_millis() < ARM_MS
}

// ---- The three-window menu's small pieces -----------------

/// The keyboard focus ring: a soft blue outline just outside `rect`.
pub(super) fn draw_focus_ring(painter: &mut Painter<'_>, rect: Rect, radius: f32, s: f32) {
    painter.round_rect_stroke(
        rect.inset(-2.0 * s),
        radius + 2.0 * s,
        1.5 * s,
        0.5,
        css(130, 190, 255, 0.95),
    );
}

/// A small push pin (pinned to My setup), centred near `(cx, cy)`, tilted like a pin stuck in
/// a board.
pub(super) fn draw_pin(painter: &mut Painter<'_>, cx: f32, cy: f32, s: f32, color: Rgba) {
    // The needle, down and to the left.
    painter.line(
        cx - 0.6 * s,
        cy + 0.6 * s,
        cx - 4.2 * s,
        cy + 4.2 * s,
        1.2 * s,
        color,
    );
    // The collar across the needle, then the round head.
    painter.line(
        cx - 2.6 * s,
        cy - 0.8 * s,
        cx + 0.8 * s,
        cy + 2.6 * s,
        1.6 * s,
        color,
    );
    painter.circle(cx + 1.4 * s, cy - 1.4 * s, 2.9 * s, color);
}

/// `text` shortened to fit `max_w`: whole when it fits, else cut at a word (or a character, for
/// one long word) with "…" after it.
pub(super) fn fit_ellipsis<'t>(
    env: &mut MenuEnv<'_>,
    text: &'t str,
    max_w: f32,
    style: TextStyle,
) -> std::borrow::Cow<'t, str> {
    if env.text.measure(text, style, env.mc_font) <= max_w {
        return std::borrow::Cow::Borrowed(text);
    }
    let ellipsis_w = env.text.measure("\u{2026}", style, env.mc_font);
    let room = (max_w - ellipsis_w).max(0.0);
    let mut cut = env
        .text
        .fit_words(text, room, style, env.mc_font)
        .min(text.len());
    if cut == 0 {
        // One word longer than the room: cut by characters.
        cut = text
            .char_indices()
            .map(|(i, _)| i)
            .take_while(|&i| env.text.measure(&text[..i], style, env.mc_font) <= room)
            .last()
            .unwrap_or(0);
    }
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let head = text[..cut].trim_end_matches([' ', ',', '.', ';', ':']);
    std::borrow::Cow::Owned(format!("{head}\u{2026}"))
}

/// `text` wrapped at words into lines `w` wide from `(x, y)`, with the design's text shadow.
/// Returns the y below the last line.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_wrapped(
    painter: &mut Painter<'_>,
    env: &mut MenuEnv<'_>,
    text: &str,
    x: f32,
    y: f32,
    w: f32,
    style: TextStyle,
    color: Rgba,
    s: f32,
) -> f32 {
    let (_, lh) = env.text.metrics(style);
    let mut rest = text.trim();
    let mut y = y;
    while !rest.is_empty() {
        let mut cut = env
            .text
            .fit_words(rest, w, style, env.mc_font)
            .min(rest.len());
        while cut > 0 && !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        if cut == 0 {
            cut = rest.chars().next().map_or(rest.len(), char::len_utf8);
        }
        let (line, tail) = rest.split_at(cut);
        shadowed(painter, env, line.trim_end(), x, y, style, color, s);
        y += lh + 2.0 * s;
        rest = tail.trim_start();
    }
    y
}

/// The step a slider's badge resolves: its snap step, or for a continuous slider the last
/// decimal its badge shows.
pub(super) fn display_step(step: f32, decimals: u8) -> f32 {
    if step > 0.0 {
        step
    } else {
        10.0_f32.powi(-i32::from(decimals))
    }
}

/// A slider press or drag at the physical-pixel `x`: the pointer's exact position on the track
/// (the menu works in physical pixels, so there is no GUI-pixel rounding), snapped by the
/// store to the slider's step; a continuous slider snaps to the step its badge shows, so the
/// value is always exactly what the badge says.
pub(super) fn set_slider_from_x(
    settings: &mut ModSettings,
    m: usize,
    o: usize,
    track: Rect,
    x: f32,
) {
    let Some(option) = settings.catalog().get(m).and_then(|d| d.options.get(o)) else {
        return;
    };
    let t = ((x - track.x) / track.w.max(1.0)).clamp(0.0, 1.0);
    let value = match option.kind {
        OptionKind::Slider {
            min,
            max,
            step,
            decimals,
            ..
        } => {
            let raw = min + (max - min) * t;
            if step > 0.0 {
                raw
            } else {
                let unit = display_step(step, decimals);
                min + ((raw - min) / unit).round() * unit
            }
        }
        OptionKind::SliderLabeled { min, max, .. } => min + (max - min) * t,
        _ => return,
    };
    settings.set_value_at(m, o, OptionValue::Float(value));
}

/// Text with the design's soft dark shadow (`text-shadow: 0 1px 1px rgba(0,0,0,.38)`).
#[allow(clippy::too_many_arguments)]
pub(super) fn shadowed(
    painter: &mut Painter<'_>,
    env: &mut MenuEnv<'_>,
    text: &str,
    x: f32,
    y: f32,
    style: TextStyle,
    color: Rgba,
    s: f32,
) -> f32 {
    let shadow = black(0.38 * color[3]);
    env.text.draw(
        painter,
        env.mc_font,
        text,
        x,
        y + (1.0 * s).max(1.0),
        style,
        shadow,
    );
    env.text
        .draw(painter, env.mc_font, text, x, y, style, color)
}

/// The Aero switch: a pill track and a round knob, `t` = 0 off .. 1 on.
pub(super) fn draw_switch(painter: &mut Painter<'_>, rect: Rect, t: f32, hover: bool) {
    let r = rect.h * 0.5;
    let off_fill = black(if hover { 0.32 } else { 0.26 });
    let on_fill = white(0.62);
    let fill = [
        off_fill[0] + (on_fill[0] - off_fill[0]) * t,
        off_fill[1] + (on_fill[1] - off_fill[1]) * t,
        off_fill[2] + (on_fill[2] - off_fill[2]) * t,
        off_fill[3] + (on_fill[3] - off_fill[3]) * t,
    ];
    if t > 0.0 {
        painter.round_rect_shadow(rect, r, [5.0; 4], white(0.10 * t));
    }
    painter.round_rect(rect, r, Fill::Solid(fill));
    painter.round_rect_stroke(rect, r, 1.0, 0.5, white(0.30 + 0.45 * t));
    let knob_r = r - 2.5;
    let cx = rect.x + r + (rect.w - 2.0 * r) * t;
    painter.circle(cx, rect.y + r + 0.5, knob_r, black(0.25));
    painter.circle(cx, rect.y + r, knob_r, white(0.78 + 0.2 * t));
}

/// The width a badge's arrow takes at each end, in design pixels.
const BADGE_ARROW_W: f32 = 12.0;

/// Where a click on a selector badge with arrows steps back and where it steps forward:
/// `area` is the badge grown by `margin` on every side (its click area), and each zone runs from
/// that area's end up to where the badge's text starts.
pub(super) fn badge_arrow_zones(area: Rect, margin: f32, s: f32) -> (Rect, Rect) {
    let reach = margin + (BADGE_ARROW_W + 4.0) * s;
    (
        Rect::new(area.x, area.y, reach, area.h),
        Rect::new(area.right() - reach, area.y, reach, area.h),
    )
}

/// A right-aligned value badge (`.badge`), vertically centred in a `line_h` line ending at
/// `right`. Returns its rectangle.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_badge(
    painter: &mut Painter<'_>,
    env: &mut MenuEnv<'_>,
    text: &str,
    right: f32,
    y: f32,
    line_h: f32,
    s: f32,
    hover: bool,
    arrows: bool,
) -> Rect {
    let style = TextStyle::new(11.0 * s);
    let tw = env.text.measure(text, style, env.mc_font);
    let (_, lh) = env.text.metrics(style);
    let arrow_w = if arrows { BADGE_ARROW_W * s } else { 0.0 };
    let w = tw + 16.0 * s + arrow_w * 2.0;
    let h = lh + 6.0 * s;
    let rect = Rect::new(right - w, y + (line_h - h) * 0.5, w, h);
    painter.round_rect(
        rect,
        8.0 * s,
        Fill::Solid(black(if hover { 0.34 } else { 0.24 })),
    );
    painter.round_rect_stroke(
        rect,
        8.0 * s,
        1.0,
        0.5,
        white(if hover { 0.40 } else { 0.16 }),
    );
    if arrows {
        let cy = rect.y + rect.h * 0.5;
        let lx = rect.x + 9.0 * s;
        painter.line(
            lx + 2.0 * s,
            cy - 3.0 * s,
            lx - 1.0 * s,
            cy,
            1.1 * s,
            white(0.55),
        );
        painter.line(
            lx - 1.0 * s,
            cy,
            lx + 2.0 * s,
            cy + 3.0 * s,
            1.1 * s,
            white(0.55),
        );
        let rx = rect.right() - 9.0 * s;
        painter.line(
            rx - 2.0 * s,
            cy - 3.0 * s,
            rx + 1.0 * s,
            cy,
            1.1 * s,
            white(0.55),
        );
        painter.line(
            rx + 1.0 * s,
            cy,
            rx - 2.0 * s,
            cy + 3.0 * s,
            1.1 * s,
            white(0.55),
        );
    }
    env.text.draw(
        painter,
        env.mc_font,
        text,
        rect.x + 8.0 * s + arrow_w,
        rect.y + 3.0 * s,
        style,
        white(0.86),
    );
    rect
}

pub(super) fn draw_slider_track(
    painter: &mut Painter<'_>,
    track: Rect,
    t: f32,
    fill: Fill,
    s: f32,
) {
    let r = track.h * 0.5;
    painter.round_rect(track, r, Fill::Solid(white(0.16)));
    let filled = Rect::new(track.x, track.y, (track.w * t).max(track.h), track.h);
    painter.round_rect(filled, r, fill);
    let cx = track.x + track.w * t;
    let cy = track.y + track.h * 0.5;
    painter.circle(cx, cy + 0.6 * s, 6.5 * s, black(0.28));
    painter.circle(cx, cy, 6.0 * s, white(0.97));
}

pub(super) fn draw_checker(painter: &mut Painter<'_>, rect: Rect, s: f32) {
    let cell = (4.0 * s).max(2.0);
    let saved = painter.clip();
    painter.set_clip(Some(saved.map_or(rect, |c| c.intersect(&rect))));
    let cols = (rect.w / cell).ceil() as i32;
    let rows = (rect.h / cell).ceil() as i32;
    painter.rect(rect, white(0.85));
    for row in 0..rows {
        for col in 0..cols {
            if (row + col) % 2 == 0 {
                painter.rect(
                    Rect::new(
                        rect.x + col as f32 * cell,
                        rect.y + row as f32 * cell,
                        cell,
                        cell,
                    ),
                    css(150, 150, 150, 0.85),
                );
            }
        }
    }
    painter.set_clip(saved);
}

pub(super) fn draw_icon(painter: &mut Painter<'_>, icon: RowIcon, r: Rect, s: f32) {
    let (cx, cy) = r.center();
    let c = white(0.9);
    let lw = 1.3 * s;
    match icon {
        RowIcon::Eye | RowIcon::EyeOff => {
            let w = 6.0 * s;
            let h = 3.5 * s;
            painter.line(cx - w, cy, cx, cy - h, lw, c);
            painter.line(cx, cy - h, cx + w, cy, lw, c);
            painter.line(cx - w, cy, cx, cy + h, lw, c);
            painter.line(cx, cy + h, cx + w, cy, lw, c);
            painter.circle(cx, cy, 1.6 * s, c);
            if icon == RowIcon::EyeOff {
                painter.line(cx - w, cy + h + 1.0 * s, cx + w, cy - h - 1.0 * s, lw, c);
            }
        }
        RowIcon::Delete => {
            let d = 3.5 * s;
            painter.line(cx - d, cy - d, cx + d, cy + d, lw, c);
            painter.line(cx - d, cy + d, cx + d, cy - d, lw, c);
        }
        RowIcon::Play => {
            let d = 3.5 * s;
            painter.line(cx - d * 0.6, cy - d, cx + d, cy, lw, c);
            painter.line(cx + d, cy, cx - d * 0.6, cy + d, lw, c);
            painter.line(cx - d * 0.6, cy + d, cx - d * 0.6, cy - d, lw, c);
        }
        RowIcon::Stop => {
            let d = 3.0 * s;
            painter.round_rect(
                Rect::new(cx - d, cy - d, 2.0 * d, 2.0 * d),
                1.0 * s,
                Fill::Solid(c),
            );
        }
        RowIcon::Plus => {
            let d = 4.0 * s;
            painter.line(cx - d, cy, cx + d, cy, lw, c);
            painter.line(cx, cy - d, cx, cy + d, lw, c);
        }
        RowIcon::Refresh => {
            let d = 4.0 * s;
            let steps = 10;
            for i in 0..steps {
                let a0 = 0.6 + i as f32 / steps as f32 * 4.6;
                let a1 = 0.6 + (i + 1) as f32 / steps as f32 * 4.6;
                painter.line(
                    cx + a0.cos() * d,
                    cy + a0.sin() * d,
                    cx + a1.cos() * d,
                    cy + a1.sin() * d,
                    lw,
                    c,
                );
            }
            let tip = (cx + (5.2_f32).cos() * d, cy + (5.2_f32).sin() * d);
            painter.line(tip.0, tip.1, tip.0 + 2.5 * s, tip.1 - 0.5 * s, lw, c);
        }
    }
}

/// How a pill is lit ([`draw_pill_body`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PillState {
    /// A button at rest.
    Idle,
    /// Under the pointer (or armed, or its tray open).
    Hover,
    /// Shown but not clickable (Edit HUD without a world).
    Disabled,
}

/// A pill's colours: smoked Aero glass, dark enough that the white label reads over any scene
/// and over the HUD the taskbar may sit on, with a gloss on its upper half, a bright rim and a
/// dark line outside it that keeps the edge visible on bright scenes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct PillLook {
    /// The tint at the top and at the bottom.
    pub(super) fill: (Rgba, Rgba),
    /// The gloss over the upper half, at its top and at its foot.
    pub(super) gloss: (Rgba, Rgba),
    /// Light rising from the bottom edge (clear but hovered).
    pub(super) glow: Rgba,
    /// The bright rim just inside the edge.
    pub(super) rim: Rgba,
    /// The dark line just outside the edge.
    pub(super) outline: Rgba,
    /// The label's colour.
    pub(super) label: Rgba,
}

impl PillState {
    /// The colours of a pill in this state.
    pub(super) fn look(self) -> PillLook {
        match self {
            PillState::Idle => PillLook {
                fill: (css(40, 56, 78, 0.74), css(12, 18, 28, 0.84)),
                gloss: (white(0.26), white(0.05)),
                glow: css(120, 200, 255, 0.0),
                rim: white(0.50),
                outline: black(0.40),
                label: white(1.0),
            },
            PillState::Hover => PillLook {
                fill: (css(40, 78, 120, 0.82), css(12, 28, 48, 0.90)),
                gloss: (white(0.26), white(0.05)),
                glow: css(120, 200, 255, 0.26),
                rim: white(0.78),
                outline: black(0.40),
                label: white(1.0),
            },
            PillState::Disabled => PillLook {
                fill: (css(40, 56, 78, 0.56), css(12, 18, 28, 0.64)),
                gloss: (white(0.12), white(0.02)),
                glow: css(120, 200, 255, 0.0),
                rim: white(0.24),
                outline: black(0.25),
                label: white(0.66),
            },
        }
    }
}

/// An Aero taskbar pill (`.task-app`): smoked glass with a gloss and a light rim, a glow from
/// below and an inset underline when hovered.
pub(super) fn draw_pill(
    painter: &mut Painter<'_>,
    env: &mut MenuEnv<'_>,
    rect: Rect,
    label: &str,
    hover: bool,
    s: f32,
) {
    let state = if hover {
        PillState::Hover
    } else {
        PillState::Idle
    };
    draw_pill_body(painter, rect, state, s);
    let style = TextStyle::new(12.5 * s).weight(Weight::Semibold);
    let tw = env.text.measure(label, style, env.mc_font);
    let (_, lh) = env.text.metrics(style);
    shadowed(
        painter,
        env,
        label,
        rect.x + (rect.w - tw) * 0.5,
        rect.y + (rect.h - lh) * 0.5,
        style,
        state.look().label,
        s,
    );
}

/// A pill's glass body in `state` ([`PillState::look`]): the shadow, the tint, the gloss, the
/// rim and, hovered, a glow from below and the `.task-app` underline; no label.
pub(super) fn draw_pill_body(painter: &mut Painter<'_>, rect: Rect, state: PillState, s: f32) {
    let look = state.look();
    let r = 16.0 * s;
    painter.round_rect_shadow(
        rect,
        r,
        [10.0 * s, 4.0 * s, 10.0 * s, 18.0 * s],
        black(0.28),
    );
    painter.round_rect(
        rect,
        r,
        Fill::css_angle(rect, 180.0, look.fill.0, look.fill.1),
    );
    if look.glow[3] > 0.0 {
        let clear = [look.glow[0], look.glow[1], look.glow[2], 0.0];
        painter.round_rect(rect, r, Fill::css_angle(rect, 180.0, clear, look.glow));
    }
    // The gloss: a capsule over the upper half, inset far enough to stay inside the corners.
    let inset = 3.0 * s;
    let gloss = Rect::new(
        rect.x + inset,
        rect.y + inset,
        rect.w - 2.0 * inset,
        rect.h * 0.46 - inset,
    );
    painter.round_rect(
        gloss,
        gloss.h * 0.5,
        Fill::css_angle(gloss, 180.0, look.gloss.0, look.gloss.1),
    );
    painter.round_rect_stroke(rect, r, 1.0, -0.5, look.outline);
    painter.round_rect_stroke(rect, r, 1.0, 0.5, look.rim);
    if state == PillState::Hover {
        painter.line(
            rect.x + r,
            rect.bottom() - 2.0,
            rect.right() - r,
            rect.bottom() - 2.0,
            1.5,
            white(0.86),
        );
    }
}

/// `0xAARRGGBB` to `[h, s, v, a]`, all `0..=1`.
#[must_use]
pub fn argb_to_hsva(argb: u32) -> [f32; 4] {
    let [r, g, b, a] = paint::argb(argb);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d <= 0.0 {
        0.0
    } else if max == r {
        ((g - b) / d).rem_euclid(6.0) / 6.0
    } else if max == g {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    let s = if max <= 0.0 { 0.0 } else { d / max };
    [h, s, max, a]
}

/// `[h, s, v, a]` to `0xAARRGGBB`.
#[must_use]
pub fn hsva_to_argb([h, s, v, a]: [f32; 4]) -> u32 {
    let h = (h.clamp(0.0, 1.0) * 6.0) % 6.0;
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let byte = |f: f32| ((f + m).clamp(0.0, 1.0) * 255.0).round() as u32;
    ((a.clamp(0.0, 1.0) * 255.0).round() as u32) << 24 | byte(r) << 16 | byte(g) << 8 | byte(b)
}

#[cfg(test)]
mod tests {
    use super::super::layout::{MENU_DIM, NO_WORLD_HINT_COLOR};
    use super::*;

    /// `src` over the opaque `dst`, blended as the GUI blends: in sRGB values (the surface is
    /// not an sRGB format).
    fn over(src: Rgba, dst: [f32; 3]) -> [f32; 3] {
        [0, 1, 2].map(|i| src[i] * src[3] + dst[i] * (1.0 - src[3]))
    }

    /// `a` to `b` at `t`, colour and alpha, as a gradient interpolates.
    fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
        [0, 1, 2, 3].map(|i| a[i] + (b[i] - a[i]) * t)
    }

    /// The WCAG relative luminance of an sRGB colour.
    fn luminance(c: [f32; 3]) -> f32 {
        let linear = |v: f32| {
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(c[0]) + 0.7152 * linear(c[1]) + 0.0722 * linear(c[2])
    }

    /// The WCAG contrast ratio of two colours.
    fn contrast(a: [f32; 3], b: [f32; 3]) -> f32 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    /// The contrast of `text` drawn on a pill in `look` over a grey `backdrop`. Behind the text:
    /// the tint at its middle, the glow half way up, and the gloss at 60% of its fade. (The
    /// 12.5 dip label centred in the 38 dip pill has its cap tops about 15 dip down; the gloss
    /// runs from 3 to 17.5 dip, so it is fainter than that behind every glyph.)
    fn text_contrast(text: Rgba, look: &PillLook, backdrop: f32) -> f32 {
        let mut behind = over(mix(look.fill.0, look.fill.1, 0.5), [backdrop; 3]);
        let [r, g, b, a] = look.glow;
        behind = over([r, g, b, a * 0.5], behind);
        behind = over(mix(look.gloss.0, look.gloss.1, 0.6), behind);
        contrast(over(text, behind), behind)
    }

    /// The taskbar pills read over any scene (a clear pill's white label vanished over bright
    /// scenes and over the HUD the taskbar can sit on): an enabled label meets 4.5:1 (WCAG AA)
    /// over white, over the brightest scene the menu's dim leaves, and over black; a disabled
    /// label and its reason stay legible (3:1) over the dimmed scene and black, and look
    /// disabled: fainter than an enabled label, with a fainter rim.
    #[test]
    fn pill_labels_read_over_any_scene() {
        // The glass lights the scene by up to about 11% (caustics and edge light) before the
        // menu's dim; Color Grading's settings lift the dim, hence white as well.
        let dimmed = ((1.0 - MENU_DIM) * 1.11).min(1.0);
        for state in [PillState::Idle, PillState::Hover] {
            let look = state.look();
            for backdrop in [1.0, dimmed, 0.0] {
                let ratio = text_contrast(look.label, &look, backdrop);
                assert!(ratio >= 4.5, "{state:?} over {backdrop}: {ratio:.2}:1");
            }
        }
        let disabled = PillState::Disabled.look();
        for backdrop in [dimmed, 0.0] {
            for (what, text) in [("label", disabled.label), ("reason", NO_WORLD_HINT_COLOR)] {
                let ratio = text_contrast(text, &disabled, backdrop);
                assert!(
                    ratio >= 3.0,
                    "disabled {what} over {backdrop}: {ratio:.2}:1"
                );
            }
        }
        let (idle, hover) = (PillState::Idle.look(), PillState::Hover.look());
        assert!(
            disabled.label[3] < idle.label[3],
            "a disabled label is fainter"
        );
        assert!(disabled.rim[3] < idle.rim[3], "and so is its rim");
        assert!(
            hover.rim[3] > idle.rim[3] && hover.glow[3] > 0.0,
            "a hovered pill lights up"
        );
    }
}
