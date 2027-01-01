//! Window 1's smaller parts: the search field, and the list of entries the Voice screen shows there
//! instead of the wheel (`wheel.rs`).

use super::layout::Area;
use super::lens::{GlassElement, GlassKind};
use super::paint::{black, css, white, Fill, Painter, Rect};
use super::state::{NavRow, Pane, Target, View};
use super::text::{TextStyle, Weight};
use super::widgets::{
    draw_focus_ring, draw_row_pill, ms_since, shadowed, RowLook, PANEL_BEVEL, PANEL_SHADOW,
    PANEL_TINT,
};
use super::{MenuEnv, ModMenuScreen};

/// A window-1 entry.
const ENTRY_H: f32 = 32.0;
const ENTRY_GAP: f32 = 2.0;
/// The space a divider line takes.
const DIVIDER_H: f32 = 13.0;

/// The number (and warning mark) at the right of a window-1 entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct NavBadge {
    /// The count shown at the right, if any.
    pub(super) count: Option<usize>,
    /// A warning mark before the count (Keybinds: two keys clash).
    pub(super) warn: bool,
}

/// A thin line between groups of entries.
pub(super) fn draw_divider(painter: &mut Painter<'_>, area: &Area, y: f32) -> f32 {
    let s = area.s;
    let mid = (y + DIVIDER_H * s * 0.5).round();
    painter.rect(
        Rect::new(area.x + 10.0 * s, mid, area.w - 20.0 * s, 1.0),
        white(0.14),
    );
    y + DIVIDER_H * s
}

impl ModMenuScreen {
    /// One window-1 entry at `y`: the outline pill when it is `active`, its label, its badge.
    /// Returns the y of the next entry.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_entry(
        &mut self,
        painter: &mut Painter<'_>,
        env: &mut MenuEnv<'_>,
        view: View,
        label: &str,
        badge: NavBadge,
        area: &Area,
        y: f32,
        active: View,
    ) -> f32 {
        let (target, selected) = (Target::Nav(view), view == active);
        self.draw_entry_for(painter, env, target, label, badge, area, y, selected)
    }

    /// [`ModMenuScreen::draw_entry`] for any target.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_entry_for(
        &mut self,
        painter: &mut Painter<'_>,
        env: &mut MenuEnv<'_>,
        target: Target,
        label: &str,
        badge: NavBadge,
        area: &Area,
        y: f32,
        selected: bool,
    ) -> f32 {
        let s = area.s;
        let row = Rect::new(area.x, y, area.w, ENTRY_H * s);
        let hit = area.hit(painter, row);
        let hover =
            self.drag.is_none() && hit.is_some_and(|r| r.contains(self.cursor.0, self.cursor.1));
        let sidebar = Pane::Sidebar.index();
        let index = self.nav[sidebar].len();
        let focused =
            self.keyboard && self.pane == Pane::Sidebar && self.cursors[sidebar] == Some(index);
        let radius = 11.0 * s;
        if selected {
            draw_row_pill(painter, row, radius, RowLook::Selected, s);
        } else if hover {
            draw_row_pill(painter, row, radius, RowLook::Hover, s);
        }
        if focused {
            draw_focus_ring(painter, row, radius, s);
        }
        // While searching, an entry without results reads dimmer.
        let empty = self.searching() && badge.count == Some(0);
        let style = TextStyle::new(13.0 * s).weight(if selected {
            Weight::Semibold
        } else {
            Weight::Regular
        });
        let (_, lh) = env.text.metrics(style);
        let color = if empty {
            white(0.40)
        } else if selected || hover {
            white(0.98)
        } else {
            white(0.84)
        };
        shadowed(
            painter,
            env,
            label,
            row.x + 14.0 * s,
            row.y + (row.h - lh) * 0.5,
            style,
            color,
            s,
        );
        let mut right = row.right() - 12.0 * s;
        if let Some(count) = badge.count {
            let text = count.to_string();
            let style = TextStyle::new(11.0 * s);
            let tw = env.text.measure(&text, style, env.mc_font);
            let (_, blh) = env.text.metrics(style);
            shadowed(
                painter,
                env,
                &text,
                right - tw,
                row.y + (row.h - blh) * 0.5,
                style,
                white(if empty { 0.30 } else { 0.56 }),
                s,
            );
            right -= tw + 7.0 * s;
        }
        if badge.warn {
            // An amber disc with a "!" (two keys clash).
            let (cx, cy) = (right - 5.0 * s, row.y + row.h * 0.5);
            painter.circle(cx, cy, 5.0 * s, css(255, 196, 82, 0.95));
            painter.rect(
                Rect::new(cx - 0.65 * s, cy - 3.0 * s, 1.3 * s, 3.6 * s),
                black(0.85),
            );
            painter.rect(
                Rect::new(cx - 0.65 * s, cy + 1.5 * s, 1.3 * s, 1.3 * s),
                black(0.85),
            );
        }
        if let Some(r) = hit {
            self.hits.push((r, target));
        }
        self.nav[sidebar].push(NavRow {
            enter: target,
            space: None,
            span: area.span(row.y, row.bottom()),
        });
        row.bottom() + ENTRY_GAP * s
    }

    /// The search pill over the wheel, a pane of glass of its own: the magnifier, the query with
    /// its caret or selection, the clear button.
    #[allow(clippy::too_many_lines)]
    pub(super) fn draw_search_field(
        &mut self,
        painter: &mut Painter<'_>,
        env: &mut MenuEnv<'_>,
        field: Rect,
        area: &Area,
    ) {
        let s = area.s;
        let hit = area.hit(painter, field);
        let hovered = hit.is_some_and(|r| r.contains(self.cursor.0, self.cursor.1));
        let active = !self.search.is_empty();
        let typing = self.typing_to_search();
        let radius = field.h * 0.5;
        painter.glass(
            GlassElement::new(GlassKind::Panel, field, radius)
                .tint(PANEL_TINT)
                .bevel(PANEL_BEVEL * 0.8 * s)
                .shadow(PANEL_SHADOW * 0.8 * s),
        );
        if hovered || active {
            painter.round_rect(
                field.inset(3.0 * s),
                radius - 3.0 * s,
                Fill::Solid(white(if active { 0.10 } else { 0.07 })),
            );
        }
        let sidebar = Pane::Sidebar.index();
        if self.keyboard && self.pane == Pane::Sidebar && self.cursors[sidebar].is_none() {
            draw_focus_ring(painter, field, radius, s);
        }
        let label_style = TextStyle::new(14.0 * s).weight(Weight::Semibold);
        let (_, lh) = env.text.metrics(label_style);
        let cy = field.y + field.h * 0.5;
        // The magnifier: a ring and a handle.
        let (gx, gy) = (field.x + 23.0 * s, cy - 1.0 * s);
        painter.round_rect_stroke(
            Rect::new(gx - 5.0 * s, gy - 5.0 * s, 10.0 * s, 10.0 * s),
            5.0 * s,
            1.6 * s,
            0.6 * s,
            white(0.92),
        );
        painter.line(
            gx + 3.6 * s,
            gy + 3.6 * s,
            gx + 7.0 * s,
            gy + 7.0 * s,
            1.8 * s,
            white(0.92),
        );
        let text_x = field.x + 40.0 * s;
        let mut text_right = field.right() - 18.0 * s;
        if let Some(r) = hit {
            self.hits.push((r, Target::SearchField));
        }
        if active {
            // The clear button (×).
            let clear = Rect::new(field.right() - 38.0 * s, field.y, 30.0 * s, field.h);
            let (ccx, ccy) = clear.center();
            let d = 3.5 * s;
            let clear_hit = area.hit(painter, clear);
            let a = if clear_hit.is_some_and(|r| r.contains(self.cursor.0, self.cursor.1)) {
                0.95
            } else {
                0.6
            };
            painter.line(ccx - d, ccy - d, ccx + d, ccy + d, 1.4 * s, white(a));
            painter.line(ccx - d, ccy + d, ccx + d, ccy - d, 1.4 * s, white(a));
            text_right = clear.x - 2.0 * s;
            if let Some(r) = clear_hit {
                self.hits.push((r, Target::SearchClear));
            }
        }
        let room = (text_right - text_x).max(1.0);
        let saved = painter.clip();
        let clip = Rect::new(text_x - 1.0 * s, field.y, room + 2.0 * s, field.h);
        painter.set_clip(Some(saved.map_or(clip, |c| c.intersect(&clip))));
        if active {
            // Long searches show their end, where the caret is.
            let tw = env.text.measure(&self.search, label_style, env.mc_font);
            let tx = if tw > room {
                text_x + room - tw
            } else {
                text_x
            };
            if typing && self.search_selected {
                painter.rect(
                    Rect::new(tx, cy - lh * 0.5, tw, lh),
                    css(70, 130, 230, 0.65),
                );
            }
            shadowed(
                painter,
                env,
                &self.search,
                tx,
                cy - lh * 0.5,
                label_style,
                white(0.97),
                s,
            );
            let blink = (ms_since(self.opened_at, env.now) as u64 / 500).is_multiple_of(2);
            if typing && !self.search_selected && blink {
                painter.rect(
                    Rect::new(
                        (tx + tw + 1.0).min(text_x + room),
                        cy - lh * 0.5 + 1.0 * s,
                        1.0 * s.max(1.0),
                        lh - 2.0 * s,
                    ),
                    white(0.9),
                );
            }
        } else {
            let hint = if typing {
                "Type to search mods & settings"
            } else {
                "Search mods & settings"
            };
            shadowed(
                painter,
                env,
                hint,
                text_x,
                cy - lh * 0.5,
                label_style.weight(Weight::Regular),
                white(0.80),
                s,
            );
        }
        painter.set_clip(saved);
    }
}
