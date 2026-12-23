//! The protocol's examples (`vectors.json`, shared with the server plugin), both ways, and
//! everything a broken or hostile side could send instead.

use mc_voice::loudness::distance_gain;
use mc_voice::wire::{
    names_the_channel, ClientMessage, ClientPayload, ListChange, ServerFrame, ServerMessage,
    ServerPayload, Welcome, WireError, CHANNEL, MAX_OPUS, MAX_PAYLOAD, MAX_PAYLOADS, PROTOCOL,
};
use mc_voice::{
    ByeReason, Falloff, Group, GroupChange, GroupOptions, Kind, Player, RefusedReason, ResultCode,
    Rules, State, Target,
};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("vectors.json")).expect("vectors.json is JSON")
}

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
        .collect()
}

/// A field that is a number, a text, or another object.
trait Fields {
    fn number(&self, name: &str) -> i64;
    fn text(&self, name: &str) -> String;
    fn bytes(&self, name: &str) -> Vec<u8>;
    fn list(&self, name: &str) -> &Vec<Value>;
    fn has(&self, name: &str) -> bool;
}

impl Fields for Value {
    fn number(&self, name: &str) -> i64 {
        self[name]
            .as_i64()
            .unwrap_or_else(|| panic!("{name} in {self}"))
    }

    fn text(&self, name: &str) -> String {
        self[name]
            .as_str()
            .unwrap_or_else(|| panic!("{name} in {self}"))
            .to_owned()
    }

    fn bytes(&self, name: &str) -> Vec<u8> {
        hex(&self.text(name))
    }

    fn list(&self, name: &str) -> &Vec<Value> {
        self[name]
            .as_array()
            .unwrap_or_else(|| panic!("{name} in {self}"))
    }

    fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }
}

fn options(bits: i64) -> GroupOptions {
    GroupOptions {
        open: bits & 1 != 0,
        password: bits & 2 != 0,
        closed_circle: bits & 4 != 0,
    }
}

fn rules(fields: &Value) -> Rules {
    Rules {
        flags: fields.number("flags") as u16,
        range: fields.number("range") as u8,
        whisper_range: fields.number("whisper_range") as u8,
        falloff: falloff(fields.number("falloff")),
        kbps: fields.number("kbps") as u16,
        frame_bytes: fields.number("frame_bytes") as u16,
        notice: fields.text("notice"),
    }
}

fn falloff(number: i64) -> Falloff {
    match number {
        0 => Falloff::Natural,
        1 => Falloff::Linear,
        other => panic!("fall-off {other}"),
    }
}

/// The payloads an AUDIO example names.
fn payloads(examples: &Value, fields: &Value) -> Vec<Vec<u8>> {
    fields
        .list("payloads")
        .iter()
        .map(|name| examples[name.as_str().expect("a name")].bytes("bytes"))
        .collect()
}

fn client_message(name: &str, fields: &Value, all: &Value) -> ClientMessage {
    let number = |field: &str| fields.number(field) as u16;
    match name.split(' ').next().expect("a name") {
        "HELLO" => ClientMessage::Hello {
            lowest: fields.number("lowest") as u8,
            highest: fields.number("highest") as u8,
            state: State(fields.number("state") as u8),
            capabilities: number("capabilities"),
        },
        "STATE" => ClientMessage::State(State(fields.number("state") as u8)),
        "GROUP_CREATE" => ClientMessage::GroupCreate {
            request: number("request"),
            name: fields.text("name"),
            options: options(fields.number("options")),
            password: fields.text("password"),
        },
        "GROUP_JOIN" => ClientMessage::GroupJoin {
            request: number("request"),
            group: number("group"),
            password: fields.text("password"),
        },
        "GROUP_LEAVE" => ClientMessage::GroupLeave {
            request: number("request"),
            group: number("group"),
        },
        "GROUP_INVITE" => ClientMessage::GroupInvite {
            request: number("request"),
            group: number("group"),
            player: number("player"),
        },
        "GROUP_ANSWER" => ClientMessage::GroupAnswer {
            request: number("request"),
            group: number("group"),
            accept: number("accept") == 1,
        },
        "GROUP_KICK" => ClientMessage::GroupKick {
            request: number("request"),
            group: number("group"),
            player: number("player"),
        },
        "GROUP_EDIT" => ClientMessage::GroupEdit {
            request: number("request"),
            group: number("group"),
            change: GroupChange {
                name: fields.has("name").then(|| fields.text("name")),
                options: fields
                    .has("options")
                    .then(|| (options(fields.number("options")), fields.text("password"))),
                owner: fields.has("owner").then(|| number("owner")),
            },
        },
        "BYE" => ClientMessage::Bye,
        "AUDIO" => ClientMessage::Audio(payloads(&all["client_payloads"], fields)),
        other => panic!("an example this test does not know: {other}"),
    }
}

fn server_message(name: &str, fields: &Value, all: &Value) -> ServerMessage {
    let number = |field: &str| fields.number(field) as u16;
    let ids = |field: &str| -> Vec<u16> {
        fields
            .list(field)
            .iter()
            .map(|id| id.as_i64().expect("an id") as u16)
            .collect()
    };
    match name.split(' ').next().expect("a name") {
        "WELCOME" => ServerMessage::Welcome(Box::new(Welcome {
            protocol: fields.number("protocol") as u8,
            session: fields.number("session") as u32,
            key_up: fields.bytes("key_up").try_into().expect("16 bytes"),
            key_down: fields.bytes("key_down").try_into().expect("16 bytes"),
            udp_port: number("udp_port"),
            udp_host: fields.text("udp_host"),
            transport: fields.number("transport") as u8,
            own_id: number("own_id"),
            rules: rules(&fields["rules"]),
        })),
        "RULES" => ServerMessage::Rules(rules(fields)),
        "REFUSED" => {
            assert_eq!(fields.number("reason"), 2);
            ServerMessage::Refused {
                reason: RefusedReason::NotPermitted,
                text: fields.text("text"),
            }
        }
        "PLAYERS" => ServerMessage::Players(if fields.number("operation") == 2 {
            ListChange::Remove(ids("ids"))
        } else {
            let entries = fields
                .list("players")
                .iter()
                .map(|player| Player {
                    id: player.number("id") as u16,
                    uuid: player.text("uuid").parse().expect("a UUID"),
                    entity: player.number("entity") as i32,
                    name: player.text("name"),
                    state: State(player.number("state") as u8),
                })
                .collect();
            change(fields, entries)
        }),
        "GROUPS" => ServerMessage::Groups(if fields.number("operation") == 2 {
            ListChange::Remove(ids("ids"))
        } else {
            let entries = fields
                .list("groups")
                .iter()
                .map(|group| Group {
                    id: group.number("id") as u16,
                    name: group.text("name"),
                    flags: group.number("flags") as u8,
                    owner: group.number("owner") as u16,
                    count: group.number("count") as u16,
                    members: group
                        .get("members")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .map(|id| id.as_i64().expect("an id") as u16)
                        .collect(),
                })
                .collect();
            change(fields, entries)
        }),
        "INVITED" => ServerMessage::Invited {
            group: number("group"),
            group_name: fields.text("group_name"),
            inviter: number("inviter"),
            inviter_name: fields.text("inviter_name"),
        },
        "RESULT" => {
            assert_eq!(fields.number("code"), 3);
            ServerMessage::Result {
                request: number("request"),
                code: ResultCode::WrongPassword,
                text: fields.text("text"),
            }
        }
        "BYE" => {
            assert_eq!(fields.number("reason"), 1);
            ServerMessage::Bye {
                reason: ByeReason::Stopped,
                text: fields.text("text"),
            }
        }
        "READY" => ServerMessage::Ready,
        "AUDIO" => ServerMessage::Audio(payloads(&all["server_payloads"], fields)),
        other => panic!("an example this test does not know: {other}"),
    }
}

fn change<T>(fields: &Value, entries: Vec<T>) -> ListChange<T> {
    match fields.number("operation") {
        0 => ListChange::Replace(entries),
        1 => ListChange::Update(entries),
        other => panic!("operation {other}"),
    }
}

/// The examples of one part of the file.
fn examples<'a>(all: &'a Value, part: &str) -> impl Iterator<Item = (&'a String, &'a Value)> {
    all[part].as_object().expect("a table").iter()
}

#[test]
fn every_message_of_the_client_has_exactly_these_bytes() {
    let all = vectors();
    assert_eq!(all["protocol"], PROTOCOL);
    assert_eq!(all["channel"], CHANNEL);
    let mut count = 0;
    for (name, example) in examples(&all, "client_messages") {
        let message = client_message(name, &example["fields"], &all);
        let bytes = example.bytes("bytes");
        assert_eq!(message.encode(), bytes, "{name}");
        assert_eq!(ClientMessage::decode(&bytes), Ok(message), "{name}");
        count += 1;
    }
    assert!(count >= 13, "{count}");
}

#[test]
fn every_message_of_the_server_has_exactly_these_bytes() {
    let all = vectors();
    let mut count = 0;
    for (name, example) in examples(&all, "server_messages") {
        let message = server_message(name, &example["fields"], &all);
        let bytes = example.bytes("bytes");
        assert_eq!(message.encode(), bytes, "{name}");
        assert_eq!(ServerMessage::decode(&bytes), Ok(message), "{name}");
        count += 1;
    }
    assert!(count >= 13, "{count}");
}

#[test]
fn every_payload_has_exactly_these_bytes() {
    let all = vectors();
    for (name, example) in examples(&all, "client_payloads") {
        let fields = &example["fields"];
        let opus = fields.has("opus").then(|| fields.bytes("opus"));
        let payload = if name == "PING" {
            ClientPayload::Ping(fields.number("id") as u32)
        } else {
            let target = fields.number("target");
            let group = fields.number("group") as u16;
            ClientPayload::Frame {
                sequence: fields.number("sequence") as u16,
                target: Target {
                    nearby: target & 1 != 0,
                    group: (target & 2 != 0).then_some(group),
                    whisper: target & 4 != 0,
                },
                last: target & 0x80 != 0,
                opus: opus.as_deref().expect("a frame"),
            }
        };
        let bytes = example.bytes("bytes");
        let mut written = Vec::new();
        payload.encode(&mut written);
        assert_eq!(written, bytes, "{name}");
        assert_eq!(ClientPayload::decode(&bytes), Ok(payload), "{name}");
    }
    for (name, example) in examples(&all, "server_payloads") {
        let fields = &example["fields"];
        let opus = fields.has("opus").then(|| fields.bytes("opus"));
        let payload = if name == "PONG" {
            ServerPayload::Pong(fields.number("id") as u32)
        } else {
            let flags = fields.number("flags");
            let position = fields["position"].as_array().map(|position| {
                let at = |axis: usize| position[axis].as_f64().expect("a number") as f32;
                [at(0), at(1), at(2)]
            });
            ServerPayload::Frame(ServerFrame {
                speaker: fields.number("speaker") as u16,
                sequence: fields.number("sequence") as u16,
                kind: match fields.number("kind") {
                    0 => Kind::Nearby,
                    1 => Kind::Group,
                    _ => Kind::Announcement,
                },
                whisper: flags & 1 != 0,
                last: flags & 0x80 != 0,
                group: fields.number("group") as u16,
                range: fields.number("range") as u8,
                position,
                opus: opus.as_deref().expect("a frame"),
            })
        };
        let bytes = example.bytes("bytes");
        let mut written = Vec::new();
        payload.encode(&mut written);
        assert_eq!(written, bytes, "{name}");
        assert_eq!(ServerPayload::decode(&bytes), Ok(payload), "{name}");
    }
}

#[test]
fn distances_are_as_loud_as_the_examples_say() {
    let all = vectors();
    let examples = all.list("loudness");
    assert!(examples.len() >= 28);
    for example in examples {
        let gain = distance_gain(
            falloff(example.number("falloff")),
            example["distance"].as_f64().expect("a distance") as f32,
            example.number("range") as u8,
        );
        let expected = example["gain"].as_f64().expect("a gain") as f32;
        assert!((gain - expected).abs() < 1e-5, "{example}: {gain}");
    }
}

/// Every example's bytes, as the client reads them.
fn from_the_server() -> Vec<Vec<u8>> {
    let all = vectors();
    ["server_messages", "server_payloads"]
        .iter()
        .flat_map(|part| {
            examples(&all, part)
                .map(|(_, example)| example.bytes("bytes"))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Reads `data` every way this side ever would.
fn read(data: &[u8]) {
    // What was understood can be written and is understood again. Only a text of broken bytes gets
    // longer when it is repaired, so it may be cut at its longest length when it is written.
    if let Ok(message) = ServerMessage::decode(data) {
        let again = ServerMessage::decode(&message.encode()).expect("our own message");
        assert_eq!(ServerMessage::decode(&again.encode()), Ok(again.clone()));
        if !format!("{message:?}").contains(char::REPLACEMENT_CHARACTER) {
            assert_eq!(again, message);
        }
    }
    if let Ok(message) = ClientMessage::decode(data) {
        let again = ClientMessage::decode(&message.encode()).expect("our own message");
        assert_eq!(ClientMessage::decode(&again.encode()), Ok(again.clone()));
        if !format!("{message:?}").contains(char::REPLACEMENT_CHARACTER) {
            assert_eq!(again, message);
        }
    }
    let _ = ServerPayload::decode(data);
    let _ = ClientPayload::decode(data);
    let _ = names_the_channel(data);
}

struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
        self.0 >> 33
    }
}

#[test]
fn a_message_that_ends_early_is_dropped() {
    for good in from_the_server() {
        for length in 0..good.len() {
            read(&good[..length]);
        }
        let mut longer = good.clone();
        longer.extend_from_slice(&[0; 5]);
        read(&longer);
    }
    assert_eq!(ServerMessage::decode(&[]), Err(WireError::Short));
    assert_eq!(ServerPayload::decode(&[]), Err(WireError::Short));
    // Later versions may add fields at the end of a known message, and new messages.
    let all = vectors();
    for name in ["WELCOME", "RULES muted", "PLAYERS replace", "READY", "BYE"] {
        let mut longer = all["server_messages"][name].bytes("bytes");
        let known = ServerMessage::decode(&longer);
        longer.extend_from_slice(b"new");
        assert_eq!(ServerMessage::decode(&longer), known, "{name}");
    }
    assert_eq!(
        ServerMessage::decode(&[0x33, 1]),
        Err(WireError::Unknown(0x33))
    );
}

#[test]
fn made_up_bytes_never_panic_and_never_fill_memory() {
    let mut dice = Dice(7);
    let good = from_the_server();
    for round in 0..200_000 {
        let mut data = if round % 4 == 0 {
            let length = dice.roll() % 60;
            (0..length).map(|_| dice.roll() as u8).collect()
        } else {
            good[dice.roll() as usize % good.len()].clone()
        };
        for _ in 0..dice.roll() % 4 {
            if data.is_empty() {
                break;
            }
            let at = dice.roll() as usize % data.len();
            data[at] = match dice.roll() % 3 {
                0 => 0xFF,
                1 => dice.roll() as u8,
                _ => data[at] ^ 1 << (dice.roll() % 8),
            };
        }
        read(&data);
    }
    // Counts that promise far more than there is.
    for operation in 0..=3 {
        read(&[0x04, operation, 0xFF, 0xFF]);
        read(&[
            0x05, operation, 0xFF, 0xFF, 0, 1, 1, b'a', 0xFF, 0, 1, 0xFF, 0xFF,
        ]);
    }
}

#[test]
fn the_limits_of_the_protocol_hold() {
    // Audio: 64 payloads of at most one datagram each.
    let mut audio = vec![0x10];
    for _ in 0..MAX_PAYLOADS {
        audio.extend_from_slice(&[0, 1, 9]);
    }
    let ServerMessage::Audio(payloads) = ServerMessage::decode(&audio).expect("64 payloads") else {
        panic!("no audio");
    };
    assert_eq!(payloads.len(), MAX_PAYLOADS);
    audio.extend_from_slice(&[0, 1, 9]);
    assert_eq!(
        ServerMessage::decode(&audio),
        Err(WireError::Limit("payloads"))
    );
    let mut long = vec![0x10];
    long.extend_from_slice(&(MAX_PAYLOAD as u16 + 1).to_be_bytes());
    long.resize(3 + MAX_PAYLOAD + 1, 0);
    assert_eq!(
        ServerMessage::decode(&long),
        Err(WireError::Limit("payload"))
    );
    // The writer leaves out what the protocol does not allow.
    let too_much = ClientMessage::Audio(vec![vec![0; 10]; 100]).encode();
    let Ok(ClientMessage::Audio(payloads)) = ClientMessage::decode(&too_much) else {
        panic!("no audio");
    };
    assert_eq!(payloads.len(), MAX_PAYLOADS);

    // Frames, names and positions.
    let mut frame = vec![2, 0, 1, 0, 1, 0, 0, 0, 0, 32];
    frame.resize(10 + MAX_OPUS, 0);
    assert!(ServerPayload::decode(&frame).is_ok());
    frame.push(0);
    assert_eq!(
        ServerPayload::decode(&frame),
        Err(WireError::Limit("frame"))
    );
    let mut nowhere = vec![2, 0, 1, 0, 1, 0, 2, 0, 0, 32];
    for value in [f32::NAN, 1.0, 2.0] {
        nowhere.extend_from_slice(&value.to_be_bytes());
    }
    assert_eq!(
        ServerPayload::decode(&nowhere),
        Err(WireError::Limit("position"))
    );
    let named = |name: &str| {
        let mut message = vec![0x06, 0, 1, name.len() as u8];
        message.extend_from_slice(name.as_bytes());
        message.extend_from_slice(&[0, 1, 1, b'x']);
        ServerMessage::decode(&message)
    };
    assert!(named(&"\u{e4}".repeat(32)).is_ok(), "32 characters");
    assert_eq!(named(&"a".repeat(33)), Err(WireError::Limit("group name")));
    assert_eq!(named(""), Err(WireError::Limit("group name")));
    let Ok(ServerMessage::Invited { group_name, .. }) = named("a\u{202e}b\nc") else {
        panic!("no invitation");
    };
    assert_eq!(group_name, "abc", "nothing that breaks a line or turns it");
}

#[test]
fn only_the_whole_name_is_the_channel() {
    assert!(names_the_channel(b"aero:voice"));
    assert!(names_the_channel(b"OTHER|A\0aero:voice\0Another"));
    assert!(!names_the_channel(b""));
    assert!(!names_the_channel(b"aero:voices"));
    assert!(!names_the_channel(b"\0aero:voic\0e"));
}
