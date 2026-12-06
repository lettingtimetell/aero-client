//! Click order and dig progress in 1.8.9 mode (test only).
//!
//! Every mix of attack and use presses with digging, driven through the shell's real tick
//! (`ShellApp::before_ticks` and `ShellApp::tick`: the pick, `updateController`, the click
//! section, the player tick and its movement packet), and checked three ways:
//!
//! * against [`OrderChecker`], the order rules a server anti-cheat applies to a 1.8 client. They
//!   are modelled on the packet-order, breaking and multi-action checks of a widely used
//!   open-source anti-cheat (GPL-3.0); the rules are restated here from reading those checks, no
//!   code is copied;
//! * against vanilla 1.8.9's own packets, derived from `Minecraft.runTick`'s click section and
//!   `PlayerControllerMP`, for the sequences written out below;
//! * with 1.7 Animations on: its cosmetic options change no packet, and "Using items stops
//!   mining" never lets dig progress survive a use, runs a use press it dropped on the next tick
//!   or never, and sends exactly vanilla 1.8.9's packets for a player who lets go of attack and
//!   presses it again on the ticks it did.
//!
//! A child of `driver`, so it can drive the shell tick and read `Client`'s fields. Needs the
//! vanilla jar (the real assets); skips without it.

use super::*;
use crate::net::channel::NetHandle;
use crate::net::{ToGame, ToNet};
use mc_data::{BlockId, BlockState};
use mc_protocol::play::c2s::{
    ClientStatusAction, EntityActionType, PlayerDiggingStatus, UseEntityAction,
};
use mc_protocol::play::{s2c, C2SPlay, S2CPlay};
use mc_render::input::Input;
use mc_render::{ShellApp, TickCtx};

// ---- the order checker -----------------------------------------------------------------------

/// One packet an order rule objects to.
#[derive(Clone, Debug)]
struct Finding {
    /// The movement tick it was sent in, counted from 0.
    tick: usize,
    /// The name of the check that would alert.
    check: &'static str,
    /// What the check saw.
    detail: String,
}

/// What the client sent since its last movement packet: the state the per-tick rules read. A
/// 1.8 client sends one movement packet (C03 to C06) at the end of every tick, so for these
/// rules a tick ends there.
#[derive(Default)]
struct TickState {
    attacking: bool,
    /// `C02` INTERACT or INTERACT_AT.
    interacting: bool,
    releasing: bool,
    /// A `C07` START, ABORT or STOP.
    digging: bool,
    dropping: bool,
    sprinting: bool,
    sneaking: bool,
    leaving_bed: bool,
    opening_inventory: bool,
    mount_jumping: bool,
    /// The untargeted `C08` (face 255).
    using: bool,
    /// A targeted `C08`.
    placing: bool,
    clicking_window: bool,
    closing_window: bool,
    /// PacketOrderI's own dig state: a STOP, or an ABORT seen by a later `C08`.
    i_digging: bool,
    /// PacketOrderI: an ABORT since the last START.
    i_cancelled: bool,
    /// PacketOrderI: the last START, and whether its block breaks at once.
    i_started_instant: Option<bool>,
    /// PacketOrderM.
    m_interacting: bool,
    m_use_without_interact: bool,
    /// PacketOrderN.
    n_placing: bool,
    n_use_without_place: bool,
    /// NoSwingBreak.
    swung: bool,
    broke: bool,
    /// MultiBreak and MultiPlace.
    last_break: Option<(BlockPos, mc_math::Facing)>,
    last_place: Option<(BlockPos, u8, [u8; 3])>,
    /// MultiActionsF.
    entity_action: bool,
    block_action: bool,
    /// BadPacketsX.
    sneak_actions: u32,
    sprint_actions: u32,
    /// PacketOrderC: an INTERACT_AT waiting for its INTERACT.
    interact_at: Option<i32>,
}

/// The order rules a server anti-cheat applies to a 1.8 client on a 1.8 server, fed one tick
/// of outgoing packets at a time. Covered (by the check name the anti-cheat's alerts show):
///
/// * PacketOrderB (a swing right before every attack, one held-item change allowed between),
///   C (INTERACT_AT then INTERACT), E (no held-item change after an attack, right-click, release,
///   sneak or sprint in the tick), F (no action after a sneak or sprint change in the tick),
///   G (no drop or inventory open after an attack, release, right-click or dig), H (no sprint
///   change after a sneak change), I (no right-click after a dig or release, no release after an
///   attack, right-click or dig, no attack after a right-click, release or dig), J, K, L, M, N;
/// * NoSwingBreak, MultiBreak, WrongBreak (a 1.8 client), MultiPlace;
/// * MultiActionsA, B and E (no attack, dig or swing while the server has an item in use) and F
///   (no entity and block action in one tick);
/// * BadPacketsX (one sneak and one sprint change per tick);
/// * the tick shape: exactly one movement packet per tick, and nothing after it (Post).
///
/// Not covered: checks that need the server's world or timing (FastBreak, AirLiquidBreak,
/// reach), which the scenarios assert directly where they matter.
struct OrderChecker {
    now: TickState,
    tick: usize,
    /// PacketOrderB: a swing since the last non-async packet, and one held-item change after it.
    b_swung: bool,
    b_slot: bool,
    /// WrongBreak's memory of the last START, the one before it, and the last ABORT.
    last_block: Option<BlockPos>,
    last_last_block: Option<BlockPos>,
    last_cancelled: Option<BlockPos>,
    /// Whether the held item's untargeted `C08` starts a use on the server.
    use_starts: bool,
    /// A creative player: its START never counts as a dig for PacketOrderI (the block breaks at
    /// once, or with a sword not at all, `BlockBreakSpeed`'s damage 1 or 0).
    creative: bool,
    /// The server has an item in use (MultiActions A, B, E).
    server_using: bool,
    /// The held slot the server knows.
    slot: i16,
    findings: Vec<Finding>,
}

fn is_flying(packet: &C2SPlay) -> bool {
    matches!(
        packet,
        C2SPlay::Player(_)
            | C2SPlay::PlayerPosition(_)
            | C2SPlay::PlayerLook(_)
            | C2SPlay::PlayerPositionAndLook(_)
    )
}

/// Packets that never touch any order state (the anti-cheat's `isAsync`).
fn is_async(packet: &C2SPlay) -> bool {
    matches!(
        packet,
        C2SPlay::KeepAlive(_) | C2SPlay::ResourcePackStatus(_)
    )
}

impl OrderChecker {
    fn new(use_starts: bool, creative: bool) -> Self {
        OrderChecker {
            now: TickState::default(),
            tick: 0,
            b_swung: false,
            b_slot: false,
            last_block: None,
            last_last_block: None,
            last_cancelled: None,
            use_starts,
            creative,
            server_using: false,
            slot: 0,
            findings: Vec::new(),
        }
    }

    fn flag(&mut self, check: &'static str, detail: impl Into<String>) {
        self.findings.push(Finding {
            tick: self.tick,
            check,
            detail: detail.into(),
        });
    }

    fn right_clicking(&self) -> bool {
        self.now.using || self.now.placing || self.now.interacting
    }

    /// One client tick's packets, in order. `instant` says whether a START's block breaks at
    /// once (asked after the tick: such a block is already gone locally).
    fn tick(&mut self, packets: &[C2SPlay], instant: &dyn Fn(BlockPos) -> bool) {
        let flying: Vec<usize> = packets
            .iter()
            .enumerate()
            .filter(|(_, packet)| is_flying(packet))
            .map(|(index, _)| index)
            .collect();
        if flying.len() != 1 {
            let described: Vec<String> = packets.iter().map(describe).collect();
            self.flag(
                "Movement",
                format!(
                    "{} movement packets in one tick: {described:?}",
                    flying.len()
                ),
            );
        } else if let Some(late) = packets[flying[0] + 1..]
            .iter()
            .find(|packet| !is_async(packet))
        {
            self.flag(
                "Post",
                format!("{} after the movement packet", describe(late)),
            );
        }
        for packet in packets {
            self.packet(packet, instant);
        }
    }

    /// The server finished the item in use (`onItemUseFinish`, status 9).
    fn server_finished_use(&mut self) {
        self.server_using = false;
    }

    fn b_reset(&mut self) {
        self.b_swung = false;
        self.b_slot = false;
    }

    fn end_of_tick(&mut self) {
        if self.now.broke && !self.now.swung {
            self.flag("NoSwingBreak", "a START or STOP in a tick without a swing");
        }
        if let Some(id) = self.now.interact_at {
            self.flag(
                "PacketOrderC",
                format!("INTERACT_AT {id} without its INTERACT in the tick"),
            );
        }
        self.b_reset();
        self.now = TickState::default();
        self.tick += 1;
    }

    #[allow(clippy::too_many_lines)]
    fn packet(&mut self, packet: &C2SPlay, instant: &dyn Fn(BlockPos) -> bool) {
        if is_async(packet) {
            return;
        }
        if is_flying(packet) {
            self.end_of_tick();
            return;
        }
        let sneak_or_sprint = self.now.sprinting || self.now.sneaking;
        let what = describe(packet);
        match packet {
            C2SPlay::UseEntity(use_entity) => {
                if sneak_or_sprint {
                    self.flag(
                        "PacketOrderF",
                        format!("{what} after a sneak or sprint change"),
                    );
                }
                if self.now.block_action {
                    self.flag("MultiActionsF", format!("{what} after a block action"));
                }
                self.now.entity_action = true;
                if use_entity.action == UseEntityAction::Attack {
                    if self.right_clicking() || self.now.releasing || self.now.digging {
                        self.flag(
                            "PacketOrderI",
                            format!(
                                "type=attack, rightClicking={}, releasing={}, digging={}",
                                self.right_clicking(),
                                self.now.releasing,
                                self.now.digging
                            ),
                        );
                    }
                    if !self.b_swung {
                        self.flag("PacketOrderB", "an attack without a swing right before it");
                    }
                    self.b_reset();
                    if self.server_using {
                        self.flag("MultiActionsA", "an attack while an item is in use");
                    }
                    self.now.attacking = true;
                } else {
                    if self.now.releasing || self.now.digging {
                        self.flag(
                            "PacketOrderI",
                            format!(
                                "type=interact, releasing={}, digging={}",
                                self.now.releasing, self.now.digging
                            ),
                        );
                    }
                    if self.now.m_use_without_interact {
                        self.flag("PacketOrderM", format!("{what} after a use without one"));
                    }
                    self.now.m_interacting = true;
                    if matches!(use_entity.action, UseEntityAction::InteractAt { .. }) {
                        if self.now.interact_at.is_some() {
                            self.flag("PacketOrderC", "two INTERACT_AT without an INTERACT");
                        }
                        self.now.interact_at = Some(use_entity.entity_id);
                    } else {
                        match self.now.interact_at.take() {
                            None => self.flag("PacketOrderC", "INTERACT without INTERACT_AT"),
                            Some(id) if id != use_entity.entity_id => {
                                self.flag("PacketOrderC", "INTERACT for another entity");
                            }
                            Some(_) => {}
                        }
                    }
                    self.b_reset();
                    self.now.interacting = true;
                }
            }
            C2SPlay::PlayerBlockPlacement(place) => {
                let is_use = place.placed_block_direction == 255;
                self.now.i_digging |= self.now.i_cancelled;
                if self.now.i_started_instant == Some(false) {
                    self.now.i_digging = true;
                }
                if self.now.releasing || self.now.i_digging {
                    self.flag(
                        "PacketOrderI",
                        format!(
                            "type=place/use, releasing={}, digging={}",
                            self.now.releasing, self.now.i_digging
                        ),
                    );
                }
                if sneak_or_sprint {
                    self.flag(
                        "PacketOrderF",
                        format!("{what} after a sneak or sprint change"),
                    );
                }
                if self.now.attacking && !self.now.interacting {
                    self.flag("PacketOrderJ", format!("{what} after an attack"));
                }
                if is_use {
                    if !self.now.m_interacting {
                        self.now.m_use_without_interact = true;
                    }
                    self.now.m_interacting = false;
                    if !self.now.n_placing {
                        self.now.n_use_without_place = true;
                    }
                    self.now.n_placing = false;
                    if self.use_starts {
                        self.server_using = true;
                    }
                    self.now.using = true;
                } else {
                    if self.now.n_use_without_place {
                        self.flag("PacketOrderN", format!("{what} after a use without one"));
                    }
                    self.now.n_placing = true;
                    let this = (
                        place.position,
                        place.placed_block_direction,
                        [place.cursor_x, place.cursor_y, place.cursor_z],
                    );
                    if self.now.last_place.is_some_and(|last| last != this) {
                        self.flag("MultiPlace", format!("{what}: a second place in the tick"));
                    }
                    self.now.last_place = Some(this);
                    if self.now.entity_action {
                        self.flag("MultiActionsF", format!("{what} after an entity action"));
                    }
                    self.now.block_action = true;
                    self.now.placing = true;
                }
                self.b_reset();
            }
            C2SPlay::PlayerDigging(dig) => {
                let pos = dig.position;
                if sneak_or_sprint {
                    self.flag(
                        "PacketOrderF",
                        format!("{what} after a sneak or sprint change"),
                    );
                }
                match dig.status {
                    PlayerDiggingStatus::StartDestroyBlock
                    | PlayerDiggingStatus::AbortDestroyBlock
                    | PlayerDiggingStatus::StopDestroyBlock => {
                        if self.server_using {
                            self.flag("MultiActionsB", format!("{what} while an item is in use"));
                        }
                        match dig.status {
                            PlayerDiggingStatus::StartDestroyBlock => {
                                self.now.i_cancelled = false;
                                self.now.i_started_instant = Some(self.creative || instant(pos));
                                self.last_cancelled = None;
                                self.last_last_block = self.last_block;
                                self.last_block = Some(pos);
                            }
                            PlayerDiggingStatus::AbortDestroyBlock => {
                                self.now.i_cancelled = true;
                                // A 1.8 client's ABORT at `y = -1` after an instant break
                                // interrupted a dig is exempt.
                                let exempt = self.last_last_block.is_none()
                                    && self.last_block.is_some()
                                    && pos.y == -1;
                                if !exempt && self.last_block != Some(pos) {
                                    self.flag(
                                        "WrongBreak",
                                        format!("{what}, last START {:?}", self.last_block),
                                    );
                                }
                                self.last_cancelled = Some(pos);
                                self.last_last_block = None;
                                self.last_block = None;
                            }
                            _ => {
                                self.now.i_digging = true;
                                if self.last_cancelled != Some(pos) && self.last_block != Some(pos)
                                {
                                    self.flag(
                                        "WrongBreak",
                                        format!("{what}, last START {:?}", self.last_block),
                                    );
                                }
                                self.last_cancelled = None;
                                self.last_last_block = None;
                                self.last_block = None;
                            }
                        }
                        if dig.status != PlayerDiggingStatus::AbortDestroyBlock {
                            self.now.broke = true;
                            let this = (pos, dig.face);
                            if self.now.last_break.is_some_and(|last| last != this) {
                                self.flag("MultiBreak", format!("{what}: a second block"));
                            }
                            self.now.last_break = Some(this);
                            if self.now.entity_action {
                                self.flag(
                                    "MultiActionsF",
                                    format!("{what} after an entity action"),
                                );
                            }
                            self.now.block_action = true;
                        }
                        self.now.digging = true;
                    }
                    PlayerDiggingStatus::ReleaseUseItem => {
                        if self.now.attacking || self.right_clicking() || self.now.digging {
                            self.flag(
                                "PacketOrderI",
                                format!(
                                    "type=release, attacking={}, rightClicking={}, digging={}",
                                    self.now.attacking,
                                    self.right_clicking(),
                                    self.now.digging
                                ),
                            );
                        }
                        self.server_using = false;
                        self.now.releasing = true;
                    }
                    PlayerDiggingStatus::DropItem | PlayerDiggingStatus::DropAllItems => {
                        if self.now.attacking
                            || self.now.releasing
                            || self.right_clicking()
                            || self.now.digging
                        {
                            self.flag("PacketOrderG", format!("{what} after a click"));
                        }
                        self.now.dropping = true;
                    }
                }
                self.b_reset();
            }
            C2SPlay::HeldItemChange(change) => {
                if self.now.attacking
                    || self.right_clicking()
                    || self.now.opening_inventory
                    || self.now.releasing
                    || self.now.sneaking
                    || self.now.sprinting
                    || self.now.leaving_bed
                    || self.now.mount_jumping
                {
                    self.flag(
                        "PacketOrderE",
                        format!("{what} after an action in the tick"),
                    );
                }
                if self.b_slot {
                    self.b_reset();
                } else {
                    self.b_slot = true;
                }
                if change.slot_id != self.slot {
                    self.server_using = false;
                }
                self.slot = change.slot_id;
            }
            C2SPlay::Animation(_) => {
                if self.server_using {
                    self.flag("MultiActionsE", "a swing while an item is in use");
                }
                self.now.swung = true;
                self.b_swung = true;
                self.b_slot = false;
            }
            C2SPlay::EntityAction(action) => {
                match action.action {
                    EntityActionType::StartSneaking | EntityActionType::StopSneaking => {
                        if self.now.sneak_actions > 0 {
                            self.flag("BadPacketsX", "a second sneak change in the tick");
                        }
                        self.now.sneak_actions += 1;
                        self.now.sneaking = true;
                    }
                    EntityActionType::StartSprinting | EntityActionType::StopSprinting => {
                        if self.now.sneaking {
                            self.flag("PacketOrderH", "a sprint change after a sneak change");
                        }
                        if self.now.sprint_actions > 0 {
                            self.flag("BadPacketsX", "a second sprint change in the tick");
                        }
                        self.now.sprint_actions += 1;
                        self.now.sprinting = true;
                    }
                    EntityActionType::StopSleeping => self.now.leaving_bed = true,
                    EntityActionType::OpenInventory => self.now.opening_inventory = true,
                    EntityActionType::RidingJump => self.now.mount_jumping = true,
                }
                self.b_reset();
            }
            C2SPlay::ClientStatus(status)
                if status.action == ClientStatusAction::OpenInventoryAchievement =>
            {
                if sneak_or_sprint {
                    self.flag(
                        "PacketOrderF",
                        format!("{what} after a sneak or sprint change"),
                    );
                }
                if self.now.attacking
                    || self.now.releasing
                    || self.right_clicking()
                    || self.now.digging
                {
                    self.flag("PacketOrderG", format!("{what} after a click"));
                }
                if self.now.clicking_window || self.now.closing_window {
                    self.flag("PacketOrderK", format!("{what} after a window click"));
                }
                if self.now.dropping {
                    self.flag("PacketOrderL", format!("{what} after a drop"));
                }
                self.now.opening_inventory = true;
                self.b_reset();
            }
            C2SPlay::ClickWindow(_) | C2SPlay::CloseWindow(_) => {
                if self.now.opening_inventory {
                    self.flag("PacketOrderK", format!("{what} after an inventory open"));
                }
                if matches!(packet, C2SPlay::ClickWindow(_)) {
                    self.now.clicking_window = true;
                } else {
                    self.now.closing_window = true;
                }
                self.b_reset();
            }
            _ => self.b_reset(),
        }
    }
}

fn face_name(index: u8) -> &'static str {
    ["down", "up", "north", "south", "west", "east"]
        .get(usize::from(index))
        .copied()
        .unwrap_or("?")
}

/// A packet in a short, comparable form: `swing`, `start 0,64,2 north`, `abort 0,64,2 down`,
/// `release 0,0,0 down`, `place 0,64,2 north`, `use`, `attack 500`, `interact_at 500`,
/// `slot 0`, `move`...
fn describe(packet: &C2SPlay) -> String {
    match packet {
        C2SPlay::Animation(_) => "swing".into(),
        C2SPlay::PlayerDigging(dig) => {
            let status = match dig.status {
                PlayerDiggingStatus::StartDestroyBlock => "start",
                PlayerDiggingStatus::AbortDestroyBlock => "abort",
                PlayerDiggingStatus::StopDestroyBlock => "stop",
                PlayerDiggingStatus::DropAllItems => "drop_all",
                PlayerDiggingStatus::DropItem => "drop",
                PlayerDiggingStatus::ReleaseUseItem => "release",
            };
            let p = dig.position;
            format!(
                "{status} {},{},{} {}",
                p.x,
                p.y,
                p.z,
                format!("{:?}", dig.face).to_lowercase()
            )
        }
        C2SPlay::PlayerBlockPlacement(place) => {
            if place.placed_block_direction == 255 && place.position == BlockPos::new(-1, -1, -1) {
                "use".into()
            } else {
                let p = place.position;
                format!(
                    "place {},{},{} {}",
                    p.x,
                    p.y,
                    p.z,
                    face_name(place.placed_block_direction)
                )
            }
        }
        C2SPlay::UseEntity(use_entity) => match use_entity.action {
            UseEntityAction::Attack => format!("attack {}", use_entity.entity_id),
            UseEntityAction::Interact => format!("interact {}", use_entity.entity_id),
            UseEntityAction::InteractAt { .. } => format!("interact_at {}", use_entity.entity_id),
        },
        C2SPlay::HeldItemChange(change) => format!("slot {}", change.slot_id),
        C2SPlay::EntityAction(action) => format!("action {:?}", action.action),
        packet if is_flying(packet) => "move".into(),
        other => format!("{other:?}"),
    }
}

// ---- the checker on hand-written streams ------------------------------------------------------

mod checker {
    use super::*;
    use mc_protocol::play::c2s;

    const DIRT: BlockPos = BlockPos::new(0, 64, 2);

    fn swing() -> C2SPlay {
        C2SPlay::Animation(c2s::Animation)
    }
    fn moved() -> C2SPlay {
        C2SPlay::Player(c2s::Player { on_ground: true })
    }
    fn dig(status: PlayerDiggingStatus, pos: BlockPos, face: mc_math::Facing) -> C2SPlay {
        C2SPlay::PlayerDigging(c2s::PlayerDigging {
            status,
            position: pos,
            face,
        })
    }
    fn start(pos: BlockPos) -> C2SPlay {
        dig(
            PlayerDiggingStatus::StartDestroyBlock,
            pos,
            mc_math::Facing::North,
        )
    }
    fn abort(pos: BlockPos) -> C2SPlay {
        dig(
            PlayerDiggingStatus::AbortDestroyBlock,
            pos,
            mc_math::Facing::Down,
        )
    }
    fn stop(pos: BlockPos) -> C2SPlay {
        dig(
            PlayerDiggingStatus::StopDestroyBlock,
            pos,
            mc_math::Facing::North,
        )
    }
    fn release() -> C2SPlay {
        dig(
            PlayerDiggingStatus::ReleaseUseItem,
            BlockPos::new(0, 0, 0),
            mc_math::Facing::Down,
        )
    }
    fn place(pos: BlockPos) -> C2SPlay {
        C2SPlay::PlayerBlockPlacement(c2s::PlayerBlockPlacement {
            position: pos,
            placed_block_direction: 2,
            stack: None,
            cursor_x: 8,
            cursor_y: 8,
            cursor_z: 0,
        })
    }
    fn use_item() -> C2SPlay {
        C2SPlay::PlayerBlockPlacement(c2s::PlayerBlockPlacement {
            position: BlockPos::new(-1, -1, -1),
            placed_block_direction: 255,
            stack: None,
            cursor_x: 0,
            cursor_y: 0,
            cursor_z: 0,
        })
    }
    fn entity(action: UseEntityAction) -> C2SPlay {
        C2SPlay::UseEntity(c2s::UseEntity {
            entity_id: 500,
            action,
        })
    }
    fn interact_at() -> C2SPlay {
        entity(UseEntityAction::InteractAt {
            target_x: 0.0,
            target_y: 0.5,
            target_z: 0.0,
        })
    }
    fn slot(slot_id: i16) -> C2SPlay {
        C2SPlay::HeldItemChange(c2s::HeldItemChange { slot_id })
    }
    fn action(action: EntityActionType) -> C2SPlay {
        C2SPlay::EntityAction(c2s::EntityAction {
            entity_id: 1,
            action,
            aux_data: 0,
        })
    }

    /// The checks `ticks` (each ending with its movement packet) alert, in order; dirt never
    /// breaks at once, anything else does.
    fn checks(use_starts: bool, ticks: &[Vec<C2SPlay>]) -> Vec<&'static str> {
        let mut checker = OrderChecker::new(use_starts, false);
        for tick in ticks {
            checker.tick(tick, &|pos| pos != DIRT);
        }
        checker
            .findings
            .iter()
            .map(|finding| finding.check)
            .collect()
    }

    /// The streams vanilla 1.8.9 sends in the cases the scenarios cover: no alert.
    #[test]
    fn vanilla_streams_pass() {
        let quiet: Vec<Vec<C2SPlay>> = vec![
            // A dig (`clickMouse` swing, START, `sendClickBlockToController` swing), the press
            // vanilla drops while hitting, the release (ABORT), and the held use a tick later.
            vec![swing(), start(DIRT), swing(), moved()],
            vec![swing(), moved()],
            vec![abort(DIRT), moved()],
            vec![place(DIRT), use_item(), moved()],
            vec![moved()],
            vec![release(), moved()],
            // A fresh press, the block broken.
            vec![swing(), start(DIRT), swing(), moved()],
            vec![stop(DIRT), swing(), moved()],
            // An entity: swing, slot sync, attack; then the right-click.
            vec![swing(), slot(1), entity(UseEntityAction::Attack), moved()],
            vec![
                interact_at(),
                entity(UseEntityAction::Interact),
                use_item(),
                moved(),
            ],
            vec![release(), moved()],
            // ABORT, resume without a START (crosshair off and back), STOP.
            vec![swing(), start(DIRT), swing(), moved()],
            vec![abort(DIRT), moved()],
            vec![swing(), moved()],
            vec![stop(DIRT), swing(), moved()],
            // An instant break and a right-click in the same tick (no dig left).
            vec![swing(), start(BlockPos::new(0, 64, 3)), use_item(), moved()],
            vec![release(), moved()],
            // A dig swept onto tall grass, then let go: the ABORT at `y = -1`.
            vec![swing(), start(DIRT), swing(), moved()],
            vec![
                abort(DIRT),
                start(BlockPos::new(1, 64, 2)),
                swing(),
                moved(),
            ],
            vec![abort(BlockPos::new(0, -1, 2)), moved()],
        ];
        assert_eq!(checks(true, &quiet), Vec::<&str>::new());
    }

    /// The reported alert: an ABORT and the right-click's two `C08`s in one tick are two
    /// PacketOrderI `type=place/use, releasing=false, digging=true`.
    #[test]
    fn an_abort_and_a_right_click_in_one_tick_is_packet_order_i() {
        let mut checker = OrderChecker::new(true, false);
        let dirt = |pos| pos != DIRT;
        checker.tick(&[swing(), start(DIRT), swing(), moved()], &dirt);
        checker.tick(&[abort(DIRT), place(DIRT), use_item(), moved()], &dirt);
        let details: Vec<(usize, &str, &str)> = checker
            .findings
            .iter()
            .map(|finding| (finding.tick, finding.check, finding.detail.as_str()))
            .collect();
        assert_eq!(
            details,
            [
                (
                    1,
                    "PacketOrderI",
                    "type=place/use, releasing=false, digging=true"
                ),
                (
                    1,
                    "PacketOrderI",
                    "type=place/use, releasing=false, digging=true"
                ),
            ]
        );
        // A START of a block that does not break at once does it as well.
        assert_eq!(
            checks(true, &[vec![swing(), start(DIRT), place(DIRT), moved()]]),
            ["PacketOrderI"]
        );
    }

    /// A use the server finished on its own (a meal eaten, status 9) is over: the next dig is no
    /// MultiActions alert, as it is while the use lasts.
    #[test]
    fn a_use_the_server_finished_is_over() {
        let dirt = |pos| pos != DIRT;
        let eat = [use_item(), moved()];
        let dig = [swing(), start(DIRT), swing(), moved()];
        let mut lasting = OrderChecker::new(true, false);
        lasting.tick(&eat, &dirt);
        lasting.tick(&dig, &dirt);
        let alerts: Vec<&str> = lasting.findings.iter().map(|f| f.check).collect();
        assert!(alerts.contains(&"MultiActionsB"), "{alerts:?}");
        assert!(alerts.contains(&"MultiActionsE"), "{alerts:?}");
        let mut finished = OrderChecker::new(true, false);
        finished.tick(&eat, &dirt);
        finished.server_finished_use();
        finished.tick(&dig, &dirt);
        let alerts: Vec<&str> = finished.findings.iter().map(|f| f.check).collect();
        assert!(alerts.is_empty(), "{alerts:?}");
    }

    /// Every other rule fires on its own bad stream.
    #[test]
    fn each_rule_fires_on_its_bad_stream() {
        let cases: Vec<(&str, bool, Vec<Vec<C2SPlay>>)> = vec![
            (
                "PacketOrderI",
                true,
                vec![vec![release(), use_item(), moved()]],
            ),
            (
                "PacketOrderI",
                true,
                vec![vec![use_item(), release(), moved()]],
            ),
            (
                "PacketOrderI",
                true,
                vec![vec![
                    use_item(),
                    swing(),
                    entity(UseEntityAction::Attack),
                    moved(),
                ]],
            ),
            (
                "PacketOrderI",
                true,
                vec![vec![stop(DIRT), swing(), interact_at(), moved()]],
            ),
            (
                "PacketOrderB",
                false,
                vec![vec![entity(UseEntityAction::Attack), moved()]],
            ),
            (
                "PacketOrderB",
                false,
                vec![vec![
                    swing(),
                    slot(1),
                    slot(2),
                    entity(UseEntityAction::Attack),
                    moved(),
                ]],
            ),
            (
                "PacketOrderC",
                false,
                vec![vec![entity(UseEntityAction::Interact), moved()]],
            ),
            ("PacketOrderC", false, vec![vec![interact_at(), moved()]]),
            (
                "PacketOrderE",
                false,
                vec![vec![use_item(), slot(1), moved()]],
            ),
            (
                "PacketOrderF",
                false,
                vec![vec![
                    action(EntityActionType::StartSneaking),
                    use_item(),
                    moved(),
                ]],
            ),
            (
                "PacketOrderH",
                false,
                vec![vec![
                    action(EntityActionType::StartSneaking),
                    action(EntityActionType::StartSprinting),
                    moved(),
                ]],
            ),
            (
                "PacketOrderJ",
                false,
                vec![vec![
                    swing(),
                    entity(UseEntityAction::Attack),
                    use_item(),
                    moved(),
                ]],
            ),
            (
                "PacketOrderM",
                false,
                vec![vec![
                    use_item(),
                    interact_at(),
                    entity(UseEntityAction::Interact),
                    moved(),
                ]],
            ),
            (
                "PacketOrderN",
                false,
                vec![vec![use_item(), place(BlockPos::new(0, 63, 2)), moved()]],
            ),
            ("NoSwingBreak", false, vec![vec![start(DIRT), moved()]]),
            (
                "MultiBreak",
                false,
                vec![vec![
                    swing(),
                    start(DIRT),
                    start(BlockPos::new(0, 64, 3)),
                    moved(),
                ]],
            ),
            (
                "WrongBreak",
                false,
                vec![
                    vec![swing(), start(DIRT), moved()],
                    vec![abort(DIRT), moved()],
                    vec![abort(DIRT), moved()],
                ],
            ),
            (
                "WrongBreak",
                false,
                vec![vec![swing(), stop(DIRT), moved()]],
            ),
            (
                "MultiActionsA",
                true,
                vec![
                    vec![use_item(), moved()],
                    vec![swing(), entity(UseEntityAction::Attack), moved()],
                ],
            ),
            (
                "MultiActionsB",
                true,
                vec![vec![use_item(), moved()], vec![abort(DIRT), moved()]],
            ),
            (
                "MultiActionsE",
                true,
                vec![vec![use_item(), moved()], vec![swing(), moved()]],
            ),
            (
                "MultiActionsF",
                false,
                vec![vec![
                    swing(),
                    entity(UseEntityAction::Attack),
                    swing(),
                    start(DIRT),
                    moved(),
                ]],
            ),
            (
                "BadPacketsX",
                false,
                vec![vec![
                    action(EntityActionType::StartSprinting),
                    action(EntityActionType::StopSprinting),
                    moved(),
                ]],
            ),
            ("Post", false, vec![vec![moved(), swing()]]),
            ("Movement", false, vec![vec![swing()]]),
        ];
        for (check, use_starts, ticks) in cases {
            let found = checks(use_starts, &ticks);
            assert!(
                found.contains(&check),
                "{check} did not fire on {:?}: {found:?}",
                ticks
                    .iter()
                    .map(|tick| tick.iter().map(describe).collect::<Vec<_>>())
                    .collect::<Vec<_>>()
            );
        }
        // An item use the server never started (food at full hunger) is not in use.
        assert_eq!(
            checks(false, &[vec![use_item(), moved()], vec![swing(), moved()]]),
            Vec::<&str>::new()
        );
    }
}

// ---- the client rig -------------------------------------------------------------------------

/// The block straight ahead that the scenarios dig and right-click.
const AHEAD: BlockPos = BlockPos::new(0, 64, 2);
/// The mob the entity scenarios aim at.
const MOB: i32 = 500;
/// Eye at (0.5, 65.62, 0.5), facing +Z: this pitch aims at the middle of [`AHEAD`]'s north face,
/// and at a pig standing on it.
const PITCH_AHEAD: f32 = 36.75;
/// Looking up: nothing within reach.
const PITCH_SKY: f32 = -60.0;

/// What the crosshair is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    /// Dirt: no right-click action, broken in 15 ticks by hand or sword.
    Dirt,
    /// A chest, which takes the right-click.
    Chest,
    /// A closed wooden door, which takes the right-click (and opens).
    Door,
    /// A poppy: broken by the START itself, then the stone floor behind it is dug.
    Flower,
    /// A pig standing on the floor.
    Mob,
    /// Nothing.
    Sky,
}

/// A held item and what its use does on the server.
#[derive(Clone, Debug)]
struct Held {
    name: &'static str,
    stack: Option<mc_protocol::ItemStack>,
    /// The client's (and server's) food level.
    food: i32,
    /// Arrows in the inventory.
    arrows: bool,
    /// Whether its untargeted `C08` starts a use on the server, by game mode and food level.
    starts: fn(GameMode, i32) -> bool,
    /// Ticks until the server finishes the use (`getMaxItemUseDuration`), if it ever does.
    finishes_after: Option<u32>,
    /// The food a finished use gives (`ItemFood.getHealAmount`).
    heals: i32,
}

use mc_protocol::play::s2c::GameMode;

fn stack(item_id: i16, damage: i16) -> Option<mc_protocol::ItemStack> {
    Some(mc_protocol::ItemStack {
        item_id,
        count: 16,
        damage,
        nbt: None,
    })
}

/// The held items of the matrix.
fn held_items() -> Vec<Held> {
    let never = |_: GameMode, _: i32| false;
    let always = |_: GameMode, _: i32| true;
    // `ItemFood.onItemRightClick` -> `EntityPlayer.canEat`: hungry (or always edible) and not
    // `disableDamage`, which a creative player has.
    let eats = |mode: GameMode, food: i32| mode != GameMode::Creative && food < 20;
    let always_edible = |mode: GameMode, _: i32| mode != GameMode::Creative;
    let item = |name, stack, food, starts, finishes_after, heals| Held {
        name,
        stack,
        food,
        arrows: false,
        starts,
        finishes_after,
        heals,
    };
    vec![
        item("sword", stack(276, 0), 20, always, None, 0),
        item("steak, hungry", stack(364, 0), 15, eats, Some(32), 8),
        item("steak, full", stack(364, 0), 20, eats, Some(32), 8),
        item(
            "golden apple",
            stack(322, 0),
            20,
            always_edible,
            Some(32),
            4,
        ),
        Held {
            arrows: true,
            ..item("bow with arrows", stack(261, 0), 20, always, None, 0)
        },
        // `ItemBow.onItemRightClick`: creative or an arrow.
        item(
            "bow without arrows",
            stack(261, 0),
            20,
            |mode, _| mode == GameMode::Creative,
            None,
            0,
        ),
        item("potion", stack(373, 8_193), 20, always, Some(32), 0),
        item("splash potion", stack(373, 16_385), 20, never, None, 0),
        item("dirt block", stack(3, 0), 20, never, None, 0),
        item("empty hand", None, 20, never, None, 0),
    ]
}

/// 1.7 Animations for a scenario.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Animations {
    /// Off (vanilla).
    Off,
    /// On with every option on, "Using items stops mining" included.
    AllOn,
    /// On with every option on but "Using items stops mining".
    KeepMining,
}

const OLD_ANIMATIONS: &str = "old_animations";
const USE_STOPS_MINING: &str = "use_stops_mining";

/// A button edge or a turn, applied before a tick's input pass, as the shell applies device
/// events and mouse look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Press {
    AttackDown,
    AttackUp,
    UseDown,
    UseUp,
    /// Pressed and let go between two ticks.
    UseTap,
    /// The crosshair turned up to the sky.
    LookAway,
    /// The crosshair turned back to the target.
    LookBack,
    /// The chat key pressed and let go: chat opens in the tick's input pass, before its clicks.
    Chat,
    /// A screen opened between two ticks, as when the window loses focus.
    Pause,
    /// The open screen closed.
    CloseScreen,
}

/// A scripted input: button edges at ticks.
struct Script {
    name: &'static str,
    ticks: usize,
    presses: &'static [(usize, Press)],
}

/// The input mixes of the matrix.
const SCRIPTS: &[Script] = &[
    Script {
        name: "attack held, then use pressed and held",
        ticks: 70,
        presses: &[
            (0, Press::AttackDown),
            (6, Press::UseDown),
            (30, Press::UseUp),
            (55, Press::AttackUp),
        ],
    },
    Script {
        name: "use held, then attack pressed",
        ticks: 50,
        presses: &[
            (0, Press::UseDown),
            (5, Press::AttackDown),
            (20, Press::UseUp),
            (40, Press::AttackUp),
        ],
    },
    Script {
        name: "both pressed in one tick",
        ticks: 60,
        presses: &[
            (0, Press::AttackDown),
            (0, Press::UseDown),
            (30, Press::UseUp),
            (50, Press::AttackUp),
        ],
    },
    Script {
        name: "attack held, use pressed and let go twice",
        ticks: 90,
        presses: &[
            (0, Press::AttackDown),
            (6, Press::UseDown),
            (16, Press::UseUp),
            (30, Press::UseDown),
            (40, Press::UseUp),
            (80, Press::AttackUp),
        ],
    },
    Script {
        name: "attack let go while use is held",
        ticks: 60,
        presses: &[
            (0, Press::AttackDown),
            (6, Press::UseDown),
            (20, Press::AttackUp),
            (45, Press::UseUp),
        ],
    },
    Script {
        name: "attack held, use tapped",
        ticks: 50,
        presses: &[
            (0, Press::AttackDown),
            (6, Press::UseTap),
            (40, Press::AttackUp),
        ],
    },
    Script {
        name: "attack held, use held to the end of the meal",
        ticks: 80,
        presses: &[
            (0, Press::AttackDown),
            (6, Press::UseDown),
            (60, Press::UseUp),
            (75, Press::AttackUp),
        ],
    },
    // Vanilla resumes a dig without a START (and without `isHittingBlock`) after looking off
    // the block and back with attack held, and lets a use press through such a dig.
    Script {
        name: "attack held, a glance away and back, then use",
        ticks: 70,
        presses: &[
            (0, Press::AttackDown),
            (4, Press::LookAway),
            (5, Press::LookBack),
            (12, Press::UseDown),
            (30, Press::UseUp),
            (55, Press::AttackUp),
        ],
    },
    // A screen lets go of every button and drops their presses (`unPressAllKeys`), the use
    // press a dig dropped included.
    Script {
        name: "attack held, use tapped, then a screen",
        ticks: 50,
        presses: &[
            (0, Press::AttackDown),
            (6, Press::UseTap),
            (7, Press::Chat),
            (12, Press::CloseScreen),
            (14, Press::AttackUp),
            (16, Press::AttackDown),
            (22, Press::UseTap),
            (23, Press::Pause),
            (28, Press::CloseScreen),
            (40, Press::AttackUp),
        ],
    },
];

/// One run's outcome.
struct Run {
    /// Each tick's packets, described.
    ticks: Vec<Vec<String>>,
    /// What the order checker found.
    findings: Vec<Finding>,
    /// Dig progress that survived an item use: a STOP with no START since a use began.
    carried: Vec<String>,
    /// Per tick: attack was held.
    attack: Vec<bool>,
    /// Per tick: "Using items stops mining" had the dig read attack as released.
    let_go: Vec<bool>,
    /// Per tick: it ran a use press one tick late.
    replayed: Vec<bool>,
}

impl Run {
    fn findings(&self) -> String {
        self.findings
            .iter()
            .map(|finding| {
                format!(
                    "tick {}: {}: {}",
                    finding.tick, finding.check, finding.detail
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn render(&self) -> String {
        let mut out = String::new();
        for (tick, packets) in self.ticks.iter().enumerate() {
            out.push_str(&format!("  {tick:>3}: {}\n", packets.join(", ")));
        }
        out
    }

    /// The input of a 1.8.9 player who does by hand what "Using items stops mining" did in this
    /// run: attack let go on the ticks it held the button back and pressed again where it
    /// pressed, a use press run late pressed on its tick; every other edge and turn of `presses`
    /// as it was.
    fn vanilla_input(&self, presses: &[(usize, Press)]) -> Vec<(usize, Press)> {
        let mut out = Vec::new();
        let mut held = false;
        for tick in 0..self.ticks.len() {
            let wanted = self.attack[tick] && !self.let_go[tick];
            if wanted != held {
                let edge = if wanted {
                    Press::AttackDown
                } else {
                    Press::AttackUp
                };
                out.push((tick, edge));
                held = wanted;
            }
            out.extend(presses.iter().copied().filter(|&(at, press)| {
                at == tick && !matches!(press, Press::AttackDown | Press::AttackUp)
            }));
            if self.replayed[tick] {
                out.push((tick, Press::UseTap));
            }
        }
        out
    }
}

/// `ticks` as a run renders them, from spans: each `(tick, packets)` holds until the next one.
fn spans(ticks: usize, spans: &[(usize, &str)]) -> Vec<String> {
    (0..ticks)
        .map(|tick| {
            spans
                .iter()
                .rev()
                .find(|(from, _)| *from <= tick)
                .map_or(String::new(), |(_, packets)| (*packets).to_owned())
        })
        .collect()
}

/// Assert `run` sent `expected` ([`spans`]), tick for tick.
fn assert_ticks(label: &str, run: &Run, expected: &[String]) {
    let got: Vec<String> = run.ticks.iter().map(|packets| packets.join(", ")).collect();
    if got != expected {
        let mut want = String::new();
        for (tick, packets) in expected.iter().enumerate() {
            want.push_str(&format!("  {tick:>3}: {packets}\n"));
        }
        panic!("{label}\nexpected:\n{want}got:\n{}", run.render());
    }
}

/// A joined client on a stone floor at (0.5, 64, 0.5) facing +Z, its crosshair on a target.
struct Rig {
    client: Client,
    to_net: tokio::sync::mpsc::UnboundedReceiver<ToNet>,
    to_game: tokio::sync::mpsc::Sender<ToGame>,
    settings: GameSettings,
    input: InputState,
    camera: Camera,
    ticks: u64,
    attack_down: bool,
    use_down: bool,
    mode: GameMode,
    target: Target,
    _dir: tempfile::TempDir,
}

impl Rig {
    fn new(mode: GameMode, target: Target) -> Option<Rig> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: crate::app::config::LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout");
            return None;
        }
        let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        let (handle, to_game, to_net) = NetHandle::new_pair();
        let mut session = Session::new(handle, client.join_settings());
        let game_mode = match mode {
            GameMode::Survival => 0,
            GameMode::Creative => 1,
            GameMode::Adventure => 2,
            GameMode::Spectator | GameMode::NotSet => 3,
        };
        to_game
            .try_send(ToGame::Packet(S2CPlay::JoinGame(s2c::JoinGame {
                entity_id: 1,
                hardcore_mode: false,
                game_mode,
                dimension: 0,
                difficulty: 2,
                max_players: 20,
                level_type: "default".into(),
                reduced_debug_info: false,
            })))
            .expect("channel");
        session.poll(16);
        let mut world = mc_render::terrain::fixture::blank_world(1);
        for x in -3..=3 {
            for z in -3..=5 {
                mc_render::terrain::fixture::place(
                    &mut world,
                    BlockPos::new(x, 63, z),
                    "minecraft:stone",
                );
            }
        }
        session.state_mut().world = world;
        client.session = Some(session);
        client.ui = Ui::InGame;
        let mut settings = client.settings.clone();
        settings.keys = client.settings.keys.clone();
        let mut rig = Rig {
            client,
            to_net,
            to_game,
            settings,
            input: InputState::new(),
            camera: Camera::default(),
            ticks: 0,
            attack_down: false,
            use_down: false,
            mode,
            target,
            _dir: dir,
        };
        let pitch = rig.target_pitch();
        let mut inbound = vec![S2CPlay::PlayerPositionLook(s2c::PlayerPositionLook {
            x: 0.5,
            y: 64.0,
            z: 0.5,
            yaw: 0.0,
            pitch,
            flags: 0,
        })];
        if target == Target::Mob {
            let fixed = |v: f64| (v * 32.0).floor() as i32;
            inbound.push(S2CPlay::SpawnMob(s2c::SpawnMob {
                entity_id: MOB,
                entity_type: 90,
                x: fixed(0.5),
                y: fixed(64.0),
                z: fixed(2.5),
                yaw: mc_protocol::Angle(0),
                pitch: mc_protocol::Angle(0),
                head_yaw: mc_protocol::Angle(0),
                velocity_x: 0,
                velocity_y: 0,
                velocity_z: 0,
                metadata: Vec::new(),
            }));
        }
        for packet in inbound {
            rig.to_game
                .try_send(ToGame::Packet(packet))
                .expect("channel");
        }
        for _ in 0..3 {
            rig.step(&[]);
        }
        Some(rig)
    }

    /// The pitch that puts the crosshair on the target.
    fn target_pitch(&self) -> f32 {
        if self.target == Target::Sky {
            PITCH_SKY
        } else {
            PITCH_AHEAD
        }
    }

    fn world(&mut self) -> &mut mc_world::World {
        &mut self
            .client
            .session
            .as_mut()
            .expect("session")
            .state_mut()
            .world
    }

    /// Everything the client sent since the last call.
    fn sent(&mut self) -> Vec<C2SPlay> {
        let mut out = Vec::new();
        while let Ok(message) = self.to_net.try_recv() {
            if let ToNet::Send(packet) = message {
                out.push(packet);
            }
        }
        out
    }

    /// Apply `presses`, then run one tick as the shell does: the inbound queue, then the tick.
    /// Returns what went on the wire.
    fn step(&mut self, presses: &[Press]) -> Vec<C2SPlay> {
        for &press in presses {
            let (input, down) = match press {
                Press::AttackDown => (Input::MOUSE_LEFT, true),
                Press::AttackUp => (Input::MOUSE_LEFT, false),
                Press::UseDown => (Input::MOUSE_RIGHT, true),
                Press::UseUp => (Input::MOUSE_RIGHT, false),
                Press::UseTap => {
                    self.settings.keys.set_state(Input::MOUSE_RIGHT, true);
                    self.settings.keys.set_state(Input::MOUSE_RIGHT, false);
                    self.use_down = false;
                    continue;
                }
                Press::LookAway | Press::LookBack => {
                    let pitch = if press == Press::LookAway {
                        PITCH_SKY
                    } else {
                        self.target_pitch()
                    };
                    self.client
                        .session
                        .as_mut()
                        .and_then(Session::predictor_mut)
                        .expect("predictor")
                        .state
                        .pitch = pitch;
                    continue;
                }
                Press::Chat => {
                    let key = Input::Key(winit::keyboard::KeyCode::KeyT);
                    self.settings.keys.set_state(key, true);
                    self.settings.keys.set_state(key, false);
                    continue;
                }
                Press::Pause => {
                    self.client.show_screen(Some(Ui::Pause(Box::new(
                        mc_ui::screens::pause::PauseScreen::new(),
                    ))));
                    continue;
                }
                Press::CloseScreen => {
                    self.client.show_screen(None);
                    continue;
                }
            };
            let held = if input == Input::MOUSE_LEFT {
                &mut self.attack_down
            } else {
                &mut self.use_down
            };
            if *held != down {
                *held = down;
                self.settings.keys.set_state(input, down);
            }
        }
        ShellApp::before_ticks(&mut self.client, &mut self.camera);
        self.ticks += 1;
        ShellApp::tick(
            &mut self.client,
            &mut TickCtx {
                input: &mut self.input,
                settings: &mut self.settings,
                camera: &mut self.camera,
                tick: self.ticks,
            },
        );
        self.sent()
    }

    /// Reset the rig for a scenario: a fresh controller and bindings, the target rebuilt, `held`
    /// in hotbar slot 0, 1.7 Animations as `animations` says, two quiet ticks.
    fn prepare(&mut self, held: &Held, animations: Animations) {
        if !matches!(self.client.ui, Ui::InGame) {
            self.client.show_screen(None);
        }
        self.client.controller = PlayerController::new();
        self.client.x4 = Default::default();
        self.client.damaged_blocks.clear();
        let pitch = self.target_pitch();
        self.client
            .session
            .as_mut()
            .and_then(Session::predictor_mut)
            .expect("predictor")
            .state
            .pitch = pitch;
        self.settings.keys = self.client.settings.keys.clone();
        self.attack_down = false;
        self.use_down = false;
        let target = self.target;
        let world = self.world();
        for x in -2..=2 {
            for y in 64..=66 {
                for z in -1..=4 {
                    world.set_block(BlockPos::new(x, y, z), BlockState::AIR);
                }
            }
        }
        // The floor under the target may have been dug.
        for x in -3..=3 {
            for z in -3..=5 {
                mc_render::terrain::fixture::place(
                    world,
                    BlockPos::new(x, 63, z),
                    "minecraft:stone",
                );
            }
        }
        match target {
            Target::Dirt => mc_render::terrain::fixture::place(world, AHEAD, "minecraft:dirt"),
            Target::Chest => world.set_block(AHEAD, BlockState::new(BlockId(54), 2)),
            Target::Door => {
                // Lower half facing west in its meta, which `BlockDoor.getFacing` turns into a
                // closed door whose slab lies along the near (north) side of the cell.
                world.set_block(AHEAD, BlockState::new(BlockId(64), 1));
                world.set_block(AHEAD.up(), BlockState::new(BlockId(64), 8));
            }
            Target::Flower => world.set_block(AHEAD, BlockState::new(BlockId(38), 0)),
            Target::Mob | Target::Sky => {}
        }
        self.client.player_hud.selected_slot = 0;
        self.client
            .player_container
            .set_slot_contents(HOTBAR_SLOT_OFFSET, held.stack.clone());
        self.client.player_container.set_slot_contents(
            9,
            held.arrows.then_some(mc_protocol::ItemStack {
                item_id: 262,
                count: 64,
                damage: 0,
                nbt: None,
            }),
        );
        self.client.refresh_hotbar();
        self.client.player_hud.food = held.food;
        let settings = &mut self.client.mods.settings;
        settings.set_enabled(OLD_ANIMATIONS, animations != Animations::Off);
        if let Some(descriptor) = mc_mods::catalog::find(OLD_ANIMATIONS) {
            for option in descriptor.options {
                settings.set_bool(OLD_ANIMATIONS, option.id, true);
            }
        }
        settings.set_bool(
            OLD_ANIMATIONS,
            USE_STOPS_MINING,
            animations != Animations::KeepMining,
        );
        for _ in 0..2 {
            self.step(&[]);
        }
    }

    /// Check the crosshair is where the target says.
    fn assert_aim(&mut self) {
        self.client.update_hit_result();
        match (self.target, self.client.hit) {
            (
                Target::Dirt | Target::Chest | Target::Door | Target::Flower,
                HitResult::Block(hit),
            ) => {
                assert_eq!(hit.pos, AHEAD, "{:?}", self.target);
                assert_eq!(hit.face, mc_math::Facing::North, "{:?}", self.target);
            }
            (Target::Mob, HitResult::Entity(entity)) => assert_eq!(entity.network_id, MOB),
            (Target::Sky, HitResult::Miss) => {}
            (target, hit) => panic!("{target:?}: the crosshair is on {hit:?}"),
        }
    }

    /// Run `script` with `held` and `animations` from a fresh state. The server's side is
    /// simulated for the one thing a client waits on: a food or drink use the server started
    /// finishes 32 movement packets later with entity status 9.
    fn run(&mut self, held: &Held, animations: Animations, script: &Script) -> Run {
        self.run_presses(held, animations, script.ticks, script.presses)
    }

    /// [`Self::run`] for `ticks` ticks of `presses`.
    fn run_presses(
        &mut self,
        held: &Held,
        animations: Animations,
        ticks_wanted: usize,
        script_presses: &[(usize, Press)],
    ) -> Run {
        self.prepare(held, animations);
        self.assert_aim();
        // The server's food level, which a finished meal raises (as the client's does).
        let mut food = held.food;
        let mut checker = OrderChecker::new(
            (held.starts)(self.mode, food),
            self.mode == GameMode::Creative,
        );
        let mut ticks = Vec::new();
        let mut carried = Vec::new();
        let (mut attack, mut let_go, mut replayed) = (Vec::new(), Vec::new(), Vec::new());
        // The server's item use: movement packets left until it finishes.
        let mut server_use: Option<Option<u32>> = None;
        let mut use_since_start = false;
        for tick in 0..ticks_wanted {
            let presses: Vec<Press> = script_presses
                .iter()
                .filter(|(at, _)| *at == tick)
                .map(|(_, press)| *press)
                .collect();
            let replays = self.client.x4_replays();
            let sent = self.step(&presses);
            attack.push(self.attack_down);
            let_go.push(self.client.x4_lets_go_of_attack());
            replayed.push(self.client.x4_replays() != replays);
            let use_starts = (held.starts)(self.mode, food);
            checker.use_starts = use_starts;
            let world = &self.client.session.as_ref().expect("session").state().world;
            checker.tick(&sent, &|pos| world.block_at(pos).props().is_air());
            let mut finished = false;
            for packet in &sent {
                match packet {
                    C2SPlay::PlayerBlockPlacement(place)
                        if place.placed_block_direction == 255 && use_starts =>
                    {
                        server_use = Some(held.finishes_after);
                        use_since_start = true;
                    }
                    C2SPlay::PlayerDigging(dig) => match dig.status {
                        PlayerDiggingStatus::ReleaseUseItem => server_use = None,
                        PlayerDiggingStatus::StartDestroyBlock => use_since_start = false,
                        PlayerDiggingStatus::StopDestroyBlock if use_since_start => {
                            carried.push(format!(
                                "tick {tick}: {} with no START since an item use began",
                                describe(packet)
                            ));
                        }
                        _ => {}
                    },
                    packet if is_flying(packet) => {
                        if let Some(Some(left)) = &mut server_use {
                            *left -= 1;
                            if *left == 0 {
                                finished = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            if finished {
                server_use = None;
                food = (food + held.heals).min(20);
                checker.server_finished_use();
                // `EntityPlayerMP.onItemUseFinish` -> S19 status 9, read before the next tick.
                self.to_game
                    .try_send(ToGame::Packet(S2CPlay::EntityStatus(s2c::EntityStatus {
                        entity_id: 1,
                        opcode: 9,
                    })))
                    .expect("channel");
            }
            ticks.push(sent.iter().map(describe).collect());
        }
        Run {
            ticks,
            findings: checker.findings,
            carried,
            attack,
            let_go,
            replayed,
        }
    }
}

/// Every game mode's targets, items, scripts and 1.7 Animations settings: no order finding, no
/// dig progress kept across a use with "Using items stops mining" on, the cosmetic options
/// alone sending exactly vanilla's packets, and "Using items stops mining" sending exactly the
/// packets of vanilla 1.8.9 driven by hand the way it drove attack ([`Run::vanilla_input`]).
/// Returns how many runs it acted in; `None` without the vanilla jar.
fn matrix(mode: GameMode, items: &[&str]) -> Option<usize> {
    let all = held_items();
    let mut failures = Vec::new();
    let mut runs = 0;
    let mut acted = 0;
    for target in [
        Target::Dirt,
        Target::Chest,
        Target::Door,
        Target::Flower,
        Target::Mob,
        Target::Sky,
    ] {
        let mut rig = Rig::new(mode, target)?;
        for held in all.iter().filter(|held| items.contains(&held.name)) {
            for script in SCRIPTS {
                let label = format!("{mode:?}, {target:?}, {}, {}", held.name, script.name);
                let off = rig.run(held, Animations::Off, script);
                let keep = rig.run(held, Animations::KeepMining, script);
                let on = rig.run(held, Animations::AllOn, script);
                runs += 3;
                for (animations, run) in [("off", &off), ("on", &on), ("on, keep mining", &keep)] {
                    if !run.findings.is_empty() {
                        failures.push(format!(
                            "{label}, 1.7 Animations {animations}: {}\n{}",
                            run.findings(),
                            run.render()
                        ));
                    }
                }
                if keep.ticks != off.ticks {
                    failures.push(format!(
                        "{label}: 1.7 Animations' cosmetic options changed the packets\n\
                         off:\n{}on, keep mining:\n{}",
                        off.render(),
                        keep.render()
                    ));
                }
                if !on.carried.is_empty() {
                    failures.push(format!(
                        "{label}, 1.7 Animations on: dig progress kept across a use: {:?}\n{}",
                        on.carried,
                        on.render()
                    ));
                }
                // A use press the dig dropped runs on the very next tick or not at all.
                for (tick, _) in on.replayed.iter().enumerate().filter(|(_, late)| **late) {
                    let pressed = script.presses.iter().any(|&(at, press)| {
                        at + 1 == tick && matches!(press, Press::UseTap | Press::UseDown)
                    });
                    if !pressed {
                        failures.push(format!(
                            "{label}, 1.7 Animations on: a use press run at tick {tick}, with no \
                             press on the tick before\n{}",
                            on.render()
                        ));
                    }
                }
                let by_hand = on.vanilla_input(script.presses);
                let vanilla = if by_hand.as_slice() == script.presses {
                    off
                } else {
                    runs += 1;
                    acted += 1;
                    rig.run_presses(held, Animations::Off, script.ticks, &by_hand)
                };
                if on.ticks != vanilla.ticks {
                    failures.push(format!(
                        "{label}: 1.7 Animations on is not vanilla 1.8.9 with the input \
                         {by_hand:?}\nvanilla:\n{}on:\n{}",
                        vanilla.render(),
                        on.render()
                    ));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {runs} runs failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
    Some(acted)
}

const EVERY_ITEM: &[&str] = &[
    "sword",
    "steak, hungry",
    "steak, full",
    "golden apple",
    "bow with arrows",
    "bow without arrows",
    "potion",
    "splash potion",
    "dirt block",
    "empty hand",
];

#[test]
fn survival_clicks_pass_the_order_rules() {
    if let Some(acted) = matrix(GameMode::Survival, EVERY_ITEM) {
        assert!(acted > 0, "\"Using items stops mining\" never acted");
    }
}

#[test]
fn creative_clicks_pass_the_order_rules() {
    matrix(GameMode::Creative, EVERY_ITEM);
}

#[test]
fn adventure_clicks_pass_the_order_rules() {
    matrix(GameMode::Adventure, EVERY_ITEM);
}

// ---- the sequences, written out -------------------------------------------------------------

/// The held item of the matrix called `name`.
fn held(name: &str) -> Held {
    held_items()
        .into_iter()
        .find(|held| held.name == name)
        .unwrap_or_else(|| panic!("no held item {name}"))
}

/// The script of the matrix called `name`.
fn script(name: &str) -> &'static Script {
    SCRIPTS
        .iter()
        .find(|script| script.name == name)
        .unwrap_or_else(|| panic!("no script {name}"))
}

/// Vanilla 1.8.9, packet for packet: a sword on dirt, attack held, use pressed on tick 6 and
/// held to tick 30. The press can do nothing until the dirt breaks.
#[test]
fn vanilla_drops_a_use_press_during_a_dig() {
    let Some(mut rig) = Rig::new(GameMode::Survival, Target::Dirt) else {
        return;
    };
    let run = rig.run(
        &held("sword"),
        Animations::Off,
        script("attack held, then use pressed and held"),
    );
    let expected = spans(
        70,
        &[
            // `clickMouse`: `swingItem` (`Minecraft.java:1526`), `clickBlock` (`:1550`) sends
            // START (`PlayerControllerMP.java:243`); `sendClickBlockToController` (`:2168`) then
            // damages the block (`onPlayerDamageBlock`, `:1509`) and swings (`:1512`).
            (0, "swing, start 0,64,2 north, swing, move"),
            // The press on tick 6 and the held-button repeat (`:2163`) after it are dropped:
            // `rightClickMouse` returns at `if (!playerController.getIsHittingBlock())`
            // (`:1572`), before `rightClickDelayTimer = 4` (`:1574`).
            (1, "swing, move"),
            // The 15th damage tick breaks dirt (`PlayerControllerMP.java:324`), and
            // `blockHitDelay = 5` (`:328`).
            (14, "stop 0,64,2 north, swing, move"),
            // The repeat goes through at last, at the floor behind: the targeted C08 (`:424`),
            // no swing (a sword places nothing), the untargeted C08 (`sendUseItem`, `:465`).
            (15, "place 0,63,2 up, use, move"),
            (16, "move"),
            // Use let go: RELEASE (`onStoppedUsingItem`, `:579`; `Minecraft.java:2127`); attack
            // is held, so `onPlayerDamageBlock` counts `blockHitDelay` down, swinging (`:291`).
            (30, "release 0,0,0 down, swing, move"),
            (31, "swing, move"),
            // A new dig, at the floor.
            (35, "start 0,63,2 up, swing, move"),
            (36, "swing, move"),
            // Attack let go: `resetBlockRemoving` (`:278`).
            (55, "abort 0,63,2 down, move"),
            (56, "move"),
        ],
    );
    assert_ticks("vanilla, sword", &run, &expected);
}

/// "Using items stops mining" in the reported case: attack held on dirt with a sword or food,
/// use pressed on tick 6 and held to tick 30. It used to send ABORT and both C08s in tick 6
/// (twice "PacketOrderI type=place/use, digging=true"), and to finish the dig after the use from
/// the old START (dig progress kept across the use). Now: tick 6 is vanilla's release of attack
/// (ABORT), tick 7 its right click (the held-button repeat), and tick 31, the first tick after
/// the use, a fresh press: swing, START from zero, swing.
#[test]
fn use_stops_mining_lets_go_of_attack_then_presses_it_again() {
    let Some(mut rig) = Rig::new(GameMode::Survival, Target::Dirt) else {
        return;
    };
    let expected = spans(
        70,
        &[
            (0, "swing, start 0,64,2 north, swing, move"),
            (1, "swing, move"),
            (6, "abort 0,64,2 down, move"),
            (7, "place 0,64,2 north, use, move"),
            (8, "move"),
            (30, "release 0,0,0 down, move"),
            (31, "swing, start 0,64,2 north, swing, move"),
            (32, "swing, move"),
            (45, "stop 0,64,2 north, swing, move"),
            (46, "swing, move"),
            (51, "start 0,63,2 up, swing, move"),
            (52, "swing, move"),
            (55, "abort 0,63,2 down, move"),
            (56, "move"),
        ],
    );
    for item in ["sword", "steak, hungry"] {
        let run = rig.run(
            &held(item),
            Animations::AllOn,
            script("attack held, then use pressed and held"),
        );
        assert_ticks(item, &run, &expected);
    }
}

/// The reported "progress saved" case: eating twice while mining. The dig after the first meal
/// used to resume without a START (and without `isHittingBlock`), so the second press went
/// straight through with no ABORT, and the dig finished right after the second meal from the
/// progress it had before it. Now each meal is let go of attack, then eaten, then a fresh press.
#[test]
fn use_stops_mining_keeps_no_progress_across_a_second_use() {
    let Some(mut rig) = Rig::new(GameMode::Survival, Target::Dirt) else {
        return;
    };
    let run = rig.run(
        &held("steak, hungry"),
        Animations::AllOn,
        script("attack held, use pressed and let go twice"),
    );
    let expected = spans(
        90,
        &[
            (0, "swing, start 0,64,2 north, swing, move"),
            (1, "swing, move"),
            (6, "abort 0,64,2 down, move"),
            (7, "place 0,64,2 north, use, move"),
            (8, "move"),
            (16, "release 0,0,0 down, move"),
            (17, "swing, start 0,64,2 north, swing, move"),
            (18, "swing, move"),
            (30, "abort 0,64,2 down, move"),
            (31, "place 0,64,2 north, use, move"),
            (32, "move"),
            (40, "release 0,0,0 down, move"),
            (41, "swing, start 0,64,2 north, swing, move"),
            (42, "swing, move"),
            (55, "stop 0,64,2 north, swing, move"),
            (56, "swing, move"),
            (61, "start 0,63,2 up, swing, move"),
            (62, "swing, move"),
            (80, "abort 0,63,2 down, move"),
            (81, "move"),
        ],
    );
    assert_ticks("steak, twice", &run, &expected);
}

/// A use button tapped between two ticks during a dig: dropped on its tick (the dig is
/// cancelled there), run on the next one, as a 1.8.9 player's tap right after letting go of
/// attack would be. The sword blocks for that one tick.
#[test]
fn use_stops_mining_runs_a_tapped_use_a_tick_late() {
    let Some(mut rig) = Rig::new(GameMode::Survival, Target::Dirt) else {
        return;
    };
    let run = rig.run(
        &held("sword"),
        Animations::AllOn,
        script("attack held, use tapped"),
    );
    let expected = spans(
        50,
        &[
            (0, "swing, start 0,64,2 north, swing, move"),
            (1, "swing, move"),
            (6, "abort 0,64,2 down, move"),
            (7, "place 0,64,2 north, use, move"),
            (8, "release 0,0,0 down, move"),
            (9, "swing, start 0,64,2 north, swing, move"),
            (10, "swing, move"),
            (23, "stop 0,64,2 north, swing, move"),
            (24, "swing, move"),
            (29, "start 0,63,2 up, swing, move"),
            (30, "swing, move"),
            (40, "abort 0,63,2 down, move"),
            (41, "move"),
        ],
    );
    assert_ticks("sword, tapped", &run, &expected);
}

/// A screen lets go of every button and drops their presses (`displayGuiScreen` ->
/// `KeyBinding.unPressAllKeys`), so it ends what "Using items stops mining" held back: the
/// dropped tap is not run after chat opened in the next tick's input, nor after a screen that
/// opened between two ticks, and attack still held through a screen is not pressed again.
#[test]
fn use_stops_mining_ends_at_a_screen() {
    let Some(mut rig) = Rig::new(GameMode::Survival, Target::Dirt) else {
        return;
    };
    let run = rig.run(
        &held("sword"),
        Animations::AllOn,
        script("attack held, use tapped, then a screen"),
    );
    let expected = spans(
        50,
        &[
            (0, "swing, start 0,64,2 north, swing, move"),
            (1, "swing, move"),
            (6, "abort 0,64,2 down, move"),
            // Chat opens before this tick's clicks.
            (7, "move"),
            (16, "swing, start 0,64,2 north, swing, move"),
            (17, "swing, move"),
            (22, "abort 0,64,2 down, move"),
            // A screen opened before this tick; it closes on tick 28.
            (23, "move"),
        ],
    );
    assert_ticks("sword, screens", &run, &expected);
}

/// A glance off the block and back cancels a dig (ABORT) and resumes it without a START or
/// `isHittingBlock` (`PlayerControllerMP.isHittingPosition`, `:363`, does not ask for it), so a
/// use press goes through. Vanilla keeps that dig's progress across the use (seven damage ticks
/// before it, eight after: STOP on tick 37). "Using items stops mining" drops it when the use
/// begins and presses attack afresh after it.
#[test]
fn use_stops_mining_drops_the_progress_of_a_resumed_dig() {
    let Some(mut rig) = Rig::new(GameMode::Survival, Target::Dirt) else {
        return;
    };
    let glance = script("attack held, a glance away and back, then use");
    let vanilla = rig.run(&held("sword"), Animations::Off, glance);
    let before_the_use = [
        (0, "swing, start 0,64,2 north, swing, move"),
        (1, "swing, move"),
        // `sendClickBlockToController(true)` at the sky: `resetBlockRemoving` (`:1517`).
        (4, "abort 0,64,2 down, move"),
        // Back on the block: `onPlayerDamageBlock` resumes it, no START (`:301`).
        (5, "swing, move"),
        (12, "place 0,64,2 north, use, move"),
        (13, "move"),
    ];
    let mut expected = before_the_use.to_vec();
    expected.extend([
        (30, "release 0,0,0 down, swing, move"),
        (31, "swing, move"),
        (37, "stop 0,64,2 north, swing, move"),
        (38, "swing, move"),
        (43, "start 0,63,2 up, swing, move"),
        (44, "swing, move"),
        (55, "abort 0,63,2 down, move"),
        (56, "move"),
    ]);
    assert_ticks("vanilla, glance", &vanilla, &spans(70, &expected));

    let on = rig.run(&held("sword"), Animations::AllOn, glance);
    let mut expected = before_the_use.to_vec();
    expected.extend([
        (30, "release 0,0,0 down, move"),
        (31, "swing, start 0,64,2 north, swing, move"),
        (32, "swing, move"),
        (45, "stop 0,64,2 north, swing, move"),
        (46, "swing, move"),
        (51, "start 0,63,2 up, swing, move"),
        (52, "swing, move"),
        (55, "abort 0,63,2 down, move"),
        (56, "move"),
    ]);
    assert_ticks("on, glance", &on, &spans(70, &expected));
}
