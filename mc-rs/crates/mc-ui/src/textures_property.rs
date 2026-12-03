//! A profile's `textures` property as authlib reads it: lenient base64, then Gson's lenient
//! JSON. Shared by every head and skin decoder so they accept the same values.

/// The JSON inside a `textures` property value, read as leniently as authlib reads it.
#[must_use]
pub fn decode_json(value: &str) -> Option<serde_json::Value> {
    let bytes = decode_base64_lenient(value)?;
    match serde_json::from_slice(&bytes) {
        Ok(json) => Some(json),
        Err(_) => {
            let text = std::str::from_utf8(&bytes).ok()?;
            serde_json::from_str(&lenient_json_to_strict(text)?).ok()
        }
    }
}

/// Base64 as authlib decodes a `textures` value (`commons-codec`'s `Base64.decodeBase64`):
/// characters outside the alphabet (line breaks, spaces) are skipped, the URL-safe `-` and `_`
/// count as `+` and `/`, decoding stops at the first `=`, and padding is optional. Heads written
/// by plugins often wrap the value every 76 characters, which a strict decoder rejects.
pub fn decode_base64_lenient(value: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(value.trim()) {
        return Some(bytes);
    }
    let cleaned: String = value
        .chars()
        .take_while(|&c| c != '=')
        .filter_map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '+' | '/' => Some(c),
            '-' => Some('+'),
            '_' => Some('/'),
            _ => None,
        })
        .collect();
    // A lone trailing character carries no whole byte; the codec drops it.
    let usable = cleaned.len() - usize::from(cleaned.len() % 4 == 1);
    let engine = base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    engine.decode(&cleaned[..usable]).ok()
}

/// Rewrite JSON in Gson's lenient syntax as strict JSON, or `None` when it is not even that.
///
/// Lenient Gson also accepts: unquoted names and string values (a run of characters up to
/// whitespace or one of `/ \ ; # = { } [ ] : ,`), single-quoted strings, `=` or `=>` between a
/// name and its value, `;` between members, and `#`, `//` and `/* */` comments. Everything else
/// must already be strict, so the result goes through the ordinary strict parser.
pub fn lenient_json_to_strict(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 16);
    let mut i = 0;
    let quote = |out: &mut String, value: &str| {
        out.push('"');
        for c in value.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
    };
    while i < chars.len() {
        let c = chars[i];
        match c {
            c if c.is_whitespace() => {
                out.push(c);
                i += 1;
            }
            '{' | '}' | '[' | ']' | ':' | ',' => {
                out.push(c);
                i += 1;
            }
            ';' => {
                out.push(',');
                i += 1;
            }
            '=' => {
                out.push(':');
                i += if chars.get(i + 1) == Some(&'>') { 2 } else { 1 };
            }
            '#' => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                    i += 1;
                }
                if i + 1 >= chars.len() {
                    return None;
                }
                i += 2;
            }
            '"' => {
                // A strict string: copied as it is, escapes included.
                out.push('"');
                i += 1;
                loop {
                    let c = *chars.get(i)?;
                    out.push(c);
                    i += 1;
                    match c {
                        '\\' => {
                            out.push(*chars.get(i)?);
                            i += 1;
                        }
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '\'' => {
                let mut value = String::new();
                i += 1;
                loop {
                    let c = *chars.get(i)?;
                    i += 1;
                    match c {
                        '\'' => break,
                        '\\' => {
                            let escaped = *chars.get(i)?;
                            i += 1;
                            match escaped {
                                'n' => value.push('\n'),
                                't' => value.push('\t'),
                                'r' => value.push('\r'),
                                'b' => value.push('\u{8}'),
                                'f' => value.push('\u{c}'),
                                'u' => {
                                    let hex: String = chars.get(i..i + 4)?.iter().collect();
                                    value
                                        .push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                                    i += 4;
                                }
                                other => value.push(other),
                            }
                        }
                        c => value.push(c),
                    }
                }
                quote(&mut out, &value);
            }
            _ => {
                let start = i;
                while i < chars.len()
                    && !chars[i].is_whitespace()
                    && !matches!(
                        chars[i],
                        '/' | '\\'
                            | ';'
                            | '#'
                            | '='
                            | '{'
                            | '}'
                            | '['
                            | ']'
                            | ':'
                            | ','
                            | '"'
                            | '\''
                    )
                {
                    i += 1;
                }
                if i == start {
                    return None;
                }
                let literal: String = chars[start..i].iter().collect();
                let keeps = matches!(literal.as_str(), "true" | "false" | "null")
                    || serde_json::from_str::<serde_json::Number>(&literal).is_ok();
                if keeps {
                    out.push_str(&literal);
                } else {
                    quote(&mut out, &literal);
                }
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real plugin-made golden head: unquoted keys, valid base64.
    #[test]
    fn an_unquoted_key_head_value_decodes() {
        let value = "e3RleHR1cmVzOntTS0lOOnt1cmw6Imh0dHA6Ly90ZXh0dXJlcy5taW5lY3JhZnQubmV0L3RleHR1\
                     cmUvNGU1YjMwOGExZWI1Y2FhOTdlNWZiMjU3YjJkOWUxODYxZmRlZjE1MTYxZDUwYTFmNDZmMjIz\
                     MTVmNDkyOSJ9fX0=";
        let json = decode_json(value).expect("lenient value");
        assert_eq!(
            json["textures"]["SKIN"]["url"],
            "http://textures.minecraft.net/texture/\
             4e5b308a1eb5caa97e5fb257b2d9e1861fdef15161d50a1f46f22315f4929"
        );
    }
}
