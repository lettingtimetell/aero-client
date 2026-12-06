//! The part of the Linux back end ([`super::pulse`]) that needs no sound server, so its tests run
//! everywhere: which programs' playback streams desktop audio records, and the mixer that puts
//! those streams, each captured on its own, on one continuous 24 kHz timeline.
//!
//! Why one capture per stream rather than the output device's monitor (the whole mix): the mix
//! holds the game's own sound, which a replay already records as sound events, so exports and
//! the viewer would play it twice, the second time a little late. Capturing each other
//! program's stream leaves the game out, as Windows' process loopback does.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::{DesktopSource, SAMPLE_RATE};

// ---- which streams ---------------------------------------------------------------------------

/// One program's playback stream, as the sound server lists it (a PulseAudio "sink input").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PlaybackStream {
    /// The server's index for the stream.
    pub index: u32,
    /// The index of the output device (sink) it plays on.
    pub sink: u32,
    /// Whether a program (a client of the server) plays it. Streams the server plays itself
    /// (a loopback, a combined or effect output feeding a real one) belong to no client.
    pub has_client: bool,
    /// `application.process.id`: the playing program's process id, as it reported it.
    pub pid: Option<u32>,
    /// `application.process.binary`: the playing program's executable name.
    pub binary: Option<String>,
    /// `application.name`.
    pub app_name: Option<String>,
}

/// What the rules need to know about processes (`/proc` on Linux; a table in tests).
pub(crate) trait Processes {
    /// The parent of `pid`, if it is running.
    fn parent(&self, pid: u32) -> Option<u32>;
    /// The short executable name of `pid` (`/proc/<pid>/comm`: at most 15 bytes).
    fn name(&self, pid: u32) -> Option<String>;
}

/// The most parents followed up a process tree.
const MAX_DEPTH: usize = 64;

/// `pid` and its ancestors, nearest first (at most [`MAX_DEPTH`]; stops at pid 1 or a process
/// that is gone).
fn lineage(pid: u32, processes: &impl Processes) -> impl Iterator<Item = u32> + '_ {
    let mut next = Some(pid);
    std::iter::from_fn(move || {
        let current = next?;
        next = processes
            .parent(current)
            .filter(|&parent| parent != current && parent > 1 && current > 1);
        Some(current)
    })
    .take(MAX_DEPTH)
}

/// Whether `pid` is `root` or was started by it, directly or not.
pub(crate) fn in_tree(pid: u32, root: u32, processes: &impl Processes) -> bool {
    lineage(pid, processes).any(|p| p == root)
}

/// Programs that play other programs' sound again (sound effect processors and the sound
/// server's own filters): their output is sound already captured from the programs themselves,
/// and it holds the game's sound too, so it is never recorded.
const REPLAYERS: [&str; 6] = [
    "pipewire",
    "pipewire-pulse",
    "wireplumber",
    "easyeffects",
    "pulseeffects",
    "jamesdsp",
];

/// The Discord app's executable names on Linux, compared with spaces removed and in lower case.
const DISCORD_NAMES: [&str; 4] = [
    "discord",
    "discordptb",
    "discordcanary",
    "discorddevelopment",
];

/// Whether `name` (an executable or application name) is the Discord app's. `/proc/<pid>/comm`
/// cuts names to 15 bytes, so a 15-byte name matches the start of a longer one.
pub(crate) fn is_discord_name(name: &str) -> bool {
    let name: String = name
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    DISCORD_NAMES
        .iter()
        .any(|d| name == *d || (name.len() == 15 && d.starts_with(name)))
}

/// Whether `stream` is the Discord app's: its executable or application name, or a Discord
/// process among the playing process and its ancestors (Discord plays from helper processes).
pub(crate) fn is_discord(stream: &PlaybackStream, processes: &impl Processes) -> bool {
    stream.binary.as_deref().is_some_and(is_discord_name)
        || stream.app_name.as_deref().is_some_and(is_discord_name)
        || stream.pid.is_some_and(|pid| {
            lineage(pid, processes)
                .any(|p| processes.name(p).as_deref().is_some_and(is_discord_name))
        })
}

/// Whether desktop audio records `stream` for `source`. Never the game's own sound (`own_pid`
/// and anything it started), never a stream the server plays itself or an effect processor's
/// output (each is a copy of streams recorded on their own); "Discord only" takes only
/// Discord's streams.
pub(crate) fn wanted(
    stream: &PlaybackStream,
    source: DesktopSource,
    own_pid: u32,
    processes: &impl Processes,
) -> bool {
    if !stream.has_client {
        return false;
    }
    if stream
        .binary
        .as_deref()
        .is_some_and(|binary| REPLAYERS.iter().any(|r| binary.eq_ignore_ascii_case(r)))
    {
        return false;
    }
    if stream
        .pid
        .is_some_and(|pid| in_tree(pid, own_pid, processes))
    {
        return false;
    }
    match source {
        DesktopSource::AllExceptGame => true,
        DesktopSource::Discord => is_discord(stream, processes),
    }
}

/// The parent process id in the text of `/proc/<pid>/stat`: `pid (comm) state ppid ...`. The
/// name may hold spaces and parentheses, so the fields are read after the last `)`.
pub(crate) fn stat_parent(stat: &str) -> Option<u32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let mut fields = rest.split_ascii_whitespace();
    let _state = fields.next()?;
    fields.next()?.parse().ok()
}

/// Appends the 16-bit little-endian samples in `bytes` to `out`; an odd byte at the end waits
/// in `carry` for the next call.
pub(crate) fn le_samples(carry: &mut Option<u8>, bytes: &[u8], out: &mut Vec<i16>) {
    let mut bytes = bytes;
    if let Some(low) = carry.take() {
        let Some((&high, rest)) = bytes.split_first() else {
            *carry = Some(low);
            return;
        };
        out.push(i16::from_le_bytes([low, high]));
        bytes = rest;
    }
    let mut pairs = bytes.chunks_exact(2);
    out.extend(
        pairs
            .by_ref()
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]])),
    );
    *carry = pairs.remainder().first().copied();
}

// ---- the mixer -------------------------------------------------------------------------------

/// How far a stream's packet may start from the end of its previous one, judged by when it
/// arrived, before the stream is placed by the clock again: after a pause the stretch is
/// silence and the packet lands at its time; a stream whose device clock ran ahead is pulled
/// back. Well above a sound server's delivery jitter (PipeWire hands over a quantum, about
/// 21 ms, at a time).
const GAP: u64 = SAMPLE_RATE as u64 / 10;
/// How long a stream that delivered nothing still holds the mix back (it may only be late).
const STALL: Duration = Duration::from_millis(200);
/// The mix is never held back further than this behind the clock.
const MAX_HOLD: u64 = SAMPLE_RATE as u64;

/// One stream's place on the timeline.
#[derive(Debug)]
struct Lane {
    key: u32,
    /// The timeline position after the stream's last sample.
    next: u64,
    /// When it last delivered.
    seen: Instant,
}

/// Mixes streams that deliver 24 kHz mono samples on their own schedules onto one continuous
/// timeline that starts when the capture started: sample `n` is meant to be heard `n / 24000` s
/// after that, give or take the server's latency, because the game thread places samples by
/// counting them.
///
/// A stream's packet goes right after its previous one while it keeps up; a packet after a
/// pause lands where its arrival time puts it. Mixed samples are handed out once every stream
/// that is delivering has reached them (the streams of one device arrive together, so this
/// adds no delay), and while nothing delivers the timeline runs on with silence right up to the
/// clock: the game thread dates samples by when they arrive, so silence handed out behind the
/// clock would date the sound after it late (the Windows back end tops up to 40 ms behind, but
/// its packets come every 10 ms, before any top-up). A stream that starts right after silence
/// went out is shifted by less than a packet instead.
#[derive(Debug)]
pub(crate) struct Mixer {
    started: Instant,
    /// Samples handed out so far: the timeline position of `pending[0]`.
    pos: u64,
    /// Mixed samples from `pos` on, not handed out yet.
    pending: VecDeque<i32>,
    lanes: Vec<Lane>,
    out: Vec<i16>,
}

impl Mixer {
    pub(crate) fn new(started: Instant) -> Mixer {
        Mixer {
            started,
            pos: 0,
            pending: VecDeque::new(),
            lanes: Vec::new(),
            out: Vec::new(),
        }
    }

    /// The timeline position of `now`.
    fn clock(&self, now: Instant) -> u64 {
        let micros = now.saturating_duration_since(self.started).as_micros() as u64;
        micros * u64::from(SAMPLE_RATE) / 1_000_000
    }

    /// Samples from stream `key` that arrived at `now`.
    pub(crate) fn packet(&mut self, key: u32, now: Instant, samples: &[i16]) {
        if samples.is_empty() {
            return;
        }
        let count = samples.len() as u64;
        let end = self.clock(now);
        let start = end.saturating_sub(count);
        let lane = match self.lanes.iter().position(|lane| lane.key == key) {
            Some(i) => &mut self.lanes[i],
            None => {
                self.lanes.push(Lane {
                    key,
                    next: start,
                    seen: now,
                });
                self.lanes.last_mut().expect("just pushed")
            }
        };
        let at = if lane.next.abs_diff(start) <= GAP {
            lane.next
        } else {
            start
        }
        .max(self.pos);
        lane.next = at + count;
        lane.seen = now;
        let offset = (at - self.pos) as usize;
        let needed = offset + samples.len();
        if self.pending.len() < needed {
            self.pending.resize(needed, 0);
        }
        for (slot, &sample) in self.pending.range_mut(offset..needed).zip(samples) {
            *slot += i32::from(sample);
        }
    }

    /// Stream `key` ended: it no longer holds the mix back.
    pub(crate) fn remove(&mut self, key: u32) {
        self.lanes.retain(|lane| lane.key != key);
    }

    /// Every stream ended (the connection to the server closed).
    pub(crate) fn clear(&mut self) {
        self.lanes.clear();
    }

    /// Hand out the mixed samples every delivering stream has reached (silence where none
    /// played); with no stream delivering, silence up to the clock.
    pub(crate) fn emit(&mut self, now: Instant, out: &mut dyn FnMut(&[i16])) {
        let end = self.clock(now);
        let held = self
            .lanes
            .iter()
            .filter(|lane| now.saturating_duration_since(lane.seen) < STALL)
            .map(|lane| lane.next)
            .min();
        let ready = held.unwrap_or(end).max(end.saturating_sub(MAX_HOLD));
        if ready <= self.pos {
            return;
        }
        let count = (ready - self.pos) as usize;
        self.out.clear();
        self.out.reserve(count);
        for _ in 0..count {
            let mixed = self.pending.pop_front().unwrap_or(0);
            self.out
                .push(mixed.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16);
        }
        self.pos = ready;
        out(&self.out);
    }

    /// Samples handed out so far.
    #[cfg(test)]
    fn position(&self) -> u64 {
        self.pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A process table: pid -> (parent, name).
    struct Table(HashMap<u32, (u32, &'static str)>);

    impl Table {
        fn new(entries: &[(u32, u32, &'static str)]) -> Table {
            Table(
                entries
                    .iter()
                    .map(|&(pid, parent, name)| (pid, (parent, name)))
                    .collect(),
            )
        }
    }

    impl Processes for Table {
        fn parent(&self, pid: u32) -> Option<u32> {
            self.0.get(&pid).map(|&(parent, _)| parent)
        }
        fn name(&self, pid: u32) -> Option<String> {
            self.0.get(&pid).map(|&(_, name)| name.to_owned())
        }
    }

    fn stream(index: u32, pid: Option<u32>, binary: Option<&str>) -> PlaybackStream {
        PlaybackStream {
            index,
            sink: 1,
            has_client: true,
            pid,
            binary: binary.map(str::to_owned),
            app_name: None,
        }
    }

    /// The game is 500 (started by a launcher, 400); 501 is a child of the game; 600 a music
    /// player; 700 Discord with a helper (701) that plays the voices.
    fn table() -> Table {
        Table::new(&[
            (400, 1, "launcher"),
            (500, 400, "aero-client"),
            (501, 500, "helper"),
            (600, 1, "spotify"),
            (700, 1, "Discord"),
            (701, 700, "Discord"),
        ])
    }

    /// Whether "All other programs" records `stream`, the game being 500 in [`table`].
    fn all(stream: &PlaybackStream) -> bool {
        wanted(stream, DesktopSource::AllExceptGame, 500, &table())
    }

    /// Whether "Discord only" records `stream`, the game being 500 in [`table`].
    fn discord(stream: &PlaybackStream) -> bool {
        wanted(stream, DesktopSource::Discord, 500, &table())
    }

    #[test]
    fn the_games_own_sound_and_its_childrens_is_never_recorded() {
        assert!(!all(&stream(1, Some(500), Some("aero-client"))));
        assert!(!all(&stream(2, Some(501), Some("paplay"))));
        assert!(all(&stream(3, Some(600), Some("spotify"))));
        // The launcher that started the game is not part of the game.
        assert!(all(&stream(4, Some(400), Some("launcher"))));
        // A stream with no process id (or one from another pid namespace) is someone else's.
        assert!(all(&stream(5, None, Some("app"))));
        assert!(all(&stream(6, Some(9_999), Some("app"))));
    }

    /// Streams the server plays itself and effect processors' outputs are copies of streams
    /// recorded on their own (and of the game's), so they are left out.
    #[test]
    fn copies_of_other_streams_are_left_out() {
        let mut loopback = stream(1, None, None);
        loopback.has_client = false;
        assert!(!all(&loopback));
        for binary in ["pipewire", "pipewire-pulse", "EasyEffects", "pulseeffects"] {
            assert!(!all(&stream(2, Some(800), Some(binary))), "{binary}");
        }
    }

    #[test]
    fn discord_only_takes_discords_streams() {
        // The helper's stream: found through its parent (and its own name).
        assert!(discord(&stream(1, Some(701), Some("Discord"))));
        // Found by the parent alone, whatever the helper's executable is called.
        let mut helper = stream(2, Some(701), Some("electron"));
        assert!(discord(&helper));
        // Found by the application name alone (no process to look at).
        helper.pid = None;
        helper.app_name = Some("Discord PTB".into());
        assert!(discord(&helper));
        assert!(!discord(&stream(3, Some(600), Some("spotify"))));
        assert!(!discord(&stream(4, None, None)));
        // Never the game's sound, even under a Discord-like name.
        assert!(!discord(&stream(5, Some(501), Some("Discord"))));
    }

    #[test]
    fn discord_names_match_with_their_variants() {
        for name in [
            "Discord",
            "discord",
            "DiscordPTB",
            "DiscordCanary",
            "Discord Canary",
            "DiscordDevelopment",
            "Discord.exe",
            // /proc/<pid>/comm keeps 15 bytes.
            "DiscordDevelopm",
        ] {
            assert!(is_discord_name(name), "{name}");
        }
        for name in [
            "",
            "disc",
            "Discordia",
            "discord-overlay",
            "DiscordCanaryX",
            "Spotify",
        ] {
            assert!(!is_discord_name(name), "{name}");
        }
    }

    #[test]
    fn a_process_tree_walk_stops_at_loops_and_depth() {
        // A loop in the table (a pid reused while walking) ends the walk.
        let looped = Table::new(&[(10, 11, "a"), (11, 10, "b")]);
        assert!(!in_tree(10, 99, &looped));
        assert!(in_tree(10, 11, &looped));
        // A chain deeper than the limit.
        let deep: Vec<(u32, u32, &'static str)> =
            (2..200u32).map(|pid| (pid, pid + 1, "x")).collect();
        let deep = Table::new(&deep);
        assert!(in_tree(2, 20, &deep));
        assert!(!in_tree(2, 150, &deep), "past the depth limit");
    }

    #[test]
    fn the_parent_is_read_after_the_name_in_proc_stat() {
        assert_eq!(stat_parent("1234 (bash) S 1000 1234 1234 0 -1"), Some(1000));
        assert_eq!(
            stat_parent("77 (Web Content (x)) R 42 77 77 0 -1 4194560"),
            Some(42)
        );
        assert_eq!(stat_parent("5 (a) b) S 3 5"), Some(3));
        assert_eq!(stat_parent("garbage"), None);
        assert_eq!(stat_parent("9 (x) S"), None);
    }

    #[test]
    fn little_endian_samples_survive_odd_splits() {
        let samples: Vec<i16> = vec![0, 1, -1, 300, -32768, 32767, 12345];
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        for split in 0..=bytes.len() {
            let mut carry = None;
            let mut out = Vec::new();
            le_samples(&mut carry, &bytes[..split], &mut out);
            le_samples(&mut carry, &[], &mut out);
            le_samples(&mut carry, &bytes[split..], &mut out);
            assert_eq!(out, samples, "split at {split}");
            assert_eq!(carry, None);
        }
        let mut carry = None;
        let mut out = Vec::new();
        le_samples(&mut carry, &[1, 2, 3], &mut out);
        assert_eq!((out, carry), (vec![0x0201], Some(3)));
    }

    fn collect(mixer: &mut Mixer, now: Instant, got: &mut Vec<i16>) {
        mixer.emit(now, &mut |s| got.extend_from_slice(s));
    }

    /// One stream delivering 20 ms packets on time comes out unchanged and at once.
    #[test]
    fn one_stream_on_time_passes_through_at_once() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut mixer = Mixer::new(t0);
        let mut got = Vec::new();
        for i in 1..=50u64 {
            let packet: Vec<i16> = (0..480).map(|j| (i * 1000 + j) as i16).collect();
            mixer.packet(7, ms(i * 20), &packet);
            collect(&mut mixer, ms(i * 20), &mut got);
            assert_eq!(mixer.position(), i * 480, "handed out at once");
        }
        let expected: Vec<i16> = (1..=50u64)
            .flat_map(|i| (0..480).map(move |j| (i * 1000 + j) as i16))
            .collect();
        assert_eq!(got, expected);
    }

    /// Two streams of one device: the mix waits for both, adds them, and saturates.
    #[test]
    fn two_streams_are_added_once_both_have_delivered() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut mixer = Mixer::new(t0);
        let mut got = Vec::new();
        let loud: Vec<i16> = (0..480)
            .map(|i| if i < 240 { 20_000 } else { -20_000 })
            .collect();
        mixer.packet(1, ms(20), &loud);
        mixer.packet(2, ms(20), &loud);
        collect(&mut mixer, ms(20), &mut got);
        assert_eq!(got.len(), 480);
        assert!(
            got[..240].iter().all(|&s| s == i16::MAX),
            "saturated, not wrapped"
        );
        assert!(
            got[240..].iter().all(|&s| s == i16::MIN),
            "saturated, not wrapped"
        );
        got.clear();
        // Stream 1 is a little ahead: nothing goes out until stream 2 catches up.
        mixer.packet(1, ms(40), &[100; 480]);
        collect(&mut mixer, ms(41), &mut got);
        assert!(got.is_empty(), "waits for stream 2");
        mixer.packet(2, ms(42), &[-300; 480]);
        collect(&mut mixer, ms(42), &mut got);
        assert_eq!(got, vec![-200; 480]);
    }

    /// A stream that stops delivering holds the mix back only for a moment; a stream that ends
    /// holds nothing back; with nothing delivering, silence keeps up with the clock.
    #[test]
    fn a_quiet_or_ended_stream_does_not_stop_the_timeline() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut mixer = Mixer::new(t0);
        let mut got = Vec::new();
        mixer.packet(1, ms(100), &[500; 2400]);
        mixer.packet(2, ms(100), &[500; 2400]);
        collect(&mut mixer, ms(100), &mut got);
        assert_eq!(mixer.position(), 2400);
        mixer.packet(1, ms(120), &[500; 480]);
        collect(&mut mixer, ms(150), &mut got);
        assert_eq!(mixer.position(), 2400, "stream 2 may only be late");
        // Stream 2 ended: stream 1 alone decides.
        mixer.remove(2);
        collect(&mut mixer, ms(150), &mut got);
        assert_eq!(mixer.position(), 2880);
        // Stream 1 goes quiet: after the stall, silence up to the clock.
        collect(&mut mixer, ms(300), &mut got);
        assert_eq!(mixer.position(), 2880, "still within the stall");
        collect(&mut mixer, ms(500), &mut got);
        assert_eq!(mixer.position(), 500 * 24);
        assert_eq!(got.len() as u64, mixer.position());
        assert!(got[..2880].iter().all(|&s| s == 1000 || s == 500));
        assert!(got[2880..].iter().all(|&s| s == 0));
    }

    /// The game thread dates what it drains by when it arrives (the newest sample is taken to be
    /// "now", the earliest such estimate fixes the timeline, and it moves 2 ms a second at
    /// most). Silence handed out behind the clock while nothing plays (at the start, or between
    /// sounds) would date everything after it late: frames would land in the future and be
    /// pushed back to the moment they were written. So idle silence keeps up with the clock, and
    /// a stream that starts right after is shifted by less than one packet.
    #[test]
    fn idle_silence_keeps_up_with_the_clock() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut mixer = Mixer::new(t0);
        let mut got = Vec::new();
        for i in 1..=10u64 {
            collect(&mut mixer, ms(i * 50), &mut got);
            assert_eq!(
                mixer.position(),
                mixer.clock(ms(i * 50)),
                "at {} ms",
                i * 50
            );
        }
        // 20 ms of sound arriving 10 ms after the last silence went out: it played from 490 ms,
        // which was handed out already, so it starts at 500 ms instead.
        mixer.packet(1, ms(510), &[300; 480]);
        collect(&mut mixer, ms(510), &mut got);
        assert_eq!(mixer.position(), 500 * 24 + 480);
        assert!(got[..500 * 24].iter().all(|&s| s == 0));
        assert!(got[500 * 24..].iter().all(|&s| s == 300));
    }

    /// No stream at all: the timeline is silence that keeps up with the clock.
    #[test]
    fn with_no_streams_the_timeline_is_silence() {
        let t0 = Instant::now();
        let mut mixer = Mixer::new(t0);
        let mut got = Vec::new();
        for i in 1..=30u64 {
            collect(&mut mixer, t0 + Duration::from_millis(i * 50), &mut got);
        }
        assert_eq!(mixer.position(), 1_500 * 24);
        assert!(got.iter().all(|&s| s == 0));
    }

    /// A stream that starts later, or comes back after a pause, lands at its time.
    #[test]
    fn a_stream_lands_where_its_arrival_puts_it() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut mixer = Mixer::new(t0);
        let mut got = Vec::new();
        collect(&mut mixer, ms(500), &mut got);
        // 20 ms of sound arriving at 1000 ms played from 980 ms.
        mixer.packet(3, ms(1_000), &[700; 480]);
        collect(&mut mixer, ms(1_000), &mut got);
        assert_eq!(mixer.position(), 1_000 * 24);
        assert!(got[..980 * 24].iter().all(|&s| s == 0));
        assert!(got[980 * 24..].iter().all(|&s| s == 700));
        // A pause of 1 s, then more: silence in between, the packet at its time.
        mixer.packet(3, ms(2_020), &[700; 480]);
        collect(&mut mixer, ms(2_020), &mut got);
        assert_eq!(mixer.position(), 2_020 * 24);
        assert!(got[1_000 * 24..2_000 * 24].iter().all(|&s| s == 0));
        assert!(got[2_000 * 24..].iter().all(|&s| s == 700));
    }

    /// Sound held back by a stall (the server's or this thread's) arrives as one late read
    /// ending now: it goes right after the stream's previous samples, where it belongs, with no
    /// silence inserted, however long the stall was.
    #[test]
    fn a_late_burst_continues_the_stream() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut mixer = Mixer::new(t0);
        let mut got = Vec::new();
        mixer.packet(1, ms(20), &[1; 480]);
        collect(&mut mixer, ms(20), &mut got);
        let burst: Vec<i16> = (0..12_000).map(|i| (i % 100) as i16 + 2).collect();
        mixer.packet(1, ms(520), &burst);
        collect(&mut mixer, ms(520), &mut got);
        assert_eq!(mixer.position(), 480 + 12_000, "contiguous");
        assert!(got[..480].iter().all(|&s| s == 1));
        assert_eq!(&got[480..], &burst[..]);
    }

    /// A stream whose device clock runs fast (here 25 %) next to one on time: whenever it gets
    /// a gap ahead it is placed by the clock again, so it neither runs away nor piles up.
    #[test]
    fn a_stream_running_ahead_is_pulled_back() {
        let t0 = Instant::now();
        let mut mixer = Mixer::new(t0);
        let mut got = Vec::new();
        for i in 1..=200u64 {
            let now = t0 + Duration::from_millis(i * 20);
            mixer.packet(1, now, &[1; 480]);
            mixer.packet(2, now, &[2; 600]);
            collect(&mut mixer, now, &mut got);
            let fast = mixer.lanes.iter().find(|lane| lane.key == 2).expect("lane");
            let lead = fast.next - mixer.position();
            assert!(lead <= GAP + 600, "{lead} samples ahead at {} ms", i * 20);
            assert!(mixer.pending.len() as u64 <= GAP + 600);
        }
        assert_eq!(
            mixer.position(),
            200 * 480,
            "the stream on time sets the pace"
        );
    }

    /// A stream that delivers nothing while another keeps going never holds the mix more than
    /// a moment, and the mix never falls more than a second behind the clock.
    #[test]
    fn the_mix_is_never_held_back_for_long() {
        let t0 = Instant::now();
        let mut mixer = Mixer::new(t0);
        let mut got = Vec::new();
        mixer.packet(1, t0 + Duration::from_millis(20), &[5; 480]);
        mixer.packet(2, t0 + Duration::from_millis(20), &[5; 480]);
        for i in 2..=100u64 {
            let now = t0 + Duration::from_millis(i * 20);
            mixer.packet(1, now, &[5; 480]);
            collect(&mut mixer, now, &mut got);
            let behind = mixer.clock(now) - mixer.position();
            assert!(
                behind <= (STALL.as_millis() as u64 + 40) * 24,
                "{behind} samples behind at {} ms",
                i * 20
            );
        }
        assert!(mixer.pending.len() < 2 * 480, "{}", mixer.pending.len());
    }
}
