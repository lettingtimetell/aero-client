//! Window 1 of the mod menu: the search pill, the wheel of categories and the dock under it (My
//! setup, Keybinds, Profiles, Voice, Edit HUD), all of the same glass as the two windows beside
//! them. The wheel's hub opens All mods.
//!
//! While searching, each slice shows how many results it holds and a click on it narrows the
//! results to it.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use mc_mods::menu_layout::CATEGORIES;

use super::layout::{Area, WINDOW_RADIUS};
use super::lens::{GlassElement, GlassKind, Slice};
use super::paint::{black, css, white, Painter, Rect, Rgba};
use super::state::{NavRow, Pane, Target, View, WheelHit};
use super::text::{TextStyle, Weight};
use super::voice::VoicePage;
use super::widgets::{
    draw_focus_ring, draw_row_pill, shadowed, RowLook, ACCENT, HOVER_TINT, PANEL_BEVEL,
    PANEL_SHADOW, PANEL_TINT, SELECTED_TINT,
};
use super::{MenuEnv, ModMenuScreen};

/// The search pill's height.
const SEARCH_H: f32 = 44.0;
/// The dock's height.
const DOCK_H: f32 = 74.0;
/// The hub's radius, as a share of the wheel's.
const HUB: f32 = 0.29;
/// The space between a lit slice and its neighbours, the hub and the wheel's rim.
const SLICE_PAD: f32 = 5.0;
/// How many pieces a line between two slices fades in.
const CUT_PIECES: usize = 8;
/// The wheel radius the slices' text is designed for.
const DESIGN_R: f32 = 215.0;

/// Where window 1's parts sit, in physical pixels.
#[derive(Debug, Clone, Copy)]
pub(super) struct Column {
    /// The search pill.
    search: Rect,
    /// The wheel's centre and radius.
    cx: f32,
    cy: f32,
    r: f32,
    /// The dock's bar.
    dock: Rect,
}

/// Window 1's parts in `frame`: the search level with the other windows' tops, the dock with
/// their feet, and the wheel as large as fits between them.
fn column(frame: Rect, s: f32) -> Column {
    let search = Rect::new(frame.x, frame.y, frame.w, SEARCH_H * s);
    let dock = Rect::new(frame.x, frame.bottom() - DOCK_H * s, frame.w, DOCK_H * s);
    let (top, bottom) = (search.bottom() + 14.0 * s, dock.y - 14.0 * s);
    Column {
        search,
        cx: frame.x + frame.w * 0.5,
        cy: (top + bottom) * 0.5,
        r: ((bottom - top) * 0.5).min(frame.w * 0.5).max(60.0 * s),
        dock,
    }
}

/// The little line drawings on the slices and the quick buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Glyph {
    Hud,
    Sword,
    Globe,
    Sun,
    Chat,
    Mouse,
    Eye,
    Window,
    Star,
    Keys,
    Layers,
    Pencil,
    Voice,
}

/// A category's drawing, by its title.
fn category_glyph(title: &str) -> Glyph {
    match title {
        "HUD" => Glyph::Hud,
        "PvP" => Glyph::Sword,
        "World" => Glyph::Globe,
        "Graphics" => Glyph::Sun,
        "Controls" => Glyph::Mouse,
        "Visuals" => Glyph::Eye,
        "Interface" => Glyph::Window,
        t if t.starts_with("Chat") => Glyph::Chat,
        _ => Glyph::Star,
    }
}

/// A circle outline `lw` wide.
fn ring_at(painter: &mut Painter<'_>, (x, y): (f32, f32), r: f32, lw: f32, c: Rgba) {
    painter.round_rect_stroke(
        Rect::new(x - r, y - r, r * 2.0, r * 2.0),
        r,
        lw,
        lw * 0.5,
        c,
    );
}

/// Lines through `points` (`closed`: back to the first).
fn poly_at(painter: &mut Painter<'_>, points: &[(f32, f32)], closed: bool, lw: f32, c: Rgba) {
    for pair in points.windows(2) {
        painter.line(pair[0].0, pair[0].1, pair[1].0, pair[1].1, lw, c);
    }
    if closed && points.len() > 2 {
        let (a, b) = (points[points.len() - 1], points[0]);
        painter.line(a.0, a.1, b.0, b.1, lw, c);
    }
}

/// `glyph` in a `size` box centred on `(cx, cy)`, in lines `size / 12` wide.
#[allow(clippy::too_many_lines)]
fn draw_glyph(painter: &mut Painter<'_>, glyph: Glyph, (cx, cy): (f32, f32), size: f32, c: Rgba) {
    use std::f32::consts::{FRAC_PI_4, PI, TAU};
    let h = size * 0.5;
    let lw = (size / 12.0).max(1.0);
    let ring =
        |painter: &mut Painter<'_>, x: f32, y: f32, r: f32| ring_at(painter, (x, y), r, lw, c);
    let poly = |painter: &mut Painter<'_>, points: &[(f32, f32)], closed: bool| {
        poly_at(painter, points, closed, lw, c)
    };
    match glyph {
        Glyph::Hud => {
            let screen = Rect::new(cx - h, cy - h * 0.8, h * 2.0, h * 1.35);
            painter.round_rect_stroke(screen, h * 0.22, lw, lw * 0.5, c);
            for (dx, top) in [(-0.45, 0.0), (0.0, -0.35), (0.45, 0.12)] {
                painter.line(cx + dx * h, cy + h * 0.3, cx + dx * h, cy + top * h, lw, c);
            }
            painter.line(
                cx - h * 0.4,
                cy + h * 0.9,
                cx + h * 0.4,
                cy + h * 0.9,
                lw,
                c,
            );
        }
        Glyph::Sword => {
            painter.line(
                cx - h * 0.35,
                cy + h * 0.35,
                cx + h * 0.9,
                cy - h * 0.9,
                lw,
                c,
            );
            painter.line(
                cx - h * 0.72,
                cy - h * 0.02,
                cx + h * 0.02,
                cy + h * 0.72,
                lw,
                c,
            );
            painter.line(
                cx - h * 0.35,
                cy + h * 0.35,
                cx - h * 0.85,
                cy + h * 0.85,
                lw,
                c,
            );
        }
        Glyph::Globe => {
            let r = h * 0.9;
            ring(painter, cx, cy, r);
            painter.line(cx - r, cy, cx + r, cy, lw, c);
            // The two meridians: arcs of a larger circle through the poles.
            let d = r * 0.886;
            let k = (r / d).atan();
            let big = d + r * 0.45;
            painter.arc(cx + d, cy, big, PI - k, PI + k, lw, c);
            painter.arc(cx - d, cy, big, -k, k, lw, c);
        }
        Glyph::Sun => {
            ring(painter, cx, cy, h * 0.4);
            for i in 0..8 {
                let a = i as f32 * FRAC_PI_4;
                let (dx, dy) = (a.cos(), a.sin());
                painter.line(
                    cx + dx * h * 0.64,
                    cy + dy * h * 0.64,
                    cx + dx * h * 0.95,
                    cy + dy * h * 0.95,
                    lw,
                    c,
                );
            }
        }
        Glyph::Chat => {
            let bubble = Rect::new(cx - h * 0.9, cy - h * 0.8, h * 1.8, h * 1.25);
            painter.round_rect_stroke(bubble, h * 0.3, lw, lw * 0.5, c);
            poly(
                painter,
                &[
                    (cx - h * 0.45, cy + h * 0.45),
                    (cx - h * 0.62, cy + h * 0.92),
                    (cx - h * 0.05, cy + h * 0.45),
                ],
                false,
            );
        }
        Glyph::Mouse => {
            let body = Rect::new(cx - h * 0.56, cy - h * 0.92, h * 1.12, h * 1.84);
            painter.round_rect_stroke(body, h * 0.56, lw, lw * 0.5, c);
            painter.line(cx, cy - h * 0.92, cx, cy - h * 0.34, lw, c);
        }
        Glyph::Eye => {
            // Two arcs through the corners of the eye.
            let (d, r) = (h * 0.72, h * 1.2);
            let k = (d / r).asin();
            painter.arc(cx, cy + d, r, PI + k, TAU - k, lw, c);
            painter.arc(cx, cy - d, r, k, PI - k, lw, c);
            ring(painter, cx, cy, h * 0.3);
        }
        Glyph::Window => {
            let frame = Rect::new(cx - h * 0.95, cy - h * 0.78, h * 1.9, h * 1.56);
            painter.round_rect_stroke(frame, h * 0.24, lw, lw * 0.5, c);
            let y = cy - h * 0.32;
            painter.line(cx - h * 0.95, y, cx + h * 0.95, y, lw, c);
            painter.circle(cx - h * 0.62, cy - h * 0.55, lw * 0.6, c);
            painter.line(
                cx - h * 0.5,
                cy + h * 0.18,
                cx + h * 0.5,
                cy + h * 0.18,
                lw,
                c,
            );
        }
        Glyph::Star => {
            let points: Vec<(f32, f32)> = (0..10)
                .map(|i| {
                    let a = -PI * 0.5 + i as f32 * PI / 5.0;
                    let r = if i % 2 == 0 { h * 0.95 } else { h * 0.42 };
                    (cx + a.cos() * r, cy + a.sin() * r + h * 0.06)
                })
                .collect();
            poly(painter, &points, true);
        }
        Glyph::Keys => {
            let board = Rect::new(cx - h, cy - h * 0.66, h * 2.0, h * 1.32);
            painter.round_rect_stroke(board, h * 0.24, lw, lw * 0.5, c);
            for dx in [-0.5, 0.0, 0.5] {
                painter.circle(cx + dx * h, cy - h * 0.18, lw * 0.75, c);
            }
            painter.line(
                cx - h * 0.45,
                cy + h * 0.3,
                cx + h * 0.45,
                cy + h * 0.3,
                lw,
                c,
            );
        }
        Glyph::Layers => {
            poly(
                painter,
                &[
                    (cx, cy - h * 0.82),
                    (cx + h * 0.92, cy - h * 0.32),
                    (cx, cy + h * 0.18),
                    (cx - h * 0.92, cy - h * 0.32),
                ],
                true,
            );
            poly(
                painter,
                &[
                    (cx - h * 0.92, cy + h * 0.2),
                    (cx, cy + h * 0.72),
                    (cx + h * 0.92, cy + h * 0.2),
                ],
                false,
            );
        }
        Glyph::Pencil => {
            poly(
                painter,
                &[
                    (cx - h * 0.78, cy + h * 0.42),
                    (cx + h * 0.42, cy - h * 0.78),
                    (cx + h * 0.78, cy - h * 0.42),
                    (cx - h * 0.42, cy + h * 0.78),
                ],
                false,
            );
            poly(
                painter,
                &[
                    (cx - h * 0.78, cy + h * 0.42),
                    (cx - h * 0.9, cy + h * 0.9),
                    (cx - h * 0.42, cy + h * 0.78),
                ],
                false,
            );
            painter.line(
                cx + h * 0.42,
                cy - h * 0.78,
                cx + h * 0.78,
                cy - h * 0.42,
                lw,
                c,
            );
            painter.line(
                cx + h * 0.18,
                cy - h * 0.54,
                cx + h * 0.54,
                cy - h * 0.18,
                lw,
                c,
            );
        }
        // A microphone on its stand.
        Glyph::Voice => {
            let head = Rect::new(cx - h * 0.3, cy - h * 0.92, h * 0.6, h * 1.1);
            painter.round_rect_stroke(head, h * 0.3, lw, lw * 0.5, c);
            painter.arc(cx, cy - h * 0.1, h * 0.62, 0.15, PI - 0.15, lw, c);
            painter.line(cx, cy + h * 0.52, cx, cy + h * 0.92, lw, c);
        }
    }
}

/// What a slice shows this frame.
struct SliceLook {
    lit: bool,
    hover: bool,
    /// While searching: it holds no result.
    empty: bool,
}

impl ModMenuScreen {
    /// Window 1 in `frame`.
    pub(super) fn draw_wheel_column(
        &mut self,
        painter: &mut Painter<'_>,
        env: &mut MenuEnv<'_>,
        frame: Rect,
        s: f32,
    ) {
        let pane = Pane::Sidebar.index();
        // Nothing in this window scrolls.
        self.max_scroll[pane] = 0.0;
        if self.reveal_nav == Some(Pane::Sidebar) {
            self.reveal_nav = None;
        }
        let column = column(frame, s);
        let area = Area {
            x: column.search.x,
            y: column.search.y,
            w: column.search.w,
            clip: Rect::new(0.0, 0.0, env.screen.0, env.screen.1),
            s,
            interactive: self.interactive(),
            pane: Pane::Sidebar,
        };
        self.draw_search_field(painter, env, column.search, &area);
        self.draw_wheel(painter, env, &column, s);
        self.draw_dock(painter, env, column.dock, s);
    }

    /// The keyboard is on window 1's row `index`.
    fn on_sidebar_row(&self, index: usize) -> bool {
        let pane = Pane::Sidebar.index();
        self.keyboard && self.pane == Pane::Sidebar && self.cursors[pane] == Some(index)
    }

    /// The pointer over the menu in this painter's (un-offset) coordinates, when it can click.
    fn pointer(&self, painter: &Painter<'_>) -> Option<(f32, f32)> {
        let live = self.interactive() && self.drag.is_none();
        live.then_some((
            self.cursor.0 - painter.offset.0,
            self.cursor.1 - painter.offset.1,
        ))
    }

    /// The wheel: a slice per category, clockwise from the top, each with its drawing, its name
    /// and how many of its mods are on, around the hub.
    #[allow(clippy::too_many_lines)]
    fn draw_wheel(
        &mut self,
        painter: &mut Painter<'_>,
        env: &mut MenuEnv<'_>,
        column: &Column,
        s: f32,
    ) {
        let settings = env.settings;
        let searching = self.searching();
        let sidebar = Pane::Sidebar.index();
        let slices = CATEGORIES.len();
        let (cx, cy, r_out) = (column.cx, column.cy, column.r);
        let r_in = r_out * HUB;
        let (ox, oy) = painter.offset;
        let wheel = WheelHit {
            cx: cx + ox,
            cy: cy + oy,
            r_in,
            r_out,
            slices,
        };
        self.wheel = Some(wheel);
        let pointer = self.pointer(painter);
        let hovered = pointer.and_then(|(x, y)| wheel.slice_at(x + ox, y + oy));
        let hub_hover = pointer.is_some_and(|(x, y)| (x - cx).hypot(y - cy) < r_in);
        let bounds = Rect::new(cx - r_out, cy - r_out, r_out * 2.0, r_out * 2.0);
        if self.interactive() {
            self.hits.push((bounds.offset(ox, oy), Target::Wheel));
        }
        let active = if searching {
            self.narrow.unwrap_or(View::AllMods)
        } else {
            self.view.unwrap_or(View::MySetup)
        };

        painter.glass(
            GlassElement::disc(GlassKind::Panel, cx, cy, r_out)
                .tint(PANEL_TINT)
                .bevel(PANEL_BEVEL * 1.25 * s)
                .shadow(PANEL_SHADOW * s),
        );
        let step = TAU / slices.max(1) as f32;
        // Faint lines between the slices, fading out towards the hub and the rim.
        for i in 0..slices {
            let a = -FRAC_PI_2 - step * 0.5 + step * i as f32;
            let (dx, dy) = (a.cos(), a.sin());
            let (r0, r1) = (r_in + 12.0 * s, r_out - 12.0 * s);
            let at = |t: f32| r0 + (r1 - r0) * t;
            for piece in 0..CUT_PIECES {
                let (t0, t1) = (
                    piece as f32 / CUT_PIECES as f32,
                    (piece + 1) as f32 / CUT_PIECES as f32,
                );
                let strength = ((t0 + t1) * 0.5 * PI).sin();
                painter.line(
                    cx + dx * at(t0),
                    cy + dy * at(t0),
                    cx + dx * at(t1),
                    cy + dy * at(t1),
                    s.max(1.0),
                    white(0.17 * strength),
                );
            }
        }
        // The slices' glass first, so a highlight on its way passes under every name.
        let first_row = self.nav[sidebar].len();
        for i in 0..slices {
            let Ok(c) = u8::try_from(i) else {
                break;
            };
            let view = View::Category(c);
            let mid = -FRAC_PI_2 + step * i as f32;
            let focused = self.on_sidebar_row(first_row + i);
            let glow = self
                .motion
                .glow(Target::Nav(view), hovered == Some(i) && active != view);
            if focused || glow > 0.0 {
                let strength = if focused { 1.0 } else { glow };
                let at = (mid, step);
                draw_slice(
                    painter,
                    column,
                    r_in,
                    at,
                    RowLook::Hover,
                    strength,
                    focused,
                    s,
                );
            }
        }
        let lit_slice = match active {
            View::Category(c) if usize::from(c) < slices => Some(-FRAC_PI_2 + step * f32::from(c)),
            _ => None,
        };
        let (mid, shown) = self.motion.slice.step_round(lit_slice, self.motion.k);
        if shown > 0.0 {
            let at = (mid, step);
            draw_slice(
                painter,
                column,
                r_in,
                at,
                RowLook::Selected,
                shown,
                false,
                s,
            );
        }
        for (i, category) in CATEGORIES.iter().enumerate() {
            let Ok(c) = u8::try_from(i) else {
                break;
            };
            let view = View::Category(c);
            let found = if searching {
                self.found_count_in(settings, view)
            } else {
                0
            };
            let look = SliceLook {
                lit: active == view,
                hover: hovered == Some(i),
                empty: searching && found == 0,
            };
            let mid = -FRAC_PI_2 + step * i as f32;
            // The count: mods on, or results while searching.
            let count = if searching {
                format!("{found} found")
            } else {
                let listed = self.count_mods(|m| self.view_lists(settings, view, m));
                let on = self
                    .count_mods(|m| self.view_lists(settings, view, m) && settings.enabled_at(m));
                format!("{on} of {listed} on")
            };
            draw_slice_text(
                painter,
                env,
                column,
                r_in,
                (mid, step),
                category.title,
                &count,
                &look,
                s,
            );
            self.nav[sidebar].push(NavRow {
                enter: Target::Nav(view),
                space: None,
                span: (0.0, 0.0),
            });
        }

        // The hub: a raised button that opens All mods.
        let lit = active == View::AllMods;
        painter.glass(
            GlassElement::disc(GlassKind::Raised, cx, cy, r_in)
                .tint(if lit { SELECTED_TINT } else { HOVER_TINT })
                .bevel(11.0 * s)
                .shadow(16.0 * s)
                .lit(if hub_hover { 0.9 } else { 0.25 }),
        );
        if self.on_sidebar_row(self.nav[sidebar].len()) {
            let hub = Rect::new(cx - r_in, cy - r_in, r_in * 2.0, r_in * 2.0);
            draw_focus_ring(painter, hub, r_in, s);
        }
        let count = if searching {
            format!("{} found", self.found_total())
        } else {
            let total = self.order.mods.len();
            let on = self.count_mods(|m| settings.enabled_at(m));
            format!("{on} of {total} on")
        };
        let f = (r_out / s / DESIGN_R).clamp(0.7, 1.2);
        let name_style = TextStyle::new((15.0 * f).max(12.0) * s).weight(Weight::Semibold);
        let count_style = TextStyle::new((11.5 * f).max(10.5) * s);
        let (_, name_h) = env.text.metrics(name_style);
        let (_, count_h) = env.text.metrics(count_style);
        let top = cy - (name_h + count_h) * 0.5;
        centred(painter, env, "All mods", cx, top, name_style, white(1.0), s);
        centred(
            painter,
            env,
            &count,
            cx,
            top + name_h,
            count_style,
            white(0.80),
            s,
        );
        if self.interactive() {
            // The square inside the round hub, over the wheel's own target.
            let side = r_in * std::f32::consts::SQRT_2;
            let inner = Rect::new(cx - side * 0.5, cy - side * 0.5, side, side);
            self.hits
                .push((inner.offset(ox, oy), Target::Nav(View::AllMods)));
        }
        self.nav[sidebar].push(NavRow {
            enter: Target::Nav(View::AllMods),
            space: None,
            span: (0.0, 0.0),
        });
    }

    /// The dock: one bar of glass with My setup, Keybinds, Profiles, Voice (only for who uses it)
    /// and Edit HUD, each a drawing over its label. Edit HUD is the one that acts at once: it is
    /// always raised, and only what is open is as blue as the wheel's lit slice.
    #[allow(clippy::too_many_lines)]
    fn draw_dock(&mut self, painter: &mut Painter<'_>, env: &mut MenuEnv<'_>, bar: Rect, s: f32) {
        let settings = env.settings;
        let searching = self.searching();
        let sidebar = Pane::Sidebar.index();
        let setup = if searching {
            self.found_count_in(settings, View::MySetup)
        } else {
            self.my_setup_len(settings)
        };
        let saved = self
            .profiles_badge(env)
            .count
            .filter(|_| !searching)
            .unwrap_or(0);
        let keys_clash = !searching && self.keybinds_badge(env).warn;
        let voice = env.game.voice.filter(|voice| voice.on);
        let invited = voice.is_some_and(|voice| !voice.invitations.is_empty());
        let edit = if self.return_to_hud {
            "Back to HUD"
        } else {
            "Edit HUD"
        };
        let people = View::Voice(VoicePage::People);
        // What it opens, its label, its drawing, its count and its warning mark.
        let mut items = vec![
            (Some(View::MySetup), "My setup", Glyph::Star, setup, false),
            (Some(View::Keybinds), "Keybinds", Glyph::Keys, 0, keys_clash),
            (
                Some(View::Profiles),
                "Profiles",
                Glyph::Layers,
                saved,
                false,
            ),
        ];
        if voice.is_some() {
            items.push((Some(people), "Voice", Glyph::Voice, 0, invited));
        }
        items.push((None, edit, Glyph::Pencil, 0, false));
        painter.glass(
            GlassElement::new(GlassKind::Panel, bar, WINDOW_RADIUS * s)
                .tint(PANEL_TINT)
                .bevel(PANEL_BEVEL * s)
                .shadow(PANEL_SHADOW * 0.8 * s),
        );
        let pad = 7.0 * s;
        let gap = 3.0 * s;
        let n = items.len() as f32;
        let w = (bar.w - 2.0 * pad - gap * (n - 1.0)) / n;
        let radius = (WINDOW_RADIUS - 7.0) * s;
        let active = if searching { self.narrow } else { self.view };
        let pointer = self.pointer(painter);
        let button = |i: usize| {
            let x = bar.x + pad + (w + gap) * i as f32;
            Rect::new(x, bar.y + pad, w, bar.h - 2.0 * pad)
        };
        let lit_button = items
            .iter()
            .position(|(view, ..)| view.is_some() && *view == active)
            .map(|i| [button(i).x, 0.0, 0.0, 0.0]);
        let ([x, ..], shown) = self.motion.dock.step(lit_button, self.motion.k);
        if shown > 0.0 {
            let alpha = painter.alpha;
            painter.alpha *= shown;
            let rect = Rect { x, ..button(0) };
            draw_row_pill(painter, rect, radius, RowLook::Selected, s);
            painter.alpha = alpha;
        }
        for (i, (view, label, glyph, count, warn)) in items.into_iter().enumerate() {
            let rect = button(i);
            let hover = pointer.is_some_and(|(x, y)| rect.contains(x, y));
            let disabled = view.is_none() && self.no_world;
            let lit = view.is_some() && view == active;
            if view.is_none() && !disabled {
                let tint = [
                    ACCENT[0],
                    ACCENT[1],
                    ACCENT[2],
                    if hover { 0.44 } else { 0.18 },
                ];
                painter.glass(
                    GlassElement::new(GlassKind::Raised, rect, radius)
                        .tint(tint)
                        .bevel(8.0 * s)
                        .shadow(10.0 * s)
                        .lit(if hover { 0.8 } else { 0.2 }),
                );
            } else if let Some(view) = view.filter(|_| !lit) {
                let glow = self.motion.glow(Target::Nav(view), hover && !disabled);
                let alpha = painter.alpha;
                painter.alpha *= glow;
                draw_row_pill(painter, rect, radius, RowLook::Hover, s);
                painter.alpha = alpha;
            }
            if self.on_sidebar_row(self.nav[sidebar].len()) {
                draw_focus_ring(painter, rect, radius, s);
            }
            let color = if disabled || (searching && view == Some(View::MySetup) && count == 0) {
                white(0.45)
            } else if lit || hover || view.is_none() {
                white(1.0)
            } else {
                white(0.90)
            };
            let cx = rect.x + rect.w * 0.5;
            let icon = 19.0 * s;
            let icon_y = rect.y + 10.0 * s + icon * 0.5;
            glyph_shadowed(painter, glyph, (cx, icon_y), icon, color, s);
            let mut style = TextStyle::new(11.5 * s).weight(Weight::Semibold);
            let room = rect.w - 6.0 * s;
            let natural = env.text.measure(label, style, env.mc_font);
            if natural > room {
                style.size *= room / natural;
            }
            let (_, lh) = env.text.metrics(style);
            let y = rect.bottom() - 8.0 * s - lh;
            centred(painter, env, label, cx, y, style, color, s);
            if count > 0 {
                let style = TextStyle::new(10.5 * s).weight(Weight::Semibold);
                let text = count.to_string();
                shadowed(
                    painter,
                    env,
                    &text,
                    cx + icon * 0.5 + 5.0 * s,
                    rect.y + 6.0 * s,
                    style,
                    white(0.80),
                    s,
                );
            }
            if warn {
                let at = (cx + icon * 0.5 + 10.0 * s, rect.y + 13.0 * s);
                super::keybinds::draw_warn_mark(painter, at.0, at.1, s, css(255, 196, 82, 0.95));
            }
            let target = match view {
                Some(view) => Some(Target::Nav(view)),
                None => (!disabled).then_some(Target::EditHud),
            };
            if hover {
                let tip = match view {
                    None if disabled => {
                        Some("Edit HUD needs a world. Join a server, then open the menu again.")
                    }
                    Some(View::Keybinds) if warn => {
                        Some("Two things share a key: open Keybinds to see which.")
                    }
                    Some(View::Voice(_)) if warn => Some("Somebody invited you to a group."),
                    _ => None,
                };
                if let Some(tip) = tip {
                    // Under the dock, so it covers none of its names.
                    self.set_tooltip(tip, (rect.x - 14.0 * s, bar.bottom() - 10.0 * s));
                }
            }
            if let Some(target) = target {
                if self.interactive() {
                    let (ox, oy) = painter.offset;
                    self.hits.push((rect.offset(ox, oy), target));
                }
                self.nav[sidebar].push(NavRow {
                    enter: target,
                    space: None,
                    span: (0.0, 0.0),
                });
            }
        }
    }
}

/// `text` centred on `cx`, with the menu's soft shadow.
#[allow(clippy::too_many_arguments)]
fn centred(
    painter: &mut Painter<'_>,
    env: &mut MenuEnv<'_>,
    text: &str,
    cx: f32,
    y: f32,
    style: TextStyle,
    color: Rgba,
    s: f32,
) {
    let w = env.text.measure(text, style, env.mc_font);
    shadowed(painter, env, text, cx - w * 0.5, y, style, color, s);
}

/// The glass of a slice, `at` its middle's direction and its width in radians, `shown` of it.
#[allow(clippy::too_many_arguments)]
fn draw_slice(
    painter: &mut Painter<'_>,
    column: &Column,
    r_in: f32,
    at: (f32, f32),
    look: RowLook,
    shown: f32,
    focused: bool,
    s: f32,
) {
    let pad = SLICE_PAD * s;
    let (r0, r1) = (r_in + 4.0 * s + pad, column.r - pad);
    let half = at.1 * 0.5 - pad * 0.8 / ((r0 + r1) * 0.5);
    let bounds = Rect::new(column.cx - r1, column.cy - r1, r1 * 2.0, r1 * 2.0);
    let mut glass = look.glass(bounds, 17.0 * s, s).bevel(9.0 * s);
    glass.slice = Some(Slice {
        r_in: r0,
        r_out: r1,
        mid: at.0,
        half,
    });
    glass.alpha = shown;
    if focused {
        glass.lit = 1.0;
    }
    painter.glass(glass);
}

/// A slice's drawing, name (on two lines at " & " when it is too wide) and count.
#[allow(clippy::too_many_arguments)]
fn draw_slice_text(
    painter: &mut Painter<'_>,
    env: &mut MenuEnv<'_>,
    column: &Column,
    r_in: f32,
    at: (f32, f32),
    title: &str,
    count: &str,
    look: &SliceLook,
    s: f32,
) {
    let f = (column.r / s / DESIGN_R).clamp(0.7, 1.2);
    let name_style = TextStyle::new((14.5 * f).max(12.0) * s).weight(Weight::Semibold);
    let count_style = TextStyle::new((11.5 * f).max(10.5) * s);
    let (_, name_h) = env.text.metrics(name_style);
    let (_, count_h) = env.text.metrics(count_style);
    let icon = 23.0 * f * s;
    let icon_gap = 5.0 * f * s;
    let lr = r_in + (column.r - r_in) * 0.54;
    let room = 2.0 * lr * (at.1 * 0.5).sin() * 0.94;
    let lines: Vec<&str> = match title.find(" & ") {
        Some(cut) if env.text.measure(title, name_style, env.mc_font) > room => {
            vec![&title[..cut + 2], &title[cut + 3..]]
        }
        _ => vec![title],
    };
    let block = icon + icon_gap + lines.len() as f32 * name_h + s + count_h;
    let x = column.cx + at.0.cos() * lr;
    let mut y = column.cy + at.0.sin() * lr - block * 0.5;
    let color = if look.empty {
        white(0.42)
    } else if look.lit || look.hover {
        white(1.0)
    } else {
        white(0.92)
    };
    glyph_shadowed(
        painter,
        category_glyph(title),
        (x, y + icon * 0.5),
        icon,
        color,
        s,
    );
    y += icon + icon_gap;
    for line in lines {
        centred(painter, env, line, x, y, name_style, color, s);
        y += name_h;
    }
    let count_color = white(if look.empty {
        0.38
    } else if look.lit {
        0.88
    } else {
        0.72
    });
    centred(painter, env, count, x, y + s, count_style, count_color, s);
}

/// [`draw_glyph`] over its own soft shadow, as the menu's text has.
fn glyph_shadowed(
    painter: &mut Painter<'_>,
    glyph: Glyph,
    at: (f32, f32),
    size: f32,
    color: Rgba,
    s: f32,
) {
    let under = (at.0, at.1 + s.max(1.0));
    draw_glyph(painter, glyph, under, size, black(0.30 * color[3]));
    draw_glyph(painter, glyph, at, size, color);
}
