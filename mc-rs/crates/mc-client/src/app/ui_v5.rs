//! The client's 1.7.10 screens and HUD: which container screen a window opens, the rules the
//! session's own inventory window predicts with, and (further below) the chat, sign, book,
//! command-block, tab-list, sidebar, resource-pack and camera behaviour of a 1.7.10 session.
//!
//! A child of `app::driver` (declared there), so it reaches `Client`'s private fields. Each hook
//! is one line at its 1.8.9 site and leaves a 1.8.9 session exactly as before; the 1.7.10 rules
//! themselves live in `mc-ui` (`screens/container/v5.rs` and its siblings) where they are
//! UI-only.

use mc_math::BlockPos;
use mc_protocol::play::s2c;
use mc_ui::screen_stack::ScreenCtx;
use mc_ui::screens::chat::ChatLayout;
use mc_ui::screens::container::ContainerScreen;
use mc_ui::screens::hud::Sidebar;
use mc_ui::screens::tab_list::{TabCellV5, TabGridV5};
use mc_ui::widget::DrawList;
use mc_version::GameVersion;

use mc_ui::screens::multiplayer::ResourceMode;

use super::{AsyncMessage, Client, PendingServerResourcePack, Ui};
use crate::app::assets;
use crate::session::Session;
use crate::sync::scoreboard;

/// What a 1.7.10 session's smooth camera filters hold between the tick's and the frame's
/// smooth-camera steps ([`Client::smooth_camera_kept_v5`]).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum SmoothCameraV5 {
    /// Off, kept as the smooth camera setting left them (at rest before it was ever on).
    #[default]
    Kept,
    /// On: through the setting (with or without the Zoom mod), or the Zoom mod alone.
    On {
        /// The Zoom mod alone: the setting is off.
        zoom_only: bool,
    },
    /// Off after the Zoom mod alone: cleared by 1.8.9's rules.
    Cleared,
}

/// The local player's latency from the session's player list, for the Ping HUD. 1.7.10's list
/// is keyed by name (java17 `NetHandlerPlayClient.handlePlayerListItem` keeps `GuiPlayerInfo`s
/// by `S38PacketPlayerListItem`'s name), so the player is found by their username; 1.8.9's by
/// UUID.
pub(super) fn session_latency_ms(session: &Session) -> Option<i32> {
    match session.version() {
        GameVersion::V1_8_9 => session.state().latency_ms(),
        GameVersion::V1_7_10 => {
            let state = session.state();
            state
                .players_v5
                .get(&state.local.username)
                .map(|info| info.ping_ms)
        }
    }
}

impl Client {
    /// The screen a server's window opens: 1.7.10's shapes and rules in a 1.7.10 session
    /// ([`ContainerScreen::for_open_window_v5`]), else the 1.8.9 screen.
    pub(super) fn container_screen_for_open_window(
        &self,
        packet: &s2c::OpenWindow,
        title: String,
    ) -> Option<ContainerScreen> {
        if self.plays_1_7_10() {
            ContainerScreen::for_open_window_v5(packet, title)
        } else {
            ContainerScreen::for_open_window(packet, title)
        }
    }

    /// Where `handleJoinGame` builds the new player's container: window 0 (the player's
    /// inventory) predicts clicks with the session's version's rules, the 1.7.10 tab list's
    /// cells start over, and the 1.7.10 player asks for its own skin (`app/own_profile_v5.rs`).
    pub(super) fn join_game_ui_v5(&mut self) {
        let version = self
            .session
            .as_ref()
            .map_or(GameVersion::V1_8_9, |session| session.version());
        self.player_container.set_game_version(version);
        self.tab_list.clear_v5();
        self.own_profile_join_v5();
    }

    /// java17 `GuiIngame.renderGameOverlay:388-483`: the 1.7.10 player list, while the list
    /// key is held in a 1.7.10 session (`true`: drawn, the 1.8.9 list is not). The cells are
    /// rebuilt only when the player list, the scoreboard or the maximum player count changed.
    pub(super) fn draw_tab_list_v5(&mut self, d: &mut DrawList, ctx: &ScreenCtx) -> bool {
        if !self.plays_1_7_10() {
            return false;
        }
        let Some(session) = self.session.as_mut() else {
            return true;
        };
        let state = session.state_mut();
        let max_players = state.local.max_players;
        let key = (
            state.players_v5.revision(),
            state.scoreboard.revision(),
            max_players,
        );
        let font = &self.font;
        // The `tab_list` mod's health colors; `refresh_v5` rebuilds when this changes.
        let health = self.tab_list.health_reference();
        self.tab_list.refresh_v5(key, || {
            let grid = TabGridV5::for_max_players(max_players);
            let objective = state
                .scoreboard
                .objective_in_display_slot(scoreboard::SLOT_LIST)
                .map(|objective| objective.name.clone());
            let players: Vec<(String, i32)> = state
                .players_v5
                .iter()
                .take(usize::from(max_players))
                .map(|info| (info.name.clone(), info.ping_ms))
                .collect();
            players
                .into_iter()
                .map(|(player, ping_ms)| {
                    let name = state.scoreboard.format_player_name(&player);
                    // `getValueFromObjective` (it creates a zero score) runs only when the score
                    // has room, as in java17.
                    let score = objective
                        .as_deref()
                        .filter(|_| grid.has_score_room(font.string_width(&name)))
                        .and_then(|objective| {
                            state.scoreboard.value_from_objective(&player, objective)
                        })
                        .map(|points| {
                            let color = mc_ui::screens::tab_list::score_color_code(points, health);
                            format!("{color}{points}")
                        });
                    TabCellV5 {
                        name,
                        score,
                        ping_ms,
                    }
                })
                .collect()
        });
        self.tab_list
            .draw_v5(d, &mut self.font, ctx.width, max_players);
        true
    }

    /// java17 `GuiChat.mouseClicked`'s component half, for a press on the chat (or the bed
    /// screen's chat) in a 1.7.10 session: `true` when the press was a component click, which is
    /// then done (see `mc_ui::screens::chat`'s `component_clicked_v5`). A 1.8.9 session, another
    /// button or another screen: `false`, nothing done.
    pub(super) fn chat_click_v5(&mut self, button: i32, ctx: &ScreenCtx, shift: bool) -> bool {
        if button != 0 || !self.plays_1_7_10() || !matches!(self.ui, Ui::Chat(_) | Ui::Sleep(_)) {
            return false;
        }
        let (x, y) = self.cursor;
        let layout = ChatLayout::from_settings(&self.settings);
        let piece = self
            .chat
            .clicked_piece_v5(x, y, ctx, &layout, &self.font)
            .map(|(text, event)| (text.to_owned(), event.clone()));
        let piece = piece.as_ref().map(|(text, event)| (text.as_str(), event));
        let chat_links = self.settings.chat_links;
        let action = match &mut self.ui {
            Ui::Chat(screen) => {
                screen.init(ctx);
                screen.component_clicked_v5(piece, shift, chat_links, &self.font)
            }
            Ui::Sleep(screen) => {
                screen.init(ctx, &self.assets.language);
                screen
                    .chat
                    .component_clicked_v5(piece, shift, chat_links, &self.font)
            }
            _ => None,
        };
        let Some(action) = action else {
            return false;
        };
        self.handle_action(action);
        true
    }

    /// The press's chat style for the 1.8.9 component rules: none in a 1.7.10 session, whose
    /// rules [`Client::chat_click_v5`] already applied.
    pub(super) fn chat_style_for_v47_rules<T>(&self, style: Option<T>) -> Option<T> {
        style.filter(|_| !self.plays_1_7_10())
    }

    /// java17 `GuiChat.submitChatMessage`: a command run from a chat component goes into the
    /// sent history first, in a 1.7.10 session (1.8.9 runs it without recording it).
    pub(super) fn record_run_command_v5(&mut self, command: &str) {
        if self.plays_1_7_10() {
            self.chat.add_sent(command);
        }
    }

    /// java17 `EntityPlayerSP.displayGUIEditSign` handed a command block by
    /// `handleSignEditorOpen` (`client/entity/EntityPlayerSP.java:340-343`): `GuiCommandBlock` on
    /// the block's logic, the editor a 1.7.10 right click opens (`app/interact_v5.rs`), on the
    /// tile entity `World.getTileEntity` gives (created for the block on demand).
    pub(super) fn react_to_open_command_block_editor_v5(&mut self, position: BlockPos) {
        let state = self
            .session
            .as_mut()
            .and_then(|session| session.state_mut().world.tile_entity_or_create(position))
            .and_then(|tile| tile.command_block().cloned());
        if let Some(state) = state {
            self.open_command_block_screen(position, state);
        }
    }

    /// A screen about to open, with a 1.7.10 session's rules where its editor has them: the
    /// sign's 15-character lines, the book's 13-line plain pages, the command block's missing
    /// track-output toggle. Every other screen, and every screen of a 1.8.9 session, unchanged.
    pub(super) fn screen_for_session_version(&self, mut screen: Option<Ui>) -> Option<Ui> {
        if !self.plays_1_7_10() {
            return screen;
        }
        let version = GameVersion::V1_7_10;
        match screen.as_mut() {
            Some(Ui::EditSign(editor)) => editor.set_game_version(version),
            Some(Ui::Book(book)) => book.set_game_version(version),
            Some(Ui::CommandBlock(editor)) => editor.set_game_version(version),
            _ => {}
        }
        screen
    }

    /// java17 `GuiIngame.renderGameOverlay:372` + `renderScoreboard`: the sidebar slot's
    /// objective (1.7.10 has no team-colour slots), shown only with at most 15 scores, `#`
    /// names included ([`Sidebar::from_scores_v5`]), tied scores in the player map's order
    /// (`Scoreboard::sorted_scores_v5`). Built when the scoreboard changes, like the 1.8.9
    /// snapshot.
    pub(super) fn sidebar_snapshot_v5(&self) -> Option<Sidebar> {
        let board = &self.session.as_ref()?.state().scoreboard;
        let objective = board.objective_in_display_slot(scoreboard::SLOT_SIDEBAR)?;
        let scores: Vec<(String, i32)> = board
            .sorted_scores_v5(&objective.name)
            .into_iter()
            .map(|(name, points)| (name.to_owned(), points))
            .collect();
        Sidebar::from_scores_v5(objective.display_name.clone(), &scores, |name| {
            board.format_player_name(name)
        })
    }

    /// java17 `NetHandlerPlayClient.handleCustomPayload`'s `MC|RPack` arm
    /// (`client/network/NetHandlerPlayClient.java:1436-1466`): a server entry set to enabled
    /// downloads the pack; one set to prompt (or no entry) asks; one set to disabled ignores it.
    /// Nothing is ever answered to the server (1.7.10 has no resource-pack status packet).
    /// `false` in a 1.8.9 session, which handles the request itself.
    pub(super) fn react_to_resource_pack_v5(&mut self, url: &str) -> bool {
        if !self.plays_1_7_10() {
            return false;
        }
        match self.current_server_resource_mode {
            ResourceMode::Enabled => self.obtain_resource_pack_v5(url),
            ResourceMode::Disabled => {}
            ResourceMode::Prompt => {
                // A second request replaces the visible prompt (`displayGuiScreen`), orphaning
                // the first one's answer, as in 1.8.9.
                let parent = match std::mem::replace(&mut self.ui, Ui::Loading) {
                    Ui::ConfirmServerResourcePack(_, parent, _) => *parent,
                    other => other,
                };
                let pending = PendingServerResourcePack {
                    url: url.to_owned(),
                    hash: String::new(),
                };
                self.show_server_resource_pack_prompt(pending, parent);
            }
        }
        true
    }

    /// The 1.7.10 prompt's `confirmClicked`: **either** answer sets the server entry to enabled
    /// and saves the server list; only "yes" downloads this pack; then the screen closes,
    /// closing the download's progress screen too (the download goes on). `false` in a 1.8.9
    /// session.
    pub(super) fn finish_resource_pack_choice_v5(&mut self, confirmed: bool) -> bool {
        if !self.plays_1_7_10() {
            return false;
        }
        let current = std::mem::replace(&mut self.ui, Ui::Loading);
        let Ui::ConfirmServerResourcePack(_, _, pending) = current else {
            unreachable!("resource-pack choice is only finished from its own screen")
        };
        self.current_server_resource_mode = ResourceMode::Enabled;
        self.persist_current_server_resource_mode();
        if confirmed {
            self.obtain_resource_pack_v5(&pending.url);
        }
        self.drop_server_resource_pack_progress();
        self.show_screen(None);
        true
    }

    /// 1.7.10 sends no resource-pack status: `true` when this session must not.
    pub(super) fn suppresses_resource_pack_status_v5(&self) -> bool {
        self.plays_1_7_10()
    }

    /// Whether the smooth camera's filters are to be left exactly as they are, at the tick's or
    /// the frame's smooth-camera step (`smooth`: on for this step). java17
    /// `EntityRenderer.updateRenderer` (`:235-244`) filters only while smooth camera is on and
    /// has no `else`, and `updateCameraAndRender` (`:955-982`) passes the mouse delta through
    /// while it is off without clearing the accumulated deltas; nothing resets the filters
    /// (java17 `MouseFilter` has no reset). So in a 1.7.10 session, after the setting is turned
    /// off and on again, the old filter state keeps turning the camera. 1.8.9 clears the filters
    /// every tick and the accumulators every frame while it is off.
    ///
    /// That rule is the setting's only. The Zoom mod's "smooth camera while zoomed" is not
    /// vanilla (1.7.10 has no zoom) and behaves exactly as in a 1.8.9 session: what it leaves
    /// is cleared, and a zoom that starts while the setting's state is kept starts from 1.8.9's
    /// rest state. So a zoom never turns the camera, and the rotation the server is sent, on its
    /// own. Always `false` in a 1.8.9 session.
    pub(super) fn smooth_camera_kept_v5(&mut self, smooth: bool) -> bool {
        if !self.plays_1_7_10() {
            return false;
        }
        let zoom_only = !self.settings.smooth_camera;
        let (next, kept) = match (self.smooth_camera_v5, smooth) {
            (SmoothCameraV5::Kept, true) if zoom_only => {
                // 1.8.9's two "off" arms, once: the filters and their output, the accumulators.
                self.smooth_camera.tick(self.look_sensitivity(), false);
                let _ = self.smooth_camera.apply(0.0, 0.0, 0.0, false);
                (SmoothCameraV5::On { zoom_only }, false)
            }
            (_, true) => (SmoothCameraV5::On { zoom_only }, false),
            (SmoothCameraV5::On { zoom_only: true } | SmoothCameraV5::Cleared, false) => {
                (SmoothCameraV5::Cleared, false)
            }
            (SmoothCameraV5::On { zoom_only: false } | SmoothCameraV5::Kept, false) => {
                (SmoothCameraV5::Kept, true)
            }
        };
        self.smooth_camera_v5 = next;
        kept
    }

    /// java17 `ResourcePackRepository.obtainResourcePack` (`client/resources/
    /// ResourcePackRepository.java:159-203`): only a URL whose file name (before any `?`) ends in
    /// `.zip` is fetched, into a file named after it
    /// ([`assets::server_resource_pack_file_name_v5`]), which stands for the download here where
    /// a 1.8.9 session has the S48 hash. The current server pack is dropped without a reload
    /// (`func_148529_f`, `:205-209`, only forgets it, so it stays drawn until the new one is
    /// installed), and the pack is requested with the `X-Minecraft-Version: 1.7.10` header
    /// ([`assets::download_server_resource_pack_v5`]); the result comes back through
    /// [`AsyncMessage::ResourcePackDownloaded`] ([`Self::finish_resource_pack_download_v5`]).
    fn obtain_resource_pack_v5(&mut self, url: &str) {
        let Some(name) = assets::server_resource_pack_file_name_v5(url) else {
            return;
        };
        let replacing_progress = self.server_pack_progress.is_some();
        self.cancel_server_resource_pack_download();
        if replacing_progress {
            self.finish_server_resource_pack_progress();
        }
        let _ = assets::clear_active_server_resource_pack(&self.config);
        self.pending_server_resource_pack_hash = Some(name.clone());
        self.begin_server_resource_pack_progress();
        let config = self.config.clone();
        let url = url.to_owned();
        let headers = assets::ServerResourcePackHeaders {
            username: self.auth.as_ref().map(|session| session.username.clone()),
            uuid: self.auth.as_ref().map(|session| session.uuid_undashed()),
            version: self.current_game_version(),
        };
        let tx = self.async_tx.clone();
        let task = self.runtime.handle().spawn(async move {
            let outcome = assets::download_server_resource_pack_v5(
                &config,
                &url,
                &name,
                &headers,
                config.proxy.as_ref(),
            )
            .await;
            let _ = tx.send(AsyncMessage::ResourcePackDownloaded {
                hash: name,
                outcome: Box::new(outcome),
            });
        });
        self.pending_server_resource_pack_abort = Some(task.abort_handle());
    }

    /// The end of a 1.7.10 session's pack download (`name` its file): java17's listener runs only
    /// when the download ends with the file in place (`util/HttpUtil.java:178`, `:233`; an error
    /// is only printed), and makes that file the server pack, with one reload
    /// (`ResourcePackRepository.java:186-196`). A file that is not a pack then draws nothing, and
    /// the reload takes away the pack drawn before. No status is sent. `false`, with nothing done,
    /// in a 1.8.9 session.
    pub(super) fn finish_resource_pack_download_v5(
        &mut self,
        name: &str,
        outcome: &assets::ServerPackDownload,
    ) -> bool {
        if !self.plays_1_7_10() {
            return false;
        }
        if matches!(outcome, assets::ServerPackDownload::Downloaded) {
            match assets::activate_server_resource_pack_v5(&self.config, name) {
                Ok(path) => {
                    tracing::info!(pack = %path.display(), "server resource pack installed")
                }
                Err(error) => tracing::warn!(%error, "the server resource pack draws nothing"),
            }
            self.pending_pack_reload = true;
        }
        true
    }
}

/// Whether a living entity's label is lowered by half its height, as java18's
/// `RendererLivingEntity.renderName` lowers a child's: java17's `passSpecialRender`
/// (`client/renderer/entity/RendererLivingEntity.java:414-467`) draws every label at `height + 0.5`,
/// a child's too.
pub(super) fn label_lowered(child: bool, version: mc_version::GameVersion) -> bool {
    child && !version.is_1_7_10()
}

/// java17 `RenderLiving.canRenderName` (`client/renderer/entity/RenderLiving.java:20-23`) and
/// the label text, for a mob of a 1.7.10 connection (players take the driver's player rule).
///
/// `EntityLiving.getAlwaysRenderNameTagForRender` is `getAlwaysRenderNameTag()`, the watched
/// CustomNameVisible byte (`entity/EntityLiving.java:962-970`; 1.7.10's index 11, kept at 1.8.9's
/// index 3), so a mob with it set is labelled wherever the gate allows, not only under the
/// crosshair as in 1.8.9, whose `EntityLivingBase.getAlwaysRenderNameTagForRender` is `false`.
/// The text is `getCommandSenderName()` (`EntityLiving.java:932-935`): the custom name or,
/// without one, the translated `entity.<EntityList name>.name` (`entity/Entity.java:1862-1872`).
/// The gate is `RendererLivingEntity.canRenderName` (`:469-472`): 1.7.10 has no spectators, and a
/// mob's `isInvisibleToPlayer` is `isInvisible()`. `always_named` is the Nametags option as in
/// 1.8.9: a mob with a custom name is labelled unpointed. In 1.7.10 only the living renderers and
/// the item frame draw labels, so no other entity gets one.
#[allow(clippy::too_many_arguments)]
pub(super) fn living_nameplate_label_v5(
    network_id: i32,
    tracked: &crate::sync::entities::TrackedEntity,
    world: &mc_world::World,
    pointed_network_id: Option<i32>,
    gui_enabled: bool,
    has_rider: bool,
    language: &mc_assets::Language,
    always_named: bool,
) -> Option<String> {
    if !tracked.kind.is_living() {
        return None;
    }
    tracked
        .with_watched(world, |watched| {
            if !super::generic_nameplate_eligible(
                gui_enabled,
                watched.is_invisible(),
                false,
                has_rider,
            ) {
                return None;
            }
            let custom = watched.custom_name();
            let named =
                custom.is_some() && (always_named || pointed_network_id == Some(network_id));
            if !watched.custom_name_visible() && !named {
                return None;
            }
            if let Some(name) = custom {
                return Some(super::display_name_label(name));
            }
            let key = format!("entity.{}.name", tracked.kind.entity_type()?.name());
            Some(super::display_name_label(language.tr(&key)))
        })
        .flatten()
}

#[cfg(test)]
#[path = "ui_v5_tests.rs"]
mod tests;
