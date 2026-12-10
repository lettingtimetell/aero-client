//! The Linux source: media players on the session D-Bus, through the MPRIS interface
//! (`org.mpris.MediaPlayer2.Player`, which Spotify, browsers and most players offer, and which
//! desktops show as their media controls).
//!
//! * **Which player.** Every bus name under `org.mpris.MediaPlayer2.` is a player. The Spotify
//!   filter keeps the names whose player part says "spotify", as on Windows. Among the players
//!   kept, one that plays beats one that is paused, which beats one that is stopped with a track
//!   still loaded (stopped and empty is no player); then Spotify; then the one already followed;
//!   then the name. The choice is made again when a player appears or goes, when one changes its
//!   play state, when the filter changes, and when the followed one cannot be read.
//! * **What is read.** One `GetAll` of the player interface per poll: the play state, the track
//!   (`xesam:title`, `xesam:artist`, `xesam:album`, `mpris:length`), the position, the volume and
//!   the `Can*` flags. Signals (`PropertiesChanged`, `Seeked`, `NameOwnerChanged`) only wake the
//!   worker sooner.
//! * **The cover** is `mpris:artUrl`: a local `file://` URL is read from that file, and an
//!   `https://` address (some players give only that) is downloaded by `web_cover` while the hub
//!   allows it ([`crate::MediaHub::set_web_covers`]). Anything else leaves the widget's
//!   placeholder.
//! * **The volume** is the player's own MPRIS volume.

use std::time::Instant;

use crate::dbus::wire::{Message, Value};
use crate::dbus::{BUS_INTERFACE, BUS_NAME, BUS_PATH, PROPERTIES};
use crate::worker::Reading;
use crate::{apps, SourceFilter};

/// Every player's bus name starts with this.
pub(crate) const PREFIX: &str = "org.mpris.MediaPlayer2.";

/// The object every player serves.
pub(crate) const PATH: &str = "/org/mpris/MediaPlayer2";

/// The player interface.
pub(crate) const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

/// A player's play state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Status {
    Playing,
    Paused,
    Stopped,
    /// Missing or not one of the three the specification names.
    #[default]
    Unknown,
}

impl Status {
    fn parse(text: &str) -> Self {
        match text {
            "Playing" => Status::Playing,
            "Paused" => Status::Paused,
            "Stopped" => Status::Stopped,
            _ => Status::Unknown,
        }
    }

    /// Lower ranks are chosen first.
    fn rank(self) -> u8 {
        match self {
            Status::Playing => 0,
            Status::Paused => 1,
            Status::Stopped | Status::Unknown => 2,
        }
    }

    /// The worker's play state: unknown keeps the last one shown.
    fn playing(self) -> Option<bool> {
        match self {
            Status::Playing => Some(true),
            Status::Paused | Status::Stopped => Some(false),
            Status::Unknown => None,
        }
    }
}

/// What one `GetAll` of a player's interface says.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct PlayerState {
    pub(crate) status: Status,
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) track_id: Option<String>,
    /// `mpris:length`, in microseconds; `None` when missing or not positive.
    pub(crate) length_us: Option<u64>,
    /// `Position`, in microseconds (negative values read as 0).
    pub(crate) position_us: Option<u64>,
    pub(crate) art_url: Option<String>,
    /// `Volume` as the player reports it (it may exceed 1.0); `None` when missing or not finite.
    pub(crate) volume: Option<f64>,
    pub(crate) can_control: bool,
    pub(crate) can_play: bool,
    pub(crate) can_pause: bool,
    pub(crate) can_next: bool,
    pub(crate) can_previous: bool,
}

impl PlayerState {
    /// Reads the `a{sv}` dictionary of a `GetAll` reply. Players disagree on some types
    /// (Spotify sends `mpris:length` unsigned, some send the artist as one string), so every
    /// integer type is accepted for numbers and a string or a list of strings for text.
    pub(crate) fn from_properties(properties: &Value) -> Self {
        let get = |name: &str| properties.dict_get(name);
        let flag = |name: &str| get(name).and_then(Value::as_bool);
        let metadata = get("Metadata");
        let entry = |key: &str| metadata.and_then(|metadata| metadata.dict_get(key));
        let text = |key: &str| entry(key).map(joined_text).unwrap_or_default();
        Self {
            status: get("PlaybackStatus")
                .and_then(Value::as_str)
                .map_or(Status::Unknown, Status::parse),
            title: text("xesam:title"),
            artist: text("xesam:artist"),
            album: text("xesam:album"),
            track_id: entry("mpris:trackid")
                .and_then(Value::as_str)
                .map(str::to_owned),
            length_us: entry("mpris:length")
                .and_then(Value::as_integer)
                .and_then(|length| u64::try_from(length).ok())
                .filter(|&length| length > 0),
            position_us: get("Position")
                .and_then(Value::as_integer)
                .map(|position| u64::try_from(position.max(0)).unwrap_or(u64::MAX)),
            art_url: entry("mpris:artUrl")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .map(str::to_owned),
            volume: get("Volume")
                .and_then(Value::as_f64)
                .filter(|volume| volume.is_finite()),
            // A player that leaves `CanControl` out is taken at its other flags.
            can_control: flag("CanControl").unwrap_or(true),
            can_play: flag("CanPlay").unwrap_or(false),
            can_pause: flag("CanPause").unwrap_or(false),
            can_next: flag("CanGoNext").unwrap_or(false),
            can_previous: flag("CanGoPrevious").unwrap_or(false),
        }
    }

    /// Whether there is anything to show: a track playing or paused, or one still loaded.
    pub(crate) fn has_media(&self) -> bool {
        matches!(self.status, Status::Playing | Status::Paused) || !self.title.is_empty()
    }

    /// The worker's reading of this state, for the player `name`, read at `sampled_at`.
    pub(crate) fn reading(&self, name: &str, sampled_at: Instant, media_changed: bool) -> Reading {
        let duration_ms = self
            .length_us
            .map(|length| length / 1_000)
            .filter(|&length| length > 0);
        let position_ms = self.position_us.map(|position| {
            let position = position / 1_000;
            duration_ms.map_or(position, |duration| position.min(duration))
        });
        Reading {
            source_app: name.to_owned(),
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            playing: self.status.playing(),
            position_ms,
            duration_ms,
            sampled_at,
            can_play_pause: self.can_control && (self.can_play || self.can_pause),
            can_next: self.can_control && self.can_next,
            can_previous: self.can_control && self.can_previous,
            media_changed,
        }
    }

    /// The method that toggles play and pause, like the Windows source: the toggle when the player
    /// can pause (the specification's condition for it), else `Play` when it is not playing.
    pub(crate) fn play_pause_method(&self) -> &'static str {
        if !self.can_pause && self.status != Status::Playing && self.can_play {
            "Play"
        } else {
            "PlayPause"
        }
    }
}

/// A string, or the strings of a list joined with ", ", trimmed.
fn joined_text(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.trim().to_owned();
    }
    value
        .as_array()
        .unwrap_or(&[])
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether the bus name `name` is a player that `filter` keeps.
pub(crate) fn wanted(name: &str, filter: SourceFilter) -> bool {
    let Some(player) = name.strip_prefix(PREFIX) else {
        return false;
    };
    !player.is_empty()
        && match filter {
            SourceFilter::Spotify => apps::is_spotify(player),
            SourceFilter::Any => true,
        }
}

/// A player found on the bus.
#[derive(Debug, Clone)]
pub(crate) struct Candidate {
    /// Its well-known name (`org.mpris.MediaPlayer2.spotify`).
    pub(crate) name: String,
    /// Its connection's unique name (`:1.42`), where calls go.
    pub(crate) owner: String,
    pub(crate) state: PlayerState,
    pub(crate) sampled_at: Instant,
}

/// The candidate to follow (see the module documentation for the order); `previous` is the name
/// of the player followed so far.
pub(crate) fn choose(candidates: &[Candidate], previous: Option<&str>) -> Option<usize> {
    candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| candidate.state.has_media())
        .min_by(|(_, a), (_, b)| {
            let key = |candidate: &Candidate| {
                (
                    candidate.state.status.rank(),
                    !wanted(&candidate.name, SourceFilter::Spotify),
                    Some(candidate.name.as_str()) != previous,
                )
            };
            key(a).cmp(&key(b)).then_with(|| a.name.cmp(&b.name))
        })
        .map(|(index, _)| index)
}

/// What a signal means for the source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Effect {
    /// Choose the player again: one appeared, went, or changed its play state.
    pub(crate) repick: bool,
    /// The unique name of a player that announced new metadata.
    pub(crate) metadata_from: Option<String>,
}

/// The effect of a signal the match rules let through, or `None` for one that changes nothing.
pub(crate) fn signal_effect(message: &Message) -> Option<Effect> {
    if message.is_signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged") {
        let from_bus = message.sender.as_deref() == Some(BUS_NAME);
        let name = message.body.first()?.as_str()?;
        return (from_bus && name.starts_with(PREFIX)).then_some(Effect {
            repick: true,
            metadata_from: None,
        });
    }
    if message.is_signal(PATH, PROPERTIES, "PropertiesChanged") {
        if message.body.first()?.as_str()? != PLAYER {
            return None;
        }
        let changed = message.body.get(1);
        let invalidated = message.body.get(2).and_then(Value::as_array).unwrap_or(&[]);
        let mentions = |property: &str| {
            changed.is_some_and(|changed| changed.dict_get(property).is_some())
                || invalidated
                    .iter()
                    .any(|name| name.as_str() == Some(property))
        };
        return Some(Effect {
            repick: mentions("PlaybackStatus"),
            metadata_from: if mentions("Metadata") {
                message.sender.clone()
            } else {
                None
            },
        });
    }
    message
        .is_signal(PATH, PLAYER, "Seeked")
        .then(Effect::default)
}

/// The local path of a cover URL: a `file:` URL with no host, an empty one or `localhost`,
/// percent-decoded. `None` for anything else (web addresses are `web_cover`'s), for a relative
/// path and for a broken escape.
pub(crate) fn local_art_path(url: &str) -> Option<Vec<u8>> {
    let url = url.trim();
    let (scheme, rest) = url.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("file") {
        return None;
    }
    let path = match rest.strip_prefix("//") {
        Some(authority_and_path) => {
            let slash = authority_and_path.find('/')?;
            let host = &authority_and_path[..slash];
            if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                // A file on another machine.
                return None;
            }
            &authority_and_path[slash..]
        }
        None => rest,
    };
    // A query or fragment is not part of the path.
    let path = path.split(['?', '#']).next().unwrap_or_default();
    if !path.starts_with('/') {
        return None;
    }
    let bytes = percent_decode(path)?;
    (!bytes.contains(&0)).then_some(bytes)
}

fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if byte == b'%' {
            let digits = bytes.get(at + 1..at + 3)?;
            if !digits.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            out.push(u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?);
            at += 3;
        } else {
            out.push(byte);
            at += 1;
        }
    }
    Some(out)
}

#[cfg(target_os = "linux")]
pub(crate) use backend::MprisBackend;

#[cfg(target_os = "linux")]
mod backend;

pub(crate) mod web_cover;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbus::wire::Kind;
    use std::time::Duration;

    fn string(text: &str) -> Value {
        Value::Str(text.to_owned())
    }

    fn variant(value: Value) -> Value {
        Value::Variant(Box::new(value))
    }

    /// An `a{sv}` dictionary.
    pub(crate) fn dict(entries: &[(&str, Value)]) -> Value {
        Value::Array(
            "{sv}".to_owned(),
            entries
                .iter()
                .map(|(key, value)| {
                    Value::DictEntry(Box::new(string(key)), Box::new(variant(value.clone())))
                })
                .collect(),
        )
    }

    /// The player properties of a typical track (Spotify's types: an unsigned length).
    pub(crate) fn properties(status: &str, title: &str, art_url: Option<&str>) -> Value {
        let mut metadata = vec![
            (
                "mpris:trackid",
                Value::ObjectPath(format!("/track/{}", title.len())),
            ),
            ("mpris:length", Value::U64(200_000_000)),
            ("xesam:title", string(title)),
            (
                "xesam:artist",
                Value::Array("s".to_owned(), vec![string("Artist A"), string("Artist B")]),
            ),
            ("xesam:album", string("Album")),
        ];
        if let Some(url) = art_url {
            metadata.push(("mpris:artUrl", string(url)));
        }
        dict(&[
            ("PlaybackStatus", string(status)),
            ("Metadata", dict(&metadata)),
            ("Position", Value::I64(30_500_000)),
            ("Volume", Value::Double(0.6)),
            ("CanGoNext", Value::Bool(true)),
            ("CanGoPrevious", Value::Bool(true)),
            ("CanPlay", Value::Bool(true)),
            ("CanPause", Value::Bool(true)),
            ("CanControl", Value::Bool(true)),
        ])
    }

    #[test]
    fn a_getall_reply_is_read_into_the_player_state() {
        let state =
            PlayerState::from_properties(&properties("Playing", "Song", Some("file:///tmp/a.png")));
        assert_eq!(state.status, Status::Playing);
        assert_eq!(state.title, "Song");
        assert_eq!(state.artist, "Artist A, Artist B");
        assert_eq!(state.album, "Album");
        assert_eq!(state.length_us, Some(200_000_000));
        assert_eq!(state.position_us, Some(30_500_000));
        assert_eq!(state.volume, Some(0.6));
        assert_eq!(state.art_url.as_deref(), Some("file:///tmp/a.png"));
        assert!(state.can_control && state.can_play && state.can_pause);
        assert!(state.can_next && state.can_previous);

        let at = Instant::now();
        let reading = state.reading("org.mpris.MediaPlayer2.spotify", at, true);
        assert_eq!(reading.source_app, "org.mpris.MediaPlayer2.spotify");
        assert_eq!(reading.playing, Some(true));
        assert_eq!(reading.position_ms, Some(30_500));
        assert_eq!(reading.duration_ms, Some(200_000));
        assert_eq!(reading.sampled_at, at);
        assert!(reading.can_play_pause && reading.can_next && reading.can_previous);
        assert!(reading.media_changed);
    }

    #[test]
    fn players_that_bend_the_types_are_read_too() {
        // One artist as a plain string, a signed or double length, a negative position, no
        // `CanControl`, an infinite volume, padding spaces.
        let odd = dict(&[
            ("PlaybackStatus", string("Paused")),
            (
                "Metadata",
                dict(&[
                    ("xesam:title", string("  Spaced  ")),
                    ("xesam:artist", string("Solo")),
                    ("mpris:length", Value::Double(9_000_000.0)),
                    ("mpris:artUrl", string("   ")),
                ]),
            ),
            ("Position", Value::I64(-5)),
            ("Volume", Value::Double(f64::INFINITY)),
            ("CanPlay", Value::Bool(true)),
        ]);
        let state = PlayerState::from_properties(&odd);
        assert_eq!(state.status, Status::Paused);
        assert_eq!(
            (state.title.as_str(), state.artist.as_str()),
            ("Spaced", "Solo")
        );
        assert_eq!(state.length_us, Some(9_000_000));
        assert_eq!(state.position_us, Some(0));
        assert_eq!(state.volume, None);
        assert_eq!(state.art_url, None);
        assert!(
            state.can_control,
            "missing CanControl does not lock the controls"
        );
        assert!(!state.can_pause && !state.can_next);
        let reading = state.reading("org.mpris.MediaPlayer2.x", Instant::now(), false);
        assert_eq!(reading.playing, Some(false));
        assert!(reading.can_play_pause && !reading.can_next);

        // Signed length (most players), position past the end (clamped), no control at all.
        let signed = dict(&[
            ("PlaybackStatus", string("Playing")),
            ("Metadata", dict(&[("mpris:length", Value::I64(1_000_000))])),
            ("Position", Value::U64(5_000_000)),
            ("CanControl", Value::Bool(false)),
            ("CanGoNext", Value::Bool(true)),
            ("CanPause", Value::Bool(true)),
        ]);
        let state = PlayerState::from_properties(&signed);
        let reading = state.reading("org.mpris.MediaPlayer2.x", Instant::now(), false);
        assert_eq!(
            (reading.position_ms, reading.duration_ms),
            (Some(1_000), Some(1_000))
        );
        assert!(
            !reading.can_next && !reading.can_play_pause,
            "CanControl false"
        );

        // Nothing at all: unknown state, nothing to show.
        let empty = PlayerState::from_properties(&dict(&[]));
        assert_eq!(empty.status, Status::Unknown);
        assert!(!empty.has_media());
        let reading = empty.reading("org.mpris.MediaPlayer2.x", Instant::now(), false);
        assert_eq!(reading.playing, None, "unknown keeps the last state shown");
        assert_eq!((reading.position_ms, reading.duration_ms), (None, None));
        // Not a dictionary at all: read as an empty one.
        assert_eq!(PlayerState::from_properties(&string("x")), empty);
    }

    #[test]
    fn stopped_and_empty_is_nothing_to_show() {
        let state = |status: &str, title: &str| {
            PlayerState::from_properties(&properties(status, title, None))
        };
        assert!(state("Playing", "").has_media());
        assert!(state("Paused", "").has_media());
        assert!(state("Stopped", "Kept").has_media(), "a track still loaded");
        assert!(!state("Stopped", "").has_media());
        assert!(!state("Weird", "").has_media());
    }

    #[test]
    fn play_pause_uses_the_toggle_unless_only_play_is_offered() {
        let mut state = PlayerState::from_properties(&properties("Paused", "x", None));
        assert_eq!(state.play_pause_method(), "PlayPause");
        state.can_pause = false;
        assert_eq!(state.play_pause_method(), "Play", "paused, can only play");
        state.status = Status::Playing;
        assert_eq!(
            state.play_pause_method(),
            "PlayPause",
            "playing: nothing better"
        );
        state.can_play = false;
        state.status = Status::Stopped;
        assert_eq!(state.play_pause_method(), "PlayPause");
    }

    #[test]
    fn the_filter_keeps_player_names_as_the_windows_filter_keeps_app_ids() {
        let spotify = "org.mpris.MediaPlayer2.spotify";
        assert!(wanted(spotify, SourceFilter::Spotify));
        assert!(wanted(spotify, SourceFilter::Any));
        assert!(wanted(
            "org.mpris.MediaPlayer2.spotifyd.instance42",
            SourceFilter::Spotify
        ));
        let firefox = "org.mpris.MediaPlayer2.firefox.instance_1_23";
        assert!(
            !wanted(firefox, SourceFilter::Spotify),
            "the web player in a browser"
        );
        assert!(wanted(firefox, SourceFilter::Any));
        assert!(!wanted("org.mpris.MediaPlayer2.", SourceFilter::Any));
        assert!(!wanted("org.freedesktop.DBus", SourceFilter::Any));
        assert!(!wanted(":1.42", SourceFilter::Any));
        assert!(!wanted("org.example.spotify", SourceFilter::Spotify));
    }

    fn candidate(name: &str, status: &str, title: &str) -> Candidate {
        Candidate {
            name: format!("{PREFIX}{name}"),
            owner: format!(":1.{}", name.len()),
            state: PlayerState::from_properties(&properties(status, title, None)),
            sampled_at: Instant::now(),
        }
    }

    fn chosen(candidates: &[Candidate], previous: Option<&str>) -> Option<String> {
        choose(candidates, previous)
            .map(|index| candidates[index].name.trim_start_matches(PREFIX).to_owned())
    }

    #[test]
    fn playing_beats_paused_then_spotify_then_the_one_followed_then_the_name() {
        let paused_spotify = candidate("spotify", "Paused", "A");
        let playing_firefox = candidate("firefox.instance_1", "Playing", "B");
        let playing_video = candidate("video", "Playing", "C");
        let playing_spotify = candidate("spotify", "Playing", "A");
        let stopped_empty = candidate("aaa", "Stopped", "");
        let stopped_loaded = candidate("bbb", "Stopped", "Kept");

        assert_eq!(
            chosen(&[paused_spotify.clone(), playing_firefox.clone()], None).as_deref(),
            Some("firefox.instance_1")
        );
        assert_eq!(
            chosen(&[playing_firefox.clone(), playing_spotify.clone()], None).as_deref(),
            Some("spotify"),
            "both play: Spotify"
        );
        assert_eq!(
            chosen(&[playing_video.clone(), playing_firefox.clone()], None).as_deref(),
            Some("firefox.instance_1"),
            "by name"
        );
        let video_name = format!("{PREFIX}video");
        assert_eq!(
            chosen(
                &[playing_video.clone(), playing_firefox.clone()],
                Some(&video_name)
            )
            .as_deref(),
            Some("video"),
            "the one followed stays"
        );
        assert_eq!(
            chosen(&[stopped_empty.clone(), stopped_loaded.clone()], None).as_deref(),
            Some("bbb"),
            "stopped and empty is never chosen"
        );
        assert_eq!(chosen(&[stopped_empty], None), None);
        assert_eq!(chosen(&[], None), None);
    }

    fn signal_from(
        sender: &str,
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<Value>,
    ) -> Message {
        let mut message = Message::signal(path, interface, member, body);
        message.sender = Some(sender.to_owned());
        message
    }

    #[test]
    fn signals_say_when_to_choose_again_and_whose_metadata_changed() {
        let appeared = signal_from(
            BUS_NAME,
            BUS_PATH,
            BUS_INTERFACE,
            "NameOwnerChanged",
            vec![
                string("org.mpris.MediaPlayer2.video"),
                string(""),
                string(":1.9"),
            ],
        );
        assert_eq!(
            signal_effect(&appeared),
            Some(Effect {
                repick: true,
                metadata_from: None
            })
        );
        let other_name = signal_from(
            BUS_NAME,
            BUS_PATH,
            BUS_INTERFACE,
            "NameOwnerChanged",
            vec![string(":1.77"), string(""), string(":1.77")],
        );
        assert_eq!(signal_effect(&other_name), None, "not a player");
        let mut faked = appeared.clone();
        faked.sender = Some(":1.5".to_owned());
        assert_eq!(signal_effect(&faked), None, "only the bus speaks for names");

        let status = signal_from(
            ":1.9",
            PATH,
            PROPERTIES,
            "PropertiesChanged",
            vec![
                string(PLAYER),
                dict(&[("PlaybackStatus", string("Playing"))]),
                Value::Array("s".to_owned(), Vec::new()),
            ],
        );
        assert_eq!(
            signal_effect(&status),
            Some(Effect {
                repick: true,
                metadata_from: None
            })
        );
        let metadata = signal_from(
            ":1.9",
            PATH,
            PROPERTIES,
            "PropertiesChanged",
            vec![
                string(PLAYER),
                dict(&[]),
                Value::Array("s".to_owned(), vec![string("Metadata")]),
            ],
        );
        assert_eq!(
            signal_effect(&metadata),
            Some(Effect {
                repick: false,
                metadata_from: Some(":1.9".to_owned())
            }),
            "an invalidated property counts"
        );
        let volume = signal_from(
            ":1.9",
            PATH,
            PROPERTIES,
            "PropertiesChanged",
            vec![
                string(PLAYER),
                dict(&[("Volume", Value::Double(0.1))]),
                Value::Array("s".to_owned(), Vec::new()),
            ],
        );
        assert_eq!(
            signal_effect(&volume),
            Some(Effect::default()),
            "wakes, nothing more"
        );
        let root = signal_from(
            ":1.9",
            PATH,
            PROPERTIES,
            "PropertiesChanged",
            vec![
                string("org.mpris.MediaPlayer2"),
                dict(&[]),
                Value::Array("s".to_owned(), Vec::new()),
            ],
        );
        assert_eq!(signal_effect(&root), None, "another interface");
        let seeked = signal_from(":1.9", PATH, PLAYER, "Seeked", vec![Value::I64(5)]);
        assert_eq!(signal_effect(&seeked), Some(Effect::default()));
        let unrelated = signal_from(":1.9", "/x", "a.B", "C", Vec::new());
        assert_eq!(signal_effect(&unrelated), None);
        assert_eq!(unrelated.kind, Kind::Signal);
    }

    #[test]
    fn only_local_file_urls_give_a_cover_path() {
        let path = |url: &str| local_art_path(url).map(|bytes| String::from_utf8(bytes).unwrap());
        assert_eq!(
            path("file:///tmp/cover.png").as_deref(),
            Some("/tmp/cover.png")
        );
        assert_eq!(
            path("file://localhost/home/u/.cache/a%20b.jpg").as_deref(),
            Some("/home/u/.cache/a b.jpg")
        );
        assert_eq!(
            path("FILE:///x/%C3%A9.png").as_deref(),
            Some("/x/\u{e9}.png")
        );
        assert_eq!(
            path("file:/no/authority.png").as_deref(),
            Some("/no/authority.png")
        );
        assert_eq!(
            path("  file:///trimmed.png  ").as_deref(),
            Some("/trimmed.png")
        );
        assert_eq!(
            path("file:///a.png?size=300#top").as_deref(),
            Some("/a.png")
        );
        // Spotify sends web addresses: never fetched.
        assert_eq!(path("https://i.scdn.co/image/ab67616d0000b273"), None);
        assert_eq!(path("http://example.org/a.png"), None);
        assert_eq!(path("data:image/png;base64,iVBORw0KGgo="), None);
        assert_eq!(path("file://otherhost/share/a.png"), None, "a remote file");
        assert_eq!(path("file:relative.png"), None);
        assert_eq!(path("file://"), None);
        assert_eq!(path("file:///a%00b.png"), None, "a nul");
        assert_eq!(path("file:///a%zz.png"), None, "a broken escape");
        assert_eq!(path("/tmp/no-scheme.png"), None);
        assert_eq!(path(""), None);
        // A non-UTF-8 file name is still a path.
        assert_eq!(
            local_art_path("file:///a%FF.png"),
            Some(b"/a\xFF.png".to_vec())
        );
    }

    #[test]
    fn readings_time_and_flags_follow_the_state() {
        let state = PlayerState::from_properties(&properties("Paused", "T", None));
        let at = Instant::now() - Duration::from_secs(3);
        let reading = state.reading("org.mpris.MediaPlayer2.video", at, false);
        assert_eq!(reading.sampled_at, at);
        assert!(!reading.media_changed);
        assert_eq!(reading.playing, Some(false));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests;
