//! The protocol's bytes: every message of the plugin channel and every audio payload, both ways.
//!
//! All numbers are big-endian. `str8` and `str16` are a one- or two-byte length and that many
//! bytes of UTF-8; a UUID is its 16 bytes, most significant half first.
//!
//! Reading never trusts the other side: every length and count is checked before anything is read
//! or allocated, what a list may hold is bounded by the bytes that arrived, and nothing here can
//! panic. A message that is too short or breaks a limit is an error, and the caller drops it.
//! Bytes after a known message are ignored, so later versions can add fields. A type this version
//! does not know is [`WireError::Unknown`], which the caller ignores without a word.
//!
//! The client writes [`ClientMessage`] and [`ClientPayload`] and reads [`ServerMessage`] and
//! [`ServerPayload`]. The other two directions exist for the tests' server, and so that both
//! halves are checked against the same example bytes (`tests/vectors.json`).

use uuid::Uuid;

/// The plugin channel.
pub const CHANNEL: &str = "aero:voice";
/// The channel on which a server announces its channels, and a client answers.
pub const REGISTER: &str = "REGISTER";
/// The channel on which a server takes an announcement back.
pub const UNREGISTER: &str = "UNREGISTER";
/// The only protocol this version speaks.
pub const PROTOCOL: u8 = 1;

/// The most bytes one Opus packet may ever have, whatever the rules say.
pub const MAX_OPUS: usize = 1000;
/// The most payloads one AUDIO message may hold.
pub const MAX_PAYLOADS: usize = 64;
/// The longest payload: a datagram's 1200 bytes less its header and tag.
pub const MAX_PAYLOAD: usize = 1200 - 14 - 16;
/// The most bytes of a player's name.
pub const MAX_PLAYER_NAME: usize = 40;
/// The most characters of a group's name.
pub const MAX_GROUP_NAME: usize = 32;
/// The most bytes of a password.
pub const MAX_PASSWORD: usize = 64;
/// The most bytes of a notice or another text for the player.
pub const MAX_TEXT: usize = 1000;
/// The most members of one group.
pub const MAX_MEMBERS: usize = 1000;

/// Why a message was dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WireError {
    /// The message ends inside a field.
    #[error("message too short")]
    Short,
    /// A field breaks one of the protocol's limits.
    #[error("{0} out of range")]
    Limit(&'static str),
    /// A type this version does not know. To be ignored, not an error of the server.
    #[error("unknown type {0:#04x}")]
    Unknown(u8),
}

/// Reads big-endian numbers and strings, never past the end.
#[derive(Debug, Clone)]
struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Reader { rest: data }
    }

    fn bytes(&mut self, count: usize) -> Result<&'a [u8], WireError> {
        if count > self.rest.len() {
            return Err(WireError::Short);
        }
        let (taken, rest) = self.rest.split_at(count);
        self.rest = rest;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], WireError> {
        let mut out = [0; N];
        out.copy_from_slice(self.bytes(N)?);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, WireError> {
        Ok(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> Result<u16, WireError> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    fn u32(&mut self) -> Result<u32, WireError> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    fn i32(&mut self) -> Result<i32, WireError> {
        Ok(i32::from_be_bytes(self.array()?))
    }

    fn f32(&mut self) -> Result<f32, WireError> {
        Ok(f32::from_be_bytes(self.array()?))
    }

    fn uuid(&mut self) -> Result<Uuid, WireError> {
        Ok(Uuid::from_bytes(self.array()?))
    }

    /// Text of `length` bytes, at most `most`. Broken UTF-8 becomes replacement characters, and
    /// invisible characters are left out: they could break a line or hide what a name is.
    fn text(
        &mut self,
        length: usize,
        most: usize,
        what: &'static str,
    ) -> Result<String, WireError> {
        if length > most {
            return Err(WireError::Limit(what));
        }
        let text = String::from_utf8_lossy(self.bytes(length)?);
        if text.chars().any(is_invisible) {
            return Ok(text.chars().filter(|c| !is_invisible(*c)).collect());
        }
        Ok(text.into_owned())
    }

    fn str8(&mut self, most: usize, what: &'static str) -> Result<String, WireError> {
        let length = usize::from(self.u8()?);
        self.text(length, most, what)
    }

    fn str16(&mut self, most: usize, what: &'static str) -> Result<String, WireError> {
        let length = usize::from(self.u16()?);
        self.text(length, most, what)
    }

    fn player_name(&mut self) -> Result<String, WireError> {
        let name = self.str8(MAX_PLAYER_NAME, "player name")?;
        if name.is_empty() {
            return Err(WireError::Limit("player name"));
        }
        Ok(name)
    }

    fn group_name(&mut self) -> Result<String, WireError> {
        let name = self.str8(255, "group name")?;
        if name.is_empty() || name.chars().count() > MAX_GROUP_NAME {
            return Err(WireError::Limit("group name"));
        }
        Ok(name)
    }

    /// A voice id or group id that must name somebody.
    fn id(&mut self, what: &'static str) -> Result<u16, WireError> {
        match self.u16()? {
            0 => Err(WireError::Limit(what)),
            id => Ok(id),
        }
    }

    /// Whether `count` entries of at least `least` bytes can still follow: checked before a list
    /// is made, so a made-up count never allocates.
    fn list(&self, count: u16, least: usize) -> Result<usize, WireError> {
        let count = usize::from(count);
        if count * least > self.rest.len() {
            return Err(WireError::Short);
        }
        Ok(count)
    }
}

fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

/// `text` cut to `most` bytes at a character's edge, behind a one-byte length.
fn put_str8(out: &mut Vec<u8>, text: &str, most: usize) {
    let text = cut(text, most.min(255));
    out.push(text.len() as u8);
    out.extend_from_slice(text.as_bytes());
}

/// `text` cut to [`MAX_TEXT`] bytes at a character's edge, behind a two-byte length.
fn put_str16(out: &mut Vec<u8>, text: &str) {
    let text = cut(text, MAX_TEXT);
    put_u16(out, text.len() as u16);
    out.extend_from_slice(text.as_bytes());
}

/// Characters that have no place in a name or a notice: control characters, and those that only
/// format the text around them (zero width, direction marks, tags).
pub(crate) fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{ad}'
                | '\u{61c}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e007f}'
        )
}

/// The longest start of `text` within `most` bytes that ends between two characters.
fn cut(text: &str, most: usize) -> &str {
    if text.len() <= most {
        return text;
    }
    let mut end = most;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// What the client tells the server about itself (`state`), and the server about a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct State(pub u8);

impl State {
    /// The player muted their microphone.
    pub const MUTED: u8 = 1;
    /// The player hears nobody and gets no audio.
    pub const DEAFENED: u8 = 1 << 1;
    /// Only from the server: muted by the server.
    pub const SERVER_MUTED: u8 = 1 << 2;
    /// Only from the client: a PONG came over UDP in the last ten seconds.
    pub const UDP: u8 = 1 << 3;

    /// Whether every bit of `bits` is set.
    #[must_use]
    pub fn has(self, bits: u8) -> bool {
        self.0 & bits == bits
    }
}

/// The options of a group its maker chooses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct GroupOptions {
    /// Listed for everyone; joining needs no invitation.
    pub open: bool,
    /// Has a password (sent beside the options, then not empty).
    pub password: bool,
    /// Members neither hear nor are heard by outsiders nearby. Only where the rules allow it.
    pub closed_circle: bool,
}

impl GroupOptions {
    fn bits(self) -> u8 {
        u8::from(self.open) | u8::from(self.password) << 1 | u8::from(self.closed_circle) << 2
    }

    fn from_bits(bits: u8) -> Self {
        GroupOptions {
            open: bits & 1 != 0,
            password: bits & 2 != 0,
            closed_circle: bits & 4 != 0,
        }
    }
}

/// What a GROUP_EDIT changes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GroupChange {
    /// The new name.
    pub name: Option<String>,
    /// The new options and password (empty: none).
    pub options: Option<(GroupOptions, String)>,
    /// The new owner's voice id.
    pub owner: Option<u16>,
}

/// A message from the client on the plugin channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientMessage {
    /// Asks to take part.
    Hello {
        /// The lowest protocol the client speaks.
        lowest: u8,
        /// The highest protocol the client speaks.
        highest: u8,
        /// The client's state.
        state: State,
        /// Bit 0: the client will try UDP.
        capabilities: u16,
    },
    /// The client's state changed.
    State(State),
    /// Makes a group.
    GroupCreate {
        /// The client's number for the request, repeated in the answer.
        request: u16,
        /// The group's name.
        name: String,
        /// The group's options.
        options: GroupOptions,
        /// The password, empty without one.
        password: String,
    },
    /// Joins a group.
    GroupJoin {
        /// The client's number for the request.
        request: u16,
        /// The group.
        group: u16,
        /// The password, empty without one.
        password: String,
    },
    /// Leaves a group.
    GroupLeave {
        /// The client's number for the request.
        request: u16,
        /// The group.
        group: u16,
    },
    /// Invites a player into a group.
    GroupInvite {
        /// The client's number for the request.
        request: u16,
        /// The group.
        group: u16,
        /// The player's voice id.
        player: u16,
    },
    /// Accepts or declines an invitation.
    GroupAnswer {
        /// The client's number for the request.
        request: u16,
        /// The group.
        group: u16,
        /// Accept, or decline.
        accept: bool,
    },
    /// Puts a player out of a group.
    GroupKick {
        /// The client's number for the request.
        request: u16,
        /// The group.
        group: u16,
        /// The player's voice id.
        player: u16,
    },
    /// Changes a group.
    GroupEdit {
        /// The client's number for the request.
        request: u16,
        /// The group.
        group: u16,
        /// What changes.
        change: GroupChange,
    },
    /// Leaves the voice chat.
    Bye,
    /// Audio payloads over the game connection ([`ClientPayload`]s, already written).
    Audio(Vec<Vec<u8>>),
}

impl ClientMessage {
    /// The message's bytes. Names, passwords and texts are cut to what the protocol allows.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(32);
        match self {
            ClientMessage::Hello {
                lowest,
                highest,
                state,
                capabilities,
            } => {
                out.extend_from_slice(&[0x01, *lowest, *highest, state.0]);
                put_u16(&mut out, *capabilities);
            }
            ClientMessage::State(state) => out.extend_from_slice(&[0x02, state.0]),
            ClientMessage::GroupCreate {
                request,
                name,
                options,
                password,
            } => {
                out.push(0x03);
                put_u16(&mut out, *request);
                put_str8(&mut out, name, 255);
                out.push(options.bits());
                put_str8(&mut out, password, MAX_PASSWORD);
            }
            ClientMessage::GroupJoin {
                request,
                group,
                password,
            } => {
                out.push(0x04);
                put_u16(&mut out, *request);
                put_u16(&mut out, *group);
                put_str8(&mut out, password, MAX_PASSWORD);
            }
            ClientMessage::GroupLeave { request, group } => {
                out.push(0x05);
                put_u16(&mut out, *request);
                put_u16(&mut out, *group);
            }
            ClientMessage::GroupInvite {
                request,
                group,
                player,
            } => {
                out.push(0x06);
                put_u16(&mut out, *request);
                put_u16(&mut out, *group);
                put_u16(&mut out, *player);
            }
            ClientMessage::GroupAnswer {
                request,
                group,
                accept,
            } => {
                out.push(0x07);
                put_u16(&mut out, *request);
                put_u16(&mut out, *group);
                out.push(u8::from(*accept));
            }
            ClientMessage::GroupKick {
                request,
                group,
                player,
            } => {
                out.push(0x08);
                put_u16(&mut out, *request);
                put_u16(&mut out, *group);
                put_u16(&mut out, *player);
            }
            ClientMessage::GroupEdit {
                request,
                group,
                change,
            } => {
                out.push(0x09);
                put_u16(&mut out, *request);
                put_u16(&mut out, *group);
                out.push(
                    u8::from(change.name.is_some())
                        | u8::from(change.options.is_some()) << 1
                        | u8::from(change.owner.is_some()) << 2,
                );
                if let Some(name) = &change.name {
                    put_str8(&mut out, name, 255);
                }
                if let Some((options, password)) = &change.options {
                    out.push(options.bits());
                    put_str8(&mut out, password, MAX_PASSWORD);
                }
                if let Some(owner) = change.owner {
                    put_u16(&mut out, owner);
                }
            }
            ClientMessage::Bye => out.push(0x0A),
            ClientMessage::Audio(payloads) => put_audio(&mut out, payloads),
        }
        out
    }

    /// Reads a client's message (the tests' server).
    pub fn decode(data: &[u8]) -> Result<ClientMessage, WireError> {
        let mut r = Reader::new(data);
        Ok(match r.u8()? {
            0x01 => ClientMessage::Hello {
                lowest: r.u8()?,
                highest: r.u8()?,
                state: State(r.u8()?),
                capabilities: r.u16()?,
            },
            0x02 => ClientMessage::State(State(r.u8()?)),
            0x03 => ClientMessage::GroupCreate {
                request: r.u16()?,
                name: r.group_name()?,
                options: GroupOptions::from_bits(r.u8()?),
                password: r.str8(MAX_PASSWORD, "password")?,
            },
            0x04 => ClientMessage::GroupJoin {
                request: r.u16()?,
                group: r.u16()?,
                password: r.str8(MAX_PASSWORD, "password")?,
            },
            0x05 => ClientMessage::GroupLeave {
                request: r.u16()?,
                group: r.u16()?,
            },
            0x06 => ClientMessage::GroupInvite {
                request: r.u16()?,
                group: r.u16()?,
                player: r.u16()?,
            },
            0x07 => ClientMessage::GroupAnswer {
                request: r.u16()?,
                group: r.u16()?,
                accept: r.u8()? == 1,
            },
            0x08 => ClientMessage::GroupKick {
                request: r.u16()?,
                group: r.u16()?,
                player: r.u16()?,
            },
            0x09 => {
                let request = r.u16()?;
                let group = r.u16()?;
                let what = r.u8()?;
                let mut change = GroupChange::default();
                if what & 1 != 0 {
                    change.name = Some(r.group_name()?);
                }
                if what & 2 != 0 {
                    let options = GroupOptions::from_bits(r.u8()?);
                    change.options = Some((options, r.str8(MAX_PASSWORD, "password")?));
                }
                if what & 4 != 0 {
                    change.owner = Some(r.u16()?);
                }
                ClientMessage::GroupEdit {
                    request,
                    group,
                    change,
                }
            }
            0x0A => ClientMessage::Bye,
            0x10 => ClientMessage::Audio(audio_payloads(&mut r)?),
            other => return Err(WireError::Unknown(other)),
        })
    }
}

/// AUDIO: the type, then every payload behind its length. What does not fit the protocol (more
/// than [`MAX_PAYLOADS`], a payload over [`MAX_PAYLOAD`]) is left out.
fn put_audio(out: &mut Vec<u8>, payloads: &[Vec<u8>]) {
    out.push(0x10);
    for payload in payloads
        .iter()
        .filter(|payload| payload.len() <= MAX_PAYLOAD)
        .take(MAX_PAYLOADS)
    {
        put_u16(out, payload.len() as u16);
        out.extend_from_slice(payload);
    }
}

fn audio_payloads(r: &mut Reader<'_>) -> Result<Vec<Vec<u8>>, WireError> {
    let mut payloads = Vec::new();
    while !r.rest.is_empty() {
        if payloads.len() == MAX_PAYLOADS {
            return Err(WireError::Limit("payloads"));
        }
        let length = usize::from(r.u16()?);
        if length > MAX_PAYLOAD {
            return Err(WireError::Limit("payload"));
        }
        payloads.push(r.bytes(length)?.to_vec());
    }
    Ok(payloads)
}

/// How a nearby voice gets quieter with distance ([`crate::loudness::distance_gain`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Falloff {
    /// Full close by, then quickly quieter, as sound in the open.
    #[default]
    Natural,
    /// Evenly quieter up to the edge of the range.
    Linear,
}

/// What the server lets this player do, and how far their voice carries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Rules {
    /// The flags as sent; the methods name them.
    pub flags: u16,
    /// How far the player's voice carries, in blocks.
    pub range: u8,
    /// How far a whisper carries, in blocks.
    pub whisper_range: u8,
    /// How voices get quieter with distance.
    pub falloff: Falloff,
    /// The highest bitrate, in kbit/s.
    pub kbps: u16,
    /// The most bytes of one Opus packet.
    pub frame_bytes: u16,
    /// Why the player may not speak, while they may not (empty: no reason given).
    pub notice: String,
}

impl Rules {
    /// The player may speak.
    pub const MAY_SPEAK: u16 = 1;
    /// Nearby voice is on.
    pub const NEARBY: u16 = 1 << 1;
    /// Whispering is on.
    pub const WHISPER: u16 = 1 << 2;
    /// Groups are on.
    pub const GROUPS: u16 = 1 << 3;
    /// The player may make groups.
    pub const MAY_CREATE: u16 = 1 << 4;
    /// The player may make closed circles.
    pub const MAY_CREATE_CLOSED: u16 = 1 << 5;

    fn has(&self, flag: u16) -> bool {
        self.flags & flag != 0
    }

    /// The player may speak. While not, [`Rules::notice`] says why.
    #[must_use]
    pub fn may_speak(&self) -> bool {
        self.has(Rules::MAY_SPEAK)
    }

    /// Players nearby hear each other.
    #[must_use]
    pub fn nearby(&self) -> bool {
        self.has(Rules::NEARBY)
    }

    /// The player may whisper.
    #[must_use]
    pub fn whisper(&self) -> bool {
        self.has(Rules::WHISPER)
    }

    /// Groups are on.
    #[must_use]
    pub fn groups(&self) -> bool {
        self.has(Rules::GROUPS)
    }

    /// The player may make groups.
    #[must_use]
    pub fn may_create_groups(&self) -> bool {
        self.has(Rules::GROUPS) && self.has(Rules::MAY_CREATE)
    }

    /// The player may make closed circles.
    #[must_use]
    pub fn may_create_closed_circles(&self) -> bool {
        self.may_create_groups() && self.has(Rules::MAY_CREATE_CLOSED)
    }

    fn write(&self, out: &mut Vec<u8>) {
        put_u16(out, self.flags);
        out.extend_from_slice(&[
            self.range,
            self.whisper_range,
            match self.falloff {
                Falloff::Natural => 0,
                Falloff::Linear => 1,
            },
        ]);
        put_u16(out, self.kbps);
        put_u16(out, self.frame_bytes);
        put_str16(out, &self.notice);
    }

    fn read(r: &mut Reader<'_>) -> Result<Rules, WireError> {
        Ok(Rules {
            flags: r.u16()?,
            range: r.u8()?.max(1),
            whisper_range: r.u8()?.max(1),
            falloff: match r.u8()? {
                1 => Falloff::Linear,
                _ => Falloff::Natural,
            },
            kbps: r.u16()?,
            frame_bytes: r.u16()?.clamp(40, MAX_OPUS as u16),
            notice: r.str16(MAX_TEXT, "notice")?,
        })
    }
}

/// The start of a session.
#[derive(Clone, PartialEq, Eq)]
pub struct Welcome {
    /// The protocol both sides speak from now on.
    pub protocol: u8,
    /// The session's number, in front of every datagram.
    pub session: u32,
    /// The key of what the client sends.
    pub key_up: [u8; 16],
    /// The key of what the server sends.
    pub key_down: [u8; 16],
    /// The UDP port, 0 without UDP.
    pub udp_port: u16,
    /// The UDP host; empty: the address the game is connected to.
    pub udp_host: String,
    /// Bit 0: audio over the game connection is allowed.
    pub transport: u8,
    /// The player's own voice id.
    pub own_id: u16,
    /// What the player may do.
    pub rules: Rules,
}

impl Welcome {
    /// Audio may go over the game connection.
    #[must_use]
    pub fn game_connection_allowed(&self) -> bool {
        self.transport & 1 != 0
    }
}

impl std::fmt::Debug for Welcome {
    /// Without the keys: they must never reach a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Welcome")
            .field("protocol", &self.protocol)
            .field("udp_port", &self.udp_port)
            .field("own_id", &self.own_id)
            .field("transport", &self.transport)
            .field("rules", &self.rules)
            .finish_non_exhaustive()
    }
}

/// Why the server refused the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusedReason {
    /// The two sides share no protocol version.
    Protocol,
    /// The player may not use the voice chat.
    NotPermitted,
    /// The voice chat is full.
    Full,
    /// The voice chat is switched off.
    SwitchedOff,
    /// A reason this version does not know.
    Other(u8),
}

impl RefusedReason {
    fn from_byte(byte: u8) -> Self {
        match byte {
            1 => RefusedReason::Protocol,
            2 => RefusedReason::NotPermitted,
            3 => RefusedReason::Full,
            4 => RefusedReason::SwitchedOff,
            other => RefusedReason::Other(other),
        }
    }

    fn byte(self) -> u8 {
        match self {
            RefusedReason::Protocol => 1,
            RefusedReason::NotPermitted => 2,
            RefusedReason::Full => 3,
            RefusedReason::SwitchedOff => 4,
            RefusedReason::Other(other) => other,
        }
    }
}

/// Why the server ended the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByeReason {
    /// No reason given.
    None,
    /// The plugin stopped (the server restarts it, or stops).
    Stopped,
    /// The player was put out of the voice chat.
    Removed,
    /// A reason this version does not know.
    Other(u8),
}

impl ByeReason {
    fn from_byte(byte: u8) -> Self {
        match byte {
            0 => ByeReason::None,
            1 => ByeReason::Stopped,
            2 => ByeReason::Removed,
            other => ByeReason::Other(other),
        }
    }

    fn byte(self) -> u8 {
        match self {
            ByeReason::None => 0,
            ByeReason::Stopped => 1,
            ByeReason::Removed => 2,
            ByeReason::Other(other) => other,
        }
    }
}

/// The answer to a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultCode {
    /// Done.
    Done,
    /// The player may not do that.
    NotAllowed,
    /// There is no such group.
    NoSuchGroup,
    /// Wrong password.
    WrongPassword,
    /// The group is full.
    Full,
    /// The name is not possible.
    BadName,
    /// The player already is in a group.
    AlreadyInGroup,
    /// There is no such player.
    NoSuchPlayer,
    /// Too many requests.
    TooManyRequests,
    /// Something else.
    Other(u8),
    /// The session ended, or no answer came. Never sent by a server.
    NoAnswer,
}

impl ResultCode {
    fn from_byte(byte: u8) -> Self {
        match byte {
            0 => ResultCode::Done,
            1 => ResultCode::NotAllowed,
            2 => ResultCode::NoSuchGroup,
            3 => ResultCode::WrongPassword,
            4 => ResultCode::Full,
            5 => ResultCode::BadName,
            6 => ResultCode::AlreadyInGroup,
            7 => ResultCode::NoSuchPlayer,
            8 => ResultCode::TooManyRequests,
            other => ResultCode::Other(other),
        }
    }

    fn byte(self) -> u8 {
        match self {
            ResultCode::Done => 0,
            ResultCode::NotAllowed => 1,
            ResultCode::NoSuchGroup => 2,
            ResultCode::WrongPassword => 3,
            ResultCode::Full => 4,
            ResultCode::BadName => 5,
            ResultCode::AlreadyInGroup => 6,
            ResultCode::NoSuchPlayer => 7,
            ResultCode::TooManyRequests => 8,
            ResultCode::Other(other) => other,
            ResultCode::NoAnswer => 255,
        }
    }
}

/// A player in the voice chat, as the server lists them for this player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Player {
    /// The voice id: this session's number for the player.
    pub id: u16,
    /// The player's account id.
    pub uuid: Uuid,
    /// The player's entity in the world.
    pub entity: i32,
    /// The player's name.
    pub name: String,
    /// Muted, deafened, muted by the server.
    pub state: State,
}

/// A group, as the server lists it for this player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// The group's number.
    pub id: u16,
    /// Its name.
    pub name: String,
    /// The flags as sent; the methods name them.
    pub flags: u8,
    /// The owner's voice id, 0 for none.
    pub owner: u16,
    /// How many members it has.
    pub count: u16,
    /// The members' voice ids; empty unless the player is a member.
    pub members: Vec<u16>,
}

impl Group {
    /// Made by the server.
    pub const BY_SERVER: u8 = 1;
    /// Open for everyone.
    pub const OPEN: u8 = 1 << 1;
    /// Has a password.
    pub const PASSWORD: u8 = 1 << 2;
    /// The player is a member.
    pub const MEMBER: u8 = 1 << 3;
    /// The player may leave.
    pub const MAY_LEAVE: u8 = 1 << 4;
    /// A closed circle.
    pub const CLOSED_CIRCLE: u8 = 1 << 5;
    /// The player may talk in it.
    pub const MAY_TALK: u8 = 1 << 6;

    fn has(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }

    /// Made by the server, not by a player.
    #[must_use]
    pub fn by_server(&self) -> bool {
        self.has(Group::BY_SERVER)
    }

    /// Open: listed for everyone, joining needs no invitation.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.has(Group::OPEN)
    }

    /// Joining needs a password.
    #[must_use]
    pub fn has_password(&self) -> bool {
        self.has(Group::PASSWORD)
    }

    /// The player is a member.
    #[must_use]
    pub fn is_member(&self) -> bool {
        self.has(Group::MEMBER)
    }

    /// The player may leave.
    #[must_use]
    pub fn may_leave(&self) -> bool {
        self.has(Group::MAY_LEAVE)
    }

    /// Members neither hear nor are heard by outsiders nearby.
    #[must_use]
    pub fn is_closed_circle(&self) -> bool {
        self.has(Group::CLOSED_CIRCLE)
    }

    /// The player may talk in it (a member who may not only listens).
    #[must_use]
    pub fn may_talk(&self) -> bool {
        self.has(Group::MEMBER) && self.has(Group::MAY_TALK)
    }
}

/// A change to a list: all of it, some entries added or changed, or some removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListChange<T> {
    /// The list is exactly these.
    Replace(Vec<T>),
    /// These are new or changed.
    Update(Vec<T>),
    /// These, by id, are gone.
    Remove(Vec<u16>),
}

/// A message from the server on the plugin channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerMessage {
    /// The session begins.
    Welcome(Box<Welcome>),
    /// What the player may do changed.
    Rules(Rules),
    /// The client may not take part.
    Refused {
        /// Why.
        reason: RefusedReason,
        /// In the server's words; may be empty.
        text: String,
    },
    /// The players in the voice chat.
    Players(ListChange<Player>),
    /// The groups.
    Groups(ListChange<Group>),
    /// Somebody invites the player into a group.
    Invited {
        /// The group.
        group: u16,
        /// Its name.
        group_name: String,
        /// The inviter's voice id.
        inviter: u16,
        /// Their name.
        inviter_name: String,
    },
    /// The answer to a request.
    Result {
        /// The client's number for the request.
        request: u16,
        /// How it went.
        code: ResultCode,
        /// In the server's words; empty: the client uses its own.
        text: String,
    },
    /// The session ends.
    Bye {
        /// Why.
        reason: ByeReason,
        /// In the server's words; may be empty.
        text: String,
    },
    /// The plugin started while the player was online: a HELLO is welcome.
    Ready,
    /// Audio payloads over the game connection ([`ServerPayload`]s, not read yet).
    Audio(Vec<Vec<u8>>),
}

impl ServerMessage {
    /// Reads one message.
    pub fn decode(data: &[u8]) -> Result<ServerMessage, WireError> {
        let mut r = Reader::new(data);
        Ok(match r.u8()? {
            0x01 => ServerMessage::Welcome(Box::new(Welcome {
                protocol: r.u8()?,
                session: r.u32()?,
                key_up: r.array()?,
                key_down: r.array()?,
                udp_port: r.u16()?,
                udp_host: r.str8(255, "UDP host")?,
                transport: r.u8()?,
                own_id: r.id("own voice id")?,
                rules: Rules::read(&mut r)?,
            })),
            0x02 => ServerMessage::Rules(Rules::read(&mut r)?),
            0x03 => ServerMessage::Refused {
                reason: RefusedReason::from_byte(r.u8()?),
                text: r.str16(MAX_TEXT, "text")?,
            },
            0x04 => ServerMessage::Players(list(&mut r, 24, |r| {
                Ok(Player {
                    id: r.id("voice id")?,
                    uuid: r.uuid()?,
                    entity: r.i32()?,
                    name: r.player_name()?,
                    state: State(r.u8()?),
                })
            })?),
            0x05 => ServerMessage::Groups(list(&mut r, 8, |r| {
                let id = r.id("group")?;
                let name = r.group_name()?;
                let flags = r.u8()?;
                let owner = r.u16()?;
                let count = r.u16()?;
                if usize::from(count) > MAX_MEMBERS {
                    return Err(WireError::Limit("members"));
                }
                let mut members = Vec::new();
                if flags & Group::MEMBER != 0 {
                    members.reserve_exact(r.list(count, 2)?);
                    for _ in 0..count {
                        members.push(r.u16()?);
                    }
                }
                Ok(Group {
                    id,
                    name,
                    flags,
                    owner,
                    count,
                    members,
                })
            })?),
            0x06 => ServerMessage::Invited {
                group: r.id("group")?,
                group_name: r.group_name()?,
                inviter: r.u16()?,
                inviter_name: r.player_name()?,
            },
            0x07 => ServerMessage::Result {
                request: r.u16()?,
                code: ResultCode::from_byte(r.u8()?),
                text: r.str16(MAX_TEXT, "text")?,
            },
            0x08 => ServerMessage::Bye {
                reason: ByeReason::from_byte(r.u8()?),
                text: r.str16(MAX_TEXT, "text")?,
            },
            0x09 => ServerMessage::Ready,
            0x10 => ServerMessage::Audio(audio_payloads(&mut r)?),
            other => return Err(WireError::Unknown(other)),
        })
    }

    /// The message's bytes (the tests' server).
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64);
        match self {
            ServerMessage::Welcome(welcome) => {
                out.extend_from_slice(&[0x01, welcome.protocol]);
                put_u32(&mut out, welcome.session);
                out.extend_from_slice(&welcome.key_up);
                out.extend_from_slice(&welcome.key_down);
                put_u16(&mut out, welcome.udp_port);
                put_str8(&mut out, &welcome.udp_host, 255);
                out.push(welcome.transport);
                put_u16(&mut out, welcome.own_id);
                welcome.rules.write(&mut out);
            }
            ServerMessage::Rules(rules) => {
                out.push(0x02);
                rules.write(&mut out);
            }
            ServerMessage::Refused { reason, text } => {
                out.extend_from_slice(&[0x03, reason.byte()]);
                put_str16(&mut out, text);
            }
            ServerMessage::Players(change) => {
                put_list(&mut out, 0x04, change, |out, player| {
                    put_u16(out, player.id);
                    out.extend_from_slice(player.uuid.as_bytes());
                    out.extend_from_slice(&player.entity.to_be_bytes());
                    put_str8(out, &player.name, MAX_PLAYER_NAME);
                    out.push(player.state.0);
                });
            }
            ServerMessage::Groups(change) => {
                put_list(&mut out, 0x05, change, |out, group| {
                    put_u16(out, group.id);
                    put_str8(out, &group.name, 255);
                    out.push(group.flags);
                    put_u16(out, group.owner);
                    put_u16(out, group.count);
                    if group.is_member() {
                        for member in &group.members {
                            put_u16(out, *member);
                        }
                    }
                });
            }
            ServerMessage::Invited {
                group,
                group_name,
                inviter,
                inviter_name,
            } => {
                out.push(0x06);
                put_u16(&mut out, *group);
                put_str8(&mut out, group_name, 255);
                put_u16(&mut out, *inviter);
                put_str8(&mut out, inviter_name, MAX_PLAYER_NAME);
            }
            ServerMessage::Result {
                request,
                code,
                text,
            } => {
                out.push(0x07);
                put_u16(&mut out, *request);
                out.push(code.byte());
                put_str16(&mut out, text);
            }
            ServerMessage::Bye { reason, text } => {
                out.extend_from_slice(&[0x08, reason.byte()]);
                put_str16(&mut out, text);
            }
            ServerMessage::Ready => out.push(0x09),
            ServerMessage::Audio(payloads) => put_audio(&mut out, payloads),
        }
        out
    }
}

/// A PLAYERS or GROUPS list: an operation, a count and the entries, each at least `least` bytes.
fn list<T>(
    r: &mut Reader<'_>,
    least: usize,
    mut entry: impl FnMut(&mut Reader<'_>) -> Result<T, WireError>,
) -> Result<ListChange<T>, WireError> {
    let operation = r.u8()?;
    let count = r.u16()?;
    if operation == 2 {
        let count = r.list(count, 2)?;
        let mut ids = Vec::with_capacity(count);
        for _ in 0..count {
            ids.push(r.u16()?);
        }
        return Ok(ListChange::Remove(ids));
    }
    if operation > 2 {
        return Err(WireError::Limit("list operation"));
    }
    let count = r.list(count, least)?;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        entries.push(entry(r)?);
    }
    Ok(if operation == 0 {
        ListChange::Replace(entries)
    } else {
        ListChange::Update(entries)
    })
}

fn put_list<T>(
    out: &mut Vec<u8>,
    kind: u8,
    change: &ListChange<T>,
    entry: impl Fn(&mut Vec<u8>, &T),
) {
    out.push(kind);
    match change {
        ListChange::Replace(entries) | ListChange::Update(entries) => {
            out.push(u8::from(matches!(change, ListChange::Update(_))));
            put_u16(out, entries.len() as u16);
            for item in entries {
                entry(out, item);
            }
        }
        ListChange::Remove(ids) => {
            out.push(2);
            put_u16(out, ids.len() as u16);
            for id in ids {
                put_u16(out, *id);
            }
        }
    }
}

/// Where a frame of the player's voice goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Target {
    /// To the players nearby.
    pub nearby: bool,
    /// To this group.
    pub group: Option<u16>,
    /// Nearby only as far as a whisper carries.
    pub whisper: bool,
}

impl Target {
    /// Whether nobody at all would get the frame.
    #[must_use]
    pub fn is_empty(self) -> bool {
        !self.nearby && self.group.is_none()
    }
}

/// An audio payload from the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientPayload<'a> {
    /// Asks for a PONG with the same id.
    Ping(u32),
    /// 20 ms of the player's voice.
    Frame {
        /// Grows by one with every frame, and simply continues at the next talk.
        sequence: u16,
        /// Who gets it.
        target: Target,
        /// The last frame of this talk; its Opus packet may be empty.
        last: bool,
        /// The Opus packet.
        opus: &'a [u8],
    },
}

impl<'a> ClientPayload<'a> {
    /// Appends the payload's bytes to `out`.
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            ClientPayload::Ping(id) => {
                out.push(0x01);
                put_u32(out, *id);
            }
            ClientPayload::Frame {
                sequence,
                target,
                last,
                opus,
            } => {
                out.push(0x02);
                put_u16(out, *sequence);
                out.push(
                    u8::from(target.nearby)
                        | u8::from(target.group.is_some()) << 1
                        | u8::from(target.whisper) << 2
                        | u8::from(*last) << 7,
                );
                put_u16(out, target.group.unwrap_or(0));
                out.extend_from_slice(opus);
            }
        }
    }

    /// Reads a client's payload (the tests' server).
    pub fn decode(data: &'a [u8]) -> Result<ClientPayload<'a>, WireError> {
        let mut r = Reader::new(data);
        Ok(match r.u8()? {
            0x01 => ClientPayload::Ping(r.u32()?),
            0x02 => {
                let sequence = r.u16()?;
                let bits = r.u8()?;
                let group = r.u16()?;
                if r.rest.len() > MAX_OPUS {
                    return Err(WireError::Limit("frame"));
                }
                ClientPayload::Frame {
                    sequence,
                    target: Target {
                        nearby: bits & 1 != 0,
                        group: (bits & 2 != 0).then_some(group),
                        whisper: bits & 4 != 0,
                    },
                    last: bits & 0x80 != 0,
                    opus: r.rest,
                }
            }
            other => return Err(WireError::Unknown(other)),
        })
    }
}

/// Why a player hears a voice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The speaker is nearby.
    Nearby,
    /// Both are in a group.
    Group,
    /// An announcement: heard at full volume wherever the listener is, or, with a position, like a
    /// nearby voice from that place.
    Announcement,
}

/// 20 ms of somebody's voice.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ServerFrame<'a> {
    /// The speaker's voice id; 0 for sound a plugin plays.
    pub speaker: u16,
    /// Grows by one with every frame of the speaker, and simply continues at the next talk.
    pub sequence: u16,
    /// Why the player hears it.
    pub kind: Kind,
    /// The speaker whispers.
    pub whisper: bool,
    /// The last frame of this talk; its Opus packet may be empty.
    pub last: bool,
    /// The group, 0 unless `kind` is [`Kind::Group`].
    pub group: u16,
    /// How far the voice carries, in blocks; 0 where distance does not matter.
    pub range: u8,
    /// Where the voice comes from, when the listener probably has no entity for the speaker.
    pub position: Option<[f32; 3]>,
    /// The Opus packet.
    pub opus: &'a [u8],
}

/// An audio payload from the server.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ServerPayload<'a> {
    /// The answer to a PING.
    Pong(u32),
    /// Somebody's voice.
    Frame(ServerFrame<'a>),
}

impl<'a> ServerPayload<'a> {
    /// Reads one payload.
    pub fn decode(data: &'a [u8]) -> Result<ServerPayload<'a>, WireError> {
        let mut r = Reader::new(data);
        Ok(match r.u8()? {
            0x01 => ServerPayload::Pong(r.u32()?),
            0x02 => {
                let speaker = r.u16()?;
                let sequence = r.u16()?;
                let kind = match r.u8()? {
                    0 => Kind::Nearby,
                    1 => Kind::Group,
                    2 => Kind::Announcement,
                    other => return Err(WireError::Unknown(other)),
                };
                let flags = r.u8()?;
                let group = r.u16()?;
                let range = r.u8()?;
                let position = if flags & 2 != 0 {
                    let at = [r.f32()?, r.f32()?, r.f32()?];
                    if !at.iter().all(|value| value.is_finite()) {
                        return Err(WireError::Limit("position"));
                    }
                    Some(at)
                } else {
                    None
                };
                if r.rest.len() > MAX_OPUS {
                    return Err(WireError::Limit("frame"));
                }
                ServerPayload::Frame(ServerFrame {
                    speaker,
                    sequence,
                    kind,
                    whisper: flags & 1 != 0,
                    last: flags & 0x80 != 0,
                    group,
                    range,
                    position,
                    opus: r.rest,
                })
            }
            other => return Err(WireError::Unknown(other)),
        })
    }

    /// Appends the payload's bytes to `out` (the tests' server).
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            ServerPayload::Pong(id) => {
                out.push(0x01);
                put_u32(out, *id);
            }
            ServerPayload::Frame(frame) => {
                out.push(0x02);
                put_u16(out, frame.speaker);
                put_u16(out, frame.sequence);
                out.push(match frame.kind {
                    Kind::Nearby => 0,
                    Kind::Group => 1,
                    Kind::Announcement => 2,
                });
                out.push(
                    u8::from(frame.whisper)
                        | u8::from(frame.position.is_some()) << 1
                        | u8::from(frame.last) << 7,
                );
                put_u16(out, frame.group);
                out.push(frame.range);
                for value in frame.position.iter().flatten() {
                    out.extend_from_slice(&value.to_be_bytes());
                }
                out.extend_from_slice(frame.opus);
            }
        }
    }
}

/// Whether the text of a `REGISTER` or `UNREGISTER` (channel names with a zero byte between them)
/// holds [`CHANNEL`].
#[must_use]
pub fn names_the_channel(data: &[u8]) -> bool {
    data.split(|byte| *byte == 0)
        .any(|name| name == CHANNEL.as_bytes())
}
