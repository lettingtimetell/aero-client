//! The system's devices, through cpal.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::Thread;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, Sample, SampleFormat, SizedSample, StreamConfig};
use mc_core::panic_scope::contain;

use super::{
    no_audio_requested, ring, unique_names, Backend, DeviceNames, FromDevice, Input, OpenError,
    Opened, Output, Signs, ToDevice, INPUT_RING_SECONDS, OUTPUT_RING_SECONDS,
};
use crate::codec::RATE;

/// The system's devices.
pub(super) struct SystemDevices;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    In,
    Out,
}

/// Whether the audio library speaks ALSA here. There a sound server (PipeWire, PulseAudio) moves
/// programs between devices by itself, and opening a card past it would take the card away from
/// everything else: while one runs, only the default is offered. Without one, ALSA lists every
/// card many times over; only the entries a player would pick are kept.
const ALSA: bool = cfg!(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd"
));

fn sound_server_runs() -> bool {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from);
    std::env::var_os("PULSE_SERVER").is_some_and(|server| !server.is_empty())
        || runtime.is_some_and(|runtime| {
            runtime.join("pipewire-0").exists() || runtime.join("pulse").join("native").exists()
        })
}

/// Whether an ALSA device is one a player would pick: a card's own default, its HDMI or
/// DisplayPort outputs, or its S/PDIF connection.
fn would_pick(pcm: &str) -> bool {
    pcm.split_once(':').is_some_and(|(kind, card)| {
        matches!(kind, "sysdefault" | "hdmi" | "iec958") && card.contains("CARD=")
    })
}

/// Every device to choose from, with its name.
fn listed(way: Way) -> Vec<(String, cpal::Device)> {
    if no_audio_requested() || (ALSA && sound_server_runs()) {
        return Vec::new();
    }
    // A device that goes away while it is asked for its name can upset the system's library.
    contain(|| {
        let host = cpal::default_host();
        let devices: Vec<cpal::Device> = match way {
            Way::In => host.input_devices().map(Iterator::collect),
            Way::Out => host.output_devices().map(Iterator::collect),
        }
        .unwrap_or_default();
        let (names, devices): (Vec<String>, Vec<cpal::Device>) = devices
            .into_iter()
            .filter_map(|device| {
                let name = device.description().ok()?.name().to_owned();
                let id = device.id().ok()?;
                (!ALSA || would_pick(id.id())).then_some((name, device))
            })
            .unzip();
        unique_names(names).into_iter().zip(devices).collect()
    })
    .unwrap_or_default()
}

/// A device that was found, with its name and whether it stands in for the chosen one.
struct Found {
    device: cpal::Device,
    name: String,
    instead: bool,
}

fn find(way: Way, chosen: &str) -> Result<Found, OpenError> {
    if !chosen.is_empty() {
        if let Some((name, device)) = listed(way).into_iter().find(|(name, _)| name == chosen) {
            return Ok(Found {
                device,
                name,
                instead: false,
            });
        }
    }
    let host = cpal::default_host();
    let device = match way {
        Way::In => host.default_input_device(),
        Way::Out => host.default_output_device(),
    }
    .ok_or_else(|| OpenError::Missing("no default device".to_owned()))?;
    let name = device
        .description()
        .map(|description| description.name().to_owned())
        .unwrap_or_default();
    Ok(Found {
        device,
        name,
        instead: !chosen.is_empty(),
    })
}

/// The formats to open a device with, the first that works.
///
/// The last one is the device's own, which always works: the game's sounds play with it too. For
/// a microphone 48 kHz comes before it, because then nothing has to be resampled. Never for an
/// output: on Windows the library says of every output that it can do 48 kHz, and then refuses to
/// open one that is set to anything else.
fn formats(device: &cpal::Device, way: Way) -> Result<Vec<cpal::SupportedStreamConfig>, OpenError> {
    let own = match way {
        Way::In => device.default_input_config(),
        Way::Out => device.default_output_config(),
    }
    .map_err(|error| refused(&error))?;
    if !(4000..=1_000_000).contains(&own.sample_rate()) {
        return Err(OpenError::Missing("a strange sample rate".to_owned()));
    }
    let mut formats = Vec::new();
    if way == Way::In && own.sample_rate() != RATE as u32 {
        let ranges = device.supported_input_configs();
        formats.extend(ranges.into_iter().flatten().find_map(|range| {
            let same =
                range.channels() == own.channels() && range.sample_format() == own.sample_format();
            same.then(|| range.try_with_sample_rate(RATE as u32))?
        }));
    }
    formats.push(own);
    Ok(formats)
}

/// Opens a device with the first of its formats that works.
fn with_first<T>(
    formats: Vec<cpal::SupportedStreamConfig>,
    open: impl Fn(cpal::SupportedStreamConfig) -> Result<T, OpenError>,
) -> Result<T, OpenError> {
    let mut last = OpenError::Missing("no format".to_owned());
    for format in formats {
        match open(format) {
            Ok(opened) => return Ok(opened),
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// Windows' "access is denied" (`E_ACCESSDENIED`) as it stands in an error's text. That is how a
/// microphone answers which the privacy settings keep from programs, and the audio library has
/// no kind of its own for it there.
const ACCESS_DENIED: &str = "-2147024891";

fn refused(error: &cpal::Error) -> OpenError {
    let text = error.to_string();
    if error.kind() == ErrorKind::PermissionDenied || text.contains(ACCESS_DENIED) {
        OpenError::Denied
    } else {
        OpenError::Missing(text)
    }
}

/// What the stream reports while it runs.
fn report(signs: Arc<Signs>, what: &'static str) -> impl FnMut(cpal::Error) + Send + 'static {
    move |error| match error.kind() {
        // The default moved to another device by itself, or one gap in the sound.
        ErrorKind::DeviceChanged | ErrorKind::Xrun | ErrorKind::RealtimeDenied => {}
        _ => {
            if !signs.broken.swap(true, Ordering::Relaxed) {
                tracing::info!("voice chat: the {what} stopped: {error}");
            }
        }
    }
}

fn input_stream<T>(
    device: &cpal::Device,
    settings: StreamConfig,
    mut from: FromDevice,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let signs = Arc::clone(&from.signs);
    device.build_input_stream::<T, _, _>(
        settings,
        move |data, _| from.push(data, f32::from_sample),
        report(signs, "microphone"),
        None,
    )
}

fn output_stream<T>(
    device: &cpal::Device,
    settings: StreamConfig,
    mut to: ToDevice,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let signs = Arc::clone(&to.signs);
    device.build_output_stream::<T, _, _>(
        settings,
        move |data, _| to.pull(data, T::from_sample),
        report(signs, "output"),
        None,
    )
}

/// Calls a function that is generic over the sample with the device's own.
macro_rules! with_sample {
    ($format:expr, $function:ident($($argument:expr),+)) => {
        match $format {
            SampleFormat::F32 => $function::<f32>($($argument),+),
            SampleFormat::F64 => $function::<f64>($($argument),+),
            SampleFormat::I8 => $function::<i8>($($argument),+),
            SampleFormat::I16 => $function::<i16>($($argument),+),
            SampleFormat::I24 => $function::<cpal::I24>($($argument),+),
            SampleFormat::I32 => $function::<i32>($($argument),+),
            SampleFormat::U8 => $function::<u8>($($argument),+),
            SampleFormat::U16 => $function::<u16>($($argument),+),
            SampleFormat::U24 => $function::<cpal::U24>($($argument),+),
            SampleFormat::U32 => $function::<u32>($($argument),+),
            other => return Err(OpenError::Missing(format!("sample format {other}"))),
        }
    };
}

impl Backend for SystemDevices {
    fn names(&self) -> DeviceNames {
        let names = |way| listed(way).into_iter().map(|(name, _)| name).collect();
        DeviceNames {
            inputs: names(Way::In),
            outputs: names(Way::Out),
        }
    }

    fn open_input(&self, name: &str, voice: Thread) -> Result<Opened<Input>, OpenError> {
        if no_audio_requested() {
            return Err(OpenError::Disabled);
        }
        let found = find(Way::In, name)?;
        with_first(formats(&found.device, Way::In)?, |format| {
            let settings = format.config();
            let rate = settings.sample_rate;
            let signs = Arc::new(Signs::default());
            let (samples, end) = ring(INPUT_RING_SECONDS, rate, 1);
            let from = FromDevice {
                ring: samples,
                channels: usize::from(settings.channels),
                signs: Arc::clone(&signs),
                voice: voice.clone(),
            };
            let stream = with_sample!(
                format.sample_format(),
                input_stream(&found.device, settings, from)
            )
            .map_err(|error| refused(&error))?;
            stream.play().map_err(|error| refused(&error))?;
            Ok(Opened {
                end: Input { samples: end, rate },
                signs,
                name: found.name.clone(),
                instead: found.instead,
                stream: Box::new(stream),
            })
        })
    }

    fn open_output(&self, name: &str, voice: Thread) -> Result<Opened<Output>, OpenError> {
        if no_audio_requested() {
            return Err(OpenError::Disabled);
        }
        let found = find(Way::Out, name)?;
        with_first(formats(&found.device, Way::Out)?, |format| {
            let settings = format.config();
            let rate = settings.sample_rate;
            let signs = Arc::new(Signs::default());
            let (end, samples) = ring(OUTPUT_RING_SECONDS, rate, 2);
            let to = ToDevice::new(
                samples,
                usize::from(settings.channels),
                Arc::clone(&signs),
                voice.clone(),
            );
            let stream = with_sample!(
                format.sample_format(),
                output_stream(&found.device, settings, to)
            )
            .map_err(|error| refused(&error))?;
            stream.play().map_err(|error| refused(&error))?;
            Ok(Opened {
                end: Output {
                    samples: end,
                    rate,
                    signs: Arc::clone(&signs),
                },
                signs,
                name: found.name.clone(),
                instead: found.instead,
                stream: Box::new(stream),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_microphone_that_is_blocked_is_not_missing() {
        // As the audio library words what Windows answers.
        let answer = |code: u32| {
            let error = std::io::Error::from_raw_os_error(code as i32);
            let text = format!("Failed to initialize audio client: {error}");
            refused(&cpal::Error::with_message(ErrorKind::BackendError, text))
        };
        assert_eq!(answer(0x8007_0005), OpenError::Denied);
        // The device is gone.
        assert!(matches!(answer(0x8889_0004), OpenError::Missing(_)));
        let blocked = cpal::Error::new(ErrorKind::PermissionDenied);
        assert_eq!(refused(&blocked), OpenError::Denied);
    }

    /// The first format that works is taken, and the last error is told when none does.
    #[test]
    fn a_format_that_is_refused_is_not_the_last_word() {
        let format = |rate| {
            let size = cpal::SupportedBufferSize::Unknown;
            cpal::SupportedStreamConfig::new(2, rate, size, SampleFormat::F32)
        };
        let formats = || vec![format(48_000), format(192_000)];
        let picky = |format: cpal::SupportedStreamConfig| {
            let rate = format.sample_rate();
            (rate == 192_000)
                .then_some(rate)
                .ok_or(OpenError::Missing("refused".to_owned()))
        };
        assert_eq!(with_first(formats(), picky), Ok(192_000));
        let none = with_first::<()>(formats(), |_| Err(OpenError::Denied));
        assert_eq!(none, Err(OpenError::Denied));
        assert!(with_first::<()>(Vec::new(), |_| Ok(())).is_err());
    }

    /// Every output this computer has opens and runs, at whatever rate it is set to. Silent: the
    /// ring stays empty.
    #[test]
    #[ignore = "opens the real outputs"]
    fn every_real_output_opens() {
        let outputs = SystemDevices.names().outputs;
        println!("{} outputs, and the default", outputs.len());
        let mut refused = 0;
        for name in std::iter::once("").chain(outputs.iter().map(String::as_str)) {
            match SystemDevices.open_output(name, std::thread::current()) {
                Ok(opened) => {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    let calls = opened.signs.calls.load(Ordering::Relaxed);
                    println!("{name:?}: {} Hz, {calls} calls in 300 ms", opened.end.rate);
                    assert!(calls > 5, "it does not run");
                }
                Err(error) => {
                    println!("{name:?}: {error:?}");
                    refused += 1;
                }
            }
        }
        assert_eq!(refused, 0);
    }
}
