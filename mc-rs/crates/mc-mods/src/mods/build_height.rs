//! Build Height: on a Bed Wars map, how many blocks you can still stack up before the
//! build limit, and the blocks placed on the highest layer you can build on, darkened.
//!
//! # The layers
//!
//! A map's `max_build` ([`maps::MapLimits::max_build`]) is the **first layer the server refuses**:
//! a block placed at `y >= max_build` is taken back with "Build height limit reached!". So the
//! highest layer a player can place on is `max_build - 1` ([`top_layer`]). Proof: two recorded
//! Bed Wars matches, Crypt (`max_build` 96: every block tried at Y=96 refused, Y=95 kept) and
//! Unturned (93: refused at Y=93).
//!
//! At the bottom, `min_build` is read the same way, the last layer refused going down, so the
//! lowest layer a player can place on is `min_build + 1` ([`bottom_layer`]). No recorded refusal
//! confirms that yet.
//!
//! # Blocks left
//!
//! [`blocks_left`] counts the layers from your feet's block up to the top layer, both included:
//! each is a block you can still place by pillaring. Standing on a block of the top layer (feet
//! at `max_build`) it is 0. While you jump it counts from where your feet are, so it dips by one
//! in the air. When a block already fills your feet's layer in your column (a slab, stairs, a bed
//! or a carpet you stand on, a ladder you climb), that layer is not counted: the next block goes
//! on top of it (vanilla 1.8.9's `ItemBlock.onItemUse` moves past a block that is not
//! replaceable, and `World.canBlockBePlaced` places only into a replaceable material).
//!
//! # Where heights come from
//!
//! A Bed Wars game on a map in [`maps`] uses the map's limits. Elsewhere, "Custom height" (the
//! `manual_height` and `height` options) is used: on a Bed Wars map the table does not know, and
//! on any other server. In a lobby or another game on the same network the mod shows nothing.

pub mod maps;

use crate::category::Category;
use crate::descriptor::{
    HudElementDescriptor, ModDescriptor, OptionDescriptor, OptionKind, OptionValue,
};
use crate::hud::{HudAnchor, HudPlacement};
use crate::presets;

/// The mod's id in the catalog and the settings file. Its option ids `darkness`, `height` and
/// `manual_height` keep the meaning they had in an earlier Build Height mod, so files saved by
/// it come back with the same choices.
pub const ID: &str = "build_height";
/// Option: the "blocks left" readout.
pub const SHOW_COUNT: &str = "show_count";
/// Option: darken the top layer.
pub const DARKEN: &str = "darken";
/// Option: how dark, in percent.
pub const DARKNESS: &str = "darkness";
/// Option: darken the bottom layer too.
pub const BOTTOM_LAYER: &str = "bottom_layer";
/// Option: use [`HEIGHT`] where the map's height is not known.
pub const MANUAL_HEIGHT: &str = "manual_height";
/// Option: the highest layer you can place on, for [`MANUAL_HEIGHT`].
pub const HEIGHT: &str = "height";

static OPTIONS: [OptionDescriptor; 11] = [
    OptionDescriptor {
        id: SHOW_COUNT,
        label: "Blocks left",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "Shows how many blocks you can still stack up before the build limit.",
    },
    OptionDescriptor {
        id: DARKEN,
        label: "Darken top layer",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "Darkens wool, clay, glass, end stone, wood, obsidian, ladders and sponge \
                      on the highest layer you can build on.",
    },
    OptionDescriptor {
        id: DARKNESS,
        label: "Darkness",
        kind: OptionKind::Slider {
            min: 0.0,
            max: 100.0,
            step: 1.0,
            unit: "%",
            decimals: 0,
        },
        default: OptionValue::Float(50.0),
        description: "",
    },
    OptionDescriptor {
        id: BOTTOM_LAYER,
        label: "Darken bottom layer",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(false),
        description: "Also darkens the lowest layer you can build on, where the map's lower \
                      limit is known.",
    },
    OptionDescriptor {
        id: MANUAL_HEIGHT,
        label: "Custom height",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(false),
        description: "Uses the height below where the map's own isn't known: on Bed Wars maps \
                      missing from the table, and on other servers.",
    },
    OptionDescriptor {
        id: HEIGHT,
        label: "Highest block Y",
        kind: OptionKind::Slider {
            min: 1.0,
            max: 255.0,
            step: 1.0,
            unit: "",
            decimals: 0,
        },
        default: OptionValue::Float(100.0),
        description: "The highest layer you can place a block on. To find it, tower up until \
                      the server refuses a block and read the Y of the last one that stayed.",
    },
    presets::TEXT_COLOR,
    presets::TEXT_SHADOW,
    presets::BACKGROUND,
    presets::BACKGROUND_COLOR,
    presets::BRACKETS,
];

/// Under the boss bar, in the middle of the top edge.
static ELEMENTS: [HudElementDescriptor; 1] = [HudElementDescriptor {
    id: ID,
    name: "Build Height",
    default_placement: HudPlacement::new(HudAnchor::TopCenter, 0.0, 22.0),
}];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: ID,
    name: "Build Height",
    category: Category::Hud,
    description: "In Hypixel Bed Wars, shows how many blocks you can still stack up before the \
                  map's build limit, and darkens the blocks placed on the highest layer you can \
                  build on.",
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &ELEMENTS,
};

/// The highest layer a block can be placed on, below a `max_build` limit.
#[must_use]
pub const fn top_layer(max_build: i32) -> i32 {
    max_build - 1
}

/// The lowest layer a block can be placed on, above a `min_build` limit.
#[must_use]
pub const fn bottom_layer(min_build: i32) -> i32 {
    min_build + 1
}

/// The `max_build` limit for a "Highest block Y" of `height`.
#[must_use]
pub const fn max_build_for_height(height: i32) -> i32 {
    height + 1
}

/// Blocks you can still stack up with your feet at `feet_y`: the layers from your feet's block
/// (`floor(feet_y)`) to the top layer, both included, and never below 0. With
/// `feet_layer_taken` (a block that is not replaceable fills the feet's layer in the player's
/// column) the count starts one layer up, where the next block goes.
#[must_use]
pub fn blocks_left(feet_y: f64, feet_layer_taken: bool, max_build: i32) -> i32 {
    let feet = feet_y
        .floor()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
    let first_free = feet.saturating_add(i32::from(feet_layer_taken));
    max_build.saturating_sub(first_free).max(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layers_follow_the_first_refused_layer() {
        // Crypt: the server took back every block at Y=96 and kept Y=95.
        assert_eq!(top_layer(96), 95);
        // Unturned: refused at Y=93.
        assert_eq!(top_layer(93), 92);
        assert_eq!(bottom_layer(65), 66);
        // "Highest block Y" 95 is Crypt's limit.
        assert_eq!(max_build_for_height(95), 96);
        assert_eq!(top_layer(max_build_for_height(95)), 95);
    }

    #[test]
    fn blocks_left_counts_the_layers_you_can_still_fill() {
        let max = 96;
        // Standing on a block of the top layer (Y=95): feet at 96, nothing left.
        assert_eq!(blocks_left(96.0, false, max), 0);
        // Standing on Y=94: one more block (at 95).
        assert_eq!(blocks_left(95.0, false, max), 1);
        // Feet in the top layer mid-jump below it (the layer is air): that layer still counts.
        assert_eq!(blocks_left(95.5, false, max), 1);
        assert_eq!(blocks_left(95.999, false, max), 1);
        // On a bottom slab on the top layer: the slab fills 95, the next block would go to 96.
        assert_eq!(blocks_left(95.5, true, max), 0);
        // On a slab at 94: one more block (at 95).
        assert_eq!(blocks_left(94.5, true, max), 1);
        // Standing on the ground at Y=80 (feet 81): 81..=95 is 15 blocks.
        assert_eq!(blocks_left(81.0, false, max), 15);
        // Above the limit (on a map structure, or flying): never negative.
        assert_eq!(blocks_left(100.0, false, max), 0);
        assert_eq!(blocks_left(1.0e12, false, max), 0);
        assert_eq!(blocks_left(1.0e12, true, max), 0);
        // Fallen into the void.
        assert_eq!(blocks_left(-20.3, false, max), 117);
        assert!(blocks_left(f64::NEG_INFINITY, false, max) > 0);
        assert!(blocks_left(f64::NEG_INFINITY, true, max) > 0);
        assert_eq!(blocks_left(f64::NAN, false, max), max);
    }

    #[test]
    fn old_option_ids_keep_their_kinds() {
        // An earlier Build Height mod saved these three; their values must read back.
        let option = |id: &str| DESCRIPTOR.option(id).expect(id);
        assert!(
            matches!(option(DARKNESS).kind, OptionKind::Slider { min, max, .. }
            if min == 0.0 && max == 100.0)
        );
        assert!(
            matches!(option(HEIGHT).kind, OptionKind::Slider { min, max, .. }
            if min <= 1.0 && max >= 255.0)
        );
        assert!(matches!(option(MANUAL_HEIGHT).kind, OptionKind::Toggle));
    }
}
