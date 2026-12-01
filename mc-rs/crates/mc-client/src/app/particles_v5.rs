//! The particle range gate of a 1.7.10 session.
//!
//! Every 1.7.10 `World.spawnParticle` (a server's `S2A`, an explosion's debris, the client's own
//! effects) ends in java17 `RenderGlobal.doSpawnParticle` (`client/renderer/RenderGlobal.java:
//! 1836-1880`). It skips a particle more than 16 blocks from `renderViewEntity.posY`, which for
//! the 1.7.10 player is its eye, and lets only `hugeexplosion`, `largeexplode` and
//! `fireworksSpark` past that check and the particle setting ([`mc_data::v5::ignores_range_v5`]).
//! java18's `RenderGlobal.spawnEntityFX` (`:2069-2098`) measures from the feet and lets past its
//! type table's `explode`, `largeexplode`, `hugeexplosion` and `mobappearance` and a packet's
//! long-distance flag. So a 1.7.10 session culls an `explode` (an explosion's debris, a mob's
//! death puff) at 16 blocks and never culls a firework's trail, and its 16 blocks reach 1.62
//! higher. Both versions draw the particle setting's coin first, for every particle.
//!
//! The 1.8.9 gates ask here first: the driver's `S2A` and `S27` events, the client's own effects
//! (`app/particles.rs`), and the per-tick entity and wither particles, whose types neither version
//! exempts, so they only take the origin.
//!
//! The pickup particle's target is here too: 1.7.10 flies a collected item to a different height
//! ([`Client::pickup_lift_v5`]). So is the rain's way past the gate: java17 adds its rain drops
//! straight to the effect renderer ([`Client::add_rain_particle_v5`]).

use mc_math::DVec3;
use mc_physics::v5::PLAYER_Y_OFFSET;
use mc_protocol::play::s2c;
use mc_render::particle::{packet, ParticleDensity};
use mc_world::world::AmbientParticleEffect;

use super::driver::Client;
use super::particles::{to_render_packet, AtlasIcons};
use crate::session::Session;

impl Session {
    /// Where a 1.7.10 session measures particle distances from: the player's `posY`, its eye
    /// ([`mc_physics::prediction::Predictor::entity_position`]). 1.7.10 has no other
    /// render-view entity (`Minecraft.renderViewEntity` is always `thePlayer`, java17
    /// `client/Minecraft.java:2170`, `:2219`). A player not yet made the 1.7.10 one stands with
    /// its eye `yOffset` above its feet. `None` for a 1.8.9 session, whose sites keep their own
    /// origin.
    #[must_use]
    pub(crate) fn particle_origin_v5(&self) -> Option<DVec3> {
        if !self.version().is_1_7_10() {
            return None;
        }
        let predictor = self.predictor()?;
        if predictor.v5().is_some() {
            return Some(predictor.entity_position());
        }
        let feet = predictor.state.pos;
        Some(DVec3::new(
            feet.x,
            feet.y + f64::from(PLAYER_Y_OFFSET),
            feet.z,
        ))
    }
}

impl Client {
    /// java17 `NHPC.handleParticles` (`client/network/NetHandlerPlayClient.java:1580-1602`) for
    /// an `S2A` of a 1.7.10 session: the 1.8.9 spawn, from the eye, with 1.7.10's exemptions.
    /// `false` (nothing done) for a 1.8.9 session.
    pub(crate) fn react_to_particles_v5(&mut self, particles: &s2c::Particles) -> bool {
        let Some(session) = self.session.as_ref() else {
            return false;
        };
        let Some(origin) = session.particle_origin_v5() else {
            return false;
        };
        self.particles
            .set_density(ParticleDensity::from_raw(self.settings.particles));
        packet::apply_with_range(
            &mut self.particles,
            &session.state().world,
            origin,
            &to_render_packet(particles),
            mc_data::v5::ignores_range_v5(particles.particle_id),
            &AtlasIcons,
        );
        true
    }

    /// The particles of an `S27` in a 1.7.10 session: `Explosion.doExplosionB(true)` builds
    /// java18's burst (java17 `world/Explosion.java:154-210`), measured from the eye and with its
    /// `explode` debris gated like any other particle. `false` (nothing done) for a 1.8.9
    /// session.
    pub(crate) fn explosion_particles_v5(&mut self, explosion: &s2c::Explosion) -> bool {
        let Some(session) = self.session.as_ref() else {
            return false;
        };
        let Some(origin) = session.particle_origin_v5() else {
            return false;
        };
        let affected = crate::sync::dispatch::explosion_affected_positions(explosion);
        self.particles
            .set_density(ParticleDensity::from_raw(self.settings.particles));
        self.particles.spawn_explosion_effects_ranged(
            &session.state().world,
            origin,
            DVec3::new(explosion.x, explosion.y, explosion.z),
            explosion.strength,
            &affected,
            mc_data::v5::ignores_range_v5,
        );
        true
    }

    /// How far above the collector's feet a 1.7.10 session's pickup particle flies: java17
    /// `NHPC.handleCollectItem` (`client/network/NetHandlerPlayClient.java:658-682`) gives
    /// `EntityPickupFX` a `yOffs` of `-0.5F` (java18: `0.5F`) above the collector's `posY`
    /// (`EntityPickupFX.renderParticle`), which in 1.7.10 is the player's eye and any other
    /// entity's box bottom plus its `yOffset` (a sleeper's 0.2). The collector is java17's: the
    /// packet's living entity, else the player. `None` for a 1.8.9 session.
    pub(crate) fn pickup_lift_v5(&self, collector_id: i32) -> Option<f64> {
        const Y_OFFS: f64 = -0.5;
        let session = self.session.as_ref()?;
        if !session.version().is_1_7_10() {
            return None;
        }
        let state = session.state();
        let remote = state
            .entities
            .get_loaded(collector_id)
            .filter(|tracked| collector_id != state.local.entity_id && tracked.kind.is_living());
        let pos_y_above_feet = match remote {
            Some(tracked) => crate::sync::entities::tracker_v5::current_y_offset_v5(tracked),
            None => {
                let origin = session.particle_origin_v5()?;
                let feet = session.predictor()?.state.pos;
                origin.y - feet.y
            }
        };
        Some(pos_y_above_feet + Y_OFFS)
    }

    /// One rain drop or lava smoke of a 1.7.10 session's rain pass. java17
    /// `EntityRenderer.addRainParticles` (`client/renderer/EntityRenderer.java:1358-1430`) adds
    /// them with `EffectRenderer.addEffect` (`:1406`, `:1419`): no 16-block cull and no
    /// particle-setting coin (the setting only halves or zeroes the pass's count, `:1382-1389`).
    /// java18 spawns them through `World.spawnParticle` (`:1556`, `:1570`), gated like any
    /// particle. Here the drop goes through the shared spawn with the range check off: that path
    /// still draws the particle setting's coin from the particle system's own random source
    /// (java17 draws nothing here), which changes no drop, as every one is kept.
    pub(crate) fn add_rain_particle_v5(&mut self, particle: &AmbientParticleEffect) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        // An ignored range passes the gate whatever the distance and the setting.
        packet::spawn_one_with(
            &mut self.particles,
            &session.state().world,
            particle.position,
            particle.particle_id,
            true,
            particle.position,
            particle.velocity,
            &[],
            &AtlasIcons,
            |_| {},
        );
    }
}

#[cfg(test)]
mod tests {
    use mc_protocol::connection::LoginOutcome;
    use mc_protocol::play::S2CPlay;
    use mc_protocol::v5::{s2c as s2c5, S2CPlay5};
    use mc_render::particle::packet::{EXPLOSION_NORMAL, FIREWORKS_SPARK, FLAME};
    use mc_version::GameVersion;

    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};
    use crate::net::{NetHandle, ToGame};
    use crate::session::JoinSettings;
    use crate::sync::ClientEvent;

    /// The player's feet in every test.
    const FEET: DVec3 = DVec3::new(0.5, 64.0, 0.5);

    /// A client on the real assets with a `version` session past `S01`, its player's feet at
    /// [`FEET`]. `None` (skip) without the vanilla jar.
    fn client_with_player(version: GameVersion) -> Option<(Client, tempfile::TempDir)> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout");
            return None;
        }
        let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        let (handle, to_game, _to_net) = NetHandle::new_pair();
        client.session = Some(Session::with_version(
            handle,
            JoinSettings::default(),
            version,
        ));
        to_game
            .try_send(ToGame::Connected(LoginOutcome {
                uuid: uuid::Uuid::from_u128(7),
                username: "Dev".to_owned(),
                compression_threshold: None,
                encrypted: false,
            }))
            .expect("room");
        let join = match version {
            GameVersion::V1_7_10 => {
                ToGame::PacketV5(Box::new(S2CPlay5::JoinGame(s2c5::JoinGame {
                    entity_id: 27,
                    hardcore_mode: false,
                    game_mode: 0,
                    dimension: 0,
                    difficulty: 2,
                    max_players: 20,
                    level_type: "flat".to_owned(),
                })))
            }
            GameVersion::V1_8_9 => ToGame::Packet(S2CPlay::JoinGame(s2c::JoinGame {
                entity_id: 27,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 2,
                max_players: 20,
                level_type: "flat".to_owned(),
                reduced_debug_info: false,
            })),
        };
        to_game.try_send(join).expect("room");
        client.poll_in_place();
        let session = client.session.as_mut().expect("session");
        while session.apply_next_v5(&mut Vec::new()) {}
        let predictor = session.predictor_mut().expect("the join placed a player");
        let eye = FEET.y + f64::from(PLAYER_Y_OFFSET);
        if !predictor.set_position_v5(FEET.x, eye, FEET.z) {
            predictor.state.pos = FEET;
        }
        Some((client, dir))
    }

    /// One `S2A` with no scatter, as both dispatches deliver it (the 1.7.10 one sets no
    /// long-distance flag a 1.7.10 server could not send).
    fn particle(particle_id: i32, at: DVec3) -> ClientEvent {
        ClientEvent::Particles(Box::new(s2c::Particles {
            particle_id,
            long_distance: false,
            x: at.x as f32,
            y: at.y as f32,
            z: at.z as f32,
            offset_x: 0.0,
            offset_y: 0.0,
            offset_z: 0.0,
            particle_speed: 0.0,
            particle_count: 0,
            extra_data: Vec::new(),
        }))
    }

    /// The particles one event or spawn added.
    fn added(client: &mut Client, spawn: impl FnOnce(&mut Client)) -> usize {
        let before = client.particles.len();
        spawn(client);
        client.particles.len() - before
    }

    /// java17 `RenderGlobal.doSpawnParticle` for a server's particles: 16 blocks from the eye
    /// (a flame 16.5 above the feet shows, one 15.5 below does not), `explode` culled and
    /// `fireworksSpark` exempt beyond them. java18 (the control) measures from the feet and
    /// exempts `explode`, not `fireworksSpark`.
    #[test]
    fn a_1_7_10_server_particle_is_culled_from_the_eye_with_1_7_10_exemptions() {
        let far = FEET + DVec3::new(17.0, 0.0, 0.0);
        let above = FEET + DVec3::new(0.0, 16.5, 0.0);
        let below = FEET + DVec3::new(0.0, -15.5, 0.0);
        for (version, shown) in [
            (GameVersion::V1_7_10, [0, 1, 1, 0]),
            (GameVersion::V1_8_9, [1, 0, 0, 1]),
        ] {
            let Some((mut client, _dir)) = client_with_player(version) else {
                return;
            };
            let cases = [
                (EXPLOSION_NORMAL, far),
                (FIREWORKS_SPARK, far),
                (FLAME, above),
                (FLAME, below),
            ];
            for ((id, at), shown) in cases.into_iter().zip(shown) {
                let count = added(&mut client, |client| client.react(&particle(id, at)));
                assert_eq!(count, shown, "{version}: particle {id} at {at:?}");
            }
        }
    }

    /// The client's own particles go through the same 1.7.10 gate (java17: every
    /// `World.spawnParticle` reaches `doSpawnParticle`).
    #[test]
    fn a_1_7_10_client_particle_is_culled_from_the_eye_with_1_7_10_exemptions() {
        let far = FEET + DVec3::new(17.0, 0.0, 0.0);
        let above = FEET + DVec3::new(0.0, 16.5, 0.0);
        for (version, shown) in [
            (GameVersion::V1_7_10, [0, 1, 1]),
            (GameVersion::V1_8_9, [1, 0, 0]),
        ] {
            let Some((mut client, _dir)) = client_with_player(version) else {
                return;
            };
            let cases = [
                (EXPLOSION_NORMAL, far),
                (FIREWORKS_SPARK, far),
                (FLAME, above),
            ];
            for ((id, at), shown) in cases.into_iter().zip(shown) {
                let count = added(&mut client, |client| {
                    client.spawn_effect_particle(id, at, DVec3::ZERO, &[]);
                });
                assert_eq!(count, shown, "{version}: particle {id} at {at:?}");
            }
        }
    }

    /// An `S27` 20 blocks away: java17's burst keeps its exempt `largeexplode` but culls the
    /// `explode` debris and the smoke; java18 (the control) keeps the debris too.
    #[test]
    fn a_far_1_7_10_explosion_keeps_only_its_fireball() {
        for (version, shown) in [(GameVersion::V1_7_10, 1), (GameVersion::V1_8_9, 2)] {
            let Some((mut client, _dir)) = client_with_player(version) else {
                return;
            };
            let explosion = ClientEvent::Explosion(Box::new(s2c::Explosion {
                x: 20.5,
                y: 64.0,
                z: 0.5,
                strength: 1.0,
                affected_blocks: vec![s2c::ExplosionAffectedBlock {
                    dx: 0,
                    dy: 0,
                    dz: 0,
                }],
                motion_x: 0.0,
                motion_y: 0.0,
                motion_z: 0.0,
            }));
            let count = added(&mut client, |client| client.react(&explosion));
            assert_eq!(count, shown, "{version}");
        }
    }

    /// java17 flies a collected item to the collector's `posY - 0.5F` (java18 `posY + 0.5F`, the
    /// control, which needs no lift from here): for the 1.7.10 player 1.12 above its feet (its
    /// eye less 0.5), for a remote player 0.5 below them.
    #[test]
    fn a_1_7_10_pickup_flies_half_a_block_below_the_collectors_pos_y() {
        use crate::sync::entities::TrackedKind;
        use mc_world::entity::Metadata;

        for version in GameVersion::ALL {
            let Some((mut client, _dir)) = client_with_player(version) else {
                return;
            };
            {
                let state = client.session.as_mut().expect("session").state_mut();
                state.world.load_empty_chunk(mc_math::ChunkPos::new(0, 0));
                state.entities.spawn(
                    &mut state.world,
                    40,
                    TrackedKind::Player,
                    Some(uuid::Uuid::from_u128(40)),
                    [32, 64 * 32, 32],
                    0.0,
                    0.0,
                    DVec3::ZERO,
                    Metadata::new(),
                );
            }
            let local = client.pickup_lift_v5(27);
            let remote = client.pickup_lift_v5(40);
            if version.is_1_7_10() {
                let eye_less_half = f64::from(PLAYER_Y_OFFSET) - 0.5;
                assert!(local.is_some_and(|lift| (lift - eye_less_half).abs() < 1e-9));
                assert_eq!(remote, Some(-0.5));
            } else {
                assert_eq!((local, remote), (None, None));
            }
        }
    }

    /// The origin is the 1.7.10 player's eye; a 1.8.9 session has none of its own here.
    #[test]
    fn the_origin_is_the_1_7_10_eye() {
        for version in GameVersion::ALL {
            let Some((client, _dir)) = client_with_player(version) else {
                return;
            };
            let origin = client
                .session
                .as_ref()
                .and_then(Session::particle_origin_v5);
            let eye = DVec3::new(FEET.x, FEET.y + f64::from(PLAYER_Y_OFFSET), FEET.z);
            let expected = version.is_1_7_10().then_some(eye);
            assert_eq!(origin, expected, "{version}");
        }
    }
}
