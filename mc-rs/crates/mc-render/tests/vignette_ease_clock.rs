//! The ordinary HUD vignette eases by the clock, not by the frame.
//!
//! Vanilla 1.8.9's `GuiIngame.renderVignette` (1.7.10's too) moves `prevVignetteBrightness` 1% of
//! the way to `1 - Entity.getBrightness` on every rendered frame. At the 60 frames a second the
//! game was made for, the corners take about five seconds to go fully dark in a dark spot and as
//! long to clear again. Frame by frame at this client's frame rates (a thousand and more) they go
//! fully dark in a quarter of a second, so walking through a doorway or a short tunnel blacks the
//! screen's edges out. `OverlayPhase::set_vignette_brightness_at` eases as vanilla does at 60
//! frames a second whatever the frame rate. These tests drive it with an explicit millisecond
//! clock, as the frame driver does with its animation clock.

use mc_render::post::OverlayPhase;
use mc_render::{Gpu, GpuOptions, RenderError};

fn gpu() -> Option<Gpu> {
    match Gpu::headless(
        16,
        16,
        GpuOptions {
            vsync: false,
            sample_count: 1,
            low_power: false,
        },
    ) {
        Ok(gpu) => Some(gpu),
        Err(RenderError::NoAdapter) => {
            eprintln!("SKIP: no wgpu adapter on this machine");
            None
        }
        Err(e) => panic!("headless context creation failed: {e}"),
    }
}

/// A phase that has been outdoors long enough for its vignette to have cleared.
fn outdoors(gpu: &Gpu) -> OverlayPhase {
    let mut phase = OverlayPhase::new(gpu);
    phase.prev_vignette_brightness = 0.0;
    phase
}

/// Vanilla's value after `frames` rendered frames at player brightness 0 (a dark spot), from 0.
fn vanilla_dark_after(frames: i32) -> f32 {
    1.0 - 0.99_f32.powi(frames)
}

/// Renders frames at `fps` from `start_ms` until `end_ms` in a dark spot; the clock is in whole
/// milliseconds like the animation clock, so at high frame rates several frames share one.
fn run_dark(phase: &mut OverlayPhase, fps: u64, start_ms: u64, end_ms: u64) {
    let frames = (end_ms - start_ms) * fps / 1000;
    for frame in 0..=frames {
        phase.set_vignette_brightness_at(Some(0.0), start_ms + frame * 1000 / fps);
    }
}

#[test]
fn every_frame_rate_darkens_the_corners_as_vanilla_does_at_sixty() {
    let Some(gpu) = gpu() else { return };
    for fps in [60, 144, 260, 1000, 5000] {
        let mut phase = outdoors(&gpu);
        run_dark(&mut phase, fps, 10_000, 10_500);
        let half_second = phase.prev_vignette_brightness;
        run_dark(&mut phase, fps, 10_500, 15_000);
        let five_seconds = phase.prev_vignette_brightness;
        // Vanilla at 60 FPS: 30 frames in half a second, 300 in five.
        assert!(
            (half_second - vanilla_dark_after(30)).abs() < 0.01,
            "{fps} FPS: {half_second} after 0.5 s, vanilla at 60 FPS {}",
            vanilla_dark_after(30)
        );
        assert!(
            (five_seconds - vanilla_dark_after(300)).abs() < 0.01,
            "{fps} FPS: {five_seconds} after 5 s, vanilla at 60 FPS {}",
            vanilla_dark_after(300)
        );
    }
}

#[test]
fn leaving_a_dark_spot_clears_the_corners_as_slowly_as_at_sixty() {
    let Some(gpu) = gpu() else { return };
    for fps in [60, 1000] {
        let mut phase = OverlayPhase::new(&gpu);
        // `prevVignetteBrightness` starts fully dark (`1.0`), as after a long stay in the dark.
        assert_eq!(phase.prev_vignette_brightness, 1.0);
        for frame in 0..=fps {
            phase.set_vignette_brightness_at(Some(1.0), frame * 1000 / fps);
        }
        let after_one_second = phase.prev_vignette_brightness;
        assert!(
            (after_one_second - 0.99_f32.powi(60)).abs() < 0.01,
            "{fps} FPS: {after_one_second} one second into full light"
        );
    }
}

/// A frame without the vignette (Fast graphics, F1, no world) pauses the ease like vanilla's,
/// which only moves when `renderVignette` runs: the time spent paused does not count.
#[test]
fn a_frame_without_the_vignette_pauses_the_ease() {
    let Some(gpu) = gpu() else { return };
    let mut phase = outdoors(&gpu);
    run_dark(&mut phase, 60, 0, 1_000);
    let paused_at = phase.prev_vignette_brightness;
    phase.set_vignette_brightness_at(None, 1_016);
    assert_eq!(phase.prev_vignette_brightness, paused_at);
    phase.set_vignette_brightness_at(None, 30_000);
    phase.set_vignette_brightness_at(Some(0.0), 60_000);
    let resumed = phase.prev_vignette_brightness;
    assert!(
        resumed - paused_at <= 0.01 * (1.0 - paused_at) + 1e-6,
        "a minute paused moved the vignette from {paused_at} to {resumed}"
    );
}

/// A long frame (a stall, the clock jumping) moves the vignette by at most a few vanilla frames,
/// never straight to its target.
#[test]
fn one_long_frame_moves_the_vignette_a_little_not_all_the_way() {
    let Some(gpu) = gpu() else { return };
    let mut phase = outdoors(&gpu);
    phase.set_vignette_brightness_at(Some(0.0), 1_000);
    phase.set_vignette_brightness_at(Some(0.0), 31_000);
    let after_stall = phase.prev_vignette_brightness;
    assert!(after_stall > 0.0, "the long frame still counts");
    assert!(
        after_stall <= vanilla_dark_after(6) + 1e-6,
        "one 30 s frame moved the vignette to {after_stall}"
    );
}

/// However the frames fall, the value only ever moves toward its target and never past it.
#[test]
fn the_ease_never_overshoots() {
    let Some(gpu) = gpu() else { return };
    let mut phase = outdoors(&gpu);
    let mut now = 0;
    let mut previous = phase.prev_vignette_brightness;
    for step in [0, 1, 0, 3, 17, 250, 0, 2, 1_000, 16, 16, 17, 40_000, 5] {
        now += step;
        phase.set_vignette_brightness_at(Some(0.25), now);
        let value = phase.prev_vignette_brightness;
        assert!(value >= previous && value <= 0.75, "{previous} -> {value}");
        previous = value;
    }
}
