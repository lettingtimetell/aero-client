//! When a screen's mouse and key events are handled: vanilla's inside the tick, the client's own
//! UI in the frame.
//!
//! A child of `app::driver` (declared there), so it reaches `Client`'s private fields. The shell
//! reaches it through three one-line hooks: [`Client::queue_screen_input`] in `ShellApp::frame`
//! (ahead of the screen pass it stands in for in a live session), [`Client::tick_screen_input`] in
//! `ShellApp::tick` after the death and sleep screens, and [`Client::tick_game_keys`] in
//! `handle_game_input` between the wheel's hotbar step and the hotbar keys.
//!
//! # Vanilla's order
//!
//! Vanilla reads the mouse and the keyboard only inside `runTick` (java18
//! `client/Minecraft.java`; java17 has the same structure). `currentScreen.handleInput()` (java18
//! `:1796`, java17 `:1607`) gives an open screen every event queued since the last tick: after
//! `updateController` (`:1761`; `:1569`) and the death and sleep screens (`:1771-1785`;
//! `:1579-1593`), before the screen's `updateScreen`, the tick's game input and the player's
//! movement packet (`theWorld.updateEntities()`, `:2207`; `:1969`). With no screen open, the
//! tick's mouse loop (`:1838`; `:1652`: the bindings and the hotbar wheel) and then its keyboard
//! loop (`:1904`; `:1710`: Escape at `:1948`; `:1753`, F1, F3 and its chords, F2 and F11) read
//! them. So every packet a screen sends (a window click, a creative slot, a closed window, an
//! enchantment, a chat line, a sign, a book, a respawn) leaves in the tick before that tick's
//! movement packet, and an event that arrives between two ticks waits for the next one, up to
//! 50 ms.
//!
//! # Here
//!
//! The shell receives events between frames and runs a frame's ticks before the frame. In a live
//! session (either version; not a replay being watched, a diagnostic run or the startup load) the
//! frame therefore only queues vanilla's events, one batch per frame with that frame's pointer
//! ([`Client::queue_screen_input`]), and runs the pass's pointer half (the hover, the layout a new
//! window needs, the per-frame drag of the screens that poll it, java `GuiButton.drawButton`).
//! Each tick first takes the events no frame has seen yet, so an event is handled in the first
//! tick after it arrives, then hands the batches to the same `Client::handle_screen_input` the
//! frame used to call: at `handleInput`'s point when a screen is open
//! ([`Client::tick_screen_input`]), at the keyboard loop's otherwise
//! ([`Client::tick_game_keys`]). Like `GuiScreen.handleInput` (java18
//! `client/gui/GuiScreen.java:582-598`, java17 `client/gui/GuiScreen.java:240-256`), a tick hands
//! over every mouse event first, oldest first, each with its frame's pointer, and then every key,
//! oldest first: a key typed just before a click in the same tick reaches the screen after it. In
//! the keyboard loop each key goes to whatever is open when it is read, so a key that opens a
//! screen (Escape) hands the later ones to it (java18 `client/Minecraft.java:1942`, java17
//! `:1747`), and those keep their bindings' presses through that screen's unpress, as vanilla's
//! loop applies each key's binding edge as it reads it (java18 `:1907-1912`, java17
//! `:1712-1717`): a hotbar key or the drop key after an Escape still counts.
//!
//! Two kinds of event are never queued ([`Route`]):
//!
//! * The client's own UI, which has no vanilla counterpart, is handled in the frame after the
//!   frame's ticks, exactly as it always was: its screens (the mod menu with its HUD editor, the
//!   replay browser and controls, the accounts screen, the join question) and its widgets over
//!   the chat (the media widget, the client's own links, the right-click copy). A tick that meets
//!   one leaves it to the frame; vanilla's events after it are still handled in that tick. If the
//!   tick opens a screen (or the focus goes) first, the frame drops it.
//! * The game's own mouse events, a button or the wheel with no screen up, are handled as soon as
//!   a pass sees them: in a tick that is its screen phase, before the keyboard loop, as vanilla's
//!   mouse loop runs before its keyboard loop (java18 `client/Minecraft.java:1838`, `:1904`;
//!   java17 `:1652`, `:1710`). The game reads its bindings, not these events; what is left is a
//!   zoom taking a notch, the hotbar step (applied in the tick's game input either way) and the
//!   client's click counter, which so counts the clicks the game takes as in-game clicks. A click
//!   that comes with the inventory key is one: vanilla's mouse loop takes it (`KeyBinding.onTick`,
//!   java18 `:1851`), the inventory's `displayGuiScreen` then unpresses it
//!   (`KeyBinding.unPressAllKeys`, java18 `:1012` and `:1474`, java17 `:776` and `:1290`) before
//!   the tick's attack and use (java18 `:2147-2159`, java17 `:1909-1919`), and it never reaches
//!   the inventory.
//!
//! What waits for the tick follows LWJGL's queues, which vanilla keeps across a focus change and
//! across a screen opening over another (`setIngameNotInFocus` acts only while the game has the
//! pointer, java18 `:1470-1478`, java17 `:1286-1294`): a focus change drops nothing (the button
//! holding the mouse capture, the first pressed while none held it, then gets its release queued,
//! as LWJGL queues one for it alone when it loses the capture), and a window the server opens over
//! another gets the clicks queued for the old one. A screen opened from the game drops what was
//! queued before it (vanilla's ungrab discards the mouse events; the client drops the keys too, as
//! it always dropped the rest of a frame's input then), and a screen's mouse events that reach the
//! game after the screen closed are
//! dropped (vanilla's grab discards them). In a 1.7.10 session the packets the frame's own
//! handling sends wait for the tick as well (`app/send_sites_v5.rs`); in a 1.8.9 one they leave
//! when they are sent, as before.
//!
//! # Not modelled
//!
//! Once an event of the screen phase has closed or replaced the open screen, vanilla's
//! `handleInput` hands the tick's other events to the screen it started with, which is no longer
//! shown but can still act: an Enter after a click on a chat link that opened the link question
//! sends the line and closes the question (the same chat, with what was typed, is what the
//! question returns to); a key after a click on a beacon's Done or Cancel clicks the beacon's
//! window or closes it with a C0D; an Enter after a click on a command block's Done sends the
//! command again; a second click on a book's Done or on the death screen's Respawn sends the book
//! or the respawn again; a key after a click on a sign's Done writes on the sign; an Escape after
//! a button opened another screen closes that one. The client drops what is left after a mouse
//! event (one later in the same batch reaches whatever is open by then), and the keys left after
//! a key that closed the screen go to the game (after one that replaced it, they are dropped). A
//! key the keyboard loop reads after an Escape keeps its binding's press but not its held state:
//! vanilla's stays held, and with the screen up neither vanilla nor the shell sees its release. A
//! screen opened from the game drops the keys queued before it, which vanilla's next screen would
//! read.

use mc_render::{InputState, KeyBindings, MouseEventKind, TimedMouseEvent};
use mc_ui::screen_stack::ScreenCtx;
use mc_ui::screens::chat::ChatLayout;
use winit::event::{MouseButton, MouseScrollDelta};

use super::{Client, Ui};
use crate::app::input::{merge_screen_events, KeyPress, ScreenInputEvent};

/// One frame's screen input, waiting for the tick.
#[derive(Debug)]
struct Batch {
    /// The pointer in window pixels, as `InputState::cursor` gave it.
    cursor: (f64, f64),
    /// The framebuffer size the pointer is measured in.
    size: (u32, u32),
    /// [`ScreenInput::from_game`] when queued.
    opened: u64,
    /// Whether the game was in front (no screen) when queued.
    in_game: bool,
    keys: Vec<KeyPress>,
    mouse: Vec<TimedMouseEvent>,
}

/// When an event of the screen pass is handled (module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// Vanilla's: queued for the tick.
    Tick,
    /// The game's own mouse events (no screen up): as soon as a pass sees them.
    Now,
    /// The client's own UI: in the frame, after the frame's ticks.
    Frame,
}

/// The screen input a live session's frames queue for the tick.
#[derive(Debug, Default)]
pub(super) struct ScreenInput {
    /// Oldest first.
    batches: Vec<Batch>,
    /// What a tick left to the frame (the client's own UI's events), each with the input epoch
    /// the tick saw it in.
    deferred: Vec<(ScreenInputEvent, u64)>,
    /// How many screens opened from the game (vanilla's ungrab): a batch from before one is
    /// dropped.
    from_game: u64,
    /// The keys the tick's keyboard loop read after the last screen it opened, whose bindings
    /// keep their presses through that screen's unpress ([`Client::tick_game_keys`]).
    repress: Vec<winit::keyboard::KeyCode>,
    /// The last frame's framebuffer size, for the events a tick takes itself.
    size: (u32, u32),
    /// The pointer and size of the last batch: a frame with no event and the pointer where it was
    /// queues nothing.
    last: Option<((f64, f64), (u32, u32))>,
    /// The input a batch or an event is handed to `handle_screen_input` in (kept for the next).
    replay: InputState,
    /// One bit per mouse button whose press was handled at once (`Now`), and one per button whose
    /// press was the client's own UI's (`Frame`): its release goes the same way.
    pressed_now: u32,
    pressed_frame: u32,
    /// The button holding the mouse capture, as LWJGL takes it: the first pressed while no button
    /// held it, until its own release; with the route its press took. A focus loss releases it
    /// ([`Client::release_queued_presses_on_focus_loss`]).
    capture: Option<(u16, Route)>,
    /// The press handed to `handle_screen_input` on its own (kept, so it allocates once).
    one_key: Vec<KeyPress>,
    /// Test only: handle a live session's events in the frame, as before (the negative control
    /// of the tests that need the tick).
    #[cfg(test)]
    pub(super) at_frame_time: bool,
}

impl ScreenInput {
    #[cfg(test)]
    fn at_frame_time(&self) -> bool {
        self.at_frame_time
    }

    #[cfg(not(test))]
    fn at_frame_time(&self) -> bool {
        false
    }

    /// The route of `button`'s release: where its press went.
    fn release_route(&self, button: u16) -> Route {
        let Some(bit) = 1u32.checked_shl(u32::from(button)) else {
            return Route::Tick;
        };
        if self.pressed_now & bit != 0 {
            Route::Now
        } else if self.pressed_frame & bit != 0 {
            Route::Frame
        } else {
            Route::Tick
        }
    }

    /// Note an edge of `button` and where it went.
    fn note_button(&mut self, button: u16, pressed: bool, route: Route) {
        // LWJGL (`WindowsDisplay.handleMouseButton`) takes the capture on a press only while it
        // holds none, and gives it back on that button's release.
        match self.capture {
            None if pressed => self.capture = Some((button, route)),
            Some((held, _)) if held == button && !pressed => self.capture = None,
            _ => {}
        }
        let Some(bit) = 1u32.checked_shl(u32::from(button)) else {
            return;
        };
        self.pressed_now &= !bit;
        self.pressed_frame &= !bit;
        match (pressed, route) {
            (true, Route::Now) => self.pressed_now |= bit,
            (true, Route::Frame) => self.pressed_frame |= bit,
            _ => {}
        }
    }
}

/// The winit button `InputState` records as LWJGL button `index` (the inverse of
/// `mc_render::Input::from`).
fn mouse_button(index: u16) -> MouseButton {
    match index {
        0 => MouseButton::Left,
        1 => MouseButton::Right,
        2 => MouseButton::Middle,
        3 => MouseButton::Back,
        4 => MouseButton::Forward,
        other => MouseButton::Other(other),
    }
}

/// Queue `event` on `input` as it arrived: its button or wheel, receipt time and sequence.
fn push_mouse_event(input: &mut InputState, event: &TimedMouseEvent) {
    match event.kind {
        MouseEventKind::Button { button, pressed } => {
            input.on_mouse_button_at_ms_with_sequence(
                mouse_button(button),
                pressed,
                event.at_ms,
                event.sequence,
            );
        }
        MouseEventKind::Wheel { delta } => input.on_scroll_at_ms_with_sequence(
            MouseScrollDelta::LineDelta(0.0, delta),
            event.at_ms,
            event.sequence,
        ),
    }
}

impl Client {
    /// The shell frame's screen pass in a live session, ahead of `handle_screen_input` in
    /// `ShellApp::frame`: hand the client's own UI and the in-game wheel their events now (with
    /// what the tick left to the frame first), queue vanilla's with the frame's pointer for the
    /// tick, and run the pass's pointer half. `false`, having done nothing else, when the session's
    /// events are handled in the frame (no session, a replay being watched, a diagnostic run, the
    /// startup load): the caller runs its pass as before.
    pub(crate) fn queue_screen_input(
        &mut self,
        input: &mut InputState,
        width: u32,
        height: u32,
    ) -> bool {
        self.screen_input.size = (width, height);
        if !self.screen_input_in_tick() {
            // What a live session queued or left to the frame before it ended goes first.
            self.handle_deferred_screen_input(input.cursor(), (width, height));
            self.replay_screen_input();
            return false;
        }
        self.route_screen_input(input, (width, height), false);
        // The pass with nothing queued is its pointer half. A container's drag reacts to a move
        // event (java `GuiScreen.handleMouseInput`'s `mouseClickMove`), so this frame's move
        // waits for the tick with the rest: the pass must not see it as one.
        let drag_window = self.screen_drag_cursor_window;
        self.sample_screen_cursor(input, width, height);
        self.screen_drag_cursor_window = self.cursor_window;
        self.hold_screen_packets_v5(true);
        self.handle_screen_input(input, width, height);
        self.hold_screen_packets_v5(false);
        self.screen_drag_cursor_window = drag_window;
        true
    }

    /// The tick's screen phase, `currentScreen.handleInput()` (`ShellApp::tick`, after the death
    /// and sleep screens and before the screen update and the game input): in a live session,
    /// route the events no frame has seen yet as the frame would (with the pointer now), then,
    /// when a screen is open, hand every batch to `handle_screen_input`, oldest first. With no
    /// screen open the batches wait for the keyboard loop ([`Client::tick_game_keys`]). A packet
    /// a 1.7.10 frame held goes out first.
    pub(crate) fn tick_screen_input(&mut self, input: &mut InputState) {
        self.release_screen_packets_v5();
        if self.diagnostic_progress.is_some() {
            return;
        }
        let size = self.screen_input.size;
        if self.screen_input_in_tick() && size.0 > 0 && size.1 > 0 {
            self.route_screen_input(input, size, true);
        }
        if !matches!(self.ui, Ui::InGame) {
            self.replay_screen_input();
        }
    }

    /// The tick's keyboard loop (`handle_game_input`, after the wheel's hotbar step and before
    /// the hotbar keys; java18 `client/Minecraft.java:1904`, java17 `:1710`): the in-game keys
    /// queued since the last tick, Escape, F1, F3 and the rest, oldest first, each to whatever is
    /// open when it is read (module docs). If one opened a screen, the bindings are unpressed
    /// (`displayGuiScreen`'s `unPressAllKeys`) and the keys read after the last screen opened
    /// press theirs again: vanilla's loop applies each key's binding edge as it reads it (java18
    /// `:1907-1912`, java17 `:1712-1717`), so a hotbar key or the drop key after an Escape still
    /// counts (`:2077`, `:2105`). Only the press is applied, not the held state (module docs).
    /// With a screen open at the screen phase the batches were already handled there.
    pub(super) fn tick_game_keys(&mut self, keys: &mut KeyBindings) {
        self.screen_input.repress.clear();
        self.replay_screen_input();
        self.apply_pending_unpress(keys);
        for code in self.screen_input.repress.drain(..) {
            let input = mc_render::Input::Key(code);
            keys.set_state(input, true);
            keys.set_state(input, false);
        }
    }

    /// On a focus loss (`note_focus_changed_at`): the mouse capture goes, and if the button holding
    /// it had its press queued, its release is queued, at the last pointer and after everything
    /// queued. LWJGL takes the capture on a press only while it holds none and, when it loses it
    /// (Alt-Tab), queues a release for the captured button alone (`WindowsDisplay`), so vanilla's
    /// screen sees that press end: a drag ends where it was, a press not yet handed over is a
    /// plain click, and a second button pressed during the first's drag stays unreleased. `true`
    /// when it queued one: that release, not the focus edge, then ends the screen's held button
    /// (`event_button`).
    pub(super) fn release_queued_presses_on_focus_loss(&mut self) -> bool {
        let in_game = matches!(self.ui, Ui::InGame);
        let state = &mut self.screen_input;
        let (Some((button, Route::Tick)), Some((cursor, size))) =
            (state.capture.take(), state.last)
        else {
            return false;
        };
        let release = TimedMouseEvent {
            kind: MouseEventKind::Button {
                button,
                pressed: false,
            },
            at_ms: 0,
            // After every event queued so far.
            sequence: u64::MAX,
        };
        state.batches.push(Batch {
            cursor,
            size,
            opened: state.from_game,
            in_game,
            keys: Vec::new(),
            mouse: vec![release],
        });
        true
    }

    /// Before a screen opens (`prepare_modal_input`): if the game was in front, the batches queued
    /// so far are dropped (vanilla's ungrab discards LWJGL's mouse queue, `Mouse.setGrabbed`; the
    /// client drops their keys too, as it drops the rest of a frame's input then). A screen
    /// opening over another keeps them for it.
    pub(super) fn note_screen_opening(&mut self) {
        if matches!(self.ui, Ui::InGame) {
            self.screen_input.from_game = self.screen_input.from_game.wrapping_add(1);
        }
    }

    /// Whether this session's screen events wait for the tick: a live session whose ticks the
    /// shell runs (not a replay being watched, not a diagnostic run, not the startup load). It
    /// runs every frame and every tick, so the cheapest test goes first.
    fn screen_input_in_tick(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| !session.is_driven())
            && !self.screen_input.at_frame_time()
            && self.diagnostic_progress.is_none()
            && !self.is_loading()
            && !self.tw_rb_owns_ticks()
    }

    /// Take the presses the keyboard holds and the mouse events `input` holds, in the order they
    /// arrived, and route each ([`Route`]): the client's own UI and the game's own mouse events
    /// are handled now, one at a time, as the frame's pass would handle them (their packets held
    /// in a 1.7.10 frame), and vanilla's are queued with `input`'s pointer, measured in `size`. In
    /// a tick (`in_tick`), the client's own UI's events are left to the frame instead (only they:
    /// what follows them is handled in the tick as usual); the frame takes them first, unless a
    /// screen opened or the focus went since (module docs).
    fn route_screen_input(&mut self, input: &mut InputState, size: (u32, u32), in_tick: bool) {
        let keys = self.keyboard.drain_presses();
        let mouse = input.drain_all_mouse_events();
        let cursor = input.cursor();
        let epoch = self.input_epoch;
        let mut deferred = if in_tick {
            Vec::new()
        } else {
            std::mem::take(&mut self.screen_input.deferred)
        };
        deferred.retain(|&(_, seen)| seen == epoch);
        let (mut queued_keys, mut queued_mouse) = (Vec::new(), Vec::new());
        if !keys.is_empty() || !mouse.is_empty() || !deferred.is_empty() {
            // The routing hit-tests the pointer the pass would.
            self.sample_screen_cursor(input, size.0, size.1);
            let deferred = deferred.into_iter().map(|(event, _)| event);
            for event in deferred.chain(merge_screen_events(keys, mouse)) {
                // As in the frame's pass: once a screen opens or the focus goes, the rest is
                // dropped.
                if self.input_epoch != epoch {
                    break;
                }
                let route = self.screen_route(&event, size);
                if let ScreenInputEvent::Mouse(TimedMouseEvent {
                    kind: MouseEventKind::Button { button, pressed },
                    ..
                }) = event
                {
                    self.screen_input.note_button(button, pressed, route);
                }
                match event {
                    _ if in_tick && route == Route::Frame => {
                        self.screen_input.deferred.push((event, epoch));
                    }
                    _ if route != Route::Tick => {
                        self.handle_screen_event_now(event, cursor, size, !in_tick);
                    }
                    ScreenInputEvent::Key(press) => queued_keys.push(press),
                    ScreenInputEvent::Mouse(event) => queued_mouse.push(event),
                }
            }
        }
        // Without an event, only a move over an open container matters (its `mouseClickMove`).
        let container = matches!(self.ui, Ui::Container(_) | Ui::Creative(_));
        let pointer = (cursor, size);
        let in_game = matches!(self.ui, Ui::InGame);
        let state = &mut self.screen_input;
        let events = !queued_keys.is_empty() || !queued_mouse.is_empty();
        if !events && (!container || state.last == Some(pointer)) {
            return;
        }
        state.last = Some(pointer);
        state.batches.push(Batch {
            cursor,
            size,
            opened: state.from_game,
            in_game,
            keys: queued_keys,
            mouse: queued_mouse,
        });
    }

    /// Where `event` goes (module docs): everything while one of the client's own screens or
    /// the replay controls are up, and over the chat the media widget's and the client's own
    /// links' left clicks and any other button (vanilla's chat reacts to the left button only; the
    /// client copies a line on the right one), are the client's; a mouse button or the wheel with
    /// no screen up is the game's, handled at once. A release goes where its press went.
    /// Everything else is vanilla's.
    fn screen_route(&self, event: &ScreenInputEvent, size: (u32, u32)) -> Route {
        if self.ui.is_clients_own() || self.replay_view_wants_cursor() {
            return Route::Frame;
        }
        let ScreenInputEvent::Mouse(event) = event else {
            return Route::Tick;
        };
        match event.kind {
            MouseEventKind::Wheel { .. } if matches!(self.ui, Ui::InGame) => Route::Now,
            MouseEventKind::Wheel { .. } => Route::Tick,
            MouseEventKind::Button {
                button,
                pressed: false,
            } => self.screen_input.release_route(button),
            MouseEventKind::Button { button, .. } => match self.ui {
                Ui::InGame => Route::Now,
                Ui::Chat(_) | Ui::Sleep(_) if button != 0 => Route::Frame,
                Ui::Chat(_) | Ui::Sleep(_)
                    if self.w9_takes_press(0) || self.link_takes_click(size) =>
                {
                    Route::Frame
                }
                _ => Route::Tick,
            },
        }
    }

    /// Whether a left click at the pointer lands on one of the client's own chat links
    /// ([`Client::x2_takes_chat_click`]), hit-tested as `mouse_clicked` does.
    fn link_takes_click(&self, size: (u32, u32)) -> bool {
        let ctx = ScreenCtx::new(self.screen_resolution(size.0, size.1), 0.0);
        let layout = ChatLayout::from_settings(&self.settings);
        let (x, y) = self.cursor;
        let style = self.chat.style_at(x, y, &ctx, &layout, true, &self.font);
        Self::x2_takes_chat_click(style, self.keyboard.modifiers().shift)
    }

    /// One event through `handle_screen_input` on its own, now, at `cursor`: the frame's pass for
    /// that event. A 1.7.10 packet it sends waits for the tick when `hold` (in the frame).
    fn handle_screen_event_now(
        &mut self,
        event: ScreenInputEvent,
        cursor: (f64, f64),
        size: (u32, u32),
        hold: bool,
    ) {
        let mut replay = std::mem::take(&mut self.screen_input.replay);
        replay.clear_held();
        replay.on_cursor_moved(cursor.0, cursor.1);
        match event {
            ScreenInputEvent::Key(press) => {
                let state = &mut self.screen_input;
                state.one_key.push(press);
                self.keyboard.requeue_presses(&mut state.one_key);
            }
            ScreenInputEvent::Mouse(event) => push_mouse_event(&mut replay, &event),
        }
        // A queued container batch measures its moves from the last replayed pointer.
        let drag_window = self.screen_drag_cursor_window;
        if hold {
            self.hold_screen_packets_v5(true);
        }
        self.handle_screen_input(&mut replay, size.0, size.1);
        if hold {
            self.hold_screen_packets_v5(false);
        }
        self.screen_drag_cursor_window = drag_window;
        self.screen_input.replay = replay;
    }

    /// The events a tick left to the frame, when the frame no longer routes (the session ended
    /// in between): each through `handle_screen_input` now, in order, but those from before a
    /// screen opened or the focus went.
    fn handle_deferred_screen_input(&mut self, cursor: (f64, f64), size: (u32, u32)) {
        if self.screen_input.deferred.is_empty() {
            return;
        }
        let epoch = self.input_epoch;
        for (event, seen) in std::mem::take(&mut self.screen_input.deferred) {
            if self.input_epoch != epoch {
                break;
            }
            if seen == epoch {
                self.handle_screen_event_now(event, cursor, size, false);
            }
        }
    }

    /// Hand every queued batch to `handle_screen_input` as vanilla's tick reads its queues: every
    /// mouse event, then every key (java18 `client/gui/GuiScreen.java:582-598`, java17
    /// `:240-256`; and the mouse loop before the keyboard loop, java18 `client/Minecraft.java:1838`
    /// and `:1904`). First each batch's mouse events with its own pointer, oldest first, then
    /// every batch's keys, oldest first, at the last pointer. With a screen open (the screen
    /// phase) the keys go to it, and everything left once a mouse event has closed or replaced it
    /// is dropped (vanilla hands the rest to the screen it started with: module docs). With none
    /// (the keyboard loop) each key goes to whatever is open when it is read. Also dropped: a
    /// batch from before a screen opened from the game ([`Client::note_screen_opening`]), a
    /// screen's mouse events once the game is in front again (vanilla's grab discards them), and a
    /// batch that only moved the pointer while no container is open (only a container reads a
    /// move).
    fn replay_screen_input(&mut self) {
        if self.screen_input.batches.is_empty() {
            return;
        }
        let keyboard_loop = matches!(self.ui, Ui::InGame);
        // Presses no batch holds came after all of them: set aside, then queued again.
        let mut later = self.keyboard.drain_presses();
        let mut batches = std::mem::take(&mut self.screen_input.batches);
        let mut replay = std::mem::take(&mut self.screen_input.replay);
        let opened = self.screen_input.from_game;
        let screen = (self.input_epoch, std::mem::discriminant(&self.ui));
        let same_screen =
            |client: &Self| screen == (client.input_epoch, std::mem::discriminant(&client.ui));
        let mut pointer = None;
        for batch in &batches {
            if !same_screen(self) {
                break;
            }
            if batch.opened != opened {
                continue;
            }
            pointer = Some((batch.cursor, batch.size));
            let mouse: &[TimedMouseEvent] = if batch.in_game || !keyboard_loop {
                &batch.mouse
            } else {
                &[]
            };
            if mouse.is_empty() && !matches!(self.ui, Ui::Container(_) | Ui::Creative(_)) {
                continue;
            }
            replay.clear_held();
            replay.on_cursor_moved(batch.cursor.0, batch.cursor.1);
            for event in mouse {
                push_mouse_event(&mut replay, event);
            }
            self.handle_screen_input(&mut replay, batch.size.0, batch.size.1);
        }
        let mut keys = std::mem::take(&mut self.screen_input.one_key);
        if same_screen(self) {
            for batch in &mut batches {
                if batch.opened == opened {
                    keys.append(&mut batch.keys);
                }
            }
        }
        if let (false, Some((cursor, size))) = (keys.is_empty(), pointer) {
            replay.clear_held();
            replay.on_cursor_moved(cursor.0, cursor.1);
            if keyboard_loop {
                self.replay_keyboard_loop(&mut keys, &mut replay, size);
            } else {
                self.keyboard.requeue_presses(&mut keys);
                self.handle_screen_input(&mut replay, size.0, size.1);
            }
        }
        keys.clear();
        // The allocations stay for the next replay.
        self.screen_input.one_key = keys;
        batches.clear();
        batches.append(&mut self.screen_input.batches);
        self.screen_input.batches = batches;
        self.screen_input.replay = replay;
        self.keyboard.requeue_presses(&mut later);
    }

    /// The keyboard loop's keys (java18 `client/Minecraft.java:1904-1942`, java17 `:1710-1747`),
    /// one at a time, each to whatever is open when it is read: a key that opens a screen (Escape)
    /// hands the later ones to it. Notes the keys read after the last screen opened, for
    /// [`Client::tick_game_keys`] to press their bindings again.
    fn replay_keyboard_loop(
        &mut self,
        keys: &mut Vec<KeyPress>,
        replay: &mut InputState,
        size: (u32, u32),
    ) {
        let mut opened = false;
        let mut one = Vec::new();
        for press in keys.drain(..) {
            let epoch = self.input_epoch;
            let code = (!press.repeat).then_some(press.code);
            one.push(press);
            self.keyboard.requeue_presses(&mut one);
            self.handle_screen_input(replay, size.0, size.1);
            if self.input_epoch != epoch {
                opened = true;
                self.screen_input.repress.clear();
            } else if let (true, Some(code)) = (opened, code) {
                self.screen_input.repress.push(code);
            }
        }
    }

    /// After each event of the screen pass in a live session: send the clicks a key made in a
    /// container (`GuiContainer.keyTyped`'s hotbar swap, pick and drop, which the screen only
    /// queues), so they keep their place among the pass's packets, as vanilla's `handleInput`
    /// sends them, instead of waiting for the tick's backstop drain after the game input.
    pub(super) fn drain_key_clicks(&mut self) {
        if self.screen_input_in_tick() {
            self.drain_container_clicks();
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use mc_protocol::connection::LoginOutcome;
    use mc_protocol::play::{s2c as s2c47, C2SPlay, S2CPlay};
    use mc_protocol::v5::{s2c as s2c5, C2SPlay5, S2CPlay5};
    use mc_render::{Camera, GameSettings, ShellApp, TickCtx};
    use mc_ui::screens::container::v5::open_window_v47;
    use mc_ui::screens::multiplayer::ServerEntry;
    use mc_version::GameVersion;
    use tokio::sync::mpsc::{Sender, UnboundedReceiver};
    use winit::keyboard::KeyCode;

    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};
    use crate::app::input::RawKeyboard;
    use crate::net::{NetHandle, ToGame, ToNet};
    use crate::session::{JoinSettings, Session};
    use crate::sync::WindowEvent;

    /// A joined client, its game directory, and the two ends of its network channel.
    pub(in crate::app::driver) type Joined = (
        Client,
        tempfile::TempDir,
        Sender<ToGame>,
        UnboundedReceiver<ToNet>,
    );

    /// The window the tests click in.
    pub(in crate::app::driver) const WINDOW: (u32, u32) = (854, 480);

    /// A client with an offline `version` session that has joined a world (entity 27), on
    /// channels the test holds; `None` (a skip) without the vanilla jar.
    pub(in crate::app::driver) fn joined(version: GameVersion) -> Option<Joined> {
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
        let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
        let (handle, to_game, to_net) = NetHandle::new_pair();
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
        let join = if version.is_1_7_10() {
            ToGame::PacketV5(Box::new(S2CPlay5::JoinGame(s2c5::JoinGame {
                entity_id: 27,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 2,
                max_players: 20,
                level_type: "flat".to_owned(),
            })))
        } else {
            ToGame::Packet(S2CPlay::JoinGame(s2c47::JoinGame {
                entity_id: 27,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 2,
                max_players: 20,
                level_type: "flat".to_owned(),
                reduced_debug_info: false,
            }))
        };
        to_game.try_send(join).expect("room");
        client.poll_in_place();
        client.drain_v5_before_world(&mut Camera::default());
        assert!(
            client
                .session
                .as_ref()
                .is_some_and(|session| session.phase().is_live()),
            "joined"
        );
        Some((client, dir, to_game, to_net))
    }

    /// The shell frame's screen pass, as `ShellApp::frame` runs it with no diagnostic run
    /// ([`the_shell_runs_the_screen_phase_hooks`]).
    fn frame(client: &mut Client, input: &mut InputState) {
        frame_at(client, input, WINDOW);
    }

    /// [`frame`] in a `(width, height)` window.
    fn frame_at(client: &mut Client, input: &mut InputState, (width, height): (u32, u32)) {
        if !client.queue_screen_input(input, width, height) {
            client.handle_screen_input(input, width, height);
        }
    }

    /// One iteration's tick, as the shell runs it.
    fn tick(client: &mut Client, input: &mut InputState) {
        tick_with(client, input, &mut GameSettings::default());
    }

    /// [`tick`] with the shell's own settings (its key bindings).
    fn tick_with(client: &mut Client, input: &mut InputState, settings: &mut GameSettings) {
        let mut camera = Camera::default();
        ShellApp::before_ticks(client, &mut camera);
        ShellApp::tick(
            client,
            &mut TickCtx {
                input,
                settings,
                camera: &mut camera,
                tick: 1,
            },
        );
    }

    pub(in crate::app::driver) fn drain(to_net: &mut UnboundedReceiver<ToNet>) -> Vec<ToNet> {
        std::iter::from_fn(|| to_net.try_recv().ok()).collect()
    }

    /// The container clicks among `sent`, as (window, slot).
    fn clicks(sent: &[ToNet]) -> Vec<(i32, i16)> {
        sent.iter()
            .filter_map(|message| match message {
                ToNet::Send(C2SPlay::ClickWindow(click)) => {
                    Some((i32::from(click.window_id), click.slot_id))
                }
                ToNet::SendV5(C2SPlay5::ClickWindow(click)) => {
                    Some((i32::from(click.window_id), click.slot_id))
                }
                _ => None,
            })
            .collect()
    }

    /// The C0D packets among `sent`.
    fn closes(sent: &[ToNet]) -> usize {
        sent.iter()
            .filter(|message| {
                matches!(
                    message,
                    ToNet::Send(C2SPlay::CloseWindow(_)) | ToNet::SendV5(C2SPlay5::CloseWindow(_))
                )
            })
            .count()
    }

    /// The chat lines among `sent`.
    fn chat_lines(sent: &[ToNet]) -> Vec<String> {
        sent.iter()
            .filter_map(|message| match message {
                ToNet::Send(C2SPlay::ChatMessage(chat)) => Some(chat.message.clone()),
                _ => None,
            })
            .collect()
    }

    /// A chest as window `id`, the way the client opens the server's S2D.
    fn open_chest(client: &mut Client, id: u8) {
        let chest = open_window_v47(&s2c5::OpenWindow {
            window_id: id,
            inventory_type: 0,
            title: "Chest".to_owned(),
            slot_count: 27,
            use_provided_title: true,
            entity_id: 0,
        })
        .expect("a chest");
        client.react_to_window(&WindowEvent::Open(chest));
        assert!(matches!(client.ui, Ui::Container(_)), "the chest is open");
    }

    /// A left click off the open window's panel (slot -999), pressed and released in two frames.
    fn click_outside(client: &mut Client, input: &mut InputState) {
        input.on_cursor_moved(3.0, 3.0);
        frame(client, input);
        input.on_mouse_button(MouseButton::Left, true);
        frame(client, input);
        input.on_mouse_button(MouseButton::Left, false);
        frame(client, input);
    }

    /// The server's packet: `v5` on a 1.7.10 connection, `v47` on a 1.8.9 one.
    fn from_server(to_game: &Sender<ToGame>, version: GameVersion, v5: S2CPlay5, v47: S2CPlay) {
        let packet = if version.is_1_7_10() {
            ToGame::PacketV5(Box::new(v5))
        } else {
            ToGame::Packet(v47)
        };
        to_game.try_send(packet).expect("room");
    }

    /// The server's S2E for window `id`: a 1.7.10 session applies it in the tick, a 1.8.9 one
    /// before the frame's ticks; either way before the tick's screen phase.
    fn close_from_server(to_game: &Sender<ToGame>, version: GameVersion, id: u8) {
        from_server(
            to_game,
            version,
            S2CPlay5::CloseWindow(s2c5::CloseWindow { window_id: id }),
            S2CPlay::CloseWindow(s2c47::CloseWindow { window_id: id }),
        );
    }

    /// The code of the function whose first line is `signature`, without its comments and
    /// whitespace (a commented-out hook counts as deleted).
    fn body_of(source: &str, signature: &str) -> String {
        let start = source
            .find(signature)
            .unwrap_or_else(|| panic!("`{signature}` is gone"));
        let rest = &source[start..];
        let end = rest.find("\n    }\n").expect("the function's end");
        rest[..end]
            .lines()
            .map(|line| line.split_once("//").map_or(line, |(code, _)| code))
            .flat_map(str::split_whitespace)
            .collect()
    }

    /// The shell runs what these tests and the oracles drive: `ShellApp::frame` hands its screen
    /// input to [`Client::queue_screen_input`] ahead of the frame's own pass, `ShellApp::tick`
    /// runs the screen phase after the death and sleep screens and before the pre-world drain
    /// and the game input, and `handle_game_input` gives the keyboard loop its turn after the
    /// wheel's hotbar step and before the hotbar keys. Deleting any of the hooks fails here.
    #[test]
    fn the_shell_runs_the_screen_phase_hooks() {
        let driver = include_str!("driver.rs");
        let frame = body_of(
            driver,
            "    fn frame(&mut self, ctx: &mut mc_render::FrameCtx<'_>) {",
        );
        assert!(
            frame.contains(
                "ifself.diagnostic_progress.is_none()\
                 &&!self.queue_screen_input(ctx.input,width,height)\
                 {self.handle_screen_input(ctx.input,width,height);}"
            ),
            "the frame's screen pass"
        );
        assert_eq!(frame.matches("handle_screen_input(").count(), 1);
        let tick = body_of(
            driver,
            "    fn tick(&mut self, ctx: &mut mc_render::TickCtx<'_>) {",
        );
        let at = |what: &str| tick.find(what).unwrap_or_else(|| panic!("{what} is gone"));
        let in_world = at("self.drain_v5_in_world(ctx.camera);");
        let death = at("self.tick_death_and_sleep_screens();");
        let screen = at("self.tick_screen_input(ctx.input);");
        let pre_world = at("self.drain_v5_before_world(ctx.camera);");
        let game_input = at("self.handle_game_input(");
        assert!(in_world < death && death < screen && screen < pre_world && pre_world < game_input);
        assert_eq!(tick.matches("tick_screen_input(").count(), 1);
        let game = body_of(
            driver,
            "    pub fn handle_game_input(&mut self, input: &InputState, keys: &mut KeyBindings) {",
        );
        let at = |what: &str| game.find(what).unwrap_or_else(|| panic!("{what} is gone"));
        let scroll = at("self.select_hotbar_slot(slot);");
        let keys = at("self.tick_game_keys(keys);");
        let hotbar = at("forslotin1..=9u8{ifkeys.take_pressed(bind::hotbar_static(slot))");
        assert!(scroll < keys && keys < hotbar);
        assert_eq!(game.matches("tick_game_keys(").count(), 1);
    }

    #[test]
    fn mouse_buttons_map_back_to_their_lwjgl_index() {
        for index in 0..16 {
            assert_eq!(
                mc_render::Input::from(mouse_button(index)),
                mc_render::Input::Mouse(index)
            );
        }
    }

    #[test]
    fn requeued_presses_go_ahead_of_later_ones() {
        let mut keyboard = RawKeyboard::new();
        keyboard.push(KeyCode::KeyA, true, false, Some('a'));
        keyboard.push(KeyCode::KeyB, true, false, Some('b'));
        let mut taken = keyboard.drain_presses();
        keyboard.push(KeyCode::KeyC, true, false, Some('c'));
        keyboard.requeue_presses(&mut taken);
        assert!(taken.is_empty());
        let order: Vec<KeyCode> = keyboard.drain_presses().iter().map(|p| p.code).collect();
        assert_eq!(order, [KeyCode::KeyA, KeyCode::KeyB, KeyCode::KeyC]);
    }

    /// A window click leaves in the next tick's screen phase on both versions, not in the
    /// frame. Handled in the frame instead (the negative control, which is how the client
    /// handled a 1.8.9 session's clicks before), it leaves in the frame, after the frame's ticks.
    #[test]
    fn a_click_leaves_in_the_next_tick_on_both_versions() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            for at_frame_time in [false, true] {
                let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
                    return;
                };
                client.screen_input.at_frame_time = at_frame_time;
                let mut input = InputState::new();
                open_chest(&mut client, 3);
                drain(&mut to_net);
                click_outside(&mut client, &mut input);
                let in_frame = clicks(&drain(&mut to_net));
                tick(&mut client, &mut input);
                let in_tick = clicks(&drain(&mut to_net));
                let expected = if at_frame_time {
                    (vec![(3, -999)], vec![])
                } else {
                    (vec![], vec![(3, -999)])
                };
                let what = format!("{version}, in the frame: {at_frame_time}");
                assert_eq!((in_frame, in_tick), expected, "{what}");
                if !at_frame_time {
                    assert!(
                        client.screen_input.batches.is_empty(),
                        "{what}: all handled"
                    );
                }
            }
        }
    }

    /// Vanilla hands a screen its events in the tick, and only while it is open: a click queued
    /// before the server's S2E closes the window sends nothing (both versions apply the S2E before
    /// the tick's screen phase: 1.8.9 in the frame's packet drain, 1.7.10 in the tick's). Handled
    /// in the frame instead, it goes out for the window the server is closing.
    #[test]
    fn a_click_queued_before_the_server_closes_its_window_is_never_sent() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            for at_frame_time in [false, true] {
                let Some((mut client, _dir, to_game, mut to_net)) = joined(version) else {
                    return;
                };
                client.screen_input.at_frame_time = at_frame_time;
                let mut input = InputState::new();
                open_chest(&mut client, 3);
                drain(&mut to_net);
                click_outside(&mut client, &mut input);
                let mut sent = drain(&mut to_net);
                close_from_server(&to_game, version, 3);
                tick(&mut client, &mut input);
                sent.extend(drain(&mut to_net));
                let what = format!("{version}, in the frame: {at_frame_time}");
                assert!(
                    matches!(client.ui, Ui::InGame),
                    "{what}: the server closed it"
                );
                let expected = if at_frame_time {
                    vec![(3, -999)]
                } else {
                    vec![]
                };
                assert_eq!(clicks(&sent), expected, "{what}");
            }
        }
    }

    /// The same for an Escape: once the server has closed the window it reaches the game's
    /// keyboard loop, which opens the game menu, and no C0D goes out. Handled in the frame, it
    /// closes the window itself with a C0D.
    #[test]
    fn an_escape_queued_before_the_server_closes_its_window_sends_no_close() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            for at_frame_time in [false, true] {
                let Some((mut client, _dir, to_game, mut to_net)) = joined(version) else {
                    return;
                };
                client.screen_input.at_frame_time = at_frame_time;
                let mut input = InputState::new();
                open_chest(&mut client, 3);
                drain(&mut to_net);
                client.handle_raw_key(KeyCode::Escape, true, false, None);
                frame(&mut client, &mut input);
                client.handle_raw_key(KeyCode::Escape, false, false, None);
                let mut sent = drain(&mut to_net);
                close_from_server(&to_game, version, 3);
                tick(&mut client, &mut input);
                sent.extend(drain(&mut to_net));
                let what = format!("{version}, in the frame: {at_frame_time}");
                if at_frame_time {
                    assert_eq!(closes(&sent), 1, "{what}");
                } else {
                    assert_eq!(closes(&sent), 0, "{what}");
                    assert!(matches!(client.ui, Ui::Pause(_)), "{what}: the game menu");
                }
            }
        }
    }

    /// The window clicks and closes among `sent`, in order.
    fn clicks_and_closes(sent: &[ToNet]) -> Vec<&'static str> {
        sent.iter()
            .filter_map(|message| match message {
                ToNet::Send(C2SPlay::ClickWindow(_)) | ToNet::SendV5(C2SPlay5::ClickWindow(_)) => {
                    Some("click")
                }
                ToNet::Send(C2SPlay::CloseWindow(_)) | ToNet::SendV5(C2SPlay5::CloseWindow(_)) => {
                    Some("close")
                }
                _ => None,
            })
            .collect()
    }

    /// Like `GuiScreen.handleInput` (java18 `client/gui/GuiScreen.java:581-598`, java17
    /// `:240-257`), a tick hands the screen its mouse events before its keys: an Escape pressed on
    /// a chest just before a click in the same tick closes the window after the click has gone
    /// out (C0E, then C0D). Handled in the frame instead, in the order they came, the Escape
    /// closes the window and the click never leaves.
    #[test]
    fn a_key_pressed_before_a_click_in_one_tick_reaches_the_screen_after_it() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            for at_frame_time in [false, true] {
                let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
                    return;
                };
                client.screen_input.at_frame_time = at_frame_time;
                let mut input = InputState::new();
                open_chest(&mut client, 3);
                drain(&mut to_net);
                client.handle_raw_key(KeyCode::Escape, true, false, None);
                frame(&mut client, &mut input);
                client.handle_raw_key(KeyCode::Escape, false, false, None);
                click_outside(&mut client, &mut input);
                let mut sent = drain(&mut to_net);
                tick(&mut client, &mut input);
                sent.extend(drain(&mut to_net));
                let what = format!("{version}, in the frame: {at_frame_time}");
                let expected: &[&str] = if at_frame_time {
                    &["close"]
                } else {
                    &["click", "close"]
                };
                assert_eq!(clicks_and_closes(&sent), expected, "{what}");
                assert!(matches!(client.ui, Ui::InGame), "{what}: closed");
            }
        }
    }

    /// The window pixel whose GUI point is `(x, y)`.
    fn window_pixel(client: &Client, (x, y): (i32, i32)) -> (f64, f64) {
        let resolution = client.screen_resolution(WINDOW.0, WINDOW.1);
        let px = (0..WINDOW.0)
            .find(|&px| resolution.cursor_to_gui(f64::from(px), 0.0).0 == x)
            .expect("a window column");
        let py = (0..WINDOW.1)
            .find(|&py| resolution.cursor_to_gui(f64::from(px), f64::from(py)).1 == y)
            .expect("a window row");
        (f64::from(px), f64::from(py))
    }

    /// The `MC|BEdit` payloads among `sent`.
    fn book_edits(sent: &[ToNet]) -> usize {
        sent.iter()
            .filter(|message| match message {
                ToNet::Send(C2SPlay::PluginMessage(message)) => message.channel == "MC|BEdit",
                ToNet::SendV5(C2SPlay5::PluginMessage(message)) => message.channel == "MC|BEdit",
                _ => false,
            })
            .count()
    }

    /// Once a mouse event has closed the screen, the rest of the tick's events go nowhere (an
    /// approximation of vanilla, which hands them to the closed screen: module docs): an Escape
    /// pressed on an edited book just before a click on Done in the same tick does not open the
    /// game menu, and Done, handled first, sends the book (MC|BEdit). Handled in the frame, in
    /// the order they came, the Escape closes the book unsent.
    #[test]
    fn keys_left_after_a_click_closes_the_screen_never_reach_the_game() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            for at_frame_time in [false, true] {
                let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
                    return;
                };
                client.screen_input.at_frame_time = at_frame_time;
                let book = mc_protocol::ItemStack {
                    item_id: 386,
                    count: 1,
                    damage: 0,
                    nbt: None,
                };
                let book = mc_ui::screens::book::BookScreen::new(book, "Dev", true);
                client.show_screen(Some(Ui::Book(Box::new(book))));
                let ctx = ScreenCtx::new(client.screen_resolution(WINDOW.0, WINDOW.1), 0.0);
                let Ui::Book(screen) = &mut client.ui else {
                    panic!("the book screen");
                };
                // The frame's render lays the book out (`build_ui`).
                screen.init(&ctx, &client.assets.language);
                drain(&mut to_net);
                let mut input = InputState::new();
                let done = window_pixel(&client, (ctx.width / 2 + 10, 200));
                input.on_cursor_moved(done.0, done.1);
                client.handle_raw_key(KeyCode::KeyA, true, false, Some('a'));
                client.handle_raw_key(KeyCode::KeyA, false, false, None);
                frame(&mut client, &mut input);
                tick(&mut client, &mut input);
                client.handle_raw_key(KeyCode::Escape, true, false, None);
                frame(&mut client, &mut input);
                client.handle_raw_key(KeyCode::Escape, false, false, None);
                input.on_mouse_button(MouseButton::Left, true);
                input.on_mouse_button(MouseButton::Left, false);
                frame(&mut client, &mut input);
                tick(&mut client, &mut input);
                let sent = drain(&mut to_net);
                let what = format!("{version}, in the frame: {at_frame_time}");
                assert!(
                    matches!(client.ui, Ui::InGame),
                    "{what}: the book closed and no game menu opened, got {}",
                    client.ui.name()
                );
                assert_eq!(book_edits(&sent), usize::from(!at_frame_time), "{what}");
            }
        }
    }

    /// The bed screen the server's wake-up closes before the tick's screen phase gets none of
    /// its queued input: a chat line typed just before the wake-up (animation 2) is never sent.
    /// Vanilla closes the screen before `handleInput` (java18 `client/Minecraft.java:1782-1785`,
    /// java17 `:1590-1593`). Handled in the frame, the line goes out first.
    #[test]
    fn chat_typed_on_the_bed_screen_before_a_wake_up_in_that_tick_is_never_sent() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            for at_frame_time in [false, true] {
                let Some((mut client, _dir, to_game, mut to_net)) = joined(version) else {
                    return;
                };
                client.screen_input.at_frame_time = at_frame_time;
                client
                    .session
                    .as_mut()
                    .expect("joined")
                    .state_mut()
                    .local
                    .sleeping = true;
                client.open_sleep_screen();
                assert!(matches!(client.ui, Ui::Sleep(_)), "the bed screen");
                drain(&mut to_net);
                let mut input = InputState::new();
                for (code, typed) in [
                    (KeyCode::KeyH, Some('h')),
                    (KeyCode::KeyI, Some('i')),
                    (KeyCode::Enter, None),
                ] {
                    client.handle_raw_key(code, true, false, typed);
                    client.handle_raw_key(code, false, false, None);
                }
                frame(&mut client, &mut input);
                let mut sent = drain(&mut to_net);
                from_server(
                    &to_game,
                    version,
                    S2CPlay5::Animation(s2c5::Animation {
                        entity_id: 27,
                        animation_type: 2,
                    }),
                    S2CPlay::Animation(s2c47::Animation {
                        entity_id: 27,
                        animation_type: 2,
                    }),
                );
                tick(&mut client, &mut input);
                sent.extend(drain(&mut to_net));
                let what = format!("{version}, in the frame: {at_frame_time}");
                assert!(
                    !matches!(client.ui, Ui::Sleep(_)),
                    "{what}: awake, the bed screen closed"
                );
                let expected: &[&str] = if at_frame_time { &["hi"] } else { &[] };
                assert_eq!(chat_lines(&sent), expected, "{what}");
            }
        }
    }

    /// The client's own UI keeps its per-frame handling: a click on a mod menu switch turns the
    /// mod on in its frame, before any tick, and nothing is queued. (A vanilla screen's click
    /// waits for the tick: `a_click_leaves_in_the_next_tick_on_both_versions`.)
    #[test]
    fn a_mod_menu_click_takes_effect_in_its_frame() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
                return;
            };
            const SIZE: (u32, u32) = (1280, 720);
            let t0 = std::time::Instant::now();
            client.open_mod_menu(t0);
            let mut input = InputState::new();
            // The first frame samples the pointer and the GUI geometry; the layout records where
            // the switches are once the opening animation is over.
            frame_at(&mut client, &mut input, SIZE);
            client
                .layout_mod_menu(
                    SIZE,
                    &mut mc_ui::widget::DrawList::new(),
                    t0 + std::time::Duration::from_secs(1),
                )
                .expect("the menu is on screen");
            let fps = client.mods.settings.index_of("fps").expect("the FPS mod");
            let Ui::ModMenu(menu) = &client.ui else {
                panic!("the mod menu, got {}", client.ui.name());
            };
            let (x, y) = menu.switch_rect(fps).expect("the FPS switch").center();
            assert!(!client.mods.settings.enabled("fps"));

            input.on_cursor_moved(f64::from(x), f64::from(y));
            input.on_mouse_button(MouseButton::Left, true);
            input.on_mouse_button(MouseButton::Left, false);
            frame_at(&mut client, &mut input, SIZE);
            assert!(
                client.mods.settings.enabled("fps"),
                "{version}: on in the click's frame"
            );
            assert!(
                client.screen_input.batches.is_empty(),
                "{version}: nothing waits for the tick"
            );
        }
    }

    /// The window pixel `client` maps to the GUI point where `found` holds, searched upward over
    /// the window's lower left quarter (where the chat is).
    fn window_point_where(
        client: &Client,
        found: impl Fn(&Client, (i32, i32)) -> bool,
    ) -> Option<(f64, f64)> {
        let resolution = client.screen_resolution(WINDOW.0, WINDOW.1);
        (WINDOW.1 / 2..WINDOW.1)
            .rev()
            .flat_map(|py| (0..WINDOW.0 / 2).map(move |px| (f64::from(px), f64::from(py))))
            .find(|&(px, py)| found(client, resolution.cursor_to_gui(px, py)))
    }

    /// Over the chat: the client's right-click copy (no vanilla meaning) takes effect in the
    /// frame, while a left click on a `/spawn` link, vanilla's, sends its C01 in the next tick.
    #[test]
    fn over_the_chat_the_copy_is_per_frame_and_a_link_click_waits_for_the_tick() {
        use mc_ui::font::component::{ChatComponent, ChatStyle, ClickAction, ClickEvent};
        use mc_ui::screens::chat::ChatScreen;

        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
                return;
            };
            client.settings.chat_links = true;
            client.mods.settings.set_enabled("chat", true);
            client
                .mods
                .settings
                .set_value("chat", "copy", mc_mods::OptionValue::Bool(true));
            client.m2_sync();
            let name = ChatComponent::text("Steve").with_style(ChatStyle {
                click_event: Some(
                    ClickEvent {
                        action: ClickAction::RunCommand,
                        value: "/spawn".to_owned(),
                    }
                    .into(),
                ),
                ..ChatStyle::default()
            });
            let layout = ChatLayout::from_settings(&client.settings);
            client.chat.add_message(
                ChatComponent::text("<a> ").with_extra(name),
                0,
                0,
                &layout,
                &client.font,
                &client.assets.language,
                true,
            );
            client.ui = Ui::Chat(Box::new(ChatScreen::new("", 0, &client.font)));
            let ctx = ScreenCtx::new(client.screen_resolution(WINDOW.0, WINDOW.1), 0.0);
            let on_link = window_point_where(&client, |client, (x, y)| {
                client
                    .chat
                    .style_at(x, y, &ctx, &layout, true, &client.font)
                    .is_some_and(|style| style.click_event.is_some())
            })
            .expect("a pixel over the link");
            drain(&mut to_net);
            let mut input = InputState::new();
            input.on_cursor_moved(on_link.0, on_link.1);

            input.on_mouse_button(MouseButton::Left, true);
            input.on_mouse_button(MouseButton::Left, false);
            frame(&mut client, &mut input);
            assert_eq!(
                chat_lines(&drain(&mut to_net)),
                Vec::<String>::new(),
                "{version}: not in the frame"
            );
            tick(&mut client, &mut input);
            assert_eq!(
                chat_lines(&drain(&mut to_net)),
                ["/spawn"],
                "{version}: in the tick"
            );

            // The copy's notice is a new line: the click comes last, as it moves the link up.
            let lines = client.chat.lines().len();
            input.on_mouse_button(MouseButton::Right, true);
            input.on_mouse_button(MouseButton::Right, false);
            frame(&mut client, &mut input);
            assert_eq!(
                client.chat.lines().len(),
                lines + 1,
                "{version}: the copy notice, in the frame"
            );
        }
    }

    /// The routing itself: the client's screens and a mouse button with no screen up are the
    /// frame's, the in-game wheel is handled at once, and keys, a screen's wheel and a
    /// container's click are vanilla's.
    #[test]
    fn the_routing_gives_vanilla_its_screens_and_keys_and_the_client_its_own() {
        let Some((mut client, _dir, _to_game, _to_net)) = joined(GameVersion::V1_8_9) else {
            return;
        };
        let press = |pressed| {
            ScreenInputEvent::Mouse(TimedMouseEvent {
                kind: MouseEventKind::Button { button: 0, pressed },
                at_ms: 0,
                sequence: 0,
            })
        };
        let wheel = ScreenInputEvent::Mouse(TimedMouseEvent {
            kind: MouseEventKind::Wheel { delta: 1.0 },
            at_ms: 0,
            sequence: 0,
        });
        let mut keyboard = RawKeyboard::new();
        keyboard.push(KeyCode::Escape, true, false, None);
        let key = ScreenInputEvent::Key(keyboard.drain_presses()[0]);

        client.ui = Ui::InGame;
        assert_eq!(
            client.screen_route(&press(true), WINDOW),
            Route::Now,
            "a click in game"
        );
        assert_eq!(
            client.screen_route(&key, WINDOW),
            Route::Tick,
            "Esc in game"
        );
        assert_eq!(
            client.screen_route(&wheel, WINDOW),
            Route::Now,
            "hotbar or zoom"
        );
        open_chest(&mut client, 3);
        assert_eq!(client.screen_route(&press(true), WINDOW), Route::Tick);
        assert_eq!(client.screen_route(&key, WINDOW), Route::Tick);
        assert_eq!(
            client.screen_route(&wheel, WINDOW),
            Route::Tick,
            "a screen's wheel"
        );
        client.open_chat("");
        assert_eq!(
            client.screen_route(&press(true), WINDOW),
            Route::Tick,
            "chat"
        );
        let now = std::time::Instant::now();
        client.open_mod_menu(now);
        assert!(matches!(client.ui, Ui::ModMenu(_)));
        let clients_screens = ["mod menu", "replay browser", "accounts", "join question"];
        for screen in clients_screens {
            match screen {
                "mod menu" => {}
                "replay browser" => {
                    client.ui = Ui::ReplayBrowser(Box::new(
                        mc_ui::screens::replay::ReplayBrowserScreen::new(now),
                    ));
                }
                "accounts" => {
                    client.ui = Ui::Accounts(Box::new(
                        mc_ui::screens::accounts::AccountsScreen::new(Vec::new(), None),
                    ));
                }
                _ => client.fb_ask_before_join(Box::new(ServerEntry::new("A", "127.0.0.1:1"))),
            }
            for event in [press(true), press(false), key, wheel] {
                assert_eq!(
                    client.screen_route(&event, WINDOW),
                    Route::Frame,
                    "{screen}: {event:?}"
                );
            }
        }
    }

    /// The shell's half of an A/B script: the input the window loop fills, its key bindings, the
    /// receipt sequence it numbers device events with, and what the client sent and showed.
    struct Shell {
        input: InputState,
        settings: GameSettings,
        sequence: u64,
        to_net: UnboundedReceiver<ToNet>,
        sent: Vec<String>,
        seen: Vec<String>,
    }

    /// What an A/B script notes after each iteration.
    type Observe = fn(&mut Client, &mc_render::KeyBindings) -> String;

    impl Shell {
        fn new(to_net: UnboundedReceiver<ToNet>) -> Shell {
            Shell {
                input: InputState::new(),
                settings: GameSettings::default(),
                sequence: 0,
                to_net,
                sent: Vec::new(),
                seen: Vec::new(),
            }
        }

        fn next_sequence(&mut self) -> u64 {
            self.sequence += 1;
            self.sequence
        }

        /// A key edge as the shell delivers it: the raw event to the client first, then the edge
        /// to the bindings while the game takes input.
        fn key(&mut self, client: &mut Client, code: KeyCode, down: bool) {
            let sequence = self.next_sequence();
            client.handle_raw_key_with_sequence(code, down, false, None, sequence);
            if let Some(key) = self.input.on_key(code, down, false) {
                let allowed = ShellApp::game_input_allowed(client);
                self.settings
                    .keys
                    .set_state_when_input_allowed(key, down, allowed);
            }
        }

        /// A mouse button edge where the pointer is.
        fn button(&mut self, client: &Client, button: MouseButton, down: bool) {
            let sequence = self.next_sequence();
            let key = self
                .input
                .on_mouse_button_with_sequence(button, down, sequence);
            let allowed = ShellApp::game_input_allowed(client);
            self.settings
                .keys
                .set_state_when_input_allowed(key, down, allowed);
        }

        /// One wheel notch, up or down.
        fn wheel(&mut self, up: bool) {
            let sequence = self.next_sequence();
            let notch = if up { 1.0 } else { -1.0 };
            self.input
                .on_scroll_with_sequence(MouseScrollDelta::LineDelta(0.0, notch), sequence);
        }

        /// One window-loop iteration (the packet drain, `ticks` ticks, the frame's screen pass),
        /// then what it sent and what `observe` notes.
        fn iterate(&mut self, client: &mut Client, ticks: u64, observe: Observe) {
            let mut camera = Camera::default();
            ShellApp::before_ticks(client, &mut camera);
            for tick in 1..=ticks {
                ShellApp::tick(
                    client,
                    &mut TickCtx {
                        input: &mut self.input,
                        settings: &mut self.settings,
                        camera: &mut camera,
                        tick,
                    },
                );
            }
            frame(client, &mut self.input);
            let sent = drain(&mut self.to_net);
            self.sent
                .extend(sent.iter().map(|message| format!("{message:?}")));
            self.seen.push(observe(client, &self.settings.keys));
        }
    }

    /// The game in front: the terrain screen [`joined`] leaves up closes, as the server's first
    /// position closes it.
    fn in_game(client: &mut Client) {
        client.show_screen(None);
        assert!(matches!(client.ui, Ui::InGame), "in game");
    }

    /// Runs `script` on a fresh 1.8.9 session twice, its events handled as before (in the frame)
    /// and as now, and asserts the two runs did the same: the same packets in the same order, and
    /// the same notes after every iteration.
    fn as_before(script: impl Fn(&mut Client, &mut Shell)) -> Option<Trace> {
        let mut runs = Vec::new();
        for at_frame_time in [true, false] {
            let (mut client, _dir, _to_game, to_net) = joined(GameVersion::V1_8_9)?;
            in_game(&mut client);
            client.screen_input.at_frame_time = at_frame_time;
            let mut shell = Shell::new(to_net);
            script(&mut client, &mut shell);
            runs.push((shell.sent, shell.seen));
        }
        assert_eq!(runs[0], runs[1], "before (in the frame), then now");
        runs.pop()
    }

    /// What an A/B run sent (each packet's debug form) and noted after each iteration.
    type Trace = (Vec<String>, Vec<String>);

    /// The in-game wheel is handled when it always was: a zoom takes the notch, and otherwise
    /// the hotbar steps in the first tick after it and its C09 leaves in the tick after that.
    /// The same as before in every case below: a notch before a frame with a tick, one in a frame
    /// without, zoomed, the zoom key going down between the frame that took a notch and the next
    /// tick, and an Escape before the same tick (vanilla's mouse loop, which steps the hotbar,
    /// runs before its keyboard loop, which opens the menu: java18 `client/Minecraft.java:1838`,
    /// `:1904`).
    #[test]
    fn the_wheel_zooms_or_scrolls_and_its_c09_leaves_as_before() {
        fn observe(client: &mut Client, _: &mc_render::KeyBindings) -> String {
            format!(
                "slot {} zoom {} {}",
                client.held_slot(),
                client.m3.zoom.target,
                client.ui.name()
            )
        }
        let Some((sent, seen)) = as_before(|client, shell| {
            client.mods.settings.set_enabled("zoom", true);
            client.m3.sync(&client.mods.settings);
            shell.iterate(client, 1, observe);
            shell.wheel(true);
            shell.iterate(client, 1, observe);
            shell.iterate(client, 1, observe);
            shell.wheel(false);
            shell.iterate(client, 0, observe);
            shell.iterate(client, 1, observe);
            shell.iterate(client, 1, observe);
            client.m3.zoom.active = true;
            shell.wheel(true);
            shell.iterate(client, 1, observe);
            shell.wheel(true);
            shell.iterate(client, 0, observe);
            shell.iterate(client, 1, observe);
            client.m3.zoom.active = false;
            shell.wheel(true);
            shell.iterate(client, 0, observe);
            client.m3.zoom.active = true;
            shell.iterate(client, 1, observe);
            shell.iterate(client, 1, observe);
            client.m3.zoom.active = false;
            shell.key(client, KeyCode::Escape, true);
            shell.key(client, KeyCode::Escape, false);
            shell.wheel(true);
            shell.iterate(client, 1, observe);
            shell.iterate(client, 1, observe);
        }) else {
            return;
        };
        // Not vacuous: four scrolls sent their C09s, the zoomed notches zoomed, the menu opened.
        let c09s = sent.iter().filter(|s| s.contains("HeldItemChange")).count();
        assert_eq!(c09s, 4, "{sent:#?}");
        assert_ne!(seen[1], seen[0], "the first notch scrolled: {seen:#?}");
        assert_ne!(seen[6], seen[5], "a zoomed notch zoomed: {seen:#?}");
        assert_ne!(seen[7], seen[6], "a zoomed notch zoomed: {seen:#?}");
        assert!(seen[13].contains("pause"), "{seen:#?}");
    }

    /// Escape and a wheel notch in one frame without a tick: vanilla's next tick reads the notch
    /// in its mouse loop before the Escape in its keyboard loop, so the hotbar steps and then the
    /// menu opens. Handled in the frame, as before, the Escape opened the menu first and the notch
    /// was dropped with the rest of the frame's input: the one wheel case that changes, toward
    /// vanilla.
    #[test]
    fn escape_and_a_notch_in_one_frame_without_a_tick_step_the_hotbar_as_vanilla_does() {
        for at_frame_time in [false, true] {
            let Some((mut client, _dir, _to_game, to_net)) = joined(GameVersion::V1_8_9) else {
                return;
            };
            in_game(&mut client);
            client.screen_input.at_frame_time = at_frame_time;
            let mut shell = Shell::new(to_net);
            let before = client.held_slot();
            shell.key(&mut client, KeyCode::Escape, true);
            shell.key(&mut client, KeyCode::Escape, false);
            shell.wheel(true);
            shell.iterate(&mut client, 0, |_, _| String::new());
            shell.iterate(&mut client, 1, |_, _| String::new());
            assert!(matches!(client.ui, Ui::Pause(_)), "the game menu");
            assert_eq!(
                client.held_slot() != before,
                !at_frame_time,
                "the hotbar stepped (in the frame: {at_frame_time})"
            );
        }
    }

    /// An Escape in game opens the game menu in the first tick after it, in the tick's keyboard
    /// loop (java18 `client/Minecraft.java:1948`, java17 `:1753`), so that tick's movement input
    /// already reads released keys. Handled in the frame, as before, the menu opened only after
    /// the frame's tick.
    #[test]
    fn an_escape_in_game_opens_the_menu_in_the_next_tick() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            for at_frame_time in [false, true] {
                let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
                    return;
                };
                in_game(&mut client);
                client.screen_input.at_frame_time = at_frame_time;
                let mut input = InputState::new();
                frame(&mut client, &mut input);
                client.handle_raw_key(KeyCode::Escape, true, false, None);
                client.handle_raw_key(KeyCode::Escape, false, false, None);
                tick(&mut client, &mut input);
                let what = format!("{version}, in the frame: {at_frame_time}");
                assert_eq!(
                    matches!(client.ui, Ui::Pause(_)),
                    !at_frame_time,
                    "{what}: the menu is open after the tick"
                );
                frame(&mut client, &mut input);
                assert!(
                    matches!(client.ui, Ui::Pause(_)),
                    "{what}: and after the frame"
                );
            }
        }
    }

    /// The mod menu closes when it always did, so the game's input around it is unchanged: an
    /// Escape in the menu closes it in the frame, after the frame's tick, and W held through the
    /// menu is pressed again (Modern Keybinds) at the first tick after that.
    #[test]
    fn the_mod_menu_closes_as_before() {
        fn observe(client: &mut Client, keys: &mc_render::KeyBindings) -> String {
            format!(
                "{} forward {}",
                client.ui.name(),
                keys.is_down(mc_render::input::keys::FORWARD)
            )
        }
        let Some((_, seen)) = as_before(|client, shell| {
            shell.key(client, KeyCode::KeyW, true);
            shell.iterate(client, 1, observe);
            client.open_mod_menu(std::time::Instant::now());
            shell.iterate(client, 1, observe);
            shell.key(client, KeyCode::Escape, true);
            shell.key(client, KeyCode::Escape, false);
            shell.iterate(client, 1, observe);
            shell.iterate(client, 1, observe);
            client.open_mod_menu(std::time::Instant::now());
            shell.iterate(client, 1, observe);
            shell.key(client, KeyCode::Escape, true);
            shell.key(client, KeyCode::Escape, false);
            shell.iterate(client, 0, observe);
            shell.iterate(client, 1, observe);
        }) else {
            return;
        };
        // Not vacuous: the menu took W away, closed, and W came back.
        assert!(seen[0].ends_with("forward true"), "{seen:#?}");
        assert!(seen[1].ends_with("forward false"), "{seen:#?}");
        assert!(seen[3].ends_with("forward true"), "{seen:#?}");
    }

    /// The click counter (the CPS display) counts exactly the clicks the game takes as in-game
    /// clicks, as vanilla's tick reads them in its mouse loop before the keyboard loop and the
    /// keys after it (java18 `client/Minecraft.java:1838-1851`, java17 `:1652`): a click in game
    /// before a frame with a tick or in a frame without one; the click that comes with the
    /// inventory key (the game's: the inventory's unpress then cancels it, and it never reaches the
    /// inventory); a click after an Escape that waits for the next tick (read before the keyboard
    /// loop opens the menu). Not a click on a screen, which reaches the window (a C0E).
    #[test]
    fn the_click_counter_counts_the_clicks_the_game_takes() {
        fn observe(client: &mut Client, _: &mc_render::KeyBindings) -> String {
            let mut data = mc_ui::modhud::HudData::default();
            client.m1.publish(&mut data);
            format!("{:?} {}", data.click_presses, client.ui.name())
        }
        fn click(client: &Client, shell: &mut Shell, button: MouseButton) {
            shell.button(client, button, true);
            shell.button(client, button, false);
        }
        fn tap(client: &mut Client, shell: &mut Shell, code: KeyCode) {
            shell.key(client, code, true);
            shell.key(client, code, false);
        }
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            let Some((mut client, _dir, _to_game, to_net)) = joined(version) else {
                return;
            };
            in_game(&mut client);
            client.mods.settings.set_enabled("cps", true);
            let mut shell = Shell::new(to_net);
            shell.iterate(&mut client, 1, observe);
            click(&client, &mut shell, MouseButton::Left);
            shell.iterate(&mut client, 1, observe);
            click(&client, &mut shell, MouseButton::Left);
            shell.iterate(&mut client, 0, observe);
            shell.iterate(&mut client, 1, observe);
            tap(&mut client, &mut shell, KeyCode::KeyE);
            click(&client, &mut shell, MouseButton::Right);
            shell.iterate(&mut client, 1, observe);
            click(&client, &mut shell, MouseButton::Left);
            shell.iterate(&mut client, 1, observe);
            tap(&mut client, &mut shell, KeyCode::Escape);
            shell.iterate(&mut client, 1, observe);
            tap(&mut client, &mut shell, KeyCode::Escape);
            click(&client, &mut shell, MouseButton::Left);
            shell.iterate(&mut client, 0, observe);
            shell.iterate(&mut client, 1, observe);
            assert_eq!(
                shell.seen,
                [
                    "[0, 0] in_game",
                    "[1, 0] in_game",
                    "[2, 0] in_game",
                    "[2, 0] in_game",
                    "[2, 1] container",
                    "[2, 1] container",
                    "[2, 1] in_game",
                    "[3, 1] in_game",
                    "[3, 1] pause",
                ],
                "{version}"
            );
            // The one window click is the click on the inventory (slot -999).
            let window_clicks = shell
                .sent
                .iter()
                .filter(|p| p.contains("ClickWindow"))
                .count();
            assert_eq!(window_clicks, 1, "{version}: {:#?}", shell.sent);
        }
    }

    /// A click that comes with a key that opens a screen in the same tick is the game's, not the
    /// new screen's: vanilla's mouse loop takes it as a binding press (java18
    /// `client/Minecraft.java:1838-1851`, java17 `:1652`), the inventory key then opens the screen
    /// (java18 `:2092-2101`, java17 `:1849-1858`), and `displayGuiScreen`'s
    /// `KeyBinding.unPressAllKeys` (java18 `:1012` and `:1474`, java17 `:776` and `:1290`) leaves
    /// the use and attack processing (java18 `:2147-2159`, java17 `:1909-1919`) nothing to do: no
    /// window click, no swing, no use of the held sword, where the same click without the key
    /// uses it (java18 `rightClickMouse` -> `sendUseItem`, a C08; java17 `func_147121_ag`).
    /// Handled in the frame, as the client used to, the click reaches the new inventory (slot
    /// -999: a C0E).
    #[test]
    fn a_click_that_comes_with_the_key_that_opens_a_screen_is_not_the_screens() {
        fn observe(client: &mut Client, _: &mc_render::KeyBindings) -> String {
            client.ui.name().to_owned()
        }
        fn hold_a_sword(client: &mut Client) {
            client.react_to_window(&WindowEvent::SetSlot {
                window_id: 0,
                slot: 36,
                item: Some(mc_protocol::ItemStack {
                    item_id: 276,
                    count: 1,
                    damage: 0,
                    nbt: None,
                }),
            });
        }
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            // The control: the same right click without the key uses the sword, one C08.
            let Some((mut client, _dir, _to_game, to_net)) = joined(version) else {
                return;
            };
            in_game(&mut client);
            hold_a_sword(&mut client);
            let mut shell = Shell::new(to_net);
            shell.iterate(&mut client, 1, observe);
            shell.button(&client, MouseButton::Right, true);
            shell.button(&client, MouseButton::Right, false);
            for _ in 0..3 {
                shell.iterate(&mut client, 1, observe);
            }
            assert_eq!(
                click_packets(&shell.sent),
                1,
                "{version}: the click alone: {:#?}",
                shell.sent
            );

            for at_frame_time in [false, true] {
                let Some((mut client, _dir, _to_game, to_net)) = joined(version) else {
                    return;
                };
                in_game(&mut client);
                hold_a_sword(&mut client);
                client.screen_input.at_frame_time = at_frame_time;
                let mut shell = Shell::new(to_net);
                shell.iterate(&mut client, 1, observe);
                shell.key(&mut client, KeyCode::KeyE, true);
                shell.key(&mut client, KeyCode::KeyE, false);
                shell.button(&client, MouseButton::Right, true);
                shell.button(&client, MouseButton::Right, false);
                for _ in 0..3 {
                    shell.iterate(&mut client, 1, observe);
                }
                let what = format!("{version}, in the frame: {at_frame_time}");
                assert_eq!(shell.seen[1], "container", "{what}: the inventory opened");
                let clicks = shell
                    .sent
                    .iter()
                    .filter(|packet| packet.contains("ClickWindow"))
                    .count();
                assert_eq!(
                    clicks,
                    usize::from(at_frame_time),
                    "{what}: {:#?}",
                    shell.sent
                );
                // Nor does the game take it: no swing, no entity use, no item use.
                assert_eq!(click_packets(&shell.sent), 0, "{what}: {:#?}", shell.sent);
            }
        }
    }

    /// The chat's right-click copy (the client's own) happens in the frame, as before, whether
    /// or not the frame runs a tick.
    #[test]
    fn the_chat_copy_happens_as_before() {
        fn observe(client: &mut Client, _: &mc_render::KeyBindings) -> String {
            format!("{} lines {}", client.ui.name(), client.chat.lines().len())
        }
        let Some((_, seen)) = as_before(|client, shell| {
            use mc_ui::font::component::ChatComponent;
            use mc_ui::screens::chat::ChatScreen;

            client.mods.settings.set_enabled("chat", true);
            client
                .mods
                .settings
                .set_value("chat", "copy", mc_mods::OptionValue::Bool(true));
            client.m2_sync();
            let layout = ChatLayout::from_settings(&client.settings);
            client.chat.add_message(
                ChatComponent::text("<a> copy me"),
                0,
                0,
                &layout,
                &client.font,
                &client.assets.language,
                true,
            );
            client.ui = Ui::Chat(Box::new(ChatScreen::new("", 0, &client.font)));
            let ctx = ScreenCtx::new(client.screen_resolution(WINDOW.0, WINDOW.1), 0.0);
            let on_line = window_point_where(client, |client, (x, y)| {
                client
                    .chat
                    .style_at(x, y, &ctx, &layout, true, &client.font)
                    .is_some()
            })
            .expect("a pixel over the line");
            shell.input.on_cursor_moved(on_line.0, on_line.1);
            shell.iterate(client, 1, observe);
            shell.button(client, MouseButton::Right, true);
            shell.button(client, MouseButton::Right, false);
            shell.iterate(client, 1, observe);
            shell.button(client, MouseButton::Right, true);
            shell.button(client, MouseButton::Right, false);
            shell.iterate(client, 0, observe);
            shell.iterate(client, 1, observe);
        }) else {
            return;
        };
        // Not vacuous: the first right click copied (its notice is a new line, which also moves
        // the copied line from under the pointer).
        assert_ne!(seen[1], seen[0], "{seen:#?}");
    }

    /// A window the server opens over the one clicked in gets the queued click: vanilla's
    /// `displayGuiScreen` over an open screen leaves LWJGL's queues alone (`setIngameNotInFocus`
    /// acts only while the game has the pointer, java18 `client/Minecraft.java:1012` and
    /// `:1470-1478`, java17 `:776` and `:1286-1294`), so the next tick's `handleInput` is the new
    /// window's (laid out by `setWorldAndResolution`, java18 `:1016`). Handled in the frame, the
    /// click went out for the old window.
    #[test]
    fn a_click_queued_before_the_server_replaces_its_window_goes_to_the_new_one() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            for at_frame_time in [false, true] {
                let Some((mut client, _dir, to_game, mut to_net)) = joined(version) else {
                    return;
                };
                client.screen_input.at_frame_time = at_frame_time;
                let mut input = InputState::new();
                open_chest(&mut client, 3);
                drain(&mut to_net);
                click_outside(&mut client, &mut input);
                let mut sent = drain(&mut to_net);
                let v5 = s2c5::OpenWindow {
                    window_id: 4,
                    inventory_type: 0,
                    title: "Chest".to_owned(),
                    slot_count: 27,
                    use_provided_title: true,
                    entity_id: 0,
                };
                let v47 = open_window_v47(&v5).expect("a chest");
                from_server(
                    &to_game,
                    version,
                    S2CPlay5::OpenWindow(v5),
                    S2CPlay::OpenWindow(v47),
                );
                tick(&mut client, &mut input);
                sent.extend(drain(&mut to_net));
                let what = format!("{version}, in the frame: {at_frame_time}");
                assert!(
                    matches!(&client.ui, Ui::Container(screen) if screen.container.window_id == 4),
                    "{what}: the server's new window"
                );
                let window = if at_frame_time { 3 } else { 4 };
                assert_eq!(clicks(&sent), [(window, -999)], "{what}");
            }
        }
    }

    /// Alt-Tab and back between two frames, in the shell's order.
    fn focus_round_trip(client: &mut Client, input: &mut InputState) {
        for focused in [false, true] {
            input.on_focus(focused);
            ShellApp::on_focus_changed(client, focused);
        }
    }

    /// A focus change keeps what the frames queued for the tick. Vanilla keeps LWJGL's queues
    /// across it: `runTick` has no focus handling, and `setIngameNotInFocus` acts only while the
    /// game has the pointer (java18 `client/Minecraft.java:1470-1478`, java17 `:1286-1294`). So a
    /// click and a chat line queued just before Alt-Tab go out in the next tick.
    #[test]
    fn a_focus_change_keeps_what_was_queued_for_the_tick() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
                return;
            };
            let mut input = InputState::new();
            open_chest(&mut client, 3);
            drain(&mut to_net);
            click_outside(&mut client, &mut input);
            let mut sent = drain(&mut to_net);
            focus_round_trip(&mut client, &mut input);
            tick(&mut client, &mut input);
            sent.extend(drain(&mut to_net));
            assert_eq!(clicks(&sent), [(3, -999)], "{version}: the click");

            let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
                return;
            };
            in_game(&mut client);
            client.open_chat("");
            let mut input = InputState::new();
            frame(&mut client, &mut input);
            tick(&mut client, &mut input);
            drain(&mut to_net);
            for (code, typed) in [
                (KeyCode::KeyH, Some('h')),
                (KeyCode::KeyI, Some('i')),
                (KeyCode::Enter, None),
            ] {
                client.handle_raw_key(code, true, false, typed);
                client.handle_raw_key(code, false, false, None);
            }
            frame(&mut client, &mut input);
            let mut sent = drain(&mut to_net);
            focus_round_trip(&mut client, &mut input);
            tick(&mut client, &mut input);
            sent.extend(drain(&mut to_net));
            assert_eq!(chat_lines(&sent), ["hi"], "{version}: the chat line");
            assert!(
                matches!(client.ui, Ui::InGame),
                "{version}: Enter closed it"
            );
        }
    }

    /// The window clicks among `sent`, as window/slot/button/mode.
    fn window_clicks(sent: &[ToNet]) -> Vec<String> {
        sent.iter()
            .filter_map(|message| match message {
                ToNet::Send(C2SPlay::ClickWindow(c)) => Some(format!(
                    "{}/{}/{}/{}",
                    c.window_id, c.slot_id, c.used_button, c.mode
                )),
                ToNet::SendV5(C2SPlay5::ClickWindow(c)) => Some(format!(
                    "{}/{}/{}/{}",
                    c.window_id, c.slot_id, c.used_button, c.mode
                )),
                _ => None,
            })
            .collect()
    }

    /// The window pixel at the centre of slot `id` of the open window.
    fn slot_pixel(client: &mut Client, id: u16) -> (f64, f64) {
        use mc_ui::screen_stack::Screen as _;
        let ctx = ScreenCtx::new(client.screen_resolution(WINDOW.0, WINDOW.1), 0.0);
        let Ui::Container(screen) = &mut client.ui else {
            panic!("no window");
        };
        screen.init(&ctx);
        let slot = screen
            .container
            .slots()
            .iter()
            .find(|s| s.id == id)
            .expect("the slot");
        let point = (
            screen.gui_left() + slot.x + 8,
            screen.gui_top() + slot.y + 8,
        );
        window_pixel(client, point)
    }

    /// A press the screen phase holds across a focus loss gets its release then, as LWJGL queues
    /// one when it loses the mouse capture (Alt-Tab), so vanilla's screen sees the press end: a
    /// drag over slots 1 and 2 with 64 stone on the cursor, the focus lost after the press was
    /// handled, still spreads the stack over 1 and 2; a press still queued when the focus goes is
    /// a plain click on slot 0; the pointer moving over the window in the background drags
    /// nothing; and the next click on slot 4 is a plain click on an empty slot.
    #[test]
    fn a_press_held_across_a_focus_loss_is_released_then() {
        let drag: &[&str] = &["3/-999/0/5", "3/1/1/5", "3/2/1/5", "3/-999/2/5"];
        let on_slot_0: &[&str] = &["3/0/0/0"];
        let on_slot_4: &[&str] = &["3/4/0/0"];
        let none: &[&str] = &[];
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            for (variant, expected) in [
                ("control", [none, drag, none, on_slot_4]),
                (
                    "focus after the press was handled",
                    [none, drag, none, on_slot_4],
                ),
                (
                    "focus before the press was replayed",
                    [on_slot_0, none, none, on_slot_4],
                ),
                ("background moves", [on_slot_0, none, none, on_slot_4]),
            ] {
                let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
                    return;
                };
                let mut input = InputState::new();
                open_chest(&mut client, 3);
                let Ui::Container(screen) = &mut client.ui else {
                    panic!("the chest");
                };
                screen.container.set_cursor(Some(mc_protocol::ItemStack {
                    item_id: 1,
                    count: 64,
                    damage: 0,
                    nbt: None,
                }));
                drain(&mut to_net);
                let p: Vec<(f64, f64)> = (0..5).map(|id| slot_pixel(&mut client, id)).collect();
                let mut at_t = Vec::new();
                input.on_cursor_moved(p[0].0, p[0].1);
                frame(&mut client, &mut input);
                input.on_mouse_button(MouseButton::Left, true);
                frame(&mut client, &mut input);
                match variant {
                    "focus before the press was replayed" => {
                        focus_round_trip(&mut client, &mut input);
                    }
                    "background moves" => {
                        input.on_focus(false);
                        ShellApp::on_focus_changed(&mut client, false);
                    }
                    _ => {}
                }
                tick(&mut client, &mut input);
                frame(&mut client, &mut input);
                at_t.push(window_clicks(&drain(&mut to_net)));
                for slot in [1, 2] {
                    input.on_cursor_moved(p[slot].0, p[slot].1);
                    frame(&mut client, &mut input);
                }
                if variant == "focus after the press was handled" {
                    focus_round_trip(&mut client, &mut input);
                }
                if variant == "control" {
                    input.on_mouse_button(MouseButton::Left, false);
                    frame(&mut client, &mut input);
                }
                tick(&mut client, &mut input);
                frame(&mut client, &mut input);
                at_t.push(window_clicks(&drain(&mut to_net)));
                input.on_cursor_moved(p[3].0, p[3].1);
                frame(&mut client, &mut input);
                tick(&mut client, &mut input);
                frame(&mut client, &mut input);
                at_t.push(window_clicks(&drain(&mut to_net)));
                if variant == "background moves" {
                    input.on_focus(true);
                    ShellApp::on_focus_changed(&mut client, true);
                }
                input.on_cursor_moved(p[4].0, p[4].1);
                frame(&mut client, &mut input);
                input.on_mouse_button(MouseButton::Left, true);
                frame(&mut client, &mut input);
                input.on_mouse_button(MouseButton::Left, false);
                frame(&mut client, &mut input);
                tick(&mut client, &mut input);
                frame(&mut client, &mut input);
                at_t.push(window_clicks(&drain(&mut to_net)));
                assert_eq!(at_t, expected, "{version}, {variant}");
                assert_eq!(client.event_button, None, "{version}, {variant}: released");
            }
        }
    }

    /// How many items the open window's cursor holds.
    fn cursor_count(client: &Client) -> Option<i32> {
        match &client.ui {
            Ui::Container(screen) => screen.container.cursor().map(|stack| stack.count),
            _ => None,
        }
    }

    /// With two buttons held across a focus loss, only the first pressed is released, as LWJGL
    /// takes the mouse capture on a press only while it holds none and on losing it queues a
    /// release for the captured button alone. Left, then right while the left drag is on: the
    /// left drag spreads 63 stone over slots 1 and 2 and the leftover stays on the cursor (no
    /// right release puts it in slot 2). Right, then left while the right drag is on: the right
    /// drag puts one stone in each slot (java18 `client/gui/inventory/GuiContainer.java:615-624`;
    /// a left release would cancel it, `:558-564`).
    #[test]
    fn two_buttons_held_across_a_focus_loss_release_only_the_first() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            for (first, second, drag, left) in [
                (
                    MouseButton::Left,
                    MouseButton::Right,
                    ["3/-999/0/5", "3/1/1/5", "3/2/1/5", "3/-999/2/5"],
                    1,
                ),
                (
                    MouseButton::Right,
                    MouseButton::Left,
                    ["3/-999/4/5", "3/1/5/5", "3/2/5/5", "3/-999/6/5"],
                    61,
                ),
            ] {
                let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
                    return;
                };
                let mut input = InputState::new();
                open_chest(&mut client, 3);
                let Ui::Container(screen) = &mut client.ui else {
                    panic!("the chest");
                };
                screen.container.set_cursor(Some(mc_protocol::ItemStack {
                    item_id: 1,
                    count: 63,
                    damage: 0,
                    nbt: None,
                }));
                drain(&mut to_net);
                let p: Vec<(f64, f64)> = (0..5).map(|id| slot_pixel(&mut client, id)).collect();
                input.on_cursor_moved(p[0].0, p[0].1);
                frame(&mut client, &mut input);
                input.on_mouse_button(first, true);
                frame(&mut client, &mut input);
                tick(&mut client, &mut input);
                frame(&mut client, &mut input);
                assert_eq!(window_clicks(&drain(&mut to_net)), Vec::<String>::new());
                for slot in [1, 2] {
                    input.on_cursor_moved(p[slot].0, p[slot].1);
                    frame(&mut client, &mut input);
                }
                input.on_mouse_button(second, true);
                frame(&mut client, &mut input);
                focus_round_trip(&mut client, &mut input);
                tick(&mut client, &mut input);
                frame(&mut client, &mut input);
                let what = format!("{version}, {first:?} then {second:?}");
                assert_eq!(window_clicks(&drain(&mut to_net)), drag, "{what}");
                assert_eq!(cursor_count(&client), Some(left), "{what}: the cursor");
                assert_eq!(client.event_button, None, "{what}: released");
                input.on_cursor_moved(p[4].0, p[4].1);
                frame(&mut client, &mut input);
                input.on_mouse_button(MouseButton::Left, true);
                frame(&mut client, &mut input);
                input.on_mouse_button(MouseButton::Left, false);
                frame(&mut client, &mut input);
                tick(&mut client, &mut input);
                frame(&mut client, &mut input);
                assert_eq!(window_clicks(&drain(&mut to_net)), ["3/4/0/0"], "{what}");
                assert_eq!(cursor_count(&client), None, "{what}: put down");
            }
        }
    }

    /// The hotbar slot changes the client sent (C09) among `sent`.
    fn slot_changes(sent: &[String]) -> usize {
        sent.iter().filter(|p| p.contains("HeldItemChange")).count()
    }

    /// The packets of an in-game click among `sent`: swings (C0A), entity attacks and uses (C02)
    /// and item uses (C08).
    fn click_packets(sent: &[String]) -> usize {
        sent.iter()
            .filter(|p| {
                p.contains("Animation")
                    || p.contains("UseEntity")
                    || p.contains("PlayerBlockPlacement")
            })
            .count()
    }

    /// In game, a click and then Escape before an iteration with a tick: vanilla's tick reads the
    /// click in its mouse loop (java18 `client/Minecraft.java:1838`, java17 `:1652`) and the Escape
    /// in its keyboard loop (`:1904`, `:1948`; java17 `:1710`, `:1753`), so the menu opens in that
    /// tick and its unpress stops the tick's walking (`displayGuiScreen` -> `unPressAllKeys`,
    /// java18 `:1012`, java17 `:776`, both before `updateEntities`). The unpress also leaves the
    /// tick's attack loop (java18 `:2147-2150`, java17 `:1909-1912`) nothing: no swing, no attack,
    /// where the same click without the Escape swings. A wheel notch after it goes to the menu: no
    /// hotbar step, no C09.
    #[test]
    fn a_click_then_escape_in_one_tick_open_the_menu_in_that_tick() {
        fn observe(client: &mut Client, keys: &mc_render::KeyBindings) -> String {
            format!(
                "{} slot {} forward {}",
                client.ui.name(),
                client.held_slot(),
                keys.is_down(mc_render::input::keys::FORWARD)
            )
        }
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            let Some((mut client, _dir, _to_game, to_net)) = joined(version) else {
                return;
            };
            in_game(&mut client);
            let mut shell = Shell::new(to_net);
            shell.key(&mut client, KeyCode::KeyW, true);
            shell.iterate(&mut client, 1, observe);
            shell.button(&client, MouseButton::Left, true);
            shell.button(&client, MouseButton::Left, false);
            shell.key(&mut client, KeyCode::Escape, true);
            shell.key(&mut client, KeyCode::Escape, false);
            shell.iterate(&mut client, 1, observe);
            shell.wheel(true);
            shell.iterate(&mut client, 0, observe);
            shell.iterate(&mut client, 1, observe);
            shell.iterate(&mut client, 1, observe);
            assert_eq!(shell.seen[0], "in_game slot 0 forward true", "{version}");
            assert_eq!(
                shell.seen[1..],
                ["pause slot 0 forward false"; 4],
                "{version}: the menu opened in the click's tick"
            );
            assert_eq!(slot_changes(&shell.sent), 0, "{version}: {:#?}", shell.sent);
            assert_eq!(
                click_packets(&shell.sent),
                0,
                "{version}: {:#?}",
                shell.sent
            );

            // The same click without the Escape swings in its tick.
            let Some((mut client, _dir, _to_game, to_net)) = joined(version) else {
                return;
            };
            in_game(&mut client);
            let mut shell = Shell::new(to_net);
            shell.iterate(&mut client, 1, observe);
            shell.button(&client, MouseButton::Left, true);
            shell.button(&client, MouseButton::Left, false);
            shell.iterate(&mut client, 1, observe);
            assert_eq!(
                click_packets(&shell.sent),
                1,
                "{version}: the click alone: {:#?}",
                shell.sent
            );
        }
    }

    /// Escape and binding keys in one tick, in both orders. Vanilla's keyboard loop applies each
    /// key's binding edge as it reads it (java18 `client/Minecraft.java:1904-1912`, java17
    /// `:1710-1717`) and the Escape's `unPressAllKeys` clears only what came before it, so after an
    /// Escape the hotbar key and the drop key still count (`:2077`, `:2105`: a C09 next tick and a
    /// C07), and the keys reach the menu (a second Escape closes it, `:1942`). Before the Escape,
    /// they are cancelled.
    #[test]
    fn escape_and_binding_keys_in_one_tick_count_as_in_vanilla() {
        fn observe(client: &mut Client, _: &mc_render::KeyBindings) -> String {
            format!("{} slot {}", client.ui.name(), client.held_slot())
        }
        // No digging here: every C07 is the drop key's.
        fn drops(sent: &[String]) -> usize {
            sent.iter().filter(|p| p.contains("PlayerDigging")).count()
        }
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            for (case, script) in [
                ("escape first", "E2Q"),
                ("escape last", "2QE"),
                ("escape twice", "E2QE"),
            ] {
                let Some((mut client, _dir, _to_game, to_net)) = joined(version) else {
                    return;
                };
                in_game(&mut client);
                let stack = mc_protocol::ItemStack {
                    item_id: 1,
                    count: 16,
                    damage: 0,
                    nbt: None,
                };
                client.react_to_window(&WindowEvent::SetSlot {
                    window_id: 0,
                    slot: 36,
                    item: Some(stack),
                });
                let mut shell = Shell::new(to_net);
                shell.iterate(&mut client, 1, observe);
                for key in script.chars() {
                    let code = match key {
                        'E' => KeyCode::Escape,
                        '2' => KeyCode::Digit2,
                        _ => KeyCode::KeyQ,
                    };
                    shell.key(&mut client, code, true);
                    shell.key(&mut client, code, false);
                }
                shell.iterate(&mut client, 1, observe);
                shell.iterate(&mut client, 1, observe);
                let what = format!("{version}, {case}");
                let (screen, slot, dropped, sent_slots) = match case {
                    "escape first" => ("pause", 1, 1, 1),
                    "escape last" => ("pause", 0, 0, 0),
                    _ => ("in_game", 1, 1, 1),
                };
                assert_eq!(
                    shell.seen[2],
                    format!("{screen} slot {slot}"),
                    "{what}: {:#?}",
                    shell.seen
                );
                assert_eq!(drops(&shell.sent), dropped, "{what}: {:#?}", shell.sent);
                assert_eq!(slot_changes(&shell.sent), sent_slots, "{what}");
            }
        }
    }

    /// Four dirt in slot `slot` of window `window`, as the server's S2F puts it there.
    fn dirt_in(client: &mut Client, window: i8, slot: i16) {
        client.react_to_window(&WindowEvent::SetSlot {
            window_id: window,
            slot,
            item: Some(mc_protocol::ItemStack {
                item_id: 3,
                count: 4,
                damage: 0,
                nbt: None,
            }),
        });
    }

    /// A still left click at window pixel `at`: pressed in one frame, released in the next, then
    /// the tick whose screen phase hands both to the screen.
    fn still_click(client: &mut Client, input: &mut InputState, (x, y): (f64, f64)) {
        input.on_cursor_moved(x, y);
        frame(client, input);
        input.on_mouse_button(MouseButton::Left, true);
        frame(client, input);
        input.on_mouse_button(MouseButton::Left, false);
        frame(client, input);
        tick(client, input);
    }

    /// A Shift held as the server's window opens still shift-clicks in it, on both versions:
    /// `GuiContainer.mouseClicked` asks `Keyboard.isKeyDown(42) || Keyboard.isKeyDown(54)` when
    /// the tick hands it the click (java18 `client/gui/inventory/GuiContainer.java:416`, java17
    /// `:368`), and `displayGuiScreen` leaves that state alone. The client forgot the held
    /// modifiers whenever a screen opened, so the click went out as mode 0 and took the stack
    /// onto the cursor. Shift let go before the window opened is the control: a plain click.
    #[test]
    fn a_shift_held_as_the_server_opens_its_window_shift_clicks_in_it() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            for held in [true, false] {
                let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
                    return;
                };
                in_game(&mut client);
                client.handle_raw_key(KeyCode::ShiftLeft, true, false, None);
                if !held {
                    client.handle_raw_key(KeyCode::ShiftLeft, false, false, None);
                }
                open_chest(&mut client, 3);
                dirt_in(&mut client, 3, 0);
                drain(&mut to_net);
                let mut input = InputState::new();
                let at = slot_pixel(&mut client, 0);
                still_click(&mut client, &mut input, at);
                assert_eq!(
                    window_clicks(&drain(&mut to_net)),
                    [format!("3/0/0/{}", u8::from(held))],
                    "{version}, Shift held: {held}"
                );
            }
        }
    }

    /// The tick hands the screen its clicks before its keys, but the click reads the key state
    /// live, so a Shift that went down in the click's frame counts even when its key-down came
    /// after the press, as in vanilla: `Keyboard.isKeyDown` is the state of the last
    /// `Display.update`, which had read both. On both versions.
    #[test]
    fn a_shift_pressed_after_the_press_in_its_frame_still_makes_a_shift_click() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
                return;
            };
            in_game(&mut client);
            open_chest(&mut client, 3);
            dirt_in(&mut client, 3, 0);
            drain(&mut to_net);
            let mut input = InputState::new();
            let (x, y) = slot_pixel(&mut client, 0);
            input.on_cursor_moved(x, y);
            frame(&mut client, &mut input);
            input.on_mouse_button(MouseButton::Left, true);
            client.handle_raw_key(KeyCode::ShiftLeft, true, false, None);
            frame(&mut client, &mut input);
            tick(&mut client, &mut input);
            assert_eq!(
                window_clicks(&drain(&mut to_net)),
                ["3/0/0/1"],
                "{version}: the press, then Shift, in one frame"
            );
        }
    }

    /// Shift held, then the inventory key: the tick's binding loop opens the inventory (java18
    /// `client/Minecraft.java:2092-2101`, java17 `:1849-1858`) with Shift still down, so a click
    /// on the hotbar's stack is a shift-click, which moves it into the main inventory. The client
    /// forgot Shift as the inventory opened, and while Shift stays held the OS repeats only the
    /// last key pressed, so nothing brought it back.
    #[test]
    fn a_shift_held_through_the_inventory_key_shift_clicks_in_the_inventory() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
                return;
            };
            in_game(&mut client);
            dirt_in(&mut client, 0, 36);
            let mut input = InputState::new();
            let mut settings = GameSettings::default();
            // Each key edge as the shell delivers it: the raw keyboard, then the bindings.
            for code in [KeyCode::ShiftLeft, KeyCode::KeyE] {
                client.handle_raw_key(code, true, false, None);
                if let Some(key) = input.on_key(code, true, false) {
                    let allowed = ShellApp::game_input_allowed(&client);
                    settings
                        .keys
                        .set_state_when_input_allowed(key, true, allowed);
                }
            }
            tick_with(&mut client, &mut input, &mut settings);
            assert!(
                matches!(&client.ui, Ui::Container(screen) if screen.container.window_id == 0),
                "{version}: the inventory key opened the inventory"
            );
            drain(&mut to_net);
            let at = slot_pixel(&mut client, 36);
            still_click(&mut client, &mut input, at);
            assert_eq!(
                window_clicks(&drain(&mut to_net)),
                ["0/36/0/1"],
                "{version}: a shift-click"
            );
        }
    }

    /// On Windows the two Shift keys send one key-up between them, when the second goes up. Both
    /// held and then let go leave Shift up, so the click is a plain one, as LWJGL's
    /// `WindowsKeyboard.poll` makes it in both versions. The client kept the key that sent no
    /// key-up held, and the click was a shift-click.
    #[test]
    fn on_windows_both_shift_keys_let_go_leave_a_plain_click() {
        if !cfg!(windows) {
            return;
        }
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            let Some((mut client, _dir, _to_game, mut to_net)) = joined(version) else {
                return;
            };
            in_game(&mut client);
            open_chest(&mut client, 3);
            dirt_in(&mut client, 3, 0);
            drain(&mut to_net);
            client.handle_raw_key(KeyCode::ShiftLeft, true, false, None);
            client.handle_raw_key(KeyCode::ShiftRight, true, false, None);
            // Left Shift goes up first and sends nothing; Right Shift's key-up is the one sent.
            client.handle_raw_key(KeyCode::ShiftRight, false, false, None);
            let mut input = InputState::new();
            let at = slot_pixel(&mut client, 0);
            still_click(&mut client, &mut input, at);
            assert_eq!(
                window_clicks(&drain(&mut to_net)),
                ["3/0/0/0"],
                "{version}: Shift is up"
            );
        }
    }

    /// A video export takes the key presses (Escape cancels it), but every key-up still reaches
    /// the raw keyboard, where it queues nothing: a Shift or an F3 let go during an export is up
    /// after it, in both versions. The export swallowed the key-ups too, so the Shift stayed
    /// held and the next window click was a shift-click.
    #[test]
    fn a_video_export_takes_key_presses_but_not_key_ups() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
                return;
            };
            for (code, sequence) in [(KeyCode::ShiftLeft, 1), (KeyCode::F3, 2)] {
                client.shell_key_event(code, true, false, None, sequence);
            }
            let _ = client.keyboard.drain_presses();
            client.tw_export_start_for_test();
            client.shell_key_event(KeyCode::KeyQ, true, false, Some('q'), 3);
            let taken = client.keyboard.drain_presses();
            assert!(taken.is_empty(), "{version}: the export takes the press");
            assert!(client.keyboard.modifiers().shift && client.debug_f3_held);
            for (code, sequence) in [(KeyCode::ShiftLeft, 4), (KeyCode::F3, 5)] {
                client.shell_key_event(code, false, false, None, sequence);
            }
            assert!(!client.keyboard.modifiers().shift, "{version}: Shift is up");
            assert!(!client.debug_f3_held, "{version}: F3 is up");
        }
    }

    /// On Windows the two Shift keys send one key-up between them, for the second let go. In
    /// both versions, sneaking on Left Shift, Right Shift (the menu key) opens the mod menu, Left
    /// Shift goes up first (no key-up), then Right Shift (its key-up), and the menu closes: no
    /// Shift is down, so nothing may press sneak again. The shell's held keys kept Left Shift
    /// down, and Modern Keybinds pressed sneak again at the first tick back. LWJGL releases the
    /// Shift key the OS reports up as a key event (`WindowsKeyboard.poll`, 2.9.4 for each key,
    /// 2.9.1 while both read down), which `runTick` hands to `KeyBinding.setKeyBindState`
    /// (java18 `client/Minecraft.java:1904-1907`, java17 `:1710-1712`).
    #[test]
    fn on_windows_two_shift_keys_let_go_in_the_mod_menu_do_not_sneak_again() {
        use mc_render::input::{keys, Input};
        if !cfg!(windows) {
            return;
        }
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
                return;
            };
            in_game(&mut client);
            let mut bindings = client.settings.keys.clone();
            let mut held = InputState::new();
            held.on_key(KeyCode::ShiftLeft, true, false);
            bindings.set_state(Input::Key(KeyCode::ShiftLeft), true);
            client.handle_raw_key(KeyCode::ShiftLeft, true, false, None);
            client.handle_game_input(&held, &mut bindings);
            assert!(
                bindings.is_down(keys::SNEAK),
                "{version}: Left Shift sneaks"
            );
            // Right Shift, the menu key, opens the mod menu; no binding sees its press.
            held.on_key(KeyCode::ShiftRight, true, false);
            client.handle_raw_key(KeyCode::ShiftRight, true, false, None);
            assert!(matches!(client.ui, Ui::ModMenu(_)), "{version}: the menu");
            client.handle_game_input(&held, &mut bindings);
            assert!(!bindings.is_down(keys::SNEAK), "{version}: unpressed");
            // Left Shift goes up first: Windows sends nothing. Then Right Shift: its key-up.
            held.on_key(KeyCode::ShiftRight, false, false);
            client.handle_raw_key(KeyCode::ShiftRight, false, false, None);
            client.close_mod_menu(std::time::Instant::now());
            assert!(matches!(client.ui, Ui::InGame), "{version}: back in game");
            client.handle_game_input(&held, &mut bindings);
            assert!(
                !bindings.is_down(keys::SNEAK),
                "{version}: no Shift is held, yet Modern Keybinds re-pressed sneak"
            );
            assert!(!held.key_down(KeyCode::ShiftLeft), "{version}: held keys");
            assert!(
                !client.keyboard.modifiers().shift,
                "{version}: raw keyboard"
            );
        }
    }

    /// The in-game F3 chords read `Keyboard.isKeyDown(61)` when their key comes (java18
    /// `client/Minecraft.java:1951-2012`, java17 `:1756-1790`), and a screen opening leaves that
    /// state alone: F3 held while chat opens and closes still makes F3+B toggle the hitboxes, in
    /// both versions. The client forgot F3 as the screen opened, so the chord needed F3 pressed
    /// again. A focus loss is the control: the client releases every key then.
    #[test]
    fn an_f3_held_through_a_screen_still_makes_its_chords() {
        for version in [GameVersion::V1_7_10, GameVersion::V1_8_9] {
            let Some((mut client, _dir, _to_game, _to_net)) = joined(version) else {
                return;
            };
            in_game(&mut client);
            let mut input = InputState::new();
            client.handle_raw_key(KeyCode::F3, true, false, None);
            frame(&mut client, &mut input);
            tick(&mut client, &mut input);
            client.open_chat("");
            client.show_screen(None);
            assert!(matches!(client.ui, Ui::InGame), "{version}: back in game");
            let shown = client.debug_bounding_box;
            let tap_b = |client: &mut Client, input: &mut InputState| {
                client.handle_raw_key(KeyCode::KeyB, true, false, Some('b'));
                client.handle_raw_key(KeyCode::KeyB, false, false, None);
                frame(client, input);
                tick(client, input);
            };
            tap_b(&mut client, &mut input);
            assert_eq!(
                client.debug_bounding_box, !shown,
                "{version}: F3 is still down: F3+B"
            );
            focus_round_trip(&mut client, &mut input);
            tap_b(&mut client, &mut input);
            assert_eq!(
                client.debug_bounding_box, !shown,
                "{version}: after a focus loss, B alone"
            );
        }
    }
}
