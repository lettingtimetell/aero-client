//! The Linux back end of [`super::DesktopCapture`]: PulseAudio's client library, `libpulse.so.0`,
//! loaded when the first capture starts, talking to PulseAudio or to PipeWire's PulseAudio
//! server (pipewire-pulse). Nothing is linked at build time: without the library, or with no
//! sound server running, [`super::DesktopCapture::status`] says why and the recording goes on
//! without desktop audio.
//!
//! Every other program's playback stream is recorded on its own through a *stream monitor*
//! (`pa_stream_set_monitor_stream`, what pavucontrol's per-stream level meters use), which the
//! server delivers already converted to 24 kHz mono; [`streams::wanted`] picks the streams (never
//! the game's own) and [`Mixer`] puts them on one timeline. The server's change events keep the
//! set current: streams that start, end or move to another output are picked up or let go.
//!
//! This back end's `unsafe` code is all here: calls into libpulse through function pointers,
//! with libpulse's own types declared below (their layout is checked against libpulse 17's
//! headers in the tests). One `pa_mainloop` runs on the capture thread, so every callback runs
//! on that thread, inside `pa_mainloop_dispatch`.
#![allow(unsafe_code)]

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use super::streams::{self, Mixer, PlaybackStream, Processes};
use super::{DesktopSource, DesktopStatus, Shared, SAMPLE_RATE};

/// The library, by its soname (the one every distribution ships).
const LIBRARY: &str = "libpulse.so.0";

/// How long connecting may take before it counts as failed.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest wait in one turn of the main loop, so a stop request is seen quickly.
const WAIT_MICROS: c_int = 50_000;
/// Consecutive failed connections before desktop audio counts as unavailable.
const MAX_FAILURES: u32 = 3;
/// A connection that ran this long resets the failure count.
const STABLE: Duration = Duration::from_secs(10);
/// The stream lists are read again this often even without a change event.
const REFRESH: Duration = Duration::from_secs(5);
/// A stream whose monitor failed is not tried again for this long.
const RETRY: Duration = Duration::from_secs(2);
/// The most streams recorded at once.
const MAX_STREAMS: usize = 32;
/// The server hands over about this much at a time: 20 ms of 24 kHz mono 16-bit samples.
const FRAGMENT_BYTES: u32 = SAMPLE_RATE / 50 * 2;

// ---- libpulse's types and constants (values from its headers) --------------------------------
//
// The structs are declared field by field up to the last field read, so that one lands where
// libpulse puts it; fields only there for the layout are never read (hence the `dead_code`
// allowances).

type Ptr = *mut c_void;

const PA_SAMPLE_S16LE: c_int = 3;
const PA_INVALID_INDEX: u32 = u32::MAX;
const PA_CONTEXT_NOAUTOSPAWN: c_int = 0x1;
const PA_CONTEXT_READY: c_int = 4;
const PA_CONTEXT_FAILED: c_int = 5;
const PA_CONTEXT_TERMINATED: c_int = 6;
const PA_STREAM_READY: c_int = 2;
const PA_STREAM_FAILED: c_int = 3;
const PA_STREAM_TERMINATED: c_int = 4;
const PA_STREAM_DONT_MOVE: u32 = 0x0200;
const PA_STREAM_ADJUST_LATENCY: u32 = 0x2000;
const PA_STREAM_DONT_INHIBIT_AUTO_SUSPEND: u32 = 0x8000;
const PA_SUBSCRIPTION_MASK_SINK: u32 = 0x0001;
const PA_SUBSCRIPTION_MASK_SINK_INPUT: u32 = 0x0004;
const PA_SUBSCRIPTION_MASK_SERVER: u32 = 0x0080;
const PA_SUBSCRIPTION_EVENT_FACILITY_MASK: u32 = 0x000F;
const PA_SUBSCRIPTION_EVENT_SINK: u32 = 0;
const PA_SUBSCRIPTION_EVENT_SINK_INPUT: u32 = 2;
const PA_SUBSCRIPTION_EVENT_SERVER: u32 = 7;

/// `pa_sample_spec`.
#[repr(C)]
#[allow(dead_code)]
struct SampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

/// `pa_channel_map`.
#[repr(C)]
#[allow(dead_code)]
struct ChannelMap {
    channels: u8,
    map: [c_int; 32],
}

/// `pa_cvolume`.
#[repr(C)]
#[allow(dead_code)]
struct CVolume {
    channels: u8,
    values: [u32; 32],
}

/// `pa_buffer_attr`.
#[repr(C)]
#[allow(dead_code)]
struct BufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

/// The start of `pa_server_info` (only read through libpulse's pointer, so the rest may be left
/// out).
#[repr(C)]
#[allow(dead_code)]
struct ServerInfo {
    user_name: *const c_char,
    host_name: *const c_char,
    server_version: *const c_char,
    server_name: *const c_char,
    sample_spec: SampleSpec,
    default_sink_name: *const c_char,
}

/// The start of `pa_sink_info`, up to the monitor source's name.
#[repr(C)]
#[allow(dead_code)]
struct SinkInfo {
    name: *const c_char,
    index: u32,
    description: *const c_char,
    sample_spec: SampleSpec,
    channel_map: ChannelMap,
    owner_module: u32,
    volume: CVolume,
    mute: c_int,
    monitor_source: u32,
    monitor_source_name: *const c_char,
}

/// The start of `pa_sink_input_info`, up to `corked`.
#[repr(C)]
#[allow(dead_code)]
struct SinkInputInfo {
    index: u32,
    name: *const c_char,
    owner_module: u32,
    client: u32,
    sink: u32,
    sample_spec: SampleSpec,
    channel_map: ChannelMap,
    volume: CVolume,
    buffer_usec: u64,
    sink_usec: u64,
    resample_method: *const c_char,
    driver: *const c_char,
    mute: c_int,
    proplist: *const c_void,
    corked: c_int,
}

type ServerInfoCb = unsafe extern "C" fn(Ptr, *const ServerInfo, Ptr);
type SinkInfoCb = unsafe extern "C" fn(Ptr, *const SinkInfo, c_int, Ptr);
type SinkInputInfoCb = unsafe extern "C" fn(Ptr, *const SinkInputInfo, c_int, Ptr);
type SubscribeCb = unsafe extern "C" fn(Ptr, u32, u32, Ptr);
type SuccessCb = unsafe extern "C" fn(Ptr, c_int, Ptr);

/// The libpulse functions this back end calls, with the signatures its headers give them.
struct Api {
    mainloop_new: unsafe extern "C" fn() -> Ptr,
    mainloop_free: unsafe extern "C" fn(Ptr),
    mainloop_get_api: unsafe extern "C" fn(Ptr) -> Ptr,
    mainloop_prepare: unsafe extern "C" fn(Ptr, c_int) -> c_int,
    mainloop_poll: unsafe extern "C" fn(Ptr) -> c_int,
    mainloop_dispatch: unsafe extern "C" fn(Ptr) -> c_int,
    context_new: unsafe extern "C" fn(Ptr, *const c_char) -> Ptr,
    context_connect: unsafe extern "C" fn(Ptr, *const c_char, c_int, *const c_void) -> c_int,
    context_disconnect: unsafe extern "C" fn(Ptr),
    context_unref: unsafe extern "C" fn(Ptr),
    context_get_state: unsafe extern "C" fn(Ptr) -> c_int,
    context_errno: unsafe extern "C" fn(Ptr) -> c_int,
    strerror: unsafe extern "C" fn(c_int) -> *const c_char,
    context_get_server_info: unsafe extern "C" fn(Ptr, ServerInfoCb, Ptr) -> Ptr,
    context_get_sink_info_list: unsafe extern "C" fn(Ptr, SinkInfoCb, Ptr) -> Ptr,
    context_get_sink_input_info_list: unsafe extern "C" fn(Ptr, SinkInputInfoCb, Ptr) -> Ptr,
    context_set_subscribe_callback: unsafe extern "C" fn(Ptr, Option<SubscribeCb>, Ptr),
    context_subscribe: unsafe extern "C" fn(Ptr, u32, Option<SuccessCb>, Ptr) -> Ptr,
    operation_unref: unsafe extern "C" fn(Ptr),
    proplist_gets: unsafe extern "C" fn(*const c_void, *const c_char) -> *const c_char,
    stream_new: unsafe extern "C" fn(Ptr, *const c_char, *const SampleSpec, *const c_void) -> Ptr,
    stream_set_monitor_stream: unsafe extern "C" fn(Ptr, u32) -> c_int,
    stream_connect_record:
        unsafe extern "C" fn(Ptr, *const c_char, *const BufferAttr, u32) -> c_int,
    stream_get_state: unsafe extern "C" fn(Ptr) -> c_int,
    stream_peek: unsafe extern "C" fn(Ptr, *mut *const c_void, *mut usize) -> c_int,
    stream_drop: unsafe extern "C" fn(Ptr) -> c_int,
    stream_disconnect: unsafe extern "C" fn(Ptr) -> c_int,
    stream_unref: unsafe extern "C" fn(Ptr),
    /// The function pointers above point into it: never unloaded (it lives in a static).
    _library: libloading::Library,
}

/// One symbol of `library`, as a function pointer of type `T`.
///
/// # Safety
///
/// `T` must be the symbol's real signature.
unsafe fn symbol<T: Copy>(library: &libloading::Library, name: &[u8]) -> Result<T, String> {
    // SAFETY: the caller states that `T` is the symbol's signature.
    unsafe { library.get::<T>(name) }
        .map(|symbol| *symbol)
        .map_err(|e| format!("{LIBRARY} is missing a function: {e}"))
}

impl Api {
    fn load(name: &str) -> Result<Api, String> {
        // SAFETY: loading runs libpulse's initialisers, which have no preconditions. The library
        // is kept for the life of the process (`API` is a static), so the function pointers
        // taken from it stay valid.
        let library = unsafe { libloading::Library::new(name) }.map_err(|e| {
            format!(
                "desktop audio needs {LIBRARY}, the PulseAudio client library that PulseAudio and \
                 PipeWire desktops include, and it could not be loaded: {e}"
            )
        })?;
        // SAFETY (every `symbol` call): each field's type is the signature libpulse's headers
        // give that function.
        unsafe {
            Ok(Api {
                mainloop_new: symbol(&library, b"pa_mainloop_new\0")?,
                mainloop_free: symbol(&library, b"pa_mainloop_free\0")?,
                mainloop_get_api: symbol(&library, b"pa_mainloop_get_api\0")?,
                mainloop_prepare: symbol(&library, b"pa_mainloop_prepare\0")?,
                mainloop_poll: symbol(&library, b"pa_mainloop_poll\0")?,
                mainloop_dispatch: symbol(&library, b"pa_mainloop_dispatch\0")?,
                context_new: symbol(&library, b"pa_context_new\0")?,
                context_connect: symbol(&library, b"pa_context_connect\0")?,
                context_disconnect: symbol(&library, b"pa_context_disconnect\0")?,
                context_unref: symbol(&library, b"pa_context_unref\0")?,
                context_get_state: symbol(&library, b"pa_context_get_state\0")?,
                context_errno: symbol(&library, b"pa_context_errno\0")?,
                strerror: symbol(&library, b"pa_strerror\0")?,
                context_get_server_info: symbol(&library, b"pa_context_get_server_info\0")?,
                context_get_sink_info_list: symbol(&library, b"pa_context_get_sink_info_list\0")?,
                context_get_sink_input_info_list: symbol(
                    &library,
                    b"pa_context_get_sink_input_info_list\0",
                )?,
                context_set_subscribe_callback: symbol(
                    &library,
                    b"pa_context_set_subscribe_callback\0",
                )?,
                context_subscribe: symbol(&library, b"pa_context_subscribe\0")?,
                operation_unref: symbol(&library, b"pa_operation_unref\0")?,
                proplist_gets: symbol(&library, b"pa_proplist_gets\0")?,
                stream_new: symbol(&library, b"pa_stream_new\0")?,
                stream_set_monitor_stream: symbol(&library, b"pa_stream_set_monitor_stream\0")?,
                stream_connect_record: symbol(&library, b"pa_stream_connect_record\0")?,
                stream_get_state: symbol(&library, b"pa_stream_get_state\0")?,
                stream_peek: symbol(&library, b"pa_stream_peek\0")?,
                stream_drop: symbol(&library, b"pa_stream_drop\0")?,
                stream_disconnect: symbol(&library, b"pa_stream_disconnect\0")?,
                stream_unref: symbol(&library, b"pa_stream_unref\0")?,
                _library: library,
            })
        }
    }
}

/// libpulse, loaded once (a failure is remembered too: it will not appear later).
static API: OnceLock<Result<Api, String>> = OnceLock::new();

fn api() -> Result<&'static Api, String> {
    API.get_or_init(|| Api::load(LIBRARY))
        .as_ref()
        .map_err(Clone::clone)
}

/// A C string from libpulse, copied (`None` for a null pointer).
///
/// # Safety
///
/// `text` is null or a valid NUL-terminated string for the duration of the call.
unsafe fn text(text: *const c_char) -> Option<String> {
    // SAFETY: as the caller states.
    (!text.is_null()).then(|| {
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    })
}

// ---- processes -------------------------------------------------------------------------------

/// [`Processes`] from `/proc`.
struct ProcFs;

impl Processes for ProcFs {
    fn parent(&self, pid: u32) -> Option<u32> {
        streams::stat_parent(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
    }

    fn name(&self, pid: u32) -> Option<String> {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        Some(comm.trim_end_matches('\n').to_owned())
    }
}

// ---- the capture thread ----------------------------------------------------------------------

/// The capture thread: connect, record until stopped, and connect again (a few times) when the
/// server goes away. The timeline runs on through it all.
pub(super) fn run(source: DesktopSource, shared: &Arc<Shared>) {
    let api = match api() {
        Ok(api) => api,
        Err(reason) => {
            shared.set_status(DesktopStatus::Unavailable(reason));
            return;
        }
    };
    let mut mixer = Mixer::new(Instant::now());
    let mut failures = 0u32;
    while !shared.stopping() {
        let opened = Instant::now();
        let error = match Session::connect(api, shared) {
            Ok(None) => return,
            Ok(Some(mut session)) => {
                tracing::info!(
                    source = source.label(),
                    server = %session.server,
                    "replay desktop audio capturing"
                );
                shared.set_status(match source {
                    DesktopSource::AllExceptGame => DesktopStatus::Capturing,
                    DesktopSource::Discord => DesktopStatus::WaitingForDiscord,
                });
                let result = session.capture(source, shared, &mut mixer);
                drop(session);
                mixer.clear();
                match result {
                    Ok(()) => return,
                    Err(error) => {
                        if opened.elapsed() >= STABLE {
                            failures = 0;
                        }
                        error
                    }
                }
            }
            Err(error) => error,
        };
        failures += 1;
        tracing::warn!(%error, failures, "replay desktop audio connection failed");
        if failures >= MAX_FAILURES {
            shared.set_status(DesktopStatus::Unavailable(error));
            return;
        }
        let until = Instant::now() + Duration::from_secs(1);
        while !shared.stopping() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
            mixer.emit(Instant::now(), &mut |s| shared.push(s.iter().copied()));
        }
    }
}

/// What libpulse's callbacks report, read by the capture loop between dispatches.
struct Listing {
    api: &'static Api,
    /// `"<name> <version>"` of the server.
    server: Option<String>,
    /// Output devices: `(index, the name of its monitor source)`, from the latest listing.
    sinks: Vec<(u32, String)>,
    /// Playback streams from the latest listing.
    streams: Vec<PlaybackStream>,
    /// List queries of this round still running.
    running: u32,
    /// The round's lists are complete.
    complete: bool,
    /// A list query of this round failed.
    failed: bool,
    /// The server reported a change: list again.
    changed: bool,
    /// A callback panicked (caught: nothing unwinds into C).
    broken: bool,
}

impl Listing {
    fn list_finished(&mut self, failed: bool) {
        self.failed |= failed;
        self.running = self.running.saturating_sub(1);
        if self.running == 0 {
            if self.failed {
                self.changed = true;
            } else {
                self.complete = true;
            }
        }
    }
}

/// Run a callback's body on the listing behind `userdata`; a panic is caught and marks it
/// broken (unwinding into libpulse is not allowed).
fn with_listing(userdata: Ptr, body: impl FnOnce(&mut Listing)) {
    let listing = userdata.cast::<Listing>();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `userdata` is the session's `Listing`, alive until the context is gone;
        // callbacks run only inside `pa_mainloop_dispatch` on the capture thread, while the
        // loop holds no reference to it.
        body(unsafe { &mut *listing });
    }));
    if caught.is_err() {
        // SAFETY: as above; the body's borrow ended with the unwind.
        unsafe { (*listing).broken = true };
    }
}

extern "C" fn on_server(_context: Ptr, info: *const ServerInfo, userdata: Ptr) {
    with_listing(userdata, |listing| {
        // SAFETY: libpulse passes a valid `pa_server_info` (or null) for the call.
        let Some(info) = (unsafe { info.as_ref() }) else {
            listing.server = Some("unknown".into());
            return;
        };
        // SAFETY: the strings belong to `info`, valid for the call.
        let (name, version) = unsafe { (text(info.server_name), text(info.server_version)) };
        listing.server = Some(format!(
            "{} {}",
            name.as_deref().unwrap_or("unknown"),
            version.as_deref().unwrap_or("")
        ));
    });
}

extern "C" fn on_sink(_context: Ptr, info: *const SinkInfo, eol: c_int, userdata: Ptr) {
    with_listing(userdata, |listing| {
        if eol != 0 {
            listing.list_finished(eol < 0);
            return;
        }
        // SAFETY: libpulse passes a valid `pa_sink_info` (or null) for the call.
        let Some(info) = (unsafe { info.as_ref() }) else {
            return;
        };
        // SAFETY: the strings belong to `info`, valid for the call.
        let monitor = unsafe {
            text(info.monitor_source_name).or_else(|| text(info.name).map(|n| n + ".monitor"))
        };
        if let Some(monitor) = monitor {
            listing.sinks.push((info.index, monitor));
        }
    });
}

extern "C" fn on_stream(_context: Ptr, info: *const SinkInputInfo, eol: c_int, userdata: Ptr) {
    with_listing(userdata, |listing| {
        if eol != 0 {
            listing.list_finished(eol < 0);
            return;
        }
        // SAFETY: libpulse passes a valid `pa_sink_input_info` (or null) for the call.
        let Some(info) = (unsafe { info.as_ref() }) else {
            return;
        };
        let api = listing.api;
        let property = |key: &CStr| {
            if info.proplist.is_null() {
                return None;
            }
            // SAFETY: the property list belongs to `info`, valid for the call; the value is a
            // string inside it (or null), copied at once.
            unsafe { text((api.proplist_gets)(info.proplist, key.as_ptr())) }
        };
        listing.streams.push(PlaybackStream {
            index: info.index,
            sink: info.sink,
            has_client: info.client != PA_INVALID_INDEX,
            pid: property(c"application.process.id").and_then(|pid| pid.trim().parse().ok()),
            binary: property(c"application.process.binary"),
            app_name: property(c"application.name"),
        });
    });
}

extern "C" fn on_event(_context: Ptr, event: u32, _index: u32, userdata: Ptr) {
    let facility = event & PA_SUBSCRIPTION_EVENT_FACILITY_MASK;
    if matches!(
        facility,
        PA_SUBSCRIPTION_EVENT_SINK
            | PA_SUBSCRIPTION_EVENT_SINK_INPUT
            | PA_SUBSCRIPTION_EVENT_SERVER
    ) {
        with_listing(userdata, |listing| listing.changed = true);
    }
}

/// A monitor stream recording one playback stream.
struct Monitor {
    stream: Ptr,
    /// The playback stream it records (the mixer's key for it).
    index: u32,
    /// The output it plays on (a stream that moves is let go and recorded again).
    sink: u32,
    /// An odd byte left from the last read.
    carry: Option<u8>,
}

/// One connection to the server: its main loop, context and monitor streams.
struct Session {
    api: &'static Api,
    mainloop: Ptr,
    context: Ptr,
    /// Owned (from `Box::into_raw`), freed in `Drop` after the context; the callbacks' userdata.
    listing: *mut Listing,
    monitors: Vec<Monitor>,
    /// Streams whose monitor failed, and when to try again.
    retry: Vec<(u32, Instant)>,
    last_round: Instant,
    /// `"<name> <version>"` of the server, for the log.
    server: String,
    samples: Vec<i16>,
}

impl Session {
    /// Connect to the server and subscribe to its changes. `Ok(None)`: stopped while connecting.
    fn connect(api: &'static Api, shared: &Shared) -> Result<Option<Session>, String> {
        // SAFETY: a plain constructor; freed by `Session`'s drop.
        let mainloop = unsafe { (api.mainloop_new)() };
        if mainloop.is_null() {
            return Err("desktop audio: libpulse could not start".into());
        }
        // SAFETY: the main loop is valid; the context made on it is freed before it.
        let context = unsafe {
            let mainloop_api = (api.mainloop_get_api)(mainloop);
            (api.context_new)(mainloop_api, c"Aero Client".as_ptr())
        };
        if context.is_null() {
            // SAFETY: nothing else refers to the main loop yet.
            unsafe { (api.mainloop_free)(mainloop) };
            return Err("desktop audio: libpulse could not start".into());
        }
        let listing = Box::into_raw(Box::new(Listing {
            api,
            server: None,
            sinks: Vec::new(),
            streams: Vec::new(),
            running: 0,
            complete: false,
            failed: false,
            changed: false,
            broken: false,
        }));
        let mut session = Session {
            api,
            mainloop,
            context,
            listing,
            monitors: Vec::new(),
            retry: Vec::new(),
            last_round: Instant::now(),
            server: String::new(),
            samples: Vec::new(),
        };
        // SAFETY: a new context; the default server (no autospawn: a sound server is never
        // started for this).
        let started = unsafe {
            (api.context_connect)(
                context,
                std::ptr::null(),
                PA_CONTEXT_NOAUTOSPAWN,
                std::ptr::null(),
            )
        };
        if started < 0 {
            return Err(session.server_error());
        }
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        loop {
            match session.context_state() {
                PA_CONTEXT_READY => break,
                PA_CONTEXT_FAILED | PA_CONTEXT_TERMINATED => return Err(session.server_error()),
                _ => {}
            }
            if shared.stopping() {
                return Ok(None);
            }
            if Instant::now() >= deadline {
                return Err("desktop audio: the sound server did not answer".into());
            }
            session.iterate()?;
        }
        // SAFETY: a ready context; the callbacks get the listing, alive until the context is
        // gone; the operations are released at once (the context keeps them until they finish).
        unsafe {
            (api.context_set_subscribe_callback)(context, Some(on_event), listing.cast());
            let mask = PA_SUBSCRIPTION_MASK_SINK
                | PA_SUBSCRIPTION_MASK_SINK_INPUT
                | PA_SUBSCRIPTION_MASK_SERVER;
            let subscribed = (api.context_subscribe)(context, mask, None, std::ptr::null_mut());
            if subscribed.is_null() {
                return Err(session.server_error());
            }
            (api.operation_unref)(subscribed);
            let info = (api.context_get_server_info)(context, on_server, listing.cast());
            if info.is_null() {
                // No answer will come: don't wait for one.
                (*listing).server = Some("unknown".into());
            } else {
                (api.operation_unref)(info);
            }
        }
        // The server's name for the log (a moment at most).
        while session.listing().server.is_none() && Instant::now() < deadline {
            if shared.stopping() {
                return Ok(None);
            }
            session.iterate()?;
        }
        session.server = session.listing().server.clone().unwrap_or_default();
        Ok(Some(session))
    }

    /// The listing, between dispatches.
    fn listing(&mut self) -> &mut Listing {
        // SAFETY: owned by this session; callbacks only run inside `iterate`, never while this
        // borrow is alive (it ends before the next `iterate`).
        unsafe { &mut *self.listing }
    }

    fn context_state(&self) -> c_int {
        // SAFETY: a valid context.
        unsafe { (self.api.context_get_state)(self.context) }
    }

    /// The context's last error, as libpulse words it.
    fn server_error(&self) -> String {
        // SAFETY: a valid context; `pa_strerror` returns a static string (or null).
        let reason = unsafe { text((self.api.strerror)((self.api.context_errno)(self.context))) };
        format!(
            "desktop audio could not use the sound server (PulseAudio, or PipeWire with \
             pipewire-pulse): {}",
            reason.as_deref().unwrap_or("unknown error")
        )
    }

    /// One turn of the main loop: wait (at most [`WAIT_MICROS`]) for the server, then run the
    /// callbacks.
    fn iterate(&mut self) -> Result<(), String> {
        // SAFETY: the main loop is this thread's; prepare, poll and dispatch in that order as
        // the API requires; no reference to the listing is alive while callbacks run.
        let ok = unsafe {
            (self.api.mainloop_prepare)(self.mainloop, WAIT_MICROS) >= 0
                && (self.api.mainloop_poll)(self.mainloop) >= 0
                && (self.api.mainloop_dispatch)(self.mainloop) >= 0
        };
        if ok {
            Ok(())
        } else {
            Err("desktop audio: the connection to the sound server stopped".into())
        }
    }

    /// Ask for the output devices and playback streams again.
    fn start_round(&mut self) -> Result<(), String> {
        let listing = self.listing();
        listing.sinks.clear();
        listing.streams.clear();
        listing.running = 2;
        listing.complete = false;
        listing.failed = false;
        listing.changed = false;
        let userdata = self.listing.cast::<c_void>();
        // SAFETY: a ready context; the callbacks get the listing, alive until the context is
        // gone; the operations are released at once (the context keeps them until they finish).
        let operations = unsafe {
            [
                (self.api.context_get_sink_info_list)(self.context, on_sink, userdata),
                (self.api.context_get_sink_input_info_list)(self.context, on_stream, userdata),
            ]
        };
        let mut failed = false;
        for operation in operations {
            if operation.is_null() {
                failed = true;
            } else {
                // SAFETY: an operation of ours, released once.
                unsafe { (self.api.operation_unref)(operation) };
            }
        }
        self.last_round = Instant::now();
        if failed {
            return Err(self.server_error());
        }
        Ok(())
    }

    /// Record until stopped (`Ok`) or the connection fails.
    fn capture(
        &mut self,
        source: DesktopSource,
        shared: &Shared,
        mixer: &mut Mixer,
    ) -> Result<(), String> {
        self.start_round()?;
        loop {
            if shared.stopping() {
                return Ok(());
            }
            self.iterate()?;
            if self.context_state() != PA_CONTEXT_READY {
                return Err(self.server_error());
            }
            let now = Instant::now();
            let listing = self.listing();
            if listing.broken {
                return Err("desktop audio stopped after an internal error".into());
            }
            if listing.complete {
                listing.complete = false;
                self.reconcile(source, mixer, now);
                if source == DesktopSource::Discord {
                    shared.set_status(if self.monitors.is_empty() {
                        DesktopStatus::WaitingForDiscord
                    } else {
                        DesktopStatus::Capturing
                    });
                }
            }
            let refresh = now.saturating_duration_since(self.last_round) >= REFRESH;
            let listing = self.listing();
            if listing.running == 0 && (listing.changed || refresh) {
                self.start_round()?;
            }
            self.read(mixer, now);
            mixer.emit(now, &mut |s| shared.push(s.iter().copied()));
        }
    }

    /// Record the wanted streams of the latest listing: let go of the others, open the new ones.
    fn reconcile(&mut self, source: DesktopSource, mixer: &mut Mixer, now: Instant) {
        let own = std::process::id();
        // SAFETY: as in `listing` (shared, and only between dispatches).
        let listing = unsafe { &*self.listing };
        let mut wanted: Vec<(&PlaybackStream, &str)> = listing
            .streams
            .iter()
            .filter(|stream| streams::wanted(stream, source, own, &ProcFs))
            .filter_map(|stream| {
                let (_, monitor) = listing.sinks.iter().find(|(i, _)| *i == stream.sink)?;
                Some((stream, monitor.as_str()))
            })
            .collect();
        wanted.truncate(MAX_STREAMS);
        let mut i = 0;
        while i < self.monitors.len() {
            let monitor = &self.monitors[i];
            let keep = wanted
                .iter()
                .any(|(stream, _)| stream.index == monitor.index && stream.sink == monitor.sink);
            if keep {
                i += 1;
            } else {
                let monitor = self.monitors.swap_remove(i);
                tracing::debug!(
                    stream = monitor.index,
                    "replay desktop audio: stream let go"
                );
                mixer.remove(monitor.index);
                self.close(monitor.stream);
            }
        }
        self.retry.retain(|(_, at)| *at > now);
        for (stream, monitor) in wanted {
            let busy = self.monitors.iter().any(|m| m.index == stream.index)
                || self.retry.iter().any(|(index, _)| *index == stream.index);
            if busy {
                continue;
            }
            match self.open(stream.index, monitor) {
                Ok(handle) => {
                    tracing::info!(
                        stream = stream.index,
                        program = stream
                            .app_name
                            .as_deref()
                            .or(stream.binary.as_deref())
                            .unwrap_or("?"),
                        "replay desktop audio: recording a program's sound"
                    );
                    self.monitors.push(Monitor {
                        stream: handle,
                        index: stream.index,
                        sink: stream.sink,
                        carry: None,
                    });
                }
                Err(error) => {
                    tracing::warn!(stream = stream.index, %error, "replay desktop audio: stream");
                    self.retry.push((stream.index, now + RETRY));
                }
            }
        }
    }

    /// A monitor stream on `monitor` (an output's monitor source) that records only playback
    /// stream `index`, as 24 kHz mono 16-bit samples.
    fn open(&self, index: u32, monitor: &str) -> Result<Ptr, String> {
        let device = CString::new(monitor).map_err(|_| "a device name holds a NUL".to_owned())?;
        let spec = SampleSpec {
            format: PA_SAMPLE_S16LE,
            rate: SAMPLE_RATE,
            channels: 1,
        };
        // SAFETY: a ready context; libpulse copies the name and the format; no channel map
        // (mono's default).
        let stream = unsafe {
            (self.api.stream_new)(
                self.context,
                c"Desktop audio for replays".as_ptr(),
                &spec,
                std::ptr::null(),
            )
        };
        if stream.is_null() {
            return Err(self.server_error());
        }
        let attr = BufferAttr {
            maxlength: u32::MAX,
            tlength: u32::MAX,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: FRAGMENT_BYTES,
        };
        let flags =
            PA_STREAM_DONT_MOVE | PA_STREAM_ADJUST_LATENCY | PA_STREAM_DONT_INHIBIT_AUTO_SUSPEND;
        // SAFETY: a new, unconnected stream of ours; libpulse copies the device name and the
        // buffer attributes.
        let connected = unsafe {
            (self.api.stream_set_monitor_stream)(stream, index) >= 0
                && (self.api.stream_connect_record)(stream, device.as_ptr(), &attr, flags) >= 0
        };
        if !connected {
            let error = self.server_error();
            // SAFETY: the stream is ours and released once.
            unsafe { (self.api.stream_unref)(stream) };
            return Err(error);
        }
        Ok(stream)
    }

    fn close(&self, stream: Ptr) {
        // SAFETY: a stream of ours, disconnected (an error if it already failed: harmless) and
        // released once.
        unsafe {
            (self.api.stream_disconnect)(stream);
            (self.api.stream_unref)(stream);
        }
    }

    /// Hand each monitor's waiting samples to the mixer, everything a stream has in one packet
    /// (so a burst held up by a stall lands where it belongs), and let go of failed monitors.
    fn read(&mut self, mixer: &mut Mixer, now: Instant) {
        let mut i = 0;
        while i < self.monitors.len() {
            let stream = self.monitors[i].stream;
            // SAFETY: a stream of ours.
            let state = unsafe { (self.api.stream_get_state)(stream) };
            if state == PA_STREAM_FAILED || state == PA_STREAM_TERMINATED {
                let monitor = self.monitors.swap_remove(i);
                tracing::debug!(
                    stream = monitor.index,
                    "replay desktop audio: monitor ended"
                );
                mixer.remove(monitor.index);
                self.close(monitor.stream);
                self.retry.push((monitor.index, now + RETRY));
                self.listing().changed = true;
                continue;
            }
            if state != PA_STREAM_READY {
                i += 1;
                continue;
            }
            self.samples.clear();
            loop {
                let mut data: *const c_void = std::ptr::null();
                let mut bytes = 0usize;
                // SAFETY: a ready record stream; the out-pointers are valid locals.
                if unsafe { (self.api.stream_peek)(stream, &mut data, &mut bytes) } < 0 {
                    break;
                }
                if bytes == 0 {
                    break;
                }
                if data.is_null() {
                    // A hole in the stream: that much silence.
                    self.samples.extend(std::iter::repeat_n(0, bytes / 2));
                } else {
                    // SAFETY: libpulse hands out `bytes` readable bytes, valid until
                    // `pa_stream_drop`.
                    let chunk = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), bytes) };
                    streams::le_samples(&mut self.monitors[i].carry, chunk, &mut self.samples);
                }
                // SAFETY: drops exactly the fragment peeked above.
                unsafe { (self.api.stream_drop)(stream) };
            }
            if !self.samples.is_empty() {
                tracing::trace!(
                    stream = self.monitors[i].index,
                    samples = self.samples.len(),
                    "replay desktop audio: read"
                );
            }
            mixer.packet(self.monitors[i].index, now, &self.samples);
            i += 1;
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        for monitor in std::mem::take(&mut self.monitors) {
            self.close(monitor.stream);
        }
        // SAFETY: all ours, released once, streams first, then the context, then the main loop;
        // no callback runs after this (they only run inside `iterate`), so the listing is freed
        // last.
        unsafe {
            (self.api.context_disconnect)(self.context);
            (self.api.context_unref)(self.context);
            (self.api.mainloop_free)(self.mainloop);
            drop(Box::from_raw(self.listing));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    /// The declared types match libpulse 17's headers (offsets printed by a C program built
    /// against them, on x86_64 Linux): a field in the wrong place would read garbage.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn the_declared_types_match_libpulses_layout() {
        assert_eq!(size_of::<SampleSpec>(), 12);
        assert_eq!(offset_of!(SampleSpec, rate), 4);
        assert_eq!(offset_of!(SampleSpec, channels), 8);
        assert_eq!(size_of::<ChannelMap>(), 132);
        assert_eq!(size_of::<CVolume>(), 132);
        assert_eq!(size_of::<BufferAttr>(), 20);
        assert_eq!(offset_of!(BufferAttr, fragsize), 16);
        assert_eq!(offset_of!(ServerInfo, server_version), 16);
        assert_eq!(offset_of!(ServerInfo, server_name), 24);
        assert_eq!(offset_of!(ServerInfo, sample_spec), 32);
        assert_eq!(offset_of!(ServerInfo, default_sink_name), 48);
        assert_eq!(offset_of!(SinkInfo, index), 8);
        assert_eq!(offset_of!(SinkInfo, owner_module), 168);
        assert_eq!(offset_of!(SinkInfo, monitor_source), 308);
        assert_eq!(offset_of!(SinkInfo, monitor_source_name), 312);
        assert_eq!(offset_of!(SinkInputInfo, client), 20);
        assert_eq!(offset_of!(SinkInputInfo, sink), 24);
        assert_eq!(offset_of!(SinkInputInfo, sample_spec), 28);
        assert_eq!(offset_of!(SinkInputInfo, volume), 172);
        assert_eq!(offset_of!(SinkInputInfo, buffer_usec), 304);
        assert_eq!(offset_of!(SinkInputInfo, mute), 336);
        assert_eq!(offset_of!(SinkInputInfo, proplist), 344);
        assert_eq!(offset_of!(SinkInputInfo, corked), 352);
    }

    /// No library: an honest reason, never a crash.
    #[test]
    fn a_missing_library_is_a_reason() {
        let Err(reason) = Api::load("libpulse-that-does-not-exist.so.0") else {
            panic!("loaded a library that does not exist");
        };
        assert!(reason.contains(LIBRARY), "{reason}");
    }

    /// `/proc` gives this process's parent and a name.
    #[test]
    fn proc_knows_this_process() {
        let me = std::process::id();
        assert_eq!(ProcFs.parent(me), Some(std::os::unix::process::parent_id()));
        assert!(ProcFs.name(me).is_some_and(|name| !name.is_empty()));
        assert!(streams::in_tree(me, me, &ProcFs));
        assert!(!streams::in_tree(
            std::os::unix::process::parent_id(),
            me,
            &ProcFs
        ));
    }
}
