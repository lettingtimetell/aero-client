//! Clips to video: the clip settings (length is the clip's own, frame rate, resolution, maximum
//! file size), a one-click export for the replay browser, and the automatic export of new clips.
//!
//! # Automatic export: this run's clips, on an idle title screen
//!
//! An export takes over the frame loop (the frame graph renders the clip offscreen at the clip's
//! size; the window shows the preview and a progress panel). So it cannot run behind a title
//! screen the player is using. Instead, with "Export clips to video" on, each clip saved during
//! this run of the game (the recorder reports it: [`Client::tw_export_clip_saved`]) is exported
//! once the player has been on the title screen for a few seconds without touching anything.
//! Any key or mouse button stops it at once (no file is left). It then never starts again by
//! itself for the clips still waiting, nor for a clip whose export failed: the replay browser
//! exports those (and any clip) on request.
//!
//! Only this run's clips. A clip from an earlier run can lack its video for many reasons that ask
//! for nothing (the game closed before the title screen sat idle, its export failed or was
//! stopped, the player moved or deleted the video, the Videos folder moved, the clip was copied
//! in), and exporting every such clip after the next start made clips start rendering on their
//! own when the game started.
//!
//! Clips are always H.264 (chat apps and every phone play it) into
//! `Videos\Aero Client\Clips\<clip name>.mp4`; a clip whose video already exists is not exported
//! by itself.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mc_mods::mods::replay::{self as replay_mod, ids};
use mc_video::{FrameRate, VideoCodec};

use super::{
    default_export_folder, ray_samples_for_choice, resolution_for_choice, safe_file_name,
    ExportPhase, ExportRequest, ExportTarget,
};
use crate::app::driver::{Client, Ui};

/// How long the title screen must sit untouched before a clip is exported by itself.
const IDLE_BEFORE_EXPORT: Duration = Duration::from_secs(4);
/// How often the waiting clips are looked at on disk while idle.
const SCAN_INTERVAL: Duration = Duration::from_secs(5);

/// The automatic clip export's state.
#[derive(Debug)]
pub(crate) struct ClipExports {
    /// The clips saved during this run that wait for their automatic export, oldest first.
    pending: Vec<PathBuf>,
    /// The last key, click or mouse move on the title screen, or the moment the title screen
    /// came back.
    last_input: Instant,
    last_cursor: (f64, f64),
    /// The export frame the title screen was last watched in (a gap: it has just come back).
    last_frame: u64,
    next_scan: Option<Instant>,
    /// The clip opened for an export; closed again when that export ends.
    open: Option<OpenClip>,
    /// Tests: the automatic exports started, recorded instead of opening a clip.
    #[cfg(test)]
    dry_run: Option<Vec<PathBuf>>,
}

#[derive(Debug)]
struct OpenClip {
    path: PathBuf,
    /// Started by the idle title screen (any input cancels it), or by the browser.
    automatic: bool,
}

impl Default for ClipExports {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
            last_input: Instant::now(),
            last_cursor: (0.0, 0.0),
            last_frame: 0,
            next_scan: None,
            open: None,
            #[cfg(test)]
            dry_run: None,
        }
    }
}

impl ClipExports {
    /// Whether the running export is an automatic clip export (any input stops it).
    pub(crate) fn automatic(&self) -> bool {
        self.open.as_ref().is_some_and(|open| open.automatic)
    }

    /// A key or a click happened.
    pub(crate) fn note_input(&mut self) {
        self.last_input = Instant::now();
    }

    /// Whether a clip is open for an export (closed again once the export has ended).
    pub(crate) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// The clips saved this run that still wait for their automatic export, oldest first.
    #[cfg(test)]
    pub(crate) fn pending(&self) -> &[PathBuf] {
        &self.pending
    }

    /// Tests: record the automatic exports instead of starting them (no clip opens, nothing is
    /// written); [`ClipExports::dry_run_started`] returns them.
    #[cfg(test)]
    pub(crate) fn start_dry_run(&mut self) {
        self.dry_run = Some(Vec::new());
    }

    /// Tests: the automatic exports a dry run would have started, in order.
    #[cfg(test)]
    pub(crate) fn dry_run_started(&self) -> &[PathBuf] {
        self.dry_run.as_deref().unwrap_or_default()
    }

    /// Tests: pretend the title screen was left alone for `idle` (and may be looked at now).
    #[cfg(test)]
    pub(crate) fn idle_for_test(&mut self, idle: Duration) {
        let now = Instant::now();
        self.last_input = now.checked_sub(idle).unwrap_or(now);
        self.next_scan = None;
    }

    /// Tests: an automatic export of `clip` is running (opened by the idle title screen).
    #[cfg(test)]
    pub(crate) fn open_automatic_for_test(&mut self, clip: &Path) {
        self.open = Some(OpenClip {
            path: clip.to_path_buf(),
            automatic: true,
        });
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: the folder clip videos go to instead of the player's `Videos\Aero Client\Clips`.
    static CLIP_VIDEOS_FOR_TEST: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Tests: clip videos of this thread go into `folder` (`None`: the real one again).
#[cfg(test)]
pub(crate) fn set_clip_videos_for_test(folder: Option<PathBuf>) {
    CLIP_VIDEOS_FOR_TEST.with(|slot| *slot.borrow_mut() = folder);
}

/// Where a clip's video goes.
#[must_use]
pub(crate) fn clip_video_path(game_dir: &Path, clip: &Path) -> PathBuf {
    let stem = clip
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Clip".to_owned());
    #[cfg(test)]
    if let Some(folder) = CLIP_VIDEOS_FOR_TEST.with(|slot| slot.borrow().clone()) {
        return folder.join(format!("{}.mp4", safe_file_name(&stem)));
    }
    default_export_folder(game_dir)
        .join("Clips")
        .join(format!("{}.mp4", safe_file_name(&stem)))
}

impl Client {
    /// The export request for the open clip with the `replay` mod's clip settings. An `automatic`
    /// one traces no more rays than the game does: any key stops it, so it has to be quick.
    fn clip_request(&self, clip: &Path, automatic: bool) -> ExportRequest {
        let settings = &self.mods.settings;
        let (start, end) = self.replay_view_range();
        let fps = replay_mod::CLIP_FPS_CHOICES
            .get(settings.choice("replay", ids::CLIP_FPS))
            .and_then(|label| label.parse().ok())
            .unwrap_or(60);
        let resolution = settings.choice("replay", ids::CLIP_RESOLUTION);
        let (width, height) = resolution_for_choice(resolution, self.tw_export.window);
        let target = replay_mod::CLIP_MAX_SIZE_BYTES
            .get(settings.choice("replay", ids::CLIP_MAX_SIZE))
            .copied()
            .flatten()
            .map_or(ExportTarget::Quality(2), ExportTarget::MaxBytes);
        ExportRequest {
            start,
            end,
            width,
            height,
            window_size: resolution == 0,
            fps: FrameRate::whole(fps),
            codec: VideoCodec::H264,
            target,
            motion_blur: 1,
            ray_samples: if automatic {
                0
            } else {
                ray_samples_for_choice(settings.choice("replay", ids::EXPORT_RAY_TRACING))
            },
            game_audio: settings.bool("replay", ids::EXPORT_AUDIO),
            mic: settings.bool("replay", ids::EXPORT_MIC),
            mic_volume: settings.f32("replay", ids::MIC_VOLUME) / 100.0,
            // Desktop audio as in exports; never separate tracks in a clip (clips go
            // to a chat app, under a size limit).
            game_volume: settings.f32("replay", ids::GAME_VOLUME) / 100.0,
            desktop: settings.bool("replay", ids::EXPORT_DESKTOP),
            desktop_volume: settings.f32("replay", ids::DESKTOP_VOLUME) / 100.0,
            separate_tracks: false,
            voices: settings.bool("replay", ids::EXPORT_VOICES),
            voice_volume: settings.f32("replay", ids::VOICE_VOLUME) / 100.0,
            separate_files: false,
            plain_voices: false,
            path: clip_video_path(&self.config.game_dir, clip),
        }
    }

    /// Export a clip with the clip settings (the browser's one-click Export). Opens the clip,
    /// exports it, and closes it again when done (back to the title screen; the outcome is in
    /// [`Client::export_take_finished`]).
    ///
    /// # Errors
    /// A message for the browser.
    pub(crate) fn export_clip(&mut self, clip: &Path) -> Result<(), String> {
        self.export_clip_inner(clip, false)
    }

    fn export_clip_inner(&mut self, clip: &Path, automatic: bool) -> Result<(), String> {
        if self.export_running() {
            return Err("An export is already running.".to_owned());
        }
        #[cfg(test)]
        if let Some(started) = self.tw_export.clips.dry_run.as_mut() {
            started.push(clip.to_path_buf());
            return Ok(());
        }
        // Linux without ffmpeg: say so before the clip is opened for nothing.
        #[cfg(target_os = "linux")]
        if let Some(missing) = mc_video::probe::ffmpeg_missing() {
            return Err(missing);
        }
        if !self.replay_is_active() {
            self.replay_open(clip)?;
        }
        let request = self.clip_request(clip, automatic);
        self.tw_export.clips.open = Some(OpenClip {
            path: clip.to_path_buf(),
            automatic,
        });
        if let Err(error) = self.export_start(request) {
            self.tw_export_clip_ended(&ExportPhase::Failed(error.clone()));
            return Err(error);
        }
        Ok(())
    }

    /// The recorder saved a clip (`rec_poll_jobs`): it waits for the automatic export, which
    /// only ever exports the clips of this run.
    pub(crate) fn tw_export_clip_saved(&mut self, clip: PathBuf) {
        let pending = &mut self.tw_export.clips.pending;
        if !pending.contains(&clip) {
            pending.push(clip);
        }
    }

    /// Tests: the clips saved this run that wait for their automatic export.
    #[cfg(test)]
    pub(crate) fn tw_export_pending_clips(&self) -> &[PathBuf] {
        self.tw_export.clips.pending()
    }

    /// An export of an opened clip ended: close the clip. The clip no longer waits for an
    /// automatic export, whatever the outcome (saved; failed, for the browser to try again; or
    /// stopped). An automatic export the player stopped leaves every waiting clip to the
    /// browser: it never starts again by itself.
    pub(super) fn tw_export_clip_ended(&mut self, phase: &ExportPhase) {
        let Some(open) = self.tw_export.clips.open.take() else {
            return;
        };
        let clips = &mut self.tw_export.clips;
        if open.automatic && matches!(phase, ExportPhase::Cancelled) {
            if !clips.pending.is_empty() {
                tracing::info!(
                    waiting = clips.pending.len(),
                    "automatic clip export stopped; the clips are left to the replay browser"
                );
            }
            clips.pending.clear();
        } else {
            clips.pending.retain(|clip| *clip != open.path);
        }
        clips.last_input = Instant::now();
        if self.replay_is_active() {
            self.replay_close();
        }
    }

    /// Once per frame on the title screen without an export running: watch for input, and
    /// export the next clip saved this run once the screen has been idle long enough.
    pub(super) fn tw_export_clips_idle(&mut self, cursor: (f64, f64)) {
        let frame = self.tw_export.frame;
        let clips = &mut self.tw_export.clips;
        let now = Instant::now();
        // Back on the title screen (it was not watched last frame): the idle time starts now,
        // never in an earlier visit.
        if cursor != clips.last_cursor || frame != clips.last_frame.wrapping_add(1) {
            clips.last_input = now;
        }
        clips.last_cursor = cursor;
        clips.last_frame = frame;
        // No clip saved this run waits: one length test per title screen frame.
        if clips.pending.is_empty() {
            return;
        }
        if !matches!(self.ui, Ui::MainMenu(_)) || self.session.is_some() || self.replay_is_active()
        {
            return;
        }
        // The loading screen still covers the title screen: the idle time starts after it.
        if self.tw_loading_frame_cap().is_some() {
            self.tw_export.clips.last_input = now;
            return;
        }
        let clips = &mut self.tw_export.clips;
        if now.duration_since(clips.last_input) < IDLE_BEFORE_EXPORT
            || clips.next_scan.is_some_and(|next| now < next)
        {
            return;
        }
        clips.next_scan = Some(now + SCAN_INTERVAL);
        // The option belongs to the Replay mod: with the mod off it does nothing.
        if !self.mods.settings.enabled("replay")
            || !self.mods.settings.bool("replay", ids::CLIP_AUTO_EXPORT)
        {
            return;
        }
        let game_dir = self.config.game_dir.clone();
        // Deleted, or exported already (the browser's Export): nothing left to do for those.
        self.tw_export
            .clips
            .pending
            .retain(|clip| clip.is_file() && !clip_video_path(&game_dir, clip).exists());
        let Some(next) = self.tw_export.clips.pending.first().cloned() else {
            return;
        };
        // The clip's file name only (players share logs).
        let name = super::nw_rq_file_name(&next);
        tracing::info!(clip = %name, "exporting a clip saved this session (idle title screen)");
        if let Err(error) = self.export_clip_inner(&next, true) {
            tracing::warn!(%error, clip = %name, "automatic clip export could not start");
            self.tw_export.clips.pending.retain(|clip| *clip != next);
        }
    }

    /// After an export ended: if it was a clip's, close the clip.
    pub(super) fn tw_export_after_clip(&mut self, phase: &ExportPhase) {
        if self.tw_export.clips.open.is_some() {
            self.tw_export_clip_ended(phase);
        }
    }

    /// A mouse button while an export steps the clock (the shell's
    /// `on_clock_driven_mouse_button`; the held buttons stay clear then, so a frame never sees
    /// it): a press stops an automatic clip export, as any key does (`tw_export_key`). An export
    /// the player started ignores clicks; Esc cancels it.
    pub(crate) fn tw_export_clock_driven_click(&mut self, pressed: bool) {
        if pressed && self.export_running() && self.tw_export.clips.automatic() {
            tracing::info!("automatic clip export stopped by a click");
            self.export_cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_videos_are_named_after_the_clip() {
        let game = Path::new("C:/game");
        let path = clip_video_path(
            game,
            Path::new("C:/game/replays/clips/2026-11-12 21.43 mc.example.net.aeroreplay"),
        );
        assert_eq!(
            path.file_name().unwrap().to_string_lossy(),
            "2026-11-12 21.43 mc.example.net.mp4"
        );
        assert!(path.parent().unwrap().ends_with("Clips"));
    }
}

/// The automatic clip export through the real client (`Client::new` on the real assets; needs
/// the vanilla jar, skips without it: set `MC_JARS_DIR`). Exports are a dry run (recorded, never
/// started) and clip videos go to a temporary folder, never the player's Videos.
#[cfg(test)]
mod client_tests {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use mc_render::ShellApp as _;
    use mc_replay::{ReplayKind, ReplayMeta, StreamId, Writer, WriterOptions};
    use winit::event::MouseButton;
    use winit::keyboard::KeyCode;

    use super::{set_clip_videos_for_test, ExportPhase};
    use crate::app::config::{ClientConfig, LoginMode};
    use crate::app::driver::{Client, Ui};

    /// A client on the title screen with the Replay mod and "Export clips to video" on, its
    /// clip exports a dry run, its clip videos in the returned folder.
    fn title_screen_client() -> Option<(Client, tempfile::TempDir, tempfile::TempDir)> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
            return None;
        }
        let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        client.show_screen(None);
        assert!(matches!(client.ui, Ui::MainMenu(_)), "on the title screen");
        let settings = &mut client.mods.settings;
        settings.set_enabled("replay", true);
        settings.set_bool("replay", super::ids::CLIP_AUTO_EXPORT, true);
        client.tw_export.clips.start_dry_run();
        let videos = tempfile::tempdir().expect("videos dir");
        set_clip_videos_for_test(Some(videos.path().to_path_buf()));
        Some((client, dir, videos))
    }

    /// A small real clip file in the client's clips folder (a date folder, as the recorder
    /// writes them).
    fn write_clip(game_dir: &Path, name: &str) -> PathBuf {
        let dir = game_dir
            .join(mc_replay::REPLAYS_DIR)
            .join(mc_replay::CLIPS_DIR)
            .join("2026")
            .join("12 December")
            .join("01");
        std::fs::create_dir_all(&dir).expect("clips dir");
        let path = dir.join(format!("{name}.{}", mc_replay::EXTENSION));
        let mut meta = ReplayMeta {
            title: "mc.example.net".to_owned(),
            server: "mc.example.net".to_owned(),
            started_unix_ms: 1_794_537_660_000,
            kind: ReplayKind::Clip {
                start: 0,
                end: 900_000,
            },
            ..ReplayMeta::default()
        };
        let mut writer =
            Writer::create(&path, &meta, WriterOptions::default()).expect("the writer");
        for i in 0..10u64 {
            writer.push(i * 100_000, StreamId::Packet, &[0x02, 0, 0]);
        }
        meta.duration = 1_000_000;
        writer
            .finish(meta)
            .wait(Duration::from_secs(20))
            .expect("the file is written");
        path
    }

    /// One title screen frame without an export running (as `tw_export_frame` calls it).
    fn title_frame(client: &mut Client) {
        client.tw_export.frame = client.tw_export.frame.wrapping_add(1).max(1);
        client.tw_export_clips_idle((0.0, 0.0));
    }

    /// The title screen left alone long enough, then one more frame.
    fn idle_frame(client: &mut Client) {
        client
            .tw_export
            .clips
            .idle_for_test(super::IDLE_BEFORE_EXPORT + Duration::from_secs(1));
        title_frame(client);
    }

    /// The choice for ray traced light counts where the player asks for the video. The title
    /// screen's own exports, which any key stops for good, take no longer than they have to.
    #[test]
    fn only_a_video_somebody_asked_for_gathers_more_light() {
        let Some((mut client, dir, _videos)) = title_screen_client() else {
            return;
        };
        let clip = write_clip(dir.path(), "2026-12-01 12.00.00 mc.example.net");
        client.replay_open(&clip).expect("the clip opens");
        for (choice, samples) in super::replay_mod::EXPORT_RAY_TRACING_SAMPLES
            .into_iter()
            .enumerate()
        {
            let settings = &mut client.mods.settings;
            settings.set_choice("replay", super::ids::EXPORT_RAY_TRACING, choice);
            assert_eq!(client.clip_request(&clip, false).ray_samples, samples);
            assert_eq!(client.clip_request(&clip, true).ray_samples, 0);
        }
    }

    /// Where light takes long, the frames it gathers over before the video begins already say how
    /// long that will take; the video's own frames say it from then on.
    #[test]
    fn slow_light_tells_the_time_left_before_the_video_begins() {
        let Some((mut client, _dir, _videos)) = title_screen_client() else {
            return;
        };
        client.tw_export_start_for_test();
        let job = client.tw_export.job.as_deref_mut().expect("an export");
        job.request.ray_samples = super::replay_mod::EXPORT_RAY_TRACING_SAMPLES[2];
        job.request.fps = mc_video::FrameRate::whole(60);
        job.sub_total = 600;
        let light = u64::from(job.light_frames_wanted());
        let start = Instant::now();
        // The light's frames take a second each, the video's two.
        job.phase = ExportPhase::Settling;
        for done in 1..=light {
            job.light_frames = done as u32;
            job.frame_done(start + Duration::from_secs(done));
            let left = Duration::from_secs(light - done + 600);
            assert_eq!(job.time_left(), (done >= 6).then_some(left), "{done}");
        }
        job.phase = ExportPhase::Rendering;
        for done in 1..=600 {
            job.sub_done = done;
            job.frame_done(start + Duration::from_secs(light + 2 * done));
            let each = if done >= 6 { 2 } else { 1 };
            let left = Duration::from_secs((600 - done) * each);
            assert_eq!(job.time_left(), Some(left), "{done}");
        }
    }

    /// A clip from an earlier run has no video for many reasons that ask for nothing (the game
    /// closed before the title screen sat idle, a failed or stopped export, a moved or deleted
    /// video, a moved Videos folder, a clip copied in). Every such clip used to be exported a few
    /// seconds after the game started: clips started rendering on their own at startup.
    #[test]
    fn a_clip_from_an_earlier_run_never_exports_by_itself() {
        let Some((mut client, dir, _videos)) = title_screen_client() else {
            return;
        };
        let old = write_clip(dir.path(), "2026-11-20 12.00.00 mc.example.net");
        title_frame(&mut client);
        idle_frame(&mut client);
        idle_frame(&mut client);
        assert!(
            client.tw_export.clips.dry_run_started().is_empty(),
            "an earlier run's clip was exported by itself: {:?}",
            client.tw_export.clips.dry_run_started()
        );
        assert!(!client.replay_is_active() && !client.export_running());
        // The browser still exports it on request.
        client.tw_export.clips.start_dry_run();
        client.export_clip(&old).expect("the browser's Export");
        assert_eq!(client.tw_export.clips.dry_run_started(), [old]);
    }

    /// A clip saved this run is exported once the title screen has been left alone for a few
    /// seconds, and only then; not with the option or the mod off, and not once its video is
    /// there (the browser exported it).
    #[test]
    fn a_clip_saved_this_run_exports_once_the_title_screen_is_idle() {
        let Some((mut client, dir, videos)) = title_screen_client() else {
            return;
        };
        let clip = write_clip(dir.path(), "2026-12-02 22.10.00 mc.example.net");
        client.tw_export_clip_saved(clip.clone());
        title_frame(&mut client);
        title_frame(&mut client);
        assert!(
            client.tw_export.clips.dry_run_started().is_empty(),
            "not before the title screen has been idle"
        );
        let settings = &mut client.mods.settings;
        settings.set_bool("replay", super::ids::CLIP_AUTO_EXPORT, false);
        idle_frame(&mut client);
        client.mods.settings.set_enabled("replay", false);
        client
            .mods
            .settings
            .set_bool("replay", super::ids::CLIP_AUTO_EXPORT, true);
        idle_frame(&mut client);
        assert!(
            client.tw_export.clips.dry_run_started().is_empty(),
            "the option, and the mod it belongs to, are on"
        );
        client.mods.settings.set_enabled("replay", true);
        idle_frame(&mut client);
        assert_eq!(
            client.tw_export.clips.dry_run_started(),
            std::slice::from_ref(&clip)
        );
        // Its video now exists: not again, and it stops waiting.
        std::fs::write(
            videos.path().join("2026-12-02 22.10.00 mc.example.net.mp4"),
            b"video",
        )
        .unwrap();
        client.tw_export.clips.start_dry_run();
        idle_frame(&mut client);
        assert!(client.tw_export.clips.dry_run_started().is_empty());
        assert!(client.tw_export.clips.pending().is_empty());
    }

    /// The idle time counts from the moment the title screen came back: a player back from a
    /// game is not met by an export on the first frame, however long ago the title screen was
    /// last touched.
    #[test]
    fn the_idle_time_starts_when_the_title_screen_comes_back() {
        let Some((mut client, dir, _videos)) = title_screen_client() else {
            return;
        };
        let clip = write_clip(dir.path(), "2026-12-02 22.20.00 mc.example.net");
        client.tw_export_clip_saved(clip.clone());
        title_frame(&mut client);
        client
            .tw_export
            .clips
            .idle_for_test(super::IDLE_BEFORE_EXPORT + Duration::from_secs(60));
        // A frame elsewhere (the game, another screen): the title screen was not watched.
        client.tw_export.frame = client.tw_export.frame.wrapping_add(1);
        title_frame(&mut client);
        assert!(
            client.tw_export.clips.dry_run_started().is_empty(),
            "the first frame back on the title screen"
        );
        idle_frame(&mut client);
        assert_eq!(client.tw_export.clips.dry_run_started(), [clip]);
    }

    /// Stopping an automatic export (any key or click) leaves the clips still waiting to the
    /// replay browser: an export never starts again by itself a few seconds later. A failed one
    /// leaves only its own clip. Clips saved afterwards export as usual.
    #[test]
    fn a_stopped_automatic_export_does_not_start_again_by_itself() {
        let Some((mut client, dir, _videos)) = title_screen_client() else {
            return;
        };
        let first = write_clip(dir.path(), "2026-12-02 22.30.00 mc.example.net");
        let second = write_clip(dir.path(), "2026-12-02 22.31.00 mc.example.net");
        client.tw_export_clip_saved(first.clone());
        client.tw_export_clip_saved(second.clone());
        // A failed export leaves only its own clip.
        client.tw_export.clips.open_automatic_for_test(&first);
        client.tw_export_clip_ended(&ExportPhase::Failed("the encoder stopped".to_owned()));
        assert_eq!(
            client.tw_export.clips.pending(),
            std::slice::from_ref(&second)
        );
        // The player stops the next one.
        client.tw_export.clips.open_automatic_for_test(&second);
        client.tw_export_clip_ended(&ExportPhase::Cancelled);
        assert!(client.tw_export.clips.pending().is_empty());
        title_frame(&mut client);
        idle_frame(&mut client);
        idle_frame(&mut client);
        assert!(client.tw_export.clips.dry_run_started().is_empty());
        let third = write_clip(dir.path(), "2026-12-02 22.40.00 mc.example.net");
        client.tw_export_clip_saved(third.clone());
        idle_frame(&mut client);
        assert_eq!(client.tw_export.clips.dry_run_started(), [third]);
    }

    /// While an export runs, its clock is stepped like a diagnostic run's, and the shell gave it
    /// no key or click at all: Esc never cancelled, nothing stopped an automatic clip export.
    /// The client now asks for its input while an export runs (never in a diagnostic run): Esc
    /// cancels any export, and any key or click stops an automatic one.
    #[test]
    fn an_export_hears_esc_and_an_automatic_one_any_key_or_click() {
        let Some((mut client, dir, _videos)) = title_screen_client() else {
            return;
        };
        assert!(
            !client.input_while_clock_driven(),
            "no export, no stepped clock"
        );
        // An export the player started: clicks and other keys do nothing, Esc cancels.
        client.tw_export_start_for_test();
        assert!(client.input_while_clock_driven());
        client.on_clock_driven_mouse_button(MouseButton::Left, true);
        client.shell_key_event(KeyCode::Space, true, false, Some(' '), 1);
        assert!(
            client.export_running(),
            "a manual export ignores clicks and keys"
        );
        client.shell_key_event(KeyCode::Escape, true, false, None, 2);
        assert!(!client.export_running(), "Esc cancels it");
        // An automatic clip export: a click stops it...
        let clip = write_clip(dir.path(), "2026-12-02 22.50.00 mc.example.net");
        client.tw_export_start_for_test();
        client.tw_export.clips.open_automatic_for_test(&clip);
        client.on_clock_driven_mouse_button(MouseButton::Right, false);
        assert!(client.export_running(), "a release alone is no click");
        client.on_clock_driven_mouse_button(MouseButton::Right, true);
        assert!(
            !client.export_running(),
            "a click stops an automatic export"
        );
        client.tw_export_clip_ended(&ExportPhase::Cancelled);
        // ...and so does any key.
        client.tw_export_start_for_test();
        client.tw_export.clips.open_automatic_for_test(&clip);
        client.shell_key_event(KeyCode::KeyW, true, false, Some('w'), 3);
        assert!(
            !client.export_running(),
            "any key stops an automatic export"
        );
        client.tw_export_clip_ended(&ExportPhase::Cancelled);
        // A diagnostic run hears nothing, even while it exports.
        client.diagnostic_progress = Some(crate::app::diagnostic::DiagnosticProgress::new(
            crate::app::config::DiagnosticSimulation {
                seed: 11,
                warmup_frames: 2,
            },
        ));
        client.tw_export_start_for_test();
        assert!(!client.input_while_clock_driven());
    }
}
