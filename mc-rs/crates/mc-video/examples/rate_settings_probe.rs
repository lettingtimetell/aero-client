//! What a video encoder does with the export's settings: the sink writer set up as
//! `mf/writer.rs` sets it up (video only), the encoder's own values read back through
//! `ICodecAPI` after `BeginWriting`, then real frames encoded and the delivered bitrate and speed
//! printed. It measured `writer.rs`'s quality-versus-speed value and the size limit's lowest
//! bitrate on each encoder.
//!
//! `cargo run -p mc-video --release --example rate_settings_probe -- <out.mp4> raw=<frames.nv12>`
//!
//! Keys: `raw` (NV12 frames, encoded back and forth: an export's `MC_RD_EXPORT` `raw=` dump),
//! `size` (1920x1080), `fps` (60), `frames` (600), `encoder` (`hw`/`sw`), `cbr` (a constant
//! bitrate in bit/s) or `quality` (80), `qvs` (quality versus speed, 50), `gop` (keyframe interval
//! in frames; the frame rate), `params` (`full`, or `essential`: no buffer size and no quality
//! versus speed), `set=<name>:<value>` (an `ICodecAPI` value set after `BeginWriting`), `keep`
//! (1: keep the file).

#[cfg(windows)]
mod probe {
    use std::time::Instant;

    use windows::core::{Interface, GUID, HSTRING};
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4, VT_UI8};

    fn named(name: &str) -> Option<GUID> {
        Some(match name {
            "rate_control" => CODECAPI_AVEncCommonRateControlMode,
            "mean_bitrate" => CODECAPI_AVEncCommonMeanBitRate,
            "max_bitrate" => CODECAPI_AVEncCommonMaxBitRate,
            "buffer_size" => CODECAPI_AVEncCommonBufferSize,
            "quality" => CODECAPI_AVEncCommonQuality,
            "quality_vs_speed" => CODECAPI_AVEncCommonQualityVsSpeed,
            "gop" => CODECAPI_AVEncMPVGOPSize,
            "b_frames" => CODECAPI_AVEncMPVDefaultBPictureCount,
            "max_qp" => CODECAPI_AVEncVideoMaxQP,
            "min_qp" => CODECAPI_AVEncVideoMinQP,
            "low_latency" => CODECAPI_AVLowLatencyMode,
            _ => return None,
        })
    }

    const REPORT: &[&str] = &[
        "rate_control",
        "mean_bitrate",
        "max_bitrate",
        "buffer_size",
        "quality",
        "quality_vs_speed",
        "gop",
        "b_frames",
        "max_qp",
        "min_qp",
        "low_latency",
    ];

    fn read(codec: &ICodecAPI, name: &str) -> String {
        let Some(key) = named(name) else {
            return "?".into();
        };
        // SAFETY: a live ICodecAPI and a valid key; the VARIANT is read by its type tag.
        unsafe {
            if codec.IsSupported(&key).is_err() {
                return "unsupported".into();
            }
            match codec.GetValue(&key) {
                Ok(v) => {
                    let inner = &v.Anonymous.Anonymous;
                    match inner.vt {
                        VT_UI4 => inner.Anonymous.ulVal.to_string(),
                        VT_UI8 => inner.Anonymous.ullVal.to_string(),
                        VT_BOOL => (inner.Anonymous.boolVal.0 != 0).to_string(),
                        other => format!("vt={}", other.0),
                    }
                }
                Err(e) => format!("err {:08X}", e.code().0),
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    pub fn run() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let out = args
            .first()
            .expect("usage: rate_settings_probe <out.mp4> raw=<frames.nv12> ...")
            .clone();
        let (mut w, mut h, mut fps, mut frames) = (1920_u32, 1080_u32, 60_u32, 600_u64);
        let (mut hardware, mut cbr, mut quality, mut full) = (true, None::<u32>, 80_u32, true);
        let mut raw = None;
        let mut sets: Vec<(String, u32)> = Vec::new();
        let mut qvs = 50_u32;
        let mut gop: Option<u32> = None;
        let mut keep = false;
        for pair in &args[1..] {
            let (key, value) = pair.split_once('=').unwrap_or((pair.as_str(), ""));
            match key {
                "size" => {
                    let (a, b) = value.split_once('x').expect("size=WxH");
                    (w, h) = (a.parse().expect("w"), b.parse().expect("h"));
                }
                "fps" => fps = value.parse().expect("fps"),
                "frames" => frames = value.parse().expect("frames"),
                "encoder" => hardware = value != "sw",
                "cbr" => cbr = Some(value.parse().expect("cbr")),
                "quality" => quality = value.parse().expect("quality"),
                "params" => full = value != "essential",
                "raw" => raw = Some(value.to_owned()),
                "qvs" => qvs = value.parse().expect("qvs"),
                "gop" => gop = Some(value.parse().expect("gop")),
                "keep" => keep = value == "1",
                "set" => {
                    let (name, v) = value.split_once(':').expect("set=name:value");
                    sets.push((name.to_owned(), v.parse().expect("value")));
                }
                other => panic!("unknown key {other}"),
            }
        }
        let frame_bytes = (w * h * 3 / 2) as usize;
        let data = std::fs::read(raw.expect("raw=<frames.nv12>")).expect("raw file");
        let pics: Vec<&[u8]> = data.chunks_exact(frame_bytes).collect();
        let mut order: Vec<usize> = (0..pics.len()).collect();
        order.extend((1..pics.len().saturating_sub(1)).rev());
        let pack = |a: u32, b: u32| (u64::from(a) << 32) | u64::from(b);
        let set_u32 = |t: &IMFAttributes, key: &GUID, value: u32| {
            // SAFETY: a live attribute store and a valid key.
            unsafe { t.SetUINT32(key, value) }.expect("attribute");
        };
        let set_u64 = |t: &IMFAttributes, key: &GUID, value: u64| {
            // SAFETY: as above.
            unsafe { t.SetUINT64(key, value) }.expect("attribute");
        };
        let set_guid = |t: &IMFAttributes, key: &GUID, value: &GUID| {
            // SAFETY: as above.
            unsafe { t.SetGUID(key, value) }.expect("attribute");
        };
        // SAFETY (whole block): Media Foundation calls on live objects created here, on one thread.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_LITE).expect("MFStartup");
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 4).expect("attributes");
            let attrs = attrs.expect("attributes");
            set_u32(
                &attrs,
                &MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
                u32::from(hardware),
            );
            set_guid(
                &attrs,
                &MF_TRANSCODE_CONTAINERTYPE,
                &MFTranscodeContainerType_MPEG4,
            );
            let _ = std::fs::remove_file(&out);
            let writer = MFCreateSinkWriterFromURL(&HSTRING::from(out.as_str()), None, &attrs)
                .expect("writer");
            let colour = |t: &IMFAttributes| {
                set_u32(
                    t,
                    &MF_MT_VIDEO_NOMINAL_RANGE,
                    MFNominalRange_16_235.0 as u32,
                );
                set_u32(t, &MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
                set_u32(t, &MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
                set_u32(t, &MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
            };
            let nominal_bitrate = cbr.unwrap_or_else(|| {
                let pixels = f64::from(w) * f64::from(h);
                (pixels * 0.1 * f64::from(fps).powf(0.75) * 60f64.powf(0.25))
                    .clamp(500_000.0, 400_000_000.0) as u32
            });
            let vout = MFCreateMediaType().expect("type");
            set_guid(&vout, &MF_MT_MAJOR_TYPE, &MFMediaType_Video);
            set_guid(&vout, &MF_MT_SUBTYPE, &MFVideoFormat_H264);
            set_u32(&vout, &MF_MT_AVG_BITRATE, nominal_bitrate);
            set_u32(
                &vout,
                &MF_MT_INTERLACE_MODE,
                MFVideoInterlace_Progressive.0 as u32,
            );
            set_u64(&vout, &MF_MT_FRAME_SIZE, pack(w, h));
            set_u64(&vout, &MF_MT_FRAME_RATE, pack(fps, 1));
            set_u64(&vout, &MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1));
            set_u32(
                &vout,
                &MF_MT_MPEG2_PROFILE,
                eAVEncH264VProfile_High.0 as u32,
            );
            colour(&vout);
            let video = writer.AddStream(&vout).expect("video stream");
            let vin = MFCreateMediaType().expect("type");
            set_guid(&vin, &MF_MT_MAJOR_TYPE, &MFMediaType_Video);
            set_guid(&vin, &MF_MT_SUBTYPE, &MFVideoFormat_NV12);
            set_u32(
                &vin,
                &MF_MT_INTERLACE_MODE,
                MFVideoInterlace_Progressive.0 as u32,
            );
            set_u64(&vin, &MF_MT_FRAME_SIZE, pack(w, h));
            set_u64(&vin, &MF_MT_FRAME_RATE, pack(fps, 1));
            set_u64(&vin, &MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1));
            set_u32(&vin, &MF_MT_DEFAULT_STRIDE, w);
            set_u32(&vin, &MF_MT_ALL_SAMPLES_INDEPENDENT, 1);
            colour(&vin);
            let mut params = None;
            MFCreateAttributes(&mut params, 8).expect("attributes");
            let params = params.expect("attributes");
            match cbr {
                Some(bitrate) => {
                    set_u32(
                        &params,
                        &CODECAPI_AVEncCommonRateControlMode,
                        eAVEncCommonRateControlMode_CBR.0 as u32,
                    );
                    set_u32(&params, &CODECAPI_AVEncCommonMeanBitRate, bitrate);
                    if full {
                        set_u32(&params, &CODECAPI_AVEncCommonBufferSize, bitrate / 16);
                    }
                }
                None => {
                    set_u32(
                        &params,
                        &CODECAPI_AVEncCommonRateControlMode,
                        eAVEncCommonRateControlMode_Quality.0 as u32,
                    );
                    set_u32(&params, &CODECAPI_AVEncCommonQuality, quality);
                }
            }
            set_u32(
                &params,
                &CODECAPI_AVEncMPVGOPSize,
                gop.unwrap_or(fps.min(600)),
            );
            if full {
                set_u32(&params, &CODECAPI_AVEncCommonQualityVsSpeed, qvs);
            }
            writer
                .SetInputMediaType(video, &vin, &params)
                .expect("video input");
            writer.BeginWriting().expect("begin");
            // The encoder the sink writer loaded, and what it says it is set to.
            let ex: IMFSinkWriterEx = writer.cast().expect("sink writer ex");
            let mut codec = None;
            let mut name = String::from("?");
            for index in 0..8 {
                let mut category = GUID::zeroed();
                let mut transform: Option<IMFTransform> = None;
                if ex
                    .GetTransformForStream(video, index, Some(&mut category), &mut transform)
                    .is_err()
                {
                    break;
                }
                if category != MFT_CATEGORY_VIDEO_ENCODER {
                    continue;
                }
                let transform = transform.expect("transform");
                if let Ok(a) = transform.GetAttributes() {
                    let mut buf = [0_u16; 256];
                    let mut len = 0;
                    if a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, Some(&mut len))
                        .is_ok()
                    {
                        name = String::from_utf16_lossy(&buf[..len as usize]);
                    }
                }
                codec = transform.cast::<ICodecAPI>().ok();
                break;
            }
            let codec = codec.expect("the encoder has no ICodecAPI");
            let mut line = format!("{name}: ");
            for key in REPORT {
                line.push_str(&format!("{key}={} ", read(&codec, key)));
            }
            println!("after BeginWriting: {line}");
            for (key, value) in &sets {
                let guid = named(key).expect("known name");
                let mut v = VARIANT::default();
                (*v.Anonymous.Anonymous).vt = VT_UI4;
                (*v.Anonymous.Anonymous).Anonymous.ulVal = *value;
                let result = codec.SetValue(&guid, &v);
                println!("set {key}={value}: {result:?} -> now {}", read(&codec, key));
            }
            let began = Instant::now();
            let frame_start = |i: u64| (i as u128 * 10_000_000 / u128::from(fps)) as i64;
            for index in 0..frames {
                let pic = pics[order[(index as usize) % order.len()]];
                let buffer = MFCreateMemoryBuffer(frame_bytes as u32).expect("buffer");
                let mut ptr = std::ptr::null_mut();
                buffer.Lock(&mut ptr, None, None).expect("lock");
                std::ptr::copy_nonoverlapping(pic.as_ptr(), ptr, frame_bytes);
                buffer.Unlock().expect("unlock");
                buffer.SetCurrentLength(frame_bytes as u32).expect("length");
                let sample = MFCreateSample().expect("sample");
                sample.AddBuffer(&buffer).expect("add");
                sample.SetSampleTime(frame_start(index)).expect("time");
                sample
                    .SetSampleDuration(frame_start(index + 1) - frame_start(index))
                    .expect("dur");
                writer.WriteSample(video, &sample).expect("write");
            }
            writer.Finalize().expect("finalize");
            let secs = began.elapsed().as_secs_f64();
            drop(codec);
            drop(ex);
            drop(writer);
            let bytes = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
            let duration = frames as f64 / f64::from(fps);
            println!(
                "{w}x{h}@{fps} {} {:?}: {frames} frames in {secs:.1} s ({:.0} fps); {bytes} bytes = {:.0} kbit/s (asked {})",
                if hardware { "hw" } else { "sw" },
                cbr.map_or_else(|| format!("quality {quality}"), |b| format!("cbr {b}")),
                frames as f64 / secs,
                bytes as f64 * 8.0 / duration / 1000.0,
                cbr.map_or_else(|| "-".to_owned(), |b| format!("{:.0} kbit/s", f64::from(b) / 1000.0)),
            );
            if !keep {
                let _ = std::fs::remove_file(&out);
            }
            let _ = MFShutdown();
        }
    }
}

fn main() {
    #[cfg(windows)]
    probe::run();
}
