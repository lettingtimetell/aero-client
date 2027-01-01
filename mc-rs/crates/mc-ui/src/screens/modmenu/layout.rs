//! Layout: the scale, the three columns (Where, What, How), a window's glass and title, its
//! scrolled body ([`Area`]), one frame's `build` (the animation and the glass), the line of hints
//! over the windows, and hover text.

use super::anim;
use super::glass::GlassFrame;
use super::keybinds::key_name;
use super::lens::{GlassElement, GlassKind};
use super::list::ROW_RADIUS;
use super::paint::{black, css, white, Fill, Painter, Rect};
use super::state::{Mode, Pane, Shown, Target, View};
use super::text::{TextStyle, Weight};
use super::widgets::{
    draw_row_pill, ms_since, shadowed, RowLook, PANEL_BEVEL, PANEL_SHADOW, PANEL_TINT,
};
use super::{MenuEnv, ModMenuScreen};
use crate::widget::DrawList;

// ---- design constants (CSS px of the Aero design) ------------------------------------------
/// The windows' widths, left to right: Where (the wheel), What (the mods), How (the settings).
pub const WINDOW_WIDTHS: [f32; 3] = [450.0, 370.0, 470.0];
pub(super) const WINDOW_GAP: f32 = 22.0;
/// Space between the outer windows and the screen edge.
pub(super) const SIDE_MARGIN: f32 = 32.0;
/// The height the windows and the line of hints are designed to fit.
pub(super) const DESIGN_H: f32 = 900.0;
pub(super) const WINDOW_MAX_H: f32 = 680.0;
pub(super) const WINDOW_RADIUS: f32 = 28.0;
pub(super) const TITLE_H: f32 = 64.0;
/// Where every line of a window starts: its title, its body, the line between them.
pub(super) const BODY_PAD_X: f32 = 16.0;
pub(super) const BODY_PAD_TOP: f32 = 14.0;
pub(super) const BODY_PAD_BOTTOM: f32 = 18.0;
/// How much the menu darkens the game around it. The glass separates itself from the game by its
/// edges and shadows, so this stays low and the game stays visible.
pub(super) const MENU_DIM: f32 = 0.14;
/// Mods whose open settings fade the menu dim out, so the game behind the glass shows the real
/// colours being tuned.
pub(super) const UNDIM_WHEN_EXPANDED: &[&str] = &["color_grading"];

/// The design width: the three windows, the gaps between them and a margin on both sides.
#[must_use]
pub fn design_width() -> f32 {
    let windows: f32 = WINDOW_WIDTHS.iter().sum();
    windows + 2.0 * WINDOW_GAP + 2.0 * SIDE_MARGIN
}

/// Physical pixels per design pixel: the three windows with their gaps and side margins fit
/// the width ([`design_width`]), the windows and the hints fit the height (at 16:9 the height
/// decides: 0.8 at 1280x720, 1.2 at 1920x1080, 1.6 at 2560x1440).
#[must_use]
pub fn px_per_dip(screen: (f32, f32)) -> f32 {
    let fit = (screen.0 / design_width()).min(screen.1 / DESIGN_H);
    if fit.is_finite() {
        fit.clamp(0.55, 3.0)
    } else {
        1.0
    }
}

/// The three windows in physical pixels, left to right, and the top of the line of hints over
/// them, for a screen at `s` physical pixels per design pixel.
pub(super) fn window_frames(screen: (f32, f32), s: f32) -> ([Rect; 3], f32) {
    let screen_dip = (screen.0 / s, screen.1 / s);
    let natural: f32 = WINDOW_WIDTHS.iter().sum();
    let gaps = 2.0 * WINDOW_GAP;
    // Narrower windows only when the scale is at its floor (a tiny game window).
    let fit = ((screen_dip.0 - 2.0 * SIDE_MARGIN - gaps) / natural).clamp(0.6, 1.0);
    let total = natural * fit + gaps;
    let window_h = (screen_dip.1 - 150.0).clamp(220.0, WINDOW_MAX_H);
    let left = (screen_dip.0 - total) * 0.5;
    // Under the middle by half the hints' height, so both together are centred.
    let top = (screen_dip.1 - window_h) * 0.5 + 6.0;
    let mut x = left;
    let frames = WINDOW_WIDTHS.map(|w| {
        let rect = Rect::new(x * s, top * s, w * fit * s, window_h * s);
        x += w * fit + WINDOW_GAP;
        rect
    });
    (frames, (top - 40.0) * s)
}

/// A window's scrolled body, as [`ModMenuScreen::begin_body`] opens it: where the content starts
/// and how wide it is. Everything is in physical pixels.
#[derive(Debug, Clone, Copy)]
pub(super) struct Area {
    /// The content's left edge.
    pub(super) x: f32,
    /// The content's top, already moved by the window's scroll.
    pub(super) y: f32,
    /// The content's width.
    pub(super) w: f32,
    /// The visible part of the body: hit regions are clipped to it.
    pub(super) clip: Rect,
    /// Physical pixels per design pixel.
    pub(super) s: f32,
    /// Input is live (not closing, not in the HUD editor).
    pub(super) interactive: bool,
    /// The window it belongs to.
    pub(super) pane: Pane,
}

impl Area {
    /// The content's right edge.
    pub(super) fn right(&self) -> f32 {
        self.x + self.w
    }

    /// `rect` (drawn with `painter`) as a hit region inside the visible body, or `None` when no
    /// part of it shows or input is not live.
    pub(super) fn hit(&self, painter: &Painter<'_>, rect: Rect) -> Option<Rect> {
        if !self.interactive {
            return None;
        }
        let (ox, oy) = painter.offset;
        let r = rect.offset(ox, oy).intersect(&self.clip.offset(ox, oy));
        (r.w > 0.0 && r.h > 0.0).then_some(r)
    }

    /// A content span `(top, bottom)` in physical pixels as design pixels from the content's
    /// top (what [`ModMenuScreen::end_body`] scrolls into view).
    pub(super) fn span(&self, top: f32, bottom: f32) -> (f32, f32) {
        ((top - self.y) / self.s, (bottom - self.y) / self.s)
    }
}

/// A window's glass, with a faint line under the title.
pub(super) fn draw_chrome(painter: &mut Painter<'_>, rect: Rect, s: f32) {
    painter.glass(
        GlassElement::new(GlassKind::Panel, rect, WINDOW_RADIUS * s)
            .tint(PANEL_TINT)
            .bevel(PANEL_BEVEL * s)
            .shadow(PANEL_SHADOW * s),
    );
    let y = (rect.y + TITLE_H * s).round();
    let line = s.max(1.0);
    let (x, w) = (rect.x + BODY_PAD_X * s, rect.w - 2.0 * BODY_PAD_X * s);
    painter.rect(Rect::new(x, y, w, line), white(0.11));
}

/// A window's title bar text: the title (shrunk, down to 12 dip, to fit) and the subtitle line
/// under it, leaving `reserve` physical pixels free at the right (a switch, a count).
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_title(
    painter: &mut Painter<'_>,
    env: &mut MenuEnv<'_>,
    rect: Rect,
    title: &str,
    subtitle: &str,
    reserve: f32,
    s: f32,
) {
    let pad = BODY_PAD_X * s;
    let room = (rect.w - 2.0 * pad - reserve).max(1.0);
    let saved = painter.clip();
    let clip = Rect::new(rect.x + pad - 2.0 * s, rect.y, room + 4.0 * s, TITLE_H * s);
    painter.set_clip(Some(saved.map_or(clip, |c| c.intersect(&clip))));
    let mut style = TextStyle::new(17.0 * s).weight(Weight::Semibold);
    let natural = env.text.measure(title, style, env.mc_font);
    if natural > room {
        style.size = (style.size * room / natural).max(12.0 * s);
    }
    shadowed(
        painter,
        env,
        title,
        rect.x + pad,
        rect.y + 12.0 * s,
        style,
        white(1.0),
        s,
    );
    shadowed(
        painter,
        env,
        subtitle,
        rect.x + pad,
        rect.y + 36.0 * s,
        TextStyle::new(11.5 * s),
        white(0.64),
        s,
    );
    painter.set_clip(saved);
}

impl ModMenuScreen {
    // ---- drawing ---------------------------------------------------------------------

    /// Draw one frame into `list` (physical pixels) and return the glass for it.
    pub fn build(&mut self, env: &mut MenuEnv<'_>, list: &mut DrawList) -> GlassFrame {
        self.hits.clear();
        for rows in &mut self.nav {
            rows.clear();
        }
        self.tooltip_at = None;
        self.search_found = 0;
        self.best = None;
        self.no_world = env.game.no_world;
        self.voice_frame(env.game.voice);
        let now = env.now;
        let dt = self.last_frame.map_or(0.0, |last| {
            now.saturating_duration_since(last).as_secs_f32()
        });
        self.last_frame = Some(now);
        let catalog = env.settings.catalog();
        if self.switch_anim.len() != catalog.len() {
            self.switch_anim = (0..catalog.len())
                .map(|m| if env.settings.enabled_at(m) { 1.0 } else { 0.0 })
                .collect();
        }
        let k = anim::approach(dt, 22.0);
        for (m, t) in self.switch_anim.iter_mut().enumerate() {
            let target = if env.settings.enabled_at(m) { 1.0 } else { 0.0 };
            *t += (target - *t) * k;
            if (target - *t).abs() < 0.002 {
                *t = target;
            }
        }
        self.refresh_changed(env.settings);
        // The first open of a session: My setup, or HUD while My setup is empty.
        if self.view.is_none() {
            let view = if self.my_setup_len(env.settings) > 0 {
                View::MySetup
            } else {
                View::Category(0)
            };
            self.view = Some(view);
        }
        if self.selected.is_none() {
            self.selected = self.first_in_view(env.settings);
            self.reveal = self.selected;
        }
        // While Color Grading's settings are open the dim fades out, so the game
        // behind the glass shows its real (graded) colours, and back in when they close. Same
        // easing as the switches.
        let undim_target = match self.selected.and_then(|m| catalog.get(m)) {
            Some(descriptor) if UNDIM_WHEN_EXPANDED.contains(&descriptor.id) => 1.0,
            _ => 0.0,
        };
        self.undim += (undim_target - self.undim) * k;
        if (undim_target - self.undim).abs() < 0.002 {
            self.undim = undim_target;
        }
        // A new search starts the list at the top, where its best result is.
        if self.search != self.search_seen {
            self.search_seen.clone_from(&self.search);
            let list_pane = Pane::List.index();
            self.scroll_target[list_pane] = 0.0;
            self.cursors[list_pane] = None;
            if !self.searching() {
                self.narrow = None;
            }
        }
        self.refresh_found(env);
        let ks = anim::approach(dt, 18.0);
        for w in 0..Pane::ALL.len() {
            self.scroll_target[w] = self.scroll_target[w].clamp(0.0, self.max_scroll[w]);
            self.scroll[w] += (self.scroll_target[w] - self.scroll[w]) * ks;
        }

        let s = px_per_dip(env.screen);
        let light = self.move_highlights(env.screen, dt);
        let mut glass = GlassFrame {
            px_per_dip: s,
            time: env.time_s,
            light: [light.0, light.1],
            sharp: true,
            ..GlassFrame::default()
        };
        let closing = self.closing_since.map(|since| ms_since(since, now));
        let mut painter = Painter::new(list);
        self.wheel = None;

        // Window visibility: open/close animation, and fading out into the HUD editor.
        let editor_ms = ms_since(self.mode_since, now);
        let menu_visible = match self.mode {
            Mode::Menu => 1.0,
            Mode::HudEditor => anim::window_close_progress(editor_ms, 0, 1),
        };
        let dim_progress = match closing {
            Some(ms) => anim::dim_close_progress(ms),
            None => anim::dim_open_progress(ms_since(self.opened_at, now)),
        };
        glass.dim = MENU_DIM * dim_progress * menu_visible * (1.0 - self.undim);
        glass.strength = dim_progress;

        let (frames, hints_y) = window_frames(env.screen, s);
        let count = frames.len();
        if menu_visible > 0.0 {
            for (w, frame) in frames.into_iter().enumerate() {
                let progress = match closing {
                    Some(ms) => anim::window_close_progress(ms, w, count),
                    None => anim::window_open_progress(ms_since(self.opened_at, now), w),
                } * menu_visible;
                if progress <= 0.0 {
                    continue;
                }
                let slide = (1.0 - progress) * anim::SLIDE_DIP * s;
                let rect = Rect::new(frame.x, frame.y + slide, frame.w, frame.h);
                painter.alpha = progress;
                // Window 1 is the wheel's own glass; the others (and the Voice screen's pages)
                // are one pane each.
                let wheel = Pane::ALL[w] == Pane::Sidebar && !self.shows_voice();
                if !wheel {
                    draw_chrome(&mut painter, rect, s);
                }
                // New content fades in and settles; the window around it stays.
                let shown = self.content_shown(Pane::ALL[w]);
                painter.alpha = progress * shown;
                painter.offset.1 = (1.0 - shown) * 7.0 * s;
                match Pane::ALL[w] {
                    Pane::Sidebar if wheel => {
                        self.draw_wheel_column(&mut painter, env, rect, s);
                    }
                    Pane::Sidebar => self.draw_voice_sidebar(&mut painter, env, rect, s),
                    Pane::List => self.draw_list(&mut painter, env, rect, s),
                    Pane::Details => self.draw_details(&mut painter, env, rect, s),
                }
                painter.set_clip(None);
                painter.offset.1 = 0.0;
            }
            painter.alpha = dim_progress * menu_visible;
            self.draw_hints(&mut painter, env, hints_y, s);
            if self.mode == Mode::Menu && closing.is_none() {
                self.draw_voice_question(&mut painter, env, s);
                self.draw_tooltip(&mut painter, env, s);
            }
        }

        if self.mode == Mode::HudEditor && closing.is_none() {
            painter.alpha = 1.0;
            painter.set_clip(None);
            self.draw_editor(&mut painter, env, s);
        }
        glass.elements = std::mem::take(&mut painter.elements);
        glass
    }

    /// Take the highlights and the light one frame on. Returns where the light is.
    fn move_highlights(&mut self, screen: (f32, f32), dt: f32) -> (f32, f32) {
        let motion = &mut self.motion;
        motion.k = anim::approach(dt, 19.0);
        motion.row_drawn = false;
        motion.glows.retain(|&(_, glow, seen)| seen && glow > 0.0);
        for (_, _, seen) in &mut motion.glows {
            *seen = false;
        }
        // Without a pointer it comes from above the middle.
        let to = if self.cursor.0 < 0.0 {
            (screen.0 * 0.5, -screen.1 * 0.5)
        } else {
            self.cursor
        };
        let from = motion.light.unwrap_or(to);
        let k = anim::approach(dt, 11.0);
        let light = (from.0 + (to.0 - from.0) * k, from.1 + (to.1 - from.1) * k);
        motion.light = Some(light);
        light
    }

    /// How far the content of `pane` has faded in since it changed.
    fn content_shown(&mut self, pane: Pane) -> f32 {
        let (slot, now) = match pane {
            Pane::Sidebar => return 1.0,
            Pane::List => (0, Shown::List(self.view, self.searching())),
            Pane::Details => {
                let page = matches!(
                    self.view,
                    Some(View::Keybinds | View::Profiles | View::Voice(_))
                );
                let page = self.view.filter(|_| page && !self.searching());
                (1, Shown::Details(page, self.selected))
            }
        };
        let k = self.motion.k;
        let (shows, shown) = &mut self.motion.shows[slot];
        match *shows {
            // The window itself is fading in then.
            None => *shown = 1.0,
            Some(before) if before != now => *shown = anim::FIRST_GLOW,
            Some(_) => {
                *shown += (1.0 - *shown) * k;
                if *shown > 0.995 {
                    *shown = 1.0;
                }
            }
        }
        *shows = Some(now);
        *shown
    }

    /// The picked row's glass in window 2, on its way from the row picked before.
    fn draw_row_glide(&mut self, painter: &mut Painter<'_>, area: &Area) {
        let motion = &mut self.motion;
        let Some(to) = motion.row_at.take() else {
            return;
        };
        if motion.shows[0].1 < 1.0 {
            // Another list: its rows are elsewhere.
            motion.row = anim::Glide::resting(to);
        }
        let ([top, height, ..], shown) = motion.row.step(Some(to), motion.k);
        motion.row_drawn = true;
        let row = Rect::new(area.x, area.y + top * area.s, area.w, height * area.s);
        let alpha = painter.alpha;
        painter.alpha *= shown;
        draw_row_pill(painter, row, ROW_RADIUS * area.s, RowLook::Selected, area.s);
        painter.alpha = alpha;
    }

    /// The glass under `row` of window 2: picked, under the pointer, or neither.
    pub(super) fn draw_row_glass(
        &mut self,
        painter: &mut Painter<'_>,
        area: &Area,
        row: Rect,
        target: Target,
        (selected, hover): (bool, bool),
    ) {
        let radius = ROW_RADIUS * area.s;
        let glow = self.motion.glow(target, hover);
        if selected {
            let (top, bottom) = area.span(row.y, row.bottom());
            let at = [top, bottom - top, 0.0, 0.0];
            self.motion.row_at = Some(at);
            if !self.motion.row_drawn {
                self.motion.row = anim::Glide::resting(at);
                draw_row_pill(painter, row, radius, RowLook::Selected, area.s);
            }
        } else if glow > 0.0 {
            let alpha = painter.alpha;
            painter.alpha *= glow;
            draw_row_pill(painter, row, radius, RowLook::Hover, area.s);
            painter.alpha = alpha;
        }
    }

    /// Input is live: the menu is up (not closing, not in the HUD editor).
    pub(super) fn interactive(&self) -> bool {
        self.closing_since.is_none() && self.mode == Mode::Menu
    }

    /// Start a window's scrolled body: clip to it, record its scroll region, and return where
    /// its content starts.
    pub(super) fn begin_body(
        &mut self,
        painter: &mut Painter<'_>,
        rect: Rect,
        pane: Pane,
        s: f32,
    ) -> Area {
        let interactive = self.interactive();
        let body_top = rect.y + TITLE_H * s;
        let clip = Rect::new(
            rect.x + 1.0,
            body_top + 1.0,
            rect.w - 2.0,
            rect.bottom() - body_top - 6.0 * s,
        );
        if interactive {
            self.hits.push((
                clip.offset(painter.offset.0, painter.offset.1),
                Target::Window(pane.index()),
            ));
        }
        painter.set_clip(Some(clip));
        let scroll = self.scroll[pane.index()] * s;
        let area = Area {
            x: rect.x + BODY_PAD_X * s,
            y: body_top + BODY_PAD_TOP * s - scroll,
            w: rect.w - BODY_PAD_X * 2.0 * s,
            clip,
            s,
            interactive,
            pane,
        };
        if pane == Pane::List {
            self.draw_row_glide(painter, &area);
        }
        area
    }

    /// End a window's body. `bottom` is the y below its last content. Sets how far the window
    /// scrolls, scrolls `reveal` (a span from [`Area::span`]) into view once, and draws a thin
    /// scrollbar when the content is taller than the window.
    pub(super) fn end_body(
        &mut self,
        painter: &mut Painter<'_>,
        pane: Pane,
        area: Area,
        bottom: f32,
        reveal: Option<(f32, f32)>,
    ) {
        let s = area.s;
        let w = pane.index();
        let content_h = (bottom - area.y) / s + BODY_PAD_BOTTOM;
        let visible_h = area.clip.h / s;
        self.max_scroll[w] = (content_h - visible_h).max(0.0);
        if let Some((top, bottom)) = reveal {
            let target = &mut self.scroll_target[w];
            // A little air around the row, more below it (it reads as "more follows").
            let top = (top - 12.0).max(0.0);
            let bottom = bottom + 28.0;
            if bottom - *target > visible_h {
                *target = top.min(bottom - visible_h);
            }
            if top < *target {
                *target = top;
            }
            *target = target.clamp(0.0, self.max_scroll[w]);
        }
        if self.max_scroll[w] > 0.0 {
            let clip = area.clip;
            let track_h = clip.h - 16.0 * s;
            let thumb_h = (track_h * visible_h / content_h).max(24.0 * s);
            let t = (self.scroll[w] / self.max_scroll[w]).clamp(0.0, 1.0);
            let thumb_y = clip.y + 8.0 * s + (track_h - thumb_h) * t;
            // A slim bar just inside the window's edge.
            let thumb = Rect::new(clip.right() - 8.5 * s, thumb_y, 4.0 * s, thumb_h);
            painter.round_rect(thumb, 2.0 * s, Fill::Solid(white(0.34)));
        }
        painter.set_clip(None);
    }

    /// How to use the menu, centred over the windows at physical `y`, on a dark capsule, so it
    /// reads over bright scenes. Skipped when it does not fit.
    fn draw_hints(&mut self, painter: &mut Painter<'_>, env: &mut MenuEnv<'_>, y: f32, s: f32) {
        let style = TextStyle::new(11.5 * s);
        let (_, lh) = env.text.metrics(style);
        let bar_h = lh + 12.0 * s;
        if y < 2.0 * s {
            return;
        }
        let first = if self.no_world {
            "Join a world to edit the HUD"
        } else {
            "Right-click a mod to pin it"
        };
        let hint = format!(
            "{first}  \u{b7}  Esc goes back  \u{b7}  {} closes",
            key_name(env.settings.menu_key())
        );
        let w = env.text.measure(&hint, style, env.mc_font) + 28.0 * s;
        let bar = Rect::new((env.screen.0 - w) * 0.5, y, w, bar_h);
        painter.round_rect(bar, bar.h * 0.5, Fill::Solid(css(8, 16, 30, 0.42)));
        shadowed(
            painter,
            env,
            &hint,
            bar.x + 14.0 * s,
            bar.y + 6.0 * s,
            style,
            white(0.90),
            s,
        );
    }

    /// Hover text for this frame, drawn on top of everything. The first caller in a frame wins.
    pub(super) fn set_tooltip(&mut self, text: &str, at: (f32, f32)) {
        if self.tooltip_at.is_none() && self.mode == Mode::Menu && self.drag.is_none() {
            self.tooltip.clear();
            self.tooltip.push_str(text);
            self.tooltip_at = Some(at);
        }
    }

    fn draw_tooltip(&mut self, painter: &mut Painter<'_>, env: &mut MenuEnv<'_>, s: f32) {
        let Some((x, y)) = self.tooltip_at else {
            return;
        };
        let text = std::mem::take(&mut self.tooltip);
        let style = TextStyle::new(11.0 * s);
        let (_, lh) = env.text.metrics(style);
        let max_w = 300.0 * s;
        let mut lines: Vec<&str> = Vec::new();
        let mut rest = text.trim();
        while !rest.is_empty() && lines.len() < 8 {
            let mut cut = env
                .text
                .fit_words(rest, max_w, style, env.mc_font)
                .min(rest.len());
            while cut > 0 && !rest.is_char_boundary(cut) {
                cut -= 1;
            }
            if cut == 0 {
                cut = rest.chars().next().map_or(rest.len(), char::len_utf8);
            }
            let (line, tail) = rest.split_at(cut);
            lines.push(line);
            rest = tail.trim_start();
        }
        let widest = lines
            .iter()
            .map(|line| env.text.measure(line, style, env.mc_font))
            .fold(0.0_f32, f32::max);
        let (w, h) = (
            widest + 16.0 * s,
            lines.len() as f32 * (lh + 2.0 * s) + 10.0 * s,
        );
        let mut bx = x + 14.0 * s;
        let mut by = y + 18.0 * s;
        if bx + w > env.screen.0 - 4.0 {
            bx = (x - w - 8.0 * s).max(4.0);
        }
        if by + h > env.screen.1 - 4.0 {
            by = (y - h - 8.0 * s).max(4.0);
        }
        let r = Rect::new(bx, by, w, h);
        painter.set_clip(None);
        painter.alpha = 1.0;
        painter.round_rect_shadow(r, 7.0 * s, [6.0 * s; 4], black(0.25));
        painter.round_rect(r, 7.0 * s, Fill::Solid(black(0.80)));
        painter.round_rect_stroke(r, 7.0 * s, 1.0, 0.5, white(0.22));
        for (i, line) in lines.iter().enumerate() {
            env.text.draw(
                painter,
                env.mc_font,
                line,
                r.x + 8.0 * s,
                r.y + 5.0 * s + i as f32 * (lh + 2.0 * s),
                style,
                white(0.92),
            );
        }
        drop(lines);
        self.tooltip = text;
    }
}
