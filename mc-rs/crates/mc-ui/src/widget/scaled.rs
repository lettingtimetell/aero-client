//! GUI scaling and window↔GUI coordinate mapping.
//!
//! java: `client/gui/ScaledResolution.java`, `client/gui/GuiScreen.java:604`
//! (`handleMouseInput`)
//!
//! Every screen lays itself out in *scaled* pixels, a virtual framebuffer of at least 320×240
//! (of the window's own size where that is smaller). The scale factor is picked so that the
//! scaled surface never drops below 320×240, capped by the `guiScale` option.
//!
//! # The monitor: a deliberate difference from vanilla
//!
//! Vanilla picks the factor from the window alone, so the same setting is half as large on a 4K
//! monitor as on a 1080p one, and "Auto" jumps in whole steps. Aero's sizes follow the **monitor**
//! instead, on purpose and without a switch: everything is sized as on a 1080-line monitor, where
//! it is exactly vanilla's, and every other monitor shows that picture magnified. With `H` the
//! monitor's height in pixels (its shorter side in portrait, [`gui_monitor_height`]):
//!
//! * the window is measured in 1080-line units, `w' = w * 1080 / H` by `h' = h * 1080 / H`;
//! * vanilla's rule picks the whole factor `f` for `(w', h')` and the setting: Small caps it at
//!   1, Normal at 2, Large at 3, and Extra Large (vanilla's "Auto", `guiScale` 0) not at all;
//! * a GUI pixel is `f * H / 1080` physical pixels ([`ScaledResolution::pixel_scale`]): a whole
//!   number on 1080-line and 4K monitors, 4/3, 8/3, 4 and 16/3 on 1440-line ones.
//!
//! So every 16:9 monitor shows the same layout in full screen (1920x1080, 960x540, 640x360 or
//! 480x270 GUI pixels), other shapes follow the monitor's height, and a window that is smaller
//! than its monitor keeps the size it has relative to it. With no monitor to ask (headless, some
//! window systems) the reference is 1080 lines, i.e. vanilla's numbers
//! ([`ScaledResolution::new`]). It is too for a window that would have less than 320×240 GUI
//! pixels on its monitor even at the factor 1 (under 640x480 on a 4K one): every screen's widgets
//! fit into what vanilla gives it.

use mc_render::GameSettings;

/// The monitor height every GUI size is based on: on a 1080-line monitor each setting is exactly
/// vanilla's, on any other it is that picture magnified (see the module's documentation).
pub const REFERENCE_MONITOR_HEIGHT: u32 = 1080;

/// The fewest lines a monitor the GUI follows has: those of vanilla's smallest layout. Fewer are
/// not a monitor's (a virtual display can report one pixel).
pub const MIN_MONITOR_HEIGHT: u32 = MIN_SCALED_HEIGHT as u32;

/// The monitor height the GUI follows, from the size in physical pixels of the monitor the window
/// is on: its height, or its shorter side when it stands in portrait (the two sides' minimum in
/// either case). [`REFERENCE_MONITOR_HEIGHT`] when there is no monitor to ask, or what answers is
/// smaller than [`MIN_MONITOR_HEIGHT`].
#[must_use]
pub fn gui_monitor_height(size: Option<(u32, u32)>) -> u32 {
    size.map(|(width, height)| width.min(height))
        .filter(|&height| height >= MIN_MONITOR_HEIGHT)
        .unwrap_or(REFERENCE_MONITOR_HEIGHT)
}

/// Whether a monitor `monitor_height` pixels high ([`gui_monitor_height`]) shows the GUI at a
/// setting whose GUI pixel is not a whole number of physical ones: Small at least, unless the
/// height is a multiple of 1080.
#[must_use]
pub const fn has_fractional_scales(monitor_height: u32) -> bool {
    !monitor_height.is_multiple_of(REFERENCE_MONITOR_HEIGHT)
}

/// Vanilla's minimum scaled width. Below this the scale factor stops growing.
pub const MIN_SCALED_WIDTH: i32 = 320;
/// Vanilla's minimum scaled height.
pub const MIN_SCALED_HEIGHT: i32 = 240;
/// `guiScale = 0` means "auto"; vanilla implements it as an effectively unbounded cap.
pub const AUTO_SCALE_CAP: i32 = 1000;

/// Whether the GUI projection is vanilla's exact one. On unless `MC_NW_TEXT_ORTHO=0`; read once per process.
#[must_use]
pub fn exact_ortho() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("MC_NW_TEXT_ORTHO").is_none_or(|v| v != "0"))
}

/// Whether Minecraft-font glyphs use the sharp sampler (see `widget::gpu`, `fs_text`). On
/// unless `MC_NW_TEXT_SHARP=0`; read once per process.
#[must_use]
pub fn sharp_text() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("MC_NW_TEXT_SHARP").is_none_or(|v| v != "0"))
}

/// The scaled GUI surface for one window size on one monitor.
///
/// Cheap to construct — recompute it on every resize rather than caching one, exactly as
/// vanilla does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScaledResolution {
    display_width: i32,
    display_height: i32,
    scaled_width: i32,
    scaled_height: i32,
    scaled_width_d: f64,
    scaled_height_d: f64,
    scale_factor: i32,
    monitor_height: i32,
    /// The height a GUI pixel is worked out from: `monitor_height`, or 1080 for a window too small
    /// for 320×240 GUI pixels on its monitor.
    base_height: i32,
}

impl ScaledResolution {
    /// The scaled surface on a 1080-line monitor: vanilla's numbers, bit for bit. Production code
    /// uses [`ScaledResolution::on_monitor`].
    ///
    /// `gui_scale` is `options.txt`'s `guiScale`: 0 auto, 1 small, 2 normal, 3 large. `unicode`
    /// is the font renderer's unicode flag — vanilla drops an **odd** scale factor by one when
    /// the unicode font is in use, because those glyphs are drawn at half scale and an odd
    /// factor makes them land on half-pixels.
    // java: ScaledResolution.java:14
    #[must_use]
    pub fn new(display_width: u32, display_height: u32, gui_scale: i32, unicode: bool) -> Self {
        Self::on_monitor(
            display_width,
            display_height,
            gui_scale,
            unicode,
            REFERENCE_MONITOR_HEIGHT,
        )
    }

    /// The scaled surface of a window on a monitor `monitor_height` pixels high
    /// ([`gui_monitor_height`]; 0 counts as 1080): vanilla's rule applied in 1080-line units (see
    /// the module's documentation). `gui_scale` and `unicode` are [`ScaledResolution::new`]'s.
    ///
    /// Exact integer arithmetic throughout: `w * 1080 / H >= 320 * f` is tested as
    /// `w * 1080 >= 320 * f * H`.
    #[must_use]
    pub fn on_monitor(
        display_width: u32,
        display_height: u32,
        gui_scale: i32,
        unicode: bool,
        monitor_height: u32,
    ) -> Self {
        let dw = display_width as i32;
        let dh = display_height as i32;
        let monitor_height = match i32::try_from(monitor_height) {
            Ok(0) | Err(_) => REFERENCE_MONITOR_HEIGHT as i32,
            Ok(height) => height,
        };
        // The window in 1080-line units is `(wide / lines, high / lines)`; whether the factor
        // leaves it 320x240 GUI pixels.
        let wide = i64::from(dw) * i64::from(REFERENCE_MONITOR_HEIGHT);
        let high = i64::from(dh) * i64::from(REFERENCE_MONITOR_HEIGHT);
        let fits = |scale_factor: i32, lines: i64| {
            wide >= i64::from(MIN_SCALED_WIDTH) * i64::from(scale_factor) * lines
                && high >= i64::from(MIN_SCALED_HEIGHT) * i64::from(scale_factor) * lines
        };
        let lines = i64::from(monitor_height);
        let lines = if lines > i64::from(REFERENCE_MONITOR_HEIGHT) && !fits(1, lines) {
            i64::from(REFERENCE_MONITOR_HEIGHT)
        } else {
            lines
        };
        let mut scale_factor = 1;
        let cap = if gui_scale == 0 {
            AUTO_SCALE_CAP
        } else {
            gui_scale
        };

        while scale_factor < cap && fits(scale_factor + 1, lines) {
            scale_factor += 1;
        }

        if unicode && scale_factor % 2 != 0 && scale_factor != 1 {
            scale_factor -= 1;
        }

        // `w / (f * H / 1080)`. On a 1080-line monitor both divisions are of `1080 * dw` by
        // `1080 * f`, whose correctly rounded quotient is `dw / f`'s.
        let per_pixel = (i64::from(scale_factor) * lines) as f64;
        let scaled_width_d = wide as f64 / per_pixel;
        let scaled_height_d = high as f64 / per_pixel;

        Self {
            display_width: dw,
            display_height: dh,
            scaled_width: mc_math::math_helper::ceil_f64(scaled_width_d),
            scaled_height: mc_math::math_helper::ceil_f64(scaled_height_d),
            scaled_width_d,
            scaled_height_d,
            scale_factor,
            monitor_height,
            base_height: lines as i32,
        }
    }

    /// [`ScaledResolution::on_monitor`] reading `guiScale` from parsed `options.txt`.
    ///
    /// `unicode` still has to come from the caller, because it is the *or* of
    /// `forceUnicodeFont` and the active language's own heuristic
    /// ([`mc_assets::Language::is_unicode`]) — which `GameSettings` alone cannot know.
    #[must_use]
    pub fn from_settings_on_monitor(
        display_width: u32,
        display_height: u32,
        settings: &GameSettings,
        unicode: bool,
        monitor_height: u32,
    ) -> Self {
        Self::on_monitor(
            display_width,
            display_height,
            settings.gui_scale,
            unicode || settings.force_unicode_font,
            monitor_height,
        )
    }

    /// [`ScaledResolution::from_settings_on_monitor`] on a 1080-line monitor.
    #[must_use]
    pub fn from_settings(
        display_width: u32,
        display_height: u32,
        settings: &GameSettings,
        unicode: bool,
    ) -> Self {
        Self::from_settings_on_monitor(
            display_width,
            display_height,
            settings,
            unicode,
            REFERENCE_MONITOR_HEIGHT,
        )
    }

    /// Scaled width in GUI pixels, rounded **up**.
    #[must_use]
    pub const fn scaled_width(&self) -> i32 {
        self.scaled_width
    }

    /// Scaled height in GUI pixels, rounded **up**.
    #[must_use]
    pub const fn scaled_height(&self) -> i32 {
        self.scaled_height
    }

    /// Exact scaled width, before rounding. Vanilla uses this for the projection matrix.
    #[must_use]
    pub const fn scaled_width_f64(&self) -> f64 {
        self.scaled_width_d
    }

    /// Exact scaled height, before rounding.
    #[must_use]
    pub const fn scaled_height_f64(&self) -> f64 {
        self.scaled_height_d
    }

    /// Vanilla's integer scale factor in 1080-line units, 1 or greater: physical pixels per GUI
    /// pixel on a 1080-line monitor only. Everywhere else use [`Self::pixel_scale`].
    #[must_use]
    pub const fn scale_factor(&self) -> i32 {
        self.scale_factor
    }

    /// Physical pixels per GUI pixel: [`Self::scale_factor`] times the monitor's height over 1080
    /// (or just that factor, for a window too small for its monitor). A whole number at every
    /// setting on a monitor whose height is a multiple of 1080, and at some settings on others:
    /// Large is 4 on 1440 lines and 2 on 720 ([`Self::is_fractional`]).
    #[must_use]
    pub fn pixel_scale(&self) -> f64 {
        (i64::from(self.scale_factor) * i64::from(self.base_height)) as f64
            / f64::from(REFERENCE_MONITOR_HEIGHT)
    }

    /// Whether a GUI pixel is not a whole number of physical pixels (a 1440-line monitor at Small,
    /// Normal or Extra Large). Never on a monitor without [`has_fractional_scales`].
    #[must_use]
    pub fn is_fractional(&self) -> bool {
        i64::from(self.scale_factor) * i64::from(self.base_height)
            % i64::from(REFERENCE_MONITOR_HEIGHT)
            != 0
    }

    /// The monitor height the sizes follow ([`gui_monitor_height`]).
    #[must_use]
    pub const fn monitor_height(&self) -> u32 {
        self.monitor_height as u32
    }

    /// The window size this was computed from.
    #[must_use]
    pub const fn display_size(&self) -> (i32, i32) {
        (self.display_width, self.display_height)
    }

    /// Whether the cursor maps with vanilla's integer arithmetic: on a 1080-line monitor, whose
    /// every number is vanilla's. Elsewhere the mapping is exact ([`Self::gui_pixel_at`]), so the
    /// cursor hits what is drawn under it at any scale and window size.
    const fn vanilla_cursor(&self) -> bool {
        self.monitor_height == REFERENCE_MONITOR_HEIGHT as i32
    }

    /// The GUI pixel under the centre of physical pixel `p`, counted from the window's left or top
    /// edge: the one that covers at least half of it. `floor((p + 1/2) / s)`, `s` being
    /// [`Self::pixel_scale`].
    fn gui_pixel_at(&self, p: i32) -> i32 {
        let half_pixels = (2 * i64::from(p) + 1) * i64::from(REFERENCE_MONITOR_HEIGHT);
        let per_gui_pixel = 2 * i64::from(self.scale_factor) * i64::from(self.base_height);
        half_pixels.div_euclid(per_gui_pixel) as i32
    }

    /// Map an LWJGL mouse position (origin **bottom**-left) to GUI pixels.
    ///
    /// On a 1080-line monitor this is the arithmetic vanilla actually runs, kept so that a parity
    /// trace against the Java client compares like with like; on others it is the GUI pixel drawn
    /// under the physical one. Callers driving winit want [`cursor_to_gui`](Self::cursor_to_gui)
    /// instead.
    // java: GuiScreen.java:606
    #[must_use]
    pub fn lwjgl_to_gui(&self, event_x: i32, event_y: i32) -> (i32, i32) {
        if self.display_width <= 0 || self.display_height <= 0 {
            return (0, 0);
        }
        if !self.vanilla_cursor() {
            return (
                self.gui_pixel_at(event_x),
                self.gui_pixel_at(self.display_height - 1 - event_y),
            );
        }
        let x = event_x * self.scaled_width / self.display_width;
        let y = self.scaled_height - event_y * self.scaled_height / self.display_height - 1;
        (x, y)
    }

    /// An LWJGL mouse position (origin **bottom**-left) as `GuiNewChat.getChatComponent` measures
    /// it: GUI pixels from the left and up from the bottom.
    ///
    /// On a 1080-line monitor these are vanilla's own two divisions, `mouseX / scaleFactor` and
    /// `mouseY / scaleFactor`; on others the GUI pixel drawn under the cursor, counted up from the
    /// bottom of the scaled surface (the chat's anchor).
    // java: GuiNewChat.java:245 (getChatComponent)
    #[must_use]
    pub fn lwjgl_to_chat(&self, event_x: i32, event_y: i32) -> (i32, i32) {
        if self.vanilla_cursor() {
            let factor = self.scale_factor.max(1);
            // Java integer division truncates toward zero, as Rust's signed integer division does.
            return (event_x / factor, event_y / factor);
        }
        let (x, y) = self.lwjgl_to_gui(event_x, event_y);
        (x, self.scaled_height - 1 - y)
    }

    /// Map a window cursor position (origin **top**-left, as winit reports) to GUI pixels.
    ///
    /// Equivalent to flipping into LWJGL's frame and calling
    /// [`lwjgl_to_gui`](Self::lwjgl_to_gui), so the off-by-one at the bottom edge matches
    /// vanilla exactly.
    #[must_use]
    pub fn cursor_to_gui(&self, x: f64, y: f64) -> (i32, i32) {
        if self.display_width <= 0 || self.display_height <= 0 {
            return (0, 0);
        }
        let px = (x as i32).clamp(0, self.display_width - 1);
        let py = (y as i32).clamp(0, self.display_height - 1);
        self.lwjgl_to_gui(px, self.display_height - 1 - py)
    }

    /// The x of [`cursor_to_gui`](Self::cursor_to_gui) before its integer division: the same
    /// physical pixel as an exact fraction of GUI pixels, so it floors to `cursor_to_gui(..).0`.
    /// Option sliders use it to resolve physical pixels (see `widget::set_precise_cursor_x`).
    #[must_use]
    pub fn cursor_to_gui_precise_x(&self, x: f64) -> Option<f32> {
        if self.display_width <= 0 || self.display_height <= 0 {
            return None;
        }
        let px = (x as i32).clamp(0, self.display_width - 1);
        let exact = if self.vanilla_cursor() {
            f64::from(px) * f64::from(self.scaled_width) / f64::from(self.display_width)
        } else {
            (f64::from(px) + 0.5) / self.pixel_scale()
        };
        Some(exact as f32)
    }

    /// Map this surface's GUI coordinates into another GUI surface on the same window.
    ///
    /// Under vanilla's projection ([`Self::ortho`]) one GUI pixel is exactly
    /// [`Self::pixel_scale`] physical pixels on every surface, so the map between two surfaces of
    /// one window (and so of one monitor) is the ratio of their factors: a surface at factor 2
    /// drawn into one at factor 3 lands on exactly the pixels a client at GUI scale 2 would use.
    /// (While the projection used the rounded sizes, the rounded-extent ratio was the matching
    /// map; `MC_NW_TEXT_ORTHO=0` restores both.)
    #[must_use]
    pub fn transform_to(&self, destination: Self) -> super::Transform {
        debug_assert_eq!(
            self.monitor_height, destination.monitor_height,
            "one frame's surfaces are on one monitor"
        );
        if !exact_ortho() {
            return super::Transform::scale_xy(
                destination.scaled_width.max(1) as f32 / self.scaled_width.max(1) as f32,
                destination.scaled_height.max(1) as f32 / self.scaled_height.max(1) as f32,
            );
        }
        let s = self.scale_factor.max(1) as f32 / destination.scale_factor.max(1) as f32;
        super::Transform::scale_xy(s, s)
    }

    /// A column-major orthographic projection mapping GUI pixels to clip space.
    ///
    /// `(0, 0)` is the top-left corner and `(scaled_width_f64, scaled_height_f64)` the
    /// bottom-right, with `z = 0`. Written out by hand rather than via `glam` so the crate keeps
    /// its dependency list to what it actually needs.
    ///
    /// This uses the **exact** scaled size, as vanilla's `setupOverlayRendering` does
    /// (`ortho(0, getScaledWidth_double(), getScaledHeight_double(), 0, ...)`), so one GUI pixel
    /// is exactly [`Self::pixel_scale`] physical pixels. The rounded-up integer size would draw the
    /// GUI of a window that is not a multiple of the factor (1366x768 and 1280x720 at 3, most
    /// maximised windows' heights) at a slightly smaller scale such as 2.9956, so every few hundred
    /// GUI pixels a row or column of every glyph and icon was dropped. `MC_NW_TEXT_ORTHO=0`
    /// (read once) restores the old matrix for comparisons.
    // java: EntityRenderer.java:1754 (setupOverlayRendering)
    #[must_use]
    pub fn ortho(&self) -> [[f32; 4]; 4] {
        // A window is at least one pixel wide whenever it draws, which makes the exact size at
        // least 1 (the factor is 1 below 640x480); `max` only guards a zero-area window.
        let (w, h) = if exact_ortho() {
            (
                self.scaled_width_d.max(1.0) as f32,
                self.scaled_height_d.max(1.0) as f32,
            )
        } else {
            (
                self.scaled_width.max(1) as f32,
                self.scaled_height.max(1) as f32,
            )
        };
        [
            [2.0 / w, 0.0, 0.0, 0.0],
            [0.0, -2.0 / h, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0, 1.0],
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scale factor at a matrix of real window sizes and every `guiScale` setting.
    ///
    #[test]
    fn independent_surface_transform_matches_projection_and_cursor_on_odd_windows() {
        // The size each surface's projection spans: exact under vanilla's matrix, rounded
        // under the `MC_NW_TEXT_ORTHO=0` comparison switch.
        let span = |r: &ScaledResolution| {
            if exact_ortho() {
                (r.scaled_width_f64() as f32, r.scaled_height_f64() as f32)
            } else {
                (r.scaled_width() as f32, r.scaled_height() as f32)
            }
        };
        for (w, h) in [(1920, 1080), (1281, 721), (1921, 1081), (640, 360)] {
            for unicode in [false, true] {
                let global = ScaledResolution::new(w, h, 3, unicode);
                for scale in [0, 1, 2, 3] {
                    let local = ScaledResolution::new(w, h, scale, unicode);
                    let transform = local.transform_to(global);
                    let (lw, lh) = span(&local);
                    let (gw, gh) = span(&global);
                    for (x, y) in [(0.0, 0.0), (411.0, 315.0), (w as f64 - 1.0, h as f64 - 1.0)] {
                        let (gx, gy) = local.cursor_to_gui(x, y);
                        let mapped = transform.apply([gx as f32, gy as f32]);
                        // Both projections put the point on the same physical location.
                        for (actual, expected) in [
                            (mapped[0] / gw, gx as f32 / lw),
                            (mapped[1] / gh, gy as f32 / lh),
                        ] {
                            assert!((actual - expected).abs() < 1e-6);
                        }
                    }
                    let edge = transform.apply([lw, lh]);
                    assert!((edge[0] - gw).abs() < 0.001);
                    assert!((edge[1] - gh).abs() < 0.001);
                }
            }
        }
    }

    /// One GUI pixel is exactly `scale_factor` physical
    /// pixels on every window, including the ones that are not a multiple of the factor, as
    /// vanilla's `ortho(0, getScaledWidth_double(), ...)` makes it. The rounded matrix this
    /// replaced fails here at 1366x768 (455.33 -> 456 columns), 1280x720 and 2560x1440 at 3.
    #[test]
    fn the_projection_is_an_exact_integer_scale_on_every_window() {
        if !exact_ortho() {
            eprintln!("SKIP: MC_NW_TEXT_ORTHO=0");
            return;
        }
        for (w, h) in [
            (1280, 720),
            (1366, 768),
            (1600, 900),
            (1920, 1080),
            (2560, 1440),
            (1920, 1017),
            (2560, 1377),
            (1281, 721),
        ] {
            for gui in 0..=4 {
                let r = ScaledResolution::new(w, h, gui, false);
                let m = r.ortho();
                let f = r.scale_factor() as f64;
                // GUI x -> physical x: (ndc + 1) / 2 * width.
                let to_px = |x: f32, y: f32| {
                    let nx = f64::from(m[0][0] * x + m[3][0]);
                    let ny = f64::from(m[1][1] * y + m[3][1]);
                    (
                        (nx + 1.0) / 2.0 * f64::from(w),
                        (1.0 - ny) / 2.0 * f64::from(h),
                    )
                };
                for g in [0.0f32, 1.0, 17.0, 100.0, 333.0] {
                    let (px, py) = to_px(g, g);
                    assert!(
                        (px - f64::from(g) * f).abs() < 2e-3
                            && (py - f64::from(g) * f).abs() < 2e-3,
                        "{w}x{h} gui {gui}: GUI {g} -> ({px}, {py}), want {}",
                        f64::from(g) * f
                    );
                }
            }
        }
    }

    #[test]
    fn the_surface_transform_is_the_factor_ratio() {
        if !exact_ortho() {
            eprintln!("SKIP: MC_NW_TEXT_ORTHO=0");
            return;
        }
        let global = ScaledResolution::new(1366, 768, 3, false);
        let local = ScaledResolution::new(1366, 768, 2, false);
        let [x, y] = local.transform_to(global).apply([10.0, 30.0]);
        // Local GUI 10 is physical 20 is global 6.67: the same pixel through both projections.
        assert!(
            (x - 20.0 / 3.0).abs() < 1e-5 && (y - 20.0).abs() < 1e-5,
            "({x}, {y})"
        );
    }

    /// Rows are `(width, height, gui_scale, unicode) -> (scale_factor, scaled_w, scaled_h)`,
    /// worked out from `ScaledResolution.java` by hand.
    #[test]
    fn scale_factor_matrix() {
        let cases: &[(u32, u32, i32, bool, i32, i32, i32)] = &[
            // vanilla's default window
            (854, 480, 0, false, 2, 427, 240),
            (854, 480, 1, false, 1, 854, 480),
            (854, 480, 2, false, 2, 427, 240),
            // 3 is capped by the 320x240 floor: 854/3 = 284 < 320
            (854, 480, 3, false, 2, 427, 240),
            // 720p
            (1280, 720, 0, false, 3, 427, 240),
            (1280, 720, 2, false, 2, 640, 360),
            (1280, 720, 3, false, 3, 427, 240),
            // 1080p — 1080/5 = 216 < 240 stops the climb at 4
            (1920, 1080, 0, false, 4, 480, 270),
            (1920, 1080, 1, false, 1, 1920, 1080),
            (1920, 1080, 3, false, 3, 640, 360),
            // 4K
            (3840, 2160, 0, false, 9, 427, 240),
            (3840, 2160, 3, false, 3, 1280, 720),
            // below the floor: the factor never leaves 1
            (320, 240, 0, false, 1, 320, 240),
            (319, 239, 0, false, 1, 319, 239),
            (1, 1, 0, false, 1, 1, 1),
            // exactly twice the floor
            (640, 480, 0, false, 2, 320, 240),
            (639, 480, 0, false, 1, 639, 480),
        ];
        for &(w, h, scale, uni, sf, sw, sh) in cases {
            let r = ScaledResolution::new(w, h, scale, uni);
            assert_eq!(
                (r.scale_factor(), r.scaled_width(), r.scaled_height()),
                (sf, sw, sh),
                "{w}x{h} guiScale={scale} unicode={uni}"
            );
        }
    }

    #[test]
    fn the_unicode_font_forces_an_even_scale_factor() {
        // 4K auto lands on 9, which is odd, so unicode drops it to 8.
        let plain = ScaledResolution::new(3840, 2160, 0, false);
        let uni = ScaledResolution::new(3840, 2160, 0, true);
        assert_eq!(plain.scale_factor(), 9);
        assert_eq!(uni.scale_factor(), 8);
        assert_eq!((uni.scaled_width(), uni.scaled_height()), (480, 270));

        // 1 is exempt: it is odd but must not become 0.
        let small = ScaledResolution::new(400, 300, 0, true);
        assert_eq!(small.scale_factor(), 1);

        // guiScale=3 on 1080p is odd too.
        assert_eq!(ScaledResolution::new(1920, 1080, 3, true).scale_factor(), 2);
        // An even factor is left alone.
        assert_eq!(ScaledResolution::new(1920, 1080, 0, true).scale_factor(), 4);
    }

    #[test]
    fn the_scaled_size_rounds_up_and_the_float_size_does_not() {
        // 1000 / 3 = 333.33
        let r = ScaledResolution::new(1000, 800, 3, false);
        assert_eq!(r.scale_factor(), 3);
        assert_eq!(r.scaled_width(), 334);
        assert_eq!(r.scaled_height(), 267);
        assert!((r.scaled_width_f64() - 1000.0 / 3.0).abs() < 1e-12);
        assert!((r.scaled_height_f64() - 800.0 / 3.0).abs() < 1e-12);
    }

    #[test]
    fn mouse_mapping_is_vanillas_integer_arithmetic() {
        let r = ScaledResolution::new(1000, 1000, 2, false);
        assert_eq!((r.scaled_width(), r.scaled_height()), (500, 500));
        // LWJGL: y grows upward, so the top of the screen is y = displayHeight - 1.
        assert_eq!(r.lwjgl_to_gui(0, 999), (0, 0));
        assert_eq!(r.lwjgl_to_gui(0, 0), (0, 499), "the bottom row");
        assert_eq!(r.lwjgl_to_gui(999, 999), (499, 0));
        // winit: y grows downward.
        assert_eq!(r.cursor_to_gui(0.0, 0.0), (0, 0));
        assert_eq!(r.cursor_to_gui(999.0, 999.0), (499, 499));
        assert_eq!(r.cursor_to_gui(500.0, 500.0), (250, 250));
    }

    #[test]
    fn a_cursor_outside_the_window_is_clamped_not_wrapped() {
        let r = ScaledResolution::new(800, 600, 2, false);
        assert_eq!(r.cursor_to_gui(-50.0, -50.0), (0, 0));
        assert_eq!(r.cursor_to_gui(9999.0, 9999.0), (399, 299));
    }

    #[test]
    fn non_divisible_height_keeps_vanillas_bottom_left_rounding() {
        let r = ScaledResolution::new(1280, 601, 2, false);
        assert_eq!((r.scaled_width(), r.scaled_height()), (640, 301));
        assert_eq!(r.cursor_to_gui(0.0, 1.0), (0, 1));

        // A direct top-left ratio rounds this to zero and is therefore not equivalent to
        // GuiScreen's bottom-left integer conversion plus final `- 1`.
        let direct_top_left = (1.0 * f64::from(r.scaled_height()) / 601.0) as i32;
        assert_eq!(direct_top_left, 0);
    }

    #[test]
    fn a_zero_sized_window_does_not_divide_by_zero() {
        let r = ScaledResolution::new(0, 0, 0, false);
        assert_eq!(r.scale_factor(), 1);
        assert_eq!(r.cursor_to_gui(10.0, 10.0), (0, 0));
        assert_eq!(r.lwjgl_to_gui(10, 10), (0, 0));
    }

    #[test]
    fn ortho_maps_the_corners_to_clip_space() {
        let r = ScaledResolution::new(1920, 1080, 0, false);
        let m = r.ortho();
        let apply = |x: f32, y: f32| -> (f32, f32) {
            (
                m[0][0] * x + m[1][0] * y + m[3][0],
                m[0][1] * x + m[1][1] * y + m[3][1],
            )
        };
        assert_eq!(apply(0.0, 0.0), (-1.0, 1.0), "top-left");
        assert_eq!(apply(480.0, 270.0), (1.0, -1.0), "bottom-right");
        assert_eq!(apply(240.0, 135.0), (0.0, 0.0), "centre");
    }

    #[test]
    fn from_settings_ors_the_force_unicode_option() {
        let mut s = GameSettings {
            gui_scale: 0,
            force_unicode_font: true,
            ..GameSettings::default()
        };
        let r = ScaledResolution::from_settings(3840, 2160, &s, false);
        assert_eq!(r.scale_factor(), 8, "forceUnicodeFont alone is enough");
        s.force_unicode_font = false;
        assert_eq!(
            ScaledResolution::from_settings(3840, 2160, &s, false).scale_factor(),
            9
        );
        assert_eq!(
            ScaledResolution::from_settings(3840, 2160, &s, true).scale_factor(),
            8,
            "the language heuristic alone is also enough"
        );
    }

    /// The map between two surfaces is the ratio of their factors only when one monitor measures
    /// both, as a frame's surfaces are.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "one frame's surfaces are on one monitor")]
    fn surfaces_of_two_monitors_have_no_transform() {
        let of_1440 = ScaledResolution::on_monitor(1920, 1080, 2, false, 1440);
        let of_1080 = ScaledResolution::on_monitor(1920, 1080, 2, false, 1080);
        let _ = of_1440.transform_to(of_1080);
    }

    /// `guiScale`'s four values in menu order: Small, Normal, Large, Extra Large.
    const SETTINGS: [i32; 4] = [1, 2, 3, 0];

    /// A monitor has fractional scales exactly when one of the settings is fractional on it, full
    /// screen.
    #[test]
    fn a_monitor_has_fractional_scales_unless_its_height_is_a_multiple_of_1080() {
        for lines in (480..=4400).chain([5400, 8640]) {
            let fractional = SETTINGS.into_iter().any(|gui_scale| {
                ScaledResolution::on_monitor(lines * 16 / 9, lines, gui_scale, false, lines)
                    .is_fractional()
            });
            assert_eq!(has_fractional_scales(lines), fractional, "{lines} lines");
            assert_eq!(has_fractional_scales(lines), !lines.is_multiple_of(1080));
        }
    }

    /// Vanilla's factor for a window of `(w, h)` in 1080-line units given as fractions over
    /// `lines`, found by trying every factor rather than by climbing: an independent statement of
    /// the rule.
    fn expected_factor(w: i64, h: i64, lines: i64, gui_scale: i32, unicode: bool) -> i64 {
        let cap = if gui_scale == 0 {
            64
        } else {
            i64::from(gui_scale)
        };
        let fits = |f: i64| f == 1 || (w * 1080 >= 320 * f * lines && h * 1080 >= 240 * f * lines);
        let mut best = (1..=cap).take_while(|&f| fits(f)).last().unwrap_or(1);
        if unicode && best % 2 == 1 && best > 1 {
            best -= 1;
        }
        best
    }

    /// The height a `(w, h)` window's sizes are worked out from: the monitor's, or 1080 lines where
    /// that would leave it less than 320x240 GUI pixels that it has physical ones for.
    fn expected_lines(w: i64, h: i64, monitor: i64) -> i64 {
        let too_small = w * 1080 < 320 * monitor || h * 1080 < 240 * monitor;
        if monitor > 1080 && too_small {
            1080
        } else {
            monitor
        }
    }

    /// `(scaled width, scaled height, numerator, denominator of the scale)`.
    type Row = (i32, i32, i64, i64);

    /// Full screen on real monitors at Small, Normal, Large and Extra Large.
    const FULL_SCREEN: [((u32, u32), [Row; 4]); 13] = [
        (
            (1920, 1080),
            [
                (1920, 1080, 1, 1),
                (960, 540, 2, 1),
                (640, 360, 3, 1),
                (480, 270, 4, 1),
            ],
        ),
        (
            (1280, 720),
            [
                (1920, 1080, 2, 3),
                (960, 540, 4, 3),
                (640, 360, 2, 1),
                (480, 270, 8, 3),
            ],
        ),
        (
            (1600, 900),
            [
                (1920, 1080, 5, 6),
                (960, 540, 5, 3),
                (640, 360, 5, 2),
                (480, 270, 10, 3),
            ],
        ),
        (
            (2560, 1440),
            [
                (1920, 1080, 4, 3),
                (960, 540, 8, 3),
                (640, 360, 4, 1),
                (480, 270, 16, 3),
            ],
        ),
        (
            (3840, 2160),
            [
                (1920, 1080, 2, 1),
                (960, 540, 4, 1),
                (640, 360, 6, 1),
                (480, 270, 8, 1),
            ],
        ),
        // Not quite 16:9: 1366 is 1920.94 of its 1080-line units.
        (
            (1366, 768),
            [
                (1921, 1080, 32, 45),
                (961, 540, 64, 45),
                (641, 360, 32, 15),
                (481, 270, 128, 45),
            ],
        ),
        (
            (1920, 1200),
            [
                (1728, 1080, 10, 9),
                (864, 540, 20, 9),
                (576, 360, 10, 3),
                (432, 270, 40, 9),
            ],
        ),
        (
            (1280, 1024),
            [
                (1350, 1080, 128, 135),
                (675, 540, 256, 135),
                (450, 360, 128, 45),
                (338, 270, 512, 135),
            ],
        ),
        (
            (1280, 960),
            [
                (1440, 1080, 8, 9),
                (720, 540, 16, 9),
                (480, 360, 8, 3),
                (360, 270, 32, 9),
            ],
        ),
        (
            (2560, 1080),
            [
                (2560, 1080, 1, 1),
                (1280, 540, 2, 1),
                (854, 360, 3, 1),
                (640, 270, 4, 1),
            ],
        ),
        (
            (3440, 1440),
            [
                (2580, 1080, 4, 3),
                (1290, 540, 8, 3),
                (860, 360, 4, 1),
                (645, 270, 16, 3),
            ],
        ),
        (
            (5120, 1440),
            [
                (3840, 1080, 4, 3),
                (1920, 540, 8, 3),
                (1280, 360, 4, 1),
                (960, 270, 16, 3),
            ],
        ),
        // Portrait: 1080 is the shorter side, and Extra Large stops at 3 (1080 / 4 < 320).
        (
            (1080, 1920),
            [
                (1080, 1920, 1, 1),
                (540, 960, 2, 1),
                (360, 640, 3, 1),
                (360, 640, 3, 1),
            ],
        ),
    ];

    /// Full screen on real monitors, every setting. A 16:9 monitor shows a 1920x1080 one's layout
    /// at every setting; other shapes go by the monitor's height, a portrait one by its shorter
    /// side.
    #[test]
    fn full_screen_is_the_1080p_layout_magnified_on_every_monitor() {
        for ((w, h), rows) in FULL_SCREEN {
            let monitor = gui_monitor_height(Some((w, h)));
            assert_eq!(monitor, w.min(h));
            for (gui_scale, row) in SETTINGS.into_iter().zip(rows) {
                for unicode in [false, true] {
                    let r = ScaledResolution::on_monitor(w, h, gui_scale, unicode, monitor);
                    let what = format!("{w}x{h} guiScale={gui_scale} unicode={unicode}");
                    // The unicode font takes an odd factor down by one: Large becomes Normal (and
                    // the portrait monitor's Extra Large, which is Large's 3).
                    let odd = row.2 * 1080 == 3 * row.3 * i64::from(monitor);
                    let (sw, sh, num, den) = if unicode && odd { rows[1] } else { row };
                    assert_eq!((r.scaled_width(), r.scaled_height()), (sw, sh), "{what}");
                    assert!(
                        (r.pixel_scale() - num as f64 / den as f64).abs() < 1e-12,
                        "{what}: scale {}",
                        r.pixel_scale()
                    );
                    assert_eq!(r.is_fractional(), den != 1, "{what}");
                    assert_eq!(r.display_size(), (w as i32, h as i32));
                    assert_eq!(r.monitor_height(), monitor);
                }
            }
        }
    }

    /// Windows of every size on every monitor: the factor is vanilla's for the window measured in
    /// 1080-line units (or in its own pixels, where those units leave it too few), and the surface
    /// is the window divided by the exact scale, rounded up.
    #[test]
    fn a_window_keeps_the_size_it_has_relative_to_its_monitor() {
        let mut checked = 0;
        for monitor in [
            480u32, 600, 720, 768, 900, 960, 1024, 1080, 1200, 1440, 1600, 2160, 2880,
        ] {
            for (w, h) in [
                (320u32, 240u32),
                (427, 240),
                (640, 480),
                (854, 480),
                (960, 1017),
                (1000, 800),
                (1280, 601),
                (1280, 720),
                (1366, 705),
                (1600, 837),
                (1920, 1017),
                (1921, 1081),
                (2560, 1377),
                (3840, 2097),
                (1, 1),
                (0, 0),
            ] {
                for gui_scale in SETTINGS {
                    for unicode in [false, true] {
                        let r = ScaledResolution::on_monitor(w, h, gui_scale, unicode, monitor);
                        let (wide, high) = (i64::from(w), i64::from(h));
                        let lines = expected_lines(wide, high, i64::from(monitor));
                        let f = expected_factor(wide, high, lines, gui_scale, unicode);
                        let what = format!("{w}x{h} on {monitor}, {gui_scale}, {unicode}");
                        assert_eq!(i64::from(r.scale_factor()), f, "{what}");
                        let ceil = |v: i64| (v * 1080 + f * lines - 1).div_euclid(f * lines);
                        assert_eq!(
                            (i64::from(r.scaled_width()), i64::from(r.scaled_height())),
                            (ceil(wide), ceil(high)),
                            "{what}"
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert_eq!(checked, 13 * 16 * 4 * 2);
        // Twice the window on a monitor twice as high is the same GUI, whatever the window.
        for (w, h) in [(1280, 720), (1919, 1017), (853, 481), (400, 300)] {
            for gui_scale in SETTINGS {
                let small = ScaledResolution::on_monitor(w, h, gui_scale, false, 1080);
                let large = ScaledResolution::on_monitor(2 * w, 2 * h, gui_scale, false, 2160);
                assert_eq!(small.scaled_width(), large.scaled_width());
                assert_eq!(small.scaled_height(), large.scaled_height());
                assert_eq!(small.scale_factor(), large.scale_factor());
                assert_eq!(2.0 * small.pixel_scale(), large.pixel_scale());
            }
        }
    }

    /// A window too small for 320x240 GUI pixels on its monitor is sized as on a 1080-line one,
    /// with vanilla's numbers: the widgets of every screen fit into what vanilla gives them.
    #[test]
    fn a_window_too_small_for_its_monitor_has_vanillas_size() {
        let sizes = |w: u32, h: u32, monitor: u32| {
            SETTINGS.map(|gui_scale| {
                let r = ScaledResolution::on_monitor(w, h, gui_scale, false, monitor);
                assert_eq!(r.monitor_height(), monitor);
                (r.scaled_width(), r.scaled_height(), r.pixel_scale())
            })
        };
        // 600x400 on a 4K monitor: 300x200 GUI pixels of two pixels each would not do.
        assert_eq!(sizes(600, 400, 2160), [(600, 400, 1.0); 4]);
        // Vanilla's first window at 100% scaling on a 2880-line monitor (321x180 at 8/3) and on
        // an 8K one (214x120 at 4).
        for monitor in [2880, 4320] {
            let (small, large) = ((854, 480, 1.0), (427, 240, 2.0));
            assert_eq!(sizes(854, 480, monitor), [small, large, large, large]);
        }
        // The smallest windows the monitor's own size fits, and the next smaller ones.
        assert_eq!(sizes(640, 480, 2160), [(320, 240, 2.0); 4]);
        assert_eq!(sizes(639, 480, 2160), [(639, 480, 1.0); 4]);
        assert_eq!(sizes(640, 479, 2160), [(640, 479, 1.0); 4]);
        assert_eq!(sizes(427, 320, 1440), [(321, 240, 4.0 / 3.0); 4]);
        assert_eq!(sizes(426, 320, 1440), [(426, 320, 1.0); 4]);
        assert_eq!(sizes(427, 319, 1440), [(427, 319, 1.0); 4]);
        assert_eq!(sizes(854, 640, 2880), [(321, 240, 8.0 / 3.0); 4]);
        let (small, large) = ((853, 640, 1.0), (427, 320, 2.0));
        assert_eq!(sizes(853, 640, 2880), [small, large, large, large]);
        // A window under 320x240 itself is one GUI pixel a pixel, as in vanilla.
        assert_eq!(sizes(300, 200, 2160), [(300, 200, 1.0); 4]);
        assert_eq!(sizes(1, 1, 2160), [(1, 1, 1.0); 4]);
        // Monitors under 1080 lines give a window more GUI pixels than it has pixels: no change.
        assert_eq!(sizes(213, 160, 720), [(320, 240, 2.0 / 3.0); 4]);
        assert_eq!(sizes(320, 240, 1080), [(320, 240, 1.0); 4]);

        // Every window that has 320x240 pixels gets at least as many GUI pixels, on every monitor.
        // The numbers of one sized by its own pixels are vanilla's, bit for bit, and the mouse
        // still hits the pixel under it.
        for monitor in (240..=4400u32).step_by(40).chain([768, 1366, 2160, 4320]) {
            for w in (320..=1400u32).step_by(27) {
                for h in (240..=1100u32).step_by(23) {
                    for gui_scale in SETTINGS {
                        for unicode in [false, true] {
                            let r = ScaledResolution::on_monitor(w, h, gui_scale, unicode, monitor);
                            let what = || format!("{w}x{h} on {monitor}, {gui_scale}, {unicode}");
                            assert!(r.scaled_width_f64() >= 320.0, "{}", what());
                            assert!(r.scaled_height_f64() >= 240.0, "{}", what());
                            let lines = expected_lines(w.into(), h.into(), monitor.into());
                            if lines == i64::from(monitor) {
                                continue;
                            }
                            let vanilla = ScaledResolution::new(w, h, gui_scale, unicode);
                            assert_eq!(r.scale_factor(), vanilla.scale_factor(), "{}", what());
                            assert_eq!(r.ortho(), vanilla.ortho(), "{}", what());
                            assert_eq!(r.pixel_scale(), vanilla.pixel_scale(), "{}", what());
                            assert!(!r.is_fractional(), "{}", what());
                            let f = f64::from(r.scale_factor());
                            for (x, y) in [(0, 0), (w / 2, h / 2), (w - 1, h - 1)] {
                                let at = |p: u32| ((f64::from(p) + 0.5) / f).floor() as i32;
                                let hit = r.cursor_to_gui(f64::from(x), f64::from(y));
                                assert_eq!(hit, (at(x), at(y)), "{}: ({x}, {y})", what());
                            }
                        }
                    }
                }
            }
        }
    }

    /// On a 1080-line monitor (or with none to ask) every number is the one the code computed
    /// before the sizes followed the monitor: recorded values, and vanilla's own arithmetic for
    /// every window size in a wide sweep.
    #[test]
    fn a_1080_line_monitor_is_bit_identical_to_the_recorded_numbers() {
        let recorded = include_str!("../../tests/fixtures/gui_scale/monitor_1080.txt");
        let mut rows = 0;
        for line in recorded.lines().filter(|line| !line.starts_with('#')) {
            let field: Vec<&str> = line.split_whitespace().collect();
            let int = |i: usize| field[i].parse::<i32>().expect("a number");
            let bits = |i: usize| {
                u64::from_str_radix(field[i].trim_start_matches("0x"), 16).expect("bits")
            };
            let (w, h, gui_scale) = (int(0) as u32, int(1) as u32, int(2));
            let unicode = field[3] == "true";
            for monitor in [1080, 0] {
                let r = ScaledResolution::on_monitor(w, h, gui_scale, unicode, monitor);
                assert_eq!(r, ScaledResolution::new(w, h, gui_scale, unicode), "{line}");
                assert_eq!(
                    (r.scale_factor(), r.scaled_width(), r.scaled_height()),
                    (int(4), int(5), int(6)),
                    "{line}"
                );
                assert_eq!(r.scaled_width_f64().to_bits(), bits(7), "{line}");
                assert_eq!(r.scaled_height_f64().to_bits(), bits(8), "{line}");
                let m = r.ortho();
                assert_eq!(u64::from(m[0][0].to_bits()), bits(9), "{line}");
                assert_eq!(u64::from(m[1][1].to_bits()), bits(10), "{line}");
                assert_eq!(
                    r.cursor_to_gui(f64::from(w) * 0.37, f64::from(h) * 0.81),
                    (int(11), int(12)),
                    "{line}"
                );
                assert_eq!(
                    r.cursor_to_gui(f64::from(w) - 1.0, f64::from(h) - 1.0),
                    (int(13), int(14)),
                    "{line}"
                );
                assert!(!r.is_fractional(), "{line}");
                assert_eq!(r.pixel_scale(), f64::from(r.scale_factor()), "{line}");
            }
            rows += 1;
        }
        assert_eq!(rows, 26 * 4 * 2, "the recorded table");

        // Vanilla's own arithmetic (`dw / (f + 1) >= 320`, `dw / f` as doubles) over a sweep.
        for w in (0..=4096u32).step_by(7) {
            for h in [
                0u32, 1, 239, 240, 479, 480, 601, 719, 1017, 1080, 1081, 1440, 2160,
            ] {
                for gui_scale in -1..=5 {
                    for unicode in [false, true] {
                        let r = ScaledResolution::new(w, h, gui_scale, unicode);
                        let (dw, dh) = (w as i32, h as i32);
                        let cap = if gui_scale == 0 { 1000 } else { gui_scale };
                        let mut f = 1;
                        while f < cap && dw / (f + 1) >= 320 && dh / (f + 1) >= 240 {
                            f += 1;
                        }
                        if unicode && f % 2 != 0 && f != 1 {
                            f -= 1;
                        }
                        assert_eq!(r.scale_factor(), f, "{w}x{h} {gui_scale} {unicode}");
                        let wd = f64::from(dw) / f64::from(f);
                        let hd = f64::from(dh) / f64::from(f);
                        assert_eq!(r.scaled_width_f64().to_bits(), wd.to_bits(), "{w}x{h}");
                        assert_eq!(r.scaled_height_f64().to_bits(), hd.to_bits(), "{w}x{h}");
                        assert_eq!(r.scaled_width(), mc_math::math_helper::ceil_f64(wd));
                        assert_eq!(r.scaled_height(), mc_math::math_helper::ceil_f64(hd));
                    }
                }
            }
        }
    }

    #[test]
    fn the_monitor_height_is_the_shorter_side_and_1080_without_a_monitor() {
        assert_eq!(gui_monitor_height(None), 1080);
        assert_eq!(gui_monitor_height(Some((0, 0))), 1080);
        assert_eq!(gui_monitor_height(Some((2560, 0))), 1080);
        assert_eq!(gui_monitor_height(Some((2560, 1440))), 1440);
        assert_eq!(gui_monitor_height(Some((1440, 2560))), 1440, "portrait");
        assert_eq!(gui_monitor_height(Some((5120, 1440))), 1440);
        assert_eq!(
            ScaledResolution::on_monitor(1920, 1080, 2, false, u32::MAX),
            ScaledResolution::new(1920, 1080, 2, false),
            "a monitor height that makes no sense counts as 1080"
        );
    }

    /// A monitor with fewer lines than any has (a virtual display that reports one pixel) is none
    /// to ask: by its height the GUI would shrink to nothing.
    #[test]
    fn a_monitor_too_small_to_be_one_counts_as_none() {
        for size in [
            (1, 1),
            (1, 1080),
            (1920, 1),
            (16, 9),
            (320, 200),
            (320, 239),
            (239, 320),
            (1920, 239),
        ] {
            assert_eq!(gui_monitor_height(Some(size)), 1080, "{size:?}");
        }
        for (size, height) in [
            ((320, 240), 240),
            ((240, 320), 240),
            ((640, 480), 480),
            ((1024, 600), 600),
        ] {
            assert_eq!(gui_monitor_height(Some(size)), height, "{size:?}");
        }
        assert_eq!(
            ScaledResolution::on_monitor(854, 480, 0, false, gui_monitor_height(Some((1, 1)))),
            ScaledResolution::new(854, 480, 0, false)
        );
    }

    /// A small deterministic generator for the cursor tests.
    struct Lcg(u64);

    impl Lcg {
        fn below(&mut self, n: u32) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) % u64::from(n.max(1))) as u32
        }
    }

    /// The mouse hits what is drawn. For random windows on random monitors at every setting, and
    /// random GUI rectangles (buttons and slots are whole GUI pixels): the physical pixels the
    /// rectangle is drawn on, at its corners and centre, map into it, and the pixels just outside
    /// its edges map outside. "Drawn on" is the rasteriser's rule: the pixel's centre is inside.
    #[test]
    fn the_cursor_hits_the_rectangle_drawn_under_it_at_every_scale() {
        use crate::widget::Rect;
        let mut random = Lcg(0x5eed);
        let mut fractional = 0;
        for round in 0..4_000 {
            let monitor = [720, 768, 900, 1024, 1200, 1440, 1600, 1800, 2160, 2880]
                [random.below(10) as usize];
            let (w, h) = if round % 4 == 0 {
                (monitor * 16 / 9, monitor)
            } else {
                (320 + random.below(monitor * 2), 240 + random.below(monitor))
            };
            let gui_scale = SETTINGS[random.below(4) as usize];
            let r = ScaledResolution::on_monitor(w, h, gui_scale, random.below(2) == 1, monitor);
            let s = r.pixel_scale();
            fractional += usize::from(r.is_fractional());
            let (sw, sh) = (r.scaled_width(), r.scaled_height());
            let width = 4 + random.below((sw as u32 - 4).min(200)) as i32;
            let height = 4 + random.below((sh as u32 - 4).min(60)) as i32;
            let rect = Rect::new(
                random.below((sw - width).max(0) as u32 + 1) as i32,
                random.below((sh - height).max(0) as u32 + 1) as i32,
                width,
                height,
            );
            // The first physical pixel whose centre is at or past GUI coordinate `g`.
            let first = |g: i32| (f64::from(g) * s - 0.5 - 1e-9).ceil() as i32;
            let (x0, x1) = (first(rect.x), first(rect.right()) - 1);
            let (y0, y1) = (first(rect.y), first(rect.bottom()) - 1);
            let what = format!("{w}x{h} on {monitor}, guiScale {gui_scale}, {rect:?}");
            let hit = |px: i32, py: i32| {
                let (gx, gy) = r.cursor_to_gui(f64::from(px), f64::from(py));
                rect.contains(gx, gy)
            };
            let (w, h) = (w as i32, h as i32);
            let (x1, y1) = (x1.min(w - 1), y1.min(h - 1));
            let (cx, cy) = ((x0 + x1) / 2, (y0 + y1) / 2);
            for (px, py) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1), (cx, cy)] {
                assert!(hit(px, py), "{what}: pixel ({px}, {py}) misses");
            }
            for (px, py, in_window) in [
                (x0 - 1, cy, x0 > 0),
                (x1 + 1, cy, x1 < w - 1),
                (cx, y0 - 1, y0 > 0),
                (cx, y1 + 1, y1 < h - 1),
            ] {
                assert!(
                    !in_window || !hit(px, py),
                    "{what}: pixel ({px}, {py}) hits"
                );
            }
            // The sliders' finer x is the same cursor before rounding down.
            let px = random.below(w as u32) as i32;
            let precise = r.cursor_to_gui_precise_x(f64::from(px)).expect("a window");
            assert_eq!(
                precise.floor() as i32,
                r.cursor_to_gui(f64::from(px), 0.0).0,
                "{what}: precise x at {px}"
            );
        }
        assert!(fractional > 1_500, "only {fractional} fractional scales");
    }

    /// On a 1080-line monitor the cursor is vanilla's `x * scaledWidth / displayWidth`, rounding
    /// and all.
    #[test]
    fn on_a_1080_line_monitor_the_cursor_is_vanillas_integer_rule() {
        for (w, h) in [
            (1920u32, 1080u32),
            (1921, 1081),
            (1280, 601),
            (1366, 705),
            (1000, 800),
        ] {
            for gui_scale in SETTINGS {
                let r = ScaledResolution::on_monitor(w, h, gui_scale, false, 1080);
                let (dw, dh) = (w as i32, h as i32);
                for px in (0..dw).step_by(13) {
                    for py in (0..dh).step_by(17) {
                        let event_y = dh - 1 - py;
                        let want = (
                            px * r.scaled_width() / dw,
                            r.scaled_height() - event_y * r.scaled_height() / dh - 1,
                        );
                        assert_eq!(r.cursor_to_gui(f64::from(px), f64::from(py)), want);
                        assert_eq!(
                            r.lwjgl_to_chat(px, event_y),
                            (px / r.scale_factor(), event_y / r.scale_factor())
                        );
                    }
                }
            }
        }
    }

    /// The chat measures the cursor up from the bottom of the scaled surface: on a monitor of any
    /// height the same GUI pixel as the one drawn there, and at 1080 lines (a window that divides
    /// evenly) the same numbers as vanilla's division.
    #[test]
    fn the_chat_cursor_is_the_gui_pixel_counted_from_the_bottom() {
        for (w, h, monitor) in [
            (2560u32, 1440u32, 1440u32),
            (2560, 1377, 1440),
            (1920, 1080, 2160),
        ] {
            for gui_scale in SETTINGS {
                let r = ScaledResolution::on_monitor(w, h, gui_scale, false, monitor);
                for px in (0..w as i32).step_by(31) {
                    for py in (0..h as i32).step_by(29) {
                        let event_y = h as i32 - 1 - py;
                        let (x, up) = r.lwjgl_to_chat(px, event_y);
                        let (gx, gy) = r.cursor_to_gui(f64::from(px), f64::from(py));
                        assert_eq!((x, r.scaled_height() - 1 - up), (gx, gy));
                    }
                }
            }
        }
        // 1440p Normal is 1080p Normal magnified: the same GUI pixel gives the same answer.
        let small = ScaledResolution::new(1920, 1080, 2, false);
        let large = ScaledResolution::on_monitor(2560, 1440, 2, false, 1440);
        for gx in (0..960).step_by(7) {
            for gy in (0..540).step_by(5) {
                // The physical pixel at the GUI pixel's centre, on each monitor.
                let at = |s: f64, g: i32| ((f64::from(g) + 0.5) * s).floor() as i32;
                let s = small.lwjgl_to_chat(at(2.0, gx), 1080 - 1 - at(2.0, gy));
                let l = large.lwjgl_to_chat(at(8.0 / 3.0, gx), 1440 - 1 - at(8.0 / 3.0, gy));
                assert_eq!(s, l, "GUI pixel ({gx}, {gy})");
            }
        }
    }

    /// One GUI pixel is exactly `pixel_scale` physical pixels on every monitor, and a surface at
    /// another setting drawn into it lands on the pixels it would use on its own.
    #[test]
    fn the_projection_and_the_surface_transform_are_exact_on_every_monitor() {
        if !exact_ortho() {
            eprintln!("SKIP: MC_NW_TEXT_ORTHO=0");
            return;
        }
        for (w, h, monitor) in [
            (2560u32, 1440u32, 1440u32),
            (2560, 1377, 1440),
            (1280, 720, 720),
            (1366, 768, 768),
            (1920, 1200, 1200),
            (3440, 1440, 1440),
            (3840, 2160, 2160),
        ] {
            for gui_scale in SETTINGS {
                let r = ScaledResolution::on_monitor(w, h, gui_scale, false, monitor);
                let m = r.ortho();
                let px = |x: f32, y: f32| {
                    let nx = f64::from(m[0][0] * x + m[3][0]);
                    let ny = f64::from(m[1][1] * y + m[3][1]);
                    (
                        (nx + 1.0) / 2.0 * f64::from(w),
                        (1.0 - ny) / 2.0 * f64::from(h),
                    )
                };
                for g in [0.0f32, 1.0, 17.0, 100.0, 333.0] {
                    let (x, y) = px(g, g);
                    let want = f64::from(g) * r.pixel_scale();
                    assert!(
                        (x - want).abs() < 3e-3 && (y - want).abs() < 3e-3,
                        "{w}x{h} on {monitor}, {gui_scale}: GUI {g} -> ({x}, {y}), want {want}"
                    );
                }
                for other in SETTINGS {
                    let local = ScaledResolution::on_monitor(w, h, other, false, monitor);
                    let [x, y] = local.transform_to(r).apply([30.0, 70.0]);
                    let (x, y) = px(x, y);
                    assert!(
                        (x - 30.0 * local.pixel_scale()).abs() < 3e-3
                            && (y - 70.0 * local.pixel_scale()).abs() < 3e-3,
                        "{w}x{h} on {monitor}: {other} drawn into {gui_scale}"
                    );
                }
            }
        }
    }

    /// The whole point of the scaled surface: it never gets smaller than 320x240 unless the
    /// window itself is.
    #[test]
    fn auto_scaling_never_goes_below_the_floor() {
        for w in [320u32, 640, 800, 1024, 1280, 1366, 1600, 1920, 2560, 3840] {
            for h in [240u32, 480, 600, 720, 768, 900, 1080, 1440, 2160] {
                let r = ScaledResolution::new(w, h, 0, false);
                assert!(
                    r.scaled_width() >= MIN_SCALED_WIDTH.min(w as i32),
                    "{w}x{h} -> {}",
                    r.scaled_width()
                );
                assert!(
                    r.scaled_height() >= MIN_SCALED_HEIGHT.min(h as i32),
                    "{w}x{h} -> {}",
                    r.scaled_height()
                );
                assert!(r.scale_factor() >= 1);
            }
        }
    }
}
