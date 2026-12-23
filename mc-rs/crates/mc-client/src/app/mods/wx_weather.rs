//! The Weather Changer (`weather_changer`) and the realistic rain and snow of the Classic, Dreamy
//! and Ray Traced packs: the client half.
//!
//! # Weather Changer
//!
//! The mod replaces the rain and thunder strengths the renderer reads, at every place vanilla
//! 1.8.9 reads `World.getRainStrength`/`getThunderStrength` for something you see or hear: the
//! sky, fog and light ([`Client::mod_display_weather`] at the three `SkyEnvironment` builds), the
//! rain and snow curtain ([`Client::mod_display_rain`], [`Client::mod_weather_columns`]), the rain
//! splashes and rain sound ([`Client::mod_splash_rain`]) and the drips under leaves
//! ([`Client::mod_display_raining`]). The session's weather is never touched, so nothing is sent
//! and the game's rules (rain putting a burning player out) keep following the server. Snow makes
//! every column snow, so there are no splashes, rain sound or drips. Thunder adds, now and then,
//! a lightning strike somewhere around you ([`Client::wx_tick`]), as the server's would look and
//! sound, seen and heard only here.
//!
//! # Realistic rain and snow
//!
//! While Classic, Dreamy or Ray Traced runs, `mc_render::shaderpack::weather` draws the rain and
//! snow, and vanilla's curtain is skipped (lightning bolts and the world border still draw). Ray
//! Traced also leaves out vanilla's splash particles ([`Client::wx_own_splashes`]): its own are
//! lit like the world around them. With no pack on the curtain is vanilla's, untouched.
//!
//! Cost with the mod off and no pack on: one `u64` compare and one `Option` read per hook, and
//! one `Option` test per frame.

use std::cell::Cell;

use mc_mods::mods::weather_changer::{self, ShownWeather};
use mc_mods::ModSettings;
use mc_render::shaderpack::weather::{PackWeather, WeatherInputs, SURFACE_ORDER};
use mc_render::shaderpack::{order, PackId, ShaderCore};
use mc_render::sky::{ColumnEnvironment, WorldColumns};
use mc_render::{Gpu, PhaseList};

use super::super::Client;

/// The mod's id.
const ID: &str = "weather_changer";
/// Client-side lightning during Thunder: the chance of a strike per tick at full intensity (one
/// every fifteen seconds on average, about what a player sees in a vanilla storm).
const STRIKE_CHANCE: f64 = 1.0 / 300.0;
/// Client-side strikes land this far away, in blocks: in sight, never on top of anyone.
const STRIKE_DISTANCE: std::ops::Range<f64> = 32.0..96.0;

/// The Weather Changer's settings and the packs' weather.
pub(crate) struct WxState {
    /// The settings generation the snapshot was read at; `0` = never (the store starts at 1).
    seen: Cell<u64>,
    /// The weather shown: `None` while the mod is off or on Server.
    shown: Cell<Option<ShownWeather>>,
    /// Thunder's client-side lightning is on.
    lightning: Cell<bool>,
    /// The weather the renderer was last handed (a change re-syncs it at once).
    applied: Option<ShownWeather>,
    /// The packs' rain and snow, once installed.
    pack: Option<PackWeather>,
    /// The packs' rain and snow were on last frame (they may hold GPU memory or hide the
    /// curtain): one more frame turns them off.
    pack_on: bool,
    /// The client-side lightning's random stream.
    strikes: mc_math::JavaRandom,
}

impl Default for WxState {
    fn default() -> Self {
        WxState {
            seen: Cell::new(0),
            shown: Cell::new(None),
            lightning: Cell::new(true),
            applied: None,
            pack: None,
            pack_on: false,
            strikes: mc_math::JavaRandom::new(0x0057_4541_5448_4552),
        }
    }
}

impl WxState {
    /// Re-read the settings if they changed since the last call. While nothing changed (and so
    /// with the mod off), this compare is the whole cost.
    fn sync(&self, s: &ModSettings) {
        let generation = s.generation();
        if self.seen.get() == generation {
            return;
        }
        self.seen.set(generation);
        self.shown.set(s.enabled(ID).then(|| shown(s)).flatten());
        self.lightning.set(s.bool(ID, weather_changer::LIGHTNING));
    }
}

/// The weather the settings ask for (`None`: the server's).
fn shown(s: &ModSettings) -> Option<ShownWeather> {
    weather_changer::shown_weather(
        s.choice(ID, weather_changer::WEATHER),
        s.f32(ID, weather_changer::INTENSITY),
    )
}

/// The Weather Changer's Snow: every column snows, whatever its biome.
pub(crate) struct SnowEverywhere<'w>(pub(crate) WorldColumns<'w>);

impl ColumnEnvironment for SnowEverywhere<'_> {
    fn temperature_at(&self, x: i32, y: i32, z: i32) -> f32 {
        self.0.temperature_at(x, y, z)
    }

    fn snows_at(&self, _x: i32, _y: i32, _z: i32) -> bool {
        true
    }

    fn precipitation_height(&self, x: i32, z: i32) -> i32 {
        self.0.precipitation_height(x, z)
    }

    fn light_at(&self, x: i32, y: i32, z: i32) -> u8 {
        self.0.light_at(x, y, z)
    }

    fn has_precipitation(&self, _x: i32, _z: i32) -> bool {
        true
    }
}

/// The columns the rain and snow curtain is built from: the world's, or snow everywhere.
pub(crate) enum WeatherColumns<'w> {
    /// The world's biomes decide (vanilla).
    World(WorldColumns<'w>),
    /// The Weather Changer's Snow.
    Snow(SnowEverywhere<'w>),
}

impl ColumnEnvironment for WeatherColumns<'_> {
    fn temperature_at(&self, x: i32, y: i32, z: i32) -> f32 {
        match self {
            WeatherColumns::World(c) => c.temperature_at(x, y, z),
            WeatherColumns::Snow(c) => c.temperature_at(x, y, z),
        }
    }

    fn snows_at(&self, x: i32, y: i32, z: i32) -> bool {
        match self {
            WeatherColumns::World(c) => c.snows_at(x, y, z),
            WeatherColumns::Snow(c) => c.snows_at(x, y, z),
        }
    }

    fn precipitation_height(&self, x: i32, z: i32) -> i32 {
        match self {
            WeatherColumns::World(c) => c.precipitation_height(x, z),
            WeatherColumns::Snow(c) => c.precipitation_height(x, z),
        }
    }

    fn light_at(&self, x: i32, y: i32, z: i32) -> u8 {
        match self {
            WeatherColumns::World(c) => c.light_at(x, y, z),
            WeatherColumns::Snow(c) => c.light_at(x, y, z),
        }
    }

    fn has_precipitation(&self, x: i32, z: i32) -> bool {
        match self {
            WeatherColumns::World(c) => c.has_precipitation(x, z),
            WeatherColumns::Snow(c) => c.has_precipitation(x, z),
        }
    }
}

impl Client {
    /// The snapshot, refreshed if the settings moved.
    fn wx_synced(&self) -> &WxState {
        self.wx.sync(&self.mods.settings);
        &self.wx
    }

    /// The Weather Changer's weather, `None` while it is off or on Server, and in the Nether
    /// and the End: weather is the Overworld's (a vanilla server never sends rain there, so the
    /// fog and sky keep the server's values).
    pub(crate) fn mod_shown_weather(&self) -> Option<ShownWeather> {
        let shown = self.wx_synced().shown.get()?;
        let elsewhere = self
            .session
            .as_ref()
            .is_some_and(|session| matches!(session.state().local.dimension, -1 | 1));
        (!elsewhere).then_some(shown)
    }

    /// Weather Changer, at the three `SkyEnvironment` builds: the rain and (rain-weighted)
    /// thunder the sky, fog, clouds, stars and lightmap render with. Off: the server's, exactly
    /// as `Environment::effective_thunder_strength` gives it.
    pub(crate) fn mod_display_weather(
        &self,
        env: &crate::sync::env::Environment,
    ) -> mc_render::sky::Weather {
        let (rain_strength, thunder_strength) = match self.mod_shown_weather() {
            None => (env.rain_strength, env.effective_thunder_strength()),
            Some(shown) => (shown.rain, shown.effective_thunder()),
        };
        mc_render::sky::Weather {
            rain_strength,
            thunder_strength,
            last_lightning_bolt: self.last_lightning_bolt,
        }
    }

    /// Weather Changer: the rain strength the rain and snow curtain is built with. Off: `server`.
    pub(crate) fn mod_display_rain(&self, server: f32) -> f32 {
        self.mod_shown_weather().map_or(server, |shown| shown.rain)
    }

    /// Weather Changer: the rain strength `addRainParticles` (the splashes and the rain sound)
    /// runs with. Snow has no splashes and no rain sound, so `0`. Off: `server`.
    pub(crate) fn mod_splash_rain(&self, server: f32) -> f32 {
        match self.mod_shown_weather() {
            None => server,
            Some(shown) if shown.snow_everywhere => 0.0,
            Some(shown) => shown.rain,
        }
    }

    /// Weather Changer: vanilla's client-side `World.isRaining()` for the drips under leaves.
    /// Snow: no drips. Off: `server`.
    pub(crate) fn mod_display_raining(&self, server: bool) -> bool {
        match self.mod_shown_weather() {
            None => server,
            Some(shown) => !shown.snow_everywhere && shown.is_raining(),
        }
    }

    /// Weather Changer: the columns the rain and snow curtain is built from. Snow: snow in every
    /// column. Otherwise (and off): the world's.
    pub(crate) fn mod_weather_columns<'w>(&self, world: &'w mc_world::World) -> WeatherColumns<'w> {
        match self.mod_shown_weather() {
            Some(shown) if shown.snow_everywhere => {
                WeatherColumns::Snow(SnowEverywhere(WorldColumns(world)))
            }
            _ => WeatherColumns::World(WorldColumns(world)),
        }
    }

    /// In `install_shader_packs`: the packs' rain and snow phases, on the shared
    /// core. Runs from `Client::install`, so also after a resource-pack reload, which rebuilds
    /// every phase.
    pub(crate) fn install_wx_weather(&mut self, phases: &mut PhaseList, core: &ShaderCore) {
        let weather = PackWeather::new(core.clone());
        let (surface, precipitation) = weather.phases();
        phases.insert(SURFACE_ORDER, Box::new(surface));
        phases.insert(order::WORLD, Box::new(precipitation));
        self.wx.pack = Some(weather);
    }

    /// After the shader packs' frame: a Weather Changer change reaches the
    /// renderer at once (not at the next tick), and the packs' rain and snow get this frame's
    /// weather. With the mod off and no pack on: a `u64` compare and three field reads.
    pub(crate) fn wx_frame(&mut self, gpu: &Gpu) {
        let shown = self.mod_shown_weather();
        if shown != self.wx.applied {
            self.wx.applied = shown;
            // The curtain's cache key does not hold the mod's weather: build it again.
            self.precip_key = None;
            self.sync_environment();
        }
        let Some(weather) = self.wx.pack.clone() else {
            return;
        };
        // No pack with its own rain running, and nothing left on from the last frame: nothing to
        // do.
        let core = self.tw_shaders.core();
        let wanted = matches!(core.running(), Some(PackId::Classic | PackId::Dreamy))
            || core.running_ray_tracing().is_some_and(|rt| rt.real_rain);
        if !wanted && !self.wx.pack_on {
            return;
        }
        let replaces = match self.session.as_ref() {
            None => weather.frame(gpu, None, WeatherInputs::default()),
            Some(session) => {
                let display = self.mod_display_weather(&session.state().env);
                let inputs = WeatherInputs {
                    rain: display.rain_strength,
                    thunder: display.thunder_strength,
                    snow_everywhere: shown.is_some_and(|shown| shown.snow_everywhere),
                    seconds: self.render_clock().seconds,
                };
                weather.frame(gpu, Some(&session.state().world), inputs)
            }
        };
        self.wx_hide_curtain(replaces);
        self.wx.pack_on = replaces || weather.allocated();
    }

    /// Whether vanilla's splash particles are left out: the ray traced pack draws its own.
    pub(crate) fn wx_own_splashes(&self) -> bool {
        let rt = self.tw_shaders.core().running_ray_tracing();
        self.wx.pack_on && rt.is_some_and(|rt| rt.real_rain)
    }

    /// Vanilla's curtain steps aside while a pack draws the rain and snow. Set every frame, so a
    /// phase rebuilt by a resource-pack reload never keeps a stale value.
    fn wx_hide_curtain(&self, hidden: bool) {
        if let Some(render) = &self.render {
            render
                .weather
                .with(|phase| phase.set_precipitation_hidden(hidden));
        }
    }

    /// Thunder's client-side lightning. Now and then a strike lands 32 to 96
    /// blocks away where it could rain, with vanilla's bolt, flash and thunder (the sounds the
    /// server would send for its own bolt), for you alone. Never in a replay, which shows only
    /// what was recorded.
    pub(crate) fn wx_tick(&mut self) {
        let Some(shown) = self.mod_shown_weather() else {
            return;
        };
        let storm = shown.effective_thunder();
        if !self.wx.lightning.get() || storm <= 0.0 || shown.snow_everywhere {
            return;
        }
        if self.render_clock().replay {
            return;
        }
        let chance = STRIKE_CHANCE * f64::from(storm);
        if self.wx.strikes.next_f64() >= chance {
            return;
        }
        let angle = self.wx.strikes.next_f64() * std::f64::consts::TAU;
        let distance = STRIKE_DISTANCE.start
            + self.wx.strikes.next_f64() * (STRIKE_DISTANCE.end - STRIKE_DISTANCE.start);
        let vertex = self.wx.strikes.next_i64();
        let living = self.wx.strikes.next_i32_bound(3) + 1;
        let thunder_pitch = 0.8 + self.wx.strikes.next_f32() * 0.2;
        let explosion_pitch = 0.5 + self.wx.strikes.next_f32() * 0.2;
        let Some(position) = self.session.as_ref().and_then(|session| {
            // The Nether (-1) and the End (1) have no weather.
            if !matches!(session.phase(), crate::session::Phase::Playing)
                || matches!(session.state().local.dimension, -1 | 1)
            {
                return None;
            }
            let eye = session.predictor()?.state.pos;
            let x = (eye.x + angle.cos() * distance).floor() as i32;
            let z = (eye.z + angle.sin() * distance).floor() as i32;
            let world = &session.state().world;
            // vanilla's `World.canLightningStrike`: only where it could rain, on the top of the
            // column, in a loaded chunk.
            if !world.is_chunk_loaded(mc_math::ChunkPos::new(x >> 4, z >> 4)) {
                return None;
            }
            let top = world.precipitation_height(x, z).max(0);
            world
                .is_raining_at(mc_math::BlockPos::new(x, top, z), true)
                .then(|| mc_math::DVec3::new(f64::from(x), f64::from(top), f64::from(z)))
        }) else {
            return;
        };
        self.play_sound(mc_audio::PlayRequest::at(
            mc_assets::ResourceLocation::minecraft("ambient.weather.thunder"),
            10_000.0,
            thunder_pitch,
            position,
        ));
        self.play_sound(mc_audio::PlayRequest::at(
            mc_assets::ResourceLocation::minecraft("random.explode"),
            2.0,
            explosion_pitch,
            position,
        ));
        if let Some(render) = &self.render {
            let bolt = mc_render::sky::LightningStrike {
                position,
                bolt_vertex: vertex,
            };
            let random = mc_math::JavaRandom::new(vertex);
            render.weather.with(|phase| {
                phase.add_lightning_strike_with_entity_random(bolt, living, random);
            });
        }
        // java: `EntityLightningBolt`'s first update, `worldObj.setLastLightningBolt(2)`.
        self.last_lightning_bolt = 2;
    }

    /// Whether the packs' weather holds GPU resources (tests: off must hold none).
    pub fn pack_weather_allocated(&self) -> bool {
        self.wx.pack.as_ref().is_some_and(PackWeather::allocated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_mods::mods::weather_changer::{CLEAR, INTENSITY, RAIN, SERVER, SNOW, THUNDER, WEATHER};

    #[test]
    fn the_snapshot_is_read_once_per_generation_and_off_is_the_servers_weather() {
        let mut settings = ModSettings::new();
        let state = WxState::default();
        state.sync(&settings);
        assert_eq!(state.shown.get(), None, "off by default");
        settings.set_enabled(ID, true);
        state.sync(&settings);
        assert_eq!(state.shown.get(), None, "on, Server by default");
        settings.set_choice(ID, WEATHER, THUNDER);
        settings.set_f32(ID, INTENSITY, 50.0);
        state.sync(&settings);
        let storm = state.shown.get().expect("Thunder");
        assert_eq!((storm.rain, storm.thunder), (0.5, 1.0));
        // An unchanged generation never re-reads: a stale value proves the early return.
        state.shown.set(None);
        state.sync(&settings);
        assert_eq!(state.shown.get(), None);
        settings.set_choice(ID, WEATHER, SNOW);
        state.sync(&settings);
        assert!(state.shown.get().is_some_and(|s| s.snow_everywhere));
        settings.set_enabled(ID, false);
        state.sync(&settings);
        assert_eq!(state.shown.get(), None, "off again: the server's");
        assert_eq!(weather_changer::WEATHER_CHOICES[SERVER], "Server");
        assert_eq!(weather_changer::WEATHER_CHOICES[CLEAR], "Clear");
        assert_eq!(weather_changer::WEATHER_CHOICES[RAIN], "Rain");
    }

    /// A one-section stone column with a chosen biome, built through a real chunk packet.
    fn stone_world(biome: u8) -> mc_world::World {
        let mut world = mc_world::World::new();
        let len = mc_world::expected_chunk_data_len(0b1, true, true);
        let mut payload = vec![0u8; len];
        for cell in 0..4096 {
            payload[cell * 2] = 16;
        }
        for b in payload[len - 256..].iter_mut() {
            *b = biome;
        }
        world
            .apply_chunk_data(mc_math::ChunkPos::new(0, 0), true, 0b1, &payload)
            .expect("well-formed payload");
        world
    }

    #[test]
    fn snow_everywhere_snows_in_deserts_and_plains_alike() {
        // Desert (2) has no precipitation; Plains (1) rains.
        for biome in [2u8, 1] {
            let world = stone_world(biome);
            let vanilla = WorldColumns(&world);
            let snow = WeatherColumns::Snow(SnowEverywhere(WorldColumns(&world)));
            assert!(snow.has_precipitation(3, 3), "biome {biome}");
            assert!(snow.snows_at(3, 70, 3), "biome {biome}");
            assert_eq!(
                snow.precipitation_height(3, 3),
                vanilla.precipitation_height(3, 3)
            );
            assert_eq!(snow.light_at(3, 20, 3), vanilla.light_at(3, 20, 3));
            let world_columns = WeatherColumns::World(WorldColumns(&world));
            assert_eq!(
                world_columns.has_precipitation(3, 3),
                vanilla.has_precipitation(3, 3)
            );
            assert_eq!(world_columns.snows_at(3, 70, 3), vanilla.snows_at(3, 70, 3));
        }
        // The curtain built from it is all snow.
        let world = stone_world(1);
        let columns = mc_render::sky::build_columns(
            &WeatherColumns::Snow(SnowEverywhere(WorldColumns(&world))),
            mc_math::DVec3::new(8.5, 20.0, 8.5),
            0,
            true,
            1.0,
        );
        assert!(!columns.is_empty());
        assert!(columns.iter().all(|column| column.is_snow));
        let vanilla = mc_render::sky::build_columns(
            &WorldColumns(&world),
            mc_math::DVec3::new(8.5, 20.0, 8.5),
            0,
            true,
            1.0,
        );
        assert!(vanilla.iter().all(|column| !column.is_snow), "plains rain");
    }

    fn offline_client() -> Option<(Client, tempfile::TempDir)> {
        use crate::app::config::{ClientConfig, LoginMode};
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
        let client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        Some((client, dir))
    }

    /// The hooks on a real client: the server's weather while the mod is off or on Server, the
    /// chosen weather while it is on, and the server's again once it is off.
    #[test]
    fn a_real_client_shows_the_servers_weather_unless_the_mod_says_otherwise() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let mut env = crate::sync::env::Environment::default();
        env.rain_strength = 0.25;
        env.thunder_strength = 0.5;
        let assert_server = |client: &Client| {
            let weather = client.mod_display_weather(&env);
            assert_eq!(weather.rain_strength, 0.25);
            assert_eq!(weather.thunder_strength, env.effective_thunder_strength());
            assert_eq!(client.mod_display_rain(0.25), 0.25);
            assert_eq!(client.mod_splash_rain(0.25), 0.25);
            assert!(client.mod_display_raining(true));
            assert!(!client.mod_display_raining(false));
        };
        assert_server(&client);
        client.mods.settings.set_enabled(ID, true);
        assert_server(&client);

        client.mods.settings.set_choice(ID, WEATHER, CLEAR);
        let weather = client.mod_display_weather(&env);
        assert_eq!(
            (weather.rain_strength, weather.thunder_strength),
            (0.0, 0.0)
        );
        assert!(!client.mod_display_raining(true));
        assert_eq!(client.mod_splash_rain(0.25), 0.0);

        client.mods.settings.set_choice(ID, WEATHER, THUNDER);
        let weather = client.mod_display_weather(&env);
        assert_eq!(
            (weather.rain_strength, weather.thunder_strength),
            (1.0, 1.0)
        );
        assert!(client.mod_display_raining(false));
        assert_eq!(client.mod_splash_rain(0.0), 1.0);

        client.mods.settings.set_choice(ID, WEATHER, SNOW);
        client.mods.settings.set_f32(ID, INTENSITY, 60.0);
        let weather = client.mod_display_weather(&env);
        assert!((weather.rain_strength - 0.6).abs() < 1e-6);
        assert_eq!(weather.thunder_strength, 0.0);
        assert_eq!(
            client.mod_splash_rain(1.0),
            0.0,
            "no splashes or rain sound in snow"
        );
        assert!(
            !client.mod_display_raining(true),
            "no drips under leaves in snow"
        );
        let world = mc_world::World::new();
        assert!(matches!(
            client.mod_weather_columns(&world),
            WeatherColumns::Snow(_)
        ));

        client.mods.settings.set_enabled(ID, false);
        assert_server(&client);
        assert!(matches!(
            client.mod_weather_columns(&world),
            WeatherColumns::World(_)
        ));
        assert!(
            !client.pack_weather_allocated(),
            "no pack, nothing allocated"
        );
    }

    /// Weather is the Overworld's: in the Nether and the End the mod steps aside, as a vanilla
    /// server sends no rain there. Driven the way the client gets there: join packets.
    #[test]
    fn the_nether_and_the_end_keep_the_servers_weather() {
        use mc_protocol::play::{s2c, S2CPlay};
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        client.mods.settings.set_enabled(ID, true);
        client.mods.settings.set_choice(ID, WEATHER, RAIN);
        assert!(
            client.mod_shown_weather().is_some(),
            "no world yet: the mod's"
        );
        let (handle, to_game, _to_net) = crate::net::channel::NetHandle::new_pair();
        client.session = Some(crate::session::Session::new(
            handle,
            crate::session::JoinSettings::default(),
        ));
        for (dimension, shown) in [(0, true), (-1, false), (1, false), (0, true)] {
            to_game
                .try_send(crate::net::ToGame::Packet(S2CPlay::JoinGame(
                    s2c::JoinGame {
                        entity_id: 27,
                        hardcore_mode: false,
                        game_mode: 0,
                        dimension,
                        difficulty: 2,
                        max_players: 20,
                        level_type: "default".into(),
                        reduced_debug_info: false,
                    },
                )))
                .expect("inbound channel");
            client.poll();
            assert_eq!(
                client.mod_shown_weather().is_some(),
                shown,
                "dimension {dimension}"
            );
            let env = &client.session.as_ref().unwrap().state().env;
            let weather = client.mod_display_weather(env);
            let expected = if shown { 1.0 } else { env.rain_strength };
            assert_eq!(weather.rain_strength, expected, "dimension {dimension}");
        }
    }

    /// Every hook is called at its site. A merge that drops one fails here.
    #[test]
    fn every_hook_is_wired_at_its_driver_site() {
        let driver = include_str!("../driver.rs");
        assert_eq!(
            driver
                .matches("weather: self.mod_display_weather(env),")
                .count(),
            3,
            "the three SkyEnvironment builds (fog light, environment, particles)"
        );
        assert!(
            !driver.contains("rain_strength: env.rain_strength,"),
            "no SkyEnvironment reads the server's weather directly"
        );
        for hook in [
            "self.mod_display_rain(session.state().env.rain_strength)",
            "&self.mod_weather_columns(&session.state().world),",
            "self.mod_splash_rain(session.state().env.rain_strength)",
            "self.mod_display_raining(session.state().env.is_raining())",
            "self.wx_frame(gpu);",
            "self.wx_tick();",
            "self.wx_own_splashes();",
            "wx: Default::default(),",
        ] {
            assert_eq!(driver.matches(hook).count(), 1, "{hook}");
        }
        let frame = driver
            .find("self.shader_packs_frame(gpu, camera, partial_ticks);")
            .expect("the packs' frame");
        let wx = driver.find("self.wx_frame(gpu);").unwrap();
        assert!(
            frame < wx,
            "the packs' weather reads the core's frame of this frame"
        );
        let shaders = include_str!("tw_shaders.rs");
        assert_eq!(
            shaders
                .matches("self.install_wx_weather(phases, &self.tw_shaders.core().clone());")
                .count(),
            1
        );
        assert_eq!(
            shaders.matches("self.sync_ray_traced_weather();").count(),
            1,
            "the biomes, the bolt and the clouds reach the ray traced pack"
        );
        // The game's own weather rules stay on the server's weather.
        assert!(
            include_str!("../../session.rs").contains("let raining = self.state.env.is_raining();")
        );
    }
}
