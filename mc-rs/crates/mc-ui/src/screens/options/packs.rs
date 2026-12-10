//! The resource-pack screen: two lists, available on the left and selected on the right.
//!
//! java: `client/gui/GuiScreenResourcePacks.java`, `GuiResourcePackAvailable.java`,
//! `GuiResourcePackSelected.java`, `ResourcePackListEntry.java`
//!
//! Vanilla moves packs through the icon controls and scrolls each list by dragging. The
//! *ordering semantics* have to be right:
//! the selected list is drawn top-to-bottom but applied bottom-to-top, so the pack at the top
//! of the right-hand column is the one that wins. Getting that backwards silently inverts every
//! texture override.
//!
//! # The search field (Aero's, not vanilla's)
//!
//! A field under the title filters both columns: a pack shows while every word of the query is
//! in its name or its description, ignoring case and `§` formatting codes. Typing always goes to
//! it (the screen has no other text input); Escape clears a query before it closes the screen,
//! and the `×` in the field clears it too. The filter only hides rows: moving a pack in or out,
//! its arrows and the order they change are vanilla's, over the whole lists, and Done saves the
//! whole selection. The field is drawn like the mod menu's search. The two lists start lower to
//! make room for it.

use std::time::Instant;

use mc_assets::{Language, PACK_FORMAT_1_8_9};
use mc_render::settings::GameSettings;

use crate::font::FontRenderer;
use crate::screen_stack::ScreenCtx;
use crate::screens::common::{draw_world_background, TITLE_COLOR};
use crate::screens::modmenu::paint::{black, white, Fill, Painter, Rect as PaintRect, Rgba};
use crate::screens::yes_no::YesNoScreen;
use crate::screens::Action;
use crate::widget::draw::{DrawList, Rect, UiTexture};
use crate::widget::keys::{self, Clipboard, Modifiers};
use crate::widget::{draw_centered_string, draw_string, Button, ScrollList, ScrollbarX, Transform};

/// One pack in either column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackEntry {
    /// The file name, which is what `options.txt` stores.
    pub name: String,
    /// The `pack.mcmeta` description.
    pub description: String,
    /// Whether its `pack_format` matches this client.
    pub compatible: bool,
    /// Declared pack format, when metadata supplied one. Needed to choose the old/new warning.
    pub pack_format: Option<i64>,
    /// Texture uploaded for the pack's root `pack.png`, or the default-pack fallback.
    pub icon: Option<UiTexture>,
    /// `ResourcePackListEntryDefault.func_148310_d()` is false: the built-in row is a permanent
    /// floor under the user's selected packs and has no arrow controls.
    builtin_default: bool,
}

impl PackEntry {
    /// A pack entry.
    #[must_use]
    pub fn new(name: impl Into<String>, description: impl Into<String>, compatible: bool) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            compatible,
            pack_format: None,
            icon: None,
            builtin_default: false,
        }
    }

    /// Vanilla's synthetic, permanently-selected `ResourcePackListEntryDefault` row.
    #[must_use]
    pub fn default_pack(description: impl Into<String>) -> Self {
        Self {
            name: "Default".to_owned(),
            description: description.into(),
            compatible: true,
            pack_format: Some(i64::from(PACK_FORMAT_1_8_9)),
            icon: None,
            builtin_default: true,
        }
    }

    /// Whether this is the synthetic built-in row, which must never reach `options.txt`.
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.builtin_default
    }

    fn has_controls(&self) -> bool {
        !self.builtin_default
    }

    /// Attach the declared pack format and derive compatibility from 1.8.9's exact format.
    #[must_use]
    pub fn with_pack_format(mut self, pack_format: i64) -> Self {
        self.pack_format = Some(pack_format);
        self.compatible = pack_format == i64::from(PACK_FORMAT_1_8_9);
        self
    }

    /// Attach the dynamic texture the resource-pack repository uploaded for `pack.png`.
    #[must_use]
    pub fn with_icon(mut self, icon: UiTexture) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Vanilla's normal-colour warning description for a pack from a different version.
    // java: ResourcePackListEntry.java:66
    #[must_use]
    pub fn description_line(&self, lang: &Language) -> String {
        if self.compatible {
            self.description.clone()
        } else {
            let age = if self
                .pack_format
                .is_some_and(|format| format > i64::from(PACK_FORMAT_1_8_9))
            {
                "resourcePack.incompatible.new"
            } else {
                "resourcePack.incompatible.old"
            };
            lang.tr(age).to_owned()
        }
    }
}

/// Which column a row lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackColumn {
    /// The left-hand "Available" list.
    Available,
    /// The right-hand "Selected" list.
    Selected,
}

/// The resource-pack screen.
#[derive(Debug)]
pub struct ResourcePacksScreen {
    /// Packs on disk but not enabled.
    pub available: Vec<PackEntry>,
    /// Enabled packs, **highest priority first** — the order the screen shows.
    pub selected: Vec<PackEntry>,
    /// Vanilla backs each column with its own `GuiSlot`.
    lists: [ScrollList; 2],
    open_folder: Button,
    done: Button,
    /// `gameSettings.touchscreen`: keeps every row's icon controls visible.
    touchscreen: bool,
    /// A world is loaded: the screen is drawn over it (the in-world gradient and see-through
    /// columns) instead of over dirt.
    in_world: bool,
    /// Vanilla substitutes the built-in pack's image when a pack has no readable `pack.png`.
    default_icon: Option<UiTexture>,
    /// The modal `GuiYesNo` shown before an incompatible pack can be enabled.
    confirmation: Option<PackConfirmation>,
    confirmation_text: ConfirmationText,
    screen_size: (i32, i32),
    /// Whether anything changed and the packs need reloading.
    pub dirty: bool,
    /// The search query ([`pack_matches`]): which packs the two columns show.
    search: String,
    /// Ctrl+A selected the whole query: the next character replaces it, Backspace clears it.
    search_selected: bool,
    /// For each column, the indices into it of the packs the search shows, in column order.
    shown: [Vec<usize>; 2],
    /// The search field, in GUI pixels (laid out by `init`).
    search_rect: Rect,
    /// When the screen was made: the caret's blink clock.
    opened_at: Instant,
}

#[derive(Debug)]
struct PackConfirmation {
    pack_name: String,
    dialog: YesNoScreen,
}

#[derive(Debug, Default)]
struct ConfirmationText {
    title: String,
    old: String,
    new: String,
    yes: String,
    no: String,
}

/// A column is 200 wide. java: `new GuiResourcePackAvailable(mc, 200, height, list)`
pub const COLUMN_WIDTH: i32 = 200;
/// A row is 36 tall. java: `ResourcePackListEntry` is 32 of content plus a 4-pixel gap.
pub const ROW_HEIGHT: i32 = 36;
/// `setHasListHeader(true, (int)(FONT_HEIGHT * 1.5F))`, with `FONT_HEIGHT == 9`.
pub const HEADER_PADDING: i32 = 13;
/// Width used by `trimStringToWidth` and `listFormattedStringToWidth` for pack text.
pub const PACK_TEXT_WIDTH: i32 = 157;
const DESCRIPTION_COLOR: i32 = 0x0080_8080;
const RESOURCE_PACKS_TEXTURE: &str = "textures/gui/resource_packs.png";
/// Java literal `-8978432`; note this is `0xFF770000`, not the audit prose's `0xFF700000`.
const INCOMPATIBLE_PLATE: u32 = 0xFF77_0000;
/// The search field's size and top edge, in GUI pixels: under the title (`y = 16`).
const SEARCH_WIDTH: i32 = 200;
const SEARCH_HEIGHT: i32 = 18;
const SEARCH_TOP: i32 = 27;
/// Where the two lists start: vanilla's `32`, moved down under the search field.
pub const LISTS_TOP: i32 = SEARCH_TOP + SEARCH_HEIGHT + 5;
/// The longest query, in characters (the mod menu's search allows as many).
pub const SEARCH_MAX_CHARS: usize = 40;

/// Whether `entry` shows for `query`: every whitespace-separated word of the query is in the
/// pack's name or its description, ignoring case and `§` formatting codes (vanilla's
/// `EnumChatFormatting.getTextWithoutFormattingCodes`). An empty query shows every pack.
#[must_use]
pub fn pack_matches(entry: &PackEntry, query: &str) -> bool {
    let query = crate::font::strip_formatting(query).to_lowercase();
    let mut words = query.split_whitespace().peekable();
    if words.peek().is_none() {
        return true;
    }
    let name = crate::font::strip_formatting(&entry.name).to_lowercase();
    let description = crate::font::strip_formatting(&entry.description).to_lowercase();
    words.all(|word| name.contains(word) || description.contains(word))
}

impl ResourcePacksScreen {
    /// A screen over the packs found on disk and the ones `options.txt` has enabled.
    ///
    /// `enabled` is `GameSettings::resource_packs`, which vanilla stores **lowest priority
    /// first** (it is applied in order, later packs overriding earlier ones). The right-hand
    /// column shows the reverse.
    #[must_use]
    pub fn new(found: Vec<PackEntry>, enabled: &[String]) -> Self {
        let mut selected = Vec::new();
        // Walk `enabled` backwards: the last entry is the highest priority, so it goes on top.
        for name in enabled.iter().rev() {
            if let Some(p) = found.iter().find(|p| &p.name == name) {
                selected.push(p.clone());
            }
        }
        let available: Vec<PackEntry> = found
            .into_iter()
            .filter(|p| !enabled.iter().any(|n| n == &p.name))
            .collect();
        // java: GuiScreenResourcePacks.initGui appends ResourcePackListEntryDefault after all
        // reversed user packs. Its metadata failure string is the exact fallback used by
        // ResourcePackListEntryDefault.func_148311_a; the client can replace it once it has read
        // the built-in pack metadata.
        selected.push(PackEntry::default_pack("\u{a7}cMissing pack.mcmeta :("));
        let mut lists = [
            Self::new_column_list(available.len()),
            Self::new_column_list(selected.len()),
        ];
        // The real dimensions arrive in `init`; keep the pre-layout lists harmless.
        lists[0].set_slot_x_bounds_from_left(0);
        lists[1].set_slot_x_bounds_from_left(0);
        let shown = [
            (0..available.len()).collect(),
            (0..selected.len()).collect(),
        ];
        Self {
            available,
            selected,
            lists,
            open_folder: Button::new(2, 0, 0, ""),
            done: Button::new(1, 0, 0, ""),
            touchscreen: false,
            in_world: false,
            default_icon: None,
            confirmation: None,
            confirmation_text: ConfirmationText::default(),
            screen_size: (0, 0),
            dirty: false,
            search: String::new(),
            search_selected: false,
            shown,
            search_rect: Rect::default(),
            opened_at: Instant::now(),
        }
    }

    /// Carry `GameSettings::touchscreen` into the row renderer.
    #[must_use]
    pub fn with_touchscreen(mut self, touchscreen: bool) -> Self {
        self.touchscreen = touchscreen;
        self
    }

    /// Whether a world is loaded: the screen and its incompatible-pack question are then drawn
    /// over it, the columns see-through, instead of over dirt.
    #[must_use]
    pub fn with_in_world(mut self, in_world: bool) -> Self {
        self.in_world = in_world;
        self
    }

    /// Supply the built-in resource pack's `pack.png` texture as the fallback for entries whose
    /// own image was absent or unreadable.
    #[must_use]
    pub fn with_default_icon(mut self, icon: UiTexture) -> Self {
        self.default_icon = Some(icon);
        self
    }

    /// Replace the built-in row's description with the default pack's `pack.mcmeta` text.
    #[must_use]
    pub fn with_default_description(mut self, description: impl Into<String>) -> Self {
        self.set_default_description(description);
        self
    }

    /// Replace the built-in row's description after construction.
    pub fn set_default_description(&mut self, description: impl Into<String>) {
        if let Some(entry) = self.selected.iter_mut().find(|entry| entry.is_default()) {
            entry.description = description.into();
        }
    }

    /// Replace the built-in fallback icon after the screen has been constructed.
    pub fn set_default_icon(&mut self, icon: Option<UiTexture>) {
        self.default_icon = icon;
    }

    /// Give the pack named `name` its icon, in whichever column holds it: the client loads
    /// `pack.png` images after the screen opens, and a row shows the default icon until its own
    /// arrives. `None` shows the default icon again. The built-in row is left alone.
    pub fn set_pack_icon(&mut self, name: &str, icon: Option<UiTexture>) {
        for entry in self.available.iter_mut().chain(self.selected.iter_mut()) {
            if entry.name == name && !entry.is_default() {
                entry.icon.clone_from(&icon);
            }
        }
    }

    /// Whether the incompatible-pack `GuiYesNo` currently owns input and drawing.
    #[must_use]
    pub fn confirmation_open(&self) -> bool {
        self.confirmation.is_some()
    }

    fn new_column_list(size: usize) -> ScrollList {
        let mut list = ScrollList::new(COLUMN_WIDTH, 0, 32, 0, ROW_HEIGHT);
        list.size = size;
        list.list_width = COLUMN_WIDTH;
        list.show_selection_box = false;
        list.scrollbar_placement = ScrollbarX::FromRight { inset: 6 };
        list.set_header(true, HEADER_PADDING);
        list
    }

    fn list(&self, column: PackColumn) -> &ScrollList {
        &self.lists[column as usize]
    }

    fn list_mut(&mut self, column: PackColumn) -> &mut ScrollList {
        &mut self.lists[column as usize]
    }

    /// The packs in one column.
    #[must_use]
    pub fn column(&self, column: PackColumn) -> &[PackEntry] {
        match column {
            PackColumn::Available => &self.available,
            PackColumn::Selected => &self.selected,
        }
    }

    /// The indices into [`Self::column`] of the packs the search shows, in the order drawn.
    #[must_use]
    pub fn shown(&self, column: PackColumn) -> &[usize] {
        &self.shown[column as usize]
    }

    /// Where pack `index` of `column` draws: its row among the packs the search shows. A pack
    /// the search hides has no row; it reports the row past the last one.
    #[must_use]
    pub fn row_rect(&self, column: PackColumn, index: usize) -> Rect {
        let shown = self.shown(column);
        let slot = shown
            .iter()
            .position(|&i| i == index)
            .unwrap_or(shown.len());
        self.list(column).slot_rect(slot)
    }

    /// The pack index a list row shows.
    fn pack_at_slot(&self, column: PackColumn, slot: usize) -> Option<usize> {
        self.shown(column).get(slot).copied()
    }

    /// The search query.
    #[must_use]
    pub fn search(&self) -> &str {
        &self.search
    }

    /// Whether a query is filtering the columns: Escape clears it before closing the screen.
    #[must_use]
    pub fn searching(&self) -> bool {
        !self.search.is_empty()
    }

    /// Replace the query and filter the columns again.
    pub fn set_search(&mut self, query: &str) {
        self.search.clear();
        self.search_selected = false;
        self.insert_search(query);
        self.refilter();
    }

    /// Scroll one column, clamped to its content.
    pub fn scroll_by(&mut self, column: PackColumn, pixels: i32) {
        self.list_mut(column).scroll_by(pixels);
    }

    /// The `resourcePacks` value to write back to `options.txt`, lowest priority first.
    #[must_use]
    pub fn to_settings_order(&self) -> Vec<String> {
        self.selected
            .iter()
            .rev()
            .filter(|p| !p.is_default())
            .map(|p| p.name.clone())
            .collect()
    }

    /// Write the current selection into `settings`.
    pub fn apply(&self, settings: &mut GameSettings) {
        settings.resource_packs = self.to_settings_order();
        settings.incompatible_resource_packs = self
            .selected
            .iter()
            .filter(|p| !p.is_default() && !p.compatible)
            .map(|p| p.name.clone())
            .collect();
    }

    /// Lay out.
    // java: GuiScreenResourcePacks.java:44
    pub fn init(&mut self, ctx: &ScreenCtx, lang: &Language) {
        let (w, h) = (ctx.width, ctx.height);
        self.screen_size = (w, h);
        self.confirmation_text = ConfirmationText {
            title: lang
                .tr("resourcePack.incompatible.confirm.title")
                .to_owned(),
            old: lang.tr("resourcePack.incompatible.confirm.old").to_owned(),
            new: lang.tr("resourcePack.incompatible.confirm.new").to_owned(),
            yes: lang.tr("gui.yes").to_owned(),
            no: lang.tr("gui.no").to_owned(),
        };
        if let Some(confirmation) = &mut self.confirmation {
            confirmation.dialog.resize(w, h);
        }
        // Vanilla places the two 200-wide columns either side of the centre with an 8 px gap,
        // from `y = 32`; they start under the search field here.
        self.search_rect = Rect::new(
            w / 2 - SEARCH_WIDTH / 2,
            SEARCH_TOP,
            SEARCH_WIDTH,
            SEARCH_HEIGHT,
        );
        let origins = [w / 2 - 4 - COLUMN_WIDTH, w / 2 + 4];
        for (list, origin) in self.lists.iter_mut().zip(origins) {
            list.set_dimensions(COLUMN_WIDTH, h, LISTS_TOP, h - 55 + 4);
            list.list_width = COLUMN_WIDTH;
            list.show_selection_box = false;
            list.scrollbar_placement = ScrollbarX::FromRight { inset: 6 };
            list.set_header(true, HEADER_PADDING);
            list.set_slot_x_bounds_from_left(origin);
            list.clamp_scroll();
        }
        self.open_folder = Button::sized(
            2,
            w / 2 - 154,
            h - 48,
            150,
            20,
            lang.tr("resourcePack.openFolder").to_owned(),
        );
        self.done = Button::sized(
            1,
            w / 2 + 4,
            h - 48,
            150,
            20,
            lang.tr("gui.done").to_owned(),
        );
    }

    /// Move a pack from available to selected, at the **top** (highest priority).
    // java: GuiScreenResourcePacks — the entry's right-arrow button
    pub fn enable(&mut self, index: usize) -> bool {
        if index >= self.available.len() {
            return false;
        }
        let p = self.available.remove(index);
        self.selected.insert(0, p);
        self.sync_sizes();
        true
    }

    /// Move a pack from selected back to available.
    pub fn disable(&mut self, index: usize) -> bool {
        if index >= self.selected.len() || !self.selected[index].has_controls() {
            return false;
        }
        let p = self.selected.remove(index);
        self.available.insert(0, p);
        self.sync_sizes();
        true
    }

    /// Move a selected pack one place up or down the priority order.
    pub fn reorder(&mut self, index: usize, up: bool) -> bool {
        if index >= self.selected.len() || !self.selected[index].has_controls() {
            return false;
        }
        let target = if up {
            if index == 0 {
                return false;
            }
            index - 1
        } else {
            if index + 1 >= self.selected.len() {
                return false;
            }
            index + 1
        };
        if !self.selected[target].has_controls() {
            return false;
        }
        self.selected.swap(index, target);
        self.dirty = true;
        true
    }

    fn sync_sizes(&mut self) {
        self.dirty = true;
        self.refilter();
    }

    /// Recompute which packs each column shows, and size its list to them.
    fn refilter(&mut self) {
        for column in [PackColumn::Available, PackColumn::Selected] {
            let c = column as usize;
            let shown: Vec<usize> = match column {
                PackColumn::Available => &self.available,
                PackColumn::Selected => &self.selected,
            }
            .iter()
            .enumerate()
            .filter(|(_, entry)| pack_matches(entry, &self.search))
            .map(|(index, _)| index)
            .collect();
            self.lists[c].size = shown.len();
            self.lists[c].clamp_scroll();
            self.shown[c] = shown;
        }
    }

    /// Which actionable 32-pixel icon square a point falls in, as the pack's index in its column.
    ///
    /// `GuiSlot` accepts two pixels to the left of the drawn row (`left..left + 2`) and passes a
    /// negative relative x to the entry. `ResourcePackListEntry` only applies an upper bound
    /// (`relativeX <= 32`), so those two pixels deliberately remain actionable here.
    #[must_use]
    pub fn hit(&self, x: i32, y: i32) -> Option<(PackColumn, usize)> {
        for column in [PackColumn::Available, PackColumn::Selected] {
            let list = self.list(column);
            if let Some(slot) = list.slot_index_at(x, y) {
                let Some(index) = self.pack_at_slot(column, slot) else {
                    continue;
                };
                if self.column(column)[index].has_controls() && x - list.slot_rect(slot).x <= 32 {
                    return Some((column, index));
                }
            }
        }
        None
    }

    // ---- the search field ------------------------------------------------------------------

    /// The `×` that clears the query, at the field's right end (GUI pixels).
    fn search_clear_rect(&self) -> Rect {
        let r = self.search_rect;
        Rect::new(r.right() - r.height, r.y, r.height, r.height)
    }

    /// Insert whole characters: vanilla's allowed characters (no `§`, no control characters),
    /// no leading space, up to [`SEARCH_MAX_CHARS`]. Replaces a Ctrl+A selection once there is
    /// something to put in its place.
    fn insert_search(&mut self, text: &str) {
        let mut len = if self.search_selected {
            0
        } else {
            self.search.chars().count()
        };
        let mut inserted = String::new();
        for c in text.chars().filter(|&c| keys::is_allowed_character(c)) {
            if len >= SEARCH_MAX_CHARS {
                break;
            }
            if c == ' ' && len == 0 {
                continue;
            }
            inserted.push(c);
            len += 1;
        }
        if inserted.is_empty() {
            return;
        }
        if std::mem::take(&mut self.search_selected) {
            self.search.clear();
        }
        self.search.push_str(&inserted);
        self.refilter();
    }

    fn clear_search(&mut self) {
        self.search.clear();
        self.search_selected = false;
        self.refilter();
    }

    /// A key while the screen is open: the search field's editing keys. Returns whether the key
    /// was the search's, so Escape closes the screen only when there was no query to clear.
    ///
    /// Characters type into the query; Backspace deletes the last one; Ctrl+A selects the query
    /// (then a character replaces it, and Backspace or Delete clears it), Ctrl+C copies a selected
    /// query, Ctrl+V pastes. The incompatible-pack question keeps every key.
    pub fn key_typed(
        &mut self,
        typed: Option<char>,
        key: i32,
        mods: Modifiers,
        clipboard: &mut dyn Clipboard,
    ) -> bool {
        if self.confirmation.is_some() {
            return false;
        }
        if mods.is_ctrl_combo(key, keys::V) {
            self.insert_search(&clipboard.get());
            return true;
        }
        if mods.is_ctrl_combo(key, keys::A) {
            self.search_selected = !self.search.is_empty();
            return true;
        }
        if mods.is_ctrl_combo(key, keys::C) {
            if self.search_selected {
                clipboard.set(&self.search);
            }
            return true;
        }
        match key {
            keys::ESCAPE if self.searching() => {
                self.clear_search();
                true
            }
            keys::ESCAPE => false,
            keys::BACKSPACE => {
                if self.search_selected {
                    self.clear_search();
                } else if self.search.pop().is_some() {
                    self.refilter();
                }
                true
            }
            keys::DELETE if self.search_selected => {
                self.clear_search();
                true
            }
            _ => match typed {
                Some(c) if !mods.ctrl && keys::is_allowed_character(c) => {
                    self.insert_search(c.encode_utf8(&mut [0; 4]));
                    true
                }
                _ => false,
            },
        }
    }

    /// The field, drawn like the mod menu's search (`modmenu::sidebar`): a dark glass pill with a
    /// light rim, a magnifier, the query with a blinking caret (a placeholder while empty) and,
    /// while there is a query, the `×` that clears it. The shapes are drawn in window pixels,
    /// anti-aliased like the menu's; the text is the screen's own font.
    fn draw_search_field(
        &self,
        d: &mut DrawList,
        font: &mut FontRenderer,
        ctx: &ScreenCtx,
        mouse: (i32, i32),
    ) {
        let r = self.search_rect;
        let hovered = r.contains(mouse.0, mouse.1);
        let active = self.searching();
        let s = ctx.resolution.pixel_scale() as f32;
        // The menu's sizes are for a 36-unit-high field; `u` is one of those units here.
        let field = PaintRect::new(
            r.x as f32 * s,
            r.y as f32 * s,
            r.width as f32 * s,
            r.height as f32 * s,
        );
        let u = field.h / 36.0;
        let radius = 12.0 * u;
        let rim: Rgba = white(if active {
            0.58
        } else if hovered {
            0.40
        } else {
            0.24
        });
        d.push_transform(Transform::IDENTITY.then_scale(1.0 / s));
        {
            let mut painter = Painter::new(d);
            painter.round_rect(
                field,
                radius,
                Fill::Solid(black(if hovered || active { 0.30 } else { 0.22 })),
            );
            painter.round_rect_stroke(field, radius, 1.0, 0.5, rim);
            // The magnifier: a ring and a handle.
            let (gx, gy) = (field.x + 16.0 * u, field.y + field.h * 0.5 - 1.0 * u);
            painter.round_rect_stroke(
                PaintRect::new(gx - 5.0 * u, gy - 5.0 * u, 10.0 * u, 10.0 * u),
                5.0 * u,
                (1.4 * u).max(1.0),
                (0.6 * u).max(0.5),
                white(0.85),
            );
            painter.line(
                gx + 3.6 * u,
                gy + 3.6 * u,
                gx + 7.0 * u,
                gy + 7.0 * u,
                (1.6 * u).max(1.0),
                white(0.85),
            );
            if active {
                let clear = self.search_clear_rect();
                let (cx, cy) = (
                    (clear.x as f32 + clear.width as f32 * 0.5) * s,
                    (clear.y as f32 + clear.height as f32 * 0.5) * s,
                );
                let arm = 3.5 * u;
                let alpha = if clear.contains(mouse.0, mouse.1) {
                    0.95
                } else {
                    0.6
                };
                let width = (1.4 * u).max(1.0);
                painter.line(cx - arm, cy - arm, cx + arm, cy + arm, width, white(alpha));
                painter.line(cx - arm, cy + arm, cx + arm, cy - arm, width, white(alpha));
            }
        }
        d.pop_transform();

        // The text, from where the menu starts it (30 units in), up to the `×` or the far edge.
        let text_x = r.x + (r.height * 30) / 36;
        let room = if active {
            self.search_clear_rect().x - 1 - text_x
        } else {
            r.right() - 4 - text_x
        };
        let text_y = r.y + (r.height - 8) / 2;
        if active {
            // A long query shows its end, where the caret is.
            let visible = font.trim_to_width_dir(&self.search, room, true);
            let width = font.string_width(&visible);
            if self.search_selected {
                d.rect(
                    text_x - 1,
                    text_y - 1,
                    text_x + width + 1,
                    text_y + 9,
                    0xA646_82E6,
                );
            }
            font.draw_string_with_shadow(d, &visible, text_x as f32, text_y as f32, 0x00F7_F7F7);
            let blink = (self.opened_at.elapsed().as_millis() / 500).is_multiple_of(2);
            if !self.search_selected && blink {
                let x = (text_x + width + 1).min(text_x + room);
                d.rect(x, text_y - 1, x + 1, text_y + 9, 0xE6FF_FFFF);
            }
        } else {
            let hint = font.trim_to_width("Search packs", room);
            font.draw_string_with_shadow(d, &hint, text_x as f32, text_y as f32, 0x0080_8080);
        }
    }

    /// Handle a click on the screen or either list entry.
    pub fn mouse_clicked(&mut self, x: i32, y: i32, button: i32) -> Action {
        if self.confirmation.is_some() {
            let result = self
                .confirmation
                .as_mut()
                .and_then(|pending| pending.dialog.click(x, y, button));
            if let Some(result) = result {
                let pending = self
                    .confirmation
                    .take()
                    .expect("a dialog result requires a pending pack");
                if result.confirmed {
                    if let Some(index) = self
                        .available
                        .iter()
                        .position(|entry| entry.name == pending.pack_name)
                    {
                        self.enable(index);
                    }
                }
            }
            return Action::None;
        }

        // The search field sits above the lists, clear of every vanilla control: its `×` clears
        // the query, and the rest of it takes the click without doing anything.
        if self.search_rect.contains(x, y) {
            if button == 0 && self.searching() && self.search_clear_rect().contains(x, y) {
                self.clear_search();
            }
            return Action::None;
        }

        // java: `GuiScreenResourcePacks.actionPerformed` case 1 — copy the selection into
        // `gameSettings`, `saveOptions()`, `refreshResources()`, `displayGuiScreen(parentScreen)`.
        // The caller does the first three (it owns the settings and the pack stack); the
        // *screen's* half of that is only "leave", so this is `Back` rather than `SaveSettings`.
        if button == 0 {
            if self.done.mouse_pressed(x, y) {
                return Action::Back;
            }
            if self.open_folder.mouse_pressed(x, y) {
                // Its own intent; see `Action::OpenResourcePackFolder`.
                return Action::OpenResourcePackFolder;
            }
            // Only the left button arms GuiSlot's content/scrollbar drag. Entry controls below
            // intentionally accept every button: ResourcePackListEntry.mousePressed ignores its
            // `mouseEvent` argument, and GuiScreenResourcePacks forwards all buttons to it.
            for column in [PackColumn::Available, PackColumn::Selected] {
                let list = self.list(column);
                if x >= list.left && x <= list.right && y >= list.top && y <= list.bottom {
                    self.list_mut(column).mouse_pressed(x, y);
                    break;
                }
            }
        }
        match self.hit(x, y) {
            Some((PackColumn::Available, i)) => {
                if self.available[i].compatible {
                    self.enable(i);
                } else {
                    // java: ResourcePackListEntry.mousePressed calls markChanged before opening
                    // GuiYesNo, including when the player ultimately cancels.
                    self.dirty = true;
                    let message = if self.available[i]
                        .pack_format
                        .is_some_and(|format| format > i64::from(PACK_FORMAT_1_8_9))
                    {
                        self.confirmation_text.new.clone()
                    } else {
                        self.confirmation_text.old.clone()
                    };
                    // java: GuiYesNo.drawScreen starts with drawDefaultBackground, the in-world
                    // gradient while a world is loaded.
                    let mut dialog = YesNoScreen::new(
                        self.confirmation_text.title.clone(),
                        message,
                        self.confirmation_text.yes.clone(),
                        self.confirmation_text.no.clone(),
                        0,
                    )
                    .with_world_loaded(self.in_world);
                    dialog.resize(self.screen_size.0, self.screen_size.1);
                    let confirmation = PackConfirmation {
                        pack_name: self.available[i].name.clone(),
                        dialog,
                    };
                    // The click armed the underlying GuiSlot before the entry opened its child
                    // screen. Release that drag now; input must belong exclusively to GuiYesNo.
                    self.mouse_released();
                    self.confirmation = Some(confirmation);
                }
                self.mouse_released();
                Action::None
            }
            Some((PackColumn::Selected, i)) => {
                let r = self.row_rect(PackColumn::Selected, i);
                let relative_x = x - r.x;
                let relative_y = y - r.y;
                if relative_x < 16 {
                    self.disable(i);
                } else if relative_x > 16 && relative_y < 16 {
                    self.reorder(i, true);
                } else if relative_x > 16 && relative_y > 16 {
                    self.reorder(i, false);
                }
                self.mouse_released();
                Action::None
            }
            None => Action::None,
        }
    }

    /// Continue a drag in the resource-pack column under the cursor.
    ///
    /// java: `GuiSlot.handleMouseInput` gates its drag branch on
    /// `isMouseYWithinSlotBounds(mouseY)`, which checks both coordinates even though the helper's
    /// name mentions only the y axis. Keeping the gate here matters when a held pointer leaves a
    /// column and crosses the centre gap or the button area: the active list must retain its last
    /// drag anchor until the pointer re-enters, rather than jumping while it is outside.
    pub fn mouse_dragged(&mut self, x: i32, y: i32) {
        if self.confirmation.is_some() {
            return;
        }
        for list in &mut self.lists {
            if list.is_mouse_within_bounds(x, y) {
                list.mouse_dragged(y);
            }
        }
    }

    /// Release both independent column drags.
    pub fn mouse_released(&mut self) {
        if self.confirmation.is_some() {
            return;
        }
        for list in &mut self.lists {
            list.mouse_released();
        }
    }

    /// Scroll whichever column the cursor is over.
    ///
    /// java: `GuiScreenResourcePacks.handleMouseInput` forwards the wheel to *both* lists and each
    /// `GuiSlot.handleMouseInput` ignores it unless the cursor is inside its own bounds; the step
    /// is `GuiSlot`'s own `slotHeight / 2`.
    // java: GuiSlot.java:283
    pub fn mouse_wheel(&mut self, x: i32, y: i32, delta: f32) {
        if self.confirmation.is_some() || delta == 0.0 {
            return;
        }
        for list in &mut self.lists {
            if x >= list.left && x <= list.right && y >= list.top && y <= list.bottom {
                list.mouse_wheel(delta);
                return;
            }
        }
    }

    fn header_position(&self, column: PackColumn) -> (i32, i32) {
        let list = self.list(column);
        let row_x = list.left + list.width / 2 - list.list_width / 2 + 2;
        let scrolled_y = list.top + 4 - list.scroll_pixels();
        (row_x + list.width / 2, (list.top + 3).min(scrolled_y))
    }

    fn display_name(font: &FontRenderer, name: &str) -> String {
        if font.string_width(name) <= PACK_TEXT_WIDTH {
            name.to_owned()
        } else {
            let ellipsis = "...";
            format!(
                "{}{}",
                font.trim_to_width(name, PACK_TEXT_WIDTH - font.string_width(ellipsis)),
                ellipsis
            )
        }
    }

    fn entry_name(entry: &PackEntry, hovered: bool, lang: &Language) -> String {
        if hovered && !entry.compatible {
            lang.tr("resourcePack.incompatible").to_owned()
        } else {
            entry.name.clone()
        }
    }

    fn description_lines(
        entry: &PackEntry,
        hovered: bool,
        lang: &Language,
        font: &FontRenderer,
    ) -> Vec<String> {
        let description = if hovered && !entry.compatible {
            entry.description_line(lang)
        } else {
            entry.description.clone()
        };
        font.wrap_to_lines(&description, PACK_TEXT_WIDTH)
            .into_iter()
            .take(2)
            .collect()
    }

    fn description_y(row_y: i32, line: usize) -> i32 {
        row_y + 12 + 10 * line as i32
    }

    /// `index` is the pack's place in its column, `slot` its row among the packs shown.
    fn draw_entry_overlay(
        &self,
        d: &mut DrawList,
        column: PackColumn,
        index: usize,
        slot: usize,
        row: Rect,
        mouse: (i32, i32),
    ) {
        if !self.column(column)[index].has_controls()
            || (!self.touchscreen
                && self.list(column).slot_index_at(mouse.0, mouse.1) != Some(slot))
        {
            return;
        }

        let texture = UiTexture::gui(RESOURCE_PACKS_TEXTURE);
        let relative_x = mouse.0 - row.x;
        let relative_y = mouse.1 - row.y;
        d.rect(row.x, row.y, row.x + 32, row.y + 32, 0xA090_9090);

        let mut arrow = |u: f32, active: bool| {
            d.blit_sized(
                &texture,
                row.x,
                row.y,
                u,
                if active { 32.0 } else { 0.0 },
                32,
                32,
                256.0,
                256.0,
            );
        };
        match column {
            PackColumn::Available => arrow(0.0, relative_x < 32),
            PackColumn::Selected => {
                arrow(32.0, relative_x < 16);
                if index > 0 && self.selected[index - 1].has_controls() {
                    arrow(96.0, relative_x > 16 && relative_x < 32 && relative_y < 16);
                }
                if index + 1 < self.selected.len() && self.selected[index + 1].has_controls() {
                    arrow(64.0, relative_x > 16 && relative_x < 32 && relative_y > 16);
                }
            }
        }
    }

    /// Draw.
    pub fn draw(
        &mut self,
        d: &mut DrawList,
        font: &mut FontRenderer,
        ctx: &ScreenCtx,
        mouse: (i32, i32),
        lang: &Language,
    ) {
        if let Some(confirmation) = &mut self.confirmation {
            confirmation.dialog.draw_dialog(d, font, mouse);
            return;
        }

        // java: GuiScreenResourcePacks.drawScreen draws dirt (`drawBackground(0)`) even over a
        // world; this screen is drawn over the world there, like the Options screen, with its
        // two columns see-through.
        draw_world_background(d, ctx.width, ctx.height, self.in_world);
        for column in [PackColumn::Available, PackColumn::Selected] {
            let c = column as usize;
            self.lists[c].see_through = self.in_world;
            self.lists[c].draw_background(d);

            let header = match column {
                PackColumn::Available => lang.tr("resourcePack.available.title"),
                PackColumn::Selected => lang.tr("resourcePack.selected.title"),
            };
            let (header_x, header_y) = self.header_position(column);
            draw_centered_string(
                d,
                font,
                &format!("\u{a7}n\u{a7}l{header}"),
                header_x,
                header_y,
                TITLE_COLOR,
            );

            let rows: Vec<(usize, usize, Rect, PackEntry, bool)> = self.lists[c]
                .visible_slots()
                .into_iter()
                .filter_map(|slot| {
                    let i = self.pack_at_slot(column, slot)?;
                    let p = &self.column(column)[i];
                    Some((
                        i,
                        slot,
                        self.lists[c].slot_rect(slot),
                        p.clone(),
                        self.touchscreen
                            || self.lists[c].slot_index_at(mouse.0, mouse.1) == Some(slot),
                    ))
                })
                .collect();
            for (index, slot, r, entry, hovered) in rows {
                if !entry.compatible {
                    d.rect(
                        r.x - 1,
                        r.y - 1,
                        r.x + COLUMN_WIDTH - 9,
                        r.y + r.height + 1,
                        INCOMPATIBLE_PLATE,
                    );
                }

                if let Some(icon) = entry.icon.as_ref().or(self.default_icon.as_ref()) {
                    d.blit_sized(icon, r.x, r.y, 0.0, 0.0, 32, 32, 32.0, 32.0);
                }
                self.draw_entry_overlay(d, column, index, slot, r, mouse);

                let name = Self::display_name(font, &Self::entry_name(&entry, hovered, lang));
                let description = Self::description_lines(&entry, hovered, lang, font);
                draw_string(d, font, &name, r.x + 32 + 2, r.y + 1, TITLE_COLOR);
                for (i, line) in description.iter().enumerate() {
                    draw_string(
                        d,
                        font,
                        line,
                        r.x + 32 + 2,
                        Self::description_y(r.y, i),
                        DESCRIPTION_COLOR,
                    );
                }
            }
            self.lists[c].draw_overlay(d);
        }
        draw_centered_string(
            d,
            font,
            lang.tr("resourcePack.title"),
            ctx.width / 2,
            16,
            TITLE_COLOR,
        );
        // Over the lists' top bands, like the title.
        self.draw_search_field(d, font, ctx, mouse);
        draw_centered_string(
            d,
            font,
            lang.tr("resourcePack.folderInfo"),
            ctx.width / 2 - 77,
            ctx.height - 26,
            DESCRIPTION_COLOR,
        );
        self.open_folder.draw(d, font, mouse.0, mouse.1);
        self.done.draw(d, font, mouse.0, mouse.1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widget::test_support::uniform_font;
    use crate::widget::{ScaledResolution, OPTIONS_BACKGROUND};

    fn ctx() -> ScreenCtx {
        ScreenCtx::new(ScaledResolution::new(854, 480, 1, false), 0.0)
    }

    fn found() -> Vec<PackEntry> {
        vec![
            PackEntry::new("alpha.zip", "first", true),
            PackEntry::new("beta.zip", "second", true),
            PackEntry::new("old.zip", "ancient", false),
        ]
    }

    /// The load-bearing one. `options.txt` lists packs lowest-priority first; the screen shows
    /// them highest first. A port that skipped the reversal would silently invert every
    /// override.
    #[test]
    fn the_selected_column_is_the_reverse_of_the_settings_order() {
        let s = ResourcePacksScreen::new(found(), &["alpha.zip".into(), "beta.zip".into()]);
        assert_eq!(
            s.selected
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            ["beta.zip", "alpha.zip", "Default"],
            "the last entry in options.txt wins, so it is shown on top"
        );
        assert_eq!(s.to_settings_order(), ["alpha.zip", "beta.zip"]);
        assert_eq!(
            s.available
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            ["old.zip"]
        );
    }

    #[test]
    fn a_settings_round_trip_is_lossless() {
        let order = vec!["alpha.zip".to_owned(), "old.zip".to_owned()];
        let s = ResourcePacksScreen::new(found(), &order);
        assert_eq!(s.to_settings_order(), order);
        let mut settings = GameSettings::default();
        s.apply(&mut settings);
        assert_eq!(settings.resource_packs, order);
        assert_eq!(settings.incompatible_resource_packs, ["old.zip"]);
    }

    /// An icon that loads after the screen opened reaches the pack's row in either column, and
    /// changes nothing else: not the order, not whether anything changed, not the built-in row.
    #[test]
    fn a_late_icon_reaches_its_row_in_either_column() {
        let mut s = ResourcePacksScreen::new(found(), &["beta.zip".into()]);
        let icon = UiTexture::gui("resourcepacks/alpha/icon");
        s.set_pack_icon("alpha.zip", Some(icon.clone()));
        s.set_pack_icon("beta.zip", Some(icon.clone()));
        s.set_pack_icon("Default", Some(icon.clone()));
        let names = |column: &[PackEntry]| {
            column
                .iter()
                .map(|p| (p.name.clone(), p.icon.is_some()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&s.available),
            [
                ("alpha.zip".to_owned(), true),
                ("old.zip".to_owned(), false)
            ]
        );
        assert_eq!(
            names(&s.selected),
            [("beta.zip".to_owned(), true), ("Default".to_owned(), false)]
        );
        assert!(
            !s.dirty,
            "an icon arriving is not a change to the selection"
        );
        s.set_pack_icon("alpha.zip", None);
        assert!(s.available[0].icon.is_none());
    }

    #[test]
    fn enabling_a_pack_puts_it_at_the_top_of_the_priority_order() {
        let mut s = ResourcePacksScreen::new(found(), &["alpha.zip".into()]);
        assert_eq!(s.selected.len(), 2, "the Default row is always the floor");
        let i = s
            .available
            .iter()
            .position(|p| p.name == "beta.zip")
            .unwrap();
        assert!(s.enable(i));
        assert_eq!(s.selected[0].name, "beta.zip");
        assert_eq!(s.to_settings_order(), ["alpha.zip", "beta.zip"]);
        assert!(s.dirty);
    }

    #[test]
    fn disabling_returns_a_pack_to_the_available_column() {
        let mut s = ResourcePacksScreen::new(found(), &["alpha.zip".into(), "beta.zip".into()]);
        assert!(s.disable(0));
        assert_eq!(
            s.selected
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            ["alpha.zip", "Default"]
        );
        assert_eq!(
            s.available
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            ["beta.zip", "old.zip"],
            "vanilla returns a disabled pack to index zero, not the bottom"
        );
        assert!(!s.disable(99));
        assert!(!s.enable(99));
    }

    #[test]
    fn reordering_moves_one_place_and_stops_at_the_ends() {
        let mut s = ResourcePacksScreen::new(
            found(),
            &["alpha.zip".into(), "beta.zip".into(), "old.zip".into()],
        );
        assert_eq!(
            s.selected
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            ["old.zip", "beta.zip", "alpha.zip", "Default"]
        );
        assert!(!s.reorder(0, true));
        assert!(!s.reorder(2, false));
        assert!(s.reorder(0, false));
        assert_eq!(
            s.selected
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            ["beta.zip", "old.zip", "alpha.zip", "Default"]
        );
    }

    #[test]
    fn an_unknown_enabled_pack_is_dropped_rather_than_faked() {
        // A pack named in options.txt that is no longer on disk simply disappears; vanilla does
        // the same, and inventing an entry for it would write a phantom back on save.
        let s = ResourcePacksScreen::new(found(), &["gone.zip".into(), "alpha.zip".into()]);
        assert_eq!(s.to_settings_order(), ["alpha.zip"]);
    }

    #[test]
    fn incompatible_warning_age_comes_from_the_raw_pack_format_without_colour_codes() {
        let mut lang = Language::new("en_US");
        lang.insert("resourcePack.incompatible", "Incompatible");
        lang.insert(
            "resourcePack.incompatible.old",
            "(Made for an older version)",
        );
        lang.insert(
            "resourcePack.incompatible.new",
            "(Made for a newer version)",
        );
        let p = PackEntry::new("old.zip", "ancient", false);
        assert_eq!(INCOMPATIBLE_PLATE as i32, -8_978_432);
        let line = p.description_line(&lang);
        assert_eq!(line, "(Made for an older version)");
        assert!(
            !line.contains('\u{a7}'),
            "the empty ChatStyle adds no colour code"
        );
        let future = PackEntry::new("future.zip", "future", true).with_pack_format(99);
        assert!(!future.compatible);
        assert!(future
            .description_line(&lang)
            .ends_with("(Made for a newer version)"));
        let ok = PackEntry::new("a.zip", "fine", true);
        assert_eq!(ok.description_line(&lang), "fine");
    }

    #[test]
    fn the_two_columns_sit_either_side_of_the_centre() {
        let mut s = ResourcePacksScreen::new(found(), &[]);
        s.init(&ctx(), &Language::new("en_US"));
        assert_eq!(
            (s.lists[0].left, s.lists[1].left),
            (854 / 2 - 204, 854 / 2 + 4)
        );
        let a = s.row_rect(PackColumn::Available, 0);
        assert_eq!((a.x, a.right()), (854 / 2 - 202, 854 / 2 - 2));
        let b = s.row_rect(PackColumn::Selected, 0);
        assert_eq!((b.x, b.right()), (854 / 2 + 6, 854 / 2 + 206));
        // Vanilla's lists start at y = 32; the search field moves them down to `LISTS_TOP`.
        assert_eq!(a.y, LISTS_TOP + 4 + HEADER_PADDING);
        assert_eq!(
            s.row_rect(PackColumn::Available, 1).y,
            LISTS_TOP + 4 + HEADER_PADDING + ROW_HEIGHT
        );
        assert_eq!(s.lists[0].scrollbar_x(), 854 / 2 - 10);
        assert_eq!(s.lists[1].scrollbar_x(), 854 / 2 + 198);
        assert_eq!(s.done.rect.x, 854 / 2 + 4);
        assert_eq!(s.open_folder.rect.x, 854 / 2 - 154);
        assert_eq!(s.done.rect.y, 480 - 48);
    }

    /// java: `actionPerformed` case 1 leaves for `parentGuiScreen`. Applying the selection and
    /// reloading the packs is the *caller's* half — it owns `GameSettings` and the pack stack —
    /// so what the screen reports is only "I am done".
    #[test]
    fn done_leaves_for_the_parent_screen() {
        let mut s = ResourcePacksScreen::new(found(), &[]);
        s.init(&ctx(), &Language::new("en_US"));
        let (x, y) = (s.done.rect.x + 1, s.done.rect.y + 1);
        assert_eq!(s.mouse_clicked(x, y, 0), Action::Back);
    }

    /// The button has its own intent: an `OpenUrl` value can also come
    /// from a server's chat or book link.
    #[test]
    fn open_pack_folder_asks_for_the_folder_not_a_url() {
        let mut s = ResourcePacksScreen::new(found(), &[]);
        s.init(&ctx(), &Language::new("en_US"));
        let (x, y) = (s.open_folder.rect.x + 1, s.open_folder.rect.y + 1);
        assert_eq!(s.mouse_clicked(x, y, 0), Action::OpenResourcePackFolder);
    }

    /// The wheel picks its column from the cursor's x, exactly as two independent `GuiSlot`s do.
    #[test]
    fn the_wheel_scrolls_only_the_column_the_cursor_is_over() {
        let many: Vec<PackEntry> = (0..12)
            .map(|i| PackEntry::new(format!("pack{i}.zip"), "d", true))
            .collect();
        let enabled: Vec<String> = (0..6).map(|i| format!("pack{i}.zip")).collect();
        let mut s = ResourcePacksScreen::new(many, &enabled);
        // A short screen so both columns really do overflow.
        let short = ScreenCtx::new(ScaledResolution::new(854, 200, 1, false), 0.0);
        s.init(&short, &Language::new("en_US"));
        let before = (
            s.row_rect(PackColumn::Available, 0).y,
            s.row_rect(PackColumn::Selected, 0).y,
        );
        s.mouse_wheel(854 / 2 + 100, 50, -1.0);
        let after = (
            s.row_rect(PackColumn::Available, 0).y,
            s.row_rect(PackColumn::Selected, 0).y,
        );
        assert_eq!(before.0, after.0, "the left column must not move");
        assert!(after.1 < before.1, "the right column scrolled down");
        // Outside the list bounds the wheel does nothing at all.
        let held = s.row_rect(PackColumn::Selected, 0).y;
        s.mouse_wheel(854 / 2 + 100, 5, -1.0);
        assert_eq!(s.row_rect(PackColumn::Selected, 0).y, held);
    }

    #[test]
    fn the_header_padding_moves_rows_and_extends_the_scroll_range_by_thirteen() {
        let many: Vec<PackEntry> = (0..6)
            .map(|i| PackEntry::new(format!("pack{i}.zip"), "d", true))
            .collect();
        let short = ScreenCtx::new(ScaledResolution::new(854, 200, 1, false), 0.0);
        let mut s = ResourcePacksScreen::new(many, &[]);
        s.init(&short, &Language::new("en_US"));
        let list = &s.lists[PackColumn::Available as usize];
        assert_eq!(list.header_padding, 13);
        assert!(list.has_header);
        assert_eq!(list.content_height(), 6 * ROW_HEIGHT + 13);
        assert_eq!(
            list.max_scroll(),
            6 * ROW_HEIGHT + 13 - (149 - LISTS_TOP - 4)
        );
        assert_eq!(s.row_rect(PackColumn::Available, 0).y, LISTS_TOP + 4 + 13);
        assert_eq!(s.header_position(PackColumn::Available).1, LISTS_TOP + 3);
    }

    #[test]
    fn only_the_icon_square_moves_a_pack_and_selected_quadrants_reorder_it() {
        let mut s = ResourcePacksScreen::new(
            found(),
            &["alpha.zip".into(), "beta.zip".into(), "old.zip".into()],
        );
        s.init(&ctx(), &Language::new("en_US"));

        let middle = s.row_rect(PackColumn::Selected, 1);
        let before = s.to_settings_order();
        s.mouse_clicked(middle.x + 33, middle.y + 4, 0);
        assert_eq!(
            s.to_settings_order(),
            before,
            "pixel 33 is outside the icon"
        );

        s.mouse_clicked(middle.x + 17, middle.y + 4, 0);
        assert_eq!(
            s.selected
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            ["beta.zip", "old.zip", "alpha.zip", "Default"],
            "upper-right moves the middle row one place up"
        );

        let top = s.row_rect(PackColumn::Selected, 0);
        let held = s.to_settings_order();
        s.mouse_clicked(top.x + 16, top.y + 4, 0);
        assert_eq!(
            s.to_settings_order(),
            held,
            "the strict x=16 boundary is intentionally inert"
        );

        let top = s.row_rect(PackColumn::Selected, 0);
        s.mouse_clicked(top.x + 17, top.y + 17, 0);
        assert_eq!(
            s.selected
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            ["old.zip", "beta.zip", "alpha.zip", "Default"],
            "lower-right moves the top row down"
        );

        let second = s.row_rect(PackColumn::Selected, 1);
        s.mouse_clicked(second.x + 15, second.y + 17, 0);
        assert_eq!(
            s.available[0].name, "beta.zip",
            "left half disables to index zero"
        );
    }

    #[test]
    fn clicking_an_available_icon_enables_it_but_clicking_the_text_does_not() {
        let mut s = ResourcePacksScreen::new(found(), &[]);
        s.init(&ctx(), &Language::new("en_US"));
        let r = s.row_rect(PackColumn::Available, 0);
        s.mouse_clicked(r.x + 80, r.y + 4, 0);
        assert_eq!(s.to_settings_order(), Vec::<String>::new());
        s.mouse_clicked(r.x + 32, r.y + 4, 0);
        assert_eq!(s.selected[0].name, "alpha.zip", "relative x=32 is included");
    }

    /// `GuiListExtended` starts the entry's relative-x origin two pixels right of the list's
    /// content bound, while `ResourcePackListEntry.mousePressed` accepts every `relativeX <=
    /// 32`. The otherwise surprising left fringe and four-pixel inter-row gap are therefore
    /// actionable; the next pixel outside the list and the first pixel beyond the icon are not.
    #[test]
    fn pack_controls_keep_the_java_list_origin_and_icon_boundaries() {
        let mut left_fringe = ResourcePacksScreen::new(found(), &[]);
        left_fringe.init(&ctx(), &Language::new("en_US"));
        let row = left_fringe.row_rect(PackColumn::Available, 0);
        left_fringe.mouse_clicked(row.x - 2, row.y + 34, 0);
        assert_eq!(
            left_fringe.selected[0].name, "alpha.zip",
            "relative x=-2 and y=34 reach the entry exactly as GuiListExtended does"
        );

        let mut outside_list = ResourcePacksScreen::new(found(), &[]);
        outside_list.init(&ctx(), &Language::new("en_US"));
        let row = outside_list.row_rect(PackColumn::Available, 0);
        outside_list.mouse_clicked(row.x - 3, row.y + 4, 0);
        assert!(
            outside_list.to_settings_order().is_empty(),
            "one pixel left of GuiSlot's content bound is not an entry click"
        );

        let mut beyond_icon = ResourcePacksScreen::new(found(), &[]);
        beyond_icon.init(&ctx(), &Language::new("en_US"));
        let row = beyond_icon.row_rect(PackColumn::Available, 0);
        beyond_icon.mouse_clicked(row.x + 33, row.y + 4, 0);
        assert!(
            beyond_icon.to_settings_order().is_empty(),
            "the exact <= 32 icon test must not expand into the pack text"
        );
    }

    #[test]
    fn entry_controls_accept_every_mouse_button_but_screen_buttons_are_left_only() {
        let mut s = ResourcePacksScreen::new(found(), &[]);
        s.init(&ctx(), &Language::new("en_US"));
        let available = s.row_rect(PackColumn::Available, 0);
        s.mouse_clicked(available.x + 4, available.y + 4, 1);
        assert_eq!(
            s.selected[0].name, "alpha.zip",
            "ResourcePackListEntry ignores the forwarded mouseEvent argument"
        );

        let selected = s.row_rect(PackColumn::Selected, 0);
        s.mouse_clicked(selected.x + 4, selected.y + 4, 2);
        assert!(
            s.to_settings_order().is_empty(),
            "middle click reaches the left-arrow zone too"
        );

        let done = (s.done.rect.x + 1, s.done.rect.y + 1);
        assert_eq!(s.mouse_clicked(done.0, done.1, 1), Action::None);
    }

    #[test]
    fn a_content_drag_scrolls_one_to_one_and_release_disarms_it() {
        let many: Vec<PackEntry> = (0..12)
            .map(|i| PackEntry::new(format!("pack{i}.zip"), "d", true))
            .collect();
        let short = ScreenCtx::new(ScaledResolution::new(854, 200, 1, false), 0.0);
        let mut s = ResourcePacksScreen::new(many, &[]);
        s.init(&short, &Language::new("en_US"));
        let row = s.row_rect(PackColumn::Available, 0);
        s.mouse_clicked(row.x + 100, row.y + 4, 0);
        s.mouse_dragged(row.x + 100, row.y - 16);
        assert_eq!(s.lists[0].scroll_pixels(), 20);
        s.mouse_released();
        s.mouse_dragged(row.x + 100, row.y - 40);
        assert_eq!(s.lists[0].scroll_pixels(), 20, "release ends the drag");
    }

    #[test]
    fn a_pack_drag_stops_at_the_column_boundary_until_the_pointer_reenters() {
        let many: Vec<PackEntry> = (0..12)
            .map(|i| PackEntry::new(format!("pack{i}.zip"), "d", true))
            .collect();
        let short = ScreenCtx::new(ScaledResolution::new(854, 200, 1, false), 0.0);
        let mut s = ResourcePacksScreen::new(many, &[]);
        s.init(&short, &Language::new("en_US"));
        let row = s.row_rect(PackColumn::Available, 0);
        s.mouse_clicked(row.x + 100, row.y + 4, 0);
        s.mouse_dragged(row.x + 100, row.y - 16);
        assert_eq!(s.lists[0].scroll_pixels(), 20);

        // Java's `isMouseYWithinSlotBounds` rejects this x even though y remains inside the
        // viewport. A pre-fix implementation that forwarded y unconditionally moved the list to
        // 12 here, making the next re-entry jump by the wrong delta.
        s.mouse_dragged(row.x - 3, row.y - 8);
        assert_eq!(
            s.lists[0].scroll_pixels(),
            20,
            "leaving the column horizontally must not advance its drag"
        );

        // Re-entering resumes from the last in-bounds y anchor, as GuiSlot does.
        s.mouse_dragged(row.x + 100, row.y - 8);
        assert_eq!(s.lists[0].scroll_pixels(), 12);
    }

    #[test]
    fn pack_text_uses_vanillas_157_pixel_trim_wrap_and_ten_pixel_pitch() {
        let font = uniform_font();
        let name = "a".repeat(40);
        let shown = ResourcePacksScreen::display_name(&font, &name);
        assert!(shown.ends_with("..."));
        assert!(font.string_width(&shown) <= PACK_TEXT_WIDTH);
        assert_ne!(shown, name, "the untrimmed-name mutant must bite");

        let entry = PackEntry::new("p", "one two three four five six seven", true);
        let lines =
            ResourcePacksScreen::description_lines(&entry, false, &Language::new("en_US"), &font);
        assert_eq!(lines.len(), 2);
        assert!(lines
            .iter()
            .all(|line| font.string_width(line) <= PACK_TEXT_WIDTH));
        assert_eq!(
            ResourcePacksScreen::description_y(100, 1),
            122,
            "the second line is y+22, never y+21"
        );
        assert_eq!(DESCRIPTION_COLOR, 0x0080_8080);
    }

    #[test]
    fn an_incompatible_warning_replaces_the_description_only_while_hovered() {
        let mut lang = Language::new("en_US");
        lang.insert("resourcePack.incompatible", "Incompatible");
        lang.insert("resourcePack.incompatible.old", "Old version");
        let entry = PackEntry::new("old.zip", "original description", false);
        let font = uniform_font();
        assert_eq!(
            ResourcePacksScreen::description_lines(&entry, false, &lang, &font),
            ["original description"]
        );
        let hovered = ResourcePacksScreen::description_lines(&entry, true, &lang, &font);
        assert_eq!(hovered, ["Old version"]);
        assert_eq!(
            ResourcePacksScreen::entry_name(&entry, true, &lang),
            "Incompatible"
        );
        assert_eq!(
            ResourcePacksScreen::entry_name(&entry, false, &lang),
            "old.zip"
        );
    }

    #[test]
    fn an_incompatible_pack_requires_the_exact_old_or_new_confirmation() {
        let mut lang = Language::new("en_US");
        lang.insert(
            "resourcePack.incompatible.confirm.title",
            "Confirm incompatible pack",
        );
        lang.insert(
            "resourcePack.incompatible.confirm.old",
            "This is the OLD warning",
        );
        lang.insert(
            "resourcePack.incompatible.confirm.new",
            "This is the much longer NEW warning for a future pack",
        );
        lang.insert("gui.yes", "Yes");
        lang.insert("gui.no", "No");

        let packs = vec![
            PackEntry::new("old.zip", "old", true).with_pack_format(0),
            PackEntry::new("new.zip", "new", true).with_pack_format(2),
        ];
        let mut s = ResourcePacksScreen::new(packs, &[]);
        s.init(&ctx(), &lang);

        let old = s.row_rect(PackColumn::Available, 0);
        assert_eq!(s.mouse_clicked(old.x + 4, old.y + 4, 0), Action::None);
        assert!(s.confirmation_open());
        assert!(
            s.to_settings_order().is_empty(),
            "opening GuiYesNo must not enable the pack"
        );
        assert!(s.dirty, "vanilla markChanged runs before the confirmation");

        let mut old_draw = DrawList::new();
        s.draw(&mut old_draw, &mut uniform_font(), &ctx(), (0, 0), &lang);
        let old_vertices = old_draw.vertices().len();

        // GuiYesNo's cancel button is width/2+5 .. +155 at height/6+96 .. +116.
        s.mouse_clicked(854 / 2 + 6, 480 / 6 + 97, 0);
        assert!(!s.confirmation_open());
        assert!(
            s.to_settings_order().is_empty(),
            "cancel leaves the pack available"
        );

        let new = s.row_rect(PackColumn::Available, 1);
        s.mouse_clicked(new.x + 4, new.y + 4, 0);
        assert!(s.confirmation_open());
        let mut new_draw = DrawList::new();
        s.draw(&mut new_draw, &mut uniform_font(), &ctx(), (0, 0), &lang);
        assert_ne!(
            old_vertices,
            new_draw.vertices().len(),
            "the distinct old/new localized messages must reach the dialog renderer"
        );

        // Confirm is width/2-155 .. -5 at the same y.
        s.mouse_clicked(854 / 2 - 154, 480 / 6 + 97, 0);
        assert!(!s.confirmation_open());
        assert_eq!(s.selected[0].name, "new.zip");
        assert_eq!(s.available[0].name, "old.zip");
    }

    #[test]
    fn draw_emits_each_columns_gui_slot_chrome_and_the_hover_arrow_texture() {
        let mut lang = Language::new("en_US");
        lang.insert("resourcePack.available.title", "Available Resource Packs");
        lang.insert("resourcePack.selected.title", "Selected Resource Packs");
        lang.insert("resourcePack.folderInfo", "Place resource pack files here");
        lang.insert("resourcePack.title", "Select Resource Packs");
        let mut s = ResourcePacksScreen::new(found(), &[]);
        s.init(&ctx(), &lang);
        let row = s.row_rect(PackColumn::Available, 0);
        let mut d = DrawList::new();
        let mut font = uniform_font();
        s.draw(&mut d, &mut font, &ctx(), (row.x + 4, row.y + 4), &lang);

        let paths: Vec<_> = d
            .batches()
            .iter()
            .filter_map(|batch| match &batch.texture {
                UiTexture::Resource(location) => Some(location.path.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            d.batches()
                .iter()
                .filter(|batch| {
                    matches!(&batch.texture, UiTexture::Resource(location) if location.path == OPTIONS_BACKGROUND)
                })
                .map(|batch| batch.range.len())
                .sum::<usize>()
                >= 7 * 6,
            "full-screen dirt plus two column backgrounds and four overlay bands"
        );
        assert!(
            paths.contains(&RESOURCE_PACKS_TEXTURE),
            "hovering a row emits the resource_packs.png arrow art"
        );
        assert!(
            s.lists[0].scrollbar().is_none(),
            "the short list needs no bar"
        );
    }

    /// Over a world the screen is drawn over the game like the Options screen: no dirt, both
    /// columns cut at their viewport (the scrolled header and rows included), and the
    /// incompatible-pack question over the world too, as `GuiYesNo` draws it.
    #[test]
    fn over_a_world_the_columns_are_see_through_and_cut_at_the_viewport() {
        use crate::widget::test_support::{dirt_batches, vertices_above};
        let lang = Language::new("en_US");
        let mut font = uniform_font();
        let mut packs: Vec<PackEntry> = (0..20)
            .map(|i| PackEntry::new(format!("pack{i}.zip"), "a pack", true))
            .collect();
        packs.push(PackEntry::new("old.zip", "ancient", true).with_pack_format(0));

        let mut title = ResourcePacksScreen::new(packs.clone(), &[]);
        title.init(&ctx(), &lang);
        let mut d = DrawList::new();
        title.draw(&mut d, &mut font, &ctx(), (0, 0), &lang);
        assert!(dirt_batches(&d) > 0, "the title screen keeps its dirt");

        let mut s = ResourcePacksScreen::new(packs, &[]).with_in_world(true);
        s.init(&ctx(), &lang);
        let mut unscrolled = DrawList::new();
        s.draw(&mut unscrolled, &mut font, &ctx(), (0, 0), &lang);
        s.lists[0].scroll_by(20);
        let mut d = DrawList::new();
        s.draw(&mut d, &mut font, &ctx(), (0, 0), &lang);
        assert_eq!(dirt_batches(&d), 0, "no dirt over the world");
        assert_eq!(d.clip_y(), None, "the cuts end with the columns");
        let top = s.lists[0].top;
        assert_eq!(
            vertices_above(&d, top),
            vertices_above(&unscrolled, top),
            "nothing of the column above its viewport"
        );

        s.lists[0].scroll_by(-20);
        let old = s.row_rect(PackColumn::Available, 20);
        s.lists[0].scroll_by(old.y - s.lists[0].top - 40);
        let old = s.row_rect(PackColumn::Available, 20);
        s.mouse_clicked(old.x + 4, old.y + 4, 0);
        assert!(s.confirmation_open());
        let mut question = DrawList::new();
        s.draw(&mut question, &mut font, &ctx(), (0, 0), &lang);
        assert_eq!(
            dirt_batches(&question),
            0,
            "the question is over the world too"
        );
    }

    #[test]
    fn an_uploaded_pack_icon_is_blitted_at_exactly_thirty_two_by_thirty_two() {
        let icon = UiTexture::gui("dynamic/test_pack_icon.png");
        let entry = PackEntry::new("pack.zip", "description", true).with_icon(icon.clone());
        let mut s = ResourcePacksScreen::new(vec![entry], &[]);
        s.init(&ctx(), &Language::new("en_US"));
        let row = s.row_rect(PackColumn::Available, 0);
        let mut d = DrawList::new();
        s.draw(
            &mut d,
            &mut uniform_font(),
            &ctx(),
            (0, 0),
            &Language::new("en_US"),
        );
        let batch = d
            .batches()
            .iter()
            .find(|batch| batch.texture == icon)
            .expect("pack icon batch");
        let vertices = &d.vertices()[batch.range.clone()];
        let min_x = vertices
            .iter()
            .map(|v| v.pos[0])
            .fold(f32::INFINITY, f32::min);
        let max_x = vertices
            .iter()
            .map(|v| v.pos[0])
            .fold(f32::NEG_INFINITY, f32::max);
        let min_y = vertices
            .iter()
            .map(|v| v.pos[1])
            .fold(f32::INFINITY, f32::min);
        let max_y = vertices
            .iter()
            .map(|v| v.pos[1])
            .fold(f32::NEG_INFINITY, f32::max);
        assert_eq!(
            (min_x, min_y, max_x, max_y),
            (
                row.x as f32,
                row.y as f32,
                (row.x + 32) as f32,
                (row.y + 32) as f32
            )
        );
    }

    #[test]
    fn a_missing_pack_icon_uses_the_builtin_pack_image_but_never_replaces_a_real_icon() {
        let fallback = UiTexture::gui("dynamic/default_pack_icon.png");
        let own = UiTexture::gui("dynamic/own_pack_icon.png");
        let entries = vec![
            PackEntry::new("missing.zip", "description", true),
            PackEntry::new("present.zip", "description", true).with_icon(own.clone()),
        ];
        let mut s = ResourcePacksScreen::new(entries, &[]).with_default_icon(fallback.clone());
        s.init(&ctx(), &Language::new("en_US"));
        let mut d = DrawList::new();
        s.draw(
            &mut d,
            &mut uniform_font(),
            &ctx(),
            (0, 0),
            &Language::new("en_US"),
        );

        assert_eq!(
            d.batches()
                .iter()
                .filter(|batch| batch.texture == fallback)
                .count(),
            2,
            "the missing user icon and built-in Default row both use the built-in image"
        );
        assert_eq!(
            d.batches()
                .iter()
                .filter(|batch| batch.texture == own)
                .count(),
            1,
            "an uploaded pack.png wins over the fallback"
        );
    }

    #[test]
    fn the_default_row_is_a_permanent_unarrowed_floor_and_never_reaches_settings() {
        let fallback = UiTexture::gui("dynamic/default_pack_icon.png");
        let mut s = ResourcePacksScreen::new(Vec::new(), &[])
            .with_default_description("The built-in resources")
            .with_default_icon(fallback.clone())
            .with_touchscreen(true);
        s.init(&ctx(), &Language::new("en_US"));

        assert_eq!(s.selected.len(), 1);
        assert!(s.selected[0].is_default());
        assert_eq!(s.selected[0].name, "Default");
        assert_eq!(s.selected[0].description, "The built-in resources");
        assert!(s.to_settings_order().is_empty());
        let mut settings = GameSettings::default();
        s.apply(&mut settings);
        assert!(settings.resource_packs.is_empty());
        assert!(settings.incompatible_resource_packs.is_empty());

        let row = s.row_rect(PackColumn::Selected, 0);
        assert_eq!(s.hit(row.x + 4, row.y + 4), None);
        s.mouse_clicked(row.x + 4, row.y + 4, 0);
        assert_eq!(s.selected.len(), 1, "the default row cannot be removed");
        assert!(!s.dirty, "clicking the inert row cannot schedule a reload");

        let mut draw = DrawList::new();
        s.draw(
            &mut draw,
            &mut uniform_font(),
            &ctx(),
            (row.x + 4, row.y + 4),
            &Language::new("en_US"),
        );
        assert_eq!(
            draw.batches()
                .iter()
                .filter(|batch| batch.texture == fallback)
                .count(),
            1,
            "the default row draws the built-in pack image"
        );
        assert!(
            !draw.batches().iter().any(|batch| {
                matches!(&batch.texture, UiTexture::Resource(location) if location.path == RESOURCE_PACKS_TEXTURE)
            }),
            "func_148310_d=false suppresses arrow art even on touchscreen"
        );

        let mut with_user = ResourcePacksScreen::new(found(), &["alpha.zip".to_owned()]);
        with_user.init(&ctx(), &Language::new("en_US"));
        let user = with_user.row_rect(PackColumn::Selected, 0);
        with_user.mouse_clicked(user.x + 17, user.y + 17, 0);
        assert_eq!(
            with_user
                .selected
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            ["alpha.zip", "Default"],
            "the last user pack cannot move below ResourcePackListEntryDefault"
        );
        assert!(!with_user.dirty, "the blocked move is not a change");
    }

    #[test]
    fn touchscreen_keeps_the_icon_controls_visible_without_a_hover() {
        fn draws_arrow(screen: &mut ResourcePacksScreen) -> bool {
            screen.init(&ctx(), &Language::new("en_US"));
            let mut d = DrawList::new();
            screen.draw(
                &mut d,
                &mut uniform_font(),
                &ctx(),
                (0, 0),
                &Language::new("en_US"),
            );
            d.batches().iter().any(|batch| {
                matches!(&batch.texture, UiTexture::Resource(location) if location.path == RESOURCE_PACKS_TEXTURE)
            })
        }

        let mut ordinary = ResourcePacksScreen::new(found(), &[]);
        assert!(!draws_arrow(&mut ordinary));
        let mut touch = ResourcePacksScreen::new(found(), &[]).with_touchscreen(true);
        assert!(draws_arrow(&mut touch));
    }

    #[test]
    fn touchscreen_uses_incompatibility_warning_text_without_pointer_hover() {
        fn font_vertices(draw: &DrawList) -> usize {
            draw.batches()
                .iter()
                .filter(|batch| matches!(&batch.texture, UiTexture::Font(_)))
                .map(|batch| batch.range.len())
                .sum()
        }

        let mut lang = Language::new("en_US");
        lang.insert("resourcePack.incompatible", "Incompatible");
        lang.insert(
            "resourcePack.incompatible.old",
            "Made for an older version of Minecraft",
        );
        let entry = PackEntry::new("p", "short", false);

        let mut ordinary = ResourcePacksScreen::new(vec![entry.clone()], &[]);
        ordinary.init(&ctx(), &lang);
        let mut ordinary_draw = DrawList::new();
        ordinary.draw(
            &mut ordinary_draw,
            &mut uniform_font(),
            &ctx(),
            (0, 0),
            &lang,
        );

        let mut touchscreen = ResourcePacksScreen::new(vec![entry], &[]).with_touchscreen(true);
        touchscreen.init(&ctx(), &lang);
        let mut touchscreen_draw = DrawList::new();
        touchscreen.draw(
            &mut touchscreen_draw,
            &mut uniform_font(),
            &ctx(),
            (0, 0),
            &lang,
        );

        assert!(
            font_vertices(&touchscreen_draw) > font_vertices(&ordinary_draw),
            "Java treats touchscreen rows as selected, so incompatible warning name/description must replace the normal text"
        );
    }

    #[test]
    fn draw_really_emits_both_translated_header_strings() {
        fn language(headers: (&str, &str)) -> Language {
            let mut lang = Language::new("en_US");
            lang.insert("resourcePack.available.title", headers.0);
            lang.insert("resourcePack.selected.title", headers.1);
            lang.insert("resourcePack.folderInfo", "");
            lang.insert("resourcePack.title", "");
            lang.insert("resourcePack.openFolder", "");
            lang.insert("gui.done", "");
            lang
        }

        let mut with = ResourcePacksScreen::new(Vec::new(), &[]);
        with.init(&ctx(), &language(("A", "B")));
        let mut with_draw = DrawList::new();
        with.draw(
            &mut with_draw,
            &mut uniform_font(),
            &ctx(),
            (0, 0),
            &language(("A", "B")),
        );

        let mut without = ResourcePacksScreen::new(Vec::new(), &[]);
        without.init(&ctx(), &language(("", "")));
        let mut without_draw = DrawList::new();
        without.draw(
            &mut without_draw,
            &mut uniform_font(),
            &ctx(),
            (0, 0),
            &language(("", "")),
        );

        assert_eq!(
            with_draw.vertices().len() - without_draw.vertices().len(),
            2 * 2 * (2 * 6 + 6),
            "two bold-underlined one-glyph headers: doubled glyph plus underline, in both shadow and foreground passes"
        );
    }

    #[test]
    fn overflowing_columns_get_independent_right_inset_scrollbars() {
        let many: Vec<PackEntry> = (0..12)
            .map(|i| PackEntry::new(format!("pack{i}.zip"), "d", true))
            .collect();
        let enabled: Vec<String> = (0..6).map(|i| format!("pack{i}.zip")).collect();
        let short = ScreenCtx::new(ScaledResolution::new(854, 200, 1, false), 0.0);
        let mut s = ResourcePacksScreen::new(many, &enabled);
        s.init(&short, &Language::new("en_US"));
        for list in &s.lists {
            let bar = list.scrollbar().expect("six rows plus header overflow");
            assert_eq!(bar.x, list.right - 6);
            assert_eq!((bar.track_top, bar.track_bottom), (LISTS_TOP, 149));
        }
    }

    // ---- the search field -----------------------------------------------------------------

    fn named(name: &str, description: &str) -> PackEntry {
        PackEntry::new(name, description, true)
    }

    fn names(s: &ResourcePacksScreen, column: PackColumn) -> Vec<String> {
        s.shown(column)
            .iter()
            .map(|&i| s.column(column)[i].name.clone())
            .collect()
    }

    #[test]
    fn the_search_matches_every_word_in_the_name_or_description_whatever_the_case_or_codes() {
        let pack = named(
            "Crisp 32x.zip",
            "\u{a7}6The \u{a7}lcrisp\u{a7}r look, doubled",
        );
        assert!(pack_matches(&pack, ""));
        assert!(pack_matches(&pack, "   "));
        assert!(pack_matches(&pack, "CRIS"));
        assert!(pack_matches(&pack, "32X"), "the name");
        assert!(pack_matches(&pack, "crisp doubled"), "a word from each");
        assert!(
            pack_matches(&pack, "the crisp look"),
            "codes between words are ignored"
        );
        assert!(pack_matches(&pack, "\u{a7}6cris"), "and in the query");
        assert!(
            !pack_matches(&pack, "crisp pvp"),
            "every word must be there"
        );
        assert!(!pack_matches(&pack, "6the"), "a code's letter is not text");
    }

    /// The filter hides rows only: a click on a row moves the pack that row shows, the move is
    /// vanilla's over the whole column, and the settings get the whole selection.
    #[test]
    fn the_search_filters_both_columns_and_a_click_moves_the_pack_its_row_shows() {
        let packs = vec![
            named("beta.zip", "second"),
            named("gamma.zip", "third"),
            named("alpha.zip", "first"),
            named("delta.zip", "fourth"),
        ];
        let mut s = ResourcePacksScreen::new(packs, &["alpha.zip".into(), "delta.zip".into()]);
        s.init(&ctx(), &Language::new("en_US"));
        assert_eq!(names(&s, PackColumn::Available), ["beta.zip", "gamma.zip"]);

        // gamma is the second available pack but the first row shown.
        s.set_search("THIRD");
        assert_eq!(names(&s, PackColumn::Available), ["gamma.zip"]);
        assert!(names(&s, PackColumn::Selected).is_empty());
        let row = s.row_rect(PackColumn::Available, 1);
        assert_eq!(row, s.lists[0].slot_rect(0));
        s.mouse_clicked(row.x + 4, row.y + 4, 0);
        assert_eq!(
            s.to_settings_order(),
            ["alpha.zip", "delta.zip", "gamma.zip"],
            "gamma, on top"
        );
        assert_eq!(names(&s, PackColumn::Selected), ["gamma.zip"]);
        assert!(names(&s, PackColumn::Available).is_empty());

        // Out again: back to the top of the available column, still shown.
        let row = s.row_rect(PackColumn::Selected, 0);
        s.mouse_clicked(row.x + 4, row.y + 20, 0);
        assert_eq!(s.to_settings_order(), ["alpha.zip", "delta.zip"]);
        assert_eq!(names(&s, PackColumn::Available), ["gamma.zip"]);

        // A search with no result hides everything; clearing it shows everything again.
        s.set_search("zzz");
        assert!(names(&s, PackColumn::Available).is_empty());
        assert!(names(&s, PackColumn::Selected).is_empty());
        s.set_search("");
        assert_eq!(names(&s, PackColumn::Available), ["gamma.zip", "beta.zip"]);
        assert_eq!(
            names(&s, PackColumn::Selected),
            ["delta.zip", "alpha.zip", "Default"]
        );
        let mut settings = GameSettings::default();
        s.apply(&mut settings);
        assert_eq!(settings.resource_packs, ["alpha.zip", "delta.zip"]);
    }

    #[test]
    fn typing_edits_the_search_and_escape_clears_it_before_the_screen_closes() {
        let mut s = ResourcePacksScreen::new(found(), &[]);
        s.init(&ctx(), &Language::new("en_US"));
        let mut clipboard = keys::MemoryClipboard::default();
        let none = Modifiers::NONE;
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        };
        assert!(
            !s.key_typed(None, keys::ESCAPE, none, &mut clipboard),
            "no search: Escape closes the screen"
        );
        for c in "Al".chars() {
            assert!(s.key_typed(Some(c), 0, none, &mut clipboard));
        }
        assert_eq!(s.search(), "Al");
        assert_eq!(names(&s, PackColumn::Available), ["alpha.zip"]);
        assert!(s.key_typed(None, keys::BACKSPACE, none, &mut clipboard));
        assert_eq!(s.search(), "A");
        // Not typed: the section sign and control characters.
        for c in ['\u{a7}', '\t', '\u{7f}'] {
            assert!(!s.key_typed(Some(c), 0, none, &mut clipboard), "{c:?}");
        }
        assert_eq!(s.search(), "A");
        // Ctrl+A, then a character replaces the query; Ctrl+V pastes what may be typed.
        assert!(s.key_typed(Some('\u{1}'), keys::A, ctrl, &mut clipboard));
        assert!(s.key_typed(Some('o'), 0, none, &mut clipboard));
        assert_eq!(s.search(), "o");
        clipboard.set("ld\u{a7}c\n zip");
        assert!(s.key_typed(Some('\u{16}'), keys::V, ctrl, &mut clipboard));
        assert_eq!(s.search(), "oldc zip");
        assert!(names(&s, PackColumn::Available).is_empty());
        s.set_search(&"x".repeat(60));
        assert_eq!(s.search().chars().count(), SEARCH_MAX_CHARS);
        // Escape with a search clears it and keeps the screen; the next one closes it.
        assert!(s.key_typed(None, keys::ESCAPE, none, &mut clipboard));
        assert!(!s.searching());
        assert_eq!(names(&s, PackColumn::Available).len(), 3);
        assert!(!s.key_typed(None, keys::ESCAPE, none, &mut clipboard));
    }

    #[test]
    fn the_cross_clears_the_search_and_the_field_takes_its_clicks() {
        let mut s = ResourcePacksScreen::new(found(), &[]);
        s.init(&ctx(), &Language::new("en_US"));
        s.set_search("beta");
        let field = s.search_rect;
        assert!(field.bottom() < LISTS_TOP, "above the lists");
        assert_eq!(s.mouse_clicked(field.x + 4, field.y + 4, 0), Action::None);
        assert!(s.searching(), "the field itself keeps the query");
        let cross = s.search_clear_rect();
        assert!(field.contains(cross.x, cross.y));
        s.mouse_clicked(cross.x + cross.width / 2, cross.y + cross.height / 2, 0);
        assert!(!s.searching());
        assert_eq!(names(&s, PackColumn::Available).len(), 3);
    }

    /// The field draws a placeholder while empty, the query once typed, and the cross with it.
    #[test]
    fn the_field_draws_its_placeholder_then_the_query_and_the_cross() {
        let mut s = ResourcePacksScreen::new(found(), &[]);
        s.init(&ctx(), &Language::new("en_US"));
        let field = s.search_rect;
        let draw = |s: &mut ResourcePacksScreen| {
            let mut d = DrawList::new();
            s.draw(
                &mut d,
                &mut uniform_font(),
                &ctx(),
                (0, 0),
                &Language::new("en_US"),
            );
            d.vertices()
                .iter()
                .filter(|v| {
                    v.pos[0] >= field.x as f32
                        && v.pos[0] <= field.right() as f32
                        && v.pos[1] >= field.y as f32
                        && v.pos[1] <= field.bottom() as f32
                })
                .count()
        };
        let empty = draw(&mut s);
        assert!(empty > 0, "the pill, the magnifier and the placeholder");
        s.set_search("beta");
        let typed = draw(&mut s);
        assert!(typed > 0);
        assert_ne!(
            typed, empty,
            "the query and the cross instead of the placeholder"
        );
    }
}
