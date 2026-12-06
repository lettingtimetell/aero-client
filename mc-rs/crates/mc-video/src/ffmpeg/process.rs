//! Running ffmpeg: finding it on PATH, asking it for its encoders, trial runs, and keeping the
//! end of what it prints (for error messages).

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use super::command::RenderNode;
use super::mkv;
use crate::FrameRate;

/// `ffmpeg` in the first folder of PATH that has it as an executable file. Relative folders in
/// PATH are skipped (they name a different program depending on the current folder).
pub(crate) fn find_ffmpeg() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("ffmpeg"))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// The last ffmpeg asked for its encoders (its path and modification time) and its answer.
type Listed = Option<((PathBuf, Option<SystemTime>), Vec<String>)>;
static LISTED: Mutex<Listed> = Mutex::new(None);

/// Every encoder `ffmpeg` lists (`ffmpeg -encoders`), asked once per ffmpeg (a new one, or the
/// same file updated, is asked again). Empty when it cannot be asked.
pub(crate) fn listed_encoders(ffmpeg: &Path) -> Vec<String> {
    let key = (
        ffmpeg.to_path_buf(),
        std::fs::metadata(ffmpeg)
            .and_then(|meta| meta.modified())
            .ok(),
    );
    let mut listed = LISTED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((known, names)) = listed.as_ref() {
        if *known == key {
            return names.clone();
        }
    }
    let names = match run_for_output(
        ffmpeg,
        &["-hide_banner", "-encoders"],
        Duration::from_secs(10),
    ) {
        Ok(text) => super::command::parse_encoders(&text),
        Err(why) => {
            tracing::warn!(%why, "ffmpeg did not list its encoders");
            Vec::new()
        }
    };
    tracing::info!(
        encoders = ?names
            .iter()
            .filter(|name| super::command::known_encoder(name).is_some())
            .collect::<Vec<_>>(),
        "ffmpeg's video encoders for exports"
    );
    *listed = Some((key, names.clone()));
    names
}

/// Run `ffmpeg args` with nothing on its input; its standard output as text, or why not. Killed
/// after `limit`.
fn run_for_output(ffmpeg: &Path, args: &[&str], limit: Duration) -> Result<String, String> {
    let mut child = Command::new(ffmpeg)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let mut stdout = child.stdout.take().ok_or("no output pipe")?;
    let reader = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stdout, &mut text);
        text
    });
    let status = wait_at_most(&mut child, limit);
    let text = reader.join().unwrap_or_default();
    match status {
        Some(status) if status.success() => Ok(String::from_utf8_lossy(&text).into_owned()),
        Some(status) => Err(format!("ffmpeg exited with {status}")),
        None => Err(format!(
            "ffmpeg did not answer within {} s",
            limit.as_secs()
        )),
    }
}

/// Wait for `child` to end, at most `limit`; killed (and waited for) after that.
pub(crate) fn wait_at_most(
    child: &mut std::process::Child,
    limit: Duration,
) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// The DRM render nodes (`/dev/dri/renderD*`), sorted, each with its device's PCI vendor.
pub(crate) fn render_nodes() -> Vec<RenderNode> {
    let Ok(entries) = std::fs::read_dir("/dev/dri") else {
        return Vec::new();
    };
    let mut nodes: Vec<RenderNode> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.starts_with("renderD").then(|| {
                let vendor =
                    std::fs::read_to_string(format!("/sys/class/drm/{name}/device/vendor"))
                        .ok()
                        .and_then(|text| {
                            u32::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok()
                        });
                RenderNode {
                    path: entry.path(),
                    vendor,
                }
            })
        })
        .collect();
    nodes.sort_by(|a, b| a.path.cmp(&b.path));
    nodes
}

/// Lines of ffmpeg's error output kept for messages.
const KEPT_LINES: usize = 40;
/// Longest line kept.
const LINE_CHARS: usize = 300;

/// The end of what an ffmpeg prints on its error output, read on a thread of its own (an ffmpeg
/// whose error output is not read stops once the pipe is full).
pub(crate) struct ErrorOutput {
    lines: Arc<Mutex<VecDeque<String>>>,
    reader: Option<JoinHandle<()>>,
}

impl ErrorOutput {
    /// Start reading `stderr`. Each line has `hide` (a full path) replaced by `shown` (its file
    /// name): messages and logs never carry the folders above it (players share their logs).
    pub(crate) fn read(stderr: ChildStderr, hide: Option<(String, String)>) -> Self {
        let lines = Arc::new(Mutex::new(VecDeque::new()));
        let kept = Arc::clone(&lines);
        let reader = std::thread::Builder::new()
            .name("ffmpeg output".to_owned())
            .spawn(move || {
                let mut stderr = BufReader::new(stderr);
                let mut raw = Vec::new();
                loop {
                    raw.clear();
                    match stderr.read_until(b'\n', &mut raw) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    let line = tidy(&String::from_utf8_lossy(&raw), hide.as_ref());
                    if line.is_empty() {
                        continue;
                    }
                    tracing::debug!(line, "ffmpeg");
                    let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
                    if kept.len() == KEPT_LINES {
                        kept.pop_front();
                    }
                    kept.push_back(line);
                }
            })
            .ok();
        Self { lines, reader }
    }

    /// Wait until ffmpeg has closed its error output (it has ended).
    pub(crate) fn join(&mut self) {
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }

    /// The last thing ffmpeg said (its last two lines), or `fallback`.
    pub(crate) fn last_words(&self, fallback: &str) -> String {
        let lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        let words: Vec<&str> = lines
            .iter()
            .rev()
            .take(2)
            .rev()
            .map(String::as_str)
            .collect();
        if words.is_empty() {
            fallback.to_owned()
        } else {
            words.join(" / ")
        }
    }
}

/// One line of ffmpeg's output for a message: trimmed, `hide` replaced, the object addresses in
/// its `[name @ 0x55d4...]` prefixes dropped, at most [`LINE_CHARS`] characters.
fn tidy(line: &str, hide: Option<&(String, String)>) -> String {
    let mut line = line.trim().to_owned();
    if let Some((full, shown)) = hide {
        if !full.is_empty() {
            line = line.replace(full.as_str(), shown);
        }
    }
    while let Some(at) = line.find(" @ 0x") {
        let end = line[at + 5..]
            .find(|c: char| !c.is_ascii_hexdigit())
            .map_or(line.len(), |n| at + 5 + n);
        line.replace_range(at..end, "");
    }
    line.chars().take(LINE_CHARS).collect()
}

/// How long a trial run may take (the first use of a graphics card's encoder can take a while).
const TRIAL_LIMIT: Duration = Duration::from_secs(30);

/// Our stream's `header`, then `frames` copies of `frame` timed at `rate`.
fn write_black_frames(
    out: &mut impl Write,
    header: &[u8],
    frame: &[u8],
    rate: FrameRate,
    frames: u32,
) -> std::io::Result<()> {
    out.write_all(header)?;
    for index in 0..u64::from(frames) {
        let time = mkv::frame_time_us(rate, index);
        out.write_all(&mkv::block_header(mkv::VIDEO_TRACK, time, frame.len()))?;
        out.write_all(frame)?;
    }
    Ok(())
}

/// A trial run: ffmpeg with `args` (`command::trial_args`), fed our stream's `header` and
/// `frames` black frames of `frame_bytes` at `rate`. `Ok` when it encoded them and ended cleanly.
pub(crate) fn trial(
    ffmpeg: &Path,
    args: &[OsString],
    header: Vec<u8>,
    frame_bytes: usize,
    luma_bytes: usize,
    rate: FrameRate,
    frames: u32,
) -> Result<(), String> {
    let mut child = Command::new(ffmpeg)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    let mut output = child
        .stderr
        .take()
        .map(|stderr| ErrorOutput::read(stderr, None));
    let feeder = child.stdin.take().map(|mut stdin| {
        std::thread::spawn(move || {
            // Black: Y 16, U and V 128 (limited range).
            let mut frame = vec![128_u8; frame_bytes];
            frame[..luma_bytes.min(frame_bytes)].fill(16);
            // A refusal ends ffmpeg early: its exit status says so, not this write.
            let _ = write_black_frames(&mut stdin, &header, &frame, rate, frames);
        })
    });
    let status = wait_at_most(&mut child, TRIAL_LIMIT);
    if let Some(feeder) = feeder {
        let _ = feeder.join();
    }
    if let Some(output) = output.as_mut() {
        output.join();
    }
    let said = |fallback: &str| {
        output
            .as_ref()
            .map_or_else(|| fallback.to_owned(), |o| o.last_words(fallback))
    };
    match status {
        Some(status) if status.success() => Ok(()),
        Some(status) => Err(said(&format!("exited with {status}"))),
        None => Err(format!("no answer within {} s", TRIAL_LIMIT.as_secs())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_lose_paths_and_addresses() {
        let hide = Some((
            "/home/someone/Videos/Aero Client/clip.mp4.partial".to_owned(),
            "clip.mp4.partial".to_owned(),
        ));
        assert_eq!(
            tidy(
                "[out#0/mp4 @ 0x55d4c3a1b2c0] Error opening output \
                 file:/home/someone/Videos/Aero Client/clip.mp4.partial.\n",
                hide.as_ref()
            ),
            "[out#0/mp4] Error opening output file:clip.mp4.partial."
        );
        assert_eq!(
            tidy("[h264_nvenc @ 0x7f00aa] Cannot load libcuda.so.1\r\n", None),
            "[h264_nvenc] Cannot load libcuda.so.1"
        );
        assert_eq!(tidy("   \n", None), "");
        assert_eq!(tidy(&"x".repeat(500), None).len(), LINE_CHARS);
    }

    #[test]
    fn a_program_is_a_file_with_an_execute_bit() {
        let dir = std::env::temp_dir().join(format!("mc-video-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("ffmpeg");
        std::fs::write(&fake, "#!/bin/sh\n").unwrap();
        assert!(!is_executable(&fake), "not executable yet");
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_executable(&fake));
        assert!(!is_executable(&dir), "a folder is not a program");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
