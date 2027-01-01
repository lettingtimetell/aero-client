//! Random packets a real decoder can produce, drawn: the live client in both versions, with the
//! mods on, takes packets, ticks and draws frames while screens open and close and the cursor
//! moves. Nothing may panic (a crash in the player's build) and no frame may stall.
//!
//! `sync::fuzz` and `dispatch_v5::fuzz` stop at the handlers; what a handler accepts is read again
//! by the tick, the HUD, the renderer and the mods, and those are reached here.
//!
//! The default run is short. `MC_HOSTILE_SEEDS` (`first-last`), `MC_HOSTILE_FRAMES` and
//! `MC_HOSTILE_VERSION` (`8` or `7`) choose a longer one; `MC_HOSTILE_TRACE` prints what each frame from
//! that number on is given and how far it comes.

use super::*;
use crate::sync::dispatch_v5::fuzz::MutatedRecordings;
use crate::sync::fuzz::PacketFuzzer;
use mc_mods::descriptor::{OptionKind, OptionValue};
use mc_protocol::connection::LoginOutcome;
use mc_version::GameVersion;

/// Mods left alone: they reach outside the test (devices, other programs, the window), or have
/// tests of their own and take most of a debug build's frame.
const NOT_SWITCHED: [&str; 11] = [
    "aero_voice",
    "background_fps",
    "borderless_fullscreen",
    "discord_presence",
    "raw_input",
    "replay",
    "shaders_classic",
    "shaders_dreamy",
    "shaders_raytraced",
    "shaders_underwater",
    "spotify",
];

/// A frame (a tick, the build and the picture) may take this long in a debug build.
const FRAME_LIMIT: Duration = Duration::from_secs(20);

/// The choices of one run besides its packets.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).expect("below n")
    }

    fn unit(&mut self) -> f32 {
        self.below(1_001) as f32 / 1_000.0
    }
}

/// Nearly every mod on, its options drawn at random.
fn switch_mods(client: &mut Client, dice: &mut Dice) {
    let catalog = client.mods.settings.catalog();
    for (index, descriptor) in catalog.iter().enumerate() {
        if NOT_SWITCHED.contains(&descriptor.id) {
            continue;
        }
        let on = dice.below(8) != 0;
        let _ = client.mods.settings.set_enabled(descriptor.id, on);
        for (slot, option) in descriptor.options.iter().enumerate() {
            let value = match option.kind {
                OptionKind::Toggle => OptionValue::Bool(dice.below(3) != 0),
                OptionKind::Slider { min, max, .. } => {
                    OptionValue::Float(min + (max - min) * dice.unit())
                }
                OptionKind::Choice { choices } => OptionValue::Choice(dice.below(choices.len())),
                _ => continue,
            };
            let _ = client.mods.settings.set_value_at(index, slot, value);
        }
    }
}

/// Opens, closes and points at things, as a player does while packets arrive. Clicks only where a
/// click stays in the client: never on a question that would open a browser.
fn act(client: &mut Client, dice: &mut Dice) {
    client.cursor = (
        dice.below(Screen::WIDTH as usize) as i32,
        dice.below(Screen::HEIGHT as usize) as i32,
    );
    let resolution = client.screen_resolution(Screen::WIDTH, Screen::HEIGHT);
    match dice.below(24) {
        0 => client.open_chat(""),
        1 => client.open_inventory(),
        2 => client.show_screen(None),
        3 => client.tab_list_held = !client.tab_list_held,
        4 => client.debug.visible = !client.debug.visible,
        5 => client.third_person_view = (client.third_person_view + 1) % 3,
        6..=8 => client.mouse_wheel([-1.0, 1.0][dice.below(2)]),
        9..=14
            if matches!(
                client.ui,
                Ui::Container(_) | Ui::Creative(_) | Ui::EditSign(_)
            ) =>
        {
            let button = [0, 0, 0, 1, 2][dice.below(5)];
            client.mouse_clicked(button, ScreenCtx::new(resolution, 0.0));
            client.mouse_released(button);
        }
        _ => {}
    }
}

/// Where one run's packets come from.
enum Source {
    V8(Box<PacketFuzzer>),
    V7(Box<MutatedRecordings>),
}

impl Source {
    /// The next packet, and how it reads in a failure.
    fn next(&mut self) -> (ToGame, String) {
        match self {
            Self::V8(fuzzer) => {
                // The session answers these itself or ends with them.
                let packet = loop {
                    let packet = fuzzer.packet();
                    if deliverable(&packet) {
                        break packet;
                    }
                };
                let shown = format!("{packet:.300?}");
                (ToGame::Packet(packet), shown)
            }
            Self::V7(recordings) => {
                let packet = recordings.packet();
                let shown = format!("{packet:.300?}");
                (ToGame::PacketV5(Box::new(packet)), shown)
            }
        }
    }
}

fn short(mut text: String) -> String {
    if let Some((at, _)) = text.char_indices().nth(400) {
        text.truncate(at);
    }
    text
}

/// A rig whose session speaks 1.7.10 and has taken one recording's packets.
fn joined_v5(recordings: &mut MutatedRecordings) -> Option<Rig> {
    let mut rig = Rig::joined()?;
    let (handle, to_game, to_net) = NetHandle::new_pair();
    rig.client.disconnect();
    rig.client.session = Some(Session::with_version(
        handle,
        JoinSettings::default(),
        GameVersion::V1_7_10,
    ));
    rig.to_game = to_game;
    rig.to_net = to_net;
    rig.client.ui = Ui::InGame;
    rig.to_game
        .try_send(ToGame::Connected(LoginOutcome {
            uuid: Uuid::from_u128(7),
            username: "Dev".to_owned(),
            compression_threshold: None,
            encrypted: false,
        }))
        .expect("room");
    for packet in recordings.recorded() {
        push(&mut rig, ToGame::PacketV5(Box::new(packet)));
    }
    Some(rig)
}

/// One message, behind the others; a full channel is drained by the game loop's own polls.
fn push(rig: &mut Rig, message: ToGame) {
    let mut message = message;
    for _ in 0..64 {
        match rig.to_game.try_send(message) {
            Ok(()) => return,
            Err(tokio::sync::mpsc::error::TrySendError::Full(back)) => {
                message = back;
                rig.client.poll_in_place();
                rig.client.drain_v5_before_world(&mut Camera::default());
                rig.client.drain_v5_in_world(&mut Camera::default());
            }
            // The client left the server; the run goes on without one.
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => return,
        }
    }
}

/// One iteration of the shell's loop: packets, a tick with its input, a frame. `trace` tells how
/// far it comes, to find what does not end.
fn iterate(screen: &mut Screen, rig: &mut Rig, tick: u64, trace: bool) -> Duration {
    let start = Instant::now();
    let step = |name: &str, client: &Client| {
        if trace {
            let player = client.session.as_ref().and_then(Session::predictor);
            eprintln!(
                "  {name} at {:?}: {:?}",
                start.elapsed(),
                player.map(|player| (player.state.pos, player.state.vel))
            );
        }
    };
    <Client as mc_render::ShellApp>::before_ticks(&mut rig.client, &mut screen.camera);
    step("packets done", &rig.client);
    <Client as mc_render::ShellApp>::tick(
        &mut rig.client,
        &mut mc_render::TickCtx {
            input: &mut screen.input,
            settings: &mut screen.settings,
            camera: &mut screen.camera,
            tick,
        },
    );
    step("tick done", &rig.client);
    screen.draw(rig);
    step("frame done", &rig.client);
    start.elapsed()
}

struct Found {
    panics: Vec<String>,
    overflows: usize,
    slow: Vec<(Duration, String)>,
    frames: usize,
}

fn run(version: GameVersion, seed: u64, frames: usize, found: &mut Found) {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let (mut rig, mut source) = match version {
        GameVersion::V1_8_9 => {
            let Some(rig) = Rig::joined() else { return };
            let mut fuzzer = PacketFuzzer::new(seed.wrapping_mul(0xD134_2543_DE82_EF95), LOCAL);
            fuzzer.physical = true;
            (rig, Source::V8(Box::new(fuzzer)))
        }
        GameVersion::V1_7_10 => {
            let Some(mut recordings) = MutatedRecordings::new(seed) else {
                return;
            };
            let Some(rig) = joined_v5(&mut recordings) else {
                return;
            };
            (rig, Source::V7(Box::new(recordings)))
        }
    };
    let Some(mut screen) = Screen::install(&mut rig) else {
        return;
    };
    switch_mods(&mut rig.client, &mut dice);
    let mut told: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let traced = std::env::var("MC_HOSTILE_TRACE")
        .ok()
        .map(|text| text.parse::<usize>().expect("a frame number"));
    for frame in 0..frames {
        let mut shown = Vec::new();
        for _ in 0..1 + dice.below(12) {
            let (message, text) = source.next();
            shown.push(short(text));
            push(&mut rig, message);
        }
        let trace = traced.is_some_and(|first| frame >= first);
        if trace {
            eprintln!("frame {frame}:\n    {}", shown.join("\n    "));
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            act(&mut rig.client, &mut dice);
            iterate(&mut screen, &mut rig, frame as u64, trace)
        }));
        while rig.to_net.try_recv().is_ok() {}
        found.frames += 1;
        let step = format!("{version:?} seed {seed} frame {frame}");
        match result {
            Ok(took) => {
                if frame > 0 {
                    found
                        .slow
                        .push((took, format!("{step} [{}]", rig.client.ui.name())));
                }
            }
            Err(panic) => {
                let message = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                    .unwrap_or_default();
                if message.contains("with overflow") {
                    found.overflows += 1;
                    continue;
                }
                if told.insert(message.clone()) {
                    found
                        .panics
                        .push(format!("{step}: {message}\n    {}", shown.join("\n    ")));
                }
            }
        }
        if rig.client.session.is_none() {
            break;
        }
    }
}

#[test]
fn random_packets_with_the_mods_on_draw_without_panics() {
    let seeds = std::env::var("MC_HOSTILE_SEEDS").unwrap_or_else(|_| "1-1".to_owned());
    let (first, last) = seeds.split_once('-').expect("first-last");
    let seeds = first.parse::<u64>().expect("a seed")..=last.parse::<u64>().expect("a seed");
    let frames = std::env::var("MC_HOSTILE_FRAMES")
        .ok()
        .map_or(40, |text| text.parse::<usize>().expect("a number"));
    let versions: &[GameVersion] = match std::env::var("MC_HOSTILE_VERSION").as_deref() {
        Ok("8") => &[GameVersion::V1_8_9],
        Ok("7") => &[GameVersion::V1_7_10],
        _ => &[GameVersion::V1_8_9, GameVersion::V1_7_10],
    };
    let _watchdog = Watchdog::arm("random packets drawn", Duration::from_secs(1_500));
    let mut found = Found {
        panics: Vec::new(),
        overflows: 0,
        slow: Vec::new(),
        frames: 0,
    };
    for seed in seeds {
        for &version in versions {
            run(version, seed, frames, &mut found);
        }
    }
    found.slow.sort_by_key(|slow| std::cmp::Reverse(slow.0));
    println!(
        "{} frames, {} overflow checks of the debug build; the slowest:",
        found.frames, found.overflows
    );
    for (took, step) in found.slow.iter().take(8) {
        println!("  {took:?} {step}");
    }
    assert!(
        found.panics.is_empty(),
        "{} panics:\n{}",
        found.panics.len(),
        found.panics.join("\n")
    );
    if let Some((took, step)) = found.slow.first() {
        assert!(*took < FRAME_LIMIT, "a frame of {took:?}: {step}");
    }
}
