//! The default pack's unicode glyphs behind the cells a resource pack's own unicode pages leave
//! blank ("Unicode font for symbols", [`super::FontRenderer::set_unicode_symbols`]).
//!
//! A resource pack can ship its own `textures/font/unicode_page_XX.png` (and its own
//! `font/glyph_sizes.bin`). Vanilla then draws every character of such a page from the pack's
//! sheet, a cell the pack left empty included: that character shows as nothing. With the setting
//! on, a character whose cell is empty in the pack's page while the default pack's page draws it
//! is measured and drawn from the default pack's page ([`super::FontTexture::DefaultUnicodePage`])
//! with the default pack's width. A cell the pack did draw keeps the pack's drawing.
//!
//! [`UnicodeFallback::load`] scans once per pack stack, and only the pages a pack above the
//! default overrides: one alpha scan of each of the two sheets. Nothing is read per frame.

use mc_assets::{ResourceLocation, ResourceManager};

use super::glyphs::{unicode_page_location, GLYPH_SIZES};

/// Which unicode cells take the default pack's glyph, and the default pack's widths.
#[derive(Clone)]
pub struct UnicodeFallback {
    /// Per page, the set of cells (bit `cell` of four words) to draw from the default pack's
    /// page: empty in the top pack's page, drawn in the default pack's.
    pages: Box<[[u64; 4]; 256]>,
    /// The default pack's `glyph_sizes.bin`, when a pack above it ships its own.
    default_widths: Option<Box<[u8; 0x1_0000]>>,
}

impl Default for UnicodeFallback {
    fn default() -> Self {
        Self {
            pages: Box::new([[0; 4]; 256]),
            default_widths: None,
        }
    }
}

impl std::fmt::Debug for UnicodeFallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let cells: u32 = self
            .pages
            .iter()
            .flatten()
            .map(|word| word.count_ones())
            .sum();
        f.debug_struct("UnicodeFallback")
            .field("cells", &cells)
            .field("default_widths", &self.default_widths.is_some())
            .finish()
    }
}

/// Which of a unicode page's 256 cells hold any drawing (a pixel with non-zero alpha), for a
/// sheet of any size that is a 16 x 16 grid; `None` when it will not decode.
fn page_ink(png: &[u8]) -> Option<[bool; 256]> {
    let image = mc_assets::decode_texture_png(png).ok()?.to_rgba8();
    let (width, height) = image.dimensions();
    let (cell_w, cell_h) = (width / 16, height / 16);
    if cell_w == 0 || cell_h == 0 {
        return None;
    }
    let mut inked = [false; 256];
    for (cell, slot) in inked.iter_mut().enumerate() {
        let (x0, y0) = ((cell as u32 % 16) * cell_w, (cell as u32 / 16) * cell_h);
        *slot =
            (y0..y0 + cell_h).any(|y| (x0..x0 + cell_w).any(|x| image.get_pixel(x, y).0[3] != 0));
    }
    Some(inked)
}

impl UnicodeFallback {
    /// Scan the pack stack. For every unicode page that the top pack providing it and the
    /// lowest one (the default) both have, in different versions: the cells empty in the top
    /// pack's page and drawn in the default's. A top page that will not decode counts as empty
    /// everywhere; a default page that will not decode adds nothing. Also keeps the default
    /// pack's `glyph_sizes.bin` when a pack above it ships another one.
    ///
    /// Packs are found by listing (`ResourceManager::list_files_by_pack`), which the folder and
    /// zip packs a player installs support.
    #[must_use]
    pub fn load(assets: &ResourceManager) -> Self {
        let mut fallback = Self::default();
        let by_pack = assets.list_files_by_pack("minecraft", "textures/font/");
        for page in 0..=255u8 {
            let location = unicode_page_location(page);
            let providers: Vec<usize> = by_pack
                .iter()
                .enumerate()
                .filter(|(_, files)| files.contains(&location.path))
                .map(|(index, _)| index)
                .collect();
            let (Some(&top), Some(&default)) = (providers.first(), providers.last()) else {
                continue;
            };
            if top == default {
                continue;
            }
            let (Ok(pack), Ok(base)) = (
                assets.load_from_pack(top, &location),
                assets.load_from_pack(default, &location),
            ) else {
                continue;
            };
            if pack != base {
                fallback.add_page(page, &pack, &base);
            }
        }
        let sizes = assets.all_resources(&ResourceLocation::minecraft(GLYPH_SIZES));
        if let (Some(base), Some(top)) = (sizes.first(), sizes.last()) {
            if base.data != top.data {
                fallback.set_default_widths(&base.data);
            }
        }
        fallback
    }

    /// Record page `page` from the PNG bytes of the top pack's sheet and the default pack's.
    pub fn add_page(&mut self, page: u8, pack_png: &[u8], default_png: &[u8]) {
        let Some(base) = page_ink(default_png) else {
            return;
        };
        let pack = page_ink(pack_png).unwrap_or([false; 256]);
        let words = &mut self.pages[usize::from(page)];
        *words = [0; 4];
        for cell in 0..256 {
            if base[cell] && !pack[cell] {
                words[cell / 64] |= 1 << (cell % 64);
            }
        }
    }

    /// Use these bytes as the default pack's `glyph_sizes.bin` (ignored unless 65536 long).
    pub fn set_default_widths(&mut self, glyph_sizes: &[u8]) {
        self.default_widths = glyph_sizes.try_into().ok().map(Box::new);
    }

    /// Whether `unit` is drawn from the default pack's page.
    #[must_use]
    pub fn takes_default(&self, unit: u16) -> bool {
        let cell = usize::from(unit & 255);
        (self.pages[usize::from(unit >> 8)][cell / 64] >> (cell % 64)) & 1 == 1
    }

    /// The `glyph_sizes.bin` byte for `unit` from the default pack, given the active one's.
    #[must_use]
    pub fn default_width_byte(&self, unit: u16, active: u8) -> u8 {
        self.default_widths
            .as_ref()
            .map_or(active, |widths| widths[usize::from(unit)])
    }
}
