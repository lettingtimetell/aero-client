//! The check authlib's `isWhitelistedDomain` makes of a texture URL: `new java.net.URI(url)`
//! must parse it, and its host must end in `.minecraft.net` or `.mojang.com`.
//!
//! This follows RFC 2396's grammar for a URI reference, which `java.net.URI` implements, with
//! the deviations its documentation lists: an empty authority is allowed before a path, a
//! query or a fragment, and so is an empty relative path; each part of an IPv4 address is at
//! most 255; a host name of a single label may start with a digit; and non-ASCII characters
//! that are neither controls nor spaces may appear wherever an escaped octet may. A port must
//! also fit in an `int`, or the authority is not server-based.
//!
//! Section numbers below are RFC 2396's. URLs are Java strings, and each UTF-16 unit is one
//! character.

/// What `isWhitelistedDomain` makes of a URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Url {
    /// The host ends in `.minecraft.net` or `.mojang.com`: the texture passes.
    Whitelisted,
    /// Any other host: `getTextures` returns an empty map.
    OtherHost,
    /// A URI without a host: no authority, an empty one, or a registry-based one.
    /// `getTextures` throws a `NullPointerException`.
    NoHost,
    /// Not a URI: `java.net.URI` throws, and `getTextures` throws an
    /// `IllegalArgumentException`.
    Invalid,
    /// An authority with a `[`, such as an IPv6 address. Its host is never whitelisted, but
    /// whether vanilla returns an empty map or throws is not worked out here.
    Unread,
}

/// The domains authlib 1.5.21 takes textures from.
const WHITELISTED: [&str; 2] = [".minecraft.net", ".mojang.com"];

// The characters each component allows besides letters, digits, the marks `-_.!~*'()`,
// escaped octets and the non-ASCII characters of `is_other`.
/// Section 3.2.2's `userinfo`.
const USERINFO: &[u8] = b";:&=+$,";
/// Section 3.2.1's `reg_name`.
const REG_NAME: &[u8] = b"$,;:@&=+";
/// Section 3.3: `pchar`, plus `;` before a parameter and `/` between segments.
const PATH: &[u8] = b":@&=+$,;/";
/// Section 2's `uric`, for an opaque part, a query and a fragment: everything `reserved`,
/// including the square brackets that RFC 2732 adds to it.
const URIC: &[u8] = b";/?:@&=+$,[]";

impl Url {
    /// Classifies a texture URL as `isWhitelistedDomain` would.
    pub(super) fn of(url: &[u16]) -> Self {
        // Section 4.1: a fragment follows the first `#`.
        let (url, fragment) = split(url, b'#');
        let fragment_is_legal = fragment.is_none_or(|fragment| legal(fragment, URIC));

        // Section 3.1: a colon before any `/` or `?` ends a scheme. The first segment of a
        // relative path holds no colon, so what comes before such a colon must be a scheme.
        let scheme_end = url
            .iter()
            .position(|&c| is(c, b':') || is(c, b'/') || is(c, b'?'))
            .filter(|&end| is(url[end], b':'));
        let hierarchical = match scheme_end {
            Some(end) => {
                if !is_scheme(&url[..end]) {
                    return Url::Invalid;
                }
                let rest = &url[end + 1..];
                if !rest.first().is_some_and(|&c| is(c, b'/')) {
                    // An opaque part, such as a `mailto:` address, names no host. It is never
                    // empty.
                    return if !rest.is_empty() && legal(rest, URIC) && fragment_is_legal {
                        Url::NoHost
                    } else {
                        Url::Invalid
                    };
                }
                rest
            }
            None => url,
        };

        // Section 3: `//` and an authority, then a path and a query. Without an authority,
        // there is no host.
        let mut answer = Url::NoHost;
        let mut rest = hierarchical;
        if let Some(after) = hierarchical.strip_prefix(&[u16::from(b'/'); 2]) {
            let end = after
                .iter()
                .position(|&c| is(c, b'/') || is(c, b'?'))
                .unwrap_or(after.len());
            let authority = &after[..end];
            rest = &after[end..];
            if authority.contains(&u16::from(b'[')) {
                return Url::Unread;
            }
            if !authority.is_empty() {
                answer = authority_answer(authority);
            } else if rest.is_empty() && fragment.is_none() {
                // An empty authority needs a path, a query or a fragment after it.
                return Url::Invalid;
            }
        }
        let (path, query) = split(rest, b'?');
        let legal_rest =
            legal(path, PATH) && query.is_none_or(|query| legal(query, URIC)) && fragment_is_legal;
        if legal_rest {
            answer
        } else {
            Url::Invalid
        }
    }
}

/// Section 3.2: an authority that parses as `[userinfo "@"] host [":" port]` is server-based
/// and has a host. Any other is registry-based, which leaves the URI without a host, or is not
/// valid at all.
fn authority_answer(authority: &[u16]) -> Url {
    match server_host(authority) {
        Some(host)
            if WHITELISTED
                .iter()
                .any(|suffix| super::ends_with_ascii(host, suffix)) =>
        {
            Url::Whitelisted
        }
        Some(_) => Url::OtherHost,
        None if legal(authority, REG_NAME) => Url::NoHost,
        None => Url::Invalid,
    }
}

/// Section 3.2.2: the host of a server-based authority, or `None` if the authority is not one.
/// No part of it may hold an `@` but the one that ends the user info.
fn server_host(authority: &[u16]) -> Option<&[u16]> {
    let (userinfo, host_and_port) = match split(authority, b'@') {
        (userinfo, Some(host_and_port)) => (userinfo, host_and_port),
        (host_and_port, None) => (&[][..], host_and_port),
    };
    let (host, port) = split(host_and_port, b':');
    let server = legal(userinfo, USERINFO)
        && port.is_none_or(is_port)
        && (is_ipv4_address(host) || is_hostname(host));
    server.then_some(host)
}

/// Section 3.2.2's `port`: decimal digits, perhaps none, here with a value that fits in an
/// `int`.
fn is_port(port: &[u16]) -> bool {
    port.iter()
        .try_fold(0_i32, |value, &c| {
            let digit = ascii(c).filter(u8::is_ascii_digit)?;
            value.checked_mul(10)?.checked_add(i32::from(digit - b'0'))
        })
        .is_some()
}

/// Section 3.2.2's `IPv4address`, with each of the four parts at most 255. (The documentation
/// of `java.net.URI` also limits a part to three digits, but Java 8 takes more leading zeros,
/// as in `0255`.)
fn is_ipv4_address(host: &[u16]) -> bool {
    let parts: Vec<&[u16]> = host.split(|&c| is(c, b'.')).collect();
    parts.len() == 4
        && parts.iter().all(|part| {
            !part.is_empty()
                && part
                    .iter()
                    .try_fold(0_u32, |value, &c| {
                        let digit = ascii(c).filter(u8::is_ascii_digit)?;
                        Some(
                            value
                                .saturating_mul(10)
                                .saturating_add(u32::from(digit - b'0')),
                        )
                    })
                    .is_some_and(|value| value <= 255)
        })
}

/// Section 3.2.2's `hostname`: labels of letters, digits and inner dashes, joined by dots, with
/// an optional dot at the end. The last label starts with a letter, unless it is the only one.
fn is_hostname(host: &[u16]) -> bool {
    let host = host.strip_suffix(&[u16::from(b'.')]).unwrap_or(host);
    let labels: Vec<&[u16]> = host.split(|&c| is(c, b'.')).collect();
    let is_label = |label: &&[u16]| {
        label
            .iter()
            .all(|&c| ascii(c).is_some_and(|c| c.is_ascii_alphanumeric() || c == b'-'))
            && label.first().is_some_and(|&c| !is(c, b'-'))
            && label.last().is_some_and(|&c| !is(c, b'-'))
    };
    let last_starts_with_letter = labels
        .last()
        .and_then(|label| label.first())
        .and_then(|&c| ascii(c))
        .is_some_and(|c| c.is_ascii_alphabetic());
    labels.iter().all(is_label) && (labels.len() == 1 || last_starts_with_letter)
}

/// Section 3.1's `scheme`: a letter, then letters, digits, `+`, `-` and `.`.
fn is_scheme(scheme: &[u16]) -> bool {
    scheme
        .first()
        .and_then(|&c| ascii(c))
        .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .iter()
            .all(|&c| ascii(c).is_some_and(|c| c.is_ascii_alphanumeric() || b"+-.".contains(&c)))
}

/// Whether a component holds only letters, digits, the marks `-_.!~*'()`, the characters in
/// `extra`, escaped octets (`%` and two hexadecimal digits), and characters `is_other` allows.
fn legal(component: &[u16], extra: &[u8]) -> bool {
    let mut rest = component;
    while let Some((&c, after)) = rest.split_first() {
        rest = after;
        match ascii(c) {
            Some(b'%') => match rest {
                [high, low, after_escape @ ..] if is_hex_digit(*high) && is_hex_digit(*low) => {
                    rest = after_escape;
                }
                _ => return false,
            },
            Some(c) => {
                if !(c.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&c) || extra.contains(&c)) {
                    return false;
                }
            }
            None => {
                if !is_other(c) {
                    return false;
                }
            }
        }
    }
    true
}

/// `java.net.URI`'s "other" characters: not ASCII, not an ISO control (U+0080 to U+009F), and
/// not a space, line or paragraph separator in Unicode 6.2, the version Java 8 implements.
fn is_other(c: u16) -> bool {
    c > 0x9F
        && !matches!(
            c,
            0x00A0 | 0x1680 | 0x180E | 0x2000..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000
        )
}

fn is_hex_digit(c: u16) -> bool {
    ascii(c).is_some_and(|c| c.is_ascii_hexdigit())
}

/// The character as ASCII, if it is.
fn ascii(c: u16) -> Option<u8> {
    u8::try_from(c).ok().filter(u8::is_ascii)
}

fn is(c: u16, ascii: u8) -> bool {
    c == u16::from(ascii)
}

/// What comes before the first `delimiter`, and what follows it if there is one.
fn split(text: &[u16], delimiter: u8) -> (&[u16], Option<&[u16]>) {
    match text.iter().position(|&c| is(c, delimiter)) {
        Some(at) => (&text[..at], Some(&text[at + 1..])),
        None => (text, None),
    }
}
