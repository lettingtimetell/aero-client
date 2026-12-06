//! The ffmpeg command line of an export: which encoders to try and in what order, and each one's
//! settings (rate control, quality, keyframes, profile, colour), as `mf/writer.rs` sets them for
//! Media Foundation.

// Built off Linux only for its tests.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::{EncoderConfig, EncoderPreference, RateControl, VideoCodec};

/// PCI vendor IDs (as `GpuAdapter::vendor` and `/sys/class/drm/*/device/vendor` give them).
pub(crate) const NVIDIA: u32 = 0x10DE;

/// How an encoder is driven.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    /// NVIDIA's encoder (`h264_nvenc`, `hevc_nvenc`).
    Nvenc,
    /// VA-API: Intel's and AMD's encoders through Mesa or Intel's driver (`h264_vaapi`,
    /// `hevc_vaapi`), on a render node.
    Vaapi,
    /// x264 on the processor.
    X264,
    /// x265 on the processor.
    X265,
}

impl Family {
    /// Whether it runs on the graphics card.
    pub(crate) fn hardware(self) -> bool {
        matches!(self, Self::Nvenc | Self::Vaapi)
    }
}

/// The encoders tried for H.264, in order of preference within their kind.
const H264_ENCODERS: [(&str, Family); 3] = [
    ("h264_nvenc", Family::Nvenc),
    ("h264_vaapi", Family::Vaapi),
    ("libx264", Family::X264),
];

/// The same for H.265.
const H265_ENCODERS: [(&str, Family); 3] = [
    ("hevc_nvenc", Family::Nvenc),
    ("hevc_vaapi", Family::Vaapi),
    ("libx265", Family::X265),
];

/// Whether `name` is an encoder this writer knows, and for which codec and how.
pub(crate) fn known_encoder(name: &str) -> Option<(VideoCodec, Family)> {
    H264_ENCODERS
        .iter()
        .map(|&(n, f)| (n, VideoCodec::H264, f))
        .chain(H265_ENCODERS.iter().map(|&(n, f)| (n, VideoCodec::H265, f)))
        .find(|(n, _, _)| *n == name)
        .map(|(_, codec, family)| (codec, family))
}

/// A VA-API render node (`/dev/dri/renderD128`...) and the PCI vendor of its device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RenderNode {
    /// The device file.
    pub path: PathBuf,
    /// Its PCI vendor, when the system says.
    pub vendor: Option<u32>,
}

/// One encoder to try.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    /// ffmpeg's name for it.
    pub encoder: &'static str,
    /// How it is driven.
    pub family: Family,
    /// VA-API: the render node it runs on.
    pub device: Option<PathBuf>,
}

impl Candidate {
    /// Its name in the export panel and the log.
    pub(crate) fn label(&self) -> String {
        format!("ffmpeg {}", self.encoder)
    }
}

/// How many encoder settings to hand over, as `mf/writer.rs`'s `Params`: everything, then only
/// what the export cannot do without (an older ffmpeg refuses newer option values, such as
/// NVENC's `p1`..`p7` presets before ffmpeg 4.3, or VA-API's `-rc_mode` before 4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Params {
    /// Rate control with its peak and buffer, preset, quiet encoder logs.
    Full,
    /// Only the rate control mode and its quality or bitrate, keyframes, profile and colour.
    Essential,
}

/// The encoders to try for `config`, best first, among those ffmpeg lists (`listed`). With
/// [`EncoderPreference::Auto`], the graphics card's encoders come first (the render adapter's
/// own kind first: NVENC on NVIDIA, VA-API on the others), then the processor's.
pub(crate) fn candidates(
    config: &EncoderConfig,
    listed: &[String],
    nodes: &[RenderNode],
) -> Vec<Candidate> {
    let table = match config.codec {
        VideoCodec::H264 => &H264_ENCODERS,
        VideoCodec::H265 => &H265_ENCODERS,
    };
    let is_listed = |name: &str| listed.iter().any(|l| l == name);
    let vendor = config.adapter.as_ref().map(|adapter| adapter.vendor);
    let mut hardware = Vec::new();
    let mut software = Vec::new();
    for &(encoder, family) in table.iter().filter(|(name, _)| is_listed(name)) {
        match family {
            Family::Nvenc => hardware.push(Candidate {
                encoder,
                family,
                device: None,
            }),
            Family::Vaapi => {
                // NVIDIA's own driver encodes through NVENC only. The render adapter's node
                // first; at most two nodes are tried.
                let mut usable: Vec<&RenderNode> = nodes
                    .iter()
                    .filter(|node| node.vendor != Some(NVIDIA))
                    .collect();
                usable.sort_by_key(|node| vendor.is_none() || node.vendor != vendor);
                for node in usable.into_iter().take(2) {
                    hardware.push(Candidate {
                        encoder,
                        family,
                        device: Some(node.path.clone()),
                    });
                }
            }
            Family::X264 | Family::X265 => software.push(Candidate {
                encoder,
                family,
                device: None,
            }),
        }
    }
    if vendor.is_some_and(|vendor| vendor != NVIDIA) {
        hardware.sort_by_key(|candidate| candidate.family != Family::Vaapi);
    }
    match config.encoder {
        EncoderPreference::Auto => hardware.into_iter().chain(software).collect(),
        EncoderPreference::HardwareOnly => hardware,
        EncoderPreference::SoftwareOnly => software,
    }
}

/// x264's preset: the fast one commonly used to record games while they are played. With the
/// rate factors of [`quantiser`], its files are about as large as Media Foundation's at the same
/// quality.
pub(crate) const X264_PRESET: &str = "veryfast";
/// x265's preset, the same as x264's.
pub(crate) const X265_PRESET: &str = "veryfast";
/// NVENC's preset: NVIDIA's balanced one (ffmpeg's default since 4.3).
pub(crate) const NVENC_PRESET: &str = "p4";

/// A value for `quality` (1..=100) on a curve through calibrated points, `(quality, value)`
/// sorted by quality: straight lines between them, the end values beyond them.
fn on_curve(points: &[(u8, f32)], quality: u8) -> f32 {
    let q = f32::from(quality.clamp(1, 100));
    let first = points[0];
    if q <= f32::from(first.0) {
        return first.1;
    }
    for pair in points.windows(2) {
        let ((q0, v0), (q1, v1)) = (pair[0], pair[1]);
        if q <= f32::from(q1) {
            let t = (q - f32::from(q0)) / (f32::from(q1) - f32::from(q0));
            return v0 + (v1 - v0) * t;
        }
    }
    points[points.len() - 1].1
}

/// The quantiser a quality (1..=100) gives on `family` for `codec`: x264's and x265's constant
/// rate factor, NVENC's and VA-API's constant QP (0..=51, lower is better).
///
/// Calibrated so each of the export's choices (55 small, 68 balanced, 80 high, 96 near lossless)
/// gives the luma PSNR Media Foundation's NVIDIA encoder gives on Windows at the same choice, on
/// the same frames (1280x720 at 60 fps of the SkyWars capture's orbit camera;
/// `examples/calibrate.rs` on Windows, ffmpeg's encoders on Linux with these presets): H.264
/// 34.9, 38.0, 40.5 and 44.1 dB; H.265 35.5, 38.8, 41.4 and 45.2 dB. The bitrates came out
/// within 15% of Media Foundation's. VA-API was not measured (no such encoder where this was
/// calibrated): it takes NVENC's values.
pub(crate) fn quantiser(family: Family, codec: VideoCodec, quality: u8) -> f32 {
    let points: &[(u8, f32)] = match (family, codec) {
        (Family::X264 | Family::X265, VideoCodec::H264) => &[
            (1, 51.0),
            (55, 20.6),
            (68, 16.2),
            (80, 12.7),
            (96, 7.5),
            (100, 6.0),
        ],
        (Family::X264 | Family::X265, VideoCodec::H265) => &[
            (1, 51.0),
            (55, 21.6),
            (68, 16.4),
            (80, 12.9),
            (96, 8.3),
            (100, 7.0),
        ],
        (Family::Nvenc | Family::Vaapi, VideoCodec::H264) => &[
            (1, 51.0),
            (55, 26.8),
            (68, 21.9),
            (80, 18.6),
            (96, 14.0),
            (100, 12.0),
        ],
        (Family::Nvenc | Family::Vaapi, VideoCodec::H265) => &[
            (1, 51.0),
            (55, 26.7),
            (68, 21.4),
            (80, 18.0),
            (96, 13.1),
            (100, 11.0),
        ],
    };
    on_curve(points, quality).clamp(0.0, 51.0)
}

/// [`quantiser`] as its option takes it: a rate factor to a tenth, a QP whole.
fn quantiser_text(family: Family, codec: VideoCodec, quality: u8) -> String {
    let value = quantiser(family, codec, quality);
    match family {
        Family::X264 | Family::X265 => format!("{value:.1}"),
        Family::Nvenc | Family::Vaapi => (value.round() as u8).to_string(),
    }
}

fn push(args: &mut Vec<OsString>, items: &[&str]) {
    args.extend(items.iter().map(OsString::from));
}

/// The options before the input: VA-API's device.
fn global_options(candidate: &Candidate) -> Vec<OsString> {
    let mut args = Vec::new();
    if let (Family::Vaapi, Some(device)) = (candidate.family, &candidate.device) {
        args.push("-vaapi_device".into());
        args.push(device.clone().into_os_string());
    }
    args
}

/// The video encoder's options: codec, rate control, keyframes, profile, preset, the frame rate
/// and the colour tags (BT.709, limited range, as `nv12.rs` makes the frames).
fn video_options(config: &EncoderConfig, candidate: &Candidate, params: Params) -> Vec<OsString> {
    let full = params == Params::Full;
    let family = candidate.family;
    let mut args: Vec<OsString> = Vec::new();
    if family == Family::Vaapi {
        // The frames go up to the graphics card first.
        push(&mut args, &["-vf", "format=nv12,hwupload"]);
    }
    push(&mut args, &["-c:v", candidate.encoder]);
    let bits = |value: u32| value.to_string();
    match config.rate {
        RateControl::Quality {
            quality,
            max_bitrate,
        } => {
            let q = quantiser_text(family, config.codec, quality);
            let cap = max_bitrate.filter(|_| full);
            match family {
                Family::X264 | Family::X265 => push(&mut args, &["-crf", &q]),
                // A cap needs NVENC's rate control: constant quality under the peak.
                Family::Nvenc if cap.is_some() => {
                    push(&mut args, &["-rc", "vbr", "-cq", &q, "-b:v", "0"]);
                }
                // Constant QP otherwise. NVENC's constant quality without a peak caps the bitrate
                // by itself (measured at 720p60: about 17 Mbit/s for H.264 and 10 for H.265, so
                // every choice from Balanced up made the same file).
                Family::Nvenc => push(&mut args, &["-rc", "constqp", "-qp", &q]),
                Family::Vaapi if full => push(&mut args, &["-rc_mode", "CQP", "-qp", &q]),
                Family::Vaapi => push(&mut args, &["-qp", &q]),
            }
            if let Some(max) = cap {
                push(&mut args, &["-maxrate", &bits(max), "-bufsize", &bits(max)]);
            }
        }
        RateControl::Bitrate { average } => {
            match family {
                Family::Nvenc if full => push(&mut args, &["-rc", "vbr"]),
                Family::Vaapi if full => push(&mut args, &["-rc_mode", "VBR"]),
                _ => {}
            }
            push(&mut args, &["-b:v", &bits(average)]);
            if full {
                // Peaks up to 1.5x the average, as on Windows.
                let peak = average.saturating_add(average / 2);
                push(
                    &mut args,
                    &["-maxrate", &bits(peak), "-bufsize", &bits(average)],
                );
            }
        }
        RateControl::ConstantBitrate { bitrate } => {
            match family {
                Family::Nvenc => push(&mut args, &["-rc", "cbr"]),
                Family::Vaapi if full => push(&mut args, &["-rc_mode", "CBR"]),
                _ => {}
            }
            // The peak at the bitrate (before ffmpeg 4.3 that is how VA-API chose CBR), and a
            // half-second buffer, as on Windows: tight enough that the size cannot drift. A
            // hardware encoder may refuse a buffer its level does not allow (NVENC did through
            // Media Foundation), so the essentials leave the buffer to it.
            push(
                &mut args,
                &["-b:v", &bits(bitrate), "-maxrate", &bits(bitrate)],
            );
            if full || !family.hardware() {
                push(&mut args, &["-bufsize", &bits(bitrate / 2)]);
            }
        }
    }
    let keyframes = config.effective_keyframe_interval().to_string();
    push(&mut args, &["-g", &keyframes]);
    let profile = match config.codec {
        VideoCodec::H264 => "high",
        VideoCodec::H265 => "main",
    };
    push(&mut args, &["-profile:v", profile]);
    if full {
        match family {
            Family::X264 => push(&mut args, &["-preset", X264_PRESET]),
            Family::X265 => push(
                &mut args,
                &["-preset", X265_PRESET, "-x265-params", "log-level=error"],
            ),
            Family::Nvenc => push(&mut args, &["-preset", NVENC_PRESET]),
            Family::Vaapi => {}
        }
    }
    let rate = format!("{}/{}", config.frame_rate.num, config.frame_rate.den.max(1));
    push(
        &mut args,
        &[
            "-r",
            &rate,
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-color_range",
            "tv",
        ],
    );
    args
}

/// The start of every command: quiet, then the encoder's global options, then our stream on
/// standard input.
fn input(candidate: &Candidate, loglevel: &str) -> Vec<OsString> {
    let mut args = Vec::new();
    push(
        &mut args,
        &["-hide_banner", "-nostats", "-loglevel", loglevel],
    );
    args.extend(global_options(candidate));
    push(&mut args, &["-f", "matroska", "-i", "pipe:0"]);
    args
}

/// The arguments of the export's ffmpeg: our stream in (video, then `audio_inputs` PCM tracks:
/// the mix and the separate tracks), the MP4 at `output` out. With separate tracks the mix is
/// encoded once more as the last track (see `crate::tracks`).
pub(crate) fn encode_args(
    config: &EncoderConfig,
    candidate: &Candidate,
    params: Params,
    audio_inputs: usize,
    output: &Path,
) -> Vec<OsString> {
    let mut args = input(candidate, "warning");
    push(&mut args, &["-map", "0:v:0"]);
    for track in 0..audio_inputs {
        push(&mut args, &["-map", &format!("0:a:{track}")]);
    }
    if audio_inputs > 1 {
        push(&mut args, &["-map", "0:a:0"]);
    }
    args.extend(video_options(config, candidate, params));
    if let (Some(audio), true) = (config.audio, audio_inputs > 0) {
        let bitrate = audio.bitrate.bits_per_second().to_string();
        push(&mut args, &["-c:a", "aac", "-b:a", &bitrate]);
    }
    push(
        &mut args,
        &[
            "-map_metadata",
            "-1",
            // ffmpeg before 4.4 fails an export whose sound reaches the muxer long before the
            // first video packet (an encoder's look-ahead) once 128 packets wait.
            "-max_muxing_queue_size",
            "4096",
            "-f",
            "mp4",
            "-y",
        ],
    );
    // `file:` so no part of the name is read as another protocol.
    let mut target = OsString::from("file:");
    target.push(output.as_os_str());
    args.push(target);
    args
}

/// The arguments of a trial run of `candidate` with `config`'s video settings on a couple of
/// frames, written nowhere: ffmpeg opens an encoder only when the first frame reaches it, so
/// this is how a listed encoder that cannot run here (no driver, a size or rate it refuses) is
/// found before the export starts.
pub(crate) fn trial_args(
    config: &EncoderConfig,
    candidate: &Candidate,
    params: Params,
    frames: u32,
) -> Vec<OsString> {
    let mut args = input(candidate, "error");
    push(&mut args, &["-map", "0:v:0"]);
    args.extend(video_options(config, candidate, params));
    push(
        &mut args,
        &["-frames:v", &frames.to_string(), "-f", "null", "-"],
    );
    args
}

/// The encoder names in `ffmpeg -encoders` output: after the legend's `------` line, one
/// encoder per line, `<six capability letters> <name> <description>`.
pub(crate) fn parse_encoders(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut listing = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("------") {
            listing = true;
            continue;
        }
        if !listing {
            continue;
        }
        let mut words = line.split_whitespace();
        let (Some(flags), Some(name)) = (words.next(), words.next()) else {
            continue;
        };
        if flags.len() == 6 && flags.starts_with(['V', 'A', 'S']) {
            names.push(name.to_owned());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AacBitrate, AudioConfig, FrameRate, GpuAdapter};

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    /// The value after `option` (the last time it appears).
    fn value_of(args: &[String], option: &str) -> Option<String> {
        args.iter()
            .rposition(|a| a == option)
            .and_then(|at| args.get(at + 1).cloned())
    }

    fn listed(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    fn node(path: &str, vendor: u32) -> RenderNode {
        RenderNode {
            path: PathBuf::from(path),
            vendor: Some(vendor),
        }
    }

    fn config(codec: VideoCodec) -> EncoderConfig {
        EncoderConfig::new("/v/clip.mp4", 1920, 1080, FrameRate::whole(60), codec)
    }

    fn names(list: &[Candidate]) -> Vec<String> {
        list.iter()
            .map(|c| match &c.device {
                Some(device) => format!("{}@{}", c.encoder, device.display()),
                None => c.encoder.to_owned(),
            })
            .collect()
    }

    const ALL: [&str; 6] = [
        "libx264",
        "h264_nvenc",
        "h264_vaapi",
        "libx265",
        "hevc_nvenc",
        "hevc_vaapi",
    ];

    #[test]
    fn automatic_tries_the_graphics_card_first_then_the_processor() {
        let nodes = [node("/dev/dri/renderD128", 0x1002)];
        let mut nvidia = config(VideoCodec::H264);
        nvidia.adapter = Some(GpuAdapter {
            vendor: NVIDIA,
            device: 1,
            name: "a".into(),
        });
        assert_eq!(
            names(&candidates(&nvidia, &listed(&ALL), &nodes)),
            ["h264_nvenc", "h264_vaapi@/dev/dri/renderD128", "libx264"]
        );
        // An AMD or Intel render adapter: its VA-API encoder first.
        let mut amd = config(VideoCodec::H265);
        amd.adapter = Some(GpuAdapter {
            vendor: 0x1002,
            device: 1,
            name: "b".into(),
        });
        assert_eq!(
            names(&candidates(&amd, &listed(&ALL), &nodes)),
            ["hevc_vaapi@/dev/dri/renderD128", "hevc_nvenc", "libx265"]
        );
        // No adapter given: NVENC, VA-API, software.
        assert_eq!(
            names(&candidates(
                &config(VideoCodec::H264),
                &listed(&ALL),
                &nodes
            )),
            ["h264_nvenc", "h264_vaapi@/dev/dri/renderD128", "libx264"]
        );
    }

    #[test]
    fn only_listed_encoders_and_usable_render_nodes_are_tried() {
        // No render node: no VA-API; ffmpeg without NVENC (a distribution build without it).
        assert_eq!(
            names(&candidates(
                &config(VideoCodec::H264),
                &listed(&["libx264", "h264_vaapi"]),
                &[]
            )),
            ["libx264"]
        );
        // An NVIDIA render node never gets VA-API; the render adapter's node first, two at most.
        let nodes = [
            node("/dev/dri/renderD128", NVIDIA),
            node("/dev/dri/renderD129", 0x8086),
            node("/dev/dri/renderD130", 0x1002),
            node("/dev/dri/renderD131", 0x1002),
        ];
        let mut amd = config(VideoCodec::H264);
        amd.adapter = Some(GpuAdapter {
            vendor: 0x1002,
            device: 2,
            name: "c".into(),
        });
        assert_eq!(
            names(&candidates(&amd, &listed(&["h264_vaapi"]), &nodes)),
            [
                "h264_vaapi@/dev/dri/renderD130",
                "h264_vaapi@/dev/dri/renderD131"
            ]
        );
        // Without H.265 encoders there is nothing to try for H.265.
        assert!(candidates(&config(VideoCodec::H265), &listed(&["libx264"]), &[]).is_empty());
    }

    #[test]
    fn processor_only_and_graphics_card_only_keep_to_their_kind() {
        let nodes = [node("/dev/dri/renderD128", 0x8086)];
        let mut software = config(VideoCodec::H264);
        software.encoder = EncoderPreference::SoftwareOnly;
        assert_eq!(
            names(&candidates(&software, &listed(&ALL), &nodes)),
            ["libx264"]
        );
        let mut hardware = config(VideoCodec::H265);
        hardware.encoder = EncoderPreference::HardwareOnly;
        assert_eq!(
            names(&candidates(&hardware, &listed(&ALL), &nodes)),
            ["hevc_nvenc", "hevc_vaapi@/dev/dri/renderD128"]
        );
    }

    fn candidate(encoder: &'static str) -> Candidate {
        let (_, family) = known_encoder(encoder).expect("known");
        Candidate {
            encoder,
            family,
            device: (family == Family::Vaapi).then(|| PathBuf::from("/dev/dri/renderD128")),
        }
    }

    #[test]
    fn quality_mode_uses_each_encoders_constant_quality() {
        let mut c = config(VideoCodec::H264);
        c.rate = RateControl::Quality {
            quality: 80,
            max_bitrate: None,
        };
        let x264 = strings(&video_options(&c, &candidate("libx264"), Params::Full));
        assert_eq!(value_of(&x264, "-crf").as_deref(), Some("12.7"));
        assert_eq!(value_of(&x264, "-preset").as_deref(), Some(X264_PRESET));
        assert_eq!(value_of(&x264, "-profile:v").as_deref(), Some("high"));
        assert_eq!(value_of(&x264, "-g").as_deref(), Some("60"));
        assert!(!x264.contains(&"-maxrate".to_owned()));
        // NVENC: a constant QP (its constant quality caps the bitrate by itself).
        let nvenc = strings(&video_options(&c, &candidate("h264_nvenc"), Params::Full));
        assert_eq!(value_of(&nvenc, "-rc").as_deref(), Some("constqp"));
        assert_eq!(value_of(&nvenc, "-qp").as_deref(), Some("19"));
        assert_eq!(value_of(&nvenc, "-cq"), None);
        assert_eq!(value_of(&nvenc, "-preset").as_deref(), Some(NVENC_PRESET));
        // The essentials only: the same constant QP, no preset.
        let old = strings(&video_options(
            &c,
            &candidate("h264_nvenc"),
            Params::Essential,
        ));
        assert_eq!(value_of(&old, "-rc").as_deref(), Some("constqp"));
        assert_eq!(value_of(&old, "-qp").as_deref(), Some("19"));
        assert_eq!(value_of(&old, "-preset"), None);
        let vaapi = strings(&video_options(&c, &candidate("h264_vaapi"), Params::Full));
        assert_eq!(
            value_of(&vaapi, "-vf").as_deref(),
            Some("format=nv12,hwupload")
        );
        assert_eq!(value_of(&vaapi, "-rc_mode").as_deref(), Some("CQP"));
        assert_eq!(value_of(&vaapi, "-qp").as_deref(), Some("19"));
        let old = strings(&video_options(
            &c,
            &candidate("h264_vaapi"),
            Params::Essential,
        ));
        assert_eq!(value_of(&old, "-rc_mode"), None);
        // H.265: Main profile, quiet x265.
        let mut h265 = config(VideoCodec::H265);
        h265.rate = c.rate;
        let x265 = strings(&video_options(&h265, &candidate("libx265"), Params::Full));
        assert_eq!(value_of(&x265, "-profile:v").as_deref(), Some("main"));
        assert_eq!(value_of(&x265, "-crf").as_deref(), Some("12.9"));
        assert_eq!(
            value_of(&x265, "-x265-params").as_deref(),
            Some("log-level=error")
        );
        let hevc = strings(&video_options(
            &h265,
            &candidate("hevc_nvenc"),
            Params::Full,
        ));
        assert_eq!(value_of(&hevc, "-qp").as_deref(), Some("18"));
        // A quality with a cap: NVENC's rate control keeps the quality under the peak.
        c.rate = RateControl::Quality {
            quality: 80,
            max_bitrate: Some(8_000_000),
        };
        let capped = strings(&video_options(&c, &candidate("libx264"), Params::Full));
        assert_eq!(value_of(&capped, "-maxrate").as_deref(), Some("8000000"));
        let capped = strings(&video_options(&c, &candidate("h264_nvenc"), Params::Full));
        assert_eq!(value_of(&capped, "-rc").as_deref(), Some("vbr"));
        assert_eq!(value_of(&capped, "-cq").as_deref(), Some("19"));
        assert_eq!(value_of(&capped, "-maxrate").as_deref(), Some("8000000"));
    }

    /// The export's four choices at their calibrated values, on every encoder.
    #[test]
    fn the_quality_choices_land_on_the_calibrated_quantisers() {
        let at = |family, codec, quality| quantiser_text(family, codec, quality);
        let h264: Vec<String> = [55, 68, 80, 96]
            .into_iter()
            .map(|q| at(Family::X264, VideoCodec::H264, q))
            .collect();
        assert_eq!(h264, ["20.6", "16.2", "12.7", "7.5"]);
        let h265: Vec<String> = [55, 68, 80, 96]
            .into_iter()
            .map(|q| at(Family::X265, VideoCodec::H265, q))
            .collect();
        assert_eq!(h265, ["21.6", "16.4", "12.9", "8.3"]);
        let nvenc: Vec<String> = [55, 68, 80, 96]
            .into_iter()
            .map(|q| at(Family::Nvenc, VideoCodec::H264, q))
            .collect();
        assert_eq!(nvenc, ["27", "22", "19", "14"]);
        let hevc: Vec<String> = [55, 68, 80, 96]
            .into_iter()
            .map(|q| at(Family::Nvenc, VideoCodec::H265, q))
            .collect();
        assert_eq!(hevc, ["27", "21", "18", "13"]);
        // VA-API takes NVENC's values; between the choices the curve is a straight line.
        assert_eq!(
            at(Family::Vaapi, VideoCodec::H264, 80),
            at(Family::Nvenc, VideoCodec::H264, 80)
        );
        assert_eq!(at(Family::X264, VideoCodec::H264, 71), "15.3");
    }

    #[test]
    fn a_size_limit_gets_a_constant_bitrate_with_a_half_second_buffer() {
        let mut c = config(VideoCodec::H264);
        c.rate = RateControl::ConstantBitrate { bitrate: 2_400_000 };
        for encoder in ["libx264", "h264_nvenc", "h264_vaapi"] {
            let args = strings(&video_options(&c, &candidate(encoder), Params::Full));
            assert_eq!(
                value_of(&args, "-b:v").as_deref(),
                Some("2400000"),
                "{encoder}"
            );
            assert_eq!(
                value_of(&args, "-maxrate").as_deref(),
                Some("2400000"),
                "{encoder}"
            );
            assert_eq!(
                value_of(&args, "-bufsize").as_deref(),
                Some("1200000"),
                "{encoder}"
            );
        }
        let nvenc = strings(&video_options(
            &c,
            &candidate("h264_nvenc"),
            Params::Essential,
        ));
        assert_eq!(value_of(&nvenc, "-rc").as_deref(), Some("cbr"));
        assert_eq!(value_of(&nvenc, "-bufsize"), None);
        // An average bitrate peaks at 1.5x.
        c.rate = RateControl::Bitrate { average: 4_000_000 };
        let vbr = strings(&video_options(&c, &candidate("libx264"), Params::Full));
        assert_eq!(value_of(&vbr, "-maxrate").as_deref(), Some("6000000"));
    }

    #[test]
    fn the_frame_rate_is_exact_and_the_colour_is_bt709_limited() {
        let mut c = config(VideoCodec::H264);
        c.frame_rate = FrameRate::new(60_000, 1001);
        let args = strings(&video_options(&c, &candidate("libx264"), Params::Essential));
        assert_eq!(value_of(&args, "-r").as_deref(), Some("60000/1001"));
        assert_eq!(value_of(&args, "-colorspace").as_deref(), Some("bt709"));
        assert_eq!(
            value_of(&args, "-color_primaries").as_deref(),
            Some("bt709")
        );
        assert_eq!(value_of(&args, "-color_trc").as_deref(), Some("bt709"));
        assert_eq!(value_of(&args, "-color_range").as_deref(), Some("tv"));
    }

    #[test]
    fn the_export_command_maps_the_mix_again_after_separate_tracks() {
        let mut c = config(VideoCodec::H264);
        c.audio = Some(AudioConfig {
            sample_rate: 48_000,
            channels: 2,
            bitrate: AacBitrate::Kbps160,
        });
        let output = Path::new("/home/someone/Videos/Aero Client/clip.mp4.partial");
        let args = strings(&encode_args(
            &c,
            &candidate("libx264"),
            Params::Full,
            3,
            output,
        ));
        let maps: Vec<&str> = args
            .windows(2)
            .filter(|w| w[0] == "-map")
            .map(|w| w[1].as_str())
            .collect();
        assert_eq!(maps, ["0:v:0", "0:a:0", "0:a:1", "0:a:2", "0:a:0"]);
        assert_eq!(value_of(&args, "-c:a").as_deref(), Some("aac"));
        assert_eq!(value_of(&args, "-b:a").as_deref(), Some("160000"));
        assert_eq!(value_of(&args, "-f").as_deref(), Some("mp4"));
        assert_eq!(
            args.last().map(String::as_str),
            Some("file:/home/someone/Videos/Aero Client/clip.mp4.partial")
        );
        // Our stream comes in on standard input, as Matroska.
        let i = args.iter().position(|a| a == "-i").expect("-i");
        assert_eq!(args[i + 1], "pipe:0");
        assert_eq!(args[i - 1], "matroska");
        // One audio track: no copy of it; no audio: no audio options.
        let one = strings(&encode_args(
            &c,
            &candidate("libx264"),
            Params::Full,
            1,
            output,
        ));
        assert_eq!(one.iter().filter(|a| *a == "-map").count(), 2);
        c.audio = None;
        let silent = strings(&encode_args(
            &c,
            &candidate("libx264"),
            Params::Full,
            0,
            output,
        ));
        assert!(!silent.contains(&"-c:a".to_owned()));
    }

    #[test]
    fn vaapi_names_its_device_before_the_input() {
        let c = config(VideoCodec::H264);
        let args = strings(&trial_args(&c, &candidate("h264_vaapi"), Params::Full, 2));
        let device = args
            .iter()
            .position(|a| a == "-vaapi_device")
            .expect("device");
        let input = args.iter().position(|a| a == "-i").expect("-i");
        assert!(device < input);
        assert_eq!(args[device + 1], "/dev/dri/renderD128");
        assert_eq!(value_of(&args, "-frames:v").as_deref(), Some("2"));
        assert_eq!(&args[args.len() - 3..], ["-f", "null", "-"]);
    }

    #[test]
    fn higher_quality_never_means_a_coarser_quantiser() {
        for family in [Family::X264, Family::X265, Family::Nvenc, Family::Vaapi] {
            for codec in [VideoCodec::H264, VideoCodec::H265] {
                let mut last = f32::MAX;
                for quality in 1..=100 {
                    let q = quantiser(family, codec, quality);
                    assert!(
                        q <= last,
                        "{family:?} {codec:?} at {quality}: {q} after {last}"
                    );
                    assert!((0.0..=51.0).contains(&q));
                    last = q;
                }
                assert_eq!(quantiser(family, codec, 1), 51.0);
                assert_eq!(quantiser(family, codec, 0), quantiser(family, codec, 1));
            }
        }
    }

    #[test]
    fn the_encoder_list_is_read_from_ffmpegs_output() {
        // ffmpeg 8.0's layout (4.x prints the same columns).
        let text = "Encoders:\n V..... = Video\n A..... = Audio\n S..... = Subtitle\n \
                    .F.... = Frame-level multithreading\n ------\n V....D libx264              \
                    libx264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 (codec h264)\n V....D \
                    h264_nvenc           NVIDIA NVENC H.264 encoder (codec h264)\n V..... \
                    h264_qsv             H.264 (Intel Quick Sync Video acceleration)\n A....D aac \
                                    AAC (Advanced Audio Coding)\n S..... ass  ASS subtitle\n\n";
        let names = parse_encoders(text);
        assert_eq!(names, ["libx264", "h264_nvenc", "h264_qsv", "aac", "ass"]);
        // The legend's lines are not encoders.
        assert!(!names.iter().any(|n| n == "="));
        assert!(parse_encoders("nothing here\n").is_empty());
        assert_eq!(
            known_encoder("hevc_vaapi"),
            Some((VideoCodec::H265, Family::Vaapi))
        );
        assert_eq!(known_encoder("h264_qsv"), None);
    }
}
