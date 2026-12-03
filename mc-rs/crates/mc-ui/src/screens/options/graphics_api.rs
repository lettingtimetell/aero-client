//! The Graphics API option on Video Settings (Windows): Auto, Vulkan or DirectX 12.
//!
//! The setting is `GameSettings::graphics_api` (`graphicsApi` in `options.txt`). The GPU context
//! is built once, at startup, so a change applies when the game starts again: the screen says so
//! and offers to restart ([`super::OptionListScreen`]). What the option shows besides the
//! setting comes from the running session ([`GraphicsApiStatus`]): the API and GPU in use, what
//! Auto picks for that GPU, and the GPU vendor's recommendation
//! (`mc_render::context::API_RECOMMENDATIONS`).

use mc_render::context::{backend_label, ApiRecommendation, BackendOverride};

/// The running session's side of the Graphics API option, from the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsApiStatus {
    /// The API this session runs on.
    pub active: wgpu::Backend,
    /// The GPU's name, as the driver gives it.
    pub adapter: String,
    /// What Auto runs on with this GPU: the API it ran on when the session started with Auto,
    /// otherwise the vendor's recommendation (or Vulkan).
    pub auto_choice: BackendOverride,
    /// The GPU vendor's entry in `API_RECOMMENDATIONS`, if it has one.
    pub recommended: Option<ApiRecommendation>,
    /// `MC_GPU_BACKEND`, when it is set: it decides instead of the option.
    pub env: Option<BackendOverride>,
    /// The API asked for at startup when it could not start on this PC.
    pub fell_back_from: Option<BackendOverride>,
}

impl GraphicsApiStatus {
    /// The API `setting` runs on with this GPU: Auto's choice, or the API it names.
    #[must_use]
    pub fn runs_on(&self, setting: BackendOverride) -> BackendOverride {
        match setting {
            BackendOverride::Auto => self.auto_choice,
            explicit => explicit,
        }
    }

    /// Whether `setting` takes a restart to apply: it runs on another API than this session's.
    /// Never while `MC_GPU_BACKEND` decides.
    #[must_use]
    pub fn restart_needed(&self, setting: BackendOverride) -> bool {
        self.env.is_none() && self.runs_on(setting).backend() != Some(self.active)
    }
}

/// The option's label: "Graphics API: Auto (DirectX 12)", "Graphics API: Vulkan", "Graphics API:
/// DirectX 12 (Recommended)".
#[must_use]
pub fn label(setting: BackendOverride, status: &GraphicsApiStatus) -> String {
    let value = match setting {
        BackendOverride::Auto => format!("Auto ({})", status.auto_choice.label()),
        explicit
            if status
                .recommended
                .is_some_and(|entry| entry.api == explicit) =>
        {
            format!("{} (Recommended)", explicit.label())
        }
        explicit => explicit.label().to_owned(),
    };
    format!("Graphics API: {value}")
}

/// The option's tooltip, one line each.
#[must_use]
pub fn tooltip(setting: BackendOverride, status: &GraphicsApiStatus) -> Vec<String> {
    let mut lines = vec![
        "How the game talks to your graphics card.".to_owned(),
        format!(
            "In use: {} on {}",
            backend_label(status.active),
            status.adapter
        ),
    ];
    if let Some(entry) = status.recommended {
        lines.push(format!(
            "{}, recommended for your {}",
            entry.api.label(),
            entry.gpu_name
        ));
    }
    if let Some(failed) = status.fell_back_from {
        lines.push(format!("{} couldn't start on this PC.", failed.label()));
    }
    match status.env {
        Some(env) => lines.push(format!(
            "MC_GPU_BACKEND={} is set: it decides, not this option.",
            env.as_str()
        )),
        None if status.restart_needed(setting) => {
            lines.push("Restart to apply.".to_owned());
        }
        None => lines.push("A change applies when the game restarts.".to_owned()),
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_render::context::{recommended_api, AMD_VENDOR_ID, NVIDIA_VENDOR_ID};

    fn status(active: wgpu::Backend, vendor: u32) -> GraphicsApiStatus {
        let recommended = recommended_api(vendor, true);
        GraphicsApiStatus {
            active,
            adapter: "Test GPU".to_owned(),
            auto_choice: recommended.map_or(BackendOverride::Vulkan, |entry| entry.api),
            recommended,
            env: None,
            fell_back_from: None,
        }
    }

    #[test]
    fn auto_shows_its_choice_and_the_recommended_api_is_marked() {
        let amd = status(wgpu::Backend::Dx12, AMD_VENDOR_ID);
        assert_eq!(
            label(BackendOverride::Auto, &amd),
            "Graphics API: Auto (DirectX 12)"
        );
        assert_eq!(
            label(BackendOverride::Dx12, &amd),
            "Graphics API: DirectX 12 (Recommended)"
        );
        assert_eq!(label(BackendOverride::Vulkan, &amd), "Graphics API: Vulkan");

        let nvidia = status(wgpu::Backend::Vulkan, NVIDIA_VENDOR_ID);
        assert_eq!(
            label(BackendOverride::Auto, &nvidia),
            "Graphics API: Auto (Vulkan)"
        );
        assert_eq!(
            label(BackendOverride::Vulkan, &nvidia),
            "Graphics API: Vulkan (Recommended)"
        );
        assert_eq!(
            label(BackendOverride::Dx12, &nvidia),
            "Graphics API: DirectX 12"
        );

        let intel = status(wgpu::Backend::Vulkan, 0x8086);
        for api in BackendOverride::ALL {
            assert!(!label(api, &intel).contains("Recommended"), "{api:?}");
        }
        assert_eq!(
            label(BackendOverride::Auto, &intel),
            "Graphics API: Auto (Vulkan)"
        );
    }

    /// A restart is offered exactly when the choice runs on another API than the session.
    #[test]
    fn a_restart_is_needed_only_for_another_api() {
        let amd = status(wgpu::Backend::Dx12, AMD_VENDOR_ID);
        assert!(
            !amd.restart_needed(BackendOverride::Auto),
            "Auto is DX12 here"
        );
        assert!(!amd.restart_needed(BackendOverride::Dx12));
        assert!(amd.restart_needed(BackendOverride::Vulkan));

        let nvidia = status(wgpu::Backend::Vulkan, NVIDIA_VENDOR_ID);
        assert!(!nvidia.restart_needed(BackendOverride::Auto));
        assert!(nvidia.restart_needed(BackendOverride::Dx12));

        let forced = GraphicsApiStatus {
            env: Some(BackendOverride::Dx12),
            ..status(wgpu::Backend::Dx12, NVIDIA_VENDOR_ID)
        };
        assert!(
            !forced.restart_needed(BackendOverride::Vulkan),
            "MC_GPU_BACKEND decides"
        );
    }

    #[test]
    fn the_tooltip_names_the_api_the_gpu_and_the_recommendation() {
        let amd = status(wgpu::Backend::Dx12, AMD_VENDOR_ID);
        let lines = tooltip(BackendOverride::Auto, &amd);
        assert_eq!(lines[1], "In use: DirectX 12 on Test GPU");
        assert_eq!(lines[2], "DirectX 12, recommended for your AMD Radeon");
        assert_eq!(
            lines.last().map(String::as_str),
            Some("A change applies when the game restarts.")
        );
        assert_eq!(
            tooltip(BackendOverride::Vulkan, &amd)
                .last()
                .map(String::as_str),
            Some("Restart to apply.")
        );

        let fell_back = GraphicsApiStatus {
            fell_back_from: Some(BackendOverride::Dx12),
            ..status(wgpu::Backend::Vulkan, 0x8086)
        };
        let lines = tooltip(BackendOverride::Auto, &fell_back);
        assert!(lines
            .iter()
            .any(|line| line == "DirectX 12 couldn't start on this PC."));
        assert!(
            !lines.iter().any(|line| line.contains("recommended")),
            "no recommendation for this vendor"
        );
    }
}
