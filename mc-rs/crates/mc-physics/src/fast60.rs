//! The local player at 60 sub-ticks per second ([`TickRate::Fast60`]).
//!
//! One call of [`crate::tick_player`] on a state whose [`PhysicsState::tick_rate`] is
//! [`TickRate::Fast60`] advances the player by one sub-tick, a third of a vanilla tick. The
//! vanilla body in [`crate::player`] branches here once, at its top, and is otherwise untouched.
//!
//! # Units
//!
//! Velocities keep vanilla's units, blocks per 20 Hz tick, in both modes. A knockback packet
//! goes into [`PhysicsState::vel`] unchanged, and a sub-tick moves the player by about a third of
//! the velocity. Counters run in sub-ticks: every vanilla duration is three times as long
//! ([`TickRate::ticks`]), so it lasts the same real time.
//!
//! # The sub-step
//!
//! One axis of a vanilla tick with drag `d` is the affine recurrence
//!
//! ```text
//! p' = p + v + a          a: the acceleration added before the move (moveFlying, a jump in water)
//! v' = d (v + a) + b      b: the constant added after the drag (gravity: b = -0.08 * 0.98)
//! ```
//!
//! On `(p, v, 1)` that is the matrix `M = [[1, 1, a], [0, d, d a + b], [0, 0, 1]]`. The sub-step
//! is its cube root `S` of the same shape, `S³ = M`. With `e = d^(1/3)` the solution is unique:
//!
//! ```text
//! w     = u + gain·a                          the velocity the sweep moves with
//! delta = carry·w + lead·a + pull·b           the displacement the sweep is asked for
//! u'    = drag·w_post + carry·b               w_post: w after the sweep's collision response
//!
//! drag = e    carry = 1 / (1 + e + e²)    gain = carry·e²
//! lead = carry²(1 + 2e) / 3               pull = -carry²(2 + e) / 3
//! ```
//!
//! (`S = [[1, carry, β], [0, e, γ], [0, 0, 1]]` with `γ = carry (d a + b)` from the velocity row
//! and `3β + carry·γ (2 + e) = a` from the position row; `lead` and `pull` are `β`'s parts.)
//!
//! Three sub-steps are one vanilla tick to rounding, so free flight, top speeds, stopping,
//! jump arcs and knockback arcs match vanilla at every tick boundary, and the sub-ticks in
//! between lie on the same curve. A blocked axis zeroes `w_post` exactly where vanilla zeroes the
//! motion. The test `three_sub_steps_are_one_tick` checks the composition on random maps.
//!
//! The constants were generated with 80-digit arithmetic and are correctly rounded `f64`s;
//! `table_matches_newton` checks every entry against the deterministic Newton cube root
//! ([`cbrt`]) that also serves drags outside the table (Depth Strider water). Nothing calls
//! `powf` or the platform's `cbrt` at run time.
//!
//! # Regimes the cube root cannot cover
//!
//! - **The ground regime lasts a full tick.** In vanilla the tick in which you jump, are knocked
//!   up, or walk off an edge keeps the ground's friction and acceleration for the whole tick:
//!   `onGround` is read once, before the move. A sub-step that starts on the ground opens a
//!   window of [`GROUND_WINDOW`] sub-steps in the ground regime, airborne or not, latching the
//!   block's slipperiness. Without it a sprint jump would carry 18.9% more speed than vanilla's
//!   1.0%, and ground knockback would fly about 18% further.
//! - **Landing** ([`Landing`]). A sub-tick can land a third of a tick earlier than vanilla could,
//!   so a held jump would repeat sooner. [`Landing::TickAligned`] waits for the tick boundary
//!   counted from the take-off before the ground regime and the next jump; [`Landing::Free`]
//!   does not.
//! - **Knockback starts a tick**, as a jump does. Vanilla assigns the server's motion between two
//!   ticks, so a whole tick begins with it: a player who has landed keeps the ground's friction
//!   for that tick, and the landing after the arc falls on vanilla's tick. The landing itself
//!   counts from the last sub-tick of its tick on. See [`start_tick`].
//! - **The sink over an unloaded column** is not kept: the height is held until the column
//!   arrives. A third of vanilla's sink per sub-tick is less than the 1/16 of a block the server
//!   lets a box overlap a block, so the server would accept points inside a block the client
//!   cannot see yet and set the player back to them (see `travel`).
//! - **A block that comes back** (its break was refused) or a set-back can leave the box inside a
//!   block by that same 1/16, where vanilla's tick would have been refused at once and set back
//!   beside or on top of it. [`leave_overlap`] takes the box out again.
//! - **Values assigned every tick** (a cobweb's zeroed motion, a ladder's climb, the clamps on a
//!   ladder, the jump out of a liquid at its edge) are not a drag at all. A web uses the `d = 0`
//!   cube root ([`PINNED`]), which moves the remaining motion first and then a third of the
//!   assigned value per sub-step. The other pins move a third of the assigned per-tick value per
//!   sub-step and keep vanilla's end-of-tick value.
//! - **Multipliers applied inside the move** (soul sand's `0.4` for every soul sand block the
//!   box ends in, slime's walking damping) are folded into the tick's horizontal drag,
//!   `d = f4 · m`, so the sub-steps stay exact. Vanilla counts soul sand where the tick's move
//!   ends; the count is guessed when the tick starts and put right when it ends.
//! - **Slime** reflects the motion of the whole landing tick, and the bounce leaves when that
//!   tick ends. A sub-tick that lands on slime holds the player at its surface for the rest of
//!   the tick ([`SlimeHold`]) and hands over vanilla's motion, so the arc after it is vanilla's.
//!   Walking on slime alternates, as in vanilla, between a tick that rests on the surface (the
//!   ground regime, undamped) and one that presses into it (the air regime, damped).
//! - The vanilla velocity cut-off (`|motion| < 0.005` becomes 0) runs at the start of every
//!   third sub-tick, counted from the last take-off, landing or knockback
//!   ([`PhysicsState::tick_phase`]).

use mc_data::{block_info, block_props, BlockState};
use mc_math::{cos, floor_f64, sin, sqrt_f, Aabb, BlockPos, DVec3};
use mc_world::World;

use crate::collision::{collision_boxes_in, CollisionBorder, EntityCollisionCandidate};
use crate::fluid;
use crate::movement::{move_entity_full_with_context, xz_reach_sq, y_sweep};
use crate::player::{
    ground_slipperiness, is_on_ladder, jump, push_out_of_blocks_all, BASE_SLIPPERINESS, DRAG_Y,
    GRAVITY, GROUND_ACCEL_NUMERATOR, JUMP_COOLDOWN, PI_F, SPRINT_FORWARD_THRESHOLD,
};
use crate::rate::TickRate;
use crate::state::{MoveInput, PhysicsState};

/// Sub-ticks the ground regime lasts after a sub-tick that starts on the ground: one vanilla
/// tick.
pub const GROUND_WINDOW: u8 = 3;

/// How a landing hands the player back to the ground regime in the 60 TPS mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Landing {
    /// The ground regime, and with it the next jump, starts at the first tick boundary after the
    /// landing, counted in whole ticks from the take-off. A held jump repeats exactly as often as
    /// in vanilla (every 12 ticks on flat ground); the landing itself is still shown on the
    /// sub-tick it happens.
    #[default]
    TickAligned,
    /// The ground regime starts on the sub-tick after the landing. Jumps repeat up to two
    /// sub-ticks sooner than vanilla's, about 6% more jumps per minute when holding jump.
    Free,
}

/// The player held at a slime block's surface until the tick ends.
///
/// Vanilla moves a tick in one sweep: a landing on slime reflects the motion of the whole tick,
/// and the bounce leaves when the next tick starts. In the 60 TPS mode the vertical motion stays
/// at the surface from the sub-tick that reaches it to the end of its tick, which then hands over
/// vanilla's motion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlimeHold {
    /// The vertical motion at the end of the tick's move: the reflected motion of a landing, or
    /// `0` for a tick that rests on the surface. The tick's gravity follows.
    pub motion: f64,
    /// Whether the tick pressed into the surface, so that it ends on the ground.
    pub landed: bool,
}

/// The constants of one axis's sub-step for a vanilla drag `d`; see the module documentation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubStep {
    /// `e = d^(1/3)`: how much of the velocity survives a sub-step.
    pub drag: f64,
    /// `1 / (1 + e + e²)`: the share of the velocity one sub-step moves.
    pub carry: f64,
    /// `carry·e²`: the share of a tick's acceleration one sub-step adds to the velocity.
    pub gain: f64,
    /// `carry²(1 + 2e) / 3`: the acceleration's direct share of the displacement.
    pub lead: f64,
    /// `-carry²(2 + e) / 3`: the after-drag constant's share of the displacement.
    pub pull: f64,
}

impl SubStep {
    /// The constants for drag `d`: from the table when `d` is one of vanilla's drags (compared
    /// bit for bit), otherwise from [`SubStep::compute`].
    #[must_use]
    pub fn for_drag(d: f64) -> Self {
        let bits = d.to_bits();
        TABLE
            .iter()
            .find(|(drag, _)| drag.to_bits() == bits)
            .map_or_else(|| Self::compute(d), |(_, step)| *step)
    }

    /// The constants for any drag `d` in `[0, 1]`, from the Newton cube root.
    #[must_use]
    pub fn compute(d: f64) -> Self {
        let e = cbrt(d);
        let carry = 1.0 / (1.0 + e + e * e);
        Self {
            drag: e,
            carry,
            gain: carry * e * e,
            lead: carry * carry * (1.0 + 2.0 * e) / 3.0,
            pull: -carry * carry * (2.0 + e) / 3.0,
        }
    }

    /// The velocity the sweep moves with: `u + gain·a`.
    #[inline]
    #[must_use]
    pub fn accelerate(&self, u: f64, a: f64) -> f64 {
        u + self.gain * a
    }

    /// The displacement the sweep is asked for: `carry·w + lead·a + pull·b`.
    #[inline]
    #[must_use]
    pub fn displacement(&self, w: f64, a: f64, b: f64) -> f64 {
        self.carry * w + self.lead * a + self.pull * b
    }

    /// The velocity after the sub-step: `drag·w_post + carry·b`.
    #[inline]
    #[must_use]
    pub fn settle(&self, w_post: f64, b: f64) -> f64 {
        self.drag * w_post + self.carry * b
    }
}

/// Ground of every ordinary block: `0.6F * 0.91F` widened, `d = 0.546000063419342`.
pub const GROUND_DEFAULT: SubStep = SubStep {
    drag: 0.817_330_234_201_330_7,
    carry: 0.402_356_368_537_104_7,
    gain: 0.268_785_606_534_066_6,
    lead: 0.142_175_629_550_554_27,
    pull: -0.152_033_138_426_460_35,
};

/// Ground of a slime block: `0.8F * 0.91F` widened, `d = 0.7280000448226929`.
pub const GROUND_SLIME: SubStep = SubStep {
    drag: 0.899_588_307_517_522_8,
    carry: 0.369_160_694_960_491_1,
    gain: 0.298_746_660_258_008_17,
    lead: 0.127_156_907_260_441_8,
    pull: -0.131_718_262_982_077_28,
};

/// Ground of ice and packed ice: `0.98F * 0.91F` widened, `d = 0.891800045967102`.
pub const GROUND_ICE: SubStep = SubStep {
    drag: 0.962_548_223_489_818_6,
    carry: 0.346_134_865_258_762_2,
    gain: 0.320_693_635_098_528_55,
    lead: 0.116_817_963_073_826_43,
    pull: -0.118_313_654_010_763_94,
};

/// Air, horizontally: `0.91F` widened, `d = 0.9100000262260437`.
pub const AIR: SubStep = SubStep {
    drag: 0.969_052_117_652_655_2,
    carry: 0.343_865_459_617_504_64,
    gain: 0.322_910_988_552_548_9,
    lead: 0.115_803_864_642_907_18,
    pull: -0.117_023_659_480_432_45,
};

/// Falling: `motionY *= 0.9800000190734863D`, with `b = -0.08 * 0.98` ([`GRAVITY_AFTER_DRAG`]).
pub const VERTICAL: SubStep = SubStep {
    drag: 0.993_288_394_823_306_9,
    carry: 0.335_580_578_869_234_7,
    gain: 0.331_091_126_611_866_96,
    lead: 0.112_110_442_990_168,
    pull: -0.112_362_383_952_189_32,
};

/// Creative flight, vertically: `motionY = d3 * 0.6D` replaces the move's own result.
pub const FLIGHT_VERTICAL: SubStep = SubStep {
    drag: 0.843_432_665_301_749_2,
    carry: 0.391_418_336_745_626_87,
    gain: 0.278_446_652_245_031_4,
    lead: 0.137_216_702_720_754_84,
    pull: -0.145_212_508_530_733_9,
};

/// Water on both axes (without Depth Strider): `0.8F` widened, `d = 0.800000011920929`, with
/// `b = -0.02` vertically.
pub const WATER: SubStep = SubStep {
    drag: 0.928_317_771_333_56,
    carry: 0.358_411_164_695_170_26,
    gain: 0.308_869_381_673_943_8,
    lead: 0.122_319_765_587_773_83,
    pull: -0.125_389_164_282_961_15,
};

/// Lava on both axes: `motion *= 0.5D`, with `b = -0.02` vertically.
pub const LAVA: SubStep = SubStep {
    drag: 0.793_700_525_984_099_8,
    carry: 0.412_598_948_031_800_5,
    gain: 0.259_921_049_894_873_2,
    lead: 0.146_824_566_876_920_33,
    pull: -0.158_531_229_396_934_37,
};

/// `d = 0`: a velocity assigned every tick. The first sub-step moves the motion the tick started
/// with, and each sub-step after it a third of the assigned value.
pub const PINNED: SubStep = SubStep {
    drag: 0.0,
    carry: 1.0,
    gain: 0.0,
    lead: 1.0 / 3.0,
    pull: -2.0 / 3.0,
};

/// Every vanilla drag with its constants, looked up by [`SubStep::for_drag`].
const TABLE: [(f64, SubStep); 9] = [
    (0.546_000_063_419_342, GROUND_DEFAULT),
    (0.728_000_044_822_692_9, GROUND_SLIME),
    (0.891_800_045_967_102, GROUND_ICE),
    (0.910_000_026_226_043_7, AIR),
    (DRAG_Y, VERTICAL),
    (0.6, FLIGHT_VERTICAL),
    (0.800_000_011_920_929, WATER),
    (0.5, LAVA),
    (0.0, PINNED),
];

/// Gravity's constant after the drag: vanilla's `(motionY - 0.08) * 0.98` is
/// `0.98 * motionY + GRAVITY_AFTER_DRAG`.
pub const GRAVITY_AFTER_DRAG: f64 = -(GRAVITY * DRAG_Y);

/// A liquid's vertical constant after the drag. java: `motionY -= 0.02D` after the drag.
pub const LIQUID_SINK: f64 = -0.02;

/// `0.04F` widened: holding jump in water or lava. java: `motionY += 0.03999999910593033D`.
const LIQUID_SWIM_UP: f64 = 0.039_999_999_105_930_33;

/// `1 - (1 - 0.4F)^(1/3)` in `f32`: the camera's horizontal sway chases its target `0.4` of the
/// way per tick, so this much per sub-tick.
pub const CAMERA_YAW_CHASE: f32 = 0.156_567_34;

/// `1 - (1 - 0.8F)^(1/3)` in `f32`: the camera's vertical sway (`0.8` per tick).
pub const CAMERA_PITCH_CHASE: f32 = 0.415_196_48;

/// `1 - (1 - 0.4F)^(1/3)` in `f32`: the walk animation's weight (`limbSwingAmount`, `0.4` per
/// tick).
pub const LIMB_CHASE: f32 = 0.156_567_34;

/// `1 - (1 - 0.5)^(1/3)` in `f64`: `renderArmYaw`/`renderArmPitch` (`0.5` per tick, a double
/// expression in vanilla).
pub const RENDER_ARM_CHASE: f64 = 0.206_299_474_015_900_26;

/// `1 - (1 - 0.5F)^(1/3)` in `f32`: the hand FOV modifier (`fovModifierHand`) closes half the
/// distance to its target per tick.
pub const FOV_CHASE: f32 = 0.206_299_47;

/// `0.5F^(1/3)` in `f32`: lava halves `fallDistance` every tick.
pub const LAVA_FALL_DECAY: f32 = 0.793_700_5;

/// Cube root by Newton's method, for `d` in `[0, 1]` (and any finite `d >= 0`).
///
/// It uses IEEE `+ - * /` only, so it gives the same bits on every platform, which `f64::cbrt`
/// (the platform's maths library) does not promise.
#[must_use]
pub fn cbrt(d: f64) -> f64 {
    if d.is_nan() || d <= 0.0 {
        return 0.0;
    }
    // Start above the root and descend: Newton's iteration on x³ - d is monotone from above,
    // so the first step that does not decrease x has converged.
    let mut x = if d > 1.0 { d } else { 1.0 };
    for _ in 0..200 {
        let next = (2.0 * x + d / (x * x)) / 3.0;
        if next >= x {
            break;
        }
        x = next;
    }
    x
}

/// java: `Entity.moveFlying`'s two products, returned instead of added. Every step is `f32`, as
/// in [`crate::player::move_flying`]; only the products are widened.
#[must_use]
pub fn move_flying_accel(yaw: f32, strafe: f32, forward: f32, friction: f32) -> (f64, f64) {
    let mut strafe = strafe;
    let mut forward = forward;
    let mut f = strafe * strafe + forward * forward;
    if f >= 1.0e-4 {
        f = sqrt_f(f);
        if f < 1.0 {
            f = 1.0;
        }
        f = friction / f;
        strafe *= f;
        forward *= f;
        let f1 = sin(yaw * PI_F / 180.0);
        let f2 = cos(yaw * PI_F / 180.0);
        (
            f64::from(strafe * f2 - forward * f1),
            f64::from(forward * f2 + strafe * f1),
        )
    } else {
        (0.0, 0.0)
    }
}

/// One sub-tick of the local player: the 60 TPS counterpart of the vanilla tick body.
///
/// The order of every step is vanilla's; what differs is marked.
pub(crate) fn tick_player(
    w: &World,
    s: &mut PhysicsState,
    input: &MoveInput,
    entity_collisions: &[EntityCollisionCandidate],
    border: Option<CollisionBorder>,
    outside_border: &mut bool,
    view_is_local: bool,
) {
    let rate = TickRate::Fast60;
    s.riding = false;

    s.no_clip = s.spectator;
    if s.spectator {
        s.on_ground = false;
    }

    s.predicted_fall_damage = None;
    s.ground_contact = None;
    s.step_sound = None;
    s.swim_sound_volume = None;
    s.water_entry = None;
    s.touched_cactus = false;
    s.in_portal = false;
    s.view_y_step = false;
    if s.portal_cooldown > 0 {
        s.portal_cooldown -= 1;
    }

    s.yaw = input.yaw;
    s.pitch = input.pitch;
    s.sneaking = input.sneak;

    s.prev_distance_walked_modified = s.distance_walked_modified;
    s.prev_pos = s.pos;
    // The current's push is an acceleration once per tick, like moveFlying's: take it out of the
    // velocity and give the sub-step its share below.
    let before_current = s.vel;
    fluid::handle_water_movement(w, s);
    let current = s.vel - before_current;
    s.vel = before_current;
    if fluid::is_in_lava(w, s) {
        s.fall_distance *= LAVA_FALL_DECAY;
    }
    s.first_update = false;

    if s.sprinting_ticks_left > 0 {
        s.sprinting_ticks_left -= 1;
        if s.sprinting_ticks_left == 0 {
            s.set_sprinting(false);
        }
    }
    if s.sprint_toggle_timer > 0 {
        s.sprint_toggle_timer -= 1;
    }

    let prev_jump = s.prev_jump;
    let prev_sneak = s.prev_sneak;
    let was_forward_full = s.prev_move_forward >= SPRINT_FORWARD_THRESHOLD;
    let move_forward = input.move_forward();
    let move_strafe = input.move_strafe();
    s.prev_move_forward = move_forward;
    s.prev_sneak = input.sneak;
    s.prev_jump = input.jump;
    if view_is_local {
        s.move_strafing = move_strafe;
        s.move_forward = move_forward;
        s.jumping = input.jump;
    }
    if view_is_local && !s.movement_blocked {
        chase_render_arm(s);
    }

    if input.using_item {
        s.sprint_toggle_timer = 0;
    }

    push_out_of_blocks_all(w, s);

    let has_food = s.food_level as f32 > 6.0 || s.allow_flying;
    let may_start_sprinting = !input.using_item && !s.blindness;
    if s.on_ground
        && !prev_sneak
        && !was_forward_full
        && move_forward >= SPRINT_FORWARD_THRESHOLD
        && !s.sprinting
        && has_food
        && may_start_sprinting
    {
        if s.sprint_toggle_timer <= 0 && !input.sprint {
            // The double-tap window: 7 ticks.
            s.sprint_toggle_timer = rate.ticks(7);
        } else {
            s.set_sprinting(true);
        }
    }
    if !s.sprinting
        && move_forward >= SPRINT_FORWARD_THRESHOLD
        && has_food
        && may_start_sprinting
        && input.sprint
    {
        s.set_sprinting(true);
    }
    // java: the sprint stops on the last tick's collision, `isCollidedHorizontally` after a whole
    // tick's move; a sub-tick stopped by a face mid-tick does not stop it.
    if s.sprinting
        && (move_forward < SPRINT_FORWARD_THRESHOLD || s.tick_collided_horizontally || !has_food)
    {
        s.set_sprinting(false);
    }

    if s.allow_flying {
        if s.spectator_mode {
            s.flying = true;
        } else if !prev_jump && input.jump {
            if s.fly_toggle_timer == 0 {
                // The double-tap-jump window: 7 ticks.
                s.fly_toggle_timer = rate.ticks(7);
            } else {
                s.flying = !s.flying;
                s.fly_toggle_timer = 0;
            }
        }
    }

    // Flight thrust is added once per tick before the move: an acceleration.
    let mut accel_y = 0.0;
    if s.flying && view_is_local {
        if input.sneak {
            accel_y -= f64::from(s.fly_speed * 3.0);
        }
        if input.jump {
            accel_y += f64::from(s.fly_speed * 3.0);
        }
    }

    if s.fly_toggle_timer > 0 {
        s.fly_toggle_timer -= 1;
    }
    if s.jump_ticks > 0 {
        s.jump_ticks -= 1;
    }

    // The ground regime: open (or keep open) a tick-long window on a sub-tick that starts on the
    // ground. After a landing, `TickAligned` opens it only on a tick boundary, and after a
    // landing on slime both rules wait for the tick to end.
    let ground_ok = s.on_ground
        && (s.ground_window > 0
            || (s.slime_hold.is_none() && (s.landing == Landing::Free || s.tick_phase == 0)));
    if ground_ok {
        if s.ground_window == 0 {
            s.tick_phase = 0;
        }
        s.ground_window = GROUND_WINDOW;
        s.ground_window_slipperiness = ground_slipperiness(w, s);
    }

    // Vanilla's cut-off runs at the start of every tick; here at the start of every third
    // sub-tick, where the sub-step velocity equals vanilla's.
    if s.tick_phase == 0 {
        if s.vel.x.abs() < 0.005 {
            s.vel.x = 0.0;
        }
        if s.vel.y.abs() < 0.005 {
            s.vel.y = 0.0;
        }
        if s.vel.z.abs() < 0.005 {
            s.vel.z = 0.0;
        }
    }

    let (move_strafe, move_forward, jumping) = if s.movement_blocked {
        s.move_strafing = 0.0;
        s.move_forward = 0.0;
        s.jumping = false;
        (0.0f32, 0.0f32, false)
    } else {
        (s.move_strafing, s.move_forward, s.jumping)
    };

    if jumping {
        if s.in_water || fluid::is_in_lava(w, s) {
            // Swimming up is added once per tick before the move: an acceleration.
            accel_y += LIQUID_SWIM_UP;
        } else if s.on_ground && s.jump_ticks == 0 && ground_ok {
            jump(s);
            s.jump_ticks = rate.ticks(JUMP_COOLDOWN);
            // The take-off starts a tick: the arc's tick boundaries are vanilla's.
            s.tick_phase = 0;
            s.pinned_y = false;
        }
    } else {
        s.jump_ticks = 0;
    }

    s.move_strafing = move_strafe * 0.98;
    s.move_forward = move_forward * 0.98;
    travel(
        w,
        s,
        s.move_strafing,
        s.move_forward,
        DVec3::new(0.0, accel_y, 0.0) + current,
        entity_collisions,
        border,
        outside_border,
    );

    if u32::from(s.tick_phase) + 1 >= rate.sub_ticks() {
        // java: `jumpMovementFactor` is assigned after the tick's move, for the next tick's: the
        // air control of a whole tick is the sprint of the tick before.
        s.jump_movement_factor = s.recomputed_jump_movement_factor();
        s.tick_collided_horizontally = s.collided_horizontally;
    }

    update_camera_sway(s);

    if s.on_ground && s.flying && !s.spectator_mode {
        s.flying = false;
    }

    if s.ground_window > 0 {
        s.ground_window -= 1;
    }
    s.tick_phase = (s.tick_phase + 1) % 3;
}

/// The sweep with the sub-step's velocity in `s.vel`, so that vanilla's collision response
/// (zeroing a blocked axis, a slime's bounce, a web's stop) acts on it. Returns that velocity
/// after the move.
///
/// A box that ends higher than the move asked (or higher at all, for a move that was not up)
/// stepped up: a collision only shortens a move. That marks the sub-tick for drawing
/// ([`PhysicsState::view_y_step`]).
fn sweep(
    w: &World,
    s: &mut PhysicsState,
    velocity: DVec3,
    delta: DVec3,
    entity_collisions: &[EntityCollisionCandidate],
    border: Option<CollisionBorder>,
    outside_border: &mut bool,
) -> DVec3 {
    s.vel = velocity;
    s.soul_sand_seen = 0;
    let start_y = s.aabb().min.y;
    move_entity_full_with_context(w, s, delta, entity_collisions, border, outside_border);
    if s.aabb().min.y - start_y > delta.y.max(0.0) + STEP_SEEN {
        s.view_y_step = true;
    }
    s.vel
}

/// How much higher than asked a sweep must leave the box to count as a step-up: far above a
/// box's rounding, far below the smallest step a block's shape makes (a carpet's 1/16).
const STEP_SEEN: f64 = 1e-6;

/// The step-up gate and height for one sub-step's move, and how far below the box its retry
/// starts.
///
/// java: `Entity.moveEntity` reads its step-up gate, `onGround || d4 != y && d4 < 0.0D`, once for
/// the tick's whole move, and its step-up retry starts from the box where the tick started:
/// lifted at most `stepHeight`, moved, and dropped back as far. A sub-step may step up while the
/// tick's gate is open ([`PhysicsState::step_gate_y`]) or its own is, and the retry of a box
/// that has risen since the tick started (a jump) starts that much lower, where the tick did.
pub(crate) fn step_gate(s: &PhysicsState, box_min_y: f64) -> (bool, f64, f64) {
    let height = f64::from(s.step_height);
    match s.step_gate_y {
        Some(start) if box_min_y > start => (true, height, box_min_y - start),
        Some(_) => (true, height, 0.0),
        None => (s.on_ground, height, 0.0),
    }
}

/// At a tick's first sub-tick, runs vanilla's Y sweep for the tick's whole vertical move, `dy`,
/// from the box where the tick starts. A fall it stops is the tick's floor
/// ([`PhysicsState::tick_floor_y`]); the tick's step-up gate is open when the tick is in the
/// ground regime (`onGround` at its start) or that sweep stopped a fall (`d4 != y && d4 < 0.0D`);
/// and a tick that `may_take_y_first` keeps where its Y would end
/// ([`PhysicsState::tick_end_y`]) and the motion vanilla would end it with.
#[allow(clippy::too_many_arguments)]
fn open_tick(
    w: &World,
    s: &mut PhysicsState,
    ground: bool,
    dy: f64,
    may_take_y_first: bool,
    entity_collisions: &[EntityCollisionCandidate],
    border: Option<CollisionBorder>,
    outside_border: bool,
) {
    if s.tick_phase != 0 {
        return;
    }
    let start = s.aabb().min.y;
    let y = y_sweep(w, s, dy, entity_collisions, border, outside_border);
    let floor = (dy < 0.0 && y != dy).then_some(start + y);
    s.step_gate_y = (ground || floor.is_some()).then_some(start);
    s.tick_floor_y = floor;
    s.tick_end_y = may_take_y_first.then_some(start + dy);
    let mut motion = if y != dy { 0.0 } else { dy };
    motion -= GRAVITY;
    motion *= DRAG_Y;
    s.tick_end_motion = motion;
}

/// Whether this sub-step should take its tick's whole remaining Y first, as vanilla's tick does
/// before its X and Z: when its X and Z would meet the blocks differently at the height its own
/// Y leaves it than at the height the tick's Y does. Rising past the top of a block, vanilla's
/// tick clears it where a sub-step still below the top would be stopped by its side; falling
/// past it, vanilla's tick is stopped by the side where a sub-step still above would pass over.
/// Returns the Y move to request instead.
fn tick_y_first(
    w: &World,
    s: &PhysicsState,
    delta: DVec3,
    entity_collisions: &[EntityCollisionCandidate],
    border: Option<CollisionBorder>,
    outside_border: bool,
) -> Option<f64> {
    let end_y = s.tick_end_y?;
    if s.y_hold.is_some()
        || u32::from(s.tick_phase) + 1 >= TickRate::Fast60.sub_ticks()
        || delta.x == 0.0 && delta.z == 0.0
    {
        return None;
    }
    let box_y = s.aabb().min.y;
    let dy = end_y - box_y;
    if dy == delta.y || dy <= 0.0 && delta.y <= 0.0 && s.tick_floor_y == Some(box_y) {
        // The same move, or two falls the tick's floor stops where the box already is.
        return None;
    }
    let own = xz_reach_sq(w, s, delta, entity_collisions, border, outside_border);
    let tick = xz_reach_sq(
        w,
        s,
        DVec3::new(delta.x, dy, delta.z),
        entity_collisions,
        border,
        outside_border,
    );
    (own != tick).then_some(dy)
}

/// Whether the client has the column the player is in. Vanilla's test
/// ([`crate::player::column_is_loaded`]) truncates toward zero, so between -1 and 0 it reads the
/// column next door.
fn own_column_is_loaded(w: &World, pos: DVec3) -> bool {
    w.is_chunk_loaded(BlockPos::new(floor_f64(pos.x), 0, floor_f64(pos.z)).chunk_pos())
}

/// Starts a tick with the motion the server has just assigned, ending what the tick before it
/// still held back.
///
/// Counting on in the old tick would delay the ground regime of a player hit between a landing
/// and the end of that tick: the hit would take them off the ground without its friction, half as
/// far again. Two hits of a combo are 10 ticks apart, about as long as the arc of one, so that
/// moment comes up often.
///
/// Vanilla's player is in the air until the tick of the landing runs, on average in the middle of
/// what is left of the tick here. So a hit in the first of two sub-ticks left still meets a player
/// in the air, and a hit in the last one a player on the ground.
pub(crate) fn start_tick(s: &mut PhysicsState) {
    if s.landing == Landing::TickAligned && s.ground_window == 0 && s.tick_phase == 1 {
        s.on_ground = false;
    }
    s.tick_phase = 0;
    s.y_hold = None;
    s.slime_hold = None;
    s.slime_damping = None;
}

/// How far the server lets a box reach into a block. java: `NetHandlerPlayServer.processPlayer`
/// shrinks the box by `0.0625F` on every side before it looks for blocks in the way.
const SERVER_OVERLAP: f64 = 0.0625;

/// Takes a box that reaches into blocks by no more than [`SERVER_OVERLAP`] out of them, and
/// returns whether it did. Up onto a block's top where that is near enough, the shortest way out
/// otherwise. A box that is deeper inside, or that has no room there, stays where it is.
///
/// The server refuses a move into a block and sets the player back to where the packet before it
/// put them. The first tick of a fall is 0.078 blocks, so vanilla's first packet inside a block is
/// refused and the set-back is the top of it. The sub-ticks of that fall are 0.018, 0.026 and
/// 0.035: the server accepts two of them, and sets the player back to a point 0.044 below the top.
/// A box that overlaps a block isn't stopped by it, so the player falls into it again, never on
/// the ground, and the set-backs don't end. Walking into a block is the same, sideways.
///
/// It only gives up ground the server already granted, so it is a move of at most 1/16 out of a
/// block, which the server accepts from any client.
pub(crate) fn leave_overlap(w: &World, s: &mut PhysicsState) -> bool {
    if s.no_clip || s.riding {
        return false;
    }
    let mut bb = s.aabb();
    let mut boxes = Vec::new();
    // At most one way out per axis.
    for ways_out in 0..=3 {
        boxes.clear();
        collision_boxes_in(w, &bb, &mut boxes);
        if boxes.is_empty() {
            if ways_out == 0 {
                return false;
            }
            // Ends the plan of the tick in progress, as every placement does.
            s.set_position(s.pos);
            s.set_from_aabb(&bb);
            return true;
        }
        match way_out(&bb, &boxes) {
            Some(out) => bb = out,
            None => return false,
        }
    }
    false
}

/// `bb` moved out of one of the `boxes` it overlaps, its side exactly on the block's: onto the
/// highest top within [`SERVER_OVERLAP`], otherwise the shortest way within it.
fn way_out(bb: &Aabb, boxes: &[Aabb]) -> Option<Aabb> {
    let near = |distance: f64| distance <= SERVER_OVERLAP + 1e-9;
    let top = boxes
        .iter()
        .map(|b| b.max.y)
        .filter(|top| near(top - bb.min.y))
        .fold(f64::NEG_INFINITY, f64::max);
    let mut out = *bb;
    if top.is_finite() {
        out.min.y = top;
        out.max.y = top + (bb.max.y - bb.min.y);
        return Some(out);
    }
    let b = boxes.first()?;
    let ways = [
        bb.max.x - b.min.x,
        b.max.x - bb.min.x,
        bb.max.z - b.min.z,
        b.max.z - bb.min.z,
        bb.max.y - b.min.y,
    ];
    let shortest = (0..ways.len()).min_by(|&i, &j| ways[i].total_cmp(&ways[j]))?;
    if !near(ways[shortest]) {
        return None;
    }
    match shortest {
        0 => (out.min.x, out.max.x) = (b.min.x - (bb.max.x - bb.min.x), b.min.x),
        1 => (out.min.x, out.max.x) = (b.max.x, b.max.x + (bb.max.x - bb.min.x)),
        2 => (out.min.z, out.max.z) = (b.min.z - (bb.max.z - bb.min.z), b.min.z),
        3 => (out.min.z, out.max.z) = (b.max.z, b.max.z + (bb.max.z - bb.min.z)),
        _ => (out.min.y, out.max.y) = (b.min.y - (bb.max.y - bb.min.y), b.min.y),
    }
    Some(out)
}

/// The vertical velocity and displacement of a sub-step whose vertical motion was assigned for
/// the whole tick: a third of it.
fn pinned_third(u: f64, a: f64) -> (f64, f64) {
    let w = u + a;
    (w, w / 3.0)
}

/// java: `EntityPlayer.moveEntityWithHeading` + `EntityLivingBase.moveEntityWithHeading`, one
/// sub-step. `accel` is this tick's acceleration besides moveFlying's (flight thrust, swimming
/// up, a current).
#[allow(clippy::too_many_arguments)]
fn travel(
    w: &World,
    s: &mut PhysicsState,
    strafe: f32,
    forward: f32,
    accel: DVec3,
    entity_collisions: &[EntityCollisionCandidate],
    border: Option<CollisionBorder>,
    outside_border: &mut bool,
) {
    let flying = s.flying && !s.riding;
    if !s.in_water || s.flying {
        if !fluid::is_in_lava(w, s) || s.flying {
            // ---- air / ground ---------------------------------------------------------
            let ground = s.ground_window > 0;
            let f4 = if ground {
                s.ground_window_slipperiness
            } else {
                BASE_SLIPPERINESS
            };
            let f = GROUND_ACCEL_NUMERATOR / (f4 * f4 * f4);
            let f5 = if ground {
                s.ai_move_speed() * f
            } else {
                s.effective_jump_movement_factor()
            };
            let (ax, az) = move_flying_accel(s.yaw, strafe, forward, f5);
            let a = DVec3::new(ax, 0.0, az) + accel;

            let web = s.in_web;
            if s.vel.y != s.sub_tick_vel_y {
                // A motion assigned between sub-ticks (knockback): vanilla's next tick works out
                // its move from it, so the plan made at this tick's start no longer holds.
                s.tick_floor_y = None;
                s.tick_end_y = None;
            }
            if s.slime_hold.is_some() && s.vel.y != 0.0 {
                // A motion assigned between sub-ticks (knockback) ends the hold.
                s.slime_hold = None;
                s.slime_damping = None;
            }
            if s.y_hold.is_some() && s.vel.y != 0.0 {
                // So does one assigned during a held tick.
                s.y_hold = None;
            }
            if s.tick_phase == 0 && std::mem::take(&mut s.slime_rest) && !flying && !web {
                rest_on_slime(s, s.vel.y + a.y);
            }
            guess_soul_sand(w, s, a);
            let v = if flying {
                FLIGHT_VERTICAL
            } else if web {
                PINNED
            } else {
                VERTICAL
            };
            let b = if flying { 0.0 } else { GRAVITY_AFTER_DRAG };

            let mut vel_y = v.accelerate(s.vel.y, a.y);
            let mut delta_y = v.displacement(vel_y, a.y, b);
            if s.pinned_y && !flying && !web {
                (vel_y, delta_y) = pinned_third(s.vel.y, a.y);
            }
            if s.slime_hold.is_some() || s.y_hold.is_some() {
                vel_y = 0.0;
                delta_y = 0.0;
            }
            if !flying && !own_column_is_loaded(w, s.pos) {
                // Over a column the client does not have yet the height is held (see below).
                vel_y = 0.0;
                delta_y = 0.0;
            }
            // java: `d3`, the flight wrapper's motionY before the ladder's clamps.
            let flight_y = vel_y;
            let ladder = is_on_ladder(w, s);
            // java: the tick's whole vertical move, `motionY` with this tick's thrust, clamped
            // on a ladder and scaled in a web.
            let mut tick_dy = s.vel.y + a.y;
            if ladder {
                s.fall_distance = 0.0;
                if vel_y < -0.15 {
                    vel_y = -0.15;
                    delta_y = vel_y / 3.0;
                }
                if s.sneaking && vel_y < 0.0 {
                    vel_y = 0.0;
                    delta_y = 0.0;
                }
                if tick_dy < -0.15 {
                    tick_dy = -0.15;
                }
                if s.sneaking && tick_dy < 0.0 {
                    tick_dy = 0.0;
                }
            }
            if web {
                tick_dy *= 0.050_000_000_745_058_06;
            }
            // Ticks whose vertical motion is vanilla's free one: not assigned, pinned or held.
            let may_take_y_first = !flying
                && !s.no_clip
                && !web
                && !ladder
                && !s.pinned_y
                && s.slime_hold.is_none()
                && s.slime_damping.is_none()
                && !(s.on_ground && s.sneaking)
                && own_column_is_loaded(w, s.pos);
            open_tick(
                w,
                s,
                ground,
                tick_dy,
                may_take_y_first,
                entity_collisions,
                border,
                *outside_border,
            );

            // java: soul sand and slime scale the motion inside the move and the drag follows:
            // one drag for the tick, so the sub-steps stay exact.
            let h = if web {
                PINNED
            } else {
                folded(f64::from(f4), s.slime_damping, s.soul_sand_tick)
            };
            let mut vel = DVec3::new(
                h.accelerate(s.vel.x, a.x),
                vel_y,
                h.accelerate(s.vel.z, a.z),
            );
            let mut delta = DVec3::new(
                h.displacement(vel.x, a.x, 0.0),
                delta_y,
                h.displacement(vel.z, a.z, 0.0),
            );
            if ladder {
                // java: the clamps bound the whole tick's motion; a clamped axis moves a third
                // of the bound this sub-tick.
                let f6 = f64::from(0.15f32);
                if vel.x.abs() > f6 {
                    vel.x = mc_math::clamp_f64(vel.x, -f6, f6);
                    delta.x = vel.x / 3.0;
                }
                if vel.z.abs() > f6 {
                    vel.z = mc_math::clamp_f64(vel.z, -f6, f6);
                    delta.z = vel.z / 3.0;
                }
            }

            let y_first = tick_y_first(w, s, delta, entity_collisions, border, *outside_border);
            if let Some(dy) = y_first {
                delta.y = dy;
                // The tick's Y in one sub-tick: drawn over the tick, as vanilla draws it.
                s.view_y_step = true;
            }

            let post = sweep(w, s, vel, delta, entity_collisions, border, outside_border);
            let last_of_tick = u32::from(s.tick_phase) + 1 >= TickRate::Fast60.sub_ticks();

            s.vel.x = h.settle(post.x, 0.0);
            s.vel.z = h.settle(post.z, 0.0);
            settle_soul_sand(s);
            if flying || web || ladder || s.slime_hold.is_some() {
                s.y_hold = None;
            } else if delta.y > 0.0 && s.collided_vertically {
                // java: a rise cut short, by a step-up or a ceiling, ends the tick's whole move
                // there, the motion cancelled by `onLanded` and off the ground (`d4 > 0`); the
                // tick's gravity follows.
                let mut y = 0.0;
                y -= GRAVITY;
                y *= DRAG_Y;
                s.y_hold = Some(y);
            } else if y_first.is_some() && !s.on_ground {
                // java: the tick's Y went first; the rest of the tick moves X and Z there.
                s.y_hold = Some(s.tick_end_motion);
            }
            if let Some(motion) = s.y_hold {
                // Held where the tick's Y ended, off the ground, to the tick's end, which hands
                // over vanilla's motion.
                s.vel.y = 0.0;
                s.on_ground = false;
                s.pinned_y = false;
                if last_of_tick {
                    s.vel.y = motion;
                    s.y_hold = None;
                }
            } else if let Some(hold) = s.slime_hold {
                // java: the tick that reached the slime ends on its surface with the motion it
                // reflected (or kept), less the tick's gravity.
                s.vel.y = 0.0;
                s.on_ground = hold.landed;
                if u32::from(s.tick_phase) + 1 >= TickRate::Fast60.sub_ticks() {
                    let mut y = hold.motion;
                    y -= GRAVITY;
                    y *= DRAG_Y;
                    s.vel.y = y;
                    s.slime_hold = None;
                    s.slime_rest = true;
                }
                s.pinned_y = false;
            } else if flying {
                // java: `motionY = d3 * 0.6D` replaces what the move did, a collision included.
                s.vel.y = FLIGHT_VERTICAL.settle(flight_y, 0.0);
                s.pinned_y = false;
            } else if !own_column_is_loaded(w, s.pos) {
                // Not vanilla: over a column the client does not have yet (the target of a long
                // teleport) vanilla replaces gravity with a fixed sink of 0.098 per tick, and the
                // height is held here instead until the column arrives. The server accepts a box
                // up to 1/16 inside a block the client cannot see; a sub-tick's third of the sink
                // gets accepted there, the server later sets the player back to such a point,
                // and a box that overlaps a block falls through it: set-backs without end.
                s.vel.y = 0.0;
                s.pinned_y = false;
            } else if s.collided_horizontally && is_on_ladder(w, s) {
                // java: `motionY = 0.2D` after the move, then gravity and drag, every tick.
                let mut y = 0.2;
                y -= GRAVITY;
                y *= DRAG_Y;
                s.vel.y = y;
                s.pinned_y = true;
            } else if s.on_ground {
                // java: a move that lands cancels the motion (`onLanded`) and the tick's gravity
                // follows, so on the ground the motion at every tick boundary is vanilla's. A
                // sub-tick's own third of the gravity would leave it a third as large, and a
                // walk off an edge would start its fall that much slower.
                let mut y = 0.0;
                y -= GRAVITY;
                y *= DRAG_Y;
                s.vel.y = y;
                s.pinned_y = false;
            } else {
                s.vel.y = v.settle(post.y, b);
                s.pinned_y = false;
            }
            if s.slime_hold.is_none() {
                // The damping belongs to the tick that presses into the slime.
                s.slime_damping = None;
            }
            s.sub_tick_vel_y = s.vel.y;
        } else {
            // ---- lava -----------------------------------------------------------------
            let d1 = s.pos.y;
            let (ax, az) = move_flying_accel(s.yaw, strafe, forward, 0.02);
            let a = DVec3::new(ax, 0.0, az) + accel;
            liquid_step(
                w,
                s,
                (0.5, LAVA),
                a,
                d1,
                entity_collisions,
                border,
                outside_border,
            );
        }
    } else {
        // ---- water --------------------------------------------------------------------
        let d0 = s.pos.y;
        let mut f1 = 0.8f32;
        let mut f2 = 0.02f32;
        let mut f3 = s.depth_strider;
        if f3 > 3.0 {
            f3 = 3.0;
        }
        if !s.on_ground {
            f3 *= 0.5;
        }
        if f3 > 0.0 {
            f1 += (0.546_000_06 - f1) * f3 / 3.0;
            f2 += (s.ai_move_speed() * 1.0 - f2) * f3 / 3.0;
        }
        let (ax, az) = move_flying_accel(s.yaw, strafe, forward, f2);
        let a = DVec3::new(ax, 0.0, az) + accel;
        liquid_step(
            w,
            s,
            (f64::from(f1), WATER),
            a,
            d0,
            entity_collisions,
            border,
            outside_border,
        );
    }

    // java: `EntityLivingBase.moveEntityWithHeading:1737`, the walk animation. A sub-tick moves
    // a third as far, so the speed scale is 3 * 4 and the phase advances a third as much.
    s.prev_limb_swing_amount = s.limb_swing_amount;
    let d2 = s.pos.x - s.prev_pos.x;
    let d3 = s.pos.z - s.prev_pos.z;
    let mut f7 = mc_math::sqrt_d(d2 * d2 + d3 * d3) * 12.0;
    if f7 > 1.0 {
        f7 = 1.0;
    }
    s.limb_swing_amount += (f7 - s.limb_swing_amount) * LIMB_CHASE;
    s.limb_swing += s.limb_swing_amount / 3.0;
}

/// One sub-step in water or lava: the liquid's horizontal drag `h_drag` and vertical regime `v`
/// with its sink after the drag, and the jump out at the liquid's edge. `y_before` is the height
/// at the start of the sub-tick.
#[allow(clippy::too_many_arguments)]
fn liquid_step(
    w: &World,
    s: &mut PhysicsState,
    (h_drag, v): (f64, SubStep),
    a: DVec3,
    y_before: f64,
    entity_collisions: &[EntityCollisionCandidate],
    border: Option<CollisionBorder>,
    outside_border: &mut bool,
) {
    s.slime_rest = false;
    s.slime_damping = None;
    // In a liquid each sub-step keeps its own step-up gate, and no floor.
    s.step_gate_y = None;
    s.tick_floor_y = None;
    s.tick_end_y = None;
    s.y_hold = None;
    guess_soul_sand(w, s, a);
    let mut vel_y = v.accelerate(s.vel.y, a.y);
    let mut delta_y = v.displacement(vel_y, a.y, LIQUID_SINK);
    if s.pinned_y {
        (vel_y, delta_y) = pinned_third(s.vel.y, a.y);
    }
    let h = folded(h_drag, None, s.soul_sand_tick);
    let vel = DVec3::new(
        h.accelerate(s.vel.x, a.x),
        vel_y,
        h.accelerate(s.vel.z, a.z),
    );
    let delta = DVec3::new(
        h.displacement(vel.x, a.x, 0.0),
        delta_y,
        h.displacement(vel.z, a.z, 0.0),
    );
    let mut post = sweep(w, s, vel, delta, entity_collisions, border, outside_border);
    if s.slime_hold.take().is_some() {
        // In a liquid a landing on slime reflects the sub-tick's motion at once.
        post.y = -vel.y;
    }
    s.vel = DVec3::new(
        h.settle(post.x, 0.0),
        v.settle(post.y, LIQUID_SINK),
        h.settle(post.z, 0.0),
    );
    settle_soul_sand(s);
    s.pinned_y = false;
    if s.collided_horizontally
        && fluid::is_offset_position_in_liquid_with(
            w,
            s,
            DVec3::new(
                s.vel.x,
                s.vel.y + 0.600_000_023_841_857_9 - s.pos.y + y_before,
                s.vel.z,
            ),
            entity_collisions,
            border,
            outside_border,
        )
    {
        // java: `motionY = 0.30000001192092896D`, assigned for the next tick.
        s.vel.y = 0.300_000_011_920_928_96;
        s.pinned_y = true;
    }
}

/// java: `EntityPlayer.onLivingUpdate`'s camera sway, chasing its target a third of a tick's
/// way per sub-tick.
fn update_camera_sway(s: &mut PhysicsState) {
    s.prev_camera_yaw = s.camera_yaw;
    s.prev_camera_pitch = s.camera_pitch;

    let mut yaw = mc_math::sqrt_d(s.vel.x * s.vel.x + s.vel.z * s.vel.z);
    let mut pitch = ((-s.vel.y * 0.200_000_002_980_232_24_f64).atan() * 15.0) as f32;
    if yaw > 0.1 {
        yaw = 0.1;
    }
    if !s.on_ground || s.movement_blocked {
        yaw = 0.0;
    }
    if s.on_ground || s.movement_blocked {
        pitch = 0.0;
    }
    s.camera_yaw += (yaw - s.camera_yaw) * CAMERA_YAW_CHASE;
    s.camera_pitch += (pitch - s.camera_pitch) * CAMERA_PITCH_CHASE;
}

/// java: the arm half of `EntityPlayerSP.updateEntityActionState`, chasing a third of a tick's
/// way per sub-tick (callers apply the same gates as vanilla's).
fn chase_render_arm(s: &mut PhysicsState) {
    s.prev_render_arm_yaw = s.render_arm_yaw;
    s.prev_render_arm_pitch = s.render_arm_pitch;
    s.render_arm_pitch = (f64::from(s.render_arm_pitch)
        + f64::from(s.pitch - s.render_arm_pitch) * RENDER_ARM_CHASE)
        as f32;
    s.render_arm_yaw = (f64::from(s.render_arm_yaw)
        + f64::from(s.yaw - s.render_arm_yaw) * RENDER_ARM_CHASE) as f32;
}

/// The 60 TPS counterpart of the standing callback in [`crate::movement`]: slime's walking
/// damping, `0.4 + |motion| * 0.2` for the motion the landing reflected.
///
/// Vanilla scales the motion of the whole tick. A tick that starts resting on slime has it
/// folded into its drag already ([`PhysicsState::slime_damping`]); a landing from the air takes
/// the share of the tick that is left at once.
pub(crate) fn on_stood_on(s: &mut PhysicsState, state: BlockState) {
    if block_info(block_props(state).block).java_class != "net.minecraft.block.BlockSlime"
        || s.sneaking
        || s.slime_damping.is_some()
    {
        return;
    }
    let motion_y = s.slime_hold.map_or(s.vel.y, |hold| hold.motion).abs();
    if motion_y < 0.1 {
        let c = cbrt(0.4 + motion_y * 0.2);
        let mut d0 = c;
        for _ in s.tick_phase..2 {
            d0 *= c;
        }
        s.vel.x *= d0;
        s.vel.z *= d0;
    }
}

/// The 60 TPS counterpart of `BlockSlime.onLanded`; `s.vel.y` is the sub-tick's motion.
///
/// Vanilla reflects the motion of the whole landing tick, `v0` at its start. The player is
/// held at the surface for the rest of the tick ([`SlimeHold`]), which ends with vanilla's
/// `(-v0 - 0.08) * 0.98`. A flying player's motion is reflected at once: flight replaces it.
pub(crate) fn on_landed_slime(s: &mut PhysicsState) {
    let v = s.vel.y;
    if s.sneaking {
        s.vel.y = 0.0;
    } else if v < 0.0 {
        // java: `else if (motionY < 0.0D)`: an upward motion is left alone.
        if s.flying {
            s.vel.y = -v;
        } else {
            s.slime_hold = Some(SlimeHold {
                motion: -tick_start_motion(v, s.tick_phase),
                landed: true,
            });
            s.vel.y = 0.0;
        }
    }
}

/// A tick that starts resting on slime, the last one having ended held at its surface;
/// `request` is the vertical motion it asks for.
///
/// * None: vanilla's move goes nowhere and does not land. The player stays on the surface for
///   the tick, off the ground, and its gravity presses into the next tick.
/// * Down: the tick presses into the surface and slime reflects it. The damping for that motion
///   scales the whole tick's horizontal motion, so it is folded into this tick's drag; the
///   sweep's landing makes the hold.
/// * Up: a jump or a bounce leaves the surface.
fn rest_on_slime(s: &mut PhysicsState, request: f64) {
    if request == 0.0 {
        s.slime_hold = Some(SlimeHold {
            motion: 0.0,
            landed: false,
        });
    } else if request < 0.0 && !s.sneaking && -request < 0.1 {
        s.slime_damping = Some(0.4 + -request * 0.2);
    }
}

/// The horizontal sub-step for a tick of drag `d` with the multipliers vanilla applies inside
/// the move folded in: slime's walking damping and `0.4` for each soul sand block.
fn folded(d: f64, slime: Option<f64>, soul_sand: u32) -> SubStep {
    let mut d = d * slime.unwrap_or(1.0);
    for _ in 0..soul_sand {
        d *= 0.4;
    }
    SubStep::for_drag(d)
}

/// At the start of a tick, guesses the soul sand vanilla's move for the whole tick would end in:
/// `u + a` on each axis (the velocity at a tick boundary is vanilla's), with the floor holding
/// a player who is on the ground. It is folded into the tick's drag, and [`settle_soul_sand`]
/// puts right a wrong guess.
fn guess_soul_sand(w: &World, s: &mut PhysicsState, a: DVec3) {
    if s.tick_phase != 0 {
        return;
    }
    let mut dy = s.vel.y + a.y;
    if s.on_ground && dy < 0.0 {
        dy = 0.0;
    }
    s.soul_sand_tick = soul_sand_hits(w, s, DVec3::new(s.vel.x + a.x, dy, s.vel.z + a.z));
}

/// java: vanilla damps a tick by the soul sand its move really ends in. At the end of a tick
/// whose guess was wrong the velocity takes the difference, so the tick ends with vanilla's
/// velocity; three sub-steps of one drag move the tick's distance whatever the drag.
fn settle_soul_sand(s: &mut PhysicsState) {
    let (seen, guessed) = (s.soul_sand_seen, s.soul_sand_tick);
    if u32::from(s.tick_phase) + 1 < TickRate::Fast60.sub_ticks() || seen == guessed {
        return;
    }
    let mut f = 1.0;
    for _ in 0..seen.abs_diff(guessed) {
        f *= 0.4;
    }
    if seen < guessed {
        f = 1.0 / f;
    }
    s.vel.x *= f;
    s.vel.z *= f;
}

/// java: `BlockSoulSand.onEntityCollidedWithBlock`, counted ahead: the soul sand blocks the box
/// overlaps (shrunk as `doBlockCollisions` shrinks it) once moved by `delta`. Vanilla scales the
/// horizontal motion by `0.4` for each, where the tick's move ends.
fn soul_sand_hits(w: &World, s: &PhysicsState, delta: DVec3) -> u32 {
    if s.no_clip {
        return 0;
    }
    let bb = s.aabb().offset(delta.x, delta.y, delta.z);
    let from = BlockPos::new(
        floor_f64(bb.min.x + 0.001),
        floor_f64(bb.min.y + 0.001),
        floor_f64(bb.min.z + 0.001),
    );
    let to = BlockPos::new(
        floor_f64(bb.max.x - 0.001),
        floor_f64(bb.max.y - 0.001),
        floor_f64(bb.max.z - 0.001),
    );
    if !crate::is_area_loaded(w, from, to) {
        return 0;
    }
    let mut hits = 0;
    for x in from.x..=to.x {
        for y in from.y..=to.y {
            for z in from.z..=to.z {
                let block = block_props(w.block_at(BlockPos::new(x, y, z))).block;
                if block_info(block).java_class == "net.minecraft.block.BlockSoulSand" {
                    hits += 1;
                }
            }
        }
    }
    hits
}

/// The vertical motion at the start of the current tick, from the motion `u` of its sub-tick
/// `phase` in free flight: `u = e^k v0 + carry * b * (1 + ... + e^(k-1))`.
fn tick_start_motion(u: f64, phase: u8) -> f64 {
    let (e, carry, b) = (VERTICAL.drag, VERTICAL.carry, GRAVITY_AFTER_DRAG);
    match phase {
        0 => u,
        1 => (u - carry * b) / e,
        _ => (u - carry * b * (1.0 + e)) / (e * e),
    }
}

/// The 60 TPS counterpart of the overlap callback in [`crate::movement`]: soul sand is counted
/// for [`settle_soul_sand`] (its `0.4` is folded into the tick's drag), and the portal cooldown
/// counts sub-ticks.
pub(crate) fn on_collided_with(s: &mut PhysicsState, state: BlockState) {
    match block_info(block_props(state).block).java_class {
        "net.minecraft.block.BlockWeb" => {
            if !s.flying {
                s.in_web = true;
                s.fall_distance = 0.0;
            }
        }
        "net.minecraft.block.BlockSoulSand" => {
            s.soul_sand_seen += 1;
        }
        "net.minecraft.block.BlockCactus" => {
            s.touched_cactus = true;
        }
        "net.minecraft.block.BlockPortal" if s.riding => {}
        "net.minecraft.block.BlockPortal" => {
            if s.portal_cooldown > 0 {
                s.portal_cooldown = TickRate::Fast60.ticks(10);
            } else {
                s.in_portal = true;
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One vanilla tick of one axis: `p' = p + v + a`, `v' = d (v + a) + b`.
    fn vanilla_tick(d: f64, u: f64, a: f64, b: f64) -> (f64, f64) {
        (u + a, d * (u + a) + b)
    }

    fn three_sub_steps(step: &SubStep, u: f64, a: f64, b: f64) -> (f64, f64) {
        let mut p = 0.0;
        let mut u = u;
        for _ in 0..3 {
            let w = step.accelerate(u, a);
            p += step.displacement(w, a, b);
            u = step.settle(w, b);
        }
        (p, u)
    }

    /// A small deterministic generator, so the test needs no crate and repeats exactly.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
        fn range(&mut self, lo: f64, hi: f64) -> f64 {
            lo + (hi - lo) * self.next()
        }
    }

    #[test]
    fn three_sub_steps_are_one_tick() {
        let mut rng = Lcg(0x005e_ed60);
        let mut worst = 0.0f64;
        for (d, step) in TABLE {
            for _ in 0..2000 {
                let u = rng.range(-3.0, 3.0);
                let a = rng.range(-0.3, 0.3);
                let b = rng.range(-0.1, 0.1);
                let (p, v) = three_sub_steps(&step, u, a, b);
                let (pv, vv) = vanilla_tick(d, u, a, b);
                worst = worst.max((p - pv).abs()).max((v - vv).abs());
            }
        }
        assert!(
            worst < 1.0e-14,
            "three sub-steps drift {worst:e} from one tick"
        );
    }

    #[test]
    fn table_matches_newton() {
        for (d, step) in TABLE {
            let fresh = SubStep::compute(d);
            for (name, table, newton) in [
                ("drag", step.drag, fresh.drag),
                ("carry", step.carry, fresh.carry),
                ("gain", step.gain, fresh.gain),
                ("lead", step.lead, fresh.lead),
                ("pull", step.pull, fresh.pull),
            ] {
                let tolerance = 4.0 * f64::EPSILON * table.abs().max(f64::MIN_POSITIVE);
                assert!(
                    (table - newton).abs() <= tolerance,
                    "d = {d}: {name} table {table} vs Newton {newton}"
                );
            }
            // `e` really is the cube root: e³ = d to rounding.
            let e = step.drag;
            assert!((e * e * e - d).abs() <= 4.0 * f64::EPSILON, "d = {d}");
        }
    }

    #[test]
    fn table_keys_are_vanilla_drags() {
        assert_eq!(TABLE[0].0, f64::from(0.6f32 * 0.91f32));
        assert_eq!(TABLE[1].0, f64::from(0.8f32 * 0.91f32));
        assert_eq!(TABLE[2].0, f64::from(0.98f32 * 0.91f32));
        assert_eq!(TABLE[3].0, f64::from(BASE_SLIPPERINESS));
        assert_eq!(TABLE[6].0, f64::from(0.8f32));
        for (d, step) in TABLE {
            assert_eq!(SubStep::for_drag(d), step);
        }
        // A drag outside the table (Depth Strider water) is computed.
        let odd = SubStep::for_drag(f64::from(0.7f32));
        assert!((odd.drag.powi(3) - f64::from(0.7f32)).abs() < 1.0e-15);
    }

    #[test]
    fn newton_cube_root_is_exact_on_cubes() {
        for x in [0.125, 0.25, 0.5, 0.75, 1.0, 2.0] {
            assert_eq!(cbrt(x * x * x), x, "{x}");
        }
        assert_eq!(cbrt(0.0), 0.0);
        assert!((cbrt(1.0e-9) - 1.0e-3).abs() < 1.0e-18);
    }

    #[test]
    fn chases_close_the_same_gap_per_tick() {
        // x += (t - x) * k per tick leaves (1 - k) of the gap; three sub-ticks must leave the
        // same, to f32 rounding.
        for (per_tick, per_sub_tick) in [
            (0.4f32, CAMERA_YAW_CHASE),
            (0.8f32, CAMERA_PITCH_CHASE),
            (0.4f32, LIMB_CHASE),
            (0.5f32, FOV_CHASE),
        ] {
            let left = (1.0 - f64::from(per_sub_tick)).powi(3);
            assert!(
                (left - (1.0 - f64::from(per_tick))).abs() < 2.0e-7,
                "{per_tick}"
            );
        }
        assert!(((1.0 - RENDER_ARM_CHASE).powi(3) - 0.5).abs() < 1.0e-15);
        assert!((f64::from(LAVA_FALL_DECAY).powi(3) - 0.5).abs() < 2.0e-7);
    }

    #[test]
    fn soul_sand_is_settled_where_the_tick_ends() {
        let mut s = PhysicsState::new_player(DVec3::ZERO);
        let settled = |s: &mut PhysicsState, phase: u8, guessed: u32, seen: u32| {
            s.vel = DVec3::new(1.0, 0.0, 1.0);
            s.tick_phase = phase;
            s.soul_sand_tick = guessed;
            s.soul_sand_seen = seen;
            settle_soul_sand(s);
            s.vel.x
        };
        // A right guess, or a sub-tick before the tick's end, changes nothing.
        assert_eq!(settled(&mut s, 2, 2, 2), 1.0);
        assert_eq!(settled(&mut s, 1, 0, 1), 1.0);
        // A landing the guess missed takes its 0.4; a step off it did not see gives it back.
        assert!((settled(&mut s, 2, 0, 1) - 0.4).abs() < 1.0e-16);
        assert!((settled(&mut s, 2, 2, 1) - 2.5).abs() < 1.0e-15);
    }

    #[test]
    fn tick_start_motion_undoes_the_sub_steps_of_a_fall() {
        for v0 in [-0.0784, -0.5, -1.2, -3.92, 0.3] {
            let mut u = v0;
            for phase in 0..3u8 {
                let back = tick_start_motion(u, phase);
                assert!((back - v0).abs() < 1.0e-14, "{v0} at {phase}: {back}");
                u = VERTICAL.settle(VERTICAL.accelerate(u, 0.0), GRAVITY_AFTER_DRAG);
            }
        }
    }

    #[test]
    fn multipliers_inside_the_move_fold_into_the_drag() {
        let d = f64::from(0.6f32 * 0.91f32);
        assert_eq!(folded(d, None, 0), GROUND_DEFAULT);
        let both = folded(d, Some(0.41568), 2);
        assert!((both.drag.powi(3) - d * 0.41568 * 0.4 * 0.4).abs() < 1.0e-15);
        // Three folded sub-steps are one vanilla tick of the damped drag.
        let (p, u) = three_sub_steps(&both, 0.2, 0.1, 0.0);
        let (pv, uv) = vanilla_tick(d * 0.41568 * 0.16, 0.2, 0.1, 0.0);
        assert!((p - pv).abs() < 1.0e-15 && (u - uv).abs() < 1.0e-15);
    }

    #[test]
    fn move_flying_accel_matches_move_flying() {
        let mut s = PhysicsState::new_player(DVec3::ZERO);
        for yaw in [0.0f32, 37.5, -91.25, 180.0, 359.9] {
            for (strafe, forward, friction) in [
                (0.0f32, 0.98f32, 0.1f32),
                (0.98, 0.98, 0.13),
                (-0.294, 0.294, 0.026),
                (0.0, 0.0, 0.1),
            ] {
                s.yaw = yaw;
                s.vel = DVec3::ZERO;
                crate::player::move_flying(&mut s, strafe, forward, friction);
                let (ax, az) = move_flying_accel(yaw, strafe, forward, friction);
                assert_eq!((s.vel.x, s.vel.z), (ax, az));
            }
        }
    }

    #[test]
    fn pinned_regime_moves_the_motion_then_thirds_of_the_assignment() {
        // d = 0: the tick moves u + a in total, ending on b.
        let (p, u) = three_sub_steps(&PINNED, 0.3, 0.06, -0.0784);
        assert!((p - 0.36).abs() < 1.0e-15);
        assert!((u + 0.0784).abs() < 1.0e-15);
        // Steady: a third of the assigned value per sub-step.
        let w = PINNED.accelerate(-0.0784, 0.0);
        assert!((PINNED.displacement(w, 0.0, -0.0784) + 0.0784 / 3.0).abs() < 1.0e-15);
    }

    #[test]
    fn knockback_during_a_slime_hold_is_kept() {
        let mut w = World::new();
        let slime = BlockState::new(mc_data::block_by_name("slime").expect("slime"), 0);
        crate::scene::fill(
            &mut w,
            BlockPos::new(-4, 63, -4),
            BlockPos::new(4, 63, 4),
            slime,
        );
        let idle = MoveInput::default();
        let mut held = 0;
        for tenths in 20..40 {
            let drop = f64::from(tenths) / 10.0;
            let mut s = PhysicsState::new_player(DVec3::new(0.5, 64.0 + drop, 0.5));
            s.set_tick_rate(TickRate::Fast60);
            for _ in 0..120 {
                crate::tick_player(&w, &mut s, &idle);
                if s.slime_hold.is_some() || s.on_ground {
                    break;
                }
            }
            if s.slime_hold.is_none() {
                // Landed on its tick's last sub-tick: the bounce has left already.
                continue;
            }
            held += 1;
            // java: S12 assigns the motion; the hold must not replace it when its tick ends.
            s.vel = DVec3::new(0.0, 0.4, 0.4);
            crate::tick_player(&w, &mut s, &idle);
            assert_eq!(s.slime_hold, None, "drop {drop}");
            assert!(
                s.pos.y > 64.0 && s.vel.y > 0.0,
                "drop {drop}: {:?} {:?}",
                s.pos,
                s.vel
            );
        }
        assert!(held > 0, "no drop landed before its tick's last sub-tick");
    }

    /// A teleport into a column the client does not have yet, onto (or above) a floor that only
    /// the server can see. The server accepts a box up to 1/16 inside a block and may set the
    /// player back there, and a box that overlaps a block falls through it: not one sub-tick may
    /// sink. Once the column arrives the player lands on its floor as usual.
    #[test]
    fn an_unloaded_column_holds_the_height_until_it_arrives() {
        let stone = BlockState::new(mc_data::block_by_name("stone").expect("stone"), 0);
        let idle = MoveInput::default();
        for (x, start, vel_y) in [
            (0.5, 64.0, 0.0),
            (0.5, 64.04, 0.0),
            (-0.3, 64.0, 0.0),
            // The sink a 20 Hz tick assigned just before the switch.
            (0.5, 65.5, -0.1 * DRAG_Y),
        ] {
            let mut w = World::new();
            if x < 0.0 {
                // Vanilla's truncating test reads column 0 for x and z just below zero: the
                // client has that one, only the real one (-1) is missing.
                crate::scene::ensure_chunk(&mut w, mc_math::ChunkPos::new(0, 0));
            }
            let mut s = PhysicsState::new_player(DVec3::new(x, start, x));
            s.set_tick_rate(TickRate::Fast60);
            s.vel.y = vel_y;
            for k in 0..30 {
                crate::tick_player(&w, &mut s, &idle);
                assert_eq!(
                    (s.pos.y, s.vel.y),
                    (start, 0.0),
                    "{x} {start}: sub-tick {k}"
                );
            }
            crate::scene::fill(
                &mut w,
                BlockPos::new(-2, 63, -2),
                BlockPos::new(2, 63, 2),
                stone,
            );
            for k in 0..60 {
                crate::tick_player(&w, &mut s, &idle);
                assert!(s.pos.y >= 64.0, "{x} {start}: sub-tick {k} at {}", s.pos.y);
            }
            assert_eq!(s.pos.y, 64.0, "{x} {start}");
            assert!(s.on_ground, "{x} {start}");
        }
    }
}
