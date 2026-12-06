//! Darkened block layers for the Build Height mod.
//!
//! On a Bed Wars map the server refuses blocks at and above the map's build limit. The mod marks
//! the highest layer a player can still build on (and, as an option, the lowest one) by
//! darkening the blocks players place there, so a tower's last block is visible from afar.
//!
//! The mesher multiplies the colour of every vertex such a block emits by [`LayerShade::keep`]
//! (out of 255). Nothing else changes: light, culling, the visibility graph, the selection
//! outline and the world itself are untouched, and the alpha byte is kept.
//!
//! Cost: with no layer set (the default) one compare per block row of a section, 16 per section,
//! and the output is byte-identical to the mesher without this module. With a layer set, one
//! block-id match per non-air block on that layer only.

use mc_data::BlockState;

use super::vertex::TerrainVertex;

/// Which layers to darken and how much. Part of [`super::MeshSettings`].
///
/// Layers are absolute block Y values. [`LayerShade::OFF`] (the default) darkens nothing; any
/// value with no layer, or with `keep` 255, means the same and should be stored as `OFF`, so a
/// settings compare sees no change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerShade {
    /// The block Y of the top layer to darken.
    pub top: Option<i32>,
    /// The block Y of the bottom layer to darken.
    pub bottom: Option<i32>,
    /// How much of the colour stays, out of 255: 255 leaves blocks unchanged, 0 makes them black.
    pub keep: u8,
}

impl Default for LayerShade {
    fn default() -> Self {
        Self::OFF
    }
}

impl LayerShade {
    /// Darken nothing: vanilla meshing.
    pub const OFF: Self = Self {
        top: None,
        bottom: None,
        keep: 255,
    };

    /// A shade for `top` and `bottom`, or [`Self::OFF`] when it would change nothing.
    #[must_use]
    pub fn new(top: Option<i32>, bottom: Option<i32>, keep: u8) -> Self {
        let shade = Self { top, bottom, keep };
        if shade.is_off() {
            Self::OFF
        } else {
            shade
        }
    }

    /// Whether this darkens nothing.
    #[must_use]
    pub fn is_off(&self) -> bool {
        self.keep == u8::MAX || (self.top.is_none() && self.bottom.is_none())
    }

    /// Whether blocks on layer `y` are darkened.
    #[inline]
    #[must_use]
    pub fn darkens_layer(&self, y: i32) -> bool {
        !self.is_off() && (self.top == Some(y) || self.bottom == Some(y))
    }

    /// The vertical section indices (`y >> 4`) holding a darkened layer, without repeats. A
    /// mesh of any other section is the same with or without this shade.
    #[must_use]
    pub fn section_rows(&self) -> Vec<i32> {
        if self.is_off() {
            return Vec::new();
        }
        let mut rows: Vec<i32> = [self.top, self.bottom]
            .into_iter()
            .flatten()
            .map(|y| y >> 4)
            .collect();
        rows.sort_unstable();
        rows.dedup();
        rows
    }
}

/// Whether a block of this kind is darkened on a marked layer: the blocks Bed Wars players
/// place. Every colour and variant of each counts.
///
/// | id | block | why |
/// |---|---|---|
/// | 5 | `planks` | the shop's Wood |
/// | 19 | `sponge` | the shop's Sponge |
/// | 35 | `wool` | the shop's Wool, Bridge Eggs and Pop-up Towers |
/// | 49 | `obsidian` | the shop's Obsidian |
/// | 65 | `ladder` | the shop's Ladder and Pop-up Towers |
/// | 95 | `stained_glass` | the shop's Blast-Proof Glass |
/// | 121 | `end_stone` | the shop's End Stone |
/// | 159 | `stained_hardened_clay` | the shop's Hardened Clay |
#[inline]
#[must_use]
pub fn is_darkened_block(state: BlockState) -> bool {
    matches!(state.block().0, 5 | 19 | 35 | 49 | 65 | 95 | 121 | 159)
}

/// Multiply the colour of `vertices` by `keep / 255`, rounding to nearest. Alpha is kept.
pub fn darken(vertices: &mut [TerrainVertex], keep: u8) {
    let keep = u16::from(keep);
    for vertex in vertices {
        for channel in &mut vertex.color[..3] {
            *channel = ((u16::from(*channel) * keep + 127) / 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_is_the_default_and_anything_that_changes_nothing_is_off() {
        assert_eq!(LayerShade::default(), LayerShade::OFF);
        assert!(LayerShade::OFF.is_off());
        assert_eq!(LayerShade::new(None, None, 100), LayerShade::OFF);
        assert_eq!(LayerShade::new(Some(95), Some(60), 255), LayerShade::OFF);
        let on = LayerShade::new(Some(95), None, 128);
        assert!(!on.is_off());
        assert!(on.darkens_layer(95));
        assert!(!on.darkens_layer(94));
        assert!(!on.darkens_layer(96));
        assert!(!LayerShade::OFF.darkens_layer(95));
    }

    #[test]
    fn section_rows_cover_both_layers_once() {
        assert!(LayerShade::OFF.section_rows().is_empty());
        assert_eq!(LayerShade::new(Some(95), None, 0).section_rows(), [5]);
        assert_eq!(
            LayerShade::new(Some(95), Some(66), 0).section_rows(),
            [4, 5]
        );
        assert_eq!(LayerShade::new(Some(81), Some(80), 0).section_rows(), [5]);
        // Layer 0 and the top of the world.
        assert_eq!(
            LayerShade::new(Some(255), Some(0), 0).section_rows(),
            [0, 15]
        );
    }

    #[test]
    fn the_darkened_blocks_are_the_shop_blocks_by_registry_name() {
        let named = |name: &str| BlockState::new(mc_data::block_by_name(name).unwrap(), 0);
        for name in [
            "planks",
            "sponge",
            "wool",
            "obsidian",
            "ladder",
            "stained_glass",
            "end_stone",
            "stained_hardened_clay",
        ] {
            assert!(is_darkened_block(named(name)), "{name}");
        }
        // Every colour of wool and clay.
        let wool = mc_data::block_by_name("wool").unwrap();
        for meta in 0..16 {
            assert!(is_darkened_block(BlockState::new(wool, meta)));
        }
        for name in [
            "air",
            "stone",
            "glass",
            "hardened_clay",
            "log",
            "tnt",
            "chest",
            "bed",
            "water",
            "wooden_slab",
            "oak_stairs",
        ] {
            assert!(!is_darkened_block(named(name)), "{name}");
        }
    }

    #[test]
    fn darken_scales_colour_and_keeps_alpha() {
        let vertex = |color| TerrainVertex {
            pos: [0.0; 3],
            uv: [0.0; 2],
            color,
            light: [0; 4],
        };
        let mut vertices = [vertex([255, 128, 0, 255]), vertex([200, 100, 50, 77])];
        darken(&mut vertices, 128);
        assert_eq!(vertices[0].color, [128, 64, 0, 255]);
        assert_eq!(vertices[1].color, [100, 50, 25, 77]);
        let mut unchanged = [vertex([1, 2, 3, 4])];
        darken(&mut unchanged, 255);
        assert_eq!(unchanged[0].color, [1, 2, 3, 4]);
        darken(&mut unchanged, 0);
        assert_eq!(unchanged[0].color, [0, 0, 0, 4]);
    }
}
