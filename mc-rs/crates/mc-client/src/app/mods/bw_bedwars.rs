//! The client half of the two Bed Wars mods, Build Height and Bed Wars Resources
//! (`mc_mods::mods::{build_height, bedwars_resources}`), and the Mod API location they read.
//!
//! # Which game, which map: the Mod API
//!
//! The network at `hypixel.net` has an official Mod API that speaks over plugin channels on the
//! game connection, for 1.8.9 clients too. Every payload it sends starts with a success flag
//! (`false` is followed by an error id); strings are a VarInt byte length and UTF-8, an optional
//! value is a `bool` and the value when it is `true`.
//!
//! * `hypixel:hello` (server to client) arrives on every join to the network.
//! * `hypixel:register` (client to server): the packet version (1), then how many events, then
//!   each event's name and version. This client sends it once per hello, asking for
//!   `hyevent:location` version 1, and only while a mod needs it ([`BwState::wants_location`]).
//! * `hyevent:location` (server to client), at every server change: success, version (1), the
//!   server name, then the optional server type (`BEDWARS`), lobby name (lobbies only), mode
//!   (`BEDWARS_EIGHT_ONE`) and map (`Lighthouse`). A Bed Wars game is a `BEDWARS` server with no
//!   lobby name and a map ([`Location::bedwars_map`]).
//!
//! Nothing is sent to any other server: the register goes out only after a hello, only while the
//! selected server's host is `hypixel.net` or one of its subdomains (the test Auto GG uses), on a
//! live 1.8.9 connection that is not a replay ([`Client::bw_may_use_mod_api`]). No command is
//! sent anywhere. In 1.7.10 mode the location is never asked for (the network turns 1.7 clients
//! away), so only Custom height and Bed Wars Resources' "Always" work there.
//!
//! The Mod API's FAQ warns that two implementations in one game can fight over registrations;
//! this client is the only one in its process.
//!
//! # Build Height
//!
//! [`Client::bw_limit`] picks the limit: a Bed Wars game on a map in the table uses the map's;
//! Custom height covers an unknown Bed Wars map, and any server off the network. The limit
//! becomes a [`LayerShade`] for the mesher; a change re-meshes only the section rows the old and
//! the new shade touch ([`Client::bw_apply_shade`]). The readout counts from the feet each frame,
//! from one layer higher while a block fills the feet's layer ([`feet_layer_taken`]).
//!
//! # Bed Wars Resources
//!
//! Window 0's main inventory and hotbar (slots 9..=44) plus the stack on the cursor of an open
//! inventory or shop, recounted only after the inventory changed (`refresh_hotbar` marks it).
//!
//! Cost while both mods are off: one `u64` compare per frame, one `bool` per event batch off
//! the network (and a scan for the two channels on it), one `bool` store per inventory change.

use mc_math::{floor_f64, BlockPos, ChunkSectionPos};
use mc_mods::mods::{bedwars_resources, build_height};
use mc_mods::ModSettings;
use mc_protocol::play::{c2s, C2SPlay};
use mc_protocol::PacketBuffer;
use mc_render::terrain::{LayerShade, MeshSettings};
use mc_ui::modhud::HudData;

use super::super::{Client, Ui};
use crate::session::{Phase, Session};
use crate::sync::ClientEvent;

/// The network's greeting, sent on every join.
pub(crate) const HELLO: &str = "hypixel:hello";
/// The event subscription the client sends.
pub(crate) const REGISTER: &str = "hypixel:register";
/// The location event.
pub(crate) const LOCATION: &str = "hyevent:location";
/// `hypixel:register`'s packet version.
const REGISTER_VERSION: i32 = 1;
/// The location event version this client reads.
const LOCATION_VERSION: i32 = 1;
/// The longest string the Mod API reads.
const MAX_STRING: i32 = 32767;
/// The Mod API's server type for Bed Wars.
const BEDWARS: &str = "BEDWARS";
/// Window 0's main inventory and hotbar.
const INVENTORY_SLOTS: std::ops::RangeInclusive<usize> = 9..=44;

/// Where the Mod API says the player is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Location {
    pub(crate) server_name: String,
    pub(crate) server_type: Option<String>,
    pub(crate) lobby_name: Option<String>,
    pub(crate) mode: Option<String>,
    pub(crate) map: Option<String>,
}

impl Location {
    /// The map of the Bed Wars game the player is in: a `BEDWARS` server that is not a lobby.
    #[must_use]
    pub(crate) fn bedwars_map(&self) -> Option<&str> {
        let in_game = self.server_type.as_deref() == Some(BEDWARS)
            && self.lobby_name.is_none()
            && self.mode.as_deref() != Some("LOBBY");
        self.map.as_deref().filter(|_| in_game)
    }
}

/// `hyevent:location`'s payload, or `None` for an error reply, another version or a malformed
/// payload.
#[must_use]
pub(crate) fn parse_location(data: &[u8]) -> Option<Location> {
    let mut buf = PacketBuffer::from_slice(data);
    if !buf.read_bool().ok()? {
        return None;
    }
    if buf.read_varint().ok()? != LOCATION_VERSION {
        return None;
    }
    let server_name = buf.read_string(MAX_STRING).ok()?;
    let mut optional = || -> Option<Option<String>> {
        if buf.read_bool().ok()? {
            Some(Some(buf.read_string(MAX_STRING).ok()?))
        } else {
            Some(None)
        }
    };
    Some(Location {
        server_name,
        server_type: optional()?,
        lobby_name: optional()?,
        mode: optional()?,
        map: optional()?,
    })
}

/// `hypixel:register`'s payload asking for `hyevent:location` version 1.
#[must_use]
pub(crate) fn register_payload() -> Vec<u8> {
    let mut buf = PacketBuffer::new();
    buf.write_varint(REGISTER_VERSION);
    buf.write_varint(1);
    buf.write_string(LOCATION);
    buf.write_varint(LOCATION_VERSION);
    buf.as_slice().to_vec()
}

/// The build limit in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Limit {
    /// The first layer refused at the top (`mc_mods::mods::build_height`).
    pub(crate) max_build: i32,
    /// The last layer refused at the bottom, if known.
    pub(crate) min_build: Option<i32>,
    /// The network's wiki gives another height for this map.
    pub(crate) unsure: bool,
}

/// What the client last read and applied.
#[derive(Debug, Default)]
pub(crate) struct BwState {
    /// The settings generation last read. 0 = never (the store's generation starts at 1).
    seen: u64,
    build_on: bool,
    show_count: bool,
    darken: bool,
    /// Brightness kept on darkened blocks, out of 255.
    keep: u8,
    bottom_layer: bool,
    manual: bool,
    /// Custom height's "Highest block Y".
    height: i32,
    resources_on: bool,
    resources_in_bedwars_only: bool,
    /// This connection may hear from the Mod API: its host, 1.8.9, not a replay. Set at connect.
    listening: bool,
    /// A `hypixel:hello` arrived on this connection and no register answered it yet.
    hello_pending: bool,
    /// The last location the Mod API sent on this connection.
    location: Option<Location>,
    /// The limit needs working out again (settings, location or connection changed).
    stale: bool,
    limit: Option<Limit>,
    /// The inventory changed since the last count.
    pub(crate) resources_dirty: bool,
    resources: [u32; 4],
}

impl BwState {
    fn sync(&mut self, settings: &ModSettings) {
        use build_height as bh;
        self.build_on = settings.enabled(bh::ID);
        self.show_count = settings.bool(bh::ID, bh::SHOW_COUNT);
        self.darken = settings.bool(bh::ID, bh::DARKEN);
        let darkness = settings.f32(bh::ID, bh::DARKNESS).clamp(0.0, 100.0);
        self.keep = (255.0 * (1.0 - darkness / 100.0)).round() as u8;
        self.bottom_layer = settings.bool(bh::ID, bh::BOTTOM_LAYER);
        self.manual = settings.bool(bh::ID, bh::MANUAL_HEIGHT);
        self.height = settings.f32(bh::ID, bh::HEIGHT).round().clamp(1.0, 255.0) as i32;
        let resources_on = settings.enabled(bedwars_resources::ID);
        if resources_on && !self.resources_on {
            self.resources_dirty = true;
        }
        self.resources_on = resources_on;
        self.resources_in_bedwars_only = settings
            .choice(bedwars_resources::ID, bedwars_resources::SHOW)
            == bedwars_resources::SHOW_IN_BEDWARS;
    }

    /// A mod needs to know the game and map: Build Height, or Bed Wars Resources shown only in
    /// Bed Wars.
    fn wants_location(&self) -> bool {
        self.build_on || (self.resources_on && self.resources_in_bedwars_only)
    }

    /// The player is in a Bed Wars game, as the Mod API says.
    fn in_bedwars(&self) -> bool {
        self.location
            .as_ref()
            .is_some_and(|location| location.bedwars_map().is_some())
    }

    /// The darkened layers for `limit`.
    fn shade(&self, limit: Option<Limit>) -> LayerShade {
        match limit {
            Some(limit) if self.build_on && self.darken => LayerShade::new(
                Some(build_height::top_layer(limit.max_build)),
                limit
                    .min_build
                    .filter(|_| self.bottom_layer)
                    .map(build_height::bottom_layer),
                self.keep,
            ),
            _ => LayerShade::OFF,
        }
    }

    /// Copy this frame's values into the HUD data. Called from `fill_hud_data` after the feet
    /// position is set; `session` holds the world the feet are in.
    pub(crate) fn publish(&self, data: &mut HudData, session: Option<&Session>) {
        let shown = self.limit.filter(|_| self.build_on && self.show_count);
        data.build_height_left = shown.map(|limit| {
            let feet = data.position;
            let taken = session.is_some_and(|session| feet_layer_taken(session, feet));
            build_height::blocks_left(feet[1], taken, limit.max_build)
        });
        data.build_height_unsure = self.limit.is_some_and(|limit| limit.unsure);
        data.bedwars_resources = self.resources;
        data.in_bedwars = self.in_bedwars();
    }
}

/// Whether a block fills the layer the feet are in, in the player's own column, so the next block
/// stacked there goes one layer up: a slab, stairs, a bed or a carpet stood on, a ladder climbed.
/// Air, a liquid, tall grass, a vine, snow and fire leave the layer free: vanilla 1.8.9's
/// `World.canBlockBePlaced` (1.7.10's `World.canPlaceEntityOnSide`) places a block only into one
/// whose material `isReplaceable()`.
fn feet_layer_taken(session: &Session, feet: [f64; 3]) -> bool {
    let pos = BlockPos::new(floor_f64(feet[0]), floor_f64(feet[1]), floor_f64(feet[2]));
    let state = session.world().block_at(pos);
    let material = if session.version().is_1_7_10() {
        mc_data::v5::material_v5(state)
    } else {
        state.props().material
    };
    !material.is_replaceable()
}

/// Iron ingots, gold ingots, diamonds and emeralds across `stacks`.
fn count_resources<'a>(
    stacks: impl Iterator<Item = Option<&'a mc_protocol::ItemStack>>,
) -> [u32; 4] {
    let mut totals = [0_u32; 4];
    for stack in stacks.flatten() {
        if let Some(i) = bedwars_resources::RESOURCE_ITEMS
            .iter()
            .position(|&item| item == stack.item_id)
        {
            totals[i] = totals[i].saturating_add(u32::try_from(stack.count).unwrap_or(0));
        }
    }
    totals
}

impl Client {
    /// A new connection (or replay) is opening. Called after
    /// `auto_gg_connect`, whose host test it reuses.
    pub(crate) fn bw_connect(&mut self) {
        self.bw.listening = self.auto_gg.summary_host()
            && self.config.replay.is_none()
            && !self.selected_game_version().is_1_7_10();
        self.bw.hello_pending = false;
        self.bw.location = None;
        self.bw.stale = true;
    }

    /// The connection is closing.
    pub(crate) fn bw_disconnect(&mut self) {
        self.bw.listening = false;
        self.bw.hello_pending = false;
        self.bw.location = None;
        self.bw.stale = true;
    }

    /// The Mod API's hello and location. One `bool` test off the network.
    pub(crate) fn bw_events(&mut self, events: &[ClientEvent]) {
        if !self.bw.listening {
            return;
        }
        for event in events {
            let ClientEvent::PluginMessage { channel, data } = event else {
                continue;
            };
            match channel.as_str() {
                HELLO => self.bw.hello_pending = true,
                LOCATION => {
                    if let Some(location) = parse_location(data) {
                        if self.bw.location.as_ref() != Some(&location) {
                            self.bw.location = Some(location);
                            self.bw.stale = true;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Whether a plugin message to the Mod API may go out now: the selected host is the
    /// network's, the connection is live, plays 1.8.9 and is not a replay.
    fn bw_may_use_mod_api(&self) -> bool {
        self.bw.listening
            && self.auto_gg.summary_host()
            && self.config.replay.is_none()
            && self.session.as_ref().is_some_and(|session| {
                *session.phase() == Phase::Playing
                    && session.replay_source().is_none()
                    && !session.is_driven()
                    && !session.version().is_1_7_10()
            })
    }

    /// Follow the settings, answer a hello, and when the settings, the location
    /// or the connection changed, work out the limit and re-mesh what it darkens. Recount the
    /// resources after an inventory change. One `u64` compare and two `bool`s while nothing
    /// changed and both mods are off.
    pub(crate) fn bw_frame(&mut self) {
        let generation = self.mods.settings.generation();
        if self.bw.seen != generation {
            self.bw.seen = generation;
            self.bw.sync(&self.mods.settings);
            self.bw.stale = true;
        }
        if self.bw.hello_pending && self.bw.wants_location() && self.bw_may_use_mod_api() {
            self.bw.hello_pending = false;
            if let Some(session) = &mut self.session {
                session.send(C2SPlay::PluginMessage(c2s::PluginMessage {
                    channel: REGISTER.to_owned(),
                    data: register_payload(),
                }));
            }
        }
        if self.bw.resources_on && self.bw.resources_dirty {
            self.bw.resources_dirty = false;
            let cursor = match &self.ui {
                Ui::Container(screen) => screen.container.cursor(),
                _ => None,
            };
            let slots = INVENTORY_SLOTS.map(|i| self.player_container.slot_stack(i));
            self.bw.resources = count_resources(slots.chain(std::iter::once(cursor)));
        }
        if !self.bw.stale {
            return;
        }
        self.bw.stale = false;
        let limit = self.bw_limit();
        self.bw.limit = limit;
        let shade = self.bw.shade(limit);
        self.bw_apply_shade(shade);
    }

    /// The build limit in force: a known Bed Wars map's, else Custom height on an unknown Bed
    /// Wars map or off the network, else none (a lobby or another game on the network).
    fn bw_limit(&self) -> Option<Limit> {
        if !self.bw.build_on {
            return None;
        }
        let custom = self.bw.manual.then_some(Limit {
            max_build: build_height::max_build_for_height(self.bw.height),
            min_build: None,
            unsure: false,
        });
        if !self.bw.listening {
            return custom;
        }
        let map = self.bw.location.as_ref()?.bedwars_map()?;
        match build_height::maps::find(map) {
            Some(known) => Some(Limit {
                max_build: known.max_build,
                min_build: known.min_build,
                unsure: known.disputed,
            }),
            None => custom,
        }
    }

    /// Give the mesher `shade` and mesh again only the section rows the old and the new shade
    /// darken: the resident sections there, the ones being meshed and the results waiting to be
    /// uploaded (which were built with the old shade).
    pub(crate) fn bw_apply_shade(&mut self, shade: LayerShade) {
        let old = self.mesh_queue.settings().layer_shade;
        if old == shade {
            return;
        }
        let mut rows = old.section_rows();
        rows.extend(shade.section_rows());
        let touched = |pos: &ChunkSectionPos| rows.contains(&pos.y);
        let mut again: Vec<ChunkSectionPos> = self
            .mesh_queue
            .in_flight_positions()
            .into_iter()
            .filter(touched)
            .collect();
        if let Some(render) = &self.render {
            let mut terrain = render.terrain.borrow_mut();
            for pos in terrain.pending_upload_positions() {
                if touched(&pos) {
                    terrain.cancel_pending_upload(pos);
                    again.push(pos);
                }
            }
        }
        self.mesh_queue.set_layer_shade(shade);
        again.extend(self.uploaded_sections.iter().copied().filter(touched));
        for pos in again {
            self.mesh_queue.enqueue(pos);
        }
    }

    /// Keep the darkened layers when the other mesher settings change
    /// (they change through [`Client::bw_apply_shade`], which re-meshes only their rows).
    pub(crate) fn bw_mesh_settings(&self, wanted: MeshSettings) -> MeshSettings {
        MeshSettings {
            layer_shade: self.mesh_queue.settings().layer_shade,
            ..wanted
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};
    use crate::net::ToNet;
    use mc_math::DVec3;
    use mc_protocol::ItemStack;

    /// A location payload as the Mod API writes it.
    fn location_bytes(
        server: &str,
        server_type: Option<&str>,
        lobby: Option<&str>,
        mode: Option<&str>,
        map: Option<&str>,
    ) -> Vec<u8> {
        let mut buf = PacketBuffer::new();
        buf.write_bool(true);
        buf.write_varint(1);
        buf.write_string(server);
        for value in [server_type, lobby, mode, map] {
            buf.write_bool(value.is_some());
            if let Some(value) = value {
                buf.write_string(value);
            }
        }
        buf.as_slice().to_vec()
    }

    fn game(map: &str) -> Vec<u8> {
        location_bytes(
            "mini123A",
            Some("BEDWARS"),
            None,
            Some("BEDWARS_EIGHT_ONE"),
            Some(map),
        )
    }

    #[test]
    fn the_register_payload_asks_for_location_version_one() {
        let mut want = vec![1, 1, 16];
        want.extend_from_slice(b"hyevent:location");
        want.push(1);
        assert_eq!(register_payload(), want);
        assert!(
            REGISTER.len() <= 20 && LOCATION.len() <= 20,
            "channel names"
        );
    }

    #[test]
    fn a_location_reads_every_field_and_knows_a_bed_wars_game() {
        let location = parse_location(&game("Santa's Rush")).expect("valid");
        assert_eq!(location.server_name, "mini123A");
        assert_eq!(location.server_type.as_deref(), Some("BEDWARS"));
        assert_eq!(location.lobby_name, None);
        assert_eq!(location.mode.as_deref(), Some("BEDWARS_EIGHT_ONE"));
        assert_eq!(location.bedwars_map(), Some("Santa's Rush"));
        // A Bed Wars lobby, another game, the main lobby, Limbo.
        let lobby = location_bytes("lobby4", Some("BEDWARS"), Some("bedwarslobby4"), None, None);
        assert_eq!(parse_location(&lobby).unwrap().bedwars_map(), None);
        let skywars = location_bytes(
            "mini55B",
            Some("SKYWARS"),
            None,
            Some("solo_normal"),
            Some("Aegis"),
        );
        assert_eq!(parse_location(&skywars).unwrap().bedwars_map(), None);
        let main = location_bytes("lobby1", Some("MAIN"), Some("lobby1"), None, None);
        assert_eq!(parse_location(&main).unwrap().bedwars_map(), None);
        let limbo = location_bytes("limbo", None, None, None, None);
        assert_eq!(
            parse_location(&limbo).unwrap(),
            Location {
                server_name: "limbo".into(),
                ..Location::default()
            }
        );
        let marked_lobby = location_bytes(
            "mini1",
            Some("BEDWARS"),
            None,
            Some("LOBBY"),
            Some("Lighthouse"),
        );
        assert_eq!(parse_location(&marked_lobby).unwrap().bedwars_map(), None);
    }

    #[test]
    fn errors_other_versions_and_broken_payloads_are_ignored() {
        // An error reply: success false, then the error id.
        assert_eq!(parse_location(&[0, 2]), None);
        // Version 2: a newer packet this client cannot read.
        let mut newer = game("Crypt");
        newer[1] = 2;
        assert_eq!(parse_location(&newer), None);
        // Cut short anywhere.
        let whole = game("Crypt");
        for len in 0..whole.len() {
            assert_eq!(parse_location(&whole[..len]), None, "{len} bytes");
        }
        assert!(parse_location(&whole).is_some());
        assert_eq!(parse_location(&[]), None);
    }

    #[test]
    fn resources_add_up_over_stacks_and_ignore_other_items() {
        let stack = |item_id: i16, count: i32| {
            Some(ItemStack {
                item_id,
                count,
                damage: 0,
                nbt: None,
            })
        };
        let stacks = [
            stack(265, 64),
            stack(265, 16),
            stack(266, 7),
            None,
            stack(264, 3),
            stack(388, 1),
            stack(35, 64),
            stack(388, -5),
        ];
        assert_eq!(
            count_resources(stacks.iter().map(Option::as_ref)),
            [80, 7, 3, 1]
        );
    }

    #[test]
    fn the_counted_items_are_iron_gold_diamond_and_emerald() {
        for (id, name) in bedwars_resources::RESOURCE_ITEMS.iter().zip([
            "iron_ingot",
            "gold_ingot",
            "diamond",
            "emerald",
        ]) {
            let item = mc_data::item_by_name(name).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(i32::from(*id), i32::from(item.0), "{name}");
        }
    }

    // ---- with a real client --------------------------------------------------------------

    fn offline_client() -> Option<(Client, tempfile::TempDir)> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = ClientConfig {
            game_dir: dir.path().to_path_buf(),
            login: LoginMode::Offline("Dev".to_owned()),
            ..ClientConfig::default()
        }
        .with_discovered_assets();
        if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
            eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
            return None;
        }
        let client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        Some((client, dir))
    }

    /// Connect to `address` the way `open_connection` does, then join with the feet at `feet`.
    /// Keep the receiver: it is where the session's packets go.
    fn connect(
        client: &mut Client,
        address: &str,
        feet: f64,
    ) -> tokio::sync::mpsc::UnboundedReceiver<ToNet> {
        client.current_server_address = Some(address.to_owned());
        client.auto_gg_connect(address);
        client.bw_connect();
        let (handle, to_game, to_net) = crate::net::channel::NetHandle::new_pair();
        let mut session =
            crate::session::Session::new(handle, crate::session::JoinSettings::default());
        to_game
            .try_send(crate::net::ToGame::Packet(
                mc_protocol::play::S2CPlay::JoinGame(mc_protocol::play::s2c::JoinGame {
                    entity_id: 1,
                    hardcore_mode: false,
                    game_mode: 0,
                    dimension: 0,
                    difficulty: 2,
                    max_players: 20,
                    level_type: "default".into(),
                    reduced_debug_info: false,
                }),
            ))
            .expect("channel");
        session.poll(16);
        let predictor = session
            .predictor_mut()
            .expect("JoinGame builds the predictor");
        predictor.state.pos = DVec3::new(0.5, feet, 0.5);
        client.session = Some(session);
        to_net
    }

    /// The plugin messages the session sent since the last call.
    fn plugin_messages(
        to_net: &mut tokio::sync::mpsc::UnboundedReceiver<ToNet>,
    ) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        while let Ok(message) = to_net.try_recv() {
            if let ToNet::Send(C2SPlay::PluginMessage(message)) = message {
                out.push((message.channel, message.data));
            }
        }
        out
    }

    fn plugin(channel: &str, data: Vec<u8>) -> ClientEvent {
        ClientEvent::PluginMessage {
            channel: channel.to_owned(),
            data,
        }
    }

    fn hello() -> ClientEvent {
        plugin(HELLO, vec![1, 0])
    }

    #[test]
    fn nothing_is_sent_to_a_server_on_another_host() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        client.mods.settings.set_enabled(build_height::ID, true);
        client
            .mods
            .settings
            .set_enabled(bedwars_resources::ID, true);
        for address in [
            "play.example.net",
            "127.0.0.1:25565",
            "hypixel.net.example.org",
            "nothypixel.net",
        ] {
            let mut to_net = connect(&mut client, address, 64.0);
            plugin_messages(&mut to_net);
            // Even a server that says hello and sends a location is not answered or believed.
            client.bw_events(&[hello(), plugin(LOCATION, game("Crypt"))]);
            for _ in 0..3 {
                client.bw_frame();
            }
            assert!(plugin_messages(&mut to_net).is_empty(), "{address}");
            assert!(client.bw.location.is_none(), "{address}");
            assert_eq!(client.bw.limit, None, "{address}: Custom height is off");
        }
    }

    #[test]
    fn on_the_network_a_hello_is_answered_once_and_a_known_map_sets_the_limit() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        client.mods.settings.set_enabled(build_height::ID, true);
        let mut to_net = connect(&mut client, "mc.hypixel.net", 81.0);
        plugin_messages(&mut to_net);
        client.bw_frame();
        assert!(
            plugin_messages(&mut to_net).is_empty(),
            "nothing before the hello"
        );
        client.bw_events(&[hello()]);
        client.bw_frame();
        client.bw_frame();
        assert_eq!(
            plugin_messages(&mut to_net),
            [(REGISTER.to_owned(), register_payload())],
            "one register per hello"
        );
        // A lobby: no limit.
        client.bw_events(&[plugin(
            LOCATION,
            location_bytes("lobby4", Some("BEDWARS"), Some("bedwarslobby4"), None, None),
        )]);
        client.bw_frame();
        assert_eq!(client.bw.limit, None);
        assert_eq!(client.mesh_queue.settings().layer_shade, LayerShade::OFF);
        // Crypt: the first refused layer is 96, so layer 95 is darkened (Darkness 50 %).
        client.bw_events(&[plugin(LOCATION, game("Crypt"))]);
        client.bw_frame();
        assert_eq!(
            client.bw.limit,
            Some(Limit {
                max_build: 96,
                min_build: Some(45),
                unsure: false
            })
        );
        assert_eq!(
            client.mesh_queue.settings().layer_shade,
            LayerShade::new(Some(95), None, 128)
        );
        let mut data = HudData {
            position: [0.5, 81.0, 0.5],
            ..HudData::default()
        };
        client.bw.publish(&mut data, client.session.as_ref());
        assert_eq!(data.build_height_left, Some(15));
        assert!(data.in_bedwars && !data.build_height_unsure);
        // A disputed map is marked.
        client.bw_events(&[plugin(LOCATION, game("Tigris"))]);
        client.bw_frame();
        client.bw.publish(&mut data, client.session.as_ref());
        assert!(data.build_height_unsure);
        // Back to a lobby: the shade goes, and nothing more was sent.
        client.bw_events(&[plugin(
            LOCATION,
            location_bytes("lobby4", Some("BEDWARS"), Some("bedwarslobby4"), None, None),
        )]);
        client.bw_frame();
        assert_eq!(client.mesh_queue.settings().layer_shade, LayerShade::OFF);
        client.bw.publish(&mut data, client.session.as_ref());
        assert_eq!(data.build_height_left, None);
        assert!(!data.in_bedwars);
        assert!(plugin_messages(&mut to_net).is_empty());
        // A second hello (a new join through the proxy) is answered again.
        client.bw_events(&[hello()]);
        client.bw_frame();
        assert_eq!(plugin_messages(&mut to_net).len(), 1);
    }

    #[test]
    fn no_register_while_no_mod_needs_the_location() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        // Bed Wars Resources shown Always does not need it.
        client
            .mods
            .settings
            .set_enabled(bedwars_resources::ID, true);
        client.mods.settings.set_choice(
            bedwars_resources::ID,
            bedwars_resources::SHOW,
            bedwars_resources::SHOW_ALWAYS,
        );
        let mut to_net = connect(&mut client, "hypixel.net", 70.0);
        plugin_messages(&mut to_net);
        client.bw_events(&[hello()]);
        client.bw_frame();
        assert!(plugin_messages(&mut to_net).is_empty());
        // Turning Build Height on answers the hello that already came.
        client.mods.settings.set_enabled(build_height::ID, true);
        client.bw_frame();
        assert_eq!(plugin_messages(&mut to_net).len(), 1);
    }

    #[test]
    fn in_1_7_10_mode_the_location_is_never_asked_and_custom_height_still_works() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        client.select_game_version(mc_version::GameVersion::V1_7_10);
        let settings = &mut client.mods.settings;
        settings.set_enabled(build_height::ID, true);
        settings.set_bool(build_height::ID, build_height::MANUAL_HEIGHT, true);
        settings.set_f32(build_height::ID, build_height::HEIGHT, 80.0);
        // The network turns 1.7 clients away: on its host a hello and a location are neither
        // answered nor believed in this mode.
        let mut to_net = connect(&mut client, "mc.hypixel.net", 64.0);
        plugin_messages(&mut to_net);
        client.bw_events(&[hello(), plugin(LOCATION, game("Crypt"))]);
        for _ in 0..3 {
            client.bw_frame();
        }
        assert!(plugin_messages(&mut to_net).is_empty());
        assert!(client.bw.location.is_none());
        assert_eq!(
            client.bw.limit.map(|l| l.max_build),
            Some(81),
            "Custom height"
        );
    }

    #[test]
    fn unknown_maps_use_custom_height_and_other_servers_use_it_everywhere() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let settings = &mut client.mods.settings;
        settings.set_enabled(build_height::ID, true);
        settings.set_bool(build_height::ID, build_height::MANUAL_HEIGHT, true);
        settings.set_f32(build_height::ID, build_height::HEIGHT, 90.0);
        settings.set_f32(build_height::ID, build_height::DARKNESS, 100.0);
        let _to_net = connect(&mut client, "mc.hypixel.net", 64.0);
        client.bw_frame();
        assert_eq!(client.bw.limit, None, "the network, no location yet");
        client.bw_events(&[plugin(LOCATION, game("A Map Newer Than The Table"))]);
        client.bw_frame();
        assert_eq!(client.bw.limit.map(|l| l.max_build), Some(91));
        assert_eq!(
            client.mesh_queue.settings().layer_shade,
            LayerShade::new(Some(90), None, 0)
        );
        // A known map keeps its own height.
        client.bw_events(&[plugin(LOCATION, game("Unturned"))]);
        client.bw_frame();
        assert_eq!(client.bw.limit.map(|l| l.max_build), Some(93));
        // SkyWars on the network: nothing, Custom height or not.
        client.bw_events(&[plugin(
            LOCATION,
            location_bytes(
                "mini1",
                Some("SKYWARS"),
                None,
                Some("solo_normal"),
                Some("Aegis"),
            ),
        )]);
        client.bw_frame();
        assert_eq!(client.bw.limit, None);
        // Any other server: Custom height everywhere.
        let _to_net = connect(&mut client, "localhost", 64.0);
        client.bw_frame();
        assert_eq!(client.bw.limit.map(|l| l.max_build), Some(91));
        // Custom height off: nothing there.
        client
            .mods
            .settings
            .set_bool(build_height::ID, build_height::MANUAL_HEIGHT, false);
        client.bw_frame();
        assert_eq!(client.bw.limit, None);
        assert_eq!(client.mesh_queue.settings().layer_shade, LayerShade::OFF);
    }

    #[test]
    fn the_bottom_layer_and_darken_off_follow_their_settings() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        client.mods.settings.set_enabled(build_height::ID, true);
        client
            .mods
            .settings
            .set_bool(build_height::ID, build_height::BOTTOM_LAYER, true);
        let _to_net = connect(&mut client, "mc.hypixel.net", 64.0);
        client.bw_events(&[plugin(LOCATION, game("Aquarium"))]);
        client.bw_frame();
        assert_eq!(
            client.mesh_queue.settings().layer_shade,
            LayerShade::new(Some(110), Some(66), 128)
        );
        client
            .mods
            .settings
            .set_bool(build_height::ID, build_height::DARKEN, false);
        client.bw_frame();
        assert_eq!(client.mesh_queue.settings().layer_shade, LayerShade::OFF);
        assert!(client.bw.limit.is_some(), "the readout still works");
    }

    #[test]
    fn a_limit_change_re_meshes_only_the_rows_it_darkens() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let rows = [2, 5, 6, 7];
        for x in 0..2 {
            for y in rows {
                client
                    .uploaded_sections
                    .insert(ChunkSectionPos::new(x, y, 0));
            }
        }
        assert_eq!(client.mesh_queue.len(), 0);
        // The rows whose sections are queued for meshing.
        let queued = |client: &Client| -> Vec<i32> {
            rows.into_iter()
                .filter(|&y| {
                    (0..2).all(|x| {
                        client
                            .mesh_queue
                            .revision(ChunkSectionPos::new(x, y, 0))
                            .is_some()
                    })
                })
                .collect()
        };
        // Layer 95 is in row 5.
        client.bw_apply_shade(LayerShade::new(Some(95), None, 100));
        assert_eq!(queued(&client), [5]);
        assert_eq!(client.mesh_queue.len(), 2, "the two sections of row 5");
        // Moving to layer 111 (row 6): row 5 must lose its shade and row 6 gain it.
        client.bw_apply_shade(LayerShade::new(Some(111), None, 100));
        assert_eq!(queued(&client), [5, 6]);
        assert_eq!(client.mesh_queue.len(), 4);
        // The same shade again: nothing more.
        client.bw_apply_shade(LayerShade::new(Some(111), None, 100));
        assert_eq!(client.mesh_queue.len(), 4);
        assert_eq!(
            client.mesh_queue.settings().layer_shade,
            LayerShade::new(Some(111), None, 100)
        );
        // A graphics change keeps the shade.
        let wanted = client.bw_mesh_settings(MeshSettings::default());
        assert_eq!(wanted.layer_shade, LayerShade::new(Some(111), None, 100));
    }

    #[test]
    fn resources_count_window_zero_and_the_cursor_only_after_a_change() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        client
            .mods
            .settings
            .set_enabled(bedwars_resources::ID, true);
        let stack = |item_id: i16, count: i32| {
            Some(ItemStack {
                item_id,
                count,
                damage: 0,
                nbt: None,
            })
        };
        client.player_container.set_slot_contents(9, stack(265, 40));
        client.player_container.set_slot_contents(36, stack(265, 2));
        client.player_container.set_slot_contents(44, stack(388, 3));
        // Armor (5..=8) and the crafting grid (1..=4) are not the inventory.
        client.player_container.set_slot_contents(2, stack(264, 9));
        client.bw_frame();
        let mut data = HudData::default();
        client.bw.publish(&mut data, client.session.as_ref());
        assert_eq!(data.bedwars_resources, [42, 0, 0, 3]);
        // Not recounted until the inventory changes.
        client.player_container.set_slot_contents(10, stack(266, 5));
        client.bw_frame();
        client.bw.publish(&mut data, client.session.as_ref());
        assert_eq!(data.bedwars_resources, [42, 0, 0, 3]);
        client.refresh_hotbar();
        client.bw_frame();
        client.bw.publish(&mut data, client.session.as_ref());
        assert_eq!(data.bedwars_resources, [42, 5, 0, 3]);
    }

    #[test]
    fn a_kick_forgets_the_reported_game_as_leaving_does() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        client.mods.settings.set_enabled(build_height::ID, true);
        client
            .mods
            .settings
            .set_enabled(bedwars_resources::ID, true);
        let _to_net = connect(&mut client, "mc.hypixel.net", 81.0);
        client.bw_events(&[plugin(LOCATION, game("Crypt"))]);
        client.bw_frame();
        client.fill_hud_data();
        assert_eq!(client.mods.hud_data.build_height_left, Some(15));
        assert!(client.mods.hud_data.in_bedwars);
        // Kicked (or the connection lost): the session ends through `on_phase`'s effects and
        // the disconnected screen, not through the Disconnect button's `leave_server`.
        client.unload_world();
        client.react(&ClientEvent::Disconnected(
            crate::net::DisconnectReason::ConnectionLost {
                detail: "kicked".to_owned(),
            }
            .with_play_origin(),
        ));
        client.bw_frame();
        // A replay opened next does not connect, so it would inherit all of this: Crypt's
        // readout, "in Bed Wars", and recorded locations believed.
        assert!(!client.bw.listening);
        assert_eq!(client.bw.location, None);
        assert_eq!(client.bw.limit, None);
        client.fill_hud_data();
        assert_eq!(client.mods.hud_data.build_height_left, None);
        assert!(!client.mods.hud_data.in_bedwars);
        client.bw_events(&[plugin(LOCATION, game("Crypt"))]);
        assert_eq!(client.bw.location, None);
    }

    #[test]
    fn the_darkened_layer_survives_a_world_reload() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let settings = &mut client.mods.settings;
        settings.set_enabled(build_height::ID, true);
        settings.set_bool(build_height::ID, build_height::MANUAL_HEIGHT, true);
        settings.set_f32(build_height::ID, build_height::HEIGHT, 80.0);
        let _to_net = connect(&mut client, "localhost", 64.0);
        client.bw_frame();
        let shade = LayerShade::new(Some(80), None, 128);
        assert_eq!(client.mesh_queue.settings().layer_shade, shade);
        // A replay's backward seek throws the world away and builds it again from the first
        // record (`tw_rb_rebuild`). Nothing about the limit changed, so the layer stays dark.
        client.unload_world();
        for _ in 0..3 {
            client.bw_frame();
        }
        assert_eq!(client.mesh_queue.settings().layer_shade, shade);
    }

    #[test]
    fn a_block_in_the_feet_layer_is_not_a_layer_left() {
        let Some((mut client, _dir)) = offline_client() else {
            return;
        };
        let settings = &mut client.mods.settings;
        settings.set_enabled(build_height::ID, true);
        settings.set_bool(build_height::ID, build_height::MANUAL_HEIGHT, true);
        // Crypt's limit: blocks stay at Y=95, the server refuses them from 96 up.
        settings.set_f32(build_height::ID, build_height::HEIGHT, 95.0);
        let _to_net = connect(&mut client, "localhost", 64.0);
        client.bw_frame();
        let block = |name: &str, meta: u8| {
            mc_data::BlockState::new(mc_data::block_by_name(name).expect(name), meta)
        };
        let air = block("air", 0);
        // Put `state` at layer `y` of an otherwise empty column, stand there at `feet` and read
        // the HUD.
        let mut left = |state: mc_data::BlockState, y: i32, feet: f64| {
            let session = client.session.as_mut().expect("connected");
            let world = &mut session.state_mut().world;
            world.load_empty_chunk(mc_math::ChunkPos::new(0, 0));
            world.set_block(mc_math::BlockPos::new(0, y, 0), state);
            let predictor = session.predictor_mut().expect("joined");
            predictor.state.pos = DVec3::new(0.5, feet, 0.5);
            client.fill_hud_data();
            client.mods.hud_data.build_height_left
        };
        // On a bottom slab on the top layer: the next block goes to 96, which is refused.
        assert_eq!(left(block("stone_slab", 0), 95, 95.5), Some(0));
        // On a slab one layer lower: one block (at 95).
        assert_eq!(left(block("stone_slab", 0), 94, 94.5), Some(1));
        // On the lower step of stairs, on a bed, on soul sand, on a carpet.
        assert_eq!(left(block("oak_stairs", 0), 94, 94.5), Some(1));
        assert_eq!(left(block("bed", 0), 94, 94.5625), Some(1));
        assert_eq!(left(block("soul_sand", 0), 94, 94.875), Some(1));
        assert_eq!(left(block("carpet", 0), 94, 94.0625), Some(1));
        // Climbing a ladder placed on the top layer: nothing left.
        assert_eq!(left(block("ladder", 2), 95, 95.2), Some(0));
        // Mid-jump from a block at 94 (the feet layer is air): layer 95 is still left.
        assert_eq!(left(air, 95, 95.5), Some(1));
        // In water, tall grass or a one-layer snow: a block can be placed there, so it counts.
        assert_eq!(left(block("water", 0), 95, 95.3), Some(1));
        assert_eq!(left(block("tallgrass", 1), 95, 95.0), Some(1));
        assert_eq!(left(block("snow_layer", 0), 95, 95.0), Some(1));
        // On a fence at 93 (its top at 94.5): the fence fills 93 only, 94 and 95 are left.
        assert_eq!(left(block("fence", 0), 93, 94.5), Some(2));
    }
}
