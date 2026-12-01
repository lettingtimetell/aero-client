//! What Discord is sent: the handshake, the activity and its clear, and how its answers read.
//!
//! The activity is built from a [`Status`] and the build's fixed [`Look`] only. Neither has room
//! for a server's address or name, a player's name or anything else from the game, so no caller
//! can put one in.

use serde_json::{json, Value};

/// The website the activity's button opens.
pub const WEBSITE: &str = "https://aero-client.com";
/// The button's label (Discord allows 1 to 32 characters).
pub const BUTTON_LABEL: &str = "Visit aero-client.com";
/// The text shown when the pointer rests on the logo.
pub const LARGE_TEXT: &str = "Aero Client";
/// The logo when the build names no other (`AERO_DISCORD_LARGE_IMAGE`): the key of the art asset
/// uploaded to the application (Rich Presence > Art Assets). Discord keeps asset keys in lower
/// case.
pub const DEFAULT_LARGE_IMAGE: &str = "aero_logo";

/// Where the player is: the one thing the activity says about the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Status {
    /// The title screen and every menu outside a world: the server list, the options,
    /// connecting, a disconnect screen.
    Menus,
    /// In a world, menus over it included (the pause menu, the inventory, chat).
    InGame,
    /// Watching a replay in the replay viewer.
    Replay,
}

impl Status {
    /// The line Discord shows under the application's name (`state`; 2 to 128 characters).
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Status::Menus => "In the menus",
            Status::InGame => "In game",
            Status::Replay => "Watching a replay",
        }
    }
}

/// Everything the activity shows besides the status, fixed for a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Look {
    /// The Discord application id (its name is what profiles show: "Playing Aero Client").
    pub(crate) app_id: String,
    /// The logo: an art asset's key in the application, or an image URL (Discord shows a
    /// publicly reachable image through its media proxy).
    pub(crate) large_image: String,
    /// When the client started, in Unix milliseconds: Discord counts the time played from it.
    pub(crate) start_ms: Option<u64>,
}

/// The handshake's body.
#[must_use]
pub(crate) fn handshake(app_id: &str) -> Vec<u8> {
    json!({ "v": 1, "client_id": app_id })
        .to_string()
        .into_bytes()
}

/// A `SET_ACTIVITY` command's body: the activity for `status`, or with `None` no activity, which
/// clears it.
#[must_use]
pub(crate) fn set_activity(pid: u32, nonce: &str, look: &Look, status: Option<Status>) -> Vec<u8> {
    let mut args = json!({ "pid": pid });
    if let Some(status) = status {
        let mut activity = json!({
            "state": status.text(),
            "assets": { "large_image": look.large_image, "large_text": LARGE_TEXT },
            "buttons": [{ "label": BUTTON_LABEL, "url": WEBSITE }],
            "instance": false,
        });
        if let Some(start) = look.start_ms {
            activity["timestamps"] = json!({ "start": start });
        }
        args["activity"] = activity;
    }
    json!({ "cmd": "SET_ACTIVITY", "args": args, "nonce": nonce })
        .to_string()
        .into_bytes()
}

/// The fields of an answer or event the worker looks at; the rest (a READY names the player) is
/// never kept or logged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Answer {
    /// `evt`: `READY`, `ERROR`, or none for a command's answer.
    pub(crate) event: Option<String>,
    /// `nonce`: the command answered.
    pub(crate) nonce: Option<String>,
}

impl Answer {
    /// Reads `body`; anything that is not a JSON object reads as an empty answer.
    #[must_use]
    pub(crate) fn read(body: &[u8]) -> Self {
        let Ok(value) = serde_json::from_slice::<Value>(body) else {
            return Self::default();
        };
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        Self {
            event: text("evt"),
            nonce: text("nonce"),
        }
    }
}

/// Why Discord said no, for the log: the code and message of a `CLOSE` frame or of an `ERROR`
/// event's `data` (Discord's own words, such as "Invalid Client ID"), shortened.
#[must_use]
pub(crate) fn refusal(body: &[u8]) -> String {
    let value = serde_json::from_slice::<Value>(body).unwrap_or(Value::Null);
    let reason = value.get("data").unwrap_or(&value);
    let code = reason
        .get("code")
        .map_or_else(String::new, Value::to_string);
    let message: String = reason
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .take(160)
        .collect();
    format!("code {code}: {message}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(start_ms: Option<u64>) -> Look {
        Look {
            app_id: "123456789012345678".to_owned(),
            large_image: DEFAULT_LARGE_IMAGE.to_owned(),
            start_ms,
        }
    }

    fn parse(bytes: &[u8]) -> Value {
        serde_json::from_slice(bytes).expect("JSON")
    }

    /// The handshake Discord's RPC documentation gives: version 1 and the application id.
    #[test]
    fn the_handshake_is_version_one_and_the_application_id() {
        assert_eq!(
            parse(&handshake("123456789012345678")),
            json!({ "v": 1, "client_id": "123456789012345678" })
        );
    }

    /// The whole activity, every key and every value: the status line, the logo with its text,
    /// the start time and the one button to the website. Nothing else is in it, so nothing from
    /// the game (a server, a player) can be.
    #[test]
    fn the_activity_says_the_status_the_logo_the_time_and_the_button_and_nothing_else() {
        let start = 1_764_370_000_000_u64;
        for (status, text) in [
            (Status::Menus, "In the menus"),
            (Status::InGame, "In game"),
            (Status::Replay, "Watching a replay"),
        ] {
            assert_eq!(status.text(), text);
            assert_eq!(
                parse(&set_activity(4242, "7", &look(Some(start)), Some(status))),
                json!({
                    "cmd": "SET_ACTIVITY",
                    "args": {
                        "pid": 4242,
                        "activity": {
                            "state": text,
                            "timestamps": { "start": start },
                            "assets": {
                                "large_image": "aero_logo",
                                "large_text": "Aero Client",
                            },
                            "buttons": [
                                { "label": "Visit aero-client.com", "url": "https://aero-client.com" }
                            ],
                            "instance": false,
                        },
                    },
                    "nonce": "7",
                }),
                "{status:?}"
            );
        }
        let untimed = parse(&set_activity(1, "8", &look(None), Some(Status::InGame)));
        assert!(untimed["args"]["activity"].get("timestamps").is_none());
        // Discord's limits: a state of 2 to 128 characters, a label of 1 to 32, a URL up to 512.
        for status in [Status::Menus, Status::InGame, Status::Replay] {
            assert!((2..=128).contains(&status.text().chars().count()));
        }
        assert!((1..=32).contains(&BUTTON_LABEL.chars().count()));
        assert!(WEBSITE.len() <= 512 && DEFAULT_LARGE_IMAGE.len() <= 512);
    }

    /// The clear is the same command with no activity.
    #[test]
    fn the_clear_is_set_activity_without_an_activity() {
        assert_eq!(
            parse(&set_activity(4242, "9", &look(Some(1)), None)),
            json!({ "cmd": "SET_ACTIVITY", "args": { "pid": 4242 }, "nonce": "9" })
        );
    }

    /// An answer is read for its event and nonce only; a CLOSE or ERROR reads as its code and
    /// message; anything unreadable is empty, never an error.
    #[test]
    fn answers_and_refusals_read_only_what_the_worker_needs() {
        let ready = br#"{"cmd":"DISPATCH","data":{"v":1,"user":{"id":"1","username":"someone"}},"evt":"READY","nonce":null}"#;
        assert_eq!(
            Answer::read(ready),
            Answer {
                event: Some("READY".to_owned()),
                nonce: None
            }
        );
        let answer = br#"{"cmd":"SET_ACTIVITY","data":null,"evt":null,"nonce":"12"}"#;
        assert_eq!(Answer::read(answer).nonce.as_deref(), Some("12"));
        assert_eq!(Answer::read(b"not json"), Answer::default());
        assert_eq!(
            refusal(br#"{"code":4000,"message":"Invalid Client ID"}"#),
            "code 4000: Invalid Client ID"
        );
        assert_eq!(
            refusal(
                br#"{"cmd":"SET_ACTIVITY","data":{"code":4000,"message":"bad"},"evt":"ERROR"}"#
            ),
            "code 4000: bad"
        );
        assert_eq!(refusal(b"\x00"), "code : ");
    }
}
