//! Entity rendering mods and fixes.
//!
//! * **Stuck Arrows** (`stuck_arrows`, PvP, on by default): [`StuckArrows::visible`] gates
//!   `LayerArrow` for the remote-player and local F5 bodies (`upload_entities`).
//! * **Nametags** (`nametags`, Players): a [`NameplateStyle`] for every entity label (pushed to
//!   `mc_ui::nameplate::NameplateCache` and `NameplatePhase` when settings change) and your own
//!   label in third person ([`Client::x6_own_nametag`]). Aero adds "Always
//!   show mob names" ([`X6State::always_mob_names`]; the rest is `super::w18_fb`) and "Color
//!   scores by health" (the line under each name, [`X6State::below_name_scores`], which the
//!   driver's below-name block calls).
//! * **Hitboxes** (`hitboxes`, PvP): wide-line boxes in `mc_render::entity::hitbox::HitboxPhase`,
//!   replacing vanilla's thin F3+B lines while the mod is on ([`Client::x6_frame`]).
//! * **Spectating** (item 35): [`first_person_view_entity`], the entity a spectator looks out of,
//!   which vanilla does not draw in first person.
//!
//! Off, every hook costs one `u64` generation compare (in [`Client::x6_sync`]) plus a `bool`.

use std::collections::HashMap;

use mc_math::{DVec3, Vec3};
use mc_mods::ModSettings;
use mc_render::entity::hitbox::{HitboxPhase, HITBOX_PHASE_ORDER};
use mc_render::entity::nameplate::NameplateStyle;
use mc_render::entity::NameplatePhase;
use mc_render::terrain::frustum::Frustum;
use mc_render::{Camera, Gpu, PhaseList};

use super::super::{Client, Shared};
use crate::session::{RenderViewTarget, Session};
use crate::sync::entities::{TrackedEntity, TrackedKind};

/// The render-view entity a spectator looks out of, while the view is first person.
///
/// java: `RenderGlobal.renderEntities` draws an entity only when `entity2 != renderViewEntity ||
/// thirdPersonView != 0 || renderViewEntity.isPlayerSleeping()`, for the bodies and for the
/// spectator outline pass alike. `None` when the view is the local player's own, in third person,
/// or the spectated player is asleep. (`isPlayerSleeping` is `false` for every non-player.)
pub(crate) fn first_person_view_entity(session: &Session, third_person_view: u8) -> Option<i32> {
    if third_person_view != 0 {
        return None;
    }
    let RenderViewTarget::Entity { network_id, .. } = session.render_view_target() else {
        return None;
    };
    let tracked = session.state().entities.get(network_id)?;
    if tracked.kind == TrackedKind::Player && tracked.sleeping {
        return None;
    }
    Some(network_id)
}

/// Stuck Arrows' snapshot. The default matches the catalog: visible players only.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StuckArrows {
    shown: bool,
    on_invisible: bool,
}

impl Default for StuckArrows {
    fn default() -> Self {
        Self {
            shown: true,
            on_invisible: false,
        }
    }
}

impl StuckArrows {
    /// Whether `LayerArrow` draws for a player whose invisible flag is `invisible`.
    ///
    /// Off hides all arrows. "Only invisible players" selects invisible players instead of
    /// visible ones; disabling that option shows arrows on visible players only.
    pub(crate) fn visible(self, invisible: bool) -> bool {
        self.shown && (self.on_invisible == invisible)
    }
}

/// Nametags' snapshot: the label style, and whether to label yourself in F5.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Nametags {
    /// Show your own label in third person.
    own: bool,
    /// [`NameplateStyle::VANILLA`] while the mod is off.
    style: NameplateStyle,
    /// "Always show mob names": a named mob is labelled without the
    /// crosshair test (`super::w18_fb`). `false` while the mod is off.
    mob_names: bool,
    /// "Color scores by health": the below-name score line is drawn in
    /// `mc_ui::modvisual::health_color_code`'s color. `false` while the mod is off.
    health_colors: bool,
}

/// The entity groups the Hitboxes mod can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HitboxGroup {
    Player,
    Mob,
    Item,
    Projectile,
    Other,
}

impl HitboxGroup {
    /// Which group a tracked entity belongs to.
    pub(crate) fn of(tracked: &TrackedEntity) -> Self {
        use mc_data::EntityType as E;
        match tracked.kind {
            TrackedKind::Player => return Self::Player,
            TrackedKind::FishingBobber => return Self::Projectile,
            _ => {}
        }
        match tracked.kind.entity_type() {
            Some(E::Item | E::XPOrb) => Self::Item,
            Some(
                E::Arrow
                | E::Snowball
                | E::ThrownEgg
                | E::ThrownEnderpearl
                | E::ThrownPotion
                | E::ThrownExpBottle
                | E::Fireball
                | E::SmallFireball
                | E::WitherSkull
                | E::EyeOfEnderSignal
                | E::FireworksRocketEntity,
            ) => Self::Projectile,
            Some(kind) if kind.info().living => Self::Mob,
            _ => Self::Other,
        }
    }

    /// Living entities get the eye-height line (`instanceof EntityLivingBase`).
    fn living(self) -> bool {
        matches!(self, Self::Player | Self::Mob)
    }
}

/// Hitboxes' snapshot.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Hitboxes {
    enabled: bool,
    always: bool,
    players: bool,
    mobs: bool,
    items: bool,
    projectiles: bool,
    other: bool,
    color: [f32; 4],
    width: f32,
    eye: bool,
    look: bool,
}

/// Vanilla F3+B's eye-height colour (`255, 0, 0`).
const EYE_COLOR: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
/// Vanilla F3+B's look-vector colour (`0, 0, 255`).
const LOOK_COLOR: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
/// Boxes further than this from the camera are not drawn (vanilla draws them for every rendered
/// entity; 128 blocks covers the entity render range at any server view distance).
const HITBOX_RANGE_SQ: f64 = 128.0 * 128.0;

impl Hitboxes {
    /// While on, the mod replaces vanilla's thin F3+B lines.
    pub(crate) fn replaces_f3b(self) -> bool {
        self.enabled
    }

    /// Whether boxes are drawn this frame, given F3+B's toggle.
    pub(crate) fn active(self, debug_bounding_box: bool) -> bool {
        self.enabled && (self.always || debug_bounding_box)
    }

    fn shows(self, group: HitboxGroup) -> bool {
        match group {
            HitboxGroup::Player => self.players,
            HitboxGroup::Mob => self.mobs,
            HitboxGroup::Item => self.items,
            HitboxGroup::Projectile => self.projectiles,
            HitboxGroup::Other => self.other,
        }
    }

    /// One entity's box, eye line and look vector. `feet` is camera-relative.
    fn push(
        self,
        phase: &mut HitboxPhase,
        feet: Vec3,
        size: (f32, f32),
        eye: Option<f32>,
        look: Vec3,
    ) {
        let half = size.0 * 0.5;
        let min = Vec3::new(feet.x - half, feet.y, feet.z - half);
        let max = Vec3::new(feet.x + half, feet.y + size.1, feet.z + half);
        phase.push_box(min, max, self.width, self.color);
        if let Some(eye) = eye {
            if self.eye {
                phase.push_rect(min, max, feet.y + eye, self.width, EYE_COLOR);
            }
        }
        if self.look {
            let eye_height = eye.unwrap_or(size.1 * 0.85);
            let from = Vec3::new(feet.x, feet.y + eye_height, feet.z);
            phase.push_line(from, from + look * 2.0, self.width, LOOK_COLOR);
        }
    }
}

/// Everything this lane keeps on the client (`Client::x6`).
#[derive(Default)]
pub(crate) struct X6State {
    /// The settings generation last read. 0 = never (the store's generation starts at 1).
    seen: u64,
    pub(crate) arrows: StuckArrows,
    nametags: Nametags,
    pub(crate) hitboxes: Hitboxes,
    /// The hitbox phase, shared with the `PhaseList`. `None` until `Client::install`.
    hitbox_phase: Option<Shared<HitboxPhase>>,
    /// The phase holds this frame's (or a previous frame's) segments.
    hitboxes_drawn: bool,
    /// This frame's forced mob labels and holograms (used only while
    /// "Always show mob names" is on).
    pub(crate) mob_labels: super::w18_fb::MobNameLabels,
}

impl X6State {
    /// Refresh the snapshots when the settings generation moved; `true` when it did.
    fn sync(&mut self, s: &ModSettings) -> bool {
        if self.seen == s.generation() {
            return false;
        }
        self.seen = s.generation();
        self.arrows = StuckArrows {
            shown: s.enabled("stuck_arrows"),
            on_invisible: s.bool("stuck_arrows", "on_invisible"),
        };
        self.nametags = if s.enabled("nametags") {
            Nametags {
                own: s.bool("nametags", "own_nametag"),
                // Never larger or darker than vanilla. The descriptor
                // already clamps saved and edited values; this is the one place every label
                // (other players, your own in F5, sneaking) takes its style from.
                style: NameplateStyle {
                    text_shadow: s.bool("nametags", "text_shadow"),
                    background_alpha: (s.f32("nametags", "background") / 100.0)
                        .clamp(0.0, NameplateStyle::VANILLA.background_alpha),
                    scale: s
                        .f32("nametags", "scale")
                        .clamp(0.5, NameplateStyle::VANILLA.scale),
                },
                mob_names: s.bool("nametags", mc_mods::mods::nametags::ALWAYS_MOB_NAMES),
                health_colors: s.bool("nametags", mc_mods::mods::nametags::HEALTH_COLORS),
            }
        } else {
            Nametags::default()
        };
        self.hitboxes = if s.enabled("hitboxes") {
            let argb = s.color("hitboxes", "color");
            Hitboxes {
                enabled: true,
                always: s.choice("hitboxes", "show") == 0,
                players: s.bool("hitboxes", "players"),
                mobs: s.bool("hitboxes", "mobs"),
                items: s.bool("hitboxes", "items"),
                projectiles: s.bool("hitboxes", "projectiles"),
                other: s.bool("hitboxes", "other"),
                color: mc_render::entity::argb_to_rgba(argb),
                width: s.f32("hitboxes", "width"),
                eye: s.bool("hitboxes", "eye_line"),
                look: s.bool("hitboxes", "look_vector"),
            }
        } else {
            Hitboxes::default()
        };
        true
    }

    /// Nametags' "Always show mob names" (`false` while the mod is off).
    pub(crate) fn always_mob_names(&self) -> bool {
        self.nametags.mob_names
    }

    /// Nametags' "Color scores by health" (`false` while the mod is off).
    pub(crate) fn health_colors(&self) -> bool {
        self.nametags.health_colors
    }

    /// The line under each label's name, in the order of `labels`: for each label, the player
    /// it names (`None` for every other entity), its squared distance, and its key (the network
    /// id, or [`super::x9_aa::LOCAL_PLAYER_KEY`] for your own F5 label). `max_healths` is the
    /// driver's per-entity S20 max health ([`below_name_max_health`]).
    ///
    /// java: `RenderPlayer.renderOffsetLivingLabel` (`:139-152`) draws the below-name line for a
    /// player within ten blocks (`if (p_177069_10_ < 100.0D)`, squared distance):
    /// [`crate::sync::scoreboard::Scoreboard::below_name_line`], whose lookup creates a zero row.
    /// With "Color scores by health" on, the points take the color for their share of that
    /// player's max health.
    pub(crate) fn below_name_scores<'a>(
        &self,
        session: Option<&mut Session>,
        max_healths: &HashMap<i32, f32>,
        labels: impl Iterator<Item = (Option<&'a str>, f32, i32)>,
    ) -> Vec<Option<String>> {
        let Some(session) = session else {
            return labels.map(|_| None).collect();
        };
        let state = session.state_mut();
        let local_max_health = state.local.max_health;
        let board = &mut state.scoreboard;
        labels
            .map(|(player, distance_sq, key)| match player {
                Some(name) if distance_sq < 100.0 && self.health_colors() => {
                    let max_health = below_name_max_health(max_healths, local_max_health, key);
                    board.below_name_line_colored(name, |points| {
                        mc_ui::modvisual::health_color_code(points, max_health)
                    })
                }
                Some(name) if distance_sq < 100.0 => board.below_name_line(name),
                _ => None,
            })
            .collect()
    }
}

/// The max health Nametags' "Color scores by health" compares a label's score line with:
/// `local_max_health` for your own F5 label (`key` [`super::x9_aa::LOCAL_PLAYER_KEY`]),
/// otherwise the player's `generic.maxHealth` from S20, or 20 (`EntityPlayer`'s default) until
/// the server sends one.
///
/// `max_healths` is the driver's per-entity S20 value: modifiers applied in Java's order, then
/// clamped to the attribute's range as `EntityLivingBase.getMaxHealth` is (0 to 1,024 in
/// 1.8.9, no upper bound in 1.7.10). One hash lookup, no allocation.
pub(crate) fn below_name_max_health(
    max_healths: &HashMap<i32, f32>,
    local_max_health: f32,
    key: i32,
) -> f32 {
    if key == super::x9_aa::LOCAL_PLAYER_KEY {
        return local_max_health;
    }
    max_healths.get(&key).copied().unwrap_or(20.0)
}

/// `Entity.getVectorForRotation(pitch, yaw)`.
fn look_vector(yaw: f32, pitch: f32) -> Vec3 {
    let (yaw, pitch) = (yaw.to_radians(), pitch.to_radians());
    let f = mc_math::cos(-yaw - std::f32::consts::PI);
    let f1 = mc_math::sin(-yaw - std::f32::consts::PI);
    let f2 = -mc_math::cos(-pitch);
    let f3 = mc_math::sin(-pitch);
    Vec3::new(f1 * f2, f3, f * f2)
}

/// `prev + wrapDegrees(current - prev) * partial` (EntityLivingBase keeps `prev` within 180 of
/// `current`, so this is java's plain lerp).
fn lerp_degrees(prev: f32, current: f32, partial_ticks: f32) -> f32 {
    prev + mc_math::wrap_degrees_f32(current - prev) * partial_ticks
}

/// The view angles a name tag billboards with: `vanilla` (the frame's
/// `RenderManager.playerViewY/X`, [`crate::app::entrender::render_manager_view`]) for every
/// entity's label; for your own F5 label (`key` [`super::x9_aa::LOCAL_PLAYER_KEY`]) the
/// camera's own yaw and pitch, so it faces the camera upright at every pitch in both
/// third-person views.
///
/// java: `RenderManager.cacheActiveRenderInfo` (`:258-267`) turns only `playerViewY` for
/// the front view (F5 twice) and keeps the player's pitch as `playerViewX`, while that
/// view's camera looks back with the pitch negated. Vanilla's labels therefore turn by twice
/// the pitch against the front-view camera and stand upside down past 45 degrees (the
/// driver's `f5_front_view_nameplates_take_render_manager_player_view` keeps that for every
/// entity). Vanilla never draws your own label (`canRenderName` excludes
/// `renderManager.livingPlayer`); the Nametags mod's own label used the same pair and
/// turned upside down when you looked steeply up or down in the front view.
pub(crate) fn label_view(vanilla: (f32, f32), camera: &Camera, key: i32) -> (f32, f32) {
    if key == super::x9_aa::LOCAL_PLAYER_KEY {
        (camera.yaw, camera.pitch)
    } else {
        vanilla
    }
}

impl Client {
    /// Once per frame, before the entity passes: refresh the snapshots and, when settings
    /// changed, hand the nametag style to the label cache and the nameplate phase. One `u64`
    /// compare when nothing changed.
    pub(crate) fn x6_sync(&mut self) {
        if !self.x6.sync(&self.mods.settings) {
            return;
        }
        let style = self.x6.nametags.style;
        self.nameplate_cache.set_style(style);
        if let Some(render) = &self.render {
            render.nameplates.with(|phase| phase.set_style(style));
        }
    }

    /// `Client::install` (and every resource reload): register the hitbox phase (no GPU objects
    /// until the mod draws) and give the new nameplate phase the current style.
    pub(crate) fn x6_install(
        &mut self,
        phases: &mut PhaseList,
        nameplates: &Shared<NameplatePhase>,
    ) {
        let phase = Shared::new(HitboxPhase::new());
        phases.insert(HITBOX_PHASE_ORDER, Box::new(phase.clone()));
        self.x6.hitbox_phase = Some(phase);
        self.x6.hitboxes_drawn = false;
        self.x6.sync(&self.mods.settings);
        let style = self.x6.nametags.style;
        nameplates.with(|nameplates| nameplates.set_style(style));
        self.nameplate_cache.set_style(style);
    }

    /// Your own label in third person (the Nametags mod's "Show own nametag").
    ///
    /// java never draws it: `RendererLivingEntity.canRenderName` ends with `entity !=
    /// renderManager.livingPlayer`. Everything else follows that method for a player without the
    /// early team switch (which skips `thePlayer`): the GUI is on (F1 hides it), not invisible to
    /// yourself (`EntityPlayer.isInvisibleToPlayer`), and nobody rides you. The text is your team
    /// display name and the score line comes with it, as for any player.
    ///
    /// Returns `(text, feet, height, sneaking, username)` for the caller's label list.
    pub(crate) fn x6_own_nametag(
        &self,
        session: &Session,
        partial_ticks: f32,
    ) -> Option<(String, DVec3, f32, bool, String)> {
        if !self.x6.nametags.own
            || self.third_person_view == 0
            || self.hide_gui
            || !session.render_view_is_local()
        {
            return None;
        }
        let predictor = session.predictor()?;
        let local = &session.state().local;
        let username = local.username.as_str();
        if username.is_empty() {
            return None;
        }
        let board = &session.state().scoreboard;
        let invisible =
            crate::sync::watched::Watched::new(TrackedKind::Player, &local.metadata).is_invisible();
        let spectator = session
            .state()
            .players
            .get(&local.uuid)
            .is_some_and(|info| info.game_mode == mc_protocol::play::s2c::GameMode::Spectator);
        if invisible && !spectator && !board.sees_friendly_invisible(username, username) {
            return None;
        }
        // The body's own point: at 60 Hz the player moves every sub-tick, so the label takes
        // the sub-tick's partial as the body does, and its step-ups.
        let body_partial = self.tps_partial(partial_ticks);
        let feet = self.tps_view_point(
            super::super::interpolated_feet(
                self.camera_prev_pos
                    .filter(|_| self.camera_prev_corrections == predictor.corrections),
                &predictor.state,
                body_partial,
            ),
            body_partial,
        );
        Some((
            board.format_player_name(username),
            feet,
            predictor.state.height,
            predictor.state.sneaking,
            username.to_owned(),
        ))
    }

    /// The Hitboxes mod's per-frame work (camera final). Off: a `bool` test (plus one phase
    /// release the frame it is switched off).
    pub(crate) fn x6_frame(&mut self, gpu: &Gpu, camera: &Camera, partial_ticks: f32) {
        let hitboxes = self.x6.hitboxes;
        if !hitboxes.active(self.debug_bounding_box) {
            if self.x6.hitboxes_drawn {
                self.x6.hitboxes_drawn = false;
                if let Some(phase) = &self.x6.hitbox_phase {
                    if hitboxes.enabled {
                        // F3+B off in "With F3+B": keep the pipeline, draw nothing.
                        phase.with(|phase| {
                            phase.begin();
                            phase.finish(gpu);
                        });
                    } else {
                        // The mod went off: drop the GPU objects as well.
                        phase.with(HitboxPhase::release);
                    }
                }
            }
            return;
        }
        let Some(phase) = &self.x6.hitbox_phase else {
            return;
        };
        let Some(session) = &self.session else {
            // Left the server (or X3's in-game Join disconnected first):
            // empty the phase once, like F3+B off above, so it stops drawing the last world's
            // boxes behind the menus. The pipeline stays for the next world.
            if self.x6.hitboxes_drawn {
                self.x6.hitboxes_drawn = false;
                phase.with(|phase| {
                    phase.begin();
                    phase.finish(gpu);
                });
            }
            return;
        };
        let world = &session.state().world;
        let frustum = Frustum::from_camera(camera);
        let hidden = first_person_view_entity(session, self.third_person_view);
        let local_id = session.state().local.entity_id;
        phase.with(|phase| {
            phase.begin();
            for (network_id, tracked) in session.state().entities.iter() {
                if network_id == local_id
                    || hidden == Some(network_id)
                    || !crate::app::entrender::can_be_drawn(tracked)
                {
                    continue;
                }
                let group = HitboxGroup::of(tracked);
                if !hitboxes.shows(group) {
                    continue;
                }
                // java: `debugBoundingBox && !entity.isInvisible()`, whoever can see the body.
                if tracked
                    .with_watched(world, |watched| watched.is_invisible())
                    .unwrap_or(false)
                {
                    continue;
                }
                let feet = tracked.render_position(world, partial_ticks);
                if (feet - camera.pos).length_squared() > HITBOX_RANGE_SQ {
                    continue;
                }
                let (width, height) = tracked.dimensions();
                let half = f64::from(width) * 0.5;
                if !frustum.contains_box(
                    feet - DVec3::new(half, 0.0, half),
                    feet + DVec3::new(half, f64::from(height), half),
                ) {
                    continue;
                }
                let current = world
                    .ecs
                    .get::<&mc_world::Rotation>(tracked.entity)
                    .map(|rotation| (rotation.yaw, rotation.pitch))
                    .unwrap_or((tracked.target_yaw, tracked.target_pitch));
                // A fast entity turns every sub-tick.
                let look_partial = tracked.step_partial(partial_ticks);
                let pitch = lerp_degrees(tracked.prev_rotation_pitch, current.1, look_partial);
                // java: `EntityLivingBase.getLook` turns with the head; `Entity.getLook` with
                // the raw yaw.
                let yaw = if group.living() {
                    lerp_degrees(
                        tracked.render.prev_head_yaw,
                        tracked.render.head_yaw,
                        look_partial,
                    )
                } else {
                    lerp_degrees(tracked.prev_rotation_yaw, current.0, look_partial)
                };
                hitboxes.push(
                    phase,
                    camera.relative(feet),
                    (width, height),
                    group.living().then(|| tracked.eye_height(world)),
                    look_vector(yaw, pitch),
                );
            }
            // Yourself, in third person while the view is your own (F3+B draws it too).
            if hitboxes.players && self.third_person_view > 0 && session.render_view_is_local() {
                if let Some(predictor) = session.predictor() {
                    let local = &session.state().local;
                    let invisible =
                        crate::sync::watched::Watched::new(TrackedKind::Player, &local.metadata)
                            .is_invisible();
                    if !invisible {
                        let body_partial = self.tps_partial(partial_ticks);
                        let feet = self.tps_view_point(
                            super::super::interpolated_feet(
                                self.camera_prev_pos.filter(|_| {
                                    self.camera_prev_corrections == predictor.corrections
                                }),
                                &predictor.state,
                                body_partial,
                            ),
                            body_partial,
                        );
                        let eye = (predictor.state.eye_pos().y - predictor.state.pos.y) as f32;
                        hitboxes.push(
                            phase,
                            camera.relative(feet),
                            (predictor.state.width, predictor.state.height),
                            Some(eye),
                            look_vector(predictor.state.yaw, predictor.state.pitch),
                        );
                    }
                }
            }
            phase.finish(gpu);
        });
        self.x6.hitboxes_drawn = true;
    }
}

/// Spectating through the real client: the `E1-50` capture (50 remote players) replayed on a
/// headless GPU, then the camera put inside one of them with `set_render_view_entity`, exactly
/// what `S43PacketCamera` does. Skips without an adapter, the vanilla jar or the capture.
#[cfg(test)]
mod spectator_tests {
    use std::path::{Path, PathBuf};

    use mc_physics::state::MoveInput;
    use mc_render::{Camera, Gpu, GpuOptions, PhaseList, RenderError};

    use super::super::super::Client;
    use crate::app::campath::CameraScript;
    use crate::app::config::{ClientConfig, LoginMode};

    const SIZE: (u32, u32) = (640, 360);

    fn capture() -> Option<PathBuf> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)?
            .join("optimization")
            .join("fixtures")
            .join("generated-light-v2")
            .join("e1-50.mccap");
        path.is_file().then_some(path)
    }

    fn frame(client: &mut Client, gpu: &mut Gpu, phases: &mut PhaseList, camera: &mut Camera) {
        client.poll();
        client.tick(&MoveInput::default());
        client.frame(gpu, camera, 0.0);
        let target = gpu.acquire().expect("acquire offscreen frame");
        phases.render(gpu, target.view(), camera, 0.0);
    }

    /// Entity vertices within `radius` blocks of the camera-relative point `around`.
    fn vertices_near(client: &Client, around: [f32; 3], radius: f32) -> usize {
        client.render().expect("installed").entities.with(|phase| {
            phase
                .vertex_positions()
                .filter(|p| {
                    let d = [p[0] - around[0], p[1] - around[1], p[2] - around[2]];
                    d[0] * d[0] + d[1] * d[1] + d[2] * d[2] < radius * radius
                })
                .count()
        })
    }

    #[test]
    fn the_spectated_body_is_not_drawn_in_first_person_and_your_own_never_is() {
        let Some(capture) = capture() else {
            eprintln!("SKIP: the E1-50 capture is not in this checkout");
            return;
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("E1Viewer".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("SKIP: no vanilla jar in this checkout (set MC_JARS_DIR)");
            return;
        }
        let mut gpu = match Gpu::headless(
            SIZE.0,
            SIZE.1,
            GpuOptions {
                vsync: false,
                sample_count: 1,
                low_power: false,
            },
        ) {
            Ok(gpu) => gpu,
            Err(RenderError::NoAdapter) => {
                eprintln!("SKIP: no wgpu adapter on this machine");
                return;
            }
            Err(error) => panic!("headless GPU: {error}"),
        };
        config.replay = Some(capture);
        config.replay_step_micros = 50_000;
        config.replay_camera = CameraScript::Fixed;
        let mut client = Client::new(config, &mut |_, _| {}).expect("start");
        let mut phases = PhaseList::new();
        client.install(&gpu, &mut phases, SIZE.0, SIZE.1);
        let mut camera = Camera::default();
        client.connect("replay", 0);
        for _ in 0..120 {
            frame(&mut client, &mut gpu, &mut phases, &mut camera);
        }
        // The player nearest the middle of the view.
        let session = client.session.as_ref().expect("a replay session");
        let target = session
            .state()
            .entities
            .iter()
            .filter(|(_, tracked)| tracked.kind == super::TrackedKind::Player)
            .map(|(id, tracked)| {
                let at = tracked.render_position(&session.state().world, 0.0);
                ((at.x - 0.5).abs() + (at.z + 8.0).abs(), id)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, id)| id)
            .expect("the capture's players are spawned");

        // First person, looking out of the target: nothing of it around the camera.
        client.third_person_view = 0;
        client
            .session
            .as_mut()
            .expect("a replay session")
            .set_render_view_entity(target);
        frame(&mut client, &mut gpu, &mut phases, &mut camera);
        assert_eq!(
            vertices_near(&client, [0.0, 0.0, 0.0], 0.9),
            0,
            "the spectated body (head around the camera) is not drawn in first person"
        );

        // F5 while spectating: the target is drawn again (vanilla), your own body never is.
        client.third_person_view = 1;
        frame(&mut client, &mut gpu, &mut phases, &mut camera);
        let session = client.session.as_ref().expect("a replay session");
        let target_feet = session
            .state()
            .entities
            .get(target)
            .expect("still spawned")
            .render_position(&session.state().world, 0.0);
        let own_feet = session.predictor().expect("a local player").state.pos;
        let rel = |p: mc_math::DVec3| camera.relative(p).to_array();
        assert!(
            vertices_near(&client, rel(target_feet), 1.6) > 0,
            "in F5 the spectated player is drawn"
        );
        // The control for the first-person check: the head region the first-person camera sat
        // in does hold body vertices whenever the body is drawn.
        let target_eye = target_feet + mc_math::DVec3::new(0.0, 1.62, 0.0);
        assert!(
            vertices_near(&client, rel(target_eye), 0.9) > 0,
            "the head sits where the first-person camera was"
        );
        assert_eq!(
            vertices_near(&client, rel(own_feet), 1.2),
            0,
            "your own body is never drawn while you look out of another entity"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The F5 camera the driver builds for a player looking at `(yaw, pitch)`:
    /// `EntityRenderer.orientCamera`'s front view turns the yaw by 180 and negates the pitch.
    fn f5_camera(third_person_view: u8, yaw: f32, pitch: f32) -> Camera {
        let mut camera = if third_person_view == 2 {
            Camera {
                yaw: yaw + 180.0,
                pitch: -pitch,
                ..Camera::default()
            }
        } else {
            Camera {
                yaw,
                pitch,
                ..Camera::default()
            }
        };
        camera.update();
        camera
    }

    /// A label's text-up and reading directions in view space (x right, y up), for the angles
    /// the label loop gives the entity `key`.
    fn label_axes_in_view(camera: &Camera, third_person_view: u8, key: i32) -> (Vec3, Vec3) {
        let vanilla = crate::app::entrender::render_manager_view(camera, third_person_view);
        let (yaw, pitch) = label_view(vanilla, camera, key);
        let plate = mc_render::entity::Nameplate {
            text: "Steve".to_owned(),
            rel: Vec3::ZERO,
            height: 1.8,
            child: false,
            sneaking: false,
        };
        let to_view = camera.view * plate.matrix(yaw, pitch);
        // Label space: glyph rows grow downward (+y) and text reads along +x.
        let up = to_view.transform_vector3(Vec3::NEG_Y).normalize();
        let reading = to_view.transform_vector3(Vec3::X).normalize();
        (up, reading)
    }

    /// Your own label in F5. In the front view vanilla's `playerViewX` is the player's pitch
    /// while the front-view camera's pitch is its negation, so a label with vanilla's angles
    /// turns by twice the pitch against the camera and stands upside down past 45 degrees.
    /// Your own label faces the camera upright at every pitch, in both third-person views.
    #[test]
    fn your_own_label_faces_the_camera_upright_at_every_pitch_in_both_f5_views() {
        let own = super::super::x9_aa::LOCAL_PLAYER_KEY;
        let mut failures = Vec::new();
        let mut cases = 0;
        for view in [1_u8, 2] {
            for yaw in [0.0_f32, 37.0, -120.0, 200.0] {
                for step in -18..=18 {
                    let pitch = step as f32 * 5.0;
                    let camera = f5_camera(view, yaw, pitch);
                    let (up, reading) = label_axes_in_view(&camera, view, own);
                    cases += 1;
                    if up.y < 0.999 || reading.x < 0.999 {
                        failures.push(format!(
                            "view {view} yaw {yaw} pitch {pitch}: up {up:.3} reading {reading:.3}"
                        ));
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} of {cases} cases are not upright and facing the camera:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    /// Every other entity's label keeps vanilla's angles (`RenderManager.playerViewY/X`), whose
    /// front-view tilt the driver's `f5_front_view_nameplates_take_render_manager_player_view`
    /// pins.
    #[test]
    fn other_labels_keep_vanillas_render_manager_angles() {
        for view in [0_u8, 1, 2] {
            let camera = f5_camera(view, 30.0, 60.0);
            let vanilla = crate::app::entrender::render_manager_view(&camera, view);
            for key in [0, 27, 4_000, -5] {
                assert_eq!(label_view(vanilla, &camera, key), vanilla, "view {view}");
            }
        }
        // In the front view at a steep pitch, vanilla's label stands upside down to the camera.
        let camera = f5_camera(2, 30.0, 60.0);
        let (up, _) = label_axes_in_view(&camera, 2, 27);
        assert!(up.y < 0.0, "{up:?}");
    }

    /// The label loop picks each label's angles through [`label_view`], with the label's key.
    #[test]
    fn the_label_loop_takes_each_labels_angles_from_label_view() {
        let driver = include_str!("../driver.rs");
        let labels = driver
            .split_once("self.nameplate_cache.begin_frame();")
            .expect("the nameplate loop")
            .1
            .split_once("mc_ui::nameplate::submit_cached(")
            .expect("the nameplate submission")
            .0;
        assert!(labels.contains("mods::x6_entities::label_view(vanilla_label_view, camera, key);"));
        assert!(labels.contains("view_yaw: label_view_yaw,"));
        assert!(labels.contains("view_pitch: label_view_pitch,"));
    }

    #[test]
    fn stuck_arrows_follow_the_two_switches() {
        let default = StuckArrows::default();
        assert!(default.visible(false) && !default.visible(true));
        let invisible_only = StuckArrows {
            shown: true,
            on_invisible: true,
        };
        assert!(invisible_only.visible(true));
        assert!(
            !invisible_only.visible(false),
            "invisible-only must not draw on visible players"
        );
        let default_on = StuckArrows {
            shown: true,
            on_invisible: false,
        };
        assert!(default_on.visible(false));
        assert!(
            !default_on.visible(true),
            "hidden on invisible players by default"
        );
        let off = StuckArrows {
            shown: false,
            on_invisible: true,
        };
        assert!(
            !off.visible(false) && !off.visible(true),
            "mod off hides every arrow"
        );
    }

    #[test]
    fn the_snapshot_reads_the_catalog_defaults() {
        let mut settings = ModSettings::new();
        let mut state = X6State::default();
        assert!(state.sync(&settings));
        assert!(
            !state.sync(&settings),
            "one u64 compare when nothing changed"
        );
        // Stuck Arrows is on by default, with arrows on invisible players hidden.
        assert!(state.arrows.visible(false));
        assert!(!state.arrows.visible(true));
        // Nametags and Hitboxes are off: vanilla labels, no boxes, F3+B untouched.
        assert!(state.nametags.style.is_vanilla());
        assert!(!state.nametags.own);
        assert!(!state.hitboxes.replaces_f3b());
        assert!(!state.hitboxes.active(true));

        settings.set_enabled("nametags", true);
        settings.set_enabled("hitboxes", true);
        assert!(state.sync(&settings));
        let style = state.nametags.style;
        assert!(style.text_shadow);
        assert!((style.background_alpha - 0.25).abs() < 1e-6);
        assert!((style.scale - 1.0).abs() < 1e-6);
        assert!(state.nametags.own);
        // Off by default, on with its option, never with the mod off.
        assert!(!state.always_mob_names());
        settings.set_bool("nametags", "always_mob_names", true);
        assert!(state.sync(&settings));
        assert!(state.always_mob_names());
        assert!(!state.health_colors());
        settings.set_bool("nametags", "health_colors", true);
        assert!(state.sync(&settings));
        assert!(state.health_colors());
        settings.set_enabled("nametags", false);
        assert!(state.sync(&settings));
        assert!(!state.always_mob_names(), "the mod's switch wins");
        assert!(!state.health_colors(), "the mod's switch wins");
        settings.set_enabled("nametags", true);
        assert!(state.sync(&settings));
        assert!(state.hitboxes.active(false), "Show: Always");
        assert!(state.hitboxes.replaces_f3b());
        assert!(state.hitboxes.players && !state.hitboxes.mobs);
        assert_eq!(state.hitboxes.color, [1.0; 4]);
        assert!((state.hitboxes.width - 2.0).abs() < 1e-6);

        settings.set_choice("hitboxes", "show", 1);
        assert!(state.sync(&settings));
        assert!(!state.hitboxes.active(false), "With F3+B: off until F3+B");
        assert!(state.hitboxes.active(true));
    }

    /// Your own label reads your max health; another player's reads their S20
    /// `generic.maxHealth`, 20 until one arrives.
    #[test]
    fn a_score_line_compares_with_its_own_players_max_health() {
        let mut max_healths = HashMap::new();
        let local = super::super::x9_aa::LOCAL_PLAYER_KEY;
        assert_eq!(below_name_max_health(&max_healths, 30.0, local), 30.0);
        assert_eq!(
            below_name_max_health(&max_healths, 30.0, 7),
            20.0,
            "no S20 yet"
        );
        max_healths.insert(7, 40.0);
        assert_eq!(below_name_max_health(&max_healths, 30.0, 7), 40.0);
        assert_eq!(
            below_name_max_health(&max_healths, 30.0, 8),
            20.0,
            "another player's"
        );
        max_healths.insert(local, 50.0);
        assert_eq!(
            below_name_max_health(&max_healths, 30.0, local),
            30.0,
            "your own label never reads another entity"
        );
    }

    #[test]
    fn the_look_vector_is_get_vector_for_rotation() {
        // Yaw 0 looks south (+Z), yaw 90 west (-X), pitch -90 straight up.
        let south = look_vector(0.0, 0.0);
        assert!(
            (south - Vec3::new(0.0, 0.0, 1.0)).length() < 1e-4,
            "{south:?}"
        );
        let west = look_vector(90.0, 0.0);
        assert!(
            (west - Vec3::new(-1.0, 0.0, 0.0)).length() < 1e-4,
            "{west:?}"
        );
        let up = look_vector(0.0, -90.0);
        assert!((up - Vec3::new(0.0, 1.0, 0.0)).length() < 1e-4, "{up:?}");
    }

    #[test]
    fn a_hitbox_is_a_box_an_eye_rect_and_a_look_line() {
        let mut phase = HitboxPhase::new();
        let all = Hitboxes {
            enabled: true,
            always: true,
            players: true,
            color: [1.0; 4],
            width: 3.0,
            eye: true,
            look: true,
            ..Hitboxes::default()
        };
        all.push(&mut phase, Vec3::ZERO, (0.6, 1.8), Some(1.62), Vec3::Z);
        assert_eq!(phase.segment_count(), 12 + 4 + 1);
        let look = phase.segments()[16];
        assert_eq!(look.color, LOOK_COLOR);
        assert!((look.a[1] - 1.62).abs() < 1e-6 && (look.b[2] - 2.0).abs() < 1e-6);
        assert!(phase.segments().iter().all(|s| (s.a[3] - 3.0).abs() < 1e-6));

        phase.begin();
        let bare = Hitboxes {
            eye: false,
            look: false,
            ..all
        };
        bare.push(&mut phase, Vec3::ZERO, (0.25, 0.25), None, Vec3::Z);
        assert_eq!(phase.segment_count(), 12, "a non-living box without extras");
    }
}

/// X15 (review L2): leaving the server empties the hitbox phase, so it stops drawing the last
/// world's boxes behind the menus.
#[cfg(test)]
mod x15_session_tests {
    use mc_render::RenderPhase;

    use super::super::x9_aa::tests::{join_world, offline_client};
    use super::*;

    #[test]
    fn leaving_the_world_empties_the_hitbox_phase() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let gpu = match Gpu::headless(64, 64, mc_render::GpuOptions::default()) {
            Ok(gpu) => gpu,
            Err(mc_render::RenderError::NoAdapter) => {
                eprintln!("SKIP: no wgpu adapter");
                return;
            }
            Err(error) => panic!("headless context: {error}"),
        };
        let mut list = PhaseList::new();
        let nameplates = Shared::new(NameplatePhase::new(&gpu));
        client.x6_install(&mut list, &nameplates);
        client.mods.settings.set_enabled("hitboxes", true);
        client.x6_sync();
        let (_to_game, _to_net) = join_world(&mut client);
        client.third_person_view = 1;
        let camera = Camera::default();
        let phase = client.x6.hitbox_phase.clone().expect("installed");

        // In a world, F5: your own box is drawn.
        client.x6_frame(&gpu, &camera, 0.0);
        assert!(phase.with(|p| p.enabled()), "your own box in F5");

        // Disconnected: the phase is emptied once and records nothing; the pipeline stays.
        client.session = None;
        client.x6_frame(&gpu, &camera, 0.0);
        assert!(
            !phase.with(|p| p.enabled()),
            "no stale boxes behind the menus"
        );
        assert!(!client.x6.hitboxes_drawn);
        assert!(
            phase.with(|p| p.has_gpu_resources()),
            "kept for the next world"
        );
        // Later frames without a world do nothing.
        client.x6_frame(&gpu, &camera, 0.0);
        assert!(!phase.with(|p| p.enabled()));
    }
}

/// Nametags' "Color scores by health" through the client: packets in, each label's line out
/// ([`X6State::below_name_scores`], as the driver calls it).
#[cfg(test)]
mod below_name_tests {
    use mc_protocol::play::s2c::{
        AttributeModifierOperation, AttributeModifierSnapshot, AttributePropertySnapshot,
        DisplayScoreboard, EntityProperties, ScoreboardObjective, ScoreboardObjectiveMode,
        ScoreboardRenderType, SpawnPlayer, UpdateScore, UpdateScoreAction,
    };
    use mc_protocol::play::S2CPlay;
    use mc_protocol::Angle;

    use super::super::x9_aa::tests::{join_world, offline_client};
    use super::super::x9_aa::LOCAL_PLAYER_KEY;
    use super::*;
    use crate::net::ToGame;

    /// java: `Potion.healthBoost`'s max health modifier (operation 0, +4 per level).
    const HEALTH_BOOST: u128 = 0x5D6F_0BA2_1186_46AC_B896_C61C_5CEE_99CC;

    fn spawn(entity_id: i32) -> S2CPlay {
        S2CPlay::SpawnPlayer(SpawnPlayer {
            entity_id,
            player_uuid: uuid::Uuid::from_u128(entity_id as u128),
            x: 8 * 32,
            y: 70 * 32,
            z: 12 * 32,
            yaw: Angle(0),
            pitch: Angle(0),
            current_item: 0,
            metadata: Vec::new(),
        })
    }

    /// S20 with a `generic.maxHealth` of `base_value`, plus Health Boost's `boost` when not 0.
    fn max_health(entity_id: i32, base_value: f64, boost: f64) -> S2CPlay {
        let modifiers = if boost == 0.0 {
            Vec::new()
        } else {
            vec![AttributeModifierSnapshot {
                uuid: uuid::Uuid::from_u128(HEALTH_BOOST),
                amount: boost,
                operation: AttributeModifierOperation::Add,
            }]
        };
        S2CPlay::EntityProperties(EntityProperties {
            entity_id,
            properties: vec![AttributePropertySnapshot {
                key: "generic.maxHealth".into(),
                base_value,
                modifiers,
            }],
        })
    }

    fn set_score(player: &str, value: i32) -> S2CPlay {
        S2CPlay::UpdateScore(UpdateScore {
            player_name: player.into(),
            objective_name: "hp".into(),
            action: UpdateScoreAction::Change { value },
        })
    }

    /// Off (the mod or the option), every line is vanilla's `points + " " + displayName`. On,
    /// the points take the color for their share of that player's own max health: from S20
    /// with its modifiers, clamped to 1,024 as vanilla clamps it, 20 without one, and yours for
    /// your own F5 label. A player ten blocks away or more, or any other entity, gets no line,
    /// and no zero row either.
    #[test]
    fn the_line_under_a_name_compares_with_that_players_max_health_only_while_on() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let (to_game, _to_net) = join_world(&mut client);
        let packets = [
            S2CPlay::ScoreboardObjective(ScoreboardObjective {
                objective_name: "hp".into(),
                mode: ScoreboardObjectiveMode::Create {
                    display_name: "HP".into(),
                    render_type: ScoreboardRenderType::Integer,
                },
            }),
            S2CPlay::DisplayScoreboard(DisplayScoreboard {
                position: 2,
                objective_name: "hp".into(),
            }),
            set_score("Rival", 19),
            set_score("Ava", 16),
            set_score("Tank", 1_000),
            set_score("Dev", 19),
            spawn(77),
            spawn(78),
            spawn(79),
            // Rival: 20 and Health Boost V's 20. Tank: 2,048, which vanilla clamps to 1,024.
            max_health(77, 20.0, 20.0),
            max_health(79, 2_048.0, 0.0),
            // You (`join_world`'s entity 27).
            max_health(27, 30.0, 0.0),
        ];
        for packet in packets {
            to_game.try_send(ToGame::Packet(packet)).expect("room");
        }
        client.poll();

        let labels: [(Option<&str>, f32, i32); 6] = [
            (Some("Rival"), 25.0, 77),
            (Some("Ava"), 25.0, 78),
            (Some("Tank"), 99.9, 79),
            (Some("Dev"), 0.0, LOCAL_PLAYER_KEY),
            (Some("Far"), 100.0, 80),
            (None, 4.0, 81),
        ];
        let lines = |client: &mut Client| {
            client.x6_sync();
            client.x6.below_name_scores(
                client.session.as_mut(),
                &client.wither_max_health,
                labels.iter().copied(),
            )
        };
        let owned = |lines: [Option<&str>; 6]| lines.map(|line| line.map(str::to_owned));
        let vanilla = owned([
            Some("19 HP"),
            Some("16 HP"),
            Some("1000 HP"),
            Some("19 HP"),
            None,
            None,
        ]);
        assert_eq!(lines(&mut client), vanilla, "the mod off");
        client.mods.settings.set_enabled("nametags", true);
        assert_eq!(lines(&mut client), vanilla, "the option off");

        client
            .mods
            .settings
            .set_bool("nametags", mc_mods::mods::nametags::HEALTH_COLORS, true);
        let colored = owned([
            // 19 of 40: gold, above a quarter.
            Some("\u{a7}619\u{a7}r HP"),
            // 16 of 20 (no S20): green, above three quarters.
            Some("\u{a7}a16\u{a7}r HP"),
            // 1,000 of 1,024: green (of 2,048 it would be gold).
            Some("\u{a7}a1000\u{a7}r HP"),
            // 19 of your 30: yellow, above half.
            Some("\u{a7}e19\u{a7}r HP"),
            None,
            None,
        ]);
        assert_eq!(lines(&mut client), colored, "on");

        client.mods.settings.set_enabled("nametags", false);
        assert_eq!(lines(&mut client), vanilla, "the mod's switch wins");
        let board = &client.session.as_ref().expect("joined").state().scoreboard;
        assert_eq!(board.score("Far", "hp"), None, "no lookup past ten blocks");
    }
}
