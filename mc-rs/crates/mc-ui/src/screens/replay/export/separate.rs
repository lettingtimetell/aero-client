//! The export form's row for sounds on their own: more audio tracks in the video, sound files beside
//! it, and how the people of the voice chat sound in both.

use super::{
    options, style, styles, white, ExportDialog, Fonts, Painter, Rect, Target, Tip, CONTROL_H,
    LABEL_W, PAD,
};

/// The row's height in design pixels.
pub(super) const ROW_H: f32 = 44.0;
/// From one switch of a row to the next.
pub(super) const COLUMN_W: f32 = 120.0;
/// The bytes a second that an audio track takes.
const TRACK_BYTES: f32 = 16_000.0;

/// A switch with its name.
pub(super) struct Switch {
    pub(super) name: &'static str,
    pub(super) on: bool,
    /// There is something to switch.
    pub(super) enabled: bool,
    pub(super) target: Target,
    pub(super) tip: &'static str,
}

impl ExportDialog {
    /// How many people speak in the replay's voice chat. Without any, the switch for it is greyed
    /// out and off.
    pub fn set_people(&mut self, people: usize) {
        self.people = people;
        if people == 0 {
            self.settings.voices = false;
        }
    }

    /// What became of the sound files beside the finished video: the name of their folder, or why
    /// there are none.
    pub fn set_sound_files(&mut self, files: Option<Result<String, String>>) {
        self.sound_files = files;
    }

    /// Where the switches for the voice chat, the tracks and the files were in the last frame, and
    /// the button for plain voices, if it could be clicked.
    #[must_use]
    pub fn sound_buttons(&self) -> [Option<Rect>; 4] {
        [
            Target::Voices,
            Target::Tracks,
            Target::Files,
            Target::Plain(true),
        ]
        .map(|target| self.hits.rect_of(target))
    }

    /// A row's switch at `x`, around the height `cy`.
    pub(super) fn switch(
        &mut self,
        painter: &mut Painter<'_>,
        fonts: &mut Fonts<'_>,
        (x, cy): (f32, f32),
        switch: &Switch,
        s: f32,
    ) {
        let enabled = switch.enabled;
        let sw = Rect::new(x, cy - 10.0 * s, 38.0 * s, 20.0 * s);
        let hit = Rect::new(x - 4.0 * s, cy - 16.0 * s, 116.0 * s, 32.0 * s);
        let hover = hit.contains(self.cursor.0, self.cursor.1) && enabled;
        let on = if switch.on { 1.0 } else { 0.0 };
        style::switch(painter, sw, on, hover, !enabled);
        let width = fonts.shadowed_mid(
            painter,
            switch.name,
            sw.right() + 8.0 * s,
            cy,
            styles::body(s),
            white(if enabled { 0.92 } else { 0.4 }),
            s,
        );
        self.hits.push(
            Rect::new(hit.x, hit.y, 38.0 * s + 16.0 * s + width, hit.h),
            switch.target,
            Some(Tip::new(switch.tip, None)),
        );
    }

    /// The row, at the height `y` of `window`. Returns its height.
    pub(super) fn separate_row(
        &mut self,
        painter: &mut Painter<'_>,
        fonts: &mut Fonts<'_>,
        window: Rect,
        y: f32,
        s: f32,
    ) -> f32 {
        let cy = y + ROW_H * s * 0.5;
        let label = "Separate sound";
        let x = window.x + PAD * s;
        fonts.shadowed_mid(painter, label, x, cy, styles::body(s), white(0.86), s);
        let x = x + LABEL_W * s;
        let switches = [
            Switch {
                name: "Tracks",
                on: self.settings.separate_tracks,
                enabled: true,
                target: Target::Tracks,
                tip: "More audio tracks in the video, one for each sound and each person, for \
                      video editors",
            },
            Switch {
                name: "Files",
                on: self.settings.separate_files,
                enabled: true,
                target: Target::Files,
                tip: "A sound file for each sound and each person, in a folder beside the video",
            },
        ];
        for (switch, column) in switches.iter().zip([0.0, 1.0]) {
            let x = x + column * COLUMN_W * s;
            self.switch(painter, fonts, (x, cy), switch, s);
        }
        // How the voices sound there: only a question if there are any.
        let asks = self.has_voices()
            && self.settings.voices
            && (self.settings.separate_tracks || self.settings.separate_files);
        let x = x + 2.0 * COLUMN_W * s;
        let width = window.right() - PAD * s - x;
        let control = Rect::new(x, cy - CONTROL_H * s * 0.5, width, CONTROL_H * s);
        self.segmented_row(
            painter,
            fonts,
            control,
            &[(None, "As heard"), (None, "Plain")],
            usize::from(self.settings.plain_voices),
            &[!asks; 2],
            &[Target::Plain(false), Target::Plain(true)],
            &[
                Tip::new(
                    "A person's own track or file sounds like the video: with distance, direction \
                     and echo",
                    None,
                ),
                Tip::new(
                    "A person's own track or file is only their voice, at full volume",
                    None,
                ),
            ],
            s,
        );
        ROW_H * s
    }

    /// Whether somebody speaks in the replay's voice chat.
    pub(super) fn has_voices(&self) -> bool {
        self.people > 0
    }

    /// `bytes` for the video, and what the people's own tracks add in `duration_us`.
    pub(super) fn with_people(&self, bytes: u64, duration_us: u64) -> u64 {
        let settings = &self.settings;
        if !(settings.separate_tracks && settings.voices && self.has_voices()) {
            return bytes;
        }
        let others = [settings.game_audio, settings.mic, settings.desktop];
        let others = others.iter().filter(|on| **on).count();
        let people = self.people.min(options::export_people_tracks(others));
        // One of them is counted as the voice chat's.
        let more = (people - 1) as f32 * TRACK_BYTES;
        let more = (more * duration_us as f32 / 1e6) as u64;
        match settings.max_bytes() {
            Some(limit) => (bytes + more).min(limit),
            None => bytes + more,
        }
    }

    /// The line under the bar of a finished export, with what became of the sound files; whether
    /// that is bad news.
    pub(super) fn with_sound_files(&self, line: String) -> (String, bool) {
        match &self.sound_files {
            None => (line, false),
            Some(Ok(folder)) => {
                let files = format!("{line}  \u{b7}  sound files in \u{201c}{folder}\u{201d}");
                (files, false)
            }
            Some(Err(reason)) => {
                let told = format!("The video is saved, its sound files are not: {reason}");
                (told, true)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::super::ExportSettings;
    use super::*;

    const SECOND: u64 = 1_000_000;

    fn dialog(people: usize, settings: ExportSettings) -> ExportDialog {
        let now = Instant::now();
        let window = (1280, 720);
        let mut dialog = ExportDialog::new(settings, None, 10 * SECOND, window, true, false, now);
        dialog.set_has_desktop(true);
        dialog.set_people(people);
        dialog
    }

    /// The people's tracks count, as many as a video can have, and never past the size limit.
    #[test]
    fn the_estimate_knows_the_tracks_of_the_people() {
        let tracks = ExportSettings {
            separate_tracks: true,
            ..ExportSettings::default()
        };
        let more = |people, settings: &ExportSettings| {
            let dialog = dialog(people, settings.clone());
            dialog.with_people(1_000_000, 10 * SECOND) - 1_000_000
        };
        let track = (TRACK_BYTES * 10.0) as u64;
        assert_eq!(more(5, &ExportSettings::default()), 0, "one mix");
        assert_eq!(more(0, &tracks), 0);
        assert_eq!(more(1, &tracks), 0, "the voice chat's own track is counted");
        assert_eq!(more(5, &tracks), 4 * track);
        // The game, the microphone and desktop audio have a track each.
        let most = options::export_people_tracks(3);
        assert_eq!(most, 11);
        assert_eq!(more(200, &tracks), (most as u64 - 1) * track);
        let silent = ExportSettings {
            voices: false,
            ..tracks.clone()
        };
        assert_eq!(more(5, &silent), 0);
        let small = ExportSettings {
            max_size: 1,
            ..tracks
        };
        let limit = small.max_bytes().expect("a limit");
        assert_eq!(
            dialog(5, small).with_people(limit - 10, 10 * SECOND),
            limit,
            "the limit holds"
        );
    }

    #[test]
    fn a_finished_export_says_where_its_files_are() {
        let mut dialog = dialog(2, ExportSettings::default());
        let line = || "Saved, 12 MB".to_owned();
        assert_eq!(dialog.with_sound_files(line()), (line(), false));
        dialog.set_sound_files(Some(Ok("Fight audio".to_owned())));
        let (says, bad) = dialog.with_sound_files(line());
        assert!(!bad && says.starts_with("Saved, 12 MB") && says.contains("Fight audio"));
        dialog.set_sound_files(Some(Err("the disk is full".to_owned())));
        let (says, bad) = dialog.with_sound_files(line());
        assert!(bad && says.contains("The video is saved") && says.contains("the disk is full"));
    }
}
