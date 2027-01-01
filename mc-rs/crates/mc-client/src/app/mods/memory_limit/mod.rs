//! The memory limit (`GameSettings::memory_limit`): keeps a memory leak from filling up the
//! player's PC.
//!
//! A thread watches the game's memory ([`watch`]) and decides by rules that tests can feed with any
//! PC and any leak ([`rules`]). What it wants done to the game happens here, on the game thread,
//! between two frames:
//! 1. **Warn**: give back what the allocator holds, write the game's counters into the log beside
//!    the thread's report, one notice.
//! 2. **Leave** the world the way the pause menu's Disconnect does, and say why on the disconnect
//!    screen.
//! 3. **Close** the game in good order, when that did not help and the memory comes close to the
//!    cap that the system enforces ([`mc_render::memory_limit::cap`]).
//!
//! Only the game itself has a watch ([`Client::memory_limit_before_start`], from `main`). A client
//! in a test, a benchmark or a tool is never limited.

mod leak;
mod note;
mod report;
mod rules;
mod watch;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mc_render::memory_limit::in_words;
use mc_render::memory_limit::look::Card;
use mc_render::Gpu;
use mc_ui::font::component::ChatComponent;
use mc_ui::screens::aero_title::update_notice::NoticeView;
use mc_ui::screens::connect::{ConnectionParent, DisconnectedScreen};
use mc_ui::screens::options::memory_limit::MemoryLimitStatus;

use self::leak::Leak;
use self::note::{Entry, Note};
use self::rules::{Act, Game, Reason, Warning};
use self::watch::{Order, Watch};
use super::{Client, ScreenCtx, Ui};

/// How much longer than an achievement the notice stays.
const NOTICE_LONGER_MS: i64 = 5_000;
/// The item on the notice: a water bucket.
const NOTICE_ITEM: i16 = 326;
/// How often the allocator gives back what was freed, until it is clear what leaving did.
const COLLECT_EVERY: Duration = Duration::from_secs(1);

/// The game's side of the memory limit.
#[derive(Default)]
pub(crate) struct MemoryLimitState {
    /// This is the game itself: the watch starts with the graphics device.
    armed: bool,
    watch: Option<Watch>,
    note: Arc<Note>,
    /// The resource packs are being loaded again right now.
    reloading: bool,
    /// Another window has the focus.
    unfocused: bool,
    /// The world the limit left, until it is clear what that freed.
    left: Option<Left>,
    /// When the allocator is next asked for what that has freed since; `None` for now.
    collect_at: Option<Instant>,
    /// The game closes itself: what the player is told.
    closing: Option<Entry>,
    /// The title screen's card about the last game.
    card: Option<NoticeView>,
    leak: Option<Leak>,
}

/// Why the disconnect screen is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Left {
    reason: Reason,
    used: u64,
    limit: u64,
    /// It was a replay that was watched, not a server.
    replay: bool,
}

impl Left {
    fn title(&self) -> &'static str {
        match self.reason {
            Reason::Limit => "Memory limit reached",
            Reason::PcFull => "Your PC was running out of memory",
        }
    }

    /// The screen's message; `helped` once it is known what leaving freed.
    fn message(&self, helped: Option<bool>) -> String {
        let used = in_words(self.used);
        let why = match self.reason {
            Reason::Limit => format!(
                "Aero was using {used} of memory and the limit is {}.",
                in_words(self.limit)
            ),
            Reason::PcFull => format!("Aero was using {used} of it and needed more."),
        };
        let did = if self.replay {
            "It closed the replay to protect your PC."
        } else {
            "It left the world to protect your PC."
        };
        let now = match helped {
            None => "Freeing the memory...",
            Some(true) => "The memory is free again, so you can keep playing.",
            Some(false) => "Most of it is still in use. Please restart the game.",
        };
        let mut text = format!("{why}\n{did}\n\n{now}");
        if self.reason == Reason::Limit {
            text.push_str("\nYou can change the limit in Video Settings.");
        }
        text
    }
}

/// The notice's two lines for `warning`.
fn notice(warning: Warning, order: &Order, shaders: bool) -> (&'static str, String) {
    match warning {
        Warning::High | Warning::Growing => (
            "Memory is filling up",
            format!(
                "{} of {} in use",
                in_words(order.used),
                in_words(order.limit)
            ),
        ),
        Warning::PcShort => (
            "PC memory is almost full",
            "Close other programs".to_owned(),
        ),
        Warning::Graphics => (
            "Graphics memory is full",
            if shaders {
                "Lower shader quality".to_owned()
            } else {
                "Lower render distance".to_owned()
            },
        ),
    }
}

impl MemoryLimitState {
    /// The title screen's card about the last game, if it ended because of its memory.
    pub(crate) fn card(&self) -> Option<&NoticeView> {
        self.card.as_ref()
    }

    /// The player closed that card.
    pub(crate) fn dismiss_card(&mut self) {
        self.card = None;
    }
}

impl Client {
    /// Before the window opens (`main`): this is the game itself, so its memory is watched from the
    /// moment it has a graphics device, and the title screen says it when the last game ended
    /// because of its memory.
    pub fn memory_limit_before_start(&mut self) {
        let (note, last) = Note::open(&self.config.game_dir);
        if let Some(last) = last {
            tracing::warn!(
                closed = last.closed,
                "the last game ended because of its memory. {}",
                last.sentence()
            );
        }
        *self.memory_limit = MemoryLimitState {
            armed: true,
            note: Arc::new(note),
            card: last.map(|last| last.card()),
            leak: Leak::from_env(),
            ..MemoryLimitState::default()
        };
    }

    /// The graphics device exists (`ShellApp::init`): the watch starts.
    pub(crate) fn memory_limit_context_ready(&mut self, gpu: &Gpu) {
        if self.memory_limit.armed && self.memory_limit.watch.is_none() {
            self.memory_limit.watch = Watch::start(
                self.memory_limit_word(),
                Card::of(&gpu.adapter_info()),
                gpu.device.clone(),
                Arc::clone(&self.memory_limit.note),
            );
        }
    }

    /// The option and what the game is doing, for the watch.
    fn memory_limit_word(&self) -> u32 {
        watch::pack(
            self.settings.memory_limit,
            Game {
                in_world: self.session.is_some() || self.replay_is_active(),
                loading: self.is_loading()
                    || self.memory_limit.reloading
                    || self.tw_shaders.loads_maps(),
                focused: !self.memory_limit.unfocused,
            },
        )
    }

    /// Every frame before anything else (`ShellApp::before_ticks`): tell the watch what the game is
    /// doing and carry out what it wants. A compare and a load in normal play.
    pub(crate) fn memory_limit_frame(&mut self) {
        if self.memory_limit.watch.is_none() {
            return;
        }
        let word = self.memory_limit_word();
        let state = &mut self.memory_limit;
        let Some(watch) = &mut state.watch else {
            return;
        };
        watch.tell(word);
        let orders = watch.orders();
        let in_world = self.session.is_some() || self.tw_play.playback.is_some();
        if let Some(leak) = &mut state.leak {
            leak.step(in_world, Instant::now(), watch.device().as_ref());
        }
        // A world goes piece by piece: what is freed after the leave would stay with the
        // allocator, and look as if it were still in use.
        if state.left.is_some() && !in_world {
            let now = Instant::now();
            if state.collect_at.is_none_or(|at| now >= at) {
                state.collect_at = Some(now + COLLECT_EVERY);
                mc_render::w21_mb::collect_freed_memory("memory limit");
            }
        }
        for order in orders {
            match order.act {
                Act::Warn(warning) => self.memory_limit_warn(warning, &order),
                Act::Leave(reason) => self.memory_limit_leave(reason, &order),
                Act::Settled { helped } => self.memory_limit_settled(helped),
                Act::Close(reason) => self.memory_limit_close(reason, &order),
                // The watch does these itself.
                Act::Raise(..) | Act::End => {}
            }
        }
    }

    /// Around loading the resource packs again: the watch gives that all the room it needs.
    pub(crate) fn memory_limit_reloading(&mut self, reloading: bool) {
        self.memory_limit.reloading = reloading;
        let word = self.memory_limit_word();
        if let Some(watch) = &mut self.memory_limit.watch {
            watch.tell(word);
        }
    }

    /// `ShellApp::on_focus_changed`.
    pub(crate) fn memory_limit_focus_changed(&mut self, focused: bool) {
        self.memory_limit.unfocused = !focused;
    }

    /// The game drops its graphics device.
    pub(crate) fn memory_limit_release_device(&mut self) {
        if let Some(watch) = &self.memory_limit.watch {
            watch.release_device();
        }
    }

    /// What Video Settings' Memory Limit option shows; `None` where nothing is watched.
    pub(crate) fn memory_limit_status(&self) -> Option<MemoryLimitStatus> {
        let status = self.memory_limit.watch.as_ref()?.status()?;
        Some(MemoryLimitStatus {
            ram: status.ram,
            auto: status.auto,
            used: status.used,
        })
    }

    /// Whether the game is closing because of its memory limit.
    #[must_use]
    pub fn memory_limit_closing(&self) -> bool {
        self.memory_limit.closing.is_some()
    }

    /// The game loop has ended normally (`main`). When the game closed itself because of its memory
    /// and the caller shows messages, this is what to say. The next start says it too, unless the
    /// player has read it here ([`Self::memory_limit_told`]).
    pub fn memory_limit_ended(&mut self, shows_messages: bool) -> Option<String> {
        let closing = self.memory_limit.closing.take();
        if closing.is_none() {
            self.memory_limit.note.remove();
        }
        closing
            .filter(|_| shows_messages)
            .map(|entry| entry.message())
    }

    /// The player has read that message.
    pub fn memory_limit_told(game_dir: &Path) {
        note::forget(game_dir);
    }

    /// Step 1.
    fn memory_limit_warn(&mut self, warning: Warning, order: &Order) {
        self.memory_limit_log_counters();
        mc_render::w21_mb::collect_freed_memory("memory limit");
        // A video shows what the replay shows, and nothing of today's.
        if self.export_running() {
            return;
        }
        let shaders = self.tw_shaders.core().running().is_some();
        if warning == Warning::Graphics {
            tracing::warn!(
                "graphics memory: {} in use, {} are given to the game; lower the render distance, \
                 the shader pack's quality or the resource pack's resolution",
                in_words(order.graphics.0),
                in_words(order.graphics.1)
            );
        }
        let (title, detail) = notice(warning, order, shaders);
        self.memory_limit_notice(title, detail);
    }

    /// A notice at the top right, like an achievement.
    fn memory_limit_notice(&mut self, title: &str, detail: String) {
        let icon = mc_protocol::ItemStack {
            item_id: NOTICE_ITEM,
            count: 1,
            damage: 0,
            nbt: None,
        };
        let now_ms = self.started.elapsed().as_millis() as i64;
        self.achievement_toast
            .display_for(title, detail, Some(icon), now_ms, NOTICE_LONGER_MS);
    }

    /// The game's own counters, beside the thread's report.
    fn memory_limit_log_counters(&self) {
        let (chunks, entities, players) = self.session.as_ref().map_or((0, 0, 0), |session| {
            let state = session.state();
            (
                state.world.loaded_chunk_count(),
                state.entities.len(),
                state.players.len(),
            )
        });
        let terrain = self
            .render
            .as_ref()
            .map(|render| render.terrain.borrow().gpu_memory());
        tracing::warn!(
            chunks,
            entities,
            players,
            sections = self.uploaded_section_count(),
            waiting = self.mesh_queue_len() + self.mesh_queue_deferred_len(),
            meshing = self.mesh_queue_in_flight_len(),
            particles = self.particles.len(),
            skins = self.appearance.skins.ready_len(),
            recording = self.rec.recording(),
            replay = self.replay_is_active(),
            export = self.export_running(),
            ?terrain,
            "memory: the game's own counters"
        );
    }

    /// Step 2: leave the world or the replay the way the player would, and say why.
    fn memory_limit_leave(&mut self, reason: Reason, order: &Order) {
        let replay = self.replay_is_active();
        if self.session.is_none() && !replay {
            // The player was faster.
            return;
        }
        self.memory_limit_log_counters();
        if self.export_running() {
            self.export_cancel();
        }
        // The pause menu's Disconnect: the same packets, a recording is finished and kept, and it
        // leads to the server list (a replay to the title screen).
        self.disconnect_to_server_list();
        let parent = if replay {
            ConnectionParent::MainMenu
        } else {
            ConnectionParent::Multiplayer
        };

        let left = Left {
            reason,
            used: order.used,
            limit: order.limit,
            replay,
        };
        let mut screen = DisconnectedScreen::with_parent(
            left.title(),
            ChatComponent::text(left.message(None)),
            parent,
        )
        .with_restart();
        if replay {
            screen = screen.with_back_label("Back to Title Screen");
        }
        let ctx = ScreenCtx::new(self.resolution(854, 480), 0.0);
        screen.init(&ctx, &self.font, &self.assets.language);
        self.prepare_modal_input();
        self.ui = Ui::Disconnected(Box::new(screen));
        self.memory_limit.left = Some(left);
        self.memory_limit.collect_at = None;
    }

    /// Some seconds later: what leaving did, on the screen that is still up. A player who has gone
    /// on already hears only bad news.
    fn memory_limit_settled(&mut self, helped: bool) {
        let Some(left) = self.memory_limit.left.take() else {
            return;
        };
        match &mut self.ui {
            Ui::Disconnected(screen) if screen.offers_restart() => screen.set_message(
                ChatComponent::text(left.message(Some(helped))),
                &self.assets.language,
            ),
            _ if !helped => {
                self.memory_limit_notice("Memory is still full", "Restart the game soon".to_owned())
            }
            _ => {}
        }
    }

    /// Step 3 in good order: leave whatever is open and quit.
    fn memory_limit_close(&mut self, reason: Reason, order: &Order) {
        self.memory_limit_log_counters();
        self.memory_limit.closing = Some(Entry {
            closed: true,
            reason,
            used: order.used,
            limit: order.limit,
        });
        if self.export_running() {
            self.export_cancel();
        }
        if self.session.is_some() || self.replay_is_active() {
            self.disconnect();
        }
        self.quit();
    }
}

#[cfg(test)]
mod tests;
