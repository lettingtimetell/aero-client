//! The `textures` property of a game profile, read the way vanilla 1.8.9 reads it.
//!
//! java: authlib 1.5.21's `YggdrasilMinecraftSessionService.getTextures(profile, false)`:
//! commons-codec 1.9's `Base64.decodeBase64`, `new String(bytes, UTF_8)`, Gson 2.2.4's
//! `fromJson` into `MinecraftTexturesPayload`, a null check, and a host check on every texture
//! URL. Servers and head plugins write this value by hand, and what they write was only ever
//! tested against those libraries. So each step keeps their rules: which characters are
//! skipped, which spellings are accepted, and where vanilla throws instead of returning a map.
//!
//! [`decode_textures_payload`] stops at authlib's answer. Which of the URLs the client then
//! downloads is a stricter rule, applied by its callers.
//!
//! The JSON reader (`json`) and the type adapters (`adapters`) are translated from Gson 2.2.4,
//! and each keeps Gson's notice at its top.

mod adapters;
mod json;
mod number;
mod url;

use json::Reader;
use url::Url;

/// A texture entry of a decoded `textures` map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileTexture {
    /// `MinecraftProfileTexture.getUrl()`. A Java string can hold unpaired surrogates; each
    /// becomes U+FFFD here.
    pub url: String,
    /// `getMetadata("model")`: `"slim"` for the thin-armed model, `None` when there is none.
    pub model: Option<String>,
}

/// The `SKIN` and `CAPE` entries of a decoded `textures` map.
///
/// Entries of any other type pass authlib's checks like these two, then 1.8.9 ignores them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileTextureMap {
    /// The `SKIN` entry.
    pub skin: Option<ProfileTexture>,
    /// The `CAPE` entry.
    pub cape: Option<ProfileTexture>,
}

/// Decode a profile's `textures` property value as vanilla 1.8.9 does.
///
/// java: `YggdrasilMinecraftSessionService.getTextures(profile, false)`; callers that need the
/// signature check do it first. Returns the payload's own map, which may hold neither entry.
///
/// `None` where vanilla has no textures for the value, so the player or head keeps its default
/// skin. authlib returns an empty map when Gson does not read the JSON as the payload, when the
/// payload has no `textures` map, or when a texture URL's host is outside `.minecraft.net` and
/// `.mojang.com`. It throws for an empty document, a texture without a URL, a URL without a
/// host or one `java.net.URI` rejects, and a few malformed fields.
pub fn decode_textures_payload(value: &str) -> Option<ProfileTextureMap> {
    let Answer::Map(entries) = get_textures(value) else {
        return None;
    };
    let mut map = ProfileTextureMap::default();
    for (kind, texture) in entries {
        let texture = ProfileTexture {
            url: String::from_utf16_lossy(&texture.url),
            model: texture.model.as_deref().map(String::from_utf16_lossy),
        };
        match kind {
            Some(TextureType::Skin) => map.skin = Some(texture),
            Some(TextureType::Cape) => map.cape = Some(texture),
            None => {}
        }
    }
    Some(map)
}

/// What vanilla's `getTextures` does with a value.
enum Answer {
    /// It returns the payload's map.
    Map(Textures),
    /// It logs an error and returns an empty map.
    Empty,
    /// It throws. The client treats this like an empty map; tests compare the kind with
    /// vanilla's.
    Crash(#[cfg_attr(not(test), expect(dead_code))] TexturesCrash),
    /// A texture URL whose authority holds a `[` ([`Url::Unread`]). Vanilla returns an empty
    /// map or throws.
    UnreadUrl,
}

/// The exception vanilla's `getTextures` throws where it returns no map at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TexturesCrash {
    /// `NullPointerException`: an empty document, a null texture, a texture without a URL, a
    /// URL without a host, or a null metadata key.
    NullPointer,
    /// `IllegalArgumentException`: a URL `java.net.URI` rejects, or a `profileId` that does not
    /// have five dash-separated parts.
    IllegalArgument,
    /// `NumberFormatException`: a `\u` escape with a non-hex digit, or a `profileId` part that
    /// is no hex number.
    NumberFormat,
}

/// A Java string: UTF-16 code units, which need not pair up.
type JavaString = Vec<u16>;

/// java: `MinecraftProfileTexture.Type`, which has only these two in authlib 1.5.21. Gson reads
/// any other name as a null key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextureType {
    Skin,
    Cape,
}

/// A texture entry that passed authlib's checks.
struct Texture {
    url: JavaString,
    model: Option<JavaString>,
}

/// The map `getTextures` returns, entries in its order.
type Textures = Vec<(Option<TextureType>, Texture)>;

/// The payload's `textures` field as Gson reads it: a `LinkedHashMap` whose keys and values
/// may be null.
type RawTextures = Vec<(Option<TextureType>, Option<RawTexture>)>;

/// A `MinecraftProfileTexture` as Gson reads it, before authlib's checks.
struct RawTexture {
    url: Option<JavaString>,
    model: Option<JavaString>,
}

/// java: `getTextures(profile, false)` with the property's value.
fn get_textures(value: &str) -> Answer {
    let json = utf8_to_java_string(&base64_decode(value));
    let payload = match adapters::from_json(&json) {
        Ok(payload) => payload,
        // authlib catches Gson's `JsonParseException`: logged, then an empty map.
        Err(Fail::Syntax) => return Answer::Empty,
        Err(Fail::Crash(crash)) => return Answer::Crash(crash),
    };
    // `result.getTextures()` on the null that an empty document reads as.
    let Some(payload) = payload else {
        return Answer::Crash(TexturesCrash::NullPointer);
    };
    let Some(raw) = payload.textures else {
        return Answer::Empty;
    };
    let mut textures = Vec::with_capacity(raw.len());
    for (kind, texture) in raw {
        // `entry.getValue().getUrl()`, then `new URI(url)`: both throw on null.
        let Some(RawTexture {
            url: Some(url),
            model,
        }) = texture
        else {
            return Answer::Crash(TexturesCrash::NullPointer);
        };
        match Url::of(&url) {
            Url::Whitelisted => textures.push((kind, Texture { url, model })),
            // `isWhitelistedDomain` is false: logged, then an empty map.
            Url::OtherHost => return Answer::Empty,
            // `domain.endsWith(...)` on a URL without a host.
            Url::NoHost => return Answer::Crash(TexturesCrash::NullPointer),
            // `isWhitelistedDomain` rethrows the `URISyntaxException` as this.
            Url::Invalid => return Answer::Crash(TexturesCrash::IllegalArgument),
            Url::Unread => return Answer::UnreadUrl,
        }
    }
    Answer::Map(textures)
}

/// commons-codec 1.9's `Base64.decodeBase64(String)`.
///
/// Both the standard and the URL-safe alphabet count, every other character is skipped (line
/// breaks, spaces, anything non-ASCII), and the first `=` ends the input wherever it is. A
/// last group of two or three characters still gives its whole bytes; a lone one gives none.
fn base64_decode(value: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(value.len() / 4 * 3 + 2);
    let mut group = 0_u32;
    let mut count = 0;
    for byte in value.bytes() {
        let sextet = match byte {
            b'=' => break,
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        };
        group = group << 6 | u32::from(sextet);
        count += 1;
        if count == 4 {
            bytes.extend_from_slice(&[(group >> 16) as u8, (group >> 8) as u8, group as u8]);
            group = 0;
            count = 0;
        }
    }
    match count {
        2 => bytes.push((group >> 4) as u8),
        3 => bytes.extend_from_slice(&[(group >> 10) as u8, (group >> 2) as u8]),
        _ => {}
    }
    bytes
}

/// Java 8's `new String(bytes, UTF_8)`: each malformed sequence becomes one U+FFFD.
///
/// The malformed sequences are those of Unicode's "maximal subparts" practice, which Rust's
/// own decoder follows, but for one difference: Java reads an encoded surrogate, `ED` and a
/// byte from `A0` to `BF`, as one malformed sequence together with the continuation byte that
/// follows, if there is one.
fn utf8_to_java_string(bytes: &[u8]) -> JavaString {
    let mut text = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    loop {
        let error = match std::str::from_utf8(rest) {
            Ok(valid) => {
                text.extend(valid.encode_utf16());
                return text;
            }
            Err(error) => error,
        };
        let (valid, malformed) = rest.split_at(error.valid_up_to());
        text.extend(
            std::str::from_utf8(valid)
                .unwrap_or_default()
                .encode_utf16(),
        );
        text.push(0xFFFD);
        let length = match malformed {
            [0xED, 0xA0..=0xBF, 0x80..=0xBF, ..] => 3,
            [0xED, 0xA0..=0xBF, ..] => 2,
            // `None`: the input ends inside a sequence, all of it one malformed sequence.
            _ => error.error_len().unwrap_or(malformed.len()),
        };
        rest = &malformed[length..];
    }
}

/// How reading the payload fails, as authlib sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fail {
    /// A `JsonParseException`, which authlib catches: an empty map.
    Syntax,
    /// Anything else, which `getTextures` throws.
    Crash(TexturesCrash),
}

impl From<json::Error> for Fail {
    fn from(error: json::Error) -> Self {
        match error {
            // Past the first token, an early end is a syntax error like any other.
            json::Error::Eof | json::Error::Syntax => Self::Syntax,
            json::Error::NumberFormat => Self::Crash(TexturesCrash::NumberFormat),
        }
    }
}

/// The part of `MinecraftTexturesPayload` that `getTextures` reads.
struct Payload {
    textures: Option<RawTextures>,
}

/// authlib's `UUIDTypeAdapter`, which Gson calls even for a null (a syntax error then).
///
/// It puts dashes into the first run of 32 word characters, then calls Java's `UUID.fromString`:
/// `split("-")` must give five parts (trailing empty ones dropped), and each must be a positive
/// hexadecimal `long`. The value itself is unused, but either failure throws.
fn read_profile_id(reader: &mut Reader) -> Result<(), Fail> {
    let text = reader.next_string()?;
    let is_word = |c: u16| u8::try_from(c).is_ok_and(|c| c.is_ascii_alphanumeric() || c == b'_');
    let mut run = 0;
    let run_end = text.iter().position(|&c| {
        run = if is_word(c) { run + 1 } else { 0 };
        run == 32
    });
    let dashed = match run_end {
        Some(end) => {
            let start = end - 31;
            let mut dashed = text[..start].to_vec();
            for (i, &c) in text[start..].iter().enumerate() {
                if matches!(i, 8 | 12 | 16 | 20) {
                    dashed.push(u16::from(b'-'));
                }
                dashed.push(c);
            }
            dashed
        }
        None => text,
    };
    let dashed = String::from_utf16_lossy(&dashed);
    let parts = if !dashed.contains('-') {
        1
    } else {
        match dashed.trim_end_matches('-') {
            "" => 0,
            trimmed => trimmed.split('-').count(),
        }
    };
    if parts != 5 {
        return Err(Fail::Crash(TexturesCrash::IllegalArgument));
    }
    match crate::java_uuid_from_string(&dashed) {
        Some(_) => Ok(()),
        None => Err(Fail::Crash(TexturesCrash::NumberFormat)),
    }
}

/// Whether a Java string is exactly `ascii`.
fn is(text: &[u16], ascii: &str) -> bool {
    text.len() == ascii.len()
        && text
            .iter()
            .zip(ascii.bytes())
            .all(|(&c, b)| c == u16::from(b))
}

/// Java's `String.endsWith` with an ASCII suffix.
fn ends_with_ascii(text: &[u16], suffix: &str) -> bool {
    text.len() >= suffix.len() && is(&text[text.len() - suffix.len()..], suffix)
}

#[cfg(test)]
mod tests;
