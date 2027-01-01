//! The payloads of the `StreamId::Client(kind)` records.
//!
//! A replay holds the clientbound packets the client applied (the `StreamId::Packet`) plus
//! everything the packets alone cannot reproduce. Those are the records here:
//!
//! | kind | record | when | what |
//! |---|---|---|---|
//! | 1 | [`SessionRecord`] | recording start, every world join | seeds and view settings |
//! | 2 | [`TickRecord`] | after every client tick | that tick's inputs, then the player's state |
//! | 3 | [`FrameRecord`] | every rendered frame (at most one per [`FRAME_MIN_INTERVAL_MICROS`]) | look, partial tick |
//! | 4 | [`SoundRecord`] | every sound the client started | the request and the resolved variant |
//! | 5 | [`EventRecord`] | rare local events | F1, camera, markers |
//!
//! # Encoding
//!
//! Little-endian, with LEB128 varints for counters. Every payload starts with a version byte.
//! Decoders read what they know and ignore trailing bytes, and a payload that ends early decodes
//! the missing tail as defaults, so a newer client can add fields at the end of a record without
//! breaking older replays (and an older client can still play a newer replay's known fields).
//!
//! Floats are stored as their exact bits: playback must reproduce the recorded positions,
//! rotations and partial ticks bit for bit. The file's compressor takes care of the
//! many fields that do not change from one tick to the next.

use mc_math::DVec3;
use mc_physics::state::{MoveInput, PhysicsState};

/// [`SessionRecord`].
pub(crate) const KIND_SESSION: u8 = 1;
/// [`TickRecord`].
pub(crate) const KIND_TICK: u8 = 2;
/// [`FrameRecord`].
pub(crate) const KIND_FRAME: u8 = 3;
/// [`SoundRecord`].
pub(crate) const KIND_SOUND: u8 = 4;
/// [`EventRecord`].
pub(crate) const KIND_EVENT: u8 = 5;

/// Frames closer together than this are not all recorded: a player at 2000 fps would otherwise
/// write 2000 frame records a second. 2 ms keeps every frame up to 500 fps, and above that the
/// look between two kept frames is interpolated (a 2 ms gap is far below what an eye can see).
pub(crate) const FRAME_MIN_INTERVAL_MICROS: u64 = 2_000;

/// The enchantment glint's clock repeats every `lcm(3000, 4873)` ms (its two scroll periods), so
/// recording it modulo this keeps both phases exact in a few bytes.
pub(crate) const GLINT_CLOCK_PERIOD_MS: u64 = 3_000 * 4_873;

// ---------------------------------------------------------------------------------------------
// Bytes
// ---------------------------------------------------------------------------------------------

/// An append-only little-endian writer over a reused buffer, so recording allocates nothing per
/// record once the buffer has grown.
#[derive(Debug)]
pub(crate) struct Writer<'a>(&'a mut Vec<u8>);

impl<'a> Writer<'a> {
    /// Clear `out` and write into it.
    pub(crate) fn reuse(out: &'a mut Vec<u8>) -> Self {
        out.clear();
        Self(out)
    }

    pub(crate) fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    pub(crate) fn bool(&mut self, value: bool) {
        self.0.push(u8::from(value));
    }

    pub(crate) fn varint(&mut self, mut value: u64) {
        loop {
            let byte = (value & 0x7F) as u8;
            value >>= 7;
            if value == 0 {
                self.0.push(byte);
                return;
            }
            self.0.push(byte | 0x80);
        }
    }

    /// A signed varint, zigzag-encoded so small negative numbers stay small.
    pub(crate) fn svarint(&mut self, value: i64) {
        self.varint(((value << 1) ^ (value >> 63)) as u64);
    }

    pub(crate) fn f32(&mut self, value: f32) {
        self.0.extend_from_slice(&value.to_bits().to_le_bytes());
    }

    pub(crate) fn f64(&mut self, value: f64) {
        self.0.extend_from_slice(&value.to_bits().to_le_bytes());
    }

    pub(crate) fn i64(&mut self, value: i64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    pub(crate) fn dvec3(&mut self, value: DVec3) {
        self.f64(value.x);
        self.f64(value.y);
        self.f64(value.z);
    }

    pub(crate) fn str(&mut self, value: &str) {
        self.varint(value.len() as u64);
        self.0.extend_from_slice(value.as_bytes());
    }
}

/// A forgiving reader: past the end, every read returns the type's default and
/// [`Reader::short`] turns true, which is how an older record decodes under a newer layout.
#[derive(Debug)]
pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    short: bool,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            at: 0,
            short: false,
        }
    }

    /// Whether a read ran past the end of the payload.
    pub(crate) fn short(&self) -> bool {
        self.short
    }

    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let end = self.at.checked_add(N)?;
        if end > self.bytes.len() {
            self.short = true;
            self.at = self.bytes.len();
            return None;
        }
        let mut out = [0u8; N];
        out.copy_from_slice(&self.bytes[self.at..end]);
        self.at = end;
        Some(out)
    }

    pub(crate) fn u8(&mut self) -> u8 {
        self.take::<1>().map_or(0, |b| b[0])
    }

    pub(crate) fn bool(&mut self) -> bool {
        self.u8() != 0
    }

    pub(crate) fn varint(&mut self) -> u64 {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let Some([byte]) = self.take::<1>() else {
                return value;
            };
            value |= u64::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return value;
            }
        }
        value
    }

    pub(crate) fn svarint(&mut self) -> i64 {
        let raw = self.varint();
        ((raw >> 1) as i64) ^ -((raw & 1) as i64)
    }

    pub(crate) fn f32(&mut self) -> f32 {
        self.take::<4>()
            .map_or(0.0, |b| f32::from_bits(u32::from_le_bytes(b)))
    }

    pub(crate) fn f64(&mut self) -> f64 {
        self.take::<8>()
            .map_or(0.0, |b| f64::from_bits(u64::from_le_bytes(b)))
    }

    pub(crate) fn i64(&mut self) -> i64 {
        self.take::<8>().map_or(0, i64::from_le_bytes)
    }

    pub(crate) fn dvec3(&mut self) -> DVec3 {
        let x = self.f64();
        let y = self.f64();
        let z = self.f64();
        DVec3::new(x, y, z)
    }

    pub(crate) fn str(&mut self) -> String {
        let len = self.varint() as usize;
        let end = self.at.saturating_add(len).min(self.bytes.len());
        if end - self.at < len {
            self.short = true;
        }
        let text = String::from_utf8_lossy(&self.bytes[self.at..end]).into_owned();
        self.at = end;
        text
    }
}

// ---------------------------------------------------------------------------------------------
// SESSION
// ---------------------------------------------------------------------------------------------

/// Written when a recording starts and again at every world join. Carries what playback must set
/// up before the following records mean the same thing they meant while recording.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SessionRecord {
    /// The client's tick counter when this was written.
    pub(crate) client_tick: u64,
    /// The seed the particle system's generator was re-seeded with at this point.
    pub(crate) particle_seed: i64,
    /// The seed the entity tracker's per-entity generators were re-seeded with (0 = not seeded).
    pub(crate) entity_seed: i64,
    /// `thirdPersonView` (0 first person, 1 back, 2 front).
    pub(crate) third_person_view: u8,
    /// The FOV setting, degrees.
    pub(crate) fov: f32,
    /// `viewBobbing`.
    pub(crate) view_bobbing: bool,
    /// F1: the HUD was hidden.
    pub(crate) hud_hidden: bool,
    /// The enchantment-glint clock at this point, modulo [`GLINT_CLOCK_PERIOD_MS`]; frame
    /// records carry the steps from here.
    pub(crate) glint_ms: u64,
    /// The HUD records the recording writes
    /// (`mhud::HUD_RECORDS_VERSION`; 0 in a recording made before them, whose session records end
    /// after `glint_ms`).
    pub(crate) hud: u8,
}

impl SessionRecord {
    const VERSION: u8 = 1;

    #[cfg(test)]
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(40);
        self.encode_into(&mut out);
        out
    }

    /// [`Self::encode`] into a reused buffer (cleared first).
    pub(crate) fn encode_into(&self, out: &mut Vec<u8>) {
        let mut w = Writer::reuse(out);
        w.u8(Self::VERSION);
        w.varint(self.client_tick);
        w.i64(self.particle_seed);
        w.i64(self.entity_seed);
        w.u8(self.third_person_view);
        w.f32(self.fov);
        w.bool(self.view_bobbing);
        w.bool(self.hud_hidden);
        w.varint(self.glint_ms);
        w.u8(self.hud);
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        if r.u8() == 0 {
            return None;
        }
        Some(Self {
            client_tick: r.varint(),
            particle_seed: r.i64(),
            entity_seed: r.i64(),
            third_person_view: r.u8(),
            fov: r.f32(),
            view_bobbing: r.bool(),
            hud_hidden: r.bool(),
            glint_ms: r.varint(),
            hud: r.u8(),
        })
    }
}

// ---------------------------------------------------------------------------------------------
// TICK
// ---------------------------------------------------------------------------------------------

/// The game key bindings a tick's input handling reads, in a fixed order. Their index is the bit
/// in [`KeyRecord::held`] and the id in [`KeyRecord::presses`]; append only.
pub(crate) const RECORDED_BINDINGS: [&str; 17] = [
    mc_render::input::keys::ATTACK,
    mc_render::input::keys::USE_ITEM,
    mc_render::input::keys::PICK_ITEM,
    mc_render::input::keys::DROP,
    mc_render::input::keys::PLAYER_LIST,
    mc_render::input::keys::SPECTATOR_OUTLINES,
    mc_render::input::keys::TOGGLE_PERSPECTIVE,
    mc_render::input::keys::SMOOTH_CAMERA,
    "key.hotbar.1",
    "key.hotbar.2",
    "key.hotbar.3",
    "key.hotbar.4",
    "key.hotbar.5",
    "key.hotbar.6",
    "key.hotbar.7",
    "key.hotbar.8",
    "key.hotbar.9",
];

/// The game key bindings at the start of one tick's input handling.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct KeyRecord {
    /// Bit `i` set: [`RECORDED_BINDINGS`]`[i]` was held.
    pub(crate) held: u32,
    /// `(binding index, queued presses)` for every binding with at least one queued press.
    pub(crate) presses: Vec<(u8, u8)>,
    /// Mouse-wheel notches queued for the hotbar this tick.
    pub(crate) hotbar_scroll: i32,
    /// Control was down (Ctrl+Q drops the whole stack).
    pub(crate) ctrl: bool,
}

impl KeyRecord {
    fn encode(&self, w: &mut Writer<'_>) {
        w.varint(u64::from(self.held));
        w.varint(self.presses.len() as u64);
        for (index, count) in &self.presses {
            w.u8(*index);
            w.u8(*count);
        }
        w.svarint(i64::from(self.hotbar_scroll));
        w.bool(self.ctrl);
    }

    fn decode(r: &mut Reader<'_>) -> Self {
        let held = r.varint() as u32;
        let count = (r.varint() as usize).min(RECORDED_BINDINGS.len());
        let mut presses = Vec::with_capacity(count);
        for _ in 0..count {
            let index = r.u8();
            let presses_queued = r.u8();
            presses.push((index, presses_queued));
        }
        Self {
            held,
            presses,
            hotbar_scroll: r.svarint() as i32,
            ctrl: r.bool(),
        }
    }
}

/// [`MoveInput`]'s keys, one bit each.
fn move_bits(input: &MoveInput) -> u8 {
    u8::from(input.forward)
        | u8::from(input.back) << 1
        | u8::from(input.left) << 2
        | u8::from(input.right) << 3
        | u8::from(input.jump) << 4
        | u8::from(input.sneak) << 5
        | u8::from(input.sprint) << 6
        | u8::from(input.using_item) << 7
}

fn move_input_from(bits: u8, yaw: f32, pitch: f32) -> MoveInput {
    MoveInput {
        forward: bits & 1 != 0,
        back: bits & 2 != 0,
        left: bits & 4 != 0,
        right: bits & 8 != 0,
        jump: bits & 16 != 0,
        sneak: bits & 32 != 0,
        sprint: bits & 64 != 0,
        using_item: bits & 128 != 0,
        yaw,
        pitch,
    }
}

/// [`MoveInput`] as passed to `Client::tick`.
fn encode_move_input(w: &mut Writer<'_>, input: &MoveInput) {
    w.u8(move_bits(input));
    w.f32(input.yaw);
    w.f32(input.pitch);
}

fn decode_move_input(r: &mut Reader<'_>) -> MoveInput {
    let bits = r.u8();
    let yaw = r.f32();
    let pitch = r.f32();
    move_input_from(bits, yaw, pitch)
}

/// The local player's simulated state right after its own tick: everything the camera, the hand,
/// the F5 body, footsteps and the HUD read from `PhysicsState`.
///
/// Playback writes these back over the re-simulated player every tick, so a replay recorded by
/// an older build plays back the recorded movement exactly even after the physics changed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PlayerStateRecord {
    pub(crate) pos: DVec3,
    pub(crate) prev_pos: DVec3,
    pub(crate) vel: DVec3,
    pub(crate) yaw: f32,
    pub(crate) pitch: f32,
    pub(crate) fall_distance: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) jump_movement_factor: f32,
    pub(crate) prev_move_forward: f32,
    pub(crate) move_strafing: f32,
    pub(crate) move_forward: f32,
    pub(crate) distance_walked_modified: f32,
    pub(crate) prev_distance_walked_modified: f32,
    pub(crate) prev_camera_yaw: f32,
    pub(crate) camera_yaw: f32,
    pub(crate) prev_camera_pitch: f32,
    pub(crate) camera_pitch: f32,
    pub(crate) prev_render_arm_yaw: f32,
    pub(crate) render_arm_yaw: f32,
    pub(crate) prev_render_arm_pitch: f32,
    pub(crate) render_arm_pitch: f32,
    pub(crate) distance_walked_on_step_modified: f32,
    pub(crate) limb_swing: f32,
    pub(crate) limb_swing_amount: f32,
    pub(crate) prev_limb_swing_amount: f32,
    pub(crate) jump_ticks: i32,
    pub(crate) sprint_toggle_timer: i32,
    pub(crate) sprinting_ticks_left: i32,
    pub(crate) next_step_distance: i32,
    pub(crate) fly_toggle_timer: i32,
    pub(crate) portal_cooldown: i32,
    pub(crate) on_ground: bool,
    pub(crate) sprinting: bool,
    pub(crate) sneaking: bool,
    pub(crate) collided_horizontally: bool,
    pub(crate) collided_vertically: bool,
    pub(crate) in_water: bool,
    pub(crate) in_web: bool,
    pub(crate) jumping: bool,
    pub(crate) prev_sneak: bool,
    pub(crate) flying: bool,
    pub(crate) prev_jump: bool,
    pub(crate) in_portal: bool,
    pub(crate) first_update: bool,
}

impl PlayerStateRecord {
    /// Snapshot a predictor's state.
    pub(crate) fn capture(state: &PhysicsState) -> Self {
        Self {
            pos: state.pos,
            prev_pos: state.prev_pos,
            vel: state.vel,
            yaw: state.yaw,
            pitch: state.pitch,
            fall_distance: state.fall_distance,
            width: state.width,
            height: state.height,
            jump_movement_factor: state.jump_movement_factor,
            prev_move_forward: state.prev_move_forward,
            move_strafing: state.move_strafing,
            move_forward: state.move_forward,
            distance_walked_modified: state.distance_walked_modified,
            prev_distance_walked_modified: state.prev_distance_walked_modified,
            prev_camera_yaw: state.prev_camera_yaw,
            camera_yaw: state.camera_yaw,
            prev_camera_pitch: state.prev_camera_pitch,
            camera_pitch: state.camera_pitch,
            prev_render_arm_yaw: state.prev_render_arm_yaw,
            render_arm_yaw: state.render_arm_yaw,
            prev_render_arm_pitch: state.prev_render_arm_pitch,
            render_arm_pitch: state.render_arm_pitch,
            distance_walked_on_step_modified: state.distance_walked_on_step_modified,
            limb_swing: state.limb_swing,
            limb_swing_amount: state.limb_swing_amount,
            prev_limb_swing_amount: state.prev_limb_swing_amount,
            jump_ticks: state.jump_ticks,
            sprint_toggle_timer: state.sprint_toggle_timer,
            sprinting_ticks_left: state.sprinting_ticks_left,
            next_step_distance: state.next_step_distance,
            fly_toggle_timer: state.fly_toggle_timer,
            portal_cooldown: state.portal_cooldown,
            on_ground: state.on_ground,
            sprinting: state.sprinting,
            sneaking: state.sneaking,
            collided_horizontally: state.collided_horizontally,
            collided_vertically: state.collided_vertically,
            in_water: state.in_water,
            in_web: state.in_web,
            jumping: state.jumping,
            prev_sneak: state.prev_sneak,
            flying: state.flying,
            prev_jump: state.prev_jump,
            in_portal: state.in_portal,
            first_update: state.first_update,
        }
    }

    /// Write the recorded state over a predictor's. Returns whether anything differed, which is
    /// playback's per-tick fidelity check: with unchanged code the re-simulated player already
    /// matches and this is a no-op.
    ///
    /// `set_position` (not a bare `pos` write) keeps the bounding box with the feet, the same
    /// reason the scripted bench camera uses it.
    pub(crate) fn apply(&self, state: &mut PhysicsState) -> bool {
        let differed = Self::capture(state) != *self;
        if !differed {
            return false;
        }
        if state.pos != self.pos || state.width != self.width || state.height != self.height {
            state.width = self.width;
            state.height = self.height;
            state.set_position(self.pos);
        }
        state.prev_pos = self.prev_pos;
        state.vel = self.vel;
        state.yaw = self.yaw;
        state.pitch = self.pitch;
        state.fall_distance = self.fall_distance;
        state.jump_movement_factor = self.jump_movement_factor;
        state.prev_move_forward = self.prev_move_forward;
        state.move_strafing = self.move_strafing;
        state.move_forward = self.move_forward;
        state.distance_walked_modified = self.distance_walked_modified;
        state.prev_distance_walked_modified = self.prev_distance_walked_modified;
        state.prev_camera_yaw = self.prev_camera_yaw;
        state.camera_yaw = self.camera_yaw;
        state.prev_camera_pitch = self.prev_camera_pitch;
        state.camera_pitch = self.camera_pitch;
        state.prev_render_arm_yaw = self.prev_render_arm_yaw;
        state.render_arm_yaw = self.render_arm_yaw;
        state.prev_render_arm_pitch = self.prev_render_arm_pitch;
        state.render_arm_pitch = self.render_arm_pitch;
        state.distance_walked_on_step_modified = self.distance_walked_on_step_modified;
        state.limb_swing = self.limb_swing;
        state.limb_swing_amount = self.limb_swing_amount;
        state.prev_limb_swing_amount = self.prev_limb_swing_amount;
        state.jump_ticks = self.jump_ticks;
        state.sprint_toggle_timer = self.sprint_toggle_timer;
        state.sprinting_ticks_left = self.sprinting_ticks_left;
        state.next_step_distance = self.next_step_distance;
        state.fly_toggle_timer = self.fly_toggle_timer;
        state.portal_cooldown = self.portal_cooldown;
        state.on_ground = self.on_ground;
        state.sprinting = self.sprinting;
        state.sneaking = self.sneaking;
        state.collided_horizontally = self.collided_horizontally;
        state.collided_vertically = self.collided_vertically;
        state.in_water = self.in_water;
        state.in_web = self.in_web;
        state.jumping = self.jumping;
        state.prev_sneak = self.prev_sneak;
        state.flying = self.flying;
        state.prev_jump = self.prev_jump;
        state.in_portal = self.in_portal;
        state.first_update = self.first_update;
        true
    }

    fn encode(&self, w: &mut Writer<'_>) {
        w.dvec3(self.pos);
        w.dvec3(self.prev_pos);
        w.dvec3(self.vel);
        for value in [
            self.yaw,
            self.pitch,
            self.fall_distance,
            self.width,
            self.height,
            self.jump_movement_factor,
            self.prev_move_forward,
            self.move_strafing,
            self.move_forward,
            self.distance_walked_modified,
            self.prev_distance_walked_modified,
            self.prev_camera_yaw,
            self.camera_yaw,
            self.prev_camera_pitch,
            self.camera_pitch,
            self.prev_render_arm_yaw,
            self.render_arm_yaw,
            self.prev_render_arm_pitch,
            self.render_arm_pitch,
            self.distance_walked_on_step_modified,
            self.limb_swing,
            self.limb_swing_amount,
            self.prev_limb_swing_amount,
        ] {
            w.f32(value);
        }
        for value in [
            self.jump_ticks,
            self.sprint_toggle_timer,
            self.sprinting_ticks_left,
            self.next_step_distance,
            self.fly_toggle_timer,
            self.portal_cooldown,
        ] {
            w.svarint(i64::from(value));
        }
        let bits = [
            self.on_ground,
            self.sprinting,
            self.sneaking,
            self.collided_horizontally,
            self.collided_vertically,
            self.in_water,
            self.in_web,
            self.jumping,
            self.prev_sneak,
            self.flying,
            self.prev_jump,
            self.in_portal,
            self.first_update,
        ]
        .iter()
        .enumerate()
        .fold(0u64, |acc, (i, bit)| acc | (u64::from(*bit) << i));
        w.varint(bits);
    }

    fn decode(r: &mut Reader<'_>) -> Self {
        let pos = r.dvec3();
        let prev_pos = r.dvec3();
        let vel = r.dvec3();
        let mut f = [0.0f32; 23];
        for value in &mut f {
            *value = r.f32();
        }
        let mut i = [0i32; 6];
        for value in &mut i {
            *value = r.svarint() as i32;
        }
        let bits = r.varint();
        let bit = |n: u32| bits & (1 << n) != 0;
        Self {
            pos,
            prev_pos,
            vel,
            yaw: f[0],
            pitch: f[1],
            fall_distance: f[2],
            width: f[3],
            height: f[4],
            jump_movement_factor: f[5],
            prev_move_forward: f[6],
            move_strafing: f[7],
            move_forward: f[8],
            distance_walked_modified: f[9],
            prev_distance_walked_modified: f[10],
            prev_camera_yaw: f[11],
            camera_yaw: f[12],
            prev_camera_pitch: f[13],
            camera_pitch: f[14],
            prev_render_arm_yaw: f[15],
            render_arm_yaw: f[16],
            prev_render_arm_pitch: f[17],
            render_arm_pitch: f[18],
            distance_walked_on_step_modified: f[19],
            limb_swing: f[20],
            limb_swing_amount: f[21],
            prev_limb_swing_amount: f[22],
            jump_ticks: i[0],
            sprint_toggle_timer: i[1],
            sprinting_ticks_left: i[2],
            next_step_distance: i[3],
            fly_toggle_timer: i[4],
            portal_cooldown: i[5],
            on_ground: bit(0),
            sprinting: bit(1),
            sneaking: bit(2),
            collided_horizontally: bit(3),
            collided_vertically: bit(4),
            in_water: bit(5),
            in_web: bit(6),
            jumping: bit(7),
            prev_sneak: bit(8),
            flying: bit(9),
            prev_jump: bit(10),
            in_portal: bit(11),
            first_update: bit(12),
        }
    }
}

/// One client tick: what went in, and the player's state that came out.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TickRecord {
    /// The client's tick counter after this tick (`Client::tick`'s `self.tick`).
    pub(crate) client_tick: u64,
    /// Whether the screen up at the start of the tick accepted game input (`InGame`, inventory).
    pub(crate) input_allowed: bool,
    /// The game key bindings at the start of the tick.
    pub(crate) keys: KeyRecord,
    /// The movement input `Client::tick` was given.
    pub(crate) input: MoveInput,
    /// `thirdPersonView` after the tick.
    pub(crate) third_person_view: u8,
    /// The selected hotbar slot after the tick.
    pub(crate) held_slot: u8,
    /// The player's state right after its own tick, if a player existed.
    pub(crate) player: Option<PlayerStateRecord>,
}

impl TickRecord {
    const VERSION: u8 = 1;

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(220);
        self.encode_into(&mut out);
        out
    }

    /// [`Self::encode`] into a reused buffer (cleared first).
    pub(crate) fn encode_into(&self, out: &mut Vec<u8>) {
        let mut w = Writer::reuse(out);
        w.u8(Self::VERSION);
        w.varint(self.client_tick);
        w.bool(self.input_allowed);
        self.keys.encode(&mut w);
        encode_move_input(&mut w, &self.input);
        w.u8(self.third_person_view);
        w.u8(self.held_slot);
        match &self.player {
            Some(player) => {
                w.bool(true);
                player.encode(&mut w);
            }
            None => w.bool(false),
        }
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        if r.u8() == 0 {
            return None;
        }
        let client_tick = r.varint();
        let input_allowed = r.bool();
        let keys = KeyRecord::decode(&mut r);
        let input = decode_move_input(&mut r);
        let third_person_view = r.u8();
        let held_slot = r.u8();
        let player = r.bool().then(|| PlayerStateRecord::decode(&mut r));
        if r.short() {
            return None;
        }
        Some(Self {
            client_tick,
            input_allowed,
            keys,
            input,
            third_person_view,
            held_slot,
            player,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// SUB-TICK (the 60 TPS mode)
// ---------------------------------------------------------------------------------------------

/// [`SubTickRecord`]: written in place of a [`TickRecord`] for each sub-tick of the 60 TPS mode.
pub(crate) const KIND_SUB_TICK: u8 = 10;

/// Sub-ticks per world tick in the 60 TPS mode.
pub(crate) const SUB_TICKS: u8 = mc_render::frame::FAST_SUB_TICKS as u8;

/// A full sub-tick record at least this often (world ticks): where decoding can start again
/// after a damaged block, and where a reader without the previous record starts.
pub(crate) const SUB_TICK_FULL_EVERY: u64 = 20;

/// How far a recording's ticks have run: the client tick (which counts world ticks) and which
/// sub-tick of it ran last. In the 60 TPS mode sub-tick 0 runs the world tick's own work and
/// sub-ticks 1 and 2 follow it in the same client tick. A 20 Hz tick runs the whole world tick
/// at once, so it stands where its last sub-tick would ([`Self::whole`]). Orders as the ticks
/// ran.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct TickPos {
    pub(crate) tick: u64,
    pub(crate) sub: u8,
}

impl TickPos {
    /// All of world tick `tick` has run: a 20 Hz tick, or a world tick's last sub-tick.
    pub(crate) const fn whole(tick: u64) -> Self {
        Self {
            tick,
            sub: SUB_TICKS - 1,
        }
    }

    /// The sub-tick after this one in the 60 TPS mode.
    pub(crate) const fn next_sub_tick(self) -> Self {
        if self.sub + 1 < SUB_TICKS {
            Self {
                tick: self.tick,
                sub: self.sub + 1,
            }
        } else {
            Self {
                tick: self.tick.saturating_add(1),
                sub: 0,
            }
        }
    }
}

/// One sub-tick of the 60 TPS mode: what a [`TickRecord`] holds for a 20 Hz tick (its
/// `client_tick` still counts world ticks: sub-tick 0 advances it), which sub-tick of the world
/// tick this was, the entities stepped every sub-tick, and, with the player's state, what the
/// 60 TPS physics carries on besides it ([`SubStepRecord`], after the player's state).
///
/// # Encoding
///
/// A sub-tick moves the player a third as far as a tick does, and most of the state repeats or
/// continues the sub-tick before. A *delta* record therefore codes every value against a
/// prediction from the previous sub-tick record: a float as its bits minus its prediction's bits
/// (zigzag LEB128, so a value a few units in the last place off costs a byte), an integer as its
/// difference, and a value the prediction hits exactly as one clear bit in a mask. Every value
/// decodes to its exact bits: nothing is rounded or dropped.
///
/// A *full* record ([`Self::HEAD_FULL`]) needs no previous record. The recorder writes one for
/// the first sub-tick of each 60 Hz stretch, the first a new sink takes, and every
/// [`SUB_TICK_FULL_EVERY`] world ticks. A delta carries the low byte of its client tick, so a
/// record decoded against the wrong previous one (records lost to a damaged block) is rejected,
/// not misread.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SubTickRecord {
    /// The sub-tick's inputs and the player's state after it.
    pub(crate) tick: TickRecord,
    /// Which sub-tick of its world tick: `0..SUB_TICKS`.
    pub(crate) sub: u8,
    /// The network ids of the entities stepped every sub-tick, ascending.
    pub(crate) fast: Vec<i32>,
    /// What the 60 TPS physics carried on past the sub-tick besides the player's state (only
    /// with a player state: default without one).
    pub(crate) sub_step: SubStepRecord,
}

/// What the 60 TPS mode's physics keeps from one sub-tick to the next
/// besides vanilla's fields (`mc_physics::fast60`): the ground regime's window, where the
/// sub-tick stands in its tick, and the slime and soul sand bookkeeping. Playback that starts
/// inside a stretch (a clip's or a saved state's state) needs them, or it re-simulates the
/// next take-off or landing a sub-tick off the recording.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct SubStepRecord {
    /// `Landing::Free` (else `TickAligned`).
    pub(crate) landing_free: bool,
    pub(crate) ground_window: u8,
    pub(crate) ground_window_slipperiness: f32,
    pub(crate) tick_phase: u8,
    pub(crate) pinned_y: bool,
    /// A slime hold's motion and whether it landed.
    pub(crate) slime_hold: Option<(f64, bool)>,
    pub(crate) slime_rest: bool,
    pub(crate) slime_damping: Option<f64>,
    pub(crate) soul_sand_tick: u32,
    pub(crate) soul_sand_seen: u32,
    /// The plan the sub-tick's world tick runs to. `None` in a record from before it was recorded
    /// (version 1), whose playback keeps the re-simulated one.
    pub(crate) plan: Option<TickPlan>,
}

/// What the 60 TPS physics decides for a whole world tick at its
/// first sub-tick and keeps until the tick ends (`mc_physics::fast60`): the tick's step-up gate,
/// where its Y sweep stops and would end, the vertical motion it ends with, and a hold at the
/// height its Y reached; with the last tick's horizontal collision (the sprint stops on it) and
/// the last sub-tick's vertical motion (another one at the next sub-tick is knockback, which ends
/// the plan). Playback that starts or corrects the player inside a tick needs it: placing the
/// player anew ends a plan, as a teleport must.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct TickPlan {
    pub(crate) step_gate_y: Option<f64>,
    pub(crate) tick_floor_y: Option<f64>,
    pub(crate) tick_end_y: Option<f64>,
    pub(crate) tick_end_motion: f64,
    pub(crate) y_hold: Option<f64>,
    pub(crate) tick_collided_horizontally: bool,
    pub(crate) sub_tick_vel_y: f64,
}

impl TickPlan {
    const STEP_GATE: u32 = 0x01;
    const FLOOR: u32 = 0x02;
    const END: u32 = 0x04;
    const HOLD: u32 = 0x08;
    const COLLIDED_HORIZONTALLY: u32 = 0x10;
    /// A plan follows: clear in a record re-coded from one without a plan.
    const RECORDED: u32 = 0x20;

    fn capture(state: &PhysicsState) -> Self {
        Self {
            step_gate_y: state.step_gate_y,
            tick_floor_y: state.tick_floor_y,
            tick_end_y: state.tick_end_y,
            tick_end_motion: state.tick_end_motion,
            y_hold: state.y_hold,
            tick_collided_horizontally: state.tick_collided_horizontally,
            sub_tick_vel_y: state.sub_tick_vel_y,
        }
    }

    fn apply(&self, state: &mut PhysicsState) {
        state.step_gate_y = self.step_gate_y;
        state.tick_floor_y = self.tick_floor_y;
        state.tick_end_y = self.tick_end_y;
        state.tick_end_motion = self.tick_end_motion;
        state.y_hold = self.y_hold;
        state.tick_collided_horizontally = self.tick_collided_horizontally;
        state.sub_tick_vel_y = self.sub_tick_vel_y;
    }

    /// Which values a plan has, and whether there is one.
    fn flags(plan: Option<&Self>) -> u32 {
        let Some(plan) = plan else {
            return 0;
        };
        let flag = |on: bool, bit: u32| if on { bit } else { 0 };
        Self::RECORDED
            | flag(plan.step_gate_y.is_some(), Self::STEP_GATE)
            | flag(plan.tick_floor_y.is_some(), Self::FLOOR)
            | flag(plan.tick_end_y.is_some(), Self::END)
            | flag(plan.y_hold.is_some(), Self::HOLD)
            | flag(plan.tick_collided_horizontally, Self::COLLIDED_HORIZONTALLY)
    }

    /// The plan `flags` describe: `plan`'s values where it has them, zero where only the flags
    /// do (their values follow).
    fn shaped(flags: u32, plan: Option<Self>) -> Option<Self> {
        if flags & Self::RECORDED == 0 {
            return None;
        }
        let plan = plan.unwrap_or_default();
        let value = |bit: u32, kept: Option<f64>| (flags & bit != 0).then(|| kept.unwrap_or(0.0));
        Some(Self {
            step_gate_y: value(Self::STEP_GATE, plan.step_gate_y),
            tick_floor_y: value(Self::FLOOR, plan.tick_floor_y),
            tick_end_y: value(Self::END, plan.tick_end_y),
            tick_end_motion: plan.tick_end_motion,
            y_hold: value(Self::HOLD, plan.y_hold),
            tick_collided_horizontally: flags & Self::COLLIDED_HORIZONTALLY != 0,
            sub_tick_vel_y: plan.sub_tick_vel_y,
        })
    }

    fn encode(plan: Option<&Self>, w: &mut Writer) {
        w.u8(Self::flags(plan) as u8);
        let Some(plan) = plan else {
            return;
        };
        for value in [plan.step_gate_y, plan.tick_floor_y, plan.tick_end_y]
            .into_iter()
            .flatten()
        {
            w.f64(value);
        }
        w.f64(plan.tick_end_motion);
        if let Some(hold) = plan.y_hold {
            w.f64(hold);
        }
        w.f64(plan.sub_tick_vel_y);
    }

    fn decode(r: &mut Reader) -> Option<Self> {
        let mut plan = Self::shaped(u32::from(r.u8()), None)?;
        for value in [
            &mut plan.step_gate_y,
            &mut plan.tick_floor_y,
            &mut plan.tick_end_y,
        ]
        .into_iter()
        .flatten()
        {
            *value = r.f64();
        }
        plan.tick_end_motion = r.f64();
        if let Some(hold) = &mut plan.y_hold {
            *hold = r.f64();
        }
        plan.sub_tick_vel_y = r.f64();
        Some(plan)
    }
}

impl SubStepRecord {
    const LANDING_FREE: u32 = 0x01;
    const PINNED_Y: u32 = 0x02;
    const SLIME_HOLD: u32 = 0x04;
    const SLIME_HOLD_LANDED: u32 = 0x08;
    const SLIME_REST: u32 = 0x10;
    const SLIME_DAMPING: u32 = 0x20;

    pub(crate) fn capture(state: &PhysicsState) -> Self {
        Self {
            landing_free: state.landing == mc_physics::Landing::Free,
            ground_window: state.ground_window,
            ground_window_slipperiness: state.ground_window_slipperiness,
            tick_phase: state.tick_phase,
            pinned_y: state.pinned_y,
            slime_hold: state.slime_hold.map(|hold| (hold.motion, hold.landed)),
            slime_rest: state.slime_rest,
            slime_damping: state.slime_damping,
            soul_sand_tick: state.soul_sand_tick,
            soul_sand_seen: state.soul_sand_seen,
            plan: Some(TickPlan::capture(state)),
        }
    }

    /// Overwrite `state`'s 60 TPS fields with these; whether anything differed. Without a plan
    /// (a version 1 record) the state keeps its own.
    pub(crate) fn apply(&self, state: &mut PhysicsState) -> bool {
        let mut current = Self::capture(state);
        if self.plan.is_none() {
            current.plan = None;
        }
        if current == *self {
            return false;
        }
        state.landing = if self.landing_free {
            mc_physics::Landing::Free
        } else {
            mc_physics::Landing::TickAligned
        };
        state.ground_window = self.ground_window;
        state.ground_window_slipperiness = self.ground_window_slipperiness;
        state.tick_phase = self.tick_phase;
        state.pinned_y = self.pinned_y;
        state.slime_hold = self
            .slime_hold
            .map(|(motion, landed)| mc_physics::fast60::SlimeHold { motion, landed });
        state.slime_rest = self.slime_rest;
        state.slime_damping = self.slime_damping;
        state.soul_sand_tick = self.soul_sand_tick;
        state.soul_sand_seen = self.soul_sand_seen;
        if let Some(plan) = &self.plan {
            plan.apply(state);
        }
        true
    }

    fn flags(&self) -> u32 {
        let flag = |on: bool, bit: u32| if on { bit } else { 0 };
        flag(self.landing_free, Self::LANDING_FREE)
            | flag(self.pinned_y, Self::PINNED_Y)
            | flag(self.slime_hold.is_some(), Self::SLIME_HOLD)
            | flag(
                self.slime_hold.is_some_and(|(_, landed)| landed),
                Self::SLIME_HOLD_LANDED,
            )
            | flag(self.slime_rest, Self::SLIME_REST)
            | flag(self.slime_damping.is_some(), Self::SLIME_DAMPING)
    }

    /// The flags' booleans, and empty slime values where the flags say they are there (their
    /// values follow).
    fn set_flags(&mut self, flags: u32) {
        self.landing_free = flags & Self::LANDING_FREE != 0;
        self.pinned_y = flags & Self::PINNED_Y != 0;
        self.slime_hold = (flags & Self::SLIME_HOLD != 0).then(|| {
            (
                self.slime_hold.map_or(0.0, |(motion, _)| motion),
                flags & Self::SLIME_HOLD_LANDED != 0,
            )
        });
        self.slime_rest = flags & Self::SLIME_REST != 0;
        self.slime_damping =
            (flags & Self::SLIME_DAMPING != 0).then(|| self.slime_damping.unwrap_or(0.0));
    }

    /// In full, as record version `version` holds it (from [`SubTickRecord::PLAN_VERSION`] with
    /// the plan).
    fn encode(&self, w: &mut Writer, version: u8) {
        w.u8(self.flags() as u8);
        w.u8(self.ground_window);
        w.u8(self.tick_phase);
        w.f32(self.ground_window_slipperiness);
        w.varint(u64::from(self.soul_sand_tick));
        w.varint(u64::from(self.soul_sand_seen));
        if let Some((motion, _)) = self.slime_hold {
            w.f64(motion);
        }
        if let Some(damping) = self.slime_damping {
            w.f64(damping);
        }
        if version >= SubTickRecord::PLAN_VERSION {
            TickPlan::encode(self.plan.as_ref(), w);
        }
    }

    fn decode(r: &mut Reader, version: u8) -> Self {
        let mut record = Self::default();
        record.set_flags(u32::from(r.u8()));
        record.ground_window = r.u8();
        record.tick_phase = r.u8();
        record.ground_window_slipperiness = r.f32();
        record.soul_sand_tick = r.varint() as u32;
        record.soul_sand_seen = r.varint() as u32;
        if let Some((motion, _)) = &mut record.slime_hold {
            *motion = r.f64();
        }
        if let Some(damping) = &mut record.slime_damping {
            *damping = r.f64();
        }
        if version >= SubTickRecord::PLAN_VERSION {
            record.plan = TickPlan::decode(r);
        }
        record
    }
}

/// The values a delta record codes against their predictions, walked in one fixed order by the
/// encoder ([`EncodeSlots`]) and the decoder ([`DecodeSlots`]) alike, so a prediction may use
/// any value walked before it. Each value has its own bit in the record's mask ([`slot`]).
trait Slots {
    /// A 64-bit value (a double's bits).
    fn u64(&mut self, bit: u32, value: &mut u64, predicted: u64);
    /// A 32-bit value (a float's bits, an int, the flags).
    fn u32(&mut self, bit: u32, value: &mut u32, predicted: u32);

    fn f64(&mut self, bit: u32, value: &mut f64, predicted: f64) {
        // A NaN's bits out of arithmetic differ between machines: such a prediction is zero.
        let predicted = if predicted.is_nan() { 0.0 } else { predicted };
        let mut bits = value.to_bits();
        self.u64(bit, &mut bits, predicted.to_bits());
        *value = f64::from_bits(bits);
    }

    fn f32(&mut self, bit: u32, value: &mut f32, predicted: f32) {
        let predicted = if predicted.is_nan() { 0.0 } else { predicted };
        let mut bits = value.to_bits();
        self.u32(bit, &mut bits, predicted.to_bits());
        *value = f32::from_bits(bits);
    }

    fn i32(&mut self, bit: u32, value: &mut i32, predicted: i32) {
        let mut bits = *value as u32;
        self.u32(bit, &mut bits, predicted as u32);
        *value = bits as i32;
    }
}

/// Each delta-coded value's bit in the mask. The values that miss their prediction most often
/// have the low bits, so that the usual mask is one byte. Never renumber: the bits are the format.
mod slot {
    pub(super) const INPUT_YAW: u32 = 0;
    pub(super) const INPUT_PITCH: u32 = 1;
    pub(super) const POS_X: u32 = 2;
    pub(super) const POS_Z: u32 = 3;
    pub(super) const VEL_X: u32 = 4;
    pub(super) const VEL_Z: u32 = 5;
    pub(super) const POS_Y: u32 = 6;
    pub(super) const VEL_Y: u32 = 7;
    pub(super) const FALL_DISTANCE: u32 = 8;
    pub(super) const FLAGS: u32 = 9;
    pub(super) const CAMERA_PITCH: u32 = 10;
    pub(super) const CAMERA_YAW: u32 = 11;
    pub(super) const WALKED: u32 = 12;
    pub(super) const WALKED_ON_STEP: u32 = 13;
    pub(super) const LIMB_SWING_AMOUNT: u32 = 14;
    pub(super) const LIMB_SWING: u32 = 15;
    pub(super) const ARM_YAW: u32 = 16;
    pub(super) const ARM_PITCH: u32 = 17;
    pub(super) const JUMP_TICKS: u32 = 18;
    pub(super) const SPRINT_TOGGLE_TIMER: u32 = 19;
    pub(super) const SPRINTING_TICKS_LEFT: u32 = 20;
    pub(super) const NEXT_STEP_DISTANCE: u32 = 21;
    pub(super) const FLY_TOGGLE_TIMER: u32 = 22;
    pub(super) const PORTAL_COOLDOWN: u32 = 23;
    pub(super) const JUMP_MOVEMENT_FACTOR: u32 = 24;
    pub(super) const PREV_MOVE_FORWARD: u32 = 25;
    pub(super) const MOVE_STRAFING: u32 = 26;
    pub(super) const MOVE_FORWARD: u32 = 27;
    pub(super) const YAW: u32 = 28;
    pub(super) const PITCH: u32 = 29;
    pub(super) const PREV_POS_X: u32 = 30;
    pub(super) const PREV_POS_Y: u32 = 31;
    pub(super) const PREV_POS_Z: u32 = 32;
    pub(super) const WIDTH: u32 = 33;
    pub(super) const HEIGHT: u32 = 34;
    pub(super) const PREV_WALKED: u32 = 35;
    pub(super) const PREV_CAMERA_YAW: u32 = 36;
    pub(super) const PREV_CAMERA_PITCH: u32 = 37;
    pub(super) const PREV_ARM_YAW: u32 = 38;
    pub(super) const PREV_ARM_PITCH: u32 = 39;
    pub(super) const PREV_LIMB_SWING_AMOUNT: u32 = 40;
    // The 60 TPS physics' own fields ([`super::SubStepRecord`]).
    pub(super) const SUB_STEP_FLAGS: u32 = 41;
    pub(super) const GROUND_WINDOW: u32 = 42;
    pub(super) const TICK_PHASE: u32 = 43;
    pub(super) const GROUND_SLIPPERINESS: u32 = 44;
    pub(super) const SOUL_SAND_TICK: u32 = 45;
    pub(super) const SOUL_SAND_SEEN: u32 = 46;
    pub(super) const SLIME_MOTION: u32 = 47;
    pub(super) const SLIME_DAMPING: u32 = 48;
    // The tick's plan ([`super::TickPlan`]), from record version 2.
    pub(super) const PLAN_FLAGS: u32 = 49;
    pub(super) const STEP_GATE_Y: u32 = 50;
    pub(super) const TICK_FLOOR_Y: u32 = 51;
    pub(super) const TICK_END_Y: u32 = 52;
    pub(super) const TICK_END_MOTION: u32 = 53;
    pub(super) const Y_HOLD: u32 = 54;
    pub(super) const SUB_TICK_VEL_Y: u32 = 55;

    /// Test only: each bit's value, by name.
    #[cfg(test)]
    pub(crate) const NAMES: [&str; 56] = [
        "input yaw",
        "input pitch",
        "pos x",
        "pos z",
        "vel x",
        "vel z",
        "pos y",
        "vel y",
        "fall distance",
        "flags",
        "camera pitch",
        "camera yaw",
        "walked",
        "walked on step",
        "limb swing amount",
        "limb swing",
        "arm yaw",
        "arm pitch",
        "jump ticks",
        "sprint toggle timer",
        "sprinting ticks left",
        "next step distance",
        "fly toggle timer",
        "portal cooldown",
        "jump movement factor",
        "prev move forward",
        "move strafing",
        "move forward",
        "yaw",
        "pitch",
        "prev pos x",
        "prev pos y",
        "prev pos z",
        "width",
        "height",
        "prev walked",
        "prev camera yaw",
        "prev camera pitch",
        "prev arm yaw",
        "prev arm pitch",
        "prev limb swing amount",
        "sub-step flags",
        "ground window",
        "tick phase",
        "ground slipperiness",
        "soul sand tick",
        "soul sand seen",
        "slime motion",
        "slime damping",
        "plan flags",
        "step gate y",
        "tick floor y",
        "tick end y",
        "tick end motion",
        "y hold",
        "sub-tick vel y",
    ];
}

/// Zigzag, so a value just below its prediction costs as little as one just above.
fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

fn unzigzag(raw: u64) -> i64 {
    ((raw >> 1) as i64) ^ -((raw & 1) as i64)
}

/// The encoder's side: each miss is appended to `out` and marked in `mask`.
struct EncodeSlots<'a> {
    mask: u64,
    out: Writer<'a>,
}

impl Slots for EncodeSlots<'_> {
    fn u64(&mut self, bit: u32, value: &mut u64, predicted: u64) {
        let miss = value.wrapping_sub(predicted);
        if miss != 0 {
            self.mask |= 1 << bit;
            self.out.varint(zigzag(miss as i64));
        }
    }

    fn u32(&mut self, bit: u32, value: &mut u32, predicted: u32) {
        let miss = value.wrapping_sub(predicted);
        if miss != 0 {
            self.mask |= 1 << bit;
            self.out.varint(zigzag(i64::from(miss as i32)));
        }
    }
}

/// The decoder's side: each value is its prediction plus the miss the mask says follows.
struct DecodeSlots<'r, 'a> {
    mask: u64,
    r: &'r mut Reader<'a>,
}

impl Slots for DecodeSlots<'_, '_> {
    fn u64(&mut self, bit: u32, value: &mut u64, predicted: u64) {
        let miss = if self.mask & (1 << bit) != 0 {
            unzigzag(self.r.varint()) as u64
        } else {
            0
        };
        *value = predicted.wrapping_add(miss);
    }

    fn u32(&mut self, bit: u32, value: &mut u32, predicted: u32) {
        let miss = if self.mask & (1 << bit) != 0 {
            unzigzag(self.r.varint()) as u32
        } else {
            0
        };
        *value = predicted.wrapping_add(miss);
    }
}

/// A countdown that runs down by one each tick while above zero (the jump delay, the sprint
/// timers): its prediction.
fn counted_down(previous: i32) -> i32 {
    if previous > 0 {
        previous - 1
    } else {
        previous
    }
}

/// The player's state flags, one bit each ([`PlayerStateRecord`]'s encoding).
fn state_bits(state: &PlayerStateRecord) -> u32 {
    [
        state.on_ground,
        state.sprinting,
        state.sneaking,
        state.collided_horizontally,
        state.collided_vertically,
        state.in_water,
        state.in_web,
        state.jumping,
        state.prev_sneak,
        state.flying,
        state.prev_jump,
        state.in_portal,
        state.first_update,
    ]
    .iter()
    .enumerate()
    .fold(0u32, |acc, (i, bit)| acc | (u32::from(*bit) << i))
}

fn set_state_bits(state: &mut PlayerStateRecord, bits: u32) {
    let bit = |n: u32| bits & (1 << n) != 0;
    state.on_ground = bit(0);
    state.sprinting = bit(1);
    state.sneaking = bit(2);
    state.collided_horizontally = bit(3);
    state.collided_vertically = bit(4);
    state.in_water = bit(5);
    state.in_web = bit(6);
    state.jumping = bit(7);
    state.prev_sneak = bit(8);
    state.flying = bit(9);
    state.prev_jump = bit(10);
    state.in_portal = bit(11);
    state.first_update = bit(12);
}

/// The 60 TPS mode's physics as the delta predictions follow it, frozen.
///
/// This copies the local player's sub-tick (`mc_physics::fast60`) as it was when this record
/// version was made. It only predicts: when the physics changes, records get larger, never wrong,
/// because the decoder adds the same misses to the same predictions. So nothing here may change
/// for this record version, and it uses only operations that give the same bits on every machine
/// (`+ - * /`, square roots, comparisons, the sine table).
mod frozen {
    use mc_physics::state::MoveInput;

    /// One axis of the sub-step for one vanilla drag: the velocity `w = u + gain·a` moves the
    /// player `carry·w + lead·a + pull·b` and leaves `drag·w + carry·b` behind, with `w` zeroed
    /// by a collision.
    #[derive(Clone, Copy)]
    pub(super) struct SubStep {
        drag: f64,
        carry: f64,
        gain: f64,
        lead: f64,
        pull: f64,
    }

    impl SubStep {
        pub(super) fn accelerate(self, u: f64, a: f64) -> f64 {
            u + self.gain * a
        }

        pub(super) fn displacement(self, w: f64, a: f64, b: f64) -> f64 {
            self.carry * w + self.lead * a + self.pull * b
        }

        pub(super) fn settle(self, w: f64, b: f64) -> f64 {
            self.drag * w + self.carry * b
        }

        /// The velocity after a sub-step that started at `u` and moved `d` without a collision
        /// or a constant (the horizontal axes): the acceleration follows from the move.
        pub(super) fn velocity_after(self, u: f64, d: f64) -> f64 {
            let a = (d - self.carry * u) / (self.carry * self.gain + self.lead);
            self.settle(self.accelerate(u, a), 0.0)
        }
    }

    /// The ground of ordinary blocks, horizontally.
    pub(super) const GROUND: SubStep = SubStep {
        drag: 0.817_330_234_201_330_7,
        carry: 0.402_356_368_537_104_7,
        gain: 0.268_785_606_534_066_6,
        lead: 0.142_175_629_550_554_27,
        pull: -0.152_033_138_426_460_35,
    };

    /// The air, horizontally.
    pub(super) const AIR: SubStep = SubStep {
        drag: 0.969_052_117_652_655_2,
        carry: 0.343_865_459_617_504_64,
        gain: 0.322_910_988_552_548_9,
        lead: 0.115_803_864_642_907_18,
        pull: -0.117_023_659_480_432_45,
    };

    /// Falling.
    pub(super) const VERTICAL: SubStep = SubStep {
        drag: 0.993_288_394_823_306_9,
        carry: 0.335_580_578_869_234_7,
        gain: 0.331_091_126_611_866_96,
        lead: 0.112_110_442_990_168,
        pull: -0.112_362_383_952_189_32,
    };

    /// Gravity after the drag.
    pub(super) const GRAVITY_AFTER_DRAG: f64 = -(0.08 * 0.980_000_019_073_486_3);
    /// Gravity and the vertical drag, as a tick applies them in turn.
    pub(super) const GRAVITY: f64 = 0.08;
    pub(super) const DRAG_Y: f64 = 0.980_000_019_073_486_3;
    /// The motion a tick ends with when its move ended on the ground or was cut short:
    /// `(0 - GRAVITY) * DRAG_Y`, the same bits as [`GRAVITY_AFTER_DRAG`].
    pub(super) const TICK_GRAVITY: f64 = (0.0 - GRAVITY) * DRAG_Y;
    /// A web scales a tick's vertical move by this.
    pub(super) const WEB_Y: f64 = 0.050_000_000_745_058_06;
    /// A tick's first sub-tick zeroes a vertical motion smaller than this.
    pub(super) const CUT_OFF: f64 = 0.005;
    /// Sub-ticks the ground regime lasts after a sub-tick that starts on the ground.
    pub(super) const GROUND_WINDOW: u8 = 3;
    pub(super) const JUMP_MOTION: f32 = 0.42;
    pub(super) const SPRINT_JUMP_BOOST: f32 = 0.2;
    pub(super) const DEG_TO_RAD: f32 = 0.017_453_292;
    /// The jump delay a take-off sets, in sub-ticks; the ground's regime lasts while it is above
    /// [`GROUND_AFTER_JUMP`].
    pub(super) const JUMP_DELAY: i32 = 30;
    pub(super) const GROUND_AFTER_JUMP: i32 = JUMP_DELAY - 3;
    pub(super) const SPEED_IN_AIR: f32 = 0.02;
    pub(super) const CAMERA_YAW_CHASE: f32 = 0.156_567_34;
    pub(super) const CAMERA_PITCH_CHASE: f32 = 0.415_196_48;
    pub(super) const LIMB_CHASE: f32 = 0.156_567_34;
    pub(super) const RENDER_ARM_CHASE: f64 = 0.206_299_474_015_900_26;

    /// A double's square root as a float.
    pub(super) fn sqrt_d(d: f64) -> f32 {
        d.sqrt() as f32
    }

    /// One movement axis from its two keys, as the tick reads the input.
    pub(super) fn move_axis(plus: bool, minus: bool, input: &MoveInput) -> f32 {
        let mut f = 0.0f32;
        if plus {
            f += 1.0;
        }
        if minus {
            f -= 1.0;
        }
        if input.sneak {
            f = (f64::from(f) * 0.3) as f32;
        }
        if input.using_item {
            f *= 0.2;
        }
        f
    }

    /// The arc tangent by the classic table-free algorithm (argument reduction and one odd
    /// polynomial), from `+ - * /` only: the platform's `f64::atan` may differ in the last bit
    /// between machines, this may not.
    pub(super) fn atan(x: f64) -> f64 {
        // The algorithm's published constants, by their bits.
        const HI: [f64; 4] = [
            f64::from_bits(0x3FDD_AC67_0561_BB4F),
            f64::from_bits(0x3FE9_21FB_5444_2D18),
            f64::from_bits(0x3FEF_730B_D281_F69B),
            f64::from_bits(0x3FF9_21FB_5444_2D18),
        ];
        const LO: [f64; 4] = [
            f64::from_bits(0x3C7A_2B7F_222F_65E2),
            f64::from_bits(0x3C81_A626_3314_5C07),
            f64::from_bits(0x3C70_0788_7AF0_CBBD),
            f64::from_bits(0x3C91_A626_3314_5C07),
        ];
        const T: [f64; 11] = [
            f64::from_bits(0x3FD5_5555_5555_550D),
            f64::from_bits(0xBFC9_9999_9998_EBC4),
            f64::from_bits(0x3FC2_4924_9200_83FF),
            f64::from_bits(0xBFBC_71C6_FE23_1671),
            f64::from_bits(0x3FB7_45CD_C54C_206E),
            f64::from_bits(0xBFB3_B0F2_AF74_9A6D),
            f64::from_bits(0x3FB1_0D66_A0D0_3D51),
            f64::from_bits(0xBFAD_DE2D_52DE_FD9A),
            f64::from_bits(0x3FA9_7B4B_2476_0DEB),
            f64::from_bits(0xBFA2_B444_2C6A_6C2F),
            f64::from_bits(0x3F90_AD3A_E322_DA11),
        ];
        // 2^66: past it the arc tangent is pi/2 to the last bit.
        const BIG: f64 = f64::from_bits(0x4410_0000_0000_0000);
        if x.is_nan() {
            return 0.0;
        }
        let negative = x < 0.0;
        let mut t = x.abs();
        let id = if t >= BIG {
            let z = HI[3] + LO[3];
            return if negative { -z } else { z };
        } else if t < 0.4375 {
            if t < 7.450_580_596_923_828e-9 {
                return x;
            }
            t = x;
            None
        } else if t < 0.6875 {
            t = (2.0 * t - 1.0) / (2.0 + t);
            Some(0)
        } else if t < 1.1875 {
            t = (t - 1.0) / (t + 1.0);
            Some(1)
        } else if t < 2.4375 {
            t = (t - 1.5) / (1.0 + 1.5 * t);
            Some(2)
        } else {
            t = -1.0 / t;
            Some(3)
        };
        let z = t * t;
        let w = z * z;
        let s1 = z * (T[0] + w * (T[2] + w * (T[4] + w * (T[6] + w * (T[8] + w * T[10])))));
        let s2 = w * (T[1] + w * (T[3] + w * (T[5] + w * (T[7] + w * T[9]))));
        match id {
            None => t - t * (s1 + s2),
            Some(id) => {
                let z = HI[id] - ((t * (s1 + s2) - LO[id]) - t);
                if negative {
                    -z
                } else {
                    z
                }
            }
        }
    }
}

/// Walk the player's state against the previous sub-tick's (`was`), predicting each value as
/// the 60 TPS sub-tick ([`frozen`]) computes it from the values walked before it: the flags and
/// the keys first, then the move, then what the move drives (the fall, the walked distance, the
/// camera's sway, the arm and the legs).
///
/// From record version 2 ([`SubTickRecord::PLAN_VERSION`]) the previous sub-tick's own fields
/// (`step`) say where in its tick this sub-tick stood, and the values a tick changes once follow
/// it: the air control is taken at a tick's last sub-tick, the ground leaves a whole tick's
/// gravity every sub-tick, and a hold keeps the height to the tick's end.
fn player_slots(
    slots: &mut impl Slots,
    now: &mut PlayerStateRecord,
    was: &PlayerStateRecord,
    input: &MoveInput,
    step: Option<&SubStepRecord>,
) {
    use frozen::{sqrt_d, AIR, GRAVITY_AFTER_DRAG, GROUND, TICK_GRAVITY, VERTICAL};

    // The flags: as before, with the keys' own flags from the keys.
    let mut predicted = *was;
    predicted.sneaking = input.sneak;
    predicted.prev_sneak = input.sneak;
    predicted.jumping = input.jump;
    predicted.prev_jump = input.jump;
    predicted.first_update = false;
    let mut bits = state_bits(now);
    slots.u32(slot::FLAGS, &mut bits, state_bits(&predicted));
    set_state_bits(now, bits);

    // The counters run down a sub-tick at a time; letting go of jump clears its delay.
    let jump_ticks = if now.jumping {
        counted_down(was.jump_ticks)
    } else {
        0
    };
    slots.i32(slot::JUMP_TICKS, &mut now.jump_ticks, jump_ticks);
    slots.i32(
        slot::SPRINT_TOGGLE_TIMER,
        &mut now.sprint_toggle_timer,
        counted_down(was.sprint_toggle_timer),
    );
    slots.i32(
        slot::SPRINTING_TICKS_LEFT,
        &mut now.sprinting_ticks_left,
        counted_down(was.sprinting_ticks_left),
    );
    slots.i32(
        slot::FLY_TOGGLE_TIMER,
        &mut now.fly_toggle_timer,
        counted_down(was.fly_toggle_timer),
    );
    slots.i32(
        slot::PORTAL_COOLDOWN,
        &mut now.portal_cooldown,
        counted_down(was.portal_cooldown),
    );
    slots.f32(slot::WIDTH, &mut now.width, was.width);
    slots.f32(slot::HEIGHT, &mut now.height, was.height);
    // Version 2: whether the sub-tick was its tick's last. A take-off, or a ground window
    // opening, starts a tick.
    let took_off = now.jump_ticks > was.jump_ticks;
    let last_of_tick = step.map(|step| {
        let ground = was.on_ground
            && (step.ground_window > 0
                || (step.slime_hold.is_none() && (step.landing_free || step.tick_phase == 0)));
        let restarted = took_off || (ground && step.ground_window == 0);
        !restarted && step.tick_phase == 2
    });
    let air_factor = if now.sprinting {
        (f64::from(frozen::SPEED_IN_AIR) + f64::from(frozen::SPEED_IN_AIR) * 0.3) as f32
    } else {
        frozen::SPEED_IN_AIR
    };
    let air_factor = match last_of_tick {
        Some(false) => was.jump_movement_factor,
        _ => air_factor,
    };
    slots.f32(
        slot::JUMP_MOVEMENT_FACTOR,
        &mut now.jump_movement_factor,
        air_factor,
    );

    // The movement keys as the tick read them, and the body turned to the input's look.
    let forward = frozen::move_axis(input.forward, input.back, input);
    let strafe = frozen::move_axis(input.left, input.right, input);
    slots.f32(slot::PREV_MOVE_FORWARD, &mut now.prev_move_forward, forward);
    slots.f32(slot::MOVE_STRAFING, &mut now.move_strafing, strafe * 0.98);
    slots.f32(slot::MOVE_FORWARD, &mut now.move_forward, forward * 0.98);
    slots.f32(slot::YAW, &mut now.yaw, input.yaw);
    slots.f32(slot::PITCH, &mut now.pitch, input.pitch);

    // The move starts where the last one ended, with the last one's velocity, or a take-off's.
    slots.f64(slot::PREV_POS_X, &mut now.prev_pos.x, was.pos.x);
    slots.f64(slot::PREV_POS_Y, &mut now.prev_pos.y, was.pos.y);
    slots.f64(slot::PREV_POS_Z, &mut now.prev_pos.z, was.pos.z);
    let mut u = was.vel;
    if took_off {
        u.y = f64::from(frozen::JUMP_MOTION);
        if now.sprinting {
            let f = now.yaw * frozen::DEG_TO_RAD;
            u.x -= f64::from(mc_math::sin(f) * frozen::SPRINT_JUMP_BOOST);
            u.z += f64::from(mc_math::cos(f) * frozen::SPRINT_JUMP_BOOST);
        }
    }

    // Vertically the sub-step is gravity's alone: standing still, landing on a block's top, or
    // flying free. Version 2: a hold keeps the height until its tick ends.
    let hold = step.and_then(|step| step.plan).and_then(|plan| plan.y_hold);
    let w_y = VERTICAL.accelerate(u.y, 0.0);
    let fall = if hold.is_some() {
        0.0
    } else {
        VERTICAL.displacement(w_y, 0.0, GRAVITY_AFTER_DRAG)
    };
    let pos_y = if !now.collided_vertically {
        now.prev_pos.y + fall
    } else if was.on_ground || fall >= 0.0 {
        now.prev_pos.y
    } else {
        (now.prev_pos.y + fall).ceil()
    };
    slots.f64(slot::POS_Y, &mut now.pos.y, pos_y);
    let w_y = if now.collided_vertically { 0.0 } else { w_y };
    let mut vel_y = VERTICAL.settle(w_y, GRAVITY_AFTER_DRAG);
    if let Some(last) = last_of_tick {
        // Version 2: a held tick hands its motion over at its end; the ground, and a rise cut
        // short (which holds), leave a whole tick's gravity, the latter at the tick's end.
        let at_end = |motion: f64| if last { motion } else { 0.0 };
        if let Some(motion) = hold {
            vel_y = at_end(motion);
        } else if now.on_ground {
            vel_y = TICK_GRAVITY;
        } else if now.collided_vertically && u.y > 0.0 {
            vel_y = at_end(TICK_GRAVITY);
        }
    }
    slots.f64(slot::VEL_Y, &mut now.vel.y, vel_y);

    // Horizontally the move goes on as the last one went, and the velocity follows from it in
    // the regime it moved in: the ground's lasts a tick from a sub-tick that started on it.
    slots.f64(
        slot::POS_X,
        &mut now.pos.x,
        now.prev_pos.x + (was.pos.x - was.prev_pos.x),
    );
    slots.f64(
        slot::POS_Z,
        &mut now.pos.z,
        now.prev_pos.z + (was.pos.z - was.prev_pos.z),
    );
    let ground = was.on_ground || now.jump_ticks > frozen::GROUND_AFTER_JUMP;
    let regime = if ground { GROUND } else { AIR };
    let dx = now.pos.x - now.prev_pos.x;
    let dz = now.pos.z - now.prev_pos.z;
    slots.f64(slot::VEL_X, &mut now.vel.x, regime.velocity_after(u.x, dx));
    slots.f64(slot::VEL_Z, &mut now.vel.z, regime.velocity_after(u.z, dz));

    // The fall counts what the move went down, and a landing ends it.
    let down = if now.pos.y == pos_y && !now.collided_vertically {
        fall
    } else {
        now.pos.y - now.prev_pos.y
    };
    let fall_distance = if now.on_ground {
        0.0
    } else if down < 0.0 {
        (f64::from(was.fall_distance) - down) as f32
    } else {
        was.fall_distance
    };
    slots.f32(slot::FALL_DISTANCE, &mut now.fall_distance, fall_distance);

    // The walked distance, but not at a sneak's edge guard nor in flight.
    let walks = !(was.on_ground && now.sneaking) && !now.flying;
    let step = f64::from(sqrt_d(dx * dx + dz * dz)) * 0.6;
    let walked = |distance: f32| {
        if walks {
            (f64::from(distance) + step) as f32
        } else {
            distance
        }
    };
    slots.f32(
        slot::PREV_WALKED,
        &mut now.prev_distance_walked_modified,
        was.distance_walked_modified,
    );
    slots.f32(
        slot::WALKED,
        &mut now.distance_walked_modified,
        walked(was.distance_walked_modified),
    );
    slots.f32(
        slot::WALKED_ON_STEP,
        &mut now.distance_walked_on_step_modified,
        walked(was.distance_walked_on_step_modified),
    );
    let next_step = if walks
        && now.on_ground
        && now.distance_walked_on_step_modified > was.next_step_distance as f32
    {
        (now.distance_walked_on_step_modified as i32).wrapping_add(1)
    } else {
        was.next_step_distance
    };
    slots.i32(
        slot::NEXT_STEP_DISTANCE,
        &mut now.next_step_distance,
        next_step,
    );

    // The camera's sway chases the speed on the ground and the fall in the air.
    let mut sway = sqrt_d(now.vel.x * now.vel.x + now.vel.z * now.vel.z);
    if sway > 0.1 {
        sway = 0.1;
    }
    if !now.on_ground {
        sway = 0.0;
    }
    let tilt = if now.on_ground {
        0.0
    } else {
        (frozen::atan(-now.vel.y * 0.200_000_002_980_232_24) * 15.0) as f32
    };
    slots.f32(
        slot::PREV_CAMERA_YAW,
        &mut now.prev_camera_yaw,
        was.camera_yaw,
    );
    slots.f32(
        slot::CAMERA_YAW,
        &mut now.camera_yaw,
        was.camera_yaw + (sway - was.camera_yaw) * frozen::CAMERA_YAW_CHASE,
    );
    slots.f32(
        slot::PREV_CAMERA_PITCH,
        &mut now.prev_camera_pitch,
        was.camera_pitch,
    );
    slots.f32(
        slot::CAMERA_PITCH,
        &mut now.camera_pitch,
        was.camera_pitch + (tilt - was.camera_pitch) * frozen::CAMERA_PITCH_CHASE,
    );

    // The arm chases the look.
    let chase = |arm: f32, look: f32| {
        (f64::from(arm) + f64::from(look - arm) * frozen::RENDER_ARM_CHASE) as f32
    };
    slots.f32(
        slot::PREV_ARM_YAW,
        &mut now.prev_render_arm_yaw,
        was.render_arm_yaw,
    );
    slots.f32(
        slot::PREV_ARM_PITCH,
        &mut now.prev_render_arm_pitch,
        was.render_arm_pitch,
    );
    slots.f32(
        slot::ARM_PITCH,
        &mut now.render_arm_pitch,
        chase(was.render_arm_pitch, now.pitch),
    );
    slots.f32(
        slot::ARM_YAW,
        &mut now.render_arm_yaw,
        chase(was.render_arm_yaw, now.yaw),
    );

    // The legs swing with the move's speed.
    let mut speed = sqrt_d(dx * dx + dz * dz) * 12.0;
    if speed > 1.0 {
        speed = 1.0;
    }
    slots.f32(
        slot::PREV_LIMB_SWING_AMOUNT,
        &mut now.prev_limb_swing_amount,
        was.limb_swing_amount,
    );
    slots.f32(
        slot::LIMB_SWING_AMOUNT,
        &mut now.limb_swing_amount,
        was.limb_swing_amount + (speed - was.limb_swing_amount) * frozen::LIMB_CHASE,
    );
    slots.f32(
        slot::LIMB_SWING,
        &mut now.limb_swing,
        was.limb_swing + now.limb_swing_amount / 3.0,
    );
}

/// The 60 TPS physics' own fields after a sub-tick, against their predictions: the ground window
/// opens again on a sub-tick that starts on the ground and runs down otherwise, the sub-tick's
/// place in its tick counts on (from 0 at a take-off or where the window opened), the rest stays.
/// From record version 2 the tick's plan follows ([`plan_slots`]); a version 1 record has none.
fn sub_step_slots(
    slots: &mut impl Slots,
    now: &mut SubStepRecord,
    was: &SubStepRecord,
    now_player: &PlayerStateRecord,
    was_player: &PlayerStateRecord,
    version: u8,
) {
    let mut flags = now.flags();
    slots.u32(slot::SUB_STEP_FLAGS, &mut flags, was.flags());
    now.set_flags(flags);
    let ground = was_player.on_ground
        && (was.ground_window > 0
            || (was.slime_hold.is_none() && (now.landing_free || was.tick_phase == 0)));
    let window = if ground {
        frozen::GROUND_WINDOW - 1
    } else {
        was.ground_window.saturating_sub(1)
    };
    let mut value = u32::from(now.ground_window);
    slots.u32(slot::GROUND_WINDOW, &mut value, u32::from(window));
    now.ground_window = value as u8;
    let took_off = now_player.jump_ticks > was_player.jump_ticks;
    let phase = if (ground && was.ground_window == 0) || took_off {
        1
    } else {
        (was.tick_phase + 1) % 3
    };
    let mut value = u32::from(now.tick_phase);
    slots.u32(slot::TICK_PHASE, &mut value, u32::from(phase));
    now.tick_phase = value as u8;
    slots.f32(
        slot::GROUND_SLIPPERINESS,
        &mut now.ground_window_slipperiness,
        was.ground_window_slipperiness,
    );
    slots.u32(
        slot::SOUL_SAND_TICK,
        &mut now.soul_sand_tick,
        was.soul_sand_tick,
    );
    slots.u32(
        slot::SOUL_SAND_SEEN,
        &mut now.soul_sand_seen,
        was.soul_sand_seen,
    );
    if let Some((motion, _)) = &mut now.slime_hold {
        let predicted = was.slime_hold.map_or(0.0, |(motion, _)| motion);
        slots.f64(slot::SLIME_MOTION, motion, predicted);
    }
    if let Some(damping) = &mut now.slime_damping {
        slots.f64(
            slot::SLIME_DAMPING,
            damping,
            was.slime_damping.unwrap_or(0.0),
        );
    }
    if version >= SubTickRecord::PLAN_VERSION {
        plan_slots(slots, now, was, now_player, was_player);
    } else {
        now.plan = None;
    }
}

/// The tick's plan after a sub-tick, against its prediction: a tick's
/// first sub-tick makes it as the physics does from what the records hold (the height the tick
/// starts at, the motion it starts with, the ground), the others keep it, a liquid has none. The
/// last tick's collision is taken at a tick's last sub-tick, the vertical motion at every dry
/// one. Walked after the sub-step's own fields, which say where the sub-tick stood in its tick
/// (`tick_phase` 1 after a tick's first sub-tick, 0 after its last).
fn plan_slots(
    slots: &mut impl Slots,
    now: &mut SubStepRecord,
    was: &SubStepRecord,
    now_player: &PlayerStateRecord,
    was_player: &PlayerStateRecord,
) {
    use frozen::{DRAG_Y, GRAVITY, TICK_GRAVITY};

    let previous = was.plan.unwrap_or_default();
    // Not in water (nor flying through it): the sub-step that keeps a plan.
    let dry = !now_player.in_water || now_player.flying;
    let opened = dry && now.tick_phase == 1;
    let last = now.tick_phase == 0;
    // The tick's whole vertical move from the box where it started: the motion it starts with
    // (cut off when small, or a take-off's), scaled in a web.
    let start = was_player.pos.y;
    let took_off = now_player.jump_ticks > was_player.jump_ticks;
    let mut dy = if took_off {
        f64::from(frozen::JUMP_MOTION)
    } else if was_player.vel.y.abs() < frozen::CUT_OFF {
        0.0
    } else {
        was_player.vel.y
    };
    if was_player.in_web {
        dy *= frozen::WEB_Y;
    }
    // A fall stopped at once by the ground under the box, or on the block it lands on now.
    let floor = if was_player.on_ground {
        start
    } else if now_player.on_ground {
        now_player.pos.y
    } else {
        (start + dy).ceil()
    };

    let mut predicted = previous;
    if !dry {
        predicted.step_gate_y = None;
        predicted.tick_floor_y = None;
        predicted.tick_end_y = None;
    } else if opened {
        let ground = now.ground_window == frozen::GROUND_WINDOW - 1 || was.ground_window > 0;
        let stops = dy < 0.0 && (was_player.on_ground || now_player.on_ground);
        predicted.tick_floor_y = stops.then_some(floor);
        predicted.step_gate_y = (ground || stops).then_some(start);
        // A take-off ends a pinned motion.
        let free_fall = !now_player.flying
            && !was_player.in_web
            && !(was.pinned_y && !took_off)
            && was.slime_hold.is_none()
            && was.slime_damping.is_none()
            && !(was_player.on_ground && now_player.sneaking);
        predicted.tick_end_y = free_fall.then_some(start + dy);
    }
    // A hold: the height kept (no motion, off the ground) until the tick's last sub-tick.
    predicted.y_hold = if !dry || last {
        None
    } else if previous.y_hold.is_some() {
        previous.y_hold
    } else if now_player.vel.y == 0.0 && !now_player.on_ground && !now_player.flying {
        Some(0.0)
    } else {
        None
    };
    predicted.tick_collided_horizontally = if last {
        now_player.collided_horizontally
    } else {
        previous.tick_collided_horizontally
    };
    let predicted = was.plan.is_some().then_some(predicted);

    let mut flags = TickPlan::flags(now.plan.as_ref());
    slots.u32(
        slot::PLAN_FLAGS,
        &mut flags,
        TickPlan::flags(predicted.as_ref()),
    );
    now.plan = TickPlan::shaped(flags, now.plan);
    let Some(plan) = &mut now.plan else {
        return;
    };
    let predicted = predicted.unwrap_or_default();
    if let Some(gate) = &mut plan.step_gate_y {
        slots.f64(
            slot::STEP_GATE_Y,
            gate,
            predicted.step_gate_y.unwrap_or(start),
        );
    }
    if let Some(y) = &mut plan.tick_floor_y {
        slots.f64(
            slot::TICK_FLOOR_Y,
            y,
            predicted.tick_floor_y.unwrap_or(floor),
        );
    }
    if let Some(y) = &mut plan.tick_end_y {
        slots.f64(
            slot::TICK_END_Y,
            y,
            predicted.tick_end_y.unwrap_or(start + dy),
        );
    }
    // The motion the tick ends with: its gravity after its move, a stopped move's from rest.
    let end_motion = if opened {
        let stopped = plan.tick_floor_y.is_some()
            || (dy > 0.0 && now_player.collided_vertically && !now_player.on_ground);
        let mut motion = if stopped { 0.0 } else { dy };
        motion -= GRAVITY;
        motion *= DRAG_Y;
        motion
    } else {
        previous.tick_end_motion
    };
    slots.f64(slot::TICK_END_MOTION, &mut plan.tick_end_motion, end_motion);
    if let Some(hold) = &mut plan.y_hold {
        // A hold goes on with its motion; a new one after a rise cut short ends with the tick's
        // gravity, one after the tick's Y went first with the tick's own end motion.
        let motion = previous
            .y_hold
            .unwrap_or(if now_player.collided_vertically {
                TICK_GRAVITY
            } else {
                plan.tick_end_motion
            });
        slots.f64(slot::Y_HOLD, hold, motion);
    }
    let vel_y = if dry {
        now_player.vel.y
    } else {
        previous.sub_tick_vel_y
    };
    slots.f64(slot::SUB_TICK_VEL_Y, &mut plan.sub_tick_vel_y, vel_y);
}

/// Test only: the delta-coded values' names, by mask bit.
#[cfg(test)]
pub(crate) const SLOT_NAMES: [&str; 56] = slot::NAMES;

/// Test only: per mask bit of the delta coding ([`slot`]), how often its prediction missed and
/// the bytes the misses took, over a run of consecutive sub-tick records coded as this build
/// codes them ([`SubTickRecord::VERSION`]).
#[cfg(test)]
pub(crate) fn sub_tick_slot_stats(records: &[SubTickRecord]) -> Vec<(u32, u64, u64)> {
    struct Stats {
        table: Vec<(u32, u64, u64)>,
    }
    impl Slots for Stats {
        fn u64(&mut self, bit: u32, value: &mut u64, predicted: u64) {
            let miss = value.wrapping_sub(predicted);
            let mut scratch = Vec::new();
            Writer(&mut scratch).varint(zigzag(miss as i64));
            self.note(bit, miss != 0, scratch.len());
        }
        fn u32(&mut self, bit: u32, value: &mut u32, predicted: u32) {
            let miss = value.wrapping_sub(predicted);
            let mut scratch = Vec::new();
            Writer(&mut scratch).varint(zigzag(i64::from(miss as i32)));
            self.note(bit, miss != 0, scratch.len());
        }
    }
    impl Stats {
        fn note(&mut self, bit: u32, missed: bool, bytes: usize) {
            while self.table.len() <= bit as usize {
                // A slot no record reached so far (one that is only coded when present).
                self.table.push((self.table.len() as u32, 0, 0));
            }
            let entry = &mut self.table[bit as usize];
            entry.0 = bit;
            if missed {
                entry.1 += 1;
                entry.2 += bytes as u64;
            }
        }
    }
    let mut stats = Stats { table: Vec::new() };
    for pair in records.windows(2) {
        let (was, now) = (&pair[0], &pair[1]);
        if was.position().next_sub_tick() != now.position() {
            continue;
        }
        let (mut yaw, mut pitch) = (now.tick.input.yaw, now.tick.input.pitch);
        stats.f32(slot::INPUT_YAW, &mut yaw, was.tick.input.yaw);
        stats.f32(slot::INPUT_PITCH, &mut pitch, was.tick.input.pitch);
        if let (Some(mut player), Some(previous)) = (now.tick.player, was.tick.player) {
            player_slots(
                &mut stats,
                &mut player,
                &previous,
                &now.tick.input,
                Some(&was.sub_step),
            );
            let mut sub_step = now.sub_step;
            sub_step_slots(
                &mut stats,
                &mut sub_step,
                &was.sub_step,
                &player,
                &previous,
                SubTickRecord::VERSION,
            );
        }
    }
    stats.table
}

impl SubTickRecord {
    /// The record version this build writes. Version 1 (no [`TickPlan`], and the predictions of
    /// the physics before the tick's plan) still decodes.
    const VERSION: u8 = 2;
    /// The first version with the tick's plan ([`SubStepRecord::plan`]).
    const PLAN_VERSION: u8 = 2;
    /// The head byte's low two bits: [`Self::sub`].
    const HEAD_SUB: u8 = 0x03;
    /// A full record: no previous record needed.
    const HEAD_FULL: u8 = 0x04;
    /// A player state follows.
    const HEAD_PLAYER: u8 = 0x08;
    /// [`TickRecord::input_allowed`].
    const HEAD_INPUT_ALLOWED: u8 = 0x10;
    /// The key bindings follow (else the previous record's, or none in a full record).
    const HEAD_KEYS: u8 = 0x20;
    /// The movement keys, the camera view and the hotbar slot follow (else as before, or zero).
    const HEAD_MISC: u8 = 0x40;
    /// The fast entities follow (else as before, or none).
    const HEAD_FAST: u8 = 0x80;

    /// Where this sub-tick is.
    pub(crate) fn position(&self) -> TickPos {
        TickPos {
            tick: self.tick.client_tick,
            sub: self.sub,
        }
    }

    /// Whether `payload` is a full record (one that decodes without the previous record).
    pub(crate) fn is_full(payload: &[u8]) -> bool {
        payload.len() >= 2 && payload[0] != 0 && payload[1] & Self::HEAD_FULL != 0
    }

    /// Where a record stands, read from its first bytes only: a full record says so itself, a
    /// delta is the sub-tick after `previous` (where the record before it stood). `None` where
    /// [`Self::decode`] would refuse the record for its position.
    pub(crate) fn peek_position(payload: &[u8], previous: Option<TickPos>) -> Option<TickPos> {
        let mut r = Reader::new(payload);
        if r.u8() == 0 {
            return None;
        }
        let head = r.u8();
        let sub = head & Self::HEAD_SUB;
        if sub >= SUB_TICKS {
            return None;
        }
        let position = if head & Self::HEAD_FULL != 0 {
            TickPos {
                tick: r.varint(),
                sub,
            }
        } else {
            let expected = previous?.next_sub_tick();
            if expected.sub != sub || r.u8() != expected.tick as u8 {
                return None;
            }
            expected
        };
        (!r.short()).then_some(position)
    }

    #[cfg(test)]
    pub(crate) fn encode(&self, previous: Option<&SubTickRecord>) -> Vec<u8> {
        let mut out = Vec::with_capacity(64);
        self.encode_into(previous, &mut out);
        out
    }

    /// Test only: the record as an older build wrote it (`version` 1: no plan).
    #[cfg(test)]
    pub(crate) fn encode_as(&self, previous: Option<&SubTickRecord>, version: u8) -> Vec<u8> {
        let mut out = Vec::with_capacity(64);
        self.encode_version(previous, version, &mut out);
        out
    }

    /// Encode into a reused buffer (cleared first): as a delta against `previous` when that is
    /// the sub-tick right before this one, else as a full record.
    pub(crate) fn encode_into(&self, previous: Option<&SubTickRecord>, out: &mut Vec<u8>) {
        self.encode_version(previous, Self::VERSION, out);
    }

    fn encode_version(&self, previous: Option<&SubTickRecord>, version: u8, out: &mut Vec<u8>) {
        let previous =
            previous.filter(|previous| previous.position().next_sub_tick() == self.position());
        let tick = &self.tick;
        let misc = (
            move_bits(&tick.input),
            tick.third_person_view,
            tick.held_slot,
        );
        let (keys, misc_changed, fast) = match previous {
            Some(previous) => (
                tick.keys != previous.tick.keys,
                misc != (
                    move_bits(&previous.tick.input),
                    previous.tick.third_person_view,
                    previous.tick.held_slot,
                ),
                self.fast != previous.fast,
            ),
            None => (
                tick.keys != KeyRecord::default(),
                misc != (0, 0, 0),
                !self.fast.is_empty(),
            ),
        };
        let head = (self.sub & Self::HEAD_SUB)
            | if previous.is_none() {
                Self::HEAD_FULL
            } else {
                0
            }
            | if tick.player.is_some() {
                Self::HEAD_PLAYER
            } else {
                0
            }
            | if tick.input_allowed {
                Self::HEAD_INPUT_ALLOWED
            } else {
                0
            }
            | if keys { Self::HEAD_KEYS } else { 0 }
            | if misc_changed { Self::HEAD_MISC } else { 0 }
            | if fast { Self::HEAD_FAST } else { 0 };
        let mut w = Writer::reuse(out);
        w.u8(version);
        w.u8(head);
        match previous {
            Some(_) => w.u8(tick.client_tick as u8),
            None => w.varint(tick.client_tick),
        }
        if keys {
            tick.keys.encode(&mut w);
        }
        if misc_changed {
            w.u8(misc.0);
            w.u8(misc.1);
            w.u8(misc.2);
        }
        if fast {
            w.varint(self.fast.len() as u64);
            let mut last = 0i64;
            for (i, id) in self.fast.iter().enumerate() {
                let id = i64::from(*id);
                if i == 0 {
                    w.svarint(id);
                } else {
                    w.varint(id.wrapping_sub(last) as u64);
                }
                last = id;
            }
        }
        let Some(previous) = previous else {
            w.f32(tick.input.yaw);
            w.f32(tick.input.pitch);
            if let Some(player) = &tick.player {
                player.encode(&mut w);
                self.sub_step.encode(&mut w, version);
            }
            return;
        };
        // The misses go after a mask the encoder only knows at the end: write them, then the
        // mask, and rotate the mask in front of them.
        let start = w.0.len();
        let mut slots = EncodeSlots {
            mask: 0,
            out: Writer(&mut *w.0),
        };
        let (mut yaw, mut pitch) = (tick.input.yaw, tick.input.pitch);
        slots.f32(slot::INPUT_YAW, &mut yaw, previous.tick.input.yaw);
        slots.f32(slot::INPUT_PITCH, &mut pitch, previous.tick.input.pitch);
        let raw_player = match (&tick.player, &previous.tick.player) {
            (Some(now), Some(was)) => {
                let mut now = *now;
                let step = (version >= Self::PLAN_VERSION).then_some(&previous.sub_step);
                player_slots(&mut slots, &mut now, was, &tick.input, step);
                let mut sub_step = self.sub_step;
                sub_step_slots(
                    &mut slots,
                    &mut sub_step,
                    &previous.sub_step,
                    &now,
                    was,
                    version,
                );
                None
            }
            (now, _) => *now,
        };
        let mask = slots.mask;
        let misses = w.0.len() - start;
        w.varint(mask);
        let mask_len = w.0.len() - start - misses;
        w.0[start..].rotate_right(mask_len);
        if let Some(player) = raw_player {
            player.encode(&mut w);
            self.sub_step.encode(&mut w, version);
        }
    }

    /// Decode a record; a delta needs the record of the sub-tick right before it (`previous`).
    /// `None` for a malformed or cut-short record, for a delta without its previous record, and
    /// for a record version this build does not know.
    pub(crate) fn decode(payload: &[u8], previous: Option<&SubTickRecord>) -> Option<Self> {
        let mut r = Reader::new(payload);
        let version = r.u8();
        if version == 0 || version > Self::VERSION {
            return None;
        }
        let head = r.u8();
        let sub = head & Self::HEAD_SUB;
        if sub >= SUB_TICKS {
            return None;
        }
        let previous = if head & Self::HEAD_FULL != 0 {
            None
        } else {
            let previous = previous?;
            let expected = previous.position().next_sub_tick();
            if expected.sub != sub || r.u8() != expected.tick as u8 {
                return None;
            }
            Some(previous)
        };
        let client_tick = match previous {
            Some(previous) => previous.position().next_sub_tick().tick,
            None => r.varint(),
        };
        let keys = if head & Self::HEAD_KEYS != 0 {
            KeyRecord::decode(&mut r)
        } else {
            previous.map_or_else(KeyRecord::default, |previous| previous.tick.keys.clone())
        };
        let (bits, third_person_view, held_slot) = if head & Self::HEAD_MISC != 0 {
            (r.u8(), r.u8(), r.u8())
        } else {
            previous.map_or((0, 0, 0), |previous| {
                (
                    move_bits(&previous.tick.input),
                    previous.tick.third_person_view,
                    previous.tick.held_slot,
                )
            })
        };
        let fast = if head & Self::HEAD_FAST != 0 {
            let count = (r.varint() as usize).min(payload.len());
            let mut fast = Vec::with_capacity(count);
            let mut last = 0i64;
            for i in 0..count {
                let id = if i == 0 {
                    r.svarint()
                } else {
                    last.wrapping_add(r.varint() as i64)
                };
                fast.push(id as i32);
                last = id;
            }
            fast
        } else {
            previous.map_or_else(Vec::new, |previous| previous.fast.clone())
        };
        let has_player = head & Self::HEAD_PLAYER != 0;
        let (input, player, sub_step) = match previous {
            None => {
                let yaw = r.f32();
                let pitch = r.f32();
                let player = has_player.then(|| PlayerStateRecord::decode(&mut r));
                let sub_step = if has_player {
                    SubStepRecord::decode(&mut r, version)
                } else {
                    SubStepRecord::default()
                };
                (move_input_from(bits, yaw, pitch), player, sub_step)
            }
            Some(previous) => {
                let mask = r.varint();
                let mut slots = DecodeSlots { mask, r: &mut r };
                let (mut yaw, mut pitch) = (0.0, 0.0);
                slots.f32(slot::INPUT_YAW, &mut yaw, previous.tick.input.yaw);
                slots.f32(slot::INPUT_PITCH, &mut pitch, previous.tick.input.pitch);
                let input = move_input_from(bits, yaw, pitch);
                let (player, sub_step) = match (has_player, &previous.tick.player) {
                    (false, _) => (None, SubStepRecord::default()),
                    (true, Some(was)) => {
                        let mut now = *was;
                        let step = (version >= Self::PLAN_VERSION).then_some(&previous.sub_step);
                        player_slots(&mut slots, &mut now, was, &input, step);
                        let mut sub_step = previous.sub_step;
                        sub_step_slots(
                            &mut slots,
                            &mut sub_step,
                            &previous.sub_step,
                            &now,
                            was,
                            version,
                        );
                        (Some(now), sub_step)
                    }
                    (true, None) => {
                        let player = PlayerStateRecord::decode(slots.r);
                        (Some(player), SubStepRecord::decode(slots.r, version))
                    }
                };
                (input, player, sub_step)
            }
        };
        if r.short() {
            return None;
        }
        Some(Self {
            tick: TickRecord {
                client_tick,
                input_allowed: head & Self::HEAD_INPUT_ALLOWED != 0,
                keys,
                input,
                third_person_view,
                held_slot,
                player,
            },
            sub,
            fast,
            sub_step,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// FRAME
// ---------------------------------------------------------------------------------------------

/// One rendered frame of the recording.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FrameRecord {
    /// Client ticks run before this frame rendered.
    pub(crate) client_tick: u64,
    /// The frame's partial tick, exactly.
    pub(crate) partial: f32,
    /// The player's look after this frame's mouse movement (`rotationYaw`).
    pub(crate) yaw: f32,
    /// The player's look after this frame's mouse movement (`rotationPitch`).
    pub(crate) pitch: f32,
    /// The Zoom mod's FOV divisor this frame (1.0 = not zoomed).
    pub(crate) zoom: f32,
    /// Bit 0: F1 (HUD hidden).
    pub(crate) flags: u8,
    /// How far the enchantment-glint clock moved since the previous frame record (or since the
    /// session record), in ms modulo [`GLINT_CLOCK_PERIOD_MS`].
    pub(crate) glint_step_ms: u64,
    /// Vanilla's `GuiIngame.prevVignetteBrightness` as this frame began, when it changed since
    /// the previous frame record (it eases one percent per *rendered frame*, so playback at
    /// another frame rate must be told it). `None` = unchanged.
    pub(crate) vignette: Option<f32>,
    /// In the 60 TPS mode: the last sub-tick that ran (`0..SUB_TICKS`) and the fraction of the
    /// way to the next sub-tick, which the player's own view and the fast entities are drawn
    /// with. `None` at 20 Hz.
    pub(crate) sub: Option<(u8, f32)>,
}

/// The world tick's partial from a sub-tick's, exactly as the frame timer computes it
/// (`mc_render::frame::Timer::render_partial_ticks`).
pub(crate) fn world_partial(last_sub: u8, sub_partial: f32) -> f32 {
    (f32::from(last_sub) + sub_partial) / f32::from(SUB_TICKS)
}

impl FrameRecord {
    const VERSION: u8 = 1;
    /// [`Self::flags`]: the HUD was hidden (F1).
    pub(crate) const FLAG_HUD_HIDDEN: u8 = 1;
    /// The world partial does not follow from the sub-tick's (it follows the record).
    const RAW_WORLD_PARTIAL: u8 = 0x08;
    /// Bits 4-5: the last sub-tick plus one (0 = a 20 Hz frame).
    const RAW_SUB_SHIFT: u8 = 4;
    const RAW_SUB: u8 = 0x30;

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(24);
        self.encode_into(&mut out);
        out
    }

    /// [`Self::encode`] into a reused buffer (cleared first).
    pub(crate) fn encode_into(&self, out: &mut Vec<u8>) {
        let mut w = Writer::reuse(out);
        w.u8(Self::VERSION);
        w.varint(self.client_tick);
        // At 60 Hz the partial slot holds the sub-tick's partial, and the world's is computed
        // from it as the timer computes it (stored as well only if that ever differs).
        let (partial, sub_flags, raw_world) = match self.sub {
            Some((last, sub_partial)) => {
                let last = last.min(SUB_TICKS - 1);
                let raw_world =
                    world_partial(last, sub_partial).to_bits() != self.partial.to_bits();
                (
                    sub_partial,
                    (last + 1) << Self::RAW_SUB_SHIFT
                        | if raw_world {
                            Self::RAW_WORLD_PARTIAL
                        } else {
                            0
                        },
                    raw_world,
                )
            }
            None => (self.partial, 0, false),
        };
        w.f32(partial);
        w.f32(self.yaw);
        w.f32(self.pitch);
        // The zoom divisor is 1.0 in almost every frame, and the vignette settles once the light
        // stops changing: one flag byte each instead of four.
        let zoomed = self.zoom != 1.0;
        w.u8(self.flags
            | sub_flags
            | if zoomed { 0x80 } else { 0 }
            | if self.vignette.is_some() { 0x40 } else { 0 });
        if zoomed {
            w.f32(self.zoom);
        }
        w.varint(self.glint_step_ms);
        if let Some(vignette) = self.vignette {
            w.f32(vignette);
        }
        if raw_world {
            w.f32(self.partial);
        }
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        if r.u8() == 0 {
            return None;
        }
        let client_tick = r.varint();
        let partial = r.f32();
        let yaw = r.f32();
        let pitch = r.f32();
        let raw_flags = r.u8();
        let zoom = if raw_flags & 0x80 != 0 { r.f32() } else { 1.0 };
        if r.short() {
            return None;
        }
        // A record from before these fields existed decodes them as "no step" and "unchanged".
        let glint_step_ms = r.varint();
        let vignette = if raw_flags & 0x40 != 0 {
            let vignette = r.f32();
            if r.short() {
                return None;
            }
            Some(vignette)
        } else {
            None
        };
        let (partial, sub) = match (raw_flags & Self::RAW_SUB) >> Self::RAW_SUB_SHIFT {
            0 => (partial, None),
            plus_one => {
                let last = plus_one - 1;
                let world = if raw_flags & Self::RAW_WORLD_PARTIAL != 0 {
                    let world = r.f32();
                    if r.short() {
                        return None;
                    }
                    world
                } else {
                    world_partial(last, partial)
                };
                (world, Some((last, partial)))
            }
        };
        // The frame timer's partials are within a tick.
        let within = |partial: f32| {
            if (0.0..=1.0).contains(&partial) {
                partial
            } else {
                0.0
            }
        };
        let partial = within(partial);
        let sub = sub.map(|(last, partial)| (last, within(partial)));
        Some(Self {
            client_tick,
            partial,
            yaw,
            pitch,
            zoom,
            flags: raw_flags & 0x07,
            glint_step_ms,
            vignette,
            sub,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// SOUND
// ---------------------------------------------------------------------------------------------

/// One sound the recording client started: the request exactly as built, plus the variant the
/// engine's weighted pick chose, so playback and the export mix play the same file.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SoundRecord {
    /// The sound event, e.g. `minecraft:game.player.hurt`.
    pub(crate) event: String,
    /// The chosen `.ogg`, e.g. `minecraft:sounds/damage/hit1.ogg`, if a variant was picked (the
    /// master fader at zero skips the pick).
    pub(crate) file: Option<String>,
    /// `SoundCategory` as its `mc_audio` index.
    pub(crate) category: u8,
    /// `ISound.getVolume()`.
    pub(crate) volume: f32,
    /// `ISound.getPitch()`.
    pub(crate) pitch: f32,
    /// The chosen variant's own volume multiplier.
    pub(crate) variant_volume: f32,
    /// The chosen variant's own pitch multiplier.
    pub(crate) variant_pitch: f32,
    /// World position, or `None` for a non-positional sound.
    pub(crate) position: Option<DVec3>,
    /// Linear distance attenuation (else none).
    pub(crate) attenuation_linear: bool,
    /// Decoded incrementally (music, records).
    pub(crate) streaming: bool,
    /// `ISound.canRepeat()`.
    pub(crate) repeat: bool,
    /// `ISound.getRepeatDelay()`.
    pub(crate) repeat_delay_ticks: i32,
}

impl SoundRecord {
    const VERSION: u8 = 1;

    #[cfg(test)]
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(96);
        self.encode_into(&mut out);
        out
    }

    /// [`Self::encode`] into a reused buffer (cleared first).
    pub(crate) fn encode_into(&self, out: &mut Vec<u8>) {
        let mut w = Writer::reuse(out);
        w.u8(Self::VERSION);
        w.str(&self.event);
        w.str(self.file.as_deref().unwrap_or(""));
        w.u8(self.category);
        w.f32(self.volume);
        w.f32(self.pitch);
        w.f32(self.variant_volume);
        w.f32(self.variant_pitch);
        let bits = u8::from(self.position.is_some())
            | u8::from(self.attenuation_linear) << 1
            | u8::from(self.streaming) << 2
            | u8::from(self.repeat) << 3;
        w.u8(bits);
        if let Some(position) = self.position {
            w.dvec3(position);
        }
        w.svarint(i64::from(self.repeat_delay_ticks));
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        if r.u8() == 0 {
            return None;
        }
        let event = r.str();
        let file = r.str();
        let category = r.u8();
        let volume = r.f32();
        let pitch = r.f32();
        let variant_volume = r.f32();
        let variant_pitch = r.f32();
        let bits = r.u8();
        let position = (bits & 1 != 0).then(|| r.dvec3());
        let repeat_delay_ticks = r.svarint() as i32;
        if r.short() {
            return None;
        }
        Some(Self {
            event,
            file: (!file.is_empty()).then_some(file),
            category,
            volume,
            pitch,
            variant_volume,
            variant_pitch,
            position,
            attenuation_linear: bits & 2 != 0,
            streaming: bits & 4 != 0,
            repeat: bits & 8 != 0,
            repeat_delay_ticks,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// EVENT
// ---------------------------------------------------------------------------------------------

/// A rare client-side event. Unknown event ids are skipped by playback.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum EventRecord {
    /// F1 toggled: whether the HUD is hidden now.
    HudHidden(bool),
}

impl EventRecord {
    const VERSION: u8 = 1;

    #[cfg(test)]
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4);
        self.encode_into(&mut out);
        out
    }

    /// [`Self::encode`] into a reused buffer (cleared first).
    pub(crate) fn encode_into(&self, out: &mut Vec<u8>) {
        let mut w = Writer::reuse(out);
        w.u8(Self::VERSION);
        match self {
            EventRecord::HudHidden(hidden) => {
                w.u8(1);
                w.bool(*hidden);
            }
        }
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        if r.u8() == 0 {
            return None;
        }
        match r.u8() {
            1 => Some(EventRecord::HudHidden(r.bool())),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_state() -> PlayerStateRecord {
        let mut state = PhysicsState::new_player(DVec3::new(-3891.5, 74.0, 2059.5));
        state.vel = DVec3::new(0.1, -0.0784000015258789, -0.25);
        state.yaw = 123.456;
        state.pitch = -12.5;
        state.sprinting = true;
        state.on_ground = true;
        state.limb_swing = 7.25;
        state.limb_swing_amount = 0.75;
        state.camera_pitch = 0.0123;
        state.next_step_distance = 9;
        state.jump_ticks = -1;
        state.first_update = false;
        PlayerStateRecord::capture(&state)
    }

    #[test]
    fn varints_round_trip_at_the_edges() {
        let mut buf = vec![0xAA; 3];
        let mut w = Writer::reuse(&mut buf);
        for value in [
            0u64,
            1,
            127,
            128,
            16_383,
            16_384,
            u64::from(u32::MAX),
            u64::MAX,
        ] {
            w.varint(value);
        }
        for value in [
            0i64,
            -1,
            1,
            -64,
            64,
            i64::from(i32::MIN),
            i64::MAX,
            i64::MIN,
        ] {
            w.svarint(value);
        }
        let mut r = Reader::new(&buf);
        for value in [
            0u64,
            1,
            127,
            128,
            16_383,
            16_384,
            u64::from(u32::MAX),
            u64::MAX,
        ] {
            assert_eq!(r.varint(), value);
        }
        for value in [
            0i64,
            -1,
            1,
            -64,
            64,
            i64::from(i32::MIN),
            i64::MAX,
            i64::MIN,
        ] {
            assert_eq!(r.svarint(), value);
        }
        assert!(!r.short());
    }

    #[test]
    fn a_tick_record_round_trips_bit_for_bit() {
        let record = TickRecord {
            client_tick: 123_456,
            input_allowed: true,
            keys: KeyRecord {
                held: 0b1_0000_0001,
                presses: vec![(0, 3), (8, 1)],
                hotbar_scroll: -2,
                ctrl: true,
            },
            input: MoveInput {
                forward: true,
                sprint: true,
                jump: true,
                yaw: 359.99997,
                pitch: -90.0,
                ..MoveInput::default()
            },
            third_person_view: 2,
            held_slot: 7,
            player: Some(sample_state()),
        };
        let bytes = record.encode();
        assert_eq!(TickRecord::decode(&bytes), Some(record.clone()));
        // A negative zero and a NaN-free float must keep their exact bits.
        let mut negative_zero = record.clone();
        negative_zero.input.yaw = -0.0;
        let decoded = TickRecord::decode(&negative_zero.encode()).expect("decodes");
        assert_eq!(decoded.input.yaw.to_bits(), (-0.0f32).to_bits());
    }

    #[test]
    fn a_truncated_tick_record_is_rejected_not_misread() {
        let bytes = TickRecord {
            client_tick: 5,
            input_allowed: false,
            keys: KeyRecord::default(),
            input: MoveInput::default(),
            third_person_view: 0,
            held_slot: 0,
            player: Some(sample_state()),
        }
        .encode();
        assert!(TickRecord::decode(&bytes[..bytes.len() - 3]).is_none());
        // A future version that appends fields still decodes the known prefix.
        let mut longer = bytes.clone();
        longer.extend_from_slice(&[1, 2, 3, 4]);
        assert!(TickRecord::decode(&longer).is_some());
    }

    #[test]
    fn applying_a_state_reports_whether_it_changed_anything() {
        let recorded = sample_state();
        let mut live = PhysicsState::new_player(DVec3::ZERO);
        assert!(
            recorded.apply(&mut live),
            "a different state is overwritten"
        );
        assert_eq!(PlayerStateRecord::capture(&live), recorded);
        assert!(!recorded.apply(&mut live), "the same state is a no-op");
        // The bounding box moved with the feet (set_position), so the box test matches.
        let mut moved = PhysicsState::new_player(recorded.pos);
        moved.width = recorded.width;
        moved.height = recorded.height;
        moved.set_position(recorded.pos);
        assert_eq!(live.aabb(), moved.aabb());
    }

    /// A file can hold a partial that no timer gives: the frame is then right at its tick.
    #[test]
    fn a_frames_partials_are_within_a_tick() {
        for (partial, read) in [
            (0.0, 0.0),
            (0.999_999_9, 0.999_999_9),
            (1.0, 1.0),
            (1.5, 0.0),
            (1.0e30, 0.0),
            (-0.25, 0.0),
            (f32::INFINITY, 0.0),
            (f32::NAN, 0.0),
        ] {
            let frame = FrameRecord {
                partial,
                yaw: 400.0,
                sub: Some((1, partial)),
                ..FrameRecord::decode(&[1; 16]).expect("a frame")
            };
            let decoded = FrameRecord::decode(&frame.encode()).expect("a frame");
            assert_eq!(decoded.partial, read);
            assert_eq!(decoded.sub, Some((1, read)));
            assert_eq!(decoded.yaw, 400.0);
        }
    }

    #[test]
    fn frame_records_are_small_and_exact() {
        let plain = FrameRecord {
            client_tick: 1_500,
            partial: 0.123_456_79,
            yaw: -45.5,
            pitch: 12.25,
            zoom: 1.0,
            flags: 0,
            glint_step_ms: 7,
            vignette: None,
            sub: None,
        };
        let bytes = plain.encode();
        assert!(bytes.len() <= 17, "{} bytes", bytes.len());
        assert_eq!(FrameRecord::decode(&bytes), Some(plain));
        let zoomed = FrameRecord {
            zoom: 4.0,
            flags: FrameRecord::FLAG_HUD_HIDDEN,
            vignette: Some(0.731_234_5),
            ..plain
        };
        assert_eq!(FrameRecord::decode(&zoomed.encode()), Some(zoomed));
        // A truncated vignette is corruption, not "unchanged".
        let bytes = zoomed.encode();
        assert_eq!(FrameRecord::decode(&bytes[..bytes.len() - 1]), None);
    }

    #[test]
    fn sound_and_session_and_event_records_round_trip() {
        let sound = SoundRecord {
            event: "minecraft:game.player.hurt".into(),
            file: Some("minecraft:sounds/damage/hit2.ogg".into()),
            category: 6,
            volume: 1.0,
            pitch: 0.912,
            variant_volume: 1.0,
            variant_pitch: 1.0,
            position: Some(DVec3::new(1.5, 64.0, -2.25)),
            attenuation_linear: true,
            streaming: false,
            repeat: false,
            repeat_delay_ticks: 0,
        };
        assert_eq!(SoundRecord::decode(&sound.encode()), Some(sound.clone()));
        let ambient = SoundRecord {
            file: None,
            position: None,
            attenuation_linear: false,
            ..sound
        };
        assert_eq!(SoundRecord::decode(&ambient.encode()), Some(ambient));

        let session = SessionRecord {
            client_tick: 99,
            particle_seed: -7,
            entity_seed: 0x1234_5678_9ABC,
            third_person_view: 1,
            fov: 90.0,
            view_bobbing: true,
            hud_hidden: false,
            glint_ms: GLINT_CLOCK_PERIOD_MS - 1,
            hud: 1,
        };
        assert_eq!(
            SessionRecord::decode(&session.encode()),
            Some(session.clone())
        );
        // An older build's record ends after the glint clock: no HUD
        // records.
        let older = session.encode();
        assert_eq!(
            SessionRecord::decode(&older[..older.len() - 1]),
            Some(SessionRecord { hud: 0, ..session })
        );
        let event = EventRecord::HudHidden(true);
        assert_eq!(EventRecord::decode(&event.encode()), Some(event));
        assert_eq!(
            EventRecord::decode(&[1, 200]),
            None,
            "unknown events are skipped"
        );
    }


    /// A state's exact bits, field by field (`==` would let a 0.0 pass for a -0.0 and fail a NaN).
    fn raw(state: &PlayerStateRecord) -> Vec<u8> {
        let mut out = Vec::new();
        state.encode(&mut Writer(&mut out));
        out
    }

    /// A sub-tick record's exact bits.
    fn raw_sub_tick(record: &SubTickRecord) -> Vec<u8> {
        let mut out = record.tick.encode();
        out.extend_from_slice(&[record.sub]);
        for id in &record.fast {
            out.extend_from_slice(&id.to_le_bytes());
        }
        record
            .sub_step
            .encode(&mut Writer(&mut out), SubTickRecord::VERSION);
        out
    }

    /// A small deterministic generator for the chains below.
    struct Noise(u64);

    impl Noise {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn chance(&mut self, one_in: u64) -> bool {
            self.next().is_multiple_of(one_in)
        }

        fn unit(&mut self) -> f64 {
            (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }

        /// A value no prediction hits: a special float now and then.
        fn odd_f64(&mut self) -> f64 {
            match self.next() % 8 {
                0 => -0.0,
                1 => f64::from_bits(0x7FF8_0000_0000_1234),
                2 => f64::INFINITY,
                3 => f64::MIN_POSITIVE / 3.0,
                _ => (self.unit() - 0.5) * 1e3,
            }
        }

        fn odd_f32(&mut self) -> f32 {
            match self.next() % 6 {
                0 => -0.0,
                1 => f32::from_bits(0xFFC0_0042),
                2 => f32::NEG_INFINITY,
                _ => ((self.unit() - 0.5) * 100.0) as f32,
            }
        }
    }

    /// A chain of sub-ticks: mostly a player running, jumping and turning as the 60 TPS mode
    /// moves one, with every kind of break in it.
    fn sub_tick_chain(length: usize, seed: u64) -> Vec<SubTickRecord> {
        let mut noise = Noise(seed);
        // The tick's plan draws from its own noise, so the rest of a chain stays as it was.
        let mut plan_noise = Noise(seed ^ 0x2545_F491_4F6C_DD1D);
        let mut state = sample_state();
        let mut position = TickPos { tick: 40, sub: 0 };
        let mut keys = KeyRecord::default();
        let mut fast = vec![2, 7];
        let mut step = SubStepRecord {
            ground_window_slipperiness: 0.6,
            ..SubStepRecord::default()
        };
        let mut plan = TickPlan::default();
        let mut out = Vec::with_capacity(length);
        for _ in 0..length {
            let (was, was_step) = (state, step);
            // A sub-tick of plain motion.
            state.prev_pos = state.pos;
            state.pos.x += state.vel.x / 3.0;
            state.pos.z += state.vel.z / 3.0;
            state.vel.x = state.vel.x * 0.8 + (noise.unit() - 0.5) * 0.05;
            state.vel.z = state.vel.z * 0.8 + (noise.unit() - 0.5) * 0.05;
            state.yaw += ((noise.unit() - 0.5) * 3.0) as f32;
            state.pitch = (state.pitch + ((noise.unit() - 0.5) * 2.0) as f32).clamp(-90.0, 90.0);
            state.prev_camera_yaw = state.camera_yaw;
            state.camera_yaw *= 0.9;
            state.prev_limb_swing_amount = state.limb_swing_amount;
            state.limb_swing += state.limb_swing_amount / 3.0;
            if noise.chance(17) {
                state.on_ground = !state.on_ground;
                state.jumping = !state.on_ground;
            }
            state.jump_ticks = (state.jump_ticks - 1).max(0);
            if noise.chance(29) {
                state.jump_ticks = 30;
                state.vel.y = 0.42;
            }
            // Values no prediction hits.
            if noise.chance(5) {
                state.pos.y = noise.odd_f64();
            }
            if noise.chance(7) {
                state.vel.y = noise.odd_f64();
            }
            if noise.chance(9) {
                state.fall_distance = noise.odd_f32();
            }
            if noise.chance(11) {
                state.render_arm_yaw = noise.odd_f32();
            }
            if noise.chance(13) {
                state.next_step_distance = noise.next() as i32;
            }
            if noise.chance(19) {
                state.sprinting = !state.sprinting;
                state.in_water = noise.chance(2);
                state.first_update = noise.chance(2);
            }
            if noise.chance(23) {
                keys.held ^= 1 << (noise.next() % 20);
                keys.presses = if noise.chance(2) {
                    vec![(3, 1)]
                } else {
                    Vec::new()
                };
                keys.hotbar_scroll = (noise.next() % 5) as i32 - 2;
            }
            if noise.chance(31) {
                fast = (0..noise.next() % 4)
                    .map(|i| (i * 1_000 + 5) as i32 - 900)
                    .collect();
            }
            // The 60 TPS physics' own fields: mostly as predicted, with every kind of break.
            step.tick_phase = (step.tick_phase + 1) % 3;
            step.ground_window = if state.on_ground {
                2
            } else {
                step.ground_window.saturating_sub(1)
            };
            if noise.chance(47) {
                step.tick_phase = (noise.next() % 3) as u8;
            }
            if noise.chance(53) {
                step.ground_window = (noise.next() % 4) as u8;
            }
            if noise.chance(59) {
                step.ground_window_slipperiness = noise.odd_f32();
            }
            if noise.chance(61) {
                step.pinned_y = !step.pinned_y;
            }
            if noise.chance(67) {
                step.slime_hold = match step.slime_hold {
                    Some(_) => None,
                    None => Some((noise.odd_f64(), noise.chance(2))),
                };
            }
            if noise.chance(71) {
                step.slime_damping = match step.slime_damping {
                    Some(_) => None,
                    None => Some(noise.odd_f64()),
                };
            }
            if noise.chance(73) {
                step.soul_sand_tick = (noise.next() % 4) as u32;
                step.soul_sand_seen = (noise.next() % 300) as u32;
            }
            if noise.chance(79) {
                step.slime_rest = !step.slime_rest;
                step.landing_free = noise.chance(2);
            }
            // The tick's plan: made at a tick's first sub-tick from where the tick starts and the
            // motion it starts with, kept to the tick's end, none in water; with every kind of
            // break.
            if state.in_water {
                plan.step_gate_y = None;
                plan.tick_floor_y = None;
                plan.tick_end_y = None;
                plan.y_hold = None;
            } else {
                if step.tick_phase == 1 {
                    let start = was.pos.y;
                    let took_off = state.jump_ticks > was.jump_ticks;
                    let dy = if took_off {
                        f64::from(frozen::JUMP_MOTION)
                    } else if was.vel.y.abs() < frozen::CUT_OFF {
                        0.0
                    } else {
                        was.vel.y
                    };
                    let stops = dy < 0.0 && (was.on_ground || state.on_ground);
                    plan.tick_floor_y =
                        stops.then_some(if was.on_ground { start } else { state.pos.y });
                    let ground = step.ground_window == 2 || was_step.ground_window > 0;
                    plan.step_gate_y = (ground || stops).then_some(start);
                    let free = !(was_step.pinned_y && !took_off)
                        && was_step.slime_hold.is_none()
                        && was_step.slime_damping.is_none()
                        && !(was.on_ground && state.sneaking);
                    plan.tick_end_y = free.then_some(start + dy);
                    let moved = if stops { 0.0 } else { dy };
                    plan.tick_end_motion = (moved - frozen::GRAVITY) * frozen::DRAG_Y;
                }
                plan.sub_tick_vel_y = state.vel.y;
            }
            if step.tick_phase == 0 {
                plan.y_hold = None;
                plan.tick_collided_horizontally = state.collided_horizontally;
            }
            let toggled = |value: Option<f64>, noise: &mut Noise| match value {
                Some(_) => None,
                None => Some(noise.odd_f64()),
            };
            if plan_noise.chance(83) {
                plan.y_hold = toggled(plan.y_hold, &mut plan_noise);
            }
            if plan_noise.chance(89) {
                plan.step_gate_y = toggled(plan.step_gate_y, &mut plan_noise);
            }
            if plan_noise.chance(97) {
                plan.tick_floor_y = toggled(plan.tick_floor_y, &mut plan_noise);
            }
            if plan_noise.chance(101) {
                plan.tick_end_y = toggled(plan.tick_end_y, &mut plan_noise);
            }
            if plan_noise.chance(103) {
                plan.tick_end_motion = plan_noise.odd_f64();
            }
            if plan_noise.chance(107) {
                plan.tick_collided_horizontally = !plan.tick_collided_horizontally;
            }
            if plan_noise.chance(109) {
                plan.sub_tick_vel_y = plan_noise.odd_f64();
            }
            // Now and then a record re-coded from one without a plan.
            step.plan = (!plan_noise.chance(113)).then_some(plan);
            let bits = noise.next() as u8;
            let player = if noise.chance(37) { None } else { Some(state) };
            out.push(SubTickRecord {
                sub_step: if player.is_some() {
                    step
                } else {
                    SubStepRecord::default()
                },
                tick: TickRecord {
                    client_tick: position.tick,
                    input_allowed: !noise.chance(41),
                    keys: keys.clone(),
                    input: move_input_from(
                        if noise.chance(3) { bits } else { 0b0100_0001 },
                        state.yaw,
                        state.pitch,
                    ),
                    third_person_view: (noise.next() % 3) as u8 * u8::from(noise.chance(13)),
                    held_slot: (noise.next() % 9) as u8 * u8::from(noise.chance(11)),
                    player,
                },
                sub: position.sub,
                fast: fast.clone(),
            });
            // Now and then the chain breaks: a sub-tick is missing.
            position = position.next_sub_tick();
            if noise.chance(43) {
                position = position.next_sub_tick();
            }
        }
        out
    }

    #[test]
    fn sub_tick_records_round_trip_bit_for_bit() {
        for seed in [1, 0x9E37_79B9_7F4A_7C15, 77] {
            let chain = sub_tick_chain(3_000, seed);
            let mut previous: Option<&SubTickRecord> = None;
            let mut decoded_previous: Option<SubTickRecord> = None;
            let (mut deltas, mut bytes) = (0, 0);
            for record in &chain {
                let payload = record.encode(previous);
                let full = SubTickRecord::is_full(&payload);
                let follows = previous.is_some_and(|previous| {
                    previous.position().next_sub_tick() == record.position()
                });
                assert_eq!(full, !follows, "a delta exactly when the sub-tick follows");
                deltas += usize::from(!full);
                bytes += payload.len();
                let decoded = SubTickRecord::decode(&payload, decoded_previous.as_ref())
                    .expect("decodes against the decoded previous record");
                assert_eq!(raw_sub_tick(&decoded), raw_sub_tick(record));
                if let (Some(decoded), Some(original)) = (&decoded.tick.player, &record.tick.player)
                {
                    assert_eq!(raw(decoded), raw(original), "at {:?}", record.position());
                }
                previous = Some(record);
                decoded_previous = Some(decoded);
            }
            assert!(deltas > 2_500, "{deltas} deltas");
            // A noisy chain: every kind of value breaks its prediction now and then.
            assert!(bytes < chain.len() * 128, "{bytes} B");
        }
    }

    #[test]
    fn a_delta_needs_exactly_its_previous_record() {
        let chain = sub_tick_chain(3, 5);
        let (first, second) = (&chain[0], &chain[1]);
        assert_eq!(first.position().next_sub_tick(), second.position());
        let delta = second.encode(Some(first));
        assert!(!SubTickRecord::is_full(&delta));
        assert!(SubTickRecord::decode(&delta, Some(first)).is_some());
        assert!(SubTickRecord::decode(&delta, None).is_none(), "no previous");
        assert!(
            SubTickRecord::decode(&delta, Some(second)).is_none(),
            "the wrong previous"
        );
        let mut other_tick = first.clone();
        other_tick.tick.client_tick += 1;
        assert!(
            SubTickRecord::decode(&delta, Some(&other_tick)).is_none(),
            "a previous of another tick"
        );
        // Not the previous one: a full record.
        assert!(SubTickRecord::is_full(&second.encode(Some(&chain[2]))));
        assert!(SubTickRecord::is_full(&second.encode(None)));
    }

    #[test]
    fn a_cut_short_sub_tick_record_is_rejected_not_misread() {
        let chain = sub_tick_chain(200, 11);
        for pair in chain.windows(2) {
            let (previous, record) = (&pair[0], &pair[1]);
            for payload in [record.encode(Some(previous)), record.encode(None)] {
                for cut in 0..payload.len() {
                    assert!(
                        SubTickRecord::decode(&payload[..cut], Some(previous)).is_none(),
                        "{cut} of {} bytes",
                        payload.len()
                    );
                }
            }
        }
    }

    /// A record version 1 wrote (before the tick's plan was recorded) still decodes, to the same
    /// record without a plan; a version this build does not know is refused.
    #[test]
    fn version_one_sub_tick_records_still_decode_without_a_plan() {
        for seed in [3, 0x51_7CC1_B727_220A] {
            let chain = sub_tick_chain(2_000, seed);
            let mut previous: Option<&SubTickRecord> = None;
            let mut decoded_previous: Option<SubTickRecord> = None;
            let mut deltas = 0;
            for record in &chain {
                let payload = record.encode_as(previous, 1);
                assert_eq!(payload[0], 1);
                deltas += usize::from(!SubTickRecord::is_full(&payload));
                let decoded = SubTickRecord::decode(&payload, decoded_previous.as_ref())
                    .expect("decodes against the decoded previous record");
                assert_eq!(decoded.sub_step.plan, None);
                let mut want = record.clone();
                want.sub_step.plan = None;
                assert_eq!(raw_sub_tick(&decoded), raw_sub_tick(&want));
                if let (Some(decoded), Some(original)) = (&decoded.tick.player, &record.tick.player)
                {
                    assert_eq!(raw(decoded), raw(original), "at {:?}", record.position());
                }
                previous = Some(record);
                decoded_previous = Some(decoded);
            }
            assert!(deltas > 1_500, "{deltas} deltas");
        }
        let record = &sub_tick_chain(1, 9)[0];
        let mut payload = record.encode(None);
        assert_eq!(payload[0], SubTickRecord::VERSION);
        payload[0] = SubTickRecord::VERSION + 1;
        assert!(SubTickRecord::decode(&payload, None).is_none());
    }

    /// The sub-step's record puts back the tick's plan a correction ended (placing the player
    /// anew ends one, as a teleport must); one without a plan leaves the state its own and does
    /// not count it as a difference.
    #[test]
    fn a_sub_step_record_puts_back_the_ticks_plan() {
        let mut live = PhysicsState::new_player(DVec3::new(0.5, 64.0, 0.5));
        live.set_tick_rate(mc_physics::TickRate::Fast60);
        live.on_ground = true;
        live.tick_phase = 1;
        live.step_gate_y = Some(64.0);
        live.tick_floor_y = Some(64.0);
        live.tick_end_y = Some(64.0 + frozen::TICK_GRAVITY);
        live.tick_end_motion = frozen::TICK_GRAVITY;
        live.y_hold = Some(frozen::TICK_GRAVITY);
        live.tick_collided_horizontally = true;
        live.sub_tick_vel_y = frozen::TICK_GRAVITY;
        let (player, step) = (
            PlayerStateRecord::capture(&live),
            SubStepRecord::capture(&live),
        );
        let mut replayed = live;
        replayed.set_position(DVec3::new(0.5, 64.25, 0.5));
        assert!(player.apply(&mut replayed));
        assert_eq!(
            (replayed.step_gate_y, replayed.y_hold),
            (None, None),
            "placed anew"
        );
        assert!(step.apply(&mut replayed));
        assert_eq!(SubStepRecord::capture(&replayed), step);
        assert!(!step.apply(&mut replayed), "nothing left to put back");

        let old = SubStepRecord { plan: None, ..step };
        replayed.y_hold = None;
        assert!(!old.apply(&mut replayed));
        assert_eq!(replayed.y_hold, None, "the state's own plan");
        replayed.tick_phase = 2;
        assert!(old.apply(&mut replayed));
        assert_eq!(replayed.tick_phase, 1);
        assert_eq!(replayed.y_hold, None);
        assert_eq!(
            frozen::TICK_GRAVITY.to_bits(),
            frozen::GRAVITY_AFTER_DRAG.to_bits()
        );
    }

    /// Why the tick's plan is recorded: play started again from a recorded state inside a world
    /// tick (a clip or a saved state cut there, or a recorded state put over a re-run one, which
    /// places the player anew) goes on as the live sub-ticks did only with the plan. Runs that
    /// jump under a low ceiling, step up a slab, jump onto a block and walk off an edge, each
    /// started again after every sub-tick from a fresh state given only the two records and the
    /// sprint modifier (as a state's ops give it): with the plan every start goes on exactly as
    /// live for two ticks; with the record's plan left out (as in a version-1 record) many don't.
    #[test]
    fn play_started_again_inside_a_tick_needs_the_ticks_plan() {
        use mc_data::{block_by_name, BlockState};
        use mc_math::BlockPos;
        use mc_physics::{tick_player, MoveInput, TickRate};

        let block = |name: &str, meta: u8| {
            BlockState::new(block_by_name(name).expect("a block of 1.8"), meta)
        };
        let fill = |w: &mut mc_world::World, from: [i32; 3], to: [i32; 3], state: BlockState| {
            mc_physics::scene::fill(
                w,
                BlockPos::new(from[0], from[1], from[2]),
                BlockPos::new(to[0], to[1], to[2]),
                state,
            );
        };
        // Every side of the player's box stays between 64 and 128 here, where placing the player
        // anew gives back the box live play carried. Where a side crosses a power of two, live
        // play's box drifts from the one its feet give by a unit in the last place: a limit of
        // every restore, at 20 Hz too, that this test is not about.
        let mut w = mc_world::World::new();
        let stone = block("stone", 0);
        fill(&mut w, [90, 70, 66], [110, 70, 105], stone);
        fill(&mut w, [90, 71, 76], [110, 71, 76], block("stone_slab", 0));
        fill(&mut w, [90, 71, 80], [110, 71, 81], stone);
        fill(&mut w, [90, 73, 84], [110, 73, 90], stone);
        fill(&mut w, [90, 66, 106], [110, 66, 124], stone);

        let input = |jump: bool, sprint: bool, yaw: f32| MoveInput {
            forward: true,
            jump,
            sprint,
            yaw,
            ..MoveInput::default()
        };
        let runs = [
            (DVec3::new(100.5, 71.0, 70.5), input(true, true, 0.0), 450),
            (
                DVec3::new(100.5, 71.0, 70.5),
                input(false, false, 12.0),
                300,
            ),
            (DVec3::new(100.5, 71.0, 88.5), input(false, true, 0.0), 300),
            (DVec3::new(100.5, 71.0, 88.5), input(true, false, -5.0), 300),
        ];
        let start_again = |live: &PhysicsState, with_plan: bool| {
            let mut s = PhysicsState::new_player(DVec3::new(95.5, 71.0, 68.5));
            s.set_tick_rate(TickRate::Fast60);
            // A state's sprint op (`StateOp::Sprint`).
            s.sprint_modifier_amount = live.sprint_modifier_amount;
            let mut step = SubStepRecord::capture(live);
            if !with_plan {
                step.plan = None;
            }
            PlayerStateRecord::capture(live).apply(&mut s);
            step.apply(&mut s);
            s
        };
        let (mut starts, mut with_plan, mut without_plan) = (0, 0, 0);
        for (feet, keys, sub_ticks) in runs {
            let mut s = PhysicsState::new_player(feet);
            s.on_ground = true;
            s.set_tick_rate(TickRate::Fast60);
            let idle = MoveInput {
                yaw: keys.yaw,
                ..MoveInput::default()
            };
            for _ in 0..15 {
                tick_player(&w, &mut s, &idle);
            }
            let mut live = vec![s];
            for _ in 0..sub_ticks {
                tick_player(&w, &mut s, &keys);
                live.push(s);
            }
            let goes_on_as_live = |k: usize, mut s: PhysicsState| {
                (k + 1..live.len().min(k + 7)).all(|j| {
                    tick_player(&w, &mut s, &keys);
                    PlayerStateRecord::capture(&s) == PlayerStateRecord::capture(&live[j])
                        && SubStepRecord::capture(&s) == SubStepRecord::capture(&live[j])
                })
            };
            for (k, state) in live.iter().enumerate() {
                starts += 1;
                if !goes_on_as_live(k, start_again(state, true)) {
                    with_plan += 1;
                    eprintln!(
                        "from {feet:?}, after sub-tick {k}: went on differently with the plan"
                    );
                }
                without_plan += usize::from(!goes_on_as_live(k, start_again(state, false)));
            }
        }
        eprintln!(
            "started again {starts} times: with the plan {with_plan} went on differently, \
             without it {without_plan}"
        );
        assert_eq!(with_plan, 0);
        assert!(without_plan > 0, "the plan never mattered: no test");
    }

    #[test]
    fn the_frozen_arc_tangent_matches_the_platforms_to_an_ulp() {
        let ulps = |a: f64, b: f64| (a.to_bits() as i64 - b.to_bits() as i64).unsigned_abs();
        let mut worst = 0;
        let edges = [
            0.0,
            1e-300,
            7.45e-9,
            0.1,
            0.4375,
            0.437_499_999_999,
            0.6875,
            1.0,
            1.1875,
            2.4375,
            10.0,
            1e10,
            7.378_697_629_483_821e19,
            1e300,
        ];
        let sweep = (0..200_000).map(|i| (f64::from(i) - 100_000.0) * 3.3e-5);
        for x in edges.into_iter().flat_map(|x| [x, -x]).chain(sweep) {
            let n = ulps(frozen::atan(x), x.atan());
            worst = worst.max(n);
            assert!(n <= 1, "atan({x}) is {n} ulps off");
        }
        // The camera's tilt from it is the platform's, as a float, everywhere it is used.
        for i in 0..100_000 {
            let vel_y = (f64::from(i) - 50_000.0) * 8e-5;
            let x = -vel_y * 0.200_000_002_980_232_24;
            assert_eq!(
                ((frozen::atan(x) * 15.0) as f32).to_bits(),
                ((x.atan() * 15.0) as f32).to_bits(),
                "tilt at {vel_y}"
            );
        }
        eprintln!("worst: {worst} ulp");
    }

    #[test]
    fn sixty_hertz_frames_round_trip_and_twenty_hertz_frames_keep_their_bytes() {
        let plain = FrameRecord {
            client_tick: 1_500,
            partial: 0.123_456_79,
            yaw: -45.5,
            pitch: 12.25,
            zoom: 1.0,
            flags: FrameRecord::FLAG_HUD_HIDDEN,
            glint_step_ms: 7,
            vignette: None,
            sub: None,
        };
        // The layout a 20 Hz frame always had.
        let mut expected = vec![1, 0xDC, 0x0B];
        for value in [plain.partial, plain.yaw, plain.pitch] {
            expected.extend_from_slice(&value.to_le_bytes());
        }
        expected.extend_from_slice(&[FrameRecord::FLAG_HUD_HIDDEN, 7]);
        assert_eq!(plain.encode(), expected);
        for (last, sub_partial) in [(0, 0.0), (1, 0.5), (2, 0.999_999_9), (2, 0.25)] {
            let frame = FrameRecord {
                partial: world_partial(last, sub_partial),
                sub: Some((last, sub_partial)),
                ..plain
            };
            let bytes = frame.encode();
            assert_eq!(
                bytes.len(),
                expected.len(),
                "the world's partial is not stored"
            );
            let decoded = FrameRecord::decode(&bytes).expect("decodes");
            assert_eq!(decoded.partial.to_bits(), frame.partial.to_bits());
            assert_eq!(decoded.sub, frame.sub);
            assert_eq!(decoded.flags, FrameRecord::FLAG_HUD_HIDDEN);
        }
        // A world partial that does not follow from the sub-tick's is kept as it was.
        let odd = FrameRecord {
            partial: 0.7,
            sub: Some((0, 0.1)),
            vignette: Some(0.5),
            ..plain
        };
        let bytes = odd.encode();
        let decoded = FrameRecord::decode(&bytes).expect("decodes");
        assert_eq!(decoded.partial.to_bits(), 0.7f32.to_bits());
        assert_eq!(decoded.sub, Some((0, 0.1)));
        assert_eq!(decoded.vignette, Some(0.5));
        assert_eq!(FrameRecord::decode(&bytes[..bytes.len() - 1]), None);
    }
}
