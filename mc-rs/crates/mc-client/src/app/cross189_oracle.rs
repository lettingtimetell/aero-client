//! The 1.8.9 differential oracle over the shared scenarios.
//!
//! `tests/fixtures/v17_oracle/java18/` holds recordings of the real 1.8.9 client playing the
//! scenarios in `tests/fixtures/v17_oracle/scenarios` (`javaref/V17Cross189Ref`, on the movement
//! oracle's headless `Minecraft.runTick`): per frame the inbound packets (as wire bytes), the
//! device events, every serverbound packet's bytes with the section of `runTick` that sent it,
//! and the local player's state after the frame.
//!
//! This replays them through the real client in 1.8.9 mode the way the window shell drives it
//! (`mc-render/src/shell.rs`): the frame's events reach the client between two iterations (a key
//! edge goes to the client's raw keyboard and to the bindings, gated by
//! `ShellApp::game_input_allowed` as the shell gates it; a mouse edge to the input and the
//! bindings), then the iteration runs `ShellApp::before_ticks` (the frame's packet drain), the
//! frame's ticks, the frame's screen pass (`ShellApp::frame`'s `queue_screen_input` /
//! `handle_screen_input` lines), and what the frame's render does to the open screen ([`render`]).
//! A frame's events arrive in the order the recording lists them.
//! Pointer events that need the pointer in more than one place (a drag, two clicks) reach the
//! client over that many iterations without a tick, each with its own screen pass; the last
//! place's events arrive right before the recorded frame's iteration. A recorded slot hover
//! moves the pointer and draws the open window once, which is where the window finds its hovered
//! slot (vanilla's `GuiContainer.drawScreen`). A keep-alive is answered as the network task
//! answers it, on arrival, without reaching the game (its echo is part of the frame's drain).
//!
//! Compared after every frame, exactly: every serverbound packet in order and byte for byte, with
//! the phase it left in: the frame's packet drain (`pre`), a tick, or the frame outside both
//! (never, in vanilla, whose screens and keys send only from `runTick`), and tick by tick when the
//! frame ran several; and the local player's movement state, which screen is open (the
//! recording's screen class against the client's, window by window) and the held slot; and, where
//! the scenario watches entities and the recording reports them, each one's position, motion,
//! rotation, ground flag and rider.
//! Not compared byte for byte: the `MC|Brand` text (the client's name; the channel is compared)
//! and the order inside a drag's run of per-slot C0E packets, which vanilla takes from a
//! `HashSet` (compared as a set, the run's transaction numbers in rising order).
//!
//! Skips (prints `skip:`) without the vanilla jar (`MC_JARS_DIR`) or the recordings.
//! `CROSS189_VERBOSE=1` prints every frame's packets; `CROSS189_ALL=1` replays every recording in
//! the folder and prints what each one does; `CROSS189_DIR=<dir>` reads the recordings from
//! another folder (a fresh run of the generator's 1.8.9 half, say).

use std::fmt::Write as _;
use std::io::Read as _;

use super::h1_movement_oracle::comparable;
use super::v17_movement_oracle::{entities_difference, watched_entities};
use super::*;

use crate::net::channel::NetHandle;
use crate::net::{ToGame, ToNet};
use mc_protocol::play::{c2s, C2SPlay, S2CPlay};
use mc_protocol::PacketBuffer;
use mc_render::input::keys;
use mc_render::{Input, ShellApp, TickCtx};
use serde_json::{Map, Value};
use tokio::sync::mpsc::UnboundedReceiver;
use winit::event::{MouseButton, MouseScrollDelta};
use winit::keyboard::KeyCode;

const RECORDINGS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/v17_oracle/java18"
);
/// The recording harness's local profile (`MovementDiffRef.SELF_UUID`, name "H1").
const LOCAL_UUID: u128 = 0x4831_f00d_0000_3000_8000_0000_0000_0001;
/// The window the recordings were made in (`MovementDiffRef`'s `displayWidth`/`displayHeight`).
const WINDOW: (u32, u32) = (854, 480);

/// The recordings' binding names (`V17Scenario`'s) as the client's key bindings.
fn binding(name: &str) -> Option<&'static str> {
    Some(match name {
        "attack" => keys::ATTACK,
        "use" => keys::USE_ITEM,
        "forward" => keys::FORWARD,
        "left" => keys::LEFT,
        "back" => keys::BACK,
        "right" => keys::RIGHT,
        "jump" => keys::JUMP,
        "sneak" => keys::SNEAK,
        "sprint" => keys::SPRINT,
        "drop" => keys::DROP,
        "inventory" => keys::INVENTORY,
        "pick" => keys::PICK_ITEM,
        "chat" => keys::CHAT,
        other => {
            let slot = other.strip_prefix("hotbar")?.parse::<u8>().ok()?;
            keys::hotbar_static(slot)
        }
    })
}

/// The recordings' named keys (`V17Scenario`'s raw keys).
fn named_key(name: &str) -> Option<KeyCode> {
    Some(match name {
        "esc" => KeyCode::Escape,
        "enter" => KeyCode::Enter,
        "backspace" => KeyCode::Backspace,
        "tab" => KeyCode::Tab,
        "up" => KeyCode::ArrowUp,
        "down" => KeyCode::ArrowDown,
        "slash" => KeyCode::Slash,
        _ => return None,
    })
}

/// The recordings' folder: [`RECORDINGS`], or `CROSS189_DIR`.
fn recordings() -> std::path::PathBuf {
    std::env::var_os("CROSS189_DIR").map_or_else(|| RECORDINGS.into(), Into::into)
}

fn read_json(path: &std::path::Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex"))
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// One recorded inbound packet: hex, or "z" and the hex of its zlib stream.
fn blob(text: &str) -> Vec<u8> {
    let Some(deflated) = text.strip_prefix('z') else {
        return unhex(text);
    };
    let mut wire = Vec::new();
    flate2::read::ZlibDecoder::new(&unhex(deflated)[..])
        .read_to_end(&mut wire)
        .expect("a recorded zlib stream");
    wire
}

/// A vanilla-configured client: the real assets, and the mods that change packets off (Modern
/// Keybinds, 1.7 Animations with its "Using items stops mining", Aim Delay Fix, which aims
/// clicks with the camera's yaw instead of last tick's head yaw, and Quick Respawn, whose
/// Respawn takes a click in the death screen's first second), and XP Orb Fix off (it changes
/// how the client moves XP orbs).
fn vanilla_client() -> Option<(Client, tempfile::TempDir)> {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join(mc_mods::SETTINGS_FILE_NAME),
        r#"{"format":1,"mods":{"old_animations":{"enabled":false},"quick_respawn":{"enabled":false}}}"#,
    )
    .expect("write the temp mod settings");
    let config = ClientConfig {
        game_dir: dir.path().to_path_buf(),
        login: LoginMode::Offline("H1".to_owned()),
        ..ClientConfig::default()
    }
    .with_discovered_assets();
    if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
        eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
        return None;
    }
    let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
    // Always on for players; only a comparison with the unmodified game switches them off.
    for id in ["modern_keybinds", "aim_delay_fix", "xp_orb_fix"] {
        client.mods.settings.set_built_in(id, false);
    }
    Some((client, dir))
}

fn decode_inbound(wire: &[u8]) -> S2CPlay {
    let mut buf = PacketBuffer::from_slice(wire);
    let id = buf.read_varint().expect("inbound packet id");
    let packet = S2CPlay::read(id, &mut buf)
        .unwrap_or_else(|error| panic!("cannot decode inbound 0x{id:02X}: {error:?}"));
    assert_eq!(
        buf.remaining(),
        0,
        "inbound 0x{id:02X} left bytes undecoded"
    );
    packet
}

fn encode_outbound(packet: &C2SPlay) -> Vec<u8> {
    let mut buf = PacketBuffer::new();
    buf.write_varint(packet.id());
    packet.write(&mut buf);
    buf.as_slice().to_vec()
}

/// Where a packet left: the frame's packet drain, a tick, or the frame outside both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Pre,
    Tick,
    Frame,
}

/// Everything queued for the network task since the last drain, in order. A 1.8.9 session never
/// sends a protocol-5 packet; one is kept, unencodable, so that it fails the comparison.
fn drain_sent(to_net: &mut UnboundedReceiver<ToNet>) -> Vec<Vec<u8>> {
    let mut sent = Vec::new();
    while let Ok(message) = to_net.try_recv() {
        match message {
            ToNet::Send(packet) => sent.push(encode_outbound(&packet)),
            ToNet::SendV5(packet) => sent.push(format!("<1.7.10 {packet:?}>").into_bytes()),
            ToNet::Disconnect => {}
        }
    }
    sent
}

/// A drag's per-slot packet: C0E mode 5 with button 1, 5 or 9.
fn is_drag_slot(wire: &[u8]) -> bool {
    wire.len() > 7 && wire[0] == 0x0E && wire[7] == 5 && matches!(wire[4], 1 | 5 | 9)
}

/// Packets in their compared form: each run of drag slots made order-free (sorted by slot, the
/// run's transaction numbers given back in rising order: vanilla iterates a `HashSet` there),
/// then every packet as hex with the `MC|Brand` text cut off after its channel.
fn canonical(mut packets: Vec<Vec<u8>>) -> Vec<String> {
    let mut i = 0;
    while i < packets.len() {
        let mut j = i;
        while j < packets.len() && is_drag_slot(&packets[j]) {
            j += 1;
        }
        if j - i > 1 {
            let run = &mut packets[i..j];
            let mut actions: Vec<[u8; 2]> = run.iter().map(|p| [p[5], p[6]]).collect();
            actions.sort_by_key(|a| i16::from_be_bytes(*a));
            run.sort_by_key(|p| i16::from_be_bytes([p[2], p[3]]));
            for (packet, action) in run.iter_mut().zip(actions) {
                packet[5..7].copy_from_slice(&action);
            }
        }
        i = j.max(i + 1);
    }
    packets.iter().map(|p| hex(comparable(p))).collect()
}

/// A frame's packets with their phases, compared form ([`canonical`] within each phase's run).
fn compared(phased: &[(Phase, Vec<u8>)]) -> Vec<(Phase, String)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < phased.len() {
        let phase = phased[i].0;
        let mut j = i;
        while j < phased.len() && phased[j].0 == phase {
            j += 1;
        }
        let run = phased[i..j].iter().map(|(_, wire)| wire.clone()).collect();
        out.extend(canonical(run).into_iter().map(|wire| (phase, wire)));
        i = j;
    }
    out
}

/// The recording's packets of one frame with their phases: `pre` is the frame's packet drain,
/// every other `runTick` section a tick.
fn recorded_packets(frame: &Value, sites: &[Value]) -> Vec<(Phase, Vec<u8>)> {
    frame["sent"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|sent| {
            let phase = sites[sent["at"].as_u64().expect("site") as usize][0]
                .as_str()
                .expect("phase");
            let phase = if phase == "pre" {
                Phase::Pre
            } else {
                Phase::Tick
            };
            (phase, unhex(sent["hex"].as_str().expect("hex")))
        })
        .collect()
}

/// A tick's packets end with the player's movement packet (C03..C06; `onUpdateWalkingPlayer`
/// sends one every tick), or a riding tick's C0C.
fn split_ticks(packets: &[Vec<u8>]) -> Vec<Vec<Vec<u8>>> {
    let mut ticks = vec![Vec::new()];
    for (index, wire) in packets.iter().enumerate() {
        let steer_next = packets.get(index + 1).is_some_and(|next| next[0] == 0x0C);
        let ends_tick = match wire[0] {
            0x03..=0x06 => !steer_next,
            0x0C => true,
            _ => false,
        };
        ticks.last_mut().expect("a tick").push(wire.clone());
        if ends_tick {
            ticks.push(Vec::new());
        }
    }
    if ticks.last().is_some_and(Vec::is_empty) {
        ticks.pop();
    }
    ticks
}

/// The packet check of one frame: the same packets in the same phases and order, and when the
/// frame ran several ticks, each tick's packets in that tick.
fn packet_difference(
    java: &[(Phase, Vec<u8>)],
    rust: &[(Phase, Vec<u8>)],
    rust_ticks: &[Vec<Vec<u8>>],
) -> Option<String> {
    let (java_flat, rust_flat) = (compared(java), compared(rust));
    if java_flat != rust_flat {
        return Some(format!(
            "packets\n    java {java_flat:?}\n    rust {rust_flat:?}"
        ));
    }
    // The same packets in the same order: the tick each left in must match too. A recorded tick
    // that ends without a movement packet cannot be told apart, so only a full split is compared.
    let java_tick: Vec<Vec<u8>> = java
        .iter()
        .filter(|(phase, _)| *phase == Phase::Tick)
        .map(|(_, wire)| wire.clone())
        .collect();
    let java_ticks = split_ticks(&java_tick);
    let rust_ticks: Vec<&Vec<Vec<u8>>> = rust_ticks.iter().filter(|t| !t.is_empty()).collect();
    if java_ticks.len() == rust_ticks.len() {
        for (index, (java, rust)) in java_ticks.iter().zip(rust_ticks).enumerate() {
            if canonical(java.clone()) != canonical(rust.clone()) {
                return Some(format!("tick {index} of the frame holds other packets"));
            }
        }
    }
    None
}

/// The vanilla screen class the client's open screen stands for (`None` with no screen, as a
/// recording writes `null`), window by window; `Err` with the client's screen name for a screen no
/// recording names yet.
fn vanilla_screen_of(client: &Client) -> Result<Option<&'static str>, &'static str> {
    use mc_ui::screens::container::ContainerArt;
    Ok(Some(match &client.ui {
        Ui::InGame => return Ok(None),
        Ui::Loading => "GuiDownloadTerrain",
        Ui::Container(screen) => match &screen.art {
            ContainerArt::Player => "GuiInventory",
            ContainerArt::Chest { .. } => "GuiChest",
            ContainerArt::Crafting => "GuiCrafting",
            ContainerArt::Hopper => "GuiHopper",
            ContainerArt::Dispenser => "GuiDispenser",
            ContainerArt::Furnace(_) => "GuiFurnace",
            ContainerArt::BrewingStand(_) => "GuiBrewingStand",
            ContainerArt::Enchanting(_) => "GuiEnchantment",
            ContainerArt::Anvil(_) => "GuiRepair",
            ContainerArt::Beacon(_) => "GuiBeacon",
            ContainerArt::Merchant(_) => "GuiMerchant",
            ContainerArt::Horse { .. } => "GuiScreenHorseInventory",
        },
        Ui::Creative(_) => "GuiContainerCreative",
        Ui::Chat(_) => "GuiChat",
        Ui::Sleep(_) => "GuiSleepMP",
        Ui::EditSign(_) => "GuiEditSign",
        Ui::Book(_) => "GuiScreenBook",
        Ui::CommandBlock(_) => "GuiCommandBlock",
        Ui::GameOver(_) => "GuiGameOver",
        Ui::Pause(_) => "GuiIngameMenu",
        other => return Err(other.name()),
    }))
}

/// Compares the recorded movement fields, the open screen and the held slot with the client's,
/// bit for bit.
fn state_difference(expected: &Map<String, Value>, client: &Client) -> Option<String> {
    let Some(predictor) = client.session.as_ref().and_then(Session::predictor) else {
        return Some("rust has no player".to_owned());
    };
    let s = &predictor.state;
    let mut out = Vec::new();
    for (key, actual) in [
        ("x", s.pos.x),
        ("y", s.pos.y),
        ("z", s.pos.z),
        ("vx", s.vel.x),
        ("vy", s.vel.y),
        ("vz", s.vel.z),
    ] {
        let want = expected[key].as_f64().expect(key);
        if want.to_bits() != actual.to_bits() {
            out.push(format!("{key}: java {want:?}, rust {actual:?}"));
        }
    }
    for (key, actual) in [
        ("yaw", s.yaw),
        ("pitch", s.pitch),
        ("fallDistance", s.fall_distance),
        ("moveForward", s.move_forward),
        ("moveStrafing", s.move_strafing),
    ] {
        let want = expected[key].as_f64().expect(key) as f32;
        if want.to_bits() != actual.to_bits() {
            out.push(format!("{key}: java {want:?}, rust {actual:?}"));
        }
    }
    for (key, actual) in [
        ("onGround", s.on_ground),
        ("sprinting", s.sprinting),
        ("sneaking", s.sneaking),
        ("flying", s.flying),
        ("collidedH", s.collided_horizontally),
    ] {
        let want = expected[key].as_bool().expect(key);
        if want != actual {
            out.push(format!("{key}: java {want}, rust {actual}"));
        }
    }
    let java_screen = &expected["screen"];
    match vanilla_screen_of(client) {
        Ok(actual) if java_screen.as_str() == actual => {}
        Ok(actual) => out.push(format!("screen: java {java_screen}, rust {actual:?}")),
        Err(name) => out.push(format!(
            "screen: java {java_screen}, rust {name} (no class)"
        )),
    }
    for (key, actual) in [
        ("sprintingTicksLeft", s.sprinting_ticks_left),
        ("jumpTicks", s.jump_ticks),
        ("slot", i32::from(client.held_slot())),
    ] {
        let want = expected[key].as_i64().expect(key);
        if want != i64::from(actual) {
            out.push(format!("{key}: java {want}, rust {actual}"));
        }
    }
    (!out.is_empty()).then(|| out.join("; "))
}

/// One recorded device event (`V17Scenario.Event.describe`).
#[derive(Debug, Clone, PartialEq)]
enum Event {
    /// A binding or named key going down or up ("+name", "-name").
    Key { name: String, down: bool },
    /// A typed key: its LWJGL code and the character it produced, pressed and released.
    Typed { code: i32, character: u32 },
    /// The pointer resting over a container slot, as the window's last draw found it.
    Hover(Option<u16>),
    /// A press and release over a slot, by its container slot number, or outside the window.
    Click {
        slot: Option<u16>,
        button: MouseButton,
    },
    /// A press over the first slot, the pointer over the others, the release over the last.
    Drag {
        slots: Vec<u16>,
        button: MouseButton,
    },
    /// A press and release at a GUI point (a screen button's centre, or any point).
    Point { at: (i32, i32), button: MouseButton },
    /// Wheel notches, + = up.
    Wheel(i32),
}

fn mouse_button(text: &str) -> Option<MouseButton> {
    Some(match text {
        "0" => MouseButton::Left,
        "1" => MouseButton::Right,
        "2" => MouseButton::Middle,
        _ => return None,
    })
}

impl Event {
    fn parse(event: &str) -> Option<Self> {
        if let Some(name) = event.strip_prefix('+') {
            return Some(Self::Key {
                name: name.to_owned(),
                down: true,
            });
        }
        if let Some(name) = event.strip_prefix('-') {
            return Some(Self::Key {
                name: name.to_owned(),
                down: false,
            });
        }
        let words: Vec<&str> = event.split(' ').collect();
        match words.as_slice() {
            ["type", code, character] => Some(Self::Typed {
                code: code.parse().ok()?,
                character: character.parse().ok()?,
            }),
            ["hover", "none"] => Some(Self::Hover(None)),
            ["hover", "slot", slot] => Some(Self::Hover(Some(slot.parse().ok()?))),
            ["wheel", notches] => Some(Self::Wheel(notches.parse().ok()?)),
            ["button", _id, "at", x, y] => Some(Self::Point {
                at: (x.parse().ok()?, y.parse().ok()?),
                button: MouseButton::Left,
            }),
            ["point", x, y, button] => Some(Self::Point {
                at: (x.parse().ok()?, y.parse().ok()?),
                button: mouse_button(button.strip_prefix('b')?)?,
            }),
            ["click", "outside", button] => Some(Self::Click {
                slot: None,
                button: mouse_button(button.strip_prefix('b')?)?,
            }),
            ["click", "slot", slot, button] => Some(Self::Click {
                slot: Some(slot.parse().ok()?),
                button: mouse_button(button.strip_prefix('b')?)?,
            }),
            _ => {
                let (what, button) = event.rsplit_once(" b")?;
                let slots = what.strip_prefix("drag [")?.strip_suffix(']')?;
                let slots = slots
                    .split(',')
                    .map(|slot| slot.trim().parse().ok())
                    .collect::<Option<Vec<u16>>>()?;
                Some(Self::Drag {
                    slots,
                    button: mouse_button(button)?,
                })
            }
        }
    }
}

/// The mouse button a recorded binding name is bound to, if it is a mouse binding.
fn binding_button(name: &str, settings: &GameSettings) -> Option<MouseButton> {
    match settings.keys.get(binding(name)?)?.binding() {
        Input::Mouse(0) => Some(MouseButton::Left),
        Input::Mouse(1) => Some(MouseButton::Right),
        Input::Mouse(2) => Some(MouseButton::Middle),
        _ => None,
    }
}

/// The shell's half of a replay: its input, its key bindings and the receipt sequence it hands
/// every device event.
struct Shell {
    input: InputState,
    settings: GameSettings,
    sequence: u64,
}

impl Shell {
    fn next_sequence(&mut self) -> u64 {
        self.sequence += 1;
        self.sequence
    }

    /// A key edge, as the shell delivers it: the raw event to the client first, then the edge to
    /// the bindings while the game takes input.
    fn key(&mut self, client: &mut Client, code: KeyCode, down: bool, typed: Option<char>) {
        let sequence = self.next_sequence();
        client.handle_raw_key_with_sequence(code, down, false, typed, sequence);
        if let Some(key) = self.input.on_key(code, down, false) {
            let allowed = ShellApp::game_input_allowed(client);
            self.settings
                .keys
                .set_state_when_input_allowed(key, down, allowed);
        }
    }

    /// A mouse button edge where the pointer is, as the shell delivers it.
    fn button(&mut self, client: &Client, button: MouseButton, down: bool) {
        let sequence = self.next_sequence();
        let key = self
            .input
            .on_mouse_button_with_sequence(button, down, sequence);
        let allowed = ShellApp::game_input_allowed(client);
        self.settings
            .keys
            .set_state_when_input_allowed(key, down, allowed);
    }

    /// One wheel event (one notch, as a standard wheel sends it).
    fn wheel(&mut self, up: bool) {
        let sequence = self.next_sequence();
        let notch = if up { 1.0 } else { -1.0 };
        self.input
            .on_scroll_with_sequence(MouseScrollDelta::LineDelta(0.0, notch), sequence);
    }
}

/// The shell frame's screen pass, as `ShellApp::frame` runs it with no diagnostic run, then what
/// the frame's render does to the screen ([`render`]).
fn screen_pass(client: &mut Client, input: &mut InputState) {
    if !client.queue_screen_input(input, WINDOW.0, WINDOW.1) {
        client.handle_screen_input(input, WINDOW.0, WINDOW.1);
    }
    render(client);
}

/// What the frame's render (`build_ui`) does to the open screen that its input relies on, after
/// the screen pass as in the shell. The book and the sign editor lay out their buttons there
/// (vanilla's `initGui` runs as `displayGuiScreen` installs the screen). A container draws
/// there, which is where its name field records the text metrics a click places the caret with;
/// it draws over the slot the recording last hovered, because the Java runner renders nothing,
/// so its hovered slot (`GuiContainer.theSlot`) changes only through a hover. A horse window
/// gets its horse's type there, which decides whether its armour slot takes horse armour.
fn render(client: &mut Client) {
    use mc_ui::screen_stack::Screen as _;
    super::v17_movement_oracle::sync_horse_window(client);
    let ctx = ScreenCtx::new(client.screen_resolution(WINDOW.0, WINDOW.1), 0.0);
    let hovered = match &client.ui {
        Ui::Container(screen) => Some(screen.hovered_slot()),
        _ => None,
    };
    let point = hovered.and_then(|slot| slot_point(client, slot, 0).ok());
    match &mut client.ui {
        Ui::Book(screen) => screen.init(&ctx, &client.assets.language),
        Ui::EditSign(screen) => screen.init(&ctx, &client.assets.language),
        Ui::Container(screen) => {
            if let Some(point) = point {
                screen.init(&ctx);
                screen.draw(
                    &mut mc_ui::widget::DrawList::new(),
                    &mut client.font,
                    &ctx,
                    point,
                );
            }
        }
        _ => {}
    }
}

/// The window pixel whose GUI cursor is `(x, y)`.
fn window_point(client: &Client, (x, y): (i32, i32)) -> Result<(f64, f64), String> {
    let resolution = client.screen_resolution(WINDOW.0, WINDOW.1);
    let px = (0..WINDOW.0).find(|&px| resolution.cursor_to_gui(f64::from(px), 0.0).0 == x);
    let py = px.and_then(|px| {
        (0..WINDOW.1).find(|&py| resolution.cursor_to_gui(f64::from(px), f64::from(py)).1 == y)
    });
    match (px, py) {
        (Some(px), Some(py)) => Ok((f64::from(px), f64::from(py))),
        _ => Err(format!("no window pixel for GUI point {x},{y}")),
    }
}

/// The GUI point at a slot's centre, `nudge` pixels to its right (still inside it), or off the
/// window's panel.
fn slot_point(client: &Client, slot: Option<u16>, nudge: i32) -> Result<(i32, i32), String> {
    let Some(id) = slot else {
        return Ok((2 + nudge, 2));
    };
    let (left, top, x, y) = match &client.ui {
        Ui::Container(screen) => {
            let slot = screen
                .container
                .slots()
                .iter()
                .find(|s| s.id == id)
                .ok_or_else(|| format!("no slot {id} in this window"))?;
            (screen.gui_left(), screen.gui_top(), slot.x, slot.y)
        }
        Ui::Creative(screen) => {
            use mc_ui::screens::container::creative::CreativeTab;
            use mc_ui::screens::container::creative_screen::CreativeSlot;
            // java: `ContainerCreative`'s slots are the tab's 45 cells, then the hotbar; the
            // inventory tab (`setCurrentCreativeTab`) swaps in the player's 45 slots, then the
            // destroy-item cell.
            let cell = match (screen.tab() == CreativeTab::Inventory, id) {
                (true, 45) => CreativeSlot::Trash,
                (true, id) => CreativeSlot::Player(id),
                (false, id) if id < 45 => CreativeSlot::Grid(id as u8),
                (false, id) => CreativeSlot::Player(36 + (id - 45)),
            };
            let (_, x, y) = screen
                .slot_rects()
                .into_iter()
                .find(|(slot, _, _)| *slot == cell)
                .ok_or_else(|| format!("no creative cell {cell:?} on this tab"))?;
            (screen.gui_left(), screen.gui_top(), x, y)
        }
        other => {
            return Err(format!(
                "a slot event with no container open ({})",
                other.name()
            ))
        }
    };
    Ok((left + x + 8 + nudge, top + y + 8))
}

/// A recorded hover at `point` (a slot's centre, or off the window's panel for none): the
/// pointer moves there and the open window draws once, which is where it finds its hovered slot
/// (vanilla's `drawScreen` sets `theSlot` the same way).
fn hover(client: &mut Client, shell: &mut Shell, point: (i32, i32)) -> Result<(), String> {
    use mc_ui::screen_stack::Screen as _;
    let (px, py) = window_point(client, point)?;
    shell.input.on_cursor_moved(px, py);
    let ctx = ScreenCtx::new(client.screen_resolution(WINDOW.0, WINDOW.1), 0.0);
    if let Ui::Container(screen) = &mut client.ui {
        screen.init(&ctx);
        screen.draw(
            &mut mc_ui::widget::DrawList::new(),
            &mut client.font,
            &ctx,
            point,
        );
    }
    Ok(())
}

/// A place the pointer goes (a GUI point) and the button edges that happen there.
type Part = ((i32, i32), Vec<(MouseButton, bool)>);

/// The places one recorded mouse event needs the pointer at, in order. A place after the first
/// is delivered in an iteration of its own.
fn mouse_parts(client: &Client, event: &Event) -> Result<Vec<Part>, String> {
    Ok(match event {
        Event::Click { slot, button } => {
            vec![(
                slot_point(client, *slot, 0)?,
                vec![(*button, true), (*button, false)],
            )]
        }
        Event::Point { at, button } => vec![(*at, vec![(*button, true), (*button, false)])],
        Event::Drag { slots, button } => {
            let (first, rest) = slots.split_first().ok_or("an empty drag")?;
            let mut at = slot_point(client, Some(*first), 0)?;
            let mut parts = vec![(at, vec![(*button, true)])];
            for slot in rest {
                // The recording's move events reach the window even within one slot; the shell's
                // only when the pointer moves, so a repeated slot is a move one pixel over in it.
                let mut point = slot_point(client, Some(*slot), 0)?;
                if point == at {
                    point = slot_point(client, Some(*slot), 1)?;
                }
                at = point;
                parts.push((at, Vec::new()));
            }
            parts
                .last_mut()
                .expect("a drag part")
                .1
                .push((*button, false));
            parts
        }
        _ => Vec::new(),
    })
}

/// What one recording's replay found.
#[derive(Debug)]
enum Outcome {
    Matched { frames: usize },
    Unsupported(String),
    Diverged(String),
}

/// What a replay compares.
#[derive(Debug, Clone, Copy)]
struct Checks {
    /// The local player's movement state, the open screen and the held slot, and the watched
    /// entities the recording reports.
    state: bool,
    /// The screens' events handled in the tick (off only in a negative control, which handles
    /// them in the frame, as the client used to).
    in_tick: bool,
}

const ALL: Checks = Checks {
    state: true,
    in_tick: true,
};

/// One iteration of the window loop with no tick, between two recorded frames: the packet drain,
/// the frame's screen pass and its render. Whatever it sends is the frame's.
fn render_only(
    client: &mut Client,
    shell: &mut Shell,
    camera: &mut Camera,
    to_net: &mut UnboundedReceiver<ToNet>,
    sent: &mut Vec<(Phase, Vec<u8>)>,
) {
    ShellApp::before_ticks(client, camera);
    sent.extend(drain_sent(to_net).into_iter().map(|w| (Phase::Frame, w)));
    screen_pass(client, &mut shell.input);
    sent.extend(drain_sent(to_net).into_iter().map(|w| (Phase::Frame, w)));
}

fn replay(name: &str) -> Option<Outcome> {
    replay_checked(name, ALL)
}

/// The replay itself, making the comparisons `checks` names.
fn replay_checked(name: &str, checks: Checks) -> Option<Outcome> {
    let path = recordings().join(format!("{name}.json"));
    let Some(recording) = read_json(&path) else {
        eprintln!("skip: no 1.8.9 recording {name}");
        return None;
    };
    let blobs: Vec<Vec<u8>> = recording["blobs"]
        .as_array()
        .expect("blobs")
        .iter()
        .map(|b| blob(b.as_str().expect("blob")))
        .collect();
    let sites = recording["sites"].as_array().expect("sites").clone();
    let frames = recording["frames"].as_array().expect("frames");
    let verbose = std::env::var_os("CROSS189_VERBOSE").is_some();
    let watched = watched_entities(name);

    let (mut client, _dir) = vanilla_client()?;
    client.screen_input.at_frame_time = !checks.in_tick;
    let (handle, to_game, mut to_net) = NetHandle::new_pair();
    let join = client.join_settings();
    client.session = Some(Session::new(handle, join));
    to_game
        .try_send(ToGame::Connected(mc_protocol::connection::LoginOutcome {
            uuid: uuid::Uuid::from_u128(LOCAL_UUID),
            username: "H1".into(),
            compression_threshold: None,
            encrypted: false,
        }))
        .expect("inbound channel");
    let mut camera = menu_camera();
    let mut shell = Shell {
        input: InputState::new(),
        settings: GameSettings::default(),
        sequence: 0,
    };
    let mut ticks = 0u64;
    let mut expected: Option<Map<String, Value>> = None;

    for (index, frame) in frames.iter().enumerate() {
        let at = |what: String| {
            let note = frame["note"].as_str().unwrap_or("");
            format!("{name} frame {index} ({note}): {what}")
        };
        match frame.get("player") {
            Some(Value::Object(delta)) => {
                let state = expected.get_or_insert_with(Map::new);
                for (k, v) in delta {
                    state.insert(k.clone(), v.clone());
                }
            }
            Some(Value::Null) => expected = None,
            _ => {}
        }

        // (1) the previous frame's render-time look.
        if let Some(look) = frame["look"].as_array() {
            if let Some(predictor) = client.session.as_mut().and_then(Session::predictor_mut) {
                predictor.state.yaw = look[0].as_f64().expect("yaw") as f32;
                predictor.state.pitch = look[1].as_f64().expect("pitch") as f32;
            }
        }
        // (2) the frame's events, in the recording's order.
        let mut events = Vec::new();
        for event in frame["events"].as_array().into_iter().flatten() {
            let text = event.as_str().expect("event");
            let Some(event) = Event::parse(text) else {
                return Some(Outcome::Unsupported(at(format!("event `{text}`"))));
            };
            events.push(event);
        }
        if !events.is_empty() {
            // `GuiContainer`'s double-click window reads the clock: 50 ms per tick, as recorded.
            if let Some(start) =
                std::time::Instant::now().checked_sub(std::time::Duration::from_millis(50 * ticks))
            {
                client.started = start;
            }
        }
        let mut sent = Vec::new();
        // Where the mouse events no screen pass has seen yet are: one at another place first gets
        // an iteration of its own, so each place's events keep their pointer.
        let mut pending: Option<(i32, i32)> = None;
        for event in &events {
            match event {
                Event::Key { name, down } => {
                    if let Some(button) = binding_button(name, &shell.settings) {
                        shell.button(&client, button, *down);
                        continue;
                    }
                    let code = named_key(name).or_else(|| {
                        let key = shell.settings.keys.get(binding(name)?)?.binding();
                        mc_render::input::keycode_of_lwjgl(key.to_lwjgl())
                    });
                    let Some(code) = code else {
                        return Some(Outcome::Unsupported(at(format!("key `{name}`"))));
                    };
                    shell.key(&mut client, code, *down, None);
                }
                Event::Typed { code, character } => {
                    let Some(key) = mc_render::input::keycode_of_lwjgl(*code) else {
                        return Some(Outcome::Unsupported(at(format!("key code {code}"))));
                    };
                    // LWJGL reports character 0 for a key that types nothing (an arrow).
                    let typed = char::from_u32(*character).filter(|c| *c != '\0');
                    shell.key(&mut client, key, true, typed);
                    shell.key(&mut client, key, false, None);
                }
                Event::Wheel(notches) => {
                    for _ in 0..notches.unsigned_abs() {
                        shell.wheel(*notches > 0);
                    }
                }
                Event::Hover(slot) => {
                    let point = match slot_point(&client, *slot, 0) {
                        Ok(point) => point,
                        Err(why) => return Some(Outcome::Unsupported(at(why))),
                    };
                    if pending.is_some_and(|at| at != point) {
                        render_only(&mut client, &mut shell, &mut camera, &mut to_net, &mut sent);
                        pending = None;
                    }
                    if let Err(why) = hover(&mut client, &mut shell, point) {
                        return Some(Outcome::Unsupported(at(why)));
                    }
                }
                _ => {
                    let parts = match mouse_parts(&client, event) {
                        Ok(parts) => parts,
                        Err(why) => return Some(Outcome::Unsupported(at(why))),
                    };
                    for (point, edges) in parts {
                        if pending.is_some_and(|at| at != point) {
                            render_only(
                                &mut client,
                                &mut shell,
                                &mut camera,
                                &mut to_net,
                                &mut sent,
                            );
                        }
                        let (px, py) = match window_point(&client, point) {
                            Ok(pixel) => pixel,
                            Err(why) => return Some(Outcome::Unsupported(at(why))),
                        };
                        shell.input.on_cursor_moved(px, py);
                        for (button, down) in edges {
                            shell.button(&client, button, down);
                        }
                        pending = Some(point);
                    }
                }
            }
        }

        // (3) the frame's packets reach the channel; (4) its iteration.
        for packet in frame["inbound"].as_array().into_iter().flatten() {
            let wire = &blobs[packet["blob"].as_u64().expect("blob") as usize];
            let packet = decode_inbound(wire);
            // The network task echoes a keep-alive on arrival and never hands it to the game
            // (`net/task.rs`, vanilla's `handleKeepAlive` on the Netty thread).
            if let S2CPlay::KeepAlive(keep_alive) = &packet {
                let echo = C2SPlay::KeepAlive(c2s::KeepAlive { key: keep_alive.id });
                sent.push((Phase::Pre, encode_outbound(&echo)));
                continue;
            }
            to_game
                .try_send(ToGame::Packet(packet))
                .expect("inbound channel");
        }
        ShellApp::before_ticks(&mut client, &mut camera);
        sent.extend(drain_sent(&mut to_net).into_iter().map(|w| (Phase::Pre, w)));
        let mut per_tick = Vec::new();
        for _ in 0..frame["ticks"].as_u64().expect("ticks") {
            ticks += 1;
            ShellApp::tick(
                &mut client,
                &mut TickCtx {
                    input: &mut shell.input,
                    settings: &mut shell.settings,
                    camera: &mut camera,
                    tick: ticks,
                },
            );
            let tick = drain_sent(&mut to_net);
            sent.extend(tick.iter().cloned().map(|w| (Phase::Tick, w)));
            per_tick.push(tick);
        }
        screen_pass(&mut client, &mut shell.input);
        sent.extend(
            drain_sent(&mut to_net)
                .into_iter()
                .map(|w| (Phase::Frame, w)),
        );

        let java = recorded_packets(frame, &sites);
        if verbose {
            let show = |list: &[(Phase, Vec<u8>)]| -> Vec<String> {
                list.iter()
                    .map(|(p, w)| format!("{p:?} {}", hex(w)))
                    .collect()
            };
            eprintln!(
                "[{name} {index}] java {:?}\n    rust {:?}",
                show(&java),
                show(&sent)
            );
        }
        if let Some(what) = packet_difference(&java, &sent, &per_tick) {
            return Some(Outcome::Diverged(at(what)));
        }
        if checks.state {
            if let Some(expected) = &expected {
                if let Some(what) = state_difference(expected, &client) {
                    return Some(Outcome::Diverged(at(what)));
                }
                if let Some(what) = entities_difference(expected, &client, &watched) {
                    return Some(Outcome::Diverged(at(what)));
                }
            }
        }
    }
    Some(Outcome::Matched {
        frames: frames.len(),
    })
}

fn check(name: &str) {
    match replay(name) {
        None => {}
        Some(Outcome::Matched { frames }) => println!("{name}: {frames} frames match"),
        Some(Outcome::Unsupported(why)) => panic!("{name} cannot be replayed: {why}"),
        Some(Outcome::Diverged(why)) => panic!("{why}"),
    }
}

/// One test per recording the client replays; each must match every frame.
macro_rules! matched_recordings {
    ($($name:ident),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                check(stringify!($name));
            }
        )*

        /// The recordings listed above, for `every_recording_is_accounted_for`.
        const MATCHED: &[&str] = &[$(stringify!($name)),*];
    };
}

matched_recordings!(
    boat_border,
    boat_corrections,
    boat_dead,
    boat_destroyed,
    boat_drops,
    boat_edge_chunk,
    boat_entities,
    boat_hits,
    boat_items,
    boat_launched,
    boat_mounts,
    boat_pistons,
    boat_rider,
    boat_riders,
    boat_slides,
    boat_slime,
    boat_stand,
    boat_void,
    boat_waters,
    boat_webs,
    book_write_and_sign,
    chat_typed_and_sent,
    combat_block_hit,
    combat_click_order,
    combat_creative_reach,
    combat_dying_target,
    combat_dying_target_status3,
    combat_entity_right_click,
    combat_miss_penalty,
    combat_mob_right_click,
    combat_pick_before_packets,
    combat_reach_block_behind,
    combat_remote_player_moves,
    combat_sprint_hits_wtap,
    combat_target_choice,
    combat_while_riding,
    creative_pick_and_drop,
    drop_item_and_stack,
    focus_dig_while_blocking,
    focus_miss_cooldown,
    focus_reach_entity_3blocks,
    focus_server_window_mid_dig,
    hotbar_keys_wheel_server,
    inventory_clicks_drags,
    inventory_middle_drag,
    inventory_middle_drag_after_right_drag,
    move_knockback_setbacks,
    move_sprint_gates,
    move_sprint_timeout,
    net_join_terrain_screen,
    net_keepalive_transactions_zero_tick,
    net_respawn_and_death,
    ride_horse,
    screen_inventory_hover_keys,
    screen_key_and_click_one_tick,
    sign_place_and_write,
    use_eat_and_bow,
    use_rod_throwables_potions,
    window_beacon,
    window_chest,
    window_crafting_table,
    window_enchanting,
    window_furnace,
);

/// Replays `name`: it must diverge at exactly `frame`, the difference starting with `what`.
#[allow(dead_code)] // called by `left_out_recordings!`'s rows: none while every recording matches
fn check_left_out(name: &str, frame: usize, what: &str, why: &str) {
    let Some(outcome) = replay(name) else {
        return;
    };
    let at = format!("{name} frame {frame} (");
    match &outcome {
        Outcome::Diverged(found)
            if found.starts_with(&at) && found.contains(&format!("): {what}")) =>
        {
            println!("{name} left out ({why}): {found}");
        }
        _ => panic!(
            "{name} is pinned to diverge at frame {frame} with `{what}` ({why}), not {outcome:?}: \
             move the row, or the recording into `matched_recordings!`"
        ),
    }
}

/// The recordings the client does not match today, each pinned at the frame where it diverges
/// and why. A row must diverge at exactly its frame, so a regression in the frames before it
/// fails here, and so does a fix that makes the recording match: it then goes into
/// `matched_recordings!`.
macro_rules! left_out_recordings {
    ($($test:ident => $name:literal, $frame:literal, $what:literal, $why:literal;)*) => {
        $(
            #[test]
            fn $test() {
                check_left_out($name, $frame, $what, $why);
            }
        )*

        /// The recordings pinned above, for `every_recording_is_accounted_for`.
        const LEFT_OUT: &[&str] = &[$($name),*];
    };
}

left_out_recordings!();

/// Every recording in the committed folder is in `matched_recordings!` or pinned in
/// `left_out_recordings!`, never both, and every name listed has a recording: a missing file
/// fails here instead of its row printing `skip:`.
#[test]
fn every_recording_is_accounted_for() {
    let mut names: Vec<String> = std::fs::read_dir(RECORDINGS)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let name = e.ok()?.file_name().into_string().ok()?;
            Some(name.strip_suffix(".json")?.to_owned())
        })
        .collect();
    if names.is_empty() {
        eprintln!("skip: no 1.8.9 recordings");
        return;
    }
    names.sort();
    for name in &names {
        let listed = MATCHED.contains(&name.as_str());
        let pinned = LEFT_OUT.contains(&name.as_str());
        assert!(!(listed && pinned), "{name} is both listed and pinned");
        assert!(listed || pinned, "{name} is neither listed nor pinned");
    }
    for name in MATCHED.iter().chain(LEFT_OUT) {
        assert!(names.iter().any(|n| n == name), "{name} has no recording");
    }
}

/// The tick is what puts a screen's click before the tick's movement packet: handled in the
/// frame, as the client used to handle a 1.8.9 session's screens, the inventory recording's first
/// click leaves after the movement packet of the tick vanilla sends it in, outside the tick (in
/// the tick, the whole recording matches: `inventory_clicks_drags`).
#[test]
fn screen_events_handled_in_the_frame_leave_after_the_tick() {
    let in_frame = Checks {
        in_tick: false,
        ..ALL
    };
    match replay_checked("inventory_clicks_drags", in_frame) {
        None => {}
        Some(Outcome::Diverged(why)) => {
            assert!(why.contains("Frame"), "{why}");
            println!("handled in the frame: {why}");
        }
        Some(other) => panic!("a click handled in the frame must diverge: {other:?}"),
    }
}

/// Replays every recording in the folder and prints what each one does; asserts nothing beyond
/// the list above. `CROSS189_ALL=1` runs it.
#[test]
fn report_every_recording() {
    if std::env::var_os("CROSS189_ALL").is_none() {
        return;
    }
    let mut names: Vec<String> = std::fs::read_dir(recordings())
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let name = e.ok()?.file_name().into_string().ok()?;
            Some(name.strip_suffix(".json")?.to_owned())
        })
        .collect();
    names.sort();
    for name in names {
        println!("{name}: {:?}", replay(&name));
    }
}
