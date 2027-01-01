//! Chat's "Hide/show key" (`mc_mods::mods::chat::HIDE_KEY`), the client half: a key that hides the
//! chat over the game, and shows it again. It works whether or not the Chat mod is on.
//!
//! * **In game only, once per press.** The key is sampled once per frame as a press edge, like
//!   the Chat Macros keys: a key that is already down when the game regains input (it was
//!   pressed in a screen, or held while one closed) does nothing until it is pressed again, the
//!   OS key repeat never makes a new edge, and with F3 held the press belongs to F3.
//! * **Drawing only.** While hidden, [`mc_ui::screens::chat::ChatLog::draw`] skips the lines over
//!   the game. Messages still arrive and are kept, and with the chat open (T, `/`, the bed's
//!   chat) they show as usual. Vanilla's "Chat: Shown/Hidden", which the server is told about,
//!   is never changed, and nothing is sent, in 1.8.9 and 1.7.10 mode alike.
//! * **Not saved.** The chat starts shown at every launch, and taking the key away shows it again
//!   at once.
//!
//! The hook is [`Client::toggle_chat_shell_frame`], in `ShellApp::frame` after the Chat Macros
//! keys: a `u64` compare and a few `bool` tests a frame while no key is set.

use mc_mods::mods::chat::{DESCRIPTOR, HIDE_KEY as KEY};
use mc_mods::ModSettings;
use mc_render::input::Input;
use mc_render::InputState;

use super::super::{Client, Ui};

/// The key as last read, its state at the last sample, and whether the chat is hidden
/// (`Client::toggle_chat`).
#[derive(Debug)]
pub(crate) struct ToggleChat {
    /// The settings generation the key was read at (`0` = never; the store starts at 1).
    seen: u64,
    key: Input,
    /// Whether the key was down at the previous sample.
    down: bool,
    /// False until one sample has been taken since the key was set, so a key held at that moment
    /// (the press that set it) is not a press.
    armed: bool,
    /// The chat is hidden over the game. Never saved.
    pub(crate) hidden: bool,
}

impl Default for ToggleChat {
    fn default() -> Self {
        Self {
            seen: 0,
            key: Input::Unbound,
            down: false,
            armed: false,
            hidden: false,
        }
    }
}

impl ToggleChat {
    /// Re-read the key when the settings changed. Without one the chat is shown again.
    fn sync(&mut self, settings: &ModSettings) {
        let generation = settings.generation();
        if self.seen == generation {
            return;
        }
        self.seen = generation;
        let key = Input::from_lwjgl(settings.key(DESCRIPTOR.id, KEY));
        if key != self.key {
            self.key = key;
            self.armed = false;
        }
        if !self.set() {
            self.hidden = false;
        }
    }

    /// Whether a key is set.
    fn set(&self) -> bool {
        self.key != Input::Unbound
    }

    /// One sample of the key: `down` is its physical state, `in_game` whether the world has the
    /// input. A press edge in game hides the chat, or shows it again.
    fn sample(&mut self, down: bool, in_game: bool) {
        if !self.set() {
            self.armed = false;
            self.down = false;
            return;
        }
        let armed = std::mem::replace(&mut self.armed, true);
        let pressed = armed && down && !self.down;
        self.down = down;
        if pressed && in_game {
            self.hidden = !self.hidden;
        }
    }
}

impl Client {
    /// The key that hides the chat, sampled once per frame from the live input, and the chat log told
    /// whether its lines are hidden.
    pub(crate) fn toggle_chat_shell_frame(&mut self, input: &InputState) {
        let state = &mut self.toggle_chat;
        state.sync(&self.mods.settings);
        if state.set() || state.armed {
            let in_game =
                matches!(self.ui, Ui::InGame) && !self.debug_f3_held && self.session.is_some();
            let down = state.set() && input.is_down(state.key);
            state.sample(down, in_game);
        }
        // Every frame, so a log swapped in (a replay opening or closing) follows too.
        if self.chat.is_hidden() != state.hidden {
            self.chat.set_hidden(state.hidden);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::config::{ClientConfig, LoginMode};
    use crate::net::{NetHandle, ToGame, ToNet};
    use crate::session::{JoinSettings, Session};
    use crate::sync::event::ChatPosition;
    use crate::sync::ClientEvent;
    use mc_mods::OptionValue;
    use mc_protocol::connection::LoginOutcome;
    use mc_protocol::play::{s2c as s2c47, S2CPlay};
    use mc_protocol::v5::{s2c as s2c5, S2CPlay5};
    use mc_ui::font::component::ChatComponent;
    use mc_version::GameVersion;
    use tokio::sync::mpsc::UnboundedReceiver;
    use winit::keyboard::KeyCode;

    /// H, LWJGL 35: free in vanilla 1.8.9.
    const H: i32 = 35;

    fn with_key(key: i32) -> ModSettings {
        let mut settings = ModSettings::new();
        settings.set_value(DESCRIPTOR.id, KEY, OptionValue::Key(key));
        assert!(!settings.enabled(DESCRIPTOR.id), "the Chat mod stays off");
        settings
    }

    /// One flip per press: holding the key (or the OS repeat, which never releases it between
    /// samples) flips nothing more; a key already down at the first sample is not a press;
    /// nothing flips while a screen is open, and a press made in a screen does not flip when the
    /// screen closes.
    #[test]
    fn the_key_flips_the_chat_once_per_press_and_only_in_game() {
        let mut state = ToggleChat::default();
        state.sync(&with_key(H));
        assert_eq!(state.key, Input::Key(KeyCode::KeyH));
        let mut flips = Vec::new();
        let mut sample = |state: &mut ToggleChat, down: bool, in_game: bool| {
            let before = state.hidden;
            state.sample(down, in_game);
            flips.push(state.hidden != before);
        };
        sample(&mut state, true, true); // already down at the first sample: not a press
        sample(&mut state, true, true);
        sample(&mut state, false, true);
        sample(&mut state, true, true); // press: hidden
        sample(&mut state, true, true); // held / repeat
        sample(&mut state, false, true);
        sample(&mut state, true, false); // pressed in a screen
        sample(&mut state, true, true); // the screen closed while held: no new press
        sample(&mut state, false, true);
        sample(&mut state, true, true); // press: shown again
        assert_eq!(
            flips,
            [false, false, false, true, false, false, false, false, false, true]
        );
        assert!(!state.hidden);
    }

    /// Taking the key away shows the chat at once; set again, a key held at that moment is not a
    /// press, and the chat stays shown until the next one.
    #[test]
    fn taking_the_key_away_shows_the_chat_and_rearms() {
        let mut settings = with_key(H);
        let mut state = ToggleChat::default();
        state.sync(&settings);
        state.sample(false, true);
        state.sample(true, true);
        assert!(state.hidden);
        settings.set_value(DESCRIPTOR.id, KEY, OptionValue::Key(0));
        state.sync(&settings);
        assert!(!state.hidden, "no key: shown again");
        state.sample(false, true);
        state.sample(true, true);
        assert!(!state.hidden, "no key: nothing to press");
        settings.set_value(DESCRIPTOR.id, KEY, OptionValue::Key(H));
        state.sync(&settings);
        state.sample(true, true); // held as it was set: not a press
        assert!(!state.hidden);
        state.sample(false, true);
        state.sample(true, true);
        assert!(state.hidden);
        // Turning the Chat mod on or off changes nothing here.
        for on in [true, false] {
            settings.set_enabled(DESCRIPTOR.id, on);
            state.sync(&settings);
            assert!(state.hidden, "Chat on: {on}");
        }
    }

    /// An unbound key (the default) never hides the chat.
    #[test]
    fn the_default_unbound_key_does_nothing() {
        let settings = ModSettings::new();
        let mut state = ToggleChat::default();
        state.sync(&settings);
        assert_eq!(state.key, Input::Unbound);
        let input = InputState::new();
        for _ in 0..3 {
            let down = state.key != Input::Unbound && input.is_down(state.key);
            state.sample(down, true);
        }
        assert!(!state.hidden);
    }

    // ---- the client path, in both protocol modes --------------------------------------------

    type Fixture = (Client, tempfile::TempDir, UnboundedReceiver<ToNet>);

    /// A client on the real assets in game on a `version` session that has joined a world, with
    /// what the join queued for the server already drained (`None` = skip without the vanilla
    /// jar).
    fn in_game(version: GameVersion) -> Option<Fixture> {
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
        let (handle, to_game, mut to_net) = NetHandle::new_pair();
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
                    max_players: 60,
                    level_type: "flat".to_owned(),
                })))
            }
            GameVersion::V1_8_9 => ToGame::Packet(S2CPlay::JoinGame(s2c47::JoinGame {
                entity_id: 27,
                hardcore_mode: false,
                game_mode: 0,
                dimension: 0,
                difficulty: 2,
                max_players: 60,
                level_type: "flat".to_owned(),
                reduced_debug_info: false,
            })),
        };
        to_game.try_send(join).expect("room");
        client.poll_in_place();
        client.drain_v5_before_world(&mut mc_render::Camera::default());
        assert!(
            client
                .session
                .as_ref()
                .is_some_and(|session| session.phase().is_live()),
            "joined"
        );
        client.ui = Ui::InGame;
        queued(&mut to_net);
        Some((client, dir, to_net))
    }

    /// Everything queued for the server since the last call.
    fn queued(to_net: &mut UnboundedReceiver<ToNet>) -> usize {
        let mut count = 0;
        while to_net.try_recv().is_ok() {
            count += 1;
        }
        count
    }

    /// The hook end to end on a real `InputState`, in 1.8.9 and 1.7.10 mode: a press in game
    /// hides the chat and the next shows it; holding, a press with the chat open or with F3 held
    /// flips nothing; taking the key away shows it. Vanilla's chat setting never changes and
    /// nothing is sent.
    #[test]
    fn the_shell_frame_hook_hides_and_shows_the_chat_in_both_modes() {
        for version in [GameVersion::V1_8_9, GameVersion::V1_7_10] {
            let Some((mut client, _dir, mut to_net)) = in_game(version) else {
                return;
            };
            let vanilla_visibility = client.settings.chat_visibility;
            client
                .mods
                .settings
                .set_value(DESCRIPTOR.id, KEY, OptionValue::Key(H));
            let h = KeyCode::KeyH;
            let mut input = InputState::new();
            client.toggle_chat_shell_frame(&input); // arms with nothing held
            assert!(!client.chat.is_hidden(), "{version:?}: shown at first");
            input.on_key(h, true, false);
            client.toggle_chat_shell_frame(&input); // the press
            assert!(client.chat.is_hidden(), "{version:?}: hidden");
            input.on_key(h, true, true); // OS repeat
            client.toggle_chat_shell_frame(&input);
            client.toggle_chat_shell_frame(&input); // still held
            assert!(client.chat.is_hidden(), "{version:?}: held: still hidden");

            // Typed into an open chat, the key is text: the chat stays hidden, and shows its
            // lines only while it is open (`ChatLog::draw`'s `chat_open`).
            input.on_key(h, false, false);
            client.toggle_chat_shell_frame(&input);
            client.open_chat("");
            input.on_key(h, true, false);
            client.toggle_chat_shell_frame(&input);
            client.ui = Ui::InGame; // the chat closes while H is still held
            client.toggle_chat_shell_frame(&input);
            assert!(client.chat.is_hidden(), "{version:?}: a press in chat");

            input.on_key(h, false, false);
            client.debug_f3_held = true;
            client.toggle_chat_shell_frame(&input);
            input.on_key(h, true, false);
            client.toggle_chat_shell_frame(&input); // F3+H
            assert!(client.chat.is_hidden(), "{version:?}: F3+H");
            client.debug_f3_held = false;

            input.on_key(h, false, false);
            client.toggle_chat_shell_frame(&input);
            input.on_key(h, true, false);
            client.toggle_chat_shell_frame(&input);
            assert!(!client.chat.is_hidden(), "{version:?}: shown again");
            input.on_key(h, false, false);
            client.toggle_chat_shell_frame(&input);
            input.on_key(h, true, false);
            client.toggle_chat_shell_frame(&input);
            assert!(client.chat.is_hidden(), "{version:?}: hidden again");

            // A log swapped in (a replay opening or closing) follows the next frame.
            client.chat = mc_ui::screens::chat::ChatLog::new();
            client.toggle_chat_shell_frame(&input);
            assert!(client.chat.is_hidden(), "{version:?}: a new log");

            let settings = &mut client.mods.settings;
            settings.set_value(DESCRIPTOR.id, KEY, OptionValue::Key(0));
            client.toggle_chat_shell_frame(&input);
            assert!(!client.chat.is_hidden(), "{version:?}: no key: shown");
            assert_eq!(client.settings.chat_visibility, vanilla_visibility);
            assert_eq!(queued(&mut to_net), 0, "{version:?}: nothing sent");
        }
    }

    /// Messages that arrive while the chat is hidden are kept: they are in the log when it is
    /// shown again.
    #[test]
    fn messages_arriving_while_hidden_are_kept() {
        let Some((mut client, _dir, mut to_net)) = in_game(GameVersion::V1_8_9) else {
            return;
        };
        client
            .mods
            .settings
            .set_value(DESCRIPTOR.id, KEY, OptionValue::Key(H));
        let mut input = InputState::new();
        client.toggle_chat_shell_frame(&input);
        input.on_key(KeyCode::KeyH, true, false);
        client.toggle_chat_shell_frame(&input);
        assert!(client.chat.is_hidden());
        let before = client.chat.received_count();
        client.react(&ClientEvent::Chat {
            component: Box::new(ChatComponent::text("while hidden")),
            position: ChatPosition::Chat,
        });
        assert_eq!(client.chat.received_count(), before + 1);
        input.on_key(KeyCode::KeyH, false, false);
        client.toggle_chat_shell_frame(&input);
        input.on_key(KeyCode::KeyH, true, false);
        client.toggle_chat_shell_frame(&input);
        assert!(!client.chat.is_hidden());
        assert!(client
            .chat
            .lines()
            .iter()
            .any(|line| mc_ui::font::strip_formatting(&line.text).contains("while hidden")));
        assert_eq!(queued(&mut to_net), 0);
    }

    /// Not saved: the settings file keeps the key, and the next launch, reading it, starts with the
    /// chat shown, whatever this one did.
    #[test]
    fn the_hidden_chat_is_not_saved() {
        let Some((mut client, _dir, _to_net)) = in_game(GameVersion::V1_8_9) else {
            return;
        };
        client
            .mods
            .settings
            .set_value(DESCRIPTOR.id, KEY, OptionValue::Key(H));
        let mut input = InputState::new();
        client.toggle_chat_shell_frame(&input);
        input.on_key(KeyCode::KeyH, true, false);
        client.toggle_chat_shell_frame(&input);
        assert!(client.chat.is_hidden());

        let (saved, _) = ModSettings::from_json_str(&client.mods.settings.to_json_string());
        assert_eq!(saved.key(DESCRIPTOR.id, KEY), H);
        let mut next_launch = ToggleChat::default();
        next_launch.sync(&saved);
        assert!(next_launch.set() && !next_launch.hidden, "starts shown");
        assert!(!mc_ui::screens::chat::ChatLog::new().is_hidden());
    }
}
