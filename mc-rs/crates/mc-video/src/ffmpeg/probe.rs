//! Which encoders the `ffmpeg` on PATH offers, for the export window ("H.265" or greyed out), and
//! what to tell the player when there is no ffmpeg.

use std::path::PathBuf;

use super::command::known_encoder;
use super::process;
use crate::VideoCodec;

/// The message when there is no ffmpeg: the export window says it above its buttons, a failed
/// export too. Its first sentence is complete within the one line a failed export shows.
pub const MISSING_FFMPEG: &str = "Video export needs ffmpeg: install the ffmpeg package, then try \
                                  again. For example: sudo apt install ffmpeg";

/// One encoder ffmpeg offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderEntry {
    /// What it encodes.
    pub codec: VideoCodec,
    /// Runs on the GPU.
    pub hardware: bool,
    /// ffmpeg's name for it.
    pub name: String,
}

/// The `ffmpeg` exports use: the first one on PATH. Looked up afresh each time (a few file
/// checks), so one installed while the game runs is found.
#[must_use]
pub fn ffmpeg_path() -> Option<PathBuf> {
    process::find_ffmpeg()
}

/// [`MISSING_FFMPEG`] when there is no ffmpeg on PATH, `None` when there is.
#[must_use]
pub fn ffmpeg_missing() -> Option<String> {
    ffmpeg_path().is_none().then(|| MISSING_FFMPEG.to_owned())
}

/// Every H.264 and H.265 encoder of ffmpeg's that exports can use, in ffmpeg's order. Empty
/// without ffmpeg. Listing an encoder does not prove it runs here (a distribution's ffmpeg lists
/// NVIDIA's on every PC): the export tries each before it starts.
#[must_use]
pub fn encoders() -> Vec<EncoderEntry> {
    let Some(ffmpeg) = ffmpeg_path() else {
        return Vec::new();
    };
    process::listed_encoders(&ffmpeg)
        .into_iter()
        .filter_map(|name| {
            known_encoder(&name).map(|(codec, family)| EncoderEntry {
                codec,
                hardware: family.hardware(),
                name,
            })
        })
        .collect()
}

/// Whether `codec` can be exported here (`None`: no encoder for it), and whether ffmpeg lists a
/// GPU encoder for it.
#[must_use]
pub fn codec_support(codec: VideoCodec) -> Option<bool> {
    let all = encoders();
    let mut entries = all.iter().filter(|e| e.codec == codec).peekable();
    entries.peek()?;
    Some(entries.any(|e| e.hardware))
}
