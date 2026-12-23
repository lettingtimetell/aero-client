//! The people of the voice chat in the replay viewer's Sound menu and in the export window, without
//! a GPU: what is clicked goes to the client, both fit every window, and the wheel goes through a
//! crowd.

use std::time::{Duration, Instant};

use mc_ui::font::{FontData, FontRenderer};
use mc_ui::screens::modmenu::glass::GlassFrame;
use mc_ui::screens::modmenu::paint::Rect;
use mc_ui::screens::modmenu::text::MenuText;
use mc_ui::screens::replay::style::scale;
use mc_ui::screens::replay::{
    ExportDialog, ExportSettings, PlaybackStatus, ReplayEnv, ReplayInfo, ReplayPerson,
    ReplayViewerOverlay, ReplayVoiceChat, ViewerEvent,
};
use mc_ui::widget::DrawList;

const ONLY: &str = "Hear only this person";

/// The Minecraft font with every glyph 5 pixels wide.
fn uniform_font() -> FontRenderer {
    let mut image = image::RgbaImage::new(128, 128);
    for cell in 0..256u32 {
        for column in 0..4 {
            let at = ((cell % 16) * 8 + column, (cell / 16) * 8 + 2);
            image.put_pixel(at.0, at.1, image::Rgba([255; 4]));
        }
    }
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut png, image::ImageFormat::Png)
        .expect("encoded");
    let data = FontData::from_parts(&png.into_inner(), &[0u8; 0x1_0000]).expect("a font");
    FontRenderer::new(data, false, false)
}

/// A viewer with its Sound menu open.
struct Viewer {
    overlay: ReplayViewerOverlay,
    text: MenuText,
    font: FontRenderer,
    screen: (f32, f32),
    now: Instant,
    /// Where the menu is.
    menu: Rect,
}

impl Viewer {
    fn new(screen: (f32, f32), voices: ReplayVoiceChat) -> Viewer {
        let now = Instant::now();
        let info = ReplayInfo {
            title: "SkyWars on mc.example.net".to_owned(),
            server: "mc.example.net".to_owned(),
            started_unix_ms: 0,
            clip: false,
            has_mic: false,
            markers: Vec::new(),
            window_size: (screen.0 as u32, screen.1 as u32),
        };
        let mut overlay = ReplayViewerOverlay::new(info, now);
        overlay.set_status(PlaybackStatus {
            duration_us: 120_000_000,
            time_us: 10_000_000,
            ..PlaybackStatus::default()
        });
        overlay.set_voices(voices);
        let mut viewer = Viewer {
            overlay,
            text: MenuText::minecraft_only(),
            font: uniform_font(),
            screen,
            now,
            menu: Rect::new(0.0, 0.0, 0.0, 0.0),
        };
        for _ in 0..40 {
            viewer.frame();
        }
        viewer.overlay.open_sound_menu();
        viewer.frame();
        viewer
    }

    fn frame(&mut self) {
        self.now += Duration::from_millis(16);
        let mut env = ReplayEnv {
            text: &mut self.text,
            mc_font: &mut self.font,
            screen: self.screen,
            now: self.now,
            time_s: 0.0,
        };
        let glass = self.overlay.build(&mut env, &mut DrawList::new());
        // The menu's pane is the last one, after that of the controls.
        let [x, y, w, h] = glass.rects.last().expect("a pane").rect;
        self.menu = Rect::new(x, y, w, h);
    }

    /// Click, and draw the next frame; what the client is told.
    fn click(&mut self, (x, y): (f32, f32)) -> Vec<ViewerEvent> {
        self.overlay.pointer_moved(x, y, self.now);
        self.overlay.mouse_pressed(x, y, 0, self.now);
        self.overlay.mouse_released(x, y, 0, self.now);
        self.frame();
        self.overlay.drain_events().collect()
    }

    /// The middle of every part of the menu whose tooltip says `label`, from top to bottom.
    fn all(&self, label: &str) -> Vec<(f32, f32)> {
        // Every design pixel is looked at.
        let s = scale(self.screen);
        let at = |from: f32, n: usize| from + n as f32 * s;
        let says = |x: f32, y: f32| self.overlay.tooltip_at(x, y) == Some(label);
        let across = |y: f32| {
            let columns = (0..(self.menu.w / s) as usize).map(|n| at(self.menu.x, n));
            let mut here = columns.filter(|x| says(*x, y));
            let first = here.next()?;
            Some((first + here.next_back().unwrap_or(first)) * 0.5)
        };
        // Where it begins across, and its first and its last row.
        let mut found: Vec<(f32, usize, usize)> = Vec::new();
        for row in 0..(self.menu.h / s) as usize {
            match (across(at(self.menu.y, row)), found.last_mut()) {
                (Some(_), Some((_, _, last))) if *last + 1 == row => *last = row,
                (Some(x), _) => found.push((x, row, row)),
                (None, _) => {}
            }
        }
        let middle = |(x, from, to): &(f32, usize, usize)| (*x, at(self.menu.y, (from + to) / 2));
        found.iter().map(middle).collect()
    }

    /// The buttons for less and more in the row at the height of `at`.
    fn volume_buttons(&self, at: (f32, f32)) -> [(f32, f32); 2] {
        let s = scale(self.screen);
        let more = self.menu.right() - 27.0 * s;
        [(more - 84.0 * s, at.1), (more, at.1)]
    }
}

fn person(id: u16, name: &str) -> ReplayPerson {
    ReplayPerson {
        id,
        name: name.to_owned(),
        volume: 1.0,
        ..ReplayPerson::default()
    }
}

/// Alex recorded the replay, with a microphone; Robin talks now.
fn three() -> ReplayVoiceChat {
    ReplayVoiceChat {
        people: vec![
            ReplayPerson {
                muted: true,
                in_microphone: true,
                ..person(4, "Alex")
            },
            ReplayPerson {
                talking: Some(0.7),
                ..person(0, "Robin")
            },
            person(9, "Kim"),
        ],
        from_player: false,
        shows_talking: true,
    }
}

fn crowd(count: u16) -> ReplayVoiceChat {
    ReplayVoiceChat {
        people: (0..count)
            .map(|id| person(id, &format!("Player{id}")))
            .collect(),
        ..ReplayVoiceChat::default()
    }
}

#[test]
fn what_is_clicked_goes_to_the_client() {
    let mut viewer = Viewer::new((1920.0, 1080.0), three());
    let told = |id, muted, volume| ViewerEvent::Person { id, muted, volume };
    // The game and the voice chat, Robin and Kim; the replay has no other channel.
    let heard = viewer.all("Mute");
    assert_eq!(heard.len(), 4, "{heard:?}");
    let (chat, robin, kim) = (heard[1], heard[2], heard[3]);
    let alex = viewer.all("The microphone channel has this voice already");
    assert_eq!(alex.len(), 1);
    assert!(chat.1 < alex[0].1 && alex[0].1 < robin.1);

    // A mute, and what the switch says then.
    assert_eq!(viewer.click(robin), [told(0, true, 1.0)]);
    assert_eq!(viewer.all("Unmute"), [robin]);
    assert_eq!(viewer.click(robin), [told(0, false, 1.0)]);
    let [less, more] = viewer.volume_buttons(kim);
    assert_eq!(viewer.click(more), [told(9, false, 1.05)]);
    assert_eq!(viewer.click(less), [told(9, false, 1.0)]);
    for _ in 0..30 {
        viewer.click(less);
    }
    assert_eq!(viewer.click(less), [told(9, false, 0.0)], "not below zero");
    for _ in 0..50 {
        viewer.click(more);
    }
    assert_eq!(viewer.click(more), [told(9, false, 2.0)], "not above 200%");

    // Only Kim, then only Robin, then everybody.
    let only = viewer.all(ONLY);
    assert_eq!(only.len(), 3);
    assert_eq!(viewer.click(only[2]), [ViewerEvent::OnlyPerson(Some(9))]);
    assert_eq!(viewer.all("Hear everybody again"), [only[2]]);
    assert_eq!(viewer.click(only[1]), [ViewerEvent::OnlyPerson(Some(0))]);
    assert_eq!(viewer.all("Hear everybody again"), [only[1]]);
    assert_eq!(viewer.click(only[1]), [ViewerEvent::OnlyPerson(None)]);
    assert_eq!(viewer.all(ONLY).len(), 3);

    // The settings for all of them.
    let player = viewer.all("Voices nearby sound as the player who recorded heard them");
    assert_eq!(
        viewer.click(player[0]),
        [ViewerEvent::VoicesFromPlayer(true)]
    );
    let camera = viewer.all("Voices nearby come from where people are in the picture");
    assert_eq!(
        viewer.click(camera[0]),
        [ViewerEvent::VoicesFromPlayer(false)]
    );
    let shows = viewer.all("A speaker beside the names, and the list of voices");
    assert_eq!(viewer.click(shows[0]), [ViewerEvent::ShowTalking(false)]);
    assert_eq!(viewer.click(shows[0]), [ViewerEvent::ShowTalking(true)]);

    // The whole voice chat is a channel like the others.
    let muted = ViewerEvent::Sound {
        channel: 3,
        muted: true,
        volume: 1.0,
    };
    assert_eq!(viewer.click(chat), [muted]);
}

/// A window of any size has room for all of it, with one person or with hundreds.
#[test]
fn the_menu_fits_every_window() {
    for screen in [
        (854.0, 480.0),
        (1280.0, 720.0),
        (1920.0, 1080.0),
        (2560.0, 1080.0),
        (3840.0, 2160.0),
    ] {
        for people in [0, 1, 3, 8, 9, 300] {
            let mut viewer = Viewer::new(screen, crowd(people));
            let (menu, bar) = (viewer.menu, ReplayViewerOverlay::bar_rect(screen));
            let what = format!("{people} people in {screen:?}: {menu:?}");
            assert!(menu.x >= 0.0 && menu.right() <= screen.0, "{what}");
            assert!(menu.y >= 0.0 && menu.bottom() <= bar.y, "{what}");
            let shown = viewer.all(ONLY).len();
            assert!(shown <= usize::from(people.min(8)), "{shown} of {what}");
            assert_eq!(shown > 0, people > 0, "{what}");
            let settings = viewer.all("A speaker beside the names, and the list of voices");
            assert_eq!(settings.len(), usize::from(people > 0), "{what}");
            let nobody = viewer.all("Nobody speaks in this replay's voice chat");
            assert_eq!(nobody.len(), usize::from(people == 0), "{what}");
            // Without anybody its switch does nothing.
            if let Some(nobody) = nobody.first() {
                assert!(viewer.click(*nobody).is_empty());
            }
        }
    }
}

#[test]
fn the_wheel_goes_through_a_crowd() {
    let mut viewer = Viewer::new((1920.0, 1080.0), crowd(30));
    let rows = viewer.all(ONLY);
    assert_eq!(rows.len(), 8);
    let turn = |viewer: &mut Viewer, times: usize, delta: f32| {
        for _ in 0..times {
            let now = viewer.now;
            assert!(viewer.overlay.scrolled(rows[3].0, rows[3].1, delta, now));
        }
        viewer.frame();
        assert_eq!(viewer.all(ONLY), rows, "the rows stay where they are");
    };
    let first = |viewer: &mut Viewer| match viewer.click(rows[0])[..] {
        [ViewerEvent::OnlyPerson(Some(id))] => {
            viewer.click(rows[0]);
            id
        }
        ref other => panic!("{other:?}"),
    };
    assert_eq!(first(&mut viewer), 0);
    turn(&mut viewer, 5, -1.0);
    assert_eq!(first(&mut viewer), 5);
    turn(&mut viewer, 100, -1.0);
    assert_eq!(first(&mut viewer), 22, "the last eight");
    turn(&mut viewer, 1, 1.0);
    assert_eq!(first(&mut viewer), 21);
    // Most of them are gone (another replay): the list does not end in nothing.
    viewer.overlay.set_voices(crowd(3));
    viewer.frame();
    assert_eq!(viewer.all(ONLY).len(), 3);
}

/// The export window of a replay in which `people` speak, 10 s long.
struct Form {
    dialog: ExportDialog,
    text: MenuText,
    font: FontRenderer,
    now: Instant,
}

/// [`ExportDialog::sound_buttons`].
const VOICES: usize = 0;
const TRACKS: usize = 1;
const FILES: usize = 2;
const PLAIN: usize = 3;

impl Form {
    fn new(people: usize) -> Form {
        let now = Instant::now();
        let settings = ExportSettings::default();
        let window = (1280, 720);
        let mut dialog = ExportDialog::new(settings, None, 10_000_000, window, true, false, now);
        dialog.set_people(people);
        let mut form = Form {
            dialog,
            text: MenuText::minecraft_only(),
            font: uniform_font(),
            now: now + Duration::from_secs(1),
        };
        form.frame((1280.0, 720.0));
        form
    }

    /// Draw it; where the window is.
    fn frame(&mut self, screen: (f32, f32)) -> Rect {
        self.now += Duration::from_millis(16);
        let mut env = ReplayEnv {
            text: &mut self.text,
            mc_font: &mut self.font,
            screen,
            now: self.now,
            time_s: 0.0,
        };
        let mut glass = GlassFrame::default();
        self.dialog
            .build(&mut env, &mut DrawList::new(), &mut glass);
        let [x, y, w, h] = glass.rects[0].rect;
        Rect::new(x, y, w, h)
    }

    /// Click a button, and what is asked for then: voices, tracks, files, plain voices.
    fn click(&mut self, button: usize) -> [bool; 4] {
        let button = self.dialog.sound_buttons()[button];
        let (x, y) = button.expect("it can be clicked").center();
        self.dialog.pointer_moved(x, y);
        self.dialog.mouse_pressed(x, y, 0);
        self.dialog.mouse_released(x, y, 0, self.now);
        self.frame((1280.0, 720.0));
        self.asks_for()
    }

    fn asks_for(&self) -> [bool; 4] {
        let request = self.dialog.request();
        [
            request.voices,
            request.separate_tracks,
            request.separate_files,
            request.plain_voices,
        ]
    }

    /// Whether it asks how voices are to sound on their own.
    fn asks_how(&self) -> bool {
        self.dialog.sound_buttons()[PLAIN].is_some()
    }
}

#[test]
fn an_export_has_the_sounds_that_are_switched_on() {
    let mut form = Form::new(3);
    // The voices go with the video, as they are heard.
    assert_eq!(form.asks_for(), [true, false, false, false]);
    assert!(!form.asks_how(), "nobody has a track or a file yet");
    assert_eq!(form.click(TRACKS), [true, true, false, false]);
    assert!(form.asks_how());
    assert_eq!(form.click(PLAIN), [true, true, false, true]);
    assert_eq!(form.click(FILES), [true, true, true, true]);
    assert_eq!(form.click(TRACKS), [true, false, true, true]);
    assert!(form.asks_how(), "files have voices on their own too");
    assert_eq!(form.click(VOICES), [false, false, true, true]);
    assert!(!form.asks_how(), "no voices, no question");
    assert_eq!(form.click(VOICES), [true, false, true, true]);
}

#[test]
fn a_replay_without_voices_has_none_to_export() {
    let mut form = Form::new(0);
    assert_eq!(form.asks_for(), [false; 4]);
    assert_eq!(form.click(VOICES), [false; 4], "there is nothing to switch");
    assert_eq!(form.click(FILES), [false, false, true, false]);
    assert!(!form.asks_how());
}

#[test]
fn the_export_window_fits_every_screen() {
    for screen in [
        (854.0, 480.0),
        (1280.0, 720.0),
        (1920.0, 1080.0),
        (2560.0, 1080.0),
        (3840.0, 2160.0),
    ] {
        let mut form = Form::new(3);
        form.dialog
            .set_unavailable(Some("Video export needs ffmpeg".to_owned()));
        // With a ray-traced pack it has one more row.
        for ray_traced in [false, true] {
            form.dialog.set_ray_traced(ray_traced);
            let window = form.frame(screen);
            assert!(window.y >= 0.0 && window.bottom() <= screen.1, "{screen:?}");
            let name = form.dialog.name_field_rect().expect("the name box");
            assert!(name.bottom() < window.bottom(), "{screen:?}: {name:?}");
            for button in &form.dialog.sound_buttons()[..FILES + 1] {
                let button = button.expect("drawn");
                let inside = window.x <= button.x
                    && button.right() <= window.right()
                    && window.y <= button.y
                    && button.bottom() <= name.y;
                assert!(inside, "{screen:?}: {button:?} in {window:?}");
            }
        }
    }
}
