//! The UDP connection of one session: where it goes, its encrypted datagrams, and whether they
//! get through.

use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use crate::datagram::{Opener, Sealer, MAX_DATAGRAM};
use crate::link::Link;
use crate::wire::{ClientPayload, ServerFrame, ServerPayload, Welcome};

/// The most datagrams read at once, and the most errors; the rest waits for the next turn.
const MOST_AT_ONCE: usize = 256;
const MOST_ERRORS: usize = 16;

/// The encrypted datagrams of one session.
pub(crate) struct Udp {
    target: SocketAddr,
    socket: Option<UdpSocket>,
    link: Link,
    up: Sealer,
    down: Opener,
    datagram: Vec<u8>,
    payload: Vec<u8>,
    /// The PING that asks whether the server is still the same, and whether it was answered.
    question: Option<u32>,
    proven: bool,
}

impl Udp {
    pub(crate) fn new(target: SocketAddr, welcome: &Welcome, now: Instant) -> Udp {
        Udp {
            target,
            socket: connect(target),
            link: Link::new(now),
            up: Sealer::new(&welcome.key_up, welcome.session),
            down: Opener::new(&welcome.key_down, welcome.session),
            datagram: Vec::with_capacity(MAX_DATAGRAM),
            payload: Vec::with_capacity(MAX_DATAGRAM),
            question: None,
            proven: false,
        }
    }

    /// Datagrams get through, both ways.
    pub(crate) fn works(&self) -> bool {
        self.link.works()
    }

    /// The way there and back.
    pub(crate) fn round_trip(&self) -> Option<Duration> {
        self.link.round_trip()
    }

    /// Sends the PING that is due, if one is.
    pub(crate) fn tick(&mut self, now: Instant) {
        if let Some(id) = self.link.due(now) {
            if self.link.is_down() || self.socket.is_none() {
                // The computer may have another address by now (another network).
                self.socket = connect(self.target);
            }
            self.ping(id);
        }
    }

    /// Asks the server whether it is still there; [`Udp::proven`] tells when it answered.
    pub(crate) fn ask(&mut self, now: Instant) {
        let id = self.link.ping(now);
        self.question = Some(id);
        self.proven = false;
        self.ping(id);
    }

    /// The server answered a PING that went out after the last [`Udp::ask`].
    pub(crate) fn proven(&self) -> bool {
        self.proven
    }

    fn ping(&mut self, id: u32) {
        let mut payload = Vec::with_capacity(5);
        ClientPayload::Ping(id).encode(&mut payload);
        self.send(&payload);
    }

    /// Sends one payload. What does not go out now is lost, as on the way.
    pub(crate) fn send(&mut self, payload: &[u8]) {
        if let Some(socket) = &self.socket {
            if self.up.seal(payload, &mut self.datagram) {
                let _ = socket.send(&self.datagram);
            }
        }
    }

    /// Reads what has come and gives every frame to `hear`.
    pub(crate) fn receive(&mut self, now: Instant, mut hear: impl FnMut(&ServerFrame<'_>)) {
        let Some(socket) = &self.socket else {
            return;
        };
        // One byte more than the longest datagram, to tell a longer one.
        let mut datagram = [0; MAX_DATAGRAM + 1];
        let mut errors = 0;
        for _ in 0..MOST_AT_ONCE {
            let length = match socket.recv(&mut datagram) {
                Ok(length) => length,
                Err(error) if error.kind() == ErrorKind::WouldBlock => return,
                // One that is too long, or the news that an earlier one of ours found nobody:
                // the next one may be good.
                Err(_) => {
                    errors += 1;
                    if errors == MOST_ERRORS {
                        return;
                    }
                    continue;
                }
            };
            if !self.down.open(&datagram[..length], &mut self.payload) {
                continue;
            }
            match ServerPayload::decode(&self.payload) {
                Ok(ServerPayload::Pong(id)) => {
                    if self.link.on_pong(id, now)
                        && self
                            .question
                            .is_some_and(|asked| id.wrapping_sub(asked) < 1 << 31)
                    {
                        self.proven = true;
                    }
                }
                Ok(ServerPayload::Frame(frame)) => hear(&frame),
                Err(_) => {}
            }
        }
    }
}

/// A socket that only talks to `target` and never waits.
fn connect(target: SocketAddr) -> Option<UdpSocket> {
    let any: SocketAddr = match target {
        SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let open = || {
        let socket = UdpSocket::bind(any)?;
        socket.set_nonblocking(true)?;
        socket.connect(target)?;
        Ok::<_, std::io::Error>(socket)
    };
    match open() {
        Ok(socket) => Some(socket),
        Err(error) => {
            tracing::debug!("voice chat: no UDP: {error}");
            None
        }
    }
}

/// An address inside a home, a company or this computer.
fn is_inside(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                // Shared between a provider's customers.
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_loopback() || first & 0xFE00 == 0xFC00 || first & 0xFFC0 == 0xFE80
        }
    }
}

/// Whether the voice chat's datagrams may go to `target` when the game is connected to `game`: a
/// server out in the world has no business with the player's own network.
fn is_allowed(target: IpAddr, game: IpAddr) -> bool {
    let target = target.to_canonical();
    let nowhere = target.is_unspecified()
        || target.is_multicast()
        || matches!(target, IpAddr::V4(v4) if v4.is_broadcast());
    !nowhere && (target == game.to_canonical() || !is_inside(target) || is_inside(game))
}

/// Finds out where the server wants its datagrams, without waiting for an answer.
#[derive(Default)]
pub(crate) struct Finder {
    /// The question on its way, by the number of its session.
    running: Option<(u64, Receiver<Option<SocketAddr>>)>,
    /// The question after it. Only the newest counts.
    next: Option<(u64, String, u16, IpAddr)>,
}

impl Finder {
    /// Looks for the address of session `number`. `game` is where the game is connected to.
    /// Returns it at once when the server does not name another host.
    pub(crate) fn find(
        &mut self,
        number: u64,
        welcome: &Welcome,
        game: Option<IpAddr>,
    ) -> Option<SocketAddr> {
        self.next = None;
        let game = game?;
        let port = welcome.udp_port;
        if port == 0 {
            return None;
        }
        let named = welcome.udp_host.trim();
        let address = if named.is_empty() {
            Some(game)
        } else {
            named
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse()
                .ok()
        };
        if let Some(address) = address {
            return is_allowed(address, game).then(|| (address.to_canonical(), port).into());
        }
        self.next = Some((number, named.to_owned(), port, game));
        self.start();
        None
    }

    /// Nobody waits for an answer any more. The question on its way can't be called back; until it
    /// ends there is no other one.
    pub(crate) fn forget(&mut self) {
        self.next = None;
    }

    /// The number of the session that the question on its way is for.
    #[cfg(test)]
    pub(crate) fn looks_for(&self) -> Option<u64> {
        self.running.as_ref().map(|(number, _)| *number)
    }

    fn start(&mut self) {
        if self.running.is_some() {
            return;
        }
        let Some((number, host, port, game)) = self.next.take() else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        let asked = std::thread::Builder::new()
            .name("mc-voice-dns".to_owned())
            .spawn(move || {
                let _ = sender.send(resolve(&host, port, game));
            });
        if asked.is_ok() {
            self.running = Some((number, receiver));
        }
    }

    /// The answer, once it is there: the session's number and the address.
    pub(crate) fn answer(&mut self) -> Option<(u64, SocketAddr)> {
        let (number, receiver) = self.running.as_ref()?;
        let number = *number;
        let answer = match receiver.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Ok(answer) => answer,
            Err(TryRecvError::Disconnected) => None,
        };
        self.running = None;
        self.start();
        Some((number, answer?))
    }
}

/// Asks the system for a host's address: one of the same kind as the game's, if there is one.
fn resolve(host: &str, port: u16, game: IpAddr) -> Option<SocketAddr> {
    let all: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .ok()?
        .filter(|address| is_allowed(address.ip(), game))
        .collect();
    let like_the_game = |address: &&SocketAddr| address.is_ipv4() == game.to_canonical().is_ipv4();
    all.iter().find(like_the_game).or(all.first()).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Rules;

    fn ip(text: &str) -> IpAddr {
        text.parse().expect("an address")
    }

    #[test]
    fn a_server_in_the_world_cannot_point_into_the_players_network() {
        let world = ip("203.0.113.9");
        for inside in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.1.1",
            "172.20.0.1",
            "169.254.1.1",
            "100.64.0.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:192.168.1.1",
        ] {
            assert!(is_inside(ip(inside)), "{inside}");
            assert!(!is_allowed(ip(inside), world), "{inside}");
            assert!(is_allowed(ip(inside), ip("192.168.7.7")), "{inside}");
            assert!(is_allowed(ip(inside), ip(inside)), "{inside}");
        }
        for nowhere in ["0.0.0.0", "::", "224.0.0.1", "ff02::1", "255.255.255.255"] {
            assert!(!is_allowed(ip(nowhere), ip("127.0.0.1")), "{nowhere}");
        }
        assert!(is_allowed(ip("198.51.100.4"), world));
        assert!(is_allowed(ip("2001:db8::4"), world));
        assert!(is_allowed(ip("::ffff:203.0.113.9"), world));
    }

    fn welcome(host: &str, port: u16) -> Welcome {
        Welcome {
            protocol: 1,
            session: 1,
            key_up: [1; 16],
            key_down: [2; 16],
            udp_port: port,
            udp_host: host.to_owned(),
            transport: 1,
            own_id: 1,
            rules: Rules::default(),
        }
    }

    #[test]
    fn the_address_is_the_games_unless_the_server_names_one() {
        let mut finder = Finder::default();
        let game = Some(ip("203.0.113.9"));
        let mut find = |host: &str, port, game| finder.find(1, &welcome(host, port), game);
        let expected = |text: &str| Some(text.parse::<SocketAddr>().expect("an address"));
        assert_eq!(find("", 25_565, game), expected("203.0.113.9:25565"));
        assert_eq!(find("198.51.100.4", 7, game), expected("198.51.100.4:7"));
        assert_eq!(find("[2001:db8::4]", 7, game), expected("[2001:db8::4]:7"));
        assert_eq!(find("192.168.1.1", 7, game), None);
        assert_eq!(find("", 0, game), None, "no UDP");
        assert_eq!(find("", 7, None), None, "not directly connected");
        assert_eq!(find("198.51.100.4", 7, None), None);
        assert!(finder.answer().is_none());
    }

    #[test]
    fn a_name_is_looked_up_beside_the_voice() {
        let mut finder = Finder::default();
        let game = Some(ip("127.0.0.1"));
        for number in 1..=20 {
            assert_eq!(finder.find(number, &welcome("localhost", 9), game), None);
        }
        // However many are asked for, one runs at a time, and the newest is answered last.
        let start = Instant::now();
        let mut last = None;
        while last.is_none_or(|(number, _)| number != 20) {
            assert!(start.elapsed() < Duration::from_secs(20), "{last:?}");
            if let Some(answer) = finder.answer() {
                last = Some(answer);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let (_, address) = last.expect("an answer");
        assert!(address.ip().is_loopback());
        assert_eq!(address.port(), 9);
        assert!(finder.running.is_none() && finder.next.is_none());
    }
}
