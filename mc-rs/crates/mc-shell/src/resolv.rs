//! The SRV records of a name on Linux: a DNS query of this crate's own to the name servers in
//! `/etc/resolv.conf`, over UDP, and over TCP when a reply comes back truncated.
//!
//! This is how vanilla 1.8.9's lookup (`ServerAddress.getServerAddress`) asks on Linux: through
//! Java's own DNS client (the JNDI `dns:` provider), which reads the same file and sends the same
//! question itself. The `nslookup` program asked before is missing on many systems, and glibc's
//! resolver functions would raise the oldest glibc the client runs on.
//!
//! Java's rules, which this follows:
//! - up to five `nameserver` lines in their order, and the local machine's server without one;
//! - one query id for the whole lookup; each server in turn, waiting a second for its reply, then
//!   each again waiting twice as long (vanilla asks for a single round; the second one rides out a
//!   lost datagram, still inside the address lookup's own limit);
//! - a reply counts only when it answers this query: its id, and the question echoed (the name in
//!   any letter case, the type and the class);
//! - "no such name" ends the lookup; a server that fails or refuses, or whose port is closed, is
//!   not asked again;
//! - a truncated reply is asked again over TCP, starting with the same server, and used as it is
//!   when no server answers there;
//! - the SRV records of class IN in the answer section, in the reply's order. A name is read octet
//!   by octet (as Latin-1), through at most 16 compression pointers, and is at most 255 octets; a
//!   `.` or `\` inside a label is written `\.` or `\\`. The question and authority sections must
//!   be whole; the additional section is not read.

// Built on other systems for its tests only, which need no resolver configuration.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::io::{self, Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

use crate::dns::SrvRecord;

/// The system's resolver configuration.
const RESOLV_CONF: &str = "/etc/resolv.conf";

/// DNS's port.
const DNS_PORT: u16 = 53;

/// The `nameserver` lines read: as many as Java's client reads (glibc's resolver reads three).
const MAX_SERVERS: usize = 5;

/// How long each server's reply is waited for, round by round: Java's client starts at a second
/// and doubles the wait every round.
const ROUNDS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(2)];

/// A DNS message's fixed header (RFC 1035, 4.1.1).
const HEADER_LEN: usize = 12;

/// The record type SRV (RFC 2782).
const TYPE_SRV: u16 = 33;

/// The record class IN.
const CLASS_IN: u16 = 1;

/// The reply code of an answer.
const NO_ERROR: u8 = 0;

/// The reply code "no such name".
const NAME_ERROR: u8 = 3;

/// The longest label.
const MAX_LABEL: u8 = 63;

/// The longest name, counting each label's length octet and the root's.
const MAX_NAME: usize = 255;

/// The compression pointers one name may follow, as in Java's client.
const MAX_POINTERS: usize = 16;

/// The largest DNS message.
const MAX_MESSAGE: usize = 65_535;

/// The SRV records of `name` from the name servers in `/etc/resolv.conf`, in the order of the
/// reply.
pub(crate) fn srv_records(name: &str) -> io::Result<Vec<SrvRecord>> {
    // A file that can't be read counts as one without servers, as it does for Java's client and
    // for glibc.
    let conf = std::fs::read(RESOLV_CONF).unwrap_or_default();
    query_srv(
        name,
        &name_servers(&String::from_utf8_lossy(&conf)),
        &ROUNDS,
    )
}

/// The servers of a resolv.conf: the address after each `nameserver`, up to [`MAX_SERVERS`], or
/// the local machine's when there is none. A line whose first word starts with `#` or `;` is a
/// comment, and so is the rest of a line from such a word on. A value that isn't an IP address
/// (glibc reads addresses only) is passed over.
fn name_servers(conf: &str) -> Vec<SocketAddr> {
    let mut servers = Vec::new();
    for line in conf.lines() {
        let mut words = line.split([' ', '\t']).filter(|word| !word.is_empty());
        if words.next() != Some("nameserver") {
            continue;
        }
        let address = words.next().filter(|word| !word.starts_with(['#', ';']));
        if let Some(server) = address.and_then(server_address) {
            servers.push(server);
            if servers.len() == MAX_SERVERS {
                break;
            }
        }
    }
    if servers.is_empty() {
        servers.push(SocketAddr::from((Ipv4Addr::LOCALHOST, DNS_PORT)));
    }
    servers
}

/// A name server's address: an IPv4 or IPv6 address, the latter with its zone when it has one
/// (`fe80::1%2` or `fe80::1%eth0`: a link-local server, as routers announce them).
fn server_address(text: &str) -> Option<SocketAddr> {
    if let Ok(address) = text.parse::<IpAddr>() {
        return Some(SocketAddr::new(address, DNS_PORT));
    }
    let (address, zone) = text.split_once('%')?;
    let address = address.parse::<Ipv6Addr>().ok()?;
    let scope = zone.parse::<u32>().ok().or_else(|| interface_index(zone))?;
    Some(SocketAddr::V6(SocketAddrV6::new(
        address, DNS_PORT, 0, scope,
    )))
}

/// The number of the network interface called `name` (from sysfs).
fn interface_index(name: &str) -> Option<u32> {
    // An interface's name is one path component.
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        return None;
    }
    let index = std::fs::read_to_string(format!("/sys/class/net/{name}/ifindex")).ok()?;
    index.trim().parse().ok()
}

/// [`srv_records`] asking `servers`, waiting for each as long as `rounds` says, round by round.
fn query_srv(
    name: &str,
    servers: &[SocketAddr],
    rounds: &[Duration],
) -> io::Result<Vec<SrvRecord>> {
    let query = encode_query(query_id(), name)?;
    let mut passed_over = vec![false; servers.len()];
    let mut last_error = None;
    for &wait in rounds {
        for (index, &server) in servers.iter().enumerate() {
            if passed_over[index] {
                continue;
            }
            let reply = match ask_over_udp(server, &query, wait) {
                Ok(Some(reply)) => reply,
                // No reply in time: the next server.
                Ok(None) => continue,
                Err(error) => {
                    // The system was told that nothing listens on the server's port.
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionReset
                    ) {
                        passed_over[index] = true;
                    }
                    last_error = Some(error);
                    continue;
                }
            };
            match reply_code(&reply) {
                NO_ERROR => {
                    let reply = if is_truncated(&reply) {
                        ask_over_tcp(servers, index, &passed_over, &query, wait).unwrap_or(reply)
                    } else {
                        reply
                    };
                    return srv_answers(&reply);
                }
                NAME_ERROR => {
                    return Err(io::Error::new(io::ErrorKind::NotFound, "no such DNS name"));
                }
                code => {
                    passed_over[index] = true;
                    last_error = Some(io::Error::other(format!(
                        "the DNS server answered with reply code {code}"
                    )));
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| {
        io::Error::new(io::ErrorKind::TimedOut, "no DNS server answered in time")
    }))
}

/// The query for the SRV records of `name`, a fully qualified name (a trailing dot changes
/// nothing): a standard query with recursion desired, as Java's client sends it.
///
/// # Errors
///
/// [`io::ErrorKind::InvalidInput`] for a name DNS can't carry or this lookup doesn't send: an empty
/// label, a label over 63 octets or a name over 255, a character outside ASCII (the address lookup
/// asks for none), a NUL (refused on Windows too, where it would cut the name short) or a `\` (an
/// escape in Java's name syntax).
fn encode_query(id: u16, name: &str) -> io::Result<Vec<u8>> {
    let refuse = |why: &str| {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a DNS name this lookup asks for: {why}"),
        ))
    };
    let labels = name.strip_suffix('.').unwrap_or(name);
    if labels.is_empty() {
        return refuse("no label");
    }
    let mut query = Vec::with_capacity(HEADER_LEN + labels.len() + 6);
    query.extend_from_slice(&id.to_be_bytes());
    // Recursion desired; one question.
    query.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    // The root's length octet.
    let mut octets = 1;
    for label in labels.split('.') {
        let Some(length) = u8::try_from(label.len())
            .ok()
            .filter(|length| (1..=MAX_LABEL).contains(length))
        else {
            return refuse("a label of 1 to 63 octets");
        };
        if label
            .bytes()
            .any(|octet| !octet.is_ascii() || octet == 0 || octet == b'\\')
        {
            return refuse("ASCII without NUL or backslash");
        }
        octets += 1 + label.len();
        if octets > MAX_NAME {
            return refuse("at most 255 octets");
        }
        query.push(length);
        query.extend_from_slice(label.as_bytes());
    }
    query.push(0);
    query.extend_from_slice(&TYPE_SRV.to_be_bytes());
    query.extend_from_slice(&CLASS_IN.to_be_bytes());
    Ok(query)
}

/// A fresh query id, unpredictable to anyone off the path (as is the source port the system gives
/// each query's socket).
fn query_id() -> u16 {
    use std::hash::{BuildHasher as _, Hasher as _};
    // std's hash keys are random for each process and step on for each new hasher.
    let hash = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    let [low, high, ..] = hash.to_le_bytes();
    u16::from_le_bytes([low, high])
}

/// Sends `query` to `server` over UDP and waits up to `wait` for its reply: `None` when none
/// comes. Datagrams that don't answer the query are passed over.
fn ask_over_udp(server: SocketAddr, query: &[u8], wait: Duration) -> io::Result<Option<Vec<u8>>> {
    let local = if server.is_ipv4() {
        SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))
    } else {
        SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))
    };
    let socket = UdpSocket::bind(local)?;
    // Connected, the socket receives the server's datagrams only, and hears of a closed port.
    socket.connect(server)?;
    socket.send(query)?;
    let deadline = Instant::now() + wait;
    let mut buffer = vec![0; MAX_MESSAGE];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        socket.set_read_timeout(Some(left))?;
        match socket.recv(&mut buffer) {
            Ok(length) if is_reply_to(&buffer[..length], query) => {
                buffer.truncate(length);
                return Ok(Some(buffer));
            }
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Ok(None);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// The reply to `query` over TCP from the first server that answers it, starting with
/// `servers[first]` and leaving out the ones passed over.
fn ask_over_tcp(
    servers: &[SocketAddr],
    first: usize,
    passed_over: &[bool],
    query: &[u8],
    wait: Duration,
) -> Option<Vec<u8>> {
    (0..servers.len())
        .map(|step| (first + step) % servers.len())
        .filter(|&index| !passed_over[index])
        .find_map(|index| {
            let reply = ask_one_over_tcp(servers[index], query, wait).ok()?;
            (is_reply_to(&reply, query) && reply_code(&reply) == NO_ERROR).then_some(reply)
        })
}

/// One TCP exchange with `server`, each step waiting up to `wait`.
fn ask_one_over_tcp(server: SocketAddr, query: &[u8], wait: Duration) -> io::Result<Vec<u8>> {
    let mut stream = TcpStream::connect_timeout(&server, wait)?;
    stream.set_read_timeout(Some(wait))?;
    stream.set_write_timeout(Some(wait))?;
    // Over TCP a message goes after its length (RFC 1035, 4.2.2).
    let length = u16::try_from(query.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
    let mut message = length.to_be_bytes().to_vec();
    message.extend_from_slice(query);
    stream.write_all(&message)?;
    let mut length = [0; 2];
    stream.read_exact(&mut length)?;
    let mut reply = vec![0; usize::from(u16::from_be_bytes(length))];
    stream.read_exact(&mut reply)?;
    Ok(reply)
}

/// Whether `reply` answers `query`: a response with its id, echoing its one question (the name in
/// any letter case, the type and the class).
fn is_reply_to(reply: &[u8], query: &[u8]) -> bool {
    reply.len() >= query.len()
        && reply[..2] == query[..2]
        && reply[2] & 0x80 != 0
        && reply[4..6] == query[4..6]
        && reply[HEADER_LEN..query.len()].eq_ignore_ascii_case(&query[HEADER_LEN..])
}

/// The reply code of a reply [`is_reply_to`] accepted.
fn reply_code(reply: &[u8]) -> u8 {
    reply[3] & 0x0F
}

/// Whether a reply [`is_reply_to`] accepted was cut short to fit a datagram.
fn is_truncated(reply: &[u8]) -> bool {
    reply[2] & 0x02 != 0
}

/// The SRV records of class IN in `reply`'s answer section, in its order.
fn srv_answers(reply: &[u8]) -> io::Result<Vec<SrvRecord>> {
    let questions = read_u16(reply, 4)?;
    let answers = usize::from(read_u16(reply, 6)?);
    let authorities = usize::from(read_u16(reply, 8)?);
    let mut at = HEADER_LEN;
    for _ in 0..questions {
        // The name, its type and its class.
        at = read_name(reply, at)?.1 + 4;
        if at > reply.len() {
            return Err(corrupt());
        }
    }
    let mut records = Vec::new();
    for index in 0..answers + authorities {
        let record = read_record(reply, at)?;
        at = record.end;
        if index < answers && record.kind == TYPE_SRV && record.class == CLASS_IN {
            records.push(read_srv(reply, &record)?);
        }
    }
    Ok(records)
}

/// A resource record's type and class, and where its data lies in the message.
struct Record {
    kind: u16,
    class: u16,
    data: usize,
    end: usize,
}

/// The resource record at `at` in `message`.
fn read_record(message: &[u8], at: usize) -> io::Result<Record> {
    let at = read_name(message, at)?.1;
    let data = at + 10;
    let end = data + usize::from(read_u16(message, at + 8)?);
    if end > message.len() {
        return Err(corrupt());
    }
    Ok(Record {
        kind: read_u16(message, at)?,
        class: read_u16(message, at + 2)?,
        data,
        end,
    })
}

/// An SRV record's data: priority, weight, port and target (RFC 2782).
fn read_srv(message: &[u8], record: &Record) -> io::Result<SrvRecord> {
    if record.end - record.data < 6 {
        return Err(corrupt());
    }
    Ok(SrvRecord {
        priority: read_u16(message, record.data)?,
        weight: read_u16(message, record.data + 2)?,
        port: read_u16(message, record.data + 4)?,
        target: read_name(message, record.data + 6)?.0,
    })
}

/// The name at `at` in `message`, written as Java's client writes it without its root's dot
/// (empty for the root itself), and where the name ends there.
fn read_name(message: &[u8], mut at: usize) -> io::Result<(String, usize)> {
    let mut text = String::new();
    // The root's length octet.
    let mut octets = 1;
    let mut pointers = 0;
    let mut end = None;
    loop {
        let length = *message.get(at).ok_or_else(corrupt)?;
        match length {
            0 => return Ok((text, end.unwrap_or(at + 1))),
            1..=MAX_LABEL => {
                let label = message
                    .get(at + 1..at + 1 + usize::from(length))
                    .ok_or_else(corrupt)?;
                octets += 1 + label.len();
                if octets > MAX_NAME {
                    return Err(corrupt());
                }
                if !text.is_empty() {
                    text.push('.');
                }
                for &octet in label {
                    if octet == b'.' || octet == b'\\' {
                        text.push('\\');
                    }
                    text.push(char::from(octet));
                }
                at += 1 + label.len();
            }
            _ if length & 0xC0 == 0xC0 => {
                pointers += 1;
                if pointers > MAX_POINTERS {
                    return Err(corrupt());
                }
                let low = *message.get(at + 1).ok_or_else(corrupt)?;
                end.get_or_insert(at + 2);
                at = usize::from(u16::from_be_bytes([length & 0x3F, low]));
            }
            // The two other label types (top bits 01 and 10), which no answer uses.
            _ => return Err(corrupt()),
        }
    }
}

/// The 16-bit number at `at` in `message`.
fn read_u16(message: &[u8], at: usize) -> io::Result<u16> {
    match message.get(at..at + 2) {
        Some(&[high, low]) => Ok(u16::from_be_bytes([high, low])),
        _ => Err(corrupt()),
    }
}

/// The error for a reply that can't be read.
fn corrupt() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "a corrupt DNS reply")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    /// The name the transport tests ask for.
    const NAME: &str = "_minecraft._tcp.example.test";

    /// Short waits for the transport tests, in the proportion of [`ROUNDS`].
    const FAST: [Duration; 2] = [Duration::from_millis(200), Duration::from_millis(400)];

    /// A name in DNS's wire form.
    fn wire(name: &str) -> Vec<u8> {
        let mut wire = Vec::new();
        for label in name.split('.').filter(|label| !label.is_empty()) {
            wire.push(u8::try_from(label.len()).unwrap());
            wire.extend_from_slice(label.as_bytes());
        }
        wire.push(0);
        wire
    }

    /// An SRV record's data.
    fn srv(priority: u16, weight: u16, port: u16, target: &[u8]) -> Vec<u8> {
        let mut data = Vec::new();
        for value in [priority, weight, port] {
            data.extend_from_slice(&value.to_be_bytes());
        }
        data.extend_from_slice(target);
        data
    }

    /// A resource record named by a pointer to the question's name.
    fn record(kind: u16, class: u16, data: &[u8]) -> Vec<u8> {
        let mut record = vec![0xC0, 0x0C];
        record.extend_from_slice(&kind.to_be_bytes());
        record.extend_from_slice(&class.to_be_bytes());
        record.extend_from_slice(&300_u32.to_be_bytes());
        record.extend_from_slice(&u16::try_from(data.len()).unwrap().to_be_bytes());
        record.extend_from_slice(data);
        record
    }

    /// The reply to `query` with reply code `code` and these answer records.
    fn reply(query: &[u8], code: u8, answers: &[Vec<u8>]) -> Vec<u8> {
        let mut reply = query.to_vec();
        // A response; recursion available.
        reply[2] |= 0x80;
        reply[3] = 0x80 | code;
        reply[6..8].copy_from_slice(&u16::try_from(answers.len()).unwrap().to_be_bytes());
        for answer in answers {
            reply.extend_from_slice(answer);
        }
        reply
    }

    /// The reply to `query` with one SRV record: [`expected`].
    fn answer(query: &[u8]) -> Vec<u8> {
        let data = srv(0, 5, 25_570, &wire("mc.example.test"));
        reply(query, NO_ERROR, &[record(TYPE_SRV, CLASS_IN, &data)])
    }

    /// The record of [`answer`].
    fn expected() -> SrvRecord {
        SrvRecord {
            priority: 0,
            weight: 5,
            port: 25_570,
            target: "mc.example.test".to_owned(),
        }
    }

    /// Marks `reply` as cut short to fit a datagram.
    fn truncated(mut reply: Vec<u8>) -> Vec<u8> {
        reply[2] |= 0x02;
        reply
    }

    /// A DNS server on the loopback: `respond` gets each query with its number (from 0) and gives
    /// the datagrams to send back.
    struct FakeServer {
        address: SocketAddr,
        queries: Arc<Mutex<Vec<Vec<u8>>>>,
        stop: Arc<AtomicBool>,
        /// The server's own socket: at the end it wakes the thread, which waits for a datagram.
        waker: UdpSocket,
        thread: Option<JoinHandle<()>>,
    }

    impl FakeServer {
        fn start(respond: impl FnMut(usize, &[u8]) -> Vec<Vec<u8>> + Send + 'static) -> Self {
            Self::on(UdpSocket::bind("127.0.0.1:0").unwrap(), respond)
        }

        fn on(
            socket: UdpSocket,
            mut respond: impl FnMut(usize, &[u8]) -> Vec<Vec<u8>> + Send + 'static,
        ) -> Self {
            // No read timeout: Windows loses a datagram that arrives while a timed receive is
            // given up, and the query would then look as if it had never been asked.
            socket.set_read_timeout(None).unwrap();
            let waker = socket.try_clone().unwrap();
            let address = socket.local_addr().unwrap();
            let queries = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let thread = {
                let (queries, stop) = (queries.clone(), stop.clone());
                std::thread::spawn(move || {
                    let mut buffer = [0; 512];
                    loop {
                        let received = socket.recv_from(&mut buffer);
                        if stop.load(Ordering::SeqCst) {
                            break;
                        }
                        let Ok((length, from)) = received else {
                            continue;
                        };
                        let query = buffer[..length].to_vec();
                        let number = {
                            let mut queries = queries.lock().unwrap();
                            queries.push(query.clone());
                            queries.len() - 1
                        };
                        for datagram in respond(number, &query) {
                            let _ = socket.send_to(&datagram, from);
                        }
                    }
                })
            };
            Self {
                address,
                queries,
                stop,
                waker,
                thread: Some(thread),
            }
        }

        fn queries(&self) -> Vec<Vec<u8>> {
            self.queries.lock().unwrap().clone()
        }
    }

    impl Drop for FakeServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let Some(thread) = self.thread.take() else {
                return;
            };
            // Until it has noticed: a datagram can be lost on a busy system.
            while !thread.is_finished() {
                let _ = self.waker.send_to(&[], self.address);
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = thread.join();
        }
    }

    #[test]
    fn the_name_servers_are_read_as_javas_client_reads_them() {
        let conf = "\
# Generated by NetworkManager
search lan
nameserver 192.168.1.1
;nameserver 10.0.0.1
#nameserver 10.0.0.2
nameserver\t2001:db8::53   # the router
  nameserver 192.0.2.9
nameserver fe80::1%7
nameserver not-an-address
nameserver
nameserver ;10.0.0.3
options edns0 trust-ad
nameserver 198.51.100.1
nameserver 203.0.113.8
";
        let servers: Vec<String> = name_servers(conf).iter().map(ToString::to_string).collect();
        assert_eq!(
            servers,
            [
                "192.168.1.1:53",
                "[2001:db8::53]:53",
                "192.0.2.9:53",
                "[fe80::1%7]:53",
                "198.51.100.1:53",
            ]
        );
    }

    #[test]
    fn without_a_name_server_the_local_machines_is_asked() {
        for conf in [
            "",
            "# nothing\nsearch example.test\n",
            "nameserver nowhere\n",
        ] {
            assert_eq!(
                name_servers(conf),
                [SocketAddr::from((Ipv4Addr::LOCALHOST, DNS_PORT))],
                "{conf:?}"
            );
        }
    }

    #[test]
    fn a_link_local_server_keeps_its_zone() {
        let zoned = |scope| {
            Some(SocketAddr::V6(SocketAddrV6::new(
                "fe80::1".parse().unwrap(),
                DNS_PORT,
                0,
                scope,
            )))
        };
        assert_eq!(server_address("fe80::1%3"), zoned(3));
        assert_eq!(server_address("fe80::1%no/such"), None);
        assert_eq!(server_address("fe80::1%"), None);
        assert_eq!(server_address("192.0.2.1%3"), None);
        // The loopback interface is the first one on Linux.
        #[cfg(target_os = "linux")]
        assert_eq!(server_address("fe80::1%lo"), zoned(1));
    }

    #[test]
    fn the_query_asks_for_the_srv_records_of_the_name_as_given() {
        let query = encode_query(0xBEEF, "_minecraft._tcp.Example.test").unwrap();
        let mut expected = vec![0xBE, 0xEF, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
        expected.extend_from_slice(b"\x0a_minecraft\x04_tcp\x07Example\x04test\x00");
        expected.extend_from_slice(&[0, 33, 0, 1]);
        assert_eq!(query, expected);
        assert_eq!(
            encode_query(0xBEEF, "_minecraft._tcp.Example.test.").unwrap(),
            expected,
            "a trailing dot changes nothing"
        );
    }

    #[test]
    fn a_name_dns_cant_carry_is_refused_before_anything_is_sent() {
        let long_label = format!("{}.test", "a".repeat(64));
        let long_name = format!("{}test", "abcdefghi.".repeat(25));
        for name in [
            "",
            ".",
            "a..test",
            ".a.test",
            &long_label,
            &long_name,
            "caf\u{e9}.test",
            "a\0b.test",
            "a\\.b.test",
        ] {
            let error = encode_query(1, name).expect_err(name);
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{name:?}");
        }
        // The longest name there is: 255 octets with the length octets and the root's.
        let longest = [
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(61),
        ]
        .join(".");
        assert!(encode_query(1, &longest).is_ok());
        assert!(encode_query(1, &format!("{longest}e")).is_err());
    }

    #[test]
    fn the_srv_records_come_in_the_replys_order() {
        let query = encode_query(7, NAME).unwrap();
        // A CNAME on the way, an SRV record of another class, then two SRV records: the second
        // with the better priority and weight, which an RFC 2782 client would take first.
        let reply = reply(
            &query,
            NO_ERROR,
            &[
                record(5, CLASS_IN, &wire("alias.example.test")),
                record(TYPE_SRV, 3, &srv(0, 0, 1, &wire("chaos.example.test"))),
                record(
                    TYPE_SRV,
                    CLASS_IN,
                    &srv(20, 0, 25_570, &wire("first.example.test")),
                ),
                record(TYPE_SRV, CLASS_IN, &srv(0, 100, 25_571, &[0xC0, 0x0C])),
            ],
        );
        let record = |priority, weight, port, target: &str| SrvRecord {
            priority,
            weight,
            port,
            target: target.to_owned(),
        };
        assert_eq!(
            srv_answers(&reply).unwrap(),
            [
                record(20, 0, 25_570, "first.example.test"),
                record(0, 100, 25_571, NAME),
            ]
        );
    }

    #[test]
    fn names_are_written_as_javas_client_writes_them() {
        let query = encode_query(7, NAME).unwrap();
        // One label holding a dot, a backslash and the octet 0xE9 (Latin-1's e acute).
        let mut odd = vec![5, b'M', b'C', b'.', b'\\', 0xE9];
        odd.extend_from_slice(&wire("example.test"));
        let reply = reply(
            &query,
            NO_ERROR,
            &[
                // The root: "not available here".
                record(TYPE_SRV, CLASS_IN, &srv(0, 0, 25_565, &[0])),
                record(TYPE_SRV, CLASS_IN, &srv(0, 0, 25_565, &odd)),
            ],
        );
        let targets: Vec<String> = srv_answers(&reply)
            .unwrap()
            .into_iter()
            .map(|record| record.target)
            .collect();
        assert_eq!(targets, ["", "MC\\.\\\\\u{e9}.example.test"]);
    }

    /// A reply whose one SRV target is `hops` compression pointers in a row, the last pointing at
    /// the question's name.
    fn pointer_chain(query: &[u8], hops: usize) -> Vec<u8> {
        let mut message = reply(query, NO_ERROR, &[]);
        // After the record's own name, type, class, time to live, length and the SRV numbers.
        let first = message.len() + 12 + 6;
        let mut target = Vec::new();
        for hop in 0..hops {
            let next = if hop + 1 == hops {
                HEADER_LEN
            } else {
                first + 2 * (hop + 1)
            };
            target.extend_from_slice(&(0xC000 | u16::try_from(next).unwrap()).to_be_bytes());
        }
        message.extend_from_slice(&record(TYPE_SRV, CLASS_IN, &srv(0, 0, 25_565, &target)));
        message[6..8].copy_from_slice(&1_u16.to_be_bytes());
        message
    }

    #[test]
    fn a_name_follows_at_most_sixteen_pointers() {
        let query = encode_query(7, NAME).unwrap();
        assert_eq!(
            srv_answers(&pointer_chain(&query, 16)).unwrap()[0].target,
            NAME
        );
        let error = srv_answers(&pointer_chain(&query, 17)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_corrupt_reply_is_an_error() {
        let query = encode_query(7, NAME).unwrap();
        let good = record(
            TYPE_SRV,
            CLASS_IN,
            &srv(0, 0, 25_565, &wire("mc.example.test")),
        );
        let answered = |records: &[Vec<u8>]| reply(&query, NO_ERROR, records);
        let answered_well = || answered(std::slice::from_ref(&good));

        let mut cut = answered_well();
        cut.truncate(cut.len() - 3);
        let mut long_data = answered_well();
        let length_at = long_data.len() - good.len() + 10;
        long_data[length_at..length_at + 2].copy_from_slice(&200_u16.to_be_bytes());
        let label_type = answered(&[record(TYPE_SRV, CLASS_IN, &srv(0, 0, 1, &[0x41, b'a', 0]))]);
        let too_long = {
            let label = [&[63_u8][..], &[b'a'; 63]].concat();
            let mut name = label.repeat(4);
            name.push(0);
            answered(&[record(TYPE_SRV, CLASS_IN, &srv(0, 0, 1, &name))])
        };
        let short_srv = answered(&[record(TYPE_SRV, CLASS_IN, &[0, 0, 0])]);
        let mut two_questions = answered_well();
        two_questions[5] = 2;
        let mut broken_authority = answered_well();
        broken_authority[9] = 1;
        broken_authority.extend_from_slice(&[0xC0]);
        for (what, broken) in [
            ("shorter than its header", query[..10].to_vec()),
            ("cut inside a record", cut),
            ("data past the end", long_data),
            ("a label of another type", label_type),
            ("a name of 257 octets", too_long),
            ("SRV data without its numbers", short_srv),
            ("a question that isn't there", two_questions),
            ("a broken authority record", broken_authority),
        ] {
            let error = srv_answers(&broken).expect_err(what);
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{what}");
        }

        // The additional section isn't read.
        let mut additional = answered_well();
        additional[11] = 1;
        additional.extend_from_slice(&[0xFF, 0xFF]);
        assert_eq!(srv_answers(&additional).unwrap().len(), 1);
    }

    #[test]
    fn a_reply_counts_only_when_it_answers_this_query() {
        let query = encode_query(0x1234, NAME).unwrap();
        let good = answer(&query);
        assert!(is_reply_to(&good, &query));
        let mut shouting = good.clone();
        shouting[HEADER_LEN + 1..HEADER_LEN + 11].make_ascii_uppercase();
        assert!(
            is_reply_to(&shouting, &query),
            "names match in any letter case"
        );

        let changed = |at: usize, value: u8| {
            let mut reply = good.clone();
            reply[at] = value;
            reply
        };
        // The first letter of "example".
        let name_at = HEADER_LEN + 1 + 10 + 1 + 4 + 1;
        for (what, reply) in [
            ("another id", changed(1, 0x35)),
            ("the query itself", changed(2, 0x01)),
            ("two questions", changed(5, 2)),
            ("another name", changed(name_at, b'x')),
            ("another type", changed(query.len() - 3, 1)),
            ("another class", changed(query.len() - 1, 3)),
            ("too short", good[..query.len() - 1].to_vec()),
        ] {
            assert!(!is_reply_to(&reply, &query), "{what}");
        }
    }

    #[test]
    fn a_server_answers_over_udp() {
        let server = FakeServer::start(|_, query| vec![answer(query)]);
        assert_eq!(
            query_srv(NAME, &[server.address], &FAST).unwrap(),
            [expected()]
        );
        let queries = server.queries();
        assert_eq!(queries.len(), 1);
        assert_eq!(queries[0][2..], encode_query(0, NAME).unwrap()[2..]);
    }

    #[test]
    fn a_silent_server_is_passed_over_for_the_next() {
        let silent = FakeServer::start(|_, _| Vec::new());
        let answering = FakeServer::start(|_, query| vec![answer(query)]);
        let started = Instant::now();
        let records = query_srv(NAME, &[silent.address, answering.address], &FAST).unwrap();
        assert_eq!(records, [expected()]);
        assert!(started.elapsed() >= FAST[0], "{:?}", started.elapsed());
        assert_eq!((silent.queries().len(), answering.queries().len()), (1, 1));
    }

    #[test]
    fn a_lost_query_is_asked_again_in_the_next_round() {
        let server = FakeServer::start(|number, query| {
            if number == 0 {
                Vec::new()
            } else {
                vec![answer(query)]
            }
        });
        assert_eq!(
            query_srv(NAME, &[server.address], &FAST).unwrap(),
            [expected()]
        );
        let queries = server.queries();
        assert_eq!(queries.len(), 2);
        assert_eq!(queries[0], queries[1], "the same query, id and all");
    }

    #[test]
    fn no_such_name_ends_the_lookup() {
        let first = FakeServer::start(|_, query| vec![reply(query, NAME_ERROR, &[])]);
        let second = FakeServer::start(|_, query| vec![answer(query)]);
        let error = query_srv(NAME, &[first.address, second.address], &FAST).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(second.queries().is_empty());
    }

    #[test]
    fn a_server_that_fails_or_refuses_is_not_asked_again() {
        let failing = FakeServer::start(|_, query| vec![reply(query, 2, &[])]);
        let refusing = FakeServer::start(|_, query| vec![reply(query, 5, &[])]);
        let silent = FakeServer::start(|_, _| Vec::new());
        let servers = [failing.address, refusing.address, silent.address];
        let error = query_srv(NAME, &servers, &FAST).unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::NotFound);
        let asked = [&failing, &refusing, &silent].map(|server| server.queries().len());
        assert_eq!(asked, [1, 1, 2]);

        // With an answer behind them, no time is lost on them.
        let answering = FakeServer::start(|_, query| vec![answer(query)]);
        let started = Instant::now();
        let servers = [failing.address, refusing.address, answering.address];
        assert_eq!(query_srv(NAME, &servers, &FAST).unwrap(), [expected()]);
        assert!(started.elapsed() < FAST[0], "{:?}", started.elapsed());
    }

    #[test]
    fn datagrams_that_dont_answer_the_query_are_passed_over() {
        let server = FakeServer::start(|_, query| {
            let mut stranger = answer(query);
            stranger[1] ^= 0xFF;
            vec![stranger, query.to_vec(), answer(query)]
        });
        assert_eq!(
            query_srv(NAME, &[server.address], &FAST).unwrap(),
            [expected()]
        );
        assert_eq!(server.queries().len(), 1);
    }

    #[test]
    fn nothing_answering_is_a_timeout_after_every_round() {
        let first = FakeServer::start(|_, _| Vec::new());
        let second = FakeServer::start(|_, _| Vec::new());
        let started = Instant::now();
        let error = query_srv(NAME, &[first.address, second.address], &FAST).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() >= (FAST[0] + FAST[1]) * 2);
        assert_eq!((first.queries().len(), second.queries().len()), (2, 2));
    }

    #[test]
    fn a_closed_port_is_left_for_the_next_server() {
        // A port that was just free: nothing listens on it.
        let closed = UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let answering = FakeServer::start(|_, query| vec![answer(query)]);
        let started = Instant::now();
        assert_eq!(
            query_srv(NAME, &[closed, answering.address], &FAST).unwrap(),
            [expected()]
        );
        // Linux reports a closed loopback port at once.
        #[cfg(target_os = "linux")]
        assert!(started.elapsed() < FAST[0], "{:?}", started.elapsed());
        let _ = started;
    }

    /// A UDP socket and a TCP listener on the same loopback port.
    ///
    /// The system picks the TCP port: Windows can hold whole ranges of TCP ports back (Hyper-V
    /// and others reserve them), where binding a port that UDP was given is refused (WSAEACCES).
    /// Ports that UDP can't have stay taken until the end, so every try gets another one.
    fn udp_and_tcp() -> (UdpSocket, TcpListener) {
        let mut taken = Vec::new();
        for _ in 0..20 {
            let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
            if let Ok(udp) = UdpSocket::bind(tcp.local_addr().unwrap()) {
                return (udp, tcp);
            }
            taken.push(tcp);
        }
        panic!("no loopback port free for both UDP and TCP");
    }

    /// Serves one TCP query on `listener` (for up to five seconds) with `respond`'s reply, and
    /// gives the query back.
    fn serve_tcp_once(
        listener: TcpListener,
        respond: fn(&[u8]) -> Vec<u8>,
    ) -> JoinHandle<Option<Vec<u8>>> {
        std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => return None,
                }
            };
            stream.set_nonblocking(false).unwrap();
            let mut length = [0; 2];
            stream.read_exact(&mut length).unwrap();
            let mut query = vec![0; usize::from(u16::from_be_bytes(length))];
            stream.read_exact(&mut query).unwrap();
            let reply = respond(&query);
            let mut message = u16::try_from(reply.len()).unwrap().to_be_bytes().to_vec();
            message.extend_from_slice(&reply);
            stream.write_all(&message).unwrap();
            Some(query)
        })
    }

    #[test]
    fn a_truncated_reply_is_asked_again_over_tcp() {
        let (udp, tcp) = udp_and_tcp();
        let server = FakeServer::on(udp, |_, query| vec![truncated(reply(query, NO_ERROR, &[]))]);
        let over_tcp = serve_tcp_once(tcp, answer);
        assert_eq!(
            query_srv(NAME, &[server.address], &FAST).unwrap(),
            [expected()]
        );
        let tcp_query = over_tcp.join().unwrap().expect("asked over TCP");
        assert_eq!(tcp_query, server.queries()[0], "the same query");
    }

    #[test]
    fn a_truncated_reply_is_used_as_it_is_when_tcp_doesnt_answer() {
        let server = FakeServer::start(|_, query| vec![truncated(answer(query))]);
        assert_eq!(
            query_srv(NAME, &[server.address], &FAST).unwrap(),
            [expected()]
        );
    }
}
