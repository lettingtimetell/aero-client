//! Window 3 of a mod made of parts ([`mc_mods::groups`]).
//!
//! * [`GroupKind::Parts`] (Image Quality, Vanilla HUD...): one row per part with its name, what it
//!   does and its switch. The row opens to the part's settings, which are what they were when it
//!   was a mod of its own; it is open from the start while the part is on.
//! * [`GroupKind::OneOf`] (Shaders): one bar with "Off" and every pack, then the settings of the
//!   pack that is picked.

use mc_mods::groups::GroupKind;
use mc_mods::{menu_layout, ModSettings};

use super::layout::Area;
use super::list::summary;
use super::paint::{white, Painter, Rect};
use super::state::{NavRow, Pane, Target};
use super::text::{TextStyle, Weight};
use super::widgets::{
    draw_chip, draw_focus_ring, draw_row_pill, draw_switch, draw_well, draw_wrapped, fit_ellipsis,
    section_style, shadowed, RowLook, LIT_TINT,
};
use super::{MenuEnv, ModMenuScreen};

/// A part's row.
const PART_H: f32 = 46.0;
const PART_GAP: f32 = 5.0;
/// The bar with the packs.
const PICK_H: f32 = 32.0;

impl ModMenuScreen {
    /// Whether part `m`'s settings show: as the player left its row, else while it is on. A setting
    /// a search led to is never hidden.
    pub(super) fn part_is_open(&self, settings: &ModSettings, m: usize) -> bool {
        self.flash_options.iter().any(|(of, _)| *of == m)
            || self
                .parts_open
                .iter()
                .find(|(part, _)| *part == m)
                .map_or_else(|| settings.enabled_at(m), |(_, open)| *open)
    }

    /// The parts of mod `m` at `y`, for a mod that has some. Returns the y below them.
    pub(super) fn draw_parts(
        &mut self,
        painter: &mut Painter<'_>,
        env: &mut MenuEnv<'_>,
        m: usize,
        area: &Area,
        y: f32,
        reveal: &mut Option<(f32, f32)>,
    ) -> f32 {
        let settings = env.settings;
        let Some(group) = settings.group_at(m) else {
            return y;
        };
        let parts: Vec<usize> = settings.parts_at(m).collect();
        let mut y = y;
        if group.kind == GroupKind::OneOf {
            y = self.draw_pick(painter, env, m, &parts, area, y);
            let picked = settings.picked_at(m);
            // A search shows the settings it found, also of a pack that is not the picked one.
            let shown = self.shown_part.filter(|part| parts.contains(part));
            if let Some(part) = shown.or(picked) {
                y = self.draw_picked(painter, env, part, picked == Some(part), area, y, reveal);
            }
        } else {
            for part in parts {
                y = self.draw_part_row(painter, env, part, area, y, reveal);
                if self.part_is_open(settings, part) {
                    y = self.draw_part_page(painter, env, part, area, y + 8.0 * area.s, reveal)
                        + 10.0 * area.s;
                }
                y += PART_GAP * area.s;
            }
        }
        self.reveal_part = false;
        y
    }

    /// One part's row: a chevron, its name, its summary and its switch.
    fn draw_part_row(
        &mut self,
        painter: &mut Painter<'_>,
        env: &mut MenuEnv<'_>,
        m: usize,
        area: &Area,
        y: f32,
        reveal: &mut Option<(f32, f32)>,
    ) -> f32 {
        let s = area.s;
        let settings = env.settings;
        let descriptor = settings.catalog()[m];
        let on = settings.enabled_at(m);
        let open = self.part_is_open(settings, m);
        let row = Rect::new(area.x, y, area.w, PART_H * s);
        let radius = 14.0 * s;
        let hit = area.hit(painter, row);
        let hover =
            self.drag.is_none() && hit.is_some_and(|r| r.contains(self.cursor.0, self.cursor.1));
        // A plate pressed into the pane, so the parts read as the sections of one page.
        draw_well(painter, row, radius, false, s);
        let glow = self.motion.glow(Target::Part(m), hover);
        if glow > 0.0 {
            let alpha = painter.alpha;
            painter.alpha *= glow;
            draw_row_pill(painter, row, radius, RowLook::Hover, s);
            painter.alpha = alpha;
        }
        let details = Pane::Details.index();
        let index = self.nav[details].len();
        let focused =
            self.keyboard && self.pane == Pane::Details && self.cursors[details] == Some(index);
        if focused {
            draw_focus_ring(painter, row, radius, s);
        }
        let color = white(if hover { 0.95 } else { 0.70 });
        draw_chevron(
            painter,
            (row.x + 15.0 * s, row.y + row.h * 0.5),
            open,
            s,
            color,
        );
        let sw = Rect::new(
            row.right() - 50.0 * s,
            row.y + (row.h - 20.0 * s) * 0.5,
            38.0 * s,
            20.0 * s,
        );
        let x = row.x + 28.0 * s;
        let room = (sw.x - 10.0 * s - x).max(1.0);
        let name_style = TextStyle::new(13.5 * s).weight(Weight::Semibold);
        let name = fit_ellipsis(env, descriptor.name, room, name_style);
        let bright = white(if on || hover { 0.97 } else { 0.82 });
        shadowed(
            painter,
            env,
            &name,
            x,
            row.y + 7.0 * s,
            name_style,
            bright,
            s,
        );
        let line_style = TextStyle::new(11.0 * s);
        let line = fit_ellipsis(env, summary(descriptor), room, line_style);
        shadowed(
            painter,
            env,
            &line,
            x,
            row.y + 26.0 * s,
            line_style,
            white(if on { 0.78 } else { 0.70 }),
            s,
        );
        let t = self.switch_anim.get(m).copied().unwrap_or(0.0);
        draw_switch(painter, sw, t, hover);
        if let Some(r) = hit {
            self.hits.push((r, Target::Part(m)));
            if let Some(switch) = area.hit(painter, sw.inset(-4.0 * s)) {
                self.hits.push((switch.intersect(&r), Target::Switch(m)));
            }
        }
        let span = area.span(row.y, row.bottom());
        self.nav[details].push(NavRow {
            enter: Target::Part(m),
            space: Some(Target::Switch(m)),
            span,
        });
        if self.reveal_part && self.shown_part == Some(m) {
            *reveal = Some(span);
        }
        row.bottom()
    }

    /// What an open part shows under its row: what it does in full, its warnings, "Move on screen"
    /// for one on the HUD, and its settings.
    fn draw_part_page(
        &mut self,
        painter: &mut Painter<'_>,
        env: &mut MenuEnv<'_>,
        m: usize,
        area: &Area,
        y: f32,
        reveal: &mut Option<(f32, f32)>,
    ) -> f32 {
        let s = area.s;
        let settings = env.settings;
        let descriptor = settings.catalog()[m];
        let mut y = draw_wrapped(
            painter,
            env,
            descriptor.description,
            area.x,
            y,
            area.w,
            TextStyle::new(11.5 * s),
            white(0.74),
            s,
        );
        if let Some(note) = menu_layout::default_on_note(descriptor) {
            y = draw_wrapped(
                painter,
                env,
                note,
                area.x,
                y + 3.0 * s,
                area.w,
                TextStyle::new(11.0 * s),
                white(0.62),
                s,
            );
        }
        y += 8.0 * s;
        y = self.draw_mod_warnings(painter, env, m, area, y);
        let x = self.draw_move_on_screen(painter, env, m, area, (area.x, y));
        if x > area.x {
            y += 26.0 * s + 6.0 * s;
        }
        self.draw_settings(painter, env, m, area, y, reveal)
    }

    /// The bar of a mod that has one part at a time: "Off", then every part.
    fn draw_pick(
        &mut self,
        painter: &mut Painter<'_>,
        env: &mut MenuEnv<'_>,
        m: usize,
        parts: &[usize],
        area: &Area,
        y: f32,
    ) -> f32 {
        let s = area.s;
        let settings = env.settings;
        let labels = settings.group_at(m).map_or(&[][..], |group| group.parts);
        let on = parts
            .iter()
            .copied()
            .find(|&part| settings.enabled_at(part));
        let segments: Vec<(&str, Option<usize>)> = std::iter::once(("Off", None))
            .chain(parts.iter().map(|&part| {
                let id = settings.catalog()[part].id;
                let label = labels.iter().find(|of| of.id == id);
                (label.map_or(id, |of| of.label), Some(part))
            }))
            .collect();
        let mut style = TextStyle::new(12.0 * s).weight(Weight::Semibold);
        let measure = |env: &mut MenuEnv<'_>, style| -> Vec<f32> {
            segments
                .iter()
                .map(|(label, _)| env.text.measure(label, style, env.mc_font))
                .collect()
        };
        // The segments share the width beyond their labels evenly, and shrink to fit it.
        let mut widths = measure(env, style);
        let least = 14.0 * s * segments.len() as f32;
        let total: f32 = widths.iter().sum();
        if total + least > area.w {
            style.size *= ((area.w - least) / total).clamp(0.7, 1.0);
            widths = measure(env, style);
        }
        let pad = (area.w - widths.iter().sum::<f32>()) / segments.len() as f32;
        let bar = Rect::new(area.x, y, area.w, PICK_H * s);
        let radius = bar.h * 0.5;
        draw_well(painter, bar, radius, false, s);
        let details = Pane::Details.index();
        let index = self.nav[details].len();
        if self.keyboard && self.pane == Pane::Details && self.cursors[details] == Some(index) {
            draw_focus_ring(painter, bar, radius, s);
        }
        let (_, lh) = env.text.metrics(style);
        let mut x = bar.x;
        for ((label, part), width) in segments.iter().zip(&widths) {
            let segment = Rect::new(x, bar.y, width + pad, bar.h);
            let lit = *part == on;
            let hit = area.hit(painter, segment);
            let hover = hit.is_some_and(|r| r.contains(self.cursor.0, self.cursor.1));
            let inner = segment.inset(2.5 * s);
            if lit {
                draw_chip(painter, inner, inner.h * 0.5, LIT_TINT, hover, s);
            } else if hover {
                draw_row_pill(painter, inner, inner.h * 0.5, RowLook::Hover, s);
            }
            shadowed(
                painter,
                env,
                label,
                segment.x + pad * 0.5,
                segment.y + (segment.h - lh) * 0.5,
                style,
                white(if lit || hover { 1.0 } else { 0.76 }),
                s,
            );
            if let Some(r) = hit {
                self.hits.push((r, Target::Pick(m, *part)));
            }
            x = segment.right();
        }
        // Enter goes on to the next one, and Left and Right step along the bar.
        let at = segments.iter().position(|(_, part)| *part == on);
        let next = segments[(at.unwrap_or(0) + 1) % segments.len()].1;
        self.nav[details].push(NavRow {
            enter: Target::Pick(m, next),
            space: Some(Target::Switch(m)),
            span: area.span(bar.y, bar.bottom()),
        });
        bar.bottom() + 12.0 * s
    }

    /// The settings of `part`, the pack that is picked, or (not `picked`) the one a search led to.
    #[allow(clippy::too_many_arguments)]
    fn draw_picked(
        &mut self,
        painter: &mut Painter<'_>,
        env: &mut MenuEnv<'_>,
        part: usize,
        picked: bool,
        area: &Area,
        y: f32,
        reveal: &mut Option<(f32, f32)>,
    ) -> f32 {
        let s = area.s;
        let on = env.settings.enabled_at(part);
        let name = env.settings.catalog()[part].name;
        let running = parts_running(env.settings, part);
        let title = if on {
            name.to_owned()
        } else if picked || !running {
            format!("{name}  \u{b7}  off")
        } else {
            format!("{name}  \u{b7}  not the one in use")
        };
        let style = section_style(s);
        shadowed(painter, env, &title, area.x, y, style, white(0.90), s);
        let (_, lh) = env.text.metrics(style);
        if self.reveal_part && self.shown_part == Some(part) && self.flash_options.is_empty() {
            *reveal = Some(area.span(y, y + lh));
        }
        self.draw_part_page(painter, env, part, area, y + lh + 4.0 * s, reveal)
    }
}

/// Whether the mod that `part` belongs to is on.
fn parts_running(settings: &ModSettings, part: usize) -> bool {
    let host = mc_mods::groups::home_id(settings.catalog()[part].id);
    settings.enabled(host)
}

/// The arrow of something that opens: to the right while closed, down while open.
pub(super) fn draw_chevron(
    painter: &mut Painter<'_>,
    (cx, cy): (f32, f32),
    open: bool,
    s: f32,
    color: super::paint::Rgba,
) {
    let points = if open {
        [(-3.5, -1.5), (0.0, 2.0), (3.5, -1.5)]
    } else {
        [(-1.5, -3.5), (2.0, 0.0), (-1.5, 3.5)]
    };
    for pair in points.windows(2) {
        let [(x0, y0), (x1, y1)] = [pair[0], pair[1]];
        painter.line(
            cx + x0 * s,
            cy + y0 * s,
            cx + x1 * s,
            cy + y1 * s,
            1.3 * s,
            color,
        );
    }
}
