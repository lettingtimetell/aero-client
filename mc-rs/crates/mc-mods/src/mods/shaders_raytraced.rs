//! Ray Traced Shaders (id `shaders_raytraced`): hardware ray tracing. At night torches, lamps,
//! glowstone and lava light the world in color with real shadows, and streets and roofs open to
//! the sky are wet with puddles that mirror the lights. By day the sun dries them, warm sunlight
//! stands out from blue shade and falls into rooms through the windows. Rain (where the biome has
//! rain) turns the light grey and even and rings in the puddles, and lightning lights the world.
//! Metal and polished blocks reflect, and the water is ray traced whole (clear, rippled, with
//! caustics and reflections of the scene). Sun and moon shadows and ambient occlusion are traced
//! too, or, with path-traced lighting, light bounces between blocks.
//!
//! Keep the `id` and every option id stable (they are settings-file keys). The shader packs are
//! exclusive (client glue: `mc-client/src/app/mods/tw_shaders.rs`). The effect is
//! `mc_render::shaderpack::raytrace`. It needs a graphics card with ray tracing, Vulkan, and a
//! game that started with the pack on (`mc_render::ray_tracing`); without them only the pack's
//! bloom and colors show, and its menu entry says why.
//!
//! The `preset` choice trades looks for GPU time: picking one writes its [`QualityPreset`] values
//! into the quality settings it covers ([`PRESET_OPTIONS`]), and changing any of those afterwards
//! switches the choice to `Custom` (the client glue does both). The look settings (night, lights,
//! wetness, glow) are the player's own under every preset.

use crate::category::Category;
use crate::descriptor::{ModDescriptor, OptionDescriptor, OptionKind, OptionValue};

/// The mod's id.
pub const ID: &str = "shaders_raytraced";

/// `preset` choices, cheapest first, in [`PRESETS`] order, then `Custom`.
pub const PRESET_CHOICES: [&str; 6] = [
    "Performance",
    "Balanced",
    "High",
    "Ultra",
    "Path traced",
    "Custom",
];
/// `preset` index of `Custom`: the quality settings are the player's own.
pub const PRESET_CUSTOM: usize = 5;
/// The default preset index (Balanced).
pub const DEFAULT_PRESET: usize = 1;

/// `lighting` choices.
pub const LIGHTING_CHOICES: [&str; 2] = ["Ray traced", "Path traced"];
/// `lighting` index of ray-traced lighting (sky light and traced occlusion).
pub const LIGHTING_RAY_TRACED: usize = 0;
/// `lighting` index of path-traced lighting (light bounces between blocks).
pub const LIGHTING_PATH_TRACED: usize = 1;

/// One quality level: the values a `preset` choice writes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QualityPreset {
    /// `lighting` ([`LIGHTING_CHOICES`] index).
    pub lighting: usize,
    /// `half_resolution`.
    pub half_resolution: bool,
    /// `paths`: diffuse paths per pixel.
    pub paths: f32,
    /// `light_samples`: shadow rays toward block lights per pixel.
    pub light_samples: f32,
    /// `ambient_occlusion` (ray-traced lighting).
    pub ambient_occlusion: bool,
    /// `ao_radius` (ray-traced lighting).
    pub ao_radius: f32,
    /// `bounces` (path-traced lighting).
    pub bounces: f32,
}

/// The settings a preset writes, in [`QualityPreset`] field order.
pub const PRESET_OPTIONS: [&str; 7] = [
    "lighting",
    "half_resolution",
    "paths",
    "light_samples",
    "ambient_occlusion",
    "ao_radius",
    "bounces",
];

/// The presets, in [`PRESET_CHOICES`] order: each takes more GPU time than the one before
/// (`raytraced_gpu_timings` in `mc-client/tests/tw_raytraced_pictures.rs` measures them).
pub const PRESETS: [QualityPreset; 5] = [
    // Performance: lighting traced at half resolution.
    QualityPreset {
        lighting: LIGHTING_RAY_TRACED,
        half_resolution: true,
        paths: 1.0,
        light_samples: 1.0,
        ambient_occlusion: true,
        ao_radius: 2.0,
        bounces: 2.0,
    },
    // Balanced: full resolution, one ray of each kind. The default.
    QualityPreset {
        lighting: LIGHTING_RAY_TRACED,
        half_resolution: false,
        paths: 1.0,
        light_samples: 1.0,
        ambient_occlusion: true,
        ao_radius: 3.0,
        bounces: 2.0,
    },
    // High: two shadow rays toward the block lights, wider occlusion.
    QualityPreset {
        lighting: LIGHTING_RAY_TRACED,
        half_resolution: false,
        paths: 1.0,
        light_samples: 2.0,
        ambient_occlusion: true,
        ao_radius: 4.0,
        bounces: 2.0,
    },
    // Ultra: two paths per pixel (half the grain), wider occlusion still.
    QualityPreset {
        lighting: LIGHTING_RAY_TRACED,
        half_resolution: false,
        paths: 2.0,
        light_samples: 2.0,
        ambient_occlusion: true,
        ao_radius: 5.0,
        bounces: 2.0,
    },
    // Path traced: light bounces between blocks. The best looking and the most GPU time.
    QualityPreset {
        lighting: LIGHTING_PATH_TRACED,
        half_resolution: false,
        paths: 2.0,
        light_samples: 2.0,
        ambient_occlusion: true,
        ao_radius: 3.0,
        bounces: 3.0,
    },
];

/// The preset whose values these are, if any.
#[must_use]
pub fn matching_preset(values: &QualityPreset) -> Option<usize> {
    let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
    PRESETS.iter().position(|p| {
        p.lighting == values.lighting
            && p.half_resolution == values.half_resolution
            && near(p.paths, values.paths)
            && near(p.light_samples, values.light_samples)
            && p.ambient_occlusion == values.ambient_occlusion
            && near(p.ao_radius, values.ao_radius)
            && near(p.bounces, values.bounces)
    })
}

const fn percent(max: f32, step: f32) -> OptionKind {
    OptionKind::Slider {
        min: 0.0,
        max,
        step,
        unit: "%",
        decimals: 0,
    }
}

const fn count(max: f32) -> OptionKind {
    OptionKind::Slider {
        min: 1.0,
        max,
        step: 1.0,
        unit: "",
        decimals: 0,
    }
}

const D: QualityPreset = PRESETS[DEFAULT_PRESET];

// ---- Quality
const PRESET: OptionDescriptor = OptionDescriptor {
    id: "preset",
    label: "Preset",
    kind: OptionKind::Choice {
        choices: &PRESET_CHOICES,
    },
    default: OptionValue::Choice(DEFAULT_PRESET),
    description: "Looks against GPU time. Performance traces the lighting at half resolution; \
                  High and Ultra trace more rays for less grain; Path traced lets the light bounce \
                  between blocks, the best looking and by far the most GPU time. Changing a \
                  quality setting below switches this to Custom.",
};
const LIGHTING: OptionDescriptor = OptionDescriptor {
    id: "lighting",
    label: "Lighting",
    kind: OptionKind::Choice {
        choices: &LIGHTING_CHOICES,
    },
    default: OptionValue::Choice(D.lighting),
    description: "Ray traced: sky light with traced shadows and occlusion. Path traced: light \
                  bounces between blocks, so rooms, caves and streets take on the color of the \
                  lights around them.",
};
const HALF_RESOLUTION: OptionDescriptor = OptionDescriptor {
    id: "half_resolution",
    label: "Half-resolution lighting",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(D.half_resolution),
    description: "Traces the lighting at half resolution, about a quarter of the rays. Much \
                  faster and a little softer.",
};
const PATHS: OptionDescriptor = OptionDescriptor {
    id: "paths",
    label: "Rays per pixel",
    kind: count(4.0),
    default: OptionValue::Float(D.paths),
    description: "Lighting rays traced per pixel each frame. More is less grainy, settles faster \
                  when you move, and costs GPU time.",
};
const LIGHT_SAMPLES: OptionDescriptor = OptionDescriptor {
    id: "light_samples",
    label: "Light samples",
    kind: count(4.0),
    default: OptionValue::Float(D.light_samples),
    description: "Shadow rays toward the block lights per pixel. More is less grainy where many \
                  lights meet, and costs GPU time.",
};
const AMBIENT_OCCLUSION: OptionDescriptor = OptionDescriptor {
    id: "ambient_occlusion",
    label: "Ambient occlusion",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(D.ambient_occlusion),
    description: "Ray-traced soft shading in corners, under overhangs and between blocks.",
};
const AO_RADIUS: OptionDescriptor = OptionDescriptor {
    id: "ao_radius",
    label: "Occlusion radius",
    kind: OptionKind::Slider {
        min: 1.0,
        max: 8.0,
        step: 0.5,
        unit: " blocks",
        decimals: 1,
    },
    default: OptionValue::Float(D.ao_radius),
    description: "How far away a block still darkens a corner.",
};
const BOUNCES: OptionDescriptor = OptionDescriptor {
    id: "bounces",
    label: "Bounces",
    kind: count(4.0),
    default: OptionValue::Float(D.bounces),
    description: "How many times light bounces between blocks. More lights deep rooms and caves \
                  better and costs GPU time.",
};
const DENOISE: OptionDescriptor = OptionDescriptor {
    id: "denoise",
    label: "Denoiser",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(true),
    description: "Smooths the grain of the traced light over frames and neighboring pixels.",
};

// ---- Night
const NIGHT_BRIGHTNESS: OptionDescriptor = OptionDescriptor {
    id: "night_brightness",
    label: "Night brightness",
    kind: percent(200.0, 5.0),
    default: OptionValue::Float(60.0),
    description: "How much the darkest places still show at night, as a faint blue. Lower makes \
                  the lights stand out more; raise it if you lose players in the dark.",
};
const MOONLIGHT: OptionDescriptor = OptionDescriptor {
    id: "moonlight",
    label: "Moonlight",
    kind: percent(300.0, 5.0),
    default: OptionValue::Float(100.0),
    description: "How strongly the moon lights the world, with its own soft shadows.",
};
const EXPOSURE: OptionDescriptor = OptionDescriptor {
    id: "exposure",
    label: "Exposure",
    kind: OptionKind::Slider {
        min: -3.0,
        max: 3.0,
        step: 0.25,
        unit: " stops",
        decimals: 2,
    },
    default: OptionValue::Float(0.0),
    description: "Overall brightness. Nights are already brightened a little on their own.",
};

// ---- Block lights
const BLOCK_LIGHTS: OptionDescriptor = OptionDescriptor {
    id: "block_lights",
    label: "Colored block lights",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(true),
    description: "Torches, lanterns, lamps, glowstone, redstone, lava, fire and portals light \
                  their surroundings in their own color, with ray-traced shadows.",
};
const LIGHT_STRENGTH: OptionDescriptor = OptionDescriptor {
    id: "light_strength",
    label: "Light strength",
    kind: percent(400.0, 5.0),
    default: OptionValue::Float(100.0),
    description: "How bright the block lights are.",
};
const LIGHT_RANGE: OptionDescriptor = OptionDescriptor {
    id: "light_range",
    label: "Light range",
    kind: OptionKind::Slider {
        min: 50.0,
        max: 200.0,
        step: 5.0,
        unit: "%",
        decimals: 0,
    },
    default: OptionValue::Float(100.0),
    description: "How far each block light reaches.",
};
const LIGHT_SATURATION: OptionDescriptor = OptionDescriptor {
    id: "light_saturation",
    label: "Light color",
    kind: percent(200.0, 5.0),
    default: OptionValue::Float(125.0),
    description: "How colorful the lights are. Above 100% gives the neon look; 0% is white light.",
};
const LIGHT_FILL: OptionDescriptor = OptionDescriptor {
    id: "light_fill",
    label: "Bounce light",
    kind: percent(100.0, 5.0),
    default: OptionValue::Float(25.0),
    description: "A soft warm fill near block lights, standing in for light bouncing off walls.",
};
const EMISSIVE: OptionDescriptor = OptionDescriptor {
    id: "emissive",
    label: "Glowing blocks",
    kind: percent(400.0, 5.0),
    default: OptionValue::Float(150.0),
    description: "How brightly light sources themselves glow.",
};

// ---- Sun and sky
const SUNLIGHT: OptionDescriptor = OptionDescriptor {
    id: "sunlight",
    label: "Sunlight",
    kind: percent(200.0, 5.0),
    default: OptionValue::Float(100.0),
    description: "How strongly the sun lights the world. Higher makes sunny and shaded places \
                  differ more.",
};
const SUN_SHADOWS: OptionDescriptor = OptionDescriptor {
    id: "sun_shadows",
    label: "Sun and moon shadows",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(true),
    description: "Ray-traced shadows from the sun by day and the moon by night.",
};
const SUN_SOFTNESS: OptionDescriptor = OptionDescriptor {
    id: "sun_softness",
    label: "Shadow softness",
    kind: percent(100.0, 5.0),
    default: OptionValue::Float(35.0),
    description: "How soft shadow edges get further from what casts them.",
};
const SUN_PATH_TILT: OptionDescriptor = OptionDescriptor {
    id: "sun_path_tilt",
    label: "Sun path tilt",
    kind: OptionKind::Slider {
        min: 0.0,
        max: 40.0,
        step: 5.0,
        unit: "°",
        decimals: 0,
    },
    default: OptionValue::Float(30.0),
    description: "Tilts the sun's and moon's path toward the south, so at midday and midnight \
                  they light walls and cast shadows with a direction instead of straight down. \
                  The sky draws them on the same path. 0° is vanilla's path.",
};
const SKY_LIGHT: OptionDescriptor = OptionDescriptor {
    id: "sky_light",
    label: "Sky light",
    kind: percent(200.0, 5.0),
    default: OptionValue::Float(100.0),
    description: "Light from the open sky.",
};
const GI_STRENGTH: OptionDescriptor = OptionDescriptor {
    id: "gi_strength",
    label: "Bounce strength",
    kind: percent(200.0, 5.0),
    default: OptionValue::Float(100.0),
    description: "Path-traced lighting: how much light the bounces carry.",
};

const LIGHT_RAYS: OptionDescriptor = OptionDescriptor {
    id: "light_rays",
    label: "Light rays",
    kind: percent(100.0, 5.0),
    default: OptionValue::Float(40.0),
    description: "Soft rays of light around the sun when it is on screen, most of all when it is \
                  low. 0% turns them off.",
};
const CLOUD_SHADOWS: OptionDescriptor = OptionDescriptor {
    id: "cloud_shadows",
    label: "Cloud shadows",
    kind: percent(100.0, 5.0),
    default: OptionValue::Float(40.0),
    description: "By day, Minecraft's clouds throw soft shadows on the ground. 0% turns them off.",
};
const LIGHTNING: OptionDescriptor = OptionDescriptor {
    id: "lightning",
    label: "Lightning",
    kind: percent(100.0, 5.0),
    default: OptionValue::Float(100.0),
    description: "How strongly a lightning strike lights up the world around it. 0% leaves only \
                  the flash in the sky.",
};

// ---- Wet streets and reflections
const REFLECTIONS: OptionDescriptor = OptionDescriptor {
    id: "reflections",
    label: "Shiny blocks",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(true),
    description: "Iron, gold, diamond, emerald and lapis blocks, quartz, obsidian, prismarine \
                  and packed ice reflect the scene. A block with a specular map in your resource \
                  pack follows its map instead.",
};
const WATER_REFLECTIONS: OptionDescriptor = OptionDescriptor {
    id: "water_reflections",
    label: "Water reflections",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(true),
    description: "Water, glass and ice reflect the scene, including what is off screen.",
};
const WETNESS: OptionDescriptor = OptionDescriptor {
    id: "wetness",
    label: "Wet streets",
    kind: percent(100.0, 5.0),
    default: OptionValue::Float(40.0),
    description: "At night, surfaces open to the sky look rain-soaked and mirror the lights even \
                  when it is not raining. The sun dries them during the day, and deserts and \
                  snowy places stay dry.",
};
const RAIN_WETNESS: OptionDescriptor = OptionDescriptor {
    id: "rain_wetness",
    label: "Rain makes it wet",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(true),
    description: "Rain soaks everything open to the sky, except where it snows or never rains.",
};
const REAL_RAIN: OptionDescriptor = OptionDescriptor {
    id: "real_rain",
    label: "Realistic rain and snow",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(true),
    description: "Rain falls in fine streaks that splash on the ground, and snow in soft flakes, \
                  instead of Minecraft's falling sheets.",
};
const PUDDLES: OptionDescriptor = OptionDescriptor {
    id: "puddles",
    label: "Puddles",
    kind: percent(100.0, 5.0),
    default: OptionValue::Float(60.0),
    description: "Mirror-like puddles on wet ground.",
};

// ---- Water
const WATER_CLARITY: OptionDescriptor = OptionDescriptor {
    id: "water_clarity",
    label: "Water clarity",
    kind: OptionKind::Slider {
        min: 25.0,
        max: 300.0,
        step: 5.0,
        unit: "%",
        decimals: 0,
    },
    default: OptionValue::Float(100.0),
    description: "How deep you see into water. Shallow water is clear with a cyan tint; deeper \
                  water turns teal and blue.",
};
const WATER_WAVES: OptionDescriptor = OptionDescriptor {
    id: "water_waves",
    label: "Waves",
    kind: percent(200.0, 5.0),
    default: OptionValue::Float(100.0),
    description: "How much the water's surface ripples, bending what lies below and breaking up \
                  reflections. 0% is a still mirror.",
};
const CAUSTICS: OptionDescriptor = OptionDescriptor {
    id: "caustics",
    label: "Caustics",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(true),
    description: "Threads of sunlight or moonlight, focused by the waves, dance on the bottom of \
                  shallow water.",
};

// ---- Glow
const BLOOM: OptionDescriptor = OptionDescriptor {
    id: "bloom",
    label: "Bloom",
    kind: OptionKind::Toggle,
    default: OptionValue::Bool(true),
    description: "Bright lights glow into the air around them.",
};
const BLOOM_STRENGTH: OptionDescriptor = OptionDescriptor {
    id: "bloom_strength",
    label: "Bloom strength",
    kind: percent(100.0, 5.0),
    default: OptionValue::Float(30.0),
    description: "How much the lights glow.",
};

static OPTIONS: [OptionDescriptor; 38] = [
    PRESET,
    LIGHTING,
    HALF_RESOLUTION,
    PATHS,
    LIGHT_SAMPLES,
    AMBIENT_OCCLUSION,
    AO_RADIUS,
    BOUNCES,
    DENOISE,
    NIGHT_BRIGHTNESS,
    MOONLIGHT,
    EXPOSURE,
    BLOCK_LIGHTS,
    LIGHT_STRENGTH,
    LIGHT_RANGE,
    LIGHT_SATURATION,
    LIGHT_FILL,
    EMISSIVE,
    SUNLIGHT,
    SUN_SHADOWS,
    SUN_SOFTNESS,
    SUN_PATH_TILT,
    SKY_LIGHT,
    LIGHT_RAYS,
    CLOUD_SHADOWS,
    LIGHTNING,
    GI_STRENGTH,
    REFLECTIONS,
    WATER_REFLECTIONS,
    WETNESS,
    RAIN_WETNESS,
    REAL_RAIN,
    PUDDLES,
    WATER_CLARITY,
    WATER_WAVES,
    CAUSTICS,
    BLOOM,
    BLOOM_STRENGTH,
];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: ID,
    name: "Ray Traced Shaders",
    category: Category::Graphics,
    description: "Hardware ray tracing. Nights with colored block lights that cast real shadows, \
                  wet streets and puddles that mirror them, moonlight and glow; days with warm \
                  sun, blue shade and light through the windows; rain, storms and lightning; \
                  reflective metal and clear rippling water with caustics. Presets go from \
                  Performance to Path traced, where light bounces between blocks. Uses the LabPBR \
                  normal and specular maps of your resource packs. Needs a graphics card with ray \
                  tracing, Vulkan as the Graphics API, and a restart after you switch it on. Costs \
                  a lot of GPU time and is very slow on integrated graphics; for screenshots and \
                  exploring more than for PvP. One shader pack at a time; switches itself off \
                  while MSAA is on.",
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &[],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_option_id_is_unique_and_every_default_fits_its_kind() {
        for (i, option) in OPTIONS.iter().enumerate() {
            assert!(option.kind.accepts(&option.default), "{}", option.id);
            assert_eq!(
                option
                    .kind
                    .sanitize(option.default.clone(), &option.default),
                option.default,
                "{} default must survive sanitize",
                option.id
            );
            assert!(
                OPTIONS[..i].iter().all(|other| other.id != option.id),
                "duplicate id {}",
                option.id
            );
        }
        assert!(!DESCRIPTOR.default_enabled, "a shader pack is opt-in");
    }

    #[test]
    fn the_defaults_are_the_default_preset() {
        assert_eq!(PRESET_CHOICES.len(), PRESETS.len() + 1);
        assert_eq!(PRESET_CHOICES[PRESET_CUSTOM], "Custom");
        assert_eq!(PRESET_CHOICES[DEFAULT_PRESET], "Balanced");
        assert_eq!(matching_preset(&D), Some(DEFAULT_PRESET));
        for id in PRESET_OPTIONS {
            assert!(DESCRIPTOR.option(id).is_some(), "{id}");
        }
    }

    #[test]
    fn every_preset_is_its_own_and_sits_on_the_slider_grids() {
        for (i, p) in PRESETS.iter().enumerate() {
            assert_eq!(matching_preset(p), Some(i), "{}", PRESET_CHOICES[i]);
            assert!(p.lighting < LIGHTING_CHOICES.len());
            for (id, value) in [
                ("paths", p.paths),
                ("light_samples", p.light_samples),
                ("ao_radius", p.ao_radius),
                ("bounces", p.bounces),
            ] {
                let option = DESCRIPTOR.option(id).unwrap();
                let v = OptionValue::Float(value);
                assert_eq!(option.kind.sanitize(v.clone(), &option.default), v, "{id}");
            }
        }
        assert_eq!(
            PRESETS[PRESET_CHOICES.len() - 2].lighting,
            LIGHTING_PATH_TRACED,
            "the top preset path traces"
        );
    }
}
