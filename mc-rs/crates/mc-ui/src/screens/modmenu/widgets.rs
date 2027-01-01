//! Shared drawing pieces (the Aero switch, value badge, slider track, pills, icons, text with its
//! soft shadow) and small helpers (time, sliders, colour conversions).

use std::time::Instant;

use mc_mods::{ModSettings, OptionKind, OptionValue, RowIcon};

use super::lens::{GlassElement, GlassKind};
use super::paint::{self, black, css, white, Fill, Painter, Rect, Rgba};
use super::text::{TextStyle, Weight};
use super::MenuEnv;

pub(super) const PILL_H: f32 = 38.0;

// ---- the glass's colours and sizes (design pixels) ----------------------------------------------
/// The menu's blue: what is on, filled or acts at once.
pub(super) const ACCENT: Rgba = css(38, 138, 246, 1.0);
/// The colour in a window's glass.
pub(super) const PANEL_TINT: Rgba = css(70, 130, 190, 0.06);
/// How far a window's rounded edge reaches in, and its shadow out.
pub(super) const PANEL_BEVEL: f32 = 18.0;
/// See [`PANEL_BEVEL`].
pub(super) const PANEL_SHADOW: f32 = 46.0;
/// The glass of what is picked, and of what the pointer is on.
pub(super) const SELECTED_TINT: Rgba = css(62, 130, 220, 0.52);
/// See [`SELECTED_TINT`].
pub(super) const HOVER_TINT: Rgba = css(220, 236, 255, 0.10);

/// How a row, an entry or a wheel slice stands out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowLook {
    /// Picked: a raised drop of light blue glass.
    Selected,
    /// Under the pointer: the same, clear.
    Hover,
}

impl RowLook {
    /// The glass for it, filling `rect`.
    pub(super) fn glass(self, rect: Rect, radius: f32, s: f32) -> GlassElement {
        let glass = GlassElement::new(GlassKind::Raised, rect, radius).bevel(7.0 * s);
        match self {
            RowLook::Selected => glass.tint(SELECTED_TINT).shadow(12.0 * s).lit(0.15),
            RowLook::Hover => glass.tint(HOVER_TINT),
        }
    }
}

/// The glass under a picked or hovered row.
pub(super) fn draw_row_pill(
    painter: &mut Painter<'_>,
    rect: Rect,
    radius: f32,
    look: RowLook,
    s: f32,
) {
    painter.glass(look.glass(rect, radius, s));
}

/// A field or a frame pressed into the glass; `lit`: under the pointer or typed into.
pub(super) fn draw_well(painter: &mut Painter<'_>, rect: Rect, radius: f32, lit: bool, s: f32) {
    painter.glass(
        GlassElement::new(GlassKind::Well, rect, radius)
            .bevel(5.0 * s)
            .lit(if lit { 1.0 } else { 0.0 }),
    );
}

/// A small raised button's glass in `tint`.
pub(super) fn draw_chip(
    painter: &mut Painter<'_>,
    rect: Rect,
    radius: f32,
    tint: Rgba,
    hover: bool,
    s: f32,
) {
    painter.glass(
        GlassElement::new(GlassKind::Raised, rect, radius)
            .tint(tint)
            .bevel(5.0 * s)
            .shadow(4.0 * s)
            .lit(if hover { 0.8 } else { 0.1 }),
    );
}
/// A plain button's glass.
pub(super) const CHIP_TINT: Rgba = css(214, 230, 250, 0.16);
/// A button that is switched on (a pin, the picked tab).
pub(super) const LIT_TINT: Rgba = [ACCENT[0], ACCENT[1], ACCENT[2], 0.62];
/// An armed button: the next click deletes or resets something.
pub(super) const ARMED_TINT: Rgba = css(226, 62, 54, 0.66);
/// A button that cannot be used now.
pub(super) const OFF_TINT: Rgba = css(214, 230, 250, 0.03);

/// A frame around a note, coloured like a warning.
pub(super) fn draw_note(painter: &mut Painter<'_>, rect: Rect, radius: f32, tint: Rgba, s: f32) {
    painter.glass(
        GlassElement::new(GlassKind::Well, rect, radius)
            .tint(tint)
            .bevel(5.0 * s),
    );
}

/// How long an armed "Reset to defaults" or profile delete waits for its second click.
pub(super) const ARM_MS: u128 = 3000;

pub(super) fn ms_since(since: Instant, now: Instant) -> f32 {
    now.saturating_duration_since(since).as_secs_f32() * 1000.0
}

/// An armed button (clicked once at `at`) still takes its confirming second click at `now`.
pub(super) fn still_armed(at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(at).as_millis() < ARM_MS
}

// ---- small pieces -------------------------------------------------------------------------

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

/// A section's title inside a window: small and semibold, in the case it is written in.
pub(super) fn section_style(s: f32) -> TextStyle {
    TextStyle::new(12.0 * s).weight(Weight::Semibold)
}

/// Where a text's shadow is drawn (design pixels right and down) and how dark.
const TEXT_SHADOW: [(f32, f32, f32); 3] = [(-0.9, 0.6, 0.20), (0.9, 0.6, 0.20), (0.0, 1.3, 0.26)];

/// Text with a soft dark shadow around it, so it reads on glass that hardly darkens the game.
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
    let [a, b, c] = TEXT_SHADOW.map(|(dx, dy, depth)| {
        let (x, y) = (x + dx * s, y + (dy * s).max(dy));
        (x, y, black(depth * color[3]))
    });
    let layers = [a, b, c, (x, y, color)];
    env.text
        .draw_layers(painter, env.mc_font, text, style, &layers)
}

/// The switch: a groove that fills with the menu's blue, and a glass bead in it; `t` = 0 off ..
/// 1 on.
pub(super) fn draw_switch(painter: &mut Painter<'_>, rect: Rect, t: f32, hover: bool) {
    let r = rect.h * 0.5;
    let unit = rect.h / 20.0;
    let tint = [ACCENT[0], ACCENT[1], ACCENT[2], 0.88 * t];
    let track = GlassElement::new(GlassKind::Well, rect, r)
        .tint(tint)
        .bevel(4.0 * unit)
        .lit(if hover { 0.8 } else { 0.25 });
    painter.glass(track);
    let bead = r - 2.0 * unit;
    let cx = rect.x + r + (rect.w - 2.0 * r) * t;
    painter.glass(
        GlassElement::disc(GlassKind::Bead, cx, rect.y + r, bead)
            .tint(tint)
            .bevel(4.0 * unit)
            .shadow(5.0 * unit),
    );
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
    draw_chip(painter, rect, rect.h * 0.5, CHIP_TINT, hover, s);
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

/// A slider: a groove, filled up to `t` with `fill` (`None`: the menu's blue), and a glass bead.
pub(super) fn draw_slider_track(
    painter: &mut Painter<'_>,
    track: Rect,
    t: f32,
    fill: Option<Rgba>,
    s: f32,
) {
    // The bead stays over the groove at both ends.
    let half = 10.0 * s;
    let cx = track.x + half + (track.w - 2.0 * half) * t;
    let cy = track.y + track.h * 0.5;
    let groove = Rect::new(track.x, cy - 3.5 * s, track.w, 7.0 * s);
    let r = groove.h * 0.5;
    painter.glass(GlassElement::new(GlassKind::Well, groove, r).bevel(3.0 * s));
    let fill = fill.unwrap_or([ACCENT[0], ACCENT[1], ACCENT[2], 0.92]);
    if t > 0.0 {
        let filled = Rect::new(groove.x, groove.y, cx - groove.x, groove.h);
        painter.glass(
            GlassElement::new(GlassKind::Raised, filled, r)
                .tint(fill)
                .bevel(3.0 * s)
                .shadow(5.0 * s),
        );
    }
    let bead = Rect::new(cx - 10.0 * s, cy - 7.0 * s, 20.0 * s, 14.0 * s);
    painter.glass(
        GlassElement::new(GlassKind::Bead, bead, 7.0 * s)
            .tint(fill)
            .bevel(5.0 * s)
            .shadow(7.0 * s),
    );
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

/// A button of the HUD editor's bar, over the game itself: a smoked drop of glass, dark enough that
/// its white label reads over any scene.
pub(super) fn draw_pill(
    painter: &mut Painter<'_>,
    env: &mut MenuEnv<'_>,
    rect: Rect,
    label: &str,
    hover: bool,
    s: f32,
) {
    let radius = rect.h * 0.5;
    painter.glass(
        GlassElement::new(GlassKind::Panel, rect, radius)
            .tint(css(20, 52, 96, if hover { 0.36 } else { 0.52 }))
            .bevel(9.0 * s)
            .shadow(16.0 * s),
    );
    if hover {
        draw_row_pill(
            painter,
            rect.inset(3.0 * s),
            radius - 3.0 * s,
            RowLook::Hover,
            s,
        );
    }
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
        white(1.0),
        s,
    );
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
