//! The control side of a voice chat: from the server's announcement to goodbye, its lists and the
//! player's requests.
//!
//! - The server speaks first: its `REGISTER` names the channel. Only then, and only while the mod
//!   is on, `REGISTER` and HELLO go out. A server that never announces the channel gets nothing.
//! - A new JoinGame, a second announcement or an `UNREGISTER` ends the session. It starts over at
//!   the next announcement, or at READY.
//! - Behind a proxy, another server shows itself only as a Respawn packet. After one, nothing
//!   goes out until this server has said something on the channel, or has answered a PING that
//!   was sent after it. Without either for [`HOLD_LIMIT`] there is no voice chat any more.
//!
//! This part runs on the game's thread. It knows no sockets, no sound and no clock of its own:
//! [`Order`]s tell the rest what to do.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::wire::{
    names_the_channel, ByeReason, ClientMessage, Group, GroupChange, GroupOptions, ListChange,
    Player, RefusedReason, ResultCode, Rules, ServerMessage, State, Welcome, WireError, CHANNEL,
    MAX_GROUP_NAME, MAX_PASSWORD, PROTOCOL, REGISTER,
};

/// How long nothing goes out after a respawn before the session is given up.
const HOLD_LIMIT: Duration = Duration::from_secs(10);
/// How long a request waits for its answer.
const ANSWER_LIMIT: Duration = Duration::from_secs(10);
/// How long an invitation is valid.
const INVITATION_LIMIT: Duration = Duration::from_secs(60);
/// The most players, groups and invitations kept, whatever the server sends.
const MOST_PLAYERS: usize = 4096;
const MOST_GROUPS: usize = 1024;
const MOST_INVITATIONS: usize = 32;
/// Requests at once and per second: less than the 20 and 10 the server takes, because the way to
/// it can bunch them.
const REQUEST_BURST: f32 = 16.0;
const REQUESTS_PER_SECOND: f32 = 8.0;

/// A message to send to the server on a plugin channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// The channel: [`crate::wire::REGISTER`] or [`crate::wire::CHANNEL`].
    pub channel: &'static str,
    /// The message.
    pub data: Vec<u8>,
}

/// How the voice chat stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Status {
    /// The mod is off. [`crate::VoiceChat::offered`] tells whether the server has voice chat.
    #[default]
    Off,
    /// The mod is on; this server has no voice chat (or has not announced it yet).
    NotOffered,
    /// The server was asked and has not answered yet.
    Joining,
    /// Taking part. Whether voices can travel is in [`crate::VoiceChat::transport`].
    Connected,
    /// The server refused the player.
    Refused {
        /// Why.
        reason: RefusedReason,
        /// In the server's words; may be empty.
        text: String,
    },
    /// The server ended it. It starts again by itself when the server offers it anew.
    Ended {
        /// Why.
        reason: ByeReason,
        /// In the server's words; may be empty.
        text: String,
    },
    /// The voice chat broke on this computer and stays off until the next server, or until the
    /// mod is switched off and on.
    Failed,
}

/// An invitation into a group, valid for a minute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invitation {
    /// The group to accept or decline ([`crate::VoiceChat::answer`]).
    pub group: u16,
    /// The group's name.
    pub group_name: String,
    /// The voice id of who invites.
    pub inviter: u16,
    /// Their name.
    pub inviter_name: String,
}

/// The number of a request; its [`Event::Result`] carries it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestId(pub u16);

/// Why a request was not even sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    /// Not connected to a voice chat.
    #[error("not connected to a voice chat")]
    NotConnected,
    /// The server does not allow it.
    #[error("the server does not allow this")]
    NotAllowed,
    /// The name is empty, longer than 32 characters or has characters that can't be shown.
    #[error("this name is not possible")]
    BadName,
    /// A password that is longer than 64 bytes, or missing although the options ask for one.
    #[error("this password is not possible")]
    BadPassword,
    /// More requests at once than the server takes.
    #[error("too many requests, wait a moment")]
    TooMany,
}

/// Something the game may want to tell the player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The server has voice chat. Comes with every announcement, also while the mod is off (then
    /// nothing was sent), so that the game can say that there is one.
    Offered,
    /// The player takes part now.
    Connected,
    /// The server refused the player.
    Refused {
        /// Why.
        reason: RefusedReason,
        /// In the server's words; may be empty.
        text: String,
    },
    /// The server ended the voice chat for the player.
    Ended {
        /// Why.
        reason: ByeReason,
        /// In the server's words; may be empty.
        text: String,
    },
    /// What the player may do changed ([`crate::VoiceChat::rules`]).
    RulesChanged,
    /// Somebody invites the player into a group ([`crate::VoiceChat::invitations`]).
    Invited(Invitation),
    /// The answer to a request. Every request gets exactly one, [`ResultCode::NoAnswer`] at the
    /// latest when the session ends or after ten seconds.
    Result {
        /// The request.
        request: RequestId,
        /// How it went.
        code: ResultCode,
        /// In the server's words; empty: the game uses its own.
        text: String,
    },
}

/// What the rest of the voice chat has to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Order {
    /// A session starts; one that runs is over.
    Start(Box<Welcome>),
    /// The session is over.
    Stop,
    /// The rules changed.
    Rules,
    /// The players or groups changed.
    Lists,
    /// Audio came over the game connection.
    Audio(Vec<Vec<u8>>),
    /// The player respawned: find out over UDP whether the server is still the same.
    Respawned,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Phase {
    /// No session, and none asked for.
    #[default]
    Idle,
    /// HELLO went out.
    Joining,
    /// WELCOME came.
    Connected,
    Refused {
        reason: RefusedReason,
        text: String,
    },
    Ended {
        reason: ByeReason,
        text: String,
    },
}

/// One player's voice chat with one server after the other.
#[derive(Debug, Default)]
pub(crate) struct Session {
    enabled: bool,
    /// This server announced the channel.
    announced: bool,
    /// This server knows that the client listens on the channel.
    registered: bool,
    /// The client can try UDP at all.
    can_udp: bool,
    phase: Phase,
    /// Since when nothing goes out, after a respawn.
    hold: Option<Instant>,
    /// The client's state as it is.
    state: State,
    /// And as the server knows it.
    told: State,
    rules: Rules,
    own_id: u16,
    players: BTreeMap<u16, Player>,
    groups: BTreeMap<u16, Group>,
    invitations: Vec<Invitation>,
    /// When each invitation came, in the same order.
    invited_at: Vec<Instant>,
    /// Requests without an answer.
    open: Vec<(RequestId, Instant)>,
    last_request: u16,
    /// Requests that may go out at once now.
    tokens: f32,
    refilled: Option<Instant>,
    messages: Vec<Message>,
    events: Vec<Event>,
    orders: Vec<Order>,
    /// A broken message was already logged on this connection.
    complained: bool,
}

impl Session {
    // ---- The connection -------------------------------------------------------------------------

    pub(crate) fn on_join_game(&mut self, can_udp: bool) {
        self.forget_server();
        self.can_udp = can_udp;
    }

    pub(crate) fn on_disconnect(&mut self) {
        self.forget_server();
    }

    /// The connection or the server behind it is another one: nothing it knew counts any more,
    /// and nothing is said to it.
    fn forget_server(&mut self) {
        self.end(Phase::Idle);
        self.announced = false;
        self.registered = false;
        self.hold = None;
        self.messages.clear();
        self.complained = false;
    }

    pub(crate) fn on_respawn(&mut self, now: Instant) {
        if matches!(self.phase, Phase::Joining | Phase::Connected) {
            self.hold = Some(now);
            self.orders.push(Order::Respawned);
        }
    }

    /// The server is the same as before the respawn.
    pub(crate) fn server_is_there(&mut self) {
        self.hold = None;
    }

    pub(crate) fn on_register(&mut self, names: &[u8]) {
        if !names_the_channel(names) {
            return;
        }
        // A second announcement comes from another server.
        self.forget_server();
        self.announced = true;
        self.events.push(Event::Offered);
        self.join();
    }

    pub(crate) fn on_unregister(&mut self, names: &[u8]) {
        if names_the_channel(names) {
            self.forget_server();
        }
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        if enabled == self.enabled {
            return;
        }
        self.enabled = enabled;
        if enabled {
            self.join();
        } else {
            self.leave();
        }
    }

    /// Asks the server to take part, if it has voice chat and the mod is on.
    fn join(&mut self) {
        if !self.announced || !self.enabled {
            return;
        }
        self.end(Phase::Joining);
        if !self.registered {
            self.registered = true;
            self.messages.push(Message {
                channel: REGISTER,
                data: CHANNEL.as_bytes().to_vec(),
            });
        }
        // UDP can't work before the server has said where it is.
        self.state.0 &= !State::UDP;
        self.told = self.state;
        self.send(&ClientMessage::Hello {
            lowest: PROTOCOL,
            highest: PROTOCOL,
            state: self.state,
            capabilities: u16::from(self.can_udp),
        });
    }

    /// Says goodbye, if there is somebody to say it to.
    pub(crate) fn leave(&mut self) {
        let joined = matches!(self.phase, Phase::Joining | Phase::Connected);
        self.end(Phase::Idle);
        if joined {
            self.send(&ClientMessage::Bye);
        }
    }

    /// The session, if there is one, is over.
    fn end(&mut self, phase: Phase) {
        if self.phase == Phase::Connected {
            self.orders.push(Order::Stop);
        }
        self.phase = phase;
        self.rules = Rules::default();
        self.own_id = 0;
        self.players.clear();
        self.groups.clear();
        self.invitations.clear();
        self.invited_at.clear();
        for (request, _) in std::mem::take(&mut self.open) {
            self.answered(request, ResultCode::NoAnswer, String::new());
        }
    }

    fn send(&mut self, message: &ClientMessage) {
        self.messages.push(Message {
            channel: CHANNEL,
            data: message.encode(),
        });
    }

    // ---- What the server says -------------------------------------------------------------------

    pub(crate) fn on_message(&mut self, data: &[u8], now: Instant) {
        let message = match ServerMessage::decode(data) {
            Ok(message) => message,
            Err(WireError::Unknown(_)) => return,
            Err(error) => {
                if !self.complained {
                    self.complained = true;
                    tracing::warn!("dropped a broken message of the server's voice chat: {error}");
                }
                return;
            }
        };
        self.hold = None;
        match message {
            ServerMessage::Welcome(welcome) => self.on_welcome(welcome),
            ServerMessage::Refused { reason, text } => {
                if matches!(self.phase, Phase::Joining | Phase::Connected) {
                    self.refused(reason, text);
                }
            }
            ServerMessage::Ready => {
                if !std::mem::replace(&mut self.announced, true) {
                    self.events.push(Event::Offered);
                }
                self.join();
            }
            ServerMessage::Bye { reason, text } => {
                if matches!(self.phase, Phase::Joining | Phase::Connected) {
                    self.end(Phase::Ended {
                        reason,
                        text: text.clone(),
                    });
                    self.events.push(Event::Ended { reason, text });
                }
            }
            message if self.phase == Phase::Connected => self.on_session_message(message, now),
            _ => {}
        }
    }

    fn refused(&mut self, reason: RefusedReason, text: String) {
        self.end(Phase::Refused {
            reason,
            text: text.clone(),
        });
        self.events.push(Event::Refused { reason, text });
    }

    fn on_welcome(&mut self, welcome: Box<Welcome>) {
        if !matches!(self.phase, Phase::Joining | Phase::Connected) {
            return;
        }
        if welcome.protocol != PROTOCOL {
            self.refused(RefusedReason::Protocol, String::new());
            return;
        }
        self.end(Phase::Connected);
        // A new session starts without UDP, on both sides.
        self.state.0 &= !State::UDP;
        self.told.0 &= !State::UDP;
        self.rules.clone_from(&welcome.rules);
        self.own_id = welcome.own_id;
        self.orders.push(Order::Start(welcome));
        self.events.push(Event::Connected);
    }

    fn on_session_message(&mut self, message: ServerMessage, now: Instant) {
        match message {
            ServerMessage::Rules(rules) => {
                if rules != self.rules {
                    self.rules = rules;
                    self.orders.push(Order::Rules);
                    self.events.push(Event::RulesChanged);
                }
            }
            // Only a sign of life.
            ServerMessage::Players(ListChange::Update(none)) if none.is_empty() => {}
            ServerMessage::Players(change) => {
                let own_id = self.own_id;
                apply(&mut self.players, change, MOST_PLAYERS, |player| player.id);
                self.players.remove(&own_id);
                self.orders.push(Order::Lists);
            }
            ServerMessage::Groups(change) => {
                apply(&mut self.groups, change, MOST_GROUPS, |group| group.id);
                self.orders.push(Order::Lists);
            }
            ServerMessage::Invited {
                group,
                group_name,
                inviter,
                inviter_name,
            } => {
                let invitation = Invitation {
                    group,
                    group_name,
                    inviter,
                    inviter_name,
                };
                self.forget_invitation(group);
                if self.invitations.len() == MOST_INVITATIONS {
                    self.invitations.remove(0);
                    self.invited_at.remove(0);
                }
                self.invitations.push(invitation.clone());
                self.invited_at.push(now);
                self.events.push(Event::Invited(invitation));
            }
            ServerMessage::Result {
                request,
                code,
                text,
            } => {
                let request = RequestId(request);
                let open = self.open.len();
                self.open.retain(|(id, _)| *id != request);
                if self.open.len() < open {
                    self.answered(request, code, text);
                }
            }
            ServerMessage::Audio(payloads) => self.orders.push(Order::Audio(payloads)),
            ServerMessage::Welcome(_)
            | ServerMessage::Refused { .. }
            | ServerMessage::Ready
            | ServerMessage::Bye { .. } => {}
        }
    }

    fn answered(&mut self, request: RequestId, code: ResultCode, text: String) {
        self.events.push(Event::Result {
            request,
            code,
            text,
        });
    }

    fn forget_invitation(&mut self, group: u16) {
        if let Some(at) = self.invitations.iter().position(|i| i.group == group) {
            self.invitations.remove(at);
            self.invited_at.remove(at);
        }
    }

    // ---- What the client says -------------------------------------------------------------------

    pub(crate) fn set_state_bit(&mut self, bit: u8, on: bool) {
        if on {
            self.state.0 |= bit;
        } else {
            self.state.0 &= !bit;
        }
    }

    /// What time does: things run out, and the server learns the client's state.
    pub(crate) fn tick(&mut self, now: Instant) {
        if self
            .hold
            .is_some_and(|since| now.saturating_duration_since(since) >= HOLD_LIMIT)
        {
            // No word from this server: it is another one, without voice chat.
            self.forget_server();
        }
        while self
            .invited_at
            .first()
            .is_some_and(|at| now.saturating_duration_since(*at) >= INVITATION_LIMIT)
        {
            self.invitations.remove(0);
            self.invited_at.remove(0);
        }
        while let Some(&(request, at)) = self.open.first() {
            if now.saturating_duration_since(at) < ANSWER_LIMIT {
                break;
            }
            self.open.remove(0);
            self.answered(request, ResultCode::NoAnswer, String::new());
        }
        if self.phase == Phase::Connected && self.state != self.told && self.hold.is_none() {
            self.told = self.state;
            self.send(&ClientMessage::State(self.state));
        }
    }

    /// Sends a request, if one may go out now.
    fn request(
        &mut self,
        now: Instant,
        message: impl FnOnce(u16) -> ClientMessage,
    ) -> Result<RequestId, RequestError> {
        let since = self.refilled.map_or(f32::INFINITY, |at| {
            now.saturating_duration_since(at).as_secs_f32()
        });
        let tokens = (self.tokens + since * REQUESTS_PER_SECOND).min(REQUEST_BURST);
        self.refilled = Some(now);
        self.tokens = tokens;
        if tokens < 1.0 {
            return Err(RequestError::TooMany);
        }
        self.tokens -= 1.0;
        self.last_request = self.last_request.wrapping_add(1);
        let request = RequestId(self.last_request);
        self.open.push((request, now));
        self.send(&message(request.0));
        Ok(request)
    }

    /// Whether requests about groups make sense at all.
    fn may_use_groups(&self) -> Result<(), RequestError> {
        if self.phase != Phase::Connected {
            return Err(RequestError::NotConnected);
        }
        if !self.rules.groups() {
            return Err(RequestError::NotAllowed);
        }
        Ok(())
    }

    /// Whether the server lets the player choose these options for a group.
    fn check_options(&self, options: GroupOptions, password: &str) -> Result<(), RequestError> {
        if options.closed_circle && !self.rules.may_create_closed_circles() {
            return Err(RequestError::NotAllowed);
        }
        if options.password && password.len() > MAX_PASSWORD {
            return Err(RequestError::BadPassword);
        }
        Ok(())
    }

    pub(crate) fn create_group(
        &mut self,
        name: &str,
        options: GroupOptions,
        password: &str,
        now: Instant,
    ) -> Result<RequestId, RequestError> {
        self.may_use_groups()?;
        if !self.rules.may_create_groups() {
            return Err(RequestError::NotAllowed);
        }
        let name = group_name(name)?;
        self.check_options(options, password)?;
        if options.password && password.is_empty() {
            return Err(RequestError::BadPassword);
        }
        let password = if options.password { password } else { "" }.to_owned();
        self.request(now, |request| ClientMessage::GroupCreate {
            request,
            name,
            options,
            password,
        })
    }

    pub(crate) fn join_group(
        &mut self,
        group: u16,
        password: &str,
        now: Instant,
    ) -> Result<RequestId, RequestError> {
        self.may_use_groups()?;
        if password.len() > MAX_PASSWORD {
            return Err(RequestError::BadPassword);
        }
        let password = password.to_owned();
        self.request(now, |request| ClientMessage::GroupJoin {
            request,
            group,
            password,
        })
    }

    pub(crate) fn leave_group(
        &mut self,
        group: u16,
        now: Instant,
    ) -> Result<RequestId, RequestError> {
        self.may_use_groups()?;
        self.request(now, |request| ClientMessage::GroupLeave { request, group })
    }

    pub(crate) fn invite(
        &mut self,
        group: u16,
        player: u16,
        now: Instant,
    ) -> Result<RequestId, RequestError> {
        self.may_use_groups()?;
        self.request(now, |request| ClientMessage::GroupInvite {
            request,
            group,
            player,
        })
    }

    pub(crate) fn answer(
        &mut self,
        group: u16,
        accept: bool,
        now: Instant,
    ) -> Result<RequestId, RequestError> {
        self.may_use_groups()?;
        let request = self.request(now, |request| ClientMessage::GroupAnswer {
            request,
            group,
            accept,
        })?;
        self.forget_invitation(group);
        Ok(request)
    }

    pub(crate) fn kick(
        &mut self,
        group: u16,
        player: u16,
        now: Instant,
    ) -> Result<RequestId, RequestError> {
        self.may_use_groups()?;
        self.request(now, |request| ClientMessage::GroupKick {
            request,
            group,
            player,
        })
    }

    pub(crate) fn edit_group(
        &mut self,
        group: u16,
        change: GroupChange,
        now: Instant,
    ) -> Result<RequestId, RequestError> {
        self.may_use_groups()?;
        let mut change = change;
        if let Some(name) = &change.name {
            change.name = Some(group_name(name)?);
        }
        if let Some((options, password)) = &mut change.options {
            self.check_options(*options, password)?;
            if !options.password {
                password.clear();
            }
        }
        self.request(now, |request| ClientMessage::GroupEdit {
            request,
            group,
            change,
        })
    }

    // ---- What it knows --------------------------------------------------------------------------

    /// How it stands, as far as this part knows.
    pub(crate) fn status(&self) -> Status {
        if !self.enabled {
            return Status::Off;
        }
        match &self.phase {
            Phase::Idle => Status::NotOffered,
            Phase::Joining => Status::Joining,
            Phase::Connected => Status::Connected,
            Phase::Refused { reason, text } => Status::Refused {
                reason: *reason,
                text: text.clone(),
            },
            Phase::Ended { reason, text } => Status::Ended {
                reason: *reason,
                text: text.clone(),
            },
        }
    }

    pub(crate) fn offered(&self) -> bool {
        self.announced
    }

    pub(crate) fn connected(&self) -> bool {
        self.phase == Phase::Connected
    }

    /// Nothing may go out now, because the server may be another one.
    pub(crate) fn on_hold(&self) -> bool {
        self.hold.is_some()
    }

    pub(crate) fn rules(&self) -> &Rules {
        &self.rules
    }

    pub(crate) fn own_id(&self) -> u16 {
        self.own_id
    }

    pub(crate) fn players(&self) -> &BTreeMap<u16, Player> {
        &self.players
    }

    pub(crate) fn groups(&self) -> &BTreeMap<u16, Group> {
        &self.groups
    }

    pub(crate) fn invitations(&self) -> &[Invitation] {
        &self.invitations
    }

    /// The control messages to send now, in this order.
    pub(crate) fn take_messages(&mut self) -> Vec<Message> {
        if self.on_hold() {
            Vec::new()
        } else {
            std::mem::take(&mut self.messages)
        }
    }

    pub(crate) fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    pub(crate) fn take_orders(&mut self) -> Vec<Order> {
        std::mem::take(&mut self.orders)
    }
}

/// Applies a list message, keeping at most `most` entries.
fn apply<T>(list: &mut BTreeMap<u16, T>, change: ListChange<T>, most: usize, id: fn(&T) -> u16) {
    let entries = match change {
        ListChange::Replace(entries) => {
            list.clear();
            entries
        }
        ListChange::Update(entries) => entries,
        ListChange::Remove(ids) => {
            for id in ids {
                list.remove(&id);
            }
            return;
        }
    };
    for entry in entries {
        let id = id(&entry);
        if list.len() < most || list.contains_key(&id) {
            list.insert(id, entry);
        }
    }
}

/// A group's name as the server takes it: without spaces around it, 1 to [`MAX_GROUP_NAME`]
/// characters, none of them invisible.
fn group_name(name: &str) -> Result<String, RequestError> {
    let name = name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_GROUP_NAME
        || name.chars().any(crate::wire::is_invisible)
    {
        return Err(RequestError::BadName);
    }
    Ok(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    /// A session with a clock of its own.
    struct Test {
        session: Session,
        now: Instant,
    }

    fn rules(flags: u16) -> Rules {
        Rules {
            flags,
            range: 48,
            whisper_range: 8,
            kbps: 40,
            frame_bytes: 400,
            ..Rules::default()
        }
    }

    const ALL: u16 = Rules::MAY_SPEAK
        | Rules::NEARBY
        | Rules::WHISPER
        | Rules::GROUPS
        | Rules::MAY_CREATE
        | Rules::MAY_CREATE_CLOSED;

    fn welcome(session: u32) -> ServerMessage {
        ServerMessage::Welcome(Box::new(Welcome {
            protocol: PROTOCOL,
            session,
            key_up: [1; 16],
            key_down: [2; 16],
            udp_port: 25_565,
            udp_host: String::new(),
            transport: 1,
            own_id: 7,
            rules: rules(ALL),
        }))
    }

    fn player(id: u16) -> Player {
        Player {
            id,
            uuid: Uuid::from_u128(u128::from(id)),
            entity: i32::from(id),
            name: format!("Player{id}"),
            state: State::default(),
        }
    }

    fn group(id: u16) -> Group {
        Group {
            id,
            name: format!("Group {id}"),
            flags: Group::OPEN,
            owner: 0,
            count: 1,
            members: Vec::new(),
        }
    }

    impl Test {
        /// The mod is on, and the game has just joined a server.
        fn new() -> Test {
            let mut session = Session::default();
            session.set_enabled(true);
            session.on_join_game(true);
            Test {
                session,
                now: Instant::now(),
            }
        }

        /// The same, up to the server's WELCOME.
        fn connected() -> Test {
            let mut test = Test::new();
            test.announce();
            test.says(&welcome(1));
            assert_eq!(test.session.status(), Status::Connected);
            test.sent();
            test.session.take_events();
            test.session.take_orders();
            test
        }

        fn announce(&mut self) {
            self.session.on_register(b"MC|Other\0aero:voice");
        }

        fn says(&mut self, message: &ServerMessage) {
            self.session.on_message(&message.encode(), self.now);
        }

        fn wait(&mut self, seconds: f32) {
            self.now += Duration::from_secs_f32(seconds);
            self.session.tick(self.now);
        }

        /// What was sent on the voice chat's channel, and how often `REGISTER`.
        fn sent(&mut self) -> (Vec<ClientMessage>, usize) {
            let messages = self.session.take_messages();
            let registers = messages
                .iter()
                .filter(|message| message.channel == REGISTER)
                .inspect(|message| assert_eq!(message.data, CHANNEL.as_bytes()))
                .count();
            let own = messages
                .iter()
                .filter(|message| message.channel == CHANNEL)
                .map(|message| ClientMessage::decode(&message.data).expect("a message"))
                .collect();
            (own, registers)
        }

        fn create(&mut self) -> Result<RequestId, RequestError> {
            self.session
                .create_group("Team", GroupOptions::default(), "", self.now)
        }
    }

    fn hello(state: u8) -> ClientMessage {
        ClientMessage::Hello {
            lowest: 1,
            highest: 1,
            state: State(state),
            capabilities: 1,
        }
    }

    #[test]
    fn a_server_without_voice_chat_gets_nothing() {
        let mut test = Test::new();
        test.session.on_register(b"MC|Other\0aero:voices\0aero");
        test.session.on_respawn(test.now);
        for message in [
            welcome(1),
            ServerMessage::Rules(rules(ALL)),
            ServerMessage::Players(ListChange::Replace(vec![player(1)])),
        ] {
            test.says(&message);
        }
        test.wait(60.0);
        assert_eq!(test.create(), Err(RequestError::NotConnected));
        test.session.set_enabled(false);
        assert_eq!(test.sent(), (vec![], 0));
        assert!(!test.session.offered());
        assert!(test.session.take_events().is_empty());
        assert!(test.session.take_orders().is_empty());
    }

    #[test]
    fn the_client_answers_an_announcement_while_the_mod_is_on() {
        let mut test = Test::new();
        assert_eq!(test.session.status(), Status::NotOffered);
        test.announce();
        assert_eq!(test.sent(), (vec![hello(0)], 1));
        assert_eq!(test.session.status(), Status::Joining);
        test.says(&welcome(1));
        assert_eq!(test.session.status(), Status::Connected);
        assert_eq!(test.session.own_id(), 7);
        assert_eq!(
            test.session.take_events(),
            [Event::Offered, Event::Connected]
        );
        assert!(matches!(
            &test.session.take_orders()[..],
            [Order::Start(welcome)] if welcome.session == 1
        ));
        // Off: goodbye. On again: the channel is known already.
        test.session.set_enabled(false);
        assert_eq!(test.session.status(), Status::Off);
        assert!(test.session.offered());
        assert_eq!(test.sent(), (vec![ClientMessage::Bye], 0));
        assert_eq!(test.session.take_orders(), [Order::Stop]);
        test.session.set_enabled(true);
        assert_eq!(test.sent(), (vec![hello(0)], 0));
    }

    #[test]
    fn while_the_mod_is_off_only_the_offer_is_noticed() {
        let mut test = Test::new();
        test.session.set_enabled(false);
        test.announce();
        test.says(&ServerMessage::Ready);
        test.wait(1.0);
        assert_eq!(test.sent(), (vec![], 0));
        assert!(test.session.offered());
        assert_eq!(test.session.take_events(), [Event::Offered]);
        // Also after another world: the server announced the channel on this connection.
        test.session.on_respawn(test.now);
        test.session.set_enabled(true);
        assert_eq!(test.sent(), (vec![hello(0)], 1));
    }

    #[test]
    fn another_server_starts_everything_over() {
        let mut test = Test::connected();
        // The proxy moved the player; the new server announces itself after its JoinGame.
        test.session.on_join_game(true);
        assert_eq!(test.session.status(), Status::NotOffered);
        assert_eq!(test.session.take_orders(), [Order::Stop]);
        assert_eq!(test.sent(), (vec![], 0));
        test.announce();
        assert_eq!(test.sent(), (vec![hello(0)], 1));

        // The same without a JoinGame, and with the channel taken back.
        test.says(&welcome(2));
        test.sent();
        test.announce();
        assert_eq!(test.sent(), (vec![hello(0)], 1));
        test.says(&welcome(3));
        test.session.on_unregister(b"aero:voice");
        assert_eq!(test.session.status(), Status::NotOffered);
        assert!(!test.session.offered());
        assert_eq!(test.sent(), (vec![], 0));
    }

    #[test]
    fn ready_and_bye_start_and_end_a_session() {
        let mut test = Test::connected();
        test.says(&ServerMessage::Bye {
            reason: ByeReason::Stopped,
            text: "Later".to_owned(),
        });
        assert_eq!(
            test.session.status(),
            Status::Ended {
                reason: ByeReason::Stopped,
                text: "Later".to_owned()
            }
        );
        assert_eq!(test.session.take_orders(), [Order::Stop]);
        test.wait(30.0);
        assert_eq!(test.sent(), (vec![], 0), "it waits for the server");
        test.says(&ServerMessage::Ready);
        assert_eq!(test.sent(), (vec![hello(0)], 0));
        // Also in the middle of a session.
        test.says(&welcome(2));
        test.says(&ServerMessage::Ready);
        assert_eq!(test.sent(), (vec![hello(0)], 0));
        assert_eq!(test.session.status(), Status::Joining);
    }

    #[test]
    fn a_refusal_is_shown_and_ends_the_attempt() {
        let mut test = Test::new();
        test.announce();
        test.says(&ServerMessage::Refused {
            reason: RefusedReason::NotPermitted,
            text: "No".to_owned(),
        });
        let refused = Status::Refused {
            reason: RefusedReason::NotPermitted,
            text: "No".to_owned(),
        };
        assert_eq!(test.session.status(), refused);
        test.sent();
        test.session.set_enabled(false);
        assert_eq!(test.sent(), (vec![], 0), "no session, no goodbye");
        // A protocol nobody asked for.
        test.session.set_enabled(true);
        let ServerMessage::Welcome(mut other) = welcome(1) else {
            unreachable!("a WELCOME");
        };
        other.protocol = 2;
        test.says(&ServerMessage::Welcome(other));
        assert!(matches!(
            test.session.status(),
            Status::Refused {
                reason: RefusedReason::Protocol,
                ..
            }
        ));
    }

    #[test]
    fn nothing_goes_out_after_a_respawn_until_the_server_shows_itself() {
        let mut test = Test::connected();
        test.session.on_respawn(test.now);
        assert_eq!(test.session.take_orders(), [Order::Respawned]);
        test.session.set_state_bit(State::MUTED, true);
        test.wait(9.0);
        assert!(test.create().is_ok());
        assert_eq!(test.sent(), (vec![], 0));
        assert_eq!(test.session.status(), Status::Connected);
        // A word from it, even an empty one, and what waited goes out.
        test.says(&ServerMessage::Players(ListChange::Update(vec![])));
        assert!(test.session.take_orders().is_empty());
        test.wait(0.05);
        let (sent, _) = test.sent();
        assert!(matches!(
            &sent[..],
            [ClientMessage::GroupCreate { .. }, ClientMessage::State(state)]
                if state.has(State::MUTED)
        ));

        // The same with an answer over UDP.
        test.session.on_respawn(test.now);
        test.session.set_state_bit(State::MUTED, false);
        test.wait(5.0);
        assert_eq!(test.sent(), (vec![], 0));
        test.session.server_is_there();
        test.wait(0.05);
        assert_eq!(test.sent(), (vec![ClientMessage::State(State(0))], 0));

        // And without any: the session ends without a word.
        test.session.take_orders();
        test.session.on_respawn(test.now);
        test.session.set_state_bit(State::DEAFENED, true);
        test.wait(11.0);
        assert_eq!(test.session.status(), Status::NotOffered);
        assert_eq!(test.sent(), (vec![], 0));
        assert!(test.session.take_orders().contains(&Order::Stop));
        test.session.set_enabled(false);
        test.session.set_enabled(true);
        assert_eq!(test.sent(), (vec![], 0));
    }

    #[test]
    fn the_server_learns_the_state_once() {
        let mut test = Test::connected();
        test.session.set_state_bit(State::UDP, true);
        test.session.set_state_bit(State::MUTED, true);
        test.wait(0.05);
        test.wait(0.05);
        let state = State(State::UDP | State::MUTED);
        assert_eq!(test.sent(), (vec![ClientMessage::State(state)], 0));
        // A new HELLO carries it, without the UDP of the last session.
        test.says(&ServerMessage::Ready);
        assert_eq!(test.sent(), (vec![hello(State::MUTED)], 0));
        test.says(&welcome(2));
        test.wait(0.05);
        assert_eq!(test.sent(), (vec![], 0));
    }

    #[test]
    fn the_lists_follow_the_server() {
        let mut test = Test::connected();
        test.says(&ServerMessage::Players(ListChange::Replace(vec![
            player(1),
            player(2),
            player(7),
        ])));
        test.says(&ServerMessage::Players(ListChange::Update(vec![
            player(3),
            Player {
                state: State(State::MUTED),
                ..player(2)
            },
        ])));
        test.says(&ServerMessage::Players(ListChange::Remove(vec![1, 99])));
        let ids: Vec<u16> = test.session.players().keys().copied().collect();
        assert_eq!(ids, [2, 3], "without the player themself");
        assert!(test.session.players()[&2].state.has(State::MUTED));
        test.says(&ServerMessage::Groups(ListChange::Replace(vec![
            group(4),
            group(5),
        ])));
        test.says(&ServerMessage::Groups(ListChange::Remove(vec![4])));
        assert_eq!(test.session.groups().len(), 1);
        assert_eq!(test.session.take_orders(), [const { Order::Lists }; 5]);
        test.says(&ServerMessage::Rules(rules(Rules::NEARBY)));
        test.says(&ServerMessage::Rules(rules(Rules::NEARBY)));
        assert_eq!(test.session.take_orders(), [Order::Rules]);
        assert_eq!(test.session.take_events(), [Event::RulesChanged]);
        assert_eq!(test.create(), Err(RequestError::NotAllowed));
        // They end with the session.
        test.says(&welcome(2));
        assert!(test.session.players().is_empty() && test.session.groups().is_empty());
    }

    #[test]
    fn no_list_grows_without_end() {
        let mut test = Test::connected();
        for from in (1..60_000u16).step_by(500) {
            test.says(&ServerMessage::Players(ListChange::Update(
                (from..from + 500).map(player).collect(),
            )));
            test.says(&ServerMessage::Groups(ListChange::Update(
                (from..from + 500).map(group).collect(),
            )));
        }
        for group in 1..1000 {
            test.says(&ServerMessage::Invited {
                group,
                group_name: "Team".to_owned(),
                inviter: 1,
                inviter_name: "Player1".to_owned(),
            });
        }
        assert_eq!(test.session.players().len(), MOST_PLAYERS);
        assert_eq!(test.session.groups().len(), MOST_GROUPS);
        assert_eq!(test.session.invitations().len(), MOST_INVITATIONS);
        assert_eq!(test.session.invitations()[0].group, 1000 - 32);
        assert_eq!(
            test.session.invitations.len(),
            test.session.invited_at.len()
        );
    }

    #[test]
    fn every_request_gets_one_answer() {
        let mut test = Test::connected();
        let first = test.create().expect("a request");
        let second = test
            .session
            .join_group(4, "secret", test.now)
            .expect("a request");
        let third = test.session.leave_group(4, test.now).expect("a request");
        assert_eq!([first.0, second.0, third.0], [1, 2, 3]);
        let answer = |request: RequestId, code| ServerMessage::Result {
            request: request.0,
            code,
            text: String::new(),
        };
        let event = |request, code| Event::Result {
            request,
            code,
            text: String::new(),
        };
        test.says(&answer(second, ResultCode::Done));
        test.says(&answer(second, ResultCode::Done));
        test.says(&answer(RequestId(99), ResultCode::Done));
        assert_eq!(
            test.session.take_events(),
            [event(second, ResultCode::Done)]
        );
        test.wait(ANSWER_LIMIT.as_secs_f32() + 0.1);
        assert_eq!(
            test.session.take_events(),
            [
                event(first, ResultCode::NoAnswer),
                event(third, ResultCode::NoAnswer)
            ]
        );
        // Too late.
        test.says(&answer(first, ResultCode::Done));
        assert!(test.session.take_events().is_empty());
        // The end of the session answers the rest.
        let last = test.create().expect("a request");
        test.session.on_disconnect();
        assert_eq!(
            test.session.take_events(),
            [event(last, ResultCode::NoAnswer)]
        );
    }

    #[test]
    fn requests_are_checked_before_they_are_sent() {
        let mut test = Test::connected();
        let now = test.now;
        let plain = GroupOptions::default();
        let with_password = GroupOptions {
            password: true,
            ..plain
        };
        let session = &mut test.session;
        for name in ["", "   ", "two\nlines", "\u{202E}back", &"x".repeat(33)] {
            assert_eq!(
                session.create_group(name, plain, "", now),
                Err(RequestError::BadName),
                "{name:?}"
            );
        }
        for password in ["", &"x".repeat(65)] {
            assert_eq!(
                session.create_group("Team", with_password, password, now),
                Err(RequestError::BadPassword)
            );
        }
        let id = session
            .create_group("  Team \u{00E9}  ", plain, "not used", now)
            .expect("a request");
        session
            .edit_group(
                3,
                GroupChange {
                    name: Some(" New ".to_owned()),
                    options: Some((plain, "not used".to_owned())),
                    owner: Some(2),
                },
                now,
            )
            .expect("a request");
        let (sent, _) = test.sent();
        assert_eq!(
            sent,
            [
                ClientMessage::GroupCreate {
                    request: id.0,
                    name: "Team \u{00E9}".to_owned(),
                    options: plain,
                    password: String::new(),
                },
                ClientMessage::GroupEdit {
                    request: id.0 + 1,
                    group: 3,
                    change: GroupChange {
                        name: Some("New".to_owned()),
                        options: Some((plain, String::new())),
                        owner: Some(2),
                    },
                }
            ]
        );
    }

    #[test]
    fn more_requests_than_the_server_takes_are_not_sent() {
        let mut test = Test::connected();
        let mut sent = 0;
        for _ in 0..100 {
            sent += usize::from(test.create().is_ok());
        }
        assert_eq!(sent, 16);
        assert_eq!(test.create(), Err(RequestError::TooMany));
        test.wait(1.0);
        for _ in 0..100 {
            sent += usize::from(test.create().is_ok());
        }
        assert_eq!(sent, 24);
        assert_eq!(test.sent().0.len(), 24);
    }

    #[test]
    fn invitations_last_a_minute() {
        let mut test = Test::connected();
        for (group, wait) in [(4, 30.0), (5, 20.0), (4, 5.0)] {
            test.says(&ServerMessage::Invited {
                group,
                group_name: "Team".to_owned(),
                inviter: 2,
                inviter_name: "Player2".to_owned(),
            });
            test.wait(wait);
        }
        // The second invitation into the same group replaced the first.
        let open = |test: &Test| -> Vec<u16> {
            test.session.invitations().iter().map(|i| i.group).collect()
        };
        assert_eq!(open(&test), [5, 4]);
        test.wait(36.0);
        assert_eq!(open(&test), [4]);
        test.session.answer(4, false, test.now).expect("a request");
        assert!(open(&test).is_empty());
        assert!(matches!(
            test.sent().0[..],
            [ClientMessage::GroupAnswer {
                group: 4,
                accept: false,
                ..
            }]
        ));
    }

    #[test]
    fn broken_messages_change_nothing() {
        let mut test = Test::connected();
        test.says(&ServerMessage::Players(ListChange::Replace(vec![player(
            1,
        )])));
        let mut noise = crate::testing::Noise::new(1);
        let good = ServerMessage::Players(ListChange::Update(vec![player(2)])).encode();
        for length in 0..good.len() {
            test.session.on_message(&good[..length], test.now);
        }
        for _ in 0..2000 {
            let length = noise.between(0.0, 60.0) as usize;
            // Kinds that do not exist.
            let mut message = vec![0x40 + (noise.share() * 100.0) as u8];
            message.extend((0..length).map(|_| (noise.share() * 255.0) as u8));
            test.session.on_message(&message, test.now);
        }
        assert_eq!(test.session.status(), Status::Connected);
        assert_eq!(test.session.players().len(), 1);
        assert_eq!(test.sent(), (vec![], 0));
    }
}
