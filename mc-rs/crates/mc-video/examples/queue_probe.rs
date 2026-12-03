//! How much memory an encode holds while its producer runs ahead of the encoder: frames are
//! written as fast as they can be, and the frames inside the sink writer (handed over, not yet
//! encoded) and the process's private bytes are logged as it goes.
//!
//! `cargo run -p mc-video --example queue_probe -- <out.mp4> [key=value ...]`
//!
//! Keys: `size` (1920x1080), `fps` (60), `frames` (3000), `encoder` (`software`/`auto`), `audio`
//! (1), `mode` (`thread`: through [`mc_video::EncoderThread`] as an export does, with its pacing;
//! `writer`: [`mc_video::Mp4Writer`] alone, the sink writer's own throttle only), `backlog`
//! (`writer` mode: wait while this many frames are inside the encoder, as the export's pacing
//! does; 0 = no waiting), `cbr` (a constant bitrate in bit/s instead of quality), `quality`
//! (80), `raw` (NV12 frames to encode, back and forth, instead of synthetic ones: an export's
//! `MC_RD_EXPORT` `raw=` dump), `every` (log every this many frames, 60), `csv` (the log as a
//! file too).

#[cfg(windows)]
mod memory {
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        page_faults: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged_pool: usize,
        quota_paged_pool: usize,
        quota_peak_non_paged_pool: usize,
        quota_non_paged_pool: usize,
        pagefile: usize,
        peak_pagefile: usize,
        private: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, cb: u32) -> i32;
    }

    /// This process's private bytes (its commit charge), in MB.
    pub fn private_mb() -> f64 {
        let mut counters = Counters {
            cb: std::mem::size_of::<Counters>() as u32,
            ..Counters::default()
        };
        // SAFETY: the pseudo-handle of this process and a counters block whose size is in `cb`.
        let ok =
            unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        if ok == 0 {
            return f64::NAN;
        }
        counters.private as f64 / 1e6
    }
}

#[cfg(windows)]
#[allow(clippy::too_many_lines)]
fn main() {
    use std::io::Write as _;
    use std::time::Instant;

    use mc_video::{
        AacBitrate, AudioConfig, EncoderConfig, EncoderPreference, EncoderThread, FrameRate,
        Mp4Writer, RateControl, VideoCodec,
    };

    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(out) = args.first() else {
        eprintln!("usage: queue_probe <out.mp4> [key=value ...]");
        std::process::exit(2);
    };
    let (mut w, mut h, mut fps, mut frames) = (1920_u32, 1080_u32, 60_u32, 3000_u64);
    let (mut software, mut audio, mut through_thread, mut every) = (true, true, true, 60_u64);
    let mut csv: Option<String> = None;
    let mut backlog = 0_u64;
    let mut cbr: Option<u32> = None;
    let mut quality = 80_u8;
    let mut raw: Option<String> = None;
    for pair in &args[1..] {
        let (key, value) = pair.split_once('=').unwrap_or((pair.as_str(), ""));
        match key {
            "size" => {
                let (a, b) = value.split_once('x').expect("size=WxH");
                (w, h) = (a.parse().expect("w"), b.parse().expect("h"));
            }
            "fps" => fps = value.parse().expect("fps"),
            "frames" => frames = value.parse().expect("frames"),
            "encoder" => software = value != "auto",
            "audio" => audio = value != "0",
            "mode" => through_thread = value != "writer",
            "every" => every = value.parse::<u64>().expect("every").max(1),
            "csv" => csv = Some(value.to_owned()),
            "backlog" => backlog = value.parse().expect("backlog"),
            "cbr" => cbr = Some(value.parse().expect("cbr")),
            "quality" => quality = value.parse().expect("quality"),
            "raw" => raw = Some(value.to_owned()),
            other => panic!("unknown key {other}"),
        }
    }
    let mut config =
        EncoderConfig::new(out.as_str(), w, h, FrameRate::whole(fps), VideoCodec::H264);
    config.rate = match cbr {
        Some(bitrate) => RateControl::ConstantBitrate { bitrate },
        None => RateControl::Quality {
            quality,
            max_bitrate: None,
        },
    };
    config.encoder = if software {
        EncoderPreference::SoftwareOnly
    } else {
        EncoderPreference::Auto
    };
    config.audio = audio.then_some(AudioConfig {
        sample_rate: 48_000,
        channels: 2,
        bitrate: AacBitrate::Kbps128,
    });
    let frame_bytes = config.nv12_frame_bytes();
    // A few synthetic frames: a gradient with moving textured blocks (as `sink_probe`).
    let raw_frames: Option<Vec<Vec<u8>>> = raw.as_ref().map(|path| {
        let bytes = std::fs::read(path).expect("raw file");
        bytes
            .chunks_exact(frame_bytes)
            .map(<[u8]>::to_vec)
            .collect()
    });
    let pictures: Vec<Vec<u8>> = if let Some(frames) = raw_frames {
        // Forward then backward, so the loop has no jump.
        let mut all = frames.clone();
        all.extend(frames.into_iter().rev().skip(1));
        all
    } else {
        (0..16_u32)
            .map(|k| {
                let mut f = vec![128_u8; frame_bytes];
                let luma = (w * h) as usize;
                for y in 0..h {
                    for x in 0..w {
                        let block = ((x + k * 24) / 64 + y / 64) % 3;
                        let tex = ((x * 7 + y * 13 + k * 5) % 32) as u8;
                        let base = ((x + y) * 160 / (w + h)) as u8 + 40;
                        f[(y * w + x) as usize] =
                            base.saturating_add(if block == 0 { tex } else { 0 });
                    }
                }
                for (i, v) in f[luma..].iter_mut().enumerate() {
                    *v = 128_u8.wrapping_add(((i as u32 / 97 + k) % 24) as u8);
                }
                f
            })
            .collect()
    };
    let cycle = pictures.len() as u64;
    let mut log = csv.map(|path| std::fs::File::create(path).expect("csv"));
    let mut line = |text: String| {
        println!("{text}");
        if let Some(file) = log.as_mut() {
            let _ = writeln!(file, "{text}");
        }
    };
    line("t_s,frames,in_sink,private_mb".to_owned());
    let base = memory::private_mb();
    let began = Instant::now();
    let mut peak = (0_u64, 0.0_f64);
    if through_thread {
        let mut encoder = EncoderThread::spawn(config, None, 6).expect("encoder");
        eprintln!(
            "encoder: {} (hardware {})",
            encoder.info().name,
            encoder.info().hardware
        );
        let progress = encoder.progress();
        for index in 0..frames {
            let mut buffer = encoder.buffer();
            buffer.copy_from_slice(&pictures[(index % cycle) as usize]);
            encoder.submit(buffer).expect("submit");
            if index % every == 0 {
                let private = memory::private_mb();
                // Frames queued for the encoder thread, not yet handed to Media Foundation.
                let queued = index + 1 - progress.frames_encoded().min(index + 1);
                peak.1 = peak.1.max(private);
                peak.0 = peak.0.max(queued);
                line(format!(
                    "{:.2},{},{},{:.0}",
                    began.elapsed().as_secs_f64(),
                    index + 1,
                    queued,
                    private
                ));
            }
        }
        let summary = encoder.finish().expect("finish");
        let secs = summary.frames as f64 / f64::from(fps);
        eprintln!(
            "{} frames, {} bytes; {:.0} kbit/s overall (cbr {:?})",
            summary.frames,
            summary.bytes,
            summary.bytes as f64 * 8.0 / secs / 1000.0,
            cbr
        );
    } else {
        let mut writer = Mp4Writer::create(config).expect("writer");
        eprintln!(
            "encoder: {} (hardware {})",
            writer.info().name,
            writer.info().hardware
        );
        let silence = vec![0_i16; 4096 * 2];
        let mut stalls = 0_u64;
        for index in 0..frames {
            if audio {
                let start = FrameRate::whole(fps).frame_start_hns(index);
                let target = (start.max(0) as u64) * 48_000 / 10_000_000;
                while writer.audio_frames_written() + 4096 <= target {
                    writer.write_audio(&silence).expect("audio");
                }
            }
            if backlog > 0 {
                // Wait while `backlog` frames are inside the encoder; give up after 2 s without
                // progress (an encoder that needs more in hand).
                let mut held = writer.video_frames_in_encoder().unwrap_or(0);
                let mut progress = Instant::now();
                while held >= backlog {
                    std::thread::sleep(std::time::Duration::from_micros(500));
                    let now = writer.video_frames_in_encoder().unwrap_or(0);
                    if now < held {
                        progress = Instant::now();
                    } else if progress.elapsed().as_secs_f64() > 2.0 {
                        stalls += 1;
                        break;
                    }
                    held = now;
                }
            }
            writer
                .write_frame(&pictures[(index % cycle) as usize])
                .expect("frame");
            if index % every == 0 {
                let private = memory::private_mb();
                let in_sink = writer.video_frames_in_encoder().unwrap_or(0);
                peak.1 = peak.1.max(private);
                peak.0 = peak.0.max(in_sink);
                line(format!(
                    "{:.2},{},{},{:.0}",
                    began.elapsed().as_secs_f64(),
                    index + 1,
                    in_sink,
                    private
                ));
            }
        }
        let summary = writer.finish().expect("finish");
        let secs = summary.frames as f64 / f64::from(fps);
        eprintln!("{} frames, {} bytes, backlog {backlog}, stalls {stalls}; {:.0} kbit/s overall (cbr {:?})", summary.frames, summary.bytes, summary.bytes as f64 * 8.0 / secs / 1000.0, cbr);
    }
    let seconds = began.elapsed().as_secs_f64();
    eprintln!(
        "{w}x{h} at {fps} fps: {frames} frames in {seconds:.1} s ({:.0} frames/s); private \
         bytes {base:.0} MB at the start, peak {:.0} MB (+{:.0} MB = {:.0} frames of {:.1} MB); \
         most frames in the sink {}",
        frames as f64 / seconds,
        peak.1,
        peak.1 - base,
        (peak.1 - base) / (frame_bytes as f64 / 1e6),
        frame_bytes as f64 / 1e6,
        peak.0
    );
}

#[cfg(not(windows))]
fn main() {}
