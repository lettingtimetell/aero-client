//! Covers that a player gives only as a web address (`mpris:artUrl` = `https://...`): downloaded
//! on a thread of their own, with strict limits, and kept in memory for a while.
//!
//! * **Only `https://`** with a host name: no address written as numbers, no `localhost`, no user
//!   name or password in the address, at most [`MAX_URL_LEN`] bytes. Every redirect is checked
//!   the same way, and at most [`MAX_REDIRECTS`] are followed.
//! * **Small and quick:** at most [`MAX_COVER_BYTES`] (whatever length the server announces),
//!   [`CONNECT_TIMEOUT`] to connect and [`FETCH_TIMEOUT`] for the whole download. The body must
//!   start like a PNG or a JPEG.
//! * **Nothing about the player:** no cookies (the HTTP client keeps none), no `Referer`, and a
//!   User-Agent that names only the client and its version.
//! * **One download at a time,** newest first: while one runs, only the latest address asked
//!   for waits. A finished download wakes the worker, which reads the cover again.
//! * **In memory only:** the last [`CACHE_ENTRIES`] covers, at most [`CACHE_BYTES`] in all. An
//!   address that failed is not tried again for [`RETRY_AFTER`].
//! * **An off switch** ([`crate::MediaHub::set_web_covers`]): while it is off nothing is
//!   downloaded and the covers kept are dropped.

use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::art;
use crate::worker::Waker;

/// Longer addresses are not downloaded.
pub(crate) const MAX_URL_LEN: usize = 2048;

/// Larger covers are not downloaded. A player's cover is a few hundred kilobytes at most.
pub(crate) const MAX_COVER_BYTES: usize = 4 << 20;

/// Redirects followed before a download gives up.
pub(crate) const MAX_REDIRECTS: usize = 3;

/// The longest wait for a connection.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest a whole download may take.
pub(crate) const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// Downloaded covers kept, newest last.
const CACHE_ENTRIES: usize = 16;

/// The most bytes the kept covers may take in all.
const CACHE_BYTES: usize = 16 << 20;

/// An address whose download failed is not tried again for this long.
const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);

/// Failed addresses remembered at most.
const MAX_FAILURES_KEPT: usize = 32;

/// Whether `url` may be downloaded: `https://`, a host name (letters, digits and hyphens, at least
/// two labels, the last not all digits, not `localhost`), any port, no user name or password, no
/// spaces or control characters, at most [`MAX_URL_LEN`] bytes.
#[must_use]
pub(crate) fn is_fetchable(url: &str) -> bool {
    if url.len() > MAX_URL_LEN
        || url
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte == b' ' || byte == b'\\')
    {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return false;
    }
    let host = match authority.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => host,
        _ => authority,
    };
    is_host_name(host)
}

/// A DNS name, not an address: IPv6 addresses come in brackets, and the last label of an IPv4
/// address in any of its spellings is all digits.
fn is_host_name(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let well_formed = labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    });
    let last = labels.last().copied().unwrap_or_default();
    well_formed
        && labels.len() >= 2
        && !last.bytes().all(|byte| byte.is_ascii_digit())
        && !last.eq_ignore_ascii_case("localhost")
}

/// The host of an address [`is_fetchable`] accepted, for the log (never the path, which names
/// the picture).
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#', ':']).next().unwrap_or_default()
}

/// One download: the body, or why there is none (for the log, without the address).
pub(crate) type Fetch = Box<dyn FnMut(&str) -> Result<Vec<u8>, String> + Send>;

/// Makes the download function, on the download thread (the real one builds its HTTP client
/// there, so nothing is set up before the first web cover).
pub(crate) type MakeFetch = Box<dyn FnOnce() -> Fetch + Send>;

#[derive(Debug, Default)]
struct State {
    /// The address to download next: the newest one asked for.
    wanted: Option<String>,
    /// The address being downloaded.
    in_flight: Option<String>,
    /// Downloaded covers, the most recently used last.
    cache: VecDeque<(String, Vec<u8>)>,
    cached_bytes: usize,
    /// Addresses whose download failed, and when, oldest first.
    failed: VecDeque<(String, Instant)>,
    /// Bumped by every finished download, successful or not.
    finished: u64,
    /// The owner is gone: the download thread ends.
    stop: bool,
    /// The log has had its line about a download that worked, and about one that failed.
    logged_success: bool,
    logged_failure: bool,
}

impl State {
    fn keep(&mut self, url: String, bytes: Vec<u8>) {
        self.cached_bytes += bytes.len();
        self.cache.push_back((url, bytes));
        while self.cache.len() > CACHE_ENTRIES || self.cached_bytes > CACHE_BYTES {
            let Some((_, dropped)) = self.cache.pop_front() else {
                break;
            };
            self.cached_bytes -= dropped.len();
        }
    }

    fn clear(&mut self) {
        self.wanted = None;
        self.cache.clear();
        self.cached_bytes = 0;
        self.failed.clear();
    }

    fn note_failure(&mut self, url: String, at: Instant) {
        self.failed.push_back((url, at));
        while self.failed.len() > MAX_FAILURES_KEPT {
            self.failed.pop_front();
        }
    }
}

type Shared = Arc<(Mutex<State>, Condvar)>;

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared.0.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The web covers of one media worker. Lives on the worker thread; its download thread starts
/// with the first web cover asked for.
pub(crate) struct WebCovers {
    enabled: Arc<AtomicBool>,
    shared: Shared,
    waker: Waker,
    /// Taken when the download thread starts.
    make_fetch: Option<MakeFetch>,
    seen_enabled: bool,
    seen_finished: u64,
}

impl std::fmt::Debug for WebCovers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebCovers")
            .field("enabled", &self.enabled.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl WebCovers {
    /// Covers downloaded with `make_fetch`'s function while `enabled` is set. A finished
    /// download calls `waker`.
    pub(crate) fn new(enabled: Arc<AtomicBool>, waker: Waker, make_fetch: MakeFetch) -> Self {
        Self {
            seen_enabled: enabled.load(Ordering::Acquire),
            enabled,
            shared: Arc::new((Mutex::new(State::default()), Condvar::new())),
            waker,
            make_fetch: Some(make_fetch),
            seen_finished: 0,
        }
    }

    /// Covers downloaded over HTTPS (see the module's limits).
    #[cfg(target_os = "linux")]
    pub(crate) fn https(enabled: Arc<AtomicBool>, waker: Waker) -> Self {
        Self::new(enabled, waker, Box::new(https::make_fetch))
    }

    /// The cover at `url` if it was downloaded. Otherwise `None`, and the download starts (unless
    /// downloads are off, the address is not one [`is_fetchable`] accepts, or it failed lately).
    pub(crate) fn cover(&mut self, url: &str) -> Option<Vec<u8>> {
        if !self.enabled.load(Ordering::Acquire) || !is_fetchable(url) {
            return None;
        }
        let mut state = lock(&self.shared);
        if let Some(index) = state.cache.iter().position(|(kept, _)| kept == url) {
            let entry = state.cache.remove(index)?;
            let bytes = entry.1.clone();
            state.cache.push_back(entry);
            return Some(bytes);
        }
        if state.in_flight.as_deref() == Some(url) {
            // Already on its way, and the newest wish: nothing else need wait.
            state.wanted = None;
            return None;
        }
        let now = Instant::now();
        while state
            .failed
            .front()
            .is_some_and(|(_, at)| now.saturating_duration_since(*at) >= RETRY_AFTER)
        {
            state.failed.pop_front();
        }
        if state.failed.iter().any(|(failed, _)| failed == url) {
            return None;
        }
        state.wanted = Some(url.to_owned());
        drop(state);
        self.shared.1.notify_all();
        self.start();
        None
    }

    /// Whether a download finished or the switch moved since the last call: the cover may read
    /// differently now. Switching off drops the covers kept.
    pub(crate) fn take_changed(&mut self) -> bool {
        let enabled = self.enabled.load(Ordering::Acquire);
        let mut state = lock(&self.shared);
        if !enabled {
            state.clear();
        }
        let changed = enabled != self.seen_enabled || state.finished != self.seen_finished;
        self.seen_enabled = enabled;
        self.seen_finished = state.finished;
        changed
    }

    fn start(&mut self) {
        let Some(make_fetch) = self.make_fetch.take() else {
            return;
        };
        let shared = Arc::clone(&self.shared);
        let enabled = Arc::clone(&self.enabled);
        let waker = self.waker.clone();
        let spawned = std::thread::Builder::new()
            .name("mc-media-covers".to_owned())
            .spawn(move || {
                // A panic here is contained like the worker's: covers stop, the game goes on.
                #[cfg(target_os = "linux")]
                crate::worker::contain_panics_on_this_thread();
                let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    download_loop(&shared, &enabled, &waker, make_fetch);
                }));
                if outcome.is_err() {
                    tracing::warn!("cover downloads stopped after an internal error");
                }
            });
        if let Err(error) = spawned {
            tracing::warn!("cover downloads could not start: {error}");
        }
    }
}

impl Drop for WebCovers {
    /// Ends the download thread after its current download, without waiting for it.
    fn drop(&mut self) {
        let mut state = lock(&self.shared);
        state.stop = true;
        state.wanted = None;
        drop(state);
        self.shared.1.notify_all();
    }
}

fn download_loop(shared: &Shared, enabled: &AtomicBool, waker: &Waker, make_fetch: MakeFetch) {
    let mut fetch = make_fetch();
    loop {
        let url = {
            let mut state = lock(shared);
            loop {
                if state.stop {
                    return;
                }
                if let Some(url) = state.wanted.take() {
                    state.in_flight = Some(url.clone());
                    break url;
                }
                state = shared.1.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let started = Instant::now();
        let result = fetch(&url).and_then(|bytes| {
            if bytes.len() > MAX_COVER_BYTES {
                Err(format!("over {MAX_COVER_BYTES} bytes"))
            } else if art::is_cover_image(&bytes) {
                Ok(bytes)
            } else {
                Err("not a PNG or JPEG picture".to_owned())
            }
        });
        let mut state = lock(shared);
        state.in_flight = None;
        let host = host_of(&url).to_owned();
        match result {
            Ok(bytes) => {
                let line = format!(
                    "downloaded a cover from {host}: {} KB in {} ms",
                    bytes.len().div_ceil(1024),
                    started.elapsed().as_millis()
                );
                if std::mem::replace(&mut state.logged_success, true) {
                    tracing::debug!("{line}");
                } else {
                    tracing::info!("{line}");
                }
                if enabled.load(Ordering::Acquire) {
                    state.keep(url, bytes);
                }
            }
            Err(reason) => {
                let line = format!("a cover download from {host} failed: {reason}");
                if std::mem::replace(&mut state.logged_failure, true) {
                    tracing::debug!("{line}");
                } else {
                    tracing::info!("{line}");
                }
                state.note_failure(url, Instant::now());
            }
        }
        state.finished = state.finished.wrapping_add(1);
        drop(state);
        waker.wake();
    }
}

/// The download itself: reqwest (with rustls and its bundled roots) on a current-thread runtime
/// of the download thread.
#[cfg(target_os = "linux")]
mod https {
    use std::time::Duration;

    use super::{
        is_fetchable, Fetch, CONNECT_TIMEOUT, FETCH_TIMEOUT, MAX_COVER_BYTES, MAX_REDIRECTS,
    };

    /// The User-Agent: the client's name and version, nothing about the player or the PC.
    pub(super) const USER_AGENT: &str = concat!("Aero-Client/", env!("CARGO_PKG_VERSION"));

    /// Only the formats the cover decoder reads (a server that could send another picks these).
    const ACCEPT: &str = "image/jpeg, image/png";

    /// What one download may do.
    #[derive(Debug, Clone, Copy)]
    pub(super) struct Limits {
        pub(super) connect: Duration,
        pub(super) total: Duration,
        pub(super) max_bytes: usize,
        /// Tests only: plain HTTP to `127.0.0.1` (a local test server) and nothing else.
        loopback_http: bool,
    }

    impl Limits {
        pub(super) const SHIPPED: Limits = Limits {
            connect: CONNECT_TIMEOUT,
            total: FETCH_TIMEOUT,
            max_bytes: MAX_COVER_BYTES,
            loopback_http: false,
        };

        /// Tests only: a local plain-HTTP server, with short timeouts.
        #[cfg(test)]
        pub(super) fn loopback(max_bytes: usize) -> Limits {
            Limits {
                connect: Duration::from_secs(1),
                total: Duration::from_secs(2),
                max_bytes,
                loopback_http: true,
            }
        }

        fn allows(&self, url: &str) -> bool {
            if self.loopback_http {
                url.starts_with("http://127.0.0.1:")
            } else {
                is_fetchable(url)
            }
        }
    }

    pub(super) fn make_fetch() -> Fetch {
        make_fetch_with(Limits::SHIPPED)
    }

    pub(super) fn make_fetch_with(limits: Limits) -> Fetch {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let client = client(limits);
        match (runtime, client) {
            (Ok(runtime), Ok(client)) => {
                Box::new(move |url| runtime.block_on(download(&client, limits, url)))
            }
            (Err(error), _) => {
                let reason = format!("no runtime: {error}");
                Box::new(move |_| Err(reason.clone()))
            }
            (_, Err(error)) => {
                let reason = format!("no HTTP client: {}", error.without_url());
                Box::new(move |_| Err(reason.clone()))
            }
        }
    }

    fn client(limits: Limits) -> reqwest::Result<reqwest::Client> {
        let builder = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(limits.connect)
            .timeout(limits.total)
            .https_only(!limits.loopback_http)
            .referer(false)
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() > MAX_REDIRECTS {
                    attempt.error("too many redirects")
                } else if limits.allows(attempt.url().as_str()) {
                    attempt.follow()
                } else {
                    attempt.error("a redirect to an address that is not allowed")
                }
            }));
        // The local test server is never reached through a proxy.
        let builder = if limits.loopback_http {
            builder.no_proxy()
        } else {
            builder
        };
        builder.build()
    }

    async fn download(
        client: &reqwest::Client,
        limits: Limits,
        url: &str,
    ) -> Result<Vec<u8>, String> {
        if !limits.allows(url) {
            return Err("an address that is not allowed".to_owned());
        }
        let describe = |error: reqwest::Error| error.without_url().to_string();
        let mut response = client
            .get(url)
            .header(reqwest::header::ACCEPT, ACCEPT)
            .send()
            .await
            .map_err(describe)?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("HTTP status {}", status.as_u16()));
        }
        let too_large = || format!("over {} bytes", limits.max_bytes);
        let cap = u64::try_from(limits.max_bytes).unwrap_or(u64::MAX);
        if response.content_length().is_some_and(|length| length > cap) {
            return Err(too_large());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(describe)? {
            if body.len() + chunk.len() > limits.max_bytes {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::Msg;
    use std::sync::mpsc;

    const WAIT: Duration = Duration::from_secs(5);

    fn png(shade: u8) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend([shade; 16]);
        bytes
    }

    /// Web covers over `fetch`, switched on, with the wakes they send.
    fn covers<F>(fetch: F) -> (WebCovers, Arc<AtomicBool>, Waker, mpsc::Receiver<Msg>)
    where
        F: FnMut(&str) -> Result<Vec<u8>, String> + Send + 'static,
    {
        let enabled = Arc::new(AtomicBool::new(true));
        let (waker, wakes) = Waker::detached();
        let make: MakeFetch = Box::new(move || Box::new(fetch));
        let covers = WebCovers::new(Arc::clone(&enabled), waker.clone(), make);
        (covers, enabled, waker, wakes)
    }

    /// Waits for the wake of a finished download, and lets the next one through.
    fn finished(wakes: &mpsc::Receiver<Msg>, waker: &Waker) {
        assert_eq!(
            wakes.recv_timeout(WAIT),
            Ok(Msg::Wake),
            "a download finished"
        );
        waker.rearm();
    }

    /// The addresses a fetch was asked for, in order.
    type Asked = Arc<Mutex<Vec<String>>>;

    /// A fetch that records the addresses asked for and answers with `answer`.
    fn recording(
        answer: impl Fn(&str) -> Result<Vec<u8>, String> + Send + 'static,
    ) -> (Fetch, Asked) {
        let asked = Asked::default();
        let log = Arc::clone(&asked);
        let fetch = move |url: &str| {
            log.lock().unwrap().push(url.to_owned());
            answer(url)
        };
        (Box::new(fetch), asked)
    }

    #[test]
    fn only_https_addresses_with_a_host_name_are_downloaded() {
        for url in [
            "https://covers.example.com/image/ab67",
            "HTTPS://Covers.Example.COM/a.jpg",
            "https://covers.example.com:8443/a.jpg?size=640#top",
            "https://xn--bcher-kva.example/a.png",
            "https://covers.example.com./a.png",
        ] {
            assert!(is_fetchable(url), "{url}");
        }
        let long = format!("https://covers.example.com/{}", "a".repeat(MAX_URL_LEN));
        for url in [
            "http://covers.example.com/a.jpg",
            "file:///tmp/a.png",
            "ftp://covers.example.com/a.jpg",
            "https://",
            "https:///a.png",
            "covers.example.com/a.png",
            "https://localhost/a.png",
            "https://covers.localhost/a.png",
            "https://intranet/a.png",
            "https://127.0.0.1/a.png",
            "https://10.0.0.1:443/a.png",
            "https://0x7f.0.0.1/a.png",
            "https://2130706433/a.png",
            "https://[::1]/a.png",
            "https://name:secret@covers.example.com/a.png",
            "https://covers.example.com@10.0.0.1/a.png",
            "https://covers example.com/a.png",
            "https://covers.example.com/a b.png",
            "https://covers.example.com/a\n.png",
            "https://covers.exa_mple.com/a.png",
            "https://-covers.example.com/a.png",
            "https://covers.example.com:port/a.png",
            "https://covers.example.com\\@evil.example/a.png",
            long.as_str(),
        ] {
            assert!(!is_fetchable(url), "{url}");
        }
        assert_eq!(
            host_of("https://covers.example.com:8443/a/b?c"),
            "covers.example.com"
        );
    }

    #[test]
    fn a_cover_is_downloaded_once_then_served_from_memory() {
        let (fetch, asked) = recording(|_| Ok(png(7)));
        let (mut covers, _enabled, waker, wakes) = covers(fetch);
        let url = "https://covers.example.com/one";
        assert_eq!(covers.cover(url), None, "the download only starts");
        finished(&wakes, &waker);
        assert!(covers.take_changed(), "a finished download is a change");
        assert!(!covers.take_changed(), "once");
        assert_eq!(covers.cover(url), Some(png(7)));
        assert_eq!(covers.cover(url), Some(png(7)));
        assert_eq!(*asked.lock().unwrap(), [url], "downloaded once");
    }

    #[test]
    fn nothing_is_downloaded_while_switched_off_and_switching_off_drops_the_covers() {
        let (fetch, asked) = recording(|_| Ok(png(1)));
        let (mut covers, enabled, waker, wakes) = covers(fetch);
        let url = "https://covers.example.com/one";
        enabled.store(false, Ordering::Release);
        assert!(covers.take_changed(), "switching off is a change");
        assert_eq!(covers.cover(url), None);
        assert_eq!(covers.cover("http://covers.example.com/plain"), None);
        assert!(asked.lock().unwrap().is_empty(), "nothing downloaded");

        enabled.store(true, Ordering::Release);
        assert!(covers.take_changed(), "switching on is a change");
        assert_eq!(covers.cover(url), None);
        finished(&wakes, &waker);
        assert!(covers.take_changed());
        assert_eq!(covers.cover(url), Some(png(1)));

        enabled.store(false, Ordering::Release);
        assert!(covers.take_changed());
        assert_eq!(covers.cover(url), None, "nothing shown while off");
        enabled.store(true, Ordering::Release);
        assert!(covers.take_changed());
        assert_eq!(covers.cover(url), None, "the kept cover was dropped");
        finished(&wakes, &waker);
        assert_eq!(asked.lock().unwrap().len(), 2, "downloaded again");
    }

    #[test]
    fn a_failed_download_or_a_body_that_is_no_picture_is_not_tried_again() {
        let (fetch, asked) = recording(|url| {
            if url.ends_with("/page") {
                Ok(b"<html>not a cover</html>".to_vec())
            } else {
                Err("HTTP status 404".to_owned())
            }
        });
        let (mut covers, _enabled, waker, wakes) = covers(fetch);
        for url in [
            "https://covers.example.com/missing",
            "https://covers.example.com/page",
        ] {
            assert_eq!(covers.cover(url), None);
            finished(&wakes, &waker);
            assert!(covers.take_changed());
            assert_eq!(covers.cover(url), None);
            assert_eq!(covers.cover(url), None);
        }
        assert_eq!(asked.lock().unwrap().len(), 2, "each tried once");
    }

    #[test]
    fn the_newest_address_asked_for_is_downloaded_next() {
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let (started_tx, started) = mpsc::channel::<String>();
        let started_tx = Mutex::new(started_tx);
        let (fetch, asked) = recording(move |url| {
            started_tx.lock().unwrap().send(url.to_owned()).unwrap();
            gate.lock().unwrap().recv_timeout(WAIT).unwrap();
            Ok(png(url.len() as u8))
        });
        let (mut covers, _enabled, waker, wakes) = covers(fetch);
        let [one, two, three] = [
            "https://covers.example.com/1",
            "https://covers.example.com/2",
            "https://covers.example.com/3",
        ];
        assert_eq!(covers.cover(one), None);
        assert_eq!(started.recv_timeout(WAIT).as_deref(), Ok(one));
        // While the first runs, the player moves on twice: only the newest waits.
        assert_eq!(covers.cover(two), None);
        assert_eq!(covers.cover(three), None);
        assert_eq!(covers.cover(one), None, "still on its way");
        assert_eq!(covers.cover(three), None);
        release.send(()).unwrap();
        finished(&wakes, &waker);
        assert_eq!(started.recv_timeout(WAIT).as_deref(), Ok(three));
        release.send(()).unwrap();
        finished(&wakes, &waker);
        assert_eq!(*asked.lock().unwrap(), [one, three]);
        assert!(covers.take_changed());
        assert!(covers.cover(one).is_some());
        assert!(covers.cover(three).is_some());
    }

    #[test]
    fn a_wish_to_return_to_the_cover_on_its_way_cancels_the_one_waiting() {
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let (fetch, asked) = recording(move |_| {
            gate.lock().unwrap().recv_timeout(WAIT).unwrap();
            Ok(png(2))
        });
        let (mut covers, _enabled, waker, wakes) = covers(fetch);
        let [one, two] = [
            "https://covers.example.com/1",
            "https://covers.example.com/2",
        ];
        assert_eq!(covers.cover(one), None);
        // Wait until the first download holds the gate.
        let deadline = Instant::now() + WAIT;
        while lock(&covers.shared).in_flight.is_none() {
            assert!(Instant::now() < deadline, "the download started");
            std::thread::yield_now();
        }
        assert_eq!(covers.cover(two), None);
        assert_eq!(covers.cover(one), None, "back to the first");
        release.send(()).unwrap();
        finished(&wakes, &waker);
        assert!(covers.take_changed());
        assert!(covers.cover(one).is_some());
        assert_eq!(
            *asked.lock().unwrap(),
            [one],
            "the second was never downloaded"
        );
    }

    #[test]
    fn the_covers_kept_are_bounded() {
        let mut state = State::default();
        for index in 0..CACHE_ENTRIES + 3 {
            state.keep(format!("https://covers.example.com/{index}"), png(1));
        }
        assert_eq!(state.cache.len(), CACHE_ENTRIES);
        assert_eq!(
            state.cache.front().map(|(url, _)| url.as_str()),
            Some("https://covers.example.com/3"),
            "the oldest went first"
        );
        let big = vec![0xFF; CACHE_BYTES / 2 + 1];
        state.keep("https://covers.example.com/big1".to_owned(), big.clone());
        state.keep("https://covers.example.com/big2".to_owned(), big);
        assert!(state.cached_bytes <= CACHE_BYTES);
        assert_eq!(state.cache.len(), 1, "only the newest large cover fits");
        assert_eq!(
            state.cached_bytes,
            state
                .cache
                .iter()
                .map(|(_, bytes)| bytes.len())
                .sum::<usize>()
        );
        for index in 0..MAX_FAILURES_KEPT + 5 {
            state.note_failure(
                format!("https://covers.example.com/f{index}"),
                Instant::now(),
            );
        }
        assert_eq!(state.failed.len(), MAX_FAILURES_KEPT);
    }

    #[test]
    fn the_download_thread_ends_with_its_owner() {
        struct Dropped(Arc<AtomicBool>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let ended = Arc::new(AtomicBool::new(false));
        let guard = Dropped(Arc::clone(&ended));
        let (mut covers, _enabled, waker, wakes) = covers(move |_| {
            let _keep = &guard;
            Ok(png(3))
        });
        assert_eq!(covers.cover("https://covers.example.com/1"), None);
        finished(&wakes, &waker);
        assert!(!ended.load(Ordering::Acquire), "the thread waits for more");
        drop(covers);
        let deadline = Instant::now() + WAIT;
        while !ended.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "the download thread ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The real downloads against a local plain-HTTP server (the shipped limits allow HTTPS only).
    #[cfg(target_os = "linux")]
    mod over_http {
        use super::super::https::{make_fetch_with, Limits, USER_AGENT};
        use super::png;
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::thread::JoinHandle;
        use std::time::{Duration, Instant};

        /// What the server does with one connection.
        enum Answer {
            Bytes(Vec<u8>),
            /// Accept and say nothing for this long.
            Silence(Duration),
        }

        /// A server on 127.0.0.1 answering one connection per answer, in order. It returns the
        /// requests it read (lower-cased headers).
        fn serve(answers: Vec<Answer>) -> (String, JoinHandle<Vec<String>>) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let thread = std::thread::spawn(move || {
                let mut requests = Vec::new();
                for answer in answers {
                    let Ok((mut stream, _)) = listener.accept() else {
                        break;
                    };
                    requests.push(read_request(&mut stream));
                    match answer {
                        Answer::Bytes(bytes) => {
                            let _ = stream.write_all(&bytes);
                        }
                        Answer::Silence(time) => std::thread::sleep(time),
                    }
                }
                requests
            });
            (base, thread)
        }

        fn read_request(stream: &mut TcpStream) -> String {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") && request.len() < 16 << 10 {
                match stream.read(&mut byte) {
                    Ok(1) => request.push(byte[0]),
                    _ => break,
                }
            }
            String::from_utf8_lossy(&request).to_ascii_lowercase()
        }

        fn response(status: &str, headers: &[&str], body: &[u8]) -> Answer {
            let mut bytes = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
            for header in headers {
                bytes.push_str(header);
                bytes.push_str("\r\n");
            }
            bytes.push_str("\r\n");
            let mut bytes = bytes.into_bytes();
            bytes.extend_from_slice(body);
            Answer::Bytes(bytes)
        }

        fn ok(body: &[u8]) -> Answer {
            let length = format!("Content-Length: {}", body.len());
            response("200 OK", &["Content-Type: image/png", &length], body)
        }

        fn redirect(to: &str) -> Answer {
            let location = format!("Location: {to}");
            response(
                "302 Found",
                &[
                    "Set-Cookie: session=abc; Path=/",
                    &location,
                    "Content-Length: 0",
                ],
                b"",
            )
        }

        #[test]
        fn a_cover_is_downloaded_without_cookies_or_a_referer() {
            let picture = png(9);
            // The redirect sets a cookie, which must not come back.
            let (base, server) = serve(vec![redirect("/second"), ok(&picture)]);
            let mut fetch = make_fetch_with(Limits::loopback(1024));
            assert_eq!(fetch(&format!("{base}/first")), Ok(picture));
            let requests = server.join().unwrap();
            assert_eq!(requests.len(), 2);
            assert!(requests[1].starts_with("get /second http/1.1\r\n"));
            for request in &requests {
                assert!(!request.contains("\r\ncookie:"), "{request}");
                assert!(!request.contains("\r\nreferer:"), "{request}");
                assert!(!request.contains("\r\nauthorization:"), "{request}");
                let agent = format!("\r\nuser-agent: {}\r\n", USER_AGENT.to_ascii_lowercase());
                assert!(request.contains(&agent), "{request}");
                assert!(request.contains("\r\naccept: image/jpeg, image/png\r\n"));
            }
            assert!(USER_AGENT.starts_with("Aero-Client/"));
        }

        #[test]
        fn errors_and_oversized_bodies_give_no_cover() {
            let (base, server) = serve(vec![
                response("404 Not Found", &["Content-Length: 0"], b""),
                ok(&[0x89; 2048]),
                // No length announced: the cap holds while reading.
                response("200 OK", &[], &[0x89; 2048]),
                ok(&[0x89; 1024]),
            ]);
            let mut fetch = make_fetch_with(Limits::loopback(1024));
            assert_eq!(
                fetch(&format!("{base}/a")),
                Err("HTTP status 404".to_owned())
            );
            assert_eq!(
                fetch(&format!("{base}/b")),
                Err("over 1024 bytes".to_owned())
            );
            assert_eq!(
                fetch(&format!("{base}/c")),
                Err("over 1024 bytes".to_owned())
            );
            assert_eq!(
                fetch(&format!("{base}/d")),
                Ok(vec![0x89; 1024]),
                "the cap itself"
            );
            server.join().unwrap();
        }

        #[test]
        fn redirects_are_few_and_stay_where_they_may() {
            // Three redirects are followed; the fourth is refused.
            let (base, server) = serve(vec![
                redirect("/1"),
                redirect("/2"),
                redirect("/3"),
                redirect("/4"),
            ]);
            let mut fetch = make_fetch_with(Limits::loopback(1024));
            assert!(fetch(&format!("{base}/0")).is_err(), "too many redirects");
            assert_eq!(server.join().unwrap().len(), 4);

            let (base, server) = serve(vec![redirect("http://localhost:9/elsewhere")]);
            assert!(fetch(&format!("{base}/0")).is_err(), "a redirect elsewhere");
            assert_eq!(server.join().unwrap().len(), 1);

            assert!(fetch("http://localhost:9/a.png").is_err(), "never asked");
        }

        #[test]
        fn a_silent_server_is_given_up_on() {
            let (base, server) = serve(vec![Answer::Silence(Duration::from_secs(4))]);
            let mut fetch = make_fetch_with(Limits::loopback(1024));
            let started = Instant::now();
            assert!(fetch(&format!("{base}/slow")).is_err());
            let took = started.elapsed();
            assert!(took < Duration::from_secs(4), "gave up after {took:?}");
            server.join().unwrap();
        }

        #[test]
        fn the_shipped_limits_refuse_plain_http_before_connecting() {
            let mut fetch = make_fetch_with(Limits::SHIPPED);
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/a.png", listener.local_addr().unwrap());
            assert_eq!(
                fetch(&url),
                Err("an address that is not allowed".to_owned())
            );
            listener.set_nonblocking(true).unwrap();
            assert!(listener.accept().is_err(), "no connection was made");
        }
    }
}
