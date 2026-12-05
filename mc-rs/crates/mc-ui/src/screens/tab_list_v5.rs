//! Minecraft 1.7.10's player list. A child of `tab_list`, for its helpers and the overlay's state.
//!
//! java17 `GuiIngame.renderGameOverlay` (`client/gui/GuiIngame.java:388-483`) draws a grid with
//! one cell per slot of the server's maximum player count (`S01PacketJoinGame`): columns are
//! added until no column holds more than 20 rows, each column is `300 / columns` wide (at most
//! 150), and cells fill **row by row** across the columns. The players fill the first cells in
//! the order their `S38PacketPlayerListItem` added them (no sorting), each as its team-formatted
//! name, the list objective's score in yellow when there is room, and the ping bars. No heads,
//! header or footer: 1.8.9's `GuiPlayerTabOverlay` sorts, sizes the grid by the players and
//! draws all three.
//!
//! The `tab_list` mod's style applies as in 1.8.9: the backdrop and cell colours with their
//! alpha factor, the latency as bars, numbers or nothing, and the scores' health colors.

use super::{
    ping_number_color, ping_number_text, ping_sprite_row, scaled_alpha, TabListOverlay, TabPing,
    PING_TEXT_SCALE,
};
use crate::font::FontRenderer;
use crate::widget::draw::{DrawList, UiTexture};
use crate::widget::Transform;

/// One player's cell: what java17 draws for one `GuiPlayerInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabCellV5 {
    /// `ScorePlayerTeam.formatPlayerName(team, name)`.
    pub name: String,
    /// The list objective's score as drawn (`§e` and the points, or
    /// [`super::score_color_code`]'s health color and the points), when there is a list
    /// objective and room for it ([`TabGridV5::has_score_room`]).
    pub score: Option<String>,
    /// `GuiPlayerInfo.responseTime`, in milliseconds.
    pub ping_ms: i32,
}

/// The grid java17 sizes from the maximum player count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabGridV5 {
    /// Number of cells: the server's maximum player count.
    pub cells: i32,
    /// Columns.
    pub columns: i32,
    /// Rows per column.
    pub rows: i32,
    /// One column's width in pixels.
    pub column_width: i32,
}

impl TabGridV5 {
    /// java17 `GuiIngame.renderGameOverlay:395-405`.
    #[must_use]
    pub fn for_max_players(max_players: u8) -> TabGridV5 {
        let cells = i32::from(max_players);
        let mut rows = cells;
        let mut columns = 1;
        while rows > 20 {
            columns += 1;
            rows = (cells + columns - 1) / columns;
        }
        TabGridV5 {
            cells,
            columns,
            rows,
            column_width: (300 / columns).min(150),
        }
    }

    /// Whether a name `name_width` pixels wide leaves room for the score: java17 draws it only
    /// when `(x + width - 12 - 5) - (x + name_width + 5) > 5`.
    #[must_use]
    pub const fn has_score_room(&self, name_width: i32) -> bool {
        score_has_room(self.column_width - 12 - 5, name_width)
    }
}

/// java17's ping icon: 10 pixels wide, its right edge one pixel inside the cell's plate (which
/// stops a pixel short of the next column), at `x + width - 12`.
const ICON_WIDTH: i32 = 10;

/// The pixels kept clear after a name when latency numbers are drawn, the space 1.8.9's list
/// leaves between its names and numbers: a name that would reach its number is cut to end that
/// far before it, and a score the numbers push left must start that far after it.
const NAME_GAP: i32 = 2;

/// The least room a name must keep before a latency number for the `tab_list` mod's numbers to
/// be drawn. java17's cells are `300 / columns` pixels wide, so past 100 slots (with the jar's
/// font) a number would leave the names a few letters, or none: such cells draw the bars
/// instead.
const NUMBERS_NAME_ROOM: i32 = 30;

/// The number that room is measured against, a typical latency. Only the cell width decides,
/// so a list doesn't switch between bars and numbers as the pings gain or lose digits.
const NUMBERS_REFERENCE: &str = "999ms";

/// Whether cells `column_width` pixels wide leave a name [`NUMBERS_NAME_ROOM`] pixels before a
/// [`NUMBERS_REFERENCE`] number, placed and spaced as `draw_v5` places them.
fn numbers_fit(font: &FontRenderer, column_width: i32) -> bool {
    let number = (font.string_width(NUMBERS_REFERENCE) as f32 * PING_TEXT_SCALE).ceil() as i32;
    column_width - 2 - number - NAME_GAP >= NUMBERS_NAME_ROOM
}

/// java17's room rule for a score whose right edge is `score_right` pixels into the cell:
/// `var28 - var27 > 5` (`GuiIngame.java:434`), with `var27` five pixels past the name.
const fn score_has_room(score_right: i32, name_width: i32) -> bool {
    score_right - (name_width + 5) > 5
}

/// The 1.7.10 list's cells and the inputs they were built from.
#[derive(Debug, Clone, Default)]
pub(super) struct TabCacheV5 {
    key: Option<(u64, u64, u8)>,
    /// [`TabListOverlay::health_reference`]'s bits when the cells were built: the scores'
    /// color depends on it.
    health: Option<u32>,
    cells: Vec<TabCellV5>,
}

impl TabListOverlay {
    /// Keep the 1.7.10 cells for the inputs named by `key` (the caller's player-list and
    /// scoreboard revisions, and the maximum player count) and for the scores' color
    /// ([`Self::health_reference`], which `build` colors the scores with): `build` runs only
    /// when one of them changed since the last call, so an unchanged list costs no formatting.
    pub fn refresh_v5(&mut self, key: (u64, u64, u8), build: impl FnOnce() -> Vec<TabCellV5>) {
        let health = self.health_reference().map(f32::to_bits);
        if self.v5.key != Some(key) || self.v5.health != health {
            self.v5.cells = build();
            self.v5.key = Some(key);
            self.v5.health = health;
        }
    }

    /// The cells [`Self::refresh_v5`] last built.
    #[must_use]
    pub fn cells_v5(&self) -> &[TabCellV5] {
        &self.v5.cells
    }

    /// Forget the cached cells (a new connection).
    pub fn clear_v5(&mut self) {
        self.v5 = TabCacheV5::default();
    }

    /// Draw 1.7.10's player list for a screen `width` GUI pixels wide: the grid for
    /// `max_players`, the cells [`Self::refresh_v5`] built in its first slots. java17
    /// `GuiIngame.renderGameOverlay:388-483`.
    ///
    /// The cells keep java17's fixed width, so the `tab_list` mod's latency numbers, wider than
    /// the 10-pixel icon, push the scores left by the widest one instead of covering them
    /// (1.8.9's columns grow instead); a pushed score is drawn only with java17's room next to
    /// its name, starting at least 2 pixels after it. Cells too narrow to leave a name room
    /// before a number draw the bars instead.
    pub fn draw_v5(&self, d: &mut DrawList, font: &mut FontRenderer, width: i32, max_players: u8) {
        let cells = &self.v5.cells;
        let style = self.style;
        let grid = TabGridV5::for_max_players(max_players);
        // The mod's numbers, or java17's bars in cells too narrow for them (`numbers_fit`):
        // drawn exactly as the bars style draws them.
        let ping = match style.ping {
            TabPing::Numbers if !numbers_fit(font, grid.column_width) => TabPing::Bars,
            ping => ping,
        };
        let left = (width - grid.columns * grid.column_width) / 2;
        let top = 10;
        d.rect(
            left - 1,
            top - 1,
            left + grid.column_width * grid.columns,
            top + 9 * grid.rows,
            scaled_alpha(style.background_color, style.background),
        );
        let plate = scaled_alpha(style.row_color, style.background);
        let icons = UiTexture::icons();
        // The latency's column, right to left from the icon's right edge (`latency_right`
        // pixels into the cell): the icon's 10 pixels, or the widest latency number when that
        // is wider. The scores keep java17's 5-pixel gap before it
        // (`var28 = var22 + var46 - 12 - 5`, `GuiIngame.java:432`).
        let latency_right = grid.column_width - 2;
        // Each drawn cell's latency number, measured once here (numbers only); at most 255
        // cells, as many as the maximum player count.
        let mut number_widths = [0; u8::MAX as usize];
        let mut latency_width = ICON_WIDTH;
        if ping == TabPing::Numbers {
            let drawn = cells.iter().take(usize::from(max_players));
            for (cell, number_width) in drawn.zip(&mut number_widths) {
                let mut buf = [0u8; 24];
                *number_width = font.string_width(ping_number_text(&mut buf, cell.ping_ms));
                latency_width =
                    latency_width.max((*number_width as f32 * PING_TEXT_SCALE).ceil() as i32);
            }
        }
        let score_right = latency_right - latency_width - 5;
        for index in 0..grid.cells {
            let x = left + index % grid.columns * grid.column_width;
            let y = top + index / grid.columns * 9;
            d.rect(x, y, x + grid.column_width - 1, y + 8, plate);
            let Some(cell) = cells.get(index as usize) else {
                continue;
            };
            // X3's latency number for this cell, and where it starts.
            let mut buf = [0u8; 24];
            let latency = if ping == TabPing::Numbers {
                let text = ping_number_text(&mut buf, cell.ping_ms);
                let width = number_widths[index as usize] as f32 * PING_TEXT_SCALE;
                Some((text, (x + latency_right) as f32 - width))
            } else {
                None
            };
            // The name's width, for its cut and its score's room (numbers only).
            let name_width = latency.map(|_| font.string_width(&cell.name));
            // java17 never shortens a name: a long one runs under the ping icon. A number would
            // cover it with text, so a name that reaches its number is cut to end, shadow
            // included, `NAME_GAP` pixels before it. Italic and underlined names reach a pixel
            // further, still clear of the number. `drawn_width`: the name's width as drawn
            // (numbers only).
            let drawn_width = match latency.map(|(_, start)| start.floor() as i32 - x - NAME_GAP) {
                Some(room) if name_width.is_some_and(|width| width > room) => {
                    let name = font.trim_to_width(&cell.name, room);
                    font.draw_string_with_shadow(d, &name, x as f32, y as f32, 0x00FF_FFFF);
                    Some(font.string_width(&name))
                }
                _ => {
                    font.draw_string_with_shadow(d, &cell.name, x as f32, y as f32, 0x00FF_FFFF);
                    name_width
                }
            };
            if let Some(score) = &cell.score {
                let score_x = x + score_right - font.string_width(score);
                // The cell has java17's room at java17's place. A score pushed left by wider
                // latency numbers needs the same room where it is now, and must start
                // `NAME_GAP` pixels after the name as drawn: java17's rule ignores the score's
                // own width, so a wide score could sit on the end of the name.
                if latency_width == ICON_WIDTH
                    || name_width.zip(drawn_width).is_some_and(|(whole, drawn)| {
                        score_has_room(score_right, whole) && score_x - (x + drawn) >= NAME_GAP
                    })
                {
                    font.draw_string_with_shadow(d, score, score_x as f32, y as f32, 0x00FF_FFFF);
                }
            }
            if ping == TabPing::Bars {
                d.blit(
                    icons,
                    x + latency_right - ICON_WIDTH,
                    y,
                    0,
                    176 + ping_sprite_row(cell.ping_ms) * 8,
                    10,
                    8,
                );
            } else if let Some((text, text_x)) = latency {
                // X3: right-aligned against the icon's right edge, like 1.8.9's numbers.
                let text_y = y as f32 + (8.0 - 8.0 * PING_TEXT_SCALE) * 0.5;
                d.with_transform(
                    Transform::translate(text_x, text_y).then_scale(PING_TEXT_SCALE),
                    |d| {
                        font.draw_string_with_shadow(
                            d,
                            text,
                            0.0,
                            0.0,
                            ping_number_color(cell.ping_ms),
                        );
                    },
                );
            }
        }
    }
}

#[cfg(test)]
#[path = "tab_list_v5_tests.rs"]
mod tests;
