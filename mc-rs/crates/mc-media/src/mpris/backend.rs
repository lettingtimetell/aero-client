//! The Linux backend over the session bus: the connection, choosing and reading the player,
//! the commands and the cover (a local file, or a download by `web_cover`).

use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::web_cover::{is_fetchable, WebCovers};
use super::{
    choose, local_art_path, signal_effect, wanted, Candidate, PlayerState, PATH, PLAYER, PREFIX,
};
use crate::dbus::connection::{self, CallError, Connection, Event};
use crate::dbus::wire::{Message, Value, NO_AUTO_START};
use crate::dbus::{BUS_INTERFACE, BUS_NAME, BUS_PATH, PROPERTIES};
use crate::worker::{Backend, Poll, Reading, Waker};
use crate::{art, MediaCommand, SourceFilter};

/// The longest one call may take: a hung player can only make the state stale.
const CALL_TIMEOUT: Duration = Duration::from_secs(2);

/// How long to wait before trying the session bus again after it was unavailable.
const CONNECT_RETRY: Duration = Duration::from_secs(30);

/// At most this many players' metadata announcements are kept between two polls.
const MAX_ANNOUNCERS: usize = 32;

/// Players appearing and going (the bus's signal), only for player names where the bus can
/// filter on that.
const NAME_RULE: &str = "type='signal',sender='org.freedesktop.DBus',\
    path='/org/freedesktop/DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',\
    arg0namespace='org.mpris.MediaPlayer2'";
/// The same for a bus too old for `arg0namespace`: every name change (filtered here).
const NAME_RULE_ANY: &str = "type='signal',sender='org.freedesktop.DBus',\
    path='/org/freedesktop/DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged'";
/// Any player's property changes.
const PROPERTIES_RULE: &str = "type='signal',path='/org/mpris/MediaPlayer2',\
    interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',\
    arg0='org.mpris.MediaPlayer2.Player'";
/// Any player's seeks (its position does not come with `PropertiesChanged`).
const SEEKED_RULE: &str = "type='signal',path='/org/mpris/MediaPlayer2',\
    interface='org.mpris.MediaPlayer2.Player',member='Seeked'";

/// What the signals said since the last poll, gathered on the reader thread.
#[derive(Debug, Default)]
struct Pending {
    repick: bool,
    /// Unique names of players that announced new metadata.
    announcers: Vec<String>,
    /// More announcers than kept: treat every player as having announced.
    announcers_overflowed: bool,
}

/// Makes a connection whose reader thread reports to the given handler.
pub(crate) type Connector =
    Box<dyn FnMut(Box<dyn FnMut(Event<'_>) + Send>) -> io::Result<Connection> + Send>;

struct Link {
    connection: Connection,
    pending: Arc<Mutex<Pending>>,
}

/// The player followed, and what was last read from it.
struct Followed {
    name: String,
    owner: String,
    filter: SourceFilter,
    state: PlayerState,
    sampled_at: Instant,
    /// The next reading is the first for this player, or its metadata may have changed.
    media_changed: bool,
}

impl Followed {
    fn update(&mut self, state: PlayerState, sampled_at: Instant) {
        if state.art_url != self.state.art_url || state.track_id != self.state.track_id {
            self.media_changed = true;
        }
        self.state = state;
        self.sampled_at = sampled_at;
    }

    fn reading(&mut self) -> Reading {
        let media_changed = std::mem::take(&mut self.media_changed);
        self.state
            .reading(&self.name, self.sampled_at, media_changed)
    }
}

/// The Linux backend. Created on the worker thread, which it never leaves; its connection's
/// reader thread only sets `Pending` and wakes the worker.
pub(crate) struct MprisBackend {
    waker: Waker,
    connector: Connector,
    link: Option<Link>,
    /// When to try the session bus again after a failure.
    retry_at: Option<Instant>,
    warned_unavailable: bool,
    followed: Option<Followed>,
    call_timeout: Duration,
    /// Covers given as web addresses; `None`: such covers are not shown.
    web_covers: Option<WebCovers>,
}

impl MprisBackend {
    /// The backend on this session's bus. It connects on the first poll, so this never
    /// blocks. Covers given as web addresses are downloaded while `web_covers` is set.
    pub(crate) fn new(waker: Waker, web_covers: Arc<AtomicBool>) -> Option<Self> {
        let connector: Connector = Box::new(|on_event| {
            let addresses = connection::session_addresses();
            Connection::open(&addresses, connection::effective_uid(), on_event)
        });
        let covers = WebCovers::https(web_covers, waker.clone());
        Some(Self::with_connector(waker, connector, CALL_TIMEOUT).with_web_covers(covers))
    }

    /// The backend over connections from `connector` (the tests' fake bus), without web covers.
    pub(crate) fn with_connector(
        waker: Waker,
        connector: Connector,
        call_timeout: Duration,
    ) -> Self {
        Self {
            waker,
            connector,
            link: None,
            retry_at: None,
            warned_unavailable: false,
            followed: None,
            call_timeout,
            web_covers: None,
        }
    }

    /// The same backend, showing covers given as web addresses from `covers`.
    pub(crate) fn with_web_covers(mut self, covers: WebCovers) -> Self {
        self.web_covers = Some(covers);
        self
    }

    /// Makes sure there is a live connection. `false` while the bus is unavailable.
    fn connect(&mut self) -> bool {
        if self
            .link
            .as_ref()
            .is_some_and(|link| link.connection.is_alive())
        {
            return true;
        }
        if self.link.take().is_some() {
            // The bus went away (restarted?): start over at once.
            self.followed = None;
        }
        let now = Instant::now();
        if self.retry_at.is_some_and(|at| now < at) {
            return false;
        }
        let pending = Arc::new(Mutex::new(Pending::default()));
        let on_event = event_handler(Arc::clone(&pending), self.waker.clone());
        match (self.connector)(on_event) {
            Ok(mut connection) => {
                subscribe(&mut connection, self.call_timeout);
                tracing::debug!(
                    "connected to the session D-Bus as {}",
                    connection.unique_name()
                );
                self.link = Some(Link {
                    connection,
                    pending,
                });
                self.retry_at = None;
                true
            }
            Err(error) => {
                if self.warned_unavailable {
                    tracing::debug!("the session D-Bus is still unavailable: {error}");
                } else {
                    tracing::warn!("the session D-Bus is unavailable ({error}); retrying");
                    self.warned_unavailable = true;
                }
                self.retry_at = Some(now + CONNECT_RETRY);
                false
            }
        }
    }

    fn take_pending(&self) -> Pending {
        self.link.as_ref().map_or_else(Pending::default, |link| {
            std::mem::take(&mut *link.pending.lock().unwrap_or_else(PoisonError::into_inner))
        })
    }

    /// Forgets the connection when `error` says it is gone.
    fn note(&mut self, error: &CallError) {
        if *error == CallError::Disconnected {
            self.link = None;
            self.followed = None;
        }
    }

    /// Lists the players `filter` keeps, reads each, and returns the one to follow.
    fn pick(
        &mut self,
        filter: SourceFilter,
        previous: Option<&str>,
    ) -> Result<Option<Candidate>, CallError> {
        let timeout = self.call_timeout;
        let link = self.link.as_mut().ok_or(CallError::Disconnected)?;
        let connection = &mut link.connection;
        let mut names = list_names(connection, timeout)?;
        names.retain(|name| wanted(name, filter));
        names.sort();
        let mut candidates: Vec<Candidate> = Vec::new();
        for name in names {
            let owner = match name_owner(connection, &name, timeout) {
                Ok(owner) => owner,
                Err(CallError::Disconnected) => return Err(CallError::Disconnected),
                // Gone since the list was made.
                Err(_) => continue,
            };
            // One player under two names counts once.
            if candidates.iter().any(|candidate| candidate.owner == owner) {
                continue;
            }
            match get_all(connection, &owner, timeout) {
                Ok((state, sampled_at)) => candidates.push(Candidate {
                    name,
                    owner,
                    state,
                    sampled_at,
                }),
                Err(CallError::Disconnected) => return Err(CallError::Disconnected),
                Err(error) => tracing::debug!("the media player {name} did not answer: {error}"),
            }
        }
        Ok(choose(&candidates, previous).map(|index| candidates.swap_remove(index)))
    }

    fn follow(&mut self, candidate: Candidate, filter: SourceFilter) {
        match &mut self.followed {
            Some(followed) if followed.owner == candidate.owner => {
                followed.filter = filter;
                followed.update(candidate.state, candidate.sampled_at);
            }
            _ => {
                tracing::debug!("following the media player {}", candidate.name);
                self.followed = Some(Followed {
                    name: candidate.name,
                    owner: candidate.owner,
                    filter,
                    state: candidate.state,
                    sampled_at: candidate.sampled_at,
                    media_changed: true,
                });
            }
        }
    }

    /// Reads the followed player again. `Ok(false)` when it has nothing to show any more.
    fn read_followed(&mut self) -> Result<bool, CallError> {
        let timeout = self.call_timeout;
        let (Some(link), Some(followed)) = (self.link.as_mut(), self.followed.as_mut()) else {
            return Err(CallError::Disconnected);
        };
        let (state, sampled_at) = get_all(&mut link.connection, &followed.owner, timeout)?;
        let has_media = state.has_media();
        followed.update(state, sampled_at);
        Ok(has_media)
    }
}

impl Backend for MprisBackend {
    fn poll(&mut self, filter: SourceFilter) -> Poll {
        if !self.connect() {
            return Poll::NoPlayer;
        }
        let pending = self.take_pending();
        let mut pick = pending.repick
            || self
                .followed
                .as_ref()
                .is_none_or(|followed| followed.filter != filter);
        if !pick {
            match self.read_followed() {
                Ok(true) => {}
                // Stopped and emptied: another player may have something.
                Ok(false) => pick = true,
                Err(error) => {
                    // The player may have gone: choose afresh next time.
                    tracing::debug!("the media player could not be read: {error}");
                    self.note(&error);
                    self.followed = None;
                    return Poll::Failed;
                }
            }
        }
        if pick {
            let previous = self.followed.as_ref().map(|followed| followed.name.clone());
            match self.pick(filter, previous.as_deref()) {
                Ok(Some(candidate)) => self.follow(candidate, filter),
                Ok(None) => {
                    self.followed = None;
                    return Poll::NoPlayer;
                }
                Err(error) => {
                    tracing::debug!("the media player list could not be read: {error}");
                    self.note(&error);
                    self.followed = None;
                    return Poll::Failed;
                }
            }
        }
        // A download that finished, or downloads switched on or off: a web cover reads anew.
        let covers_changed = self
            .web_covers
            .as_mut()
            .is_some_and(WebCovers::take_changed);
        let Some(followed) = self.followed.as_mut() else {
            return Poll::NoPlayer;
        };
        let web_cover = followed.state.art_url.as_deref().is_some_and(is_fetchable);
        if pending.announcers_overflowed
            || pending.announcers.contains(&followed.owner)
            || (covers_changed && web_cover)
        {
            followed.media_changed = true;
        }
        Poll::Player(followed.reading())
    }

    fn cover(&mut self) -> Option<Vec<u8>> {
        let url = self.followed.as_ref()?.state.art_url.as_deref()?;
        if let Some(path) = local_art_path(url) {
            return read_cover_file(&path);
        }
        if is_fetchable(url) {
            if let Some(covers) = self.web_covers.as_mut() {
                return covers.cover(url);
            }
        }
        let scheme = url.split(':').next().unwrap_or_default();
        tracing::debug!("the cover is not a local file ({scheme}:), so none is shown");
        None
    }

    fn volume(&mut self) -> Option<f32> {
        let volume = self.followed.as_ref()?.state.volume?;
        // Clamped to the widget's range; the cast of a value in 0..=1 is exact enough.
        Some(volume.clamp(0.0, 1.0) as f32)
    }

    fn command(&mut self, command: MediaCommand) -> bool {
        let timeout = self.call_timeout;
        let (Some(link), Some(followed)) = (self.link.as_mut(), self.followed.as_mut()) else {
            return false;
        };
        let connection = &mut link.connection;
        let owner = followed.owner.clone();
        let player_call = |member: &str| {
            let mut call = Message::method_call(&owner, PATH, PLAYER, member, Vec::new());
            call.flags = NO_AUTO_START;
            call
        };
        let result = match command {
            MediaCommand::PlayPause => {
                connection.call(player_call(followed.state.play_pause_method()), timeout)
            }
            MediaCommand::Next => connection.call(player_call("Next"), timeout),
            MediaCommand::Previous => connection.call(player_call("Previous"), timeout),
            MediaCommand::SetVolume(level) => {
                let mut set = Message::method_call(
                    &owner,
                    PATH,
                    PROPERTIES,
                    "Set",
                    vec![
                        Value::Str(PLAYER.to_owned()),
                        Value::Str("Volume".to_owned()),
                        Value::Variant(Box::new(Value::Double(f64::from(level)))),
                    ],
                );
                set.flags = NO_AUTO_START;
                let result = connection.call(set, timeout);
                if result.is_ok() {
                    // What the player made of it (it may clamp or round).
                    followed.state.volume =
                        get_volume(connection, &owner, timeout).or(Some(f64::from(level)));
                }
                result
            }
        };
        match result {
            Ok(_) => true,
            Err(error) => {
                tracing::debug!(?command, "the media command failed: {error}");
                self.note(&error);
                false
            }
        }
    }
}

/// The reader thread's handler: it records what the signals mean and wakes the worker.
fn event_handler(pending: Arc<Mutex<Pending>>, waker: Waker) -> Box<dyn FnMut(Event<'_>) + Send> {
    Box::new(move |event| {
        if let Event::Signal(message) = event {
            let Some(effect) = signal_effect(message) else {
                return;
            };
            let mut pending = pending.lock().unwrap_or_else(PoisonError::into_inner);
            pending.repick |= effect.repick;
            if let Some(announcer) = effect.metadata_from {
                if !pending.announcers.contains(&announcer) {
                    if pending.announcers.len() < MAX_ANNOUNCERS {
                        pending.announcers.push(announcer);
                    } else {
                        pending.announcers_overflowed = true;
                    }
                }
            }
        }
        // A signal, or the connection closed: either way the worker looks soon.
        waker.wake();
    })
}

/// Asks the bus for the signals the source wakes on. Failures only cost promptness: the
/// worker polls anyway.
fn subscribe(connection: &mut Connection, timeout: Duration) {
    for rule in [NAME_RULE, PROPERTIES_RULE, SEEKED_RULE] {
        if let Err(error) = add_match(connection, rule, timeout) {
            tracing::debug!("a D-Bus match rule was refused: {error}");
            if rule == NAME_RULE {
                let _ = add_match(connection, NAME_RULE_ANY, timeout);
            }
        }
    }
}

fn bus_call(member: &str, body: Vec<Value>) -> Message {
    Message::method_call(BUS_NAME, BUS_PATH, BUS_INTERFACE, member, body)
}

fn add_match(connection: &mut Connection, rule: &str, timeout: Duration) -> Result<(), CallError> {
    connection
        .call(
            bus_call("AddMatch", vec![Value::Str(rule.to_owned())]),
            timeout,
        )
        .map(drop)
}

/// The bus names that are players.
fn list_names(connection: &mut Connection, timeout: Duration) -> Result<Vec<String>, CallError> {
    let reply = connection.call(bus_call("ListNames", Vec::new()), timeout)?;
    Ok(reply
        .body
        .first()
        .and_then(Value::as_array)
        .unwrap_or(&[])
        .iter()
        .filter_map(Value::as_str)
        .filter(|name| name.starts_with(PREFIX))
        .map(str::to_owned)
        .collect())
}

fn name_owner(
    connection: &mut Connection,
    name: &str,
    timeout: Duration,
) -> Result<String, CallError> {
    let call = bus_call("GetNameOwner", vec![Value::Str(name.to_owned())]);
    let reply = connection.call(call, timeout)?;
    reply
        .body
        .first()
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| CallError::Refused {
            name: "an empty GetNameOwner reply".to_owned(),
            text: String::new(),
        })
}

fn get_all(
    connection: &mut Connection,
    owner: &str,
    timeout: Duration,
) -> Result<(PlayerState, Instant), CallError> {
    let mut call = Message::method_call(
        owner,
        PATH,
        PROPERTIES,
        "GetAll",
        vec![Value::Str(PLAYER.to_owned())],
    );
    call.flags = NO_AUTO_START;
    let reply = connection.call(call, timeout)?;
    let sampled_at = Instant::now();
    let properties = reply.body.first().ok_or_else(|| CallError::Refused {
        name: "an empty GetAll reply".to_owned(),
        text: String::new(),
    })?;
    Ok((PlayerState::from_properties(properties), sampled_at))
}

fn get_volume(connection: &mut Connection, owner: &str, timeout: Duration) -> Option<f64> {
    let mut call = Message::method_call(
        owner,
        PATH,
        PROPERTIES,
        "Get",
        vec![
            Value::Str(PLAYER.to_owned()),
            Value::Str("Volume".to_owned()),
        ],
    );
    call.flags = NO_AUTO_START;
    let reply = connection.call(call, timeout).ok()?;
    reply
        .body
        .first()
        .and_then(Value::as_f64)
        .filter(|volume| volume.is_finite())
}

/// A cover file's bytes: a regular file of at most [`art::MAX_ENCODED_BYTES`]. It is opened
/// without blocking, so a pipe put where a cover should be cannot hang the worker.
pub(crate) fn read_cover_file(path: &[u8]) -> Option<Vec<u8>> {
    let path = Path::new(OsStr::from_bytes(path));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    let limit = u64::try_from(art::MAX_ENCODED_BYTES).unwrap_or(u64::MAX);
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > limit {
        return None;
    }
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    let fits = !bytes.is_empty() && bytes.len() <= art::MAX_ENCODED_BYTES;
    fits.then_some(bytes)
}
