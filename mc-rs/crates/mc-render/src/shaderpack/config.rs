//! [`CoreConfig`]: the core features a pack switches on.
//!
//! A pack is a set of its own phases plus one [`CoreConfig`]. The running pack's client glue
//! hands its config to [`ShaderCore::set_config`](super::ShaderCore::set_config) whenever its
//! settings change; `None` in a field switches that feature off and frees its GPU resources.
//! Every value is sanitized on the way in ([`CoreConfig::sanitized`]), so a hand-edited settings
//! file can never reach the GPU as a NaN or an absurd size.

/// Sun (or moon) shadows from a shadow map.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowSettings {
    /// Half the side of the shadowed square around the player, in blocks (32..=256).
    pub distance: f32,
    /// Shadow-map edge in texels: 1024, 2048 or 4096.
    pub resolution: u32,
    /// Penumbra width in shadow-map texels (0 = hard, up to 6).
    pub softness: f32,
    /// How much of the sky light a shadow takes away, 0..=1. Torches, lava and every other block
    /// light are never darkened by a shadow.
    pub strength: f32,
    /// Alpha-tested blocks (leaves, grass, flowers, glass panes) cast shadows.
    pub cutout_casters: bool,
    /// Players, mobs and dropped items cast shadows onto the world (they never receive them:
    /// entities keep vanilla's lighting, so a player in shade stays as easy to see).
    pub entity_casters: bool,
}

impl Default for ShadowSettings {
    fn default() -> Self {
        ShadowSettings {
            distance: 96.0,
            resolution: 2048,
            softness: 1.5,
            strength: 0.6,
            cutout_casters: true,
            entity_casters: true,
        }
    }
}

/// Direction-aware sun shading in place of vanilla's fixed per-face shading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightingSettings {
    /// The share of vanilla's daylight that comes straight from the sun (the rest is sky light
    /// from every direction), 0..=1. Higher = stronger contrast between lit and unlit sides.
    pub sun_share: f32,
    /// Golden sunrise and sunset colour, 0..=2 (1 = default).
    pub warmth: f32,
    /// Blue moonlight at night, 0..=2 (1 = default).
    pub night_blue: f32,
    /// The darkest a face turned away from the light gets, as a fraction of its sunlit
    /// brightness (0.2..=1). PvP: keep it high enough that shaded walls stay readable.
    pub shade_floor: f32,
}

impl Default for LightingSettings {
    fn default() -> Self {
        LightingSettings {
            sun_share: 0.55,
            warmth: 1.0,
            night_blue: 1.0,
            shade_floor: 0.55,
        }
    }
}

/// Shader water: wave normals, fresnel, reflections, a clearer colour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaterSettings {
    /// Wave normal strength, 0..=2 (0 = flat mirror).
    pub waves: f32,
    /// Screen-space reflections (else the sky colour only).
    pub reflections: bool,
    /// How see-through the water is, 0..=1 (0 = vanilla opacity, 1 = clearest).
    pub clarity: f32,
    /// Water tint (linear rgb), multiplied with the biome-tinted texture.
    pub tint: [f32; 3],
}

impl Default for WaterSettings {
    fn default() -> Self {
        WaterSettings {
            waves: 1.0,
            reflections: true,
            clarity: 0.45,
            tint: [1.0, 1.0, 1.0],
        }
    }
}

/// Plants and leaves sway in the wind (vertex shader).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WavingSettings {
    /// Grass, flowers, crops and other plants.
    pub plants: bool,
    /// Leaves and vines.
    pub leaves: bool,
    /// Amplitude multiplier, 0..=2 (1 = default, already subtle).
    pub strength: f32,
    /// Speed multiplier, 0.25..=3.
    pub speed: f32,
}

impl Default for WavingSettings {
    fn default() -> Self {
        WavingSettings {
            plants: true,
            leaves: true,
            strength: 1.0,
            speed: 1.0,
        }
    }
}

/// Bloom: bright areas glow (dual-filter, half resolution down to 1/32).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BloomSettings {
    /// How much glow is added, 0..=1.
    pub strength: f32,
    /// Brightness (linear luminance, 0..=1) where glow starts.
    pub threshold: f32,
    /// How far the glow spreads, 0..=1 (more blur levels).
    pub radius: f32,
}

impl Default for BloomSettings {
    fn default() -> Self {
        BloomSettings {
            strength: 0.12,
            threshold: 0.72,
            radius: 0.6,
        }
    }
}

/// The tone curve of [`TonemapSettings`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToneCurve {
    /// A soft filmic curve (shoulder and toe, hue preserving). The Classic default.
    #[default]
    Filmic,
    /// ACES-like (a fitted curve): punchier, a little warmer in the highlights.
    Aces,
    /// No curve: exposure, contrast and colour only.
    Linear,
}

/// Tone mapping and colour: the last step before the HUD.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TonemapSettings {
    /// The curve.
    pub curve: ToneCurve,
    /// Exposure in stops, -2..=2.
    pub exposure: f32,
    /// Contrast, 0.5..=1.5 (1 = unchanged).
    pub contrast: f32,
    /// Saturation, 0..=2 (1 = unchanged).
    pub saturation: f32,
    /// Vibrance: saturates muted colours more than vivid ones, -1..=1.
    pub vibrance: f32,
}

impl Default for TonemapSettings {
    fn default() -> Self {
        TonemapSettings {
            curve: ToneCurve::Filmic,
            exposure: 0.0,
            contrast: 1.05,
            saturation: 1.05,
            vibrance: 0.15,
        }
    }
}

/// Which core features a pack uses. `None` = off.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CoreConfig {
    /// Tilt of the sun's and moon's path toward the south, degrees (-45..=45, 0 = vanilla's path
    /// straight overhead). A tilted path gives noon shadows a direction and lights south walls;
    /// the sky draws the sun and moon on the same path while the pack runs.
    pub sun_tilt: f32,
    /// Sun and moon shadows.
    pub shadows: Option<ShadowSettings>,
    /// Direction-aware sun shading (also what makes shadows warm and cool).
    pub lighting: Option<LightingSettings>,
    /// Shader water.
    pub water: Option<WaterSettings>,
    /// Waving plants and leaves.
    pub waving: Option<WavingSettings>,
    /// Bloom.
    pub bloom: Option<BloomSettings>,
    /// Tone mapping and colour.
    pub tonemap: Option<TonemapSettings>,
}

impl CoreConfig {
    /// Every feature off.
    pub const OFF: CoreConfig = CoreConfig {
        sun_tilt: 0.0,
        shadows: None,
        lighting: None,
        water: None,
        waving: None,
        bloom: None,
        tonemap: None,
    };

    /// Whether the terrain draws with the pack's pipelines (any terrain-side feature is on).
    #[must_use]
    pub fn uses_terrain_variant(&self) -> bool {
        self.shadows.is_some()
            || self.lighting.is_some()
            || self.water.is_some()
            || self.waving.is_some()
    }

    /// Whether the final pass (bloom, tone map) runs.
    #[must_use]
    pub fn uses_final_pass(&self) -> bool {
        self.bloom.is_some() || self.tonemap.is_some()
    }

    /// What the mesher must write for this config (see [`PackMesh`]). Sun shading needs the
    /// flags too: it lights plants and leaves without a face shade, as vanilla draws them.
    #[must_use]
    pub fn mesh(&self) -> PackMesh {
        PackMesh {
            flat_shade: self.lighting.is_some(),
            flags: self.waving.is_some() || self.water.is_some() || self.lighting.is_some(),
            rt: false,
        }
    }

    /// The config with every value clamped into its documented range and every non-finite value
    /// replaced by its default.
    #[must_use]
    pub fn sanitized(self) -> CoreConfig {
        fn fin(value: f32, fallback: f32, lo: f32, hi: f32) -> f32 {
            if value.is_finite() {
                value.clamp(lo, hi)
            } else {
                fallback
            }
        }
        let shadows = self.shadows.map(|s| {
            let d = ShadowSettings::default();
            ShadowSettings {
                distance: fin(s.distance, d.distance, 32.0, 256.0),
                resolution: match s.resolution {
                    0..=1535 => 1024,
                    1536..=3071 => 2048,
                    _ => 4096,
                },
                softness: fin(s.softness, d.softness, 0.0, 6.0),
                strength: fin(s.strength, d.strength, 0.0, 1.0),
                cutout_casters: s.cutout_casters,
                entity_casters: s.entity_casters,
            }
        });
        let lighting = self.lighting.map(|l| {
            let d = LightingSettings::default();
            LightingSettings {
                sun_share: fin(l.sun_share, d.sun_share, 0.0, 1.0),
                warmth: fin(l.warmth, d.warmth, 0.0, 2.0),
                night_blue: fin(l.night_blue, d.night_blue, 0.0, 2.0),
                shade_floor: fin(l.shade_floor, d.shade_floor, 0.2, 1.0),
            }
        });
        let water = self.water.map(|w| {
            let d = WaterSettings::default();
            WaterSettings {
                waves: fin(w.waves, d.waves, 0.0, 2.0),
                reflections: w.reflections,
                clarity: fin(w.clarity, d.clarity, 0.0, 1.0),
                tint: [
                    fin(w.tint[0], 1.0, 0.0, 2.0),
                    fin(w.tint[1], 1.0, 0.0, 2.0),
                    fin(w.tint[2], 1.0, 0.0, 2.0),
                ],
            }
        });
        let waving = self.waving.map(|w| {
            let d = WavingSettings::default();
            WavingSettings {
                plants: w.plants,
                leaves: w.leaves,
                strength: fin(w.strength, d.strength, 0.0, 2.0),
                speed: fin(w.speed, d.speed, 0.25, 3.0),
            }
        });
        let bloom = self.bloom.map(|b| {
            let d = BloomSettings::default();
            BloomSettings {
                strength: fin(b.strength, d.strength, 0.0, 1.0),
                threshold: fin(b.threshold, d.threshold, 0.0, 1.0),
                radius: fin(b.radius, d.radius, 0.0, 1.0),
            }
        });
        let tonemap = self.tonemap.map(|t| {
            let d = TonemapSettings::default();
            TonemapSettings {
                curve: t.curve,
                exposure: fin(t.exposure, d.exposure, -2.0, 2.0),
                contrast: fin(t.contrast, d.contrast, 0.5, 1.5),
                saturation: fin(t.saturation, d.saturation, 0.0, 2.0),
                vibrance: fin(t.vibrance, d.vibrance, -1.0, 1.0),
            }
        });
        CoreConfig {
            sun_tilt: fin(self.sun_tilt, 0.0, -45.0, 45.0),
            shadows,
            lighting,
            water,
            waving,
            bloom,
            tonemap,
        }
    }
}

/// Which ray-traced look runs ([`RayTracingSettings::mode`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RtMode {
    /// Ray-traced sun and moon shadows, block lights, ambient occlusion and reflections over a
    /// sky-light ambient.
    #[default]
    RayTraced,
    /// Path-traced diffuse light: bounce rays replace the ambient and the occlusion.
    PathTraced,
}

/// The most diffuse paths a pixel traces ([`RayTracingSettings::paths`]).
pub const MAX_PATHS: u32 = 4;

/// The Ray Traced pack's settings (its presets pick the mode and the quality). Held by the core beside the
/// [`CoreConfig`] ([`super::ShaderCore::set_ray_tracing`]); `None` there = no ray tracing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RayTracingSettings {
    /// Ray traced or path traced.
    pub mode: RtMode,
    /// Trace the lighting at half resolution (each axis) and upsample it.
    pub half_resolution: bool,
    /// Sun and moon shadows by shadow rays.
    pub sun_shadows: bool,
    /// Sun and moon shadow softness, 0..=1 (0 = hard).
    pub sun_softness: f32,
    /// Torches, lava, glowstone and every other light block light the world, with ray-traced
    /// shadows.
    pub block_lights: bool,
    /// Shadow rays toward block lights per pixel, 1..=4.
    pub light_samples: u32,
    /// Block light brightness, 0..=4.
    pub light_strength: f32,
    /// Block light reach, 0.5..=2 (1 = vanilla's light radius).
    pub light_range: f32,
    /// Block light colour saturation, 0..=2 (1 = natural; higher = neon).
    pub light_saturation: f32,
    /// What vanilla's block light keeps as a bounce fill, 0..=1.
    pub light_fill: f32,
    /// Ray-traced ambient occlusion (the Ray Traced pack; path tracing has its own).
    pub ambient_occlusion: bool,
    /// Occlusion ray length in blocks, 1..=8.
    pub ao_radius: f32,
    /// Glossy blocks (metal, gem and polished blocks, ice) reflect the world.
    pub reflections: bool,
    /// Ray-traced reflections on water, glass and ice.
    pub water_reflections: bool,
    /// Surfaces open to the sky are wet, 0..=1 (0 = dry unless it rains).
    pub wetness: f32,
    /// Rain makes surfaces wet.
    pub rain_wetness: bool,
    /// The pack's own falling rain and snow instead of vanilla's curtain.
    pub real_rain: bool,
    /// Puddles on wet ground, 0..=1.
    pub puddles: f32,
    /// How brightly light blocks glow, 0..=4.
    pub emissive: f32,
    /// Sky light brightness, 0..=2.
    pub sky_light: f32,
    /// Sunlight brightness, 0..=2.
    pub sunlight: f32,
    /// How much of the sunlight the clouds hold back, 0..=1.
    pub cloud_shadows: f32,
    /// How strongly a lightning flash lights the world, 0..=1.
    pub lightning: f32,
    /// Moonlight brightness, 0..=3.
    pub moonlight: f32,
    /// A floor under the night's darkness, 0..=2 (0 = pitch black away from lights).
    pub night_brightness: f32,
    /// Exposure in stops, -3..=3.
    pub exposure: f32,
    /// Temporal accumulation and the edge-aware filter.
    pub denoise: bool,
    /// Path tracing: bounces per path, 1..=4.
    pub bounces: u32,
    /// Path tracing: bounce light strength, 0..=2.
    pub gi_strength: f32,
    /// Diffuse paths traced per pixel, 1..=[`MAX_PATHS`] (the higher presets).
    pub paths: u32,
    /// How far you see into water, 0.25..=3 (1 = default; higher = clearer).
    pub water_clarity: f32,
    /// Water wave strength, 0..=2 (0 = flat).
    pub water_waves: f32,
    /// Sunlight through the water's waves ripples on the floor below.
    pub caustics: bool,
}

impl Default for RayTracingSettings {
    fn default() -> Self {
        RayTracingSettings {
            mode: RtMode::RayTraced,
            half_resolution: false,
            sun_shadows: true,
            sun_softness: 0.35,
            block_lights: true,
            light_samples: 1,
            light_strength: 1.0,
            light_range: 1.0,
            light_saturation: 1.25,
            light_fill: 0.25,
            ambient_occlusion: true,
            ao_radius: 3.0,
            reflections: true,
            water_reflections: true,
            wetness: 0.0,
            rain_wetness: true,
            real_rain: true,
            puddles: 0.6,
            emissive: 1.5,
            sky_light: 1.0,
            sunlight: 1.0,
            cloud_shadows: 0.4,
            lightning: 1.0,
            moonlight: 1.0,
            night_brightness: 0.6,
            exposure: 0.0,
            denoise: true,
            bounces: 2,
            gi_strength: 1.0,
            paths: 1,
            water_clarity: 1.0,
            water_waves: 1.0,
            caustics: true,
        }
    }
}

impl RayTracingSettings {
    /// Every value clamped into its documented range; non-finite values become the default.
    #[must_use]
    pub fn sanitized(self) -> RayTracingSettings {
        fn fin(value: f32, fallback: f32, lo: f32, hi: f32) -> f32 {
            if value.is_finite() {
                value.clamp(lo, hi)
            } else {
                fallback
            }
        }
        let d = RayTracingSettings::default();
        RayTracingSettings {
            mode: self.mode,
            half_resolution: self.half_resolution,
            sun_shadows: self.sun_shadows,
            sun_softness: fin(self.sun_softness, d.sun_softness, 0.0, 1.0),
            block_lights: self.block_lights,
            light_samples: self.light_samples.clamp(1, 4),
            light_strength: fin(self.light_strength, d.light_strength, 0.0, 4.0),
            light_range: fin(self.light_range, d.light_range, 0.5, 2.0),
            light_saturation: fin(self.light_saturation, d.light_saturation, 0.0, 2.0),
            light_fill: fin(self.light_fill, d.light_fill, 0.0, 1.0),
            ambient_occlusion: self.ambient_occlusion,
            ao_radius: fin(self.ao_radius, d.ao_radius, 1.0, 8.0),
            reflections: self.reflections,
            water_reflections: self.water_reflections,
            wetness: fin(self.wetness, d.wetness, 0.0, 1.0),
            rain_wetness: self.rain_wetness,
            real_rain: self.real_rain,
            puddles: fin(self.puddles, d.puddles, 0.0, 1.0),
            emissive: fin(self.emissive, d.emissive, 0.0, 4.0),
            sky_light: fin(self.sky_light, d.sky_light, 0.0, 2.0),
            sunlight: fin(self.sunlight, d.sunlight, 0.0, 2.0),
            cloud_shadows: fin(self.cloud_shadows, d.cloud_shadows, 0.0, 1.0),
            lightning: fin(self.lightning, d.lightning, 0.0, 1.0),
            moonlight: fin(self.moonlight, d.moonlight, 0.0, 3.0),
            night_brightness: fin(self.night_brightness, d.night_brightness, 0.0, 2.0),
            exposure: fin(self.exposure, d.exposure, -3.0, 3.0),
            denoise: self.denoise,
            bounces: self.bounces.clamp(1, 4),
            gi_strength: fin(self.gi_strength, d.gi_strength, 0.0, 2.0),
            paths: self.paths.clamp(1, MAX_PATHS),
            water_clarity: fin(self.water_clarity, d.water_clarity, 0.25, 3.0),
            water_waves: fin(self.water_waves, d.water_waves, 0.0, 2.0),
            caustics: self.caustics,
        }
    }
}

/// What the terrain mesher writes for a pack. The default
/// (`flat_shade: false, flags: false, rt: false`) is vanilla meshing, byte for byte; any other
/// value re-meshes the world once when it changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct PackMesh {
    /// Leave vanilla's fixed per-face shade (top 1.0, sides 0.8 and 0.6, bottom 0.5) out of the
    /// vertex colour: the pack's sun shading replaces it.
    pub flat_shade: bool,
    /// Write material flags (plants, leaves, water) into the vertex's two spare light bytes, for
    /// waving plants and shader water.
    pub flags: bool,
    /// Also tag light blocks (torches, lava, glowstone, ...) and glossy blocks, for the
    /// ray-traced packs. Only with `flags`.
    pub rt: bool,
}

impl PackMesh {
    /// Vanilla meshing.
    pub const VANILLA: PackMesh = PackMesh {
        flat_shade: false,
        flags: false,
        rt: false,
    };

    /// Whether this is vanilla meshing.
    #[must_use]
    pub fn is_vanilla(self) -> bool {
        self == PackMesh::VANILLA
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizing_clamps_and_replaces_non_finite_values() {
        let config = CoreConfig {
            shadows: Some(ShadowSettings {
                distance: f32::NAN,
                resolution: 9000,
                softness: -1.0,
                strength: 2.0,
                cutout_casters: true,
                entity_casters: false,
            }),
            bloom: Some(BloomSettings {
                strength: f32::INFINITY,
                threshold: 0.5,
                radius: 0.5,
            }),
            ..CoreConfig::OFF
        }
        .sanitized();
        let shadows = config.shadows.unwrap();
        assert_eq!(shadows.distance, ShadowSettings::default().distance);
        assert_eq!(shadows.resolution, 4096);
        assert_eq!(shadows.softness, 0.0);
        assert_eq!(shadows.strength, 1.0);
        assert_eq!(
            config.bloom.unwrap().strength,
            BloomSettings::default().strength
        );
    }

    #[test]
    fn the_mesh_mode_follows_the_features() {
        assert!(CoreConfig::OFF.mesh().is_vanilla());
        let lit = CoreConfig {
            lighting: Some(LightingSettings::default()),
            ..CoreConfig::OFF
        };
        assert_eq!(
            lit.mesh(),
            PackMesh {
                flat_shade: true,
                flags: true,
                rt: false,
            }
        );
        let post_only = CoreConfig {
            bloom: Some(BloomSettings::default()),
            tonemap: Some(TonemapSettings::default()),
            ..CoreConfig::OFF
        };
        assert!(post_only.mesh().is_vanilla());
        assert!(!post_only.uses_terrain_variant());
        assert!(post_only.uses_final_pass());
    }
}
