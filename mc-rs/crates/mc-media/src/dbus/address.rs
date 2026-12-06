//! Where the session bus is: the `DBUS_SESSION_BUS_ADDRESS` variable, read after the D-Bus
//! Specification's "Server Addresses", or, when that is not set, `$XDG_RUNTIME_DIR/bus` (where
//! libdbus, GLib and sd-bus look too).
//!
//! Only local Unix sockets are used. A `tcp:` address, or any other transport, is skipped, so this
//! client never opens a network connection.

/// A Unix socket to try.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BusAddress {
    /// A socket file.
    Path(Vec<u8>),
    /// A Linux abstract socket name (without its leading nul byte).
    Abstract(Vec<u8>),
}

/// The addresses to try, in order: those in `variable` (the value of
/// `DBUS_SESSION_BUS_ADDRESS`) when it is set and not empty, else `<runtime_dir>/bus` when
/// `runtime_dir` (the value of `XDG_RUNTIME_DIR`) is an absolute path.
pub(crate) fn session(variable: Option<&str>, runtime_dir: Option<&[u8]>) -> Vec<BusAddress> {
    match variable {
        Some(text) if !text.trim().is_empty() => parse(text),
        _ => runtime_dir
            .filter(|dir| dir.starts_with(b"/"))
            .map(|dir| {
                let mut path = dir.to_vec();
                if !path.ends_with(b"/") {
                    path.push(b'/');
                }
                path.extend_from_slice(b"bus");
                vec![BusAddress::Path(path)]
            })
            .unwrap_or_default(),
    }
}

/// The usable entries of an address list (entries separated by `;`), in order.
pub(crate) fn parse(text: &str) -> Vec<BusAddress> {
    text.split(';').filter_map(parse_entry).collect()
}

/// One `transport:key=value,...` entry, if it names a Unix socket a client can connect to.
fn parse_entry(entry: &str) -> Option<BusAddress> {
    let (transport, pairs) = entry.trim().split_once(':')?;
    if transport != "unix" {
        return None;
    }
    let (mut path, mut abstract_name) = (None, None);
    for pair in pairs.split(',').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=')?;
        let value = unescape(value)?;
        match key {
            "path" => path = Some(value),
            "abstract" => abstract_name = Some(value),
            // These only make sense for a server that listens.
            "dir" | "tmpdir" | "runtime" => return None,
            // `guid` and keys this client does not know.
            _ => {}
        }
    }
    match (path, abstract_name) {
        (Some(path), None) if path.starts_with(b"/") && !path.contains(&0) => {
            Some(BusAddress::Path(path))
        }
        (None, Some(name)) if !name.is_empty() => Some(BusAddress::Abstract(name)),
        _ => None,
    }
}

/// A value with its `%XX` escapes resolved; `None` for a broken escape.
fn unescape(value: &str) -> Option<Vec<u8>> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        if byte == b'%' {
            let digits = bytes.get(at + 1..at + 3)?;
            if !digits.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            let text = std::str::from_utf8(digits).ok()?;
            out.push(u8::from_str_radix(text, 16).ok()?);
            at += 3;
        } else {
            out.push(byte);
            at += 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> BusAddress {
        BusAddress::Path(text.as_bytes().to_vec())
    }

    #[test]
    fn the_usual_addresses_parse() {
        assert_eq!(
            parse("unix:path=/run/user/1000/bus"),
            [path("/run/user/1000/bus")]
        );
        assert_eq!(
            parse("unix:abstract=/tmp/dbus-AbC123,guid=0123456789abcdef0123456789abcdef"),
            [BusAddress::Abstract(b"/tmp/dbus-AbC123".to_vec())]
        );
        assert_eq!(
            parse("unix:guid=00ff,path=/tmp/a%20b%2cc"),
            [path("/tmp/a b,c")],
            "escapes and key order"
        );
    }

    #[test]
    fn only_unix_sockets_a_client_can_reach_are_kept_in_order() {
        let list = "tcp:host=example.org,port=1234;unix:tmpdir=/tmp;\
                    unix:path=/first;nonce-tcp:host=a;unix:abstract=second;unixexec:path=sh;\
                    unix:runtime=yes;autolaunch:;unix:path=relative;unix:;unix:path=/x,abstract=y";
        assert_eq!(
            parse(list),
            [path("/first"), BusAddress::Abstract(b"second".to_vec())]
        );
        assert!(parse("").is_empty());
        assert!(parse("garbage").is_empty());
        assert!(parse("unix:path").is_empty(), "a key without a value");
    }

    #[test]
    fn broken_escapes_drop_the_entry() {
        assert!(parse("unix:path=/a%2").is_empty());
        assert!(parse("unix:path=/a%zz").is_empty());
        assert!(
            parse("unix:path=/a%+f").is_empty(),
            "a sign is not a hex digit"
        );
        assert!(
            parse("unix:path=/a%00b").is_empty(),
            "a nul cannot be in a path"
        );
        assert_eq!(parse("unix:path=/a%7E"), [path("/a~")]);
    }

    #[test]
    fn the_runtime_directory_is_the_fallback_only_without_the_variable() {
        assert_eq!(
            session(None, Some(b"/run/user/1000")),
            [path("/run/user/1000/bus")]
        );
        assert_eq!(
            session(Some(""), Some(b"/run/user/1000/")),
            [path("/run/user/1000/bus")]
        );
        assert_eq!(
            session(Some("unix:path=/elsewhere"), Some(b"/run/user/1000")),
            [path("/elsewhere")]
        );
        assert!(
            session(Some("tcp:host=a,port=1"), Some(b"/run/user/1000")).is_empty(),
            "a set variable is used as it is, as libdbus does"
        );
        assert!(session(None, Some(b"relative")).is_empty());
        assert!(session(None, None).is_empty());
    }
}
