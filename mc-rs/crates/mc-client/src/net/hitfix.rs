//! HitFix (`mc_mods::mods::hitfix`) for one 1.7.10 connection: the server's switch, which the
//! connection task sets from the plugin messages it reads, and the answer it sends.
//!
//! HitFix decides where a 1.7.10 session's queued packets are applied: with it in effect (the
//! player's switch on and the server's not off) at the start of every frame as well as in the
//! tick (`app/net_v5.rs`), as 1.8.9 applies its own; otherwise in the tick only, as vanilla
//! 1.7.10 does. Sending is not part of it: a 1.7.10 connection always has Nagle's algorithm off
//! (`net/task_v5.rs`, `configure_socket`).
//!
//! The server's messages are plugin messages the task reads the moment they arrive, before the
//! game applies the packets queued ahead of them, and then passes on to the game like any other:
//!
//! | Channel | What happens |
//! |---|---|
//! | `HitFixDisable` | off for this connection, whatever the payload |
//! | `HitFixEnable` | the player's switch decides again |
//! | `HitFixcheck` | answered at once on `HitFixYes` with the same payload, switches on or off |
//!
//! Nothing is registered on these channels. The server's switch belongs to the connection: a new
//! connection starts without it, and a proxy moving the player to another server keeps it. A
//! 1.8.9 connection never reads any of this: its task is the 1.8.9 one, which passes these
//! messages to the game untouched.

use std::sync::atomic::{AtomicBool, Ordering};

use mc_protocol::v5::{c2s, C2SPlay5};

/// The server turns HitFix off for the connection.
pub const DISABLE_CHANNEL: &str = "HitFixDisable";
/// The server turns it back on (the player's switch decides again).
pub const ENABLE_CHANNEL: &str = "HitFixEnable";
/// The server asks whether the client has HitFix.
pub const CHECK_CHANNEL: &str = "HitFixcheck";
/// The answer to [`CHECK_CHANNEL`], with the question's payload.
pub const REPLY_CHANNEL: &str = "HitFixYes";

/// The server's switch for one connection, set by its connection task and read by the game.
#[derive(Debug, Default)]
pub struct HitFixLink {
    /// Set by [`DISABLE_CHANNEL`], cleared by [`ENABLE_CHANNEL`]; clear on a new connection.
    off_by_server: AtomicBool,
}

impl HitFixLink {
    /// Whether the server has switched HitFix off for this connection.
    #[must_use]
    pub fn off_by_server(&self) -> bool {
        self.off_by_server.load(Ordering::Acquire)
    }

    /// The server's switch. `true` when that changed it.
    pub(crate) fn set_off_by_server(&self, off: bool) -> bool {
        self.off_by_server.swap(off, Ordering::AcqRel) != off
    }

    /// What the connection task does with a plugin message from the server, before the game
    /// gets it: the server's switch follows [`DISABLE_CHANNEL`] and [`ENABLE_CHANNEL`], and a
    /// [`CHECK_CHANNEL`] question gets its answer, returned for the task to send at once. Every
    /// other channel is left alone.
    pub(crate) fn on_server_message(&self, channel: &str, data: &[u8]) -> ServerMessage {
        match channel {
            DISABLE_CHANNEL | ENABLE_CHANNEL => {
                let off = channel == DISABLE_CHANNEL;
                let changed = self.set_off_by_server(off);
                if changed {
                    tracing::info!(off_by_server = off, "HitFix switched by the server");
                }
                ServerMessage::Switched { changed }
            }
            CHECK_CHANNEL if data.len() <= c2s::MAX_PLUGIN_PAYLOAD => {
                ServerMessage::Answer(C2SPlay5::PluginMessage(c2s::PluginMessage {
                    channel: REPLY_CHANNEL.to_owned(),
                    data: data.to_vec(),
                }))
            }
            // A 1.7.10 C17 cannot carry it back (the constructor refuses it); no answer
            // rather than a packet the server would read short.
            CHECK_CHANNEL => {
                tracing::warn!(bytes = data.len(), "HitFix check too long to answer");
                ServerMessage::Other
            }
            _ => ServerMessage::Other,
        }
    }
}

/// What [`HitFixLink::on_server_message`] made of a plugin message.
#[derive(Debug, PartialEq)]
pub(crate) enum ServerMessage {
    /// The server's switch was set; `changed` when it was not already that way.
    Switched { changed: bool },
    /// The answer to send now.
    Answer(C2SPlay5),
    /// Not a HitFix message.
    Other,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_switches_it_off_and_on_and_a_new_connection_starts_clear() {
        let link = HitFixLink::default();
        assert!(!link.off_by_server(), "a new connection starts clear");
        assert_eq!(
            link.on_server_message(DISABLE_CHANNEL, &[]),
            ServerMessage::Switched { changed: true }
        );
        assert!(link.off_by_server());
        // Again, with a payload: still off, nothing changed.
        assert_eq!(
            link.on_server_message(DISABLE_CHANNEL, &[1]),
            ServerMessage::Switched { changed: false }
        );
        assert_eq!(
            link.on_server_message(ENABLE_CHANNEL, &[]),
            ServerMessage::Switched { changed: true }
        );
        assert!(!link.off_by_server());
        assert_eq!(
            link.on_server_message(ENABLE_CHANNEL, &[]),
            ServerMessage::Switched { changed: false }
        );
    }

    #[test]
    fn a_check_is_answered_with_its_payload_whatever_the_switch() {
        for off in [false, true] {
            let link = HitFixLink::default();
            link.set_off_by_server(off);
            let answer = |data: &[u8]| link.on_server_message(CHECK_CHANNEL, data);
            assert_eq!(
                answer(&[1, 2, 3]),
                ServerMessage::Answer(C2SPlay5::PluginMessage(c2s::PluginMessage {
                    channel: "HitFixYes".to_owned(),
                    data: vec![1, 2, 3],
                }))
            );
            assert_eq!(
                answer(&[]),
                ServerMessage::Answer(C2SPlay5::PluginMessage(c2s::PluginMessage {
                    channel: "HitFixYes".to_owned(),
                    data: Vec::new(),
                }))
            );
            // The longest payload a 1.7.10 C17 carries is answered, one byte more is not.
            let longest = vec![7; c2s::MAX_PLUGIN_PAYLOAD];
            assert!(matches!(answer(&longest), ServerMessage::Answer(_)));
            let too_long = vec![7; c2s::MAX_PLUGIN_PAYLOAD + 1];
            assert_eq!(answer(&too_long), ServerMessage::Other);
            // The question changes no switch.
            assert_eq!(link.off_by_server(), off);
        }
    }

    /// Channel names are matched exactly: the check's lower-case `c` is part of the name, and
    /// other channels (vanilla's, a server's own) are left alone.
    #[test]
    fn only_the_exact_channels_count() {
        let link = HitFixLink::default();
        for channel in [
            "HitFixCheck",
            "hitfixdisable",
            "HitFixDisable ",
            "HitFixYes",
            "MC|Brand",
            "REGISTER",
            "",
        ] {
            assert_eq!(link.on_server_message(channel, &[]), ServerMessage::Other);
        }
        assert!(!link.off_by_server());
    }
}
