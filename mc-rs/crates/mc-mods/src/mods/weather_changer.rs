//! Weather Changer: shows the weather you choose without changing the server's.
//!
//! Keep the `id` and the option ids stable (they are settings-file keys); the `category` line must
//! name the mod's home in `crate::menu_layout`, which decides where the menu lists it (a test
//! keeps the two in step).
//!
//! The client hook (`mc-client/src/app/mods/wx_weather.rs`) feeds [`shown_weather`] into the
//! rain and thunder strengths vanilla 1.8.9's renderer reads (`World.getRainStrength` and
//! `World.getThunderStrength`): the rain and snow curtain, the darker sky, fog and light, the rain
//! splashes and the rain sound around you. Nothing is sent to the server, and the game's own
//! weather rules (a burning player put out by rain) keep following the server's weather.

use crate::category::Category;
use crate::descriptor::{ModDescriptor, OptionDescriptor, OptionKind, OptionValue};

/// The `weather` option's id.
pub const WEATHER: &str = "weather";
/// The `intensity` option's id.
pub const INTENSITY: &str = "intensity";
/// The `lightning` option's id.
pub const LIGHTNING: &str = "lightning";

/// The `weather` choices, in order.
pub const WEATHER_CHOICES: [&str; 5] = ["Server", "Clear", "Rain", "Thunder", "Snow"];
/// `weather`: the server's own weather (the default).
pub const SERVER: usize = 0;
/// `weather`: no rain, no thunder.
pub const CLEAR: usize = 1;
/// `weather`: rain, following the biomes as the server's rain does.
pub const RAIN: usize = 2;
/// `weather`: a thunderstorm, following the biomes as the server's does.
pub const THUNDER: usize = 3;
/// `weather`: snow everywhere, whatever the biome.
pub const SNOW: usize = 4;

/// The weather the mod shows, in vanilla's own terms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShownWeather {
    /// `World.rainingStrength`, `0..=1`.
    pub rain: f32,
    /// `World.thunderingStrength`, `0..=1`, before vanilla weights it by the rain.
    pub thunder: f32,
    /// Snow falls in every column, whatever its biome (no rain anywhere).
    pub snow_everywhere: bool,
}

impl ShownWeather {
    /// What vanilla 1.8.9's `World.getThunderStrength` reads back: the thunder weighted by the
    /// rain.
    #[must_use]
    pub fn effective_thunder(&self) -> f32 {
        self.thunder * self.rain
    }

    /// Vanilla 1.8.9's client-side `World.isRaining`: `getRainStrength(1) > 0.2`.
    #[must_use]
    pub fn is_raining(&self) -> bool {
        f64::from(self.rain) > 0.2
    }
}

/// The weather for a `weather` choice and an `intensity` in percent, or `None` for Server (the
/// server's weather, unchanged). An unknown choice is Server.
#[must_use]
pub fn shown_weather(choice: usize, intensity_percent: f32) -> Option<ShownWeather> {
    let intensity = if intensity_percent.is_finite() {
        (intensity_percent / 100.0).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let (rain, thunder, snow_everywhere) = match choice {
        CLEAR => (0.0, 0.0, false),
        RAIN => (intensity, 0.0, false),
        THUNDER => (intensity, 1.0, false),
        SNOW => (intensity, 0.0, true),
        _ => return None,
    };
    Some(ShownWeather {
        rain,
        thunder,
        snow_everywhere,
    })
}

static OPTIONS: [OptionDescriptor; 3] = [
    OptionDescriptor {
        id: WEATHER,
        label: "Weather",
        kind: OptionKind::Choice {
            choices: &WEATHER_CHOICES,
        },
        default: OptionValue::Choice(SERVER),
        description: "The weather you see. Server shows the server's own. Rain and Thunder fall \
                      as the server's rain does (snow where it is cold, nothing in deserts); \
                      Snow makes it snow everywhere.",
    },
    OptionDescriptor {
        id: INTENSITY,
        label: "Intensity",
        kind: OptionKind::Slider {
            min: 10.0,
            max: 100.0,
            step: 5.0,
            unit: "%",
            decimals: 0,
        },
        default: OptionValue::Float(100.0),
        description: "How heavy the rain, storm or snow is: fewer drops, a lighter sky and \
                      quieter rain below 100%.",
    },
    OptionDescriptor {
        id: LIGHTNING,
        label: "Lightning",
        kind: OptionKind::Toggle,
        default: OptionValue::Bool(true),
        description: "Distant lightning strikes and thunder now and then during Thunder. Only \
                      you see and hear them.",
    },
];

/// The catalog entry.
pub static DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "weather_changer",
    name: "Weather Changer",
    category: Category::World,
    description: "Shows the weather you choose without changing the server's: clear skies, \
                  rain, a thunderstorm or snow. Only you see it.",
    default_enabled: false,
    options: &OPTIONS,
    hud_elements: &[],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_is_the_default_and_changes_nothing() {
        assert_eq!(OPTIONS[0].default, OptionValue::Choice(SERVER));
        assert_eq!(WEATHER_CHOICES[SERVER], "Server");
        assert_eq!(shown_weather(SERVER, 100.0), None);
        assert_eq!(
            shown_weather(99, 100.0),
            None,
            "an unknown choice is Server"
        );
        assert!(!DESCRIPTOR.default_enabled, "off by default");
    }

    #[test]
    fn each_choice_sets_vanillas_rain_and_thunder() {
        let clear = shown_weather(CLEAR, 100.0).unwrap();
        assert_eq!(
            (clear.rain, clear.thunder, clear.snow_everywhere),
            (0.0, 0.0, false)
        );
        assert!(!clear.is_raining());
        let rain = shown_weather(RAIN, 100.0).unwrap();
        assert_eq!(
            (rain.rain, rain.thunder, rain.snow_everywhere),
            (1.0, 0.0, false)
        );
        assert!(rain.is_raining());
        let storm = shown_weather(THUNDER, 100.0).unwrap();
        assert_eq!((storm.rain, storm.thunder), (1.0, 1.0));
        assert_eq!(storm.effective_thunder(), 1.0);
        let snow = shown_weather(SNOW, 100.0).unwrap();
        assert_eq!(
            (snow.rain, snow.thunder, snow.snow_everywhere),
            (1.0, 0.0, true)
        );
    }

    #[test]
    fn intensity_scales_the_rain_and_so_the_weighted_thunder() {
        let storm = shown_weather(THUNDER, 40.0).unwrap();
        assert!((storm.rain - 0.4).abs() < 1e-6);
        assert_eq!(storm.thunder, 1.0, "raw thunder stays full");
        assert!(
            (storm.effective_thunder() - 0.4).abs() < 1e-6,
            "vanilla weights it by rain"
        );
        // Vanilla's own threshold, `(double) strength > 0.2`: a float 0.2 widens to just above
        // 0.2, so 20% already counts as raining; 15% does not.
        assert!(!shown_weather(RAIN, 15.0).unwrap().is_raining());
        assert!(shown_weather(RAIN, 20.0).unwrap().is_raining());
        // Out-of-range or broken values never reach the renderer.
        assert_eq!(shown_weather(RAIN, 250.0).unwrap().rain, 1.0);
        assert_eq!(shown_weather(RAIN, -5.0).unwrap().rain, 0.0);
        assert_eq!(shown_weather(RAIN, f32::NAN).unwrap().rain, 1.0);
        assert_eq!(shown_weather(CLEAR, 40.0).unwrap().rain, 0.0);
    }

    #[test]
    fn the_options_are_well_formed() {
        let mut seen = std::collections::HashSet::new();
        for option in DESCRIPTOR.options {
            assert!(option.kind.accepts(&option.default), "{}", option.id);
            assert!(seen.insert(option.id), "duplicate id {}", option.id);
        }
        assert_eq!(
            OPTIONS[0].kind,
            OptionKind::Choice {
                choices: &["Server", "Clear", "Rain", "Thunder", "Snow"]
            }
        );
        assert_eq!(
            [
                WEATHER_CHOICES[CLEAR],
                WEATHER_CHOICES[RAIN],
                WEATHER_CHOICES[THUNDER]
            ],
            ["Clear", "Rain", "Thunder"]
        );
        assert_eq!(WEATHER_CHOICES[SNOW], "Snow");
    }
}
