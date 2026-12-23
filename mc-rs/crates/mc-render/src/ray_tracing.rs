//! Hardware ray tracing on the device: when a device is made with it, and why one has none.
//!
//! The Ray Traced shader pack needs ray queries ([`crate::Gpu::ray_tracing_features`]). Asking for
//! them is not free: on Vulkan the driver then loads its ray tracing part and every allocation gets a
//! device address, which takes start-up time and memory whether anything traces or not. So only a
//! start with that pack switched on asks ([`crate::ShellApp::wants_ray_tracing`]); every other
//! device is the one the game would make if ray tracing did not exist. A device cannot gain a
//! feature later: switching the pack on in a running game takes a restart, and
//! [`crate::Gpu::ray_tracing`] says so.

// `RenderError` is large on purpose (see `context.rs`).
#![allow(clippy::result_large_err)]

use crate::RenderError;

/// Environment variable that keeps ray tracing off whatever the settings say: `0`, `false`, `off`
/// or `no`, in any case. Any other value, and an empty one, changes nothing (it cannot switch ray
/// tracing on). For comparisons, and for a graphics driver that cannot take it.
pub const RAY_TRACING_ENV: &str = "MC_RAY_TRACING";

/// Whether [`RAY_TRACING_ENV`] lets a device ask for ray tracing. Read once.
pub(crate) fn allowed() -> bool {
    static ALLOWED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ALLOWED.get_or_init(|| !std::env::var(RAY_TRACING_ENV).is_ok_and(|value| is_off_word(&value)))
}

/// Whether `value` says off.
fn is_off_word(value: &str) -> bool {
    let value = value.trim();
    ["0", "false", "off", "no"]
        .iter()
        .any(|word| value.eq_ignore_ascii_case(word))
}

/// Whether the device can ray trace, and if not, why ([`crate::Gpu::ray_tracing`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RayTracing {
    /// It can.
    On,
    /// The graphics card can, but the game started without asking for it (the pack was off then).
    /// The next start with the pack on can.
    AfterRestart,
    /// The graphics card can, but not on DirectX 12, which the game runs on: it takes Vulkan.
    NeedsVulkan,
    /// The graphics card or its driver can't.
    Unsupported,
    /// The driver lists ray tracing but could not start with it; the game runs without.
    Refused,
    /// The graphics device was lost with the pack on, so the game switched the pack off until the
    /// player switches it on again. The client keeps this from one start to the next;
    /// [`crate::Gpu::ray_tracing`] never says it.
    DeviceLost,
    /// The last game ended while the graphics driver was building the pack's passes, so the game
    /// switched the pack off until the player switches it on again. Kept by the client too.
    EndedWhileBuilding,
    /// [`RAY_TRACING_ENV`] turned it off.
    TurnedOff,
}

/// What [`RayTracing::from_facts`] goes by.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Facts {
    /// The device has ray queries.
    pub device: bool,
    /// The graphics card has them on the API in use.
    pub adapter: bool,
    /// The start asked for them.
    pub asked: bool,
    /// [`RAY_TRACING_ENV`] lets a start ask.
    pub allowed: bool,
    /// The game runs on DirectX 12, Vulkan did not fail to start here, and the graphics card says
    /// it ray traces ([`dx12_card_ray_traces`]).
    pub on_vulkan: bool,
}

impl RayTracing {
    pub(crate) fn from_facts(facts: Facts) -> Self {
        if facts.device {
            RayTracing::On
        } else if !facts.allowed {
            RayTracing::TurnedOff
        } else if facts.adapter && facts.asked {
            RayTracing::Refused
        } else if facts.adapter {
            RayTracing::AfterRestart
        } else if facts.on_vulkan {
            RayTracing::NeedsVulkan
        } else {
            RayTracing::Unsupported
        }
    }

    /// Why there is no ray tracing, for the log; `None` when there is.
    #[must_use]
    pub fn why_not(self) -> Option<&'static str> {
        match self {
            RayTracing::On => None,
            RayTracing::AfterRestart => {
                Some("the pack was off when the game started; it ray traces after a restart")
            }
            RayTracing::NeedsVulkan => Some(
                "this graphics card can ray trace, but not on DirectX 12 here; set Graphics API to \
                 Vulkan in Video Settings and restart",
            ),
            RayTracing::Unsupported => {
                Some("this graphics card or its driver has no ray tracing (Vulkan ray queries)")
            }
            RayTracing::Refused => {
                Some("the graphics driver lists ray tracing but could not start with it")
            }
            RayTracing::DeviceLost => {
                Some("the graphics device was lost with the pack on, so the pack was switched off")
            }
            RayTracing::EndedWhileBuilding => Some(
                "the last game ended while the graphics driver was building the pack's passes, so \
                 the pack was switched off",
            ),
            RayTracing::TurnedOff => Some("MC_RAY_TRACING turned ray tracing off"),
        }
    }
}

/// Opens a device with ray tracing when `ask`, or, if that fails, the same device without it:
/// `open(true)`, then `open(false)`. A driver can list ray queries and still fail to make a device
/// with them. Without the second try the game would go on to another graphics API or another
/// graphics card, or not start at all.
pub(crate) fn open_with_or_without<T>(
    ask: bool,
    mut open: impl FnMut(bool) -> Result<T, RenderError>,
) -> Result<T, RenderError> {
    if ask {
        match open(true) {
            Ok(opened) => return Ok(opened),
            Err(error) => tracing::warn!(
                %error,
                "ray tracing: the graphics driver lists it but could not start with it; trying \
                 again without"
            ),
        }
    }
    open(false)
}

/// Whether the graphics card behind a DirectX 12 device ray traces: its driver tells Direct3D 12
/// any ray tracing tier (the same drivers then have ray queries on Vulkan). The DirectX 12 device
/// itself never has them in this game, whose shaders are built for shader model 5.1; ray queries
/// need 6.5.
#[cfg(windows)]
pub(crate) fn dx12_card_ray_traces(device: &wgpu::Device) -> bool {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_FEATURE_D3D12_OPTIONS5, D3D12_FEATURE_DATA_D3D12_OPTIONS5,
        D3D12_RAYTRACING_TIER_NOT_SUPPORTED,
    };

    // SAFETY: the guard keeps the device alive while it is read, and nothing below destroys it.
    let Some(hal) = (unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }) else {
        return false;
    };
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    // SAFETY: the query writes one `D3D12_FEATURE_DATA_D3D12_OPTIONS5`, which is what the pointer
    // and the size name; it lives past the call.
    let told = unsafe {
        hal.raw_device().CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS5,
            std::ptr::from_mut(&mut options).cast(),
            std::mem::size_of_val(&options) as u32,
        )
    };
    told.is_ok() && options.RaytracingTier != D3D12_RAYTRACING_TIER_NOT_SUPPORTED
}

/// No DirectX 12 here.
#[cfg(not(windows))]
pub(crate) fn dx12_card_ray_traces(_device: &wgpu::Device) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Gpu, GpuOptions};

    #[test]
    fn the_usual_off_words_turn_ray_tracing_off_and_nothing_else_does() {
        for word in ["0", "false", "FALSE", "off", "Off", "no", " no ", "NO\n"] {
            assert!(is_off_word(word), "{word:?}");
        }
        for word in ["", "1", "true", "on", "yes", "00", "none"] {
            assert!(!is_off_word(word), "{word:?}");
        }
    }

    #[test]
    fn the_reason_is_the_one_a_player_can_act_on() {
        let card = Facts {
            adapter: true,
            allowed: true,
            ..Facts::default()
        };
        let asked = Facts {
            asked: true,
            ..card
        };
        let dx12 = Facts {
            on_vulkan: true,
            allowed: true,
            ..Facts::default()
        };
        let none = Facts {
            allowed: true,
            ..Facts::default()
        };
        for (facts, expected) in [
            (
                Facts {
                    device: true,
                    ..asked
                },
                RayTracing::On,
            ),
            (card, RayTracing::AfterRestart),
            (asked, RayTracing::Refused),
            (dx12, RayTracing::NeedsVulkan),
            // Asking on DirectX 12 changes nothing: only Vulkan can.
            (
                Facts {
                    asked: true,
                    ..dx12
                },
                RayTracing::NeedsVulkan,
            ),
            (none, RayTracing::Unsupported),
            (
                Facts {
                    allowed: false,
                    ..asked
                },
                RayTracing::TurnedOff,
            ),
        ] {
            let got = RayTracing::from_facts(facts);
            assert_eq!(got, expected, "{facts:?}");
            assert_eq!(got.why_not().is_none(), got == RayTracing::On, "{got:?}");
        }
    }

    /// A driver that refuses ray tracing costs the player ray tracing, not the graphics card.
    #[test]
    fn a_refused_device_is_opened_again_without_ray_tracing() {
        let mut tried = Vec::new();
        let opened = open_with_or_without(true, |with| {
            tried.push(with);
            if with {
                Err(RenderError::NoAdapter)
            } else {
                Ok(with)
            }
        });
        assert_eq!(opened.ok(), Some(false));
        assert_eq!(tried, [true, false]);

        // Nothing is tried twice when the first device opens or ray tracing was not asked for.
        for ask in [true, false] {
            let mut tried = Vec::new();
            let opened = open_with_or_without(ask, |with| {
                tried.push(with);
                Ok(with)
            });
            assert_eq!(opened.ok(), Some(ask));
            assert_eq!(tried, [ask]);
        }

        // A device that opens neither way is an error, so the next graphics card has its turn.
        let failed = open_with_or_without(true, |_| Err::<(), _>(RenderError::NoAdapter));
        assert!(failed.is_err());
    }

    /// Only a context that asks gets ray queries, and every other one is made without them.
    #[test]
    fn a_context_has_ray_tracing_only_when_it_asked() {
        let Ok(plain) = Gpu::headless(16, 16, GpuOptions::default()) else {
            eprintln!("SKIP: no usable graphics adapter");
            return;
        };
        assert!(!plain.supports_ray_tracing());
        assert_ne!(plain.ray_tracing(), RayTracing::On);
        assert_ne!(plain.ray_tracing(), RayTracing::Refused, "it never asked");

        let Ok(asking) = Gpu::headless_ray_tracing(16, 16, GpuOptions::default()) else {
            panic!("the same adapter must open again");
        };
        if plain.ray_tracing() == RayTracing::AfterRestart {
            assert!(asking.supports_ray_tracing());
            assert_eq!(asking.ray_tracing(), RayTracing::On);
        } else {
            eprintln!("note: no ray queries here: {:?}", asking.ray_tracing());
            assert!(!asking.supports_ray_tracing());
            assert_eq!(asking.ray_tracing(), plain.ray_tracing());
        }
        // Everything but the ray queries is the same device.
        assert_eq!(
            asking.device.features() - Gpu::ray_tracing_features(),
            plain.device.features()
        );
        assert_eq!(asking.device.limits(), plain.device.limits());
    }
}
