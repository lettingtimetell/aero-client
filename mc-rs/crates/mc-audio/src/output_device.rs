//! Choosing the output device: System Default, or one device by its name.
//!
//! `soundDevice` in `options.txt` holds the name the system gives the device (empty: System
//! Default, newer vanilla's key and meaning). The engine opens the chosen device when it is there
//! and the system's default device when it is not, and goes back to the chosen one when it
//! returns ([`crate::AudioEngine::set_output_device`]).
//!
//! Listing the devices asks the system: 1-2 ms on Windows, several more the first time. That is
//! never done per frame on the game thread: [`DeviceLister`] lists on a thread of its own when
//! asked (the sound options open; every few seconds while the chosen device is missing) and keeps
//! the last list. Only opening an output looks the device up again where the output is opened.
//!
//! # The names
//!
//! A device is known by its name, as the system's own sound settings show it ("Speakers
//! (...)", "Headphones (...)"). A name met twice in one list gets " (2)", " (3)"... in list order
//! ([`unique_names`]), so every entry can be chosen and saved.
//!
//! On Linux the output library speaks ALSA. Where a sound server runs (PipeWire, PulseAudio: a
//! desktop's usual set-up), the list is empty, System Default alone ([`sound_server_in`]): System
//! Default plays through the server, the desktop's sound settings choose its device (and can
//! move the game to another one while it plays), and a sound card opened directly would be taken
//! from the server and every other program, or refuse to open while the server uses it. Without
//! a server, ALSA lists every card many times over under one name (its own default, `front`,
//! every `surround` layout, `dmix`, `hw`, `plughw`...) plus plug-ins that are no device at all;
//! only the entries a player would pick are kept ([`alsa_pcm_listed`]): each card's own default
//! output, its HDMI or DisplayPort outputs, and its S/PDIF output.

use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use kira::backend::cpal::cpal::traits::{DeviceTrait, HostTrait};
use kira::backend::cpal::{cpal, CpalBackend, CpalBackendSettings};
use kira::backend::mock::MockBackend;
use kira::backend::Backend;

/// What the output plays on, for the sound options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputDeviceState {
    /// System Default is chosen: the output follows the system's default device.
    SystemDefault,
    /// The chosen device plays.
    Chosen,
    /// The chosen device is not there, or it could not be opened: the system's default device
    /// plays until it is back.
    Unavailable,
}

/// The output devices a backend can open, by name.
pub trait OutputDevices: Backend {
    /// The names of the output devices the system has now, in its order, each once
    /// ([`unique_names`]). Asks the system: never call it per frame on the game thread.
    fn output_device_names() -> Vec<String>;

    /// Settings that open the device called `name` (as [`Self::output_device_names`] lists it),
    /// or `None` when no such device is there now. Asks the system, as above.
    fn settings_for_device(name: &str) -> Option<Self::Settings>;

    /// Whether the output lost its device since the last call. The output library then moves
    /// to the system's default device by itself, so a chosen device is no longer the one
    /// playing. Reads (and empties) the backend's queue of stream errors.
    fn lost_device_since_last_look(&mut self) -> bool;
}

impl OutputDevices for CpalBackend {
    fn output_device_names() -> Vec<String> {
        listed_devices()
            .into_iter()
            .map(|(name, _device)| name)
            .collect()
    }

    fn settings_for_device(name: &str) -> Option<CpalBackendSettings> {
        listed_devices()
            .into_iter()
            .find(|(listed, _device)| listed == name)
            .map(|(_name, device)| CpalBackendSettings {
                device: Some(device),
                config: None,
            })
    }

    /// The output library restarts its stream on the default device after these two errors
    /// (`backend/cpal/desktop/stream_manager.rs`, `check_stream`), then queues each error it
    /// handled; nothing else reads that queue.
    fn lost_device_since_last_look(&mut self) -> bool {
        let mut lost = false;
        while let Some(error) = self.pop_error() {
            lost |= matches!(
                error.kind(),
                cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated
            );
        }
        lost
    }
}

impl OutputDevices for MockBackend {
    fn output_device_names() -> Vec<String> {
        Vec::new()
    }

    fn settings_for_device(_name: &str) -> Option<Self::Settings> {
        None
    }

    fn lost_device_since_last_look(&mut self) -> bool {
        false
    }
}

/// Whether the output library speaks ALSA on this system.
const ALSA: bool = cfg!(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd"
));

/// Every output device the system lists that a player would pick, with its name made unique:
/// none on ALSA's systems while a sound server runs (see the module's notes). A panic in the
/// system's audio library while listing (a device leaving at that moment) is contained: the list
/// is then empty, as with no device.
fn listed_devices() -> Vec<(String, cpal::Device)> {
    if ALSA && sound_server_runs() {
        return Vec::new();
    }
    mc_core::panic_scope::contain(|| {
        let host = cpal::default_host();
        let Ok(devices) = host.output_devices() else {
            return Vec::new();
        };
        let named: Vec<(String, cpal::Device)> = devices
            .filter_map(|device| {
                let name = device.description().ok()?.name().to_owned();
                let id = device.id().ok()?;
                listed_on_this_system(id.id()).then_some((name, device))
            })
            .collect();
        let (names, devices): (Vec<String>, Vec<cpal::Device>) = named.into_iter().unzip();
        unique_names(names).into_iter().zip(devices).collect()
    })
    .unwrap_or_default()
}

/// Whether a device the output library lists belongs in the list, by its id: on the systems
/// where it speaks ALSA, only [`alsa_pcm_listed`]'s; elsewhere every output.
fn listed_on_this_system(id: &str) -> bool {
    if ALSA {
        alsa_pcm_listed(id)
    } else {
        true
    }
}

/// Whether a sound server runs for this session ([`sound_server_in`] for the session's runtime
/// folder, `XDG_RUNTIME_DIR`, and `PULSE_SERVER`).
fn sound_server_runs() -> bool {
    sound_server_in(
        std::env::var_os("XDG_RUNTIME_DIR")
            .as_deref()
            .map(Path::new),
        std::env::var_os("PULSE_SERVER").is_some_and(|server| !server.is_empty()),
    )
}

/// Whether a sound server runs: PipeWire's socket (`pipewire-0`) or PulseAudio's (`pulse/native`,
/// also PipeWire's PulseAudio service) is in the session's runtime folder `runtime`, or
/// `PULSE_SERVER` names a server (`pulse_server`).
#[must_use]
pub(crate) fn sound_server_in(runtime: Option<&Path>, pulse_server: bool) -> bool {
    pulse_server
        || runtime.is_some_and(|runtime| {
            runtime.join("pipewire-0").exists() || runtime.join("pulse").join("native").exists()
        })
}

/// Whether an ALSA device (by its PCM name, `kind:ARGS`) is one a player would pick from a list
/// of outputs: each card's own default output (`sysdefault:CARD=...`), its HDMI or DisplayPort
/// outputs (`hdmi:CARD=...,DEV=...`) and its S/PDIF output (`iec958:CARD=...`).
///
/// Left out: `default`, which is System Default; the sound servers (`pipewire`, `pulse`), which
/// are System Default too on a desktop that runs one; the plumbing every card repeats under its
/// own name (`hw`, `plughw`, `front`, each `surround` layout, `dmix`, `dsnoop`, `usbstream`); and
/// plug-ins that are no device (`null`, the rate converters, up- and down-mixers).
#[must_use]
pub(crate) fn alsa_pcm_listed(pcm: &str) -> bool {
    let Some((kind, args)) = pcm.split_once(':') else {
        return false;
    };
    matches!(kind, "sysdefault" | "hdmi" | "iec958") && args.contains("CARD=")
}

/// `names` with every repeat made unique, in order: the second "Speakers" becomes
/// "Speakers (2)", the third "Speakers (3)", skipping a number another device already has as
/// its own name.
#[must_use]
pub(crate) fn unique_names(names: Vec<String>) -> Vec<String> {
    let mut taken: std::collections::HashSet<String> = names.iter().cloned().collect();
    let mut seen = std::collections::HashSet::new();
    names
        .into_iter()
        .map(|name| {
            if seen.insert(name.clone()) {
                return name;
            }
            let unique = (2..)
                .map(|n| format!("{name} ({n})"))
                .find(|candidate| !taken.contains(candidate))
                .expect("an unused number exists");
            taken.insert(unique.clone());
            seen.insert(unique.clone());
            unique
        })
        .collect()
}

/// What lists the devices: the backend's [`OutputDevices::output_device_names`], or a test's
/// own list.
pub(crate) type ListDevices = Box<dyn FnMut() -> Vec<String> + Send>;

/// Lists the output devices on a thread of its own, when asked, and keeps the last list.
///
/// The thread starts at the first [`Self::request`] (an engine whose sound options never open
/// and whose chosen device is never missing starts none), waits for requests, and ends when the
/// lister is dropped, after the list it is making.
pub(crate) struct DeviceLister {
    shared: Arc<ListerShared>,
    /// What lists the devices, until the first request hands it to the thread.
    source: Option<ListDevices>,
    /// Unit tests of the engine: list on the calling thread at each request, so a test knows
    /// which devices each list holds.
    #[cfg(test)]
    inline: bool,
}

struct ListerShared {
    state: Mutex<ListerState>,
    wake: Condvar,
}

#[derive(Default)]
struct ListerState {
    /// A list was asked for and not started yet.
    wanted: bool,
    /// The lister is gone: the thread ends.
    closed: bool,
    /// The last list.
    list: Option<Arc<[String]>>,
    /// Lists made so far; the last one's number.
    lists_made: u64,
}

impl DeviceLister {
    /// A lister that lists with `source`; no thread yet.
    pub(crate) fn new(source: ListDevices) -> Self {
        Self {
            shared: Arc::new(ListerShared {
                state: Mutex::new(ListerState::default()),
                wake: Condvar::new(),
            }),
            source: Some(source),
            #[cfg(test)]
            inline: false,
        }
    }

    /// A lister that lists on the calling thread, at once, at each request.
    #[cfg(test)]
    pub(crate) fn inline(source: ListDevices) -> Self {
        let mut lister = Self::new(source);
        lister.inline = true;
        lister
    }

    /// Ask for a fresh list; returns at once. Requests that come while one waits are one.
    pub(crate) fn request(&mut self) {
        #[cfg(test)]
        if self.inline {
            if let Some(source) = self.source.as_mut() {
                let names = source();
                let mut state = self.lock();
                state.list = Some(names.into());
                state.lists_made += 1;
            }
            return;
        }
        if let Some(source) = self.source.take() {
            let shared = Arc::clone(&self.shared);
            let started = std::thread::Builder::new()
                .name("mc-audio-devices".to_owned())
                .spawn(move || list_on_request(&shared, source));
            if let Err(error) = started {
                tracing::warn!(%error, "could not start listing the audio output devices");
                return;
            }
        }
        let mut state = self.lock();
        state.wanted = true;
        drop(state);
        self.shared.wake.notify_all();
    }

    /// The last list with its number (the first is 1), or `None` before the first is done.
    pub(crate) fn latest(&self) -> Option<(u64, Arc<[String]>)> {
        let state = self.lock();
        state
            .list
            .as_ref()
            .map(|list| (state.lists_made, Arc::clone(list)))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ListerState> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for DeviceLister {
    fn drop(&mut self) {
        self.lock().closed = true;
        self.shared.wake.notify_all();
    }
}

/// The lister's thread: a list for each request until the lister is gone. A panic while
/// listing is contained (`mc_core::panic_scope`): that list is empty and the game goes on.
fn list_on_request(shared: &ListerShared, mut source: ListDevices) {
    let lock = || shared.state.lock().unwrap_or_else(PoisonError::into_inner);
    let mut state = lock();
    loop {
        while !state.wanted && !state.closed {
            state = shared
                .wake
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if state.closed {
            return;
        }
        state.wanted = false;
        drop(state);
        let names = mc_core::panic_scope::contain(&mut source).unwrap_or_default();
        state = lock();
        state.list = Some(names.into());
        state.lists_made += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    }

    /// Waits (at most 10 s) until the lister has made list number `number`.
    fn wait_for(lister: &DeviceLister, number: u64) -> Arc<[String]> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some((made, list)) = lister.latest() {
                if made >= number {
                    return list;
                }
            }
            assert!(Instant::now() < deadline, "list {number} never came");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_repeated_name_gets_a_number_and_every_name_stays_unique() {
        assert_eq!(
            unique_names(names(&["Speakers (Example)", "Headphones (Example)"])),
            names(&["Speakers (Example)", "Headphones (Example)"]),
            "unique names are left alone"
        );
        assert_eq!(
            unique_names(names(&["USB Audio", "Monitor", "USB Audio", "USB Audio"])),
            names(&["USB Audio", "Monitor", "USB Audio (2)", "USB Audio (3)"])
        );
        // A device whose own name is "USB Audio (2)" keeps it; the repeat takes the next number.
        assert_eq!(
            unique_names(names(&["USB Audio", "USB Audio (2)", "USB Audio"])),
            names(&["USB Audio", "USB Audio (2)", "USB Audio (3)"])
        );
        assert!(unique_names(Vec::new()).is_empty());
    }

    /// The ALSA entries of one made-up desktop: a built-in card, a GPU's HDMI ports and a USB
    /// headset, as ALSA's hints and cpal's hardware probe list them. What is left is what a
    /// desktop's sound settings list per card.
    #[test]
    fn alsa_lists_each_cards_outputs_once_and_none_of_its_plumbing() {
        let all = [
            "null",
            "pipewire",
            "pulse",
            "default",
            "lavrate",
            "samplerate",
            "speexrate",
            "upmix",
            "vdownmix",
            "jack",
            "oss",
            "sysdefault:CARD=Example",
            "front:CARD=Example,DEV=0",
            "surround21:CARD=Example,DEV=0",
            "surround40:CARD=Example,DEV=0",
            "surround51:CARD=Example,DEV=0",
            "surround71:CARD=Example,DEV=0",
            "iec958:CARD=Example,DEV=0",
            "dmix:CARD=Example,DEV=0",
            "dsnoop:CARD=Example,DEV=0",
            "usbstream:CARD=Example",
            "hdmi:CARD=GpuAudio,DEV=0",
            "hdmi:CARD=GpuAudio,DEV=1",
            "dmix:CARD=GpuAudio,DEV=3",
            "sysdefault:CARD=Headset",
            "front:CARD=Headset,DEV=0",
            "hw:CARD=Example,DEV=0",
            "plughw:CARD=Example,DEV=0",
            "hw:CARD=0,DEV=0",
            "plughw:CARD=0,DEV=0",
            "sysdefault",
            "hdmi",
        ];
        let listed: Vec<&str> = all.into_iter().filter(|pcm| alsa_pcm_listed(pcm)).collect();
        assert_eq!(
            listed,
            [
                "sysdefault:CARD=Example",
                "iec958:CARD=Example,DEV=0",
                "hdmi:CARD=GpuAudio,DEV=0",
                "hdmi:CARD=GpuAudio,DEV=1",
                "sysdefault:CARD=Headset",
            ]
        );
    }

    /// Off ALSA's systems every output the system lists is kept (Windows lists only working
    /// outputs, one each); on them, only ALSA's chosen few.
    #[test]
    fn only_alsa_systems_filter_the_list() {
        let alsa = ALSA;
        assert!(listed_on_this_system("sysdefault:CARD=Example"));
        assert_eq!(
            listed_on_this_system("{0.0.0.00000000}.{example-endpoint}"),
            !alsa
        );
        assert_eq!(listed_on_this_system("front:CARD=Example,DEV=0"), !alsa);
    }

    /// A sound server shows by its socket in the session's runtime folder, or by `PULSE_SERVER`
    /// (then ALSA's systems list no device: System Default alone).
    #[test]
    fn a_sound_server_shows_by_its_socket_or_by_pulse_server() {
        assert!(
            !sound_server_in(None, false),
            "no runtime folder, no server"
        );
        assert!(sound_server_in(None, true), "PULSE_SERVER names one");
        for socket in [&["pipewire-0"][..], &["pulse", "native"]] {
            let runtime = tempfile::tempdir().expect("tempdir");
            assert!(
                !sound_server_in(Some(runtime.path()), false),
                "an empty runtime folder"
            );
            let path: std::path::PathBuf = socket
                .iter()
                .fold(runtime.path().to_path_buf(), |path, part| path.join(part));
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("folders");
            std::fs::write(&path, b"").expect("a stand-in for the socket");
            assert!(sound_server_in(Some(runtime.path()), false), "{socket:?}");
        }
    }

    #[test]
    fn the_lister_lists_on_request_only_and_keeps_the_last_list() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let mut lister = DeviceLister::new(Box::new(move || {
            let n = counted.fetch_add(1, Ordering::SeqCst) + 1;
            names(&["Speakers (Example)", &format!("Headphones {n}")])
        }));
        assert!(lister.latest().is_none(), "nothing listed before a request");
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "no request, no listing");

        lister.request();
        let first = wait_for(&lister, 1);
        assert_eq!(&*first, ["Speakers (Example)", "Headphones 1"]);
        lister.request();
        let second = wait_for(&lister, 2);
        assert_eq!(&*second, ["Speakers (Example)", "Headphones 2"]);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(calls.load(Ordering::SeqCst), 2, "one list per request");
        assert_eq!(lister.latest().map(|(made, _)| made), Some(2));
    }

    /// A panic in the system's audio library while listing is not the game's crash: the
    /// listing runs contained (the panic hook asks `is_contained`), that list is empty, and the
    /// next request lists again. The thread ends when the lister is dropped.
    #[test]
    fn a_panic_while_listing_is_contained_and_the_thread_ends_with_the_lister() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let alive = Arc::new(());
        let held = Arc::clone(&alive);
        let mut lister = DeviceLister::new(Box::new(move || {
            let _alive = &held;
            assert!(
                mc_core::panic_scope::is_contained(),
                "listing runs inside the panic scope"
            );
            if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("a device left while it was being listed");
            }
            names(&["Speakers (Example)"])
        }));
        lister.request();
        assert!(wait_for(&lister, 1).is_empty(), "the failed list is empty");
        lister.request();
        assert_eq!(&*wait_for(&lister, 2), ["Speakers (Example)"]);

        drop(lister);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Arc::strong_count(&alive) > 1 {
            assert!(Instant::now() < deadline, "the thread outlived its lister");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The real system: listing works where it runs (a machine with no device lists none) and
    /// gives names a player can read, each once. Nothing is opened or played.
    #[test]
    fn the_real_device_list_has_unique_names() {
        let list = <CpalBackend as OutputDevices>::output_device_names();
        let unique: std::collections::HashSet<&String> = list.iter().collect();
        assert_eq!(unique.len(), list.len(), "every name once");
        assert!(list.iter().all(|name| !name.is_empty()));
        if let Some(first) = list.first() {
            assert!(
                <CpalBackend as OutputDevices>::settings_for_device(first).is_some(),
                "a listed name finds its device"
            );
        }
        assert!(<CpalBackend as OutputDevices>::settings_for_device(
            "A device no system has (made up)"
        )
        .is_none());

        // The lister's own thread lists the same (the system's audio library needs its own
        // set-up on each thread that asks it).
        let mut lister = DeviceLister::new(Box::new(
            <CpalBackend as OutputDevices>::output_device_names,
        ));
        lister.request();
        let deadline = Instant::now() + Duration::from_secs(10);
        let listed = loop {
            if let Some((_, listed)) = lister.latest() {
                break listed;
            }
            assert!(
                Instant::now() < deadline,
                "no list from the lister's thread"
            );
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(&listed[..], &list[..]);
    }
}
