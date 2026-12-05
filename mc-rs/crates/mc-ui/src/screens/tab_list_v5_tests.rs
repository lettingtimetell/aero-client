//! 1.7.10's player-list grid against java17 `GuiIngame.renderGameOverlay:388-483`.

use std::cell::Cell;

use super::*;
use crate::screens::tab_list::TabListStyle;
use crate::widget::test_support::uniform_font;

fn cell(name: &str, ping_ms: i32) -> TabCellV5 {
    TabCellV5 {
        name: name.to_owned(),
        score: None,
        ping_ms,
    }
}

/// The top-left corner of every `icons.png` quad, in draw order.
fn icon_corners(d: &DrawList) -> Vec<(i32, i32)> {
    let icons = UiTexture::icons();
    let mut corners = Vec::new();
    for batch in d.batches().iter().filter(|b| &b.texture == icons) {
        for quad in d.vertices()[batch.range.clone()].chunks(6) {
            let x = quad.iter().map(|v| v.pos[0]).fold(f32::MAX, f32::min);
            let y = quad.iter().map(|v| v.pos[1]).fold(f32::MAX, f32::min);
            corners.push((x as i32, y as i32));
        }
    }
    corners
}

#[test]
fn the_grid_grows_columns_until_none_holds_more_than_twenty() {
    let grid = |max| {
        let g = TabGridV5::for_max_players(max);
        (g.columns, g.rows, g.column_width)
    };
    assert_eq!(grid(20), (1, 20, 150));
    assert_eq!(grid(21), (2, 11, 150));
    assert_eq!(grid(60), (3, 20, 100));
    assert_eq!(grid(100), (5, 20, 60));
    assert_eq!(grid(255), (13, 20, 23));
    assert_eq!(grid(0), (1, 0, 150));
}

fn overlay_with(cells: Vec<TabCellV5>) -> TabListOverlay {
    let mut overlay = TabListOverlay::default();
    overlay.refresh_v5((1, 1, 0), || cells);
    overlay
}

#[test]
fn players_fill_the_cells_row_by_row_in_arrival_order() {
    let mut font = uniform_font();
    let overlay = overlay_with((0..4).map(|i| cell(&format!("p{i}"), 10)).collect());
    let mut d = DrawList::new();
    // 60 slots: 3 columns of 100, centred in 854: left = (854 - 300) / 2 = 277.
    overlay.draw_v5(&mut d, &mut font, 854, 60);
    assert_eq!(
        icon_corners(&d),
        [
            (277 + 88, 10),
            (377 + 88, 10),
            (477 + 88, 10),
            (277 + 88, 19)
        ]
    );
}

#[test]
fn players_past_the_maximum_are_not_drawn() {
    let mut font = uniform_font();
    let overlay = overlay_with((0..5).map(|i| cell(&format!("p{i}"), 10)).collect());
    let mut d = DrawList::new();
    overlay.draw_v5(&mut d, &mut font, 854, 3);
    assert_eq!(icon_corners(&d).len(), 3);
}

#[test]
fn the_latency_follows_the_tab_list_mods_style() {
    let mut font = uniform_font();
    for (ping, icons) in [
        (TabPing::Bars, 2),
        (TabPing::Numbers, 0),
        (TabPing::Hidden, 0),
    ] {
        let mut overlay = overlay_with(vec![cell("a", 50), cell("b", -1)]);
        overlay.style = TabListStyle {
            ping,
            ..TabListStyle::VANILLA
        };
        let mut d = DrawList::new();
        overlay.draw_v5(&mut d, &mut font, 854, 20);
        assert_eq!(icon_corners(&d).len(), icons, "{ping:?}");
    }
}

/// The x of every vertex drawn in `rgb` (the text itself, not its darker shadow).
fn xs_in(d: &DrawList, rgb: u32) -> Vec<f32> {
    let want = [
        ((rgb >> 16) & 0xFF) as f32 / 255.0,
        ((rgb >> 8) & 0xFF) as f32 / 255.0,
        (rgb & 0xFF) as f32 / 255.0,
    ];
    d.vertices()
        .iter()
        .filter(|v| (0..3).all(|k| (v.color[k] - want[k]).abs() < 1e-3))
        .map(|v| v.pos[0])
        .collect()
}

/// java17 leaves the score 5 pixels before the 10-pixel icon. Latency numbers are wider (a
/// four-digit one is 23 pixels here), so the score moves left to keep that gap instead of
/// running under them; with the icon it stays where java17 puts it.
#[test]
fn latency_numbers_push_the_score_left_instead_of_covering_it() {
    let mut font = uniform_font();
    // One column of 150 for 20 slots, centred in 854.
    let left = (854 - 150) / 2;
    let scored = TabCellV5 {
        name: "Ava".to_owned(),
        score: Some("\u{a7}e20".to_owned()),
        ping_ms: 1_234,
    };
    let draw = |ping: TabPing, font: &mut FontRenderer| {
        let mut overlay = overlay_with(vec![scored.clone()]);
        overlay.style = TabListStyle {
            ping,
            ..TabListStyle::VANILLA
        };
        let mut d = DrawList::new();
        overlay.draw_v5(&mut d, font, 854, 20);
        d
    };
    let max = |xs: &[f32]| xs.iter().copied().fold(f32::MIN, f32::max);
    let min = |xs: &[f32]| xs.iter().copied().fold(f32::MAX, f32::min);

    let bars = draw(TabPing::Bars, &mut font);
    let score = xs_in(&bars, 0xFFFF55);
    assert!(!score.is_empty(), "the yellow score is drawn");
    assert!(
        max(&score) <= (left + 150 - 17) as f32,
        "java17: the score ends at x + width - 17"
    );

    let numbers = draw(TabPing::Numbers, &mut font);
    let score = xs_in(&numbers, 0xFFFF55);
    // 1234 ms is written in dark red (a second or more).
    let latency = xs_in(&numbers, 0xAA0000);
    assert!(!score.is_empty() && !latency.is_empty());
    assert!(
        max(&score) + 5.0 <= min(&latency),
        "the score ends 5 pixels before the latency: {} vs {}",
        max(&score),
        min(&latency)
    );
    assert!(
        max(&latency) <= (left + 150 - 2) as f32,
        "the latency stays inside the plate, against the icon's right edge"
    );
}

/// java17 lets a long name run under the ping icon. A latency number would cover it with text,
/// so with numbers the name is cut to end 2 pixels before its cell's number, the space 1.8.9
/// leaves; with the icon it is drawn whole, as in java17.
#[test]
fn a_long_name_stops_before_its_latency_number() {
    let mut font = uniform_font();
    let left = (854 - 150) / 2;
    // 30 aqua letters: 150 pixels, the whole cell.
    let long = TabCellV5 {
        name: format!("\u{a7}b{}", "a".repeat(30)),
        score: None,
        ping_ms: 1_234,
    };
    let draw = |ping: TabPing, font: &mut FontRenderer| {
        let mut overlay = overlay_with(vec![long.clone()]);
        overlay.style = TabListStyle {
            ping,
            ..TabListStyle::VANILLA
        };
        let mut d = DrawList::new();
        overlay.draw_v5(&mut d, font, 854, 20);
        d
    };
    let max = |xs: &[f32]| xs.iter().copied().fold(f32::MIN, f32::max);
    let min = |xs: &[f32]| xs.iter().copied().fold(f32::MAX, f32::min);

    let numbers = draw(TabPing::Numbers, &mut font);
    let name = xs_in(&numbers, 0x55FFFF);
    let latency = xs_in(&numbers, 0xAA0000);
    // A glyph's quad stops 1.01 pixels short of its advance, so the name and its shadow (a
    // pixel to the right) end there.
    let name_end = max(&name) + 1.01;
    assert!(
        min(&latency) - name_end >= 2.0,
        "the name ends at {name_end}, its latency starts at {}: 2 pixels apart at least",
        min(&latency)
    );
    assert!(max(&name) > (left + 110) as f32, "only the end is cut");

    let bars = draw(TabPing::Bars, &mut font);
    assert!(
        max(&xs_in(&bars, 0x55FFFF)) > (left + 140) as f32,
        "java17: the whole name, under the icon"
    );
}

/// A score pushed left by wide latency numbers needs java17's room at its new place: a name
/// that leaves room before the icon (115 < 123 pixels) can leave none before the numbers.
#[test]
fn a_score_pushed_left_still_needs_room_after_the_name() {
    let mut font = uniform_font();
    let cell = |letters: usize| TabCellV5 {
        name: "a".repeat(letters),
        score: Some("\u{a7}e20".to_owned()),
        ping_ms: 1_234,
    };
    let score_drawn = |cell: TabCellV5, ping: TabPing, font: &mut FontRenderer| {
        let mut overlay = overlay_with(vec![cell]);
        overlay.style = TabListStyle {
            ping,
            ..TabListStyle::VANILLA
        };
        let mut d = DrawList::new();
        overlay.draw_v5(&mut d, font, 854, 20);
        !xs_in(&d, 0xFFFF55).is_empty()
    };
    let grid = TabGridV5::for_max_players(20);
    // 23 letters are 115 pixels: room before the icon, none before 23 pixels of numbers.
    assert!(grid.has_score_room(font.string_width(&"a".repeat(23))));
    assert!(score_drawn(cell(23), TabPing::Bars, &mut font));
    assert!(!score_drawn(cell(23), TabPing::Numbers, &mut font));
    // 20 letters (100 pixels) leave room in both.
    assert!(score_drawn(cell(20), TabPing::Numbers, &mut font));
}

/// java17's room rule ignores the score's own width, so a wide score pushed left by latency
/// numbers could still sit on the end of its name: it is drawn only if it starts at least 2
/// pixels after the name. With the icon, java17's rule alone decides, as in java17.
#[test]
fn a_pushed_score_starts_at_least_two_pixels_after_its_name() {
    let mut font = uniform_font();
    let left = (854 - 150) / 2;
    let score_xs = |name: &str, ping: TabPing, font: &mut FontRenderer| {
        let mut overlay = overlay_with(vec![TabCellV5 {
            name: name.to_owned(),
            // Seven digits: 35 pixels.
            score: Some("\u{a7}e1234567".to_owned()),
            ping_ms: 1_234,
        }]);
        overlay.style = TabListStyle {
            ping,
            ..TabListStyle::VANILLA
        };
        let mut d = DrawList::new();
        overlay.draw_v5(&mut d, font, 854, 20);
        xs_in(&d, 0xFFFF55)
    };
    // 20 slots: a 1234 ms number is 23 pixels, so the score ends at 148 - 23 - 5 = 120 and
    // starts at 85. A letter is 5 pixels here, a space 4.
    for (name, width, drawn) in [
        ("aaaaa aaaaa aaaaa", 83, true),  // ends 2 pixels before the score
        ("aaaaaaaa aaaaaaaa", 84, false), // 1 pixel
        ("aaaaaaaaaaaaaaaaaaaa", 100, false), // under it
    ] {
        assert_eq!(font.string_width(name), width);
        assert!(
            score_has_room(120, width),
            "{name}: java17's room at the pushed place"
        );
        let numbers = score_xs(name, TabPing::Numbers, &mut font);
        assert_eq!(!numbers.is_empty(), drawn, "{name}");
        if drawn {
            let first = numbers.iter().copied().fold(f32::MAX, f32::min);
            assert_eq!(first, (left + 85) as f32, "{name}");
        }
        // The icon: java17's rule alone, even where the score (from 133 - 35 = 98) covers
        // the name's end.
        assert!(
            !score_xs(name, TabPing::Bars, &mut font).is_empty(),
            "{name}: bars"
        );
    }
}

/// java17's cells shrink with the slots: past 100 slots a latency number would leave the names a
/// few letters, so with the `tab_list` mod's numbers on, such cells draw java17's bars instead,
/// exactly as the bars style does. Only the cell width decides, never the pings.
#[test]
fn cells_too_narrow_for_numbers_draw_the_bars() {
    let mut font = uniform_font();
    let draw = |max: u8, ping: TabPing, ping_ms: i32, font: &mut FontRenderer| {
        let mut overlay = overlay_with(
            (0..max)
                .map(|i| TabCellV5 {
                    name: format!("p{i}"),
                    score: Some("\u{a7}e7".to_owned()),
                    ping_ms,
                })
                .collect(),
        );
        overlay.style = TabListStyle {
            ping,
            ..TabListStyle::VANILLA
        };
        let mut d = DrawList::new();
        overlay.draw_v5(&mut d, font, 854, max);
        d
    };
    for ping_ms in [0, 345, 32_767] {
        // From 101 slots the cells are 50 pixels or narrower: a `999ms` number (19 pixels here)
        // would leave a name 27.
        for max in [101u8, 120, 200, 255] {
            let numbers = draw(max, TabPing::Numbers, ping_ms, &mut font);
            let bars = draw(max, TabPing::Bars, ping_ms, &mut font);
            assert!(
                numbers.vertices() == bars.vertices() && numbers.batches() == bars.batches(),
                "max {max}, {ping_ms} ms: the bars, as the bars style draws them"
            );
        }
        // 100 slots: 60-pixel cells leave it 37, so the numbers stay, five-digit ones too.
        let numbers = draw(100, TabPing::Numbers, ping_ms, &mut font);
        assert!(icon_corners(&numbers).is_empty(), "{ping_ms} ms: no bars");
        assert!(
            !xs_in(&numbers, ping_number_color(ping_ms) as u32).is_empty(),
            "{ping_ms} ms: the numbers"
        );
    }
}

#[test]
fn a_score_needs_more_than_five_pixels_of_room() {
    let grid = TabGridV5::for_max_players(20);
    // (150 - 17) - (w + 5) > 5  <=>  w < 123.
    assert!(grid.has_score_room(122));
    assert!(!grid.has_score_room(123));
}

#[test]
fn cells_are_rebuilt_only_when_their_inputs_change() {
    let mut overlay = TabListOverlay::default();
    let builds = Cell::new(0);
    let build = || {
        builds.set(builds.get() + 1);
        vec![cell("a", 1)]
    };
    overlay.refresh_v5((1, 1, 20), build);
    assert_eq!(overlay.cells_v5().len(), 1);
    overlay.refresh_v5((1, 1, 20), build);
    assert_eq!(builds.get(), 1);
    overlay.refresh_v5((2, 1, 20), build);
    overlay.refresh_v5((2, 1, 21), build);
    assert_eq!(builds.get(), 3);
    overlay.clear_v5();
    assert!(overlay.cells_v5().is_empty());
    overlay.refresh_v5((2, 1, 21), build);
    assert_eq!(builds.get(), 4);
}

/// The scores' color is built into the cells, so the health colors' switch and, while it is
/// on, the max health they compare with rebuild them as well. Off, a max health change costs
/// nothing.
#[test]
fn cells_are_rebuilt_when_the_health_colors_change() {
    let mut overlay = TabListOverlay::default();
    let builds = Cell::new(0);
    let build = || {
        builds.set(builds.get() + 1);
        vec![cell("a", 1)]
    };
    overlay.refresh_v5((1, 1, 20), build);
    overlay.set_max_health(30.0);
    overlay.refresh_v5((1, 1, 20), build);
    assert_eq!(builds.get(), 1, "off: the max health is not an input");
    overlay.style.health_colors = true;
    overlay.refresh_v5((1, 1, 20), build);
    assert_eq!(builds.get(), 2, "switched on");
    overlay.refresh_v5((1, 1, 20), build);
    assert_eq!(builds.get(), 2);
    overlay.set_max_health(20.0);
    overlay.refresh_v5((1, 1, 20), build);
    assert_eq!(builds.get(), 3, "a new max health");
    overlay.style.health_colors = false;
    overlay.refresh_v5((1, 1, 20), build);
    assert_eq!(builds.get(), 4, "switched off");
}
