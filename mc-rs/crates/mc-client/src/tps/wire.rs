//! The `AERO|TPS` plugin channel's messages, byte for byte.
//!
//! Every payload is a `u8` kind followed by the kind's fields in order. `varint` and `varlong`
//! are the protocol's VarInt and VarLong; `u8` is one byte. Unknown kinds decode to `None` and
//! bytes after a known kind's fields are ignored, so a later version can append fields.

use std::fmt;

use mc_protocol::PacketBuffer;

/// The channel both sides announce with `REGISTER` and talk on.
pub const CHANNEL: &str = "AERO|TPS";
/// The standard channel that announces plugin channels (payload: names separated by NUL).
pub const REGISTER_CHANNEL: &str = "REGISTER";
/// The standard channel that takes announced plugin channels back (same payload).
pub const UNREGISTER_CHANNEL: &str = "UNREGISTER";
/// The version of the shared 60 TPS contract this client speaks.
///
/// Version 2 has version 1's messages, byte for byte; a server that speaks version 2 takes only
/// clients of version 2 or later into a group. The client never checks the server's version in
/// WELCOME: the server decides who takes part.
pub const SPEC_VERSION: i32 = 2;
/// HELLO and WELCOME flag bit 0: the 60 Hz mode is supported (and, from the client, allowed).
pub const FLAG_FAST60: i32 = 1;
/// The only sub-tick count versions 1 and 2 know. An ENTER with any other value is ignored.
pub const SUB_TICKS: i32 = 3;

const KIND_HELLO: u8 = 0x01;
const KIND_ACK: u8 = 0x02;
const KIND_SYNC: u8 = 0x03;
const KIND_WELCOME: u8 = 0x81;
const KIND_ENTER: u8 = 0x82;
const KIND_EXIT: u8 = 0x83;
const KIND_FAST_ENTITIES: u8 = 0x84;

/// The mode an ACK confirms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AckMode {
    /// Now at 20 Hz (wire value 0).
    Vanilla,
    /// Now at 60 Hz (wire value 1).
    Fast60,
}

impl AckMode {
    fn to_wire(self) -> u8 {
        match self {
            Self::Vanilla => 0,
            Self::Fast60 => 1,
        }
    }

    fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Vanilla),
            1 => Some(Self::Fast60),
            _ => None,
        }
    }
}

/// How a FAST_ENTITIES message changes the client's set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FastEntitiesOp {
    /// Replace the whole set (wire value 0).
    Replace,
    /// Add these ids (wire value 1).
    Add,
    /// Remove these ids (wire value 2).
    Remove,
}

impl FastEntitiesOp {
    fn to_wire(self) -> u8 {
        match self {
            Self::Replace => 0,
            Self::Add => 1,
            Self::Remove => 2,
        }
    }

    fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Replace),
            1 => Some(Self::Add),
            2 => Some(Self::Remove),
            _ => None,
        }
    }
}

/// A message the client sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientMessage {
    /// `0x01`: the contract version and the flags ([`FLAG_FAST60`] when the setting is on).
    Hello {
        /// The client's contract version ([`SPEC_VERSION`]).
        spec_version: i32,
        /// Bit 0: the client can and may run the 60 Hz mode. `0` opts out.
        flags: i32,
    },
    /// `0x02`: sent immediately before the first movement packet at the new rate.
    Ack {
        /// The epoch of the ENTER or EXIT this confirms.
        epoch: i32,
        /// The mode the client is in from here on.
        mode: AckMode,
    },
    /// `0x03`: movement packets sent at 60 Hz since `ACK(epoch, Fast60)`.
    Sync {
        /// The epoch of that ACK.
        epoch: i32,
        /// The count.
        moves: i64,
    },
}

/// A message the server sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerMessage {
    /// `0x81`: the reply to every HELLO.
    Welcome {
        /// The server's contract version.
        spec_version: i32,
        /// Bit 0: the server supports the 60 Hz mode.
        flags: i32,
    },
    /// `0x82`: switch to 60 Hz at the next world-tick boundary.
    Enter {
        /// The server's per-connection switch counter.
        epoch: i32,
        /// Sub-ticks per world tick; only [`SUB_TICKS`] is valid in versions 1 and 2.
        sub_ticks: i32,
    },
    /// `0x83`: switch back to 20 Hz at the next world-tick boundary.
    Exit {
        /// The server's per-connection switch counter.
        epoch: i32,
    },
    /// `0x84`: the entities the client steps and interpolates per sub-tick.
    FastEntities {
        /// What to do with `ids`.
        op: FastEntitiesOp,
        /// Network entity ids.
        ids: Vec<i32>,
    },
}

/// A payload that could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeError(String);

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "malformed {CHANNEL} payload: {}", self.0)
    }
}

impl std::error::Error for DecodeError {}

impl From<mc_protocol::ProtoError> for DecodeError {
    fn from(error: mc_protocol::ProtoError) -> Self {
        Self(error.to_string())
    }
}

impl ClientMessage {
    /// The payload bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut buf = PacketBuffer::new();
        match *self {
            Self::Hello {
                spec_version,
                flags,
            } => {
                buf.write_u8(KIND_HELLO);
                buf.write_varint(spec_version);
                buf.write_varint(flags);
            }
            Self::Ack { epoch, mode } => {
                buf.write_u8(KIND_ACK);
                buf.write_varint(epoch);
                buf.write_u8(mode.to_wire());
            }
            Self::Sync { epoch, moves } => {
                buf.write_u8(KIND_SYNC);
                buf.write_varint(epoch);
                buf.write_varlong(moves);
            }
        }
        buf.as_slice().to_vec()
    }

    /// Read a client payload. `Ok(None)` for an unknown kind or an empty payload.
    ///
    /// # Errors
    /// A known kind whose fields are cut short or out of range.
    pub fn decode(data: &[u8]) -> Result<Option<Self>, DecodeError> {
        let mut buf = PacketBuffer::from_slice(data);
        if buf.is_empty() {
            return Ok(None);
        }
        let message = match buf.read_u8()? {
            KIND_HELLO => Self::Hello {
                spec_version: buf.read_varint()?,
                flags: buf.read_varint()?,
            },
            KIND_ACK => {
                let epoch = buf.read_varint()?;
                let raw = buf.read_u8()?;
                let mode = AckMode::from_wire(raw)
                    .ok_or_else(|| DecodeError(format!("ACK mode {raw}")))?;
                Self::Ack { epoch, mode }
            }
            KIND_SYNC => Self::Sync {
                epoch: buf.read_varint()?,
                moves: buf.read_varlong()?,
            },
            _ => return Ok(None),
        };
        Ok(Some(message))
    }
}

impl ServerMessage {
    /// The payload bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut buf = PacketBuffer::new();
        match self {
            Self::Welcome {
                spec_version,
                flags,
            } => {
                buf.write_u8(KIND_WELCOME);
                buf.write_varint(*spec_version);
                buf.write_varint(*flags);
            }
            Self::Enter { epoch, sub_ticks } => {
                buf.write_u8(KIND_ENTER);
                buf.write_varint(*epoch);
                buf.write_varint(*sub_ticks);
            }
            Self::Exit { epoch } => {
                buf.write_u8(KIND_EXIT);
                buf.write_varint(*epoch);
            }
            Self::FastEntities { op, ids } => {
                buf.write_u8(KIND_FAST_ENTITIES);
                buf.write_u8(op.to_wire());
                buf.write_varint(i32::try_from(ids.len()).unwrap_or(i32::MAX));
                for id in ids {
                    buf.write_varint(*id);
                }
            }
        }
        buf.as_slice().to_vec()
    }

    /// Read a server payload. `Ok(None)` for an unknown kind or an empty payload.
    ///
    /// # Errors
    /// A known kind whose fields are cut short or out of range.
    pub fn decode(data: &[u8]) -> Result<Option<Self>, DecodeError> {
        let mut buf = PacketBuffer::from_slice(data);
        if buf.is_empty() {
            return Ok(None);
        }
        let message = match buf.read_u8()? {
            KIND_WELCOME => Self::Welcome {
                spec_version: buf.read_varint()?,
                flags: buf.read_varint()?,
            },
            KIND_ENTER => Self::Enter {
                epoch: buf.read_varint()?,
                sub_ticks: buf.read_varint()?,
            },
            KIND_EXIT => Self::Exit {
                epoch: buf.read_varint()?,
            },
            KIND_FAST_ENTITIES => {
                let raw = buf.read_u8()?;
                let op = FastEntitiesOp::from_wire(raw)
                    .ok_or_else(|| DecodeError(format!("FAST_ENTITIES op {raw}")))?;
                let count = buf.read_varint()?;
                // Every id takes at least one byte, so a count beyond the bytes left is a lie;
                // refusing it also bounds the allocation.
                let count = usize::try_from(count)
                    .ok()
                    .filter(|&count| count <= buf.remaining())
                    .ok_or_else(|| DecodeError(format!("FAST_ENTITIES count {count}")))?;
                let mut ids = Vec::with_capacity(count);
                for _ in 0..count {
                    ids.push(buf.read_varint()?);
                }
                Self::FastEntities { op, ids }
            }
            _ => return Ok(None),
        };
        Ok(Some(message))
    }
}

/// The payload of a `REGISTER` message that announces [`CHANNEL`].
#[must_use]
pub fn register_payload() -> Vec<u8> {
    CHANNEL.as_bytes().to_vec()
}

/// Whether a `REGISTER` payload (channel names, each ended or separated by a NUL) lists
/// [`CHANNEL`].
#[must_use]
pub fn lists_channel(register_payload: &[u8]) -> bool {
    register_payload
        .split(|&byte| byte == 0)
        .any(|name| name == CHANNEL.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn unhex(text: &str) -> Vec<u8> {
        text.split_whitespace()
            .map(|b| u8::from_str_radix(b, 16).unwrap())
            .collect()
    }

    /// The contract's test vectors, both ways.
    #[test]
    fn the_spec_byte_vectors_encode_and_decode() {
        let client = [
            (
                ClientMessage::Hello {
                    spec_version: 2,
                    flags: FLAG_FAST60,
                },
                "01 02 01",
            ),
            (
                ClientMessage::Hello {
                    spec_version: 2,
                    flags: 0,
                },
                "01 02 00",
            ),
            (
                ClientMessage::Ack {
                    epoch: 5,
                    mode: AckMode::Fast60,
                },
                "02 05 01",
            ),
            (
                ClientMessage::Ack {
                    epoch: 300,
                    mode: AckMode::Vanilla,
                },
                "02 ac 02 00",
            ),
            (
                ClientMessage::Sync {
                    epoch: 5,
                    moves: 300,
                },
                "03 05 ac 02",
            ),
        ];
        for (message, bytes) in client {
            assert_eq!(hex(&message.encode()), bytes, "{message:?}");
            assert_eq!(
                ClientMessage::decode(&unhex(bytes)).unwrap(),
                Some(message),
                "{bytes}"
            );
        }
        let server = [
            (
                ServerMessage::Welcome {
                    spec_version: 2,
                    flags: FLAG_FAST60,
                },
                "81 02 01",
            ),
            (
                ServerMessage::Enter {
                    epoch: 7,
                    sub_ticks: 3,
                },
                "82 07 03",
            ),
            (ServerMessage::Exit { epoch: 8 }, "83 08"),
            (
                ServerMessage::FastEntities {
                    op: FastEntitiesOp::Replace,
                    ids: vec![42, 300],
                },
                "84 00 02 2a ac 02",
            ),
            (
                ServerMessage::FastEntities {
                    op: FastEntitiesOp::Remove,
                    ids: vec![],
                },
                "84 02 00",
            ),
        ];
        for (message, bytes) in server {
            assert_eq!(hex(&message.encode()), bytes, "{message:?}");
            assert_eq!(
                ServerMessage::decode(&unhex(bytes)).unwrap(),
                Some(message),
                "{bytes}"
            );
        }
    }

    /// Only the number changed from version 1 to 2: HELLO and WELCOME of every version keep the
    /// same layout, so this client still talks to a version-1 server, and a version-2 server
    /// still reads a version-1 client's HELLO (and leaves that client out of its groups).
    #[test]
    fn every_version_has_the_same_hello_and_welcome_layout() {
        for (version, byte) in [(1, "01"), (2, "02"), (3, "03"), (300, "ac 02")] {
            let hello = ClientMessage::Hello {
                spec_version: version,
                flags: FLAG_FAST60,
            };
            let hello_bytes = format!("01 {byte} 01");
            assert_eq!(hex(&hello.encode()), hello_bytes);
            assert_eq!(
                ClientMessage::decode(&unhex(&hello_bytes)).unwrap(),
                Some(hello)
            );
            let welcome = ServerMessage::Welcome {
                spec_version: version,
                flags: FLAG_FAST60,
            };
            let welcome_bytes = format!("81 {byte} 01");
            assert_eq!(hex(&welcome.encode()), welcome_bytes);
            assert_eq!(
                ServerMessage::decode(&unhex(&welcome_bytes)).unwrap(),
                Some(welcome)
            );
        }
    }

    #[test]
    fn unknown_kinds_and_empty_payloads_are_ignored() {
        assert_eq!(ServerMessage::decode(&[]).unwrap(), None);
        assert_eq!(ServerMessage::decode(&[0x85, 1, 2, 3]).unwrap(), None);
        // A client kind is not a server message, and the other way round.
        assert_eq!(ServerMessage::decode(&unhex("01 01 01")).unwrap(), None);
        assert_eq!(ClientMessage::decode(&unhex("81 01 01")).unwrap(), None);
        assert_eq!(ClientMessage::decode(&[]).unwrap(), None);
    }

    #[test]
    fn trailing_bytes_after_known_fields_are_ignored() {
        assert_eq!(
            ServerMessage::decode(&unhex("82 07 03 ff ff 00")).unwrap(),
            Some(ServerMessage::Enter {
                epoch: 7,
                sub_ticks: 3
            })
        );
        assert_eq!(
            ServerMessage::decode(&unhex("83 08 01")).unwrap(),
            Some(ServerMessage::Exit { epoch: 8 })
        );
        assert_eq!(
            ServerMessage::decode(&unhex("81 01 01 99")).unwrap(),
            Some(ServerMessage::Welcome {
                spec_version: 1,
                flags: 1
            })
        );
    }

    #[test]
    fn short_or_out_of_range_known_kinds_are_errors() {
        for bytes in [
            "82 07",       // ENTER without sub_ticks
            "83",          // EXIT without an epoch
            "84 00 02 2a", // two ids promised, one sent
            "84 03 00",    // no such op
            "84 00 7f",    // a count beyond the bytes left
            "84 00 ff ff ff ff 0f",
            "81 ff ff ff ff ff ff", // a varint longer than five bytes
        ] {
            assert!(ServerMessage::decode(&unhex(bytes)).is_err(), "{bytes}");
        }
        assert!(
            ClientMessage::decode(&unhex("02 05 02")).is_err(),
            "ACK mode 2"
        );
    }

    #[test]
    fn register_announces_only_the_channel() {
        assert_eq!(register_payload(), b"AERO|TPS".to_vec());
        assert!(
            CHANNEL.len() <= 20,
            "a 1.8 channel name is at most 20 characters"
        );
    }

    #[test]
    fn a_server_register_lists_the_channel_among_others() {
        assert!(lists_channel(b"AERO|TPS"));
        assert!(lists_channel(b"AERO|TPS\0"));
        assert!(lists_channel(b"TEST|ONE\0AERO|TPS\0TEST|TWO"));
        assert!(!lists_channel(b""));
        assert!(!lists_channel(b"TEST|ONE\0TEST|TWO\0"));
        assert!(!lists_channel(b"AERO|TPSX\0AERO|TP"));
        assert!(!lists_channel(b"aero|tps"));
    }
}
