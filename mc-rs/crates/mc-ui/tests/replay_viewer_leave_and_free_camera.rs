//! The replay viewer's controls, headless: Space in the free camera, the question before
//! leaving a replay, and Esc in the export window's file name box. A deterministic 5-pixel test
//! font and no GPU; controls are found the way a player finds them, by their tooltip.

use std::time::{Duration, Instant};

use mc_ui::font::{FontData, FontRenderer};
use mc_ui::screens::modmenu::glass::GlassFrame;
use mc_ui::screens::modmenu::text::MenuText;
use mc_ui::screens::replay::{
    key, CameraMode, ExportDialog, ExportSettings, PlaybackStatus, ReplayEnv, ReplayInfo,
    ReplayViewerOverlay, ViewerEvent,
};
use mc_ui::widget::keys::Modifiers;
use mc_ui::widget::DrawList;

const SCREEN: (f32, f32) = (1920.0, 1080.0);
const NONE: Modifiers = Modifiers::NONE;
const NO_EVENTS: [ViewerEvent; 0] = [];

/// The Minecraft font with every glyph 5 pixels wide.
fn uniform_font() -> FontRenderer {
    let mut img = image::RgbaImage::new(128, 128);
    for cell in 0..256u32 {
        let cx = (cell % 16) * 8;
        let cy = (cell / 16) * 8;
        for col in 0..4 {
            img.put_pixel(cx + col, cy + 2, image::Rgba([255, 255, 255, 255]));
        }
    }
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut png, image::ImageFormat::Png)
        .expect("encode");
    let data = FontData::from_parts(&png.into_inner(), &[0u8; 0x1_0000]).expect("font data");
    FontRenderer::new(data, false, false)
}

struct Env {
    text: MenuText,
    mc: FontRenderer,
    t0: Instant,
}

impl Env {
    fn new() -> Env {
        Env {
            text: MenuText::minecraft_only(),
            mc: uniform_font(),
            t0: Instant::now(),
        }
    }

    fn at(&self, ms: u64) -> Instant {
        self.t0 + Duration::from_millis(ms)
    }

    fn env(&mut self, ms: u64) -> ReplayEnv<'_> {
        ReplayEnv {
            text: &mut self.text,
            mc_font: &mut self.mc,
            screen: SCREEN,
            now: self.t0 + Duration::from_millis(ms),
            time_s: ms as f32 / 1000.0,
        }
    }
}

/// The first point (on a 4-pixel grid) whose control's tooltip says `label`.
fn find_tip(hits: &dyn Fn(f32, f32) -> Option<&'static str>, label: &str) -> Option<(f32, f32)> {
    let mut y = 0.0;
    while y < SCREEN.1 {
        let mut x = 0.0;
        while x < SCREEN.0 {
            if hits(x, y) == Some(label) {
                return Some((x, y));
            }
            x += 4.0;
        }
        y += 4.0;
    }
    None
}

fn info() -> ReplayInfo {
    ReplayInfo {
        title: "SkyWars on mc.example.net".to_owned(),
        server: "mc.example.net".to_owned(),
        started_unix_ms: 0,
        clip: false,
        has_mic: false,
        markers: Vec::new(),
        window_size: (1920, 1080),
    }
}

fn status(camera: CameraMode, playing: bool) -> PlaybackStatus {
    PlaybackStatus {
        duration_us: 120_000_000,
        time_us: 10_000_000,
        playing,
        camera,
        ..PlaybackStatus::default()
    }
}

/// The controls over a paused replay, drawn until their pop-in is over.
fn viewer(env: &mut Env) -> ReplayViewerOverlay {
    let mut overlay = ReplayViewerOverlay::new(info(), env.t0);
    overlay.set_status(status(CameraMode::Pov, false));
    let mut list = DrawList::new();
    for ms in (0..=600).step_by(16) {
        list.clear();
        let _ = overlay.build(&mut env.env(ms), &mut list);
    }
    overlay
}

fn frame(overlay: &mut ReplayViewerOverlay, env: &mut Env, ms: u64) -> GlassFrame {
    let mut list = DrawList::new();
    overlay.build(&mut env.env(ms), &mut list)
}

fn press_viewer(overlay: &mut ReplayViewerOverlay, (x, y): (f32, f32), now: Instant) {
    overlay.pointer_moved(x, y, now);
    overlay.mouse_pressed(x, y, 0, now);
    overlay.mouse_released(x, y, 0, now);
}

fn events(overlay: &mut ReplayViewerOverlay) -> Vec<ViewerEvent> {
    overlay.drain_events().collect()
}

/// In the free camera Space flies up (with the right mouse button held) and does nothing else:
/// it used to play or pause the replay as well. K and the button still play and pause; outside
/// the free camera Space does as before.
#[test]
fn space_never_plays_or_pauses_in_the_free_camera() {
    let mut env = Env::new();
    let mut overlay = viewer(&mut env);
    overlay.set_status(status(CameraMode::Free, false));
    overlay.key(key::SPACE, Some(' '), NONE, env.at(700));
    assert_eq!(
        events(&mut overlay),
        NO_EVENTS,
        "paused: Space does not play"
    );
    overlay.set_status(status(CameraMode::Free, true));
    overlay.key(key::SPACE, Some(' '), NONE, env.at(720));
    assert_eq!(
        events(&mut overlay),
        NO_EVENTS,
        "playing: Space does not pause"
    );
    overlay.key(key::K, Some('k'), NONE, env.at(740));
    assert_eq!(events(&mut overlay), [ViewerEvent::Pause], "K pauses");
    let _ = frame(&mut overlay, &mut env, 760);
    let pause = find_tip(&|x, y| overlay.tooltip_at(x, y), "Pause").expect("a Pause button");
    press_viewer(&mut overlay, pause, env.at(800));
    assert_eq!(
        events(&mut overlay),
        [ViewerEvent::Pause],
        "so does the button"
    );
    for camera in [CameraMode::Pov, CameraMode::Follow] {
        overlay.set_status(status(camera, false));
        overlay.key(key::SPACE, Some(' '), NONE, env.at(900));
        assert_eq!(events(&mut overlay), [ViewerEvent::Play], "{camera:?}");
    }
}

/// The play button's tooltip names the key that plays and pauses: K in the free camera, where
/// Space flies.
#[test]
fn the_play_button_names_k_in_the_free_camera() {
    let mut env = Env::new();
    let mut overlay = viewer(&mut env);
    overlay.set_status(status(CameraMode::Free, false));
    let _ = frame(&mut overlay, &mut env, 700);
    let play = find_tip(&|x, y| overlay.tooltip_at(x, y), "Play").expect("a Play button");
    assert_eq!(overlay.tooltip_key_at(play.0, play.1), Some("K"));
    overlay.set_status(status(CameraMode::Follow, false));
    let _ = frame(&mut overlay, &mut env, 716);
    assert_eq!(overlay.tooltip_key_at(play.0, play.1), Some("Space"));
}

/// Esc asks "Are you sure you want to leave this replay?" instead of leaving at once: Esc again
/// is No, Enter is Yes. While it asks, the other keys do nothing.
#[test]
fn esc_asks_before_leaving_the_replay() {
    let mut env = Env::new();
    let mut overlay = viewer(&mut env);
    overlay.key(key::ESCAPE, None, NONE, env.at(700));
    assert_eq!(events(&mut overlay), NO_EVENTS, "Esc asks first");
    let _ = frame(&mut overlay, &mut env, 716);
    overlay.key(key::ESCAPE, None, NONE, env.at(800));
    assert_eq!(events(&mut overlay), NO_EVENTS, "Esc again is No");
    overlay.key(key::SPACE, Some(' '), NONE, env.at(820));
    assert_eq!(
        events(&mut overlay),
        [ViewerEvent::Play],
        "the question is gone: Space plays"
    );
    overlay.key(key::ESCAPE, None, NONE, env.at(900));
    overlay.key(key::SPACE, Some(' '), NONE, env.at(910));
    overlay.key(key::E, Some('e'), NONE, env.at(920));
    assert_eq!(
        events(&mut overlay),
        NO_EVENTS,
        "the question takes every key"
    );
    overlay.key(key::ENTER, None, NONE, env.at(930));
    assert_eq!(events(&mut overlay), [ViewerEvent::Exit], "Enter is Yes");
    overlay.key(key::ESCAPE, None, NONE, env.at(1000));
    overlay.key(key::NUMPAD_ENTER, None, NONE, env.at(1010));
    assert_eq!(
        events(&mut overlay),
        [ViewerEvent::Exit],
        "so is the keypad's"
    );
}

/// The Exit button asks too, with Yes and No buttons; a click outside the question is No, and
/// nothing else (it does not play or pause).
#[test]
fn the_exit_button_asks_and_no_keeps_watching() {
    let mut env = Env::new();
    let mut overlay = viewer(&mut env);
    let exit = find_tip(&|x, y| overlay.tooltip_at(x, y), "Exit the replay").expect("Exit");
    press_viewer(&mut overlay, exit, env.at(700));
    assert_eq!(events(&mut overlay), NO_EVENTS, "Exit asks first");
    let _ = frame(&mut overlay, &mut env, 1000);
    let no = find_tip(&|x, y| overlay.tooltip_at(x, y), "Keep watching").expect("No");
    let yes = find_tip(&|x, y| overlay.tooltip_at(x, y), "Leave the replay").expect("Yes");
    assert_eq!(overlay.tooltip_key_at(no.0, no.1), Some("Esc"));
    assert_eq!(overlay.tooltip_key_at(yes.0, yes.1), Some("Enter"));
    press_viewer(&mut overlay, no, env.at(1100));
    assert_eq!(events(&mut overlay), NO_EVENTS);
    let _ = frame(&mut overlay, &mut env, 1116);
    assert!(
        find_tip(&|x, y| overlay.tooltip_at(x, y), "Leave the replay").is_none(),
        "No: the question went away"
    );
    // A click on the picture outside the question: No, and no play.
    press_viewer(&mut overlay, exit, env.at(1200));
    let _ = frame(&mut overlay, &mut env, 1500);
    press_viewer(&mut overlay, (60.0, 300.0), env.at(1600));
    assert_eq!(events(&mut overlay), NO_EVENTS);
    let _ = frame(&mut overlay, &mut env, 1616);
    assert!(find_tip(&|x, y| overlay.tooltip_at(x, y), "Leave the replay").is_none());
    // Yes leaves.
    press_viewer(&mut overlay, exit, env.at(1700));
    let _ = frame(&mut overlay, &mut env, 2000);
    press_viewer(&mut overlay, yes, env.at(2100));
    assert_eq!(events(&mut overlay), [ViewerEvent::Exit]);
}

/// The question's words, and the extra line when an export is running (leaving stops it).
#[test]
fn the_question_says_so_when_an_export_is_running() {
    let mut env = Env::new();
    let mut overlay = viewer(&mut env);
    assert!(overlay.leave_question().is_none());
    overlay.ask_to_leave(env.at(700));
    let (title, detail) = overlay.leave_question().expect("asked");
    assert_eq!(title, "Are you sure you want to leave this replay?");
    assert!(!detail.contains("export"), "{detail}");
    overlay.key(key::ESCAPE, None, NONE, env.at(720));
    assert!(overlay.leave_question().is_none(), "No");
    overlay.export_now(ExportSettings::default(), env.at(800));
    let _ = events(&mut overlay);
    overlay.ask_to_leave(env.at(900));
    let (_, detail) = overlay.leave_question().expect("asked");
    assert!(detail.contains("export"), "{detail}");
    let _ = frame(&mut overlay, &mut env, 1200);
    overlay.key(key::ENTER, None, NONE, env.at(1300));
    assert_eq!(events(&mut overlay), [ViewerEvent::Exit]);
}

/// Esc while typing the file name cancels the typing: the name it had comes back, as Esc puts
/// the frame rate box back. It used to keep what was typed. Enter, or a click elsewhere, keeps
/// the new name.
#[test]
fn esc_in_the_file_name_box_cancels_the_typing() {
    let mut env = Env::new();
    let mut dialog = ExportDialog::new(
        ExportSettings::default(),
        None,
        10_000_000,
        (1600, 901),
        true,
        false,
        env.at(0),
    );
    let mut list = DrawList::new();
    let mut glass = GlassFrame::default();
    dialog.build(&mut env.env(500), &mut list, &mut glass);
    let (x, y) = dialog.name_field_rect().expect("the name box").center();
    let click = |dialog: &mut ExportDialog, at: Instant| {
        dialog.pointer_moved(x, y);
        dialog.mouse_pressed(x, y, 0);
        dialog.mouse_released(x, y, 0, at);
    };
    assert_eq!(dialog.settings.file_name, "Replay");
    click(&mut dialog, env.at(600));
    assert!(dialog.typing());
    dialog.key(key::BACKSPACE, None, NONE, env.at(650));
    for c in "ies".chars() {
        dialog.key(0, Some(c), NONE, env.at(700));
    }
    assert_eq!(dialog.settings.file_name, "Replaies");
    dialog.key(key::ESCAPE, None, NONE, env.at(800));
    assert!(!dialog.typing());
    assert_eq!(
        dialog.settings.file_name, "Replay",
        "Esc puts the name back"
    );
    assert_eq!(
        dialog.drain_events().count(),
        0,
        "that Esc only ended the typing"
    );
    click(&mut dialog, env.at(900));
    for c in " 2".chars() {
        dialog.key(0, Some(c), NONE, env.at(950));
    }
    dialog.key(key::ENTER, None, NONE, env.at(1000));
    assert_eq!(dialog.settings.file_name, "Replay 2", "Enter keeps it");
    click(&mut dialog, env.at(1100));
    dialog.key(0, Some('!'), NONE, env.at(1150));
    dialog.pointer_moved(5.0, 5.0);
    dialog.mouse_pressed(5.0, 5.0, 0);
    dialog.mouse_released(5.0, 5.0, 0, env.at(1200));
    assert!(!dialog.typing());
    assert_eq!(
        dialog.settings.file_name, "Replay 2!",
        "so does a click elsewhere"
    );
}
