//! 3D Resolution: draws the world smaller than the window and stretches it, for slow graphics.
//!
//! A part of Image Quality in the menu. The drawing is `mc_render::pipeline::world_scale`; the
//! client glue is `mc-client/src/app/mods/render_scale.rs`. Off draws the world at the window's
//! size, as the game does.

use crate::category::Category;
use crate::descriptor::{ModDescriptor, OptionDescriptor, OptionKind, OptionValue};

/// The `scale` choices.
pub const SCALE_CHOICES: [&str; 3] = ["75%", "67%", "50%"];

/// The percent of the window's width and height for each [`SCALE_CHOICES`] index.
pub const SCALES: [u32; 3] = [75, 67, 50];

static OPTIONS: [OptionDescriptor; 1] = [OptionDescriptor {
    id: "scale",
    label: "Scale",
    kind: OptionKind::Choice {
        choices: &SCALE_CHOICES,
    },
    // The smallest: with a light scene the other two save about what the stretching costs.
    default: OptionValue::Choice(2),
    description: "How large the world is drawn, as a share of the window's width and height. \
                  Lower is faster and blurrier.",
}];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "render_scale",
    name: "3D Resolution",
    category: Category::Graphics,
    description: "Draws the world at a lower resolution and stretches it to fit, for slow \
                  graphics like a laptop's. It helps most with anti-aliasing, ambient occlusion, \
                  motion blur or volumetric clouds on. Menus, the HUD, your hand and name tags \
                  stay sharp. Off is full resolution. Replay videos are always full resolution.",
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &[],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModSettings;

    /// Whoever switches it on wants the gain, so it starts with the choice that gives most.
    #[test]
    fn it_starts_off_and_at_half() {
        let settings = ModSettings::new();
        assert!(!settings.enabled(DESCRIPTOR.id));
        assert_eq!(SCALES[settings.choice(DESCRIPTOR.id, "scale")], 50);
        for (choice, percent) in SCALE_CHOICES.iter().zip(SCALES) {
            assert_eq!(*choice, format!("{percent}%"));
        }
    }
}
