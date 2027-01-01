//! What a new player starts with on a PC whose graphics are built into the processor: a shorter
//! render distance and Fast clouds. Built-in graphics share the memory with everything else and
//! draw far land several times slower than a card of their own.
//!
//! Only for a start without a settings file: whoever has one keeps what is in it, vanilla's values
//! included. The two values are ordinary settings from then on.

use std::path::Path;

use mc_render::settings::GameSettings;

/// The render distance in chunks (12 otherwise).
const RENDER_DISTANCE: i32 = 8;
/// `clouds` as the options file counts: 0 off, 1 fast, 2 fancy.
const FAST_CLOUDS: i32 = 1;

/// Whether there is no settings file at `path`. One that is there and can't be read counts as one.
pub(crate) fn is_new_player(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

/// Lighten `settings` for a new player, once the graphics adapter is known. Returns whether it did.
pub(crate) fn lighten(
    settings: &mut GameSettings,
    new_player: bool,
    adapter: wgpu::DeviceType,
) -> bool {
    if !new_player || adapter != wgpu::DeviceType::IntegratedGpu {
        return false;
    }
    settings.render_distance_chunks = settings.render_distance_chunks.min(RENDER_DISTANCE);
    settings.clouds = settings.clouds.min(FAST_CLOUDS);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use wgpu::DeviceType;

    #[test]
    fn a_new_player_on_built_in_graphics_starts_lighter() {
        let defaults = GameSettings::default();
        assert_eq!((defaults.render_distance_chunks, defaults.clouds), (12, 2));
        let mut settings = defaults.clone();
        assert!(lighten(&mut settings, true, DeviceType::IntegratedGpu));
        assert_eq!((settings.render_distance_chunks, settings.clouds), (8, 1));
        // Nothing else changed.
        settings.render_distance_chunks = defaults.render_distance_chunks;
        settings.clouds = defaults.clouds;
        assert_eq!(settings.to_options_txt(), defaults.to_options_txt());
    }

    #[test]
    fn any_other_adapter_keeps_the_defaults() {
        for adapter in [
            DeviceType::DiscreteGpu,
            DeviceType::VirtualGpu,
            DeviceType::Cpu,
            DeviceType::Other,
        ] {
            let mut settings = GameSettings::default();
            assert!(!lighten(&mut settings, true, adapter), "{adapter:?}");
            let defaults = GameSettings::default().to_options_txt();
            assert_eq!(settings.to_options_txt(), defaults, "{adapter:?}");
        }
    }

    #[test]
    fn a_player_with_a_settings_file_keeps_it() {
        let dir = tempfile::tempdir().expect("temporary folder");
        let path = dir.path().join("options.txt");
        assert!(is_new_player(&path), "no file yet");
        // Even an empty one, one that holds the defaults and one that can't be read (a folder
        // here) belong to somebody.
        std::fs::write(&path, "").expect("write");
        assert!(!is_new_player(&path));
        GameSettings::default().save(&path).expect("save");
        assert!(!is_new_player(&path));
        assert!(!is_new_player(dir.path()));
        let mut settings = GameSettings::load(&path).expect("load");
        assert!(!lighten(
            &mut settings,
            is_new_player(&path),
            DeviceType::IntegratedGpu
        ));
        assert_eq!(settings.render_distance_chunks, 12);
        assert_eq!(settings.clouds, 2);
    }

    #[test]
    fn the_second_start_finds_the_first_ones_values() {
        let dir = tempfile::tempdir().expect("temporary folder");
        let path = dir.path().join("options.txt");
        let mut settings = GameSettings::load(&path).expect("a missing file is no error");
        assert!(lighten(
            &mut settings,
            is_new_player(&path),
            DeviceType::IntegratedGpu
        ));
        settings.save(&path).expect("save");
        // The player goes back to 12 chunks: it stays that way.
        let mut settings = GameSettings::load(&path).expect("load");
        assert_eq!((settings.render_distance_chunks, settings.clouds), (8, 1));
        settings.render_distance_chunks = 12;
        settings.save(&path).expect("save");
        let mut settings = GameSettings::load(&path).expect("load");
        assert!(!lighten(
            &mut settings,
            is_new_player(&path),
            DeviceType::IntegratedGpu
        ));
        assert_eq!((settings.render_distance_chunks, settings.clouds), (12, 1));
    }
}
