use base64::Engine as _;

use super::{
    decode_textures_payload, get_textures, Answer, ProfileTexture, ProfileTextureMap, TextureType,
    TexturesCrash,
};

/// Property values with the outcome vanilla's own libraries gave for each; the file's header
/// describes the format.
const FIXTURE: &str = include_str!("../../tests/fixtures/textures_payloads.tsv");

/// The cases whose exact outcome the decoder does not work out: a texture URL's authority holds
/// a `[`, which the host check leaves unread. Vanilla gives none of them a skin, and neither
/// does the decoder.
const UNREAD: [&str; 10] = [
    "H07", "H08", "H09", "H10", "H32", "H33", "H34", "H47", "H48", "H49",
];

const HASH: &str = "4e5b308a1eb5caa97e5fb257b2d9e1861fdef15161d50a1f46f22315f4929";
const URL: &str =
    "http://textures.minecraft.net/texture/4e5b308a1eb5caa97e5fb257b2d9e1861fdef15161d50a1f46f22315f4929";
const URL2: &str =
    "http://textures.minecraft.net/texture/292009a4925b58f02c77dadc3ecef07ea4c7472f64e0fdc32ce5522489362680";

fn with_placeholders(text: &str) -> String {
    text.replace("{URL2}", URL2)
        .replace("{URL}", URL)
        .replace("{HASH}", HASH)
}

/// A fixture value with its placeholders and escapes undone, as bytes.
fn expand(escaped: &str) -> Vec<u8> {
    let text = with_placeholders(escaped);
    let mut out = Vec::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find('\\') {
        out.extend_from_slice(&rest.as_bytes()[..at]);
        let escape = &rest[at + 1..];
        let hex = |digits: &str| u32::from_str_radix(digits, 16).expect("hex escape");
        let used = match escape.as_bytes()[0] {
            b'\\' => {
                out.push(b'\\');
                1
            }
            b't' => {
                out.push(b'\t');
                1
            }
            b'n' => {
                out.push(b'\n');
                1
            }
            b'r' => {
                out.push(b'\r');
                1
            }
            b'x' => {
                out.push(u8::try_from(hex(&escape[1..3])).expect("byte"));
                3
            }
            b'u' => {
                let c = char::from_u32(hex(&escape[1..5])).expect("BMP character");
                out.extend_from_slice(c.to_string().as_bytes());
                5
            }
            b'{' => {
                let star = escape.find('*').expect("repeat count");
                let end = star + 2 + escape[star + 2..].find('}').expect("repeat end");
                let count: usize = escape[1..star].parse().expect("repeat count");
                out.extend_from_slice(escape[star + 1..end].repeat(count).as_bytes());
                end + 1
            }
            other => panic!("unknown escape \\{}", char::from(other)),
        };
        rest = &escape[used..];
    }
    out.extend_from_slice(rest.as_bytes());
    out
}

/// Each UTF-16 unit outside printable ASCII, and each backslash, as `\uXXXX`.
fn printable(text: &[u16]) -> String {
    text.iter()
        .map(|&unit| match char::from_u32(u32::from(unit)) {
            Some(c) if (' '..='~').contains(&c) && c != '\\' => c.to_string(),
            _ => format!("\\u{unit:04x}"),
        })
        .collect()
}

/// What the recorder printed for a property value, or `None` where the decoder does not work
/// it out.
fn outcome(value: &str) -> Option<String> {
    let textures = match get_textures(value) {
        Answer::Crash(crash) => {
            return Some(format!(
                "CRASH {}",
                match crash {
                    TexturesCrash::NullPointer => "NullPointerException",
                    TexturesCrash::IllegalArgument => "IllegalArgumentException",
                    TexturesCrash::NumberFormat => "NumberFormatException",
                }
            ));
        }
        Answer::Empty => return Some("NONE".to_owned()),
        Answer::UnreadUrl => return None,
        Answer::Map(textures) => textures,
    };
    let entry = |kind| {
        textures
            .iter()
            .find(|(key, _)| *key == Some(kind))
            .map(|(_, texture)| texture)
    };
    let mut parts = Vec::new();
    if let Some(skin) = entry(TextureType::Skin) {
        let slim = skin.model.as_deref() == Some(&"slim".encode_utf16().collect::<Vec<_>>()[..]);
        parts.push(format!(
            "SKIN {}{}",
            printable(&skin.url),
            if slim { " slim" } else { "" }
        ));
    }
    if let Some(cape) = entry(TextureType::Cape) {
        parts.push(format!("CAPE {}", printable(&cape.url)));
    }
    Some(if parts.is_empty() {
        "NONE".to_owned()
    } else {
        parts.join(" + ")
    })
}

/// What the client gets for a property value, in the recorder's format: the skin and cape of
/// the public map, or `NONE`.
fn shown(value: &str) -> String {
    let Some(map) = decode_textures_payload(value) else {
        return "NONE".to_owned();
    };
    let url = |texture: &ProfileTexture| printable(&texture.url.encode_utf16().collect::<Vec<_>>());
    let mut parts = Vec::new();
    if let Some(skin) = &map.skin {
        let slim = skin.model.as_deref() == Some("slim");
        parts.push(format!(
            "SKIN {}{}",
            url(skin),
            if slim { " slim" } else { "" }
        ));
    }
    if let Some(cape) = &map.cape {
        parts.push(format!("CAPE {}", url(cape)));
    }
    if parts.is_empty() {
        "NONE".to_owned()
    } else {
        parts.join(" + ")
    }
}

/// What the client gets for a recorded outcome: nothing where vanilla throws, and URLs with
/// each unpaired surrogate replaced, as in [`ProfileTexture::url`].
fn shown_by_vanilla(recorded: &str) -> String {
    if recorded.starts_with("CRASH ") {
        return "NONE".to_owned();
    }
    let mut units = Vec::new();
    let mut rest = recorded;
    while let Some(at) = rest.find("\\u") {
        units.extend(rest[..at].encode_utf16());
        units.push(u16::from_str_radix(&rest[at + 2..at + 6], 16).expect("hex escape"));
        rest = &rest[at + 6..];
    }
    units.extend(rest.encode_utf16());
    printable(
        &String::from_utf16_lossy(&units)
            .encode_utf16()
            .collect::<Vec<_>>(),
    )
}

/// On every recorded case the client gets what vanilla's map gives it, and wherever the
/// decoder works out vanilla's exact outcome, the outcome matches the recording.
#[test]
fn every_recorded_value_decodes_as_vanilla_decoded_it() {
    let mut cases = 0;
    let mut ids = std::collections::HashSet::new();
    let mut mismatches = Vec::new();
    for line in FIXTURE.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let columns: Vec<&str> = line.split('\t').collect();
        let [id, expected, note, kind, value] = columns[..] else {
            panic!("a fixture line needs five columns: {line}");
        };
        assert!(ids.insert(id), "case {id} is listed twice");
        let bytes = expand(value);
        let value = match kind {
            "json" => base64::engine::general_purpose::STANDARD.encode(&bytes),
            "value" => String::from_utf8(bytes).expect("a property value is text"),
            _ => panic!("case {id} has an unknown kind {kind}"),
        };
        let expected = with_placeholders(expected);
        let (vanilla_shows, client_shows) = (shown_by_vanilla(&expected), shown(&value));
        if client_shows != vanilla_shows {
            mismatches.push(format!(
                "{id} ({note}):\n  vanilla shows: {vanilla_shows}\n  client shows:  {client_shows}"
            ));
        }
        match outcome(&value) {
            Some(actual) if UNREAD.contains(&id) => mismatches.push(format!(
                "{id} ({note}) is listed as unread, but decodes to {actual}"
            )),
            Some(actual) if actual != expected => mismatches.push(format!(
                "{id} ({note}):\n  vanilla: {expected}\n  decoded: {actual}"
            )),
            None if !UNREAD.contains(&id) => mismatches.push(format!(
                "{id} ({note}) has a URL the decoder does not read; vanilla: {expected}"
            )),
            _ => {}
        }
        cases += 1;
    }
    assert!(cases > 0, "the fixture has no cases");
    for id in UNREAD {
        assert!(
            ids.contains(id),
            "{id} is listed as unread but is not in the fixture"
        );
    }
    assert!(
        mismatches.is_empty(),
        "{} of {cases} cases differ from vanilla:\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
}

fn encode(json: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(json)
}

#[test]
fn the_public_map_holds_the_skin_and_cape_entries() {
    let value = encode(&format!(
        r#"{{"textures":{{"ELYTRA":{{"url":"{URL}"}},"CAPE":{{"url":"{URL2}"}},"SKIN":{{"url":"{URL}","metadata":{{"model":"slim"}}}}}}}}"#
    ));
    assert_eq!(
        decode_textures_payload(&value),
        Some(ProfileTextureMap {
            skin: Some(ProfileTexture {
                url: URL.to_owned(),
                model: Some("slim".to_owned()),
            }),
            cape: Some(ProfileTexture {
                url: URL2.to_owned(),
                model: None,
            }),
        })
    );
}

#[test]
fn an_unpaired_surrogate_in_a_url_becomes_a_replacement_character() {
    let value = encode(&format!(
        r#"{{"textures":{{"SKIN":{{"url":"{URL}\udc00"}}}}}}"#
    ));
    let map = decode_textures_payload(&value).unwrap();
    assert_eq!(map.skin.unwrap().url, format!("{URL}\u{fffd}"));
}

/// The public answer is the payload's own map, or `None` where authlib returns an empty map or
/// throws.
#[test]
fn the_public_answer_is_the_payloads_map_or_none() {
    // A payload without SKIN or CAPE is still the payload's own (empty) map.
    assert_eq!(
        decode_textures_payload(&encode(r#"{"textures":{}}"#)),
        Some(ProfileTextureMap::default())
    );
    // Gson's syntax errors and a host outside Mojang's are an empty map from authlib.
    for value in [
        encode("{"),
        encode(r#"{"textures":{"SKIN":{"url":"http://evil.example/x"}}}"#),
    ] {
        assert!(matches!(get_textures(&value), Answer::Empty), "{value}");
        assert_eq!(decode_textures_payload(&value), None, "{value}");
    }
    // An empty document is a null payload, which authlib dereferences.
    assert!(matches!(
        get_textures(""),
        Answer::Crash(TexturesCrash::NullPointer)
    ));
    assert_eq!(decode_textures_payload(""), None);
}

/// authlib's host check: `java.net.URI`'s host must end in `.minecraft.net` or `.mojang.com`,
/// on any scheme and port. A suffix trick or user info does not get past it, and a URL without a
/// host, or one `java.net.URI` refuses, makes `getTextures` throw.
#[test]
fn authlib_checks_the_host_of_every_texture() {
    let outcome_of = |url: &str| {
        outcome(&encode(&format!(
            r#"{{"textures":{{"SKIN":{{"url":"{url}"}}}}}}"#
        )))
    };
    for url in [
        "http://textures.minecraft.net/texture/abc",
        "https://sessionserver.mojang.com/session/minecraft/skin",
        "ftp://cdn.minecraft.net/legacy/skin",
        "//textures.minecraft.net/texture/protocol-relative",
    ] {
        assert_eq!(
            outcome_of(url),
            Some(format!("SKIN {url}")),
            "must accept {url}"
        );
    }
    for url in [
        "https://minecraft.net/texture/no-leading-dot",
        "https://textures.minecraft.net.evil.example/texture/abc",
        "https://evil.example@textures.minecraft.net.evil.example/texture/abc",
        "https://textures.minecraft.net@evil.example/texture/abc",
    ] {
        assert_eq!(
            outcome_of(url).as_deref(),
            Some("NONE"),
            "must reject {url}"
        );
    }
    // An IPv6 host is never Mojang's. The check leaves it unread, and the client refuses it.
    let ipv6 = "https://[::1]/texture/abc";
    assert_eq!(outcome_of(ipv6), None);
    assert_eq!(
        decode_textures_payload(&encode(&format!(
            r#"{{"textures":{{"SKIN":{{"url":"{ipv6}"}}}}}}"#
        ))),
        None
    );
    assert_eq!(
        outcome_of("mailto:textures.minecraft.net").as_deref(),
        Some("CRASH NullPointerException")
    );
    assert_eq!(
        outcome_of("not a URL").as_deref(),
        Some("CRASH IllegalArgumentException")
    );
}
