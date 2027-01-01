//! The 1.7.10 movement differential oracle, client level.
//!
//! `tests/fixtures/v17_oracle/java17/` holds recordings of the real 1.7.10 client
//! (`Minecraft.runTick` run headless over the real 1.7.10 network stack, `javaref/V17OracleRef`):
//! per frame the inbound packets (protocol-5 wire bytes, in each recording's own `blobs` table),
//! the device events, every serverbound packet's bytes and the local player's state after the
//! frame.
//!
//! This replays them through the real Rust client in 1.7.10 mode, the way the shell drives it:
//! the render-time look on the predictor, device edges through
//! `KeyBindings::set_state_when_input_allowed` gated by `ShellApp::game_input_allowed`, the
//! inbound packets decoded with the protocol-5 decoder into the network channel (the keep-alive
//! and disconnect are the network task's), `ShellApp::before_ticks`, then `ShellApp::tick` for
//! each of the frame's ticks, whose 1.7.10 drain applies the packets inside the tick. A wheel
//! notch is a scroll event of the client's input before the ticks, which the frame's first tick
//! reads, as java17's tick reads its LWJGL wheel event.
//!
//! Compared after every frame, exactly: the local player's movement state (`x`, the box bottom
//! `y`, `z`, the eye `posY`, motion, rotation, the ground, sprint, sneak, flight and collision
//! flags, `fallDistance`, `sprintingTicksLeft`, `moveForward`/`moveStrafing`, `jumpTicks`), and
//! the movement packets in order and byte for byte: `sendMotionUpdates`' C0B sneak and sprint
//! edges and C03..C06, and the C06 that answers an S08. The other packets are compared by the
//! interaction oracle and by the outbound check below.
//!
//! # The outbound check
//!
//! [`replay_outbound`] compares the **whole** serverbound stream instead: every packet the game
//! thread sends, in order and byte for byte as the 1.7.10 network task writes it (a packet built
//! in its protocol-5 form as it is, a 1.8.9 one through `C2SPlay5::from_v47`), tick by tick.
//! Every one of them must leave inside a tick, as all of vanilla 1.7.10's game-thread sends do
//! (`runTick`); only the network thread's keep-alive echo (the recording's `net` phase) is left
//! out, since the network task, not the game, answers it. Two recorded differences are not
//! compared byte for byte: the `MC|Brand` text (Aero against vanilla; the channel is compared),
//! and the order inside a drag's run of per-slot C0E packets, which vanilla takes from a
//! `HashSet` (compared as a set, with the run's transaction numbers in rising order). Screen
//! events (`click slot`, `click outside`, `drag`, a `point` or a screen `button` clicked, Escape,
//! typed keys with their characters and the other keys a screen reads, the pointer resting over
//! a slot) go through the shell frame's screen pass before the frame's ticks, as `ShellApp::frame`
//! runs it (which in 1.7.10 mode queues them), and `ShellApp::tick`'s screen phase handles them.
//! A packet the 1.7.10 conversion refuses fails the replay: every 1.7.10 send site builds its own
//! packet.
//!
//! Every recording is in each check's list, or pinned for that check in `left_out_recordings!` at
//! the frame where the client diverges today, with the cause.
//!
//! Skips (prints `skip:`) without the vanilla jar (`MC_JARS_DIR`) or the recordings.
//! `V17_VERBOSE=1` prints every frame's packets.

use std::fmt::Write as _;

use super::*;

use crate::net::channel::NetHandle;
use crate::net::{ToGame, ToNet};
use mc_protocol::v5::{C2SPlay5, S2CPlay5, V5Ctx};
use mc_protocol::PacketBuffer;
use mc_render::input::keys;
use mc_render::{ShellApp, TickCtx};
use mc_version::GameVersion;
use serde_json::{Map, Value};
use tokio::sync::mpsc::UnboundedReceiver;
use winit::event::MouseButton;

const RECORDINGS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/v17_oracle/java17"
);
/// The scenarios the recordings were made from (`V17Scenario`).
const SCENARIOS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/v17_oracle/scenarios"
);
/// The recording harness's local profile (`V17OracleRef`, the same as the 1.8.9 oracle's).
const LOCAL_UUID: u128 = 0x4831_f00d_0000_3000_8000_0000_0000_0001;

/// The recordings' binding names (`V17Scenario.BINDINGS`) as the client's key bindings.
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

/// A vanilla-configured client: the real assets, and the mods that change packets off (Modern
/// Keybinds, 1.7 Animations with its "Using items stops mining", and Quick Respawn, whose
/// Respawn takes a click in the death screen's first second), XP Orb Fix off (it changes how
/// the client moves XP orbs) and HitFix off (it applies packets in the frame too).
fn vanilla_client() -> Option<(Client, tempfile::TempDir)> {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join(mc_mods::SETTINGS_FILE_NAME),
        r#"{"format":1,"mods":{"old_animations":{"enabled":false},"quick_respawn":{"enabled":false},"hitfix":{"enabled":false}}}"#,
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
    for id in ["modern_keybinds", "xp_orb_fix"] {
        client.mods.settings.set_built_in(id, false);
    }
    Some((client, dir))
}

fn decode_inbound(wire: &[u8]) -> S2CPlay5 {
    let mut buf = PacketBuffer::from_slice(wire);
    let id = buf.read_varint().expect("inbound packet id");
    let packet = S2CPlay5::read(id, &mut buf)
        .unwrap_or_else(|error| panic!("cannot decode inbound 0x{id:02X}: {error:?}"));
    assert_eq!(
        buf.remaining(),
        0,
        "inbound 0x{id:02X} left bytes undecoded"
    );
    packet
}

/// One serverbound packet as the 1.7.10 network task writes it.
#[derive(Debug, Clone)]
struct Sent {
    /// The packet in its protocol-5 form.
    packet: C2SPlay5,
    /// Built in that form by the client (`ToNet::SendV5`), not converted from 1.8.9's.
    built: bool,
}

impl Sent {
    /// The frame the recordings hold: VarInt id, then the body.
    fn wire(&self) -> Vec<u8> {
        let mut buf = PacketBuffer::new();
        buf.write_varint(self.packet.id());
        self.packet.write(&mut buf);
        buf.finish_write().expect("a sent packet encodes");
        buf.as_slice().to_vec()
    }

    /// `sendMotionUpdates`' packets: C03..C06 and the C0B sneak and sprint edges.
    fn is_movement(&self) -> bool {
        match &self.packet {
            C2SPlay5::Player(_)
            | C2SPlay5::PlayerPosition(_)
            | C2SPlay5::PlayerLook(_)
            | C2SPlay5::PlayerPositionAndLook(_) => true,
            C2SPlay5::EntityAction(action) => matches!(action.action_id, 1 | 2 | 4 | 5),
            _ => false,
        }
    }
}

/// Everything queued for the network task since the last drain, in order, as the 1.7.10 task
/// sends it: a `ToNet::SendV5` as built, a `ToNet::Send` through `C2SPlay5::from_v47` with the
/// player's entity id (`net/task_v5.rs`). The task never sends a packet the conversion refuses;
/// here one is an error, since a 1.7.10 send site that reaches the conversion with a packet it
/// refuses has not built its own.
fn drain_sent(to_net: &mut UnboundedReceiver<ToNet>, entity_id: i32) -> Result<Vec<Sent>, String> {
    let mut sent = Vec::new();
    while let Ok(message) = to_net.try_recv() {
        match message {
            ToNet::SendV5(packet) => sent.push(Sent {
                packet,
                built: true,
            }),
            ToNet::Send(packet) => match C2SPlay5::from_v47(&packet, &V5Ctx { entity_id }) {
                Ok(packet) => sent.push(Sent {
                    packet,
                    built: false,
                }),
                Err(error) => {
                    return Err(format!(
                        "the 1.7.10 conversion refused {packet:?} ({error:?})"
                    ))
                }
            },
            ToNet::Disconnect => {}
        }
    }
    Ok(sent)
}

/// The movement packets among `sent`, as wire hex: the built ones, and a converted C03 or C05,
/// whose layout both protocols share (the riding tick's C05, java17
/// `EntityClientPlayerMP.onUpdate`). A converted C04 or C06 never carries the 1.7.10 stance.
fn movement_hex<'a>(sent: impl IntoIterator<Item = &'a Sent>) -> Vec<String> {
    sent.into_iter()
        .filter(|s| {
            s.is_movement()
                && (s.built || matches!(s.packet, C2SPlay5::Player(_) | C2SPlay5::PlayerLook(_)))
        })
        .map(|s| hex(&s.wire()))
        .collect()
}

/// The recording's movement packets of one frame, as wire hex.
fn recorded_movement(frame: &Value) -> Vec<String> {
    frame["sent"]
        .as_array()
        .map(|sent| {
            sent.iter()
                .filter(|s| match s["p"]["kind"].as_str() {
                    Some(
                        "C03PacketPlayer"
                        | "C04PacketPlayerPosition"
                        | "C05PacketPlayerLook"
                        | "C06PacketPlayerPosLook",
                    ) => true,
                    Some("C0BPacketEntityAction") => matches!(
                        s["p"]["action"].as_str(),
                        Some(
                            "START_SNEAKING"
                                | "STOP_SNEAKING"
                                | "START_SPRINTING"
                                | "STOP_SPRINTING"
                        )
                    ),
                    _ => false,
                })
                .map(|s| s["hex"].as_str().expect("hex").to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// The window the screen events are aimed in.
const WINDOW: (u32, u32) = (854, 480);

/// One recorded screen event (`V17Scenario`'s `click`, `drag`, `point` and `button` steps).
#[derive(Debug, Clone, PartialEq)]
enum ScreenEvent {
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
    /// A press and release at a GUI point: a screen button's centre, a creative tab, a text
    /// field, an enchanting option.
    Point {
        gui: (i32, i32),
        button: MouseButton,
    },
}

impl ScreenEvent {
    fn parse(event: &str) -> Option<Self> {
        // `button <id> at <x> <y>`: the recording's left click at that button's centre.
        if let Some(at) = event
            .strip_prefix("button ")
            .and_then(|rest| rest.split_once(" at "))
            .map(|(_, at)| at)
        {
            let (x, y) = at.split_once(' ')?;
            return Some(Self::Point {
                gui: (x.parse().ok()?, y.parse().ok()?),
                button: MouseButton::Left,
            });
        }
        let (what, button) = event.rsplit_once(" b")?;
        let button = match button {
            "0" => MouseButton::Left,
            "1" => MouseButton::Right,
            "2" => MouseButton::Middle,
            _ => return None,
        };
        if let Some(at) = what.strip_prefix("point ") {
            let (x, y) = at.split_once(' ')?;
            return Some(Self::Point {
                gui: (x.parse().ok()?, y.parse().ok()?),
                button,
            });
        }
        if what == "click outside" {
            return Some(Self::Click { slot: None, button });
        }
        if let Some(slot) = what.strip_prefix("click slot ") {
            let slot = slot.parse().ok()?;
            return Some(Self::Click {
                slot: Some(slot),
                button,
            });
        }
        let slots = what.strip_prefix("drag [")?.strip_suffix(']')?;
        let slots = slots
            .split(',')
            .map(|slot| slot.trim().parse().ok())
            .collect::<Option<Vec<u16>>>()?;
        Some(Self::Drag { slots, button })
    }
}

/// The shell frame's screen pass, as `ShellApp::frame` runs it with no diagnostic run (a test in
/// `app/send_sites_v5.rs` holds the frame to these lines): in 1.7.10 mode it queues the events
/// for the tick's screen phase, unless the replay's `Checks::in_tick` is off (a negative control).
fn screen_pass(client: &mut Client, input: &mut InputState) {
    if !client.queue_screen_input(input, WINDOW.0, WINDOW.1) {
        client.handle_screen_input(input, WINDOW.0, WINDOW.1);
    }
}

/// The window pixel whose GUI cursor is `(x, y)`, for `Client::handle_screen_input`.
fn window_point(client: &Client, (x, y): (i32, i32)) -> Option<(f64, f64)> {
    let resolution = client.screen_resolution(WINDOW.0, WINDOW.1);
    let px = (0..WINDOW.0).find(|&px| resolution.cursor_to_gui(f64::from(px), 0.0).0 == x)?;
    let py =
        (0..WINDOW.1).find(|&py| resolution.cursor_to_gui(f64::from(px), f64::from(py)).1 == y)?;
    Some((f64::from(px), f64::from(py)))
}

/// Where a recorded click lands: a slot's centre, `nudge` GUI pixels to the right (still inside
/// the slot), or a point off the window panel.
fn screen_target(client: &Client, slot: Option<u16>, nudge: i32) -> Result<(f64, f64), String> {
    let gui = match (&client.ui, slot) {
        (Ui::Container(_) | Ui::Creative(_), None) => (2 + nudge, 2),
        (Ui::Container(screen), Some(id)) => {
            let slot = screen
                .container
                .slots()
                .iter()
                .find(|s| s.id == id)
                .ok_or_else(|| format!("no slot {id} in this window"))?;
            (
                screen.gui_left() + slot.x + 8 + nudge,
                screen.gui_top() + slot.y + 8,
            )
        }
        (Ui::Creative(screen), Some(id)) => {
            let (x, y) = creative_slot_position(screen, id)
                .ok_or_else(|| format!("no slot {id} in the creative screen"))?;
            (screen.gui_left() + x + 8 + nudge, screen.gui_top() + y + 8)
        }
        _ => return Err("a click with no container screen open".to_owned()),
    };
    window_point(client, gui).ok_or_else(|| format!("no window pixel for {gui:?}"))
}

/// A recorded creative-screen slot number's cell, window-relative. java:
/// `GuiContainerCreative.ContainerCreative` numbers the tab's 45 cells and then the hotbar
/// (45..=53); the inventory tab numbers the player container's slots (0..=44) and then the
/// destroy-item cell (45).
fn creative_slot_position(
    screen: &mc_ui::screens::container::CreativeScreen,
    id: u16,
) -> Option<(i32, i32)> {
    use mc_ui::screens::container::creative::CreativeTab;
    use mc_ui::screens::container::creative_screen::CreativeSlot;
    let cell = match (screen.tab() == CreativeTab::Inventory, id) {
        (true, 0..=44) => CreativeSlot::Player(id),
        (true, 45) => CreativeSlot::Trash,
        (false, 0..=44) => CreativeSlot::Grid(u8::try_from(id).ok()?),
        (false, 45..=53) => CreativeSlot::Player(36 + id - 45),
        _ => return None,
    };
    screen
        .slot_rects()
        .into_iter()
        .find(|(slot, ..)| *slot == cell)
        .map(|(_, x, y)| (x, y))
}

/// The frame's render of an open container with the pointer at window pixel `at`: like java17
/// `GuiContainer.drawScreen`, the client's draw is where the slot under the pointer becomes the
/// hovered one, which the keys a container reads (number keys, drop, pick) act on.
fn render_container(client: &mut Client, at: (f64, f64)) {
    use mc_ui::screen_stack::Screen as _;
    let resolution = client.screen_resolution(WINDOW.0, WINDOW.1);
    let mouse = resolution.cursor_to_gui(at.0, at.1);
    let ctx = ScreenCtx::new(resolution, 0.0);
    if let Ui::Container(screen) = &mut client.ui {
        screen.init(&ctx);
        screen.draw(&mut DrawList::new(), &mut client.font, &ctx, mouse);
    }
}

/// The frame's render laying out an open sign editor or book: their buttons get their places at
/// the client's draw (vanilla's `initGui` runs when the screen is shown), and the shell draws a
/// frame before any later click can reach them.
fn layout_screen(client: &mut Client) {
    let ctx = ScreenCtx::new(client.screen_resolution(WINDOW.0, WINDOW.1), 0.0);
    match &mut client.ui {
        Ui::EditSign(screen) => screen.init(&ctx, &client.assets.language),
        Ui::Book(screen) => screen.init(&ctx, &client.assets.language),
        _ => {}
    }
}

/// The frame's horse preview feeding an open horse window its horse's type, which decides
/// whether the armour slot takes horse armour (`EntityHorse.canWearArmor`, the tracked horse's
/// watched type); the shell's render does it (`refresh_inventory_preview_live`) before any later
/// click can reach the window. The 1.8.9 cross oracle's render does it too.
pub(super) fn sync_horse_window(client: &mut Client) {
    let Ui::Container(screen) = &client.ui else {
        return;
    };
    let Some(horse_id) = screen.horse_entity_id() else {
        return;
    };
    let horse_type = client.session.as_ref().and_then(|session| {
        let state = session.state();
        state
            .entities
            .get(horse_id)?
            .with_watched(&state.world, |watched| watched.horse())
            .flatten()
            .map(|horse| horse.horse_type)
    });
    if let (Some(horse_type), Ui::Container(screen)) = (horse_type, &mut client.ui) {
        screen.container.set_horse_can_wear_armor(horse_type == 0);
    }
}

/// One screen event through the screen pass, as the shell delivers it: the pointer at the
/// target, the press, the pointer over each further slot, the release.
fn play_screen_event(
    client: &mut Client,
    input: &mut InputState,
    event: &ScreenEvent,
) -> Result<(), String> {
    // The newly opened window's layout (`initGui`) first.
    screen_pass(client, input);
    layout_screen(client);
    sync_horse_window(client);
    let (slots, button) = match event {
        ScreenEvent::Click { slot, button } => (vec![*slot], *button),
        ScreenEvent::Drag { slots, button } => (slots.iter().copied().map(Some).collect(), *button),
        ScreenEvent::Point { gui, button } => {
            let at =
                window_point(client, *gui).ok_or_else(|| format!("no window pixel for {gui:?}"))?;
            input.on_cursor_moved(at.0, at.1);
            // A text field places its caret from the metrics its last draw recorded (the anvil's
            // name field), and the shell draws a frame with the pointer there first.
            render_container(client, at);
            input.on_mouse_button(*button, true);
            screen_pass(client, input);
            input.on_mouse_button(*button, false);
            screen_pass(client, input);
            return Ok(());
        }
    };
    let (first, rest) = slots.split_first().ok_or("an empty drag")?;
    let mut at = screen_target(client, *first, 0)?;
    input.on_cursor_moved(at.0, at.1);
    input.on_mouse_button(button, true);
    screen_pass(client, input);
    for slot in rest {
        // The recording's move events reach the screen even within one slot; the shell's only
        // when the pointer moves, so a repeated slot is a move one pixel over inside it.
        let mut point = screen_target(client, *slot, 0)?;
        if point == at {
            point = screen_target(client, *slot, 1)?;
        }
        at = point;
        input.on_cursor_moved(at.0, at.1);
        screen_pass(client, input);
    }
    input.on_mouse_button(button, false);
    screen_pass(client, input);
    Ok(())
}

/// One recorded packet in the outbound check's form: wire hex, with the `MC|Brand` text cut off
/// after its channel.
fn comparable(wire: &[u8]) -> String {
    let mut buf = PacketBuffer::from_slice(wire);
    if buf.read_varint().ok() == Some(0x17)
        && buf.read_string(20).ok().as_deref() == Some("MC|Brand")
    {
        let channel_end = wire.len() - buf.remaining();
        return hex(&wire[..channel_end]);
    }
    hex(wire)
}

/// A drag's per-slot packet: C0E mode 5 with button 1, 5 or 9.
fn is_drag_slot(wire: &[u8]) -> bool {
    wire.len() > 7 && wire[0] == 0x0E && wire[7] == 5 && matches!(wire[4], 1 | 5 | 9)
}

/// A frame's packets with each run of drag slots made order-free: sorted by slot, the run's
/// transaction numbers given back in rising order (vanilla iterates a `HashSet` there).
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
    packets.iter().map(|p| comparable(p)).collect()
}

/// The recording's game-thread packets of one frame, one list per tick: every packet but the
/// network thread's (`net`), split after each tick's movement packet: C03..C06, or a riding
/// tick's C05 and C0C (java17 `EntityClientPlayerMP.onUpdate`).
fn recorded_ticks(frame: &Value, sites: &[Value]) -> Vec<Vec<Vec<u8>>> {
    let game: Vec<Vec<u8>> = frame["sent"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|sent| {
            sites[sent["at"].as_u64().expect("site") as usize][0]
                .as_str()
                .expect("phase")
                != "net"
        })
        .map(|sent| unhex(sent["hex"].as_str().expect("hex")))
        .collect();
    let mut ticks = vec![Vec::new()];
    for (index, wire) in game.iter().enumerate() {
        let steer_next = game.get(index + 1).is_some_and(|next| next[0] == 0x0C);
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

/// The outbound check of one frame: nothing outside a tick, then the frame's packets in order
/// and, when the frame ran several ticks, tick by tick.
fn outbound_difference(
    frame: &Value,
    sites: &[Value],
    outside: &[Sent],
    ticks: &[Vec<Sent>],
) -> Option<String> {
    if !outside.is_empty() {
        let kinds: Vec<String> = outside.iter().map(|s| hex(&s.wire())).collect();
        return Some(format!("sent outside a tick: {kinds:?}"));
    }
    let rust: Vec<Vec<Vec<u8>>> = ticks
        .iter()
        .map(|tick| tick.iter().map(Sent::wire).collect())
        .collect();
    let java = recorded_ticks(frame, sites);
    let flat = |ticks: &[Vec<Vec<u8>>]| canonical(ticks.concat());
    if flat(&java) != flat(&rust) {
        return Some(format!(
            "packets\n    java {:?}\n    rust {:?}",
            flat(&java),
            flat(&rust)
        ));
    }
    // The same packets in the same order: the tick each one left in must match too. A recorded
    // tick that ends without a movement packet cannot be told apart, so only a full split is
    // compared.
    let rust_split: Vec<Vec<Vec<u8>>> = rust.into_iter().filter(|t| !t.is_empty()).collect();
    if java.len() == rust_split.len() {
        for (index, (java, rust)) in java.iter().zip(&rust_split).enumerate() {
            if canonical(java.clone()) != canonical(rust.clone()) {
                return Some(format!("tick {index} of the frame holds other packets"));
            }
        }
    }
    None
}

/// Compares the recorded movement fields with the client's player, bit for bit.
fn state_difference(expected: &Map<String, Value>, client: &Client) -> Option<String> {
    let Some(predictor) = client.session.as_ref().and_then(Session::predictor) else {
        return Some("rust has no player".to_owned());
    };
    let Some(v5) = predictor.v5() else {
        return Some("the player is not a 1.7.10 one".to_owned());
    };
    let s = &predictor.state;
    let mut out = Vec::new();
    for (key, actual) in [
        ("x", s.pos.x),
        ("y", s.aabb().min.y),
        ("z", s.pos.z),
        ("posY", v5.pos_y()),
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
    for (key, actual) in [
        ("sprintingTicksLeft", s.sprinting_ticks_left),
        ("jumpTicks", s.jump_ticks),
    ] {
        let want = expected[key].as_i64().expect(key);
        if want != i64::from(actual) {
            out.push(format!("{key}: java {want}, rust {actual}"));
        }
    }
    (!out.is_empty()).then(|| out.join("; "))
}

/// The scenario's watched entity ids (`watchEntities`), in the order the recording reports them
/// after every frame (`entities`). Empty when the scenario watches none.
pub(super) fn watched_entities(name: &str) -> Vec<i32> {
    let path = std::path::Path::new(SCENARIOS).join(format!("{name}.json"));
    read_json(&path)
        .and_then(|scenario| {
            scenario["watchEntities"].as_array().map(|ids| {
                ids.iter()
                    .map(|id| i32::try_from(id.as_i64().expect("an entity id")).expect("an id"))
                    .collect()
            })
        })
        .unwrap_or_default()
}

/// Compares the recorded watched entities with the client's, bit for bit: `x` and `z` (`posX`,
/// `posZ`), the box bottom `y`, the motion, the rotation (`rotationYaw`, `rotationPitch`: a
/// saddled horse takes its rider's, java17 `EntityHorse.moveEntityWithHeading:1187-1190`), the
/// ground flag and the rider (`riddenByEntity`, the local player included); an entity the
/// recording has no record of must be absent too, and the recording must report exactly the
/// watched entities. One that died in its own update (`dead`) Java goes on reporting as it died,
/// from its id map: the client has none of it, or that one. The 1.8.9 oracle compares its
/// recordings' entities with it too.
pub(super) fn entities_difference(
    expected: &Map<String, Value>,
    client: &Client,
    ids: &[i32],
) -> Option<String> {
    let recorded = expected.get("entities")?.as_array()?;
    let session = client.session.as_ref()?;
    let v5 = session.version().is_1_7_10();
    let state = session.state();
    let world = &state.world;
    let mut out = Vec::new();
    if recorded.len() != ids.len() {
        out.push(format!(
            "java records {} entities, the scenario watches {}",
            recorded.len(),
            ids.len()
        ));
    }
    for (id, want) in ids.iter().zip(recorded) {
        let tracked = state.entities.get(*id);
        if tracked.is_none() && want["dead"].as_bool() == Some(true) {
            continue;
        }
        let (Some(want), Some(tracked)) = (want.as_object(), tracked) else {
            if want.is_null() != tracked.is_none() {
                out.push(format!(
                    "entity {id}: java {}, rust {}",
                    if want.is_null() { "none" } else { "one" },
                    if tracked.is_none() { "none" } else { "one" }
                ));
            }
            continue;
        };
        let position = tracked.position(world);
        let kind = tracked.kind.entity_type();
        // The box the tracker keeps or builds, but for a 1.7.10 frame or painting: the 1.7.10
        // pick reads its hanging shape's (java17 `EntityHanging.setDirection`).
        let bounds = tracked.bounding_box(world);
        let bounds = if v5 {
            interact::v5::entity_bounding_box(world, tracked.entity, kind, position, bounds)
        } else {
            bounds
        };
        let motion = world
            .ecs
            .get::<&mc_world::entity::Velocity>(tracked.entity)
            .map_or(DVec3::ZERO, |velocity| velocity.0);
        for (key, actual) in [
            ("x", position.x),
            ("y", bounds.min.y),
            ("z", position.z),
            ("vx", motion.x),
            ("vy", motion.y),
            ("vz", motion.z),
        ] {
            let want = want[key].as_f64().expect(key);
            if want.to_bits() != actual.to_bits() {
                out.push(format!("entity {id} {key}: java {want:?}, rust {actual:?}"));
            }
        }
        let rotation = world
            .ecs
            .get::<&mc_world::entity::Rotation>(tracked.entity)
            .map_or((f32::NAN, f32::NAN), |rotation| {
                (rotation.yaw, rotation.pitch)
            });
        for (key, actual) in [("yaw", rotation.0), ("pitch", rotation.1)] {
            // Java records the `float` fields as doubles, which hold them exactly.
            let want = want[key].as_f64().expect(key) as f32;
            if want.to_bits() != actual.to_bits() {
                out.push(format!("entity {id} {key}: java {want:?}, rust {actual:?}"));
            }
        }
        let on_ground = want["onGround"].as_bool().expect("onGround");
        if on_ground != tracked.on_ground {
            out.push(format!(
                "entity {id} onGround: java {on_ground}, rust {}",
                tracked.on_ground
            ));
        }
        let rider = want["rider"]
            .as_i64()
            .map(|rider| i32::try_from(rider).expect("a rider id"));
        let actual_rider = tracked.rider_id(state.local.entity_id);
        if rider != actual_rider {
            out.push(format!(
                "entity {id} rider: java {rider:?}, rust {actual_rider:?}"
            ));
        }
        remote_player_difference(*id, want, tracked, world, &mut out);
    }
    (!out.is_empty()).then(|| out.join("; "))
}

/// What a remote player's S19 head look, S04, S1C, S0B swing and S19 status 2 set, compared
/// where the recording has it (`V17OracleRef` records it for an `EntityOtherPlayerMP`): the head
/// yaw (`rotationYawHead`), the five equipment slots, the watched flags byte, `swingProgress` and
/// `hurtTime`.
fn remote_player_difference(
    id: i32,
    want: &Map<String, Value>,
    tracked: &crate::sync::entities::TrackedEntity,
    world: &mc_world::World,
    out: &mut Vec<String>,
) {
    for (key, actual) in [
        ("headYaw", tracked.render.head_yaw),
        ("swingProgress", tracked.render.swing_progress),
    ] {
        if let Some(want) = want.get(key).and_then(Value::as_f64) {
            // Java records the `float` fields as doubles, which hold them exactly.
            if (want as f32).to_bits() != actual.to_bits() {
                out.push(format!("entity {id} {key}: java {want:?}, rust {actual:?}"));
            }
        }
    }
    if let Some(hurt) = want.get("hurtTime").and_then(Value::as_u64) {
        let actual = u64::from(tracked.render.hurt_time);
        if hurt != actual {
            out.push(format!("entity {id} hurtTime: java {hurt}, rust {actual}"));
        }
    }
    if let Some(flags) = want.get("flags").and_then(Value::as_i64) {
        // java17 `Entity.entityInit` watches a zero byte at index 0 from the start.
        let actual = world
            .ecs
            .get::<&mc_world::entity::Metadata>(tracked.entity)
            .ok()
            .and_then(|metadata| match metadata.get(0) {
                Some(mc_world::entity::MetadataValue::Byte(flags)) => Some(i64::from(*flags)),
                _ => None,
            })
            .unwrap_or(0);
        if flags != actual {
            out.push(format!("entity {id} flags: java {flags}, rust {actual}"));
        }
    }
    if let Some(equipment) = want.get("equipment").and_then(Value::as_array) {
        let want: Vec<Option<String>> = equipment
            .iter()
            .map(|slot| slot.as_str().map(str::to_owned))
            .collect();
        let actual: Vec<Option<String>> = tracked
            .equipment
            .iter()
            .map(|stack| {
                stack
                    .as_ref()
                    .map(|s| format!("{}:{}:{}", s.item_id, s.count, s.damage))
            })
            .collect();
        if want != actual {
            out.push(format!(
                "entity {id} equipment: java {want:?}, rust {actual:?}"
            ));
        }
    }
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
    /// The movement packets and the player's movement state.
    movement: bool,
    /// The whole outbound stream ([`outbound_difference`]).
    outbound: bool,
    /// The scenario's watched entities ([`entities_difference`]).
    entities: bool,
    /// The 1.7.10 screen events handled in the tick's screen phase (off only in a negative
    /// control, which handles them in the frame as a 1.8.9 session does).
    in_tick: bool,
    /// How many of the recording's frames are replayed (`usize::MAX`: all of them).
    frames: usize,
}

const MOVEMENT: Checks = Checks {
    movement: true,
    outbound: false,
    entities: false,
    in_tick: true,
    frames: usize::MAX,
};

const OUTBOUND: Checks = Checks {
    movement: false,
    outbound: true,
    entities: false,
    in_tick: true,
    frames: usize::MAX,
};

const ENTITIES: Checks = Checks {
    movement: false,
    outbound: false,
    entities: true,
    in_tick: true,
    frames: usize::MAX,
};

fn replay(name: &str) -> Option<Outcome> {
    replay_with(name, &|_| {})
}

/// [`replay`] with `hook` editing the client before each frame's ticks (negative controls).
fn replay_with(name: &str, hook: &dyn Fn(&mut Client)) -> Option<Outcome> {
    replay_checked(name, hook, MOVEMENT)
}

/// The outbound check over one recording.
fn replay_outbound(name: &str) -> Option<Outcome> {
    replay_checked(name, &|_| {}, OUTBOUND)
}

/// The replay itself, making the comparisons `checks` names.
fn replay_checked(name: &str, hook: &dyn Fn(&mut Client), checks: Checks) -> Option<Outcome> {
    let dir = std::path::Path::new(RECORDINGS);
    let Some(recording) = read_json(&dir.join(format!("{name}.json"))) else {
        eprintln!("skip: no 1.7.10 recording {name}");
        return None;
    };
    // The recording's distinct inbound packets, which its frames name by index (always plain
    // hex in a 1.7.10 recording).
    let blobs: Vec<Vec<u8>> = recording["blobs"]
        .as_array()
        .expect("blobs")
        .iter()
        .map(|b| unhex(b.as_str().expect("blob")))
        .collect();
    let frames = recording["frames"].as_array().expect("frames");
    let frames = &frames[..frames.len().min(checks.frames)];
    let verbose = std::env::var_os("V17_VERBOSE").is_some();
    let watched = watched_entities(name);

    let (mut client, _dir) = vanilla_client()?;
    client.screen_input.at_frame_time = !checks.in_tick;
    let (handle, to_game, mut to_net) = NetHandle::new_pair();
    let join = client.join_settings();
    client.session = Some(Session::with_version(handle, join, GameVersion::V1_7_10));
    to_game
        .try_send(ToGame::Connected(mc_protocol::connection::LoginOutcome {
            uuid: uuid::Uuid::from_u128(LOCAL_UUID),
            username: "H1".into(),
            compression_threshold: None,
            encrypted: false,
        }))
        .expect("inbound channel");
    let mut camera = menu_camera();
    let mut input = InputState::new();
    let mut settings = GameSettings::default();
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
        // (2) device edges, as shell.rs routes them between draws: a key edge reaches the
        // bindings while no screen is up, and the open screen's key queue otherwise.
        let mut wheel = 0i32;
        let mut screen_keys = false;
        let mut screen_events = Vec::new();
        for event in frame["events"].as_array().into_iter().flatten() {
            let event = event.as_str().expect("event");
            if let Some(notches) = event.strip_prefix("wheel ") {
                wheel += notches.parse::<i32>().expect("wheel notches");
                continue;
            }
            if let Some(screen_event) = ScreenEvent::parse(event) {
                screen_events.push(screen_event);
                continue;
            }
            if let Some(rest) = event.strip_prefix("type ") {
                // A key press carrying the character LWJGL reports for it, then its release: the
                // bindings see the edges while no screen is up, the open screen the key queue.
                let parsed = rest.split_once(' ').and_then(|(code, character)| {
                    Some((code.parse::<i32>().ok()?, character.parse::<u32>().ok()?))
                });
                let Some((lwjgl, character)) = parsed else {
                    return Some(Outcome::Unsupported(at(format!("event `{event}`"))));
                };
                let Some(code) = mc_render::input::keycode_of_lwjgl(lwjgl) else {
                    return Some(Outcome::Unsupported(at(format!("key code {lwjgl}"))));
                };
                let typed = char::from_u32(character).filter(|c| *c != '\0');
                let key = mc_render::input::Input::from_lwjgl(lwjgl);
                let allowed = ShellApp::game_input_allowed(&client);
                settings
                    .keys
                    .set_state_when_input_allowed(key, true, allowed);
                client.handle_raw_key(code, true, false, typed);
                settings
                    .keys
                    .set_state_when_input_allowed(key, false, allowed);
                client.handle_raw_key(code, false, false, None);
                screen_keys = true;
                continue;
            }
            if let Some(rest) = event.strip_prefix("hover ") {
                // The pointer rests over a slot, or off every slot, as the last render saw it.
                let slot = match (rest, rest.strip_prefix("slot ").map(str::parse::<u16>)) {
                    ("none", _) => None,
                    (_, Some(Ok(slot))) => Some(slot),
                    _ => return Some(Outcome::Unsupported(at(format!("event `{event}`")))),
                };
                // The newly opened window's layout first, as for a click.
                screen_pass(&mut client, &mut input);
                let point = match screen_target(&client, slot, 0) {
                    Ok(point) => point,
                    Err(why) => return Some(Outcome::Unsupported(at(why))),
                };
                input.on_cursor_moved(point.0, point.1);
                render_container(&mut client, point);
                continue;
            }
            let (down, name) = match event.split_at(1) {
                ("+", name) => (true, name),
                ("-", name) => (false, name),
                _ => return Some(Outcome::Unsupported(at(format!("event `{event}`")))),
            };
            let allowed = ShellApp::game_input_allowed(&client);
            let code = if name == "esc" {
                Some(winit::keyboard::KeyCode::Escape)
            } else {
                let Some(name) = binding(name) else {
                    return Some(Outcome::Unsupported(at(format!("key `{event}`"))));
                };
                let key = settings.keys.get(name).expect("vanilla binding").binding();
                settings
                    .keys
                    .set_state_when_input_allowed(key, down, allowed);
                // A keyboard key also reaches the client's raw key queue (an open screen's
                // input, and the held modifiers `isCtrlKeyDown` reads); a mouse binding has no
                // key code and needs only its binding edge here.
                mc_render::input::keycode_of_lwjgl(key.to_lwjgl())
            };
            if let Some(code) = code {
                client.handle_raw_key(code, down, false, None);
                screen_keys = true;
            }
        }
        // The screens' events, through the shell frame's screen pass. The pass runs after a
        // frame's ticks, so events recorded before this frame's ticks met the previous one, which
        // in 1.7.10 mode queues them for this frame's first tick (java17 handles them there).
        if screen_keys || !screen_events.is_empty() {
            // `GuiContainer`'s double-click window reads the clock: 50 ms per tick, as recorded.
            if let Some(start) =
                std::time::Instant::now().checked_sub(std::time::Duration::from_millis(50 * ticks))
            {
                client.started = start;
            }
            if screen_keys {
                screen_pass(&mut client, &mut input);
            }
            for event in &screen_events {
                if let Err(why) = play_screen_event(&mut client, &mut input, event) {
                    return Some(Outcome::Unsupported(at(why)));
                }
            }
        }
        // A wheel notch is one LWJGL event (+-120) that the tick's mouse loop reads (java17
        // `Minecraft.java:1646-1700`): the live client's scroll input, which the frame's first
        // tick takes (`pump_tick_wheel`, or the screen phase in 1.7.10 mode), or an open
        // screen's pass.
        for _ in 0..wheel.unsigned_abs() {
            let notch = if wheel > 0 { 1.0 } else { -1.0 };
            input.on_scroll(winit::event::MouseScrollDelta::LineDelta(0.0, notch));
        }
        if wheel != 0 && !ShellApp::game_input_allowed(&client) {
            screen_pass(&mut client, &mut input);
        }
        // (3) the inbound packets reach the channel; (4) the frame's ticks.
        for packet in frame["inbound"].as_array().into_iter().flatten() {
            let wire = &blobs[packet["blob"].as_u64().expect("blob") as usize];
            let packet = decode_inbound(wire);
            // The network task answers these on arrival (java17 `NetworkManager.channelRead0`).
            if packet.has_priority() {
                continue;
            }
            to_game
                .try_send(ToGame::PacketV5(Box::new(packet)))
                .expect("inbound channel");
        }
        let entity_id = |client: &Client| {
            client
                .session
                .as_ref()
                .map_or(0, |session| session.state().local.entity_id)
        };
        ShellApp::before_ticks(&mut client, &mut camera);
        let outside = match drain_sent(&mut to_net, entity_id(&client)) {
            Ok(sent) => sent,
            Err(why) => return Some(Outcome::Diverged(at(why))),
        };
        hook(&mut client);
        // The recording's re-seeded `Entity.rand` sources (`V17Scenario`'s "seed"), applied after
        // the frame's inbound packets and before its ticks, as the harness applies them.
        for seed in frame["seed"].as_array().into_iter().flatten() {
            let id = i32::try_from(seed[0].as_i64().expect("an entity id")).expect("an id");
            let Some(random) = client
                .session
                .as_mut()
                .and_then(|session| session.state_mut().entities.particle_random_mut(id))
            else {
                return Some(Outcome::Unsupported(at(format!("no entity {id} to seed"))));
            };
            *random = mc_math::JavaRandom::new(seed[1].as_i64().expect("a seed"));
        }
        let mut per_tick = Vec::new();
        for _ in 0..frame["ticks"].as_u64().expect("ticks") {
            ticks += 1;
            ShellApp::tick(
                &mut client,
                &mut TickCtx {
                    input: &mut input,
                    settings: &mut settings,
                    camera: &mut camera,
                    tick: ticks,
                },
            );
            match drain_sent(&mut to_net, entity_id(&client)) {
                Ok(sent) => per_tick.push(sent),
                Err(why) => return Some(Outcome::Diverged(at(why))),
            }
        }

        if checks.movement {
            let want = recorded_movement(frame);
            let sent = movement_hex(outside.iter().chain(per_tick.iter().flatten()));
            if verbose {
                eprintln!("[{name} {index}] java {want:?}\n    rust {sent:?}");
            }
            if want != sent {
                return Some(Outcome::Diverged(at(format!(
                    "movement packets\n    java {want:?}\n    rust {sent:?}"
                ))));
            }
            if let Some(expected) = &expected {
                if let Some(what) = state_difference(expected, &client) {
                    return Some(Outcome::Diverged(at(what)));
                }
            }
        }
        if checks.outbound {
            let sites = recording["sites"].as_array().expect("sites");
            if verbose {
                let rust: Vec<Vec<String>> = per_tick
                    .iter()
                    .map(|tick| tick.iter().map(|s| hex(&s.wire())).collect())
                    .collect();
                eprintln!(
                    "[{name} {index}] rust per tick {rust:?} ({})",
                    client.ui.name()
                );
            }
            if let Some(what) = outbound_difference(frame, sites, &outside, &per_tick) {
                return Some(Outcome::Diverged(at(what)));
            }
        }
        if checks.entities {
            if let Some(expected) = &expected {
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

/// One test per recording the client replays; each must match every frame. Not listed: the
/// `MOVEMENT` rows of `left_out_recordings!`, each pinned where it diverges.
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
    boat_corrections,
    boat_dead,
    boat_destroyed,
    boat_drops,
    boat_edge_chunk,
    boat_entities,
    boat_hits,
    boat_items,
    boat_mounts,
    boat_pistons,
    boat_rider,
    boat_riders,
    boat_slides,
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
    dig_adventure_mode,
    dig_fatigue_and_tools,
    dig_start_abort_finish,
    dig_while_using_place_while_digging,
    drop_item_and_stack,
    focus_adventure_glass,
    focus_dig_fatigue0,
    focus_dig_fatigue1,
    focus_dig_while_blocking,
    focus_far_cursor,
    focus_fly_speeds,
    focus_miss_cooldown,
    focus_neg_pool_climb,
    focus_pick_before_packets,
    focus_place_double_plant,
    focus_reach_entity_3blocks,
    focus_remote_teleport_offset,
    focus_rightclick_while_digging,
    focus_server_window_mid_dig,
    focus_sneak_ysize,
    focus_sprint_sneak_release,
    focus_step_bed,
    focus_step_ceiling_snow,
    focus_step_slab,
    focus_tool_ladder,
    focus_tool_melon,
    focus_tool_packed_ice,
    focus_water_dig_eye,
    focus_yaw_head_lag,
    hotbar_keys_wheel_server,
    inventory_clicks_drags,
    inventory_middle_drag,
    inventory_middle_drag_after_right_drag,
    item_frame_edge_pick,
    item_frame_place_fill_rotate,
    mobs_attack_sliding_zombie,
    mobs_bed_step,
    mobs_current_channel,
    mobs_enderman_burning,
    mobs_falling_kinds,
    mobs_floating_text,
    mobs_ice_soul_sand_web,
    mobs_jockey_in_current,
    mobs_knockback_into_water,
    mobs_ladder_vine_spider,
    mobs_resize_keeps_corner,
    mobs_ride_pig,
    mobs_snow_golem_snow,
    move_creative_flight,
    move_falls,
    move_fences_walls_panes,
    move_ice_soul_sand,
    move_knockback_setbacks,
    move_ladder_vines,
    move_sneak_release_double_tap,
    move_sneak_stance_edge,
    move_sprint_gates,
    move_sprint_timeout,
    move_stairs_slabs_carpet_snow,
    move_step_heights,
    move_swim_bank_boost,
    move_walk_sprint_jump_strafe,
    move_water_lava_flow,
    move_web_soul_sand,
    net_join_terrain_screen,
    net_keepalive_transactions_zero_tick,
    net_respawn_and_death,
    place_blocks,
    place_far_coordinates,
    place_sneak_bridge,
    portal_closes_screens,
    predict_anvil_chest,
    predict_bucket_adventure,
    predict_cake_bites,
    predict_deep_snow_player,
    predict_door_on_snow,
    predict_door_upper_half,
    predict_hoe_podzol,
    predict_item_frame_repeater,
    predict_ladder_corner,
    predict_snow_side,
    predict_torch_face,
    predict_written_book,
    ride_boat,
    ride_horse,
    ride_minecart,
    screen_inventory_hover_keys,
    screen_key_and_click_one_tick,
    sign_place_and_write,
    use_eat_and_bow,
    use_rod_throwables_potions,
    window_anvil,
    window_beacon,
    window_brewing,
    window_chest,
    window_crafting_table,
    window_enchanting,
    window_furnace,
    window_merchant,
);

/// The comparison is not vacuous: the same replay with 1.8.9's step height diverges where the
/// recorded 1.7.10 player stops at the bed.
#[test]
fn a_1_8_9_step_height_diverges_from_the_bed_recording() {
    let tall_step = |client: &mut Client| {
        if let Some(predictor) = client.session.as_mut().and_then(Session::predictor_mut) {
            predictor.state.step_height = 0.6;
        }
    };
    match replay_with("focus_step_bed", &tall_step) {
        None => {}
        Some(Outcome::Diverged(why)) => println!("step 0.6: {why}"),
        Some(other) => panic!("a 0.6 step must diverge: {other:?}"),
    }
}

/// Replays every recording and prints what each one does; asserts nothing beyond the list
/// above (the inbound handling still grows). `V17_ALL=1` runs it.
#[test]
fn report_every_recording() {
    if std::env::var_os("V17_ALL").is_none() {
        return;
    }
    for name in recording_names() {
        println!("{name}: {:?}", replay(&name));
    }
}

fn recording_names() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(RECORDINGS)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let name = e.ok()?.file_name().into_string().ok()?;
            Some(name.strip_suffix(".json")?.to_owned())
        })
        .collect();
    names.sort();
    names
}

fn check_outbound(name: &str) {
    match replay_outbound(name) {
        None => {}
        Some(Outcome::Matched { frames }) => println!("{name}: {frames} frames, outbound match"),
        Some(Outcome::Unsupported(why)) => panic!("{name} cannot be replayed: {why}"),
        Some(Outcome::Diverged(why)) => panic!("{why}"),
    }
}

/// One test per recording whose whole outbound stream the client reproduces, packet for packet
/// and tick for tick. Not listed: the `OUTBOUND` rows of `left_out_recordings!`, each pinned
/// where it diverges.
macro_rules! outbound_recordings {
    ($($test:ident => $name:literal),* $(,)?) => {
        $(
            #[test]
            fn $test() {
                check_outbound($name);
            }
        )*

        /// The recordings listed above, for `every_recording_is_accounted_for`.
        const OUTBOUND_MATCHED: &[&str] = &[$($name),*];
    };
}

outbound_recordings!(
    outbound_boat_corrections => "boat_corrections",
    outbound_boat_dead => "boat_dead",
    outbound_boat_destroyed => "boat_destroyed",
    outbound_boat_drops => "boat_drops",
    outbound_boat_edge_chunk => "boat_edge_chunk",
    outbound_boat_entities => "boat_entities",
    outbound_boat_hits => "boat_hits",
    outbound_boat_items => "boat_items",
    outbound_boat_mounts => "boat_mounts",
    outbound_boat_pistons => "boat_pistons",
    outbound_boat_rider => "boat_rider",
    outbound_boat_riders => "boat_riders",
    outbound_boat_slides => "boat_slides",
    outbound_boat_stand => "boat_stand",
    outbound_boat_void => "boat_void",
    outbound_boat_waters => "boat_waters",
    outbound_boat_webs => "boat_webs",
    outbound_book_write_and_sign => "book_write_and_sign",
    outbound_chat_typed_and_sent => "chat_typed_and_sent",
    outbound_combat_block_hit => "combat_block_hit",
    outbound_combat_click_order => "combat_click_order",
    outbound_combat_creative_reach => "combat_creative_reach",
    outbound_combat_dying_target => "combat_dying_target",
    outbound_combat_dying_target_status3 => "combat_dying_target_status3",
    outbound_combat_entity_right_click => "combat_entity_right_click",
    outbound_combat_miss_penalty => "combat_miss_penalty",
    outbound_combat_mob_right_click => "combat_mob_right_click",
    outbound_combat_pick_before_packets => "combat_pick_before_packets",
    outbound_combat_reach_block_behind => "combat_reach_block_behind",
    outbound_combat_remote_player_moves => "combat_remote_player_moves",
    outbound_combat_sprint_hits_wtap => "combat_sprint_hits_wtap",
    outbound_combat_target_choice => "combat_target_choice",
    outbound_combat_while_riding => "combat_while_riding",
    outbound_creative_pick_and_drop => "creative_pick_and_drop",
    outbound_dig_adventure_mode => "dig_adventure_mode",
    outbound_dig_fatigue_and_tools => "dig_fatigue_and_tools",
    outbound_dig_start_abort_finish => "dig_start_abort_finish",
    outbound_dig_while_using_place_while_digging => "dig_while_using_place_while_digging",
    outbound_drop_item_and_stack => "drop_item_and_stack",
    outbound_focus_adventure_glass => "focus_adventure_glass",
    outbound_focus_dig_fatigue0 => "focus_dig_fatigue0",
    outbound_focus_dig_fatigue1 => "focus_dig_fatigue1",
    outbound_focus_dig_while_blocking => "focus_dig_while_blocking",
    outbound_focus_far_cursor => "focus_far_cursor",
    outbound_focus_fly_speeds => "focus_fly_speeds",
    outbound_focus_miss_cooldown => "focus_miss_cooldown",
    outbound_focus_neg_pool_climb => "focus_neg_pool_climb",
    outbound_focus_pick_before_packets => "focus_pick_before_packets",
    outbound_focus_place_double_plant => "focus_place_double_plant",
    outbound_focus_reach_entity_3blocks => "focus_reach_entity_3blocks",
    outbound_focus_remote_teleport_offset => "focus_remote_teleport_offset",
    outbound_focus_rightclick_while_digging => "focus_rightclick_while_digging",
    outbound_focus_server_window_mid_dig => "focus_server_window_mid_dig",
    outbound_focus_sneak_ysize => "focus_sneak_ysize",
    outbound_focus_sprint_sneak_release => "focus_sprint_sneak_release",
    outbound_focus_step_bed => "focus_step_bed",
    outbound_focus_step_ceiling_snow => "focus_step_ceiling_snow",
    outbound_focus_step_slab => "focus_step_slab",
    outbound_focus_tool_ladder => "focus_tool_ladder",
    outbound_focus_tool_melon => "focus_tool_melon",
    outbound_focus_tool_packed_ice => "focus_tool_packed_ice",
    outbound_focus_water_dig_eye => "focus_water_dig_eye",
    outbound_focus_yaw_head_lag => "focus_yaw_head_lag",
    outbound_hotbar_keys_wheel_server => "hotbar_keys_wheel_server",
    outbound_inventory_clicks_drags => "inventory_clicks_drags",
    outbound_inventory_middle_drag => "inventory_middle_drag",
    outbound_inventory_middle_drag_after_right_drag => "inventory_middle_drag_after_right_drag",
    outbound_item_frame_edge_pick => "item_frame_edge_pick",
    outbound_item_frame_place_fill_rotate => "item_frame_place_fill_rotate",
    outbound_mobs_attack_sliding_zombie => "mobs_attack_sliding_zombie",
    outbound_mobs_bed_step => "mobs_bed_step",
    outbound_mobs_current_channel => "mobs_current_channel",
    outbound_mobs_enderman_burning => "mobs_enderman_burning",
    outbound_mobs_falling_kinds => "mobs_falling_kinds",
    outbound_mobs_floating_text => "mobs_floating_text",
    outbound_mobs_ice_soul_sand_web => "mobs_ice_soul_sand_web",
    outbound_mobs_jockey_in_current => "mobs_jockey_in_current",
    outbound_mobs_knockback_into_water => "mobs_knockback_into_water",
    outbound_mobs_ladder_vine_spider => "mobs_ladder_vine_spider",
    outbound_mobs_resize_keeps_corner => "mobs_resize_keeps_corner",
    outbound_mobs_ride_pig => "mobs_ride_pig",
    outbound_mobs_snow_golem_snow => "mobs_snow_golem_snow",
    outbound_move_creative_flight => "move_creative_flight",
    outbound_move_falls => "move_falls",
    outbound_move_fences_walls_panes => "move_fences_walls_panes",
    outbound_move_ice_soul_sand => "move_ice_soul_sand",
    outbound_move_knockback_setbacks => "move_knockback_setbacks",
    outbound_move_ladder_vines => "move_ladder_vines",
    outbound_move_sneak_release_double_tap => "move_sneak_release_double_tap",
    outbound_move_sneak_stance_edge => "move_sneak_stance_edge",
    outbound_move_sprint_gates => "move_sprint_gates",
    outbound_move_sprint_timeout => "move_sprint_timeout",
    outbound_move_stairs_slabs_carpet_snow => "move_stairs_slabs_carpet_snow",
    outbound_move_step_heights => "move_step_heights",
    outbound_move_swim_bank_boost => "move_swim_bank_boost",
    outbound_move_walk_sprint_jump_strafe => "move_walk_sprint_jump_strafe",
    outbound_move_water_lava_flow => "move_water_lava_flow",
    outbound_move_web_soul_sand => "move_web_soul_sand",
    outbound_net_join_terrain_screen => "net_join_terrain_screen",
    outbound_net_keepalive_transactions_zero_tick => "net_keepalive_transactions_zero_tick",
    outbound_net_respawn_and_death => "net_respawn_and_death",
    outbound_place_blocks => "place_blocks",
    outbound_place_far_coordinates => "place_far_coordinates",
    outbound_place_sneak_bridge => "place_sneak_bridge",
    outbound_portal_closes_screens => "portal_closes_screens",
    outbound_predict_anvil_chest => "predict_anvil_chest",
    outbound_predict_bucket_adventure => "predict_bucket_adventure",
    outbound_predict_cake_bites => "predict_cake_bites",
    outbound_predict_deep_snow_player => "predict_deep_snow_player",
    outbound_predict_door_on_snow => "predict_door_on_snow",
    outbound_predict_door_upper_half => "predict_door_upper_half",
    outbound_predict_hoe_podzol => "predict_hoe_podzol",
    outbound_predict_item_frame_repeater => "predict_item_frame_repeater",
    outbound_predict_ladder_corner => "predict_ladder_corner",
    outbound_predict_snow_side => "predict_snow_side",
    outbound_predict_torch_face => "predict_torch_face",
    outbound_predict_written_book => "predict_written_book",
    outbound_ride_boat => "ride_boat",
    outbound_ride_horse => "ride_horse",
    outbound_ride_minecart => "ride_minecart",
    outbound_screen_inventory_hover_keys => "screen_inventory_hover_keys",
    outbound_screen_key_and_click_one_tick => "screen_key_and_click_one_tick",
    outbound_sign_place_and_write => "sign_place_and_write",
    outbound_use_eat_and_bow => "use_eat_and_bow",
    outbound_use_rod_throwables_potions => "use_rod_throwables_potions",
    outbound_window_anvil => "window_anvil",
    outbound_window_beacon => "window_beacon",
    outbound_window_brewing => "window_brewing",
    outbound_window_chest => "window_chest",
    outbound_window_crafting_table => "window_crafting_table",
    outbound_window_enchanting => "window_enchanting",
    outbound_window_furnace => "window_furnace",
    outbound_window_merchant => "window_merchant",
);

fn check_entities(name: &str) {
    match replay_checked(name, &|_| {}, ENTITIES) {
        None => {}
        Some(Outcome::Matched { frames }) => {
            println!("{name}: {frames} frames, watched entities match");
        }
        Some(Outcome::Unsupported(why)) => panic!("{name} cannot be replayed: {why}"),
        Some(Outcome::Diverged(why)) => panic!("{why}"),
    }
}

/// One test per recording whose watched entities the client reproduces in every frame
/// ([`entities_difference`]). Not listed: the recordings that watch no entity, and the
/// `ENTITIES` rows of `left_out_recordings!`, each pinned where it diverges.
macro_rules! entity_recordings {
    ($($test:ident => $name:literal),* $(,)?) => {
        $(
            #[test]
            fn $test() {
                check_entities($name);
            }
        )*

        /// The recordings listed above, for `every_recording_is_accounted_for`.
        const ENTITIES_MATCHED: &[&str] = &[$($name),*];
    };
}

entity_recordings!(
    entities_boat_corrections => "boat_corrections",
    entities_boat_dead => "boat_dead",
    entities_boat_destroyed => "boat_destroyed",
    entities_boat_drops => "boat_drops",
    entities_boat_edge_chunk => "boat_edge_chunk",
    entities_boat_entities => "boat_entities",
    entities_boat_hits => "boat_hits",
    entities_boat_items => "boat_items",
    entities_boat_mounts => "boat_mounts",
    entities_boat_pistons => "boat_pistons",
    entities_boat_rider => "boat_rider",
    entities_boat_riders => "boat_riders",
    entities_boat_slides => "boat_slides",
    entities_boat_stand => "boat_stand",
    entities_boat_void => "boat_void",
    entities_boat_waters => "boat_waters",
    entities_boat_webs => "boat_webs",
    entities_combat_remote_player_moves => "combat_remote_player_moves",
    entities_item_frame_edge_pick => "item_frame_edge_pick",
    entities_item_frame_place_fill_rotate => "item_frame_place_fill_rotate",
    entities_mobs_attack_sliding_zombie => "mobs_attack_sliding_zombie",
    entities_mobs_bed_step => "mobs_bed_step",
    entities_mobs_current_channel => "mobs_current_channel",
    entities_mobs_enderman_burning => "mobs_enderman_burning",
    entities_mobs_falling_kinds => "mobs_falling_kinds",
    entities_mobs_floating_text => "mobs_floating_text",
    entities_mobs_ice_soul_sand_web => "mobs_ice_soul_sand_web",
    entities_mobs_jockey_in_current => "mobs_jockey_in_current",
    entities_mobs_knockback_into_water => "mobs_knockback_into_water",
    entities_mobs_ladder_vine_spider => "mobs_ladder_vine_spider",
    entities_mobs_resize_keeps_corner => "mobs_resize_keeps_corner",
    entities_mobs_ride_pig => "mobs_ride_pig",
    entities_mobs_snow_golem_snow => "mobs_snow_golem_snow",
    entities_ride_boat => "ride_boat",
    entities_ride_horse => "ride_horse",
    entities_ride_minecart => "ride_minecart",
    entities_use_rod_throwables_potions => "use_rod_throwables_potions",
);

/// Replays `name` with `checks`: it must diverge at exactly `frame`, the difference starting with
/// `what`.
#[allow(dead_code)] // called by `left_out_recordings!`'s rows: none while every recording matches
fn check_left_out(name: &str, checks: Checks, frame: usize, what: &str, why: &str) {
    let Some(outcome) = replay_checked(name, &|_| {}, checks) else {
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
             move the row, or the recording into its list"
        ),
    }
}

/// The recordings a check leaves out, each pinned where the client diverges today and why. A
/// row must diverge at exactly its frame, so a regression in the frames before it fails here, and
/// so does a fix that makes the recording match: the recording then goes into its list above.
macro_rules! left_out_recordings {
    ($($test:ident => $name:literal, $checks:ident, $frame:literal, $what:literal, $why:literal;)*) => {
        $(
            #[test]
            fn $test() {
                check_left_out($name, $checks, $frame, $what, $why);
            }
        )*

        /// The rows above as (recording, check), for `every_recording_is_accounted_for`.
        const LEFT_OUT: &[(&str, &str)] = &[$(($name, stringify!($checks))),*];
    };
}

left_out_recordings!();

/// Every recording is in each check's list or pinned for that check in `left_out_recordings!`,
/// never both, and every name listed has a recording.
#[test]
fn every_recording_is_accounted_for() {
    let names = recording_names();
    if names.is_empty() {
        eprintln!("skip: no 1.7.10 recordings");
        return;
    }
    for name in &names {
        for (check, listed) in [("MOVEMENT", MATCHED), ("OUTBOUND", OUTBOUND_MATCHED)] {
            let listed = listed.contains(&name.as_str());
            let pinned = LEFT_OUT.contains(&(name.as_str(), check));
            assert!(
                !(listed && pinned),
                "{name} is both listed and pinned for {check}"
            );
            assert!(
                listed || pinned,
                "{name} is neither listed nor pinned for {check}"
            );
        }
    }
    // The watched entities are compared for every recording that watches any.
    for name in &names {
        let listed = ENTITIES_MATCHED.contains(&name.as_str());
        let pinned = LEFT_OUT.contains(&(name.as_str(), "ENTITIES"));
        assert!(
            !(listed && pinned),
            "{name} is both listed and pinned for ENTITIES"
        );
        assert_eq!(
            listed || pinned,
            !watched_entities(name).is_empty(),
            "{name}: listed or pinned for ENTITIES exactly when it watches entities"
        );
    }
    for name in MATCHED
        .iter()
        .chain(OUTBOUND_MATCHED)
        .chain(ENTITIES_MATCHED)
        .chain(LEFT_OUT.iter().map(|(name, _)| name))
    {
        assert!(names.iter().any(|n| n == name), "{name} has no recording");
    }
}

/// `window_anvil`'s rename on its own: up to the frame whose C0E carries the renamed sword's NBT
/// (where the pinned outbound row diverges), the client sends what java17 sends, the empty
/// `MC|ItemName` as the sword goes in, then one per key typed into the name field, at the caret a
/// click placed by font width.
#[test]
fn window_anvil_renames_per_key() {
    let path = std::path::Path::new(RECORDINGS).join("window_anvil.json");
    let Some(recording) = read_json(&path) else {
        eprintln!("skip: no 1.7.10 recording window_anvil");
        return;
    };
    let frames = recording["frames"].as_array().expect("frames");
    let sent = |frame: &Value| frame["sent"].as_array().cloned().unwrap_or_default();
    let until = frames
        .iter()
        .position(|frame| {
            sent(frame).iter().any(|s| {
                s["p"]["kind"] == "C0EPacketClickWindow"
                    && s["p"]["item"]
                        .as_str()
                        .is_some_and(|item| item.contains("+nbt"))
            })
        })
        .expect("the renamed sword's C0E");
    let renames: Vec<String> = frames[..until]
        .iter()
        .flat_map(sent)
        .filter(|s| s["p"]["channel"] == "MC|ItemName")
        .map(|s| s["p"]["data"].as_str().expect("the name").to_owned())
        .collect();
    assert_eq!(
        renames,
        [
            "",
            "Diamond Swordx",
            "Diyamond Swordx",
            "Diamond Swordx",
            "Dizamond Swordx"
        ]
    );
    let checks = Checks {
        frames: until,
        ..OUTBOUND
    };
    match replay_checked("window_anvil", &|_| {}, checks) {
        None => {}
        Some(Outcome::Matched { frames }) => {
            assert_eq!(frames, until);
            println!("window_anvil: the {frames} frames before the NBT C0E match");
        }
        Some(other) => panic!("window_anvil before frame {until}: {other:?}"),
    }
}

/// The tick's screen phase is what puts a click inside its tick: handled in the frame instead,
/// as a 1.8.9 session handles it, the inventory recording's first click leaves before the tick,
/// outside any tick (in the tick, the whole recording matches:
/// `outbound_inventory_clicks_drags`).
#[test]
fn screen_events_handled_in_the_frame_leave_outside_a_tick() {
    let in_frame = Checks {
        in_tick: false,
        ..OUTBOUND
    };
    match replay_checked("inventory_clicks_drags", &|_| {}, in_frame) {
        None => {}
        Some(Outcome::Diverged(why)) => {
            assert!(why.contains("sent outside a tick"), "{why}");
            println!("handled in the frame: {why}");
        }
        Some(other) => panic!("a click handled in the frame must leave outside a tick: {other:?}"),
    }
}

/// The outbound check is not vacuous: one packet more than the recording, sent from inside the
/// tick, is found in the frame it was sent in.
#[test]
fn an_extra_packet_diverges_from_the_recording() {
    let extra_swing = |client: &mut Client| {
        if let Some(session) = client.session.as_mut() {
            session.send(mc_protocol::play::C2SPlay::Animation(
                mc_protocol::play::c2s::Animation,
            ));
        }
    };
    match replay_checked("net_join_terrain_screen", &extra_swing, OUTBOUND) {
        None => {}
        Some(Outcome::Diverged(why)) => println!("extra C0A: {why}"),
        Some(other) => panic!("an extra packet must diverge: {other:?}"),
    }
}

/// The watched-entity and outbound checks are not vacuous: the sliding zombie's replay with the
/// zombie left where its packets put it (a 1.8.9 client's rule) diverges in its state at once (no
/// gravity, no ground), and in its attacks once vanilla 1.7.10's zombie has slid out of reach.
#[test]
fn a_mob_left_unmoved_diverges_from_the_recordings() {
    let unmoved = |client: &mut Client| {
        if let Some(session) = client.session.as_mut() {
            session.state_mut().entities.stop_travel_v5(660);
        }
    };
    for (checks, what) in [(ENTITIES, "entity 660"), (OUTBOUND, "packets")] {
        match replay_checked("mobs_attack_sliding_zombie", &unmoved, checks) {
            None => {}
            Some(Outcome::Diverged(why)) => {
                assert!(why.contains(what), "{why}");
                println!("unmoved: {why}");
            }
            Some(other) => panic!("an unmoved zombie must diverge: {other:?}"),
        }
    }
}

/// Replays every recording with the outbound check and prints the first divergence of each;
/// asserts nothing beyond the list above. `V17_ALL=1` runs it.
#[test]
fn report_every_outbound_stream() {
    if std::env::var_os("V17_ALL").is_none() {
        return;
    }
    for name in recording_names() {
        println!("outbound {name}: {:?}", replay_outbound(&name));
    }
}
